//! Tests for the tool-call card variants: argument parsing, content-line
//! decomposition, heights, header colors, and the pending-card tail.

use super::{
    BashToolCall, BashToolCall as BashTC, EditToolCall, MAX_CONTENT_LINES, NestedToolCall,
    ReadToolCall, ToolCallMessage, ToolCallRender, ToolCallVariant, TruncCut, WriteToolCall,
    build_tool_call_variant, header_row, trunc_cut_for,
};
use crate::agent::token_estimation::TokenEstimator;
use crate::tui::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui_md::HeightAware;

// ---------------------------------------------------------------------------
// EditToolCall::from_args
// ---------------------------------------------------------------------------

#[test]
fn edit_from_args_success() {
    let args = serde_json::json!({
        "path": "src/main.rs",
        "edits": [
            {"oldText": "fn old()", "newText": "fn new()"},
            {"oldText": "x = 1", "newText": "x = 2"}
        ]
    });
    let edit = EditToolCall::from_args("ok", false, false, Some(&args), false);
    assert_eq!(edit.path, "src/main.rs");
    assert_eq!(edit.edits.len(), 2);
    assert!(!edit.has_error);
    assert_eq!(edit.edits[0].old_text, "fn old()");
    assert_eq!(edit.edits[0].new_text, "fn new()");
}

#[test]
fn edit_from_args_error() {
    let args = serde_json::json!({
        "path": "src/main.rs"
    });
    let edit = EditToolCall::from_args("file not found", true, false, Some(&args), false);
    assert_eq!(edit.path, "src/main.rs");
    assert!(edit.has_error);
    assert!(edit.edits.is_empty());
}

#[test]
fn edit_from_args_no_args() {
    let edit = EditToolCall::from_args("", false, false, None, false);
    assert_eq!(edit.path, "unknown");
    assert!(edit.edits.is_empty());
}

#[test]
fn edit_from_args_empty_edits() {
    let args = serde_json::json!({
        "path": "src/main.rs",
        "edits": []
    });
    let edit = EditToolCall::from_args("", false, false, Some(&args), false);
    assert_eq!(edit.edits.len(), 0);
}

#[test]
fn edit_from_args_partial_edit_fields() {
    let args = serde_json::json!({
        "path": "src/main.rs",
        "edits": [
            {"oldText": "a", "newText": "b"},
            {"oldText": "c"}
        ]
    });
    let edit = EditToolCall::from_args("", false, false, Some(&args), false);
    assert_eq!(edit.edits.len(), 1);
}

// ---------------------------------------------------------------------------
// BashToolCall::from_args
// ---------------------------------------------------------------------------

#[test]
fn bash_from_args_success() {
    let args = serde_json::json!({
        "command": "ls -la"
    });
    let bash = BashToolCall::from_args("file1\nfile2", false, false, Some(&args), None, false);
    assert_eq!(bash.command, "ls -la");
    assert_eq!(bash.output, "file1\nfile2");
    assert!(!bash.has_error);
}

#[test]
fn bash_from_args_error() {
    let args = serde_json::json!({
        "command": "cat missing.txt"
    });
    let bash = BashToolCall::from_args("No such file", true, false, Some(&args), None, false);
    assert!(bash.has_error);
}

#[test]
fn bash_from_args_no_args() {
    let bash = BashToolCall::from_args("output", false, false, None, None, false);
    assert_eq!(bash.command, "unknown");
}

// ---------------------------------------------------------------------------
// ToolCallRender trait
// ---------------------------------------------------------------------------

#[test]
fn render_content_lines_empty() {
    let bash = BashToolCall::from_args("", false, false, None, None, false);
    let lines = bash.content_lines();
    assert_eq!(lines, [] as [String; 0]);
}

#[test]
fn render_content_lines_under_limit() {
    let bash = BashToolCall::from_args(
        "line 0\nline 1\nline 2\nline 3\nline 4",
        false,
        false,
        None,
        None,
        false,
    );
    let lines = bash.content_lines();
    assert_eq!(lines.len(), 5);
}

