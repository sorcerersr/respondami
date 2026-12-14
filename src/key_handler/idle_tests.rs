//! Tests for `idle::ctrl_g_callback` (H-2 regression).

use super::idle::ctrl_g_callback;
use crate::tui::{App, AppState};

async fn make_app() -> App {
    App::new(
        crate::config::Config::default(),
        std::path::PathBuf::from("."),
    )
    .await
}

/// H-2 regression: Ctrl+G must not overwrite Compacting — the main loop's
/// abort branch fires on any state change away from Compacting and would kill
/// the background compaction task plus roll back the pending turn.
#[tokio::test]
async fn ctrl_g_refused_while_compacting() {
    let mut app = make_app().await;
    app.modal.state = AppState::Compacting;
    app.editor.input_buffer = "draft".to_string();

    ctrl_g_callback(&mut app);

    assert_eq!(app.modal.state, AppState::Compacting);
    assert!(
        app.modal.command_palette_preserved_input.is_empty(),
        "palette setup must not run while refusing"
    );
    assert_eq!(app.modal.command_palette_selected, 0);
}

/// Ctrl+G still opens the palette from Idle (guards against over-blocking).
#[tokio::test]
async fn ctrl_g_opens_palette_when_idle() {
    let mut app = make_app().await;
    assert_eq!(app.modal.state, AppState::Idle);
    app.editor.input_buffer = "draft".to_string();
    app.editor.cursor_pos = 5;

    ctrl_g_callback(&mut app);

    assert_eq!(app.modal.state, AppState::CommandPalette);
    assert_eq!(app.modal.command_palette_preserved_input, "draft");
    assert_eq!(app.modal.command_palette_preserved_cursor, 5);
}
