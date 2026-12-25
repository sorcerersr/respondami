use crate::config::Config;
use crate::headless::{
    FALLBACK_CONTEXT_WINDOW, FollowUp, ParseOutcome, RunOutcome, SessionAction, UsageTracker,
    apply_discovered_model, capture_api_key_env, classify_final_text, discovery_error_message,
    parse_run_args, select_discovered_model, session_action, test_captured_api_key,
    test_set_captured_api_key,
};
use crate::provider::{DiscoveredModel, ProviderError};
use crate::session::Usage;
use crate::tui::WorkMode;
use std::path::Path;

#[test]
fn discovery_error_hints_at_missing_key_on_401() {
    let error = ProviderError::Http {
        status: 401,
        body: "{\"error\":{\"message\":\"Invalid API Key\"}}".to_string(),
        retry_after: None,
    };
    let hinted = discovery_error_message(&error, false);
    assert!(hinted.contains("RESPONDAMI_API_KEY"), "{hinted}");
    // With a key captured, a 401 is a wrong key, not a missing one.
    assert!(!discovery_error_message(&error, true).contains("no RESPONDAMI_API_KEY"));
    let other = ProviderError::Http {
        status: 500,
        body: "boom".to_string(),
        retry_after: None,
    };
    assert!(!discovery_error_message(&other, false).contains("RESPONDAMI_API_KEY"));
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_string()).collect()
}

fn usage(prompt: u32, completion: u32) -> Usage {
    Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
    }
}

#[test]
fn usage_tracker_sums_completions_and_deltas_prompts() {
    // One turn, three requests in the main stream: prompts grow
    // (100 -> 120 -> 150) so only 150 counts; completions are fresh
    // per request, so 10 + 20 + 30 = 60 counts.
    let mut tracker = UsageTracker::new();
    tracker.fold("", &usage(100, 10));
    tracker.fold("", &usage(120, 20));
    tracker.fold("", &usage(150, 30));
    tracker.accumulate();
    assert_eq!(tracker.cumulative.prompt_tokens, 150);
    assert_eq!(tracker.cumulative.completion_tokens, 60);
    // Provider totals fold by max+delta too: per-request totals
    // 110 -> 140 -> 180, so only the max (180) counts.
    assert_eq!(tracker.cumulative.total_tokens, 180);
}

#[test]
fn usage_tracker_accumulates_across_turns_and_streams() {
    let mut tracker = UsageTracker::new();
    tracker.fold("", &usage(100, 10));
    tracker.fold("sub-1", &usage(50, 5));
    tracker.accumulate();
    // Second turn: main prompt grows by 40, completion sums 10+15;
    // subagent stream continues independently.
    tracker.fold("", &usage(140, 15));
    tracker.fold("sub-1", &usage(60, 7));
    tracker.accumulate();
    // Turn 1: main 100 + subagent 50. Turn 2: main delta 40, subagent
    // delta 10; completions sum every request (10 + 5 + 15 + 7).
    assert_eq!(tracker.cumulative.prompt_tokens, 100 + 50 + 40 + 10);
    assert_eq!(tracker.cumulative.completion_tokens, 10 + 5 + 15 + 7);
    // Provider totals by max+delta per stream: turn 1 main 110 +
    // subagent 55; turn 2 main delta 155 - 110, subagent delta
    // 67 - 55.
    assert_eq!(tracker.cumulative.total_tokens, 110 + 55 + 45 + 12);
}

fn run_args(args: &[&str]) -> crate::headless::RunArgs {
    match parse_run_args(&argv(args)).unwrap() {
        ParseOutcome::Run(args) => args,
        ParseOutcome::Help => panic!("unexpected --help"),
    }
}

// ---------------------------------------------------------------------------
// Argument parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_task_defaults() {
    let args = run_args(&["--task", "hello"]);
    assert_eq!(args.task.as_deref(), Some("hello"));
    assert_eq!(args.wall_min, 30);
    assert_eq!(args.max_auto_answers, 24);
    assert!(!args.json);
    assert!(!args.no_global);
    assert_eq!(args.mode, None);
}

