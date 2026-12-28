//! Administrative panel handlers: /admin, material wizard, material /
//! category / status / emoji / admin / settings management, stats, audit log.

#[cfg(feature = "importer")]
pub(crate) mod importer;
pub(crate) mod localization;

use telers::errors::HandlerError;
use telers::prelude::*;

use telers::types::MessageText;

use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::callback::Callback;
use crate::bot::keyboards::cb as pack_cb;
use crate::bot::navigation::{self, Target, View};
use crate::bot::states::{
    CategoryBannerData, CategoryEditData, CategoryNewData, CategoryTextField, DialogState,
    EmojiLabelData, IconPickData, IconTarget, IdData, MaterialCatEditData, MaterialEditData,
    MaterialNewData, MaterialStep, MaterialTextField, ReplaceFileData, SettingEditData,
};
use crate::database::repositories::audit::AuditRepo;
use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::statuses::StatusRepo;
use crate::domain::settings::keys as setting_keys;
use crate::domain::{CustomEmoji, Material, MaterialCard, MediaFile, now_unix};
use crate::error::{AppError, Result};
use crate::services::{self, catalog::Page};

use super::tg;

const EMOJI_PAGE_SIZE: i64 = 30;
const AUDIT_PAGE_SIZE: i64 = 15;

/// /admin: open the admin panel (content managers only).
pub async fn admin_command(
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
    let chat_id = message.chat.id();
    if !ctx.user.role.can_manage_content() {
        services::audit::log_lossy(&app.pool, ctx.user.id, "admin.access", "", "denied", "").await;
        let text = ctx.renderer().t("err.not_admin");
        let _ = navigation::show(&app, &bot, chat_id, Target::New, View::text(text, None)).await;
        return Ok(());
    }
    if let Err(err) = show_admin_menu(&app, &bot, &ctx, chat_id, Target::New, None).await {
        tracing::warn!(%err, "failed to show admin menu");
    }
    Ok(())
}

fn stale() -> AppError {
    AppError::Validation("stale callback".to_string())
}

/// Modules section: list every registered module with its state, or open the
/// screen of one module by id. Owner-only (enforced at the entry point).
#[cfg(feature = "importer")]
async fn show_modules(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    cb: &Callback,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    match cb.arg_str(0) {
        None => {
            let statuses = app.modules.statuses().await;
            let r = ctx.renderer();
            let mut text = r.t("admin.modules_title");
            if statuses.is_empty() {
                text.push_str("\n\n");
                text.push_str(&r.t("admin.modules_empty"));
            }
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(text, Some(kb.admin_modules(&statuses))),
            )
            .await
            .map_err(tg)
        }
        Some("importer") => {
            let root = crate::bot::callback::parse("rd.a_imp").ok_or_else(stale)?;
            importer::handle_action(bot, ctx, &root, chat_id, target).await
        }
        Some(_) => Err(stale()),
    }
}

pub async fn show_admin_menu(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    let mut text = r.admin_menu();
    if let Some(notice) = notice {
        text.push_str("\n\n");
        text.push_str(&notice);
    }
    let markup = kb.admin_menu(ctx.user.role.is_owner());
    navigation::show(app, bot, chat_id, target, View::text(text, Some(markup)))
        .await
        .map_err(tg)
}

