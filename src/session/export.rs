//! Session export — render live session entries as Markdown.
//!
//! A pure renderer over [`SessionEntry`] slices: no `App`, no I/O, so the
//! Markdown generation is unit-testable. The dialog shell in
//! `key_handler::export_dialog` snapshots the store once and writes the
//! rendered string to `.respondami/exports/`.
//!
//! Rust guideline compliant 2026-02-21

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use crate::agent::token_estimation::TokenEstimator;
use crate::session::{AgentMessage, ContentBlock, RequestTokenUsage, SessionEntry};

/// Which parts of the transcript are expanded in the export.
///
/// Both default to `false` (collapsed), mirroring the TUI's collapsed
/// thinking and tool cards.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExportOptions {
    /// Show the full reasoning text instead of a `Thinking...` count line.
    pub expand_thinking: bool,
    /// Show full tool results plus arguments JSON instead of the last-10 tail.
    pub expand_tool_results: bool,
}

/// Maximum result lines shown in collapsed tool mode (the TUI's
/// `MAX_CONTENT_LINES`).
const MAX_COLLAPSED_LINES: usize = 10;

/// Propose a filename from a session header entry.
///
/// Uses the session start date plus the first 8 characters of the session
/// id, e.g. `2026-01-01-a1b2c3d4.md`. Returns `None` when the entry is not
/// a session header or its timestamp is not RFC 3339.
#[must_use]
pub fn proposed_filename(header: &SessionEntry) -> Option<String> {
    let SessionEntry::Session { id, timestamp, .. } = header else {
        return None;
    };
    let parsed = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some(format!("{}-{}.md", parsed.format("%Y-%m-%d"), first8(id)))
}

/// Resolve a free filename inside `dir`.
///
/// Appends `-1`, `-2`, … before the extension until a free name is found.
/// A name counts as taken when `symlink_metadata` succeeds, so dangling
/// symlinks are skipped too. Existence is checked at call time, so a file
/// created while the dialog was open still gets a suffix.
#[must_use]
pub(crate) fn unique_export_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if std::fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| filename.to_string());
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()));
    let mut n = 1;
    loop {
        let name = match &extension {
            Some(ext) => format!("{stem}-{n}{ext}"),
            None => format!("{stem}-{n}"),
        };
        let candidate = dir.join(&name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        n += 1;
    }
}

/// The export directory for a project: `<cwd>/.respondami/exports/`.
#[must_use]
pub(crate) fn export_dir(cwd: &Path) -> PathBuf {
    cwd.join(".respondami").join("exports")
}

