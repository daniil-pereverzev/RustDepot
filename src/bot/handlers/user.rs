//! User-facing handlers: /start, catalog browsing, material cards, file
//! delivery, search, latest, language selection.

use telers::errors::HandlerError;
use telers::prelude::*;

use telers::types::MessageText;

use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::branding;
use crate::bot::callback::Callback;
use crate::bot::keyboards::{CTX_MENU, MAIN_MENU_PAGE_SIZE, cb, ctx_category};
use crate::bot::navigation::{self, Target, View};
use crate::bot::states::{DialogState, SearchData};
use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::materials::MaterialRepo;
use crate::database::repositories::users::UserRepo;
use crate::error::{AppError, Result};
use crate::services::{self, catalog};

use super::tg;

/// /start: reset any dialog and show the main menu.
pub async fn start(
    bot: Bot,
    message: MessageText,
    Extension(app): Extension<AppState>,
) -> HandlerResult<()> {
    let Some(tg_user) = message.from.as_deref() else {
        return Ok(());
    };
    // Rate-limit before any database access (flood protection on commands too).
    if !app.limiter.allow(tg_user.id) {
        return Ok(());
    }
    let Some(ctx) = Ctx::new(&app, tg_user).await.map_err(HandlerError::new)? else {
        return Ok(());
    };
    // A fresh /start leaves any unfinished dialog behind.
    if let Err(err) = services::dialogs::clear(&app.pool, ctx.user.id).await {
        tracing::warn!(%err, "failed to clear dialog on /start");
    }
    let chat_id = message.chat.id();
    if let Err(err) = show_main_menu(&app, &bot, &ctx, chat_id, Target::New, 0).await {
        tracing::warn!(%err, "failed to show main menu");
    }
    Ok(())
}

/// Main menu (banner + name + description + root categories + sections).
pub async fn show_main_menu(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    let settings = ctx.settings().await?;
    // The main menu has its own page size (2 columns x 5 rows), independent
    // of the general page_size setting, so all default model categories fit
    // on one page; the pager appears only when there are more.
    let (categories, page_info) =
        catalog::root_categories(&app.pool, page, MAIN_MENU_PAGE_SIZE).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let markup = kb.main_menu(&settings, &categories, &page_info);
    let text = r.main_menu(&settings);
    // Admin artwork wins; otherwise the embedded PromptDepot banner is used
    // when standard branding is enabled. Rich and classic fallbacks share the
    // same localized footer content but render it in their own format.
    let view = match &settings.banner_file_id {
        Some(banner) => View::user_photo(banner.clone(), text, Some(markup), &ctx.locale),
        None if settings.branding_enabled => {
            View::user_asset(branding::main_menu_asset(), text, Some(markup), &ctx.locale)
        }
        None => View::user_text(text, Some(markup), &ctx.locale),
    }
    .with_rich_footer()
    .with_classic_footer(r.footer_view());
    navigation::show(app, bot, chat_id, target, view)
        .await
        .map_err(tg)
}

