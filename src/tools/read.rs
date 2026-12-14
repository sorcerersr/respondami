//! Read tool — text file reading with offset/limit and binary detection.
//!
//! Reads files with configurable line offset and limit (max 2000 lines / 50 KB).
//! Detects binary files and returns an error instead of corrupting context.
//! Supports cooperative cancellation via `CancelGuard`.

use super::{CancelGuard, ToolDefinition, ToolHandler, ToolOutput};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

use crate::image::{process_image_bytes, sniff_mime};

/// Maximum lines to return in a single read.
const MAX_LINES: usize = 2000;
/// Maximum bytes to return in a single read.
const MAX_BYTES: usize = 50 * 1024;
/// Hard cap on the file size loaded into memory (review M-6). Files above
/// this are rejected instead of allocated — protects against multi-GB files
/// and special files that never reach EOF (`/dev/zero`). Note: opening a
/// FIFO still blocks until a writer appears; the cap only bounds the read.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub struct ReadTool;

impl std::fmt::Debug for ReadTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReadTool")
    }
}

impl ToolDefinition for ReadTool {
    fn definition(&self) -> (String, String, serde_json::Value) {
        (
            "read".to_string(),
            "Read the contents of a file. Supports text files and images (jpg, png, gif, webp). \
             Images are sent as attachments. For text files, output is truncated to 2000 lines \
             or 50KB (whichever is hit first). To read a specific line or range (e.g. a line you \
             found via grep), pass offset (1-indexed start line) and limit (max lines). \
             Without offset, you get the first 2000 lines / 50KB."
                .to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to read (relative or absolute)"},
                    "offset": {"type": "number", "description": "Line number to start reading from (1-indexed)"},
                    "limit": {"type": "number", "description": "Maximum number of lines to read"}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        )
    }
}

