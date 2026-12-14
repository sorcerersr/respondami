//! TUI state, rendering, and input handling.
//!
//! Contains the app state struct, chat rendering, editor, layout, themes,
//! and all UI-related modules.
//!
//! Rust guideline compliant 2026-02-21

pub mod activity_indicator;
pub mod agent_event;
pub mod agent_state;
pub mod app;
pub mod autocomplete;
pub mod chat;
pub mod chat_state;
pub mod config_state;
pub mod editor;
pub mod editor_state;
pub mod height_cache;
pub mod hook_display;
pub mod layout;
pub mod messages;
pub mod modal_state;
pub mod mode;
pub mod session_state;
pub mod status_bar;
pub mod subagent_state;
pub mod theme;
pub mod thinking_display;
pub mod token_stats;
pub mod ui_state;

#[doc(inline)]
pub use activity_indicator::ActivityIndicator;
#[doc(inline)]
pub use agent_event::{AbortReason, AgentEvent, CompactionReason, PartialToolCall};
#[doc(inline)]
pub use app::App;
#[doc(inline)]
pub use editor::FileDiscovery;
#[doc(inline)]
pub use hook_display::HookDisplay;
#[doc(inline)]
pub use layout::LayoutRenderer;
#[doc(inline)]
pub use messages::ChatMessage;
#[doc(inline)]
pub use mode::{AppState, AutocompleteMode, WorkMode};
#[doc(inline)]
pub use theme::Theme;
#[doc(inline)]
pub use thinking_display::ThinkingDisplay;

#[cfg(test)]
mod activity_indicator_tests;
#[cfg(test)]
mod app_tests;
#[cfg(test)]
mod autocomplete_tests;
#[cfg(test)]
mod height_cache_tests;
#[cfg(test)]
mod hook_display_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod status_bar_tests;
#[cfg(test)]
mod subagent_state_tests;
#[cfg(test)]
mod thinking_display_tests;
#[cfg(test)]
mod token_stats_tests;
