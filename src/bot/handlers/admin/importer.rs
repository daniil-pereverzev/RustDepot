//! Importer admin actions (Modules section). Owner-only throughout: the
//! module manages a dedicated Telegram user session and external AI
//! providers, so every screen and mutation requires the owner role —
//! checked here in the handler in addition to the shared entry points
//! (handlers/mod.rs::on_callback, dialogs.rs::authorize_dialog) and the
//! service layer.
//!
//! All callbacks use the single action `a_imp`; the operation is the first
//! argument (callback budget: 64 bytes, 3 args).

use std::sync::Arc;

use telers::prelude::*;

use super::{stale, tg, with_notice};
use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::callback::Callback;
use crate::bot::keyboards::cb;
use crate::bot::keyboards::importer::IMPORTER_PAGE_SIZE;
use crate::bot::navigation::{self, Target, View};
use crate::bot::states::{DialogState, ImporterChatSearchData, ImporterSourceData};
use crate::database::repositories::importer::{ItemRepo, RunRepo, SourceRepo};
use crate::domain::importer::{
    ImportSource, ItemStatus, ParserMode, ScheduleKind, ScheduleValue, SourceSettings,
};
use crate::error::{AppError, Result};
use crate::modules::Module;
use crate::modules::importer::ImporterModule;
use crate::modules::importer::sources::SourceChat;
use crate::services::catalog::Page;
use crate::services::{self, importer as service};

type BoxFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>>;

fn module(ctx: &Ctx) -> Result<Arc<ImporterModule>> {
    ctx.app
        .modules
        .get_typed::<ImporterModule>(ImporterModule::id())
        .ok_or_else(|| AppError::conflict("importer module is not compiled in"))
}

fn module_ctx(app: &AppState, bot: &Bot) -> crate::modules::ModuleContext {
    crate::modules::ModuleContext {
        pool: app.pool.clone(),
        config: app.config.clone(),
        bot: bot.clone(),
    }
}

fn require_owner(ctx: &Ctx) -> Result<()> {
    if ctx.user.role.is_owner() {
        Ok(())
    } else {
        Err(AppError::forbidden("owner role required"))
    }
}

fn page_of(cb: &Callback, index: usize) -> u32 {
    cb.arg_u32(index).unwrap_or(0)
}

fn page(number: u32, total: i64) -> Page {
    Page::new(number, IMPORTER_PAGE_SIZE, total)
}

