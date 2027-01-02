//! Round-trip parity harness: messages built live through the public
//! builders must match, field-for-field and rendered cell-for-cell at
//! width 80, the messages `SessionDisplayAdapter` rebuilds from the
//! JSON-round-tripped entries (R-3, R-5).

use crate::agent::token_estimation::TokenEstimator;
use crate::hooks::HookEvent;
use crate::session::display_adapter::SessionDisplayAdapter;
use crate::session::{AgentMessage, ContentBlock, DisplayKind, SessionEntry};
use crate::tui::hook_display::HookDisplay;
use crate::tui::messages::tool_call::build_tool_call_variant;
use crate::tui::messages::tool_call::{SubagentStatus, SubagentToolCall};
use crate::tui::messages::{
    AssistantMessage, ChatMessage, CompactionMessage, HookMessage, SkillActivationMessage,
    ThinkingMessage, ToolCallMessage, UserMessage,
};
use crate::tui::theme::Theme;
use crate::tui::thinking_display::ThinkingDisplay;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

const WIDTH: usize = 80;
const THINKING_MAX_LINES: usize = 10;

fn tool_entry(
    id: &str,
    name: &str,
    args: serde_json::Value,
    result: &str,
    has_error: bool,
    cancelled: bool,
) -> SessionEntry {
    SessionEntry::new_message(
        None,
        AgentMessage::tool_with_flags(
            id.to_string(),
            name.to_string(),
            args,
            result.to_string(),
            Vec::new(),
            has_error,
            cancelled,
            None,
        ),
    )
}

fn live_tool(
    name: &str,
    args: serde_json::Value,
    result: &str,
    has_error: bool,
    cancelled: bool,
    expanded: bool,
) -> ChatMessage {
    ChatMessage::ToolCall(ToolCallMessage {
        variant: build_tool_call_variant(
            name,
            result,
            has_error,
            cancelled,
            Some(args),
            None,
            expanded,
        ),
    })
}

fn round_trip(entries: Vec<SessionEntry>) -> Vec<SessionEntry> {
    let value = serde_json::to_value(&entries).expect("entries serialize");
    serde_json::from_value(value).expect("entries deserialize")
}

fn message_height(msg: &ChatMessage, hook_display: HookDisplay) -> usize {
    msg.height(
        WIDTH,
        ThinkingDisplay::Collapsed,
        THINKING_MAX_LINES,
        hook_display,
        &Theme::gh_dark(),
        &TokenEstimator::heuristic(),
    )
}

fn rendered_cells(
    msg: &ChatMessage,
    hook_display: HookDisplay,
) -> Vec<(String, Color, Color, Modifier)> {
    let height = message_height(msg, hook_display);
    let area = Rect::new(0, 0, WIDTH as u16, height as u16);
    let mut buf = Buffer::empty(area);
    msg.render_into(
        area,
        ThinkingDisplay::Collapsed,
        THINKING_MAX_LINES,
        hook_display,
        &mut buf,
        &Theme::gh_dark(),
        false,
        &TokenEstimator::heuristic(),
    );
    buf.content
        .iter()
        .map(|c| (c.symbol().to_string(), c.fg, c.bg, c.modifier))
        .collect()
}

/// Build `live` through the public builders, mirroring the assignments
/// `agent_events` makes on `ToolCallDone`/`SaveAssistantMessage` (`result`,
/// `status`, `prompt_tokens`, `context_window`), JSON round-trip `entries`,
/// rebuild with the adapter, and assert field and rendered parity.
/// Derivation sources: the adapter takes name/status from the parent
/// `Tool` entry, `task/result/prompt_tokens` from the tagged block, and
/// `context_window` from the session header — the live side mirrors each.
/// `height()` is pinned independently by the height tests in
/// `tool_call/*_tests.rs` and `display_adapter_tests.rs`; here the
/// explicit height equality below pins live == rebuilt.
fn assert_parity(
    entries: Vec<SessionEntry>,
    live: Vec<ChatMessage>,
    hook_display: HookDisplay,
    expanded: bool,
) {
    let rebuilt = SessionDisplayAdapter::new(expanded)
        .with_hook_display(hook_display)
        .build_messages(&round_trip(entries));
    assert_eq!(
        live.len(),
        rebuilt.len(),
        "message count differs: live {live:?} vs rebuilt {rebuilt:?}"
    );
    for (live_msg, rebuilt_msg) in live.iter().zip(&rebuilt) {
        assert_eq!(
            format!("{live_msg:?}"),
            format!("{rebuilt_msg:?}"),
            "field parity"
        );
        assert_eq!(
            message_height(live_msg, hook_display),
            message_height(rebuilt_msg, hook_display),
            "height parity"
        );
        assert_eq!(
            rendered_cells(live_msg, hook_display),
            rendered_cells(rebuilt_msg, hook_display),
            "rendered parity"
        );
    }
}

