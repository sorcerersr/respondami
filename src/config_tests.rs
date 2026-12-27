use std::os::unix::fs::symlink;

use crate::config::{
    CompactionConfig, CompactionMode, Config, LoopDetectionConfig, ProviderConfig, RtkConfig,
    UiConfig, VccConfig, canonicalize_via_ancestor, normalize_lexically,
};
use crate::provider::{OpenAISettings, ProviderSettings};
use crate::tui::ThinkingDisplay;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// ProviderConfig deserialization
// ---------------------------------------------------------------------------

#[test]
fn canonicalize_via_ancestor_resolves_symlinked_prefix() {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    symlink(&real, &link).unwrap();
    // Missing tail under the symlinked prefix resolves to the real dir.
    let resolved = canonicalize_via_ancestor(&link.join("sub").join("config.json")).unwrap();
    assert_eq!(
        resolved,
        std::fs::canonicalize(&real)
            .unwrap()
            .join("sub")
            .join("config.json")
    );
    // An existing path resolves to itself canonicalized.
    assert_eq!(
        canonicalize_via_ancestor(&link).unwrap(),
        std::fs::canonicalize(&real).unwrap()
    );
}

#[test]
fn canonicalize_via_ancestor_resolves_dotdot_components() {
    // A `..`-spelled path must normalize before ancestor resolution:
    // `file_name()` is `None` for `..`, so unnormalized input bails
    // out entirely instead of resolving through the real directory.
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir_all(real.join("sub")).unwrap();
    let spelled = real.join("sub").join("..").join("config.json");
    let resolved = canonicalize_via_ancestor(&spelled).unwrap();
    assert_eq!(
        resolved,
        std::fs::canonicalize(&real).unwrap().join("config.json")
    );
    // `..` above an existing prefix resolves lexically, then through
    // the ancestor.
    let spelled = dir
        .path()
        .join("real")
        .join("..")
        .join("other")
        .join("config.json");
    let resolved = canonicalize_via_ancestor(&spelled).unwrap();
    assert_eq!(
        resolved,
        std::fs::canonicalize(dir.path())
            .unwrap()
            .join("other")
            .join("config.json")
    );
}

#[test]
fn provider_config_full() {
    let json = r#"{
    "type": "llamacpp",
    "url": "http://example.com:8080",
    "api_key": "secret",
    "model": "my-model",
    "context_window": 4096
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.active_model, "my-model");
    assert_eq!(config.active_context_window(), 4096);
    // Legacy `llamacpp` + model block migrates to `openai`.
    assert_eq!(config.provider_type(), "openai");
}

#[test]
fn provider_config_legacy_no_type_field() {
    // Legacy config without "type" field migrates to openai
    let json = r#"{
    "url": "http://localhost:9000",
    "model": "llama3.2",
    "context_window": 8192
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "openai");
    assert_eq!(config.active_model, "llama3.2");
    assert_eq!(config.active_context_window(), 8192);
}

#[test]
fn provider_config_llamacpp_autodetect() {
    // New `llamacpp` provider: no model block, no active_model.
    let json = r#"{
    "type": "llamacpp",
    "url": "http://192.168.178.68:8080",
    "api_key": "1234"
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "llamacpp");
    assert!(
        config.models.is_empty(),
        "llamacpp has no configured models"
    );
    assert_eq!(
        config.active_model, "",
        "llamacpp active model resolved at startup"
    );
    let ProviderSettings::LlamaCpp(s) = &config.settings else {
        panic!("expected LlamaCpp settings");
    };
    assert_eq!(s.url, "http://192.168.178.68:8080");
    assert_eq!(s.api_key, "1234");
}

#[test]
fn provider_config_llamacpp_roundtrip_skips_models() {
    // `llamacpp` serializes without active_model/models.
    let config = ProviderConfig {
        settings: ProviderSettings::LlamaCpp(crate::provider::LlamaCppSettings {
            url: "http://192.168.178.68:8080".to_string(),
            api_key: "1234".to_string(),
        }),
        models: Vec::new(),
        active_model: String::new(),
        strip_images_after_view: false,
    };
    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains("\"type\":\"llamacpp\""), "{json}");
    assert!(
        !json.contains("\"models\""),
        "llamacpp must not serialize models: {json}"
    );
    assert!(
        !json.contains("\"active_model\""),
        "llamacpp must not serialize active_model: {json}"
    );
    let decoded: ProviderConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.provider_type(), "llamacpp");
    assert_eq!(decoded.models.len(), 0);
}