/// Dispatch every importer operation as a separate boxed future (same pattern
/// as the localization admin submodule).
pub fn handle_action<'a>(
    bot: &'a Bot,
    ctx: &'a Ctx,
    callback: &'a Callback,
    chat_id: i64,
    target: Target,
) -> BoxFuture<'a> {
    let app = &ctx.app;
    if let Err(err) = require_owner(ctx) {
        return Box::pin(async move { Err(err) });
    }
    let op = callback.arg_str(0).unwrap_or("");
    match op {
        "" => Box::pin(show_overview(app, bot, ctx, chat_id, target, None)),
        "on" => Box::pin(set_enabled(app, bot, ctx, chat_id, target, true)),
        "off" => Box::pin(set_enabled(app, bot, ctx, chat_id, target, false)),
        "account" => Box::pin(show_account(app, bot, ctx, chat_id, target)),
        "src" => {
            let page = page_of(callback, 1);
            Box::pin(show_sources(app, bot, ctx, chat_id, target, page, None))
        }
        "new" => {
            let page = page_of(callback, 1);
            Box::pin(show_chat_picker(app, bot, ctx, chat_id, target, None, page))
        }
        "q" => Box::pin(prompt_chat_search(app, bot, ctx, chat_id, target)),
        "chat" => {
            let Some(chat_id_arg) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_topic_picker(
                app,
                bot,
                ctx,
                chat_id,
                target,
                chat_id_arg,
            ))
        }
        "topic" => {
            let (Some(chat_id_arg), Some(topic_arg)) = (callback.arg_i64(1), callback.arg_str(2))
            else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(create_source_from_pick(
                app,
                bot,
                ctx,
                chat_id,
                target,
                chat_id_arg,
                topic_arg,
            ))
        }
        "s" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_source(app, bot, ctx, chat_id, target, source_id, None))
        }
        "del" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(confirm_delete(app, bot, ctx, chat_id, target, source_id))
        }
        "dely" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(delete_source(app, bot, ctx, chat_id, target, source_id))
        }
        "mode" => {
            let (Some(source_id), Some(mode)) = (callback.arg_i64(1), callback.arg_str(2)) else {
                return Box::pin(async move { Err(stale()) });
            };
            let mode = match mode {
                "template" => ParserMode::Template,
                "ai" => ParserMode::Ai,
                "auto" => ParserMode::Auto,
                _ => return Box::pin(async move { Err(stale()) }),
            };
            Box::pin(set_mode(app, bot, ctx, chat_id, target, source_id, mode))
        }
        "sched" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_schedule(app, bot, ctx, chat_id, target, source_id))
        }
        "schedmd" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(set_schedule(
                app,
                bot,
                ctx,
                chat_id,
                target,
                source_id,
                ScheduleValue::Manual,
            ))
        }
        "schedi" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(prompt_schedule(
                app,
                bot,
                ctx,
                chat_id,
                target,
                source_id,
                DialogState::ImporterScheduleInterval,
                "admin.imp.sched_interval_prompt",
            ))
        }
        "schedd" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(prompt_schedule(
                app,
                bot,
                ctx,
                chat_id,
                target,
                source_id,
                DialogState::ImporterScheduleDaily,
                "admin.imp.sched_daily_prompt",
            ))
        }
        "etog" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(toggle_source_flag(
                app, bot, ctx, chat_id, target, source_id, true,
            ))
        }
        "atog" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(toggle_source_flag(
                app, bot, ctx, chat_id, target, source_id, false,
            ))
        }
        "run" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(start_run(app, bot, ctx, chat_id, target, source_id))
        }
        "stop" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(stop_run(app, bot, ctx, chat_id, target, source_id))
        }
        "check" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(check_access(app, bot, ctx, chat_id, target, source_id))
        }
        "runs" => {
            let (Some(source_id), page) = (callback.arg_i64(1), page_of(callback, 2)) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_runs(app, bot, ctx, chat_id, target, source_id, page))
        }
        "items" | "errs" => {
            let (Some(source_id), page) = (callback.arg_i64(1), page_of(callback, 2)) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_items(
                app, bot, ctx, chat_id, target, source_id, page, op,
            ))
        }
        "ai" => Box::pin(show_ai(app, bot, ctx, chat_id, target, None)),
        "aitog" => Box::pin(toggle_ai(app, bot, ctx, chat_id, target)),
        "aim" => Box::pin(prompt_ai_value(
            app,
            bot,
            ctx,
            chat_id,
            target,
            DialogState::ImporterAiModel,
            "admin.imp.ai_prompt_model",
        )),
        "aib" => Box::pin(prompt_ai_value(
            app,
            bot,
            ctx,
            chat_id,
            target,
            DialogState::ImporterAiBudget,
            "admin.imp.ai_prompt_budget",
        )),
        "air" => Box::pin(prompt_ai_value(
            app,
            bot,
            ctx,
            chat_id,
            target,
            DialogState::ImporterAiRequests,
            "admin.imp.ai_prompt_requests",
        )),
        "alias" => Box::pin(show_aliases(app, bot, ctx, chat_id, target, None)),
        "aliase" => Box::pin(prompt_aliases(app, bot, ctx, chat_id, target)),
        "aliasr" => Box::pin(reset_aliases(app, bot, ctx, chat_id, target)),
        "stats" => Box::pin(show_stats(app, bot, ctx, chat_id, target)),
        _ => Box::pin(async move { Err(stale()) }),
    }
}

// ----- screens -----

async fn show_overview(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let module = module(ctx)?;
    let enabled = app.modules.is_enabled(ImporterModule::id()).await;
    let r = ctx.renderer();
    let state_key = format!("admin.modules.st.{}", module.state().as_str());
    let mut text = with_notice(r.t("admin.imp.title"), notice);
    text.push_str("\n\n");
    text.push_str(&r.tf("admin.imp.state", &[("state", &r.t(&state_key))]));
    if let Some(error) = module.last_error() {
        text.push('\n');
        text.push_str(&r.tf("admin.imp.last_error", &[("error", &error)]));
    }
    for (key, value) in module.diagnostics() {
        let label = r.t(&key);
        if label != key {
            text.push('\n');
            text.push_str(&format!("{label}: {value}"));
        }
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            text,
            Some(kb.importer_overview(enabled, module.state().is_active())),
        ),
    )
    .await
    .map_err(tg)
}

