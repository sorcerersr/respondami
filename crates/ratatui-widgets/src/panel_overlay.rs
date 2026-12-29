//! Panel overlay widget.
//!
//! A generic overlay panel with a title bar, borders, and content lines.
//! Uses a custom border set with asymmetric corners.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::symbols::border;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};

/// Lightweight border set for panel overlays.
///
/// Thin verticals and light horizontals reduce visual weight for transient
/// popups. Top corners are chunky (▟/▜) for a header feel. Bottom glyphs put
/// their line at the bottom of the cell (▙/▟ corners, ▁ line) because border
/// cells are painted with the panel background: a top-aligned line (▔) would
/// leave panel background visible below the line, making the panel appear to
/// stick out past its bottom border.
pub const PANEL_BORDER: border::Set = border::Set {
    top_left: "▟",
    top_right: "▜",
    bottom_left: "▙",
    bottom_right: "▟",
    vertical_left: "▏",
    vertical_right: "▕",
    horizontal_top: "▔",
    horizontal_bottom: "▁",
};

/// A generic overlay panel with title bar, borders, and content lines.
#[derive(Debug)]
pub struct PanelOverlay<'a> {
    /// Title text displayed in the title bar.
    title: &'a str,
    /// Border style (fg color).
    border_style: Style,
    /// Title bar style (fg + bg, typically reversed).
    title_style: Style,
    /// Content lines.
    content: Vec<Line<'a>>,
    /// Background color of the content area.
    content_bg: ratatui::style::Color,
    /// Index of the selected item (for highlighting).
    selected: Option<usize>,
    /// Style for the selected item.
    selected_style: Style,
    /// Style for non-selected items.
    content_style: Style,
}

impl<'a> PanelOverlay<'a> {
    /// Create a new `PanelOverlay` with the given title.
    #[must_use]
    pub fn new(title: &'a str) -> Self {
        Self {
            title,
            border_style: Style::default().fg(ratatui::style::Color::Blue),
            title_style: Style::default()
                .fg(ratatui::style::Color::Blue)
                .bg(ratatui::style::Color::Rgb(0x2a, 0x31, 0x3c))
                .add_modifier(ratatui::style::Modifier::BOLD)
                .add_modifier(ratatui::style::Modifier::REVERSED),
            content: Vec::new(),
            content_bg: ratatui::style::Color::Rgb(0x2a, 0x31, 0x3c),
            selected: None,
            selected_style: Style::default()
                .fg(ratatui::style::Color::Rgb(0xd1, 0xd7, 0xe0))
                .bg(ratatui::style::Color::Rgb(0x47, 0x8b, 0xe6))
                .add_modifier(ratatui::style::Modifier::BOLD),
            content_style: Style::default()
                .fg(ratatui::style::Color::Rgb(0xd1, 0xd7, 0xe0))
                .bg(ratatui::style::Color::Rgb(0x2a, 0x31, 0x3c)),
        }
    }

    /// Set the border style.
    #[must_use]
    pub fn border_style(mut self, style: Style) -> Self {
        self.border_style = style;
        self
    }

    /// Set the title bar style.
    #[must_use]
    pub fn title_style(mut self, style: Style) -> Self {
        self.title_style = style;
        self
    }

    /// Set the content lines.
    #[must_use]
    pub fn content(mut self, content: Vec<Line<'a>>) -> Self {
        self.content = content;
        self
    }

    /// Set the content background color.
    #[must_use]
    pub fn content_bg(mut self, color: ratatui::style::Color) -> Self {
        self.content_bg = color;
        self
    }

