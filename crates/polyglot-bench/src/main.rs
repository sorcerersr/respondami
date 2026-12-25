//! `polyglot-bench` — drives `respondami run` over a polyglot-benchmark
//! checkout and aggregates the results.
//!
//! Unix only: scoring kills process groups via `libc` signals, which has
//! no Windows equivalent in this crate.

mod cli;
mod config_gen;
mod discovery;
mod prepare;
mod prompt;
mod report;
mod results;
mod runner;
mod scoring;
mod shuffle;

#[cfg(test)]
mod cli_tests;
#[cfg(test)]
mod config_gen_tests;
#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod prepare_tests;
#[cfg(test)]
mod prompt_tests;
#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod results_tests;
#[cfg(test)]
mod runner_tests;
#[cfg(test)]
mod scoring_tests;
#[cfg(test)]
mod shuffle_tests;

use anyhow::Context;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use crate::cli::{ParseOutcome, ReportArgs, RunArgs, parse_args, select_exercises};
use crate::report::write_report;
use crate::results::{ExperimentIdentity, has_matching_result};
use crate::runner::{RunConfig, default_executor, persist_result, respondami_bin, run_exercise};

/// Whether `RESPONDAMI_API_KEY` is absent or empty in this process.
#[must_use]
fn api_key_missing() -> bool {
    std::env::var_os("RESPONDAMI_API_KEY").is_none_or(|value| value.is_empty())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match parse_args(&args) {
        Ok(ParseOutcome::Help) => {
            print_usage();
            0
        }
        Ok(ParseOutcome::Run(run_args)) => match run(run_args) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("polyglot-bench: {e:#}");
                1
            }
        },
        Ok(ParseOutcome::Report(report_args)) => match report(report_args) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("polyglot-bench: {e:#}");
                1
            }
        },
        Err(message) => {
            eprintln!("polyglot-bench: {message}");
            print_usage();
            1
        }
    };
    std::process::exit(code);
}

/// Run the exercise loop and return the process exit code. A
/// completed loop exits `0` even when exercises failed — failure is
/// data recorded in the results — but a result that could not be
/// persisted, or an agent that failed to spawn, exits `1` after the
/// loop; only harness-level breakage before the loop (discovery,
/// run-directory setup, bad flags) returns `Err`.
fn run(args: RunArgs) -> anyhow::Result<i32> {
    if api_key_missing() {
        // The agent applies the key in memory from this environment;
        // a missing key here means it never crossed the podman
        // boundary (or the server needs none at all).
        eprintln!(
            "polyglot-bench: RESPONDAMI_API_KEY is not set in this process; \
             if the model server requires an API key, export it before \
             running scripts/polyglot.sh"
        );
    }
    // Agent spawns run with cwd = work_dir, so every path handed to the
    // child must be absolute; canonicalize before deriving exercise dirs.
    let bench = std::fs::canonicalize(&args.bench)
        .with_context(|| format!("resolving bench directory {}", args.bench.display()))?;
    std::fs::create_dir_all(&args.run_dir)
        .with_context(|| format!("creating run directory {}", args.run_dir.display()))?;
    let run_dir = std::fs::canonicalize(&args.run_dir)
        .with_context(|| format!("resolving run directory {}", args.run_dir.display()))?;
    // A run directory inside the bench (or vice versa) would let
    // work copies and results pollute the pristine checkout.
    if run_dir.starts_with(&bench) || bench.starts_with(&run_dir) {
        anyhow::bail!(
            "--run-dir {} must not overlap --bench {}",
            run_dir.display(),
            bench.display()
        );
    }
    let discovered = discovery::discover(&bench);
    if discovered.is_empty() {
        anyhow::bail!("no exercises discovered under {}", bench.display());
    }
    let selected = select_exercises(discovered, &args).map_err(anyhow::Error::msg)?;
    if selected.is_empty() {
        anyhow::bail!(
            "no exercises selected after applying filters \
             (languages: {:?}, only: {:?}, num_tests: {:?})",
            args.languages,
            args.only,
            args.num_tests
        );
    }

    let config = RunConfig {
        provider: args.provider,
        base_url: args.base_url.clone(),
        model: args.model.clone(),
        context_window: args.context_window,
        thinking_level: args.thinking_level,
        mode: args.mode,
        tries: args.tries,
        wall_min: args.wall_min,
        seed: args.seed,
        // Agent spawns run with cwd = work_dir, so a relative binary
        // path must be resolved against this process's cwd here, not
        // left to resolve inside the work copy. Bare names (PATH
        // lookups) are left untouched.
        respondami_bin: resolve_respondami_bin(&respondami_bin()),
    };
    let executor = default_executor();

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut persist_failed = false;
    let mut any_spawn_failed = false;
    let mut any_harness_failed = false;
    for exercise in &selected {
        // Resume identity: a stored result only skips the exercise
        // when it was produced under the same provider, mode, seed,
        // tries, wall-min, base URL, context window, and thinking
        // level (and the same model when `--model` was given). When
        // `--model` is unset, autodiscovery resolves the model inside
        // `respondami run`, so the harness cannot verify the stored
        // model still matches what the server would load now; re-run
        // with `--force` if the loaded model may have changed.
        if has_matching_result(
            &run_dir,
            exercise,
            &ExperimentIdentity {
                provider: config.provider.as_str(),
                model: config.model.as_deref(),
                mode: config.mode_str(),
                seed: config.seed,
                // Match run_exercise's `.max(1)` so a recorded
                // result always matches its own identity.
                max_tries: config.tries.max(1),
                wall_min: config.wall_min,
                base_url: &config.base_url,
                context_window: config.effective_context_window(),
                thinking_level: config.thinking_str(),
            },
        ) && !args.force
        {
            println!("skipping {} (result exists)", exercise.id());
            skipped += 1;
            continue;
        }
        println!("running {} ...", exercise.id());
        let result = run_exercise(exercise, &run_dir, &config, &executor);
        let outcome = if result.passed { "passed" } else { "failed" };
        println!(
            "{} {} ({} try{})",
            outcome,
            result.exercise,
            result.tries.len(),
            if result.tries.len() == 1 { "" } else { "s" }
        );
        // Persistence failures are per-exercise data, not aborts: log
        // and continue so one unwritable result cannot lose the rest
        // of the run. The exercise is counted by its actual outcome;
        // it will simply re-run next time.
        if let Err(e) = persist_result(&run_dir, &result) {
            eprintln!("polyglot-bench: failed to persist {}: {e:#}", exercise.id());
            persist_failed = true;
        }
        if result.spawn_failed {
            any_spawn_failed = true;
        }
        if result.harness_failed {
            any_harness_failed = true;
        }
        if result.passed {
            passed += 1;
        } else {
            failed += 1;
        }
    }
    println!(
        "completed {} exercise(s): {} passed, {} failed, {} skipped",
        passed + failed + skipped,
        passed,
        failed,
        skipped
    );
    // A completed loop exits 0 even when exercises failed — failure
    // is data — but a result that could not be persisted, or an
    // agent that never spawned, is harness breakage: the run
    // directory holds no (complete) record of that exercise.
    Ok(i32::from(
        persist_failed || any_spawn_failed || any_harness_failed,
    ))
}

