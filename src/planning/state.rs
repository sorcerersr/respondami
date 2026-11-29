//! Plan resolution and per-plan state I/O.
//!
//! This is the foundation of the native planning module. It resolves the active
//! plan directory and reads/writes the per-plan state files (`.hook_state`,
//! `.attestation`, `.active_plan`). All I/O is fail-open: a corrupt or missing
//! state file degrades to a fresh/empty value and never blocks work.
//!
//! Planning files live under `.respondami/planning/<date>-<slug>/` (R-11). The
//! legacy project-root `.planning/` is honored as a fallback so existing plans
//! keep working.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// The planning directory name inside a project (R-11).
pub const PLANNING_DIR: &str = "respondami";
/// The `planning` subdirectory inside `.respondami/`.
pub const PLANNING_SUBDIR: &str = "planning";
/// The plan file that marks a directory as a plan.
pub const PLAN_FILE: &str = "task_plan.md";
/// The active-plan pointer file (inside the planning dir).
pub const ACTIVE_PLAN_FILE: &str = ".active_plan";
/// The per-plan hook-state file.
pub const HOOK_STATE_FILE: &str = ".hook_state";
/// The per-plan attestation file.
pub const ATTESTATION_FILE: &str = ".attestation";
/// The legacy root-level attestation file.
pub const LEGACY_ATTESTATION_FILE: &str = ".plan-attestation";

/// A resolved plan: its directory and whether it was scoped to a project
/// (as opposed to the legacy project-root fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPlan {
    /// The plan directory (absolute or cwd-relative).
    pub dir: PathBuf,
    /// True when resolved under `.respondami/planning/`, false for the legacy
    /// project-root `task_plan.md` fallback.
    pub scoped: bool,
}

impl ResolvedPlan {
    /// The path to this plan's `task_plan.md`.
    #[must_use]
    pub fn plan_file(&self) -> PathBuf {
        self.dir.join(PLAN_FILE)
    }

    /// The path to this plan's hook-state file.
    #[must_use]
    pub fn hook_state_file(&self) -> PathBuf {
        self.dir.join(HOOK_STATE_FILE)
    }

    /// The path to this plan's attestation file (legacy root uses the root file).
    #[must_use]
    pub fn attestation_file(&self) -> PathBuf {
        if self.scoped {
            self.dir.join(ATTESTATION_FILE)
        } else {
            self.dir.join(LEGACY_ATTESTATION_FILE)
        }
    }
}

/// The 2-Action counters for a plan, loaded from `.hook_state`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HookState {
    pub read_count: u32,
    pub write_count: u32,
    pub bash_count: u32,
}

impl HookState {
    /// Reset all counters to zero (a planning-file write does this).
    pub fn reset(&mut self) {
        self.read_count = 0;
        self.write_count = 0;
        self.bash_count = 0;
    }
}

/// The planning root for a project: `.respondami/planning/`.
#[must_use]
pub fn planning_root(cwd: &Path) -> PathBuf {
    cwd.join(format!(".{PLANNING_DIR}")).join(PLANNING_SUBDIR)
}

/// Validate a plan id (matches the shell `^[A-Za-z0-9_][A-Za-z0-9._-]*$`).
#[must_use]
pub fn is_valid_plan_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// Find the newest plan directory by max file mtime (including hidden files).
///
/// A directory's own mtime is not the signal; the newest *file* mtime is.
/// Returns `None` when no plan dir (one containing `task_plan.md`) exists.
fn newest_plan_dir(root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut best: Option<(i128, PathBuf)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if !dir.join(PLAN_FILE).exists() {
            continue;
        }
        let mtime = max_file_mtime(&dir);
        match &best {
            Some((t, _)) if *t >= mtime => {}
            _ => best = Some((mtime, dir)),
        }
    }
    best.map(|(_, p)| p)
}

/// The maximum file mtime (in nanos) under `dir` (one level deep, incl. hidden).
fn max_file_mtime(dir: &Path) -> i128 {
    let mut max: i128 = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata()
                && let Some(t) = meta
                    .modified()
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                {
                    let nanos = t.as_nanos() as i128;
                    if nanos > max {
                        max = nanos;
                    }
                }
        }
    }
    max
}

