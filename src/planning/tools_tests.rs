//! Tests for the five `plan_*` tool handlers and `handle_plan_tool`.
//!
//! Covers arg parsing and result strings for each handler, plus the dispatch
//! (non-`plan_*` names return `None`).

use serde_json::json;
use tempfile::TempDir;

use crate::planning::state::planning_root;
use crate::planning::tools::{
    handle_plan_tool, plan_attest, plan_check, plan_init, plan_resolve, plan_set_active,
};

// ---- plan_init ----

#[test]
fn plan_init_creates_plan() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let out = plan_init(dir.path(), &json!({"name": "My Task"}));
    assert!(
        out.contains(&format!("PLAN_ID={date}-my-task")),
        "got: {out}"
    );
    assert!(out.contains("Read task_plan.md"));
}

#[test]
fn plan_init_default_name() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let out = plan_init(dir.path(), &json!({}));
    assert!(
        out.contains(&format!("PLAN_ID={date}-untitled")),
        "got: {out}"
    );
}

// ---- plan_resolve ----

#[test]
fn plan_resolve_no_plan() {
    let dir = TempDir::new().unwrap();
    assert_eq!(plan_resolve(dir.path(), &json!({})), "No active plan.");
}

#[test]
fn plan_resolve_active_plan() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let _ = plan_init(dir.path(), &json!({"name": "Task"}));
    let out = plan_resolve(dir.path(), &json!({}));
    assert!(out.contains(&format!("Plan: {date}-task")), "got: {out}");
    assert!(out.contains("Path:"));
}

// ---- plan_check ----

#[test]
fn plan_check_no_plan() {
    let dir = TempDir::new().unwrap();
    assert_eq!(plan_check(dir.path(), &json!({})), "No active plan.");
}

#[test]
fn plan_check_counts() {
    let dir = TempDir::new().unwrap();
    let _ = plan_init(dir.path(), &json!({"name": "Task"}));
    let out = plan_check(dir.path(), &json!({}));
    // The template has 7 phases, 1 in_progress.
    assert!(out.contains("1 in progress"), "got: {out}");
    assert!(out.contains("7 complete"), "got: {out}");
}

#[test]
fn plan_check_strict_stoppable() {
    let dir = TempDir::new().unwrap();
    let _ = plan_init(dir.path(), &json!({"name": "Task"}));
    let out = plan_check(dir.path(), &json!({"strict": true}));
    assert!(out.contains("Stoppable: false"), "got: {out}");
}

// ---- plan_attest ----

#[test]
fn plan_attest_no_plan() {
    let dir = TempDir::new().unwrap();
    let out = plan_attest(dir.path(), &json!({}));
    assert!(out.contains("No task_plan.md"), "got: {out}");
}

#[test]
fn plan_attest_attest_show_clear() {
    let dir = TempDir::new().unwrap();
    let _ = plan_init(dir.path(), &json!({"name": "Task"}));

    let out = plan_attest(dir.path(), &json!({"mode": "attest"}));
    assert!(out.contains("Locked"), "got: {out}");
    assert!(out.contains("SHA-256:"), "got: {out}");

    let out = plan_attest(dir.path(), &json!({"mode": "show"}));
    assert!(out.contains("Attestation:"), "got: {out}");

    let out = plan_attest(dir.path(), &json!({"mode": "clear"}));
    assert!(out.contains("Cleared"), "got: {out}");

    let out = plan_attest(dir.path(), &json!({"mode": "show"}));
    assert!(out.contains("No attestation set"), "got: {out}");
}

// ---- plan_set_active ----

#[test]
fn plan_set_active_show_none() {
    let dir = TempDir::new().unwrap();
    let out = plan_set_active(dir.path(), &json!({}));
    assert!(out.contains("No active plan set"), "got: {out}");
}

#[test]
fn plan_set_active_set_and_show() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let _ = plan_init(dir.path(), &json!({"name": "Task"}));
    // plan_init pins .active_plan, so show works.
    let out = plan_set_active(dir.path(), &json!({}));
    assert!(
        out.contains(&format!("Active plan: {date}-task")),
        "got: {out}"
    );
}

#[test]
fn plan_set_active_invalid_id() {
    let dir = TempDir::new().unwrap();
    let out = plan_set_active(dir.path(), &json!({"plan_id": "-bad"}));
    assert!(out.contains("Invalid plan id"), "got: {out}");
}

#[test]
fn plan_set_active_missing_plan() {
    let dir = TempDir::new().unwrap();
    let out = plan_set_active(dir.path(), &json!({"plan_id": "2026-11-29-missing"}));
    assert!(out.contains("No plan at"), "got: {out}");
}

// ---- handle_plan_tool dispatch ----

#[test]
fn handle_plan_tool_dispatch() {
    let dir = TempDir::new().unwrap();
    // Non-plan_* → None.
    assert!(handle_plan_tool("read", dir.path(), &json!({})).is_none());
    assert!(handle_plan_tool("bash", dir.path(), &json!({})).is_none());
    // plan_* → Some.
    assert!(handle_plan_tool("plan_resolve", dir.path(), &json!({})).is_some());
    assert!(handle_plan_tool("plan_check", dir.path(), &json!({})).is_some());
}

// ---- planning_root sanity (used by tools) ----

#[test]
fn planning_root_under_respondami() {
    let root = planning_root(std::path::Path::new("/p"));
    assert_eq!(root, std::path::Path::new("/p/.respondami/planning"));
}
