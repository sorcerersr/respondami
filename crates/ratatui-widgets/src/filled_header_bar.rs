//! Filled header bar widget.
//!
//! A bordered block with a filled background header row and content area.
//! Supports expanded/collapsed display modes.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthChar;

/// A bordered block with a filled header row and content area.
///
/// Supports expanded/collapsed display modes. In collapsed mode,
/// the content is replaced with a single "▼ Output" line.
#[derive(Debug)]
pub struct FilledHeaderBar<'a> {
    /// Text for the header row.
    header_text: &'a str,
    /// Background color of the header row (white text).
    header_color: ratatui::style::Color,
    /// Border color and style.
    border_color: ratatui::style::Color,
    /// Content lines to display in expanded mode.
    content: Vec<Line<'a>>,
    /// If true, show collapsed indicator instead of content.
    collapsed: bool,
    /// Background color of the content area.
    content_bg: ratatui::style::Color,
    /// Text color of the content area.
    content_fg: ratatui::style::Color,
    /// Collapsed indicator text.
    collapsed_text: &'a str,
    /// Collapsed indicator style.
    collapsed_style: Style,
}

impl<'a> FilledHeaderBar<'a> {
    /// Create a new `FilledHeaderBar` with the given header text.
    #[must_use]
    pub fn new(header_text: &'a str) -> Self {
        Self {
            header_text,
            header_color: ratatui::style::Color::Rgb(139, 92, 246),
            border_color: ratatui::style::Color::Rgb(139, 92, 246),
            content: Vec::new(),
            collapsed: false,
            content_bg: ratatui::style::Color::Rgb(30, 30, 46),
            content_fg: ratatui::style::Color::White,
            collapsed_text: "▼ Output",
            collapsed_style: Style::default().fg(ratatui::style::Color::Gray),
        }
    }

    /// Set the header background color.
    #[must_use]
    pub fn header_color(mut self, color: ratatui::style::Color) -> Self {
        self.header_color = color;
        self
    }

    /// Set the border color.
    #[must_use]
    pub fn border_color(mut self, color: ratatui::style::Color) -> Self {
        self.border_color = color;
        self
    }

    /// Set the content lines.
    #[must_use]
    pub fn content(mut self, content: Vec<Line<'a>>) -> Self {
        self.content = content;
        self
    }

    /// Set whether the widget is in collapsed mode.
    #[must_use]
    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// Set the background color of the content area.
    #[must_use]
    pub fn content_bg(mut self, color: ratatui::style::Color) -> Self {
        self.content_bg = color;
        self
    }

    /// Set the text color of the content area.
    #[must_use]
    pub fn content_fg(mut self, color: ratatui::style::Color) -> Self {
        self.content_fg = color;
        self
    }

    /// Set the collapsed indicator text.
    #[must_use]
    pub fn collapsed_text(mut self, text: &'a str) -> Self {
        self.collapsed_text = text;
        self
    }

    /// Set the collapsed indicator style.
    #[must_use]
    pub fn collapsed_style(mut self, style: Style) -> Self {
        self.collapsed_style = style;
        self
    }

    /// Calculate the height of the widget.
    #[must_use]
    pub fn height(&self, width: usize) -> usize {
        if width == 0 {
            return 2;
        }

        let header_height = 2; // top border + header row

        if self.collapsed {
            return header_height + 1; // collapsed indicator line
        }

        if self.content.is_empty() {
            return header_height + 1; // "[no output]" line
        }

        // Calculate wrapped lines using the shared word-aware counter.
        let effective_width = width.saturating_sub(2); // border padding
        if effective_width == 0 {
            return header_height + self.content.len();
        }

        let wrapped: usize = self
            .content
            .iter()
            .map(|line| {
                let text: String = line.iter().map(|s| s.content.as_ref()).collect();
                crate::wrap::wrapped_line_count(&text, effective_width as u16, false)
            })
            .sum();
        header_height + wrapped
    }

