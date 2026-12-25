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
use std::os::unix::process::CommandExt;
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

/// How long to wait for drained stdout/stderr after a child exits or is
/// killed. Generous for real output (drained continuously while the
/// child runs) but bounded, so a grandchild holding the pipe cannot
/// hang scoring indefinitely.
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(5);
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
}

impl ExecOutcome {
    #[must_use]
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.status == Some(0)
    }
}

/// One command invocation.
#[derive(Debug, Clone)]
pub struct ExecSpec {
    /// Program to run (resolved via `PATH`).
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Working directory for the command.
    pub cwd: PathBuf,
    /// Wall-clock timeout after which the process is killed.
    pub timeout: Duration,
    /// Run in its own process group; kill the group on timeout.
    pub kill_group: bool,
}

impl ExecSpec {
    #[must_use]
    pub fn new(program: &str, args: &[&str], cwd: &Path, timeout: Duration) -> Self {
        Self {
            program: program.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: cwd.to_path_buf(),
            timeout,
            kill_group: false,
        }
    }
}

/// Executes a command: spawns a process, bounds it by `spec.timeout`,
/// and returns its exit code and captured output. The real
/// implementation runs subprocesses; tests inject a fake.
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

/// Subprocess executor with deadline polling and process-group kill.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessExecutor;

impl Executor for ProcessExecutor {
    fn run(&self, spec: &ExecSpec) -> Result<ExecOutcome> {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if spec.kill_group {
            // SAFETY: setsid() in the child before exec; no other Rust code
            // runs in the child between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("failed to spawn {}", spec.program))?;
        // Linux pids fit in `i32` by orders of magnitude; the
        // fallback is only a guard, and the kill below refuses
        // non-positive pids (kill(-1) would signal every process).
        let pid = libc::pid_t::try_from(child.id()).unwrap_or(0);

        let stdout_handle = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "piped stdout"))?;
        let stderr_handle = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "piped stderr"))?;
        // Drain through channels instead of joining: a grandchild that
        // inherited the pipe keeps it open after the child exits, and an
        // unbounded join would hang the run past the deadline.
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
        let outcome = loop {
            match child.try_wait().context("polling child process")? {
                Some(status) => {
                    break ExecOutcome {
                        status: status.code(),
                        // Each stream gets its own grace window:
                        // a grandchild holding one pipe must not
                        // starve the other stream's output.
                        stdout: collect_output(&stdout_buffer, Instant::now() + OUTPUT_DRAIN_GRACE),
                        stderr: collect_output(&stderr_buffer, Instant::now() + OUTPUT_DRAIN_GRACE),
                        timed_out: false,
                    };
                }
                None if Instant::now() >= deadline => {
                    if spec.kill_group && pid > 0 {
                        // SAFETY: negative pid targets the process group
                        // created by setsid() above.
                        unsafe {
                            libc::kill(-pid, libc::SIGKILL);
                        }
                    } else {
                        let _ = child.kill();
                    }
                    // Bounded reap: a failed kill or a child stuck
                    // in uninterruptible sleep must not hang the
                    // whole run; drop the handle after the grace
                    // (the drain threads already detach likewise).
                    // One grace deadline covers the reap and both
                    // stream collections, so the total overshoot
                    // past the timeout stays within a single grace
                    // period.
                    let grace_deadline = Instant::now() + OUTPUT_DRAIN_GRACE;
                    while Instant::now() < grace_deadline {
                        if child.try_wait().is_ok_and(|status| status.is_some()) {
                            break;
                        }
                        std::thread::sleep(POLL_INTERVAL);
                    }
                    break ExecOutcome {
                        status: None,
                        stdout: collect_output(&stdout_buffer, grace_deadline),
                        stderr: collect_output(&stderr_buffer, grace_deadline),
                        timed_out: true,
                    };
                }
                None => std::thread::sleep(POLL_INTERVAL),
            }
        };
        Ok(outcome)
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

/// Score the agent's work against a fresh pristine copy.
///
/// Prepares the pristine copy at `score_dir`, overlays the agent's
/// solution files and new helper files (manifest and test/example
/// edits stay pristine), then runs the language's native test
/// command. Agent edits to test files or build manifests therefore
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
    if exercise.language == "javascript" {
        // prepare() already linked /npm-install/node_modules into the
        // score copy; this is a no-op safeguard.
        crate::prepare::symlink_node_modules(score_dir)?;
    }

    let Some(steps) = native_test_command(&exercise.language) else {
        return Ok(ScoreOutcome {
            passed: false,
            test_exit: None,
            test_timed_out: false,
            output: format!("no native test command for {}", exercise.language),
        });
    };

    let mut outcome = ScoreOutcome::default();
    for step in &steps {
        // C++ runs cmake/make in a `build/` directory nothing creates;
        // materialize every step's subdirectory before spawning.
        let cwd = score_dir.join(step.cwd_rel.unwrap_or("."));
        if let Some(rel) = step.cwd_rel {
            fs::create_dir_all(score_dir.join(rel)).context("creating step directory")?;
        }
        let mut spec = ExecSpec::new(step.program, step.args, &cwd, SCORE_TIMEOUT);
        spec.kill_group = true;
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
