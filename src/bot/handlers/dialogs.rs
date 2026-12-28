//! Free-input routing: text, documents and photos are dispatched according to
//! the sender's persistent dialog state. /cancel and /done commands.

use telers::errors::HandlerError;
use telers::prelude::*;
use telers::types::{MessageDocument, MessagePhoto, MessageText};

use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::navigation::{self, Target, View};
use crate::bot::states::{
    CategoryBannerData, CategoryEditData, CategoryNewData, CategoryTextField, DialogState,
    EmojiLabelData, IdData, LocalizationEditData, MaterialEditData, MaterialNewData, MaterialStep,
    MaterialTextField, ReplaceFileData, SearchData, SettingEditData,
};
use crate::domain::settings::keys as setting_keys;
use crate::error::{AppError, Result};
use crate::services::materials::DraftFile;
use crate::services::{self};

use super::admin;
use super::tg;
use super::user;

fn stale() -> AppError {
    AppError::Validation("stale dialog".to_string())
}

/// Extract the custom emoji id from a message's entities. Admins assign an
/// icon by sending the custom emoji itself into the chat; Telegram guarantees
/// the id is genuine, so it can be applied directly.
fn sent_custom_emoji_id(message: &MessageText) -> Option<String> {
    message
        .entities
        .as_deref()?
        .iter()
        .find_map(|e| e.custom_emoji_id().map(str::to_string))
}

/// Re-check the caller's role against the persisted dialog state on EVERY
/// free-input message (AGENTS.md §5.5). Dialog rows survive restarts and role
/// changes by design, so a persisted admin dialog must not outlive the
/// admin's privileges: a demoted admin's open dialog is denied and cleared.
/// Search states stay reachable for ordinary users. Returns false when
/// access is denied (the user has been notified).
async fn authorize_dialog(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    state: DialogState,
) -> bool {
    let allowed = match state {
        DialogState::SearchQuery | DialogState::SearchResults => true,
        DialogState::AdminAdd => ctx.user.role.is_owner(),
        // Importer dialogs manage the dedicated Telegram session and external
        // providers: owner-only, like the callback actions themselves.
        DialogState::ImporterChatSearch
        | DialogState::ImporterScheduleInterval
        | DialogState::ImporterScheduleDaily
        | DialogState::ImporterAiModel
        | DialogState::ImporterAiBudget
        | DialogState::ImporterAiRequests
        | DialogState::ImporterAliases
        | DialogState::ImporterStorageChat => ctx.user.role.is_owner(),
        _ => ctx.user.role.can_manage_content(),
    };
    if allowed {
        return true;
    }
    services::audit::log_lossy(
        &app.pool,
        ctx.user.id,
        "admin.access_denied",
        &format!("dialog:{state:?}"),
        "denied",
        "",
    )
    .await;
    if let Err(err) = services::dialogs::clear(&app.pool, ctx.user.id).await {
        tracing::warn!(%err, "failed to clear denied dialog");
    }
    let key = if matches!(
        state,
        DialogState::AdminAdd
            | DialogState::ImporterChatSearch
            | DialogState::ImporterScheduleInterval
            | DialogState::ImporterScheduleDaily
            | DialogState::ImporterAiModel
            | DialogState::ImporterAiBudget
            | DialogState::ImporterAiRequests
            | DialogState::ImporterAliases
            | DialogState::ImporterStorageChat
    ) {
        "err.owner_only"
    } else {
        "err.not_admin"
    };
    let text = ctx.renderer().t(key);
    if let Err(err) = navigation::show(app, bot, chat_id, Target::New, View::text(text, None)).await
    {
        tracing::warn!(%err, "failed to notify dialog denial");
    }
    false
}

