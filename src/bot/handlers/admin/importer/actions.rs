//! Importer admin actions: mutations and wizard steps. Every action
//! re-checks the owner role at dispatch (mod.rs) and in the service layer;
//! screens are rendered by `screens` after the mutation.

use telers::prelude::*;

use super::super::{stale, tg};
use super::screens::*;
use super::{module, module_ctx};
use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::keyboards::cb;
use crate::bot::navigation::{self, Target, View};
use crate::bot::rendering::escape_html;
use crate::bot::states::{DialogState, ImporterChatSearchData, ImporterSourceData};
use crate::domain::importer::{ParserMode, ScheduleValue};
use crate::error::{AppError, Result};
use crate::modules::importer::ImporterModule;
use crate::services::{self, importer as service};

pub(crate) async fn set_enabled(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    enable: bool,
) -> Result<()> {
    let mctx = module_ctx(app, bot);
    // Service-layer role check (owner-only module) in addition to the
    // handler-level check at dispatch.
    services::modules::set_enabled(
        &app.pool,
        &app.modules,
        ctx.user.id,
        ImporterModule::id(),
        enable,
        &mctx,
    )
    .await?;
    let notice = Some(ctx.renderer().t(if enable {
        "admin.imp.enabled_notice"
    } else {
        "admin.imp.disabled_notice"
    }));
    show_overview(app, bot, ctx, chat_id, target, notice).await
}

