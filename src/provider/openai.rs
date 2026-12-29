//! OpenAI-compatible provider implementation.
//!
//! Maps `OpenAI` Chat Completions API to the normalized provider abstraction.
//! Serves llama.cpp, Ollama, vLLM, and `OpenAI` endpoints. The `LlamaCpp`
//! provider (see `llamacpp.rs`) wraps this one to add llama.cpp-specific
//! model autodetection.

use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::types::chat::{
    ChatCompletionMessageToolCall, ChatCompletionMessageToolCalls,
    ChatCompletionRequestAssistantMessageArgs, ChatCompletionRequestMessage,
    ChatCompletionRequestMessageContentPartImage, ChatCompletionRequestMessageContentPartText,
    ChatCompletionRequestSystemMessageArgs, ChatCompletionRequestToolMessageArgs,
    ChatCompletionRequestUserMessageArgs, ChatCompletionRequestUserMessageContent,
    ChatCompletionRequestUserMessageContentPart, ChatCompletionTool, ChatCompletionTools,
    CreateChatCompletionRequest, CreateChatCompletionRequestArgs, CreateChatCompletionResponse,
    FunctionCall, FunctionObject, ImageUrl,
};

use super::{
    ChatChunk, ChatRequest, CompletionResponse, DiscoveredModel, Message, OpenAISettings,
    ProviderError, ProviderTrait, ThinkingLevel, is_context_overflow,
};
use crate::session::Usage;
use std::sync::Mutex;
use std::time::Instant;
use tokio::sync::mpsc;
use tokio::sync::watch;

/// User-Agent string for HTTP requests to the provider.
const USER_AGENT: &str = concat!("Respondami/", env!("CARGO_PKG_VERSION"));

/// 30s cache for `/v1/models` response bodies, keyed by endpoint URL. Avoids
/// hammering the endpoint on every `/model` picker open. Stores the raw body
/// so the `OpenAI` and `LlamaCpp` providers can each parse it their way.
static MODEL_CACHE: Mutex<Option<(String, Instant, String)>> = Mutex::new(None);
const MODEL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Which discovery source the inner provider should use for `reasoning_effort`.
///
/// Set by the `LlamaCpp`/`RustingStrata`/`Basalt` wrappers; the generic `OpenAI`
/// provider sends blindly (no discovery source). The wire field itself is
/// identical for all four.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ThinkingControl {
    /// llama.cpp: supported levels from `GET /props` `chat_template_caps`.
    LlamaCpp,
    /// `RustingStrata`: supported levels from the cached `/v1/models` body.
    RustingStrata,
    /// Basalt: supported levels from `reasoning.supported_efforts` in the
    /// cached `/v1/models` body.
    Basalt,
    /// Generic OpenAI-compatible: no discovery, blind-send + downgrade-retry.
    #[default]
    OpenAI,
}

/// One cached discovery result: the raw server-reported level strings for a
/// `(url, model, control)` triple, or `None` when discovery was unavailable
/// (probe failed / field absent). `None` is cached too, so a dead `/props`
/// is not re-probed on every request within the TTL. The control is part of
/// the key: switching provider type at the same URL+model must not reuse
/// another engine's supported-level set.
#[derive(Debug, Clone)]
struct EffortCacheEntry {
    url: String,
    model: String,
    thinking: ThinkingControl,
    supported: Option<Vec<String>>,
    at: Instant,
}

/// 30s cache for discovered `reasoning_effort` levels, keyed by
/// `(url, model, control)`. Mirrors `MODEL_CACHE`; a static so it survives
/// `clone_provider()` rebuilds.
static EFFORT_CACHE: Mutex<Option<EffortCacheEntry>> = Mutex::new(None);
const EFFORT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Timeout for best-effort effort-discovery probes (mirrors the models-list
/// fetch cap): a slow `/props` must not stall a turn.
const DISCOVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Maximum downgrade retries after a 400 that carried `reasoning_effort`
/// before the field is dropped and the server default used.
const MAX_EFFORT_DOWNGRADE_ATTEMPTS: u8 = 2;

/// Provider for OpenAI-compatible endpoints (llama.cpp, Ollama, vLLM, `OpenAI`).
///
/// `url`/`api_key` duplicate data held inside `client`'s `OpenAIConfig`, but
/// async-openai 0.42.2 exposes no public getters for them, and the raw
/// reqwest streaming path needs both — the duplication is unavoidable until
/// the dependency grows accessors.
pub struct OpenAIProvider {
    url: String,
    api_key: String,
    client: Client<OpenAIConfig>,
    http_client: reqwest::Client,
    /// Discovery source for `reasoning_effort`; wrappers set this after
    /// `from_settings`.
    thinking: ThinkingControl,
}

impl std::fmt::Debug for OpenAIProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAIProvider")
            .field("url", &self.url)
            .field("api_key", &"[redacted]")
            .finish()
    }
}

