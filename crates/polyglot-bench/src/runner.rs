//! The try loop: spawn `respondami run`, score, and retry with feedback.
//!
//! Each try spawns `respondami run --json` in the working copy with the
//! same `--session` file, so try 2 continues try 1's session. A failed
//! try with tries left resumes with a feedback prompt carrying the last
//! 30 lines of test output. Agent stdout/stderr is saved to `agent.out`
//! with the API key redacted.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::config_gen::{
    ConfigOptions, DEFAULT_CONTEXT_WINDOW, ProviderKind, generate_config, write_config,
};
use crate::discovery::Exercise;
use crate::prepare::prepare;
use crate::prompt::assemble_prompt;
use crate::results::{Commits, ExerciseResult, TryResult, Usage};
use crate::scoring::{ExecSpec, Executor, ProcessExecutor, ScoreOutcome, score};

/// Grace past the headless deadline before the harness kills the
/// agent's process group, for process shutdown and event flushing.
const AGENT_KILL_GRACE: Duration = Duration::from_secs(60);

/// Seconds in one minute; converts `--wall-min` budgets.
const SECONDS_PER_MINUTE: u64 = 60;

/// Lines of test output carried into the retry feedback prompt.
const FEEDBACK_LINES: usize = 30;

/// Configuration for one exercise run.
#[derive(Debug, Clone)]
pub struct RunConfig {
    /// Model provider kind baked into generated configs.
    pub provider: ProviderKind,
    /// Base URL of the model server.
    pub base_url: String,
    /// Model name; `None` lets autodetecting providers resolve one.
    pub model: Option<String>,
    /// Context window for `openai` configs; `None` uses the default.
    pub context_window: Option<u32>,
    /// Thinking level baked into generated configs.
    pub thinking_level: respondami::provider::ThinkingLevel,
    /// Agent work mode (`sdd` or `normal`).
    pub mode: respondami::tui::WorkMode,
    /// Maximum tries per exercise.
    pub tries: u32,
    /// Per-exercise wall-clock budget in minutes.
    pub wall_min: u64,
    /// Shuffle seed recorded in results for reproducibility.
    pub seed: u64,
    /// `respondami` binary to spawn; defaults to `RESPONDAMI_BIN` or PATH.
    pub respondami_bin: String,
}

impl RunConfig {
    #[must_use]
    pub fn config_options(&self) -> ConfigOptions {
        ConfigOptions {
            provider: self.provider,
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            context_window: self.context_window,
            thinking_level: self.thinking_level,
            mode: self.mode,
        }
    }

    /// The context window a result should record: for generated
    /// `openai` configs, the configured value or
    /// `DEFAULT_CONTEXT_WINDOW` when the flag is unset (matching
    /// what `generate_config` writes). Autodetecting providers
    /// resolve the window at runtime and ignore the flag, so they
    /// record `None` — recording the inert flag would split resume
    /// identity on a parameter that never took effect. Identity
    /// and stored results must both use this, or resume never
    /// matches for the common `openai` invocation.
    #[must_use]
    pub fn effective_context_window(&self) -> Option<u32> {
        (self.provider == ProviderKind::OpenAI)
            .then(|| self.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW))
    }

    #[must_use]
    pub fn mode_str(&self) -> &'static str {
        self.mode.label()
    }

    /// The thinking level as the lowercase token used on the CLI and
    /// in generated configs.
    #[must_use]
    pub fn thinking_str(&self) -> &'static str {
        self.thinking_level.token()
    }
}

/// Summary of one agent invocation, parsed from its `--json` output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentRun {
    pub exit: Option<i32>,
    pub timed_out: bool,
    /// Whether the agent process was spawned at all; `false` means
    /// `executor.run` failed before the agent could touch the work
    /// copy, so scoring it would grade pristine starters.
    pub spawned: bool,
    /// Resolved model from the `done` event.
    pub model: Option<String>,
    pub usage: Usage,
    pub auto_answers: u32,
    pub handoffs: u32,
}

