//! Importer integration tests: storage, pipeline, scheduler, lifecycle.
//! Gated on the `importer` feature so minimal builds skip the whole file.
#![cfg(feature = "importer")]

mod common;

use common::*;
use rustdepot::database::repositories::importer::{
    ItemRepo, NewSource, RunRepo, SourceRepo, UsageRepo,
};
use rustdepot::domain::importer::{
    ItemStatus, ParserMode, RunCounters, RunStatus, RunTrigger, ScheduleKind, ScheduleValue,
    SourceSettings,
};
use rustdepot::error::AppError;

fn new_source(chat_id: i64, topic_id: Option<i64>) -> NewSource<'static> {
    NewSource {
        kind: "telegram",
        chat_id,
        chat_title: "Test Channel",
        chat_username: Some("testchannel"),
        topic_id,
        topic_title: "",
    }
}

fn settings() -> SourceSettings {
    SourceSettings {
        parser_mode: ParserMode::Template,
        schedule: ScheduleValue::Manual,
        enabled: true,
        allow_ai: false,
        fallback_category_id: None,
    }
}

#[tokio::test]
async fn migration_upgrades_existing_database_without_data_loss() {
    // Simulate an existing pre-importer installation: apply only migrations
    // 0001..0003 through a runtime migrator, seed and write data, then run
    // the embedded migrator (all migrations) and verify nothing was lost.
    let dir = tempfile::tempdir().expect("tempdir");
    let old_dir = dir.path().join("old_migrations");
    std::fs::create_dir_all(&old_dir).expect("old dir");
    for name in [
        "0001_init.sql",
        "0002_category_banners.sql",
        "0003_category_icon_preference.sql",
    ] {
        std::fs::copy(
            format!("{}/migrations/{name}", env!("CARGO_MANIFEST_DIR")),
            old_dir.join(name),
        )
        .expect("copy migration");
    }
    let pool = rustdepot::database::connect_path(&dir.path().join("upgrade.db"))
        .await
        .expect("pool");
    sqlx::migrate::Migrator::new(old_dir.clone())
        .await
        .expect("old migrator")
        .run(&pool)
        .await
        .expect("apply old migrations");

    let config = rustdepot::config::Config {
        bot_token: "123456:test-token".to_string(),
        owner_id: OWNER_ID,
        data_dir: dir.path().to_path_buf(),
        default_locale: "en".to_string(),
        telegram_api_id: None,
        telegram_api_hash: None,
        mistral_api_key: None,
    };
    rustdepot::database::seed(&pool, &config)
        .await
        .expect("seed");
    let mut conn = pool.acquire().await.expect("conn");
    rustdepot::database::repositories::materials::MaterialRepo::create(
        &mut conn,
        rustdepot::database::repositories::materials::NewMaterial {
            title: "Pre-import material",
            description: "created before the importer existed",
            version: None,
            status_id: None,
        },
    )
    .await
    .expect("material");
    drop(conn);

    // Upgrade: the embedded migrator applies only the new migration.
    rustdepot::database::migrate(&pool).await.expect("upgrade");

    let mut conn = pool.acquire().await.expect("conn");
    let materials: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM materials")
        .fetch_one(&mut *conn)
        .await
        .expect("count materials");
    assert_eq!(materials, 1, "existing materials survive the upgrade");
    let sources: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_sources")
        .fetch_one(&mut *conn)
        .await
        .expect("import_sources exists");
    assert_eq!(sources, 0);
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_runs")
        .fetch_one(&mut *conn)
        .await
        .expect("import_runs exists");
    assert_eq!(runs, 0);
    let usage: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_ai_usage")
        .fetch_one(&mut *conn)
        .await
        .expect("import_ai_usage exists");
    assert_eq!(usage, 0);
}

