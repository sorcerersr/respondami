//! UI shortcuts that are safe to invoke during streaming.
//!
//! Extracted from `ModalLayer` so both the normal key handler chain and the
//! streaming event loop in `process_agent_events()` can share the same logic.
//!
//! These shortcuts are pure UI operations — they don't touch the agent loop
//! or modify any state that would interfere with LLM work:
//! - `F1` — open help popup (refused while working — see H-2)
//! - `Ctrl+O` / `Ctrl+/` — toggle thinking/reasoning display
//! - `Ctrl+T` — toggle tool output expand/collapse
//! - `Ctrl+M` — toggle work mode (sdd ⇄ normal)
//! - `Ctrl+R` — cycle reasoning effort (none → … → max → none)

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::tui::{App, AppState};

/// Handle UI shortcuts that are safe during streaming.
///
/// Returns `true` if the key was handled, `false` otherwise.
///
/// # Errors
///
/// Never: config persistence failures are logged and swallowed (review
/// finding M-20), so the `Result` is kept only for signature stability.
pub fn handle_ui_shortcuts(app: &mut App, key: &KeyEvent) -> anyhow::Result<bool> {
    // F1 — open help popup. Refused while working (H-2): flipping the state
    // mid-turn would disable cooperative cancellation (the cancel gate in
    // `process_agent_events` requires `is_working()`), and mid-compaction it
    // would trip the main loop's abort branch and kill the background task.
    if key.code == KeyCode::F(1) {
        if app.is_working() {
            return Ok(true);
        }
        app.modal.state = AppState::HelpPopup;
        return Ok(true);
    }

    // Ctrl+O or Ctrl+/: toggle reasoning visibility
    let is_reasoning_toggle = (key.code == KeyCode::Char('o') || key.code == KeyCode::Char('/'))
        && key.modifiers.contains(KeyModifiers::CONTROL);
    if is_reasoning_toggle {
        app.config.thinking_display = app.config.thinking_display.toggle();
        app.chat.auto_scroll = true;
        // A persistence failure must not kill the app (review finding M-20):
        // the in-memory toggle still applies; log and continue.
        if let Err(e) = app.save_config() {
            tracing::warn!("Failed to persist thinking display toggle: {e}");
        }
        return Ok(true);
    }

    // Ctrl+T: toggle all tool call output expand/collapse
    let is_expand_toggle =
        key.code == KeyCode::Char('t') && key.modifiers.contains(KeyModifiers::CONTROL);
    if is_expand_toggle {
        app.toggle_all_tool_output();
        if let Err(e) = app.save_config() {
            tracing::warn!("Failed to persist tool output toggle: {e}");
        }
        return Ok(true);
    }

    // Ctrl+M: toggle work mode (sdd ⇄ normal). A policy for future turns only;
    // it never touches the currently-active skill. `toggle_mode` persists.
    let is_mode_toggle =
        key.code == KeyCode::Char('m') && key.modifiers.contains(KeyModifiers::CONTROL);
    if is_mode_toggle {
        app.toggle_mode();
        return Ok(true);
    }

    // Ctrl+R: cycle the reasoning-effort level. Applies to future requests
    // only (the next request picks the new level up); a persistence failure
    // is logged and the in-memory change is kept.
    let is_thinking_cycle =
        key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL);
    if is_thinking_cycle {
        app.config.config.thinking_level = app.config.config.thinking_level.next();
        if let Err(e) = app.save_config() {
            tracing::warn!("Failed to persist thinking level: {e}");
        }
        return Ok(true);
    }

    Ok(false)
}
