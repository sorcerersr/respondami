//! Code block rendering.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};

use crate::theme::MdTheme;

pub fn render(lang: &str, content: &str, area: Rect, buf: &mut Buffer, theme: &dyn MdTheme) {
    let border_style = Style::default().fg(theme.text_dim_color());
    let block = Block::new()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(border_style);
    let inner = block.inner(area);

    // Fill with dark bg (covers sides where no border exists)
    let bg_fill = Paragraph::new(Text::from(vec![])).style(theme.code_block_style());
    bg_fill.render(area, buf);

    block.render(area, buf);

    if inner.width > 0 && inner.height > 0 {
        let title = if lang.is_empty() { "Code" } else { lang };
        let mut lines: Vec<Line> = vec![Line::from(Span::styled(
            format!(" {} ", title),
            Style::default().fg(theme.text_dim_color()),
        ))];
        lines.extend(
            content
                .lines()
                .map(|line| Line::from(Span::styled(line.to_string(), theme.inline_code_style()))),
        );
        let text = Text::from(lines);
        let para = Paragraph::new(text).wrap(Wrap { trim: false });
        para.render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier, Style};

    struct TestTheme;
    impl crate::theme::MdTheme for TestTheme {
        fn text_style(&self) -> Style {
            Style::default()
        }
        fn heading_style(&self) -> Style {
            Style::default().add_modifier(Modifier::BOLD)
        }
        fn text_muted_color(&self) -> Color {
            Color::Gray
        }
        fn link_style(&self) -> Style {
            Style::default().fg(Color::Blue)
        }
        fn inline_code_style(&self) -> Style {
            Style::default().fg(Color::Cyan)
        }
        fn list_bullet_style(&self) -> Style {
            Style::default().fg(Color::Green)
        }
        fn code_block_style(&self) -> Style {
            Style::default().bg(Color::Rgb(30, 30, 30))
        }
        fn text_dim_color(&self) -> Color {
            Color::DarkGray
        }
        fn text_muted_style(&self) -> Style {
            Style::default().fg(Color::DarkGray)
        }
    }

    #[test]
    fn render_with_language() {
        let area = Rect::new(0, 0, 20, 5);
        let mut buf = Buffer::empty(area);
        render("rust", "fn main() {}", area, &mut buf, &TestTheme);
        let got: String = buf
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(got.contains("rust"), "Should contain language title");
        assert!(got.contains("fn main"), "Should contain code");
    }

    #[test]
    fn render_empty_language_shows_code() {
        let area = Rect::new(0, 0, 20, 5);
        let mut buf = Buffer::empty(area);
        render("", "let x = 1;", area, &mut buf, &TestTheme);
        let got: String = buf
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(
            got.contains("Code"),
            "Should show 'Code' for empty language"
        );
    }

    #[test]
    fn render_multiline_content() {
        let area = Rect::new(0, 0, 20, 8);
        let mut buf = Buffer::empty(area);
        render(
            "python",
            "def foo():\n    return 1",
            area,
            &mut buf,
            &TestTheme,
        );
        let got: String = buf
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(got.contains("def foo"));
        assert!(got.contains("return 1"));
    }

    #[test]
    fn render_empty_content() {
        let area = Rect::new(0, 0, 20, 4);
        let mut buf = Buffer::empty(area);
        render("txt", "", area, &mut buf, &TestTheme);
        let got: String = buf
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(got.contains("txt"), "Should still show language title");
    }

    #[test]
    fn render_small_area() {
        let area = Rect::new(0, 0, 2, 2);
        let mut buf = Buffer::empty(area);
        render("rust", "code", area, &mut buf, &TestTheme);
        // Should not panic
    }

    #[test]
    fn render_zero_area() {
        let area = Rect::new(0, 0, 0, 0);
        let mut buf = Buffer::empty(area);
        render("rust", "code", area, &mut buf, &TestTheme);
        // Should not panic — inner area will be 0
    }

    #[test]
    fn render_long_line_not_clipped_at_computed_height() {
        // H-8 / AC-2 regression: a buffer sized by content_block_height must
        // fit the wrapped rows of an over-long line. The TOP|BOTTOM border
        // block keeps the full width as inner width, so 40 chars at width 20
        // wrap to 2 rows of 20.
        let block = crate::ContentBlock::CodeBlock {
            lang: "".into(),
            content: "x".repeat(40),
        };
        let height = crate::height::content_block_height(&block, 20, &TestTheme);
        assert_eq!(height, 6, "4 + 2 wrapped rows");
        let area = Rect::new(0, 0, 20, height as u16);
        let mut buf = Buffer::empty(area);
        render("", &"x".repeat(40), area, &mut buf, &TestTheme);

        let x_count = buf.content.iter().filter(|c| c.symbol() == "x").count();
        assert_eq!(x_count, 40, "all 40 chars must render, none clipped");
        let full_row_exists = (0..area.height).any(|y| {
            (0..area.width)
                .filter(|x| buf[(*x, y)].symbol() == "x")
                .count()
                == 20
        });
        assert!(
            full_row_exists,
            "a full 20-char wrapped row must be present"
        );
    }

    #[test]
    fn render_long_language_title_not_clipped() {
        // M-1' regression: the title " {lang} " is the first rendered line and
        // wraps like any other line. A fence language longer than the width
        // must be counted in the height and fully rendered.
        let lang = "rust-very-long-fence-language"; // 28 chars
        let block = crate::ContentBlock::CodeBlock {
            lang: lang.into(),
            content: "fn main() {}".into(),
        };
        // Width 12: " rust-very-long-fence-language " wraps to 3 rows (12+12+8).
        let height = crate::height::content_block_height(&block, 12, &TestTheme);
        assert_eq!(height, 3 + 3 + 1, "3 fixed + 3 title rows + 1 content row");
        let area = Rect::new(0, 0, 12, height as u16);
        let mut buf = Buffer::empty(area);
        render(lang, "fn main() {}", area, &mut buf, &TestTheme);

        // Every char of the title must appear somewhere in the buffer.
        let title_chars: Vec<char> = format!(" {lang} ").chars().collect();
        let rendered: Vec<char> = buf
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        for ch in &title_chars {
            assert!(rendered.contains(ch), "title char {ch:?} must render");
        }
        // The tail of the title ("age ") must be present: find 'a','g','e' in sequence.
        let tail = "age";
        let tail_found = rendered
            .windows(3)
            .any(|w| w == tail.chars().collect::<Vec<_>>().as_slice());
        assert!(tail_found, "title tail {tail:?} must render, not clip");
    }
}