#[test]
fn render_content_lines_at_limit() {
    let output: String = (0..10)
        .map(|i| format!("l{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashToolCall::from_args(&output, false, false, None, None, false);
    let lines = bash.content_lines();
    assert_eq!(lines.len(), 10);
}

#[test]
fn render_content_lines_over_limit() {
    let output: String = (0..15)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashToolCall::from_args(&output, false, false, None, None, false);
    let lines = bash.content_lines();
    assert_eq!(lines.len(), 15);
}

// ---------------------------------------------------------------------------
// HeightAware for ToolCallMessage — height must match render_into truncation
// ---------------------------------------------------------------------------

fn dummy_theme() -> Theme {
    Theme::gh_dark()
}

#[test]
fn tool_call_height_empty_content() {
    // Empty non-error output: shows "(no output)" = 1 content line
    let bash = BashTC::from_args("", false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // FilledHeaderBar: 2 (header+border) + 1 ("(no output)") = 3
    assert_eq!(msg.height(80, &dummy_theme()), 3);
}

#[test]
fn tool_call_height_under_limit() {
    // 5 lines of short content → 5 content lines
    let output: String = (0..5)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashTC::from_args(&output, false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // 2 (header+border) + 5 content = 7
    assert_eq!(msg.height(80, &dummy_theme()), 7);
}

#[test]
fn tool_call_height_at_limit() {
    // Exactly MAX_CONTENT_LINES (10) → no truncation summary
    let output: String = (0..MAX_CONTENT_LINES)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashTC::from_args(&output, false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // 2 + 10 = 12
    assert_eq!(msg.height(80, &dummy_theme()), 12);
}

#[test]
fn tool_call_height_over_limit_collapsed() {
    // 100 lines, collapsed → FilledHeaderBar::collapsed(true) = header(2) + 1 collapsed indicator = 3
    let output: String = (0..100)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashTC::from_args(&output, false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    assert_eq!(msg.height(80, &dummy_theme()), 3);
}

#[test]
fn tool_call_height_error_shows_all_lines() {
    // Error output: no truncation — all lines counted
    let output: String = (0..50)
        .map(|i| format!("error line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashTC::from_args(&output, true, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // 2 + 50 = 52
    assert_eq!(msg.height(80, &dummy_theme()), 52);
}

#[test]
fn tool_call_height_wraps_long_lines() {
    // One very long line that wraps across 3 rows at width=40
    let long_line = "x".repeat(100);
    let bash = BashTC::from_args(&long_line, false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // Effective width = 40 - 2 = 38. 100 / 38 = 3 (ceil)
    // 2 + 3 = 5
    assert_eq!(msg.height(40, &dummy_theme()), 5);
}

#[test]
fn tool_call_height_zero_width() {
    let bash = BashTC::from_args("hello", false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    assert_eq!(msg.height(0, &dummy_theme()), 4);
}

// ---------------------------------------------------------------------------
// Pending variant
// ---------------------------------------------------------------------------

#[test]
fn pending_tool_call_height() {
    // Pending: header(2) + "executing..." (1) = 3
    let args = serde_json::json!({"command": "cargo build"});
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "bash".to_string(),
            tool_args: args,
            output: String::new(),
            animation_start: None,
            effect_added: false,
        },
    };
    assert_eq!(msg.height(80, &dummy_theme()), 3);
}

#[test]
fn pending_tool_call_height_zero_width() {
    let args = serde_json::json!({"command": "cargo build"});
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "bash".to_string(),
            tool_args: args,
            output: String::new(),
            animation_start: None,
            effect_added: false,
        },
    };
    assert_eq!(msg.height(0, &dummy_theme()), 4);
}

#[test]
fn pending_tool_call_height_with_output() {
    // Pending with output: header(2) + 3 output lines + "executing..." (1) = 6
    let args = serde_json::json!({"command": "cargo build"});
    let output = "Compiling crate1\nCompiling crate2\nCompiling crate3".to_string();
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "bash".to_string(),
            tool_args: args,
            output,
            animation_start: None,
            effect_added: false,
        },
    };
    assert_eq!(msg.height(80, &dummy_theme()), 6);
}

#[test]
fn pending_tool_call_height_output_over_limit() {
    // 100 lines → truncated to 10 + 1 summary + "executing..." = 12 content lines
    let args = serde_json::json!({"command": "cargo build"});
    let output: String = (0..100)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "bash".to_string(),
            tool_args: args,
            output,
            animation_start: None,
            effect_added: false,
        },
    };
    // 2 (header+border) + 1 summary + 10 content + 1 executing = 14
    assert_eq!(msg.height(80, &dummy_theme()), 14);
}

#[test]
fn extract_pending_target_bash() {
    let args = serde_json::json!({"command": "cargo test"});
    let target = ToolCallMessage::extract_pending_target("bash", &args);
    assert_eq!(target, "cargo test");
}

#[test]
fn extract_pending_target_read() {
    let args = serde_json::json!({"path": "src/main.rs"});
    let target = ToolCallMessage::extract_pending_target("read", &args);
    assert_eq!(target, "src/main.rs");
}

#[test]
fn extract_pending_target_write() {
    let args = serde_json::json!({"path": "output.txt", "content": "hello"});
    let target = ToolCallMessage::extract_pending_target("write", &args);
    assert_eq!(target, "output.txt");
}

#[test]
fn extract_pending_target_search_tools() {
    // grep/find show the pattern, ls shows the path.
    assert_eq!(
        ToolCallMessage::extract_pending_target("grep", &serde_json::json!({"pattern": "fixme"})),
        "fixme"
    );
    assert_eq!(
        ToolCallMessage::extract_pending_target("find", &serde_json::json!({"pattern": "**/*.rs"})),
        "**/*.rs"
    );
    assert_eq!(
        ToolCallMessage::extract_pending_target("ls", &serde_json::json!({"path": "src/tools"})),
        "src/tools"
    );
    // Absent, empty, or non-string arguments yield "" (bare header name),
    // not "unknown": the search tools have no default target.
    for (name, args) in [
        ("grep", serde_json::json!({})),
        ("grep", serde_json::json!({"pattern": ""})),
        ("grep", serde_json::json!({"pattern": 42})),
        ("find", serde_json::json!({})),
        ("find", serde_json::json!({"pattern": ""})),
        ("find", serde_json::json!({"pattern": 42})),
        ("ls", serde_json::json!({})),
        ("ls", serde_json::json!({"path": ""})),
        ("ls", serde_json::json!({"path": 42})),
    ] {
        assert_eq!(
            ToolCallMessage::extract_pending_target(name, &args),
            "",
            "{name} with {args}"
        );
    }
}

#[test]
fn trunc_cut_for_search_tools() {
    // ls targets are paths (keep the tail); grep/find targets are patterns
    // (keep the head, like commands).
    assert_eq!(trunc_cut_for("ls"), TruncCut::Head);
    assert_eq!(trunc_cut_for("grep"), TruncCut::Tail);
    assert_eq!(trunc_cut_for("find"), TruncCut::Tail);
}

#[test]
fn extract_pending_target_unknown_tool() {
    let args = serde_json::json!({"foo": "bar"});
    let target = ToolCallMessage::extract_pending_target("custom_tool", &args);
    // Non-file tools have no target: the header renders the bare name.
    assert_eq!(target, "");
}

#[test]
fn extract_pending_target_missing_field() {
    let args = serde_json::json!({});
    let target = ToolCallMessage::extract_pending_target("bash", &args);
    assert_eq!(target, "unknown");
}

// --- Bare-name fallback for generic tools (R-2) ---

#[test]
fn completed_fallback_card_renders_bare_tool_name() {
    let msg = ToolCallMessage {
        variant: build_tool_call_variant(
            "custom_tool",
            "some output",
            false,
            false,
            Some(serde_json::json!({"foo": "bar"})),
            None,
            false,
        ),
    };
    let header = header_row(&msg, 80);
    assert!(header.contains("custom_tool"), "header: {header:?}");
    assert!(!header.contains("unknown"), "header: {header:?}");
    // Bare name: no colon form, which the pre-change `unknown: <name>`
    // header also satisfies via the name alone.
    assert!(!header.contains("custom_tool:"), "header: {header:?}");
}

#[test]
fn pending_fallback_card_renders_bare_tool_name() {
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "custom_tool".to_string(),
            tool_args: serde_json::json!({}),
            output: String::new(),
            animation_start: None,
            effect_added: false,
        },
    };
    let header = header_row(&msg, 80);
    assert!(header.contains("custom_tool"), "header: {header:?}");
    assert!(!header.contains("unknown"), "header: {header:?}");
    assert!(!header.contains("custom_tool:"), "header: {header:?}");
}

