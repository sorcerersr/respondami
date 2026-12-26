//! Scoring: pristine overlay plus native test commands.
//!
//! A score copy is prepared from the pristine checkout (hidden directories
//! excluded, tests un-skipped), then the agent's solution files — plus new
//! helper files that are not build manifests or test-runner config — are
//! overlaid. Agent edits to test files or manifests can never affect
//! scoring. Native commands run under a 180s timeout; pass is exit 0 for
//! every step.

#[cfg(test)]
use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::discovery::Exercise;
use crate::prepare::prepare;
use walkdir::WalkDir;

/// Scoring timeout per the design (180 seconds).
pub const SCORE_TIMEOUT: Duration = Duration::from_secs(180);

/// Poll interval while waiting for a test process; short enough that
/// timeouts fire promptly, long enough not to spin the CPU.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Poll interval for observing the cidfile in the main run loop.
/// Kept at 1 ms to reduce the window in which a transient cidfile
/// (a container created and `--rm`-removed between polls) can be
/// missed, preserving the 125 start-failure heuristic.
const CIDFILE_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// How long to wait for drained stdout/stderr after a child exits or is
/// killed. Generous for real output (drained continuously while the
/// child runs) but bounded, so a grandchild holding the pipe cannot
/// hang scoring indefinitely.
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(5);

/// Longest `podman_kill` waits for the kill client to report before
/// detaching. A hung kill must never stall the harness; callers
/// escalate on the unconfirmed result.
const PODMAN_KILL_WAIT: Duration = Duration::from_secs(2);
/// Fallback deadline cap when `Instant::now() + timeout` overflows:
/// one hour, far above any timeout the harness actually passes.
const MAX_EXECUTOR_DEADLINE: Duration = Duration::from_secs(3600);

/// Maximum output retained from one drained stream. Feedback only
/// ever uses the last 30 lines, so a flooding process cannot exhaust
/// memory before its deadline fires.
const MAX_DRAIN_BYTES: usize = 256 * 1024;

/// Chunk size for the drain loop; the cap trims after each chunk.
const DRAIN_CHUNK_BYTES: usize = 8192;

/// Outcome of one executed command.
#[derive(Debug, Clone, Default)]
pub struct ExecOutcome {
    /// Exit status, or `None` when the process was killed (timeout).
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// The kill was attempted but never confirmed; the container
    /// may still be running. Callers must not score against the
    /// work copy until this is false.
    pub kill_unconfirmed: bool,
}

impl ExecOutcome {
    #[must_use]
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.status == Some(0)
    }
}

/// One bind mount for a container run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// Host path to bind-mount.
    pub host: PathBuf,
    /// Absolute path inside the container.
    pub container: PathBuf,
    /// Mount read-only (`:ro`) instead of read-write. No current
    /// mount sets this: agents edit the work copy and `state/`,
    /// scoring writes `build/` and other artifacts.
    pub read_only: bool,
}

impl Mount {
    /// A read-write bind mount of `host` at `container`.
    #[must_use]
    pub fn new(host: &Path, container: &Path) -> Self {
        Self {
            host: host.to_path_buf(),
            container: container.to_path_buf(),
            read_only: false,
        }
    }

    /// Mark this mount read-only. No production mount sets this
    /// today (agents edit the work copy and `state/`, scoring
    /// writes `build/`), but the flag is available for future
    /// immutable mounts.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "no production mount is read-only yet")
    )]
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }
}

/// One command invocation.
#[derive(Clone)]
pub struct ExecSpec {
    /// Program to run (resolved via `PATH` inside the container).
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Working directory inside the container.
    pub cwd: PathBuf,
    /// Wall-clock timeout after which the container is killed.
    pub timeout: Duration,
    /// Bind mounts for the container.
    pub mounts: Vec<Mount>,
    /// Environment entries as explicit `NAME=value` pairs.
    pub env: Vec<(String, String)>,
    /// Add `--add-host=host.containers.internal:host-gateway` so
    /// the container can reach the model server on the host.
    /// Agent specs only: scoring steps are offline/local.
    pub add_host_gateway: bool,
    /// Run with `--network none`: scoring steps are offline, so
    /// they get no network at all.
    pub no_network: bool,
}