impl OpenAIProvider {
    /// Create an OpenAI-compatible provider from settings.
    ///
    /// # Panics
    ///
    /// - If `reqwest::Client::builder().build()` fails (extremely rare, only on
    ///   misconfigured HTTP stack).
    #[must_use]
    pub fn from_settings(settings: &OpenAISettings) -> Self {
        // M-12: canonicalize the base once so the async-openai `api_base`
        // (complete_inner) and the hand-built streaming URL agree with the
        // models endpoint on `/v1`.
        let base = canonical_base(&settings.url);
        // M-2 (review pass 4): make the normalization visible — if a
        // root-only server ever breaks, this line points at the cause.
        // Compare against the slash-trimmed original so a trailing-slash-only
        // difference doesn't warn.
        if base != settings.url.trim_end_matches('/') {
            tracing::warn!(
                configured = %settings.url,
                canonical = %base,
                "OpenAI base URL normalized (appended /v1) — chat requests will use the /v1 path"
            );
        }
        let mut cfg = OpenAIConfig::new().with_api_base(&base);
        if !settings.api_key.is_empty() {
            cfg = cfg.with_api_key(&settings.api_key);
        }
        Self {
            url: base,
            api_key: settings.api_key.clone(),
            client: Client::with_config(cfg),
            http_client: reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .build()
                .expect("reqwest client build"),
            thinking: ThinkingControl::default(),
        }
    }

    /// Tag this provider with a discovery source (set by the `LlamaCpp` /
    /// `RustingStrata` wrappers; `from_settings` defaults to `OpenAI`).
    #[must_use]
    pub(crate) fn with_thinking_control(mut self, thinking: ThinkingControl) -> Self {
        self.thinking = thinking;
        self
    }

    /// Clone the provider (rebuilds internal client from settings).
    #[must_use]
    pub fn clone_provider(&self) -> Self {
        Self {
            url: self.url.clone(),
            api_key: self.api_key.clone(),
            client: self.client.clone(),
            http_client: self.http_client.clone(),
            thinking: self.thinking,
        }
    }

    /// The underlying HTTP client, for sibling providers that need custom
    /// authenticated GETs outside the `OpenAI` wire path (e.g. `RustingStrata`'s
    /// `/api/models`).
    #[must_use]
    pub(crate) fn http_client(&self) -> &reqwest::Client {
        &self.http_client
    }

    // -----------------------------------------------------------------------
    // Streaming chat
    // -----------------------------------------------------------------------

    pub(super) async fn stream_chat_inner(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        let openai_req = build_openai_request(req, true);
        let base_json = serde_json::to_value(&openai_req).map_err(ProviderError::Serialization)?;

        // Resolve the wire `reasoning_effort` once, against what the loaded
        // model supports (cached discovery; blind-send when unknown). A
        // `None` thinking_level leaves the request byte-identical to before.
        // `supported` is kept for the downgrade path, which steps through
        // the discovered set instead of guessing canonical neighbours.
        let mut supported: Option<Vec<String>> = None;
        let mut current: Option<(ThinkingLevel, String)> = match req.thinking_level {
            Some(desired) => {
                supported = self.discover_supported(&req.model).await;
                let wire = resolve_effort(desired, supported.as_deref());
                if wire.as_deref() != Some(desired.label()) {
                    tracing::debug!(
                        configured = desired.label(),
                        sent = wire.as_deref().unwrap_or("<dropped>"),
                        "reasoning_effort clamped by discovery"
                    );
                }
                wire.and_then(|w| ThinkingLevel::from_server_str(&w).map(|level| (level, w)))
            }
            None => None,
        };

        let url = format!("{}/chat/completions", self.url);
        let mut downgrades: u8 = 0;
        let mut dropped = false;

        loop {
            let mut request_json = inject_reasoning_content(base_json.clone(), &req.messages);
            if let Some((_, wire)) = &current {
                request_json["reasoning_effort"] = serde_json::Value::String(wire.clone());
            }
            let request_body =
                serde_json::to_string(&request_json).map_err(ProviderError::Serialization)?;

            // Write request to turn capture if active
            if let Some(capture) = crate::sse_debug::current_turn() {
                capture.write_request(&request_body);
            }

            // Debug logging: request details for tracing empty response issues
            tracing::debug!(
                messages = req.messages.len(),
                body_bytes = request_body.len(),
                model = %req.model,
                reasoning_effort = current.as_ref().map(|(_, w)| w.as_str()),
                "Sending chat completion request"
            );

            let mut req_builder = self
                .http_client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept", "text/event-stream")
                .body(request_body);

            if !self.api_key.is_empty() {
                req_builder =
                    req_builder.header("Authorization", format!("Bearer {}", self.api_key));
            }

            let response = req_builder
                .send()
                .await
                .map_err(|e| ProviderError::Network(std::io::Error::other(e)))?;

            if response.status().is_success() {
                return super::sse::parse_sse_stream(
                    response,
                    tx,
                    cancel_rx,
                    crate::sse_debug::current_turn().as_ref(),
                )
                .await;
            }

            let status = response.status().as_u16();

            // Extract Retry-After header for rate limit responses
            let retry_after = response
                .headers()
                .get("Retry-After")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(std::time::Duration::from_secs);

            let body = match response.text().await {
                Ok(text) => text,
                Err(e) => {
                    return Err(ProviderError::Http {
                        status,
                        body: format!("(failed to read body: {e})"),
                        retry_after,
                    });
                }
            };
            if is_context_overflow(status, &body) {
                return Err(ProviderError::ContextOverflow {
                    detail: format!("HTTP {}: {}", status, body.trim()),
                });
            }
            // 400 with `reasoning_effort` present *and* named in the error
            // body: the server rejected the level (discovery wrong/stale,
            // or blind-send guessed too high). Step one level down and
            // retry, at most twice; then drop the field and use the server
            // default. Never exceeds the configured level — downgrades only
            // move down. A 400 that does not mention `reasoning_effort`
            // (bad model, bad tool schema, …) is returned as-is rather than
            // re-uploading the full context for no reason.
            if !dropped && should_downgrade(status, current.is_some(), &body) {
                if downgrades < MAX_EFFORT_DOWNGRADE_ATTEMPTS {
                    downgrades += 1;
                    self.invalidate_effort_cache(&req.model);
                    current = current.and_then(|(level, _)| {
                        next_supported_below(supported.as_deref(), level).or_else(|| {
                            level
                                .step_down()
                                .map(|next| (next, next.label().to_string()))
                        })
                    });
                    if current.is_none() {
                        dropped = true;
                    }
                    continue;
                }
                dropped = true;
                current = None;
                self.invalidate_effort_cache(&req.model);
                continue;
            }
            return Err(ProviderError::Http {
                status,
                body,
                retry_after,
            });
        }
    }

