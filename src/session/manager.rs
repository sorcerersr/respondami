//! Session persistence and management.
//!
//! Handles JSONL I/O for session files, context building, compaction application,
//! and token usage tracking.
//!
//! Rust guideline compliant 2026-02-21

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use chrono::{DateTime, FixedOffset};

use super::entry::{
    AgentMessage, ContentBlock, DisplayKind, SESSION_FORMAT_VERSION, SessionEntry, TokenRateEntry,
    UsageSnapshot,
};
use crate::agent::token_estimation::{TokenEstimator, estimate_tokens_from_messages};

/// The minimum session file format version this build can load.
///
/// Version-1 files are listed in the session-select dialog but rejected on
/// selection with the R-8 message (see `load_session`). Derived from the
/// written format version so the two can never drift apart.
const MIN_LOADABLE_VERSION: u32 = SESSION_FORMAT_VERSION;

/// Custom-entry type tag for usage snapshots (L-2: named so the write and
/// read sites can't drift).
const USAGE_SNAPSHOT_TYPE: &str = "usage";

/// Compile-time guard: the minimum loadable version must never exceed the
/// version this build writes.
const _: () = assert!(MIN_LOADABLE_VERSION <= SESSION_FORMAT_VERSION);

/// Errors from [`SessionStore::load_session`].
///
/// Typed so callers can discriminate the version-gate rejection (R-8) from
/// other failures without string-matching.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SessionLoadError {
    /// The session file's header version is below the minimum loadable
    /// version (an older, no-longer-supported format).
    #[error("session file is an older and no longer supported format")]
    OldFormat,
    /// The session file has no parsable header line.
    #[error("session file has no parsable header")]
    MissingHeader,
}

/// Metadata about a session for listing purposes.
#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub id: String,
    pub timestamp: String,
    /// Newest `Message` timestamp, or the header `timestamp` when the
    /// session has no messages. Always present; see [`SessionStore::list_sessions`].
    pub last_activity: String,
    pub cwd: String,
    pub model: String,
    pub context_window: u32,
    pub first_message: String,
    pub message_count: u32,
    pub path: PathBuf,
}

/// Stores session data and handles JSONL I/O.
///
/// Caches the calibrated estimator and context token count (H2): the cache is
/// recomputed eagerly at the three context-mutation points —
/// [`Self::append_message`], [`Self::apply_compaction`], and session
/// load/new/resume — so per-frame readers (status bar, tracker) never walk
/// the entries or clone the context.
#[derive(Debug)]
pub struct SessionStore {
    sessions_dir: PathBuf,
    /// `pub(crate)` so tests can point the store at an unwritable path to
    /// exercise the rewrite-failure propagation (L-28).
    pub(crate) current_session_path: Option<PathBuf>,
    current_session_id: Option<String>,
    entries: Vec<SessionEntry>,
    /// Calibrated estimator for the current entries (see
    /// [`Self::recompute_context_cache`]).
    cached_estimator: TokenEstimator,
    /// `estimate_tokens_from_messages` of the built context.
    cached_context_tokens: u32,
    /// Last system prompt built by `build_context_with_system` (empty until
    /// the first turn). Display/estimation only — never part of the context.
    cached_system_prompt: String,
    /// Token estimate of [`Self::cached_system_prompt`] (incl. the `system`
    /// role label, mirroring `estimate_tokens_from_messages`).
    cached_system_tokens: u32,
}

/// Locate the session cut index for a detected loop.
///
/// The cut is the first assistant message, at or after the last user message,
/// that issued the repeated call (matching `tool_name` + canonical
/// `args`). Cutting there removes the loop while preserving the pre-loop work
/// and the user's most recent instruction. The last user message is the
/// floor: the cut never lands before it, so user messages are never deleted.
///
/// If no matching assistant message is found after the floor (the loop's
/// first occurrence was already compacted away), the floor itself is
/// returned. If there is no user message at all, the cut is entry 1 (just
/// after the session header) so the header is always preserved.
#[must_use]
pub fn find_loop_cut_index(
    entries: &[SessionEntry],
    tool_name: &str,
    canonical_args: &str,
) -> usize {
    // Floor: the last user message, if any. Subagent-tagged messages are
    // display-only and must never anchor a main-thread cut (review M-2).
    let floor = entries
        .iter()
        .rposition(|e| {
            matches!(
                e,
                SessionEntry::Message {
                    message: AgentMessage::User { .. },
                    subagent_id: None,
                    ..
                }
            )
        })
        .unwrap_or(1);

    // Scan forward from the floor for the first assistant message carrying the
    // repeated call. The entry at the cut is an assistant message by
    // construction, so the assistant→tool alternation stays intact.
    for (i, entry) in entries.iter().enumerate().skip(floor) {
        if let SessionEntry::Message {
            message: AgentMessage::Assistant { content, .. },
            subagent_id: None,
            ..
        } = entry
            && content.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolCall { tool_call }
                        if tool_call.name == tool_name
                            && crate::agent::canonical_args(&tool_call.arguments) == canonical_args
                )
            })
        {
            return i;
        }
    }
    floor
}

/// Locate the session cut index for a detected thinking loop.
///
/// The detector matched *fuzzily* (the sample session's repeats carried
/// backtick/em-dash variants), so the anchor is fuzzy too: the first assistant
/// message whose thinking block is ≥ `similarity` Jaccard-similar to the
/// repeated thought. An exact-match anchor would miss the run's first textual
/// variant.
///
/// The scan is bounded by an *evidence horizon*: it starts at the
/// `window_size`-th newest thinking-bearing assistant message (never before
/// the last-user-message floor). The detector only saw the thoughts inside
/// its window, so a high-similarity message *older* than the horizon is not
/// evidence of the loop — anchoring there would delete legitimate work
/// between the anchor and the loop (review M-2, mirroring the text locator's
/// `window_start` bound).
///
/// If no matching thinking block is found inside the horizon (the loop's
/// first occurrence predates it), the last user message is returned as the
/// floor. If there is no user message at all, the cut is entry 1 (just after
/// the session header) so the header is always preserved.
#[must_use]
pub fn find_thinking_loop_cut_index(
    entries: &[SessionEntry],
    repeated_thought: &str,
    window_size: usize,
    similarity: f64,
) -> usize {
    // Floor: the last user message, if any. Subagent-tagged messages are
    // display-only and must never anchor a main-thread cut.
    let floor = entries
        .iter()
        .rposition(|e| {
            matches!(
                e,
                SessionEntry::Message {
                    message: AgentMessage::User { .. },
                    subagent_id: None,
                    ..
                }
            )
        })
        .unwrap_or(1);

    // Evidence horizon: the index of the (`window_size` - 1)-th newest
    // thinking-bearing assistant message. The detector records the tripping
    // response's thinking *before* that response's assistant message is
    // saved, so at detection time only `window_size - 1` of the thoughts in
    // its window are saved — the horizon must match that count, or it lands
    // one message older than the detector's actual evidence and a legitimate
    // near-window thought can anchor the cut (review M-1/pass-2). The scan
    // starts here (bounded by the floor).
    let horizon = entries
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, e)| {
            matches!(
                e,
                SessionEntry::Message {
                    message: AgentMessage::Assistant { content, .. },
                    subagent_id: None,
                    ..
                } if content.iter().any(|b| matches!(b, ContentBlock::Thinking { .. }))
            )
        })
        .nth(window_size.saturating_sub(2))
        .map_or(floor, |(i, _)| i)
        .max(floor);

    let target = crate::agent::tokenize_thinking(repeated_thought);

    // Scan forward from the horizon for the first assistant message carrying
    // a thinking block similar enough to the repeated thought.
    for (i, entry) in entries.iter().enumerate().skip(horizon) {
        if let SessionEntry::Message {
            message: AgentMessage::Assistant { content, .. },
            subagent_id: None,
            ..
        } = entry
            && content.iter().any(|block| {
                if let ContentBlock::Thinking { thinking } = block {
                    let tokens = crate::agent::tokenize_thinking(thinking);
                    crate::agent::jaccard_similarity(&tokens, &target) >= similarity
                } else {
                    false
                }
            })
        {
            return i;
        }
    }
    floor
}

