//! Bash tool — shell command execution with timeout and output capture.
//!
//! Spawns shell commands via `tokio::process::Command`, captures stdout/stderr
//! with streaming output, and sanitizes ANSI escape sequences and control
//! characters before returning results to the LLM context. Supports cooperative
//! cancellation via `CancelGuard`. Commands that exceed their timeout are
//! killed (whole process group) and return an error carrying the collected
//! output and a retry hint; a backgrounded grandchild holding the pipes after
//! foreground exit is bounded by a drain grace window.

use super::{CancelGuard, ToolDefinition, ToolHandler, ToolOutput};
use async_trait::async_trait;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// Polling interval for the cooperative cancellation check in the bash tool.
///
/// 100ms is short enough to feel instant to the user (the kill lands well under
/// a second) while keeping the busy loop cheap. Changing this only affects how
/// quickly Esc is observed, not correctness.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Grace window for the post-exit reader drain.
///
/// After the foreground child exits, its stdout/stderr readers should EOF
/// within milliseconds. If they are still running after this window, a
/// backgrounded grandchild is holding the pipes; the group is killed and the
/// tool returns the output collected so far. 2s covers a slow-finishing
/// command's tail output while keeping a stray child from stalling a turn.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Flush window after a kill, for readers to drain and append what they hold.
///
/// After SIGKILL the pipe write ends close, so pending reads return the
/// buffered tail or EOF immediately; 500ms covers scheduler jitter and large
/// buffered tails. If readers still haven't finished when `execute` returns,
/// the `JoinSet`'s `Drop` aborts them — no lingering tasks, no new leak class.
const FLUSH_GRACE: Duration = Duration::from_millis(500);

/// Grace window for the post-kill reap.
///
/// SIGKILL is immediate for a healthy child, but a process stuck in
/// uninterruptible sleep (hard NFS/FUSE) or a frozen cgroup ignores it until
/// the kernel releases it. Bounding the reap keeps the tool call within its
/// timeout guarantee; the price is a transient zombie entry in that rare case,
/// reaped when this process exits.
const REAP_GRACE: Duration = Duration::from_millis(500);

pub struct BashTool;

impl std::fmt::Debug for BashTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BashTool")
    }
}

impl ToolDefinition for BashTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "bash".to_string(),
            "Execute a shell command. Output is captured and returned.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Shell command to execute"},
                    "timeout": {"type": "number", "description": "Timeout in seconds (default: 30). Increase for commands expected to run longer, e.g. builds or test suites."}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        )
    }
}

/// Maximum output size before truncation.
const MAX_OUTPUT_BYTES: usize = 50 * 1024;

/// Shared output buffer with a hard cap on accumulated text.
///
/// The `text` field never grows beyond `MAX_OUTPUT_BYTES` plus one bounded
/// read chunk (the line that straddles the cap). `total_bytes` counts every
/// raw byte read — including dropped overflow — so the truncation message
/// can report the true total. `overflowed` is set once bytes are dropped.
#[derive(Default)]
pub(crate) struct OutputBuffer {
    /// Collected text, capped at `MAX_OUTPUT_BYTES` (+ one chunk).
    pub(crate) text: String,
    /// Total raw bytes read, including discarded overflow.
    pub(crate) total_bytes: usize,
    /// True once the cap is reached and bytes are being dropped.
    pub(crate) overflowed: bool,
}

#[async_trait]
impl ToolHandler for BashTool {
    async fn execute(
        &self,
        args: serde_json::Value,
        cwd: &Path,
        output_tx: Option<&mpsc::Sender<String>>,
        cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        let command = match args.get("command").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => {
                return Err(anyhow::anyhow!("Missing required parameter: command"));
            }
        };

        let timeout_secs = args
            .get("timeout")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(30.0) as u64;

