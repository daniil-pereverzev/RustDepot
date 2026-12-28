//! Import sources: the abstraction over where posts come from.
//!
//! The first implementation is Telegram via a dedicated MTProto user client
//! (feature `importer-telegram`, see `sources/telegram.rs`). The pipeline
//! and tests depend only on this trait; mock sources implement it in tests.
//!
//! Security rules for implementations:
//! - only sources explicitly configured by the owner are ever accessed;
//! - protected content restrictions are never bypassed;
//! - FloodWait, access loss and session revocation surface as typed errors;
//! - downloads are bounded by `max_bytes` and honor cancellation.

#[cfg(feature = "importer-telegram")]
pub mod session;
#[cfg(feature = "importer-telegram")]
pub mod telegram;

use std::future::Future;
use std::pin::Pin;

use tokio_util::sync::CancellationToken;

/// Forum "General" topic id (messages without an explicit topic).
pub const GENERAL_TOPIC_ID: i64 = 1;

/// Whether a message belongs to the requested topic.
/// `None` topic means the whole chat; [`GENERAL_TOPIC_ID`] collects messages
/// without an explicit topic. Shared by source implementations and tests.
pub fn topic_matches(message_topic: Option<i64>, requested: Option<i64>) -> bool {
    match requested {
        None => true,
        Some(requested) => match message_topic {
            Some(actual) => actual == requested,
            None => requested == GENERAL_TOPIC_ID,
        },
    }
}

/// One attachment of a source message (metadata only; bytes come from
/// [`ImportSource::download`]).
#[derive(Debug, Clone)]
pub struct SourceAttachment {
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<u64>,
    /// document | photo | video | audio | voice | animation | ...
    pub kind: String,
}

/// One source message to process.
#[derive(Debug, Clone)]
pub struct SourceMessage {
    pub id: i64,
    /// Unix seconds UTC.
    pub date: i64,
    pub text: String,
    pub attachments: Vec<SourceAttachment>,
    /// Album group id when the message belongs to an album (Telegram
    /// `grouped_id`); album members arrive as separate messages.
    pub grouped_id: Option<i64>,
    /// Forum topic id this message belongs to (None = no topic / general).
    pub topic_id: Option<i64>,
    /// Whether the source marks this message as protected content
    /// (Telegram `noforwards`: the chat restricts saving/forwarding).
    /// Protected messages must never be re-uploaded or redistributed
    /// through the catalog; the pipeline skips them with a recorded reason.
    pub protected: bool,
}

/// A chat/channel/forum the user account can access.
#[derive(Debug, Clone)]
pub struct SourceChat {
    pub id: i64,
    pub title: String,
    /// Public @username without '@', when available.
    pub username: Option<String>,
    pub is_forum: bool,
    pub is_channel: bool,
    /// Small avatar JPEG/PNG bytes (capped by the implementation), if any.
    pub avatar: Option<Vec<u8>>,
}

impl SourceChat {
    /// Accessible link for the admin UI (public username link when present).
    pub fn link(&self) -> Option<String> {
        self.username
            .as_ref()
            .map(|username| format!("https://t.me/{username}"))
    }
}

/// A forum topic inside a chat.
#[derive(Debug, Clone)]
pub struct SourceTopic {
    pub id: i64,
    pub title: String,
}

/// Which messages to fetch: id > `after_id`, ascending, at most `limit`
/// matching messages.
#[derive(Debug, Clone, Copy)]
pub struct FetchRequest {
    pub chat_id: i64,
    pub topic_id: Option<i64>,
    pub after_id: i64,
    pub limit: usize,
}

/// One fetch batch. `has_more` and `max_scanned_id` make the batch boundary
/// explicit so the pipeline never guesses end-of-history from the number of
/// *matching* messages (a topic filter can match few of many scanned).
#[derive(Debug, Clone)]
pub struct FetchBatch {
    /// Matching messages, ascending by id.
    pub messages: Vec<SourceMessage>,
    /// Highest source message id scanned (matching or not). The next fetch
    /// must start after this id so scanned non-matching messages are not
    /// re-read within the run.
    pub max_scanned_id: i64,
    /// Whether more history may exist beyond this batch. False only when the
    /// source is certain history is exhausted.
    pub has_more: bool,
}

/// The connected user account (admin session screen).
#[derive(Debug, Clone)]
pub struct AccountInfo {
    pub user_id: i64,
    pub phone: Option<String>,
    pub display_name: String,
}

/// Source-level failures. Messages never contain session material.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("source is not configured (missing API credentials or session)")]
    NotConfigured,
    #[error("no access to the source (lost membership or restricted content)")]
    AccessDenied,
    #[error("source not found")]
    NotFound,
    #[error("telegram flood wait: retry after {0} seconds")]
    FloodWait(u64),
    #[error("telegram session was revoked; run `rustdepot import-auth` again")]
    SessionRevoked,
    #[error("source network error: {0}")]
    Network(String),
    #[error("download exceeds the configured size limit")]
    TooLarge,
    #[error("source request cancelled")]
    Cancelled,
    #[error("source does not support this operation")]
    Unsupported,
}

pub type SourceFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SourceError>> + Send + 'a>>;

/// The source contract. All methods must honor `cancel` promptly.
pub trait ImportSource: Send + Sync {
    /// Stable kind id, e.g. `telegram`.
    fn kind(&self) -> &'static str;

    /// Chats visible to the account, optionally filtered by a local query
    /// (title/username substring, case-insensitive).
    fn list_chats<'a>(
        &'a self,
        query: Option<&'a str>,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<SourceChat>>;

    /// Avatar bytes of one chat (capped by the implementation).
    /// Default: no avatar support.
    fn chat_avatar<'a>(
        &'a self,
        _chat_id: i64,
        _cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move { Ok(None) })
    }

    /// Forum topics of a chat (empty for non-forum chats).
    fn list_topics<'a>(
        &'a self,
        chat_id: i64,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<SourceTopic>>;

    /// Verify the account can still read the chat/topic.
    fn check_access<'a>(
        &'a self,
        chat_id: i64,
        topic_id: Option<i64>,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, ()>;

    /// Fetch messages after `after_id` (ascending, bounded by `limit`).
    /// Implementations must report `max_scanned_id`/`has_more` honestly:
    /// the pipeline relies on them for end-of-history detection and for
    /// advancing the scan position past non-matching messages.
    fn fetch_messages<'a>(
        &'a self,
        request: FetchRequest,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, FetchBatch>;

    /// Download one attachment's bytes, bounded by `max_bytes`.
    fn download<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        attachment_index: usize,
        max_bytes: u64,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<u8>>;

    /// Connected account info for the admin session screen.
    fn account_info<'a>(&'a self, cancel: &'a CancellationToken) -> SourceFuture<'a, AccountInfo>;
}
