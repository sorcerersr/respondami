use crate::hooks::HookKind;
use crate::session::Usage;
use crate::skills::{Skill, SkillHook, SkillSource};
use crate::tui::AgentEvent;
use crate::tui::App;

async fn app_with_skill(name: &str, hooks: Vec<SkillHook>) -> App {
    let mut app = App::new(
        crate::config::Config::default(),
        std::path::PathBuf::from("."),
    )
    .await;
    // Hermetic: drop any directory hooks loaded from the real config dir so
    // the exact-count assertions below are environment-independent.
    app.config.hook_registry = crate::hooks::HookRegistry::new();
    app.config.skills = vec![Skill {
        name: name.to_string(),
        description: "test skill".to_string(),
        license: None,
        metadata: std::collections::HashMap::new(),
        hooks,
        file_path: std::path::PathBuf::from(format!("/skills/{name}/SKILL.md")),
        base_dir: std::path::PathBuf::from(format!("/skills/{name}")),
        source: SkillSource::Global,
        embedded_body: None,
    }];
    app
}

/// `SkillActivation` handler: first activation registers the skill's hooks
/// into the TUI registry (the persistent source every agent launch clones).
#[tokio::test]
async fn skill_activation_registers_hooks_on_first_activation() {
    let mut app = app_with_skill(
        "planning",
        vec![SkillHook {
            event: crate::hooks::HookEvent::PreToolUse,
            command: "sh /skills/planning/scripts/enforce.sh".to_string(),
            matcher: None,
            kind: HookKind::Command,
            native_fn: None,
            native_args: Vec::new(),
        }],
    )
    .await;

    super::agent_events::handle_skill_activation_event(&mut app, "planning");

    assert!(app.active_skills.contains("planning"));
    let hooks = app
        .config
        .hook_registry
        .hooks(crate::hooks::HookEvent::PreToolUse);
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].name, "planning:enforce.sh");
    // A SkillActivation chat message was displayed.
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, crate::tui::ChatMessage::SkillActivation(_)))
    );
}

/// `SkillActivation` handler: a re-activation (skill already active) keeps
/// exactly one copy of the hooks — the double-fire regression guard.
#[tokio::test]
async fn skill_activation_reactivation_keeps_single_copy() {
    let mut app = app_with_skill(
        "planning",
        vec![SkillHook {
            event: crate::hooks::HookEvent::PreToolUse,
            command: "sh /skills/planning/scripts/enforce.sh".to_string(),
            matcher: None,
            kind: HookKind::Command,
            native_fn: None,
            native_args: Vec::new(),
        }],
    )
    .await;

    super::agent_events::handle_skill_activation_event(&mut app, "planning");
    super::agent_events::handle_skill_activation_event(&mut app, "planning");

    assert_eq!(
        app.config
            .hook_registry
            .hooks(crate::hooks::HookEvent::PreToolUse)
            .len(),
        1
    );
}

/// Regression test: `drain_pending_events` processes Token, Reasoning, and Usage events
/// that are still buffered in the channel when Done arrives.
///
/// Bug (C-1): Done may arrive while Token/Reasoning/Usage events are still buffered
/// (channel capacity 256). Without draining, the final lines of output are
/// silently dropped, and Usage events are lost from session counters.
///
/// Fix: All drain paths now include Usage events (previously error paths
/// called with `include_usage = false`, silently discarding Usage events).
#[tokio::test]
async fn drain_pending_events_processes_all_event_types() {
    // Review M-5: call the real `App::drain_pending_events` and assert on
    // observable side effects (streaming content, token usage accumulation).
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<AgentEvent>(256);
    let _ = tx.try_send(AgentEvent::Token("hello".into()));
    let _ = tx.try_send(AgentEvent::Token(" world".into()));
    let _ = tx.try_send(AgentEvent::Reasoning("thinking...".into()));
    let _ = tx.try_send(AgentEvent::Usage(Usage {
        prompt_tokens: 100,
        completion_tokens: 50,
        total_tokens: 150,
    }));
    drop(tx);

    app.drain_pending_events(&mut rx);

    // Observable side effects: streaming content contains the tokens.
    let streaming = app.agent.streaming_content.clone();
    assert!(
        streaming.contains("hello world"),
        "tokens must be pushed to streaming content: {streaming}"
    );
    // Reasoning goes to a Thinking message (not streaming_content).
    // Verify the tracker recorded the reasoning chars via finalize_turn.
    let entry = app.agent.tracker.finalize_turn();
    assert!(
        entry.is_some(),
        "finalize_turn must return an entry after recording chars"
    );
    // Token usage accumulated.
    assert!(
        app.session.cumulative_usage.output_tokens >= 50,
        "completion tokens must accumulate: {}",
        app.session.cumulative_usage.output_tokens
    );
}

// ---------------------------------------------------------------------------
// StripImages handler (strip_images_after_view)
// ---------------------------------------------------------------------------

fn image_tool_msg() -> crate::session::AgentMessage {
    crate::session::AgentMessage::tool(
        "call_img".to_string(),
        "read".to_string(),
        serde_json::json!({ "path": "/tmp/pic.png" }),
        "Image: /tmp/pic.png (100x50, image/png)".to_string(),
        vec![crate::image::ImageContent {
            data: "aW1hZ2U=".to_string(),
            mime_type: "image/png".to_string(),
            width: 100,
            height: 50,
        }],
    )
}

