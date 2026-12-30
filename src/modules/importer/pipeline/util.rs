//! Pure helpers of the import pipeline: album group draining, content
//! hashing and FloodWait backoff (split by responsibility, AGENTS.md
//! file-size rule).

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{MAX_FLOOD_RETRIES, MAX_FLOOD_SLEEP, MAX_NETWORK_RETRIES};
use crate::modules::importer::attachments::sha256_hex;
use crate::modules::importer::sources::{SourceError, SourceMessage};

/// First backoff delay after a source network error.
const NETWORK_BACKOFF_BASE: Duration = Duration::from_secs(2);
/// Network backoff ceiling of one retry chain.
const NETWORK_BACKOFF_CAP: Duration = Duration::from_secs(30);

pub(crate) fn group_content_hash(group: &[SourceMessage], primary_pos: usize) -> String {
    let mut input = String::new();
    for (pos, message) in group.iter().enumerate() {
        input.push_str(&format!("\u{1f}{}:{}:", message.id, pos == primary_pos));
        input.push_str(&message.text);
        for meta in &message.attachments {
            input.push_str(&format!(
                "\u{1e}{:?}|{:?}|{:?}|{}",
                meta.file_name, meta.mime_type, meta.size_bytes, meta.kind
            ));
        }
    }
    sha256_hex(input.as_bytes())
}

/// Cross-source content fingerprint of one imported group: SHA-256 over the
/// normalized original text plus the SHA-256 of every ACCEPTED attachment
/// (content-addressed — no source message ids, no file names). Two groups
/// with identical text and identical file contents produce the same
/// fingerprint regardless of source, which is what cross-source
/// deduplication matches on. Rejected files are excluded (they never enter
/// the material); different prompts produce different fingerprints.
pub(crate) fn content_fingerprint(original_text: &str, accepted_hashes: &[String]) -> String {
    let mut hashes: Vec<&str> = accepted_hashes.iter().map(String::as_str).collect();
    hashes.sort_unstable();
    hashes.dedup();
    let mut input = String::from("rd-fp-v1\u{1f}");
    input.push_str(original_text.trim());
    for hash in hashes {
        input.push('\u{1e}');
        input.push_str(hash);
    }
    sha256_hex(input.as_bytes())
}

/// Split the buffer into complete message groups, retaining a trailing open
/// album group unless `end_of_history` is set.
///
/// A group is a maximal run of messages sharing one `grouped_id`; messages
/// without a `grouped_id` are single-message groups. An album group at the
/// tail of the buffer may still gain members in the next fetch, so it stays
/// buffered until a different group follows or history ends.
pub(crate) fn drain_groups(
    buffer: &mut Vec<SourceMessage>,
    end_of_history: bool,
) -> Vec<Vec<SourceMessage>> {
    let mut groups: Vec<Vec<SourceMessage>> = Vec::new();
    let mut current: Vec<SourceMessage> = Vec::new();
    for message in buffer.drain(..) {
        let starts_new = match current.last() {
            None => false,
            Some(last) => last.grouped_id != message.grouped_id || message.grouped_id.is_none(),
        };
        if starts_new {
            groups.push(std::mem::take(&mut current));
        }
        current.push(message);
    }
    let keep_open = !end_of_history && current.last().is_some_and(|m| m.grouped_id.is_some());
    if !current.is_empty() {
        if keep_open {
            *buffer = current;
        } else {
            groups.push(current);
        }
    }
    groups
}

/// The group's original source text, verbatim: every member text (ends
/// trimmed) joined with a blank line. This is what the draft preserves for
/// admin review — parsers never rewrite it.
pub(crate) fn original_group_text(group: &[SourceMessage]) -> String {
    group
        .iter()
        .filter(|m| !m.text.trim().is_empty())
        .map(|m| m.text.trim())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Append one extracted TXT/MD text to the parser input within the TOTAL
/// extraction budget (`max_total_text_bytes`). The cut always lands on a
/// UTF-8 char boundary; text beyond the budget is dropped from the parser
/// input only — the original file itself is preserved unchanged.
pub(crate) fn push_extracted_text(
    texts: &mut Vec<String>,
    total_bytes: &mut usize,
    text: &str,
    cap_bytes: usize,
) {
    if text.is_empty() || *total_bytes >= cap_bytes {
        return;
    }
    let budget = cap_bytes - *total_bytes;
    let mut end = text.len().min(budget);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        return;
    }
    *total_bytes += end;
    texts.push(text[..end].to_string());
}

