//! Hook execution with environment variables, timeout, and output capture.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::tools::truncate_to_bytes;

use super::Hook;

/// Maximum output size before falling back to a temp file.
pub(crate) const MAX_OUTPUT_BYTES: usize = 10_000;

/// Default timeout for hook execution (30 seconds, matching Claude).
const HOOK_TIMEOUT_SECS: u64 = 30;

/// Deadline for reading the child's pid from the self-pipe (review pass 11,
/// M-1). The child writes it within microseconds of fork; a timeout means the
/// child is stopped or the system is heavily loaded, so the caller falls back
/// to `child.id()` instead of blocking the async worker thread indefinitely.
#[cfg(unix)]
const PID_READ_DEADLINE_MS: libc::c_int = 100;

/// Context passed to a hook script as environment variables.
#[derive(Debug, Clone)]
pub struct HookContext {
    /// The hook event that triggered this execution.
    pub event: super::HookEvent,
    /// The hook name (script filename).
    pub hook_name: String,
    /// Current working directory.
    pub cwd: PathBuf,
    /// Tool name (`PreToolUse`, `PostToolUse` only).
    pub tool_name: Option<String>,
    /// Tool input as JSON (`PreToolUse`, `PostToolUse` only).
    pub tool_input: Option<serde_json::Value>,
    /// Tool result as JSON (`PostToolUse` only).
    pub tool_result: Option<serde_json::Value>,
    /// User's prompt text (`UserPromptSubmit` only).
    pub prompt: Option<String>,
    /// Compaction trigger, `"manual"` or `"auto"` (`PostCompact` only).
    pub compact_trigger: Option<String>,
    /// Number of messages removed by the compaction (`PostCompact` only).
    pub compact_messages_removed: Option<u32>,
}

/// Result of executing a hook.
#[derive(Debug, Clone)]
pub struct HookResult {
    /// Exit code from the hook script.
    pub exit_code: i32,
    /// Standard output (capped at `MAX_OUTPUT_BYTES`).
    pub stdout: String,
    /// Standard error (capped at `MAX_OUTPUT_BYTES`).
    pub stderr: String,
}

impl HookResult {
    /// Returns `true` if the hook was successful (exit 0).
    #[must_use]
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// Returns `true` if the hook blocked the action (exit 2).
    #[must_use]
    pub fn blocked(&self) -> bool {
        self.exit_code == 2
    }
}