/// /cancel: leave the current dialog (if any).
pub async fn cancel_command(
    bot: Bot,
    message: MessageText,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let Some(tg_user) = message.from.as_deref() else {
        return Ok(());
    };
    if !app.limiter.allow(tg_user.id) {
        return Ok(());
    }
    let Some(ctx) = Ctx::new(&app, tg_user).await.map_err(HandlerError::new)? else {
        return Ok(());
    };
    let chat_id = message.chat.id();
    let had_dialog = services::dialogs::get(&app.pool, ctx.user.id)
        .await
        .map(|d| d.is_some())
        .unwrap_or(false);
    if had_dialog {
        if let Err(err) = services::dialogs::clear(&app.pool, ctx.user.id).await {
            tracing::warn!(%err, "failed to clear dialog");
        }
        let text = ctx.renderer().t("dialog.cancelled");
        let _ = navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
    }
    if let Err(err) = user::show_main_menu(&app, &bot, &ctx, chat_id, Target::New, 0).await {
        tracing::warn!(%err, "failed to show main menu after cancel");
    }
    Ok(())
}

/// /done: finish the file-collection step of the material wizard.
pub async fn done_command(
    bot: Bot,
    message: MessageText,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let Some(tg_user) = message.from.as_deref() else {
        return Ok(());
    };
    if !app.limiter.allow(tg_user.id) {
        return Ok(());
    }
    let Some(ctx) = Ctx::new(&app, tg_user).await.map_err(HandlerError::new)? else {
        return Ok(());
    };
    let chat_id = message.chat.id();
    if let Err(err) = done_impl(&app, &bot, &ctx, chat_id).await {
        tracing::warn!(%err, "done command failed");
    }
    Ok(())
}

async fn done_impl(app: &AppState, bot: &Bot, ctx: &Ctx, chat_id: i64) -> Result<()> {
    let record = services::dialogs::get(&app.pool, ctx.user.id).await?;
    let Some(record) = record else {
        return Ok(());
    };
    if DialogState::parse(&record.state) != Some(DialogState::MaterialNew) {
        return Ok(());
    }
    // Role re-check: the wizard is an admin dialog.
    if !authorize_dialog(app, bot, ctx, chat_id, DialogState::MaterialNew).await {
        return Ok(());
    }
    let mut data: MaterialNewData = services::dialogs::parse_data(&record)?;
    if data.step != MaterialStep::Files {
        return Ok(());
    }
    if data.draft.files.is_empty() {
        return admin::show_wizard_step(
            app,
            bot,
            ctx,
            chat_id,
            Target::New,
            &data,
            Some(ctx.renderer().t("dialog.material.need_file")),
        )
        .await;
    }
    data.step = MaterialStep::Title;
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::MaterialNew.as_str(),
        &data,
    )
    .await?;
    admin::show_wizard_step(app, bot, ctx, chat_id, Target::New, &data, None).await
}