#[test]
fn provider_config_rustingstrata_autodetect() {
    // `rustingstrata` provider: no model block, no active_model, vision
    // defaults to false.
    let json = r#"{
    "type": "rustingstrata",
    "url": "http://192.168.178.68:8080",
    "api_key": "1234"
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "rustingstrata");
    assert!(
        config.models.is_empty(),
        "rustingstrata has no configured models"
    );
    assert_eq!(
        config.active_model, "",
        "rustingstrata active model resolved at startup"
    );
    let ProviderSettings::RustingStrata(s) = &config.settings else {
        panic!("expected RustingStrata settings");
    };
    assert_eq!(s.url, "http://192.168.178.68:8080");
    assert_eq!(s.api_key, "1234");
    assert!(!s.vision, "vision defaults to false");
}

#[test]
fn provider_config_rustingstrata_vision_is_native_setting() {
    // `vision` is a native rustingstrata setting (the auto-detect fallback),
    // not a legacy model block — it must not trigger migration to `openai`.
    let json = r#"{
    "type": "rustingstrata",
    "url": "http://localhost:8080",
    "vision": true
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "rustingstrata");
    let ProviderSettings::RustingStrata(s) = &config.settings else {
        panic!("expected RustingStrata settings");
    };
    assert!(s.vision);
}

#[test]
fn provider_config_rustingstrata_with_model_block_migrates() {
    // Legacy `rustingstrata` + model block migrates to `openai` (same rule as
    // `llamacpp`).
    let json = r#"{
    "type": "rustingstrata",
    "url": "http://example.com:8080",
    "models": [{"name": "my-model", "context_window": 4096}]
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "openai");
    assert_eq!(config.active_model, "my-model");
}

#[test]
fn provider_config_rustingstrata_roundtrip_skips_models() {
    // `rustingstrata` serializes without active_model/models but persists
    // url/api_key/vision.
    let config = ProviderConfig {
        settings: ProviderSettings::RustingStrata(crate::provider::RustingStrataSettings {
            url: "http://192.168.178.68:8080".to_string(),
            api_key: "1234".to_string(),
            vision: true,
        }),
        models: Vec::new(),
        active_model: String::new(),
        strip_images_after_view: false,
    };
    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains("\"type\":\"rustingstrata\""), "{json}");
    assert!(
        !json.contains("\"models\""),
        "rustingstrata must not serialize models: {json}"
    );
    assert!(
        !json.contains("\"active_model\""),
        "rustingstrata must not serialize active_model: {json}"
    );
    let decoded: ProviderConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.provider_type(), "rustingstrata");
    assert_eq!(decoded.models.len(), 0);
    let ProviderSettings::RustingStrata(s) = &decoded.settings else {
        panic!("expected RustingStrata settings after round-trip");
    };
    assert!(s.vision, "vision must survive the round-trip");
}

#[test]
fn provider_config_openai_explicit_type() {
    let json = r#"{
    "type": "openai",
    "url": "http://example.com:8080",
    "api_key": "secret",
    "active_model": "my-model",
    "models": [ { "name": "my-model", "context_window": 4096, "vision": false } ]
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "openai");
    assert_eq!(config.active_model, "my-model");
    assert_eq!(config.active_context_window(), 4096);
    assert!(!config.active_vision());
}

#[test]
fn provider_config_defaults() {
    // Minimal config — all fields should default
    let json = r"{}";
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.active_model, "llama3.2");
    assert_eq!(config.active_context_window(), 32768);
    assert!(config.active_vision(), "vision defaults to true");
    assert!(
        !config.strip_images_after_view,
        "strip_images_after_view defaults to false"
    );
    let ProviderSettings::OpenAI(s) = &config.settings else {
        panic!("expected OpenAI settings");
    };
    assert_eq!(s.url, "http://localhost:8080");
    assert_eq!(s.api_key, "");
}

#[test]
fn provider_config_strip_images_after_view_true() {
    let json = r#"{
    "type": "llamacpp",
    "url": "http://example.com:8080",
    "model": "my-model",
    "context_window": 4096,
    "strip_images_after_view": true
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert!(
        config.strip_images_after_view,
        "strip_images_after_view: true must be honored"
    );
}

#[test]
fn provider_config_vision_false() {
    let json = r#"{
    "type": "llamacpp",
    "url": "http://example.com:8080",
    "model": "my-model",
    "context_window": 4096,
    "vision": false
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert!(!config.active_vision(), "vision: false must be honored");
}

#[test]
fn config_top_level_vision_ignored() {
    // Legacy top-level `vision` is not a valid config location; it must be
    // ignored in favor of `provider.vision` (default true).
    let json = r#"{
    "provider": {
        "type": "llamacpp",
        "url": "http://localhost:8080",
        "model": "llama3.2",
        "context_window": 32768
    },
    "compaction": { "enabled": true, "reserve_tokens": 16384, "keep_recent_tokens": 16384 },
    "vision": false
}"#;
    let config: Config = serde_json::from_str(json).unwrap();
    assert!(
        config.provider.active_vision(),
        "top-level vision must be ignored"
    );
}

