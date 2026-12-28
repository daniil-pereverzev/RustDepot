//! End-to-end handler tests: real updates flow through the real router into
//! services and the database, while the telegram API is a local mock server.
//! These are integration tests with a mocked HTTP transport — not live API
//! tests (those require a real bot token and are manual).

mod common;

use common::*;
use rustdepot::database::repositories::categories::CategoryRepo;
use rustdepot::database::repositories::materials::{MaterialRepo, NewMaterial, NewMediaFile};
use rustdepot::database::repositories::users::UserRepo;
use rustdepot::domain::Role;

#[tokio::test]
async fn start_creates_user_and_shows_main_menu() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &text_update(USER_ID, "/start")).await;

    // User was upserted.
    let mut conn = t.db.conn().await;
    let user = UserRepo::get(&mut conn, USER_ID).await.unwrap();
    assert!(user.is_some(), "user upserted on /start");
    assert_eq!(user.unwrap().role, Role::User);
    drop(conn);

    // A sendMessage request with the main menu text was made.
    let bodies = t.bodies_for("sendMessage").await;
    assert_eq!(bodies.len(), 1, "one sendMessage request");
    let body = &bodies[0];
    assert!(
        body.contains("Project sponsor"),
        "menu shows the credits: {body}"
    );
    assert!(!body.contains("<b>RustDepot</b>"));
    assert!(body.contains("inline_keyboard"), "menu has keyboard");
}

#[tokio::test]
async fn main_menu_lists_root_categories_with_callback_data() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &text_update(USER_ID, "/start")).await;

    let bodies = t.bodies_for("sendMessage").await;
    let body = &bodies[0];
    // Default seed categories appear as buttons with our callback codec.
    assert!(body.contains("rd.cat."), "category buttons present: {body}");
    assert!(body.contains("ChatGPT"), "seeded category visible");
    assert!(body.contains("rd.search"), "search button present");
    assert!(body.contains("rd.latest.0"), "latest button present");
}

#[tokio::test]
async fn non_admin_callback_is_denied_and_audited() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(USER_ID, "rd.a_menu")).await;

    // Denied via answerCallbackQuery, no admin panel edit.
    let answers = t.bodies_for("answerCallbackQuery").await;
    assert_eq!(answers.len(), 1);
    assert!(
        answers[0].contains("Administrator"),
        "denied message: {}",
        answers[0]
    );
    assert!(t.bodies_for("editMessageText").await.is_empty());

    // Audit log recorded the denial.
    let mut conn = t.db.conn().await;
    let entries =
        rustdepot::database::repositories::audit::AuditRepo::list_recent(&mut conn, 10, 0)
            .await
            .unwrap();
    assert!(
        entries.iter().any(|e| e.result == "denied"),
        "denial audited"
    );
}

#[tokio::test]
async fn owner_opens_admin_panel() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_menu"))
        .await;

    let bodies = t.bodies_for("editMessageText").await;
    assert_eq!(bodies.len(), 1, "admin menu edited into message");
    let body = &bodies[0];
    assert!(body.contains("Admin panel"), "admin title: {body}");
    assert!(body.contains("rd.a_mnew"), "add material button");
    assert!(body.contains("rd.a_admins"), "owner sees admins button");
}

#[tokio::test]
async fn admin_without_owner_role_cannot_see_admin_management() {
    let t = setup_bot().await;
    t.mock_common().await;
    insert_user(&t.db.pool, 777, Role::Admin).await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(777, "rd.a_menu")).await;

    let bodies = t.bodies_for("editMessageText").await;
    assert_eq!(bodies.len(), 1);
    assert!(
        !bodies[0].contains("rd.a_admins"),
        "admins button hidden from admins"
    );

    // Owner-only action is denied even for admins.
    t.feed(&mut d, &callback_update(777, "rd.a_admins")).await;
    let answers = t.bodies_for("answerCallbackQuery").await;
    let last = answers.last().unwrap();
    assert!(last.contains("Owner"), "owner-only denial: {last}");
}

