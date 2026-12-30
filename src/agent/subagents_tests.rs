// Tests for src/agent/subagents.rs

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{mpsc, watch};

use super::subagents::{
    AgentTool, BUILT_IN_SUBAGENTS, SubagentOutcome, build_filtered_registry, final_text,
    find_subagent, spawn_subagent,
};
use crate::config::Config;
use crate::provider::{
    ChatChunk, ChatRequest, CompletionResponse, Provider, ProviderError, ProviderTrait,
    ToolCallDelta,
};
use crate::session::{ContentBlock, ToolCall};
use crate::tools::{ToolDefinition, ToolHandler, ToolRegistry};
use crate::tui::AgentEvent;

// ---------------------------------------------------------------------------
// Definitions
// ---------------------------------------------------------------------------

#[test]
fn built_ins_have_expected_names() {
    let names: Vec<&str> = BUILT_IN_SUBAGENTS.iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["review", "research"]);
}

#[test]
fn built_ins_have_non_empty_prompts_and_toolsets() {
    for s in BUILT_IN_SUBAGENTS {
        assert!(
            !s.system_prompt.trim().is_empty(),
            "{}: empty prompt",
            s.name
        );
        assert!(!s.toolset.is_empty(), "{}: empty toolset", s.name);
        assert!(
            !s.description.trim().is_empty(),
            "{}: empty description",
            s.name
        );
    }
}

#[test]
fn toolsets_match_design() {
    let research = find_subagent("research").unwrap();
    assert_eq!(research.toolset, ["read", "bash", "grep", "find", "ls"]);
    let review = find_subagent("review").unwrap();
    assert_eq!(
        review.toolset,
        [
            "read",
            "bash",
            "write",
            "edit",
            "activate_skill",
            "grep",
            "find",
            "ls"
        ]
    );
}

#[test]
fn research_prompt_covers_design_sources() {
    let research = find_subagent("research").unwrap();
    let prompt = research.system_prompt.to_lowercase();
    // The design's language-agnostic sources: registry caches and
    // decompilation of binary artifacts, plus the read-only constraint.
    assert!(
        prompt.contains("registry"),
        "must mention package registry caches"
    );
    assert!(
        prompt.contains("decompil"),
        "must mention decompiling binaries"
    );
    assert!(
        prompt.contains("read-only"),
        "must state the read-only constraint"
    );
    assert!(prompt.contains("version"), "must pin claims to versions");
}

#[test]
fn review_prompt_defers_report_path_to_task() {
    let review = find_subagent("review").unwrap();
    let prompt = review.system_prompt.to_lowercase();
    // The report path comes from the task, not a hardcoded directory: the
    // Review Gate names it so reports can live with their plan.
    assert!(
        prompt.contains("the report file the task names"),
        "must defer the report path to the task"
    );
    assert!(
        !prompt.contains("only to the report file in `docs/reviews/`"),
        "must not restrict writes to docs/reviews/ only"
    );
    // The pointer write must stay permitted: the review skill writes and clears
    // `docs/reviews/.active_report` in every mode, and a prompt that forbids it
    // would silently cost the PreCompact re-emission.
    assert!(
        prompt.contains(".active_report"),
        "must permit the .active_report pointer write the skill requires"
    );
    // The default is still stated, so a task that names no path is well-defined.
    assert!(
        prompt.contains("docs/reviews/"),
        "must state the default location"
    );
    assert!(
        prompt.contains("never modify source"),
        "must keep the read-only-source rule"
    );

    // The `agent` tool definition points the caller at the same convention.
    let (_, description, _) = AgentTool.definition();
    let description = description.to_lowercase();
    assert!(
        description.contains("the path the task names"),
        "tool description must defer the path to the task: {description}"
    );
    assert!(
        description.contains("docs/reviews/"),
        "tool description must state the default location: {description}"
    );
}

#[test]
fn depth_limit_agent_absent_from_all_toolsets() {
    // A subagent structurally cannot spawn a subagent.
    for s in BUILT_IN_SUBAGENTS {
        assert!(
            !s.toolset.contains(&"agent"),
            "{}: must not include the agent tool",
            s.name
        );
    }
}

#[test]
fn find_subagent_unknown_returns_none() {
    assert!(find_subagent("nope").is_none());
    assert!(find_subagent("").is_none());
}

// ---------------------------------------------------------------------------
// Filtered registry
// ---------------------------------------------------------------------------

