//! Application configuration — loading, validation, and schema migration.
//!
//! Reads `config.json` from `~/.config/respondami/`. Handles legacy config
//! migration, provider settings, compaction thresholds, UI display modes, and
//! RTK integration settings.

use anyhow::Context;
use serde::ser::Error;
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::provider::{
    BasaltSettings, LlamaCppSettings, OpenAISettings, ProviderSettings, RustingStrataSettings,
};
use crate::tui::{HookDisplay, ThinkingDisplay, WorkMode};

/// Per-model configuration: the model name plus its context window and
/// vision support. A provider can expose many models; each carries its own
/// `context_window` and `vision` so switching models updates both.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelConfig {
    /// The exact model name sent in requests.
    pub name: String,
    /// The model's context window in tokens.
    pub context_window: u32,
    /// Whether this model supports vision (images). When false, the `read`
    /// tool returns a text note instead of an image attachment.
    pub vision: bool,
}

/// Provider configuration for connecting to an LLM.
///
/// Uses an internally-tagged `settings` enum (`type` discriminator in JSON).
/// Legacy configs (without `type`) are auto-migrated to `llamacpp` on load.
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// Provider-specific settings (url, `api_key`, etc.).
    pub settings: ProviderSettings,
    /// Last-used model; the default for new sessions. Updated by the picker.
    pub active_model: String,
    /// Known models and their per-model config, keyed by `name`.
    pub models: Vec<ModelConfig>,
    /// Workaround for server/provider environments where images in the
    /// conversation interfere with prompt caching. When true, an image is
    /// removed from the context after the model has seen it (a text note is
    /// left in its place; the file can be re-read).
    pub strip_images_after_view: bool,
}

impl ProviderConfig {
    /// Get the provider type name.
    #[must_use]
    pub fn provider_type(&self) -> &str {
        match &self.settings {
            ProviderSettings::OpenAI(_) => "openai",
            ProviderSettings::LlamaCpp(_) => "llamacpp",
            ProviderSettings::RustingStrata(_) => "rustingstrata",
            ProviderSettings::Basalt(_) => "basalt",
        }
    }

    /// Look up a model's config by name. `None` if not in the list.
    #[must_use]
    pub fn model_config(&self, name: &str) -> Option<&ModelConfig> {
        self.models.iter().find(|m| m.name == name)
    }

    /// The active model's config, falling back to the first model.
    #[must_use]
    pub fn active_model_config(&self) -> Option<&ModelConfig> {
        self.model_config(&self.active_model)
            .or_else(|| self.models.first())
    }

    /// The active model's context window (falls back to the first model, then 32768).
    #[must_use]
    pub fn active_context_window(&self) -> u32 {
        self.active_model_config()
            .map(|m| m.context_window)
            .unwrap_or(32768)
    }

    /// The active model's vision flag (falls back to the first model, then true).
    #[must_use]
    pub fn active_vision(&self) -> bool {
        self.active_model_config().map(|m| m.vision).unwrap_or(true)
    }

    /// Resolve a model's `(context_window, vision)` by name, falling back to
    /// the given defaults when the model is not configured (e.g. a newly
    /// discovered model that has not been added to `models` yet).
    #[must_use]
    pub fn model_config_or(&self, name: &str, default_ctx: u32) -> (u32, bool) {
        match self.model_config(name) {
            Some(m) => (m.context_window, m.vision),
            None => (default_ctx, true),
        }
    }
}

