//! Service-level integration tests: permissions, wizard validation,
//! transactions, pagination, search visibility, emoji registry rules.

mod common;

use common::*;
use rustdepot::database::repositories::categories::CategoryRepo;
use rustdepot::database::repositories::materials::{MaterialRepo, NewMaterial, NewMediaFile};
use rustdepot::domain::Role;
use rustdepot::error::AppError;
use rustdepot::services::materials::MaterialDraft;
use rustdepot::services::{self, catalog::Page};

fn draft(title: &str) -> MaterialDraft {
    MaterialDraft {
        title: Some(title.to_string()),
        description: Some("Description".to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn require_content_manager_denies_non_admins_and_unknown_users() {
    let db = setup().await;
    insert_user(&db.pool, 555, Role::User).await;
    // This tests the authorization guard itself. Handler-level enforcement
    // (callback entry point + dialog input re-check) is covered by e2e tests
    // in tests/bot_e2e.rs, e.g. demoted_admin_dialog_input_is_denied.
    let err = services::admins::require_content_manager(&db.pool, 555)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Forbidden(_)));
    let err = services::admins::require_content_manager(&db.pool, 999999)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::Forbidden(_)),
        "unknown users denied"
    );
}

#[tokio::test]
async fn owner_cannot_be_demoted_or_removed_by_panel() {
    let db = setup().await;
    // Owner tries to remove themselves via the admin management service.
    let err = services::admins::remove_admin(&db.pool, 4242, 4242)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        AppError::Forbidden(_) | AppError::Validation(_)
    ));

    // Admin cannot promote anyone to owner or remove the owner.
    insert_user(&db.pool, 777, Role::Admin).await;
    let err = services::admins::remove_admin(&db.pool, 777, 4242)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::Forbidden(_)),
        "admin cannot remove owner"
    );
    let err = services::admins::add_admin(&db.pool, 777, 888)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::Forbidden(_)),
        "admin cannot add admins"
    );

    // Owner can add and remove admins.
    services::admins::add_admin(&db.pool, 4242, 888)
        .await
        .unwrap();
    let mut conn = db.conn().await;
    let user = UserRepo::require(&mut conn, 888).await.unwrap();
    assert_eq!(user.role, Role::Admin);
    drop(conn);
    services::admins::remove_admin(&db.pool, 4242, 888)
        .await
        .unwrap();
    let mut conn = db.conn().await;
    let user = UserRepo::require(&mut conn, 888).await.unwrap();
    assert_eq!(user.role, Role::User);
}

use rustdepot::database::repositories::users::UserRepo;

#[tokio::test]
async fn material_create_is_transactional() {
    let db = setup().await;
    let mut draft = draft("Tx Material");
    draft.category_ids = vec![999999]; // non-existent category
    let err = services::materials::create(&db.pool, 4242, &draft)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::NotFound(_)));

    // Nothing was written: no material row exists.
    let mut conn = db.conn().await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM materials")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(count, 0, "failed create left no partial rows");
}

#[tokio::test]
async fn publish_requires_category_and_payload() {
    let db = setup().await;
    let mut conn = db.conn().await;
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
    drop(conn);

    let err = services::materials::publish(&db.pool, 4242, mat.id)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::Validation(_)),
        "no category -> cannot publish"
    );
}

#[tokio::test]
async fn publish_allows_text_only_materials_but_not_empty_cards() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let category = CategoryRepo::create(&mut conn, None, "Prompts", "", 10)
        .await
        .unwrap();

    // Text-only material (imported prompt without attachments): publishable.
    let text_only = MaterialRepo::create(
        &mut conn,
        NewMaterial {
            title: "Prompt",
            description: "The full prompt text",
            version: None,
            status_id: None,
        },
    )
    .await
    .unwrap();
    MaterialRepo::set_categories(&mut conn, text_only.id, &[category.id])
        .await
        .unwrap();
    // Empty card (no files, no description): NOT publishable.
    let empty = MaterialRepo::create(
        &mut conn,
        NewMaterial {
            title: "Empty",
            description: "",
            version: None,
            status_id: None,
        },
    )
    .await
    .unwrap();
    MaterialRepo::set_categories(&mut conn, empty.id, &[category.id])
        .await
        .unwrap();
    drop(conn);

    services::materials::publish(&db.pool, 4242, text_only.id)
        .await
        .expect("text-only material publishes");
    let err = services::materials::publish(&db.pool, 4242, empty.id)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::Validation(_)),
        "file-less AND description-less card cannot publish"
    );
}