    /// Discover the supported `reasoning_effort` levels for `model`.
    ///
    /// Lazily probes the control-specific source on first use for a
    /// `(url, model, control)` triple and caches the result (including
    /// `None` = unavailable) for [`EFFORT_CACHE_TTL`]. Discovery never
    /// fails a turn: any probe error degrades to `None` (blind-send).
    async fn discover_supported(&self, model: &str) -> Option<Vec<String>> {
        {
            let guard = EFFORT_CACHE.lock().unwrap();
            if let Some(entry) = guard.as_ref()
                && entry.url == self.url
                && entry.model == model
                && entry.thinking == self.thinking
                && entry.at.elapsed() < EFFORT_CACHE_TTL
            {
                return entry.supported.clone();
            }
        }
        let supported = match self.thinking {
            ThinkingControl::OpenAI => None,
            ThinkingControl::RustingStrata => match self.fetch_models_body().await {
                Ok(body) => parse_rustingstrata_efforts(&body, model),
                Err(e) => {
                    tracing::debug!("RustingStrata /v1/models effort discovery failed: {e}");
                    None
                }
            },
            ThinkingControl::Basalt => match self.fetch_models_body().await {
                Ok(body) => parse_basalt_efforts(&body, model),
                Err(e) => {
                    tracing::debug!("Basalt /v1/models effort discovery failed: {e}");
                    None
                }
            },
            ThinkingControl::LlamaCpp => self.fetch_llamacpp_props(model).await,
        };
        let mut guard = EFFORT_CACHE.lock().unwrap();
        *guard = Some(EffortCacheEntry {
            url: self.url.clone(),
            model: model.to_string(),
            thinking: self.thinking,
            supported: supported.clone(),
            at: Instant::now(),
        });
        supported
    }

    /// Drop the cached discovery entry for `model` (a 400 means it was
    /// wrong or stale).
    fn invalidate_effort_cache(&self, model: &str) {
        let mut guard = EFFORT_CACHE.lock().unwrap();
        if let Some(entry) = guard.as_ref()
            && entry.url == self.url
            && entry.model == model
            && entry.thinking == self.thinking
        {
            *guard = None;
        }
    }