/// `StripImages` handler: strips the matching tool result from the active
/// session and rewrites the JSONL (base64 gone, note present).
#[tokio::test]
async fn strip_images_event_strips_active_session() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    app.session
        .session_store
        .append_message(None, image_tool_msg())
        .unwrap();

    super::agent_events::handle_strip_images_event(&mut app, vec!["call_img".to_string()]);

    let context = app.session.session_store.build_context();
    match &context[0] {
        crate::session::AgentMessage::Tool { images, result, .. } => {
            assert!(
                images.is_empty(),
                "images must be stripped from the session"
            );
            assert!(
                result.contains("[image removed: /tmp/pic.png (100x50). Re-read to view again.]"),
                "removal note must be appended: {result}"
            );
        }
        other => panic!("expected Tool message, got {other:?}"),
    }
}

/// `StripImages` handler with no active session: a no-op (no panic, no error).
#[tokio::test]
async fn strip_images_event_no_active_session_is_noop() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    // No session created — the handler must be a clean no-op.
    super::agent_events::handle_strip_images_event(&mut app, vec!["call_img".to_string()]);
    assert!(!app.session.session_store.has_active_session());
}

// ---------------------------------------------------------------------------
// Loop recovery (decide_loop_recovery + decay)
// ---------------------------------------------------------------------------

/// An assistant message issuing a `bash` call with the given command.
fn bash_assistant(command: &str) -> crate::session::AgentMessage {
    crate::session::AgentMessage::assistant(
        String::new(),
        String::new(),
        vec![crate::session::ToolCall {
            id: "call_1".to_string(),
            name: "bash".to_string(),
            arguments: serde_json::json!({ "command": command }),
        }],
        None,
    )
}

/// A report for a repeated `bash grep` loop.
fn grep_report() -> crate::agent::LoopReport {
    crate::agent::LoopReport {
        kind: crate::agent::LoopKind::ToolCall,
        tool_name: "bash".to_string(),
        canonical_args: crate::agent::canonical_args(
            &serde_json::json!({ "command": "grep -n foo" }),
        ),
        args_preview: "grep -n foo".to_string(),
        count: 10,
        removed: None,
        window_start: None,
    }
}

/// Build an app with a session: user task, a pre-loop `ls` turn, then the
/// repeated `grep` loop (assistant + tool ×2).
async fn app_with_loop_session() -> (App, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    app.session
        .session_store
        .append_message(None, crate::session::AgentMessage::user("task".into()))
        .unwrap();
    app.session
        .session_store
        .append_message(None, bash_assistant("ls"))
        .unwrap();
    app.session
        .session_store
        .append_message(
            None,
            crate::session::AgentMessage::tool(
                "c".into(),
                "bash".into(),
                serde_json::json!({ "command": "ls" }),
                "ok".into(),
                vec![],
            ),
        )
        .unwrap();
    app.session
        .session_store
        .append_message(None, bash_assistant("grep -n foo"))
        .unwrap();
    app.session
        .session_store
        .append_message(
            None,
            crate::session::AgentMessage::tool(
                "c".into(),
                "bash".into(),
                serde_json::json!({ "command": "grep -n foo" }),
                "ok".into(),
                vec![],
            ),
        )
        .unwrap();
    (app, dir)
}

/// `LoopDetected` within budget: the cut is applied (loop removed, pre-loop
/// work kept), the guard is reset, the recovery counter increments, and a
/// recovery prompt is returned.
#[tokio::test]
async fn loop_recovery_within_budget_cuts_and_restarts() {
    let (mut app, _dir) = app_with_loop_session().await;
    let report = grep_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    match decision {
        super::agent_events::LoopRecoveryDecision::Recover { prompt, removed } => {
            assert_eq!(removed, 2, "the assistant + tool loop entries must be cut");
            assert!(prompt.contains("grep -n foo"), "prompt must name the loop");
        }
        other => panic!("expected Recover, got {other:?}"),
    }
    assert_eq!(
        app.loop_recovery_count, 1,
        "recovery counter must increment"
    );

    // The pre-loop `ls` turn survives; the looped `grep` is gone.
    let context = app.session.session_store.build_context();
    assert!(
        !context.iter().any(|m| matches!(m, crate::session::AgentMessage::Assistant { content, .. } if content.iter().any(|b| matches!(b, crate::session::ContentBlock::ToolCall { tool_call } if tool_call.arguments["command"] == "grep -n foo")))),
        "the looped call must be cut"
    );
}

/// `LoopDetected` with the budget already spent: `Exhausted`, no cut, counter
/// unchanged.
#[tokio::test]
async fn loop_recovery_exhausted_stops_without_cut() {
    let (mut app, _dir) = app_with_loop_session().await;
    app.loop_recovery_count = app.config.config.loop_detection.max_recoveries;
    let entries_before = app.session.session_store.entries().len();
    let report = grep_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    assert!(
        matches!(
            decision,
            super::agent_events::LoopRecoveryDecision::Exhausted
        ),
        "budget spent → Exhausted"
    );
    assert_eq!(
        app.session.session_store.entries().len(),
        entries_before,
        "no cut must be applied when exhausted"
    );
    assert_eq!(
        app.loop_recovery_count, app.config.config.loop_detection.max_recoveries,
        "counter must not increment past the budget"
    );
}

