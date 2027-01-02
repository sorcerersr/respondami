//! Main application state — thin facade over focused sub-structs.
//!
//! Owns `EditorState`, `ChatState`, `AgentState`, `SessionState`, `ModalState`,
//! `ConfigState`, and `UIState`. Provides message helpers, token usage accumulation,
//! history navigation, and agent event draining.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use super::agent_event::AgentEvent;
use super::agent_state::AgentState;
use super::chat_state::ChatState;
use super::config_state::ConfigState;
use super::editor_state::EditorState;
use super::messages::tool_call::MAX_CONTENT_LINES;
use super::messages::{
    AssistantMessage, ChatMessage, CompactionMessage, SystemMessage, ThinkingMessage,
    ToolCallMessage, ToolCallVariant, UserMessage,
};
use super::modal_state::ModalState;
use super::mode::WorkMode;
use super::session_state::SessionState;
use super::theme::Theme;
use super::ui_state::UIState;
use crate::config::Config;
use crate::session::{RequestTokenUsage, SessionStore, Usage};
use crate::tools::ToolRegistry;

/// An in-flight model-list fetch (`llamacpp` autodetection): the oneshot
/// receiver for the result (an `Err` when the fetch failed) and the
/// `keep_current` flag (`false` = startup, `true` = refresh).
type ModelFetch = (
    tokio::sync::oneshot::Receiver<Result<Vec<crate::provider::DiscoveredModel>, String>>,
    bool,
);

/// The main application state.
///
/// Thin facade that owns focused sub-structs for each domain:
/// - `EditorState`: input buffer, cursor, autocomplete
/// - `ChatState`: messages, scrolling, viewport
/// - `AgentState`: streaming content, pending tool calls, token tracking
/// - `SessionState`: session persistence, token usage
/// - `ModalState`: app state, popups, command palette
/// - `ConfigState`: config, model, skills, project context
/// - `UIState`: animations, terminal dimensions, status bar
pub struct App {
    pub editor: EditorState,
    pub chat: ChatState,
    pub agent: AgentState,
    pub session: SessionState,
    pub modal: ModalState,
    pub config: ConfigState,
    pub ui: UIState,
    pub tool_registry: ToolRegistry,
    /// Work mode (`sdd`/`normal`). Live state, mirrored to `config.config.mode`
    /// on toggle so `save_config()` persists it. A policy for future turns —
    /// it never activates or deactivates a currently-active skill.
    pub mode: WorkMode,
    /// Set of skill names that have been activated (by user command or model tool call).
    /// Only activated skills have their hooks fire.
    pub active_skills: HashSet<String>,
    /// In-flight compaction task from manual compaction via command palette.
    /// `Some` = compaction running in background, UI shows sweep animation.
    pub compaction_task:
        Option<tokio::task::JoinHandle<anyhow::Result<crate::session::CompactionPlan>>>,
    /// In-flight token stats computation task.
    /// `Some` = stats being computed in background, dialog shows loading indicator.
    /// The `Result` distinguishes an empty ("no sessions") result from a read error.
    pub token_stats_task:
        Option<tokio::task::JoinHandle<Result<super::token_stats::ProjectTokenStats, String>>>,
    /// Deferred turn waiting on background compaction (pre-prompt path).
    /// `Some` = the turn's input was captured; the main loop launches the
    /// agent when `compaction_task` finishes, or rolls back on cancel.
    pub pending_turn: Option<crate::turn::PendingTurn>,
    /// `PreCompact` hook stdout captured for the next compaction. Appended to
    /// the summary in `handle_compaction_result`, then cleared. `None` when
    /// no `PreCompact` hook produced output.
    pub pending_precompact_context: Option<String>,
    /// How the in-flight compaction was triggered, for the `PostCompact`
    /// hook: `"manual"` (command palette `/compact`) or `"auto"`
    /// (threshold/overflow, pre-prompt). Set by the compaction launcher;
    /// read by `handle_compaction_result` on success.
    pub compaction_trigger: &'static str,
    /// Pending LLM endpoint-check result. Polled with `try_recv` each loop
    /// iteration so a slow check's result is shown as a system message on the
    /// next frame, not only if it finished before the first frame. `None`
    /// once delivered (or if the sender was dropped without a result).
    pub endpoint_rx: Option<tokio::sync::oneshot::Receiver<Result<(), String>>>,
    /// In-flight model-list fetch (`llamacpp` autodetection). The `bool` is
    /// `keep_current`: `false` for the startup fetch (resolve the loaded
    /// model), `true` for refreshes (re-resolve the current model's
    /// attributes). The `Result` is `Err` when the fetch failed (server down);
    /// the main loop shows it as a system message. Polled with `try_recv` each
    /// loop iteration; `None` once delivered (or if the sender was dropped
    /// without a result).
    pub model_fetch: Option<ModelFetch>,
    /// Loop-recovery budget spent this task: number of loop cuts performed
    /// since the last genuine user message. When it reaches
    /// `loop_detection.max_recoveries`, the next detected loop hard-stops
    /// instead of cutting again. Reset on a new user turn and by counter decay.
    pub loop_recovery_count: u32,
    /// Loop-free tool calls since the last loop recovery. When it reaches
    /// `loop_detection.reset_after_calls` (with a non-zero recovery count), the
    /// recovery counter resets so a later, distinct loop gets a fresh budget.
    pub loop_free_tool_calls: usize,
    /// Text-echo loop detector: watches the model's text-only final responses
    /// across turns (the loop spans agent re-spawns, so it lives here, not in
    /// the agent loop). Fed at `Done(Ok)`; a turn with tool activity clears it.
    pub text_loop_detector: crate::agent::TextLoopDetector,
    /// The active subagent (the `agent` tool's child run). `Some` while the
    /// child is running: routes Esc to the child's cancel channel and holds
    /// the card's `chat_messages` index. `None` when no subagent is active.
    pub subagent: super::subagent_state::SubagentState,
    /// Per-subagent loop recovery counter (keyed by subagent id / `tool_call_id`).
    /// Incremented on each wrapped `LoopDetected` for display purposes.
    pub subagent_loop_recoveries: std::collections::HashMap<String, u32>,
    /// The active color theme. Resolved at startup from `ui.theme` (stored
    /// display name) against the loaded theme entries; replaced live when the
    /// user selects a theme in the theme dialog.
    pub theme: Theme,
}

