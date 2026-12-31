//! Grep tool — regex content search over a directory tree.
//!
//! Searches file or directory targets (`path`, a string or an array) with
//! `grep-searcher` inside `spawn_blocking`: directories walk with
//! `ignore::WalkBuilder` (gitignore + `.llmignore`, sorted), files are
//! searched directly. Output mirrors `read`: a header, `path:line:text`
//! matches (`path:line-text` for context), `path: count` lines in `count`
//! mode, and a cap hint when the walk stops early.

use super::search_common::{
    PathKind, ResultCap, assemble_output, build_walker, classify_candidate, display_path,
    parse_bool, parse_max_results, parse_optional_integral, parse_string, resolve_candidate,
    truncate_line,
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
             Returns matches as path:line:text (context lines as path:line-text), sorted by path within each directory target. \
             Smart-case by default: insensitive unless the pattern contains uppercase. \
             Binary files are reported as 'binary file matches' instead of scanned (in `count` mode, matching lines are counted). \
             Respects .gitignore, global gitignore, and .llmignore. \
             With `count`, returns one `path: count` line per matching file."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Regex pattern to search for"},
                    "path": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}], "description": "File or directory to search (relative or absolute). Accepts a single path or an array of paths; each may be a file or a directory. Default: current directory."},
                    "case_sensitive": {"type": "boolean", "description": "Force case sensitivity. Default: smart-case (insensitive unless the pattern has uppercase)."},
                    "context": {"type": "number", "description": "Context lines before and after each match (0-5). Default: 0. Ignored when `count` is true."},
                    "glob": {"type": "string", "description": "Only search files whose path (relative to a directory `path`) matches this glob, e.g. \"*.rs\"; a bare \"*.rs\" matches only top-level files — use \"**/*.rs\" for recursive matches. Ignored for file `path` entries."},
                    "hidden": {"type": "boolean", "description": "Include hidden files. Default: false."},
                    "count": {"type": "boolean", "description": "Return one `path: count` line per matching file instead of match lines. `context` is ignored. Default: false."},
                    "max_results": {"type": "number", "description": "Maximum matches to return (1-1000). Default: 100. In `count` mode, caps files listed."}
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

/// Sink that counts matching lines in a file, used in `count` mode.
struct MatchCountSink {
    count: usize,
}

impl Sink for MatchCountSink {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        // A multi-line match is one `matched` call spanning several lines;
        // `grep -c` counts lines, so count the block's lines.
        self.count += String::from_utf8_lossy(mat.bytes()).lines().count().max(1);
        Ok(true)
    }
}

/// One resolved `path` entry: a file searched directly, or a directory
/// walked with `build_walker`.
#[derive(Debug)]
enum Target {
    File(std::path::PathBuf),
    Dir(std::path::PathBuf),
}