/// Route an incoming text message by dialog state.
pub async fn on_text(
    bot: Bot,
    message: MessageText,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let Some(tg_user) = message.from.as_deref() else {
        return Ok(());
    };
    // Rate limiting applies to dialog input as well as callbacks (AGENTS.md §7).
    if !app.limiter.allow(tg_user.id) {
        return Ok(()); // silently drop floods; the user can retry shortly
    }
    let Some(ctx) = Ctx::new(&app, tg_user).await.map_err(HandlerError::new)? else {
        return Ok(());
    };
    let chat_id = message.chat.id();
    let text = message.text.trim().to_string();

    let record = match services::dialogs::get(&app.pool, ctx.user.id).await {
        Ok(record) => record,
        Err(err) => {
            tracing::warn!(%err, "failed to load dialog");
            return Ok(());
        }
    };
    let Some(record) = record else {
        // No active dialog: show the main menu as a helpful default.
        if let Err(err) = user::show_main_menu(&app, &bot, &ctx, chat_id, Target::New, 0).await {
            tracing::warn!(%err, "failed to show main menu");
        }
        return Ok(());
    };
    let Some(state) = DialogState::parse(&record.state) else {
        // Corrupt state: clear it and start over.
        let _ = services::dialogs::clear(&app.pool, ctx.user.id).await;
        return Ok(());
    };

    // Role re-check on every input: a persisted dialog must not outlive privileges.
    if !authorize_dialog(&app, &bot, &ctx, chat_id, state).await {
        return Ok(());
    }

    // Icon picker: a message containing a custom emoji assigns that icon
    // directly, without walking the registry grid.
    if state == DialogState::IconPick
        && let Some(emoji_id) = sent_custom_emoji_id(&message)
    {
        // Telegram authenticates entity ids, so a sent emoji is genuine even
        // when its pack was never imported: register it, then assign.
        if let Err(err) = services::emoji::register_sent(&app.pool, ctx.user.id, &emoji_id).await {
            tracing::warn!(%err, "failed to register sent emoji");
        }
        if let Err(err) =
            admin::apply_icon_id(&app, &bot, &ctx, chat_id, Target::New, Some(emoji_id)).await
        {
            tracing::warn!(%err, "emoji entity assignment failed");
            let text = ctx.renderer().error_text(&err);
            let _ =
                navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
        }
        return Ok(());
    }

    if let Err(err) = handle_text(&app, &bot, &ctx, chat_id, state, &record.data, &text).await {
        tracing::warn!(%err, ?state, "text dialog handling failed");
        let renderer = ctx.renderer();
        let text = renderer.error_text(&err);
        let _ = navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
    }
    Ok(())
}

