//! Bot-API re-upload bridge: turns source bytes into bot-scoped `file_id`
//! references the catalog can send.
//!
//! Telegram binds `file_id` values to the bot that received the file, so
//! attachments fetched through the MTProto user client must be re-uploaded
//! through the Bot API (to the configured storage chat, the owner's private
//! chat by default) before the catalog can deliver them. Photos are sent as
//! photos, everything else as documents (Telegram renders any file kind
//! correctly through sendDocument).

use std::sync::Arc;

use telers::Bot;
use telers::methods::{SendDocument, SendPhoto};
use telers::types::InputFile;
use tokio_util::sync::CancellationToken;

use crate::bot::send::send_bounded;
use crate::error::AppError;
use crate::modules::importer::attachments::{AttachmentUploader, UploadFuture, UploadedFile};
use crate::modules::importer::sources::SourceAttachment;

/// [`AttachmentUploader`] implementation over the Telers bot client.
pub struct TelersUploader {
    bot: Arc<Bot>,
}

impl TelersUploader {
    pub fn new(bot: Arc<Bot>) -> Self {
        Self { bot }
    }
}

impl AttachmentUploader for TelersUploader {
    fn upload<'a>(
        &'a self,
        chat_id: i64,
        meta: &'a SourceAttachment,
        bytes: &'a [u8],
        cancel: &'a CancellationToken,
    ) -> UploadFuture<'a> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AppError::conflict("upload cancelled"));
            }
            let file_name = meta
                .file_name
                .clone()
                .unwrap_or_else(|| format!("file.{}", extension_of(meta)));
            let input = InputFile::buffered_with_name(bytes.to_vec(), file_name);
            // Uploads go through the shared bounded policy: a 429 waits the
            // FULL retry_after (cancel drops the wait) instead of failing the
            // whole group, and transient network errors back off briefly.
            let message = if meta.kind == "photo" {
                let method = SendPhoto::new(input).chat_id(chat_id);
                tokio::select! {
                    () = cancel.cancelled() => return Err(AppError::conflict("upload cancelled")),
                    res = send_bounded(self.bot.as_ref(), method) => {
                        res.map_err(|err| AppError::Telegram(err.to_string()))?
                    }
                }
            } else {
                let method = SendDocument::new(input).chat_id(chat_id);
                tokio::select! {
                    () = cancel.cancelled() => return Err(AppError::conflict("upload cancelled")),
                    res = send_bounded(self.bot.as_ref(), method) => {
                        res.map_err(|err| AppError::Telegram(err.to_string()))?
                    }
                }
            };
            if cancel.is_cancelled() {
                return Err(AppError::conflict("upload cancelled"));
            }
            let (file_id, file_unique_id) = if meta.kind == "photo" {
                // Largest size is last, as Telegram sends them.
                let photo = message
                    .photo()
                    .and_then(|sizes| sizes.last())
                    .ok_or_else(|| AppError::Internal("sendPhoto returned no photo".into()))?;
                (photo.file_id.to_string(), photo.file_unique_id.to_string())
            } else {
                let document = message.document().ok_or_else(|| {
                    AppError::Internal("sendDocument returned no document".into())
                })?;
                (
                    document.file_id.to_string(),
                    document.file_unique_id.to_string(),
                )
            };
            Ok(UploadedFile {
                file_id,
                file_unique_id,
            })
        })
    }
}

/// A conservative file extension for unnamed uploads.
fn extension_of(meta: &SourceAttachment) -> &'static str {
    match meta.mime_type.as_deref() {
        Some("image/jpeg") => "jpg",
        Some("image/png") => "png",
        Some("text/plain") => "txt",
        Some("text/markdown") => "md",
        Some("application/zip") => "zip",
        Some("application/pdf") => "pdf",
        _ => "bin",
    }
}
