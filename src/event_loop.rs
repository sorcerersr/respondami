//! Shared event loop helpers.
//!
//! Extracts duplicated logic between `lib.rs` (main loop) and `agent_events.rs`
//! (agent event loop) — draw, animation tick, and compaction task polling.
//!
//! Rust guideline compliant 2026-02-21

use std::fmt;

use ratatui::Terminal;
use ratatui::backend::Backend;

use crate::session::CompactionPlan;
use crate::tui::{App, AppState, Theme};

/// Result of polling a compaction task.
///
/// Returned by [`handle_compaction_result`] so callers can decide what to do
/// next (restart agent, transition to idle, set `done = true`, etc.).
#[derive(Debug)]
pub enum CompactionResult {
    /// Compaction succeeded. Contains token counts and removed message count.
    Success {
        tokens_before: u32,
        tokens_after: u32,
        messages_removed: u32,
    },
    /// Compaction failed (provider error, serialization error, etc.).
    Failed(String),
    /// Compaction task panicked (`JoinError`).
    Panicked,
}

impl fmt::Display for CompactionResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompactionResult::Success { .. } => write!(f, "compaction succeeded"),
            CompactionResult::Failed(msg) => write!(f, "compaction failed: {msg}"),
            CompactionResult::Panicked => write!(f, "compaction task panicked"),
        }
    }
}

/// Draw a single TUI frame.
///
/// Updates `app.ui.terminal_height` from the frame area and renders the layout.
/// Shared between the main loop (`lib.rs`) and the agent event loop
/// (`agent_events.rs`) to eliminate duplicated `terminal.draw()` closures.
///
/// # Errors
///
/// Returns an error if the terminal draw operation fails.
pub fn draw_frame<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    theme: &Theme,
) -> anyhow::Result<()>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    terminal.draw(|frame| {
        let height = frame.area().height as usize;
        app.ui.terminal_height = height;
        crate::tui::LayoutRenderer::render(frame, app, theme);
    })?;
    Ok(())
}

/// Tick the activity indicator animation if the app is in a working state.
///
/// Uses time-based ticking (~100ms interval) so the animation rate is
/// consistent regardless of which loop drives it.
pub fn tick_activity_indicator(app: &mut App, theme: &Theme) {
    if app.is_working() {
        let (label, _, _) = crate::tui::status_bar::get_activity(&app.modal.state, theme);
        app.ui.activity_indicator.tick(label);
    } else if app.modal.state == AppState::TokenStatsDialog && app.token_stats_task.is_some() {
        app.ui.activity_indicator.tick("Gathering metrics");
    }
}

/// Extract a human-readable panic message from a `JoinError`.
///
/// Consumes the error and downcasts the panic payload to a `String` or
/// `&'static str` (the two payload types `panic!` produces). Falls back to a
/// generic message for non-string payloads or a cancelled (non-panicking)
/// error.
#[must_use]
pub fn join_panic_message(error: tokio::task::JoinError) -> String {
    match error.try_into_panic() {
        Ok(payload) => payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&'static str>()
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "unknown panic payload".to_string()),
        Err(_) => "task was cancelled".to_string(),
    }
}