#[test]
fn user_assistant_and_thinking_round_trip() {
    let entries = vec![
        SessionEntry::new_message(None, AgentMessage::user("hello".to_string())),
        SessionEntry::new_message(
            None,
            AgentMessage::assistant_with_blocks(
                vec![
                    ContentBlock::Thinking {
                        thinking: "pondering".to_string(),
                    },
                    ContentBlock::Text {
                        text: "the answer".to_string(),
                    },
                ],
                None,
            ),
        ),
    ];
    let live = vec![
        ChatMessage::User(UserMessage {
            content: "hello".to_string(),
        }),
        ChatMessage::Thinking(ThinkingMessage {
            reasoning: "pondering".to_string(),
        }),
        ChatMessage::Assistant(AssistantMessage {
            content: "the answer".to_string(),
        }),
    ];
    assert_parity(entries, live, HookDisplay::Minimal, false);
}

#[test]
fn dedicated_and_fallback_tools_round_trip() {
    let fixtures: Vec<(&str, serde_json::Value, &str, bool, bool)> = vec![
        (
            "bash",
            serde_json::json!({"command": "cargo test"}),
            "ok",
            false,
            false,
        ),
        (
            "read",
            serde_json::json!({"path": "src/main.rs"}),
            "file contents",
            false,
            false,
        ),
        (
            "write",
            serde_json::json!({"path": "out.txt", "content": "hello"}),
            "wrote",
            false,
            false,
        ),
        (
            "edit",
            serde_json::json!({"path": "src/main.rs", "edits": [{"oldText": "a", "newText": "b"}]}),
            "edited",
            false,
            false,
        ),
        (
            "bash",
            serde_json::json!({"command": "cargo test"}),
            "boom",
            true,
            false,
        ),
        (
            "bash",
            serde_json::json!({"command": "cargo test"}),
            "partial",
            false,
            true,
        ),
        (
            "custom_tool",
            serde_json::json!({"foo": "bar"}),
            "custom output",
            false,
            false,
        ),
        (
            "read",
            serde_json::json!({"path": "src/main.rs"}),
            "missing",
            true,
            false,
        ),
        (
            "write",
            serde_json::json!({"path": "out.txt", "content": "hello"}),
            "partial",
            false,
            true,
        ),
        (
            "edit",
            serde_json::json!({"path": "src/main.rs", "edits": [{"oldText": "a", "newText": "b"}]}),
            "not found",
            true,
            false,
        ),
        (
            "write",
            serde_json::json!({"path": "out.txt", "content": "hello"}),
            "denied",
            true,
            false,
        ),
        (
            "custom_tool",
            serde_json::json!({"foo": "bar"}),
            "custom output",
            false,
            true,
        ),
    ];
    let entries: Vec<SessionEntry> = fixtures
        .iter()
        .enumerate()
        .map(|(i, (name, args, result, has_error, cancelled))| {
            tool_entry(
                &format!("call-{i}"),
                name,
                args.clone(),
                result,
                *has_error,
                *cancelled,
            )
        })
        .collect();
    let live: Vec<ChatMessage> = fixtures
        .iter()
        .map(|(name, args, result, has_error, cancelled)| {
            live_tool(name, args.clone(), result, *has_error, *cancelled, false)
        })
        .collect();
    assert_parity(entries, live, HookDisplay::Minimal, false);
}

#[test]
fn bash_rtk_original_round_trips() {
    let args = serde_json::json!({"command": "git status"});
    let entries = vec![SessionEntry::new_message(
        None,
        AgentMessage::tool_with_flags(
            "call-rtk".to_string(),
            "bash".to_string(),
            args.clone(),
            "rewritten output".to_string(),
            Vec::new(),
            false,
            false,
            Some("git status".to_string()),
        ),
    )];
    let live = vec![ChatMessage::ToolCall(ToolCallMessage {
        variant: build_tool_call_variant(
            "bash",
            "rewritten output",
            false,
            false,
            Some(args),
            Some("git status".to_string()),
            false,
        ),
    })];
    assert_parity(entries, live, HookDisplay::Minimal, false);
}

