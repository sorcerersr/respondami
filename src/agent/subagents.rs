//! Subagent definitions and the `agent` tool.
//!
//! Two built-in subagents (`review`, `research`) are defined as data: name,
//! description, toolset, system prompt. The `agent` tool is registered in the
//! main `ToolRegistry` (so the LLM sees it) but intercepted in
//! `execute_tool_call` — the handler itself is never executed.
//!
//! A subagent is a second invocation of `run_agent_with_snapshot` on its own
//! tokio task with a filtered toolset and a fresh cancel channel. Its events
//! are wrapped in `AgentEvent::Subagent { id, inner }` by a forwarder task
//! and streamed to the main channel; the forwarder also reports the final
//! outcome (text / cancelled / failed) over a oneshot.
//!
//! Depth limit: no subagent toolset contains `agent`, so a subagent
//! structurally cannot spawn a subagent.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::Config;
use crate::history_guard::HistoryGuard;
use crate::hooks::HookRegistry;
use crate::provider::Provider;
use crate::session::{AgentMessage, ContentBlock};
use crate::skills::Skill;
use crate::tools::rtk::RtkState;
use crate::tools::{CancelGuard, ToolDefinition, ToolHandler, ToolOutput, ToolRegistry};
use crate::tui::AbortReason;
use crate::tui::AgentEvent;

use super::run_agent_with_snapshot;

#[cfg(test)]
use super::run_agent_with_snapshot_with_provider;

/// Step backstop for a subagent run: a safety net against a true infinite
/// loop, not a workload budget. The subagent runs until it finishes, compacts,
/// or errors like the main agent; the loop detector and compaction are the
/// real governors. This only trips on a pathological loop the detector's
/// window misses, and the card shows `(step limit)` so the cause is visible.
pub const SUBAGENT_MAX_STEPS: u32 = 500;

/// A built-in subagent definition.
#[derive(Debug, Clone, Copy)]
pub struct Subagent {
    /// Stable name (the `agent` tool's `agent` argument).
    pub name: &'static str,
    /// One-line purpose (shown in the TUI subagent card).
    pub description: &'static str,
    /// Tool names allowed in the child's filtered registry.
    pub toolset: &'static [&'static str],
    /// The child's system prompt.
    pub system_prompt: &'static str,
}

/// The two built-in subagents.
pub const BUILT_IN_SUBAGENTS: &[Subagent] = &[
    Subagent {
        name: "review",
        description: "Systematic code review; writes a report to the path the task names",
        toolset: &[
            "read",
            "bash",
            "write",
            "edit",
            "activate_skill",
            "grep",
            "find",
            "ls",
        ],
        system_prompt: "You are a code review agent. Activate the `review` skill and run \
                        it for the scope in the task, following its process exactly. Write \
                        only to the report file the task names (the review skill resolves \
                        the path, defaulting to `docs/reviews/` when the task names none) \
                        and the `docs/reviews/.active_report` pointer the skill requires — \
                        never modify source. On completion return a concise summary \
                        (severity counts + top issues) and the report path.",
    },
    Subagent {
        name: "research",
        description: "Third-party API verification and codebase how/where questions",
        toolset: &["read", "bash", "grep", "find", "ls"],
        system_prompt: "You are a dependency-research agent. Verify third-party API \
                        questions by reading the actual source: package registry caches and \
                        local repos (e.g. the cargo registry `src` cache, the Maven `.m2` \
                        repository, the npm cache), and inspecting or decompiling binary \
                        artifacts (jars, class files) when source is unavailable. Pin every \
                        claim to the exact version in the project's manifest/lockfile. Also \
                        answer codebase how/where questions by reading files and running \
                        read-only shell commands (`ls`, `rg`, `find`, `git log`/`show`). \
                        Never modify files. Return a concise, structured answer: the API \
                        signatures or behavior found, the version and source location they \
                        were verified against, and any caveat (version drift, deprecation, \
                        platform differences). If the artifact is not in the local cache, \
                        say so and state what you checked.",
    },
];

/// Look up a built-in subagent by name.
#[must_use]
pub fn find_subagent(name: &str) -> Option<&'static Subagent> {
    BUILT_IN_SUBAGENTS.iter().find(|s| s.name == name)
}

