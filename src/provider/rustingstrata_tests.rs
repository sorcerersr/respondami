//! Tests for the `RustingStrata` provider's pure functions: id normalization,
//! `/api/models` parsing, and the two-endpoint merge.

use super::DiscoveredModel;
use super::rustingstrata::{
    ApiModelEntry, ApiModelsState, merge_discovered, normalize_model_id, parse_api_models, root_url,
};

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
    let merged = merge_discovered(base, &api, false);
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
    let merged = merge_discovered(base, &ApiModelsState::CustomerKey, true);
    assert_eq!(merged[0].loaded, Some(true));
    assert_eq!(merged[0].vision, Some(true));
    assert_eq!(merged[0].context_length, Some(8192));
}

#[test]
fn merge_unavailable_keeps_loaded_unknown() {
    let base = vec![base_model("foo", None)];
    let merged = merge_discovered(base, &ApiModelsState::Unavailable, false);
    assert_eq!(merged[0].loaded, None);
    assert_eq!(merged[0].vision, Some(false));
}

#[test]
fn merge_default_vision_true_propagates() {
    let base = vec![base_model("foo", None)];
    let merged = merge_discovered(base, &ApiModelsState::Unavailable, true);
    assert_eq!(merged[0].vision, Some(true));
}

#[test]
fn merge_empty_base_is_empty() {
    let api = ApiModelsState::Fetched(vec![ApiModelEntry {
        id: "foo".into(),
        vision: true,
        loaded: true,
    }]);
    assert!(merge_discovered(Vec::new(), &api, false).is_empty());
}