/// Run one exercise end to end: prepare, try, score, retry with feedback.
/// The result is returned for the caller to persist.
///
/// Every failure is recorded in the returned result: setup failures
/// (prepare or config generation) produce a failed result with no
/// tries, and per-try agent and scoring failures are likewise recorded.
/// Callers always receive a persistable result.
pub fn run_exercise(
    exercise: &Exercise,
    run_dir: &Path,
    config: &RunConfig,
    executor: &dyn Executor,
) -> ExerciseResult {
    let started = Instant::now();
    let exercise_dir = run_dir.join(&exercise.language).join(&exercise.name);
    // The copy itself must be named after the exercise: the C++
    // CMakeLists.txt derives the exercise name (and thus the
    // `${file}_test.cpp` source) from the source directory's
    // basename, so `work`/`score` alone would look for
    // `work_test.cpp`/`score_test.cpp` and fail at configure time.
    let work_dir = exercise_dir.join("work").join(&exercise.name);
    let score_dir = exercise_dir.join("score").join(&exercise.name);
    let session = exercise_dir.join("session.jsonl");
    let prompt_path = exercise_dir.join("prompt.md");
    let config_path = exercise_dir.join("config.json");

    // A fresh invocation starts clean: drop any previous session, feedback,
    // and agent output so `--force` does not resume a stale session.
    // Tries within one invocation still share `session`.
    let _ = fs::remove_file(&session);
    let _ = fs::remove_file(exercise_dir.join("agent.out"));
    if let Ok(entries) = fs::read_dir(&exercise_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("feedback-")
                && name.to_string_lossy().ends_with(".md")
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    let setup = || -> Result<()> {
        prepare(exercise, &work_dir)?;
        fs::write(&prompt_path, assemble_prompt(exercise)).context("writing prompt")?;
        write_config(&generate_config(&config.config_options()), &config_path)?;
        Ok(())
    };
    if let Err(e) = setup() {
        return failed_result(exercise, config, &started, &format!("{e:#}"));
    }

    let max_tries = config.tries.max(1);
    let mut tries = Vec::new();
    let mut passed = false;
    let mut spawn_failed = false;
    let mut harness_failed = false;
    let mut feedback: Option<String> = None;
    let mut resolved_model: Option<String> = None;
    for attempt in 1..=max_tries {
        let try_started = Instant::now();
        let task_file = match &feedback {
            Some(text) => {
                let path = exercise_dir.join(format!("feedback-{attempt}.md"));
                if let Err(e) = fs::write(&path, text) {
                    // Record the tries so far and stop: the exercise
                    // still gets a persisted result instead of vanishing.
                    eprintln!("polyglot-bench: {}: writing feedback: {e:#}", exercise.id());
                    harness_failed = true;
                    break;
                }
                path
            }
            None => prompt_path.clone(),
        };
        let agent = {
            // Rewrite the generated config before every try: the agent
            // runs with shell access one directory below it, and a
            // tampered config must not leak into the next try.
            if let Err(e) = write_config(&generate_config(&config.config_options()), &config_path) {
                eprintln!("polyglot-bench: {}: writing config: {e:#}", exercise.id());
                harness_failed = true;
                break;
            }
            // Drop any `.respondami` tree the previous try planted
            // in the work copy: a fresh `respondami run` loads
            // project skills and hooks from `cwd/.respondami`, and
            // try 2 must not inherit self-authored ones. The
            // session lives outside the work copy (`--session`), so
            // resume is unaffected. `symlink_metadata` routes
            // symlinks to `remove_file` instead of following them.
            let respondami_dir = work_dir.join(".respondami");
            if let Ok(metadata) = fs::symlink_metadata(&respondami_dir) {
                if metadata.is_dir() && !metadata.file_type().is_symlink() {
                    let _ = fs::remove_dir_all(&respondami_dir);
                } else {
                    let _ = fs::remove_file(&respondami_dir);
                }
            }
            run_agent(
                config,
                &work_dir,
                &task_file,
                &config_path,
                &session,
                &exercise_dir,
                executor,
            )
        };
        if let Some(model) = agent.model.clone() {
            resolved_model = Some(model);
        }
        // A scoring-phase failure is a failed try, not an aborted
        // exercise: the try is recorded and the retry loop continues.
        // When the agent never spawned, scoring would grade the pristine
        // starter files, so the try fails without scoring.
        let outcome = if agent.spawned {
            match score(exercise, &work_dir, &score_dir, executor) {
                Ok(outcome) => outcome,
                Err(e) => ScoreOutcome {
                    output: format!("scoring failed: {e:#}\n"),
                    ..Default::default()
                },
            }
        } else {
            ScoreOutcome {
                output: "agent process failed to spawn (see agent.out)\n".to_string(),
                ..Default::default()
            }
        };
        let try_result = TryResult {
            attempt,
            passed: outcome.passed,
            agent_exit: agent.exit,
            timed_out: agent.timed_out,
            test_exit: outcome.test_exit,
            test_timed_out: outcome.test_timed_out,
            usage: agent.usage,
            auto_answers: agent.auto_answers,
            handoffs: agent.handoffs,
            wall_secs: try_started.elapsed().as_secs_f64(),
        };
        passed |= outcome.passed;
        // A spawn failure records no try: the agent never ran, so
        // the result stays incomplete (`tries` short of `max_tries`,
        // or empty) and resume re-runs the exercise once the binary
        // is fixed instead of treating a misconfiguration as a
        // completed, failed exercise.
        if agent.spawned {
            tries.push(try_result);
        }
        if passed {
            break;
        }
        // A spawn failure is a harness misconfiguration (missing or
        // wrong binary), not an agent failure: retrying with feedback
        // cannot fix it, so stop instead of burning the remaining tries.
        if !agent.spawned {
            spawn_failed = true;
            break;
        }
        if attempt < max_tries {
            feedback = Some(feedback_prompt(&outcome));
        }
    }

    ExerciseResult {
        exercise: exercise.id(),
        language: exercise.language.clone(),
        name: exercise.name.clone(),
        provider: config.provider.as_str().to_string(),
        model: resolved_model
            .or_else(|| config.model.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        mode: config.mode_str().to_string(),
        seed: config.seed,
        max_tries,
        wall_min: config.wall_min,
        base_url: config.base_url.clone(),
        // Record the effective window (see `effective_context_window`):
        // `None` here would misstate what actually ran, and identity
        // comparison would never match the stored result.
        context_window: config.effective_context_window(),
        thinking_level: config.thinking_str().to_string(),
        tries,
        passed,
        spawn_failed,
        harness_failed,
        wall_secs: started.elapsed().as_secs_f64(),
        commits: Commits::from_env(),
    }
}

/// A failed `ExerciseResult` for setup failures before any try ran.
fn failed_result(
    exercise: &Exercise,
    config: &RunConfig,
    started: &Instant,
    detail: &str,
) -> ExerciseResult {
    // Setup failed before any try, so the agent never spawned:
    // flag it so `main` exits non-zero (a completed-but-failed
    // loop exits 0; setup breakage does not).
    eprintln!("polyglot-bench: setup failed: {detail}");
    ExerciseResult {
        exercise: exercise.id(),
        language: exercise.language.clone(),
        name: exercise.name.clone(),
        provider: config.provider.as_str().to_string(),
        model: config
            .model
            .clone()
            .unwrap_or_else(|| "unknown".to_string()),
        mode: config.mode_str().to_string(),
        seed: config.seed,
        max_tries: config.tries.max(1),
        wall_min: config.wall_min,
        base_url: config.base_url.clone(),
        context_window: config.effective_context_window(),
        thinking_level: config.thinking_str().to_string(),
        tries: Vec::new(),
        passed: false,
        spawn_failed: true,
        harness_failed: false,
        wall_secs: started.elapsed().as_secs_f64(),
        commits: Commits::from_env(),
    }
}

/// Spawn `respondami run` for one try, save its output, and parse its
/// `--json` `done` event.
fn run_agent(
    config: &RunConfig,
    work_dir: &Path,
    task_file: &Path,
    config_path: &Path,
    session: &Path,
    exercise_dir: &Path,
    executor: &dyn Executor,
) -> AgentRun {
    let (Some(task_file), Some(config_path), Some(session)) =
        (task_file.to_str(), config_path.to_str(), session.to_str())
    else {
        let message = "run directory path is not valid UTF-8\n".to_string();
        eprintln!("polyglot-bench: {message}");
        let _ = fs::write(exercise_dir.join("agent.out"), message);
        return AgentRun::default();
    };
    // `--model` is forwarded for every provider: generated configs
    // pin it only for OpenAI, and headless applies the override
    // after autodiscovery for the autodetecting providers.
    let wall_min = config.wall_min.to_string();
    let mut args: Vec<&str> = vec![
        "run",
        "--task-file",
        task_file,
        "--config",
        config_path,
        "--mode",
        config.mode_str(),
        "--wall-min",
        &wall_min,
        "--json",
        "--no-global",
        "--session",
        session,
    ];
    if let Some(model) = &config.model {
        args.push("--model");
        args.push(model);
    }
    // Grace past the headless deadline for process shutdown and event
    // flushing before the harness kills the process group.
    let mut spec = ExecSpec::new(
        &config.respondami_bin,
        &args,
        work_dir,
        // `wall_min` is bounded at parse time, so this cannot overflow.
        Duration::from_secs(config.wall_min.saturating_mul(SECONDS_PER_MINUTE))
            .saturating_add(AGENT_KILL_GRACE),
    );
    spec.kill_group = true;
    let outcome = match executor.run(&spec) {
        Ok(outcome) => outcome,
        Err(e) => {
            // A spawn failure (missing binary, bad path) is not an agent
            // result: record the error where a human will look for it.
            let message = format!(
                "failed to spawn {respondami_bin}: {e:#}\n",
                respondami_bin = config.respondami_bin
            );
            eprintln!("polyglot-bench: {message}");
            let _ = fs::write(exercise_dir.join("agent.out"), message);
            return AgentRun::default();
        }
    };
    let api_key = std::env::var("RESPONDAMI_API_KEY").unwrap_or_default();
    let saved = format!("{out}\n{err}", out = outcome.stdout, err = outcome.stderr);
    let _ = fs::write(exercise_dir.join("agent.out"), redact(&saved, &api_key));
    let mut agent = AgentRun {
        exit: outcome.status,
        // Exit 2 is exclusively the headless wall-clock timeout:
        // trust it even when the `done` line is lost or unparsable.
        timed_out: outcome.timed_out || outcome.status == Some(2),
        spawned: true,
        ..Default::default()
    };
    if let Some(done) = parse_done_event(&outcome.stdout) {
        // The process exit status is authoritative; the `done`
        // event's exit is only a fallback for when the status was
        // lost (e.g. a signal kill recorded as `None`).
        agent.exit = agent.exit.or(done.exit);
        agent.timed_out = agent.timed_out || done.timed_out;
        agent.model = done.model;
        agent.usage = done.usage;
        agent.auto_answers = done.auto_answers;
        agent.handoffs = done.handoffs;
    }
    agent
}
/// Parse the `done` event from headless `--json` output.
pub(crate) fn parse_done_event(stdout: &str) -> Option<AgentRun> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event.get("event").and_then(serde_json::Value::as_str) == Some("done"))
        .map(|event| {
            let exit = event
                .get("exit")
                .and_then(serde_json::Value::as_i64)
                .map(|v| i32::try_from(v).unwrap_or(i32::MAX));
            AgentRun {
                exit,
                // Exit code 2 is the headless driver's wall-clock timeout.
                timed_out: exit == Some(2),
                // A `done` event only exists if a process ran.
                spawned: true,
                model: event
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    // Pre-driver failure events carry `"model": ""`;
                    // an empty name must not overwrite a resolved
                    // model with a bogus empty group.
                    .filter(|model| !model.is_empty())
                    .map(str::to_string),
                usage: Usage {
                    prompt_tokens: saturating_u32(event.pointer("/usage/prompt_tokens")),
                    completion_tokens: saturating_u32(event.pointer("/usage/completion_tokens")),
                    total_tokens: saturating_u32(event.pointer("/usage/total_tokens")),
                },
                auto_answers: saturating_u32(event.get("auto_answers")),
                handoffs: saturating_u32(event.get("handoffs")),
            }
        })
}