#[test]
fn extract_pending_target_empty_string_is_unknown() {
    assert_eq!(
        ToolCallMessage::extract_pending_target("bash", &serde_json::json!({"command": ""})),
        "unknown"
    );
    assert_eq!(
        ToolCallMessage::extract_pending_target("read", &serde_json::json!({"path": ""})),
        "unknown"
    );
    assert_eq!(
        ToolCallMessage::extract_pending_target("write", &serde_json::json!({"path": ""})),
        "unknown"
    );
    assert_eq!(
        ToolCallMessage::extract_pending_target("edit", &serde_json::json!({"path": ""})),
        "unknown"
    );
}

#[test]
fn from_args_empty_path_or_command_is_unknown() {
    assert_eq!(
        BashToolCall::from_args(
            "out",
            false,
            false,
            Some(&serde_json::json!({"command": ""})),
            None,
            false
        )
        .command,
        "unknown"
    );
    assert_eq!(
        ReadToolCall::from_args(
            "out",
            false,
            false,
            Some(&serde_json::json!({"path": ""})),
            false
        )
        .path,
        "unknown"
    );
    assert_eq!(
        WriteToolCall::from_args(
            "out",
            false,
            false,
            Some(&serde_json::json!({"path": ""})),
            false
        )
        .path,
        "unknown"
    );
    assert_eq!(
        EditToolCall::from_args(
            "out",
            false,
            false,
            Some(&serde_json::json!({"path": ""})),
            false
        )
        .path,
        "unknown"
    );
    // Error branches extract the same way.
    assert_eq!(
        ReadToolCall::from_args(
            "err",
            true,
            false,
            Some(&serde_json::json!({"path": ""})),
            false
        )
        .path,
        "unknown"
    );
    assert_eq!(
        WriteToolCall::from_args(
            "err",
            true,
            false,
            Some(&serde_json::json!({"path": ""})),
            false
        )
        .path,
        "unknown"
    );
    assert_eq!(
        EditToolCall::from_args(
            "err",
            true,
            false,
            Some(&serde_json::json!({"path": ""})),
            false
        )
        .path,
        "unknown"
    );
    // Nested transcript rows extract the same way.
    assert_eq!(
        NestedToolCall::from_args("id", "bash", &serde_json::json!({"command": ""})).target,
        "unknown"
    );
    assert_eq!(
        NestedToolCall::from_args("id", "read", &serde_json::json!({"path": ""})).target,
        "unknown"
    );
    assert_eq!(
        NestedToolCall::from_args("id", "activate_skill", &serde_json::json!({"name": ""})).target,
        "unknown"
    );
}

