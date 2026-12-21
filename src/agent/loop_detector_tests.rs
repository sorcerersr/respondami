//! Tests for [`LoopDetector`] — degenerate loop detection.

use serde_json::json;

use crate::agent::loop_detector::{
    ARGS_PREVIEW_MAX, DEFAULT_THINKING_SIMILARITY, DEFAULT_THINKING_THRESHOLD, DEFAULT_THINKING_WINDOW, LoopDetector,
    LoopKind, LoopReport, TextLoopDetector, ThinkingLoopDetector, canonical_args,
    jaccard_similarity, loop_recovery_prompt, normalize_text, preview_args,
    text_loop_recovery_prompt, thinking_loop_recovery_prompt, tokenize_thinking,
};

/// Build a detector with the default window/threshold.
fn detector() -> LoopDetector {
    LoopDetector::new(20, 8)
}

/// Record `n` identical `bash` calls.
fn record_n_bash(det: &mut LoopDetector, n: usize) {
    for _ in 0..n {
        det.record("bash", &json!({"command": "grep -n foo src/lib.rs"}));
    }
}

// ---------------------------------------------------------------------------
// canonical_args
// ---------------------------------------------------------------------------

#[test]
fn canonical_args_key_order_invariant() {
    // {a:1,b:2} and {b:2,a:1} must canonicalize identically (BTreeMap sort).
    assert_eq!(
        canonical_args(&json!({"a": 1, "b": 2})),
        canonical_args(&json!({"b": 2, "a": 1}))
    );
}

#[test]
fn canonical_args_differs_on_value() {
    assert_ne!(
        canonical_args(&json!({"command": "ls"})),
        canonical_args(&json!({"command": "ls -la"}))
    );
}

#[test]
fn canonical_args_nested_objects_sorted() {
    assert_eq!(
        canonical_args(&json!({"z": {"b": 1, "a": 2}, "a": 0})),
        canonical_args(&json!({"a": 0, "z": {"a": 2, "b": 1}}))
    );
}

// ---------------------------------------------------------------------------
// preview_args
// ---------------------------------------------------------------------------