#[tokio::test]
async fn material_creation_allows_empty_description() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let category = CategoryRepo::create(&mut conn, None, "Files", "", 10)
        .await
        .unwrap();
    let mut draft = draft("No description");
    draft.description = None;
    draft.category_ids = vec![category.id];
    drop(conn);
    let material = services::materials::create(&db.pool, 4242, &draft)
        .await
        .expect("empty description is allowed");
    assert_eq!(material.description, "");
}

#[tokio::test]
async fn category_cycle_is_rejected_by_service() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let root = CategoryRepo::create(&mut conn, None, "Root", "", 10)
        .await
        .unwrap();
    let child = CategoryRepo::create(&mut conn, Some(root.id), "Child", "", 10)
        .await
        .unwrap();
    drop(conn);

    // Moving root under its own child would create a cycle.
    let err = services::categories::move_to(&db.pool, 4242, root.id, Some(child.id))
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::Conflict(_)),
        "cycle rejected: {err}"
    );

    // Self-parenting is rejected too.
    let err = services::categories::move_to(&db.pool, 4242, root.id, Some(root.id))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)));

    // Legitimate move works.
    services::categories::move_to(&db.pool, 4242, child.id, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn category_delete_requires_confirmation_and_keeps_materials() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let cat = CategoryRepo::create(&mut conn, None, "Cat", "", 10)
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
    drop(conn);

    // Without confirmation: refused.
    let err = services::categories::delete(&db.pool, 4242, cat.id, false)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)));

    // With confirmation: category gone, material alive, link removed.
    services::categories::delete(&db.pool, 4242, cat.id, true)
        .await
        .unwrap();
    let mut conn = db.conn().await;
    assert!(
        CategoryRepo::get(&mut conn, cat.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        MaterialRepo::get(&mut conn, mat.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        MaterialRepo::list_category_ids(&mut conn, mat.id)
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn pagination_pages_through_results() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let cat = CategoryRepo::create(&mut conn, None, "C", "", 10)
        .await
        .unwrap();
    for i in 0..17 {
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title: &format!("Material {i}"),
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
        MaterialRepo::set_published(&mut conn, mat.id, true)
            .await
            .unwrap();
    }
    drop(conn);

    let (page0, info0) = services::catalog::category_materials(&db.pool, cat.id, 0, 8)
        .await
        .unwrap();
    assert_eq!(page0.len(), 8);
    assert_eq!(info0.total, 17);
    assert_eq!(info0.total_pages(), 3);
    assert!(info0.has_next());

    let (page2, info2) = services::catalog::category_materials(&db.pool, cat.id, 2, 8)
        .await
        .unwrap();
    assert_eq!(page2.len(), 1, "last page has the remainder");
    assert!(!info2.has_next());
    assert!(info2.has_prev());

    // Distinct pages, no overlap.
    let ids0: Vec<i64> = page0.iter().map(|m| m.id).collect();
    let ids2: Vec<i64> = page2.iter().map(|m| m.id).collect();
    assert!(ids0.iter().all(|id| !ids2.contains(id)));
}

#[tokio::test]
async fn search_skips_hidden_and_unpublished() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let visible_cat = CategoryRepo::create(&mut conn, None, "Visible", "", 10)
        .await
        .unwrap();
    let hidden_cat = CategoryRepo::create(&mut conn, None, "Hidden", "", 20)
        .await
        .unwrap();
    CategoryRepo::set_hidden(&mut conn, hidden_cat.id, true)
        .await
        .unwrap();

    fn mk(title: &str) -> NewMaterial<'_> {
        NewMaterial {
            title,
            description: "D",
            version: None,
            status_id: None,
        }
    }
    let m1 = MaterialRepo::create(&mut conn, mk("Published Visible"))
        .await
        .unwrap();
    MaterialRepo::add_category_link(&mut conn, m1.id, visible_cat.id, None)
        .await
        .unwrap();
    MaterialRepo::set_published(&mut conn, m1.id, true)
        .await
        .unwrap();

    let m2 = MaterialRepo::create(&mut conn, mk("Published HiddenCat"))
        .await
        .unwrap();
    MaterialRepo::add_category_link(&mut conn, m2.id, hidden_cat.id, None)
        .await
        .unwrap();
    MaterialRepo::set_published(&mut conn, m2.id, true)
        .await
        .unwrap();

    let m3 = MaterialRepo::create(&mut conn, mk("Unpublished Visible"))
        .await
        .unwrap();
    MaterialRepo::add_category_link(&mut conn, m3.id, visible_cat.id, None)
        .await
        .unwrap();

    for m in [&m1, &m2, &m3] {
        services::catalog::rebuild_search_index(&mut conn, m.id)
            .await
            .unwrap();
    }
    drop(conn);

    let (results, info) = services::catalog::search(&db.pool, "published", 0, 10)
        .await
        .unwrap();
    let titles: Vec<&str> = results.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(info.total, 1, "only the visible published material matches");
    assert_eq!(titles, vec!["Published Visible"]);
}

