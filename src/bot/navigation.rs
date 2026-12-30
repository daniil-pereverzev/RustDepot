//! edit-or-send message helpers, callback answering, file delivery and
//! telegram error mapping (stale messages, flood limits, emoji/rich fallback).

use std::time::Duration;

use telers::errors::{SessionErrorKind, TelegramErrorKind};
use telers::methods::{
    AnswerCallbackQuery, EditMessageMedia, EditMessageText, SendDocument, SendMessage, SendPhoto,
    SendRichMessage,
};
use telers::types::{
    InlineKeyboardMarkup, InputFile, InputMedia, InputMediaPhoto, InputRichMessage,
    LinkPreviewOptions, Message, ReplyMarkup, RichBlock,
};
use telers::{Bot, Either};

use crate::bot::app_state::AppState;
use crate::bot::branding::{BrandAsset, PhotoSource};
use crate::bot::keyboards::custom_button_label;
use crate::bot::rendering::localization::Footer;
use crate::bot::rendering::rich;
use crate::bot::send::send_bounded;
use crate::services;
use crate::services::emoji::DesignIcon;

/// Where a view should be displayed.
#[derive(Debug, Clone, Copy)]
pub enum Target {
    /// Send a new message.
    New,
    /// Edit the text of an existing classic text message.
    EditText(i64),
    /// Edit a rich message through `EditMessageText::rich_message`.
    EditRich(i64),
    /// The callback message is a classic photo message.
    EditCaption(i64),
}

/// A renderable view: text + optional keyboard + optional photo. `rich_enabled`
/// marks user-facing views that may use the rich payload adapter; classic
/// admin/dialog views keep the established representation.
#[derive(Clone)]
pub struct View {
    pub text: String,
    pub markup: Option<InlineKeyboardMarkup>,
    pub photo: Option<PhotoSource>,
    pub rich_enabled: bool,
    footer: Option<Box<Footer>>,
    footer_icon: Option<String>,
}

impl View {
    fn new(text: String, markup: Option<InlineKeyboardMarkup>) -> Self {
        Self {
            text,
            markup,
            photo: None,
            rich_enabled: false,
            footer: None,
            footer_icon: None,
        }
    }

    pub fn text(text: String, markup: Option<InlineKeyboardMarkup>) -> Self {
        Self::new(text, markup)
    }

    pub fn photo(file_id: String, caption: String, markup: Option<InlineKeyboardMarkup>) -> Self {
        let mut view = Self::new(caption, markup);
        view.photo = Some(PhotoSource::FileId(file_id));
        view
    }

    pub fn user_text(text: String, markup: Option<InlineKeyboardMarkup>) -> Self {
        let mut view = Self::new(text, markup);
        view.rich_enabled = true;
        view
    }

    pub fn user_photo(
        file_id: String,
        caption: String,
        markup: Option<InlineKeyboardMarkup>,
    ) -> Self {
        let mut view = Self::user_text(caption, markup);
        view.photo = Some(PhotoSource::FileId(file_id));
        view
    }

    pub fn user_asset(
        asset: &'static BrandAsset,
        caption: String,
        markup: Option<InlineKeyboardMarkup>,
    ) -> Self {
        let mut view = Self::user_text(caption, markup);
        view.photo = Some(PhotoSource::Bundled(asset));
        view
    }

    pub fn with_footer(mut self, footer: Option<Footer>) -> Self {
        self.footer = footer.map(Box::new);
        self
    }
}

#[derive(Debug)]
struct AttemptError {
    source: SessionErrorKind,
    rich_attempt: bool,
}

impl AttemptError {
    fn classic(source: SessionErrorKind) -> Self {
        Self {
            source,
            rich_attempt: false,
        }
    }

    fn rich(source: SessionErrorKind) -> Self {
        Self {
            source,
            rich_attempt: true,
        }
    }
}

// Only the photo id crosses navigation await points. Keeping the full Telegram
// `Message` enum in this future needlessly enlarges every handler future.
type AttemptResult = Result<Option<String>, AttemptError>;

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

