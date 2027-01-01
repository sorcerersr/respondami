//! Key handler chain pattern with composable layers.
//!
//! Each application state composes layers instead of implementing logic from scratch:
//! - `InputLayer` — character insertion, cursor movement, editing
//! - `NavigationLayer` — Up/Down/j/k/Tab list navigation
//! - `StateTransitionLayer` — Enter, Esc, Ctrl+C state transitions
//! - `ModalLayer` — modal-aware global shortcuts
//!
//! The top-level `handle_key_event()` is a thin dispatcher that:
//! 1. Runs truly global shortcuts (Ctrl+D)
//! 2. Cancels in-flight compaction on Esc/Ctrl+C
//! 3. Runs autocomplete handling (when active in appropriate states)
//! 4. Delegates to the state-specific handler via `StateHandler` enum

mod command_palette;
mod compact_keep_prompt;
pub(crate) mod export_dialog;
mod global;
mod help_popup;
mod idle;
mod init_popup;
pub mod layers;
mod model_select;
mod session_select;
mod theme_dialog;
mod token_stats;

#[cfg(test)]
mod command_palette_tests;

#[cfg(test)]
mod export_dialog_tests;
#[cfg(test)]
mod idle_tests;

#[cfg(test)]
mod mod_tests;

#[cfg(test)]
mod model_select_tests;

#[cfg(test)]
mod theme_dialog_tests;

use async_trait::async_trait;
use crossterm::event::KeyEvent;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::tui::{App, AppState, AutocompleteMode};

/// The character a key event types, or `None` if a modifier other than
/// SHIFT or ALT-alone is present.
///
/// Char arms that accept any modifier swallow Ctrl+<char> as literal input
/// (Ctrl+W inserts `w` instead of deleting a word, Ctrl+O/Ctrl+T type into
/// the palette filter, ...). Every `Char(c)` arm that inserts text or uses
/// the char as a shortcut should go through this helper instead.
///
/// Contract: `NONE`, `SHIFT`, and `ALT`-alone are accepted; any combination
/// involving `CONTROL` is rejected (including `CONTROL` + `ALT`, per the
/// `ctrl_alt_k_does_not_navigate` test). Terminals that report `AltGr` as
/// `ALT` alone therefore keep typing `@`, `|`, `~`, `€` and friends
/// (review M-13/pass-13). Windows crossterm reports `AltGr` as `CONTROL | ALT`
/// and is NOT covered — those layouts lose the characters (review L-4/pass-16).
pub(crate) fn plain_char(key: &KeyEvent) -> Option<char> {
    use crossterm::event::KeyModifiers;
    match key.code {
        crossterm::event::KeyCode::Char(c)
            if matches!(
                key.modifiers,
                KeyModifiers::NONE | KeyModifiers::SHIFT | KeyModifiers::ALT
            ) =>
        {
            Some(c)
        }
        _ => None,
    }
}

/// Trait for handling key events in a specific application state.
///
/// Returns `true` if the application should quit, `false` otherwise.
#[async_trait(?Send)]
pub trait KeyHandler {
    async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool>;
}

/// Result of processing a key event in the early-return gateway layers.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyEventResult {
    /// The event caused a quit; the app should terminate.
    Quit,
    /// The event was consumed; stop processing.
    Handled,
    /// The event was not handled; propagate to the next layer.
    Unhandled,
}

/// Enum mapping each `AppState` to its corresponding handler.
///
/// This avoids trait objects and keeps dispatch fast and simple.
#[derive(Debug)]
pub enum StateHandler {
    Idle,
    SessionSelect,
    InitPopup,
    CommandPalette,
    HelpPopup,
    TokenStats,
    CompactKeepPrompt,
    ModelSelect,
    ThemeDialog,
    ExportDialog,
}

