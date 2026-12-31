//! The three native planning hooks: `enforce_planning_update`, `gate_stop`,
//! `inject_plan`.
//!
//! These port the shell scripts `enforce-2action.sh`, `gate-stop.sh`, and
//! `inject-plan.sh` to native Rust. Each returns a [`HookOutcome`] that the
//! executor maps to a `HookResult` (exit code + stdout/stderr), preserving the
//! shell exit-code semantics (0 = allow, 2 = block, stdout = context).

use std::path::Path;

use crate::planning::check::{
    PlanSection, SectionKind, StatusCounts, check_complete, current_phase_field, first_ordinal,
    parse_sections,
};
use crate::planning::state::{ResolvedPlan, read_hook_state, resolve_plan_dir, write_hook_state};

/// The outcome of a native hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// Allow (exit 0, no output).
    Allow,
    /// Block (exit 2, message on stderr).
    Block {
        /// The block reason (written to stderr).
        message: String,
    },
    /// Inject (exit 0, context on stdout).
    Inject {
        /// The context to inject (written to stdout).
        context: String,
    },
}

impl HookOutcome {
    /// The exit code for this outcome.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Allow | Self::Inject { .. } => 0,
            Self::Block { .. } => 2,
        }
    }

    /// The stdout for this outcome.
    #[must_use]
    pub fn stdout(&self) -> &str {
        match self {
            Self::Inject { context } => context,
            _ => "",
        }
    }

    /// The stderr for this outcome.
    #[must_use]
    pub fn stderr(&self) -> &str {
        match self {
            Self::Block { message } => message,
            _ => "",
        }
    }
}

/// The Planning Update Rule thresholds (defaults; the shell overrode via env, but the
/// native path uses fixed defaults).
const N_READ: u32 = 4;
const N_WRITE: u32 = 2;
const N_BASH: u32 = 6;

/// The planning-file basenames.
const PLANNING_FILES: [&str; 3] = ["task_plan.md", "findings.md", "progress.md"];

/// `enforce_planning_update`: the `PreToolUse` Planning Update Rule hook.
///
/// `tool_name` and `tool_input` come from the hook context. Returns `Allow`
/// when there is no active plan or the action is exempt.
#[must_use]
pub fn enforce_planning_update(
    cwd: &Path,
    tool_name: Option<&str>,
    tool_input: Option<&serde_json::Value>,
) -> HookOutcome {
    let Some(plan) = resolve_plan_dir(cwd) else {
        return HookOutcome::Allow;
    };

    let mut state = read_hook_state(&plan);
    let action = classify(tool_name, tool_input);

    // 1. Write to a planning file → allow, reset all counters.
    if action == Action::WritePlanning {
        state.reset();
        write_hook_state(&plan, &state);
        return HookOutcome::Allow;
    }
    // 2. Read of a planning file → allow, no count, no reset.
    if action == Action::ReadPlanning {
        return HookOutcome::Allow;
    }
    // 3. Skill management script → allow, no count, no reset.
    if action == Action::SkillScript {
        return HookOutcome::Allow;
    }
    // 4. Threshold check → block with a concrete reason + plan smart head.
    if state.read_count >= N_READ || state.write_count >= N_WRITE || state.bash_count >= N_BASH {
        let reason = format!(
            "Planning Update Rule: persist your findings to findings.md and update task_plan.md/progress.md before continuing. (read_count={}/{} , write_count={}/{} , bash_count={}/{})",
            state.read_count, N_READ, state.write_count, N_WRITE, state.bash_count, N_BASH
        );
        let head = smart_head(cwd);
        let message = if head.is_empty() {
            reason
        } else {
            format!("{reason}\n{head}")
        };
        return HookOutcome::Block { message };
    }
    // 5. Otherwise → allow, increment the appropriate counter.
    match action {
        Action::Read => state.read_count += 1,
        Action::Write => state.write_count += 1,
        Action::Bash => state.bash_count += 1,
        _ => {}
    }
    write_hook_state(&plan, &state);
    HookOutcome::Allow
}