pub(crate) async fn prompt_chat_search(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    // "-" resets the filter; any other input starts a search dialog.
    let data = ImporterChatSearchData { page: 0 };
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::ImporterChatSearch.as_str(),
        &data,
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.t("admin.imp.search_prompt"),
            Some(kb.back_only(cb("a_imp", &["new", "0"]))),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn create_source_from_pick(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_chat_id: i64,
    topic_arg: &str,
) -> Result<()> {
    let module = module(ctx)?;
    let r = ctx.renderer();
    let Some(client) = module.source_client() else {
        return show_sources(
            app,
            bot,
            ctx,
            chat_id,
            target,
            0,
            Some(r.t("admin.imp.telegram_not_connected")),
        )
        .await;
    };
    let topic_id: Option<i64> = if topic_arg == "-" {
        None
    } else {
        Some(topic_arg.parse().map_err(|_| stale())?)
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    client
        .check_access(source_chat_id, topic_id, &cancel)
        .await
        .map_err(|err| AppError::Internal(err.to_string()))?;
    // Resolve display names from the chat/topic lists (never manual id input).
    let chats = client.list_chats(None, &cancel).await.unwrap_or_default();
    let chat = chats.iter().find(|c| c.id == source_chat_id);
    let chat_title = chat.map(|c| c.title.clone()).unwrap_or_default();
    let chat_username = chat.and_then(|c| c.username.clone());
    let topic_title = match topic_id {
        Some(tid) => client
            .list_topics(source_chat_id, &cancel)
            .await
            .unwrap_or_default()
            .iter()
            .find(|t| t.id == tid)
            .map(|t| t.title.clone())
            .unwrap_or_default(),
        None => String::new(),
    };
    let source = match service::create_source(
        &app.pool,
        ctx.user.id,
        crate::database::repositories::importer::NewSource {
            kind: "telegram",
            chat_id: source_chat_id,
            chat_title: &chat_title,
            chat_username: chat_username.as_deref(),
            topic_id,
            topic_title: &topic_title,
        },
    )
    .await
    {
        Ok(source) => source,
        Err(AppError::Conflict(_)) => {
            return show_sources(
                app,
                bot,
                ctx,
                chat_id,
                target,
                0,
                Some(r.t("admin.imp.source_already_exists")),
            )
            .await;
        }
        Err(err) => return Err(err),
    };
    // Requirement: adding a source imports its history right away — start
    // the first run immediately instead of waiting for a manual tap or a
    // full schedule interval. When the run cannot start (module busy), the
    // scheduler's never-run rule still launches it on the next tick.
    let notice = match module.start_run(source.id) {
        Ok(()) => r.t("admin.imp.source_created_run"),
        Err(err) => {
            tracing::warn!(source_id = source.id, %err, "auto-run on source create failed");
            r.t("admin.imp.source_created")
        }
    };
    show_source(app, bot, ctx, chat_id, target, source.id, Some(notice)).await
}

pub(crate) async fn confirm_delete(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let id = source_id.to_string();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.tf(
                "admin.imp.delete_confirm",
                &[("name", &escape_html(&source.display_name()))],
            ),
            Some(kb.confirm("a_imp", &["dely", &id], "a_imp", &["s", &id])),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn confirm_rescan(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let id = source_id.to_string();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.tf(
                "admin.imp.rescan_confirm",
                &[("name", &escape_html(&source.display_name()))],
            ),
            Some(kb.confirm("a_imp", &["rescany", &id], "a_imp", &["s", &id])),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn confirm_retry_skipped(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let id = source_id.to_string();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.tf(
                "admin.imp.retry_skipped_confirm",
                &[("name", &escape_html(&source.display_name()))],
            ),
            Some(kb.confirm("a_imp", &["retryskipy", &id], "a_imp", &["s", &id])),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn retry_skipped_source(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    if let Ok(module) = module(ctx)
        && module.running_sources().contains(&source_id)
    {
        return show_source(
            app,
            bot,
            ctx,
            chat_id,
            target,
            source_id,
            Some(ctx.renderer().t("admin.imp.rescan_busy")),
        )
        .await;
    }
    let count = service::retry_skipped_items(&app.pool, ctx.user.id, source_id).await?;
    let notice = ctx
        .renderer()
        .tf("admin.imp.retry_skipped_done", &[("n", &count.to_string())]);
    show_source(app, bot, ctx, chat_id, target, source_id, Some(notice)).await
}

pub(crate) async fn rescan_source(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    if let Ok(module) = module(ctx)
        && module.running_sources().contains(&source_id)
    {
        return show_source(
            app,
            bot,
            ctx,
            chat_id,
            target,
            source_id,
            Some(ctx.renderer().t("admin.imp.rescan_busy")),
        )
        .await;
    }
    service::reset_source_progress(&app.pool, ctx.user.id, source_id).await?;
    show_source(
        app,
        bot,
        ctx,
        chat_id,
        target,
        source_id,
        Some(ctx.renderer().t("admin.imp.rescan_done")),
    )
    .await
}

pub(crate) async fn delete_source(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    // Stopping a running import first keeps the run registry consistent.
    if let Ok(module) = module(ctx) {
        module.stop_run(source_id).await;
    }
    service::delete_source(&app.pool, ctx.user.id, source_id).await?;
    show_sources(
        app,
        bot,
        ctx,
        chat_id,
        target,
        0,
        Some(ctx.renderer().t("admin.imp.source_deleted")),
    )
    .await
}

pub(crate) async fn set_mode(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    mode: ParserMode,
) -> Result<()> {
    service::set_source_parser_mode(&app.pool, ctx.user.id, source_id, mode).await?;
    show_source(app, bot, ctx, chat_id, target, source_id, None).await
}

pub(crate) async fn set_schedule(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    schedule: ScheduleValue,
) -> Result<()> {
    service::set_source_schedule(&app.pool, ctx.user.id, source_id, schedule).await?;
    show_source(
        app,
        bot,
        ctx,
        chat_id,
        target,
        source_id,
        Some(ctx.renderer().t("admin.imp.saved")),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn prompt_schedule(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    state: DialogState,
    prompt_key: &str,
) -> Result<()> {
    let data = ImporterSourceData { source_id };
    services::dialogs::set_data(&app.pool, ctx.user.id, &state.as_str(), &data).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let id = source_id.to_string();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.t(prompt_key),
            Some(kb.back_only(cb("a_imp", &["sched", &id]))),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn toggle_source_flag(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    enabled_flag: bool,
) -> Result<()> {
    // Atomic single-column toggles: concurrent admins cannot overwrite
    // each other's changes (no read-modify-write of the whole row).
    if enabled_flag {
        service::toggle_source_enabled(&app.pool, ctx.user.id, source_id).await?;
    } else {
        service::toggle_source_allow_ai(&app.pool, ctx.user.id, source_id).await?;
    }
    show_source(app, bot, ctx, chat_id, target, source_id, None).await
}

pub(crate) async fn start_run(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let module = module(ctx)?;
    module.start_run(source_id)?;
    show_source(
        app,
        bot,
        ctx,
        chat_id,
        target,
        source_id,
        Some(ctx.renderer().t("admin.imp.run_started")),
    )
    .await
}

pub(crate) async fn stop_run(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let module = module(ctx)?;
    module.stop_run(source_id).await;
    show_source(
        app,
        bot,
        ctx,
        chat_id,
        target,
        source_id,
        Some(ctx.renderer().t("admin.imp.run_stopped")),
    )
    .await
}

pub(crate) async fn check_access(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let module = module(ctx)?;
    let r = ctx.renderer();
    let notice = match module.source_client() {
        Some(client) => {
            let cancel = tokio_util::sync::CancellationToken::new();
            match client
                .check_access(source.chat_id, source.topic_id, &cancel)
                .await
            {
                Ok(()) => r.t("admin.imp.access_ok"),
                Err(err) => r.tf(
                    "admin.imp.access_failed",
                    &[("error", &escape_html(&err.to_string()))],
                ),
            }
        }
        None => r.t("admin.imp.telegram_not_connected"),
    };
    show_source(app, bot, ctx, chat_id, target, source_id, Some(notice)).await
}

/// Explicit admin retry of one item: reset it to pending, then refresh the
/// source card (the item screens are one tap away).
pub(crate) async fn retry_item(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    item_id: i64,
    source_id: i64,
) -> Result<()> {
    service::retry_item(&app.pool, ctx.user.id, item_id).await?;
    show_source(
        app,
        bot,
        ctx,
        chat_id,
        target,
        source_id,
        Some(ctx.renderer().t("admin.imp.retried_notice")),
    )
    .await
}

pub(crate) async fn toggle_ai(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let settings = service::ImporterSettings::load(&app.pool).await?;
    service::set_ai_enabled(&app.pool, ctx.user.id, !settings.ai_enabled).await?;
    show_ai(
        app,
        bot,
        ctx,
        chat_id,
        target,
        Some(ctx.renderer().t("admin.imp.saved")),
    )
    .await
}

/// Toggle auto-publication of clean imported materials (owner-only).
/// Materials with rejected attachments always stay drafts regardless.
pub(crate) async fn toggle_auto_publish(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let settings = service::ImporterSettings::load(&app.pool).await?;
    service::set_auto_publish(&app.pool, ctx.user.id, !settings.auto_publish).await?;
    show_overview(
        app,
        bot,
        ctx,
        chat_id,
        target,
        Some(ctx.renderer().t("admin.imp.saved")),
    )
    .await
}
pub(crate) async fn prompt_ai_value(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    state: DialogState,
    prompt_key: &str,
) -> Result<()> {
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &state.as_str(),
        &serde_json::json!({}),
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(r.t(prompt_key), Some(kb.back_only(cb("a_imp", &["ai"])))),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn prompt_aliases(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::ImporterAliases.as_str(),
        &serde_json::json!({}),
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.t("admin.imp.aliases_prompt"),
            Some(kb.back_only(cb("a_imp", &["alias"]))),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn prompt_storage_chat(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::ImporterStorageChat.as_str(),
        &serde_json::json!({}),
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.t("admin.imp.storage_prompt"),
            Some(kb.back_only(cb("a_imp", &["storage"]))),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn clear_storage_chat(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    service::set_storage_chat_id(&app.pool, ctx.user.id, None).await?;
    show_storage(
        app,
        bot,
        ctx,
        chat_id,
        target,
        Some(ctx.renderer().t("admin.imp.saved")),
    )
    .await
}

pub(crate) async fn reset_aliases(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    service::set_template_aliases(&app.pool, ctx.user.id, None).await?;
    show_aliases(
        app,
        bot,
        ctx,
        chat_id,
        target,
        Some(ctx.renderer().t("admin.imp.saved")),
    )
    .await
}