impl App {
    /// Loop-recovery counter decay: called on every `ToolCallDone`. After
    /// `reset_after_calls` loop-free tool calls (with a non-zero recovery
    /// count), the recovery counter resets so a later, distinct loop gets a
    /// fresh budget in long sessions. No-op until a recovery has happened.
    pub(crate) fn apply_loop_decay(&mut self) {
        if self.loop_recovery_count > 0 {
            self.loop_free_tool_calls += 1;
            if self.loop_free_tool_calls >= self.config.config.loop_detection.reset_after_calls {
                self.loop_recovery_count = 0;
                self.loop_free_tool_calls = 0;
            }
        }
    }
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("editor", &self.editor)
            .field("chat", &self.chat)
            .field("agent", &self.agent)
            .field("session", &self.session)
            .field("modal", &self.modal)
            .field("config", &self.config)
            .field("ui", &self.ui)
            .field("tool_registry", &self.tool_registry)
            .field("mode", &self.mode)
            .field("active_skills", &self.active_skills)
            .field("compaction_task", &self.compaction_task.is_some())
            .field("token_stats_task", &self.token_stats_task.is_some())
            .field("pending_turn", &self.pending_turn.is_some())
            .field(
                "pending_precompact_context",
                &self.pending_precompact_context.is_some(),
            )
            .field("compaction_trigger", &self.compaction_trigger)
            .field("endpoint_rx", &self.endpoint_rx.is_some())
            .field("model_fetch", &self.model_fetch.is_some())
            .field("loop_recovery_count", &self.loop_recovery_count)
            .field("loop_free_tool_calls", &self.loop_free_tool_calls)
            .field("text_loop_detector", &self.text_loop_detector)
            .field("subagent", &self.subagent.active.is_some())
            .finish()
    }
}

