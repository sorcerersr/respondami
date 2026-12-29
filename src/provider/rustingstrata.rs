//! `RustingStrata` provider — wraps the OpenAI-compatible provider to add
//! RustingStrata-specific model autodetection.
//!
//! `RustingStrata` reports its model state across three endpoints:
//!
//! - `/v1/models` (any valid key, or an open server): the model list with
//!   chat-compatible stem ids; the loaded model carries `meta.n_ctx` (its
//!   context window). An admin key additionally sees all offered models.
//! - `/api/models` (admin key only — customer keys get 403): per-model
//!   `image` (vision support, i.e. an mmproj projector is present) and
//!   `loaded`/`unloaded` state. Its ids are file paths including `.gguf`,
//!   so they are normalized to the `/v1/models` stem space before merging.
//! - `/props` (admin key only): the loaded model's `model_alias` and
//!   `model_path`. When the loaded model is served under a `--router`/`--alias`
//!   name, its `/v1/models` id is the alias while `/api/models` lists the file
//!   by name — `/props` is the only bridge between the two id spaces.
//!
//! The merge degrades gracefully: a 403 means a customer key (whose
//! `/v1/models` lists only loaded models), and an unreachable endpoint leaves
//! the loaded state unknown. Vision always falls back to the configured
//! `vision` default when it cannot be detected. Projector files (ids
//! containing `mmproj`) are filtered out — `RustingStrata` lists them as
//! models, but they are not chat models.
//!
//! Streaming, completion, and ping are delegated to the underlying
//! [`OpenAIProvider`].

use super::openai::OpenAIProvider;
use super::{
    ChatChunk, ChatRequest, CompletionResponse, DiscoveredModel, ProviderError, ProviderTrait,
    RustingStrataSettings,
};
use std::collections::HashMap;
use tokio::sync::mpsc;
use tokio::sync::watch;

/// Timeout for the best-effort discovery fetches (`/api/models`, `/props`)
/// (mirrors the models-list fetch cap in `OpenAIProvider`).
const API_MODELS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Per-model state from the admin-only `/api/models` endpoint.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ApiModelEntry {
    /// Model id normalized to the `/v1/models` stem space.
    pub id: String,
    /// Vision support (`image` field: an mmproj projector is present).
    pub vision: bool,
    /// Currently in memory (`loaded && !unloaded` — excludes auto-unloaded
    /// "asleep" models, which `RustingStrata` still reports as loaded).
    pub loaded: bool,
}

/// Outcome of the best-effort `/api/models` fetch.
#[derive(Debug, Clone)]
pub(crate) enum ApiModelsState {
    /// 200 OK — authoritative per-model vision/loaded data.
    Fetched(Vec<ApiModelEntry>),
    /// 403 — customer key: `/v1/models` lists only loaded models, so every
    /// listed model is loaded by definition.
    CustomerKey,
    /// Network error, 5xx, or unparseable body — loaded state unknown.
    Unavailable,
}

/// Outcome of the best-effort `/props` fetch: the alias↔file bridge for the
/// loaded model.
#[derive(Debug, Clone)]
pub(crate) enum PropsState {
    /// 200 OK — the loaded model's `/v1/models` alias and file path.
    Fetched {
        /// The `model_alias` field: the loaded model's id in `/v1/models`
        /// (router alias, `--alias`, or file stem).
        alias: String,
        /// The `model_path` field: the loaded model's file path (or stem),
        /// normalized through [`normalize_model_id`] before map lookup.
        path: String,
    },
    /// 403 (customer key), network error, or unparseable body — no bridge.
    Unavailable,
}

/// Parse a `/props` response body into the `(model_alias, model_path)` pair.
///
/// Tolerant: `None` on a non-JSON body or a missing/non-string `model_alias`
/// or `model_path` field (the caller degrades to [`PropsState::Unavailable`]).
#[must_use]
pub(crate) fn parse_props(body: &str) -> Option<(String, String)> {
    let value = serde_json::from_str::<serde_json::Value>(body).ok()?;
    let alias = value.get("model_alias")?.as_str()?.to_string();
    let path = value.get("model_path")?.as_str()?.to_string();
    Some((alias, path))
}

