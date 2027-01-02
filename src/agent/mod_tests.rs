use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

use crate::image::ImageContent;
use crate::session::{AgentMessage, ContentBlock, ToolCall, Usage};
use crate::skills::{Skill, SkillSource};
use crate::tui::AgentEvent;

fn img() -> ImageContent {
    ImageContent {
        data: "aW1hZ2U=".to_string(),
        mime_type: "image/png".to_string(),
        width: 100,
        height: 50,
    }
}

#[test]
fn vision_gate_enabled_keeps_images() {
    let (content, images) = super::apply_vision_gate(true, "Image: x".to_string(), vec![img()]);
    assert_eq!(content, "Image: x");
    assert_eq!(images.len(), 1);
}

#[test]
fn vision_gate_disabled_drops_images_with_note() {
    let (content, images) = super::apply_vision_gate(false, "Image: x".to_string(), vec![img()]);
    assert!(
        images.is_empty(),
        "images must be dropped when vision is off"
    );
    assert!(
        content.contains("Vision disabled"),
        "note must explain the drop: {content}"
    );
    assert!(
        content.contains("1 image"),
        "note must state the count: {content}"
    );
    assert!(
        content.contains("provider.vision: true"),
        "note must point at the provider-level config key: {content}"
    );
}

#[test]
fn vision_gate_disabled_no_images_is_noop() {
    let (content, images) = super::apply_vision_gate(false, "plain text".to_string(), Vec::new());
    assert_eq!(content, "plain text", "no images → content unchanged");
    assert_eq!(images, Vec::new());
}

// ---------------------------------------------------------------------------
// image_removal_note / strip_images_from_tool (strip_images_after_view)
// ---------------------------------------------------------------------------

#[test]
fn image_removal_note_format() {
    let note = super::image_removal_note("/tmp/pic.png", 100, 50);
    assert_eq!(
        note,
        "[image removed: /tmp/pic.png (100x50). Re-read to view again.]"
    );
}

fn tool_msg_with_image() -> AgentMessage {
    AgentMessage::tool(
        "call_img".to_string(),
        "read".to_string(),
        serde_json::json!({ "path": "/tmp/pic.png" }),
        "Image: /tmp/pic.png (100x50, image/png)".to_string(),
        vec![img()],
    )
}

#[test]
fn strip_images_from_tool_clears_images_and_appends_note() {
    let msg = tool_msg_with_image();
    let stripped = super::strip_images_from_tool(&msg);

    match &stripped {
        AgentMessage::Tool { result, images, .. } => {
            assert!(images.is_empty(), "images must be cleared");
            assert!(
                result.starts_with("Image: /tmp/pic.png"),
                "original result text must be preserved: {result}"
            );
            assert!(
                result.contains("[image removed: /tmp/pic.png (100x50). Re-read to view again.]"),
                "removal note must be appended: {result}"
            );
            // The note is on its own line after the original result.
            assert!(result.contains("\n[image removed:"));
        }
        other => panic!("expected Tool message, got {other:?}"),
    }
}

#[test]
fn strip_images_from_tool_no_images_is_noop() {
    let msg = AgentMessage::tool(
        "call_txt".to_string(),
        "read".to_string(),
        serde_json::json!({ "path": "/tmp/file.txt" }),
        "file contents".to_string(),
        Vec::new(),
    );
    let stripped = super::strip_images_from_tool(&msg);
    assert_eq!(
        serde_json::to_value(&stripped).unwrap(),
        serde_json::to_value(&msg).unwrap(),
        "no images → byte-identical message"
    );
}

#[test]
fn strip_images_from_tool_non_tool_is_noop() {
    let msg = AgentMessage::user("hello".to_string());
    let stripped = super::strip_images_from_tool(&msg);
    assert_eq!(
        serde_json::to_value(&stripped).unwrap(),
        serde_json::to_value(&msg).unwrap(),
        "non-tool message → unchanged"
    );
}

#[test]
fn strip_images_from_tool_missing_path_uses_unknown() {
    let msg = AgentMessage::tool(
        "call_img".to_string(),
        "read".to_string(),
        serde_json::json!({}),
        "Image: x".to_string(),
        vec![img()],
    );
    let stripped = super::strip_images_from_tool(&msg);
    match &stripped {
        AgentMessage::Tool { result, .. } => {
            assert!(
                result.contains("[image removed: unknown (100x50). Re-read to view again.]"),
                "missing path → 'unknown': {result}"
            );
        }
        other => panic!("expected Tool message, got {other:?}"),
    }
}

/// Byte-identity invariant: the live-context strip and the session strip
/// (same function) must produce identical digests, so the history guard sees
/// the same message on both sides.
#[test]
fn strip_images_from_tool_digest_changes() {
    let msg = tool_msg_with_image();
    let original_digest = crate::history_guard::message_digest(&msg);
    let stripped = super::strip_images_from_tool(&msg);
    let stripped_digest = crate::history_guard::message_digest(&stripped);
    assert_ne!(
        original_digest, stripped_digest,
        "strip must change the digest (the expected one-time drift)"
    );
}

/// `strip_seen_images`: strips every image in the context, recomputes digests
/// in lockstep, and emits a `StripImages` event with the stripped IDs.
#[tokio::test]
async fn strip_seen_images_strips_and_emits_event() {
    use crate::history_guard::MessageDigest;
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(16);
    let mut context = vec![
        AgentMessage::user("look at this".to_string()),
        tool_msg_with_image(),
        AgentMessage::assistant("here it is".to_string(), String::new(), Vec::new(), None),
    ];
    let mut digests: Vec<MessageDigest> = context
        .iter()
        .map(crate::history_guard::message_digest)
        .collect();

    super::strip_seen_images(&mut context, &mut digests, &tx).await;

    // The tool message is stripped; the others are untouched.
    match &context[1] {
        AgentMessage::Tool { images, result, .. } => {
            assert_eq!(images.as_slice(), []);
            assert!(result.contains("[image removed:"));
        }
        other => panic!("expected Tool message, got {other:?}"),
    }
    match &context[0] {
        AgentMessage::User { content, .. } => assert_eq!(content, "look at this"),
        other => panic!("expected User message, got {other:?}"),
    }

    // Digests recomputed in lockstep with the stripped context.
    assert_eq!(digests.len(), context.len());
    for (d, m) in digests.iter().zip(context.iter()) {
        assert_eq!(*d, crate::history_guard::message_digest(m));
    }

    // Exactly one StripImages event carrying the stripped tool call ID.
    let event = rx.try_recv().expect("StripImages event must be emitted");
    match event {
        AgentEvent::StripImages { tool_call_ids } => {
            assert_eq!(tool_call_ids, vec!["call_img".to_string()]);
        }
        other => panic!("expected StripImages, got {other:?}"),
    }
    assert!(rx.try_recv().is_err(), "no further events");
}

/// `strip_seen_images` with no images: no mutation, no event.
#[tokio::test]
async fn strip_seen_images_no_images_no_event() {
    use crate::history_guard::MessageDigest;
    use tokio::sync::mpsc;

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(16);
    let mut context = vec![AgentMessage::user("hello".to_string())];
    let mut digests: Vec<MessageDigest> = context
        .iter()
        .map(crate::history_guard::message_digest)
        .collect();

    super::strip_seen_images(&mut context, &mut digests, &tx).await;

    assert!(rx.try_recv().is_err(), "no event when nothing to strip");
    assert_eq!(context.len(), 1);
}

#[test]
fn build_system_prompt_no_agents_md() {
    let dir = TempDir::new().unwrap();
    let (prompt, err) = super::build_system_prompt_with_agents_md(dir.path(), &[]);
    assert!(err.is_none());
    assert!(!prompt.contains("<project_context>"));
    assert!(prompt.contains("You are Respondami"));
    assert!(prompt.contains("Current date:"));
    assert!(prompt.contains("Current working directory:"));
}

#[test]
fn build_system_prompt_with_agents_md() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "# Project Rules\nBe nice.").unwrap();
    let (prompt, err) = super::build_system_prompt_with_agents_md(dir.path(), &[]);
    assert!(err.is_none());
    assert!(prompt.starts_with("You are Respondami"));
    assert!(prompt.contains("<project_context>"));
    assert!(prompt.contains("<project_instructions path="));
    assert!(prompt.contains("# Project Rules"));
    assert!(prompt.contains("</project_context>"));
    assert!(prompt.contains("Current date:"));
    assert!(prompt.contains("Current working directory:"));
    // R-3: the `## Skills` section triggers on "the skill is active" (covers
    // pre-activation, not just "the user asked").
    assert!(prompt.contains("whenever the skill is active"));
}

