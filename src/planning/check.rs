//! `check_complete`: parse phase statuses from `task_plan.md`.
//!
//! Mirrors `check-complete.sh`. Counts `### Phase` and `### Fix` sections and
//! their `**Status:**` values, and reports stoppability for the Stop hook.
//! Status lines are attributed to the most recent section heading, so stray
//! status lines and duplicates cannot inflate the counts.

use std::path::Path;

use crate::planning::state::ResolvedPlan;

/// The kind of a plan section: a `### Phase` or a `### Fix` heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SectionKind {
    Phase,
    Fix,
}

impl SectionKind {
    /// The heading label (`Phase` or `Fix`) for display.
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Phase => "Phase",
            Self::Fix => "Fix",
        }
    }
}

/// A parsed `### Phase` / `### Fix` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanSection {
    pub(crate) kind: SectionKind,
    pub(crate) num: usize,
    pub(crate) title: String,
    /// The last recognized `**Status:**` value, or empty when none.
    pub(crate) status: String,
    /// The section body, including the heading line.
    pub(crate) section: String,
}

/// Parse all `### Phase N` / `### Fix N` sections from `task_plan.md` content.
///
/// A heading opens a section only when a digit follows `Phase`/`Fix`. Status
/// lines are attributed to the most recent section; the last recognized
/// status wins. Lines outside a section are ignored.
#[must_use]
pub(crate) fn parse_sections(content: &str) -> Vec<PlanSection> {
    let mut result: Vec<PlanSection> = Vec::new();
    let mut current: Option<PlanSection> = None;
    for line in content.lines() {
        let trimmed = line.trim_start();
        // A `## ` heading ends the current section (e.g. `## Key Questions`);
        // a stray Status line under it must not overwrite the last section.
        if trimmed.starts_with("## ")
            && let Some(prev) = current.take()
        {
            result.push(prev);
        }
        if let Some((kind, num, title)) = section_heading(trimmed) {
            if let Some(prev) = current.take() {
                result.push(prev);
            }
            current = Some(PlanSection {
                kind,
                num,
                title,
                status: String::new(),
                section: String::new(),
            });
        }
        if let Some(section) = current.as_mut() {
            if let Some(status) = extract_status(line.trim())
                && is_recognized_status(status)
            {
                section.status = status.to_string();
            }
            section.section.push_str(line);
            section.section.push('\n');
        }
    }
    if let Some(last) = current {
        result.push(last);
    }
    result
}

/// The `## Current Phase` field as `(kind, number)` (`Phase 3` / `Fix 3`).
///
/// The value is the first `Phase N` / `Fix N` line after the heading;
/// blank lines and HTML comment blocks (as in the template) are skipped.
#[must_use]
pub(crate) fn current_phase_field(content: &str) -> Option<(SectionKind, usize)> {
    let lines = content.lines().collect::<Vec<_>>();
    for (i, line) in lines.iter().enumerate() {
        if line.trim() == "## Current Phase" {
            let mut in_comment = false;
            for next in &lines[i + 1..] {
                let t = next.trim();
                if in_comment {
                    if t.contains("-->") {
                        in_comment = false;
                    }
                    continue;
                }
                if t.is_empty() || t.starts_with("<!--") {
                    if t.starts_with("<!--") && !t.contains("-->") {
                        in_comment = true;
                    }
                    continue;
                }
                let (kind, after) = if let Some(after) = t.strip_prefix("Phase") {
                    (SectionKind::Phase, after)
                } else {
                    let after = t.strip_prefix("Fix")?;
                    (SectionKind::Fix, after)
                };
                let num_str: String = after
                    .trim_start()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                return num_str.parse().ok().map(|num| (kind, num));
            }
        }
    }
    None
}

/// The ordinal position (1-based) of the first section with `status`.
#[must_use]
pub(crate) fn first_ordinal(sections: &[PlanSection], status: &str) -> Option<usize> {
    sections
        .iter()
        .position(|s| s.status == status)
        .map(|index| index + 1)
}

/// Resolve the current section's ordinal position.
///
/// Precedence matches the smart head: first `in_progress`, then the field
/// when its section is `in_progress`/`blocked` (or the first `pending`),
/// then first `blocked`, then first `pending`, else 1.
#[must_use]
pub(crate) fn resolve_current_ordinal(content: &str, sections: &[PlanSection]) -> usize {
    if let Some(ordinal) = first_ordinal(sections, "in_progress") {
        return ordinal;
    }
    if let Some((kind, num)) = current_phase_field(content)
        && let Some(index) = sections.iter().position(|s| s.kind == kind && s.num == num)
    {
        let fi = index + 1;
        let status = &sections[fi - 1].status;
        if status == "in_progress" || status == "blocked" {
            return fi;
        }
        if status == "pending" {
            return first_ordinal(sections, "pending").unwrap_or(fi);
        }
        if let Some(ordinal) = first_ordinal(sections, "blocked") {
            return ordinal;
        }
        if let Some(ordinal) = first_ordinal(sections, "pending") {
            return ordinal;
        }
        return fi;
    }
    first_ordinal(sections, "blocked")
        .or_else(|| first_ordinal(sections, "pending"))
        .unwrap_or(1)
}

/// Parse a `### Phase N` / `### Fix N` heading line.
///
/// Returns `(kind, number, title)`; `None` when the line is not a section
/// heading or the number is missing.
fn section_heading(line: &str) -> Option<(SectionKind, usize, String)> {
    let (kind, after) = if let Some(after) = line.strip_prefix("### Phase ") {
        (SectionKind::Phase, after)
    } else {
        let after = line.strip_prefix("### Fix ")?;
        (SectionKind::Fix, after)
    };
    let num_str: String = after
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if num_str.is_empty() {
        return None;
    }
    let num = num_str.parse().ok()?;
    let title = after
        .split_once(':')
        .map(|(_, title)| title.trim().to_string())
        .unwrap_or_default();
    Some((kind, num, title))
}

fn is_recognized_status(status: &str) -> bool {
    matches!(status, "complete" | "in_progress" | "pending" | "blocked")
}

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
/// `TOTAL` = count of `### Phase` / `### Fix` sections. `COMPLETE`/
/// `IN_PROGRESS`/`PENDING`/`BLOCKED` = the last recognized `**Status:**`
/// per section. If no section has a status, fall back to inline
/// `[<status>]` markers on section heading lines only.
#[must_use]
pub fn parse_status_counts(content: &str) -> StatusCounts {
    let sections = parse_sections(content);
    let mut counts = StatusCounts {
        total: sections.len(),
        ..StatusCounts::default()
    };
    for section in &sections {
        count_status(&mut counts, &section.status);
    }
    // Fallback to inline [status] markers if no section has a status.
    if counts.complete + counts.in_progress + counts.pending + counts.blocked == 0
        && counts.total > 0
    {
        for line in content.lines() {
            let trimmed = line.trim_start();
            if section_heading(trimmed).is_none() {
                continue;
            }
            if let Some(status) = extract_inline_status(trimmed) {
                count_status(&mut counts, status);
            }
        }
    }
    counts
}

/// Increment the counter for a recognized status value (no-op otherwise).
fn count_status(counts: &mut StatusCounts, status: &str) {
    match status {
        "complete" => counts.complete += 1,
        "in_progress" => counts.in_progress += 1,
        "pending" => counts.pending += 1,
        "blocked" => counts.blocked += 1,
        _ => {}
    }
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
        "{} sections complete ({} in progress, {} pending)",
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