/// Dispatch an admin callback action. Authorization is enforced at the single
/// callback entry point (handlers/mod.rs::on_callback) which re-checks the
/// caller's DB role on every `a_*` action; free-input dialog messages are
/// re-checked separately in handlers/dialogs.rs::authorize_dialog.
pub async fn handle_action(
    bot: &Bot,
    ctx: &Ctx,
    cb: &Callback,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let app = &ctx.app;
    let actor = ctx.user.id;
    if cb.action == "a_loc" {
        return localization::handle_action(bot, ctx, cb, chat_id, target).await;
    }
    #[cfg(feature = "importer")]
    if cb.action == "a_imp" {
        return importer::handle_action(bot, ctx, cb, chat_id, target).await;
    }
    #[cfg(feature = "importer")]
    if cb.action == "a_mods" {
        return show_modules(app, bot, ctx, cb, chat_id, target).await;
    }
    match cb.action.as_str() {
        "a_menu" => show_admin_menu(app, bot, ctx, chat_id, target, None).await,

        // ----- material wizard -----
        "a_mnew" => {
            let data = MaterialNewData::new();
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialNew.as_str(),
                &data,
            )
            .await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mcat" => {
            let category_id = cb.arg_i64(0).ok_or_else(stale)?;
            let mut data = load_wizard(app, actor).await?;
            toggle(&mut data.draft.category_ids, category_id);
            save_wizard(app, actor, &data).await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mcat_done" => {
            let mut data = load_wizard(app, actor).await?;
            if data.draft.category_ids.is_empty() {
                return show_wizard_step(
                    app,
                    bot,
                    ctx,
                    chat_id,
                    target,
                    &data,
                    Some(ctx.renderer().t("dialog.material.need_category")),
                )
                .await;
            }
            data.step = MaterialStep::Files;
            save_wizard(app, actor, &data).await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mfiles_done" => {
            let mut data = load_wizard(app, actor).await?;
            if data.draft.files.is_empty() {
                return show_wizard_step(
                    app,
                    bot,
                    ctx,
                    chat_id,
                    target,
                    &data,
                    Some(ctx.renderer().t("dialog.material.need_file")),
                )
                .await;
            }
            data.step = MaterialStep::Title;
            save_wizard(app, actor, &data).await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mstatus" => {
            let status_id = cb.arg_i64(0).ok_or_else(stale)?;
            let mut data = load_wizard(app, actor).await?;
            data.draft.status_id = if status_id == 0 {
                None
            } else {
                Some(status_id)
            };
            data.step = MaterialStep::Tags;
            save_wizard(app, actor, &data).await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mskip" => {
            let mut data = load_wizard(app, actor).await?;
            match data.step {
                MaterialStep::Version => {
                    data.draft.version = None;
                    data.step = MaterialStep::Status;
                }
                MaterialStep::Tags => {
                    data.draft.tags = Vec::new();
                    data.step = MaterialStep::Preview;
                }
                _ => return Err(stale()),
            }
            save_wizard(app, actor, &data).await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mback" => {
            let mut data = load_wizard(app, actor).await?;
            data.step = data.step.prev().unwrap_or(MaterialStep::Categories);
            save_wizard(app, actor, &data).await?;
            show_wizard_step(app, bot, ctx, chat_id, target, &data, None).await
        }
        "a_mcancel" => {
            services::dialogs::clear(&app.pool, actor).await?;
            show_admin_menu(
                app,
                bot,
                ctx,
                chat_id,
                target,
                Some(ctx.renderer().t("dialog.cancelled")),
            )
            .await
        }
        "a_mconfirm" => {
            let data = load_wizard(app, actor).await?;
            let material = services::materials::create(&app.pool, actor, &data.draft).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            match services::materials::publish(&app.pool, actor, material.id).await {
                Ok(()) => {
                    let notice = ctx.renderer().tf(
                        "dialog.material.created",
                        &[("id", &material.id.to_string())],
                    );
                    show_admin_material(
                        app,
                        bot,
                        ctx,
                        chat_id,
                        Target::New,
                        material.id,
                        Some(notice),
                    )
                    .await
                }
                Err(err) => {
                    tracing::warn!(%err, "publish after create failed");
                    let notice = ctx.renderer().tf(
                        "dialog.material.created_unpublished",
                        &[("id", &material.id.to_string())],
                    );
                    show_admin_material(
                        app,
                        bot,
                        ctx,
                        chat_id,
                        Target::New,
                        material.id,
                        Some(notice),
                    )
                    .await
                }
            }
        }

        // ----- material management -----
        "a_mats" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_admin_materials(app, bot, ctx, chat_id, target, page).await
        }
        "a_mat" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            show_admin_material(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_medit" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let field = match cb.arg_str(1) {
                Some("title") => MaterialTextField::Title,
                Some("description") => MaterialTextField::Description,
                Some("version") => MaterialTextField::Version,
                Some("tags") => MaterialTextField::Tags,
                _ => return Err(stale()),
            };
            let data = MaterialEditData {
                material_id: id,
                field,
            };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialEditText.as_str(),
                &data,
            )
            .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let prompt = match field {
                MaterialTextField::Title => r.t("dialog.edit_title"),
                MaterialTextField::Description => r.t("dialog.edit_description"),
                MaterialTextField::Version => r.t("dialog.edit_version"),
                MaterialTextField::Tags => r.t("dialog.edit_tags"),
            };
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(prompt, Some(kb.back_only(pack_cb("a_mat", &[&id_str])))),
            )
            .await
            .map_err(tg)
        }
        "a_mpickstatus" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let statuses = services::statuses::list(&app.pool).await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("admin.choose_status"),
                    Some(kb.material_status_picker(&statuses, id)),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_msetstatus" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let status_id = cb.arg_i64(1).ok_or_else(stale)?;
            services::materials::set_status(
                &app.pool,
                actor,
                id,
                if status_id == 0 {
                    None
                } else {
                    Some(status_id)
                },
            )
            .await?;
            show_admin_material(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_mpickcats" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let full = services::materials::get_full(&app.pool, id).await?;
            let data = MaterialCatEditData {
                material_id: id,
                selected: full.category_ids,
            };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialEditCategories.as_str(),
                &data,
            )
            .await?;
            show_category_toggle(app, bot, ctx, chat_id, target, &data).await
        }
        "a_msetcat" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let category_id = cb.arg_i64(1).ok_or_else(stale)?;
            let mut data = load_cat_edit(app, actor).await?;
            if data.material_id != id {
                return Err(stale());
            }
            toggle(&mut data.selected, category_id);
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialEditCategories.as_str(),
                &data,
            )
            .await?;
            show_category_toggle(app, bot, ctx, chat_id, target, &data).await
        }
        "a_msetcat_done" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let data = load_cat_edit(app, actor).await?;
            if data.material_id != id {
                return Err(stale());
            }
            services::materials::set_categories(&app.pool, actor, id, &data.selected).await?;
            services::dialogs::clear(&app.pool, actor).await?;
            show_admin_material(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_mpub" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::materials::publish(&app.pool, actor, id).await?;
            show_admin_material(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_mhide" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::materials::unpublish(&app.pool, actor, id).await?;
            show_admin_material(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_mdel" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let full = services::materials::get_full(&app.pool, id).await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.confirm_delete_material(&full.material.title),
                    Some(kb.confirm("a_mdel_yes", &[&id_str], "a_mat", &[&id_str])),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_mdel_yes" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::materials::delete(&app.pool, actor, id).await?;
            show_admin_materials(app, bot, ctx, chat_id, target, 0).await
        }
        "a_mfile_add" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let data = IdData { id };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialAddFile.as_str(),
                &data,
            )
            .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.file_add_prompt"),
                    Some(kb.back_only(pack_cb("a_mat", &[&id_str]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_mfile_del" => {
            let material_id = cb.arg_i64(0).ok_or_else(stale)?;
            let file_id = cb.arg_i64(1).ok_or_else(stale)?;
            let mut conn = app.pool.acquire().await?;
            let file = crate::database::repositories::materials::MaterialRepo::get_file(
                &mut conn, file_id,
            )
            .await?;
            drop(conn);
            let Some(file) = file else {
                return Err(stale());
            };
            if file.material_id != material_id {
                return Err(stale());
            }
            let r = ctx.renderer();
            let kb = ctx.kb();
            let name = file.file_name.as_deref().unwrap_or("file");
            let mid = material_id.to_string();
            let fid = file_id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.confirm_file_delete(name),
                    Some(kb.confirm("a_mfile_del_yes", &[&mid, &fid], "a_mat", &[&mid])),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_mfile_del_yes" => {
            let material_id = cb.arg_i64(0).ok_or_else(stale)?;
            let file_id = cb.arg_i64(1).ok_or_else(stale)?;
            services::materials::remove_file(&app.pool, actor, material_id, file_id).await?;
            show_admin_material(app, bot, ctx, chat_id, target, material_id, None).await
        }
        "a_mfile_rep" => {
            let material_id = cb.arg_i64(0).ok_or_else(stale)?;
            let file_id = cb.arg_i64(1).ok_or_else(stale)?;
            let mut conn = app.pool.acquire().await?;
            let file = crate::database::repositories::materials::MaterialRepo::get_file(
                &mut conn, file_id,
            )
            .await?;
            drop(conn);
            let Some(file) = file else {
                return Err(stale());
            };
            if file.material_id != material_id {
                return Err(stale());
            }
            let data = ReplaceFileData {
                material_id,
                file_id,
            };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::MaterialReplaceFile.as_str(),
                &data,
            )
            .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let mid = material_id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.file_replace_prompt"),
                    Some(kb.back_only(pack_cb("a_mat", &[&mid]))),
                ),
            )
            .await
            .map_err(tg)
        }

        // ----- categories -----
        "a_cats" => show_admin_categories(app, bot, ctx, chat_id, target).await,
        "a_cat" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            show_admin_category(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_cnew" => start_category_new(app, bot, ctx, chat_id, target, None).await,
        "a_cnewsub" => {
            let parent_id = cb.arg_i64(0).ok_or_else(stale)?;
            start_category_new(app, bot, ctx, chat_id, target, Some(parent_id)).await
        }
        "a_cedit" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let field = match cb.arg_str(1) {
                Some("name") => CategoryTextField::Name,
                Some("description") => CategoryTextField::Description,
                _ => return Err(stale()),
            };
            let data = CategoryEditData {
                category_id: id,
                field,
            };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::CategoryEditText.as_str(),
                &data,
            )
            .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let prompt = match field {
                CategoryTextField::Name => r.t("dialog.edit_category_name"),
                CategoryTextField::Description => r.t("dialog.edit_category_description"),
            };
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(prompt, Some(kb.back_only(pack_cb("a_cat", &[&id_str])))),
            )
            .await
            .map_err(tg)
        }
        "a_cparent" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let mut conn = app.pool.acquire().await?;
            let categories = CategoryRepo::list_all(&mut conn).await?;
            drop(conn);
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("admin.choose_parent"),
                    Some(kb.parent_picker(&categories, id)),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_csetparent" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let parent = cb.arg_i64(1).ok_or_else(stale)?;
            services::categories::move_to(
                &app.pool,
                actor,
                id,
                if parent == 0 { None } else { Some(parent) },
            )
            .await?;
            show_admin_category(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_cicon" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            start_icon_pick(app, bot, ctx, chat_id, target, IconTarget::Category(id)).await
        }
        "a_cbanner" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let mut conn = app.pool.acquire().await?;
            CategoryRepo::require(&mut conn, id).await?;
            drop(conn);
            let data = CategoryBannerData { category_id: id };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::CategoryBannerUpload.as_str(),
                &data,
            )
            .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.category_banner_prompt"),
                    Some(kb.back_only(pack_cb("a_cat", &[&id_str]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_cbanner_clear" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::categories::set_banner(&app.pool, actor, id, None).await?;
            show_admin_category(
                app,
                bot,
                ctx,
                chat_id,
                target,
                id,
                Some(ctx.renderer().t("admin.banner_cleared")),
            )
            .await
        }
        "a_cup" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::categories::reorder(&app.pool, actor, id, services::MoveDirection::Up)
                .await?;
            show_admin_category(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_cdown" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::categories::reorder(&app.pool, actor, id, services::MoveDirection::Down)
                .await?;
            show_admin_category(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_chide" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::categories::set_hidden(&app.pool, actor, id, true).await?;
            show_admin_category(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_cshow" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::categories::set_hidden(&app.pool, actor, id, false).await?;
            show_admin_category(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_cdel" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let preview = services::categories::delete_preview(&app.pool, id).await?;
            let mut conn = app.pool.acquire().await?;
            let category = CategoryRepo::require(&mut conn, id).await?;
            drop(conn);
            let r = ctx.renderer();
            let kb = ctx.kb();
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.confirm_delete_category(
                        &category.name,
                        preview.children,
                        preview.material_links,
                    ),
                    Some(kb.confirm("a_cdel_yes", &[&id_str], "a_cat", &[&id_str])),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_cdel_yes" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::categories::delete(&app.pool, actor, id, true).await?;
            show_admin_categories(app, bot, ctx, chat_id, target).await
        }

        // ----- statuses -----
        "a_statuses" => show_admin_statuses(app, bot, ctx, chat_id, target).await,
        "a_snew" => {
            services::dialogs::set(&app.pool, actor, &DialogState::StatusNew.as_str(), "{}")
                .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.new_status_name"),
                    Some(kb.back_only(pack_cb("a_statuses", &[]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_status" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            show_admin_status(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_srename" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let data = IdData { id };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::StatusRename.as_str(),
                &data,
            )
            .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.rename_status"),
                    Some(kb.back_only(pack_cb("a_status", &[&id_str]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_sicon" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            start_icon_pick(app, bot, ctx, chat_id, target, IconTarget::Status(id)).await
        }
        "a_sdel" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            let mut conn = app.pool.acquire().await?;
            let status = StatusRepo::require(&mut conn, id).await?;
            let usage = StatusRepo::count_usage(&mut conn, id).await?;
            drop(conn);
            let r = ctx.renderer();
            let kb = ctx.kb();
            let id_str = id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.confirm_delete_status(&status.name, usage),
                    Some(kb.confirm("a_sdel_yes", &[&id_str], "a_status", &[&id_str])),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_sdel_yes" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::statuses::delete(&app.pool, actor, id, true).await?;
            show_admin_statuses(app, bot, ctx, chat_id, target).await
        }
        "a_sup" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::statuses::reorder(&app.pool, actor, id, services::MoveDirection::Up).await?;
            show_admin_status(app, bot, ctx, chat_id, target, id, None).await
        }
        "a_sdown" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            services::statuses::reorder(&app.pool, actor, id, services::MoveDirection::Down)
                .await?;
            show_admin_status(app, bot, ctx, chat_id, target, id, None).await
        }

        // ----- per-category status overrides -----
        "a_mlinkstatus" => {
            let id = cb.arg_i64(0).ok_or_else(stale)?;
            show_link_status_list(app, bot, ctx, chat_id, target, id).await
        }
        "a_mlinks" => {
            let material_id = cb.arg_i64(0).ok_or_else(stale)?;
            let category_id = cb.arg_i64(1).ok_or_else(stale)?;
            // The link must exist.
            let mut conn = app.pool.acquire().await?;
            let links = crate::database::repositories::materials::MaterialRepo::list_links(
                &mut conn,
                material_id,
            )
            .await?;
            drop(conn);
            if !links.iter().any(|l| l.category_id == category_id) {
                return Err(stale());
            }
            let statuses = services::statuses::list(&app.pool).await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("admin.choose_status"),
                    Some(kb.link_status_picker(&statuses, material_id, category_id)),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_msetlinkstatus" => {
            let material_id = cb.arg_i64(0).ok_or_else(stale)?;
            let category_id = cb.arg_i64(1).ok_or_else(stale)?;
            let status_id = cb.arg_i64(2).ok_or_else(stale)?;
            services::materials::set_link_status(
                &app.pool,
                actor,
                material_id,
                category_id,
                if status_id == 0 {
                    None
                } else {
                    Some(status_id)
                },
            )
            .await?;
            show_link_status_list(app, bot, ctx, chat_id, target, material_id).await
        }

        // ----- custom emoji -----
        "a_emoji" => show_emoji_home(app, bot, ctx, chat_id, target).await,
        "a_eimport" => {
            services::dialogs::set(&app.pool, actor, &DialogState::EmojiImport.as_str(), "{}")
                .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.emoji_import_prompt"),
                    Some(kb.back_only(pack_cb("a_emoji", &[]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_elist" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_emoji_list(app, bot, ctx, chat_id, target, page).await
        }
        "a_eitem" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            show_emoji_item(app, bot, ctx, chat_id, target, index, None).await
        }
        "a_elabel" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            let data = EmojiLabelData { index };
            services::dialogs::set_data(&app.pool, actor, &DialogState::EmojiLabel.as_str(), &data)
                .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let idx = index.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.emoji_label_prompt"),
                    Some(kb.back_only(pack_cb("a_eitem", &[&idx]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_eassign_cat" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            let mut conn = app.pool.acquire().await?;
            let categories = CategoryRepo::list_all(&mut conn).await?;
            drop(conn);
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("admin.pick_category"),
                    Some(kb.assign_category_picker(&categories, index)),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_eassign_cat_set" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            let category_id = cb.arg_i64(1).ok_or_else(stale)?;
            let emoji = emoji_at(app, index).await?.ok_or_else(stale)?;
            services::emoji::assign_category_icon(
                &app.pool,
                actor,
                category_id,
                Some(&emoji.custom_emoji_id),
            )
            .await?;
            show_emoji_item(
                app,
                bot,
                ctx,
                chat_id,
                target,
                index,
                Some(ctx.renderer().t("dialog.icon_assigned")),
            )
            .await
        }
        "a_eassign_status" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            let statuses = services::statuses::list(&app.pool).await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("admin.pick_status"),
                    Some(kb.assign_status_picker(&statuses, index)),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_eassign_status_set" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            let status_id = cb.arg_i64(1).ok_or_else(stale)?;
            let emoji = emoji_at(app, index).await?.ok_or_else(stale)?;
            services::emoji::assign_status_icon(
                &app.pool,
                actor,
                status_id,
                Some(&emoji.custom_emoji_id),
            )
            .await?;
            show_emoji_item(
                app,
                bot,
                ctx,
                chat_id,
                target,
                index,
                Some(ctx.renderer().t("dialog.icon_assigned")),
            )
            .await
        }

        // ----- icon picker dialog -----
        "a_ipage" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_icon_picker(app, bot, ctx, chat_id, target, page).await
        }
        "a_ipick" => {
            let index = cb.arg_usize(0).ok_or_else(stale)?;
            apply_icon_choice(app, bot, ctx, chat_id, target, Some(index)).await
        }
        "a_iclear" => apply_icon_choice(app, bot, ctx, chat_id, target, None).await,
        "a_icancel" => {
            services::dialogs::clear(&app.pool, actor).await?;
            show_admin_menu(app, bot, ctx, chat_id, target, None).await
        }

        // ----- administrators (owner only) -----
        "a_admins" => show_admins(app, bot, ctx, chat_id, target).await,
        "a_aadd" => {
            services::dialogs::set(&app.pool, actor, &DialogState::AdminAdd.as_str(), "{}").await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.admin_add_prompt"),
                    Some(kb.back_only(pack_cb("a_admins", &[]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_adel" => {
            let user_id = cb.arg_i64(0).ok_or_else(stale)?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            let uid = user_id.to_string();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.confirm_remove_admin(user_id),
                    Some(kb.confirm("a_adel_yes", &[&uid], "a_admins", &[])),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_adel_yes" => {
            let user_id = cb.arg_i64(0).ok_or_else(stale)?;
            services::admins::remove_admin(&app.pool, actor, user_id).await?;
            show_admins(app, bot, ctx, chat_id, target).await
        }

        // ----- stats / audit / settings -----
        "a_stats" => show_stats(app, bot, ctx, chat_id, target).await,
        "a_audit" => {
            let page = cb.arg_u32(0).unwrap_or(0);
            show_audit(app, bot, ctx, chat_id, target, page).await
        }
        "a_settings" => show_settings(app, bot, ctx, chat_id, target).await,
        "a_set" => {
            let key = cb.arg_str(0).ok_or_else(stale)?;
            if ![
                setting_keys::BOT_NAME,
                setting_keys::PAGE_SIZE,
                setting_keys::DEFAULT_LOCALE,
            ]
            .contains(&key)
            {
                return Err(stale());
            }
            let data = SettingEditData {
                key: key.to_string(),
            };
            services::dialogs::set_data(
                &app.pool,
                actor,
                &DialogState::SettingEdit.as_str(),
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
                    r.tf("dialog.setting_prompt", &[("key", key)]),
                    Some(kb.back_only(pack_cb("a_settings", &[]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_banner" => {
            services::dialogs::set(&app.pool, actor, &DialogState::BannerUpload.as_str(), "{}")
                .await?;
            let r = ctx.renderer();
            let kb = ctx.kb();
            navigation::show(
                app,
                bot,
                chat_id,
                target,
                View::text(
                    r.t("dialog.banner_prompt"),
                    Some(kb.back_only(pack_cb("a_settings", &[]))),
                ),
            )
            .await
            .map_err(tg)
        }
        "a_banner_clear" => {
            services::settings::set(&app.pool, setting_keys::BANNER_FILE_ID, "").await?;
            services::audit::log_lossy(&app.pool, actor, "settings.banner_clear", "", "ok", "")
                .await;
            show_settings(app, bot, ctx, chat_id, target).await
        }
        "a_toggle" => {
            let settings = ctx.settings().await?;
            let (key, enabled) = match cb.arg_str(0) {
                Some("rich") => (setting_keys::RICH_MENU_ENABLED, settings.rich_menu_enabled),
                Some("title") => (
                    setting_keys::MENU_TITLE_ENABLED,
                    settings.menu_title_enabled,
                ),
                Some("branding") => (setting_keys::BRANDING_ENABLED, settings.branding_enabled),
                _ => return Err(stale()),
            };
            let value = if enabled { "0" } else { "1" };
            services::settings::set(&app.pool, key, value).await?;
            if key == setting_keys::RICH_MENU_ENABLED {
                app.set_rich_messages_runtime(value == "1");
            }
            services::audit::log_lossy(&app.pool, actor, "settings.toggle", key, "ok", "").await;
            show_settings(app, bot, ctx, chat_id, target).await
        }
        "a_section" => {
            let name = cb.arg_str(0).ok_or_else(stale)?;
            let settings = ctx.settings().await?;
            let mut sections = settings.sections.clone();
            match name {
                "search" => sections.search = !sections.search,
                "latest" => sections.latest = !sections.latest,
                "language" => sections.language = !sections.language,
                _ => return Err(stale()),
            }
            services::settings::set(&app.pool, setting_keys::SECTIONS, &sections.to_json()).await?;
            services::audit::log_lossy(&app.pool, actor, "settings.section_toggle", name, "ok", "")
                .await;
            show_settings(app, bot, ctx, chat_id, target).await
        }

        _ => Err(stale()),
    }
}

fn toggle(list: &mut Vec<i64>, id: i64) {
    if let Some(pos) = list.iter().position(|x| *x == id) {
        list.remove(pos);
    } else {
        list.push(id);
    }
}

// ----- wizard helpers -----

async fn load_wizard(app: &AppState, user_id: i64) -> Result<MaterialNewData> {
    let record = services::dialogs::get(&app.pool, user_id)
        .await?
        .ok_or_else(stale)?;
    if DialogState::parse(&record.state) != Some(DialogState::MaterialNew) {
        return Err(stale());
    }
    services::dialogs::parse_data(&record)
}

async fn save_wizard(app: &AppState, user_id: i64, data: &MaterialNewData) -> Result<()> {
    services::dialogs::set_data(&app.pool, user_id, &DialogState::MaterialNew.as_str(), data).await
}

async fn load_cat_edit(app: &AppState, user_id: i64) -> Result<MaterialCatEditData> {
    let record = services::dialogs::get(&app.pool, user_id)
        .await?
        .ok_or_else(stale)?;
    if DialogState::parse(&record.state) != Some(DialogState::MaterialEditCategories) {
        return Err(stale());
    }
    services::dialogs::parse_data(&record)
}

/// Render the current wizard step.
pub async fn show_wizard_step(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    data: &MaterialNewData,
    notice: Option<String>,
) -> Result<()> {
    let r = ctx.renderer();
    let kb = ctx.kb();
    let draft = &data.draft;

    let (prompt_key, markup) = match data.step {
        MaterialStep::Categories => {
            let mut conn = app.pool.acquire().await?;
            let categories = CategoryRepo::list_all(&mut conn).await?;
            drop(conn);
            let mut text = r.t("dialog.material.categories_prompt");
            text.push('\n');
            text.push_str(&r.tf(
                "dialog.material.selected",
                &[("count", &draft.category_ids.len().to_string())],
            ));
            let markup = kb.wizard_category_picker(&categories, &draft.category_ids);
            let text = with_notice(text, notice);
            return navigation::show(app, bot, chat_id, target, View::text(text, Some(markup)))
                .await
                .map_err(tg);
        }
        MaterialStep::Files => {
            let mut text = r.t("dialog.material.files_prompt");
            text.push('\n');
            text.push_str(&r.tf(
                "dialog.material.files_added",
                &[("count", &draft.files.len().to_string())],
            ));
            (with_notice(text, notice), kb.wizard_files_step())
        }
        MaterialStep::Title => (
            with_notice(r.t("dialog.material.title_prompt"), notice),
            kb.wizard_text_step(false),
        ),
        MaterialStep::Description => (
            with_notice(r.t("dialog.material.description_prompt"), notice),
            kb.wizard_text_step(false),
        ),
        MaterialStep::Version => (
            with_notice(r.t("dialog.material.version_prompt"), notice),
            kb.wizard_text_step(true),
        ),
        MaterialStep::Status => {
            let statuses = services::statuses::list(&app.pool).await?;
            (
                with_notice(r.t("dialog.material.status_prompt"), notice),
                kb.wizard_status_picker(&statuses),
            )
        }
        MaterialStep::Tags => (
            with_notice(r.t("dialog.material.tags_prompt"), notice),
            kb.wizard_text_step(true),
        ),
        MaterialStep::Preview => {
            let card = preview_card(app, draft).await?;
            let mut text = r.t("dialog.material.preview_prompt");
            text.push_str("\n\n");
            text.push_str(&r.material_card(&card));
            (with_notice(text, notice), kb.wizard_preview())
        }
    };

    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(prompt_key, Some(markup)),
    )
    .await
    .map_err(tg)
}

fn with_notice(mut text: String, notice: Option<String>) -> String {
    if let Some(notice) = notice {
        text = format!("{notice}\n\n{text}");
    }
    text
}

/// Build a display-only card from a draft (for the wizard preview).
async fn preview_card(
    app: &AppState,
    draft: &crate::services::materials::MaterialDraft,
) -> Result<MaterialCard> {
    let now = now_unix();
    let mut conn = app.pool.acquire().await?;
    let mut category_names = Vec::new();
    for id in &draft.category_ids {
        if let Ok(category) = CategoryRepo::require(&mut conn, *id).await {
            category_names.push(category.name);
        }
    }
    let (status_name, status_icon) = match draft.status_id {
        Some(id) => match StatusRepo::get(&mut conn, id).await? {
            Some(status) => (Some(status.name), status.icon_emoji_id),
            None => (None, None),
        },
        None => (None, None),
    };
    drop(conn);
    Ok(MaterialCard {
        material: Material {
            id: 0,
            title: draft.title.clone().unwrap_or_default(),
            description: draft.description.clone().unwrap_or_default(),
            version: draft.version.clone(),
            status_id: draft.status_id,
            is_published: false,
            published_at: None,
            downloads: 0,
            search_index: String::new(),
            created_at: now,
            updated_at: now,
        },
        status_name,
        status_icon,
        category_names,
        tag_names: draft.tags.clone(),
        files: draft
            .files
            .iter()
            .enumerate()
            .map(|(idx, f)| MediaFile {
                id: 0,
                material_id: 0,
                file_id: f.file_id.clone(),
                file_unique_id: f.file_unique_id.clone(),
                file_name: f.file_name.clone(),
                mime_type: f.mime_type.clone(),
                size_bytes: f.size_bytes,
                kind: f.kind.clone(),
                position: idx as i64,
                created_at: now,
            })
            .collect(),
    })
}

// ----- material views -----

async fn show_admin_materials(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    let settings = ctx.settings().await?;
    let (materials, page_info) =
        services::materials::admin_list(&app.pool, None, None, page, settings.page_size).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = r.admin_materials_view(&page_info);
    let markup = kb.admin_materials(&materials, &page_info);
    navigation::show(app, bot, chat_id, target, View::text(text, Some(markup)))
        .await
        .map_err(tg)
}

pub async fn show_admin_material(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    material_id: i64,
    notice: Option<String>,
) -> Result<()> {
    let full = services::materials::get_full(&app.pool, material_id).await?;
    let status_name = match full.material.status_id {
        Some(id) => {
            let mut conn = app.pool.acquire().await?;
            let name = StatusRepo::get(&mut conn, id).await?.map(|s| s.name);
            drop(conn);
            name
        }
        None => None,
    };
    let r = ctx.renderer();
    let kb = ctx.kb();
    let mut text = r.material_admin_card(&full, status_name.as_deref());
    if let Some(notice) = notice {
        text = format!("{notice}\n\n{text}");
    }
    let markup = kb.admin_material_card(&full);
    navigation::show(app, bot, chat_id, target, View::text(text, Some(markup)))
        .await
        .map_err(tg)
}

async fn show_category_toggle(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    data: &MaterialCatEditData,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let categories = CategoryRepo::list_all(&mut conn).await?;
    drop(conn);
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.t("admin.choose_categories"),
            Some(kb.material_category_picker(&categories, data.material_id, &data.selected)),
        ),
    )
    .await
    .map_err(tg)
}

// ----- category views -----

async fn show_admin_categories(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let views = services::categories::admin_list(&app.pool).await?;
    let names: std::collections::HashMap<i64, String> =
        views.iter().map(|v| (v.id, v.name.clone())).collect();
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.admin_categories_view(),
            Some(kb.admin_categories(&views, &names)),
        ),
    )
    .await
    .map_err(tg)
}

pub async fn show_admin_category(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    category_id: i64,
    notice: Option<String>,
) -> Result<()> {
    let views = services::categories::admin_list(&app.pool).await?;
    let view = views
        .iter()
        .find(|v| v.id == category_id)
        .ok_or_else(|| AppError::not_found(format!("category {category_id}")))?;
    let parent_name = view
        .parent_id
        .and_then(|p| views.iter().find(|v| v.id == p))
        .map(|v| v.name.clone())
        .unwrap_or_else(|| ctx.renderer().t("admin.no_parent"));
    let r = ctx.renderer();
    let kb = ctx.kb();
    let mut text = r.category_admin_card(view, &parent_name);
    if let Some(notice) = notice {
        text = format!("{notice}\n\n{text}");
    }
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.admin_category_card(view))),
    )
    .await
    .map_err(tg)
}

async fn start_category_new(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    parent_id: Option<i64>,
) -> Result<()> {
    let data = CategoryNewData { parent_id };
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::CategoryNew.as_str(),
        &data,
    )
    .await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let back = match parent_id {
        Some(id) => pack_cb("a_cat", &[&id.to_string()]),
        None => pack_cb("a_cats", &[]),
    };
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(r.t("dialog.new_category_name"), Some(kb.back_only(back))),
    )
    .await
    .map_err(tg)
}

// ----- status views -----

async fn show_admin_statuses(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let statuses = services::statuses::list(&app.pool).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(r.admin_statuses_view(), Some(kb.admin_statuses(&statuses))),
    )
    .await
    .map_err(tg)
}

pub async fn show_admin_status(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    status_id: i64,
    notice: Option<String>,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let status = StatusRepo::require(&mut conn, status_id).await?;
    let usage = StatusRepo::count_usage(&mut conn, status_id).await?;
    drop(conn);
    let r = ctx.renderer();
    let kb = ctx.kb();
    let mut text = r.admin_status_card_view(&status, usage);
    if let Some(notice) = notice {
        text = format!("{notice}\n\n{text}");
    }
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.admin_status_card(&status))),
    )
    .await
    .map_err(tg)
}