#[async_trait]
impl ToolHandler for ReadTool {
    async fn execute(
        &self,
        args: serde_json::Value,
        cwd: &Path,
        _output_tx: Option<&mpsc::Sender<String>>,
        cancel: &CancelGuard,
    ) -> anyhow::Result<ToolOutput> {
        let path_str = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing required parameter: path"))?;

        if path_str.is_empty() {
            return Err(anyhow::anyhow!("path cannot be empty"));
        }

        let path = if Path::new(&path_str).is_absolute() {
            PathBuf::from(&path_str)
        } else {
            cwd.join(path_str)
        };

        // Parse offset (1-indexed) and limit up front (review M-8) so bad
        // arguments fail before the file is read. Schema says "number", and
        // LLMs frequently emit `5.0` — integral floats are accepted;
        // non-integral values are a hard error.
        let offset = parse_integral(&args, "offset")?;
        let limit = parse_integral(&args, "limit")?;
        // Review L-4/pass-19: `limit: 0` is a model error — reject it instead
        // of returning a confusing empty window.
        if limit == Some(0) {
            return Err(anyhow::anyhow!("limit must be >= 1"));
        }

        // Open + capped read (review M-6, L-3/pass-19): `take` bounds the
        // allocation even when the file reports a bogus size (device files,
        // FIFOs). `File::open` doubles as the existence check — no separate
        // metadata syscall.
        let mut file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(anyhow::anyhow!("File not found: {}", path.display()));
            }
            Err(e) => return Err(anyhow::anyhow!("Failed to open file: {e}")),
        };
        if cancel.is_cancelled() {
            return Err(anyhow::anyhow!("Operation cancelled"));
        }
        let mut bytes = Vec::new();
        use tokio::io::AsyncReadExt;
        let read_result = (&mut file)
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await;
        read_result.map_err(|e| anyhow::anyhow!("Failed to read file: {e}"))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            // Report the true size when the filesystem knows it (review
            // M-1/pass-19) — the capped read length is always
            // MAX_FILE_BYTES + 1 and would be a fabricated number.
            let true_size = file.metadata().await.ok().map(|m| m.len());
            let size_desc = match true_size {
                Some(n) if n > 0 => format!("{n} bytes"),
                _ => "size unknown (special file)".to_string(),
            };
            return Err(anyhow::anyhow!(
                "File too large to read ({size_desc}; limit {} MB). Use bash for huge files.",
                MAX_FILE_BYTES / (1024 * 1024)
            ));
        }
        if cancel.is_cancelled() {
            return Err(anyhow::anyhow!("Operation cancelled"));
        }

        // Image detection: sniff the magic bytes. If it's a supported image,
        // normalize it and return it as an attachment. The text path below is
        // never reached for images.
        if sniff_mime(&bytes).is_ok() {
            // The bytes are already in memory (review L-7) — no re-read.
            return match process_image_bytes(&bytes) {
                Ok(img) => Ok(ToolOutput {
                    content: format!(
                        "Image: {path_str} ({}x{}, {})",
                        img.width, img.height, img.mime_type
                    ),
                    images: vec![img],
                }),
                Err(crate::image::ImageError::Unsupported) => Ok(ToolOutput::text(format!(
                    "Unsupported image format: {path_str}"
                ))),
                Err(crate::image::ImageError::TooLarge) => Ok(ToolOutput::text(format!(
                    "Image too large after encoding: {path_str}"
                ))),
                Err(e) => Err(anyhow::anyhow!("Failed to process image: {e}")),
            };
        }

        // Check if binary (null bytes in first 512 bytes)
        let is_binary = bytes.iter().take(512).any(|&b| b == 0);
        if is_binary {
            return Ok(ToolOutput::text(format!(
                "Binary file ({} bytes). Cannot display contents.",
                bytes.len()
            )));
        }

        let content = String::from_utf8_lossy(&bytes).to_string();
        let all_lines: Vec<&str> = content.lines().collect();
        let total_lines = all_lines.len();

        // Convert 1-indexed offset to 0-indexed start
        let start = if let Some(o) = offset {
            let o = o as usize;
            if o == 0 || o > total_lines {
                return Err(anyhow::anyhow!(
                    "Offset {o} is beyond end of file ({total_lines} lines total)"
                ));
            }
            o - 1
        } else {
            0
        };

        // Determine effective limit
        let effective_limit = limit.map_or(MAX_LINES, |v| v as usize);

        // Dual truncation: select lines while tracking both line count and byte count.
        // Never returns partial lines.
        let mut output_lines: Vec<String> = Vec::new();
        let mut output_bytes: usize = 0;
        let mut truncated_by: Option<&str> = None;
        let mut lines_selected: usize = 0;

        for line in all_lines.iter().skip(start) {
            if lines_selected >= effective_limit {
                truncated_by = Some("lines");
                break;
            }
            // Cost of this line: the line text + newline separator (except first line)
            let line_cost = line.len() + usize::from(!output_lines.is_empty());
            if output_bytes + line_cost > MAX_BYTES {
                truncated_by = Some("bytes");
                break;
            }
            output_lines.push(line.to_string());
            output_bytes += line_cost;
            lines_selected += 1;
        }

        // Check if first line alone exceeds byte limit
        if output_lines.is_empty() && start < total_lines {
            let first_line = all_lines[start];
            if first_line.len() > MAX_BYTES {
                let first_line_size = format_bytes(first_line.len());
                return Ok(ToolOutput::text(format!(
                    "[Line {} is {}, exceeds {} limit. Use bash: sed -n '{}p' {} | head -c {}]",
                    start + 1,
                    first_line_size,
                    format_bytes(MAX_BYTES),
                    start + 1,
                    path_str,
                    MAX_BYTES,
                )));
            }
        }

        // Trim trailing empty lines
        while matches!(output_lines.last(), Some(l) if l.is_empty()) {
            output_lines.pop();
        }

        // Build output
        let end = start + lines_selected;
        let content_text = output_lines.join("\n");

        let mut output = String::new();

        // Header
        if offset.is_some() || limit.is_some() {
            output.push_str(&format!(
                "Showing lines {}-{} of {}:\n",
                start + 1,
                end,
                total_lines,
            ));
        } else {
            output.push_str(&format!("{total_lines} lines:\n"));
        }
        output.push_str(&content_text);

        // Continuation hint
        let remaining = total_lines - end;
        if remaining > 0 {
            let next_offset = end + 1;
            if truncated_by == Some("lines") {
                output.push_str(&format!(
                    "\n\n[Showing lines {}-{} of {} ({} line limit). {}]",
                    start + 1,
                    end,
                    total_lines,
                    effective_limit,
                    continuation_hint(next_offset),
                ));
            } else if truncated_by == Some("bytes") {
                output.push_str(&format!(
                    "\n\n[Showing lines {}-{} of {} ({} limit). {}]",
                    start + 1,
                    end,
                    total_lines,
                    format_bytes(MAX_BYTES),
                    continuation_hint(next_offset),
                ));
            } else {
                output.push_str(&format!(
                    "\n\n[{remaining} more lines in file. {}]",
                    continuation_hint(next_offset),
                ));
            }
        }

        Ok(ToolOutput::text(output))
    }
}

/// Parse an optional integral argument. Accepts JSON integers and integral
/// floats (`5.0` — schema says "number", LLMs emit floats); non-integral
/// values are a hard error with feedback (review M-8).
fn parse_integral(args: &serde_json::Value, key: &str) -> anyhow::Result<Option<u64>> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    if let Some(n) = v.as_u64() {
        return Ok(Some(n));
    }
    if let Some(f) = v.as_f64()
        && f.fract() == 0.0
        && f >= 0.0
        // Reject floats beyond 2^53 (review L-1/pass-22): above that the
        // mantissa cannot represent every integer, so `f as u64` would
        // silently saturate or round.
        && f <= (1u64 << 53) as f64
    {
        return Ok(Some(f as u64));
    }
    Err(anyhow::anyhow!(
        "{key} must be a non-negative integer, got {v}"
    ))
}

/// Shared truncation-hint suffix: offers random access (jump to a specific
/// line) as well as sequential continuation, so the model can recover by
/// jumping to a grep-found line, not just by continuing from the head.
fn continuation_hint(next_offset: usize) -> String {
    format!("Pass offset=<line> to jump to a specific line, or offset={next_offset} to continue.")
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