#[test]
fn filtered_registry_contains_only_allowed_tools() {
    let full = ToolRegistry::new();
    let research = find_subagent("research").unwrap();
    let reg = build_filtered_registry(&full, research);
    let names: Vec<&str> = reg.definitions.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, vec!["read", "bash", "grep", "find", "ls"]);
    assert!(reg.tools.contains_key("read"));
    assert!(reg.tools.contains_key("bash"));
    assert!(!reg.tools.contains_key("write"));
    assert!(!reg.tools.contains_key("agent"));
}

#[test]
fn filtered_registry_review_exposes_skill_activation() {
    let full = ToolRegistry::new();
    let review = find_subagent("review").unwrap();
    let reg = build_filtered_registry(&full, review);
    assert!(reg.tools.contains_key("activate_skill"));
    assert!(reg.tools.contains_key("write"));
    assert!(reg.tools.contains_key("edit"));
    assert_eq!(reg.definitions.len(), 8);
}

#[test]
fn filtered_registry_skips_unknown_tool_names() {
    let full = ToolRegistry::new();
    // A toolset name that is not registered must be skipped, not an error.
    let subagent = crate::agent::subagents::Subagent {
        name: "custom",
        description: "test",
        toolset: &["read", "no-such-tool"],
        system_prompt: "test prompt",
    };
    let reg = build_filtered_registry(&full, &subagent);
    assert_eq!(reg.definitions.len(), 1);
    assert!(reg.tools.contains_key("read"));
}

// ---------------------------------------------------------------------------
// AgentTool definition
// ---------------------------------------------------------------------------

#[test]
fn agent_tool_definition_shape() {
    let (name, description, schema) = AgentTool.definition();
    assert_eq!(name, "agent");
    assert!(description.contains("review"));
    assert!(description.contains("research"));

    let required: Vec<String> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(required, vec!["agent", "task"]);

    let enum_values: Vec<&str> = schema["properties"]["agent"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(enum_values, vec!["review", "research"]);
}

#[tokio::test]
async fn agent_tool_execute_is_never_run() {
    let cancel = crate::tools::CancelGuard::new();
    let result = AgentTool
        .execute(
            serde_json::json!({}),
            std::path::Path::new("."),
            None,
            &cancel,
        )
        .await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("intercepted"));
}

#[test]
fn agent_tool_registered_in_default_registry() {
    let reg = ToolRegistry::new();
    assert!(reg.tools.contains_key("agent"));
    assert!(reg.definitions.iter().any(|d| d.name == "agent"));
}

// ---------------------------------------------------------------------------
// final_text
// ---------------------------------------------------------------------------

#[test]
fn final_text_joins_text_blocks() {
    let blocks = vec![
        ContentBlock::Text {
            text: "hello ".to_string(),
        },
        ContentBlock::Thinking {
            thinking: "hidden".to_string(),
        },
        ContentBlock::Text {
            text: "world".to_string(),
        },
    ];
    assert_eq!(final_text(&blocks).as_deref(), Some("hello world"));
}

#[test]
fn final_text_none_without_text_blocks() {
    let blocks = vec![ContentBlock::Thinking {
        thinking: "only thinking".to_string(),
    }];
    assert_eq!(final_text(&blocks), None);
    assert_eq!(final_text(&[]), None);
    let whitespace = vec![ContentBlock::Text {
        text: "   ".to_string(),
    }];
    assert_eq!(final_text(&whitespace), None);
}

// ---------------------------------------------------------------------------
// spawn_subagent plumbing
// ---------------------------------------------------------------------------

/// A config whose provider build succeeds but whose stream fails fast
/// (connection refused, retries disabled) — the child exits with
/// `Done(Err)` without sleeping.
fn fast_fail_config() -> Config {
    let mut config = Config::default();
    config.retry.enabled = false;
    config
}

/// A provider that streams a scripted sequence of responses, one per
/// request (the last script repeats). Lets the child agent loop run
/// deterministically without a real model endpoint.
struct ScriptedProvider {
    scripts: Arc<std::sync::Mutex<Vec<Vec<ChatChunk>>>>,
}

impl ScriptedProvider {
    fn new(scripts: Vec<Vec<ChatChunk>>) -> Self {
        Self {
            scripts: Arc::new(std::sync::Mutex::new(scripts)),
        }
    }
}