impl App {
    pub async fn new(config: Config, cwd: PathBuf) -> Self {
        // The autodetecting providers (`llamacpp`, `rustingstrata`, `basalt`) resolve
        // their model at startup (non-blocking, via the event loop). Until
        // then they show a `…` placeholder with the graceful defaults. The
        // `openai` provider reads its model synchronously from config.
        let autodetects = config.provider.settings.autodetects_models();
        let model_name = if autodetects {
            "…".to_string()
        } else {
            config.provider.active_model.clone()
        };
        let context_window = if autodetects {
            32768
        } else {
            config.provider.active_context_window()
        };
        let vision = if autodetects {
            false
        } else {
            config.provider.active_vision()
        };
        let thinking_display = config.ui.thinking_display;
        let tool_output_expanded = config.ui.tool_output_expanded;
        let hook_display = config.ui.hook_display;
        let work_mode = config.mode;
        let text_window = config.loop_detection.text_window;
        let text_threshold = config.loop_detection.text_threshold;

        // Load AGENTS.md — capture path for welcome screen, set state for popup
        let (state, agents_md_path) = match crate::agents_md::load_agents_md(&cwd) {
            Ok(Some((_, path))) => (super::mode::AppState::Idle, Some(path)),
            Ok(None) => (super::mode::AppState::InitPopup, None),
            Err(e) => {
                tracing::warn!("Failed to load AGENTS.md: {}", e);
                (super::mode::AppState::InitPopup, None)
            }
        };

        // Resolve RTK state (path + version check)
        let rtk_state = crate::tools::rtk::resolve_rtk_state();
        let rtk_warning = (rtk_state.path.is_some() && !rtk_state.version_ok).then(|| {
            (
                "rtk too old (need ≥ 0.23.0), rewrite disabled".to_string(),
                Instant::now(),
            )
        });

        // Discover skills (global + project, project wins on collision)
        let (skills, skill_diagnostics) = crate::skills::load_skills(&Config::config_dir(), &cwd);
        for diag in &skill_diagnostics {
            tracing::info!(
                "Skill {}: {} ({})",
                diag.level,
                diag.message,
                diag.path.display()
            );
        }

        // Load hooks from directory-based sources
        let hook_registry = crate::hooks::load_all_hooks(&Config::config_dir(), &cwd).await;

        // Resolve the active theme from the stored `ui.theme` display name.
        // Unresolvable/absent names fall back to the `default` theme. Tests
        // can point `themes_dir_override` at a temp dir to keep this off the
        // host's real config directory.
        let themes_dir = config
            .themes_dir_override
            .clone()
            .unwrap_or_else(|| Config::config_dir().join("themes"));
        let theme_entries = crate::themes::load_all_themes_with_dir(&themes_dir);
        let theme = crate::themes::resolve_theme(&theme_entries, config.ui.theme.as_deref());

        Self {
            editor: EditorState::new(),
            chat: ChatState::new(),
            agent: AgentState::new(),
            session: SessionState::new(SessionStore::new(&cwd)),
            modal: ModalState {
                state,
                ..ModalState::new()
            },
            config: ConfigState {
                config,
                model_name,
                context_window,
                vision,
                loaded: None,
                discovered_models: Vec::new(),
                thinking_display,
                tool_output_expanded,
                hook_display,
                cwd,
                rtk_state,
                skills,
                agents_md_path,
                hook_registry,
            },
            ui: UIState {
                status_bar_message: rtk_warning,
                ..UIState::new()
            },
            tool_registry: ToolRegistry::new(),
            mode: work_mode,
            active_skills: HashSet::new(),
            compaction_task: None,
            token_stats_task: None,
            pending_turn: None,
            pending_precompact_context: None,
            compaction_trigger: "auto",
            endpoint_rx: None,
            model_fetch: None,
            loop_recovery_count: 0,
            loop_free_tool_calls: 0,
            text_loop_detector: crate::agent::TextLoopDetector::new(text_window, text_threshold),
            subagent: super::subagent_state::SubagentState::new(),
            subagent_loop_recoveries: std::collections::HashMap::new(),
            theme,
        }
    }

    /// Initialize tracker with restored session totals.
    pub fn restore_tracker(&mut self, session_tokens: u32, session_seconds: f64) {
        self.agent.tracker =
            crate::context::TokenRateTracker::restore(session_tokens, session_seconds);
    }

    /// Toggle the work mode (`sdd` ⇄ `normal`) and persist it.
    ///
    /// Flips the live `mode`, mirrors it into `config.config.mode`, and saves
    /// the config. A policy for future turns only — it never activates or
    /// deactivates a currently-active skill. A save failure is logged (the
    /// in-memory flip still takes effect for this run).
    pub fn toggle_mode(&mut self) {
        self.mode = self.mode.toggled();
        self.config.config.mode = self.mode;
        if let Err(e) = self.save_config() {
            tracing::warn!("Failed to persist mode toggle: {e}");
        }
    }

    /// Activate a skill by name. Returns true if the skill was not already active.
    ///
    /// On new activation the skill's frontmatter hooks are registered into
    /// the TUI hook registry so they fire on this and all subsequent turns
    /// (including after compaction). A skill missing from the loaded set
    /// (deleted before startup) updates the active set without hooks.
    pub fn activate_skill(&mut self, skill_name: &str) -> bool {
        let newly = self.active_skills.insert(skill_name.to_string());
        if newly && let Some(skill) = self.config.skills.iter().find(|s| s.name == skill_name) {
            crate::hooks::register_skill_hooks(&mut self.config.hook_registry, skill);
        }
        newly
    }

    /// Check if the app is in a "working" state (show working indicator).
    #[must_use]
    pub fn is_working(&self) -> bool {
        matches!(
            self.modal.state,
            super::mode::AppState::Streaming
                | super::mode::AppState::ToolExec
                | super::mode::AppState::Subagent
                | super::mode::AppState::Compacting
        )
    }

    /// Check if the app is in a modal state that blocks normal input.
    #[must_use]
    pub fn is_modal(&self) -> bool {
        matches!(
            self.modal.state,
            super::mode::AppState::InitPopup
                | super::mode::AppState::SessionSelect
                | super::mode::AppState::CommandPalette
                | super::mode::AppState::HelpPopup
                | super::mode::AppState::TokenStatsDialog
                | super::mode::AppState::ModelSelect
                | super::mode::AppState::ThemeDialog
                | super::mode::AppState::CompactKeepPrompt
                | super::mode::AppState::ExportDialog
        )
    }