#[test]
fn build_system_prompt_agents_md_error_includes_skills() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("AGENTS.md")).unwrap();

    let skills = vec![Skill {
        name: "test-skill".to_string(),
        description: "A test skill".to_string(),
        license: None,
        metadata: HashMap::new(),
        hooks: Vec::new(),
        file_path: PathBuf::from("/test/SKILL.md"),
        base_dir: PathBuf::from("/test"),
        source: SkillSource::Global,
        embedded_body: None,
    }];

    let (prompt, err) = super::build_system_prompt_with_agents_md(dir.path(), &skills);
    assert!(
        err.is_some(),
        "AGENTS.md as directory should cause load error"
    );
    assert!(
        prompt.contains("<available_skills>"),
        "skills block must be included even when AGENTS.md load fails"
    );
    assert!(prompt.contains("test-skill"));
}

#[test]
fn build_system_prompt_includes_answer_style_rules() {
    let dir = TempDir::new().unwrap();
    let (prompt, err) = super::build_system_prompt_with_agents_md(dir.path(), &[]);
    assert!(err.is_none());
    for expected in [
        "Lead with the direct answer",
        "Keep essential steps, caveats, material uncertainties, and specifics",
        "Use plain prose by default",
        "mandates a format",
        "lead with the outcome",
        "Check available resources (files, docs, tools) before asking a question",
        "Ask only when the ambiguity would change the outcome",
        "state the assumption",
        "Flag uncertainty only when it affects correctness or a decision",
    ] {
        assert!(prompt.contains(expected), "prompt missing: {expected}");
    }
}

#[test]
fn build_system_prompt_drops_replaced_style_lines() {
    let dir = TempDir::new().unwrap();
    let (prompt, err) = super::build_system_prompt_with_agents_md(dir.path(), &[]);
    assert!(err.is_none());
    for replaced in [
        "Be concise and direct",
        "explain what you're doing briefly",
        "summarize what you did",
    ] {
        assert!(
            !prompt.contains(replaced),
            "prompt still contains replaced line: {replaced}"
        );
    }
    // Non-style guidelines are preserved verbatim.
    for preserved in [
        "Use read to examine files instead of bash",
        "Use edit for targeted changes",
        "Show file paths clearly",
        "precise oldText/newText pairs",
        "If a tool call fails, analyze the error",
        "not in thinking/reasoning blocks",
    ] {
        assert!(
            prompt.contains(preserved),
            "prompt missing preserved guideline: {preserved}"
        );
    }
}

#[test]
fn hook_registry_empty_no_hooks() {
    let registry = crate::hooks::HookRegistry::new();
    assert_eq!(registry.hooks(crate::hooks::HookEvent::PreToolUse).len(), 0);
}

#[test]
fn hook_registry_blocks_pre_tool_use() {
    // Review M-5: verify the registry API returns hooks for PreToolUse and
    // that a registered hook is visible to the matcher.
    let mut registry = crate::hooks::HookRegistry::new();
    assert!(!registry.has_hooks(crate::hooks::HookEvent::PreToolUse));

    registry.add(crate::hooks::Hook {
        event: crate::hooks::HookEvent::PreToolUse,
        name: "test-hook".to_string(),
        command: "echo blocked".to_string(),
        script: None,
        source: crate::hooks::HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: crate::hooks::ToolMatcher::All,
        kind: crate::hooks::HookKind::Command,
        native_fn: None,
        native_args: vec![],
    });

    assert!(registry.has_hooks(crate::hooks::HookEvent::PreToolUse));
    assert_eq!(registry.hooks(crate::hooks::HookEvent::PreToolUse).len(), 1);
    assert!(
        registry.hooks(crate::hooks::HookEvent::PreToolUse)[0]
            .matcher
            .matches("bash")
    );
}

/// Regression test: agent loop must reject empty responses (content="" with no tool calls)
/// when the provider returns an empty response, the agent loop should send Done(Err(...))
/// instead of saving the empty assistant message to the session.
#[tokio::test]
async fn agent_loop_rejects_empty_response() {
    // Review M-5: call the real agent loop with a stub provider that returns
    // an empty response, and verify the loop sends Done(Err(...)).
    let (tx, mut rx) = tokio::sync::mpsc::channel::<AgentEvent>(256);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));
    let rtk_state = crate::tools::rtk::RtkState {
        path: None,
        version_ok: false,
    };

    // Stub provider: returns a single empty content chunk, then closes.
    let provider = scripted_provider(vec![vec![crate::provider::ChatChunk::Content(
        String::new(),
    )]]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        vec![AgentMessage::user("hello".to_string())],
        "hello".to_string(),
        crate::config::Config::default(),
        PathBuf::from("."),
        crate::tools::ToolRegistry::new(),
        crate::hooks::HookRegistry::new(),
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(5),
        None,
    )
    .await;

    // The loop should have sent Done(Err(...)) for the empty response.
    let mut saw_done_err = false;
    for _ in 0..16 {
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await {
            Ok(Some(AgentEvent::Done(Err(_)))) => {
                saw_done_err = true;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => break,
        }
    }
    assert!(
        saw_done_err,
        "agent loop must send Done(Err) for an empty response with no tool calls"
    );
}

/// Regression: `scroll_to_bottom` must be set on all agent exit paths.
/// Every exit path from `process_agent_events` must set `auto_scroll` = true
/// (guarded by !`pinned_scroll`) to ensure the complete response is visible.
#[tokio::test]
async fn scroll_to_bottom_on_all_exit_paths_logic() {
    // Review M-5: call the real `App::maybe_auto_scroll` and verify the
    // pinned_scroll guard behaves correctly.
    let dir = tempfile::TempDir::new().unwrap();
    let mut app =
        crate::tui::App::new(crate::config::Config::default(), dir.path().to_path_buf()).await;

    // Not pinned: auto_scroll must be set.
    app.chat.pinned_scroll = false;
    app.chat.auto_scroll = false;
    app.maybe_auto_scroll();
    assert!(
        app.chat.auto_scroll,
        "auto_scroll must be set when not pinned"
    );

    // Pinned: auto_scroll must NOT be set.
    app.chat.pinned_scroll = true;
    app.chat.auto_scroll = false;
    app.maybe_auto_scroll();
    assert!(
        !app.chat.auto_scroll,
        "auto_scroll must NOT be set when pinned"
    );
}

fn test_tool_call(id: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: serde_json::json!({ "command": "ls" }),
    }
}

/// C1 regression: the first tool call of a multi-tool response must carry the
/// response's non-tool blocks plus only its own tool call — no duplication of
/// its tool call, no leak of later tool calls.
#[test]
fn canonical_turn_blocks_first_call_shape() {
    let tc0 = test_tool_call("call_0");
    let tc1 = test_tool_call("call_1");
    let content = vec![
        ContentBlock::Thinking {
            thinking: "hmm".into(),
        },
        ContentBlock::Text {
            text: "let me check".into(),
        },
        ContentBlock::ToolCall {
            tool_call: tc0.clone(),
        },
        ContentBlock::ToolCall {
            tool_call: tc1.clone(),
        },
    ];

    let blocks = super::canonical_turn_blocks(&content, &tc0, true);

    assert_eq!(
        blocks.len(),
        3,
        "first call: thinking + text + own tool call only"
    );
    assert!(matches!(blocks[0], ContentBlock::Thinking { .. }));
    assert!(matches!(blocks[1], ContentBlock::Text { .. }));
    match &blocks[2] {
        ContentBlock::ToolCall { tool_call } => assert_eq!(tool_call.id, "call_0"),
        other => panic!("expected ToolCall last, got {other:?}"),
    }
}

