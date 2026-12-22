//! Status bar rendering — activity indicator, context usage, and token stats.
//!
//! Renders the bottom status bar with animated sweep indicator, CWD, git branch,
//! model name, context window percentage (gradient-colored), and cumulative
//! token counts. Includes fallback token estimation during streaming.

use std::collections::HashSet;
use std::hash::BuildHasher;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use tachyonfx::{EffectTimer, Interpolation, Motion, fx};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::App;
use super::mode::{AppState, WorkMode};
use super::theme::Theme;
use crate::agent::token_estimation::estimate_tokens_from_streamed_text;
use crate::provider::ThinkingLevel;

/// Git branch detection result.
#[derive(Debug, Clone)]
pub(crate) enum GitBranch {
    /// Successfully detected a branch name.
    Ok(String),
    /// Git command failed (not a repo, permission denied, etc.).
    Error,
}

/// How long a cached git branch result stays fresh.
///
/// One second keeps the status bar fresh enough that branch changes from any
/// source (agent bash tool, another terminal, external tools) appear within a
/// second, while capping the worst case at one `git` spawn per second instead
/// of one per frame. Lower values trade spawn cost for freshness; the spawn
/// is ~1-5ms, so 1s is far below any perceptible UI cost.
pub(crate) const GIT_BRANCH_TTL: Duration = Duration::from_secs(1);

/// How long a cached planning sub-phase result stays fresh.
///
/// The sub-phase (N/M) is read from the active plan's `task_plan.md`. One second
/// keeps it fresh enough that phase changes appear within a second, while
/// capping the worst case at one file read per second instead of one per
/// frame.
pub(crate) const PHASE_TTL: Duration = Duration::from_secs(1);

/// Detect the current git branch name.
///
/// Returns `Some(GitBranch::Ok(branch))` if inside a git working copy.
/// Returns `Some(GitBranch::Error)` if the git command fails.
/// Returns `None` if `git` is not found or the output is empty (treat as not a git repo).
fn get_git_branch() -> Option<GitBranch> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output();

    match output {
        Ok(out) if out.status.success() => {
            let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if branch.is_empty() {
                None
            } else {
                Some(GitBranch::Ok(branch))
            }
        }
        Ok(_) => Some(GitBranch::Error), // git ran but failed
        Err(_) => None,                  // git not found
    }
}

/// Return the current git branch, re-detecting only when the cache is stale.
///
/// `cache` holds the last result with the `Instant` it was detected. A fresh
/// entry (younger than [`GIT_BRANCH_TTL`]) is returned as a clone without
/// spawning `git`; a missing or stale entry triggers a fresh detection via
/// [`get_git_branch`] and updates the cache. All three outcomes (`Ok`,
/// `Error`, `None`) are cached, so non-repo directories stop spawning `git`
/// after the first second.
pub(crate) fn git_branch_cached(
    cache: &mut Option<(Option<GitBranch>, Instant)>,
) -> Option<GitBranch> {
    if let Some((branch, at)) = cache
        && at.elapsed() < GIT_BRANCH_TTL
    {
        return branch.clone();
    }
    let fresh = get_git_branch();
    let result = fresh.clone();
    *cache = Some((fresh, Instant::now()));
    result
}

/// Return the current planning sub-phase (N/M), re-reading only when the cache is
/// stale.
///
/// `cache` holds the last result with the `Instant` it was read. A fresh entry
/// (younger than [`PHASE_TTL`]) is returned without a file read; a missing or
/// stale entry triggers a fresh read via the planning module and updates the
/// cache.
pub(crate) fn phase_cached(
    cwd: &std::path::Path,
    cache: &mut Option<(Option<(usize, usize)>, Instant)>,
) -> Option<(usize, usize)> {
    if let Some((phase, at)) = cache
        && at.elapsed() < PHASE_TTL
    {
        return *phase;
    }
    let fresh = crate::planning::resolve_plan_dir(cwd)
        .and_then(|plan| crate::planning::current_phase(&plan))
        .map(|p| (p.current, p.total));
    let result = fresh;
    *cache = Some((fresh, Instant::now()));
    result
}

/// Green stop: 0% usage — hardcoded gradient stop, intentionally theme-independent.
pub(crate) const GRADIENT_GREEN: (u8, u8, u8) = (0x57, 0xab, 0x5a);