#[tokio::test]
async fn search_is_case_insensitive_for_cyrillic() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let cat = CategoryRepo::create(&mut conn, None, "C", "", 10)
        .await
        .unwrap();
    let mat = MaterialRepo::create(
        &mut conn,
        NewMaterial {
            title: "ПРИВЕТ Мир",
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
    MaterialRepo::set_published(&mut conn, mat.id, true)
        .await
        .unwrap();
    services::catalog::rebuild_search_index(&mut conn, mat.id)
        .await
        .unwrap();
    drop(conn);

    let (results, _) = services::catalog::search(&db.pool, "привет", 0, 10)
        .await
        .unwrap();
    assert_eq!(
        results.len(),
        1,
        "cyrillic lowercase matches uppercase title"
    );

    // LIKE wildcards in user input are escaped, not interpreted.
    let (results, _) = services::catalog::search(&db.pool, "%", 0, 10)
        .await
        .unwrap();
    assert_eq!(results.len(), 0, "percent sign is literal");
}

#[tokio::test]
async fn emoji_assignment_requires_registry_membership() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let cat = CategoryRepo::create(&mut conn, None, "C", "", 10)
        .await
        .unwrap();
    drop(conn);

    // Invented emoji id is rejected.
    let err = services::emoji::assign_category_icon(&db.pool, 4242, cat.id, Some("123456789"))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Validation(_)));

    // Imported emoji can be assigned.
    services::emoji::import(
        &db.pool,
        4242,
        "TestPack",
        vec![rustdepot::database::repositories::emoji::NewEmoji {
            custom_emoji_id: "8210864613852446709".to_string(),
            fallback_emoji: Some("🦀".to_string()),
        }],
    )
    .await
    .unwrap();
    services::emoji::assign_category_icon(&db.pool, 4242, cat.id, Some("8210864613852446709"))
        .await
        .unwrap();

    let mut conn = db.conn().await;
    let cat = CategoryRepo::require(&mut conn, cat.id).await.unwrap();
    assert_eq!(cat.icon_emoji_id.as_deref(), Some("8210864613852446709"));
}

#[tokio::test]
async fn design_pack_assigns_model_icons_without_overwriting_manual_choices() {
    use rustdepot::database::repositories::emoji::NewEmoji;
    let db = setup().await;
    let mut conn = db.conn().await;
    let claude = CategoryRepo::list_all(&mut conn)
        .await
        .unwrap()
        .into_iter()
        .find(|category| category.name == "Claude")
        .unwrap();
    drop(conn);
    services::emoji::assign_category_icon(&db.pool, 4242, claude.id, None)
        .await
        .unwrap();

    let items = (1..=200)
        .map(|position| NewEmoji {
            custom_emoji_id: (8000 + position).to_string(),
            fallback_emoji: None,
        })
        .collect();
    services::emoji::import(&db.pool, 4242, services::emoji::DESIGN_PACK, items)
        .await
        .unwrap();
    let new_category = services::categories::create(&db.pool, 4242, None, "Midjourney", "")
        .await
        .unwrap();
    assert_eq!(new_category.icon_emoji_id.as_deref(), Some("8038"));
    services::emoji::assign_category_icon(&db.pool, 4242, new_category.id, Some("8024"))
        .await
        .unwrap();

    let replacement = (1..=200)
        .map(|position| NewEmoji {
            custom_emoji_id: (9000 + position).to_string(),
            fallback_emoji: None,
        })
        .collect();
    services::emoji::import(&db.pool, 4242, "iconsemoji_jaba", replacement)
        .await
        .unwrap();

    let mut conn = db.conn().await;
    let categories = CategoryRepo::list_all(&mut conn).await.unwrap();
    let icon = |name| {
        categories
            .iter()
            .find(|category| category.name == name)
            .unwrap()
            .icon_emoji_id
            .as_deref()
    };
    assert_eq!(icon("ChatGPT"), Some("9034"));
    assert_eq!(icon("Claude"), None);
    assert_eq!(icon("GLM"), None);
    assert_eq!(icon("Midjourney"), Some("8024"));

    let chatgpt = categories
        .iter()
        .find(|category| category.name == "ChatGPT")
        .unwrap();
    drop(conn);
    services::categories::rename(&db.pool, 4242, chatgpt.id, "Other AI")
        .await
        .unwrap();
    let mut conn = db.conn().await;
    assert!(
        CategoryRepo::require(&mut conn, chatgpt.id)
            .await
            .unwrap()
            .icon_emoji_id
            .is_none()
    );
}