/// C1: subsequent tool calls carry only their own tool call.
#[test]
fn canonical_turn_blocks_subsequent_call_shape() {
    let tc1 = test_tool_call("call_1");
    let content = vec![ContentBlock::Text { text: "x".into() }];

    let blocks = super::canonical_turn_blocks(&content, &tc1, false);

    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ContentBlock::ToolCall { tool_call } => assert_eq!(tool_call.id, "call_1"),
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

/// C1: a first call with no thinking/text still yields exactly its own tool call.
#[test]
fn canonical_turn_blocks_first_call_no_prose() {
    let tc0 = test_tool_call("call_0");
    let content = vec![
        ContentBlock::ToolCall {
            tool_call: tc0.clone(),
        },
        ContentBlock::ToolCall {
            tool_call: test_tool_call("call_1"),
        },
    ];

    let blocks = super::canonical_turn_blocks(&content, &tc0, true);

    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ContentBlock::ToolCall { tool_call } => assert_eq!(tool_call.id, "call_0"),
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

/// Byte-identity invariant: the live context message and the session-rebuilt
/// message (after JSONL persistence) must serialize identically on the wire
/// and produce identical history-guard digests.
#[test]
fn live_and_session_assistant_forms_identical() {
    let blocks = vec![
        ContentBlock::Thinking {
            thinking: "t".into(),
        },
        ContentBlock::Text { text: "x".into() },
        ContentBlock::ToolCall {
            tool_call: test_tool_call("call_0"),
        },
    ];
    let usage = Usage {
        prompt_tokens: 100,
        completion_tokens: 20,
        total_tokens: 120,
    };
    let live = AgentMessage::assistant_with_blocks(blocks, Some(usage));

    // Simulate JSONL persistence + context rebuild.
    let wire = serde_json::to_value(&live).unwrap();
    let rebuilt: AgentMessage = serde_json::from_value(wire.clone()).unwrap();

    assert_eq!(
        serde_json::to_value(&rebuilt).unwrap(),
        wire,
        "rebuilt message must be byte-identical on the wire"
    );
    assert_eq!(
        crate::history_guard::message_digest(&rebuilt),
        crate::history_guard::message_digest(&live),
        "digests must match so the history guard stays silent"
    );
}

/// Every pushed message gets a digest matching `message_digest`, kept in
/// lockstep with the context list.
#[test]
fn push_context_message_lockstep_digests() {
    let mut context: Vec<AgentMessage> = Vec::new();
    let mut digests: Vec<crate::history_guard::MessageDigest> = Vec::new();

    let first = AgentMessage::user("first".to_string());
    let first_digest = crate::history_guard::message_digest(&first);
    super::push_context_message(&mut context, &mut digests, first);

    let second = AgentMessage::user("second".to_string());
    let second_digest = crate::history_guard::message_digest(&second);
    super::push_context_message(&mut context, &mut digests, second);

    assert_eq!(context.len(), 2);
    assert_eq!(digests.len(), 2);
    assert_eq!(digests[0], first_digest);
    assert_eq!(digests[1], second_digest);
}

/// L-14 regression: `activate_skill` with an empty name must not emit a
/// `SkillActivation` event (the old code emitted `skill_name: "unknown"`,
/// which polluted the TUI's `active_skills` set and the saved session header).
/// It still returns an error tool result so the model can correct itself.
#[tokio::test]
async fn activate_skill_empty_name_emits_no_activation_event() {
    use crate::agent::streaming::AgentResponse;
    use crate::config::Config;
    use crate::history_guard::MessageDigest;
    use crate::hooks::HookRegistry;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(16);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let mut hook_registry = HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let skills: &[Skill] = &[];
    let response = AgentResponse {
        content: Vec::new(),
        usage: None,
    };
    let mut current_context: Vec<AgentMessage> = Vec::new();
    let mut context_digests: Vec<MessageDigest> = Vec::new();
    let mut active_skills: Vec<String> = Vec::new();

    let mut ctx = super::ToolCallCtx {
        tx: &tx,
        config: &config,
        cwd: std::path::Path::new("."),
        rtk_state: &rtk_state,
        tool_registry: &tool_registry,
        hook_registry: &mut hook_registry,
        cancel_rx: &cancel_rx,
        skills,
        response: &response,
        current_context: &mut current_context,
        context_digests: &mut context_digests,
        active_skills: &mut active_skills,
        first_tool_call: true,
    };

    let tc = ToolCall {
        id: "call_empty".to_string(),
        name: "activate_skill".to_string(),
        arguments: serde_json::json!({ "name": "" }),
    };

    let outcome = super::execute_tool_call(&mut ctx, &tc).await;
    assert!(
        matches!(outcome, super::ToolCallOutcome::Continue),
        "empty skill name should continue the loop, got: {outcome:?}"
    );

    // No SkillActivation event must be emitted for an empty name.
    let mut saw_activation = false;
    let mut saw_error_result = false;
    while let Ok(event) = rx.try_recv() {
        match &event {
            AgentEvent::SkillActivation { .. } => saw_activation = true,
            AgentEvent::SaveToolResult { result, .. }
                if result.contains("skill name is required") =>
            {
                saw_error_result = true;
            }
            _ => {}
        }
    }
    assert!(!saw_activation, "no SkillActivation event for empty name");
    assert!(saw_error_result, "error tool result must be saved");
}

// ---------------------------------------------------------------------------
// Subagent in-place compaction (child agent loop)
// ---------------------------------------------------------------------------

/// A provider that streams a scripted sequence of responses, one per request
/// (the last script repeats). Mirrors the `ScriptedProvider` in
/// `subagents_tests.rs` so the child loop runs deterministically without a
/// real model endpoint.
struct ScriptedProvider {
    scripts: std::sync::Arc<std::sync::Mutex<Vec<Vec<crate::provider::ChatChunk>>>>,
}

#[async_trait::async_trait]
impl crate::provider::ProviderTrait for ScriptedProvider {
    fn clone_box(&self) -> Box<dyn crate::provider::ProviderTrait> {
        Box::new(ScriptedProvider {
            scripts: std::sync::Arc::clone(&self.scripts),
        })
    }
    async fn stream_chat(
        &self,
        _req: &crate::provider::ChatRequest,
        tx: tokio::sync::mpsc::Sender<crate::provider::ChatChunk>,
        _cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), crate::provider::ProviderError> {
        let script = {
            let mut scripts = self.scripts.lock().expect("scripts lock poisoned");
            if scripts.len() > 1 {
                scripts.remove(0)
            } else {
                scripts.first().cloned().unwrap_or_default()
            }
        };
        for chunk in script {
            tx.send(chunk).await.map_err(|_e| {
                crate::provider::ProviderError::IncompleteStream {
                    detail: "channel closed".into(),
                }
            })?;
        }
        Ok(())
    }
    async fn complete(
        &self,
        _req: &crate::provider::ChatRequest,
    ) -> Result<crate::provider::CompletionResponse, crate::provider::ProviderError> {
        Ok(crate::provider::CompletionResponse {
            content: String::new(),
            usage: None,
        })
    }
    async fn ping(&self, _model: &str) -> Result<(), crate::provider::ProviderError> {
        Ok(())
    }
    async fn list_models(
        &self,
    ) -> Result<Vec<crate::provider::DiscoveredModel>, crate::provider::ProviderError> {
        Ok(Vec::new())
    }
}

fn scripted_provider(scripts: Vec<Vec<crate::provider::ChatChunk>>) -> crate::provider::Provider {
    crate::provider::Provider::from_trait(Box::new(ScriptedProvider {
        scripts: std::sync::Arc::new(std::sync::Mutex::new(scripts)),
    }))
}

/// One tool-call response: a single delta carrying the full id/name/args.
fn sc_tool_call(id: &str, name: &str, args: &str) -> crate::provider::ChatChunk {
    crate::provider::ChatChunk::ToolCall(crate::provider::ToolCallDelta {
        index: 0,
        id: Some(id.to_string()),
        name: Some(name.to_string()),
        arguments: Some(args.to_string()),
    })
}

fn sc_usage(prompt: u32) -> crate::provider::ChatChunk {
    crate::provider::ChatChunk::Usage(Usage {
        prompt_tokens: prompt,
        completion_tokens: 10,
        total_tokens: prompt + 10,
    })
}

/// A child context large enough for VCC to compact (`live_len` >= 3): system +
/// task user + a prior assistant + tool pair.
fn child_compaction_context() -> Vec<AgentMessage> {
    vec![
        AgentMessage::system("You are a subagent.".to_string()),
        AgentMessage::user("Investigate the build failure.".to_string()),
        AgentMessage::assistant(
            "Let me check the logs.".to_string(),
            String::new(),
            Vec::new(),
            None,
        ),
        AgentMessage::tool(
            "c1".to_string(),
            "bash".to_string(),
            serde_json::json!({ "command": "ls" }),
            "file listing".to_string(),
            Vec::new(),
        ),
    ]
}

/// R-1/R-3: a subagent whose usage crosses the compaction threshold compacts
/// in place (emits `CompactionApplied`) and CONTINUES to a final `Done(Ok)`,
/// instead of exiting with a spurious failure. No `NeedsCompaction` is sent.
#[tokio::test]
async fn subagent_in_place_compaction_continues() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    // resp1: a tool call + usage that crosses the threshold (16384). resp2: the
    // final text answer, streamed after the in-place compaction.
    let provider = scripted_provider(vec![
        vec![
            sc_tool_call("child-1", "bash", r#"{"command":"echo hi"}"#),
            sc_usage(16384),
        ],
        vec![crate::provider::ChatChunk::Content(
            "Done investigating.".to_string(),
        )],
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        child_compaction_context(),
        "Investigate the build failure.".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(10),
        Some("call-child".to_string()),
    )
    .await;

    let mut saw_compaction = false;
    let mut saw_needs_compaction = false;
    let mut saw_done_ok = false;
    let mut saw_step_limit = false;
    let mut tokens_before = 0u32;
    for _ in 0..64 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::CompactionApplied {
                summary,
                tokens_before: tb,
                ..
            } => {
                saw_compaction = true;
                assert!(!summary.is_empty(), "summary must be non-empty");
                tokens_before = *tb;
            }
            AgentEvent::NeedsCompaction { .. } => saw_needs_compaction = true,
            AgentEvent::StepLimitReached => saw_step_limit = true,
            AgentEvent::Done(Ok(())) => {
                saw_done_ok = true;
                break;
            }
            AgentEvent::Done(Err(e)) => panic!("child must not fail: {e:?}"),
            _ => {}
        }
    }
    assert!(saw_compaction, "CompactionApplied must be emitted");
    assert!(
        tokens_before > 0,
        "tokens_before must be > 0 (M-1: the engine entries must not be
        subagent-tagged, or build_context_from_entries skips them and the
        token-based tail-budget/smart-keep are disabled)"
    );
    assert!(
        !saw_needs_compaction,
        "a subagent must not send NeedsCompaction"
    );
    assert!(
        !saw_step_limit,
        "the child must stream the next response, not busy-spin to the step budget"
    );
    assert!(saw_done_ok, "the child must continue to Done(Ok)");
}

