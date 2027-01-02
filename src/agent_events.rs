//! Agent event processing — bridges the async agent loop with the TUI.
//!
//! Drains `AgentEvent`s from the channel while keeping the terminal responsive.
//! Handles streaming tokens, reasoning, tool calls, usage stats, compaction
//! triggers, and cooperative cancellation. Implements the drain-on-done pattern
//! to prevent final output lines from being silently dropped.

use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::Backend;

use std::fmt;

use crate::agent::build_provider;
use crate::session::{CompactionEngine, CompactionPlan, SessionEntry};
use crate::tui::messages::tool_call::{SubagentStatus, SubagentToolCall};
use crate::tui::messages::{ChatMessage, ToolCallMessage, ToolCallVariant};
use crate::tui::{AbortReason, AgentEvent, App, AppState, CompactionReason};

/// Pending auto-compaction task and associated metadata.
///
/// Holds the background `compute_compaction` task along with the retry message
/// and reason needed to restart the agent after compaction completes.
struct PendingCompaction {
    handle: tokio::task::JoinHandle<anyhow::Result<CompactionPlan>>,
    retry_user_message: Option<String>,
    reason: CompactionReason,
}

impl fmt::Debug for PendingCompaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingCompaction")
            .field("handle", &self.handle.is_finished())
            .field(
                "retry_user_message",
                &self.retry_user_message.as_ref().map(String::len),
            )
            .field("reason", &self.reason)
            .finish()
    }
}

