//! Tests for `src/session/export.rs` — pure renderer, no `App`.

use super::export::{
    ExportOptions, export_dir, proposed_filename, render_export, unique_export_path,
    validate_export_filename,
};
use crate::agent::token_estimation::TokenEstimator;
use crate::image::ImageContent;
use crate::session::{AgentMessage, ContentBlock, RequestTokenUsage, SessionEntry, ToolCall};
use chrono::{DateTime, Utc};
use std::path::PathBuf;

const HEADER_TS: &str = "2026-01-01T10:00:00Z";
const LATER_TS: &str = "2026-01-01T11:30:00Z";
const EXPORTED_AT: &str = "2026-01-02T00:00:00Z";

fn header(id: &str, timestamp: &str, model: &str) -> SessionEntry {
    SessionEntry::Session {
        version: 2,
        id: id.to_string(),
        timestamp: timestamp.to_string(),
        cwd: "/home/user/project".to_string(),
        model: model.to_string(),
        context_window: 32768,
        activated_skills: Vec::new(),
    }
}

fn message_at(timestamp: &str, message: AgentMessage) -> SessionEntry {
    SessionEntry::Message {
        id: "entry".to_string(),
        parent_id: None,
        subagent_id: None,
        timestamp: timestamp.to_string(),
        message,
    }
}

fn user_at(timestamp: &str, content: &str) -> SessionEntry {
    message_at(
        timestamp,
        AgentMessage::User {
            content: content.to_string(),
            reprompt: false,
        },
    )
}

fn assistant_at(timestamp: &str, blocks: Vec<ContentBlock>) -> SessionEntry {
    message_at(timestamp, AgentMessage::assistant_with_blocks(blocks, None))
}

fn tool_call(id: &str, name: &str, arguments: serde_json::Value) -> ContentBlock {
    ContentBlock::ToolCall {
        tool_call: ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments,
        },
    }
}

fn tool_result(id: &str, name: &str, arguments: serde_json::Value, result: &str) -> SessionEntry {
    message_at(
        LATER_TS,
        AgentMessage::tool(
            id.to_string(),
            name.to_string(),
            arguments,
            result.to_string(),
            Vec::new(),
        ),
    )
}

fn render(entries: &[SessionEntry], options: ExportOptions) -> String {
    render_export(
        entries,
        &options,
        &RequestTokenUsage {
            input_tokens: 1234,
            output_tokens: 56,
            estimated: false,
        },
        &TokenEstimator::heuristic(),
        DateTime::parse_from_rfc3339(EXPORTED_AT)
            .unwrap()
            .with_timezone(&Utc),
    )
}

fn collapsed() -> ExportOptions {
    ExportOptions::default()
}

fn expanded() -> ExportOptions {
    ExportOptions {
        expand_thinking: true,
        expand_tool_results: true,
    }
}

// ---------------------------------------------------------------------------
// Header (AC-7)
// ---------------------------------------------------------------------------

#[test]
fn export_header_metadata_duration_and_cumulative() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        user_at(LATER_TS, "hello"),
    ];
    let out = render(&entries, collapsed());
    assert!(out.starts_with("# Session — a1b2c3d4\n"), "{out}");
    assert!(
        out.contains("- Session: a1b2c3d4-0000-0000-0000-000000000000"),
        "{out}"
    );
    assert!(out.contains("- Model: gpt-4"), "{out}");
    assert!(
        out.contains("- Working directory: /home/user/project"),
        "{out}"
    );
    assert!(out.contains("- Started: 2026-01-01T10:00:00Z"), "{out}");
    assert!(out.contains("- Exported: 2026-01-02T00:00:00Z"), "{out}");
    assert!(out.contains("- Duration: 1h 30m"), "{out}");
    assert!(out.contains("- Input tokens: 1234"), "{out}");
    assert!(out.contains("- Output tokens: 56"), "{out}");
}

#[test]
fn export_header_model_from_last_model_change() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        SessionEntry::new_model_change(None, "claude-sonnet".to_string(), 200_000),
        user_at(LATER_TS, "hi"),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("- Model: claude-sonnet"), "{out}");
    assert!(!out.contains("- Model: gpt-4"), "{out}");
}

