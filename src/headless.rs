//! Headless `respondami run`: a non-TUI driver for the agent loop.
//!
//! `run` drives [`run_agent_with_snapshot`] directly against a [`SessionStore`],
//! persisting save events exactly as the TUI does and handling the signals
//! the agent loop only reports — compaction and loop detection — inline.
//! It runs with the loaded config's mode (SDD by default) and a
//! non-interactive directive, plus a safety net that auto-answers approval questions and hands a completed
//! design off to `implement`, so benchmark runs never wait for a user.
//!
//! Only tool and skill hooks fire (through the [`HookRegistry`] handed to
//! the agent loop). The TUI-orchestrated `PreCompact`, `Stop`,
//! `PromptSubmission`, and `PostCompact` hooks are not run headlessly:
//! a `PreCompact` veto is ignored and a `Stop` hook never re-prompts.
//! Text-echo loop detection is likewise TUI-only (recorded at `Done`);
//! the agent loop currently emits only tool-call and thinking loop
//! detections, and the driver handles all three kinds for
//! exhaustiveness.
//! Benchmark work copies contain no hook definitions, so this does not
//! affect scoring.
//!
//! Exit codes: `0` completed, `1` error, `2` wall-clock timeout.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use tokio::sync::{mpsc, watch};

use crate::agent::{
    LoopKind, build_context_with_system, build_provider, loop_recovery_prompt,
    run_agent_with_snapshot, text_loop_recovery_prompt, thinking_loop_recovery_prompt,
};
use crate::config::{Config, ModelConfig, ProviderConfig};
use crate::history_guard::HistoryGuard;
use crate::hooks::{HookRegistry, HookSource, load_all_hooks, load_directory_hooks};
use crate::provider::{
    BasaltSettings, DiscoveredModel, LlamaCppSettings, OpenAISettings, ProviderError,
    ProviderSettings, RustingStrataSettings, ThinkingLevel,
};
use crate::session::{
    AgentMessage, CompactionEngine, SessionStore, Usage, find_loop_cut_index,
    find_text_loop_cut_index, find_thinking_loop_cut_index,
};
use crate::skills::{self, Skill};
use crate::tools::{ToolRegistry, rtk};
use crate::tui::{AgentEvent, WorkMode};

/// Default wall-clock budget for one headless run, in minutes.
pub const DEFAULT_WALL_MIN: u64 = 30;
/// Upper bound for `--wall-min`: one year. Above this the budget is a
/// typo, not a budget, and `Instant` arithmetic would overflow.
pub const MAX_WALL_MIN: u64 = 24 * 60 * 365;
/// Default cap on auto-answered approval questions per run.
pub const DEFAULT_MAX_AUTO_ANSWERS: u32 = 24;
/// Fallback context window when a discovered model does not report one.
pub const FALLBACK_CONTEXT_WINDOW: u32 = 32_768;
/// Default model name for `openai` when `--model` is not given.
/// Matches `Config::default()`'s active model.
pub const DEFAULT_OPENAI_MODEL: &str = "llama3.2";
/// Bounded event channel between the agent task and the drain loop;
/// large enough to absorb a burst of tool events without backpressure
/// stalling the agent.
const EVENT_CHANNEL_CAP: usize = 256;

/// Grace period after sending cancellation before the agent task is
/// aborted outright: cancellation is cooperative, so a stuck tool or
/// provider path must not defeat the wall-clock deadline.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
/// Seconds in one minute; converts `--wall-min` budgets.
const SECONDS_PER_MINUTE: u64 = 60;

/// Fixed directive appended to the first message of an SDD run so the
/// workflow never waits for human approval.
pub const SDD_DIRECTIVE: &str = "\n\n---\n\
    Non-interactive mode: do not wait for user approval or input. Pick the \
    recommended option in every multiple-choice question and continue. \
    Complete the design and implementation autonomously.";

/// Refine closing phrase that triggers the `implement` handoff.
pub const HANDOFF_PHRASE: &str = "Design is complete and ready for further review";
/// Follow-up sent when an SDD turn ends on an approval question.
pub const AUTO_ANSWER_MESSAGE: &str =
    "Proceed with the recommended option and continue without waiting for approval.";
/// Follow-up sent once a design completes, handing off to `implement`.
pub const HANDOFF_MESSAGE: &str =
    "The design is complete. Activate the `implement` skill and implement the approved design now.";
/// Continuation sent after an inline compaction.
pub const COMPACTION_CONTINUATION: &str =
    "Context was compacted. Continue working on the task from the summary above.";

/// Parsed `respondami run` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct RunArgs {
    /// Task text, from `--task` or `--task-file` (exactly one is required).
    pub task: Option<String>,
    /// Path of the config file, from `--config` (default: [`Config::load`]).
    pub config: Option<PathBuf>,
    /// Mode override, from `--mode` (default: the config's mode).
    pub mode: Option<WorkMode>,
    /// Provider override, from `--provider` (default: the config's provider).
    pub provider: Option<ProviderKind>,
    /// Provider base URL override, from `--base-url`.
    pub base_url: Option<String>,
    /// Thinking-level override, from `--thinking` (default: the config's level).
    pub thinking: Option<ThinkingLevel>,
    /// Context-window override for the active model, from `--context-window`
    /// (openai only; ignored for autodetecting providers).
    pub context_window: Option<u32>,
    /// Start from `Config::default()` in memory; write no config file.
    /// Mutually exclusive with `--config`.
    pub no_config: bool,
    /// Model override, from `--model`.
    pub model: Option<String>,
    /// Session file, from `--session`: resumed when it exists, created there
    /// otherwise (default: a new session in the store's sessions directory).
    pub session: Option<PathBuf>,
    /// Wall-clock budget in minutes.
    pub wall_min: u64,
    /// Emit JSONL events on stdout instead of human-readable progress.
    pub json: bool,
    /// Load embedded + project skills only (no user-global skills/hooks).
    pub no_global: bool,
    /// Cap on auto-answered approval questions per run.
    pub max_auto_answers: u32,
}

/// Provider kinds accepted by `--provider`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// OpenAI-compatible provider with a configured model list.
    OpenAI,
    /// llama.cpp provider; models are discovered from the server.
    LlamaCpp,
    /// `RustingStrata` provider; models are discovered from the server.
    RustingStrata,
    /// Basalt provider; models are discovered from the server.
    Basalt,
}

impl ProviderKind {
    /// Parse a provider name from the CLI.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "openai" => Some(Self::OpenAI),
            "llamacpp" => Some(Self::LlamaCpp),
            "rustingstrata" => Some(Self::RustingStrata),
            "basalt" => Some(Self::Basalt),
            _ => None,
        }
    }

    /// CLI spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAI => "openai",
            Self::LlamaCpp => "llamacpp",
            Self::RustingStrata => "rustingstrata",
            Self::Basalt => "basalt",
        }
    }

    /// Whether this provider discovers its models from the server.
    #[must_use]
    pub const fn autodetects_models(self) -> bool {
        matches!(self, Self::LlamaCpp | Self::RustingStrata | Self::Basalt)
    }
}

impl Default for RunArgs {
    fn default() -> Self {
        Self {
            task: None,
            config: None,
            mode: None,
            provider: None,
            base_url: None,
            thinking: None,
            context_window: None,
            no_config: false,
            model: None,
            session: None,
            wall_min: DEFAULT_WALL_MIN,
            json: false,
            no_global: false,
            max_auto_answers: DEFAULT_MAX_AUTO_ANSWERS,
        }
    }
}

/// Result of parsing the `run` argument list.
#[derive(Debug)]
pub enum ParseOutcome {
    /// `--help` was given; print usage and exit 0.
    Help,
    /// Arguments parsed successfully.
    Run(RunArgs),
}

