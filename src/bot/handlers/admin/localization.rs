//! Per-locale greeting/footer admin actions and persisted free-input edits.
//!
//! Authorization remains at the shared admin callback/dialog entry points.
//! Previews reuse the normal renderer and navigation stack; this module only
//! maps validated callback operations to the existing localization service.

use telers::prelude::*;

use super::{stale, tg, with_notice};
use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::callback::Callback;
use crate::bot::keyboards::cb;
use crate::bot::navigation::{self, Target, View};
use crate::bot::rendering::{Renderer, rich};
use crate::bot::states::{DialogState, LocalizationEditData};
use crate::config::SUPPORTED_LOCALES;
use crate::error::{AppError, Result};
use crate::services::{self, localization as service};

fn valid_locale(locale: &str) -> Result<()> {
    if SUPPORTED_LOCALES.contains(&locale) {
        Ok(())
    } else {
        Err(stale())
    }
}

fn footer_key(code: &str) -> Option<&'static str> {
    service::FOOTER_FIELDS
        .iter()
        .find_map(|(candidate, key, _)| (*candidate == code).then_some(*key))
}

type LocalizationFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>>;

fn clearing_dialog<'a>(
    app: &'a AppState,
    user_id: i64,
    future: LocalizationFuture<'a>,
) -> LocalizationFuture<'a> {
    Box::pin(async move {
        let state = DialogState::LocalizationEdit.as_str();
        // Locale/field navigation intentionally cancels any edit in this same
        // dialog family, but must never delete a newer unrelated dialog.
        services::dialogs::clear_localization_edit(&app.pool, user_id, &state, None, None).await?;
        future.await
    })
}

/// Dispatch each operation as a separate boxed future. A single async match
/// would reserve stack state for every preview/reset branch on every callback.
pub fn handle_action<'a>(
    bot: &'a Bot,
    ctx: &'a Ctx,
    callback: &'a Callback,
    chat_id: i64,
    target: Target,
) -> LocalizationFuture<'a> {
    let app = &ctx.app;
    let Some(locale) = callback.arg_str(0) else {
        return clearing_dialog(
            app,
            ctx.user.id,
            Box::pin(show_overview(app, bot, ctx, chat_id, target, None)),
        );
    };
    if let Err(err) = valid_locale(locale) {
        return Box::pin(async move { Err(err) });
    }
    let operation = callback.arg_str(1).unwrap_or("view");
    let future: LocalizationFuture<'a> = match operation {
        "view" => Box::pin(show_locale(app, bot, ctx, chat_id, target, locale, None)),
        "ge" => Box::pin(start_edit(
            app,
            bot,
            ctx,
            chat_id,
            target,
            locale,
            service::GREETING,
        )),
        "gp" => Box::pin(preview_greeting(app, bot, ctx, chat_id, target, locale)),
        "gt" => Box::pin(async move {
            toggle(app, locale, service::GREETING_ENABLED, ctx.user.id).await?;
            show_locale(
                app,
                bot,
                ctx,
                chat_id,
                target,
                locale,
                Some(ctx.renderer().t("admin.localization_saved")),
            )
            .await
        }),
        "gr" => Box::pin(confirm_reset(app, bot, ctx, chat_id, target, locale, false)),
        "gry" => Box::pin(reset(app, bot, ctx, chat_id, target, locale, false)),
        "ff" => Box::pin(show_fields(app, bot, ctx, chat_id, target, locale, None)),
        "fe" => {
            let Some(code) = callback.arg_str(2) else {
                return Box::pin(async move { Err(stale()) });
            };
            let Some(key) = footer_key(code) else {
                return Box::pin(async move { Err(stale()) });
            };
            Box::pin(start_edit(app, bot, ctx, chat_id, target, locale, key))
        }
        "fp" => Box::pin(preview_footer(app, bot, ctx, chat_id, target, locale)),
        "ft" => Box::pin(async move {
            toggle(app, locale, service::FOOTER_ENABLED, ctx.user.id).await?;
            show_locale(
                app,
                bot,
                ctx,
                chat_id,
                target,
                locale,
                Some(ctx.renderer().t("admin.localization_saved")),
            )
            .await
        }),
        "fr" => Box::pin(confirm_reset(app, bot, ctx, chat_id, target, locale, true)),
        "fry" => Box::pin(reset(app, bot, ctx, chat_id, target, locale, true)),
        _ => return Box::pin(async move { Err(stale()) }),
    };
    if matches!(operation, "ge" | "fe") {
        // Starting or changing a field replaces the persisted edit payload.
        future
    } else {
        // Back, locale/field navigation, preview and reset all abandon any
        // older free-input edit before showing the destination.
        clearing_dialog(app, ctx.user.id, future)
    }
}

async fn show_overview(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            with_notice(r.localization_view(), notice),
            Some(kb.admin_localization()),
        ),
    )
    .await
    .map_err(tg)
}

async fn show_locale(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
    notice: Option<String>,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            with_notice(r.localization_locale_view(locale), notice),
            Some(kb.admin_localization_locale(locale)),
        ),
    )
    .await
    .map_err(tg)
}

async fn show_fields(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
    notice: Option<String>,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            with_notice(r.footer_fields_view(locale), notice),
            Some(kb.admin_localization_fields(locale)),
        ),
    )
    .await
    .map_err(tg)
}