    /// Best-effort `GET /props?model=…` for llama.cpp effort discovery.
    ///
    /// `None` on any non-success response, network error, or unparseable
    /// body — the caller degrades to blind-send.
    async fn fetch_llamacpp_props(&self, model: &str) -> Option<Vec<String>> {
        let url = format!(
            "{}/props?model={}",
            server_root(&self.url),
            percent_encode(model)
        );
        let mut req = self.http_client.get(&url).timeout(DISCOVERY_TIMEOUT);
        if !self.api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.api_key));
        }
        let response = match req.send().await {
            Ok(response) => response,
            Err(e) => {
                tracing::debug!("llama.cpp /props discovery fetch failed: {e}");
                return None;
            }
        };
        if !response.status().is_success() {
            tracing::debug!(
                status = %response.status(),
                "llama.cpp /props discovery returned non-success"
            );
            return None;
        }
        match response.text().await {
            Ok(body) => parse_llamacpp_efforts(&body),
            Err(e) => {
                tracing::debug!("llama.cpp /props body unreadable: {e}");
                None
            }
        }
    }

    // -----------------------------------------------------------------------
    // Non-streaming completion (for compaction)
    // -----------------------------------------------------------------------

    pub(super) async fn complete_inner(
        &self,
        req: &ChatRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let request = build_openai_request(req, false);

        let response = self
            .client
            .chat()
            .create(request)
            .await
            // M-1 (review pass 1): same mapping as ping_inner — an API error
            // keeps its real status (a 401 during compaction must not be
            // reported as "connection refused" nor burn the retry budget).
            .map_err(map_openai_error)?;

        parse_completion_response(response)
    }

    // -----------------------------------------------------------------------
    // Model discovery
    // -----------------------------------------------------------------------

    /// Fetch the raw `/v1/models` response body, using the 30s cache.
    ///
    /// Exposed to the `LlamaCpp` provider so it can rich-parse the same body
    /// without re-fetching. The `OpenAI` provider parses it with the basic
    /// parser (no `loaded`/`vision`).
    pub(crate) async fn fetch_models_body(&self) -> Result<String, ProviderError> {
        // Check the 30s cache first (keyed by endpoint URL).
        {
            let guard = MODEL_CACHE.lock().unwrap();
            if let Some((url, at, body)) = guard.as_ref()
                && url == &self.url
                && at.elapsed() < MODEL_CACHE_TTL
            {
                return Ok(body.clone());
            }
        }

        let endpoint = models_endpoint_url(&self.url);
        let mut req_builder = self.http_client.get(&endpoint);
        if !self.api_key.is_empty() {
            req_builder = req_builder.header("Authorization", format!("Bearer {}", self.api_key));
        }
        // 5s cap on the models-list fetch: it is a quick metadata call, and
        // a slow/unreachable server should not stall startup longer than this
        // (review L-16).
        let response = req_builder
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| ProviderError::Network(std::io::Error::other(e)))?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::Http {
                status,
                body,
                retry_after: None,
            });
        }

        let body = response.text().await.unwrap_or_default();

        // Store the raw body in the cache.
        {
            let mut guard = MODEL_CACHE.lock().unwrap();
            *guard = Some((self.url.clone(), Instant::now(), body.clone()));
        };

        Ok(body)
    }

    /// List models, parsing the body with the basic parser (no `loaded`/`vision`).
    pub(super) async fn list_models_inner(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        let body = self.fetch_models_body().await?;
        Ok(parse_models_basic(&body))
    }

    // -----------------------------------------------------------------------
    // Health check
    // -----------------------------------------------------------------------

    pub(super) async fn ping_inner(&self, model: &str) -> Result<(), ProviderError> {
        // Simple HEAD-style check: try a minimal chat completion with the
        // configured model (some endpoints reject unknown model names).
        let request = CreateChatCompletionRequestArgs::default()
            .model(model)
            .messages(vec![ChatCompletionRequestMessage::User(
                ChatCompletionRequestUserMessageArgs::default()
                    .content("ping")
                    .build()
                    .expect("invalid"),
            )])
            .max_completion_tokens(1u32)
            .build()
            .expect("invalid");

        match self.client.chat().create(request).await {
            Ok(_) => Ok(()),
            // M-11: preserve the real failure (see `map_openai_error`).
            Err(e) => Err(map_openai_error(e)),
        }
    }
}

/// Map an async-openai client error to a [`ProviderError`] (M-11).
///
/// An API error carries the HTTP status and the provider's message — a 401
/// (bad key) or 404 (wrong model) must not be reported as "connection
/// refused", and must classify correctly via `is_retryable` (401 → not
/// retryable, 5xx → retryable). Only transport failures map to `Network`.
#[must_use]
pub(crate) fn map_openai_error(e: async_openai::error::OpenAIError) -> ProviderError {
    match e {
        async_openai::error::OpenAIError::ApiError(api_err) => ProviderError::Http {
            status: api_err.status_code.as_u16(),
            body: api_err.api_error.to_string(),
            retry_after: None,
        },
        other => ProviderError::Network(std::io::Error::other(other)),
    }
}

/// Map a non-streaming completion response to the normalized form.
///
/// Empty `choices` is an error, not a silent empty string: the LLM compaction
/// path handles `Err` with a no-summary fallback, so a malformed response must
/// not masquerade as an empty summary.
///
/// # Errors
///
/// - [`ProviderError::EmptyResponse`] when the response carries no choices.
pub(crate) fn parse_completion_response(
    response: CreateChatCompletionResponse,
) -> Result<CompletionResponse, ProviderError> {
    let content = response
        .choices
        .first()
        .and_then(|c| c.message.content.clone())
        .ok_or_else(|| ProviderError::EmptyResponse {
            detail: "non-streaming completion returned no choices".to_string(),
        })?;

    let usage = response.usage.map(|u| Usage {
        prompt_tokens: u.prompt_tokens,
        completion_tokens: u.completion_tokens,
        total_tokens: u.total_tokens,
    });

    Ok(CompletionResponse { content, usage })
}

