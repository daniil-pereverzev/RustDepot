//! THE navigation system (single system, AGENTS.md §5.4):
//! edit-or-send message helpers, callback answering, file delivery and
//! telegram error mapping (stale messages, flood limits, emoji fallback).

use std::time::Duration;

use telers::Bot;
use telers::errors::{SessionErrorKind, TelegramErrorKind};
use telers::methods::{
    AnswerCallbackQuery, EditMessageCaption, EditMessageMedia, EditMessageText, SendDocument,
    SendMessage, SendPhoto,
};
use telers::types::{InlineKeyboardMarkup, InputFile, InputMedia, InputMediaPhoto, ReplyMarkup};

use crate::bot::app_state::AppState;

/// Where a view should be displayed.
#[derive(Debug, Clone, Copy)]
pub enum Target {
    /// Send a new message.
    New,
    /// Edit the text of an existing message.
    EditText(i64),
    /// The callback message is a photo message. A photo view swaps banner,
    /// caption and buttons in one message via editMessageMedia; a text view
    /// edits only the caption (photo stays).
    EditCaption(i64),
}

/// A renderable view: text + optional keyboard + optional photo.
pub struct View {
    pub text: String,
    pub markup: Option<InlineKeyboardMarkup>,
    pub photo: Option<String>,
}

impl View {
    pub fn text(text: String, markup: Option<InlineKeyboardMarkup>) -> Self {
        Self {
            text,
            markup,
            photo: None,
        }
    }

    pub fn photo(file_id: String, caption: String, markup: Option<InlineKeyboardMarkup>) -> Self {
        Self {
            text: caption,
            markup,
            photo: Some(file_id),
        }
    }
}

/// Extract the telegram error description, when present.
pub fn telegram_message(err: &SessionErrorKind) -> Option<&str> {
    match err {
        SessionErrorKind::Telegram(TelegramErrorKind::BadRequest { message })
        | SessionErrorKind::Telegram(TelegramErrorKind::NotFound { message })
        | SessionErrorKind::Telegram(TelegramErrorKind::Forbidden { message })
        | SessionErrorKind::Telegram(TelegramErrorKind::ConflictError { message })
        | SessionErrorKind::Telegram(TelegramErrorKind::ServerError { message }) => Some(message),
        _ => None,
    }
}

pub fn is_not_modified(err: &SessionErrorKind) -> bool {
    telegram_message(err)
        .map(|m| m.contains("message is not modified"))
        .unwrap_or(false)
}

/// The message can no longer be edited (deleted, too old, wrong type...).
pub fn is_edit_impossible(err: &SessionErrorKind) -> bool {
    telegram_message(err)
        .map(|m| {
            [
                "message to edit not found",
                "message can't be edited",
                "can't edit message",
                "there is no text in the message",
                "message not found",
                "MESSAGE_ID_INVALID",
                "message to edit not found",
            ]
            .iter()
            .any(|needle| m.contains(needle))
        })
        .unwrap_or(false)
}

/// Telegram rejected custom emoji (missing permissions / invalid ids).
pub fn is_emoji_error(err: &SessionErrorKind) -> bool {
    telegram_message(err)
        .map(|m| m.to_ascii_lowercase().contains("emoji"))
        .unwrap_or(false)
}

pub fn retry_after_secs(err: &SessionErrorKind) -> Option<i64> {
    match err {
        SessionErrorKind::Telegram(TelegramErrorKind::RetryAfter { retry_after, .. }) => {
            Some(*retry_after)
        }
        _ => None,
    }
}

/// Remove custom emoji ids from a keyboard (plain-button fallback).
pub fn strip_icons(markup: InlineKeyboardMarkup) -> InlineKeyboardMarkup {
    let rows: Vec<Vec<telers::types::InlineKeyboardButton>> = markup
        .inline_keyboard
        .iter()
        .map(|row| {
            row.iter()
                .map(|button| {
                    let mut b = button.clone();
                    b.icon_custom_emoji_id = None;
                    b
                })
                .collect()
        })
        .collect();
    InlineKeyboardMarkup::new(rows)
}

fn reply_markup(markup: &Option<InlineKeyboardMarkup>) -> Option<ReplyMarkup> {
    markup.clone().map(ReplyMarkup::InlineKeyboardMarkup)
}

async fn send_new(bot: &Bot, chat_id: i64, view: &View) -> Result<(), SessionErrorKind> {
    match &view.photo {
        Some(photo) => {
            bot.send(
                SendPhoto::new(InputFile::id(photo.clone()))
                    .chat_id(chat_id)
                    .caption(view.text.clone())
                    .parse_mode("HTML")
                    .reply_markup_option(reply_markup(&view.markup)),
            )
            .await?;
        }
        None => {
            bot.send(
                SendMessage::new(view.text.clone())
                    .chat_id(chat_id)
                    .parse_mode("HTML")
                    .reply_markup_option(reply_markup(&view.markup)),
            )
            .await?;
        }
    }
    Ok(())
}