#[test]
fn parse_missing_task_is_error() {
    parse_run_args(&argv(&["--json"])).unwrap_err();
}

#[test]
fn parse_both_task_and_task_file_is_error() {
    parse_run_args(&argv(&["--task", "hello", "--task-file", "task.md"])).unwrap_err();
}

#[test]
fn parse_bad_mode_is_error() {
    parse_run_args(&argv(&["--task", "x", "--mode", "turbo"])).unwrap_err();
}

#[test]
fn parse_mode_normal() {
    let args = run_args(&["--task", "x", "--mode", "normal"]);
    assert_eq!(args.mode, Some(WorkMode::Normal));
}

#[test]
fn parse_bad_wall_min_is_error() {
    parse_run_args(&argv(&["--task", "x", "--wall-min", "abc"])).unwrap_err();
}

#[test]
fn parse_zero_wall_min_is_immediate_timeout() {
    // --wall-min 0 parses and the driver deadline fires immediately;
    // documented as an instant timeout, not rejected.
    let args = run_args(&["--task", "x", "--wall-min", "0"]);
    assert_eq!(args.wall_min, 0);
}

#[test]
fn parse_wall_min_above_one_year_is_error() {
    // Anything above MAX_WALL_MIN would overflow `Instant` arithmetic
    // and panic instead of producing a clean error.
    let err = parse_run_args(&argv(&[
        "--task",
        "x",
        "--wall-min",
        "18446744073709551615",
    ]))
    .unwrap_err();
    assert!(err.contains("--wall-min"), "unexpected error: {err}");
}

#[test]
fn parse_unknown_flag_is_error() {
    parse_run_args(&argv(&["--task", "x", "--bogus"])).unwrap_err();
}

#[test]
fn parse_missing_flag_value_is_error() {
    parse_run_args(&argv(&["--task"])).unwrap_err();
}

#[test]
fn flag_like_token_is_not_consumed_as_value() {
    // `--json` must not be swallowed as the task text.
    parse_run_args(&argv(&["--task", "--json"])).unwrap_err();
    parse_run_args(&argv(&["--task", "x", "--config", "--mode"])).unwrap_err();
}

#[test]
fn parse_help() {
    assert!(matches!(
        parse_run_args(&argv(&["--help"])),
        Ok(ParseOutcome::Help)
    ));
}

#[test]
fn parse_task_file_reads_content() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("task.md");
    std::fs::write(&path, "implement two-fer").unwrap();
    let args = run_args(&["--task-file", path.to_str().unwrap()]);
    assert_eq!(args.task.as_deref(), Some("implement two-fer"));
}

#[test]
fn parse_task_file_missing_is_error() {
    parse_run_args(&argv(&["--task-file", "/does/not/exist.md"])).unwrap_err();
}

// ---------------------------------------------------------------------------
// Follow-up classification
// ---------------------------------------------------------------------------

#[test]
fn classify_normal_mode_never_follows_up() {
    assert_eq!(
        classify_final_text("Which option? ", WorkMode::Normal, 0, 24, 0),
        FollowUp::None
    );
    assert_eq!(
        classify_final_text(
            "Design is complete and ready for further review",
            WorkMode::Normal,
            0,
            24,
            0
        ),
        FollowUp::None
    );
}

#[test]
fn classify_question_with_budget_auto_answers() {
    assert_eq!(
        classify_final_text("Should I use a table?", WorkMode::Sdd, 0, 24, 0),
        FollowUp::AutoAnswer
    );
    // `?!` and `!?` endings are questions too.
    assert_eq!(
        classify_final_text("Should I use a table?!", WorkMode::Sdd, 0, 24, 0),
        FollowUp::AutoAnswer
    );
    assert_eq!(
        classify_final_text("Should I use a table!?", WorkMode::Sdd, 0, 24, 0),
        FollowUp::AutoAnswer
    );
}