/// Print the `respondami run` usage text.
pub fn print_usage() {
    print!(
        "Usage: respondami run [OPTIONS]\n\n\
         Run the agent headlessly (no TUI) against one task.\n\n\
         Options:\n  \
           --task <TEXT>           Task text (exactly one of --task / --task-file)\n  \
           --task-file <PATH>      Read the task from a file\n  \
           --config <PATH>         Config file (default: the user config)\n  \
           --no-config             Start from built-in defaults; write no config file\n  \
           --provider <NAME>       Provider: openai|llamacpp|rustingstrata|basalt\n  \
           --base-url <URL>        Provider base URL override\n  \
           --thinking <LEVEL>      Thinking level: none|minimal|low|medium|high|xhigh|max\n  \
           --context-window <N>    Context window for the active model (openai only)\n  \
           --mode <sdd|normal>     Work mode override (default: config mode)\n  \
           --model <NAME>          Model override\n  \
           --session <PATH>        Resume this session file, or create it here\n  \
           --wall-min <MINUTES>    Wall-clock budget (default: {DEFAULT_WALL_MIN})\n  \
           --json                  Emit JSONL events on stdout\n  \
           --no-global             Embedded + project skills only\n  \
           --max-auto-answers <N>  Auto-answer cap for SDD runs (default: {DEFAULT_MAX_AUTO_ANSWERS})\n  \
           -h, --help              Print this help\n\n\
         Exit codes: 0 completed, 1 error, 2 wall-clock timeout\n"
    );
}

/// Consume the next argv token as a flag value.
///
/// Mirrors `take_value` in `respondami-bench/src/cli.rs` (the
/// design mandates hand-rolled parsers in both crates): a token
/// starting with `--` is never a value. Keep the two in sync.
fn take_value<I>(iter: &mut I, flag: &str) -> Result<String, String>
where
    I: Iterator<Item = String>,
{
    match iter.next() {
        Some(value) if !value.is_empty() && !value.starts_with("--") => Ok(value),
        _ => Err(format!("{flag} requires a value")),
    }
}

/// Parse the arguments after `run` into a [`RunArgs`].
///
/// # Examples
///
/// ```
/// use respondami::headless::{parse_run_args, ParseOutcome};
///
/// let args: Vec<String> = ["--task", "add two numbers"].into_iter().map(str::to_string).collect();
/// let ParseOutcome::Run(args) = parse_run_args(&args).unwrap() else {
///     panic!("expected a run");
/// };
/// assert_eq!(args.task.as_deref(), Some("add two numbers"));
/// assert!(parse_run_args(&["--bogus".to_string()]).is_err());
/// ```
///
/// # Errors
///
/// Returns a human-readable message for unknown flags, missing values,
/// invalid `--mode`/`--wall-min`/`--max-auto-answers`/`--provider`/
/// `--thinking`/`--context-window` values, `--config` combined with
/// `--no-config`, and for providing neither or both of `--task` / `--task-file`.
pub fn parse_run_args(argv: &[String]) -> Result<ParseOutcome, String> {
    let mut iter = argv.iter().cloned();
    let mut args = RunArgs::default();
    let mut task_file: Option<PathBuf> = None;
    let mut saw_task = false;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    while let Some(flag) = iter.next() {
        // Every flag here is scalar; a duplicate usually means a typo
        // that would silently change the run (`--task`/`--task-file`
        // are already guarded above).
        if !seen.insert(flag.clone()) {
            return Err(format!("duplicate flag: {flag}"));
        }
        match flag.as_str() {
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "--task" => {
                if saw_task || task_file.is_some() {
                    return Err("exactly one of --task / --task-file is required".to_string());
                }
                args.task = Some(take_value(&mut iter, "--task")?);
                saw_task = true;
            }
            "--task-file" => {
                if saw_task || task_file.is_some() {
                    return Err("exactly one of --task / --task-file is required".to_string());
                }
                task_file = Some(PathBuf::from(take_value(&mut iter, "--task-file")?));
            }
            "--config" => {
                args.config = Some(PathBuf::from(take_value(&mut iter, "--config")?));
            }
            "--no-config" => args.no_config = true,
            "--provider" => {
                let value = take_value(&mut iter, "--provider")?;
                args.provider = Some(ProviderKind::parse(&value).ok_or_else(|| {
                    format!("invalid --provider: {value} (expected openai|llamacpp|rustingstrata|basalt)")
                })?);
            }
            "--base-url" => {
                args.base_url = Some(take_value(&mut iter, "--base-url")?);
            }
            "--thinking" => {
                let value = take_value(&mut iter, "--thinking")?;
                args.thinking = Some(ThinkingLevel::from_token(&value).ok_or_else(|| {
                    format!(
                        "invalid --thinking: {value} (expected none|minimal|low|medium|high|xhigh|max)"
                    )
                })?);
            }
            "--context-window" => {
                let value = take_value(&mut iter, "--context-window")?;
                if value.starts_with('+') {
                    return Err(format!("invalid --context-window: {value}"));
                }
                args.context_window = Some(
                    value
                        .parse()
                        .map_err(|_e| format!("invalid --context-window: {value}"))?,
                );
            }
            "--mode" => {
                let value = take_value(&mut iter, "--mode")?;
                args.mode = Some(match value.as_str() {
                    "sdd" => WorkMode::Sdd,
                    "normal" => WorkMode::Normal,
                    other => return Err(format!("invalid --mode: {other} (expected sdd|normal)")),
                });
            }
            "--model" => {
                args.model = Some(take_value(&mut iter, "--model")?);
            }
            "--session" => {
                args.session = Some(PathBuf::from(take_value(&mut iter, "--session")?));
            }
            "--wall-min" => {
                let value = take_value(&mut iter, "--wall-min")?;
                // Reject a leading `+` (accepted by `str::parse`)
                // to match the wrapper script's digit-only grammar.
                if value.starts_with('+') {
                    return Err(format!("invalid --wall-min: {value}"));
                }
                let parsed: u64 = value
                    .parse()
                    .map_err(|_e| format!("invalid --wall-min: {value}"))?;
                if parsed > MAX_WALL_MIN {
                    return Err(format!(
                        "--wall-min must be at most {MAX_WALL_MIN} minutes: {value}"
                    ));
                }
                args.wall_min = parsed;
            }
            "--max-auto-answers" => {
                let value = take_value(&mut iter, "--max-auto-answers")?;
                if value.starts_with('+') {
                    return Err(format!("invalid --max-auto-answers: {value}"));
                }
                args.max_auto_answers = value
                    .parse()
                    .map_err(|_e| format!("invalid --max-auto-answers: {value}"))?;
            }
            "--json" => args.json = true,
            "--no-global" => args.no_global = true,
            other => return Err(format!("unknown flag: {other}")),
        }
    }

    if args.config.is_some() && args.no_config {
        return Err("--config and --no-config are mutually exclusive".to_string());
    }
    if !saw_task && task_file.is_none() {
        return Err("exactly one of --task / --task-file is required".to_string());
    }
    if let Some(path) = task_file {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read task file {}: {e}", path.display()))?;
        if content.trim().is_empty() {
            return Err(format!("task file {} is empty", path.display()));
        }
        args.task = Some(content);
    }
    Ok(ParseOutcome::Run(args))
}

/// What to do with `--session` before the first turn.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionAction {
    /// The path exists: load it via `load_session`.
    Resume(PathBuf),
    /// The path does not exist: create a new session there.
    CreateAt(PathBuf),
    /// No `--session`: create a default session in the store.
    Default,
}

/// Decide the session action from the `--session` flag and file existence.
#[must_use]
pub fn session_action(session: Option<&Path>, exists: bool) -> SessionAction {
    match session {
        Some(path) if exists => SessionAction::Resume(path.to_path_buf()),
        Some(path) => SessionAction::CreateAt(path.to_path_buf()),
        None => SessionAction::Default,
    }
}

/// What to do after a completed SDD turn, based on its final text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUp {
    /// Send the "decide and continue" auto-answer.
    AutoAnswer,
    /// Send the `implement` handoff (once per run).
    Handoff,
    /// End the run successfully.
    None,
}

