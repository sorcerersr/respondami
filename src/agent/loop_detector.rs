//! Degenerate loop detection for the agent tool-call stream.
//!
//! A *degenerate loop* is the model repeating the exact same tool call
//! (name + arguments) over and over — often with byte-identical thinking and
//! visible text — instead of making progress. In long unattended sessions
//! this can burn minutes and tens of thousands of tokens before a human
//! notices (see the `55b9a55e` session: ~100 identical `grep` calls).
//!
//! [`LoopDetector`] keeps a sliding window of the most recent tool-call keys
//! and reports a [`LoopReport`] when one key occurs at or above a threshold.
//!
//! Frequency-based detection (rather than consecutive-run) is deliberate:
//! real loops interleave "housekeeping" calls (e.g. `edit` to a planning
//! file) between the repeated calls, which defeats a consecutive-run check.
//! Requiring the *exact* same call `threshold` times within `window` calls
//! keeps the false-positive rate negligible — legitimate work almost never
//! issues the identical call that many times in a row.
//!
//! The detector is a pure in-memory observer: it records calls and answers
//! "is this a loop?". The recovery decision (cut, restart, budget) is made
//! by the TUI, which owns the session store.

use serde_json::Value;

use crate::tools::{sanitize_binary, strip_ansi};

/// Default sliding-window size: how many recent tool calls to scan.
///
/// A loop trips within ~`threshold` calls, so the window only needs to be a
/// few times the threshold to catch it; a larger window would just delay the
/// trip and (marginally) raise false-positive risk.
pub const DEFAULT_WINDOW: usize = 20;

/// Default repetition threshold: same (name, args) this many times in the
/// window → loop.
///
/// High enough that legitimate work (which varies its calls) never reaches
/// it, low enough that a true loop trips within minutes.
pub const DEFAULT_THRESHOLD: usize = 8;

/// Default sliding-window size for the text-echo detector: how many recent
/// text-only responses to scan.
pub const DEFAULT_TEXT_WINDOW: usize = 10;

/// Default repetition threshold for the text-echo detector: same normalized
/// text-only response this many times in the window → loop.
///
/// Lower than the tool-call threshold: a text-only turn only repeats when an
/// auto-restart (Stop hook, compaction) re-prompts the model, so three
/// identical final responses are already a near-certain loop.
pub const DEFAULT_TEXT_THRESHOLD: usize = 3;

/// Default sliding-window size for the thinking-loop detector: how many
/// recent thinking blocks to scan.
pub const DEFAULT_THINKING_WINDOW: usize = 10;

/// Default repetition threshold for the thinking-loop detector: this many
/// near-identical thinking blocks (Jaccard ≥ [`DEFAULT_THINKING_SIMILARITY`]
/// to the newest) within the window → loop.
pub const DEFAULT_THINKING_THRESHOLD: usize = 3;

/// Token-set Jaccard similarity at/above which two thinking blocks count as
/// "the same thought".
///
/// The default for the configurable `loop_detection.thinking_similarity`
/// knob. Validated empirically: replaying the failing sample session trips
/// at 0.95 (the loop's blocks are ≥ 0.957 similar), with zero false
/// positives on a clean session. The original 0.75 default false-positived
/// on legitimate iterative reasoning, which is why the threshold is now
/// user-tunable.
pub const DEFAULT_THINKING_SIMILARITY: f64 = 0.95;

/// Which degenerate pattern a [`LoopReport`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopKind {
    /// Repeated identical tool call (name + arguments).
    ToolCall,
    /// Repeated identical text-only response (no tool calls in the turn).
    TextEcho,
    /// Repeated near-identical thinking block (token-set Jaccard ≥ the
    /// configured similarity).
    Thinking,
}