async fn try_send(
    bot: &Bot,
    chat_id: i64,
    target: Target,
    view: &View,
) -> Result<(), SessionErrorKind> {
    match target {
        Target::New => send_new(bot, chat_id, view).await,
        Target::EditText(message_id) => {
            if view.photo.is_some() {
                // A text message cannot be edited into a media message;
                // deliver the banner screen as a new message instead.
                return send_new(bot, chat_id, view).await;
            }
            bot.send(
                EditMessageText::new()
                    .chat_id(chat_id)
                    .message_id(message_id)
                    .text(view.text.clone())
                    .parse_mode("HTML")
                    .reply_markup_option(view.markup.clone()),
            )
            .await?;
            Ok(())
        }
        Target::EditCaption(message_id) => {
            match &view.photo {
                // Photo message + photo view: swap banner, caption and
                // buttons in ONE message via editMessageMedia. This is what
                // makes category-to-category navigation (and "back")
                // single-message.
                Some(photo) => {
                    let media = InputMedia::Photo(
                        InputMediaPhoto::new(InputFile::id(photo.clone()))
                            .caption(view.text.clone())
                            .parse_mode("HTML"),
                    );
                    bot.send(
                        EditMessageMedia::new(media)
                            .chat_id(chat_id)
                            .message_id(message_id)
                            .reply_markup_option(view.markup.clone()),
                    )
                    .await?;
                }
                // Photo message + text view: keep the photo, replace the
                // caption and buttons (existing behavior).
                None => {
                    bot.send(
                        EditMessageCaption::new()
                            .chat_id(chat_id)
                            .message_id(message_id)
                            .caption(view.text.clone())
                            .parse_mode("HTML")
                            .reply_markup_option(view.markup.clone()),
                    )
                    .await?;
                }
            }
            Ok(())
        }
    }
}

/// Show a view, applying the navigation rules:
/// - "message is not modified" is success;
/// - custom-emoji rejections disable icons process-wide and retry once with
///   plain buttons;
/// - uneditable messages fall back to a new message;
/// - RetryAfter is respected with one bounded retry.
pub async fn show(
    app: &AppState,
    bot: &Bot,
    chat_id: i64,
    target: Target,
    view: View,
) -> Result<(), SessionErrorKind> {
    match try_send(bot, chat_id, target, &view).await {
        Ok(()) => Ok(()),
        Err(err) if is_not_modified(&err) => Ok(()),
        Err(err) if is_emoji_error(&err) && app.icons_enabled() => {
            app.disable_icons();
            let stripped = View {
                text: view.text,
                markup: view.markup.map(strip_icons),
                photo: view.photo,
            };
            match try_send(bot, chat_id, target, &stripped).await {
                Ok(()) => Ok(()),
                Err(e) if is_not_modified(&e) => Ok(()),
                Err(e) => Err(e),
            }
        }
        Err(err) if is_edit_impossible(&err) && !matches!(target, Target::New) => {
            send_new(bot, chat_id, &view).await
        }
        Err(err) => match retry_after_secs(&err) {
            Some(secs) => {
                tracing::warn!(secs, "telegram flood limit; waiting before retry");
                tokio::time::sleep(Duration::from_secs(secs.max(1) as u64 + 1)).await;
                try_send(bot, chat_id, target, &view).await
            }
            None => Err(err),
        },
    }
}

/// Answer a callback query. Failures are logged, never propagated: answering
/// must not break the underlying action.
pub async fn answer_query(bot: &Bot, query_id: &str, text: Option<String>) {
    let mut request = AnswerCallbackQuery::new(query_id);
    if let Some(text) = text {
        request = request.text(text);
    }
    if let Err(err) = bot.send(request).await {
        tracing::warn!(%err, "failed to answer callback query");
    }
}

/// Deliver a stored file by telegram `file_id`.
/// Photos are sent as photos; everything else as a document (telegram renders
/// any file kind correctly through sendDocument).
pub async fn send_file(
    bot: &Bot,
    chat_id: i64,
    kind: &str,
    file_id: &str,
    caption: Option<String>,
) -> Result<(), SessionErrorKind> {
    if kind == "photo" {
        let mut request = SendPhoto::new(InputFile::id(file_id)).chat_id(chat_id);
        if let Some(caption) = caption {
            request = request.caption(caption).parse_mode("HTML");
        }
        bot.send(request).await?;
    } else {
        let mut request = SendDocument::new(InputFile::id(file_id)).chat_id(chat_id);
        if let Some(caption) = caption {
            request = request.caption(caption).parse_mode("HTML");
        }
        bot.send(request).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use telers::types::InlineKeyboardButton;

    fn bad_request(message: &str) -> SessionErrorKind {
        SessionErrorKind::Telegram(TelegramErrorKind::BadRequest {
            message: message.into(),
        })
    }

    #[test]
    fn error_classification() {
        assert!(is_not_modified(&bad_request(
            "Bad Request: message is not modified"
        )));
        assert!(is_edit_impossible(&bad_request(
            "Bad Request: message to edit not found"
        )));
        assert!(is_edit_impossible(&bad_request(
            "Bad Request: message can't be edited"
        )));
        assert!(is_emoji_error(&bad_request(
            "Bad Request: can't use custom emoji"
        )));
        assert!(!is_not_modified(&bad_request("chat not found")));
        assert!(!is_edit_impossible(&bad_request("chat not found")));
    }

    #[test]
    fn retry_after_extracted() {
        let err = SessionErrorKind::Telegram(TelegramErrorKind::RetryAfter {
            url: "https://core.telegram.org/bots/faq",
            message: "Too Many Requests".into(),
            retry_after: 7,
        });
        assert_eq!(retry_after_secs(&err), Some(7));
        assert_eq!(retry_after_secs(&bad_request("x")), None);
    }

    #[test]
    fn strip_icons_removes_emoji_ids() {
        let button = InlineKeyboardButton::new("Cat")
            .callback_data("rd.cat.1.0")
            .icon_custom_emoji_id("8210864613852446709");
        let markup = InlineKeyboardMarkup::new(vec![vec![button]]);
        let stripped = strip_icons(markup);
        assert!(
            stripped.inline_keyboard[0][0]
                .icon_custom_emoji_id
                .is_none()
        );
        assert_eq!(
            stripped.inline_keyboard[0][0].callback_data.as_deref(),
            Some("rd.cat.1.0")
        );
    }
}
