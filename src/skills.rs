//! Agent Skills — discovery, parsing, and system-prompt injection.
//!
//! Skills are self-contained capability packages discovered from two locations:
//!
//! 1. **Global**: `~/.config/respondami/skills/`
//! 2. **Project**: `.respondami/skills/`
//!
//! Each skill is a directory containing a `SKILL.md` file with YAML frontmatter.
//! Project-level skills take priority over global skills on name collision.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::hooks::{HookEvent, HookKind, NativeHookFn};

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

/// Where a skill was loaded from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SkillSource {
    /// `~/.config/respondami/skills/`
    Global,
    /// `.respondami/skills/`
    Project,
    /// Compiled into the binary (`src/embedded_skills/`)
    Embedded,
}

impl std::fmt::Display for SkillSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkillSource::Global => write!(f, "global"),
            SkillSource::Project => write!(f, "project"),
            SkillSource::Embedded => write!(f, "embedded"),
        }
    }
}

/// A hook declared in a skill's `SKILL.md` frontmatter.
///
/// Fires only while the skill is active. `matcher` is an optional
/// case-insensitive regex over the tool name (`PreToolUse`/`PostToolUse`
/// only); it keeps unmodified copied skills correct — a hook declared for
/// `Write|Edit` must not fire on `Read`.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillHook {
    /// The lifecycle event this hook fires on.
    pub event: HookEvent,
    /// The shell command to execute (run via `bash -c`).
    /// Empty for `Native` hooks.
    pub command: String,
    /// Optional tool-name regex filter (`PreToolUse`/`PostToolUse` only).
    pub matcher: Option<String>,
    /// The kind of hook (`Command` or `Native`).
    pub kind: HookKind,
    /// The native function (for `Native` hooks only).
    pub native_fn: Option<NativeHookFn>,
    /// Arguments to the native function (for `Native` hooks only).
    pub native_args: Vec<String>,
}

/// A discovered and parsed skill.
#[derive(Debug, Clone)]
pub struct Skill {
    /// Skill name (from frontmatter or directory name).
    pub name: String,
    /// Skill description (from frontmatter).
    pub description: String,
    /// License (from frontmatter, optional).
    pub license: Option<String>,
    /// Arbitrary metadata (from frontmatter, optional).
    pub metadata: HashMap<String, String>,
    /// Hooks declared in the frontmatter `hooks:` block.
    pub hooks: Vec<SkillHook>,
    /// Absolute path to the `SKILL.md` file.
    /// For embedded skills, this is a synthetic path under the binary's
    /// embedded-skills root (used for `SKILL_DIR` and display).
    pub file_path: PathBuf,
    /// Parent directory of `SKILL.md` (the `SKILL_DIR` value).
    pub base_dir: PathBuf,
    /// Where the skill was loaded from.
    pub source: SkillSource,
    /// The body of the skill (frontmatter stripped). For embedded skills this
    /// is set at compile time via `include_str!`; for file-based skills it is
    /// `None` and read from disk on demand via [`Skill::body`].
    pub embedded_body: Option<String>,
}

impl Skill {
    /// Return the skill body (frontmatter stripped).
    ///
    /// For embedded skills, returns the compile-time body. For file-based
    /// skills, reads the `SKILL.md` from disk. `None` only when a file-based
    /// skill's file cannot be read.
    #[must_use]
    pub fn body(&self) -> Option<String> {
        if let Some(body) = &self.embedded_body {
            return Some(body.clone());
        }
        skill_body(&self.file_path)
    }
}

/// Diagnostics from skill loading (warnings, collisions).
#[derive(Debug, Clone)]
pub struct SkillDiagnostic {
    pub level: DiagnosticLevel,
    pub message: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiagnosticLevel {
    Warning,
    Collision,
}

impl std::fmt::Display for DiagnosticLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiagnosticLevel::Warning => write!(f, "warning"),
            DiagnosticLevel::Collision => write!(f, "collision"),
        }
    }
}

// ---------------------------------------------------------------------------
// Frontmatter parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub(crate) struct SkillFrontmatter {
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) license: Option<String>,
    #[serde(default)]
    pub(crate) metadata: Option<HashMap<String, String>>,
}

/// One matcher group under a `hooks.<Event>` list entry.
#[derive(Debug, Deserialize)]
pub(crate) struct SkillHookGroup {
    /// Optional tool-name regex (`PreToolUse`/`PostToolUse` only).
    #[serde(default)]
    pub(crate) matcher: Option<String>,
    /// The hook commands in this group.
    #[serde(default)]
    pub(crate) hooks: Vec<SkillHookCommand>,
}

