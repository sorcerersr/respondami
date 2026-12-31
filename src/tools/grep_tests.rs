use super::grep::GrepTool;
use super::{CancelGuard, ToolDefinition, ToolHandler};
use std::path::Path;
use tempfile::TempDir;

async fn run_grep(cwd: &Path, args: serde_json::Value) -> anyhow::Result<String> {
    let cancel = CancelGuard::new();
    let out = GrepTool.execute(args, cwd, None, &cancel).await?;
    Ok(out.content)
}

async fn run_grep_with_cancel(
    cwd: &Path,
    args: serde_json::Value,
    cancel: &CancelGuard,
) -> anyhow::Result<String> {
    let out = GrepTool.execute(args, cwd, None, cancel).await?;
    Ok(out.content)
}

#[tokio::test]
async fn grep_matches_single_line() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello\nneedle here\nbye\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();

    assert!(content.contains("1 match in 1 file"), "{content}");
    assert!(content.contains("a.txt:2:needle here"), "{content}");
}

#[tokio::test]
async fn grep_smart_case_lowercase_matches_uppercase() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "Foo bar\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "foo" }))
        .await
        .unwrap();

    assert!(content.contains("a.txt:1:Foo bar"), "{content}");
}

#[tokio::test]
async fn grep_smart_case_uppercase_pattern_is_sensitive() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "foo\nFoo\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "Foo" }))
        .await
        .unwrap();

    assert!(content.contains("a.txt:2:Foo"), "{content}");
    assert!(!content.contains("a.txt:1:foo"), "{content}");
}

#[tokio::test]
async fn grep_case_sensitive_override() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "Foo bar\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "foo", "case_sensitive": true }),
    )
    .await
    .unwrap();

    assert_eq!(content, "No matches found");
}

#[tokio::test]
async fn grep_context_lines_use_dash_separator() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "before\nneedle\nmiddle\nafter\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "context": 1 }),
    )
    .await
    .unwrap();

    assert!(content.contains("a.txt:1-before"), "{content}");
    assert!(content.contains("a.txt:2:needle"), "{content}");
    assert!(content.contains("a.txt:3-middle"), "{content}");
    assert!(!content.contains("a.txt:4-after"), "{content}");
}

#[tokio::test]
async fn grep_context_above_five_is_error() {
    let dir = TempDir::new().unwrap();
    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "x", "context": 6 }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("context must be between 0 and 5"),
        "{err}"
    );
}

#[tokio::test]
async fn grep_multi_line_match() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("a.txt"),
        "start of block\nmiddle line\nend of block\n",
    )
    .unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "(?s)start of block.*end of block" }),
    )
    .await
    .unwrap();

    assert!(content.contains("a.txt:1:"), "{content}");
    assert!(content.contains("start of block"), "{content}");
    assert!(content.contains("end of block"), "{content}");
}

#[tokio::test]
async fn grep_binary_file_reported_not_scanned() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("bin.dat"), b"\x00needle\x00").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();

    assert!(
        content.contains("bin.dat: binary file matches"),
        "{content}"
    );
}

#[tokio::test]
async fn grep_glob_limits_files() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("main.rs"), "needle\n").unwrap();
    std::fs::write(dir.path().join("notes.txt"), "needle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "glob": "*.rs" }),
    )
    .await
    .unwrap();

    assert!(content.contains("main.rs"), "{content}");
    assert!(!content.contains("notes.txt"), "{content}");
}

#[tokio::test]
async fn grep_max_results_stops_with_hint() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\nneedle\nneedle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "max_results": 1 }),
    )
    .await
    .unwrap();

    assert!(content.contains("Results capped at 1 matches"), "{content}");
    assert_eq!(content.lines().filter(|l| l.contains(":needle")).count(), 1);
}

#[tokio::test]
async fn grep_cancelled_returns_operation_cancelled() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    let cancel = CancelGuard::new();
    cancel.cancel();

    let err = run_grep_with_cancel(
        dir.path(),
        serde_json::json!({ "pattern": "needle" }),
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Operation cancelled"), "{err}");
}

#[tokio::test]
async fn grep_missing_path_and_bad_regex_are_errors() {
    let dir = TempDir::new().unwrap();
    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "x", "path": "nope" }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Path not found"), "{err}");

    let err = run_grep(dir.path(), serde_json::json!({ "pattern": "[" }))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("Pattern is not a valid regex"),
        "{err}"
    );
}

#[tokio::test]
async fn grep_hidden_excluded_by_default() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(".hidden.txt"), "needle\n").unwrap();
    std::fs::write(dir.path().join("visible.txt"), "needle\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert!(!content.contains(".hidden.txt"), "{content}");

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "hidden": true }),
    )
    .await
    .unwrap();
    assert!(content.contains(".hidden.txt"), "{content}");
}