/// Resolve the `path` argument (default: `cwd`) into validated targets.
/// A string yields one target, an array yields one per element, in input
/// order. Every target is checked before any searching happens.
fn parse_targets(cwd: &Path, args: &serde_json::Value) -> anyhow::Result<Vec<Target>> {
    let raw: Vec<String> = match args.get("path") {
        None => match classify_candidate(cwd) {
            Ok(PathKind::Dir) => return Ok(vec![Target::Dir(cwd.to_path_buf())]),
            Ok(PathKind::File) => {
                return Err(anyhow::anyhow!(
                    "Path is not a directory: {}",
                    cwd.display()
                ));
            }
            Err(e) => return Err(e),
        },
        Some(v) if v.is_string() => {
            if v.as_str().is_none_or(str::is_empty) {
                return Err(anyhow::anyhow!("path must not be empty"));
            }
            vec![v.as_str().unwrap().to_string()]
        }
        Some(v) if let Some(arr) = v.as_array() => {
            if arr.is_empty() {
                return Err(anyhow::anyhow!("path must not be empty"));
            }
            let mut out = Vec::new();
            for (i, entry) in arr.iter().enumerate() {
                match entry.as_str() {
                    Some(s) if !s.is_empty() => out.push(s.to_string()),
                    Some(_) => {
                        return Err(anyhow::anyhow!("path entry {i} must not be empty"));
                    }
                    None => {
                        return Err(anyhow::anyhow!(
                            "path entry {i} must be a string, got {entry}"
                        ));
                    }
                }
            }
            out
        }
        Some(v) => {
            return Err(anyhow::anyhow!(
                "path must be a string or an array of strings, got {v}"
            ));
        }
    };
    raw.into_iter()
        .map(|entry| {
            let candidate = resolve_candidate(cwd, &entry);
            classify_candidate(&candidate).map(|kind| match kind {
                PathKind::File => Target::File(candidate),
                PathKind::Dir => Target::Dir(candidate),
            })
        })
        .collect()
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

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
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
        let rendered = format!("{}:{}-{}", self.display, line_number, truncate_line(text));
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

/// Search one file in count mode: one `path: count` line. Returns the cap
/// overflow state and the count accepted (0 when the line was capped out).
#[expect(
    clippy::too_many_arguments,
    reason = "one file search needs path, display, matcher, searcher, and shared output state"
)]
fn search_count_file(
    path: &Path,
    display: &str,
    matcher: &grep_regex::RegexMatcher,
    searcher: &mut Searcher,
    cap: &mut ResultCap,
    lines: &mut Vec<String>,
    files_with_matches: &mut Vec<String>,
    had_io_error: &std::cell::Cell<bool>,
) -> (bool, usize) {
    let mut sink = MatchCountSink { count: 0 };
    if searcher.search_path(matcher, path, &mut sink).is_err() {
        had_io_error.set(true);
        return (cap.overflowed(), 0);
    }
    let accepted = if sink.count > 0 {
        let rendered = format!("{display}: {}", sink.count);
        if cap.push_entry(&rendered) {
            files_with_matches.push(display.to_string());
            lines.push(rendered);
            sink.count
        } else {
            0
        }
    } else {
        0
    };
    (cap.overflowed(), accepted)
}

