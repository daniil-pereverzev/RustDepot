//! Telegram MTProto source (feature `importer-telegram`).
//!
//! Uses a dedicated user account through grammers (layer 233). The main bot
//! keeps using Telers/Bot API exclusively; this client exists only to read
//! history and forum topics the bot cannot see. Rules:
//! - only sources explicitly configured by the owner are accessed;
//! - protected-content restrictions are never bypassed (access errors surface
//!   as [`SourceError::AccessDenied`]);
//! - FloodWait, access loss and session revocation map to typed errors;
//! - the session file never leaves `DATA_DIR` and is never logged.
//!
//! Note on grammers 0.12 (layer 233): forums/supergroups arrive as
//! [`Peer::Group`] whose raw TL channel carries the `forum` flag; broadcast
//! channels are [`Peer::Channel`]; the new minimal `community` constructor is
//! [`Peer::Community`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grammers_client::peer::Peer;
use grammers_client::sender::{ConnectionParams, NoRetries};
use grammers_client::session::Session;
use grammers_client::session::types::{PeerId, PeerRef};
use grammers_client::{Client, InvocationError, SenderPool, tl};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::modules::importer::sources::session::{FileSession, session_path};
use crate::modules::importer::sources::{
    AccountInfo, FetchBatch, FetchRequest, ImportSource, SourceAttachment, SourceChat, SourceError,
    SourceFuture, SourceMessage, SourceTopic,
};

/// Forum "General" topic id and topic matching live in the shared sources
/// module (single system); re-exported here for existing call sites.
pub use crate::modules::importer::sources::{GENERAL_TOPIC_ID, topic_matches};

/// Avatar download cap for the admin UI.
const MAX_AVATAR_BYTES: u64 = 64 * 1024;
/// Cap on dialogs materialized by one `list_chats` call; the admin picker
/// paginates locally, so a huge account cannot grow this without bound.
const MAX_DIALOGS_LISTED: usize = 500;
/// Raw history messages scanned per fetch call at most. A sparse topic
/// filter must not turn one fetch into an unbounded history walk; the
/// pipeline calls again from `max_scanned_id` until `has_more` is false.
const RAW_SCAN_MULTIPLIER: usize = 10;
const RAW_SCAN_MIN: usize = 100;
/// Longest single sleep slice of the shared flood gate, so multi-minute
/// penalties stay cancellation-aware.
const MAX_FLOOD_GATE_SLICE: Duration = Duration::from_secs(60);

/// Shared flood-penalty gate of one MTProto client.
///
/// Telegram's FLOOD_WAIT is per account, not per call: when any call through
/// this client is told to wait N seconds, EVERY call must wait out that
/// window before issuing its next RPC. Without a shared gate, concurrent
/// import runs (and admin UI calls) sleep independently and re-hit Telegram
/// simultaneously when their own timers expire — the synchronized retry
/// avalanche that makes Telegram extend the penalty. The pipeline's
/// `flood_retry` sleeps the full wait for the call that saw the error; this
/// gate additionally holds back every other call through the same client.
#[derive(Default)]
struct FloodGate {
    until: Mutex<Option<Instant>>,
}

impl FloodGate {
    /// Record a penalty, keeping the latest (longest) window.
    fn observe(&self, seconds: u64) {
        let until = Instant::now() + Duration::from_secs(seconds.max(1));
        let mut gate = self.until.lock().unwrap_or_else(|e| e.into_inner());
        if gate.is_none_or(|current| until > current) {
            *gate = Some(until);
        }
    }

    /// Remaining penalty time, when a window is still active.
    fn remaining(&self) -> Option<Duration> {
        let gate = self.until.lock().unwrap_or_else(|e| e.into_inner());
        gate.and_then(|until| until.checked_duration_since(Instant::now()))
    }