/// Yellow mid-stop: 50% usage — computed, not in Theme.
pub(crate) const GRADIENT_YELLOW: (u8, u8, u8) = (0xe6, 0xc6, 0x2b);

/// Red stop: 100% usage — hardcoded gradient stop, intentionally theme-independent.
pub(crate) const GRADIENT_RED: (u8, u8, u8) = (0xe5, 0x53, 0x4b);

/// Linearly interpolate between two RGB colors.
pub(crate) fn interpolate_rgb(c1: (u8, u8, u8), c2: (u8, u8, u8), t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::Rgb(
        (f64::from(c1.0) + (f64::from(c2.0) - f64::from(c1.0)) * t) as u8,
        (f64::from(c1.1) + (f64::from(c2.1) - f64::from(c1.1)) * t) as u8,
        (f64::from(c1.2) + (f64::from(c2.2) - f64::from(c1.2)) * t) as u8,
    )
}

/// Green(0%) → Yellow(50%) → Red(100%) gradient.
///
/// `ratio` should be in `[0.0, 1.0]`. Values outside are clamped.
/// Returns `theme.accent` if ratio is NaN.
pub(crate) fn gradient_color(ratio: f64, theme: &Theme) -> Color {
    if ratio.is_nan() {
        return theme.accent;
    }
    let t = ratio.clamp(0.0, 1.0);
    if t < 0.5 {
        interpolate_rgb(GRADIENT_GREEN, GRADIENT_YELLOW, t / 0.5)
    } else {
        interpolate_rgb(GRADIENT_YELLOW, GRADIENT_RED, (t - 0.5) / 0.5)
    }
}

/// Format a token count as a human-readable k value (e.g. 131072 → "131.1k").
pub(crate) fn format_k(value: u32) -> String {
    if value >= 1000 {
        format!("{:.1}k", f64::from(value) / 1000.0)
    } else {
        format!("{value}")
    }
}

/// Render the status bar with gradient-colored context/token segments.
///
/// Segment layout:
/// ```text
///  ◐ Streaming ◐ │ ⌂ cwd │ ⎇ branch │ model │ 12% / 131.1k │ ↑108.1k ↓22.3k
///          sweep         accent      accent      gradient       accent
/// ```
///
/// - Activity indicator: animated sweep for Streaming/ToolExec/Subagent/Compacting, static for Idle
/// - Percentage: input tokens / context window (current context usage)
/// - ↑: cumulative input tokens (max prompt size observed — context growth,
///   assuming full prefix-cache hits; the raw sum of all requests would be
///   many times larger)
/// - ↓: cumulative output tokens (total completion tokens across all requests)
///
/// Input tokens estimate the context actually processed by the model (the
/// prompt cache serves the repeated prefix); output tokens are generated by
/// the model. The estimate is restored on resume, so the counter is stable
/// across close/reopen.
///
/// Get the activity label, color, and whether it should animate.
///
/// All client-side states (Idle, `SessionSelect`, `InitPopup`, `CommandPalette`) map to "Ready" since the LLM is idle.
#[must_use]
pub fn get_activity(state: &AppState, theme: &Theme) -> (&'static str, Color, bool) {
    match state {
        AppState::Streaming => ("◐ Streaming ◐", theme.status_streaming, true),
        AppState::ToolExec => ("◆ Tool Exec ◆", theme.status_tool_exec, true),
        AppState::Subagent => ("◐ Subagent ◐", theme.status_subagent, true),
        AppState::Compacting => ("◎ Compacting ◎", theme.status_compacting, true),
        _ => ("● Ready ●", theme.status_ready, false),
    }
}
/// Build the model segment spans for the status bar.
///
/// Optional loaded icon (llamacpp only) + space + model name + optional vision icon.
/// Loaded: `●` green / `○` orange / `?` muted. Vision: `◉` accent, shown only
/// when supported. The loaded icon is omitted for `openai` (the concept
/// doesn't apply; `loaded` is `None`), so the leading space is the only gap there.
///
/// `compact` removes all inter-segment whitespace (see `build_status_spans`).
#[must_use]
pub fn build_model_spans(app: &App, theme: &Theme, compact: bool) -> Vec<Span<'static>> {
    let autodetects = app.config.config.provider.settings.autodetects_models();
    let mut spans: Vec<Span<'static>> = Vec::new();
    if !compact {
        spans.push(Span::raw(" "));
    }
    if autodetects {
        let (icon, color) = match app.config.loaded {
            Some(true) => ("●", theme.success),
            Some(false) => ("○", theme.warning),
            None => ("?", theme.text_muted),
        };
        spans.push(Span::styled(icon, Style::default().fg(color)));
        if !compact {
            spans.push(Span::raw(" "));
        }
    }
    spans.push(Span::styled(
        app.config.model_name.clone(),
        Style::default().fg(theme.accent),
    ));
    if app.config.vision {
        spans.push(Span::styled(
            if compact { "◉" } else { " ◉" },
            Style::default().fg(theme.accent),
        ));
    }
    spans.push(Span::styled(
        if compact { "│" } else { " │" },
        Style::default().fg(theme.accent),
    ));
    spans
}