    /// Get the current palette filter query, derived from whichever source is active.
    #[must_use]
    pub fn palette_query(&self) -> &str {
        match self.modal.state {
            super::mode::AppState::CommandPalette => &self.modal.command_palette_query,
            _ => "",
        }
    }

    /// Push a token to the streaming content and update display.
    pub fn push_token(&mut self, token: &str) {
        // Defensive: an empty token must not create an empty Assistant message
        // (the SSE layer already filters these; this guards any other path).
        if token.is_empty() {
            return;
        }
        self.agent.streaming_content.push_str(token);
        // Ensure the last message is an Assistant message.
        // After tool execution, the last message is a Tool result,
        // so we need to add a new Assistant message for the follow-up.
        match self.chat.chat_messages.last_mut() {
            Some(ChatMessage::Assistant(msg)) => {
                msg.content.push_str(token);
            }
            _ => {
                // No assistant message at the end — create one
                self.chat
                    .chat_messages
                    .push(ChatMessage::Assistant(AssistantMessage {
                        content: token.to_string(),
                    }));
            }
        }
        // The last message is the one that changed (append or new) — mark it stale.
        self.chat
            .heights
            .invalidate(self.chat.chat_messages.len().saturating_sub(1));
    }

    /// Add a user message to chat.
    pub fn add_user_message(&mut self, content: &str) {
        self.chat.chat_messages.push(ChatMessage::User(UserMessage {
            content: content.to_string(),
        }));
    }

    /// Start streaming — reset state. Assistant message is added lazily by `push_token()`.
    /// Stores the user message for fallback token estimation.
    pub fn start_streaming(&mut self, user_message: &str) {
        self.modal.state = super::mode::AppState::Streaming;
        self.agent.streaming_content.clear();
        self.agent.pending_tool_calls.clear();
        self.agent.pending_tool_call_ids.clear();
        self.agent.tool_activity_this_turn = false;
        self.agent.current_user_message = Some(user_message.to_string());
        self.mark_model_loaded();
    }

    /// Add a pending (executing) tool call message.
    ///
    /// Creates a `Pending` variant showing tool name + args.
    /// Tracks the `tool_call_id` → `chat_messages` index in `pending_tool_call_ids`.
    pub fn add_pending_tool_call(
        &mut self,
        tool_call_id: &str,
        tool_name: &str,
        tool_args: &serde_json::Value,
    ) {
        let idx = self.chat.chat_messages.len();
        self.chat
            .chat_messages
            .push(ChatMessage::ToolCall(ToolCallMessage {
                variant: ToolCallVariant::Pending {
                    tool_name: tool_name.to_string(),
                    tool_args: tool_args.clone(),
                    output: String::new(),
                    animation_start: Some(Instant::now()),
                    effect_added: false,
                },
            }));
        self.agent
            .pending_tool_call_ids
            .insert(tool_call_id.to_string(), idx);
    }

    /// Append streaming output to the last pending tool call message.
    ///
    /// Finds the most recent Pending variant and appends text to its output field.
    pub fn append_tool_output(&mut self, text: &str) {
        // Find the last Pending message (tool calls execute sequentially)
        if let Some(idx) = self.chat.chat_messages.iter().rposition(|m| {
            matches!(
                m,
                ChatMessage::ToolCall(t) if matches!(t.variant, ToolCallVariant::Pending { .. })
            )
        }) {
            if let ChatMessage::ToolCall(tool_msg) = &mut self.chat.chat_messages[idx]
                && let ToolCallVariant::Pending { output, .. } = &mut tool_msg.variant
            {
                output.push_str(text);
            }
            self.chat.heights.invalidate(idx);
        }
    }

    /// Update a pending tool call message with execution results.
    ///
    /// Finds the pending message by `tool_call_id` and replaces it with the result variant.
    /// Removes the entry from `pending_tool_call_ids`.
    pub fn update_tool_call_result(
        &mut self,
        tool_call_id: &str,
        result: &str,
        has_error: bool,
        cancelled: bool,
        rtk_original: Option<String>,
    ) {
        if let Some(idx) = self.agent.pending_tool_call_ids.remove(tool_call_id) {
            // Extract tool_name and tool_args from the pending message
            let (tool_name, tool_args) = if idx < self.chat.chat_messages.len() {
                match &self.chat.chat_messages[idx] {
                    ChatMessage::ToolCall(msg) => match &msg.variant {
                        ToolCallVariant::Pending {
                            tool_name,
                            tool_args,
                            ..
                        } => (tool_name.clone(), Some(tool_args.clone())),
                        _ => ("unknown".to_string(), None),
                    },
                    _ => ("unknown".to_string(), None),
                }
            } else {
                ("unknown".to_string(), None)
            };
            let tool_args_ref = tool_args.as_ref();
            // Replace pending message with result
            self.chat.chat_messages[idx] = ChatMessage::ToolCall(ToolCallMessage {
                variant: self.build_tool_call_variant(
                    &tool_name,
                    result,
                    has_error,
                    cancelled,
                    tool_args_ref,
                    rtk_original,
                ),
            });
            self.chat.heights.invalidate(idx);
        }
    }