#[async_trait]
impl ProviderTrait for ScriptedProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(ScriptedProvider {
            scripts: Arc::clone(&self.scripts),
        })
    }
    async fn stream_chat(
        &self,
        _req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        _cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        let script = {
            let mut scripts = self.scripts.lock().expect("scripts lock poisoned");
            if scripts.len() > 1 {
                scripts.remove(0)
            } else {
                scripts.first().cloned().unwrap_or_default()
            }
        };
        for chunk in script {
            tx.send(chunk)
                .await
                .map_err(|_e| ProviderError::IncompleteStream {
                    detail: "channel closed".into(),
                })?;
        }
        Ok(())
    }
    async fn complete(&self, _req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        Ok(CompletionResponse {
            content: String::new(),
            usage: None,
        })
    }
    async fn ping(&self, _model: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn list_models(&self) -> Result<Vec<crate::provider::DiscoveredModel>, ProviderError> {
        Ok(Vec::new())
    }
}

/// One tool-call response: a single delta carrying the full id/name/args.
fn tool_call_chunks(id: &str, name: &str, args: &str) -> Vec<ChatChunk> {
    vec![ChatChunk::ToolCall(ToolCallDelta {
        index: 0,
        id: Some(id.to_string()),
        name: Some(name.to_string()),
        arguments: Some(args.to_string()),
    })]
}

fn text_chunks(text: &str) -> Vec<ChatChunk> {
    vec![ChatChunk::Content(text.to_string())]
}

fn provider(scripts: Vec<Vec<ChatChunk>>) -> Provider {
    Provider::from_trait(Box::new(ScriptedProvider::new(scripts)))
}

/// A provider that fails its first `failures` requests with a retryable HTTP
/// 400 carrying a transient body, then streams the given script.
struct FailThenScriptProvider {
    remaining_failures: Arc<std::sync::atomic::AtomicU32>,
    scripts: Arc<std::sync::Mutex<Vec<Vec<ChatChunk>>>>,
}

#[async_trait]
impl ProviderTrait for FailThenScriptProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(FailThenScriptProvider {
            // Share the counter: `stream_response_from_messages` clones the
            // provider per stream attempt, and a copied counter would reset
            // the failure budget on every retry.
            remaining_failures: Arc::clone(&self.remaining_failures),
            scripts: Arc::clone(&self.scripts),
        })
    }
    async fn stream_chat(
        &self,
        _req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        _cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        let mut n = self
            .remaining_failures
            .load(std::sync::atomic::Ordering::SeqCst);
        loop {
            if n == 0 {
                break;
            }
            match self.remaining_failures.compare_exchange_weak(
                n,
                n - 1,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            ) {
                Ok(_) => {
                    return Err(ProviderError::Http {
                        status: 400,
                        body: "Resource temporarily unavailable (os error 11)".to_string(),
                        retry_after: None,
                    });
                }
                Err(current) => n = current,
            }
        }
        let script = {
            let mut scripts = self.scripts.lock().expect("scripts lock poisoned");
            if scripts.len() > 1 {
                scripts.remove(0)
            } else {
                scripts.first().cloned().unwrap_or_default()
            }
        };
        for chunk in script {
            tx.send(chunk)
                .await
                .map_err(|_e| ProviderError::IncompleteStream {
                    detail: "channel closed".into(),
                })?;
        }
        Ok(())
    }
    async fn complete(&self, _req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        Ok(CompletionResponse {
            content: String::new(),
            usage: None,
        })
    }
    async fn ping(&self, _model: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn list_models(&self) -> Result<Vec<crate::provider::DiscoveredModel>, ProviderError> {
        Ok(Vec::new())
    }
}

fn fail_then_provider(failures: u32, scripts: Vec<Vec<ChatChunk>>) -> Provider {
    Provider::from_trait(Box::new(FailThenScriptProvider {
        remaining_failures: Arc::new(std::sync::atomic::AtomicU32::new(failures)),
        scripts: Arc::new(std::sync::Mutex::new(scripts)),
    }))
}

/// Owned locals that a `ToolCallCtx` borrows; kept alive for the test's
/// duration by the returned struct.
struct CtxLocals {
    rtk_state: crate::tools::rtk::RtkState,
    tool_registry: ToolRegistry,
    hook_registry: crate::hooks::HookRegistry,
    skills: Vec<crate::skills::Skill>,
    cancel_rx: watch::Receiver<bool>,
    response: super::AgentResponse,
    active_skills: Vec<String>,
}