/// Build the thinking-level segment spans for the status bar.
///
/// Shown after the model segment for every provider (the wire field is the
/// same; only effort discovery differs). `think: <level>` in normal mode,
/// `think:<level>│` in compact mode.
#[must_use]
pub fn build_thinking_spans(
    level: ThinkingLevel,
    theme: &Theme,
    compact: bool,
) -> Vec<Span<'static>> {
    if compact {
        vec![Span::styled(
            format!("think:{}│", level.label()),
            Style::default().fg(theme.accent),
        )]
    } else {
        vec![
            Span::styled(
                format!(" think: {}", level.label()),
                Style::default().fg(theme.accent),
            ),
            Span::styled(" │", Style::default().fg(theme.accent)),
        ]
    }
}

/// Build the mode segment spans for the status bar.
///
/// The leftmost item: the work-mode label, color-coded per mode so the two are
/// instantly distinguishable. `sdd` is purple (the workflow is "on"); `normal`
/// is muted (free-form). A single leading space in normal mode keeps the label
/// off the window border (same convention as the phase segment); compact mode
/// drops it. Trailing ` │` separator (`│` in compact mode).
#[must_use]
pub fn build_mode_spans(mode: WorkMode, theme: &Theme, compact: bool) -> Vec<Span<'static>> {
    let color = match mode {
        WorkMode::Sdd => theme.mode_sdd,
        WorkMode::Normal => theme.text_muted,
    };
    let mut spans = Vec::new();
    if !compact {
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        mode.label(),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        if compact { "│" } else { " │" },
        Style::default().fg(theme.accent),
    ));
    spans
}

/// The status-bar phase label for the active workflow skill, if any.
///
/// The workflow is sequential (refine → implement → review → commit), so the
/// most-advanced active skill names the current phase. `None` when no workflow
/// skill is active.
#[must_use]
pub fn phase_label<S: BuildHasher>(active_skills: &HashSet<String, S>) -> Option<&'static str> {
    if active_skills.contains("commit") {
        Some("delivery")
    } else if active_skills.contains("review") {
        Some("review")
    } else if active_skills.contains("implement") {
        Some("impl")
    } else if active_skills.contains("refine") {
        Some("design")
    } else {
        None
    }
}

/// Build the phase segment spans for the status bar.
///
/// Shows the current workflow phase (derived from the active skill). During
/// `impl`, the planning sub-phase `(N/M)` is appended when `sub_phase` is
/// `Some`. Returns an empty `Vec` when no workflow skill is active (no segment).
/// Compact mode drops the leading space; the separator becomes `│`.
#[must_use]
pub fn build_phase_spans<S: BuildHasher>(
    active_skills: &HashSet<String, S>,
    sub_phase: Option<(usize, usize)>,
    theme: &Theme,
    compact: bool,
) -> Vec<Span<'static>> {
    let Some(label) = phase_label(active_skills) else {
        return Vec::new();
    };
    let text = match (label, sub_phase) {
        ("impl", Some((cur, total))) => format!("impl ({cur}/{total})"),
        _ => label.to_string(),
    };
    let mut spans = Vec::new();
    if !compact {
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        text,
        Style::default()
            .fg(theme.phase_label)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        if compact { "│" } else { " │" },
        Style::default().fg(theme.accent),
    ));
    spans
}

