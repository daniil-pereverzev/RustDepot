//! Importer admin UI integration tests: authorization, screens, dialogs.
//! Telegram is mocked (wiremock); no real Telegram/Mistral calls happen.
#![cfg(feature = "importer")]

mod common;

use common::*;
use rustdepot::domain::Role;
use rustdepot::domain::importer::{ParserMode, ScheduleValue};

async fn create_source(t: &TestBot, chat_id: i64) -> i64 {
    rustdepot::services::importer::create_source(
        &t.db.pool,
        OWNER_ID,
        rustdepot::database::repositories::importer::NewSource {
            kind: "telegram",
            chat_id,
            chat_title: "UI Channel",
            chat_username: Some("uichannel"),
            topic_id: None,
            topic_title: "",
        },
    )
    .await
    .expect("create source")
    .id
}

async fn source_row(t: &TestBot, id: i64) -> rustdepot::domain::importer::ImportSource {
    let mut conn = t.db.conn().await;
    rustdepot::database::repositories::importer::SourceRepo::require(&mut conn, id)
        .await
        .expect("source")
}

#[tokio::test]
async fn modules_button_visible_only_to_owner() {
    let t = setup_bot().await;
    t.mock_common().await;
    insert_user(&t.db.pool, 777, Role::Admin).await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_menu"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    assert!(
        bodies.last().unwrap().contains("rd.a_mods"),
        "owner sees the Modules button"
    );

    t.feed(&mut d, &callback_update(777, "rd.a_menu")).await;
    let bodies = t.bodies_for("editMessageText").await;
    assert!(
        !bodies.last().unwrap().contains("rd.a_mods"),
        "admins do not see the Modules button"
    );
}

#[tokio::test]
async fn importer_actions_are_owner_only() {
    let t = setup_bot().await;
    t.mock_common().await;
    insert_user(&t.db.pool, 777, Role::Admin).await;
    let mut d = t.dispatcher();

    // Content manager: denied with the owner-only message.
    t.feed(&mut d, &callback_update(777, "rd.a_imp")).await;
    t.feed(&mut d, &callback_update(777, "rd.a_mods")).await;
    let answers = t.bodies_for("answerCallbackQuery").await;
    let owner_denials = answers
        .iter()
        .filter(|b| b.contains("Owner") || b.contains("owner"))
        .count();
    assert!(owner_denials >= 2, "owner-only denials: {answers:?}");

    // Ordinary user: denied as not admin.
    t.feed(&mut d, &callback_update(USER_ID, "rd.a_imp")).await;
    let answers = t.bodies_for("answerCallbackQuery").await;
    assert!(
        answers.last().unwrap().contains("admin") || answers.last().unwrap().contains("Admin"),
        "not-admin denial: {answers:?}"
    );
}

#[tokio::test]
async fn owner_modules_list_and_importer_overview() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_mods"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("Modules"), "modules title: {last}");
    assert!(last.contains("Importer"), "importer row: {last}");
    assert!(
        last.contains("rd.a_mods.importer"),
        "module row callback: {last}"
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_mods.importer"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("Importer"), "overview title: {last}");
    assert!(
        last.contains("rd.a_imp.on"),
        "disabled module offers the enable button: {last}"
    );
}

#[tokio::test]
async fn owner_enables_and_disables_module_without_duplicates() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    assert!(
        !rustdepot::services::settings::module_enabled(&t.db.pool, "importer").await,
        "disabled by default"
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.on"))
        .await;
    assert!(rustdepot::services::settings::module_enabled(&t.db.pool, "importer").await);
    let bodies = t.bodies_for("editMessageText").await;
    assert!(
        bodies.last().unwrap().contains("rd.a_imp.off"),
        "enabled module offers the disable button"
    );

    // Enabling again is a no-op, never a duplicate start.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.on"))
        .await;
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.on"))
        .await;

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.off"))
        .await;
    assert!(!rustdepot::services::settings::module_enabled(&t.db.pool, "importer").await);
}