/// Build a `ToolCallCtx` for `execute_agent_tool` tests: the parent response
/// is a single `agent` tool call. The caller owns `context` and `digests`
/// (the ctx borrows them), so the live-context assertions can inspect them
/// after the call. Keep `locals` alive until the ctx is done.
fn agent_tool_ctx<'a>(
    tx: &'a mpsc::Sender<AgentEvent>,
    config: &'a Config,
    tool_call: &ToolCall,
    context: &'a mut Vec<crate::session::AgentMessage>,
    digests: &'a mut Vec<crate::history_guard::MessageDigest>,
    locals: &'a mut CtxLocals,
) -> super::ToolCallCtx<'a> {
    let cwd = std::path::Path::new(".");
    let response = super::AgentResponse {
        content: vec![ContentBlock::ToolCall {
            tool_call: tool_call.clone(),
        }],
        usage: None,
    };
    locals.response = response;
    super::ToolCallCtx {
        tx,
        config,
        cwd,
        rtk_state: &locals.rtk_state,
        tool_registry: &locals.tool_registry,
        hook_registry: &mut locals.hook_registry,
        cancel_rx: &locals.cancel_rx,
        skills: &locals.skills,
        response: &locals.response,
        current_context: context,
        context_digests: digests,
        active_skills: &mut locals.active_skills,
        first_tool_call: true,
    }
}

fn ctx_locals() -> CtxLocals {
    CtxLocals {
        rtk_state: crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        tool_registry: ToolRegistry::new(),
        hook_registry: crate::hooks::HookRegistry::new(),
        skills: Vec::new(),
        cancel_rx: watch::channel(false).1,
        response: super::AgentResponse {
            content: Vec::new(),
            usage: None,
        },
        active_skills: Vec::new(),
    }
}

fn agent_tool_call(agent: &str, task: &str) -> ToolCall {
    ToolCall {
        id: "call-agent-1".to_string(),
        name: "agent".to_string(),
        arguments: serde_json::json!({ "agent": agent, "task": task }),
    }
}

// ---------------------------------------------------------------------------
// execute_agent_tool (parent-side interception)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agent_tool_unknown_agent_returns_error_result() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let tc = agent_tool_call("nope", "do something");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    let outcome = super::execute_agent_tool(&mut ctx, &tc).await;
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    // No ToolCallStart/Done for the invalid call — only the persisted pair.
    let mut saw_save_assistant = false;
    let mut saw_tool_result = false;
    for _ in 0..4 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::SaveAssistantMessage { content, .. } => {
                saw_save_assistant = true;
                assert!(content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolCall { tool_call } if tool_call.name == "agent")));
            }
            AgentEvent::SaveToolResult { result, .. } => {
                saw_tool_result = true;
                assert!(result.contains("unknown agent 'nope'"));
                assert!(result.contains("research"));
            }
            AgentEvent::ToolCallStart { .. } | AgentEvent::ToolCallDone { .. } => {
                panic!("no card events for an invalid agent call")
            }
            _ => {}
        }
        if saw_save_assistant && saw_tool_result {
            break;
        }
    }
    assert!(saw_save_assistant);
    assert!(saw_tool_result);
}

#[tokio::test]
async fn agent_tool_empty_task_returns_error_result() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let tc = agent_tool_call("research", "   ");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    let outcome = super::execute_agent_tool(&mut ctx, &tc).await;
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    let mut saw_tool_result = false;
    for _ in 0..4 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        if let AgentEvent::SaveToolResult { result, .. } = &ev {
            saw_tool_result = true;
            assert!(result.contains("task is required"));
        }
        if saw_tool_result {
            break;
        }
    }
    assert!(saw_tool_result);
}

// ---------------------------------------------------------------------------
// End-to-end: parent intercepts `agent`, child streams live, result returns
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subagent_end_to_end_tool_call_then_answer() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let tc = agent_tool_call("research", "run the command");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    // Child: one bash tool call, then the final answer.
    let child = provider(vec![
        tool_call_chunks("child-1", "bash", r#"{"command":"echo hi"}"#),
        text_chunks("The command printed hi."),
    ]);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::execute_agent_tool_with_provider(&mut ctx, &tc, Some(child)),
    )
    .await
    .expect("execute_agent_tool timed out");
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    // Collect the event stream until the subagent card is finalized.
    let mut saw_start = false;
    let mut saw_child_tool_start = false;
    let mut saw_child_tool_done = false;
    let mut saw_wrapped_save = 0;
    let mut done_result = String::new();
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::ToolCallStart { tool_name, .. } if tool_name == "agent" => {
                saw_start = true;
            }
            AgentEvent::Subagent { id, inner } => {
                assert_eq!(id, "call-agent-1");
                match &**inner {
                    AgentEvent::ToolCallStart { tool_name, .. } => {
                        assert_eq!(tool_name, "bash");
                        saw_child_tool_start = true;
                    }
                    AgentEvent::ToolCallDone {
                        result, has_error, ..
                    } => {
                        assert!(!has_error);
                        assert!(result.contains("hi"), "child bash output: {result}");
                        saw_child_tool_done = true;
                    }
                    AgentEvent::SaveAssistantMessage { .. } | AgentEvent::SaveToolResult { .. } => {
                        saw_wrapped_save += 1;
                    }
                    _ => {}
                }
            }
            AgentEvent::ToolCallDone {
                result,
                has_error,
                cancelled,
                ..
            } => {
                assert!(!has_error);
                assert!(!cancelled);
                done_result = result.clone();
            }
            _ => {}
        }
        if !done_result.is_empty() {
            break;
        }
    }
    assert!(saw_start, "parent ToolCallStart(agent) missing");
    assert!(saw_child_tool_start, "child bash ToolCallStart missing");
    assert!(saw_child_tool_done, "child bash ToolCallDone missing");
    assert!(
        saw_wrapped_save >= 3,
        "expected child transcript saves, got {saw_wrapped_save}"
    );
    assert_eq!(done_result, "The command printed hi.");

    // The parent's live context got the canonical assistant+tool pair.
    assert_eq!(context.len(), 2);
    assert!(matches!(
        &context[1],
        crate::session::AgentMessage::Tool { result, .. } if result == "The command printed hi."
    ));
}