/// Truncate `s` to at most `max_width` display columns with a middle ellipsis.
///
/// Returns `s` unchanged when it already fits. Otherwise the `…` (1 column)
/// takes one column and the remaining budget splits between head and tail, the
/// head getting the extra column on odd budgets: `"respondami"` at 8 →
/// `"resp…ami"`. `max_width <= 1` → `"…"`. Operates on display width, so wide
/// (CJK) characters are never split across a boundary.
pub(crate) fn truncate_middle(s: &str, max_width: usize) -> String {
    let total = s.width();
    if total <= max_width {
        return s.to_string();
    }
    if max_width <= 1 {
        return '…'.to_string();
    }
    let budget = max_width - 1;
    let head_budget = budget.div_ceil(2);
    let tail_budget = budget / 2;
    let mut head = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw > head_budget {
            break;
        }
        head.push(c);
        w += cw;
    }
    let mut tail = String::new();
    let mut w = 0;
    for c in s.chars().rev() {
        let cw = c.width().unwrap_or(0);
        if w + cw > tail_budget {
            break;
        }
        tail.insert(0, c);
        w += cw;
    }
    format!("{head}…{tail}")
}

/// Compute the display-width budgets for the cwd and branch segments of the
/// compact status line.
///
/// `base_width` is the compact line width with both segments empty; the line
/// fits when `base_width + min(cwd_w, cwd_budget) + min(branch_w, branch_budget)
/// <= area_width`. The longer of the two current names is shrunk first, one
/// column per step, down to a floor of 1 (`…`). `branch` is `None` when there
/// is no branch segment. Returns the `(cwd_budget, branch_budget)` pair; the
/// caller renders each name via [`truncate_middle`].
pub(crate) fn compact_budgets(
    cwd: &str,
    branch: Option<&str>,
    base_width: usize,
    area_width: usize,
) -> (usize, usize) {
    let cwd_w = cwd.width();
    let branch_w = branch.map_or(0, UnicodeWidthStr::width);
    let mut cwd_budget = cwd_w;
    let mut branch_budget = branch_w;
    loop {
        let total = base_width + cwd_budget + branch_budget;
        if total <= area_width {
            return (cwd_budget, branch_budget);
        }
        let prefer_cwd = branch_w == 0 || (cwd_w > 0 && cwd_budget >= branch_budget);
        if prefer_cwd && cwd_budget > 1 {
            cwd_budget -= 1;
        } else if branch_budget > 1 {
            branch_budget -= 1;
        } else if cwd_budget > 1 {
            cwd_budget -= 1;
        } else {
            return (cwd_budget, branch_budget); // both at the floor
        }
    }
}

/// The computed values for one status-bar frame, shared by the normal and
/// compact lines.
#[derive(Clone, Debug)]
pub(crate) struct StatusBarValues {
    /// Pre-rendered activity indicator spans (sweep or static).
    pub(crate) activity_spans: Vec<Span<'static>>,
    /// Directory name shown in the `⌂` segment (raw name; truncated via
    /// `truncate_middle` in `choose_status_line` for compact mode).
    pub(crate) cwd: String,
    /// Git branch state for the `⎇` segment (`None` = no segment).
    pub(crate) branch: Option<GitBranch>,
    /// Context percentage string (includes the `~` estimate prefix).
    pub(crate) pct_str: String,
    /// Context window as a k-formatted string.
    pub(crate) context_window_str: String,
    /// Gradient color for the percentage segment.
    pub(crate) context_color: Color,
    /// Cumulative session input tokens (↑).
    pub(crate) cumulative_input: u32,
    /// Cumulative session output tokens (↓).
    pub(crate) cumulative_output: u32,
    /// Planning sub-phase `(N/M)` for the `impl` phase label.
    pub(crate) sub_phase: Option<(usize, usize)>,
}