#[test]
fn classify_question_budget_exhausted_stops() {
    assert_eq!(
        classify_final_text("Should I use a table?", WorkMode::Sdd, 24, 24, 0),
        FollowUp::None
    );
}

#[test]
fn classify_plain_text_continues_to_none() {
    assert_eq!(
        classify_final_text("All done.", WorkMode::Sdd, 0, 24, 0),
        FollowUp::None
    );
}

#[test]
fn classify_handoff_phrase_triggers_once() {
    let text = "Design is complete and ready for further review";
    assert_eq!(
        classify_final_text(text, WorkMode::Sdd, 0, 24, 0),
        FollowUp::Handoff
    );
    assert_eq!(
        classify_final_text(text, WorkMode::Sdd, 0, 24, 1),
        FollowUp::None
    );
    // Quoting the phrase mid-line does not hand off: it must close
    // a line of the final text (any line, not only the last).
    assert_eq!(
        classify_final_text(
            "The refine protocol ends with 'Design is complete and ready for further review'. More work remains.",
            WorkMode::Sdd,
            0,
            24,
            0,
        ),
        FollowUp::None
    );
    // The skill's verbatim sentence ends with a period, and older
    // skill copies carry the "futher" typo: both still hand off.
    assert_eq!(
        classify_final_text(
            "Design is complete and ready for further review.",
            WorkMode::Sdd,
            0,
            24,
            0,
        ),
        FollowUp::Handoff
    );
    assert_eq!(
        classify_final_text(
            "Design is complete and ready for futher review.",
            WorkMode::Sdd,
            0,
            24,
            0,
        ),
        FollowUp::Handoff
    );
}

// ---------------------------------------------------------------------------
// Model discovery selection
// ---------------------------------------------------------------------------

fn discovered(name: &str, loaded: Option<bool>) -> DiscoveredModel {
    DiscoveredModel {
        name: name.to_string(),
        context_length: Some(32_768),
        loaded,
        vision: Some(true),
    }
}

#[test]
fn apply_discovered_model_defaults_unknown_vision_to_false() {
    // Matches the TUI startup rule: never send images a model may
    // not see when the server does not report vision support.
    let mut config = Config::default();
    let model = DiscoveredModel {
        name: "text-only".to_string(),
        context_length: None,
        loaded: Some(true),
        vision: None,
    };
    apply_discovered_model(&mut config, &model);
    assert_eq!(config.provider.active_model, "text-only");
    let entry = config
        .provider
        .models
        .iter()
        .find(|m| m.name == "text-only")
        .unwrap();
    assert!(!entry.vision);
    assert_eq!(entry.context_window, FALLBACK_CONTEXT_WINDOW);
}

#[test]
fn select_prefers_loaded_model() {
    let models = vec![
        discovered("unloaded", Some(false)),
        discovered("loaded", Some(true)),
    ];
    assert_eq!(
        select_discovered_model(&models, None).unwrap().name,
        "loaded"
    );
}

#[test]
fn select_falls_back_to_unloaded_flagged_then_first() {
    let models = vec![discovered("a", None), discovered("b", Some(false))];
    assert_eq!(select_discovered_model(&models, None).unwrap().name, "b");
    let models = vec![discovered("a", None), discovered("b", None)];
    assert_eq!(select_discovered_model(&models, None).unwrap().name, "a");
}

#[test]
fn select_by_name_and_missing() {
    let models = vec![discovered("a", Some(true)), discovered("b", Some(false))];
    assert_eq!(
        select_discovered_model(&models, Some("b")).unwrap().name,
        "b"
    );
    select_discovered_model(&models, Some("nope")).unwrap_err();
}

#[test]
fn select_empty_is_error() {
    select_discovered_model(&[], None).unwrap_err();
}

// ---------------------------------------------------------------------------
// Session action and exit codes
// ---------------------------------------------------------------------------

