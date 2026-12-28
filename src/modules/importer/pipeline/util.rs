//! Pure helpers of the import pipeline: album group draining, content
//! hashing and FloodWait backoff (split by responsibility, AGENTS.md
//! file-size rule).

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::{MAX_FLOOD_RETRIES, MAX_FLOOD_SLEEP};
use crate::modules::importer::attachments::sha256_hex;
use crate::modules::importer::sources::{SourceError, SourceMessage};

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

/// Run one source call, honouring FloodWait with bounded, cancel-aware
/// backoff. Other errors return immediately.
pub(crate) async fn flood_retry<T, F, Fut>(
    cancel: &CancellationToken,
    mut call: F,
) -> std::result::Result<T, SourceError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, SourceError>>,
{
    let mut retries = 0u32;
    loop {
        match call().await {
            Err(SourceError::FloodWait(seconds)) if retries < MAX_FLOOD_RETRIES => {
                retries += 1;
                let sleep = Duration::from_secs(seconds.max(1)).min(MAX_FLOOD_SLEEP);
                tokio::select! {
                    () = tokio::time::sleep(sleep) => {}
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
}