// ---------------------------------------------------------------------------
// Thinking (AC-5)
// ---------------------------------------------------------------------------

#[test]
fn export_thinking_collapsed_uses_estimator_count() {
    let thinking = "reasoning about the problem";
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![ContentBlock::Thinking {
                thinking: thinking.to_string(),
            }],
        ),
    ];
    let out = render(&entries, collapsed());
    let expected = TokenEstimator::heuristic().estimate_tokens(thinking);
    assert!(
        out.contains(&format!("*Thinking... ({expected} tokens)*")),
        "{out}"
    );
    assert!(
        !out.contains(thinking),
        "collapsed thinking must not leak text: {out}"
    );
}

#[test]
fn export_thinking_expanded_blockquotes_full_reasoning() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![ContentBlock::Thinking {
                thinking: "first line\nsecond line".to_string(),
            }],
        ),
    ];
    let out = render(&entries, expanded());
    assert!(out.contains("### Thinking ("), "{out}");
    assert!(out.contains("> first line"), "{out}");
    assert!(out.contains("> second line"), "{out}");
}

// ---------------------------------------------------------------------------
// Tool calls (AC-6)
// ---------------------------------------------------------------------------

#[test]
fn export_tools_collapsed_tail_shows_last_ten() {
    let result = (0..12)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "bash",
                serde_json::json!({ "command": "seq 12" }),
            )],
        ),
        tool_result(
            "call-1",
            "bash",
            serde_json::json!({ "command": "seq 12" }),
            &result,
        ),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("#### bash: seq 12"), "{out}");
    assert!(out.contains("… (2 lines above)"), "{out}");
    assert!(out.contains("line 11"), "{out}");
    assert!(
        !out.contains("line 0"),
        "collapsed tail must hide early lines: {out}"
    );
}

#[test]
fn export_tools_collapsed_short_shows_all() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "read",
                serde_json::json!({ "path": "src/main.rs" }),
            )],
        ),
        tool_result(
            "call-1",
            "read",
            serde_json::json!({ "path": "src/main.rs" }),
            "one\ntwo\nthree",
        ),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("#### read: src/main.rs"), "{out}");
    assert!(out.contains("one\ntwo\nthree"), "{out}");
    assert!(!out.contains("lines above"), "{out}");
}

#[test]
fn export_tools_expanded_full_result_and_arguments_json() {
    let result = (0..12)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "bash",
                serde_json::json!({ "command": "seq 12" }),
            )],
        ),
        tool_result(
            "call-1",
            "bash",
            serde_json::json!({ "command": "seq 12" }),
            &result,
        ),
    ];
    let out = render(&entries, expanded());
    assert!(
        out.contains("line 0"),
        "expanded shows the full result: {out}"
    );
    assert!(out.contains("**Arguments:**"), "{out}");
    assert!(out.contains("\"command\": \"seq 12\""), "{out}");
    assert!(!out.contains("lines above"), "{out}");
}

#[test]
fn export_tools_header_target_per_tool() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![
                tool_call("c1", "grep", serde_json::json!({ "pattern": "TODO" })),
                tool_call("c2", "mystery", serde_json::json!({ "x": 1 })),
            ],
        ),
        tool_result(
            "c1",
            "grep",
            serde_json::json!({ "pattern": "TODO" }),
            "hit",
        ),
        tool_result("c2", "mystery", serde_json::json!({ "x": 1 }), "done"),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("#### grep: TODO"), "{out}");
    assert!(out.contains("#### mystery"), "{out}");
    assert!(!out.contains("#### mystery:"), "{out}");
}

#[test]
fn export_tools_error_cancelled_and_image_note() {
    let image = ImageContent {
        data: "Zm9v".to_string(),
        mime_type: "image/png".to_string(),
        width: 10,
        height: 10,
    };
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "read",
                serde_json::json!({ "path": "pic.png" }),
            )],
        ),
        message_at(
            LATER_TS,
            AgentMessage::tool_with_flags(
                "call-1".to_string(),
                "read".to_string(),
                serde_json::json!({ "path": "pic.png" }),
                "image".to_string(),
                vec![image],
                true,
                true,
                None,
            ),
        ),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("*⚠ error*"), "{out}");
    assert!(out.contains("*⚠ cancelled*"), "{out}");
    assert!(out.contains("*(image omitted)*"), "{out}");
}

