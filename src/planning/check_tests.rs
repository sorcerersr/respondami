//! Tests for `check_complete` / `parse_status_counts` / `status_summary`.
//!
//! Covers the `**Status:**` counting, the inline `[status]` fallback,
//! `stoppable()` rules, and the no-plan zero case.

use tempfile::TempDir;

use crate::planning::check::{StatusCounts, check_complete, parse_status_counts, status_summary};
use crate::planning::state::{PLAN_FILE, ResolvedPlan, planning_root};

// ---- parse_status_counts: **Status:** lines ----

#[test]
fn parse_counts_status_lines() {
    let content = "\
### Phase 1: A
- [x] done
- **Status:** complete

### Phase 2: B
- [ ] todo
- **Status:** in_progress

### Phase 3: C
- [ ] todo
- **Status:** pending

### Phase 4: D
- [ ] todo
- **Status:** blocked
";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 4);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.in_progress, 1);
    assert_eq!(counts.pending, 1);
    assert_eq!(counts.blocked, 1);
}

#[test]
fn parse_counts_no_phases_is_zero() {
    let counts = parse_status_counts("no phases here");
    assert_eq!(counts, StatusCounts::default());
}

// ---- parse_status_counts: inline fallback ----

#[test]
fn parse_counts_inline_fallback() {
    // No `**Status:**` lines → fall back to inline `[status]` markers.
    let content = "\
### Phase 1: A [complete]
### Phase 2: B [in_progress]
";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 2);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.in_progress, 1);
}

#[test]
fn parse_counts_status_lines_win_over_inline() {
    // `**Status:**` lines present → no inline fallback.
    let content = "\
### Phase 1: A [complete]
- **Status:** in_progress
";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 1);
    assert_eq!(counts.complete, 0);
    assert_eq!(counts.in_progress, 1);
}

// ---- stoppable() ----

#[test]
fn stoppable_all_complete() {
    let counts = StatusCounts {
        total: 2,
        complete: 2,
        in_progress: 0,
        pending: 0,
        blocked: 0,
    };
    assert!(counts.stoppable());
}

#[test]
fn stoppable_blocked_no_in_progress() {
    let counts = StatusCounts {
        total: 3,
        complete: 1,
        in_progress: 0,
        pending: 1,
        blocked: 1,
    };
    assert!(counts.stoppable());
}

#[test]
fn not_stoppable_in_progress() {
    let counts = StatusCounts {
        total: 3,
        complete: 1,
        in_progress: 1,
        pending: 1,
        blocked: 0,
    };
    assert!(!counts.stoppable());
}

#[test]
fn not_stoppable_zero_total() {
    let counts = StatusCounts::default();
    assert!(!counts.stoppable());
}

// ---- status_summary ----

#[test]
fn status_summary_text() {
    let counts = StatusCounts {
        total: 5,
        complete: 2,
        in_progress: 1,
        pending: 2,
        blocked: 0,
    };
    assert_eq!(
        status_summary(&counts),
        "2 sections complete (1 in progress, 2 pending)"
    );
}

// ---- check_complete (file-based) ----

#[test]
fn check_complete_missing_file_is_zero() {
    let dir = TempDir::new().unwrap();
    let plan = ResolvedPlan {
        dir: planning_root(dir.path()).join("2026-11-29-x"),
        scoped: true,
    };
    assert_eq!(check_complete(&plan), StatusCounts::default());
}

#[test]
fn check_complete_reads_file() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = root.join("2026-11-29-x");
    std::fs::create_dir_all(&plan_dir).unwrap();
    std::fs::write(
        plan_dir.join(PLAN_FILE),
        "### Phase 1: A\n- **Status:** complete\n### Phase 2: B\n- **Status:** in_progress\n",
    )
    .unwrap();
    let plan = ResolvedPlan {
        dir: plan_dir,
        scoped: true,
    };
    let counts = check_complete(&plan);
    assert_eq!(counts.total, 2);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.in_progress, 1);
}

// ---- Fix sections (AC-1, AC-2, AC-3, AC-8) ----