async fn set_enabled(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    enable: bool,
) -> Result<()> {
    let mctx = module_ctx(app, bot);
    if enable {
        app.modules.enable(ImporterModule::id(), &mctx).await?;
    } else {
        app.modules.disable(ImporterModule::id()).await?;
    }
    services::audit::log_lossy(
        &app.pool,
        ctx.user.id,
        "importer.module",
        if enable { "on" } else { "off" },
        "ok",
        "",
    )
    .await;
    let notice = Some(ctx.renderer().t(if enable {
        "admin.imp.enabled_notice"
    } else {
        "admin.imp.disabled_notice"
    }));
    show_overview(app, bot, ctx, chat_id, target, notice).await
}

async fn show_account(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let module = module(ctx)?;
    let r = ctx.renderer();
    let mut text = r.t("admin.imp.account_title");
    match module.source_client() {
        Some(client) => {
            let cancel = tokio_util::sync::CancellationToken::new();
            match client.account_info(&cancel).await {
                Ok(info) => {
                    text.push_str("\n\n");
                    text.push_str(&r.tf(
                        "admin.imp.account_info",
                        &[
                            ("name", &info.display_name),
                            ("id", &info.user_id.to_string()),
                            ("phone", info.phone.as_deref().unwrap_or("—")),
                        ],
                    ));
                }
                Err(err) => {
                    text.push_str("\n\n");
                    text.push_str(&r.tf("admin.imp.account_error", &[("error", &err.to_string())]));
                }
            }
        }
        None => {
            text.push_str("\n\n");
            text.push_str(&r.t("admin.imp.account_not_configured"));
        }
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.back_only(cb("a_imp", &[])))),
    )
    .await
    .map_err(tg)
}

async fn show_sources(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page_number: u32,
    notice: Option<String>,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let total = SourceRepo::count(&mut conn).await?;
    let page = page(page_number, total);
    let sources = SourceRepo::list_page(&mut conn, page.per_page, page.offset()).await?;
    drop(conn);
    let r = ctx.renderer();
    let mut text = with_notice(r.t("admin.imp.sources_title"), notice);
    if sources.is_empty() {
        text.push_str("\n\n");
        text.push_str(&r.t("admin.imp.no_sources"));
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_sources(&sources, &page))),
    )
    .await
    .map_err(tg)
}

/// Chat picker of the source wizard. Lists the dialogs of the dedicated
/// Telegram account; requires a connected MTProto client.
async fn show_chat_picker(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    query: Option<&str>,
    page_number: u32,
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
    let cancel = tokio_util::sync::CancellationToken::new();
    let chats = client
        .list_chats(query, &cancel)
        .await
        .map_err(|err| AppError::Internal(err.to_string()))?;
    let total = chats.len() as i64;
    let page = page(page_number, total);
    let slice: Vec<SourceChat> = chats
        .into_iter()
        .skip(page.offset() as usize)
        .take(page.per_page as usize)
        .collect();
    let mut text = r.t("admin.imp.pick_chat");
    if let Some(query) = query {
        text.push('\n');
        text.push_str(&r.tf("admin.imp.search_active", &[("query", query)]));
    }
    if slice.is_empty() {
        text.push_str("\n\n");
        text.push_str(&r.t("admin.imp.no_chats"));
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            text,
            Some(kb.importer_chat_picker(&slice, &page, query.is_some())),
        ),
    )
    .await
    .map_err(tg)
}

async fn prompt_chat_search(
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

async fn show_topic_picker(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_chat_id: i64,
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
    let cancel = tokio_util::sync::CancellationToken::new();
    let topics = client
        .list_topics(source_chat_id, &cancel)
        .await
        .map_err(|err| AppError::Internal(err.to_string()))?;
    let text = r.t("admin.imp.pick_topic");
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            text,
            Some(kb.importer_topic_picker(source_chat_id, &topics)),
        ),
    )
    .await
    .map_err(tg)
}

