//! Tests for the `RustingStrata` provider's pure functions: id normalization,
//! `/api/models` parsing, `/props` parsing, projector filtering, and the
//! merge with the alias bridge.

use super::DiscoveredModel;
use super::rustingstrata::{
    ApiModelEntry, ApiModelsState, PropsState, is_projector, merge_discovered, normalize_model_id,
    parse_api_models, parse_props, root_url,
};

/// Stand-in for "no `/props` bridge": every pre-bridge test uses this so the
/// degradation behavior stays pinned.
const NO_PROPS: PropsState = PropsState::Unavailable;

// ---------------------------------------------------------------------------
// normalize_model_id
// ---------------------------------------------------------------------------

#[test]
fn normalize_strips_path_and_extension() {
    assert_eq!(normalize_model_id("models/foo.gguf"), "foo");
    assert_eq!(normalize_model_id("foo.gguf"), "foo");
    assert_eq!(normalize_model_id("nested/dir/bar.gguf"), "bar");
}

#[test]
fn normalize_strips_shard_suffix() {
    // Split models: the stem must match the `/v1/models` chat id.
    assert_eq!(normalize_model_id("foo-00001-of-00003.gguf"), "foo");
    assert_eq!(normalize_model_id("dir/foo-00002-of-00003.gguf"), "foo");
}

#[test]
fn normalize_passes_router_aliases_through() {
    // Router aliases have no extension and no shard suffix.
    assert_eq!(normalize_model_id("qwen-35b"), "qwen-35b");
    assert_eq!(normalize_model_id("my.alias"), "my.alias");
}

#[test]
fn normalize_keeps_malformed_shard_names() {
    // Not a well-formed shard (wrong digit count) — only the extension goes.
    assert_eq!(normalize_model_id("foo-00001-of-3.gguf"), "foo-00001-of-3");
    assert_eq!(normalize_model_id("foo-of-.gguf"), "foo-of-");
}

#[test]
fn normalize_handles_empty() {
    assert_eq!(normalize_model_id(""), "");
}

// ---------------------------------------------------------------------------
// root_url
// ---------------------------------------------------------------------------

#[test]
fn root_url_strips_v1_suffix() {
    assert_eq!(root_url("http://h:8080"), "http://h:8080");
    assert_eq!(root_url("http://h:8080/v1"), "http://h:8080");
    assert_eq!(root_url("http://h:8080/"), "http://h:8080");
    assert_eq!(root_url("http://h:8080/v1/"), "http://h:8080");
}

// ---------------------------------------------------------------------------
// parse_api_models
// ---------------------------------------------------------------------------

#[test]
fn parse_api_models_extracts_vision_and_loaded() {
    let body = r#"{
        "dir": "/models",
        "models": [
            {"id": "a.gguf", "bytes": 1, "image": true, "loaded": true, "unloaded": false},
            {"id": "b.gguf", "bytes": 2, "image": false, "loaded": true, "unloaded": true},
            {"id": "c.gguf", "bytes": 3, "image": false, "loaded": false, "unloaded": false}
        ]
    }"#;
    let entries = parse_api_models(body).expect("valid body");
    assert_eq!(entries.len(), 3);
    // `a`: vision, in memory.
    assert_eq!(
        entries[0],
        ApiModelEntry {
            id: "a".into(),
            vision: true,
            loaded: true
        }
    );
    // `b`: loaded but asleep (unloaded) — not in memory.
    assert_eq!(
        entries[1],
        ApiModelEntry {
            id: "b".into(),
            vision: false,
            loaded: false
        }
    );
    // `c`: offered but not loaded.
    assert_eq!(
        entries[2],
        ApiModelEntry {
            id: "c".into(),
            vision: false,
            loaded: false
        }
    );
}

#[test]
fn parse_api_models_normalizes_ids() {
    let body =
        r#"{"models": [{"id": "dir/foo-00001-of-00002.gguf", "image": false, "loaded": true}]}"#;
    let entries = parse_api_models(body).expect("valid body");
    assert_eq!(entries[0].id, "foo");
}

#[test]
fn parse_api_models_missing_fields_default_false() {
    let body = r#"{"models": [{"id": "a.gguf"}]}"#;
    let entries = parse_api_models(body).expect("valid body");
    assert_eq!(
        entries[0],
        ApiModelEntry {
            id: "a".into(),
            vision: false,
            loaded: false
        }
    );
}