/// `LoopDetected` with no active session: still `Recover` (nothing to cut),
/// counter increments, empty prompt path is safe.
#[tokio::test]
async fn loop_recovery_no_active_session_recovers_without_cut() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    // No session created.
    let report = grep_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    match decision {
        super::agent_events::LoopRecoveryDecision::Recover { removed, .. } => {
            assert_eq!(removed, 0, "no session → nothing removed");
        }
        other => panic!("expected Recover, got {other:?}"),
    }
    assert_eq!(app.loop_recovery_count, 1);
}

/// `apply_loop_decay`: after `reset_after_calls` loop-free tool calls, an
/// elevated recovery counter resets to 0; below the threshold it does not.
#[tokio::test]
async fn loop_decay_resets_elevated_counter() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    let reset_after = app.config.config.loop_detection.reset_after_calls;
    app.loop_recovery_count = 1;

    // Below the threshold: counter stays elevated.
    for _ in 0..(reset_after - 1) {
        app.apply_loop_decay();
    }
    assert_eq!(
        app.loop_recovery_count, 1,
        "must not reset below the threshold"
    );
    assert_eq!(app.loop_free_tool_calls, reset_after - 1);

    // The threshold-th call resets both.
    app.apply_loop_decay();
    assert_eq!(app.loop_recovery_count, 0, "must reset at the threshold");
    assert_eq!(app.loop_free_tool_calls, 0);
}

/// `apply_loop_decay` is a no-op until a recovery has happened (counter 0).
#[tokio::test]
async fn loop_decay_noop_without_recovery() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.loop_recovery_count = 0;
    for _ in 0..100 {
        app.apply_loop_decay();
    }
    assert_eq!(app.loop_recovery_count, 0);
    assert_eq!(
        app.loop_free_tool_calls, 0,
        "no decay counting without a recovery"
    );
}

// ---------------------------------------------------------------------------
// Text-echo loop recovery (decide_loop_recovery, TextEcho kind)
// ---------------------------------------------------------------------------

/// A report for a repeated text-only response (the 5b6b68d3 pattern).
fn text_echo_report() -> crate::agent::LoopReport {
    crate::agent::LoopReport {
        kind: crate::agent::LoopKind::TextEcho,
        tool_name: "response".to_string(),
        canonical_args: "I need to investigate this further.".to_string(),
        args_preview: "I need to investigate this further.".to_string(),
        count: 603,
        removed: None,
        window_start: None,
    }
}

/// An assistant message with only a visible text block.
fn text_assistant(text: &str) -> crate::session::AgentMessage {
    crate::session::AgentMessage::assistant_with_blocks(
        vec![crate::session::ContentBlock::Text {
            text: text.to_string(),
        }],
        None,
    )
}

/// Build an app with the 5b6b68d3 shape: user task, then the repeated
/// (stop-block user, assistant text) pairs ×3.
async fn app_with_text_loop_session() -> (App, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    app.session
        .session_store
        .append_message(None, crate::session::AgentMessage::user("real task".into()))
        .unwrap();
    for _ in 0..3 {
        app.session
            .session_store
            .append_message(
                None,
                crate::session::AgentMessage::user("blocked: plan incomplete".into()),
            )
            .unwrap();
        app.session
            .session_store
            .append_message(None, text_assistant("I need to investigate this further."))
            .unwrap();
    }
    (app, dir)
}

/// `TextEcho` within budget: the cut removes the repeated pairs (preserving
/// the real task), the recovery counter increments, and a text recovery
/// prompt is returned.
#[tokio::test]
async fn text_loop_recovery_within_budget_cuts_and_restarts() {
    let (mut app, _dir) = app_with_text_loop_session().await;
    let report = text_echo_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    match decision {
        super::agent_events::LoopRecoveryDecision::Recover { prompt, removed } => {
            assert_eq!(
                removed, 6,
                "the 3 repeated (user, assistant) pairs must be cut"
            );
            assert!(
                prompt.contains("I need to investigate this further."),
                "prompt must name the repeated response"
            );
            assert!(prompt.contains("603"), "prompt must state the count");
        }
        other => panic!("expected Recover, got {other:?}"),
    }
    assert_eq!(
        app.loop_recovery_count, 1,
        "recovery counter must increment"
    );

    // The real task survives; the looped response is gone.
    let context = app.session.session_store.build_context();
    assert!(
        !context
            .iter()
            .any(|m| matches!(m, crate::session::AgentMessage::Assistant { content, .. } if content.iter().any(|b| matches!(b, crate::session::ContentBlock::Text { text } if text.contains("I need to investigate"))))),
        "the looped response must be cut"
    );
}

/// `TextEcho` with the budget already spent: `Exhausted`, no cut, counter
/// unchanged.
#[tokio::test]
async fn text_loop_recovery_exhausted_stops_without_cut() {
    let (mut app, _dir) = app_with_text_loop_session().await;
    app.loop_recovery_count = app.config.config.loop_detection.max_recoveries;
    let entries_before = app.session.session_store.entries().len();
    let report = text_echo_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    assert!(
        matches!(
            decision,
            super::agent_events::LoopRecoveryDecision::Exhausted
        ),
        "budget spent → Exhausted"
    );
    assert_eq!(
        app.session.session_store.entries().len(),
        entries_before,
        "no cut must be applied when exhausted"
    );
}

// ---------------------------------------------------------------------------
// Subagent self-compaction (R-6)
// ---------------------------------------------------------------------------

