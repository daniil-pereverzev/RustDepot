//! Rich Messages integration tests through the real router and Telers HTTP
//! serialization. Telegram is a local mock, not a live Bot API verification.

mod common;

use common::*;
use rustdepot::bot::branding;
use rustdepot::bot::navigation::{self, Target, View};
use rustdepot::bot::rendering::Renderer;
use rustdepot::bot::states::DialogState;
use rustdepot::database::repositories::categories::CategoryRepo;
use rustdepot::database::repositories::settings::SettingsRepo;
use rustdepot::localization::Locales;
use rustdepot::services::{self, localization as localization_service};

#[tokio::test]
async fn design_pack_bootstrap_uses_telegram_order_and_reuses_registry() {
    let t = setup_bot().await;
    t.mock_telegram_error_once("editMessageText", "Bad Request: CUSTOM_EMOJI_INVALID")
        .await;
    mount_classic(&t, message_result()).await;
    let pack = services::emoji::DESIGN_PACK;
    let stickers: Vec<_> = (1..=200)
        .map(|position| {
            serde_json::json!({
                "type": "custom_emoji",
                "file_id": format!("file-{position}"),
                "file_unique_id": format!("unique-{position}"),
                "width": 100, "height": 100, "is_video": false, "is_animated": false,
                "custom_emoji_id": (8000 + position).to_string(), "emoji": "⚡"
            })
        })
        .collect();
    t.mock_method("getStickerSet", serde_json::json!({
        "name": pack, "title": "Design pack", "sticker_type": "custom_emoji", "stickers": stickers
    })).await;
    for _ in 0..2 {
        rustdepot::bot::emoji::initialize(&t.app, &t.bot)
            .await
            .unwrap();
    }
    assert_eq!(t.bodies_for("getStickerSet").await.len(), 1);
    assert!(
        services::settings::view(&t.db.pool)
            .await
            .unwrap()
            .emoji_pack
            .is_none()
    );

    let mut dispatcher = t.dispatcher();
    t.feed(&mut dispatcher, &text_update(USER_ID, "/start"))
        .await;
    let sent = t.bodies_for("sendMessage").await;
    assert_eq!(sent.len(), 1);
    for id in ["8034", "8039", "8168", "8158"] {
        assert!(
            sent[0].contains(&format!("\"icon_custom_emoji_id\":\"{id}\"")),
            "{sent:?}"
        );
    }
    assert!(
        sent[0].contains("tg-emoji") && sent[0].contains("8005"),
        "{sent:?}"
    );
    assert!(!sent[0].contains("📁 ChatGPT"), "{sent:?}");

    let footer = Renderer::new(&t.app.locales, "en").footer_view();
    navigation::show(
        &t.app,
        &t.bot,
        USER_ID,
        Target::EditText(1),
        View::text("Credits".into(), None).with_footer(footer),
    )
    .await
    .unwrap();
    let edits = t.bodies_for("editMessageText").await;
    assert_eq!(edits.len(), 2, "{edits:?}");
    assert!(edits[0].contains("tg-emoji"));
    assert!(!edits[1].contains("tg-emoji"));
    assert!(edits[1].contains("⚡ Project sponsor"));
    assert!(edits[1].contains("https://t.me/Zil6n"));
}

async fn mount_classic(t: &TestBot, edit_result: serde_json::Value) {
    t.mock_method("answerCallbackQuery", serde_json::json!(true))
        .await;
    t.mock_method("sendMessage", message_result()).await;
    t.mock_method("editMessageText", edit_result).await;
    t.mock_method("editMessageCaption", message_result()).await;
    t.mock_method("sendPhoto", photo_message_result()).await;
    t.mock_method("sendDocument", document_message_result())
        .await;
    t.mock_method("editMessageMedia", photo_message_result())
        .await;
}

