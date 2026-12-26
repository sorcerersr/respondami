use std::fs;

use serial_test::serial;

use crate::config_gen::ProviderKind;
use crate::discovery::Exercise;
use crate::results::{ExerciseResult, ExperimentIdentity, TryResult, Usage};
use crate::runner::{RunConfig, feedback_prompt, parse_done_event, redact, run_exercise};
use crate::scoring::{ExecOutcome, ExecSpec, Executor, FakeExecutor};

/// Executor that always fails, simulating a missing `respondami` binary.
struct FailingExecutor;

impl Executor for FailingExecutor {
    fn run(&self, _spec: &ExecSpec) -> anyhow::Result<ExecOutcome> {
        Err(anyhow::anyhow!("no such file"))
    }
}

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

fn config(tries: u32) -> RunConfig {
    RunConfig {
        provider: ProviderKind::LlamaCpp,
        base_url: "http://host.containers.internal:8080".to_string(),
        model: None,
        context_window: None,
        thinking_level: respondami::provider::ThinkingLevel::High,
        mode: respondami::tui::WorkMode::Sdd,
        tries,
        wall_min: 30,
        seed: 42,
        respondami_bin: "respondami".to_string(),
        image: "respondami-polyglot:1".to_string(),
    }
}

const DONE_JSON: &str = r#"{"event":"done","exit":0,"reason":"success","model":"loaded-model","turns":1,"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15},"auto_answers":2,"handoffs":1}"#;

#[test]
fn parse_done_event_extracts_model_usage_and_counts() {
    let stdout = format!("{{\"event\":\"turn_started\",\"turn\":1}}\n{DONE_JSON}\n");
    let parsed = parse_done_event(&stdout).expect("done event parsed");
    assert_eq!(parsed.model.as_deref(), Some("loaded-model"));
    assert_eq!(parsed.usage.prompt_tokens, 10);
    assert_eq!(parsed.usage.total_tokens, 15);
    assert_eq!(parsed.auto_answers, 2);
    assert_eq!(parsed.handoffs, 1);
    assert_eq!(parsed.exit, Some(0));
}

#[test]
fn parse_done_event_exit_2_sets_timed_out() {
    let stdout = r#"{"event":"done","exit":2,"reason":"timeout","model":"m","turns":1,"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2},"auto_answers":0,"handoffs":0}"#;
    let parsed = parse_done_event(stdout).expect("done event parsed");
    assert_eq!(parsed.exit, Some(2));
    assert!(parsed.timed_out);
}

#[test]
fn parse_done_event_missing_returns_none() {
    assert!(parse_done_event("{not json}\n{\"event\":\"turn_started\"}\n").is_none());
}

#[test]
fn feedback_prompt_carries_last_thirty_lines() {
    let mut output = String::new();
    for n in 1..=40 {
        output.push_str(&format!("line {n}\n"));
    }
    let prompt = feedback_prompt(&crate::scoring::ScoreOutcome {
        output,
        ..Default::default()
    });
    assert!(prompt.contains("line 40"));
    assert!(prompt.contains("line 11"));
    assert!(!prompt.contains("line 10\n"), "only the last 30 lines");
}

#[test]
fn redact_replaces_api_key() {
    assert_eq!(redact("key=secret value", "secret"), "key=*** value");
    assert_eq!(redact("nothing", ""), "nothing");
}

