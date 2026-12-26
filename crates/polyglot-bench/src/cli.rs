//! Hand-rolled argument parsing for `polyglot-bench` (no new dependency),
//! mirroring the `respondami run` front end.

use std::path::PathBuf;

use respondami::provider::ThinkingLevel;
use respondami::tui::WorkMode;

use crate::config_gen::ProviderKind;

/// Cap on `--tries`: enough for retry-with-feedback experiments,
/// small enough that a typo cannot hang a full-suite run.
pub const MAX_TRIES: u32 = 10;

/// Parsed `polyglot-bench run` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct RunArgs {
    /// Polyglot bench checkout to discover exercises from.
    pub bench: PathBuf,
    /// Run directory receiving work copies and result files.
    pub run_dir: PathBuf,
    /// Model provider kind (`openai`, `llamacpp`, `rustingstrata`).
    pub provider: ProviderKind,
    /// Base URL of the model server.
    pub base_url: String,
    /// Model name; `None` lets autodetecting providers resolve one.
    pub model: Option<String>,
    /// Context window for `openai` configs; `None` uses the default.
    pub context_window: Option<u32>,
    /// Thinking level baked into generated configs.
    pub thinking_level: ThinkingLevel,
    /// Agent work mode (`sdd` or `normal`).
    pub mode: WorkMode,
    /// Maximum tries per exercise.
    pub tries: u32,
    /// Per-exercise wall-clock budget in minutes.
    pub wall_min: u64,
    /// Language filter; empty means all six languages.
    pub languages: Vec<String>,
    /// Exercise-name filter; empty means all discovered exercises.
    pub only: Vec<String>,
    /// Cap on the number of exercises run after shuffling.
    pub num_tests: Option<usize>,
    /// Seed for the exercise shuffle.
    pub seed: u64,
    /// Ignore existing result files and re-run everything.
    pub force: bool,
    /// Container image for agent and scoring runs.
    pub image: String,
}

impl RunArgs {
    /// Mode as the CLI spelling (`sdd` or `normal`).
    #[must_use]
    pub fn mode_str(&self) -> &'static str {
        self.mode.label()
    }

    /// Thinking level as the lowercase CLI token.
    #[must_use]
    pub fn thinking_str(&self) -> &'static str {
        self.thinking_level.token()
    }
}

impl Default for RunArgs {
    fn default() -> Self {
        Self {
            bench: PathBuf::new(),
            run_dir: PathBuf::new(),
            provider: ProviderKind::LlamaCpp,
            base_url: "http://host.containers.internal:8080".to_string(),
            model: None,
            context_window: None,
            thinking_level: ThinkingLevel::High,
            mode: WorkMode::Sdd,
            tries: 2,
            wall_min: 30,
            languages: Vec::new(),
            only: Vec::new(),
            num_tests: None,
            seed: 42,
            force: false,
            image: "respondami-polyglot:1".to_string(),
        }
    }
}

/// Parsed `polyglot-bench report` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportArgs {
    /// Run directory whose `.respondami.results.json` files to aggregate.
    pub run_dir: PathBuf,
}

/// Top-level parse outcome.
#[derive(Debug, PartialEq)]
pub enum ParseOutcome {
    Help,
    Run(RunArgs),
    Report(ReportArgs),
}

/// Parse `argv` (excluding the binary name).
///
/// # Errors
///
/// Returns a human-readable error for a missing or unknown subcommand,
/// an unknown or duplicate flag, a missing flag value, or an invalid
/// flag value.
pub fn parse_args(argv: &[String]) -> Result<ParseOutcome, String> {
    let Some(subcommand) = argv.first() else {
        return Err("missing subcommand (run|report)".to_string());
    };
    match subcommand.as_str() {
        "run" => parse_run(&argv[1..]),
        "report" => parse_report(&argv[1..]),
        "--help" | "-h" | "help" => Ok(ParseOutcome::Help),
        other => Err(format!("unknown subcommand: {other}")),
    }
}