/// Canonicalize a base URL by ensuring it ends with `/v1`.
///
/// M-12: the chat paths (`/chat/completions`, async-openai `api_base`) and the
/// models path (`/v1/models`) must agree on whether `/v1` is part of the base.
/// Normalizing here — appending `/v1` when absent — targets the common
/// OpenAI-compatible servers (llama.cpp, Ollama, vLLM) that serve chat under
/// `/v1`; a base that already ends in a version marker is untouched.
///
/// Caveat (review pass 2, M-1): a server that serves chat at the *root* only
/// (no `/v1` prefix at all) would break — such servers are rare among
/// OpenAI-compatible providers. If it ever bites, the fallback is a
/// per-provider config flag, not a silent guess here.
///
/// H-1 (review pass 1): a base whose last path segment is any version marker
/// (`/v2`, `/v4`, …) is left untouched — appending `/v1` to
/// `https://open.bigmodel.cn/api/paas/v4` would produce `.../v4/v1` and break
/// a working config. Only unversioned bases gain `/v1`.
///
/// Examples:
/// - `http://localhost:8080` → `http://localhost:8080/v1`
/// - `http://localhost:8080/v1` → `http://localhost:8080/v1`
/// - `http://localhost:8080/v1/` → `http://localhost:8080/v1`
/// - `https://open.bigmodel.cn/api/paas/v4` → unchanged
#[must_use]
pub(crate) fn canonical_base(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let last_segment = trimmed.rsplit('/').next().unwrap_or("");
    // Version marker: `v` followed by an alphanumeric suffix (e.g. `v1`, `v4`,
    // `v1beta`, `v1alpha`) — M-1 (review pass 7): digit-only matching missed
    // the beta/alpha suffixes and appended `/v1` to working configs.
    let is_versioned = last_segment.len() >= 2
        && last_segment.starts_with('v')
        && last_segment[1..].bytes().all(|b| b.is_ascii_alphanumeric());
    if is_versioned {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// Server root (without a version segment) for endpoints outside the API
/// path (`/props`): strips a trailing `v<alnum>` segment such as `/v1` or
/// `/v4`, mirroring [`canonical_base`]'s version detection. A base with no
/// version segment is returned unchanged.
#[must_use]
pub(crate) fn server_root(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let last_segment = trimmed.rsplit('/').next().unwrap_or("");
    let is_versioned = last_segment.len() >= 2
        && last_segment.starts_with('v')
        && last_segment[1..].bytes().all(|b| b.is_ascii_alphanumeric());
    if is_versioned {
        trimmed
            .rsplit_once('/')
            .map_or(trimmed, |(root, _)| root)
            .to_string()
    } else {
        trimmed.to_string()
    }
}

/// Build the `/v1/models` endpoint URL from the base URL.
///
/// Handles base URLs with or without a trailing `/v1` and with or without a
/// trailing slash. Examples:
/// - `http://localhost:8080` → `http://localhost:8080/v1/models`
/// - `http://localhost:8080/v1` → `http://localhost:8080/v1/models`
/// - `http://localhost:8080/v1/` → `http://localhost:8080/v1/models`
#[must_use]
pub(crate) fn models_endpoint_url(base_url: &str) -> String {
    format!("{}/models", canonical_base(base_url))
}

/// Resolve the wire `reasoning_effort` string for a configured level.
///
/// With known supported levels, returns the server's own raw string for the
/// highest supported level at or below `desired` (flooring at the lowest
/// supported level when all are above `desired` — the one case where the
/// sent level exceeds `desired`, deliberate per R-5 so a `none` request on a
/// reasoning-only engine still reasons at its minimum), so `off` is sent
/// back as `"off"` rather than normalised. With no usable discovery
/// (`None`, empty, or unrecognisable levels) sends `desired` blindly.
#[must_use]
pub(crate) fn resolve_effort(
    desired: ThinkingLevel,
    supported: Option<&[String]>,
) -> Option<String> {
    let Some(levels) = supported else {
        return Some(desired.label().to_string());
    };
    let parsed: Vec<(u8, &String)> = levels
        .iter()
        .filter_map(|raw| ThinkingLevel::from_server_str(raw).map(|level| (level.rank(), raw)))
        .collect();
    if parsed.is_empty() {
        return Some(desired.label().to_string());
    }
    let at_or_below = parsed
        .iter()
        .filter(|(rank, _)| *rank <= desired.rank())
        .max_by_key(|(rank, _)| *rank);
    let chosen = at_or_below.or_else(|| parsed.iter().min_by_key(|(rank, _)| *rank))?;
    Some(chosen.1.clone())
}

/// Whether a non-success chat response qualifies for the effort downgrade
/// retry: an HTTP 400 on a request that carried `reasoning_effort`, with
/// the error body naming the field — either as the wire name
/// (`reasoning_effort`) or in the space form template rejections use
/// (`reasoning effort`). Unrelated 400s (bad model, bad tool schema) are
/// excluded so they are not retried with a re-uploaded context.
#[must_use]
pub(crate) fn should_downgrade(status: u16, carried_effort: bool, body: &str) -> bool {
    if status != 400 || !carried_effort {
        return false;
    }
    let lowered = body.to_ascii_lowercase();
    lowered.contains("reasoning_effort") || lowered.contains("reasoning effort")
}

/// The next `(level, wire string)` strictly below `current` from the
/// discovered supported set, preferring the server's own raw spelling.
///
/// `None` when discovery was unavailable or no supported level sits below
/// `current` — the caller then falls back to a canonical `step_down`.
#[must_use]
pub(crate) fn next_supported_below(
    supported: Option<&[String]>,
    current: ThinkingLevel,
) -> Option<(ThinkingLevel, String)> {
    let levels = supported?;
    levels
        .iter()
        .filter_map(|raw| ThinkingLevel::from_server_str(raw).map(|level| (level, raw.clone())))
        .filter(|(level, _)| level.rank() < current.rank())
        .max_by_key(|(level, _)| level.rank())
}

/// Parse the supported `reasoning_effort` levels from a llama.cpp `/props`
/// body: `chat_template_caps.reasoning_effort_levels`.
///
/// Tolerant: `None` on a non-JSON body, a missing `chat_template_caps`, a
/// missing/non-array `reasoning_effort_levels`, or an empty array (older
/// servers, or a template that does not support effort — the caller
/// degrades to blind-send).
#[must_use]
pub(crate) fn parse_llamacpp_efforts(body: &str) -> Option<Vec<String>> {
    let value = serde_json::from_str::<serde_json::Value>(body).ok()?;
    let levels: Vec<String> = value
        .get("chat_template_caps")?
        .get("reasoning_effort_levels")?
        .as_array()?
        .iter()
        .filter_map(|level| level.as_str().map(str::to_string))
        .collect();
    (!levels.is_empty()).then_some(levels)
}

/// Parse the supported `reasoning_effort` levels for `model` from a
/// `RustingStrata` `/v1/models` body.
///
/// Prefers the top-level `data[].reasoning_efforts` array (v1.8.8+),
/// falling back to the single `data[].meta.reasoning_effort` string (older
/// servers). Only the entry whose `id` matches `model` is read — `RustingStrata`
/// reports the loaded model's levels only. `None` when the model is absent
/// or neither field is present (the caller degrades to blind-send).
#[must_use]
pub(crate) fn parse_rustingstrata_efforts(body: &str, model: &str) -> Option<Vec<String>> {
    let entries = parse_model_entries(body)?;
    let entry = entries
        .iter()
        .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(model))?;
    if let Some(levels) = entry.get("reasoning_efforts").and_then(|v| v.as_array()) {
        let collected: Vec<String> = levels
            .iter()
            .filter_map(|level| level.as_str().map(str::to_string))
            .collect();
        if !collected.is_empty() {
            return Some(collected);
        }
    }
    entry
        .get("meta")?
        .get("reasoning_effort")?
        .as_str()
        .map(|level| vec![level.to_string()])
}

/// Parse the supported `reasoning_effort` levels for `model` from a Basalt
/// `/v1/models` body: the matching entry's `reasoning.supported_efforts`
/// array (listed highest first; `resolve_effort` is rank-based, so order
/// does not matter). `None` when the model is absent, the field is
/// missing/non-array, or the array is empty (the caller degrades to
/// blind-send). Basalt's `/props` only reports a boolean
/// `supports_reasoning_effort`, so the level set lives only here.
#[must_use]
pub(crate) fn parse_basalt_efforts(body: &str, model: &str) -> Option<Vec<String>> {
    let entries = parse_model_entries(body)?;
    let entry = entries
        .iter()
        .find(|entry| entry.get("id").and_then(serde_json::Value::as_str) == Some(model))?;
    let levels: Vec<String> = entry
        .get("reasoning")?
        .get("supported_efforts")?
        .as_array()?
        .iter()
        .filter_map(|level| level.as_str().map(str::to_string))
        .collect();
    (!levels.is_empty()).then_some(levels)
}

/// Minimal percent-encoding for a query parameter value: unreserved
/// characters (`A–Z a–z 0–9 - . _ ~`) pass through, everything else becomes
/// `%XX`.
#[must_use]
pub(crate) fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Shared entry-extraction scaffolding for the `/v1/models` parsers (L-13).
///
/// Parses the body and returns the `data` array; `None` on a non-JSON body or
/// a missing/non-array `data` field. Both the basic and rich parsers delegate
/// to this so the tolerance behavior can never diverge.
#[must_use]
pub(crate) fn parse_model_entries(body: &str) -> Option<Vec<serde_json::Value>> {
    let value = serde_json::from_str::<serde_json::Value>(body).ok()?;
    value.get("data").and_then(|d| d.as_array()).cloned()
}

/// Parse a `/v1/models` response body into a list of [`DiscoveredModel`]s
/// using the **basic** parser: name + context length only. `loaded` and
/// `vision` are left `None` (the generic OpenAI-compatible endpoint does not
/// report them).
///
/// Tolerant: returns an empty list on any parse failure. Each entry is read
/// from `data[].id`; the context length is read from `data[].context_length`
/// (falling back to `data[].max_context_length`).
#[must_use]
pub(crate) fn parse_models_basic(body: &str) -> Vec<DiscoveredModel> {
    let Some(data) = parse_model_entries(body) else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|entry| {
            let name = entry.get("id")?.as_str()?.to_string();
            if name.is_empty() {
                return None;
            }
            let context_length = entry
                .get("context_length")
                .or_else(|| entry.get("max_context_length"))
                .and_then(serde_json::Value::as_u64)
                .map(|c| u32::try_from(c).unwrap_or(u32::MAX));
            Some(DiscoveredModel {
                name,
                context_length,
                loaded: None,
                vision: None,
            })
        })
        .collect()
}

