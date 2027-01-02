//! Tests for `SessionDisplayAdapter` — display-entry replay (R-4/R-5),
//! tool outcome flags (R-6/R-7), and the reloaded subagent card (R-1).

use ratatui_md::HeightAware;

use super::SessionEntry;
use super::display_adapter::SessionDisplayAdapter;
use crate::hooks::HookEvent;
use crate::session::{AgentMessage, DisplayKind};
use crate::tui::messages::ChatMessage;
use crate::tui::messages::tool_call::{SubagentStatus, ToolCallVariant};
use crate::tui::theme::Theme;

fn user_entry(content: &str) -> SessionEntry {
    SessionEntry::new_message(None, AgentMessage::user(content.to_string()))
}

fn hook_display_entry(event: HookEvent, name: &str, stdout: &str) -> SessionEntry {
    SessionEntry::new_display(
        None,
        DisplayKind::Hook {
            event,
            hook_name: name.to_string(),
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
            tool_name: None,
        },
    )
}

// ---------------------------------------------------------------------------
// Display entries: hook boxes and skill banners (R-4)
// ---------------------------------------------------------------------------

#[test]
fn hook_display_entry_renders_as_hook_box() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![hook_display_entry(
        HookEvent::PostToolUse,
        "guard.sh",
        "add your entry to progress.md",
    )];

    let messages = adapter.build_messages(&entries);

    assert_eq!(messages.len(), 1);
    match &messages[0] {
        ChatMessage::Hook(hook) => {
            assert_eq!(hook.event, HookEvent::PostToolUse);
            assert_eq!(hook.hook_name, "guard.sh");
            assert_eq!(hook.stdout, "add your entry to progress.md");
            assert!(hook.success);
            assert_eq!(hook.stderr, "");
            assert!(hook.tool_name.is_none());
        }
        other => panic!("expected Hook message, got {other:?}"),
    }
}

#[test]
fn display_entries_render_in_file_order() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        hook_display_entry(HookEvent::PreToolUse, "a.sh", "body A"),
        SessionEntry::new_display(
            None,
            DisplayKind::SkillActivation {
                skill_name: "refine".to_string(),
            },
        ),
        hook_display_entry(HookEvent::PostToolUse, "b.sh", "body B"),
    ];

    let messages = adapter.build_messages(&entries);

    assert_eq!(messages.len(), 3);
    match &messages[0] {
        ChatMessage::Hook(hook) => assert_eq!(hook.hook_name, "a.sh"),
        other => panic!("expected Hook, got {other:?}"),
    }
    match &messages[1] {
        ChatMessage::SkillActivation(skill) => assert_eq!(skill.skill_name, "refine"),
        other => panic!("expected SkillActivation, got {other:?}"),
    }
    match &messages[2] {
        ChatMessage::Hook(hook) => {
            assert_eq!(hook.hook_name, "b.sh");
            assert_eq!(hook.stdout, "body B");
        }
        other => panic!("expected Hook, got {other:?}"),
    }
}

