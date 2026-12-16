// Tests for src/agent/streaming.rs

use super::streaming::{OneshotGuard, stream_response_from_messages};
use crate::agent::token_estimation::TokenEstimator;
use crate::config::Config;
use crate::provider::{
    ChatChunk, ChatRequest, CompletionResponse, DiscoveredModel, Provider, ProviderError,
    ProviderTrait, ToolCallDelta,
};
use crate::session::AgentMessage;
use crate::tools::ToolRegistry;
use crate::tui::AgentEvent;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, watch};

// ---------------------------------------------------------------------------
// OneshotGuard — panic-safety of the provider-task error channel (L-15)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oneshot_guard_dropped_unsent_yields_error() {
    // Regression (L-15): if the provider task panics, the sender is dropped
    // unsent. Without the guard the receiver's `await` returns Err(RecvError),
    // which the streaming loop's `if let Ok(Err(e))` skips — a silent success.
    // With the guard, Drop sends a sentinel IncompleteStream error.
    let (tx, rx) = oneshot::channel::<Result<(), ProviderError>>();
    {
        let guard = OneshotGuard::new(tx);
        // Simulate a panic: drop the guard without taking/sending.
        drop(guard);
    };
    let result = rx.await;
    assert!(
        result.is_ok(),
        "receiver must get a value, not RecvError: {result:?}"
    );
    let inner = result.unwrap();
    assert!(
        matches!(inner, Err(ProviderError::IncompleteStream { .. })),
        "must be the sentinel IncompleteStream error, got: {inner:?}"
    );
}

#[tokio::test]
async fn oneshot_guard_real_send_wins_over_drop() {
    // A real send takes the sender out of the guard, so Drop must not
    // double-send. The receiver gets exactly the real result.
    let (tx, rx) = oneshot::channel::<Result<(), ProviderError>>();
    let mut guard = OneshotGuard::new(tx);
    let real = Err(ProviderError::NotConfigured("test".to_string()));
    if let Some(sender) = guard.take() {
        let _ = sender.send(real);
    }
    drop(guard);
    let result = rx.await.unwrap();
    assert!(
        matches!(result, Err(ProviderError::NotConfigured { .. })),
        "must be the real error, got: {result:?}"
    );
}

#[tokio::test]
async fn oneshot_guard_ok_result_propagates() {
    // The success path is unaffected: an Ok result is delivered as-is.
    let (tx, rx) = oneshot::channel::<Result<(), ProviderError>>();
    let mut guard = OneshotGuard::new(tx);
    if let Some(sender) = guard.take() {
        let _ = sender.send(Ok(()));
    }
    drop(guard);
    rx.await.unwrap().unwrap();
}

// ---------------------------------------------------------------------------
// Mid-stream thinking cutoff (R-1/R-2/R-4)
// ---------------------------------------------------------------------------

/// A provider that streams a scripted sequence of chunk vectors, one per
/// request (the last script repeats). Mirrors `ScriptedProvider` in
/// `mod_tests.rs`.
struct ChunkScriptProvider {
    scripts: Arc<Mutex<Vec<Vec<ChatChunk>>>>,
}

#[async_trait::async_trait]
impl ProviderTrait for ChunkScriptProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(ChunkScriptProvider {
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
    async fn list_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        Ok(Vec::new())
    }
}

fn script_provider(scripts: Vec<Vec<ChatChunk>>) -> Provider {
    Provider::from_trait(Box::new(ChunkScriptProvider {
        scripts: Arc::new(Mutex::new(scripts)),
    }))
}

/// Run one streaming call with the given script and budget; returns the
/// result plus every `AgentEvent` emitted.
async fn run_stream(
    scripts: Vec<Vec<ChatChunk>>,
    thinking_token_budget: u32,
) -> (
    Result<super::streaming::AgentResponse, anyhow::Error>,
    Vec<AgentEvent>,
) {
    let provider = script_provider(scripts);
    let config = Config::default();
    let context = vec![
        AgentMessage::system("You are a test agent.".to_string()),
        AgentMessage::user("Do the thing.".to_string()),
    ];
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    let tool_registry = ToolRegistry::new();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let handle = stream_response_from_messages(
        &provider,
        &config,
        &context,
        &tx,
        &tool_registry,
        cancel_rx,
        thinking_token_budget,
    );
    let result = handle.await;

    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    (result, events)
}