    /// Build a `ToolCallVariant` from tool name, result, and args.
    #[must_use]
    pub fn build_tool_call_variant(
        &self,
        tool_name: &str,
        result: &str,
        has_error: bool,
        cancelled: bool,
        tool_args: Option<&serde_json::Value>,
        rtk_original: Option<String>,
    ) -> ToolCallVariant {
        super::messages::tool_call::build_tool_call_variant(
            tool_name,
            result,
            has_error,
            cancelled,
            tool_args.cloned(),
            rtk_original,
            self.config.tool_output_expanded,
        )
    }

    /// Locate the active subagent's card in `chat_messages`.
    ///
    /// Returns `None` when no subagent is active or its card was removed
    /// (e.g. `clear_chat`).
    pub fn subagent_card_mut(
        &mut self,
    ) -> Option<&mut super::messages::tool_call::SubagentToolCall> {
        let idx = self.subagent.active.as_ref()?.card_index;
        match self.chat.chat_messages.get_mut(idx) {
            Some(ChatMessage::ToolCall(msg)) => match &mut msg.variant {
                ToolCallVariant::Subagent(card) => Some(card),
                _ => None,
            },
            _ => None,
        }
    }

    /// Invalidate the active subagent card's cached height.
    ///
    /// The card is mutated in place by the subagent event paths (nested tool
    /// rows, streamed text, context %). The `HeightCache` only recomputes
    /// stale entries, so every such mutation must mark the card's entry
    /// stale or the card's height stays frozen at its initial value and the
    /// newest work renders below the fold (the live view never grows).
    ///
    /// Uses `active.card_index` while the subagent is running, and falls back
    /// to `last_card_index` after `Subagent{Done}` has cleared `active` (the
    /// parent's `ToolCallDone` sets `card.result` there, which switches the
    /// card from its fixed-height live body to the unbounded finished result).
    pub fn invalidate_subagent_card(&mut self) {
        let idx = self
            .subagent
            .active
            .as_ref()
            .map(|a| a.card_index)
            .or(self.subagent.last_card_index);
        if let Some(idx) = idx {
            self.chat.heights.invalidate(idx);
        }
    }

    /// Add a compaction message.
    pub fn add_compaction_message(&mut self, tokens_saved: u32, message_count: u32) {
        self.chat
            .chat_messages
            .push(ChatMessage::Compaction(CompactionMessage {
                tokens_saved,
                message_count,
            }));
    }

    /// Add a system message to chat.
    pub fn add_system_message(&mut self, content: &str) {
        self.chat
            .chat_messages
            .push(ChatMessage::System(SystemMessage {
                content: content.to_string(),
            }));
    }

    /// Show a transient status-bar note that compaction is in progress.
    ///
    /// Used by turn-start and session commands blocked while a compaction
    /// task runs. The note auto-expires after 5 seconds (see
    /// `status_bar.rs`), so repeated key presses do not spam the chat.
    pub fn notify_compaction_in_progress(&mut self) {
        self.ui.status_bar_message = Some((
            "Compaction in progress — press Esc to cancel".to_string(),
            Instant::now(),
        ));
    }

    /// Add a thinking block message to chat.
    pub fn add_thinking_message(&mut self) {
        self.chat
            .chat_messages
            .push(ChatMessage::Thinking(ThinkingMessage {
                reasoning: String::new(),
            }));
    }

    /// Append reasoning text to the most recent Thinking message.
    pub fn push_reasoning(&mut self, text: &str) {
        if let Some(idx) = self
            .chat
            .chat_messages
            .iter()
            .rposition(|m| matches!(m, ChatMessage::Thinking(_)))
        {
            if let ChatMessage::Thinking(msg) = &mut self.chat.chat_messages[idx] {
                msg.reasoning.push_str(text);
            }
            self.chat.heights.invalidate(idx);
        }
    }

    /// Accumulate token usage from a provider response.
    ///
    /// Within a single request: takes the max of each field (deduplicates
    /// repeated SSE usage events). Between requests: only adds the delta.
    ///
    /// Mirrors zed's `accumulate_token_usage` pattern.
    pub fn accumulate_token_usage(&mut self, usage: &Usage) {
        Self::accumulate_usage_into(
            &mut self.session.current_request_usage,
            &mut self.session.cumulative_usage,
            usage,
        );
    }