/// The classified tool action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Read,
    Write,
    Bash,
    ReadPlanning,
    WritePlanning,
    SkillScript,
    Other,
}

/// Classify the tool action (mirrors the shell `case` logic).
fn classify(tool_name: Option<&str>, tool_input: Option<&serde_json::Value>) -> Action {
    let Some(tool) = tool_name else {
        return Action::Other;
    };
    let input = tool_input.unwrap_or(&serde_json::Value::Null);
    match tool.to_lowercase().as_str() {
        "read" => {
            let path = input.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if !path.is_empty() && is_planning_file(path) {
                Action::ReadPlanning
            } else {
                Action::Read
            }
        }
        "write" | "edit" => {
            let path = input.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if !path.is_empty() && is_planning_file(path) {
                Action::WritePlanning
            } else {
                Action::Write
            }
        }
        "bash" => {
            let cmd = input.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if is_skill_script(cmd) {
                Action::SkillScript
            } else if cmd_writes_planning(cmd) {
                Action::WritePlanning
            } else if cmd_refs_planning(cmd) {
                Action::ReadPlanning
            } else {
                Action::Bash
            }
        }
        _ => Action::Other,
    }
}

/// True when the path's basename is a planning file.
fn is_planning_file(path: &str) -> bool {
    let basename = path.rsplit('/').next().unwrap_or(path);
    PLANNING_FILES.contains(&basename)
}

/// True when the command references a planning file.
fn cmd_refs_planning(cmd: &str) -> bool {
    cmd.contains("task_plan.md") || cmd.contains("findings.md") || cmd.contains("progress.md")
}

/// True when the command writes to a planning file (references one AND carries
/// a write indicator).
fn cmd_writes_planning(cmd: &str) -> bool {
    if !cmd_refs_planning(cmd) {
        return false;
    }
    cmd.contains(">>")
        || cmd.contains('>')
        || cmd.contains("tee ")
        || cmd.contains("tee\t")
        || cmd.contains("sed -i")
        || cmd.contains(" cp ")
        || cmd.contains(" cp\t")
        || cmd.contains(" mv ")
        || cmd.contains(" mv\t")
        || cmd.starts_with("tee ")
        || cmd.starts_with("cp ")
        || cmd.starts_with("mv ")
}

/// True when the command invokes a skill management script.
fn is_skill_script(cmd: &str) -> bool {
    [
        "init-session",
        "resolve-plan-dir",
        "set-active-plan",
        "check-complete",
        "attest-plan",
    ]
    .iter()
    .any(|name| cmd.contains(&format!("{name}.sh")))
}

/// `gate_stop`: the Stop completion gate.
///
/// Vetoes the stop while the active plan is incomplete.
#[must_use]
pub fn gate_stop(cwd: &Path) -> HookOutcome {
    let Some(plan) = resolve_plan_dir(cwd) else {
        return HookOutcome::Allow;
    };
    let counts = check_complete(&plan);
    if counts.stoppable() {
        return HookOutcome::Allow;
    }
    let reason = format!(
        "Plan incomplete: {}/{} sections complete ({} in progress, {} pending). Finish the current phase, update task_plan.md and progress.md, then stop. If you are waiting on the user's answer, mark the current phase blocked and stop.",
        counts.complete, counts.total, counts.in_progress, counts.pending
    );
    let head = smart_head(cwd);
    let message = if head.is_empty() {
        reason
    } else {
        format!("{reason}\n{head}")
    };
    HookOutcome::Block { message }
}

