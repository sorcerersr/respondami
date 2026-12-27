//! `current_phase`: the `(current, total)` phase pair for the status bar.
//!
//! The status bar shows `impl (N/M)` during `implement`. `N` is the ordinal
//! position (1-based) of the current section in the unified Phase/Fix list
//! and `M` the total number of sections. The current section is resolved
//! from the section statuses and the `## Current Phase` field (which may
//! name `Phase N` or `Fix N`).

use crate::planning::check::{parse_sections, resolve_current_ordinal};
use crate::planning::state::ResolvedPlan;

/// The `(current, total)` phase pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhasePair {
    /// The current section's ordinal position (1-based).
    pub current: usize,
    /// The total number of Phase/Fix sections.
    pub total: usize,
}

/// Read the current phase pair from a plan.
///
/// Returns `None` when the plan has no sections. The current section is the
/// first `in_progress` section; the `## Current Phase` field is honored
/// only when its section is `blocked` or the first `pending` section;
/// otherwise the first `blocked`/`pending` section, else 1.
#[must_use]
pub fn current_phase(plan: &ResolvedPlan) -> Option<PhasePair> {
    let Ok(content) = std::fs::read_to_string(plan.plan_file()) else {
        return None;
    };
    let sections = parse_sections(&content);
    if sections.is_empty() {
        return None;
    }
    let current = resolve_current_ordinal(&content, &sections);
    Some(PhasePair {
        current,
        total: sections.len(),
    })
}