#[tokio::test]
async fn malformed_callback_is_answered_as_stale() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(USER_ID, "garbage!!!"))
        .await;

    let answers = t.bodies_for("answerCallbackQuery").await;
    assert_eq!(answers.len(), 1);
    assert!(
        answers[0].contains("outdated"),
        "stale answer: {}",
        answers[0]
    );
    assert!(t.bodies_for("editMessageText").await.is_empty());
}

#[tokio::test]
async fn file_delivery_sends_file_and_counts_download() {
    let t = setup_bot().await;
    t.mock_common().await;

    // Prepare a published material with one file.
    let (material_id, file_id) = {
        let mut conn = t.db.conn().await;
        let cat = CategoryRepo::create(&mut conn, None, "Models", "", 10)
            .await
            .unwrap();
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title: "Pack",
                description: "Desc",
                version: None,
                status_id: None,
            },
        )
        .await
        .unwrap();
        MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
            .await
            .unwrap();
        let file = MaterialRepo::add_file(
            &mut conn,
            mat.id,
            NewMediaFile {
                file_id: "BAADAAADqO4GAgAD",
                file_unique_id: "AQAD-unique-1",
                file_name: Some("pack.zip"),
                mime_type: Some("application/zip"),
                size_bytes: Some(100),
                kind: "document",
                position: 0,
            },
        )
        .await
        .unwrap();
        MaterialRepo::set_published(&mut conn, mat.id, true)
            .await
            .unwrap();
        (mat.id, file.id)
    };

    let mut d = t.dispatcher();
    t.feed(
        &mut d,
        &callback_update(USER_ID, &format!("rd.file.{material_id}.{file_id}")),
    )
    .await;

    // File was sent by file_id.
    let docs = t.bodies_for("sendDocument").await;
    assert_eq!(docs.len(), 1, "one sendDocument request");
    assert!(
        docs[0].contains("BAADAAADqO4GAgAD"),
        "file sent by id: {}",
        docs[0]
    );

    // Download counted AFTER the successful send.
    let mut conn = t.db.conn().await;
    let mat = MaterialRepo::require(&mut conn, material_id).await.unwrap();
    assert_eq!(mat.downloads, 1, "download counter incremented");
    let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM download_events")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(events, 1, "download event recorded");
}

#[tokio::test]
async fn unpublished_material_is_not_accessible_via_stale_button() {
    let t = setup_bot().await;
    t.mock_common().await;

    let material_id = {
        let mut conn = t.db.conn().await;
        let cat = CategoryRepo::create(&mut conn, None, "Models", "", 10)
            .await
            .unwrap();
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title: "Secret",
                description: "Desc",
                version: None,
                status_id: None,
            },
        )
        .await
        .unwrap();
        MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
            .await
            .unwrap();
        mat.id // never published
    };

    let mut d = t.dispatcher();
    t.feed(
        &mut d,
        &callback_update(USER_ID, &format!("rd.mat.{material_id}.m")),
    )
    .await;

    // Unavailable notice, no card content.
    let sent = t.bodies_for("sendMessage").await;
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].contains("no longer available"),
        "unavailable notice: {}",
        sent[0]
    );
    assert!(!sent[0].contains("Secret"));
}

#[tokio::test]
async fn search_dialog_flow_works_end_to_end() {
    let t = setup_bot().await;
    t.mock_common().await;

    // Published, searchable material.
    {
        let mut conn = t.db.conn().await;
        let cat = CategoryRepo::create(&mut conn, None, "Models", "", 10)
            .await
            .unwrap();
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title: "Awesome Prompts",
                description: "Collection",
                version: None,
                status_id: None,
            },
        )
        .await
        .unwrap();
        MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
            .await
            .unwrap();
        MaterialRepo::set_published(&mut conn, mat.id, true)
            .await
            .unwrap();
        rustdepot::services::catalog::rebuild_search_index(&mut conn, mat.id)
            .await
            .unwrap();
    }

    let mut d = t.dispatcher();
    // Start search via button.
    t.feed(&mut d, &callback_update(USER_ID, "rd.search")).await;
    // Dialog persisted.
    let record = rustdepot::services::dialogs::get(&t.db.pool, USER_ID)
        .await
        .unwrap();
    assert!(record.is_some(), "search dialog stored");

    // User types the query.
    t.feed(&mut d, &text_update(USER_ID, "awesome")).await;

    let sent = t.bodies_for("sendMessage").await;
    let last = sent.last().unwrap();
    assert!(
        last.contains("Awesome Prompts") || last.contains("awesome"),
        "results shown: {last}"
    );
    assert!(last.contains("rd.mat."), "result buttons present: {last}");
}