/// Poll a finished compaction task and apply the result.
///
/// Handles the `JoinHandle` match, calls `apply_compaction`, and pushes the
/// appropriate system/compaction message. Returns a [`CompactionResult`] enum
/// so callers can branch on caller-specific logic (e.g., agent restart vs
/// idle transition).
///
/// When `pinned_scroll_guard` is `true`, `auto_scroll` is guarded by
/// `!app.chat.pinned_scroll`. When `false`, `auto_scroll` is set
/// unconditionally (correct for user-initiated compaction).
///
/// On success, fires the `PostCompact` hooks (side-effect-only; their stdout
/// never reaches the model) with `trigger` and the removed-message count.
pub async fn handle_compaction_result(
    app: &mut App,
    handle: tokio::task::JoinHandle<anyhow::Result<CompactionPlan>>,
    pinned_scroll_guard: bool,
) -> CompactionResult {
    // Take any PreCompact hook context captured before the compaction ran
    // (single application point for both trigger paths). Held locally so it
    // is cleared on every outcome, not just success.
    let precompact_context = app.pending_precompact_context.take();
    match handle.await {
        Ok(Ok(plan)) => {
            // Append the PreCompact hook context to the summary, if any.
            let summary = match precompact_context {
                Some(ctx) if !ctx.is_empty() => plan.summary + &ctx,
                _ => plan.summary,
            };
            match app.session.session_store.apply_compaction(
                summary,
                plan.cut_index,
                plan.tokens_before,
            ) {
                Ok((tb, ta, mr)) => {
                    app.add_compaction_message(tb.saturating_sub(ta), mr);
                    // The compaction rewrite invalidates the provider's prefix
                    // cache, so the post-compaction prompt is genuinely new
                    // input: add its base (`ta`) to the cumulative before the
                    // boundary snapshot, so resume restores the corrected
                    // number. Subsequent Usage deltas telescope from the `ta`
                    // baseline set below, making this segment contribute its
                    // actual max prompt.
                    app.session.cumulative_usage.input_tokens += ta;
                    // Snapshot the live counters at the compaction boundary so
                    // resume restores them exactly even if the tail is later
                    // cut (the snapshot sits at the file's tail and survives
                    // the next compaction's rewrite).
                    app.session
                        .session_store
                        .append_usage_snapshot(crate::agent_events::usage_snapshot(&app.session));
                    // Fire the PostCompact hooks (side-effect-only). The trigger
                    // is carried on the App by the compaction launcher. A blocked
                    // PostCompact (exit 2) cannot undo the compaction, so it is
                    // logged as a non-blocking error (the TUI still shows it).
                    let (post_blocked, post_error, _) = crate::hooks::run_tui_hooks(
                        app,
                        crate::hooks::HookEvent::PostCompact,
                        None,
                        Some(crate::hooks::CompactInfo {
                            trigger: app.compaction_trigger,
                            messages_removed: mr,
                        }),
                    )
                    .await;
                    if post_blocked {
                        tracing::warn!("PostCompact hook blocked (non-blocking): {post_error}");
                    }
                    // Compaction rewrote the session history — the next
                    // outgoing prefix is legitimately different, so reset the
                    // history guard baseline (see `crate::history_guard`).
                    app.session.reset_history_guard();
                    // Compaction rewrote the entry list: the text-loop
                    // detector's stamped absolute entry indices are stale
                    // (review M-1/pass-7). Reset the window so the next
                    // detection re-stamps fresh indices. This is the single
                    // application point for both trigger paths (agent-loop
                    // poll and manual /compact), so both are covered.
                    app.text_loop_detector.reset();
                    // `strip_images_after_view`: the compaction rewrite is
                    // already in flight, so strip images from the kept
                    // entries here too (the summary is text, so images never
                    // survive into it — compaction can't resurrect one).
                    if app.config.config.provider.strip_images_after_view {
                        let ids: Vec<String> = app
                            .session
                            .session_store
                            .entries()
                            .iter()
                            .filter_map(|e| {
                                if let crate::session::SessionEntry::Message {
                                    message:
                                        crate::session::AgentMessage::Tool {
                                            tool_call_id,
                                            images,
                                            ..
                                        },
                                    ..
                                } = e
                                    && !images.is_empty()
                                {
                                    Some(tool_call_id.clone())
                                } else {
                                    None
                                }
                            })
                            .collect();
                        if !ids.is_empty()
                            && let Err(e) = app.session.session_store.strip_tool_images(&ids)
                        {
                            tracing::error!("Failed to strip images after compaction: {e}");
                        }
                    }
                    // Reset the context-usage percentage to the
                    // post-compaction estimate so the status bar reflects the
                    // rewrite immediately (avoids the 0% flicker and the
                    // stuck pre-compaction value — `accumulate_token_usage`
                    // never decreases). The next real Usage event corrects it
                    // via the max() pattern.
                    app.session.current_request_usage = crate::session::RequestTokenUsage {
                        input_tokens: ta,
                        output_tokens: 0,
                        estimated: false,
                    };
                    if pinned_scroll_guard {
                        app.maybe_auto_scroll();
                    } else {
                        app.chat.auto_scroll = true;
                    }
                    CompactionResult::Success {
                        tokens_before: tb,
                        tokens_after: ta,
                        messages_removed: mr,
                    }
                }
                Err(e) => {
                    app.add_system_message(&format!("Compaction failed: {e}"));
                    // `apply_compaction` mutates the in-memory entry list
                    // before the rewrite, so even a failed rewrite leaves the
                    // detector's stamped absolute indices stale (review
                    // M-1/pass-9). Reset on every outcome.
                    app.text_loop_detector.reset();
                    if pinned_scroll_guard {
                        app.maybe_auto_scroll();
                    } else {
                        app.chat.auto_scroll = true;
                    }
                    CompactionResult::Failed(format!("{e}"))
                }
            }
        }
        Ok(Err(e)) => {
            app.add_system_message(&format!("Compaction failed: {e}"));
            if pinned_scroll_guard {
                app.maybe_auto_scroll();
            } else {
                app.chat.auto_scroll = true;
            }
            CompactionResult::Failed(format!("{e}"))
        }
        Err(e) if e.is_panic() => {
            let detail = join_panic_message(e);
            // Full detail (possibly multi-line) goes to the log; the TUI
            // shows only the first line to keep the message compact.
            tracing::error!("Compaction task panicked: {detail}");
            let first_line = detail.lines().next().unwrap_or_default();
            app.add_system_message(&format!("Compaction task panicked: {first_line}"));
            if pinned_scroll_guard {
                app.maybe_auto_scroll();
            } else {
                app.chat.auto_scroll = true;
            }
            CompactionResult::Panicked
        }
        Err(e) => {
            // The task was cancelled (aborted) rather than panicked. This is
            // a defensive fallback — user-initiated cancels are handled by the
            // caller before it ever awaits the handle.
            tracing::error!("Compaction task cancelled: {e}");
            app.add_system_message("Compaction task cancelled.");
            if pinned_scroll_guard {
                app.maybe_auto_scroll();
            } else {
                app.chat.auto_scroll = true;
            }
            CompactionResult::Panicked
        }
    }
}