#[test]
fn single_try_pass_writes_result_data_and_saves_agent_out() {
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let agent_outcome = ExecOutcome {
        status: Some(0),
        stdout: DONE_JSON.to_string(),
        stderr: String::new(),
        timed_out: false,
        kill_unconfirmed: false,
    };
    let executor = FakeExecutor::new(vec![agent_outcome, FakeExecutor::ok()]);

    let mut cfg = config(2);
    cfg.model = Some("requested-model".to_string());
    let result = run_exercise(&exercise, run_dir.path(), &cfg, &executor);

    assert!(result.passed);
    assert_eq!(result.tries.len(), 1, "stops at the first pass");
    assert_eq!(result.model, "loaded-model");
    assert_eq!(result.tries[0].agent_exit, Some(0));
    assert_eq!(result.tries[0].test_exit, Some(0));
    assert_eq!(result.tries[0].usage.total_tokens, 15);
    assert_eq!(result.seed, 42);
    assert_eq!(result.mode, "sdd");
    assert!(run_dir.path().join("python/demo/agent.out").is_file());
    let agent_out = fs::read_to_string(run_dir.path().join("python/demo/agent.out")).unwrap();
    assert!(agent_out.contains("loaded-model"));
    assert!(run_dir.path().join("python/demo/state/prompt.md").is_file());
    assert!(
        run_dir
            .path()
            .join("python/demo/state/config.json")
            .is_file()
    );
    // The agent spawn mounts only the work copy and state/, runs in
    // /work, and addresses every state file by its /state path.
    let calls = executor.calls.lock().unwrap();
    assert_eq!(calls[0].program, "respondami");
    assert_eq!(calls[0].cwd, std::path::Path::new("/work"));
    assert_eq!(calls[0].mounts.len(), 2);
    assert_eq!(calls[0].mounts[0].container, std::path::Path::new("/work"));
    assert_eq!(calls[0].mounts[1].container, std::path::Path::new("/state"));
    assert_eq!(
        calls[0].mounts[1].host,
        run_dir.path().join("python").join("demo").join("state")
    );
    assert!(calls[0].args.contains(&"/state/prompt.md".to_string()));
    assert!(calls[0].args.contains(&"/state/config.json".to_string()));
    assert!(calls[0].args.contains(&"/state/session.jsonl".to_string()));
    assert!(
        !calls[0].args.iter().any(|arg| arg.contains("/bench")),
        "bench path must never reach the agent: {:?}",
        calls[0].args
    );
    assert!(calls[0].args.contains(&"--json".to_string()));
    assert!(
        calls[0]
            .args
            .windows(2)
            .any(|pair| pair == ["--model", "requested-model"]),
        "--model must be forwarded for autodetect providers: {:?}",
        calls[0].args
    );
    assert!(calls[0].args.contains(&"--session".to_string()));
}

#[test]
fn failed_try_retries_with_feedback_in_same_session() {
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let failing_test = ExecOutcome {
        status: Some(1),
        stdout: String::new(),
        stderr: "test failure detail".to_string(),
        timed_out: false,
        kill_unconfirmed: false,
    };
    let agent_outcome = ExecOutcome {
        status: Some(0),
        stdout: DONE_JSON.to_string(),
        stderr: String::new(),
        timed_out: false,
        kill_unconfirmed: false,
    };
    let executor = FakeExecutor::new(vec![
        agent_outcome.clone(),
        failing_test,
        agent_outcome,
        FakeExecutor::ok(),
    ]);

    let result = run_exercise(&exercise, run_dir.path(), &config(2), &executor);

    assert!(result.passed);
    assert_eq!(result.tries.len(), 2);
    assert!(!result.tries[0].passed);
    assert!(result.tries[1].passed);
    let feedback =
        fs::read_to_string(run_dir.path().join("python/demo/state/feedback-2.md")).unwrap();
    assert!(feedback.contains("test failure detail"));
    // Both agent spawns pointed at the same session file.
    let calls = executor.calls.lock().unwrap();
    let sessions: Vec<&String> = calls
        .iter()
        .filter(|call| call.program == "respondami")
        .filter_map(|call| {
            call.args
                .windows(2)
                .find(|pair| pair[0] == "--session")
                .map(|pair| &pair[1])
        })
        .collect();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0], sessions[1]);
    assert_eq!(sessions[0], "/state/session.jsonl");
    // The retry's task file is the feedback prompt inside /state.
    let task_files: Vec<&String> = calls
        .iter()
        .filter(|call| call.program == "respondami")
        .filter_map(|call| {
            call.args
                .windows(2)
                .find(|pair| pair[0] == "--task-file")
                .map(|pair| &pair[1])
        })
        .collect();
    assert_eq!(
        task_files,
        &[
            &"/state/prompt.md".to_string(),
            &"/state/feedback-2.md".to_string()
        ]
    );
}