#[tokio::test]
async fn admin_dialog_survives_restart() {
    let t = setup_bot().await;
    t.mock_common().await;

    let category_id = {
        let mut conn = t.db.conn().await;
        CategoryRepo::create(&mut conn, None, "Wiz", "", 10)
            .await
            .unwrap()
            .id
    };

    // Start the wizard as owner.
    let mut d = t.dispatcher();
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_mnew"))
        .await;

    let record = rustdepot::services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("wizard dialog stored");
    assert!(record.state.contains("material_new"));

    // Simulate a restart: brand new dispatcher + AppState over the SAME db.
    let locales = rustdepot::localization::Locales::load_embedded().unwrap();
    let app2 =
        rustdepot::bot::app_state::AppState::new(t.db.pool.clone(), t.db.config.clone(), locales);
    let bot2 = t.bot.clone();
    let mut d2 = Dispatcher::builder()
        .main_router(rustdepot::bot::build_router().configure_default())
        .bot(bot2.clone())
        .extension(app2)
        .build();

    // The wizard continues from the persisted state.
    t.feed(
        &mut d2,
        &callback_update(OWNER_ID, &format!("rd.a_mcat.{category_id}")),
    )
    .await;

    let record = rustdepot::services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("dialog still present");
    let data: rustdepot::bot::states::MaterialNewData =
        rustdepot::services::dialogs::parse_data(&record).unwrap();
    assert_eq!(
        data.draft.category_ids,
        vec![category_id],
        "toggle persisted"
    );
}

#[tokio::test]
async fn language_change_updates_user_locale() {
    let t = setup_bot().await;
    t.mock_common().await;
    let mut d = t.dispatcher();

    t.feed(&mut d, &callback_update(USER_ID, "rd.lang_set.ru"))
        .await;

    let mut conn = t.db.conn().await;
    let user = UserRepo::require(&mut conn, USER_ID).await.unwrap();
    assert_eq!(user.locale.as_deref(), Some("ru"));
    drop(conn);

    // The re-rendered menu uses Russian strings.
    let bodies = t.bodies_for("editMessageText").await;
    let last = bodies.last().unwrap();
    assert!(
        last.contains("Поиск") || last.contains("Категории") || last.contains("Язык"),
        "russian menu: {last}"
    );
}

// Keep Dispatcher import used in this file.
use telers::Dispatcher;

#[tokio::test]
async fn owner_browses_admin_materials_list() {
    let t = setup_bot().await;
    t.mock_common().await;
    {
        let mut conn = t.db.conn().await;
        let cat = CategoryRepo::create(&mut conn, None, "Models", "", 10)
            .await
            .unwrap();
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title: "Listed Material",
                description: "D",
                version: None,
                status_id: None,
            },
        )
        .await
        .unwrap();
        MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
            .await
            .unwrap();
    }
    let mut d = t.dispatcher();
    t.feed(&mut d, &callback_update(OWNER_ID, "rd.a_mats.0"))
        .await;

    let bodies = t.bodies_for("editMessageText").await;
    assert_eq!(bodies.len(), 1, "materials list rendered: {:?}", bodies);
    assert!(
        bodies[0].contains("Listed Material"),
        "material listed: {}",
        bodies[0]
    );
    assert!(bodies[0].contains("rd.a_mat."), "material buttons present");
}

