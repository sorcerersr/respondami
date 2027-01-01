//! Read tool call rendering.
//!
//! Parses read tool call results into structured data: path, offset, limit,
//! total lines, and content. Implements `ToolCallRender` for chat display.

use super::ToolCallRender;
use super::highlight::styled_lines;
use crate::tui::theme::Theme;
use ratatui::text::Line;

/// The header range suffix for a `read` call, from its parsed offset/limit.
///
/// Returns ` :100-149` when both are set, ` :100+` for an offset-only read,
/// and ` :1-50` for a limit-only read. `None` when neither is present — a
/// whole-file read needs no annotation. A zero `limit` counts as absent.
///
/// Crate-private: the table is covered by `read_tests.rs` (a doc example would
/// not compile against a `pub(crate)` item).
#[must_use]
pub(crate) fn read_range_meta(offset: Option<u64>, limit: Option<u64>) -> Option<String> {
    let limit = limit.filter(|l| *l > 0);
    match (offset, limit) {
        (Some(offset), Some(limit)) => Some(format!(
            " :{}-{}",
            offset,
            offset.saturating_add(limit).saturating_sub(1)
        )),
        (Some(offset), None) => Some(format!(" :{offset}+")),
        (None, Some(limit)) => Some(format!(" :1-{limit}")),
        (None, None) => None,
    }
}

/// The same range suffix, read straight from raw tool args.
///
/// The pending card has no parsed [`ReadToolCall`] yet — only the streaming
/// `tool_args` object — so it goes through this wrapper instead of
/// duplicating the formatting.
#[must_use]
pub(crate) fn read_range_from_args(args: &serde_json::Value) -> Option<String> {
    read_range_meta(
        args.get("offset").and_then(serde_json::Value::as_u64),
        args.get("limit").and_then(serde_json::Value::as_u64),
    )
}

/// The range suffix for the lines the tool *actually* returned.
///
/// `read` caps at 2000 lines and 50 KB and stops at EOF, so the requested
/// `offset`/`limit` can describe more lines than the tool served. The result's
/// own header (`Showing lines 100-149 of 400:`) is authoritative; this renders
/// that. Returns `None` for any other first line, so the caller can fall back
/// to the requested range.
#[must_use]
pub(crate) fn read_observed_range(result: &str) -> Option<String> {
    let first = result.lines().next()?;
    let rest = first.strip_prefix("Showing lines ")?.strip_suffix(':')?;
    let range = rest.split_whitespace().next()?;
    let (start, end) = range.split_once('-')?;
    Some(format!(" :{}-{}", start.trim(), end.trim()))
}

/// Parsed data for a `read` tool call.
#[derive(Debug, Clone)]
pub struct ReadToolCall {
    pub path: String,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub total_lines: Option<u32>,
    pub content: String,
    pub has_error: bool,
    /// User-initiated cancellation (Esc) — header shows `⚠ cancelled`.
    pub cancelled: bool,
    pub expanded: bool,
}

impl ReadToolCall {
    /// Parse tool args and result to extract structured data.
    #[must_use]
    pub fn from_args(
        result: &str,
        has_error: bool,
        cancelled: bool,
        tool_args: Option<&serde_json::Value>,
        expanded: bool,
    ) -> Self {
        if has_error {
            // Keep the range on the error path: *which* lines failed is exactly
            // what the reader needs to know.
            return Self {
                path: tool_args
                    .and_then(|a| a.get("path").and_then(|v| v.as_str()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_string(),
                offset: tool_args.and_then(|a| a.get("offset").and_then(serde_json::Value::as_u64)),
                limit: tool_args.and_then(|a| a.get("limit").and_then(serde_json::Value::as_u64)),
                total_lines: None,
                content: result.to_string(),
                has_error: true,
                cancelled,
                expanded,
            };
        }

        let path = tool_args
            .and_then(|a| a.get("path").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_string();
        let offset = tool_args.and_then(|a| a.get("offset").and_then(serde_json::Value::as_u64));
        let limit = tool_args.and_then(|a| a.get("limit").and_then(serde_json::Value::as_u64));

        let total_lines = if let Some(first_line) = result.lines().next() {
            if let Some(stripped) = first_line.strip_prefix("Showing lines ") {
                if let Some(rest) = stripped.strip_suffix(':') {
                    let parts: Vec<&str> = rest.split_whitespace().collect();
                    if parts.len() >= 3 {
                        parts[2].parse().ok()
                    } else {
                        None
                    }
                } else if let Some(stripped) = first_line.strip_prefix("Showing first ") {
                    if let Some(rest) = stripped.strip_suffix(':') {
                        let parts: Vec<&str> = rest.split_whitespace().collect();
                        if parts.len() >= 3 {
                            parts[2].parse().ok()
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else if let Some(total) = first_line.strip_suffix(" lines:") {
                    total.parse().ok()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        Self {
            path,
            offset,
            limit,
            total_lines,
            content: result.to_string(),
            has_error: false,
            cancelled,
            expanded,
        }
    }
}

impl ToolCallRender for ReadToolCall {
    fn content_lines(&self) -> Vec<String> {
        if self.has_error {
            return self
                .content
                .lines()
                .map(std::string::ToString::to_string)
                .collect();
        }
        body_lines(&self.content)
    }

    fn content_lines_styled(&self, theme: &Theme) -> Option<Vec<Line<'static>>> {
        if self.has_error {
            return None;
        }
        styled_lines(&self.path, body_lines(&self.content), theme)
    }

    fn is_expanded(&self) -> bool {
        self.expanded
    }
}

/// The body lines of a successful `read` result, with the `Showing lines …`
/// header stripped. Shared by `content_lines` and `content_lines_styled` so
/// highlighting never sees the header.
fn body_lines(content: &str) -> Vec<String> {
    content
        .lines()
        .skip_while(|l| {
            l.starts_with("Showing lines ")
                || l.starts_with("Showing first ")
                || l.ends_with(" lines:")
        })
        .map(std::string::ToString::to_string)
        .collect()
}
