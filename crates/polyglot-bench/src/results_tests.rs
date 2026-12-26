use std::fs;

use serial_test::serial;

use crate::discovery::Exercise;
use crate::results::{
    Commits, ExerciseResult, ExperimentIdentity, TryResult, has_matching_result, load_result,
    write_result,
};

fn exercise() -> Exercise {
    Exercise {
        language: "python".to_string(),
        name: "two-fer".to_string(),
        dir: std::path::PathBuf::new(),
        solution_files: vec![],
        test_files: vec![],
        example_files: vec![],
    }
}

fn sample_result() -> ExerciseResult {
    ExerciseResult {
        exercise: "python/two-fer".to_string(),
        language: "python".to_string(),
        name: "two-fer".to_string(),
        provider: "llamacpp".to_string(),
        model: "loaded-model".to_string(),
        mode: "sdd".to_string(),
        seed: 42,
        max_tries: 2,
        wall_min: 30,
        base_url: "http://host.containers.internal:8080".to_string(),
        context_window: None,
        thinking_level: "high".to_string(),
        image: "respondami-polyglot:1".to_string(),
        tries: vec![TryResult {
            attempt: 1,
            passed: true,
            agent_exit: Some(0),
            timed_out: false,
            test_exit: Some(0),
            test_timed_out: false,
            usage: crate::results::Usage::default(),
            auto_answers: 0,
            handoffs: 0,
            wall_secs: 1.0,
        }],
        passed: true,
        spawn_failed: false,
        harness_failed: false,
        wall_secs: 1.0,
        commits: Commits {
            respondami: "abc".to_string(),
            bench: "def".to_string(),
        },
    }
}

#[test]
fn empty_tries_result_is_not_a_match() {
    // A setup failure persists a zero-try result; it must not
    // suppress a rerun (see M-2, review-13).
    let dir = tempfile::tempdir().unwrap();
    let mut failed = sample_result();
    failed.tries.clear();
    failed.passed = false;
    let path = crate::results::result_path(dir.path(), &exercise());
    write_result(&path, &failed).unwrap();
    let identity = ExperimentIdentity {
        provider: "llamacpp",
        model: Some("loaded-model"),
        mode: "sdd",
        seed: 42,
        max_tries: 2,
        wall_min: 30,
        base_url: "http://host.containers.internal:8080",
        context_window: None,
        thinking_level: "high",
        image: "respondami-polyglot:1",
    };
    assert!(!has_matching_result(dir.path(), &exercise(), &identity));
}

#[test]
fn result_round_trips_and_skip_if_present() {
    fn identity(model: Option<&str>, max_tries: u32) -> ExperimentIdentity<'_> {
        ExperimentIdentity {
            provider: "llamacpp",
            model,
            mode: "sdd",
            seed: 42,
            max_tries,
            wall_min: 30,
            base_url: "http://host.containers.internal:8080",
            context_window: None,
            thinking_level: "high",
            image: "respondami-polyglot:1",
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = crate::results::result_path(dir.path(), &exercise());
    assert!(!has_matching_result(
        dir.path(),
        &exercise(),
        &identity(Some("loaded-model"), 2)
    ));
    assert!(load_result(&path).is_none());

    write_result(&path, &sample_result()).unwrap();

    assert!(has_matching_result(
        dir.path(),
        &exercise(),
        &identity(Some("loaded-model"), 2)
    ));
    assert!(
        !has_matching_result(dir.path(), &exercise(), &identity(Some("other-model"), 2)),
        "different model does not match"
    );
    assert!(
        !has_matching_result(dir.path(), &exercise(), &identity(Some("loaded-model"), 1)),
        "different max_tries does not match"
    );
    assert_eq!(load_result(&path).unwrap(), sample_result());
    assert!(
        !path.with_extension("json.tmp").exists(),
        "no temp left behind"
    );
}

#[test]
fn corrupt_result_loads_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".respondami.results.json");
    fs::write(&path, "{corrupt").unwrap();
    assert!(load_result(&path).is_none());
}

#[test]
#[serial]
fn commits_from_env_falls_back_to_unknown() {
    // Previous values are restored before the test returns.
    let previous = (
        std::env::var("RESPONDAMI_COMMIT").ok(),
        std::env::var("BENCH_COMMIT").ok(),
    );
    // SAFETY: serial tests only; no other test reads these variables.
    unsafe {
        std::env::remove_var("RESPONDAMI_COMMIT");
        std::env::remove_var("BENCH_COMMIT");
    };
    let commits = Commits::from_env();
    assert_eq!(commits.respondami, "unknown");
    assert_eq!(commits.bench, "unknown");
    // SAFETY: restoring the previous values saved above, in the same
    // serial test.
    unsafe {
        match previous.0 {
            Some(value) => std::env::set_var("RESPONDAMI_COMMIT", value),
            None => std::env::remove_var("RESPONDAMI_COMMIT"),
        }
        match previous.1 {
            Some(value) => std::env::set_var("BENCH_COMMIT", value),
            None => std::env::remove_var("BENCH_COMMIT"),
        }
    }
}

#[test]
fn partial_failed_result_is_not_a_match() {
    // A loop aborted after one of two tries (config/feedback write or
    // spawn failure) must not suppress a rerun of the remaining try.
    let dir = tempfile::tempdir().unwrap();
    let mut partial = sample_result();
    partial.passed = false;
    partial.tries.truncate(1);
    let path = crate::results::result_path(dir.path(), &exercise());
    write_result(&path, &partial).unwrap();
    let identity = ExperimentIdentity {
        provider: "llamacpp",
        model: Some("loaded-model"),
        mode: "sdd",
        seed: 42,
        max_tries: 2,
        wall_min: 30,
        base_url: "http://host.containers.internal:8080",
        context_window: None,
        thinking_level: "high",
        image: "respondami-polyglot:1",
    };
    assert!(!has_matching_result(dir.path(), &exercise(), &identity));
}
