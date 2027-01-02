//! Session data types — JSONL entry formats and serialization.
//!
//! Defines `SessionEntry` (tagged enum for JSONL persistence), `AgentMessage`,
//! `ToolCall`, `Usage`, `RequestTokenUsage`, and `TokenRateEntry`. All types
//! derive `Serialize`/`Deserialize` for JSONL round-tripping.

use serde::{Deserialize, Serialize};

use crate::image::ImageContent;

/// The session file format version written by [`SessionEntry::new_session`].
///
/// Version 2 adds tool outcome flags (`has_error`/`cancelled`/`rtk_original`),
/// `Display` entries, and usage snapshots. `load_session` rejects files with
/// a lower version (they are no longer supported); the session list keeps
/// showing them.
pub const SESSION_FORMAT_VERSION: u32 = 2;

/// A session entry stored in JSONL format.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SessionEntry {
    #[serde(rename = "session")]
    Session {
        version: u32,
        id: String,
        timestamp: String,
        cwd: String,
        model: String,
        context_window: u32,
        /// Skills that have been activated in this session.
        #[serde(default)]
        activated_skills: Vec<String>,
    },
    #[serde(rename = "message")]
    Message {
        id: String,
        parent_id: Option<String>,
        /// Subagent transcript tag: the parent `agent` tool call's
        /// `tool_call_id`. `None` for main-conversation messages. `#[serde(default)]`
        /// keeps old sessions (without the field) valid.
        #[serde(default)]
        subagent_id: Option<String>,
        timestamp: String,
        message: AgentMessage,
    },
    #[serde(rename = "compaction")]
    Compaction {
        id: String,
        parent_id: Option<String>,
        /// Subagent transcript tag (see `Message::subagent_id`). `None` for
        /// main-conversation compaction.
        #[serde(default)]
        subagent_id: Option<String>,
        timestamp: String,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u32,
        /// Number of messages removed by the compaction. Session-schema
        /// only: defaulted for old files so the reloaded notice can show
        /// the real count (L-6).
        #[serde(default)]
        messages_removed: u32,
        /// Tokens reclaimed by the compaction (`tokens_before - tokens_after`).
        /// Session-schema only: the reloaded notice shows the same savings
        /// number as the live one (M-1). Defaulted for old files.
        #[serde(default)]
        tokens_saved: u32,
    },
    #[serde(rename = "model_change")]
    ModelChange {
        id: String,
        parent_id: Option<String>,
        timestamp: String,
        model: String,
        context_window: u32,
    },
    #[serde(rename = "custom")]
    Custom {
        custom_type: String,
        data: serde_json::Value,
    },
    /// Display-only entry: a hook box or skill-activation banner that
    /// rendered live. Never enters the LLM context (see
    /// `build_context_from_entries`).
    #[serde(rename = "display")]
    Display {
        id: String,
        parent_id: Option<String>,
        timestamp: String,
        kind: DisplayKind,
    },
}

/// The kind of a display-only [`SessionEntry::Display`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DisplayKind {
    /// A hook execution box (stdout/stderr captured for replay).
    Hook {
        event: crate::hooks::HookEvent,
        hook_name: String,
        success: bool,
        stdout: String,
        stderr: String,
        tool_name: Option<String>,
    },
    /// A skill-activation banner.
    SkillActivation { skill_name: String },
}

/// A structured content block within an assistant message.
///
/// Replaces the flat `content`/`reasoning`/`tool_calls` model with a unified
/// array. Each block is a first-class element that is persisted in JSONL,
/// restored to LLM context on resume, and included in compaction summaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Visible text content.
    Text { text: String },
    /// Thinking/reasoning content (hidden by default in TUI).
    Thinking { thinking: String },
    /// A tool call.
    ToolCall { tool_call: ToolCall },
}

