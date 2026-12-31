use ratatui::style::{Color, Modifier, Style};

/// gh-dark inspired color theme.
///
/// All fields are named by usage (semantic roles), not by color.
#[derive(Debug, Clone)]
pub struct Theme {
    // Neutral palette
    pub bg: Color,
    pub bg_dark: Color,
    pub bg_light: Color,
    pub bg_active: Color,
    pub text: Color,
    pub text_muted: Color,
    pub text_dim: Color,
    pub border: Color,
    pub accent: Color,
    // Text & markdown
    pub heading: Color,
    pub link: Color,
    pub inline_code: Color,
    pub list_bullet: Color,
    // Tool calls
    pub tool_read: Color,
    pub tool_write: Color,
    pub tool_edit: Color,
    pub tool_bash: Color,
    pub tool_grep: Color,
    pub tool_find: Color,
    pub tool_ls: Color,
    pub tool_error: Color,
    pub diff_add: Color,
    pub diff_remove: Color,
    // Status bar & state
    pub status_ready: Color,
    pub status_streaming: Color,
    pub status_tool_exec: Color,
    pub status_subagent: Color,
    pub status_compacting: Color,
    pub mode_sdd: Color,
    pub phase_label: Color,
    // Generic semantic roles
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    // Misc
    pub skill_embedded: Color,
    pub help_heading: Color,
    pub panel_skills: Color,
    pub panel_hooks: Color,
}

impl Theme {
    #[must_use]
    pub fn gh_dark() -> Self {
        Self {
            bg: Color::Rgb(0x21, 0x28, 0x30),
            bg_dark: Color::Rgb(0x15, 0x1B, 0x23),
            bg_light: Color::Rgb(0x2a, 0x31, 0x3c),
            bg_active: Color::Rgb(0x26, 0x2c, 0x36),
            text: Color::Rgb(0xd1, 0xd7, 0xe0),
            text_muted: Color::Rgb(0x91, 0x98, 0xa1),
            text_dim: Color::Rgb(0x65, 0x6c, 0x76),
            border: Color::Rgb(0x3d, 0x44, 0x4d),
            accent: Color::Rgb(0x47, 0x8b, 0xe6),
            heading: Color::Rgb(0x4a, 0x8e, 0xd6),
            link: Color::Rgb(0x2a, 0x9e, 0xa8),
            inline_code: Color::Rgb(0x2a, 0x9e, 0xa8),
            list_bullet: Color::Rgb(0x2a, 0x9e, 0xa8),
            tool_read: Color::Rgb(0x2a, 0x9e, 0xa8),
            tool_write: Color::Rgb(0x3e, 0x8a, 0x41),
            tool_edit: Color::Rgb(0xc6, 0x90, 0x26),
            tool_bash: Color::Rgb(0x4a, 0x8e, 0xd6),
            tool_grep: Color::Rgb(0xd7, 0x8b, 0x77),
            tool_find: Color::Rgb(0xd2, 0xa8, 0xc6),
            tool_ls: Color::Rgb(0xdb, 0x6d, 0x28),
            tool_error: Color::Rgb(0xe5, 0x53, 0x4b),
            diff_add: Color::Rgb(0x3e, 0x8a, 0x41),
            diff_remove: Color::Rgb(0xe5, 0x53, 0x4b),
            status_ready: Color::Rgb(0x3e, 0x8a, 0x41),
            status_streaming: Color::Rgb(0x53, 0x9b, 0xf5),
            status_tool_exec: Color::Rgb(0xc6, 0x90, 0x26),
            status_subagent: Color::Rgb(0xb0, 0x83, 0xf0),
            status_compacting: Color::Rgb(0xb0, 0x83, 0xf0),
            mode_sdd: Color::Rgb(0xb0, 0x83, 0xf0),
            phase_label: Color::Rgb(0x2a, 0x9e, 0xa8),
            success: Color::Rgb(0x3e, 0x8a, 0x41),
            warning: Color::Rgb(0xc6, 0x90, 0x26),
            error: Color::Rgb(0xe5, 0x53, 0x4b),
            skill_embedded: Color::Rgb(0xb0, 0x83, 0xf0),
            help_heading: Color::Rgb(0xb0, 0x83, 0xf0),
            panel_skills: Color::Rgb(0xb0, 0x83, 0xf0),
            panel_hooks: Color::Rgb(0x3e, 0x8a, 0x41),
        }
    }