    /// Max+delta accumulation against an arbitrary tracker pair.
    ///
    /// `tracker` holds the current request's running max (within-request
    /// dedup); `cumulative` receives the deltas. Shared by the parent path
    /// (`accumulate_token_usage`) and the subagent path
    /// (`SubagentState::current_request`), so both streams count identically.
    ///
    /// Input uses max+delta: each request re-sends the conversation prefix,
    /// and the provider's prompt cache serves the repeated part, so only the
    /// growth between requests is genuinely new. Output sums every completion:
    /// completions are generated fresh per request and never cached, so each
    /// request's completion tokens are all new (the max+delta pattern would
    /// silently drop earlier requests' completions on multi-request turns).
    ///
    /// The output side assumes exactly one `Usage` event per request — the
    /// agent loop emits usage once per response (`src/agent/mod.rs`) and the
    /// SSE layer overwrites rather than re-emits (`src/agent/streaming.rs`).
    /// A future emitter that re-emits mid-request would double-count output.
    /// Returns the delta that was added.
    pub(crate) fn accumulate_usage_into(
        tracker: &mut RequestTokenUsage,
        cumulative: &mut RequestTokenUsage,
        usage: &Usage,
    ) -> RequestTokenUsage {
        let current = RequestTokenUsage {
            input_tokens: tracker.input_tokens.max(usage.prompt_tokens),
            output_tokens: tracker.output_tokens + usage.completion_tokens,
            estimated: false,
        };
        let delta = current.delta(tracker);
        cumulative.input_tokens += delta.input_tokens;
        cumulative.output_tokens += delta.output_tokens;
        *tracker = current;
        delta
    }

    /// Reset current request usage at the start of a new turn.
    ///
    /// Preserves `input_tokens` from the previous request so that the delta
    /// between requests captures only the growth in context (new messages added),
    /// not the repeated system prompt + history. Only `output_tokens` resets.
    pub fn reset_request_usage(&mut self) {
        let preserved_input = self.session.current_request_usage.input_tokens;
        self.session.current_request_usage = RequestTokenUsage {
            input_tokens: preserved_input,
            output_tokens: 0,
            estimated: false,
        };
    }

    /// Clear chat display (preserves session).
    pub fn clear_chat(&mut self) {
        self.chat.chat_messages.clear();
        self.chat.heights.invalidate_all();
        // Reset all scroll state (review M-21): a stale `pinned_scroll`
        // silently disables auto-scroll re-arming for the rest of the
        // session, and a stale offset freezes the viewport while the new
        // conversation streams below it.
        self.chat.scroll_offset = 0;
        self.chat.auto_scroll = true;
        self.chat.pinned_scroll = false;
        self.chat.last_total_height = 0;
    }

    /// Discover entries for @-autocomplete.
    pub fn discover_files(&mut self) {
        self.editor.discovered_files = super::editor::FileDiscovery::discover_entries(
            &self.config.cwd,
            &self.config.config.ui.file_always_visible,
        );
    }

    /// Toggle expand/collapse state for all tool call output messages.
    /// Flips the global state and applies it to all completed tool calls.
    /// Pending messages are skipped (not expandable). Subagent cards are
    /// deliberately unaffected: a running card always shows its transcript and
    /// a finished card always shows its full result.
    pub fn toggle_all_tool_output(&mut self) {
        self.config.tool_output_expanded = !self.config.tool_output_expanded;
        let expanded = self.config.tool_output_expanded;
        // Toggling changes the rendered height of every affected tool call — drop all cached heights.
        self.chat.heights.invalidate_all();

        use super::messages::tool_call::ToolCallRender;
        for msg in &mut self.chat.chat_messages {
            if let ChatMessage::ToolCall(tool_msg) = msg {
                match &mut tool_msg.variant {
                    ToolCallVariant::Subagent(_card) => {}
                    ToolCallVariant::Bash(m) => {
                        if m.content_lines().len() > MAX_CONTENT_LINES {
                            m.expanded = expanded;
                        }
                    }
                    ToolCallVariant::Read(m) => {
                        if m.content_lines().len() > MAX_CONTENT_LINES {
                            m.expanded = expanded;
                        }
                    }
                    ToolCallVariant::Write(m) => {
                        if m.content_lines().len() > MAX_CONTENT_LINES {
                            m.expanded = expanded;
                        }
                    }
                    ToolCallVariant::Edit(m) => {
                        if m.content_lines().len() > MAX_CONTENT_LINES {
                            m.expanded = expanded;
                        }
                    }
                    ToolCallVariant::Unknown(m) => {
                        if m.content_lines().len() > MAX_CONTENT_LINES {
                            m.expanded = expanded;
                        }
                    }
                    ToolCallVariant::Pending { .. } => {
                        // Skip pending messages
                    }
                }
            }
        }

        let state = if expanded { "expanded" } else { "collapsed" };
        self.add_system_message(&format!("Tool output: {state}"));
        self.chat.auto_scroll = true;
    }

    /// Fuzzy match entries for autocomplete.
    #[must_use]
    pub fn fuzzy_match_files(
        &self,
        query: &str,
        show_hidden: bool,
    ) -> Vec<super::editor::FileMatch> {
        super::editor::FileDiscovery::fuzzy_match(
            &self.editor.discovered_files,
            query,
            100,
            show_hidden,
        )
    }

    /// Save current config to disk immediately.
    ///
    /// # Errors
    ///
    /// - File I/O errors when writing the config file.
    pub fn save_config(&self) -> anyhow::Result<()> {
        self.config.config.save()
    }