#[test]
fn plain_user_message_untouched() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![user_entry("just a normal user message")];

    let messages = adapter.build_messages(&entries);

    assert_eq!(messages.len(), 1);
    match &messages[0] {
        ChatMessage::User(user) => assert_eq!(user.content, "just a normal user message"),
        other => panic!("expected User message, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Compaction entries (R-5)
// ---------------------------------------------------------------------------

#[test]
fn compaction_entry_renders_as_notification() {
    let adapter = SessionDisplayAdapter::new(false);
    let mut entry = SessionEntry::new_compaction(None, "summary".to_string(), String::new(), 1234);
    // The persisted savings (M-1): apply_compaction writes
    // tokens_before - tokens_after; the adapter replays it verbatim.
    if let SessionEntry::Compaction { tokens_saved, .. } = &mut entry {
        *tokens_saved = 1000;
    }

    let messages = adapter.build_messages(&[entry]);

    assert_eq!(messages.len(), 1);
    match &messages[0] {
        ChatMessage::Compaction(compaction) => {
            assert_eq!(compaction.tokens_saved, 1000);
        }
        other => panic!("expected Compaction message, got {other:?}"),
    }
}

#[test]
fn subagent_compaction_entry_is_not_rendered_standalone() {
    let adapter = SessionDisplayAdapter::new(false);
    // A subagent compaction belongs to the collapsed card, not the main flow.
    let entries = vec![
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::user("subtask".to_string()),
        ),
        SessionEntry::new_subagent_compaction(
            "call-1".to_string(),
            None,
            "summary".to_string(),
            String::new(),
            500,
        ),
    ];

    let messages = adapter.build_messages(&entries);

    assert_eq!(
        messages.len(),
        1,
        "only the subagent card, no standalone notice"
    );
    assert!(matches!(messages[0], ChatMessage::ToolCall(_)));
}

// ---------------------------------------------------------------------------
// Tool outcome flags (R-6/R-7)
// ---------------------------------------------------------------------------

fn tool_entry(
    tool_name: &str,
    result: &str,
    has_error: bool,
    cancelled: bool,
    rtk_original: Option<String>,
) -> SessionEntry {
    SessionEntry::new_message(
        None,
        AgentMessage::tool_with_flags(
            "call-x".to_string(),
            tool_name.to_string(),
            serde_json::json!({"command": "ls"}),
            result.to_string(),
            Vec::new(),
            has_error,
            cancelled,
            rtk_original,
        ),
    )
}

#[test]
fn errored_tool_reloads_with_error_marker() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry("bash", "boom", true, false, None)];

    let messages = adapter.build_messages(&entries);

    assert_eq!(messages.len(), 1);
    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Bash(bash) = &card.variant else {
        panic!("expected a bash card");
    };
    assert!(bash.has_error);
    assert!(!bash.cancelled);
}

#[test]
fn cancelled_tool_reloads_with_cancelled_marker() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry("bash", "partial", false, true, None)];

    let messages = adapter.build_messages(&entries);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Bash(bash) = &card.variant else {
        panic!("expected a bash card");
    };
    assert!(!bash.has_error);
    assert!(bash.cancelled);
}

#[test]
fn rtk_original_reloads_on_bash_card() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry(
        "bash",
        "rewritten output",
        false,
        false,
        Some("git status".to_string()),
    )];

    let messages = adapter.build_messages(&entries);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Bash(bash) = &card.variant else {
        panic!("expected a bash card");
    };
    assert_eq!(bash.rtk_original.as_deref(), Some("git status"));
}

// ---------------------------------------------------------------------------
// Subagent card rebuild on reload (R-1)
// ---------------------------------------------------------------------------

/// A parent `agent` Tool entry + a tagged subagent block rebuild as ONE card
/// with the real name, task, and status — and no duplicate generic tool card.
#[test]
fn subagent_card_shows_real_name_task_and_status() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        SessionEntry::new_message(
            None,
            AgentMessage::assistant(
                String::new(),
                String::new(),
                vec![crate::session::ToolCall {
                    id: "call-1".to_string(),
                    name: "agent".to_string(),
                    arguments: serde_json::json!({"agent": "review", "task": "review the diff"}),
                }],
                None,
            ),
        ),
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::user("review the diff".to_string()),
        ),
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::assistant("the answer".to_string(), String::new(), Vec::new(), None),
        ),
        tool_entry_with_args(
            "call-1",
            "agent",
            serde_json::json!({"agent": "review", "task": "review the diff"}),
            "the answer",
            false,
            false,
        ),
    ];

    let messages = adapter.build_messages(&entries);
    assert_eq!(
        messages.len(),
        1,
        "one subagent card, no duplicate tool card"
    );

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };

    assert_eq!(sub.id, "call-1");
    assert_eq!(sub.name, "review");
    assert_eq!(sub.status, SubagentStatus::Done);
    assert_eq!(sub.result.as_deref(), Some("the answer"));
    assert!(sub.task.contains("review the diff"));
}

#[test]
fn cancelled_subagent_reloads_as_cancelled() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::user("subtask".to_string()),
        ),
        tool_entry_with_args(
            "call-1",
            "agent",
            serde_json::json!({"agent": "review", "task": "review the diff"}),
            "Subagent cancelled by user.",
            false,
            true,
        ),
    ];

    let messages = adapter.build_messages(&entries);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert_eq!(sub.status, SubagentStatus::Cancelled);
}