/// Classify a completed turn's final text in SDD mode.
///
/// The refine closing phrase triggers a one-shot `implement` handoff;
/// a text ending in a question burns one auto-answer from the budget.
/// Normal mode never follows up — a single turn is the whole run.
///
/// # Examples
///
/// ```
/// use respondami::headless::{classify_final_text, FollowUp};
/// use respondami::tui::WorkMode;
///
/// assert_eq!(
///     classify_final_text("done?", WorkMode::Sdd, 0, 3, 0),
///     FollowUp::AutoAnswer
/// );
/// assert_eq!(
///     classify_final_text("done?", WorkMode::Normal, 0, 3, 0),
///     FollowUp::None
/// );
/// assert_eq!(
///     classify_final_text("done.", WorkMode::Sdd, 0, 3, 0),
///     FollowUp::None
/// );
/// ```
#[must_use]
pub fn classify_final_text(
    text: &str,
    mode: WorkMode,
    auto_answers_used: u32,
    max_auto_answers: u32,
    handoffs: u32,
) -> FollowUp {
    if mode != WorkMode::Sdd {
        return FollowUp::None;
    }
    // Trailing punctuation and closing quotes are tolerated (the
    // skill's verbatim sentence ends with a period; a model may
    // quote its own closing line), and both spellings match:
    // older skill copies carry the "futher" typo. The phrase may
    // appear as any line of the final text, not only as the last
    // line: models routinely append a summary after the closing
    // sentence.
    if handoffs == 0
        && text.lines().any(|line| {
            let line = line
                .trim()
                .trim_end_matches(['.', '!', '?', '"', '\'', '\u{201d}', '\u{2019}'])
                .trim_end();
            line.ends_with(HANDOFF_PHRASE)
                || line.ends_with("Design is complete and ready for futher review")
        })
    {
        return FollowUp::Handoff;
    }
    if text
        .trim()
        // Trim again: a spaced question mark ("done ?") leaves a
        // trailing space once the punctuation is stripped.
        .trim_end_matches(['.', '!', '"', '\'', '\u{201d}', '\u{2019}'])
        .trim_end()
        .ends_with('?')
        && auto_answers_used < max_auto_answers
    {
        // Stripping `.`/`!` first catches `?!` and `!?` endings;
        // `?` itself is kept so the question check can see it.
        FollowUp::AutoAnswer
    } else {
        FollowUp::None
    }
}

/// Select a model from autodiscovery results, preferring a loaded one.
///
/// With `requested`, select by exact name (error if absent). Otherwise the
/// first `loaded == Some(true)`, else the first `loaded == Some(false)`,
/// else the first entry.
///
/// # Errors
///
/// Returns an error when the list is empty or `requested` is not present.
pub fn select_discovered_model(
    models: &[DiscoveredModel],
    requested: Option<&str>,
) -> Result<DiscoveredModel, String> {
    if let Some(name) = requested {
        return models
            .iter()
            .find(|m| m.name == name)
            .cloned()
            .ok_or_else(|| format!("model '{name}' not found among discovered models"));
    }
    models
        .iter()
        .find(|m| m.loaded == Some(true))
        .or_else(|| models.iter().find(|m| m.loaded == Some(false)))
        .or_else(|| models.first())
        .cloned()
        .ok_or_else(|| "no models discovered from provider".to_string())
}

/// Capture `RESPONDAMI_API_KEY` into a process-global, scrubbing it
/// from the environment. This keeps the key out of persisted session
/// entries via the agent's shell tools (e.g. `printenv`).
///
/// Must be called from `main` before the tokio runtime is built:
/// `std::env::remove_var` is unsafe once other threads exist.
/// `run_headless` reads the captured key instead of the environment.
///
/// # Safety
///
/// Calling this after other threads have started is undefined
/// behavior: `std::env::remove_var` requires single-threaded access.
/// The only in-tree caller, `main`, calls it before building the
/// tokio runtime.
pub unsafe fn capture_api_key_env() {
    // Unconditionally replace the capture from the current env:
    // a re-run with the key unset or emptied must clear a stale
    // key, not keep it.
    // `var_os` (not `var`): a non-UTF-8 value must be scrubbed
    // too, even though it cannot be captured as a `String`.
    let present = std::env::var_os("RESPONDAMI_API_KEY");
    let key = present
        .as_deref()
        .and_then(|value| value.to_str())
        .filter(|key| !key.is_empty())
        .map(str::to_string);
    *CAPTURED_API_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = key;
    if present.is_some() {
        // Scrub unconditionally — even an empty or non-UTF-8 value
        // must not remain observable to the agent's shell tools.
        // SAFETY: this runs in `main` on the only thread that
        // exists; no tokio runtime or other thread has started yet.
        unsafe {
            std::env::remove_var("RESPONDAMI_API_KEY");
        }
    }
}

/// The API key captured by [`capture_api_key_env`], if any.
/// A mutex (not a `OnceLock`) so re-capture can replace a stale key.
/// Process-global by necessity: capture must happen in `main`
/// before the tokio runtime exists (so no thread can observe the
/// env var), i.e. before `run_headless`/`RunArgs` exist to thread
/// the key through. This crate's only production caller is `main`.
static CAPTURED_API_KEY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Test-only setter for the captured key, so tests that exercise
/// capture can restore the pre-test state.
#[cfg(test)]
pub(crate) fn test_set_captured_api_key(key: Option<String>) {
    *CAPTURED_API_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = key;
}

/// Test-only view of the captured key, for round-trip tests.
#[cfg(test)]
pub(crate) fn test_captured_api_key() -> Option<String> {
    CAPTURED_API_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Apply `--provider`, `--base-url`, `--thinking`, `--mode`, `--model`, and
/// `--context-window` overrides to a base config, in that order.
///
/// Pure and I/O-free so the flag semantics are unit-testable without a
/// runtime. The caller applies the API key afterwards (a `--provider`
/// replacement must not drop a captured key) and runs autodiscovery last.
///
/// `--provider` constructs the provider block fresh: `openai` gets a
/// single `models` entry for the active model (the `--model` value, or
/// [`DEFAULT_OPENAI_MODEL`]) with `vision: false` and the `--context-window`
/// value (default [`FALLBACK_CONTEXT_WINDOW`]); autodetecting providers
/// get no `models` block and an empty active model, resolved at runtime.
/// `--base-url` without `--provider` patches the URL of the loaded
/// provider; with `--provider` it sets the fresh block's URL.
/// `--context-window` without `--provider` patches the entry for the
/// active model; for autodetecting providers it is accepted and ignored,
/// since discovery replaces the model block.
pub fn apply_overrides(config: &mut Config, args: &RunArgs) {
    if let Some(provider) = args.provider {
        let base_url = args
            .base_url
            .clone()
            .unwrap_or_else(|| current_provider_url(&config.provider.settings).to_string());
        config.provider = provider_config(provider, &base_url, args);
    } else if let Some(base_url) = &args.base_url {
        set_provider_url(&mut config.provider.settings, base_url);
    }
    if let Some(thinking) = args.thinking {
        config.thinking_level = thinking;
    }
    if let Some(mode) = args.mode {
        config.mode = mode;
    }
    apply_model_and_context(config, args);
}

/// Build a fresh provider block for `--provider`, mirroring the model
/// list semantics of the deleted config generator.
fn provider_config(kind: ProviderKind, base_url: &str, args: &RunArgs) -> ProviderConfig {
    let settings = match kind {
        ProviderKind::OpenAI => ProviderSettings::OpenAI(OpenAISettings {
            url: base_url.to_string(),
            api_key: String::new(),
        }),
        ProviderKind::LlamaCpp => ProviderSettings::LlamaCpp(LlamaCppSettings {
            url: base_url.to_string(),
            api_key: String::new(),
        }),
        ProviderKind::RustingStrata => ProviderSettings::RustingStrata(RustingStrataSettings {
            url: base_url.to_string(),
            api_key: String::new(),
            vision: false,
        }),
        ProviderKind::Basalt => ProviderSettings::Basalt(BasaltSettings {
            url: base_url.to_string(),
            api_key: String::new(),
        }),
    };
    if kind == ProviderKind::OpenAI {
        let name = args
            .model
            .clone()
            .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string());
        ProviderConfig {
            settings,
            active_model: name.clone(),
            models: vec![ModelConfig {
                name,
                context_window: args.context_window.unwrap_or(FALLBACK_CONTEXT_WINDOW),
                // Vision support is unknown for a user-specified
                // model: default to false rather than send images a
                // text-only model may reject.
                vision: false,
            }],
            strip_images_after_view: false,
        }
    } else {
        // Autodetecting providers resolve models at runtime: no models
        // block, and the active model stays empty until discovery.
        ProviderConfig {
            settings,
            active_model: String::new(),
            models: Vec::new(),
            strip_images_after_view: false,
        }
    }
}

