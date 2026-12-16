//! Agent loop and tool orchestration.
//!
//! Spawns the agent task via `run_agent_with_snapshot()`, handles streaming
//! responses, tool execution, retry logic, and cooperative cancellation.
//!
//! Rust guideline compliant 2026-02-21

mod loop_detector;
mod prompts;
mod streaming;
pub mod subagents;
pub mod token_estimation;

#[cfg(test)]
mod loop_detector_tests;
#[cfg(test)]
mod mod_tests;
#[cfg(test)]
mod streaming_tests;
#[cfg(test)]
mod subagents_tests;
#[cfg(test)]
mod token_estimation_tests;

#[doc(inline)]
pub use loop_detector::{
    DEFAULT_TEXT_THRESHOLD, DEFAULT_TEXT_WINDOW, DEFAULT_THINKING_SIMILARITY,
    DEFAULT_THINKING_THRESHOLD, DEFAULT_THINKING_WINDOW, DEFAULT_THRESHOLD, DEFAULT_WINDOW,
    LoopDetector, LoopKind, LoopReport, TextLoopDetector, ThinkingLoopDetector, canonical_args,
    find_context_loop_cut_index, jaccard_similarity, loop_recovery_prompt, normalize_text,
    text_loop_recovery_prompt, thinking_loop_recovery_prompt, tokenize_thinking,
};
#[doc(inline)]
pub use prompts::get_system_prompt;
#[doc(inline)]
pub use streaming::{AgentResponse, build_provider, stream_response_from_messages};

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// Marker prefix emitted when a subagent exhausts its step budget. The
/// display adapter keys the reloaded card's step-limited flag on it, so the
/// emitter and the adapter must stay in sync (L-1).
pub const STEP_LIMIT_MARKER: &str = "[Step limit reached";

use crate::agent::token_estimation::TokenEstimator;
use crate::config::Config;
use crate::history_guard::{HistoryGuard, MessageDigest, message_digest};
use crate::hooks::HookRegistry;
use crate::provider::Provider;
use crate::session::{
    AgentMessage, CompactionEngine, ContentBlock, RequestTokenUsage, SessionEntry, SessionStore,
    ToolCall,
};
use crate::skills::Skill;
use crate::tools::rtk::rewrite_command;
use crate::tools::{CancelGuard, ToolRegistry};
use crate::tui::AbortReason;
use crate::tui::AgentEvent;
use crate::tui::CompactionReason;

use std::path::PathBuf;
use tokio::sync::mpsc;
use tokio::sync::watch;

use self::subagents::{
    BUILT_IN_SUBAGENTS, SUBAGENT_MAX_STEPS, SubagentOutcome, find_subagent, spawn_subagent,
};

/// Build the system prompt with AGENTS.md appended (if available) and skills XML block.
///
/// Structure:
/// 1. Base system prompt
/// 2. AGENTS.md wrapped in `<project_context>` XML block (if found)
/// 3. Skills XML block (if any)
/// 4. Current date and working directory
///
/// Returns `(system_prompt, load_error)`. On error, `system_prompt` is the
/// standard prompt (fallback).
#[must_use]
pub fn build_system_prompt_with_agents_md(
    cwd: &Path,
    skills: &[Skill],
) -> (String, Option<io::Error>) {
    let mut prompt = get_system_prompt().to_string();
    let mut load_error = None;

    // Append AGENTS.md wrapped in XML block
    match crate::agents_md::load_agents_md(cwd) {
        Ok(Some((content, path))) => {
            let path_str = path.display();
            prompt.push_str("\n\n<project_context>\n\n");
            prompt.push_str("Project-specific instructions and guidelines:\n\n");
            prompt.push_str(&format!(
                "<project_instructions path=\"{}\">\n{}\n</project_instructions>\n\n</project_context>",
                path_str,
                content.trim()
            ));
        }
        Ok(None) => {}
        Err(e) => {
            load_error = Some(e);
        }
    }

    // Append skills XML block (always, even on AGENTS.md error)
    let skills_xml = crate::skills::format_skills_for_prompt(skills);
    if !skills_xml.is_empty() {
        prompt.push_str(&skills_xml);
    }

    // Append date and working directory
    prompt.push_str(&build_date_and_cwd(cwd));

    (prompt, load_error)
}

/// Append "Current date: YYYY-MM-DD" and "Current working directory: /path".
fn build_date_and_cwd(cwd: &Path) -> String {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let cwd_str = cwd.display().to_string();
    format!("\nCurrent date: {date}\nCurrent working directory: {cwd_str}")
}

/// Build context messages from the session, including system prompt.
///
/// Returns `(messages, load_error)`. On AGENTS.md load error, messages use
/// the standard system prompt and the error is returned separately.
///
/// Also stores the built prompt in the session's cache
/// (`set_system_prompt`) so the per-frame status-bar path never re-reads
/// AGENTS.md from disk (H2).
#[must_use]
pub fn build_context_with_system(
    session_store: &mut SessionStore,
    cwd: &Path,
    skills: &[Skill],
) -> (Vec<AgentMessage>, Option<io::Error>) {
    let (system_prompt, load_error) = build_system_prompt_with_agents_md(cwd, skills);
    session_store.set_system_prompt(system_prompt.clone());
    let mut messages = vec![AgentMessage::system(system_prompt)];
    messages.extend(session_store.build_context());
    (messages, load_error)
}

/// Run the agent loop with a snapshot of context messages and cooperative cancellation.
///
/// Does NOT take ownership of the `SessionStore`. The caller retains full access
/// to the conversation at all times, making cancellation safe.
///
/// All session bookkeeping is sent via `AgentEvent` (`SaveAssistantMessage`, `SaveToolResult`).
/// Tool call display is sent via `AgentEvent` (`ToolCallStart`, `ToolCallDone`).
/// Cancellation is cooperative via a watch channel — the task checks at natural break points.
#[expect(
    clippy::too_many_arguments,
    reason = "agent entry point takes the full turn context; a struct would hide the data flow"
)]
pub async fn run_agent_with_snapshot(
    context_messages: Vec<AgentMessage>,
    user_message: String,
    config: Config,
    cwd: PathBuf,
    tool_registry: ToolRegistry,
    hook_registry: HookRegistry,
    skills: Vec<crate::skills::Skill>,
    tx: mpsc::Sender<AgentEvent>,
    cancel_rx: watch::Receiver<bool>,
    rtk_state: crate::tools::rtk::RtkState,
    history_guard: Arc<Mutex<HistoryGuard>>,
    max_steps: Option<u32>,
    subagent_id: Option<String>,
) {
    // Check for cancellation before doing any work (e.g. a cancel that
    // arrived while the task was being scheduled).
    if *cancel_rx.borrow() {
        let _ = tx
            .send(AgentEvent::Done(Err(AbortReason::UserCancelled)))
            .await;
        return;
    }

    let provider = match build_provider(&config) {
        Ok(p) => p,
        Err(e) => {
            let _ = tx
                .send(AgentEvent::Done(Err(AbortReason::Error(format!(
                    "Failed to build provider: {e}"
                )))))
                .await;
            return;
        }
    };

    run_agent_loop(
        provider,
        context_messages,
        user_message,
        config,
        cwd,
        tool_registry,
        hook_registry,
        skills,
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        max_steps,
        subagent_id,
    )
    .await;
}

/// Test-only entry point: the agent loop with an injected provider (mocks
/// can't be reached through `build_provider`, which builds from config).
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "test wrapper mirrors the public entry point plus the provider"
)]
pub(crate) async fn run_agent_with_snapshot_with_provider(
    provider: Provider,
    context_messages: Vec<AgentMessage>,
    user_message: String,
    config: Config,
    cwd: PathBuf,
    tool_registry: ToolRegistry,
    hook_registry: HookRegistry,
    skills: Vec<crate::skills::Skill>,
    tx: mpsc::Sender<AgentEvent>,
    cancel_rx: watch::Receiver<bool>,
    rtk_state: crate::tools::rtk::RtkState,
    history_guard: Arc<Mutex<HistoryGuard>>,
    max_steps: Option<u32>,
    subagent_id: Option<String>,
) {
    if *cancel_rx.borrow() {
        let _ = tx
            .send(AgentEvent::Done(Err(AbortReason::UserCancelled)))
            .await;
        return;
    }
    run_agent_loop(
        provider,
        context_messages,
        user_message,
        config,
        cwd,
        tool_registry,
        hook_registry,
        skills,
        tx,
        cancel_rx,
        rtk_state,
        history_guard,
        max_steps,
        subagent_id,
    )
    .await;
}