impl std::fmt::Debug for ExecSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Env values are redacted: `env` carries the API key by
        // explicit value, and a `{:?}` print must never leak it.
        f.debug_struct("ExecSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("timeout", &self.timeout)
            .field("mounts", &self.mounts)
            .field("add_host_gateway", &self.add_host_gateway)
            .field("no_network", &self.no_network)
            .field(
                "env",
                &self
                    .env
                    .iter()
                    .map(|(name, _)| format!("{name}=***"))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ExecSpec {
    #[must_use]
    pub fn new(program: &str, args: &[&str], cwd: &Path, timeout: Duration) -> Self {
        Self {
            program: program.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: cwd.to_path_buf(),
            timeout,
            mounts: Vec::new(),
            env: Vec::new(),
            add_host_gateway: false,
            no_network: false,
        }
    }
}

/// Executes a command: spawns it, bounds it by `spec.timeout`, and
/// returns its exit code and captured output. The real
/// implementation runs `podman run` with the spec's mounts and env;
/// tests inject a fake.
pub trait Executor {
    /// Run one command.
    ///
    /// # Errors
    ///
    /// Returns an error when the process cannot be spawned or polled.
    /// Non-zero exits and timeouts are not errors: they are reported
    /// in the [`ExecOutcome`].
    fn run(&self, spec: &ExecSpec) -> Result<ExecOutcome>;
}

/// Executor that runs each command in a fresh Podman container.
///
/// Every run is `podman run --rm` with the mounts and environment
/// declared on the [`ExecSpec`]; the container's stdout/stderr are
/// drained with the same caps as a local process. Timeouts kill the
/// container — `podman kill --signal TERM`, then SIGKILL — and
/// `timed_out` records that the harness killed it, because Podman
/// returns the container's verbatim exit status and offers no
/// sentinel for a killed container.
#[derive(Debug, Clone)]
pub struct PodmanExecutor {
    /// Image every container runs.
    pub image: String,
}

impl PodmanExecutor {
    /// An executor running specs in `image`.
    #[must_use]
    pub fn new(image: String) -> Self {
        Self { image }
    }

    /// Build the `podman run` argv for `spec`.
    ///
    /// Records the container id in `cidfile` so a timeout can kill it.
    /// Validates `spec` and `cidfile` via `renderable_paths` and
    /// renders paths losslessly only when they validate.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first `cwd`, `cidfile`, or mount
    /// path that is not absolute, UTF-8, and free of `:` — such a
    /// path cannot be rendered into a `podman -v`/`-w` string.
    pub fn build_args(&self, spec: &ExecSpec, cidfile: &Path) -> Result<Vec<String>> {
        if self.image.starts_with('-') || spec.program.starts_with('-') {
            return Err(anyhow::anyhow!("image and program must not start with '-'"));
        }
        if self
            .image
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
            || spec.env.iter().any(|(name, _)| {
                name.is_empty()
                    || name.contains('=')
                    || name.chars().any(|c| c.is_whitespace() || c.is_control())
            })
        {
            return Err(anyhow::anyhow!(
                "image and env names must not contain whitespace or controls"
            ));
        }
        renderable_paths(spec, cidfile).map_err(|path| {
            anyhow::anyhow!(
                "path {} cannot be rendered into a podman -v/-w string",
                path.display()
            )
        })?;
        let mut args: Vec<String> = vec![
            "run".to_string(),
            "--rm".to_string(),
            "--cidfile".to_string(),
            cidfile.to_string_lossy().into_owned(),
            "-w".to_string(),
            spec.cwd.to_string_lossy().into_owned(),
        ];
        if spec.no_network {
            args.push("--network".to_string());
            args.push("none".to_string());
        }
        if spec.add_host_gateway {
            // Reach the model server on the host through this
            // name; explicit so the mapping does not depend on
            // Podman's default injection.
            args.push("--add-host=host.containers.internal:host-gateway".to_string());
        }
        for mount in &spec.mounts {
            let mut entry = format!(
                "{}:{}",
                mount.host.to_string_lossy(),
                mount.container.to_string_lossy()
            );
            if mount.read_only {
                entry.push_str(":ro");
            }
            args.push("-v".to_string());
            args.push(entry);
        }
        for (name, value) in &spec.env {
            args.push("-e".to_string());
            args.push(format!("{name}={value}"));
        }
        args.push(self.image.clone());
        args.push(spec.program.clone());
        args.extend(spec.args.iter().cloned());
        Ok(args)
    }

    /// Spawn `podman run` for `spec` and bound it by `spec.timeout`.
    fn run_container(&self, spec: &ExecSpec) -> Result<ExecOutcome> {
        // Mount/cwd/cidfile paths render into `podman` `-v`/`-w`
        // strings, so non-UTF-8 or `:`-bearing host paths cannot
        // be represented; `build_args` rejects them before spawning.
        let cidfile = cidfile_path();
        // Clear any stale cidfile at this path so a leftover id is
        // never mistaken for this run's container.
        let _ = fs::remove_file(&cidfile);
        let args = self.build_args(spec, &cidfile)?;
        let mut child = Command::new("podman")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| "failed to spawn podman")?;
        let Some(stdout_handle) = child.stdout.take() else {
            let _ = child.kill();
            wait_for_child(&mut child, Instant::now() + PODMAN_KILL_WAIT);
            let _ = fs::remove_file(&cidfile);
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "piped stdout",
            ))
            .context("taking podman stdout");
        };
        let Some(stderr_handle) = child.stderr.take() else {
            let _ = child.kill();
            wait_for_child(&mut child, Instant::now() + PODMAN_KILL_WAIT);
            let _ = fs::remove_file(&cidfile);
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "piped stderr",
            ))
            .context("taking podman stderr");
        };
        // Drain through buffers instead of joining: a grandchild that
        // inherited the pipe keeps it open after the container exits,
        // and an unbounded join would hang the run past the deadline.
        // Known bound: after `collect_output`'s grace expires, a drain
        // thread blocked on a grandchild-held pipe lingers (with its
        // file descriptor) until the grandchild closes it; threads
        // accumulate only in that pathological case and never block
        // scoring.
        let stdout_buffer = Arc::new(DrainBuffer::new());
        let stdout_thread = std::thread::spawn({
            let buffer = Arc::clone(&stdout_buffer);
            move || drain_into(stdout_handle, buffer)
        });
        let stderr_buffer = Arc::new(DrainBuffer::new());
        let stderr_thread = std::thread::spawn({
            let buffer = Arc::clone(&stderr_buffer);
            move || drain_into(stderr_handle, buffer)
        });
        // Detached: a stalled drain must never block scoring (see
        // `collect_output`).
        let _ = (stdout_thread, stderr_thread);

        // `checked_add` guard: timeouts come from bounded constants, but
        // a near-max `Duration` must not panic the executor. The fallback
        // caps an overflowing deadline at `MAX_EXECUTOR_DEADLINE`.
        let deadline = Instant::now()
            .checked_add(spec.timeout)
            .unwrap_or_else(|| Instant::now() + MAX_EXECUTOR_DEADLINE);
        // Remember whether any container id was ever observed: a
        // 125 exit with an id means a created container ran;
        // without one it means podman failed to start it.
        // (126/127 are start failures either way.)
        let mut saw_id = false;
        let outcome = loop {
            if !saw_id && let Ok(id) = fs::read_to_string(&cidfile) {
                saw_id = !id.trim().is_empty();
            }
            match child.try_wait() {
                Err(error) => {
                    let _ = child.kill();
                    wait_for_child(&mut child, Instant::now() + PODMAN_KILL_WAIT);
                    let _ = fs::remove_file(&cidfile);
                    return Err(error).context("polling podman run");
                }
                Ok(Some(status)) => {
                    // Each stream gets its own drain grace, so a
                    // stalled stdout cannot eat stderr's window.
                    // Podman error statuses: 126/127 (cannot
                    // invoke/find) are always a start failure;
                    // 125 (create/engine) is one only when no
                    // container id was ever observed, since a
                    // created container may itself exit 125.
                    // Residual ambiguity: a container
                    // created and removed entirely within one 1 ms
                    // poll is indistinguishable from a start failure.
                    let saw_id = saw_id
                        || fs::read_to_string(&cidfile).is_ok_and(|id| !id.trim().is_empty());
                    if podman_command_not_found(status.code())
                        || (!saw_id && podman_failed_to_start(status.code()))
                    {
                        let _ = fs::remove_file(&cidfile);
                        return Err(anyhow::anyhow!(
                            "podman failed to start a container for {}",
                            spec.program
                        ));
                    }
                    break ExecOutcome {
                        status: status.code(),
                        stdout: collect_output(&stdout_buffer, Instant::now() + OUTPUT_DRAIN_GRACE),
                        stderr: collect_output(&stderr_buffer, Instant::now() + OUTPUT_DRAIN_GRACE),
                        timed_out: false,
                        kill_unconfirmed: false,
                    };
                }
                Ok(None) if Instant::now() >= deadline => {
                    // The escalation deadline bounds the kill
                    // stages; output collection gets a fresh grace
                    // after escalation returns, since the final
                    // kill stage may extend past it.
                    let escalation_deadline = Instant::now() + OUTPUT_DRAIN_GRACE;
                    // The cidfile is read by `timeout_kill` to find
                    // the container to kill; it is removed only
                    // after escalation returns (or below, on the
                    // error returns).
                    let (resolution, escalation_saw_id) =
                        timeout_kill(&mut child, &cidfile, escalation_deadline);
                    match resolution {
                        // Killed and Unconfirmed both report a
                        // timeout with no exit status.
                        TimeoutResolution::Killed | TimeoutResolution::Unconfirmed => {
                            if matches!(resolution, TimeoutResolution::Unconfirmed) {
                                eprintln!(
                                    "warning: timed out and the kill was not confirmed; proceeding with a timed-out result"
                                );
                            }
                            // One shared drain deadline for both
                            // streams after escalation, so the
                            // timeout path overshoots the
                            // escalation deadline by at most
                            // one `OUTPUT_DRAIN_GRACE`.
                            let drain_deadline = Instant::now() + OUTPUT_DRAIN_GRACE;
                            break ExecOutcome {
                                status: None,
                                stdout: collect_output(&stdout_buffer, drain_deadline),
                                stderr: collect_output(&stderr_buffer, drain_deadline),
                                timed_out: true,
                                kill_unconfirmed: matches!(
                                    resolution,
                                    TimeoutResolution::Unconfirmed
                                ),
                            };
                        }
                        TimeoutResolution::Exited(code) => {
                            // The container finished on its own
                            // just past the deadline: report the
                            // real result, not a timeout or a
                            // spawn failure.
                            if podman_command_not_found(code)
                                || (!saw_id && !escalation_saw_id && podman_failed_to_start(code))
                            {
                                let _ = fs::remove_file(&cidfile);
                                return Err(anyhow::anyhow!(
                                    "podman failed to start a container for {}",
                                    spec.program
                                ));
                            }
                            break ExecOutcome {
                                status: code,
                                stdout: collect_output(
                                    &stdout_buffer,
                                    Instant::now() + OUTPUT_DRAIN_GRACE,
                                ),
                                stderr: collect_output(
                                    &stderr_buffer,
                                    Instant::now() + OUTPUT_DRAIN_GRACE,
                                ),
                                timed_out: false,
                                kill_unconfirmed: false,
                            };
                        }
                        TimeoutResolution::NoContainer => {
                            let _ = fs::remove_file(&cidfile);
                            return Err(anyhow::anyhow!(
                                "podman did not create a container for {} before the timeout",
                                spec.program
                            ));
                        }
                    }
                }
                Ok(None) => std::thread::sleep(CIDFILE_POLL_INTERVAL),
            }
        };
        let _ = fs::remove_file(&cidfile);
        Ok(outcome)
    }
}