/// Retry bounds of one source call (production defaults via `Default`;
/// tests inject millisecond scales).
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetryBounds {
    /// Maximum FloodWait retries per single source call.
    pub max_flood_retries: u32,
    /// Maximum network-error retries per single source call.
    pub max_network_retries: u32,
    /// Longest single sleep slice (cancellation granularity).
    pub max_slice: Duration,
    /// First network backoff delay; doubles with each retry.
    pub network_backoff_base: Duration,
    /// Network backoff ceiling.
    pub network_backoff_cap: Duration,
}

impl Default for RetryBounds {
    fn default() -> Self {
        Self {
            max_flood_retries: MAX_FLOOD_RETRIES,
            max_network_retries: MAX_NETWORK_RETRIES,
            max_slice: MAX_FLOOD_SLEEP,
            network_backoff_base: NETWORK_BACKOFF_BASE,
            network_backoff_cap: NETWORK_BACKOFF_CAP,
        }
    }
}

/// Run one source call, honouring FloodWait with bounded, cancel-aware
/// backoff and retrying transient network errors with exponential backoff.
/// Other errors return immediately.
///
/// FloodWait means "retry after N seconds": the FULL requested wait is
/// slept in cancel-aware slices of at most `max_slice` each, and only then
/// is the call retried — retrying early is what Telegram penalizes with
/// ever-longer waits. Repeated FloodWaits are bounded by `max_flood_retries`.
/// Network errors (transport failures, non-flood RPC errors) get an
/// exponential backoff bounded by `max_network_retries`, so a transient
/// blip is absorbed inside the run while a persistent outage backs off
/// instead of failing (and re-firing) instantly. Both counters are
/// independent, so the total attempt count is always bounded.
pub(crate) async fn flood_retry<T, F, Fut>(
    cancel: &CancellationToken,
    mut call: F,
) -> std::result::Result<T, SourceError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, SourceError>>,
{
    retry_with_bounds(cancel, &mut call, RetryBounds::default()).await
}

