//! Grep tool — regex content search over a directory tree.
//!
//! Walks with `ignore::WalkBuilder` (gitignore + `.llmignore`, sorted) and
//! searches each file with `grep-searcher` inside `spawn_blocking`. Output
//! mirrors `read`: a header, `path:line:text` matches (`path:line-text` for
//! context), and a cap hint when the walk stops early.

use super::search_common::{
    ResultCap, assemble_output, build_walker, display_path, parse_bool, parse_max_results,
    parse_optional_integral, parse_string, resolve_root, truncate_line,
};
use super::{CancelGuard, ToolDefinition, ToolHandler, ToolOutput};
use async_trait::async_trait;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{
    BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkMatch,
};
use std::path::Path;
use tokio::sync::mpsc;

/// Default matches returned, and the hard cap a caller may raise to.
const DEFAULT_MAX_RESULTS: usize = 100;
const MAX_RESULTS_CAP: usize = 1000;
/// Maximum `context` lines on either side of a match.
const MAX_CONTEXT: u64 = 5;

pub struct GrepTool;

impl std::fmt::Debug for GrepTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GrepTool")
    }
}

impl ToolDefinition for GrepTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "grep".to_string(),
            "Search file contents for a regex pattern. \
             Returns matches as path:line:text (context lines as path:line-text), sorted by path. \
             Smart-case by default: insensitive unless the pattern contains uppercase. \
             Binary files are reported as 'binary file matches' instead of scanned. \
             Respects .gitignore, global gitignore, and .llmignore."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Regex pattern to search for"},
                    "path": {"type": "string", "description": "Directory to search (relative or absolute). Default: current directory."},
                    "case_sensitive": {"type": "boolean", "description": "Force case sensitivity. Default: smart-case (insensitive unless the pattern has uppercase)."},
                    "context": {"type": "number", "description": "Context lines before and after each match (0-5). Default: 0."},
                    "glob": {"type": "string", "description": "Only search files whose path (relative to `path`) matches this glob, e.g. \"*.rs\"; a bare \"*.rs\" matches only top-level files — use \"**/*.rs\" for recursive matches."},
                    "hidden": {"type": "boolean", "description": "Include hidden files. Default: false."},
                    "max_results": {"type": "number", "description": "Maximum matches to return (1-1000). Default: 100."}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        )
    }
}

/// Minimal sink that stops at the first match, used to confirm a binary
/// file contains a match at all before reporting `binary file matches`.
struct CountSink {
    found: bool,
}

impl Sink for CountSink {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, _mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.found = true;
        Ok(false)
    }
}

/// Per-file search sink: renders matches and context into the shared cap.
struct GrepSink<'a> {
    display: String,
    cap: &'a mut ResultCap,
    lines: &'a mut Vec<String>,
    files_with_matches: &'a mut Vec<String>,
    file_counted: bool,
    binary_seen: bool,
    /// Index of the first context line since the last accepted match.
    /// Rolled back if the following match is rejected on the byte budget,
    /// so a `before` context line never appears without its match.
    pending_context_start: Option<usize>,
}

impl Sink for GrepSink<'_> {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _searcher: &Searcher,
        mat: &SinkMatch<'_>,
    ) -> Result<bool, Self::Error> {
        let line_number = mat.line_number().unwrap_or(0);
        let text = String::from_utf8_lossy(mat.bytes());
        let text = text.trim_end_matches(['\r', '\n']);
        let rendered = format!(
            "{}:{}:{}",
            self.display,
            line_number,
            truncate_line(&text.replace(['\r', '\n'], "\\n"))
        );
        if self.cap.push_entry(&rendered) {
            if !self.file_counted {
                self.files_with_matches.push(self.display.clone());
                self.file_counted = true;
            }
            self.pending_context_start = None;
            self.lines.push(rendered);
            Ok(true)
        } else {
            if let Some(start) = self.pending_context_start.take() {
                self.lines.truncate(start);
            }
            Ok(false)
        }
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        if self.cap.is_full() {
            // The searcher stops before the match, so roll back any pending
            // `before` context accepted for it.
            self.cap.mark_overflowed();
            if let Some(start) = self.pending_context_start.take() {
                self.lines.truncate(start);
            }
            return Ok(false);
        }
        let line_number = context.line_number().unwrap_or(0);
        let text = String::from_utf8_lossy(context.bytes());
        let text = text.trim_end_matches(['\r', '\n']);
        let rendered = format!(
            "{}:{}-{}",
            self.display,
            line_number,
            truncate_line(text)
        );
        if self.cap.push_context(&rendered) {
            // Only `before` context is pending: an after-context line
            // belongs to a match already accepted.
            if *context.kind() == SinkContextKind::Before && self.pending_context_start.is_none() {
                self.pending_context_start = Some(self.lines.len());
            }
            self.lines.push(rendered);
            Ok(true)
        } else {
            // Byte budget spent before the match arrived: same rollback.
            if *context.kind() == SinkContextKind::Before
                && let Some(start) = self.pending_context_start.take()
            {
                self.lines.truncate(start);
            }
            Ok(false)
        }
    }

    fn binary_data(
        &mut self,
        _searcher: &Searcher,
        _binary_byte_offset: u64,
    ) -> Result<bool, Self::Error> {
        // Defer the report until a second pass confirms a line actually
        // matches: `BinaryDetection::quit` fires on the first NUL, which
        // may precede any match in the file.
        self.binary_seen = true;
        Ok(false)
    }
}

