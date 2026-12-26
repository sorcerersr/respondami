use std::fs;

use crate::report::{Report, load_results, write_report};
use crate::results::{Commits, ExerciseResult, TryResult};

fn result(
    exercise: &str,
    language: &str,
    provider: &str,
    model: &str,
    mode: &str,
    passed: bool,
) -> ExerciseResult {
    ExerciseResult {
        exercise: exercise.to_string(),
        language: language.to_string(),
        name: exercise.split('/').nth(1).unwrap_or("").to_string(),
        provider: provider.to_string(),
        model: model.to_string(),
        mode: mode.to_string(),
        seed: 42,
        max_tries: 2,
        wall_min: 30,
        base_url: "http://host.containers.internal:8080".to_string(),
        context_window: None,
        thinking_level: "high".to_string(),
        image: "respondami-polyglot:1".to_string(),
        tries: vec![TryResult {
            attempt: 1,
            passed,
            agent_exit: Some(0),
            timed_out: false,
            test_exit: Some(i32::from(!passed)),
            test_timed_out: false,
            usage: crate::results::Usage::default(),
            auto_answers: 0,
            handoffs: 0,
            wall_secs: 1.0,
        }],
        passed,
        spawn_failed: false,
        harness_failed: false,
        wall_secs: 1.0,
        commits: Commits {
            respondami: "resp-abc".to_string(),
            bench: "bench-def".to_string(),
        },
    }
}

fn fixture_results() -> Vec<ExerciseResult> {
    vec![
        result(
            "python/two-fer",
            "python",
            "llamacpp",
            "loaded-model",
            "sdd",
            true,
        ),
        result(
            "python/leap",
            "python",
            "llamacpp",
            "loaded-model",
            "sdd",
            false,
        ),
        result(
            "rust/hamming",
            "rust",
            "llamacpp",
            "loaded-model",
            "sdd",
            true,
        ),
        result("go/wordy", "go", "llamacpp", "loaded-model", "normal", true),
    ]
}

#[test]
fn aggregation_groups_by_provider_model_mode() {
    let report = Report::from_results(fixture_results());
    assert_eq!(report.total, 4);
    assert_eq!(report.passed, 3);
    assert_eq!(report.groups.len(), 2);

    let sdd = report
        .groups
        .iter()
        .find(|group| group.mode == "sdd")
        .expect("sdd group");
    assert_eq!(sdd.total, 3);
    assert_eq!(sdd.passed, 2);
    assert_eq!(sdd.by_language.get("python"), Some(&(1, 2)));
    assert_eq!(sdd.by_language.get("rust"), Some(&(1, 1)));
}

#[test]
fn markdown_has_provenance_and_language_breakdowns() {
    let markdown = Report::from_results(fixture_results()).to_markdown();
    assert!(markdown.contains("resp-abc"));
    assert!(markdown.contains("bench-def"));
    assert!(markdown.contains("## llamacpp / loaded-model / sdd / seed 42"));
    assert!(markdown.contains("| python | 1 | 2 |"));
    assert!(markdown.contains("Seed: `42`"));
}

#[test]
fn misplaced_result_is_skipped() {
    // Stored identity disagrees with the `<language>/<name>/` path:
    // the file must not be aggregated under its stored identity.
    let dir = tempfile::tempdir().unwrap();
    let result = result("python/two-fer", "python", "llamacpp", "m", "sdd", true);
    let good = dir.path().join("python/two-fer/.respondami.results.json");
    fs::create_dir_all(good.parent().unwrap()).unwrap();
    fs::write(&good, serde_json::to_string(&result).unwrap()).unwrap();
    let stray = dir.path().join("go/leap/.respondami.results.json");
    fs::create_dir_all(stray.parent().unwrap()).unwrap();
    fs::write(&stray, serde_json::to_string(&result).unwrap()).unwrap();

    let results = load_results(dir.path()).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].exercise, "python/two-fer");
}

#[test]
fn write_report_emits_markdown_and_json() {
    let dir = tempfile::tempdir().unwrap();
    for result in fixture_results() {
        let path = dir
            .path()
            .join(&result.language)
            .join(&result.name)
            .join(".respondami.results.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_string(&result).unwrap()).unwrap();
    }
    let report = write_report(dir.path()).unwrap();
    assert_eq!(report.total, 4);
    let markdown = fs::read_to_string(dir.path().join("report.md")).unwrap();
    assert!(markdown.contains("Polyglot benchmark report"));
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("report.json")).unwrap()).unwrap();
    assert_eq!(json["total"], 4);
    assert_eq!(json["passed"], 3);
}

#[test]
fn corrupt_results_are_skipped_and_empty_run_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("python")
        .join("x")
        .join(".respondami.results.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{corrupt").unwrap();
    load_results(dir.path()).unwrap_err();

    let result = result("python/two-fer", "python", "llamacpp", "m", "sdd", true);
    let good = dir
        .path()
        .join("python")
        .join("two-fer")
        .join(".respondami.results.json");
    fs::create_dir_all(good.parent().unwrap()).unwrap();
    fs::write(&good, serde_json::to_string(&result).unwrap()).unwrap();
    assert_eq!(load_results(dir.path()).unwrap().len(), 1);
}

#[test]
fn heterogeneous_results_split_by_seed_and_mark_provenance_mixed() {
    // M-3: same provider/model/mode but different seeds are distinct groups,
    // and mixed provenance must not claim the first result's commits.
    let mut first = result(
        "python/two-fer",
        "python",
        "llamacpp",
        "loaded-model",
        "sdd",
        true,
    );
    let mut second = result(
        "python/bob",
        "python",
        "llamacpp",
        "loaded-model",
        "sdd",
        false,
    );
    first.seed = 42;
    second.seed = 7;
    second.commits.bench = "other-bench".to_string();

    let report = Report::from_results(vec![first, second]);

    assert_eq!(report.groups.len(), 2, "groups must be keyed by seed too");
    assert_eq!(report.commits.respondami, "mixed");
    assert_eq!(report.commits.bench, "mixed");
    assert_eq!(report.seed, None);
}

#[test]
fn homogeneous_results_keep_provenance() {
    let report = Report::from_results(vec![
        result(
            "python/two-fer",
            "python",
            "llamacpp",
            "loaded-model",
            "sdd",
            true,
        ),
        result(
            "python/bob",
            "python",
            "llamacpp",
            "loaded-model",
            "sdd",
            false,
        ),
    ]);

    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.commits.respondami, "resp-abc");
    assert_eq!(report.seed, Some(42));
}
