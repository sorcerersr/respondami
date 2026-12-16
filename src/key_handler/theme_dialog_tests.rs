// Tests for the theme dialog behavior.
//
// Cancelling the dialog changes nothing beyond live colors already applied and
// returns to Idle. Applying a valid theme swaps the live colors, persists the
// display name to `ui.theme`, and keeps the dialog open. Applying an errored
// entry is a no-op.

use crate::config::Config;
use crate::key_handler::theme_dialog::{do_apply_theme, do_cancel_theme_dialog};
use crate::themes::{ThemeEntry, ThemeSource};
use crate::tui::{App, AppState};
use tempfile::TempDir;

/// Build an app whose config write path points at a fresh temp dir, returning
/// both the app and the tempdir guard (the caller must hold the guard until
/// the test finishes so the directory outlives every `save_config` call).
async fn make_app() -> (App, TempDir) {
    let mut app = App::new(Config::default(), std::path::PathBuf::from(".")).await;
    let tmp = tempfile::tempdir().unwrap();
    app.config.config.config_path_override = Some(tmp.path().join("config.json"));
    (app, tmp)
}

fn builtin_entry(name: &str) -> ThemeEntry {
    ThemeEntry {
        name: name.to_string(),
        source: ThemeSource::Builtin,
        theme: Some(crate::themes::dark_theme()),
        error: None,
    }
}

fn errored_entry(name: &str) -> ThemeEntry {
    ThemeEntry {
        name: name.to_string(),
        source: ThemeSource::User,
        theme: None,
        error: Some("missing field `accent`".to_string()),
    }
}

#[tokio::test]
async fn cancel_returns_to_idle() {
    let (mut app, _tmp) = make_app().await;
    app.modal.state = AppState::ThemeDialog;
    do_cancel_theme_dialog(&mut app);
    assert_eq!(app.modal.state, AppState::Idle);
}

#[tokio::test]
async fn cancel_adds_no_message() {
    let (mut app, _tmp) = make_app().await;
    app.modal.state = AppState::ThemeDialog;
    let before = app.chat.chat_messages.len();
    do_cancel_theme_dialog(&mut app);
    assert_eq!(app.chat.chat_messages.len(), before);
}

#[tokio::test]
async fn apply_swaps_theme_and_persists_name() {
    let (mut app, _tmp) = make_app().await;
    app.modal.theme_entries = vec![builtin_entry("default"), builtin_entry("dark")];
    app.modal.theme_index = 1;
    app.modal.state = AppState::ThemeDialog;

    let before = app.theme.bg;
    do_apply_theme(&mut app);

    // Live colors swapped to the `dark` theme.
    assert_eq!(app.theme.bg, crate::themes::dark_theme().bg);
    assert_ne!(app.theme.bg, before);
    // Display name persisted.
    assert_eq!(app.config.config.ui.theme.as_deref(), Some("dark"));
    // Dialog stays open.
    assert_eq!(app.modal.state, AppState::ThemeDialog);
}

#[tokio::test]
async fn apply_on_errored_entry_is_noop() {
    let (mut app, _tmp) = make_app().await;
    app.modal.theme_entries = vec![errored_entry("broken")];
    app.modal.theme_index = 0;
    app.modal.state = AppState::ThemeDialog;

    let before_bg = app.theme.bg;
    do_apply_theme(&mut app);

    // Nothing changed: colors untouched, no name persisted, dialog stays open.
    assert_eq!(app.theme.bg, before_bg);
    assert_eq!(app.config.config.ui.theme, None);
    assert_eq!(app.modal.state, AppState::ThemeDialog);
}