#[test]
fn parse_counts_fix_sections_complete_are_stoppable() {
    // Regression for session cca1b423: 7 phases + 10 Fix sections all complete.
    let mut content = String::new();
    for n in 1..=7 {
        content.push_str(&format!("### Phase {n}: P{n}\n- **Status:** complete\n\n"));
    }
    for n in 1..=10 {
        content.push_str(&format!(
            "### Fix {n}: Review — finding {n}\n- **Status:** complete\n\n"
        ));
    }
    let counts = parse_status_counts(&content);
    assert_eq!(counts.total, 17);
    assert_eq!(counts.complete, 17);
    assert_eq!(counts.in_progress, 0);
    assert_eq!(counts.pending, 0);
    assert!(counts.stoppable());
}

#[test]
fn parse_counts_stray_and_duplicate_status() {
    let content = "\
- **Status:** complete

### Phase 1: A
- **Status:** pending
- **Status:** complete

## Key Questions
- **Status:** pending
";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 1);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.pending, 0);
    assert!(counts.stoppable());
}

#[test]
fn parse_counts_status_after_level2_heading_does_not_leak() {
    // A Status line under a `## ` heading after the last section must not
    // overwrite that section's status (review pass 1, M-1).
    let content = "\
### Phase 1: A\n- **Status:** complete\n\n## Key Questions\n- **Status:** pending\n";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 1);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.pending, 0);
    assert!(counts.stoppable());
}

#[test]
fn stoppable_fix_blocked_and_in_progress() {
    let in_progress = "\
### Phase 1: A
- **Status:** complete

### Fix 1: Review — H-1
- **Status:** in_progress
";
    let counts = parse_status_counts(in_progress);
    assert_eq!(counts.total, 2);
    assert!(!counts.stoppable());

    let pending = "\
### Phase 1: A
- **Status:** complete

### Fix 1: Review — H-1
- **Status:** pending
";
    assert!(!parse_status_counts(pending).stoppable());

    let blocked = "\
### Phase 1: A
- **Status:** complete

### Fix 1: Review — H-1
- **Status:** blocked
";
    assert!(parse_status_counts(blocked).stoppable());
}

#[test]
fn parse_counts_inline_fallback_scoped() {
    let content = "\
### Phase 1: A [complete]
### Phase 2: B [pending]

## Key Questions
1. Some note [complete]
";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 2);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.pending, 1);
}

#[test]
fn parse_counts_inline_fallback_on_fix_heading() {
    let content = "\
### Phase 1: A [complete]
### Fix 1: Review — H-1 [in_progress]
";
    let counts = parse_status_counts(content);
    assert_eq!(counts.total, 2);
    assert_eq!(counts.complete, 1);
    assert_eq!(counts.in_progress, 1);
}

// ---- split implementation phases ----

#[test]
fn split_implementation_plan_counts_and_stoppable() {
    // Three implementation phases (9 sections total): counts and stoppability
    // work for totals above the 7-phase default.
    let in_progress = "\
### Phase 1: Requirements & Discovery
- **Status:** complete

### Phase 2: Planning & Structure
- **Status:** complete

### Phase 3: Implementation — Parser
- **Status:** complete

### Phase 4: Implementation — Provider
- **Status:** in_progress

### Phase 5: Implementation — TUI
- **Status:** pending

### Phase 6: Testing & Verification
- **Status:** pending

### Phase 7: Acceptance
- **Status:** pending

### Phase 8: Review
- **Status:** pending

### Phase 9: Delivery
- **Status:** pending
";
    let counts = parse_status_counts(in_progress);
    assert_eq!(counts.total, 9);
    assert_eq!(counts.complete, 3);
    assert_eq!(counts.in_progress, 1);
    assert_eq!(counts.pending, 5);
    assert!(!counts.stoppable());

    let all_complete = in_progress
        .replace("in_progress", "complete")
        .replace("pending", "complete");
    let counts = parse_status_counts(&all_complete);
    assert_eq!(counts.total, 9);
    assert_eq!(counts.complete, 9);
    assert!(counts.stoppable());
}
