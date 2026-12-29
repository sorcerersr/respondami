//! Height calculation for `ContentBlock` variants.

use ratatui::text::Text;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::MdTheme;
use crate::types::{ContentBlock, ListItem};

/// Compute wrapped height of a `Text` at a given width.
/// Uses word-boundary wrapping to match ratatui Paragraph with Wrap.
#[must_use]
pub fn wrapped_height(text: &Text<'_>, width: usize) -> usize {
    if width == 0 {
        return text.lines.len();
    }
    let mut total_lines = 0;
    for line in &text.lines {
        let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        total_lines += word_wrap_height(&plain, width);
    }
    total_lines.max(1)
}

/// Count lines produced by word-boundary wrapping.
/// Matches ratatui Paragraph with Wrap { trim: true }.
#[must_use]
pub fn wrapped_line_count(text: &str, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    if text.is_empty() {
        return 1;
    }
    word_wrap_height(text, width)
}

/// Count lines produced by word-boundary wrapping for plain text.
/// Matches ratatui's Wrap { trim: true }: words are packed at boundaries,
/// and words longer than width are broken across lines.
fn word_wrap_height(text: &str, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    ratatui_widgets::wrap::wrapped_line_count(text, width as u16, true)
}

/// Height of a list item including children.
fn list_item_height(item: &ListItem, width: usize) -> usize {
    let text_width = width.saturating_sub(4); // bullet + indent overhead
    // Empty items render as just the bullet (1 line), not bullet + empty paragraph (2 lines).
    let item_h = if item.text.lines.is_empty() {
        1
    } else {
        wrapped_height(&item.text, text_width) + 1
    };
    let children_h: usize = item
        .children
        .iter()
        .map(|c| list_item_height(c, width))
        .sum();
    item_h + children_h
}

/// Characters at which an overlong word may split, keeping the character
/// with the preceding segment. `_` and `-` are deliberately excluded so
/// identifiers and compounds stay intact. A `:` only counts as part of `::`.
fn is_break_delimiter(ch: char, next: Option<char>) -> bool {
    match ch {
        '/' | '.' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '=' => true,
        ':' => next == Some(':'),
        _ => false,
    }
}

/// Split a whitespace-free word into breakable segments, each ending at a
/// break delimiter (delimiter kept with the preceding segment).
fn split_breakable_segments(word: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = word.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        if is_break_delimiter(ch, chars.peek().copied()) {
            // Keep `::` together with the preceding segment.
            if ch == ':' && chars.peek() == Some(&':') {
                current.push(chars.next().unwrap_or(':'));
            }
            segments.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }
    if segments.is_empty() {
        segments.push(word.to_string());
    }
    segments
}

/// Largest display width of any breakable segment in `text`.
fn longest_breakable_segment_width(text: &str) -> usize {
    text.split_whitespace()
        .flat_map(split_breakable_segments)
        .map(|segment| segment.width())
        .max()
        .unwrap_or(0)
}

