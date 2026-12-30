//! Bounded, rate-limit-aware Bot API sends for the non-polling paths.
//!
//! Plain `Bot::send` performs exactly one HTTP request: a 429 `RetryAfter`
//! fails the interaction immediately, and a transient network error fails it
//! too. Retrying blindly would be worse — retrying inside the flood window
//! is what extends Telegram's penalty. This helper is the single retry
//! policy for those paths:
//! - `RetryAfter` — the FULL requested wait is slept before the retry
//!   (never earlier; waiting longer than asked is always safe). Waits
//!   longer than [`MAX_RETRY_AFTER_WAIT`] fail the call instead of either
//!   retrying early or stalling a handler for minutes;
//! - transport errors and Telegram 5xx — a short exponential backoff;
//! - everything else (bad request, forbidden, not found, ...) — returned
//!   immediately, no retry;
//! - at most [`MAX_RETRIES`] retries, so a persistent failure can never
//!   avalanche.
//!
//! The method is cloned per attempt (`TelegramMethod::build_request` consumes
//! it), so only methods with cloneable payloads qualify — buffered/file-id
//! uploads do, taken streams do not.

use std::time::Duration;

use telers::Bot;
use telers::errors::{SessionErrorKind, TelegramErrorKind};
use telers::methods::TelegramMethod;

/// Maximum retries after the initial attempt.
const MAX_RETRIES: u32 = 2;
/// First backoff delay for transport/5xx failures.
const BACKOFF_BASE: Duration = Duration::from_secs(1);
/// Backoff ceiling for transport/5xx failures.
const BACKOFF_CAP: Duration = Duration::from_secs(15);
/// Longest `RetryAfter` wait that is still slept through; longer waits fail
/// the call rather than retry early or stall the caller for minutes.
const MAX_RETRY_AFTER_WAIT: Duration = Duration::from_secs(60);
/// Floor for a `RetryAfter` wait so a zero value cannot spin a tight loop.
const MIN_RETRY_AFTER: Duration = Duration::from_secs(1);
/// Longest single sleep slice, so multi-second waits stay abort-friendly.
const MAX_SLEEP_SLICE: Duration = Duration::from_secs(60);

/// How long to wait before retrying, or `None` when the error must be
/// returned to the caller immediately.
fn retry_wait(err: &SessionErrorKind, attempt: u32) -> Option<Duration> {
    match err {
        SessionErrorKind::Telegram(TelegramErrorKind::RetryAfter { retry_after, .. }) => {
            let wait = Duration::from_secs((*retry_after).max(0) as u64).max(MIN_RETRY_AFTER);
            // Strict compliance: either sleep the FULL requested wait or
            // fail — never retry inside the flood window.
            (wait <= MAX_RETRY_AFTER_WAIT).then_some(wait)
        }
        SessionErrorKind::Client(_)
        | SessionErrorKind::Telegram(TelegramErrorKind::ServerError { .. })
        | SessionErrorKind::Telegram(TelegramErrorKind::RestartingTelegram { .. }) => {
            let exp = attempt.min(20);
            Some(
                BACKOFF_BASE
                    .saturating_mul(2u32.saturating_pow(exp))
                    .min(BACKOFF_CAP),
            )
        }
        _ => None,
    }
}

/// Sleep in slices of at most [`MAX_SLEEP_SLICE`]; cancellation happens by
/// dropping this future (task abort or a `select!` around the call).
async fn sleep_sliced(duration: Duration) {
    let mut remaining = duration;
    while remaining > Duration::ZERO {
        let slice = remaining.min(MAX_SLEEP_SLICE);
        tokio::time::sleep(slice).await;
        remaining = remaining.saturating_sub(slice);
    }
}

/// Send one Bot API method with the bounded retry policy described above.
pub async fn send_bounded<T>(bot: &Bot, method: T) -> Result<T::Return, SessionErrorKind>
where
    T: TelegramMethod + Clone + Send + Sync,
    T::Method: Send + Sync,
{
    let mut attempt = 0u32;
    loop {
        match bot.send(method.clone()).await {
            Ok(result) => return Ok(result),
            Err(err) => {
                if attempt >= MAX_RETRIES {
                    return Err(err);
                }
                let Some(wait) = retry_wait(&err, attempt) else {
                    return Err(err);
                };
                attempt += 1;
                tracing::warn!(
                    %err,
                    ?wait,
                    attempt,
                    "telegram request failed; waiting before the bounded retry"
                );
                sleep_sliced(wait).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retry_after(secs: i64) -> SessionErrorKind {
        SessionErrorKind::Telegram(TelegramErrorKind::RetryAfter {
            url: "https://core.telegram.org/bots/faq",
            message: "Too Many Requests".into(),
            retry_after: secs,
        })
    }

    fn bad_request() -> SessionErrorKind {
        SessionErrorKind::Telegram(TelegramErrorKind::BadRequest {
            message: "Bad Request".into(),
        })
    }

    #[test]
    fn retry_after_waits_the_full_requested_time() {
        assert_eq!(
            retry_wait(&retry_after(7), 0),
            Some(Duration::from_secs(7)),
            "the full retry_after is slept, never less"
        );
        assert_eq!(
            retry_wait(&retry_after(0), 0),
            Some(MIN_RETRY_AFTER),
            "zero cannot spin a tight loop"
        );
    }

    #[test]
    fn overlong_retry_after_fails_instead_of_retrying_early() {
        assert_eq!(retry_wait(&retry_after(3600), 0), None);
        assert_eq!(
            retry_wait(&retry_after(60), 0),
            Some(Duration::from_secs(60)),
            "the cap itself is still honored"
        );
    }

    #[test]
    fn transport_and_server_errors_back_off() {
        let network = SessionErrorKind::Client(anyhow::anyhow!("connection reset"));
        assert_eq!(retry_wait(&network, 0), Some(Duration::from_secs(1)));
        assert_eq!(retry_wait(&network, 1), Some(Duration::from_secs(2)));
        assert_eq!(retry_wait(&network, 50), Some(BACKOFF_CAP));
        let server = SessionErrorKind::Telegram(TelegramErrorKind::ServerError {
            message: "Internal Server Error".into(),
        });
        assert_eq!(retry_wait(&server, 0), Some(Duration::from_secs(1)));
    }

    #[test]
    fn permanent_errors_are_not_retried() {
        assert_eq!(retry_wait(&bad_request(), 0), None);
        let forbidden = SessionErrorKind::Telegram(TelegramErrorKind::Forbidden {
            message: "bot was blocked".into(),
        });
        assert_eq!(retry_wait(&forbidden, 0), None);
    }
}