/// `inject_plan`: the `PreCompact` plan injector.
///
/// `context` is `"precompact"` (full plan body) or `"pretool"` (smart head).
#[must_use]
pub fn inject_plan(cwd: &Path, context: &str) -> HookOutcome {
    let Some(plan) = resolve_plan_dir(cwd) else {
        return HookOutcome::Allow;
    };
    let Ok(content) = std::fs::read_to_string(plan.plan_file()) else {
        return HookOutcome::Allow;
    };

    // Attestation check.
    if let Some(attest) = crate::planning::state::read_attestation(&plan)
        && let Some(actual) = crate::planning::state::sha256_file(&plan.plan_file())
        && attest != actual
    {
        let ctx = format!(
            "[planning-with-files] [PLAN TAMPERED — injection blocked]\nexpected={attest}\nactual=  {actual}\nRun sh scripts/attest-plan.sh to re-approve current contents, or restore the file from git."
        );
        return HookOutcome::Inject { context: ctx };
    }

    if context == "pretool" {
        let head = build_smart_head(&plan, &content);
        return HookOutcome::Inject { context: head };
    }

    // precompact: full plan body + findings head.
    let mut ctx = String::new();
    ctx.push_str("[planning-with-files] PreCompact: context compaction is about to occur.\n");
    ctx.push_str(
        "Plan files remain on disk and are the source of truth; re-read them if context is lost.\n",
    );
    if let Some(attest) = crate::planning::state::read_attestation(&plan) {
        ctx.push_str(&format!("Plan-SHA256 at compaction: {attest}\n"));
    }
    ctx.push_str("===BEGIN PLAN DATA===\n");
    ctx.push_str(&content);
    let findings_path = plan.dir.join("findings.md");
    if findings_path.exists()
        && let Ok(findings) = std::fs::read_to_string(&findings_path)
    {
        let head: String = findings.lines().take(40).collect::<Vec<_>>().join("\n");
        ctx.push('\n');
        ctx.push_str("--- findings.md (head) ---\n");
        ctx.push_str(&head);
        ctx.push('\n');
    }
    ctx.push_str("===END PLAN DATA===\n");
    HookOutcome::Inject { context: ctx }
}

/// Build the smart head (pretool context) for a plan.
fn build_smart_head(plan: &ResolvedPlan, content: &str) -> String {
    let sections = parse_sections(content);
    if sections.is_empty() {
        // No parseable phases → legacy short head.
        let head: String = content.lines().take(30).collect::<Vec<_>>().join("\n");
        return format!(
            "===BEGIN PLAN DATA===\nPlan: {}\n{}\n===END PLAN DATA===\n",
            plan.dir.display(),
            head
        );
    }

    let mut out = String::new();
    out.push_str("===BEGIN PLAN DATA===\n");
    out.push_str(&format!("Plan: {}\n", plan.dir.display()));

    // Goal.
    let goal = extract_section(content, "## Goal");
    out.push_str("## Goal\n");
    out.push_str(&goal);
    out.push('\n');

    // Status rollup.
    let mut rollup = String::new();
    for (i, phase) in sections.iter().enumerate() {
        let st = if phase.status.is_empty() {
            "unknown"
        } else {
            &phase.status
        };
        if i > 0 {
            rollup.push_str(" | ");
        }
        rollup.push_str(&format!("{} {}: {st}", phase.kind.label(), phase.num));
    }
    out.push_str("## Status\n");
    out.push_str(&rollup);
    out.push_str("\n\n");

    // Current phase selection.
    let (sel, warn) = select_current_phase(
        current_phase_field(content),
        &sections,
        first_ordinal(&sections, "in_progress"),
        first_ordinal(&sections, "blocked"),
        first_ordinal(&sections, "pending"),
    );

    if let Some(w) = &warn {
        out.push_str(w);
        out.push_str("\n\n");
    }
    if let Some(sel) = sel
        && let Some(phase) = sections.get(sel - 1)
    {
        out.push_str(&format!(
            "## Current Phase {} {}: {}\n{}",
            phase.kind.label(),
            phase.num,
            phase.title,
            phase.section
        ));
    }

    out.push_str("===END PLAN DATA===\n");
    out
}