/// Whether a discovered id names a vision projector file rather than a chat
/// model.
///
/// `RustingStrata` lists every `.gguf` under its models directory as a model,
/// including mmproj projector files (`mmproj-*.gguf`, or user-named ones like
/// `unbound_mmproj.gguf`). The id contains `mmproj` case-insensitively; no
/// server-side flag distinguishes projectors, so this substring rule is the
/// only available signal. Trade-off: a chat model named with "mmproj"
/// anywhere would be hidden.
#[must_use]
pub(crate) fn is_projector(id: &str) -> bool {
    id.to_ascii_lowercase().contains("mmproj")
}

/// Normalize a `/api/models` id to the `/v1/models` stem space.
///
/// The two endpoints use different id formats: `/v1/models` ids are chat
/// stems (basename without `.gguf`, or a `--router` alias), while
/// `/api/models` ids are file paths including the extension. This mirrors
/// `RustingStrata`'s own `model_name` logic: basename → strip a
/// `-00001-of-0000N` shard suffix → strip `.gguf`. Router aliases (no
/// extension, no shard) pass through unchanged.
#[must_use]
pub(crate) fn normalize_model_id(id: &str) -> String {
    let basename = id.rsplit('/').next().unwrap_or(id);
    let stem = strip_shard_suffix(basename);
    stem.strip_suffix(".gguf").unwrap_or(stem).to_string()
}

/// Strip a split-model shard suffix (`-00001-of-00003`) from a `.gguf` file
/// name, mirroring `RustingStrata`'s `serve::shard_parts`. Returns the input
/// unchanged when it is not a well-formed shard name.
fn strip_shard_suffix(name: &str) -> &str {
    let Some(head) = name.strip_suffix(".gguf") else {
        return name;
    };
    let Some((stem, total)) = head.rsplit_once("-of-") else {
        return name;
    };
    let Some((base, index)) = stem.rsplit_once('-') else {
        return name;
    };
    let is_shard_num = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    if is_shard_num(total) && is_shard_num(index) {
        base
    } else {
        name
    }
}

/// Parse an `/api/models` response body into normalized per-model entries.
///
/// Tolerant: `None` on a non-JSON body or a missing/non-array `models` field
/// (the caller degrades to [`ApiModelsState::Unavailable`]). Entries without
/// an `id` are skipped; projector files (ids containing `mmproj`, see
/// [`is_projector`]) are dropped; `loaded && !unloaded` yields the in-memory
/// state.
#[must_use]
pub(crate) fn parse_api_models(body: &str) -> Option<Vec<ApiModelEntry>> {
    let value = serde_json::from_str::<serde_json::Value>(body).ok()?;
    let models = value.get("models")?.as_array()?;
    Some(
        models
            .iter()
            .filter_map(|m| {
                let id = m.get("id")?.as_str()?;
                if id.is_empty() {
                    return None;
                }
                let id = normalize_model_id(id);
                if is_projector(&id) {
                    return None;
                }
                let loaded = m
                    .get("loaded")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let unloaded = m
                    .get("unloaded")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                Some(ApiModelEntry {
                    id,
                    vision: m
                        .get("image")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                    loaded: loaded && !unloaded,
                })
            })
            .collect(),
    )
}