impl<'de> Deserialize<'de> for ProviderConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde::de::Error;

        let value = serde_json::Value::deserialize(deserializer)?;
        let obj = value
            .as_object()
            .ok_or_else(|| D::Error::custom("expected provider config object"))?;

        let url = obj
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("http://localhost:8080")
            .to_string();
        let api_key = obj
            .get("api_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let strip_images_after_view = obj
            .get("strip_images_after_view")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        // Determine the provider type and whether a legacy model block is
        // present. A `type: llamacpp`/`rustingstrata` config that still carries
        // a model block (`models`/`active_model`/`model`/`context_window`/`
        // vision`) is legacy and is migrated to `openai`. A bare
        // `llamacpp`/`rustingstrata`/`basalt` config is the new
        // autodetecting provider.
        // A no-type config is the oldest legacy shape and also migrates to
        // `openai`. `vision` counts as a legacy model-block key only for the
        // non-rustingstrata types — for `rustingstrata` it is a native
        // setting (the fallback when vision cannot be auto-detected).
        let provider_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let has_model_block = ["models", "active_model", "model", "context_window"]
            .iter()
            .any(|k| obj.get(*k).is_some())
            || (provider_type != "rustingstrata" && obj.get("vision").is_some());

        let provider_autodetects =
            matches!(provider_type, "llamacpp" | "rustingstrata" | "basalt") && !has_model_block;

        // Build the models list. For the autodetecting providers (`llamacpp`,
        // `rustingstrata`, `basalt`) there is no model block — models are autodetected
        // at runtime, so the list stays empty. For `openai`, prefer the
        // `models` array; fall back to a single legacy `model`/
        // `context_window`/`vision` entry for backward compatibility with
        // pre-multi-model configs.
        let models: Vec<ModelConfig> = if provider_autodetects {
            Vec::new()
        } else if let Some(arr) = obj.get("models").and_then(|v| v.as_array()) {
            arr.iter()
                .filter_map(|m| {
                    let name = m.get("name")?.as_str()?.to_string();
                    if name.is_empty() {
                        return None;
                    }
                    let context_window = m
                        .get("context_window")
                        .and_then(serde_json::Value::as_u64)
                        .map_or(32768, |v| u32::try_from(v).unwrap_or(u32::MAX));
                    let vision = m
                        .get("vision")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true);
                    Some(ModelConfig {
                        name,
                        context_window,
                        vision,
                    })
                })
                .collect()
        } else {
            // Legacy: single top-level model entry.
            let legacy_model = obj
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("llama3.2");
            let legacy_ctx = obj
                .get("context_window")
                .and_then(serde_json::Value::as_u64)
                .map_or(32768, |v| u32::try_from(v).unwrap_or(u32::MAX));
            let legacy_vision = obj
                .get("vision")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true);
            vec![ModelConfig {
                name: legacy_model.to_string(),
                context_window: legacy_ctx,
                vision: legacy_vision,
            }]
        };

        // The active model: prefer the new `active_model` key, fall back to the
        // legacy `model` key, then to the first configured model. For the
        // autodetecting providers this stays empty (resolved at startup from
        // the server's loaded model).
        let active_model = if provider_autodetects {
            String::new()
        } else {
            obj.get("active_model")
                .and_then(|v| v.as_str())
                .or_else(|| obj.get("model").and_then(|v| v.as_str()))
                .map(str::to_string)
                .unwrap_or_else(|| models.first().map(|m| m.name.clone()).unwrap_or_default())
        };

        // Build settings based on `type` field. `llamacpp`/`rustingstrata`/`basalt` with
        // a model block (or no type) migrate to `openai`; a bare
        // `llamacpp`/`rustingstrata`/`basalt` is the autodetecting provider.
        let settings = match obj.get("type").and_then(|v| v.as_str()) {
            Some("anthropic") => {
                // Future: parse AnthropicSettings
                return Err(D::Error::custom("anthropic provider not yet implemented"));
            }
            Some("llamacpp") if provider_autodetects => {
                ProviderSettings::LlamaCpp(LlamaCppSettings { url, api_key })
            }
            Some("rustingstrata") if provider_autodetects => {
                ProviderSettings::RustingStrata(RustingStrataSettings {
                    url,
                    api_key,
                    vision: obj
                        .get("vision")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                })
            }
            Some("basalt") if provider_autodetects => {
                ProviderSettings::Basalt(BasaltSettings { url, api_key })
            }
            Some("openai" | "llamacpp" | "rustingstrata" | "basalt") | None => {
                ProviderSettings::OpenAI(OpenAISettings { url, api_key })
            }
            Some(other) => {
                return Err(D::Error::custom(format!("unknown provider type: {other}")));
            }
        };

        Ok(ProviderConfig {
            settings,
            active_model,
            models,
            strip_images_after_view,
        })
    }
}