    /// Wait out the active penalty before the next RPC. Cancel-aware: a
    /// stopped run or UI action never sleeps out a penalty window.
    async fn wait(&self, cancel: &CancellationToken) -> Result<(), SourceError> {
        loop {
            let Some(remaining) = self.remaining() else {
                return Ok(());
            };
            if remaining.is_zero() {
                return Ok(());
            }
            let slice = remaining.min(MAX_FLOOD_GATE_SLICE);
            tokio::select! {
                () = tokio::time::sleep(slice) => {}
                () = cancel.cancelled() => return Err(SourceError::Cancelled),
            }
        }
    }
}

/// The Telegram MTProto source bound to one user session.
pub struct TelegramSource {
    client: Client,
    session: Arc<FileSession>,
    runner: Mutex<Option<JoinHandle<()>>>,
    /// Shared flood-penalty gate (see [`FloodGate`]).
    flood_gate: FloodGate,
}

impl TelegramSource {
    /// Connect with the configured API credentials and the saved session.
    ///
    /// Errors:
    /// - [`SourceError::NotConfigured`] when credentials are missing or no
    ///   session exists yet (run `rustdepot import-auth`);
    /// - [`SourceError::SessionRevoked`] when a session file exists but
    ///   Telegram no longer accepts it.
    pub async fn connect(config: &Config) -> Result<Self, SourceError> {
        let api_id = config.telegram_api_id.ok_or(SourceError::NotConfigured)?;
        if config.telegram_api_hash.is_none() {
            return Err(SourceError::NotConfigured);
        }
        let path = session_path(&config.data_dir);
        let (session, existed) = FileSession::open(path)
            .await
            .map_err(|e| SourceError::Network(e.to_string()))?;
        // Grammers' default retry policy (AutoSleep) retries FLOOD_WAITs up
        // to 60s and I/O errors once after 1s INSIDE the library: invisible
        // to the pipeline's cancel-aware flood_retry, uncoordinated across
        // concurrent runs, and not interruptible by the run's cancellation
        // token. Disable it so every retry happens through the pipeline's
        // bounded, cancel-aware policy plus the shared flood gate below —
        // one retry system, not two stacked ones.
        let params = ConnectionParams {
            retry_policy: Box::new(NoRetries),
            ..Default::default()
        };
        let pool = SenderPool::with_configuration(session.clone(), api_id, params);
        let SenderPool { runner, handle, .. } = pool;
        let client = Client::new(handle);
        let runner_handle = tokio::spawn(runner.run());

        let authorized = client.is_authorized().await.map_err(map_invocation_error);
        match authorized {
            Ok(true) => Ok(Self {
                client,
                session,
                runner: Mutex::new(Some(runner_handle)),
                flood_gate: FloodGate::default(),
            }),
            Ok(false) => {
                runner_handle.abort();
                Err(if existed {
                    SourceError::SessionRevoked
                } else {
                    SourceError::NotConfigured
                })
            }
            Err(err) => {
                runner_handle.abort();
                Err(err)
            }
        }
    }

    /// The connected client (diagnostics and the CLI auth flow).
    pub fn client(&self) -> &Client {
        &self.client
    }

    async fn peer_ref(&self, chat_id: i64) -> Result<PeerRef, SourceError> {
        let peer_id = PeerId::from_bot_api_dialog_id(chat_id).ok_or(SourceError::NotFound)?;
        self.session
            .peer_ref(peer_id)
            .await
            .map_err(|e| SourceError::Network(e.to_string()))?
            .ok_or(SourceError::AccessDenied)
    }

    /// Map an invocation error, recording any flood penalty in the shared
    /// gate so every concurrent call through this client respects the same
    /// window before its next RPC.
    fn map_err(&self, err: InvocationError) -> SourceError {
        let mapped = map_invocation_error(err);
        if let SourceError::FloodWait(seconds) = &mapped {
            self.flood_gate.observe(*seconds);
        }
        mapped
    }
}

impl Drop for TelegramSource {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.runner.lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
        // Best-effort final persist of throttled state.
        let _ = self.session.flush();
    }
}