/// Telegram rejected a stored file reference. Bundled assets can recover by
/// evicting the cached id and uploading the embedded bytes again.
pub fn is_file_reference_error(err: &SessionErrorKind) -> bool {
    telegram_message(err)
        .map(|message| {
            let message = message.to_ascii_lowercase();
            [
                "wrong file identifier",
                "wrong file id",
                "invalid file id",
                "invalid fileidentifier",
            ]
            .iter()
            .any(|needle| message.contains(needle))
        })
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

/// Remove custom emoji ids from a classic keyboard (plain-button fallback).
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

/// Re-apply the process-wide icon fallback immediately before every attempt.
/// This closes races with another request disabling icons during an await.
fn apply_icon_fallback(app: &AppState, view: &mut View) {
    if !app.icons_enabled() {
        view.markup = view.markup.take().map(strip_icons);
        view.footer_icon = None;
    } else if view.footer.is_some() {
        let icons = app
            .design_icons
            .read()
            .unwrap_or_else(|err| err.into_inner());
        view.footer_icon = DesignIcon::Sponsor.id(&icons).map(str::to_owned);
    }
}

fn markup_has_icons(markup: &Option<InlineKeyboardMarkup>) -> bool {
    markup.as_ref().is_some_and(|markup| {
        markup
            .inline_keyboard
            .iter()
            .flatten()
            .any(|button| button.icon_custom_emoji_id.is_some())
    })
}

fn reply_markup(markup: &Option<InlineKeyboardMarkup>) -> Option<ReplyMarkup> {
    classic_markup(markup).map(ReplyMarkup::InlineKeyboardMarkup)
}

fn footer_link_preview(view: &View) -> Option<LinkPreviewOptions> {
    view.footer
        .as_ref()
        .map(|_| LinkPreviewOptions::new().is_disabled(true))
}

fn classic_markup(markup: &Option<InlineKeyboardMarkup>) -> Option<InlineKeyboardMarkup> {
    let mut markup = markup.clone()?;
    for button in markup.inline_keyboard.iter_mut().flatten() {
        if button.icon_custom_emoji_id.is_some() {
            button.text = custom_button_label(&button.text).1.into();
        }
    }
    Some(markup)
}

const CLASSIC_TEXT_LIMIT: usize = 4_096;
const CLASSIC_CAPTION_LIMIT: usize = 1_024;

fn text_too_long(limit: usize) -> SessionErrorKind {
    SessionErrorKind::Telegram(TelegramErrorKind::BadRequest {
        message: format!("rendered content exceeds Telegram's {limit} UTF-16 code-unit limit")
            .into(),
    })
}

/// Build classic HTML and reject over-limit content before sending it.
/// Counting the raw HTML is conservative: tags/entities only make the parsed
/// Telegram text shorter. UTF-16 units also count emoji conservatively.
fn classic_text(view: &View, limit: usize) -> Result<String, SessionErrorKind> {
    let text = match &view.footer {
        Some(footer) if view.text.is_empty() => footer.html(view.footer_icon.as_deref()),
        Some(footer) => format!(
            "{}\n\n{}",
            view.text,
            footer.html(view.footer_icon.as_deref())
        ),
        _ => view.text.clone(),
    };
    if text.encode_utf16().count() > limit {
        Err(text_too_long(limit))
    } else {
        Ok(text)
    }
}

fn either_photo_file_id(value: Either<Message, bool>) -> Option<String> {
    match value {
        Either::Left(message) => message_photo_file_id(&message),
        Either::Right(_) => None,
    }
}

fn bundled_asset(view: &View) -> Option<&'static BrandAsset> {
    match &view.photo {
        Some(PhotoSource::Bundled(asset)) => Some(*asset),
        _ => None,
    }
}

fn asset_cache_key(app: &AppState, asset: &BrandAsset) -> String {
    asset.cache_key_for(app.config.bot_id())
}

/// Replace a bundled photo with its bot-scoped cached Telegram file id when
/// available. The caller retains the original view for stale-id embedded retry.
async fn prepare_view(app: &AppState, view: &View) -> View {
    let mut prepared = view.clone();
    let Some(asset) = bundled_asset(&prepared) else {
        return prepared;
    };
    match services::assets::cached_file_id(&app.pool, &asset_cache_key(app, asset)).await {
        Ok(Some(file_id)) => prepared.photo = Some(PhotoSource::FileId(file_id)),
        Ok(None) => {}
        Err(err) => tracing::warn!(%err, asset = asset.key, "failed to read asset file_id cache"),
    }
    prepared
}