/// Locate the session cut index for a detected text-echo loop.
///
/// The cut is the user message immediately preceding the first assistant
/// message whose normalized visible text equals the repeated key — removing
/// whole repeated `(user, assistant)` pairs while preserving everything
/// before the loop (compaction summary, the real human instruction).
///
/// When `window_start` is `Some`, the scan is bounded to the detector's
/// window (`[window_start, ..]`): a repeated text that also occurred
/// legitimately *before* the loop must not anchor the cut and delete the
/// legitimate middle stretch (review M-14). If no match exists inside the
/// window (the loop's first occurrence predates it — a re-prompt cycle),
/// the scan falls back to the full session, preserving the previous
/// behavior for that case.
///
/// If no matching assistant message is found at all (the loop's first
/// occurrence was already compacted away), the last user message is
/// returned as the floor, so at least the current re-prompt pair is removed.
/// If there is no user message at all, the cut is entry 1 (just after the
/// session header) so the header is always preserved.
#[must_use]
pub fn find_text_loop_cut_index(
    entries: &[SessionEntry],
    normalized_text: &str,
    window_start: Option<usize>,
) -> usize {
    let scan_from = window_start.unwrap_or(0).min(entries.len());
    if let Some(cut) = find_text_cut_from(entries, normalized_text, scan_from) {
        return cut;
    }
    // No in-window match: fall back to the full-session scan (re-prompt
    // cycle where the first occurrence predates the detector window).
    // When `window_start` was stamped, only take the fallback if the key
    // actually occurs before the stamp — otherwise the first occurrence is
    // inside the window and the miss means the stamped entry no longer
    // matches (e.g. a failed assistant save); the floor is strictly safer
    // than anchoring on a legitimate pre-window occurrence (review
    // M-1/pass-10).
    if scan_from > 0
        && (window_start.is_none()
            || entries[..scan_from].iter().any(|e| {
                if let SessionEntry::Message {
                    message: AgentMessage::Assistant { content, .. },
                    subagent_id: None,
                    ..
                } = e
                {
                    visible_text_normalized(content) == normalized_text
                } else {
                    false
                }
            }))
        && let Some(cut) = find_text_cut_from(entries, normalized_text, 0)
    {
        return cut;
    }
    entries
        .iter()
        .rposition(|e| {
            matches!(
                e,
                SessionEntry::Message {
                    message: AgentMessage::User { .. },
                    subagent_id: None,
                    ..
                }
            )
        })
        .unwrap_or(1)
}

/// Scan `[from, ..)` for the first assistant message matching the repeated
/// text; return the cut index (the preceding user message, or the assistant
/// message itself). `None` when no match exists in the range.
fn find_text_cut_from(
    entries: &[SessionEntry],
    normalized_text: &str,
    from: usize,
) -> Option<usize> {
    for (i, entry) in entries.iter().enumerate().skip(from) {
        if let SessionEntry::Message {
            message: AgentMessage::Assistant { content, .. },
            subagent_id: None,
            ..
        } = entry
            && visible_text_normalized(content) == normalized_text
        {
            // Cut from the preceding user message (the re-prompt) if present,
            // so the whole repeated pair is removed; otherwise the assistant
            // message itself.
            return Some(
                entries[..i]
                    .iter()
                    .rposition(|e| {
                        matches!(
                            e,
                            SessionEntry::Message {
                                message: AgentMessage::User { .. },
                                subagent_id: None,
                                ..
                            }
                        )
                    })
                    .unwrap_or(i),
            );
        }
    }
    None
}

/// The normalized visible text of an assistant message's content blocks.
///
/// Joins the `Text` blocks (thinking and tool calls excluded) and normalizes
/// whitespace — the same key the TUI feeds the text-echo detector, so session
/// entries and live responses compare equal.
fn visible_text_normalized(content: &[ContentBlock]) -> String {
    let text: String = content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    crate::agent::normalize_text(&text)
}

/// Build context messages by walking a flat list of session entries.
///
/// Shared by [`SessionStore::build_context`] and the calibrated
/// [`crate::agent::token_estimation::TokenEstimator`]. Injects the last
/// main compaction's summary as a user message and skips entries before
/// its cut point. Earlier compactions are ignored: only the last main
/// compaction governs the live window (compaction preserves history, so
/// several may be present). System messages are skipped (the system
/// prompt is injected separately by `build_context_with_system` to avoid
/// duplicates that break templates).
#[must_use]
pub fn build_context_from_entries(entries: &[SessionEntry]) -> Vec<AgentMessage> {
    let mut messages = Vec::new();
    let mut skip_until: Option<String> = None;
    // Only the last main compaction governs the context: entries before
    // it are pre-compaction history (kept for display, not context), and
    // earlier summaries are superseded by its merge. Subagent compactions
    // never govern the main context.
    let last_main_compaction = entries.iter().rposition(|e| {
        matches!(
            e,
            SessionEntry::Compaction {
                subagent_id: None,
                ..
            }
        )
    });

    for (i, entry) in entries.iter().enumerate() {
        if last_main_compaction.is_some_and(|last| i < last) {
            continue;
        }
        // Any entry that is the first-kept target ends the skip, whatever its
        // type (a ModelChange/Custom target must not drop the whole tail).
        if let Some(ref skip_id) = skip_until {
            if entry.id() == *skip_id {
                skip_until = None;
            } else {
                continue;
            }
        }
        match entry {
            SessionEntry::Session { .. } => continue,
            SessionEntry::Message {
                message,
                subagent_id,
                ..
            } => {
                // Subagent transcripts are display-only: they are never part
                // of the main LLM context (the subagent's result already lives
                // in the main conversation as the `agent` tool result).
                if subagent_id.is_some() {
                    continue;
                }
                // Skip system messages from session history — the system
                // prompt is injected by build_context_with_system() to
                // avoid duplicate system messages that break templates
                // requiring system at position 0.
                if matches!(message, AgentMessage::System { .. }) {
                    continue;
                }
                messages.push(message.clone());
            }
            SessionEntry::Compaction {
                summary,
                first_kept_entry_id,
                subagent_id: None,
                ..
            } => {
                // Only reachable for the last main compaction (earlier ones
                // are skipped above). Inject its summary as a user message
                // (not system) to avoid breaking Jinja templates that require
                // system messages at the beginning only.
                messages.push(AgentMessage::user(format!(
                    "[Previous conversation summary]\n{summary}"
                )));
                skip_until = if first_kept_entry_id.is_empty() {
                    None // CompactAll: everything before the summary is dropped; keep the tail
                } else {
                    Some(first_kept_entry_id.clone())
                };
            }
            // Subagent compaction: display-only, never part of the main context.
            SessionEntry::Compaction {
                subagent_id: Some(..),
                ..
            } => {}
            SessionEntry::ModelChange { .. } => {
                // Model changes are tracked but don't add messages
            }
            SessionEntry::Custom { .. } => {
                // Custom entries (token-rate, usage snapshots, etc.) are metadata only
            }
            SessionEntry::Display { .. } => {
                // Display entries (hook boxes, skill banners) are display-only:
                // they never enter the LLM context (R-9).
            }
        }
    }

    // Orphan fallback (mirrors `find_live_start`): if the last compaction's
    // `first_kept_entry_id` target is gone — e.g. a loop cut dropped it —
    // `skip_until` never cleared and the whole tail was skipped. Emit the
    // post-compaction entries anyway; the summary was already injected.
    if skip_until.is_some()
        && let Some(last) = last_main_compaction
    {
        for entry in &entries[last + 1..] {
            if let SessionEntry::Message {
                message,
                subagent_id: None,
                ..
            } = entry
                && !matches!(message, AgentMessage::System { .. })
            {
                messages.push(message.clone());
            }
        }
    }

    messages
}