impl StateHandler {
    /// Dispatch to the appropriate handler.
    ///
    /// # Errors
    ///
    /// - Hook execution errors (exit code != 0).
    /// - Agent streaming errors during compaction.
    pub async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool> {
        match self {
            StateHandler::Idle => idle::IdleHandler.handle(app, key, terminal).await,
            StateHandler::SessionSelect => {
                session_select::SessionSelectHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::InitPopup => {
                init_popup::InitPopupHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::CommandPalette => {
                command_palette::CommandPaletteHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::HelpPopup => {
                help_popup::HelpPopupHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::TokenStats => {
                token_stats::TokenStatsHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::CompactKeepPrompt => {
                compact_keep_prompt::CompactKeepPromptHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::ModelSelect => {
                model_select::ModelSelectHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::ThemeDialog => {
                theme_dialog::ThemeDialogHandler
                    .handle(app, key, terminal)
                    .await
            }
            StateHandler::ExportDialog => {
                export_dialog::ExportDialogHandler
                    .handle(app, key, terminal)
                    .await
            }
        }
    }
}

/// Thin dispatcher that delegates to the appropriate handler chain.
///
/// While a background compaction is running, Esc/Ctrl+C transitions to
/// Idle so the main loop's cancel branch aborts the task and rolls back
/// any pending turn.
///
/// # Errors
///
/// - Hook execution errors (exit code != 0).
/// - Agent streaming errors during compaction.
pub async fn handle_key_event(
    app: &mut App,
    key: &KeyEvent,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
) -> anyhow::Result<bool> {
    // 1. Truly global shortcuts (Ctrl+D only)
    match global::handle_global_shortcuts(app, key, terminal).await? {
        KeyEventResult::Quit => return Ok(true),
        KeyEventResult::Handled => return Ok(false),
        KeyEventResult::Unhandled => {}
    }

    // 2. Cancel in-flight compaction on Esc / Ctrl+C (also clears an open
    //    autocomplete; the main loop performs the abort + rollback).
    if app.modal.state == AppState::Compacting
        && (key.code == crossterm::event::KeyCode::Esc
            || (key.code == crossterm::event::KeyCode::Char('c')
                && key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)))
    {
        app.editor.autocomplete_mode = AutocompleteMode::None;
        app.modal.state = AppState::Idle;
        return Ok(false);
    }

    // 3. Modal-aware global shortcuts (blocked when modal is open)
    let modal_layer = layers::ModalLayer::new();
    match modal_layer.handle(app, key)? {
        KeyEventResult::Quit => return Ok(true),
        KeyEventResult::Handled => return Ok(false),
        KeyEventResult::Unhandled => {}
    }

    // 4. Autocomplete handling (only in Idle state)
    if handle_autocomplete(app, key)? {
        return Ok(false);
    }

    // 5. State-specific handler
    let handler = app.current_handler();
    handler.handle(app, key, terminal).await
}

/// Handle autocomplete when it's active.
/// Returns `true` if autocomplete handled the key and the event loop should return early.
///
/// Only active in Idle state (H-3): in any other state the key must reach the
/// state handler untouched — an invisible popup must never steal keys or
/// mutate the input buffer.
pub(crate) fn handle_autocomplete(app: &mut App, key: &KeyEvent) -> anyhow::Result<bool> {
    if app.modal.state != AppState::Idle {
        return Ok(false);
    }

    // Clone data to avoid borrow conflict with mutable app reference.
    let skill_data = match &app.editor.autocomplete_mode {
        AutocompleteMode::Skill {
            matches,
            selected,
            scroll_offset,
        } if !matches.is_empty() => Some((matches.clone(), *selected, *scroll_offset)),
        _ => None,
    };
    if let Some((matches, selected, scroll_offset)) = skill_data {
        return crate::tui::autocomplete::handle_skill_autocomplete(
            app,
            key,
            &matches,
            &selected,
            &scroll_offset,
        );
    }

    // File autocomplete — only when non-empty.
    let file_data = match &app.editor.autocomplete_mode {
        AutocompleteMode::File {
            matches,
            selected,
            scroll_offset,
            show_hidden,
        } if !matches.is_empty() => {
            Some((matches.clone(), *selected, *scroll_offset, *show_hidden))
        }
        _ => None,
    };
    if let Some((matches, selected, scroll_offset, show_hidden)) = file_data {
        return crate::tui::autocomplete::handle_file_autocomplete(
            app,
            key,
            &matches,
            &selected,
            &scroll_offset,
            &show_hidden,
        );
    }

    Ok(false)
}