/// One hook command entry (`type` + `command` for shell hooks, or `type: native`
/// + `fn` + `args` for native hooks).
#[derive(Debug, Deserialize)]
pub(crate) struct SkillHookCommand {
    /// `command` or `native`; anything else is a warning + skipped entry.
    #[serde(default, rename = "type")]
    pub(crate) hook_type: Option<String>,
    /// The shell command to execute (for `command` type).
    #[serde(default)]
    pub(crate) command: Option<String>,
    /// The native function name (for `native` type).
    ///
    /// `fn` is a Rust keyword, so the field is `fn_name`; the rename keeps the
    /// YAML key as `fn` (noyalib's struct deserializer drops un-renamed `fn`
    /// keys).
    #[serde(default, rename = "fn")]
    pub(crate) fn_name: Option<String>,
    /// Arguments to the native function (for `native` type).
    #[serde(default)]
    pub(crate) args: Vec<String>,
}

/// Parse YAML frontmatter from the beginning of a file.
///
/// Returns `Some((frontmatter, raw_yaml))` if a valid `--- ... ---` block is
/// found at the start of the file, `None` otherwise. The raw YAML block is
/// returned so callers (e.g. `parse_hooks_field`) can re-parse it without a
/// second scan of the file content.
pub(crate) fn parse_frontmatter(content: &str) -> Option<(SkillFrontmatter, String)> {
    parse_frontmatter_result(content).ok().flatten()
}

/// Parse the frontmatter block, distinguishing a YAML parse error from a
/// missing frontmatter block. Returns `Err(yaml_error_string)` when the
/// frontmatter block exists but cannot be parsed.
pub(crate) fn parse_frontmatter_result(
    content: &str,
) -> Result<Option<(SkillFrontmatter, String)>, String> {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return Ok(None);
    }
    let after_first = &trimmed[3..];
    let end = after_first
        .find("---")
        .ok_or("unterminated frontmatter block")?;
    let yaml_block = after_first[..end].trim();
    if yaml_block.is_empty() {
        return Ok(Some((SkillFrontmatter::default(), String::new())));
    }
    noyalib::from_str(yaml_block)
        .map(|fm| Some((fm, yaml_block.to_string())))
        .map_err(|e| e.to_string())
}

/// Read a `SKILL.md` file and return its body (frontmatter stripped).
///
/// `None` only when the file cannot be read. A file without a
/// `--- ... ---` frontmatter block is returned as-is (trimmed), matching
/// the `unwrap_or(&content)` behavior of the former inline extraction.
#[must_use]
pub fn skill_body(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    Some(extract_body(&content))
}

/// Extract the body (frontmatter stripped) from a skill's content.
///
/// A content without a `--- ... ---` frontmatter block is returned as-is
/// (trimmed). Shared by file-based [`skill_body`] and embedded skills.
fn extract_body(content: &str) -> String {
    let trimmed = content.trim_start();
    let after_first = trimmed.strip_prefix("---");
    let end = after_first.and_then(|a| a.find("---"));
    let body: &str = match (after_first, end) {
        (Some(a), Some(e)) => &a[e + 3..],
        _ => trimmed,
    };
    body.trim().to_string()
}

/// Parse a native function name from frontmatter into a `NativeHookFn`.
///
/// Returns `None` for unknown names — callers should warn and skip the
/// entry rather than fail the whole load.
#[must_use]
pub(crate) fn native_fn_from_name(name: &str) -> Option<NativeHookFn> {
    match name {
        "emit_file" => Some(NativeHookFn::EmitFile),
        "enforce_planning_update" => Some(NativeHookFn::EnforcePlanningUpdate),
        "gate_stop" => Some(NativeHookFn::GateStop),
        "inject_plan" => Some(NativeHookFn::InjectPlan),
        _ => None,
    }
}

