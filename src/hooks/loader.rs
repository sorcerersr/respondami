//! Hook loading from directory-based scripts.
//!
//! Hooks are shell scripts discovered from two locations:
//! 1. **Global**: `~/.config/respondami/hooks/`
//! 2. **Project**: `.respondami/hooks/`

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use regex::Regex;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// The six hook events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    Stop,
    PreCompact,
    PostCompact,
}

impl std::fmt::Display for HookEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HookEvent::UserPromptSubmit => write!(f, "UserPromptSubmit"),
            HookEvent::PreToolUse => write!(f, "PreToolUse"),
            HookEvent::PostToolUse => write!(f, "PostToolUse"),
            HookEvent::Stop => write!(f, "Stop"),
            HookEvent::PreCompact => write!(f, "PreCompact"),
            HookEvent::PostCompact => write!(f, "PostCompact"),
        }
    }
}

impl HookEvent {
    /// Directory name for directory-based hooks (e.g., "`PreToolUse`").
    #[must_use]
    pub fn as_dir_name(&self) -> &'static str {
        match self {
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::Stop => "Stop",
            HookEvent::PreCompact => "PreCompact",
            HookEvent::PostCompact => "PostCompact",
        }
    }

    /// All possible hook events.
    #[must_use]
    pub fn all() -> &'static [HookEvent] {
        &[
            HookEvent::UserPromptSubmit,
            HookEvent::PreToolUse,
            HookEvent::PostToolUse,
            HookEvent::Stop,
            HookEvent::PreCompact,
            HookEvent::PostCompact,
        ]
    }

    /// Parse an event name (e.g. from skill frontmatter) into a `HookEvent`.
    ///
    /// Returns `None` for unknown names — callers should warn and skip the
    /// entry rather than fail the whole load.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "UserPromptSubmit" => Some(Self::UserPromptSubmit),
            "PreToolUse" => Some(Self::PreToolUse),
            "PostToolUse" => Some(Self::PostToolUse),
            "Stop" => Some(Self::Stop),
            "PreCompact" => Some(Self::PreCompact),
            "PostCompact" => Some(Self::PostCompact),
            _ => None,
        }
    }
}

/// Where a hook was loaded from.
#[derive(Debug, Clone, PartialEq)]
pub enum HookSource {
    /// From `~/.config/respondami/hooks/`.
    Global,
    /// From `.respondami/hooks/`.
    Project,
    /// From an embedded skill (compiled into the binary).
    Embedded,
}

impl std::fmt::Display for HookSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HookSource::Global => write!(f, "global"),
            HookSource::Project => write!(f, "project"),
            HookSource::Embedded => write!(f, "embedded"),
        }
    }
}

/// The kind of a hook.
///
/// `Command` hooks run a shell command via `bash -c`. `Native` hooks dispatch
/// to an in-process function (no shell), selected by [`NativeHookFn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// A shell command (run via `bash -c`).
    Command,
    /// A native function (dispatched in-process, no shell).
    Native,
}

/// A native hook function (in-process, no shell).
///
/// `EmitFile` is generic (re-emits a file, marker-wrapped). The remaining
/// variants are planning-specific and dispatch into the planning module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHookFn {
    /// Emit a file's content (marker-wrapped) to stdout. Args: file path(s).
    EmitFile,
    /// Enforce the Planning Update Rule (planning, `PreToolUse`).
    EnforcePlanningUpdate,
    /// Gate the stop on plan completion (planning, Stop).
    GateStop,
    /// Inject the plan into the compaction summary (planning, `PreCompact`).
    InjectPlan,
}

/// Tool-name matcher for skill hooks (`PreToolUse`/`PostToolUse` only).
///
/// A non-matching tool skips the hook entirely (no shell spawn, no TUI
/// entry). Directory-based hooks always use [`ToolMatcher::All`].
#[derive(Debug, Clone)]
pub enum ToolMatcher {
    /// No matcher (or `*`/empty) — fires for every tool.
    All,
    /// The matcher regex failed to compile at registration — never fires.
    /// Safer than firing for the wrong tools.
    Never,
    /// Compiled case-insensitive regex over the tool name.
    Match(Regex),
}

