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
        ItemRepo::get_or_create_pending(&mut conn, source.id, 42, 1_700_000_000, "sha1", None)
            .await
            .expect("first insert");
    assert!(created);
    assert_eq!(item.status(), ItemStatus::Pending);

    // Re-import of the same message is idempotent at the storage level.
    let (again, created) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 42, 1_700_000_000, "sha1", None)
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
        ItemRepo::get_or_create_pending(&mut conn, source.id, 43, 1_700_000_001, "sha2", None)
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
    let (item, _) = ItemRepo::get_or_create_pending(&mut conn, source.id, 1, 0, "sha", None)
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
            already_done: 0,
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
    // Reserve two request slots, then record their token usage.
    assert_eq!(
        UsageRepo::reserve_request(&mut conn, &day, 200, 10, 30, 100)
            .await
            .expect("reserve 1"),
        1
    );
    UsageRepo::record_tokens(&mut conn, &day, 100, 50, 10, 30)
        .await
        .expect("record 1");
    assert_eq!(
        UsageRepo::reserve_request(&mut conn, &day, 200, 10, 30, 100)
            .await
            .expect("reserve 2"),
        1
    );
    UsageRepo::record_tokens(&mut conn, &day, 200, 80, 10, 30)
        .await
        .expect("record 2");
    let usage = UsageRepo::get_day(&mut conn, &day)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(usage.requests, 2);
    assert_eq!(usage.prompt_tokens, 300);
    assert_eq!(usage.completion_tokens, 130);
    // Cost is derived from the accumulated totals: (300*10 + 130*30)/1e6
    // cents truncates to 0 — small usages must not round up spuriously.
    assert_eq!(usage.cost_cents, 0);

    // Other days are independent.
    assert!(
        UsageRepo::get_day(&mut conn, "1970-01-01")
            .await
            .expect("other day")
            .is_none()
    );
}