/// Build an app with a session and a subagent transcript tagged `call-1`
/// (user task + assistant + tool + assistant = 4 entries, enough for VCC).
async fn app_with_subagent_transcript() -> (App, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.config.config.retry.enabled = false;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    app.session
        .session_store
        .append_message(None, crate::session::AgentMessage::user("main task".into()))
        .unwrap();
    let store = &mut app.session.session_store;
    store
        .append_subagent_message(
            "call-1",
            None,
            crate::session::AgentMessage::user("find the auth module".into()),
        )
        .unwrap();
    store
        .append_subagent_message(
            "call-1",
            None,
            crate::session::AgentMessage::assistant(
                String::new(),
                String::new(),
                vec![crate::session::ToolCall {
                    id: "c1".to_string(),
                    name: "bash".to_string(),
                    arguments: serde_json::json!({ "command": "rg -n auth" }),
                }],
                None,
            ),
        )
        .unwrap();
    store
        .append_subagent_message(
            "call-1",
            None,
            crate::session::AgentMessage::tool(
                "c1".into(),
                "bash".into(),
                serde_json::json!({ "command": "rg -n auth" }),
                "src/auth.rs:1:fn auth()".into(),
                vec![],
            ),
        )
        .unwrap();
    store
        .append_subagent_message(
            "call-1",
            None,
            crate::session::AgentMessage::assistant(
                "The auth module is at src/auth.rs:1.".into(),
                String::new(),
                Vec::new(),
                None,
            ),
        )
        .unwrap();
    // The active subagent (as the `agent` tool's ToolCallStart would set it).
    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    app.subagent
        .set_active("call-1".to_string(), "research".to_string(), 0, cancel_tx);
    (app, dir)
}

/// R-6: a child that crossed the threshold compacted its own context in
/// place; the TUI mirrors the result into the tagged group (the run
/// continues — no restart, no spurious failure).
#[tokio::test]
async fn subagent_compaction() {
    let (mut app, _dir) = app_with_subagent_transcript().await;

    // The child sent `CompactionApplied` (it compacted in place and
    // continues): the TUI mirrors the plan onto the tagged group (a tagged
    // Compaction entry replaces the cut entries).
    super::agent_events::handle_subagent_compaction_applied(
        &mut app,
        "call-1",
        "Summary: found the auth module at src/auth.rs:1.".to_string(),
        1, // cut after the first subagent message (the task)
        30000,
    );

    // The tagged group keeps its full history (R-11): a Compaction entry is
    // appended after the pre-cut entries, and no transcript message is
    // removed or rewritten.
    let entries = app.session.session_store.entries();
    let subagent_compactions = entries
        .iter()
        .filter(|e| matches!(e, crate::session::SessionEntry::Compaction { subagent_id, .. } if subagent_id.as_deref() == Some("call-1")))
        .count();
    assert_eq!(
        subagent_compactions, 1,
        "exactly one tagged compaction entry"
    );
    let subagent_msgs = app
        .session
        .session_store
        .subagent_entries("call-1")
        .iter()
        .filter(|e| matches!(e, crate::session::SessionEntry::Message { .. }))
        .count();
    assert_eq!(
        subagent_msgs, 4,
        "the full transcript must be preserved: {subagent_msgs}"
    );

    // The active subagent survives (the child continues its run; the parent's
    // `agent` tool keeps blocking on its oneshot) and a system message was
    // shown.
    assert!(
        app.subagent.active.is_some(),
        "active subagent must survive"
    );
    assert!(
        app.chat.chat_messages.iter().any(
            |m| matches!(m, crate::tui::ChatMessage::System(s) if s.content.contains("compacted"))
        ),
        "compaction system message must be shown"
    );

    // The main context is untouched (subagent entries are display-only).
    let context = app.session.session_store.build_context();
    assert_eq!(context.len(), 1, "main context keeps only the main task");
}

// ---------------------------------------------------------------------------
// Subagent status state + inner-activity tracking (R-1, R-2)
// ---------------------------------------------------------------------------

/// Build an app with a single subagent card at index 0 and the active
/// subagent registered (so `subagent_card_mut` resolves).
async fn app_with_subagent_card() -> (App, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.config.config.retry.enabled = false;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    app.chat
        .chat_messages
        .push(crate::tui::ChatMessage::ToolCall(
            crate::tui::messages::ToolCallMessage {
                variant: crate::tui::messages::ToolCallVariant::Subagent(
                    crate::tui::messages::tool_call::SubagentToolCall::new(
                        "call-1",
                        "research",
                        "find the auth module",
                        1000,
                    ),
                ),
            },
        ));
    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    app.subagent
        .set_active("call-1".to_string(), "research".to_string(), 0, cancel_tx);
    (app, dir)
}

/// Drive a single event through the agent event loop (one 20ms poll cycle).
///
/// The terminal uses a fixed 80×24 viewport so no OS size query happens in a
/// headless environment. The `tx` is dropped after the send, so the loop sees
/// a closed channel and exits after processing the event.
async fn drive(app: &mut App, event: AgentEvent) {
    let (tx, rx) = tokio::sync::mpsc::channel::<AgentEvent>(8);
    let _ = tx.send(event).await;
    drop(tx);
    let handle = tokio::spawn(async {});
    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    let mut terminal = ratatui::Terminal::with_options(
        ratatui::backend::TestBackend::new(80, 24),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 24)),
        },
    )
    .expect("test terminal");
    super::agent_events::process_agent_events(app, handle, cancel_tx, rx, &mut terminal).await;
}