// ----- emoji views -----

async fn emoji_at(app: &AppState, index: usize) -> Result<Option<CustomEmoji>> {
    let list = services::emoji::list(&app.pool).await?;
    Ok(list.get(index).cloned())
}

async fn show_emoji_home(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let count = crate::database::repositories::emoji::EmojiRepo::count(&mut conn).await?;
    drop(conn);
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.admin_emoji_home_view(count),
            Some(kb.admin_emoji_home(count)),
        ),
    )
    .await
    .map_err(tg)
}

async fn show_emoji_list(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    let all = services::emoji::list(&app.pool).await?;
    let total = all.len() as i64;
    let page_info = Page::new(page, EMOJI_PAGE_SIZE, total);
    let offset = page_info.offset() as usize;
    let slice: Vec<CustomEmoji> = all
        .into_iter()
        .skip(offset)
        .take(EMOJI_PAGE_SIZE as usize)
        .collect();
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = if total == 0 {
        r.t("admin.emoji_empty")
    } else {
        r.admin_emoji_list_view(&page_info)
    };
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.admin_emoji_list(&slice, &page_info, offset))),
    )
    .await
    .map_err(tg)
}

async fn show_emoji_item(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    index: usize,
    notice: Option<String>,
) -> Result<()> {
    let emoji = emoji_at(app, index).await?.ok_or_else(stale)?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    let mut text = r.emoji_item_view(&emoji);
    if let Some(notice) = notice {
        text = format!("{notice}\n\n{text}");
    }
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.admin_emoji_item(index))),
    )
    .await
    .map_err(tg)
}