/// URL of a provider settings block, for `--base-url` defaulting when
/// `--provider` replaces the block.
fn current_provider_url(settings: &ProviderSettings) -> &str {
    match settings {
        ProviderSettings::OpenAI(settings) => &settings.url,
        ProviderSettings::LlamaCpp(settings) => &settings.url,
        ProviderSettings::RustingStrata(settings) => &settings.url,
        ProviderSettings::Basalt(settings) => &settings.url,
    }
}

/// Patch the URL of whichever provider settings block is loaded.
fn set_provider_url(settings: &mut ProviderSettings, url: &str) {
    match settings {
        ProviderSettings::OpenAI(settings) => settings.url = url.to_string(),
        ProviderSettings::LlamaCpp(settings) => settings.url = url.to_string(),
        ProviderSettings::RustingStrata(settings) => settings.url = url.to_string(),
        ProviderSettings::Basalt(settings) => settings.url = url.to_string(),
    }
}

/// Apply `--model` and `--context-window` to the (possibly replaced)
/// provider block. Preserves the previous `--model` upsert rule:
/// an unknown model for a non-autodetecting provider gets a fallback
/// entry; for autodetecting providers `--model` only records the
/// requested name, and `--context-window` is ignored.
fn apply_model_and_context(config: &mut Config, args: &RunArgs) {
    let autodetects = config.provider.settings.autodetects_models();
    if let Some(model) = &args.model {
        config.provider.active_model = model.clone();
        if !autodetects && !config.provider.models.iter().any(|m| m.name == *model) {
            config.provider.models.push(ModelConfig {
                name: model.clone(),
                context_window: args.context_window.unwrap_or(FALLBACK_CONTEXT_WINDOW),
                // Unknown vision support: default to false
                // (existing entries keep their own flag).
                vision: false,
            });
        }
    }
    if let Some(context_window) = args.context_window
        && !autodetects
    {
        if let Some(entry) = config
            .provider
            .models
            .iter_mut()
            .find(|m| m.name == config.provider.active_model)
        {
            entry.context_window = context_window;
        } else if let Some(entry) = config.provider.models.first_mut() {
            entry.context_window = context_window;
        }
    }
}

/// Apply `RESPONDAMI_API_KEY` to the active provider settings in memory.
fn apply_api_key(config: &mut Config, key: &str) {
    match &mut config.provider.settings {
        ProviderSettings::OpenAI(settings) => settings.api_key = key.to_string(),
        ProviderSettings::LlamaCpp(settings) => settings.api_key = key.to_string(),
        ProviderSettings::RustingStrata(settings) => settings.api_key = key.to_string(),
        ProviderSettings::Basalt(settings) => settings.api_key = key.to_string(),
    }
}

/// Render a model-discovery failure, hinting at the API key when
/// the server rejected the request and no key was captured.
#[must_use]
pub(crate) fn discovery_error_message(error: &ProviderError, has_key: bool) -> String {
    let mut message = format!("model discovery failed: {error}");
    if !has_key && matches!(error, ProviderError::Http { status: 401, .. }) {
        message.push_str(
            " (no RESPONDAMI_API_KEY was captured; if the server requires one, set it and re-run)",
        );
    }
    message
}

/// Record a discovered model as the active model with a `ModelConfig`.
pub(crate) fn apply_discovered_model(config: &mut Config, discovered: &DiscoveredModel) {
    config.provider.active_model = discovered.name.clone();
    let entry = ModelConfig {
        name: discovered.name.clone(),
        context_window: discovered.context_length.unwrap_or(FALLBACK_CONTEXT_WINDOW),
        // Unknown vision defaults to `false`, matching the TUI
        // startup rule: never send images a model may not see.
        vision: discovered.vision.unwrap_or(false),
    };
    if let Some(existing) = config
        .provider
        .models
        .iter_mut()
        .find(|m| m.name == discovered.name)
    {
        *existing = entry;
    } else {
        config.provider.models.push(entry);
    }
}

/// Load the hook registry for a headless run, matching `App::new`'s initial
/// load. With `no_global`, only project hooks are loaded.
async fn build_hook_registry(cwd: &Path, no_global: bool) -> HookRegistry {
    if no_global {
        let mut registry = HookRegistry::new();
        for hook in load_directory_hooks(&cwd.join(".respondami"), HookSource::Project).await {
            registry.add(hook);
        }
        registry
    } else {
        load_all_hooks(&Config::config_dir(), cwd).await
    }
}

/// Outcome of one agent turn (a single `run_agent_with_snapshot` spawn).
#[derive(Debug)]
enum TurnOutcome {
    /// The agent finished with `Done(Ok(()))`.
    Completed,
    /// The wall-clock deadline expired; the agent was cancelled.
    TimedOut,
    /// The agent finished with `Done(Err(..))` or the channel closed early.
    Failed(String),
    /// `NeedsCompaction` signalled; restart after inline compaction.
    Compaction { retry_user_message: Option<String> },
    /// `LoopDetected` signalled; cut the looped entries and restart with
    /// the kind-specific recovery prompt.
    LoopDetected { report: crate::agent::LoopReport },
}

/// Outcome of the whole headless run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// All turns completed.
    Success,
    /// Config, discovery, or agent failure.
    Failed,
    /// The wall-clock budget expired.
    TimedOut,
}

impl RunOutcome {
    /// Map the outcome to a process exit code (0 / 1 / 2).
    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Success => 0,
            Self::Failed => 1,
            Self::TimedOut => 2,
        }
    }
}

/// Outcome of an inline compaction attempt.
enum CompactResult {
    Done,
    /// The compaction provider outlived the wall-clock deadline.
    TimedOut,
    Failed(String),
}

/// Per-run driver state: one [`SessionStore`], one session, one deadline.
struct Driver {
    config: Config,
    cwd: PathBuf,
    skills: Vec<Skill>,
    store: SessionStore,
    history_guard: Arc<Mutex<HistoryGuard>>,
    rtk_state: rtk::RtkState,
    hook_registry: HookRegistry,
    json: bool,
    max_auto_answers: u32,
    deadline: tokio::time::Instant,
    turn: u32,
    auto_answers: u32,
    handoffs: u32,
    loop_recoveries: u32,
    /// Cancel senders for live subagents, keyed by tool call id. On
    /// deadline expiry the driver cancels the parent channel *and* every
    /// sender here, so a running subagent cannot outlive `--wall-min`.
    subagent_cancels: std::collections::HashMap<String, watch::Sender<bool>>,
    /// Usage accounting for this run (prompt max+delta, completion
    /// sum), keyed per request stream.
    usage: UsageTracker,
    /// Sticky flag: a session persistence error occurred. The run
    /// reports failure at `finish` so a truncated session file is
    /// never presented as a successful run.
    persist_failed: bool,
}

/// Running prompt max and completion sum for one request stream.
#[derive(Debug, Default, Clone, Copy)]
struct StreamUsage {
    prompt_max: u32,
    completion_sum: u32,
    /// Running max of the provider-reported `total_tokens`, folded
    /// with the same max+delta rule as prompt tokens.
    total_max: u32,
}