#[tokio::test]
async fn grep_max_results_zero_is_error() {
    let dir = TempDir::new().unwrap();
    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "x", "max_results": 0 }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("max_results must be between 1 and 1000"),
        "{err}"
    );
}

#[tokio::test]
async fn grep_header_counts_only_files_with_shown_matches() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "needle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "max_results": 1 }),
    )
    .await
    .unwrap();

    assert!(content.contains("1 match in 1 file"), "{content}");
    assert!(!content.contains("1 matches in 2 files"), "{content}");
}

#[tokio::test]
async fn grep_default_max_results_is_100() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n".repeat(101)).unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();

    assert!(
        content.contains("Results capped at 100 matches"),
        "{content}"
    );
    assert_eq!(
        content.lines().filter(|l| l.contains(":needle")).count(),
        100
    );
}

#[tokio::test]
async fn grep_output_capped_at_50kb_by_bytes() {
    let dir = TempDir::new().unwrap();
    let line = format!("needle {}", "x".repeat(600));
    std::fs::write(dir.path().join("a.txt"), format!("{line}\n").repeat(300)).unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "max_results": 1000 }),
    )
    .await
    .unwrap();

    assert!(
        content.contains("Results capped at 1000 matches / 50.0KB"),
        "{content}"
    );
    assert!(content.len() < 51 * 1024, "output {} bytes", content.len());
}

/// Every context line (`path:line-text`, two colon fields) must belong to an
/// accepted match within `context` lines: the match follows it for `before`
/// context and precedes it for `after` context.
fn assert_no_orphan_context(content: &str, context: usize) {
    let lines: Vec<&str> = content
        .lines()
        .filter(|l| l.starts_with("a.txt:"))
        .collect();
    assert!(!lines.is_empty(), "expected results");
    let match_lines: std::collections::HashSet<usize> = lines
        .iter()
        .filter(|l| l.split(':').count() == 3)
        .filter_map(|l| l.split(':').nth(1)?.parse().ok())
        .collect();
    assert!(!match_lines.is_empty(), "expected matches");
    for line in &lines {
        if line.split(':').count() == 2 {
            let Some(number) = line
                .split(':')
                .nth(1)
                .and_then(|n| n.split('-').next())
                .and_then(|n| n.parse::<usize>().ok())
            else {
                continue;
            };
            let adjacent = (1..=context).any(|d| {
                match_lines.contains(&(number + d))
                    || number >= d && match_lines.contains(&(number - d))
            });
            assert!(adjacent, "orphan context line: {line}");
        }
    }
}

#[tokio::test]
async fn grep_before_context_never_orphaned_at_byte_cap() {
    let dir = TempDir::new().unwrap();
    // Alternating long context lines and matches: rendered lines truncate to
    // 500 chars, so the 50 KB budget runs out mid-file.
    let mut fixture = String::new();
    for _ in 0..200 {
        fixture.push_str(&format!("before {} \n", "x".repeat(600)));
        fixture.push_str(&format!("needle {} \n", "y".repeat(600)));
    }
    std::fs::write(dir.path().join("a.txt"), fixture).unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "context": 1, "max_results": 1000 }),
    )
    .await
    .unwrap();

    assert_no_orphan_context(&content, 1);
    assert!(
        content.contains("Results capped at 1000 matches / 50.0KB"),
        "{content}"
    );
}

#[tokio::test]
async fn grep_before_context_never_orphaned_at_byte_cap_with_context_two() {
    let dir = TempDir::new().unwrap();
    let mut fixture = String::new();
    for _ in 0..200 {
        fixture.push_str(&format!("before {} \n", "x".repeat(600)));
        fixture.push_str(&format!("before2 {} \n", "x".repeat(600)));
        fixture.push_str(&format!("needle {} \n", "y".repeat(600)));
    }
    std::fs::write(dir.path().join("a.txt"), fixture).unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "context": 2, "max_results": 1000 }),
    )
    .await
    .unwrap();

    assert_no_orphan_context(&content, 2);
    assert!(
        content.contains("Results capped at 1000 matches / 50.0KB"),
        "{content}"
    );
}

#[tokio::test]
async fn grep_glob_matches_top_level_only() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("top.rs"), "needle\n").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/nested.rs"), "needle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "glob": "*.rs" }),
    )
    .await
    .unwrap();
    assert!(content.contains("top.rs"), "{content}");
    assert!(!content.contains("nested.rs"), "{content}");

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "glob": "**/*.rs" }),
    )
    .await
    .unwrap();
    assert!(content.contains("sub/nested.rs"), "{content}");
}

#[tokio::test]
async fn grep_binary_file_without_match_is_not_reported() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("bin.dat"), b"\x00nope\x00\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert_eq!(content, "No matches found", "{content}");
}

