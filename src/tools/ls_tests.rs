use super::ls::LsTool;
use super::{CancelGuard, ToolHandler};
use std::path::Path;
use tempfile::TempDir;

async fn run_ls(cwd: &Path, args: serde_json::Value) -> anyhow::Result<String> {
    let cancel = CancelGuard::new();
    let out = LsTool.execute(args, cwd, None, &cancel).await?;
    Ok(out.content)
}

async fn run_ls_with_cancel(
    cwd: &Path,
    args: serde_json::Value,
    cancel: &CancelGuard,
) -> anyhow::Result<String> {
    let out = LsTool.execute(args, cwd, None, cancel).await?;
    Ok(out.content)
}

fn fixture() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("hello.txt"), b"hi").unwrap();
    std::fs::write(dir.path().join(".hidden"), b"x").unwrap();
    std::fs::write(dir.path().join("sub/nested.txt"), b"nested").unwrap();
    dir
}

#[tokio::test]
async fn ls_lists_sorted_rows_with_sizes() {
    let dir = fixture();
    let content = run_ls(dir.path(), serde_json::json!({})).await.unwrap();

    assert!(content.contains("entries"), "{content}");
    assert!(content.contains("hello.txt\tfile\t2B"), "{content}");
    assert!(content.contains("sub\tdir\t-"), "{content}");
    assert!(!content.contains(".hidden"), "{content}");
    assert!(!content.contains("nested.txt"), "{content}");
}

#[tokio::test]
async fn ls_hidden_included_when_requested() {
    let dir = fixture();
    let content = run_ls(dir.path(), serde_json::json!({ "hidden": true }))
        .await
        .unwrap();
    assert!(content.contains(".hidden"), "{content}");
}

#[tokio::test]
async fn ls_recursive_descends_and_stops_at_depth_three() {
    let dir = TempDir::new().unwrap();
    let deep = dir.path().join("a/b/c/d");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("too-deep.txt"), b"x").unwrap();
    std::fs::write(dir.path().join("a/b/c/at-limit.txt"), b"x").unwrap();

    let content = run_ls(dir.path(), serde_json::json!({ "recursive": true }))
        .await
        .unwrap();

    assert!(content.contains("a/b/c/at-limit.txt"), "{content}");
    assert!(!content.contains("too-deep.txt"), "{content}");
}

#[tokio::test]
async fn ls_missing_path_is_error() {
    let dir = TempDir::new().unwrap();
    let err = run_ls(dir.path(), serde_json::json!({ "path": "nope" }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Path not found"), "{err}");
}

#[tokio::test]
async fn ls_empty_directory_reported() {
    let dir = TempDir::new().unwrap();
    let content = run_ls(dir.path(), serde_json::json!({})).await.unwrap();
    assert_eq!(content, "Directory is empty");
}

#[cfg(unix)]
#[tokio::test]
async fn ls_symlink_row_shows_symlink_type() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("target.txt"), b"x").unwrap();
    std::os::unix::fs::symlink(dir.path().join("target.txt"), dir.path().join("alias")).unwrap();

    let content = run_ls(dir.path(), serde_json::json!({})).await.unwrap();
    assert!(content.contains("alias\tsymlink\t-"), "{content}");
}

#[tokio::test]
async fn ls_recursive_cap_keeps_first_rows_in_sorted_order() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir(dir.path().join("a")).unwrap();
    std::fs::write(dir.path().join("a/child"), "").unwrap();
    std::fs::write(dir.path().join("a.txt"), "").unwrap();

    let content = run_ls(
        dir.path(),
        serde_json::json!({ "recursive": true, "max_results": 2 }),
    )
    .await
    .unwrap();
    let a_txt = content.find("a.txt").expect("a.txt present");
    let dir_row = content.find("\na\tdir").expect("dir row present");
    assert!(dir_row < a_txt, "expected sorted order, got: {content}");
    assert!(
        !content.contains("a/child"),
        "cap must drop a/child, got: {content}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn ls_fifo_renders_other_type() {
    let dir = TempDir::new().unwrap();
    std::process::Command::new("mkfifo")
        .arg(dir.path().join("pipe"))
        .status()
        .unwrap();

    let content = run_ls(dir.path(), serde_json::json!({})).await.unwrap();
    assert!(content.contains("pipe\tother\t-"), "{content}");
}

#[tokio::test]
async fn ls_cancelled_returns_operation_cancelled() {
    let dir = fixture();
    let cancel = CancelGuard::new();
    cancel.cancel();

    let err = run_ls_with_cancel(dir.path(), serde_json::json!({}), &cancel)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Operation cancelled"), "{err}");
}

#[tokio::test]
async fn ls_cancelled_empty_directory_returns_operation_cancelled() {
    let dir = TempDir::new().unwrap();
    let cancel = CancelGuard::new();
    cancel.cancel();

    let err = run_ls_with_cancel(dir.path(), serde_json::json!({}), &cancel)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Operation cancelled"), "{err}");
}
