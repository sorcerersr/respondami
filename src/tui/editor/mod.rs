//! Text editor module for the prompt input area.
//!
//! Provides cursor movement, text wrapping, file discovery, command parsing,
//! and the `EditorRenderer` for rendering the input area.
//!
//! Rust guideline compliant 2026-02-21

mod commands;
mod cursor;
mod discovery;
mod renderer;
pub(crate) mod wrap;

#[doc(inline)]
pub use commands::{
    PaletteCommand, fuzzy_match_case_insensitive, fuzzy_match_palette_commands,
    get_palette_commands,
};
#[doc(inline)]
pub use cursor::{
    cursor_backspace, cursor_delete, cursor_down, cursor_down_visual, cursor_end, cursor_home,
    cursor_left, cursor_line_col, cursor_right, cursor_up, cursor_up_visual,
    display_width_to_byte_offset,
};
#[doc(inline)]
pub use discovery::{FileDiscovery, FileMatch};
#[doc(inline)]
pub use renderer::{EditorRenderer, FILE_POPUP_PAGE_SIZE};
#[doc(inline)]
pub use wrap::{build_visual_lines, cursor_visual_pos, wrap_line};

#[cfg(test)]
mod commands_tests;
#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod renderer_tests;
#[cfg(test)]
mod wrap_tests;