impl ToolMatcher {
    /// Returns `true` if the hook should fire for the given tool name.
    #[must_use]
    pub fn matches(&self, tool_name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Never => false,
            Self::Match(re) => re.is_match(tool_name),
        }
    }
}

/// A hook definition.
#[derive(Debug, Clone)]
pub struct Hook {
    /// The event this hook fires on.
    pub event: HookEvent,
    /// The hook name (script filename; skill hooks are tagged `<skill>:<name>`).
    pub name: String,
    /// The shell command to execute (config/skill hooks; `bash -c` form).
    /// Empty for `Native` hooks.
    pub command: String,
    /// Script path to spawn directly as `bash <script>` without a shell
    /// (directory hooks only). The path is passed as a single argument, so
    /// it may contain spaces or quotes without breaking the spawn.
    pub script: Option<PathBuf>,
    /// Where this hook was loaded from.
    pub source: HookSource,
    /// Name of the skill defining this hook (skill hooks only).
    pub skill_name: Option<String>,
    /// Directory containing the skill's `SKILL.md` (skill hooks only).
    pub skill_dir: Option<PathBuf>,
    /// Tool-name filter (skill hooks only; `All` for directory hooks).
    pub matcher: ToolMatcher,
    /// The kind of hook (`Command` or `Native`).
    pub kind: HookKind,
    /// The native function (for `Native` hooks only).
    pub native_fn: Option<NativeHookFn>,
    /// Arguments to the native function (for `Native` hooks only).
    pub native_args: Vec<String>,
}

/// Registry of all active hooks, indexed by event.
#[derive(Debug, Clone, Default)]
pub struct HookRegistry {
    /// Hooks grouped by event type.
    hooks: HashMap<HookEvent, Vec<Hook>>,
}