    /// List sessions for /resume.
    ///
    /// # Errors
    ///
    /// - File I/O errors when reading the sessions directory.
    pub fn list_sessions(&self) -> anyhow::Result<Vec<crate::session::SessionMeta>> {
        self.session.session_store.list_sessions()
    }

    /// Drain remaining agent events from the channel before finalizing a turn.
    ///
    /// `Done` or `NeedsCompaction` may arrive while `Token`/`Reasoning`/`Usage` events
    /// are still buffered in the channel (capacity 256). This method processes all
    /// pending events to prevent silent data loss.
    pub fn drain_pending_events(&mut self, rx: &mut tokio::sync::mpsc::Receiver<AgentEvent>) {
        while let Ok(evt) = rx.try_recv() {
            match evt {
                AgentEvent::Token(t) => {
                    self.agent.tracker.record(t.len());
                    self.push_token(&t);
                }
                AgentEvent::Reasoning(t) => {
                    self.agent.tracker.record(t.len());
                    self.push_reasoning(&t);
                }
                AgentEvent::Usage(u) => {
                    self.accumulate_token_usage(&u);
                    self.agent.tracker.apply_provider_usage(u.completion_tokens);
                }
                AgentEvent::ToolOutput(text) => {
                    self.append_tool_output(&text);
                }
                _ => {}
            }
        }
    }

    /// Get the current state-specific key handler.
    #[must_use]
    pub fn current_handler(&self) -> crate::key_handler::StateHandler {
        use crate::key_handler::StateHandler;
        match self.modal.state {
            super::mode::AppState::Idle => StateHandler::Idle,
            // Streaming/ToolExec/Compacting are mapped to Idle as a safe fallback.
            // During Streaming/ToolExec, process_agent_events() handles input inline
            // and this handler is never reached. During Compacting, Esc/Ctrl+C is
            // intercepted in the key dispatcher (`key_handler::mod.rs`) which
            // transitions to Idle so the main loop's cancel branch (lib.rs)
            // aborts the task and rolls back any pending turn.
            super::mode::AppState::Streaming
            | super::mode::AppState::ToolExec
            | super::mode::AppState::Subagent
            | super::mode::AppState::Compacting => StateHandler::Idle,
            super::mode::AppState::SessionSelect => StateHandler::SessionSelect,
            super::mode::AppState::InitPopup => StateHandler::InitPopup,
            super::mode::AppState::CommandPalette => StateHandler::CommandPalette,
            super::mode::AppState::HelpPopup => StateHandler::HelpPopup,
            super::mode::AppState::TokenStatsDialog => StateHandler::TokenStats,
            super::mode::AppState::CompactKeepPrompt => StateHandler::CompactKeepPrompt,
            super::mode::AppState::ModelSelect => StateHandler::ModelSelect,
            super::mode::AppState::ThemeDialog => StateHandler::ThemeDialog,
            super::mode::AppState::ExportDialog => StateHandler::ExportDialog,
        }
    }

    /// Switch to a different model by name. Updates the live model state and
    /// status bar.
    ///
    /// `openai`: updates `config.provider.active_model` (persisted) and the
    /// context window from the configured model list. The autodetecting
    /// providers (`llamacpp`, `rustingstrata`, `basalt`): update the live `ConfigState`
    /// fields from `discovered_models` and persist nothing to config (the
    /// startup model is always the server's loaded model, not a remembered
    /// selection).
    pub fn switch_model(&mut self, model_name: &str) {
        let autodetects = self.config.config.provider.settings.autodetects_models();
        if autodetects {
            // Resolve the new model's attributes from the discovered list with
            // the graceful fallbacks; keep the current state if not found.
            if let Some((ctx, vision, loaded)) = self.config.resolve_discovered(model_name) {
                self.config.context_window = ctx;
                self.config.vision = vision;
                self.config.loaded = loaded;
            }
            self.config.model_name = model_name.to_string();
        } else {
            self.config.config.provider.active_model = model_name.to_string();
            self.config.model_name = model_name.to_string();
            // Update context window + vision from the configured model list.
            if let Some(model) = self
                .config
                .config
                .provider
                .models
                .iter()
                .find(|m| m.name == model_name)
            {
                self.config.context_window = model.context_window;
                self.config.vision = model.vision;
            }
            // Review M-22: persist the selection so it survives restarts
            // (warn-on-failure, matching toggle_mode).
            if let Err(e) = self.save_config() {
                tracing::warn!("Failed to persist model switch: {e}");
            }
        }
        self.modal.state = super::mode::AppState::Idle;
        self.add_system_message(&format!("Model switched to: {model_name}"));
        // Autodetecting providers: refresh the model list after a switch so the
        // loaded/vision/ctx of the newly selected model are current (the server
        // may have loaded it since the last fetch). Best-effort; silent on
        // failure.
        if autodetects {
            self.spawn_model_fetch(true);
        }
    }

