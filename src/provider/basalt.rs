//! Basalt provider — wraps the OpenAI-compatible provider to add
//! Basalt-specific model autodetection.
//!
//! Basalt reports, per model, whether it is currently `loaded`
//! (`status.value`, with `asleep: true` — a RAM-parked model — counting as
//! not loaded), whether it supports vision (`architecture.input_modalities`
//! contains `"image"`), and the context window (`context_length`, falling
//! back to `meta.n_ctx`). All of that lives in the same `/v1/models` row the
//! `OpenAI` provider uses, so this provider rich-parses that body and the
//! TUI can show loaded/vision state and the agent can resolve the context
//! window and vision gate without any manual model config. Supported
//! `reasoning_effort` levels come from the same row's
//! `reasoning.supported_efforts` (see `ThinkingControl::Basalt`).
//!
//! Streaming, completion, and ping are delegated to the underlying
//! [`OpenAIProvider`].

use super::openai::OpenAIProvider;
use super::{
    BasaltSettings, ChatChunk, ChatRequest, CompletionResponse, DiscoveredModel, OpenAISettings,
    ProviderError, ProviderTrait,
};
use tokio::sync::mpsc;
use tokio::sync::watch;

/// Provider for Basalt inference servers (Basalt-Ampere and upstream Basalt).
///
/// Wraps an [`OpenAIProvider`] (shared streaming/request machinery) and adds
/// rich `/v1/models` parsing for `loaded`/`vision`/context length, plus
/// `reasoning.supported_efforts` effort discovery.
pub struct BasaltProvider {
    inner: OpenAIProvider,
}

impl std::fmt::Debug for BasaltProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BasaltProvider")
            .field("inner", &self.inner)
            .finish()
    }
}

impl BasaltProvider {
    /// Create a Basalt provider from settings.
    #[must_use]
    pub fn from_settings(settings: &BasaltSettings) -> Self {
        let openai_settings = OpenAISettings {
            url: settings.url.clone(),
            api_key: settings.api_key.clone(),
        };
        Self {
            inner: OpenAIProvider::from_settings(&openai_settings)
                .with_thinking_control(super::openai::ThinkingControl::Basalt),
        }
    }

    /// Clone the provider (rebuilds the inner `OpenAI` provider).
    #[must_use]
    pub fn clone_provider(&self) -> Self {
        Self {
            inner: self.inner.clone_provider(),
        }
    }

    /// List models, rich-parsing the `/v1/models` body for `loaded`/`vision`
    /// and the context length.
    pub(super) async fn list_models_inner(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        let body = self.inner.fetch_models_body().await?;
        Ok(super::openai::parse_models_rich(&body))
    }
}

#[async_trait::async_trait]
impl ProviderTrait for BasaltProvider {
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