/// The agent loop body: stream → tools → repeat, with retry, compaction,
/// step budget, and cooperative cancellation.
#[expect(
    clippy::too_many_arguments,
    reason = "loop takes the full turn context; a struct would hide the data flow"
)]
async fn run_agent_loop(
    provider: Provider,
    context_messages: Vec<AgentMessage>,
    user_message: String,
    config: Config,
    cwd: PathBuf,
    tool_registry: ToolRegistry,
    mut hook_registry: HookRegistry,
    skills: Vec<crate::skills::Skill>,
    tx: mpsc::Sender<AgentEvent>,
    cancel_rx: watch::Receiver<bool>,
    rtk_state: crate::tools::rtk::RtkState,
    history_guard: Arc<Mutex<HistoryGuard>>,
    max_steps: Option<u32>,
    subagent_id: Option<String>,
) {
    let compaction_engine = CompactionEngine::from_config(&config);

    // Build initial context from snapshot + user message.
    let mut current_context = context_messages;
    current_context.push(AgentMessage::user(user_message.clone()));

    // Per-message digests, kept in lockstep with `current_context` for the
    // history guard (vLLM prefix-cache stability).
    let mut context_digests: Vec<MessageDigest> =
        current_context.iter().map(message_digest).collect();

    // Skills activated this run (the subagent's own set). Used to build the
    // `Session` entry's `activated_skills` for the VCC skill re-injection on
    // in-place compaction. The main agent's active skills live in the TUI
    // (session store), not here, so this is only consulted for subagents.
    let mut active_skills: Vec<String> = Vec::new();

    let mut current_request_usage: RequestTokenUsage = RequestTokenUsage::default();

    // Degenerate-loop detector: a sliding window of recent tool calls. Created
    // from config; when `enabled` is false it is never consulted (record is a
    // no-op guard below). The recovery decision lives in the TUI, not here.
    let mut loop_detector = config.loop_detection.enabled.then(|| {
        LoopDetector::new(
            config.loop_detection.window,
            config.loop_detection.threshold,
        )
    });

    // Thinking-loop detector: a sliding window of recent thinking blocks,
    // compared fuzzily (token-set Jaccard). Same `enabled` gate as the
    // tool-call detector; records each accepted response's thinking before
    // its tool calls execute, so a trip cuts before the spiral's calls are
    // spent.
    let mut thinking_detector = config.loop_detection.enabled.then(|| {
        ThinkingLoopDetector::new(
            config.loop_detection.thinking_window,
            config.loop_detection.thinking_threshold,
            config.loop_detection.thinking_similarity,
        )
    });

    // Retry tracking for transient provider errors
    let mut stream_retry_count = 0u32;
    // Per-child loop recovery counter (no decay — children are short-lived).
    let mut loop_recoveries = 0u32;
    let max_stream_retries = if config.retry.enabled {
        config.retry.max_retries
    } else {
        0
    };
    let base_delay_ms = config.retry.base_delay_ms;

    let mut steps = 0u32;
    loop {
        // Step budget (subagents only; `None` = main agent, unlimited).
        // On exhaustion: end with the partial answer so far plus a note.
        if let Some(limit) = max_steps
            && steps >= limit
        {
            let _ = tx.send(AgentEvent::StepLimitReached).await;
            let _ = tx
                .send(AgentEvent::SaveAssistantMessage {
                    content: vec![ContentBlock::Text {
                        text: format!("{STEP_LIMIT_MARKER} — the subagent stopped here with a partial answer.]"),
                    }],
                    usage: None,
                })
                .await;
            let _ = tx.send(AgentEvent::Done(Ok(()))).await;
            return;
        }
        steps += 1;

        // Check for cooperative cancellation at natural break point
        if *cancel_rx.borrow() {
            let _ = tx
                .send(AgentEvent::Done(Err(AbortReason::UserCancelled)))
                .await;
            return;
        }

        // Check if compaction is needed BEFORE streaming the next response.
        // Positioned here so that tool calls from the previous response have already
        // executed. On the first iteration, current_request_usage is (0, 0) so
        // should_compact() always returns false — no premature compaction.
        if compaction_engine.should_compact(current_request_usage.input_tokens) {
            // Subagents compact their own context in place and continue; the
            // main agent signals the TUI (which orchestrates the compaction
            // and restarts the agent) and returns.
            if subagent_id.is_some() {
                // Compact in place when the live window is large enough for
                // VCC; when it is too small, skip the compaction (the
                // threshold is a heuristic). If the engine refuses (e.g. LLM
                // mode's higher floor), that is non-fatal: the provider's
                // `ContextOverflow` is the real governor. Either way, fall
                // through to the stream call so the provider refreshes
                // `current_request_usage` — a `continue` would re-enter this
                // gate on the stale usage and busy-spin until the step budget
                // trips.
                if !context_too_small_to_compact(&current_context) {
                    match compact_in_place(
                        &mut current_context,
                        &mut context_digests,
                        &history_guard,
                        subagent_id.as_deref().expect("checked above"),
                        &active_skills,
                        &compaction_engine,
                        &provider,
                        &config,
                        &cwd,
                        &skills,
                        &tx,
                        &mut hook_registry,
                        &user_message,
                    )
                    .await
                    {
                        Ok(()) => {
                            // Reset the usage so the next threshold check
                            // uses the fresh usage from the re-stream. The
                            // `max` pattern in the usage update would
                            // otherwise carry over the stale over-threshold
                            // value and immediately re-trigger this gate,
                            // re-compacting the just-produced summary.
                            current_request_usage = RequestTokenUsage::default();
                        }
                        Err(e) => {
                            // Non-fatal: the engine refused (e.g. LLM mode's
                            // higher floor). Reset the usage to avoid
                            // re-triggering this gate on the stale value; the
                            // provider's `ContextOverflow` is the real
                            // governor.
                            tracing::warn!(
                                error = %e,
                                "Subagent threshold compaction refused; continuing without compaction"
                            );
                            current_request_usage = RequestTokenUsage::default();
                        }
                    }
                }
            } else {
                let _ = tx
                    .send(AgentEvent::NeedsCompaction {
                        total_tokens: current_request_usage.input_tokens,
                        reason: CompactionReason::Threshold,
                        retry_user_message: Some(
                            "Continue the current task from where you left off.".to_string(),
                        ),
                    })
                    .await;
                return;
            }
        }

        // Stream response with retry on transient errors.
        // Modeled on pi-coding-agent: retry empty responses, network errors, rate limits,
        // and server errors with exponential backoff. Context overflow and billing errors
        // are NOT retried (compaction and user action respectively).
        // History guard: verify this outgoing context's prefix is byte-identical
        // to the previous outgoing context before the provider sees it.
        check_outgoing_history(&history_guard, &context_digests, &current_context);
        let response = loop {
            match stream_response_from_messages(
                &provider,
                &config,
                &current_context,
                &tx,
                &tool_registry,
                cancel_rx.clone(),
            )
            .await
            {
                Ok(resp) => {
                    let has_tool_calls = resp.has_tool_calls();
                    // Reject empty responses — retry if possible.
                    // A response with only reasoning/thinking (no visible content) is valid
                    // and should NOT be treated as empty. The model may think without speaking.
                    tracing::debug!(
                        text_len = resp.text().len(),
                        has_tool_calls = has_tool_calls,
                        has_thinking = resp.has_thinking(),
                        "Received agent response"
                    );
                    if resp.is_empty() {
                        if !retry_or_exhausted(
                            &tx,
                            &cancel_rx,
                            &mut stream_retry_count,
                            max_stream_retries,
                            base_delay_ms,
                            "Provider returned empty response",
                            &current_context,
                        )
                        .await
                        {
                            break AgentResponse {
                                content: Vec::new(),
                                usage: None,
                            };
                        }
                        // Remove the empty response from context before retry
                        if matches!(current_context.last(), Some(AgentMessage::Assistant { .. })) {
                            current_context.pop();
                            context_digests.pop();
                        }
                        continue;
                    }
                    // Runaway thinking guard: a thinking-only response (no text,
                    // no tool calls) whose thinking exceeds the budget is a
                    // degenerate stall — drop it and retry like an empty response.
                    // `max_thinking_tokens: 0` disables the guard; with retry
                    // disabled (`max_stream_retries == 0`) the guard is inert so
                    // a valid reasoning-only response is never turned into a
                    // hard failure.
                    if resp.has_thinking()
                        && !has_tool_calls
                        && resp.text().trim().is_empty()
                        && config.retry.max_thinking_tokens > 0
                        && max_stream_retries > 0
                    {
                        let thinking_text = resp.thinking();
                        let est = TokenEstimator::from_messages(&current_context);
                        // Char-based estimate: `estimate_tokens` divides byte
                        // length, which over-counts multi-byte scripts (CJK) ~3x
                        // and would spuriously drop legitimate thinking. Use the
                        // calibrated ratio directly — no text copy needed.
                        let thinking_tokens = (thinking_text.chars().count() as f64
                            / est.chars_per_token())
                        .ceil() as u32;
                        if thinking_tokens > config.retry.max_thinking_tokens {
                            tracing::warn!(
                                thinking_tokens = thinking_tokens,
                                budget = config.retry.max_thinking_tokens,
                                "Thinking block exceeds budget; dropping and retrying"
                            );
                            if !retry_or_exhausted(
                                &tx,
                                &cancel_rx,
                                &mut stream_retry_count,
                                max_stream_retries,
                                base_delay_ms,
                                &format!(
                                    "Thinking block exceeds budget ({} tokens > {})",
                                    thinking_tokens, config.retry.max_thinking_tokens
                                ),
                                &current_context,
                            )
                            .await
                            {
                                break AgentResponse {
                                    content: Vec::new(),
                                    usage: None,
                                };
                            }
                            // No context pop needed: the streamed response is
                            // never pushed into `current_context` (pushes happen
                            // only after tool execution, as assistant+tool pairs),
                            // so there is nothing to remove before the retry.
                            continue;
                        }
                    }
                    // Success after retries
                    if stream_retry_count > 0 {
                        let _ = tx
                            .send(AgentEvent::RetryEnd {
                                success: true,
                                attempt: stream_retry_count,
                            })
                            .await;
                        stream_retry_count = 0;
                    }
                    break resp;
                }
                Err(e) => {
                    // Check if this was an abort (user cancellation or HTTP abort)
                    if let Some(abort_reason) = e.downcast_ref::<AbortReason>() {
                        match abort_reason {
                            AbortReason::UserCancelled | AbortReason::StreamAborted => {
                                let _ = tx.send(AgentEvent::Done(Err(abort_reason.clone()))).await;
                                return;
                            }
                            _ => {}
                        }
                    }

                    // Context overflow → compaction, not retry
                    if e.downcast_ref::<crate::provider::ProviderError>()
                        .is_some_and(|pe| {
                            matches!(pe, crate::provider::ProviderError::ContextOverflow { .. })
                        })
                    {
                        // Subagents compact in place and retry the same request;
                        // the main agent signals the TUI and returns.
                        if subagent_id.is_some() {
                            if context_too_small_to_compact(&current_context) {
                                // Genuinely out of context and too small to
                                // compact: fail with a clear error.
                                let _ = tx
                                    .send(AgentEvent::Done(Err(AbortReason::Error(
                                        "Subagent context overflowed and is too small to compact"
                                            .to_string(),
                                    ))))
                                    .await;
                                return;
                            }
                            if let Err(err) = compact_in_place(
                                &mut current_context,
                                &mut context_digests,
                                &history_guard,
                                subagent_id.as_deref().expect("checked above"),
                                &active_skills,
                                &compaction_engine,
                                &provider,
                                &config,
                                &cwd,
                                &skills,
                                &tx,
                                &mut hook_registry,
                                &user_message,
                            )
                            .await
                            {
                                let _ = tx
                                    .send(AgentEvent::Done(Err(AbortReason::Error(format!(
                                        "Subagent compaction failed: {err}"
                                    )))))
                                    .await;
                                return;
                            }
                            // Reset the usage so the next threshold check uses
                            // the fresh usage from the re-stream. The failed
                            // overflow request recorded no usage, so
                            // `current_request_usage` is the stale over-threshold
                            // value from a previous request; the `max` pattern in
                            // the usage update would carry it over and immediately
                            // re-trigger the threshold gate, re-compacting the
                            // just-produced summary.
                            current_request_usage = RequestTokenUsage::default();
                            // Re-enter the retry loop: the provider retries the
                            // same request against the compacted context and
                            // refreshes `current_request_usage`. (A fall-through
                            // would hit the `is_retryable` check below, which is
                            // `false` for `ContextOverflow`, and fail the run.)
                            continue;
                        } else {
                            let _ = tx
                                .send(AgentEvent::NeedsCompaction {
                                    total_tokens: current_request_usage.total(),
                                    reason: CompactionReason::Overflow,
                                    retry_user_message: Some(user_message.clone()),
                                })
                                .await;
                            return;
                        }
                    }

                    // Check if error is retryable (network, rate limit, server error, etc.)
                    let is_retryable = e
                        .downcast_ref::<crate::provider::ProviderError>()
                        .is_some_and(super::provider::ProviderError::is_retryable);

                    if is_retryable {
                        // Log context on first retryable error (before any retry)
                        if stream_retry_count == 0 {
                            log_context_before_retry(&current_context);
                        }
                        // Extract retry_after from HTTP errors
                        let retry_after = e
                            .downcast_ref::<crate::provider::ProviderError>()
                            .and_then(|pe| {
                                if let crate::provider::ProviderError::Http {
                                    retry_after, ..
                                } = pe
                                {
                                    *retry_after
                                } else {
                                    None
                                }
                            });

                        let error_msg = e.to_string();
                        if !handle_retry(
                            &tx,
                            &cancel_rx,
                            &mut stream_retry_count,
                            max_stream_retries,
                            base_delay_ms,
                            &error_msg,
                            retry_after,
                        )
                        .await
                        {
                            break AgentResponse {
                                content: Vec::new(),
                                usage: None,
                            };
                        }
                        continue;
                    }

                    // Non-retryable error — fail immediately
                    let _ = tx
                        .send(AgentEvent::Done(Err(AbortReason::Error(format!(
                            "Error: {e} — try sending your message again."
                        )))))
                        .await;
                    break AgentResponse {
                        content: Vec::new(),
                        usage: None,
                    };
                }
            }
        };

        // If the retry loop broke with an empty response, Done(Err) was already
        // sent by handle_retry() or the non-retryable error handler. Do not
        // process further to avoid sending a second Done(Ok) that overwrites it.
        if response.is_empty() {
            break;
        }

        // Image strip (opt-in `strip_images_after_view`): the model has now
        // seen every image in the context (each was in the request it just
        // answered). Swap them for removal notes so the next request is
        // text-only and hits the provider's prefix cache. New images are
        // pushed during tool execution below — after this point — so a
        // blanket strip is safe. The one-time prefix break is deliberate;
        // the history guard's drift warning for the next request is expected.
        if config.provider.strip_images_after_view {
            strip_seen_images(&mut current_context, &mut context_digests, &tx).await;
        }

        // Thinking-loop detection: record this response's thinking block and
        // check for a spiral. Placed *before* tool execution so a tripped
        // detector cuts before the spiral's tool calls are spent. Empty
        // thinking is not recorded (nothing to loop on).
        if let Some(detector) = thinking_detector.as_mut()
            && let Some(report) = detector.record(&response.thinking())
        {
            if subagent_id.is_some() {
                loop_recoveries += 1;
                let max_recoveries = config.loop_detection.max_recoveries;
                if loop_recoveries > max_recoveries {
                    let _ = tx
                        .send(AgentEvent::Done(Err(AbortReason::Error(format!(
                            "thinking loop detected after {max_recoveries} recovery attempts: {}",
                            report.summary()
                        )))))
                        .await;
                    return;
                }
                let removed = apply_self_thinking_loop_recovery(ThinkingRecoveryArgs {
                    context: &mut current_context,
                    digests: &mut context_digests,
                    history_guard: &history_guard,
                    detector,
                    report: &report,
                    thinking_window: config.loop_detection.thinking_window,
                    thinking_similarity: config.loop_detection.thinking_similarity,
                    recovery: loop_recoveries,
                    max_recoveries,
                });
                let mut report = report;
                report.removed = Some(removed);
                let _ = tx.send(AgentEvent::LoopDetected { report }).await;
                // Continue with the recovered context: a fresh request
                // carries the re-orienting prompt.
                continue;
            }
            let _ = tx.send(AgentEvent::LoopDetected { report }).await;
            return;
        }

        // Reasoning-only response: model thought but produced no visible output.
        // Don't save empty assistant message to session (would corrupt context).
        // End the turn normally — reasoning was already displayed to the user.
        if response.text().trim().is_empty()
            && !response.has_tool_calls()
            && response.has_thinking()
        {
            if let Some(usage) = &response.usage {
                let _ = tx.send(AgentEvent::Usage(usage.clone())).await;
            }
            let _ = tx.send(AgentEvent::Done(Ok(()))).await;
            break;
        }

        let has_tool_calls = response.has_tool_calls();

        if let Some(usage) = &response.usage {
            // Accumulate using max() (deduplicates SSE usage events within a request)
            let current = RequestTokenUsage {
                input_tokens: current_request_usage.input_tokens.max(usage.prompt_tokens),
                output_tokens: current_request_usage
                    .output_tokens
                    .max(usage.completion_tokens),
                estimated: false,
            };
            current_request_usage = current;
            let _ = tx.send(AgentEvent::Usage(usage.clone())).await;
        }

        if !has_tool_calls {
            // Final response (content, no tool calls): save to session before ending.
            let _ = tx
                .send(AgentEvent::SaveAssistantMessage {
                    content: response.content.clone(),
                    usage: response.usage.clone(),
                })
                .await;
            let _ = tx.send(AgentEvent::Done(Ok(()))).await;
            break;
        }

        // Execute tool calls. The per-call body lives in
        // `execute_tool_call` (M5); this loop only handles the
        // loop-level outcomes.
        let tool_calls: Vec<crate::session::ToolCall> =
            response.tool_calls().into_iter().cloned().collect();
        let mut tool_ctx = ToolCallCtx {
            tx: &tx,
            config: &config,
            cwd: &cwd,
            rtk_state: &rtk_state,
            tool_registry: &tool_registry,
            hook_registry: &mut hook_registry,
            cancel_rx: &cancel_rx,
            skills: &skills,
            response: &response,
            current_context: &mut current_context,
            context_digests: &mut context_digests,
            active_skills: &mut active_skills,
            first_tool_call: true,
        };
        for tc in &tool_calls {
            match execute_tool_call(&mut tool_ctx, tc).await {
                ToolCallOutcome::Continue | ToolCallOutcome::Blocked => {
                    // Record the call and check for a degenerate loop. On a
                    // hit: the child self-recovers in place (cut + reset +
                    // continue); the parent signals the TUI and stops (the TUI
                    // owns the session store and handles recovery there).
                    if let Some(detector) = loop_detector.as_mut() {
                        detector.record(&tc.name, &tc.arguments);
                        if let Some(report) = detector.detect() {
                            if subagent_id.is_some() {
                                loop_recoveries += 1;
                                let max_recoveries = config.loop_detection.max_recoveries;
                                if loop_recoveries > max_recoveries {
                                    let _ = tx
                                        .send(AgentEvent::Done(Err(AbortReason::Error(format!(
                                            "loop detected after {max_recoveries} recovery attempts: {}",
                                            report.summary()
                                        )))))
                                        .await;
                                    return;
                                }
                                let removed = apply_self_loop_recovery(
                                    &mut current_context,
                                    &mut context_digests,
                                    &history_guard,
                                    detector,
                                    &report,
                                    loop_recoveries,
                                    max_recoveries,
                                );
                                let mut report = report;
                                report.removed = Some(removed);
                                let _ = tx.send(AgentEvent::LoopDetected { report }).await;
                                // Abandon remaining tool calls in this batch;
                                // the outer loop makes a fresh request with the
                                // recovered context.
                                break;
                            }
                            let _ = tx.send(AgentEvent::LoopDetected { report }).await;
                            return;
                        }
                    }
                }
                ToolCallOutcome::Cancelled => return,
            }
        }
    }
}

