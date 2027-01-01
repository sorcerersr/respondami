//! Tests for the export dialog handler and palette wiring (AC-1, AC-2, AC-9, AC-10).

use super::export_dialog::{handle_key, open_export_dialog};
use crate::config::Config;
use crate::session::SessionStore;
use crate::tui::modal_state::ExportFocus;
use crate::tui::{App, AppState};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn make_key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

fn make_terminal() -> Terminal<TestBackend> {
    Terminal::with_options(
        TestBackend::new(80, 24),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 24)),
        },
    )
    .expect("test terminal")
}

async fn make_app_with_session(dir: &tempfile::TempDir) -> App {
    let mut app = App::new(Config::default(), dir.path().to_path_buf()).await;
    app.session
        .session_store
        .create_session("gpt-4".to_string(), 32768, dir.path().display().to_string())
        .expect("create session");
    app.session
        .session_store
        .append_message(
            None,
            crate::session::AgentMessage::user("hello export".to_string()),
        )
        .expect("append message");
    app
}

fn press(app: &mut App, key: KeyEvent) {
    handle_key(app, &key);
}

#[tokio::test]
async fn export_dialog_tab_cycles_focus_and_backtab_reverses() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    assert_eq!(app.modal.export_focus, ExportFocus::Filename);
    press(&mut app, make_key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.modal.export_focus, ExportFocus::ExpandThinking);
    press(&mut app, make_key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.modal.export_focus, ExportFocus::ExpandToolResults);
    press(&mut app, make_key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.modal.export_focus, ExportFocus::Filename);
    press(&mut app, make_key(KeyCode::BackTab, KeyModifiers::NONE));
    assert_eq!(app.modal.export_focus, ExportFocus::ExpandToolResults);
}

#[tokio::test]
async fn export_dialog_space_toggles_focused_checkbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    press(&mut app, make_key(KeyCode::Tab, KeyModifiers::NONE));
    press(&mut app, make_key(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(app.modal.export_expand_thinking);
    assert!(!app.modal.export_expand_tool_results);
    press(&mut app, make_key(KeyCode::Tab, KeyModifiers::NONE));
    press(&mut app, make_key(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(app.modal.export_expand_tool_results);
}

#[tokio::test]
async fn export_dialog_typing_edits_filename() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    press(&mut app, make_key(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(app.modal.export_filename.ends_with('x'));
    press(&mut app, make_key(KeyCode::Backspace, KeyModifiers::NONE));
    assert!(!app.modal.export_filename.ends_with('x'));
}

#[tokio::test]
async fn export_dialog_space_inserts_into_filename() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    press(&mut app, make_key(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(
        app.modal.export_filename.ends_with(' '),
        "{}",
        app.modal.export_filename
    );
    assert!(!app.modal.export_expand_thinking);
}

#[tokio::test]
async fn export_dialog_esc_cancels() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    press(&mut app, make_key(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.modal.state, AppState::Idle);
}

#[tokio::test]
async fn export_dialog_enter_invalid_filename_stays_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    app.modal.export_filename = "a/b.md".to_string();
    press(&mut app, make_key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.modal.state, AppState::ExportDialog);
    assert!(app.modal.export_error.is_some());
    assert!(!dir.path().join(".respondami/exports").exists());
}

#[tokio::test]
async fn export_dialog_enter_writes_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    let filename = app.modal.export_filename.clone();
    assert!(
        std::path::Path::new(&filename)
            .extension()
            .is_some_and(|e| e == "md"),
        "{filename}"
    );
    press(&mut app, make_key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.modal.state, AppState::Idle);
    let path = dir.path().join(".respondami/exports").join(&filename);
    let content = std::fs::read_to_string(&path).expect("export file");
    assert!(content.contains("## User"), "{content}");
    assert!(content.contains("hello export"), "{content}");
    assert!(
        app.chat.chat_messages.iter().any(|m| matches!(
            m,
            crate::tui::messages::ChatMessage::System(sys)
                if sys.content.contains("Exported session to")
        )),
        "success system message expected"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn export_dialog_dangling_symlink_gets_suffix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exports = dir.path().join(".respondami/exports");
    std::fs::create_dir_all(&exports).expect("mkdir");
    // A dangling symlink at the target name: `exists()` is false but
    // `create_new` fails with AlreadyExists — the export must suffix.
    std::os::unix::fs::symlink("/nonexistent-export-target", exports.join("target.md"))
        .expect("symlink");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    app.modal.export_filename = "target.md".to_string();
    press(&mut app, make_key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.modal.state, AppState::Idle);
    assert!(
        exports.join("target-1.md").is_file(),
        "suffix file expected"
    );
    assert!(!exports.join("target.md").is_file());
}

#[tokio::test]
async fn export_feedback_write_failure_posts_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Force the write to fail: `.respondami/exports` exists as a file.
    std::fs::create_dir_all(dir.path().join(".respondami")).expect("mkdir");
    std::fs::write(dir.path().join(".respondami/exports"), "not a dir").expect("block");
    let mut app = make_app_with_session(&dir).await;
    open_export_dialog(&mut app);
    press(&mut app, make_key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.modal.state, AppState::Idle);
    assert!(
        app.chat.chat_messages.iter().any(|m| matches!(
            m,
            crate::tui::messages::ChatMessage::System(sys)
                if sys.content.contains("⚠ Export failed")
        )),
        "write failure must post a system message"
    );
}

#[tokio::test]
async fn export_palette_without_session_posts_system_message() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = App::new(Config::default(), dir.path().to_path_buf()).await;
    let mut terminal = make_terminal();
    let before = app.modal.state.clone();
    crate::commands::execute_palette_command(&mut app, "export", &mut terminal)
        .await
        .expect("export command");
    assert_eq!(app.modal.state, before, "no dialog opens without a session");
    assert_ne!(app.modal.state, AppState::ExportDialog);
    assert!(
        app.chat.chat_messages.iter().any(|m| matches!(
            m,
            crate::tui::messages::ChatMessage::System(sys)
                if sys.content.contains("No active session to export")
        )),
        "no-session system message expected"
    );
}

#[tokio::test]
async fn export_palette_with_session_opens_dialog() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = make_app_with_session(&dir).await;
    let mut terminal = make_terminal();
    crate::commands::execute_palette_command(&mut app, "export", &mut terminal)
        .await
        .expect("export command");
    assert_eq!(app.modal.state, AppState::ExportDialog);
    assert!(
        std::path::Path::new(&app.modal.export_filename)
            .extension()
            .is_some_and(|e| e == "md")
    );
    assert!(!app.modal.export_expand_thinking);
    assert!(!app.modal.export_expand_tool_results);
    assert_eq!(app.modal.export_focus, ExportFocus::Filename);
}

#[test]
fn export_palette_command_listed() {
    assert!(
        crate::tui::editor::get_palette_commands()
            .iter()
            .any(|c| c.id == "export")
    );
}

#[tokio::test]
async fn export_open_guard_no_active_session_store() {
    // Sanity: a bare store reports no active session, so the guard fires.
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SessionStore::new(dir.path());
    assert!(!store.has_active_session());
}