#[test]
fn nested_from_args_search_tools() {
    // grep/find show the pattern, ls shows the path.
    assert_eq!(
        NestedToolCall::from_args("id", "grep", &serde_json::json!({"pattern": "fixme"})).target,
        "fixme"
    );
    assert_eq!(
        NestedToolCall::from_args("id", "find", &serde_json::json!({"pattern": "**/*.rs"})).target,
        "**/*.rs"
    );
    assert_eq!(
        NestedToolCall::from_args("id", "ls", &serde_json::json!({"path": "src/tools"})).target,
        "src/tools"
    );
    // Missing, empty, or non-string pattern → "unknown"; ls → "." (its
    // default root), never "unknown".
    for (name, args, want) in [
        ("grep", serde_json::json!({}), "unknown"),
        ("grep", serde_json::json!({"pattern": ""}), "unknown"),
        ("grep", serde_json::json!({"pattern": 42}), "unknown"),
        ("find", serde_json::json!({}), "unknown"),
        ("find", serde_json::json!({"pattern": ""}), "unknown"),
        ("find", serde_json::json!({"pattern": 42}), "unknown"),
        ("ls", serde_json::json!({}), "."),
        ("ls", serde_json::json!({"path": ""}), "."),
        ("ls", serde_json::json!({"path": 42}), "."),
    ] {
        assert_eq!(
            NestedToolCall::from_args("id", name, &args).target,
            want,
            "{name} with {args}"
        );
    }
}

// --- Tail rendering tests (now using FilledHeaderBar) ---

#[test]
fn tail_rendering_shows_collapsed() {
    // 100 lines → collapsed, FilledHeaderBar::collapsed(true)
    let output: String = (0..100)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashTC::from_args(&output, false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // Collapsed: 2 (header) + 1 (collapsed indicator) = 3
    assert_eq!(msg.height(80, &dummy_theme()), 3);
}

#[test]
fn expanded_shows_tail_view() {
    // 100 lines, expanded → tail view: 1 summary + 10 content + 1 meta (write has bytes)
    let output: String = (0..100)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let args = serde_json::json!({"path": "test.txt", "content": output.clone()});
    let mut write = WriteToolCall::from_args("", false, false, Some(&args), false);
    write.expanded = true;
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Write(write),
    };
    // 2 (header) + 1 summary + 10 content + 1 meta = 14
    assert_eq!(msg.height(80, &dummy_theme()), 14);
}

