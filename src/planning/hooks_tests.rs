//! Tests for the three native planning hooks: `enforce_planning_update`, `gate_stop`,
//! `inject_plan`.
//!
//! Covers the Planning Update Rule counter thresholds, planning-file reset, management-
//! script exemption, the stop-gate stoppability rules, and the injection
//! markers + tamper block.

use std::path::Path;

use serde_json::json;
use tempfile::TempDir;

use crate::planning::hooks::{HookOutcome, enforce_planning_update, gate_stop, inject_plan};
use crate::planning::state::{ACTIVE_PLAN_FILE, PLAN_FILE, planning_root, write_attestation};

/// Create a plan with the given content and pin it as active.
fn make_active_plan(dir: &Path, id: &str, content: &str) {
    let root = planning_root(dir);
    let plan_dir = root.join(id);
    std::fs::create_dir_all(&plan_dir).unwrap();
    std::fs::write(plan_dir.join(PLAN_FILE), content).unwrap();
    std::fs::write(root.join(ACTIVE_PLAN_FILE), format!("{id}\n")).unwrap();
}

const INCOMPLETE: &str = "\
### Phase 1: A
- **Status:** in_progress

### Phase 2: B
- **Status:** pending
";

const COMPLETE: &str = "\
### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** complete
";

// ---- enforce_planning_update: no plan ----

#[test]
fn enforce_planning_update_no_plan_allows() {
    let dir = TempDir::new().unwrap();
    let outcome = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "x"})));
    assert!(matches!(outcome, HookOutcome::Allow));
}

// ---- enforce_planning_update: counter thresholds ----

#[test]
fn enforce_planning_update_read_threshold_blocks() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    // 4 reads → the 5th is blocked.
    for _ in 0..4 {
        let o = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "a.rs"})));
        assert!(matches!(o, HookOutcome::Allow));
    }
    let o = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "b.rs"})));
    assert!(matches!(o, HookOutcome::Block { .. }));
}

#[test]
fn enforce_planning_update_write_threshold_blocks() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    for _ in 0..2 {
        let o = enforce_planning_update(dir.path(), Some("write"), Some(&json!({"path": "a.rs"})));
        assert!(matches!(o, HookOutcome::Allow));
    }
    let o = enforce_planning_update(dir.path(), Some("write"), Some(&json!({"path": "b.rs"})));
    assert!(matches!(o, HookOutcome::Block { .. }));
}

#[test]
fn enforce_planning_update_bash_threshold_blocks() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    for _ in 0..6 {
        let o = enforce_planning_update(dir.path(), Some("bash"), Some(&json!({"command": "ls"})));
        assert!(matches!(o, HookOutcome::Allow));
    }
    let o = enforce_planning_update(dir.path(), Some("bash"), Some(&json!({"command": "ls"})));
    assert!(matches!(o, HookOutcome::Block { .. }));
}

// ---- enforce_planning_update: planning-file reset ----

#[test]
fn enforce_planning_update_write_planning_resets_counters() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    // Trip the read threshold.
    for _ in 0..4 {
        let _ = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "a.rs"})));
    }
    // Writing to findings.md resets all counters.
    let o = enforce_planning_update(
        dir.path(),
        Some("write"),
        Some(&json!({"path": ".respondami/planning/2026-11-29-x/findings.md"})),
    );
    assert!(matches!(o, HookOutcome::Allow));
    // The next read is allowed again (counter reset).
    let o = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "b.rs"})));
    assert!(matches!(o, HookOutcome::Allow));
}

#[test]
fn enforce_planning_update_read_planning_exempt() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    // Reading a planning file never counts.
    for _ in 0..10 {
        let o = enforce_planning_update(
            dir.path(),
            Some("read"),
            Some(&json!({"path": ".respondami/planning/2026-11-29-x/task_plan.md"})),
        );
        assert!(matches!(o, HookOutcome::Allow));
    }
}

// ---- enforce_planning_update: status rollup in the block message (regression) ----