/// Merge the `/v1/models` base list with the `/api/models` state.
///
/// Enriches each base model in place: `vision` and `loaded` are set from the
/// admin endpoint when available; otherwise `vision` falls back to
/// `default_vision` and `loaded` stays `None` (unknown) — except for a
/// customer key, where every listed model is loaded by definition.
///
/// An unmatched base model whose name equals the `/props` `model_alias` is
/// bridged through the normalized `model_path`: the loaded model served under
/// a router/alias name appears in `/api/models` under its file name, so the
/// alias entry would otherwise never match. A bridge hit transfers the api
/// entry's `vision`/`loaded`; a miss keeps the fallback.
#[must_use]
pub(crate) fn merge_discovered(
    base: Vec<DiscoveredModel>,
    api: &ApiModelsState,
    props: &PropsState,
    default_vision: bool,
) -> Vec<DiscoveredModel> {
    match api {
        ApiModelsState::Fetched(entries) => {
            let map: HashMap<&str, &ApiModelEntry> =
                entries.iter().map(|e| (e.id.as_str(), e)).collect();
            base.into_iter()
                .map(|mut m| {
                    if let Some(entry) = map.get(m.name.as_str()) {
                        m.vision = Some(entry.vision);
                        m.loaded = Some(entry.loaded);
                    // Not in the admin list: fall back for vision, keep
                    // loaded unknown — unless the `/props` bridge maps
                    // this alias to a known file (see fn docs).
                    } else {
                        m.vision = Some(default_vision);
                        if let PropsState::Fetched { alias, path } = props
                            && m.name == *alias
                            && let Some(entry) = map.get(normalize_model_id(path).as_str())
                        {
                            m.vision = Some(entry.vision);
                            m.loaded = Some(entry.loaded);
                        }
                    }
                    m
                })
                .collect()
        }
        ApiModelsState::CustomerKey => base
            .into_iter()
            .map(|mut m| {
                m.loaded = Some(true);
                m.vision = Some(default_vision);
                m
            })
            .collect(),
        ApiModelsState::Unavailable => base
            .into_iter()
            .map(|mut m| {
                m.vision = Some(default_vision);
                m
            })
            .collect(),
    }
}

/// Derive the server root URL (without the `/v1` suffix) from a configured
/// base URL, for endpoints that live outside the `OpenAI` path (`/api/models`).
#[must_use]
pub(crate) fn root_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
}

/// Provider for `RustingStrata` inference servers.
///
/// Wraps an [`OpenAIProvider`] (shared streaming/request machinery) and adds
/// the two-endpoint `/v1/models` + `/api/models` discovery with graceful
/// degradation for customer keys.
pub struct RustingStrataProvider {
    inner: OpenAIProvider,
    /// Root-derived `/api/models` endpoint (the admin-only vision/loaded
    /// source), kept separate because the inner provider's URL is canonicalized
    /// to include `/v1`.
    api_models_url: String,
    /// Root-derived `/props` endpoint (the admin-only alias↔file bridge).
    props_url: String,
    /// Configured vision fallback for models whose support cannot be detected.
    default_vision: bool,
    /// API key for the `/api/models` fetch (the inner provider's copy is
    /// private and only used for the `OpenAI` wire path).
    api_key: String,
}

impl std::fmt::Debug for RustingStrataProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RustingStrataProvider")
            .field("inner", &self.inner)
            .field("api_models_url", &self.api_models_url)
            .field("props_url", &self.props_url)
            .field("default_vision", &self.default_vision)
            .finish_non_exhaustive()
    }
}

impl RustingStrataProvider {
    /// Create a `RustingStrata` provider from settings.
    #[must_use]
    pub fn from_settings(settings: &RustingStrataSettings) -> Self {
        let openai_settings = super::OpenAISettings {
            url: settings.url.clone(),
            api_key: settings.api_key.clone(),
        };
        Self {
            inner: OpenAIProvider::from_settings(&openai_settings)
                .with_thinking_control(super::openai::ThinkingControl::RustingStrata),
            api_models_url: format!("{}/api/models", root_url(&settings.url)),
            props_url: format!("{}/props", root_url(&settings.url)),
            default_vision: settings.vision,
            api_key: settings.api_key.clone(),
        }
    }

    /// Clone the provider (rebuilds the inner `OpenAI` provider).
    #[must_use]
    pub fn clone_provider(&self) -> Self {
        Self {
            inner: self.inner.clone_provider(),
            api_models_url: self.api_models_url.clone(),
            props_url: self.props_url.clone(),
            default_vision: self.default_vision,
            api_key: self.api_key.clone(),
        }
    }

