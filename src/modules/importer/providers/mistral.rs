//! Mistral API provider (https://docs.mistral.ai). Uses strict JSON Schema
//! structured outputs (`response_format: {type: "json_schema", ...}`) when
//! the API supports them, with Rust-side validation as the safety net.
//!
//! Security: the API key is only ever sent as a Bearer header; it is never
//! logged, never included in errors, and `Debug` is redacted. Timeouts,
//! bounded retries with cancel-aware backoff, 429 `Retry-After` handling.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::modules::importer::providers::{AiError, AiFuture, AiProvider, AiRequest, AiResponse};

const DEFAULT_BASE_URL: &str = "https://api.mistral.ai/v1";
/// Cap for a single `Retry-After` wait; longer waits fail the request instead
/// of stalling an import run for minutes.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);
/// Exponential backoff base for 5xx/network retries.
const BACKOFF_BASE: Duration = Duration::from_secs(1);

pub struct MistralProvider {
    client: reqwest::Client,
    api_key: String,
    base_url: String,
    max_retries: u32,
}

impl std::fmt::Debug for MistralProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MistralProvider")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

impl MistralProvider {
    /// Build from the API key (env `MISTRAL_API_KEY`).
    pub fn new(api_key: String) -> Self {
        Self::with_base_url(api_key, DEFAULT_BASE_URL)
    }

    /// Build with an explicit base URL (used by tests with a mock server).
    pub fn with_base_url(api_key: String, base_url: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            api_key,
            base_url: base_url.trim_end_matches('/').to_string(),
            max_retries: 3,
        }
    }

    /// Override the retry bound (tests).
    pub fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    async fn attempt(&self, request: &AiRequest) -> Result<AttemptOutcome, AiError> {
        let body = serde_json::json!({
            "model": request.model,
            "messages": [
                {"role": "system", "content": request.system_prompt},
                {"role": "user", "content": request.user_text},
            ],
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "import_metadata",
                    "strict": true,
                    "schema": request.schema,
                },
            },
            "temperature": 0,
            "max_tokens": request.max_tokens,
        });
        let url = format!("{}/chat/completions", self.base_url);
        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .timeout(request.timeout)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    AiError::Request("timeout".to_string())
                } else {
                    AiError::Request("network error".to_string())
                }
            })?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Ok(AttemptOutcome::Fatal(AiError::Unauthorized));
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(Duration::from_secs);
            // Strict compliance: sleep the FULL requested wait, or fail the
            // request when it exceeds the cap — never retry earlier than the
            // server asked (retrying inside the window is what extends
            // rate-limit penalties).
            if retry_after.is_some_and(|wait| wait > MAX_RETRY_AFTER) {
                return Ok(AttemptOutcome::Fatal(AiError::RateLimited));
            }
            return Ok(AttemptOutcome::Retry {
                wait: retry_after,
                last_error: AiError::RateLimited,
            });
        }
        if status.is_server_error() {
            return Ok(AttemptOutcome::Retry {
                wait: None,
                last_error: AiError::Request(format!("server error {status}")),
            });
        }
        if !status.is_success() {
            // Other 4xx: not retryable. The body may hold a description, but
            // it is attacker-influenced text; keep it bounded and flat.
            let description = response
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect::<String>();
            return Ok(AttemptOutcome::Fatal(AiError::Request(format!(
                "http {status}: {description}"
            ))));
        }

        let payload: serde_json::Value = match response.json().await {
            Ok(payload) => payload,
            Err(_) => {
                return Ok(AttemptOutcome::Fatal(AiError::InvalidResponse(
                    "body is not JSON".to_string(),
                )));
            }
        };
        let Some(content) = payload
            .pointer("/choices/0/message/content")
            .and_then(|c| c.as_str())
        else {
            return Ok(AttemptOutcome::Fatal(AiError::InvalidResponse(
                "missing choices[0].message.content".to_string(),
            )));
        };
        let content_json: serde_json::Value = match serde_json::from_str(content) {
            Ok(json) => json,
            Err(err) => {
                return Ok(AttemptOutcome::Fatal(AiError::InvalidResponse(format!(
                    "content is not JSON: {err}"
                ))));
            }
        };
        let usage = payload.get("usage");
        let prompt_tokens = usage
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(|t| t.as_i64())
            .unwrap_or(0);
        let completion_tokens = usage
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|t| t.as_i64())
            .unwrap_or(0);
        Ok(AttemptOutcome::Success(AiResponse {
            content_json,
            prompt_tokens,
            completion_tokens,
        }))
    }
}

enum AttemptOutcome {
    Success(AiResponse),
    Retry {
        wait: Option<Duration>,
        last_error: AiError,
    },
    Fatal(AiError),
}

