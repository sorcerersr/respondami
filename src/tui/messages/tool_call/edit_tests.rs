//! Tests for `EditToolCall` diff parsing and plain-text rendering.

use super::ToolCallRender;
use super::edit::{DiffLine, EditToolCall};

fn edit_args(edits: &[(&str, &str)]) -> serde_json::Value {
    serde_json::json!({
        "path": "src/main.rs",
        "edits": edits
            .iter()
            .map(|(old, new)| serde_json::json!({"oldText": old, "newText": new}))
            .collect::<Vec<_>>()
    })
}

fn ok_result(diff: &str) -> String {
    format!("Successfully replaced 1 block(s) in src/main.rs.\n\n{diff}")
}

/// Two hunks: removals must not advance the new-file counter, and the
/// second hunk restarts numbering from its own `+start`.
#[test]
fn parse_diff_two_hunks_numbering() {
    let result = ok_result(
        "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -10,4 +10,4 @@ fn main() {\n context a\n-old line\n+new line\n context b\n context c\n@@ -50,2 +51,2 @@\n context x\n-old x\n+new x\n",
    );
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.diff,
        vec![
            DiffLine::HunkHeader("@@ -10,4 +10,4 @@ fn main() {".to_string()),
            DiffLine::Context {
                new_lineno: 10,
                text: "context a".to_string()
            },
            DiffLine::Remove {
                text: "old line".to_string()
            },
            DiffLine::Add {
                new_lineno: 11,
                text: "new line".to_string()
            },
            DiffLine::Context {
                new_lineno: 12,
                text: "context b".to_string()
            },
            DiffLine::Context {
                new_lineno: 13,
                text: "context c".to_string()
            },
            DiffLine::HunkHeader("@@ -50,2 +51,2 @@".to_string()),
            DiffLine::Context {
                new_lineno: 51,
                text: "context x".to_string()
            },
            DiffLine::Remove {
                text: "old x".to_string()
            },
            DiffLine::Add {
                new_lineno: 52,
                text: "new x".to_string()
            },
        ]
    );
}

/// `---`/`+++` headers are dropped; plain-text rendering carries the gutter.
#[test]
fn parse_diff_drops_file_headers_and_renders_gutter() {
    let result =
        ok_result("--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,2 @@\n ctx\n-old\n+new\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.content_lines(),
        vec![
            "@@ -1,2 +1,2 @@".to_string(),
            "1  ctx".to_string(),
            "  -old".to_string(),
            "2 +new".to_string(),
        ]
    );
}

/// The sub-80-byte summary from `generate_diff` has no `@@` and falls back
/// to the raw edit blocks.
#[test]
fn summary_result_falls_back_to_edit_blocks() {
    let edit = EditToolCall::from_args(
        "Successfully replaced 1 block(s) in src/main.rs.\n\nEdits applied to src/main.rs",
        false,
        false,
        Some(&edit_args(&[("fn old()", "fn new()")])),
        false,
    );
    assert_eq!(
        edit.diff,
        vec![
            DiffLine::OldFallback("fn old()".to_string()),
            DiffLine::NewFallback("fn new()".to_string()),
        ]
    );
    assert_eq!(edit.content_lines(), vec!["  -fn old()", "  +fn new()"]);
}

/// A body without any hunk falls back, as does a missing blank-line split.
#[test]
fn no_hunk_or_no_body_falls_back() {
    for result in [
        ok_result("no hunks here"),
        "Successfully replaced 1 block(s) in src/main.rs.".to_string(),
    ] {
        let edit = EditToolCall::from_args(
            &result,
            false,
            false,
            Some(&edit_args(&[("a", "b")])),
            false,
        );
        assert_eq!(
            edit.diff,
            vec![
                DiffLine::OldFallback("a".to_string()),
                DiffLine::NewFallback("b".to_string())
            ],
            "result {result:?} should fall back"
        );
    }
}