/// Usage accounting for one run, keyed by request stream (`""` for the
/// main thread, the subagent id for subagents). Prompt tokens use
/// max+delta (the conversation prefix is re-sent per request); completion
/// tokens sum per request (generated fresh, never cached).
pub(crate) struct UsageTracker {
    /// Current-turn prompt max and completion sum, per stream.
    current: std::collections::HashMap<String, StreamUsage>,
    /// Previous-turn prompt max, per stream (the max+delta baseline).
    /// Completions need no baseline: `current` is drained each
    /// `accumulate`, so each turn's completion sum is added outright.
    previous_prompt_max: std::collections::HashMap<String, u32>,
    /// Previous-turn provider-reported total max, per stream.
    previous_total_max: std::collections::HashMap<String, u32>,
    /// Cumulative totals reported in the `done` event.
    pub(crate) cumulative: Usage,
}

impl UsageTracker {
    pub(crate) fn new() -> Self {
        Self {
            current: std::collections::HashMap::new(),
            previous_prompt_max: std::collections::HashMap::new(),
            previous_total_max: std::collections::HashMap::new(),
            cumulative: Usage::default(),
        }
    }

    /// Fold one usage event into its stream's current-turn tracking:
    /// prompt takes the running max, completions accumulate as a sum
    /// (exactly one `Usage` event per request).
    pub(crate) fn fold(&mut self, stream: &str, usage: &Usage) {
        let entry = self.current.entry(stream.to_string()).or_default();
        entry.prompt_max = entry.prompt_max.max(usage.prompt_tokens);
        entry.completion_sum = entry.completion_sum.saturating_add(usage.completion_tokens);
        entry.total_max = entry.total_max.max(usage.total_tokens);
    }

    /// Fold one stream's current-turn usage into the cumulative
    /// totals, then drop it from `current`. Used by `accumulate`
    /// (every stream) and by `reset_stream` (one stream, before its
    /// baseline is cleared, so pre-compaction usage is not lost).
    fn accumulate_stream(&mut self, stream: &str) {
        let Some(current) = self.current.remove(stream) else {
            return;
        };
        let previous = self.previous_prompt_max.get(stream).copied();
        let prompt_delta = current.prompt_max.saturating_sub(previous.unwrap_or(0));
        let previous_total = self.previous_total_max.get(stream).copied();
        let total_delta = current
            .total_max
            .saturating_sub(previous_total.unwrap_or(0));
        self.cumulative.prompt_tokens = self.cumulative.prompt_tokens.saturating_add(prompt_delta);
        self.cumulative.completion_tokens = self
            .cumulative
            .completion_tokens
            .saturating_add(current.completion_sum);
        // Provider-reported total folded by max+delta, so tokens a
        // provider counts only in `total_tokens` (cached input, tool
        // tokens) still reach the reported cumulative.
        self.cumulative.total_tokens = self.cumulative.total_tokens.saturating_add(total_delta);
        self.previous_prompt_max
            .insert(stream.to_string(), current.prompt_max);
        self.previous_total_max
            .insert(stream.to_string(), current.total_max);
    }

    /// Fold every stream's current-turn usage into the cumulative
    /// totals: max+delta for prompts and provider totals, sum delta
    /// for completions.
    pub(crate) fn accumulate(&mut self) {
        let streams: Vec<String> = self.current.keys().cloned().collect();
        for stream in streams {
            self.accumulate_stream(&stream);
        }
    }

    /// Drop all baselines after the history was rewritten (compaction
    /// or loop cut), so the next turn's smaller prompt tokens do not
    /// saturate the delta to 0.
    fn reset_baseline(&mut self) {
        self.previous_prompt_max.clear();
        self.previous_total_max.clear();
    }

    /// Reset one stream after its history was rewritten (subagent
    /// compaction): the post-compaction prompt is a new segment.
    /// Current-turn usage is accumulated first so pre-compaction
    /// requests still count, then the baseline is cleared.
    fn reset_stream(&mut self, stream: &str) {
        self.accumulate_stream(stream);
        self.previous_prompt_max.remove(stream);
        self.previous_total_max.remove(stream);
    }
}

impl Driver {
    fn emit(&self, event: serde_json::Value) {
        if self.json {
            println!("{event}");
        } else if let Some(kind) = event.get("event").and_then(serde_json::Value::as_str) {
            // The terminal `done` event carries the outcome a
            // human user would otherwise never see in plain mode.
            if kind == "done" {
                eprintln!("[respondami run] done: {event}");
            } else {
                eprintln!("[respondami run] {kind}");
            }
        }
    }

    fn reset_history_guard(&self) {
        self.history_guard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset();
    }

    fn fold_usage(&mut self, stream: &str, usage: &Usage) {
        self.usage.fold(stream, usage);
    }

    /// Fold every stream's current-turn usage into the cumulative
    /// totals using the max+delta pattern for prompts and provider
    /// totals and the sum delta for completions, independently per
    /// stream.
    fn accumulate_turn_usage(&mut self) {
        self.usage.accumulate();
    }

    fn reset_usage_baseline(&mut self) {
        self.usage.reset_baseline();
    }

    /// Reset one stream's usage tracking after its history was rewritten
    /// (subagent compaction): the post-compaction prompt is a new
    /// segment and must not be folded against the pre-compaction max.
    fn reset_stream_baseline(&mut self, stream: &str) {
        self.usage.reset_stream(stream);
    }