/// Phase 6d regression: a subagent that compacts TWICE must not produce a
/// nested summary. The first compaction stores the summary as a
/// `[Previous conversation summary]` user message; the second compaction must
/// detect it and emit a `SessionEntry::Compaction` so VCC's `merge_previous`
/// folds the old summary into the new one (not verbatim). Without this fix,
/// the second summary contains the first summary verbatim (bloat) and the
/// subagent re-does work it already completed.
#[tokio::test]
async fn subagent_double_compaction_no_nested_summary() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    // Simulate the context AFTER a first in-place compaction: system +
    // previous-summary user message + a kept assistant/tool pair. The first
    // response's usage crosses the threshold, triggering a second compaction.
    let prev_summary =
        "[Session Goal]\n- Investigate the build failure.\n\n[Files And Changes]\n- src/main.rs"
            .to_string();
    let context = vec![
        AgentMessage::system("You are a subagent.".to_string()),
        AgentMessage::user(format!("[Previous conversation summary]\n{prev_summary}")),
        AgentMessage::assistant(
            "Let me check the logs.".to_string(),
            String::new(),
            Vec::new(),
            None,
        ),
        AgentMessage::tool(
            "c1".to_string(),
            "bash".to_string(),
            serde_json::json!({ "command": "ls" }),
            "file listing".to_string(),
            Vec::new(),
        ),
    ];

    // resp1: a tool call + usage that crosses the threshold (16384). resp2: the
    // final text answer, streamed after the second in-place compaction.
    let provider = scripted_provider(vec![
        vec![
            sc_tool_call("child-2", "bash", r#"{"command":"echo hi"}"#),
            sc_usage(16384),
        ],
        vec![crate::provider::ChatChunk::Content("Done.".to_string())],
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        context,
        "Investigate the build failure.".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(10),
        Some("call-child".to_string()),
    )
    .await;

    let mut saw_compaction = false;
    let mut saw_done_ok = false;
    let mut second_summary = String::new();
    for _ in 0..64 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::CompactionApplied { summary, .. } => {
                saw_compaction = true;
                second_summary = summary.clone();
            }
            AgentEvent::Done(Ok(())) => {
                saw_done_ok = true;
                break;
            }
            AgentEvent::Done(Err(e)) => panic!("child must not fail: {e:?}"),
            _ => {}
        }
    }
    assert!(saw_compaction, "CompactionApplied must be emitted");
    assert!(saw_done_ok, "the child must continue to Done(Ok)");
    // The second summary must NOT contain the previous summary verbatim.
    // `merge_previous` folds the old summary's sections into the new one;
    // the verbatim text (including the `[Session Goal]` header from the old
    // summary) must not appear as a nested block.
    assert!(
        !second_summary.contains(
            "[Session Goal]\n- Investigate the build failure.\n\n[Files And Changes]\n- src/main.rs"
        ),
        "the second summary must not contain the previous summary verbatim: {second_summary}"
    );
}

/// Phase 6e regression (M-1): on a second in-place compaction the group-mirror
/// offset must be 1 (not 2). Before the first compaction the group excludes the
/// system + task-user messages (`group[i] == current_context[i + 2]`); after it,
/// the summary-user message (`current_context[1]`) maps to the group's tagged
/// Compaction entry (`group[0]`), so the offset is 1. A stale `-2` offset would
/// cut the persisted group one entry too early, leaving the JSONL transcript
/// out of sync with the live LLM context.
#[tokio::test]
async fn subagent_double_compaction_group_mirror_offset() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    // Context after a first in-place compaction: system + summary + a kept
    // assistant/tool pair + a final assistant. The live window starts at
    // index 2 (after the Compaction entry), live_len = 3. The cut is at the
    // first user turn in the live window (keep:1); with no user turns in the
    // kept tail, the cut is CompactAll (cut_index = entries.len() = 5). The
    // group-relative cut is 5 - 1 = 4 (offset 1, not 2). A stale `-2` offset
    // would give 3, cutting one entry too early.
    let prev_summary = "[Session Goal]\n- Investigate.".to_string();
    let context = vec![
        AgentMessage::system("You are a subagent.".to_string()),
        AgentMessage::user(format!("[Previous conversation summary]\n{prev_summary}")),
        AgentMessage::assistant("Let me check.".to_string(), String::new(), Vec::new(), None),
        AgentMessage::tool(
            "c1".to_string(),
            "bash".to_string(),
            serde_json::json!({ "command": "ls" }),
            "file listing".to_string(),
            Vec::new(),
        ),
        AgentMessage::assistant(
            "Found the issue.".to_string(),
            String::new(),
            Vec::new(),
            None,
        ),
    ];

    let provider = scripted_provider(vec![
        vec![
            sc_tool_call("child-2", "bash", r#"{"command":"echo hi"}"#),
            sc_usage(16384),
        ],
        vec![crate::provider::ChatChunk::Content("Done.".to_string())],
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        context,
        "Investigate the build failure.".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(10),
        Some("call-child".to_string()),
    )
    .await;

    let mut saw_compaction = false;
    let mut group_cut = 0usize;
    let mut saw_done_ok = false;
    for _ in 0..64 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::CompactionApplied { cut_index, .. } => {
                saw_compaction = true;
                group_cut = *cut_index;
            }
            AgentEvent::Done(Ok(())) => {
                saw_done_ok = true;
                break;
            }
            AgentEvent::Done(Err(e)) => panic!("child must not fail: {e:?}"),
            _ => {}
        }
    }
    assert!(saw_compaction, "CompactionApplied must be emitted");
    assert!(saw_done_ok, "the child must continue to Done(Ok)");
    // The group-relative cut must be 4 (offset 1), not 3 (the stale offset 2
    // that would cut one entry too early on the second compaction).
    assert_eq!(
        group_cut, 4,
        "the group-mirror offset must be 1 on a second compaction (M-1); got {group_cut}"
    );
}

/// R-2: the child's own `PreCompact` hook fires on in-place compaction and its
/// stdout is appended to the summary (the model-context injection).
#[tokio::test]
async fn subagent_precompact_hook_fires_in_child_registry() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let mut hook_registry = crate::hooks::HookRegistry::new();
    hook_registry.add(crate::hooks::Hook {
        event: crate::hooks::HookEvent::PreCompact,
        name: "marker-hook".to_string(),
        command: "echo HOOK_MARKER_123".to_string(),
        script: None,
        source: crate::hooks::HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: crate::hooks::ToolMatcher::All,
        kind: crate::hooks::HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    });
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    let provider = scripted_provider(vec![
        vec![
            sc_tool_call("child-1", "bash", r#"{"command":"echo hi"}"#),
            sc_usage(16384),
        ],
        vec![crate::provider::ChatChunk::Content("Done.".to_string())],
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        child_compaction_context(),
        "Investigate the build failure.".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(10),
        Some("call-child".to_string()),
    )
    .await;

    let mut summary = String::new();
    let mut saw_done_ok = false;
    for _ in 0..64 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::CompactionApplied { summary: s, .. } => summary = s.clone(),
            AgentEvent::Done(Ok(())) => {
                saw_done_ok = true;
                break;
            }
            AgentEvent::Done(Err(e)) => panic!("child must not fail: {e:?}"),
            _ => {}
        }
    }
    assert!(saw_done_ok, "the child must continue to Done(Ok)");
    assert!(
        summary.contains("HOOK_MARKER_123"),
        "the PreCompact hook stdout must be appended to the summary: {summary}"
    );
    assert!(
        summary.contains("[hook: marker-hook]"),
        "the hook must be framed by name: {summary}"
    );
}

