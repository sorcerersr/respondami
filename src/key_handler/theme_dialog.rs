//! `ThemeDialog` handler — composed from `NavigationLayer` and `StateTransitionLayer`.
//!
//! Handles:
//! - List navigation (Up/Down/j/k)
//! - Enter (apply the highlighted theme: colors change immediately, the display
//!   name is persisted to `ui.theme`, and the dialog stays open), Esc (close)
//! - Ctrl+D (quit)

use async_trait::async_trait;
use crossterm::event::KeyEvent;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::tui::{App, AppState};

use super::KeyHandler;
use super::layers::{NavigationLayer, StateTransitionLayer, TransitionAction};

/// Apply the highlighted theme: swap the live colors, persist the display name
/// to `ui.theme`, and keep the dialog open. Errored entries are not selectable.
pub(crate) fn do_apply_theme(app: &mut App) {
    let Some(entry) = app.modal.theme_entries.get(app.modal.theme_index) else {
        return;
    };
    if !entry.is_selectable() {
        return;
    }
    if let Some(theme) = entry.theme.clone() {
        app.theme = theme;
    }
    // Only rewrite the config when the selection actually differs from the
    // stored value — previewing the same theme repeatedly must not trigger a
    // full config rewrite (and fsync) per keypress.
    if app.config.config.ui.theme.as_deref() != Some(entry.name.as_str()) {
        app.config.config.ui.theme = Some(entry.name.clone());
        if let Err(e) = app.save_config() {
            tracing::warn!("Failed to persist theme selection: {e}");
        }
    }
}

/// Close the theme dialog: return to Idle. Closing changes nothing beyond the
/// live colors already applied, so no system message is emitted.
pub(crate) fn do_cancel_theme_dialog(app: &mut App) {
    app.modal.state = AppState::Idle;
}

/// Handler for the theme dialog modal.
#[derive(Debug)]
pub struct ThemeDialogHandler;

#[async_trait(?Send)]
impl KeyHandler for ThemeDialogHandler {
    async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        _terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool> {
        // 1. State transitions
        let mut transitions = StateTransitionLayer::new()
            .with_enter(Box::new(|app| {
                do_apply_theme(app);
                // Stay open: applying is non-destructive and lets the user
                // preview themes one by one.
                TransitionAction::None
            }))
            .with_esc(Box::new(|app| {
                do_cancel_theme_dialog(app);
            }));

        if let Some(action) = transitions.handle(app, key) {
            match action {
                TransitionAction::Send => unreachable!("ThemeDialog never sends"),
                TransitionAction::RunTurnWithInput(_) => {
                    unreachable!("ThemeDialog never runs turn with input")
                }
                TransitionAction::StartAgentsMdInterview => {
                    unreachable!("ThemeDialog never starts the AGENTS.md interview")
                }
                TransitionAction::None => return Ok(false),
            }
        }

        // 2. Navigation
        let mut navigation = NavigationLayer::new(
            Box::new(|app| app.modal.theme_entries.len()),
            Box::new(|app| app.modal.theme_index),
            Box::new(|app, idx| {
                app.modal.theme_index = idx;
            }),
        );

        if navigation.handle(app, key)? {
            return Ok(false);
        }

        Ok(false)
    }
}