/// Map a grammers invocation error to the source error taxonomy.
/// Error names are Telegram RPC constants (no user content, no secrets).
pub fn map_invocation_error(err: InvocationError) -> SourceError {
    match err {
        InvocationError::Rpc(rpc) => {
            if rpc.is("FLOOD_WAIT") {
                SourceError::FloodWait(u64::from(rpc.value.unwrap_or(0)))
            } else if rpc.name == "AUTH_KEY_UNREGISTERED" || rpc.name == "AUTH_KEY_INVALID" {
                SourceError::SessionRevoked
            } else if [
                "USER_NOT_PARTICIPANT",
                "CHAT_WRITE_FORBIDDEN",
                "CHANNEL_PRIVATE",
                "PEER_ID_INVALID",
                "ACCESS_DENIED",
                "USER_PRIVACY_RESTRICTED",
                "INPUT_USER_DEACTIVATED",
            ]
            .iter()
            .any(|name| rpc.name.contains(name))
            {
                SourceError::AccessDenied
            } else if rpc.name.contains("NOT_FOUND") {
                SourceError::NotFound
            } else {
                SourceError::Network(format!("rpc error {} ({})", rpc.name, rpc.code))
            }
        }
        InvocationError::Io(err) => SourceError::Network(format!("io: {err}")),
        InvocationError::Session(_) => SourceError::Network("session error".to_string()),
        _ => SourceError::Network("invocation failed".to_string()),
    }
}

/// Whether a group peer is a forum (megagroup with the forum flag).
fn group_is_forum(group: &grammers_client::peer::Group) -> bool {
    matches!(&group.raw, tl::enums::Chat::Channel(channel) if channel.forum)
}

/// Forum topic id of a raw TL message.
///
/// Verified against the layer-233 TL schema (`messageReplyHeader#ddb5ab75`)
/// and Telegram's MTProto forum semantics:
/// - A normal (top-level) message sent directly inside a custom forum topic
///   sets `forum_topic: true`, `reply_to_msg_id: Some(topic_id)`, and leaves
///   `reply_to_top_id` as `None`.
/// - A reply to another message *inside* a custom forum topic sets
///   `forum_topic: true`, `reply_to_top_id: Some(topic_id)`, and
///   `reply_to_msg_id: Some(replied_msg_id)`.
/// - Plain replies in the General topic (`id = 1`) leave `forum_topic: false`
///   and `reply_to_top_id: None`; messages without a reply header and story
///   replies also have no explicit topic id and map to `None` (General).
fn topic_id_of(raw: &tl::enums::Message) -> Option<i64> {
    let reply_to = match raw {
        tl::enums::Message::Message(m) => &m.reply_to,
        tl::enums::Message::Service(m) => &m.reply_to,
        tl::enums::Message::Empty(_) => return None,
    };
    match reply_to {
        Some(tl::enums::MessageReplyHeader::Header(header)) => {
            if header.forum_topic {
                header
                    .reply_to_top_id
                    .or(header.reply_to_msg_id)
                    .map(i64::from)
            } else {
                header.reply_to_top_id.map(i64::from)
            }
        }
        // Story replies and header-less messages have no forum topic.
        _ => None,
    }
}

/// Whether the raw message is protected content (TL `noforwards`): the chat
/// restricts saving/forwarding, so the importer must never re-upload or
/// redistribute it through the catalog.
fn is_protected(raw: &tl::enums::Message) -> bool {
    match raw {
        tl::enums::Message::Message(m) => m.noforwards,
        _ => false,
    }
}

/// Map a grammers message to the source format.
fn map_message(message: &grammers_client::message::Message) -> SourceMessage {
    let topic_id = topic_id_of(&message.raw);
    let protected = is_protected(&message.raw);
    let attachments = message
        .media()
        .as_ref()
        .and_then(map_media)
        .into_iter()
        .collect();
    SourceMessage {
        id: i64::from(message.id()),
        date: message.date().as_second(),
        text: message.text().to_string(),
        attachments,
        grouped_id: message.grouped_id(),
        topic_id,
        protected,
    }
}