/// Assemble the status-line spans in segment order: mode, phase, activity, cwd,
/// branch, model, context, cumulative tokens.
///
/// `compact` removes all inter-segment whitespace (including the mode
/// segment's leading space); `false` renders the spaced layout.
pub(crate) fn build_status_spans(
    app: &App,
    v: &StatusBarValues,
    compact: bool,
) -> Vec<Span<'static>> {
    let theme = &app.theme;
    let mut spans: Vec<Span<'_>> = Vec::new();
    spans.extend(build_mode_spans(app.mode, theme, compact));
    spans.extend(build_phase_spans(
        &app.active_skills,
        v.sub_phase,
        theme,
        compact,
    ));
    if !compact {
        spans.push(Span::styled(
            " ",
            Style::default().fg(theme.text).bg(theme.bg),
        ));
    }
    spans.extend(v.activity_spans.iter().cloned());
    spans.push(Span::styled(
        if compact { "│" } else { " │ " },
        Style::default().fg(theme.accent),
    ));
    spans.push(Span::styled(
        if compact {
            format!("⌂{}│", v.cwd)
        } else {
            format!("⌂ {} │", v.cwd)
        },
        Style::default().fg(theme.accent),
    ));
    match &v.branch {
        Some(GitBranch::Ok(branch)) => {
            spans.push(Span::styled(
                if compact {
                    format!("⎇{branch}│")
                } else {
                    format!(" ⎇ {branch} │")
                },
                Style::default().fg(theme.accent),
            ));
        }
        Some(GitBranch::Error) => {
            spans.push(Span::styled(
                if compact { "⎇?│" } else { " ⎇? │" },
                Style::default().fg(theme.text_muted),
            ));
        }
        None => {}
    }
    spans.extend(build_model_spans(app, theme, compact));
    spans.extend(build_thinking_spans(
        app.config.config.thinking_level,
        theme,
        compact,
    ));
    spans.push(Span::styled(
        if compact {
            format!("{}/{}", v.pct_str, v.context_window_str)
        } else {
            format!(" {} / {}", v.pct_str, v.context_window_str)
        },
        v.context_color,
    ));
    spans.push(Span::styled(
        if compact { "│" } else { " │ " },
        Style::default().fg(theme.accent),
    ));
    spans.push(Span::styled(
        if compact {
            format!(
                "↑{}↓{}",
                format_k(v.cumulative_input),
                format_k(v.cumulative_output)
            )
        } else {
            format!(
                "↑{} ↓{}",
                format_k(v.cumulative_input),
                format_k(v.cumulative_output)
            )
        },
        Style::default().fg(theme.accent),
    ));
    spans
}

/// Choose the status line to render for `area_width` columns.
///
/// The normal line renders when it fits; otherwise the compact
/// (whitespace-trimmed) line does, with cwd and branch middle-ellipsis
/// truncated as a safety net (R-1, R-3).
pub(crate) fn choose_status_line(
    app: &App,
    v: &StatusBarValues,
    area_width: usize,
) -> Line<'static> {
    let normal_line = Line::from(build_status_spans(app, v, false));
    if normal_line.width() <= area_width {
        return normal_line;
    }
    // Base width: compact line with empty cwd/branch (Error/None kept as-is).
    let mut base_values = v.clone();
    base_values.cwd = String::new();
    base_values.branch = match base_values.branch {
        Some(GitBranch::Ok(_)) => Some(GitBranch::Ok(String::new())),
        other => other,
    };
    let base_width = Line::from(build_status_spans(app, &base_values, true)).width();
    let branch_name = match &v.branch {
        Some(GitBranch::Ok(b)) => Some(b.as_str()),
        _ => None,
    };
    let (cwd_budget, branch_budget) = compact_budgets(&v.cwd, branch_name, base_width, area_width);
    let mut compact_values = v.clone();
    compact_values.cwd = truncate_middle(&v.cwd, cwd_budget);
    if let Some(GitBranch::Ok(b)) = &mut compact_values.branch {
        *b = truncate_middle(b, branch_budget);
    }
    Line::from(build_status_spans(app, &compact_values, true))
}