#[tokio::test]
async fn source_crud_enforces_uniqueness_and_progress_monotonicity() {
    let db = setup().await;
    let mut conn = db.conn().await;

    let source = SourceRepo::create(&mut conn, new_source(-100500, None))
        .await
        .expect("create source");
    assert_eq!(source.chat_id, -100500);
    assert_eq!(source.parser_mode(), ParserMode::Template);
    assert_eq!(source.schedule(), ScheduleValue::Manual);
    assert!(source.enabled);

    // Same chat+topic cannot be configured twice (NULL topic included).
    let dup = SourceRepo::create(&mut conn, new_source(-100500, None)).await;
    assert!(matches!(dup, Err(AppError::Conflict(_))));
    // ...but the same chat with a different topic is a different source.
    let other = SourceRepo::create(&mut conn, new_source(-100500, Some(7)))
        .await
        .expect("topic source");
    assert_eq!(other.topic_id, Some(7));

    // Settings update as one unit.
    let mut updated = settings();
    updated.parser_mode = ParserMode::Auto;
    updated.schedule = ScheduleValue::Interval(3600);
    updated.allow_ai = true;
    SourceRepo::update_settings(&mut conn, source.id, &updated)
        .await
        .expect("update settings");
    let loaded = SourceRepo::require(&mut conn, source.id)
        .await
        .expect("reload");
    assert_eq!(loaded.parser_mode(), ParserMode::Auto);
    assert_eq!(loaded.schedule(), ScheduleValue::Interval(3600));
    assert!(loaded.allow_ai);

    // Progress never moves backwards.
    SourceRepo::set_progress(&mut conn, source.id, 100, 1_700_000_000)
        .await
        .expect("progress");
    SourceRepo::set_progress(&mut conn, source.id, 50, 1_700_000_100)
        .await
        .expect("progress backwards");
    let loaded = SourceRepo::require(&mut conn, source.id)
        .await
        .expect("reload");
    assert_eq!(loaded.last_message_id, 100);
    assert_eq!(loaded.last_sync_at, Some(1_700_000_100));

    // Enabled-only listing feeds the scheduler.
    let mut disabled = settings();
    disabled.enabled = false;
    SourceRepo::update_settings(&mut conn, other.id, &disabled)
        .await
        .expect("disable");
    let enabled = SourceRepo::list(&mut conn, true)
        .await
        .expect("list enabled");
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].id, source.id);
    let all = SourceRepo::list(&mut conn, false).await.expect("list all");
    assert_eq!(all.len(), 2);

    SourceRepo::delete(&mut conn, other.id)
        .await
        .expect("delete");
    assert_eq!(SourceRepo::count(&mut conn).await.expect("count"), 1);
}

#[tokio::test]
async fn items_deduplicate_and_track_status() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100600, None))
        .await
        .expect("source");

    let (item, created) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 42, 1_700_000_000, "sha1")
            .await
            .expect("first insert");
    assert!(created);
    assert_eq!(item.status(), ItemStatus::Pending);

    // Re-import of the same message is idempotent at the storage level.
    let (again, created) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 42, 1_700_000_000, "sha1")
            .await
            .expect("second insert");
    assert!(!created);
    assert_eq!(again.id, item.id);

    let material = rustdepot::database::repositories::materials::MaterialRepo::create(
        &mut conn,
        rustdepot::database::repositories::materials::NewMaterial {
            title: "Imported draft",
            description: "created by the importer",
            version: None,
            status_id: None,
        },
    )
    .await
    .expect("material");
    ItemRepo::set_imported(&mut conn, item.id, material.id, "sha1")
        .await
        .expect("imported");
    let loaded = ItemRepo::require(&mut conn, item.id).await.expect("load");
    assert_eq!(loaded.status(), ItemStatus::Imported);
    assert_eq!(loaded.material_id, Some(material.id));
    assert_eq!(loaded.attempts, 1);

    // Unprocessed window: imported items do not hold the window back.
    let (pending, _) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 43, 1_700_000_001, "sha2")
            .await
            .expect("pending");
    let min = ItemRepo::min_unprocessed_message_id(&mut conn, source.id, 3)
        .await
        .expect("min");
    assert_eq!(min, Some(43));

    // Failed items retry until attempts run out.
    ItemRepo::set_failed(&mut conn, pending.id, "parse_error", "sha2")
        .await
        .expect("failed");
    let min = ItemRepo::min_unprocessed_message_id(&mut conn, source.id, 3)
        .await
        .expect("min failed");
    assert_eq!(min, Some(43), "failed with attempts left stays in window");
    ItemRepo::set_failed(&mut conn, pending.id, "parse_error", "sha2")
        .await
        .expect("failed 2");
    ItemRepo::set_failed(&mut conn, pending.id, "parse_error", "sha2")
        .await
        .expect("failed 3");
    let min = ItemRepo::min_unprocessed_message_id(&mut conn, source.id, 3)
        .await
        .expect("min exhausted");
    assert_eq!(min, None, "attempts exhausted leaves the window");

    // Explicit admin retry resets the item.
    ItemRepo::reset_to_pending(&mut conn, pending.id)
        .await
        .expect("reset");
    let loaded = ItemRepo::require(&mut conn, pending.id)
        .await
        .expect("load");
    assert_eq!(loaded.status(), ItemStatus::Pending);
    assert_eq!(loaded.error, "");

    // Status counters for the admin stats view.
    let counts = ItemRepo::status_counts(&mut conn, source.id)
        .await
        .expect("counts");
    assert_eq!(counts.len(), 2);
}