/// Map message media to an attachment descriptor (metadata only).
fn map_media(media: &grammers_client::media::Media) -> Option<SourceAttachment> {
    use grammers_client::media::Media;
    match media {
        Media::Photo(photo) => Some(SourceAttachment {
            file_name: None,
            mime_type: Some("image/jpeg".to_string()),
            size_bytes: photo.size().map(|size| size as u64),
            kind: "photo".to_string(),
        }),
        Media::Document(document) => Some(SourceAttachment {
            file_name: document.name().map(str::to_string),
            mime_type: document.mime_type().map(str::to_string),
            size_bytes: document.size().map(|size| size as u64),
            kind: document_kind(document).to_string(),
        }),
        Media::Sticker(sticker) => Some(SourceAttachment {
            file_name: sticker.document.name().map(str::to_string),
            mime_type: sticker.document.mime_type().map(str::to_string),
            size_bytes: sticker.document.size().map(|size| size as u64),
            kind: "sticker".to_string(),
        }),
        // Polls, geo, contacts, dice, web pages, ... carry no downloadable
        // file for the catalog.
        _ => None,
    }
}

/// Catalog kind for a document, from its TL attributes.
fn document_kind(document: &grammers_client::media::Document) -> &'static str {
    if document.is_animated() {
        "animation"
    } else if document.resolution().is_some() {
        "video"
    } else if document.audio_title().is_some() || document.performer().is_some() {
        "audio"
    } else if document.duration().is_some() {
        "voice"
    } else {
        "document"
    }
}