/// Parse the `hooks:` field from a raw frontmatter YAML block.
///
/// Parsed in a separate pass over the raw YAML so a malformed `hooks:` field
/// never takes down the rest of the frontmatter: the skill loads without
/// hooks and a warning is returned for the caller to surface as a
/// `SkillDiagnostic`.
///
/// Unknown events and non-`command` types are warnings with the entry
/// skipped — a malformed hook never fails skill loading.
pub(crate) fn parse_hooks_field(yaml_block: &str) -> (Vec<SkillHook>, Vec<String>) {
    let value: noyalib::Value = match noyalib::from_str(yaml_block) {
        Ok(v) => v,
        Err(_) => return (Vec::new(), vec![]),
    };
    let Some(hooks_node) = value.get("hooks") else {
        return (Vec::new(), vec![]);
    };

    let groups: HashMap<String, Vec<SkillHookGroup>> = match noyalib::from_value(hooks_node) {
        Ok(g) => g,
        Err(e) => {
            return (Vec::new(), vec![format!("malformed hooks field: {e}")]);
        }
    };

    // Unknown event names become warnings (sorted for deterministic output).
    let mut unknown: Vec<&String> = groups
        .keys()
        .filter(|name| HookEvent::from_name(name).is_none())
        .collect();
    unknown.sort();

    let mut hooks = Vec::new();
    let mut warnings: Vec<String> = unknown
        .into_iter()
        .map(|name| format!("unknown hook event \"{name}\""))
        .collect();

    // Iterate events in canonical order so the resulting hook order is
    // deterministic (independent of `HashMap` iteration order).
    for event in HookEvent::all() {
        let event_name = event.as_dir_name();
        let Some(group_list) = groups.get(event_name) else {
            continue;
        };
        for group in group_list {
            for entry in &group.hooks {
                match entry.hook_type.as_deref() {
                    Some("command") => {
                        let Some(command) = entry.command.clone().filter(|c| !c.trim().is_empty())
                        else {
                            warnings.push(format!("hook for {event_name}: missing command"));
                            continue;
                        };
                        hooks.push(SkillHook {
                            event: *event,
                            command,
                            matcher: group.matcher.clone(),
                            kind: HookKind::Command,
                            native_fn: None,
                            native_args: Vec::new(),
                        });
                    }
                    Some("native") => {
                        let Some(fn_name) = entry.fn_name.clone() else {
                            warnings.push(format!("hook for {event_name}: native hook missing fn"));
                            continue;
                        };
                        let Some(native_fn) = native_fn_from_name(&fn_name) else {
                            warnings.push(format!(
                                "hook for {event_name}: unknown native fn \"{fn_name}\""
                            ));
                            continue;
                        };
                        hooks.push(SkillHook {
                            event: *event,
                            command: String::new(),
                            matcher: group.matcher.clone(),
                            kind: HookKind::Native,
                            native_fn: Some(native_fn),
                            native_args: entry.args.clone(),
                        });
                    }
                    _ => {
                        warnings.push(format!(
                            "hook for {event_name}: type must be \"command\" or \"native\""
                        ));
                    }
                }
            }
        }
    }
    (hooks, warnings)
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Validate a skill name. Returns warnings (not errors).
pub(crate) fn validate_name(name: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    if name.is_empty() {
        warnings.push("name is empty".to_string());
        return warnings;
    }
    if name.len() > 64 {
        warnings.push(format!("name exceeds 64 characters ({} chars)", name.len()));
    }
    if name.starts_with('-') || name.ends_with('-') {
        warnings.push("name starts or ends with a hyphen".to_string());
    }
    if name.contains("--") {
        warnings.push("name contains consecutive hyphens".to_string());
    }
    for c in name.chars() {
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            warnings.push(format!("name contains invalid character '{c}'"));
            break;
        }
    }
    warnings
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse a single `SKILL.md` file.
pub(crate) fn parse_skill(
    file_path: &Path,
    source: SkillSource,
) -> Result<(Skill, Vec<SkillDiagnostic>), std::io::Error> {
    let content = fs::read_to_string(file_path)?;
    let base_dir = file_path.parent().unwrap_or(file_path).to_path_buf();

    let mut diagnostics = Vec::new();
    let absolute_path = file_path
        .canonicalize()
        .unwrap_or_else(|_| file_path.to_path_buf());

    let frontmatter = match parse_frontmatter_result(&content) {
        Ok(fm) => fm,
        Err(yaml_err) => {
            // Review L-28: distinguish a YAML parse error from missing frontmatter.
            diagnostics.push(SkillDiagnostic {
                level: DiagnosticLevel::Warning,
                message: format!("malformed frontmatter: {yaml_err}"),
                path: absolute_path.clone(),
            });
            None
        }
    };

    // Parse the hooks field in a separate pass so a malformed `hooks:` block
    // never discards the rest of the frontmatter. The raw YAML block comes
    // from `parse_frontmatter` (no second scan of the content).
    let (hooks, hook_warnings) = match &frontmatter {
        Some((_, yaml_block)) => parse_hooks_field(yaml_block),
        None => (Vec::new(), Vec::new()),
    };
    for w in hook_warnings {
        diagnostics.push(SkillDiagnostic {
            level: DiagnosticLevel::Warning,
            message: w,
            path: absolute_path.clone(),
        });
    }

    // Determine name: frontmatter > directory name
    let dir_name = base_dir.file_name().map_or_else(
        || "unknown".to_string(),
        |n| n.to_string_lossy().to_string(),
    );

    let name = match &frontmatter {
        Some((fm, _)) => fm.name.clone().unwrap_or_else(|| dir_name.clone()),
        None => dir_name.clone(),
    };

    // Name validation warnings
    let name_warnings = validate_name(&name);
    for w in name_warnings {
        diagnostics.push(SkillDiagnostic {
            level: DiagnosticLevel::Warning,
            message: format!("name \"{name}\": {w}"),
            path: absolute_path.clone(),
        });
    }

    // Name mismatch warning: spec requires name == directory name
    if let Some((fm, _)) = &frontmatter
        && let Some(ref fm_name) = fm.name
        && *fm_name != dir_name
    {
        diagnostics.push(SkillDiagnostic {
            level: DiagnosticLevel::Warning,
            message: format!("name \"{fm_name}\" does not match directory name \"{dir_name}\""),
            path: absolute_path.clone(),
        });
    }

    // Description is required
    let description = match &frontmatter {
        Some((fm, _)) => fm.description.clone(),
        None => None,
    };

    let description = match description {
        Some(desc) if !desc.trim().is_empty() => desc.trim().to_string(),
        _ => {
            return Ok((
                Skill {
                    name,
                    description: String::new(),
                    license: None,
                    metadata: HashMap::new(),
                    hooks,
                    file_path: absolute_path,
                    base_dir,
                    source,
                    embedded_body: None,
                },
                diagnostics,
            ));
        }
    };

    // Check description length
    if description.len() > 1024 {
        diagnostics.push(SkillDiagnostic {
            level: DiagnosticLevel::Warning,
            message: format!(
                "description exceeds 1024 characters ({} chars)",
                description.len()
            ),
            path: absolute_path.clone(),
        });
    }

    // Extract license and metadata
    let license = match &frontmatter {
        Some((fm, _)) => fm.license.clone(),
        None => None,
    };

    let metadata = match &frontmatter {
        Some((fm, _)) => fm.metadata.clone().unwrap_or_default(),
        None => HashMap::new(),
    };

    Ok((
        Skill {
            name,
            description,
            license,
            metadata,
            hooks,
            file_path: absolute_path,
            base_dir,
            source,
            embedded_body: None,
        },
        diagnostics,
    ))
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Scan a directory for `SKILL.md` files.
///
/// Looks at immediate subdirectories of `dir` for a `SKILL.md` file in each.
/// A flat `SKILL.md` directly in `dir` is not supported.
pub(crate) fn load_skills_from_dir(
    dir: &Path,
    source: SkillSource,
) -> Vec<(Skill, Vec<SkillDiagnostic>)> {
    let mut results = Vec::new();

    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return results, // Directory doesn't exist or can't be read
    };

    for entry in entries.flatten() {
        let path = entry.path();

        // Check if this is a subdirectory — look for SKILL.md inside it
        if path.is_dir() {
            let skill_md = path.join("SKILL.md");
            if skill_md.is_file() {
                match parse_skill(&skill_md, source) {
                    Ok((skill, diags)) => {
                        if skill.description.is_empty() {
                            let mut warn_diags = diags;
                            warn_diags.push(SkillDiagnostic {
                                level: DiagnosticLevel::Warning,
                                message: format!(
                                    "skipping skill \"{}\": missing or empty description",
                                    skill.name
                                ),
                                path: skill.file_path.clone(),
                            });
                            results.push((skill, warn_diags));
                        } else {
                            results.push((skill, diags));
                        }
                    }
                    Err(e) => {
                        results.push((
                            Skill {
                                name: path.file_name().map_or_else(
                                    || "unknown".to_string(),
                                    |n| n.to_string_lossy().to_string(),
                                ),
                                description: String::new(),
                                license: None,
                                metadata: HashMap::new(),
                                hooks: Vec::new(),
                                file_path: skill_md.clone(),
                                base_dir: path.clone(),
                                source,
                                embedded_body: None,
                            },
                            vec![SkillDiagnostic {
                                level: DiagnosticLevel::Warning,
                                message: format!("failed to parse: {e}"),
                                path: skill_md,
                            }],
                        ));
                    }
                }
            }
        }
    }

    results
}

// ---------------------------------------------------------------------------
// Embedded skills
// ---------------------------------------------------------------------------

/// The embedded skills, compiled into the binary via `include_str!`.
///
/// These are the first-class workflow skills for `sdd` mode. They are always
/// loaded and take priority over user/project skills on name collision (R-12).
#[must_use]
pub fn embedded_skills() -> Vec<Skill> {
    const REFINE_TEMPLATE: &str = include_str!("embedded_skills/refine/DESIGN_TEMPLATE.md");
    const RAW: &[(&str, &str)] = &[
        ("refine", include_str!("embedded_skills/refine/SKILL.md")),
        (
            "implement",
            include_str!("embedded_skills/implement/SKILL.md"),
        ),
        ("review", include_str!("embedded_skills/review/SKILL.md")),
        ("commit", include_str!("embedded_skills/commit/SKILL.md")),
        (
            "agents-md",
            include_str!("embedded_skills/agents-md/SKILL.md"),
        ),
    ];
    RAW.iter()
        .map(|(name, content)| {
            let expanded = expand_includes(content, &[("DESIGN_TEMPLATE.md", REFINE_TEMPLATE)]);
            parse_embedded_skill(name, &expanded)
        })
        // Same empty-description gate as directory-loaded skills
        // (see `load_skills_from_dir`).
        .filter(|skill| !skill.description.is_empty())
        .collect()
}

/// Replace `{{include:FILENAME}}` markers with the matching file's content.
///
/// Each marker must appear on its own line; the marker line is replaced by
/// the file body. Content without any marker is returned byte-identical; a
/// marker line with an unknown filename is kept verbatim (the surrounding
/// lines may gain a trailing newline from the line-based reconstruction).
pub(crate) fn expand_includes(content: &str, files: &[(&str, &str)]) -> String {
    // Short-circuit: content without any marker is returned byte-identical.
    if !content.contains("{{include:") {
        return content.to_string();
    }
    let mut result = String::with_capacity(content.len());
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("{{include:")
            .and_then(|r| r.strip_suffix("}}"))
        {
            if let Some((_, body)) = files.iter().find(|(name, _)| *name == rest.trim()) {
                result.push_str(body);
                if !body.ends_with('\n') {
                    result.push('\n');
                }
            } else {
                result.push_str(line);
                result.push('\n');
            }
        } else {
            result.push_str(line);
            result.push('\n');
        }
    }
    result
}