#[test]
fn errored_subagent_reloads_as_error() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::user("subtask".to_string()),
        ),
        tool_entry_with_args(
            "call-1",
            "agent",
            serde_json::json!({"agent": "review", "task": "review the diff"}),
            "provider exploded",
            true,
            false,
        ),
    ];

    let messages = adapter.build_messages(&entries);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert_eq!(sub.status, SubagentStatus::Error);
}

#[test]
fn step_limited_subagent_reloads_with_marker() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::user("subtask".to_string()),
        ),
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::assistant(
                "[Step limit reached — the subagent stopped here with a partial answer.]"
                    .to_string(),
                String::new(),
                Vec::new(),
                None,
            ),
        ),
    ];

    let messages = adapter.build_messages(&entries);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert!(sub.step_limited);
}

/// A subagent block with a tagged `Compaction` entry inserted mid-block
/// (R-11) still rebuilds as ONE card: the walk skips the compaction entry,
/// and the card's result is the post-cut final text.
#[test]
fn compacted_subagent_rebuilds_as_single_card() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::user("subtask".to_string()),
        ),
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::assistant(
                "stale pre-cut answer".to_string(),
                String::new(),
                Vec::new(),
                None,
            ),
        ),
        SessionEntry::new_subagent_compaction(
            "call-1".to_string(),
            None,
            "summary".to_string(),
            String::new(),
            500,
        ),
        SessionEntry::new_subagent_message(
            "call-1".to_string(),
            None,
            AgentMessage::assistant(
                "the final answer".to_string(),
                String::new(),
                Vec::new(),
                None,
            ),
        ),
    ];

    let messages = adapter.build_messages(&entries);
    assert_eq!(messages.len(), 1, "one card, not two");

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert_eq!(sub.id, "call-1");
    assert_eq!(sub.result.as_deref(), Some("the final answer"));
}

/// A subagent block with no parent Tool entry (quit mid-run / loop cut)
/// degrades gracefully: generic name, `done` status, no crash.
#[test]
fn subagent_without_parent_entry_degrades_gracefully() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![SessionEntry::new_subagent_message(
        "call-2".to_string(),
        None,
        AgentMessage::user("subtask".to_string()),
    )];

    let messages = adapter.build_messages(&entries);
    assert_eq!(messages.len(), 1);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };

    assert_eq!(sub.name, "subagent");
    assert_eq!(sub.status, SubagentStatus::Done);
    assert_eq!(sub.result, None);
}

/// An `agent` call that failed before spawning (no tagged entries) rebuilds
/// as a Subagent card from the parent entry alone (R-4).
#[test]
fn unspawned_agent_call_rebuilds_as_subagent_card() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry_with_args(
        "call-9",
        "agent",
        serde_json::json!({"agent": "review", "task": "review the diff"}),
        "Error: unknown agent 'nope'.",
        true,
        false,
    )];

    let messages = adapter.build_messages(&entries);
    assert_eq!(messages.len(), 1);

    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert_eq!(sub.id, "call-9");
    assert_eq!(sub.name, "review");
    assert_eq!(sub.task, "review the diff");
    assert_eq!(sub.status, SubagentStatus::Error);
    assert_eq!(sub.result.as_deref(), Some("Error: unknown agent 'nope'."));
    assert!(sub.transcript.is_empty());
}

#[test]
fn unspawned_agent_call_cancelled_status() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry_with_args(
        "call-10",
        "agent",
        serde_json::json!({"agent": "research", "task": "find docs"}),
        "cancelled",
        false,
        true,
    )];

    let messages = adapter.build_messages(&entries);
    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert_eq!(sub.name, "research");
    assert_eq!(sub.task, "find docs");
    assert_eq!(sub.status, SubagentStatus::Cancelled);
    assert_eq!(sub.result.as_deref(), Some("cancelled"));
}