#[tokio::test]
async fn subagent_step_limit_returns_partial_answer() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();

    // Child always tool-calls (bash); the step budget of 2 stops it.
    let child = provider(vec![tool_call_chunks(
        "child-1",
        "bash",
        r#"{"command":"echo spin"}"#,
    )]);
    let research = find_subagent("research").unwrap();
    let handle = spawn_subagent(
        research,
        "loop forever",
        config.clone(),
        PathBuf::from("."),
        &ToolRegistry::new(),
        Vec::new(),
        tx.clone(),
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-limit".to_string(),
        Some(2),
        Some(child),
    );

    let mut saw_step_limit = false;
    let mut saw_done = false;
    for _ in 0..30 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        if let AgentEvent::Subagent { inner, .. } = &ev {
            match &**inner {
                AgentEvent::StepLimitReached => saw_step_limit = true,
                AgentEvent::Done(Ok(())) => saw_done = true,
                _ => {}
            }
        }
        if saw_done {
            break;
        }
    }
    assert!(saw_step_limit, "StepLimitReached not observed");
    assert!(saw_done, "child did not finish");

    let outcome = handle.outcome.await.expect("outcome dropped");
    match outcome {
        SubagentOutcome::Completed { text, step_limited } => {
            assert!(step_limited);
            assert!(text.is_empty(), "no text before the limit: {text}");
        }
        other => panic!("expected Completed, got {other:?}"),
    }
    handle.task.await.expect("task panicked");
    drop(rx);
}

#[tokio::test]
async fn subagent_cancel_during_tool_reports_cancelled() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let research = find_subagent("research").unwrap();

    // Child runs a slow bash command; the cancel lands mid-tool.
    let child = provider(vec![tool_call_chunks(
        "child-1",
        "bash",
        r#"{"command":"sleep 30"}"#,
    )]);
    let handle = spawn_subagent(
        research,
        "sleep",
        config,
        PathBuf::from("."),
        &ToolRegistry::new(),
        Vec::new(),
        tx,
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-cancel".to_string(),
        Some(super::subagents::SUBAGENT_MAX_STEPS),
        Some(child),
    );

    // Wait for the child's bash to start, then cancel.
    for _ in 0..100 {
        if let Ok(Some(AgentEvent::Subagent { inner, .. })) =
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
            && matches!(&*inner, AgentEvent::ToolCallStart { .. })
        {
            break;
        }
    }
    handle.cancel.send(true).expect("cancel receiver dropped");

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), handle.outcome)
        .await
        .expect("outcome timed out")
        .expect("outcome dropped");
    assert!(
        matches!(outcome, SubagentOutcome::Cancelled),
        "expected Cancelled, got {outcome:?}"
    );
    handle.task.await.expect("task panicked");
}

#[tokio::test]
async fn subagent_without_text_reports_empty() {
    let (tx, _rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let research = find_subagent("research").unwrap();

    // Child answers with only a thinking block: no text blocks.
    let child = provider(vec![vec![
        ChatChunk::Thinking(true),
        ChatChunk::Reasoning("hmm".to_string()),
        ChatChunk::Thinking(false),
    ]]);
    let handle = spawn_subagent(
        research,
        "think only",
        config,
        PathBuf::from("."),
        &ToolRegistry::new(),
        Vec::new(),
        tx,
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-think".to_string(),
        Some(super::subagents::SUBAGENT_MAX_STEPS),
        Some(child),
    );

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(15), handle.outcome)
        .await
        .expect("outcome timed out")
        .expect("outcome dropped");
    match outcome {
        SubagentOutcome::Completed { text, step_limited } => {
            assert_eq!(text, "");
            assert!(!step_limited);
        }
        other => panic!("expected Completed, got {other:?}"),
    }
    handle.task.await.expect("task panicked");
}

