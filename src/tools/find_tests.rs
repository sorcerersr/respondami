use super::find::FindTool;
use super::{CancelGuard, ToolHandler};
use std::path::Path;
use tempfile::TempDir;

async fn run_find(cwd: &Path, args: serde_json::Value) -> anyhow::Result<String> {
    let cancel = CancelGuard::new();
    let out = FindTool.execute(args, cwd, None, &cancel).await?;
    Ok(out.content)
}

async fn run_find_with_cancel(
    cwd: &Path,
    args: serde_json::Value,
    cancel: &CancelGuard,
) -> anyhow::Result<String> {
    let out = FindTool.execute(args, cwd, None, cancel).await?;
    Ok(out.content)
}

#[tokio::test]
async fn find_glob_matches_root_relative_paths() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
    std::fs::write(dir.path().join("src/deep/lib.rs"), "").unwrap();
    std::fs::write(dir.path().join("README.md"), "").unwrap();

    let content = run_find(
        dir.path(),
        serde_json::json!({ "pattern": "**/*.rs" }),
    )
    .await
    .unwrap();

    assert!(content.contains("src/main.rs"), "{content}");
    assert!(content.contains("src/deep/lib.rs"), "{content}");
    assert!(!content.contains("README.md"), "{content}");
}

#[tokio::test]
async fn find_type_dir_only() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "").unwrap();

    let content = run_find(
        dir.path(),
        serde_json::json!({ "pattern": "**", "type": "dir" }),
    )
    .await
    .unwrap();

    assert!(content.contains("src"), "{content}");
    assert!(!content.contains("main.rs"), "{content}");
}

#[tokio::test]
async fn find_max_results_stops_with_hint() {
    let dir = TempDir::new().unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), "").unwrap();
    }

    let content = run_find(
        dir.path(),
        serde_json::json!({ "pattern": "*.txt", "max_results": 1 }),
    )
    .await
    .unwrap();

    assert!(content.contains("Results capped at 1 entries"), "{content}");
    assert_eq!(content.matches(".txt").count(), 1);
}

#[tokio::test]
async fn find_hidden_excluded_by_default() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(".secret.txt"), "").unwrap();
    std::fs::write(dir.path().join("open.txt"), "").unwrap();

    let content = run_find(dir.path(), serde_json::json!({ "pattern": "*.txt" }))
        .await
        .unwrap();
    assert!(!content.contains(".secret.txt"), "{content}");

    let content = run_find(
        dir.path(),
        serde_json::json!({ "pattern": "*.txt", "hidden": true }),
    )
    .await
    .unwrap();
    assert!(content.contains(".secret.txt"), "{content}");
}

#[tokio::test]
async fn find_no_matches_and_bad_pattern_are_reported() {
    let dir = TempDir::new().unwrap();
    let content = run_find(dir.path(), serde_json::json!({ "pattern": "*.rs" }))
        .await
        .unwrap();
    assert_eq!(content, "No files found");

    let err = run_find(dir.path(), serde_json::json!({ "pattern": "[bad" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Invalid glob pattern"), "{err}");
}

#[tokio::test]
async fn find_bare_glob_matches_top_level_only() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("top.rs"), "").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/nested.rs"), "").unwrap();

    let content = run_find(dir.path(), serde_json::json!({ "pattern": "*.rs" }))
        .await
        .unwrap();
    assert!(content.contains("top.rs"), "{content}");
    assert!(!content.contains("nested.rs"), "{content}");

    let content = run_find(dir.path(), serde_json::json!({ "pattern": "**/*.rs" }))
        .await
        .unwrap();
    assert!(content.contains("sub/nested.rs"), "{content}");
}

#[tokio::test]
async fn find_single_result_header_is_singular() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("only.txt"), "").unwrap();

    let content = run_find(dir.path(), serde_json::json!({ "pattern": "*.txt" }))
        .await
        .unwrap();
    assert!(content.starts_with("1 file\n"), "{content}");
}

#[cfg(unix)]
#[tokio::test]
async fn find_symlink_only_returned_with_type_all() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("real.txt"), "").unwrap();
    std::os::unix::fs::symlink(dir.path().join("real.txt"), dir.path().join("alias.txt")).unwrap();

    let content = run_find(dir.path(), serde_json::json!({ "pattern": "*.txt" }))
        .await
        .unwrap();
    assert!(!content.contains("alias.txt"), "{content}");

    let content = run_find(
        dir.path(),
        serde_json::json!({ "pattern": "*.txt", "type": "all" }),
    )
    .await
    .unwrap();
    assert!(content.contains("alias.txt"), "{content}");
}

#[tokio::test]
async fn find_missing_path_is_error() {
    let dir = TempDir::new().unwrap();
    let err = run_find(
        dir.path(),
        serde_json::json!({ "pattern": "*.txt", "path": "nope" }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Path not found"), "{err}");
}

#[tokio::test]
async fn find_cancelled_returns_operation_cancelled() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "").unwrap();
    let cancel = CancelGuard::new();
    cancel.cancel();

    let err = run_find_with_cancel(
        dir.path(),
        serde_json::json!({ "pattern": "*.txt" }),
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Operation cancelled"), "{err}");
}
