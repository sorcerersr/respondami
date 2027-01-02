//! `SessionDisplayAdapter` — maps `SessionEntry` → `ChatMessage`.
//!
//! Single source of truth for session-to-display mapping.
//! Used by `session_select.rs` and any other code that needs to rebuild
//! the chat display from session data.

use crate::session::{AgentMessage, DisplayKind, SessionEntry};
use crate::tui::hook_display::HookDisplay;
use crate::tui::messages::tool_call::{SubagentStatus, SubagentToolCall, build_tool_call_variant};
use crate::tui::messages::{
    AssistantMessage, ChatMessage, CompactionMessage, HookMessage, SkillActivationMessage,
    ToolCallMessage, UserMessage,
};

/// Marker prefix for the step-limit note the child agent loop appends when
/// its step budget is exhausted. Its presence in a subagent transcript's
/// final assistant text marks the card as step-limited. Shared with the
/// emitter in `crate::agent` (L-1) so the two can't drift.
const STEP_LIMIT_MARKER: &str = crate::agent::STEP_LIMIT_MARKER;

/// Tool names intercepted by the agent loop, which persist only
/// `SaveAssistantMessage`/`SaveToolResult` and never emit `ToolCallStart`/
/// `ToolCallDone`: live, they show no card (except `activate_skill`, whose
/// banner comes from a `Display` entry), so resume must not invent one.
const NO_CARD_TOOL_NAMES: &[&str] = &[
    "plan_init",
    "plan_resolve",
    "plan_check",
    "plan_attest",
    "plan_set_active",
    "activate_skill",
];

/// Adapter that converts session entries into display-ready chat messages.
#[derive(Debug)]
pub struct SessionDisplayAdapter {
    /// Whether tool output is expanded by default.
    tool_output_expanded: bool,
    /// Hook-box display mode: `Hidden` skips persisted hook boxes on replay
    /// (L-2: the resumed view must match the live view's setting).
    hook_display: HookDisplay,
}

impl SessionDisplayAdapter {
    /// Create a new adapter (hook boxes shown — the default mode).
    #[must_use]
    pub fn new(tool_output_expanded: bool) -> Self {
        Self {
            tool_output_expanded,
            hook_display: HookDisplay::default(),
        }
    }

    /// Set the hook-box display mode (L-2).
    #[must_use]
    pub fn with_hook_display(mut self, hook_display: HookDisplay) -> Self {
        self.hook_display = hook_display;
        self
    }