/// Resolve the active plan directory.
///
/// Resolution order (mirrors `resolve-plan-dir.sh`):
/// 1. `$PLAN_ID` env var → `<root>/$PLAN_ID/` if it exists.
/// 2. `<root>/.active_plan` content (validated) → dir if it exists.
/// 3. Newest plan dir by max file mtime.
/// 4. Multi-project: cwd has no plan → scan immediate non-hidden subdirs for
///    `.respondami/planning/`, pick the most recently active (tie →
///    alphabetically-first slug).
/// 5. Legacy: a project-root `task_plan.md` → plan dir `.` (unscoped).
///
/// Returns `None` when no plan exists.
#[must_use]
pub fn resolve_plan_dir(cwd: &Path) -> Option<ResolvedPlan> {
    let root = planning_root(cwd);

    // 1. $PLAN_ID env var.
    if let Ok(plan_id) = std::env::var("PLAN_ID") {
        let id = plan_id.trim();
        if !id.is_empty() && is_valid_plan_id(id) {
            let dir = root.join(id);
            if dir.join(PLAN_FILE).exists() {
                return Some(ResolvedPlan { dir, scoped: true });
            }
        }
    }

    // 2. .active_plan pointer.
    if let Ok(content) = std::fs::read_to_string(root.join(ACTIVE_PLAN_FILE)) {
        let id = content.trim();
        if !id.is_empty() && is_valid_plan_id(id) {
            let dir = root.join(id);
            if dir.join(PLAN_FILE).exists() {
                return Some(ResolvedPlan { dir, scoped: true });
            }
        }
    }

    // 3. Newest plan dir by mtime.
    if let Some(dir) = newest_plan_dir(&root) {
        return Some(ResolvedPlan { dir, scoped: true });
    }

    // 4. Multi-project: scan immediate non-hidden subdirs.
    if let Ok(entries) = std::fs::read_dir(cwd) {
        let mut best: Option<(i128, String, PathBuf)> = None;
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let sub_root = planning_root(&dir);
            if !sub_root.join(PLAN_FILE).exists()
                && newest_plan_dir(&sub_root).is_none()
            {
                continue;
            }
            let mtime = newest_plan_dir(&sub_root)
                .map(|d| max_file_mtime(&d))
                .unwrap_or(0);
            let is_candidate = sub_root.join(PLAN_FILE).exists()
                || newest_plan_dir(&sub_root).is_some();
            if !is_candidate {
                continue;
            }
            match &best {
                Some((t, slug, _)) => {
                    if mtime > *t || (mtime == *t && name.as_ref() < slug.as_str()) {
                        best = Some((mtime, name.to_string(), dir));
                    }
                }
                None => best = Some((mtime, name.to_string(), dir)),
            }
        }
        if let Some((_, _, dir)) = best {
            let sub_root = planning_root(&dir);
            if let Some(plan_dir) = newest_plan_dir(&sub_root) {
                return Some(ResolvedPlan { dir: plan_dir, scoped: true });
            }
        }
    }

    // 5. Legacy project-root task_plan.md.
    if cwd.join(PLAN_FILE).exists() {
        return Some(ResolvedPlan {
            dir: cwd.to_path_buf(),
            scoped: false,
        });
    }

    None
}

/// Read the hook-state counters from `.hook_state` (fail-open to zeros).
#[must_use]
pub fn read_hook_state(plan: &ResolvedPlan) -> HookState {
    let Ok(content) = std::fs::read_to_string(plan.hook_state_file()) else {
        return HookState::default();
    };
    let mut state = HookState::default();
    for line in content.lines() {
        let line = line.trim();
        if let Some((key, value)) = line.split_once('=') {
            let value: u32 = value.trim().parse().unwrap_or(0);
            match key.trim() {
                "read_count" => state.read_count = value,
                "write_count" => state.write_count = value,
                "bash_count" => state.bash_count = value,
                _ => {}
            }
        }
    }
    state
}

/// Write the hook-state counters to `.hook_state` (best-effort).
pub fn write_hook_state(plan: &ResolvedPlan, state: &HookState) {
    let content = format!(
        "read_count={}\nwrite_count={}\nbash_count={}\n",
        state.read_count, state.write_count, state.bash_count
    );
    let _ = std::fs::write(plan.hook_state_file(), content);
}

/// Read the stored attestation hash (hex) or `None` when unset.
#[must_use]
pub fn read_attestation(plan: &ResolvedPlan) -> Option<String> {
    let content = std::fs::read_to_string(plan.attestation_file()).ok()?;
    Some(content.trim().to_string())
}

/// Write the attestation hash atomically (tmp + rename).
pub fn write_attestation(plan: &ResolvedPlan, hash: &str) -> std::io::Result<()> {
    let target = plan.attestation_file();
    let tmp = plan.dir.join(format!(".attestation.tmp.{}", std::process::id()));
    std::fs::write(&tmp, format!("{hash}\n"))?;
    std::fs::rename(&tmp, target)?;
    Ok(())
}

/// Remove the attestation file (best-effort).
pub fn clear_attestation(plan: &ResolvedPlan) {
    let _ = std::fs::remove_file(plan.attestation_file());
}

/// SHA-256 of a file's content, as a hex string.
#[must_use]
pub fn sha256_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let result = hasher.finalize();
    Some(
        result
            .iter()
            .fold(String::new(), |mut acc, b| {
                use std::fmt::Write as _;
                let _ = write!(acc, "{b:02x}");
                acc
            }),
    )
}

/// A stable, cheap hash of a string (for cache keys).
#[must_use]
pub fn hash_string(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}
