//! Heading block rendering.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Text;
use ratatui::widgets::{Paragraph, Widget, Wrap};

use crate::theme::MdTheme;

pub fn render(text: &Text<'static>, level: u8, area: Rect, buf: &mut Buffer, theme: &dyn MdTheme) {
    let para = Paragraph::new(text.clone())
        .style(theme.heading_style_for_level(level))
        .wrap(Wrap { trim: true });
    para.render(area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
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
    fn render_basic_heading() {
        let text = Text::from("Title");
        let area = Rect::new(0, 0, 10, 2);
        let mut buf = Buffer::empty(area);
        render(&text, 1, area, &mut buf, &TestTheme);
        let got: String = buf
            .content
            .iter()
            .map(|c| c.symbol().chars().next().unwrap_or(' '))
            .collect();
        assert!(got.starts_with("Title"));
    }

    #[test]
    fn render_heading_zero_area() {
        let text = Text::from("Title");
        let area = Rect::new(0, 0, 0, 0);
        let mut buf = Buffer::empty(area);
        render(&text, 2, area, &mut buf, &TestTheme);
    }

    #[test]
    fn heading_style_for_level_default_delegates() {
        // Review L-46: the default theme method delegates to heading_style(),
        // so themes that don't override keep identical rendering.
        struct T;
        impl crate::theme::MdTheme for T {
            fn text_style(&self) -> Style {
                Style::default()
            }
            fn heading_style(&self) -> Style {
                Style::default().fg(Color::Red)
            }
            fn text_muted_color(&self) -> Color {
                Color::Gray
            }
            fn link_style(&self) -> Style {
                Style::default()
            }
            fn inline_code_style(&self) -> Style {
                Style::default()
            }
            fn list_bullet_style(&self) -> Style {
                Style::default()
            }
            fn code_block_style(&self) -> Style {
                Style::default()
            }
            fn text_dim_color(&self) -> Color {
                Color::DarkGray
            }
            fn text_muted_style(&self) -> Style {
                Style::default()
            }
        }
        let t = T;
        assert_eq!(t.heading_style_for_level(1), t.heading_style());
        assert_eq!(t.heading_style_for_level(6), t.heading_style());
    }
}