#[test]
fn all_tries_failing_records_failure() {
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let agent_outcome = ExecOutcome {
        status: Some(1),
        stdout: String::new(),
        stderr: String::new(),
        timed_out: false,
        kill_unconfirmed: false,
    };
    let executor = FakeExecutor::new(vec![
        agent_outcome.clone(),
        FakeExecutor::exit(1),
        agent_outcome,
        FakeExecutor::exit(1),
    ]);

    let result = run_exercise(&exercise, run_dir.path(), &config(2), &executor);

    assert!(!result.passed);
    assert_eq!(result.tries.len(), 2);
    assert_eq!(result.tries[0].agent_exit, Some(1));
}

#[test]
fn exercise_result_round_trips_through_json() {
    let result = ExerciseResult {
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
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
            },
            auto_answers: 0,
            handoffs: 0,
            wall_secs: 12.5,
        }],
        passed: true,
        spawn_failed: false,
        harness_failed: false,
        wall_secs: 12.5,
        commits: crate::results::Commits {
            respondami: "abc".to_string(),
            bench: "def".to_string(),
        },
    };
    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("\"agentExit\":0"));
    assert!(json.contains("\"wallSecs\":12.5"));
    let parsed: ExerciseResult = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, result);
}

#[test]
fn try_two_sees_session_written_through_the_state_mount() {
    // AC-4: the session lives in the host `state/` directory, which
    // the container sees through the bind mount. A fake agent that
    // appends to the state session file on try 1 must find it there
    // on try 2.
    struct SessionWriter {
        agent_calls: std::sync::Mutex<u32>,
        score_calls: std::sync::Mutex<u32>,
    }
    impl Executor for SessionWriter {
        fn run(&self, spec: &ExecSpec) -> anyhow::Result<ExecOutcome> {
            if spec.args.first().is_some_and(|arg| *arg == "run") {
                let mut calls = self.agent_calls.lock().unwrap();
                *calls += 1;
                let session = spec.mounts[1].host.join("session.jsonl");
                if *calls == 1 {
                    fs::write(&session, "try-1 entry").unwrap();
                } else {
                    assert_eq!(
                        fs::read_to_string(&session).unwrap(),
                        "try-1 entry",
                        "try 2 must resume try 1's session through state/"
                    );
                }
                return Ok(ExecOutcome {
                    status: Some(0),
                    stdout: DONE_JSON.to_string(),
                    ..Default::default()
                });
            }
            // First scoring fails, second passes, so try 2 runs.
            let mut scores = self.score_calls.lock().unwrap();
            *scores += 1;
            Ok(ExecOutcome {
                status: Some(i32::from(*scores == 1)),
                ..Default::default()
            })
        }
    }
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let executor = SessionWriter {
        agent_calls: std::sync::Mutex::new(0),
        score_calls: std::sync::Mutex::new(0),
    };
    // First scoring fails, second passes, so try 2 runs.
    let result = run_exercise(&exercise, run_dir.path(), &config(2), &executor);
    assert_eq!(result.tries.len(), 2, "both tries must run");
    assert!(result.passed);
}