#[tokio::test]
async fn spawn_wraps_child_events_and_reports_failure() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let research = find_subagent("research").unwrap();
    let handle = spawn_subagent(
        research,
        "do nothing",
        fast_fail_config(),
        PathBuf::from("."),
        &ToolRegistry::new(),
        Vec::new(),
        tx,
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-1".to_string(),
        Some(2),
        None,
    );

    // The child's (failing) Done arrives wrapped with the subagent id.
    // (A `RetryEnd` may precede it — drain until `Done`.)
    let mut event = None;
    for _ in 0..10 {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        let is_wrapped_done = match &ev {
            AgentEvent::Subagent { inner, .. } => matches!(&**inner, AgentEvent::Done(..)),
            _ => false,
        };
        if is_wrapped_done {
            event = Some(ev);
            break;
        }
    }
    let event = event.expect("no wrapped Done event");
    match &event {
        AgentEvent::Subagent { id, inner } => {
            assert_eq!(id, "call-1");
            assert!(
                matches!(&**inner, AgentEvent::Done(Err(_))),
                "expected Done, got {inner:?}"
            );
        }
        other => panic!("expected Subagent event, got {other:?}"),
    }

    let outcome = handle.outcome.await.expect("outcome sender dropped");
    assert!(
        matches!(outcome, SubagentOutcome::Failed { .. }),
        "expected Failed, got {outcome:?}"
    );
    handle.task.await.expect("task panicked");
}

#[tokio::test]
async fn spawn_cancel_before_start_reports_cancelled() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let research = find_subagent("research").unwrap();
    let handle = spawn_subagent(
        research,
        "do nothing",
        fast_fail_config(),
        PathBuf::from("."),
        &ToolRegistry::new(),
        Vec::new(),
        tx,
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-2".to_string(),
        Some(2),
        None,
    );

    // Set cancel before the child task is scheduled: the child's first
    // action is the cancel check, so this is deterministic.
    handle.cancel.send(true).expect("cancel receiver dropped");

    let event = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("timed out")
        .expect("channel closed");
    match &event {
        AgentEvent::Subagent { id, inner } => {
            assert_eq!(id, "call-2");
            assert!(
                matches!(
                    &**inner,
                    AgentEvent::Done(Err(crate::tui::AbortReason::UserCancelled))
                ),
                "expected Done(UserCancelled), got {inner:?}"
            );
        }
        other => panic!("expected Subagent event, got {other:?}"),
    }

    let outcome = handle.outcome.await.expect("outcome sender dropped");
    assert!(matches!(outcome, SubagentOutcome::Cancelled));
    handle.task.await.expect("task panicked");
}

#[tokio::test]
async fn spawn_cancel_channel_is_independent_of_parent() {
    // The child gets its own cancel channel; the parent's is untouched.
    let (tx, _rx) = mpsc::channel::<AgentEvent>(256);
    let research = find_subagent("research").unwrap();
    let (parent_cancel, _parent_rx) = watch::channel(false);
    let _ = parent_cancel; // parent channel is the TUI's, not the child's
    let handle = spawn_subagent(
        research,
        "do nothing",
        fast_fail_config(),
        PathBuf::from("."),
        &ToolRegistry::new(),
        Vec::new(),
        tx,
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-3".to_string(),
        Some(2),
        None,
    );
    // The handle's cancel channel starts unset.
    assert!(!*handle.cancel.borrow());
    let _ = handle.outcome.await;
    handle.task.await.expect("task panicked");
}

/// A provider that records the system message of the first request it sees,
/// then streams a single text response. Used to assert what the child's
/// system prompt actually contains.
struct CapturingProvider {
    system: Arc<std::sync::Mutex<Option<String>>>,
}