/// Read a JSON value as `u64`, saturating into `u32` instead of
/// truncating on overflow.
fn saturating_u32(value: Option<&serde_json::Value>) -> u32 {
    value
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
        .try_into()
        .unwrap_or(u32::MAX)
}

/// Feedback prompt for a retry: the last [`FEEDBACK_LINES`] lines of test
/// output, asking the agent to fix the failures.
#[must_use]
pub fn feedback_prompt(outcome: &ScoreOutcome) -> String {
    let tail: Vec<&str> = outcome.output.lines().rev().take(FEEDBACK_LINES).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    if tail.is_empty() {
        return "The tests failed, but produced no output. \
                 Fix the failures and re-run the tests."
            .to_string();
    }
    format!(
        "The tests failed. Fix the failures and re-run the tests. \
         Here is the last {FEEDBACK_LINES} lines of test output:\n\n{}",
        tail.join("\n")
    )
}

/// Redact the API key from saved agent output.
#[must_use]
pub fn redact(text: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        text.to_string()
    } else {
        text.replace(api_key, "***")
    }
}

/// Default executor for agent spawns and scoring in production runs.
#[must_use]
pub fn default_executor() -> ProcessExecutor {
    ProcessExecutor
}

/// Resolve the `respondami` binary path: `RESPONDAMI_BIN`, else PATH lookup.
#[must_use]
pub fn respondami_bin() -> String {
    std::env::var("RESPONDAMI_BIN")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "respondami".to_string())
}

/// Persist a result under `run_dir`, returning the file path.
///
/// # Errors
///
/// Returns an error when the result cannot be serialized or written.
pub fn persist_result(run_dir: &Path, result: &ExerciseResult) -> Result<PathBuf> {
    let path = crate::results::result_path_for(&result.language, &result.name, run_dir);
    crate::results::write_result(&path, result)?;
    Ok(path)
}