#[test]
#[serial]
fn agent_spec_forwards_api_key_only_when_set() {
    // AC-5: the harness forwards RESPONDAMI_API_KEY by explicit
    // value into agent containers when set, and not at all when
    // unset.
    let previous = std::env::var("RESPONDAMI_API_KEY").ok();
    // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
    unsafe { std::env::set_var("RESPONDAMI_API_KEY", "testkey") };
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let executor = FakeExecutor::new(vec![FakeExecutor::ok(), FakeExecutor::ok()]);
    let _ = run_exercise(&exercise, run_dir.path(), &config(1), &executor);
    assert!(
        executor.calls.lock().unwrap()[0]
            .env
            .contains(&("RESPONDAMI_API_KEY".to_string(), "testkey".to_string())),
        "set key must be forwarded by value"
    );
    // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
    unsafe { std::env::remove_var("RESPONDAMI_API_KEY") };
    let run_dir = tempfile::tempdir().unwrap();
    let executor = FakeExecutor::new(vec![FakeExecutor::ok(), FakeExecutor::ok()]);
    let _ = run_exercise(&exercise, run_dir.path(), &config(1), &executor);
    assert!(
        executor.calls.lock().unwrap()[0].env.is_empty(),
        "unset key must produce no env entries"
    );
    // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
    match previous {
        // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
        Some(value) => unsafe { std::env::set_var("RESPONDAMI_API_KEY", value) },
        // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
        None => unsafe { std::env::remove_var("RESPONDAMI_API_KEY") },
    }
}

#[test]
fn run_exercise_clears_stale_session_and_feedback() {
    // H-3: a fresh invocation must not resume a previous session.
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let exercise_dir = run_dir.path().join("python").join("demo");
    let state_dir = exercise_dir.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(state_dir.join("session.jsonl"), "stale session").unwrap();
    fs::write(state_dir.join("feedback-2.md"), "stale feedback").unwrap();
    let agent = ExecOutcome {
        status: Some(0),
        stdout: DONE_JSON.to_string(),
        ..Default::default()
    };
    let executor = FakeExecutor::new(vec![agent, FakeExecutor::ok()]);

    let result = run_exercise(&exercise, run_dir.path(), &config(1), &executor);

    assert!(result.passed);
    assert!(
        !state_dir.join("session.jsonl").exists(),
        "stale session must be deleted before the first try"
    );
    assert!(!state_dir.join("feedback-2.md").exists());
}

#[test]
fn run_exercise_records_unknown_model_when_unresolved() {
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let executor = FakeExecutor::new(vec![FakeExecutor::ok(), FakeExecutor::ok()]);

    let result = run_exercise(&exercise, run_dir.path(), &config(1), &executor);

    assert_eq!(result.model, "unknown");
}

#[test]
fn agent_spawn_failure_fails_the_try_without_scoring() {
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();

    // Two tries configured: a spawn failure must short-circuit instead
    // of burning the second try with feedback, and must record no
    // try at all — the result stays incomplete, so resume re-runs
    // the exercise once the binary is fixed.
    let result = run_exercise(&exercise, run_dir.path(), &config(2), &FailingExecutor);

    assert!(!result.passed);
    assert_eq!(result.tries.len(), 0);
    // No scoring ran: a failed spawn must not grade pristine starters.
    assert!(
        !crate::results::has_matching_result(
            run_dir.path(),
            &exercise,
            &ExperimentIdentity {
                provider: "llamacpp",
                model: None,
                mode: "sdd",
                seed: 42,
                max_tries: 2,
                wall_min: 30,
                base_url: "http://host.containers.internal:8080",
                context_window: None,
                thinking_level: "high",
                image: "respondami-polyglot:1",
            },
        ),
        "spawn-failure result must not suppress resume"
    );
    assert!(
        !run_dir
            .path()
            .join("python")
            .join("demo")
            .join("score")
            .exists(),
        "score copy must not be created when the agent never spawned"
    );
}