        if timeout_secs == 0 {
            return Err(anyhow::anyhow!("timeout must be greater than 0"));
        }

        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());

        // Spawn the process with piped stdout/stderr. The child becomes the
        // leader of a new process group (setpgid(0,0) in pre_exec) so the
        // whole tree — including grandchildren like `sleep 30 &` — can be
        // killed at once on cancel or timeout.
        //
        // pre_exec is unsafe: the closure runs in the child between fork and
        // exec. It only calls setpgid (a single, async-signal-safe syscall
        // that never allocates or locks), so it is safe here. A failure
        // fails the spawn — a non-leader child can't be group-killed reliably.
        let mut cmd = tokio::process::Command::new(&shell);
        cmd.arg("-c")
            .arg(&command)
            .current_dir(cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // Safety: the closure only calls setpgid, an async-signal-safe syscall.
        unsafe {
            cmd.pre_exec(|| {
                let rc = libc::setpgid(0, 0);
                if rc == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        };
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                return Err(anyhow::anyhow!("Failed to execute command: {e}"));
            }
        };

        // Group id = the child's pid (it is the group leader). Captured right
        // after spawn; used by kill_process_group on cancel/timeout.
        let pgid = child.id().map(|pid| pid as libc::pid_t);

        // Check cancel after spawn
        if cancel.is_cancelled() {
            kill_process_group(&mut child, pgid).await;
            return Err(anyhow::anyhow!("Operation cancelled"));
        }

        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");

        // Shared output buffer: readers append every line as it arrives,
        // capped at MAX_OUTPUT_BYTES. The buffer — not the drain futures — is
        // the single source of output truth, so partial output survives any
        // path that abandons a drain (grace expiry, bounded flush).
        let output_buf = Arc::new(Mutex::new(OutputBuffer::default()));

        // Clone cancel guard for stream readers
        let cancel_stdout = cancel.clone();
        let cancel_stderr = cancel.clone();

        let tx_stdout = output_tx.cloned();
        let tx_stderr = output_tx.cloned();

        // Reader tasks live in a JoinSet, not bare handles: `join_next` is
        // cancel-safe (source-verified), so a timed-out drain can be retried
        // after the kill. Re-polling `&mut JoinHandle` instead would panic —
        // a completed handle enters `Stage::Consumed` and tokio panics on the
        // second read.
        let mut readers = JoinSet::new();
        readers.spawn(read_stream(
            stdout,
            tx_stdout,
            cancel_stdout,
            output_buf.clone(),
        ));
        readers.spawn(read_stream(
            stderr,
            tx_stderr,
            cancel_stderr,
            output_buf.clone(),
        ));

        // Poll cancellation in a loop — fires when CancelGuard is set
        let cancel_fut = async {
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
            }
        };

        // Three-way race, polled top-to-bottom (`biased;`) so coinciding
        // outcomes are deterministic: a normal exit beats a coinciding
        // deadline, and a user cancel beats one too. The deadline races the
        // exit directly — the old code nested the timeout inside a branch
        // that then awaited the readers, which only EOF once the child
        // exited, putting the group kill behind an unreachable await. That
        // nesting was the hang.
        let outcome = tokio::select! {
            biased;
            status = child.wait() => Outcome::Exited(status),
            () = cancel_fut => Outcome::Cancelled,
            () = tokio::time::sleep(Duration::from_secs(timeout_secs)) => Outcome::TimedOut,
        };

        match outcome {
            Outcome::Exited(status) => {
                // Bounded drain: with the child gone, the readers should EOF
                // within milliseconds. A grandchild holding the pipes would
                // block them forever — bound the wait, then kill the group
                // and give the readers a bounded flush window.
                let drained = tokio::time::timeout(DRAIN_GRACE, drain_readers(&mut readers)).await;

                if drained.is_err() {
                    kill_lingering_group(pgid);
                    let _ = tokio::time::timeout(FLUSH_GRACE, drain_readers(&mut readers)).await;
                }

                let exit_code = match status {
                    Ok(s) => s.code().unwrap_or(-1),
                    Err(_) => -1,
                };
                let combined = take_output(&output_buf);
                Ok(ToolOutput::text(build_exit_output(combined, exit_code)))
            }
            Outcome::TimedOut => {
                // Kill immediately — this is the fix: the old code's kill sat
                // behind an await on the readers and never ran. Then give the
                // readers a bounded window to flush what they already hold.
                kill_process_group(&mut child, pgid).await;
                let _ = tokio::time::timeout(FLUSH_GRACE, drain_readers(&mut readers)).await;

                let combined = take_output(&output_buf);
                Err(anyhow::anyhow!(build_timeout_output(
                    combined,
                    timeout_secs
                )))
            }
            Outcome::Cancelled => {
                // Unchanged: kill the whole process group, discard partial output.
                kill_process_group(&mut child, pgid).await;
                Err(anyhow::anyhow!("Operation cancelled"))
            }
        }
    }
}

