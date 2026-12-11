//! Word-aware wrapped line counting for ratatui text layout.
//!
//! [`wrapped_line_count`] predicts how many display rows a string occupies
//! when rendered through ratatui's `Paragraph` with `Wrap { trim }`, using
//! the same word-boundary packing algorithm as ratatui's internal
//! `WordWrapper` (which is not publicly re-exported). Height computations
//! across the workspace use it so cached heights never under-count the
//! rendered output — under-counts clip content silently.
//!
//! The algorithm mirrors `WordWrapper::process_input` in ratatui-widgets
//! 0.3.2 exactly: words and whitespace runs are tracked separately, a line
//! is flushed when it is full or the pending word would overflow, pending
//! whitespace is consumed up to the remaining width at flush points, and in
//! `trim` mode leading/trailing whitespace on a fresh line is handled the
//! same way. Control characters are skipped, matching `Span::styled_graphemes`.

use std::collections::VecDeque;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

#[cfg(test)]
mod wrap_tests;

/// Count the display rows `text` occupies when wrapped at `width` columns.
///
/// Mirrors ratatui's `Paragraph` wrapping with `Wrap { trim }`: `trim`
/// selects whether leading whitespace on a fresh line is dropped (`true`)
/// or preserved (`false`, as used by code blocks). Words longer than
/// `width` are broken across lines. Control characters are ignored, and a
/// single grapheme wider than `width` is skipped, matching ratatui's
/// grapheme filtering and overflow behavior.
///
/// Returns at least 1 for any input, including empty text and `width == 0`.
///
/// # Examples
///
/// See `wrap_tests.rs` for verified examples covering word boundaries,
/// whitespace preservation, and over-long word breaking.
pub fn wrapped_line_count(text: &str, width: u16, trim: bool) -> usize {
    if width == 0 {
        return 1;
    }
    let max_width = width as usize;

    let mut lines = 0usize;
    let mut line_width = 0usize;
    let mut word_width = 0usize;
    let mut whitespace_width = 0usize;
    let mut pending_whitespace: VecDeque<usize> = VecDeque::new();
    let mut non_whitespace_previous = false;

    for grapheme in text.graphemes(true) {
        // Match `Span::styled_graphemes`: control characters never render.
        if grapheme.contains(char::is_control) {
            continue;
        }
        let symbol_width = grapheme
            .chars()
            .map(|c| c.width().unwrap_or(0))
            .sum::<usize>()
            .max(1);

        // `WordWrapper` skips symbols wider than the line limit entirely.
        // For height safety we diverge: count each over-wide symbol as the
        // number of rows it would occupy (over-counting is safe;
        // under-counting clips the render).
        if symbol_width > max_width {
            lines += symbol_width.div_ceil(max_width);
            continue;
        }

        let is_whitespace = grapheme.chars().all(char::is_whitespace);
        let word_found = non_whitespace_previous && is_whitespace;

        // Overflow conditions mirror WordWrapper exactly: each compares the
        // pending segment content against the limit on a fresh line.
        let trimmed_overflow =
            line_width == 0 && trim && word_width + symbol_width > max_width;
        let whitespace_overflow =
            line_width == 0 && trim && whitespace_width + symbol_width > max_width;
        let untrimmed_overflow =
            line_width == 0 && !trim && word_width + whitespace_width + symbol_width > max_width;

        // Append a finished segment (whitespace run + word) to the current line.
        if word_found || trimmed_overflow || whitespace_overflow || untrimmed_overflow {
            if line_width > 0 || !trim {
                line_width += whitespace_width;
            }
            line_width += word_width;
            pending_whitespace.clear();
            whitespace_width = 0;
            word_width = 0;
        }

        let line_full = line_width >= max_width;
        let pending_word_overflow = symbol_width > 0
            && line_width + whitespace_width + word_width >= max_width;

        // Flush the line when it is full or the pending word would overflow.
        if line_full || pending_word_overflow {
            // WordWrapper pushes pending_line on EVERY flush, even when it is
            // empty — a leading-whitespace run followed by an over-long word
            // renders an empty first row. Count it unconditionally.
            lines += 1;

            // Consume pending whitespace up to the remaining width after the
            // flush (WordWrapper's pending_whitespace drain). The flushed
            // line's own width counts against the remainder.
            let mut remaining_width = max_width.saturating_sub(line_width);
            while let Some(front) = pending_whitespace.front() {
                if *front > remaining_width {
                    break;
                }
                remaining_width -= front;
                whitespace_width -= *front;
                pending_whitespace.pop_front();
            }
            line_width = 0;

            // The first whitespace after a flush does not count toward the
            // next word (WordWrapper drops leading whitespace at line starts).
            if is_whitespace && pending_whitespace.is_empty() {
                continue;
            }
        }

        if is_whitespace {
            whitespace_width += symbol_width;
            pending_whitespace.push_back(symbol_width);
        } else {
            word_width += symbol_width;
        }
        non_whitespace_previous = !is_whitespace;
    }

    // Trailing flush, mirroring WordWrapper's end-of-input logic:
    // WordWrapper pushes the pending_line and the pending_word as separate
    // wrapped_lines entries. They occupy separate rows only when they cannot
    // share a line (combined width exceeds the limit); otherwise they form
    // one final row together.
    let trailing = line_width + word_width;
    if trailing > 0 {
        if line_width > 0 && word_width > 0 && trailing > max_width {
            lines += 2;
        } else {
            lines += 1;
        }
    }
    if !trim && line_width == 0 && word_width == 0 && whitespace_width > 0 {
        lines += 1;
    }

    lines.max(1)
}
