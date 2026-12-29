//! Importer admin actions (Modules section). Owner-only throughout: the
//! Importer admin panel (Modules section): callback dispatch and free-text
//! dialog input. Owner-only throughout: the module manages a dedicated
//! Telegram user session and external AI providers, so every screen and
//! mutation requires the owner role — checked here at dispatch in addition
//! to the shared entry points (handlers/mod.rs::on_callback,
//! dialogs.rs::authorize_dialog) and the service layer.
//!
//! Split by responsibility (AGENTS.md file-size rule):
//! - `actions` — mutations and wizard steps;
//! - `screens` — read-only views.
//!
//! All callbacks use the single action `a_imp`; the operation is the first
//! argument (callback budget: 64 bytes).

use std::sync::Arc;

use telers::prelude::*;

use super::stale;
use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::callback::Callback;
use crate::bot::keyboards::importer::IMPORTER_PAGE_SIZE;
use crate::bot::navigation::Target;
use crate::bot::states::{DialogState, ImporterChatSearchData, ImporterSourceData};
use crate::domain::importer::{ParserMode, ScheduleKind, ScheduleValue};
use crate::error::{AppError, Result};
use crate::modules::importer::ImporterModule;
use crate::services::catalog::Page;
use crate::services::{self, importer as service};

type BoxFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>>;

mod actions;
mod screens;

use actions::*;
use screens::*;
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
        "rescan" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(confirm_rescan(app, bot, ctx, chat_id, target, source_id))
        }
        "rescany" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(rescan_source(app, bot, ctx, chat_id, target, source_id))
        }
        "retryskip" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(confirm_retry_skipped(
                app, bot, ctx, chat_id, target, source_id,
            ))
        }
        "retryskipy" => {
            let Some(source_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(retry_skipped_source(
                app, bot, ctx, chat_id, target, source_id,
            ))
        }
        "runs" => {
            let (Some(source_id), page) = (callback.arg_i64(1), page_of(callback, 2)) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_runs(app, bot, ctx, chat_id, target, source_id, page))
        }
        "rund" => {
            let Some(run_id) = callback.arg_i64(1) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_run_detail(app, bot, ctx, chat_id, target, run_id))
        }
        "items" | "errs" => {
            let (Some(source_id), page) = (callback.arg_i64(1), page_of(callback, 2)) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(show_items(
                app, bot, ctx, chat_id, target, source_id, page, op, None,
            ))
        }
        "retry" => {
            let (Some(item_id), Some(source_id)) = (callback.arg_i64(1), callback.arg_i64(2))
            else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(retry_item(
                app, bot, ctx, chat_id, target, item_id, source_id,
            ))
        }
        "ai" => Box::pin(show_ai(app, bot, ctx, chat_id, target, None)),
        "storage" => Box::pin(show_storage(app, bot, ctx, chat_id, target, None)),
        "storset" => Box::pin(prompt_storage_chat(app, bot, ctx, chat_id, target)),
        "storclr" => Box::pin(clear_storage_chat(app, bot, ctx, chat_id, target)),
        "aitog" => Box::pin(toggle_ai(app, bot, ctx, chat_id, target)),
        "aptog" => Box::pin(toggle_auto_publish(app, bot, ctx, chat_id, target)),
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
        DialogState::ImporterStorageChat => {
            let chat_id_value = if trimmed == "-" {
                None
            } else {
                let parsed: i64 = trimmed
                    .parse()
                    .map_err(|_| AppError::validation("storage chat id must be a number"))?;
                if parsed == 0 {
                    return Err(AppError::validation("storage chat id must be non-zero"));
                }
                Some(parsed)
            };
            services::dialogs::clear(&app.pool, actor).await?;
            service::set_storage_chat_id(&app.pool, actor, chat_id_value).await?;
            show_storage(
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