#[tokio::test]
async fn owner_source_screens_and_settings() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100777).await;
    let mut d = t.dispatcher();

    // Sources list.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.src.0"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("UI Channel"), "source listed: {last}");
    assert!(
        last.contains(&format!("rd.a_imp.s.{source_id}")),
        "card callback"
    );

    // Source card.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.s.{source_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("UI Channel"), "card title: {last}");
    assert!(last.contains("Template"), "parser mode shown: {last}");

    // Parser mode change.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.mode.{source_id}.auto")),
    )
    .await;
    assert_eq!(
        source_row(&t, source_id).await.parser_mode(),
        ParserMode::Auto
    );

    // Enabled toggle.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.etog.{source_id}")),
    )
    .await;
    assert!(!source_row(&t, source_id).await.enabled, "source disabled");

    // AI consent toggle.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.atog.{source_id}")),
    )
    .await;
    assert!(
        source_row(&t, source_id).await.allow_ai,
        "ai consent granted"
    );

    // Runs / drafts / errors / stats screens render.
    for data in [
        format!("rd.a_imp.runs.{source_id}.0"),
        format!("rd.a_imp.items.{source_id}.0"),
        format!("rd.a_imp.errs.{source_id}.0"),
        "rd.a_imp.stats".to_string(),
    ] {
        t.feed(&mut d, &callback_update(OWNER_ID, &data)).await;
    }
    let bodies = t.bodies_for("editMessageText").await;
    assert!(bodies.len() >= 4, "all screens rendered: {}", bodies.len());
}

#[tokio::test]
async fn owner_schedule_dialog_sets_interval_and_rejects_garbage() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100778).await;
    let mut d = t.dispatcher();

    // Open the interval prompt.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.schedi.{source_id}")),
    )
    .await;
    let record = rustdepot::services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("dialog stored");
    assert!(record.state.contains("importer_schedule_interval"));

    // Garbage input: validation error, schedule unchanged, dialog kept? The
    // handler clears only on success paths; the error surfaces as a message.
    t.feed(&mut d, &text_update(OWNER_ID, "abc")).await;
    assert_eq!(
        source_row(&t, source_id).await.schedule(),
        ScheduleValue::Manual,
        "garbage must not change the schedule"
    );

    // Valid input sets the interval.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.schedi.{source_id}")),
    )
    .await;
    t.feed(&mut d, &text_update(OWNER_ID, "600")).await;
    assert_eq!(
        source_row(&t, source_id).await.schedule(),
        ScheduleValue::Interval(600)
    );

    // Back to manual via callback.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.schedmd.{source_id}")),
    )
    .await;
    assert_eq!(
        source_row(&t, source_id).await.schedule(),
        ScheduleValue::Manual
    );
}

#[tokio::test]
async fn owner_ai_screen_and_toggle() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.ai"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("Mistral"), "ai screen: {last}");
    assert!(last.contains("rd.a_imp.aitog"), "toggle button: {last}");

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.aitog"))
        .await;
    let settings = rustdepot::services::importer::ImporterSettings::load(&t.db.pool)
        .await
        .unwrap();
    assert!(settings.ai_enabled, "ai enabled after toggle");
}

#[tokio::test]
async fn chat_picker_without_telegram_shows_notice() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    // Module enabled but no TELEGRAM_API_ID/HASH in the test config.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.on"))
        .await;
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.new.0"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains("not connected") || last.contains("Not connected"),
        "notice shown: {last}"
    );
}

#[tokio::test]
async fn importer_dialog_input_denied_for_non_owner_and_cleared() {
    let t = setup_bot().await;
    t.mock_common().await;
    insert_user(&t.db.pool, 777, Role::Admin).await;

    // Plant a persisted importer dialog for the admin (simulates a dialog
    // opened before a role change or a forged state).
    rustdepot::services::dialogs::set_data(
        &t.db.pool,
        777,
        &rustdepot::bot::states::DialogState::ImporterScheduleInterval.as_str(),
        &rustdepot::bot::states::ImporterSourceData { source_id: 1 },
    )
    .await
    .unwrap();

    let mut d = t.dispatcher();
    t.feed(&mut d, &text_update(777, "600")).await;

    // Denied with the owner-only message and the dialog is cleared.
    let bodies = t.bodies_for("sendMessage").await;
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("Owner") || b.contains("owner")),
        "owner-only denial message: {bodies:?}"
    );
    let record = rustdepot::services::dialogs::get(&t.db.pool, 777)
        .await
        .unwrap();
    assert!(record.is_none(), "denied dialog must be cleared");
}