    /// Render the widget into the buffer.
    pub fn render_into(&self, area: Rect, buf: &mut Buffer) {
        let width = area.width as usize;
        if width == 0 || area.height == 0 {
            return;
        }

        // Build content lines
        let mut content_lines: Vec<Line> = Vec::new();

        if self.collapsed {
            content_lines.push(Line::from(Span::styled(
                self.collapsed_text.to_string(),
                self.collapsed_style,
            )));
        } else if self.content.is_empty() {
            content_lines.push(Line::from(Span::styled(
                "[no output]".to_string(),
                self.collapsed_style,
            )));
        } else {
            content_lines = self.content.clone();
        }

        // Build block with colored border
        let block = Block::default().borders(Borders::ALL).border_style(
            Style::default()
                .fg(self.border_color)
                .add_modifier(ratatui::style::Modifier::BOLD),
        );

        let content_text = Text::from(content_lines);
        let paragraph = Paragraph::new(content_text)
            .block(block)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(self.content_fg).bg(self.content_bg));

        paragraph.render(area, buf);

        // Guard: the manual header fill below writes to the absolute row `area.y`,
        // which may be at/beyond the buffer bottom for clipped layouts (e.g. the
        // welcome screen on a short terminal). `Paragraph::render` above clips
        // safely; these manual writes do not, so bail out early.
        if area.y >= buf.area().y + buf.area().height {
            return;
        }

        // Overwrite the top row with the filled header bar
        let header_style = Style::default()
            .fg(ratatui::style::Color::White)
            .bg(self.header_color);

        // Fill top row with header color background.
        // Review L-52: stop at width-1 so the right border cell keeps its
        // border style instead of being overwritten with the header fill.
        for x in 0..width.saturating_sub(1) {
            let mut cell = ratatui::buffer::Cell::default();
            cell.set_symbol(" ");
            cell.set_style(header_style);
            buf[(((area.x) + x as u16), area.y)] = cell;
        }

        // Write header text starting from column 1 (inside left border).
        // Track display column position so wide characters (emoji, CJK) don't
        // cause subsequent characters to overwrite the combining half-glyph.
        // Replace control characters (\n, \r) with spaces to prevent terminal
        // from interpreting them as line breaks, which would spill header text
        // onto content rows.
        let mut col = 1;
        for c in self.header_text.chars() {
            let ch = if c == '\n' || c == '\r' { ' ' } else { c };
            let ch_width = ch.width().unwrap_or(1);
            if col + ch_width - 1 < width {
                let mut cell = ratatui::buffer::Cell::default();
                cell.set_symbol(ch.to_string().as_str());
                cell.set_style(header_style);
                buf[((area.x + (col) as u16), area.y)] = cell;
            }
            col += ch_width;
        }
    }
}

