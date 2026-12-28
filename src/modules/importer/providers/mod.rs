//! AI provider abstraction for the importer's AI parser.
//!
//! The pipeline depends only on [`AiProvider`]; new providers (OpenAI,
//! local models, ...) are added as new implementations without touching the
//! pipeline or the parsers. The model receives ONLY the post text: never
//! attachment contents, never secrets, never database access, no tools.

#[cfg(feature = "importer-ai")]
pub mod mistral;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// One structured-completion request.
#[derive(Debug, Clone)]
pub struct AiRequest {
    /// Provider-side model name.
    pub model: String,
    /// Fixed system prompt (extraction rules, untrusted-content warning).
    pub system_prompt: String,
    /// The post text, already capped and wrapped as untrusted data.
    pub user_text: String,
    /// JSON Schema the response must conform to (strict structured output).
    pub schema: serde_json::Value,
    pub max_tokens: u32,
    pub timeout: Duration,
}

/// A successful provider response.
#[derive(Debug, Clone)]
pub struct AiResponse {
    /// Parsed JSON content of the first choice.
    pub content_json: serde_json::Value,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

/// Provider-level failures. Messages never contain secrets.
#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("ai provider is not configured")]
    NotConfigured,
    #[error("ai authentication failed (check the API key)")]
    Unauthorized,
    #[error("ai rate limit exceeded")]
    RateLimited,
    #[error("ai request failed: {0}")]
    Request(String),
    #[error("ai response invalid: {0}")]
    InvalidResponse(String),
    #[error("ai request cancelled")]
    Cancelled,
}

pub type AiFuture<'a> = Pin<Box<dyn Future<Output = Result<AiResponse, AiError>> + Send + 'a>>;

/// The provider contract. Implementations must:
/// - never log or expose the API key;
/// - honor `cancel` during retries and backoff sleeps;
/// - bound retries (429/5xx/network) and respect `Retry-After` up to a cap;
/// - return usage tokens when the provider reports them.
pub trait AiProvider: Send + Sync {
    /// Stable provider id, e.g. `mistral`.
    fn id(&self) -> &'static str;

    fn complete<'a>(
        &'a self,
        request: &'a AiRequest,
        cancel: &'a CancellationToken,
    ) -> AiFuture<'a>;
}
