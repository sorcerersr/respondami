//! TUI mode enums — application states, popup types, and autocomplete modes.
//!
//! Defines `AppState` (Idle, Streaming, `ToolExec`, Compacting, etc.),
//! `PopupType` (for shared expand animations), `AutocompleteMode`
//! (File/Skill/None with selection state), and `WorkMode` (the sdd/normal
//! work policy shown in the status bar).

use serde::{Deserialize, Serialize};

/// Work mode — the top-level workflow policy for the session.
///
/// `Sdd` makes the refine → implement → review → commit workflow the default
/// (the first prompt implicitly runs `refine`). `Normal` is free-form
/// prompting (the pre-sdd behavior). The mode is a policy for future turns;
/// toggling it never activates or deactivates a currently-active skill.
///
/// Serialized to the config's `mode` field (lowercase). An absent value
/// deserializes to [`WorkMode::Sdd`] (the default); an invalid value is a
/// config error (the whole `Config` fails to load).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkMode {
    /// Spec-driven development: the workflow is the default.
    #[default]
    Sdd,
    /// Free-form prompting (previous behavior).
    Normal,
}

impl WorkMode {
    /// The label shown in the status bar's mode segment.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sdd => "sdd",
            Self::Normal => "normal",
        }
    }

    /// Flip to the other mode.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Sdd => Self::Normal,
            Self::Normal => Self::Sdd,
        }
    }
}

/// Popup types that use the shared expand animation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PopupType {
    Init,
    SessionSelect,
    FileAutocomplete,
    SkillAutocomplete,
    CommandPalette,
    Help,
    TokenStats,
    CompactKeepPrompt,
    ModelSelect,
    ThemeDialog,
    ExportDialog,
}

/// Application states.
#[derive(Debug, Clone, PartialEq)]
pub enum AppState {
    Idle,
    Streaming,
    ToolExec,
    /// A subagent (the `agent` tool's child run) is in flight. The status bar
    /// shows a dedicated `Subagent` state; the parent turn stays live while
    /// the child runs (Esc routes to the child's cancel channel).
    Subagent,
    Compacting,
    SessionSelect,
    /// Popup asking user if they want to generate AGENTS.md.
    InitPopup,
    /// Command palette overlay (opened via Ctrl+G).
    CommandPalette,
    /// Help popup overlay (opened via F1 or command palette).
    HelpPopup,
    /// Token statistics dialog overlay.
    TokenStatsDialog,
    /// Keep-N prompt for manual compaction (from the command palette).
    CompactKeepPrompt,
    /// Model selection popup (from the command palette or `/model` command).
    ModelSelect,
    /// Theme selection dialog (from the command palette).
    ThemeDialog,
    /// Session export dialog (from the command palette).
    ExportDialog,
}

use super::editor::FileMatch;

/// Autocomplete mode for the editor.
#[derive(Debug, Clone, PartialEq)]
pub enum AutocompleteMode {
    None,
    File {
        matches: Vec<FileMatch>,
        selected: usize,
        scroll_offset: usize,
        /// Whether hidden files (dotfiles, dotdirs) are shown.
        show_hidden: bool,
    },
    Skill {
        matches: Vec<String>,
        selected: usize,
        scroll_offset: usize,
    },
}
