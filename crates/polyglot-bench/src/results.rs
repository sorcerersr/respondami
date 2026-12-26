//! Per-exercise results: one `.respondami.results.json` per exercise.
//!
//! Files are written atomically (temp file, then rename) so a crash
//! mid-write cannot leave a truncated file that the resume logic would
//! mistake for a completed exercise. An existing result file skips the
//! exercise unless `--force` is given.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::discovery::Exercise;

/// Token usage reported by the headless `done` event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
}

/// Outcome of a single agent try.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TryResult {
    #[serde(rename = "try")]
    pub attempt: u32,
    /// Whether the pristine scoring run passed.
    pub passed: bool,
    /// `respondami run` exit code (0/1/2), or `None` when the agent
    /// container was killed by the harness on timeout.
    #[serde(rename = "agentExit")]
    pub agent_exit: Option<i32>,
    #[serde(rename = "timedOut")]
    pub timed_out: bool,
    /// Native test command exit code, or `None` when killed or not run.
    #[serde(rename = "testExit")]
    pub test_exit: Option<i32>,
    #[serde(rename = "testTimedOut")]
    pub test_timed_out: bool,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default, rename = "autoAnswers")]
    pub auto_answers: u32,
    #[serde(default)]
    pub handoffs: u32,
    #[serde(default, rename = "wallSecs")]
    pub wall_secs: f64,
}

/// The recorded outcome of one exercise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExerciseResult {
    pub exercise: String,
    pub language: String,
    pub name: String,
    pub provider: String,
    /// Model resolved by the headless driver (from its `done` event), or
    /// the requested model when the run produced none.
    pub model: String,
    pub mode: String,
    pub seed: u64,
    /// Configured experiment parameters, recorded so the resume check
    /// can tell whether a stored result was produced under the same
    /// conditions. Defaults keep pre-fix result files parseable; their
    /// zero/empty values never match a real invocation.
    #[serde(default, rename = "maxTries")]
    pub max_tries: u32,
    #[serde(default, rename = "wallMin")]
    pub wall_min: u64,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub thinking_level: String,
    /// Container image used for the run. Defaults keep pre-image
    /// result files parseable; their empty value never matches a
    /// real invocation.
    #[serde(default)]
    pub image: String,
    pub tries: Vec<TryResult>,
    /// Passes when any try passed; the loop stops at the first pass.
    pub passed: bool,
    /// True when the agent never ran — every try failed to spawn,
    /// or setup failed before the first try: a harness
    /// misconfiguration, not an agent failure. `main::run` exits
    /// non-zero when any result carries it, even though the result
    /// is still persisted (incomplete, so resume re-runs).
    #[serde(default, rename = "spawnFailed")]
    pub spawn_failed: bool,
    /// True when a harness write (feedback or config) failed and
    /// stopped the try loop early. Like `spawn_failed`, this is
    /// breakage rather than agent failure: `main::run` exits
    /// non-zero when any result carries it.
    #[serde(default, rename = "harnessFailed")]
    pub harness_failed: bool,
    #[serde(default, rename = "wallSecs")]
    pub wall_secs: f64,
    pub commits: Commits,
}

/// Provenance commits, recorded from the host by `scripts/polyglot.sh`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Commits {
    #[serde(default = "unknown")]
    pub respondami: String,
    #[serde(default = "unknown")]
    pub bench: String,
}

fn unknown() -> String {
    "unknown".to_string()
}

impl Commits {
    /// Read from `RESPONDAMI_COMMIT` / `BENCH_COMMIT`, falling back to
    /// `unknown` for manual container invocations.
    #[must_use]
    pub fn from_env() -> Self {
        let commit = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(unknown)
        };
        Self {
            respondami: commit("RESPONDAMI_COMMIT"),
            bench: commit("BENCH_COMMIT"),
        }
    }
}

/// Path of an exercise's result file under `run_dir`.
#[must_use]
pub fn result_path(run_dir: &Path, exercise: &Exercise) -> PathBuf {
    result_path_for(&exercise.language, &exercise.name, run_dir)
}

/// The result file for a `(language, name)` pair under `run_dir`.
/// Only the two identifiers matter; the exercise directory is not
/// consulted, so callers that only hold a stored result can use it.
#[must_use]
pub(crate) fn result_path_for(language: &str, name: &str, run_dir: &Path) -> PathBuf {
    run_dir
        .join(language)
        .join(name)
        .join(".respondami.results.json")
}