    /// List models: the `/v1/models` base list enriched with the
    /// `/api/models` vision/loaded state and the `/props` alias bridge.
    ///
    /// Both extra fetches are best-effort and never fail the list — see
    /// [`ApiModelsState`] and [`PropsState`] for the degradation paths.
    pub(super) async fn list_models_inner(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        let body = self.inner.fetch_models_body().await?;
        // The rich parser already reads `meta.n_ctx` into `context_length`;
        // `loaded`/`vision` come back `None` (RustingStrata does not report
        // them in llama.cpp's shape) and are filled by the merge below.
        // Projector files are dropped here so they never reach the picker.
        let base: Vec<DiscoveredModel> = super::openai::parse_models_rich(&body)
            .into_iter()
            .filter(|m| !is_projector(&m.name))
            .collect();
        let api = self.fetch_api_models().await;
        let props = self.fetch_props().await;
        Ok(merge_discovered(base, &api, &props, self.default_vision))
    }

    /// Best-effort fetch of the admin-only `/api/models` endpoint.
    ///
    /// Never returns an error: 403 maps to [`ApiModelsState::CustomerKey`],
    /// everything else that is not a clean 200 maps to
    /// [`ApiModelsState::Unavailable`].
    async fn fetch_api_models(&self) -> ApiModelsState {
        let mut req = self
            .inner
            .http_client()
            .get(&self.api_models_url)
            .timeout(API_MODELS_TIMEOUT);
        if !self.api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.api_key));
        }
        let response = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("RustingStrata /api/models fetch failed: {e}");
                return ApiModelsState::Unavailable;
            }
        };
        if response.status() == reqwest::StatusCode::FORBIDDEN {
            return ApiModelsState::CustomerKey;
        }
        if !response.status().is_success() {
            tracing::debug!(
                status = %response.status(),
                "RustingStrata /api/models returned non-success"
            );
            return ApiModelsState::Unavailable;
        }
        match response.text().await {
            Ok(body) => match parse_api_models(&body) {
                Some(entries) => ApiModelsState::Fetched(entries),
                None => ApiModelsState::Unavailable,
            },
            Err(e) => {
                tracing::debug!("RustingStrata /api/models body unreadable: {e}");
                ApiModelsState::Unavailable
            }
        }
    }

    /// Best-effort fetch of the admin-only `/props` endpoint (the alias↔file
    /// bridge for the loaded model).
    ///
    /// Never returns an error: everything that is not a clean 200 with a
    /// parseable body maps to [`PropsState::Unavailable`] (customer keys get
    /// 403, which degrades the same way — their branch of the merge never
    /// needs the bridge).
    async fn fetch_props(&self) -> PropsState {
        let mut req = self
            .inner
            .http_client()
            .get(&self.props_url)
            .timeout(API_MODELS_TIMEOUT);
        if !self.api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.api_key));
        }
        let response = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("RustingStrata /props fetch failed: {e}");
                return PropsState::Unavailable;
            }
        };
        if !response.status().is_success() {
            tracing::debug!(
                status = %response.status(),
                "RustingStrata /props returned non-success"
            );
            return PropsState::Unavailable;
        }
        match response.text().await {
            Ok(body) => match parse_props(&body) {
                Some((alias, path)) => PropsState::Fetched { alias, path },
                None => PropsState::Unavailable,
            },
            Err(e) => {
                tracing::debug!("RustingStrata /props body unreadable: {e}");
                PropsState::Unavailable
            }
        }
    }
}

#[async_trait::async_trait]
impl ProviderTrait for RustingStrataProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(self.clone_provider())
    }

    async fn stream_chat(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        self.inner.stream_chat(req, tx, cancel_rx).await
    }

    async fn complete(&self, req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        self.inner.complete(req).await
    }

    async fn ping(&self, model: &str) -> Result<(), ProviderError> {
        self.inner.ping(model).await
    }

    async fn list_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        self.list_models_inner().await
    }
}