impl AiProvider for MistralProvider {
    fn id(&self) -> &'static str {
        "mistral"
    }

    fn complete<'a>(
        &'a self,
        request: &'a AiRequest,
        cancel: &'a CancellationToken,
    ) -> AiFuture<'a> {
        Box::pin(async move {
            let mut attempt = 0u32;
            loop {
                if cancel.is_cancelled() {
                    return Err(AiError::Cancelled);
                }
                let (last_error, retry_wait) = match self.attempt(request).await {
                    Ok(AttemptOutcome::Success(response)) => return Ok(response),
                    Ok(AttemptOutcome::Fatal(err)) => return Err(err),
                    Ok(AttemptOutcome::Retry { wait, last_error }) => (last_error, wait),
                    // Network/timeout errors are retryable.
                    Err(err) => (err, None),
                };
                attempt += 1;
                if attempt > self.max_retries {
                    return Err(last_error);
                }
                // Explicit Retry-After when given, else exponential backoff.
                // The explicit wait was already validated against the cap in
                // `attempt`; only our own backoff is capped here.
                let backoff = BACKOFF_BASE.saturating_mul(2u32.saturating_pow(attempt - 1));
                let wait = retry_wait.unwrap_or_else(|| backoff.min(MAX_RETRY_AFTER));
                tokio::select! {
                    _ = cancel.cancelled() => return Err(AiError::Cancelled),
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::importer::providers::AiProvider;

    fn request() -> AiRequest {
        AiRequest {
            model: "mistral-small-latest".to_string(),
            system_prompt: "sys".to_string(),
            user_text: "user".to_string(),
            schema: serde_json::json!({"type": "object"}),
            max_tokens: 100,
            timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn debug_redacts_api_key() {
        let provider = MistralProvider::new("super-secret-key".to_string());
        let debug = format!("{provider:?}");
        assert!(!debug.contains("super-secret-key"));
        assert!(debug.contains("<redacted>"));
    }

    #[tokio::test]
    async fn success_parses_content_and_usage() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{"message": {"content": "{\"title\": \"T\"}"}}],
                    "usage": {"prompt_tokens": 120, "completion_tokens": 30}
                })),
            )
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        let response = provider
            .complete(&request(), &cancel)
            .await
            .expect("success");
        assert_eq!(response.content_json["title"], "T");
        assert_eq!(response.prompt_tokens, 120);
        assert_eq!(response.completion_tokens, 30);
    }

    #[tokio::test]
    async fn invalid_json_content_is_rejected_without_retry() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{"message": {"content": "not json at all"}}]
                })),
            )
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        let err = provider
            .complete(&request(), &cancel)
            .await
            .expect_err("must fail");
        assert!(matches!(err, AiError::InvalidResponse(_)));
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "invalid responses are not retried"
        );
    }

    #[tokio::test]
    async fn unauthorized_is_fatal_without_retry() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(401).set_body_json(serde_json::json!({
                    "message": "Unauthorized"
                })),
            )
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("bad-key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        let err = provider
            .complete(&request(), &cancel)
            .await
            .expect_err("must fail");
        assert!(matches!(err, AiError::Unauthorized));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        // The key must not leak into the error.
        assert!(!err.to_string().contains("bad-key"));
    }

    #[tokio::test]
    async fn rate_limit_retries_then_succeeds() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(429).insert_header("retry-after", "0"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{"message": {"content": "{}"}}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1}
                })),
            )
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        let response = provider
            .complete(&request(), &cancel)
            .await
            .expect("retry succeeds");
        assert_eq!(response.content_json, serde_json::json!({}));
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn persistent_rate_limit_fails_after_bounded_retries() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(429).insert_header("retry-after", "0"))
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()))
                .with_max_retries(2);
        let cancel = CancellationToken::new();
        let err = provider
            .complete(&request(), &cancel)
            .await
            .expect_err("must fail");
        assert!(matches!(err, AiError::RateLimited));
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            3,
            "1 initial + 2 retries"
        );
    }

    #[tokio::test]
    async fn overlong_retry_after_fails_without_retrying_early() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(429).insert_header("retry-after", "120"))
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        let err = provider
            .complete(&request(), &cancel)
            .await
            .expect_err("must fail");
        assert!(matches!(err, AiError::RateLimited));
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "a wait above the cap fails instead of retrying earlier than asked"
        );
    }

    #[tokio::test]
    async fn cancelled_token_aborts_without_request() {
        let server = wiremock::MockServer::start().await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = provider
            .complete(&request(), &cancel)
            .await
            .expect_err("must fail");
        assert!(matches!(err, AiError::Cancelled));
        assert_eq!(server.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn server_errors_are_retried_with_backoff() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{"message": {"content": "{}"}}]
                })),
            )
            .mount(&server)
            .await;
        let provider =
            MistralProvider::with_base_url("key".to_string(), &format!("{}/v1", server.uri()));
        let cancel = CancellationToken::new();
        // Backoff base is 1s; the test tolerates the short wait.
        let response = provider
            .complete(&request(), &cancel)
            .await
            .expect("retry succeeds");
        assert_eq!(response.content_json, serde_json::json!({}));
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}