impl HookRegistry {
    /// Create a new empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            hooks: HashMap::new(),
        }
    }

    /// Get hooks for a given event.
    #[must_use]
    pub fn hooks(&self, event: HookEvent) -> &[Hook] {
        self.hooks
            .get(&event)
            .map(std::vec::Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Add a hook to the registry.
    pub fn add(&mut self, hook: Hook) {
        self.hooks.entry(hook.event).or_default().push(hook);
    }

    /// Remove all hooks registered by a skill.
    ///
    /// Matches on the `skill_name` field, the stable registration key
    /// (display names are tagged `<skill>:<script>`). Directory hooks
    /// (`skill_name: None`) are never removed. A no-op when the skill
    /// has no registered hooks.
    pub fn remove_skill_hooks(&mut self, skill_name: &str) {
        for hooks in self.hooks.values_mut() {
            hooks.retain(|h| h.skill_name.as_deref() != Some(skill_name));
        }
    }

    /// Check if any hooks are registered for a given event.
    #[must_use]
    pub fn has_hooks(&self, event: HookEvent) -> bool {
        self.hooks.get(&event).is_some_and(|v| !v.is_empty())
    }

    /// Total number of hooks across all events.
    #[must_use]
    pub fn total_count(&self) -> usize {
        self.hooks.values().map(std::vec::Vec::len).sum()
    }
}

// ---------------------------------------------------------------------------
// Directory-based hook loading
// ---------------------------------------------------------------------------

/// Load hooks from a directory structure like:
/// ```text
/// hooks/
/// ├── UserPromptSubmit/
/// │   └── inject-plan.sh
/// ├── PreToolUse/
/// │   └── security-check.sh
/// └── ...
/// ```
pub async fn load_directory_hooks(base_dir: &Path, source: HookSource) -> Vec<Hook> {
    let hooks_dir = base_dir.join("hooks");
    if !hooks_dir.is_dir() {
        return Vec::new();
    }

    let mut hooks = Vec::new();

    // Iterate over each event directory
    for event in HookEvent::all() {
        let event_dir = hooks_dir.join(event.as_dir_name());
        if !event_dir.is_dir() {
            continue;
        }

        // List all executable files in the event directory
        let entries = match fs::read_dir(&event_dir) {
            Ok(entries) => entries,
            Err(e) => {
                tracing::warn!(
                    "Failed to read hook directory {}: {}",
                    event_dir.display(),
                    e
                );
                continue;
            }
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }

            // Check if file is executable (Unix) or has a supported extension
            let is_executable = is_executable_file(&path);
            if !is_executable {
                // Review pass 4, L-4: a `.zsh`/`.ps1` file without the exec bit
                // was accepted before the bash-only extension list (pass 3 M-1);
                // surface the drop so an upgraded user notices a missing guardrail.
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if ext == "zsh" || ext == "ps1" {
                    tracing::warn!(
                        "Hook file {} has extension .{ext} but is not executable — skipping (only bash scripts are supported; set the exec bit or rename to .sh)",
                        path.display()
                    );
                }
                continue;
            }

            // Review pass 9, M-1: an executable file with a foreign extension
            // (not `.sh`/`.bash`/none) is accepted via the Unix exec bit, but
            // the executor runs every directory hook as `bash <path>`. A
            // `.zsh` script that parses under `bash -n` but uses zsh-specific
            // features may fail at runtime with exit 2 — a false veto the
            // syntax gate can't catch. Warn so the user knows the script is
            // being run under bash (rejecting would break hooks that happen to
            // be bash-compatible).
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !ext.is_empty() && ext != "sh" && ext != "bash" {
                tracing::warn!(
                    "Hook file {} is executable but has extension .{ext} — the executor runs it through bash; zsh/PowerShell-specific features may misbehave or trigger a false veto (rename to .sh or run under the intended interpreter)",
                    path.display()
                );
            }

            // Syntax-check the script before accepting it (H-4): a script that
            // fails `bash -n` would exit 2 at runtime — the same code the hook
            // protocol reads as "blocked" — turning one typo into a hard veto
            // on every firing. Skip + warn instead.
            if !script_parses(&path).await {
                tracing::warn!(
                    "Hook script {} failed `bash -n` syntax check — skipping",
                    path.display()
                );
                continue;
            }

            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }

            hooks.push(Hook {
                event: *event,
                name: name.clone(),
                command: format!("bash {}", path.display()),
                script: Some(path),
                source: source.clone(),
                skill_name: None,
                skill_dir: None,
                matcher: ToolMatcher::All,
                kind: HookKind::Command,
                native_fn: None,
                native_args: Vec::new(),
            });
        }
    }

    // Sort hooks within each event by name for deterministic order
    hooks.sort_by(|a, b| a.name.cmp(&b.name));

    hooks
}

/// Check if a file is executable (Unix permission or supported extension).
///
/// The extension list is deliberately bash-only: the executor runs every
/// directory hook as `bash <path>`, so accepting `.zsh`/`.ps1` here would
/// admit scripts the executor cannot run (review pass 3, M-1). Files with
/// the Unix executable bit are still accepted regardless of extension —
/// the `bash -n` discovery gate then rejects ones bash can't parse.
fn is_executable_file(path: &Path) -> bool {
    // Check file extension for common shell scripts
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext == "sh" || ext == "bash" {
        return true;
    }

    // Check Unix executable permission
    #[cfg(unix)]
    {
        if let Ok(metadata) = std::fs::metadata(path) {
            use std::os::unix::fs::PermissionsExt;
            return metadata.permissions().mode() & 0o111 != 0;
        }
    }
    false
}