#[test]
fn enforce_planning_update_block_message_rollup_shows_statuses() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    // Trip the read threshold.
    for _ in 0..4 {
        let _ = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "a.rs"})));
    }
    let o = enforce_planning_update(dir.path(), Some("read"), Some(&json!({"path": "b.rs"})));
    let HookOutcome::Block { message } = o else {
        panic!("expected Block");
    };
    // The rollup must show the real statuses, not `unknown`.
    assert!(
        message.starts_with("Planning Update Rule: persist your findings"),
        "unexpected block prefix: {message}"
    );
    assert!(
        message.contains("Phase 1: in_progress"),
        "missing Phase 1 status: {message}"
    );
    assert!(
        message.contains("Phase 2: pending"),
        "missing Phase 2 status: {message}"
    );
    assert!(
        !message.contains("unknown"),
        "rollup contains unknown: {message}"
    );
}

// ---- enforce_planning_update: management-script exemption ----

#[test]
fn enforce_planning_update_skill_script_exempt() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    // Skill management scripts never count.
    for _ in 0..10 {
        let o = enforce_planning_update(
            dir.path(),
            Some("bash"),
            Some(&json!({"command": "sh scripts/init-session.sh"})),
        );
        assert!(matches!(o, HookOutcome::Allow));
    }
}

// ---- gate_stop ----

#[test]
fn gate_stop_no_plan_allows() {
    let dir = TempDir::new().unwrap();
    assert!(matches!(gate_stop(dir.path()), HookOutcome::Allow));
}

#[test]
fn gate_stop_incomplete_blocks() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    let o = gate_stop(dir.path());
    assert!(matches!(o, HookOutcome::Block { .. }));
}

#[test]
fn gate_stop_complete_allows() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", COMPLETE);
    assert!(matches!(gate_stop(dir.path()), HookOutcome::Allow));
}

#[test]
fn gate_stop_blocked_no_in_progress_allows() {
    let dir = TempDir::new().unwrap();
    let content = "\
### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** blocked
";
    make_active_plan(dir.path(), "2026-11-29-x", content);
    assert!(matches!(gate_stop(dir.path()), HookOutcome::Allow));
}

// ---- inject_plan: precompact markers ----

#[test]
fn inject_plan_precompact_markers() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    let o = inject_plan(dir.path(), "precompact");
    let HookOutcome::Inject { context } = o else {
        panic!("expected Inject");
    };
    assert!(context.contains("===BEGIN PLAN DATA==="));
    assert!(context.contains("===END PLAN DATA==="));
    assert!(context.contains("### Phase 1: A"));
}

#[test]
fn inject_plan_no_plan_allows() {
    let dir = TempDir::new().unwrap();
    assert!(matches!(
        inject_plan(dir.path(), "precompact"),
        HookOutcome::Allow
    ));
}

// ---- inject_plan: pretool current-phase fallback (regression) ----

#[test]
fn inject_plan_pretool_fallback_picks_in_progress() {
    let dir = TempDir::new().unwrap();
    // No `## Current Phase` field; Phase 2 is in_progress (bullet-prefixed).
    let content = "\
### Phase 1: A
- **Status:** complete

### Phase 2: B
- **Status:** in_progress
";
    make_active_plan(dir.path(), "2026-11-29-x", content);
    let o = inject_plan(dir.path(), "pretool");
    let HookOutcome::Inject { context } = o else {
        panic!("expected Inject");
    };
    assert!(
        context.contains("## Current Phase Phase 2: B"),
        "missing current phase: {context}"
    );
}

// ---- inject_plan: tamper block ----

#[test]
fn inject_plan_tamper_block() {
    let dir = TempDir::new().unwrap();
    make_active_plan(dir.path(), "2026-11-29-x", INCOMPLETE);
    // Attest the current content, then tamper.
    let plan = crate::planning::state::resolve_plan_dir(dir.path()).unwrap();
    let hash = crate::planning::state::sha256_file(&plan.plan_file()).unwrap();
    write_attestation(&plan, &hash).unwrap();
    std::fs::write(plan.plan_file(), "TAMPERED").unwrap();

    let o = inject_plan(dir.path(), "precompact");
    let HookOutcome::Inject { context } = o else {
        panic!("expected Inject");
    };
    assert!(context.contains("[PLAN TAMPERED"));
}