/// Search one file in match mode, rendering lines and context with
/// binary-file roll-back. Returns whether the cap has overflowed.
#[expect(
    clippy::too_many_arguments,
    reason = "one file search needs path, display, matcher, both searchers, and shared output state"
)]
fn search_match_file(
    path: &Path,
    display: &str,
    matcher: &grep_regex::RegexMatcher,
    match_searcher: &mut Searcher,
    count_searcher: &mut Searcher,
    cap: &mut ResultCap,
    lines: &mut Vec<String>,
    files_with_matches: &mut Vec<String>,
    had_io_error: &std::cell::Cell<bool>,
) -> bool {
    let lines_before = lines.len();
    let files_before = files_with_matches.len();
    let cap_before = cap.clone();
    let binary_seen = {
        let mut sink = GrepSink {
            display: display.to_string(),
            cap,
            lines,
            files_with_matches,
            file_counted: false,
            binary_seen: false,
            pending_context_start: None,
        };
        if match_searcher
            .search_path(matcher, path, &mut sink)
            .is_err()
        {
            had_io_error.set(true);
        }
        sink.binary_seen
    };
    if binary_seen {
        // Detection is buffer-dependent: matches accepted before the NUL's
        // buffer must not stand next to the binary report, so roll the
        // file's lines back and re-derive from a binary-free pass.
        lines.truncate(lines_before);
        files_with_matches.truncate(files_before);
        *cap = cap_before;
        // Confirm a line actually matches before reporting the file as
        // binary (the NUL may precede any match).
        let mut count_sink = CountSink { found: false };
        let _ = count_searcher.search_path(matcher, path, &mut count_sink);
        if count_sink.found {
            let rendered = format!("{display}: binary file matches");
            if cap.push_entry(&rendered) {
                lines.push(rendered);
                files_with_matches.push(display.to_string());
            }
        }
    }
    cap.overflowed()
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
        let count = parse_bool(&args, "count", false)?;
        // `count` ignores `context` entirely: not parsed, not range-checked.
        let context = if count {
            0
        } else {
            match parse_optional_integral(&args, "context")? {
                None => 0,
                Some(v) if v > MAX_CONTEXT => {
                    return Err(anyhow::anyhow!(
                        "context must be between 0 and {MAX_CONTEXT}"
                    ));
                }
                Some(v) => v,
            }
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
        let targets = parse_targets(cwd, &args)?;
        let sensitive = case_sensitive.unwrap_or_else(|| pattern.chars().any(char::is_uppercase));
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(!sensitive)
            .multi_line(true)
            .build(pattern)
            .map_err(|e| anyhow::anyhow!("Pattern is not a valid regex: {e}"))?;

        let cancel_flag = cancel.clone();
        let glob_for_task = glob;
        let cwd_for_task = cwd.to_path_buf();
        let result = tokio::task::spawn_blocking(move || {
            let mut cap = ResultCap::new(max_results);
            let mut lines: Vec<String> = Vec::new();
            let mut files_with_matches: Vec<String> = Vec::new();
            let had_io_error = std::cell::Cell::new(false);
            let mut total_matches = 0usize;
            let mut match_searcher = (!count).then(|| {
                SearcherBuilder::new()
                    .line_number(true)
                    .multi_line(true)
                    .binary_detection(BinaryDetection::quit(b'\x00'))
                    .before_context(context as usize)
                    .after_context(context as usize)
                    .build()
            });
            let mut count_searcher = SearcherBuilder::new()
                .line_number(true)
                .multi_line(true)
                .binary_detection(BinaryDetection::none())
                .build();
            // Dispatch one file to the active mode; returns true when the
            // caller should stop: cancelled, or the cap has overflowed.
            let mut search_file = |path: &Path, display: &str| -> bool {
                if cancel_flag.is_cancelled() {
                    return true;
                }
                if count {
                    let (overflowed, accepted) = search_count_file(
                        path,
                        display,
                        &matcher,
                        &mut count_searcher,
                        &mut cap,
                        &mut lines,
                        &mut files_with_matches,
                        &had_io_error,
                    );
                    total_matches += accepted;
                    overflowed
                } else {
                    search_match_file(
                        path,
                        display,
                        &matcher,
                        match_searcher.as_mut().expect("match searcher built"),
                        &mut count_searcher,
                        &mut cap,
                        &mut lines,
                        &mut files_with_matches,
                        &had_io_error,
                    )
                }
            };
            for target in &targets {
                let mut stopped = false;
                match target {
                    Target::File(path) => {
                        let display = display_path(&cwd_for_task, path);
                        if search_file(path, &display) {
                            break;
                        }
                    }
                    Target::Dir(root) => {
                        for entry in build_walker(root, hidden).build() {
                            let Ok(entry) = entry else {
                                had_io_error.set(true);
                                continue;
                            };
                            let Some(file_type) = entry.file_type() else {
                                continue;
                            };
                            if !file_type.is_file() {
                                continue;
                            }
                            let path = entry.path();
                            if let Some(glob) = &glob_for_task
                                && !glob.is_match(path.strip_prefix(root).unwrap_or(path))
                            {
                                continue;
                            }
                            let display = display_path(&cwd_for_task, path);
                            if search_file(path, &display) {
                                stopped = true;
                                break;
                            }
                        }
                    }
                }
                if stopped {
                    break;
                }
            }
            if cancel_flag.is_cancelled() {
                return Err(());
            }
            Ok((
                cap,
                lines,
                files_with_matches,
                had_io_error.get(),
                total_matches,
            ))
        })
        .await
        .map_err(|e| anyhow::anyhow!("Search task failed: {e}"))?;

        let (cap, lines, files_with_matches, had_io_error, total_matches) =
            result.map_err(|()| anyhow::anyhow!("Operation cancelled"))?;
        if lines.is_empty() {
            return Ok(ToolOutput::text(if had_io_error {
                "No matches found\n\n[Warning: some files could not be read.]".to_string()
            } else {
                "No matches found".to_string()
            }));
        }
        let files = files_with_matches.len();
        let total = if count { total_matches } else { cap.entries() };
        let header = if total == 1 && files == 1 {
            "1 match in 1 file".to_string()
        } else {
            format!(
                "{total} matches in {files} file{}",
                if files == 1 { "" } else { "s" }
            )
        };
        Ok(ToolOutput::text(assemble_output(
            header,
            &lines,
            had_io_error,
            "Warning: some files could not be read.",
            &cap,
            if count { "files" } else { "matches" },
            "Narrow `path` or `glob`, or raise `max_results`.",
        )))
    }
}