/// A message within the agent conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role")]
pub enum AgentMessage {
    #[serde(rename = "system")]
    System { content: String },
    #[serde(rename = "user")]
    User {
        content: String,
        /// Behind-the-scenes re-prompt (compaction continuation, Stop-hook
        /// or loop-recovery restart): sent to the model and kept in history,
        /// but hidden on resume to match the live view, which never showed
        /// a bubble for it. Omitted from JSONL when `false`.
        #[serde(default, skip_serializing_if = "is_false")]
        reprompt: bool,
    },
    #[serde(rename = "assistant")]
    Assistant {
        /// Structured content blocks (text, thinking, tool calls).
        content: Vec<ContentBlock>,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    #[serde(rename = "tool")]
    Tool {
        tool_call_id: String,
        tool_name: String,
        tool_arguments: serde_json::Value,
        result: String,
        /// Normalized image payloads returned by the tool (only the `read`
        /// tool populates this). Re-injected as a synthetic user message at the
        /// wire (`OpenAI` completions can't carry images in tool results).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageContent>,
        /// Whether the tool call errored. Session-schema only: skipped when
        /// false so live-context serialization (and `HistoryGuard` digests)
        /// stay byte-identical.
        #[serde(default, skip_serializing_if = "is_false")]
        has_error: bool,
        /// Whether the tool call was cancelled by the user (Esc). Session-schema
        /// only; skipped when false (see `has_error`).
        #[serde(default, skip_serializing_if = "is_false")]
        cancelled: bool,
        /// The pre-rewrite command when RTK rewrote a bash command. Persisted
        /// only when present so the reloaded card shows the original.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rtk_original: Option<String>,
    },
}

/// `skip_serializing_if` helper for the Tool entry's boolean flags.
fn is_false(value: &bool) -> bool {
    !*value
}

/// A tool call made by the assistant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Token usage from an LLM response.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// Token usage for a single request (input = prompt, output = completion).
///
/// Supports the max+delta accumulation pattern from zed:
/// - Within a single request: takes the max of each field (deduplicates
///   repeated SSE usage events)
/// - Between requests: only adds the delta to cumulative totals
///
/// The `estimated` flag is set to `true` when using fallback estimation
/// (len/4 heuristic) during streaming, and cleared when real Usage events
/// arrive.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct RequestTokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    #[serde(default)]
    pub estimated: bool,
}

impl RequestTokenUsage {
    #[must_use]
    pub fn total(&self) -> u32 {
        self.input_tokens + self.output_tokens
    }

    /// Compute the delta between two usage snapshots.
    /// Returns zero for fields where the new value is smaller (safety).
    #[must_use]
    pub fn delta(&self, previous: &Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(previous.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(previous.output_tokens),
            estimated: false,
        }
    }
}

/// Per-turn token rate snapshot saved to session JSONL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRateEntry {
    pub tokens: u32,
    pub seconds: f64,
}

/// Cumulative and current token-usage snapshot for status-bar restore.
///
/// Saved to session JSONL at turn end and compaction boundaries, so resume
/// restores the status-bar counters exactly (no recompute needed).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub cumulative_input: u32,
    pub cumulative_output: u32,
    pub current_input: u32,
    pub current_output: u32,
}

impl TokenRateEntry {
    #[must_use]
    pub fn new(tokens: u32, seconds: f64) -> Self {
        Self { tokens, seconds }
    }
}

impl SessionEntry {
    /// Create a new session header entry.
    #[must_use]
    pub fn new_session(
        id: String,
        timestamp: String,
        cwd: String,
        model: String,
        context_window: u32,
    ) -> Self {
        SessionEntry::Session {
            version: SESSION_FORMAT_VERSION,
            id,
            timestamp,
            cwd,
            model,
            context_window,
            activated_skills: Vec::new(),
        }
    }

    /// Create a new message entry.
    #[must_use]
    pub fn new_message(parent_id: Option<String>, message: AgentMessage) -> Self {
        SessionEntry::Message {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id,
            subagent_id: None,
            timestamp: chrono::Utc::now().to_rfc3339(),
            message,
        }
    }

    /// Create a new subagent-transcript message entry (tagged with the parent
    /// `agent` tool call's `tool_call_id`).
    #[must_use]
    pub fn new_subagent_message(
        subagent_id: String,
        parent_id: Option<String>,
        message: AgentMessage,
    ) -> Self {
        SessionEntry::Message {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id,
            subagent_id: Some(subagent_id),
            timestamp: chrono::Utc::now().to_rfc3339(),
            message,
        }
    }

    /// Create a new compaction entry.
    #[must_use]
    pub fn new_compaction(
        parent_id: Option<String>,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u32,
    ) -> Self {
        Self::new_compaction_with_count(parent_id, summary, first_kept_entry_id, tokens_before, 0)
    }