/// A malformed hunk header invalidates the whole diff.
#[test]
fn malformed_hunk_header_falls_back() {
    let result = ok_result("@@ -1,2 @@\n ctx\n-old\n+new\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert!(matches!(edit.diff[0], DiffLine::OldFallback(_)));
    assert_eq!(edit.diff.len(), 2);
}

/// `\ No newline at end of file` qualifies the preceding line; it is a
/// no-op marker, not a fallback trigger.
#[test]
fn no_newline_marker_is_noop() {
    let result = ok_result("@@ -1,1 +1,1 @@\n-old\n\\ No newline at end of file\n+new\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.content_lines(),
        vec![
            "@@ -1,1 +1,1 @@".to_string(),
            "  -old".to_string(),
            "1 +new".to_string()
        ]
    );
}

/// Errors never parse a diff.
#[test]
fn error_result_leaves_diff_empty() {
    let edit = EditToolCall::from_args(
        "oldText not found",
        true,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(edit.diff.len(), 0);
    assert_eq!(
        edit.content_lines(),
        vec![
            "Failed to edit src/main.rs".to_string(),
            "⚠ oldText not found".to_string()
        ]
    );
}

/// A `+0,0` hunk (empty new range, removals only) must not panic the gutter.
#[test]
fn zero_start_empty_range_parses() {
    let result = ok_result("@@ -1,1 +0,0 @@\n-old\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.content_lines(),
        vec![
            "@@ -1,1 +0,0 @@".to_string(),
            "  -old".to_string()
        ]
    );
}

/// Added content starting with `++` is a body line, not a file header.
#[test]
fn added_plus_plus_line_is_not_swallowed() {
    let result = ok_result("@@ -1,1 +1,3 @@\n ctx\n++ foo\n+bar\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.content_lines(),
        vec![
            "@@ -1,1 +1,3 @@".to_string(),
            "1  ctx".to_string(),
            "2 ++ foo".to_string(),
            "3 +bar".to_string()
        ]
    );
}

/// A hunk header needs the closing `@@` and both ranges; a `+` in the
/// function fragment is not a start number.
#[test]
fn hunk_header_needs_closing_marker_and_both_ranges() {
    for header in [
        "@@ -1,2 +1,2",
        "@@ -1,2 @@ fn +5",
        "@@ +1,2 @@",
        "@@ -1,2 +1,2 +99 @@",
        "@@ -1,1 +0,1 @@",
    ] {
        let result = ok_result(&format!("{header}\n ctx\n-old\n+new\n"));
        let edit = EditToolCall::from_args(
            &result,
            false,
            false,
            Some(&edit_args(&[("old", "new")])),
            false,
        );
        assert!(
            matches!(edit.diff[0], DiffLine::OldFallback(_)),
            "{header:?} should fall back"
        );
    }
}

/// Body line counts must match the header's old/new counts.
#[test]
fn hunk_line_count_mismatch_falls_back() {
    // Header promises 3 old / 3 new; body supplies 1 old / 1 new.
    let result = ok_result("@@ -1,3 +1,3 @@\n-old\n+new\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.diff,
        vec![
            DiffLine::OldFallback("old".to_string()),
            DiffLine::NewFallback("new".to_string())
        ]
    );
}

/// A trailing blank line in the body is unclassifiable: whole-diff fallback.
#[test]
fn trailing_blank_line_falls_back() {
    let result = ok_result("@@ -1,1 +1,1 @@\n-old\n+new\n\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert_eq!(
        edit.diff,
        vec![
            DiffLine::OldFallback("old".to_string()),
            DiffLine::NewFallback("new".to_string())
        ]
    );
}

/// Producer/consumer contract: a real `generate_diff` output parses into
/// hunks instead of falling back.
#[test]
fn real_generate_diff_output_parses() {
    let old = (0..10).fold(String::new(), |mut s, i| {
        s.push_str(&format!("line {i}\n"));
        s
    });
    let new = old.replace("line 1\n", "changed\n");
    let diff = crate::tools::edit_diff::generate_diff(&old, &new, "src/main.rs");
    assert!(
        diff.contains("@@"),
        "fixture should exceed the summary threshold: {diff:?}"
    );
    let result = ok_result(&diff);
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("line 1", "changed")])),
        false,
    );
    assert!(
        matches!(edit.diff.first(), Some(DiffLine::HunkHeader(_))),
        "expected parsed hunks, got {:?}",
        edit.diff
    );
    assert!(edit.diff.iter().any(|l| matches!(
        l,
        DiffLine::Add { text, .. } if text == "changed"
    )));
}

/// A diff line before any hunk header cannot be numbered: fall back.
#[test]
fn line_before_hunk_falls_back() {
    let result = ok_result(" stray\n@@ -1,1 +1,1 @@\n-old\n+new\n");
    let edit = EditToolCall::from_args(
        &result,
        false,
        false,
        Some(&edit_args(&[("old", "new")])),
        false,
    );
    assert!(matches!(edit.diff[0], DiffLine::OldFallback(_)));
}
