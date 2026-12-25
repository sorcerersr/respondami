//! Config generation for each exercise run.
//!
//! Starts from `Config::default()`, sets the provider type, base URL,
//! thinking level, and mode, and serializes with the same
//! `serde_json::to_string_pretty` path `Config::save` uses. The API key is
//! never written — `respondami run` applies `RESPONDAMI_API_KEY` in memory.
//! `openai` gets a `models` entry and `active_model` (context window from
//! `--context-window` when supplied, otherwise the 32768 default — the
//! field is non-optional, so the pin is always written); autodetecting providers get no
//! `models` block and resolve the model at runtime.

use std::path::Path;

use anyhow::{Context, Result};
use respondami::config::{Config, ModelConfig, ProviderConfig};
use respondami::provider::{
    LlamaCppSettings, OpenAISettings, ProviderSettings, RustingStrataSettings, ThinkingLevel,
};
use respondami::tui::WorkMode;

/// Default model name for `openai` configs when `--model` is not given.
/// Matches `Config::default()`'s active model.
pub const DEFAULT_OPENAI_MODEL: &str = "llama3.2";
/// Default context window for `openai` configs when `--context-window`
/// is not given. Matches `Config::default()`'s model window.
pub const DEFAULT_CONTEXT_WINDOW: u32 = 32_768;

/// Provider kinds the harness can generate configs for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    OpenAI,
    LlamaCpp,
    RustingStrata,
}

impl ProviderKind {
    /// Parse a provider name from the CLI.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "openai" => Some(Self::OpenAI),
            "llamacpp" => Some(Self::LlamaCpp),
            "rustingstrata" => Some(Self::RustingStrata),
            _ => None,
        }
    }

    /// CLI spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAI => "openai",
            Self::LlamaCpp => "llamacpp",
            Self::RustingStrata => "rustingstrata",
        }
    }
}

/// Options for generated configs.
#[derive(Debug, Clone)]
pub struct ConfigOptions {
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: Option<String>,
    pub context_window: Option<u32>,
    pub thinking_level: ThinkingLevel,
    pub mode: WorkMode,
}

/// Build the config for one exercise run.
#[must_use]
pub fn generate_config(options: &ConfigOptions) -> Config {
    let mut config = Config::default();
    config.thinking_level = options.thinking_level;
    config.mode = options.mode;
    config.provider = provider_config(options);
    config
}

fn provider_config(options: &ConfigOptions) -> ProviderConfig {
    let settings = match options.provider {
        ProviderKind::OpenAI => ProviderSettings::OpenAI(OpenAISettings {
            url: options.base_url.clone(),
            api_key: String::new(),
        }),
        ProviderKind::LlamaCpp => ProviderSettings::LlamaCpp(LlamaCppSettings {
            url: options.base_url.clone(),
            api_key: String::new(),
        }),
        ProviderKind::RustingStrata => ProviderSettings::RustingStrata(RustingStrataSettings {
            url: options.base_url.clone(),
            api_key: String::new(),
            vision: false,
        }),
    };

    if options.provider == ProviderKind::OpenAI {
        let name = options
            .model
            .clone()
            .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string());
        ProviderConfig {
            settings,
            active_model: name.clone(),
            models: vec![ModelConfig {
                name,
                context_window: options.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW),
                // Vision support is unknown for a user-specified
                // model: default to false (same rule as
                // autodiscovery) rather than send images a
                // text-only model may reject.
                vision: false,
            }],
            strip_images_after_view: false,
        }
    } else {
        // Autodetecting providers resolve models at runtime: no models
        // block, and the active model stays whatever discovery picks.
        ProviderConfig {
            settings,
            active_model: String::new(),
            models: Vec::new(),
            strip_images_after_view: false,
        }
    }
}

/// Serialize `config` to `path` atomically (temp file, then rename).
///
/// # Errors
///
/// Returns an error when serialization fails or the file cannot be
/// written or renamed into place.
pub fn write_config(config: &Config, path: &Path) -> Result<()> {
    let content = serde_json::to_string_pretty(config).context("serializing config")?;
    crate::results::write_atomic(path, &content, "config")
}