/// A detected degenerate loop: one tool call or one text-only response
/// repeated at the threshold.
///
/// Carries everything the TUI needs to locate the cut point (the repeated
/// `tool_name` + canonical `args`, or the repeated text) and to render the
/// recovery message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopReport {
    /// Which pattern was detected.
    pub kind: LoopKind,
    /// Name of the repeated tool (e.g. `"bash"`, `"read"`); `"response"`
    /// for a text-echo loop.
    pub tool_name: String,
    /// Canonical (sorted-key) JSON of the repeated arguments, or the
    /// normalized repeated text for a text-echo loop.
    pub canonical_args: String,
    /// A short, human-readable preview of the arguments (or text) for display.
    pub args_preview: String,
    /// How many times the call (or response) occurred within the window.
    pub count: usize,
    /// Number of messages removed by the child's in-place cut (set only by
    /// the child's self-recovery; `None` for the parent's detection path).
    pub removed: Option<u32>,
    /// Index of the first element of the newest consecutive run of the key
    /// that reaches the threshold (`None` when no consecutive run does —
    /// e.g. interleaved repeats — and `None` for tool-call loops).
    ///
    /// The cut locator bounds its scan to `[window_start, ..)`, so a repeated
    /// text that also occurred legitimately *before* the tripping run cannot
    /// anchor the cut and delete the legitimate middle stretch (review M-14).
    /// The anchor is the run start, NOT the window's first occurrence of the
    /// key and NOT the recorded response entry (review M-1/pass-5): anchoring
    /// at either would delete legitimate distinct responses interleaved
    /// earlier in the window.
    pub window_start: Option<usize>,
}

impl LoopReport {
    /// A one-line summary for logs and the TUI (e.g. `bash "grep -n foo"`
    /// or `repeated response "I need to investigate…"`).
    #[must_use]
    pub fn summary(&self) -> String {
        match self.kind {
            LoopKind::ToolCall => format!("{} \"{}\"", self.tool_name, self.args_preview),
            LoopKind::TextEcho => format!("repeated response \"{}\"", self.args_preview),
            LoopKind::Thinking => format!("repeated reasoning \"{}\"", self.args_preview),
        }
    }
}

/// Sliding-window detector for repeated identical tool calls.
#[derive(Debug)]
pub struct LoopDetector {
    /// Recent tool-call keys, oldest first. Bounded to `window_size`.
    window: Vec<(String, String)>,
    /// Maximum number of recent calls to keep.
    window_size: usize,
    /// Occurrences of a single key at/above which a loop is reported.
    threshold: usize,
}

/// Maximum length of the argument preview in a [`LoopReport`].
///
/// Long commands (multi-line bash) would dominate the TUI message; the
/// preview is for human recognition, not fidelity.
pub(crate) const ARGS_PREVIEW_MAX: usize = 80;

impl LoopDetector {
    /// Create a detector with the given window size and threshold.
    ///
    /// A `window_size` of 0 is treated as 1 (a window must hold at least one
    /// call); a `threshold` of 0 is treated as 1 (every call is a loop).
    #[must_use]
    pub fn new(window_size: usize, threshold: usize) -> Self {
        Self {
            window: Vec::new(),
            window_size: window_size.max(1),
            threshold: threshold.max(1),
        }
    }

    /// Record a tool call, evicting the oldest once the window is full.
    ///
    /// The key is `(tool_name, canonical_args)`; argument key order is
    /// normalized so `{a:1,b:2}` and `{b:2,a:1}` are the same call.
    pub fn record(&mut self, tool_name: &str, args: &Value) {
        let key = (tool_name.to_string(), canonical_args(args));
        self.window.push(key);
        if self.window.len() > self.window_size {
            self.window.remove(0);
        }
    }

    /// Clear the sliding window (after an in-place loop recovery cut).
    pub fn reset(&mut self) {
        self.window.clear();
    }

    /// Scan the window and report a loop if any key reached the threshold.
    ///
    /// Returns the report for the *most recently completed* offending key
    /// (the one whose latest occurrence is newest), which is the loop the
    /// model is in right now.
    #[must_use]
    pub fn detect(&self) -> Option<LoopReport> {
        // Count occurrences per key and remember the newest index at which
        // each key first reached the threshold.
        let mut best: Option<(usize, String, String, usize)> = None; // (newest_idx, name, args, count)
        for (name, args) in &self.window {
            let count = self
                .window
                .iter()
                .filter(|(n, a)| n == name && a == args)
                .count();
            if count >= self.threshold {
                // The newest occurrence index for this key:
                let newest = self
                    .window
                    .iter()
                    .rposition(|(n, a)| n == name && a == args)
                    .expect("key is in the window");
                // Prefer the key whose newest occurrence is latest (the active loop).
                if best.as_ref().is_none_or(|(bi, _, _, _)| newest > *bi) {
                    best = Some((newest, name.clone(), args.clone(), count));
                }
            }
        }
        best.map(|(_, name, args, count)| {
            let args_preview = preview_args(&args);
            LoopReport {
                kind: LoopKind::ToolCall,
                tool_name: name,
                canonical_args: args,
                args_preview,
                count,
                removed: None,
                window_start: None,
            }
        })
    }
}

