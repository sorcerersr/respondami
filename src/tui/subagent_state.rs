//! Active-subagent state for the TUI.
//!
//! While the `agent` tool's child run is in flight, the TUI holds the child's
//! cancel channel (Esc routes to the child, not the parent) and the card's
//! `chat_messages` index. The parent's cancel channel is untouched, so the
//! parent turn stays live while the subagent is cancelled.
//!
//! Rust guideline compliant 2026-10-26

use tokio::sync::watch;

use crate::session::RequestTokenUsage;

/// The active subagent (the `agent` tool's child run).
#[derive(Debug)]
pub struct ActiveSubagent {
    /// The subagent's id (the parent `agent` tool call's `tool_call_id`).
    pub id: String,
    /// The subagent's name (`review`, `research`).
    pub name: String,
    /// The card's index in `chat.chat_messages`.
    pub card_index: usize,
    /// The child's cancel channel. Esc is routed here while the subagent is
    /// active; the parent's cancel channel is untouched.
    pub cancel_tx: watch::Sender<bool>,
}

/// Subagent state: `Some` while a subagent is running.
#[derive(Debug, Default)]
pub struct SubagentState {
    pub active: Option<ActiveSubagent>,
    /// The most recent subagent card index.
    ///
    /// Kept after `clear()` so the parent's `ToolCallDone` can still finalize
    /// the card with its result string; the child's `Subagent{Done}` arrives
    /// first and clears `active`.
    pub last_card_index: Option<usize>,
    /// Per-subagent current-request usage (max within a request).
    ///
    /// Fed by the child's `Usage` events through the same max+delta pattern
    /// as the parent (`App::accumulate_usage_into`), so subagent tokens join
    /// `cumulative_usage`. Reset on every `set_active` — v1 has no parallel
    /// subagents, so a single tracker suffices — and on the child's
    /// `CompactionApplied` (the post-compaction prompt is a new segment).
    pub current_request: RequestTokenUsage,
}

impl SubagentState {
    /// Create empty state (no active subagent).
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: None,
            last_card_index: None,
            current_request: RequestTokenUsage::default(),
        }
    }

    /// Register an active subagent (replaces any previous one; v1 has no
    /// parallelism, so a previous active entry is a bug — it is overwritten).
    pub fn set_active(
        &mut self,
        id: String,
        name: String,
        card_index: usize,
        cancel_tx: watch::Sender<bool>,
    ) {
        self.active = Some(ActiveSubagent {
            id,
            name,
            card_index,
            cancel_tx,
        });
        self.last_card_index = Some(card_index);
        // A fresh subagent starts a fresh request cycle — never inherit the
        // previous subagent's tracker.
        self.current_request = RequestTokenUsage::default();
    }

    /// Clear the active subagent (the run finished). Keeps `last_card_index`
    /// so the parent's `ToolCallDone` can still finalize the card.
    pub fn clear(&mut self) {
        self.active = None;
    }
}