async fn handle_text(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    state: DialogState,
    data_json: &str,
    text: &str,
) -> Result<()> {
    let actor = ctx.user.id;
    match state {
        DialogState::SearchQuery => {
            let query = text.trim();
            if query.is_empty() {
                return Ok(());
            }
            let data = SearchData {
                query: query.to_string(),
            };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::SearchResults.as_str(),
                &data,
            )
            .await?;
            user::show_search_results(app, bot, ctx, chat_id, Target::New, query, 0).await
        }
        DialogState::MaterialNew => {
            let record = services::dialogs::get(&app.pool, actor)
                .await?
                .ok_or_else(stale)?;
            let mut data: MaterialNewData = services::dialogs::parse_data(&record)?;
            match data.step {
                MaterialStep::Title => {
                    validate_len(text, 1, 200, "err.title_invalid", ctx)?;
                    data.draft.title = Some(text.trim().to_string());
                    data.step = MaterialStep::Description;
                }
                MaterialStep::Description => {
                    validate_len(text, 1, 4000, "err.description_invalid", ctx)?;
                    data.draft.description = Some(text.trim().to_string());
                    data.step = MaterialStep::Version;
                }
                MaterialStep::Version => {
                    let trimmed = text.trim();
                    data.draft.version = if trimmed.is_empty() || trimmed == "-" {
                        None
                    } else {
                        validate_len(trimmed, 1, 60, "err.validation", ctx)?;
                        Some(trimmed.to_string())
                    };
                    data.step = MaterialStep::Status;
                }
                MaterialStep::Tags => {
                    data.draft.tags = parse_tags(text);
                    data.step = MaterialStep::Preview;
                }
                _ => {
                    // Text not expected on this step.
                    return show_use_buttons(app, bot, ctx, chat_id).await;
                }
            }
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialNew.as_str(),
                &data,
            )
            .await?;
            admin::show_wizard_step(app, bot, ctx, chat_id, Target::New, &data, None).await
        }
        DialogState::MaterialEditText => {
            let data: MaterialEditData = parse_data(data_json)?;
            let full = services::materials::get_full(&app.pool, data.material_id).await?;
            let m = &full.material;
            match data.field {
                MaterialTextField::Title => {
                    validate_len(text, 1, 200, "err.title_invalid", ctx)?;
                    services::materials::update_content(
                        &app.pool,
                        actor,
                        data.material_id,
                        text.trim(),
                        &m.description,
                        m.version.as_deref(),
                        m.status_id,
                    )
                    .await?;
                }
                MaterialTextField::Description => {
                    validate_len(text, 1, 4000, "err.description_invalid", ctx)?;
                    services::materials::update_content(
                        &app.pool,
                        actor,
                        data.material_id,
                        &m.title,
                        text.trim(),
                        m.version.as_deref(),
                        m.status_id,
                    )
                    .await?;
                }
                MaterialTextField::Version => {
                    let trimmed = text.trim();
                    let version = if trimmed.is_empty() || trimmed == "-" {
                        None
                    } else {
                        Some(trimmed)
                    };
                    services::materials::update_content(
                        &app.pool,
                        actor,
                        data.material_id,
                        &m.title,
                        &m.description,
                        version,
                        m.status_id,
                    )
                    .await?;
                }
                MaterialTextField::Tags => {
                    services::materials::set_tags(
                        &app.pool,
                        actor,
                        data.material_id,
                        &parse_tags(text),
                    )
                    .await?;
                }
            }
            services::dialogs::clear(&app.pool, actor).await?;
            admin::show_admin_material(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                data.material_id,
                Some(ctx.renderer().t("dialog.saved")),
            )
            .await
        }
        DialogState::CategoryNew => {
            let data: CategoryNewData = parse_data(data_json)?;
            let category =
                services::categories::create(&app.pool, actor, data.parent_id, text, "").await?;
            services::dialogs::clear(&app.pool, actor).await?;
            admin::show_admin_category(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                category.id,
                Some(ctx.renderer().t("dialog.saved")),
            )
            .await
        }
        DialogState::CategoryEditText => {
            let data: CategoryEditData = parse_data(data_json)?;
            match data.field {
                CategoryTextField::Name => {
                    services::categories::rename(&app.pool, actor, data.category_id, text).await?;
                }
                CategoryTextField::Description => {
                    let description = if text.trim() == "-" { "" } else { text };
                    services::categories::set_description(
                        &app.pool,
                        actor,
                        data.category_id,
                        description,
                    )
                    .await?;
                }
            }
            services::dialogs::clear(&app.pool, actor).await?;
            admin::show_admin_category(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                data.category_id,
                Some(ctx.renderer().t("dialog.saved")),
            )
            .await
        }
        DialogState::StatusNew => {
            services::statuses::create(&app.pool, actor, text).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            show_statuses(app, bot, ctx, chat_id).await
        }
        DialogState::StatusRename => {
            let data: IdData = parse_data(data_json)?;
            let mut conn = app.pool.acquire().await?;
            let status =
                crate::database::repositories::statuses::StatusRepo::require(&mut conn, data.id)
                    .await?;
            drop(conn);
            services::statuses::update(&app.pool, actor, data.id, text, status.position).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            admin::show_admin_status(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                data.id,
                Some(ctx.renderer().t("dialog.saved")),
            )
            .await
        }
        DialogState::EmojiImport => {
            let set_name = text.trim();
            services::dialogs::clear(&app.pool, actor).await?;
            import_sticker_set(app, bot, ctx, chat_id, set_name).await
        }
        DialogState::EmojiLabel => {
            let data: EmojiLabelData = parse_data(data_json)?;
            let list = services::emoji::list(&app.pool).await?;
            let emoji = list.get(data.index).ok_or_else(stale)?;
            services::emoji::set_label(&app.pool, actor, &emoji.custom_emoji_id, text).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let mut text = r.emoji_item_view(emoji);
            text = format!("{}\n\n{text}", r.t("dialog.saved"));
            navigation::show(
                app,
                bot,
                chat_id,
                Target::New,
                View::text(text, Some(kb.admin_emoji_item(data.index))),
            )
            .await
            .map_err(tg)
        }
        DialogState::AdminAdd => {
            let target_id: i64 = text
                .trim()
                .parse()
                .map_err(|_| AppError::validation("invalid user id"))?;
            if target_id <= 0 {
                return Err(AppError::validation("invalid user id"));
            }
            services::admins::add_admin(&app.pool, actor, target_id).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            let r = ctx.renderer();
            let notice = r.tf("dialog.admin_added", &[("id", &target_id.to_string())]);
            show_admins_with_notice(app, bot, ctx, chat_id, notice).await
        }
        DialogState::SettingEdit => {
            let data: SettingEditData = parse_data(data_json)?;
            services::settings::set(&app.pool, &data.key, text.trim()).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            services::audit::log_lossy(&app.pool, actor, "settings.update", &data.key, "ok", "")
                .await;
            admin::show_settings(app, bot, ctx, chat_id, Target::New).await
        }
        DialogState::LocalizationEdit => {
            let data: LocalizationEditData = parse_data(data_json)?;
            admin::localization::handle_text(app, bot, ctx, chat_id, data, text).await
        }
        #[cfg(feature = "importer")]
        DialogState::ImporterChatSearch
        | DialogState::ImporterScheduleInterval
        | DialogState::ImporterScheduleDaily
        | DialogState::ImporterAiModel
        | DialogState::ImporterAiBudget
        | DialogState::ImporterAiRequests
        | DialogState::ImporterAliases
        | DialogState::ImporterStorageChat => {
            admin::importer::handle_text(app, bot, ctx, chat_id, state, data_json, text).await
        }
        // States that do not accept free text.
        _ => show_use_buttons(app, bot, ctx, chat_id).await,
    }
}