#[test]
fn preview_args_short_unchanged() {
    assert_eq!(preview_args(r#"{"command":"ls"}"#), r#"{"command":"ls"}"#);
}

#[test]
fn preview_args_truncates_long() {
    let long = format!("{{\"command\":\"{}\"}}", "x".repeat(200));
    let preview = preview_args(&long);
    assert!(preview.chars().count() <= 81, "preview must be truncated");
    assert!(
        preview.ends_with('…'),
        "truncated preview ends with ellipsis"
    );
}

#[test]
fn preview_args_collapses_newlines() {
    let multiline = r#"{"command":"echo a\necho b"}"#;
    let preview = preview_args(multiline);
    assert!(!preview.contains('\n'), "preview must be single-line");
    assert_eq!(preview, r#"{"command":"echo a echo b"}"#);
    assert_eq!(
        preview_args(r#"{"command":"a\rb\tc"}"#),
        r#"{"command":"a b c"}"#
    );
}

#[test]
fn preview_args_strips_json_escaped_csi() {
    assert_eq!(
        preview_args(r#"{"command":"echo \u001b[31mhi\u001b[0m"}"#),
        r#"{"command":"echo hi"}"#
    );
    // Stray control characters decoded from JSON escapes are dropped too.
    assert_eq!(
        preview_args(r#"{"command":"\u0007\u0001ping"}"#),
        r#"{"command":"ping"}"#
    );
}

#[test]
fn preview_args_strips_raw_ansi_and_osc() {
    // Raw ESC bytes (text/thinking previews carry real control bytes).
    assert_eq!(
        preview_args("{\"command\":\"\u{1b}[31mhi\u{1b}[0m\"}"),
        r#"{"command":"hi"}"#
    );
    // OSC terminated by BEL and by ESC\ (ST).
    assert_eq!(
        preview_args("\u{1b}]8;;http://example.com\u{7}link"),
        "link"
    );
    assert_eq!(preview_args("\u{1b}]0;title\u{1b}\\done"), "done");
}

#[test]
fn preview_args_strips_c1_introducers() {
    // 8-bit CSI/OSC/ST via JSON-escaped C1 code points.
    assert_eq!(
        preview_args(r#"{"command":"\u009b31mhi\u009d0;title\u0007ok"}"#),
        r#"{"command":"hiok"}"#
    );
    // Raw C1 introducers.
    assert_eq!(
        preview_args("\u{9b}31mhi\u{9d}0;title\u{9c}ok"),
        "hiok"
    );
}

#[test]
fn preview_args_preserves_escaped_backslash_and_printable_escapes() {
    // `\\u001b` is a literal backslash + `u001b`, not an ESC escape.
    // Printable escapes (`\u0041`, `\"`) stay byte-for-byte intact.
    let input = r#"{"command":"\\u001b \u0041 \"q\""}"#;
    assert_eq!(preview_args(input), r#"{"command":"\u001b \u0041 \"q\""}"#);
    // Malformed \u escapes pass through unchanged (offending char included).
    assert_eq!(
        preview_args(r#"{"command":"\u00zz"}"#),
        r#"{"command":"\u00zz"}"#
    );
    assert_eq!(
        preview_args(r#"{"command":"\u01"}"#),
        r#"{"command":"\u01"}"#
    );
}

#[test]
fn preview_args_truncates_after_sanitizing() {
    // Many ANSI sequences before a long visible command: truncation must
    // count only visible characters and never cut a sequence in half.
    let mut input = String::from(r#"{"command":"#);
    for _ in 0..30 {
        input.push_str(r"\u001b[31m");
    }
    input.push_str(&"x".repeat(200));
    input.push_str(r#"\u001b[0m"}"#);
    let preview = preview_args(&input);
    assert_eq!(
        preview.chars().count(),
        ARGS_PREVIEW_MAX + 1,
        "80 visible chars plus ellipsis"
    );
    assert!(preview.ends_with('…'));
    assert!(!preview.contains('['), "no dangling sequence fragment");
    assert!(
        preview.chars().all(|c| !c.is_control()),
        "no control characters survive"
    );
}

#[test]
fn detect_ansi_bash_call_keeps_canonical_key_but_clean_preview() {
    let mut det = LoopDetector::new(20, 3);
    let args = json!({"command": "echo \u{1b}[31mhi\u{1b}[0m"});
    for _ in 0..3 {
        det.record("bash", &args);
    }
    let report = det.detect().expect("3 == threshold must trip");
    // Detection/cut key is untouched: still the JSON-escaped canonical form.
    assert!(report.canonical_args.contains(r"\u001b"));
    assert_eq!(report.args_preview, r#"{"command":"echo hi"}"#);
    assert_eq!(
        report.summary(),
        format!("bash \"{}\"", report.args_preview)
    );
    assert!(!report.summary().contains('\u{1b}'));
    assert!(!report.summary().contains("[31m"));
}

#[test]
fn text_detect_raw_esc_bytes_yield_clean_preview() {
    let mut det = text_detector();
    let text = "thinking \u{1b}[32mnow\u{1b}[0m";
    let _ = det.record(text, 0);
    let _ = det.record(text, 0);
    let report = det.record(text, 0).expect("3 == threshold must trip");
    assert_eq!(report.args_preview, "thinking now");
    assert_eq!(report.summary(), "repeated response \"thinking now\"");
    assert!(!report.summary().contains('\u{1b}'));
    assert!(!report.summary().contains("[32m"));
}

// ---------------------------------------------------------------------------
// detect — threshold behavior
// ---------------------------------------------------------------------------

#[test]
fn detect_below_threshold_none() {
    let mut det = detector();
    for _ in 0..7 {
        det.record("bash", &json!({"command": "grep -n foo"}));
    }
    assert!(det.detect().is_none(), "7 < threshold 8 must not trip");
}

#[test]
fn detect_at_threshold_some() {
    let mut det = detector();
    record_n_bash(&mut det, 8);
    let report = det.detect().expect("8 == threshold must trip");
    assert_eq!(report.tool_name, "bash");
    assert_eq!(report.count, 8);
}

#[test]
fn detect_above_threshold_reports_full_count() {
    let mut det = detector();
    record_n_bash(&mut det, 12);
    let report = det.detect().expect("12 > threshold must trip");
    assert_eq!(report.count, 12);
}

#[test]
fn detect_distinct_calls_never_trip() {
    // 20 different commands — no single key reaches the threshold.
    let mut det = detector();
    for i in 0..20 {
        det.record("bash", &json!({"command": format!("cmd-{i}") }));
    }
    assert!(det.detect().is_none(), "distinct calls must not trip");
}

#[test]
fn detect_tool_alternation_still_trips_on_same_key() {
    // Alternating two tools, each 10× — the window holds 10 bash + 10 read;
    // each same-key count is 10 ≥ 8. Detection is per-key frequency, so it
    // trips even though the calls alternate between tools.
    let mut det = detector();
    for _ in 0..10 {
        det.record("bash", &json!({"command": "grep -n foo"}));
        det.record("read", &json!({"path": "src/lib.rs"}));
    }
    assert!(
        det.detect().is_some(),
        "10 identical calls in a 20-window trips"
    );
}

// ---------------------------------------------------------------------------
// detect — window eviction
// ---------------------------------------------------------------------------

#[test]
fn detect_window_eviction_prevents_stale_trip() {
    // 8 identical calls, then 20 distinct calls evict them from the window.
    let mut det = detector();
    record_n_bash(&mut det, 8);
    assert!(det.detect().is_some(), "trips before eviction");
    for i in 0..20 {
        det.record("bash", &json!({"command": format!("other-{i}") }));
    }
    assert!(
        det.detect().is_none(),
        "evicted repetitions must not keep tripping"
    );
}

#[test]
fn detect_window_bounded() {
    let mut det = LoopDetector::new(5, 3);
    // 3 identical, then 5 distinct (evict all 3).
    for _ in 0..3 {
        det.record("bash", &json!({"command": "same"}));
    }
    assert!(det.detect().is_some());
    for i in 0..5 {
        det.record("bash", &json!({"command": format!("diff-{i}") }));
    }
    assert!(det.detect().is_none());
}

// ---------------------------------------------------------------------------
// detect — the 55b9a55e interleaved pattern
// ---------------------------------------------------------------------------

#[test]
fn detect_interleaved_housekeeping_still_trips() {
    // The observed loop: ~100 identical grep calls with an `edit progress.md`
    // interleaved every ~16. A consecutive-run check would fail; window
    // frequency must trip.
    let mut det = detector();
    let grep = json!({"command": "cd /home/dev/panzaaa && grep -n input_system_is_enabled src"});
    let edit = json!({"path": "progress.md", "edits": []});
    for _ in 0..7 {
        for _ in 0..16 {
            det.record("bash", &grep);
        }
        det.record("edit", &edit);
    }
    let report = det.detect().expect("interleaved identical calls must trip");
    assert_eq!(report.tool_name, "bash");
    assert!(report.count >= 8, "the grep call must be the reported loop");
}

#[test]
fn detect_reports_active_loop_key() {
    // Two keys both reach the threshold; the one with the newest occurrence
    // (the loop the model is in now) is reported.
    let mut det = LoopDetector::new(20, 2);
    for _ in 0..2 {
        det.record("bash", &json!({"command": "old-loop"}));
    }
    for _ in 0..2 {
        det.record("bash", &json!({"command": "new-loop"}));
    }
    let report = det.detect().expect("must trip");
    assert!(
        report.canonical_args.contains("new-loop"),
        "the most recent loop must be reported"
    );
}

// ---------------------------------------------------------------------------
// degenerate construction
// ---------------------------------------------------------------------------

#[test]
fn detector_zero_window_and_threshold_clamped() {
    // window 0 → 1, threshold 0 → 1: a single call trips.
    let mut det = LoopDetector::new(0, 0);
    det.record("bash", &json!({"command": "x"}));
    assert!(det.detect().is_some());
}

// ---------------------------------------------------------------------------
// loop_recovery_prompt
// ---------------------------------------------------------------------------

#[test]
fn recovery_prompt_names_call_and_budget() {
    let prompt = loop_recovery_prompt("bash", "grep -n foo", 12, 1, 3);
    assert!(prompt.contains("bash"), "must name the tool");
    assert!(
        prompt.contains("grep -n foo"),
        "must name the repeated call"
    );
    assert!(prompt.contains("12"), "must state the count");
    assert!(prompt.contains("1 of 3"), "must show the recovery budget");
    // It must steer toward a different action, not a repeat.
    assert!(prompt.to_lowercase().contains("different"));
}

#[test]
fn recovery_prompt_is_not_empty_and_single_purpose() {
    let prompt = loop_recovery_prompt("read", "src/lib.rs", 8, 2, 3);
    assert_ne!(prompt.trim(), "");
    assert!(prompt.contains("2 of 3"));
}

// ---------------------------------------------------------------------------
// Regression: session 55b9a55e pattern
// ---------------------------------------------------------------------------

/// Regression test for the real loop in session `55b9a55e`:
/// the same `bash` call (`grep -n "input_system_is_enabled"`) repeated ~100×
/// with an `edit` to `progress.md` interleaved every ~16 iterations. A
/// consecutive-run detector would never trip (the `edit` breaks the run), so
/// this verifies the sliding-window frequency approach catches it.
#[test]
fn regression_55b9a55e_interleaved_housekeeping_trips() {
    let mut det = detector();
    const GREP: &str = r#"grep -n "input_system_is_enabled" src/input.rs"#;
    let mut iterations = 0usize;
    let mut tripped_at: Option<usize> = None;

    // Replay ~40 iterations of the loop: the same grep each time, with an
    // `edit` to progress.md every 16th iteration (the housekeeping that
    // masked the consecutive-run check).
    for i in 0..40 {
        det.record("bash", &json!({"command": GREP}));
        iterations += 1;
        if i % 16 == 15 {
            det.record(
                "edit",
                &json!({"path": "progress.md", "oldText": "a", "newText": "b"}),
            );
        }
        if tripped_at.is_none() && det.detect().is_some() {
            tripped_at = Some(iterations);
        }
    }

    let tripped_at = tripped_at.expect("the interleaved loop must trip the detector");
    // It trips well before the ~100 iterations the real session ran to, and
    // the report names the grep, not the interleaved edit.
    assert!(
        tripped_at <= 20,
        "must trip within the window, got {tripped_at}"
    );
    let report = det.detect().expect("detector must be tripped");
    assert_eq!(report.tool_name, "bash");
    assert!(report.canonical_args.contains("input_system_is_enabled"));
}

// ---------------------------------------------------------------------------
// normalize_text
// ---------------------------------------------------------------------------

#[test]
fn normalize_text_trims_and_collapses_whitespace() {
    assert_eq!(normalize_text("  a\n\n  b  "), "a b");
    assert_eq!(normalize_text("a\t\tb"), "a b");
    assert_eq!(normalize_text(""), "");
    assert_eq!(normalize_text("   "), "");
}

#[test]
fn normalize_text_multiline_matches_single_line() {
    // The observed loop's response spanned multiple lines; equivalent text
    // with different whitespace must produce the same key.
    assert_eq!(
        normalize_text("I need to investigate\nthis further.\nLet me check."),
        normalize_text("I need to investigate this further. Let me check.")
    );
}

// ---------------------------------------------------------------------------
// TextLoopDetector — threshold behavior
// ---------------------------------------------------------------------------

/// Build a text detector with the default window/threshold.
fn text_detector() -> TextLoopDetector {
    TextLoopDetector::new(10, 3)
}

#[test]
fn text_detect_below_threshold_none() {
    let mut det = text_detector();
    assert!(
        det.record("same text", 0).is_none(),
        "1 < threshold 3 must not trip"
    );
    assert!(
        det.record("same text", 0).is_none(),
        "2 < threshold 3 must not trip"
    );
    assert!(
        det.record("same text", 0).is_some(),
        "3 == threshold must trip"
    );
}

#[test]
fn text_detect_at_threshold_some() {
    let mut det = text_detector();
    let _ = det.record("same text", 0);
    let _ = det.record("same text", 0);
    let report = det
        .record("same text", 0)
        .expect("3 == threshold must trip");
    assert_eq!(report.kind, LoopKind::TextEcho);
    assert_eq!(report.tool_name, "response");
    assert_eq!(report.count, 3);
    assert_eq!(report.canonical_args, "same text");
}

#[test]
fn text_detect_above_threshold_reports_full_count() {
    let mut det = text_detector();
    for _ in 0..5 {
        let _ = det.record("same text", 0);
    }
    let report = det.detect().expect("5 > threshold must trip");
    assert_eq!(report.count, 5);
}

#[test]
fn text_detect_distinct_responses_never_trip() {
    let mut det = text_detector();
    for i in 0..10 {
        let _ = det.record(&format!("response {i}"), 0);
    }
    assert!(det.detect().is_none(), "distinct responses must not trip");
}

#[test]
fn text_detect_empty_not_recorded() {
    let mut det = text_detector();
    for _ in 0..5 {
        let _ = det.record("", 0);
    }
    assert!(det.detect().is_none(), "empty text must not be recorded");
}

#[test]
fn text_detect_normalized_before_comparison() {
    // Whitespace variants of the same text must count as one key.
    let mut det = text_detector();
    let _ = det.record("a  b", 0);
    let _ = det.record("a\n\nb", 0);
    let report = det
        .record(" a b ", 0)
        .expect("normalized variants must trip");
    assert_eq!(report.count, 3);
}

// ---------------------------------------------------------------------------
// TextLoopDetector — window eviction + tool-activity clear
// ---------------------------------------------------------------------------

#[test]
fn text_detect_window_eviction_prevents_stale_trip() {
    let mut det = text_detector();
    for _ in 0..3 {
        let _ = det.record("looped", 0);
    }
    assert!(det.detect().is_some(), "trips before eviction");
    for i in 0..10 {
        let _ = det.record(&format!("distinct-{i}"), 0);
    }
    assert!(
        det.detect().is_none(),
        "evicted repetitions must not keep tripping"
    );
}

#[test]
fn text_detect_interleaved_repeats_still_trip() {
    // 3 identical within a 10-window, with 7 distinct interleaved — the
    // windowed frequency check must trip (a consecutive-run check would not).
    let mut det = text_detector();
    for i in 0..10 {
        if i % 3 == 0 {
            let _ = det.record("looped", 0);
        } else {
            let _ = det.record(&format!("filler-{i}"), 0);
        }
    }
    assert!(det.detect().is_some(), "3 identical within 10 must trip");
}

#[test]
fn text_window_start_anchors_at_newest_tripping_run() {
    // Regression (review M-1/pass-5): a legitimate occurrence of the key
    // earlier in the window, followed by distinct responses, must NOT anchor
    // the cut — the anchor is the first element of the newest consecutive
    // run that reaches the threshold.
    let mut det = text_detector();
    let _ = det.record("looped", 0); // legitimate occurrence, index 0
    let _ = det.record("distinct-a", 1);
    let _ = det.record("distinct-b", 2);
    let _ = det.record("looped", 3); // run start, index 3
    let _ = det.record("looped", 4);
    let report = det.record("looped", 5).expect("3-run must trip");
    assert_eq!(
        report.window_start,
        Some(3),
        "anchor must be the run start (index 3), not the window's first occurrence (index 0)"
    );
}

#[test]
fn text_window_start_none_when_no_run_reaches_threshold() {
    // Interleaved repeats trip the frequency check but no consecutive run
    // reaches the threshold, so there is no run anchor (bounded scan falls
    // back to the full-session scan).
    let mut det = text_detector();
    for i in 0..9 {
        if i % 3 == 0 {
            let _ = det.record("looped", i);
        } else {
            let _ = det.record(&format!("filler-{i}"), i);
        }
    }
    let report = det.detect().expect("3 identical within 10 must trip");
    assert_eq!(
        report.window_start, None,
        "no consecutive run reaches the threshold → no run anchor"
    );
}

#[test]
fn text_note_tool_activity_clears_window() {
    let mut det = text_detector();
    for _ in 0..3 {
        let _ = det.record("looped", 0);
    }
    assert!(det.detect().is_some(), "trips before the tool turn");
    det.note_tool_activity();
    assert!(
        det.detect().is_none(),
        "a tool-call turn is progress and must clear the window"
    );
}

#[test]
fn text_reset_clears_window() {
    let mut det = text_detector();
    for _ in 0..3 {
        let _ = det.record("looped", 0);
    }
    assert!(det.detect().is_some());
    det.reset();
    assert!(det.detect().is_none(), "reset must clear the window");
}

#[test]
fn text_reset_after_recovery_allows_different_response() {
    // Regression (H-1): after a trip + recovery (which resets the window), a
    // *different* response must not re-trip on the stale key. Without the
    // reset, the old key stays ≥ threshold and detect() reports it for any
    // new text, trapping the model in a recovery cycle.
    let mut det = text_detector();
    for _ in 0..3 {
        let _ = det.record("looped", 0);
    }
    assert!(det.detect().is_some(), "trips on the repeated text");
    det.reset(); // the recovery path resets the detector
    assert!(
        det.record("a completely different response", 0).is_none(),
        "a different response after recovery must not re-trip on the stale key"
    );
    // But a genuine re-loop still trips after the threshold.
    let _ = det.record("looped", 0);
    let _ = det.record("looped", 0);
    let _ = det.record("looped", 0);
    assert!(det.detect().is_some(), "a true re-loop must still trip");
}

#[test]
fn text_detector_zero_window_and_threshold_clamped() {
    let mut det = TextLoopDetector::new(0, 0);
    assert!(
        det.record("x", 0).is_some(),
        "threshold 0 → 1: a single response trips"
    );
}

#[test]
fn text_detect_reports_active_loop_key() {
    // Two keys both reach the threshold; the one with the newest occurrence
    // (the loop the model is in now) is reported.
    let mut det = TextLoopDetector::new(10, 2);
    for _ in 0..2 {
        let _ = det.record("old-loop", 0);
    }
    for _ in 0..2 {
        let _ = det.record("new-loop", 0);
    }
    let report = det.detect().expect("must trip");
    assert_eq!(report.canonical_args, "new-loop");
}

// ---------------------------------------------------------------------------
// LoopReport::summary + text_loop_recovery_prompt
// ---------------------------------------------------------------------------

#[test]
fn summary_tool_call_unchanged() {
    let report = crate::agent::LoopReport {
        kind: LoopKind::ToolCall,
        tool_name: "bash".to_string(),
        canonical_args: "{}".to_string(),
        args_preview: "grep -n foo".to_string(),
        count: 8,
        removed: None,
        window_start: None,
    };
    assert_eq!(report.summary(), "bash \"grep -n foo\"");
}

#[test]
fn summary_text_echo_names_response() {
    let report = crate::agent::LoopReport {
        kind: LoopKind::TextEcho,
        tool_name: "response".to_string(),
        canonical_args: "I need to investigate".to_string(),
        args_preview: "I need to investigate".to_string(),
        count: 3,
        removed: None,
        window_start: None,
    };
    assert_eq!(
        report.summary(),
        "repeated response \"I need to investigate\""
    );
}

#[test]
fn text_recovery_prompt_names_text_and_budget() {
    let prompt = text_loop_recovery_prompt("I need to investigate…", 603, 1, 3);
    assert!(
        prompt.contains("I need to investigate…"),
        "must name the repeated text"
    );
    assert!(prompt.contains("603"), "must state the count");
    assert!(prompt.contains("1 of 3"), "must show the recovery budget");
    // It must steer toward a different action, not a repeat.
    assert!(prompt.to_lowercase().contains("different"));
}

#[test]
fn text_recovery_prompt_is_not_empty() {
    let prompt = text_loop_recovery_prompt("done", 3, 2, 3);
    assert_ne!(prompt.trim(), "");
    assert!(prompt.contains("2 of 3"));
}

// ---------------------------------------------------------------------------
// Regression: session 5b6b68d3 pattern
// ---------------------------------------------------------------------------

/// Regression test for the real text-echo loop in session `5b6b68d3`:
/// the same text-only response ("I need to investigate this further. Let me
/// check the details. …") repeated 602× with zero tool calls, driven by a
/// Stop-hook re-prompt cycle. A consecutive-run detector would trip, but the
/// tool-call detector never sees it (no calls). The text detector must trip
/// at the 3rd identical response.
#[test]
fn regression_5b6b68d3_text_echo_trips_at_third() {
    let mut det = text_detector();
    const RESPONSE: &str = "I need to investigate this further. Let me check the details.\
        I can see the `update_snapshot` system.";
    let mut tripped_at: Option<usize> = None;

    for i in 1..=10 {
        // The real response spanned multiple lines; normalization must keep
        // it a single stable key.
        let _ = det.record(&format!("{RESPONSE}\n"), 0);
        if tripped_at.is_none() && det.detect().is_some() {
            tripped_at = Some(i);
        }
    }

    let tripped_at = tripped_at.expect("the text-echo loop must trip the detector");
    assert_eq!(
        tripped_at, 3,
        "must trip at exactly the 3rd identical response"
    );
    let report = det.detect().expect("detector must be tripped");
    assert_eq!(report.kind, LoopKind::TextEcho);
    assert!(report.canonical_args.contains("update_snapshot"));
    assert_eq!(report.count, 10);
}

// ---------------------------------------------------------------------------
// find_context_loop_cut_index
// ---------------------------------------------------------------------------

use crate::agent::loop_detector::find_context_loop_cut_index;
use crate::session::{AgentMessage, ContentBlock, ToolCall};

/// Build an assistant message with a single tool call block.
fn assistant_with_tool_call(id: &str, name: &str, args: serde_json::Value) -> AgentMessage {
    AgentMessage::assistant_with_blocks(
        vec![ContentBlock::ToolCall {
            tool_call: ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments: args,
            },
        }],
        None,
    )
}

/// Build a minimal context: [system, user(task), ...messages].
fn context_with(messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    let mut ctx = vec![
        AgentMessage::System {
            content: "system prompt".to_string(),
        },
        AgentMessage::user("task".to_string()),
    ];
    ctx.extend(messages);
    ctx
}

#[test]
fn cut_index_finds_first_matching_tool_call() {
    let ctx = context_with(vec![
        assistant_with_tool_call("tc1", "bash", json!({"command": "ls"})),
        AgentMessage::Tool {
            tool_call_id: "tc1".to_string(),
            tool_name: "bash".to_string(),
            tool_arguments: json!({"command": "ls"}),
            result: "file.txt".to_string(),
            images: vec![],
            has_error: false,
            cancelled: false,
            rtk_original: None,
        },
        assistant_with_tool_call("tc2", "bash", json!({"command": "grep -n foo"})),
        AgentMessage::Tool {
            tool_call_id: "tc2".to_string(),
            tool_name: "bash".to_string(),
            tool_arguments: json!({"command": "grep -n foo"}),
            result: "match".to_string(),
            images: vec![],
            has_error: false,
            cancelled: false,
            rtk_original: None,
        },
        assistant_with_tool_call("tc3", "bash", json!({"command": "grep -n foo"})),
    ]);

    let target = canonical_args(&json!({"command": "grep -n foo"}));
    let idx = find_context_loop_cut_index(&ctx, "bash", &target);
    // First match is at index 4 (the second assistant message, 0-based:
    // system=0, user=1, assistant=2, tool=3, assistant=4).
    assert_eq!(idx, Some(4));
}

#[test]
fn cut_index_canonicalization_key_order() {
    let ctx = context_with(vec![assistant_with_tool_call(
        "tc1",
        "bash",
        json!({"command": "grep -n foo", "timeout": 30}),
    )]);

    // Different key order in the target — canonical form must match.
    let target = canonical_args(&json!({"timeout": 30, "command": "grep -n foo"}));
    let idx = find_context_loop_cut_index(&ctx, "bash", &target);
    assert_eq!(idx, Some(2));
}

#[test]
fn cut_index_floor_never_before_task_message() {
    // Only system + user in context — no assistant messages to match.
    let ctx = context_with(vec![]);
    let target = canonical_args(&json!({"command": "ls"}));
    let idx = find_context_loop_cut_index(&ctx, "bash", &target);
    assert_eq!(idx, None);
}

#[test]
fn cut_index_returns_none_when_no_match() {
    let ctx = context_with(vec![assistant_with_tool_call(
        "tc1",
        "read",
        json!({"path": "src/main.rs"}),
    )]);

    let target = canonical_args(&json!({"command": "grep -n foo"}));
    let idx = find_context_loop_cut_index(&ctx, "bash", &target);
    assert_eq!(idx, None);
}

// ---------------------------------------------------------------------------
// tokenize_thinking / jaccard_similarity
// ---------------------------------------------------------------------------

#[test]
fn tokenize_splits_lowercases_dedups() {
    let tokens = tokenize_thinking("Hello, world! hello World");
    assert_eq!(tokens, vec!["hello".to_string(), "world".to_string()]);
}

#[test]
fn tokenize_splits_on_punctuation_and_underscores() {
    let tokens = tokenize_thinking("read-file.ts: check `src/lib.rs` — done");
    assert_eq!(
        tokens,
        vec![
            "check".to_string(),
            "done".to_string(),
            "file".to_string(),
            "lib".to_string(),
            "read".to_string(),
            "rs".to_string(),
            "src".to_string(),
            "ts".to_string(),
        ]
    );
}

#[test]
fn tokenize_empty_text_yields_no_tokens() {
    assert_eq!(tokenize_thinking(""), Vec::<String>::new());
    assert_eq!(tokenize_thinking("  \n— "), Vec::<String>::new());
}

#[test]
fn jaccard_identical_is_one() {
    let a = tokenize_thinking("I need to verify a few more details");
    let b = tokenize_thinking("I need to verify a few more details");
    assert!((jaccard_similarity(&a, &b) - 1.0).abs() < f64::EPSILON);
}

#[test]
fn jaccard_disjoint_is_zero() {
    let a = tokenize_thinking("alpha beta gamma");
    let b = tokenize_thinking("delta epsilon zeta");
    assert!((jaccard_similarity(&a, &b)).abs() < f64::EPSILON);
}

#[test]
fn jaccard_both_empty_is_one() {
    let empty: Vec<String> = Vec::new();
    assert!((jaccard_similarity(&empty, &empty) - 1.0).abs() < f64::EPSILON);
}

#[test]
fn jaccard_partial_overlap() {
    // {a,b,c} vs {b,c,d}: inter=2, union=4 → 0.5
    let a = tokenize_thinking("a b c");
    let b = tokenize_thinking("b c d");
    assert!((jaccard_similarity(&a, &b) - 0.5).abs() < f64::EPSILON);
}

// ---------------------------------------------------------------------------
// ThinkingLoopDetector
// ---------------------------------------------------------------------------

/// Build a thinking detector with the default window/threshold/similarity.
fn thinking_detector() -> ThinkingLoopDetector {
    ThinkingLoopDetector::new(
        DEFAULT_THINKING_WINDOW,
        DEFAULT_THINKING_THRESHOLD,
        DEFAULT_THINKING_SIMILARITY,
    )
}

/// The canonical repeated thought from the sample session's spiral.
const SPIRAL_THOUGHT: &str =
    "I need to verify a few more details before I can finalize the implementation";

#[test]
fn thinking_detector_identical_repeats_trip_at_threshold() {
    let mut det = thinking_detector();
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
    let report = det.record(SPIRAL_THOUGHT);
    let report = report.expect("third identical block must trip");
    assert_eq!(report.kind, LoopKind::Thinking);
    assert_eq!(report.tool_name, "thinking");
    assert_eq!(report.count, 3);
    assert_eq!(report.canonical_args, SPIRAL_THOUGHT);
}

#[test]
fn thinking_detector_variant_repeats_trip() {
    // The sample session's repeats carried backtick/em-dash/whitespace
    // variants — an exact-key detector would miss this case.
    let mut det = thinking_detector();
    let _ = det.record(SPIRAL_THOUGHT);
    let _ = det
        .record("I need to verify a few more details — before I can finalize the implementation!");
    let report = det.record(
        "I need to verify a few more details, before I can finalize `the implementation`...",
    );
    let report = report.expect("fuzzy variants must trip");
    assert_eq!(report.kind, LoopKind::Thinking);
    assert_eq!(report.count, 3);
}

#[test]
fn thinking_detector_distinct_thoughts_never_trip() {
    let mut det = thinking_detector();
    let thoughts = [
        "First I will read the config file to understand the current settings",
        "Now I should check the session manager for persistence logic",
        "The token tracker lives in the context module, let me examine it",
        "I need to look at how compaction rewrites the history file",
        "Next step is reviewing the event loop drain behavior",
        "Let me check the status bar rendering code for usage display",
        "The provider layer handles SSE parsing and cancellation",
        "Finally I will verify the test suite covers these paths",
        "Reading the agent loop retry logic now",
        "Examining the history guard digest computation",
    ];
    for t in thoughts {
        assert_eq!(det.record(t), None, "distinct thought tripped: {t}");
    }
}

#[test]
fn thinking_detector_empty_thinking_not_recorded() {
    let mut det = thinking_detector();
    assert_eq!(det.record(""), None);
    assert_eq!(det.record("   \n  "), None);
    // Empty records must not count toward the threshold.
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
    assert_eq!(det.record(""), None);
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
}

#[test]
fn thinking_detector_window_eviction_drops_old_repeats() {
    // Window 3, threshold 3: three identical blocks, then enough distinct
    // blocks to evict all of them — no trip.
    let mut det = ThinkingLoopDetector::new(3, 3, DEFAULT_THINKING_SIMILARITY);
    let _ = det.record(SPIRAL_THOUGHT);
    let _ = det.record(SPIRAL_THOUGHT);
    let _ = det.record(SPIRAL_THOUGHT);
    // The third record trips (window full of repeats).
    // Now evict: record distinct thoughts until the repeats are gone.
    let mut det2 = ThinkingLoopDetector::new(3, 3, DEFAULT_THINKING_SIMILARITY);
    let _ = det2.record(SPIRAL_THOUGHT);
    let _ = det2.record(SPIRAL_THOUGHT);
    assert_eq!(
        det2.record("completely different reasoning about the layout module"),
        None
    );
    assert_eq!(
        det2.record("another distinct thought about session persistence"),
        None
    );
    assert_eq!(
        det2.record("yet another unrelated thought about token tracking"),
        None
    );
    let _ = det; // silence unused after the trip above
}

#[test]
fn thinking_detector_reset_clears_window() {
    let mut det = thinking_detector();
    let _ = det.record(SPIRAL_THOUGHT);
    let _ = det.record(SPIRAL_THOUGHT);
    det.reset();
    // After reset the two prior repeats are gone: one more record is not a trip.
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
}

#[test]
fn thinking_detector_threshold_boundary() {
    // Exactly threshold similar blocks trip; threshold - 1 does not.
    let mut det = ThinkingLoopDetector::new(10, 3, DEFAULT_THINKING_SIMILARITY);
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
    assert_eq!(det.record(SPIRAL_THOUGHT), None);
    assert!(det.record(SPIRAL_THOUGHT).is_some());
}

#[test]
fn thinking_detector_zero_window_and_threshold_clamped() {
    let mut det = ThinkingLoopDetector::new(0, 0, DEFAULT_THINKING_SIMILARITY);
    assert!(det.record(SPIRAL_THOUGHT).is_some());
}

#[test]
fn thinking_detector_honors_configured_similarity() {
    // A pair at exactly 0.8 Jaccard (4 shared / 5 union tokens): trips a
    // detector built with 0.75, but not one built with 0.95 — the configured
    // similarity is the trip condition.
    let a = "alpha beta gamma delta";
    let b = "alpha beta gamma delta epsilon";
    let sim = jaccard_similarity(&tokenize_thinking(a), &tokenize_thinking(b));
    assert!(
        (sim - 0.8).abs() < f64::EPSILON,
        "pair must be ~0.8, got {sim}"
    );

    // Loose detector (0.75): three ~0.8-similar blocks trip.
    let mut loose = ThinkingLoopDetector::new(10, 3, 0.75);
    assert_eq!(loose.record(a), None);
    assert_eq!(loose.record(b), None);
    assert!(
        loose.record(a).is_some(),
        "0.75 detector must trip on ~0.8-similar blocks"
    );

    // Strict detector (0.95): the same sequence never trips.
    let mut strict = ThinkingLoopDetector::new(10, 3, 0.95);
    assert_eq!(strict.record(a), None);
    assert_eq!(strict.record(b), None);
    assert_eq!(
        strict.record(a),
        None,
        "0.95 detector must not trip on ~0.8-similar blocks"
    );

    // Identical blocks (Jaccard 1.0) trip both.
    let mut strict2 = ThinkingLoopDetector::new(10, 3, 0.95);
    assert_eq!(strict2.record(a), None);
    assert_eq!(strict2.record(a), None);
    assert!(strict2.record(a).is_some());
}

#[test]
fn thinking_loop_recovery_prompt_names_reasoning_and_budget() {
    let prompt = thinking_loop_recovery_prompt("I need to verify…", 4, 1, 3);
    assert!(prompt.contains("I need to verify…"));
    assert!(prompt.contains("4 times"));
    assert!(prompt.contains("1 of 3"));
    assert!(prompt.contains("DIFFERENT action"));
}

#[test]
fn loop_report_summary_thinking_variant() {
    let report = LoopReport {
        kind: LoopKind::Thinking,
        tool_name: "thinking".to_string(),
        canonical_args: SPIRAL_THOUGHT.to_string(),
        args_preview: "I need to verify a few more details".to_string(),
        count: 3,
        removed: None,
        window_start: None,
    };
    assert_eq!(
        report.summary(),
        "repeated reasoning \"I need to verify a few more details\""
    );
}