/// Sliding-window detector for repeated identical text-only responses.
///
/// A *text-echo loop* is the model ending a turn with the exact same visible
/// text (no tool calls) over and over — typically a Stop-hook re-prompt cycle
/// where the model cannot satisfy the hook and just repeats itself. The loop
/// spans agent re-spawns (each re-prompt restarts the agent), so the detector
/// lives at the TUI level, which sees every `Done`.
///
/// Frequency-based detection within the window (rather than consecutive-run)
/// is deliberate: a loop can interleave distinct "housekeeping" responses
/// between repeats. A turn that executed at least one tool call is progress
/// and clears the window ([`Self::note_tool_activity`]).
#[derive(Debug)]
pub struct TextLoopDetector {
    /// Recent text-only response keys (normalized text), oldest first.
    /// Bounded to `window_size`.
    window: Vec<String>,
    /// Session-entry index at which each window key was recorded, parallel
    /// to `window` (same bounds, same eviction). Lets the cut locator bound
    /// its scan to the window without assuming one entry per key (review M-2).
    window_entry_indices: Vec<usize>,
    /// Maximum number of recent responses to keep.
    window_size: usize,
    /// Occurrences of a single key at/above which a loop is reported.
    threshold: usize,
}

impl TextLoopDetector {
    /// Create a detector with the given window size and threshold.
    ///
    /// A `window_size` of 0 is treated as 1; a `threshold` of 0 is treated
    /// as 1 (every response is a loop).
    #[must_use]
    pub fn new(window_size: usize, threshold: usize) -> Self {
        Self {
            window: Vec::new(),
            window_entry_indices: Vec::new(),
            window_size: window_size.max(1),
            threshold: threshold.max(1),
        }
    }

    /// Record a text-only response's text and report a loop if a key reached
    /// the threshold.
    ///
    /// The text is normalized internally (trim + whitespace collapse), so
    /// callers may pass raw response text. Empty (or whitespace-only)
    /// text is not recorded — there is nothing to loop on. The window evicts
    /// the oldest key once full.
    #[must_use]
    pub fn record(&mut self, text: &str, entry_index: usize) -> Option<LoopReport> {
        let normalized = normalize_text(text);
        if normalized.is_empty() {
            return None;
        }
        self.window.push(normalized);
        self.window_entry_indices.push(entry_index);
        if self.window.len() > self.window_size {
            self.window.remove(0);
            self.window_entry_indices.remove(0);
        }
        self.detect()
    }

    /// A turn that executed at least one tool call is progress: clear the
    /// window so any text-repetition chain is broken.
    pub fn note_tool_activity(&mut self) {
        self.window.clear();
        self.window_entry_indices.clear();
    }

    /// Clear the window (new session, session resume, new user task).
    pub fn reset(&mut self) {
        self.window.clear();
        self.window_entry_indices.clear();
    }

    /// Scan the window and report a loop if any key reached the threshold.
    ///
    /// Returns the report for the *most recently completed* offending key
    /// (the one whose latest occurrence is newest), which is the loop the
    /// model is in right now.
    #[must_use]
    pub fn detect(&self) -> Option<LoopReport> {
        let mut best: Option<(usize, String, usize)> = None; // (newest_idx, key, count)
        for key in &self.window {
            let count = self
                .window
                .iter()
                .filter(|k| k.as_str() == key.as_str())
                .count();
            if count >= self.threshold {
                let newest = self
                    .window
                    .iter()
                    .rposition(|k| k.as_str() == key.as_str())
                    .expect("key is in the window");
                if best.as_ref().is_none_or(|(bi, _, _)| newest > *bi) {
                    best = Some((newest, key.clone(), count));
                }
            }
        }
        best.map(|(_, key, count)| {
            let args_preview = preview_args(&key);
            // The anchor is the first occurrence of the *tripping run* — the
            // newest consecutive run of the key that reaches the threshold —
            // not the window's first occurrence of the key (review M-1/pass-5:
            // a legitimate occurrence earlier in the window followed by
            // distinct responses must not anchor a cut that deletes them).
            // Scanning from here cannot anchor on a legitimate pre-loop
            // occurrence, and the index is exact (stamped at record time)
            // rather than an entries-per-key estimate.
            let window_start = run_start_index(&self.window, self.threshold, &key)
                .and_then(|oldest| self.window_entry_indices.get(oldest).copied());
            LoopReport {
                kind: LoopKind::TextEcho,
                tool_name: "response".to_string(),
                canonical_args: key,
                args_preview,
                count,
                removed: None,
                window_start,
            }
        })
    }
}