#[test]
fn provider_config_unknown_type_rejects() {
    let json = r#"{
    "type": "unknown_provider",
    "model": "test",
    "context_window": 4096
}"#;
    let result: Result<ProviderConfig, _> = serde_json::from_str(json);
    result.unwrap_err();
}

// ---------------------------------------------------------------------------
// ProviderConfig serialization
// ---------------------------------------------------------------------------

#[test]
fn provider_config_roundtrip() {
    let config = ProviderConfig {
        settings: ProviderSettings::OpenAI(OpenAISettings {
            url: "http://localhost:8080".to_string(),
            api_key: "key123".to_string(),
        }),
        models: vec![crate::config::ModelConfig {
            name: "my-model".to_string(),
            context_window: 4096,
            vision: false,
        }],
        active_model: "my-model".to_string(),
        strip_images_after_view: true,
    };
    let json = serde_json::to_string(&config).unwrap();
    let decoded: ProviderConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.active_model, config.active_model);
    assert_eq!(
        decoded.active_context_window(),
        config.active_context_window()
    );
    assert_eq!(decoded.provider_type(), config.provider_type());
    assert!(
        !decoded.active_vision(),
        "vision must round-trip inside the provider object"
    );
    assert!(
        decoded.strip_images_after_view,
        "strip_images_after_view must round-trip inside the provider object"
    );
    assert!(
        json.contains("\"vision\":false"),
        "vision must serialize inside the provider object: {json}"
    );
    assert!(
        json.contains("\"strip_images_after_view\":true"),
        "strip_images_after_view must serialize inside the provider object: {json}"
    );
}

// ---------------------------------------------------------------------------
// Config defaults
// ---------------------------------------------------------------------------

#[test]
fn config_default_values() {
    let config = Config::default();
    assert_eq!(config.provider.active_model, "llama3.2");
    assert_eq!(config.provider.active_context_window(), 32768);
    assert!(config.provider.active_vision());
    assert!(config.compaction.enabled);
    assert_eq!(config.compaction.reserve_tokens, 16384);
    assert_eq!(config.compaction.keep_recent_tokens, 16384);
}

#[test]
fn config_validate_valid() {
    let config = Config::default();
    config.validate().unwrap();
}

#[test]
fn config_validate_zero_context_window() {
    let mut config = Config::default();
    config.provider.models[0].context_window = 0;
    assert!(config.validate().is_err());
}

#[test]
fn config_validate_invalid_url() {
    let mut config = Config::default();
    let ProviderSettings::OpenAI(s) = &mut config.provider.settings else {
        panic!("expected OpenAI settings");
    };
    s.url = "not-a-url".to_string();
    assert!(config.validate().is_err());
}

#[test]
fn config_validate_https_url_ok() {
    let mut config = Config::default();
    let ProviderSettings::OpenAI(s) = &mut config.provider.settings else {
        panic!("expected OpenAI settings");
    };
    s.url = "https://example.com".to_string();
    config.validate().unwrap();
}

#[test]
fn config_validate_thinking_similarity_bounds() {
    // Valid boundary values pass.
    let mut config = Config::default();
    config.loop_detection.thinking_similarity = 1.0;
    config.validate().unwrap();
    config.loop_detection.thinking_similarity = 0.01;
    config.validate().unwrap();

    // Out-of-range values are rejected.
    config.loop_detection.thinking_similarity = 0.0;
    assert!(config.validate().is_err());
    config.loop_detection.thinking_similarity = -0.5;
    assert!(config.validate().is_err());
    config.loop_detection.thinking_similarity = 1.5;
    assert!(config.validate().is_err());

    // NaN fails both comparisons and must be rejected.
    config.loop_detection.thinking_similarity = f64::NAN;
    assert!(config.validate().is_err());
}

#[test]
fn config_validate_llamacpp_no_models_ok() {
    // `llamacpp` requires only a valid URL; no models needed.
    let mut config = Config::default();
    config.provider.settings = ProviderSettings::LlamaCpp(crate::provider::LlamaCppSettings {
        url: "http://192.168.178.68:8080".to_string(),
        api_key: "1234".to_string(),
    });
    config.provider.models.clear();
    config.provider.active_model.clear();
    config.validate().unwrap();
}

#[test]
fn config_validate_llamacpp_bad_url_rejects() {
    let mut config = Config::default();
    config.provider.settings = ProviderSettings::LlamaCpp(crate::provider::LlamaCppSettings {
        url: "not-a-url".to_string(),
        api_key: String::new(),
    });
    assert!(config.validate().is_err());
}