fn parse_data<T: serde::de::DeserializeOwned>(json: &str) -> Result<T> {
    serde_json::from_str(json).map_err(|e| AppError::Dialog(format!("corrupt dialog data: {e}")))
}

fn parse_tags(text: &str) -> Vec<String> {
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn validate_len(text: &str, min: usize, max: usize, key: &str, ctx: &Ctx) -> Result<()> {
    let len = text.trim().chars().count();
    if len < min || len > max {
        // Use the localized message where available.
        let message = ctx.renderer().t(key);
        return Err(AppError::Validation(message));
    }
    Ok(())
}

async fn show_use_buttons(app: &AppState, bot: &Bot, ctx: &Ctx, chat_id: i64) -> Result<()> {
    let text = ctx.renderer().t("err.use_buttons");
    navigation::show(app, bot, chat_id, Target::New, View::text(text, None))
        .await
        .map_err(tg)
}

async fn show_statuses(app: &AppState, bot: &Bot, ctx: &Ctx, chat_id: i64) -> Result<()> {
    let statuses = services::statuses::list(&app.pool).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        Target::New,
        View::text(r.admin_statuses_view(), Some(kb.admin_statuses(&statuses))),
    )
    .await
    .map_err(tg)
}

async fn show_admins_with_notice(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    notice: String,
) -> Result<()> {
    let owner = services::admins::get_owner(&app.pool).await?;
    let admins = services::admins::list_admins(&app.pool).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = format!(
        "{notice}\n\n{}",
        r.admin_admins_view(owner.as_ref(), &admins)
    );
    navigation::show(
        app,
        bot,
        chat_id,
        Target::New,
        View::text(text, Some(kb.admin_admins(&admins))),
    )
    .await
    .map_err(tg)
}