#[tokio::test]
async fn cutoff_fires_when_thinking_exceeds_budget() {
    // 200k thinking chars ≈ 50k tokens (default ratio 4.0) > 30k budget.
    let huge = "x".repeat(200_000);
    let (result, events) = run_stream(
        vec![vec![
            ChatChunk::Thinking(true),
            ChatChunk::Reasoning(huge),
            ChatChunk::Thinking(false),
            ChatChunk::Content("never reached".to_string()),
        ]],
        30_000,
    )
    .await;

    let err = result.expect_err("over-budget thinking must fail the stream");
    match err.downcast_ref::<ProviderError>() {
        Some(ProviderError::ThinkingOverflow {
            estimated_tokens,
            budget,
        }) => {
            assert_eq!(*estimated_tokens, 50_000, "ceil(200000 / 4.0)");
            assert_eq!(*budget, 30_000);
        }
        other => panic!("expected ThinkingOverflow, got: {other:?}"),
    }
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::ThinkingEnd)),
        "ThinkingEnd must be emitted so the TUI never sticks in thinking mode"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ThinkingStart)),
        "ThinkingStart must have been emitted"
    );
}

#[tokio::test]
async fn cutoff_ignores_large_tool_call_payloads() {
    // R-2: a big tool-call payload with small thinking completes normally —
    // only Reasoning deltas count toward the budget.
    let big_args = "y".repeat(200_000);
    let (result, _events) = run_stream(
        vec![vec![
            ChatChunk::Thinking(true),
            ChatChunk::Reasoning("hmm".to_string()),
            ChatChunk::Thinking(false),
            ChatChunk::ToolCall(ToolCallDelta {
                index: 0,
                id: Some("tc-1".to_string()),
                name: Some("write".to_string()),
                arguments: Some(format!("{{\"content\":\"{big_args}\"}}")),
            }),
        ]],
        30_000,
    )
    .await;

    let resp = result.expect("tool-call payload must never trip the cutoff");
    assert!(resp.has_tool_calls(), "the tool call must survive intact");
}

#[tokio::test]
async fn cutoff_disabled_at_zero_budget() {
    // R-4: budget 0 → no cutoff regardless of thinking length.
    let huge = "x".repeat(200_000);
    let (result, _events) = run_stream(
        vec![vec![
            ChatChunk::Thinking(true),
            ChatChunk::Reasoning(huge),
            ChatChunk::Thinking(false),
            ChatChunk::Content("Accepted.".to_string()),
        ]],
        0,
    )
    .await;

    let resp = result.expect("budget 0 must disable the cutoff");
    assert_eq!(resp.text(), "Accepted.");
}

#[tokio::test]
async fn under_budget_thinking_completes() {
    // Small thinking + text completes normally with a nonzero budget.
    let (result, _events) = run_stream(
        vec![vec![
            ChatChunk::Thinking(true),
            ChatChunk::Reasoning("hmm".to_string()),
            ChatChunk::Thinking(false),
            ChatChunk::Content("Done thinking.".to_string()),
        ]],
        30_000,
    )
    .await;

    let resp = result.expect("under-budget thinking must complete");
    assert_eq!(resp.text(), "Done thinking.");
}

#[test]
fn char_budget_uses_calibrated_ratio() {
    // R-6: the char budget is `tokens × chars_per_token()` with the clamp;
    // a fresh estimator (no calibration data) uses the 4.0 default.
    let context = vec![AgentMessage::user("hello".to_string())];
    let est = TokenEstimator::from_messages(&context);
    let budget = (30_000_f64 * est.chars_per_token()) as usize;
    assert_eq!(est.chars_per_token(), 4.0);
    assert_eq!(budget, 120_000);
}