/// Index of the first element of the newest consecutive run of `key` that
/// reaches the threshold, or `None` when no run does.
///
/// Runs are maximal consecutive equal-key stretches; the newest one is the
/// loop the model is in right now. Anchoring the cut at its first element
/// preserves legitimate distinct responses interleaved earlier in the window
/// (review M-1/pass-5).
fn run_start_index(window: &[String], threshold: usize, key: &str) -> Option<usize> {
    let mut run_start: Option<usize> = None;
    let mut best: Option<usize> = None;
    for (i, k) in window.iter().enumerate() {
        if k.as_str() == key {
            let start = run_start.get_or_insert(i);
            // The newest run that reaches the threshold is the loop the model
            // is in right now; its first element anchors the cut.
            if i - *start + 1 >= threshold {
                best = Some(*start);
            }
        } else {
            run_start = None;
        }
    }
    best
}

/// Trim and collapse whitespace runs to a single-space key.
///
/// `split_whitespace`/`join` handles leading/trailing whitespace and
/// multi-line text in one pass, so `"a\n\n b"` and `"a b"` are the same key.
#[must_use]
pub fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Tokenize a thinking block into a sorted, deduplicated token set.
///
/// Splits on non-alphanumeric characters, lowercases, and deduplicates —
/// the token *set* is the unit of comparison, so word order, punctuation,
/// backtick/em-dash variants, and repeated words do not affect similarity.
///
/// # Limitations
///
/// Scripts without whitespace word boundaries (CJK, Thai) produce few or no
/// tokens, so similarity is unreliable for them; the detector is tuned for
/// space-delimited text.
#[must_use]
pub fn tokenize_thinking(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect();
    tokens.sort_unstable();
    tokens.dedup();
    tokens
}

/// Token-set Jaccard similarity of two sorted, deduplicated token slices.
///
/// `|A ∩ B| / |A ∪ B|`; both empty → 1.0 (identical emptiness). Merge-walk
/// over the sorted inputs — no hashing, no allocation.
#[must_use]
pub fn jaccard_similarity(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let (mut i, mut j, mut inter, mut union) = (0usize, 0usize, 0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                union += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                union += 1;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                inter += 1;
                union += 1;
                i += 1;
                j += 1;
            }
        }
    }
    union += (a.len() - i) + (b.len() - j);
    if union == 0 {
        return 1.0;
    }
    f64::from(u32::try_from(inter).unwrap_or(u32::MAX))
        / f64::from(u32::try_from(union).unwrap_or(u32::MAX))
}

/// Sliding-window detector for repeated near-identical thinking blocks.
///
/// A *thinking loop* is the model re-emitting the same reasoning ("I need to
/// verify a few more details…") while issuing semantically equivalent but
/// textually varied tool calls. The exact-match tool-call detector misses
/// this because the calls differ byte-wise; the thinking blocks, however,
/// repeat with only punctuation/whitespace variants — which is why comparison
/// is fuzzy (token-set Jaccard) rather than exact.
///
/// Frequency-based detection within the window (rather than consecutive-run)
/// is deliberate: real spirals interleave distinct tool calls between the
/// repeated thoughts.
#[derive(Debug)]
pub struct ThinkingLoopDetector {
    /// Recent thinking blocks' token sets, oldest first. Bounded to `window_size`.
    window: Vec<Vec<String>>,
    /// Normalized (whitespace-collapsed) thinking text, parallel to `window`
    /// (same bounds, same eviction). The newest entry's text is the cut anchor
    /// the recovery path fuzzy-matches against history.
    window_texts: Vec<String>,
    /// Maximum number of recent thinking blocks to keep.
    window_size: usize,
    /// Similar blocks in the window at/above which a loop is reported.
    threshold: usize,
    /// Token-set Jaccard similarity at/above which two blocks count as "the
    /// same thought" (from `loop_detection.thinking_similarity`).
    similarity: f64,
}

impl ThinkingLoopDetector {
    /// Create a detector with the given window size, threshold, and
    /// similarity.
    ///
    /// A `window_size` of 0 is treated as 1; a `threshold` of 0 is treated
    /// as 1 (every block is a loop). `similarity` is expected in `(0.0, 1.0]`
    /// (validated at config load); it is used as-is.
    #[must_use]
    pub fn new(window_size: usize, threshold: usize, similarity: f64) -> Self {
        Self {
            window: Vec::new(),
            window_texts: Vec::new(),
            window_size: window_size.max(1),
            threshold: threshold.max(1),
            similarity,
        }
    }

