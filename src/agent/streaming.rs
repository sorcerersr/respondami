//! Agent streaming — connects a provider's SSE stream to tool execution.
//!
//! Manages the full streaming lifecycle: sends the chat request to the provider,
//! consumes `ChatChunk` events (content, reasoning, tool calls, usage), executes
//! tool calls as they arrive, and assembles the final `AgentResponse`.

use crate::agent::token_estimation::TokenEstimator;
use crate::config::Config;
use crate::provider::{
    ChatChunk, ChatRequest, Message, PartialToolCall, Provider, ProviderError, ToolDef,
    accumulate_tool_call, agent_messages_to_provider_messages, finalize_tool_calls,
};
use crate::session::{AgentMessage, ContentBlock, ToolCall, Usage};
use crate::tools::ToolRegistry;
use crate::tui::AgentEvent;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::sync::watch;

/// Response from the agent.
#[derive(Debug)]
pub struct AgentResponse {
    /// Structured content blocks (text, thinking, tool calls).
    pub content: Vec<ContentBlock>,
    pub usage: Option<Usage>,
}

impl AgentResponse {
    /// Concatenate all text blocks.
    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| {
                if let ContentBlock::Text { text } = b {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Concatenate all thinking blocks.
    #[must_use]
    pub fn thinking(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| {
                if let ContentBlock::Thinking { thinking } = b {
                    Some(thinking.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Extract all tool calls from content blocks.
    #[must_use]
    pub fn tool_calls(&self) -> Vec<&ToolCall> {
        self.content
            .iter()
            .filter_map(|b| {
                if let ContentBlock::ToolCall { tool_call } = b {
                    Some(tool_call)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Check if this response has any thinking blocks.
    #[must_use]
    pub fn has_thinking(&self) -> bool {
        self.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Thinking { .. }))
    }

    /// Check if this response has any tool call blocks.
    #[must_use]
    pub fn has_tool_calls(&self) -> bool {
        self.content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolCall { .. }))
    }

    /// Check if the response is empty (no text, no tool calls, no thinking).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text().trim().is_empty() && !self.has_tool_calls() && !self.has_thinking()
    }
}

/// Ensures a oneshot sender is always sent, even if the owning task panics.
///
/// A dropped-unsent oneshot sender makes the receiver's `await` return
/// `Err(RecvError)`, which the streaming loop's `if let Ok(Err(e))` skips —
/// silently converting a provider-task panic into a truncated-but-"successful"
/// response. This guard holds the sender in an `Option`; a real send takes it
/// out, and `Drop` sends a sentinel `IncompleteStream` error if it's still
/// there (i.e. the task panicked before sending).
pub(crate) struct OneshotGuard {
    tx: Option<oneshot::Sender<Result<(), ProviderError>>>,
}

impl OneshotGuard {
    #[must_use]
    pub(crate) fn new(tx: oneshot::Sender<Result<(), ProviderError>>) -> Self {
        Self { tx: Some(tx) }
    }

    /// Take the sender out to perform a real send. Returns `None` if already
    /// taken (or if `Drop` already fired, which can't happen before the task
    /// body completes).
    pub(crate) fn take(&mut self) -> Option<oneshot::Sender<Result<(), ProviderError>>> {
        self.tx.take()
    }
}

impl Drop for OneshotGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            // The task panicked before sending. Send a sentinel so the
            // receiver treats it as a retryable provider error, not a success.
            let _ = tx.send(Err(ProviderError::IncompleteStream {
                detail: "provider task panicked".to_string(),
            }));
        }
    }
}

/// Build a `Provider` from config.
///
/// # Errors
///
/// Returns [`ProviderError`] if the provider settings cannot be converted
/// to a usable provider instance.
pub fn build_provider(config: &Config) -> Result<Provider, ProviderError> {
    Provider::from_settings(&config.provider.settings)
}

/// Stream response from a list of context messages (owned snapshot).
/// Takes messages directly instead of a `SessionStore`.
///
/// `cancel_rx` — cooperative cancellation channel (checked periodically during streaming).
/// When cancellation is detected, the SSE stream is aborted via the provider's `cancel_rx`.
/// Returns `Err(AbortReason::StreamAborted)` if the streaming was aborted.
///
/// `thinking_token_budget` — mid-stream thinking cutoff (R-1). When > 0, a single
/// response that accumulates more than this many *estimated* thinking tokens is
/// cut off mid-stream: the chunk channel drops, the SSE parser stops on send
/// failure, and the HTTP body drops (server cancels generation). Returns
/// `Err(ProviderError::ThinkingOverflow)` in that case. `0` disables the cutoff.
///
/// # Errors
///
/// - Provider streaming errors (network, serialization, context overflow).
/// - Returns [`AbortReason::StreamAborted`] if the stream was cancelled.
/// - Returns `ProviderError::ThinkingOverflow` if the thinking budget is exceeded.
pub async fn stream_response_from_messages(
    provider: &Provider,
    config: &Config,
    context_messages: &[AgentMessage],
    tx: &mpsc::Sender<AgentEvent>,
    tool_registry: &ToolRegistry,
    cancel_rx: watch::Receiver<bool>,
    thinking_token_budget: u32,
) -> Result<AgentResponse, anyhow::Error> {
    let (chunk_tx, mut chunk_rx) = mpsc::channel::<ChatChunk>(256);
    let messages: Vec<Message> = agent_messages_to_provider_messages(context_messages);

    let tools: Vec<ToolDef> = tool_registry
        .get_definitions()
        .iter()
        .map(|def| ToolDef {
            name: def.name.clone(),
            description: def.description.clone(),
            parameters: def.schema.clone(),
        })
        .collect();

    let request = ChatRequest {
        messages,
        model: config.provider.active_model.clone(),
        tools,
        stream: true,
        max_tokens: None,
        thinking_level: Some(config.thinking_level),
    };

    // Spawn the provider streaming task with error propagation via oneshot.
    // This ensures ProviderError::ContextOverflow is not silently dropped.
    // The OneshotGuard ensures the sender is always sent: if the task panics,
    // Drop sends a sentinel IncompleteStream error so the receiver's
    // `if let Ok(Err(e))` path fires instead of treating the partial stream
    // as a normal completion.
    let (stream_err_tx, stream_err_rx) = oneshot::channel();
    let provider_clone = provider.clone_provider();
    let req_clone = request.clone();
    let cancel_rx_clone = cancel_rx.clone();
    let stream_handle = tokio::spawn(async move {
        let mut guard = OneshotGuard::new(stream_err_tx);
        let result = provider_clone
            .stream_chat(&req_clone, chunk_tx, cancel_rx_clone)
            .await;
        // Send error to main task if stream_chat failed. Taking the sender out
        // of the guard means Drop won't double-send.
        if let Some(tx) = guard.take() {
            let _ = tx.send(result);
        }
    });

    let mut blocks: Vec<ContentBlock> = Vec::new();
    let mut pending_tool_calls: Vec<PartialToolCall> = Vec::new();
    let mut last_usage: Option<Usage> = None;
    let mut in_thinking = false;
    let mut cancelled = false;

    // Mid-stream thinking cutoff (R-1): char budget precomputed once per
    // response so the per-chunk check is a single integer compare. The
    // estimator is the same calibrated one the fallback usage path uses.
    let est = TokenEstimator::from_messages(context_messages);
    let thinking_char_budget = (thinking_token_budget as f64 * est.chars_per_token()) as usize;
    let mut thinking_chars: usize = 0;
    let mut overflow_tokens: Option<u32> = None;

    loop {
        tokio::select! {
            // Receive next chunk from the provider
            chunk = chunk_rx.recv() => {
                match chunk {
                    Some(chunk) => {
                        match chunk {
                            ChatChunk::Content(text) => {
                                // Append to current Text block or create a new one
                                if let Some(last) = blocks.last_mut()
                                    && let ContentBlock::Text { text: existing } = last
                                {
                                    existing.push_str(&text);
                                } else {
                                    blocks.push(ContentBlock::Text { text: text.clone() });
                                }
                                let _ = tx.send(AgentEvent::Token(text)).await;
                            }
                            ChatChunk::Thinking(start) => {
                                if start && !in_thinking {
                                    in_thinking = true;
                                    // Start a new Thinking block
                                    blocks.push(ContentBlock::Thinking { thinking: String::new() });
                                    let _ = tx.send(AgentEvent::ThinkingStart).await;
                                } else if !start && in_thinking {
                                    in_thinking = false;
                                    let _ = tx.send(AgentEvent::ThinkingEnd).await;
                                }
                            }
                            ChatChunk::Reasoning(text) => {
                                // Append to current Thinking block
                                if let Some(last) = blocks.last_mut()
                                    && let ContentBlock::Thinking { thinking: existing } = last
                                {
                                    existing.push_str(&text);
                                }
                                // Count thinking chars only (R-2: tool-call
                                // payloads never count) and cut off mid-stream
                                // once the estimated-token budget is exceeded.
                                thinking_chars += text.chars().count();
                                if thinking_char_budget > 0
                                    && thinking_chars > thinking_char_budget
                                {
                                    overflow_tokens = Some(
                                        (thinking_chars as f64 / est.chars_per_token())
                                            .ceil() as u32,
                                    );
                                    break;
                                }
                                let _ = tx.send(AgentEvent::Reasoning(text)).await;
                            }
                            ChatChunk::ToolCall(delta) => {
                                accumulate_tool_call(&mut pending_tool_calls, &delta);
                            }
                            ChatChunk::Usage(usage) => {
                                last_usage = Some(usage);
                            }
                        }
                    }
                    None => {
                        // Channel closed — streaming finished normally
                        break;
                    }
                }
            }
            // Periodically check for cooperative cancellation
            () = tokio::time::sleep(Duration::from_millis(100)) => {
                if *cancel_rx.borrow() {
                    // Set the flag, the provider's SSE parser will detect it via its own cancel_rx
                    // and stop reading. We also break our loop.
                    cancelled = true;
                    break;
                }
            }
        }
    }

    // Mid-stream thinking cutoff: drop the chunk channel and abort the
    // provider task so the HTTP body drops — the server sees the disconnect
    // and cancels generation. The abort matters when the server stalls: the
    // parser would otherwise block on the next stream event indefinitely.
    // Emit ThinkingEnd first so the TUI never sticks in thinking-display mode.
    if let Some(estimated_tokens) = overflow_tokens {
        // Cancellation wins (design: "cancellation wins") — an Esc landing in
        // the same window as the budget breach surfaces as StreamAborted, not
        // a retryable provider error.
        if cancelled || *cancel_rx.borrow() {
            drop(chunk_rx);
            let _ = stream_handle.await;
            return Err(anyhow::Error::msg(crate::tui::AbortReason::StreamAborted));
        }
        if in_thinking {
            let _ = tx.send(AgentEvent::ThinkingEnd).await;
        }
        drop(chunk_rx);
        stream_handle.abort();
        let _ = stream_handle.await;
        tracing::warn!(
            estimated_tokens,
            budget = thinking_token_budget,
            "Thinking block exceeds budget; aborting stream mid-generation"
        );
        return Err(ProviderError::ThinkingOverflow {
            estimated_tokens,
            budget: thinking_token_budget,
        }
        .into());
    }

    // Wait for the streaming task to finish.
    // If we cancelled, the task will finish with Ok(()) because the SSE parser
    // returned Ok(()) on cancellation.
    let _ = stream_handle.await;

    // If we cancelled, return early with StreamAborted.
    if cancelled {
        return Err(anyhow::Error::msg(crate::tui::AbortReason::StreamAborted));
    }

    // Receive the error (if any) from the spawned task
    if let Ok(Err(e)) = stream_err_rx.await {
        return Err(e.into());
    }

    // If we ended while still in thinking, emit ThinkingEnd
    if in_thinking {
        let _ = tx.send(AgentEvent::ThinkingEnd).await;
    }

    // Convert partial tool calls to full tool calls and add as ToolCall blocks.
    // Uses lenient JSON parsing (strict → repair → drop) to avoid silently
    // dropping tool calls with slightly malformed arguments, and drops
    // structurally empty calls (empty id/name) so malformed calls are never
    // sent to the model, executed, or saved to the session.
    let tool_calls: Vec<ToolCall> = finalize_tool_calls(pending_tool_calls);

    // Add tool calls as content blocks
    for tc in tool_calls {
        blocks.push(ContentBlock::ToolCall { tool_call: tc });
    }

    // Remove empty thinking blocks (model started thinking but produced nothing)
    blocks.retain(|b| {
        if let ContentBlock::Thinking { thinking } = b {
            !thinking.is_empty()
        } else {
            true
        }
    });

    // If the provider didn't send usage data, estimate from content using the
    // session's calibrated estimator (the context messages carry the last real
    // `prompt_tokens` used for calibration).
    let usage = if let Some(u) = last_usage {
        u
    } else {
        let est = TokenEstimator::from_messages(context_messages);
        let text_content: String = blocks
            .iter()
            .filter_map(|b| {
                if let ContentBlock::Text { text } = b {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let prompt_tokens = est.estimate_tokens(
            &request
                .messages
                .iter()
                .map(crate::provider::Message::content)
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let completion_tokens = est.estimate_tokens(&text_content);
        let total = prompt_tokens.saturating_add(completion_tokens);
        Usage {
            prompt_tokens,
            completion_tokens,
            total_tokens: total,
        }
    };

    Ok(AgentResponse {
        content: blocks,
        usage: Some(usage),
    })
}