#[test]
fn cpp_work_and_score_copies_are_named_after_the_exercise() {
    // The C++ CMakeLists.txt derives the exercise name (and the
    // `${file}_test.cpp` source it lists) from the source
    // directory's basename, so the work and score copies must be
    // named `demo`, not `work`/`score`.
    let (_bench, exercise) = fixture("cpp");
    let run_dir = tempfile::tempdir().unwrap();
    let agent_outcome = ExecOutcome {
        status: Some(0),
        stdout: DONE_JSON.to_string(),
        stderr: String::new(),
        timed_out: false,
        kill_unconfirmed: false,
    };
    let executor = FakeExecutor::new(vec![agent_outcome, FakeExecutor::ok(), FakeExecutor::ok()]);
    let result = run_exercise(&exercise, run_dir.path(), &config(1), &executor);
    assert!(result.passed, "{result:?}");
    assert!(
        run_dir
            .path()
            .join("cpp")
            .join("demo")
            .join("work")
            .join("demo")
            .join("sol.txt")
            .is_file(),
        "work copy is named after the exercise"
    );
    assert!(
        run_dir
            .path()
            .join("cpp")
            .join("demo")
            .join("score")
            .join("demo")
            .join("sol.txt")
            .is_file(),
        "score copy is named after the exercise"
    );
}

#[test]
fn parse_done_event_ignores_empty_model() {
    // Pre-driver failures emit `"model": ""`; it must not replace a
    // resolved model with a bogus empty one.
    let stdout = r#"{"event":"done","exit":1,"reason":"error","model":"","turns":0,"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0},"auto_answers":0,"handoffs":0}"#;
    let parsed = parse_done_event(stdout).expect("done event parsed");
    assert_eq!(parsed.model, None);
}

#[test]
fn effective_context_window_ignores_flag_for_autodetect_providers() {
    // `generate_config` writes no models block for autodetecting
    // providers, so recording the inert flag would split resume
    // identity on a parameter that never took effect.
    let mut cfg = config(2);
    cfg.context_window = Some(65_536);
    assert_eq!(cfg.effective_context_window(), None);

    cfg.provider = ProviderKind::OpenAI;
    assert_eq!(cfg.effective_context_window(), Some(65_536));
    cfg.context_window = None;
    assert_eq!(cfg.effective_context_window(), Some(32_768));
}

/// Executor that plants a `.respondami` tree in the agent's cwd on
/// its first agent invocation and records whether it is still
/// there on the second.
struct PlantingExecutor {
    seen: std::sync::Mutex<Vec<bool>>,
}

impl Executor for PlantingExecutor {
    fn run(&self, spec: &ExecSpec) -> anyhow::Result<ExecOutcome> {
        // Agent spawns are the only ones whose argv starts with
        // `run` (scoring steps invoke cmake/go/cargo/... directly).
        if spec.args.first().is_some_and(|arg| *arg == "run") {
            // `spec.cwd` is the container path `/work`; the host-side
            // work copy is the first mount's host path.
            let planted = spec.mounts[0].host.join(".respondami");
            let mut seen = self.seen.lock().unwrap();
            if seen.is_empty() {
                fs::create_dir_all(planted.join("skills")).unwrap();
                fs::write(planted.join("skills/planted.md"), "planted").unwrap();
                seen.push(false);
            } else {
                seen.push(planted.exists());
            }
            return Ok(ExecOutcome {
                status: Some(0),
                stdout: DONE_JSON.to_string(),
                stderr: String::new(),
                timed_out: false,
                kill_unconfirmed: false,
            });
        }
        Ok(FakeExecutor::exit(1))
    }
}

#[test]
fn planted_respondami_dir_is_removed_before_the_next_try() {
    let (_bench, exercise) = fixture("python");
    let run_dir = tempfile::tempdir().unwrap();
    let executor = PlantingExecutor {
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let result = run_exercise(&exercise, run_dir.path(), &config(2), &executor);
    assert_eq!(result.tries.len(), 2);
    assert_eq!(
        executor.seen.lock().unwrap().as_slice(),
        &[false, false],
        "try 2 must not see the .respondami tree planted by try 1"
    );
}
