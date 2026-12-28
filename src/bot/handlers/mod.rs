//! Update handlers: one callback entry point, message handlers, dialog input.

pub mod admin;
pub mod dialogs;
pub mod user;

use telers::errors::HandlerError;
use telers::errors::SessionErrorKind;
use telers::prelude::*;
use telers::types::{CallbackQuery, MaybeInaccessibleMessage, Message};

use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::callback::{self, Callback};
use crate::bot::navigation::{self, Target, View};
use crate::error::{AppError, Result};
use crate::services;

/// Convert a telegram client error into the application error type.
pub fn tg(err: SessionErrorKind) -> AppError {
    AppError::Telegram(err.to_string())
}

/// Extract (chat_id, edit target) from a callback query's message.
pub fn message_target(query: &CallbackQuery) -> Option<(i64, Target)> {
    let message = query.message.as_deref()?;
    let chat_id = message.chat().id();
    let message_id = message.message_id();
    let target = match message {
        MaybeInaccessibleMessage::Message(Message::Photo(_)) => Target::EditCaption(message_id),
        MaybeInaccessibleMessage::Message(Message::RichMessage(_)) => Target::EditRich(message_id),
        _ => Target::EditText(message_id),
    };
    Some((chat_id, target))
}

/// Owner-only admin actions (everything else `a_*` needs content manager).
/// `a_imp`/`a_mods` (importer, modules) are owner-only because they manage
/// the dedicated Telegram user session and external AI providers.
const OWNER_ACTIONS: [&str; 6] = [
    "a_admins",
    "a_aadd",
    "a_adel",
    "a_adel_yes",
    "a_imp",
    "a_mods",
];

/// THE single callback entry point (AGENTS.md §5.1): parse, rate-limit,
/// authenticate, answer, dispatch.
pub async fn on_callback(
    bot: Bot,
    query: CallbackQuery,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let user_id = query.from.id;

    // Rate-limit BEFORE any database access: a callback flood must not write
    // (user upsert) to the database at all. The query is still answered so the
    // client spinner stops; no locale lookup is done on this path by design.
    if !app.limiter.allow(user_id) {
        navigation::answer_query(&bot, &query.id, None).await;
        return Ok(());
    }

    // Every early return below still answers the callback query (spec: always
    // answer promptly), best-effort.
    let ctx = match Ctx::new(&app, &query.from).await {
        Ok(Some(ctx)) => ctx,
        Ok(None) => {
            // Blocked user: ignore silently, but stop the client spinner.
            navigation::answer_query(&bot, &query.id, None).await;
            return Ok(());
        }
        Err(err) => {
            navigation::answer_query(&bot, &query.id, None).await;
            return Err(HandlerError::new(err));
        }
    };

    let data = query.data.as_deref().unwrap_or("");
    let Some(cb) = callback::parse(data) else {
        navigation::answer_query(&bot, &query.id, Some(ctx.renderer().t("err.stale"))).await;
        return Ok(());
    };

    // Authorization at every protected action (default deny).
    if cb.action.starts_with("a_") {
        if !ctx.user.role.can_manage_content() {
            services::audit::log_lossy(
                &app.pool,
                user_id,
                "admin.access_denied",
                &cb.action,
                "denied",
                "",
            )
            .await;
            navigation::answer_query(&bot, &query.id, Some(ctx.renderer().t("err.not_admin")))
                .await;
            return Ok(());
        }
        if OWNER_ACTIONS.contains(&cb.action.as_str()) && !ctx.user.role.is_owner() {
            services::audit::log_lossy(
                &app.pool,
                user_id,
                "admin.owner_action_denied",
                &cb.action,
                "denied",
                "",
            )
            .await;
            navigation::answer_query(&bot, &query.id, Some(ctx.renderer().t("err.owner_only")))
                .await;
            return Ok(());
        }
    }

    // Always answer callback queries promptly.
    navigation::answer_query(&bot, &query.id, None).await;

    let Some((chat_id, target)) = message_target(&query) else {
        // Inline-mode callbacks are not supported; nothing to edit.
        return Ok(());
    };

    let result = dispatch(&bot, &ctx, &cb, chat_id, target).await;
    if let Err(err) = result {
        tracing::warn!(%err, action = %cb.action, user = user_id, "callback action failed");
        let text = ctx.renderer().error_text(&err);
        let _ =
            navigation::show(&ctx.app, &bot, chat_id, Target::New, View::text(text, None)).await;
    }
    Ok(())
}

async fn dispatch(bot: &Bot, ctx: &Ctx, cb: &Callback, chat_id: i64, target: Target) -> Result<()> {
    match cb.action.as_str() {
        "noop" => Ok(()),
        "menu" | "cat" | "catm" | "mat" | "file" | "latest" | "search" | "spage" | "lang"
        | "lang_set" => user::handle_action(bot, ctx, cb, chat_id, target).await,
        action if action.starts_with("a_") => {
            admin::handle_action(bot, ctx, cb, chat_id, target).await
        }
        _ => navigation::show(
            &ctx.app,
            bot,
            chat_id,
            Target::New,
            View::text(ctx.renderer().t("err.stale"), None),
        )
        .await
        .map_err(tg),
    }
}