/// Per-call state for [`execute_tool_call`].
///
/// Bundles the captured state of `run_agent_with_snapshot` that the
/// per-tool-call body needs (M5).
struct ToolCallCtx<'a> {
    tx: &'a mpsc::Sender<AgentEvent>,
    config: &'a Config,
    cwd: &'a Path,
    rtk_state: &'a crate::tools::rtk::RtkState,
    tool_registry: &'a ToolRegistry,
    hook_registry: &'a mut HookRegistry,
    cancel_rx: &'a watch::Receiver<bool>,
    skills: &'a [crate::skills::Skill],
    response: &'a AgentResponse,
    current_context: &'a mut Vec<AgentMessage>,
    context_digests: &'a mut Vec<MessageDigest>,
    /// Skill names activated this run (the subagent's own set). Updated on
    /// `activate_skill` success; used to build the `Session` entry's
    /// `activated_skills` for VCC skill re-injection on in-place compaction.
    active_skills: &'a mut Vec<String>,
    /// `true` before the first tool call of this response, so only the
    /// first call's `SaveAssistantMessage` carries the full content blocks
    /// and usage.
    first_tool_call: bool,
}

/// Outcome of [`execute_tool_call`]: keep the tool-call loop going, or end
/// the turn (user cancellation).
#[derive(Debug)]
enum ToolCallOutcome {
    /// The tool ran; keep looping.
    Continue,
    /// A `PreToolUse` hook blocked the tool; the blocked result was already
    /// saved, keep looping.
    Blocked,
    /// The user cancelled; the turn is already ended.
    Cancelled,
}