#[test]
fn unspawned_agent_call_missing_args_degrades() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry_with_args(
        "call-11",
        "agent",
        serde_json::json!({}),
        "done",
        false,
        false,
    )];

    let messages = adapter.build_messages(&entries);
    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    assert_eq!(sub.name, "unknown");
    assert_eq!(sub.task, "");
    assert_eq!(sub.status, SubagentStatus::Done);
    assert_eq!(sub.result.as_deref(), Some("done"));
}

#[test]
fn unspawned_agent_call_empty_args_mirror_live_extraction() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![tool_entry_with_args(
        "call-12",
        "agent",
        serde_json::json!({"agent": "", "task": ""}),
        "",
        false,
        false,
    )];

    let messages = adapter.build_messages(&entries);
    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    let ToolCallVariant::Subagent(sub) = &card.variant else {
        panic!("expected a subagent card");
    };
    // Live `ToolCallStart` extraction keeps empty strings as-is.
    assert_eq!(sub.name, "");
    assert_eq!(sub.task, "");
    assert_eq!(sub.result.as_deref(), Some(""));
}

/// Intercepted tools are persisted for alternation only: resume shows no
/// card for any of them (R-1).
#[test]
fn intercepted_tool_entries_produce_no_card() {
    let adapter = SessionDisplayAdapter::new(false);
    for name in [
        "plan_init",
        "plan_resolve",
        "plan_check",
        "plan_attest",
        "plan_set_active",
        "activate_skill",
    ] {
        let entries = vec![tool_entry_with_args(
            "call-x",
            name,
            serde_json::json!({}),
            "result",
            false,
            false,
        )];
        assert!(
            adapter.build_messages(&entries).is_empty(),
            "{name} must produce no card"
        );
    }
}

fn tool_entry_with_args(
    tool_call_id: &str,
    tool_name: &str,
    tool_arguments: serde_json::Value,
    result: &str,
    has_error: bool,
    cancelled: bool,
) -> SessionEntry {
    SessionEntry::new_message(
        None,
        AgentMessage::tool_with_flags(
            tool_call_id.to_string(),
            tool_name.to_string(),
            tool_arguments,
            result.to_string(),
            Vec::new(),
            has_error,
            cancelled,
            None,
        ),
    )
}

/// The finished body is the full result, unbounded: one wrapped line plus
/// the 2-row header.
#[test]
fn subagent_card_height_is_header_plus_result() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![SessionEntry::new_subagent_message(
        "call-1".to_string(),
        None,
        AgentMessage::assistant("the answer".to_string(), String::new(), Vec::new(), None),
    )];

    let messages = adapter.build_messages(&entries);
    let ChatMessage::ToolCall(card) = &messages[0] else {
        panic!("expected a tool call card");
    };
    assert_eq!(card.height(80, &Theme::gh_dark()), 3);
}

#[test]
fn display_adapter_reprompt_hidden_and_history_preserved() {
    let adapter = SessionDisplayAdapter::new(false);
    let entries = vec![
        user_entry("initial prompt"),
        SessionEntry::new_compaction(None, "summary one".to_string(), "kept-id".to_string(), 100),
        SessionEntry::new_message(
            None,
            AgentMessage::user_reprompt(
                "Continue the current task from where you left off.".to_string(),
            ),
        ),
        SessionEntry::new_message(None, AgentMessage::user("kept prompt".to_string())),
        SessionEntry::new_compaction(None, "summary two".to_string(), "post-id".to_string(), 100),
        SessionEntry::new_message(
            None,
            AgentMessage::user_reprompt("loop recovery prompt".to_string()),
        ),
        SessionEntry::new_message(
            None,
            AgentMessage::user("post-compaction prompt".to_string()),
        ),
    ];

    let messages = adapter.build_messages(&entries);
    let user_texts: Vec<&str> = messages
        .iter()
        .filter_map(|m| match m {
            ChatMessage::User(u) => Some(u.content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        user_texts,
        vec!["initial prompt", "kept prompt", "post-compaction prompt"],
        "re-prompts hidden, genuine history shown in order: {user_texts:?}"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, ChatMessage::Compaction(_)))
            .count(),
        2,
        "one compaction notice per compaction entry"
    );
}