    /// Run one agent turn and drain its events until a terminal signal.
    ///
    /// Returns the outcome plus the final assistant text of *this* turn
    /// (the last `SaveAssistantMessage` seen; empty for reasoning-only
    /// turns, which save no assistant message).
    async fn run_turn(&mut self, user_msg: String, is_reprompt: bool) -> (TurnOutcome, String) {
        // An already-expired deadline must not persist an orphan user
        // message with no response (a resumed session would then show
        // two consecutive user turns). Emit a paired turn_started/
        // turn_done so `--json` consumers keep the pairing invariant.
        if tokio::time::Instant::now() >= self.deadline {
            self.turn += 1;
            self.emit(serde_json::json!({
                "event": "turn_started",
                "turn": self.turn,
            }));
            self.emit(serde_json::json!({
                "event": "turn_done",
                "turn": self.turn,
                "timed_out": true,
            }));
            return (TurnOutcome::TimedOut, String::new());
        }
        self.turn += 1;
        self.emit(serde_json::json!({
            "event": "turn_started",
            "turn": self.turn,
        }));
        // A session resumed after a timeout ends in an unanswered
        // user message; drop it before building context so this
        // turn's message supersedes it instead of following it as a
        // second consecutive user turn. If the drop fails, fail the
        // turn rather than append over the undropped message.
        if let Err(e) = self.store.drop_trailing_user_message() {
            let reason = format!("failed to drop trailing user message: {e}");
            self.emit(serde_json::json!({
                "event": "turn_done",
                "turn": self.turn,
                "failed": true,
                "error": reason,
            }));
            return (TurnOutcome::Failed(reason), String::new());
        }

        let (context_messages, agents_md_error) =
            build_context_with_system(&mut self.store, &self.cwd, &self.skills);
        if let Some(err) = agents_md_error {
            tracing::warn!(error = %err, "Could not load AGENTS.md");
        }
        let parent_id = self.store.last_entry_id();
        let message = if is_reprompt {
            AgentMessage::user_reprompt(user_msg.clone())
        } else {
            AgentMessage::user(user_msg.clone())
        };
        if let Err(e) = self.store.append_message(parent_id, message) {
            let reason = format!("failed to save user message: {e}");
            // Pair the earlier `turn_started` so `--json`
            // consumers never see an unterminated turn.
            self.emit(serde_json::json!({
                "event": "turn_done",
                "turn": self.turn,
                "failed": true,
                "error": reason,
            }));
            return (TurnOutcome::Failed(reason), String::new());
        }

        let (tx, mut rx) = mpsc::channel::<AgentEvent>(EVENT_CHANNEL_CAP);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let agent_handle = tokio::spawn(run_agent_with_snapshot(
            context_messages,
            user_msg,
            self.config.clone(),
            self.cwd.clone(),
            ToolRegistry::new(),
            self.hook_registry.clone(),
            self.skills.clone(),
            tx,
            cancel_rx,
            self.rtk_state.clone(),
            self.history_guard.clone(),
            None,
            None,
        ));

        let mut final_text = String::new();
        let deadline = self.deadline;
        let drain = async {
            let mut outcome = TurnOutcome::Failed("agent event channel closed early".to_string());
            while let Some(event) = rx.recv().await {
                if let Some(terminal) = self.handle_event(event, &mut final_text) {
                    outcome = terminal;
                    break;
                }
            }
            outcome
        };
        let outcome = if let Ok(outcome) = tokio::time::timeout_at(deadline, drain).await {
            // The terminal event arrived, but bound the join anyway:
            // an agent task that ignores completion would otherwise
            // overrun `--wall-min` past the deadline. Keep the
            // observed outcome either way: the work already
            // finished and persisted, so a lingering task must not
            // retroactively turn a success into a timeout.
            let abort_handle = agent_handle.abort_handle();
            if tokio::time::timeout(CANCEL_GRACE, agent_handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
            outcome
        } else {
            let _ = cancel_tx.send(true);
            for tx in self.subagent_cancels.values() {
                let _ = tx.send(true);
            }
            // The task is about to be aborted, so the
            // `ToolCallDone` cleanup may never arrive; drop the
            // stale senders now.
            self.subagent_cancels.clear();
            let abort_handle = agent_handle.abort_handle();
            if tokio::time::timeout(CANCEL_GRACE, agent_handle)
                .await
                .is_err()
            {
                // `timeout` dropped the JoinHandle, detaching the
                // task; abort it explicitly so it cannot linger.
                abort_handle.abort();
            }
            TurnOutcome::TimedOut
        };

        self.accumulate_turn_usage();
        match &outcome {
            TurnOutcome::Completed => {
                self.emit(serde_json::json!({
                    "event": "turn_done",
                    "turn": self.turn,
                }));
            }
            TurnOutcome::TimedOut => {
                self.emit(serde_json::json!({
                    "event": "turn_done",
                    "turn": self.turn,
                    "timed_out": true,
                }));
            }
            TurnOutcome::Failed(reason) => {
                // Pair the earlier `turn_started` so `--json`
                // consumers never see an unterminated turn.
                self.emit(serde_json::json!({
                    "event": "turn_done",
                    "turn": self.turn,
                    "failed": true,
                    "error": reason,
                }));
                tracing::error!(reason = %reason, "Headless turn failed");
            }
            TurnOutcome::Compaction { .. } => {
                self.emit(serde_json::json!({
                    "event": "compaction",
                    "turn": self.turn,
                }));
                // Pair the `turn_started` like every other outcome.
                self.emit(serde_json::json!({
                    "event": "turn_done",
                    "turn": self.turn,
                    "compacted": true,
                }));
            }
            TurnOutcome::LoopDetected { .. } => {
                self.emit(serde_json::json!({
                    "event": "loop_recovery",
                    "turn": self.turn,
                }));
                self.emit(serde_json::json!({
                    "event": "turn_done",
                    "turn": self.turn,
                    "loop_recovery": true,
                }));
            }
        }
        (outcome, final_text)
    }

    /// Handle one agent event, persisting save events like the TUI.
    ///
    /// Returns `Some` for a terminal event (`Done`, `NeedsCompaction`,
    /// `LoopDetected`) that ends the turn's drain loop.
    fn handle_event(&mut self, event: AgentEvent, final_text: &mut String) -> Option<TurnOutcome> {
        match event {
            AgentEvent::Token(_) => None,
            AgentEvent::Usage(usage) => {
                self.fold_usage("", &usage);
                None
            }
            AgentEvent::SaveAssistantMessage { content, usage } => {
                // Only text-bearing saves update the turn's final
                // text: a tool-call-only save has no text and must not
                // erase a closing question saved earlier in the turn.
                let text: String = content
                    .iter()
                    .filter_map(|block| match block {
                        crate::session::ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.is_empty() {
                    *final_text = text;
                }
                self.save_message(AgentMessage::assistant_with_blocks(content, usage));
                None
            }
            AgentEvent::SaveToolResult {
                tool_call_id,
                tool_name,
                tool_args,
                result,
                images,
                has_error,
                cancelled,
                rtk_original,
            } => {
                self.save_message(AgentMessage::tool_with_flags(
                    tool_call_id,
                    tool_name,
                    tool_args,
                    result,
                    images,
                    has_error,
                    cancelled,
                    rtk_original,
                ));
                None
            }
            AgentEvent::StripImages { tool_call_ids } => {
                if let Err(e) = self.store.strip_tool_images(&tool_call_ids) {
                    self.persist_failed = true;
                    tracing::error!(error = %e, "Failed to strip tool images");
                }
                None
            }
            AgentEvent::Subagent { id, inner } => {
                self.handle_subagent_event(&id, *inner);
                None
            }
            AgentEvent::NeedsCompaction {
                retry_user_message, ..
            } => Some(TurnOutcome::Compaction { retry_user_message }),
            AgentEvent::LoopDetected { report } => Some(TurnOutcome::LoopDetected { report }),
            AgentEvent::Done(result) => match result {
                Ok(()) => Some(TurnOutcome::Completed),
                Err(abort) => Some(TurnOutcome::Failed(format!("{abort:?}"))),
            },
            AgentEvent::ToolCallStart {
                tool_call_id,
                cancel_tx,
                ..
            } => {
                // A tool call means the turn continues: any text
                // saved before it is intermediate, not final. Clear
                // so a reasoning-only final response (no assistant
                // save) classifies as empty, not stale.
                final_text.clear();
                if let Some(tx) = cancel_tx {
                    self.subagent_cancels.insert(tool_call_id, tx);
                }
                None
            }
            AgentEvent::ToolCallDone { tool_call_id, .. } => {
                self.subagent_cancels.remove(&tool_call_id);
                None
            }
            AgentEvent::SkillActivation { skill_name } => {
                // Mirror the TUI: register the skill's hooks on the
                // driver's registry (cloned per turn, so later turns
                // keep them) and persist the activation to the session
                // header so resumed/feedback turns re-inject it.
                if let Some(skill) = self.skills.iter().find(|s| s.name == skill_name) {
                    crate::hooks::register_skill_hooks(&mut self.hook_registry, skill);
                }
                if let Err(e) = self.store.add_activated_skill(&skill_name)
                    && self.store.has_active_session()
                {
                    tracing::error!(error = %e, skill = %skill_name, "Failed to persist skill activation");
                    self.persist_failed = true;
                }
                None
            }
            // Progress, hook, and display events carry nothing the headless
            // driver must act on.
            _ => None,
        }
    }

    /// Persist a subagent's save events under its id, mirroring the TUI.
    fn handle_subagent_event(&mut self, id: &str, event: AgentEvent) {
        match event {
            AgentEvent::Usage(usage) => {
                // Each subagent is its own request stream: fold into its
                // own max, never into the main thread's.
                self.fold_usage(id, &usage);
            }
            // No ToolCallDone arm here: `subagent_cancels` is keyed
            // by the parent tool-call id (stored in the ToolCallStart
            // arm), so the inner id cannot remove the right entry;
            // the parent's top-level ToolCallDone arm does the
            // cleanup.
            AgentEvent::SaveAssistantMessage { content, usage } => {
                let parent_id = self.store.last_entry_id();
                if let Err(e) = self.store.append_subagent_message(
                    id,
                    parent_id,
                    AgentMessage::assistant_with_blocks(content, usage),
                ) {
                    tracing::error!(error = %e, subagent_id = %id, "Failed to save subagent assistant message");
                    self.persist_failed = true;
                }
            }
            AgentEvent::SaveToolResult {
                tool_call_id,
                tool_name,
                tool_args,
                result,
                images,
                has_error,
                cancelled,
                rtk_original,
            } => {
                let parent_id = self.store.last_entry_id();
                if let Err(e) = self.store.append_subagent_message(
                    id,
                    parent_id,
                    AgentMessage::tool_with_flags(
                        tool_call_id,
                        tool_name,
                        tool_args,
                        result,
                        images,
                        has_error,
                        cancelled,
                        rtk_original,
                    ),
                ) {
                    tracing::error!(error = %e, subagent_id = %id, "Failed to save subagent tool result");
                    self.persist_failed = true;
                }
            }
            AgentEvent::CompactionApplied {
                summary,
                cut_index,
                tokens_before,
            } => {
                // Mirror the child's in-place compaction into the
                // session, as the TUI does, and restart this stream's
                // usage accounting from the new segment.
                if let Err(e) =
                    self.store
                        .apply_subagent_compaction(id, summary, cut_index, tokens_before)
                {
                    self.persist_failed = true;
                    tracing::error!(error = %e, subagent_id = %id, "Failed to apply subagent compaction");
                }
                self.reset_stream_baseline(id);
            }
            _ => {}
        }
    }

    /// Persist a main-conversation message, chained on the last entry.
    fn save_message(&mut self, message: AgentMessage) {
        let parent_id = self.store.last_entry_id();
        if let Err(e) = self.store.append_message(parent_id, message) {
            self.persist_failed = true;
            tracing::error!(error = %e, "Failed to save message");
        }
    }

    /// Compact inline via [`CompactionEngine`], then restart the turn.
    ///
    /// Bounded by the same wall-clock deadline as agent turns: a hanging
    /// compaction provider must not keep the process alive past
    /// `--wall-min`.
    ///
    /// # Errors
    ///
    /// Returns [`CompactResult::Failed`] when the provider cannot be
    /// built, compaction fails, or the rewrite cannot be applied; the
    /// session file stays intact.
    async fn compact(&mut self) -> CompactResult {
        let provider = match build_provider(&self.config) {
            Ok(provider) => provider,
            Err(e) => {
                return CompactResult::Failed(format!(
                    "failed to build provider for compaction: {e}"
                ));
            }
        };
        let engine = CompactionEngine::from_config(&self.config);
        let deadline = self.deadline;
        let plan = match tokio::time::timeout_at(
            deadline,
            engine.compute_compaction(
                provider,
                self.config.clone(),
                self.store.entries().to_vec(),
                self.cwd.clone(),
                self.skills.clone(),
                None,
            ),
        )
        .await
        {
            Ok(Ok(plan)) => plan,
            Ok(Err(e)) => return CompactResult::Failed(format!("compaction failed: {e}")),
            Err(_) => return CompactResult::TimedOut,
        };
        if let Err(e) =
            self.store
                .apply_compaction(plan.summary, plan.cut_index, plan.tokens_before)
        {
            return CompactResult::Failed(format!("failed to apply compaction: {e}"));
        }
        self.reset_history_guard();
        // The compacted window starts a new baseline: without this reset
        // the next turn's smaller prompt_tokens saturates the delta to 0.
        self.reset_usage_baseline();
        CompactResult::Done
    }

    /// Drive turns until completion, failure, or timeout.
    async fn drive(&mut self, first_message: String) -> RunOutcome {
        let mut next_message = first_message;
        // Only the first message is a genuine user prompt; every follow-up
        // (compaction continuation, loop recovery, auto-answer, handoff)
        // is a behind-the-scenes re-prompt, hidden on resume display.
        let mut next_is_reprompt = false;
        loop {
            let (outcome, final_text) = self.run_turn(next_message, next_is_reprompt).await;
            next_is_reprompt = true;
            match outcome {
                TurnOutcome::Completed => {
                    match classify_final_text(
                        &final_text,
                        self.config.mode,
                        self.auto_answers,
                        self.max_auto_answers,
                        self.handoffs,
                    ) {
                        FollowUp::AutoAnswer => {
                            self.auto_answers += 1;
                            self.emit(serde_json::json!({
                                "event": "auto_answer",
                                "turn": self.turn,
                                "count": self.auto_answers,
                            }));
                            next_message = AUTO_ANSWER_MESSAGE.to_string();
                        }
                        FollowUp::Handoff => {
                            self.handoffs += 1;
                            self.emit(serde_json::json!({
                                "event": "handoff",
                                "turn": self.turn,
                            }));
                            next_message = HANDOFF_MESSAGE.to_string();
                        }
                        FollowUp::None => return RunOutcome::Success,
                    }
                }
                TurnOutcome::Compaction { retry_user_message } => {
                    // Inline compaction, then restart with the retry message
                    // (Overflow) or a continuation (threshold).
                    match self.compact().await {
                        CompactResult::Done => {
                            next_message = retry_user_message
                                .unwrap_or_else(|| COMPACTION_CONTINUATION.to_string());
                        }
                        CompactResult::TimedOut => return RunOutcome::TimedOut,
                        CompactResult::Failed(e) => {
                            tracing::error!(error = %e, "compaction failed");
                            return RunOutcome::Failed;
                        }
                    }
                }
                TurnOutcome::LoopDetected { report } => {
                    let max = self.config.loop_detection.max_recoveries;
                    if self.loop_recoveries >= max {
                        tracing::error!(max_recoveries = max, "Loop recovery budget exhausted");
                        return RunOutcome::Failed;
                    }
                    self.loop_recoveries += 1;
                    let entries = self.store.entries().to_vec();
                    let cut_index = match report.kind {
                        LoopKind::ToolCall => {
                            find_loop_cut_index(&entries, &report.tool_name, &report.canonical_args)
                        }
                        // The agent loop currently only emits
                        // ToolCall/Thinking; text-echo detection is
                        // TUI-only (recorded at `Done`). The arm
                        // stays for exhaustiveness if that changes.
                        LoopKind::TextEcho => find_text_loop_cut_index(
                            &entries,
                            &report.canonical_args,
                            report.window_start,
                        ),
                        LoopKind::Thinking => find_thinking_loop_cut_index(
                            &entries,
                            &report.canonical_args,
                            self.config.loop_detection.thinking_window,
                            self.config.loop_detection.thinking_similarity,
                        ),
                    };
                    if let Err(e) = self.store.apply_loop_cut(
                        cut_index,
                        &report.tool_name,
                        &report.args_preview,
                        report.count,
                    ) {
                        tracing::error!(error = %e, "Loop cut failed");
                        return RunOutcome::Failed;
                    }
                    // The history was rewritten: reset the guard baseline
                    // and the usage baseline, as after compaction.
                    self.reset_history_guard();
                    self.reset_usage_baseline();
                    next_message = match report.kind {
                        LoopKind::ToolCall => loop_recovery_prompt(
                            &report.tool_name,
                            &report.args_preview,
                            report.count,
                            self.loop_recoveries,
                            max,
                        ),
                        LoopKind::TextEcho => text_loop_recovery_prompt(
                            &report.args_preview,
                            report.count,
                            self.loop_recoveries,
                            max,
                        ),
                        LoopKind::Thinking => thinking_loop_recovery_prompt(
                            &report.args_preview,
                            report.count,
                            self.loop_recoveries,
                            max,
                        ),
                    };
                }
                TurnOutcome::TimedOut => return RunOutcome::TimedOut,
                TurnOutcome::Failed(reason) => {
                    tracing::error!(reason = %reason, "Headless run failed");
                    return RunOutcome::Failed;
                }
            }
        }
    }

    /// Emit the final `done` event and return the exit code. A run
    /// whose session persistence failed is reported as an error even
    /// when every turn completed.
    fn finish(&self, outcome: RunOutcome) -> i32 {
        let outcome = if self.persist_failed && outcome == RunOutcome::Success {
            tracing::error!("session persistence failed during run; reporting error");
            RunOutcome::Failed
        } else {
            outcome
        };
        let reason = match outcome {
            RunOutcome::Success => "success",
            RunOutcome::Failed => "error",
            RunOutcome::TimedOut => "timeout",
        };
        self.emit(done_event(
            outcome.exit_code(),
            reason,
            &self.config.provider.active_model,
            &self.usage.cumulative,
            self.auto_answers,
            self.handoffs,
            self.turn,
        ));
        outcome.exit_code()
    }
}

/// Entry point for `respondami run <args>`: returns the process exit code.
///
/// All failures are reported and mapped to exit codes (0 for success,
/// 1 for errors, 2 for wall-clock timeout) rather than propagated.
///
/// Single-invocation contract: `main` calls [`capture_api_key_env`]
/// before the tokio runtime exists; a second in-process call reuses
/// that capture, so callers should invoke this once per process.
pub async fn run_headless(argv: &[String]) -> i32 {
    crate::logging::init();
    let args = match parse_run_args(argv) {
        Ok(ParseOutcome::Help) => {
            print_usage();
            let _ = std::io::stdout().flush();
            return 0;
        }
        Ok(ParseOutcome::Run(args)) => args,
        Err(message) => {
            eprintln!("respondami run: {message}");
            // Under `--json` stdout is JSONL: usage text would corrupt
            // the stream, so only the `done` event goes there.
            if !argv.iter().any(|arg| arg == "--json") {
                print_usage();
            }
            emit_error_done(argv);
            return 1;
        }
    };

    match run_headless_inner(&args).await {
        Ok(code) => code,
        Err(e) => {
            tracing::error!(error = ?e, "respondami run failed");
            eprintln!("respondami run: {e:#}");
            emit_error_done(argv);
            1
        }
    }
}

/// Build the final `done` event shared by [`Driver::finish`] and
/// [`emit_error_done`], so the two shapes cannot drift.
fn done_event(
    exit: i32,
    reason: &str,
    model: &str,
    usage: &Usage,
    auto_answers: u32,
    handoffs: u32,
    turns: u32,
) -> serde_json::Value {
    serde_json::json!({
        "event": "done",
        "exit": exit,
        "reason": reason,
        "model": model,
        "usage": {
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
        },
        "auto_answers": auto_answers,
        "handoffs": handoffs,
        "turns": turns,
    })
}

/// Emit a final `done` event for failures before the driver starts, so
/// `--json` consumers always see one. No-op without `--json`.
fn emit_error_done(argv: &[String]) {
    if !argv.iter().any(|arg| arg == "--json") {
        return;
    }
    println!("{}", done_event(1, "error", "", &Usage::default(), 0, 0, 0));
    let _ = std::io::stdout().flush();
}

async fn run_headless_inner(args: &RunArgs) -> anyhow::Result<i32> {
    // Anchor the wall-clock budget at entry so discovery, session
    // creation, and skill/hook loading count against `--wall-min`
    // instead of running outside it.
    let deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(
            args.wall_min.saturating_mul(SECONDS_PER_MINUTE),
        ))
        .context("--wall-min is too large")?;
    // Fail loudly if the key is still in the environment: capture
    // (and scrubbing) must happen in `main` before the runtime is
    // built; proceeding here would run with an empty key and leak
    // the secret to the agent's shell tools.
    if CAPTURED_API_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_none()
        && std::env::var("RESPONDAMI_API_KEY").is_ok_and(|key| !key.is_empty())
    {
        anyhow::bail!(
            "RESPONDAMI_API_KEY present but not captured: call capture_api_key_env before the tokio runtime"
        );
    }
    let cwd = std::env::current_dir().context("failed to determine current directory")?;

    // Load the config, then apply in-memory overrides only. A
    // non-default `--config` file is never rewritten. Exception:
    // the default config path keeps `Config::load`'s create/migrate
    // write-back (migration only), so a first run may create it.
    // With `--no-config`, start from `Config::default()` in memory and
    // write no file at all.
    let mut config = if args.no_config {
        Config::default()
    } else {
        match &args.config {
            Some(path) => Config::load_from(path)?,
            None => Config::load()?,
        }
    };
    apply_overrides(&mut config, args);
    // Clone out from under the lock; `apply_api_key` takes `&str`.
    let captured_key = CAPTURED_API_KEY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(key) = captured_key.as_deref() {
        apply_api_key(&mut config, key);
    }

    // Autodiscovery resolves the model before any session is created, so a
    // discovery failure leaves no half-written state and is fatal rather
    // than silently falling back to an unintended model.
    if config.provider.settings.autodetects_models() {
        let provider = build_provider(&config)
            .map_err(|e| anyhow::anyhow!("failed to build provider: {e}"))?;
        // Discovery counts against `--wall-min` like every other
        // phase: a hanging model server must time out, not block
        // the run indefinitely.
        let discovered = match tokio::time::timeout_at(deadline, provider.list_models()).await {
            Ok(Ok(discovered)) => discovered,
            Ok(Err(e)) => {
                return Err(anyhow::anyhow!(
                    "{}",
                    discovery_error_message(&e, captured_key.is_some())
                ));
            }
            Err(_elapsed) => {
                if args.json {
                    println!(
                        "{}",
                        done_event(2, "timeout", "", &Usage::default(), 0, 0, 0)
                    );
                    let _ = std::io::stdout().flush();
                }
                eprintln!("respondami run: timed out during model discovery");
                return Ok(2);
            }
        };
        let selected = select_discovered_model(&discovered, args.model.as_deref())
            .map_err(anyhow::Error::msg)?;
        apply_discovered_model(&mut config, &selected);
    }

    // One session for the process lifetime. Config/discovery errors above
    // happen before this point, so a bad run leaves no session behind.
    let mut store = SessionStore::new(&cwd);
    let action = session_action(
        args.session.as_deref(),
        // `symlink_metadata` (not `exists`) so a dangling symlink
        // at the session path counts as present and resumes/bails
        // instead of creating through the link.
        args.session
            .as_ref()
            .is_some_and(|p| std::fs::symlink_metadata(p).is_ok()),
    );
    let fresh = !matches!(action, SessionAction::Resume(_));
    match action {
        SessionAction::Resume(path) => {
            store
                .load_session(&path)
                .with_context(|| format!("failed to resume session {}", path.display()))?;
        }
        SessionAction::CreateAt(path) => {
            store
                .create_session_at(
                    &path,
                    config.provider.active_model.clone(),
                    config.provider.active_context_window(),
                    cwd.to_string_lossy().to_string(),
                )
                .with_context(|| format!("failed to create session at {}", path.display()))?;
        }
        SessionAction::Default => {
            store
                .create_session(
                    config.provider.active_model.clone(),
                    config.provider.active_context_window(),
                    cwd.to_string_lossy().to_string(),
                )
                .context("failed to create session")?;
        }
    }

    let (skills, diagnostics) = if args.no_global {
        skills::load_skills_local(&cwd)
    } else {
        skills::load_skills(&Config::config_dir(), &cwd)
    };
    for diagnostic in &diagnostics {
        tracing::info!(
            level = %diagnostic.level,
            message = %diagnostic.message,
            path = %diagnostic.path.display(),
            "skill diagnostic"
        );
    }
    let mut hook_registry = build_hook_registry(&cwd, args.no_global).await;
    // Re-register hooks for skills persisted in the session
    // header: a resumed run (try 2) must run with the same
    // skill hooks as the run that activated them, as the TUI
    // does via `rebuild_hook_registry`.
    for skill_name in store.get_activated_skills() {
        if let Some(skill) = skills.iter().find(|s| s.name == skill_name) {
            crate::hooks::register_skill_hooks(&mut hook_registry, skill);
        }
    }

    let mut task = args.task.clone().unwrap_or_default();
    // The SDD directive frames a fresh design task; resumed and feedback
    // turns already have that context in their history.
    if config.mode == WorkMode::Sdd && fresh {
        task.push_str(SDD_DIRECTIVE);
    }

    let mut driver = Driver {
        config,
        cwd,
        skills,
        store,
        history_guard: Arc::new(Mutex::new(HistoryGuard::new())),
        rtk_state: rtk::resolve_rtk_state(),
        hook_registry,
        json: args.json,
        max_auto_answers: args.max_auto_answers,
        deadline,
        turn: 0,
        auto_answers: 0,
        handoffs: 0,
        loop_recoveries: 0,
        subagent_cancels: std::collections::HashMap::new(),
        usage: UsageTracker::new(),
        persist_failed: false,
    };
    let outcome = driver.drive(task).await;
    Ok(driver.finish(outcome))
}
