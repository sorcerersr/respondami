//! Main layout and rendering for the TUI frame.
//!
//! Splits the terminal into chat area, input area, and status bar.
//! Renders popups (init, session select, command palette, help, autocomplete) on top.
//!
//! Rust guideline compliant 2026-02-21

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Clear, HighlightSpacing, Row, Table, TableState};
use tachyonfx::{EffectTimer, Interpolation, fx};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::App;
use super::editor::FileMatch;
use super::mode::PopupType;
use ratatui_widgets::{AutocompletePopup, CommandPaletteOverlay, PANEL_BORDER, PanelOverlay};

/// Main layout renderer.
#[derive(Debug, Default)]
pub struct LayoutRenderer;

/// Formats an RFC 3339 timestamp with `format`, or `unknown` when unparseable.
fn format_session_timestamp(ts: &str, format: &str) -> String {
    use chrono::DateTime;

    DateTime::parse_from_rfc3339(ts).map_or_else(
        |_| "unknown".to_string(),
        |dt| dt.format(format).to_string(),
    )
}

/// Collapses whitespace and truncates a first-message preview to `width` cells.
///
/// Empty input renders as `—`. When truncating, `…` is appended inside the
/// width budget and wide characters count as two cells.
pub(crate) fn truncate_first_message_preview(first_message: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let collapsed = first_message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return "\u{2014}".to_string();
    }
    if UnicodeWidthStr::width(collapsed.as_str()) <= width {
        return collapsed;
    }
    let mut out = String::new();
    let mut used = 0;
    let mut cut = false;
    for ch in collapsed.chars() {
        let char_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + char_width + 1 > width {
            cut = true;
            break;
        }
        out.push(ch);
        used += char_width;
    }
    if cut {
        out.push('\u{2026}');
    }
    out
}

impl LayoutRenderer {
    /// Maximum text rows visible in the input area.
    const MAX_TEXT_ROWS: usize = 6;

    /// Calculate the height of the input area.
    /// Just the visible text rows (1 to `MAX_TEXT_ROWS`). Spacing comes from
    /// chat area above.
    #[must_use]
    pub fn input_area_height(app: &App) -> usize {
        Self::input_area_height_for(&app.editor.input_buffer, app.ui.input_area_width)
    }

    /// Pure calculation: input area height from buffer text and wrap width.
    /// Used by `input_area_height()` and testable in isolation.
    pub(crate) fn input_area_height_for(input: &str, wrap_width: usize) -> usize {
        use super::editor::build_visual_lines;
        let width = wrap_width.max(1);
        let visual_lines = build_visual_lines(input, width);
        let total_visual = visual_lines.len().max(1);
        total_visual.clamp(1, Self::MAX_TEXT_ROWS)
    }

    /// Add fade-in animation for overlay popups.
    fn maybe_add_popup_fade_effect(app: &mut App, popup_type: PopupType, popup_area: Rect) {
        let theme = &app.theme;
        if let Some((current_type, _)) = app.modal.popup_animation
            && current_type == popup_type
        {
            return;
        }
        app.modal.popup_animation = Some((popup_type, std::time::Instant::now()));
        let fade = fx::fade_from(
            theme.bg_dark,
            theme.bg,
            EffectTimer::from_ms(250, Interpolation::QuadOut),
        )
        .with_area(popup_area);
        app.ui.effect_manager.add_effect(fade);
    }

    /// Clear popup animation state (called when a popup closes).
    fn clear_popup_animation(app: &mut App) {
        app.modal.popup_animation = None;
    }