/// Execute one tool call: cancellation check, `activate_skill`
/// interception, `PreToolUse` hooks, registry execution, `PostToolUse` hooks,
/// and the canonical save + live-context push.
///
/// Extracted from `run_agent_with_snapshot` (M5): the per-call body is
/// self-contained; only the loop-level outcome is reported back.
async fn execute_tool_call(ctx: &mut ToolCallCtx<'_>, tc: &ToolCall) -> ToolCallOutcome {
    // Check for cancellation before each tool call
    if *ctx.cancel_rx.borrow() {
        let _ = ctx
            .tx
            .send(AgentEvent::Done(Err(AbortReason::UserCancelled)))
            .await;
        return ToolCallOutcome::Cancelled;
    }

    // Handle activate_skill tool calls directly.
    // These are intercepted before normal tool execution.
    // SkillActivation and SaveToolResult are sent to the TUI — no ToolCallStart/ToolCallDone.
    if tc.name == "activate_skill" {
        // Extract skill name from arguments
        let skill_name = tc
            .arguments
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if skill_name.is_empty() {
            // Invalid call — no SkillActivation event (an empty name must not
            // pollute the TUI's active_skills set or the saved session header).
            // Return an error tool result so the model can correct itself.
            let error_result = "Error: skill name is required".to_string();
            push_persisted_context_pair(
                ctx.current_context,
                ctx.context_digests,
                tc,
                &error_result,
            );
            // Persist assistant+tool to session for correct alternation pattern.
            // Without this, the activate_skill tool call becomes orphaned
            // (no matching tool result) when context is rebuilt from JSONL.
            let _ = ctx
                .tx
                .send(AgentEvent::SaveAssistantMessage {
                    content: vec![ContentBlock::ToolCall {
                        tool_call: tc.clone(),
                    }],
                    usage: None,
                })
                .await;
            let _ = ctx
                .tx
                .send(AgentEvent::SaveToolResult {
                    tool_call_id: tc.id.clone(),
                    tool_name: tc.name.clone(),
                    tool_args: tc.arguments.clone(),
                    result: error_result,
                    images: Vec::new(),
                    has_error: true,
                    cancelled: false,
                    rtk_original: None,
                })
                .await;
            return ToolCallOutcome::Continue;
        }
        // Send SkillActivation event to the TUI (only visual feedback)
        let _ = ctx
            .tx
            .send(AgentEvent::SkillActivation {
                skill_name: skill_name.clone(),
            })
            .await;
        // Register the skill's frontmatter hooks into the local registry so
        // they fire for the rest of this turn (activation-scoped).
        if let Some(skill) = ctx.skills.iter().find(|s| s.name == skill_name) {
            crate::hooks::register_skill_hooks(ctx.hook_registry, skill);
            // Record the activation for VCC skill re-injection on in-place
            // compaction (the subagent's own active set). Only confirmed skills
            // (found in the list) are tracked; `format_active_skills` skips the
            // rest, so an unfound name would be a no-op anyway.
            if !ctx.active_skills.contains(&skill_name) {
                ctx.active_skills.push(skill_name.clone());
            }
        }
        // Build tool result: activation confirmation + full SKILL.md content
        let mut result = format!("Skill '{skill_name}' activated.");
        // Read and inject the SKILL.md body (frontmatter stripped, L3)
        if let Some(skill) = ctx.skills.iter().find(|s| s.name == skill_name) {
            match skill.body() {
                Some(body) => {
                    result.push_str(&format!(
                        "\n\n<skill_instructions name=\"{skill_name}\">\n{body}\n</skill_instructions>"
                    ));
                }
                None => {
                    result.push_str(&format!(
                        "\n\n[Error reading skill file '{}': unreadable]",
                        skill.file_path.display()
                    ));
                }
            }
        }
        push_persisted_context_pair(ctx.current_context, ctx.context_digests, tc, &result);
        // Persist assistant+tool to session for correct alternation pattern.
        // Without this, the activate_skill tool call becomes orphaned
        // (no matching tool result) when context is rebuilt from JSONL,
        // corrupting the message alternation pattern for the LLM.
        let _ = ctx
            .tx
            .send(AgentEvent::SaveAssistantMessage {
                content: vec![ContentBlock::ToolCall {
                    tool_call: tc.clone(),
                }],
                usage: None,
            })
            .await;
        let _ = ctx
            .tx
            .send(AgentEvent::SaveToolResult {
                tool_call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                tool_args: tc.arguments.clone(),
                result,
                images: Vec::new(),
                has_error: false,
                cancelled: false,
                rtk_original: None,
            })
            .await;
        return ToolCallOutcome::Continue;
    }

    // Handle plan_* tool calls directly (native planning module, no shell).
    // These are intercepted before normal tool execution, like activate_skill.
    if let Some(result) = crate::planning::handle_plan_tool(&tc.name, ctx.cwd, &tc.arguments) {
        push_persisted_context_pair(ctx.current_context, ctx.context_digests, tc, &result);
        let _ = ctx
            .tx
            .send(AgentEvent::SaveAssistantMessage {
                content: vec![ContentBlock::ToolCall {
                    tool_call: tc.clone(),
                }],
                usage: None,
            })
            .await;
        let _ = ctx
            .tx
            .send(AgentEvent::SaveToolResult {
                tool_call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                tool_args: tc.arguments.clone(),
                result,
                images: Vec::new(),
                has_error: false,
                cancelled: false,
                rtk_original: None,
            })
            .await;
        return ToolCallOutcome::Continue;
    }

    // Handle agent tool calls directly: spawn an isolated subagent, stream
    // it live, and return its outcome as the tool result. Intercepted like
    // `activate_skill` — the registry handler is never executed.
    if tc.name == "agent" {
        return execute_agent_tool(ctx, tc).await;
    }

    // Run PreToolUse hooks: a blocked hook (exit 2) stops the tool; its
    // stderr is injected as the model's feedback. Successful hook stdout is
    // a side effect and never reaches the model.
    let (tool_blocked, blocked_error, _) = crate::hooks::run_tool_hooks(
        ctx.tx,
        ctx.hook_registry,
        crate::hooks::HookEvent::PreToolUse,
        ctx.cwd,
        &tc.name,
        &tc.arguments,
        None,
    )
    .await;

    if tool_blocked {
        // Tool call blocked — send error as tool result
        let _ = ctx
            .tx
            .send(AgentEvent::ToolCallStart {
                tool_call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                tool_args: tc.arguments.clone(),
                cancel_tx: None,
            })
            .await;
        let _ = ctx
            .tx
            .send(AgentEvent::ToolCallDone {
                tool_call_id: tc.id.clone(),
                result: format!("Tool call blocked by hook: {blocked_error}"),
                has_error: true,
                cancelled: false,
                rtk_original: None,
            })
            .await;
        let blocked_result = format!("Tool call blocked by hook: {blocked_error}");
        // Persist assistant message for this tool call to maintain alternation
        // in JSONL (assistant->tool->assistant->tool pattern).
        let _ = ctx
            .tx
            .send(AgentEvent::SaveAssistantMessage {
                content: vec![crate::session::ContentBlock::ToolCall {
                    tool_call: tc.clone(),
                }],
                usage: None,
            })
            .await;
        let _ = ctx
            .tx
            .send(AgentEvent::SaveToolResult {
                tool_call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                tool_args: tc.arguments.clone(),
                result: blocked_result.clone(),
                images: Vec::new(),
                has_error: true,
                cancelled: false,
                rtk_original: None,
            })
            .await;
        // Add to context as a failed tool result
        push_persisted_context_pair(
            ctx.current_context,
            ctx.context_digests,
            tc,
            &blocked_result,
        );
        return ToolCallOutcome::Blocked;
    }

    // Signal TUI: tool call is starting (show pending message)
    let _ = ctx
        .tx
        .send(AgentEvent::ToolCallStart {
            tool_call_id: tc.id.clone(),
            tool_name: tc.name.clone(),
            tool_args: tc.arguments.clone(),
            cancel_tx: None,
        })
        .await;

    // RTK rewrite: intercept bash tool calls
    let rtk_db_dir = ctx.cwd.join(".respondami").join("rtk");
    let (exec_name, exec_args, original_cmd) =
        if tc.name == "bash" && ctx.config.rtk.enabled && ctx.rtk_state.is_available() {
            if let Some(rtk_path) = &ctx.rtk_state.path {
                if let Some(cmd) = tc.arguments.get("command").and_then(|v| v.as_str()) {
                    if let Some(rewritten) = rewrite_command(rtk_path, &rtk_db_dir, cmd).await {
                        let mut new_args = tc.arguments.clone();
                        new_args["command"] = serde_json::Value::String(rewritten.clone());
                        (tc.name.clone(), new_args, Some(cmd.to_string()))
                    } else {
                        (tc.name.clone(), tc.arguments.clone(), None)
                    }
                } else {
                    (tc.name.clone(), tc.arguments.clone(), None)
                }
            } else {
                (tc.name.clone(), tc.arguments.clone(), None)
            }
        } else {
            (tc.name.clone(), tc.arguments.clone(), None)
        };

    // Create output channel for streaming tool output
    let (output_tx, mut output_rx) = tokio::sync::mpsc::channel::<String>(64);
    let main_tx = ctx.tx.clone();

    // Spawn a task to forward output chunks to the main channel
    let mut output_forwarder = tokio::spawn(async move {
        while let Some(chunk) = output_rx.recv().await {
            if !chunk.is_empty() {
                let _ = main_tx.send(AgentEvent::ToolOutput(chunk)).await;
            }
        }
    });

    // Create per-tool-call cancellation guard and bridge the user's
    // cancel signal into it. The watcher task sets the guard as soon
    // as the watch channel flips (Esc/Ctrl+C) or its sender is dropped
    // (TUI shutdown). Tools clean up from their own guard checks — the
    // agent loop never drops the tool future to escape.
    let tool_cancel = CancelGuard::new();
    let mut watcher_rx = ctx.cancel_rx.clone();
    let watcher_guard = tool_cancel.clone();
    let cancel_watcher = tokio::spawn(async move {
        let _ = watcher_rx.wait_for(|v| *v).await;
        watcher_guard.cancel();
    });

    let result = ctx
        .tool_registry
        .execute(
            &exec_name,
            exec_args.clone(),
            ctx.cwd,
            Some(&output_tx),
            &tool_cancel,
        )
        .await;
    cancel_watcher.abort(); // tool returned — no leak
    let has_error = result.is_err();
    // A tool error that coincides with a set guard is a user-initiated
    // cancellation, not a tool failure (distinguishes the TUI display).
    let cancelled = has_error && tool_cancel.is_cancelled();

    // Drop the sender to signal the forwarder to stop
    drop(output_tx);
    // Give forwarder a moment to flush, then abort if needed (L-1): without
    // the abort, a forwarder blocked on backpressure keeps running and can
    // land trailing ToolOutput chunks after ToolCallDone.
    if tokio::time::timeout(std::time::Duration::from_millis(50), &mut output_forwarder)
        .await
        .is_err()
    {
        output_forwarder.abort();
    }

    // When tool has an error, send the error message as the result content.
    // This gives the LLM feedback on why the tool failed (e.g. edit rejection reason).
    // Matches pi-coding-agent behavior: Anthropic SDK sends error message as tool content.
    let (final_result, tool_images) = match result {
        Ok(output) => (output.content, output.images),
        Err(e) => (e.to_string(), Vec::new()),
    };

    // Vision gate: drop image attachments when the model can't see them.
    let (final_result, tool_images) = apply_vision_gate(
        ctx.config.provider.active_vision(),
        final_result,
        tool_images,
    );

    // Run PostToolUse hooks (only for successful tool calls). These are
    // side effects; their stdout never reaches the model. A blocked hook
    // (exit 2) is an objection the model should still hear, so its stderr is
    // appended to the model-bound tool result (the blocked-hook exception).
    let mut blocked_posttool: Vec<String> = Vec::new();
    if !has_error {
        let (_, _, post_results) = crate::hooks::run_tool_hooks(
            ctx.tx,
            ctx.hook_registry,
            crate::hooks::HookEvent::PostToolUse,
            ctx.cwd,
            &tc.name,
            &tc.arguments,
            Some(&serde_json::json!(final_result.clone())),
        )
        .await;
        for (hook_name, hook_result) in post_results {
            if hook_result.blocked() {
                // The tool already ran; a blocked PostToolUse is an
                // objection the model should still hear.
                blocked_posttool.push(hook_result.stderr.clone());
            } else if !hook_result.success() {
                tracing::warn!(
                    hook = %hook_name,
                    exit_code = hook_result.exit_code,
                    stderr = %hook_result.stderr,
                    "PostToolUse hook failed"
                );
            }
        }
    }

    // Model-bound tool result: the clean tool output, plus any blocked
    // `PostToolUse` stderr (the blocked-hook exception). The TUI
    // (`ToolCallDone`) shows the clean `final_result`; the session store and
    // live context both receive `model_result`, so they stay byte-identical.
    let model_result = if blocked_posttool.is_empty() {
        final_result.clone()
    } else {
        let mut r = final_result.clone();
        for reason in &blocked_posttool {
            r.push_str(&format!("\n\n[hook blocked: {reason}]"));
        }
        r
    };

    // Signal TUI: tool call finished (update pending message with result)
    // Note: the tool result sent to TUI does NOT include hook instructions —
    // those are appended to the model-bound result only.
    let _ = ctx
        .tx
        .send(AgentEvent::ToolCallDone {
            tool_call_id: tc.id.clone(),
            result: final_result.clone(),
            has_error,
            cancelled,
            rtk_original: original_cmd.clone(),
        })
        .await;

    // Persist assistant message for this tool call to maintain alternation
    // in JSONL (assistant->tool->assistant->tool pattern).
    // First tool call carries the response's non-tool blocks (thinking,
    // text) plus this tool call; subsequent calls carry just their own.
    // The same blocks are saved to the session and pushed to the live
    // context so the two histories stay byte-identical (vLLM
    // prefix-cache stability).
    let assistant_blocks = canonical_turn_blocks(&ctx.response.content, tc, ctx.first_tool_call);
    let assistant_usage = if ctx.first_tool_call {
        ctx.response.usage.clone()
    } else {
        None
    };
    ctx.first_tool_call = false;
    let _ = ctx
        .tx
        .send(AgentEvent::SaveAssistantMessage {
            content: assistant_blocks.clone(),
            usage: assistant_usage.clone(),
        })
        .await;
    // Send tool result for TUI to save to session
    let _ = ctx
        .tx
        .send(AgentEvent::SaveToolResult {
            tool_call_id: tc.id.clone(),
            tool_name: tc.name.clone(),
            tool_args: tc.arguments.clone(),
            result: model_result.clone(),
            images: tool_images.clone(),
            has_error,
            cancelled,
            rtk_original: original_cmd.clone(),
        })
        .await;

    // Add to context for next iteration — the same blocks and usage as
    // saved above, so live and persisted history never diverge.
    let assistant_msg = AgentMessage::assistant_with_blocks(assistant_blocks, assistant_usage);
    let assistant_digest = message_digest(&assistant_msg);
    let tool_msg = AgentMessage::tool(
        tc.id.clone(),
        tc.name.clone(),
        tc.arguments.clone(),
        model_result,
        tool_images,
    );
    let tool_digest = message_digest(&tool_msg);
    ctx.current_context.push(assistant_msg);
    ctx.context_digests.push(assistant_digest);
    ctx.current_context.push(tool_msg);
    ctx.context_digests.push(tool_digest);

    ToolCallOutcome::Continue
}

