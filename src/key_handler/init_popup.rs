//! `InitPopup` handler — composed from `NavigationLayer` and `StateTransitionLayer`.
//!
//! Handles:
//! - List navigation (Up/Down/j/k)
//! - Enter (confirm/cancel), Esc (dismiss)
//! - Ctrl+D (quit)

use async_trait::async_trait;
use crossterm::event::KeyEvent;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::tui::{App, AppState};

use super::KeyHandler;
use super::layers::{NavigationLayer, StateTransitionLayer, TransitionAction};

/// Handler for the init popup.
#[derive(Debug)]
pub struct InitPopupHandler;

#[async_trait(?Send)]
impl KeyHandler for InitPopupHandler {
    async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool> {
        // 1. State transitions
        let mut transitions = StateTransitionLayer::new()
            .with_enter(Box::new(|app| {
                if app.modal.popup_selection == 0 {
                    // Yes — generate AGENTS.md
                    app.modal.state = AppState::Idle;
                    app.add_user_message(crate::agents_md::GENERATE_CHAT_MESSAGE);
                    TransitionAction::RunTurnWithInput(
                        crate::agents_md::GENERATE_PROMPT.to_string(),
                    )
                } else {
                    // No — dismiss
                    app.modal.state = AppState::Idle;
                    TransitionAction::None
                }
            }))
            .with_esc(Box::new(|app| {
                app.modal.state = AppState::Idle;
            }));

        if let Some(action) = transitions.handle(app, key) {
            match action {
                TransitionAction::RunTurnWithInput(prompt) => {
                    // A launch failure (e.g. provider config error) must not kill
                    // the app (review finding M-20): surface it as a system
                    // message. The popup has already closed (state = Idle) by
                    // the time this runs.
                    // M-1 (review pass 8): propagate the quit signal — Ctrl+D
                    // during an init-popup turn must exit the app, not just
                    // abort the agent.
                    match crate::turn::run_turn_with_input(
                        app,
                        prompt,
                        None,
                        app.active_skills.clone(),
                        terminal,
                    )
                    .await
                    {
                        Ok(quit) => return Ok(quit),
                        Err(e) => {
                            app.add_system_message(&format!("⚠ Failed to start turn: {e}"));
                            app.chat.auto_scroll = true;
                        }
                    }
                    return Ok(false);
                }
                TransitionAction::Send => unreachable!("InitPopup never sends"),
                TransitionAction::None => return Ok(false),
            }
        }

        // 2. Navigation
        let mut navigation = NavigationLayer::new(
            Box::new(|_| 2usize), // Always 2 options: Yes/No
            Box::new(|app| app.modal.popup_selection),
            Box::new(|app, idx| {
                app.modal.popup_selection = idx;
            }),
        );

        if navigation.handle(app, key)? {
            return Ok(false);
        }

        Ok(false)
    }
}
