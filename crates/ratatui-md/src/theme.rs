//! Theme trait for markdown rendering.
//!
//! Implement this trait on your application's theme struct to provide styling
//! for markdown content blocks.

use ratatui::style::{Color, Style};

/// Trait for providing styles to the markdown renderer.
///
/// Implement this on your application's theme struct. The implementation
/// delegates to existing style methods.
pub trait MdTheme {
    // ── Parsing ──

    /// Style for normal paragraph text.
    fn text_style(&self) -> Style;

    /// Style for headings.
    fn heading_style(&self) -> Style;

    /// Style for a heading at the given level (1–6).
    ///
    /// Default delegates to [`heading_style`](MdTheme::heading_style); themes
    /// that want level-dependent emphasis (e.g. dimmer H4–H6) override this.
    /// Added so the parsed `Heading.level` is not dead data (review L-46).
    fn heading_style_for_level(&self, level: u8) -> Style {
        let _ = level;
        self.heading_style()
    }

    /// Muted text color (used for strikethrough).
    fn text_muted_color(&self) -> Color;

    /// Style for links.
    fn link_style(&self) -> Style;

    /// Style for inline code.
    fn inline_code_style(&self) -> Style;

    // ── Rendering ──

    /// Style for list bullet points.
    fn list_bullet_style(&self) -> Style;

    /// Background style for code blocks.
    fn code_block_style(&self) -> Style;

    /// Dim text color (used for borders, separators, code block titles).
    fn text_dim_color(&self) -> Color;

    /// Muted text style (used for block quotes).
    fn text_muted_style(&self) -> Style;
}