fn parse_run(argv: &[String]) -> Result<ParseOutcome, String> {
    let mut args = RunArgs::default();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut iter = argv.iter().map(String::as_str);
    while let Some(flag) = iter.next() {
        // `--help` wins over the duplicate check, mirroring the
        // headless parser: `run --help --help` shows help.
        if flag == "--help" || flag == "-h" {
            return Ok(ParseOutcome::Help);
        }
        // Scalar flags may appear at most once; a duplicate usually
        // means a typo that would silently change the experiment.
        // `--only` is the only repeatable flag.
        if flag != "--only" && !seen.insert(flag) {
            return Err(format!("duplicate flag: {flag}"));
        }
        match flag {
            "--bench" => args.bench = PathBuf::from(take_value(&mut iter, flag)?),
            "--run-dir" => args.run_dir = PathBuf::from(take_value(&mut iter, flag)?),
            "--provider" => {
                let value = take_value(&mut iter, flag)?;
                args.provider = ProviderKind::parse(value)
                    .ok_or_else(|| format!("unknown provider: {value}"))?;
            }
            "--base-url" => args.base_url = take_value(&mut iter, flag)?.to_string(),
            "--model" => args.model = Some(take_value(&mut iter, flag)?.to_string()),
            "--context-window" => {
                let value = parse_number(take_value(&mut iter, flag)?, flag)?;
                if value == 0 {
                    return Err("--context-window must be at least 1".to_string());
                }
                args.context_window = Some(value);
            }
            "--thinking" => {
                let value = take_value(&mut iter, flag)?;
                args.thinking_level = parse_thinking(value)
                    .ok_or_else(|| format!("unknown thinking level: {value}"))?;
            }
            "--mode" => {
                let value = take_value(&mut iter, flag)?;
                args.mode = match value {
                    "sdd" => WorkMode::Sdd,
                    "normal" => WorkMode::Normal,
                    _ => return Err(format!("unknown mode: {value}")),
                };
            }
            "--tries" => args.tries = parse_number(take_value(&mut iter, flag)?, flag)?,
            "--wall-min" => {
                let parsed: u64 = parse_number(take_value(&mut iter, flag)?, flag)?;
                if parsed > respondami::headless::MAX_WALL_MIN {
                    return Err(format!(
                        "--wall-min must be at most {} minutes",
                        respondami::headless::MAX_WALL_MIN
                    ));
                }
                args.wall_min = parsed;
            }
            "--languages" => {
                let value = take_value(&mut iter, flag)?;
                args.languages = value
                    .split(',')
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                    .map(str::to_string)
                    .collect();
                // A value of only separators would yield an empty
                // filter, which `select_exercises` reads as "all
                // languages" — the opposite of an explicitly empty
                // list. Fail fast instead (mirrors the script).
                if args.languages.is_empty() {
                    return Err(format!(
                        "--languages requires at least one language; got: {value}"
                    ));
                }
            }
            "--only" => args.only.push(take_value(&mut iter, flag)?.to_string()),
            "--num-tests" => {
                let value = parse_number(take_value(&mut iter, flag)?, flag)?;
                if value == 0 {
                    return Err("--num-tests must be at least 1".to_string());
                }
                args.num_tests = Some(value);
            }
            "--seed" => args.seed = parse_number(take_value(&mut iter, flag)?, flag)?,
            "--force" => args.force = true,
            "--image" => args.image = take_value(&mut iter, flag)?.to_string(),
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    if args.bench.as_os_str().is_empty() {
        return Err("--bench is required".to_string());
    }
    if args.run_dir.as_os_str().is_empty() {
        return Err("--run-dir is required".to_string());
    }
    if args.tries == 0 {
        return Err("--tries must be at least 1".to_string());
    }
    if args.tries > MAX_TRIES {
        return Err(format!("--tries must be at most {MAX_TRIES}"));
    }
    Ok(ParseOutcome::Run(args))
}

fn parse_report(argv: &[String]) -> Result<ParseOutcome, String> {
    let mut run_dir = PathBuf::new();
    let mut seen_run_dir = false;
    let mut iter = argv.iter().map(String::as_str);
    while let Some(flag) = iter.next() {
        match flag {
            "--help" | "-h" => return Ok(ParseOutcome::Help),
            "--run-dir" => {
                if seen_run_dir {
                    return Err("duplicate flag: --run-dir".to_string());
                }
                seen_run_dir = true;
                run_dir = PathBuf::from(take_value(&mut iter, flag)?);
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    if run_dir.as_os_str().is_empty() {
        return Err("--run-dir is required".to_string());
    }
    Ok(ParseOutcome::Report(ReportArgs { run_dir }))
}

/// Consume the next argv token as a flag value.
///
/// Mirrors `take_value` in `src/headless.rs` (the design mandates
/// hand-rolled parsers in both crates): a token starting with `--`
/// is never a value. Keep the two in sync.
fn take_value<'a>(
    iter: &mut impl Iterator<Item = &'a str>,
    flag: &'a str,
) -> Result<&'a str, String> {
    match iter.next() {
        Some(value) if !value.is_empty() && !value.starts_with("--") => Ok(value),
        _ => Err(format!("{flag} requires a value")),
    }
}

fn parse_number<T>(value: &str, flag: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    <T as std::str::FromStr>::Err: std::fmt::Display,
{
    // Reject a leading `+` (accepted by `str::parse`) to match
    // the wrapper script's digit-only grammar.
    if value.starts_with('+') {
        return Err(format!("invalid value for {flag}: {value}"));
    }
    value
        .parse()
        .map_err(|e| format!("invalid value for {flag}: {value} ({e})"))
}

fn parse_thinking(value: &str) -> Option<ThinkingLevel> {
    ThinkingLevel::from_token(value)
}

/// Filter discovered exercises by `--languages`, `--only`, and
/// `--num-tests`, then apply the seeded shuffle. Order of application:
/// language filter → only filter → shuffle → take first N.
///
/// # Errors
///
/// Returns an error when `--languages` names a language outside the
/// supported set, or `--only` names an id that was not discovered.
pub fn select_exercises(
    exercises: Vec<crate::discovery::Exercise>,
    args: &RunArgs,
) -> Result<Vec<crate::discovery::Exercise>, String> {
    // A typo in a filter silently shrinks the run and the results
    // still look complete: reject unknown values up front.
    for language in &args.languages {
        if !crate::discovery::LANGUAGES.contains(&language.as_str()) {
            return Err(format!(
                "unknown --languages value {language:?} (expected one of: {})",
                crate::discovery::LANGUAGES.join(", ")
            ));
        }
    }
    // Validate `--only` against the language-filtered list so a
    // contradictory combination names the offending value instead
    // of surfacing later as a generic empty selection.
    let unfiltered = exercises;
    let mut exercises = unfiltered
        .iter()
        .filter(|exercise| args.languages.is_empty() || args.languages.contains(&exercise.language))
        .cloned()
        .collect::<Vec<_>>();
    for only in &args.only {
        if !exercises.iter().any(|exercise| exercise.id() == *only) {
            if unfiltered.iter().any(|exercise| exercise.id() == *only) {
                return Err(format!(
                    "--only exercise {only:?} is excluded by --languages {:?}",
                    args.languages
                ));
            }
            return Err(format!(
                "unknown --only exercise {only:?} (expected lang/name, e.g. python/two-fer)"
            ));
        }
    }
    if !args.only.is_empty() {
        exercises.retain(|exercise| args.only.contains(&exercise.id()));
    }
    crate::shuffle::seeded_shuffle(&mut exercises, args.seed);
    if let Some(limit) = args.num_tests {
        exercises.truncate(limit);
    }
    Ok(exercises)
}
