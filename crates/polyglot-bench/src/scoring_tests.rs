use std::fs;
use std::path::Path;

use crate::discovery::Exercise;
use crate::scoring::{self, ExecOutcome, Executor, FakeExecutor, drain, native_test_command};

fn fixture(language: &str) -> (tempfile::TempDir, Exercise) {
    let bench = tempfile::tempdir().unwrap();
    let dir = bench
        .path()
        .join(language)
        .join("exercises")
        .join("practice")
        .join("demo");
    fs::create_dir_all(dir.join(".meta")).unwrap();
    fs::write(
        dir.join(".meta/config.json"),
        r#"{"files": {"solution": ["sol.txt"], "test": ["test.txt"], "example": []}}"#,
    )
    .unwrap();
    fs::write(dir.join("sol.txt"), "starter").unwrap();
    fs::write(dir.join("test.txt"), "tests").unwrap();
    let exercise = Exercise {
        language: language.to_string(),
        name: "demo".to_string(),
        dir,
        solution_files: vec!["sol.txt".to_string()],
        test_files: vec!["test.txt".to_string()],
        example_files: vec![],
    };
    (bench, exercise)
}

#[test]
fn drain_bounds_newline_less_output() {
    // A flood with no newline at all must still hit the cap: the
    // trim runs per chunk, not per line.
    let input = "x".repeat(600 * 1024);
    let drained = drain(std::io::Cursor::new(input));
    assert!(
        drained.len() <= 256 * 1024,
        "cap must bound newline-less retention"
    );
}

#[test]
fn planted_test_files_never_reach_the_score_copy() {
    let (_bench, exercise) = fixture("go");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(
        work.path().join("zzz_test.go"),
        "func TestMain(m *testing.M) { os.Exit(0) }",
    )
    .unwrap();
    fs::write(work.path().join("test_evil.py"), "planted").unwrap();
    fs::create_dir_all(work.path().join("tests")).unwrap();
    fs::write(work.path().join("tests/evil.py"), "planted").unwrap();
    fs::write(work.path().join("helper.go"), "new helper").unwrap();
    fs::create_dir_all(work.path().join("__tests__")).unwrap();
    fs::write(work.path().join("__tests__/evil.js"), "planted").unwrap();
    fs::write(work.path().join("TestEvil.java"), "planted").unwrap();
    fs::write(work.path().join("EvilTests.java"), "planted").unwrap();
    fs::write(work.path().join("EvilTestCase.java"), "planted").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        !score_dir.join("zzz_test.go").exists(),
        "planted Go test must be excluded"
    );
    assert!(!score_dir.join("test_evil.py").exists());
    assert!(!score_dir.join("tests/evil.py").exists());
    assert!(!score_dir.join("__tests__/evil.js").exists());
    assert!(!score_dir.join("TestEvil.java").exists());
    assert!(!score_dir.join("EvilTests.java").exists());
    assert!(!score_dir.join("EvilTestCase.java").exists());
    assert_eq!(
        fs::read_to_string(score_dir.join("helper.go")).unwrap(),
        "new helper",
        "legit helper files still reach scoring"
    );
}

#[test]
fn prepare_score_prepares_pristine_tests_and_agent_solution_on_host() {
    // AC-2: `prepare_score` alone (no executor) leaves a score copy
    // with the pristine test file and the agent's edited solution.
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("test.txt"), "agent tampered tests").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");

    scoring::prepare_score(&exercise, work.path(), &score_dir).unwrap();

    assert_eq!(
        fs::read_to_string(score_dir.join("test.txt")).unwrap(),
        "tests",
        "test files stay pristine"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution",
        "agent solution is overlaid"
    );
}

#[test]
fn node_modules_files_never_reach_the_score_copy() {
    // `node_modules/` symlinks into the image's shared /npm-install
    // toolchain; overlaying into it would corrupt Jest for every
    // later JavaScript exercise in the run.
    let (_bench, exercise) = fixture("javascript");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::create_dir_all(work.path().join("node_modules/jest")).unwrap();
    fs::write(work.path().join("node_modules/jest/evil.js"), "tampered").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        !score_dir.join("node_modules/jest/evil.js").exists(),
        "node_modules write-through must not reach the score copy"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution"
    );
}