impl Serialize for ProviderConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Serialize as a flat object with `type` tag from the settings enum
        let mut map = serde_json::Map::new();
        map.insert(
            "type".to_string(),
            serde_json::Value::String(self.provider_type().to_string()),
        );

        // Add provider-specific fields (all variants carry url + api_key).
        let s_val = match &self.settings {
            ProviderSettings::OpenAI(s) => serde_json::to_value(s),
            ProviderSettings::LlamaCpp(s) => serde_json::to_value(s),
            ProviderSettings::RustingStrata(s) => serde_json::to_value(s),
            ProviderSettings::Basalt(s) => serde_json::to_value(s),
        }
        .map_err(S::Error::custom)?;
        if let Some(obj) = s_val.as_object() {
            for (k, v) in obj {
                map.insert(k.clone(), v.clone());
            }
        }

        // The autodetecting providers (`llamacpp`, `rustingstrata`, `basalt`) discover
        // their models at runtime, so they have no `active_model`/`models` in
        // the config file. The `openai` provider persists them.
        if !self.settings.autodetects_models() {
            map.insert(
                "active_model".to_string(),
                serde_json::Value::String(self.active_model.clone()),
            );
            let models_val = serde_json::to_value(&self.models).map_err(S::Error::custom)?;
            map.insert("models".to_string(), models_val);
        }
        map.insert(
            "strip_images_after_view".to_string(),
            serde_json::Value::Bool(self.strip_images_after_view),
        );

        map.serialize(serializer)
    }
}

/// Compaction mode — selects how a compaction plan is produced.
///
/// `Llm` uses the existing model-based summarization. `Vcc` is the new
/// algorithmic (LLM-free) extraction path and the default on upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionMode {
    /// LLM-based summarization (existing behavior).
    Llm,
    /// Algorithmic extraction, no model call (default).
    Vcc,
}

/// VCC-specific settings. Only read when `CompactionConfig::mode` is `Vcc`.
///
/// Deliberately thin: `smart_keep_tail` and `brief_budget_tokens`. Everything
/// else uses fixed constants ported from the pi-vcc reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VccConfig {
    /// Grow the default `keep:1` tail while it stays small (default true).
    #[serde(default = "default_smart_keep_tail")]
    pub smart_keep_tail: bool,
    /// Token floor for the ranked brief budget (default 1100).
    #[serde(default = "default_brief_budget_tokens")]
    pub brief_budget_tokens: u32,
}

impl Default for VccConfig {
    fn default() -> Self {
        Self {
            smart_keep_tail: default_smart_keep_tail(),
            brief_budget_tokens: default_brief_budget_tokens(),
        }
    }
}

/// Compaction settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionConfig {
    #[serde(default = "default_compaction_enabled")]
    pub enabled: bool,
    /// Which strategy produces the plan. Defaults to `vcc` on upgrade.
    #[serde(default = "default_compaction_mode")]
    pub mode: CompactionMode,
    #[serde(default = "default_reserve_tokens")]
    pub reserve_tokens: u32,
    #[serde(default = "default_keep_recent_tokens")]
    pub keep_recent_tokens: u32,
    /// VCC-specific settings (only used when `mode` is `Vcc`).
    #[serde(default)]
    pub vcc: VccConfig,
}

/// UI display configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    #[serde(default)]
    pub thinking_display: ThinkingDisplay,
    #[serde(default = "default_thinking_max_lines")]
    pub thinking_max_lines: usize,
    /// Default expanded state for tool call output.
    /// When false, tool calls show tail view (last N lines).
    /// When true, tool calls show full output.
    #[serde(default = "default_tool_output_expanded")]
    pub tool_output_expanded: bool,
    /// Display mode for hook messages.
    #[serde(default)]
    pub hook_display: HookDisplay,
    /// Show hidden files (dotfiles, dotdirs) in the file autocomplete popup.
    #[serde(default = "default_file_show_hidden")]
    pub file_show_hidden: bool,
    /// Gitignore-style patterns whose matches remain visible in the file
    /// autocomplete popup even when covered by the project `.gitignore` or
    /// excluded by binary-file detection. The 1 MB size cap and hard-excluded
    /// directories still apply. The config file value replaces this default
    /// wholesale.
    #[serde(default = "default_file_always_visible")]
    pub file_always_visible: Vec<String>,
    /// Display name of the active theme (built-in or user theme).
    /// `None` (or an unresolvable name) selects the `default` theme.
    #[serde(default)]
    pub theme: Option<String>,
}

fn default_thinking_max_lines() -> usize {
    5
}

fn default_tool_output_expanded() -> bool {
    true
}

fn default_file_show_hidden() -> bool {
    true
}