    // Style builders
    #[must_use]
    pub fn bg_style(&self) -> Style {
        Style::default().bg(self.bg)
    }

    #[must_use]
    pub fn text_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg)
    }

    #[must_use]
    pub fn text_muted_style(&self) -> Style {
        Style::default().fg(self.text_muted).bg(self.bg)
    }

    #[must_use]
    pub fn text_dim_style(&self) -> Style {
        Style::default().fg(self.text_dim).bg(self.bg)
    }

    #[must_use]
    pub fn accent_style(&self) -> Style {
        Style::default().fg(self.accent).bg(self.bg)
    }

    #[must_use]
    pub fn accent_bold_style(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .bg(self.bg)
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn heading_style(&self) -> Style {
        Style::default()
            .fg(self.heading)
            .bg(self.bg)
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn bold_style(&self) -> Style {
        Style::default()
            .fg(self.text)
            .bg(self.bg)
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn italic_style(&self) -> Style {
        Style::default()
            .fg(self.text_muted)
            .bg(self.bg)
            .add_modifier(Modifier::ITALIC)
    }

    #[must_use]
    pub fn inline_code_style(&self) -> Style {
        Style::default().fg(self.inline_code)
    }

    #[must_use]
    pub fn link_style(&self) -> Style {
        Style::default().fg(self.link).bg(self.bg)
    }

    #[must_use]
    pub fn error_style(&self) -> Style {
        Style::default().fg(self.error).bg(self.bg)
    }

    #[must_use]
    pub fn warning_style(&self) -> Style {
        Style::default().fg(self.warning).bg(self.bg)
    }

    #[must_use]
    pub fn success_style(&self) -> Style {
        Style::default().fg(self.success).bg(self.bg)
    }

    #[must_use]
    pub fn border_style(&self) -> Style {
        Style::default().fg(self.border)
    }

    #[must_use]
    pub fn border_accent_style(&self) -> Style {
        Style::default().fg(self.accent)
    }

    #[must_use]
    pub fn status_bar_style(&self) -> Style {
        Style::default().fg(self.text_muted).bg(self.bg)
    }

    #[must_use]
    pub fn status_accent_style(&self) -> Style {
        Style::default().fg(self.accent).bg(self.bg)
    }

    #[must_use]
    pub fn user_msg_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg_light)
    }

    #[must_use]
    pub fn selected_style(&self) -> Style {
        Style::default()
            .fg(self.text)
            .bg(self.bg_active)
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn list_bullet_style(&self) -> Style {
        Style::default().fg(self.list_bullet).bg(self.bg)
    }

    #[must_use]
    pub fn code_block_style(&self) -> Style {
        Style::default().bg(self.bg_dark)
    }

    /// Inverted style for text selection highlight.
    #[must_use]
    pub fn selection_style(&self) -> Style {
        Style::default()
            .fg(self.text)
            .bg(self.accent)
            .add_modifier(Modifier::BOLD)
    }

    /// Style for reasoning text body (italic, muted, distinct bg shade).
    #[must_use]
    pub fn thinking_body_style(&self) -> Style {
        Style::default()
            .fg(self.text_dim)
            .bg(self.bg)
            .add_modifier(Modifier::ITALIC)
    }

    /// Style for reasoning block header.
    #[must_use]
    pub fn thinking_header_style(&self) -> Style {
        Style::default()
            .fg(self.text_muted)
            .bg(self.bg)
            .add_modifier(Modifier::BOLD)
    }

    /// Style for reasoning block separator line.
    #[must_use]
    pub fn thinking_separator_style(&self) -> Style {
        Style::default().fg(self.border)
    }

    // Tool call styles

    /// Semantic header color for FilledHeaderBar-based tool call display.
    /// read=`tool_read`, write=`tool_write`, edit=`tool_edit`, bash=`tool_bash`,
    /// grep=`tool_grep`, find=`tool_find`, ls=`tool_ls`, error=`tool_error`.
    /// A user-cancelled call (Esc) is a warning, not a failure: `warning` color.
    #[must_use]
    pub fn tool_header_color(&self, tool_name: &str, has_error: bool, cancelled: bool) -> Color {
        if has_error {
            return self.tool_error;
        }
        if cancelled {
            return self.warning;
        }
        match tool_name {
            "read" => self.tool_read,
            "write" => self.tool_write,
            "edit" => self.tool_edit,
            "bash" => self.tool_bash,
            "grep" => self.tool_grep,
            "find" => self.tool_find,
            "ls" => self.tool_ls,
            _ => self.tool_error, // unknown tools get error color
        }
    }

    /// Style for the target (filename or command) in a tool call header (accent, italic).
    #[must_use]
    pub fn tool_target_style(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .bg(self.bg_dark)
            .add_modifier(Modifier::ITALIC)
    }

    /// Style for metadata in a tool call header (muted).
    #[must_use]
    pub fn tool_meta_style(&self) -> Style {
        Style::default().fg(self.text_muted).bg(self.bg)
    }

    /// Style for content lines inside a tool call (normal text on bg).
    #[must_use]
    pub fn tool_content_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg)
    }

    /// Style for truncated summary line ("... (N more lines, M total)").
    #[must_use]
    pub fn tool_truncated_style(&self) -> Style {
        Style::default().fg(self.text_dim).bg(self.bg)
    }

    /// Style for removed lines in edit diff (error color, muted text).
    #[must_use]
    pub fn tool_diff_remove_style(&self) -> Style {
        Style::default().fg(self.diff_remove).bg(self.bg)
    }

    /// Style for added lines in edit diff (success color, normal text).
    #[must_use]
    pub fn tool_diff_add_style(&self) -> Style {
        Style::default().fg(self.diff_add).bg(self.bg)
    }

    /// Style for error output lines (error text on bg).
    #[must_use]
    pub fn tool_error_content_style(&self) -> Style {
        Style::default().fg(self.error).bg(self.bg)
    }

    // Panel styles (double-line border overlays)

    /// Style for panel borders (`heading` fg on `bg_light`).
    #[must_use]
    pub fn panel_border_style(&self) -> Style {
        Style::default().fg(self.heading).bg(self.bg_light)
    }

    /// Style for panel title bar (reversed: dark text on bright heading).
    ///
    /// fg + bg are set "backwards" so that REVERSED produces the final look:
    /// `fg=bg_light` (dark text), `bg=heading` (bright bar, fills title row).
    #[must_use]
    pub fn panel_title_style(&self) -> Style {
        Style::default()
            .fg(self.heading)
            .bg(self.bg_light)
            .add_modifier(Modifier::BOLD)
            .add_modifier(Modifier::REVERSED)
    }

    /// Style for panel content area (text on `bg_light`).
    #[must_use]
    pub fn panel_content_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg_light)
    }

    /// Style for selected item inside a panel (text on accent, bold).
    #[must_use]
    pub fn panel_selected_style(&self) -> Style {
        Style::default()
            .fg(self.text)
            .bg(self.accent)
            .add_modifier(Modifier::BOLD)
    }
}

// ─── ratatui-md integration ───

impl ratatui_md::MdTheme for Theme {
    // Parsing
    fn text_style(&self) -> Style {
        Theme::text_style(self)
    }
    fn heading_style(&self) -> Style {
        Theme::heading_style(self)
    }
    fn text_muted_color(&self) -> Color {
        self.text_muted
    }
    fn link_style(&self) -> Style {
        Theme::link_style(self)
    }
    fn inline_code_style(&self) -> Style {
        Theme::inline_code_style(self)
    }

    // Rendering
    fn list_bullet_style(&self) -> Style {
        Theme::list_bullet_style(self)
    }
    fn code_block_style(&self) -> Style {
        Theme::code_block_style(self)
    }
    fn text_dim_color(&self) -> Color {
        self.text_dim
    }
    fn text_muted_style(&self) -> Style {
        Theme::text_muted_style(self)
    }
}