    /// Create a compaction entry with a persisted removed-message count.
    ///
    /// The count is persisted so the reloaded notice shows the real number
    /// (L-6).
    #[must_use]
    pub fn new_compaction_with_count(
        parent_id: Option<String>,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u32,
        messages_removed: u32,
    ) -> Self {
        SessionEntry::Compaction {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id,
            subagent_id: None,
            timestamp: chrono::Utc::now().to_rfc3339(),
            summary,
            first_kept_entry_id,
            tokens_before,
            messages_removed,
            tokens_saved: 0,
        }
    }

    /// Create a new subagent-transcript compaction entry (tagged with the
    /// parent `agent` tool call's `tool_call_id`).
    #[must_use]
    pub fn new_subagent_compaction(
        subagent_id: String,
        parent_id: Option<String>,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u32,
    ) -> Self {
        SessionEntry::Compaction {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id,
            subagent_id: Some(subagent_id),
            timestamp: chrono::Utc::now().to_rfc3339(),
            summary,
            first_kept_entry_id,
            tokens_before,
            messages_removed: 0,
            tokens_saved: 0,
        }
    }

    /// Create a new model change entry.
    #[must_use]
    pub fn new_model_change(parent_id: Option<String>, model: String, context_window: u32) -> Self {
        SessionEntry::ModelChange {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id,
            timestamp: chrono::Utc::now().to_rfc3339(),
            model,
            context_window,
        }
    }

    /// Create a custom entry (e.g. token-rate snapshots).
    #[must_use]
    pub fn new_custom(custom_type: String, data: serde_json::Value) -> Self {
        SessionEntry::Custom { custom_type, data }
    }

    /// Create a new display-only entry (hook box / skill-activation banner).
    #[must_use]
    pub fn new_display(parent_id: Option<String>, kind: DisplayKind) -> Self {
        SessionEntry::Display {
            id: uuid::Uuid::new_v4().to_string(),
            parent_id,
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
        }
    }

    /// Get the entry ID.
    #[must_use]
    pub fn id(&self) -> String {
        match self {
            SessionEntry::Session { id, .. }
            | SessionEntry::Message { id, .. }
            | SessionEntry::Compaction { id, .. }
            | SessionEntry::ModelChange { id, .. }
            | SessionEntry::Display { id, .. } => id.clone(),
            SessionEntry::Custom { .. } => String::new(),
        }
    }

    /// Get the parent ID.
    #[must_use]
    pub fn parent_id(&self) -> Option<String> {
        match self {
            SessionEntry::Session { .. } | SessionEntry::Custom { .. } => None,
            SessionEntry::Message { parent_id, .. }
            | SessionEntry::Compaction { parent_id, .. }
            | SessionEntry::ModelChange { parent_id, .. }
            | SessionEntry::Display { parent_id, .. } => parent_id.clone(),
        }
    }

    /// Get the subagent transcript tag (the parent `agent` tool call's
    /// `tool_call_id`). `None` for main-conversation entries and for variants
    /// that carry no transcript (`Session`, `ModelChange`, `Custom`).
    #[must_use]
    pub fn subagent_id(&self) -> Option<&str> {
        match self {
            SessionEntry::Message { subagent_id, .. }
            | SessionEntry::Compaction { subagent_id, .. } => subagent_id.as_deref(),
            SessionEntry::Session { .. }
            | SessionEntry::ModelChange { .. }
            | SessionEntry::Custom { .. }
            | SessionEntry::Display { .. } => None,
        }
    }
}

impl AgentMessage {
    /// Create a system message.
    #[must_use]
    pub fn system(content: String) -> Self {
        AgentMessage::System { content }
    }

    /// Create a user message.
    #[must_use]
    pub fn user(content: String) -> Self {
        AgentMessage::User {
            content,
            reprompt: false,
        }
    }

    /// Create a behind-the-scenes re-prompt user message (see the
    /// `reprompt` field): persisted and sent to the model, hidden on
    /// resume display.
    #[must_use]
    pub fn user_reprompt(content: String) -> Self {
        AgentMessage::User {
            content,
            reprompt: true,
        }
    }

    /// Create an assistant message from structured content blocks.
    #[must_use]
    pub fn assistant_with_blocks(content: Vec<ContentBlock>, usage: Option<Usage>) -> Self {
        AgentMessage::Assistant { content, usage }
    }