    /// Record a thinking block and report a loop if the threshold is met.
    ///
    /// Empty (or whitespace-only) thinking is not recorded — there is nothing
    /// to loop on. The window evicts the oldest block once full.
    #[must_use]
    pub fn record(&mut self, thinking: &str) -> Option<LoopReport> {
        let normalized = normalize_text(thinking);
        if normalized.is_empty() {
            return None;
        }
        let tokens = tokenize_thinking(&normalized);
        self.window.push(tokens);
        self.window_texts.push(normalized);
        if self.window.len() > self.window_size {
            self.window.remove(0);
            self.window_texts.remove(0);
        }
        self.detect()
    }

    /// Clear the window (after a loop recovery cut, new session, resume).
    pub fn reset(&mut self) {
        self.window.clear();
        self.window_texts.clear();
    }

    /// Scan the window and report a loop if ≥ `threshold` blocks are at least
    /// `similarity` similar to the newest block.
    ///
    /// The newest block is the reference: the model is in the loop *now*, so
    /// the report describes the repetition around its latest thought.
    #[must_use]
    pub fn detect(&self) -> Option<LoopReport> {
        let newest = self.window.last()?;
        let count = self
            .window
            .iter()
            .filter(|tokens| jaccard_similarity(tokens, newest) >= self.similarity)
            .count();
        if count < self.threshold {
            return None;
        }
        let text = self.window_texts.last().cloned().unwrap_or_default();
        Some(LoopReport {
            kind: LoopKind::Thinking,
            tool_name: "thinking".to_string(),
            canonical_args: text.clone(),
            args_preview: preview_args(&text),
            count,
            removed: None,
            window_start: None,
        })
    }
}

/// Build the recovery prompt for a thinking-loop cut.
///
/// Same structure as [`loop_recovery_prompt`], worded for repeated
/// *reasoning* rather than a repeated call.
#[must_use]
pub fn thinking_loop_recovery_prompt(
    text_preview: &str,
    count: usize,
    recovery: u32,
    max_recoveries: u32,
) -> String {
    format!(
        "You were repeating the same reasoning — \"{text_preview}\" {count} times without making progress, so that repeated work was removed from your history.\n\n\nRe-orient before acting: check the current state of the files and command output you have, then take a DIFFERENT action that moves the task forward. Do not re-think the same conclusion. If the task is already done, say so and stop.\n\n(This is loop recovery {recovery} of {max_recoveries}.)"
    )
}

/// Canonical form of a tool call's arguments: JSON with sorted object keys.
///
/// `serde_json::Map` is a `BTreeMap` (this crate does not enable
/// `preserve_order`), so `to_string()` already emits keys in sorted order —
/// the canonical form is the serialization itself. Non-object values
/// (arrays, scalars) serialize deterministically as-is.
#[must_use]
pub fn canonical_args(args: &Value) -> String {
    args.to_string()
}

/// A short, single-line preview of canonical arguments for display.
///
/// Sanitized through a four-stage pipeline so escape sequences (JSON-escaped
/// or raw) never leak into system messages, recovery prompts, or persisted
/// markers:
///
/// 1. Decode JSON escapes in the control range only (`\uXXXX` for
///    `0x00-0x1F` / `0x7F-0x9F`, plus `\n` `\r` `\t` `\b` `\f`). Printable
///    escapes (`\"`, `\\`, `\u0041`) stay intact, and an escaped backslash
///    (`\\`) is consumed as one backslash first, so `\\u001b` is not decoded
///    into an ESC byte.
/// 2. Strip ANSI escape sequences (`strip_ansi`).
/// 3. Remove remaining control characters (`sanitize_binary`).
/// 4. Collapse newlines/tabs to spaces and truncate to [`ARGS_PREVIEW_MAX`]
///    chars with an ellipsis — truncation last, so invisible sequences
///    never consume the budget or get cut mid-sequence.
#[must_use]
pub fn preview_args(canonical: &str) -> String {
    let decoded = decode_json_control_escapes(canonical);
    let stripped = strip_ansi(&decoded);
    let cleaned = sanitize_binary(&stripped);
    let flat = cleaned.replace(['\n', '\r', '\t'], " ");
    if flat.chars().count() <= ARGS_PREVIEW_MAX {
        flat
    } else {
        let truncated: String = flat.chars().take(ARGS_PREVIEW_MAX).collect();
        format!("{truncated}…")
    }
}