/// The configured experiment conditions a stored result must match
/// to be considered for resume.
#[derive(Debug, Clone, Copy)]
pub struct ExperimentIdentity<'a> {
    pub provider: &'a str,
    pub model: Option<&'a str>,
    pub mode: &'a str,
    pub seed: u64,
    pub max_tries: u32,
    pub wall_min: u64,
    pub base_url: &'a str,
    pub context_window: Option<u32>,
    pub thinking_level: &'a str,
    pub image: &'a str,
}

/// Whether a parseable result exists for the same experiment identity.
///
/// A corrupt file, one recorded under different conditions, or one
/// written before the experiment fields existed does not count: the
/// exercise is re-run rather than skipped under false provenance. When
/// `model` is `None` the stored model is not compared, since the
/// harness may have resolved it by autodiscovery. The recorded
/// provenance commits are deliberately *not* part of the identity:
/// rebuilding `respondami` or the harness with the same experiment
/// parameters reuses existing results; use `--force` to re-run after a
/// fix that should change outcomes.
#[must_use]
pub fn has_matching_result(
    run_dir: &Path,
    exercise: &Exercise,
    identity: &ExperimentIdentity<'_>,
) -> bool {
    let Some(stored) = load_result(&result_path(run_dir, exercise)) else {
        return false;
    };
    // A result with no tries means the exercise never ran (setup or
    // config generation failed before the first try): it is not a
    // completed exercise, so it must not suppress a rerun. The same
    // holds for a loop aborted partway (config/feedback write or
    // spawn failure): only a pass, or a loop that ran every try,
    // counts as completed.
    if stored.tries.is_empty()
        || (!stored.passed && stored.tries.len() != stored.max_tries as usize)
    {
        return false;
    }
    // The `passed` flag must agree with the recorded tries: a
    // hand-edited file claiming success without a passing try (or
    // failure with one) must not suppress a rerun.
    if stored.passed != stored.tries.iter().any(|t| t.passed) {
        return false;
    }
    // The path is canonical, but a misplaced or hand-edited result
    // file must not suppress re-running the intended exercise.
    stored.language == exercise.language
        && stored.name == exercise.name
        && stored.exercise == exercise.id()
        && stored.provider == identity.provider
        && stored.mode == identity.mode
        && stored.seed == identity.seed
        && stored.max_tries == identity.max_tries
        && stored.wall_min == identity.wall_min
        && stored.base_url == identity.base_url
        && stored.context_window == identity.context_window
        && stored.thinking_level == identity.thinking_level
        && stored.image == identity.image
        && identity
            .model
            .is_none_or(|requested| stored.model == requested)
}

/// Load a result file, returning `None` for missing or corrupt files.
#[must_use]
pub fn load_result(path: &Path) -> Option<ExerciseResult> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Write `content` to `path` atomically.
///
/// Writes a temp file and renames it into place, so a crash mid-write
/// never leaves a truncated file behind.
///
/// # Errors
///
/// Returns an error when the parent directory cannot be created or the
/// temp file cannot be written or renamed into place.
pub(crate) fn write_atomic(path: &Path, content: &str, what: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {what} directory"))?;
    }
    // Derive the temp name from the target's full file name so
    // `report.md` and `report.json` never share a temp file.
    let tmp_path = path.with_file_name(format!(
        "{}.tmp",
        path.file_name().map_or_else(
            || "tmp".to_string(),
            |name| name.to_string_lossy().into_owned()
        )
    ));
    let result = fs::write(&tmp_path, content)
        .with_context(|| format!("writing {what} temp file"))
        .and_then(|()| {
            // Flush file data and the rename itself so a power loss
            // cannot surface a truncated file at the final path.
            fs::File::open(&tmp_path)
                .and_then(|file| file.sync_all())
                .with_context(|| format!("fsyncing {what} temp file"))
        })
        .and_then(|()| {
            fs::rename(&tmp_path, path).with_context(|| format!("renaming {what} into place"))
        });
    if result.is_err() {
        // Do not leave a stale temp file behind on failure.
        let _ = fs::remove_file(&tmp_path);
    }
    result?;
    if let Some(parent) = path.parent()
        && let Ok(dir) = fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Write a result file atomically (temp file, then rename).
///
/// # Errors
///
/// Returns an error when serialization fails or the file cannot be
/// written or renamed into place.
pub fn write_result(path: &Path, result: &ExerciseResult) -> Result<()> {
    let content = serde_json::to_string_pretty(result).context("serializing result")?;
    write_atomic(path, &content, "result")
}