/// Create the source from a wizard pick. `-` as the topic argument means the
/// whole chat. Access is verified before anything is stored.
async fn create_source_from_pick(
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
    let source = service::create_source(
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
    .await?;
    show_source(
        app,
        bot,
        ctx,
        chat_id,
        target,
        source.id,
        Some(r.t("admin.imp.source_created")),
    )
    .await
}

async fn show_source(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    notice: Option<String>,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let module = module(ctx)?;
    let running = module.running_sources().contains(&source_id);
    let r = ctx.renderer();
    let mut text = with_notice(
        r.tf(
            "admin.imp.source_title",
            &[("name", &source.display_name())],
        ),
        notice,
    );
    text.push_str("\n\n");
    let mode_key = format!("admin.imp.mode_{}", source.parser_mode().as_str());
    text.push_str(&r.tf("admin.imp.parser_mode", &[("mode", &r.t(&mode_key))]));
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.schedule",
        &[("value", &schedule_text(&r, source.schedule()))],
    ));
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.source_enabled",
        &[(
            "value",
            &r.t(if source.enabled {
                "admin.imp.yes"
            } else {
                "admin.imp.no"
            }),
        )],
    ));
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.ai_consent",
        &[(
            "value",
            &r.t(if source.allow_ai {
                "admin.imp.yes"
            } else {
                "admin.imp.no"
            }),
        )],
    ));
    if let Some(sync) = source.last_sync_at {
        text.push('\n');
        text.push_str(&r.tf("admin.imp.last_sync", &[("ts", &sync.to_string())]));
    }
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.high_water",
        &[("id", &source.last_message_id.to_string())],
    ));
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_source_card(&source, running))),
    )
    .await
    .map_err(tg)
}

fn schedule_text(r: &crate::bot::rendering::Renderer<'_>, schedule: ScheduleValue) -> String {
    match schedule {
        ScheduleValue::Manual => r.t("admin.imp.sched_manual"),
        ScheduleValue::Interval(secs) => r.tf(
            "admin.imp.sched_interval_value",
            &[("secs", &secs.to_string())],
        ),
        ScheduleValue::Daily(minutes) => r.tf(
            "admin.imp.sched_daily_value",
            &[("time", &format!("{:02}:{:02}", minutes / 60, minutes % 60))],
        ),
    }
}

async fn confirm_delete(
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
                &[("name", &source.display_name())],
            ),
            Some(kb.confirm("a_imp", &["dely", &id], "a_imp", &["s", &id])),
        ),
    )
    .await
    .map_err(tg)
}

async fn delete_source(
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

/// Load a source, apply a mutation to its settings and store them as one unit.
async fn mutate_settings(
    app: &AppState,
    ctx: &Ctx,
    source_id: i64,
    mutate: impl FnOnce(&mut SourceSettings),
) -> Result<ImportSource> {
    let mut conn = app.pool.acquire().await?;
    let source = SourceRepo::require(&mut conn, source_id).await?;
    drop(conn);
    let mut settings = SourceSettings {
        parser_mode: source.parser_mode(),
        schedule: source.schedule(),
        enabled: source.enabled,
        allow_ai: source.allow_ai,
        fallback_category_id: source.fallback_category_id,
    };
    mutate(&mut settings);
    service::update_source_settings(&app.pool, ctx.user.id, source_id, &settings).await?;
    service::get_source(&app.pool, source_id).await
}

async fn set_mode(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    mode: ParserMode,
) -> Result<()> {
    mutate_settings(app, ctx, source_id, |s| s.parser_mode = mode).await?;
    show_source(app, bot, ctx, chat_id, target, source_id, None).await
}

async fn set_schedule(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    schedule: ScheduleValue,
) -> Result<()> {
    mutate_settings(app, ctx, source_id, |s| s.schedule = schedule).await?;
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

async fn show_schedule(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let r = ctx.renderer();
    let text = r.tf(
        "admin.imp.schedule_title",
        &[
            ("name", &source.display_name()),
            ("value", &schedule_text(&r, source.schedule())),
        ],
    );
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_schedule(&source))),
    )
    .await
    .map_err(tg)
}

#[allow(clippy::too_many_arguments)]
async fn prompt_schedule(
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

async fn toggle_source_flag(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    enabled_flag: bool,
) -> Result<()> {
    mutate_settings(app, ctx, source_id, |s| {
        if enabled_flag {
            s.enabled = !s.enabled;
        } else {
            s.allow_ai = !s.allow_ai;
        }
    })
    .await?;
    show_source(app, bot, ctx, chat_id, target, source_id, None).await
}

async fn start_run(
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

async fn stop_run(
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

async fn check_access(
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
                Err(err) => r.tf("admin.imp.access_failed", &[("error", &err.to_string())]),
            }
        }
        None => r.t("admin.imp.telegram_not_connected"),
    };
    show_source(app, bot, ctx, chat_id, target, source_id, Some(notice)).await
}