#[test]
fn config_validate_rustingstrata_no_models_ok() {
    // `rustingstrata` requires only a valid URL; no models needed.
    let mut config = Config::default();
    config.provider.settings =
        ProviderSettings::RustingStrata(crate::provider::RustingStrataSettings {
            url: "http://192.168.178.68:8080".to_string(),
            api_key: "1234".to_string(),
            vision: false,
        });
    config.provider.models.clear();
    config.provider.active_model.clear();
    config.validate().unwrap();
}

#[test]
fn config_validate_rustingstrata_bad_url_rejects() {
    let mut config = Config::default();
    config.provider.settings =
        ProviderSettings::RustingStrata(crate::provider::RustingStrataSettings {
            url: "not-a-url".to_string(),
            api_key: String::new(),
            vision: false,
        });
    assert!(config.validate().is_err());
}

#[test]
fn provider_config_basalt_autodetect() {
    // Bare `basalt` provider: no model block, no active_model, defaults for
    // url and api_key.
    let json = r#"{
    "type": "basalt"
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "basalt");
    assert!(config.models.is_empty(), "basalt has no configured models");
    assert_eq!(
        config.active_model, "",
        "basalt active model resolved at startup"
    );
    assert!(config.settings.autodetects_models());
    let ProviderSettings::Basalt(s) = &config.settings else {
        panic!("expected Basalt settings");
    };
    assert_eq!(s.url, "http://localhost:8080");
    assert_eq!(s.api_key, "");
}

#[test]
fn provider_config_basalt_with_model_block_migrates() {
    // Legacy `basalt` + model block migrates to `openai` (same rule as
    // `llamacpp`).
    let json = r#"{
    "type": "basalt",
    "url": "http://example.com:8080",
    "models": [{"name": "my-model", "context_window": 4096}]
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "openai");
    assert_eq!(config.active_model, "my-model");
}

#[test]
fn provider_config_basalt_vision_key_migrates() {
    // Unlike `rustingstrata`, `vision` is not a native `basalt` setting, so
    // a `vision` key counts as a legacy model block and migrates to `openai`.
    let json = r#"{
    "type": "basalt",
    "url": "http://localhost:8080",
    "vision": true
}"#;
    let config: ProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.provider_type(), "openai");
}

#[test]
fn provider_config_basalt_roundtrip_skips_models() {
    // `basalt` serializes without active_model/models but persists url/api_key.
    let config = ProviderConfig {
        settings: ProviderSettings::Basalt(crate::provider::BasaltSettings {
            url: "http://192.168.178.68:8080".to_string(),
            api_key: "1234".to_string(),
        }),
        models: Vec::new(),
        active_model: String::new(),
        strip_images_after_view: false,
    };
    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains("\"type\":\"basalt\""), "{json}");
    assert!(
        !json.contains("\"models\""),
        "basalt must not serialize models: {json}"
    );
    assert!(
        !json.contains("\"active_model\""),
        "basalt must not serialize active_model: {json}"
    );
    let decoded: ProviderConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.provider_type(), "basalt");
    assert_eq!(decoded.models.len(), 0);
}

#[test]
fn config_validate_basalt_no_models_ok() {
    // `basalt` requires only a valid URL; no models needed.
    let mut config = Config::default();
    config.provider.settings = ProviderSettings::Basalt(crate::provider::BasaltSettings {
        url: "http://192.168.178.68:8080".to_string(),
        api_key: "1234".to_string(),
    });
    config.provider.models.clear();
    config.provider.active_model.clear();
    config.validate().unwrap();
}

#[test]
fn config_validate_basalt_bad_url_rejects() {
    let mut config = Config::default();
    config.provider.settings = ProviderSettings::Basalt(crate::provider::BasaltSettings {
        url: "not-a-url".to_string(),
        api_key: String::new(),
    });
    assert!(config.validate().is_err());
}

// ---------------------------------------------------------------------------
// CompactionConfig defaults
// ---------------------------------------------------------------------------

#[test]
fn compaction_config_defaults() {
    let json = r"{}";
    let config: CompactionConfig = serde_json::from_str(json).unwrap();
    assert!(config.enabled);
    assert_eq!(config.reserve_tokens, 16384);
    assert_eq!(config.keep_recent_tokens, 16384);
}

#[test]
fn compaction_config_custom() {
    let json = r#"{"enabled": false, "reserve_tokens": 4096}"#;
    let config: CompactionConfig = serde_json::from_str(json).unwrap();
    assert!(!config.enabled);
    assert_eq!(config.reserve_tokens, 4096);
    // keep_recent_tokens should use default
    assert_eq!(config.keep_recent_tokens, 16384);
}