#[tokio::test]
async fn rich_main_menu_and_language_change_use_rich_send_and_edit() {
    let t = setup_bot().await;
    mount_classic(&t, rich_message_result()).await;
    t.mock_method("sendRichMessage", rich_message_result())
        .await;
    t.enable_rich().await;
    services::localization::set_override(
        &t.db.pool,
        "ru",
        localization_service::GREETING,
        "RU CUSTOM GREETING",
    )
    .await
    .unwrap();
    services::localization::set_override(
        &t.db.pool,
        "ru",
        localization_service::FOOTER_HOSTED_BY,
        "RU FOOTER",
    )
    .await
    .unwrap();
    t.app.locales.set_override(
        "ru",
        localization_service::GREETING,
        "RU CUSTOM GREETING".into(),
    );
    t.app.locales.set_override(
        "ru",
        localization_service::FOOTER_HOSTED_BY,
        "RU FOOTER".into(),
    );
    let mut d = t.dispatcher();

    t.feed(&mut d, &text_update(USER_ID, "/start")).await;

    let sent = t.bodies_for("sendRichMessage").await;
    assert_eq!(sent.len(), 1, "main menu uses sendRichMessage: {sent:?}");
    assert!(sent[0].contains("rich_message"));
    assert!(sent[0].contains("blocks"));
    assert!(sent[0].contains("rd.cat."));
    assert!(sent[0].contains("pullquote"));
    assert!(sent[0].contains("https://foxter.net"));
    assert!(sent[0].contains("prompts, jailbreaks and system instructions"));
    assert!(t.bodies_for("sendMessage").await.is_empty());

    // Both updates carry a real MessageRichMessage payload. Deserialization
    // must select Target::EditRich and editMessageText must carry rich_message.
    t.feed(&mut d, &callback_update_on_rich(USER_ID, "rd.lang"))
        .await;
    t.feed(&mut d, &callback_update_on_rich(USER_ID, "rd.lang_set.ru"))
        .await;

    let edits = t.bodies_for("editMessageText").await;
    assert_eq!(edits.len(), 2, "language screens edit the rich message");
    assert!(edits.iter().all(|body| body.contains("rich_message")));
    assert!(edits.iter().all(|body| body.contains("blocks")));
    let last = edits.last().expect("language result edit");
    assert!(last.contains("RU CUSTOM GREETING"), "{last}");
    assert!(last.contains("RU FOOTER"), "{last}");
    assert!(!last.contains("prompts, jailbreaks and system instructions"));
    assert_eq!(
        t.bodies_for("sendRichMessage").await.len(),
        1,
        "language navigation must not send another new message"
    );
}

#[tokio::test]
async fn rich_bundled_banners_edit_in_one_message_and_cache_real_file_ids() {
    let t = setup_bot().await;
    mount_classic(&t, rich_photo_message_result("category-file")).await;
    t.mock_method("sendRichMessage", rich_photo_message_result("prompt-file"))
        .await;
    t.enable_rich().await;
    t.enable_branding().await;
    let category_id = {
        let mut conn = t.db.conn().await;
        CategoryRepo::list_all(&mut conn)
            .await
            .unwrap()
            .into_iter()
            .find(|category| category.name == "Claude")
            .expect("seeded Claude category")
            .id
    };
    let mut d = t.dispatcher();

    t.feed(&mut d, &text_update(USER_ID, "/start")).await;

    let sent = t.bodies_for("sendRichMessage").await;
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].contains("PromptDepot.png"),
        "embedded PromptDepot artwork must be uploaded"
    );
    let main_key = branding::main_menu_asset().cache_key_for(t.db.config.bot_id());
    let cached = {
        let mut conn = t.db.conn().await;
        SettingsRepo::get(&mut conn, &main_key).await.unwrap()
    };
    assert_eq!(cached.as_deref(), Some("prompt-file"));

    t.feed(
        &mut d,
        &callback_update_on_rich(USER_ID, &format!("rd.cat.{category_id}.0.0")),
    )
    .await;

    let edits = t.bodies_for("editMessageText").await;
    assert_eq!(edits.len(), 1, "category changes the same rich message");
    assert!(edits[0].contains("rich_message"));
    assert!(edits[0].contains("Claude.png"), "category artwork uploaded");
    assert_eq!(t.bodies_for("sendRichMessage").await.len(), 1);
    let claude = branding::for_category("Claude").expect("Claude asset");
    let cached = {
        let mut conn = t.db.conn().await;
        SettingsRepo::get(&mut conn, &claude.cache_key_for(t.db.config.bot_id()))
            .await
            .unwrap()
    };
    assert_eq!(cached.as_deref(), Some("category-file"));

    // Back uses the cached PromptDepot file id rather than uploading bytes again.
    t.feed(&mut d, &callback_update_on_rich(USER_ID, "rd.menu.0"))
        .await;
    let edits = t.bodies_for("editMessageText").await;
    let last = edits.last().expect("back edit");
    assert!(last.contains("rich_message"));
    assert!(last.contains("prompt-file"), "cached main banner reused");
    assert!(!last.contains("PromptDepot.png"));
    assert_eq!(t.bodies_for("sendRichMessage").await.len(), 1);
    let cached = {
        let mut conn = t.db.conn().await;
        SettingsRepo::get(&mut conn, &main_key).await.unwrap()
    };
    assert_eq!(cached.as_deref(), Some("prompt-file"));
}