/// Strip all images from the live context: the model has seen them all in
/// the request it just answered. Each image is replaced by a removal note in
/// the tool result (via [`strip_images_from_tool`]) and the message's digest
/// is recomputed so the parallel digest list stays in lockstep.
///
/// Emits [`AgentEvent::StripImages`] so the TUI applies the identical
/// transform to the session (JSONL rewrite). No event is emitted when there
/// is nothing to strip.
async fn strip_seen_images(
    context: &mut [AgentMessage],
    digests: &mut [MessageDigest],
    tx: &mpsc::Sender<AgentEvent>,
) {
    let mut stripped_ids: Vec<String> = Vec::new();
    let mut any_stripped = false;
    for (i, msg) in context.iter_mut().enumerate() {
        match msg {
            AgentMessage::Tool {
                images,
                tool_call_id,
                ..
            } if !images.is_empty() => {
                let id = tool_call_id.clone();
                *msg = strip_images_from_tool(msg);
                digests[i] = message_digest(msg);
                stripped_ids.push(id);
                any_stripped = true;
            }
            _ => {}
        }
    }
    if any_stripped {
        let _ = tx
            .send(AgentEvent::StripImages {
                tool_call_ids: stripped_ids,
            })
            .await;
    }
}

/// Execute an `agent` tool call: look up the built-in, spawn the isolated
/// subagent (its events stream live to the TUI wrapped in `Subagent`),
/// block on the outcome, and persist the canonical assistant+tool pair with
/// the outcome as the tool result.
///
/// The parent's cancel channel is untouched: an Esc routed to the active
/// child cancels only the child, and the parent loop continues with the
/// "subagent cancelled" result.
async fn execute_agent_tool(ctx: &mut ToolCallCtx<'_>, tc: &ToolCall) -> ToolCallOutcome {
    execute_agent_tool_inner(ctx, tc, None).await
}

/// `execute_agent_tool` with a provider override for the spawned child
/// (tests inject a mock; production always passes `None`).
#[cfg(test)]
async fn execute_agent_tool_with_provider(
    ctx: &mut ToolCallCtx<'_>,
    tc: &ToolCall,
    child_provider: Option<Provider>,
) -> ToolCallOutcome {
    execute_agent_tool_inner(ctx, tc, child_provider).await
}

async fn execute_agent_tool_inner(
    ctx: &mut ToolCallCtx<'_>,
    tc: &ToolCall,
    child_provider: Option<Provider>,
) -> ToolCallOutcome {
    let agent_name = tc
        .arguments
        .get("agent")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let task = tc
        .arguments
        .get("task")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Invalid call (unknown agent or empty task) — no subagent is spawned;
    // return an error tool result so the model can correct itself.
    let error_result = match find_subagent(&agent_name) {
        None => {
            let valid: Vec<&str> = BUILT_IN_SUBAGENTS.iter().map(|s| s.name).collect();
            format!(
                "Error: unknown agent '{agent_name}'. Valid agents: {}",
                valid.join(", ")
            )
        }
        Some(_) if task.trim().is_empty() => "Error: task is required".to_string(),
        Some(_) => {
            return spawn_and_await_subagent(ctx, tc, agent_name, task, child_provider).await;
        }
    };
    push_persisted_context_pair(ctx.current_context, ctx.context_digests, tc, &error_result);
    let _ = ctx
        .tx
        .send(AgentEvent::SaveAssistantMessage {
            content: vec![ContentBlock::ToolCall {
                tool_call: tc.clone(),
            }],
            usage: None,
        })
        .await;
    let _ = ctx
        .tx
        .send(AgentEvent::SaveToolResult {
            tool_call_id: tc.id.clone(),
            tool_name: tc.name.clone(),
            tool_args: tc.arguments.clone(),
            result: error_result,
            images: Vec::new(),
            has_error: true,
            cancelled: false,
            rtk_original: None,
        })
        .await;
    ToolCallOutcome::Continue
}

