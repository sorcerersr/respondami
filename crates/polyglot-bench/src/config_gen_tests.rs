use std::fs;

use respondami::config::Config;
use respondami::provider::{ProviderSettings, ThinkingLevel};
use respondami::tui::WorkMode;
use serial_test::serial;

use crate::config_gen::{ConfigOptions, ProviderKind, generate_config, write_config};

fn options(provider: ProviderKind) -> ConfigOptions {
    ConfigOptions {
        provider,
        base_url: "http://host.containers.internal:8080".to_string(),
        model: None,
        context_window: None,
        thinking_level: ThinkingLevel::High,
        mode: WorkMode::Sdd,
    }
}

#[test]
fn generated_config_round_trips_through_load_from() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_config(&generate_config(&options(ProviderKind::LlamaCpp)), &path).unwrap();

    let loaded = Config::load_from(&path).unwrap();
    assert_eq!(loaded.mode, WorkMode::Sdd);
    assert_eq!(loaded.thinking_level, ThinkingLevel::High);
    assert!(matches!(
        loaded.provider.settings,
        ProviderSettings::LlamaCpp(_)
    ));
}

#[test]
fn llamacpp_config_has_no_models_block() {
    let config = generate_config(&options(ProviderKind::LlamaCpp));
    assert_eq!(config.provider.models.len(), 0);
    assert_eq!(config.provider.active_model, "");
    match &config.provider.settings {
        ProviderSettings::LlamaCpp(settings) => {
            assert_eq!(settings.url, "http://host.containers.internal:8080");
            assert_eq!(settings.api_key, "", "API key is never generated");
        }
        other => panic!("expected llamacpp settings, got {other:?}"),
    }
}

#[test]
fn rustingstrata_config_has_no_models_block() {
    let config = generate_config(&options(ProviderKind::RustingStrata));
    assert_eq!(config.provider.models.len(), 0);
    assert!(matches!(
        config.provider.settings,
        ProviderSettings::RustingStrata(_)
    ));
}

#[test]
fn openai_config_gets_model_entry_and_active_model() {
    let mut opts = options(ProviderKind::OpenAI);
    opts.model = Some("my-model".to_string());
    opts.context_window = Some(65_536);
    let config = generate_config(&opts);
    assert_eq!(config.provider.active_model, "my-model");
    assert_eq!(config.provider.models.len(), 1);
    assert_eq!(config.provider.models[0].name, "my-model");
    assert_eq!(config.provider.models[0].context_window, 65_536);
}

#[test]
fn openai_context_window_defaults_when_not_supplied() {
    let mut opts = options(ProviderKind::OpenAI);
    opts.model = Some("my-model".to_string());
    let config = generate_config(&opts);
    assert_eq!(config.provider.models[0].context_window, 32_768);
}

#[test]
fn mode_and_thinking_are_set() {
    let mut opts = options(ProviderKind::LlamaCpp);
    opts.mode = WorkMode::Normal;
    opts.thinking_level = ThinkingLevel::Low;
    let config = generate_config(&opts);
    assert_eq!(config.mode, WorkMode::Normal);
    assert_eq!(config.thinking_level, ThinkingLevel::Low);
}

#[test]
#[serial]
fn written_config_contains_no_api_key() {
    // The variable's prior value is restored before the test
    // returns.
    let previous = std::env::var("RESPONDAMI_API_KEY").ok();
    // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
    unsafe { std::env::set_var("RESPONDAMI_API_KEY", "super-secret-key") };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_config(&generate_config(&options(ProviderKind::OpenAI)), &path).unwrap();
    // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
    match previous {
        // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
        Some(value) => unsafe { std::env::set_var("RESPONDAMI_API_KEY", value) },
        // SAFETY: serial tests only; no other test reads RESPONDAMI_API_KEY.
        None => unsafe { std::env::remove_var("RESPONDAMI_API_KEY") },
    }
    let content = fs::read_to_string(&path).unwrap();
    assert!(!content.contains("super-secret-key"));
    assert!(content.contains("\"api_key\": \"\""));
}

#[test]
fn provider_kind_round_trips_names() {
    assert_eq!(ProviderKind::parse("openai"), Some(ProviderKind::OpenAI));
    assert_eq!(
        ProviderKind::parse("llamacpp"),
        Some(ProviderKind::LlamaCpp)
    );
    assert_eq!(
        ProviderKind::parse("rustingstrata"),
        Some(ProviderKind::RustingStrata)
    );
    assert_eq!(ProviderKind::parse("anthropic"), None);
    assert_eq!(ProviderKind::LlamaCpp.as_str(), "llamacpp");
}