    /// Create an assistant message from legacy separate fields.
    ///
    /// Converts `content`/`reasoning`/`tool_calls` into `Vec<ContentBlock>`.
    /// Thinking blocks come before text blocks to match streaming order.
    #[must_use]
    pub fn assistant(
        content: String,
        reasoning: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<Usage>,
    ) -> Self {
        let mut blocks = Vec::new();
        if !reasoning.is_empty() {
            blocks.push(ContentBlock::Thinking {
                thinking: reasoning,
            });
        }
        if !content.is_empty() {
            blocks.push(ContentBlock::Text { text: content });
        }
        for tc in tool_calls {
            blocks.push(ContentBlock::ToolCall { tool_call: tc });
        }
        AgentMessage::Assistant {
            content: blocks,
            usage,
        }
    }

    /// Create a tool result message.
    #[must_use]
    pub fn tool(
        tool_call_id: String,
        tool_name: String,
        tool_arguments: serde_json::Value,
        result: String,
        images: Vec<ImageContent>,
    ) -> Self {
        AgentMessage::Tool {
            tool_call_id,
            tool_name,
            tool_arguments,
            result,
            images,
            has_error: false,
            cancelled: false,
            rtk_original: None,
        }
    }

    /// Create a tool result message with the session-only outcome flags
    /// (error/cancelled/RTK original). Used by the session save path; the
    /// live context keeps using [`Self::tool`] so its serialization (and
    /// `HistoryGuard` digests) stay byte-identical.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the Tool variant's full field set"
    )]
    pub fn tool_with_flags(
        tool_call_id: String,
        tool_name: String,
        tool_arguments: serde_json::Value,
        result: String,
        images: Vec<ImageContent>,
        has_error: bool,
        cancelled: bool,
        rtk_original: Option<String>,
    ) -> Self {
        AgentMessage::Tool {
            tool_call_id,
            tool_name,
            tool_arguments,
            result,
            images,
            has_error,
            cancelled,
            rtk_original,
        }
    }

    /// Get the content string for display.
    /// For assistant messages, returns concatenated text blocks.
    #[must_use]
    pub fn content(&self) -> &str {
        match self {
            AgentMessage::System { content } => content,
            AgentMessage::User { content, .. } => content,
            AgentMessage::Tool { result, .. } => result,
            AgentMessage::Assistant {
                content: blocks, ..
            } => {
                // Return first text block's content, or empty string
                static EMPTY: &str = "";
                blocks
                    .iter()
                    .find_map(|b| {
                        if let ContentBlock::Text { text } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .unwrap_or(EMPTY)
            }
        }
    }

    /// Concatenate all text blocks.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            AgentMessage::Assistant {
                content: blocks, ..
            } => blocks
                .iter()
                .filter_map(|b| {
                    if let ContentBlock::Text { text } = b {
                        Some(text.as_str())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
            AgentMessage::System { content } | AgentMessage::User { content, .. } => {
                content.clone()
            }
            AgentMessage::Tool { result, .. } => result.clone(),
        }
    }

    /// Concatenate all thinking blocks.
    #[must_use]
    pub fn thinking(&self) -> String {
        match self {
            AgentMessage::Assistant {
                content: blocks, ..
            } => blocks
                .iter()
                .filter_map(|b| {
                    if let ContentBlock::Thinking { thinking } = b {
                        Some(thinking.as_str())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }

    /// Extract all tool calls from content blocks.
    #[must_use]
    pub fn tool_calls(&self) -> Vec<&ToolCall> {
        match self {
            AgentMessage::Assistant {
                content: blocks, ..
            } => blocks
                .iter()
                .filter_map(|b| {
                    if let ContentBlock::ToolCall { tool_call } = b {
                        Some(tool_call)
                    } else {
                        None
                    }
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Check if this assistant message has any thinking blocks.
    #[must_use]
    pub fn has_thinking(&self) -> bool {
        match self {
            AgentMessage::Assistant {
                content: blocks, ..
            } => blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Thinking { .. })),
            _ => false,
        }
    }

    /// Check if this assistant message has any tool call blocks.
    #[must_use]
    pub fn has_tool_calls(&self) -> bool {
        match self {
            AgentMessage::Assistant {
                content: blocks, ..
            } => blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolCall { .. })),
            _ => false,
        }
    }
}