async fn start_icon_pick(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    icon_target: IconTarget,
) -> Result<()> {
    let data = IconPickData {
        target: icon_target,
    };
    services::dialogs::set_data(
        &app.pool,
        ctx.user.id,
        &DialogState::IconPick.as_str(),
        &data,
    )
    .await?;
    show_icon_picker(app, bot, ctx, chat_id, target, 0).await
}

async fn show_icon_picker(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    // The dialog must be an active icon pick.
    let record = services::dialogs::get(&app.pool, ctx.user.id)
        .await?
        .ok_or_else(stale)?;
    if DialogState::parse(&record.state) != Some(DialogState::IconPick) {
        return Err(stale());
    }
    let all = services::emoji::list(&app.pool).await?;
    let total = all.len() as i64;
    let page_info = Page::new(page, EMOJI_PAGE_SIZE, total);
    let offset = page_info.offset() as usize;
    let slice: Vec<CustomEmoji> = all
        .into_iter()
        .skip(offset)
        .take(EMOJI_PAGE_SIZE as usize)
        .collect();
    let r = ctx.renderer();
    let kb = ctx.kb();
    let text = if total == 0 {
        r.t("admin.emoji_empty")
    } else {
        r.t("dialog.icon_pick_prompt")
    };
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.icon_picker(&slice, &page_info, offset))),
    )
    .await
    .map_err(tg)
}