/// Whether every path in `spec` and `cidfile` can be rendered
/// into a `podman -v`/`-w` string without lossy conversion.
fn renderable_paths(spec: &ExecSpec, cidfile: &Path) -> Result<(), PathBuf> {
    let ok =
        |path: &Path| path.is_absolute() && path.to_str().is_some_and(|text| !text.contains(':'));
    if !ok(&spec.cwd) {
        return Err(spec.cwd.clone());
    }
    if !ok(cidfile) {
        return Err(cidfile.to_path_buf());
    }
    for mount in &spec.mounts {
        if !ok(&mount.host) {
            return Err(mount.host.clone());
        }
        if !ok(&mount.container) {
            return Err(mount.container.clone());
        }
    }
    Ok(())
}

/// Unique cidfile path for one container run: pid, a process-wide
/// counter, and a nanosecond timestamp, so concurrent runs in one
/// process never share a cidfile.
fn cidfile_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    std::env::temp_dir().join(format!(
        "polyglot-bench-cid-{}-{}-{nanos}.cid",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Exit 125 is Podman's create/engine failure: a start failure
/// only when no container id was ever observed (a created
/// container that itself exits 125 reports its real status).
pub(crate) fn podman_failed_to_start(code: Option<i32>) -> bool {
    code == Some(125)
}

/// Exits 126/127 are Podman's cannot-invoke / cannot-find: the
/// container was created but its program was missing or not
/// executable. Always a start failure, whether or not the id
/// was seen; a program deliberately exiting 126/127 is
/// indistinguishable and also reported as one.
pub(crate) fn podman_command_not_found(code: Option<i32>) -> bool {
    matches!(code, Some(126 | 127))
}

/// Outcome of escalating a timed-out `podman run`.
enum TimeoutResolution {
    /// The container was killed and the client reaped.
    Killed,
    /// The client exited on its own during escalation.
    Exited(Option<i32>),
    /// The container was killed, but the client was not reaped
    /// within the escalation deadline.
    Unconfirmed,
    /// No container id ever appeared and the client is still running.
    NoContainer,
}

/// Poll for the container id in `cidfile` until `deadline`,
/// checking `child` each round. `Ok(Some(id))` when the id
/// appears, `Ok(None)` when the deadline passes with the child
/// still running, `Err(code)` when the child exits first (a
/// natural finish, not a killable container).
fn wait_for_container_id(
    child: &mut std::process::Child,
    cidfile: &Path,
    deadline: Instant,
) -> Result<Option<String>, Option<i32>> {
    while Instant::now() < deadline {
        // Cidfile first: a container created and removed within
        // one poll interval must still be observed as started.
        if let Ok(id) = fs::read_to_string(cidfile) {
            let id = id.trim();
            if !id.is_empty() {
                return Ok(Some(id.to_string()));
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(status.code());
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    // The child may have exited in the final poll interval;
    // report its real result rather than a missing container.
    if let Ok(id) = fs::read_to_string(cidfile) {
        let id = id.trim();
        if !id.is_empty() {
            return Ok(Some(id.to_string()));
        }
    }
    if let Ok(Some(status)) = child.try_wait() {
        return Err(status.code());
    }
    Ok(None)
}

/// What `podman_kill` established about its signal.
enum KillResult {
    /// The kill client exited successfully: the signal landed.
    Confirmed,
    /// The kill client was spawned but its result is unknown
    /// (hung or errored): the signal may have been delivered.
    Sent,
    /// No kill client was started or the kill did not land:
    /// spawn failure, deadline already passed, or the kill
    /// client exited non-zero (e.g. the container was gone).
    NotSent,
}

/// Kill `id` with `signal` (`None` = Podman's default, SIGKILL).
/// Bounded by `deadline` and `PODMAN_KILL_WAIT`, whichever comes
/// first; if the deadline has already passed, no kill client is
/// started. Callers poll the `podman run` child themselves.
fn podman_kill(id: &str, signal: Option<&str>, deadline: Instant) -> KillResult {
    let kill_deadline = deadline.min(Instant::now() + PODMAN_KILL_WAIT);
    if Instant::now() >= kill_deadline {
        return KillResult::NotSent;
    }
    let mut command = Command::new("podman");
    command.arg("kill");
    if let Some(signal) = signal {
        command.args(["--signal", signal]);
    }
    let Ok(mut kill_child) = command
        .arg(id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return KillResult::NotSent;
    };
    while Instant::now() < kill_deadline {
        match kill_child.try_wait() {
            Ok(Some(status)) => {
                // A non-zero kill-client exit is Podman reporting
                // the kill did not land (e.g. the container is
                // already gone), so classify by exit kind.
                return if status.success() {
                    KillResult::Confirmed
                } else {
                    KillResult::NotSent
                };
            }
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(_) => {
                let _ = kill_child.kill();
                wait_for_child(&mut kill_child, kill_deadline);
                return KillResult::Sent;
            }
        }
    }
    let _ = kill_child.kill();
    wait_for_child(&mut kill_child, Instant::now() + PODMAN_KILL_WAIT);
    KillResult::Sent
}

/// One escalation stage: send `signal` to container `id` and
/// wait for the `podman run` child to exit within `deadline`.
/// `Some(Killed)` when any kill has been sent or confirmed and
/// the child exited — any exit code counts, since a TERM
/// handler may exit 0; `Some(Exited(code))` when the child
/// exited with a non-signal code and no kill was sent;
/// `None` to escalate to the next stage.
fn kill_stage(
    child: &mut std::process::Child,
    id: &str,
    signal: Option<&str>,
    deadline: Instant,
    kill_sent: &mut bool,
    kill_confirmed: &mut bool,
) -> Option<TimeoutResolution> {
    match podman_kill(id, signal, deadline) {
        KillResult::Confirmed => {
            *kill_sent = true;
            *kill_confirmed = true;
            if wait_for_child(child, deadline) {
                return Some(TimeoutResolution::Killed);
            }
            // Delivered but the client has not exited yet:
            // escalate rather than wait out the deadline a
            // second time.
            return None;
        }
        KillResult::Sent => {
            *kill_sent = true;
        }
        KillResult::NotSent => {}
    }
    // The kill was unconfirmed (it may still have been delivered),
    // or the child exited on its own. Classification comes from
    // the kill record, never the exit code alone: see
    // `final_reap_resolution`.
    child
        .try_wait()
        .is_ok_and(|status| status.is_some())
        .then(|| final_reap_resolution(child, *kill_confirmed, *kill_sent))
}

/// Classify the `podman run` client after the harness killed it
/// with SIGKILL, or after a kill stage's wait. `timed_out` comes
/// only from the harness's kill record, never from the exit
/// code: a kill is `Killed` only when a `podman kill` was
/// confirmed; an unconfirmed kill, a signal exit with no kill
/// sent, and a signal-less client death are all `Unconfirmed`.
/// Only a plain exit code with no kill sent is a natural
/// finish (`Exited`).
fn final_reap_resolution(
    child: &mut std::process::Child,
    kill_confirmed: bool,
    kill_sent: bool,
) -> TimeoutResolution {
    match child.try_wait() {
        Ok(Some(_status)) if kill_confirmed => TimeoutResolution::Killed,
        Ok(Some(_status)) if kill_sent => TimeoutResolution::Unconfirmed,
        Ok(Some(status)) => match status.code() {
            Some(137 | 143) | None => TimeoutResolution::Unconfirmed,
            Some(code) => TimeoutResolution::Exited(Some(code)),
        },
        _ => TimeoutResolution::Unconfirmed,
    }
}

/// Escalate a timed-out run within `deadline`: TERM the container,
/// then SIGKILL, then kill the `podman run` client itself if it
/// still lingers, then one last SIGKILL with a fresh grace.
/// A failed kill escalates immediately rather than waiting out
/// the grace. Stages share `deadline` except that a late
/// container id extends it, so TERM and SIGKILL each keep a
/// live window.
fn timeout_kill(
    child: &mut std::process::Child,
    cidfile: &Path,
    deadline: Instant,
) -> (TimeoutResolution, bool) {
    let id = match wait_for_container_id(child, cidfile, deadline) {
        Ok(Some(id)) => Some(id),
        Ok(None) => {
            // No id by the deadline and the child is still running:
            // creation failed or is stuck; stop the client and
            // report a missing container.
            if let Ok(Some(status)) = child.try_wait() {
                return (TimeoutResolution::Exited(status.code()), false);
            }
            let _ = child.kill();
            let reaped = wait_for_child(child, Instant::now() + OUTPUT_DRAIN_GRACE);
            // Re-read after the kill: creation may have completed
            // concurrently with it. If the child exited on its
            // own during the reap, report its real result.
            if let Ok(Some(status)) = child.try_wait()
                && status.code().is_some()
            {
                return (TimeoutResolution::Exited(status.code()), false);
            }
            if let Ok(raw) = fs::read_to_string(cidfile) {
                let raw = raw.trim();
                if !raw.is_empty() {
                    Some(raw.to_string())
                } else if reaped {
                    // The client was reaped but no id is present:
                    // the container may have finished and `--rm`
                    // removed the cidfile during the reap.
                    // Uncertainty, not a missing container.
                    return (TimeoutResolution::Unconfirmed, false);
                } else {
                    // A client surviving SIGKILL for a full drain
                    // grace is in uninterruptible sleep; nothing
                    // in-process can help it, so report the
                    // missing container.
                    return (TimeoutResolution::NoContainer, false);
                }
            } else if reaped {
                return (TimeoutResolution::Unconfirmed, false);
            } else {
                return (TimeoutResolution::NoContainer, false);
            }
        }
        Err(code) => return (TimeoutResolution::Exited(code), false),
    };
    let Some(id) = id.as_deref() else {
        return (TimeoutResolution::NoContainer, false);
    };
    // The id was observed during escalation, so a 125 exit from
    // here is the container's own status, not a start failure.
    let saw_id = true;
    let mut kill_sent = false;
    let mut kill_confirmed = false;
    // Reserve `PODMAN_KILL_WAIT` for the SIGKILL stage. The id
    // may arrive just before `deadline`, so extend the window
    // when needed to keep both stages live.
    let now = Instant::now();
    let deadline = if deadline <= now + PODMAN_KILL_WAIT {
        now + PODMAN_KILL_WAIT * 2
    } else {
        deadline
    };
    // `deadline` is strictly past `now + PODMAN_KILL_WAIT` here,
    // so this subtraction cannot underflow.
    let term_deadline = deadline.checked_sub(PODMAN_KILL_WAIT).unwrap();
    if let Some(resolution) = kill_stage(
        child,
        id,
        Some("TERM"),
        term_deadline,
        &mut kill_sent,
        &mut kill_confirmed,
    ) {
        return (resolution, saw_id);
    }
    if let Some(resolution) = kill_stage(
        child,
        id,
        None,
        deadline,
        &mut kill_sent,
        &mut kill_confirmed,
    ) {
        return (resolution, saw_id);
    }
    let _ = child.kill();
    if wait_for_child(child, deadline) {
        return (
            final_reap_resolution(child, kill_confirmed, kill_sent),
            saw_id,
        );
    }
    // Hard cap for the last two stages: escalation never runs
    // more than one `PODMAN_KILL_WAIT` past `deadline`, so the
    // total overshoot past the spec timeout is bounded by the
    // escalation window plus this cap plus one drain grace.
    let hard_cap = deadline + PODMAN_KILL_WAIT;
    // One last SIGKILL with a fresh grace before giving up.
    let last_deadline = (Instant::now() + PODMAN_KILL_WAIT).min(hard_cap);
    if let Some(resolution) = kill_stage(
        child,
        id,
        None,
        last_deadline,
        &mut kill_sent,
        &mut kill_confirmed,
    ) {
        return (resolution, saw_id);
    }
    // One final client kill and bounded reap before giving up.
    let _ = child.kill();
    if wait_for_child(child, hard_cap) {
        return (
            final_reap_resolution(child, kill_confirmed, kill_sent),
            saw_id,
        );
    }
    // SIGKILL was attempted but the client was not reaped within
    // the deadline; surface the uncertainty instead of claiming
    // the kill succeeded.
    (TimeoutResolution::Unconfirmed, saw_id)
}

/// Poll `child` until it exits or `deadline` passes; `true` if it exited.
fn wait_for_child(child: &mut std::process::Child, deadline: Instant) -> bool {
    while Instant::now() < deadline {
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            return true;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    false
}

impl Executor for PodmanExecutor {
    fn run(&self, spec: &ExecSpec) -> Result<ExecOutcome> {
        self.run_container(spec)
    }
}

/// Shared, capped drain target for one child stream.
///
/// Drain threads append chunk by chunk (trimming the tail past
/// `MAX_DRAIN_BYTES`) and signal completion on the condvar, so
/// `collect_output` can snapshot whatever arrived before its grace
/// window expires instead of discarding a stream whose EOF was
/// delayed by a grandchild holding the pipe.
struct DrainBuffer {
    bytes: Mutex<Vec<u8>>,
    done: Mutex<bool>,
    cv: Condvar,
}

impl DrainBuffer {
    fn new() -> Self {
        Self {
            bytes: Mutex::new(Vec::new()),
            done: Mutex::new(false),
            cv: Condvar::new(),
        }
    }
}

/// Drain `reader` into `buffer` until EOF or error, trimming the
/// tail past `MAX_DRAIN_BYTES` after each chunk.
fn drain_into<R: Read>(mut reader: R, buffer: Arc<DrainBuffer>) {
    let mut chunk = [0u8; DRAIN_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
            Ok(n) => {
                let mut bytes = buffer
                    .bytes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                bytes.extend_from_slice(&chunk[..n]);
                if bytes.len() > MAX_DRAIN_BYTES {
                    let excess = bytes.len() - MAX_DRAIN_BYTES;
                    bytes.drain(..excess);
                }
            }
        }
    }
    let mut done = buffer
        .done
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *done = true;
    buffer.cv.notify_all();
}

/// Snapshot `buffer` once its drain thread signals completion, or
/// at `deadline` — whichever comes first. Output already streamed
/// into the buffer is preserved when the grace window expires.
fn collect_output(buffer: &DrainBuffer, deadline: Instant) -> String {
    let mut done = buffer
        .done
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !*done {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            break;
        }
        let (guard, result) = buffer
            .cv
            .wait_timeout(done, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        done = guard;
        if result.timed_out() {
            break;
        }
    }
    drop(done);
    let bytes = buffer
        .bytes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Drain a reader fully and return its (capped) contents. Thin
/// wrapper over the shared-buffer machinery for unit tests.
#[cfg(test)]
#[must_use]
pub(crate) fn drain<R: Read>(reader: R) -> String {
    let buffer = Arc::new(DrainBuffer::new());
    drain_into(reader, Arc::clone(&buffer));
    collect_output(&buffer, Instant::now() + OUTPUT_DRAIN_GRACE)
}

/// One step of a native test command, run relative to the score copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandStep {
    pub program: &'static str,
    pub args: &'static [&'static str],
    /// Subdirectory of the score copy to run in (`None` = the copy itself).
    pub cwd_rel: Option<&'static str>,
}

/// The native test command for `language`, as ordered steps. `None` for an
/// unknown language.
#[must_use]
pub fn native_test_command(language: &str) -> Option<Vec<CommandStep>> {
    let step = |program: &'static str, args: &'static [&'static str]| CommandStep {
        program,
        args,
        cwd_rel: None,
    };
    Some(match language {
        "python" => vec![step(
            "python3",
            &["-m", "pytest", "-rA", "-p", "no:cacheprovider"],
        )],
        "go" => vec![step("go", &["test", "-v", "./..."])],
        "rust" => vec![step(
            "cargo",
            &["test", "--offline", "--", "--include-ignored"],
        )],
        "javascript" => vec![step("npm", &["test", "--silent"])],
        "java" => vec![step(
            "gradle",
            &["test", "--offline", "--no-daemon", "--console=plain"],
        )],
        "cpp" => vec![
            CommandStep {
                program: "cmake",
                args: &["-DEXERCISM_RUN_ALL_TESTS=1", "-G", "Unix Makefiles", ".."],
                cwd_rel: Some("build"),
            },
            CommandStep {
                program: "make",
                args: &[],
                cwd_rel: Some("build"),
            },
        ],
        _ => return None,
    })
}

impl CommandStep {
    /// Bare command text, without any `cd` prefix.
    ///
    /// Arguments containing whitespace or shell metacharacters are
    /// single-quoted, so the rendered line (the `AGENTS.md` local
    /// test command) runs identically to the argv-based scoring
    /// spawn: `-G 'Unix Makefiles'`, not `-G Unix Makefiles`.
    #[must_use]
    pub fn command(&self) -> String {
        if self.args.is_empty() {
            self.program.to_string()
        } else {
            format!(
                "{} {}",
                self.program,
                self.args
                    .iter()
                    .map(|arg| shell_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
    }
}

/// Single-quote `arg` when it contains whitespace or shell
/// metacharacters; embedded single quotes become `'\\''`.
fn shell_quote(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || "'\"$`\\!|&;<>*?~#()[]{}".contains(c))
    {
        format!("'{}'", arg.replace('\'', "'\\''"))
    } else {
        arg.to_string()
    }
}

/// Result of scoring one exercise.
#[derive(Debug, Clone, Default)]
pub struct ScoreOutcome {
    pub passed: bool,
    /// Exit status of the last step, or `None` when it was killed.
    pub test_exit: Option<i32>,
    pub test_timed_out: bool,
    /// Combined stdout+stderr of all steps, in order.
    pub output: String,
    /// A scoring kill was never confirmed; the scoring container
    /// may still be running.
    pub kill_unconfirmed: bool,
}

/// Basenames of build manifests and test-runner configuration. Edits
/// to these never reach scoring: an agent rewriting one could change
/// what the pristine test run executes, so `pass` would no longer
/// mean "the pristine suite passes against the agent's solution".
/// Agent-created files with these names are likewise left out; only
/// declared solution files and new helper files are overlaid.
pub(crate) const MANIFEST_BASENAMES: &[&str] = &[
    "Cargo.toml",
    "CMakeLists.txt",
    "package.json",
    "pyproject.toml",
    "pytest.ini",
    "build.gradle",
    "settings.gradle",
    "gradle.properties",
    "go.mod",
    "go.sum",
    "go.work",
    "go.work.sum",
    "build.rs",
    "conftest.py",
    // Auto-imported at interpreter startup; a planted hook could
    // patch pytest before collection and fake a pass.
    "sitecustomize.py",
    "usercustomize.py",
    "Cargo.lock",
    "package-lock.json",
    "gradle.lockfile",
    "Makefile",
];

/// Whether a relative path looks like a test file by name or
/// location. New files matching these shapes must never reach
/// scoring: a planted `*_test.go` (e.g. a `TestMain` that exits 0)
/// would suppress the pristine suite. Trade-off: the check is
/// purely name-based, so a legitimate non-test helper named
/// `test_helper.py`, `helper_test.go`, or `FooTest.java` is also
/// refused and its try scores as a false negative. Content
/// inspection was rejected to keep the guard deterministic and
/// cheap; Exercism exercises rarely need such helper names.
#[must_use]
fn is_test_shaped(relative: &Path) -> bool {
    if relative.components().any(|component| {
        let name = component.as_os_str();
        name == "tests" || name == "test" || name == "__tests__"
    }) {
        return true;
    }
    let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.ends_with("_test.go")
        || name.ends_with("_test.rs")
        || name.ends_with("_test.cpp")
        || name.ends_with("_test.c")
        || name.ends_with("_test.py")
        || name.ends_with("Test.java")
        || name.ends_with("Tests.java")
        || name.ends_with("TestCase.java")
        || name
            .strip_suffix(".java")
            .is_some_and(|stem| stem.starts_with("Test"))
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
}

/// Whether `name` is a test-runner configuration file that can
/// restrict which tests a native command runs. A planted
/// `jest.config.js` (e.g. a `testMatch` selecting only a passing
/// helper) or `tox.ini`/`setup.cfg` `addopts` restriction would
/// make scoring pass against the agent's chosen tests, not the
/// pristine suite.
fn is_test_runner_config(name: &str) -> bool {
    name.starts_with("jest.config.")
        || name.starts_with("babel.config.")
        || matches!(name, ".babelrc" | "tox.ini" | "setup.cfg")
}

/// Whether `relative` is a Cargo config under a `.cargo/` directory
/// (e.g. `.cargo/config.toml`), which can redirect builds and test
/// discovery away from the pristine suite.
fn is_cargo_config(relative: &Path) -> bool {
    let mut components = relative.components();
    components
        .next()
        .is_some_and(|first| first.as_os_str() == ".cargo")
        && relative
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("config"))
}

/// Whether `relative` is a Python startup-hook file (`.pth`).
/// Site executes `.pth` lines at interpreter startup, so a planted
/// one can patch pytest before collection — the same class as
/// `sitecustomize.py`.
fn is_startup_hook(relative: &Path) -> bool {
    relative.extension().is_some_and(|ext| ext == "pth")
}

/// Whether `path` is a Go file declaring `func init(`. Such a
/// declaration runs before the pristine test suite; a new helper
/// with one must not reach scoring.
fn is_go_init_hook(path: &Path) -> bool {
    if path.extension().is_some_and(|ext| ext != "go") {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(content) = std::str::from_utf8(&bytes) else {
        return false;
    };
    // `func init(`, `func init ()`, `func init  (`, ...: any
    // whitespace between the tokens. A hand-rolled scan keeps the
    // check dependency-free and line-local like the other guards.
    content.split_inclusive('\n').any(|line| {
        let bytes = line.as_bytes();
        let mut start = 0;
        while let Some(rel) = line[start..].find("func") {
            let idx = start + rel;
            let prev_ok =
                idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
            let mut rest = &bytes[idx + 4..];
            let mut ok = prev_ok;
            if ok {
                while rest.first().is_some_and(u8::is_ascii_whitespace) {
                    rest = &rest[1..];
                }
                ok = rest.starts_with(b"init")
                    && rest
                        .get(4)
                        .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
            }
            if ok {
                let mut after = &rest[4..];
                while after.first().is_some_and(u8::is_ascii_whitespace) {
                    after = &after[1..];
                }
                if after.first() == Some(&b'(') {
                    return true;
                }
            }
            start = idx + 4;
        }
        false
    })
}

/// Whether `relative` is a new Python module shadowing a stdlib
/// top-level name. Exercism's pytest run puts the exercise root on
/// `sys.path`, so a planted `json.py` or `os.py` is imported before
/// the exercise code and can patch stdlib behavior used by both
/// solution and tests — the same startup-hook class as
/// `sitecustomize.py`. Only *new* files are checked: a declared
/// solution file or an existing pristine file is already trusted.
/// Both the file stem (`json.py`) and any parent directory name
/// (`json/__init__.py`, `json/sub/mod.py`) are checked: a new
/// package directory named after a stdlib module shadows it just
/// as surely as a top-level module file does.
#[must_use]
fn is_stdlib_shadow(relative: &Path) -> bool {
    let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".py") else {
        return false;
    };
    if PYTHON_STDLIB_MODULES.contains(&stem) {
        return true;
    }
    relative.parent().is_some_and(|parent| {
        parent.components().any(|component| {
            PYTHON_STDLIB_MODULES.contains(&component.as_os_str().to_str().unwrap_or(""))
        })
    })
}

/// Top-level names from `CPython`'s `sys.stdlib_module_names`,
/// used by [`is_stdlib_shadow`]. Regenerate from the target
/// interpreter with `python3 -c` printing the sorted set; omitting
/// an obscure module only leaves that one shadowable, while
/// a false positive would block a legitimate helper of the same
/// name — no stdlib module shares a name with an exercise helper in
/// practice.
pub(crate) const PYTHON_STDLIB_MODULES: &[&str] = &[
    "__future__",
    "_abc",
    "_aix_support",
    "_android_support",
    "_apple_support",
    "_ast",
    "_ast_unparse",
    "_asyncio",
    "_bisect",
    "_blake2",
    "_bz2",
    "_codecs",
    "_codecs_cn",
    "_codecs_hk",
    "_codecs_iso2022",
    "_codecs_jp",
    "_codecs_kr",
    "_codecs_tw",
    "_collections",
    "_collections_abc",
    "_colorize",
    "_compat_pickle",
    "_contextvars",
    "_csv",
    "_ctypes",
    "_curses",
    "_curses_panel",
    "_datetime",
    "_dbm",
    "_decimal",
    "_elementtree",
    "_frozen_importlib",
    "_frozen_importlib_external",
    "_functools",
    "_gdbm",
    "_hashlib",
    "_heapq",
    "_hmac",
    "_imp",
    "_interpchannels",
    "_interpqueues",
    "_interpreters",
    "_io",
    "_ios_support",
    "_json",
    "_locale",
    "_lsprof",
    "_lzma",
    "_markupbase",
    "_md5",
    "_multibytecodec",
    "_multiprocessing",
    "_opcode",
    "_opcode_metadata",
    "_operator",
    "_osx_support",
    "_overlapped",
    "_pickle",
    "_posixshmem",
    "_posixsubprocess",
    "_py_abc",
    "_py_warnings",
    "_pydatetime",
    "_pydecimal",
    "_pyio",
    "_pylong",
    "_pyrepl",
    "_queue",
    "_random",
    "_remote_debugging",
    "_scproxy",
    "_sha1",
    "_sha2",
    "_sha3",
    "_signal",
    "_sitebuiltins",
    "_socket",
    "_sqlite3",
    "_sre",
    "_ssl",
    "_stat",
    "_statistics",
    "_string",
    "_strptime",
    "_struct",
    "_suggestions",
    "_symtable",
    "_sysconfig",
    "_thread",
    "_threading_local",
    "_tkinter",
    "_tokenize",
    "_tracemalloc",
    "_types",
    "_typing",
    "_uuid",
    "_warnings",
    "_weakref",
    "_weakrefset",
    "_winapi",
    "_wmi",
    "_zoneinfo",
    "_zstd",
    "abc",
    "annotationlib",
    "antigravity",
    "argparse",
    "array",
    "ast",
    "asyncio",
    "atexit",
    "base64",
    "bdb",
    "binascii",
    "bisect",
    "builtins",
    "bz2",
    "cProfile",
    "calendar",
    "cmath",
    "cmd",
    "code",
    "codecs",
    "codeop",
    "collections",
    "colorsys",
    "compileall",
    "compression",
    "concurrent",
    "configparser",
    "contextlib",
    "contextvars",
    "copy",
    "copyreg",
    "csv",
    "ctypes",
    "curses",
    "dataclasses",
    "datetime",
    "dbm",
    "decimal",
    "difflib",
    "dis",
    "doctest",
    "email",
    "encodings",
    "ensurepip",
    "enum",
    "errno",
    "faulthandler",
    "fcntl",
    "filecmp",
    "fileinput",
    "fnmatch",
    "fractions",
    "ftplib",
    "functools",
    "gc",
    "genericpath",
    "getopt",
    "getpass",
    "gettext",
    "glob",
    "graphlib",
    "grp",
    "gzip",
    "hashlib",
    "heapq",
    "hmac",
    "html",
    "http",
    "idlelib",
    "imaplib",
    "importlib",
    "inspect",
    "io",
    "ipaddress",
    "itertools",
    "json",
    "keyword",
    "linecache",
    "locale",
    "logging",
    "lzma",
    "mailbox",
    "marshal",
    "math",
    "mimetypes",
    "mmap",
    "modulefinder",
    "msvcrt",
    "multiprocessing",
    "netrc",
    "nt",
    "ntpath",
    "nturl2path",
    "numbers",
    "opcode",
    "operator",
    "optparse",
    "os",
    "pathlib",
    "pdb",
    "pickle",
    "pickletools",
    "pkgutil",
    "platform",
    "plistlib",
    "poplib",
    "posix",
    "posixpath",
    "pprint",
    "profile",
    "pstats",
    "pty",
    "pwd",
    "py_compile",
    "pyclbr",
    "pydoc",
    "pydoc_data",
    "pyexpat",
    "queue",
    "quopri",
    "random",
    "re",
    "readline",
    "reprlib",
    "resource",
    "rlcompleter",
    "runpy",
    "sched",
    "secrets",
    "select",
    "selectors",
    "shelve",
    "shlex",
    "shutil",
    "signal",
    "site",
    "smtplib",
    "socket",
    "socketserver",
    "sqlite3",
    "sre_compile",
    "sre_constants",
    "sre_parse",
    "ssl",
    "stat",
    "statistics",
    "string",
    "stringprep",
    "struct",
    "subprocess",
    "symtable",
    "sys",
    "sysconfig",
    "syslog",
    "tabnanny",
    "tarfile",
    "tempfile",
    "termios",
    "textwrap",
    "this",
    "threading",
    "time",
    "timeit",
    "tkinter",
    "token",
    "tokenize",
    "tomllib",
    "trace",
    "traceback",
    "tracemalloc",
    "tty",
    "turtle",
    "turtledemo",
    "types",
    "typing",
    "unicodedata",
    "unittest",
    "urllib",
    "uuid",
    "venv",
    "warnings",
    "wave",
    "weakref",
    "webbrowser",
    "winreg",
    "winsound",
    "wsgiref",
    "xml",
    "xmlrpc",
    "zipapp",
    "zipfile",
    "zipimport",
    "zlib",
    "zoneinfo",
];

/// Whether any existing component of `target` below `root` is a
/// symlink. Uses `symlink_metadata`, which does not follow links.
fn target_ancestor_is_symlink(root: &Path, target: &Path) -> bool {
    let Ok(relative) = target.strip_prefix(root) else {
        return false;
    };
    let mut prefix = root.to_path_buf();
    for component in relative.components() {
        prefix.push(component.as_os_str());
        let Ok(metadata) = fs::symlink_metadata(&prefix) else {
            return false;
        };
        if metadata.file_type().is_symlink() {
            return true;
        }
    }
    false
}

/// Overlay the agent's solution and new helper files onto `score_dir`.
///
/// Test/example edits, manifest edits, hidden directories, and
/// session state never reach scoring, so a pass means the pristine
/// suite passes against the agent's solution.
///
/// # Errors
///
/// Returns an error when a file cannot be copied into `score_dir`.
fn overlay_changes(exercise: &Exercise, work_dir: &Path, score_dir: &Path) -> Result<()> {
    let mut excluded: Vec<&str> = exercise
        .test_files
        .iter()
        .chain(&exercise.example_files)
        .map(String::as_str)
        .collect();
    excluded.sort_unstable();
    let solution: std::collections::HashSet<&str> =
        exercise.solution_files.iter().map(String::as_str).collect();
    // Regular-file relative paths present in the work copy, for the
    // deletion pass below.
    let mut work_files: std::collections::HashSet<String> = std::collections::HashSet::new();
    for entry in WalkDir::new(work_dir) {
        // Fail on a walk error: `work_files` must be a complete
        // census before the deletion pass decides what the agent
        // removed, or a present file could be deleted by mistake.
        let entry = entry.context("walking work copy")?;
        if entry.file_type().is_symlink() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(work_dir) else {
            continue;
        };
        if relative
            .components()
            .any(|component| match component.as_os_str().to_str() {
                // Any dot-prefixed component (`.meta/`, `.venv/`,
                // `sub/.hidden/`, ...) is hidden/environment, not a
                // helper file: keep it out of the overlay.
                // Non-UTF-8 names use the first-byte rule, matching
                // `prepare`.
                Some(name) => name.starts_with('.'),
                None => component.as_os_str().as_encoded_bytes().first() == Some(&b'.'),
            })
        {
            continue;
        }
        // `node_modules/` is a symlink into the image's shared
        // /npm-install toolchain: writing through it would corrupt
        // Jest for every later JavaScript exercise in the run.
        // `vendor/` is a pre-resolved dependency tree: overlaying
        // into it would let the agent fake a pristine pass.
        if relative.components().next().is_some_and(|component| {
            let name = component.as_os_str();
            // `build/` (C++/Java) and `target/` (Rust) hold
            // agent-built artifacts: a stale CMakeCache or Gradle
            // up-to-date state overlaid into the score copy would
            // fail correct solutions or skip test execution.
            name == "node_modules"
                || name == "vendor"
                || name == "build"
                || name == "target"
                || name == "buildSrc"
        }) {
            continue;
        }
        // Lossy keys keep non-UTF-8 names in the same bookkeeping
        // as the deletion pass, instead of dropping them here and
        // there asymmetrically.
        let relative_str = relative.to_string_lossy().into_owned();
        if excluded.binary_search(&relative_str.as_str()).is_ok() {
            continue;
        }
        // `symlink_metadata` does not follow links: an agent-planted
        // symlink to a pristine example file must not leak into scoring.
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        work_files.insert(relative_str.clone());
        let pristine = exercise.dir.join(relative);
        // A pristine directory at this path (the agent replaced it
        // with a file) cannot be overlaid: `fs::read` would fail
        // just like for a missing file, and `fs::copy` onto the
        // pristine score directory would abort the score.
        let pristine_meta = fs::symlink_metadata(&pristine).ok();
        let pristine_is_file = pristine_meta
            .as_ref()
            .is_some_and(std::fs::Metadata::is_file);
        if pristine_meta.is_some() && !pristine_is_file {
            continue;
        }
        // An unreadable pristine starter must never be treated as
        // agent-authored: skip it rather than letting an agent edit
        // to a non-solution file leak into the score copy.
        let pristine_bytes = if pristine_is_file {
            match fs::read(&pristine) {
                Ok(bytes) => Some(bytes),
                Err(_) => continue,
            }
        } else {
            None
        };
        let is_new = pristine_bytes.is_none();
        // Only declared solution files and new helper files reach
        // scoring; differing files that exist in the pristine
        // checkout (manifests, other starter files) stay pristine.
        // New test-shaped files are excluded too: a planted
        // `*_test.go` (e.g. a `TestMain` that exits 0) would
        // suppress the pristine suite.
        if !solution.contains(relative_str.as_str()) {
            let is_manifest = relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    MANIFEST_BASENAMES.contains(&name) || is_test_runner_config(name)
                });
            if !is_new
                || is_manifest
                || is_test_shaped(relative)
                || is_cargo_config(relative)
                || is_stdlib_shadow(relative)
                || is_startup_hook(relative)
            {
                continue;
            }
        }
        let changed = match pristine_bytes {
            None => true, // new file the agent created
            Some(pristine_bytes) => {
                fs::read(entry.path()).map_or(true, |bytes| bytes != pristine_bytes)
            }
        };
        if !changed {
            continue;
        }
        // A new Go file with `func init(` runs before the pristine
        // suite and can suppress it (e.g. `os.Exit(0)`); declared
        // solution files are trusted, new helpers are not.
        if is_new && is_go_init_hook(entry.path()) {
            continue;
        }
        let target = score_dir.join(relative);
        // Refuse to copy through a symlink in the score copy: an
        // agent-planted link must not redirect a write into a
        // shared directory.
        if target_ancestor_is_symlink(score_dir, &target) {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).context("creating overlay parent")?;
        }
        fs::copy(entry.path(), &target).context("overlaying changed file")?;
    }
    // Deletions: a solution file absent from the work copy was
    // deleted by the agent; grading must see the deletion, not
    // silently restore the pristine starter. Test/example, manifest,
    // and hidden paths stay pristine.
    for entry in WalkDir::new(&exercise.dir) {
        // Fail on a walk error: an incomplete pristine census
        // could delete a file the walk never saw.
        let entry = entry.context("walking pristine exercise")?;
        if entry.file_type().is_symlink() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(&exercise.dir) else {
            continue;
        };
        if relative
            .components()
            .any(|component| match component.as_os_str().to_str() {
                // Mirror the work-copy census: any dot-prefixed
                // component is hidden/environment, never a solution
                // file. Non-UTF-8 names use the first-byte rule,
                // matching `prepare`.
                Some(name) => name.starts_with('.'),
                None => component.as_os_str().as_encoded_bytes().first() == Some(&b'.'),
            })
        {
            continue;
        }
        // Same first-component exclusion as the work-copy census:
        // generated directories never enter `work_files`, so a
        // pristine solution file under one must not be deleted
        // merely for being absent from the census.
        if relative.components().next().is_some_and(|component| {
            let name = component.as_os_str();
            name == "node_modules"
                || name == "vendor"
                || name == "build"
                || name == "target"
                || name == "buildSrc"
        }) {
            continue;
        }
        // Same lossy key as the work-copy pass above.
        let relative_str = relative.to_string_lossy().into_owned();
        if excluded.binary_search(&relative_str.as_str()).is_ok()
            || work_files.contains(&relative_str)
            || !solution.contains(relative_str.as_str())
            || !entry.file_type().is_file()
        {
            continue;
        }
        let target = score_dir.join(relative);
        if target.is_file() {
            fs::remove_file(&target).context("overlaying deleted file")?;
        }
    }
    Ok(())
}

/// Resolve `path` for identity comparison: normalize `.`/`..`
/// spellings lexically, canonicalize the nearest existing ancestor
/// (resolving symlinks), and re-append the remaining components,
/// falling back to the normalized absolute path when nothing
/// canonicalizes. Two paths resolving to the same directory compare
/// equal even when one is a symlinked alias.
fn resolve_for_identity(path: &Path) -> PathBuf {
    // `std::path::absolute` preserves `.`/`..` spellings; normalize
    // lexically first so `…/demo/../demo/work` resolves like `work`.
    let absolute = std::path::absolute(path)
        .map(|p| respondami::config::normalize_lexically(&p))
        .unwrap_or_else(|_| path.to_path_buf());
    respondami::config::canonicalize_via_ancestor(&absolute).unwrap_or(absolute)
}

/// Prepare the score copy on the host.
///
/// A fresh pristine copy with the agent's changes overlaid, and
/// — for JavaScript — the `node_modules` link to the container
/// toolchain. Nothing here runs a test command, so the pristine
/// bench never needs to enter a container.
///
/// # Errors
///
/// Propagates I/O failures from preparing the pristine copy or
/// overlaying files, and rejects a `score_dir` that overlaps
/// `work_dir` (preparing would delete the work copy first).
pub fn prepare_score(exercise: &Exercise, work_dir: &Path, score_dir: &Path) -> Result<()> {
    // `prepare` removes `score_dir` wholesale before overlaying
    // `work_dir`; identical or nested directories would delete the
    // work copy (or gut it) before it could be overlaid. Resolve
    // symlinks through the nearest existing ancestor so a symlinked
    // alias cannot slip past the check.
    let score_resolved = resolve_for_identity(score_dir);
    let work_resolved = resolve_for_identity(work_dir);
    if score_resolved == work_resolved
        || score_resolved.starts_with(&work_resolved)
        || work_resolved.starts_with(&score_resolved)
    {
        anyhow::bail!(
            "score_dir {} must be disjoint from work_dir {}",
            score_dir.display(),
            work_dir.display()
        );
    }
    prepare(exercise, score_dir)?;
    overlay_changes(exercise, work_dir, score_dir)?;
    Ok(())
}

/// Score one exercise in a container.
///
/// Prepares the score copy on the host, then runs the language's
/// native test command in a container mounting only the score
/// copy. Agent edits to test files or build manifests therefore
/// never reach scoring.
///
/// # Errors
///
/// Propagates I/O failures from preparing the pristine copy or overlaying
/// files. Executor spawn failures and non-zero test exits are not
/// errors: they are recorded as a failed [`ScoreOutcome`].
pub fn score(
    exercise: &Exercise,
    work_dir: &Path,
    score_dir: &Path,
    executor: &dyn Executor,
) -> Result<ScoreOutcome> {
    prepare_score(exercise, work_dir, score_dir)?;

    let Some(steps) = native_test_command(&exercise.language) else {
        return Ok(ScoreOutcome {
            passed: false,
            test_exit: None,
            test_timed_out: false,
            kill_unconfirmed: false,
            output: format!("no native test command for {}", exercise.language),
        });
    };

    let mut outcome = ScoreOutcome::default();
    for step in &steps {
        // Steps run inside the container at `/work`, with the score
        // copy mounted there; step subdirectories (C++ `build/`) are
        // materialized by `prepare` on the host.
        let cwd = match step.cwd_rel {
            Some(rel) => Path::new("/work").join(rel),
            None => Path::new("/work").to_path_buf(),
        };
        let mut spec = ExecSpec::new(step.program, step.args, &cwd, SCORE_TIMEOUT);
        spec.no_network = true;
        spec.mounts = vec![Mount::new(score_dir, Path::new("/work"))];
        let result = match executor.run(&spec) {
            Ok(result) => result,
            Err(e) => {
                // Spawn failure (missing toolchain, bad cwd) is a failed
                // score, not an abort: record it and stop.
                outcome.output.push_str(&format!("{e:#}\n"));
                outcome.test_exit = None;
                return Ok(outcome);
            }
        };
        outcome.output.push_str(&result.stdout);
        outcome.output.push_str(&result.stderr);
        outcome.test_exit = result.status;
        outcome.test_timed_out = result.timed_out;
        outcome.kill_unconfirmed = result.kill_unconfirmed;
        if !result.succeeded() {
            return Ok(outcome);
        }
    }
    outcome.passed = true;
    Ok(outcome)
}

/// Fake executor for tests: replays queued outcomes in order, records every
/// spec, and defaults to exit 0 when the queue is empty.
#[cfg(test)]
#[derive(Debug)]
pub struct FakeExecutor {
    outcomes: Mutex<VecDeque<ExecOutcome>>,
    pub calls: Mutex<Vec<ExecSpec>>,
}

#[cfg(test)]
impl FakeExecutor {
    #[must_use]
    pub fn new(outcomes: Vec<ExecOutcome>) -> Self {
        Self {
            outcomes: Mutex::new(VecDeque::from(outcomes)),
            calls: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn ok() -> ExecOutcome {
        ExecOutcome {
            status: Some(0),
            ..Default::default()
        }
    }

    #[must_use]
    pub fn exit(code: i32) -> ExecOutcome {
        ExecOutcome {
            status: Some(code),
            ..Default::default()
        }
    }

    #[must_use]
    pub fn timed_out() -> ExecOutcome {
        ExecOutcome {
            status: None,
            timed_out: true,
            ..Default::default()
        }
    }
}

#[cfg(test)]
impl Executor for FakeExecutor {
    fn run(&self, spec: &ExecSpec) -> Result<ExecOutcome> {
        self.calls.lock().expect("calls lock").push(spec.clone());
        Ok(self
            .outcomes
            .lock()
            .expect("outcomes lock")
            .pop_front()
            .unwrap_or_else(Self::ok))
    }
}