/// Terminal outcome of the exit/cancel/deadline race.
enum Outcome {
    /// The child exited; the payload is its `wait()` result.
    Exited(std::io::Result<std::process::ExitStatus>),
    /// The deadline elapsed before exit or cancel.
    TimedOut,
    /// The user cancelled (Esc).
    Cancelled,
}

/// Await every reader task in the set to completion.
///
/// `JoinSet::join_next` is cancel-safe (tokio source, `join_set.rs`: a dropped
/// `join_next` removes no tasks from the set), so a timed-out drain can be
/// retried after the kill and the remaining readers picked up where the first
/// drain left off.
async fn drain_readers(readers: &mut JoinSet<()>) {
    while readers.join_next().await.is_some() {}
}

/// SIGKILL stray process-group members after the foreground child exited.
///
/// The child itself was already reaped by the completed `wait()`, so this
/// does not reap — it only kills whatever the group still holds (a
/// backgrounded grandchild keeping the output pipes open). Orphaned
/// grandchildren reparent to init, which reaps them there.
///
/// # Residual race (accepted)
///
/// The child is reaped before this runs, so its pid could theoretically be
/// recycled within the ≤2s drain window — but that requires a full pid-space
/// wraparound AND the recycled pid leading its own process group. The
/// timeout/cancel path (`kill_process_group`) kills before reap and is immune.
/// `pidfd` cannot target a process *group*, so there is no clean mechanical
/// fix; the compounded rarity makes documentation the right resolution.
///
/// # Safety
///
/// `libc::kill` is a raw syscall. It is only called with a pgid captured
/// from a child we spawned (the group leader's pid) and `SIGKILL`, so no UB
/// is possible; the unsafe block is confined to the single FFI call.
#[cfg(unix)]
fn kill_lingering_group(pgid: Option<libc::pid_t>) {
    if let Some(pgid) = pgid.filter(|p| *p > 0) {
        // Safety: single FFI call with a pid we own and SIGKILL.
        let _ = unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
}

/// Non-Unix fallback: no process groups, nothing to kill here. The bounded
/// flush window still bounds the tool call; stray readers die when their
/// pipes EOF or cancellation fires.
#[cfg(not(unix))]
fn kill_lingering_group(_pgid: Option<u32>) {}

/// Take the collected output from the shared buffer, leaving it empty.
///
/// Recovers from a poisoned lock: the critical section is a plain struct
/// move, so a panic elsewhere says nothing about the buffer's contents.
fn take_output(buf: &Mutex<OutputBuffer>) -> OutputBuffer {
    let mut guard = buf
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

/// Build the tool output for an exited command: sanitized, truncated at
/// 50KB, exit code appended.
///
/// Sanitization strips ANSI escape codes and control characters — without
/// this, raw terminal output (colored ls, progress bars, etc.) injects ESC
/// bytes and control chars into the LLM context, which can corrupt the chat
/// template and cause the model to return empty responses.
pub(crate) fn build_exit_output(buf: OutputBuffer, exit_code: i32) -> String {
    let sanitized = sanitize_output(&buf.text);
    if buf.overflowed {
        let truncated = truncate_to_bytes(&sanitized, MAX_OUTPUT_BYTES);
        format!(
            "{}\n\n... (output truncated at {}KB, {} bytes total)\nExit code: {exit_code}",
            truncated,
            MAX_OUTPUT_BYTES / 1024,
            buf.total_bytes,
        )
    } else {
        format!("{}\nExit code: {exit_code}", sanitized.trim_end())
    }
}

/// Build the timeout error: output plus retry guidance.
///
/// The guidance suggests an explicit doubled timeout so weaker models can fix
/// their timeout parameter without guessing. Output is sanitized and truncated
/// at 50KB as usual.
pub(crate) fn build_timeout_output(buf: OutputBuffer, timeout_secs: u64) -> String {
    let note = format!(
        "Command timed out after {timeout_secs} seconds and was killed. If this command is expected to run longer (e.g. a build or test run), retry it with an explicit timeout parameter — e.g. \"timeout\": {} for roughly double the allowance.",
        timeout_secs.saturating_mul(2),
    );
    let sanitized = sanitize_output(&buf.text);
    if buf.overflowed {
        let truncated = truncate_to_bytes(&sanitized, MAX_OUTPUT_BYTES);
        format!(
            "{truncated}\n\n... (output truncated at {}KB, {} bytes total)\n{note}",
            MAX_OUTPUT_BYTES / 1024,
            buf.total_bytes,
        )
    } else {
        format!("{}\n{note}", sanitized.trim_end())
    }
}

/// SIGKILL the child's entire process group (Unix).
///
/// The group id is the child's pid (the child is the group leader, set up in
/// `pre_exec`). Killing the group reaches grandchildren that `child.kill()`
/// would orphan. Falls back to killing the child alone if the group kill
/// fails (e.g. the child already exited between check and kill).
///
/// # Safety
///
/// `libc::kill` is a raw syscall. It is only called with a pid we obtained
/// from a child we spawned and `SIGKILL`, so no UB is possible; the unsafe
/// block is confined to the single FFI call.
#[cfg(unix)]
async fn kill_process_group(child: &mut tokio::process::Child, pgid: Option<libc::pid_t>) {
    if let Some(pgid) = pgid
        && pgid > 0
    {
        // Safety: single FFI call with a pid we own and SIGKILL.
        let ret = unsafe { libc::kill(-pgid, libc::SIGKILL) };
        if ret == 0 {
            // Reap the child so its resources are released — bounded, so a
            // D-state child (hard NFS/FUSE) or frozen cgroup can't hang the
            // tool call past its timeout. On expiry the zombie is transient.
            let _ = tokio::time::timeout(REAP_GRACE, child.wait()).await;
            return;
        }
    }
    // Fallback: group kill failed (child already exited, non-Unix, etc.)
    let _ = child.kill().await;
}

/// Non-Unix fallback: kill only the child (no process groups on Windows).
#[cfg(not(unix))]
async fn kill_process_group(child: &mut tokio::process::Child, _pgid: Option<u32>) {
    let _ = child.kill().await;
}

/// Sanitize bash output for inclusion in LLM context.
///
/// Two-stage pipeline modeled on pi-coding-agent's `stripAnsi()` + `sanitizeBinaryOutput()`:
/// 1. **ANSI stripping** — removes CSI, OSC, and other escape sequences. Handles both
///    7-bit ESC (0x1B) and 8-bit C1 introducers (0x9B CSI, 0x9D OSC, 0x9C ST).
/// 2. **Binary sanitization** — removes remaining control characters and Unicode format
///    characters (0xFFF9–0xFFFB) that can crash string-width or confuse tokenizers.
pub(crate) fn sanitize_output(input: &str) -> String {
    let stripped = strip_ansi(input);
    sanitize_binary(&stripped)
}

/// Strip ANSI escape sequences from terminal output.
///
/// Handles both 7-bit (ESC = 0x1B) and 8-bit C1 control introducers:
/// - **CSI** (0x1B[ or 0x9B) — cursor movement, colors, attributes
/// - **OSC** (0x1B] or 0x9D) — window title, icons, etc.
/// - **ST** terminator: BEL (0x07), ESC\\ (0x1B\\), or 0x9C
///
/// Modeled on pi-coding-agent's `stripAnsi()` (chalk/strip-ansi regex).
pub(crate) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut iter = input.chars().peekable();

    while let Some(ch) = iter.next() {
        match ch {
            // 8-bit C1 CSI (0x9B) — single-byte CSI introducer (replaces ESC[)
            '\u{9B}' => {
                // Already the complete introducer — skip params + final byte
                loop {
                    match iter.next() {
                        Some(c) if is_ansi_final_byte(c) => break,
                        Some(_) => continue,
                        None => break,
                    }
                }
            }
            // 8-bit C1 OSC (0x9D) — single-byte OSC introducer (replaces ESC])
            '\u{9D}' => {
                // Already the complete introducer — skip until terminator
                loop {
                    match iter.next() {
                        Some('\x07') => break, // BEL terminator
                        Some('\x1b') => {
                            if iter.peek() == Some(&'\\') {
                                iter.next(); // ESC\\ ST terminator
                            }
                            break;
                        }
                        Some('\u{9C}') => break, // C1 ST terminator
                        Some(_) => continue,
                        None => break,
                    }
                }
            }
            // 7-bit ESC (0x1B) — multi-byte ANSI sequence introducer
            '\x1b' => {
                match iter.peek() {
                    Some(&']') => {
                        // OSC sequence: ESC]
                        iter.next(); // consume ']'
                        loop {
                            match iter.next() {
                                Some('\x07') => break, // BEL terminator
                                Some('\x1b') => {
                                    if iter.peek() == Some(&'\\') {
                                        iter.next(); // ESC\\ ST terminator
                                    }
                                    break;
                                }
                                Some('\u{9C}') => break, // C1 ST terminator
                                Some(_) => continue,
                                None => break,
                            }
                        }
                    }
                    Some('[' | '(' | ')' | '#' | '?' | '=' | '^') => {
                        // CSI or similar: ESC[ ... final byte
                        iter.next(); // consume introducer
                        loop {
                            match iter.next() {
                                Some(c) if is_ansi_final_byte(c) => break,
                                Some(_) => continue,
                                None => break,
                            }
                        }
                    }
                    _ => {
                        // Unknown ESC sequence — skip next char if it looks like an introducer
                        // to prevent orphaned fragments like `[31m` in output
                        if let Some(&next) = iter.peek() {
                            matches!(next, '[' | ']' | '(' | ')' | '#' | '?' | '=' | '^')
                                .then(|| iter.next());
                        }
                    }
                }
            }
            _ => out.push(ch),
        }
    }

    out
}

/// Sanitize binary/problematic characters from text.
///
/// Removes characters that can crash string-width libraries or confuse LLM tokenizers:
/// - Control characters (0x00–0x1F except `\t`, `\n`, `\r`) and DEL (0x7F)
/// - C1 control characters (0x80–0x9F) — includes 0x9B CSI, 0x9D OSC, 0x9C ST
/// - Unicode format characters (0xFFF9–0xFFFB)
///
/// Modeled on pi-coding-agent's `sanitizeBinaryOutput()`.
pub(crate) fn sanitize_binary(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let code = ch as u32;
        match code {
            // Allow tab, newline, carriage return
            0x09 | 0x0A | 0x0D => out.push(ch),
            // Drop control characters (C0 + DEL + C1)
            0x00..=0x1F | 0x7F | 0x80..=0x9F => {}
            // Drop Unicode format characters
            0xFFF9..=0xFFFB => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Check if a character is a valid ANSI C0 final byte.
/// Final bytes end a CSI or similar sequence (e.g., the 'm' in \x1b[31m).
pub(crate) fn is_ansi_final_byte(c: char) -> bool {
    matches!(c, 'A'..='Z' | 'a'..='z' | '~' | '=' | '>' | '!' | '/')
}

/// Truncate a string to a maximum byte length, respecting UTF-8 character boundaries.
///
/// Returns the longest prefix of `input` whose UTF-8 encoding is at most `max_bytes`.
/// Never splits a multi-byte character — if the next character would exceed the limit,
/// it is dropped entirely.
pub(crate) fn truncate_to_bytes(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    // Try to slice at the exact byte limit. If it falls in the middle of a
    // multi-byte character, scan backward to find the last valid UTF-8 boundary.
    if let Some(prefix) = input.get(..max_bytes) {
        prefix
    } else {
        // max_bytes is in the middle of a multi-byte character.
        // bytes[max_bytes] is a continuation byte. Scan backward to find
        // the start of that character (first non-continuation byte).
        let bytes = input.as_bytes();
        let mut boundary = max_bytes;
        while boundary > 0 && (bytes[boundary] & 0xC0) == 0x80 {
            boundary -= 1;
        }
        // boundary is now at a valid character start (or 0)
        input.get(..boundary).unwrap_or("")
    }
}

/// Read a stream until EOF or cancellation.
///
/// Forwards each line via `tx` (TUI streaming) and appends it to the shared
/// `buf` (single source of output truth), capped at `MAX_OUTPUT_BYTES`. Once
/// the cap is reached the reader stops appending and stops forwarding, but
/// keeps draining to EOF so the child process is never blocked on a full
/// pipe. Each read is bounded via `take(MAX_OUTPUT_BYTES)` so a newline-free
/// stream (binary garbage) cannot grow one allocation without bound. The
/// mutex lock is held only for the append — never across an await point.
pub(crate) async fn read_stream(
    stream: impl AsyncRead + Unpin,
    tx: Option<mpsc::Sender<String>>,
    cancel: CancelGuard,
    buf: Arc<Mutex<OutputBuffer>>,
) {
    let mut reader = tokio::io::BufReader::new(stream);
    let mut chunk = Vec::new();

    loop {
        if cancel.is_cancelled() {
            break;
        }
        chunk.clear();
        // Bound each read: a stream with no newlines must not accumulate
        // without limit in a single chunk allocation.
        match (&mut reader)
            .take(MAX_OUTPUT_BYTES as u64)
            .read_until(b'\n', &mut chunk)
            .await
        {
            Ok(0) => break, // EOF
            Ok(_) => {
                let text = String::from_utf8_lossy(&chunk).to_string();
                // Append to the buffer BEFORE streaming: a slow consumer on
                // the bounded channel must not starve the source of truth —
                // the returned result keeps every line even if the send blocks.
                // The guard is scoped to this block so it never spans the
                // `tx.send` await below (the future must stay Send).
                let overflowed = {
                    let mut guard = buf
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.total_bytes += chunk.len();
                    if !guard.overflowed {
                        if guard.text.len() < MAX_OUTPUT_BYTES {
                            guard.text.push_str(&text);
                            // A chunk that straddles the cap still gets
                            // appended (whole-line granularity), but must
                            // mark the overflow so the truncation note fires.
                            if guard.text.len() > MAX_OUTPUT_BYTES {
                                guard.overflowed = true;
                            }
                        } else {
                            guard.overflowed = true;
                        }
                    }
                    guard.overflowed
                };
                // Once overflowed, stop forwarding to the TUI as well — the
                // streaming buffer must not accumulate unboundedly either.
                // Keep draining (loop continues) so the child never blocks.
                if overflowed {
                    continue;
                }
                if let Some(tx) = &tx {
                    let _ = tx.send(text).await;
                }
            }
            Err(_) => break,
        }
    }
}