#[test]
fn parse_api_models_skips_idless_entries() {
    let body = r#"{"models": [{"image": true}, {"id": "a.gguf"}]}"#;
    let entries = parse_api_models(body).expect("valid body");
    assert_eq!(entries.len(), 1);
}

#[test]
fn parse_api_models_rejects_malformed() {
    assert!(parse_api_models("not json").is_none());
    assert!(parse_api_models(r#"{"dir": "/models"}"#).is_none());
    assert!(parse_api_models(r#"{"models": "nope"}"#).is_none());
}

#[test]
fn parse_api_models_drops_projector_entries() {
    // RustingStrata lists projector files as models; they must never reach
    // the merge (neither the `mmproj-` prefix nor a suffixed name).
    let body = r#"{"models": [
        {"id": "mmproj-Kvark-F16.gguf", "image": true, "loaded": false},
        {"id": "unbound_mmproj.gguf", "image": true, "loaded": false},
        {"id": "a.gguf", "image": false, "loaded": true}
    ]}"#;
    let entries = parse_api_models(body).expect("valid body");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "a");
}

// ---------------------------------------------------------------------------
// parse_props
// ---------------------------------------------------------------------------

#[test]
fn parse_props_extracts_alias_and_path() {
    let body = r#"{"model_alias": "qwen4", "model_path": "Kvark-Sparkle-2.1-35B-A3B-Q4_K_M", "n_ctx": 156000}"#;
    assert_eq!(
        parse_props(body),
        Some((
            "qwen4".to_string(),
            "Kvark-Sparkle-2.1-35B-A3B-Q4_K_M".to_string()
        ))
    );
}

#[test]
fn parse_props_rejects_malformed() {
    assert!(parse_props("not json").is_none());
    assert!(parse_props(r#"{"model_alias": "qwen4"}"#).is_none());
    assert!(parse_props(r#"{"model_path": "foo"}"#).is_none());
    assert!(parse_props(r#"{"model_alias": 42, "model_path": "foo"}"#).is_none());
}

// ---------------------------------------------------------------------------
// is_projector
// ---------------------------------------------------------------------------

#[test]
fn is_projector_matches_mmproj_substring_case_insensitively() {
    assert!(is_projector("unbound_mmproj"));
    assert!(is_projector("mmproj-Kvark-Sparkle-2.1-35B-A3B-F16"));
    assert!(is_projector("MMProj"));
    assert!(!is_projector("qwen4"));
    assert!(!is_projector("Qwen4-35B-A3B-UD-IQ4_XS"));
}

// ---------------------------------------------------------------------------
// merge_discovered
// ---------------------------------------------------------------------------

fn base_model(name: &str, ctx: Option<u32>) -> DiscoveredModel {
    DiscoveredModel {
        name: name.to_string(),
        context_length: ctx,
        loaded: None,
        vision: None,
    }
}

#[test]
fn merge_fetched_enriches_matched_models() {
    let base = vec![base_model("foo", Some(4096)), base_model("bar", None)];
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "foo".into(),
        vision: true,
        loaded: true,
    }]);
    let merged = merge_discovered(base, &api, &NO_PROPS, false);
    assert_eq!(merged.len(), 2);
    // Matched: vision + loaded from the admin endpoint, context preserved.
    assert_eq!(merged[0].vision, Some(true));
    assert_eq!(merged[0].loaded, Some(true));
    assert_eq!(merged[0].context_length, Some(4096));
    // Unmatched: vision falls back to the default, loaded stays unknown, and
    // a model without `meta.n_ctx` keeps `context_length` None (→ 32768 via
    // `resolve_discovered`).
    assert_eq!(merged[1].vision, Some(false));
    assert_eq!(merged[1].loaded, None);
    assert_eq!(merged[1].context_length, None);
}

#[test]
fn merge_customer_key_marks_all_loaded() {
    let base = vec![base_model("foo", Some(8192))];
    let merged = merge_discovered(base, &ApiModelsState::CustomerKey, &NO_PROPS, true);
    assert_eq!(merged[0].loaded, Some(true));
    assert_eq!(merged[0].vision, Some(true));
    assert_eq!(merged[0].context_length, Some(8192));
}

#[test]
fn merge_unavailable_keeps_loaded_unknown() {
    let base = vec![base_model("foo", None)];
    let merged = merge_discovered(base, &ApiModelsState::Unavailable, &NO_PROPS, false);
    assert_eq!(merged[0].loaded, None);
    assert_eq!(merged[0].vision, Some(false));
}

#[test]
fn merge_default_vision_true_propagates() {
    let base = vec![base_model("foo", None)];
    let merged = merge_discovered(base, &ApiModelsState::Unavailable, &NO_PROPS, true);
    assert_eq!(merged[0].vision, Some(true));
}

#[test]
fn merge_empty_base_is_empty() {
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "foo".into(),
        vision: true,
        loaded: true,
    }]);
    assert!(merge_discovered(Vec::new(), &api, &NO_PROPS, false).is_empty());
}

// ---------------------------------------------------------------------------
// merge_discovered — /props alias bridge
// ---------------------------------------------------------------------------

#[test]
fn merge_props_bridge_resolves_aliased_loaded_model() {
    // The production case: `/v1/models` lists the loaded model under its
    // alias (`qwen4`), `/api/models` lists the same file by name.
    let base = vec![base_model("qwen4", Some(156000))];
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "Kvark-Sparkle-2.1-35B-A3B-Q4_K_M".into(),
        vision: true,
        loaded: true,
    }]);
    let props = PropsState::Fetched {
        alias: "qwen4".into(),
        path: "Kvark-Sparkle-2.1-35B-A3B-Q4_K_M".into(),
    };
    let merged = merge_discovered(base, &api, &props, false);
    assert_eq!(merged[0].vision, Some(true));
    assert_eq!(merged[0].loaded, Some(true));
    assert_eq!(merged[0].context_length, Some(156000));
}