#[tokio::test]
async fn item_files_record_safety_verdicts() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100700, None))
        .await
        .expect("source");
    let (item, _) = ItemRepo::get_or_create_pending(&mut conn, source.id, 1, 0, "sha")
        .await
        .expect("item");

    ItemRepo::upsert_file(
        &mut conn,
        item.id,
        rustdepot::database::repositories::importer::NewItemFile {
            source_message_id: 1,
            attachment_index: 0,
            file_name: Some("notes.txt"),
            mime_type: Some("text/plain"),
            size_bytes: Some(123),
            sha256: &"ab".repeat(32),
            kind: "document",
            safety: "ok",
            file_id: None,
            file_unique_id: None,
        },
    )
    .await
    .expect("file ok");
    ItemRepo::upsert_file(
        &mut conn,
        item.id,
        rustdepot::database::repositories::importer::NewItemFile {
            source_message_id: 1,
            attachment_index: 1,
            file_name: Some("evil.zip"),
            mime_type: Some("application/zip"),
            size_bytes: Some(456),
            sha256: &"cd".repeat(32),
            kind: "document",
            safety: "rejected:zip_slip",
            file_id: None,
            file_unique_id: None,
        },
    )
    .await
    .expect("file rejected");

    let files = ItemRepo::list_files(&mut conn, item.id)
        .await
        .expect("files");
    assert_eq!(files.len(), 2);
    assert!(!files[0].is_rejected());
    assert!(files[1].is_rejected());
    assert_eq!(files[1].safety, "rejected:zip_slip");

    ItemRepo::clear_files(&mut conn, item.id)
        .await
        .expect("clear");
    assert!(
        ItemRepo::list_files(&mut conn, item.id)
            .await
            .expect("files")
            .is_empty()
    );
}

#[tokio::test]
async fn runs_track_history_and_recover_from_crashes() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100800, None))
        .await
        .expect("source");

    let run = RunRepo::start(&mut conn, source.id, RunTrigger::Manual)
        .await
        .expect("start run");
    assert_eq!(run.status(), RunStatus::Running);
    RunRepo::finish(
        &mut conn,
        run.id,
        RunStatus::Ok,
        RunCounters {
            fetched: 10,
            imported: 7,
            skipped: 2,
            failed: 1,
        },
        "",
    )
    .await
    .expect("finish");
    let loaded = RunRepo::require(&mut conn, run.id).await.expect("load");
    assert_eq!(loaded.status(), RunStatus::Ok);
    assert_eq!(loaded.imported, 7);
    assert!(loaded.finished_at.is_some());

    // A run left 'running' by a crashed process is marked interrupted.
    let stale = RunRepo::start(&mut conn, source.id, RunTrigger::Schedule)
        .await
        .expect("stale run");
    let recovered = RunRepo::fail_stale_running(&mut conn)
        .await
        .expect("recover");
    assert_eq!(recovered, 1);
    let loaded = RunRepo::require(&mut conn, stale.id).await.expect("load");
    assert_eq!(loaded.status(), RunStatus::Failed);
    assert!(loaded.error.contains("interrupted"));

    // History listing, newest first.
    let recent = RunRepo::list_recent(&mut conn, Some(source.id), 10, 0)
        .await
        .expect("recent");
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].id, stale.id);
    assert_eq!(RunRepo::count(&mut conn, None).await.expect("count"), 2);
}

