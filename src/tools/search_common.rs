//! Shared helpers for the search tools (`grep`, `find`, `ls`).
//!
//! Root resolution, the `ignore` walker configuration, argument parsing, and
//! the result cap shared by all three tools, so the cap/hint conventions stay
//! identical across the search surface.

use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

/// Maximum output bytes for any search tool, matching `read` and `bash`.
pub(crate) const MAX_OUTPUT_BYTES: usize = 50 * 1024;
/// Maximum characters rendered for a single result line before truncation.
pub(crate) const MAX_LINE_CHARS: usize = 500;

/// Resolve a `path` argument (default: `cwd`) to an existing directory.
/// Fails before any walking so bad arguments never produce partial output.
pub(crate) fn resolve_root(cwd: &Path, path_arg: Option<&str>) -> anyhow::Result<PathBuf> {
    let root = match path_arg {
        Some(p) => resolve_candidate(cwd, p),
        None => cwd.to_path_buf(),
    };
    match classify_candidate(&root) {
        Ok(PathKind::Dir) => Ok(root),
        Ok(PathKind::File) => Err(anyhow::anyhow!(
            "Path is not a directory: {}",
            root.display()
        )),
        Err(e) => Err(e),
    }
}

/// Resolve a user-supplied path entry against `cwd` (absolute entries are
/// kept as-is), without checking that it exists.
pub(crate) fn resolve_candidate(cwd: &Path, entry: &str) -> PathBuf {
    if Path::new(entry).is_absolute() {
        PathBuf::from(entry)
    } else {
        cwd.join(entry)
    }
}

/// Kind of an existing filesystem entry, for multi-target resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathKind {
    File,
    Dir,
}

/// Classify a resolved candidate as a file or directory, naming it in
/// errors, mirroring `resolve_root`'s messages.
pub(crate) fn classify_candidate(candidate: &Path) -> anyhow::Result<PathKind> {
    match std::fs::metadata(candidate) {
        Ok(meta) if meta.is_file() => Ok(PathKind::File),
        Ok(meta) if meta.is_dir() => Ok(PathKind::Dir),
        Ok(_) => Err(anyhow::anyhow!(
            "Path is neither a file nor a directory: {}",
            candidate.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(anyhow::anyhow!("Path not found: {}", candidate.display()))
        }
        Err(e) => Err(anyhow::anyhow!("Failed to access path: {e}")),
    }
}

/// `ignore::WalkBuilder` configured once for `grep` and `find`: gitignore plus a
/// project-local `.llmignore`, hidden entries skipped unless requested,
/// `.git` always pruned, symlinks never followed, and results sorted by
/// path so output is deterministic across runs.
///
/// `require_git(false)` applies `.gitignore` even outside a git repository,
/// matching how a fresh `tempfile` fixture (and many project roots) is laid
/// out; the `.git` prune keeps the repository directory itself out either way.
/// `git_global` and `git_exclude` stay on, so the user's global gitignore and
/// `.git/info/exclude` apply exactly as `rg`/`fd` would apply them.
pub(crate) fn build_walker(root: &Path, hidden: bool) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(!hidden)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .add_custom_ignore_filename(".llmignore")
        .follow_links(false)
        .sort_by_file_path(std::cmp::Ord::cmp)
        .filter_entry(|entry| entry.file_name() != ".git");
    builder
}

/// Display path for a search result: relative to the search root when
/// possible, absolute otherwise.
pub(crate) fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).map_or_else(
        |_| path.display().to_string(),
        |rel| rel.display().to_string(),
    )
}

/// Truncate a single rendered line to [`MAX_LINE_CHARS`] characters.
pub(crate) fn truncate_line(line: &str) -> String {
    if line.chars().count() > MAX_LINE_CHARS {
        let truncated: String = line.chars().take(MAX_LINE_CHARS).collect();
        format!("{truncated}…")
    } else {
        line.to_string()
    }
}

