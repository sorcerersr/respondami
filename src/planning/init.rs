//! `init_session`: create a new plan from the templates.
//!
//! Mirrors `init-session.sh`. Creates `.respondami/planning/<date>-<slug>/`
//! with the three template files (only if missing), pins `.active_plan`, and
//! returns the `PLAN_ID`.

use std::path::{Path, PathBuf};

use crate::planning::state::{planning_root, ACTIVE_PLAN_FILE, PLAN_FILE};

/// The three template bodies, embedded at compile time.
const TASK_PLAN_TEMPLATE: &str = include_str!("templates/task_plan.md");
const FINDINGS_TEMPLATE: &str = include_str!("templates/findings.md");
const PROGRESS_TEMPLATE: &str = include_str!("templates/progress.md");

/// The result of `init_session`: the plan id and a human-readable note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitResult {
    /// The plan id (e.g. `2026-11-29-my-task`).
    pub plan_id: String,
    /// The plan directory.
    pub dir: PathBuf,
    /// A human-readable note (e.g. dedup suffix, template note).
    pub note: String,
}

/// Slugify a project name: lowercase, non-alphanumeric → `-`, collapse
/// consecutive, trim, cap at 40 chars. Empty → `untitled-<8hex>`.
#[must_use]
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_hyphen = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            prev_hyphen = false;
        } else if !prev_hyphen {
            slug.push('-');
            prev_hyphen = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let slug = if slug.is_empty() {
        format!("untitled-{}", &uuid::Uuid::new_v4().to_string()[..8])
    } else {
        slug
    };
    // Cap at 40 chars (on a char boundary).
    if slug.chars().count() > 40 {
        let truncated: String = slug.chars().take(40).collect();
        truncated.trim_end_matches('-').to_string()
    } else {
        slug
    }
}

/// `init_session`: create a new plan.
///
/// Returns the `PLAN_ID` and plan dir on success, or an error string (which the
/// tool surfaces to the model) when the planning dir is not writable.
pub fn init_session(cwd: &Path, name: &str) -> Result<InitResult, String> {
    let root = planning_root(cwd);
    if let Err(e) = std::fs::create_dir_all(&root) {
        return Err(format!(
            "Could not create planning dir {}: {e}",
            root.display()
        ));
    }

    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let slug = slugify(name);
    let base = format!("{date}-{slug}");

    // Dedup with -2, -3, ... suffix.
    let mut plan_id = base.clone();
    let mut n = 2;
    while root.join(&plan_id).exists() {
        plan_id = format!("{base}-{n}");
        n += 1;
    }

    let dir = root.join(&plan_id);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Err(format!(
            "Could not create plan dir {}: {e}",
            dir.display()
        ));
    }

    // Write the three template files only if missing.
    write_if_missing(&dir.join(PLAN_FILE), TASK_PLAN_TEMPLATE);
    write_if_missing(&dir.join("findings.md"), FINDINGS_TEMPLATE);
    write_if_missing(&dir.join("progress.md"), PROGRESS_TEMPLATE);

    // Pin the active plan.
    if let Err(e) = std::fs::write(root.join(ACTIVE_PLAN_FILE), format!("{plan_id}\n")) {
        return Err(format!(
            "Plan created at {} but could not pin .active_plan: {e}",
            dir.display()
        ));
    }

    // The note is only meaningful when dedup actually renamed the plan
    // (the while loop ran at least once). `n` starts at 2, so `n > 2`
    // means the loop iterated.
    let note = if n > 2 {
        format!("(deduplicated to {plan_id})")
    } else {
        String::new()
    };

    Ok(InitResult {
        plan_id,
        dir,
        note,
    })
}

/// Write `content` to `path` only if the file does not already exist.
fn write_if_missing(path: &Path, content: &str) {
    if !path.exists() {
        let _ = std::fs::write(path, content);
    }
}