#[test]
fn compaction_config_mode_defaults_to_vcc() {
    // Legacy config without a `mode` key must load with the new default.
    let json = r#"{"enabled": true, "reserve_tokens": 16384, "keep_recent_tokens": 16384}"#;
    let config: CompactionConfig = serde_json::from_str(json).unwrap();
    assert_eq!(
        config.mode,
        CompactionMode::Vcc,
        "mode defaults to vcc on upgrade"
    );
    assert!(
        config.vcc.smart_keep_tail,
        "smart_keep_tail defaults to true"
    );
    assert_eq!(
        config.vcc.brief_budget_tokens, 1100,
        "brief_budget_tokens defaults to 1100"
    );
}

#[test]
fn compaction_config_mode_llm_honored() {
    let json = r#"{"mode": "llm"}"#;
    let config: CompactionConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.mode, CompactionMode::Llm);
}

#[test]
fn compaction_config_mode_vcc_honored() {
    let json = r#"{"mode": "vcc"}"#;
    let config: CompactionConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.mode, CompactionMode::Vcc);
}

#[test]
fn compaction_config_unknown_mode_rejects() {
    let json = r#"{"mode": "bogus"}"#;
    let result: Result<CompactionConfig, _> = serde_json::from_str(json);
    result.unwrap_err();
}

#[test]
fn vcc_config_custom_values() {
    let json = r#"{"smart_keep_tail": false, "brief_budget_tokens": 2000}"#;
    let vcc: VccConfig = serde_json::from_str(json).unwrap();
    assert!(!vcc.smart_keep_tail);
    assert_eq!(vcc.brief_budget_tokens, 2000);
}

#[test]
fn vcc_config_missing_uses_defaults() {
    let json = r"{}";
    let vcc: VccConfig = serde_json::from_str(json).unwrap();
    assert!(vcc.smart_keep_tail);
    assert_eq!(vcc.brief_budget_tokens, 1100);
}

#[test]
fn compaction_config_vcc_roundtrip() {
    let config = CompactionConfig {
        enabled: true,
        mode: CompactionMode::Vcc,
        reserve_tokens: 20000,
        keep_recent_tokens: 16384,
        vcc: VccConfig {
            smart_keep_tail: false,
            brief_budget_tokens: 1500,
        },
    };
    let json = serde_json::to_string(&config).unwrap();
    let decoded: CompactionConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.mode, CompactionMode::Vcc);
    assert!(!decoded.vcc.smart_keep_tail);
    assert_eq!(decoded.vcc.brief_budget_tokens, 1500);
}

// ---------------------------------------------------------------------------
// Full Config serialization
// ---------------------------------------------------------------------------

#[test]
fn config_full_roundtrip() {
    let config = Config::default();
    let json = serde_json::to_string(&config).unwrap();
    let decoded: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.provider.active_model, config.provider.active_model);
    assert_eq!(decoded.compaction.enabled, config.compaction.enabled);
}

// ---------------------------------------------------------------------------
// UiConfig
// ---------------------------------------------------------------------------

#[test]
fn config_default_ui() {
    let config = Config::default();
    assert!(matches!(
        config.ui.thinking_display,
        ThinkingDisplay::Collapsed
    ));
    assert_eq!(config.ui.thinking_max_lines, 5);
    assert!(config.ui.tool_output_expanded);
    assert!(config.ui.file_show_hidden);
    assert_eq!(
        config.ui.file_always_visible,
        vec![
            "docs/plans/",
            "docs/reviews/",
            "*.png",
            "*.jpg",
            "*.jpeg",
            "*.gif",
            "*.webp",
            "*.jsonl"
        ]
    );
}

#[test]
fn ui_config_custom_values() {
    let json = r#"{
    "thinking_display": "hidden",
    "thinking_max_lines": 3,
    "tool_output_expanded": true
}"#;
    let ui: UiConfig = serde_json::from_str(json).unwrap();
    assert!(matches!(ui.thinking_display, ThinkingDisplay::Hidden));
    assert_eq!(ui.thinking_max_lines, 3);
    assert!(ui.tool_output_expanded);
}

#[test]
fn ui_config_missing_uses_defaults() {
    let json = r"{}";
    let ui: UiConfig = serde_json::from_str(json).unwrap();
    assert!(matches!(ui.thinking_display, ThinkingDisplay::Collapsed));
    assert_eq!(ui.thinking_max_lines, 5);
    assert!(ui.tool_output_expanded);
}

#[test]
fn config_full_roundtrip_with_ui() {
    let config = Config::default();
    let json = serde_json::to_string(&config).unwrap();
    let decoded: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.ui.thinking_display, config.ui.thinking_display);
    assert_eq!(decoded.ui.thinking_max_lines, config.ui.thinking_max_lines);
}