#[async_trait]
impl ProviderTrait for CapturingProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(CapturingProvider {
            system: Arc::clone(&self.system),
        })
    }
    async fn stream_chat(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        _cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        if let Some(crate::provider::Message::System { content }) = req.messages.first() {
            *self.system.lock().expect("system lock poisoned") = Some(content.clone());
        }
        for chunk in text_chunks("done") {
            tx.send(chunk)
                .await
                .map_err(|_e| ProviderError::IncompleteStream {
                    detail: "channel closed".into(),
                })?;
        }
        Ok(())
    }
    async fn complete(&self, _req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        Ok(CompletionResponse {
            content: String::new(),
            usage: None,
        })
    }
    async fn ping(&self, _model: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn list_models(&self) -> Result<Vec<crate::provider::DiscoveredModel>, ProviderError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn child_system_prompt_carries_role_prompt_and_skills_list() {
    // Regression: the child's system prompt must contain both its static role
    // prompt and the `<available_skills>` block — without the list the child
    // cannot discover skills (e.g. the review subagent reporting guideline
    // skills as unavailable).
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let dir = tempfile::TempDir::new().unwrap();
    let skills = vec![crate::skills::Skill {
        name: "java-guidelines".to_string(),
        description: "Java style rules".to_string(),
        license: None,
        metadata: std::collections::HashMap::new(),
        hooks: Vec::new(),
        file_path: dir.path().join("skills/java-guidelines/SKILL.md"),
        base_dir: dir.path().join("skills/java-guidelines"),
        source: crate::skills::SkillSource::Global,
        embedded_body: None,
    }];
    let captured = Arc::new(std::sync::Mutex::new(None));
    let child = Provider::from_trait(Box::new(CapturingProvider {
        system: Arc::clone(&captured),
    }));
    let review = find_subagent("review").unwrap();
    let handle = spawn_subagent(
        review,
        "review the staged changes",
        fast_fail_config(),
        dir.path().to_path_buf(),
        &ToolRegistry::new(),
        skills,
        tx,
        crate::tools::rtk::RtkState {
            path: None,
            version_ok: false,
        },
        "call-sysprompt".to_string(),
        Some(2),
        Some(child),
    );

    // Drain until the child is done.
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        if let AgentEvent::Subagent { inner, .. } = &ev
            && matches!(&**inner, AgentEvent::Done(_))
        {
            break;
        }
    }
    let _ = handle.outcome.await;
    handle.task.await.expect("task panicked");

    let system = captured
        .lock()
        .expect("system lock poisoned")
        .clone()
        .expect("no request captured");
    assert!(
        system.contains("You are a code review agent"),
        "role prompt missing from child system prompt"
    );
    assert!(
        system.contains("<available_skills>"),
        "skills list missing from child system prompt"
    );
    assert!(
        system.contains("<name>java-guidelines</name>"),
        "skill entry missing from child system prompt"
    );
}

// ---------------------------------------------------------------------------
// R-2: subagent stream retry (transient 400) and exhaustion note
// ---------------------------------------------------------------------------

/// Fast retry config: retry enabled with a tiny base delay so the test's
/// backoff sleeps are negligible.
fn fast_retry_config(max_retries: u32) -> Config {
    let mut config = Config::default();
    config.retry.enabled = true;
    config.retry.max_retries = max_retries;
    config.retry.base_delay_ms = 1;
    config
}

#[tokio::test]
async fn subagent_retries_transient_error_in_place() {
    // The child's first stream fails with a retryable transient 400; the retry
    // succeeds. The parent's tool result is the success text — no Failed.
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = fast_retry_config(3);
    let tc = agent_tool_call("research", "run the command");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    let child = fail_then_provider(1, vec![text_chunks("Recovered after retry.")]);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::execute_agent_tool_with_provider(&mut ctx, &tc, Some(child)),
    )
    .await
    .expect("execute_agent_tool timed out");
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    let mut saw_retry_start = false;
    let mut done_result = String::new();
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        // Child events arrive wrapped in `Subagent { id, inner }`.
        let inner = match &ev {
            AgentEvent::Subagent { inner, .. } => inner,
            other => other,
        };
        match inner {
            AgentEvent::RetryStart { attempt, .. } => {
                assert_eq!(*attempt, 1);
                saw_retry_start = true;
            }
            AgentEvent::ToolCallDone {
                result, has_error, ..
            } => {
                assert!(!has_error, "transient failure must not surface as an error");
                done_result = result.clone();
            }
            _ => {}
        }
        if !done_result.is_empty() {
            break;
        }
    }
    assert!(
        saw_retry_start,
        "the child must have retried the transient 400"
    );
    assert_eq!(done_result, "Recovered after retry.");
}