fn message_photo_file_id(message: &Message) -> Option<String> {
    match message {
        Message::Photo(message) => message
            .photo
            .iter()
            .max_by_key(|photo| photo.width.saturating_mul(photo.height))
            .map(|photo| photo.file_id.to_string()),
        Message::RichMessage(message) => {
            message
                .rich_message
                .blocks
                .iter()
                .find_map(|block| match block {
                    RichBlock::Photo(photo) => photo
                        .photo
                        .iter()
                        .max_by_key(|size| size.width.saturating_mul(size.height))
                        .map(|size| size.file_id.to_string()),
                    _ => None,
                })
        }
        _ => None,
    }
}

async fn cache_response(app: &AppState, view: &View, file_id: Option<String>) {
    let Some(asset) = bundled_asset(view) else {
        return;
    };
    let Some(file_id) = file_id else {
        tracing::warn!(
            asset = asset.key,
            "telegram response contained no photo file_id"
        );
        return;
    };
    if let Err(err) =
        services::assets::store_file_id(&app.pool, &asset_cache_key(app, asset), &file_id).await
    {
        tracing::warn!(%err, asset = asset.key, "failed to cache asset file_id");
    }
}

async fn build_rich_message(app: &AppState, view: &View) -> Option<InputRichMessage> {
    if !view.rich_enabled || !app.rich_messages_enabled() {
        return None;
    }
    let settings = match services::settings::view(&app.pool).await {
        Ok(settings) => settings,
        Err(err) => {
            tracing::warn!(%err, "failed to load rich-message settings; using classic view");
            return None;
        }
    };
    if !settings.rich_menu_enabled {
        return None;
    }
    rich::build_message(
        &view.text,
        view.markup.as_ref(),
        view.photo.as_ref(),
        view.footer
            .as_deref()
            .map(|footer| (footer, view.footer_icon.as_deref())),
        app.icons_enabled(),
    )
}

async fn send_classic_new(bot: &Bot, chat_id: i64, view: &View) -> AttemptResult {
    match &view.photo {
        Some(photo) => {
            let caption =
                classic_text(view, CLASSIC_CAPTION_LIMIT).map_err(AttemptError::classic)?;
            let message = bot
                .send(
                    SendPhoto::new(photo.input_file())
                        .chat_id(chat_id)
                        .caption(caption)
                        .parse_mode("HTML")
                        .reply_markup_option(reply_markup(&view.markup)),
                )
                .await
                .map_err(AttemptError::classic)?;
            Ok(message_photo_file_id(&message))
        }
        None => {
            let text = classic_text(view, CLASSIC_TEXT_LIMIT).map_err(AttemptError::classic)?;
            bot.send(
                SendMessage::new(text)
                    .chat_id(chat_id)
                    .parse_mode("HTML")
                    .link_preview_options_option(footer_link_preview(view))
                    .reply_markup_option(reply_markup(&view.markup)),
            )
            .await
            .map_err(AttemptError::classic)?;
            Ok(None)
        }
    }
}

async fn send_rich_new(bot: &Bot, chat_id: i64, rich_message: InputRichMessage) -> AttemptResult {
    let message = bot
        .send(SendRichMessage::new(rich_message).chat_id(chat_id))
        .await
        .map_err(AttemptError::rich)?;
    Ok(message_photo_file_id(&message))
}

async fn send_new(
    bot: &Bot,
    chat_id: i64,
    view: &View,
    rich_message: Option<InputRichMessage>,
) -> AttemptResult {
    match rich_message {
        Some(rich_message) => send_rich_new(bot, chat_id, rich_message).await,
        None => send_classic_new(bot, chat_id, view).await,
    }
}

fn edit_payload_hash(kind: &str, content: &str, markup: &Option<InlineKeyboardMarkup>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    kind.hash(&mut hasher);
    content.hash(&mut hasher);
    if let Some(markup) = markup {
        serde_json::to_string(markup)
            .unwrap_or_default()
            .hash(&mut hasher);
    }
    hasher.finish()
}