    /// Spawn a background `list_models()` fetch (llamacpp autodetection).
    ///
    /// `keep_current` = `false` for the startup fetch (resolve the loaded
    /// model); `true` for refreshes (re-resolve the current model's
    /// attributes). The result is delivered to the main loop via the
    /// `model_fetch` oneshot, which calls [`App::apply_fetched_models`]. A
    /// new fetch replaces any in-flight one (the stale task's send fails
    /// harmlessly). No-op for providers without autodetection (e.g. `openai`).
    pub fn spawn_model_fetch(&mut self, keep_current: bool) {
        if !self.config.config.provider.settings.autodetects_models() {
            return;
        }
        let provider =
            match crate::provider::Provider::from_settings(&self.config.config.provider.settings) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("model fetch: provider not configured: {e}");
                    return;
                }
            };
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.model_fetch = Some((rx, keep_current));
        tokio::spawn(async move {
            match provider.list_models().await {
                Ok(models) => {
                    if models.is_empty() {
                        tracing::warn!("model fetch returned no models; keeping last known state");
                    }
                    let _ = tx.send(Ok(models));
                }
                Err(e) => {
                    // The fetch is the llamacpp reachability check (the startup
                    // ping can't run without a resolved model name). Surface the
                    // failure so a down server still produces a warning.
                    tracing::warn!("model fetch failed: {e}");
                    let _ = tx.send(Err(format!("LLM endpoint unreachable: {e}")));
                }
            }
        });
    }

    /// Apply a fetched model list to the live `ConfigState`.
    ///
    /// `keep_current` = `false` (startup): choose the loaded model (first
    /// `loaded == true`, else first `loaded == None`, else first) and set it
    /// as active. `keep_current` = `true` (refresh): keep the current
    /// `model_name` and re-resolve its attributes. An empty list keeps the
    /// last known state (graceful degradation).
    #[allow(
        clippy::too_many_lines,
        reason = "two distinct branches (startup vs refresh) each set four fields; splitting would obscure the symmetry"
    )]
    pub fn apply_fetched_models(
        &mut self,
        models: Vec<crate::provider::DiscoveredModel>,
        keep_current: bool,
    ) {
        if models.is_empty() {
            return;
        }
        self.config.discovered_models = models.clone();
        if keep_current {
            if let Some((ctx, vision, loaded)) =
                self.config.resolve_discovered(&self.config.model_name)
            {
                self.config.context_window = ctx;
                self.config.vision = vision;
                self.config.loaded = loaded;
            }
        } else {
            let chosen = models
                .iter()
                .find(|m| m.loaded == Some(true))
                .or_else(|| models.iter().find(|m| m.loaded.is_none()))
                .unwrap_or(&models[0]);
            if let Some((ctx, vision, loaded)) = self.config.resolve_discovered(&chosen.name) {
                self.config.model_name = chosen.name.clone();
                self.config.context_window = ctx;
                self.config.vision = vision;
                self.config.loaded = loaded;
            }
        }
    }

    /// Mark the active model as loaded on the server.
    ///
    /// Called at turn start: the model is about to process a request, so the
    /// server has loaded it. One-way (stays loaded until a switch or re-fetch
    /// reports otherwise). Updates both `config.loaded` (status bar) and the
    /// matching `discovered_models` entry (picker) so the two stay consistent.
    /// No-op for providers without autodetection, where the concept doesn't
    /// apply.
    pub fn mark_model_loaded(&mut self) {
        if !self.config.config.provider.settings.autodetects_models() {
            return;
        }
        self.config.loaded = Some(true);
        if let Some(dm) = self
            .config
            .discovered_models
            .iter_mut()
            .find(|m| m.name == self.config.model_name)
        {
            dm.loaded = Some(true);
        }
    }

    /// Get a user message from history by index (reverse chronological order).
    ///
    /// Index 0 = most recent User message, index 1 = second most recent, etc.
    /// Returns `None` if the index is out of bounds.
    #[must_use]
    pub fn get_history_message(&self, index: usize) -> Option<&str> {
        self.chat
            .chat_messages
            .iter()
            .rev()
            .filter_map(|m| {
                if let ChatMessage::User(msg) = m {
                    Some(&msg.content)
                } else {
                    None
                }
            })
            .nth(index)
            .map(std::string::String::as_str)
    }

    /// Count the number of User messages in the chat.
    #[must_use]
    pub fn history_message_count(&self) -> usize {
        self.chat
            .chat_messages
            .iter()
            .filter(|m| matches!(m, ChatMessage::User(_)))
            .count()
    }

    /// Reset history navigation state.
    pub fn reset_history(&mut self) {
        self.editor.history_index = 0;
        self.editor.saved_input = None;
        self.editor.saved_cursor = 0;
    }

    /// Enable auto-scroll unless the user has pinned the viewport.
    pub fn maybe_auto_scroll(&mut self) {
        if !self.chat.pinned_scroll {
            self.chat.auto_scroll = true;
        }
    }
}
