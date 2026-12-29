//! `CommandPalette` handler — composed from `NavigationLayer` and `StateTransitionLayer`.
//!
//! Handles:
//! - List navigation (Up/Down/j/k/Tab/Shift+Tab)
//! - Enter (execute selected command), Esc (dismiss, restore input)
//! - Backspace (remove from filter), Ctrl+C (clear query)
//! - Ctrl+D (quit)

use async_trait::async_trait;
use crossterm::event::KeyEvent;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::tui::editor::fuzzy_match_palette_commands;
// Palette page size — single source of truth is
// `LayoutRenderer::PALETTE_MAX_VISIBLE` (review L-38).
use crate::tui::{App, AppState, LayoutRenderer};

use super::layers::{NavigationLayer, StateTransitionLayer, TransitionAction};
use super::{KeyHandler, plain_char};

/// Update scroll offset to keep the selected item visible.
pub(crate) fn update_scroll(app: &mut App, total: usize) {
    let selected = app.modal.command_palette_selected;
    let mut offset = app.modal.command_palette_scroll_offset;
    if selected >= offset + LayoutRenderer::PALETTE_MAX_VISIBLE {
        offset = selected - LayoutRenderer::PALETTE_MAX_VISIBLE + 1;
    } else if selected < offset {
        offset = selected;
    }
    app.modal.command_palette_scroll_offset =
        offset.min(total.saturating_sub(LayoutRenderer::PALETTE_MAX_VISIBLE));
}

/// Handler for the command palette modal.
#[derive(Debug)]
pub struct CommandPaletteHandler;

#[async_trait(?Send)]
impl KeyHandler for CommandPaletteHandler {
    async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool> {
        // Compute matches once — stored in ModalState for all closures to read
        app.modal.command_palette_matches = fuzzy_match_palette_commands(
            &app.modal.command_palette_query,
            LayoutRenderer::PALETTE_MAX_VISIBLE,
        );

        // 1. State transitions
        let mut transitions = StateTransitionLayer::new()
            .with_enter(Box::new(|app| {
                let matches = &app.modal.command_palette_matches;
                if matches.get(app.modal.command_palette_selected).is_some() {
                    // Restore input before executing
                    app.editor.input_buffer = app.modal.command_palette_preserved_input.clone();
                    app.editor.cursor_pos = app.modal.command_palette_preserved_cursor;
                    app.modal.state = AppState::Idle;
                    TransitionAction::Send
                } else {
                    // No match — just dismiss
                    app.editor.input_buffer = app.modal.command_palette_preserved_input.clone();
                    app.editor.cursor_pos = app.modal.command_palette_preserved_cursor;
                    app.modal.state = AppState::Idle;
                    TransitionAction::None
                }
            }))
            .with_esc(Box::new(|app| {
                app.editor.input_buffer = app.modal.command_palette_preserved_input.clone();
                app.editor.cursor_pos = app.modal.command_palette_preserved_cursor;
                app.modal.state = AppState::Idle;
            }))
            .with_ctrl_c(Box::new(|app| {
                app.modal.command_palette_query.clear();
                app.modal.command_palette_selected = 0;
                app.modal.command_palette_scroll_offset = 0;
            }));

        if let Some(action) = transitions.handle(app, key) {
            match action {
                TransitionAction::Send => {
                    if let Some((_, cmd)) = app
                        .modal
                        .command_palette_matches
                        .get(app.modal.command_palette_selected)
                    {
                        // `compact` opens the keep-N prompt instead of running immediately.
                        if cmd.id == "compact" {
                            app.modal.compact_keep_input = "1".to_string();
                            app.modal.state = AppState::CompactKeepPrompt;
                            return Ok(false);
                        }
                        // A command failure (e.g. provider config error) must not
                        // kill the app (review finding M-20): surface it as a
                        // system message. `Ok(true)` is the quit signal and is
                        // propagated so `/quit` from the palette still exits.
                        match crate::commands::execute_palette_command(app, cmd.id, terminal).await
                        {
                            Ok(quit) => return Ok(quit),
                            Err(e) => {
                                app.add_system_message(&format!("⚠ Command failed: {e}"));
                                app.chat.auto_scroll = true;
                                return Ok(false);
                            }
                        }
                    }
                    return Ok(false);
                }
                TransitionAction::RunTurnWithInput(_) => {
                    unreachable!("CommandPalette never runs turn with input")
                }
                TransitionAction::StartAgentsMdInterview => {
                    unreachable!("CommandPalette never starts the AGENTS.md interview")
                }
                TransitionAction::None => return Ok(false),
            }
        }

        // 2. Navigation
        let matches_len = app.modal.command_palette_matches.len();
        let selected_before = app.modal.command_palette_selected;
        let mut navigation = NavigationLayer::new(
            Box::new(move |_| matches_len),
            Box::new(|app| app.modal.command_palette_selected),
            Box::new(|app, idx| {
                app.modal.command_palette_selected = idx;
            }),
        );

        if navigation.handle(app, key)? {
            return Ok(false);
        }
        update_scroll(app, matches_len);

        // 3. Input (filter text). Vim nav chars are consumed by the
        // navigation layer above (review H-1/pass-15, M-1/pass-16):
        // `NavigationLayer` returns a quit flag, not a consumed flag, so
        // the input section must exclude them *only when the selection
        // actually moved* — otherwise `k`/`j` would both navigate and
        // pollute the filter (and reset the selection to 0), while an
        // unconditional exclusion would make those chars untypeable in the
        // filter at all.
        let nav_consumed = matches!(key.code, crossterm::event::KeyCode::Char('k' | 'j'))
            && plain_char(key).is_some()
            && app.modal.command_palette_selected != selected_before;
        if let Some(c) = plain_char(key).filter(|_| !nav_consumed) {
            app.modal.command_palette_query.push(c);
            app.modal.command_palette_selected = 0;
            app.modal.command_palette_scroll_offset = 0;
        } else if key.code == crossterm::event::KeyCode::Backspace {
            app.modal.command_palette_query.pop();
            app.modal.command_palette_selected = 0;
            app.modal.command_palette_scroll_offset = 0;
        }

        Ok(false)
    }
}