/// Regression: the request cap is enforced atomically — concurrent
/// reservers can never push the counter past the cap, and the cost gate
/// derives from accumulated token totals so many small requests cannot
/// round their cost down to zero.
#[tokio::test]
async fn ai_budget_reserve_is_atomic_and_cost_accurate() {
    let db = setup().await;
    let day = rustdepot::domain::importer::day_key(rustdepot::domain::now_unix());

    // Cap of 5 requests: exactly 5 of 10 concurrent reservers succeed.
    let mut handles = Vec::new();
    for _ in 0..10 {
        let pool = db.pool.clone();
        let day = day.clone();
        handles.push(tokio::spawn(async move {
            let mut conn = pool.acquire().await.expect("conn");
            UsageRepo::reserve_request(&mut conn, &day, 5, 10, 30, 100_000)
                .await
                .expect("reserve")
        }));
    }
    let mut granted = 0;
    for h in handles {
        granted += h.await.expect("join");
    }
    assert_eq!(granted, 5, "exactly the cap may be reserved");

    let mut conn = db.conn().await;
    let usage = UsageRepo::get_day(&mut conn, &day)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(usage.requests, 5);
    // The 6th reserve is refused.
    assert_eq!(
        UsageRepo::reserve_request(&mut conn, &day, 5, 10, 30, 100_000)
            .await
            .expect("reserve 6"),
        0
    );

    // Cost accuracy: 200 requests of 50_000 input tokens at 10 cents/MTok
    // cost 0.5 cents each = 100 cents total. Per-request integer rounding
    // would record 0; the totals-derived gate must see the real cost.
    let day2 = "1999-12-31";
    for _ in 0..200 {
        assert_eq!(
            UsageRepo::reserve_request(&mut conn, day2, 1_000, 10, 30, 100)
                .await
                .expect("reserve"),
            1
        );
        UsageRepo::record_tokens(&mut conn, day2, 50_000, 0, 10, 30)
            .await
            .expect("record");
    }
    let usage2 = UsageRepo::get_day(&mut conn, day2)
        .await
        .expect("get")
        .expect("row");
    assert_eq!(usage2.requests, 200);
    assert_eq!(usage2.cost_cents, 100, "totals-derived cost is accurate");
    // The budget gate now refuses further requests (100 cents >= 100 budget).
    assert_eq!(
        UsageRepo::reserve_request(&mut conn, day2, 1_000, 10, 30, 100)
            .await
            .expect("reserve over budget"),
        0,
        "budget exhausted on totals-derived cost"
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
    let (item, _) = ItemRepo::get_or_create_pending(&mut conn, source.id, 1, 0, "sha", None)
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

/// F8 regression: migration 0005 must apply on a POPULATED 0004 database.
/// Two legacy attachment rows of one item both received the column defaults
/// (source_message_id = 0, attachment_index = 0) from ALTER TABLE, so the
/// composite UNIQUE index creation collided and startup failed. The backfill
/// must give every legacy row a distinct synthetic key before the index is
/// created, and real per-message keys must keep working afterwards.
#[tokio::test]
async fn migration_0005_survives_populated_0004_database() {
    // Build a 0004-era database: apply only migrations 0001..0004 through a
    // runtime migrator, seed, then write legacy importer data with raw SQL
    // (the current repositories already expect the newer columns).
    let dir = tempfile::tempdir().expect("tempdir");
    let old_dir = dir.path().join("old_migrations");
    std::fs::create_dir_all(&old_dir).expect("old dir");
    for name in [
        "0001_init.sql",
        "0002_category_banners.sql",
        "0003_category_icon_preference.sql",
        "0004_importer.sql",
    ] {
        std::fs::copy(
            format!("{}/migrations/{name}", env!("CARGO_MANIFEST_DIR")),
            old_dir.join(name),
        )
        .expect("copy migration");
    }
    let pool = rustdepot::database::connect_path(&dir.path().join("populated.db"))
        .await
        .expect("pool");
    sqlx::migrate::Migrator::new(old_dir.clone())
        .await
        .expect("old migrator")
        .run(&pool)
        .await
        .expect("apply 0001..0004");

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
    sqlx::query(
        "INSERT INTO import_sources \
         (kind, chat_id, chat_title, created_at, updated_at) \
         VALUES ('telegram', -100900, 'Legacy', 1_700_000_000, 1_700_000_000)",
    )
    .execute(&mut *conn)
    .await
    .expect("legacy source");
    sqlx::query(
        "INSERT INTO import_items \
         (source_id, source_message_id, message_date, content_sha256, status, created_at) \
         VALUES (1, 42, 1_700_000_000, 'sha', 'failed', 1_700_000_000)",
    )
    .execute(&mut *conn)
    .await
    .expect("legacy item");
    // The defect trigger: ONE item with TWO attachments written by the
    // pre-0005 build (no per-message key columns existed yet).
    for (name, sha) in [("a.zip", "sha-a"), ("b.txt", "sha-b")] {
        sqlx::query(
            "INSERT INTO import_item_files \
             (item_id, file_name, mime_type, size_bytes, sha256, kind, safety, created_at) \
             VALUES (1, ?1, 'application/octet-stream', 10, ?2, 'document', 'ok', 1_700_000_000)",
        )
        .bind(name)
        .bind(sha)
        .execute(&mut *conn)
        .await
        .expect("legacy file row");
    }
    drop(conn);

    // Upgrade to the current schema. Without the backfill this fails at
    // CREATE UNIQUE INDEX with "UNIQUE constraint failed".
    rustdepot::database::migrate(&pool)
        .await
        .expect("0005+0006 must apply on a populated 0004 database");

    let mut conn = pool.acquire().await.expect("conn");
    let legacy: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT id, source_message_id, attachment_index FROM import_item_files ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await
    .expect("legacy rows survive");
    assert_eq!(legacy.len(), 2, "both legacy attachments are preserved");
    assert!(
        legacy.iter().all(|(_, msg_id, _)| *msg_id < 0),
        "legacy rows got distinct synthetic negative message keys: {legacy:?}"
    );
    assert_ne!(
        legacy[0].1, legacy[1].1,
        "synthetic keys are distinct so the unique index holds"
    );

    // Real per-message keys written by the current build must not collide
    // with the synthetic legacy keys.
    ItemRepo::upsert_file(
        &mut conn,
        1,
        rustdepot::database::repositories::importer::NewItemFile {
            source_message_id: 42,
            attachment_index: 0,
            file_name: Some("a.zip"),
            mime_type: Some("application/zip"),
            size_bytes: Some(10),
            sha256: "sha-a",
            kind: "archive",
            safety: "ok",
            file_id: Some("bot-file-id"),
            file_unique_id: Some("uniq"),
        },
    )
    .await
    .expect("real key coexists with legacy rows");
    ItemRepo::upsert_file(
        &mut conn,
        1,
        rustdepot::database::repositories::importer::NewItemFile {
            source_message_id: 42,
            attachment_index: 1,
            file_name: Some("b.txt"),
            mime_type: Some("text/plain"),
            size_bytes: Some(10),
            sha256: "sha-b",
            kind: "document",
            safety: "ok",
            file_id: None,
            file_unique_id: None,
        },
    )
    .await
    .expect("second real attachment of the same message");
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_item_files")
        .fetch_one(&mut *conn)
        .await
        .expect("count");
    assert_eq!(total, 4);
}

/// Migration 0007 (materials.content_fingerprint) must apply cleanly on a
/// populated 0006 database: existing materials keep the empty default (which
/// never matches dedup lookups), existing data survives, and the fingerprint
/// write/lookup round-trips afterwards.
#[tokio::test]
async fn migration_0007_survives_populated_0006_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let old_dir = dir.path().join("old_migrations");
    std::fs::create_dir_all(&old_dir).expect("old dir");
    for name in [
        "0001_init.sql",
        "0002_category_banners.sql",
        "0003_category_icon_preference.sql",
        "0004_importer.sql",
        "0005_importer_file_refs.sql",
        "0006_importer_album_integrity.sql",
    ] {
        std::fs::copy(
            format!("{}/migrations/{name}", env!("CARGO_MANIFEST_DIR")),
            old_dir.join(name),
        )
        .expect("copy migration");
    }
    let pool = rustdepot::database::connect_path(&dir.path().join("populated.db"))
        .await
        .expect("pool");
    sqlx::migrate::Migrator::new(old_dir.clone())
        .await
        .expect("old migrator")
        .run(&pool)
        .await
        .expect("apply 0001..0006");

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

    // Populate pre-0007 data: a material and an imported item.
    let mut conn = pool.acquire().await.expect("conn");
    let material_id: i64 = sqlx::query_scalar(
        "INSERT INTO materials (title, description, is_published, created_at, updated_at) \
         VALUES ('Legacy material', 'legacy', 1, 1_700_000_000, 1_700_000_000) \
         RETURNING id",
    )
    .fetch_one(&mut *conn)
    .await
    .expect("legacy material");
    sqlx::query(
        "INSERT INTO import_sources \
         (kind, chat_id, chat_title, created_at, updated_at) \
         VALUES ('telegram', -100900, 'Legacy', 1_700_000_000, 1_700_000_000)",
    )
    .execute(&mut *conn)
    .await
    .expect("legacy source");
    sqlx::query(
        "INSERT INTO import_items \
         (source_id, source_message_id, message_date, content_sha256, status, material_id, created_at) \
         VALUES (1, 42, 1_700_000_000, 'sha', 'imported', ?1, 1_700_000_000)",
    )
    .bind(material_id)
    .execute(&mut *conn)
    .await
    .expect("legacy item");
    drop(conn);

    // Upgrade to the current schema.
    rustdepot::database::migrate(&pool)
        .await
        .expect("0007 must apply on a populated 0006 database");

    let mut conn = pool.acquire().await.expect("conn");
    // Existing rows keep the empty default, which never matches lookups.
    let fingerprint: String =
        sqlx::query_scalar("SELECT content_fingerprint FROM materials WHERE id = ?1")
            .bind(material_id)
            .fetch_one(&mut *conn)
            .await
            .expect("fingerprint column");
    assert_eq!(fingerprint, "", "legacy rows keep the empty default");
    let found = rustdepot::database::repositories::materials::MaterialRepo::find_id_by_fingerprint(
        &mut conn, "",
    )
    .await
    .expect("lookup");
    assert_eq!(found, None, "the empty fingerprint never matches");

    // The write/lookup round-trip works on the upgraded schema.
    rustdepot::database::repositories::materials::MaterialRepo::set_content_fingerprint(
        &mut conn,
        material_id,
        "fp-abc",
    )
    .await
    .expect("set fingerprint");
    let found = rustdepot::database::repositories::materials::MaterialRepo::find_id_by_fingerprint(
        &mut conn, "fp-abc",
    )
    .await
    .expect("lookup");
    assert_eq!(found, Some(material_id));

    // Pre-existing data survives the upgrade.
    let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM import_items")
        .fetch_one(&mut *conn)
        .await
        .expect("count");
    assert_eq!(items, 1, "legacy import items preserved");
}

/// F7 regression: retrying ONE member of an album whose primary already
/// produced a material must be refused — resetting a single member would let
/// the next run reprocess a subset of the album into a duplicate material.
#[tokio::test]
async fn retry_item_refuses_album_member_of_imported_album() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100901, None))
        .await
        .expect("source");
    let (primary, _) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 10, 0, "sha-p", Some(77))
            .await
            .expect("primary");
    let (member, _) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 11, 0, "sha-m", Some(77))
            .await
            .expect("member");
    assert_eq!(member.grouped_id, Some(77));

    // The album was imported as one material; the non-primary member was
    // marked skipped as merged into the primary.
    let material = rustdepot::database::repositories::materials::MaterialRepo::create(
        &mut conn,
        rustdepot::database::repositories::materials::NewMaterial {
            title: "Album material",
            description: "created by the album import",
            version: None,
            status_id: None,
        },
    )
    .await
    .expect("material");
    ItemRepo::set_imported(&mut conn, primary.id, material.id, "sha-p")
        .await
        .expect("primary imported");
    ItemRepo::set_skipped(&mut conn, member.id, "album_merged", "sha-m")
        .await
        .expect("member skipped");
    drop(conn);

    let err = rustdepot::services::importer::retry_item(&db.pool, OWNER_ID, member.id)
        .await
        .expect_err("retrying one member of an imported album must be refused");
    assert!(matches!(err, AppError::Conflict(_)), "got {err:?}");

    // Nothing was reset: the album state is untouched.
    let mut conn = db.conn().await;
    assert_eq!(
        ItemRepo::require(&mut conn, member.id)
            .await
            .expect("member")
            .status(),
        ItemStatus::Skipped
    );
    assert_eq!(
        ItemRepo::require(&mut conn, primary.id)
            .await
            .expect("primary")
            .status(),
        ItemStatus::Imported
    );
}

