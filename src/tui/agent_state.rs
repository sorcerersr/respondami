//! Agent streaming state — in-flight tokens, pending tool calls, token tracking.
//!
//! Tracks `streaming_content` (accumulated token text), `pending_tool_calls` and
//! `pending_tool_call_ids` (tool calls being accumulated during streaming), and
//! `TokenRateTracker` for instant/average token rate display.

use std::collections::HashMap;

use super::agent_event::PartialToolCall;
use crate::context::TokenRateTracker;

/// Agent streaming state: in-flight tokens, pending tool calls, token tracking.
#[derive(Debug)]
pub struct AgentState {
    pub streaming_content: String,
    pub pending_tool_calls: Vec<PartialToolCall>,
    pub pending_tool_call_ids: HashMap<String, usize>,
    /// Set when the current turn executed at least one tool call. Unlike
    /// `pending_tool_call_ids` (in-flight only, emptied by `ToolCallDone`),
    /// this survives to `Done(Ok)` so the text-loop detector can treat a
    /// tool-bearing turn as progress (review H-1/pass-5). Cleared by
    /// `start_streaming`.
    pub tool_activity_this_turn: bool,
    pub tracker: TokenRateTracker,
    /// The user message that triggered the current streaming turn.
    /// Used for fallback token estimation during streaming.
    pub current_user_message: Option<String>,
}

impl AgentState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            streaming_content: String::new(),
            pending_tool_calls: Vec::new(),
            pending_tool_call_ids: HashMap::new(),
            tool_activity_this_turn: false,
            tracker: TokenRateTracker::new(),
            current_user_message: None,
        }
    }
}

impl Default for AgentState {
    fn default() -> Self {
        Self::new()
    }
}