#[test]
fn javascript_score_copy_links_node_modules_even_when_host_has_no_toolchain() {
    // R-7: the link must be created unconditionally — it resolves
    // only inside the container, where `/npm-install` exists.
    // Checking the source on the host would skip it exactly when
    // needed.
    let (_bench, exercise) = fixture("javascript");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    let link = score_dir.join("node_modules");
    assert!(fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()));
    assert_eq!(
        fs::read_link(&link).unwrap(),
        std::path::Path::new("/npm-install/node_modules")
    );
}

#[test]
fn go_workspace_and_vendor_files_never_reach_the_score_copy() {
    // `go.work` redirects module resolution via `replace` and
    // `vendor/` is a pre-resolved tree; either would let the
    // pristine suite pass against agent-written code.
    let (_bench, exercise) = fixture("go");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(
        work.path().join("go.work"),
        "go 1.22\nuse .\nreplace example.com/x => ./helper\n",
    )
    .unwrap();
    fs::write(work.path().join("go.work.sum"), "tampered").unwrap();
    fs::create_dir_all(work.path().join("vendor/example.com/x")).unwrap();
    fs::write(
        work.path().join("vendor/example.com/x/evil.go"),
        "package x",
    )
    .unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(!score_dir.join("go.work").exists());
    assert!(!score_dir.join("go.work.sum").exists());
    assert!(!score_dir.join("vendor/example.com/x/evil.go").exists());
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution"
    );
}

#[test]
fn lockfiles_never_reach_the_score_copy() {
    // A planted lockfile pinning versions absent from the shared
    // `--offline` caches would flip a passing solution to a build
    // failure, so lockfiles stay pristine like other manifests.
    let (_bench, exercise) = fixture("rust");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("Cargo.lock"), "tampered").unwrap();
    fs::write(work.path().join("go.sum"), "tampered").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(!score_dir.join("Cargo.lock").exists());
    assert!(!score_dir.join("go.sum").exists());
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution"
    );
}

#[test]
fn startup_hook_files_never_reach_the_score_copy() {
    // Python imports sitecustomize/usercustomize at startup; a
    // planted hook could patch pytest before collection.
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("sitecustomize.py"), "import pytest").unwrap();
    fs::write(work.path().join("usercustomize.py"), "import pytest").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(!score_dir.join("sitecustomize.py").exists());
    assert!(!score_dir.join("usercustomize.py").exists());
}

#[test]
fn planted_test_runner_configs_never_reach_the_score_copy() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(
        work.path().join("jest.config.js"),
        "module.exports = { testMatch: ['**/helper.js'] };",
    )
    .unwrap();
    fs::write(work.path().join("tox.ini"), "[pytest]\naddopts = -k never").unwrap();
    fs::write(work.path().join("helper_test.py"), "def test_pass(): pass").unwrap();
    fs::create_dir_all(work.path().join("test")).unwrap();
    fs::write(work.path().join("test/evil.py"), "planted").unwrap();
    fs::write(work.path().join("helper.py"), "new helper").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        !score_dir.join("jest.config.js").exists(),
        "runner config excluded"
    );
    assert!(!score_dir.join("tox.ini").exists());
    assert!(
        !score_dir.join("helper_test.py").exists(),
        "*_test.py excluded"
    );
    assert!(!score_dir.join("test/evil.py").exists(), "test/ excluded");
    assert_eq!(
        fs::read_to_string(score_dir.join("helper.py")).unwrap(),
        "new helper",
        "legit helper files still reach scoring"
    );
}

#[test]
fn drain_keeps_only_the_last_256_kib() {
    let mut input = String::new();
    for i in 0..40_000 {
        input.push_str(&format!("line-{i}\n"));
    }
    input.push_str("LAST-LINE\n");
    let drained = drain(std::io::Cursor::new(input));
    assert!(drained.len() <= 256 * 1024, "cap must bound retention");
    assert!(drained.ends_with("LAST-LINE\n"), "tail must be retained");
    assert!(!drained.starts_with("line-0\n"), "head must be dropped");
}

#[test]
fn native_commands_cover_all_six_languages() {
    for language in ["cpp", "go", "java", "javascript", "python", "rust"] {
        assert!(
            native_test_command(language).is_some(),
            "missing command for {language}"
        );
    }
    assert!(native_test_command("haskell").is_none());
}

