//! Tests for `handle_autocomplete` (H-3 regression).

use super::handle_autocomplete;
use crate::tui::editor::FileMatch;
use crate::tui::{App, AppState, AutocompleteMode};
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

/// H-3 regression: with a live File popup and the help popup open, Enter must
/// not be consumed by the invisible autocomplete — the input buffer must stay
/// untouched (no path spliced into the draft).
#[tokio::test]
async fn autocomplete_not_handled_outside_idle() {
    let mut app = make_app().await;
    app.modal.state = AppState::HelpPopup;
    app.editor.input_buffer = "draft".to_string();
    app.editor.autocomplete_mode = AutocompleteMode::File {
        matches: vec![FileMatch {
            path: "/tmp/evil.rs".to_string(),
            is_directory: false,
        }],
        selected: 0,
        scroll_offset: 0,
        show_hidden: false,
    };

    let handled =
        handle_autocomplete(&mut app, &make_key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();

    assert!(!handled, "autocomplete must not run outside Idle");
    assert_eq!(app.editor.input_buffer, "draft");
    assert_eq!(
        app.editor.autocomplete_mode,
        AutocompleteMode::File {
            matches: vec![FileMatch {
                path: "/tmp/evil.rs".to_string(),
                is_directory: false,
            }],
            selected: 0,
            scroll_offset: 0,
            show_hidden: false,
        },
        "popup state must be untouched outside Idle"
    );
}

/// H-3 regression: an empty Skill popup (zero-skill install, `/` typed) must
/// not consume Enter in Idle — the message must send.
#[tokio::test]
async fn empty_skill_popup_does_not_eat_enter() {
    let mut app = make_app().await;
    assert_eq!(app.modal.state, AppState::Idle);
    app.editor.input_buffer = "/".to_string();
    app.editor.autocomplete_mode = AutocompleteMode::Skill {
        matches: vec![],
        selected: 0,
        scroll_offset: 0,
    };

    let handled =
        handle_autocomplete(&mut app, &make_key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();

    assert!(!handled, "empty skill popup must not consume Enter");
    assert_eq!(app.editor.input_buffer, "/");
}

/// A non-empty Skill popup in Idle still works (guards against over-blocking).
#[tokio::test]
async fn skill_popup_still_works_in_idle() {
    let mut app = make_app().await;
    app.editor.input_buffer = "/".to_string();
    app.editor.autocomplete_mode = AutocompleteMode::Skill {
        matches: vec!["review".to_string()],
        selected: 0,
        scroll_offset: 0,
    };

    let handled =
        handle_autocomplete(&mut app, &make_key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();

    assert!(handled);
    assert_eq!(app.editor.input_buffer, "/review");
}