/// R-6 non-regression: the main agent (`subagent_id: None`) crossing the
/// threshold still sends `NeedsCompaction` and returns — no in-place
/// compaction, no `CompactionApplied`.
#[tokio::test]
async fn main_agent_still_sends_needs_compaction() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    // The first response's usage crosses the threshold; the main agent must
    // signal the TUI and return on the next iteration. The response carries a
    // tool call (a text-only response would end the turn before the next
    // iteration's threshold check; a usage-only response is empty and would
    // hit the empty-retry path).
    let provider = scripted_provider(vec![vec![
        sc_tool_call("m1", "bash", r#"{"command":"echo hi"}"#),
        sc_usage(16384),
    ]]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        vec![
            AgentMessage::system("You are Respondami.".to_string()),
            AgentMessage::user("do the thing".to_string()),
        ],
        "do the thing".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        None,
        None,
    )
    .await;

    let mut saw_needs_compaction = false;
    let mut saw_compaction_applied = false;
    for _ in 0..32 {
        // The channel closes when the agent returns after NeedsCompaction, so
        // a closed channel is the expected end of the stream (not an error).
        let Some(ev) = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
        else {
            break;
        };
        match &ev {
            AgentEvent::NeedsCompaction { reason, .. } => {
                saw_needs_compaction = true;
                assert!(matches!(reason, crate::tui::CompactionReason::Threshold));
                break;
            }
            AgentEvent::CompactionApplied { .. } => saw_compaction_applied = true,
            _ => {}
        }
    }
    assert!(saw_needs_compaction, "main agent must send NeedsCompaction");
    assert!(
        !saw_compaction_applied,
        "main agent must not compact in place"
    );
}

/// Phase 6a/6e regression: the `context_too_small_to_compact` boundary. The
/// guard uses VCC's `live_len <= 2` refusal floor, which maps to
/// `len <= 3` for the first compaction (live window starts at index 1) and
/// `len <= 4` for a second compaction (live window starts at index 2, after
/// the prior `Compaction` entry). LLM mode's floor is higher (`len >= 6`), so
/// a 4- or 5-message context passes this guard and is handed to the engine,
/// where LLM mode refuses (non-fatal on the threshold path).
#[test]
fn context_too_small_to_compact_boundary() {
    // First compaction (no prior summary): 1 (system only), 2 (system + task),
    // and 3 (+ assistant) are all too small (the `len <= 3` floor).
    assert!(super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string())
    ]));
    assert!(super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        AgentMessage::user("task".to_string())
    ]));
    assert!(super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant("a".to_string(), String::new(), Vec::new(), None)
    ]));
    // 4 (system + task + assistant + tool) is the minimum compactable size
    // under the `len <= 3` floor (VCC would compact it; LLM mode would
    // refuse, which is non-fatal on the threshold path).
    assert!(!super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant("a".to_string(), String::new(), Vec::new(), None),
        AgentMessage::tool(
            "c1".to_string(),
            "bash".to_string(),
            serde_json::json!({}),
            "result".to_string(),
            Vec::new()
        )
    ]));

    // Second compaction (prior summary at index 1): the floor is `len <= 4`
    // (live window starts at index 2, so live_len = len - 2; VCC refuses
    // live_len <= 2, i.e. len <= 4). 2 (system + summary), 3 (+ assistant),
    // and 4 (+ tool) are all too small.
    let summary = AgentMessage::user("[Previous conversation summary]\nold".to_string());
    assert!(super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        summary.clone()
    ]));
    assert!(super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        summary.clone(),
        AgentMessage::assistant("a".to_string(), String::new(), Vec::new(), None)
    ]));
    assert!(super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        summary.clone(),
        AgentMessage::assistant("a".to_string(), String::new(), Vec::new(), None),
        AgentMessage::tool(
            "c1".to_string(),
            "bash".to_string(),
            serde_json::json!({}),
            "result".to_string(),
            Vec::new()
        )
    ]));
    // 5 (system + summary + assistant + tool + assistant) is the minimum
    // compactable size under the `len <= 4` floor.
    assert!(!super::context_too_small_to_compact(&[
        AgentMessage::system("s".to_string()),
        summary,
        AgentMessage::assistant("a".to_string(), String::new(), Vec::new(), None),
        AgentMessage::tool(
            "c1".to_string(),
            "bash".to_string(),
            serde_json::json!({}),
            "result".to_string(),
            Vec::new()
        ),
        AgentMessage::assistant("b".to_string(), String::new(), Vec::new(), None)
    ]));
}

/// Phase 6a regression: a subagent that starts from a small 3-message
/// context (system + task + a prior assistant) and whose first response's
/// usage crosses the threshold must NOT fail. The first response is a tool
/// call, so the context is 5 messages at the threshold check (above the
/// `len <= 3` guard); the child compacts in place and continues to `Done(Ok)`
/// without hitting the step budget. This is the real-world review-subagent
/// shape (large task, small message count) that previously exited with a
/// spurious `Subagent compaction failed`.
#[tokio::test]
async fn subagent_small_context_threshold_does_not_fail() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    // Small child context: system + task + a prior assistant (3 messages).
    // The first response is a tool call whose usage crosses the threshold;
    // the second is the final answer streamed after the in-place compaction.
    let provider = scripted_provider(vec![
        vec![
            sc_tool_call("child-1", "bash", r#"{"command":"echo hi"}"#),
            sc_usage(16384),
        ],
        vec![crate::provider::ChatChunk::Content("Done.".to_string())],
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        vec![
            AgentMessage::system("You are a subagent.".to_string()),
            AgentMessage::assistant(
                "Let me check the logs.".to_string(),
                String::new(),
                Vec::new(),
                None,
            ),
        ],
        "Investigate the build failure.".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(10),
        Some("call-child".to_string()),
    )
    .await;

    let mut saw_compaction = false;
    let mut saw_done_ok = false;
    let mut saw_step_limit = false;
    for _ in 0..64 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::CompactionApplied { .. } => saw_compaction = true,
            AgentEvent::StepLimitReached => saw_step_limit = true,
            AgentEvent::Done(Ok(())) => {
                saw_done_ok = true;
                break;
            }
            AgentEvent::Done(Err(e)) => panic!("child must not fail: {e:?}"),
            _ => {}
        }
    }
    assert!(saw_compaction, "CompactionApplied must be emitted");
    assert!(
        !saw_step_limit,
        "the child must stream the next response, not busy-spin to the step budget"
    );
    assert!(saw_done_ok, "the child must continue to Done(Ok)");
}

// ---------------------------------------------------------------------------
// Mid-stream thinking cutoff (R-1..R-4)
// ---------------------------------------------------------------------------

/// A thinking-only response: `ThinkingStart`, reasoning deltas, `ThinkingEnd`.
fn thinking_chunks(text: &str) -> Vec<crate::provider::ChatChunk> {
    let mut chunks = vec![crate::provider::ChatChunk::Thinking(true)];
    // Chunk the text so the streaming accumulator appends across deltas.
    for piece in text.as_bytes().chunks(4096) {
        chunks.push(crate::provider::ChatChunk::Reasoning(
            String::from_utf8_lossy(piece).to_string(),
        ));
    }
    chunks.push(crate::provider::ChatChunk::Thinking(false));
    chunks
}

/// Run one agent turn with the given provider/config and collect events until
/// `Done`. Returns the events seen.
async fn run_turn_collecting(
    provider: crate::provider::Provider,
    config: crate::config::Config,
) -> Vec<AgentEvent> {
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    let context = vec![
        AgentMessage::system("You are a test agent.".to_string()),
        AgentMessage::user("Do the thing.".to_string()),
    ];

    super::run_agent_with_snapshot_with_provider(
        provider,
        context,
        "Do the thing.".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        RtkState {
            path: None,
            version_ok: false,
        },
        history_guard,
        Some(10),
        None,
    )
    .await;

    let mut events = Vec::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv()).await
    {
        let done = matches!(ev, AgentEvent::Done(_));
        events.push(ev);
        if done {
            break;
        }
    }
    events
}

fn fast_retry_config() -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.retry.base_delay_ms = 1;
    config
}