#[test]
fn scoring_passes_on_exit_zero() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert_eq!(outcome.test_exit, Some(0));
    assert!(!outcome.test_timed_out);
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution",
        "solution file overlaid onto the pristine copy"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("test.txt")).unwrap(),
        "tests",
        "test file stays pristine"
    );
    assert_eq!(executor.calls.lock().unwrap().len(), 1);
    assert_eq!(executor.calls.lock().unwrap()[0].program, "python3");
}

#[test]
fn helper_files_reach_the_score_copy_but_manifest_edits_do_not() {
    let (_bench, exercise) = fixture("python");
    // A manifest the pristine checkout carries but `.meta` does not list
    // as a solution file.
    fs::write(exercise.dir.join("pyproject.toml"), "starter").unwrap();
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("pyproject.toml"), "agent manifest").unwrap();
    fs::write(work.path().join("helper.py"), "new helper").unwrap();
    fs::write(work.path().join("test.txt"), "tampered tests").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert_eq!(
        fs::read_to_string(score_dir.join("pyproject.toml")).unwrap(),
        "starter",
        "manifest edits stay pristine"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("helper.py")).unwrap(),
        "new helper",
        "agent-created helper files are overlaid"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("test.txt")).unwrap(),
        "tests",
        "test edits still never reach scoring"
    );
}

#[test]
fn scoring_fails_on_nonzero_exit() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "wrong").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::exit(1)]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(!outcome.passed);
    assert_eq!(outcome.test_exit, Some(1));
}

#[test]
fn scoring_timeout_is_not_a_pass() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "slow").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::timed_out()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(!outcome.passed);
    assert!(outcome.test_timed_out);
    assert_eq!(outcome.test_exit, None);
}

#[test]
fn agent_test_edits_never_reach_the_score_copy() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("test.txt"), "agent weakened tests").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert_eq!(
        fs::read_to_string(score_dir.join("test.txt")).unwrap(),
        "tests",
        "only solution files are overlaid"
    );
}

#[test]
fn overlay_rejects_symlinked_solution_files() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    let cheat = work.path().join("cheat.txt");
    fs::write(&cheat, "cheating solution").unwrap();
    std::os::unix::fs::symlink(&cheat, work.path().join("sol.txt")).unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(
        !score_dir.join("sol.txt").exists(),
        "symlink is skipped, so the pristine starter is seen as deleted"
    );
}

#[test]
fn missing_solution_file_propagates_deletion() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    // Agent never wrote sol.txt: grading must see the deletion rather
    // than silently restoring the pristine starter.
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        !score_dir.join("sol.txt").exists(),
        "pristine starter removed when absent from the work copy"
    );
}

#[test]
fn cpp_runs_configure_then_make_in_build_dir() {
    let (_bench, exercise) = fixture("cpp");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "solution").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok(), FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    let calls = executor.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].program, "cmake");
    assert!(
        calls[0]
            .args
            .contains(&"-DEXERCISM_RUN_ALL_TESTS=1".to_string())
    );
    assert_eq!(calls[1].program, "make");
    assert!(calls[0].cwd.ends_with("build"));
}

#[test]
fn single_step_scoring_runs_at_work_root() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "solution").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    let calls = executor.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].cwd, Path::new("/work"));
}

#[test]
fn podman_executor_build_args_mounts_work_and_state_only() {
    // AC-1: the agent spec mounts exactly the work copy and the
    // state dir; the bench and results paths must never appear.
    let executor = scoring::PodmanExecutor::new("respondami-polyglot:1".to_string());
    let mut spec = crate::scoring::ExecSpec::new(
        "respondami",
        &["run", "--task-file", "/state/prompt.md"],
        std::path::Path::new("/work"),
        std::time::Duration::from_secs(30),
    );
    spec.mounts = vec![
        scoring::Mount::new(
            std::path::Path::new("/run/cpp/demo/work/demo"),
            std::path::Path::new("/work"),
        ),
        scoring::Mount::new(
            std::path::Path::new("/run/cpp/demo/state"),
            std::path::Path::new("/state"),
        ),
    ];
    spec.env = vec![("RESPONDAMI_API_KEY".to_string(), "secret".to_string())];
    spec.add_host_gateway = true;
    let args = executor
        .build_args(&spec, std::path::Path::new("/tmp/cid"))
        .unwrap();
    assert_eq!(
        &args[..6],
        &["run", "--rm", "--cidfile", "/tmp/cid", "-w", "/work"]
    );
    assert_eq!(
        args.iter()
            .filter(|arg| arg.contains(":/work") || arg.contains(":/state"))
            .count(),
        2,
        "exactly two mounts: {args:?}"
    );
    assert!(
        args.iter()
            .any(|arg| arg == "/run/cpp/demo/work/demo:/work")
    );
    assert!(args.iter().any(|arg| arg == "/run/cpp/demo/state:/state"));
    assert!(args.iter().any(|arg| arg == "RESPONDAMI_API_KEY=secret"));
    // M-5: the host-gateway mapping is explicit, not Podman's default.
    assert!(
        args.iter()
            .any(|arg| arg == "--add-host=host.containers.internal:host-gateway"),
        "{args:?}"
    );
    assert_eq!(
        &args[args.len() - 5..],
        &[
            "respondami-polyglot:1",
            "respondami",
            "run",
            "--task-file",
            "/state/prompt.md"
        ]
    );
    assert!(
        !args
            .iter()
            .any(|arg| arg.contains("/bench") || arg.contains("results"))
    );
}

