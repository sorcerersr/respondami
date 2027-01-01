use std::time::Instant;

use super::mode::{AppState, PopupType};
use super::token_stats::ProjectTokenStats;
use crate::session::SessionMeta;
use crate::themes::ThemeEntry;
use crate::tui::editor::PaletteCommand;

/// Which field of the export dialog has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFocus {
    #[default]
    Filename,
    ExpandThinking,
    ExpandToolResults,
}

impl ExportFocus {
    /// Next focus in Tab order.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Filename => Self::ExpandThinking,
            Self::ExpandThinking => Self::ExpandToolResults,
            Self::ExpandToolResults => Self::Filename,
        }
    }

    /// Previous focus in Shift+Tab order.
    #[must_use]
    pub fn previous(self) -> Self {
        match self {
            Self::Filename => Self::ExpandToolResults,
            Self::ExpandThinking => Self::Filename,
            Self::ExpandToolResults => Self::ExpandThinking,
        }
    }
}

/// Modal and popup state: current app state, session selection, command palette, popups.
#[derive(Debug)]
pub struct ModalState {
    pub state: AppState,
    pub popup_selection: usize,
    pub session_select_matches: Vec<SessionMeta>,
    pub session_select_index: usize,
    pub popup_animation: Option<(PopupType, Instant)>,
    pub command_palette_query: String,
    pub command_palette_matches: Vec<(usize, PaletteCommand)>,
    pub command_palette_selected: usize,
    pub command_palette_scroll_offset: usize,
    pub command_palette_preserved_input: String,
    pub command_palette_preserved_cursor: usize,
    pub compact_keep_input: String,
    /// Model selection state: list of model names, selected index, scroll offset.
    pub model_select_models: Vec<String>,
    pub model_select_index: usize,
    pub model_select_scroll_offset: usize,
    /// Theme dialog state: loaded theme entries (built-ins + user) and the
    /// selected index. Rescanned from disk every time the dialog opens. The
    /// visible scroll window is derived from `theme_index` at render time.
    pub theme_entries: Vec<ThemeEntry>,
    pub theme_index: usize,
    /// Token stats result. `None` = loading; `Some(Ok(stats))` = stats (possibly
    /// empty when there are no sessions); `Some(Err(msg))` = a read error to show.
    pub token_stats: Option<Result<ProjectTokenStats, String>>,
    /// Export dialog state: pre-filled filename, focused field, the two
    /// expansion checkboxes (both default unchecked), and an inline error
    /// for an invalid filename.
    pub export_filename: String,
    pub export_focus: ExportFocus,
    pub export_expand_thinking: bool,
    pub export_expand_tool_results: bool,
    pub export_error: Option<String>,
}

impl ModalState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: AppState::Idle,
            popup_selection: 0,
            session_select_matches: Vec::new(),
            session_select_index: 0,
            popup_animation: None,
            command_palette_query: String::new(),
            command_palette_matches: Vec::new(),
            command_palette_selected: 0,
            command_palette_scroll_offset: 0,
            command_palette_preserved_input: String::new(),
            command_palette_preserved_cursor: 0,
            compact_keep_input: String::new(),
            model_select_models: Vec::new(),
            model_select_index: 0,
            model_select_scroll_offset: 0,
            theme_entries: Vec::new(),
            theme_index: 0,
            token_stats: None,
            export_filename: String::new(),
            export_focus: ExportFocus::default(),
            export_expand_thinking: false,
            export_expand_tool_results: false,
            export_error: None,
        }
    }
}

impl Default for ModalState {
    fn default() -> Self {
        Self::new()
    }
}
