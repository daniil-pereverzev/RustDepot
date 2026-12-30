//! Long-polling driver with strict Telegram rate-limit compliance.
//!
//! Telers' own `Dispatcher::run_polling` retries every `getUpdates` failure
//! through the generic `backoff` crate, treating a 429 `RetryAfter` as an
//! ordinary transient error: the retry happens after the backoff's own delay
//! (hundreds of milliseconds initially), NOT after the `retry_after` seconds
//! Telegram asked for. Retrying inside the flood window is what makes
//! Telegram extend the penalty, and the loop never backs off past one
//! minute, so a limited bot hammers `getUpdates` indefinitely.
//!
//! This driver keeps the same update flow (same `GetUpdates` shape, same
//! `Dispatcher::feed_update` dispatch, same queue backpressure) but owns the
//! retry policy:
//! - `RetryAfter` — the FULL requested wait is slept before the next
//!   request, in slices, so a shutdown never waits out a long penalty;
//! - every other failure (transport errors, 5xx, 409 conflict with another
//!   polling instance, malformed responses) — exponential backoff
//!   1s, 2s, 4s, ... capped at one minute and reset on success. Polling
//!   never exits on error (the bot must survive outages), but the worst
//!   case is one request per minute — never an avalanche;
//! - shutdown aborts the tasks at their current await point, exactly like
//!   telers drops its listener future on a signal.

use std::sync::Arc;
use std::time::{Duration, Instant};

use telers::errors::{SessionErrorKind, TelegramErrorKind};
use telers::methods::GetUpdates;
use telers::types::Update;
use telers::{Bot, Dispatcher, Either};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::{AppError, Result};

/// Long-poll timeout in seconds (the telers dispatcher default).
const POLL_TIMEOUT_SECS: i64 = 30;
/// HTTP timeout of one `getUpdates` request: the poll timeout plus a margin
/// for network latency (the telers session default is 60s).
const POLL_HTTP_TIMEOUT_SECS: f32 = 45.0;
/// Updates per `getUpdates` call (Telegram maximum, the telers default).
const GET_UPDATES_LIMIT: u8 = 100;
/// Bound of the in-flight update queue (backpressure, the telers default).
const UPDATE_QUEUE: usize = 100;
/// Longest single sleep slice, so multi-minute waits stay interruptible.
const MAX_SLEEP_SLICE: Duration = Duration::from_secs(60);
/// First backoff delay after a non-rate-limit failure.
const BACKOFF_BASE: Duration = Duration::from_secs(1);
/// Backoff ceiling: one request per minute worst case, never an avalanche.
const BACKOFF_CAP: Duration = Duration::from_secs(60);
/// Floor for a `RetryAfter` wait: a zero/negative value must not become a
/// tight retry loop. Waiting longer than asked is always safe.
const MIN_RETRY_AFTER: Duration = Duration::from_secs(1);
/// Minimum interval between the START of two `getUpdates` requests. Telegram
/// normally holds a long poll for 30s, so this never adds latency in
/// production; it bounds the request rate to 1/s if something (a proxy, a
/// misbehaving server) answers instantly, so the loop can never spin.
const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How a failed `getUpdates` must be retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchRetry {
    /// Telegram rate-limited the bot: sleep the FULL requested wait.
    After(Duration),
    /// Anything else: exponential backoff.
    Backoff,
}

/// Classify a `getUpdates` failure. Only `RetryAfter` carries a server-
/// mandated wait; everything else uses our own bounded backoff.
fn classify_fetch_error(err: &SessionErrorKind) -> FetchRetry {
    match err {
        SessionErrorKind::Telegram(TelegramErrorKind::RetryAfter { retry_after, .. }) => {
            FetchRetry::After(
                Duration::from_secs((*retry_after).max(0) as u64).max(MIN_RETRY_AFTER),
            )
        }
        _ => FetchRetry::Backoff,
    }
}

/// Exponential backoff for the `failures`-th consecutive failure (1-based):
/// 1s, 2s, 4s, ... capped at [`BACKOFF_CAP`].
fn backoff_delay(failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(20);
    BACKOFF_BASE
        .saturating_mul(2u32.saturating_pow(exp))
        .min(BACKOFF_CAP)
}

/// Sleep `duration` in slices of at most [`MAX_SLEEP_SLICE`]. The caller
/// relies on task abort for cancellation, which lands on these await points.
async fn sleep_sliced(duration: Duration) {
    let mut remaining = duration;
    while remaining > Duration::ZERO {
        let slice = remaining.min(MAX_SLEEP_SLICE);
        tokio::time::sleep(slice).await;
        remaining = remaining.saturating_sub(slice);
    }
}