/// Outcome of polling the main-loop compaction task.
#[derive(Debug)]
pub enum CompactionPollResult {
    /// No compaction task is in flight (or it has not finished yet).
    NotFinished,
    /// Compaction finished and no turn was pending (manual `/compact`).
    /// State has been transitioned to Idle.
    Idle,
    /// Compaction finished and the deferred pre-prompt turn was launched.
    /// `quit` is `true` if the user quit during the turn.
    TurnLaunched { quit: bool },
}

/// Poll the main-loop compaction task; launch a pending turn when it ends.
///
/// Awaits a finished `app.compaction_task`, applies the result via
/// [`handle_compaction_result`], then either transitions to Idle (manual
/// compaction) or launches the agent for the deferred pre-prompt turn.
/// A failed or panicked compaction still launches the pending turn — the
/// agent loop's overflow path is the fallback.
pub async fn poll_compaction_task<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
) -> CompactionPollResult
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    if !app
        .compaction_task
        .as_ref()
        .is_some_and(tokio::task::JoinHandle::is_finished)
    {
        return CompactionPollResult::NotFinished;
    }

    // Checked above — the task is guaranteed to exist.
    let handle = app
        .compaction_task
        .take()
        .expect("compaction task exists while finished");
    let _ = handle_compaction_result(app, handle, false).await;

    if let Some(pending) = app.pending_turn.take() {
        let quit = match crate::turn::launch_agent_turn(app, pending.input, terminal).await {
            Ok(quit) => quit,
            Err(e) => {
                app.add_system_message(&format!("Failed to start agent: {e}"));
                app.chat.auto_scroll = true;
                app.modal.state = AppState::Idle;
                false
            }
        };
        return CompactionPollResult::TurnLaunched { quit };
    }

    app.modal.state = AppState::Idle;
    CompactionPollResult::Idle
}

/// Transition the app to idle state.
///
/// Common cleanup when compaction finishes with an error (or is cancelled).
pub fn transition_to_idle(app: &mut App) {
    app.modal.state = AppState::Idle;
}