#[test]
fn ui_config_file_always_visible_serde_default() {
    let json = r"{}";
    let ui: UiConfig = serde_json::from_str(json).unwrap();
    assert_eq!(
        ui.file_always_visible,
        vec![
            "docs/plans/",
            "docs/reviews/",
            "*.png",
            "*.jpg",
            "*.jpeg",
            "*.gif",
            "*.webp",
            "*.jsonl"
        ]
    );
}

#[test]
fn ui_config_file_always_visible_replaces_default_wholesale() {
    let json = r#"{"file_always_visible": ["notes/private/"]}"#;
    let ui: UiConfig = serde_json::from_str(json).unwrap();
    assert_eq!(ui.file_always_visible, vec!["notes/private/"]);

    let json = r#"{"file_always_visible": []}"#;
    let ui: UiConfig = serde_json::from_str(json).unwrap();
    assert_eq!(ui.file_always_visible, [] as [String; 0]);
}

// ---------------------------------------------------------------------------
// RtkConfig
// ---------------------------------------------------------------------------

#[test]
fn rtk_config_default_values() {
    let config = RtkConfig::default();
    assert!(config.enabled);
}

#[test]
fn rtk_config_custom_values() {
    let json = r#"{
    "enabled": false
}"#;
    let config: RtkConfig = serde_json::from_str(json).unwrap();
    assert!(!config.enabled);
}

#[test]
fn rtk_config_missing_uses_defaults() {
    let json = r"{}";
    let config: RtkConfig = serde_json::from_str(json).unwrap();
    assert!(config.enabled);
}

#[test]
fn config_default_includes_rtk() {
    let config = Config::default();
    assert!(config.rtk.enabled);
}

#[test]
fn config_full_roundtrip_with_rtk() {
    let config = Config::default();
    let json = serde_json::to_string(&config).unwrap();
    let decoded: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.rtk.enabled, config.rtk.enabled);
}

#[test]
fn config_without_rtk_section_loads_defaults() {
    // Simulates legacy config without rtk section
    let json = r#"{
    "provider": {
        "type": "llamacpp",
        "url": "http://localhost:8080",
        "model": "llama3.2",
        "context_window": 32768
    },
    "compaction": {
        "enabled": true,
        "reserve_tokens": 8192,
        "keep_recent_tokens": 16384
    },
    "ui": {
        "thinking_display": "collapsed",
        "thinking_max_lines": 5
    }
}"#;
    let config: Config = serde_json::from_str(json).unwrap();
    assert!(config.rtk.enabled);
}

// ---------------------------------------------------------------------------
// LoopDetectionConfig
// ---------------------------------------------------------------------------

#[test]
fn loop_detection_config_default_values() {
    let config = LoopDetectionConfig::default();
    assert!(config.enabled);
    assert_eq!(config.window, 20);
    assert_eq!(config.threshold, 8);
    assert_eq!(config.max_recoveries, 3);
    assert_eq!(config.reset_after_calls, 50);
    assert_eq!(config.text_window, 10);
    assert_eq!(config.text_threshold, 3);
    assert_eq!(config.thinking_window, 10);
    assert_eq!(config.thinking_threshold, 3);
    assert_eq!(config.thinking_similarity, 0.95);
}

#[test]
fn loop_detection_config_custom_values() {
    let json = r#"{
    "enabled": false,
    "window": 30,
    "threshold": 5,
    "max_recoveries": 1,
    "reset_after_calls": 100,
    "text_window": 20,
    "text_threshold": 5,
    "thinking_window": 15,
    "thinking_threshold": 4,
    "thinking_similarity": 0.8
}"#;
    let config: LoopDetectionConfig = serde_json::from_str(json).unwrap();
    assert!(!config.enabled);
    assert_eq!(config.window, 30);
    assert_eq!(config.threshold, 5);
    assert_eq!(config.max_recoveries, 1);
    assert_eq!(config.reset_after_calls, 100);
    assert_eq!(config.text_window, 20);
    assert_eq!(config.text_threshold, 5);
    assert_eq!(config.thinking_window, 15);
    assert_eq!(config.thinking_threshold, 4);
    assert!((config.thinking_similarity - 0.8).abs() < f64::EPSILON);
}

#[test]
fn loop_detection_config_missing_uses_defaults() {
    let config: LoopDetectionConfig = serde_json::from_str(r"{}").unwrap();
    assert!(config.enabled);
    assert_eq!(config.window, 20);
    assert_eq!(config.threshold, 8);
    assert_eq!(config.max_recoveries, 3);
    assert_eq!(config.reset_after_calls, 50);
    assert_eq!(config.text_window, 10);
    assert_eq!(config.text_threshold, 3);
    assert_eq!(config.thinking_window, 10);
    assert_eq!(config.thinking_threshold, 3);
    assert_eq!(config.thinking_similarity, 0.95);
}