/// Extracts the user's initial prompt from a persisted first user message.
///
/// Skill activations persist the model input, not the chat display text:
/// `header`, blank line, `Skill: <name>`, the skill body, then — when the
/// user typed arguments — a final `\n\nUser: <prompt>` section. The text
/// after the last such marker is the initial prompt. Without a marker but
/// with a `The <name> skill is now active.` first line, the preview is
/// `/<name>` (a no-arg activation). Anything else is returned unchanged.
/// The result is capped at 256 chars.
pub(crate) fn extract_first_message(content: &str) -> String {
    let extracted = content.rfind("\n\nUser: ").and_then(|idx| {
        let rest = content[idx + "\n\nUser: ".len()..].trim();
        (!rest.is_empty()).then_some(rest)
    });
    let preview = match extracted {
        Some(prompt) => prompt.to_string(),
        None => skill_activation_preview(content).unwrap_or_else(|| content.to_string()),
    };
    preview.chars().take(256).collect()
}

/// Returns `/<name>` when the first line starts with `The <name> skill is now active.`.
fn skill_activation_preview(content: &str) -> Option<String> {
    let first_line = content.lines().next()?;
    let rest = first_line.strip_prefix("The ")?;
    let marker = " skill is now active.";
    let name = rest.split(marker).next().unwrap_or_default();
    (rest.contains(marker) && !name.is_empty()).then(|| format!("/{name}"))
}

impl SessionStore {
    /// Create a new session manager for a project directory.
    #[must_use]
    pub fn new(project_dir: &Path) -> Self {
        let sessions_dir = project_dir.join(".respondami").join("sessions");
        fs::create_dir_all(&sessions_dir).ok();
        Self {
            sessions_dir,
            current_session_path: None,
            current_session_id: None,
            entries: Vec::new(),
            cached_estimator: TokenEstimator::heuristic(),
            cached_context_tokens: 0,
            cached_system_prompt: String::new(),
            cached_system_tokens: 0,
        }
    }

    /// Get the sessions directory.
    #[must_use]
    pub fn sessions_dir(&self) -> &Path {
        &self.sessions_dir
    }

    /// Check if there's an active session.
    #[must_use]
    pub fn has_active_session(&self) -> bool {
        self.current_session_path.is_some()
    }