    /// Build a list of `ChatMessage` from session entries.
    ///
    /// Skips system messages (they are injected by the agent loop).
    /// Skips empty assistant messages.
    /// Subagent entries (tagged with `subagent_id`) are grouped into a single
    /// collapsed `SubagentToolCall` card (the transcript is not shown on
    /// reload; the card shows the final result and status). The parent
    /// `agent` Tool entry whose `tool_call_id` matches a subagent block is
    /// skipped — the subagent card represents it.
    #[must_use]
    pub fn build_messages(&self, entries: &[SessionEntry]) -> Vec<ChatMessage> {
        // Pre-scan: the set of subagent ids that have a transcript block.
        // A parent `agent` Tool entry whose id is in this set is skipped (the
        // subagent card represents it); an `agent` call that never spawned a
        // child has no tagged entries and rebuilds as a Subagent card from
        // the parent entry alone.
        let subagent_ids: Vec<String> = entries
            .iter()
            .filter_map(|e| {
                if let SessionEntry::Message {
                    subagent_id: Some(id),
                    ..
                } = e
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        let mut messages = Vec::new();
        let mut i = 0;

        while i < entries.len() {
            let entry = &entries[i];

            // Group subagent entries into a single card.
            if let SessionEntry::Message {
                subagent_id: Some(id),
                ..
            } = entry
            {
                let (card, next_i) = self.build_subagent_card(entries, i, id);
                messages.push(card);
                i = next_i;
                continue;
            }

            // Display-only entries: hook boxes and skill-activation banners.
            if let SessionEntry::Display { kind, .. } = entry {
                match kind {
                    DisplayKind::Hook {
                        event,
                        hook_name,
                        success,
                        stdout,
                        stderr,
                        tool_name,
                    } => {
                        // L-2: respect the hook-display setting — a Hidden
                        // mode skips hook boxes on replay, matching the live
                        // view.
                        if self.hook_display != HookDisplay::Hidden {
                            messages.push(ChatMessage::Hook(HookMessage {
                                event: *event,
                                hook_name: hook_name.clone(),
                                success: *success,
                                stdout: stdout.clone(),
                                stderr: stderr.clone(),
                                tool_name: tool_name.clone(),
                            }));
                        }
                    }
                    DisplayKind::SkillActivation { skill_name } => {
                        messages.push(ChatMessage::SkillActivation(SkillActivationMessage {
                            skill_name: skill_name.clone(),
                        }));
                    }
                }
                i += 1;
                continue;
            }

            // Compaction entries: notification message (main-conversation only;
            // subagent compactions are part of the collapsed card). The
            // savings number is the persisted `tokens_saved` (M-1), not the
            // raw pre-compaction count.
            if let SessionEntry::Compaction {
                tokens_saved,
                messages_removed,
                subagent_id: None,
                ..
            } = entry
            {
                messages.push(ChatMessage::Compaction(CompactionMessage {
                    tokens_saved: *tokens_saved,
                    message_count: *messages_removed,
                }));
                i += 1;
                continue;
            }

            if let SessionEntry::Message { message, .. } = entry {
                match message {
                    AgentMessage::User {
                        content, reprompt, ..
                    } => {
                        // Re-prompts (compaction continuation, Stop-hook and
                        // loop-recovery restarts) are behind-the-scenes: the
                        // live view never showed a bubble for them, so resume
                        // hides them too. They stay in history and context.
                        if !reprompt {
                            messages.push(ChatMessage::User(UserMessage {
                                content: content.clone(),
                            }));
                        }
                    }
                    AgentMessage::Assistant {
                        content: blocks, ..
                    } => {
                        use crate::session::ContentBlock;
                        // Decompose content blocks into visual entries.
                        // Thinking blocks become ThinkingMessage, text blocks become AssistantMessage,
                        // tool call blocks are handled separately (they appear as Tool entries in JSONL).
                        for block in blocks {
                            match block {
                                ContentBlock::Thinking { thinking } => {
                                    if !thinking.is_empty() {
                                        messages.push(ChatMessage::Thinking(
                                            crate::tui::messages::ThinkingMessage {
                                                reasoning: thinking.clone(),
                                            },
                                        ));
                                    }
                                }
                                ContentBlock::Text { text } => {
                                    if !text.is_empty() {
                                        messages.push(ChatMessage::Assistant(AssistantMessage {
                                            content: text.clone(),
                                        }));
                                    }
                                }
                                ContentBlock::ToolCall { .. } => {
                                    // Tool calls are stored as separate Tool entries in JSONL,
                                    // not embedded in the assistant message.
                                }
                            }
                        }
                    }
                    AgentMessage::Tool {
                        tool_call_id,
                        tool_name,
                        tool_arguments,
                        result,
                        has_error,
                        cancelled,
                        rtk_original,
                        ..
                    } => {
                        // Intercepted calls are persisted for alternation
                        // only — the live view never showed a card for them.
                        if NO_CARD_TOOL_NAMES.contains(&tool_name.as_str()) {
                            i += 1;
                            continue;
                        }
                        // An `agent` call that never spawned a child has no
                        // tagged entries; build its card from the parent
                        // entry alone instead of the generic fallback.
                        if tool_name == "agent" {
                            if subagent_ids.iter().any(|id| id == tool_call_id) {
                                // The subagent card represents this call —
                                // skip the duplicate generic tool card (R-1).
                                i += 1;
                                continue;
                            }
                            // An `agent` call that never spawned a child
                            // has no tagged entries; build its card from
                            // the parent entry alone.
                            messages.push(build_unspawned_agent_card(
                                tool_arguments,
                                result,
                                *has_error,
                                *cancelled,
                                tool_call_id,
                                session_context_window(entries),
                            ));
                            i += 1;
                            continue;
                        }
                        let variant = build_tool_call_variant(
                            tool_name,
                            result,
                            *has_error,
                            *cancelled,
                            Some(tool_arguments.clone()),
                            rtk_original.clone(),
                            self.tool_output_expanded,
                        );
                        messages.push(ChatMessage::ToolCall(ToolCallMessage { variant }));
                    }
                    AgentMessage::System { .. } => {
                        // System messages are skipped — they are injected by the agent loop
                    }
                }
            }

            i += 1;
        }

        messages
    }

    /// Build a collapsed subagent card from a contiguous block of subagent
    /// entries. Returns the card and the index of the first entry after the
    /// block.
    ///
    /// The real agent name and task come from the parent `agent` Tool entry's
    /// `tool_arguments` (matched by `tool_call_id == subagent_id`); the
    /// terminal status from that entry's persisted `has_error`/`cancelled`
    /// flags; the step-limit marker from the fixed `[Step limit reached`
    /// text in the transcript's final assistant message.
    fn build_subagent_card(
        &self,
        entries: &[SessionEntry],
        start: usize,
        subagent_id: &str,
    ) -> (ChatMessage, usize) {
        // Walk the contiguous block of subagent entries. A tagged
        // `Compaction` entry (R-11 inserts one at the cut point) belongs to
        // the same block — skip over it instead of stopping, so a compacted
        // subagent still rebuilds as ONE card.
        let mut end = start;
        while end < entries.len() {
            match &entries[end] {
                SessionEntry::Message {
                    subagent_id: sid, ..
                } if sid.as_deref() == Some(subagent_id) => {
                    end += 1;
                }
                SessionEntry::Compaction {
                    subagent_id: Some(sid),
                    ..
                } if sid == subagent_id => {
                    end += 1;
                }
                _ => break,
            }
        }

        // Extract the task (first user message), the final result (last
        // assistant text), and the context window (from the session header).
        let mut task = String::new();
        let mut result = String::new();
        let mut prompt_tokens: u32 = 0;
        let mut step_limited = false;

        for entry in &entries[start..end] {
            if let SessionEntry::Message { message, .. } = entry {
                match message {
                    AgentMessage::User { content, .. } if task.is_empty() => {
                        task = content.clone();
                    }
                    AgentMessage::Assistant {
                        content: blocks,
                        usage,
                        ..
                    } => {
                        if let Some(u) = usage {
                            prompt_tokens = u.prompt_tokens;
                        }
                        for block in blocks {
                            if let crate::session::ContentBlock::Text { text } = block
                                && !text.is_empty()
                            {
                                if text.contains(STEP_LIMIT_MARKER) {
                                    step_limited = true;
                                }
                                result = text.clone();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // The context window comes from the session header (the subagent
        // inherits the parent's window). Default to 0 when no header is
        // present (the card shows 0% in that case).
        let context_window = session_context_window(entries);

        // The real name, task, and terminal status come from the parent
        // `agent` Tool entry (its `tool_call_id` equals the subagent id).
        // A block without a parent entry (app quit mid-run, or a loop cut
        // removed it) degrades gracefully: generic name, `done` status.
        let (name, status) = self
            .parent_agent_entry(entries, subagent_id)
            .map(|(tool_arguments, has_error, cancelled)| {
                let name = tool_arguments
                    .get("agent")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("subagent")
                    .to_string();
                (name, SubagentStatus::from_outcome(has_error, cancelled))
            })
            .unwrap_or_else(|| ("subagent".to_string(), SubagentStatus::Done));

        let card = SubagentToolCall {
            id: subagent_id.to_string(),
            name,
            task,
            status,
            step_limited,
            result: if result.trim().is_empty() {
                None
            } else {
                Some(result)
            },
            prompt_tokens,
            context_window,
            transcript: Vec::new(),
        };

        (
            ChatMessage::ToolCall(ToolCallMessage {
                variant: crate::tui::messages::tool_call::ToolCallVariant::Subagent(card),
            }),
            end,
        )
    }

    /// Find the parent `agent` Tool entry for a subagent id: the Tool entry
    /// whose `tool_call_id` matches. Returns its arguments and the persisted
    /// outcome flags.
    fn parent_agent_entry(
        &self,
        entries: &[SessionEntry],
        subagent_id: &str,
    ) -> Option<(serde_json::Value, bool, bool)> {
        entries.iter().find_map(|entry| {
            if let SessionEntry::Message {
                message:
                    AgentMessage::Tool {
                        tool_call_id,
                        tool_name,
                        tool_arguments,
                        has_error,
                        cancelled,
                        ..
                    },
                ..
            } = entry
                && tool_name == "agent"
                && tool_call_id == subagent_id
            {
                return Some((tool_arguments.clone(), *has_error, *cancelled));
            }
            None
        })
    }
}

/// The context window from the session header (subagents inherit the
/// parent's window). Default 0 when no header is present (card shows 0%).
fn session_context_window(entries: &[SessionEntry]) -> u32 {
    entries
        .first()
        .and_then(|e| {
            if let SessionEntry::Session { context_window, .. } = e {
                Some(*context_window)
            } else {
                None
            }
        })
        .unwrap_or(0)
}

/// Build an unspawned-`agent` Subagent card from its parent entry.
/// Name and task mirror the live `ToolCallStart` extraction (fallback
/// `"unknown"` / empty); status comes from the persisted outcome flags,
/// result is always `Some` (live `ToolCallDone` sets it unconditionally;
/// the spawned path normalizes blank to `None`). Never streamed,
/// so `step_limited` and `prompt_tokens` stay at their defaults.
fn build_unspawned_agent_card(
    tool_arguments: &serde_json::Value,
    result: &str,
    has_error: bool,
    cancelled: bool,
    tool_call_id: &str,
    context_window: u32,
) -> ChatMessage {
    let name = tool_arguments
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let task = tool_arguments
        .get("task")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    ChatMessage::ToolCall(ToolCallMessage {
        variant: crate::tui::messages::tool_call::ToolCallVariant::Subagent(SubagentToolCall {
            id: tool_call_id.to_string(),
            name,
            task,
            status: SubagentStatus::from_outcome(has_error, cancelled),
            step_limited: false,
            result: Some(result.to_string()),
            prompt_tokens: 0,
            context_window,
            transcript: Vec::new(),
        }),
    })
}