#[test]
fn export_tools_no_result_recorded() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "bash",
                serde_json::json!({ "command": "true" }),
            )],
        ),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("*(no result recorded)*"), "{out}");
}

#[test]
fn export_tools_result_with_fence_uses_indented_block() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "bash",
                serde_json::json!({ "command": "cat f.md" }),
            )],
        ),
        tool_result(
            "call-1",
            "bash",
            serde_json::json!({ "command": "cat f.md" }),
            "before\n```rust\ncode\n```\nafter",
        ),
    ];
    let out = render(&entries, expanded());
    assert!(out.contains("    before"), "{out}");
    assert!(out.contains("    ```rust"), "{out}");
    let bare_fences = out.lines().filter(|line| *line == "```").count();
    assert_eq!(
        bare_fences, 1,
        "only the arguments block's closing fence may be bare: {out}"
    );
}

#[test]
fn export_tools_header_target_first_line_only() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "bash",
                serde_json::json!({ "command": "first line\nsecond line" }),
            )],
        ),
        tool_result(
            "call-1",
            "bash",
            serde_json::json!({ "command": "first line\nsecond line" }),
            "done",
        ),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("#### bash: first line"), "{out}");
    assert!(
        !out.contains("second line"),
        "multi-line target must not split the heading: {out}"
    );
}

#[test]
fn export_tools_arguments_with_fence_use_indented_block() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        assistant_at(
            LATER_TS,
            vec![tool_call(
                "call-1",
                "bash",
                serde_json::json!({ "command": "cat ```f.md```" }),
            )],
        ),
        tool_result(
            "call-1",
            "bash",
            serde_json::json!({ "command": "cat ```f.md```" }),
            "done",
        ),
    ];
    let out = render(&entries, expanded());
    assert!(
        out.contains("    {"),
        "arguments JSON must be indented: {out}"
    );
    assert!(
        !out.contains("```json"),
        "fence-containing JSON must not open a fence: {out}"
    );
}

#[test]
fn export_header_without_header_still_emits_tokens() {
    let entries = vec![user_at(LATER_TS, "hello")];
    let out = render(&entries, collapsed());
    assert!(out.starts_with("# Session export"), "{out}");
    assert!(out.contains("- Input tokens: 1234"), "{out}");
    assert!(out.contains("- Output tokens: 56"), "{out}");
}

// ---------------------------------------------------------------------------
// Scope (AC-4)
// ---------------------------------------------------------------------------

#[test]
fn export_scope_excludes_non_main_entries() {
    let mut subagent = user_at(LATER_TS, "subagent inner secret");
    if let SessionEntry::Message { subagent_id, .. } = &mut subagent {
        *subagent_id = Some("call-1".to_string());
    }
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        user_at(LATER_TS, "visible user"),
        message_at(
            LATER_TS,
            AgentMessage::User {
                content: "reprompt secret".to_string(),
                reprompt: true,
            },
        ),
        subagent,
        message_at(
            LATER_TS,
            AgentMessage::System {
                content: "system secret".to_string(),
            },
        ),
        SessionEntry::Custom {
            custom_type: "token_rate".to_string(),
            data: serde_json::json!({ "tokens": 1 }),
        },
        SessionEntry::Display {
            id: "d".to_string(),
            parent_id: None,
            timestamp: LATER_TS.to_string(),
            kind: crate::session::DisplayKind::SkillActivation {
                skill_name: "secret-skill".to_string(),
            },
        },
        SessionEntry::Compaction {
            id: "c".to_string(),
            parent_id: None,
            subagent_id: None,
            timestamp: LATER_TS.to_string(),
            summary: "compaction summary secret".to_string(),
            first_kept_entry_id: "x".to_string(),
            tokens_before: 100,
            messages_removed: 3,
            tokens_saved: 42,
        },
        assistant_at(
            LATER_TS,
            vec![ContentBlock::Text {
                text: "visible assistant".to_string(),
            }],
        ),
    ];
    let out = render(&entries, collapsed());
    assert!(out.contains("visible user"), "{out}");
    assert!(out.contains("visible assistant"), "{out}");
    assert!(
        out.contains("▸ Compacted 3 messages (saved 42 tokens)"),
        "{out}"
    );
    for secret in [
        "subagent inner secret",
        "reprompt secret",
        "system secret",
        "secret-skill",
        "compaction summary secret",
    ] {
        assert!(!out.contains(secret), "must not export {secret:?}: {out}");
    }
}