#[tokio::test]
async fn status_reorder_and_link_status_actions_work() {
    let t = setup_bot().await;
    t.mock_common().await;
    let (status_a, status_b, material_id, category_id) = {
        let mut conn = t.db.conn().await;
        let statuses = rustdepot::services::statuses::list(&t.db.pool)
            .await
            .unwrap();
        let cat = CategoryRepo::create(&mut conn, None, "C", "", 10)
            .await
            .unwrap();
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title: "M",
                description: "D",
                version: None,
                status_id: None,
            },
        )
        .await
        .unwrap();
        MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
            .await
            .unwrap();
        (statuses[0].id, statuses[1].id, mat.id, cat.id)
    };
    let mut d = t.dispatcher();

    // Per-link status override through the admin callback flow.
    t.feed(
        &mut d,
        &callback_update(
            OWNER_ID,
            &format!("rd.a_msetlinkstatus.{material_id}.{category_id}.{status_b}"),
        ),
    )
    .await;
    let mut conn = t.db.conn().await;
    let links = MaterialRepo::list_links(&mut conn, material_id)
        .await
        .unwrap();
    assert_eq!(
        links[0].status_id,
        Some(status_b),
        "per-link override stored"
    );
    drop(conn);

    // Status reorder moves the first status down.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_sdown.{status_a}")),
    )
    .await;
    let statuses = rustdepot::services::statuses::list(&t.db.pool)
        .await
        .unwrap();
    assert_eq!(statuses[0].id, status_b, "status order changed");
    assert_eq!(statuses[1].id, status_a);
}

#[tokio::test]
async fn demoted_admin_dialog_input_is_denied() {
    let t = setup_bot().await;
    t.mock_common().await;

    const ADMIN: i64 = 7777;
    insert_user(&t.db.pool, ADMIN, Role::Admin).await;

    // Admin opens the "new category" dialog; it persists in the database.
    let mut d = t.dispatcher();
    t.feed(&mut d, &callback_update(ADMIN, "rd.a_cnew")).await;
    let record = rustdepot::services::dialogs::get(&t.db.pool, ADMIN)
        .await
        .unwrap()
        .expect("dialog stored");
    assert!(record.state.contains("category_new"));

    // The owner demotes the admin while the dialog is still open.
    {
        let mut conn = t.db.conn().await;
        UserRepo::set_role(&mut conn, ADMIN, Role::User)
            .await
            .unwrap();
    }

    // The ex-admin sends the category name as free text. A persisted dialog
    // must not outlive revoked privileges: denied, cleared, nothing created.
    t.feed(&mut d, &text_update(ADMIN, "EvilCat")).await;

    let mut conn = t.db.conn().await;
    let created = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM categories WHERE name = ?1")
        .bind("EvilCat")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(
        created, 0,
        "demoted admin must not mutate content via a persisted dialog"
    );
    let denied = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM audit_log WHERE user_id = ?1 AND action = ?2 AND result = 'denied'",
    )
    .bind(ADMIN)
    .bind("admin.access_denied")
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(denied, 1, "denial must be audit-logged");
    drop(conn);

    let dialog = rustdepot::services::dialogs::get(&t.db.pool, ADMIN)
        .await
        .unwrap();
    assert!(dialog.is_none(), "denied dialog must be cleared");
}