    /// Get the current session ID.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        self.current_session_id.as_deref()
    }

    /// Create a new session and return its ID.
    ///
    /// # Errors
    ///
    /// - File I/O errors when writing the session header to disk.
    pub fn create_session(
        &mut self,
        model: String,
        context_window: u32,
        cwd: String,
    ) -> anyhow::Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let filename = format!("{id}.jsonl");
        let path = self.sessions_dir.join(&filename);
        self.create_session_at(&path, model, context_window, cwd)
    }

    /// Create a new session at an explicit path and return its ID.
    ///
    /// Like [`Self::create_session`] but writes the header to `path` instead
    /// of a UUID-named file under the sessions directory, creating parent
    /// directories as needed. Used by headless runs with `--session` so the
    /// harness controls where the session file lives.
    ///
    /// # Errors
    ///
    /// - File I/O errors when writing the session header to disk.
    pub fn create_session_at(
        &mut self,
        path: &Path,
        model: String,
        context_window: u32,
        cwd: String,
    ) -> anyhow::Result<String> {
        // Refuse to create a second header over an existing session file:
        // `write_header_new` uses exclusive create, so writing to an
        // existing path would fail anyway; bail early with a clear
        // error. Callers that may resume an existing file must load
        // it instead.
        // `symlink_metadata` (not `exists`) so a dangling symlink
        // at `path` also refuses: `write_header_new` would
        // otherwise follow the link and write into its target.
        if std::fs::symlink_metadata(path).is_ok() {
            anyhow::bail!("Session file already exists: {}", path.display());
        }
        // Session ids are UUIDs. A caller naming the file
        // `<uuid>.jsonl` (the `create_session` contract) keeps the
        // stem as its id; any other name gets a fresh UUID, since
        // the harness names every session file `session.jsonl`
        // and a stem-derived id would collide across exercises.
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| uuid::Uuid::parse_str(stem).is_ok())
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string);
        let header = SessionEntry::new_session(
            id.clone(),
            chrono::Utc::now().to_rfc3339(),
            cwd,
            model,
            context_window,
        );

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create session dir {}", parent.display()))?;
        }

        // Write the header to disk FIRST, then mutate in-memory state: on I/O
        // failure the store must not hold a header-only phantom session
        // (review L-25). Exclusive create closes the check-then-write race
        // against a concurrent invocation targeting the same path.
        self.write_header_new(&header, path)
            .with_context(|| format!("Failed to write session header to {}", path.display()))?;

        self.entries.clear();
        self.entries.push(header);
        self.recompute_context_cache();

        self.current_session_path = Some(path.to_path_buf());
        self.current_session_id = Some(id.clone());
        Ok(id)
    }

    /// Add a skill to the activated skills list and persist it.
    ///
    /// Returns `Err` when the skill could not be persisted — either because
    /// no session header exists yet (the skill is not recorded anywhere) or
    /// because the session file could not be rewritten. Callers must surface
    /// the failure (review L-22/M-1): the skill stays active in memory but
    /// is lost on resume unless a later session rewrite persists it.
    ///
    /// # Errors
    ///
    /// - No session header entry exists (nothing to persist to).
    /// - I/O errors when rewriting the session file to disk.
    ///
    /// Note: when a header exists in memory but no session file path is set
    /// (unreachable in production — the header is only created by
    /// `create_session`/resume, both of which set the path), the skill is
    /// recorded in memory only and `Ok(())` is returned (review L-1/pass-7).
    pub fn add_activated_skill(&mut self, skill_name: &str) -> anyhow::Result<()> {
        let Some(SessionEntry::Session {
            activated_skills, ..
        }) = self.entries.first_mut()
        else {
            return Err(anyhow::anyhow!(
                "No session header — skill '{skill_name}' not persisted"
            ));
        };
        if !activated_skills.contains(&skill_name.to_string()) {
            activated_skills.push(skill_name.to_string());
            // Rewrite the session file to disk
            if let Some(ref path) = self.current_session_path {
                self.rewrite_session_file(path).with_context(|| {
                    format!("Failed to persist skill activation '{skill_name}'")
                })?;
            }
        }
        Ok(())
    }

    /// Get the list of activated skills from the current session.
    #[must_use]
    pub fn get_activated_skills(&self) -> Vec<String> {
        if let Some(SessionEntry::Session {
            activated_skills, ..
        }) = self.entries.first()
        {
            activated_skills.clone()
        } else {
            Vec::new()
        }
    }

    /// Set the activated skills list (used during session resume).
    pub fn set_activated_skills(&mut self, skills: Vec<String>) {
        if let Some(SessionEntry::Session {
            activated_skills, ..
        }) = self.entries.first_mut()
        {
            *activated_skills = skills;
        }
    }

    /// Resume an existing session by path.
    ///
    /// # Errors
    ///
    /// - File I/O errors when reading the session file.
    /// - The session file's header version is below [`MIN_LOADABLE_VERSION`]
    ///   (older, no-longer-supported format) — [`SessionLoadError::OldFormat`].
    /// - The session file has no parsable header line at all —
    ///   [`SessionLoadError::MissingHeader`].
    /// - JSON parse errors if individual lines are malformed (skipped with warning).
    pub fn load_session(&mut self, path: &Path) -> anyhow::Result<Vec<SessionEntry>> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read session {}", path.display()))?;

        self.entries.clear();
        let mut saw_header = false;
        for (i, line) in content.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<SessionEntry>(line) {
                Ok(entry) => {
                    if matches!(entry, SessionEntry::Session { .. }) {
                        saw_header = true;
                    }
                    self.entries.push(entry);
                }
                Err(e) => {
                    tracing::warn!(
                        "Skipping corrupted line {} in {}: {}",
                        i + 1,
                        path.display(),
                        e
                    );
                }
            }
        }

        // Version gate: files older than the current format are rejected
        // explicitly (the session list still shows them; selection fails).
        // A file with no parsable header is rejected too — its format is
        // unknown and it must not load as if it were current.
        if !saw_header {
            self.entries.clear();
            self.current_session_path = None;
            self.current_session_id = None;
            // Drop the previous session's context cache so the status bar
            // doesn't show stale usage over an empty transcript (M-1).
            self.recompute_context_cache();
            anyhow::bail!(SessionLoadError::MissingHeader);
        }
        if let Some(SessionEntry::Session { version, .. }) = self
            .entries
            .iter()
            .find(|e| matches!(e, SessionEntry::Session { .. }))
            && *version < MIN_LOADABLE_VERSION
        {
            self.entries.clear();
            self.current_session_path = None;
            self.current_session_id = None;
            self.recompute_context_cache();
            anyhow::bail!(SessionLoadError::OldFormat);
        }

        self.current_session_path = Some(path.to_path_buf());
        if let Some(SessionEntry::Session { id, .. }) = self
            .entries
            .iter()
            .find(|e| matches!(e, SessionEntry::Session { .. }))
        {
            self.current_session_id = Some(id.clone());
        }
        self.recompute_context_cache();

        Ok(self.entries.clone())
    }

    /// Append a message entry to the session.
    ///
    /// # Errors
    ///
    /// - File I/O errors when appending to the session file on disk.
    pub fn append_message(
        &mut self,
        parent_id: Option<String>,
        message: AgentMessage,
    ) -> anyhow::Result<String> {
        let entry = SessionEntry::new_message(parent_id, message);
        let id = entry.id();
        self.entries.push(entry.clone());
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.append_entry_to_disk(&entry, path)?;
        }
        #[cfg(debug_assertions)]
        {
            let fresh = build_context_from_entries(&self.entries);
            debug_assert_eq!(
                estimate_tokens_from_messages(&fresh, &self.cached_estimator),
                self.cached_context_tokens,
                "context cache must be recomputed on append_message"
            );
        };
        Ok(id)
    }

    /// Append a display-only entry (hook box, skill-activation banner).
    ///
    /// Display entries never enter the main LLM context, so the context
    /// cache is unchanged by this append (the `debug_assert` below verifies
    /// that).
    ///
    /// # Errors
    ///
    /// - File I/O errors when appending to the session file on disk.
    pub fn append_display(
        &mut self,
        parent_id: Option<String>,
        kind: DisplayKind,
    ) -> anyhow::Result<String> {
        let entry = SessionEntry::new_display(parent_id, kind);
        let id = entry.id();
        self.entries.push(entry.clone());
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.append_entry_to_disk(&entry, path)?;
        }
        #[cfg(debug_assertions)]
        {
            let fresh = build_context_from_entries(&self.entries);
            debug_assert_eq!(
                estimate_tokens_from_messages(&fresh, &self.cached_estimator),
                self.cached_context_tokens,
                "display entries must not change the main context cache"
            );
        };
        Ok(id)
    }

    /// Append a subagent-transcript message entry (tagged with the parent
    /// `agent` tool call's `tool_call_id`).
    ///
    /// Subagent entries are display-only — they never enter the main LLM
    /// context, so the context cache is unchanged by this append (the
    /// `debug_assert` below verifies that).
    ///
    /// # Errors
    ///
    /// - File I/O errors when appending to the session file on disk.
    pub fn append_subagent_message(
        &mut self,
        subagent_id: &str,
        parent_id: Option<String>,
        message: AgentMessage,
    ) -> anyhow::Result<String> {
        let entry = SessionEntry::new_subagent_message(subagent_id.to_string(), parent_id, message);
        let id = entry.id();
        self.entries.push(entry.clone());
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.append_entry_to_disk(&entry, path)?;
        }
        #[cfg(debug_assertions)]
        {
            let fresh = build_context_from_entries(&self.entries);
            debug_assert_eq!(
                estimate_tokens_from_messages(&fresh, &self.cached_estimator),
                self.cached_context_tokens,
                "subagent entries must not change the main context cache"
            );
        };
        Ok(id)
    }

    /// Append any entry to the session.
    ///
    /// # Errors
    ///
    /// - File I/O errors when appending to the session file on disk.
    pub fn append_entry(&mut self, entry: SessionEntry) -> anyhow::Result<String> {
        let id = entry.id();
        self.entries.push(entry.clone());
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.append_entry_to_disk(&entry, path)?;
        }
        #[cfg(debug_assertions)]
        {
            let fresh = build_context_from_entries(&self.entries);
            debug_assert_eq!(
                estimate_tokens_from_messages(&fresh, &self.cached_estimator),
                self.cached_context_tokens,
                "context cache must be recomputed on append_entry"
            );
        };
        Ok(id)
    }

    /// Get all entries.
    #[must_use]
    pub fn entries(&self) -> &[SessionEntry] {
        &self.entries
    }

    /// Build context messages by walking entries.
    /// Injects compaction summaries and skips entries before the cut point.
    #[must_use]
    pub fn build_context(&self) -> Vec<AgentMessage> {
        build_context_from_entries(&self.entries)
    }

    /// Cached calibrated estimator for the current session.
    ///
    /// Recomputed eagerly at every context mutation (see the struct docs),
    /// so this is a copy, not a walk. The calibration base includes the
    /// cached system prompt's char count (H3).
    #[must_use]
    pub fn cached_estimator(&self) -> TokenEstimator {
        self.cached_estimator
    }

    /// Cached token estimate of the built context (no system overhead).
    #[must_use]
    pub fn cached_context_tokens(&self) -> u32 {
        self.cached_context_tokens
    }

    /// The last system prompt built by `build_context_with_system`.
    ///
    /// Empty until the first turn builds one; refreshed at every turn start.
    #[must_use]
    pub fn cached_system_prompt(&self) -> &str {
        &self.cached_system_prompt
    }

    /// Cached token estimate of the system prompt (incl. role label).
    #[must_use]
    pub fn cached_system_tokens(&self) -> u32 {
        self.cached_system_tokens
    }

    /// Store a freshly built system prompt in the cache.
    ///
    /// Called by `build_context_with_system` at every turn start so the
    /// per-frame status-bar path never re-reads AGENTS.md from disk.
    pub fn set_system_prompt(&mut self, prompt: String) {
        self.cached_system_prompt = prompt;
        self.cached_system_tokens = self
            .cached_estimator
            .estimate_tokens("system")
            .saturating_add(
                self.cached_estimator
                    .estimate_tokens(&self.cached_system_prompt),
            );
    }

    /// System prompt tokens, building and caching the prompt on first use.
    ///
    /// The disk read happens only when the cache is empty (before the first
    /// turn); every later call — including the per-frame status-bar path —
    /// returns the cached value.
    #[must_use]
    pub fn system_prompt_tokens(&mut self, cwd: &Path, skills: &[crate::skills::Skill]) -> u32 {
        if self.cached_system_prompt.is_empty() {
            let (prompt, _) = crate::agent::build_system_prompt_with_agents_md(cwd, skills);
            self.set_system_prompt(prompt);
        }
        self.cached_system_tokens
    }

    /// Recompute the cached estimator and context tokens from the entries.
    ///
    /// The only writer of the context cache. Called from exactly the
    /// context-mutation points: `append_message`, `append_entry`,
    /// `apply_compaction`, and session load/new/resume.
    fn recompute_context_cache(&mut self) {
        let context = build_context_from_entries(&self.entries);
        let est =
            TokenEstimator::from_messages_with_system(&context, self.cached_system_prompt.len());
        self.cached_estimator = est;
        self.cached_context_tokens = estimate_tokens_from_messages(&context, &est);
        if !self.cached_system_prompt.is_empty() {
            self.cached_system_tokens = est
                .estimate_tokens("system")
                .saturating_add(est.estimate_tokens(&self.cached_system_prompt));
        }
    }

    /// Get the last entry ID (for parent chaining).
    ///
    /// Entries whose `id()` is empty (e.g. `Custom` snapshots) are skipped so
    /// the chain never records `Some("")` — that sentinel collides with the
    /// compact-all marker in `first_kept_entry_id` (L-3).
    #[must_use]
    pub fn last_entry_id(&self) -> Option<String> {
        self.entries
            .iter()
            .rev()
            .map(super::entry::SessionEntry::id)
            .find(|id| !id.is_empty())
    }

    /// Drop a trailing unanswered user message, if the session ends
    /// with one (a turn killed before the agent replied, e.g. by the
    /// headless wall-clock deadline). Returns whether an entry was
    /// dropped. Only a main-conversation [`AgentMessage::User`]
    /// message counts; subagent transcripts and answered turns are
    /// left untouched.
    ///
    /// # Errors
    ///
    /// - I/O errors when rewriting the session file to disk.
    pub fn drop_trailing_user_message(&mut self) -> anyhow::Result<bool> {
        let is_trailing_user = matches!(
            self.entries.last(),
            Some(SessionEntry::Message {
                message: super::entry::AgentMessage::User { .. },
                subagent_id: None,
                ..
            })
        );
        if !is_trailing_user {
            return Ok(false);
        }
        let dropped = self.entries.pop();
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path
            && let Err(e) = self.rewrite_session_file(path)
        {
            // Roll the pop back so memory and disk stay consistent:
            // a diverged store would append the next user message
            // after the one still on disk.
            if let Some(entry) = dropped {
                self.entries.push(entry);
                self.recompute_context_cache();
            }
            return Err(e);
        }
        Ok(true)
    }

    /// Get the model name from the session header.
    #[must_use]
    pub fn model_name(&self) -> Option<String> {
        self.entries.iter().find_map(|e| {
            if let SessionEntry::Session { model, .. } = e {
                Some(model.clone())
            } else {
                None
            }
        })
    }

    /// Estimate current context token count from the session entries.
    ///
    /// Returns the cached estimate of `build_context()` output (recomputed
    /// at every context mutation) — no walk, no clone.
    ///
    /// This does NOT include system prompt, AGENTS.md, or skills overhead.
    /// Use `estimate_context_tokens()` for a more accurate estimate that includes
    /// system overhead and actual LLM usage data when available.
    #[must_use]
    pub fn estimate_token_count(&self) -> u32 {
        self.cached_context_tokens
    }

    /// Estimate total context tokens including system overhead.
    ///
    /// Prefers actual LLM usage data from the last Assistant message (most accurate).
    /// Falls back to character estimates + `system_overhead_tokens`.
    ///
    /// Subagent entries are excluded — the subagent's context is separate and
    /// its usage must not leak into the main context percentage.
    ///
    /// `system_overhead_tokens` should include system prompt, AGENTS.md, skills, etc.
    #[must_use]
    pub fn estimate_context_tokens(&self, system_overhead_tokens: u32) -> u32 {
        // Try to get actual usage from the last Assistant message
        for entry in self.entries.iter().rev() {
            if let SessionEntry::Message {
                message: AgentMessage::Assistant { usage, .. },
                subagent_id: None,
                ..
            } = entry
                && let Some(u) = usage.as_ref()
            {
                // prompt_tokens from the LLM = actual context size
                return u.prompt_tokens;
            }
        }

        // Fallback: cached character estimates + system overhead
        self.cached_context_tokens
            .saturating_add(system_overhead_tokens)
    }

    /// Last real usage from the most recent Assistant message, if any.
    ///
    /// Returns `(prompt_tokens, completion_tokens)`. `prompt_tokens` is the
    /// actual context size at that request (see
    /// [`Self::estimate_context_tokens`]). Returns `None` when the session
    /// has no Assistant message with recorded usage. Subagent entries are
    /// excluded (separate context).
    #[must_use]
    pub fn last_request_usage(&self) -> Option<(u32, u32)> {
        for entry in self.entries.iter().rev() {
            if let SessionEntry::Message {
                message: AgentMessage::Assistant { usage, .. },
                subagent_id: None,
                ..
            } = entry
                && let Some(u) = usage.as_ref()
            {
                return Some((u.prompt_tokens, u.completion_tokens));
            }
        }
        None
    }

    /// Cumulative token usage matching the live status-bar counter.
    ///
    /// Returns `(input, output)`. The input side is the parent's max prompt
    /// plus the sum of each subagent's max prompt: the live counter
    /// (`App::accumulate_usage_into`) telescopes each stream's deltas to that
    /// stream's max, and subagents stream separately, so the totals add per
    /// stream. Output is the sum of all completion tokens (parent +
    /// subagents). Subagent entries are included: their tokens are real cost
    /// even though they live in a separate context.
    ///
    /// Known limitation: after a parent compaction the pre-compaction
    /// messages survive in the file but their `usage` is cleared (see
    /// `apply_compaction`), so this recompute cannot reconstruct the
    /// earlier segments from entry usage alone. The same segment-vs-max
    /// divergence applies to a compacted subagent's stream (its messages
    /// survive the rewrite, but the recompute cannot reconstruct the
    /// segment boundary), and reasoning-only completions are emitted live
    /// but never persisted, so they are missing here. A compaction always
    /// appends a usage snapshot, and resume prefers it — this path is only
    /// reached when no snapshot exists.
    #[must_use]
    pub fn cumulative_usage(&self) -> (u32, u32) {
        let mut parent_max_prompt: u32 = 0;
        let mut subagent_maxes: std::collections::BTreeMap<&str, u32> =
            std::collections::BTreeMap::new();
        let mut output: u32 = 0;
        for entry in &self.entries {
            if let SessionEntry::Message {
                message: AgentMessage::Assistant { usage, .. },
                subagent_id,
                ..
            } = entry
                && let Some(u) = usage.as_ref()
            {
                match subagent_id {
                    None => parent_max_prompt = parent_max_prompt.max(u.prompt_tokens),
                    Some(id) => {
                        let slot = subagent_maxes.entry(id.as_str()).or_insert(0);
                        *slot = (*slot).max(u.prompt_tokens);
                    }
                }
                output += u.completion_tokens;
            }
        }
        let input = parent_max_prompt.saturating_add(subagent_maxes.values().sum::<u32>());
        (input, output)
    }

    /// List all sessions in the sessions directory, sorted by last activity
    /// (newest first), then by header timestamp descending.
    ///
    /// # Errors
    ///
    /// - File I/O errors when reading the sessions directory.
    pub fn list_sessions(&self) -> anyhow::Result<Vec<SessionMeta>> {
        let mut sessions = Vec::new();

        if !self.sessions_dir.exists() {
            return Ok(sessions);
        }

        let entries: Vec<fs::DirEntry> = fs::read_dir(&self.sessions_dir)
            .context("Failed to read sessions dir")?
            .filter_map(std::result::Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
            .collect();

        for dir_entry in entries {
            let path = dir_entry.path();
            let content = match fs::read_to_string(&path) {
                Ok(c) => c,
                Err(_) => continue,
            };

            let mut lines = content.lines().filter(|l| !l.trim().is_empty());

            // Parse header
            let header_line = match lines.next() {
                Some(l) => l,
                None => continue,
            };
            let (id, header_timestamp, cwd, model, context_window) =
                match serde_json::from_str::<SessionEntry>(header_line) {
                    Ok(SessionEntry::Session {
                        id,
                        timestamp,
                        cwd,
                        model,
                        context_window,
                        ..
                    }) => (id, timestamp, cwd, model, context_window),
                    _ => continue,
                };

            // Find first message, count messages, and track last activity
            // (the maximum `Message` timestamp, any role).
            let mut first_message = String::new();
            let mut first_message_captured = false;
            let mut message_count = 0u32;
            let mut last_activity: Option<(DateTime<FixedOffset>, String)> = None;
            for line in lines {
                match serde_json::from_str::<SessionEntry>(line.trim()) {
                    Ok(SessionEntry::Message {
                        timestamp, message, ..
                    }) => {
                        message_count += 1;
                        if !first_message_captured
                            && let AgentMessage::User {
                                content,
                                reprompt: false,
                                ..
                            } = &message
                        {
                            first_message = extract_first_message(content);
                            first_message_captured = true;
                        }
                        if let Ok(parsed) = DateTime::parse_from_rfc3339(&timestamp) {
                            let is_newest = last_activity
                                .as_ref()
                                .is_none_or(|(best, _)| parsed > *best);
                            if is_newest {
                                last_activity = Some((parsed, timestamp.clone()));
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }

            sessions.push(SessionMeta {
                id,
                timestamp: header_timestamp.clone(),
                last_activity: last_activity
                    .map(|(_, timestamp)| timestamp)
                    .unwrap_or(header_timestamp),
                cwd,
                model,
                context_window,
                first_message,
                message_count,
                path,
            });
        }

        sessions.sort_by(|a, b| {
            b.last_activity
                .cmp(&a.last_activity)
                .then_with(|| b.timestamp.cmp(&a.timestamp))
                .then_with(|| b.id.cmp(&a.id))
        });

        Ok(sessions)
    }

    /// Append a serialized entry to the session file with fsync.
    fn append_entry_to_disk(&self, entry: &SessionEntry, path: &Path) -> io::Result<()> {
        let json = serde_json::to_string(entry)?;
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    }

    /// Write a new session header with exclusive create.
    ///
    /// Returns an error instead of truncating when `path` appeared
    /// between the existence check and this write.
    fn write_header_new(&self, entry: &SessionEntry, path: &Path) -> io::Result<()> {
        let json = serde_json::to_string(entry)?;
        let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    }

    /// Save a token rate snapshot to the current session.
    pub fn save_token_rate(&mut self, entry: TokenRateEntry) {
        let path = match &self.current_session_path {
            Some(p) => p,
            None => return,
        };
        // Log instead of panicking: a serialization failure here must never
        // take down the TUI (review L-21).
        let data = match serde_json::to_value(&entry) {
            Ok(data) => data,
            Err(e) => {
                tracing::warn!(error = %e, "TokenRateEntry serialization failed; entry skipped");
                return;
            }
        };
        let custom_entry = SessionEntry::new_custom("token-rate".into(), data);
        self.entries.push(custom_entry.clone());
        // Log persistence failures instead of swallowing them (review L-21).
        if let Err(e) = self.append_entry_to_disk(&custom_entry, path) {
            tracing::debug!(error = %e, "Failed to persist token-rate entry");
        }
    }

    /// Sum all token-rate entries in the current session.
    /// Returns (`total_tokens`, `total_seconds`) for tracker restoration.
    #[must_use]
    pub fn total_token_rate(&self) -> (u32, f64) {
        let mut total_tokens: u32 = 0;
        let mut total_seconds: f64 = 0.0;
        for entry in &self.entries {
            if let SessionEntry::Custom { custom_type, data } = entry
                && custom_type == "token-rate"
                && let Ok(rate) = serde_json::from_value::<TokenRateEntry>(data.clone())
            {
                total_tokens += rate.tokens;
                total_seconds += rate.seconds;
            }
        }
        (total_tokens, total_seconds)
    }

    /// Append a usage snapshot of the live counter's exact state.
    ///
    /// Written at turn end and at compaction boundaries, so resume restores
    /// the status-bar counters without a recompute.
    ///
    /// Best-effort: a write failure is logged and never blocks the turn
    /// (same posture as every other session append).
    pub fn append_usage_snapshot(&mut self, snapshot: UsageSnapshot) {
        let path = match &self.current_session_path {
            Some(p) => p,
            None => return,
        };
        let data = match serde_json::to_value(snapshot) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Failed to serialize usage snapshot: {e}");
                return;
            }
        };
        let entry = SessionEntry::new_custom(USAGE_SNAPSHOT_TYPE.to_string(), data);
        self.entries.push(entry.clone());
        if let Err(e) = self.append_entry_to_disk(&entry, path) {
            tracing::warn!("Failed to append usage snapshot: {e}");
        }
    }

    /// The newest usage snapshot in the session, if any.
    ///
    /// Used on resume to restore the status-bar counters exactly; `None`
    /// when no snapshot exists (e.g. a loop cut dropped the tail), in which
    /// case the caller falls back to the recompute.
    #[must_use]
    pub fn latest_usage_snapshot(&self) -> Option<UsageSnapshot> {
        self.entries.iter().rev().find_map(|entry| {
            if let SessionEntry::Custom { custom_type, data } = entry
                && custom_type == USAGE_SNAPSHOT_TYPE
                && let Ok(snapshot) = serde_json::from_value::<UsageSnapshot>(data.clone())
            {
                return Some(snapshot);
            }
            None
        })
    }

    /// Save a compaction entry and rebuild in-memory state, preserving
    /// all existing entries: the compaction entry is inserted at
    /// `cut_index` and the history before it is kept (display only —
    /// `build_context_from_entries` honours only the last compaction).
    /// `cut_index` is clamped into the live window
    /// (`find_live_start..=entries.len()`): cutting before the previous
    /// compaction's `first_kept_entry_id` would insert the new entry
    /// before the one consumers anchor on, leaving it unhonoured.
    /// Returns (`tokens_before`, `tokens_after`, `messages_removed`).
    ///
    /// # Errors
    ///
    /// - I/O errors when rewriting the session file to disk.
    pub fn apply_compaction(
        &mut self,
        summary: String,
        cut_index: usize,
        tokens_before: u32,
    ) -> anyhow::Result<(u32, u32, u32)> {
        // The live window being compacted: only its messages are
        // "removed" — history before the last compaction was already
        // summarized and must not be recounted.
        let live_start = super::compaction::vcc::find_live_start(&self.entries);
        // Keep the header first; a cut past the end means compact-all
        // (the empty-string sentinel below restarts the live window
        // right after the compaction entry — orphan recovery).
        let cut_index = cut_index.clamp(live_start.max(1), self.entries.len().max(1));
        // Find the ID of the first entry to keep.
        let first_kept_id = match self.entries.get(cut_index) {
            Some(e) => e.id(),
            None => String::new(),
        };
        let messages_removed = self
            .entries
            .iter()
            .skip(live_start)
            .take(cut_index.saturating_sub(live_start))
            .filter(|e| matches!(e, SessionEntry::Message { .. }))
            .count() as u32;
        // Recount guard: the slice is empty (and the range valid)
        // when `cut_index` clamps to the live window start, so only
        // assert when the window is non-degenerate.
        if live_start <= cut_index && cut_index <= self.entries.len() {
            debug_assert_eq!(
                messages_removed as usize,
                self.entries[live_start..cut_index]
                    .iter()
                    .filter(|e| matches!(e, SessionEntry::Message { .. }))
                    .count(),
                "persisted messages_removed must match the live-window recount"
            );
        }
        // Parent is the entry immediately before the insertion point
        // (append metadata only — no consumer traverses the chain).
        let parent_id = cut_index
            .checked_sub(1)
            .and_then(|idx| self.entries.get(idx))
            .map(SessionEntry::id);
        // Build compaction entry (the removed-message count is persisted
        // so the reloaded notice shows the real number — L-6).
        let compaction_entry = SessionEntry::new_compaction_with_count(
            parent_id,
            summary.clone(),
            first_kept_id.clone(),
            tokens_before,
            messages_removed,
        );
        let compaction_id = compaction_entry.id();

        // Preserve every entry, clearing usage data from all main
        // Assistant messages to prevent stale prompt_tokens from
        // causing double compaction (estimate_context_tokens prefers
        // usage data). Subagent-tagged messages are excluded: their
        // usage is real cost that `cumulative_usage` intentionally
        // includes, and the double-compaction guard already filters
        // them (review L-3).
        let mut new_entries: Vec<SessionEntry> = self
            .entries
            .iter()
            .cloned()
            .map(|mut entry| {
                if let SessionEntry::Message {
                    message: AgentMessage::Assistant { usage, .. },
                    subagent_id: None,
                    ..
                } = &mut entry
                {
                    *usage = None;
                }
                entry
            })
            .collect();
        new_entries.insert(cut_index.min(new_entries.len()), compaction_entry);

        // Rewrite session file
        self.entries = new_entries;
        self.recompute_context_cache();
        let tokens_after = self.estimate_token_count();

        // Persist the savings (M-1): the reloaded notice must show the same
        // number as the live one (`tokens_before - tokens_after`), not the
        // raw pre-compaction count. Match the entry by id — older compaction
        // entries may sit in the kept tail.
        if let Some(SessionEntry::Compaction { tokens_saved, .. }) =
            self.entries.iter_mut().find(|e| e.id() == compaction_id)
        {
            *tokens_saved = tokens_before.saturating_sub(tokens_after);
        }

        if let Some(ref path) = self.current_session_path {
            self.rewrite_session_file(path)?;
        }

        debug_assert!(
            messages_removed <= self.entries.len() as u32,
            "persisted messages_removed must not exceed the entry count"
        );
        Ok((tokens_before, tokens_after, messages_removed))
    }

    /// Cut a degenerate loop out of the session: drop entries from `cut_index`
    /// to the end and append a `loop-recovery` marker recording the cut.
    ///
    /// `cut_index` is an index into [`Self::entries`] (the session header is
    /// entry 0). The entry at `cut_index` is the assistant message that first
    /// issued the repeated call, so everything from it on (the loop) is
    /// removed; the pre-loop work and the last user message are preserved.
    /// The marker is a [`SessionEntry::Custom`] (metadata only, invisible to
    /// context rebuild) so the cut is auditable in the JSONL.
    ///
    /// Returns the number of `Message` entries removed.
    ///
    /// # Errors
    ///
    /// - I/O errors when rewriting the session file to disk.
    ///
    /// # Panics
    ///
    /// In debug builds, panics if `cut_index` is 0 (the session header must
    /// survive a cut); release builds clamp to 1. An index exceeding the
    /// entry list length is clamped to the list length in both build modes.
    pub fn apply_loop_cut(
        &mut self,
        cut_index: usize,
        tool_name: &str,
        args_preview: &str,
        count: usize,
    ) -> anyhow::Result<u32> {
        // The session header is entry 0 and must always survive a cut
        // (review L-26/L-5): clamp in release, assert in debug so a future
        // caller passing 0 is caught in tests and safe in production. The
        // upper bound guards against a stale/larger-than-entries index
        // (review L-4/pass-6) — slicing beyond the list would panic.
        debug_assert!(
            cut_index >= 1,
            "loop cut must never drop the session header"
        );
        let cut_index = cut_index.clamp(1, self.entries.len().max(1));
        let messages_before = self
            .entries
            .iter()
            .filter(|e| matches!(e, SessionEntry::Message { .. }))
            .count();

        // Keep everything strictly before the cut, then append the marker.
        // Clear usage data from kept Assistant messages to prevent stale
        // prompt_tokens from skewing `estimate_context_tokens` after the cut
        // (mirrors `apply_compaction`; review L-18). Subagent-tagged messages
        // are excluded — their usage is real cost the guard already filters.
        let mut new_entries: Vec<SessionEntry> = self.entries[..cut_index]
            .iter()
            .cloned()
            .map(|mut entry| {
                if let SessionEntry::Message {
                    message: AgentMessage::Assistant { usage, .. },
                    subagent_id: None,
                    ..
                } = &mut entry
                {
                    *usage = None;
                }
                entry
            })
            .collect();
        let messages_kept = new_entries
            .iter()
            .filter(|e| matches!(e, SessionEntry::Message { .. }))
            .count();

        let marker = SessionEntry::new_custom(
            "loop-recovery".to_string(),
            serde_json::json!({
                "tool_name": tool_name,
                "args_preview": args_preview,
                "count": count,
                "messages_removed": messages_before.saturating_sub(messages_kept),
            }),
        );
        new_entries.push(marker);

        self.entries = new_entries;
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.rewrite_session_file(path)?;
        }

        Ok((messages_before.saturating_sub(messages_kept)) as u32)
    }

    /// Strip images from the session (`strip_images_after_view` workaround).
    ///
    /// Tool images are stripped by ID (ID-matched), using the same transform
    /// as the agent loop's live-context strip
    /// ([`crate::agent::strip_images_from_tool`]), so session and live context
    /// stay byte-identical. Rewrites the session file (atomic); no-op when
    /// nothing carries images.
    ///
    /// # Errors
    ///
    /// - I/O errors when rewriting the session file to disk.
    pub fn strip_tool_images(&mut self, tool_call_ids: &[String]) -> anyhow::Result<()> {
        let mut changed = false;
        for entry in &mut self.entries {
            let SessionEntry::Message { message, .. } = entry else {
                continue;
            };
            let AgentMessage::Tool {
                tool_call_id,
                images,
                ..
            } = message
            else {
                continue;
            };
            if !images.is_empty() && tool_call_ids.iter().any(|id| id == tool_call_id) {
                *message = crate::agent::strip_images_from_tool(message);
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.rewrite_session_file(path)
        } else {
            Ok(())
        }
    }

    /// Apply a subagent-transcript compaction: insert a tagged compaction
    /// entry at the cut point, keeping the subagent's complete history.
    ///
    /// `cut_index` is relative to the subagent's own entry group (the
    /// contiguous block of entries tagged with `subagent_id`), not to the
    /// whole session. Unlike the main path, pre-cut entries are *kept* (R-11:
    /// the session file is the complete record for post-hoc analysis) and
    /// usage data is *not* cleared — subagent entries are excluded from the
    /// main-context compaction guard, and the data is the point.
    ///
    /// The main context cache is unaffected (subagent entries never enter it)
    /// but is recomputed for the `debug_assert` invariant.
    ///
    /// Returns (`tokens_before`, `tokens_after`, `messages_removed`) where
    /// `messages_removed` is 0 (nothing is removed) and `tokens_after` is
    /// the subagent's own post-compaction context estimate (the kept tail's
    /// messages — subagent entries never enter the main context).
    ///
    /// # Errors
    ///
    /// - The subagent id is not present in the session entries.
    /// - I/O errors when rewriting the session file to disk.
    pub fn apply_subagent_compaction(
        &mut self,
        subagent_id: &str,
        summary: String,
        cut_index: usize,
        tokens_before: u32,
    ) -> anyhow::Result<(u32, u32, u32)> {
        let (start, end) = self
            .subagent_entry_range(subagent_id)
            .with_context(|| format!("subagent {subagent_id} not found in session"))?;
        let group = &self.entries[start..end];

        // First kept entry id (sentinel when compact-all), relative to the group.
        let first_kept_id = match group.get(cut_index) {
            Some(e) => e.id(),
            None => String::new(),
        };

        // Parent = the entry immediately before the subagent block (the main
        // entry preceding the transcript), keeping the id chain valid.
        let parent_id = self
            .entries
            .get(start.saturating_sub(1))
            .map(SessionEntry::id);
        let compaction_entry = SessionEntry::new_subagent_compaction(
            subagent_id.to_string(),
            parent_id,
            summary,
            first_kept_id,
            tokens_before,
        );

        // Keep the full group and insert the compaction entry at the cut
        // point: everything before the cut is preserved (R-11), usage data
        // untouched.
        let cut = cut_index.min(group.len());
        let mut kept: Vec<SessionEntry> = Vec::with_capacity(group.len() + 1);
        kept.extend_from_slice(&group[..cut]);
        kept.push(compaction_entry);
        kept.extend_from_slice(&group[cut..]);

        let messages_removed = 0u32;
        // The subagent's own post-compaction estimate: the POST-CUT tail's
        // messages only (the pre-cut history is preserved for the record but
        // is not part of the subagent's post-compaction context — M-2).
        let tail_messages: Vec<AgentMessage> = group[cut..]
            .iter()
            .filter_map(|e| {
                if let SessionEntry::Message { message, .. } = e {
                    Some(message.clone())
                } else {
                    None
                }
            })
            .collect();
        let tokens_after =
            estimate_tokens_from_messages(&tail_messages, &TokenEstimator::default());

        let mut new_entries =
            Vec::with_capacity(start + kept.len() + (self.entries.len().saturating_sub(end)));
        new_entries.extend_from_slice(&self.entries[..start]);
        new_entries.extend(kept);
        new_entries.extend_from_slice(&self.entries[end..]);

        self.entries = new_entries;
        self.recompute_context_cache();
        if let Some(ref path) = self.current_session_path {
            self.rewrite_session_file(path)?;
        }
        Ok((tokens_before, tokens_after, messages_removed))
    }

    /// Get the subagent's grouped entries (the contiguous block tagged with
    /// `subagent_id`). Used by the TUI to run the subagent's own compaction
    /// on its transcript (the group-relative cut is applied by
    /// [`Self::apply_subagent_compaction`]).
    #[must_use]
    pub fn subagent_entries(&self, subagent_id: &str) -> &[SessionEntry] {
        match self.subagent_entry_range(subagent_id) {
            Some((start, end)) => &self.entries[start..end],
            None => &[],
        }
    }

    /// Locate the contiguous entry block tagged with `subagent_id`.
    ///
    /// Returns `(start, end)` exclusive bounds into [`Self::entries`].
    /// Subagent entries are appended sequentially during the subagent's run,
    /// so they form one contiguous block; the first untagged entry after the
    /// block's start ends it (a later second subagent block is never part of
    /// the first).
    fn subagent_entry_range(&self, subagent_id: &str) -> Option<(usize, usize)> {
        let start = self
            .entries
            .iter()
            .position(|e| e.subagent_id() == Some(subagent_id))?;
        let end = self.entries[start..]
            .iter()
            .position(|e| e.subagent_id() != Some(subagent_id))
            .map(|i| start + i)
            .unwrap_or(self.entries.len());
        Some((start, end))
    }

    /// Rewrite the entire session file from memory.
    ///
    /// Writes to a temp file in the same directory, fsyncs, then renames over
    /// the original, so a crash leaves either the old or the new file, never
    /// a truncated one.
    ///
    /// # Errors
    ///
    /// - Serialization errors for any entry (a partially rewritten file must
    ///   not be written).
    /// - I/O errors when creating, writing, syncing, or renaming the file.
    fn rewrite_session_file(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let mut content = String::new();
        for entry in &self.entries {
            let json = serde_json::to_string(entry)
                .with_context(|| "serializing session entry for rewrite")?;
            content.push_str(&json);
            content.push('\n');
        }
        let tmp_path = path.with_extension("jsonl.tmp");
        let file = std::fs::File::create(&tmp_path)
            .with_context(|| format!("creating temp file {}", tmp_path.display()))?;
        let mut writer = std::io::BufWriter::new(file);
        writer.write_all(content.as_bytes())?;
        writer.flush()?;
        writer.into_inner()?.sync_all()?;
        std::fs::rename(&tmp_path, path)
            .with_context(|| format!("renaming {} over {}", tmp_path.display(), path.display()))?;
        // Best-effort directory fsync: without it the rename itself may not
        // be durable across power loss (review L-23).
        if let Some(dir) = path.parent()
            && let Ok(dir_file) = std::fs::File::open(dir)
        {
            let _ = dir_file.sync_all();
        }
        Ok(())
    }
}
