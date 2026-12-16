//! SSE (Server-Sent Events) stream parsing.
//!
//! Handles buffer management, line splitting, JSON deserialization,
//! and chunk dispatch for OpenAI-compatible SSE streams.
//! Supports cooperative cancellation via a `watch` channel.

use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio::sync::watch;

use super::{ChatChunk, ProviderError, ToolCallDelta, is_context_overflow};
use crate::session::Usage;
use crate::sse_debug;

// ---------------------------------------------------------------------------
// SSE parsing structs
// ---------------------------------------------------------------------------

/// Ring buffer that keeps the last N raw SSE data lines for diagnostics.
struct RawLineBuffer {
    lines: Vec<String>,
    max_lines: usize,
}

impl RawLineBuffer {
    fn new(max_lines: usize) -> Self {
        Self {
            lines: Vec::with_capacity(max_lines),
            max_lines,
        }
    }

    fn push(&mut self, line: String) {
        if self.lines.len() >= self.max_lines {
            self.lines.remove(0);
        }
        self.lines.push(line);
    }
}

#[derive(serde::Deserialize, Debug)]
pub(super) struct SseChunk {
    #[serde(default)]
    pub(super) choices: Vec<SseChoice>,
    #[serde(default)]
    pub(super) usage: Option<SseUsage>,
}

#[derive(serde::Deserialize, Debug)]
pub(super) struct SseChoice {
    #[serde(default)]
    pub(super) delta: Option<SseDelta>,
    #[serde(default)]
    pub(super) finish_reason: Option<String>,
}

#[derive(serde::Deserialize, Debug)]
pub(super) struct SseDelta {
    #[serde(default)]
    pub(super) content: Option<String>,
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    #[serde(default)]
    pub(super) reasoning: Option<String>,
    #[serde(default)]
    pub(super) reasoning_text: Option<String>,
    #[serde(default)]
    pub(super) tool_calls:
        Option<Vec<async_openai::types::chat::ChatCompletionMessageToolCallChunk>>,
}

#[derive(serde::Deserialize, Debug)]
pub(super) struct SseUsage {
    #[serde(default)]
    pub(super) prompt_tokens: u32,
    #[serde(default)]
    pub(super) completion_tokens: u32,
    #[serde(default)]
    pub(super) total_tokens: u32,
}

// ---------------------------------------------------------------------------
// Parse state tracking
// ---------------------------------------------------------------------------

pub(crate) struct ParseState {
    pub(crate) chunks_received: usize,
    pub(crate) reasoning_received: bool,
    pub(crate) finish_reason_received: bool,
    /// Whether the stream is currently inside a thinking phase. Unlike
    /// `reasoning_received` (one-shot, for diagnostics), this tracks phase
    /// transitions so interleaved reasoning→text→reasoning emits a fresh
    /// `Thinking(true)` per phase and the persisted blocks match the display.
    in_thinking: bool,
    first_parse_error: Option<String>,
}

impl ParseState {
    pub(crate) fn new() -> Self {
        Self {
            chunks_received: 0,
            reasoning_received: false,
            finish_reason_received: false,
            in_thinking: false,
            first_parse_error: None,
        }
    }
}

/// Process a parsed SSE chunk: dispatch reasoning, content, tool-calls, and usage.
///
/// Updates `chunks_received`, `reasoning_received`, and `finish_reason_received`
/// through the mutable `state` reference.
///
/// Returns `false` when the chunk channel is closed (the consumer dropped its
/// receiver — e.g. a mid-stream thinking cutoff). The caller must stop reading
/// the HTTP stream in that case: dropping the response body is what signals
/// the server to cancel generation.
pub(crate) async fn process_sse_chunk(
    sse: SseChunk,
    tx: &mpsc::Sender<ChatChunk>,
    state: &mut ParseState,
) -> bool {
    for choice in sse.choices {
        if choice.finish_reason.is_some() {
            state.finish_reason_received = true;
        }

        if let Some(delta) = choice.delta {
            // Thinking / reasoning
            // Use only the FIRST non-empty reasoning field to avoid
            // duplication if the server populates multiple fields
            // (some misconfigured servers send the same content in
            // reasoning_content, reasoning, and reasoning_text).
            let reasoning_text = delta
                .reasoning_content
                .as_ref()
                .filter(|s| !s.is_empty())
                .or(delta.reasoning.as_ref().filter(|s| !s.is_empty()))
                .or(delta.reasoning_text.as_ref().filter(|s| !s.is_empty()));

            if let Some(text) = reasoning_text {
                if !state.in_thinking {
                    if tx.send(ChatChunk::Thinking(true)).await.is_err() {
                        return false;
                    }
                    state.in_thinking = true;
                }
                state.reasoning_received = true;
                if tx.send(ChatChunk::Reasoning(text.clone())).await.is_err() {
                    return false;
                }
            }

            // Content
            if let Some(ref text) = delta.content {
                // A text delta closes the open thinking phase (if any) so the
                // next reasoning delta starts a fresh Thinking block.
                if state.in_thinking {
                    if tx.send(ChatChunk::Thinking(false)).await.is_err() {
                        return false;
                    }
                    state.in_thinking = false;
                }
                // Empty content deltas (e.g. qwen4's leading empty text block)
                // must not create empty messages downstream — mirror the
                // reasoning filter above.
                if !text.is_empty() {
                    if tx.send(ChatChunk::Content(text.clone())).await.is_err() {
                        return false;
                    }
                    state.chunks_received += 1;
                }
            }

            // Tool calls
            if let Some(ref tool_calls) = delta.tool_calls {
                for tc in tool_calls {
                    let tool_delta = ToolCallDelta {
                        index: tc.index,
                        id: tc.id.clone(),
                        name: tc.function.as_ref().and_then(|f| f.name.clone()),
                        arguments: tc.function.as_ref().and_then(|f| f.arguments.clone()),
                    };
                    if tx.send(ChatChunk::ToolCall(tool_delta)).await.is_err() {
                        return false;
                    }
                    state.chunks_received += 1;
                }
            }
        }
    }

    // Usage
    if let Some(usage) = sse.usage
        && tx
            .send(ChatChunk::Usage(Usage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                total_tokens: usage.total_tokens,
            }))
            .await
            .is_err()
    {
        return false;
    }
    true
}