#[tokio::test]
async fn icon_assignment_by_sent_custom_emoji() {
    let t = setup_bot().await;
    t.mock_common().await;
    let category_id = {
        let mut conn = t.db.conn().await;
        CategoryRepo::create(&mut conn, None, "Wiz", "", 10)
            .await
            .unwrap()
            .id
    };

    let mut d = t.dispatcher();
    // Owner opens the icon picker for the category.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_cicon.{category_id}")),
    )
    .await;
    let record = rustdepot::services::dialogs::get(&t.db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("icon pick dialog stored");
    assert_eq!(
        record.state,
        rustdepot::bot::states::DialogState::IconPick.as_str()
    );

    // Owner sends a custom emoji directly in the chat: its id is assigned
    // without walking the registry grid.
    t.feed(
        &mut d,
        &custom_emoji_text_update(OWNER_ID, "8210864613852446709"),
    )
    .await;

    let mut conn = t.db.conn().await;
    let cat = CategoryRepo::require(&mut conn, category_id).await.unwrap();
    assert_eq!(
        cat.icon_emoji_id.as_deref(),
        Some("8210864613852446709"),
        "sent custom emoji id stored verbatim as TEXT"
    );
    drop(conn);
    assert!(
        rustdepot::services::dialogs::get(&t.db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_none(),
        "dialog cleared after assignment"
    );
}

#[tokio::test]
async fn category_banner_upload_and_media_navigation_in_one_message() {
    let t = setup_bot().await;
    t.mock_common().await;
    let category_id = {
        let mut conn = t.db.conn().await;
        CategoryRepo::create(&mut conn, None, "Wiz", "", 10)
            .await
            .unwrap()
            .id
    };
    // Instance-wide banner: the fallback for categories without their own.
    rustdepot::services::settings::set(
        &t.db.pool,
        rustdepot::domain::settings::keys::BANNER_FILE_ID,
        "general_banner",
    )
    .await
    .unwrap();
    rustdepot::services::settings::set(
        &t.db.pool,
        rustdepot::domain::settings::keys::BANNER_KIND,
        "photo",
    )
    .await
    .unwrap();

    let mut d = t.dispatcher();
    // Owner opens the category banner dialog and uploads a photo.
    t.feed(
        &mut d,
        &callback_update(OWNER_ID, &format!("rd.a_cbanner.{category_id}")),
    )
    .await;
    t.feed(&mut d, &photo_update(OWNER_ID, "cat_banner_file"))
        .await;

    {
        let mut conn = t.db.conn().await;
        let cat = CategoryRepo::require(&mut conn, category_id).await.unwrap();
        assert_eq!(
            cat.banner_file_id.as_deref(),
            Some("cat_banner_file"),
            "banner file_id stored on the category"
        );
    }

    // User opens the category from the banner menu: a single editMessageMedia
    // swaps banner + caption + buttons, using the category's own banner.
    t.feed(
        &mut d,
        &callback_update_on_photo(USER_ID, &format!("rd.cat.{category_id}.0.0")),
    )
    .await;
    let edits = t.bodies_for("editMessageMedia").await;
    let last = edits
        .last()
        .expect("category screen edited via editMessageMedia");
    assert!(
        last.contains("cat_banner_file"),
        "category banner used: {last}"
    );
    assert!(
        last.contains("inline_keyboard"),
        "buttons travel in the same edit: {last}"
    );

    // Back to the main menu: the SAME message is edited back to the general
    // banner (no new message floods the chat).
    t.feed(&mut d, &callback_update_on_photo(USER_ID, "rd.menu.0"))
        .await;
    let edits = t.bodies_for("editMessageMedia").await;
    let last = edits.last().expect("main menu edited via editMessageMedia");
    assert!(
        last.contains("general_banner"),
        "general banner restored on back: {last}"
    );
    assert!(
        last.contains("inline_keyboard"),
        "menu buttons in the same edit: {last}"
    );
}

#[tokio::test]
async fn classic_photo_to_text_navigation_does_not_leave_a_stale_banner() {
    let t = setup_bot().await;
    t.mock_common().await;
    let (parent_id, child_id) = {
        let mut conn = t.db.conn().await;
        let parent = CategoryRepo::create(&mut conn, None, "Parent", "", 50)
            .await
            .unwrap();
        CategoryRepo::set_banner(&mut conn, parent.id, Some("parent-banner"))
            .await
            .unwrap();
        let child = CategoryRepo::create(&mut conn, Some(parent.id), "Plain", "", 10)
            .await
            .unwrap();
        (parent.id, child.id)
    };
    let mut d = t.dispatcher();

    t.feed(
        &mut d,
        &callback_update_on_photo(USER_ID, &format!("rd.cat.{parent_id}.0.0")),
    )
    .await;
    assert_eq!(t.bodies_for("editMessageMedia").await.len(), 1);

    // The destination has no photo. editMessageCaption would keep the parent
    // banner, so navigation must send one new text message instead.
    t.feed(
        &mut d,
        &callback_update_on_photo(USER_ID, &format!("rd.cat.{child_id}.0.0")),
    )
    .await;

    let sent = t.bodies_for("sendMessage").await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Plain"));
    assert!(t.bodies_for("editMessageCaption").await.is_empty());
    assert_eq!(
        t.bodies_for("editMessageMedia").await.len(),
        1,
        "the text destination must not reuse the parent media edit"
    );
}