/// Process agent events while maintaining TUI responsiveness.
/// Uses `EventStream` for terminal events (same as main loop).
/// Uses cooperative cancellation via watch channel (no abort).
///
/// `agent_handle` is the spawned agent task. On cancellation, we await this handle
/// with a timeout to ensure the agent finishes cleanly before returning.
///
/// Returns `true` when the user force-quit mid-turn (Ctrl+D): the caller must
/// tear down the terminal and exit. Ctrl+D aborts the agent task and breaks
/// the event loop so the quit propagates through the existing chain
/// (`launch_agent_turn` → `CompactionPollResult::TurnLaunched { quit }`).
pub async fn process_agent_events<B: Backend>(
    app: &mut App,
    mut agent_handle: tokio::task::JoinHandle<()>,
    mut cancel_tx: tokio::sync::watch::Sender<bool>,
    mut rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    terminal: &mut Terminal<B>,
) -> bool
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    let mut done = false;
    // M-2: set by the Ctrl+D arm — force quit mid-turn.
    let mut force_quit = false;
    // M-3: set when the Ok(None) arm has already awaited the agent handle to
    // completion — the final join must not poll a completed handle again
    // (tokio panics "JoinHandle polled after completion").
    let mut handle_joined = false;
    // Pending auto-compaction task (spawn-and-poll pattern).
    // When Some, the event loop polls this task instead of blocking on .await.
    let mut pending_compaction: Option<PendingCompaction> = None;
    // SSE debug capture guard for the current agent task (M1: restart_agent
    // creates it; held until the event loop ends so the provider can write
    // captures for every request of the turn).
    let mut sse_guard: Option<crate::sse_debug::TurnCaptureGuard> = None;
    // H-4: consecutive Stop-hook block counter (per-turn). A broken Stop hook
    // would otherwise restart the agent forever; after MAX_STOP_RESTARTS
    // consecutive blocks we give up and finish the turn.
    let mut stop_block_count: u32 = 0;
    while !done {
        // Draw the frame
        if crate::event_loop::draw_frame(app, terminal).is_err() {
            break;
        }

        // Tick activity indicator animation (time-based, ~10 ticks/s)
        crate::event_loop::tick_activity_indicator(app);

        // Poll in-flight auto-compaction task.
        // When a compaction task is running, the event loop continues to draw,
        // tick the animation, and process terminal events — the UI stays responsive.
        if let Some(pending) = pending_compaction.as_mut()
            && pending.handle.is_finished()
        {
            let compaction = pending_compaction.take().unwrap();
            let retry_user_message = compaction.retry_user_message;
            let reason = compaction.reason;
            let handle = compaction.handle;

            match crate::event_loop::handle_compaction_result(app, handle, true).await {
                crate::event_loop::CompactionResult::Success { .. } => {
                    // Restart agent after compaction (overflow recovery or threshold auto-continue).
                    if let Some(user_msg) = retry_user_message {
                        let system_msg = match reason {
                            CompactionReason::Overflow => {
                                "Context overflow recovered. Retrying your message..."
                            }
                            CompactionReason::Threshold => "Context compacted. Continuing task...",
                        };
                        app.add_system_message(system_msg);
                        app.maybe_auto_scroll();

                        let new_agent = crate::turn::restart_agent(app, user_msg, true);
                        sse_guard = new_agent.sse_guard;

                        agent_handle = new_agent.handle;

                        // Cancel the old cancel channel
                        let _ = cancel_tx.send(true);

                        // Replace channels and continue event loop
                        rx = new_agent.rx;
                        cancel_tx = new_agent.cancel_tx;
                        // Fall through to continue the loop (don't set done = true)
                    }
                }
                crate::event_loop::CompactionResult::Failed(_)
                | crate::event_loop::CompactionResult::Panicked => {
                    crate::event_loop::transition_to_idle(app);
                    done = true;
                }
            }
        }

        // Process agent events (non-blocking with short timeout)
        match tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            Ok(Some(AgentEvent::Token(token))) => {
                // Transition from ToolExec/Subagent back to Streaming when the
                // next response phase begins (after tool calls, the model
                // streams again before deciding whether to call more tools).
                if app.modal.state == AppState::ToolExec || app.modal.state == AppState::Subagent {
                    app.modal.state = AppState::Streaming;
                }
                app.agent.tracker.record(token.len());
                app.push_token(&token);
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::ThinkingStart)) => {
                // Transition from ToolExec/Subagent back to Streaming — thinking
                // is part of the streaming response phase.
                if app.modal.state == AppState::ToolExec || app.modal.state == AppState::Subagent {
                    app.modal.state = AppState::Streaming;
                }
                app.add_thinking_message();
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::ThinkingEnd)) => {
                // Thinking block is static — no animation to stop
            }
            Ok(Some(AgentEvent::Reasoning(text))) => {
                app.agent.tracker.record(text.len());
                app.push_reasoning(&text);
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::ToolCallStart {
                tool_call_id,
                tool_name,
                tool_args,
                cancel_tx,
            })) => {
                // Tool-bearing turn = progress for the text-loop detector;
                // survives to Done(Ok) (review H-1/pass-5).
                app.agent.tool_activity_this_turn = true;
                if tool_name == "agent" {
                    // A subagent run: the status bar shows a dedicated
                    // `Subagent` state (not `ToolExec`) while the child runs.
                    app.modal.state = AppState::Subagent;
                    // The `agent` tool: create the subagent card (pinned status
                    // bar + nested transcript) and register the active
                    // subagent (Esc routes to the child's cancel channel).
                    let name = tool_args
                        .get("agent")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let task = tool_args
                        .get("task")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let card_index = app.chat.chat_messages.len();
                    app.chat
                        .chat_messages
                        .push(ChatMessage::ToolCall(ToolCallMessage {
                            variant: ToolCallVariant::Subagent(SubagentToolCall::new(
                                &tool_call_id,
                                &name,
                                &task,
                                app.config.context_window,
                            )),
                        }));
                    app.maybe_auto_scroll();
                    // Register the active subagent with the child's cancel
                    // channel (carried on the event). Esc routes to the child;
                    // the parent's cancel channel stays untouched.
                    app.subagent.set_active(
                        tool_call_id.clone(),
                        name.clone(),
                        card_index,
                        cancel_tx.unwrap_or_else(|| {
                            let (tx, _rx) = tokio::sync::watch::channel(false);
                            tx
                        }),
                    );
                } else {
                    app.modal.state = AppState::ToolExec;
                    app.add_pending_tool_call(&tool_call_id, &tool_name, &tool_args);
                    app.maybe_auto_scroll();
                }
            }
            Ok(Some(AgentEvent::ToolCallDone {
                tool_call_id,
                result,
                has_error,
                cancelled,
                rtk_original,
            })) => {
                app.agent.tracker.pause_timing(); // Exclude tool exec time from streaming time
                // The `agent` tool finalizes the subagent card (the id is the
                // subagent's id, set by the `ToolCallStart` arm). The child's
                // `Subagent{Done}` already set the status
                // (it arrives first, before the oneshot resolves); here we set
                // the result string + reconcile the status. `active` is already
                // cleared, so use `last_card_index` to locate the card. Other
                // tools go through the normal pending-tool-call path.
                let is_agent_tool = app
                    .subagent
                    .last_card_index
                    .and_then(|idx| app.chat.chat_messages.get(idx))
                    .is_some_and(|m| {
                        matches!(
                            m,
                            ChatMessage::ToolCall(ToolCallMessage { variant: ToolCallVariant::Subagent(card) }) if card.id == tool_call_id
                        )
                    });
                if app
                    .subagent
                    .active
                    .as_ref()
                    .is_some_and(|a| a.id == tool_call_id)
                {
                    // Still active (the `Subagent{Done}` hasn't arrived yet —
                    // rare ordering); finalize fully here.
                    if let Some(card) = app.subagent_card_mut() {
                        card.status = SubagentStatus::from_outcome(has_error, cancelled);
                        card.result = Some(result.clone());
                    }
                    app.invalidate_subagent_card();
                    app.subagent.clear();
                    app.subagent.last_card_index = None; // prevent a stale update on a later non-agent tool
                    app.maybe_auto_scroll();
                    // M-3 (review pass 3): a force quit on this rare-ordering
                    // exit must not leave the parent task detached — abort it
                    // so tool side effects stop with the turn.
                    if force_quit {
                        agent_handle.abort();
                    }
                    return force_quit;
                }
                // The `Subagent{Done}` already finalized the card (status);
                // set the result string via `last_card_index` and reconcile the
                // status with the parent's authoritative flags.
                // Only when the card is a subagent card (avoids updating a
                // stale card on a subsequent non-agent tool's `ToolCallDone`).
                if app.subagent.active.is_none()
                    && is_agent_tool
                    && let Some(idx) = app.subagent.last_card_index
                    && let Some(ChatMessage::ToolCall(msg)) = app.chat.chat_messages.get_mut(idx)
                    && let ToolCallVariant::Subagent(card) = &mut msg.variant
                    && card.status != SubagentStatus::Running
                {
                    card.result = Some(result.clone());
                    card.status = SubagentStatus::from_outcome(has_error, cancelled);
                }
                // Invalidate the height cache *before* clearing the index, so
                // the invalidation can find the card (the result string
                // changes the collapsed card's height from 3 rows to up to 17).
                if is_agent_tool {
                    app.invalidate_subagent_card();
                }
                // The card is now finalized; clear the index so a subsequent
                // non-agent tool's `ToolCallDone` can't update this stale card.
                if is_agent_tool {
                    app.subagent.last_card_index = None;
                }
                app.update_tool_call_result(
                    &tool_call_id,
                    &result,
                    has_error,
                    cancelled,
                    rtk_original,
                );
                // Loop-recovery counter decay: after enough loop-free tool
                // calls, a distinct later loop gets a fresh budget (long
                // sessions). Only meaningful once a recovery has happened.
                app.apply_loop_decay();
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::ToolOutput(text))) => {
                app.append_tool_output(&text);
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::RetryStart {
                attempt,
                max_attempts,
                delay_ms,
                error,
            })) => {
                app.add_system_message(&format!(
                    "Retrying... (attempt {}/{}, {}ms delay) — {}",
                    attempt + 1,
                    max_attempts,
                    delay_ms,
                    error
                ));
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::RetryEnd { success, attempt })) => {
                if success {
                    app.add_system_message(&format!("Retry succeeded after {attempt} attempt(s)."));
                } else {
                    app.add_system_message(&format!("Retry failed after {attempt} attempt(s)."));
                }
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::Usage(usage))) => {
                app.accumulate_token_usage(&usage);
                app.agent
                    .tracker
                    .apply_provider_usage(usage.completion_tokens);
            }
            Ok(Some(AgentEvent::Compaction {
                tokens_saved,
                message_count,
            })) => {
                app.add_compaction_message(tokens_saved, message_count);
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::CompactionProgress { message })) => {
                app.add_system_message(&message);
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::CompactionDone {
                tokens_before,
                tokens_after,
                messages_removed,
            })) => {
                app.add_compaction_message(
                    tokens_before.saturating_sub(tokens_after),
                    messages_removed,
                );
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::CompactionError { message })) => {
                app.add_system_message(&format!("Compaction failed: {message}"));
                app.maybe_auto_scroll();
            }
            Ok(Some(AgentEvent::SaveAssistantMessage { content, usage })) => {
                if app.session.session_store.has_active_session() {
                    let parent_id = app.session.session_store.last_entry_id();
                    if let Err(e) = app.session.session_store.append_message(
                        parent_id,
                        crate::session::AgentMessage::assistant_with_blocks(content, usage),
                    ) {
                        tracing::error!("Failed to save assistant message: {}", e);
                    }
                }
            }
            Ok(Some(AgentEvent::SaveToolResult {
                tool_call_id,
                tool_name,
                tool_args,
                result,
                images,
                has_error,
                cancelled,
                rtk_original,
            })) => {
                if app.session.session_store.has_active_session() {
                    let parent_id = app.session.session_store.last_entry_id();
                    if let Err(e) = app.session.session_store.append_message(
                        parent_id,
                        crate::session::AgentMessage::tool_with_flags(
                            tool_call_id,
                            tool_name,
                            tool_args,
                            result,
                            images,
                            has_error,
                            cancelled,
                            rtk_original,
                        ),
                    ) {
                        tracing::error!("Failed to save tool result: {}", e);
                    }
                }
            }
            Ok(Some(AgentEvent::StripImages { tool_call_ids })) => {
                handle_strip_images_event(app, tool_call_ids);
            }
            Ok(Some(AgentEvent::HookMessage {
                event,
                hook_name,
                success,
                stdout,
                stderr,
                tool_name,
            })) => {
                // Persist first, unconditionally: the replay-side
                // `hook_display` filter decides visibility, so a mode switch
                // between fire and resume can't lose the box (L-2).
                if app.session.session_store.has_active_session() {
                    let parent_id = app.session.session_store.last_entry_id();
                    if let Err(e) = app.session.session_store.append_display(
                        parent_id,
                        crate::session::DisplayKind::Hook {
                            event,
                            hook_name: hook_name.clone(),
                            success,
                            stdout: stdout.clone(),
                            stderr: stderr.clone(),
                            tool_name: tool_name.clone(),
                        },
                    ) {
                        tracing::warn!("Failed to persist hook display entry: {e}");
                    }
                }
                // Drop hook messages when display mode is Hidden
                if app.config.hook_display != crate::tui::HookDisplay::Hidden {
                    app.chat.chat_messages.push(crate::tui::ChatMessage::Hook(
                        crate::tui::messages::HookMessage {
                            event,
                            hook_name: hook_name.clone(),
                            success,
                            stdout: stdout.clone(),
                            stderr: stderr.clone(),
                            tool_name: tool_name.clone(),
                        },
                    ));
                    app.maybe_auto_scroll();
                }
            }
            Ok(Some(AgentEvent::SkillActivation { skill_name })) => {
                handle_skill_activation_event(app, &skill_name);
            }
            Ok(Some(AgentEvent::Subagent { id, inner })) => {
                // Subagent (child agent loop) event. The id is the parent
                // `agent` tool call's tool_call_id; it drives persistence
                // tagging and card routing. Save events persist the
                // transcript tagged with the id and never touch the card;
                // *streaming* events build the card's ordered transcript; the
                // result travels back to the parent tool via the oneshot (not
                // the channel).
                match *inner {
                    AgentEvent::SaveAssistantMessage { content, usage } => {
                        if app.session.session_store.has_active_session() {
                            let parent_id = app.session.session_store.last_entry_id();
                            if let Err(e) = app.session.session_store.append_subagent_message(
                                &id,
                                parent_id,
                                crate::session::AgentMessage::assistant_with_blocks(
                                    content.clone(),
                                    usage.clone(),
                                ),
                            ) {
                                tracing::error!("Failed to save subagent assistant message: {e}");
                            }
                        }
                        // Persistence only. The card's transcript was built
                        // from the `Token` stream; overwriting it here is what
                        // used to replace the whole interleaved stream with the
                        // final paragraph.
                        if let Some(card) = app.subagent_card_mut()
                            && let Some(u) = &usage
                        {
                            card.prompt_tokens = u.prompt_tokens;
                        }
                        app.invalidate_subagent_card();
                    }
                    AgentEvent::SaveToolResult {
                        tool_call_id,
                        tool_name,
                        tool_args,
                        result,
                        images,
                        has_error,
                        cancelled,
                        rtk_original,
                    } => {
                        if app.session.session_store.has_active_session() {
                            let parent_id = app.session.session_store.last_entry_id();
                            if let Err(e) = app.session.session_store.append_subagent_message(
                                &id,
                                parent_id,
                                crate::session::AgentMessage::tool_with_flags(
                                    tool_call_id,
                                    tool_name,
                                    tool_args,
                                    result.clone(),
                                    images,
                                    has_error,
                                    cancelled,
                                    rtk_original,
                                ),
                            ) {
                                tracing::error!("Failed to save subagent tool result: {e}");
                            }
                        }
                        // Persistence only. The row's outcome comes from the
                        // child's `ToolCallDone`, which carries the error and
                        // cancellation flags this event does not.
                        app.invalidate_subagent_card();
                    }
                    AgentEvent::Token(text) => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.push_text(&text);
                        }
                        app.invalidate_subagent_card();
                        app.maybe_auto_scroll();
                    }
                    AgentEvent::Reasoning(text) => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.push_reasoning(&text);
                        }
                        app.invalidate_subagent_card();
                        app.maybe_auto_scroll();
                    }
                    // The provider emits `ThinkingStart` per block; opening a row
                    // here keeps two adjacent thinking blocks from merging into
                    // one whose token count is the sum.
                    AgentEvent::ThinkingStart => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.start_reasoning_block();
                        }
                        app.invalidate_subagent_card();
                    }
                    AgentEvent::ToolCallStart {
                        tool_call_id,
                        tool_name,
                        tool_args,
                        ..
                    } => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.push_tool(&tool_call_id, &tool_name, &tool_args);
                        }
                        app.invalidate_subagent_card();
                        app.maybe_auto_scroll();
                    }
                    AgentEvent::ToolCallDone {
                        tool_call_id,
                        result,
                        has_error,
                        cancelled,
                        ..
                    } => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.finish_tool(&tool_call_id, &result, has_error, cancelled);
                        }
                        app.invalidate_subagent_card();
                        app.maybe_auto_scroll();
                    }
                    AgentEvent::ToolOutput(_) => {
                        // Nested output is deliberately not shown: a row keeps
                        // the call's arguments, and the outcome token is derived
                        // from the result. Overwriting the target with the first
                        // output line destroyed the row's meaning.
                        app.maybe_auto_scroll();
                    }
                    AgentEvent::Usage(usage) => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.prompt_tokens = usage.prompt_tokens;
                        }
                        // Subagent tokens join the status-bar cumulative via
                        // the same max+delta pattern as the parent. The
                        // per-subagent tracker resets on `set_active` (and on
                        // the child's `CompactionApplied`), so each subagent
                        // contributes its own segment max.
                        App::accumulate_usage_into(
                            &mut app.subagent.current_request,
                            &mut app.session.cumulative_usage,
                            &usage,
                        );
                        app.invalidate_subagent_card();
                    }
                    AgentEvent::StepLimitReached => {
                        if let Some(card) = app.subagent_card_mut() {
                            card.step_limited = true;
                        }
                        app.invalidate_subagent_card();
                    }
                    AgentEvent::CompactionApplied {
                        summary,
                        cut_index,
                        tokens_before,
                    } => {
                        // The child's context was rewritten: the post-compaction
                        // prompt is a new segment. Reset the usage tracker so
                        // the next `Usage` event's full prompt counts as new
                        // input (the cumulative never decreases — segments only
                        // sum).
                        app.subagent.current_request = crate::session::RequestTokenUsage::default();
                        handle_subagent_compaction_applied(
                            app,
                            &id,
                            summary,
                            cut_index,
                            tokens_before,
                        );
                    }
                    AgentEvent::Done(Ok(())) => {
                        // The child finished normally. Finalize the card here
                        // (the parent's `ToolCallDone` arrives after the
                        // oneshot resolves, by which point `active` is already
                        // cleared); the parent's `ToolCallDone` then sets the
                        // result string via `last_card_index`.
                        tracing::info!("Subagent {id} finished");
                        let card_index = app.subagent.active.as_ref().map(|a| a.card_index);
                        if let Some(idx) = card_index
                            && let Some(ChatMessage::ToolCall(msg)) =
                                app.chat.chat_messages.get_mut(idx)
                            && let ToolCallVariant::Subagent(card) = &mut msg.variant
                        {
                            card.status = SubagentStatus::Done;
                        }
                        app.invalidate_subagent_card();
                        app.subagent.clear();
                        // Guarded transition: only drop to Streaming if we're
                        // still in the Subagent state (don't clobber an open
                        // HelpPopup or other modal). Matches the Token/
                        // ThinkingStart pattern.
                        if app.modal.state == AppState::Subagent {
                            app.modal.state = AppState::Streaming;
                        }
                        app.maybe_auto_scroll();
                    }
                    AgentEvent::Done(Err(reason)) => {
                        // The child was cancelled or failed. Finalize the card
                        // here (the parent's `ToolCallDone` arrives after the
                        // oneshot resolves); the parent's `ToolCallDone` then
                        // sets the result string via `last_card_index`. Clear
                        // the active state so the next Esc routes to the parent
                        // (or the next subagent).
                        tracing::info!("Subagent {id} aborted: {reason:?}");
                        let cancelled = matches!(&reason, AbortReason::UserCancelled);
                        let card_index = app.subagent.active.as_ref().map(|a| a.card_index);
                        if let Some(idx) = card_index
                            && let Some(ChatMessage::ToolCall(msg)) =
                                app.chat.chat_messages.get_mut(idx)
                            && let ToolCallVariant::Subagent(card) = &mut msg.variant
                        {
                            card.status = SubagentStatus::from_outcome(!cancelled, cancelled);
                        }
                        app.invalidate_subagent_card();
                        app.subagent.clear();
                        // Guarded transition (see Done(Ok) arm above).
                        if app.modal.state == AppState::Subagent {
                            app.modal.state = AppState::Streaming;
                        }
                        app.maybe_auto_scroll();
                    }
                    AgentEvent::LoopDetected { report } => {
                        // Child self-recovered: render a visible note mirroring
                        // the parent's loop-recovery system message.
                        let n = {
                            let entry = app.subagent_loop_recoveries.entry(id.clone()).or_insert(0);
                            *entry += 1;
                            *entry
                        };
                        let max = app.config.config.loop_detection.max_recoveries;
                        let removed_note = report
                            .removed
                            .map_or_else(String::new, |r| format!(" cut {r} messages,"));
                        app.add_system_message(&format!(
                            "\u{26a0}\u{fe0f} Subagent loop detected: {} \u{2014}{removed_note} recovering in place. (recovery {n}/{max})",
                            report.summary()
                        ));
                        app.maybe_auto_scroll();
                    }
                    _ => {
                        // Other events (hook messages, skill activations,
                        // compaction progress) are not shown in the card.
                    }
                }
            }
            Ok(Some(AgentEvent::StepLimitReached)) => {
                // Only ever sent wrapped in `Subagent` (the subagent's step
                // budget). An unwrapped one is a bug — log and ignore.
                tracing::warn!("StepLimitReached outside a subagent run");
            }
            Ok(Some(AgentEvent::CompactionApplied { .. })) => {
                // Only ever sent wrapped in `Subagent` (the subagent's
                // in-place compaction). An unwrapped one is a bug — log and
                // ignore.
                tracing::warn!("CompactionApplied outside a subagent run");
            }
            Ok(Some(AgentEvent::NeedsCompaction {
                reason,
                retry_user_message,
                ..
            })) => {
                // Drain remaining events from the channel before compaction
                app.drain_pending_events(&mut rx);
                if let Some(snap) = app.agent.tracker.finalize_turn() {
                    app.session.session_store.save_token_rate(snap);
                }

                // Run PreCompact hooks before compaction. A blocked hook
                // (exit 2) stops the turn; successful stdout is appended to
                // the summary in `handle_compaction_result`.
                let (compaction_blocked, compaction_blocked_error, precompact_outputs) =
                    crate::hooks::run_tui_hooks(
                        app,
                        crate::hooks::HookEvent::PreCompact,
                        None,
                        None,
                    )
                    .await;

                if compaction_blocked {
                    app.add_system_message(&format!(
                        "Compaction blocked by hook: {compaction_blocked_error}"
                    ));
                    app.maybe_auto_scroll();
                    app.modal.state = AppState::Idle;
                    done = true;
                    continue;
                }

                // Capture PreCompact hook stdout for the summary (applied in
                // `handle_compaction_result`).
                let precompact_context = crate::hooks::format_hook_context(&precompact_outputs);
                if !precompact_context.is_empty() {
                    app.pending_precompact_context = Some(precompact_context);
                }

                // Spawn compaction LLM call as a background task (spawn-and-poll pattern).
                // This keeps the event loop responsive — the UI draws, animates, and
                // processes terminal events while compaction runs.
                let live_config = app.config.live_config();
                let engine = CompactionEngine::from_config(&live_config);
                let provider = match build_provider(&live_config) {
                    Ok(p) => p,
                    Err(e) => {
                        app.add_system_message(&format!(
                            "Compaction failed: Failed to build provider: {e}"
                        ));
                        app.maybe_auto_scroll();
                        app.modal.state = AppState::Idle;
                        done = true;
                        continue;
                    }
                };
                let entries = app.session.session_store.entries().to_vec();
                let config = live_config;
                let cwd = app.config.cwd.clone();
                let skills = app.config.skills.clone();

                let handle = tokio::spawn(async move {
                    engine
                        .compute_compaction(provider, config, entries, cwd, skills, None)
                        .await
                });

                pending_compaction = Some(PendingCompaction {
                    handle,
                    retry_user_message,
                    reason,
                });
                app.modal.state = AppState::Compacting;
                continue;
            }
            Ok(Some(AgentEvent::LoopDetected { report })) => {
                // A degenerate loop was detected; the agent task has stopped
                // (no `Done` follows, so the Stop hook never fires). Decide:
                // cut the looped history and restart (within budget) or stop.
                app.drain_pending_events(&mut rx);
                if let Some(snap) = app.agent.tracker.finalize_turn() {
                    app.session.session_store.save_token_rate(snap);
                }
                app.loop_free_tool_calls = 0;

                match apply_loop_recovery(app, &report) {
                    Some(new_agent) => {
                        sse_guard = new_agent.sse_guard;
                        agent_handle = new_agent.handle;
                        let _ = cancel_tx.send(true);
                        rx = new_agent.rx;
                        cancel_tx = new_agent.cancel_tx;
                    }
                    None => done = true,
                }
                continue;
            }
            Ok(Some(AgentEvent::Done(Ok(())))) => {
                // Drain any remaining Token/Reasoning/Usage events from the channel.
                // Done may arrive while tokens are still buffered (channel cap 256).
                app.drain_pending_events(&mut rx);
                if let Some(snap) = app.agent.tracker.finalize_turn() {
                    app.session.session_store.save_token_rate(snap);
                }
                app.session
                    .session_store
                    .append_usage_snapshot(usage_snapshot(&app.session));

                // Text-echo loop check before the Stop hook: a text-only turn
                // that repeats the same final response is a degenerate loop
                // (typically a Stop-hook re-prompt cycle). A trip takes the
                // same recovery path as a tool-call loop and skips the Stop
                // hook; a turn with tool activity is progress and clears the
                // detector's window.
                if app.config.config.loop_detection.enabled {
                    if app.agent.tool_activity_this_turn {
                        // A turn that executed at least one tool call is progress:
                        // clear the text-echo window so repeated closing lines
                        // across tool-bearing turns can't false-trip a loop cut
                        // (review H-1/pass-5 — the old `pending_tool_calls` and
                        // `pending_tool_call_ids` guards were both dead; the
                        // flag survives to Done(Ok)).
                        app.text_loop_detector.note_tool_activity();
                        app.agent.tool_activity_this_turn = false;
                    } else {
                        // Stamp the index of the turn's assistant message — the
                        // last main-thread Assistant Message entry — so the
                        // detector's window anchor points AT the recorded
                        // response, not past it (H-1: entries().len() would
                        // exclude the very entry the key was recorded for).
                        // Matching the Assistant variant (not just any
                        // Message) keeps the anchor on an assistant entry even
                        // if a save failed and the last Message is a user one
                        // (review L-2/pass-7). Falls back to the entry count
                        // when no main-thread assistant message exists yet.
                        let entry_index = app
                            .session
                            .session_store
                            .entries()
                            .iter()
                            .rposition(|e| {
                                matches!(
                                    e,
                                    SessionEntry::Message {
                                        subagent_id: None,
                                        message: crate::session::AgentMessage::Assistant { .. },
                                        ..
                                    }
                                )
                            })
                            .unwrap_or_else(|| app.session.session_store.entries().len());
                        if let Some(report) = app
                            .text_loop_detector
                            .record(&last_assistant_text(app), entry_index)
                        {
                            app.loop_free_tool_calls = 0;
                            match apply_loop_recovery(app, &report) {
                                Some(new_agent) => {
                                    // The cut removed the looped history, so the
                                    // detector's evidence is gone. The reset
                                    // lives in `apply_loop_recovery`'s Recover
                                    // arm (it covers both cut paths); this
                                    // caller only swaps the agent channels.
                                    sse_guard = new_agent.sse_guard;
                                    agent_handle = new_agent.handle;
                                    let _ = cancel_tx.send(true);
                                    rx = new_agent.rx;
                                    cancel_tx = new_agent.cancel_tx;
                                }
                                None => done = true,
                            }
                            continue;
                        }
                    }
                }

                // Run Stop hooks before finishing. A blocked hook (exit 2)
                // restarts the agent with the stderr as its next instruction.
                let (stop_blocked, stop_blocked_error, _stop_outputs) =
                    crate::hooks::run_tui_hooks(app, crate::hooks::HookEvent::Stop, None, None)
                        .await;

                if stop_blocked {
                    stop_block_count += 1;
                    if stop_restart_allowed(stop_block_count) {
                        // Feed stderr back to the model as its next instruction
                        app.add_system_message(&format!(
                            "Agent blocked from stopping: {stop_blocked_error}"
                        ));
                        app.maybe_auto_scroll();
                        // Restart the agent with the error as a user message
                        let wrapped_error = format!(
                            "Agent was blocked from stopping. Reason: {stop_blocked_error}\n\nContinue your current work.",
                        );

                        let new_agent = crate::turn::restart_agent(app, wrapped_error, true);
                        sse_guard = new_agent.sse_guard;

                        agent_handle = new_agent.handle;

                        // Cancel the old cancel channel
                        let _ = cancel_tx.send(true);

                        // Replace channels and continue event loop
                        rx = new_agent.rx;
                        cancel_tx = new_agent.cancel_tx;
                        continue;
                    }
                    // Cap reached — a broken hook must not loop forever (H-4).
                    tracing::warn!(
                        "Stop hook blocked the agent {stop_block_count} times in a row — giving up"
                    );
                    app.add_system_message(&format!(
                        "Stop hook blocked the agent {stop_block_count} times in a row — giving up; check your hook script"
                    ));
                    app.maybe_auto_scroll();
                } else {
                    // A clean Stop-hook pass resets the consecutive counter.
                    stop_block_count = 0;
                }

                // Snap viewport to bottom so the complete response is visible.
                app.maybe_auto_scroll();
                done = true;
            }
            Ok(Some(AgentEvent::Done(Err(AbortReason::UserCancelled)))) => {
                // User cancelled — drain remaining events (including Usage), show "Cancelled" message.
                app.drain_pending_events(&mut rx);
                if let Some(snap) = app.agent.tracker.finalize_turn() {
                    app.session.session_store.save_token_rate(snap);
                }
                app.session
                    .session_store
                    .append_usage_snapshot(usage_snapshot(&app.session));
                app.add_system_message("Cancelled.");
                // Consume the tool-activity flag: a cancelled tool-bearing
                // turn must not leak the flag into the next turn's Done(Ok)
                // (review L-1/pass-8).
                app.agent.tool_activity_this_turn = false;
                app.maybe_auto_scroll();
                done = true;
            }
            Ok(Some(AgentEvent::Done(Err(AbortReason::StreamAborted)))) => {
                // HTTP-level abort — treat same as user cancellation.
                app.drain_pending_events(&mut rx);
                if let Some(snap) = app.agent.tracker.finalize_turn() {
                    app.session.session_store.save_token_rate(snap);
                }
                app.session
                    .session_store
                    .append_usage_snapshot(usage_snapshot(&app.session));
                app.add_system_message("Cancelled.");
                app.agent.tool_activity_this_turn = false;
                app.maybe_auto_scroll();
                done = true;
            }
            Ok(Some(AgentEvent::Done(Err(
                AbortReason::Error(e) | AbortReason::RetriesExhausted(e),
            )))) => {
                // Real error — drain remaining events (including Usage).
                // Done may arrive while tokens are still buffered.
                app.drain_pending_events(&mut rx);
                if let Some(snap) = app.agent.tracker.finalize_turn() {
                    app.session.session_store.save_token_rate(snap);
                }
                app.session
                    .session_store
                    .append_usage_snapshot(usage_snapshot(&app.session));
                app.add_system_message(&format!("Agent error: {e}"));
                // Consume the tool-activity flag: an errored tool-bearing
                // turn must not leak the flag into the next turn's Done(Ok)
                // (review L-1/pass-8).
                app.agent.tool_activity_this_turn = false;
                app.maybe_auto_scroll();

                // Run Stop hooks before going idle. An error termination with
                // an incomplete plan must not silently stop — the hook forces
                // the agent to continue (same contract as the Done(Ok) path).
                let (stop_blocked, stop_blocked_error, _stop_outputs) =
                    crate::hooks::run_tui_hooks(app, crate::hooks::HookEvent::Stop, None, None)
                        .await;

                if stop_blocked {
                    stop_block_count += 1;
                    if stop_restart_allowed(stop_block_count) {
                        app.add_system_message(&format!(
                            "Agent blocked from stopping: {stop_blocked_error}"
                        ));
                        app.maybe_auto_scroll();
                        let wrapped_error = format!(
                            "Agent was blocked from stopping. Reason: {stop_blocked_error}\n\nContinue your current work.",
                        );
                        let new_agent = crate::turn::restart_agent(app, wrapped_error, true);
                        sse_guard = new_agent.sse_guard;
                        agent_handle = new_agent.handle;
                        let _ = cancel_tx.send(true);
                        rx = new_agent.rx;
                        cancel_tx = new_agent.cancel_tx;
                        continue;
                    }
                    tracing::warn!(
                        "Stop hook blocked the agent {stop_block_count} times in a row — giving up"
                    );
                    app.add_system_message(&format!(
                        "Stop hook blocked the agent {stop_block_count} times in a row — giving up; check your hook script"
                    ));
                    app.maybe_auto_scroll();
                } else {
                    stop_block_count = 0;
                }

                done = true;
            }
            Ok(None) => {
                if pending_compaction.is_some() {
                    // Agent channel closed but a compaction task is still
                    // running. Sleep to avoid a tight loop on the closed
                    // channel; continue polling.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                // M-3: the channel closed without a Done event — the agent
                // task ended abnormally (panic, or a dropped sender). Surface
                // it instead of ending the turn silently. Single poll via
                // `timeout(&mut handle)`: Ok(Ok(())) clean, Ok(Err) crashed,
                // Err(Elapsed) wedged. The handle is never polled twice (tokio
                // panics on a second poll of a completed handle), so the final
                // join below is skipped via `handle_joined`.
                match tokio::time::timeout(Duration::from_secs(5), &mut agent_handle).await {
                    Err(_) => {
                        app.add_system_message(
                            "Agent crashed: the agent task did not finish within 5s",
                        );
                        tracing::error!("Agent task did not finish within 5s");
                        // M-1 (review pass 6): a wedged task must not keep
                        // running detached (tool side effects continuing after
                        // the turn is declared crashed) — abort it.
                        agent_handle.abort();
                    }
                    Ok(Ok(())) => {}
                    Ok(Err(join_err)) => {
                        let detail = if join_err.is_panic() {
                            "the agent task panicked (see logs)".to_string()
                        } else {
                            format!("the agent task failed: {join_err}")
                        };
                        app.add_system_message(&format!("Agent crashed: {detail}"));
                        tracing::error!("Agent task ended without Done: {join_err}");
                    }
                }
                handle_joined = true;
                app.maybe_auto_scroll();
                done = true;
            }
            Err(_) => {}
        }

        // Drain ALL pending terminal events (non-blocking).
        // During streaming, main EventStream is idle — no competition.
        if event::poll(Duration::from_millis(0)).unwrap_or(false) {
            while event::poll(Duration::from_millis(0)).unwrap_or(false) {
                match event::read() {
                    Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                        match key.code {
                            crossterm::event::KeyCode::PageUp => {
                                let page = get_chat_visible_height(app);
                                app.chat.scroll_up(page);
                            }
                            crossterm::event::KeyCode::PageDown => {
                                let page = get_chat_visible_height(app);
                                app.chat.scroll_down(page);
                            }
                            _ if pending_compaction.is_some()
                                && ((key.code == crossterm::event::KeyCode::Char('c')
                                    && key
                                        .modifiers
                                        .contains(crossterm::event::KeyModifiers::CONTROL))
                                    || key.code == crossterm::event::KeyCode::Esc) =>
                            {
                                // Abort the background compaction task
                                if let Some(pending) = pending_compaction.take() {
                                    pending.handle.abort();
                                }
                                app.add_system_message("Compaction cancelled.");
                                app.chat.auto_scroll = true;
                                app.modal.state = AppState::Idle;
                                done = true;
                            }
                            _ if app.subagent.active.is_some()
                                && ((key.code == crossterm::event::KeyCode::Char('c')
                                    && key
                                        .modifiers
                                        .contains(crossterm::event::KeyModifiers::CONTROL))
                                    || key.code == crossterm::event::KeyCode::Esc) =>
                            {
                                // A subagent is active: route Esc to the child's
                                // cancel channel. The parent's cancel channel is
                                // untouched, so the parent turn stays live while
                                // the subagent is cancelled (the `agent` tool
                                // returns a "subagent cancelled" result).
                                if let Some(active) = app.subagent.active.as_ref() {
                                    let _ = active.cancel_tx.send(true);
                                }
                                app.add_system_message("Cancelling subagent...");
                                app.chat.auto_scroll = true;
                            }
                            _ if app.is_working()
                                && ((key.code == crossterm::event::KeyCode::Char('c')
                                    && key
                                        .modifiers
                                        .contains(crossterm::event::KeyModifiers::CONTROL))
                                    || key.code == crossterm::event::KeyCode::Esc) =>
                            {
                                // Signal cooperative cancellation
                                let _ = cancel_tx.send(true);
                                app.add_system_message("Cancelling... (Ctrl+D to force quit)");
                                app.chat.auto_scroll = true;
                                // Don't set done yet — wait for the agent to finish
                                // The Done event will be sent when the agent finishes
                            }
                            // M-2: honor the "Ctrl+D to force quit" promise —
                            // abort the agent task and exit the event loop.
                            _ if key.code == crossterm::event::KeyCode::Char('d')
                                && key
                                    .modifiers
                                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
                            {
                                agent_handle.abort();
                                // M-2 (review pass 5): also stop an in-flight
                                // auto-compaction task. Subagent child tasks are
                                // detached inside the agent loop but bounded by
                                // process exit (their channels close with the
                                // TUI), so no handle is available or needed.
                                if let Some(pending) = pending_compaction.take() {
                                    pending.handle.abort();
                                }
                                force_quit = true;
                                done = true;
                            }
                            _ if match crate::key_handler::layers::streaming_ui::handle_ui_shortcuts(
                                app, &key,
                            ) {
                                Ok(true) => true,
                                Ok(false) => false,
                                // Never swallow silently (review finding M-20):
                                // log, then let the key fall through.
                                Err(e) => {
                                    tracing::warn!("UI shortcut failed: {e}");
                                    false
                                }
                            } =>
                            {
                                // UI shortcut handled (F1, Ctrl+O, Ctrl+T)
                            }
                            _ => {}
                        }
                    }
                    Ok(Event::Mouse(mouse)) => {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                app.chat.scroll_up(crate::mouse::SCROLL_LINES);
                            }
                            MouseEventKind::ScrollDown => {
                                app.chat.scroll_down(crate::mouse::SCROLL_LINES);
                            }
                            _ => {} // clicks, drags, moves — ignored
                        }
                    }
                    Ok(Event::Resize(_, _)) => {
                        let _ = terminal.clear();
                    }
                    _ => {}
                }
            }
        }
    }

    // Agent task finished (naturally or via cooperative cancel).
    // Await the agent task with a timeout to ensure it's fully cleaned up.
    // This prevents task leaks and ensures all resources are freed.
    // M-3: a join failure here (timeout, or a panic the Ok(None) arm did not
    // see) is logged — never silently discarded. Skipped when the Ok(None)
    // arm already awaited the handle (a completed handle must not be polled
    // again — tokio panics on it).
    if !handle_joined
        && let Err(e) = tokio::time::timeout(Duration::from_secs(5), agent_handle).await
    {
        tracing::warn!("Agent task did not finish cleanly: {e}");
    }
    // The SSE capture guard lives until the very end of the turn (the
    // provider writes captures during every request of the agent task).
    drop(sse_guard);
    force_quit
}