async fn try_send(
    app: &AppState,
    bot: &Bot,
    chat_id: i64,
    target: Target,
    allow_rich: bool,
    view: &View,
) -> AttemptResult {
    let rich_message = if allow_rich {
        build_rich_message(app, view).await
    } else {
        None
    };
    match target {
        Target::New => send_new(bot, chat_id, view, rich_message).await,
        Target::EditRich(message_id) => match rich_message {
            Some(rich_message) => {
                let hash = edit_payload_hash(
                    "rich",
                    &serde_json::to_string(&rich_message).unwrap_or_default(),
                    &None,
                );
                if app.last_edit_hash(chat_id, message_id) == Some(hash) {
                    return Ok(None);
                }
                let response = bot
                    .send(
                        EditMessageText::new()
                            .chat_id(chat_id)
                            .message_id(message_id)
                            .rich_message(rich_message),
                    )
                    .await
                    .map_err(AttemptError::rich)?;
                app.store_edit_hash(chat_id, message_id, hash);
                Ok(either_photo_file_id(response))
            }
            // Rich -> classic conversion is not documented; make the mode
            // transition explicit with one new classic message.
            None => send_classic_new(bot, chat_id, view).await,
        },
        Target::EditText(message_id) => match rich_message {
            // Classic text/photo -> rich conversion is likewise explicit.
            Some(rich_message) => send_rich_new(bot, chat_id, rich_message).await,
            None if view.photo.is_some() => send_classic_new(bot, chat_id, view).await,
            None => {
                let text = classic_text(view, CLASSIC_TEXT_LIMIT).map_err(AttemptError::classic)?;
                let markup = classic_markup(&view.markup);
                let hash = edit_payload_hash("text", &text, &markup);
                if app.last_edit_hash(chat_id, message_id) == Some(hash) {
                    return Ok(None);
                }
                let response = bot
                    .send(
                        EditMessageText::new()
                            .chat_id(chat_id)
                            .message_id(message_id)
                            .text(text)
                            .parse_mode("HTML")
                            .link_preview_options_option(footer_link_preview(view))
                            .reply_markup_option(markup),
                    )
                    .await
                    .map_err(AttemptError::classic)?;
                app.store_edit_hash(chat_id, message_id, hash);
                Ok(either_photo_file_id(response))
            }
        },
        Target::EditCaption(message_id) => match rich_message {
            Some(rich_message) => send_rich_new(bot, chat_id, rich_message).await,
            None => match &view.photo {
                Some(photo) => {
                    let caption =
                        classic_text(view, CLASSIC_CAPTION_LIMIT).map_err(AttemptError::classic)?;
                    let media = InputMedia::Photo(
                        InputMediaPhoto::new(photo.input_file())
                            .caption(caption)
                            .parse_mode("HTML"),
                    );
                    let response = bot
                        .send(
                            EditMessageMedia::new(media)
                                .chat_id(chat_id)
                                .message_id(message_id)
                                .reply_markup_option(classic_markup(&view.markup)),
                        )
                        .await
                        .map_err(AttemptError::classic)?;
                    Ok(either_photo_file_id(response))
                }
                // Telegram cannot remove existing media through
                // editMessageCaption. Send one text message instead of leaving
                // a stale category banner attached to a text-only destination.
                None => send_classic_new(bot, chat_id, view).await,
            },
        },
    }
}