#[tokio::test]
async fn thinking_over_budget_is_dropped_and_retried() {
    // resp1: thinking-only, ~130k chars ≈ 32.5k tokens > 30k budget → cut off
    // mid-stream, retried. resp2: normal text answer → turn completes.
    let provider = scripted_provider(vec![
        thinking_chunks(&"x".repeat(130_000)),
        vec![crate::provider::ChatChunk::Content("Finally.".to_string())],
    ]);
    let events = run_turn_collecting(provider, fast_retry_config()).await;

    let retries: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::RetryStart { .. }))
        .collect();
    assert_eq!(
        retries.len(),
        1,
        "over-budget thinking must trigger exactly one retry"
    );
    if let Some(AgentEvent::RetryStart { error, .. }) = retries.first() {
        assert!(
            error.contains("Thinking block exceeds budget"),
            "retry message must name the guard: {error}"
        );
    }
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Ok(())))),
        "the turn must complete after the retry"
    );
    // The dropped response must not be in the saved transcript.
    for ev in &events {
        if let AgentEvent::SaveAssistantMessage { content, .. } = ev {
            assert!(
                !content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Thinking { .. })),
                "the over-budget thinking response must not be saved"
            );
        }
    }
}

#[tokio::test]
async fn thinking_overflow_retries_then_fails_cleanly() {
    // AC-3: a provider that always overflows retries up to `max_retries`
    // (RetryStart/RetryEnd events visible) and then ends the turn in Done(Err).
    let mut config = fast_retry_config();
    config.retry.max_retries = 2;
    let provider = scripted_provider(vec![thinking_chunks(&"x".repeat(130_000))]);
    let events = run_turn_collecting(provider, config).await;

    let retries: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::RetryStart { .. }))
        .collect();
    assert_eq!(
        retries.len(),
        2,
        "must retry exactly max_retries times before giving up"
    );
    if let Some(AgentEvent::RetryStart { error, .. }) = retries.first() {
        assert!(
            error.contains("Thinking block exceeds budget"),
            "retry message must name the cutoff: {error}"
        );
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::RetryEnd { success: false, .. })),
        "exhaustion must emit RetryEnd {{ success: false }}"
    );
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Err(_)))),
        "the turn must end in Done(Err) after exhaustion"
    );
}

#[tokio::test]
async fn thinking_under_budget_is_valid() {
    // A thinking-only response under budget is accepted — no retry.
    let provider = scripted_provider(vec![vec![
        crate::provider::ChatChunk::Thinking(true),
        crate::provider::ChatChunk::Reasoning("hmm".to_string()),
        crate::provider::ChatChunk::Thinking(false),
        crate::provider::ChatChunk::Content("Done thinking.".to_string()),
    ]]);
    let events = run_turn_collecting(provider, fast_retry_config()).await;

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RetryStart { .. })),
        "under-budget thinking must not retry"
    );
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Ok(())))),
        "the turn must complete"
    );
}

#[tokio::test]
async fn large_tool_call_payload_does_not_count_toward_budget() {
    // R-2: a large tool-call payload with small thinking never trips the
    // cutoff — only Reasoning deltas count toward the budget.
    let big_args = "y".repeat(200_000);
    let provider = scripted_provider(vec![
        vec![
            crate::provider::ChatChunk::Thinking(true),
            crate::provider::ChatChunk::Reasoning("hmm".to_string()),
            crate::provider::ChatChunk::Thinking(false),
            crate::provider::ChatChunk::ToolCall(crate::provider::ToolCallDelta {
                index: 0,
                id: Some("tc-1".to_string()),
                name: Some("bash".to_string()),
                arguments: Some(format!("{{\"command\":\"echo {big_args}\"}}")),
            }),
        ],
        vec![crate::provider::ChatChunk::Content("Done.".to_string())],
    ]);
    let events = run_turn_collecting(provider, fast_retry_config()).await;

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RetryStart { .. })),
        "large tool-call payloads must never trip the cutoff"
    );
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Ok(())))),
        "the turn must complete"
    );
}

#[tokio::test]
async fn thinking_over_budget_with_tool_calls_is_cut_off() {
    // M-1 (review): the cutoff semantics are deliberately broader than the
    // removed post-hoc guard, which only tripped on thinking-only responses.
    // The mid-stream cutoff fires on ANY response whose reasoning exceeds the
    // budget — including one that also carries a tool call (spec R-1/R-2:
    // "applies to all responses"). This test pins that behavior.
    let provider = scripted_provider(vec![
        vec![
            crate::provider::ChatChunk::Thinking(true),
            crate::provider::ChatChunk::Reasoning("x".repeat(130_000)),
            crate::provider::ChatChunk::Thinking(false),
            sc_tool_call("tc-1", "bash", r#"{"command":"echo hi"}"#),
        ],
        vec![crate::provider::ChatChunk::Content("Done.".to_string())],
    ]);
    let events = run_turn_collecting(provider, fast_retry_config()).await;

    let retries: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::RetryStart { .. }))
        .collect();
    assert_eq!(
        retries.len(),
        1,
        "over-budget thinking must be cut off even when the response carries a tool call"
    );
    if let Some(AgentEvent::RetryStart { error, .. }) = retries.first() {
        assert!(
            error.contains("Thinking block exceeds budget"),
            "retry message must name the cutoff: {error}"
        );
    }
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Ok(())))),
        "the turn must complete after the retry"
    );
}

#[tokio::test]
async fn thinking_cutoff_disabled_when_retries_off() {
    // R-4: with retries disabled (`retry.enabled = false` →
    // `max_stream_retries == 0`) the cutoff is inert — a valid long-thinking
    // response is never turned into a hard failure.
    let mut config = fast_retry_config();
    config.retry.enabled = false;
    let provider = scripted_provider(vec![vec![
        crate::provider::ChatChunk::Thinking(true),
        crate::provider::ChatChunk::Reasoning("x".repeat(130_000)),
        crate::provider::ChatChunk::Thinking(false),
        crate::provider::ChatChunk::Content("Accepted.".to_string()),
    ]]);
    let events = run_turn_collecting(provider, config).await;

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RetryStart { .. })),
        "retries disabled must disable the cutoff"
    );
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Ok(())))),
        "the turn must complete"
    );
}

#[tokio::test]
async fn max_thinking_tokens_zero_disables_guard() {
    // Over-budget thinking is accepted when the guard is disabled (0).
    let mut config = fast_retry_config();
    config.retry.max_thinking_tokens = 0;
    let provider = scripted_provider(vec![vec![
        crate::provider::ChatChunk::Thinking(true),
        crate::provider::ChatChunk::Reasoning("x".repeat(130_000)),
        crate::provider::ChatChunk::Thinking(false),
        crate::provider::ChatChunk::Content("Accepted.".to_string()),
    ]]);
    let events = run_turn_collecting(provider, config).await;

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RetryStart { .. })),
        "max_thinking_tokens: 0 must disable the guard"
    );
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Done(Ok(())))),
        "the turn must complete"
    );
}

// ---------------------------------------------------------------------------
// apply_self_loop_recovery
// ---------------------------------------------------------------------------

use crate::agent::loop_detector::{LoopDetector, LoopKind, LoopReport};
use crate::history_guard::{HistoryGuard, MessageDigest};
use std::sync::{Arc, Mutex};

/// Build a minimal context with a looped tool call for recovery testing.
/// Context: [system, user(task), `assistant(tool_call)`, tool(result), `assistant(tool_call)`]
fn recovery_test_context() -> (Vec<AgentMessage>, Vec<MessageDigest>) {
    let messages = vec![
        AgentMessage::System {
            content: "system".to_string(),
        },
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant_with_blocks(
            vec![ContentBlock::ToolCall {
                tool_call: ToolCall {
                    id: "tc1".to_string(),
                    name: "bash".to_string(),
                    arguments: serde_json::json!({"command": "grep -n foo"}),
                },
            }],
            None,
        ),
        AgentMessage::Tool {
            tool_call_id: "tc1".to_string(),
            tool_name: "bash".to_string(),
            tool_arguments: serde_json::json!({"command": "grep -n foo"}),
            result: "match".to_string(),
            images: vec![],
            has_error: false,
            cancelled: false,
            rtk_original: None,
        },
        AgentMessage::assistant_with_blocks(
            vec![ContentBlock::ToolCall {
                tool_call: ToolCall {
                    id: "tc2".to_string(),
                    name: "bash".to_string(),
                    arguments: serde_json::json!({"command": "grep -n foo"}),
                },
            }],
            None,
        ),
    ];
    let digests: Vec<MessageDigest> = messages
        .iter()
        .map(crate::history_guard::message_digest)
        .collect();
    (messages, digests)
}

fn recovery_test_report() -> LoopReport {
    LoopReport {
        kind: LoopKind::ToolCall,
        tool_name: "bash".to_string(),
        canonical_args: crate::agent::canonical_args(
            &serde_json::json!({"command": "grep -n foo"}),
        ),
        args_preview: "grep -n foo".to_string(),
        count: 8,
        removed: None,
        window_start: None,
    }
}