/// Build a [`UsageSnapshot`] from the live session counters.
///
/// Captures the exact state the status bar shows, so resume restores it
/// without a recompute.
pub(crate) fn usage_snapshot(
    session: &crate::tui::session_state::SessionState,
) -> crate::session::UsageSnapshot {
    crate::session::UsageSnapshot {
        cumulative_input: session.cumulative_usage.input_tokens,
        cumulative_output: session.cumulative_usage.output_tokens,
        current_input: session.current_request_usage.input_tokens,
        current_output: session.current_request_usage.output_tokens,
    }
}

/// Handle a `SkillActivation` event: update the active skills set, register
/// the skill's frontmatter hooks (idempotent — a re-activation refreshes them
/// from the skill file; activation-scoped firing), persist the activation to
/// the session, and display the activation message.
pub(crate) fn handle_skill_activation_event(app: &mut App, skill_name: &str) {
    app.active_skills.insert(skill_name.to_string());
    if let Some(skill) = app.config.skills.iter().find(|s| s.name == skill_name) {
        crate::hooks::register_skill_hooks(&mut app.config.hook_registry, skill);
    }
    // Persist to session
    if let Err(e) = app.session.session_store.add_activated_skill(skill_name) {
        // No session header yet is expected when the event arrives before
        // session creation (the run_turn_with_input sync loop persists it
        // later); a failure on an existing session is a real persistence
        // error (review L-2/pass-8) and must be surfaced, not swallowed.
        if app.session.session_store.has_active_session() {
            tracing::error!(error = %e, skill_name, "Failed to persist skill activation");
            // L-4: the in-memory header keeps the skill, and any later session
            // rewrite (compaction, loop cut, next activation) persists it — so
            // the loss is conditional, not permanent.
            app.add_system_message(&format!(
                "Warning: skill '{skill_name}' is active but could not be persisted to the session — it may be lost on resume if the session is not rewritten again."
            ));
        } else {
            tracing::debug!(error = %e, skill_name, "Skill activation deferred (no session header yet)");
        }
    }
    // Display the skill activation message (only this, no system message)
    app.chat
        .chat_messages
        .push(crate::tui::ChatMessage::SkillActivation(
            crate::tui::messages::SkillActivationMessage {
                skill_name: skill_name.to_string(),
            },
        ));
    // Persist the banner so it reappears on resume (R-4).
    if app.session.session_store.has_active_session() {
        let parent_id = app.session.session_store.last_entry_id();
        if let Err(e) = app.session.session_store.append_display(
            parent_id,
            crate::session::DisplayKind::SkillActivation {
                skill_name: skill_name.to_string(),
            },
        ) {
            tracing::warn!("Failed to persist skill activation display entry: {e}");
        }
    }
    app.maybe_auto_scroll();
}