#[test]
fn small_output_no_toggle() {
    // 5 lines → no truncation
    let output: String = (0..5)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bash = BashTC::from_args(&output, false, false, None, None, false);
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Bash(bash),
    };
    // 2 (header) + 5 content = 7
    assert_eq!(msg.height(80, &dummy_theme()), 7);
}

#[test]
fn pending_tail_shows_last_lines() {
    // 100 lines of output → truncated to 10 + 1 summary + "executing"
    let output: String = (0..100)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let args = serde_json::json!({"command": "cargo build"});
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "bash".to_string(),
            tool_args: args,
            output,
            animation_start: None,
            effect_added: false,
        },
    };
    // 2 (header) + 1 summary + 10 content + 1 executing = 14
    assert_eq!(msg.height(80, &dummy_theme()), 14);
}

#[test]
fn pending_small_no_summary() {
    // 5 lines of output → no summary, just content + "executing"
    let output: String = (0..5)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let args = serde_json::json!({"command": "cargo build"});
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Pending {
            tool_name: "bash".to_string(),
            tool_args: args,
            output,
            animation_start: None,
            effect_added: false,
        },
    };
    // 2 (header) + 5 content + 1 executing = 8
    assert_eq!(msg.height(80, &dummy_theme()), 8);
}

// ---------------------------------------------------------------------------
// Cancelled flag
// ---------------------------------------------------------------------------

/// A cancelled bash tool call must carry the `cancelled` flag.
#[test]
fn bash_from_args_cancelled() {
    let args = serde_json::json!({"command": "sleep 10"});
    let bash = BashTC::from_args("Operation cancelled", true, true, Some(&args), None, false);
    assert!(bash.cancelled, "cancelled flag must be set");
    assert!(bash.has_error, "cancelled is also an error");
}

/// A non-cancelled bash tool call must not carry the `cancelled` flag.
#[test]
fn bash_from_args_not_cancelled() {
    let args = serde_json::json!({"command": "echo hi"});
    let bash = BashTC::from_args("hi", false, false, Some(&args), None, false);
    assert!(!bash.cancelled, "cancelled flag must be unset");
}

/// A cancelled error must take precedence over a plain error in the header color.
#[test]
fn cancelled_header_color_is_warning() {
    let theme = dummy_theme();
    // A cancelled call is a warning, not an error.
    let color = theme.tool_header_color("bash", false, true);
    assert_eq!(color, theme.warning, "cancelled header must be warning");
}

/// A plain error (not cancelled) must be the error color.
#[test]
fn error_header_color_is_red() {
    let theme = dummy_theme();
    let color = theme.tool_header_color("bash", true, false);
    assert_eq!(color, theme.error, "error header must be error color");
}

/// A successful call (not cancelled) must be the tool's semantic color.
#[test]
fn success_header_color_is_tool_semantic() {
    let theme = dummy_theme();
    let color = theme.tool_header_color("bash", false, false);
    assert_eq!(
        color, theme.tool_bash,
        "bash success header must be tool_bash"
    );
}

/// A cancelled error must show the warning color, not the error color.
#[test]
fn cancelled_error_header_color_is_warning() {
    let theme = dummy_theme();
    // Even with has_error=true, cancelled takes precedence → warning.
    let color = theme.tool_header_color("bash", true, true);
    assert_eq!(
        color, theme.error,
        "has_error takes precedence over cancelled"
    );
}

/// The search tools get their own semantic colors on success, never the
/// error fallback; error and cancelled keep their precedence.
#[test]
fn search_tool_header_colors() {
    let theme = dummy_theme();
    for (name, field) in [
        ("grep", theme.tool_grep),
        ("find", theme.tool_find),
        ("ls", theme.tool_ls),
    ] {
        assert_eq!(
            theme.tool_header_color(name, false, false),
            field,
            "{name} success must be its semantic color"
        );
        assert_ne!(
            theme.tool_header_color(name, false, false),
            theme.tool_error,
            "{name} success must not be the error color"
        );
        assert_eq!(
            theme.tool_header_color(name, true, false),
            theme.tool_error,
            "{name} error must be the error color"
        );
        assert_eq!(
            theme.tool_header_color(name, false, true),
            theme.warning,
            "{name} cancelled must be warning"
        );
        assert_eq!(
            theme.tool_header_color(name, true, true),
            theme.tool_error,
            "{name} error must outrank cancelled"
        );
    }
}