#[tokio::test]
async fn owner_delete_source_flow() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100779).await;
    let mut d = t.dispatcher();

    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.del.{source_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains(&format!("rd.a_imp.dely.{source_id}")),
        "confirm button: {last}"
    );

    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.dely.{source_id}")),
    )
    .await;
    let mut conn = t.db.conn().await;
    let gone = rustdepot::database::repositories::importer::SourceRepo::get(&mut conn, source_id)
        .await
        .unwrap();
    assert!(gone.is_none(), "source deleted");
}

#[tokio::test]
async fn dynamic_content_is_html_escaped_in_admin_screens() {
    let t = setup_bot().await;
    t.mock_common().await;
    // A hostile chat title (Telegram user content) must not inject HTML
    // into the owner's admin screens.
    let source_id = rustdepot::services::importer::create_source(
        &t.db.pool,
        OWNER_ID,
        rustdepot::database::repositories::importer::NewSource {
            kind: "telegram",
            chat_id: -100888,
            chat_title: "<b>evil</b>&\"title\"",
            chat_username: None,
            topic_id: None,
            topic_title: "",
        },
    )
    .await
    .expect("create source")
    .id;
    let mut d = t.dispatcher();

    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.s.{source_id}")),
    )
    .await;
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.del.{source_id}")),
    )
    .await;

    let bodies = t.bodies_for("editMessageText").await;
    let rendered = bodies.last().unwrap();
    assert!(
        !rendered.contains("<b>evil</b>"),
        "raw HTML from a chat title must not reach the message: {rendered}"
    );
    assert!(
        rendered.contains("&lt;b&gt;evil&lt;/b&gt;"),
        "escaped title expected: {rendered}"
    );
}

/// F2: the retry button must pack within the callback codec limits
/// (op + 2 args) and the dispatch must reset the item end to end.
#[tokio::test]
async fn owner_retry_button_resets_failed_item() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();
    let source_id = create_source(&t, -100950).await;

    // A failed item with an exhausted attempt budget.
    let item_id = {
        let mut conn = t.db.conn().await;
        let (item, _) =
            rustdepot::database::repositories::importer::ItemRepo::get_or_create_pending(
                &mut conn, source_id, 77, 0, "sha", None,
            )
            .await
            .expect("item");
        for _ in 0..3 {
            rustdepot::database::repositories::importer::ItemRepo::set_failed(
                &mut conn, item.id, "boom", "sha",
            )
            .await
            .expect("fail");
        }
        item.id
    };

    // The errors screen shows a PACKED retry button (not rd.noop).
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.errs.{source_id}.0")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains(&format!("rd.a_imp.retry.{item_id}.{source_id}")),
        "retry button packed within codec limits: {last}"
    );
    // The retry callback itself must parse within the codec limits (op+2
    // args); a noop fallback would make the button dead.
    let parsed = rustdepot::bot::callback::parse(&format!("rd.a_imp.retry.{item_id}.{source_id}"))
        .expect("retry callback parses");
    assert_eq!(parsed.arg_str(0), Some("retry"));
    assert_eq!(parsed.arg_i64(1), Some(item_id));
    assert_eq!(parsed.arg_i64(2), Some(source_id));

    // Tapping it resets the item to pending with a fresh attempt budget.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.retry.{item_id}.{source_id}")),
    )
    .await;
    let mut conn = t.db.conn().await;
    let item = rustdepot::database::repositories::importer::ItemRepo::require(&mut conn, item_id)
        .await
        .expect("item");
    assert_eq!(item.status().as_str(), "pending");
    assert_eq!(item.attempts, 0);
}

#[tokio::test]
async fn schedule_button_formats_value_placeholder() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100951).await;
    let mut d = t.dispatcher();

    // Manual schedule: button must not leak `{value}`.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.s.{source_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        !last.contains("{value}"),
        "unreplaced {{value}} placeholder in source card: {last}"
    );
    assert!(
        last.contains("Schedule: Manual"),
        "expected formatted schedule button: {last}"
    );

    // Interval schedule: button must substitute the interval value.
    rustdepot::services::importer::set_source_schedule(
        &t.db.pool,
        OWNER_ID,
        source_id,
        ScheduleValue::Interval(600),
    )
    .await
    .unwrap();
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.s.{source_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        !last.contains("{value}"),
        "unreplaced {{value}} placeholder for interval: {last}"
    );
    assert!(
        last.contains("Schedule: every 600s"),
        "expected formatted interval schedule button: {last}"
    );
}

