//! Importer admin screens: read-only views rendered through the single
//! navigation/rendering/keyboard systems. Called by `actions` and the
//! dispatch in `mod.rs`; no business rules live here.

use telers::prelude::*;

use super::super::{tg, with_notice};
use super::{module, page};
use crate::bot::Ctx;
use crate::bot::app_state::AppState;
use crate::bot::keyboards::cb;
use crate::bot::keyboards::importer::IMPORTER_PAGE_SIZE;
use crate::bot::navigation::{self, Target, View};
use crate::bot::rendering::{escape_html, format_date};
use crate::domain::importer::ScheduleValue;
use crate::error::{AppError, Result};
use crate::modules::Module;
use crate::modules::importer::ImporterModule;
use crate::modules::importer::sources::SourceChat;
use crate::services::importer as service;

pub(crate) async fn show_overview(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let module = module(ctx)?;
    let enabled = app.modules.is_enabled(ImporterModule::id()).await;
    let settings = service::ImporterSettings::load(&app.pool).await?;
    let r = ctx.renderer();
    let state_key = format!("admin.modules.st.{}", module.state().as_str());
    let mut text = with_notice(r.t("admin.imp.title"), notice);
    text.push_str("\n\n");
    text.push_str(&r.tf("admin.imp.state", &[("state", &r.t(&state_key))]));
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.auto_publish",
        &[(
            "value",
            &r.t(if settings.auto_publish {
                "admin.imp.yes"
            } else {
                "admin.imp.no"
            }),
        )],
    ));
    if let Some(error) = module.last_error() {
        text.push('\n');
        text.push_str(&r.tf("admin.imp.last_error", &[("error", &escape_html(&error))]));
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
            Some(kb.importer_overview(enabled, module.state().is_active(), settings.auto_publish)),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn show_account(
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
                    let name = escape_html(&info.display_name);
                    let phone = escape_html(info.phone.as_deref().unwrap_or("—"));
                    text.push_str(&r.tf(
                        "admin.imp.account_info",
                        &[
                            ("name", &name),
                            ("id", &info.user_id.to_string()),
                            ("phone", &phone),
                        ],
                    ));
                }
                Err(err) => {
                    text.push_str("\n\n");
                    let error = escape_html(&err.to_string());
                    text.push_str(&r.tf("admin.imp.account_error", &[("error", &error)]));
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

pub(crate) async fn show_sources(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    page_number: u32,
    notice: Option<String>,
) -> Result<()> {
    let (sources, page) =
        service::list_sources_page(&app.pool, page_number, IMPORTER_PAGE_SIZE).await?;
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
pub(crate) async fn show_chat_picker(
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
        text.push_str(&r.tf("admin.imp.search_active", &[("query", &escape_html(query))]));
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

pub(crate) async fn show_topic_picker(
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
pub(crate) async fn show_source(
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
            &[("name", &escape_html(&source.display_name()))],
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
        text.push_str(&r.tf("admin.imp.last_sync", &[("ts", &format_date(sync))]));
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

pub(crate) async fn show_schedule(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
) -> Result<()> {
    let source = service::get_source(&app.pool, source_id).await?;
    let r = ctx.renderer();
    let name = escape_html(&source.display_name());
    let text = r.tf(
        "admin.imp.schedule_title",
        &[
            ("name", &name),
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
pub(crate) async fn show_runs(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    page_number: u32,
) -> Result<()> {
    let (runs, page) =
        service::list_runs_page(&app.pool, source_id, page_number, IMPORTER_PAGE_SIZE).await?;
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

pub(crate) async fn show_run_detail(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    run_id: i64,
) -> Result<()> {
    let run = service::get_run(&app.pool, run_id).await?;
    let r = ctx.renderer();
    let status = r.t(&format!("admin.imp.run_{}", run.status().as_str()));
    let trigger = r.t(&format!("admin.imp.trig_{}", run.trigger().as_str()));
    let mut text = r.tf("admin.imp.run_detail_title", &[("id", &run.id.to_string())]);
    text.push_str("\n\n");
    text.push_str(&r.tf("admin.imp.run_detail_status", &[("value", &status)]));
    text.push('\n');
    text.push_str(&r.tf("admin.imp.run_detail_trigger", &[("value", &trigger)]));
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.run_detail_counts",
        &[
            ("fetched", &run.fetched.to_string()),
            ("imported", &run.imported.to_string()),
            ("skipped", &run.skipped.to_string()),
            ("failed", &run.failed.to_string()),
        ],
    ));
    text.push('\n');
    text.push_str(&r.tf(
        "admin.imp.run_detail_started",
        &[("ts", &format_date(run.started_at))],
    ));
    if let Some(finished_at) = run.finished_at {
        text.push('\n');
        text.push_str(&r.tf(
            "admin.imp.run_detail_finished",
            &[("ts", &format_date(finished_at))],
        ));
    }
    if !run.error.is_empty() {
        text.push('\n');
        text.push_str(&r.tf(
            "admin.imp.run_detail_error",
            &[("error", &localize_reason(&r, &run.error))],
        ));
    }
    let sid = run.source_id.to_string();
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(text, Some(kb.back_only(cb("a_imp", &["runs", &sid, "0"])))),
    )
    .await
    .map_err(tg)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn show_items(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    source_id: i64,
    page_number: u32,
    op: &str,
    notice: Option<String>,
) -> Result<()> {
    let (items, page) = if op == "errs" {
        service::list_note_items_page(&app.pool, source_id, page_number, IMPORTER_PAGE_SIZE).await?
    } else {
        service::list_imported_items_page(&app.pool, source_id, page_number, IMPORTER_PAGE_SIZE)
            .await?
    };
    let r = ctx.renderer();
    let mut text = with_notice(
        r.t(if op == "errs" {
            "admin.imp.errors_title"
        } else {
            "admin.imp.items_title"
        }),
        notice,
    );
    if items.is_empty() {
        text.push_str("\n\n");
        text.push_str(&r.t("admin.imp.no_items"));
    } else if op == "errs" {
        text.push_str("\n\n");
        for item in &items {
            let status = r.t(&format!("admin.imp.item_{}", item.status().as_str()));
            if item.error.is_empty() {
                text.push_str(&format!("#{} {status}\n", item.source_message_id));
            } else {
                let reason = localize_reason(&r, &item.error);
                text.push_str(&format!(
                    "#{} {status} — {reason}\n",
                    item.source_message_id
                ));
            }
        }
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

/// Explicit admin retry of one item: reset it to pending, then refresh the
/// screen it was triggered from.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn show_ai(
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
    text.push_str(&r.tf(
        "admin.imp.ai_model",
        &[("model", &escape_html(&settings.ai_model))],
    ));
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

pub(crate) fn localize_reason(r: &crate::bot::rendering::Renderer<'_>, raw: &str) -> String {
    if let Some(reason) = raw.strip_prefix("deferred:") {
        let localized = localize_reason_code(r, reason);
        return r.tf("admin.imp.reason_deferred", &[("reason", &localized)]);
    }
    if let Some(rest) = raw
        .strip_prefix("paused: ")
        .and_then(|s| s.split(';').next())
    {
        let localized = localize_reason_code(r, rest.trim());
        return r.tf("admin.imp.reason_paused", &[("reason", &localized)]);
    }
    localize_reason_code(r, raw)
}

fn localize_reason_code(r: &crate::bot::rendering::Renderer<'_>, code: &str) -> String {
    if let Some(detail) = code.strip_prefix("invalid_metadata:") {
        return r.tf(
            "admin.imp.reason_invalid_metadata",
            &[("detail", &escape_html(detail))],
        );
    }
    let key = match code {
        "incomplete_metadata" => "admin.imp.reason_incomplete_metadata",
        "no_category_match" => "admin.imp.reason_no_category_match",
        "empty_content" => "admin.imp.reason_empty_content",
        "protected_content" => "admin.imp.reason_protected_content",
        "album_merged" => "admin.imp.reason_album_merged",
        "source_edited" => "admin.imp.reason_source_edited",
        "ai_not_consented" => "admin.imp.reason_ai_not_consented",
        "ai_disabled" => "admin.imp.reason_ai_disabled",
        "ai_not_configured" => "admin.imp.reason_ai_not_configured",
        "ai_unauthorized" => "admin.imp.reason_ai_unauthorized",
        "ai_rate_limited" => "admin.imp.reason_ai_rate_limited",
        "ai_provider_unavailable" => "admin.imp.reason_ai_provider_unavailable",
        "ai_budget_exhausted" => "admin.imp.reason_ai_budget_exhausted",
        "ai_request_cap_reached" => "admin.imp.reason_ai_request_cap_reached",
        "ai_budget_check_failed" => "admin.imp.reason_ai_budget_check_failed",
        "duplicate_content" => "admin.imp.reason_duplicate_content",
        _ => return escape_html(code),
    };
    r.t(key)
}

pub(crate) async fn show_storage(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
    notice: Option<String>,
) -> Result<()> {
    let settings = service::ImporterSettings::load(&app.pool).await?;
    let r = ctx.renderer();
    let mut text = with_notice(r.t("admin.imp.storage_title"), notice);
    text.push_str("\n\n");
    match settings.storage_chat_id {
        Some(id) => text.push_str(&r.tf("admin.imp.storage_current", &[("id", &id.to_string())])),
        None => text.push_str(&r.t("admin.imp.storage_default")),
    }
    text.push_str("\n\n");
    text.push_str(&r.t("admin.imp.storage_hint"));
    let kb = ctx.kb();
    navigation::show(
        app,
        bot,
        chat_id,
        target,
        View::text(
            text,
            Some(kb.importer_storage(settings.storage_chat_id.is_some())),
        ),
    )
    .await
    .map_err(tg)
}

pub(crate) async fn show_aliases(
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
            &[("json", &escape_html(&settings.template_aliases_json))],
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

pub(crate) async fn show_stats(
    app: &AppState,
    bot: &Bot,
    ctx: &Ctx,
    chat_id: i64,
    target: Target,
) -> Result<()> {
    let stats = service::stats_snapshot(&app.pool).await?;
    let usage = service::ai_usage_today(&app.pool).await?;
    let r = ctx.renderer();
    let mut text = r.t("admin.imp.stats_title");
    text.push_str("\n\n");
    text.push_str(&r.tf(
        "admin.imp.stat_sources",
        &[("n", &stats.sources.to_string())],
    ));
    text.push('\n');
    text.push_str(&r.tf("admin.imp.stat_runs", &[("n", &stats.runs.to_string())]));
    for (status, count) in [
        ("pending", stats.pending),
        ("imported", stats.imported),
        ("skipped", stats.skipped),
        ("failed", stats.failed),
    ] {
        text.push('\n');
        text.push_str(&r.tf(
            "admin.imp.stat_items",
            &[
                ("status", &r.t(&format!("admin.imp.item_{status}"))),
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