/// Select the current section (ordinal, 1-based) and an optional warning.
fn select_current_phase(
    field: Option<(SectionKind, usize)>,
    sections: &[PlanSection],
    first_ip: Option<usize>,
    first_bl: Option<usize>,
    first_pd: Option<usize>,
) -> (Option<usize>, Option<String>) {
    let label = |ordinal: usize| {
        let s = &sections[ordinal - 1];
        format!("{} {}", s.kind.label(), s.num)
    };
    let field_ordinal = field.and_then(|(kind, num)| {
        sections
            .iter()
            .position(|s| s.kind == kind && s.num == num)
            .map(|i| i + 1)
    });
    // First in_progress wins over the field (matches `resolve_current_ordinal`).
    if let Some(ip) = first_ip {
        return match field_ordinal {
            Some(fi) if fi == ip => (Some(ip), None),
            Some(fi) => (
                Some(ip),
                Some(format!(
                    "WARNING: Current Phase field says {}, but {} is in_progress — using {} . Update the field.",
                    label(fi),
                    label(ip),
                    label(ip)
                )),
            ),
            None => (
                Some(ip),
                Some(format!(
                    "WARNING: Current Phase field is missing or invalid — using {} (in_progress).",
                    label(ip)
                )),
            ),
        };
    }
    if let Some(fi) = field_ordinal {
        let status = &sections[fi - 1].status;
        if status == "blocked" {
            return (Some(fi), None);
        }
        if status == "pending" {
            return match first_pd {
                Some(pd) if pd == fi => (Some(pd), None),
                Some(pd) => (
                    Some(pd),
                    Some(format!(
                        "WARNING: Current Phase field says {}, but first pending is {} — using {} . Update the field.",
                        label(fi),
                        label(pd),
                        label(pd)
                    )),
                ),
                None => (Some(fi), None),
            };
        }
        if let Some(bl) = first_bl {
            return (
                Some(bl),
                Some(format!(
                    "WARNING: Current Phase field says {}, but {} is {status} — using {} (first blocked). Update the field.",
                    label(fi),
                    label(fi),
                    label(bl)
                )),
            );
        }
        if let Some(pd) = first_pd {
            return (
                Some(pd),
                Some(format!(
                    "WARNING: Current Phase field says {}, but {} is {status} — using {} (first pending). Update the field.",
                    label(fi),
                    label(fi),
                    label(pd)
                )),
            );
        }
        return (Some(fi), None);
    }
    // Field missing/invalid.
    if let Some(bl) = first_bl {
        return (
            Some(bl),
            Some(format!(
                "WARNING: Current Phase field is missing or invalid — using {} (first blocked).",
                label(bl)
            )),
        );
    }
    if let Some(pd) = first_pd {
        return (
            Some(pd),
            Some(format!(
                "WARNING: Current Phase field is missing or invalid — using {} (first pending).",
                label(pd)
            )),
        );
    }
    (None, None)
}

/// Extract a `## <heading>` section's body (until the next `## `).
fn extract_section(content: &str, heading: &str) -> String {
    let mut result = String::new();
    let mut in_section = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == heading {
            in_section = true;
            continue;
        }
        if in_section && trimmed.starts_with("## ") {
            break;
        }
        if in_section && !trimmed.is_empty() {
            result.push_str(line);
            result.push('\n');
        }
    }
    result
}

/// The smart head for the current cwd (used by the block messages).
fn smart_head(cwd: &Path) -> String {
    let Some(plan) = resolve_plan_dir(cwd) else {
        return String::new();
    };
    let Ok(content) = std::fs::read_to_string(plan.plan_file()) else {
        return String::new();
    };
    build_smart_head(&plan, &content)
}

/// Re-export for the executor.
pub use crate::planning::state::ResolvedPlan as _ResolvedPlan;

/// Convenience: the counts for a plan (used by the Stop hook reason).
#[must_use]
pub fn plan_counts(cwd: &Path) -> Option<StatusCounts> {
    resolve_plan_dir(cwd).map(|plan| check_complete(&plan))
}