/// The `getUpdates` loop. Ends only when the update queue closes (the
/// dispatcher task is gone) or the task is aborted on shutdown.
async fn listen(bot: Bot, update_tx: mpsc::Sender<Update>) {
    // Same request shape as the telers listener: limit 100, 30s long poll,
    // empty allowed_updates (Telegram default set), offset tracked below.
    let mut method = GetUpdates::new()
        .limit(GET_UPDATES_LIMIT)
        .timeout(POLL_TIMEOUT_SECS)
        .allowed_updates(Vec::<Box<str>>::new());
    let mut consecutive_failures = 0u32;
    // Start of the previous request; None before the first one.
    let mut last_start: Option<Instant> = None;

    loop {
        // Request rate limiting: never start two getUpdates calls closer
        // than MIN_POLL_INTERVAL, even when the server answers instantly.
        if let Some(last) = last_start {
            let wait = MIN_POLL_INTERVAL.saturating_sub(last.elapsed());
            if wait > Duration::ZERO {
                sleep_sliced(wait).await;
            }
        }
        last_start = Some(Instant::now());

        let updates = match bot
            .send_with_timeout(method.clone(), POLL_HTTP_TIMEOUT_SECS)
            .await
        {
            Ok(updates) => {
                consecutive_failures = 0;
                updates
            }
            Err(err) => {
                match classify_fetch_error(&err) {
                    FetchRetry::After(wait) => {
                        // Strict compliance: the next request happens only
                        // after the FULL retry_after window has elapsed.
                        tracing::warn!(
                            ?wait,
                            %err,
                            "getUpdates rate limited; waiting the full retry_after before retrying"
                        );
                        sleep_sliced(wait).await;
                    }
                    FetchRetry::Backoff => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        let delay = backoff_delay(consecutive_failures);
                        tracing::warn!(
                            %err,
                            ?delay,
                            failures = consecutive_failures,
                            "getUpdates failed; backing off before retrying"
                        );
                        sleep_sliced(delay).await;
                    }
                }
                continue;
            }
        };

        // Advance the offset past the whole batch (parsed or not), exactly
        // like the telers listener, before dispatching anything.
        let Some(last) = updates.last() else {
            continue;
        };
        let last_id = match last {
            Either::Left(update) => update.update_id(),
            Either::Right(unparsed) => unparsed.update_id,
        };
        method.offset = Some(last_id + 1);

        for either in updates.into_vec() {
            match either {
                Either::Left(update) => {
                    if update_tx.send(update).await.is_err() {
                        // The dispatcher task is gone; nothing left to do.
                        return;
                    }
                }
                Either::Right(unparsed) => {
                    tracing::error!(
                        update_id = unparsed.update_id,
                        "failed to parse update; skipping it"
                    );
                }
            }
        }
    }
}

/// Route queued updates through the same dispatcher handlers as telers'
/// polling does: one spawned task per update so a slow handler never blocks
/// the poll loop.
async fn dispatch(dispatcher: Dispatcher, bot: Bot, mut update_rx: mpsc::Receiver<Update>) {
    while let Some(update) = update_rx.recv().await {
        let update = Arc::new(update);
        let bot = bot.clone();
        let mut dispatcher = dispatcher.clone();
        tokio::spawn(async move {
            if let Err(err) = dispatcher.feed_update(bot, update).await {
                tracing::warn!(%err, "update handling failed");
            }
        });
    }
}

/// Run long polling until a shutdown signal (Ctrl+C / SIGTERM, the same
/// future telers' `default-signal` uses) or until the listener dies.
///
/// On a signal both tasks are aborted at their current await point and the
/// function returns `Ok(())` so the caller can stop the modules. If the
/// listener task panicked or exited on its own, polling is dead: an error is
/// returned so the process exits and the supervisor restarts it, instead of
/// running as a zombie bot that never receives updates.
pub async fn run(dispatcher: Dispatcher, bot: Bot) -> Result<()> {
    let (update_tx, update_rx) = mpsc::channel(UPDATE_QUEUE);
    let listener: JoinHandle<()> = tokio::spawn(listen(bot.clone(), update_tx));
    let dispatcher_task: JoinHandle<()> = tokio::spawn(dispatch(dispatcher, bot, update_rx));
    tracing::info!("started long polling");

    let mut listener = listener;
    tokio::select! {
        () = telers::utils::shutdown_signal() => {
            tracing::info!("shutdown signal received; stopping polling");
        }
        res = &mut listener => {
            dispatcher_task.abort();
            let _ = dispatcher_task.await;
            return match res {
                Ok(()) => Err(AppError::Internal(
                    "polling listener exited unexpectedly".to_string(),
                )),
                Err(err) => Err(AppError::Internal(format!("polling listener panicked: {err}"))),
            };
        }
    }

    listener.abort();
    dispatcher_task.abort();
    let _ = listener.await;
    let _ = dispatcher_task.await;
    Ok(())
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
    fn retry_after_is_honored_with_full_wait() {
        match classify_fetch_error(&retry_after(30)) {
            FetchRetry::After(wait) => assert_eq!(wait, Duration::from_secs(30)),
            other => panic!("expected After, got {other:?}"),
        }
    }

    #[test]
    fn zero_retry_after_never_becomes_a_tight_loop() {
        match classify_fetch_error(&retry_after(0)) {
            FetchRetry::After(wait) => assert_eq!(wait, MIN_RETRY_AFTER),
            other => panic!("expected After, got {other:?}"),
        }
        match classify_fetch_error(&retry_after(-5)) {
            FetchRetry::After(wait) => assert_eq!(wait, MIN_RETRY_AFTER),
            other => panic!("expected After, got {other:?}"),
        }
    }

    #[test]
    fn other_errors_use_backoff() {
        assert_eq!(classify_fetch_error(&bad_request()), FetchRetry::Backoff);
        let network = SessionErrorKind::Client(anyhow::anyhow!("connection reset"));
        assert_eq!(classify_fetch_error(&network), FetchRetry::Backoff);
    }

    #[test]
    fn backoff_grows_exponentially_and_is_capped() {
        assert_eq!(backoff_delay(1), Duration::from_secs(1));
        assert_eq!(backoff_delay(2), Duration::from_secs(2));
        assert_eq!(backoff_delay(3), Duration::from_secs(4));
        assert_eq!(backoff_delay(4), Duration::from_secs(8));
        assert_eq!(backoff_delay(7), Duration::from_secs(60));
        assert_eq!(backoff_delay(100), BACKOFF_CAP, "never exceeds the cap");
        assert_eq!(
            backoff_delay(0),
            Duration::from_secs(1),
            "0 is treated as 1"
        );
    }
}