/// Build a `ToolRegistry` containing only the subagent's allowed tools.
///
/// Unknown tool names in the toolset are skipped (never an error) so a
/// definition can reference a tool that is not registered in the parent.
#[must_use]
pub fn build_filtered_registry(full: &ToolRegistry, subagent: &Subagent) -> ToolRegistry {
    let mut tools = HashMap::new();
    let mut definitions = Vec::new();
    for name in subagent.toolset {
        if let Some(handler) = full.tools.get(*name) {
            tools.insert((*name).to_string(), handler.clone());
        }
        if let Some(def) = full.definitions.iter().find(|d| &d.name == name) {
            definitions.push(def.clone());
        }
    }
    ToolRegistry { tools, definitions }
}

/// The `agent` tool.
///
/// Registered in the main registry so the LLM sees it in the tool list, but
/// intercepted in `execute_tool_call` before registry execution — `execute`
/// is never called.
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentTool;

#[async_trait]
impl ToolHandler for AgentTool {
    async fn execute(
        &self,
        _args: serde_json::Value,
        _cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        _cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        anyhow::bail!("agent tool is intercepted in the agent loop")
    }
}

impl ToolDefinition for AgentTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "agent".to_string(),
            "Delegate a focused task to a subagent that runs in an isolated context and \
             streams its work live into the conversation. `review` — systematic code review \
             via the review skill; writes a report to the path the task names. `research` — \
             third-party API verification (registry caches, decompilation) and codebase \
             how/where questions; read-only. The subagent has no context beyond `task` — \
             for `review`, name the report path in the task or the report defaults to \
             `docs/reviews/`."
                .to_string(),
            json!({
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "string",
                        "enum": ["review", "research"],
                        "description": "Which built-in subagent to run"
                    },
                    "task": {
                        "type": "string",
                        "description": "The task for the subagent, with all context it needs"
                    }
                },
                "required": ["agent", "task"]
            }),
        )
    }
}

/// Outcome of a finished subagent run (reported over the oneshot).
#[derive(Debug)]
pub enum SubagentOutcome {
    /// Completed; `text` is the final answer (may be empty for a
    /// reasoning-only run). `step_limited` is `true` when the step budget
    /// was exhausted (the text is a partial answer).
    Completed { text: String, step_limited: bool },
    /// Cancelled by the user (Esc routed to the child).
    Cancelled,
    /// Failed with an error message.
    Failed { error: String },
}

/// Handle to a spawned subagent.
#[derive(Debug)]
pub struct SubagentHandle {
    /// The child agent task (and its event forwarder).
    pub task: tokio::task::JoinHandle<()>,
    /// Resolves when the child finishes.
    pub outcome: oneshot::Receiver<SubagentOutcome>,
    /// The child's cancel channel. Esc is routed here by the TUI while the
    /// subagent is active; the parent's cancel channel is untouched.
    pub cancel: watch::Sender<bool>,
}

