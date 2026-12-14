//! Agent event types and partial tool call structures.
//!
//! Defines `AgentEvent` (messages from agent task to TUI loop), `PartialToolCall`
//! (accumulated during streaming), `CompactionReason`, and `AbortReason`.

use crate::image::ImageContent;
use crate::session::{ContentBlock, Usage};

/// A partial tool call being accumulated during streaming.
///
/// Defined in [`crate::provider`] (the source of truth where tool calls are
/// generated) and re-exported here so TUI code can refer to it without a deep
/// path. The two former copies are a single type now and cannot drift.
pub use crate::provider::PartialToolCall;

/// Reason why compaction is needed.
#[derive(Debug, Clone, Copy)]
pub enum CompactionReason {
    /// Context usage exceeded threshold after a turn.
    Threshold,
    /// Server returned context window exceeded error.
    Overflow,
}

/// Messages sent from the agent task to the main TUI loop.
#[derive(Debug)]
pub enum AgentEvent {
    /// A new token arrived from the LLM.
    Token(String),
    /// The model started sending reasoning/thinking content.
    ThinkingStart,
    /// The model finished sending reasoning/thinking content.
    ThinkingEnd,
    /// Reasoning text delta — hidden by default, counted for t/s.
    Reasoning(String),
    /// A tool call is about to be executed; show a pending message.
    /// `cancel_tx` is the child's cancel channel for the `agent` tool
    /// (the subagent's run); `None` for every other tool. The TUI stores it
    /// in `App.subagent` so Esc routes to the child, not the parent.
    ToolCallStart {
        tool_call_id: String,
        tool_name: String,
        tool_args: serde_json::Value,
        cancel_tx: Option<tokio::sync::watch::Sender<bool>>,
    },
    /// Incremental output from a running tool call; append to pending message.
    ToolOutput(String),
    /// A tool call finished; update the pending message with results.
    /// `cancelled` marks a user-initiated cancellation (Esc) — displayed as a
    /// neutral warning, not an error. It is not persisted (no JSONL schema
    /// change); a reloaded card shows the result text without the marker.
    ToolCallDone {
        tool_call_id: String,
        result: String,
        has_error: bool,
        cancelled: bool,
        rtk_original: Option<String>,
    },
    /// Token usage from an LLM response.
    Usage(Usage),
    /// Compaction completed (display message).
    Compaction {
        tokens_saved: u32,
        message_count: u32,
    },
    /// The agent finished (or errored).
    /// `Err(AbortReason)` indicates the run was cancelled by the user.
    Done(Result<(), AbortReason>),
    /// Save an assistant message to the session.
    SaveAssistantMessage {
        content: Vec<ContentBlock>,
        usage: Option<Usage>,
    },
    /// Save a tool result to the session.
    SaveToolResult {
        tool_call_id: String,
        tool_name: String,
        tool_args: serde_json::Value,
        result: String,
        images: Vec<ImageContent>,
        /// Whether the tool call errored (persisted for reload fidelity).
        has_error: bool,
        /// Whether the tool call was cancelled by the user (Esc).
        cancelled: bool,
        /// The pre-rewrite command when RTK rewrote a bash command.
        rtk_original: Option<String>,
    },
    /// Images were stripped from the live context (the model has seen them;
    /// `strip_images_after_view` workaround). Apply the identical transform
    /// to the session entries with these tool call IDs and rewrite the JSONL.
    StripImages { tool_call_ids: Vec<String> },
    /// Agent signals that compaction is needed.
    /// Main thread performs compaction and restarts the agent.
    NeedsCompaction {
        /// Total context tokens at time of signal.
        total_tokens: u32,
        /// Why compaction is needed.
        reason: CompactionReason,
        /// User message to retry after compaction (only for Overflow).
        retry_user_message: Option<String>,
    },
    /// A subagent compacted its own context in place and continues. The TUI
    /// mirrors the result into the subagent's grouped entries (a tagged
    /// `Compaction` entry replaces the cut entries). Only ever wrapped in
    /// `Subagent` — the main agent never self-compacts (it uses the TUI's
    /// `NeedsCompaction` path).
    CompactionApplied {
        /// The compaction summary (with `PreCompact` hook stdout appended).
        summary: String,
        /// The cut point, relative to the subagent's own entry group.
        cut_index: usize,
        /// Context tokens before compaction.
        tokens_before: u32,
    },
    /// A degenerate loop was detected: the model repeated the same tool call
    /// at the threshold. The agent task has stopped (no `Done` follows), so the
    /// Stop hook never fires. The TUI decides: cut the looped history and
    /// restart (within budget) or stop (budget exhausted).
    LoopDetected {
        /// The detected loop (repeated tool name + canonical args + count).
        report: crate::agent::LoopReport,
    },
    /// Progress update during compaction LLM call.
    CompactionProgress { message: String },
    /// Compaction completed with result.
    CompactionDone {
        tokens_before: u32,
        tokens_after: u32,
        messages_removed: u32,
    },
    /// Compaction failed.
    CompactionError { message: String },
    /// Auto-retry begins after transient provider error.
    RetryStart {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    /// Auto-retry completes (success or final failure).
    RetryEnd { success: bool, attempt: u32 },
    /// A hook has executed; display a hook message.
    HookMessage {
        event: crate::hooks::HookEvent,
        hook_name: String,
        success: bool,
        stdout: String,
        stderr: String,
        tool_name: Option<String>,
    },
    /// Skill activation — display a skill activation message and update `active_skills`.
    SkillActivation { skill_name: String },
    /// A subagent (child agent loop) event, wrapped with the subagent's id
    /// (the parent `agent` tool call's `tool_call_id`). The TUI unwraps it to
    /// render the nested subagent card and to persist the inner save events
    /// tagged with the id. The id drives persistence and card routing; the
    /// inner event is otherwise identical to a main-conversation event.
    /// `Box` breaks the enum's self-recursion (Rust enums can't be recursive).
    Subagent { id: String, inner: Box<AgentEvent> },
    /// The subagent's step budget was exhausted; the run ends with a partial
    /// answer. (Only ever seen wrapped in `Subagent`.)
    StepLimitReached,
}

/// Reason the agent run was aborted.
#[derive(Debug, Clone)]
pub enum AbortReason {
    /// User pressed ESC/Ctrl+C.
    UserCancelled,
    /// The streaming request was aborted (HTTP-level abort).
    StreamAborted,
    /// An actual error occurred (with message).
    Error(String),
    /// The stream retry budget was exhausted (with message).
    ///
    /// Set only by `handle_retry` on exhaustion, so downstream consumers
    /// (e.g. the subagent forwarder) can label the failure as transient
    /// without string-sniffing the message.
    RetriesExhausted(String),
}

impl std::fmt::Display for AbortReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AbortReason::UserCancelled => write!(f, "Operation cancelled by user"),
            AbortReason::StreamAborted => write!(f, "Streaming aborted"),
            AbortReason::Error(msg) => write!(f, "{msg}"),
            AbortReason::RetriesExhausted(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AbortReason {}