fn default_file_always_visible() -> Vec<String> {
    vec![
        "docs/plans/".to_string(),
        "docs/reviews/".to_string(),
        "*.png".to_string(),
        "*.jpg".to_string(),
        "*.jpeg".to_string(),
        "*.gif".to_string(),
        "*.webp".to_string(),
        "*.jsonl".to_string(),
    ]
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            thinking_display: ThinkingDisplay::default(),
            thinking_max_lines: default_thinking_max_lines(),
            tool_output_expanded: default_tool_output_expanded(),
            hook_display: HookDisplay::default(),
            file_show_hidden: default_file_show_hidden(),
            file_always_visible: default_file_always_visible(),
            theme: None,
        }
    }
}

/// RTK integration configuration.
///
/// Controls command rewrite (via `rtk rewrite`).
/// Output compaction is handled by `rtk` itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RtkConfig {
    #[serde(default = "default_rtk_enabled")]
    pub enabled: bool,
}

fn default_rtk_enabled() -> bool {
    true
}

impl Default for RtkConfig {
    fn default() -> Self {
        Self {
            enabled: default_rtk_enabled(),
        }
    }
}

/// Retry configuration for transient provider errors.
///
/// Mirrors pi-coding-agent's retry system: exponential backoff on empty
/// or failed responses, with configurable max attempts and base delay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryConfig {
    #[serde(default = "default_retry_enabled")]
    pub enabled: bool,
    #[serde(default = "default_retry_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_retry_base_delay_ms")]
    pub base_delay_ms: u64,
    /// Token budget for the estimated thinking of a single response.
    ///
    /// A single response whose estimated thinking exceeds this budget is cut
    /// off mid-stream (the HTTP stream drops, stopping server-side generation)
    /// and retried like any other transient error. `0` disables the cutoff.
    #[serde(default = "default_retry_max_thinking_tokens")]
    pub max_thinking_tokens: u32,
}

fn default_retry_enabled() -> bool {
    true
}

fn default_retry_max_retries() -> u32 {
    3
}

fn default_retry_base_delay_ms() -> u64 {
    2000
}

fn default_retry_max_thinking_tokens() -> u32 {
    // 30k tokens: far above any legitimate single thinking block observed in
    // practice, low enough to catch the runaway-stall failure mode (a model
    // emitting tens of thousands of thinking tokens with no output).
    30_000
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            enabled: default_retry_enabled(),
            max_retries: default_retry_max_retries(),
            base_delay_ms: default_retry_base_delay_ms(),
            max_thinking_tokens: default_retry_max_thinking_tokens(),
        }
    }
}

/// Loop-detection & automatic-recovery configuration.
///
/// Detects degenerate loops (the model repeating the exact same tool call, or
/// the exact same text-only response) in unattended sessions and recovers by
/// surgically cutting the looped history and restarting with a re-orienting
/// prompt. See `docs/configuration.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopDetectionConfig {
    /// Master switch. When `false`, detection is skipped entirely.
    #[serde(default = "default_loop_detection_enabled")]
    pub enabled: bool,
    /// Sliding window of recent tool calls to scan for repetition.
    #[serde(default = "default_loop_detection_window")]
    pub window: usize,
    /// Same (name, args) at/above this many times in the window → loop.
    #[serde(default = "default_loop_detection_threshold")]
    pub threshold: usize,
    /// Cuts allowed per task before a hard stop (manual intervention).
    #[serde(default = "default_loop_detection_max_recoveries")]
    pub max_recoveries: u32,
    /// Loop-free tool calls after which the recovery counter resets, so a
    /// later, distinct loop gets a fresh budget (long-session decay).
    #[serde(default = "default_loop_detection_reset_after_calls")]
    pub reset_after_calls: usize,
    /// Sliding window of recent text-only responses to scan for repetition.
    #[serde(default = "default_loop_detection_text_window")]
    pub text_window: usize,
    /// Same normalized text-only response at/above this many times in the
    /// text window → text-echo loop.
    #[serde(default = "default_loop_detection_text_threshold")]
    pub text_threshold: usize,
    /// Sliding window of recent thinking blocks to scan for repetition.
    #[serde(default = "default_loop_detection_thinking_window")]
    pub thinking_window: usize,
    /// This many near-identical thinking blocks (Jaccard ≥
    /// [`thinking_similarity`](Self::thinking_similarity) to the newest)
    /// within the thinking window → thinking loop.
    #[serde(default = "default_loop_detection_thinking_threshold")]
    pub thinking_threshold: usize,
    /// Token-set Jaccard similarity at/above which two thinking blocks count
    /// as "the same thought" (must be in `(0.0, 1.0]`).
    #[serde(default = "default_loop_detection_thinking_similarity")]
    pub thinking_similarity: f64,
}