async fn show_runs(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    page_number: u32,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let total = RunRepo::count(&mut conn, Some(source_id)).await?;
    let page = page(page_number, total);
    let runs =
        RunRepo::list_recent(&mut conn, Some(source_id), page.per_page, page.offset()).await?;
    drop(conn);
    let r = ctx.renderer();
    let mut text = r.t("admin.imp.runs_title");
    if runs.is_empty() {
        text.push_str("\n\n");
        text.push_str(&r.t("admin.imp.no_runs"));
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_runs(source_id, &runs, &page))),
    )
    .await
    .map_err(tg)
}

#[allow(clippy::too_many_arguments)]
async fn show_items(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    page_number: u32,
    op: &str,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let (total, items) = if op == "errs" {
        let total = ItemRepo::count_with_notes(&mut conn, Some(source_id)).await?;
        let items = ItemRepo::list_with_notes(
            &mut conn,
            Some(source_id),
            IMPORTER_PAGE_SIZE,
            page_number as i64 * IMPORTER_PAGE_SIZE,
        )
        .await?;
        (total, items)
    } else {
        let total =
            ItemRepo::count_by_status(&mut conn, Some(source_id), ItemStatus::Imported).await?;
        let items = ItemRepo::list_by_status(
            &mut conn,
            Some(source_id),
            ItemStatus::Imported,
            IMPORTER_PAGE_SIZE,
            page_number as i64 * IMPORTER_PAGE_SIZE,
        )
        .await?;
        (total, items)
    };
    drop(conn);
    let page = page(page_number, total);
    let r = ctx.renderer();
    let mut text = r.t(if op == "errs" {
        "admin.imp.errors_title"
    } else {
        "admin.imp.items_title"
    });
    if items.is_empty() {
        text.push_str("\n\n");
        text.push_str(&r.t("admin.imp.no_items"));
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_items(source_id, &items, &page, op))),
    )
    .await
    .map_err(tg)
}

async fn show_ai(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let settings = service::ImporterSettings::load(&app.pool).await?;
    let usage = service::ai_usage_today(&app.pool).await?;
    let r = ctx.renderer();
    let mut text = with_notice(r.t("admin.imp.ai_title"), notice);
    text.push_str("\n\n");
    text.push_str(&r.tf(
        "admin.imp.ai_status",
        &[(
            "value",
            &r.t(if settings.ai_enabled {
                "admin.imp.ai_on"
            } else {
                "admin.imp.ai_off"
            }),
        )],
    ));
    text.push('\n');
    text.push_str(&r.tf("admin.imp.ai_model", &[("model", &settings.ai_model)]));
    if let Some(usage) = &usage {
        text.push('\n');
        text.push_str(&r.tf(
            "admin.imp.ai_usage",
            &[
                ("requests", &usage.requests.to_string()),
                ("cents", &usage.cost_cents.to_string()),
            ],
        ));
    }
    let has_key = app.config.mistral_api_key.is_some();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_ai(&settings, has_key))),
    )
    .await
    .map_err(tg)
}

async fn toggle_ai(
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

async fn prompt_ai_value(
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

async fn show_aliases(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let settings = service::ImporterSettings::load(&app.pool).await?;
    let r = ctx.renderer();
    let mut text = with_notice(r.t("admin.imp.aliases_title"), notice);
    text.push_str("\n\n");
    if settings.template_aliases_json.trim().is_empty() {
        text.push_str(&r.t("admin.imp.aliases_default"));
    } else {
        text.push_str(&r.tf(
            "admin.imp.aliases_current",
            &[("json", &settings.template_aliases_json)],
        ));
    }
    let kb = ctx.kb();
    let customized = !settings.template_aliases_json.trim().is_empty();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.importer_aliases(customized))),
    )
    .await
    .map_err(tg)
}