    /// Render the full application layout.
    ///
    /// Layout structure:
    /// ┌─────────────────────────────────────┐
    /// │ Chat Area (Min(1))                   │
    /// │ ...                                  │
    /// │ > Prompt Input (+ autocomplete)      │
    /// │ ──────────────────────────────────── │
    /// │ ◐ Streaming ◐ │ ⌂ cwd │ model │ ... │
    /// └─────────────────────────────────────┘
    pub fn render(frame: &mut Frame, app: &mut App) {
        let area = frame.area();

        // Track render timing — computed once per frame at the layout level.
        let elapsed_ms = app.ui.last_render_time.elapsed().as_millis() as u32;
        app.ui.last_render_time = std::time::Instant::now();
        app.ui.terminal_width = area.width as usize;
        app.ui.terminal_height = area.height as usize;

        // Set input area width for visual-line cursor movement.
        // Inner width = total width minus 2 (left/right borders).
        app.ui.input_area_width = (area.width as usize).saturating_sub(2);

        // Calculate input area height: 1 row for prompt + autocomplete dropdown when active
        let input_height = Self::input_area_height(app);

        // Build constraints: always 3-row layout (chat | input | status)
        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),                      // Chat area (fills remaining)
                Constraint::Length(input_height as u16), // Prompt input (+ autocomplete)
                Constraint::Length(1),                   // Status bar
            ])
            .split(area);
        let (chat_row, input_row, status_row) = (vertical[0], vertical[1], vertical[2]);

        // Chat area
        Self::render_chat_area(frame, chat_row, app);

        // Prompt input area
        Self::render_input_area(frame, input_row, app);

        // Status bar
        super::status_bar::render_status_bar(frame, status_row, app);

        // Init popup overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::InitPopup {
            Self::render_init_popup(frame, chat_row, app);
        }

        // Session selector overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::SessionSelect {
            Self::render_session_select_popup(frame, chat_row, app);
        }

        // Command palette overlay (drawn on top of chat/input boundary)
        if matches!(app.modal.state, super::mode::AppState::CommandPalette) {
            Self::render_command_palette(frame, chat_row, input_row, app);
        }

        // Help popup overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::HelpPopup {
            Self::render_help_popup(frame, chat_row, app);
        }

        // Token statistics dialog overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::TokenStatsDialog {
            Self::render_token_stats_dialog(frame, chat_row, app);
        }

        // Keep-N compaction prompt overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::CompactKeepPrompt {
            Self::render_compact_keep_prompt(frame, chat_row, app);
        }

        // Model select popup overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::ModelSelect {
            Self::render_model_select_popup(frame, chat_row, app);
        }

        // Theme dialog overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::ThemeDialog {
            Self::render_theme_dialog_popup(frame, chat_row, app);
        }

        // Export dialog overlay (drawn on top of chat area)
        if app.modal.state == super::mode::AppState::ExportDialog {
            Self::render_export_dialog(frame, chat_row, app);
        }

        // File autocomplete popup overlay (drawn on top of chat/input boundary)
        if let Some((file_matches, file_selected, file_scroll, file_show_hidden)) = {
            match &app.editor.autocomplete_mode {
                super::mode::AutocompleteMode::File {
                    matches,
                    selected,
                    scroll_offset,
                    show_hidden,
                } if !matches.is_empty() => {
                    Some((matches.clone(), *selected, *scroll_offset, *show_hidden))
                }
                _ => None,
            }
        } {
            // Debug: log popup rendering params
            #[cfg(debug_assertions)]
            tracing::debug!(
                "[popup] matches={} selected={} scroll={} show_hidden={} input_buf={:?}",
                file_matches.len(),
                file_selected,
                file_scroll,
                file_show_hidden,
                app.editor.input_buffer
            );
            Self::render_file_autocomplete_popup(
                frame,
                chat_row,
                input_row,
                app,
                &file_matches,
                file_selected,
                file_scroll,
                file_show_hidden,
            );
        }

        // Skill autocomplete popup overlay (drawn on top of chat/input boundary)
        if let Some((skill_matches, skill_selected, skill_scroll)) = {
            match &app.editor.autocomplete_mode {
                super::mode::AutocompleteMode::Skill {
                    matches,
                    selected,
                    scroll_offset,
                } if !matches.is_empty() => Some((matches.clone(), *selected, *scroll_offset)),
                _ => None,
            }
        } {
            Self::render_skill_autocomplete_popup(
                frame,
                chat_row,
                input_row,
                app,
                &skill_matches,
                skill_selected,
                skill_scroll,
            );
        }

        // Clear popup animation state when no popup is active
        let any_autocomplete_popup = matches!(&app.editor.autocomplete_mode,
            super::mode::AutocompleteMode::Skill { matches, .. } if !matches.is_empty())
            || matches!(&app.editor.autocomplete_mode, super::mode::AutocompleteMode::File { matches, .. } if !matches.is_empty());
        let any_popup_active = app.modal.state == super::mode::AppState::InitPopup
            || app.modal.state == super::mode::AppState::SessionSelect
            || app.modal.state == super::mode::AppState::CommandPalette
            || app.modal.state == super::mode::AppState::HelpPopup
            || app.modal.state == super::mode::AppState::TokenStatsDialog
            || app.modal.state == super::mode::AppState::CompactKeepPrompt
            || app.modal.state == super::mode::AppState::ModelSelect
            || app.modal.state == super::mode::AppState::ThemeDialog
            || app.modal.state == super::mode::AppState::ExportDialog
            || any_autocomplete_popup;
        if app.modal.popup_animation.is_some() && !any_popup_active {
            Self::clear_popup_animation(app);
        }

        // Process all effects (tool call stretch + popup expand) over full frame area
        if app.ui.effect_manager.is_running() && elapsed_ms > 0 {
            let duration = tachyonfx::Duration {
                milliseconds: elapsed_ms,
            };
            app.ui
                .effect_manager
                .process_effects(duration, frame.buffer_mut(), area);
        }
    }

    /// Render the AGENTS.md generation popup.
    ///
    /// Centered Block with Yes/No options, drawn on top of the chat area.
    fn render_init_popup(frame: &mut Frame, area: Rect, app: &mut App) {
        let popup_height = 8;
        let popup_width = 52;
        let popup_height = popup_height.min(area.height);
        let popup_width = popup_width.min(area.width);

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];

        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        // Ensure minimum viable size
        if popup_area.width < 20 || popup_area.height < 4 {
            return;
        }

        // Add sweep animation on first render
        Self::maybe_add_popup_fade_effect(app, PopupType::Init, popup_area);
        let theme = &app.theme;

        let yes_label = if app.modal.popup_selection == 0 {
            " ▸ Yes, generate AGENTS.md "
        } else {
            "   Yes, generate AGENTS.md "
        };
        let no_label = if app.modal.popup_selection == 1 {
            " ▸ No, not now "
        } else {
            "   No, not now "
        };

        let yes_style = if app.modal.popup_selection == 0 {
            theme.panel_selected_style()
        } else {
            theme.panel_content_style()
        };
        let no_style = if app.modal.popup_selection == 1 {
            theme.panel_selected_style()
        } else {
            theme.panel_content_style()
        };

        let lines = vec![
            Line::from(Span::styled(
                "Would you like to generate an AGENTS.md",
                theme.panel_content_style(),
            )),
            Line::from(Span::styled(
                "for this project?",
                theme.panel_content_style(),
            )),
            Line::from(""),
            Line::from(Span::styled(yes_label, yes_style)),
            Line::from(Span::styled(no_label, no_style)),
            Line::from(""),
            Line::from(Span::styled(
                "Enter: confirm  Esc: dismiss",
                Style::default().fg(theme.text_dim).bg(theme.bg_light),
            )),
        ];

        let overlay = PanelOverlay::new(" Generate AGENTS.md? ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the session selector popup as a large centered overlay.
    ///
    /// Fills the chat area with 4-char padding on all sides.
    pub(crate) fn render_session_select_popup(frame: &mut Frame, area: Rect, app: &mut App) {
        if app.modal.session_select_matches.is_empty() {
            return;
        }

        // 4-char padding on all sides
        let padding = 4u16;
        if area.width < padding * 2 + 10 || area.height < padding * 2 + 4 {
            return;
        }

        let popup_area = Rect {
            x: area.x + padding,
            y: area.y + padding,
            width: area.width - padding * 2,
            height: area.height - padding * 2,
        };

        // Fixed columns: Last activity 16, Created 10, Messages at least 8,
        // 2-space gaps. First message takes the remainder, floored at 8.
        let width_plan = {
            let sessions = &app.modal.session_select_matches;
            let messages_width = sessions
                .iter()
                .map(|s| s.message_count.to_string().len())
                .max()
                .unwrap_or(0)
                .max(8);
            let inner_width = usize::from(popup_area.width.saturating_sub(2));
            let fixed_width = 16 + 10 + 8 + messages_width + 3 * 2;
            (inner_width >= fixed_width).then_some((
                messages_width,
                inner_width - (16 + 10 + messages_width + 3 * 2),
            ))
        };
        let Some((messages_width, first_message_width)) = width_plan else {
            return;
        };

        // Add sweep animation on first render, once the popup is known visible.
        Self::maybe_add_popup_fade_effect(app, PopupType::SessionSelect, popup_area);
        let theme = &app.theme;
        let sessions = &app.modal.session_select_matches;

        let header = Row::new(vec![
            Cell::from("Last activity"),
            Cell::from("Created"),
            Cell::from("First message"),
            Cell::from("Messages"),
        ])
        .style(Style::default().fg(theme.text_dim).bg(theme.bg_light));

        let rows = sessions
            .iter()
            .map(|s| {
                Row::new(vec![
                    Cell::from(format_session_timestamp(&s.last_activity, "%Y-%m-%d %H:%M")),
                    Cell::from(format_session_timestamp(&s.timestamp, "%Y-%m-%d")),
                    Cell::from(truncate_first_message_preview(
                        &s.first_message,
                        first_message_width,
                    )),
                    Cell::from(Text::from(s.message_count.to_string()).alignment(Alignment::Right)),
                ])
            })
            .collect::<Vec<_>>();

        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(PANEL_BORDER)
            .border_style(theme.panel_border_style())
            .title(Span::styled(" Resume Session ", theme.panel_title_style()));

        let table = Table::new(
            rows,
            [
                Constraint::Length(16),
                Constraint::Length(10),
                Constraint::Min(8),
                Constraint::Length(u16::try_from(messages_width).unwrap_or(u16::MAX)),
            ],
        )
        .header(header)
        .block(block)
        .column_spacing(2)
        .row_highlight_style(theme.panel_selected_style())
        .highlight_spacing(HighlightSpacing::Never)
        .style(Style::default().bg(theme.bg_light));

        let mut state = TableState::default();
        if app.modal.session_select_index < sessions.len() {
            state.select(Some(app.modal.session_select_index));
        }

        frame.render_widget(Clear, popup_area);
        frame.render_stateful_widget(table, popup_area, &mut state);
    }

    /// Render the file autocomplete popup as a centered overlay.
    ///
    /// Horizontally centered, anchored above the input row, grows upward.
    /// Uses front-truncation for long paths and a footer row to toggle hidden files.
    #[expect(
        clippy::too_many_arguments,
        reason = "render signature unified across all message types"
    )]
    fn render_file_autocomplete_popup(
        frame: &mut Frame,
        chat_area: Rect,
        input_row: Rect,
        app: &mut App,
        matches: &[FileMatch],
        selected: usize,
        scroll_offset: usize,
        show_hidden: bool,
    ) {
        use super::editor::FILE_POPUP_PAGE_SIZE;

        // Popup dimensions
        let visible_count = matches.len().min(FILE_POPUP_PAGE_SIZE);
        // +2 for borders, +2 for footer (divider + hint line)
        let popup_height = (visible_count + 4) as u16;

        // Width: 75% of chat area, clamped between 40 and 120
        let popup_width = (f64::from(chat_area.width) * 0.75) as u16;
        let popup_width = popup_width.clamp(40, 120).min(chat_area.width);

        // Clamp height to available space
        let space_above = input_row.y.saturating_sub(chat_area.y);
        let popup_height = popup_height.min(space_above);
        if popup_height < 4 {
            // Not enough space: need at least 4 (top border + 1 item + divider + footer + bottom border)
            return;
        }

        // Horizontal centering
        let popup_x = chat_area.x + (chat_area.width - popup_width) / 2;
        let popup_y = input_row.y - popup_height;
        let popup_y = popup_y.max(chat_area.y);

        let popup_area = Rect {
            x: popup_x,
            y: popup_y,
            width: popup_width,
            height: popup_height,
        };

        // Add sweep animation on first render
        Self::maybe_add_popup_fade_effect(app, PopupType::FileAutocomplete, popup_area);
        let theme = &app.theme;

        // Build display items with front-truncation
        let inner_width = popup_width.saturating_sub(2).max(1) as usize;
        let items: Vec<String> = matches
            .iter()
            .map(|m| m.display_truncated(inner_width))
            .collect();

        // Footer hint line
        let footer_text = if show_hidden {
            "hide hidden files Ctrl+."
        } else {
            "show hidden files Ctrl+."
        };
        let footer = Line::from(Span::styled(
            footer_text.to_string(),
            Style::default().fg(theme.text_dim),
        ));

        let popup = AutocompletePopup::new()
            .items(items)
            .selected(selected)
            .scroll_offset(scroll_offset)
            .max_height(FILE_POPUP_PAGE_SIZE)
            .centered(true)
            .truncate_front(true)
            .truncate_max_width(inner_width)
            .footer(footer)
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content_bg(theme.bg_light)
            .text_color(theme.text)
            .accent_color(theme.accent)
            .title(" Files ");

        // Clear the popup area first, then render the list on top
        frame.render_widget(Clear, popup_area);
        frame.render_widget(popup, popup_area);
    }

    /// Render the skill autocomplete popup as a centered overlay.
    ///
    /// Horizontally centered, anchored above the input row, grows upward.
    fn render_skill_autocomplete_popup(
        frame: &mut Frame,
        chat_area: Rect,
        input_row: Rect,
        app: &mut App,
        matches: &[String],
        selected: usize,
        scroll_offset: usize,
    ) {
        // Single source of truth for the skill popup page size (review
        // M-1/pass-17): the key handler clamps skill scroll with the same
        // constant, so the two can never desync.
        use super::autocomplete::SKILL_POPUP_PAGE_SIZE;

        // Popup dimensions
        let visible_count = matches.len().min(SKILL_POPUP_PAGE_SIZE);
        let popup_height = (visible_count + 2) as u16; // +2 for borders

        // Width: 75% of chat area, clamped between 40 and 120
        let popup_width = (f64::from(chat_area.width) * 0.75) as u16;
        let popup_width = popup_width.clamp(40, 120).min(chat_area.width);

        // Clamp height to available space
        let space_above = input_row.y.saturating_sub(chat_area.y);
        let popup_height = popup_height.min(space_above);
        if popup_height < 2 {
            return;
        }

        // Horizontal centering
        let popup_x = chat_area.x + (chat_area.width - popup_width) / 2;
        let popup_y = input_row.y - popup_height;
        let popup_y = popup_y.max(chat_area.y);

        let popup_area = Rect {
            x: popup_x,
            y: popup_y,
            width: popup_width,
            height: popup_height,
        };

        // Add sweep animation on first render
        Self::maybe_add_popup_fade_effect(app, PopupType::SkillAutocomplete, popup_area);
        let theme = &app.theme;

        let popup = AutocompletePopup::new()
            .items(matches.to_vec())
            .selected(selected)
            .scroll_offset(scroll_offset)
            .max_height(SKILL_POPUP_PAGE_SIZE)
            .centered(true)
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content_bg(theme.bg_light)
            .text_color(theme.text)
            .accent_color(theme.accent)
            .title(" Skills ");

        // Clear the popup area first, then render the list on top
        frame.render_widget(Clear, popup_area);
        frame.render_widget(popup, popup_area);
    }

    /// Render the help popup as a centered overlay.
    ///
    /// Height is computed from content (~25 rows for current keybindings). Width is fixed at 60.
    fn render_help_popup(frame: &mut Frame, area: Rect, app: &mut App) {
        let accent = app.theme.accent;
        let content = app.theme.panel_content_style();
        let help_heading = app.theme.help_heading;
        let text_dim = app.theme.text_dim;
        let bg_light = app.theme.bg_light;

        let headline_span = |t: &'static str| Span::styled(t, Style::default().fg(help_heading));
        let key_span = |t: &'static str| Span::styled(t, Style::default().fg(accent));
        let desc_span = |t: &'static str| Span::styled(t, content);

        let lines = vec![
            Line::from(""),
            Line::from(headline_span("  Navigation")),
            Line::from(vec![
                key_span("    PgUp / PgDown    "),
                desc_span("Scroll chat page"),
            ]),
            Line::from(vec![
                key_span("    j / k            "),
                desc_span("Navigate lists"),
            ]),
            Line::from(""),
            Line::from(headline_span("  Input")),
            Line::from(vec![
                key_span("    Enter            "),
                desc_span("Send message"),
            ]),
            Line::from(vec![
                key_span("    Shift+Enter      "),
                desc_span("New line"),
            ]),
            Line::from(vec![
                key_span("    Ctrl+G           "),
                desc_span("Command palette"),
            ]),
            Line::from(vec![
                key_span("    Ctrl+C / Ctrl+K  "),
                desc_span("Clear input"),
            ]),
            Line::from(vec![
                key_span("    Esc              "),
                desc_span("Clear input"),
            ]),
            Line::from(vec![
                key_span("    @                "),
                desc_span("File references"),
            ]),
            Line::from(vec![
                key_span("    /                "),
                desc_span("Skill references"),
            ]),
            Line::from(""),
            Line::from(headline_span("  Display")),
            Line::from(vec![
                key_span("    Ctrl+O / Ctrl+/  "),
                desc_span("Toggle reasoning"),
            ]),
            Line::from(vec![
                key_span("    Ctrl+T           "),
                desc_span("Toggle tool output"),
            ]),
            Line::from(""),
            Line::from(headline_span("  Shortcuts")),
            Line::from(vec![
                key_span("    F1               "),
                desc_span("This help"),
            ]),
            Line::from(vec![key_span("    Ctrl+D           "), desc_span("Quit")]),
            Line::from(""),
            Line::from(Span::styled(
                "  Esc to close",
                Style::default().fg(text_dim).bg(bg_light),
            )),
        ];

        // Dynamic height: content rows + 2 for borders
        let popup_height = (lines.len() + 2) as u16;
        let popup_width = 60;
        let popup_height = popup_height.min(area.height);
        let popup_width = popup_width.min(area.width);

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];

        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        // Ensure minimum viable size
        if popup_area.width < 30 || popup_area.height < 6 {
            return;
        }

        // Add fade-in animation on first render
        Self::maybe_add_popup_fade_effect(app, PopupType::Help, popup_area);
        let theme = &app.theme;

        let overlay = PanelOverlay::new(" Help ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the keep-N compaction prompt as a small centered overlay.
    ///
    /// Shows `Keep last N user turns: [1]  (Enter to compact, Esc to cancel)`
    /// where the bracketed value is the current digit input.
    fn render_compact_keep_prompt(frame: &mut Frame, area: Rect, app: &mut App) {
        let prompt = app.modal.compact_keep_input.clone();
        let text = app.theme.text;
        let accent = app.theme.accent;
        let text_dim = app.theme.text_dim;

        let label = Span::styled("Keep last N user turns: ", Style::default().fg(text));
        let value = Span::styled(format!("[{prompt}]"), Style::default().fg(accent).bold());
        let hint = Span::styled(
            "  (Enter to compact, Esc to cancel)",
            Style::default().fg(text_dim),
        );

        let lines = vec![Line::from(vec![label, value, hint])];

        let popup_height = 5u16.min(area.height);
        let popup_width = 56u16.min(area.width);

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];
        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        if popup_area.width < 20 || popup_area.height < 3 {
            return;
        }

        Self::maybe_add_popup_fade_effect(app, PopupType::CompactKeepPrompt, popup_area);
        let theme = &app.theme;

        let overlay = PanelOverlay::new(" Compact ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the session export dialog as a centered overlay.
    ///
    /// Shows the editable filename, the two expansion checkboxes, an inline
    /// error for an invalid filename, and the key hints. The focused row is
    /// drawn bold in the accent color.
    fn render_export_dialog(frame: &mut Frame, area: Rect, app: &mut App) {
        use crate::tui::modal_state::ExportFocus;
        use ratatui::style::Modifier;

        let text = app.theme.text;
        let accent = app.theme.accent;
        let text_dim = app.theme.text_dim;

        let row_style = |focused: bool| {
            let mut style = Style::default().fg(if focused { accent } else { text });
            if focused {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        };

        // Popup geometry mirrors the other dialogs: a fixed 60-wide,
        // 9-tall centered box; smaller areas clamp, and areas below
        // 20x3 bail out (see below). The filename shows a tail window so
        // editing a long name stays visible.
        let popup_height = 9u16.min(area.height);
        let popup_width = 60u16.min(area.width);
        // Tail-window budget: popup width minus the 2 border columns, the
        // 11-char `Filename: [` prefix, and the closing `]`.
        const FILENAME_BUDGET_MARGIN: u16 = 14;
        let filename_budget = popup_width.saturating_sub(FILENAME_BUDGET_MARGIN).max(1) as usize;
        let display_filename = if app.modal.export_filename.chars().count() > filename_budget {
            let tail: String = app
                .modal
                .export_filename
                .chars()
                .skip(app.modal.export_filename.chars().count() - filename_budget + 1)
                .collect();
            format!("…{tail}")
        } else {
            app.modal.export_filename.clone()
        };

        let filename_line = Line::from(vec![
            Span::styled(
                "Filename: ",
                row_style(app.modal.export_focus == ExportFocus::Filename),
            ),
            Span::styled(
                format!("[{display_filename}]"),
                row_style(app.modal.export_focus == ExportFocus::Filename),
            ),
        ]);
        let checkbox = |label: &str, checked: bool, focused: bool| {
            Line::from(vec![Span::styled(
                format!("[{}] {label}", if checked { "x" } else { " " }),
                row_style(focused),
            )])
        };
        let mut lines = vec![
            filename_line,
            checkbox(
                "Expand thinking",
                app.modal.export_expand_thinking,
                app.modal.export_focus == ExportFocus::ExpandThinking,
            ),
            checkbox(
                "Expand tool results",
                app.modal.export_expand_tool_results,
                app.modal.export_focus == ExportFocus::ExpandToolResults,
            ),
        ];
        if let Some(error) = &app.modal.export_error {
            lines.push(Line::from(Span::styled(
                error.clone(),
                Style::default().fg(accent),
            )));
        }
        lines.push(Line::from(Span::styled(
            "Tab: switch  Space: toggle/type  Enter: export  Esc: cancel",
            Style::default().fg(text_dim),
        )));

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];
        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        if popup_area.width < 20 || popup_area.height < 3 {
            return;
        }

        Self::maybe_add_popup_fade_effect(app, PopupType::ExportDialog, popup_area);
        let theme = &app.theme;

        let overlay = PanelOverlay::new(" Export ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the token statistics dialog as a centered overlay.
    ///
    /// Shows a loading indicator with sweep animation while stats are being
    /// computed, the full statistics panel once data is available, or an error
    /// message when the computation failed to read the sessions.
    fn render_token_stats_dialog(frame: &mut Frame, area: Rect, app: &mut App) {
        let stats = match app.modal.token_stats.as_ref() {
            Some(Ok(s)) => s,
            Some(Err(msg)) => {
                let msg = msg.clone();
                return Self::render_token_stats_error(frame, area, app, &msg);
            }
            None => {
                return Self::render_token_stats_loading(frame, area, app);
            }
        };

        let m = |tokens: u64| super::token_stats::ProjectTokenStats::format_millions(tokens);

        // Two sections: the cache-aware numbers are primary (what the model
        // actually processed); the raw sum is a dimmed secondary reference
        // (the theoretical upper bound without prompt caching).
        // Built in a scoped borrow so the fade effect below can take &mut App.
        let lines = {
            let theme = &app.theme;
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  Sessions:        {}", stats.session_count),
                    theme.panel_content_style(),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  With prompt caching:",
                    Style::default().fg(theme.accent).bg(theme.bg_light),
                )),
                Line::from(Span::styled(
                    format!("  Input:           {}", m(stats.effective_input_tokens)),
                    theme.panel_content_style(),
                )),
                Line::from(Span::styled(
                    format!("  Output:          {}", m(stats.total_output_tokens)),
                    theme.panel_content_style(),
                )),
                Line::from(Span::styled(
                    format!("  Total:           {}", m(stats.effective_total_tokens())),
                    theme.panel_content_style(),
                )),
                Line::from(Span::styled(
                    format!("  Avg input/sess:  {}", m(stats.avg_input_per_session())),
                    theme.panel_content_style(),
                )),
                Line::from(Span::styled(
                    format!(
                        "  I/O ratio:       {}% / {}%",
                        stats.input_ratio(),
                        stats.output_ratio()
                    ),
                    theme.panel_content_style(),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  Raw (no caching):",
                    Style::default().fg(theme.accent).bg(theme.bg_light),
                )),
                Line::from(Span::styled(
                    format!("  Input:           {}", m(stats.total_input_tokens)),
                    Style::default().fg(theme.text_dim).bg(theme.bg_light),
                )),
                Line::from(Span::styled(
                    format!("  Total:           {}", m(stats.total_tokens())),
                    Style::default().fg(theme.text_dim).bg(theme.bg_light),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  Press Esc to close",
                    Style::default().fg(theme.text_dim).bg(theme.bg_light),
                )),
            ]
        };

        let popup_height = (lines.len() + 2) as u16;
        let popup_width = 42;
        let popup_height = popup_height.min(area.height);
        let popup_width = popup_width.min(area.width);

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];

        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        if popup_area.width < 20 || popup_area.height < 6 {
            return;
        }

        // Add fade-in animation on first render
        Self::maybe_add_popup_fade_effect(app, PopupType::TokenStats, popup_area);
        let theme = &app.theme;

        let overlay = PanelOverlay::new(" Project Token Statistics ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the token statistics error state (a read failure, distinct from
    /// an empty "no sessions" result).
    fn render_token_stats_error(frame: &mut Frame, area: Rect, app: &mut App, msg: &str) {
        let popup_height = 6u16.min(area.height);
        let popup_width = 52u16.min(area.width);

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];

        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        if popup_area.width < 20 || popup_area.height < 6 {
            return;
        }

        Self::maybe_add_popup_fade_effect(app, PopupType::TokenStats, popup_area);
        let theme = &app.theme;

        let lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                format!("  ⚠ {msg}"),
                Style::default().fg(theme.error),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Press Esc to close",
                Style::default().fg(theme.text_dim).bg(theme.bg_light),
            )),
        ];

        let overlay = PanelOverlay::new(" Project Token Statistics ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the token statistics loading state with sweep animation.
    fn render_token_stats_loading(frame: &mut Frame, area: Rect, app: &mut App) {
        let popup_height = 6;
        let popup_width = 42;
        let popup_height = popup_height.min(area.height);
        let popup_width = popup_width.min(area.width);

        let popup_area = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_width),
                Constraint::Min(0),
            ])
            .split(area)[1];

        let popup_area = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(popup_height),
                Constraint::Min(0),
            ])
            .split(popup_area)[1];

        if popup_area.width < 20 || popup_area.height < 6 {
            return;
        }

        // Add fade-in animation on first render (before borrowing activity_indicator)
        Self::maybe_add_popup_fade_effect(app, PopupType::TokenStats, popup_area);
        let theme = &app.theme;

        let label = "Gathering metrics";
        let spans = app
            .ui
            .activity_indicator
            .render_spans(label, theme.text, theme);

        let lines = vec![
            Line::from(""),
            Line::from(spans),
            Line::from(""),
            Line::from(Span::styled(
                "  Press Esc to cancel",
                Style::default().fg(theme.text_dim).bg(theme.bg_light),
            )),
        ];

        let overlay = PanelOverlay::new(" Project Token Statistics ")
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content(lines)
            .content_bg(theme.bg_light)
            .content_style(theme.panel_content_style())
            .selected_style(theme.panel_selected_style());

        frame.render_widget(Clear, popup_area);
        frame.render_widget(overlay, popup_area);
    }

    /// Render the model select popup as a centered 3-column table.
    ///
    /// Columns: `Loaded` | `Name` | `Vision`. A fixed header row sits above the
    /// (scrollable) model rows; the header is decorative and never navigable. The
    /// `Name` column is sized to the longest model name and front-truncated with
    /// `…` if the clamped popup width can't fit it. `Loaded` shows `●`/`○`/`?`
    /// for llamacpp and `-` for openai; `Vision` shows `◉` when supported, `-`
    /// otherwise.
    pub(crate) fn render_model_select_popup(frame: &mut Frame, area: Rect, app: &mut App) {
        use super::editor::FILE_POPUP_PAGE_SIZE;
        use ratatui::style::Modifier;
        use ratatui::widgets::Paragraph;

        let models = app.modal.model_select_models.clone();
        if models.is_empty() {
            return;
        }

        let autodetects = app.config.config.provider.settings.autodetects_models();

        // Column widths (display columns). The Name column is dynamic.
        const ARROW_W: usize = 2;
        const LOADED_W: usize = 6; // max("Loaded", 1)
        const VISION_W: usize = 6; // max("Vision", 1)
        const GAP: usize = 1;
        const RIGHT_PAD: usize = 1;
        const FIXED_W: usize = ARROW_W + LOADED_W + GAP + GAP + VISION_W + RIGHT_PAD;

        // Name column = max of the "Name" header and the longest model name.
        let longest = models.iter().map(|m| m.width()).max().unwrap_or(0);
        let name_w = longest.max(4);

        // Popup width from the required table width, clamped 40–100 & area.
        let required_width = (FIXED_W + name_w + 2) as u16; // +2 borders
        let popup_width = required_width.clamp(40, 100).min(area.width);
        // Review M-19: popup_width can be 0 or 1 on extreme resize; the
        // border subtraction must not underflow.
        let inner_width = popup_width.saturating_sub(2) as usize;
        // If the clamp shrank the width, the Name column absorbs the loss.
        let name_w = inner_width.saturating_sub(FIXED_W).max(1);

        let visible_count = models.len().min(FILE_POPUP_PAGE_SIZE);
        let popup_height = (visible_count + 3) as u16; // header + rows + 2 borders
        let popup_height = popup_height.min(area.height);
        if popup_height < 4 {
            return;
        }

        let popup_x = area.x + (area.width - popup_width) / 2;
        let popup_y = area.y + (area.height - popup_height) / 2;
        let popup_area = Rect {
            x: popup_x,
            y: popup_y,
            width: popup_width,
            height: popup_height,
        };

        Self::maybe_add_popup_fade_effect(app, PopupType::ModelSelect, popup_area);
        let theme = &app.theme;

        let selected = app.modal.model_select_index;
        let scroll_offset = app.modal.model_select_scroll_offset;

        // Virtual scroll window over the model rows (the header is fixed above).
        let page_size = (popup_height as usize - 2 - 1).max(1); // content rows - header
        let mut offset = scroll_offset;
        if selected >= offset + page_size {
            offset = selected - page_size + 1;
        } else if selected < offset {
            offset = selected;
        }
        let visible_end = (offset + page_size).min(models.len());

        // Right-pad a string to `w` display columns.
        let pad = |s: &str, w: usize| -> String {
            let cur = s.width();
            if cur >= w {
                s.to_string()
            } else {
                format!("{s}{}", " ".repeat(w - cur))
            }
        };

        // Header row (muted), fixed at the top of the content.
        let header_bg = theme.bg_light;
        let header = Line::from(vec![
            Span::styled("  ", Style::default().fg(theme.text_muted).bg(header_bg)),
            Span::styled(
                pad("Loaded", LOADED_W),
                Style::default().fg(theme.text_muted).bg(header_bg),
            ),
            Span::styled(" ", Style::default().bg(header_bg)),
            Span::styled(
                pad("Name", name_w),
                Style::default().fg(theme.text_muted).bg(header_bg),
            ),
            Span::styled(" ", Style::default().bg(header_bg)),
            Span::styled(
                pad("Vision", VISION_W),
                Style::default().fg(theme.text_muted).bg(header_bg),
            ),
            Span::styled(" ", Style::default().bg(header_bg)),
        ]);

        let mut lines: Vec<Line> = vec![header];
        for (i, model) in models
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible_end - offset)
        {
            let is_selected = i == selected;
            let bg = if is_selected {
                theme.accent
            } else {
                theme.bg_light
            };

            // Loaded cell: `●`/`○`/`?` (llamacpp) or `-` (openai).
            let (loaded_icon, loaded_color) = if autodetects {
                let loaded = app
                    .config
                    .discovered_models
                    .iter()
                    .find(|m| &m.name == model)
                    .and_then(|dm| dm.loaded);
                match loaded {
                    Some(true) => ("●", theme.success),
                    Some(false) => ("○", theme.warning),
                    None => ("?", theme.text_muted),
                }
            } else {
                ("-", theme.text_muted)
            };

            // Vision cell: `◉` when supported, `-` otherwise.
            let vision = if autodetects {
                app.config
                    .discovered_models
                    .iter()
                    .find(|m| &m.name == model)
                    .is_some_and(|dm| dm.vision == Some(true))
            } else {
                app.config
                    .config
                    .provider
                    .models
                    .iter()
                    .find(|m| &m.name == model)
                    .is_some_and(|m| m.vision)
            };
            let (vision_icon, vision_color) = if vision {
                ("◉", theme.accent)
            } else {
                ("-", theme.text_muted)
            };

            let name_display = AutocompletePopup::truncate_front_str(model, name_w);
            let arrow_style = Style::default()
                .fg(theme.text)
                .bg(bg)
                .add_modifier(if is_selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                });

            lines.push(Line::from(vec![
                Span::styled(if is_selected { "→ " } else { "  " }, arrow_style),
                Span::styled(
                    pad(loaded_icon, LOADED_W),
                    Style::default().fg(loaded_color).bg(bg),
                ),
                Span::styled(" ", Style::default().bg(bg)),
                Span::styled(
                    pad(&name_display, name_w),
                    Style::default().fg(theme.text).bg(bg),
                ),
                Span::styled(" ", Style::default().bg(bg)),
                Span::styled(
                    pad(vision_icon, VISION_W),
                    Style::default().fg(vision_color).bg(bg),
                ),
                Span::styled(" ", Style::default().bg(bg)),
            ]));
        }

        // Fill remaining content rows with blank (bg_light) lines.
        let content_rows = popup_height as usize - 2;
        while lines.len() < content_rows {
            lines.push(Line::from(Span::styled(
                " ".repeat(inner_width),
                Style::default().bg(theme.bg_light),
            )));
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(PANEL_BORDER)
            .border_style(theme.panel_border_style())
            .title(Span::styled(" Select Model ", theme.panel_title_style()));

        let paragraph = Paragraph::new(Text::from(lines))
            .block(block)
            .style(Style::default().bg(theme.bg_light));

        frame.render_widget(Clear, popup_area);
        frame.render_widget(paragraph, popup_area);
    }

    /// Render the theme dialog as a centered two-column table.
    ///
    /// Columns: status icon (`●` active, `○` idle, `✗` error) and name. Built-in
    /// names render in `accent`, user themes in `text_muted`, errored themes in
    /// `red` with a dimmed row and a truncated parse-error second line. The
    /// selected row uses `panel_selected_style`.
    pub(crate) fn render_theme_dialog_popup(frame: &mut Frame, area: Rect, app: &mut App) {
        use super::editor::FILE_POPUP_PAGE_SIZE;
        use ratatui::widgets::Paragraph;

        if app.modal.theme_entries.is_empty() {
            return;
        }

        // Column widths (display columns).
        const ICON_W: usize = 2; // icon + space
        const GAP: usize = 1;
        const RIGHT_PAD: usize = 1;
        const FIXED_W: usize = ICON_W + GAP + RIGHT_PAD;

        // Popup width: a minimum sensible width, clamped to the area. The Name
        // column absorbs whatever is left after the fixed icon column and
        // borders (computed below), so it is purely area-derived.
        let popup_width = 40u16.min(area.width);
        let inner_width = popup_width.saturating_sub(2) as usize;
        let name_w = inner_width.saturating_sub(FIXED_W).max(1);

        let visible_count = app.modal.theme_entries.len().min(FILE_POPUP_PAGE_SIZE);
        // Each errored entry occupies two rows (name + parse error), so the
        // height budget counts those extra rows.
        let error_rows = app
            .modal
            .theme_entries
            .iter()
            .take(visible_count)
            .filter(|e| e.error.is_some())
            .count();
        let popup_height = (visible_count + error_rows + 3) as u16; // header + rows + 2 borders
        let popup_height = popup_height.min(area.height);
        if popup_height < 4 {
            return;
        }

        let popup_x = area.x + (area.width - popup_width) / 2;
        let popup_y = area.y + (area.height - popup_height) / 2;
        let popup_area = Rect {
            x: popup_x,
            y: popup_y,
            width: popup_width,
            height: popup_height,
        };

        Self::maybe_add_popup_fade_effect(app, PopupType::ThemeDialog, popup_area);
        let theme = &app.theme;
        let entries = &app.modal.theme_entries;

        let selected = app.modal.theme_index;

        // Virtual scroll window over the theme rows (header is fixed above).
        // The window is tracked in ROWS, not entries: an errored entry costs
        // two rows (name + parse error), so we walk entries from `offset`
        // accumulating row cost and stop when the content budget is exhausted.
        // This keeps the selected row (and its error line) inside the popup
        // even when errored entries are visible on a short terminal.
        let content_budget = (popup_height as usize).saturating_sub(3); // rows - header
        let mut offset = 0usize;
        // Advance `offset` until the selected entry's rows fit in the window.
        loop {
            let mut rows = 0usize;
            let mut end = offset;
            while end < entries.len() && rows < content_budget {
                rows += if entries[end].error.is_some() { 2 } else { 1 };
                end += 1;
            }
            // Does the selected entry fall within [offset, end)?
            if selected < end {
                break;
            }
            // Selected is below the window: slide `offset` down by one entry.
            offset += 1;
            if offset >= entries.len() {
                offset = entries.len() - 1;
                break;
            }
        }
        let mut rows_used = 0usize;
        let mut visible_end = offset;
        // Stop *before* overshooting: an errored entry costs 2 rows, so adding
        // it at `rows_used == content_budget - 1` would exceed the budget and
        // clip its error line on short terminals.
        while visible_end < entries.len() {
            let cost = if entries[visible_end].error.is_some() {
                2
            } else {
                1
            };
            if rows_used + cost > content_budget {
                break;
            }
            rows_used += cost;
            visible_end += 1;
        }

        // Right-pad a string to `w` display columns.
        let pad = |s: &str, w: usize| -> String {
            let cur = s.width();
            if cur >= w {
                s.to_string()
            } else {
                format!("{s}{}", " ".repeat(w - cur))
            }
        };

        // Active theme name: the stored name only counts when it resolves to
        // a selectable entry (same rule as `resolve_theme`); a deleted or
        // corrupted theme file falls back to marking `default` as live.
        let active_name = if app.config.config.ui.theme.as_deref().is_some_and(|stored| {
            entries
                .iter()
                .any(|e| e.name == stored && e.is_selectable())
        }) {
            app.config.config.ui.theme.clone().unwrap_or_default()
        } else {
            "default".to_string()
        };

        // Header row (muted), fixed at the top of the content.
        let header_bg = theme.bg_light;
        let header = Line::from(vec![
            Span::styled(" ", Style::default().bg(header_bg)),
            Span::styled(
                pad("Name", name_w),
                Style::default().fg(theme.text_muted).bg(header_bg),
            ),
            Span::styled(" ", Style::default().bg(header_bg)),
        ]);

        let mut lines: Vec<Line> = vec![header];
        for (i, entry) in entries
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible_end - offset)
        {
            let is_selected = i == selected;
            let is_active = entry.name == active_name;
            let errored = entry.error.is_some();

            // Status icon: ✗ for errors, ● for the active theme, ○ otherwise.
            let icon = if errored {
                "✗"
            } else if is_active {
                "●"
            } else {
                "○"
            };

            // Name color mirrors the welcome screen's source-based coloring.
            let name_color = if errored {
                theme.error
            } else if matches!(entry.source, crate::themes::ThemeSource::Builtin) {
                theme.accent
            } else {
                theme.text_muted
            };

            let spans = vec![
                Span::styled(format!("{icon} "), Style::default().fg(name_color)),
                Span::styled(pad(&entry.name, name_w), Style::default().fg(name_color)),
            ];

            let row_style = if is_selected {
                theme.panel_selected_style().bg(theme.bg_active)
            } else if errored {
                // Dimmed row for invalid files.
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(ratatui::style::Modifier::DIM)
            } else {
                Style::default()
            };

            lines.push(Line::from(spans).style(row_style));

            // Errored themes show the parse error as a truncated second line.
            if let Some(err) = &entry.error {
                let budget = name_w.saturating_sub(2);
                let shown = if err.width() > budget {
                    format!("{}…", &err[..err.floor_char_boundary(budget)])
                } else {
                    err.clone()
                };
                lines.push(
                    Line::from(vec![
                        Span::styled("  ", Style::default()),
                        Span::styled(
                            shown,
                            Style::default()
                                .fg(theme.error)
                                .add_modifier(ratatui::style::Modifier::DIM),
                        ),
                    ])
                    .style(Style::default().bg(theme.bg_light)),
                );
            }
        }

        // Pad the remaining content rows (up to the clamped inner height) so
        // the panel keeps a stable height even on short terminals.
        let content_rows = (popup_height as usize).saturating_sub(2);
        while lines.len() < content_rows {
            lines.push(Line::from(Span::styled(
                " ".repeat(inner_width),
                Style::default().bg(theme.bg_light),
            )));
        }

        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(PANEL_BORDER)
            .border_style(theme.panel_border_style())
            .title(Span::styled(" Themes ", theme.panel_title_style()));

        let paragraph = Paragraph::new(Text::from(lines))
            .block(block)
            .style(Style::default().bg(theme.bg_light));

        frame.render_widget(Clear, popup_area);
        frame.render_widget(paragraph, popup_area);
    }

    fn render_chat_area(frame: &mut Frame, area: Rect, app: &mut App) {
        let theme = &app.theme;
        use super::messages::ChatRenderer;
        frame.render_widget(Clear, area);
        // Fill full area with chat bg — Block reliably fills all cells
        let bg = Block::new().style(Style::default().bg(theme.bg));
        frame.render_widget(bg, area);
        // 1-char horizontal padding on each side
        let padded = Rect {
            x: area.x.saturating_add(1),
            y: area.y,
            width: area.width.saturating_sub(2),
            height: area.height,
        };
        if padded.width > 0 {
            ChatRenderer::render(frame, padded, app);
        }
    }

    fn render_input_area(frame: &mut Frame, area: Rect, app: &App) {
        let theme = &app.theme;
        use super::editor::EditorRenderer;
        frame.render_widget(Clear, area);
        // Fill with bg_light to visually distinguish input area
        let bg = Block::new().style(Style::default().bg(theme.bg_light));
        frame.render_widget(bg, area);
        // Render side borders (left and right only, no top/bottom)
        let border = Block::new()
            .borders(ratatui::widgets::Borders::LEFT | ratatui::widgets::Borders::RIGHT)
            .border_style(
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(ratatui::style::Modifier::BOLD),
            );
        frame.render_widget(border, area);
        // Inner area for editor content (inside borders)
        let inner = Rect {
            x: area.x.saturating_add(1),
            y: area.y,
            width: area.width.saturating_sub(2),
            height: area.height,
        };
        if inner.width > 0 {
            EditorRenderer::render(frame, inner, app);
        }
    }

    /// Render the command palette overlay.
    ///
    /// Horizontally centered, anchored above the input row, grows upward.
    /// Contains: input row (with "> " prefix), accent divider, filtered command list.
    ///
    /// Single source of truth for the palette page size (review L-38): the
    /// key handler's scroll window imports this constant.
    pub(crate) const PALETTE_MAX_VISIBLE: usize = 15;

    fn render_command_palette(frame: &mut Frame, chat_area: Rect, input_row: Rect, app: &mut App) {
        let theme = &app.theme;
        use super::editor::fuzzy_match_palette_commands;

        let query = app.palette_query().to_string();
        let matches = fuzzy_match_palette_commands(&query, Self::PALETTE_MAX_VISIBLE);
        let visible_count = matches.len().min(Self::PALETTE_MAX_VISIBLE);

        let palette_width = (f64::from(chat_area.width) * 0.6) as u16;
        let palette_width = palette_width.clamp(40, 100).min(chat_area.width);

        // Build command list
        let commands: Vec<(String, String)> = matches
            .iter()
            .take(visible_count)
            .map(|(_, cmd)| {
                let desc = crate::commands::get_palette_command_description(cmd.id, app);
                (cmd.name.to_string(), desc)
            })
            .collect();

        // Input row prefix
        let prefix = match app.modal.state {
            super::mode::AppState::CommandPalette => "> ",
            _ => "> ",
        };

        let overlay = CommandPaletteOverlay::new()
            .query(&query)
            .commands(commands)
            .selected(app.modal.command_palette_selected)
            // Review L-51: don't pass a stale scroll_offset — the widget
            // computes the correct offset internally from `selected`.
            .prefix(prefix)
            .border_style(theme.panel_border_style())
            .title_style(theme.panel_title_style())
            .content_bg(theme.bg_light)
            .text_color(theme.text)
            .accent_color(theme.accent)
            .title(" Commands ")
            .max_visible(Self::PALETTE_MAX_VISIBLE);

        // Palette dimensions: the overlay counts wrapped input/command rows
        // at the actual width, so long descriptions never clip.
        let palette_height = overlay.height(palette_width) as u16;

        // Clamp height to available space
        let space_above = input_row.y.saturating_sub(chat_area.y);
        let palette_height = palette_height.min(space_above);
        if palette_height < 4 {
            return; // Need at least 4: top border + input + 1 command + bottom border
        }

        // Horizontal centering
        let palette_x = chat_area.x + (chat_area.width - palette_width) / 2;
        let palette_y = input_row.y - palette_height;
        let palette_y = palette_y.max(chat_area.y);

        let palette_area = Rect {
            x: palette_x,
            y: palette_y,
            width: palette_width,
            height: palette_height,
        };

        // Add sweep animation on first render
        Self::maybe_add_popup_fade_effect(app, PopupType::CommandPalette, palette_area);

        frame.render_widget(Clear, palette_area);
        frame.render_widget(overlay, palette_area);
    }
}