async fn apply_icon_choice(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    index: Option<usize>,
) -> Result<()> {
    let record = services::dialogs::get(&app.pool, ctx.user.id)
        .await?
        .ok_or_else(stale)?;
    if DialogState::parse(&record.state) != Some(DialogState::IconPick) {
        return Err(stale());
    }
    let emoji_id: Option<String> = match index {
        Some(index) => Some(
            emoji_at(app, index)
                .await?
                .ok_or_else(stale)?
                .custom_emoji_id,
        ),
        None => None,
    };
    apply_icon_id(app, bot, ctx, chat_id, target, emoji_id).await
}

/// Apply an icon choice given the custom emoji id directly. Used both by the
/// picker buttons (id resolved from the registry index) and by assigning an
/// icon when the admin sends a custom emoji straight into the chat (id taken
/// from the message entities, guaranteed genuine by Telegram).
pub async fn apply_icon_id(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    emoji_id: Option<String>,
) -> Result<()> {
    let record = services::dialogs::get(&app.pool, ctx.user.id)
        .await?
        .ok_or_else(stale)?;
    if DialogState::parse(&record.state) != Some(DialogState::IconPick) {
        return Err(stale());
    }
    let data: IconPickData = services::dialogs::parse_data(&record)?;
    let actor = ctx.user.id;
    match data.target {
        IconTarget::Category(category_id) => {
            services::emoji::assign_category_icon(
                &app.pool,
                actor,
                category_id,
                emoji_id.as_deref(),
            )
            .await?;
            services::dialogs::clear(&app.pool, actor).await?;
            show_admin_category(
                app,
                bot,
                ctx,
                chat_id,
                target,
                category_id,
                Some(ctx.renderer().t("dialog.icon_assigned")),
            )
            .await
        }
        IconTarget::Status(status_id) => {
            services::emoji::assign_status_icon(&app.pool, actor, status_id, emoji_id.as_deref())
                .await?;
            services::dialogs::clear(&app.pool, actor).await?;
            show_admin_status(
                app,
                bot,
                ctx,
                chat_id,
                target,
                status_id,
                Some(ctx.renderer().t("dialog.icon_assigned")),
            )
            .await
        }
    }
}