#[test]
fn apply_self_loop_recovery_truncates_and_returns_removed() {
    let (mut context, mut digests) = recovery_test_context();
    let guard = Arc::new(Mutex::new(HistoryGuard::new()));
    let mut detector = LoopDetector::new(20, 8);
    let report = recovery_test_report();

    let removed = super::apply_self_loop_recovery(
        &mut context,
        &mut digests,
        &guard,
        &mut detector,
        &report,
        1,
        3,
    );

    // Cut at index 2 (the first assistant message with the looped call).
    // Original length was 5; after truncation: 2 (system, user) + 1 (prompt) = 3.
    // Removed = 5 - 2 = 3 (assistant + tool + assistant).
    assert_eq!(removed, 3);
    assert_eq!(context.len(), 3); // 2 kept + 1 recovery prompt
    assert_eq!(digests.len(), 3);
    // Last message is the recovery prompt (user).
    assert!(
        matches!(&context[2], AgentMessage::User { content, .. } if content.contains("loop recovery"))
    );
}

#[test]
fn apply_self_loop_recovery_resets_guard_and_detector() {
    let (mut context, mut digests) = recovery_test_context();
    let guard = Arc::new(Mutex::new(HistoryGuard::new()));
    let mut detector = LoopDetector::new(20, 8);
    let report = recovery_test_report();

    // Pre-load the guard with the original digests (simulating a prior request).
    guard.lock().unwrap().check_and_update(&digests);

    super::apply_self_loop_recovery(
        &mut context,
        &mut digests,
        &guard,
        &mut detector,
        &report,
        1,
        3,
    );

    // After reset, check_and_update with the new digests must not violate.
    let violation = guard.lock().unwrap().check_and_update(&digests);
    assert!(
        violation.is_none(),
        "guard must not report drift after reset"
    );

    // Detector window must be empty.
    assert!(
        detector.detect().is_none(),
        "detector must be reset after recovery"
    );
}

#[test]
fn apply_self_loop_recovery_no_cut_still_resets_and_appends() {
    // Context with no matching tool call — cut_index will be None.
    let messages = vec![
        AgentMessage::System {
            content: "system".to_string(),
        },
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant_with_blocks(
            vec![ContentBlock::ToolCall {
                tool_call: ToolCall {
                    id: "tc1".to_string(),
                    name: "read".to_string(),
                    arguments: serde_json::json!({"path": "src/main.rs"}),
                },
            }],
            None,
        ),
    ];
    let mut digests: Vec<MessageDigest> = messages
        .iter()
        .map(crate::history_guard::message_digest)
        .collect();
    let mut context = messages;
    let guard = Arc::new(Mutex::new(HistoryGuard::new()));
    let mut detector = LoopDetector::new(20, 8);
    let report = recovery_test_report(); // bash/grep — won't match read/path

    let removed = super::apply_self_loop_recovery(
        &mut context,
        &mut digests,
        &guard,
        &mut detector,
        &report,
        1,
        3,
    );

    // No cut: removed = 0, but prompt is still appended.
    assert_eq!(removed, 0);
    assert_eq!(context.len(), 4); // original 3 + 1 prompt
    assert!(
        matches!(&context[3], AgentMessage::User { content, .. } if content.contains("loop recovery"))
    );
    assert!(detector.detect().is_none());
}

/// M-4 (AC-3): the retry backoff sleep is abortable — a cancellation landing
/// mid-sleep ends the turn immediately (Done(UserCancelled)) instead of after
/// the full delay.
#[tokio::test]
async fn handle_retry_sleep_is_abortable() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<AgentEvent>(8);
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

    // Flip the cancel signal 50 ms into a 60 s backoff.
    let cancel_tx2 = cancel_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = cancel_tx2.send(true);
    });

    let start = std::time::Instant::now();
    let result = super::handle_retry(
        &tx,
        &cancel_rx,
        &mut 1,
        3,
        1,
        "test error",
        Some(std::time::Duration::from_secs(60)),
    )
    .await;
    let elapsed = start.elapsed();

    assert!(!result, "cancellation must break the retry loop");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "cancel must interrupt the 60s sleep, took {elapsed:?}"
    );

    // The turn must end with a UserCancelled Done event.
    let mut saw_cancel = false;
    while let Ok(ev) = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
    {
        if let Some(AgentEvent::Done(Err(crate::tui::AbortReason::UserCancelled))) = ev {
            saw_cancel = true;
            break;
        }
    }
    assert!(
        saw_cancel,
        "expected Done(UserCancelled) after mid-sleep cancel"
    );
}

// ---------------------------------------------------------------------------
// Thinking-loop detection wiring (agent loop)
// ---------------------------------------------------------------------------

/// One scripted response: a thinking block followed by a `bash` tool call.
/// The thinking text varies slightly per call (em-dash/backtick variants) so
/// only the fuzzy detector can catch the spiral — the exact-match tool-call
/// detector cannot (the commands differ).
fn sc_spiral_response(id: &str, n: usize, thought: &str) -> Vec<crate::provider::ChatChunk> {
    // Variants must stay ≥ DEFAULT_THINKING_SIMILARITY (0.95) similar to the
    // base thought: appending a single token to the 13-token base gives
    // 13/14 ≈ 0.929 — below the threshold. Appending two tokens gives
    // 13/15 ≈ 0.867 — worse. The only way to stay ≥ 0.95 is to keep the
    // token set nearly identical: append one token that is ALREADY in the
    // base set (no new tokens → Jaccard 1.0), or use a longer base. Here we
    // append a repeated token ("the") which is already present.
    let variant = match n {
        0 => thought.to_string(),
        1 => format!("{thought} the"),
        _ => format!("{thought} the the"),
    };
    vec![
        crate::provider::ChatChunk::Thinking(true),
        crate::provider::ChatChunk::Reasoning(variant),
        crate::provider::ChatChunk::Thinking(false),
        sc_tool_call(id, "bash", &format!(r#"{{"command":"echo check {n}"}}"#)),
    ]
}

/// A context with one prior assistant/tool pair so tool execution has a
/// clean boundary (system=0, user=1, assistant=2, tool=3).
fn spiral_test_context() -> Vec<AgentMessage> {
    vec![
        AgentMessage::System {
            content: "system".to_string(),
        },
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant(
            "Let me look.".to_string(),
            String::new(),
            vec![ToolCall {
                id: "prior".to_string(),
                name: "bash".to_string(),
                arguments: serde_json::json!({"command": "ls"}),
            }],
            None,
        ),
        AgentMessage::tool(
            "prior".to_string(),
            "bash".to_string(),
            serde_json::json!({"command": "ls"}),
            "file.txt".to_string(),
            vec![],
        ),
    ]
}

/// R-1/R-2: a synthetic thinking spiral (the sample session's pattern —
/// near-identical reasoning + textually varied tool calls) must emit
/// `LoopDetected { kind: Thinking }` and STOP before the tripping response's
/// tool calls execute.
#[tokio::test]
async fn thinking_spiral_parent_trip_emits_loop_detected() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let mut config = Config::default();
    // Tight window/threshold so the spiral trips within a few responses.
    config.loop_detection.thinking_window = 4;
    config.loop_detection.thinking_threshold = 3;
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    let thought = "I need to verify a few more details before I can finalize the implementation";
    // The last script repeats: the spiral never resolves on its own.
    let provider = scripted_provider(vec![
        sc_spiral_response("sp-1", 0, thought),
        sc_spiral_response("sp-2", 1, thought),
        sc_spiral_response("sp-3", 2, thought),
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        spiral_test_context(),
        "task".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(50),
        None,
    )
    .await;

    let mut saw_loop_detected = false;
    let mut tool_results_after_trip = 0u32;
    // The parent trip path returns without sending Done; the channel closes
    // when the agent task ends. Drain until close.
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv()).await
    {
        match &ev {
            AgentEvent::LoopDetected { report } => {
                assert_eq!(report.kind, LoopKind::Thinking, "must be a thinking loop");
                assert_eq!(report.tool_name, "thinking");
                saw_loop_detected = true;
            }
            AgentEvent::SaveToolResult { .. } if saw_loop_detected => {
                tool_results_after_trip += 1;
            }
            _ => {}
        }
    }
    assert!(saw_loop_detected, "spiral must emit LoopDetected");
    assert_eq!(
        tool_results_after_trip, 0,
        "the tripping response's tool calls must not execute"
    );
}

/// R-2 (subagent branch): a tripping response triggers in-place self-recovery
/// (cut + prompt + continue), not a turn end — the child keeps running and
/// eventually finishes with `Done(Ok)`.
#[tokio::test]
async fn thinking_spiral_subagent_self_recovers_and_continues() {
    use crate::config::Config;
    use crate::tools::ToolRegistry;
    use crate::tools::rtk::RtkState;
    use std::sync::{Arc, Mutex};
    use tokio::sync::{mpsc, watch};

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let mut config = Config::default();
    config.loop_detection.thinking_window = 4;
    config.loop_detection.thinking_threshold = 3;
    let rtk_state = RtkState {
        path: None,
        version_ok: false,
    };
    let tool_registry = ToolRegistry::new();
    let hook_registry = crate::hooks::HookRegistry::new();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let _ = cancel_tx;
    let history_guard = Arc::new(Mutex::new(crate::history_guard::HistoryGuard::new()));

    let thought = "I need to verify a few more details before I can finalize the implementation";
    // Scripts 1-3 spiral; the last script (repeated) is the final answer.
    let provider = scripted_provider(vec![
        sc_spiral_response("sp-1", 0, thought),
        sc_spiral_response("sp-2", 1, thought),
        sc_spiral_response("sp-3", 2, thought),
        vec![crate::provider::ChatChunk::Content(
            "Done investigating.".to_string(),
        )],
    ]);

    super::run_agent_with_snapshot_with_provider(
        provider,
        spiral_test_context(),
        "task".to_string(),
        config,
        PathBuf::from("."),
        tool_registry,
        hook_registry,
        Vec::new(),
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        Some(50),
        Some("call-child".to_string()),
    )
    .await;

    let mut saw_loop_detected = false;
    let mut saw_removed = None;
    let mut saw_done_ok = false;
    for _ in 0..128 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::LoopDetected { report } => {
                assert_eq!(report.kind, LoopKind::Thinking);
                saw_loop_detected = true;
                saw_removed = report.removed;
            }
            AgentEvent::Done(Ok(())) => {
                saw_done_ok = true;
                break;
            }
            AgentEvent::Done(Err(e)) => panic!("child must not fail: {e:?}"),
            _ => {}
        }
    }
    assert!(saw_loop_detected, "subagent spiral must emit LoopDetected");
    assert!(
        saw_removed.is_some_and(|r| r > 0),
        "self-recovery must report removed > 0, got {saw_removed:?}"
    );
    assert!(
        saw_done_ok,
        "subagent must continue to Done(Ok) after recovery"
    );
}