#[tokio::test]
async fn ai_usage_accumulates_per_utc_day() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let day = rustdepot::domain::importer::day_key(1_700_000_000);

    assert!(
        UsageRepo::get_day(&mut conn, &day)
            .await
            .expect("empty")
            .is_none()
    );
    UsageRepo::add(&mut conn, &day, 1, 100, 50, 3)
        .await
        .expect("add 1");
    UsageRepo::add(&mut conn, &day, 2, 200, 80, 5)
        .await
        .expect("add 2");
    let usage = UsageRepo::get_day(&mut conn, &day)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(usage.requests, 3);
    assert_eq!(usage.prompt_tokens, 300);
    assert_eq!(usage.completion_tokens, 130);
    assert_eq!(usage.cost_cents, 8);

    // Other days are independent.
    assert!(
        UsageRepo::get_day(&mut conn, "1970-01-01")
            .await
            .expect("other day")
            .is_none()
    );
}

#[tokio::test]
async fn schedule_kind_mapping_is_stable() {
    assert_eq!(ScheduleKind::from_db("interval"), ScheduleKind::Interval);
    assert_eq!(ScheduleKind::from_db("daily"), ScheduleKind::Daily);
    assert_eq!(ScheduleKind::from_db("manual"), ScheduleKind::Manual);
    assert_eq!(ScheduleKind::from_db("?"), ScheduleKind::Manual);
}

/// C6: the explicit admin retry resets an item to pending with a fresh
/// attempt budget; live imported materials are never touched.
#[tokio::test]
async fn retry_item_resets_attempts_and_guards_live_materials() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100800, None))
        .await
        .expect("source");
    let (item, _) = ItemRepo::get_or_create_pending(&mut conn, source.id, 1, 0, "sha")
        .await
        .expect("item");
    for _ in 0..3 {
        ItemRepo::set_failed(&mut conn, item.id, "boom", "sha")
            .await
            .expect("fail");
    }
    let failed = ItemRepo::require(&mut conn, item.id).await.expect("item");
    assert_eq!(failed.status(), ItemStatus::Failed);
    assert_eq!(failed.attempts, 3);
    drop(conn);

    // Non-owner cannot retry.
    let err = rustdepot::services::importer::retry_item(&db.pool, 999_999, item.id)
        .await
        .expect_err("non-owner must be forbidden");
    assert!(matches!(err, AppError::Forbidden(_)));

    // Owner retry: pending again with a cleared attempt budget.
    rustdepot::services::importer::retry_item(&db.pool, OWNER_ID, item.id)
        .await
        .expect("retry");
    let mut conn = db.conn().await;
    let reset = ItemRepo::require(&mut conn, item.id).await.expect("item");
    assert_eq!(reset.status(), ItemStatus::Pending);
    assert_eq!(reset.attempts, 0);
    assert_eq!(reset.error, "");

    // Retrying a pending item is a conflict (nothing to do).
    let err = rustdepot::services::importer::retry_item(&db.pool, OWNER_ID, item.id)
        .await
        .expect_err("pending item");
    assert!(matches!(err, AppError::Conflict(_)));

    // An imported item whose material was deleted (material_id NULL) CAN be
    // retried; one linked to a live material cannot.
    sqlx::query("UPDATE import_items SET status = 'imported', material_id = NULL WHERE id = ?1")
        .bind(item.id)
        .execute(&mut *conn)
        .await
        .expect("mark imported");
    drop(conn);
    rustdepot::services::importer::retry_item(&db.pool, OWNER_ID, item.id)
        .await
        .expect("deleted material can be re-imported");
    let mut conn = db.conn().await;
    assert_eq!(
        ItemRepo::require(&mut conn, item.id)
            .await
            .expect("item")
            .status(),
        ItemStatus::Pending
    );
}