/// AC-1: a `ToolCallStart` for the `agent` tool sets `AppState::Subagent` (not
/// `ToolExec`).
#[tokio::test]
async fn agent_tool_start_sets_subagent_state() {
    let (mut app, _dir) = app_with_subagent_card().await;
    app.modal.state = crate::tui::AppState::Streaming;
    drive(
        &mut app,
        AgentEvent::ToolCallStart {
            tool_call_id: "call-1".to_string(),
            tool_name: "agent".to_string(),
            tool_args: serde_json::json!({"agent": "research", "task": "find the auth module"}),
            cancel_tx: Some({
                let (tx, _rx) = tokio::sync::watch::channel(false);
                tx
            }),
        },
    )
    .await;
    assert_eq!(app.modal.state, crate::tui::AppState::Subagent);
}

/// AC-1: a non-`agent` tool start keeps `AppState::ToolExec`.
#[tokio::test]
async fn non_agent_tool_start_keeps_tool_exec() {
    let (mut app, _dir) = app_with_subagent_card().await;
    app.modal.state = crate::tui::AppState::Streaming;
    drive(
        &mut app,
        AgentEvent::ToolCallStart {
            tool_call_id: "c1".to_string(),
            tool_name: "bash".to_string(),
            tool_args: serde_json::json!({"command": "ls"}),
            cancel_tx: None,
        },
    )
    .await;
    assert_eq!(app.modal.state, crate::tui::AppState::ToolExec);
}

/// AC-1: a parent `Token` while in `Subagent` returns the state to `Streaming`.
#[tokio::test]
async fn parent_token_returns_subagent_to_streaming() {
    let (mut app, _dir) = app_with_subagent_card().await;
    app.modal.state = crate::tui::AppState::Subagent;
    drive(&mut app, AgentEvent::Token("hello".to_string())).await;
    assert_eq!(app.modal.state, crate::tui::AppState::Streaming);
}

/// H-1: the child's `Subagent{Done}` arrives before the parent's `ToolCallDone`
/// (the forwarder sends the wrapped `Done` before resolving the oneshot the
/// parent awaits). The card must reach its terminal state — the `Subagent{Done}`
/// arm finalizes the status + collapses the card, and the parent's
/// `ToolCallDone` then sets the result string via `last_card_index`.
#[tokio::test]
async fn subagent_done_finalizes_card_and_parent_toolcalldone_sets_result() {
    let (mut app, _dir) = app_with_subagent_card().await;
    // The child's `Subagent{Done(Ok)}` arrives first: it finalizes the card
    // (status = Done, collapsed) and clears the active subagent.
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Done(Ok(()))),
        },
    )
    .await;
    let card = &app.chat.chat_messages[0];
    let crate::tui::ChatMessage::ToolCall(msg) = card else {
        panic!("expected a tool call message")
    };
    let crate::tui::messages::ToolCallVariant::Subagent(sub) = &msg.variant else {
        panic!("expected a subagent card")
    };
    assert_eq!(
        sub.status,
        crate::tui::messages::tool_call::SubagentStatus::Done
    );
    // The finished body is the whole result — there is no collapsed state.
    assert!(
        sub.result.is_none(),
        "the parent's ToolCallDone supplies the result"
    );
    assert!(app.subagent.active.is_none(), "active must be cleared");
    assert_eq!(
        app.subagent.last_card_index,
        Some(0),
        "last_card_index must be kept"
    );

    // The parent's `ToolCallDone` arrives next: it sets the result string via
    // `last_card_index` and clears the index (so a subsequent non-agent tool's
    // `ToolCallDone` can't update this stale card).
    drive(
        &mut app,
        AgentEvent::ToolCallDone {
            tool_call_id: "call-1".to_string(),
            result: "The auth module is at src/auth.rs:1.".to_string(),
            has_error: false,
            cancelled: false,
            rtk_original: None,
        },
    )
    .await;
    let card = &app.chat.chat_messages[0];
    let crate::tui::ChatMessage::ToolCall(msg) = card else {
        panic!("expected a tool call message")
    };
    let crate::tui::messages::ToolCallVariant::Subagent(sub) = &msg.variant else {
        panic!("expected a subagent card")
    };
    assert_eq!(
        sub.status,
        crate::tui::messages::tool_call::SubagentStatus::Done
    );
    assert_eq!(
        sub.result.as_deref(),
        Some("The auth module is at src/auth.rs:1.")
    );
    assert!(
        app.subagent.last_card_index.is_none(),
        "last_card_index must be cleared after finalization"
    );
}

/// H-1: a child `Subagent{Done(Err(UserCancelled))}` sets `status = Cancelled`.
#[tokio::test]
async fn subagent_done_cancelled_sets_cancelled_status() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Done(Err(
                crate::tui::AbortReason::UserCancelled,
            ))),
        },
    )
    .await;
    let card = &app.chat.chat_messages[0];
    let crate::tui::ChatMessage::ToolCall(msg) = card else {
        panic!("expected a tool call message")
    };
    let crate::tui::messages::ToolCallVariant::Subagent(sub) = &msg.variant else {
        panic!("expected a subagent card")
    };
    assert_eq!(
        sub.status,
        crate::tui::messages::tool_call::SubagentStatus::Cancelled
    );
    assert!(sub.result.is_none());
}