#[test]
fn loop_detection_config_legacy_block_without_thinking_keys_loads() {
    // Backward compat (R-5): a `loop_detection` block written before the
    // thinking keys existed must load with defaults.
    let json = r#"{
    "enabled": true,
    "window": 20,
    "threshold": 8,
    "max_recoveries": 3,
    "reset_after_calls": 50,
    "text_window": 10,
    "text_threshold": 3
}"#;
    let config: LoopDetectionConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.thinking_window, 10);
    assert_eq!(config.thinking_threshold, 3);
    assert_eq!(config.thinking_similarity, 0.95);
}

#[test]
fn config_default_includes_loop_detection() {
    let config = Config::default();
    assert!(config.loop_detection.enabled);
}

#[test]
fn config_full_roundtrip_with_loop_detection() {
    let config = Config::default();
    let json = serde_json::to_string(&config).unwrap();
    let decoded: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded.loop_detection.window, config.loop_detection.window);
    assert_eq!(
        decoded.loop_detection.threshold,
        config.loop_detection.threshold
    );
    assert_eq!(
        decoded.loop_detection.max_recoveries,
        config.loop_detection.max_recoveries
    );
    assert_eq!(
        decoded.loop_detection.reset_after_calls,
        config.loop_detection.reset_after_calls
    );
    assert_eq!(
        decoded.loop_detection.text_window,
        config.loop_detection.text_window
    );
    assert_eq!(
        decoded.loop_detection.text_threshold,
        config.loop_detection.text_threshold
    );
    assert_eq!(
        decoded.loop_detection.thinking_window,
        config.loop_detection.thinking_window
    );
    assert_eq!(
        decoded.loop_detection.thinking_threshold,
        config.loop_detection.thinking_threshold
    );
}

#[test]
fn config_without_loop_detection_section_loads_defaults() {
    // Simulates a legacy config without the loop_detection section: the
    // `#[serde(default)]` on the field must fill it in on upgrade-in-place.
    let json = r#"{
    "provider": {
        "type": "llamacpp",
        "url": "http://localhost:8080",
        "model": "llama3.2",
        "context_window": 32768
    },
    "compaction": {
        "enabled": true,
        "reserve_tokens": 8192,
        "keep_recent_tokens": 16384
    },
    "ui": {
        "thinking_display": "collapsed",
        "thinking_max_lines": 5
    }
}"#;
    let config: Config = serde_json::from_str(json).unwrap();
    assert!(config.loop_detection.enabled);
    assert_eq!(config.loop_detection.window, 20);
}

// AC-1: WorkMode deserialization (sdd, normal, invalid → sdd, absent → sdd)
#[test]
fn mode_deserialization() {
    // "sdd" → Sdd
    let mode: crate::tui::WorkMode = serde_json::from_str(r#""sdd""#).unwrap();
    assert_eq!(mode, crate::tui::WorkMode::Sdd);
    // "normal" → Normal
    let mode: crate::tui::WorkMode = serde_json::from_str(r#""normal""#).unwrap();
    assert_eq!(mode, crate::tui::WorkMode::Normal);
    // invalid → Sdd (default via unwrap_or_default)
    let mode: crate::tui::WorkMode = serde_json::from_str(r#""bogus""#).unwrap_or_default();
    assert_eq!(mode, crate::tui::WorkMode::Sdd);
}

#[test]
fn invalid_mode_rejects_config() {
    let json = r#"{"mode": "bogus", "provider": {"type": "openai", "url": "http://x", "api_key": "k", "models": [{"name": "m", "context_window": 100, "vision": true}]}, "compaction": {"enabled": true, "mode": "vcc"}}"#;
    let result: Result<crate::config::Config, _> = serde_json::from_str(json);
    assert!(result.is_err(), "invalid mode should reject the config");
}

#[test]
fn config_default_max_thinking_tokens_is_30000() {
    assert_eq!(
        crate::config::RetryConfig::default().max_thinking_tokens,
        30_000
    );
}

#[test]
fn retry_config_deserializes_without_max_thinking_tokens() {
    // Existing config files lack the field — serde default must keep 30_000.
    let json = r#"{"enabled": true, "max_retries": 5, "base_delay_ms": 1000}"#;
    let config: crate::config::RetryConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.max_thinking_tokens, 30_000);
    assert_eq!(config.max_retries, 5);
}

#[test]
fn retry_config_deserializes_max_thinking_tokens_zero() {
    let json = r#"{"max_thinking_tokens": 0}"#;
    let config: crate::config::RetryConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.max_thinking_tokens, 0);
}

// ---------------------------------------------------------------------------
// thinking_level
// ---------------------------------------------------------------------------

#[test]
fn config_thinking_level_defaults_to_high_when_absent() {
    let json = r#"{
    "provider": {
        "type": "llamacpp",
        "url": "http://localhost:8080",
        "model": "llama3.2",
        "context_window": 32768
    },
    "compaction": { "enabled": true, "reserve_tokens": 16384, "keep_recent_tokens": 16384 }
}"#;
    let config: Config = serde_json::from_str(json).unwrap();
    assert_eq!(config.thinking_level, crate::provider::ThinkingLevel::High);
    assert_eq!(
        Config::default().thinking_level,
        crate::provider::ThinkingLevel::High
    );
}