/// Spawn the subagent for a valid `agent` call and await its outcome.
async fn spawn_and_await_subagent(
    ctx: &mut ToolCallCtx<'_>,
    tc: &ToolCall,
    agent_name: String,
    task: String,
    child_provider: Option<Provider>,
) -> ToolCallOutcome {
    let subagent = find_subagent(&agent_name).expect("validated above");

    // Spawn the child. Its events stream live to the TUI (wrapped in
    // `Subagent { id, inner }`); the parent blocks on the outcome oneshot.
    let handle = spawn_subagent(
        subagent,
        &task,
        ctx.config.clone(),
        ctx.cwd.to_path_buf(),
        ctx.tool_registry,
        ctx.skills.to_vec(),
        ctx.tx.clone(),
        ctx.rtk_state.clone(),
        tc.id.clone(),
        Some(SUBAGENT_MAX_STEPS),
        child_provider,
    );

    // Signal TUI: tool call is starting (creates the subagent card). The
    // child's cancel channel is carried on the event so the TUI can route
    // Esc to the child (the parent's cancel channel stays untouched).
    let _ = ctx
        .tx
        .send(AgentEvent::ToolCallStart {
            tool_call_id: tc.id.clone(),
            tool_name: tc.name.clone(),
            tool_args: tc.arguments.clone(),
            cancel_tx: Some(handle.cancel.clone()),
        })
        .await;

    let outcome = handle.outcome.await.unwrap_or(SubagentOutcome::Failed {
        error: "Subagent failed: subagent result was dropped".to_string(),
    });
    // The outcome resolves when the forwarder finishes; the joiner task is
    // then complete (or about to be) — await for clean teardown.
    let _ = handle.task.await;

    let (result, has_error, cancelled) = match outcome {
        SubagentOutcome::Completed { text, step_limited } => {
            let base = if text.trim().is_empty() {
                "Subagent returned no output.".to_string()
            } else {
                text
            };
            let result = if step_limited {
                format!(
                    "{base}\n\n[Note: the subagent reached its step limit; this is a partial answer.]"
                )
            } else {
                base
            };
            (result, false, false)
        }
        SubagentOutcome::Cancelled => ("Subagent cancelled by user.".to_string(), false, true),
        SubagentOutcome::Failed { error } => (error, true, false),
    };

    // Signal TUI: tool call finished (finalizes the subagent card). `cancelled`
    // is true only for a user Esc, so the card shows `Cancelled` (not `Done`).
    let _ = ctx
        .tx
        .send(AgentEvent::ToolCallDone {
            tool_call_id: tc.id.clone(),
            result: result.clone(),
            has_error,
            cancelled,
            rtk_original: None,
        })
        .await;

    // Persist assistant+tool for the JSONL alternation pattern. First tool
    // call carries the response's non-tool blocks; the same blocks are
    // pushed to the live context (byte-identical, vLLM prefix stability).
    let assistant_blocks = canonical_turn_blocks(&ctx.response.content, tc, ctx.first_tool_call);
    let assistant_usage = if ctx.first_tool_call {
        ctx.response.usage.clone()
    } else {
        None
    };
    ctx.first_tool_call = false;
    let _ = ctx
        .tx
        .send(AgentEvent::SaveAssistantMessage {
            content: assistant_blocks.clone(),
            usage: assistant_usage.clone(),
        })
        .await;
    let _ = ctx
        .tx
        .send(AgentEvent::SaveToolResult {
            tool_call_id: tc.id.clone(),
            tool_name: tc.name.clone(),
            tool_args: tc.arguments.clone(),
            result: result.clone(),
            images: Vec::new(),
            has_error,
            cancelled,
            rtk_original: None,
        })
        .await;

    let assistant_msg = AgentMessage::assistant_with_blocks(assistant_blocks, assistant_usage);
    let tool_msg = AgentMessage::tool(
        tc.id.clone(),
        tc.name.clone(),
        tc.arguments.clone(),
        result,
        Vec::new(),
    );
    push_context_message(ctx.current_context, ctx.context_digests, assistant_msg);
    push_context_message(ctx.current_context, ctx.context_digests, tool_msg);

    ToolCallOutcome::Continue
}

/// Push the assistant+tool message pair for an already-persisted tool call
/// (`activate_skill`, hook-blocked call) to the live context, keeping the
/// parallel digest list in lockstep.
fn push_persisted_context_pair(
    context: &mut Vec<AgentMessage>,
    digests: &mut Vec<MessageDigest>,
    tc: &ToolCall,
    result: &str,
) {
    let assistant = AgentMessage::assistant_with_blocks(
        vec![ContentBlock::ToolCall {
            tool_call: tc.clone(),
        }],
        None,
    );
    let tool = AgentMessage::tool(
        tc.id.clone(),
        tc.name.clone(),
        tc.arguments.clone(),
        result.to_string(),
        Vec::new(),
    );
    push_context_message(context, digests, assistant);
    push_context_message(context, digests, tool);
}

/// Push a message to the live context and its digest to the parallel digest
/// list, keeping the two in lockstep.
fn push_context_message(
    context: &mut Vec<AgentMessage>,
    digests: &mut Vec<MessageDigest>,
    message: AgentMessage,
) {
    let digest = message_digest(&message);
    digests.push(digest);
    context.push(message);
}

/// Verify the outgoing context prefix against the history guard before each
/// request.
///
/// The guard compares per-message digests with the previous outgoing context
/// and logs a structured warning (never blocking) when the prefix is no
/// longer byte-identical and append-only — the condition under which
/// provider prefix caching (e.g. vLLM) silently stops hitting.
fn check_outgoing_history(
    history_guard: &Mutex<HistoryGuard>,
    digests: &[MessageDigest],
    context: &[AgentMessage],
) {
    let mut guard = history_guard.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(violation) = guard.check_and_update(digests) else {
        return;
    };
    let current_preview = context
        .get(violation.index)
        .map(format_message_preview)
        .unwrap_or_else(|| "  <context ended here>".to_string());
    tracing::warn!(
        index = violation.index,
        violation = %violation,
        current = %current_preview,
        "History prefix drift — provider prefix cache will miss from this point"
    );
}

/// Whether the child's live context is too small for the compaction engine to
/// compact.
///
/// Uses VCC's refusal floor: VCC refuses when the live window has
/// `live_len <= 2`. For the first compaction the live window starts at index 1
/// (after the system message), so the floor is `current_context.len() <= 3`.
/// For a second (or later) compaction the live window starts at index 2 (after
/// the prior `Compaction` entry), so the floor is `current_context.len() <= 4`.
/// LLM mode's floor is higher (`kept >= 4`, requiring `len >= 6`), so a 4- or
/// 5-message context passes this guard and is handed to the engine, where LLM
/// mode refuses. That refusal is non-fatal on the threshold path (the
/// provider's `ContextOverflow` is the real governor) and fatal on the
/// overflow path (genuinely out of context).
#[must_use]
fn context_too_small_to_compact(current_context: &[AgentMessage]) -> bool {
    // A prior in-place compaction's summary is the second message (index 1);
    // its presence shifts the live-window start by one, raising the floor.
    let prior_summary = matches!(
        current_context.get(1),
        Some(AgentMessage::User { content })
            if content.starts_with("[Previous conversation summary]\n")
    );
    if prior_summary {
        current_context.len() <= 4
    } else {
        current_context.len() <= 3
    }
}

/// Compact the subagent's own in-memory context in place and continue.
///
/// The child is a background task, so the compaction runs inline (awaited,
/// not spawn-and-poll) without blocking the TUI event loop. Steps:
/// 1. Run the child's own `PreCompact` hooks (its `hook_registry`); a blocked
///    hook (exit 2) fails the run.
/// 2. Build the entries for the engine: a synthetic `Session` header (carrying
///    the child's active skills for VCC re-injection) followed by the context
///    messages *excluding the system message* (both `build_context_from_entries`
///    and VCC skip it; including it would leave a system-only prefix that
///    produces no summary). So `entries[k] == current_context[k]` for `k >= 1`.
/// 3. Compute the plan (VCC is deterministic and LLM-free; the LLM mode makes
///    one provider call).
/// 4. Append the hook stdout to the summary.
/// 5. Replace the in-memory context with `[system, summary-as-user, kept_tail]`
///    and reset the digests + history guard (the prefix changed).
/// 6. Send `CompactionApplied` so the TUI mirrors the result into the
///    subagent's grouped entries (the cut is group-relative).
///
/// # Errors
///
/// Returns an error when a `PreCompact` hook blocks, or the strategy fails to
/// compute a plan. The caller fails the run. Callers pre-check with
/// [`context_too_small_to_compact`] so the engine's "too few messages"
/// refusal is not the failure mode.
#[expect(
    clippy::too_many_arguments,
    reason = "takes the full compaction context; a struct would hide the data flow"
)]
async fn compact_in_place(
    current_context: &mut Vec<AgentMessage>,
    context_digests: &mut Vec<MessageDigest>,
    history_guard: &Arc<Mutex<HistoryGuard>>,
    subagent_id: &str,
    active_skills: &[String],
    compaction_engine: &CompactionEngine,
    provider: &Provider,
    config: &Config,
    cwd: &Path,
    skills: &[Skill],
    tx: &mpsc::Sender<AgentEvent>,
    hook_registry: &mut HookRegistry,
    user_message: &str,
) -> anyhow::Result<()> {
    // 1. The child's own PreCompact hooks (the skills it activated). A blocked
    //    hook stops the run with its stderr (same contract as the main agent).
    let (blocked, blocked_error, outputs) =
        crate::hooks::run_precompact_hooks(tx, hook_registry, cwd, Some(user_message.to_string()))
            .await;
    if blocked {
        return Err(anyhow::anyhow!(
            "PreCompact hook blocked compaction: {blocked_error}"
        ));
    }

    // 2. Entries for the engine. The synthetic Session header carries the
    //    child's active skills (VCC reads `activated_skills` from it); the
    //    other header fields are dummies the engine ignores. The system message
    //    is excluded (see the fn doc), so entries[k] == current_context[k].
    //
    //    If the context contains a prior `[Previous conversation summary]`
    //    user message (from an earlier in-place compaction), replace it with a
    //    `SessionEntry::Compaction` entry. This lets VCC's `find_live_start`
    //    anchor the live window after the summary and its `previous_summary`
    //    lookup + `merge_previous` fold the old summary into the new one
    //    instead of including it verbatim as conversation content (which
    //    bloats the summary and causes the subagent to re-do work).
    let mut entries: Vec<SessionEntry> = Vec::with_capacity(current_context.len());
    entries.push(SessionEntry::Session {
        version: 1,
        id: subagent_id.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        cwd: cwd.display().to_string(),
        model: String::new(),
        context_window: 0,
        activated_skills: active_skills.to_vec(),
    });
    // Whether a prior in-place compaction's summary is present in the context.
    // Used to derive the group-mirror offset (M-1): before the first
    // compaction the group excludes the system + task-user messages
    // (group[i] == current_context[i + 2]); after it, the summary-user message
    // (current_context[1]) maps to the group's tagged Compaction entry
    // (group[0]), so the offset is 1.
    let mut prior_summary = false;
    for msg in current_context.iter().skip(1) {
        if let AgentMessage::User { content } = msg
            && let Some(prev_summary) = content.strip_prefix("[Previous conversation summary]\n")
        {
            // Prior in-place compaction: emit a Compaction entry so VCC
            // merges the old summary into the new one (not verbatim).
            prior_summary = true;
            entries.push(SessionEntry::Compaction {
                id: format!("{subagent_id}-compaction"),
                parent_id: None,
                subagent_id: None,
                timestamp: chrono::Utc::now().to_rfc3339(),
                summary: prev_summary.to_string(),
                first_kept_entry_id: String::new(),
                tokens_before: 0,
                messages_removed: 0,
                tokens_saved: 0,
            });
        } else {
            // Use `new_message` (subagent_id: None) so the engine's
            // `build_context_from_entries`/`TokenEstimator::from_entries` do
            // NOT skip these entries (they skip subagent-tagged entries). The
            // tag is only for the persisted mirror, not for the in-memory
            // computation — with it, `plan.tokens_before` would be 0 and VCC's
            // token-based tail-budget/smart-keep would be silently disabled.
            entries.push(SessionEntry::new_message(None, msg.clone()));
        }
    }

    // 3. Compute the plan (inline; the child is a background task).
    let plan = compaction_engine
        .compute_compaction(
            provider.clone(),
            config.clone(),
            entries,
            cwd.to_path_buf(),
            skills.to_vec(),
            None,
        )
        .await?;

    // 4. Append the PreCompact hook stdout to the summary (the model context
    //    injection; the TUI stays clean). `format_hook_context` is empty when
    //    no hook produced stdout.
    let hook_context = crate::hooks::format_hook_context(&outputs);
    let summary = if hook_context.is_empty() {
        plan.summary
    } else {
        format!("{}\n\n{hook_context}", plan.summary)
    };

    // 5. Replace the in-memory context. The kept tail starts at
    //    current_context[cut_index] (entries[k] == current_context[k]). The
    //    summary-as-user message matches `build_context_from_entries` so the
    //    in-memory context and the persisted mirror agree on the summary form.
    let kept_tail: Vec<AgentMessage> = current_context[plan.cut_index..].to_vec();
    let mut new_context = Vec::with_capacity(kept_tail.len() + 2);
    if let Some(AgentMessage::System { content }) = current_context.first() {
        new_context.push(AgentMessage::System {
            content: content.clone(),
        });
    }
    new_context.push(AgentMessage::user(format!(
        "[Previous conversation summary]\n{summary}"
    )));
    new_context.extend(kept_tail);
    *current_context = new_context;

    // Rebuild the digests and reset the guard (the outgoing prefix changed).
    *context_digests = current_context.iter().map(message_digest).collect();
    history_guard
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .reset();

    // 6. Mirror into the subagent's grouped entries. The group excludes the
    //    system message; before the first compaction it also excludes the
    //    task-user message (group[i] == current_context[i + 2]), but after a
    //    prior compaction the summary-user message (current_context[1]) maps
    //    to the group's tagged Compaction entry (group[0]), so the offset is
    //    1 (M-1). Derive the offset from `prior_summary`.
    let offset = if prior_summary { 1 } else { 2 };
    let group_cut = plan.cut_index.saturating_sub(offset);
    let _ = tx
        .send(AgentEvent::CompactionApplied {
            summary,
            cut_index: group_cut,
            tokens_before: plan.tokens_before,
        })
        .await;

    Ok(())
}