// ---------------------------------------------------------------------------
// Structure (AC-8)
// ---------------------------------------------------------------------------

#[test]
fn export_structure_order_and_tool_pairing() {
    let entries = vec![
        header("a1b2c3d4-0000-0000-0000-000000000000", HEADER_TS, "gpt-4"),
        user_at(HEADER_TS, "first question"),
        assistant_at(
            LATER_TS,
            vec![
                ContentBlock::Thinking {
                    thinking: "hmm".to_string(),
                },
                ContentBlock::Text {
                    text: "thinking then text".to_string(),
                },
                tool_call("call-1", "bash", serde_json::json!({ "command": "pwd" })),
            ],
        ),
        tool_result(
            "call-1",
            "bash",
            serde_json::json!({ "command": "pwd" }),
            "/work",
        ),
        user_at(LATER_TS, "second question"),
    ];
    let out = render(&entries, collapsed());
    let user1 = out.find("## User").expect("user section");
    let assistant = out.find("## Assistant").expect("assistant section");
    let thinking = out.find("Thinking...").expect("thinking line");
    let text = out.find("thinking then text").expect("text");
    let tool = out.find("#### bash: pwd").expect("tool header");
    let result = out.find("/work").expect("tool result");
    let user2 = out[user1 + 1..]
        .find("## User")
        .expect("second user section");
    assert!(user1 < assistant && assistant < thinking && thinking < text && text < tool);
    assert!(tool < result, "result must follow its call: {out}");
    assert!(
        result < user1 + 1 + user2,
        "result must precede second user: {out}"
    );
}

// ---------------------------------------------------------------------------
// Filenames (AC-3, AC-10)
// ---------------------------------------------------------------------------

#[test]
fn proposed_filename_from_header() {
    let entry = header("a1b2c3d4-1111-2222-3333-444455556666", HEADER_TS, "gpt-4");
    assert_eq!(
        proposed_filename(&entry).as_deref(),
        Some("2026-01-01-a1b2c3d4.md")
    );
    let bad_ts = header(
        "a1b2c3d4-1111-2222-3333-444455556666",
        "not-a-date",
        "gpt-4",
    );
    assert_eq!(proposed_filename(&bad_ts), None);
    let not_header = user_at(HEADER_TS, "hi");
    assert_eq!(proposed_filename(&not_header), None);
}

#[test]
fn unique_export_path_suffixes() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        unique_export_path(dir.path(), "session.md"),
        dir.path().join("session.md")
    );
    std::fs::write(dir.path().join("session.md"), "").expect("write");
    assert_eq!(
        unique_export_path(dir.path(), "session.md"),
        dir.path().join("session-1.md")
    );
    std::fs::write(dir.path().join("session-1.md"), "").expect("write");
    assert_eq!(
        unique_export_path(dir.path(), "session.md"),
        dir.path().join("session-2.md")
    );
}

#[test]
fn export_filename_safety_rejects_bad_names() {
    for bad in ["", "   ", "a/b.md", "a\\b.md", ".", "..", ".md"] {
        assert!(
            validate_export_filename(bad).is_err(),
            "{bad:?} must be rejected"
        );
    }
    assert_eq!(
        validate_export_filename("  ok-name.md  ").as_deref(),
        Ok("ok-name.md")
    );
    assert_eq!(validate_export_filename("plain").as_deref(), Ok("plain"));
}

#[test]
fn export_dir_is_respondami_exports() {
    let cwd = PathBuf::from("/home/user/project");
    assert_eq!(export_dir(&cwd), cwd.join(".respondami").join("exports"));
}
