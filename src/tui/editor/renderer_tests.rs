//! Renderer tests — `TestBackend` renders of the input area (no real terminal).
//!
//! Regression guard for the b43579d follow-up: the visible window must be
//! bottom-anchored and bounded by the area height, so typed text is always
//! visible while typing and the block cursor lands on the next empty cell.
//! Note: `App::new` does real filesystem/RTK/skill I/O (project convention);
//! only the render backend is hermetic.

use super::renderer::EditorRenderer;
use crate::config::Config;
use crate::tui::App;
use crate::tui::theme::Theme;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

/// Render the input area into a `TestBackend` and return the completed frame's buffer.
///
/// `CompletedFrame::buffer` is the buffer that was actually drawn — reading
/// `terminal.backend().buffer()` after `draw()` would race the buffer swap.
async fn render_input(
    width: u16,
    height: u16,
    input: &str,
    cursor_pos: usize,
) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    let mut app = App::new(Config::default(), std::path::PathBuf::from(".")).await;
    app.editor.input_buffer = input.to_string();
    app.editor.cursor_pos = cursor_pos;
    let theme = Theme::gh_dark();
    let completed = terminal
        .draw(|frame| {
            EditorRenderer::render(frame, Rect::new(0, 0, width, height), &app, &theme);
        })
        .expect("render input area");
    completed.buffer.clone()
}

/// The block cursor is styled with `bg == theme.text` (fg == `bg_light`).
fn is_block_cell(buffer: &ratatui::buffer::Buffer, x: u16, y: u16, theme: &Theme) -> bool {
    let cell = &buffer[(x, y)];
    cell.bg == theme.text && cell.fg == theme.bg_light
}

fn row_text(buffer: &ratatui::buffer::Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| buffer[(x, y)].symbol().to_string())
        .collect()
}

#[tokio::test]
async fn typed_text_visible_with_cursor_at_end() {
    // AC-1/AC-2: 5 chars typed into an empty input at width 40, height 1.
    // All chars on row 0; block cursor at column 5 (the next empty cell).
    let theme = Theme::gh_dark();
    let buffer = render_input(40, 1, "hello", 5).await;
    assert_eq!(&row_text(&buffer, 0, 40)[..5], "hello");
    assert!(
        is_block_cell(&buffer, 5, 0, &theme),
        "block cursor should sit at column 5 after 'hello'"
    );
}

#[tokio::test]
async fn long_input_shows_tail_not_head() {
    // AC-1/AC-3: 100 chars at width 40, height 3 → 3 visual lines fit exactly;
    // the last row must contain the tail of the input, not be empty.
    let input = "a".repeat(100);
    let buffer = render_input(40, 3, &input, 100).await;
    let last_row = row_text(&buffer, 2, 40);
    assert!(
        last_row.starts_with('a'),
        "last row should contain input tail, got: {last_row:?}"
    );
    // Cursor at end of a non-full line (100 = 2*40 + 20) → block after the
    // last visible char on the last row.
    let theme = Theme::gh_dark();
    assert!(
        is_block_cell(&buffer, 20, 2, &theme),
        "block cursor should follow the last char on the last row"
    );
}

#[tokio::test]
async fn input_exceeding_area_height_is_bottom_anchored() {
    // AC-3: 200 chars at width 10 → 20 visual lines + continuation; area
    // height 6 shows the LAST 6 visual lines. Use a digit pattern so the
    // tail is distinguishable from the head (all-'a' input would make every
    // row identical).
    let input: String = (0..200)
        .map(|i| char::from(b'0' + (i % 10) as u8))
        .collect();
    let buffer = render_input(10, 6, &input, 200).await;
    // Bottom-anchored: row 0 shows visual line 15 → chars 150..160.
    let first_row = row_text(&buffer, 0, 10);
    let expected: String = (150..160)
        .map(|i| char::from(b'0' + (i % 10) as u8))
        .collect();
    assert_eq!(
        first_row, expected,
        "bottom-anchored window must show the tail, not the head"
    );
    // 200 = 20*10 exactly full → the last visual line is the continuation
    // row, which renders empty with the block cursor at col 0.
    let theme = Theme::gh_dark();
    assert!(
        is_block_cell(&buffer, 0, 5, &theme),
        "cursor on continuation row at col 0"
    );
}

#[tokio::test]
async fn exactly_full_line_cursor_on_continuation_row() {
    // AC-4: input of exactly wrap_width chars, cursor at end → block cursor
    // renders on a new visual line at column 0, not on the last typed char.
    let theme = Theme::gh_dark();
    let buffer = render_input(20, 2, &"a".repeat(20), 20).await;
    // Row 0: the 20 typed chars, all normal style (no block on last char).
    let last_char = &buffer[(19, 0)];
    assert_eq!(last_char.symbol(), "a");
    assert_ne!(
        last_char.bg, theme.text,
        "last typed char must NOT carry the block style"
    );
    // Row 1: continuation row with the block cursor at col 0.
    assert!(
        is_block_cell(&buffer, 0, 1, &theme),
        "block cursor should be on the continuation row at col 0"
    );
}

#[tokio::test]
async fn cursor_navigated_above_tail_window_stays_visible() {
    // H-1 regression: 200 chars at width 10, area height 6, cursor moved to
    // the very start (visual line 0). The window must follow the cursor up
    // so the block cursor renders on screen instead of off-screen.
    let theme = Theme::gh_dark();
    let input = "a".repeat(200);
    let buffer = render_input(10, 6, &input, 0).await;
    // Cursor at byte 0 → visual line 0, col 0 → block on the first char.
    assert!(
        is_block_cell(&buffer, 0, 0, &theme),
        "cursor at start of long input must render on row 0"
    );
    assert_eq!(&row_text(&buffer, 0, 10)[..1], "a");
}

#[tokio::test]
async fn empty_input_renders_placeholder() {
    // Edge case: empty input still shows the placeholder on row 0.
    let buffer = render_input(40, 1, "", 0).await;
    assert!(row_text(&buffer, 0, 40).starts_with("Type a message"));
}