/// Apply in-place loop recovery for a subagent.
///
/// Cuts the looped portion of the context, resets the history guard and
/// loop detector, and appends a re-orienting recovery prompt. Returns the
/// number of messages removed (0 when no cut was possible).
///
/// Mirrors [`compact_in_place`] in structure (truncate + reset + append +
/// continue) but without the compaction engine or hooks — the cut is purely
/// algorithmic.
fn apply_self_loop_recovery(
    current_context: &mut Vec<AgentMessage>,
    context_digests: &mut Vec<MessageDigest>,
    history_guard: &Arc<Mutex<HistoryGuard>>,
    loop_detector: &mut LoopDetector,
    report: &LoopReport,
    recovery: u32,
    max_recoveries: u32,
) -> u32 {
    let cut_index =
        find_context_loop_cut_index(current_context, &report.tool_name, &report.canonical_args);

    let removed = if let Some(idx) = cut_index {
        let removed = (current_context.len() - idx) as u32;
        current_context.truncate(idx);
        context_digests.truncate(idx);
        removed
    } else {
        tracing::warn!(
            "subagent loop recovery: no matching tool call found in context (loop predates window)"
        );
        0
    };

    // Reset the guard baseline (the outgoing prefix changed) and the detector
    // window (evidence is gone; prevent immediate re-trip).
    history_guard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reset();
    loop_detector.reset();

    // Append the re-orienting recovery prompt.
    let prompt = loop_recovery_prompt(
        &report.tool_name,
        &report.args_preview,
        report.count,
        recovery,
        max_recoveries,
    );
    let user_msg = AgentMessage::user(prompt);
    context_digests.push(message_digest(&user_msg));
    current_context.push(user_msg);

    removed
}

/// Everything `apply_self_thinking_loop_recovery` needs to cut + re-orient.
struct ThinkingRecoveryArgs<'a> {
    context: &'a mut Vec<AgentMessage>,
    digests: &'a mut Vec<MessageDigest>,
    history_guard: &'a Arc<Mutex<HistoryGuard>>,
    detector: &'a mut ThinkingLoopDetector,
    report: &'a LoopReport,
    thinking_window: usize,
    thinking_similarity: f64,
    recovery: u32,
    max_recoveries: u32,
}

/// Subagent in-place recovery for a *thinking* loop: cut the in-memory
/// context at the first assistant message whose thinking block is ≥ the
/// configured similarity to the repeated thought, reset the guard +
/// detector, and append the re-orienting prompt.
///
/// Mirrors [`apply_self_loop_recovery`] (the tool-call variant); the only
/// differences are the cut anchor (fuzzy thinking match instead of exact
/// tool-call match) and the prompt wording.
fn apply_self_thinking_loop_recovery(args: ThinkingRecoveryArgs<'_>) -> u32 {
    let cut_index = find_context_thinking_cut_index(
        args.context,
        &args.report.canonical_args,
        args.thinking_window,
        args.thinking_similarity,
    );

    // M-3: the fuzzy anchor can land mid-pair — if the message just before
    // the cut is a tool *result*, its assistant tool call (which precedes it)
    // would be orphaned in the live context. Extend the cut backward over
    // tool results AND their assistant tool-call message so `assistant →
    // tool` alternation is preserved.
    let cut_index = cut_index.map(|idx| {
        let mut start = idx;
        while start > 0 && matches!(&args.context[start - 1], AgentMessage::Tool { .. }) {
            start -= 1;
        }
        // If the message before the (now tool-free) tail is an assistant
        // carrying tool calls, cut it too — its results are gone.
        if start > 0
            && matches!(
                &args.context[start - 1],
                AgentMessage::Assistant { content, .. }
                    if content.iter().any(|b| matches!(b, ContentBlock::ToolCall { .. }))
            )
        {
            start -= 1;
        }
        start
    });

    let removed = if let Some(idx) = cut_index {
        let removed = (args.context.len() - idx) as u32;
        args.context.truncate(idx);
        args.digests.truncate(idx);
        removed
    } else {
        tracing::warn!(
            "subagent thinking-loop recovery: no matching thinking block found in context (loop predates window)"
        );
        0
    };

    args.history_guard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reset();
    args.detector.reset();

    let prompt = thinking_loop_recovery_prompt(
        &args.report.args_preview,
        args.report.count,
        args.recovery,
        args.max_recoveries,
    );
    let user_msg = AgentMessage::user(prompt);
    args.digests.push(message_digest(&user_msg));
    args.context.push(user_msg);

    removed
}

/// Find the cut index within the child's in-memory context for a *thinking*
/// loop recovery.
///
/// Scans for the first assistant message (floor: index 2 — system=0,
/// user=1) carrying a thinking block ≥ `similarity` Jaccard-similar to the
/// repeated thought. The scan is bounded by an *evidence horizon* — the
/// `window_size`-th newest thinking-bearing assistant message — so a
/// legitimate older occurrence cannot anchor the cut and delete intervening
/// work (review M-2, mirroring the session locator's bound). Returns `None`
/// when no matching block exists inside the horizon (loop predates the
/// detector window).
#[must_use]
pub(crate) fn find_context_thinking_cut_index(
    context: &[AgentMessage],
    repeated_thought: &str,
    window_size: usize,
    similarity: f64,
) -> Option<usize> {
    // Evidence horizon: the index of the (`window_size` - 1)-th newest
    // thinking-bearing assistant message. The detector records the tripping
    // response's thinking *before* that response is pushed into the live
    // context, so only `window_size - 1` of the thoughts in its window are
    // present — the horizon must match that count (review M-1/pass-2).
    let horizon = context
        .iter()
        .enumerate()
        .rev()
        .filter(|(i, msg)| {
            *i >= 2
                && matches!(
                    msg,
                    AgentMessage::Assistant { content, .. }
                        if content.iter().any(|b| matches!(b, ContentBlock::Thinking { .. }))
                )
        })
        .nth(window_size.saturating_sub(2))
        .map_or(2, |(i, _)| i)
        .max(2);

    let target = tokenize_thinking(repeated_thought);
    for (i, msg) in context.iter().enumerate().skip(horizon) {
        if let AgentMessage::Assistant { content, .. } = msg
            && content.iter().any(|block| {
                if let ContentBlock::Thinking { thinking } = block {
                    let tokens = tokenize_thinking(thinking);
                    jaccard_similarity(&tokens, &target) >= similarity
                } else {
                    false
                }
            })
        {
            return Some(i);
        }
    }
    None
}