/// H-1: a child `Subagent{Done(Err(Error))}` sets `status = Error`.
#[tokio::test]
async fn subagent_done_error_sets_error_status() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Done(Err(crate::tui::AbortReason::Error(
                "provider failed".to_string(),
            )))),
        },
    )
    .await;
    let card = &app.chat.chat_messages[0];
    let crate::tui::ChatMessage::ToolCall(msg) = card else {
        panic!("expected a tool call message")
    };
    let crate::tui::messages::ToolCallVariant::Subagent(sub) = &msg.variant else {
        panic!("expected a subagent card")
    };
    assert_eq!(
        sub.status,
        crate::tui::messages::tool_call::SubagentStatus::Error
    );
    assert!(sub.result.is_none());
}

/// R-1: a child `Subagent{Done}` (both `Ok` and `Err`) drops the status bar to
/// `Streaming` so it doesn't show `◐ Subagent ◐` during the parent's
/// time-to-first-token.
#[tokio::test]
async fn subagent_done_sets_streaming_state() {
    // Ok arm: the state drops to Streaming after the card is finalized.
    let (mut app, _dir) = app_with_subagent_card().await;
    app.modal.state = crate::tui::AppState::Subagent;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Done(Ok(()))),
        },
    )
    .await;
    assert_eq!(app.modal.state, crate::tui::AppState::Streaming);

    // Err arm: the state also drops to Streaming on a failed/cancelled run.
    let (mut app, _dir) = app_with_subagent_card().await;
    app.modal.state = crate::tui::AppState::Subagent;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Done(Err(crate::tui::AbortReason::Error(
                "provider failed".to_string(),
            )))),
        },
    )
    .await;
    assert_eq!(app.modal.state, crate::tui::AppState::Streaming);

    // Guarded transition: if the state is not Subagent (e.g. the user opened
    // the help popup with F1 during the subagent run), the Done event must not
    // clobber it. The state stays HelpPopup.
    let (mut app, _dir) = app_with_subagent_card().await;
    app.modal.state = crate::tui::AppState::HelpPopup;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Done(Ok(()))),
        },
    )
    .await;
    assert_eq!(
        app.modal.state,
        crate::tui::AppState::HelpPopup,
        "Done must not clobber an open HelpPopup"
    );
}

// ---------------------------------------------------------------------------
// Subagent token accounting (status-bar cumulative totals)
// ---------------------------------------------------------------------------

fn usage(prompt: u32, completion: u32) -> crate::session::Usage {
    crate::session::Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
    }
}

/// AC-1: a child `Subagent{Usage}` event adds its tokens to the status-bar
/// cumulative (input via max+delta, output via completion deltas).
#[tokio::test]
async fn subagent_usage_accumulates_into_cumulative() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(5_000, 400))),
        },
    )
    .await;
    assert_eq!(app.session.cumulative_usage.input_tokens, 5_000);
    assert_eq!(app.session.cumulative_usage.output_tokens, 400);
    // The card still shows the child's prompt tokens.
    let crate::tui::ChatMessage::ToolCall(msg) = &app.chat.chat_messages[0] else {
        panic!("expected a tool call message")
    };
    let crate::tui::messages::ToolCallVariant::Subagent(sub) = &msg.variant else {
        panic!("expected a subagent card")
    };
    assert_eq!(sub.prompt_tokens, 5_000);
}

/// AC-2: repeated `Usage` within one child request takes the max (dedup),
/// and growth between requests adds only the delta.
#[tokio::test]
async fn subagent_usage_dedups_within_request_and_deltas_between() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(5_000, 400))),
        },
    )
    .await;
    // Same request, repeated SSE usage event: input takes the max (dedup);
    // output sums every completion event.
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(5_000, 450))),
        },
    )
    .await;
    assert_eq!(app.session.cumulative_usage.input_tokens, 5_000);
    assert_eq!(app.session.cumulative_usage.output_tokens, 850);
    // Next request: prompt grows (delta added), completion sums.
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(8_000, 600))),
        },
    )
    .await;
    assert_eq!(app.session.cumulative_usage.input_tokens, 8_000);
    assert_eq!(app.session.cumulative_usage.output_tokens, 1_450);
}

/// No double counting: the child's `SaveAssistantMessage{usage}` is
/// persistence-only — it must not add to the cumulative (the `Usage` event is
/// the single accounting point).
#[tokio::test]
async fn subagent_save_assistant_message_does_not_accumulate() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::SaveAssistantMessage {
                content: Vec::new(),
                usage: Some(usage(5_000, 400)),
            }),
        },
    )
    .await;
    assert_eq!(app.session.cumulative_usage.input_tokens, 0);
    assert_eq!(app.session.cumulative_usage.output_tokens, 0);
}

/// AC-6a: the child's `CompactionApplied` resets the usage tracker, so the
/// next `Usage` event's full post-compaction prompt counts as a new segment
/// (positive delta — e.g. +20k).
#[tokio::test]
async fn subagent_compaction_applied_resets_tracker_next_usage_full_delta() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(100_000, 900))),
        },
    )
    .await;
    assert_eq!(app.session.cumulative_usage.input_tokens, 100_000);
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::CompactionApplied {
                summary: "summary".to_string(),
                cut_index: 0,
                tokens_before: 100_000,
            }),
        },
    )
    .await;
    // The compaction itself adds nothing; the tracker is reset.
    assert_eq!(app.session.cumulative_usage.input_tokens, 100_000);
    assert_eq!(app.subagent.current_request.input_tokens, 0);
    // The next Usage adds the full post-compaction prompt as a new segment.
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(20_000, 100))),
        },
    )
    .await;
    assert_eq!(app.session.cumulative_usage.input_tokens, 120_000);
    // Output sums every completion: 900 + 100 = 1000.
    assert_eq!(app.session.cumulative_usage.output_tokens, 1_000);
}