/// Execute a hook with the given context.
///
/// `Command` hooks set environment variables from `HookContext`, spawn the
/// shell command, capture stdout/stderr, and return a `HookResult`.
///
/// `Native` hooks dispatch to an in-process function (no shell). In this
/// phase they are no-ops (exit 0, empty output); the real dispatch into the
/// planning module lands with the planning module.
///
/// If the hook script is not found, returns a `HookResult` with exit code 1
/// and a descriptive error in stderr.
pub async fn execute_hook(hook: &Hook, context: &HookContext) -> HookResult {
    // Native hooks dispatch in-process (no shell), into the planning module (or the
    // generic EmitFile). A panic in a native fn is caught and treated as fail-open
    // (allow) so a native hook never crashes the agent loop.
    if hook.kind == super::HookKind::Native {
        let outcome = std::panic::catch_unwind(|| dispatch_native(hook, context));
        let outcome = if let Ok(o) = outcome {
            o
        } else {
            tracing::warn!("Native hook '{}' panicked - treating as allow", hook.name);
            crate::planning::HookOutcome::Allow
        };
        return HookResult {
            exit_code: outcome.exit_code(),
            stdout: outcome.stdout().to_string(),
            stderr: outcome.stderr().to_string(),
        };
    }

    // Build environment variables
    let mut env_vars = HashMap::new();
    env_vars.insert("HOOK_EVENT".to_string(), hook.event.to_string());
    env_vars.insert("HOOK_NAME".to_string(), hook.name.clone());
    env_vars.insert("CWD".to_string(), context.cwd.to_string_lossy().to_string());

    if let Some(tool_name) = &context.tool_name {
        env_vars.insert("TOOL_NAME".to_string(), tool_name.clone());
    }
    if let Some(tool_input) = &context.tool_input {
        env_vars.insert("TOOL_INPUT".to_string(), tool_input.to_string());
    }
    if let Some(tool_result) = &context.tool_result {
        env_vars.insert("TOOL_RESULT".to_string(), tool_result.to_string());
    }
    if let Some(prompt) = &context.prompt {
        env_vars.insert("PROMPT".to_string(), prompt.clone());
    }
    if let Some(compact_trigger) = &context.compact_trigger {
        env_vars.insert("COMPACT_TRIGGER".to_string(), compact_trigger.clone());
    }
    if let Some(compact_messages_removed) = &context.compact_messages_removed {
        env_vars.insert(
            "COMPACT_MESSAGES_REMOVED".to_string(),
            compact_messages_removed.to_string(),
        );
    }
    if let Some(skill_name) = &hook.skill_name {
        env_vars.insert("SKILL_NAME".to_string(), skill_name.clone());
    }
    if let Some(skill_dir) = &hook.skill_dir {
        env_vars.insert(
            "SKILL_DIR".to_string(),
            skill_dir.to_string_lossy().to_string(),
        );
    }

    // Spawn the hook. Directory hooks carry a `script` path: spawn it
    // directly as `bash <script>` (no `-c`), so paths with spaces or quotes
    // survive as a single argument. Everything else runs via `bash -c`.
    let mut cmd = if let Some(script) = &hook.script {
        let mut cmd = Command::new("bash");
        cmd.arg(script);
        cmd
    } else {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(&hook.command);
        cmd
    };
    cmd.current_dir(&context.cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // M-16: the child becomes the leader of a new process group (setpgid(0,0)
    // in pre_exec) so the whole tree — including backgrounded grandchildren
    // like `some_job &` that inherit the output pipes — can be killed at once
    // on timeout. Without this, the direct child alone would leave the pipes
    // open via the grandchildren.
    //
    // On Unix the group kill must land *before* the direct child can be
    // reaped (kill_on_drop + tokio reaper): pgid == child pid, so if the pid
    // is recycled for an unrelated group leader before kill_group runs, the
    // group kill hits the wrong tree. kill_on_drop(false) keeps the child
    // alive until the timeout branch kills the group first, then the child.
    //
    // Self-pipe (review pass 8, M-1): `child.id()` returns None once tokio's
    // reaper has reaped a fast-exiting child, which would make the timeout
    // path's `kill_group` a no-op and orphan backgrounded grandchildren. To
    // capture the pid deterministically, the child writes its own pid
    // (== pgid, since it is the group leader) to a CLOEXEC pipe in pre_exec;
    // the parent reads it back right after spawn, before any reap can race.
    #[cfg(unix)]
    let pid_pipe = {
        let mut fds = [0i32; 2];
        // Safety: pipe2/pipe into a freshly allocated array. O_CLOEXEC (or
        // the manual fcntl fallback) keeps the fds out of the child across
        // exec so grandchildren never inherit them.
        #[cfg(target_os = "linux")]
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
        #[cfg(not(target_os = "linux"))]
        let rc = {
            let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
            if rc == 0 {
                for &fd in &fds {
                    // Safety: fcntl F_SETFD on a fd we just created.
                    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
                }
            }
            rc
        };
        (rc == 0).then_some(fds)
    };

    #[cfg(unix)]
    {
        cmd.kill_on_drop(false);
        let pid_write_fd = pid_pipe.map(|fds| fds[1]);
        // Safety: the closure only calls setpgid, getpid, and write — all
        // async-signal-safe syscalls that never allocate or lock. It sets the
        // process-group leader and writes the child's pid to the self-pipe so
        // the parent can read it deterministically (review pass 8, M-1). A
        // setpgid failure fails the spawn — a non-leader child can't be
        // group-killed reliably.
        unsafe {
            cmd.pre_exec(move || {
                let rc = libc::setpgid(0, 0);
                if rc != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(fd) = pid_write_fd {
                    let pid = libc::getpid().to_ne_bytes();
                    let mut written = 0;
                    while written < pid.len() {
                        let n = libc::write(
                            fd,
                            pid[written..].as_ptr().cast::<libc::c_void>(),
                            pid.len() - written,
                        );
                        if n <= 0 {
                            break;
                        }
                        written += n as usize;
                    }
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    cmd.kill_on_drop(true);

    // Set environment variables
    for (key, value) in env_vars {
        cmd.env(key, value);
    }

    // Execute with timeout. On Unix the child is kept alive (kill_on_drop
    // false) so the timeout branch can kill the process group *before* the
    // direct child is reaped — pgid == child pid, so killing the group after
    // a reap could race a pid recycle (review M-1). The future is dropped on
    // timeout; the explicit kill below reaps the child deterministically.
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            // Close the self-pipe fds so a failed spawn doesn't leak them.
            #[cfg(unix)]
            close_pid_pipe(pid_pipe);
            return HookResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Failed to spawn hook: {e}"),
            };
        }
    };

    // Group id = the child's pid (it is the group leader). Read from the
    // self-pipe the child wrote in pre_exec — deterministic, unlike
    // `child.id()` which races tokio's reaper for fast-exiting children
    // (review pass 8, M-1). Falls back to `child.id()` if the pipe was
    // unavailable. Used by the Unix cleanup paths below (M-16, review M-1).
    // On Unix the child is kept alive past the future's drop (kill_on_drop
    // false) so the group kill lands before the pid can be recycled; on
    // non-Unix, kill_on_drop(true) handles cleanup on drop.
    #[cfg(unix)]
    let (child_pid_from_pipe, stale_read_fd) = read_child_pid(pid_pipe);
    #[cfg(unix)]
    let child_pid = child_pid_from_pipe.or_else(|| child.id().map(|pid| pid as libc::pid_t));

    // Linux pidfd (review pass 10, M-1): pin the child process with a pidfd
    // so the cleanup path's kill can never target a recycled pid — the child
    // kill becomes race-free. Best-effort: `None` (non-Linux or pidfd_open
    // failure) falls back to the numeric group kill alone.
    #[cfg(unix)]
    let pidfd: Option<libc::c_int> = {
        #[cfg(target_os = "linux")]
        {
            child_pid.and_then(|pid| {
                // Safety: pidfd_open on a pid we own; returns a new fd or -1.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                (fd >= 0).then_some(fd as libc::c_int)
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    };

    // Drop safety net (review pass 6, M-2): kill_on_drop(false) means the
    // only kill paths are the explicit timeout/error branches below. If this
    // future is dropped before either runs (panic unwind, runtime shutdown),
    // the guard kills the group and best-effort reaps — the child is never
    // orphaned. `mark_handled` suppresses the guard once a cleanup branch
    // (or a successful reap) has taken ownership of the child.
    #[cfg(unix)]
    let guard = ChildGuard::new(child_pid, pidfd, stale_read_fd);

    let output = tokio::time::timeout(
        Duration::from_secs(HOOK_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await;

    let output = match output {
        Ok(Ok(output)) => {
            // Child reaped by wait_with_output — the guard must not kill a
            // possibly-recycled pid.
            #[cfg(unix)]
            guard.mark_handled();
            output
        }
        Ok(Err(e)) => {
            // wait_with_output itself failed — on Unix the child may still
            // be running (kill_on_drop is false), so clean up explicitly
            // instead of leaking it (review pass 2, M-1).
            //
            // Residual race (review pass 4, L-2): if the child already exited
            // and tokio's reaper reaped it before this error surfaced, the
            // pid may have been recycled and `kill_group` could hit an
            // unrelated group. The window is tiny (pipe read failure after
            // exit) and the alternative — skipping cleanup — leaks a live
            // child, which is the worse failure. On Linux the direct child
            // kill is race-free via the pidfd (review pass 10, M-1); the
            // group kill retains this documented window. Documented, not
            // eliminated.
            #[cfg(unix)]
            guard.cleanup().await;
            return HookResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Hook execution error: {e}"),
            };
        }
        Err(_) => {
            // Timeout — kill the whole process group FIRST (grandchildren
            // holding the pipes), then reap the direct child, so the group
            // kill can never race a pid recycle after reaping (review M-1).
            //
            // Residual race (review pass 5, L-1): same shape as the error
            // branch above — if the child exited just before the timeout
            // fired and tokio's reaper reaped it, the pid may have been
            // recycled and `kill_group` could hit an unrelated group. The
            // window is tiny and the alternative — skipping cleanup — leaks
            // a live child, which is the worse failure. On Linux the direct
            // child kill is race-free via the pidfd (review pass 10, M-1);
            // the group kill retains this documented window. Documented, not
            // eliminated.
            #[cfg(unix)]
            guard.cleanup().await;
            return HookResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!(
                    "Hook '{}' timed out after {} seconds",
                    hook.name, HOOK_TIMEOUT_SECS
                ),
            };
        }
    };

    // Process output with size cap
    let stdout = process_output(&output.stdout);
    let stderr = process_output(&output.stderr);

    // H-4: exit code 2 is the protocol's "blocked" code, but bash itself
    // exits 2 on script syntax errors (and a non-shell executable run
    // through bash fails the same way). When the first line of stderr
    // carries bash's concrete syntax-error signature, the script is broken,
    // not vetoing — downgrade to a non-blocking failure so one typo can't
    // block every firing. The match is deliberately narrow (review pass 3,
    // M-2): a deliberate veto whose prose merely mentions "syntax error"
    // does not match bash's diagnostic shape and keeps its veto.
    let exit_code = output.status.code().unwrap_or(-1);
    let exit_code = if exit_code == 2 && looks_like_bash_syntax_error(&stderr) {
        let first_line = stderr.lines().next().unwrap_or("");
        tracing::warn!(
            "Hook '{}' exited 2 with a syntax-error signature — treating as failure, not veto: {first_line}",
            hook.name
        );
        1
    } else {
        exit_code
    };

    HookResult {
        exit_code,
        stdout,
        stderr,
    }
}

/// Whether the first line of `stderr` matches bash's own syntax-error
/// diagnostic grammar (review pass 3 M-2 / pass 4 M-2 / pass 5 M-1 /
/// pass 6 H-1):
///
/// - `script.sh: line 3: syntax error near unexpected token 'fi'`
/// - `bash: line 1: syntax error: unexpected end of file`
/// - `bash: -c: line 2: syntax error: unexpected end of file ...` (command hooks)
///
/// The match is anchored: the line must *start* with a script path, `bash`,
/// or bash's `-c` locator form (`bash: -c`), carry bash's `line <N>:`
/// locator, then the phrase, then one of bash's concrete suffix forms
/// (`near unexpected token`, `unexpected end of file`). A deliberate veto
/// that quotes a linter's diagnostic (`file.sql: line 42: syntax error in
/// your migration`, or `guard.sh: line 1: syntax error: unexpected token
/// 'DROP'`) does not match — the suffix is not one of bash's — so its veto
/// survives.
///
/// Limitation (review pass 12, M-1): a deliberate veto whose first stderr
/// line quotes bash's *exact* `near unexpected token` diagnostic form
/// (`guard.sh: line 1: syntax error near unexpected token 'DROP'`) is
/// indistinguishable from a real bash syntax error and IS downgraded to a
/// non-blocking failure. This ambiguity is inherent to any matcher that
/// accepts bash's real diagnostics; the control test
/// `execute_hook_veto_quoting_bash_exact_near_token_form_is_downgraded`
/// pins the behavior so the trade-off is visible if the matcher is widened.
fn looks_like_bash_syntax_error(stderr: &str) -> bool {
    let Some(first_line) = stderr.lines().next() else {
        return false;
    };
    // Match against the raw line: bash's diagnostics are always lowercase,
    // and lowercasing would widen the downgrade to deliberate vetoes that
    // echo the diagnostic shape in mixed case (review pass 6, L-3).
    let lower = first_line;

    // Anchor: the line must begin with a script path, `bash`, or bash's
    // `-c` locator form, followed by `: line <digits>: syntax error`.
    let Some(colon_pos) = lower.find(": line ") else {
        return false;
    };
    let prefix = &lower[..colon_pos];
    if prefix.is_empty() || prefix == "bash" || prefix.starts_with("bash:") {
        // ok: `bash: line N: ...`, `bash: -c: line N: ...`, or `<path>: line N: ...`
    } else if !prefix.contains('/') && !prefix.contains('.') && !prefix.contains('_') {
        // A bare word that is not a plausible script path — reject.
        return false;
    }

    let after_colon = &lower[colon_pos + 7..]; // skip ": line "
    let digits: String = after_colon
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        return false;
    }
    let after_digits = &after_colon[digits.len()..];
    let Some(phrase_pos) = after_digits.find(": syntax error") else {
        return false;
    };

    // The phrase must be followed by one of bash's concrete suffix forms
    // (review pass 7, M-1): `near unexpected token` (no colon) and
    // `: unexpected end of file` / `unexpected end of file` (colon form is
    // what `bash -c` and script diagnostics emit). Generic forms like
    // `unexpected token` or `: unexpected` are rejected — a deliberate veto
    // shaped like `<path>: line N: syntax error: unexpected token 'DROP'`
    // keeps its veto.
    let after_phrase = &after_digits[phrase_pos + ": syntax error".len()..];
    let suffix = after_phrase.trim_start();
    suffix.starts_with("near unexpected token")
        || suffix.starts_with("unexpected end of file")
        || suffix.starts_with(": unexpected end of file")
}

/// SIGKILL the whole process group led by `pgid` (M-16).
///
/// A negative pid targets the process group, catching backgrounded
/// grandchildren that inherited the hook's output pipes. The direct child is
/// reaped separately by [`reap_by_pid`]; group members are reaped by init.
/// Best-effort: a missing/already-gone group is not an error.
#[cfg(unix)]
fn kill_group(pgid: Option<libc::pid_t>) {
    if let Some(pgid) = pgid
        && pgid > 0
    {
        // Safety: single FFI call with a pid we own and SIGKILL.
        let _ = unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
}

/// Close both ends of the pid self-pipe (review pass 8, M-1). Called on the
/// spawn-failure path so a failed spawn doesn't leak the fds.
#[cfg(unix)]
fn close_pid_pipe(fds: Option<[i32; 2]>) {
    if let Some([read_fd, write_fd]) = fds {
        // Safety: close on fds we created; errors are irrelevant here.
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
    }
}

/// Read the child's pid from the self-pipe it wrote in `pre_exec`
/// (review pass 8, M-1). Bounded by [`PID_READ_DEADLINE_MS`]: the child
/// writes its pid within microseconds of fork, so a timeout means the child
/// is stopped or the system is heavily loaded — the caller falls back to
/// `child.id()`.
///
/// Returns `(pid, stale_read_fd)`. On success both pipe ends are closed and
/// `stale_read_fd` is `None`. On timeout the parent's write end is closed but
/// the **read end is deliberately left open** and returned as `stale_read_fd`:
/// closing it now would SIGPIPE the child's still-pending pid write and kill
/// a healthy child. The caller hands the fd to [`ChildGuard`], which closes
/// it on drop (by then the child has exec'd and closed its write end, so no
/// write is pending).
#[cfg(unix)]
fn read_child_pid(fds: Option<[i32; 2]>) -> (Option<libc::pid_t>, Option<libc::c_int>) {
    let Some([read_fd, write_fd]) = fds else {
        return (None, None);
    };
    // Safety: close/read/poll on fds we created.
    unsafe {
        libc::close(write_fd);
        // Bounded wait for the child's 4-byte pid write. POLLIN fires when
        // data is available or the write end closed (EOF); a 0 return means
        // the deadline expired with neither.
        let mut pfd = libc::pollfd {
            fd: read_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let pr = libc::poll(std::ptr::addr_of_mut!(pfd), 1, PID_READ_DEADLINE_MS);
        if pr <= 0 {
            // Timeout (or poll error): leave the read end open for the guard
            // to close; the caller falls back to `child.id()`.
            return (None, Some(read_fd));
        }
        let mut buf = [0u8; 4];
        let n = libc::read(read_fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len());
        libc::close(read_fd);
        (
            (n == 4).then(|| u32::from_ne_bytes(buf) as libc::pid_t),
            None,
        )
    }
}

/// Drop-time safety net for the hook child (review pass 6, M-2).
///
/// `kill_on_drop(false)` exists so the timeout branch can kill the process
/// group *before* the child is reaped (pgid == child pid; killing after a
/// reap could race a pid recycle). The trade-off: if the `execute_hook`
/// future is dropped before either cleanup branch runs — panic unwind,
/// runtime shutdown — the child would be orphaned and could run forever.
/// This guard closes that hole: on drop it kills the child and group and
/// best-effort reaps with a single non-blocking `waitpid(WNOHANG)`. The
/// `handled` flag is set once a cleanup branch (or a successful
/// `wait_with_output` reap) has taken ownership, so the normal paths never
/// double-kill a recycled pid.
///
/// On Linux the guard also holds a **pidfd** pinning the child process
/// (review pass 10, M-1): [`ChildGuard::kill_target`] kills the direct child
/// via `pidfd_send_signal`, which can never target a recycled pid, then
/// group-kills for any backgrounded grandchildren. The pidfd is closed on
/// drop regardless of the `handled` flag.
#[cfg(unix)]
struct ChildGuard {
    pid: Option<libc::pid_t>,
    /// Linux pidfd pinning the child process; `None` on non-Linux or if
    /// `pidfd_open` failed (the numeric group kill is the fallback).
    pidfd: Option<libc::c_int>,
    /// Read end of the pid self-pipe left open when [`read_child_pid`] timed
    /// out (review pass 11, M-1). Closing it earlier would SIGPIPE the
    /// child's pending pid write; the guard closes it on drop instead.
    stale_read_fd: Option<libc::c_int>,
    handled: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
impl ChildGuard {
    fn new(
        pid: Option<libc::pid_t>,
        pidfd: Option<libc::c_int>,
        stale_read_fd: Option<libc::c_int>,
    ) -> Self {
        Self {
            pid,
            pidfd,
            stale_read_fd,
            handled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Take ownership of the child: the guard will not act on drop.
    fn mark_handled(&self) {
        self.handled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Kill the direct child and its process group.
    ///
    /// On Linux with a pidfd, the direct child is killed first via
    /// `pidfd_send_signal` — race-free, since the pidfd pins the process and
    /// can never signal a recycled pid. The group kill then catches any
    /// backgrounded grandchildren that inherited the output pipes. On
    /// non-Linux (or without a pidfd) the numeric group kill alone is used.
    fn kill_target(&self) {
        #[cfg(target_os = "linux")]
        if let Some(pidfd) = self.pidfd {
            // Safety: pidfd_send_signal on a pidfd we opened; SIGKILL to the
            // pinned process. A dead process returns ESRCH (ignored).
            let _ = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd,
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0u32,
                )
            };
        }
        kill_group(self.pid);
    }

    /// Full cleanup for the timeout / `wait_with_output`-error branches:
    /// kill the child and group, then reap the direct child so its pid
    /// cannot be recycled, then mark handled so Drop won't act again.
    async fn cleanup(&self) {
        self.kill_target();
        // Reap the direct child; the blocking task carries its own deadline
        // (see `reap_by_pid`), so no outer timeout wrapper is needed.
        reap_by_pid(self.pid).await;
        self.mark_handled();
    }
}

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Always release the fds we own (handled or not).
        #[cfg(target_os = "linux")]
        if let Some(pidfd) = self.pidfd {
            // Safety: close on an fd we opened; errors are irrelevant.
            unsafe { libc::close(pidfd) };
        }
        if let Some(fd) = self.stale_read_fd {
            // Safety: close on a pipe fd we created; errors are irrelevant.
            unsafe { libc::close(fd) };
        }
        if self.handled.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        // Unhandled drop: kill the child and group, then one non-blocking
        // reap attempt. A still-running child is killed; a zombie is reaped;
        // an already-reaped pid returns ECHILD and is ignored. Best-effort by
        // design — Drop cannot await, and the alternative is an orphaned tree.
        self.kill_target();
        if let Some(pid) = self.pid {
            let mut status = 0;
            // Safety: waitpid with a pid we spawned; WNOHANG never blocks.
            let _ = unsafe { libc::waitpid(pid, std::ptr::addr_of_mut!(status), libc::WNOHANG) };
        }
    }
}

/// Reap the direct child by pid with a bounded wait (review M-1 / pass-3 M-3).
///
/// Called after [`kill_group`] on the cleanup paths: the child is still alive
/// (`kill_on_drop` is false on Unix), so `waitpid` reaps it deterministically
/// before the pid can be recycled. The blocking task carries its own 5 s
/// deadline and returns on expiry, so it can never outlive the bound — a
/// D-state child leaves a transient zombie for init, not a leaked poller.
#[cfg(unix)]
async fn reap_by_pid(child_pid: Option<libc::pid_t>) {
    let Some(pid) = child_pid else { return };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let result = tokio::task::spawn_blocking(move || {
        let mut status = 0;
        loop {
            // Safety: waitpid with a pid we spawned; WNOHANG polling avoids
            // blocking the async executor.
            let rc = unsafe { libc::waitpid(pid, std::ptr::addr_of_mut!(status), libc::WNOHANG) };
            if rc == pid {
                return; // reaped
            }
            if rc < 0 {
                return; // ECHILD: already reaped or not our child
            }
            if std::time::Instant::now() >= deadline {
                return; // bound reached; leave the zombie to init
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    })
    .await;
    // Review pass 4, L-1: surface a join failure (runtime shutdown / pool
    // rejection) instead of swallowing it — the child would linger as a
    // zombie until process exit, and that should be diagnosable.
    if let Err(e) = result {
        tracing::warn!("reap_by_pid: blocking reap task failed for pid {pid}: {e}");
    }
}

/// Process raw output bytes, capping at `MAX_OUTPUT_BYTES` with a
/// truncation note when the cap is hit.
pub(crate) fn process_output(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw).to_string();
    if text.len() <= MAX_OUTPUT_BYTES {
        text
    } else {
        // Truncate and add a note
        let truncated = truncate_to_bytes(&text, MAX_OUTPUT_BYTES);
        format!(
            "{}\n\n[Output truncated: {} characters total]",
            truncated,
            text.len()
        )
    }
}

/// Dispatch a native hook to its in-process function.
///
/// `EmitFile` is generic (re-emits a file, marker-wrapped); the remaining
/// variants are planning-specific and dispatch into the planning module.
fn dispatch_native(hook: &Hook, context: &HookContext) -> crate::planning::HookOutcome {
    let Some(fn_) = hook.native_fn else {
        return crate::planning::HookOutcome::Allow;
    };
    match fn_ {
        super::NativeHookFn::EmitFile => emit_file(&hook.native_args, &context.cwd),
        super::NativeHookFn::EnforcePlanningUpdate => crate::planning::enforce_planning_update(
            &context.cwd,
            context.tool_name.as_deref(),
            context.tool_input.as_ref(),
        ),
        super::NativeHookFn::GateStop => crate::planning::gate_stop(&context.cwd),
        super::NativeHookFn::InjectPlan => {
            let context_mode = hook
                .native_args
                .first()
                .map(std::string::String::as_str)
                .unwrap_or("precompact");
            crate::planning::inject_plan(&context.cwd, context_mode)
        }
    }
}

/// `EmitFile`: re-emit a file's content (marker-wrapped) to stdout.
///
/// The first arg is a state file whose content is a path to the file to emit
/// (e.g. `docs/plans/.active_draft`). No-op when the state file or the target
/// file is missing.
fn emit_file(args: &[String], cwd: &std::path::Path) -> crate::planning::HookOutcome {
    let Some(state_file) = args.first() else {
        return crate::planning::HookOutcome::Allow;
    };
    let state_path = cwd.join(state_file);
    let Ok(state_content) = std::fs::read_to_string(&state_path) else {
        return crate::planning::HookOutcome::Allow;
    };
    let target_path = state_content.trim();
    if target_path.is_empty() {
        return crate::planning::HookOutcome::Allow;
    }
    let target = cwd.join(target_path);
    let Ok(content) = std::fs::read_to_string(&target) else {
        return crate::planning::HookOutcome::Allow;
    };
    let context = format!(
        "===BEGIN PLAN DATA===\n{}\n===END PLAN DATA===\n",
        content.trim_end()
    );
    crate::planning::HookOutcome::Inject { context }
}