async fn prompt_aliases(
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

async fn reset_aliases(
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

async fn show_stats(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let sources = SourceRepo::count(&mut conn).await?;
    let runs = RunRepo::count(&mut conn, None).await?;
    let mut counts = Vec::new();
    for status in [
        ItemStatus::Pending,
        ItemStatus::Imported,
        ItemStatus::Skipped,
        ItemStatus::Failed,
    ] {
        let count = ItemRepo::count_by_status(&mut conn, None, status).await?;
        counts.push((status, count));
    }
    drop(conn);
    let usage = service::ai_usage_today(&app.pool).await?;
    let r = ctx.renderer();
    let mut text = r.t("admin.imp.stats_title");
    text.push_str("\n\n");
    text.push_str(&r.tf("admin.imp.stat_sources", &[("n", &sources.to_string())]));
    text.push('\n');
    text.push_str(&r.tf("admin.imp.stat_runs", &[("n", &runs.to_string())]));
    for (status, count) in counts {
        text.push('\n');
        text.push_str(&r.tf(
            "admin.imp.stat_items",
            &[
                (
                    "status",
                    &r.t(&format!("admin.imp.item_{}", status.as_str())),
                ),
                ("n", &count.to_string()),
            ],
        ));
    }
    if let Some(usage) = usage {
        text.push('\n');
        text.push_str(&r.tf(
            "admin.imp.ai_usage",
            &[
                ("requests", &usage.requests.to_string()),
                ("cents", &usage.cost_cents.to_string()),
            ],
        ));
    }
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.back_only(cb("a_imp", &[])))),
    )
    .await
    .map_err(tg)
}

// ----- free-text dialog input -----

/// Apply free input for the importer dialog states. Called from
/// handlers/dialogs.rs after the shared role re-check.
pub async fn handle_text(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    state: DialogState,
    data_json: &str,
    text: &str,
) -> Result<()> {
    require_owner(ctx)?;
    let actor = ctx.user.id;
    let trimmed = text.trim();
    match state {
        DialogState::ImporterChatSearch => {
            let _data: ImporterChatSearchData = parse_data(data_json)?;
            services::dialogs::clear(&app.pool, actor).await?;
            let query = if trimmed == "-" || trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
            show_chat_picker(app, bot, ctx, chat_id, Target::New, query, 0).await
        }
        DialogState::ImporterScheduleInterval | DialogState::ImporterScheduleDaily => {
            let data: ImporterSourceData = parse_data(data_json)?;
            let kind = if state == DialogState::ImporterScheduleInterval {
                ScheduleKind::Interval
            } else {
                ScheduleKind::Daily
            };
            let schedule = ScheduleValue::parse(kind, trimmed).map_err(AppError::validation)?;
            services::dialogs::clear(&app.pool, actor).await?;
            set_schedule(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                data.source_id,
                schedule,
            )
            .await
        }
        DialogState::ImporterAiModel => {
            services::dialogs::clear(&app.pool, actor).await?;
            service::set_ai_model(&app.pool, actor, trimmed).await?;
            show_ai(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                Some(ctx.renderer().t("admin.imp.saved")),
            )
            .await
        }
        DialogState::ImporterAiBudget => {
            let cents: i64 = trimmed
                .parse()
                .map_err(|_| AppError::validation("budget must be a number"))?;
            services::dialogs::clear(&app.pool, actor).await?;
            service::set_ai_daily_budget_cents(&app.pool, actor, cents).await?;
            show_ai(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                Some(ctx.renderer().t("admin.imp.saved")),
            )
            .await
        }
        DialogState::ImporterAiRequests => {
            let requests: i64 = trimmed
                .parse()
                .map_err(|_| AppError::validation("requests must be a number"))?;
            services::dialogs::clear(&app.pool, actor).await?;
            service::set_ai_max_requests_per_day(&app.pool, actor, requests).await?;
            show_ai(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                Some(ctx.renderer().t("admin.imp.saved")),
            )
            .await
        }
        DialogState::ImporterAliases => {
            services::dialogs::clear(&app.pool, actor).await?;
            let value = if trimmed == "-" { None } else { Some(trimmed) };
            service::set_template_aliases(&app.pool, actor, value).await?;
            show_aliases(
                app,
                bot,
                ctx,
                chat_id,
                Target::New,
                Some(ctx.renderer().t("admin.imp.saved")),
            )
            .await
        }
        _ => Err(stale()),
    }
}

fn parse_data<T: serde::de::DeserializeOwned>(json: &str) -> Result<T> {
    serde_json::from_str(json).map_err(|e| AppError::Dialog(format!("corrupt dialog data: {e}")))
}