/// [`flood_retry`] with injectable bounds (tests use millisecond scales).
pub(crate) async fn retry_with_bounds<T, F, Fut>(
    cancel: &CancellationToken,
    call: &mut F,
    bounds: RetryBounds,
) -> std::result::Result<T, SourceError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, SourceError>>,
{
    let mut flood_retries = 0u32;
    let mut network_retries = 0u32;
    loop {
        match call().await {
            Err(SourceError::FloodWait(seconds)) if flood_retries < bounds.max_flood_retries => {
                flood_retries += 1;
                tracing::warn!(
                    seconds,
                    attempt = flood_retries,
                    "source flood wait; sleeping the full window before retrying"
                );
                // Sleep the FULL requested wait in cancel-aware slices.
                let mut remaining = Duration::from_secs(seconds.max(1));
                while remaining > Duration::ZERO {
                    let slice = remaining.min(bounds.max_slice);
                    tokio::select! {
                        () = tokio::time::sleep(slice) => {}
                        () = cancel.cancelled() => return Err(SourceError::Cancelled),
                    }
                    remaining = remaining.saturating_sub(slice);
                }
            }
            Err(SourceError::Network(message)) if network_retries < bounds.max_network_retries => {
                network_retries += 1;
                let exp = network_retries.saturating_sub(1).min(20);
                let delay = bounds
                    .network_backoff_base
                    .saturating_mul(2u32.saturating_pow(exp))
                    .min(bounds.network_backoff_cap);
                tracing::warn!(
                    %message,
                    ?delay,
                    attempt = network_retries,
                    "source network error; backing off before retrying"
                );
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = cancel.cancelled() => return Err(SourceError::Cancelled),
                }
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::importer::sources::SourceAttachment;

    fn message(id: i64, text: &str, grouped_id: Option<i64>) -> SourceMessage {
        SourceMessage {
            id,
            date: 1_700_000_000 + id,
            text: text.to_string(),
            attachments: Vec::new(),
            grouped_id,
            topic_id: None,
            protected: false,
        }
    }

    fn with_attachment(id: i64, grouped_id: Option<i64>, name: &str) -> SourceMessage {
        let mut m = message(id, "", grouped_id);
        m.attachments.push(SourceAttachment {
            file_name: Some(name.to_string()),
            mime_type: Some("application/octet-stream".to_string()),
            size_bytes: Some(3),
            kind: "document".to_string(),
        });
        m
    }

    #[test]
    fn drain_singles_immediately() {
        let mut buffer = vec![message(1, "a", None), message(2, "b", None)];
        let groups = drain_groups(&mut buffer, false);
        assert_eq!(groups.len(), 2);
        assert!(buffer.is_empty());
    }

    #[test]
    fn drain_holds_trailing_open_album() {
        let mut buffer = vec![
            message(1, "a", None),
            with_attachment(2, Some(7), "x.bin"),
            with_attachment(3, Some(7), "y.bin"),
        ];
        let groups = drain_groups(&mut buffer, false);
        assert_eq!(groups.len(), 1, "only the single is complete");
        assert_eq!(groups[0].len(), 1);
        assert_eq!(buffer.len(), 2, "open album stays buffered");

        // Next batch continues the album, then a different message closes it.
        buffer.push(with_attachment(4, Some(7), "z.bin"));
        buffer.push(message(5, "b", None));
        let groups = drain_groups(&mut buffer, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 3, "album merged across batches");
        assert_eq!(groups[1].len(), 1);
        assert!(buffer.is_empty());
    }

    #[test]
    fn drain_flushes_open_album_at_end_of_history() {
        let mut buffer = vec![with_attachment(2, Some(7), "x.bin")];
        let groups = drain_groups(&mut buffer, true);
        assert_eq!(groups.len(), 1);
        assert!(buffer.is_empty());
    }

    #[test]
    fn drain_distinguishes_consecutive_albums() {
        let mut buffer = vec![
            with_attachment(1, Some(7), "a.bin"),
            with_attachment(2, Some(8), "b.bin"),
        ];
        let groups = drain_groups(&mut buffer, true);
        assert_eq!(
            groups.len(),
            2,
            "different grouped_ids are different albums"
        );
    }

    #[test]
    fn content_hash_changes_with_text_and_attachments() {
        let group = vec![message(1, "hello", None)];
        let hash_a = group_content_hash(&group, 0);
        let group_b = vec![message(1, "hello!", None)];
        assert_ne!(hash_a, group_content_hash(&group_b, 0));
        let group_c = vec![with_attachment(1, None, "a.bin")];
        assert_ne!(hash_a, group_content_hash(&group_c, 0));
        // Stable for identical input.
        assert_eq!(hash_a, group_content_hash(&group, 0));
    }

    #[test]
    fn push_extracted_text_respects_cap_and_char_boundaries() {
        let mut texts = Vec::new();
        let mut total = 0usize;

        // Empty input is ignored.
        push_extracted_text(&mut texts, &mut total, "", 100);
        assert!(texts.is_empty());
        assert_eq!(total, 0);

        // Under the cap: kept whole.
        push_extracted_text(&mut texts, &mut total, "hello", 100);
        assert_eq!(texts, vec!["hello".to_string()]);
        assert_eq!(total, 5);

        // Over the cap: truncated to the remaining budget.
        push_extracted_text(&mut texts, &mut total, "0123456789", 12);
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[1], "0123456");
        assert_eq!(total, 12);

        // A full cap ignores further text.
        push_extracted_text(&mut texts, &mut total, "more", 12);
        assert_eq!(texts.len(), 2);
    }

    #[test]
    fn push_extracted_text_never_splits_a_multibyte_char() {
        let mut texts = Vec::new();
        let mut total = 0usize;
        // "Категория" is 9 Cyrillic chars = 18 bytes in UTF-8.
        push_extracted_text(&mut texts, &mut total, "Категория", 11);
        assert_eq!(total, 10, "backs off to the last char boundary");
        assert_eq!(texts[0], "Катег");
        assert!(texts[0].is_char_boundary(texts[0].len()));
    }

    #[tokio::test]
    async fn flood_retry_waits_the_full_floodwait_duration() {
        // Regression: the old code slept min(seconds, max_slice) and retried
        // early, hammering the API during the flood window. The full wait
        // must elapse before the retry.
        let cancel = CancellationToken::new();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let mut call = || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                if calls.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                    Err(SourceError::FloodWait(1))
                } else {
                    Ok(42)
                }
            }
        };
        let bounds = RetryBounds {
            max_slice: Duration::from_millis(50),
            ..RetryBounds::default()
        };
        let start = std::time::Instant::now();
        let result = retry_with_bounds(&cancel, &mut call, bounds).await;
        assert!(matches!(result, Ok(42)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            start.elapsed() >= Duration::from_secs(1),
            "full FloodWait honored, elapsed {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn flood_retry_sleep_is_cancellation_aware() {
        let cancel = CancellationToken::new();
        let mut call = || async { Err::<(), _>(SourceError::FloodWait(30)) };
        let cancel2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel2.cancel();
        });
        let bounds = RetryBounds {
            max_slice: Duration::from_millis(50),
            ..RetryBounds::default()
        };
        let start = std::time::Instant::now();
        let result = retry_with_bounds(&cancel, &mut call, bounds).await;
        assert!(matches!(result, Err(SourceError::Cancelled)));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "cancel interrupts the flood sleep, elapsed {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn network_errors_retry_with_exponential_backoff() {
        let cancel = CancellationToken::new();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let mut call = || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                if calls.load(std::sync::atomic::Ordering::SeqCst) < 3 {
                    Err(SourceError::Network("connection reset".to_string()))
                } else {
                    Ok(7)
                }
            }
        };
        let bounds = RetryBounds {
            network_backoff_base: Duration::from_millis(10),
            network_backoff_cap: Duration::from_millis(100),
            ..RetryBounds::default()
        };
        let start = std::time::Instant::now();
        let result = retry_with_bounds(&cancel, &mut call, bounds).await;
        assert!(matches!(result, Ok(7)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        // Two retries: 10ms + 20ms of backoff.
        assert!(
            start.elapsed() >= Duration::from_millis(30),
            "backoff elapsed before retries, took {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn persistent_network_errors_are_bounded() {
        let cancel = CancellationToken::new();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let mut call = || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err::<(), _>(SourceError::Network("down".to_string())) }
        };
        let bounds = RetryBounds {
            max_network_retries: 2,
            network_backoff_base: Duration::from_millis(1),
            network_backoff_cap: Duration::from_millis(5),
            ..RetryBounds::default()
        };
        let result = retry_with_bounds(&cancel, &mut call, bounds).await;
        assert!(matches!(result, Err(SourceError::Network(_))));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "1 initial + 2 bounded retries, never an avalanche"
        );
    }

    #[tokio::test]
    async fn network_backoff_sleep_is_cancellation_aware() {
        let cancel = CancellationToken::new();
        let mut call = || async { Err::<(), _>(SourceError::Network("down".to_string())) };
        let cancel2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel2.cancel();
        });
        let bounds = RetryBounds {
            network_backoff_base: Duration::from_secs(30),
            network_backoff_cap: Duration::from_secs(30),
            ..RetryBounds::default()
        };
        let start = std::time::Instant::now();
        let result = retry_with_bounds(&cancel, &mut call, bounds).await;
        assert!(matches!(result, Err(SourceError::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn non_retryable_errors_return_immediately() {
        let cancel = CancellationToken::new();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let mut call = || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Err::<(), _>(SourceError::AccessDenied) }
        };
        let result = retry_with_bounds(&cancel, &mut call, RetryBounds::default()).await;
        assert!(matches!(result, Err(SourceError::AccessDenied)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