/// Show a view, applying the navigation rules:
/// - "message is not modified" is success;
/// - custom-emoji rejections disable icons and retry once without them;
/// - a rejected rich request disables rich mode for this process and retries
///   through the classic representation;
/// - rich/classic message-type transitions explicitly send one new message;
/// - uneditable messages fall back to a new message;
/// - a stale cached file id is evicted and retried once with embedded bytes;
/// - RetryAfter is respected with one bounded retry, without holding the
///   per-asset upload lock during backoff.
pub async fn show(
    app: &AppState,
    bot: &Bot,
    chat_id: i64,
    target: Target,
    view: View,
) -> Result<(), SessionErrorKind> {
    let source_view = view;
    let asset = bundled_asset(&source_view);
    let upload_lock = asset.map(|asset| app.asset_upload_lock(asset.key));
    // Serialize only the same asset. The original view is retained so a stale
    // cached id never destroys the ability to upload the embedded bytes.
    let mut upload_guard = match &upload_lock {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    let mut view = prepare_view(app, &source_view).await;
    let mut target = target;
    let mut allow_rich = view.rich_enabled && app.rich_messages_enabled();
    let mut flood_retried = false;
    let mut file_id_retried = false;
    loop {
        apply_icon_fallback(app, &mut view);
        match try_send(app, bot, chat_id, target, allow_rich, &view).await {
            Ok(file_id) => {
                cache_response(app, &view, file_id).await;
                return Ok(());
            }
            Err(err) if is_not_modified(&err.source) => return Ok(()),
            Err(err)
                if is_file_reference_error(&err.source)
                    && asset.is_some()
                    && !file_id_retried
                    && matches!(&view.photo, Some(PhotoSource::FileId(_))) =>
            {
                let asset = asset.expect("checked above");
                let key = asset_cache_key(app, asset);
                if let Err(evict_err) = services::assets::evict_file_id(&app.pool, &key).await {
                    tracing::warn!(%evict_err, asset = asset.key, "failed to evict stale file_id");
                }
                view = source_view.clone();
                file_id_retried = true;
            }
            Err(err)
                if is_emoji_error(&err.source)
                    && (view.footer_icon.is_some() || markup_has_icons(&view.markup)) =>
            {
                // Another request may already have disabled the global flag
                // while this request was in flight. The presence of icon ids in
                // this payload, not that flag, determines whether a plain retry
                // is still needed and bounds the retry to one stripped payload.
                app.disable_icons();
                apply_icon_fallback(app, &mut view);
            }
            Err(err) if is_edit_impossible(&err.source) && !matches!(target, Target::New) => {
                target = Target::New;
            }
            Err(err) if retry_after_secs(&err.source).is_some() => {
                if flood_retried {
                    return Err(err.source);
                }
                flood_retried = true;
                let secs = retry_after_secs(&err.source).unwrap_or(1);
                tracing::warn!(secs, "telegram flood limit; waiting before retry");
                drop(upload_guard.take());
                tokio::time::sleep(Duration::from_secs(secs.max(1) as u64 + 1)).await;
                if let Some(lock) = &upload_lock {
                    upload_guard = Some(lock.lock().await);
                }
                // Another same-asset request may have populated the cache while
                // this one was sleeping, so resolve the photo source again.
                view = prepare_view(app, &source_view).await;
            }
            Err(err) if err.rich_attempt && allow_rich => {
                tracing::warn!(error = %err.source, "rich request failed; using classic fallback");
                app.disable_rich_messages();
                allow_rich = false;
            }
            Err(err) => return Err(err.source),
        }
    }
}

/// Answer a callback query. Failures are logged, never propagated: answering
/// must not break the underlying action. This stays fail-fast on purpose:
/// the answer is best-effort and time-boxed by Telegram, so waiting out a
/// flood window here would only delay the actual action — not retrying at
/// all never violates RetryAfter either.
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
/// any file kind correctly through sendDocument). Rate limits and transient
/// network errors are retried through the shared bounded policy.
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
        send_bounded(bot, request).await?;
    } else {
        let mut request = SendDocument::new(InputFile::id(file_id)).chat_id(chat_id);
        if let Some(caption) = caption {
            request = request.caption(caption).parse_mode("HTML");
        }
        send_bounded(bot, request).await?;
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
        assert!(is_file_reference_error(&bad_request(
            "Bad Request: wrong file identifier/HTTP URL specified"
        )));
        assert!(!is_file_reference_error(&bad_request("chat not found")));
    }

    #[test]
    fn classic_length_limits_are_checked_before_sending() {
        let caption = View::text("x".repeat(CLASSIC_CAPTION_LIMIT), None);
        assert!(classic_text(&caption, CLASSIC_CAPTION_LIMIT).is_ok());
        let too_long_caption = View::text("x".repeat(CLASSIC_CAPTION_LIMIT + 1), None);
        assert!(classic_text(&too_long_caption, CLASSIC_CAPTION_LIMIT).is_err());

        let text = View::text("x".repeat(CLASSIC_TEXT_LIMIT), None);
        assert!(classic_text(&text, CLASSIC_TEXT_LIMIT).is_ok());
        let too_long_text = View::text("x".repeat(CLASSIC_TEXT_LIMIT + 1), None);
        assert!(classic_text(&too_long_text, CLASSIC_TEXT_LIMIT).is_err());

        // Telegram counts UTF-16 units conservatively here: one crab emoji is
        // two units, not one Rust `char`.
        let emoji = View::text("🦀".repeat(CLASSIC_CAPTION_LIMIT / 2), None);
        assert!(classic_text(&emoji, CLASSIC_CAPTION_LIMIT).is_ok());
        let too_many_emoji = View::text("🦀".repeat(CLASSIC_CAPTION_LIMIT / 2 + 1), None);
        assert!(classic_text(&too_many_emoji, CLASSIC_CAPTION_LIMIT).is_err());

        let locales = crate::localization::Locales::load_embedded().unwrap();
        let footer = crate::bot::rendering::Renderer::new(&locales, "en").footer_view();
        let with_footer = View::text("x".repeat(1_000), None).with_footer(footer);
        assert!(
            classic_text(&with_footer, CLASSIC_CAPTION_LIMIT).is_err(),
            "the footer counts toward the caption limit"
        );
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