/// Cache of `bash -n` verdicts keyed by path, value = (`mtime`, `parses_ok`).
///
/// Avoids re-spawning bash on every registry rebuild (review pass 4, M-1):
/// `/new`, `/reload_hooks`, session resume, and turn rollback all call
/// `load_directory_hooks`, and the TUI event loop runs on a tokio worker
/// (`#[tokio::main]`), so a blocking spawn per file would stall the executor
/// on every rebuild. Unchanged files hit the cache; only edited files re-spawn.
static SYNTAX_CACHE: Mutex<Option<HashMap<PathBuf, (SystemTime, bool)>>> = Mutex::new(None);

/// Parse-only syntax check via `bash -n` (H-4).
///
/// Returns `true` when the script parses cleanly under bash. A non-zero exit
/// means the script would fail at runtime with bash's own exit code 2 — the
/// hook protocol's "blocked" code — so such scripts are rejected at discovery
/// instead of becoming false vetoes. Parse-only: the script never executes.
///
/// A spawn failure (bash missing / broken PATH) is *not* a syntax failure:
/// it logs a distinct warning and accepts the script, deferring to the
/// runtime downgrade (R-2) rather than silently dropping every hook. The
/// fail-open verdict is NOT cached (review pass 5, L-2) so a transient
/// environment failure re-checks on the next rebuild.
///
/// Verdicts are cached per (path, mtime) so repeated rebuilds of unchanged
/// files skip the spawn (review pass 4, M-1). The spawn itself runs on the
/// blocking pool via `spawn_blocking` so it never stalls the tokio worker
/// (review pass 5, M-2). The mtime-tick window (a file edited within the same
/// mtime granularity reuses the stale verdict) is accepted as negligible.
async fn script_parses(path: &Path) -> bool {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();

    // Cache hit: same file, same mtime → reuse the verdict, no spawn.
    if let Some(mtime) = mtime
        && let Ok(cache) = SYNTAX_CACHE.lock()
        && let Some(cache) = cache.as_ref()
        && let Some((cached_mtime, verdict)) = cache.get(path)
        && *cached_mtime == mtime
    {
        return *verdict;
    }

    let path_owned = path.to_path_buf();
    let verdict = tokio::task::spawn_blocking(move || {
        match std::process::Command::new("bash")
            .arg("-n")
            .arg(&path_owned)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            Ok(status) => Some(status.success()),
            Err(e) => {
                tracing::warn!(
                    "Could not run `bash -n` on {} ({e}) — accepting script, deferring to runtime check",
                    path_owned.display()
                );
                None // spawn failure: fail-open, but do NOT cache (L-2)
            }
        }
    })
    .await
    // JoinError (runtime shutdown / pool rejection): fail-open, no cache.
    .unwrap_or(None);

    let Some(verdict) = verdict else {
        return true; // spawn failed — accept, defer to runtime
    };

    // Store the verdict keyed by mtime so unchanged files skip the spawn.
    if let Some(mtime) = mtime
        && let Ok(mut cache) = SYNTAX_CACHE.lock()
    {
        cache
            .get_or_insert_with(HashMap::new)
            .insert(path.to_path_buf(), (mtime, verdict));
    }

    verdict
}

// ---------------------------------------------------------------------------
// Combined loading
// ---------------------------------------------------------------------------

/// Load all hooks from directory-based sources.
///
/// Order of priority: project hooks > global hooks.
#[must_use]
pub async fn load_all_hooks(config_dir: &Path, cwd: &Path) -> HookRegistry {
    let mut registry = HookRegistry::new();

    // 1. Load project hooks
    let project_dir = cwd.join(".respondami");
    let project_hooks = load_directory_hooks(&project_dir, HookSource::Project).await;
    for hook in project_hooks {
        registry.add(hook);
    }

    // 2. Load global hooks
    let global_hooks = load_directory_hooks(config_dir, HookSource::Global).await;
    for hook in global_hooks {
        registry.add(hook);
    }

    registry
}