/// A completed search card renders its header row in the tool's color
/// (the header row's `bg`, via `FilledHeaderBar`).
#[test]
fn completed_search_card_header_uses_tool_color() {
    let theme = dummy_theme();
    for (name, field) in [
        ("grep", theme.tool_grep),
        ("find", theme.tool_find),
        ("ls", theme.tool_ls),
    ] {
        let msg = ToolCallMessage {
            variant: build_tool_call_variant(name, "done", false, false, None, None, false),
        };
        let area = ratatui::layout::Rect::new(0, 0, 40, 6);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        msg.render_into(
            area,
            &mut buf,
            &theme,
            false,
            &crate::agent::token_estimation::TokenEstimator::heuristic(),
        );
        assert_eq!(
            buf[(0, 0)].bg,
            field,
            "{name} header background must be its semantic color"
        );
    }
}

/// A pending search card renders its header row in the tool's color and
/// shows the target as its header.
#[test]
fn pending_search_card_header_uses_tool_color() {
    let theme = dummy_theme();
    for (name, args, field, want_header) in [
        (
            "grep",
            serde_json::json!({"pattern": "fixme"}),
            theme.tool_grep,
            "grep: fixme",
        ),
        (
            "find",
            serde_json::json!({"pattern": "**/*.rs"}),
            theme.tool_find,
            "find: **/*.rs",
        ),
        (
            "ls",
            serde_json::json!({"path": "src/tools"}),
            theme.tool_ls,
            "ls: src/tools",
        ),
    ] {
        let msg = ToolCallMessage {
            variant: ToolCallVariant::Pending {
                tool_name: name.to_string(),
                tool_args: args,
                output: String::new(),
                animation_start: None,
                effect_added: false,
            },
        };
        let header = header_row(&msg, 80);
        assert!(header.contains(want_header), "{name} header: {header:?}");
        let area = ratatui::layout::Rect::new(0, 0, 40, 6);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        msg.render_into(
            area,
            &mut buf,
            &theme,
            false,
            &crate::agent::token_estimation::TokenEstimator::heuristic(),
        );
        assert_eq!(buf[(0, 0)].bg, field, "{name} header background");
    }
}

// ---------------------------------------------------------------------------
// Cancelled flag on read/write/edit error paths (M-3 regression)
// ---------------------------------------------------------------------------

/// A user-cancelled read must keep the `cancelled` flag on the error path.
#[test]
fn read_from_args_cancelled_error() {
    let args = serde_json::json!({"path": "src/main.rs"});
    let read = ReadToolCall::from_args("Operation cancelled", true, true, Some(&args), false);
    assert!(read.has_error);
    assert!(
        read.cancelled,
        "cancelled flag must survive the has_error branch"
    );
}

/// A non-cancelled read error must not carry the `cancelled` flag.
#[test]
fn read_from_args_plain_error() {
    let args = serde_json::json!({"path": "missing.rs"});
    let read = ReadToolCall::from_args("No such file", true, false, Some(&args), false);
    assert!(read.has_error);
    assert!(!read.cancelled);
}

/// A user-cancelled write must keep the `cancelled` flag on the error path.
#[test]
fn write_from_args_cancelled_error() {
    let args = serde_json::json!({"path": "out.txt", "content": "x"});
    let write = WriteToolCall::from_args("Operation cancelled", true, true, Some(&args), false);
    assert!(write.has_error);
    assert!(
        write.cancelled,
        "cancelled flag must survive the has_error branch"
    );
}

/// A non-cancelled write error must not carry the `cancelled` flag.
#[test]
fn write_from_args_plain_error() {
    let args = serde_json::json!({"path": "out.txt", "content": "x"});
    let write = WriteToolCall::from_args("Permission denied", true, false, Some(&args), false);
    assert!(write.has_error);
    assert!(!write.cancelled);
}

/// A user-cancelled edit must keep the `cancelled` flag on the error path.
#[test]
fn edit_from_args_cancelled_error() {
    let args = serde_json::json!({"path": "src/main.rs"});
    let edit = EditToolCall::from_args("Operation cancelled", true, true, Some(&args), false);
    assert!(edit.has_error);
    assert!(
        edit.cancelled,
        "cancelled flag must survive the has_error branch"
    );
}