/// Parse a `/v1/models` response body into a list of [`DiscoveredModel`]s
/// using the **rich** llama.cpp parser: name + context length + `loaded`
/// (`status.value`, and `asleep: true` — Basalt's RAM-parked state — counts
/// as not loaded) + `vision` (`architecture.input_modalities` contains
/// `"image"`).
///
/// Tolerant: a missing `status`/`architecture`/context field yields `None` for
/// that attribute (the caller applies graceful defaults). A context value
/// of `0` is an unknown-context sentinel (Basalt's startup placeholders emit
/// `meta.n_ctx: 0`), treated as absent at every fallback step. Malformed
/// entries (no `id`) are skipped. Returns an empty list on a non-array `data`
/// or a non-JSON body.
#[must_use]
pub(crate) fn parse_models_rich(body: &str) -> Vec<DiscoveredModel> {
    let Some(data) = parse_model_entries(body) else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|entry| {
            let name = entry.get("id")?.as_str()?.to_string();
            if name.is_empty() {
                return None;
            }
            let asleep = entry
                .get("asleep")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let loaded = entry
                .get("status")
                .and_then(|s| s.get("value"))
                .and_then(serde_json::Value::as_str)
                .map(|v| v == "loaded" && !asleep);
            let vision = entry
                .get("architecture")
                .and_then(|a| a.get("input_modalities"))
                .and_then(serde_json::Value::as_array)
                .map(|mods| mods.iter().any(|m| m.as_str() == Some("image")));
            let context_length = nonzero_u64(entry.get("context_length"))
                .or_else(|| nonzero_u64(entry.get("max_context_length")))
                .or_else(|| nonzero_u64(entry.get("meta").and_then(|m| m.get("n_ctx"))))
                .or_else(|| ctx_size_from_args(entry).filter(|c| *c > 0))
                .map(|c| u32::try_from(c).unwrap_or(u32::MAX));
            Some(DiscoveredModel {
                name,
                context_length,
                loaded,
                vision,
            })
        })
        .collect()
}

