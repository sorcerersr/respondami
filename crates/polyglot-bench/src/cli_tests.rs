use std::path::PathBuf;

use respondami::provider::ThinkingLevel;
use respondami::tui::WorkMode;

use crate::cli::{ParseOutcome, ReportArgs, RunArgs, parse_args, select_exercises};
use crate::config_gen::ProviderKind;
use crate::discovery::Exercise;

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_string()).collect()
}

fn run_args(args: &[&str]) -> RunArgs {
    match parse_args(&argv(args)).unwrap() {
        ParseOutcome::Run(args) => args,
        other => panic!("expected run, got {other:?}"),
    }
}

#[test]
fn parse_run_defaults() {
    let args = run_args(&["run", "--bench", "/bench", "--run-dir", "/run"]);
    assert_eq!(args.provider, ProviderKind::LlamaCpp);
    assert_eq!(args.base_url, "http://host.containers.internal:8080");
    assert_eq!(args.tries, 2);
    assert_eq!(args.wall_min, 30);
    assert_eq!(args.seed, 42);
    assert_eq!(args.mode, WorkMode::Sdd);
    assert_eq!(args.thinking_level, ThinkingLevel::High);
    assert!(!args.force);
}

#[test]
fn parse_run_requires_bench_and_run_dir() {
    parse_args(&argv(&["run", "--run-dir", "/run"])).unwrap_err();
    parse_args(&argv(&["run", "--bench", "/bench"])).unwrap_err();
}

#[test]
fn flag_like_token_is_not_consumed_as_value() {
    // `--run-dir` must not be swallowed as the bench path.
    parse_args(&argv(&["run", "--bench", "--run-dir", "/run"])).unwrap_err();
}

#[test]
fn parse_run_bad_values_are_errors() {
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--provider",
        "anthropic",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--mode",
        "turbo",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--wall-min",
        "abc",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--bogus",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--tries",
        "0",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--num-tests",
        "0",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--context-window",
        "0",
    ]))
    .unwrap_err();
}

#[test]
fn parse_run_collects_filters_and_flags() {
    let args = run_args(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--provider",
        "openai",
        "--model",
        "my-model",
        "--context-window",
        "65536",
        "--languages",
        "python,rust",
        "--only",
        "python/two-fer",
        "--only",
        "rust/hamming",
        "--num-tests",
        "3",
        "--force",
    ]);
    assert_eq!(args.provider, ProviderKind::OpenAI);
    assert_eq!(args.model.as_deref(), Some("my-model"));
    assert_eq!(args.context_window, Some(65_536));
    assert_eq!(args.languages, vec!["python", "rust"]);
    assert_eq!(args.only, vec!["python/two-fer", "rust/hamming"]);
    assert_eq!(args.num_tests, Some(3));
    assert!(args.force);
}

#[test]
fn parse_report_and_help() {
    assert_eq!(
        parse_args(&argv(&["report", "--run-dir", "/run"])).unwrap(),
        ParseOutcome::Report(ReportArgs {
            run_dir: PathBuf::from("/run")
        })
    );
    parse_args(&argv(&["report"])).unwrap_err();
    assert_eq!(parse_args(&argv(&["--help"])).unwrap(), ParseOutcome::Help);
    parse_args(&argv(&["bogus"])).unwrap_err();
    parse_args(&argv(&[])).unwrap_err();
}

fn exercise(language: &str, name: &str) -> Exercise {
    Exercise {
        language: language.to_string(),
        name: name.to_string(),
        dir: PathBuf::new(),
        solution_files: vec![],
        test_files: vec![],
        example_files: vec![],
    }
}

fn base_args() -> RunArgs {
    RunArgs {
        bench: PathBuf::from("/b"),
        run_dir: PathBuf::from("/r"),
        ..RunArgs::default()
    }
}

fn ids(exercises: Vec<Exercise>) -> Vec<String> {
    exercises.iter().map(Exercise::id).collect()
}

#[test]
fn select_filters_by_language_and_only() {
    let mut args = base_args();
    args.languages = vec!["python".to_string()];
    let selected = select_exercises(
        vec![
            exercise("python", "two-fer"),
            exercise("rust", "hamming"),
            exercise("python", "leap"),
        ],
        &args,
    )
    .unwrap();
    assert_eq!(selected.len(), 2);
    assert!(selected.iter().all(|e| e.language == "python"));

    let mut args = base_args();
    args.only = vec!["rust/hamming".to_string()];
    let selected = select_exercises(
        vec![exercise("python", "two-fer"), exercise("rust", "hamming")],
        &args,
    )
    .unwrap();
    assert_eq!(ids(selected), vec!["rust/hamming"]);
}

#[test]
fn select_applies_num_tests_after_shuffle() {
    let mut args = base_args();
    args.num_tests = Some(2);
    let selected = select_exercises(
        vec![
            exercise("python", "a"),
            exercise("python", "b"),
            exercise("python", "c"),
        ],
        &args,
    )
    .unwrap();
    assert_eq!(selected.len(), 2);
}

#[test]
fn select_is_deterministic_for_same_seed() {
    let make = || {
        vec![
            exercise("python", "a"),
            exercise("python", "b"),
            exercise("python", "c"),
            exercise("python", "d"),
            exercise("python", "e"),
        ]
    };
    let first = ids(select_exercises(make(), &base_args()).unwrap());
    let second = ids(select_exercises(make(), &base_args()).unwrap());
    assert_eq!(first, second);

    let mut other_seed = base_args();
    other_seed.seed = 99;
    assert_ne!(first, ids(select_exercises(make(), &other_seed).unwrap()));
}

#[test]
fn select_rejects_unknown_language_and_exercise() {
    let mut args = base_args();
    args.languages = vec!["pythn".to_string()];
    let err = select_exercises(vec![exercise("python", "two-fer")], &args).unwrap_err();
    assert!(err.contains("pythn"), "{err}");

    let mut args = base_args();
    args.only = vec!["python/wordy".to_string()];
    let err = select_exercises(vec![exercise("python", "two-fer")], &args).unwrap_err();
    assert!(err.contains("python/wordy"), "{err}");
}

#[test]
fn tries_above_max_is_rejected() {
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--tries",
        "11",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--tries",
        "10",
    ]))
    .unwrap();
}

#[test]
fn empty_flag_values_are_rejected_at_parse_time() {
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--model",
        "",
    ]))
    .unwrap_err();
    parse_args(&argv(&[
        "run",
        "--bench",
        "/b",
        "--run-dir",
        "/r",
        "--languages",
        "",
    ]))
    .unwrap_err();
}
