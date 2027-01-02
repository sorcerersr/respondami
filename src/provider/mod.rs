//! Provider abstraction layer.
//!
//! Normalizes provider-specific APIs (OpenAI-compatible, Anthropic, etc.) into
//! a common interface. The agent and TUI depend only on this layer.
//!
//! Rust guideline compliant 2026-02-21

mod basalt;
mod llamacpp;
mod openai;
mod rustingstrata;
mod sse;

#[doc(inline)]
pub use basalt::BasaltProvider;
#[doc(inline)]
pub use llamacpp::LlamaCppProvider;
#[doc(inline)]
pub use openai::OpenAIProvider;
#[doc(inline)]
pub use rustingstrata::RustingStrataProvider;

#[cfg(test)]
mod finalize_tool_calls_tests;
#[cfg(test)]
mod mod_tests;
#[cfg(test)]
mod openai_tests;
#[cfg(test)]
mod rustingstrata_tests;
#[cfg(test)]
mod sse_tests;

use std::io;

use crate::image::ImageContent;
use crate::session::{AgentMessage, ContentBlock, ToolCall, Usage};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// Provider-agnostic conversation message.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role")]
pub enum Message {
    #[serde(rename = "system")]
    System { content: String },
    #[serde(rename = "user")]
    User {
        content: String,
        /// Attached images (vision support). Empty for text-only messages.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageContent>,
    },
    #[serde(rename = "assistant")]
    Assistant {
        content: String,
        /// Thinking/reasoning content (sent as `reasoning_content` to API).
        #[serde(default)]
        reasoning: String,
        #[serde(default)]
        tool_calls: Vec<ToolCall>,
    },
    #[serde(rename = "tool")]
    Tool {
        tool_call_id: String,
        result: String,
    },
}

impl Message {
    /// Get the text content of this message.
    #[must_use]
    pub fn content(&self) -> &str {
        match self {
            Message::System { content }
            | Message::User { content, .. }
            | Message::Assistant { content, .. } => content,
            Message::Tool { result, .. } => result,
        }
    }
}

/// Request from the agent to a provider.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    pub model: String,
    pub tools: Vec<ToolDef>,
    pub stream: bool,
    pub max_tokens: Option<u32>,
    /// Reasoning effort for streaming requests (`None` = omit the wire field,
    /// byte-identical to the pre-effort behaviour). Filled from
    /// `Config.thinking_level` by the streaming entry point; `complete()`
    /// requests leave it `None` so compaction keeps the server default.
    pub thinking_level: Option<ThinkingLevel>,
}

/// Reasoning-effort level for streaming requests.
///
/// Serialized lowercase into the config's `thinking_level` field (default
/// `high`, mirroring `WorkMode`: an absent value defaults, an invalid one is
/// a config error). Sent to the server as the top-level `reasoning_effort`
/// after clamping against the loaded model's supported levels.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    /// No reasoning.
    None,
    /// Minimal reasoning.
    Minimal,
    /// Low reasoning.
    Low,
    /// Medium reasoning.
    Medium,
    /// High reasoning (the default).
    #[default]
    High,
    /// Extra-high reasoning.
    XHigh,
    /// Maximum reasoning.
    Max,
}