/// F7 regression: retrying a failed album resets ALL of its members, so the
/// next run re-fetches and reprocesses the album as one logical post.
#[tokio::test]
async fn retry_item_resets_whole_album() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100902, None))
        .await
        .expect("source");
    let (first, _) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 20, 0, "sha-1", Some(88))
            .await
            .expect("first");
    let (second, _) =
        ItemRepo::get_or_create_pending(&mut conn, source.id, 21, 0, "sha-2", Some(88))
            .await
            .expect("second");
    ItemRepo::set_failed(&mut conn, first.id, "ai_unavailable", "sha-1")
        .await
        .expect("fail first");
    ItemRepo::set_failed(&mut conn, second.id, "ai_unavailable", "sha-2")
        .await
        .expect("fail second");
    drop(conn);

    // Retry through ONE member id: the whole album goes back to pending.
    rustdepot::services::importer::retry_item(&db.pool, OWNER_ID, second.id)
        .await
        .expect("album retry");
    let mut conn = db.conn().await;
    for id in [first.id, second.id] {
        let item = ItemRepo::require(&mut conn, id).await.expect("item");
        assert_eq!(item.status(), ItemStatus::Pending, "item {id} reset");
        assert_eq!(item.attempts, 0);
    }
}

/// F7 regression: legacy rows merged into an album before grouped_id was
/// persisted (error = 'album_merged', grouped_id NULL) cannot be retried
/// blindly — that would reprocess a lone member into a duplicate material.
#[tokio::test]
async fn retry_item_refuses_legacy_album_merged_row() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let source = SourceRepo::create(&mut conn, new_source(-100903, None))
        .await
        .expect("source");
    let (item, _) = ItemRepo::get_or_create_pending(&mut conn, source.id, 30, 0, "sha", None)
        .await
        .expect("item");
    ItemRepo::set_skipped(&mut conn, item.id, "album_merged", "sha")
        .await
        .expect("skipped");
    drop(conn);

    let err = rustdepot::services::importer::retry_item(&db.pool, OWNER_ID, item.id)
        .await
        .expect_err("legacy merged row without grouped_id must be refused");
    assert!(matches!(err, AppError::Conflict(_)), "got {err:?}");
}