#[tokio::test]
async fn run_history_button_opens_run_details() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100952).await;

    let run_id = {
        let mut conn = t.db.conn().await;
        let run = rustdepot::database::repositories::importer::RunRepo::start(
            &mut conn,
            source_id,
            rustdepot::domain::importer::RunTrigger::Manual,
        )
        .await
        .expect("start run");
        rustdepot::database::repositories::importer::RunRepo::finish(
            &mut conn,
            run.id,
            rustdepot::domain::importer::RunStatus::Cancelled,
            rustdepot::domain::importer::RunCounters {
                fetched: 1,
                imported: 0,
                skipped: 0,
                failed: 0,
                already_done: 0,
            },
            "paused: <ai_not_consented>",
        )
        .await
        .expect("finish run");
        run.id
    };

    let mut d = t.dispatcher();
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.runs.{source_id}.0")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains(&format!("rd.a_imp.rund.{run_id}")),
        "run button must link to run details, not rd.noop: {last}"
    );
    assert!(
        !last.contains("rd.noop"),
        "run history must not use rd.noop: {last}"
    );

    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.rund.{run_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains(&format!("Run #{run_id}")),
        "detail title: {last}"
    );
    assert!(
        last.contains("paused (&lt;ai_not_consented&gt;)"),
        "detail error must be shown, localized, and HTML-escaped: {last}"
    );
    assert!(
        last.contains("UTC"),
        "run detail must show readable UTC dates, not raw unix timestamps: {last}"
    );
    assert!(
        last.contains(&format!("rd.a_imp.runs.{source_id}.0")),
        "back button returns to source runs list: {last}"
    );
}

#[tokio::test]
async fn owner_storage_chat_screen_set_validate_and_reset() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    // Overview links to the storage chat screen.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp")).await;
    let bodies = t.bodies_for("editMessageText").await;
    assert!(
        bodies.last().unwrap().contains("rd.a_imp.storage"),
        "overview shows storage chat button"
    );

    // Default state shows owner chat and no reset button.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.storage"))
        .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("owner's private chat"), "default: {last}");
    assert!(last.contains("rd.a_imp.storset"), "set button: {last}");
    assert!(
        !last.contains("rd.a_imp.storclr"),
        "reset hidden when default"
    );

    // Invalid input (0 and non-numeric) must not persist.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.storset"))
        .await;
    t.feed(&mut d, &text_update(OWNER_ID, "0")).await;
    t.feed(&mut d, &text_update(OWNER_ID, "not-a-number")).await;
    let settings = rustdepot::services::importer::ImporterSettings::load(&t.db.pool)
        .await
        .unwrap();
    assert_eq!(settings.storage_chat_id, None);

    // Valid negative channel/supergroup id persists and shows reset button.
    t.feed(&mut d, &text_update(OWNER_ID, "-1001234567890"))
        .await;
    let settings = rustdepot::services::importer::ImporterSettings::load(&t.db.pool)
        .await
        .unwrap();
    assert_eq!(settings.storage_chat_id, Some(-1001234567890));
    let bodies = t.bodies_for("sendMessage").await;
    let last = bodies.last().unwrap();
    assert!(last.contains("-1001234567890"), "saved id shown: {last}");
    assert!(last.contains("rd.a_imp.storclr"), "reset button shown");

    // Reset button clears back to None (owner private chat).
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp.storclr"))
        .await;
    let settings = rustdepot::services::importer::ImporterSettings::load(&t.db.pool)
        .await
        .unwrap();
    assert_eq!(settings.storage_chat_id, None);
}

