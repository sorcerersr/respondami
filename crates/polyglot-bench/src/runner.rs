//! The try loop: run `respondami run` in a container, score, and retry
//! with feedback.
//!
//! Each try runs `respondami run --json` inside a container mounting
//! the work copy at `/work` and the `state/` directory at `/state`, with
//! the same `--session /state/session.jsonl`, so try 2 continues try 1's
//! session. A failed try with tries left resumes with a feedback prompt
//! carrying the last 30 lines of test output. Agent stdout/stderr is
//! saved to `agent.out` with the API key redacted.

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
use crate::scoring::{ExecSpec, Executor, Mount, ScoreOutcome, score};

/// Grace past the headless deadline for container shutdown and
/// event flushing.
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
    /// `respondami` program to run inside the container image; the
    /// image puts it on PATH. `RESPONDAMI_BIN` is a host-only knob and
    /// does not apply once the agent runs in a container.
    pub respondami_bin: String,
    /// Container image for the agent and scoring test steps.
    pub image: String,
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
    /// The timeout kill was never confirmed: the agent container
    /// may still be writing the work copy, so scoring is skipped.
    pub kill_unconfirmed: bool,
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
    // Everything the agent may see lives in `state/`, which is the
    // only harness directory mounted into its container. The session,
    // config, prompt, and feedback files all sit there so resume
    // survives the container boundary through the bind mount.
    let state_dir = exercise_dir.join("state");
    let prompt_path = state_dir.join("prompt.md");
    let config_path = state_dir.join("config.json");

    // A fresh invocation starts clean: drop the whole `state/` tree
    // (session, prompt, config, feedback) and any previous agent
    // output so `--force` does not resume a stale session. Tries
    // within one invocation still share `state/`.
    if let Err(e) = fs::remove_dir_all(&state_dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("polyglot-bench: {}: clearing state: {e}", exercise.id());
    }
    let _ = fs::remove_file(exercise_dir.join("agent.out"));

    let setup = || -> Result<()> {
        prepare(exercise, &work_dir)?;
        fs::create_dir_all(&state_dir).context("creating state directory")?;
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
        let task_file_name = match &feedback {
            Some(text) => {
                let name = format!("feedback-{attempt}.md");
                let path = state_dir.join(&name);
                if let Err(e) = fs::write(&path, text) {
                    // Record the tries so far and stop: the exercise
                    // still gets a persisted result instead of vanishing.
                    eprintln!("polyglot-bench: {}: writing feedback: {e:#}", exercise.id());
                    harness_failed = true;
                    break;
                }
                name
            }
            None => "prompt.md".to_string(),
        };
        let agent = {
            // Rewrite the generated config before every try: the agent
            // runs with shell access in the `/work` mount, beside the
            // `/state` mount holding the config, and a tampered
            // config must not leak into the next try.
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
                &state_dir,
                &task_file_name,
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
        let outcome = if agent.spawned && !agent.kill_unconfirmed {
            match score(exercise, &work_dir, &score_dir, executor) {
                Ok(outcome) => outcome,
                Err(e) => ScoreOutcome {
                    output: format!("scoring failed: {e:#}\n"),
                    ..Default::default()
                },
            }
        } else if agent.kill_unconfirmed {
            // The agent may still be writing the work copy; grading
            // it now could race a live agent. Record the timed-out
            // try without a score.
            ScoreOutcome {
                test_timed_out: true,
                output: "agent timeout kill unconfirmed; scoring skipped\n".to_string(),
                ..Default::default()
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
        if agent.kill_unconfirmed || outcome.kill_unconfirmed {
            // A still-live container may be writing the work or
            // score copy; retrying would race it on the same
            // mounts. Stop the loop after recording this try.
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
        image: config.image.clone(),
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
        image: config.image.clone(),
        tries: Vec::new(),
        passed: false,
        spawn_failed: true,
        harness_failed: false,
        wall_secs: started.elapsed().as_secs_f64(),
        commits: Commits::from_env(),
    }
}

/// Spawn `respondami run` for one try in a container, save its
/// output, and parse its `--json` `done` event.
///
/// The container mounts only the work copy at `/work` (the working
/// directory) and `state_dir` at `/state`; every file the agent is
/// handed (`--task-file`, `--config`, `--session`) is addressed by
/// its `/state` path, so the pristine bench is never reachable from
/// inside. `RESPONDAMI_API_KEY` is forwarded by explicit value
/// whenever it is set in the harness environment.
fn run_agent(
    config: &RunConfig,
    work_dir: &Path,
    state_dir: &Path,
    task_file_name: &str,
    exercise_dir: &Path,
    executor: &dyn Executor,
) -> AgentRun {
    let (Some(work_host), Some(state_host)) = (work_dir.to_str(), state_dir.to_str()) else {
        let message = "run directory path is not valid UTF-8\n".to_string();
        eprintln!("polyglot-bench: {message}");
        let _ = fs::write(exercise_dir.join("agent.out"), message);
        return AgentRun::default();
    };
    let task_file = format!("/state/{task_file_name}");
    let config_path = "/state/config.json";
    let session = "/state/session.jsonl";
    // `--model` is forwarded for every provider: generated configs
    // pin it only for OpenAI, and headless applies the override
    // after autodiscovery for the autodetecting providers.
    let wall_min = config.wall_min.to_string();
    let mut args: Vec<&str> = vec![
        "run",
        "--task-file",
        &task_file,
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
    // Grace past the headless deadline for container shutdown and
    // event flushing.
    let mut spec = ExecSpec::new(
        &config.respondami_bin,
        &args,
        Path::new("/work"),
        // `wall_min` is bounded at parse time, so this cannot overflow.
        Duration::from_secs(config.wall_min.saturating_mul(SECONDS_PER_MINUTE))
            .saturating_add(AGENT_KILL_GRACE),
    );
    spec.mounts = vec![
        Mount::new(Path::new(work_host), Path::new("/work")),
        Mount::new(Path::new(state_host), Path::new("/state")),
    ];
    spec.add_host_gateway = true;
    // Lossy: a non-UTF-8 key still forwards (as replacement
    // characters) rather than being silently dropped. Captured
    // once per try, so the same value is forwarded and redacted.
    let api_key = std::env::var_os("RESPONDAMI_API_KEY")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !api_key.is_empty() {
        spec.env
            .push(("RESPONDAMI_API_KEY".to_string(), api_key.clone()));
    }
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
    let saved = format!("{out}\n{err}", out = outcome.stdout, err = outcome.stderr);
    let _ = fs::write(exercise_dir.join("agent.out"), redact(&saved, &api_key));
    let mut agent = AgentRun {
        exit: outcome.status,
        // Exit 2 is exclusively the headless wall-clock timeout:
        // trust it even when the `done` line is lost or unparsable.
        timed_out: outcome.timed_out || outcome.status == Some(2),
        spawned: true,
        kill_unconfirmed: outcome.kill_unconfirmed,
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
                kill_unconfirmed: false,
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