/// Humanize a byte count the way `read` does (`123B`, `1.5KB`, `2.0MB`).
pub(crate) fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Parse an optional integral argument. Accepts JSON integers and integral
/// floats (`5.0`); non-integral values are a hard error. Mirrors
/// `read::parse_integral` (kept local so `read` stays untouched).
pub(crate) fn parse_optional_integral(
    args: &serde_json::Value,
    key: &str,
) -> anyhow::Result<Option<u64>> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    if let Some(n) = v.as_u64() {
        return Ok(Some(n));
    }
    if let Some(f) = v.as_f64()
        && f.fract() == 0.0
        && f >= 0.0
        && f <= (1u64 << 53) as f64
    {
        return Ok(Some(f as u64));
    }
    Err(anyhow::anyhow!(
        "{key} must be a non-negative integer, got {v}"
    ))
}

/// Parse `max_results` with a default and a hard cap; `0` and values above
/// the cap are errors naming the valid range.
pub(crate) fn parse_max_results(
    args: &serde_json::Value,
    default: usize,
    cap: usize,
) -> anyhow::Result<usize> {
    match parse_optional_integral(args, "max_results")? {
        None => Ok(default),
        Some(0) => Err(anyhow::anyhow!("max_results must be between 1 and {cap}")),
        Some(v) if v as usize > cap => {
            Err(anyhow::anyhow!("max_results must be between 1 and {cap}"))
        }
        Some(v) => Ok(v as usize),
    }
}

/// Parse an optional boolean argument with a default.
/// Parse an optional boolean argument; a present non-boolean value is an error.
pub(crate) fn parse_bool(
    args: &serde_json::Value,
    key: &str,
    default: bool,
) -> anyhow::Result<bool> {
    match args.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| anyhow::anyhow!("{key} must be a boolean")),
    }
}

/// Parse an optional string argument; a present non-string value is an error.
pub(crate) fn parse_string<'a>(
    args: &'a serde_json::Value,
    key: &str,
) -> anyhow::Result<Option<&'a str>> {
    match args.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("{key} must be a string")),
    }
}

/// Shared output cap: counts entries (matches/files/rows) and total bytes.
/// `push_entry` enforces both limits and returns `false` once either is hit;
/// `push_context` enforces only the byte budget (context lines are not
/// results). `overflowed` records that the walk stopped early.
#[derive(Debug, Clone)]
pub(crate) struct ResultCap {
    max_entries: usize,
    entries: usize,
    bytes: usize,
    overflowed: bool,
}

impl ResultCap {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            entries: 0,
            bytes: 0,
            overflowed: false,
        }
    }

    /// Accept an entry line if both limits allow it.
    pub(crate) fn push_entry(&mut self, line: &str) -> bool {
        if self.entries >= self.max_entries {
            self.overflowed = true;
            return false;
        }
        if !self.fits_bytes(line.len()) {
            self.overflowed = true;
            return false;
        }
        self.entries += 1;
        self.bytes += line.len() + 1;
        true
    }

    /// Accept a context line (byte budget only).
    pub(crate) fn push_context(&mut self, line: &str) -> bool {
        if !self.fits_bytes(line.len()) {
            self.overflowed = true;
            return false;
        }
        self.bytes += line.len() + 1;
        true
    }

    fn fits_bytes(&self, line_len: usize) -> bool {
        self.bytes + line_len < MAX_OUTPUT_BYTES
    }

    pub(crate) fn entries(&self) -> usize {
        self.entries
    }

    pub(crate) fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub(crate) fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// True once the entry limit is reached (context lines must stop too,
    /// or a `before` context line would appear with no match of its own).
    pub(crate) fn is_full(&self) -> bool {
        self.entries >= self.max_entries
    }

    /// Record that the walk stopped early without a push attempt.
    pub(crate) fn mark_overflowed(&mut self) {
        self.overflowed = true;
    }
}

/// Assemble the final tool output from a header, result lines, and the
/// shared cap/warning conventions: an I/O warning first, then the cap hint
/// (with the live byte budget) when the walk stopped early.
pub(crate) fn assemble_output(
    header: String,
    lines: &[String],
    had_io_error: bool,
    warning: &str,
    cap: &ResultCap,
    hint_noun: &str,
    hint_guidance: &str,
) -> String {
    let mut output = format!("{header}\n");
    output.push_str(&lines.join("\n"));
    if had_io_error {
        output.push_str(&format!("\n\n[{warning}]"));
    }
    if cap.overflowed() {
        output.push_str(&format!(
            "\n\n[Results capped at {} {hint_noun} / {}. {hint_guidance}]",
            cap.max_entries(),
            format_bytes(MAX_OUTPUT_BYTES)
        ));
    }
    output
}
