//! Tests for `init_session` and `slugify`.
//!
//! Covers template-file creation, `.active_plan` pinning, dedup suffixes,
//! non-writable-dir error, and the slugify rules.

use tempfile::TempDir;

use crate::planning::init::{init_session, slugify};
use crate::planning::state::{ACTIVE_PLAN_FILE, PLAN_FILE, planning_root};

// ---- slugify ----

#[test]
fn slugify_basic() {
    assert_eq!(slugify("My Task"), "my-task");
    assert_eq!(slugify("hello world"), "hello-world");
}

#[test]
fn slugify_collapses_and_trims() {
    assert_eq!(slugify("a  b  c"), "a-b-c");
    assert_eq!(slugify("--hello--"), "hello");
    assert_eq!(slugify("under_score"), "under-score");
}

#[test]
fn slugify_empty_is_untitled() {
    let slug = slugify("   ");
    assert!(slug.starts_with("untitled-"), "got {slug}");
    assert_eq!(slug.len(), "untitled-".len() + 8);
}

#[test]
fn slugify_caps_at_40() {
    let long = "a".repeat(60);
    let slug = slugify(&long);
    assert!(slug.chars().count() <= 40);
}

#[test]
fn slugify_caps_no_trailing_hyphen() {
    // 39 alnum + a non-alnum that would push past 40.
    let slug = slugify(&format!("{} x", "a".repeat(39)));
    assert!(slug.chars().count() <= 40);
    assert!(!slug.ends_with('-'));
}

// ---- init_session ----

#[test]
fn init_session_creates_templates_and_pins() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let result = init_session(dir.path(), "My Task").expect("should init");

    assert_eq!(result.plan_id, format!("{date}-my-task"));
    assert_eq!(
        result.dir,
        planning_root(dir.path()).join(format!("{date}-my-task"))
    );
    assert_eq!(result.note, "");

    // The three template files exist.
    assert!(result.dir.join(PLAN_FILE).exists());
    assert!(result.dir.join("findings.md").exists());
    assert!(result.dir.join("progress.md").exists());

    // .active_plan is pinned.
    let root = planning_root(dir.path());
    let pinned = std::fs::read_to_string(root.join(ACTIVE_PLAN_FILE)).unwrap();
    assert_eq!(pinned.trim(), format!("{date}-my-task"));
}

#[test]
fn init_session_dedup_suffix() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let first = init_session(dir.path(), "Task").expect("first");
    assert_eq!(first.plan_id, format!("{date}-task"));

    let second = init_session(dir.path(), "Task").expect("second");
    assert_eq!(second.plan_id, format!("{date}-task-2"));
    assert!(
        second.note.contains("deduplicated"),
        "got {:?}",
        second.note
    );
}

#[test]
fn init_session_idempotent_templates() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let first = init_session(dir.path(), "Task").expect("first");
    // Modify a template, then re-init the same id (simulating a re-run).
    std::fs::write(first.dir.join("findings.md"), "custom").unwrap();
    // Re-init with the same name → dedup to -2, but the original's files
    // are untouched (write_if_missing).
    let second = init_session(dir.path(), "Task").expect("second");
    assert_eq!(second.plan_id, format!("{date}-task-2"));
    assert_eq!(
        std::fs::read_to_string(first.dir.join("findings.md")).unwrap(),
        "custom"
    );
}

#[test]
fn init_session_non_writable_dir_errors() {
    // A path that cannot be created (parent is a file).
    let dir = TempDir::new().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    // Point cwd at the file so .respondami can't be created under it.
    let result = init_session(&blocker, "Task");
    assert!(result.is_err(), "expected an error string");
}

#[test]
fn init_session_returns_plan_id() {
    let dir = TempDir::new().unwrap();
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let result = init_session(dir.path(), "Hello World").expect("should init");
    assert_eq!(result.plan_id, format!("{date}-hello-world"));
    // The plan dir resolves back to itself.
    let resolved = crate::planning::state::resolve_plan_dir(dir.path());
    assert_eq!(resolved.map(|p| p.dir), Some(result.dir));
}