/// Decode JSON escape sequences only in the control range.
///
/// `\uXXXX` is decoded when the code point is a control character
/// (`0x00-0x1F` or `0x7F-0x9F`); shorthand escapes `\n`, `\r`, `\t`, `\b`,
/// `\f` become their control characters. A `\\` pair is consumed as an
/// escaped backslash, so a following `u001b` stays literal. All other
/// escapes and malformed `\u` sequences pass through unchanged.
fn decode_json_control_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            // Escaped backslash: emit one, do not decode what follows.
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\x08'),
            Some('f') => out.push('\x0C'),
            Some('u') => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    match chars.next() {
                        Some(c) if c.is_ascii_hexdigit() => hex.push(c),
                        Some(c) => {
                            // Malformed \u escape: pass through literally,
                            // including the offending character.
                            out.push('\\');
                            out.push('u');
                            out.push_str(&hex);
                            out.push(c);
                            break;
                        }
                        None => {
                            // Truncated \u escape at end of input.
                            out.push('\\');
                            out.push('u');
                            out.push_str(&hex);
                            break;
                        }
                    }
                }
                if hex.len() == 4
                    && let Ok(code) = u32::from_str_radix(&hex, 16)
                    && (code <= 0x1F || (0x7F..=0x9F).contains(&code))
                    && let Some(decoded) = char::from_u32(code)
                {
                    out.push(decoded);
                } else if hex.len() == 4 {
                    // Printable escape: keep byte-for-byte.
                    out.push('\\');
                    out.push('u');
                    out.push_str(&hex);
                }
                // Short/malformed escapes were already emitted above.
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Build the re-orienting recovery prompt injected as a user message after a
/// loop cut.
///
/// The model has just been cut out of a degenerate loop (the repeated work is
/// gone from its history). The prompt tells it what happened and steers it to
/// re-orient and take a *different* action rather than re-issuing the same
/// call. It names the repeated call and the recovery budget so the model can
/// see this is not its first nudge.
#[must_use]
pub fn loop_recovery_prompt(
    tool_name: &str,
    args_preview: &str,
    count: usize,
    recovery: u32,
    max_recoveries: u32,
) -> String {
    format!(
        "You were repeating the same tool call — {tool_name} \"{args_preview}\" {count} times without making progress, so that repeated work was removed from your history.\n\n\nRe-orient before acting: check the current state of the files and command output you have, then take a DIFFERENT action that moves the task forward. Do not re-issue the identical call. If the task is already done, say so and stop.\n\n(This is loop recovery {recovery} of {max_recoveries}.)"
    )
}

/// Build the recovery prompt for a text-echo loop cut.
///
/// Same structure as [`loop_recovery_prompt`], worded for a repeated
/// *response* rather than a repeated *call*.
#[must_use]
pub fn text_loop_recovery_prompt(
    text_preview: &str,
    count: usize,
    recovery: u32,
    max_recoveries: u32,
) -> String {
    format!(
        "You were repeating the same response — \"{text_preview}\" {count} times without making progress, so that repeated work was removed from your history.\n\n\nRe-orient before acting: check the current state of the files and command output you have, then take a DIFFERENT action that moves the task forward. Do not repeat the identical response. If the task is already done, say so and stop.\n\n(This is loop recovery {recovery} of {max_recoveries}.)"
    )
}

/// Find the cut index within the child's in-memory context for loop recovery.
///
/// Scans for the first assistant message containing a tool call matching
/// `(tool_name, canonical_args)`. Returns the index of that assistant message
/// (the cut lands just before it — a clean boundary by construction, and
/// never before the task's user message at index 1). Returns `None` when no
/// matching call exists (loop predates the detector window).
#[must_use]
pub fn find_context_loop_cut_index(
    context: &[crate::session::AgentMessage],
    tool_name: &str,
    target_canonical: &str,
) -> Option<usize> {
    for (i, msg) in context.iter().enumerate() {
        // Floor: assistant messages start at index 2 (system=0, user=1).
        if i < 2 {
            continue;
        }
        if let crate::session::AgentMessage::Assistant { content, .. } = msg {
            for block in content {
                if let crate::session::ContentBlock::ToolCall { tool_call } = block
                    && tool_call.name == tool_name
                    && canonical_args(&tool_call.arguments) == target_canonical
                {
                    return Some(i);
                }
            }
        }
    }
    None
}