/// Record a parse error, capturing only the first one for diagnostics.
fn record_parse_error(state: &mut ParseState, data: &str, label: &str) {
    let preview = data.chars().take(200).collect::<String>();
    tracing::warn!(
        error = %label,
        preview = %preview,
        "SSE data line parse failed"
    );
    if state.first_parse_error.is_none() {
        state.first_parse_error = Some(format!(
            "{} (data: {}...)",
            label,
            preview.chars().take(80).collect::<String>()
        ));
    }
}

/// Extract the payload of an SSE `data:` line, or `None` when the line is not
/// a data line. L-14: the space after `data:` is optional per the SSE spec;
/// a trailing `\r` (\r\n line endings) is trimmed before matching.
#[must_use]
pub(super) fn sse_data_line(line: &str) -> Option<&str> {
    let line = line.trim_end_matches('\r');
    let data = line.strip_prefix("data:")?;
    Some(data.strip_prefix(' ').unwrap_or(data))
}

/// M-9: detect a context-overflow error carried in an SSE `data:` line.
///
/// Providers send error JSON instead of chat chunks in two shapes: the
/// top-level `{"message":…}` and the OpenAI-standard nested
/// `{"error":{"message":…}}`. Only context overflow is special-cased (it
/// routes to compaction instead of burning the retry budget); other errors
/// fall through to normal chunk parsing as before.
#[must_use]
pub(super) fn in_band_error(data: &str) -> Option<ProviderError> {
    let error_obj = serde_json::from_str::<serde_json::Value>(data).ok()?;
    // H-1 (review pass 5): gate on the presence of an error `message` field
    // (top-level or nested) FIRST. Normal streaming chunks have neither, so
    // the substring fallback in `is_context_overflow` can never misclassify a
    // chunk whose content merely mentions "context window" or "too long".
    let message = error_obj
        .get("message")
        .and_then(|v| v.as_str())
        .or_else(|| {
            error_obj
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|v| v.as_str())
        });
    let message = message?;
    // M-1 (review pass 4): the FULL data line goes to `is_context_overflow` —
    // its structured `error.type` check parses the body itself.
    is_context_overflow(0, data).then(|| ProviderError::ContextOverflow {
        detail: message.to_string(),
    })
}

/// M-2 (review pass 6): extract the message of ANY in-band error shape
/// (top-level `message` or nested `error.message`), overflow or not.
///
/// Without this, a non-overflow error line (e.g. `{"error":{"message":"bad
/// api key"}}`) falls through to `SseChunk` parsing, succeeds with all
/// fields defaulted, and surfaces as a misleading empty response. Callers
/// turn the message into a real error; retry semantics are unchanged (the
/// empty-response path was retryable too).
#[must_use]
pub(super) fn in_band_error_message(data: &str) -> Option<String> {
    let error_obj = serde_json::from_str::<serde_json::Value>(data).ok()?;
    error_obj
        .get("message")
        .and_then(|v| v.as_str())
        .or_else(|| {
            error_obj
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|v| v.as_str())
        })
        .map(ToString::to_string)
}

// ---------------------------------------------------------------------------
// SSE stream parser
// ---------------------------------------------------------------------------