#[tokio::test]
async fn page_math_edges() {
    let page = Page::new(0, 8, 8);
    assert_eq!(page.total_pages(), 1);
    assert!(!page.has_next());
    let page = Page::new(5, 8, 10); // out-of-range page
    assert!(page.has_prev());
    assert!(!page.has_next());
}

#[tokio::test]
async fn dialog_data_roundtrip_and_clear() {
    let db = setup().await;
    insert_user(&db.pool, 321, Role::Admin).await;
    let data = rustdepot::bot::states::MaterialNewData::new();
    services::dialogs::set_data(
        &db.pool,
        321,
        &rustdepot::bot::states::DialogState::MaterialNew.as_str(),
        &data,
    )
    .await
    .unwrap();

    let record = services::dialogs::get(&db.pool, 321)
        .await
        .unwrap()
        .unwrap();
    let loaded: rustdepot::bot::states::MaterialNewData =
        services::dialogs::parse_data(&record).unwrap();
    assert_eq!(
        loaded.step,
        rustdepot::bot::states::MaterialStep::Categories
    );

    services::dialogs::clear(&db.pool, 321).await.unwrap();
    assert!(
        services::dialogs::get(&db.pool, 321)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn settings_validation() {
    let db = setup().await;
    assert!(
        services::settings::set(&db.pool, "page_size", "0")
            .await
            .is_err()
    );
    assert!(
        services::settings::set(&db.pool, "page_size", "51")
            .await
            .is_err()
    );
    assert!(
        services::settings::set(&db.pool, "page_size", "abc")
            .await
            .is_err()
    );
    assert!(
        services::settings::set(&db.pool, "default_locale", "de")
            .await
            .is_err()
    );
    assert!(
        services::settings::set(&db.pool, "unknown_key", "x")
            .await
            .is_err()
    );
    services::settings::set(&db.pool, "page_size", "12")
        .await
        .unwrap();
    let view = services::settings::view(&db.pool).await.unwrap();
    assert_eq!(view.page_size, 12);
    services::settings::set(&db.pool, "default_locale", "ua")
        .await
        .unwrap();
    assert_eq!(
        services::settings::view(&db.pool)
            .await
            .unwrap()
            .default_locale,
        "uk",
        "locale aliases are stored in canonical form"
    );
}

#[tokio::test]
async fn admin_list_filter_combinations() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let cat_a = CategoryRepo::create(&mut conn, None, "A", "", 10)
        .await
        .unwrap();
    let cat_b = CategoryRepo::create(&mut conn, None, "B", "", 20)
        .await
        .unwrap();
    for (title, cat) in [
        ("Alpha", cat_a.id),
        ("Beta", cat_b.id),
        ("Alphabet", cat_a.id),
    ] {
        let mat = MaterialRepo::create(
            &mut conn,
            NewMaterial {
                title,
                description: "D",
                version: None,
                status_id: None,
            },
        )
        .await
        .unwrap();
        MaterialRepo::add_category_link(&mut conn, mat.id, cat, None)
            .await
            .unwrap();
        services::catalog::rebuild_search_index(&mut conn, mat.id)
            .await
            .unwrap();
    }
    drop(conn);

    // No filters.
    let (all, info) = services::materials::admin_list(&db.pool, None, None, 0, 10)
        .await
        .unwrap();
    assert_eq!(info.total, 3);
    assert_eq!(all.len(), 3);

    // Category filter only.
    let (by_cat, info) = services::materials::admin_list(&db.pool, Some(cat_b.id), None, 0, 10)
        .await
        .unwrap();
    assert_eq!(info.total, 1);
    assert_eq!(by_cat[0].title, "Beta");

    // Text filter only.
    let (by_q, info) = services::materials::admin_list(&db.pool, None, Some("alpha"), 0, 10)
        .await
        .unwrap();
    assert_eq!(info.total, 2, "Alpha and Alphabet match");
    assert_eq!(by_q.len(), 2);

    // Both filters.
    let (both, info) =
        services::materials::admin_list(&db.pool, Some(cat_a.id), Some("alpha"), 0, 10)
            .await
            .unwrap();
    assert_eq!(info.total, 2);
    assert_eq!(both.len(), 2);

    let (none, info) =
        services::materials::admin_list(&db.pool, Some(cat_b.id), Some("alpha"), 0, 10)
            .await
            .unwrap();
    assert_eq!(info.total, 0);
    assert!(none.is_empty());
}

#[tokio::test]
async fn replace_file_swaps_telegram_reference_keeping_row_and_position() {
    let db = setup().await;
    let mut conn = db.conn().await;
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
    let f1 = MaterialRepo::add_file(
        &mut conn,
        mat.id,
        NewMediaFile {
            file_id: "tg-file-1",
            file_unique_id: "uniq-1",
            file_name: Some("a.zip"),
            mime_type: None,
            size_bytes: Some(10),
            kind: "document",
            position: 0,
        },
    )
    .await
    .unwrap();
    let f2 = MaterialRepo::add_file(
        &mut conn,
        mat.id,
        NewMediaFile {
            file_id: "tg-file-2",
            file_unique_id: "uniq-2",
            file_name: Some("b.zip"),
            mime_type: None,
            size_bytes: Some(20),
            kind: "document",
            position: 1,
        },
    )
    .await
    .unwrap();
    drop(conn);

    let replacement = rustdepot::services::materials::DraftFile {
        file_id: "tg-file-1-new".to_string(),
        file_unique_id: "uniq-1-new".to_string(),
        file_name: Some("a-v2.zip".to_string()),
        mime_type: None,
        size_bytes: Some(11),
        kind: "document".to_string(),
    };
    services::materials::replace_file(&db.pool, 4242, mat.id, f1.id, &replacement)
        .await
        .unwrap();

    let mut conn = db.conn().await;
    let updated = MaterialRepo::get_file(&mut conn, f1.id)
        .await
        .unwrap()
        .expect("row still exists");
    assert_eq!(updated.file_id, "tg-file-1-new");
    assert_eq!(updated.file_unique_id, "uniq-1-new");
    assert_eq!(updated.file_name.as_deref(), Some("a-v2.zip"));
    assert_eq!(updated.position, 0, "position preserved");
    let other = MaterialRepo::get_file(&mut conn, f2.id)
        .await
        .unwrap()
        .expect("other file untouched");
    assert_eq!(other.file_id, "tg-file-2");
    drop(conn);

    // Replacing with a file already attached as another row is rejected.
    let dup = rustdepot::services::materials::DraftFile {
        file_id: "tg-file-2".to_string(),
        file_unique_id: "uniq-2".to_string(),
        file_name: None,
        mime_type: None,
        size_bytes: None,
        kind: "document".to_string(),
    };
    let err = services::materials::replace_file(&db.pool, 4242, mat.id, f1.id, &dup)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Validation(_)), "duplicate rejected");

    // A file of a different material cannot be replaced through this material.
    let err = services::materials::replace_file(&db.pool, 4242, mat.id + 999, f1.id, &replacement)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::NotFound(_) | AppError::Forbidden(_)),
        "cross-material replace rejected"
    );
}