impl ThinkingLevel {
    /// Lowercase token used on the CLI and in generated configs.
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// Parse a [`token`](Self::token) back into a level.
    #[must_use]
    pub fn from_token(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::XHigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    /// Canonical order position (0 = `none` .. 6 = `max`), used for clamping
    /// and step-down comparisons.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Minimal => 1,
            Self::Low => 2,
            Self::Medium => 3,
            Self::High => 4,
            Self::XHigh => 5,
            Self::Max => 6,
        }
    }

    /// The wire value sent as `reasoning_effort`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// The next level in the cycle, wrapping `max` back to `none`.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::Minimal,
            Self::Minimal => Self::Low,
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::XHigh,
            Self::XHigh => Self::Max,
            Self::Max => Self::None,
        }
    }

    /// One step below this level, or `None` at the lowest level.
    #[must_use]
    pub const fn step_down(self) -> Option<Self> {
        match self {
            Self::None => None,
            Self::Minimal => Some(Self::None),
            Self::Low => Some(Self::Minimal),
            Self::Medium => Some(Self::Low),
            Self::High => Some(Self::Medium),
            Self::XHigh => Some(Self::High),
            Self::Max => Some(Self::XHigh),
        }
    }

    /// Map a server-reported level string to a level.
    ///
    /// Recognises `off` as an alias for `none` (Qwen4's engine reports
    /// `"off"`); unknown strings return `None`.
    #[must_use]
    pub fn from_server_str(raw: &str) -> Option<Self> {
        match raw {
            "none" | "off" => Some(Self::None),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::XHigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

impl std::fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Tool definition passed to a provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Normalized chunk yielded during streaming.
#[derive(Debug, Clone)]
pub enum ChatChunk {
    /// Text delta.
    Content(String),
    /// Thinking/reasoning block started (`true`) or ended (`false`).
    Thinking(bool),
    /// Reasoning text delta — hidden by default, counted for t/s.
    Reasoning(String),
    /// Partial tool call being accumulated.
    ToolCall(ToolCallDelta),
    /// Token usage (typically at end of stream).
    Usage(Usage),
}

/// Partial tool call from a streaming delta.
#[derive(Debug, Clone)]
pub struct ToolCallDelta {
    pub index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    /// JSON string fragment (accumulated across deltas).
    pub arguments: Option<String>,
}

/// Non-streaming completion response.
#[derive(Debug, Clone)]
pub struct CompletionResponse {
    pub content: String,
    pub usage: Option<Usage>,
}

/// A model discovered from the provider's `/v1/models` endpoint.
#[derive(Debug, Clone)]
pub struct DiscoveredModel {
    /// The model name (exact string to send in requests).
    pub name: String,
    /// The model's context length, if reported by the endpoint.
    pub context_length: Option<u32>,
    /// Whether the model is currently loaded on the server. `None` when the
    /// endpoint does not report it (the generic `OpenAI` provider).
    pub loaded: Option<bool>,
    /// Whether the model supports vision (image input). `None` when the
    /// endpoint does not report it (the generic `OpenAI` provider).
    pub vision: Option<bool>,
}

// ---------------------------------------------------------------------------
// Provider trait — extensible abstraction
// ---------------------------------------------------------------------------

/// Core trait that all provider implementations must satisfy.
#[async_trait::async_trait]
pub trait ProviderTrait: Send + Sync {
    /// Clone the underlying provider for use in spawned tasks.
    fn clone_box(&self) -> Box<dyn ProviderTrait>;

    /// Stream a chat completion, sending normalized chunks through `tx`.
    /// The `cancel_rx` watch channel is checked periodically during SSE parsing.
    /// When `cancel_rx` becomes `true`, the SSE stream is aborted.
    async fn stream_chat(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), ProviderError>;

    /// Non-streaming completion (for compaction).
    async fn complete(&self, req: &ChatRequest) -> Result<CompletionResponse, ProviderError>;

    /// Health check / endpoint reachability.
    ///
    /// `model` — the configured model name to probe with (some endpoints
    /// reject unknown model names, so the literal `"dummy"` was unreliable).
    async fn ping(&self, model: &str) -> Result<(), ProviderError>;

    /// List models available at the provider's `/v1/models` endpoint.
    async fn list_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError>;
}

// ---------------------------------------------------------------------------
// Provider wrapper
// ---------------------------------------------------------------------------

/// Dispatch wrapper for all supported providers.
///
/// Holds a `Box<dyn ProviderTrait>` for dynamic dispatch. Adding a new provider
/// requires only implementing `ProviderTrait` and updating `from_settings()`.
pub struct Provider {
    inner: Box<dyn ProviderTrait>,
}

impl Clone for Provider {
    fn clone(&self) -> Self {
        self.clone_provider()
    }
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider").finish_non_exhaustive()
    }
}

impl Provider {
    /// Construct a provider from config settings.
    ///
    /// Dispatches to the appropriate provider implementation based on the
    /// `ProviderSettings` variant (`OpenAI`, `LlamaCpp`, `RustingStrata`,
    /// or `Basalt`).
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::NotConfigured`] if the provider type is
    /// not configured or unavailable.
    pub fn from_settings(settings: &ProviderSettings) -> Result<Self, ProviderError> {
        match settings {
            ProviderSettings::OpenAI(s) => Ok(Provider {
                inner: Box::new(OpenAIProvider::from_settings(s)),
            }),
            ProviderSettings::LlamaCpp(s) => Ok(Provider {
                inner: Box::new(LlamaCppProvider::from_settings(s)),
            }),
            ProviderSettings::RustingStrata(s) => Ok(Provider {
                inner: Box::new(RustingStrataProvider::from_settings(s)),
            }),
            ProviderSettings::Basalt(s) => Ok(Provider {
                inner: Box::new(BasaltProvider::from_settings(s)),
            }),
        }
    }

    /// Clone the provider for use in spawned tasks.
    #[must_use]
    pub fn clone_provider(&self) -> Self {
        Provider {
            inner: self.inner.clone_box(),
        }
    }

    /// Construct a provider from an arbitrary trait implementation.
    ///
    /// Used by tests to inject mock providers (the `inner` field is private).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn from_trait(inner: Box<dyn ProviderTrait>) -> Self {
        Self { inner }
    }

    /// Stream a chat completion, sending normalized chunks through `tx`.
    ///
    /// # Errors
    ///
    /// - Network errors if the provider endpoint is unreachable.
    /// - Serialization errors if the response cannot be parsed.
    /// - Context overflow if the request exceeds the model's context window.
    pub async fn stream_chat(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        self.inner.stream_chat(req, tx, cancel_rx).await
    }

    /// Non-streaming completion (for compaction).
    ///
    /// # Errors
    ///
    /// - Network errors if the provider endpoint is unreachable.
    /// - Serialization errors if the response cannot be parsed.
    pub async fn complete(&self, req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        self.inner.complete(req).await
    }

    /// Health check / endpoint reachability.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider endpoint is unreachable.
    pub async fn ping(&self, model: &str) -> Result<(), ProviderError> {
        self.inner.ping(model).await
    }

    /// List models available at the provider's `/v1/models` endpoint.
    ///
    /// # Errors
    ///
    /// - Network errors if the provider endpoint is unreachable.
    /// - HTTP errors if the endpoint returns a non-200 status.
    pub async fn list_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        self.inner.list_models().await
    }
}

// ---------------------------------------------------------------------------
// Config types
// ---------------------------------------------------------------------------

/// Discriminator for provider type.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderType {
    OpenAI,
    LlamaCpp,
}

/// Provider-specific settings (extensible for future providers).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderSettings {
    #[serde(rename = "openai")]
    OpenAI(OpenAISettings),
    #[serde(rename = "llamacpp")]
    LlamaCpp(LlamaCppSettings),
    #[serde(rename = "rustingstrata")]
    RustingStrata(RustingStrataSettings),
    #[serde(rename = "basalt")]
    Basalt(BasaltSettings),
}

impl ProviderSettings {
    /// Whether the provider discovers its models (loaded state, vision,
    /// context window) from the server, overriding the configured model list.
    ///
    /// The single source of truth for provider-type branching in the TUI and
    /// config layers: every "is this a server-discovered provider?" check goes
    /// through here, so adding a provider is a one-line change.
    #[must_use]
    pub fn autodetects_models(&self) -> bool {
        matches!(
            self,
            Self::LlamaCpp(_) | Self::RustingStrata(_) | Self::Basalt(_)
        )
    }
}

/// Settings for OpenAI-compatible providers (llama.cpp, Ollama, vLLM, `OpenAI`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAISettings {
    #[serde(default = "default_url")]
    pub url: String,
    #[serde(default)]
    pub api_key: String,
}

/// Settings for the llama.cpp provider (autodetects models from the server).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlamaCppSettings {
    #[serde(default = "default_url")]
    pub url: String,
    #[serde(default)]
    pub api_key: String,
}

/// Settings for the `RustingStrata` provider (autodetects models, context,
/// and vision from the server).
///
/// `vision` is the fallback for models whose vision support cannot be
/// auto-detected: `RustingStrata` reports per-model vision only on its
/// admin-only `/api/models` endpoint, so a customer key (403) or an
/// unreachable endpoint falls back to this value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RustingStrataSettings {
    #[serde(default = "default_url")]
    pub url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub vision: bool,
}

/// Settings for the Basalt provider (autodetects models, context, and
/// vision from the server's `/v1/models`). Basalt reports vision per model
/// in that row, so — unlike `RustingStrata` — no `vision` fallback is
/// needed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasaltSettings {
    #[serde(default = "default_url")]
    pub url: String,
    #[serde(default)]
    pub api_key: String,
}

fn default_url() -> String {
    "http://localhost:8080".to_string()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Convert `AgentMessage` (session domain) to `Message` (provider domain).
///
/// Single-message conversion. For the full conversation (including image
/// re-injection), use [`agent_messages_to_provider_messages`].
#[must_use]
pub fn agent_message_to_message(msg: &AgentMessage) -> Message {
    match msg {
        AgentMessage::System { content } => Message::System {
            content: content.clone(),
        },
        AgentMessage::User { content, .. } => Message::User {
            content: content.clone(),
            images: Vec::new(),
        },
        AgentMessage::Assistant {
            content: blocks, ..
        } => {
            let content = msg.text();
            let reasoning = msg.thinking();
            let tool_calls: Vec<ToolCall> = blocks
                .iter()
                .filter_map(|b| {
                    if let ContentBlock::ToolCall { tool_call } = b {
                        Some(tool_call.clone())
                    } else {
                        None
                    }
                })
                .collect();
            Message::Assistant {
                content,
                reasoning,
                tool_calls,
            }
        }
        AgentMessage::Tool {
            tool_call_id,
            result,
            ..
        } => Message::Tool {
            tool_call_id: tool_call_id.clone(),
            result: result.clone(),
        },
    }
}

/// Convert a full `AgentMessage` conversation to provider `Message`s, applying
/// image re-injection.
///
/// `OpenAI` completions can't carry images in tool results, so a tool message
/// that returned images is followed by a synthetic `Message::User` carrying the
/// images. This is pure and deterministic: the same `AgentMessage` list always
/// produces the same `Message` list, so the wire prefix stays byte-stable for
/// provider prefix caching.
#[must_use]
pub fn agent_messages_to_provider_messages(messages: &[AgentMessage]) -> Vec<Message> {
    let mut result = Vec::with_capacity(messages.len());
    for msg in messages {
        if let AgentMessage::Tool {
            tool_call_id,
            result: tool_result,
            images,
            ..
        } = msg
            && !images.is_empty()
        {
            result.push(Message::Tool {
                tool_call_id: tool_call_id.clone(),
                result: tool_result.clone(),
            });
            result.push(Message::User {
                content: String::new(),
                images: images.clone(),
            });
            continue;
        }
        result.push(agent_message_to_message(msg));
    }
    result
}

/// Hard ceiling on the provider-controlled tool-call delta index (M-10).
///
/// `delta.index` comes verbatim from the provider's SSE stream; a buggy or
/// malicious server emitting a huge index would otherwise grow `pending` to
/// `index + 1` slots (OOM/hang). No real provider emits more than a few dozen
/// parallel tool calls, so 256 is generous while bounding the allocation.
const MAX_TOOL_CALL_INDEX: usize = 256;

/// Accumulate a `ToolCallDelta` into a `PartialToolCall`.
pub fn accumulate_tool_call(pending: &mut Vec<PartialToolCall>, delta: &ToolCallDelta) {
    let idx = delta.index as usize;
    if idx >= MAX_TOOL_CALL_INDEX {
        // M-10: drop the delta rather than allocating up to a provider-chosen
        // index. Logged once per dropped delta at warn level — a hostile
        // stream is bounded by the network, not by this guard.
        tracing::warn!(
            index = delta.index,
            limit = MAX_TOOL_CALL_INDEX,
            "Dropping tool-call delta with out-of-range index"
        );
        return;
    }
    while pending.len() <= idx {
        pending.push(PartialToolCall {
            id: String::new(),
            name: String::new(),
            arguments: String::new(),
        });
    }
    let call = &mut pending[idx];
    if let Some(ref id) = delta.id {
        call.id = id.clone();
    }
    if let Some(ref name) = delta.name {
        call.name = name.clone();
    }
    if let Some(ref args) = delta.arguments {
        call.arguments.push_str(args);
    }
}

/// Accumulated partial tool call during streaming.
#[derive(Debug, Clone)]
pub struct PartialToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Convert accumulated partial tool calls into validated [`ToolCall`]s.
///
/// Applied once when a streamed response completes. Calls are dropped — with a
/// warning per drop — when their arguments cannot be parsed (see
/// [`parse_tool_call_arguments`]) or when `id`/`name` are empty (index-gap
/// placeholders from [`accumulate_tool_call`], which the provider may emit when
/// a streamed tool call is malformed). Dropping at assembly time keeps the
/// pairing invariant: a dropped call is never sent to the model, executed,
/// or saved to the session, so no orphan tool result can exist.
///
/// Empty *arguments* are valid (a no-arg call) and are kept — only calls that
/// are structurally empty are malformed.
#[must_use]
pub fn finalize_tool_calls(pending: Vec<PartialToolCall>) -> Vec<ToolCall> {
    let mut result = Vec::with_capacity(pending.len());
    for (index, ptc) in pending.into_iter().enumerate() {
        if ptc.id.is_empty() || ptc.name.is_empty() {
            tracing::warn!(
                index,
                "Dropping malformed tool call with empty id/name (provider index-gap placeholder)"
            );
            continue;
        }
        let Some(args) = parse_tool_call_arguments(&ptc.arguments) else {
            continue;
        };
        result.push(ToolCall {
            id: ptc.id,
            name: ptc.name,
            arguments: args,
        });
    }
    result
}

/// Parse tool call arguments with lenient JSON repair.
///
/// Modeled on pi-coding-agent's `parseStreamingJson()`: tries strict parse first,
/// then falls back to partial JSON repair. This handles edge cases where the model
/// produces slightly malformed JSON (incomplete braces, trailing commas, unescaped
/// control characters) that would otherwise silently drop the tool call.
///
/// Returns `Some(serde_json::Value)` on success, `None` if all strategies fail.
/// Logs a warning when repair is needed or when parsing ultimately fails.
pub fn parse_tool_call_arguments(raw: &str) -> Option<serde_json::Value> {
    if raw.trim().is_empty() {
        return Some(serde_json::json!({}));
    }

    // Tier 1: strict parse — fast path for well-formed JSON
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        return Some(value);
    }

    // Tier 2: repair incomplete JSON (missing braces, quotes, trailing commas)
    let repaired = partial_json_fixer::fix_json(raw);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&repaired) {
        tracing::debug!(
            // L-10: boundary-safe preview (String::get(..30) returns None on a
            // non-char-boundary and would fall back to the FULL argument
            // string); the field holds an arguments preview, not an id.
            // 30 chars (review L-16): short debug preview — long enough to
            // identify the tool call, short enough to keep logs readable.
            args_preview = %raw.chars().take(30).collect::<String>(),
            original_len = raw.len(),
            repaired_len = repaired.len(),
            "Tool call arguments repaired via partial-json-fixer"
        );
        return Some(value);
    }

    // All strategies failed — log for diagnostics
    tracing::warn!(
        // 120 chars (review L-16): longer preview than the debug path — a
        // parse failure is rarer and needs more context to diagnose.
        raw_preview = %raw.chars().take(120).collect::<String>(),
        raw_len = raw.len(),
        "Tool call arguments parse failed — dropping tool call"
    );
    None
}

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

/// Unified error type for all providers.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("HTTP {status}: {body}")]
    Http {
        status: u16,
        body: String,
        retry_after: Option<std::time::Duration>,
    },

    #[error("Context overflow: {detail}")]
    ContextOverflow { detail: String },

    #[error("Network error: {0}")]
    Network(#[source] io::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[source] serde_json::Error),

    #[error("Provider '{0}' not configured")]
    NotConfigured(String),

    #[error("Provider returned empty response: {detail}")]
    EmptyResponse { detail: String },

    #[error("Incomplete stream: {detail}")]
    IncompleteStream { detail: String },

    /// A single response accumulated more thinking than the budget allows and
    /// was cut off mid-stream. Retryable: the stall is often transient (the
    /// model re-rolls its reasoning on the next attempt).
    #[error("Thinking block exceeds budget ({estimated_tokens} tokens > {budget})")]
    ThinkingOverflow { estimated_tokens: u32, budget: u32 },
}

impl ProviderError {
    /// Check if this error is transient and retryable.
    ///
    /// Modeled on pi-coding-agent's `_isRetryableError`:
    /// - Retryable: network errors, rate limits (429), server errors (5xx), timeouts,
    ///   overloaded, serialization failures, empty responses
    /// - Non-retryable: context overflow (handled by compaction), billing/quota errors,
    ///   provider not configured
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            // Context overflow → compaction, not retry
            ProviderError::ContextOverflow { .. } => false,

            // Provider not configured → user must fix config
            ProviderError::NotConfigured(_) => false,

            // Network errors are always retryable
            ProviderError::Network(_) => true,

            // Serialization errors may be transient (e.g. truncated response)
            ProviderError::Serialization(_) => true,

            // Empty response is retryable
            ProviderError::EmptyResponse { .. } => true,

            // Incomplete stream is retryable (matches fantasy's IncompleteStreamError)
            ProviderError::IncompleteStream { .. } => true,

            // Mid-stream thinking cutoff is retryable (the model re-rolls)
            ProviderError::ThinkingOverflow { .. } => true,

            // HTTP errors: classify by status code and body content
            ProviderError::Http { status, body, .. } => {
                // Billing/quota errors are NOT retryable (pi: _isNonRetryableProviderLimitError)
                let body_lower = body.to_lowercase();
                if Self::is_billing_error(&body_lower) {
                    return false;
                }
                // Context overflow via HTTP is NOT retryable
                if is_context_overflow(*status, body) {
                    return false;
                }
                // Transient 4xx: the server reported a temporary condition inside
                // a 400-class response (e.g. llama.cpp "Resource temporarily
                // unavailable"). Only 400/425 need the body check — 408/409/429
                // are retryable unconditionally below.
                if matches!(*status, 400 | 425) && Self::is_transient_body(&body_lower) {
                    return true;
                }
                // Rate limits and server errors are retryable
                // 429 (rate limit), 5xx (server errors), 408/409 (timeout/conflict)
                matches!(*status, 408 | 409 | 429 | 500..=599)
            }
        }
    }

    /// Check if error body text indicates a transient condition (retryable).
    ///
    /// Narrow patterns only: a genuine 400 ("invalid request") matches none of
    /// these and stays non-retryable. The 3-strike retry cap bounds the damage
    /// if a provider embeds transient wording in a permanent error.
    fn is_transient_body(body_lower: &str) -> bool {
        // "temporarily unavailable" subsumes "resource temporarily unavailable".
        body_lower.contains("temporarily unavailable")
            || body_lower.contains("os error 11")
            || body_lower.contains("eagain")
    }

    /// Check if error body text indicates a billing/quota limit (non-retryable).
    /// Modeled on pi-coding-agent's `_isNonRetryableProviderLimitError`.
    fn is_billing_error(body_lower: &str) -> bool {
        matches!(
            body_lower,
            s if s.contains("gousagelimiterror")
                || s.contains("freeusagelimiterror")
                || s.contains("monthly usage limit")
                || s.contains("available balance")
                || s.contains("insufficient_quota")
                || s.contains("out of budget")
                || s.contains("quota exceeded")
                || s.contains("billing")
        )
    }
}

/// Check if an HTTP error indicates a context window overflow.
///
/// Strategy (ordered by reliability):
/// 1. Parse JSON body and check `error.type` — stable, versioned identifier.
/// 2. Check HTTP 413 status — standard "Payload Too Large".
/// 3. Substring match on body text — fallback for providers that don't follow
///    the `OpenAI` error schema or use different type values.
#[must_use]
pub fn is_context_overflow(status: u16, body: &str) -> bool {
    // 1. Try to parse structured error and check `error.type`
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(error_type) = val
            .get("error")
            .and_then(|e| e.get("type"))
            .and_then(|t| t.as_str())
    {
        let context_overflow_types = [
            "exceed_context_size_error",
            "context_length_exceeded",
            "invalid_request_error", // OpenAI uses this for context overflow
        ];
        if context_overflow_types.contains(&error_type) {
            // When we have a structured type, also verify the message mentions
            // context/tokens to avoid false positives on other invalid_request errors.
            if error_type == "invalid_request_error" {
                let body_lower = body.to_lowercase();
                if has_context_overflow_text(&body_lower) {
                    return true;
                }
            } else {
                return true;
            }
        }
    }

    // 2. HTTP 413 is always context overflow
    if status == 413 {
        return true;
    }

    // 3. Fallback: substring match on body text
    let body_lower = body.to_lowercase();
    has_context_overflow_text(&body_lower)
}

/// Substring patterns that indicate context overflow in error messages.
fn has_context_overflow_text(body_lower: &str) -> bool {
    let overflow_patterns = [
        "context window",
        "max tokens",
        "too long",
        "input is too long",
        "maximum context length",
        "exceeds context",
        "context length",
        "token limit",
        "context size",
    ];
    overflow_patterns.iter().any(|p| body_lower.contains(p))
}