/// Resolve a `respondami` binary path for spawning from a work
/// directory: a path containing a separator is made absolute against
/// the current process's cwd (canonicalized when possible), while a
/// bare name is left for PATH lookup. When canonicalization fails
/// the absolutized (but uncanonicalized) path is returned with a
/// warning, so the spawn error names a cwd-independent value.
fn resolve_respondami_bin(bin: &str) -> String {
    let path = std::path::Path::new(bin);
    if !path.has_root() && !bin.contains(std::path::MAIN_SEPARATOR) {
        return bin.to_string();
    }
    // Make relative paths absolute against the harness's cwd now:
    // the agent is spawned with the work directory as its cwd, so a
    // raw relative value would be resolved there instead.
    let absolutized = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    match std::fs::canonicalize(&absolutized) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("polyglot-bench: cannot resolve RESPONDAMI_BIN {bin:?}: {e}");
            absolutized.to_string_lossy().into_owned()
        }
    }
}

fn report(args: ReportArgs) -> anyhow::Result<()> {
    let report = write_report(&args.run_dir)?;
    println!(
        "report: {} exercises, {} passed ({:.1}%)",
        report.total,
        report.passed,
        report.pass_rate * 100.0
    );
    println!(
        "wrote {} and {}",
        args.run_dir.join("report.md").display(),
        args.run_dir.join("report.json").display()
    );
    Ok(())
}

fn print_usage() {
    // Defaults are interpolated from `RunArgs::default()` so
    // `--help` cannot drift from the parser. `--model` and
    // `--context-window` are provider-dependent, so they print no
    // default here (see `config_gen::DEFAULT_CONTEXT_WINDOW`).
    let defaults = RunArgs::default();
    print!(
        "polyglot-bench — polyglot benchmark harness for Respondami\n\n\
         Usage:\n  \
         polyglot-bench run --bench <dir> --run-dir <dir> [options]\n  \
         polyglot-bench report --run-dir <dir>\n\n\
         run options:\n  \
         --provider openai|llamacpp|rustingstrata (default {})\n  \
         --base-url URL (default {})\n  \
         --model NAME  --context-window N\n  \
         --thinking none|minimal|low|medium|high|xhigh|max (default {})\n  \
         --mode sdd|normal (default {})\n  \
         --tries N (default {})  --wall-min N (default {})\n  \
         --languages a,b  --only lang/name (repeatable)  --num-tests N\n  \
         --seed N (default {})  --force\n",
        defaults.provider.as_str(),
        defaults.base_url,
        defaults.thinking_str(),
        defaults.mode_str(),
        defaults.tries,
        defaults.wall_min,
        defaults.seed,
    );
}

#[cfg(test)]
mod tests {
    use super::api_key_missing;
    use serial_test::serial;

    #[test]
    #[serial]
    fn api_key_missing_tracks_env_presence() {
        let previous = std::env::var_os("RESPONDAMI_API_KEY");
        // SAFETY: #[serial] test; no other test mutates this variable.
        unsafe { std::env::remove_var("RESPONDAMI_API_KEY") };
        assert!(api_key_missing(), "unset");
        // SAFETY: #[serial] test.
        unsafe { std::env::set_var("RESPONDAMI_API_KEY", "") };
        assert!(api_key_missing(), "empty");
        // SAFETY: #[serial] test.
        unsafe { std::env::set_var("RESPONDAMI_API_KEY", "1234") };
        assert!(!api_key_missing(), "set");
        match previous {
            Some(value) => {
                // SAFETY: #[serial] test.
                unsafe { std::env::set_var("RESPONDAMI_API_KEY", value) }
            }
            None => {
                // SAFETY: #[serial] test.
                unsafe { std::env::remove_var("RESPONDAMI_API_KEY") }
            }
        }
    }
}