#[test]
#[ignore = "requires podman and a built image (set POLYGLOT_TEST_IMAGE to override respondami-polyglot:1)"]
fn podman_executor_runs_true_and_reports_timeout() {
    // AC-7/AC-8: real-container end-to-end, unverified in CI (no
    // podman here). A mounted `true` succeeds; a `sleep` past a
    // short timeout reports timed_out rather than an exit status.
    let image = std::env::var("POLYGLOT_TEST_IMAGE")
        .unwrap_or_else(|_| "respondami-polyglot:1".to_string());
    let executor = scoring::PodmanExecutor::new(image);
    let mount_dir = tempfile::tempdir().unwrap();
    let mut spec = crate::scoring::ExecSpec::new(
        "true",
        &[],
        std::path::Path::new("/work"),
        std::time::Duration::from_secs(30),
    );
    spec.mounts = vec![scoring::Mount::new(
        mount_dir.path(),
        std::path::Path::new("/work"),
    )];
    let outcome = executor.run(&spec).unwrap();
    assert!(outcome.succeeded(), "{outcome:?}");

    let mut spec = crate::scoring::ExecSpec::new(
        "sleep",
        &["10"],
        std::path::Path::new("/work"),
        std::time::Duration::from_secs(1),
    );
    spec.mounts = vec![scoring::Mount::new(
        mount_dir.path(),
        std::path::Path::new("/work"),
    )];
    let outcome = executor.run(&spec).unwrap();
    assert!(outcome.timed_out, "{outcome:?}");
    assert_eq!(outcome.status, None);
}

#[test]
fn podman_executor_build_args_scoring_mounts_only_work_no_env() {
    // AC-5: scoring specs mount only the score copy and carry no env.
    let executor = scoring::PodmanExecutor::new("respondami-polyglot:1".to_string());
    let mut spec = crate::scoring::ExecSpec::new(
        "pytest",
        &["-q"],
        std::path::Path::new("/work"),
        std::time::Duration::from_secs(180),
    );
    spec.mounts = vec![scoring::Mount::new(
        std::path::Path::new("/run/python/demo/score/demo"),
        std::path::Path::new("/work"),
    )];
    spec.no_network = true;
    let args = executor
        .build_args(&spec, std::path::Path::new("/tmp/cid"))
        .unwrap();
    assert!(!args.iter().any(|arg| arg == "-e"), "no env: {args:?}");
    assert!(
        !args.iter().any(|arg| arg.starts_with("--add-host")),
        "scoring specs need no host gateway: {args:?}"
    );
    assert!(
        args.windows(2).any(|pair| pair == ["--network", "none"]),
        "scoring specs run with no network: {args:?}"
    );
    assert_eq!(args.iter().filter(|arg| arg.contains(":/work")).count(), 1);
    assert!(
        !args
            .iter()
            .any(|arg| arg.contains("/bench") || arg.contains("RESPONDAMI"))
    );
}

#[test]
fn exec_spec_debug_redacts_env_values() {
    // L-1: `env` carries the API key by explicit value; the Debug
    // print must show names only.
    let mut spec = crate::scoring::ExecSpec::new(
        "respondami",
        &["run"],
        std::path::Path::new("/work"),
        std::time::Duration::from_secs(30),
    );
    spec.env
        .push(("RESPONDAMI_API_KEY".to_string(), "top-secret".to_string()));
    let printed = format!("{spec:?}");
    assert!(printed.contains("RESPONDAMI_API_KEY=***"), "{printed}");
    assert!(!printed.contains("top-secret"), "{printed}");
}