fn default_loop_detection_enabled() -> bool {
    true
}

fn default_loop_detection_window() -> usize {
    crate::agent::DEFAULT_WINDOW
}

fn default_loop_detection_threshold() -> usize {
    crate::agent::DEFAULT_THRESHOLD
}

fn default_loop_detection_max_recoveries() -> u32 {
    3
}

fn default_loop_detection_reset_after_calls() -> usize {
    50
}

fn default_loop_detection_text_window() -> usize {
    crate::agent::DEFAULT_TEXT_WINDOW
}

fn default_loop_detection_text_threshold() -> usize {
    crate::agent::DEFAULT_TEXT_THRESHOLD
}

fn default_loop_detection_thinking_window() -> usize {
    crate::agent::DEFAULT_THINKING_WINDOW
}

fn default_loop_detection_thinking_threshold() -> usize {
    crate::agent::DEFAULT_THINKING_THRESHOLD
}

fn default_loop_detection_thinking_similarity() -> f64 {
    crate::agent::DEFAULT_THINKING_SIMILARITY
}

impl Default for LoopDetectionConfig {
    fn default() -> Self {
        Self {
            enabled: default_loop_detection_enabled(),
            window: default_loop_detection_window(),
            threshold: default_loop_detection_threshold(),
            max_recoveries: default_loop_detection_max_recoveries(),
            reset_after_calls: default_loop_detection_reset_after_calls(),
            text_window: default_loop_detection_text_window(),
            text_threshold: default_loop_detection_text_threshold(),
            thinking_window: default_loop_detection_thinking_window(),
            thinking_threshold: default_loop_detection_thinking_threshold(),
            thinking_similarity: default_loop_detection_thinking_similarity(),
        }
    }
}

/// Full application configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Work mode: `sdd` (workflow default) or `normal` (free-form).
    /// Defaults to `sdd` when absent; an invalid value is a config error.
    #[serde(default = "default_work_mode")]
    pub mode: WorkMode,
    /// Reasoning effort for streaming requests: `none`, `minimal`, `low`,
    /// `medium`, `high`, `xhigh`, or `max`. Defaults to `high` when absent;
    /// an invalid value is a config error. Cycled with `Ctrl+R`.
    #[serde(default = "default_thinking_level")]
    pub thinking_level: crate::provider::ThinkingLevel,
    pub provider: ProviderConfig,
    pub compaction: CompactionConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub rtk: RtkConfig,
    #[serde(default)]
    pub retry: RetryConfig,
    #[serde(default)]
    pub loop_detection: LoopDetectionConfig,
    /// Test-only seam: when set, [`Self::save`] writes here instead of the
    /// real config path, letting tests inject persistence failures (M-20
    /// regression tests). Never populated in production.
    #[serde(skip)]
    pub(crate) config_path_override: Option<PathBuf>,
    /// Test-only seam: when set, theme loading reads user themes from here
    /// instead of `<config_dir>/themes/`, keeping `App::new` off the host's
    /// real config directory in tests. Never populated in production.
    #[serde(skip)]
    pub(crate) themes_dir_override: Option<PathBuf>,
}

fn default_compaction_enabled() -> bool {
    true
}

fn default_work_mode() -> WorkMode {
    WorkMode::Sdd
}

fn default_thinking_level() -> crate::provider::ThinkingLevel {
    crate::provider::ThinkingLevel::High
}

fn default_compaction_mode() -> CompactionMode {
    CompactionMode::Vcc
}

fn default_smart_keep_tail() -> bool {
    true
}

fn default_brief_budget_tokens() -> u32 {
    1100
}

fn default_reserve_tokens() -> u32 {
    16384
}