/// `Subagent { CompactionApplied }` handler: the child compacted its own
/// context in place and continues. Mirror the result into the subagent's
/// grouped entries (a tagged `Compaction` entry is inserted at the cut
/// point; the full transcript is preserved — R-11).
/// A mirror failure is non-catastrophic (the group is display-only); log and
/// note it. The run is never aborted.
pub(crate) fn handle_subagent_compaction_applied(
    app: &mut App,
    id: &str,
    summary: String,
    cut_index: usize,
    tokens_before: u32,
) {
    if let Err(e) =
        app.session
            .session_store
            .apply_subagent_compaction(id, summary, cut_index, tokens_before)
    {
        tracing::error!("Subagent {id} compaction failed to apply: {e}");
        app.add_system_message(&format!("Subagent compaction failed: {e}"));
    } else {
        app.add_system_message("Subagent compacted its context; continuing...");
    }
    // Subagent compaction inserts a compaction entry mid-list, shifting every
    // later entry index — the text-loop detector's stamped absolute indices
    // are stale (review M-1/pass-6). Reset the window so the next detection
    // re-stamps fresh indices.
    app.text_loop_detector.reset();
    app.invalidate_subagent_card();
}

/// `StripImages` handler (`strip_images_after_view` workaround): the agent
/// loop already stripped the live context; apply the identical transform to
/// the session and rewrite the JSONL (atomic). Failure is logged, not fatal
/// — the live session stays correct in memory; a later resume re-strips
/// (one re-prefill).
pub(crate) fn handle_strip_images_event(app: &mut App, tool_call_ids: Vec<String>) {
    if app.session.session_store.has_active_session()
        && let Err(e) = app.session.session_store.strip_tool_images(&tool_call_ids)
    {
        tracing::error!("Failed to strip images from session: {e}");
    }
}