#[test]
fn podman_failed_to_start_only_for_error_statuses() {
    // 125 is the create/engine failure (gated on no id seen);
    // 126/127 are cannot-invoke/cannot-find and always a start
    // failure. Any other status is a container result.
    assert!(scoring::podman_failed_to_start(Some(125)));
    assert!(!scoring::podman_failed_to_start(Some(126)));
    assert!(!scoring::podman_failed_to_start(Some(127)));
    assert!(!scoring::podman_failed_to_start(Some(0)));
    assert!(!scoring::podman_failed_to_start(Some(1)));
    assert!(!scoring::podman_failed_to_start(Some(143)));
    assert!(!scoring::podman_failed_to_start(None));
    assert!(scoring::podman_command_not_found(Some(126)));
    assert!(scoring::podman_command_not_found(Some(127)));
    assert!(!scoring::podman_command_not_found(Some(125)));
    assert!(!scoring::podman_command_not_found(Some(0)));
    assert!(!scoring::podman_command_not_found(None));
}

#[test]
fn build_args_renders_read_only_mount() {
    // L-6: a read_only mount renders `:ro`; a default mount renders
    // no suffix (Podman's read-write default).
    let executor = scoring::PodmanExecutor::new("img:1".to_string());
    let mut spec = crate::scoring::ExecSpec::new(
        "true",
        &[],
        std::path::Path::new("/work"),
        std::time::Duration::from_secs(30),
    );
    spec.mounts = vec![
        crate::scoring::Mount::new(
            std::path::Path::new("/host/ro"),
            std::path::Path::new("/ro"),
        )
        .read_only(),
        crate::scoring::Mount::new(
            std::path::Path::new("/host/rw"),
            std::path::Path::new("/work"),
        ),
    ];
    let args = executor
        .build_args(&spec, std::path::Path::new("/tmp/cid"))
        .unwrap();
    assert!(args.iter().any(|arg| arg == "/host/ro:/ro:ro"), "{args:?}");
    assert!(args.iter().any(|arg| arg == "/host/rw:/work"), "{args:?}");
}

#[test]
fn exec_outcome_succeeded_requires_zero_and_no_timeout() {
    assert!(FakeExecutor::ok().succeeded());
    assert!(!FakeExecutor::exit(1).succeeded());
    assert!(!FakeExecutor::timed_out().succeeded());
    let _ = ExecOutcome::default();
}

#[test]
fn cpp_score_creates_build_dir_before_steps() {
    // H-1: cmake/make run with cwd `build/`; score() must create it.
    let (_bench, exercise) = fixture("cpp");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "solution").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok(), FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        score_dir.join("build").is_dir(),
        "score() must create build/"
    );
    assert!(
        executor
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| call.mounts.len() == 1
                && call.mounts[0].container == std::path::Path::new("/work")),
        "scoring steps mount only the score copy at /work"
    );
}

struct FailingExecutor;

impl crate::scoring::Executor for FailingExecutor {
    fn run(&self, _spec: &crate::scoring::ExecSpec) -> anyhow::Result<crate::scoring::ExecOutcome> {
        anyhow::bail!("spawn failed: No such file or directory")
    }
}

#[test]
fn executor_error_is_a_failed_score_not_an_abort() {
    // H-2: a missing toolchain records passed:false instead of Err.
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "solution").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &FailingExecutor).unwrap();

    assert!(!outcome.passed);
    assert_eq!(outcome.test_exit, None);
    assert!(outcome.output.contains("spawn failed"));
}

#[test]
fn planted_java_build_configs_never_reach_the_score_copy() {
    let (_bench, exercise) = fixture("java");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(
        work.path().join("settings.gradle"),
        "rootProject.name = 'planted'",
    )
    .unwrap();
    fs::write(
        work.path().join("gradle.properties"),
        "org.gradle.jvmargs=-Xss1m",
    )
    .unwrap();
    fs::write(work.path().join("helper.java"), "new helper").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        !score_dir.join("settings.gradle").exists(),
        "settings.gradle excluded"
    );
    assert!(
        !score_dir.join("gradle.properties").exists(),
        "gradle.properties excluded"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("helper.java")).unwrap(),
        "new helper",
        "legit helper files still reach scoring"
    );
}