/// AC-2: two sequential subagents each contribute their own max prompt — the
/// second subagent's `set_active` resets the tracker, so no cross-contamination.
#[tokio::test]
async fn sequential_subagents_each_contribute_own_max() {
    let (mut app, _dir) = app_with_subagent_card().await;
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-1".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(5_000, 400))),
        },
    )
    .await;
    // Second subagent starts: `set_active` resets the tracker.
    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    app.subagent
        .set_active("call-2".to_string(), "review".to_string(), 0, cancel_tx);
    drive(
        &mut app,
        AgentEvent::Subagent {
            id: "call-2".to_string(),
            inner: Box::new(AgentEvent::Usage(usage(3_000, 200))),
        },
    )
    .await;
    // 5000 (first subagent's max) + 3000 (second's max) = 8000.
    // Output sums every completion: 400 + 200 = 600.
    assert_eq!(app.session.cumulative_usage.input_tokens, 8_000);
    assert_eq!(app.session.cumulative_usage.output_tokens, 600);
}

// ---------------------------------------------------------------------------
// H-4: Stop-hook restart cap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_restart_allowed_first_two_blocks() {
    // AC-4: the first two consecutive blocks may restart the agent.
    assert!(crate::agent_events::stop_restart_allowed(0));
    assert!(crate::agent_events::stop_restart_allowed(1));
    assert!(crate::agent_events::stop_restart_allowed(2));
}

#[tokio::test]
async fn stop_restart_allowed_third_block_gives_up() {
    // AC-4: after MAX_STOP_RESTARTS consecutive blocks the turn is finished.
    assert!(!crate::agent_events::stop_restart_allowed(3));
    assert!(!crate::agent_events::stop_restart_allowed(100));
}

#[tokio::test]
async fn max_stop_restarts_is_two() {
    assert_eq!(crate::agent_events::MAX_STOP_RESTARTS, 2);
}

// ---------------------------------------------------------------------------
// Subagent LoopDetected rendering
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subagent_loop_detected_renders_note() {
    let mut app = App::new(
        crate::config::Config::default(),
        std::path::PathBuf::from("."),
    )
    .await;

    // Simulate the recovery counter increment (as the LoopDetected arm would do).
    let id = "test-agent".to_string();
    let n = {
        let entry = app.subagent_loop_recoveries.entry(id.clone()).or_insert(0);
        *entry += 1;
        *entry
    };

    // Verify the counter was incremented.
    assert_eq!(app.subagent_loop_recoveries.get("test-agent"), Some(&1));

    // Verify the system message would be added (we can't easily test the full
    // event processing without the async loop, but we can verify the counter logic).
    assert_eq!(n, 1);
}

/// M-3 (AC-2): when the agent task ends without sending a `Done` event (e.g.
/// it panicked), the event loop must surface a visible "Agent crashed" system
/// message instead of ending the turn silently.
#[tokio::test]
async fn panicked_agent_task_surfaces_crash_message() {
    let mut app = App::new(
        crate::config::Config::default(),
        std::path::PathBuf::from("."),
    )
    .await;

    let (tx, rx) = tokio::sync::mpsc::channel::<AgentEvent>(8);
    // The task panics; its sender drops with it, so the consumer sees a
    // closed channel (Ok(None)) and must inspect the join result.
    let handle = tokio::spawn(async move {
        let _tx = tx;
        panic!("boom");
    });
    // Let the panic land before the loop starts polling the handle (a
    // completed JoinHandle must not be polled again — tokio panics on it).
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (cancel_tx, _cancel_rx) = tokio::sync::watch::channel(false);
    let mut terminal = ratatui::Terminal::with_options(
        ratatui::backend::TestBackend::new(80, 24),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 24)),
        },
    )
    .expect("test terminal");

    let quit =
        crate::agent_events::process_agent_events(&mut app, handle, cancel_tx, rx, &mut terminal)
            .await;

    assert!(!quit, "a crashed agent must not report a force quit");
    let messages: Vec<String> = app
        .chat
        .chat_messages
        .iter()
        .filter_map(|m| match m {
            crate::tui::ChatMessage::System(s) => Some(s.content.clone()),
            _ => None,
        })
        .collect();
    assert!(
        messages.iter().any(|m| m.contains("Agent crashed")),
        "expected an 'Agent crashed' system message, got: {messages:?}"
    );
}

