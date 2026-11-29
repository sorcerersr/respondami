//! Tests for plan resolution and per-plan state I/O.
//!
//! Covers `resolve_plan_dir` (the five resolution steps), hook-state and
//! attestation read/write, `sha256_file`, `is_valid_plan_id`, and the
//! `ResolvedPlan` path helpers. All I/O is fail-open: a corrupt or missing
//! state file degrades to a fresh/empty value.

use std::path::Path;

use tempfile::TempDir;

use crate::planning::state::{
    clear_attestation, hash_string, is_valid_plan_id, planning_root, read_attestation,
    read_hook_state, resolve_plan_dir, sha256_file, write_attestation, write_hook_state,
    HookState, ResolvedPlan, ACTIVE_PLAN_FILE, HOOK_STATE_FILE, PLAN_FILE,
};

/// A plan dir with a `task_plan.md` so it counts as a plan.
fn make_plan(root: &Path, id: &str) -> std::path::PathBuf {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(PLAN_FILE), "# plan").unwrap();
    dir
}

// ---- planning_root ----

#[test]
fn planning_root_is_respondami_planning() {
    let root = planning_root(Path::new("/proj"));
    assert_eq!(root, Path::new("/proj/.respondami/planning"));
}

// ---- is_valid_plan_id ----

#[test]
fn valid_plan_ids() {
    assert!(is_valid_plan_id("2026-11-29-my-task"));
    assert!(is_valid_plan_id("a"));
    assert!(is_valid_plan_id("A_b.c-d"));
    assert!(is_valid_plan_id("_under"));
}

#[test]
fn invalid_plan_ids() {
    assert!(!is_valid_plan_id(""));
    assert!(!is_valid_plan_id("-leading-hyphen"));
    assert!(!is_valid_plan_id(".leading-dot"));
    assert!(!is_valid_plan_id("has space"));
    assert!(!is_valid_plan_id("has/slash"));
}

// ---- resolve_plan_dir: no plan ----

#[test]
fn resolve_no_plan_returns_none() {
    let dir = TempDir::new().unwrap();
    assert!(resolve_plan_dir(dir.path()).is_none());
}

// ---- resolve_plan_dir: .active_plan pointer ----

#[test]
fn resolve_active_plan_pointer() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    std::fs::create_dir_all(&root).unwrap();
    make_plan(&root, "2026-11-29-aaa");
    make_plan(&root, "2026-11-29-bbb");
    std::fs::write(root.join(ACTIVE_PLAN_FILE), "2026-11-29-aaa\n").unwrap();

    let plan = resolve_plan_dir(dir.path()).expect("should resolve");
    assert!(plan.scoped);
    assert_eq!(plan.dir, root.join("2026-11-29-aaa"));
}

#[test]
fn resolve_stale_active_plan_falls_through() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    std::fs::create_dir_all(&root).unwrap();
    make_plan(&root, "2026-11-29-real");
    // Pointer to a plan that does not exist → fall through to newest.
    std::fs::write(root.join(ACTIVE_PLAN_FILE), "2026-11-29-missing\n").unwrap();

    let plan = resolve_plan_dir(dir.path()).expect("should fall through to newest");
    assert_eq!(plan.dir, root.join("2026-11-29-real"));
}

// ---- resolve_plan_dir: newest by mtime ----

#[test]
fn resolve_newest_by_mtime() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let old = make_plan(&root, "2026-11-29-old");
    let new = make_plan(&root, "2026-11-29-new");
    // Touch the new plan's file so it has a later mtime.
    std::thread::sleep(std::time::Duration::from_millis(5));
    std::fs::write(new.join("findings.md"), "x").unwrap();

    let plan = resolve_plan_dir(dir.path()).expect("should resolve");
    assert_eq!(plan.dir, new);
    let _ = old;
}

// ---- resolve_plan_dir: legacy project-root task_plan.md ----

#[test]
fn resolve_legacy_root_task_plan() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(PLAN_FILE), "# legacy").unwrap();

    let plan = resolve_plan_dir(dir.path()).expect("should resolve legacy");
    assert!(!plan.scoped);
    assert_eq!(plan.dir, dir.path());
}

// ---- ResolvedPlan path helpers ----

#[test]
fn resolved_plan_path_helpers_scoped() {
    let plan = ResolvedPlan {
        dir: Path::new("/p/.respondami/planning/2026-01-01-x").to_path_buf(),
        scoped: true,
    };
    assert_eq!(plan.plan_file(), plan.dir.join(PLAN_FILE));
    assert_eq!(plan.hook_state_file(), plan.dir.join(HOOK_STATE_FILE));
    assert_eq!(plan.attestation_file(), plan.dir.join(".attestation"));
}

#[test]
fn resolved_plan_path_helpers_legacy() {
    let plan = ResolvedPlan {
        dir: Path::new("/p").to_path_buf(),
        scoped: false,
    };
    assert_eq!(plan.attestation_file(), plan.dir.join(".plan-attestation"));
}

// ---- hook-state read/write (fail-open) ----

#[test]
fn hook_state_roundtrip() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = make_plan(&root, "2026-11-29-x");
    let plan = ResolvedPlan {
        dir: plan_dir,
        scoped: true,
    };

    let mut state = HookState {
        read_count: 3,
        write_count: 1,
        bash_count: 5,
    };
    write_hook_state(&plan, &state);
    let read = read_hook_state(&plan);
    assert_eq!(read, state);

    state.reset();
    write_hook_state(&plan, &state);
    assert_eq!(read_hook_state(&plan), HookState::default());
}

#[test]
fn hook_state_missing_file_is_zero() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = make_plan(&root, "2026-11-29-x");
    let plan = ResolvedPlan {
        dir: plan_dir,
        scoped: true,
    };
    assert_eq!(read_hook_state(&plan), HookState::default());
}

#[test]
fn hook_state_corrupt_file_is_zero() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = make_plan(&root, "2026-11-29-x");
    let plan = ResolvedPlan {
        dir: plan_dir,
        scoped: true,
    };
    std::fs::write(plan.hook_state_file(), "not a number =\n").unwrap();
    assert_eq!(read_hook_state(&plan), HookState::default());
}

// ---- attestation read/write/clear ----

#[test]
fn attestation_roundtrip_and_clear() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = make_plan(&root, "2026-11-29-x");
    let plan = ResolvedPlan {
        dir: plan_dir,
        scoped: true,
    };

    assert!(read_attestation(&plan).is_none());
    write_attestation(&plan, "deadbeef").unwrap();
    assert_eq!(read_attestation(&plan), Some("deadbeef".to_string()));

    clear_attestation(&plan);
    assert!(read_attestation(&plan).is_none());
}

// ---- sha256_file / hash_string ----

#[test]
fn sha256_file_known_value() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("f.txt");
    std::fs::write(&path, "abc").unwrap();
    // SHA-256("abc") is a well-known constant.
    assert_eq!(
        sha256_file(&path),
        Some(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                .to_string()
        )
    );
}

#[test]
fn sha256_file_missing_is_none() {
    assert!(sha256_file(Path::new("/nonexistent/file")).is_none());
}

#[test]
fn hash_string_is_stable_and_distinct() {
    assert_eq!(hash_string("hello"), hash_string("hello"));
    assert_ne!(hash_string("hello"), hash_string("world"));
}
