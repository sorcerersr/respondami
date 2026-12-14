//! Tests for `streaming_ui::handle_ui_shortcuts`.

use super::streaming_ui::handle_ui_shortcuts;
use crate::tui::{App, AppState, ThinkingDisplay};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

fn make_key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

async fn make_app() -> App {
    App::new(
        crate::config::Config::default(),
        std::path::PathBuf::from("."),
    )
    .await
}

#[tokio::test]
async fn f1_opens_help_popup() {
    let mut app = make_app().await;
    assert_eq!(app.modal.state, AppState::Idle);

    let key = make_key(KeyCode::F(1), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
    assert_eq!(app.modal.state, AppState::HelpPopup);
}

/// H-2 regression: F1 must not overwrite a working state — mid-turn it would
/// disable cooperative cancellation (the cancel gate requires `is_working()`).
#[tokio::test]
async fn f1_refused_while_streaming() {
    let mut app = make_app().await;
    app.modal.state = AppState::Streaming;

    let key = make_key(KeyCode::F(1), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled, "F1 is consumed even when refused");
    assert_eq!(app.modal.state, AppState::Streaming);
}

/// H-2 regression: F1 must not overwrite Compacting — the main loop's abort
/// branch fires on any state change away from Compacting and would kill the
/// background compaction task plus roll back the pending turn.
#[tokio::test]
async fn f1_refused_while_compacting() {
    let mut app = make_app().await;
    app.modal.state = AppState::Compacting;

    let key = make_key(KeyCode::F(1), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
    assert_eq!(app.modal.state, AppState::Compacting);
}

/// H-2 regression: `ToolExec` is also a working state — F1 must refuse there too.
#[tokio::test]
async fn f1_refused_while_tool_exec() {
    let mut app = make_app().await;
    app.modal.state = AppState::ToolExec;

    let key = make_key(KeyCode::F(1), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
    assert_eq!(app.modal.state, AppState::ToolExec);
}

#[tokio::test]
async fn ctrl_o_toggles_thinking_display() {
    let mut app = make_app().await;
    app.config.thinking_display = ThinkingDisplay::Collapsed;

    let key = make_key(KeyCode::Char('o'), KeyModifiers::CONTROL);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
    assert_eq!(app.config.thinking_display, ThinkingDisplay::Expanded);
}

#[tokio::test]
async fn ctrl_slash_toggles_thinking_display() {
    let mut app = make_app().await;
    app.config.thinking_display = ThinkingDisplay::Expanded;

    let key = make_key(KeyCode::Char('/'), KeyModifiers::CONTROL);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
    assert_eq!(app.config.thinking_display, ThinkingDisplay::Hidden);
}

#[tokio::test]
async fn ctrl_t_toggles_tool_output() {
    let mut app = make_app().await;

    let key = make_key(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
}

#[tokio::test]
async fn non_matching_key_returns_false() {
    let mut app = make_app().await;

    let key = make_key(KeyCode::Char('x'), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(!handled);
}

#[tokio::test]
async fn char_o_without_control_returns_false() {
    let mut app = make_app().await;
    let initial = app.config.thinking_display;

    let key = make_key(KeyCode::Char('o'), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(!handled);
    assert_eq!(app.config.thinking_display, initial);
}

#[tokio::test]
async fn char_t_without_control_returns_false() {
    let mut app = make_app().await;

    let key = make_key(KeyCode::Char('t'), KeyModifiers::NONE);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(!handled);
}

/// M-20 regression (review pass 2, M-1): a config persistence failure must
/// not kill the app — the toggle still applies in memory and the arm returns
/// `Ok(true)`.
#[tokio::test]
async fn ctrl_o_toggles_even_when_config_save_fails() {
    let mut app = make_app().await;
    // Point the config save at a path whose parent is a regular file, so
    // `create_dir_all` fails and the write cannot happen.
    let blocker = tempfile::NamedTempFile::new().expect("temp blocker file");
    app.config.config.config_path_override = Some(blocker.path().join("config.json"));
    app.config.thinking_display = ThinkingDisplay::Collapsed;

    let key = make_key(KeyCode::Char('o'), KeyModifiers::CONTROL);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(
        handled,
        "toggle must be handled even when persistence fails"
    );
    assert_eq!(
        app.config.thinking_display,
        ThinkingDisplay::Expanded,
        "in-memory toggle must still apply"
    );
}

/// M-20 regression (review pass 2, M-1): same for the Ctrl+T tool-output arm.
#[tokio::test]
async fn ctrl_t_toggles_even_when_config_save_fails() {
    let mut app = make_app().await;
    let blocker = tempfile::NamedTempFile::new().expect("temp blocker file");
    app.config.config.config_path_override = Some(blocker.path().join("config.json"));
    let before = app.config.tool_output_expanded;

    let key = make_key(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let handled = handle_ui_shortcuts(&mut app, &key).unwrap();

    assert!(handled);
    assert_eq!(app.config.tool_output_expanded, !before);
}