#[test]
fn session_action_resume_create_and_default() {
    let path = Path::new("/tmp/session.jsonl");
    assert_eq!(
        session_action(Some(path), true),
        SessionAction::Resume(path.to_path_buf())
    );
    assert_eq!(
        session_action(Some(path), false),
        SessionAction::CreateAt(path.to_path_buf())
    );
    assert_eq!(session_action(None, false), SessionAction::Default);
}

#[test]
fn exit_codes_match_design() {
    assert_eq!(RunOutcome::Success.exit_code(), 0);
    assert_eq!(RunOutcome::Failed.exit_code(), 1);
    assert_eq!(RunOutcome::TimedOut.exit_code(), 2);
}

#[test]
fn empty_flag_values_are_rejected_at_parse_time() {
    for flag in ["--model", "--task", "--config", "--session"] {
        parse_run_args(&argv(&["--task", "x", flag, ""])).unwrap_err();
    }
}

#[test]
fn parse_empty_task_file_is_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("task.md");
    std::fs::write(&path, "  \n").unwrap();
    parse_run_args(&argv(&["--task-file", path.to_str().unwrap()])).unwrap_err();
}

#[test]
fn classify_quoted_closing_question_and_handoff() {
    // A model quoting its own closing line must still classify.
    assert_eq!(
        classify_final_text("Should I proceed?", WorkMode::Sdd, 0, 24, 0),
        FollowUp::AutoAnswer
    );
    assert_eq!(
        classify_final_text(r#"Should I proceed?""#, WorkMode::Sdd, 0, 24, 0),
        FollowUp::AutoAnswer
    );
    assert_eq!(
        classify_final_text(
            r#""Design is complete and ready for further review.""#,
            WorkMode::Sdd,
            0,
            24,
            0
        ),
        FollowUp::Handoff
    );
}

#[test]
#[serial_test::serial]
fn capture_api_key_round_trips_and_overwrites() {
    // `#[serial]` serializes tests against each other, so no
    // other test mutates the env concurrently; no tokio runtime
    // runs in this test. (The harness process still has other
    // threads; the env mutation is confined to this test body.)
    let previous = std::env::var("RESPONDAMI_API_KEY").ok();
    // Snapshot the global too: restore it at the end so the test
    // does not leak a capture state into other tests.
    let previous_capture = test_captured_api_key();
    // SAFETY: see above; serialized test, env-only mutation.
    unsafe { std::env::set_var("RESPONDAMI_API_KEY", "first-key") };
    // SAFETY: see above; serialized test, env-only mutation.
    unsafe { capture_api_key_env() };
    assert_eq!(test_captured_api_key(), Some("first-key".to_string()));
    assert!(
        std::env::var("RESPONDAMI_API_KEY").is_err(),
        "key must be scrubbed from the environment"
    );
    // SAFETY: see above; serialized test, env-only mutation.
    unsafe { std::env::set_var("RESPONDAMI_API_KEY", "second-key") };
    // SAFETY: see above; serialized test, env-only mutation.
    unsafe { capture_api_key_env() };
    assert_eq!(test_captured_api_key(), Some("second-key".to_string()));
    // Unsetting the env clears the capture instead of keeping a
    // stale key.
    // SAFETY: see above; serialized test, env-only mutation.
    unsafe { std::env::remove_var("RESPONDAMI_API_KEY") };
    // SAFETY: see above; serialized test, env-only mutation.
    unsafe { capture_api_key_env() };
    assert_eq!(test_captured_api_key(), None);
    match previous {
        // SAFETY: see above; serialized test, env-only mutation.
        Some(value) => unsafe { std::env::set_var("RESPONDAMI_API_KEY", value) },
        // SAFETY: see above; serialized test, env-only mutation.
        None => unsafe { std::env::remove_var("RESPONDAMI_API_KEY") },
    }
    test_set_captured_api_key(previous_capture);
}