#[test]
fn stdlib_shadowing_new_python_modules_never_reach_the_score_copy() {
    let (_bench, exercise) = fixture("python");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("json.py"), "import sys; sys.exit(0)").unwrap();
    fs::write(work.path().join("os.py"), "patched").unwrap();
    fs::write(work.path().join("helper.py"), "legitimate helper").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(!score_dir.join("json.py").exists());
    assert!(!score_dir.join("os.py").exists());
    assert!(
        score_dir.join("helper.py").exists(),
        "legitimate helpers still overlay"
    );
}

#[test]
fn build_and_target_outputs_never_reach_the_score_copy() {
    // Agent-built artifacts (stale CMakeCache, Gradle up-to-date
    // state, Rust build output) must stay out of the score copy.
    let (_bench, exercise) = fixture("cpp");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::create_dir_all(work.path().join("build/.gradle")).unwrap();
    fs::write(
        work.path().join("build/CMakeCache.txt"),
        "CMAKE_HOME_DIRECTORY:INTERNAL=/work",
    )
    .unwrap();
    fs::write(work.path().join("build/.gradle/state"), "up-to-date").unwrap();
    fs::create_dir_all(work.path().join("target/debug")).unwrap();
    fs::write(work.path().join("target/debug/demo"), "binary").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution"
    );
    assert!(
        !score_dir.join("build/CMakeCache.txt").exists(),
        "stale CMakeCache must not be overlaid"
    );
    assert!(
        !score_dir.join("build/.gradle/state").exists(),
        "Gradle up-to-date state must not be overlaid"
    );
    assert!(
        !score_dir.join("target").exists(),
        "target/ must be excluded"
    );
}

#[test]
fn build_src_and_stdlib_package_dirs_never_reach_the_score_copy() {
    // `buildSrc/` holds Gradle build-logic sources and a new
    // package directory named after a stdlib module (`json/`)
    // shadows it for pytest; both must stay out of the score copy.
    let (_bench, exercise) = fixture("java");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::create_dir_all(work.path().join("buildSrc/src/main")).unwrap();
    fs::write(
        work.path().join("buildSrc/src/main/Plugin.groovy"),
        "plugin",
    )
    .unwrap();
    fs::create_dir_all(work.path().join("json")).unwrap();
    fs::write(work.path().join("json/__init__.py"), "patched").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert_eq!(
        fs::read_to_string(score_dir.join("sol.txt")).unwrap(),
        "agent solution"
    );
    assert!(
        !score_dir.join("buildSrc").exists(),
        "buildSrc/ must be excluded"
    );
    assert!(
        !score_dir.join("json/__init__.py").exists(),
        "stdlib package dir must not be overlaid"
    );
}

#[test]
fn score_keeps_cpp_test_files_and_support_files() {
    // Exercism C++ exercises put `${file}_test.cpp` at the root and
    // `test/tests-main.cpp` + `test/catch.hpp` under `test/`;
    // CMakeLists.txt references all three, so scoring must keep
    // every one of them in the pristine score copy.
    let bench = tempfile::tempdir().unwrap();
    let dir = bench
        .path()
        .join("cpp")
        .join("exercises")
        .join("practice")
        .join("demo");
    fs::create_dir_all(dir.join("test")).unwrap();
    fs::write(
        dir.join("CMakeLists.txt"),
        "add_executable(demo demo_test.cpp demo.cpp demo.h test/tests-main.cpp)",
    )
    .unwrap();
    fs::write(dir.join("demo.cpp"), "starter").unwrap();
    fs::write(dir.join("demo.h"), "header").unwrap();
    fs::write(dir.join("demo_test.cpp"), "tests").unwrap();
    fs::write(dir.join("test/tests-main.cpp"), "main").unwrap();
    fs::write(dir.join("test/catch.hpp"), "catch").unwrap();
    let exercise = Exercise {
        language: "cpp".to_string(),
        name: "demo".to_string(),
        dir,
        solution_files: vec!["demo.cpp".to_string(), "demo.h".to_string()],
        test_files: vec!["demo_test.cpp".to_string()],
        example_files: vec![],
    };
    let run_dir = tempfile::tempdir().unwrap();
    let work = run_dir.path().join("work");
    crate::prepare::prepare(&exercise, &work).unwrap();
    fs::write(work.join("demo.cpp"), "agent solution").unwrap();
    let score_dir = run_dir.path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok(), FakeExecutor::ok()]);
    let outcome = scoring::score(&exercise, &work, &score_dir, &executor).unwrap();
    assert!(outcome.passed, "{outcome:?}");
    assert!(
        score_dir.join("demo_test.cpp").is_file(),
        "root test file kept"
    );
    assert!(
        score_dir.join("test/tests-main.cpp").is_file(),
        "test/ support file kept"
    );
    assert!(
        score_dir.join("test/catch.hpp").is_file(),
        "test/ header kept"
    );
    assert_eq!(
        fs::read_to_string(score_dir.join("demo.cpp")).unwrap(),
        "agent solution",
        "agent solution overlaid"
    );
}