#[tokio::test]
async fn grep_binary_file_with_match_reports_binary_line() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("bin.dat"), b"\x00needle\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert!(
        content.contains("bin.dat: binary file matches"),
        "{content}"
    );
}

#[tokio::test]
async fn grep_binary_file_with_match_before_nul_reports_binary_line() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("bin.dat"), b"needle\n\x00rest\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert!(content.starts_with("1 match in 1 file\n"), "{content}");
    assert!(
        content.contains("bin.dat: binary file matches"),
        "{content}"
    );
    assert!(!content.contains("bin.dat:1:"), "{content}");
}

#[tokio::test]
async fn grep_binary_file_match_before_late_nul_reports_only_binary_line() {
    let dir = TempDir::new().unwrap();
    let mut data = b"needle\n".to_vec();
    data.extend_from_slice(&vec![b'f'; 100 * 1024]);
    data.push(0);
    std::fs::write(dir.path().join("bin.dat"), data).unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert!(content.starts_with("1 match in 1 file\n"), "{content}");
    assert!(
        content.contains("bin.dat: binary file matches"),
        "{content}"
    );
    assert!(!content.contains("bin.dat:1:"), "{content}");
}

#[tokio::test]
async fn grep_header_pluralizes_file_for_multiple_matches() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle one\nneedle two\n").unwrap();

    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert!(content.starts_with("2 matches in 1 file\n"), "{content}");
}

#[tokio::test]
async fn grep_wrong_typed_hidden_is_error() {
    let dir = TempDir::new().unwrap();
    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "hidden": "yes" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("hidden must be a boolean"),
        "{err}"
    );
}

#[tokio::test]
async fn grep_context_stops_once_cap_is_full() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("a.txt"),
        "ctx-before\nneedle\nctx-after\nneedle\n",
    )
    .unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "context": 1, "max_results": 1 }),
    )
    .await
    .unwrap();

    assert!(content.contains("a.txt:1-ctx-before"), "{content}");
    assert!(content.contains("a.txt:2:needle"), "{content}");
    assert!(!content.contains("ctx-after"), "{content}");
    assert_eq!(content.lines().filter(|l| l.contains(":needle")).count(), 1);
}

#[tokio::test]
async fn grep_file_target() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle here\n").unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "needle ignored\n").unwrap();
    std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();

    // Via the parent directory, the gitignored file is not searched.
    let content = run_grep(dir.path(), serde_json::json!({ "pattern": "needle" }))
        .await
        .unwrap();
    assert!(content.contains("a.txt:1:needle here"), "{content}");
    assert!(!content.contains("ignored.txt"), "{content}");

    // A file target bypasses the walker and its ignore rules.
    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": "ignored.txt" }),
    )
    .await
    .unwrap();
    assert!(
        content.contains("ignored.txt:1:needle ignored"),
        "{content}"
    );
}

#[tokio::test]
async fn grep_multi_target() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir(dir.path().join("d1")).unwrap();
    std::fs::create_dir(dir.path().join("d2")).unwrap();
    std::fs::write(dir.path().join("d1/one.txt"), "needle one\n").unwrap();
    std::fs::write(dir.path().join("d2/two.txt"), "needle two\n").unwrap();
    std::fs::write(dir.path().join("loose.txt"), "needle loose\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": ["d2", "d1"] }),
    )
    .await
    .unwrap();
    // Display paths are cwd-relative for every target, in input order.
    assert!(content.contains("d2/two.txt:1:needle two"), "{content}");
    assert!(content.contains("d1/one.txt:1:needle one"), "{content}");
    let two = content.find("d2/two.txt").expect("d2 match present");
    let one = content.find("d1/one.txt").expect("d1 match present");
    assert!(two < one, "input order not preserved: {content}");

    // `glob` filters directory entries but not file entries.
    let content = run_grep(
        dir.path(),
        serde_json::json!({
            "pattern": "needle",
            "path": ["d1", "loose.txt"],
            "glob": "*.rs",
        }),
    )
    .await
    .unwrap();
    assert!(content.contains("loose.txt:1:needle loose"), "{content}");
    assert!(!content.contains("one.txt"), "{content}");
}

#[tokio::test]
async fn grep_count_mode() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\nneedle\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "needle\n").unwrap();
    std::fs::write(dir.path().join("c.txt"), "nothing here\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true }),
    )
    .await
    .unwrap();
    assert!(content.contains("3 matches in 2 files"), "{content}");
    assert!(content.contains("a.txt: 2"), "{content}");
    assert!(content.contains("b.txt: 1"), "{content}");
    assert!(!content.contains("c.txt"), "{content}");
    assert!(!content.contains(":needle"), "{content}");

    // `context` is ignored in count mode, including values above 5.
    let with_context = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true, "context": 10 }),
    )
    .await
    .unwrap();
    assert_eq!(with_context, content);
}

