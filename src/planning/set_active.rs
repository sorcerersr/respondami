//! `set_active_plan`: switch the active plan pointer.
//!
//! Mirrors `set-active-plan.sh`. No args → show current; with an arg → set.

use std::path::Path;

use crate::planning::state::{
    is_valid_plan_id, planning_root, ACTIVE_PLAN_FILE,
};

/// `set_active_plan`: show or set the active plan.
///
/// `plan_id` is `None` to show the current active plan, or `Some(id)` to set
/// it. Returns a human-readable result string.
#[must_use]
pub fn set_active_plan(cwd: &Path, plan_id: Option<&str>) -> String {
    let root = planning_root(cwd);

    let Some(id) = plan_id else {
        // Show current.
        let Ok(content) = std::fs::read_to_string(root.join(ACTIVE_PLAN_FILE)) else {
            return "No active plan set.".to_string();
        };
        let id = content.trim();
        if id.is_empty() {
            return "No active plan set.".to_string();
        }
        if is_valid_plan_id(id) && root.join(id).join("task_plan.md").exists() {
            return format!(
                "Active plan: {id}\nPath: {}",
                root.join(id).display()
            );
        }
        return format!(
            "Active plan pointer is stale: {id} (no such plan). Run set_active with a valid plan id."
        );
    };

    // Set the active plan.
    if !is_valid_plan_id(id) {
        return format!("Invalid plan id: {id}");
    }
    let dir = root.join(id);
    if !dir.join("task_plan.md").exists() {
        return format!(
            "No plan at {}. Available plans: {}",
            dir.display(),
            list_plan_ids(&root)
        );
    }
    if let Err(e) = std::fs::write(root.join(ACTIVE_PLAN_FILE), format!("{id}\n")) {
        return format!("Failed to write .active_plan: {e}");
    }
    format!(
        "Active plan set to: {id}\nPath: {}\n(export PLAN_ID={id} to pin this terminal)",
        dir.display()
    )
}

/// List the plan ids in the planning root.
fn list_plan_ids(root: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(root) else {
        return "(none)".to_string();
    };
    let ids: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| root.join(name).join("task_plan.md").exists())
        .collect();
    if ids.is_empty() {
        "(none)".to_string()
    } else {
        ids.join(", ")
    }
}
