//! Find tool — glob file search over a directory tree.
//!
//! Walks with `ignore::WalkBuilder` (gitignore + `.llmignore`, sorted) inside
//! `spawn_blocking` and matches the root-relative path against a `globset`
//! glob. One path per line, capped like `grep`.

use super::search_common::{
    ResultCap, assemble_output, build_walker, display_path, parse_bool, parse_max_results,
    parse_string, resolve_root, truncate_line,
};
use super::{CancelGuard, ToolDefinition, ToolHandler, ToolOutput};
use async_trait::async_trait;
use std::path::Path;
use tokio::sync::mpsc;

/// Default results returned, and the hard cap a caller may raise to.
const DEFAULT_MAX_RESULTS: usize = 200;
const MAX_RESULTS_CAP: usize = 1000;

pub struct FindTool;

impl std::fmt::Debug for FindTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FindTool")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryType {
    File,
    Dir,
    All,
}

impl ToolDefinition for FindTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "find".to_string(),
            "Find files and directories by glob pattern. Respects .gitignore, global gitignore, and .llmignore. \
             Returns one root-relative path per line, sorted. \
             Use \"**/*.rs\" for recursive matches; a bare \"*.rs\" matches only top-level files."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Glob pattern, matched against the path relative to `path`, e.g. \"**/*.rs\""},
                    "path": {"type": "string", "description": "Directory to search (relative or absolute). Default: current directory."},
                    "hidden": {"type": "boolean", "description": "Include hidden files. Default: false."},
                    "type": {"type": "string", "enum": ["file", "dir", "all"], "description": "Entry kind to return. Default: file. Symlinks are only returned with type \"all\"."},
                    "max_results": {"type": "number", "description": "Maximum entries to return (1-1000). Default: 200."}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        )
    }
}

#[async_trait]
impl ToolHandler for FindTool {
    async fn execute(
        &self,
        args: serde_json::Value,
        cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        let pattern = parse_string(&args, "pattern")?
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: pattern"))?;
        if pattern.is_empty() {
            return Err(anyhow::anyhow!("pattern cannot be empty"));
        }
        let matcher = globset::GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(|e| anyhow::anyhow!("Invalid glob pattern: {e}"))?
            .compile_matcher();
        let entry_type = match parse_string(&args, "type")? {
            None | Some("file") => EntryType::File,
            Some("dir") => EntryType::Dir,
            Some("all") => EntryType::All,
            Some(other) => {
                return Err(anyhow::anyhow!(
                    "type must be one of: file, dir, all (got {other})"
                ));
            }
        };
        let max_results = parse_max_results(&args, DEFAULT_MAX_RESULTS, MAX_RESULTS_CAP)?;
        let hidden = parse_bool(&args, "hidden", false)?;
        let root = resolve_root(cwd, parse_string(&args, "path")?)?;

        let cancel_flag = cancel.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut cap = ResultCap::new(max_results);
            let mut lines: Vec<String> = Vec::new();
            let mut had_io_error = false;
            for entry in build_walker(&root, hidden).build() {
                let Ok(entry) = entry else {
                    had_io_error = true;
                    continue;
                };
                if cancel_flag.is_cancelled() {
                    return Err(());
                }
                if entry.depth() == 0 {
                    continue;
                }
                let Some(file_type) = entry.file_type() else {
                    continue;
                };
                let matches_type = match entry_type {
                    EntryType::File => file_type.is_file(),
                    EntryType::Dir => file_type.is_dir(),
                    EntryType::All => {
                        file_type.is_file() || file_type.is_dir() || file_type.is_symlink()
                    }
                };
                if !matches_type {
                    continue;
                }
                let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
                if !matcher.is_match(rel) {
                    continue;
                }
                let rendered = truncate_line(&display_path(&root, entry.path()));
                if cap.push_entry(&rendered) {
                    lines.push(rendered);
                } else {
                    break;
                }
            }
            Ok((cap, lines, had_io_error))
        })
        .await
        .map_err(|e| anyhow::anyhow!("Search task failed: {e}"))?;

        let (cap, lines, had_io_error) =
            result.map_err(|()| anyhow::anyhow!("Operation cancelled"))?;
        if lines.is_empty() {
            return Ok(ToolOutput::text(if had_io_error {
                "No files found\n\n[Warning: some entries could not be read.]".to_string()
            } else {
                "No files found".to_string()
            }));
        }
        let (singular, plural) = match entry_type {
            EntryType::File => ("1 file", "files"),
            EntryType::Dir => ("1 directory", "directories"),
            EntryType::All => ("1 entry", "entries"),
        };
        let header = if lines.len() == 1 {
            singular.to_string()
        } else {
            format!("{} {plural}", lines.len())
        };
        Ok(ToolOutput::text(assemble_output(
            header,
            &lines,
            had_io_error,
            "Warning: some entries could not be read.",
            &cap,
            "entries",
            "Narrow `path` or `pattern`, or raise `max_results`.",
        )))
    }
}