#[tokio::test]
async fn localization_overrides_are_per_locale_persistent_and_resettable() {
    let db = setup().await;
    let locales = rustdepot::localization::Locales::load_embedded().unwrap();
    let default_ru = locales.get("ru", services::localization::GREETING);
    let default_uk = locales.get("uk", services::localization::GREETING);
    let default_en = locales.get("en", services::localization::GREETING);
    let default_footer = locales.get("ru", services::localization::FOOTER_HOSTING_NAME);

    services::localization::set_override(
        &db.pool,
        "ru",
        services::localization::GREETING,
        "RU custom",
    )
    .await
    .unwrap();
    services::localization::set_override(
        &db.pool,
        "uk",
        services::localization::GREETING,
        "UK custom",
    )
    .await
    .unwrap();
    locales.replace_overrides(
        services::localization::load_overrides(&db.pool)
            .await
            .unwrap(),
    );
    assert_eq!(
        locales.get("ru", services::localization::GREETING),
        "RU custom"
    );
    assert_eq!(
        locales.get("uk", services::localization::GREETING),
        "UK custom"
    );
    assert_eq!(
        locales.get("en", services::localization::GREETING),
        default_en
    );

    services::localization::set_override(
        &db.pool,
        "ru",
        services::localization::FOOTER_HOSTING_NAME,
        "Custom host",
    )
    .await
    .unwrap();
    let canonical = services::localization::set_override(
        &db.pool,
        "ru",
        services::localization::FOOTER_HOSTING_URL,
        "  https://example.com  ",
    )
    .await
    .unwrap();
    assert_eq!(canonical, "https://example.com");
    let stored = services::localization::load_overrides(&db.pool)
        .await
        .unwrap();
    assert!(stored.iter().any(|(locale, key, value)| {
        locale == "ru"
            && key == services::localization::FOOTER_HOSTING_URL
            && value == "https://example.com"
    }));

    services::localization::set_override(
        &db.pool,
        "ru",
        services::localization::FOOTER_ENABLED,
        "0",
    )
    .await
    .unwrap();
    let mut footer_keys = vec![services::localization::FOOTER_ENABLED];
    footer_keys.extend(services::localization::FOOTER_CONTENT_KEYS);
    services::localization::reset_many(&db.pool, "ru", &footer_keys)
        .await
        .unwrap();
    locales.replace_overrides(
        services::localization::load_overrides(&db.pool)
            .await
            .unwrap(),
    );
    assert_eq!(
        locales.get("ru", services::localization::FOOTER_HOSTING_NAME),
        default_footer
    );
    assert_eq!(
        locales.get("ru", services::localization::FOOTER_ENABLED),
        "1"
    );
    assert_eq!(
        locales.get("ru", services::localization::GREETING),
        "RU custom",
        "footer reset must not touch the greeting"
    );

    services::localization::reset_override(&db.pool, "ru", services::localization::GREETING)
        .await
        .unwrap();
    locales.replace_overrides(
        services::localization::load_overrides(&db.pool)
            .await
            .unwrap(),
    );
    assert_eq!(
        locales.get("ru", services::localization::GREETING),
        default_ru
    );
    assert_eq!(
        locales.get("uk", services::localization::GREETING),
        "UK custom"
    );
    assert_ne!(default_uk, "UK custom");

    assert!(
        services::localization::validate_value("de", services::localization::GREETING, "value")
            .is_err()
    );
    assert!(
        services::localization::validate_value(
            "ru",
            services::localization::FOOTER_HOSTING_URL,
            "javascript:alert(1)"
        )
        .is_err()
    );
    assert!(
        services::localization::validate_value(
            "ru",
            services::localization::GREETING_ENABLED,
            "yes"
        )
        .is_err()
    );
    for invalid in [
        "   ",
        "https://",
        "http:///path",
        "https://example.com:bad",
        "https://example.com:99999",
        "https://user@/",
        "https://[:::1]",
        "https://256.256.256.256/",
    ] {
        assert!(
            services::localization::validate_value(
                "ru",
                services::localization::FOOTER_HOSTING_URL,
                invalid
            )
            .is_err(),
            "invalid URL accepted: {invalid:?}"
        );
    }
    assert!(
        services::localization::validate_value(
            "ru",
            services::localization::FOOTER_HOSTING_URL,
            "  https://example.com:8443/path  "
        )
        .is_ok(),
        "a numeric port and surrounding storage whitespace are valid"
    );
    assert!(
        services::localization::validate_value(
            "ru",
            services::localization::GREETING,
            "unsupported &nbsp; entity"
        )
        .is_err()
    );
}

