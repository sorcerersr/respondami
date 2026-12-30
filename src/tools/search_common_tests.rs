use super::search_common::{
    ResultCap, build_walker, parse_max_results, resolve_root,
};
use std::path::Path;
use tempfile::TempDir;

fn walked_paths(dir: &Path, hidden: bool) -> Vec<String> {
    build_walker(dir, hidden)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.depth() > 0)
        .map(|entry| {
            entry
                .path()
                .strip_prefix(dir)
                .unwrap()
                .display()
                .to_string()
        })
        .collect()
}

#[test]
fn llmignore_excludes_files_gitignore_does_not() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
    std::fs::write(dir.path().join("secret.txt"), "x").unwrap();
    std::fs::write(dir.path().join(".llmignore"), "secret.txt\n").unwrap();

    let paths = walked_paths(dir.path(), false);

    assert!(paths.iter().any(|p| p == "keep.txt"), "{paths:?}");
    assert!(!paths.iter().any(|p| p == "secret.txt"), "{paths:?}");
}

#[test]
fn gitignore_respected_without_git_repo() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "x").unwrap();
    std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();

    let paths = walked_paths(dir.path(), false);

    assert!(!paths.iter().any(|p| p == "ignored.txt"), "{paths:?}");
}

#[test]
fn dot_git_directory_is_pruned() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".git/objects")).unwrap();
    std::fs::write(dir.path().join(".git/objects/pack"), "x").unwrap();
    std::fs::write(dir.path().join("real.txt"), "x").unwrap();

    let paths = walked_paths(dir.path(), true);

    assert!(paths.iter().any(|p| p == "real.txt"), "{paths:?}");
    assert!(!paths.iter().any(|p| p.starts_with(".git")), "{paths:?}");
}

#[test]
fn symlinked_directories_are_not_followed() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("real")).unwrap();
    std::fs::write(dir.path().join("real/inner.txt"), "x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("link")).unwrap();

    let paths = walked_paths(dir.path(), false);

    assert!(paths.iter().any(|p| p == "real/inner.txt"), "{paths:?}");
    assert!(
        !paths.iter().any(|p| p.starts_with("link/")),
        "{paths:?}"
    );
}

#[test]
fn resolve_root_reports_missing_and_file_paths() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("file.txt"), "x").unwrap();

    assert!(
        resolve_root(dir.path(), Some("nope"))
            .unwrap_err()
            .to_string()
            .contains("Path not found")
    );
    assert!(
        resolve_root(dir.path(), Some("file.txt"))
            .unwrap_err()
            .to_string()
            .contains("Path is not a directory")
    );
}

#[test]
fn result_cap_counts_entries_and_bytes() {
    let mut cap = ResultCap::new(2);
    assert!(cap.push_entry("one"));
    assert!(cap.push_entry("two"));
    assert!(!cap.push_entry("three"));
    assert!(cap.overflowed());
    assert_eq!(cap.entries(), 2);

    let mut cap = ResultCap::new(100);
    // A single line over the byte budget never fits and sets overflow.
    assert!(!cap.push_entry(&"x".repeat(60 * 1024)));
    assert!(cap.overflowed());
    assert_eq!(cap.entries(), 0);
}

#[test]
fn parse_max_results_defaults_and_bounds() {
    assert_eq!(
        parse_max_results(&serde_json::json!({}), 100, 1000).unwrap(),
        100
    );
    assert_eq!(
        parse_max_results(&serde_json::json!({ "max_results": 5.0 }), 100, 1000).unwrap(),
        5
    );
    parse_max_results(&serde_json::json!({ "max_results": 0 }), 100, 1000).unwrap_err();
    parse_max_results(
        &serde_json::json!({ "max_results": 1001 }),
        100,
        1000
    )
    .unwrap_err();
}
