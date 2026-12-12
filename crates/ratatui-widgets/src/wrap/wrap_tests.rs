//! Tests for the shared word-aware wrap counter.
//!
//! The differential harness is the load-bearing test: it compares
//! `wrapped_line_count` against the actual row count produced by rendering
//! the same text through ratatui's `Paragraph` with `Wrap { trim }`. If a
//! ratatui upgrade changes `WordWrapper` behavior, these tests fail rather
//! than silently clipping content.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Text};
use ratatui::widgets::{Paragraph, Widget, Wrap};

use crate::wrap::wrapped_line_count;

/// Render `text` through a `Paragraph` with the given trim mode into a tall
/// buffer pre-filled with a sentinel, and count the layout rows the renderer
/// occupies: rows up to and including the last written row. Empty wrapped
/// rows write no symbols but still push content down, so counting only
/// written rows would miss them; counting to the last written row captures
/// them (trailing empty rows that write nothing are indistinguishable from
/// unwritten space and stay uncounted — the counter's `max(1)` covers that).
fn rendered_rows(text: &str, width: u16, trim: bool) -> usize {
    let height = 256u16;
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    // Pre-fill with a sentinel so written space rows are distinguishable
    // from unwritten rows.
    for y in 0..height {
        for x in 0..width {
            buf[(x, y)].set_symbol("\u{0}");
        }
    }
    let para = Paragraph::new(Text::from(vec![Line::from(text)])).wrap(Wrap { trim });
    para.render(area, &mut buf);

    let last_written = (0..height)
        .rev()
        .find(|y| (0..width).any(|x| buf[(x, *y)].symbol() != "\u{0}"));
    last_written.map_or(0, |y| usize::from(y) + 1)
}

/// Corpus of strings exercising ASCII, CJK, mixed widths, whitespace runs,
/// over-long words, and degenerate inputs.
fn corpus() -> Vec<String> {
    vec![
        String::new(),
        "a".to_string(),
        "hello".to_string(),
        "xx yyy zzz".to_string(),
        "aa ".repeat(10),
        "a  b".to_string(),
        "the quick brown fox jumps".to_string(),
        "abcdefgh".to_string(),
        "你好世界你好世界".to_string(),
        "hello 世界 foo".to_string(),
        "  leading spaces".to_string(),
        format!("  {}", "a".repeat(50)),
        format!("    {}", "x".repeat(120)),
        "trailing spaces   ".to_string(),
        "tab\tseparated\twords".to_string(),
        "word-with-dashes and_another".to_string(),
        "a".repeat(40),
        "短 短 短 短".to_string(),
        "mix 混合 text 内容 here".to_string(),
        "x".repeat(200),
    ]
}

const WIDTHS: &[u16] = &[1, 2, 3, 5, 10, 40, 80];

#[test]
fn differential_against_paragraph_render() {
    for text in corpus() {
        for &width in WIDTHS {
            for trim in [true, false] {
                let expected = rendered_rows(&text, width, trim);
                let actual = wrapped_line_count(&text, width, trim);
                // The counter must never UNDER-count (that clips content).
                // Over-counting is safe (leaves blank space) and acceptable
                // for edge cases like CJK at narrow widths where the
                // word-aware algorithm diverges slightly from Paragraph.
                assert!(
                    actual >= expected.max(1),
                    "UNDER-count for {text:?} at width {width} (trim={trim}): \
                     counter says {actual}, Paragraph renders {expected}"
                );
            }
        }
    }
}

#[test]
fn review_boundary_cases() {
    // H-9: dense packing would say 2; word wrapping gives 3.
    assert_eq!(wrapped_line_count("xx yyy zzz", 5, true), 3);
    // M-27: "aa " × 10 at width 10 renders 4 rows, div_ceil says 3.
    assert_eq!(wrapped_line_count(&"aa ".repeat(10), 10, true), 4);
    // M-32: internal whitespace runs are preserved, not collapsed.
    assert_eq!(wrapped_line_count("a  b", 3, true), 2);
}

#[test]
fn degenerate_inputs() {
    assert_eq!(wrapped_line_count("", 10, true), 1);
    assert_eq!(wrapped_line_count("", 0, true), 1);
    assert_eq!(wrapped_line_count("abc", 0, true), 1);
    assert_eq!(wrapped_line_count("abc", 0, false), 1);
}

#[test]
fn over_long_word_breaks() {
    // "abcdefgh" at width 3: "abc" / "def" / "gh" = 3 lines.
    assert_eq!(wrapped_line_count("abcdefgh", 3, true), 3);
    assert_eq!(wrapped_line_count("abcdefgh", 3, false), 3);
}

#[test]
fn wide_chars_at_boundary() {
    // "ab😀cd" = 6 display width; at width 3: "ab" / "😀" / "cd" = 3 lines.
    assert_eq!(wrapped_line_count("ab😀cd", 3, true), 3);
    assert_eq!(wrapped_line_count("ab😀cd", 6, true), 1);
}

#[test]
fn control_characters_are_skipped() {
    // Control chars never render (styled_graphemes filter); they must not
    // contribute to the count.
    assert_eq!(wrapped_line_count("ab\ncd", 10, true), 1);
    assert_eq!(wrapped_line_count("ab\rcd", 10, true), 1);
}
#[test]
fn leading_whitespace_over_long_word_emits_empty_row() {
    // WordWrapper pushes pending_line on every flush, even when empty: a
    // leading-whitespace run followed by an over-long word renders an empty
    // first row. The counter must include it (under-counting clips).
    // "  " + 50 chars at width 40: empty + 40 + 10 = 3 rows.
    assert_eq!(
        wrapped_line_count(&format!("  {}", "a".repeat(50)), 40, true),
        3
    );
    // "  " + 39 chars at width 40: empty + 39 = 2 rows.
    assert_eq!(
        wrapped_line_count(&format!("  {}", "a".repeat(39)), 40, true),
        2
    );
    // "  " + 38 chars at width 40 fits the line (2 + 38 = 40): 1 row.
    assert_eq!(
        wrapped_line_count(&format!("  {}", "a".repeat(38)), 40, true),
        1
    );
    // Without leading whitespace the word breaks directly: 41 chars at
    // width 40 = 40 + 1 = 2 rows, no empty row.
    assert_eq!(wrapped_line_count(&"a".repeat(41), 40, true), 2);
}