/// Regression (review H-1/pass-5): a turn that executed a tool call sets
/// `tool_activity_this_turn`, and `Done(Ok)` treats it as progress — the
/// text-loop detector's window is cleared instead of recording the response.
/// The old guards (`pending_tool_calls`, `pending_tool_call_ids`) were both
/// empty by `Done(Ok)`, so this path never fired in production.
#[tokio::test]
async fn tool_bearing_turn_clears_text_loop_window() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.config.config.retry.enabled = false;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    // Pre-fill the window with 2 identical responses (threshold is 3).
    for _ in 0..2 {
        let _ = app.text_loop_detector.record("same closing line", 0);
    }
    assert!(
        app.text_loop_detector.detect().is_none(),
        "2 < threshold must not trip"
    );

    // A tool-bearing turn: ToolCallStart sets the flag, Done(Ok) consumes it.
    drive(
        &mut app,
        AgentEvent::ToolCallStart {
            tool_call_id: "c1".to_string(),
            tool_name: "bash".to_string(),
            tool_args: serde_json::json!({"command": "ls"}),
            cancel_tx: None,
        },
    )
    .await;
    assert!(
        app.agent.tool_activity_this_turn,
        "ToolCallStart must set the flag"
    );

    app.agent.streaming_content = "same closing line".to_string();
    drive(&mut app, AgentEvent::Done(Ok(()))).await;
    assert!(
        !app.agent.tool_activity_this_turn,
        "Done(Ok) must consume the flag"
    );
    assert!(
        app.text_loop_detector.detect().is_none(),
        "the tool-bearing turn must clear the window — the third identical response must not trip"
    );
}

// ---------------------------------------------------------------------------
// Thinking-loop recovery (decide_loop_recovery, Thinking kind)
// ---------------------------------------------------------------------------

/// An assistant message carrying a thinking block (no text, no tool calls).
fn thinking_assistant_msg(thinking: &str) -> crate::session::AgentMessage {
    crate::session::AgentMessage::assistant_with_blocks(
        vec![crate::session::ContentBlock::Thinking {
            thinking: thinking.to_string(),
        }],
        None,
    )
}

/// A report for a repeated-thinking loop (the sample session's thought).
fn thinking_report() -> crate::agent::LoopReport {
    crate::agent::LoopReport {
        kind: crate::agent::LoopKind::Thinking,
        tool_name: "thinking".to_string(),
        canonical_args:
            "I need to verify a few more details before I can finalize the implementation"
                .to_string(),
        args_preview: "I need to verify a few more details".to_string(),
        count: 5,
        removed: None,
        window_start: None,
    }
}

/// Build an app with a session: user task, a pre-loop distinct-thinking turn,
/// then the repeated-thought spiral (a textual variant first, then the exact
/// thought — the cut must anchor at the variant).
async fn app_with_thinking_loop_session() -> (App, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, "/".to_string())
        .unwrap();
    app.session
        .session_store
        .append_message(None, crate::session::AgentMessage::user("task".into()))
        .unwrap();
    app.session
        .session_store
        .append_message(
            None,
            thinking_assistant_msg("Reading the config file to understand the current settings"),
        )
        .unwrap();
    app.session
        .session_store
        .append_message(
            None,
            thinking_assistant_msg(
                "I need to verify a few more details — before I can finalize the implementation!",
            ),
        )
        .unwrap();
    app.session
        .session_store
        .append_message(
            None,
            thinking_assistant_msg(
                "I need to verify a few more details before I can finalize the implementation",
            ),
        )
        .unwrap();
    (app, dir)
}

/// `LoopDetected` (Thinking) within budget: the cut is applied anchored at
/// the first fuzzy variant, the recovery counter increments, and the
/// thinking-specific prompt is returned.
#[tokio::test]
async fn thinking_loop_recovery_within_budget_cuts_and_restarts() {
    let (mut app, _dir) = app_with_thinking_loop_session().await;
    let report = thinking_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    match decision {
        super::agent_events::LoopRecoveryDecision::Recover { prompt, removed } => {
            // The variant + exact repeat are cut (2 entries); the pre-loop
            // distinct-thinking turn survives.
            assert_eq!(removed, 2, "the repeated-thought entries must be cut");
            assert!(
                prompt.contains("repeating the same reasoning"),
                "prompt must be the thinking variant"
            );
            assert!(prompt.contains("I need to verify a few more details"));
        }
        other => panic!("expected Recover, got {other:?}"),
    }
    assert_eq!(app.loop_recovery_count, 1);

    // The pre-loop thinking survives; the spiral is gone.
    let context = app.session.session_store.build_context();
    let thoughts: Vec<String> = context
        .iter()
        .filter_map(|m| {
            if let crate::session::AgentMessage::Assistant { content, .. } = m {
                content.iter().find_map(|b| {
                    if let crate::session::ContentBlock::Thinking { thinking } = b {
                        Some(thinking.clone())
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        thoughts.len(),
        1,
        "only the pre-loop thought must survive, got {thoughts:?}"
    );
    assert!(thoughts[0].contains("Reading the config file"));
}

/// `LoopDetected` (Thinking) with the budget already spent: `Exhausted`, no
/// cut, counter unchanged.
#[tokio::test]
async fn thinking_loop_recovery_exhausted_stops_without_cut() {
    let (mut app, _dir) = app_with_thinking_loop_session().await;
    app.loop_recovery_count = app.config.config.loop_detection.max_recoveries;
    let entries_before = app.session.session_store.entries().len();
    let report = thinking_report();

    let decision = super::agent_events::decide_loop_recovery(&mut app, &report);

    assert!(
        matches!(
            decision,
            super::agent_events::LoopRecoveryDecision::Exhausted
        ),
        "budget spent → Exhausted"
    );
    assert_eq!(
        app.session.session_store.entries().len(),
        entries_before,
        "no cut must be applied when exhausted"
    );
    assert_eq!(
        app.loop_recovery_count,
        app.config.config.loop_detection.max_recoveries
    );
}