impl Widget for FilledHeaderBar<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_into(area, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn height_expanded_empty_content() {
        let widget = FilledHeaderBar::new("Test Header");
        assert_eq!(widget.height(80), 3); // 2 (header) + 1 (no output)
    }

    #[test]
    fn height_collapsed() {
        let widget = FilledHeaderBar::new("Test Header").collapsed(true);
        assert_eq!(widget.height(80), 3); // 2 (header) + 1 (collapsed indicator)
    }

    #[test]
    fn height_expanded_with_content() {
        let widget = FilledHeaderBar::new("Test Header").content(vec![
            Line::from("line 1"),
            Line::from("line 2"),
            Line::from("line 3"),
        ]);
        assert_eq!(widget.height(80), 5); // 2 (header) + 3 (content)
    }

    #[test]
    fn height_zero_width() {
        let widget = FilledHeaderBar::new("Test Header");
        assert_eq!(widget.height(0), 2);
    }

    #[test]
    fn render_collapsed() {
        let widget = FilledHeaderBar::new("Skill Activation")
            .header_color(ratatui::style::Color::Rgb(139, 92, 246))
            .collapsed(true);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        widget.render_into(Rect::new(0, 0, 20, 3), &mut buf);
        // Verify header row has filled background
        assert_eq!(buf[(1, 0)].symbol(), "S"); // "Skill Activation"
        assert_eq!(buf[(1, 0)].bg, ratatui::style::Color::Rgb(139, 92, 246));
    }

    #[test]
    fn render_expanded() {
        let widget =
            FilledHeaderBar::new("Read: src/main.rs").content(vec![Line::from("fn main() {")]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        widget.render_into(Rect::new(0, 0, 20, 3), &mut buf);
        // Header row
        assert_eq!(buf[(1, 0)].symbol(), "R");
        // Content row
        assert_eq!(buf[(1, 1)].symbol(), "f"); // "fn main() {"
    }

    #[test]
    fn render_empty_content_shows_no_output() {
        let widget = FilledHeaderBar::new("Test").content(vec![]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        widget.render_into(Rect::new(0, 0, 20, 3), &mut buf);
        // Content row
        assert_eq!(buf[(1, 1)].symbol(), "[");
    }

    // ---------------------------------------------------------------------------
    // Regression: wide characters (emoji, CJK, box-drawing) in height + render
    // ---------------------------------------------------------------------------

    #[test]
    fn wrapped_line_count_wide_chars_at_boundary() {
        // "ab😀cd" = a(1) + b(1) + 😀(2) + c(1) + d(1) = 6 display width
        // Word-aware at width 3: "ab" (line 1), "😀" (line 2), "cd" (line 3)
        assert_eq!(crate::wrap::wrapped_line_count("ab😀cd", 3, true), 3);
    }

    #[test]
    fn wrapped_line_count_wide_chars_fit() {
        // "ab😀cd" = 6 display width, width=6 → 1 line
        assert_eq!(crate::wrap::wrapped_line_count("ab😀cd", 6, true), 1);
    }

    #[test]
    fn wrapped_line_count_wider_than_line() {
        // "😀" = 2 display width, width=1 → over-wide symbol occupies
        // div_ceil(2/1) = 2 rows (safe over-count)
        assert_eq!(crate::wrap::wrapped_line_count("😀", 1, true), 2);
    }

    #[test]
    fn wrapped_line_count_box_drawing() {
        // "┌────┐" = 6 display width, width=3 → 2 lines
        assert_eq!(crate::wrap::wrapped_line_count("┌────┐", 3, true), 2);
    }

    #[test]
    fn height_wide_chars_content() {
        // Content with emoji: "a😀b" (4 display width), effective_width=2.
        // Word-aware wrapping: "a😀" fits on line 1 (1+2=3 > 2 → flush after
        // 'a', then '😀' starts line 2), 'b' on line 2. = 2 lines.
        let widget = FilledHeaderBar::new("T").content(vec![Line::from("a😀b")]);
        assert_eq!(widget.height(4), 4); // 2 (header) + 2 (wrapped content)
    }

    #[test]
    fn render_header_wide_chars_no_overlap() {
        // Header "😀test" — 😀 takes 2 cols, 't' should start at col 3 (not col 2)
        let widget = FilledHeaderBar::new("😀test");
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        widget.render_into(Rect::new(0, 0, 10, 3), &mut buf);
        // Col 0 = border, col 1-2 = 😀 (2 display cols), col 3 = 't'
        assert_eq!(buf[(1, 0)].symbol(), "😀");
        assert_eq!(buf[(3, 0)].symbol(), "t");
        assert_eq!(buf[(4, 0)].symbol(), "e");
    }

    #[test]
    fn render_header_box_drawing_no_overlap() {
        // Header "┌─┐x" — each box char is 1 display width
        let widget = FilledHeaderBar::new("┌─┐x");
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        widget.render_into(Rect::new(0, 0, 10, 3), &mut buf);
        assert_eq!(buf[(1, 0)].symbol(), "┌");
        assert_eq!(buf[(2, 0)].symbol(), "─");
        assert_eq!(buf[(3, 0)].symbol(), "┐");
        assert_eq!(buf[(4, 0)].symbol(), "x");
    }

    // ---------------------------------------------------------------------------
    // Regression: control characters (newlines) in header text
    // ---------------------------------------------------------------------------

    #[test]
    fn render_header_with_newlines_does_not_break_layout() {
        // Multi-line command (e.g. git commit with message body) produces newlines
        // in header text. These must NOT be written as cell symbols — they cause
        // the terminal to interpret them as line breaks, spilling header text
        // onto content rows.
        let widget = FilledHeaderBar::new("bash: rtk git commit -m \"fix\n\nbody text here\"")
            .content(vec![Line::from("content line 1")]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 4));
        widget.render_into(Rect::new(0, 0, 40, 4), &mut buf);

        // Row 0 = header row. Should start with 'b' (from "bash").
        assert_eq!(buf[(1, 0)].symbol(), "b");

        // Row 1 = content row. Should contain "content line 1", NOT header text.
        assert_eq!(buf[(1, 1)].symbol(), "c");

        // Verify no newline characters leaked into the buffer as symbols
        for y in 0..4u16 {
            for x in 0..40u16 {
                let sym = buf[(x, y)].symbol();
                assert!(
                    sym != "\n" && sym != "\r",
                    "Control character leaked into buffer at ({x}, {y}): {sym:?}"
                );
            }
        }
    }

    #[test]
    fn render_header_newlines_replaced_with_spaces() {
        // Newlines in header text should be replaced with spaces so the text
        // remains readable on a single line.
        // "line1\nline2\r\nline3" → "line1 line2  line3" (\r\n → two spaces)
        let widget = FilledHeaderBar::new("line1\nline2\r\nline3");
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 3));
        widget.render_into(Rect::new(0, 0, 30, 3), &mut buf);

        // All text should be on row 0, with spaces where newlines were.
        assert_eq!(buf[(1, 0)].symbol(), "l"); // 'l' from "line1"
        // col 1-5: line1, col 6: space (was \n), col 7: 'l' from "line2"
        assert_eq!(buf[(7, 0)].symbol(), "l");
        // Row 1 should be the content area, not header text
        assert_eq!(buf[(1, 1)].symbol(), "["); // "[no output]"
    }

    #[test]
    fn render_header_only_newlines() {
        // Edge case: header is only newlines
        let widget = FilledHeaderBar::new("\n\n\n");
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        widget.render_into(Rect::new(0, 0, 10, 3), &mut buf);

        // Row 0 should be filled with spaces (newlines → spaces).
        // Review L-52: the right border cell (col 9) keeps its border style,
        // so only cols 0..8 are header fill.
        for x in 0..9u16 {
            assert_eq!(
                buf[(x, 0)].symbol(),
                " ",
                "Unexpected char at col {}: {:?}",
                x,
                buf[(x, 0)].symbol()
            );
        }
        // Col 9 is the right border — should be "┐" (top-right corner).
        assert_eq!(buf[(9, 0)].symbol(), "┐");
    }

    // ---------------------------------------------------------------------------
    // Regression: wide characters in content (ceiling division)
    // ---------------------------------------------------------------------------

    #[test]
    fn height_ceiling_division_vs_actual() {
        // Regression: ceiling division gave wrong answer for wide chars
        // "a😀b" (4 display width), effective_width=2
        // Ceiling: 4.div_ceil(2) = 2 (happens to match here)
        // Word-aware: "a😀" / "b" = 2 lines
        let widget = FilledHeaderBar::new("T").content(vec![Line::from("a😀b")]);
        let h = widget.height(4); // effective_width = 4 - 2 = 2
        assert_eq!(h, 4); // 2 (header) + 2 (wrapped lines)
    }

    // ---------------------------------------------------------------------------
    // Regression: H-2 — header fill at/above the buffer bottom must not panic
    // ---------------------------------------------------------------------------

    #[test]
    fn render_at_buffer_bottom_does_not_panic() {
        // The area's top row sits exactly on the buffer's last row. The manual
        // header fill writes to `area.y`; pre-fix this indexed the buffer fine,
        // but a row one past the bottom would panic. Render at the bottom row.
        let widget = FilledHeaderBar::new("Test").content(vec![Line::from("x")]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        widget.render_into(Rect::new(0, 2, 20, 1), &mut buf);
        // Header row (row 2) is filled and readable.
        assert_eq!(buf[(1, 2)].symbol(), "T");
    }

    #[test]
    fn render_above_buffer_bottom_does_not_panic() {
        // The area's top row is beyond the buffer bottom (clipped layout). The
        // guard must bail out before the manual header fill writes out of bounds.
        let widget = FilledHeaderBar::new("Test").content(vec![Line::from("x")]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        // area.y = 5 > buffer bottom (3). Must not panic.
        widget.render_into(Rect::new(0, 5, 20, 1), &mut buf);
    }

    #[test]
    fn render_zero_height_does_not_panic() {
        // A zero-height panel (fully clipped) is a no-op.
        let widget = FilledHeaderBar::new("Test").content(vec![Line::from("x")]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 3));
        widget.render_into(Rect::new(0, 0, 20, 0), &mut buf);
    }

    // ---------------------------------------------------------------------------
    // Indentation preservation (trim: false) — regression for flattened cards
    // ---------------------------------------------------------------------------

    #[test]
    fn render_preserves_leading_indentation() {
        let widget = FilledHeaderBar::new("read: src/main.rs").content(vec![
            Line::from("fn main() {"),
            Line::from("    let x = 1;"),
            Line::from("        nested();"),
        ]);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 5));
        widget.render_into(Rect::new(0, 0, 20, 5), &mut buf);
        // Row 1 is the first content line; rows 2-3 carry 4 and 8 spaces.
        assert_eq!(buf[(1, 1)].symbol(), "f");
        assert_eq!(buf[(1, 2)].symbol(), " ");
        assert_eq!(buf[(5, 2)].symbol(), "l");
        assert_eq!(buf[(1, 3)].symbol(), " ");
        assert_eq!(buf[(9, 3)].symbol(), "n");
    }

    #[test]
    fn height_matches_render_for_indented_lines() {
        let widget = FilledHeaderBar::new("T")
            .content(vec![Line::from("    abcdefghij"), Line::from("        xy")]);
        for width in [12u16, 14, 16, 20, 30] {
            let height = widget.height(width as usize);
            // Render three rows taller than `height`: if `height` under-counted,
            // the extra interior rows would carry content instead of blank.
            let mut buf = Buffer::empty(Rect::new(0, 0, width, height as u16 + 3));
            widget.render_into(Rect::new(0, 0, width, height as u16 + 3), &mut buf);
            for y in height..height + 2 {
                for x in 1..width.saturating_sub(1) {
                    assert_eq!(
                        buf[(x, y as u16)].symbol(),
                        " ",
                        "content leaked past height at width {width}, row {y}"
                    );
                }
            }
            // And the second content line must actually be drawn within `height`.
            let mut exact = Buffer::empty(Rect::new(0, 0, width, height as u16));
            widget.render_into(Rect::new(0, 0, width, height as u16), &mut exact);
            let drawn: String = (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| exact[(x, y as u16)].symbol())
                        .collect::<String>()
                })
                .collect();
            assert!(drawn.contains("xy"), "second line drawn at width {width}");
        }
    }

    #[test]
    fn render_long_indented_line_wraps_inside_border() {
        let widget =
            FilledHeaderBar::new("T").content(vec![Line::from(format!("    {}", "a".repeat(30)))]);
        let height = widget.height(20);
        assert!(height > 3, "indented long line must wrap: height {height}");
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, height as u16));
        widget.render_into(Rect::new(0, 0, 20, height as u16), &mut buf);
        assert_eq!(buf[(1, 1)].symbol(), " ");
        assert_eq!(buf[(5, 1)].symbol(), "a");
        assert_eq!(buf[(1, 2)].symbol(), "a");
        assert_eq!(buf[(19, 1)].symbol(), "│");
        assert_eq!(buf[(19, 2)].symbol(), "│");
    }
}
