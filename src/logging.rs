//! File-based logging with rolling log rotation.
//!
//! Initializes `tracing` with a non-blocking rolling file appender under
//! `.respondami/logs/respondami.log`. Uses `OnceLock` to ensure initialization
//! happens exactly once, even if called multiple times.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tracing::subscriber::set_global_default;
use tracing_appender::rolling::{Rotation, RollingFileAppender};
use tracing_subscriber::EnvFilter;

/// Respondami data directory name (relative to CWD).
const RESPONDAMI_DIR: &str = ".respondami";
/// Logs subdirectory inside .respondami.
const LOGS_DIR: &str = "logs";
/// Log file name (without extension).
pub(crate) const LOG_FILE: &str = "respondami.log";
/// Number of rotated daily log files to keep (review M-16). Bounds disk
/// growth for long-lived installs; older files are pruned on rotation.
const MAX_LOG_FILES: usize = 7;

/// Global guard for the non-blocking rolling appender.
/// Kept alive so the rolling appender is never dropped while writes are in flight.
static LOG_GUARD: OnceLock<tracing_appender::non_blocking::WorkerGuard> = OnceLock::new();

/// Global SSE debug capture config (initialized once at startup).
static SSE_DEBUG: OnceLock<crate::sse_debug::SseDebugConfig> = OnceLock::new();

/// Get the active SSE debug config, if enabled.
#[must_use]
pub fn sse_debug_config() -> Option<&'static crate::sse_debug::SseDebugConfig> {
    SSE_DEBUG.get()
}

/// Set the SSE debug config for tests (no-op if already set).
///
/// `SSE_DEBUG` is a `OnceLock` set by `init()` at startup; in the test
/// process nothing else sets it, so the first test to call this wins.
#[cfg(test)]
pub(crate) fn set_sse_debug_for_test(config: crate::sse_debug::SseDebugConfig) {
    let _ = SSE_DEBUG.set(config);
}

/// Initialize file-based logging with daily rotation.
///
/// Creates `.respondami/logs/` in the current working directory and writes
/// structured log output to `respondami.log`. The appender rotates at
/// midnight, keeping at most `MAX_LOG_FILES` daily files (e.g.
/// `respondami.log.2026-06-26`).
///
/// Log level is controlled via the `RUST_LOG` environment variable.
/// When unset, the default is `info`. All levels (`debug`, `trace`, `off`)
/// are honored when the variable is set.
///
/// If the log directory cannot be created, falls back silently — the app
/// still runs without file logging.
pub fn init() {
    // Initialize SSE debug capture (env var: RESPONDAMI_SSE_DEBUG) FIRST:
    // no logging failure mode (missing dir, appender build) may disable it
    // (review M-1/pass-24, M-1/pass-25).
    if let Some(config) = crate::sse_debug::init() {
        let _ = SSE_DEBUG.set(config);
    }

    let log_dir = log_dir_path();

    // Ensure directory exists
    if let Err(e) = fs::create_dir_all(&log_dir) {
        eprintln!("Warning: cannot create log directory {log_dir:?}: {e}");
        return;
    }

    // Daily rolling appender: rotates at midnight, keeps MAX_LOG_FILES daily
    // files (review M-16 — pruning only runs when max_log_files is set).
    // Example: respondami.log.2026-06-26, respondami.log.2026-06-25, ...
    let rolling_appender = match RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE)
        .max_log_files(MAX_LOG_FILES)
        .build(&log_dir)
        .map_err(|e| eprintln!("Warning: cannot build rolling appender: {e}"))
    {
        Ok(appender) => appender,
        Err(()) => return,
    };

    // The appender prunes only on rotation events (midnight); a CLI that
    // restarts daily may never rotate, so prune stale files at startup too
    // (review M-1/pass-26).
    prune_old_logs(&log_dir);

    // Non-blocking writer to avoid blocking the main event loop.
    // `NonBlocking::new` returns a tuple of (writer, guard).
    let (non_blocking, _guard) = tracing_appender::non_blocking::NonBlocking::new(rolling_appender);

    // Build subscriber with env filter and non-blocking writer
    let env_filter = EnvFilter::builder()
        .with_default_directive(tracing::Level::INFO.into())
        .from_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let subscriber = tracing_subscriber::fmt::Subscriber::builder()
        .with_env_filter(env_filter)
        .with_writer(non_blocking)
        .with_ansi(false)
        .finish();

    if let Err(e) = set_global_default(subscriber) {
        eprintln!("Warning: cannot set tracing subscriber: {e}");
        return;
    }

    // Store the guard globally so the rolling appender is never dropped.
    // If init() is called multiple times, the guard is already set and this is a no-op.
    let _ = LOG_GUARD.set(_guard);
}

/// Format the panic payload, location, and a forced backtrace into a single
/// log message. Factored out of the panic hook so the formatting can be unit
/// tested without a live tracing subscriber.
#[must_use]
pub fn format_panic_info(info: &std::panic::PanicHookInfo<'_>) -> String {
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("<unnamed>");
    let (file, line, col) = info
        .location()
        .map(|l| (l.file(), l.line(), l.column()))
        .unwrap_or(("unknown", 0, 0));

    let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    };

    // `force_capture` works without RUST_BACKTRACE=1, giving a persistent,
    // backtraced record for post-hoc inspection.
    let backtrace = std::backtrace::Backtrace::force_capture();

    format!(
        "thread '{thread_name}' panicked at {file}:{line}:{col}\nmessage: {message}\nbacktrace:\n{backtrace}"
    )
}

/// Install a global panic hook that logs the panic payload, location, and
/// backtrace to the rolling file log, then calls the default hook for
/// immediate stderr feedback.
///
/// Call after [`init`] so the tracing subscriber is live. The hook is
/// installed only once; repeated calls are a no-op. The file log gives a
/// persistent, backtraced record; the default hook keeps live terminal
/// feedback.
pub fn install_panic_hook() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.get().is_some() {
        return;
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = format_panic_info(info);
        tracing::error!("{message}");
        default_hook(info);
    }));

    let _ = INSTALLED.set(());
}

/// Resolve the log directory: `<CWD>/.respondami/logs/`.
pub(crate) fn log_dir_path() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    cwd.join(RESPONDAMI_DIR).join(LOGS_DIR)
}

/// Delete rotated log files beyond [`MAX_LOG_FILES`], newest first (review
/// M-1/pass-26). The rolling appender prunes only when a rotation event
/// fires; this keeps the cap honest across restarts. Files are matched by
/// the `respondami.log.` prefix; the un-suffixed active log is never touched.
pub(crate) fn prune_old_logs(log_dir: &Path) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let prefix = format!("{LOG_FILE}.");
    let mut rotated: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            // Require a date-shaped suffix (review L-1/pass-27): hand-placed
            // files like `respondami.log.bak` must not count toward the cap
            // or be deleted.
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.strip_prefix(&prefix).is_some_and(|suffix| {
                    suffix.len() == 10
                        && suffix.as_bytes()[4] == b'-'
                        && suffix.as_bytes()[7] == b'-'
                        && suffix
                            .bytes()
                            .all(|b| b.is_ascii_digit() || b == b'-')
                })
            })
        })
        .collect();
    // Date suffixes sort lexicographically = chronologically.
    rotated.sort();
    let excess = rotated.len().saturating_sub(MAX_LOG_FILES);
    for path in rotated.iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

/// Resolve the primary log file path: `<CWD>/.respondami/logs/respondami.log`.
/// Used for documentation and testing.
#[must_use]
pub fn log_file_path() -> PathBuf {
    log_dir_path().join(LOG_FILE)
}