// ---- HookOutcome accessors ----

#[test]
fn hook_outcome_accessors() {
    assert_eq!(HookOutcome::Allow.exit_code(), 0);
    assert_eq!(
        HookOutcome::Block {
            message: "m".into()
        }
        .exit_code(),
        2
    );
    assert_eq!(
        HookOutcome::Inject {
            context: "c".into()
        }
        .stdout(),
        "c"
    );
    assert_eq!(
        HookOutcome::Block {
            message: "m".into()
        }
        .stderr(),
        "m"
    );
}

#[test]
fn smart_head_includes_fix_sections() {
    let dir = TempDir::new().unwrap();
    let content = "\
## Goal
Do the thing.

### Phase 1: A
- **Status:** complete

### Fix 1: Review — H-1
- **Status:** complete

### Phase 2: B
- **Status:** pending
";
    make_active_plan(dir.path(), "2026-11-29-x", content);
    let o = inject_plan(dir.path(), "pretool");
    let HookOutcome::Inject { context } = o else {
        panic!("expected Inject");
    };
    let p1 = context.find("Phase 1: complete").expect("Phase 1 rollup");
    let fx = context.find("Fix 1: complete").expect("Fix 1 rollup");
    let p2 = context.find("Phase 2: pending").expect("Phase 2 rollup");
    assert!(p1 < fx && fx < p2, "rollup not in file order: {context}");
}

#[test]
fn gate_stop_fix_sections() {
    let dir = TempDir::new().unwrap();
    let mut complete = String::new();
    for n in 1..=7 {
        complete.push_str(&format!("### Phase {n}: P{n}\n- **Status:** complete\n\n"));
    }
    for n in 1..=10 {
        complete.push_str(&format!(
            "### Fix {n}: Review — finding {n}\n- **Status:** complete\n\n"
        ));
    }
    make_active_plan(dir.path(), "2026-11-29-x", &complete);
    assert!(matches!(gate_stop(dir.path()), HookOutcome::Allow));

    let pending_fix = "\
### Phase 1: A
- **Status:** complete

### Fix 1: Review — H-1
- **Status:** pending
";
    make_active_plan(dir.path(), "2026-11-29-x", pending_fix);
    assert!(matches!(gate_stop(dir.path()), HookOutcome::Block { .. }));
}

#[test]
fn inject_plan_pretool_selects_fix_in_progress() {
    let dir = TempDir::new().unwrap();
    let content = "\
## Goal
Do the thing.

### Phase 1: A
- **Status:** complete

### Fix 1: Review — H-1
- **Status:** in_progress

### Phase 2: B
- **Status:** pending
";
    make_active_plan(dir.path(), "2026-11-29-x", content);
    let o = inject_plan(dir.path(), "pretool");
    let HookOutcome::Inject { context } = o else {
        panic!("expected Inject");
    };
    assert!(
        context.contains("## Current Phase Fix 1: Review — H-1"),
        "missing current Fix: {context}"
    );
}

#[test]
fn inject_plan_pretool_in_progress_beats_blocked_field() {
    // Field names a blocked section while another is in_progress: first
    // in_progress wins (review pass 3, M-1).
    let dir = TempDir::new().unwrap();
    let content = "\
## Goal
Do the thing.

## Current Phase
Phase 2

### Phase 1: A
- **Status:** in_progress

### Phase 2: B
- **Status:** blocked
";
    make_active_plan(dir.path(), "2026-11-29-x", content);
    let o = inject_plan(dir.path(), "pretool");
    let HookOutcome::Inject { context } = o else {
        panic!("expected Inject");
    };
    assert!(
        context.contains("## Current Phase Phase 1: A"),
        "expected in_progress Phase 1: {context}"
    );
    assert!(
        context.contains("in_progress — using Phase 1"),
        "expected warning: {context}"
    );
}