#[tokio::test]
async fn grep_target_validation() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();

    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": [] }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("path must not be empty"), "{err}");

    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": ["a.txt", "nope"] }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("Path not found"), "{err}");

    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": ["a.txt", 42] }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("path entry 1 must be a string"),
        "{err}"
    );
}

#[tokio::test]
async fn grep_schema_lists_exact_properties() {
    let (_, _, schema) = GrepTool.definition();
    let mut props: Vec<String> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    props.sort();
    assert_eq!(
        props,
        [
            "case_sensitive",
            "context",
            "count",
            "glob",
            "hidden",
            "max_results",
            "path",
            "pattern"
        ]
    );
}

#[tokio::test]
async fn grep_count_mode_caps_files_listed() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "needle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true, "max_results": 1 }),
    )
    .await
    .unwrap();

    assert!(content.contains("Results capped at 1 files"), "{content}");
    assert_eq!(content.lines().filter(|l| l.contains(": 1")).count(), 1);
}

#[tokio::test]
async fn grep_count_mode_counts_binary_and_file_targets() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("bin.dat"), b"needle\nneedle\n\x00rest\n").unwrap();

    // Count mode counts matching lines in binary files, single pass.
    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true }),
    )
    .await
    .unwrap();
    assert!(content.contains("bin.dat: 2"), "{content}");
    assert!(!content.contains("binary file matches"), "{content}");

    // Count mode with a single file target.
    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true, "path": "bin.dat" }),
    )
    .await
    .unwrap();
    assert!(content.contains("bin.dat: 2"), "{content}");
}

#[tokio::test]
async fn grep_count_mode_counts_lines_not_match_blocks() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("a.txt"),
        "start of block\nmiddle line\nend of block\n",
    )
    .unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({
            "pattern": "(?s)start of block.*end of block",
            "count": true,
        }),
    )
    .await
    .unwrap();

    assert!(content.contains("a.txt: 3"), "{content}");
}

#[tokio::test]
async fn grep_target_edge_cases() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();

    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": 42 }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("path must be a string or an array of strings"),
        "{err}"
    );

    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": "yes" }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("count must be a boolean"), "{err}");

    // Duplicate file targets are searched twice, GNU-grep-like.
    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": ["a.txt", "a.txt"] }),
    )
    .await
    .unwrap();
    assert_eq!(
        content.lines().filter(|l| l.contains("a.txt:1:")).count(),
        2
    );

    // A FIFO is neither a file nor a directory.
    let fifo = dir.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let err = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": ["pipe"] }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("neither a file nor a directory"),
        "{err}"
    );

    // `count` works over an array of targets.
    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true, "path": ["a.txt"] }),
    )
    .await
    .unwrap();
    assert!(content.contains("a.txt: 1"), "{content}");
}

#[tokio::test]
async fn grep_path_schema_is_string_or_array() {
    let (_, _, schema) = GrepTool.definition();
    let any_of = schema["properties"]["path"]["anyOf"]
        .as_array()
        .expect("path schema has anyOf");
    assert_eq!(any_of.len(), 2);
    assert_eq!(any_of[0]["type"], "string");
    assert_eq!(any_of[1]["type"], "array");
}

#[tokio::test]
async fn grep_file_target_bypasses_hidden_filter() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(".hidden.txt"), "needle hidden\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "path": ".hidden.txt" }),
    )
    .await
    .unwrap();
    assert!(content.contains(".hidden.txt:1:needle hidden"), "{content}");
}

#[tokio::test]
async fn grep_count_mode_counts_lines_not_occurrences() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle needle needle\nneedle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true }),
    )
    .await
    .unwrap();
    // Two matching lines, four occurrences: `grep -c` counts lines.
    assert!(content.contains("a.txt: 2"), "{content}");
}

#[tokio::test]
async fn grep_count_mode_no_matches() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "nothing here\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true }),
    )
    .await
    .unwrap();
    assert_eq!(content, "No matches found");
}

#[tokio::test]
async fn grep_count_mode_header_uses_accepted_total_only() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\nneedle\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "needle\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "needle", "count": true, "max_results": 1 }),
    )
    .await
    .unwrap();
    // Only the first file (walk order) is listed; its accepted count is
    // the header total, not the sum over both files.
    assert!(content.contains("2 matches in 1 file"), "{content}");
    assert!(content.contains("a.txt: 2"), "{content}");
    assert!(!content.contains("b.txt"), "{content}");
}

#[tokio::test]
async fn grep_count_mode_counts_empty_matches() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.txt"), "abc\ndef\n").unwrap();

    let content = run_grep(
        dir.path(),
        serde_json::json!({ "pattern": "x*", "count": true }),
    )
    .await
    .unwrap();
    assert!(content.contains("a.txt: 2"), "{content}");
}