/// Import a sticker set via getStickerSet and store its custom emoji ids.
async fn import_sticker_set(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    set_name: &str,
) -> Result<()> {
    let r = ctx.renderer();
    if set_name.is_empty() {
        return show_text(app, bot, chat_id, r.t("dialog.emoji_import_failed")).await;
    }
    match crate::bot::emoji::fetch_pack(bot, set_name).await {
        Ok((name, items)) => {
            match services::emoji::import(&app.pool, ctx.user.id, &name, items).await {
                Ok(count) => {
                    if name.eq_ignore_ascii_case(services::emoji::DESIGN_PACK) {
                        app.refresh_design_icons().await?;
                    }
                    let text = r.tf(
                        "dialog.emoji_imported",
                        &[
                            ("count", &count.to_string()),
                            ("set", &crate::bot::rendering::escape_html(&name)),
                        ],
                    );
                    show_text(app, bot, chat_id, text).await
                }
                Err(err) => {
                    tracing::warn!(%err, "emoji import failed");
                    show_text(app, bot, chat_id, r.t("dialog.emoji_import_failed")).await
                }
            }
        }
        Err(err) => {
            tracing::warn!(%err, set = set_name, "getStickerSet failed");
            show_text(app, bot, chat_id, r.t("dialog.emoji_import_failed")).await
        }
    }
}

async fn show_text(app: &AppState, bot: &Bot, chat_id: i64, text: String) -> Result<()> {
    navigation::show(app, bot, chat_id, Target::New, View::text(text, None))
        .await
        .map_err(tg)
}

// ----- file input -----

/// Route an incoming document by dialog state.
pub async fn on_document(
    bot: Bot,
    message: MessageDocument,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let Some(tg_user) = message.from.as_deref() else {
        return Ok(());
    };
    if !app.limiter.allow(tg_user.id) {
        return Ok(());
    }
    let Some(ctx) = Ctx::new(&app, tg_user).await.map_err(HandlerError::new)? else {
        return Ok(());
    };
    let chat_id = message.chat.id();
    let doc = &message.document;
    let file = DraftFile {
        file_id: doc.file_id.to_string(),
        file_unique_id: doc.file_unique_id.to_string(),
        file_name: doc.file_name.as_deref().map(str::to_string),
        mime_type: doc.mime_type.as_deref().map(str::to_string),
        size_bytes: doc.file_size,
        kind: "document".to_string(),
    };
    if let Err(err) = handle_file(&app, &bot, &ctx, chat_id, file).await {
        tracing::warn!(%err, "document dialog handling failed");
        let text = ctx.renderer().error_text(&err);
        let _ = navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
    }
    Ok(())
}

/// Route an incoming photo by dialog state.
pub async fn on_photo(
    bot: Bot,
    message: MessagePhoto,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let Some(tg_user) = message.from.as_deref() else {
        return Ok(());
    };
    if !app.limiter.allow(tg_user.id) {
        return Ok(());
    }
    let Some(ctx) = Ctx::new(&app, tg_user).await.map_err(HandlerError::new)? else {
        return Ok(());
    };
    let chat_id = message.chat.id();

    // Largest photo size is last.
    let Some(photo) = message.photo.last() else {
        return Ok(());
    };
    let file = DraftFile {
        file_id: photo.file_id.to_string(),
        file_unique_id: photo.file_unique_id.to_string(),
        file_name: None,
        mime_type: None,
        size_bytes: photo.file_size,
        kind: "photo".to_string(),
    };

    // Banner upload accepts photos only.
    let record = services::dialogs::get(&app.pool, ctx.user.id)
        .await
        .ok()
        .flatten();
    // Category banner upload: store the photo's file_id on the category.
    // Uploading again replaces the previous banner (same dialog flow).
    if let Some(record) = &record
        && DialogState::parse(&record.state) == Some(DialogState::CategoryBannerUpload)
    {
        if !authorize_dialog(&app, &bot, &ctx, chat_id, DialogState::CategoryBannerUpload).await {
            return Ok(());
        }
        let result = async {
            let data: CategoryBannerData = services::dialogs::parse_data(record)?;
            services::categories::set_banner(
                &app.pool,
                ctx.user.id,
                data.category_id,
                Some(&file.file_id),
            )
            .await?;
            services::dialogs::clear(&app.pool, ctx.user.id).await?;
            admin::show_admin_category(
                &app,
                &bot,
                &ctx,
                chat_id,
                Target::New,
                data.category_id,
                Some(ctx.renderer().t("dialog.banner_saved")),
            )
            .await
        }
        .await;
        if let Err(err) = result {
            tracing::warn!(%err, "category banner upload failed");
            let text = ctx.renderer().error_text(&err);
            let _ =
                navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
        }
        return Ok(());
    }
    if let Some(record) = &record
        && DialogState::parse(&record.state) == Some(DialogState::BannerUpload)
    {
        // Role re-check: banner upload is an admin action.
        if !authorize_dialog(&app, &bot, &ctx, chat_id, DialogState::BannerUpload).await {
            return Ok(());
        }
        if let Err(err) =
            services::settings::set(&app.pool, setting_keys::BANNER_FILE_ID, &file.file_id).await
        {
            tracing::warn!(%err, "failed to save banner");
        }
        let _ = services::settings::set(&app.pool, setting_keys::BANNER_KIND, "photo").await;
        let _ = services::dialogs::clear(&app.pool, ctx.user.id).await;
        services::audit::log_lossy(&app.pool, ctx.user.id, "settings.banner_set", "", "ok", "")
            .await;
        let text = ctx.renderer().t("dialog.banner_saved");
        let _ = navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
        if let Err(err) = admin::show_settings(&app, &bot, &ctx, chat_id, Target::New).await {
            tracing::warn!(%err, "failed to show settings after banner upload");
        }
        return Ok(());
    }

    if let Err(err) = handle_file(&app, &bot, &ctx, chat_id, file).await {
        tracing::warn!(%err, "photo dialog handling failed");
        let text = ctx.renderer().error_text(&err);
        let _ = navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
    }
    Ok(())
}