#[test]
fn merge_props_bridge_normalizes_sharded_path() {
    // A sharded loaded file: the api entry id and the props path normalize
    // to the same stem.
    let base = vec![base_model("foo", None)];
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "foo".into(),
        vision: true,
        loaded: true,
    }]);
    let props = PropsState::Fetched {
        alias: "foo".into(),
        path: "dir/foo-00001-of-00002.gguf".into(),
    };
    let merged = merge_discovered(base, &api, &props, false);
    assert_eq!(merged[0].vision, Some(true));
    assert_eq!(merged[0].loaded, Some(true));
}

#[test]
fn merge_props_bridge_miss_keeps_fallback() {
    // Alias matches but the api entry is absent: today's fallback behavior.
    let base = vec![base_model("foo", None)];
    let api = ApiModelsState::Fetched(vec![]);
    let props = PropsState::Fetched {
        alias: "foo".into(),
        path: "missing".into(),
    };
    let merged = merge_discovered(base, &api, &props, true);
    assert_eq!(merged[0].vision, Some(true)); // default_vision, not bridged
    assert_eq!(merged[0].loaded, None);
}

#[test]
fn merge_props_bridge_ignores_non_alias_models() {
    // Only the alias model is bridged; other unmatched models keep the
    // fallback even though props is available.
    let base = vec![base_model("foo", None), base_model("bar", None)];
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "target".into(),
        vision: true,
        loaded: true,
    }]);
    let props = PropsState::Fetched {
        alias: "other".into(),
        path: "target".into(),
    };
    let merged = merge_discovered(base, &api, &props, false);
    assert_eq!(merged[0].vision, Some(false));
    assert_eq!(merged[0].loaded, None);
    assert_eq!(merged[1].vision, Some(false));
    assert_eq!(merged[1].loaded, None);
}

#[test]
fn merge_props_unavailable_matches_pre_bridge_behavior() {
    // Regression guard (R-2): with props unavailable, the alias case falls
    // back exactly as before the bridge existed.
    let base = vec![base_model("qwen4", Some(156000))];
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "Kvark-Sparkle-2.1-35B-A3B-Q4_K_M".into(),
        vision: true,
        loaded: true,
    }]);
    let merged = merge_discovered(base, &api, &NO_PROPS, false);
    assert_eq!(merged[0].vision, Some(false));
    assert_eq!(merged[0].loaded, None);
}