/// Read a context length from a JSON field, treating `0` as absent: engines
/// report `0` when the window is unknown (e.g. Basalt's startup placeholders
/// emit `meta.n_ctx: 0`), and no real context window is zero.
fn nonzero_u64(value: Option<&serde_json::Value>) -> Option<u64> {
    value.and_then(serde_json::Value::as_u64).filter(|c| *c > 0)
}

/// Extract the `--ctx-size` value from a model's `status.args` array (the
/// llama.cpp router embeds the full launch args). The value may be a JSON
/// number or a numeric string; returns `None` when the arg is absent or not a
/// number.
fn ctx_size_from_args(entry: &serde_json::Value) -> Option<u64> {
    let args = entry.get("status")?.get("args")?.as_array()?;
    let mut i = 0;
    while i < args.len() {
        if args[i].as_str() == Some("--ctx-size")
            && let Some(next) = args.get(i + 1)
        {
            // The value may be a JSON number or a numeric string.
            if let Some(n) = next
                .as_u64()
                .or_else(|| next.as_str().and_then(|s| s.parse().ok()))
            {
                return Some(n);
            }
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// ProviderTrait implementation
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl ProviderTrait for OpenAIProvider {
    fn clone_box(&self) -> Box<dyn ProviderTrait> {
        Box::new(self.clone_provider())
    }

    async fn stream_chat(
        &self,
        req: &ChatRequest,
        tx: mpsc::Sender<ChatChunk>,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), ProviderError> {
        self.stream_chat_inner(req, tx, cancel_rx).await
    }

    async fn complete(&self, req: &ChatRequest) -> Result<CompletionResponse, ProviderError> {
        self.complete_inner(req).await
    }

    async fn ping(&self, model: &str) -> Result<(), ProviderError> {
        self.ping_inner(model).await
    }

    async fn list_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        self.list_models_inner().await
    }
}

// ---------------------------------------------------------------------------
// Request building
// ---------------------------------------------------------------------------

/// Convert a normalized `ChatRequest` to an `OpenAI` `CreateChatCompletionRequest`.
fn build_openai_request(req: &ChatRequest, stream: bool) -> CreateChatCompletionRequest {
    let chat_messages: Vec<ChatCompletionRequestMessage> =
        req.messages.iter().filter_map(to_openai_message).collect();

    let tools: Vec<ChatCompletionTools> = req
        .tools
        .iter()
        .map(|def| {
            ChatCompletionTools::Function(ChatCompletionTool {
                function: FunctionObject {
                    name: def.name.clone(),
                    description: Some(def.description.clone()),
                    parameters: Some(def.parameters.clone()),
                    strict: None, // omitted from JSON via skip_serializing_if (matches pi-coding-agent)
                },
            })
        })
        .collect();

    let mut req_builder = CreateChatCompletionRequestArgs::default();
    req_builder.model(&req.model);
    req_builder.messages(chat_messages);
    req_builder.tools(tools);
    req_builder.stream(stream);

    if let Some(max_tokens) = req.max_tokens {
        req_builder.max_completion_tokens(max_tokens);
    }

    let mut request = req_builder.build().expect("invalid request");

    // Always include usage in the final stream chunk.
    // This ensures llama.cpp sends a proper finish_reason and token usage
    // in a dedicated trailing chunk, matching what fantasy/crush does.
    // See: OpenAI stream_options: { include_usage: true }
    if stream {
        request.stream_options = Some(async_openai::types::chat::ChatCompletionStreamOptions {
            include_usage: Some(true),
            include_obfuscation: None,
        });
    }

    request
}

/// Inject `reasoning_content` into assistant messages in the serialized request JSON.
///
/// `async-openai` 0.41.0 doesn't support `reasoning_content` on
/// `ChatCompletionRequestAssistantMessage`, so we build the request normally
/// and then post-process the JSON to add the field where needed.
/// Modeled on pi-coding-agent's approach (openai-completions.js).
pub(crate) fn inject_reasoning_content(
    request_json: serde_json::Value,
    original_messages: &[Message],
) -> serde_json::Value {
    let mut request = request_json;
    let msg_pairs: Vec<(usize, &Message)> = original_messages.iter().enumerate().collect();

    if let Some(messages) = request.get_mut("messages").and_then(|m| m.as_array_mut()) {
        let mut msg_idx = 0;
        for (_orig_idx, orig_msg) in msg_pairs {
            // to_openai_message skips assistant messages with no content, no
            // reasoning, and no tool calls, so we need to align original
            // messages with the filtered list using the same three-way guard.
            if matches!(orig_msg, Message::Assistant { content, tool_calls, reasoning, .. }
                if content.is_empty() && tool_calls.is_empty() && reasoning.is_empty())
            {
                continue;
            }
            if msg_idx < messages.len()
                && let Message::Assistant { reasoning, .. } = orig_msg
                && !reasoning.is_empty()
            {
                messages[msg_idx]["reasoning_content"] =
                    serde_json::Value::String(reasoning.clone());
            }
            msg_idx += 1;
        }
    }

    request
}

/// Convert a normalized `Message` to an `OpenAI` `ChatCompletionRequestMessage`.
///
/// Returns `None` for assistant messages with no content and no tool calls
/// (invalid for the `OpenAI` API — some providers reject or silently drop them).
///
/// Note: `reasoning` field is NOT included here because `async-openai` 0.41.0
/// doesn't support `reasoning_content` on `ChatCompletionRequestAssistantMessage`.
/// The reasoning is injected post-hoc in `inject_reasoning_content()`.
pub(crate) fn to_openai_message(msg: &Message) -> Option<ChatCompletionRequestMessage> {
    match msg {
        Message::System { content } => Some(ChatCompletionRequestMessage::System(
            ChatCompletionRequestSystemMessageArgs::default()
                .content(content.clone())
                .build()
                .expect("invalid system message"),
        )),
        Message::User { content, images } => {
            // Vision: when the message carries images, use the array content form
            // (data-URL image parts). Text-only messages keep the plain string form.
            let content_value = if images.is_empty() {
                ChatCompletionRequestUserMessageContent::Text(content.clone())
            } else {
                // A text part must accompany the image parts: an image-only
                // content array leaves the user turn without any text, which
                // local models (llama.cpp + qwen3) interpret as a user turn
                // that said nothing, increasing the probability of empty
                // responses. The tool result's own text note already describes
                // the image; this part just makes the turn non-empty.
                let mut parts: Vec<ChatCompletionRequestUserMessageContentPart> =
                    vec![ChatCompletionRequestUserMessageContentPart::Text(
                        ChatCompletionRequestMessageContentPartText {
                            text: "Image attached.".to_string(),
                            prompt_cache_breakpoint: None,
                        },
                    )];
                parts.extend(images.iter().map(|img| {
                    ChatCompletionRequestUserMessageContentPart::ImageUrl(
                        ChatCompletionRequestMessageContentPartImage {
                            image_url: ImageUrl {
                                url: format!("data:{};base64,{}", img.mime_type, img.data),
                                detail: None,
                            },
                            prompt_cache_breakpoint: None,
                        },
                    )
                }));
                ChatCompletionRequestUserMessageContent::Array(parts)
            };
            Some(ChatCompletionRequestMessage::User(
                ChatCompletionRequestUserMessageArgs::default()
                    .content(content_value)
                    .build()
                    .expect("invalid user message"),
            ))
        }
        Message::Assistant {
            content,
            tool_calls,
            reasoning,
        } => {
            // Guard: skip assistant messages with no content, no reasoning, and
            // no tool calls. OpenAI API requires "either content or tool_calls,
            // but not none". Reasoning-only messages are kept: the reasoning is
            // injected post-hoc as `reasoning_content` in `inject_reasoning_content`.
            // Some providers silently drop or error on empty assistant messages.
            // Modeled on pi-coding-agent's convertMessages() guard.
            if content.is_empty() && tool_calls.is_empty() && reasoning.is_empty() {
                return None;
            }
            let mut builder = ChatCompletionRequestAssistantMessageArgs::default();
            // Match pi-coding-agent: omit `content` when empty.
            // Pi-coding-agent sends `content: null` (omitted via skip_serializing_if)
            // for assistant messages with tool_calls but no text. Respondami previously
            // sent `content: ""` which some LLM servers (llama.cpp + qwen3) interpret
            // as "assistant said nothing", increasing probability of empty responses.
            // See: pi-ai/dist/api/openai-completions.js line 736:
            //   content: compat.requiresAssistantAfterToolResult ? "" : null
            if !content.is_empty() {
                builder.content(content.clone());
            }
            if !tool_calls.is_empty() {
                let openai_calls: Vec<ChatCompletionMessageToolCalls> = tool_calls
                    .iter()
                    .map(|tc| {
                        ChatCompletionMessageToolCalls::Function(ChatCompletionMessageToolCall {
                            id: tc.id.clone(),
                            function: FunctionCall {
                                name: tc.name.clone(),
                                arguments: tc.arguments.to_string(),
                            },
                        })
                    })
                    .collect();
                builder.tool_calls(openai_calls);
            }
            Some(ChatCompletionRequestMessage::Assistant(
                builder.build().expect("invalid assistant message"),
            ))
        }
        Message::Tool {
            tool_call_id,
            result,
        } => Some(ChatCompletionRequestMessage::Tool(
            ChatCompletionRequestToolMessageArgs::default()
                .tool_call_id(tool_call_id.clone())
                .content(result.clone())
                .build()
                .expect("invalid tool message"),
        )),
    }
}