/// Spawn the child agent loop for a subagent.
///
/// The child runs `run_agent_with_snapshot` with:
/// - a fresh context (its system prompt only) and `task` as the first user
///   message,
/// - a filtered `ToolRegistry` for its toolset,
/// - a fresh `HookRegistry` (no directory or skill hooks),
/// - its own cancel channel (returned in the handle).
///
/// A forwarder task wraps every child event in `AgentEvent::Subagent { id,
/// inner }` and streams it to the main channel. It also tracks the last
/// text-bearing `SaveAssistantMessage` and reports the outcome over the
/// oneshot when the child's `Done` event arrives.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "spawn takes the full child context; a struct would hide the data flow"
)]
pub fn spawn_subagent(
    subagent: &Subagent,
    task: &str,
    config: Config,
    cwd: std::path::PathBuf,
    full_registry: &ToolRegistry,
    skills: Vec<Skill>,
    tx: mpsc::Sender<AgentEvent>,
    rtk_state: RtkState,
    subagent_id: String,
    max_steps: Option<u32>,
    // Test-only: inject a provider instead of building one from config.
    #[cfg_attr(
        not(test),
        allow(unused_variables, reason = "production never injects a provider")
    )]
    provider_override: Option<Provider>,
) -> SubagentHandle {
    let registry = build_filtered_registry(full_registry, subagent);
    // Build the child's system prompt the same way the main agent's is
    // built: the subagent's static role prompt plus AGENTS.md and the
    // `<available_skills>` block. Without the skills list the child cannot
    // discover skills at all (e.g. the review subagent skipping guideline
    // skills because it cannot see them), even though `activate_skill` is
    // in its toolset and `skills` is passed for activation lookups.
    let (system_prompt, _load_error) = super::build_system_prompt_with_agents_md(&cwd, &skills);
    let system_prompt = format!("{}\n\n{}", subagent.system_prompt, system_prompt);
    let context = vec![AgentMessage::system(system_prompt)];
    let task = task.to_string();
    let (child_tx, mut child_rx) = mpsc::channel::<AgentEvent>(256);
    let (cancel, cancel_rx) = watch::channel(false);
    let (outcome_tx, outcome_rx) = oneshot::channel::<SubagentOutcome>();

    // Forwarder: wrap child events, track the final text, report the outcome.
    let forwarder_tx = tx;
    let forwarder_id = subagent_id.clone();
    let forwarder = tokio::spawn(async move {
        let mut last_text = String::new();
        let mut step_limited = false;
        let mut skip_next_text = false;
        let mut outcome: Option<SubagentOutcome> = None;
        while let Some(event) = child_rx.recv().await {
            if let AgentEvent::StepLimitReached = &event {
                step_limited = true;
                // The step-limit note that follows is transcript display,
                // not the partial answer — don't let it overwrite it.
                skip_next_text = true;
            }
            if let AgentEvent::SaveAssistantMessage { content, .. } = &event {
                if skip_next_text {
                    skip_next_text = false;
                } else if let Some(text) = final_text(content) {
                    last_text = text;
                }
            }
            if let AgentEvent::Done(result) = &event {
                outcome = Some(match result {
                    Ok(()) => SubagentOutcome::Completed {
                        text: last_text.clone(),
                        step_limited,
                    },
                    Err(AbortReason::UserCancelled) => SubagentOutcome::Cancelled,
                    // `RetriesExhausted` is set only by `handle_retry` on
                    // exhaustion — label it structurally so the parent model can
                    // distinguish a transient failure (worth re-invoking) from a
                    // genuine one, without string-sniffing the message.
                    Err(AbortReason::RetriesExhausted(msg)) => SubagentOutcome::Failed {
                        error: format!("Subagent failed after exhausted retries: {msg}"),
                    },
                    Err(e) => SubagentOutcome::Failed {
                        error: format!("Subagent failed: {e}"),
                    },
                });
            }
            let wrapped = AgentEvent::Subagent {
                id: forwarder_id.clone(),
                inner: Box::new(event),
            };
            if forwarder_tx.send(wrapped).await.is_err() {
                break; // main channel closed (TUI shutdown)
            }
        }
        let _ = outcome_tx.send(outcome.unwrap_or(SubagentOutcome::Failed {
            error: "Subagent failed: subagent exited without a result".to_string(),
        }));
    });

    let agent_task = tokio::spawn(async move {
        if let Some(provider) = provider_override {
            #[cfg(test)]
            run_agent_with_snapshot_with_provider(
                provider,
                context,
                task,
                config,
                cwd,
                registry,
                HookRegistry::new(),
                skills,
                child_tx,
                cancel_rx,
                rtk_state,
                Arc::new(Mutex::new(HistoryGuard::new())),
                max_steps,
                Some(subagent_id.clone()),
            )
            .await;
            #[cfg(not(test))]
            let _ = provider; // production never injects a provider
            return;
        }
        run_agent_with_snapshot(
            context,
            task,
            config,
            cwd,
            registry,
            HookRegistry::new(),
            skills,
            child_tx,
            cancel_rx,
            rtk_state,
            Arc::new(Mutex::new(HistoryGuard::new())),
            max_steps,
            Some(subagent_id.clone()),
        )
        .await;
    });

    // Join both: the forwarder must outlive the agent task (it drains the
    // child channel to the close, including the final `Done`).
    let task = tokio::spawn(async move {
        if let Err(e) = agent_task.await {
            tracing::error!(error = %e, "subagent task panicked");
        }
        if let Err(e) = forwarder.await {
            tracing::error!(error = %e, "subagent forwarder panicked");
        }
    });

    SubagentHandle {
        task,
        outcome: outcome_rx,
        cancel,
    }
}

/// Extract the visible text from an assistant message's content blocks, if
/// any text block is present.
pub(crate) fn final_text(blocks: &[ContentBlock]) -> Option<String> {
    let text: String = blocks
        .iter()
        .filter_map(|b| {
            if let ContentBlock::Text { text } = b {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}