/// Dispatch a user callback action.
pub async fn handle_action(
    bot: &Bot,
    ctx: &Ctx,
    cb: &Callback,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let app = &ctx.app;
    match cb.action.as_str() {
        "menu" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_main_menu(app, bot, ctx, chat_id, target, page).await
        }
        "cat" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let subs_page = cb.arg_u32(1).unwrap_or(0);
            let mats_page = cb.arg_u32(2).unwrap_or(0);
            show_category(app, bot, ctx, chat_id, target, id, subs_page, mats_page).await
        }
        "catm" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let subs_page = cb.arg_u32(1).unwrap_or(0);
            let mats_page = cb.arg_u32(2).unwrap_or(0);
            show_category(app, bot, ctx, chat_id, target, id, subs_page, mats_page).await
        }
        "mat" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let ctx_str = cb.arg_str(1).unwrap_or(CTX_MENU);
            show_material_card(app, bot, ctx, chat_id, target, id, ctx_str).await
        }
        "file" => {
            let material_id = cb.arg_i64(0).ok_or_else(stale)?;
            let file_id = cb.arg_i64(1).ok_or_else(stale)?;
            deliver_file(app, bot, ctx, chat_id, material_id, file_id).await
        }
        "latest" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_latest(app, bot, ctx, chat_id, target, page).await
        }
        "search" => start_search(app, bot, ctx, chat_id, target).await,
        "spage" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_search_page(app, bot, ctx, chat_id, target, page).await
        }
        "lang" => {
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::user_text(
                    r.language_view(),
                    Some(kb.language(&ctx.locale)),
                    &ctx.locale,
                ),
            )
            .await
            .map_err(tg)
        }
        "lang_set" => {
            let code = cb.arg_str(0).ok_or_else(stale)?;
            if !crate::config::SUPPORTED_LOCALES.contains(&code) {
                return Err(stale());
            }
            let mut conn = app.pool.acquire().await?;
            UserRepo::set_locale(&mut conn, ctx.user.id, Some(code)).await?;
            drop(conn);
            let new_ctx = Ctx {
                locale: code.to_string(),
                ..ctx.clone()
            };
            show_main_menu(app, bot, &new_ctx, chat_id, target, 0).await
        }
        _ => Err(stale()),
    }
}

fn stale() -> AppError {
    AppError::Validation("stale callback".to_string())
}

/// Category view: subcategories + materials, each paginated.
#[allow(clippy::too_many_arguments)] // flat handler signature keeps call sites explicit
async fn show_category(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    category_id: i64,
    subs_page: u32,
    mats_page: u32,
) -> Result<()> {
    let settings = ctx.settings().await?;
    let mut conn = app.pool.acquire().await?;
    let category = CategoryRepo::get(&mut conn, category_id).await?;
    drop(conn);
    let Some(category) = category else {
        return show_unavailable(app, bot, ctx, chat_id, CTX_MENU).await;
    };
    if category.is_hidden {
        // Hidden categories are not browsable by users, even via stale buttons.
        return show_unavailable(app, bot, ctx, chat_id, CTX_MENU).await;
    }

    let (subs, subs_info) =
        catalog::subcategories(&app.pool, category_id, subs_page, settings.page_size).await?;
    let (mats, mats_info) =
        catalog::category_materials(&app.pool, category_id, mats_page, settings.page_size).await?;
    let breadcrumbs = catalog::breadcrumbs(&app.pool, category_id).await?;

    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = r.category_view(&category, &breadcrumbs, subs_info.total, mats_info.total);
    let markup = kb.category_view(&category, &subs, &subs_info, &mats, &mats_info);
    // Priority: admin category banner → matching embedded category artwork →
    // admin instance banner → text only. Rich navigation changes the banner
    // inside one message; classic photo navigation keeps editMessageMedia.
    let view = if let Some(file_id) = category.banner_file_id.clone() {
        View::user_photo(file_id, text, Some(markup), &ctx.locale)
    } else if settings.branding_enabled
        && let Some(asset) = branding::for_category(&category.name)
    {
        View::user_asset(asset, text, Some(markup), &ctx.locale)
    } else if let Some(file_id) = settings.banner_file_id.clone() {
        View::user_photo(file_id, text, Some(markup), &ctx.locale)
    } else {
        View::user_text(text, Some(markup), &ctx.locale)
    };
    navigation::show(app, bot, chat_id, target, view)
        .await
        .map_err(tg)
}

