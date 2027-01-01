//! Session persistence and context management.
//!
//! Manages session lifecycle (create, load, list), JSONL persistence,
//! context building, and compaction.
//!
//! Rust guideline compliant 2026-02-21

pub mod compaction;
pub mod display_adapter;
pub mod entry;
pub mod export;
pub mod manager;

#[doc(inline)]
pub use compaction::{
    CompactionEngine, CompactionPlan, CompactionSettings, CompactionStrategy, LlmCompaction,
    VccCompaction,
};
#[doc(inline)]
pub use display_adapter::SessionDisplayAdapter;
#[doc(inline)]
pub use entry::{
    AgentMessage, ContentBlock, DisplayKind, RequestTokenUsage, SessionEntry, TokenRateEntry,
    ToolCall, Usage, UsageSnapshot,
};
#[doc(inline)]
pub use export::{ExportOptions, render_export};
#[doc(inline)]
pub use manager::{
    SessionLoadError, SessionMeta, SessionStore, build_context_from_entries, find_loop_cut_index,
    find_text_loop_cut_index, find_thinking_loop_cut_index,
};

#[cfg(test)]
mod compaction_tests;
#[cfg(test)]
mod display_adapter_parity_tests;
#[cfg(test)]
mod display_adapter_tests;
#[cfg(test)]
mod entry_tests;
#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod manager_tests;
