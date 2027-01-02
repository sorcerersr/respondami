//! Ls tool — directory listing with sorted, humanized rows.
//!
//! Uses `tokio::fs::read_dir` directly (not the `ignore` walker): listing a
//! pointed-at directory should show what is there, not what gitignore would
//! hide. Recursion is capped at depth 3; dotfiles are skipped unless
//! `hidden` is set.

use super::search_common::{
    ResultCap, assemble_output, format_bytes, parse_bool, parse_max_results, parse_string,
    resolve_root, truncate_line,
};
use super::{CancelGuard, ToolDefinition, ToolHandler, ToolOutput};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

/// Default entries returned, and the hard cap a caller may raise to.
const DEFAULT_MAX_RESULTS: usize = 200;
const MAX_RESULTS_CAP: usize = 1000;
/// Maximum recursion depth when `recursive` is set (root is depth 0).
const MAX_DEPTH: usize = 3;

pub struct LsTool;

impl std::fmt::Debug for LsTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LsTool")
    }
}

impl ToolDefinition for LsTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "ls".to_string(),
            "List a directory as sorted name/type/size rows. \
             Non-recursive by default; set recursive to descend up to depth 3. \
             Hidden (dot) entries are skipped unless hidden is true."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory to list (relative or absolute). Default: current directory."},
                    "hidden": {"type": "boolean", "description": "Include hidden (dot) entries. Default: false."},
                    "recursive": {"type": "boolean", "description": "Descend into subdirectories, up to depth 3. Default: false."},
                    "max_results": {"type": "number", "description": "Maximum entries to return (1-1000). Default: 200."}
                },
                "additionalProperties": false
            }),
        )
    }
}

#[async_trait]
impl ToolHandler for LsTool {
    async fn execute(
        &self,
        args: serde_json::Value,
        cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        let max_results = parse_max_results(&args, DEFAULT_MAX_RESULTS, MAX_RESULTS_CAP)?;
        let hidden = parse_bool(&args, "hidden", false)?;
        let recursive = parse_bool(&args, "recursive", false)?;
        let root = resolve_root(cwd, parse_string(&args, "path")?)?;

        let mut collector = LsCollector {
            base: root.clone(),
            recursive,
            hidden,
            cancel: cancel.clone(),
            rows: Vec::new(),
            had_io_error: false,
        };
        collector.collect(&root, 0).await?;
        // Cap after sorting so a capped recursive listing keeps the first
        // `max_results` rows in sorted order, not DFS pre-order.
        let mut rows = std::mem::take(&mut collector.rows);
        rows.sort();
        let mut cap = ResultCap::new(max_results);
        let mut kept: Vec<String> = Vec::new();
        for row in rows {
            if cap.push_entry(&row) {
                kept.push(row);
            } else {
                break;
            }
        }
        rows = kept;
        let had_io_error = collector.had_io_error;

        if rows.is_empty() {
            return Ok(ToolOutput::text(if had_io_error {
                "Directory is empty\n\n[Warning: some entries could not be read.]".to_string()
            } else {
                "Directory is empty".to_string()
            }));
        }
        let header = if rows.len() == 1 {
            "1 entry".to_string()
        } else {
            format!("{} entries", rows.len())
        };
        Ok(ToolOutput::text(assemble_output(
            header,
            &rows,
            had_io_error,
            "Warning: some entries could not be read.",
            &cap,
            "entries",
            "Narrow `path`, or raise `max_results`.",
        )))
    }
}

/// Mutable state for one `ls` walk: the search root (for relative display),
/// the shared cap, and the collected rows.
struct LsCollector {
    base: PathBuf,
    recursive: bool,
    hidden: bool,
    cancel: CancelGuard,
    rows: Vec<String>,
    had_io_error: bool,
}

impl LsCollector {
    /// Collect sorted rows for one directory, recursing when allowed.
    /// Returns `Err` on cancellation; I/O errors on individual entries are
    /// skipped so one unreadable entry does not fail the whole listing.
    async fn collect(&mut self, dir: &Path, depth: usize) -> anyhow::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(anyhow::anyhow!("Operation cancelled"));
        }
        let mut read_dir = match tokio::fs::read_dir(dir).await {
            Ok(read_dir) => read_dir,
            Err(e) if depth == 0 => return Err(anyhow::anyhow!("Failed to list directory: {e}")),
            Err(_) => {
                self.had_io_error = true;
                return Ok(());
            }
        };
        let mut entries: Vec<PathBuf> = Vec::new();
        loop {
            match read_dir.next_entry().await {
                Ok(Some(entry)) => {
                    if self.cancel.is_cancelled() {
                        return Err(anyhow::anyhow!("Operation cancelled"));
                    }
                    if !self.hidden && entry.file_name().to_string_lossy().starts_with('.') {
                        continue;
                    }
                    entries.push(entry.path());
                }
                Ok(None) => break,
                Err(_) => {
                    self.had_io_error = true;
                    break;
                }
            }
        }
        entries.sort();
        for path in entries {
            if self.cancel.is_cancelled() {
                return Err(anyhow::anyhow!("Operation cancelled"));
            }
            let file_type = if let Ok(meta) = tokio::fs::symlink_metadata(&path).await {
                meta.file_type()
            } else {
                self.had_io_error = true;
                continue;
            };
            let name = path.strip_prefix(&self.base).map_or_else(
                |_| {
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    )
                },
                |rel| rel.display().to_string(),
            );
            let rendered = if file_type.is_symlink() {
                format!("{name}\tsymlink\t-")
            } else if file_type.is_dir() {
                format!("{name}\tdir\t-")
            } else if file_type.is_file() {
                if let Ok(m) = tokio::fs::metadata(&path).await {
                    format!("{name}\tfile\t{}", format_bytes(m.len() as usize))
                } else {
                    self.had_io_error = true;
                    format!("{name}\tfile\t-")
                }
            } else {
                format!("{name}\tother\t-")
            };
            let rendered = truncate_line(&rendered);
            self.rows.push(rendered);
            if self.recursive && file_type.is_dir() && depth < MAX_DEPTH {
                Box::pin(self.collect(&path, depth + 1)).await?;
            }
        }
        Ok(())
    }
}
