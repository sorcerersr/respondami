//! `current_phase`: the `(current, total)` phase pair for the status bar.
//!
//! The status bar shows `impl (N/M)` during `implement`. This reads the
//! `## Current Phase` field (cross-checked against the phase statuses) and the
//! total phase count.

use crate::planning::check::parse_status_counts;
use crate::planning::state::ResolvedPlan;

/// The `(current, total)` phase pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhasePair {
    /// The current phase number (1-based).
    pub current: usize,
    /// The total number of phases.
    pub total: usize,
}

/// Read the current phase pair from a plan.
///
/// Returns `None` when the plan has no phases. The current phase is the
/// `## Current Phase` field number, cross-checked against the statuses
/// (an `in_progress` phase wins over the field; the field wins over the first
/// `blocked`/`pending`).
#[must_use]
pub fn current_phase(plan: &ResolvedPlan) -> Option<PhasePair> {
    let Ok(content) = std::fs::read_to_string(plan.plan_file()) else {
        return None;
    };
    let counts = parse_status_counts(&content);
    if counts.total == 0 {
        return None;
    }
    let current = resolve_current_phase(&content, counts.total);
    Some(PhasePair {
        current,
        total: counts.total,
    })
}

/// Resolve the current phase number from the content.
fn resolve_current_phase(content: &str, total: usize) -> usize {
    // 1. An in_progress phase wins.
    let in_progress = first_phase_with_status(content, "in_progress");
    if let Some(n) = in_progress {
        return n.min(total);
    }
    // 2. The `## Current Phase` field.
    if let Some(n) = current_phase_field(content) {
        return n.min(total);
    }
    // 3. The first blocked/pending phase.
    if let Some(n) = first_phase_with_status(content, "blocked") {
        return n.min(total);
    }
    if let Some(n) = first_phase_with_status(content, "pending") {
        return n.min(total);
    }
    // 4. Default to 1.
    1
}

/// The `## Current Phase` field number (e.g. `Phase 3` → 3).
fn current_phase_field(content: &str) -> Option<usize> {
    let lines = content.lines().collect::<Vec<_>>();
    for (i, line) in lines.iter().enumerate() {
        if line.trim() == "## Current Phase" {
            // The value is on the next non-empty line.
            for next in &lines[i + 1..] {
                let t = next.trim();
                if t.is_empty() {
                    continue;
                }
                if let Some(num) = t.strip_prefix("Phase") {
                    return num.trim().parse().ok();
                }
                break;
            }
        }
    }
    None
}

/// The first `### Phase N` whose `**Status:**` is `status`.
///
/// The status line may be bullet-prefixed (`- **Status:** in_progress`), so a
/// leading `- ` is stripped before matching.
fn first_phase_with_status(content: &str, status: &str) -> Option<usize> {
    let mut phase_num: Option<usize> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("### Phase") {
            phase_num = phase_number(trimmed);
        }
        let status_line = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        if let Some(n) = phase_num
            && let Some(s) = status_line.strip_prefix("**Status:**")
                && s.trim() == status {
                    return Some(n);
                }
    }
    None
}

/// Extract the phase number from a `### Phase N: title` line.
fn phase_number(line: &str) -> Option<usize> {
    let after = line.strip_prefix("### Phase")?;
    let num_str: String = after
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    num_str.parse().ok()
}