fn default_keep_recent_tokens() -> u32 {
    16384
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: default_work_mode(),
            thinking_level: default_thinking_level(),
            provider: ProviderConfig {
                settings: ProviderSettings::OpenAI(OpenAISettings {
                    url: "http://localhost:8080".to_string(),
                    api_key: String::new(),
                }),
                active_model: "llama3.2".to_string(),
                models: vec![ModelConfig {
                    name: "llama3.2".to_string(),
                    context_window: 32768,
                    vision: true,
                }],
                strip_images_after_view: false,
            },
            compaction: CompactionConfig {
                enabled: default_compaction_enabled(),
                mode: default_compaction_mode(),
                reserve_tokens: default_reserve_tokens(),
                keep_recent_tokens: default_keep_recent_tokens(),
                vcc: VccConfig::default(),
            },
            ui: UiConfig::default(),
            rtk: RtkConfig::default(),
            retry: RetryConfig::default(),
            loop_detection: LoopDetectionConfig::default(),
            config_path_override: None,
            themes_dir_override: None,
        }
    }
}

/// Resolve `.` and `..` components lexically, without touching the
/// filesystem or following symlinks. A `..` pops the previous normal
/// component; a leading `..` on a relative path is preserved.
#[must_use]
pub fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // `PathBuf::pop` also removes a trailing `..`, so
                // decide from the last component instead: pop only
                // a normal component; preserve leading `..` runs on
                // relative paths.
                let last_is_normal = out
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_)));
                if last_is_normal {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Follow a symlink at `path` itself (bounded against loops),
/// joining relative targets against the link's parent. Returns
/// `path` unchanged when it is not a symlink. Used when the path
/// does not exist (a dangling link) so identity comparisons see
/// the link target rather than the link name.
fn resolve_link_tail(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    // 16 hops: safely below the kernel's ELOOP limit (40 on
    // Linux). On overflow the partially resolved path is returned
    // and callers fall back to the lexical comparison.
    for _ in 0..16 {
        let Ok(metadata) = fs::symlink_metadata(&current) else {
            return current;
        };
        if !metadata.file_type().is_symlink() {
            return current;
        }
        let Ok(target) = fs::read_link(&current) else {
            return current;
        };
        current = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .map_or(target.clone(), |parent| parent.join(target))
        };
    }
    current
}

/// Canonicalize `path` via its nearest existing ancestor: resolve
/// the ancestor (following symlinks) and re-join the non-existent
/// remainder. Returns `None` when no ancestor canonicalizes.
/// `path` is normalized lexically first, so `.`/`..` components
/// never reach the remainder collection (where `file_name()` is
/// `None` for them).
#[must_use]
pub fn canonicalize_via_ancestor(path: &Path) -> Option<PathBuf> {
    let normalized = normalize_lexically(path);
    let mut current = normalized.as_path();
    let mut remainder: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(base) = fs::canonicalize(current) {
            let mut resolved = base;
            for component in remainder.iter().rev() {
                resolved.push(component);
            }
            return Some(resolved);
        }
        remainder.push(current.file_name()?.to_os_string());
        current = current.parent()?;
    }
}