async fn start_edit(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
    key: &str,
) -> Result<()> {
    let data = LocalizationEditData {
        locale: locale.to_string(),
        key: key.to_string(),
    };
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::LocalizationEdit.as_str(),
        &data,
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let back = if key == service::GREETING {
        cb("a_loc", &[locale])
    } else {
        cb("a_loc", &[locale, "ff"])
    };
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.tf(
                "admin.localization_edit_prompt",
                &[("key", key), ("locale", &locale.to_uppercase())],
            ),
            Some(kb.back_only(back)),
        ),
    )
    .await
    .map_err(tg)
}

async fn toggle(app: &AppState, locale: &str, key: &str, actor: i64) -> Result<()> {
    app.toggle_localization_override(locale, key).await?;
    services::audit::log_lossy(
        &app.pool,
        actor,
        "localization.toggle",
        &format!("{locale}:{key}"),
        "ok",
        "",
    )
    .await;
    Ok(())
}

async fn confirm_reset(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
    footer: bool,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    let locale_upper = locale.to_uppercase();
    let (text, yes) = if footer {
        (
            r.tf("admin.reset_footer_confirm", &[("locale", &locale_upper)]),
            "fry",
        )
    } else {
        (
            r.tf("admin.reset_greeting_confirm", &[("locale", &locale_upper)]),
            "gry",
        )
    };
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            text,
            Some(kb.confirm("a_loc", &[locale, yes], "a_loc", &[locale])),
        ),
    )
    .await
    .map_err(tg)
}

async fn reset(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
    footer: bool,
) -> Result<()> {
    let mut keys = Vec::with_capacity(if footer { 10 } else { 2 });
    if footer {
        keys.push(service::FOOTER_ENABLED);
        keys.extend(service::FOOTER_CONTENT_KEYS);
    } else {
        keys.push(service::GREETING);
        keys.push(service::GREETING_ENABLED);
    }
    app.reset_localization_overrides(locale, &keys).await?;
    services::audit::log_lossy(
        &app.pool,
        ctx.user.id,
        "localization.reset",
        &format!("{locale}:{}", if footer { "footer" } else { "greeting" }),
        "ok",
        "",
    )
    .await;
    show_locale(
        app,
        bot,
        ctx,
        chat_id,
        target,
        locale,
        Some(ctx.renderer().t("admin.localization_reset_done")),
    )
    .await
}

async fn preview_greeting(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
) -> Result<()> {
    let settings = services::settings::view(&app.pool).await?;
    let preview = Renderer::new(&app.locales, locale);
    let heading = preview.tf(
        "admin.greeting_preview",
        &[("locale", &locale.to_uppercase())],
    );
    let text = format!("{heading}\n\n{}", preview.main_menu(&settings));
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::user_text(text, Some(kb.back_only(cb("a_loc", &[locale]))), locale),
    )
    .await
    .map_err(tg)
}

async fn preview_footer(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    locale: &str,
) -> Result<()> {
    let preview = Renderer::new(&app.locales, locale);
    let text = preview.tf(
        "admin.footer_preview",
        &[("locale", &locale.to_uppercase())],
    );
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::user_text(text, Some(kb.back_only(cb("a_loc", &[locale]))), locale)
            .with_rich_footer()
            .with_classic_footer(preview.footer_view()),
    )
    .await
    .map_err(tg)
}

/// Apply free input from the persisted, authorizer-checked dialog.
pub async fn handle_text(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    data: LocalizationEditData,
    text: &str,
) -> Result<()> {
    valid_locale(&data.locale)?;
    if data.key != service::GREETING && !service::FOOTER_CONTENT_KEYS.contains(&data.key.as_str()) {
        return Err(stale());
    }
    let value = if text == "-" && (data.key == service::GREETING || data.key.ends_with("_url")) {
        ""
    } else {
        text
    };
    service::validate_value(&data.locale, &data.key, value)?;
    if value.contains('<') {
        let valid = if data.key == service::GREETING {
            rich::validate_formatting(value)
        } else if data.key.ends_with("_url") {
            false
        } else if data.key.ends_with("_name") {
            rich::validate_inline_no_links(value)
        } else {
            rich::validate_inline(value)
        };
        if !valid {
            return Err(AppError::validation("invalid localization formatting"));
        }
    }

    app.set_localization_override(&data.locale, &data.key, value)
        .await?;
    let state = DialogState::LocalizationEdit.as_str();
    services::dialogs::clear_localization_edit(
        &app.pool,
        ctx.user.id,
        &state,
        Some(data.locale.as_str()),
        Some(data.key.as_str()),
    )
    .await?;
    services::audit::log_lossy(
        &app.pool,
        ctx.user.id,
        "localization.update",
        &format!("{}:{}", data.locale, data.key),
        "ok",
        "",
    )
    .await;
    let notice = Some(ctx.renderer().t("admin.localization_saved"));
    if data.key == service::GREETING {
        show_locale(app, bot, ctx, chat_id, Target::New, &data.locale, notice).await
    } else {
        show_fields(app, bot, ctx, chat_id, Target::New, &data.locale, notice).await
    }
}