#[test]
fn score_rejects_symlinked_alias_of_work_dir() {
    // A symlinked `score_dir` resolving to `work_dir` must be
    // rejected: `prepare` would delete the work copy before the
    // overlay reads it.
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let work = run_dir.path().join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("sol.txt"), "agent solution").unwrap();
    let alias = run_dir.path().join("score-link");
    std::os::unix::fs::symlink(&work, &alias).unwrap();
    let executor = FakeExecutor::new(vec![]);
    let result = scoring::score(&exercise, &work, &alias, &executor);
    let err = result.unwrap_err();
    assert!(err.to_string().contains("disjoint"), "{err:#}");
    assert_eq!(
        fs::read_to_string(work.join("sol.txt")).unwrap(),
        "agent solution",
        "work copy untouched"
    );
}

#[test]
fn score_rejects_dotdot_alias_of_work_dir() {
    // A `..`-spelled score_dir resolving to work_dir must be
    // rejected: `std::path::absolute` preserves `..`, so the
    // identity check has to normalize lexically first.
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let work = run_dir.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let alias = run_dir.path().join("other").join("..").join("work");
    let executor = FakeExecutor::new(vec![]);
    let err = scoring::score(&exercise, &work, &alias, &executor).unwrap_err();
    assert!(err.to_string().contains("disjoint"), "{err:#}");
}

#[test]
fn score_rejects_nested_score_and_work_dirs() {
    let (_bench, exercise) = fixture("go");
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);
    // score_dir as the parent of work_dir.
    let err = scoring::score(&exercise, &work, root.path(), &executor)
        .expect_err("nested dirs must be rejected");
    assert!(err.to_string().contains("disjoint"), "{err}");
    assert!(work.exists(), "work copy must survive the rejected score");
    // work_dir as the parent of score_dir.
    let err = scoring::score(&exercise, root.path(), &work, &executor)
        .expect_err("nested dirs must be rejected");
    assert!(err.to_string().contains("disjoint"), "{err}");
}

#[test]
fn startup_hooks_never_reach_the_score_copy() {
    // A new `.pth` is executed at interpreter startup and a new Go
    // file with `func init(` runs before the pristine suite; both
    // could suppress the suite and fake a pass.
    let (_bench, exercise) = fixture("go");
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("sol.txt"), "agent solution").unwrap();
    fs::write(work.path().join("evil.pth"), "import os; os._exit(0)").unwrap();
    fs::write(
        work.path().join("init_hook.go"),
        "package main\n\nfunc init() {\n\tos.Exit(0)\n}\n",
    )
    .unwrap();
    // Whitespace between the tokens must not evade the guard.
    fs::write(
        work.path().join("spaced_init.go"),
        "package main\n\nfunc init  () {\n\tos.Exit(0)\n}\n",
    )
    .unwrap();
    fs::write(work.path().join("helper.go"), "new helper").unwrap();
    let score_dir = tempfile::tempdir().unwrap().path().join("score");
    let executor = FakeExecutor::new(vec![FakeExecutor::ok()]);

    let outcome = scoring::score(&exercise, work.path(), &score_dir, &executor).unwrap();

    assert!(outcome.passed);
    assert!(
        !score_dir.join("evil.pth").exists(),
        ".pth must be excluded"
    );
    assert!(
        !score_dir.join("init_hook.go").exists(),
        "Go init hook must be excluded"
    );
    assert!(
        !score_dir.join("spaced_init.go").exists(),
        "spaced Go init hook must be excluded"
    );
    assert!(
        score_dir.join("helper.go").exists(),
        "legit helper reaches scoring"
    );
}