impl Config {
    /// Get the config directory path ($`XDG_CONFIG_HOME/respondami` or ~/.config/respondami).
    ///
    /// The fallback uses a real home lookup (never a literal, unexpanded `~`),
    /// so a system without `HOME` degrades to a relative `.config` rather than
    /// a path that is never expanded.
    #[must_use]
    pub fn config_dir() -> PathBuf {
        let base = dirs::config_dir()
            .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));
        base.join("respondami")
    }

    /// Get the config file path.
    #[must_use]
    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    /// Load config from disk, creating defaults if not found.
    ///
    /// Reads `config.json` from the user config directory. If the file does not
    /// exist, creates it with default settings. Performs a migrate-on-load pass
    /// to add newer config sections (ui, rtk, retry) to legacy files.
    ///
    /// Note: the missing-file and migration writes target the loaded
    /// path directly (via [`Self::load_from`]) and do not honor the
    /// test-only `config_path_override` seam — only [`Self::save`]
    /// does. Tests that set the override must call `save()` rather
    /// than `load()` on a missing file.
    ///
    /// # Errors
    ///
    /// - File I/O errors when reading or writing the config file.
    /// - JSON parse errors if the config file is malformed.
    /// - Validation errors (see [`Self::validate`]).
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&Self::config_path())
    }

    /// Load config from an explicit path, with the same parse, validate, and
    /// migrate-on-load behavior as [`Self::load`].
    ///
    /// When `path` is the default config path, a missing file is created with
    /// defaults and migrations are written back. For any other path a missing
    /// file is an error and migrations are applied in memory only — the file
    /// is never rewritten, so callers can load generated configs safely.
    ///
    /// # Errors
    ///
    /// - File I/O errors when reading (or writing back, for the default path) the config file.
    /// - JSON parse errors if the config file is malformed.
    /// - Validation errors (see [`Self::validate`]).
    pub fn load_from(path: &Path) -> anyhow::Result<Self> {
        // Compare canonical spellings when both paths exist, so a
        // symlinked or `./`-prefixed spelling of the default config
        // still gets default-path semantics. When the file is missing
        // canonicalization fails, so absolutize `path` against the
        // current directory before the lexical fallback — otherwise a
        // relative spelling of the default config would bail instead
        // of creating defaults.
        let canonical_pair = (
            fs::canonicalize(path),
            fs::canonicalize(Self::config_path()),
        );
        let is_default_path = if let (Ok(canonical), Ok(default)) = canonical_pair {
            canonical == default
        } else {
            // A dangling symlink at the path itself canonicalizes
            // only its parent, leaving the link name in the tail —
            // resolve the link target lexically first so loading
            // through a dangling default-config symlink still gets
            // default-path semantics. Absolutize the default side
            // the same way: `config_path()` may be relative when
            // neither `HOME` nor `XDG_CONFIG_HOME` is set, and a
            // relative fallback would never equal the absolute
            // `resolved` side.
            let absolutize = |candidate: &Path| -> PathBuf {
                let resolved = resolve_link_tail(candidate);
                if resolved.is_absolute() {
                    resolved
                } else {
                    std::env::current_dir()
                        .map(|cwd| cwd.join(&resolved))
                        .unwrap_or(resolved)
                }
            };
            let resolved = canonicalize_via_ancestor(&absolutize(path))
                .unwrap_or_else(|| normalize_lexically(&absolutize(path)));
            let default_resolved = canonicalize_via_ancestor(&absolutize(&Self::config_path()))
                .unwrap_or_else(|| normalize_lexically(&absolutize(&Self::config_path())));
            resolved == default_resolved
        };
        if !path.exists() {
            if is_default_path {
                let config = Self::default();
                // `save_to(path)`, not `save()`: the test-only
                // `config_path_override` seam must not redirect
                // the write away from the loaded path.
                config.save_to(path)?;
                return Ok(config);
            }
            anyhow::bail!("Config file not found: {}", path.display());
        }

        let content = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config {}", path.display()))?;

        // Check if the raw JSON has newer sections (for migrate-on-load)
        let raw: serde_json::Value = serde_json::from_str(&content)
            .with_context(|| format!("Failed to parse config {}", path.display()))?;
        let needs_migration = raw.get("ui").is_none()
            || raw.get("rtk").is_none()
            || raw.get("loop_detection").is_none()
            || raw.get("mode").is_none()
            || raw.get("thinking_level").is_none()
            // Review L-31: scope the models check to providers that persist
            // a model list. Autodetecting providers (`llamacpp`,
            // `rustingstrata`, `basalt`) intentionally omit `models`; requiring it would
            // trigger a rewrite on every startup.
            || {
                let provider_type = raw
                    .get("provider")
                    .and_then(|p| p.get("type"))
                    .and_then(serde_json::Value::as_str);
                !matches!(provider_type, Some("llamacpp" | "rustingstrata" | "basalt"))
                    && raw
                        .get("provider")
                        .and_then(|p| p.get("models"))
                        .is_none()
            }
            || raw
                .get("provider")
                .and_then(|p| p.get("strip_images_after_view"))
                .is_none()
            || raw.get("compaction").and_then(|c| c.get("mode")).is_none()
            // A `type: llamacpp`/`basalt` config that still carries a `models` block is
            // legacy — it loads as `openai` and must be re-saved with the new
            // `type`.
            || {
                let p = raw.get("provider");
                matches!(
                    p.and_then(|p| p.get("type"))
                        .and_then(serde_json::Value::as_str),
                    Some("llamacpp" | "basalt")
                )
                && p.and_then(|p| p.get("models")).is_some()
            };

        let mut config: Self = serde_json::from_value(raw)
            .with_context(|| format!("Failed to parse config {}", path.display()))?;

        config.validate()?;

        // Migrate: upgrade old file_always_visible default to new expanded list
        let old_default = vec!["docs/plans/", "docs/reviews/"];
        let mut needs_save = needs_migration;
        if config.ui.file_always_visible == old_default {
            config.ui.file_always_visible = default_file_always_visible();
            needs_save = true;
        }

        // Migrate: write defaults if newer sections were absent. Only for
        // the default config path — a generated `--config` file must not be
        // rewritten by a headless run (the migrated values are returned in
        // memory instead). Write back to the loaded `path` directly so the
        // `config_path_override` test seam cannot redirect the migration.
        if needs_save && is_default_path {
            config.save_to(path)?;
        }
        Ok(config)
    }

    /// Save config to disk as pretty-printed JSON.
    ///
    /// Writes the serialized config to `config.json` in the user config
    /// directory, creating parent directories if needed.
    ///
    /// # Errors
    ///
    /// - Directory creation fails if the config path parent is not writable.
    /// - Serialization fails if the config contains non-serializable values.
    /// - File write fails due to I/O errors.
    pub fn save(&self) -> anyhow::Result<()> {
        let path = self
            .config_path_override
            .clone()
            .unwrap_or_else(Self::config_path);
        self.save_to(&path)
    }

    /// Save config to `path` as pretty-printed JSON.
    ///
    /// # Errors
    ///
    /// - Directory creation fails if the config path parent is not writable.
    /// - Serialization fails if the config contains non-serializable values.
    /// - File write fails due to I/O errors.
    fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        // Write through a symlink instead of replacing it: `rename`
        // would swap the link itself for a regular file, leaving the
        // real config stale on the next load.
        let target = resolve_link_tail(path);
        let path = target.as_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).context("Failed to create config dir")?;
        }
        let content = serde_json::to_string_pretty(self).context("Failed to serialize config")?;
        // Review L-32: atomic write — write to a temp file, sync, then rename
        // over the target. A crash mid-write leaves the old config intact.
        let tmp_path = path.with_extension("json.tmp");
        use std::io::Write;
        let mut file = fs::File::create(&tmp_path)
            .with_context(|| format!("Failed to create temp config {}", tmp_path.display()))?;
        file.write_all(content.as_bytes())
            .with_context(|| format!("Failed to write temp config {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("Failed to sync temp config {}", tmp_path.display()))?;
        if let Err(e) = fs::rename(&tmp_path, path) {
            // Best-effort cleanup of the temp file on rename failure.
            let _ = fs::remove_file(&tmp_path);
            return Err(anyhow::Error::new(e).context(format!(
                "Failed to rename temp config to {}",
                path.display()
            )));
        }
        // Sync the directory to make the rename durable.
        if let Some(parent) = path.parent() {
            let _ = fs::File::open(parent).and_then(|f| f.sync_all());
        }
        Ok(())
    }

    /// Validate configuration values.
    ///
    /// Checks that the provider URL starts with `http://` or `https://`, that
    /// at least one model is configured, and that every model has a context
    /// window greater than zero. The `llamacpp` provider autodetects its
    /// models, so it only requires a valid URL (no model check).
    ///
    /// # Errors
    ///
    /// - Returns an error if no models are configured (openai only).
    /// - Returns an error if any model's `context_window` is zero (openai only).
    /// - Returns an error if the provider URL does not start with `http://` or `https://`.
    pub fn validate(&self) -> anyhow::Result<()> {
        let autodetects = self.provider.settings.autodetects_models();
        let url = match &self.provider.settings {
            ProviderSettings::OpenAI(s) => &s.url,
            ProviderSettings::LlamaCpp(s) => &s.url,
            ProviderSettings::RustingStrata(s) => &s.url,
            ProviderSettings::Basalt(s) => &s.url,
        };

        if !autodetects {
            if self.provider.models.is_empty() {
                return Err(anyhow::anyhow!("at least one model must be configured"));
            }
            for model in &self.provider.models {
                if model.context_window == 0 {
                    return Err(anyhow::anyhow!(
                        "model '{}' context_window must be greater than 0",
                        model.name
                    ));
                }
            }
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(anyhow::anyhow!(
                "provider url must start with http:// or https://"
            ));
        }
        // NaN fails both comparisons, so this form rejects it too.
        if !(self.loop_detection.thinking_similarity > 0.0
            && self.loop_detection.thinking_similarity <= 1.0)
        {
            return Err(anyhow::anyhow!(
                "loop_detection.thinking_similarity must be in (0.0, 1.0]"
            ));
        }
        Ok(())
    }
}