#[test]
fn hook_box_round_trips_under_every_display_mode() {
    for hook_display in [HookDisplay::Hidden, HookDisplay::Minimal, HookDisplay::Full] {
        let entries = vec![SessionEntry::new_display(
            None,
            DisplayKind::Hook {
                event: HookEvent::PostToolUse,
                hook_name: "guard.sh".to_string(),
                success: true,
                stdout: "add your entry to progress.md".to_string(),
                stderr: String::new(),
                tool_name: None,
            },
        )];
        let live = if hook_display == HookDisplay::Hidden {
            Vec::new()
        } else {
            vec![ChatMessage::Hook(HookMessage {
                event: HookEvent::PostToolUse,
                hook_name: "guard.sh".to_string(),
                success: true,
                stdout: "add your entry to progress.md".to_string(),
                stderr: String::new(),
                tool_name: None,
            })]
        };
        assert_parity(entries, live, hook_display, false);
    }
}

#[test]
fn skill_activation_and_compaction_round_trip() {
    let mut compaction = SessionEntry::new_compaction_with_count(
        None,
        "summary".to_string(),
        "entry-1".to_string(),
        100,
        3,
    );
    if let SessionEntry::Compaction { tokens_saved, .. } = &mut compaction {
        *tokens_saved = 42;
    }
    let entries = vec![
        SessionEntry::new_display(
            None,
            DisplayKind::SkillActivation {
                skill_name: "refine".to_string(),
            },
        ),
        compaction,
    ];
    let live = vec![
        ChatMessage::SkillActivation(SkillActivationMessage {
            skill_name: "refine".to_string(),
        }),
        ChatMessage::Compaction(CompactionMessage {
            tokens_saved: 42,
            message_count: 3,
        }),
    ];
    assert_parity(entries, live, HookDisplay::Minimal, false);
}

#[test]
fn spawned_subagent_round_trips_as_one_card() {
    let entries = vec![
        SessionEntry::new_session(
            "sess-1".to_string(),
            "2026-12-30T00:00:00Z".to_string(),
            "/tmp".to_string(),
            "model".to_string(),
            123_456,
        ),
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
            AgentMessage::assistant(
                "the answer".to_string(),
                String::new(),
                Vec::new(),
                Some(crate::session::Usage {
                    prompt_tokens: 123,
                    completion_tokens: 0,
                    total_tokens: 123,
                }),
            ),
        ),
        tool_entry(
            "call-1",
            "agent",
            serde_json::json!({"agent": "review", "task": "review the diff"}),
            "the answer",
            false,
            false,
        ),
    ];
    let mut card = SubagentToolCall::new("call-1", "review", "review the diff", 123_456);
    card.status = SubagentStatus::Done;
    card.result = Some("the answer".to_string());
    card.prompt_tokens = 123;
    let live = vec![ChatMessage::ToolCall(ToolCallMessage {
        variant: crate::tui::messages::tool_call::ToolCallVariant::Subagent(card),
    })];
    assert_parity(entries, live, HookDisplay::Minimal, false);
}

#[test]
fn unspawned_agent_round_trips_as_subagent_card() {
    let entries = vec![
        SessionEntry::new_session(
            "sess-1".to_string(),
            "2026-12-30T00:00:00Z".to_string(),
            "/tmp".to_string(),
            "model".to_string(),
            123_456,
        ),
        tool_entry(
            "call-9",
            "agent",
            serde_json::json!({"agent": "review", "task": "review the diff"}),
            "Error: unknown agent 'nope'.",
            true,
            false,
        ),
    ];
    let mut card = SubagentToolCall::new("call-9", "review", "review the diff", 123_456);
    card.status = SubagentStatus::Error;
    card.result = Some("Error: unknown agent 'nope'.".to_string());
    let live = vec![ChatMessage::ToolCall(ToolCallMessage {
        variant: crate::tui::messages::tool_call::ToolCallVariant::Subagent(card),
    })];
    assert_parity(entries, live, HookDisplay::Minimal, false);
}

#[test]
fn expanded_tool_round_trips() {
    let long_output: String = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let args = serde_json::json!({"command": "cargo test"});
    let entries = vec![tool_entry(
        "call-long",
        "bash",
        args.clone(),
        &long_output,
        false,
        false,
    )];
    let live = vec![live_tool("bash", args, &long_output, false, false, true)];
    assert_parity(entries, live, HookDisplay::Minimal, true);
}

#[test]
fn intercepted_tools_contribute_no_message() {
    let names = [
        "plan_init",
        "plan_resolve",
        "plan_check",
        "plan_attest",
        "plan_set_active",
        "activate_skill",
    ];
    let mut entries: Vec<SessionEntry> = vec![SessionEntry::new_message(
        None,
        AgentMessage::user("do the thing".to_string()),
    )];
    for (i, name) in names.iter().enumerate() {
        entries.push(tool_entry(
            &format!("call-{i}"),
            name,
            serde_json::json!({}),
            "result",
            false,
            false,
        ));
    }
    let live = vec![ChatMessage::User(UserMessage {
        content: "do the thing".to_string(),
    })];
    assert_parity(entries, live, HookDisplay::Minimal, false);
}
