//! `check_complete`: parse phase statuses from `task_plan.md`.
//!
//! Mirrors `check-complete.sh`. Counts `### Phase` lines and `**Status:**`
//! values, and reports stoppability for the Stop hook.

use std::path::Path;

use crate::planning::state::ResolvedPlan;

/// The parsed phase-status counts for a plan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub total: usize,
    pub complete: usize,
    pub in_progress: usize,
    pub pending: usize,
    pub blocked: usize,
}

impl StatusCounts {
    /// True when the plan is stoppable (strict mode):
    /// no `in_progress` AND at least one `blocked`, OR all complete.
    #[must_use]
    pub fn stoppable(&self) -> bool {
        (self.in_progress == 0 && self.blocked > 0)
            || (self.complete == self.total && self.total > 0)
    }
}

/// Parse the phase-status counts from a plan's `task_plan.md`.
///
/// Returns zero counts when the plan file is missing or has no phases.
#[must_use]
pub fn check_complete(plan: &ResolvedPlan) -> StatusCounts {
    let Ok(content) = std::fs::read_to_string(plan.plan_file()) else {
        return StatusCounts::default();
    };
    parse_status_counts(&content)
}

/// Parse phase-status counts from `task_plan.md` content.
///
/// `TOTAL` = count of `### Phase` lines. `COMPLETE`/`IN_PROGRESS`/`PENDING`/
/// `BLOCKED` = counts of `**Status:** <v>`; if all four are zero, fall back to
/// inline `[<v>]` markers.
#[must_use]
pub fn parse_status_counts(content: &str) -> StatusCounts {
    let mut counts = StatusCounts::default();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("### Phase") {
            counts.total += 1;
        }
        if let Some(status) = extract_status(trimmed) {
            match status {
                "complete" => counts.complete += 1,
                "in_progress" => counts.in_progress += 1,
                "pending" => counts.pending += 1,
                "blocked" => counts.blocked += 1,
                _ => {}
            }
        }
    }
    // Fallback to inline [status] markers if all zero.
    if counts.complete + counts.in_progress + counts.pending + counts.blocked == 0 {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(status) = extract_inline_status(trimmed) {
                match status {
                    "complete" => counts.complete += 1,
                    "in_progress" => counts.in_progress += 1,
                    "pending" => counts.pending += 1,
                    "blocked" => counts.blocked += 1,
                    _ => {}
                }
            }
        }
    }
    counts
}

/// Extract a `**Status:** <v>` value from a line.
///
/// The value may be bullet-prefixed (`- **Status:** complete`), so strip a
/// leading `- ` bullet before matching (parity with the shell `grep -cF`
/// substring match). The line must be trimmed by the caller.
#[must_use]
pub(crate) fn extract_status(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("- ").unwrap_or(line);
    let rest = rest.strip_prefix("**Status:**")?;
    Some(rest.trim())
}

/// Extract an inline `[<v>]` status marker from a line (fallback).
fn extract_inline_status(line: &str) -> Option<&str> {
    let start = line.find('[')?;
    let rest = &line[start + 1..];
    let end = rest.find(']')?;
    let value = rest[..end].trim();
    match value {
        "complete" | "in_progress" | "pending" | "blocked" => Some(value),
        _ => None,
    }
}

/// The manual-mode status text (for the Stop hook's reason).
#[must_use]
pub fn status_summary(counts: &StatusCounts) -> String {
    format!(
        "{} phases complete ({} in progress, {} pending)",
        counts.complete, counts.in_progress, counts.pending
    )
}

/// Check a plan by path (convenience for the tool).
#[must_use]
pub fn check_complete_path(plan_file: &Path) -> StatusCounts {
    let plan = ResolvedPlan {
        dir: plan_file.parent().unwrap_or(Path::new(".")).to_path_buf(),
        scoped: true,
    };
    check_complete(&plan)
}