/// List of a material's category links with their per-link status overrides.
async fn show_link_status_list(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    material_id: i64,
) -> Result<()> {
    use crate::bot::rendering::escape_html;
    use crate::database::repositories::materials::MaterialRepo;

    let mut conn = app.pool.acquire().await?;
    let links = MaterialRepo::list_links(&mut conn, material_id).await?;
    let r = ctx.renderer();
    let mut text = r.tf(
        "admin.link_status_title",
        &[("id", &material_id.to_string())],
    );
    let mut rows: Vec<(i64, String, String)> = Vec::new();
    for link in &links {
        let category = CategoryRepo::require(&mut conn, link.category_id).await?;
        let override_label = match link.status_id {
            Some(status_id) => StatusRepo::get(&mut conn, status_id)
                .await?
                .map(|s| s.name)
                .unwrap_or_default(),
            None => r.t("admin.no_status_override"),
        };
        text.push('\n');
        text.push_str(&format!(
            "• {} — {}",
            escape_html(&category.name),
            escape_html(&override_label)
        ));
        rows.push((link.category_id, category.name, override_label));
    }
    if links.is_empty() {
        text.push('\n');
        text.push_str(&r.t("admin.no_categories"));
    }
    drop(conn);
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.material_link_status_list(material_id, &rows))),
    )
    .await
    .map_err(tg)
}