#[tokio::test]
async fn localization_startup_canonicalizes_legacy_urls_and_rejects_invalid_rows() {
    let t = setup_bot().await;
    let valid_storage = format!("locale.ru.{}", services::localization::FOOTER_HOSTING_URL);
    let invalid_storage = format!("locale.uk.{}", services::localization::FOOTER_HOSTING_URL);
    let whitespace_storage = format!("locale.en.{}", services::localization::FOOTER_HOSTING_URL);
    {
        let mut conn = t.db.conn().await;
        rustdepot::database::repositories::settings::SettingsRepo::set(
            &mut conn,
            &valid_storage,
            "  https://example.com  ",
        )
        .await
        .unwrap();
        rustdepot::database::repositories::settings::SettingsRepo::set(
            &mut conn,
            &invalid_storage,
            "https://example.com:bad",
        )
        .await
        .unwrap();
        rustdepot::database::repositories::settings::SettingsRepo::set(
            &mut conn,
            &whitespace_storage,
            "   ",
        )
        .await
        .unwrap();
    }

    t.app.initialize_localization().await.unwrap();

    assert_eq!(
        t.app
            .locales
            .get("ru", services::localization::FOOTER_HOSTING_URL),
        "https://example.com"
    );
    let (stored, whitespace) = {
        let mut conn = t.db.conn().await;
        let stored = rustdepot::database::repositories::settings::SettingsRepo::get(
            &mut conn,
            &valid_storage,
        )
        .await
        .unwrap();
        let whitespace = rustdepot::database::repositories::settings::SettingsRepo::get(
            &mut conn,
            &whitespace_storage,
        )
        .await
        .unwrap();
        (stored, whitespace)
    };
    assert_eq!(stored.as_deref(), Some("https://example.com"));
    assert_eq!(
        whitespace.as_deref(),
        Some("   "),
        "a whitespace-only invalid row must not be rewritten as an empty override"
    );
    let embedded = rustdepot::localization::Locales::load_embedded().unwrap();
    assert_eq!(
        t.app
            .locales
            .get("uk", services::localization::FOOTER_HOSTING_URL),
        embedded.get("uk", services::localization::FOOTER_HOSTING_URL),
        "an invalid legacy row must use the embedded fallback"
    );
    assert_eq!(
        t.app
            .locales
            .get("en", services::localization::FOOTER_HOSTING_URL),
        embedded.get("en", services::localization::FOOTER_HOSTING_URL),
        "a whitespace-only row must not suppress the embedded URL"
    );
}