#[test]
fn config_thinking_level_round_trips() {
    let config = Config {
        thinking_level: crate::provider::ThinkingLevel::XHigh,
        ..Default::default()
    };
    let json = serde_json::to_string(&config).unwrap();
    assert!(json.contains(r#""thinking_level":"xhigh""#));
    let decoded: Config = serde_json::from_str(&json).unwrap();
    assert_eq!(
        decoded.thinking_level,
        crate::provider::ThinkingLevel::XHigh
    );
}

#[test]
fn config_thinking_level_invalid_value_is_load_error() {
    let json = r#"{
    "thinking_level": "turbo",
    "provider": {
        "type": "llamacpp",
        "url": "http://localhost:8080",
        "model": "llama3.2",
        "context_window": 32768
    },
    "compaction": { "enabled": true, "reserve_tokens": 16384, "keep_recent_tokens": 16384 }
}"#;
    let result: Result<Config, _> = serde_json::from_str(json);
    result.unwrap_err();
}

// ---------------------------------------------------------------------------
// Config::load_from
// ---------------------------------------------------------------------------

#[serial_test::serial]
#[test]
fn load_creates_default_config_through_symlinked_config_parent() {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    symlink(&real, &link).unwrap();
    let previous = std::env::var_os("XDG_CONFIG_HOME");
    // SAFETY: serialized via #[serial]; restored before the test ends.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &link) };
    let loaded = Config::load();
    match previous {
        Some(value) => {
            // SAFETY: serialized via #[serial]; restored before the test ends.
            unsafe { std::env::set_var("XDG_CONFIG_HOME", value) }
        }
        None => {
            // SAFETY: serialized via #[serial]; restored before the test ends.
            unsafe { std::env::remove_var("XDG_CONFIG_HOME") }
        }
    }
    let loaded = loaded.expect("missing default config through a symlinked parent is created");
    assert_eq!(loaded.mode, crate::tui::WorkMode::Sdd);
    assert!(real.join("respondami/config.json").is_file());
}

#[test]
fn load_from_round_trips_written_config() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&Config::default()).unwrap(),
    )
    .unwrap();

    let loaded = Config::load_from(&path).unwrap();
    assert_eq!(loaded.mode, crate::tui::WorkMode::Sdd);
    assert_eq!(loaded.provider.active_model, "llama3.2");
}

#[test]
fn load_from_missing_non_default_path_is_error() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("does-not-exist.json");
    Config::load_from(&path).unwrap_err();
}

#[test]
fn load_from_malformed_json_is_error() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, "{ not json").unwrap();
    Config::load_from(&path).unwrap_err();
}

#[test]
fn load_from_migrates_in_memory_without_rewriting_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    // Drop sections whose absence triggers migrate-on-load.
    let mut raw: serde_json::Value = serde_json::to_value(Config::default()).unwrap();
    raw.as_object_mut().unwrap().remove("ui");
    raw.as_object_mut().unwrap().remove("rtk");
    let content = serde_json::to_string_pretty(&raw).unwrap();
    std::fs::write(&path, &content).unwrap();

    let loaded = Config::load_from(&path).unwrap();
    assert_eq!(loaded.mode, crate::tui::WorkMode::Sdd);
    // The file is untouched: migrations apply in memory only.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
}

#[test]
fn normalize_lexically_preserves_leading_dot_dot_runs() {
    // `PathBuf::pop` removes a trailing `..`, so naive popping
    // collapses `../../x` to `../x`; leading runs must survive.
    let normalize = |raw: &str| {
        normalize_lexically(std::path::Path::new(raw))
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(normalize("../../x"), "../../x");
    assert_eq!(normalize("../../../x"), "../../../x");
    assert_eq!(normalize("a/../../b"), "../b");
    assert_eq!(normalize("./a/../b"), "b");
    assert_eq!(normalize("/a/../../b"), "/b");
    assert_eq!(normalize("../a/./b"), "../a/b");
}