pub fn render_status_bar(frame: &mut Frame, area: Rect, app: &mut App) {
    let theme = &app.theme;
    frame.render_widget(Clear, area);
    // Check for transient status bar message
    if let Some((msg, started_at)) = app.ui.status_bar_message.take() {
        let elapsed = started_at.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            // Apply slide-out effect, message expires
            let slide = fx::slide_out(
                Motion::LeftToRight,
                10,
                0,
                theme.bg,
                EffectTimer::from_ms(400, Interpolation::CubicOut),
            )
            .with_area(area);
            app.ui.effect_manager.add_effect(slide);
            // status_bar_message already taken (None)
        } else {
            // Still showing — put it back
            app.ui.status_bar_message = Some((msg.clone(), started_at));
        }

        // Render the transient message
        let msg_line = Line::from(Span::styled(msg, Style::default().fg(theme.text_muted)));
        let paragraph = Paragraph::new(msg_line).style(Style::default().bg(theme.bg));
        frame.render_widget(paragraph, area);
        return;
    }

    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| ".".to_string());

    let context_window = app.config.context_window;

    // Context usage: use session-level token totals (prompt + completion) for percentage.
    // This represents actual context window usage across the entire session.
    // During streaming, use fallback estimation to avoid the "?" gap.
    let input_tokens = app.session.current_request_usage.input_tokens;
    let has_usage = input_tokens > 0;
    let is_streaming = app.agent.tracker.is_streaming();

    // When streaming and no real usage yet, use fallback estimation.
    // Set the `estimated` flag so the status bar can show "~" prefix.
    let (estimated_input, _estimated_output) = if !has_usage && is_streaming {
        // Additive estimate from the session cache (H2): cached context +
        // system prompt tokens (recomputed at every context mutation) plus
        // the in-flight user message and streaming text. No context clone,
        // no disk read.
        let system_tokens = app
            .session
            .session_store
            .system_prompt_tokens(&app.config.cwd, &app.config.skills);
        let est = app.session.session_store.cached_estimator();
        let mut est_input = app
            .session
            .session_store
            .cached_context_tokens()
            .saturating_add(system_tokens);
        if let Some(user_msg) = &app.agent.current_user_message {
            est_input = est_input
                .saturating_add(est.estimate_tokens("user"))
                .saturating_add(est.estimate_tokens(user_msg));
        }
        let est_output = estimate_tokens_from_streamed_text(&app.agent.streaming_content, &est);
        (est_input + est_output, est_output)
    } else {
        (0, 0)
    };

    // Set the estimated flag for the status bar indicator.
    // This is set when we're using fallback estimation, and cleared when real Usage arrives.
    let is_estimated = !has_usage && is_streaming;
    app.session.current_request_usage.estimated = is_estimated;

    // Use current prompt tokens for percentage (actual context window usage).
    // When estimated, use the estimated input; otherwise use current_request_usage.
    let total_display_tokens = if is_estimated {
        estimated_input
    } else {
        app.session.current_request_usage.input_tokens
    };
    let pct_str = if context_window > 0 {
        let pct = f64::from(total_display_tokens) / f64::from(context_window) * 100.0;
        let prefix = if is_estimated { "~" } else { "" };
        format!("{}{}%", prefix, pct as u64)
    } else {
        "0%".to_string()
    };
    let context_window_str = format_k(context_window);

    // Cumulative session totals: input (↑) and output (↓) tokens.
    // Input is the max prompt observed (context growth, assuming full
    // prefix-cache hits), not the raw sum of all requests — resuming a
    // session restores the same value, so the counter is stable across
    // close/reopen.
    let cumulative_input = app.session.cumulative_usage.input_tokens;
    let cumulative_output = app.session.cumulative_usage.output_tokens;

    // Gradient color for context %
    let context_color = if is_estimated {
        theme.text_muted
    } else if context_window > 0 {
        let pct = f64::from(total_display_tokens) / f64::from(context_window);
        gradient_color(pct, theme)
    } else {
        theme.accent
    };

    // Detect git branch (1s TTL cache; see `git_branch_cached`)
    let git_branch = git_branch_cached(&mut app.ui.git_branch_cache);

    // Activity indicator: animated sweep for working states, static for idle
    let (activity_label, activity_color, is_active) = get_activity(&app.modal.state, theme);
    let activity_spans = if is_active {
        app.ui
            .activity_indicator
            .render_spans(activity_label, activity_color, theme)
    } else {
        app.ui
            .activity_indicator
            .render_static(activity_label, activity_color, theme)
    };

    // The `impl` sub-phase `(N/M)` is read from the active plan (1s TTL cache).
    let sub_phase = phase_cached(&app.config.cwd, &mut app.ui.phase_cache);

    let values = StatusBarValues {
        activity_spans: activity_spans
            .iter()
            .map(|s| Span::styled(s.content.to_string(), s.style))
            .collect(),
        cwd,
        branch: git_branch,
        pct_str,
        context_window_str,
        context_color,
        cumulative_input,
        cumulative_output,
        sub_phase,
    };

    // Fit check: the normal line renders when it fits; otherwise the compact
    // line does, with cwd/branch truncation as a safety net (R-1, R-3).
    let status_line = choose_status_line(app, &values, usize::from(area.width));

    let paragraph = Paragraph::new(status_line).style(Style::default().bg(theme.bg));
    frame.render_widget(paragraph, area);
}