#[async_trait]
impl ToolHandler for GrepTool {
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
        let case_sensitive = match args.get("case_sensitive") {
            Some(v) => Some(
                v.as_bool()
                    .ok_or_else(|| anyhow::anyhow!("case_sensitive must be a boolean"))?,
            ),
            None => None,
        };
        let context = match parse_optional_integral(&args, "context")? {
            None => 0,
            Some(v) if v > MAX_CONTEXT => {
                return Err(anyhow::anyhow!("context must be between 0 and {MAX_CONTEXT}"));
            }
            Some(v) => v,
        };
        let max_results = parse_max_results(&args, DEFAULT_MAX_RESULTS, MAX_RESULTS_CAP)?;
        let hidden = parse_bool(&args, "hidden", false)?;
        let glob = match parse_string(&args, "glob")? {
            Some(g) => Some(
                globset::GlobBuilder::new(g)
                    .literal_separator(true)
                    .build()
                    .map_err(|e| anyhow::anyhow!("Invalid glob pattern: {e}"))?
                    .compile_matcher(),
            ),
            None => None,
        };
        let root = resolve_root(cwd, parse_string(&args, "path")?)?;
        let sensitive = case_sensitive.unwrap_or_else(|| pattern.chars().any(char::is_uppercase));
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(!sensitive)
            .multi_line(true)
            .build(pattern)
            .map_err(|e| anyhow::anyhow!("Pattern is not a valid regex: {e}"))?;

        let cancel_flag = cancel.clone();
        let glob_for_task = glob;
        let result = tokio::task::spawn_blocking(move || {
            let mut searcher = SearcherBuilder::new()
                .line_number(true)
                .multi_line(true)
                .binary_detection(BinaryDetection::quit(b'\x00'))
                .before_context(context as usize)
                .after_context(context as usize)
                .build();
            let mut cap = ResultCap::new(max_results);
            let mut lines: Vec<String> = Vec::new();
            let mut files_with_matches: Vec<String> = Vec::new();
            let mut had_io_error = false;
            for entry in build_walker(&root, hidden).build() {
                let Ok(entry) = entry else {
                    had_io_error = true;
                    continue;
                };
                if cancel_flag.is_cancelled() {
                    return Err(());
                }
                let Some(file_type) = entry.file_type() else {
                    continue;
                };
                if !file_type.is_file() {
                    continue;
                }
                let path = entry.path();
                if let Some(glob) = &glob_for_task
                    && !glob
                        .is_match(path.strip_prefix(&root).unwrap_or(path))
                {
                    continue;
                }
                let display = display_path(&root, path);
                let lines_before = lines.len();
                let files_before = files_with_matches.len();
                let cap_before = cap.clone();
                let binary_seen = {
                    let mut sink = GrepSink {
                        display: display.clone(),
                        cap: &mut cap,
                        lines: &mut lines,
                        files_with_matches: &mut files_with_matches,
                        file_counted: false,
                        binary_seen: false,
                        pending_context_start: None,
                    };
                    if searcher.search_path(&matcher, path, &mut sink).is_err() {
                        had_io_error = true;
                    }
                    sink.binary_seen
                };
                if binary_seen {
                    // Detection is buffer-dependent: matches accepted before
                    // the NUL's buffer must not stand next to the binary
                    // report, so roll the file's lines back and re-derive
                    // from a binary-free pass.
                    lines.truncate(lines_before);
                    files_with_matches.truncate(files_before);
                    cap = cap_before;
                    // Confirm a line actually matches before reporting the
                    // file as binary (the NUL may precede any match).
                    let mut count_searcher = SearcherBuilder::new()
                        .line_number(true)
                        .multi_line(true)
                        .binary_detection(BinaryDetection::none())
                        .build();
                    let mut count_sink = CountSink { found: false };
                    let _ = count_searcher.search_path(&matcher, path, &mut count_sink);
                    if count_sink.found {
                        let rendered = format!("{display}: binary file matches");
                        if cap.push_entry(&rendered) {
                            lines.push(rendered);
                            files_with_matches.push(display);
                        }
                    }
                }
                if cap.overflowed() {
                    break;
                }
            }
            Ok((cap, lines, files_with_matches, had_io_error))
        })
        .await
        .map_err(|e| anyhow::anyhow!("Search task failed: {e}"))?;

        let (cap, lines, files_with_matches, had_io_error) =
            result.map_err(|()| anyhow::anyhow!("Operation cancelled"))?;
        if lines.is_empty() {
            return Ok(ToolOutput::text(if had_io_error {
                "No matches found\n\n[Warning: some files could not be read.]".to_string()
            } else {
                "No matches found".to_string()
            }));
        }
        let files = files_with_matches.len();
        let header = if cap.entries() == 1 && files == 1 {
            "1 match in 1 file".to_string()
        } else {
            format!(
                "{} matches in {} file{}",
                cap.entries(),
                files,
                if files == 1 { "" } else { "s" }
            )
        };
        Ok(ToolOutput::text(assemble_output(
            header,
            &lines,
            had_io_error,
            "Warning: some files could not be read.",
            &cap,
            "matches",
            "Narrow `path` or `glob`, or raise `max_results`.",
        )))
    }
}