/// Parse an embedded skill from a compile-time string.
///
/// The body is captured at compile time (`embedded_body`), so the skill is
/// self-contained and never reads from disk. A synthetic `file_path` under
/// `embedded/<name>/` is used for `SKILL_DIR` and display.
fn parse_embedded_skill(name: &str, content: &str) -> Skill {
    let (frontmatter, hooks) = match parse_frontmatter(content) {
        Some((fm, yaml_block)) => {
            let (hooks, _warnings) = parse_hooks_field(&yaml_block);
            (fm, hooks)
        }
        None => (SkillFrontmatter::default(), Vec::new()),
    };

    let base_dir = PathBuf::from(format!("embedded/{name}"));
    let file_path = base_dir.join("SKILL.md");

    Skill {
        name: frontmatter.name.clone().unwrap_or_else(|| name.to_string()),
        description: frontmatter.description.clone().unwrap_or_default(),
        license: frontmatter.license.clone(),
        metadata: frontmatter.metadata.clone().unwrap_or_default(),
        hooks,
        file_path,
        base_dir,
        source: SkillSource::Embedded,
        embedded_body: Some(extract_body(content)),
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Load skills from all configured locations.
///
/// Skills are merged with the collision rule (R-12): priority is
/// embedded > project > user. On a name collision the higher-priority skill
/// keeps the canonical name and the lower-priority skill is renamed with its
/// source suffix (`-project`/`-user`), applied recursively until the name is
/// free. No skill is ever silently dropped; a collision diagnostic is emitted
/// for each rename. Returns `(skills, diagnostics)`; skills with empty
/// descriptions are excluded from the returned vec but diagnostics are kept.
#[must_use]
pub fn load_skills(config_dir: &Path, cwd: &Path) -> (Vec<Skill>, Vec<SkillDiagnostic>) {
    merge_skills(
        embedded_skills(),
        Some(&config_dir.join("skills")),
        &cwd.join(".respondami").join("skills"),
    )
}

/// Load embedded and project-local skills only, skipping user-global skills.
///
/// Same merge and collision rules as [`load_skills`], minus the global
/// (`<config_dir>/skills`) source. Used by headless runs with `--no-global`
/// so a benchmark exercise cannot be influenced by the host user's skills.
#[must_use]
pub fn load_skills_local(cwd: &Path) -> (Vec<Skill>, Vec<SkillDiagnostic>) {
    merge_skills(
        embedded_skills(),
        None,
        &cwd.join(".respondami").join("skills"),
    )
}

/// Merge embedded, project, and (optionally) global skills in priority
/// order, applying the R-12 collision rule.
fn merge_skills(
    embedded: Vec<Skill>,
    global_dir: Option<&Path>,
    project_dir: &Path,
) -> (Vec<Skill>, Vec<SkillDiagnostic>) {
    let global_results = global_dir
        .map(|dir| load_skills_from_dir(dir, SkillSource::Global))
        .unwrap_or_default();
    let project_results = load_skills_from_dir(project_dir, SkillSource::Project);

    let mut all_diagnostics: Vec<SkillDiagnostic> = Vec::new();

    // Collect all parse diagnostics (embedded skills are compile-time and
    // never produce parse diagnostics).
    for (_, diags) in &global_results {
        all_diagnostics.extend(diags.iter().cloned());
    }
    for (_, diags) in &project_results {
        all_diagnostics.extend(diags.iter().cloned());
    }

    // Insert in priority order: embedded, project, global (user). The
    // higher-priority skill is inserted first and keeps its name; a
    // lower-priority skill that collides is renamed (R-12).
    let ordered: Vec<&Skill> = embedded
        .iter()
        .chain(
            project_results
                .iter()
                .filter(|(s, _)| !s.description.is_empty())
                .map(|(s, _)| s),
        )
        .chain(
            global_results
                .iter()
                .filter(|(s, _)| !s.description.is_empty())
                .map(|(s, _)| s),
        )
        .collect();

    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut skills: Vec<Skill> = Vec::new();

    for skill in &ordered {
        let final_name = resolve_collision(&skill.name, skill.source, &taken);
        if final_name != skill.name {
            all_diagnostics.push(SkillDiagnostic {
                level: DiagnosticLevel::Collision,
                message: format!(
                    "{} skill \"{}\" renamed to \"{}\" (name collision)",
                    skill.source, skill.name, final_name
                ),
                path: skill.file_path.clone(),
            });
        }
        taken.insert(final_name.clone());
        let mut renamed = (*skill).clone();
        renamed.name = final_name;
        skills.push(renamed);
    }

    // Sort by name for deterministic order
    skills.sort_by(|a, b| a.name.cmp(&b.name));

    (skills, all_diagnostics)
}

/// Resolve a skill name collision by re-applying the source suffix until the
/// name is free (R-12). The suffix is applied recursively: `foo` →
/// `foo-project` → `foo-project-project`, and so on.
fn resolve_collision(
    name: &str,
    source: SkillSource,
    taken: &std::collections::HashSet<String>,
) -> String {
    if !taken.contains(name) {
        return name.to_string();
    }
    let suffix = match source {
        SkillSource::Project => "project",
        SkillSource::Global => "user",
        SkillSource::Embedded => "embedded",
    };
    let mut candidate = format!("{name}-{suffix}");
    while taken.contains(&candidate) {
        candidate = format!("{candidate}-{suffix}");
    }
    candidate
}

/// Format skills as an XML block for the system prompt.
///
/// Returns an empty string if no skills exist.
#[must_use]
pub fn format_skills_for_prompt(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }

    let mut xml = String::from(
        "\n\nThe following skills provide specialized instructions for specific tasks.\n\
         You MUST follow a skill's instructions whenever the skill is active — whether\
         you activated it with `activate_skill` or the system pre-activated it.\n\
         When the user asks you to use a skill, call `activate_skill` with the skill name first.\n\
         Do not follow a skill's instructions until the skill is active.\n\
         When a skill file references a relative path, resolve it against the skill\n\
         directory (parent of SKILL.md / dirname of the path) and use that absolute\n\
         path in tool commands.\n\n\
         <available_skills>",
    );

    for skill in skills {
        xml.push_str(&format!(
            "\n  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>",
            xml_escape(&skill.name),
            xml_escape(&skill.description),
            xml_escape(&skill.file_path.display().to_string()),
        ));
    }

    xml.push_str("\n</available_skills>");
    xml
}

/// Escape special XML characters in a string.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