/// Material card with visibility re-check (protects stale buttons).
async fn show_material_card(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    material_id: i64,
    ctx_str: &str,
) -> Result<()> {
    // Context category (for per-link status override), if any.
    let context_category = ctx_str
        .strip_prefix('c')
        .and_then(|rest| rest.split('_').next())
        .and_then(|id| id.parse::<i64>().ok());

    let card = catalog::material_card(&app.pool, material_id, context_category).await?;
    let Some(card) = card else {
        return show_unavailable(app, bot, ctx, chat_id, ctx_str).await;
    };
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = r.material_card(&card);
    let markup = kb.material_card(&card, ctx_str);
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::user_text(text, Some(markup), &ctx.locale),
    )
    .await
    .map_err(tg)
}

async fn show_unavailable(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    ctx_str: &str,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    let markup = kb.back_only(kb.back_for_ctx(ctx_str));
    navigation::show(
        app,
        bot,
        chat_id,
        Target::New,
        View::user_text(r.material_unavailable(), Some(markup), &ctx.locale),
    )
    .await
    .map_err(tg)
}

/// Deliver a file by `file_id`. The download counter is incremented ONLY
/// after the telegram send succeeded. A "download" means "file sent by the
/// bot", not a confirmed client-side download.
async fn deliver_file(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    material_id: i64,
    file_id: i64,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    // Visibility re-check: hidden/unpublished materials must not be
    // reachable through old buttons.
    if !MaterialRepo::is_visible(&mut conn, material_id).await? {
        drop(conn);
        return show_unavailable(app, bot, ctx, chat_id, CTX_MENU).await;
    }
    let file = MaterialRepo::get_file(&mut conn, file_id).await?;
    let material = MaterialRepo::get(&mut conn, material_id).await?;
    drop(conn);

    let Some(file) = file else {
        return show_unavailable(app, bot, ctx, chat_id, CTX_MENU).await;
    };
    if file.material_id != material_id {
        return Err(AppError::forbidden("file does not belong to material"));
    }

    let caption = material
        .as_ref()
        .map(|m| crate::bot::rendering::escape_html(&m.title));
    navigation::send_file(bot, chat_id, &file.kind, &file.file_id, caption)
        .await
        .map_err(tg)?;

    // Send succeeded: count the download.
    services::materials::record_file_sent(&app.pool, material_id, file.id, ctx.user.id).await?;
    Ok(())
}

async fn show_latest(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    let settings = ctx.settings().await?;
    let (materials, page_info) = catalog::latest(&app.pool, page, settings.page_size).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = r.latest_view(page_info.total);
    let markup = kb.latest(&materials, &page_info);
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::user_text(text, Some(markup), &ctx.locale),
    )
    .await
    .map_err(tg)
}

/// Start the search dialog: the next text message is the query.
async fn start_search(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    services::dialogs::set(
        &app.pool,
        ctx.user.id,
        &DialogState::SearchQuery.as_str(),
        "{}",
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::user_text(
            r.t("search.prompt"),
            Some(kb.back_only(cb("menu", &["0"]))),
            &ctx.locale,
        ),
    )
    .await
    .map_err(tg)
}

/// Show a page of search results for the query stored in the dialog.
pub async fn show_search_results(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    query: &str,
    page: u32,
) -> Result<()> {
    let settings = ctx.settings().await?;
    let (materials, page_info) =
        catalog::search(&app.pool, query, page, settings.page_size).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = r.search_results(query, page_info.total);
    let markup = kb.search_results(&materials, &page_info);
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::user_text(text, Some(markup), &ctx.locale),
    )
    .await
    .map_err(tg)
}

async fn show_search_page(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    let record = services::dialogs::get(&app.pool, ctx.user.id).await?;
    let Some(record) = record else {
        return Err(stale());
    };
    if DialogState::parse(&record.state) != Some(DialogState::SearchResults) {
        return Err(stale());
    }
    let data: SearchData = services::dialogs::parse_data(&record)?;
    show_search_results(app, bot, ctx, chat_id, target, &data.query, page).await
}

/// Build a category context string for material buttons in category views.
pub fn category_ctx(category_id: i64, subs_page: u32, mats_page: u32) -> String {
    ctx_category(category_id, subs_page, mats_page)
}