/// Validate a user-edited filename. Returns the trimmed name on success.
///
/// The `String` error is a user-facing message shown inline in the dialog,
/// so this validator deliberately returns it instead of an app error type.
///
/// # Errors
///
/// - Empty name (after trimming).
/// - Contains a path separator (`/` or `\`).
/// - Is `.` or `..`.
/// - Has no stem before the extension (e.g. `.md`).
pub(crate) fn validate_export_filename(filename: &str) -> Result<String, String> {
    let trimmed = filename.trim();
    if trimmed.is_empty() {
        return Err("Filename must not be empty.".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err("Filename must not contain path separators.".to_string());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Filename must not be `.` or `..`.".to_string());
    }
    let stem = trimmed.strip_suffix(".md").unwrap_or(trimmed);
    if stem.is_empty() {
        return Err("Filename must have a name before the extension.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Render the session as Markdown.
///
/// Main-conversation entries only: subagent-tagged, `reprompt`, `Display`,
/// `Custom`, `System`, and `ModelChange` entries are excluded (a finished
/// subagent appears only via its `agent` tool result); compaction entries
/// become a one-liner. Assistant content blocks render in stored order and
/// each tool call is paired with its result by `tool_call_id`.
#[must_use]
pub fn render_export(
    entries: &[SessionEntry],
    options: &ExportOptions,
    cumulative: &RequestTokenUsage,
    est: &TokenEstimator,
    exported_at: DateTime<Utc>,
) -> String {
    let mut out = String::new();
    render_header(&mut out, entries, cumulative, exported_at);

    // First pass: index tool results by tool_call_id.
    let mut results: HashMap<&str, &AgentMessage> = HashMap::new();
    for entry in entries {
        if let SessionEntry::Message {
            message: AgentMessage::Tool { tool_call_id, .. },
            ..
        } = entry
        {
            results
                .entry(tool_call_id.as_str())
                .or_insert(entry_message(entry));
        }
    }

    for entry in entries {
        // Subagent transcripts are not part of the main conversation.
        if entry.subagent_id().is_some() {
            continue;
        }
        match entry {
            SessionEntry::Message {
                message: AgentMessage::User { content, reprompt },
                ..
            } => {
                if *reprompt {
                    continue;
                }
                push_section(&mut out, "## User");
                out.push_str(content);
                out.push_str("\n\n");
            }
            SessionEntry::Message {
                message: AgentMessage::Assistant { content, .. },
                ..
            } => {
                push_section(&mut out, "## Assistant");
                for block in content {
                    render_block(&mut out, block, options, &results, est);
                }
            }
            SessionEntry::Compaction {
                messages_removed,
                tokens_saved,
                ..
            } => {
                out.push_str(&format!(
                    "▸ Compacted {messages_removed} messages (saved {tokens_saved} tokens)\n\n"
                ));
            }
            // Header, model changes, display-only, custom, system, and
            // tool-result entries (rendered via pairing) are not sections.
            _ => {}
        }
    }
    out
}

fn entry_message(entry: &SessionEntry) -> &AgentMessage {
    let SessionEntry::Message { message, .. } = entry else {
        unreachable!("called only on Message entries")
    };
    message
}

fn render_header(
    out: &mut String,
    entries: &[SessionEntry],
    cumulative: &RequestTokenUsage,
    exported_at: DateTime<Utc>,
) {
    let Some(header) = entries.iter().find_map(|entry| match entry {
        SessionEntry::Session {
            id,
            timestamp,
            cwd,
            model,
            ..
        } => Some((
            id.as_str(),
            timestamp.as_str(),
            cwd.as_str(),
            model.as_str(),
        )),
        _ => None,
    }) else {
        out.push_str("# Session export\n\n");
        out.push_str(&format!("- Input tokens: {}\n", cumulative.input_tokens));
        out.push_str(&format!("- Output tokens: {}\n", cumulative.output_tokens));
        out.push('\n');
        return;
    };
    let (id, timestamp, cwd, header_model) = header;
    let model = entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            SessionEntry::ModelChange { model, .. } => Some(model.as_str()),
            _ => None,
        })
        .unwrap_or(header_model);

    out.push_str(&format!("# Session — {}\n\n", first8(id)));
    out.push_str(&format!("- Session: {id}\n"));
    out.push_str(&format!("- Model: {model}\n"));
    out.push_str(&format!("- Working directory: {cwd}\n"));
    out.push_str(&format!("- Started: {timestamp}\n"));
    out.push_str(&format!(
        "- Exported: {}\n",
        exported_at.format("%Y-%m-%dT%H:%M:%SZ")
    ));
    if let Some(duration) = session_duration(entries, timestamp) {
        out.push_str(&format!("- Duration: {}\n", format_duration(duration)));
    }
    out.push_str(&format!("- Input tokens: {}\n", cumulative.input_tokens));
    out.push_str(&format!("- Output tokens: {}\n", cumulative.output_tokens));
    out.push('\n');
}

/// Duration from the session header timestamp to the latest message
/// timestamp. `None` when either timestamp is not RFC 3339.
fn session_duration(entries: &[SessionEntry], header_timestamp: &str) -> Option<chrono::Duration> {
    let start = DateTime::parse_from_rfc3339(header_timestamp).ok()?;
    let latest = entries
        .iter()
        .filter(|entry| entry.subagent_id().is_none())
        .filter_map(|entry| match entry {
            SessionEntry::Message { timestamp, .. } => DateTime::parse_from_rfc3339(timestamp).ok(),
            _ => None,
        })
        .max()?;
    Some(latest - start)
}

fn format_duration(duration: chrono::Duration) -> String {
    const SECONDS_PER_MINUTE: i64 = 60;
    const SECONDS_PER_HOUR: i64 = 60 * SECONDS_PER_MINUTE;
    const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;
    let total_seconds = duration.num_seconds().max(0);
    let (days, hours, minutes, seconds) = (
        total_seconds / SECONDS_PER_DAY,
        (total_seconds % SECONDS_PER_DAY) / SECONDS_PER_HOUR,
        (total_seconds % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE,
        total_seconds % SECONDS_PER_MINUTE,
    );
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

fn render_block(
    out: &mut String,
    block: &ContentBlock,
    options: &ExportOptions,
    results: &HashMap<&str, &AgentMessage>,
    est: &TokenEstimator,
) {
    match block {
        ContentBlock::Text { text } => {
            out.push_str(text);
            out.push_str("\n\n");
        }
        ContentBlock::Thinking { thinking } => {
            render_thinking(out, thinking, options.expand_thinking, est);
        }
        ContentBlock::ToolCall { tool_call } => {
            let result = results.get(tool_call.id.as_str()).copied();
            render_tool_call(out, tool_call, result, options.expand_tool_results);
        }
    }
}

fn render_thinking(out: &mut String, thinking: &str, expanded: bool, est: &TokenEstimator) {
    let token_count = est.estimate_tokens(thinking);
    if !expanded || thinking.is_empty() {
        out.push_str(&format!("*Thinking... ({token_count} tokens)*\n\n"));
        return;
    }
    out.push_str(&format!("### Thinking ({token_count} tokens)\n\n"));
    for line in thinking.lines() {
        if line.is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str(&format!("> {line}\n"));
        }
    }
    out.push('\n');
}

fn render_tool_call(
    out: &mut String,
    tool_call: &crate::session::ToolCall,
    result: Option<&AgentMessage>,
    expanded: bool,
) {
    let target = tool_target(&tool_call.name, &tool_call.arguments);
    match &target {
        Some(target) => out.push_str(&format!("#### {}: {target}\n\n", tool_call.name)),
        None => out.push_str(&format!("#### {}\n\n", tool_call.name)),
    }

    let Some(AgentMessage::Tool {
        tool_arguments,
        result,
        images,
        has_error,
        cancelled,
        ..
    }) = result
    else {
        out.push_str("*(no result recorded)*\n\n");
        return;
    };

    if *has_error {
        out.push_str("*⚠ error*\n\n");
    }
    if *cancelled {
        out.push_str("*⚠ cancelled*\n\n");
    }
    if expanded {
        out.push_str("**Arguments:**\n\n");
        let json = serde_json::to_string_pretty(tool_arguments).unwrap_or_default();
        push_fenced_block(out, &json, "json");
    }
    let body = if expanded {
        result.clone()
    } else {
        let lines: Vec<&str> = result.lines().collect();
        if lines.len() > MAX_COLLAPSED_LINES {
            let above = lines.len() - MAX_COLLAPSED_LINES;
            let tail = lines[lines.len() - MAX_COLLAPSED_LINES..].join("\n");
            format!("… ({above} lines above)\n{tail}")
        } else {
            result.clone()
        }
    };
    push_fenced_block(out, &body, "");
    if !images.is_empty() {
        out.push_str("*(image omitted)*\n\n");
    }
}

/// Push a body as a fenced code block (with `language` as the fence tag),
/// falling back to a 4-space indented block when the body itself contains
/// a fence.
fn push_fenced_block(out: &mut String, body: &str, language: &str) {
    if body.contains("```") {
        for line in body.lines() {
            if line.is_empty() {
                out.push('\n');
            } else {
                out.push_str(&format!("    {line}\n"));
            }
        }
        out.push('\n');
    } else {
        out.push_str(&format!("```{language}\n"));
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("```\n\n");
    }
}

/// Human-readable target for a tool call header, mirroring the TUI's
/// `extract_pending_target` rules: `bash` → command, `read`/`write`/
/// `edit` → path, `grep`/`find` → pattern, `ls` → path.
fn tool_target(name: &str, arguments: &serde_json::Value) -> Option<String> {
    let key = match name {
        "bash" => "command",
        "read" | "write" | "edit" => "path",
        "grep" | "find" => "pattern",
        "ls" => "path",
        _ => return None,
    };
    arguments
        .get(key)
        .and_then(|value| value.as_str())
        .and_then(|value| value.split('\n').next())
        .filter(|line| !line.is_empty())
        .map(str::to_string)
}

fn first8(value: &str) -> &str {
    value.get(..8).unwrap_or(value)
}

fn push_section(out: &mut String, heading: &str) {
    out.push_str(heading);
    out.push_str("\n\n");
}