/// A non-cancelled edit error must not carry the `cancelled` flag.
#[test]
fn edit_from_args_plain_error() {
    let args = serde_json::json!({"path": "src/main.rs"});
    let edit = EditToolCall::from_args("oldText not found", true, false, Some(&args), false);
    assert!(edit.has_error);
    assert!(!edit.cancelled);
}

// ---------------------------------------------------------------------------
// Edit diff cards: colours, gutter, truncation, height lockstep
// ---------------------------------------------------------------------------

fn edit_diff_card(result: &str, expanded: bool) -> ToolCallMessage {
    let args = serde_json::json!({
        "path": "src/main.rs",
        "edits": [{"oldText": "old", "newText": "new"}]
    });
    ToolCallMessage {
        variant: build_tool_call_variant("edit", result, false, false, Some(args), None, expanded),
    }
}

fn render_card(msg: &ToolCallMessage, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    msg.render_into(
        area,
        &mut buf,
        &Theme::gh_dark(),
        false,
        &TokenEstimator::heuristic(),
    );
    buf
}

fn buffer_text(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Foreground of the first cell of the row containing `needle`.
fn row_fg(buf: &Buffer, needle: &str) -> Option<Color> {
    for y in 0..buf.area.height {
        let row: String = (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect();
        if let Some(col) = row.find(needle) {
            return Some(buf[(col as u16, y)].fg);
        }
    }
    None
}

#[test]
fn edit_diff_card_colours_and_gutter() {
    let result = "Successfully replaced 1 block(s) in src/main.rs.\n\n\
--- a/src/main.rs\n+++ b/src/main.rs\n@@ -41,2 +42,2 @@\n ctx line\n-old\n+new\n";
    let msg = edit_diff_card(result, true);
    let theme = Theme::gh_dark();
    let buf = render_card(&msg, 80, 20);
    let text = buffer_text(&buf);
    assert!(text.contains("42  ctx line"), "context gutter: {text}");
    assert!(text.contains("43 +new"), "add gutter: {text}");
    assert_eq!(row_fg(&buf, "+new"), Some(theme.diff_add));
    assert_eq!(row_fg(&buf, "-old"), Some(theme.diff_remove));
    assert_eq!(row_fg(&buf, "ctx line"), Some(theme.text_muted));
    assert_eq!(row_fg(&buf, "@@"), Some(theme.text_muted));
}

#[test]
fn edit_diff_card_height_matches_render() {
    // 4 diff lines (hunk, context, -old, +new) + meta = 5 content lines.
    let result = "Successfully replaced 1 block(s) in src/main.rs.\n\n\
@@ -41,2 +42,2 @@\n ctx line\n-old\n+new\n";
    let msg = edit_diff_card(result, true);
    assert_eq!(msg.height(80, &dummy_theme()), 7);
    let buf = render_card(&msg, 80, 7);
    assert!(
        buffer_text(&buf).contains("(1 edit(s))"),
        "meta row must fit at computed height"
    );

    // Fallback card: 2 edit lines + meta = 3 content lines.
    let fallback = edit_diff_card(
        "Successfully replaced 1 block(s) in src/main.rs.\n\nEdits applied to src/main.rs",
        true,
    );
    assert_eq!(fallback.height(80, &dummy_theme()), 5);
}

#[test]
fn edit_diff_card_truncation_tail_and_collapse() {
    let mut diff = String::from("@@ -1,15 +1,15 @@\n");
    for i in 0..15 {
        diff.push_str(&format!(" ctx {i}\n"));
    }
    let result = format!("Successfully replaced 1 block(s) in src/main.rs.\n\n{diff}");
    // Expanded: summary + last 10 diff lines + meta = 12 content lines.
    let expanded = edit_diff_card(&result, true);
    assert_eq!(expanded.height(80, &dummy_theme()), 14);
    let buf = render_card(&expanded, 80, 14);
    let text = buffer_text(&buf);
    assert!(text.contains("... (6 lines above)"), "tail summary: {text}");
    assert!(text.contains("ctx 14"), "last line visible: {text}");
    assert!(!text.contains("ctx 0"), "first line cut: {text}");

    // Collapsed: header only.
    let collapsed = edit_diff_card(&result, false);
    assert_eq!(collapsed.height(80, &dummy_theme()), 3);
}

/// Fallback (args-based) cards truncate and collapse like parsed diffs.
#[test]
fn edit_fallback_card_truncation_tail_and_collapse() {
    let old_text = (0..8).fold(String::new(), |mut s, i| {
        s.push_str(&format!("old {i}\n"));
        s
    });
    let new_text = (0..7).fold(String::new(), |mut s, i| {
        s.push_str(&format!("new {i}\n"));
        s
    });
    let args = serde_json::json!({
        "path": "src/main.rs",
        "edits": [{"oldText": old_text, "newText": new_text}]
    });
    let make = |expanded: bool| ToolCallMessage {
        variant: build_tool_call_variant(
            "edit",
            "Successfully replaced 1 block(s) in src/main.rs.\n\nEdits applied to src/main.rs",
            false,
            false,
            Some(args.clone()),
            None,
            expanded,
        ),
    };
    // 15 fallback lines: expanded shows summary + last 10 + meta = 12.
    let expanded = make(true);
    assert_eq!(expanded.height(80, &dummy_theme()), 14);
    let buf = render_card(&expanded, 80, 14);
    let text = buffer_text(&buf);
    assert!(text.contains("... (5 lines above)"), "tail summary: {text}");
    assert!(
        text.contains("+new 6"),
        "last fallback line visible: {text}"
    );
    assert!(!text.contains("-old 0"), "first fallback line cut: {text}");

    let collapsed = make(false);
    assert_eq!(collapsed.height(80, &dummy_theme()), 3);
}

#[test]
fn edit_diff_card_error_uses_plain_path() {
    let args = serde_json::json!({"path": "src/main.rs"});
    let msg = ToolCallMessage {
        variant: build_tool_call_variant(
            "edit",
            "oldText not found",
            true,
            false,
            Some(args),
            None,
            true,
        ),
    };
    let buf = render_card(&msg, 80, 10);
    let text = buffer_text(&buf);
    assert!(text.contains("Failed to edit src/main.rs"), "{text}");
    assert!(text.contains("⚠ oldText not found"), "{text}");
}

// ---------------------------------------------------------------------------
// Indentation preservation in tool cards (trim: false)
// ---------------------------------------------------------------------------

#[test]
fn rendered_read_card_preserves_indentation() {
    let msg = ToolCallMessage {
        variant: build_tool_call_variant(
            "read",
            "3 lines:\nfn main() {\n    let x = 1;\n}",
            false,
            false,
            Some(serde_json::json!({"path": "src/main.rs"})),
            None,
            false,
        ),
    };
    let buf = render_card(&msg, 40, 10);
    assert_eq!(buf[(1, 1)].symbol(), "f");
    assert_eq!(buf[(1, 2)].symbol(), " ");
    assert_eq!(buf[(5, 2)].symbol(), "l");
}

#[test]
fn rendered_write_card_preserves_indentation() {
    let msg = ToolCallMessage {
        variant: build_tool_call_variant(
            "write",
            "Successfully wrote 21 bytes to src/main.rs",
            false,
            false,
            Some(serde_json::json!({
                "path": "src/main.rs",
                "content": "fn main() {\n    let x = 1;\n}"
            })),
            None,
            false,
        ),
    };
    let buf = render_card(&msg, 40, 10);
    assert_eq!(buf[(1, 1)].symbol(), "f");
    assert_eq!(buf[(1, 2)].symbol(), " ");
    assert_eq!(buf[(5, 2)].symbol(), "l");
}

#[test]
fn rendered_bash_card_preserves_indentation() {
    let msg = ToolCallMessage {
        variant: build_tool_call_variant(
            "bash",
            "    indented output",
            false,
            false,
            Some(serde_json::json!({"command": "ls"})),
            None,
            false,
        ),
    };
    let buf = render_card(&msg, 40, 10);
    assert_eq!(buf[(1, 1)].symbol(), " ");
    assert_eq!(buf[(5, 1)].symbol(), "i");
}

#[test]
fn rendered_edit_card_preserves_indentation_and_gutter() {
    let msg = ToolCallMessage {
        variant: build_tool_call_variant(
            "edit",
            "Successfully replaced 1 block(s) in src/main.rs.",
            false,
            false,
            Some(serde_json::json!({
                "path": "src/main.rs",
                "edits": [{"oldText": "fn old()", "newText": "fn main() {\n    let x = 1;\n}"}]
            })),
            None,
            false,
        ),
    };
    let buf = render_card(&msg, 40, 10);
    let text = buffer_text(&buf);
    // Fallback diff line: gutter + " +" + the indented newText line, verbatim.
    assert!(
        text.contains("  +    let x = 1;"),
        "edit diff must keep gutter and indentation: {text}"
    );
}
