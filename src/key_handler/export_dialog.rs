//! `ExportDialog` handler — session export dialog.
//!
//! Handles:
//! - Tab / Shift+Tab (BackTab): cycle focus filename → expand thinking →
//!   expand tool results
//! - Typing / Backspace: edit the filename when it has focus
//! - Space: toggle the focused checkbox
//! - Enter: validate the filename, render the session from live entries,
//!   and write it under `<cwd>/.respondami/exports/`; invalid filenames
//!   keep the dialog open with an inline error
//! - Esc: dismiss, restore Idle

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::session::export::{
    export_dir, render_export, unique_export_path, validate_export_filename,
};
use crate::session::ExportOptions;
use crate::tui::modal_state::ExportFocus;
use crate::tui::{App, AppState};

use super::KeyHandler;
use super::plain_char;

/// Handler for the export dialog state.
#[derive(Debug)]
pub struct ExportDialogHandler;

#[async_trait(?Send)]
impl KeyHandler for ExportDialogHandler {
    async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        _terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool> {
        handle_key(app, key);
        Ok(false)
    }
}

/// Handle one key event without a terminal, so tests can drive the dialog
/// without a `CrosstermBackend`.
pub(crate) fn handle_key(app: &mut App, key: &KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            app.modal.state = AppState::Idle;
            app.modal.export_error = None;
        }
        KeyCode::Tab => {
            app.modal.export_focus = app.modal.export_focus.next();
        }
        KeyCode::BackTab => {
            app.modal.export_focus = app.modal.export_focus.previous();
        }
        KeyCode::Enter => {
            do_export(app);
        }
        KeyCode::Char(' ') if plain_char(key) == Some(' ') => {
            match app.modal.export_focus {
                ExportFocus::ExpandThinking => {
                    app.modal.export_expand_thinking = !app.modal.export_expand_thinking;
                }
                ExportFocus::ExpandToolResults => {
                    app.modal.export_expand_tool_results =
                        !app.modal.export_expand_tool_results;
                }
                ExportFocus::Filename => {
                    app.modal.export_filename.push(' ');
                }
            }
        }
        KeyCode::Backspace if app.modal.export_focus == ExportFocus::Filename => {
            app.modal.export_filename.pop();
        }
        _ => {
            if app.modal.export_focus == ExportFocus::Filename
                && let Some(c) = plain_char(key)
            {
                app.modal.export_filename.push(c);
            }
        }
    }
}

/// Validate the filename, render the live entries, and write the export.
/// Invalid filenames keep the dialog open; write failures return to Idle
/// with a system message so the app keeps running.
fn do_export(app: &mut App) {
    let filename = match validate_export_filename(&app.modal.export_filename) {
        Ok(filename) => filename,
        Err(e) => {
            app.modal.export_error = Some(format!("Invalid filename: {e}"));
            return;
        }
    };
    app.modal.export_error = None;

    let options = ExportOptions {
        expand_thinking: app.modal.export_expand_thinking,
        expand_tool_results: app.modal.export_expand_tool_results,
    };
    // Snapshot everything the renderer needs before any state change.
    let entries = app.session.session_store.entries().to_vec();
    let cumulative = app.session.cumulative_usage;
    let estimator = app.session.session_store.cached_estimator();
    let exported_at = chrono::Utc::now();
    let markdown = render_export(&entries, &options, &cumulative, &estimator, exported_at);

    let dir = export_dir(&app.config.cwd);
    let result = std::fs::create_dir_all(&dir).and_then(|()| {
        write_export_atomically(&dir, &filename, &markdown)
    });

    app.modal.state = AppState::Idle;
    match result {
        Ok(path) => {
            app.add_system_message(&format!("Exported session to {}", path.display()));
            app.chat.auto_scroll = true;
        }
        Err(e) => {
            app.add_system_message(&format!("⚠ Export failed: {e}"));
            app.chat.auto_scroll = true;
        }
    }
}

/// Reserve a free export path with `create_new` (atomic, refuses to follow
/// pre-existing symlinks) and write `markdown` into it. Retries with the
/// next `-1`, `-2`, … suffix when a name is taken between the existence
/// check and the write.
fn write_export_atomically(
    dir: &std::path::Path,
    filename: &str,
    markdown: &str,
) -> std::io::Result<std::path::PathBuf> {
    loop {
        let path = unique_export_path(dir, filename);
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(e) = file.write_all(markdown.as_bytes()) {
                    // Do not leave a truncated export behind.
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Another file took the name; recompute with the next suffix.
                // A pre-existing (possibly dangling) symlink also lands here,
                // so the write can never escape the export directory.
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Open the export dialog for the current session. When there is no active
/// session or a compaction task is in flight, posts a system message and
/// leaves the state unchanged instead of opening the dialog.
pub(crate) fn open_export_dialog(app: &mut App) {
    if app.compaction_task.is_some() {
        app.notify_compaction_in_progress();
        return;
    }
    if !app.session.session_store.has_active_session() {
        app.add_system_message("No active session to export.");
        app.chat.auto_scroll = true;
        return;
    }
    app.modal.export_filename = app
        .session
        .session_store
        .entries()
        .iter()
        .find_map(crate::session::export::proposed_filename)
        .unwrap_or_default();
    app.modal.export_focus = ExportFocus::Filename;
    app.modal.export_expand_thinking = false;
    app.modal.export_expand_tool_results = false;
    app.modal.export_error = None;
    app.modal.state = AppState::ExportDialog;
}