/// Canonical assistant content blocks for one tool call of a multi-tool response.
///
/// First tool call: the response's non-tool blocks (thinking, text — in
/// stream order) plus this tool call. Later tool calls: just this tool call.
///
/// The same blocks are sent to the session (`SaveAssistantMessage`) and
/// pushed to the live context, so the two representations stay byte-identical
/// across turns. Without this, the live and persisted histories diverge at
/// every multi-tool-call position and provider prefix caching breaks. The
/// per-tool-call split (assistant→tool→assistant→tool) is preserved for the
/// JSONL alternation requirement.
///
/// The thinking (reasoning) blocks are intentionally kept: they are reserialized
/// on every subsequent request. This grows within-turn token usage but keeps
/// the history byte-stable — the deliberate trade documented in the
/// cache-stable history design (see `docs/plans/2026-09-12-cache-stable-history-design.md`).
#[must_use]
fn canonical_turn_blocks(
    content: &[ContentBlock],
    tool_call: &ToolCall,
    first: bool,
) -> Vec<ContentBlock> {
    let mut blocks: Vec<ContentBlock> = if first {
        content
            .iter()
            .filter(|block| !matches!(block, ContentBlock::ToolCall { .. }))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    blocks.push(ContentBlock::ToolCall {
        tool_call: tool_call.clone(),
    });
    blocks
}

/// Vision gate: when the model doesn't support vision, replace image
/// attachments with a text note so the model is never sent images it can't
/// see. Gated here (not in the read tool) so the tool stays config-agnostic.
/// The note replaces the content so the model knows the read succeeded but the
/// image was dropped. When vision is enabled or there are no images, the pair
/// is returned unchanged.
pub(crate) fn apply_vision_gate(
    vision: bool,
    content: String,
    images: Vec<crate::image::ImageContent>,
) -> (String, Vec<crate::image::ImageContent>) {
    if !vision && !images.is_empty() {
        (
            format!(
                "[Vision disabled: read {} image(s) but the model cannot see them. \
                 Set `provider.vision: true` in config to enable image support.]",
                images.len()
            ),
            Vec::new(),
        )
    } else {
        (content, images)
    }
}

/// Build the removal note left in a tool result after its image is stripped
/// from the context (`strip_images_after_view` workaround).
///
/// Pure and deterministic: the same inputs always produce the same bytes, so
/// the agent loop and the TUI (session rewrite) can never diverge.
#[must_use]
pub(crate) fn image_removal_note(path: &str, width: u32, height: u32) -> String {
    format!("[image removed: {path} ({width}x{height}). Re-read to view again.]")
}

/// The stripped form of a tool message that carries images: `images` cleared
/// and one removal note per image appended to `result`.
///
/// Non-tool messages and tool messages without images are returned unchanged
/// (cloned). The `path` for each note comes from the tool call's `path`
/// argument; dimensions come from the [`crate::image::ImageContent`].
#[must_use]
pub(crate) fn strip_images_from_tool(msg: &AgentMessage) -> AgentMessage {
    let AgentMessage::Tool {
        tool_call_id,
        tool_name,
        tool_arguments,
        result,
        images,
        has_error,
        cancelled,
        rtk_original,
    } = msg
    else {
        return msg.clone();
    };
    if images.is_empty() {
        return msg.clone();
    }
    let mut new_result = result.clone();
    for img in images {
        let path = tool_arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        new_result.push_str(&format!(
            "\n{}",
            image_removal_note(path, img.width, img.height)
        ));
    }
    AgentMessage::Tool {
        tool_call_id: tool_call_id.clone(),
        tool_name: tool_name.clone(),
        tool_arguments: tool_arguments.clone(),
        result: new_result,
        images: Vec::new(),
        has_error: *has_error,
        cancelled: *cancelled,
        rtk_original: rtk_original.clone(),
    }
}

/// Log the last 3 context messages before a retry attempt.
///
/// Fires once per empty-response event (when `stream_retry_count` == 0),
/// enabling users to spot corrupted tool results at INFO log level.
fn log_context_before_retry(context: &[AgentMessage]) {
    let total = context.len();
    let tail: Vec<&AgentMessage> = context.iter().rev().take(3).collect();
    let lines: Vec<String> = tail.into_iter().rev().map(format_message_preview).collect();
    tracing::info!(
        messages = total,
        preview = %lines.join("\n"),
        "Context before retry"
    );
}

/// Format a single `AgentMessage` as a one-line preview for diagnostics logging.
fn format_message_preview(msg: &AgentMessage) -> String {
    match msg {
        AgentMessage::System { content } => {
            let preview = truncate_content(content, 500);
            format!("  [system] — {preview}")
        }
        AgentMessage::User { content, .. } => {
            let preview = truncate_content(content, 500);
            format!("  [user] — {preview}")
        }
        AgentMessage::Assistant {
            content: blocks, ..
        } => {
            let tool_names: Vec<&str> = blocks
                .iter()
                .filter_map(|b| {
                    if let crate::session::ContentBlock::ToolCall { tool_call } = b {
                        Some(tool_call.name.as_str())
                    } else {
                        None
                    }
                })
                .collect();
            let prefix = if tool_names.is_empty() {
                "[assistant]".to_string()
            } else {
                format!("[assistant: {}]", tool_names.join(", "))
            };
            let text_preview = truncate_content(&msg.text(), 500);
            format!("  {prefix} — {text_preview}")
        }
        AgentMessage::Tool {
            tool_name, result, ..
        } => {
            let preview = truncate_content(result, 500);
            format!("  [tool: {tool_name}] — {preview}")
        }
    }
}

/// Truncate content to max chars, escape newlines, append "…" if truncated.
fn truncate_content(content: &str, max_chars: usize) -> String {
    let escaped = content.replace("\r\n", "\\n").replace('\n', "\\n");
    if escaped.chars().count() <= max_chars {
        escaped
    } else {
        let truncated: String = escaped.chars().take(max_chars).collect();
        format!("{truncated}…")
    }
}

/// Retry with first-attempt context logging, for local drop-and-retry triggers
/// (empty response, runaway-thinking guard).
///
/// Returns `true` if the caller should retry (continue the loop).
/// Returns `false` if retries are exhausted or cancelled (caller should break).
///
/// Logs the context before the first retry only, matching the diagnostic
/// behavior of the retryable-error branch. The context-pop decision (if any)
/// stays at the call site — the two triggers differ in whether the dropped
/// response was pushed into context.
async fn retry_or_exhausted(
    tx: &mpsc::Sender<AgentEvent>,
    cancel_rx: &watch::Receiver<bool>,
    retry_count: &mut u32,
    max_retries: u32,
    base_delay_ms: u64,
    error_msg: &str,
    context: &[AgentMessage],
) -> bool {
    if *retry_count == 0 {
        log_context_before_retry(context);
    }
    handle_retry(
        tx,
        cancel_rx,
        retry_count,
        max_retries,
        base_delay_ms,
        error_msg,
        None,
    )
    .await
}

/// Handle a retry attempt with exponential backoff.
///
/// Returns `true` if the caller should retry (continue the loop).
/// Returns `false` if retries are exhausted (caller should break/fail).
///
/// Modeled on pi-coding-agent's `_prepareRetry`:
/// - Increments retry counter
/// - Emits `RetryStart` event with delay info
/// - Sleeps with exponential backoff (abortable via `cancel_rx`)
/// - Emits `RetryEnd` on exhaustion
///
/// When `retry_after` is `Some`, uses the server-provided delay instead of
/// exponential backoff (matches fantasy's Retry-After header support).
async fn handle_retry(
    tx: &mpsc::Sender<AgentEvent>,
    cancel_rx: &watch::Receiver<bool>,
    retry_count: &mut u32,
    max_retries: u32,
    base_delay_ms: u64,
    error_msg: &str,
    retry_after: Option<std::time::Duration>,
) -> bool {
    *retry_count += 1;
    if *retry_count > max_retries {
        // Exhausted — emit final failure event
        let _ = tx
            .send(AgentEvent::RetryEnd {
                success: false,
                attempt: *retry_count - 1,
            })
            .await;
        let _ = tx
            .send(AgentEvent::Done(Err(AbortReason::RetriesExhausted(
                format!(
                    "Provider error after {} retries: {}",
                    // Retries actually performed: the counter is incremented before
                    // the exhaustion check, so it is one higher than the real count.
                    *retry_count - 1,
                    error_msg
                ),
            ))))
            .await;
        return false;
    }

    // Compute delay: use Retry-After header if present, otherwise exponential backoff with jitter.
    let delay = if let Some(d) = retry_after {
        d
    } else {
        // Clamp the shift to 32: `1u64 << n` panics in debug for n >= 64, and a
        // misconfigured max_retries must not crash the agent loop. The delay is
        // already impractically large well before the clamp kicks in.
        let shift = (*retry_count - 1).min(32);
        let base = base_delay_ms * (1u64 << shift);
        // Add ±25% random jitter to prevent thundering herd
        let jitter = 0.75 + fastrand::f64() * 0.5; // 0.75..1.25
        std::time::Duration::from_millis((base as f64 * jitter) as u64)
    };

    let delay_ms = delay.as_millis() as u64;
    let _ = tx
        .send(AgentEvent::RetryStart {
            attempt: *retry_count,
            max_attempts: max_retries + 1,
            delay_ms,
            error: error_msg.to_string(),
        })
        .await;
    // M-4: the sleep is abortable — Esc during a long backoff (e.g. a 60 s
    // Retry-After) ends the turn immediately instead of after the delay.
    // M-1 (review pass 5): `wait_for(|v| *v)` instead of `changed()` — a
    // cancel that landed BEFORE the backoff started (Esc while the failing
    // request was in flight) resolves immediately instead of being missed.
    // A dropped sender (RecvError) is treated as "not cancelled".
    let mut cancel_watch = cancel_rx.clone();
    let cancelled_during_sleep = tokio::select! {
        () = tokio::time::sleep(delay) => false,
        res = cancel_watch.wait_for(|v| *v) => res.is_ok(),
    };
    if cancelled_during_sleep {
        let _ = tx
            .send(AgentEvent::Done(Err(AbortReason::UserCancelled)))
            .await;
        return false;
    }
    // Belt-and-braces: cancellation may have landed while the sleep was
    // completing (select! picks the sleep arm on simultaneous readiness).
    if *cancel_rx.borrow() {
        let _ = tx
            .send(AgentEvent::Done(Err(AbortReason::UserCancelled)))
            .await;
        // Return false to break out, but cancellation already sent Done(Err)
        return false;
    }
    true
}
