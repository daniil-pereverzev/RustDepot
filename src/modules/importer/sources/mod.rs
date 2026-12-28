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

/// Which messages to fetch: id > `after_id`, ascending, at most `limit`.
#[derive(Debug, Clone, Copy)]
pub struct FetchRequest {
    pub chat_id: i64,
    pub topic_id: Option<i64>,
    pub after_id: i64,
    pub limit: usize,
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
    fn fetch_messages<'a>(
        &'a self,
        request: FetchRequest,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<SourceMessage>>;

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
