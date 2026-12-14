//! Tests for `SubagentState`'s per-subagent usage tracker.
//!
//! Rust guideline compliant 2026-12-12

use super::subagent_state::SubagentState;
use crate::session::RequestTokenUsage;

fn cancel_tx() -> tokio::sync::watch::Sender<bool> {
    tokio::sync::watch::channel(false).0
}

fn assert_default_tracker(usage: &RequestTokenUsage, msg: &str) {
    assert_eq!(usage.input_tokens, 0, "{msg}");
    assert_eq!(usage.output_tokens, 0, "{msg}");
    assert!(!usage.estimated, "{msg}");
}

#[test]
fn new_starts_with_default_tracker() {
    let state = SubagentState::new();
    assert_default_tracker(&state.current_request, "a fresh state starts empty");
}

#[test]
fn set_active_resets_tracker() {
    let mut state = SubagentState::new();
    // Simulate a previous subagent's leftover tracker state.
    state.current_request = RequestTokenUsage {
        input_tokens: 50_000,
        output_tokens: 1_000,
        estimated: false,
    };
    state.set_active("old-id".to_string(), "review".to_string(), 0, cancel_tx());
    assert_default_tracker(
        &state.current_request,
        "a fresh subagent must never inherit the previous one's tracker",
    );
}

#[test]
fn clear_preserves_tracker() {
    let mut state = SubagentState::new();
    state.set_active("id".to_string(), "research".to_string(), 1, cancel_tx());
    state.current_request = RequestTokenUsage {
        input_tokens: 2_000,
        output_tokens: 300,
        estimated: false,
    };
    state.clear();
    assert!(state.active.is_none());
    assert_eq!(state.last_card_index, Some(1));
    // The tracker survives `clear` (the child's final request state is
    // harmless; the next `set_active` resets it).
    assert_eq!(state.current_request.input_tokens, 2_000);
}