/// Parse an SSE byte stream and dispatch chunks via the given sender.
///
/// Handles buffer management, line splitting, JSON deserialization,
/// and reasoning/content/tool-call/usage extraction.
///
/// `cancel_rx` — cooperative cancellation channel. When it becomes `true`,
/// the stream is aborted immediately. Returns `Ok(())` on normal completion
/// or on cancellation (the caller can check `cancel_rx` to distinguish).
///
/// `turn_capture` — optional turn-scoped capture. When present, raw response bytes
/// are written to the turn log file. The request portion is written upstream
/// by `stream_chat_inner`.
pub(super) async fn parse_sse_stream(
    response: reqwest::Response,
    tx: mpsc::Sender<ChatChunk>,
    cancel_rx: watch::Receiver<bool>,
    turn_capture: Option<&sse_debug::TurnCaptureRef>,
) -> Result<(), ProviderError> {
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    // Bytes of a multibyte UTF-8 character split across chunk boundaries.
    // `from_utf8_lossy` per chunk would replace the split character with U+FFFD.
    let mut pending: Vec<u8> = Vec::new();
    let mut state = ParseState::new();
    // 20 raw lines kept for diagnostics: enough context to diagnose a
    // malformed stream tail (failures cluster at the end) without unbounded
    // memory.
    let mut raw_buffer = RawLineBuffer::new(20);

    // Write response header before any SSE bytes
    if let Some(capture) = turn_capture {
        capture.write_response_header();
    }

    loop {
        // Check for cancellation before reading the next chunk.
        // This ensures we don't read more data than needed.
        if *cancel_rx.borrow() {
            return Ok(());
        }

        let chunk_result = tokio::select! {
            chunk = stream.next() => chunk,
            () = cancel_rx_changed(&cancel_rx) => {
                // Cancel was triggered while waiting for data
                return Ok(());
            }
        };

        let chunk = match chunk_result {
            Some(Ok(chunk)) => {
                // Write raw bytes to capture file before any parsing
                if let Some(capture) = turn_capture {
                    capture.write_response(&chunk);
                }
                chunk
            }
            Some(Err(e)) => {
                return Err(ProviderError::Network(std::io::Error::other(e)));
            }
            None => {
                // Stream ended normally
                break;
            }
        };

        append_utf8_safe(&mut pending, &mut buffer, &chunk);

        while let Some(newline_pos) = buffer.find('\n') {
            // Check cancellation between lines
            if *cancel_rx.borrow() {
                return Ok(());
            }

            let line = buffer[..newline_pos].to_string();
            buffer = buffer[newline_pos + 1..].to_string();

            // L-14: tolerate \r\n line endings and the spec-optional space
            // after `data:` (see `sse_data_line`).
            let line = line.trim_start();
            if line.is_empty() {
                continue;
            }

            if let Some(data) = sse_data_line(line) {
                raw_buffer.push(data.to_string());
                if data == "[DONE]" {
                    // Don't return — some servers (llama.cpp) send usage after [DONE].
                    // Continue processing remaining events until the stream closes.
                    continue;
                }

                // M-9: check for a context-overflow error in the SSE data line.
                // Some providers send error JSON instead of chat chunks — in the
                // top-level `{"message":…}` shape or the OpenAI-standard nested
                // `{"error":{"message":…}}` shape.
                if let Some(err) = in_band_error(data) {
                    return Err(err);
                }
                // M-2 (review pass 6): a non-overflow in-band error must not
                // fall through to SseChunk parsing (it would succeed with all
                // fields defaulted and surface as a misleading empty response).
                if let Some(msg) = in_band_error_message(data) {
                    return Err(ProviderError::Network(std::io::Error::other(msg)));
                }

                match serde_json::from_str::<SseChunk>(data) {
                    Ok(sse) => {
                        if !process_sse_chunk(sse, &tx, &mut state).await {
                            // Consumer dropped the channel (mid-stream cutoff):
                            // stop reading so the HTTP body drops and the
                            // server cancels generation.
                            return Ok(());
                        }
                    }
                    Err(e) => record_parse_error(&mut state, data, &e.to_string()),
                }
            }
        }
    }

    // Flush any trailing partial UTF-8 bytes (lossy — the stream is over).
    if !pending.is_empty() {
        buffer.push_str(&String::from_utf8_lossy(&pending));
        pending.clear();
    }

    // Process any remaining data in the buffer (last line without trailing newline).
    // Some servers don't terminate the final SSE event with \n.
    // Process ALL data types (content, tool calls, reasoning, usage) — not just usage.
    let remaining = buffer.trim();
    if let Some(data) = sse_data_line(remaining)
        && data != "[DONE]"
    {
        // M-9: the remaining-buffer path gets the same in-band error check
        // as the per-line path (it previously checked nothing).
        if let Some(err) = in_band_error(data) {
            return Err(err);
        }
        // M-2 (review pass 6): same non-overflow surfacing as the per-line path.
        if let Some(msg) = in_band_error_message(data) {
            return Err(ProviderError::Network(std::io::Error::other(msg)));
        }
        match serde_json::from_str::<SseChunk>(data) {
            Ok(sse) => {
                if !process_sse_chunk(sse, &tx, &mut state).await {
                    return Ok(());
                }
            }
            Err(e) => record_parse_error(&mut state, data, &format!("{e} (remaining buffer)")),
        }
    }

    if state.chunks_received == 0 && !state.reasoning_received {
        // Dump raw SSE data lines for diagnostics
        for (i, raw_line) in raw_buffer.lines.iter().enumerate() {
            let preview = raw_line.chars().take(200).collect::<String>();
            tracing::warn!(
                index = i,
                preview = %preview,
                total_bytes = raw_line.len(),
                "SSE empty response — raw data line"
            );
        }

        // Determine error type based on finish_reason presence.
        // If finish_reason was received, the server completed normally but
        // sent no content — treat as EmptyResponse (server-side issue).
        // If no finish_reason, the stream was truncated — treat as
        // IncompleteStream (retryable, matches fantasy's behavior).
        let error = if state.finish_reason_received {
            let detail = match &state.first_parse_error {
                Some(err) => format!("SSE parse failed: {err}"),
                None => "SSE stream ended with no content/tool-call chunks".to_string(),
            };
            ProviderError::EmptyResponse { detail }
        } else {
            let detail = match &state.first_parse_error {
                Some(err) => format!("SSE parse failed: {err}"),
                None => "SSE stream ended with no content/tool-call chunks and no finish_reason"
                    .to_string(),
            };
            ProviderError::IncompleteStream { detail }
        };

        tracing::warn!(
            chunks_received = state.chunks_received,
            reasoning_received = state.reasoning_received,
            finish_reason_received = state.finish_reason_received,
            has_parse_errors = state.first_parse_error.is_some(),
            buffer_remaining = buffer.len(),
            "SSE stream ended with no useful chunks"
        );
        return Err(error);
    }

    tracing::debug!(
        chunks_received = state.chunks_received,
        reasoning_received = state.reasoning_received,
        "SSE stream completed"
    );
    Ok(())
}