#[tokio::test]
async fn errors_screen_shows_deferred_and_legacy_pending_items() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100953).await;

    // 1. Deferred item with recorded reason.
    // 2. Legacy pending item with empty error (v0.4.0 row).
    {
        let mut conn = t.db.conn().await;
        let (deferred, _) =
            rustdepot::database::repositories::importer::ItemRepo::get_or_create_pending(
                &mut conn, source_id, 10, 0, "sha1", None,
            )
            .await
            .unwrap();
        rustdepot::database::repositories::importer::ItemRepo::set_deferred(
            &mut conn,
            deferred.id,
            "deferred:ai_not_consented",
        )
        .await
        .unwrap();
        rustdepot::database::repositories::importer::ItemRepo::get_or_create_pending(
            &mut conn, source_id, 11, 0, "sha2", None,
        )
        .await
        .unwrap();
    }

    let mut d = t.dispatcher();
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.errs.{source_id}.0")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains("#10") && last.contains("deferred (AI not allowed for this source)"),
        "deferred item and localized reason must appear in errors screen: {last}"
    );
    assert!(
        last.contains("#11") && last.contains("pending"),
        "legacy pending item must appear in errors screen: {last}"
    );
}

#[tokio::test]
async fn owner_rescan_history_resets_cursor_preserving_items() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100954).await;

    // Advance high-water mark and record an imported item.
    {
        let mut conn = t.db.conn().await;
        rustdepot::database::repositories::importer::SourceRepo::set_progress(
            &mut conn,
            source_id,
            500,
            1_700_000_000,
        )
        .await
        .unwrap();
        rustdepot::database::repositories::importer::ItemRepo::get_or_create_pending(
            &mut conn, source_id, 42, 0, "sha42", None,
        )
        .await
        .unwrap();
    }

    let mut d = t.dispatcher();
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.s.{source_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    assert!(
        bodies
            .last()
            .unwrap()
            .contains(&format!("rd.a_imp.rescan.{source_id}")),
        "source card shows rescan button"
    );

    // Confirmation screen.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.rescan.{source_id}")),
    )
    .await;
    let bodies = t.bodies_for("editMessageText").await;
    assert!(
        bodies
            .last()
            .unwrap()
            .contains(&format!("rd.a_imp.rescany.{source_id}")),
        "confirm button wired to rescany"
    );

    // Confirm resets last_message_id to 0 while keeping import_items.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_imp.rescany.{source_id}")),
    )
    .await;
    let source = source_row(&t, source_id).await;
    assert_eq!(source.last_message_id, 0, "cursor reset to 0");
    let mut conn = t.db.conn().await;
    let item = rustdepot::database::repositories::importer::ItemRepo::get_by_message(
        &mut conn, source_id, 42,
    )
    .await
    .unwrap();
    assert!(item.is_some(), "existing item row preserved for dedup");
}

#[tokio::test]
async fn repeated_identical_callback_skips_redundant_edit() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp")).await;
    let after_first = t.bodies_for("editMessageText").await.len();
    assert_eq!(after_first, 1);

    // Repeating the exact same callback on the same message must not issue
    // a duplicate editMessageText (which causes TelegramBadRequest: message
    // is not modified and an ERROR log inside telers).
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_imp")).await;
    let after_second = t.bodies_for("editMessageText").await.len();
    assert_eq!(
        after_second, after_first,
        "identical edit payload must be deduplicated"
    );
}

#[tokio::test]
async fn duplicate_source_returns_localized_message() {
    let t = setup_bot().await;
    t.mock_common().await;
    let source_id = create_source(&t, -100955).await;
    assert!(source_id > 0);

    // Service conflict is mapped to the localized UI key in locales.
    let err = rustdepot::services::importer::create_source(
        &t.db.pool,
        OWNER_ID,
        rustdepot::database::repositories::importer::NewSource {
            kind: "telegram",
            chat_id: -100955,
            chat_title: "UI Channel",
            chat_username: Some("uichannel"),
            topic_id: None,
            topic_title: "",
        },
    )
    .await
    .expect_err("duplicate source must fail with conflict");
    assert!(matches!(err, rustdepot::error::AppError::Conflict(_)));

    let r = rustdepot::bot::rendering::Renderer::new(&t.app.locales, "en");
    let msg = r.t("admin.imp.source_already_exists");
    assert!(
        msg.contains("already configured"),
        "expected localized duplicate message: {msg}"
    );
}