    /// Set the index of the selected item.
    #[must_use]
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = Some(index);
        self
    }

    /// Set the selected item style.
    #[must_use]
    pub fn selected_style(mut self, style: Style) -> Self {
        self.selected_style = style;
        self
    }

    /// Set the non-selected content style.
    #[must_use]
    pub fn content_style(mut self, style: Style) -> Self {
        self.content_style = style;
        self
    }

    /// Calculate the height of the widget for a given terminal width.
    ///
    /// Content lines wrap with `Wrap { trim: true }` inside the bordered
    /// area (inner width = `width - 2`), so each line is counted with the
    /// shared word-aware wrap counter (M-39).
    #[must_use]
    pub fn height(&self, width: u16) -> usize {
        let inner = width.saturating_sub(2);
        let content_height: usize = self
            .content
            .iter()
            .map(|line| {
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                crate::wrap::wrapped_line_count(&text, inner, true)
            })
            .sum();
        content_height.max(1) + 2 // top border + bottom border
    }

    /// Render the widget into the buffer.
    pub fn render_into(&self, area: Rect, buf: &mut Buffer) {
        if area.width < 4 || area.height < 2 {
            return;
        }

        // Build styled content lines, preserving per-span foreground colors
        let styled_content: Vec<Line> = self
            .content
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let base_style = if self.selected == Some(i) {
                    self.selected_style
                } else {
                    self.content_style
                };
                Line::from(
                    line.spans
                        .iter()
                        .map(|span| {
                            // Preserve span's fg, inject bg from content/selected style
                            Span::styled(span.content.clone(), base_style.patch(span.style))
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();

        // Fill remaining rows with empty styled lines
        let total_needed = (area.height - 2).max(1) as usize;
        let mut all_lines = styled_content;
        while all_lines.len() < total_needed {
            all_lines.push(Line::from(Span::styled(
                String::new(),
                Style::default().bg(self.content_bg),
            )));
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(PANEL_BORDER)
            .border_style(self.border_style)
            .title(Span::styled(self.title, self.title_style));

        let text = Text::from(all_lines);
        let paragraph = Paragraph::new(text)
            .block(block)
            .wrap(Wrap { trim: true })
            .style(Style::default().bg(self.content_bg));

        paragraph.render(area, buf);
    }
}

impl Widget for PanelOverlay<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_into(area, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bottom border glyphs must put their line at the bottom of the cell so
    /// the panel background (which fills border cells) does not render below
    /// the border line.
    #[test]
    fn bottom_border_line_sits_at_cell_bottom() {
        assert_eq!(PANEL_BORDER.horizontal_bottom, "▁");
        assert_eq!(PANEL_BORDER.bottom_left, "▙");
        assert_eq!(PANEL_BORDER.bottom_right, "▟");
    }

    #[test]
    fn height_minimum() {
        let overlay = PanelOverlay::new(" Test ");
        // With no content, height is max(1, 0) + 2 = 3
        assert_eq!(overlay.height(80), 3);
    }

    #[test]
    fn height_with_content() {
        let overlay =
            PanelOverlay::new(" Test ").content(vec![Line::from("line 1"), Line::from("line 2")]);
        assert_eq!(overlay.height(80), 4); // 2 content + 2 borders
    }

    #[test]
    fn height_counts_wrapped_content() {
        // M-39 regression: a 20-cell line wraps to 2 rows at inner width 10.
        let overlay = PanelOverlay::new(" Test ").content(vec![Line::from("aaaaaaaaaaaaaaaaaaaa")]);
        assert_eq!(overlay.height(12), 4); // 2 wrapped rows + 2 borders
    }

    #[test]
    fn render_basic() {
        let overlay = PanelOverlay::new(" Title ").content(vec![Line::from("Content")]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        overlay.render_into(Rect::new(0, 0, 10, 3), &mut buf);
        // Title should be present in first row
        let has_title = buf.content.iter().take(10).any(|cell| cell.symbol() == "T");
        assert!(has_title);
    }

    #[test]
    fn render_selected() {
        let overlay = PanelOverlay::new(" List ")
            .content(vec![Line::from("item 1"), Line::from("item 2")])
            .selected(1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 4));
        overlay.render_into(Rect::new(0, 0, 10, 4), &mut buf);
        // Second content line should have accent bg
        assert_eq!(buf[(1, 2)].bg, ratatui::style::Color::Rgb(0x47, 0x8b, 0xe6));
    }

    #[test]
    fn render_bottom_row_uses_lower_cell_glyphs() {
        let overlay = PanelOverlay::new(" Title ").content(vec![Line::from("Content")]);
        let area = Rect::new(0, 0, 10, 4);
        let mut buf = Buffer::empty(area);
        overlay.render_into(area, &mut buf);
        // Last row is the bottom border: corners connect to a line that sits
        // at the bottom of the cell, not the top.
        assert_eq!(buf[(0, 3)].symbol(), "▙");
        for x in 1..9 {
            assert_eq!(buf[(x, 3)].symbol(), "▁");
        }
        assert_eq!(buf[(9, 3)].symbol(), "▟");
    }
}