/// Attach a received file according to the current dialog state.
async fn handle_file(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    file: DraftFile,
) -> Result<()> {
    let actor = ctx.user.id;
    let record = services::dialogs::get(&app.pool, actor).await?;
    let Some(record) = record else {
        return show_use_buttons(app, bot, ctx, chat_id).await;
    };
    let Some(state) = DialogState::parse(&record.state) else {
        return show_use_buttons(app, bot, ctx, chat_id).await;
    };
    // Role re-check on every input: a persisted dialog must not outlive privileges.
    if !authorize_dialog(app, bot, ctx, chat_id, state).await {
        return Ok(());
    }
    match state {
        DialogState::MaterialNew => {
            let mut data: MaterialNewData = services::dialogs::parse_data(&record)?;
            if data.step != MaterialStep::Files {
                return show_use_buttons(app, bot, ctx, chat_id).await;
            }
            if data.draft.files.len() >= services::materials::MAX_FILES_PER_MATERIAL {
                return show_text(app, bot, chat_id, ctx.renderer().t("err.validation")).await;
            }
            // Idempotent: the same telegram file is not added twice.
            if !data
                .draft
                .files
                .iter()
                .any(|f| f.file_unique_id == file.file_unique_id)
            {
                data.draft.files.push(file);
            }
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialNew.as_str(),
                &data,
            )
            .await?;
            admin::show_wizard_step(app, bot, ctx, chat_id, Target::New, &data, None).await
        }
        DialogState::MaterialAddFile => {
            let data: IdData = services::dialogs::parse_data(&record)?;
            services::materials::add_file(&app.pool, actor, data.id, &file).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            admin::show_admin_material(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                data.id,
                Some(ctx.renderer().t("dialog.file_added")),
            )
            .await
        }
        DialogState::MaterialReplaceFile => {
            let data: ReplaceFileData = services::dialogs::parse_data(&record)?;
            services::materials::replace_file(
                &app.pool,
                actor,
                data.material_id,
                data.file_id,
                &file,
            )
            .await?;
            services::dialogs::clear(&app.pool, actor).await?;
            admin::show_admin_material(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                data.material_id,
                Some(ctx.renderer().t("dialog.file_replaced")),
            )
            .await
        }
        _ => show_use_buttons(app, bot, ctx, chat_id).await,
    }
}
