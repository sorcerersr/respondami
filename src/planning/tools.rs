//! The five `plan_*` tool handlers.
//!
//! These are intercepted in the agent loop (like `activate_skill`) and call the
//! planning fns directly, returning a result string as the tool result. No
//! process spawn.

use std::path::Path;

use crate::planning::attest::{AttestMode, attest_plan};
use crate::planning::check::{check_complete, status_summary};
use crate::planning::init::init_session;
use crate::planning::set_active::set_active_plan;
use crate::planning::state::resolve_plan_dir;

/// `plan_init`: create a new plan.
///
/// Args: `name` (the project name).
#[must_use]
pub fn plan_init(cwd: &Path, input: &serde_json::Value) -> String {
    let name = input
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("untitled")
        .to_string();
    match init_session(cwd, &name) {
        Ok(result) => format!(
            "PLAN_ID={}\nPlan created at {}{}\nRead task_plan.md, findings.md, and progress.md from that directory.",
            result.plan_id,
            result.dir.display(),
            if result.note.is_empty() {
                String::new()
            } else {
                format!(" {r}", r = result.note)
            }
        ),
        Err(e) => e,
    }
}

/// `plan_resolve`: resolve the active plan directory.
#[must_use]
pub fn plan_resolve(cwd: &Path, _input: &serde_json::Value) -> String {
    match resolve_plan_dir(cwd) {
        Some(plan) => format!(
            "Plan: {}\nPath: {}",
            plan.dir.file_name().unwrap_or_default().to_string_lossy(),
            plan.dir.display()
        ),
        None => "No active plan.".to_string(),
    }
}

/// `plan_check`: check plan completion.
///
/// Args: `strict` (optional bool, for the Stop-gate stoppability).
#[must_use]
pub fn plan_check(cwd: &Path, input: &serde_json::Value) -> String {
    let strict = input
        .get("strict")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let Some(plan) = resolve_plan_dir(cwd) else {
        return "No active plan.".to_string();
    };
    let counts = check_complete(&plan);
    let mut out = format!(
        "{}\n{}/{} complete, {} in progress, {} pending, {} blocked",
        status_summary(&counts),
        counts.complete,
        counts.total,
        counts.in_progress,
        counts.pending,
        counts.blocked
    );
    if strict {
        out.push_str(&format!("\nStoppable: {}", counts.stoppable()));
    }
    out
}

/// `plan_attest`: attest / show / clear the plan attestation.
///
/// Args: `mode` (`"attest"` default, `"show"`, `"clear"`).
#[must_use]
pub fn plan_attest(cwd: &Path, input: &serde_json::Value) -> String {
    let mode = match input
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("attest")
    {
        "show" => AttestMode::Show,
        "clear" => AttestMode::Clear,
        _ => AttestMode::Attest,
    };
    attest_plan(cwd, mode)
}

/// `plan_set_active`: show or set the active plan.
///
/// Args: `plan_id` (optional; omit to show the current).
#[must_use]
pub fn plan_set_active(cwd: &Path, input: &serde_json::Value) -> String {
    let plan_id = input.get("plan_id").and_then(|v| v.as_str());
    set_active_plan(cwd, plan_id)
}

/// Dispatch a `plan_*` tool call to its handler.
///
/// Returns `Some(result)` when `name` is a `plan_*` tool, `None` otherwise
/// (the caller then falls through to normal tool execution).
#[must_use]
pub fn handle_plan_tool(name: &str, cwd: &Path, input: &serde_json::Value) -> Option<String> {
    Some(match name {
        "plan_init" => plan_init(cwd, input),
        "plan_resolve" => plan_resolve(cwd, input),
        "plan_check" => plan_check(cwd, input),
        "plan_attest" => plan_attest(cwd, input),
        "plan_set_active" => plan_set_active(cwd, input),
        _ => return None,
    })
}