/// `apply_self_thinking_loop_recovery` cuts at the first fuzzy-matching
/// assistant message, resets guard + detector, and appends the prompt.
#[test]
fn apply_self_thinking_loop_recovery_cuts_and_appends_prompt() {
    use std::sync::{Arc, Mutex};

    let messages = vec![
        AgentMessage::System {
            content: "system".to_string(),
        },
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant(
            String::new(),
            "Distinct earlier thought about the layout module".to_string(),
            Vec::new(),
            None,
        ),
        AgentMessage::assistant(
            String::new(),
            "I need to verify a few more details — before I can finalize the implementation!"
                .to_string(),
            Vec::new(),
            None,
        ),
        AgentMessage::assistant(
            String::new(),
            "I need to verify a few more details before I can finalize the implementation"
                .to_string(),
            Vec::new(),
            None,
        ),
    ];
    let mut context = messages.clone();
    let mut digests: Vec<MessageDigest> = messages
        .iter()
        .map(crate::history_guard::message_digest)
        .collect();
    let guard = Arc::new(Mutex::new(HistoryGuard::new()));
    guard.lock().unwrap().check_and_update(&digests);
    let mut detector = crate::agent::loop_detector::ThinkingLoopDetector::new(
        4,
        3,
        crate::agent::DEFAULT_THINKING_SIMILARITY,
    );
    let report = LoopReport {
        kind: LoopKind::Thinking,
        tool_name: "thinking".to_string(),
        canonical_args:
            "I need to verify a few more details before I can finalize the implementation"
                .to_string(),
        args_preview: "I need to verify a few more details".to_string(),
        count: 3,
        removed: None,
        window_start: None,
    };

    let removed = super::apply_self_thinking_loop_recovery(super::ThinkingRecoveryArgs {
        context: &mut context,
        digests: &mut digests,
        history_guard: &guard,
        detector: &mut detector,
        report: &report,
        thinking_window: 4,
        thinking_similarity: crate::agent::DEFAULT_THINKING_SIMILARITY,
        recovery: 1,
        max_recoveries: 3,
    });

    // Cut at index 3 (the first fuzzy variant): 5 - 3 = 2 removed, then the
    // prompt is appended → len 4.
    assert_eq!(removed, 2);
    assert_eq!(context.len(), 4);
    assert_eq!(digests.len(), 4);
    assert!(
        matches!(&context[3], AgentMessage::User { content, .. } if content.contains("loop recovery"))
    );
}

/// `find_context_thinking_cut_index` anchors at the first fuzzy match and
/// returns `None` when nothing matches.
#[test]
fn find_context_thinking_cut_index_anchors_and_misses() {
    let context = vec![
        AgentMessage::System {
            content: "system".to_string(),
        },
        AgentMessage::user("task".to_string()),
        AgentMessage::assistant(
            String::new(),
            "Unrelated thought about token tracking".to_string(),
            Vec::new(),
            None,
        ),
        AgentMessage::assistant(
            String::new(),
            "I need to verify a few more details — before I can finalize the implementation!"
                .to_string(),
            Vec::new(),
            None,
        ),
    ];
    let idx = super::find_context_thinking_cut_index(
        &context,
        "I need to verify a few more details before I can finalize the implementation",
        4,
        crate::agent::DEFAULT_THINKING_SIMILARITY,
    );
    assert_eq!(idx, Some(3));

    let miss = super::find_context_thinking_cut_index(
        &context,
        "completely different subject matter entirely",
        4,
        crate::agent::DEFAULT_THINKING_SIMILARITY,
    );
    assert_eq!(miss, None);
}

/// M-3: when the fuzzy anchor lands right after an assistant message
/// carrying tool calls, the cut must extend backward over it so the tool
/// call is not orphaned (its results would be truncated away).
#[test]
fn apply_self_thinking_loop_recovery_extends_cut_over_tool_call() {
    use std::sync::{Arc, Mutex};

    let tool_call = crate::session::ToolCall {
        id: "call_1".to_string(),
        name: "bash".to_string(),
        arguments: serde_json::json!({}),
    };
    let messages = vec![
        AgentMessage::System {
            content: "system".to_string(),
        },
        AgentMessage::user("task".to_string()),
        // Assistant carrying a tool call — its result follows at index 3.
        AgentMessage::assistant(String::new(), String::new(), vec![tool_call], None),
        AgentMessage::tool(
            "call_1".to_string(),
            "bash".to_string(),
            serde_json::json!({}),
            "output".to_string(),
            Vec::new(),
        ),
        // The loop's first fuzzy variant.
        AgentMessage::assistant(
            String::new(),
            "I need to verify a few more details — before I can finalize the implementation!"
                .to_string(),
            Vec::new(),
            None,
        ),
        AgentMessage::assistant(
            String::new(),
            "I need to verify a few more details before I can finalize the implementation"
                .to_string(),
            Vec::new(),
            None,
        ),
    ];
    let mut context = messages.clone();
    let mut digests: Vec<MessageDigest> = messages
        .iter()
        .map(crate::history_guard::message_digest)
        .collect();
    let guard = Arc::new(Mutex::new(HistoryGuard::new()));
    guard.lock().unwrap().check_and_update(&digests);
    let mut detector = crate::agent::loop_detector::ThinkingLoopDetector::new(
        4,
        3,
        crate::agent::DEFAULT_THINKING_SIMILARITY,
    );
    let report = LoopReport {
        kind: LoopKind::Thinking,
        tool_name: "thinking".to_string(),
        canonical_args:
            "I need to verify a few more details before I can finalize the implementation"
                .to_string(),
        args_preview: "I need to verify a few more details".to_string(),
        count: 2,
        removed: None,
        window_start: None,
    };

    // Cut lands at index 4; the backward walk steps over the tool result
    // (idx 3) and the assistant tool call (idx 2) so the pair is removed
    // together — no orphaned tool call (6 - 2 = 4 removed, + prompt → len 3).
    let removed = super::apply_self_thinking_loop_recovery(super::ThinkingRecoveryArgs {
        context: &mut context,
        digests: &mut digests,
        history_guard: &guard,
        detector: &mut detector,
        report: &report,
        thinking_window: 4,
        thinking_similarity: crate::agent::DEFAULT_THINKING_SIMILARITY,
        recovery: 1,
        max_recoveries: 3,
    });

    assert_eq!(removed, 4);
    assert_eq!(context.len(), 3);
    // No orphaned tool call: the remaining context must not contain any
    // assistant message with tool calls whose results are gone.
    assert!(
        !context.iter().any(|m| matches!(
            m,
            AgentMessage::Assistant { content, .. }
                if content.iter().any(|b| matches!(b, crate::session::ContentBlock::ToolCall { .. }))
        )),
        "the tool-call assistant message must have been cut too"
    );
}