#[tokio::test]
async fn rich_api_failure_falls_back_once_and_disables_rich_for_the_process() {
    let t = setup_bot().await;
    mount_classic(&t, message_result()).await;
    t.mock_telegram_error(
        "sendRichMessage",
        "Bad Request: rich messages are unsupported",
    )
    .await;
    t.enable_rich().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &text_update(USER_ID, "/start")).await;

    assert!(!t.app.rich_messages_enabled());
    assert_eq!(t.bodies_for("sendRichMessage").await.len(), 1);
    let classic = t.bodies_for("sendMessage").await;
    assert_eq!(classic.len(), 1, "the same view is retried as classic");
    assert!(classic[0].contains("Foxter"));

    t.feed(&mut d, &callback_update(USER_ID, "rd.latest.0"))
        .await;
    assert_eq!(
        t.bodies_for("sendRichMessage").await.len(),
        1,
        "later views do not retry the rejected rich method"
    );
    assert_eq!(t.bodies_for("editMessageText").await.len(), 1);
}

#[tokio::test]
async fn admin_localization_edit_preview_authorization_and_reset_work() {
    let t = setup_bot().await;
    t.mock_common().await;
    t.enable_rich().await;
    let embedded = Locales::load_embedded().unwrap();
    let default_greeting = embedded.get("ru", localization_service::GREETING);
    let custom = "<b>Привет</b> &amp; добро";
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.ge"))
        .await;
    let dialog = services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("localization dialog persisted");
    assert_eq!(
        DialogState::parse(&dialog.state),
        Some(DialogState::LocalizationEdit)
    );

    t.feed(&mut d, &text_update(OWNER_ID, custom)).await;
    assert_eq!(
        t.app.locales.get("ru", localization_service::GREETING),
        custom
    );
    assert!(
        services::dialogs::get(&t.db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_none()
    );
    let stored = localization_service::load_overrides(&t.db.pool)
        .await
        .unwrap();
    assert!(stored.iter().any(|(locale, key, value)| {
        locale == "ru" && key == localization_service::GREETING && value == custom
    }));

    // A forged non-admin reset callback is denied before it can change data.
    t.feed(&mut d, &callback_update(USER_ID, "rd.a_loc.ru.gry"))
        .await;
    assert_eq!(
        t.app.locales.get("ru", localization_service::GREETING),
        custom
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.gp"))
        .await;
    let previews = t.bodies_for("sendRichMessage").await;
    assert_eq!(previews.len(), 1, "greeting preview uses rich rendering");
    assert!(previews[0].contains("Привет"));
    assert!(previews[0].contains("bold"));

    // Return from the rich preview, ask for confirmation, and verify that the
    // confirmation screen itself has not reset anything.
    t.feed(&mut d, &callback_update_on_rich(OWNER_ID, "rd.a_loc.ru"))
        .await;
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.gr"))
        .await;
    assert_eq!(
        t.app.locales.get("ru", localization_service::GREETING),
        custom
    );
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.gry"))
        .await;

    assert_eq!(
        t.app.locales.get("ru", localization_service::GREETING),
        default_greeting
    );
    let stored = localization_service::load_overrides(&t.db.pool)
        .await
        .unwrap();
    assert!(
        !stored
            .iter()
            .any(|(locale, key, _)| locale == "ru" && key == localization_service::GREETING)
    );
}

#[tokio::test]
async fn admin_global_rich_branding_and_title_toggles_persist() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_toggle.rich"))
        .await;
    assert!(t.app.rich_messages_enabled());
    assert!(
        services::settings::view(&t.db.pool)
            .await
            .unwrap()
            .rich_menu_enabled
    );
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_toggle.rich"))
        .await;
    assert!(!t.app.rich_messages_enabled());
    assert!(
        !services::settings::view(&t.db.pool)
            .await
            .unwrap()
            .rich_menu_enabled
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_toggle.branding"))
        .await;
    assert!(
        services::settings::view(&t.db.pool)
            .await
            .unwrap()
            .branding_enabled
    );
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_toggle.branding"))
        .await;
    assert!(
        !services::settings::view(&t.db.pool)
            .await
            .unwrap()
            .branding_enabled
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_toggle.title"))
        .await;
    assert!(
        services::settings::view(&t.db.pool)
            .await
            .unwrap()
            .menu_title_enabled
    );
}

#[tokio::test]
async fn stale_or_foreign_cached_file_ids_are_not_reused() {
    let t = setup_bot().await;
    mount_classic(&t, rich_photo_message_result("fresh-file")).await;
    let asset = branding::main_menu_asset();
    let own_key = asset.cache_key_for(t.db.config.bot_id());
    let foreign_key = asset.cache_key_for("999999");
    {
        let mut conn = t.db.conn().await;
        SettingsRepo::set(&mut conn, &own_key, "stale-file")
            .await
            .unwrap();
        SettingsRepo::set(&mut conn, &foreign_key, "foreign-file")
            .await
            .unwrap();
    }
    // Equal-priority wiremock mocks run in mounting order: fail the first
    // request once, then allow the embedded-byte retry to succeed.
    t.mock_telegram_error_once(
        "sendRichMessage",
        "Bad Request: wrong file identifier/HTTP URL specified",
    )
    .await;
    t.mock_method("sendRichMessage", rich_photo_message_result("fresh-file"))
        .await;
    t.enable_rich().await;
    t.enable_branding().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &text_update(USER_ID, "/start")).await;

    let requests = t.bodies_for("sendRichMessage").await;
    assert_eq!(requests.len(), 2, "stale id must be retried once");
    assert!(requests[0].contains("stale-file"));
    assert!(!requests[0].contains("PromptDepot.png"));
    assert!(
        requests[1].contains("PromptDepot.png"),
        "retry must upload the embedded artwork"
    );
    assert!(requests.iter().all(|body| !body.contains("foreign-file")));
    assert!(
        t.app.rich_messages_enabled(),
        "a stale file id is not a rich-protocol failure"
    );
    let cached = {
        let mut conn = t.db.conn().await;
        SettingsRepo::get(&mut conn, &own_key).await.unwrap()
    };
    assert_eq!(cached.as_deref(), Some("fresh-file"));
    let foreign = {
        let mut conn = t.db.conn().await;
        SettingsRepo::get(&mut conn, &foreign_key).await.unwrap()
    };
    assert_eq!(foreign.as_deref(), Some("foreign-file"));
}

#[tokio::test]
async fn localization_back_and_navigation_cancel_pending_edits() {
    let t = setup_bot().await;
    t.mock_common().await;
    let embedded = Locales::load_embedded().unwrap();
    let default_greeting = embedded.get("ru", localization_service::GREETING);
    let default_host = embedded.get("ru", localization_service::FOOTER_HOSTING_NAME);
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.ge"))
        .await;
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru"))
        .await;
    assert!(
        services::dialogs::get(&t.db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_none(),
        "Back clears the persisted edit"
    );
    t.feed(&mut d, &text_update(OWNER_ID, "MUST NOT SAVE"))
        .await;
    assert_eq!(
        t.app.locales.get("ru", localization_service::GREETING),
        default_greeting
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.ge"))
        .await;
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.uk"))
        .await;
    assert!(
        services::dialogs::get(&t.db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_none()
    );
    t.feed(&mut d, &text_update(OWNER_ID, "MUST NOT SAVE"))
        .await;
    assert_eq!(
        t.app.locales.get("ru", localization_service::GREETING),
        default_greeting
    );

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.fe.hn"))
        .await;
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.ff"))
        .await;
    assert!(
        services::dialogs::get(&t.db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_none()
    );
    t.feed(&mut d, &text_update(OWNER_ID, "MUST NOT SAVE"))
        .await;
    assert_eq!(
        t.app
            .locales
            .get("ru", localization_service::FOOTER_HOSTING_NAME),
        default_host
    );
    let stored = localization_service::load_overrides(&t.db.pool)
        .await
        .unwrap();
    assert!(!stored.iter().any(|(_, _, value)| value == "MUST NOT SAVE"));
}

#[tokio::test]
async fn stale_localization_back_preserves_a_newer_unrelated_dialog() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru.ge"))
        .await;
    let replacement = rustdepot::bot::states::MaterialNewData::new();
    services::dialogs::set_data(
        &t.db.pool,
        OWNER_ID,
        &DialogState::MaterialNew.as_str(),
        &replacement,
    )
    .await
    .unwrap();
    let before = services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("replacement dialog");

    // This is the Back button from the older localization-edit message.
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_loc.ru"))
        .await;

    let after = services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("stale Back must not delete the replacement dialog");
    assert_eq!(after.state, before.state);
    assert_eq!(after.data, before.data);
    assert_eq!(
        DialogState::parse(&after.state),
        Some(DialogState::MaterialNew)
    );
}

#[tokio::test]
async fn flood_backoff_does_not_block_a_different_bundled_asset() {
    let t = setup_bot().await;
    t.enable_rich().await;
    t.mock_telegram_retry_after_once("sendRichMessage", 2).await;
    t.mock_method("sendRichMessage", rich_photo_message_result("cached-file"))
        .await;

    let app = t.app.clone();
    let bot = t.bot.clone();
    let first = tokio::spawn(async move {
        navigation::show(
            &app,
            &bot,
            USER_ID,
            Target::New,
            View::user_asset(branding::main_menu_asset(), "Menu".into(), None),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if !t.bodies_for("sendRichMessage").await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first asset request started");

    let app = t.app.clone();
    let bot = t.bot.clone();
    let second = tokio::spawn(async move {
        navigation::show(
            &app,
            &bot,
            USER_ID + 1,
            Target::New,
            View::user_asset(
                branding::for_category("Claude").unwrap(),
                "Menu".into(),
                None,
            ),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(1), second)
        .await
        .expect("a different asset must not wait for the first asset's backoff")
        .expect("second task joined")
        .expect("second asset sent");

    tokio::time::timeout(std::time::Duration::from_secs(5), first)
        .await
        .expect("first asset retried after backoff")
        .expect("first task joined")
        .expect("first asset sent");
    assert_eq!(t.bodies_for("sendRichMessage").await.len(), 3);
}

fn reply_markup_field(body: &str) -> serde_json::Value {
    let marker = "name=\"reply_markup\"";
    let start = body
        .find(marker)
        .unwrap_or_else(|| panic!("reply_markup missing in body: {body}"));
    let after_headers = &body[start..];
    let (header_end, sep_len) = after_headers
        .find("\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| after_headers.find("\n\n").map(|i| (i, 2)))
        .unwrap_or_else(|| panic!("reply_markup headers missing in body: {body}"));
    let raw = after_headers[header_end + sep_len..]
        .lines()
        .next()
        .unwrap_or_else(|| panic!("reply_markup value missing in body: {body}"))
        .trim();
    serde_json::from_str(raw).unwrap_or_else(|e| panic!("invalid reply_markup JSON {raw:?}: {e}"))
}

#[tokio::test]
async fn retry_after_preserves_the_custom_emoji_fallback() {
    let t = setup_bot().await;
    t.mock_telegram_error_once("sendMessage", "Bad Request: can't use custom emoji")
        .await;
    t.mock_telegram_retry_after_once("sendMessage", 1).await;
    t.mock_method("sendMessage", message_result()).await;
    let markup = telers::types::InlineKeyboardMarkup::new(vec![vec![
        telers::types::InlineKeyboardButton::new("Category")
            .callback_data("rd.cat.1")
            .icon_custom_emoji_id("303"),
    ]]);

    let result = navigation::show(
        &t.app,
        &t.bot,
        USER_ID,
        Target::New,
        View::text("Menu".into(), Some(markup)),
    )
    .await;

    assert!(result.is_ok(), "retry failed: {result:?}");
    assert!(!t.app.icons_enabled());
    let requests = t.bodies_for("sendMessage").await;
    assert_eq!(requests.len(), 3, "emoji error, backoff, then success");
    assert!(
        reply_markup_field(&requests[0])
            .to_string()
            .contains("icon_custom_emoji_id")
    );
    for body in &requests[1..] {
        let reply_markup = reply_markup_field(body).to_string();
        assert!(
            !reply_markup.contains("icon_custom_emoji_id"),
            "{reply_markup}"
        );
        assert!(
            !reply_markup.contains("303"),
            "rejected icon id returned: {reply_markup}"
        );
    }
}

#[tokio::test]
async fn emoji_rejection_retries_plain_when_icons_are_disabled_in_flight() {
    let t = setup_bot().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(format!(
            "/bot{TEST_TOKEN}/sendMessage"
        )))
        .respond_with(
            wiremock::ResponseTemplate::new(400)
                .set_body_json(serde_json::json!({
                    "ok": false,
                    "error_code": 400,
                    "description": "Bad Request: can't use custom emoji",
                }))
                .set_delay(std::time::Duration::from_millis(1_500)),
        )
        .up_to_n_times(1)
        .mount(&t.mock)
        .await;
    t.mock_method("sendMessage", message_result()).await;
    let markup = telers::types::InlineKeyboardMarkup::new(vec![vec![
        telers::types::InlineKeyboardButton::new("Category")
            .callback_data("rd.cat.1")
            .icon_custom_emoji_id("303"),
    ]]);
    let app = t.app.clone();
    let bot = t.bot.clone();
    let task = tokio::spawn(async move {
        navigation::show(
            &app,
            &bot,
            USER_ID,
            Target::New,
            View::text("Menu".into(), Some(markup)),
        )
        .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if !t.bodies_for("sendMessage").await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first request started");
    // Simulate a different request disabling the process-wide fallback while
    // this request is waiting for Telegram's emoji rejection.
    t.app.disable_icons();

    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("plain retry completed")
        .expect("task joined")
        .expect("emoji rejection must still receive a plain retry");
    let requests = t.bodies_for("sendMessage").await;
    assert_eq!(requests.len(), 2);
    let first_markup = reply_markup_field(&requests[0]).to_string();
    let retry_markup = reply_markup_field(&requests[1]).to_string();
    assert!(first_markup.contains("icon_custom_emoji_id"));
    assert!(!retry_markup.contains("icon_custom_emoji_id"));
    assert!(!retry_markup.contains("303"));
}

#[tokio::test]
async fn overlimit_classic_views_are_rejected_before_any_http_request() {
    let t = setup_bot().await;
    let text = navigation::show(
        &t.app,
        &t.bot,
        USER_ID,
        Target::New,
        View::text("x".repeat(4_097), None),
    )
    .await;
    assert!(text.is_err());
    let caption = navigation::show(
        &t.app,
        &t.bot,
        USER_ID,
        Target::New,
        View::photo("banner".into(), "x".repeat(1_025), None),
    )
    .await;
    assert!(caption.is_err());
    assert!(
        t.requests().await.is_empty(),
        "invalid classic lengths must never reach Telegram"
    );
}