/// The outcome of a [`decide_loop_recovery`] decision.
#[derive(Debug)]
pub(crate) enum LoopRecoveryDecision {
    /// The cut was applied (or there was no session to cut); restart the agent
    /// with `prompt`. `removed` is the number of messages truncated.
    Recover { prompt: String, removed: u32 },
    /// The recovery budget is exhausted: stop, no cut.
    Exhausted,
    /// The cut failed (I/O): stop with the error message.
    Failed(String),
}

/// Decide how to recover from a detected loop: apply the surgical cut and
/// build the recovery prompt, or stop (budget exhausted / cut failed).
///
/// This is the pure decision core of the loop-recovery path — separated from
/// the channel swapping so it can be unit-tested. It mutates the session
/// (the cut), the history guard (reset), and the recovery counter (increment).
/// The caller handles the system message, `restart_agent`, and channel swap.
///
/// The cut point and prompt depend on the loop kind: a tool-call loop cuts
/// at the first assistant message that issued the repeated call; a text-echo
/// loop cuts at the user message preceding the first matching response.
pub(crate) fn decide_loop_recovery(
    app: &mut App,
    report: &crate::agent::LoopReport,
) -> LoopRecoveryDecision {
    let max_recoveries = app.config.config.loop_detection.max_recoveries;
    if app.loop_recovery_count >= max_recoveries {
        return LoopRecoveryDecision::Exhausted;
    }

    // Locate and apply the surgical cut. The pre-loop work and the user's
    // instruction are preserved.
    let entries = app.session.session_store.entries().to_vec();
    let cut_index = match report.kind {
        crate::agent::LoopKind::ToolCall => {
            crate::session::find_loop_cut_index(&entries, &report.tool_name, &report.canonical_args)
        }
        crate::agent::LoopKind::TextEcho => crate::session::find_text_loop_cut_index(
            &entries,
            &report.canonical_args,
            report.window_start,
        ),
        // The thinking detector matched fuzzily, so the anchor is fuzzy too:
        // the first assistant message whose thinking is ≥ the configured
        // similarity to the repeated thought (an exact-match anchor would
        // miss the run's first textual variant). The scan is bounded by the
        // detector's window (evidence horizon) so a legitimate older
        // occurrence cannot anchor the cut (review M-2).
        crate::agent::LoopKind::Thinking => crate::session::find_thinking_loop_cut_index(
            &entries,
            &report.canonical_args,
            app.config.config.loop_detection.thinking_window,
            app.config.config.loop_detection.thinking_similarity,
        ),
    };
    let mut removed = 0u32;
    if app.session.session_store.has_active_session() {
        match app.session.session_store.apply_loop_cut(
            cut_index,
            &report.tool_name,
            &report.args_preview,
            report.count,
        ) {
            Ok(n) => removed = n,
            Err(e) => return LoopRecoveryDecision::Failed(e.to_string()),
        }
        // The history was rewritten: reset the guard baseline so the next
        // outgoing request is not flagged as drift.
        app.session.reset_history_guard();
    }

    app.loop_recovery_count += 1;
    let prompt = match report.kind {
        crate::agent::LoopKind::ToolCall => crate::agent::loop_recovery_prompt(
            &report.tool_name,
            &report.args_preview,
            report.count,
            app.loop_recovery_count,
            max_recoveries,
        ),
        crate::agent::LoopKind::TextEcho => crate::agent::text_loop_recovery_prompt(
            &report.args_preview,
            report.count,
            app.loop_recovery_count,
            max_recoveries,
        ),
        crate::agent::LoopKind::Thinking => crate::agent::thinking_loop_recovery_prompt(
            &report.args_preview,
            report.count,
            app.loop_recovery_count,
            max_recoveries,
        ),
    };
    LoopRecoveryDecision::Recover { prompt, removed }
}