#[tokio::test]
async fn localization_dialog_clear_is_scoped_to_the_expected_state_and_payload() {
    let db = setup().await;
    let state = rustdepot::bot::states::DialogState::LocalizationEdit.as_str();
    let edit = rustdepot::bot::states::LocalizationEditData {
        locale: "ru".into(),
        key: services::localization::GREETING.into(),
    };
    services::dialogs::set_data(&db.pool, OWNER_ID, &state, &edit)
        .await
        .unwrap();

    let cleared = services::dialogs::clear_localization_edit(
        &db.pool,
        OWNER_ID,
        &state,
        Some("ru"),
        Some(services::localization::FOOTER_HOSTING_NAME),
    )
    .await
    .unwrap();
    assert!(!cleared, "a different field must not be cleared");
    assert!(
        services::dialogs::get(&db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_some()
    );

    let replacement = rustdepot::bot::states::MaterialNewData::new();
    services::dialogs::set_data(
        &db.pool,
        OWNER_ID,
        &rustdepot::bot::states::DialogState::MaterialNew.as_str(),
        &replacement,
    )
    .await
    .unwrap();
    let cleared = services::dialogs::clear_localization_edit(
        &db.pool,
        OWNER_ID,
        &state,
        Some("ru"),
        Some(services::localization::GREETING),
    )
    .await
    .unwrap();
    assert!(!cleared, "an unrelated newer dialog must survive");
    let current = services::dialogs::get(&db.pool, OWNER_ID)
        .await
        .unwrap()
        .expect("replacement dialog");
    assert_eq!(
        rustdepot::bot::states::DialogState::parse(&current.state),
        Some(rustdepot::bot::states::DialogState::MaterialNew)
    );

    services::dialogs::set_data(&db.pool, OWNER_ID, &state, &edit)
        .await
        .unwrap();
    let cleared = services::dialogs::clear_localization_edit(
        &db.pool,
        OWNER_ID,
        &state,
        Some("ru"),
        Some(services::localization::GREETING),
    )
    .await
    .unwrap();
    assert!(cleared, "the exact matching edit is cleared");
    assert!(
        services::dialogs::get(&db.pool, OWNER_ID)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn legacy_description_migrates_once_to_the_instance_default_locale() {
    let db = setup_with_locale("ru").await;
    services::settings::set(
        &db.pool,
        rustdepot::domain::settings::keys::BOT_DESCRIPTION,
        "Legacy description",
    )
    .await
    .unwrap();
    services::localization::migrate_legacy_description(&db.pool)
        .await
        .unwrap();

    // A second run must not overwrite the migrated value, even if the legacy
    // key is changed later by an old caller.
    services::settings::set(
        &db.pool,
        rustdepot::domain::settings::keys::BOT_DESCRIPTION,
        "Changed later",
    )
    .await
    .unwrap();
    services::localization::migrate_legacy_description(&db.pool)
        .await
        .unwrap();

    let stored = services::localization::load_overrides(&db.pool)
        .await
        .unwrap();
    assert!(stored.iter().any(|(locale, key, value)| {
        locale == "ru" && key == services::localization::GREETING && value == "Legacy description"
    }));
    assert!(
        !stored
            .iter()
            .any(|(locale, key, _)| locale == "en" && key == services::localization::GREETING)
    );
}

#[tokio::test]
async fn legacy_migration_normalizes_aliases_and_preserves_existing_overrides() {
    let db = setup().await;
    {
        let mut conn = db.conn().await;
        rustdepot::database::repositories::settings::SettingsRepo::set(
            &mut conn,
            rustdepot::domain::settings::keys::DEFAULT_LOCALE,
            "ua",
        )
        .await
        .unwrap();
    }
    services::settings::set(
        &db.pool,
        rustdepot::domain::settings::keys::BOT_DESCRIPTION,
        "Alias legacy",
    )
    .await
    .unwrap();
    services::localization::migrate_legacy_description(&db.pool)
        .await
        .unwrap();
    let stored = services::localization::load_overrides(&db.pool)
        .await
        .unwrap();
    assert!(stored.iter().any(|(locale, key, value)| {
        locale == "uk" && key == services::localization::GREETING && value == "Alias legacy"
    }));

    let existing_db = setup_with_locale("uk").await;
    services::localization::set_override(
        &existing_db.pool,
        "uk",
        services::localization::GREETING,
        "Existing choice",
    )
    .await
    .unwrap();
    services::settings::set(
        &existing_db.pool,
        rustdepot::domain::settings::keys::BOT_DESCRIPTION,
        "Must not overwrite",
    )
    .await
    .unwrap();
    for _ in 0..2 {
        services::localization::migrate_legacy_description(&existing_db.pool)
            .await
            .unwrap();
    }
    let stored = services::localization::load_overrides(&existing_db.pool)
        .await
        .unwrap();
    assert!(stored.iter().any(|(locale, key, value)| {
        locale == "uk" && key == services::localization::GREETING && value == "Existing choice"
    }));
    assert!(
        !stored
            .iter()
            .any(|(_, _, value)| value == "Must not overwrite")
    );
}

#[tokio::test]
async fn localization_mutations_are_serialized_and_memory_matches_db() {
    let t = setup_bot().await;
    let initial = t
        .app
        .locales
        .text("ru", services::localization::GREETING_ENABLED);
    let (first, second) = tokio::join!(
        t.app
            .toggle_localization_override("ru", services::localization::GREETING_ENABLED),
        t.app
            .toggle_localization_override("ru", services::localization::GREETING_ENABLED)
    );
    assert_ne!(first.unwrap(), second.unwrap());
    assert_eq!(
        t.app
            .locales
            .text("ru", services::localization::GREETING_ENABLED),
        initial,
        "two serialized toggles cancel each other"
    );

    let keys = [services::localization::GREETING];
    for index in 0..12 {
        let value = format!("value-{index}");
        let (set, reset) = tokio::join!(
            t.app
                .set_localization_override("ru", services::localization::GREETING, &value),
            t.app.reset_localization_overrides("ru", &keys)
        );
        set.unwrap();
        reset.unwrap();
        let fresh = rustdepot::localization::Locales::load_embedded().unwrap();
        fresh.replace_overrides(
            services::localization::load_overrides(&t.db.pool)
                .await
                .unwrap(),
        );
        assert_eq!(
            fresh.get("ru", services::localization::GREETING),
            t.app.locales.get("ru", services::localization::GREETING),
            "DB and memory diverged at iteration {index}"
        );
    }
}