#[tokio::test]
async fn subagent_failed_after_max_retries() {
    // The child's stream always fails retryably; after max_retries the outcome
    // is Failed with the retry-exhausted note in the error string.
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = fast_retry_config(1);
    let tc = agent_tool_call("research", "run the command");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    let child = fail_then_provider(u32::MAX, vec![text_chunks("never reached")]);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::execute_agent_tool_with_provider(&mut ctx, &tc, Some(child)),
    )
    .await
    .expect("execute_agent_tool timed out");
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    let mut done_result = String::new();
    let mut saw_failed = false;
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::Subagent { inner, .. } => {
                if let AgentEvent::Done(Err(_)) = &**inner {
                    saw_failed = true;
                }
            }
            AgentEvent::ToolCallDone {
                result, has_error, ..
            } => {
                assert!(has_error, "exhausted retries must surface as an error");
                done_result = result.clone();
            }
            _ => {}
        }
        if !done_result.is_empty() {
            break;
        }
    }
    assert!(saw_failed, "child must end with Done(Err) after exhaustion");
    assert!(
        done_result.contains("exhausted retries"),
        "tool result must carry the retry-exhausted note: {done_result}"
    );
    assert!(
        done_result.contains("retries"),
        "tool result must mention the retry count: {done_result}"
    );
}

// ---------------------------------------------------------------------------
// Subagent loop recovery integration tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subagent_loop_recovers_in_place() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let config = Config::default();
    let tc = agent_tool_call("research", "find the answer");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    // Child: 8 identical bash calls (triggers threshold=8), then a different
    // call (after recovery), then final text.
    let mut scripts = Vec::new();
    for i in 0..8 {
        scripts.push(tool_call_chunks(
            &format!("loop-{i}"),
            "bash",
            r#"{"command":"grep -n foo src/lib.rs"}"#,
        ));
    }
    scripts.push(tool_call_chunks(
        "recovery-1",
        "bash",
        r#"{"command":"echo done"}"#,
    ));
    scripts.push(text_chunks("The answer is 42."));

    let child = provider(scripts);
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::execute_agent_tool_with_provider(&mut ctx, &tc, Some(child)),
    )
    .await
    .expect("execute_agent_tool timed out");
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    // Collect events: expect LoopDetected, then completion.
    let mut saw_loop_detected = false;
    let mut saw_final_text = false;
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match &ev {
            AgentEvent::Subagent { inner, .. } => match &**inner {
                AgentEvent::LoopDetected { .. } => {
                    saw_loop_detected = true;
                }
                AgentEvent::ToolCallDone { result, .. } if result.contains("42") => {
                    saw_final_text = true;
                }
                _ => {}
            },
            AgentEvent::ToolCallDone { result, .. } if result.contains("42") => {
                saw_final_text = true;
            }
            _ => {}
        }
        if saw_loop_detected && saw_final_text {
            break;
        }
    }
    assert!(saw_loop_detected, "child must emit LoopDetected");
    assert!(saw_final_text, "child must complete after recovery");
}

#[tokio::test]
async fn subagent_loop_exhausts_with_explicit_failure() {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let mut config = Config::default();
    // Set max_recoveries to 1 for a faster test.
    config.loop_detection.max_recoveries = 1;
    let tc = agent_tool_call("research", "loop forever");
    let mut context = Vec::new();
    let mut digests = Vec::new();
    let mut locals = ctx_locals();
    let mut ctx = agent_tool_ctx(&tx, &config, &tc, &mut context, &mut digests, &mut locals);

    // Child: identical bash calls forever (last script repeats).
    let child = provider(vec![tool_call_chunks(
        "loop",
        "bash",
        r#"{"command":"grep -n foo src/lib.rs"}"#,
    )]);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        super::execute_agent_tool_with_provider(&mut ctx, &tc, Some(child)),
    )
    .await
    .expect("execute_agent_tool timed out");
    assert!(matches!(outcome, super::ToolCallOutcome::Continue));

    // Collect events: expect LoopDetected, then Done(Err) with explicit message.
    let mut saw_loop_detected = false;
    let mut saw_error = false;
    let mut event_count = 0;
    loop {
        let ev = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        event_count += 1;
        if let AgentEvent::Subagent { inner, .. } = &ev {
            match &**inner {
                AgentEvent::LoopDetected { .. } => {
                    saw_loop_detected = true;
                }
                AgentEvent::Done(Err(e)) => {
                    let msg = e.to_string();
                    assert!(
                        msg.contains("loop detected") && msg.contains("recovery"),
                        "error must mention loop recovery: {msg}"
                    );
                    saw_error = true;
                }
                _ => {}
            }
        }
        if saw_error {
            break;
        }
    }
    assert!(
        event_count > 0,
        "child must emit at least one event, got {event_count}"
    );
    assert!(
        saw_loop_detected,
        "child must emit LoopDetected before exhausting"
    );
    assert!(saw_error, "child must end with explicit Done(Err)");
}