/// Apply a loop-recovery decision: show the system message and either
/// restart the agent with the recovery prompt or end the turn.
///
/// Shared by the `LoopDetected` event (tool-call loop) and the `Done(Ok)`
/// text-echo trip. Returns the restarted agent when recovering (the caller
/// swaps the channels), or `None` when the turn ends (budget exhausted or
/// cut failed). The caller must have already drained events, finalized the
/// turn, and zeroed `loop_free_tool_calls`.
fn apply_loop_recovery(
    app: &mut App,
    report: &crate::agent::LoopReport,
) -> Option<crate::turn::RestartedAgent> {
    match decide_loop_recovery(app, report) {
        LoopRecoveryDecision::Exhausted => {
            app.add_system_message(&format!(
                "⚠️ Loop recovery failed after {} attempts — the model keeps repeating the same action. Intervene manually.",
                app.config.config.loop_detection.max_recoveries,
            ));
            app.maybe_auto_scroll();
            None
        }
        LoopRecoveryDecision::Failed(e) => {
            app.add_system_message(&format!("Loop cut failed: {e}"));
            app.maybe_auto_scroll();
            None
        }
        LoopRecoveryDecision::Recover { prompt, removed } => {
            // The cut rewrote the entry list: the text-loop detector's stamped
            // absolute entry indices are stale (review M-1/pass-8). Reset the
            // window so the next detection re-stamps fresh indices — this is
            // the single reset site for both cut paths (tool-call and
            // text-echo); their callers only swap the agent channels.
            app.text_loop_detector.reset();
            app.add_system_message(&format!(
                "⚠️ Loop detected: {} ×{} — truncated {removed} messages, continuing. (recovery {}/{})",
                report.summary(),
                report.count,
                app.loop_recovery_count,
                app.config.config.loop_detection.max_recoveries,
            ));
            app.maybe_auto_scroll();
            Some(crate::turn::restart_agent(app, prompt, true))
        }
    }
}