/// Append a chunk to `buffer`, buffering bytes of a multibyte UTF-8 character
/// split across chunk boundaries in `pending` instead of lossily replacing it.
///
/// The longest valid UTF-8 prefix is decoded first; the tail is kept in
/// `pending` only if it is a genuine incomplete sequence (a multi-byte start
/// byte followed by fewer continuation bytes than it declares). Any other tail
/// is invalid and is flushed lossily, so `pending` never holds garbage and
/// stays bounded (a genuine incomplete sequence is at most 3 bytes).
pub(crate) fn append_utf8_safe(pending: &mut Vec<u8>, buffer: &mut String, chunk: &[u8]) {
    pending.extend_from_slice(chunk);
    // Decode the longest valid UTF-8 prefix; keep the tail.
    let valid_len = utf8_prefix_len(pending);
    let (valid, tail) = pending.split_at(valid_len);
    buffer.push_str(std::str::from_utf8(valid).expect("valid prefix by construction"));
    // Keep the tail only if it is a genuine incomplete sequence; otherwise it
    // is invalid and is flushed lossily.
    if is_incomplete_sequence(tail) {
        *pending = tail.to_vec();
    } else {
        buffer.push_str(&String::from_utf8_lossy(tail));
        pending.clear();
    }
}

/// Length of the longest valid UTF-8 prefix of `bytes`.
fn utf8_prefix_len(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) => e.valid_up_to(),
    }
}

/// Returns `true` if `bytes` is a genuine incomplete UTF-8 sequence: a
/// multi-byte start byte followed by fewer continuation bytes than the start
/// byte declares. ASCII, orphan continuation bytes, and invalid start bytes
/// (0xF8-0xFF) are not incomplete sequences.
fn is_incomplete_sequence(bytes: &[u8]) -> bool {
    let Some(&first) = bytes.first() else {
        return false;
    };
    let expected = match first {
        0xC0..=0xDF => 2,  // 2-byte start: 110xxxxx
        0xE0..=0xEF => 3,  // 3-byte start: 1110xxxx
        0xF0..=0xF7 => 4,  // 4-byte start: 11110xxx
        _ => return false, // ASCII, orphan continuation byte, invalid start (F8-FF)
    };
    bytes[1..].iter().all(|b| b & 0b1100_0000 == 0b1000_0000) && bytes.len() < expected
}

/// Wait for the `cancel_rx` watch channel to change from its current value.
/// Used in `tokio::select`! to be notified when cancellation is triggered.
async fn cancel_rx_changed(cancel_rx: &watch::Receiver<bool>) {
    let mut rx = cancel_rx.clone();
    let _ = rx.changed().await;
}