// ----- admins / stats / audit / settings views -----
async fn show_admins(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let owner = services::admins::get_owner(&app.pool).await?;
    let admins = services::admins::list_admins(&app.pool).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.admin_admins_view(owner.as_ref(), &admins),
            Some(kb.admin_admins(&admins)),
        ),
    )
    .await
    .map_err(tg)
}

async fn show_stats(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let stats = services::stats::collect(&app.pool).await?;
    let top = services::stats::popular(&app.pool, 5).await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(r.stats_view(&stats, &top), Some(kb.admin_stats())),
    )
    .await
    .map_err(tg)
}

async fn show_audit(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page: u32,
) -> Result<()> {
    let mut conn = app.pool.acquire().await?;
    let total = AuditRepo::count(&mut conn).await?;
    let page_info = Page::new(page, AUDIT_PAGE_SIZE, total);
    let entries = AuditRepo::list_recent(&mut conn, page_info.per_page, page_info.offset()).await?;
    drop(conn);
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.audit_view(&entries, &page_info),
            Some(kb.admin_audit(&page_info)),
        ),
    )
    .await
    .map_err(tg)
}

pub async fn show_settings(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let settings = ctx.settings().await?;
    let r = ctx.renderer();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            r.settings_view(&settings),
            Some(kb.admin_settings(&settings)),
        ),
    )
    .await
    .map_err(tg)
}