/// The normalized visible text of the current turn's response.
///
/// `streaming_content` accumulates the turn's visible text tokens and is
/// cleared in `start_streaming` (every turn, including re-prompts), so at
/// `Done(Ok)` it is exactly this turn's text — empty on a reasoning-only turn
/// (which sends `Done` without a `SaveAssistantMessage`, so reading the
/// session store would return the *previous* turn's text and re-record a
/// stale key). For a text-only turn it equals the saved content block's text,
/// so the normalized key matches what the cut logic compares against.
fn last_assistant_text(app: &App) -> String {
    crate::agent::normalize_text(&app.agent.streaming_content)
}

/// Calculate the visible height of the chat area in lines.
/// Terminal height minus input area, status bar, and working indicator (if active).
#[must_use]
pub fn get_chat_visible_height(app: &App) -> usize {
    let input_height = crate::tui::layout::LayoutRenderer::input_area_height(app);
    let status_height = 1;
    app.ui
        .terminal_height
        .saturating_sub(input_height + status_height)
}

/// Whether a Stop-hook block at `consecutive_blocks` may restart the agent
/// (H-4). A broken Stop hook would otherwise loop forever burning tokens;
/// after [`MAX_STOP_RESTARTS`] consecutive blocks the turn is finished
/// instead. The counter resets on a clean Stop-hook pass or when a new
/// `process_agent_events` call starts (a new turn); mid-turn loop-recovery
/// restarts do not reset it — blocks remain "consecutive" across them.
#[must_use]
pub(crate) fn stop_restart_allowed(consecutive_blocks: u32) -> bool {
    consecutive_blocks <= MAX_STOP_RESTARTS
}

/// Maximum consecutive Stop-hook blocks before giving up (H-4).
pub(crate) const MAX_STOP_RESTARTS: u32 = 2;