impl ImportSource for TelegramSource {
    fn kind(&self) -> &'static str {
        "telegram"
    }

    fn list_chats<'a>(
        &'a self,
        query: Option<&'a str>,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<SourceChat>> {
        Box::pin(async move {
            self.flood_gate.wait(cancel).await?;
            let query = query
                .map(|q| q.trim().to_lowercase())
                .filter(|q| !q.is_empty());
            let mut iter = self.client.iter_dialogs();
            let mut out = Vec::new();
            while let Some(dialog) = iter.next().await.map_err(|err| self.map_err(err))? {
                if cancel.is_cancelled() {
                    return Err(SourceError::Cancelled);
                }
                let peer = dialog.peer();
                let title = peer.name().unwrap_or("").to_string();
                let username = peer.username().map(str::to_string);
                if let Some(query) = &query {
                    let haystack = format!(
                        "{} {}",
                        title.to_lowercase(),
                        username.as_deref().unwrap_or("").to_lowercase()
                    );
                    if !haystack.contains(query.as_str()) {
                        continue;
                    }
                }
                let (is_forum, is_channel) = match peer {
                    Peer::Channel(_) => (false, true),
                    Peer::Group(group) => (group_is_forum(group), false),
                    _ => (false, false),
                };
                out.push(SourceChat {
                    id: peer.id().bot_api_dialog_id_unchecked(),
                    title,
                    username,
                    is_forum,
                    is_channel,
                    // Avatars are fetched on demand via `chat_avatar`.
                    avatar: None,
                });
                if out.len() >= MAX_DIALOGS_LISTED {
                    break;
                }
            }
            Ok(out)
        })
    }

    fn chat_avatar<'a>(
        &'a self,
        chat_id: i64,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            self.flood_gate.wait(cancel).await?;
            let peer_ref = self.peer_ref(chat_id).await?;
            // Most recent profile photo (works for users, groups, channels).
            let mut photos = self.client.iter_profile_photos(peer_ref);
            let photo = photos.next().await.map_err(|err| self.map_err(err))?;
            let Some(photo) = photo else {
                return Ok(None);
            };
            let mut iter = self.client.iter_download(&photo);
            let mut out = Vec::new();
            while let Some(chunk) = iter.next().await.map_err(|err| self.map_err(err))? {
                if cancel.is_cancelled() {
                    return Err(SourceError::Cancelled);
                }
                if out.len() + chunk.len() > MAX_AVATAR_BYTES as usize {
                    break;
                }
                out.extend_from_slice(&chunk);
            }
            if out.is_empty() {
                Ok(None)
            } else {
                Ok(Some(out))
            }
        })
    }

    fn list_topics<'a>(
        &'a self,
        chat_id: i64,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<SourceTopic>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            self.flood_gate.wait(cancel).await?;
            let peer_ref = self.peer_ref(chat_id).await?;
            let peer = self
                .client
                .resolve_peer(peer_ref)
                .await
                .map_err(|err| self.map_err(err))?;
            let is_forum = match &peer {
                Peer::Group(group) => group_is_forum(group),
                Peer::Channel(channel) => channel.raw.forum,
                _ => false,
            };
            if !is_forum {
                return Ok(Vec::new());
            }
            let result = self
                .client
                .invoke(&tl::functions::messages::GetForumTopics {
                    peer: peer_ref.into(),
                    q: None,
                    offset_date: 0,
                    offset_id: 0,
                    offset_topic: 0,
                    limit: 100,
                })
                .await
                .map_err(|err| self.map_err(err))?;
            let tl::enums::messages::ForumTopics::Topics(topics) = result;
            Ok(topics
                .topics
                .iter()
                .filter_map(|topic| match topic {
                    tl::enums::ForumTopic::Topic(topic) => Some(SourceTopic {
                        id: i64::from(topic.id),
                        title: topic.title.clone(),
                    }),
                    _ => None,
                })
                .collect())
        })
    }

    fn check_access<'a>(
        &'a self,
        chat_id: i64,
        topic_id: Option<i64>,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            self.flood_gate.wait(cancel).await?;
            let peer_ref = self.peer_ref(chat_id).await?;
            let peer = self
                .client
                .resolve_peer(peer_ref)
                .await
                .map_err(|err| self.map_err(err))?;
            let Some(topic_id) = topic_id else {
                return Ok(());
            };
            // A topic id is only meaningful for forums; verify the topic
            // still exists so a deleted topic fails loudly instead of
            // silently importing nothing forever.
            let is_forum = match &peer {
                Peer::Group(group) => group_is_forum(group),
                Peer::Channel(channel) => channel.raw.forum,
                _ => false,
            };
            if !is_forum {
                return Err(SourceError::NotFound);
            }
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            let result = self
                .client
                .invoke(&tl::functions::messages::GetForumTopicsById {
                    peer: peer_ref.into(),
                    topics: vec![topic_id as i32],
                })
                .await
                .map_err(|err| self.map_err(err))?;
            let tl::enums::messages::ForumTopics::Topics(topics) = result;
            let exists = topics.topics.iter().any(|topic| match topic {
                tl::enums::ForumTopic::Topic(topic) => i64::from(topic.id) == topic_id,
                _ => false,
            });
            if exists {
                Ok(())
            } else {
                Err(SourceError::NotFound)
            }
        })
    }

    fn fetch_messages<'a>(
        &'a self,
        request: FetchRequest,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, FetchBatch> {
        Box::pin(async move {
            self.flood_gate.wait(cancel).await?;
            let peer_ref = self.peer_ref(request.chat_id).await?;
            // NB: `iter_messages` has no server-side topic filter; raw
            // history is scanned and filtered locally. The raw scan is
            // capped independently of `request.limit` (which bounds only
            // MATCHING messages) so a short matching result never looks
            // like end-of-history.
            let raw_cap = (request.limit * RAW_SCAN_MULTIPLIER).max(RAW_SCAN_MIN);
            let mut iter = self
                .client
                .iter_messages(peer_ref)
                .offset_id(request.after_id as i32)
                .reverse(true);
            let mut out = Vec::new();
            let mut max_scanned_id = request.after_id;
            let mut scanned: usize = 0;
            let mut has_more = false;
            while let Some(message) = iter.next().await.map_err(|err| self.map_err(err))? {
                if cancel.is_cancelled() {
                    return Err(SourceError::Cancelled);
                }
                scanned += 1;
                let mapped = map_message(&message);
                max_scanned_id = max_scanned_id.max(mapped.id);
                // Collect FIRST, then apply the raw cap: the boundary message
                // must not be scanned past without being returned (it would
                // never be fetched again).
                if topic_matches(mapped.topic_id, request.topic_id) {
                    out.push(mapped);
                    if out.len() >= request.limit {
                        has_more = true;
                        break;
                    }
                }
                if scanned >= raw_cap {
                    has_more = true;
                    break;
                }
            }
            Ok(FetchBatch {
                messages: out,
                max_scanned_id,
                has_more,
            })
        })
    }

    fn download<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        attachment_index: usize,
        max_bytes: u64,
        cancel: &'a CancellationToken,
    ) -> SourceFuture<'a, Vec<u8>> {
        Box::pin(async move {
            // MTProto messages carry a single media; albums arrive as
            // separate messages sharing a grouped_id.
            if attachment_index != 0 {
                return Err(SourceError::NotFound);
            }
            self.flood_gate.wait(cancel).await?;
            let peer_ref = self.peer_ref(chat_id).await?;
            let messages = self
                .client
                .get_messages_by_id(peer_ref, &[message_id as i32])
                .await
                .map_err(|err| self.map_err(err))?;
            let message = messages
                .into_iter()
                .next()
                .flatten()
                .ok_or(SourceError::NotFound)?;
            // Defense in depth on top of the pipeline's group-level gate:
            // protected content is never downloaded for redistribution.
            if is_protected(&message.raw) {
                return Err(SourceError::AccessDenied);
            }
            let media = message.media().ok_or(SourceError::NotFound)?;
            let mut iter = self.client.iter_download(&media);
            let mut out = Vec::new();
            while let Some(chunk) = iter.next().await.map_err(|err| self.map_err(err))? {
                if cancel.is_cancelled() {
                    return Err(SourceError::Cancelled);
                }
                if out.len() + chunk.len() > max_bytes as usize {
                    return Err(SourceError::TooLarge);
                }
                out.extend_from_slice(&chunk);
            }
            Ok(out)
        })
    }

    fn account_info<'a>(&'a self, cancel: &'a CancellationToken) -> SourceFuture<'a, AccountInfo> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            self.flood_gate.wait(cancel).await?;
            let user = self
                .client
                .get_me()
                .await
                .map_err(|err| self.map_err(err))?;
            let display_name = [user.first_name(), user.last_name()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            Ok(AccountInfo {
                user_id: user.id().bare_id_unchecked(),
                phone: user.phone().map(str::to_string),
                display_name,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::sender::RpcError;

    fn rpc(name: &str, value: Option<u32>) -> InvocationError {
        InvocationError::Rpc(RpcError {
            code: 420,
            name: name.to_string(),
            value,
            caused_by: None,
        })
    }

    #[test]
    fn flood_wait_maps_with_seconds() {
        let err = map_invocation_error(rpc("FLOOD_WAIT", Some(31)));
        assert!(matches!(err, SourceError::FloodWait(31)));
    }

    #[test]
    fn revoked_session_maps() {
        for name in ["AUTH_KEY_UNREGISTERED", "AUTH_KEY_INVALID"] {
            assert!(matches!(
                map_invocation_error(rpc(name, None)),
                SourceError::SessionRevoked
            ));
        }
    }

    #[test]
    fn access_denied_variants_map() {
        for name in [
            "USER_NOT_PARTICIPANT",
            "CHAT_WRITE_FORBIDDEN",
            "CHANNEL_PRIVATE",
            "PEER_ID_INVALID",
        ] {
            assert!(
                matches!(
                    map_invocation_error(rpc(name, None)),
                    SourceError::AccessDenied
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn not_found_and_generic_map() {
        assert!(matches!(
            map_invocation_error(rpc("CHAT_NOT_FOUND", None)),
            SourceError::NotFound
        ));
        assert!(matches!(
            map_invocation_error(rpc("SOMETHING_ELSE", None)),
            SourceError::Network(_)
        ));
    }

    #[test]
    fn topic_matching_rules() {
        assert!(topic_matches(Some(5), None));
        assert!(topic_matches(None, None));
        assert!(topic_matches(Some(5), Some(5)));
        assert!(!topic_matches(Some(5), Some(6)));
        assert!(!topic_matches(None, Some(5)));
        assert!(topic_matches(None, Some(GENERAL_TOPIC_ID)));
        assert!(!topic_matches(Some(5), Some(GENERAL_TOPIC_ID)));
    }

    // ----- topic detection against real TL structures (layer 233) -----

    fn peer() -> tl::enums::Peer {
        tl::enums::Peer::User(tl::types::PeerUser { user_id: 1 })
    }

    fn reply_header(
        forum_topic: bool,
        top_id: Option<i32>,
        msg_id: Option<i32>,
    ) -> tl::enums::MessageReplyHeader {
        tl::enums::MessageReplyHeader::Header(tl::types::MessageReplyHeader {
            reply_to_scheduled: false,
            forum_topic,
            quote: false,
            reply_to_ephemeral: false,
            reply_to_msg_id: msg_id,
            reply_to_peer_id: None,
            reply_from: None,
            reply_media: None,
            reply_to_top_id: top_id,
            quote_text: None,
            quote_entities: None,
            quote_offset: None,
            todo_item_id: None,
            poll_option: None,
            quote_rich: None,
        })
    }

    fn raw_message(
        reply_to: Option<tl::enums::MessageReplyHeader>,
        noforwards: bool,
    ) -> tl::enums::Message {
        tl::enums::Message::Message(tl::types::Message {
            out: false,
            mentioned: false,
            media_unread: false,
            silent: false,
            post: false,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards,
            invert_media: false,
            offline: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            paid_suggested_post_ton: false,
            id: 10,
            from_id: None,
            from_boosts_applied: None,
            from_rank: None,
            peer_id: peer(),
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            reply_to,
            date: 1_700_000_000,
            message: String::new(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
            schedule_repeat_period: None,
            summary_from_language: None,
            rich_message: None,
        })
    }

    #[test]
    fn topic_id_handles_real_mtproto_forum_reply_headers() {
        // Real Telegram MTProto: a top-level message posted directly in
        // forum topic 5 sets forum_topic = true, reply_to_msg_id = Some(5),
        // and reply_to_top_id = None.
        let raw = raw_message(Some(reply_header(true, None, Some(5))), false);
        assert_eq!(topic_id_of(&raw), Some(5));
        assert!(topic_matches(topic_id_of(&raw), Some(5)));

        // A reply to message 42 inside forum topic 5 sets forum_topic = true,
        // reply_to_top_id = Some(5), reply_to_msg_id = Some(42): top id wins.
        let raw = raw_message(Some(reply_header(true, Some(5), Some(42))), false);
        assert_eq!(topic_id_of(&raw), Some(5));

        // A reply inside forum topic 5 even if forum_topic were unset still
        // respects reply_to_top_id.
        let raw = raw_message(Some(reply_header(false, Some(5), Some(3))), false);
        assert_eq!(topic_id_of(&raw), Some(5));

        // A plain reply in the General topic (forum_topic = false, no top id)
        // maps to None (General), never to the replied message id.
        let raw = raw_message(Some(reply_header(false, None, Some(3))), false);
        assert_eq!(topic_id_of(&raw), None);
        assert!(topic_matches(topic_id_of(&raw), Some(GENERAL_TOPIC_ID)));
        assert!(!topic_matches(topic_id_of(&raw), Some(3)));

        // No reply header at all -> General topic.
        let raw = raw_message(None, false);
        assert_eq!(topic_id_of(&raw), None);

        // Story replies use a different constructor and have no topic.
        let raw = raw_message(
            Some(tl::enums::MessageReplyHeader::MessageReplyStoryHeader(
                tl::types::MessageReplyStoryHeader {
                    peer: peer(),
                    story_id: 7,
                },
            )),
            false,
        );
        assert_eq!(topic_id_of(&raw), None);

        // Empty messages carry no topic.
        let raw = tl::enums::Message::Empty(tl::types::MessageEmpty {
            id: 1,
            peer_id: None,
        });
        assert_eq!(topic_id_of(&raw), None);
    }

    #[test]
    fn service_messages_in_topics_are_detected() {
        // Service messages with reply_to_top_id set.
        let raw = tl::enums::Message::Service(tl::types::MessageService {
            out: false,
            mentioned: false,
            media_unread: false,
            reactions_are_possible: false,
            silent: false,
            post: false,
            legacy: false,
            id: 11,
            from_id: None,
            peer_id: peer(),
            saved_peer_id: None,
            reply_to: Some(reply_header(true, Some(9), None)),
            date: 1_700_000_000,
            action: tl::enums::MessageAction::Empty,
            reactions: None,
            ttl_period: None,
        });
        assert_eq!(topic_id_of(&raw), Some(9));

        // Service message posted directly in topic 9 (reply_to_top_id = None).
        let raw = tl::enums::Message::Service(tl::types::MessageService {
            out: false,
            mentioned: false,
            media_unread: false,
            reactions_are_possible: false,
            silent: false,
            post: false,
            legacy: false,
            id: 12,
            from_id: None,
            peer_id: peer(),
            saved_peer_id: None,
            reply_to: Some(reply_header(true, None, Some(9))),
            date: 1_700_000_000,
            action: tl::enums::MessageAction::Empty,
            reactions: None,
            ttl_period: None,
        });
        assert_eq!(topic_id_of(&raw), Some(9));
    }

    #[test]
    fn protected_content_flag_comes_from_noforwards() {
        let raw = raw_message(None, true);
        assert!(is_protected(&raw));
        let raw = raw_message(None, false);
        assert!(!is_protected(&raw));
        // Service and empty messages are never flagged.
        let raw = tl::enums::Message::Empty(tl::types::MessageEmpty {
            id: 1,
            peer_id: None,
        });
        assert!(!is_protected(&raw));
    }

    // ----- shared flood gate -----

    #[test]
    fn flood_gate_records_the_longest_window() {
        let gate = FloodGate::default();
        assert!(gate.remaining().is_none());
        gate.observe(30);
        let first = gate.remaining().expect("window active");
        assert!(
            first > Duration::from_secs(28) && first <= Duration::from_secs(30),
            "window ~30s, got {first:?}"
        );
        // A shorter penalty never shortens an active window.
        gate.observe(5);
        let second = gate.remaining().expect("window active");
        assert!(second >= first.saturating_sub(Duration::from_secs(1)));
        // A longer penalty extends it.
        gate.observe(120);
        let third = gate.remaining().expect("window active");
        assert!(third > Duration::from_secs(100), "extended, got {third:?}");
    }

    #[tokio::test]
    async fn flood_gate_wait_blocks_until_the_window_elapses() {
        let gate = FloodGate::default();
        gate.observe(1);
        let cancel = CancellationToken::new();
        let start = Instant::now();
        gate.wait(&cancel).await.unwrap();
        assert!(
            start.elapsed() >= Duration::from_secs(1),
            "waited out the full window, elapsed {:?}",
            start.elapsed()
        );
        assert!(gate.remaining().is_none());
    }

    #[tokio::test]
    async fn flood_gate_wait_is_cancellation_aware() {
        let gate = FloodGate::default();
        gate.observe(30);
        let cancel = CancellationToken::new();
        let cancel2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel2.cancel();
        });
        let start = Instant::now();
        let result = gate.wait(&cancel).await;
        assert!(matches!(result, Err(SourceError::Cancelled)));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "cancel interrupts the gate wait, elapsed {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn flood_gate_expired_window_does_not_block() {
        let gate = FloodGate::default();
        gate.observe(1);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let cancel = CancellationToken::new();
        let start = Instant::now();
        gate.wait(&cancel).await.unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "expired window returns immediately, elapsed {:?}",
            start.elapsed()
        );
    }
}
