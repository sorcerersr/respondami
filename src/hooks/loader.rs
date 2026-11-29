//! Hook loading from directory-based scripts.
//!
//! Hooks are shell scripts discovered from two locations:
//! 1. **Global**: `~/.config/respondami/hooks/`
//! 2. **Project**: `.respondami/hooks/`

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// The six hook events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    /// Enforce the 2-Action Rule (planning, `PreToolUse`).
    Enforce2Action,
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
pub fn load_directory_hooks(base_dir: &Path, source: HookSource) -> Vec<Hook> {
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
fn is_executable_file(path: &Path) -> bool {
    // Check file extension for common shell scripts
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext == "sh" || ext == "bash" || ext == "zsh" || ext == "ps1" {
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

// ---------------------------------------------------------------------------
// Combined loading
// ---------------------------------------------------------------------------

/// Load all hooks from directory-based sources.
///
/// Order of priority: project hooks > global hooks.
#[must_use]
pub fn load_all_hooks(config_dir: &Path, cwd: &Path) -> HookRegistry {
    let mut registry = HookRegistry::new();

    // 1. Load project hooks
    let project_dir = cwd.join(".respondami");
    let project_hooks = load_directory_hooks(&project_dir, HookSource::Project);
    for hook in project_hooks {
        registry.add(hook);
    }

    // 2. Load global hooks
    let global_hooks = load_directory_hooks(config_dir, HookSource::Global);
    for hook in global_hooks {
        registry.add(hook);
    }

    registry
}