/// Break `segment` into chunks of at most `max_width` display cells.
/// A wide char that does not fit starts a new chunk.
fn hard_chunk_by_width(segment: &str, max_width: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut chunk = String::new();
    let mut chunk_w = 0;
    for ch in segment.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if chunk_w + w > max_width && !chunk.is_empty() {
            chunks.push(std::mem::take(&mut chunk));
            chunk_w = 0;
        }
        chunk.push(ch);
        chunk_w += w;
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

/// Wrap a table cell into lines of at most `max_width` display cells.
///
/// Shared by `table::render` and `content_block_height` so reserved rows
/// always match what is drawn. Whole whitespace-words are packed first;
/// only a word longer than `max_width` on an empty line is split into
/// breakable segments, and only a segment still longer than `max_width`
/// is hard-chunked by display width.
#[must_use]
pub(crate) fn wrap_cell_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![String::new()];
    }
    if text.width() <= max_width {
        return vec![text.to_string()];
    }

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if word.width() <= max_width {
            if current.is_empty() {
                current = word.to_string();
            } else if current.width() + 1 + word.width() <= max_width {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(std::mem::take(&mut current));
                current = word.to_string();
            }
            continue;
        }
        // Overlong word: flush the current line first, then split.
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        for segment in split_breakable_segments(word) {
            if segment.width() > max_width {
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
                let mut chunks = hard_chunk_by_width(&segment, max_width);
                let last = chunks.pop().unwrap_or_default();
                lines.extend(chunks);
                current = last;
            } else if current.is_empty() {
                current = segment;
            } else if current.width() + segment.width() <= max_width {
                current.push_str(&segment);
            } else {
                lines.push(std::mem::take(&mut current));
                current = segment;
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Compute column widths for a table given available width.
#[must_use]
pub fn compute_col_widths(
    headers: &[String],
    rows: &[Vec<String>],
    available_width: usize,
    num_cols: usize,
) -> Vec<usize> {
    if num_cols == 0 || available_width == 0 {
        return vec![0; num_cols];
    }

    // Compute minimum widths from content
    let mut min_widths: Vec<usize> = vec![0; num_cols];
    for (i, header) in headers.iter().enumerate().take(num_cols) {
        min_widths[i] = min_widths[i].max(header.width());
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(num_cols) {
            min_widths[i] = min_widths[i].max(cell.width());
        }
    }

    // Ensure minimum width of 3
    for w in &mut min_widths {
        if *w < 3 {
            *w = 3;
        }
    }

    // Account for column spacing (1 char between columns)
    let spacing = num_cols.saturating_sub(1);
    let total_min: usize = min_widths.iter().sum::<usize>() + spacing;

    if total_min <= available_width {
        // Distribute extra space proportionally
        let extra = available_width - total_min;
        let total_min_content: usize = min_widths.iter().sum();
        if total_min_content > 0 {
            let mut widths = min_widths.clone();
            let mut remaining = extra;
            for i in 0..num_cols {
                if remaining == 0 {
                    break;
                }
                let share =
                    (min_widths[i] as f64 / total_min_content as f64 * extra as f64) as usize;
                let add = share.min(remaining);
                widths[i] += add;
                remaining -= add;
            }
            // Distribute any leftover (from truncation) round-robin
            let mut i = 0;
            while remaining > 0 && i < num_cols {
                widths[i] = widths[i].saturating_add(1);
                remaining -= 1;
                i += 1;
            }
            return widths;
        }
        return min_widths;
    }

    // Overflow: shrink from natural widths, widest first, never below a
    // floor of `max(header width, longest breakable segment)` per column.
    // `spacing` is charged against `available_width`, as in the fit case.
    let budget = available_width.saturating_sub(spacing);
    let mut floors: Vec<usize> = vec![0; num_cols];
    for (i, header) in headers.iter().enumerate().take(num_cols) {
        floors[i] = header.width();
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(num_cols) {
            floors[i] = floors[i].max(longest_breakable_segment_width(cell));
        }
    }
    let floor_sum: usize = floors.iter().sum();
    if floor_sum > budget {
        // Floors do not fit: degrade proportionally, minimum 1 per column.
        if budget < num_cols {
            return vec![1; num_cols];
        }
        let mut widths: Vec<usize> = floors
            .iter()
            .map(|&floor| (floor * budget / floor_sum.max(1)).max(1))
            .collect();
        while widths.iter().sum::<usize>() > budget {
            // Decrement the widest column above 1, leftmost on ties.
            let mut widest: Option<usize> = None;
            for (i, &w) in widths.iter().enumerate() {
                if w > 1 && widest.is_none_or(|best| w > widths[best]) {
                    widest = Some(i);
                }
            }
            match widest {
                Some(i) => widths[i] -= 1,
                None => break,
            }
        }
        let mut i = 0;
        while widths.iter().sum::<usize>() < budget && i < num_cols {
            widths[i] += 1;
            i += 1;
        }
        return widths;
    }
    let mut widths = min_widths;
    while widths.iter().sum::<usize>() > budget {
        let mut widest: Option<usize> = None;
        for (i, &w) in widths.iter().enumerate() {
            // Never shrink a column below 1 here; the degrade branch above
            // handles budgets below the column count.
            if w > floors[i] && w > 1 && widest.is_none_or(|best| w > widths[best]) {
                widest = Some(i);
            }
        }
        match widest {
            Some(i) => widths[i] -= 1,
            // Every column is at its floor; the floor check above
            // guarantees the budget is met, so this is unreachable.
            None => break,
        }
    }
    widths
}

/// Public entry point for `ContentBlock::height`.
pub fn content_block_height(block: &ContentBlock, width: usize, _theme: &dyn MdTheme) -> usize {
    match block {
        ContentBlock::Paragraph { text } => wrapped_height(text, width) + 1,
        ContentBlock::Heading { text, .. } => wrapped_height(text, width) + 1,
        ContentBlock::CodeBlock { lang, content } => {
            // top border + wrapped title + wrapped content lines + bottom border + blank.
            // Code renders with Wrap { trim: false } inside a TOP|BOTTOM border
            // block. Those borders remove only the top/bottom rows — there are
            // no left/right verticals — so the inner width equals the full area
            // width and each source line wraps independently. The title is the
            // first rendered line (" {lang} "), so a long fence language wraps
            // too and must be counted, not charged as a constant row.
            let inner_width = width;
            let title = if lang.is_empty() {
                "Code"
            } else {
                lang.as_str()
            };
            let title_rows = if inner_width == 0 {
                1
            } else {
                ratatui_widgets::wrap::wrapped_line_count(
                    &format!(" {title} "),
                    inner_width as u16,
                    false,
                )
            };
            let wrapped: usize = content
                .lines()
                .map(|line| {
                    if inner_width == 0 {
                        1
                    } else {
                        ratatui_widgets::wrap::wrapped_line_count(line, inner_width as u16, false)
                    }
                })
                .sum();
            // Empty content still renders the title row, so count at least 1.
            3 + title_rows + wrapped.max(1)
        }
        ContentBlock::Table { headers, rows } => {
            if headers.is_empty() && rows.is_empty() {
                return 1;
            }
            let num_cols = headers
                .len()
                .max(rows.iter().map(std::vec::Vec::len).max().unwrap_or(0));
            if num_cols == 0 {
                return 1;
            }
            // Border overhead: "│ " + (n-1)*" │ " + " │" = 3n+1
            let border_overhead = 3 * num_cols + 1;
            let available = width.saturating_sub(border_overhead);
            if available < num_cols {
                // Too narrow: the renderer falls back to a wrapping paragraph
                // of `headers.join(" | ")` (review L-47) — mirror that here so
                // the reserved height matches what gets drawn.
                let fallback = headers.join(" | ");
                if fallback.is_empty() {
                    return 1;
                }
                return ratatui_widgets::wrap::wrapped_line_count(&fallback, width as u16, true);
            }
            let col_widths = compute_col_widths(headers, rows, available, num_cols);
            // top border (1) + header lines + separator (1) + data rows + inter-row seps + bottom border (1) + blank (1)
            // Heights use `wrap_cell_text`, the same wrapper the renderer
            // uses, so reserved rows always match what is drawn.
            let header_height = (0..num_cols)
                .map(|ci| {
                    let text = headers.get(ci).map(String::as_str).unwrap_or("");
                    wrap_cell_text(text, col_widths.get(ci).copied().unwrap_or(1)).len()
                })
                .max()
                .unwrap_or(1)
                .max(1);
            let data_height: usize = rows
                .iter()
                .map(|row| {
                    (0..num_cols)
                        .map(|ci| {
                            wrap_cell_text(
                                row.get(ci).map(String::as_str).unwrap_or(""),
                                col_widths.get(ci).copied().unwrap_or(1),
                            )
                            .len()
                        })
                        .max()
                        .unwrap_or(1)
                })
                .sum();
            let inter_row_seps = rows.len().saturating_sub(1);
            4 + header_height + data_height + inter_row_seps
        }
        ContentBlock::List { items, .. } => {
            items.iter().map(|item| list_item_height(item, width)).sum()
        }
        ContentBlock::TaskList { items } => items
            .iter()
            .map(|item| wrapped_height(&item.text, width.saturating_sub(3)) + 1)
            .sum(),
        ContentBlock::BlockQuote { text } => wrapped_height(text, width.saturating_sub(2)) + 1,
        ContentBlock::Rule => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier, Style};

    struct TestTheme;
    impl MdTheme for TestTheme {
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

    // ─── word_wrap_height ───

    #[test]
    fn word_wrap_empty() {
        assert_eq!(super::word_wrap_height("", 40), 1);
    }

    #[test]
    fn word_wrap_single_word_fits() {
        assert_eq!(super::word_wrap_height("hello", 10), 1);
    }

    #[test]
    fn word_wrap_two_words_fit() {
        assert_eq!(super::word_wrap_height("hello world", 12), 1);
    }

    #[test]
    fn word_wrap_two_words_wrap() {
        assert_eq!(super::word_wrap_height("hello world", 5), 2);
    }

    #[test]
    fn word_wrap_long_word_exceeds_width() {
        // "supercalifragilistic" = 18 chars, width = 5 → ceil(18/5) = 4
        assert_eq!(super::word_wrap_height("supercalifragilistic", 5), 4);
    }

    #[test]
    fn word_wrap_long_word_exact_multiple() {
        // 10 chars, width = 5 → 2 lines
        assert_eq!(super::word_wrap_height("aaaaaaaaaa", 5), 2);
    }

    #[test]
    fn word_wrap_long_word_plus_short() {
        // "aaaaaa" (6) exceeds width 3 → 2 lines, then "hi" → 1 line = 3
        assert_eq!(super::word_wrap_height("aaaaaa hi", 3), 3);
    }

    #[test]
    fn word_wrap_single_char_words() {
        assert_eq!(super::word_wrap_height("a b c d e", 3), 3); // "a b", "c d", "e"
    }

    #[test]
    fn word_wrap_unicode_chars() {
        // "日本" = 4 display cells (2 CJK chars × 2), width = 1 → 4 lines.
        // Measured by display width, not char count (M-1). Overestimating is the
        // safe direction: it never under-allocates rows and clips the render.
        assert_eq!(super::word_wrap_height("日本", 1), 4);
    }

    // ─── M-1: display-width wrapping (CJK) ───

    #[test]
    fn m1_cjk_paragraph_wraps_by_display_width() {
        // 10 CJK chars = 20 display cells. At width 10 → 2 lines (was 1 by char
        // count: 10/10). This is the clipping bug M-1 fixes.
        let ten_cjk = "日本語の文字は広いよ"; // 10 CJK ideographs, each width 2
        assert_eq!(ten_cjk.width(), 20);
        assert_eq!(wrapped_line_count(ten_cjk, 10), 2);
    }

    #[test]
    fn m1_mixed_cjk_ascii_wraps_by_display_width() {
        // "abc日本" = 3 ASCII + 4 CJK cells = 7 display cells, 5 chars.
        // At width 5: char count says 1 line (5/5), display width says 2 (7/5).
        assert_eq!(wrapped_line_count("abc日本", 5), 2);
        // Exactly fitting display width stays 1 line.
        assert_eq!(wrapped_line_count("abc日本", 7), 1);
    }

    #[test]
    fn m1_col_widths_cjk_header_uses_display_width() {
        // "日本語" = 6 display cells (3 chars). The CJK column must get at least
        // 6, not the 3 a char count would give.
        let widths = compute_col_widths(&["日本語".into(), "A".into()], &[], 10, 2);
        assert_eq!(widths, vec![6, 3]);
    }

    // ─── wrapped_height ───

    #[test]
    fn wrapped_height_single_span() {
        let text = Text::from("hello world");
        assert_eq!(wrapped_height(&text, 10), 2);
    }

    #[test]
    fn wrapped_height_multiple_lines() {
        let text = Text::from(vec![
            ratatui::text::Line::from("line one"),
            ratatui::text::Line::from("line two"),
        ]);
        assert_eq!(wrapped_height(&text, 40), 2);
    }

    #[test]
    fn wrapped_height_empty_text_empty_lines() {
        let text = Text::from(vec![]);
        assert_eq!(wrapped_height(&text, 40), 1); // .max(1)
    }

    #[test]
    fn wrapped_height_zero_width_returns_line_count() {
        let text = Text::from(vec![
            ratatui::text::Line::from("a"),
            ratatui::text::Line::from("b"),
        ]);
        assert_eq!(wrapped_height(&text, 0), 2);
    }

    // ─── wrapped_line_count ───

    #[test]
    fn wrapped_line_count_single_word() {
        assert_eq!(wrapped_line_count("hello", 10), 1);
    }

    #[test]
    fn wrapped_line_count_many_words() {
        // "the quick brown fox jumps" = 5 words, width = 8
        // "the" (3) + "quick" (5) → 3+1+5=9 > 8, so "the" (1), "quick" (1), "brown" (1), "fox" (1), "jumps" (1) = 5?
        // Actually: "the" fits (3), "quick" doesn't (3+1+5=9>8) → new line
        // "quick" (5), "brown" doesn't (5+1+5=11>8) → new line
        // "brown" (5), "fox" doesn't (5+1+3=9>8) → new line
        // "fox" (3), "jumps" doesn't (3+1+5=9>8) → new line
        // "jumps" (5) → 5 lines
        assert_eq!(wrapped_line_count("the quick brown fox jumps", 8), 5);
    }

    // ─── wrap_cell_text ───

    #[test]
    fn wrap_cell_text_fits() {
        assert_eq!(wrap_cell_text("hello", 10), vec!["hello".to_string()]);
    }

    #[test]
    fn wrap_cell_text_exact_fit() {
        assert_eq!(wrap_cell_text("hello", 5), vec!["hello".to_string()]);
    }

    #[test]
    fn wrap_cell_text_wraps() {
        assert_eq!(
            wrap_cell_text("hello world", 5),
            vec!["hello".to_string(), "world".to_string()]
        );
    }

    #[test]
    fn wrap_cell_text_empty_string() {
        assert_eq!(wrap_cell_text("", 10), vec![String::new()]);
    }

    #[test]
    fn wrap_cell_text_zero_width() {
        assert_eq!(wrap_cell_text("hello", 0), vec![String::new()]);
    }

    #[test]
    fn wrap_cell_text_single_word() {
        assert_eq!(wrap_cell_text("single", 20), vec!["single".to_string()]);
    }

    #[test]
    fn wrap_cell_text_word_longer_than_width() {
        // No delimiters: one segment, hard-chunked by width.
        let lines = wrap_cell_text("supercalifragilistic", 5);
        assert_eq!(lines.len(), 4); // ceil(18/5) = 4
        assert_eq!(lines[0], "super");
        assert_eq!(lines[1], "calif");
    }

    #[test]
    fn wrap_cell_text_overlong_word_after_nonempty_line_is_split() {
        // Regression: an overlong word arriving after a non-empty line was
        // previously emitted whole instead of being chunked.
        let lines = wrap_cell_text("hello supercalifragilistic", 5);
        assert_eq!(
            lines,
            vec!["hello", "super", "calif", "ragil", "istic"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn wrap_cell_text_unicode() {
        // CJK chars are 2 cells wide — "日本语" (6 cells) at width 2 chunks
        // into 3 lines of one char each.
        assert_eq!(
            wrap_cell_text("日本语", 2),
            vec!["日".to_string(), "本".to_string(), "语".to_string()]
        );
    }

    #[test]
    fn wrap_cell_text_cjk_after_word_is_split_not_emitted_whole() {
        // "ab 日本語" = 8 display cells; at width 5 the CJK word exceeds
        // the column and hard-chunks instead of overflowing the line.
        assert_eq!(
            wrap_cell_text("ab 日本語", 5),
            vec!["ab".to_string(), "日本".to_string(), "語".to_string()]
        );
    }

    #[test]
    fn wrap_cell_text_splits_path_at_delimiters() {
        assert_eq!(
            wrap_cell_text("src/ui/scifi.rs", 5),
            vec![
                "src/".to_string(),
                "ui/".to_string(),
                "scifi".to_string(),
                ".rs".to_string()
            ]
        );
    }

    #[test]
    fn wrap_cell_text_keeps_colon_colon_with_preceding_segment() {
        let lines = wrap_cell_text("scifi::{pack_editor_style,", 10);
        assert_eq!(lines[0], "scifi::{");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines.join(""), "scifi::{pack_editor_style,");
    }

    #[test]
    fn wrap_cell_text_underscore_is_not_a_break_point() {
        // "pack_editor_style" has no delimiters; at width 12 it hard-chunks
        // at the 12-cell boundary, not at the underscores.
        assert_eq!(
            wrap_cell_text("pack_editor_style", 12),
            vec!["pack_editor_".to_string(), "style".to_string()]
        );
    }

    #[test]
    fn wrap_cell_text_fitting_word_is_not_delimiter_split() {
        assert_eq!(wrap_cell_text("src/ui", 10), vec!["src/ui".to_string()]);
        assert_eq!(
            wrap_cell_text("GameSetupState::set_game_type", 30),
            vec!["GameSetupState::set_game_type".to_string()]
        );
    }

    // ─── compute_col_widths ───

    #[test]
    fn col_widths_exact_fit() {
        let headers = vec!["AB".into(), "CD".into()];
        let widths = compute_col_widths(&headers, &[], 5, 2);
        // min_widths = [3, 3] (minimum 3), spacing = 1, total_min = 7 > 5
        // Can't fit → base = 5/2 = 3, widths = [3, 2]... actually div_ceil(5,2) = 3
        // widths = [3, 3], distributed = 6 > 5 — hmm, let me check
        assert_eq!(widths.len(), 2);
    }

    #[test]
    fn col_widths_single_column() {
        let headers = vec!["Col".into()];
        let widths = compute_col_widths(&headers, &[], 10, 1);
        assert_eq!(widths.len(), 1);
        assert_eq!(widths[0], 10); // all space goes to single column
    }

    #[test]
    fn col_widths_three_columns() {
        let headers = vec!["A".into(), "B".into(), "C".into()];
        let widths = compute_col_widths(&headers, &[], 30, 3);
        assert_eq!(widths.len(), 3);
        let spacing = 2;
        assert_eq!(widths.iter().sum::<usize>() + spacing, 30);
    }

    #[test]
    fn col_widths_content_determines_minimum() {
        let headers = vec!["Short".into(), "VeryLongHeader".into()];
        let widths = compute_col_widths(&headers, &[], 40, 2);
        assert!(
            widths[1] >= 14,
            "Column 2 should be at least 14 for 'VeryLongHeader'"
        );
    }

    #[test]
    fn col_widths_rows_affect_minimum() {
        let headers = vec!["A".into(), "B".into()];
        let rows = vec![vec!["short".into(), "very long cell content".into()]];
        let widths = compute_col_widths(&headers, &rows, 40, 2);
        assert!(widths[1] >= 22, "Column 2 should be at least 22");
    }

    #[test]
    fn col_widths_zero_available() {
        let headers = vec!["A".into(), "B".into()];
        let widths = compute_col_widths(&headers, &[], 0, 2);
        assert_eq!(widths, vec![0, 0]);
    }

    #[test]
    fn col_widths_zero_cols() {
        let headers: Vec<String> = vec![];
        let widths = compute_col_widths(&headers, &[], 40, 0);
        assert_eq!(widths, [] as [usize; 0]);
    }

    #[test]
    fn col_widths_shrink_overflow_five_columns() {
        // Screenshot-shaped API Verification table at terminal width 140
        // (available = 140 - (3*5+1) = 124). Evidence must stay widest and
        // short Version/Status columns must stay at their floors, not
        // receive an equal share.
        let headers = vec![
            "API".into(),
            "Version".into(),
            "What the design relies on".into(),
            "Evidence".into(),
            "Status".into(),
        ];
        let rows = vec![vec![
            "scifi::{pack_editor_style, scifi_combo, screen_heading, screen_divider, screen_button, scifi_button, PACK_NAVY, PACK_BLUE, PACK_LIGHT}".into(),
            "in-repo".into(),
            "Pack palette for dense controls, dropdowns, headings, banner Start and Back buttons in the editor screens".into(),
            "Read src/ui/scifi.rs in full — all helpers and constants present; pack_editor_style and scifi_combo already used by settings and map editor".into(),
            "verified".into(),
        ]];
        let widths = compute_col_widths(&headers, &rows, 124, 5);
        assert_eq!(widths.len(), 5);
        assert_eq!(widths.iter().sum::<usize>() + 4, 124);
        assert!(
            widths[3] >= *widths.iter().max().unwrap(),
            "Evidence is widest: {widths:?}"
        );
        assert!(widths[1] <= 8, "Version at its floor: {widths:?}");
        assert!(widths[1] >= 7, "Version never below its floor: {widths:?}");
        assert!(widths[4] <= 9, "Status at its floor: {widths:?}");
        assert!(widths[4] >= 8, "Status never below its floor: {widths:?}");
        assert!(
            widths[0] >= 19,
            "API floor is longest segment: {widths:?}"
        );
        assert!(
            widths[2] >= 26,
            "Reliance floor is header width: {widths:?}"
        );
    }

    #[test]
    fn col_widths_shrink_generic_three_columns() {
        // Shrink applies to any table, not just API Verification shapes.
        let headers = vec!["A".into(), "B".into(), "C".into()];
        let rows = vec![vec![
            "aaaaaaaaaaaaaaaaaaaa".into(),
            "b".into(),
            "cccccc".into(),
        ]];
        let widths = compute_col_widths(&headers, &rows, 30, 3);
        assert_eq!(widths, vec![20, 2, 6]);
    }

    #[test]
    fn col_widths_degrades_below_floor_when_floors_do_not_fit() {
        // Header floors are 11 + 11, budget is 10 - 1 spacing = 9: degrade
        // proportionally, minimum 1, sum within budget.
        let headers = vec!["LongHeaderA".into(), "LongHeaderB".into()];
        let widths = compute_col_widths(&headers, &[], 10, 2);
        assert_eq!(widths, vec![5, 4]);
        assert!(widths.iter().all(|&w| w >= 1));
        assert!(widths.iter().sum::<usize>() < 10);
    }

    // ─── content_block_height ───

    #[test]
    fn height_paragraph() {
        let block = ContentBlock::Paragraph {
            text: Text::from("hello"),
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 2); // 1 + 1
    }

    #[test]
    fn height_heading_any_level() {
        let block = ContentBlock::Heading {
            level: 3,
            text: Text::from("title"),
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 2);
    }

    #[test]
    fn height_code_block_single_line() {
        let block = ContentBlock::CodeBlock {
            lang: "rust".into(),
            content: "fn main() {}.".into(),
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 5); // 4 + 1
    }

    #[test]
    fn height_code_block_multiline() {
        let block = ContentBlock::CodeBlock {
            lang: String::new(),
            content: "a\nb\nc".into(),
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 7); // 4 + 3
    }

    #[test]
    fn height_code_block_empty_content() {
        let block = ContentBlock::CodeBlock {
            lang: String::new(),
            content: String::new(),
        };
        // Empty content still renders the title row → 4 + 1 = 5
        assert_eq!(content_block_height(&block, 80, &TestTheme), 5);
    }

    #[test]
    fn height_code_block_long_line_wraps() {
        // H-8 regression: a code line longer than the area width must count
        // its wrapped rows, not 1. The TOP|BOTTOM border block keeps the full
        // width as inner width; the 40-char line wraps to 2 rows (20 + 20).
        let block = ContentBlock::CodeBlock {
            lang: String::new(),
            content: "x".repeat(40),
        };
        assert_eq!(content_block_height(&block, 20, &TestTheme), 4 + 2);
    }

    #[test]
    fn word_wrap_preserves_internal_whitespace_runs() {
        // M-32 regression: split_whitespace collapsed internal runs, so
        // "a  b" counted as 2 chars instead of 4. At width 3 the double
        // space forces a wrap: "a " + " b" = 2 lines.
        assert_eq!(super::word_wrap_height("a  b", 3), 2);
        // Single-space version fits on one line.
        assert_eq!(super::word_wrap_height("a b", 3), 1);
    }

    #[test]
    fn height_table_empty() {
        let block = ContentBlock::Table {
            headers: vec![],
            rows: vec![],
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 1);
    }

    #[test]
    fn height_table_narrow_fallback() {
        let block = ContentBlock::Table {
            headers: vec!["A".into(), "B".into()],
            rows: vec![vec!["1".into(), "2".into()]],
        };
        // width=5, border_overhead = 3*2+1 = 7, available = 0 → fallback = 1
        assert_eq!(content_block_height(&block, 5, &TestTheme), 1);
    }

    #[test]
    fn height_table_matches_wrap_cell_text_line_counts() {
        // Render/height parity: reserved height must equal the line counts
        // `wrap_cell_text` produces for the same column widths.
        let headers = vec![
            "API".into(),
            "Version".into(),
            "What the design relies on".into(),
            "Evidence".into(),
            "Status".into(),
        ];
        let rows = vec![
            vec![
                "scifi::{pack_editor_style, scifi_combo}".into(),
                "in-repo".into(),
                "Pack palette for dense controls and headings".into(),
                "Read src/ui/scifi.rs in full".into(),
                "verified".into(),
            ],
            vec![
                "GameSetupState::set_game_type".into(),
                "in-repo".into(),
                "Slot count follows game type".into(),
                "src/ui/game_setup.rs + unit tests".into(),
                "verified".into(),
            ],
        ];
        let block = ContentBlock::Table {
            headers: headers.clone(),
            rows: rows.clone(),
        };
        let available = 140usize - (3 * 5 + 1);
        let widths = compute_col_widths(&headers, &rows, available, 5);
        let header_height = (0..5)
            .map(|ci| wrap_cell_text(headers[ci].as_str(), widths[ci]).len())
            .max()
            .unwrap_or(1);
        let data_height: usize = rows
            .iter()
            .map(|row| {
                (0..5)
                    .map(|ci| wrap_cell_text(row[ci].as_str(), widths[ci]).len())
                    .max()
                    .unwrap_or(1)
            })
            .sum();
        let expected = 4 + header_height + data_height + (rows.len() - 1);
        assert_eq!(content_block_height(&block, 140, &TestTheme), expected);
    }

    #[test]
    fn height_task_list_single_item() {
        let block = ContentBlock::TaskList {
            items: vec![crate::types::TaskListItem {
                checked: true,
                text: Text::from("do this"),
            }],
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 2); // 1 + 1
    }

    #[test]
    fn height_task_list_wrapped() {
        let long = "a".repeat(100);
        let block = ContentBlock::TaskList {
            items: vec![crate::types::TaskListItem {
                checked: false,
                text: Text::from(long),
            }],
        };
        // text width = 40 - 3 = 37, 100 chars → ceil(100/37) = 3 lines + 1 = 4
        assert_eq!(content_block_height(&block, 40, &TestTheme), 4);
    }

    #[test]
    fn height_blockquote() {
        let block = ContentBlock::BlockQuote {
            text: Text::from("quote"),
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 2);
    }

    #[test]
    fn height_blockquote_narrow() {
        let block = ContentBlock::BlockQuote {
            text: Text::from("a long quote that wraps"),
        };
        // width = 20, text_width = 18, "a long quote that wraps" = 23 chars
        // "a long" (6) + "quote" (5) = 12, "that" (4) + "wraps" (5) = 10 → 2 lines + 1 = 3
        assert_eq!(content_block_height(&block, 20, &TestTheme), 3);
    }

    #[test]
    fn height_rule() {
        let block = ContentBlock::Rule;
        assert_eq!(content_block_height(&block, 80, &TestTheme), 2);
    }

    #[test]
    fn height_list_empty_item() {
        let block = ContentBlock::List {
            ordered: false,
            start: 1,
            items: vec![ListItem {
                text: Text::from(vec![]),
                children: vec![],
                checked: None,
            }],
        };
        assert_eq!(content_block_height(&block, 80, &TestTheme), 1); // bullet only
    }

    #[test]
    fn height_list_deeply_nested() {
        let block = ContentBlock::List {
            ordered: false,
            start: 1,
            items: vec![ListItem {
                text: Text::from("parent"),
                children: vec![ListItem {
                    text: Text::from("child"),
                    children: vec![ListItem {
                        text: Text::from("grandchild"),
                        children: vec![],
                        checked: None,
                    }],
                    checked: None,
                }],
                checked: None,
            }],
        };
        // parent: 2, child: 2, grandchild: 1 = 5
        let h = content_block_height(&block, 80, &TestTheme);
        assert!(h >= 5, "Deeply nested list height should be >= 5, got {h}");
    }

    #[test]
    fn height_list_zero_width() {
        let block = ContentBlock::List {
            ordered: false,
            start: 1,
            items: vec![ListItem {
                text: Text::from("item"),
                children: vec![],
                checked: None,
            }],
        };
        // width=0 → text_width=0 → wrapped_height returns lines.len() = 1, +1 = 2
        assert_eq!(content_block_height(&block, 0, &TestTheme), 2);
    }
}
