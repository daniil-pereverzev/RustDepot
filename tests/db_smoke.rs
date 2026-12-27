//! Smoke tests: migrations, seed and core repository behavior on a real
//! (temporary) SQLite database.

mod common;

use common::*;
use rustdepot::database::repositories::categories::CategoryRepo;
use rustdepot::database::repositories::materials::{MaterialRepo, NewMaterial, NewMediaFile};
use rustdepot::database::repositories::statuses::StatusRepo;
use rustdepot::database::repositories::users::UserRepo;
use rustdepot::domain::Role;

#[tokio::test]
async fn migrations_and_seed_are_idempotent() {
    let db = setup().await;
    // Re-running migrate + seed must not fail or duplicate data.
    rustdepot::database::migrate(&db.pool).await.unwrap();
    rustdepot::database::seed(&db.pool, &db.config)
        .await
        .unwrap();

    let mut conn = db.conn().await;
    let cats = CategoryRepo::list_children(&mut conn, None, true, 100, 0)
        .await
        .unwrap();
    assert_eq!(cats.len(), 11, "default categories seeded once");
    let statuses = StatusRepo::list(&mut conn).await.unwrap();
    assert_eq!(statuses.len(), 5, "default statuses seeded once");

    let owner = UserRepo::require(&mut conn, 4242).await.unwrap();
    assert_eq!(owner.role, Role::Owner);
}

#[tokio::test]
async fn owner_env_change_transfers_ownership() {
    let db = setup().await;
    {
        let mut conn = db.conn().await;
        UserRepo::upsert_telegram_user(&mut conn, 7777, None, None)
            .await
            .unwrap();
        UserRepo::set_role(&mut conn, 7777, Role::Owner)
            .await
            .unwrap();
    }
    let mut new_config = db.config.clone();
    new_config.owner_id = 7777;
    rustdepot::database::seed(&db.pool, &new_config)
        .await
        .unwrap();

    let mut conn = db.conn().await;
    assert_eq!(
        UserRepo::require(&mut conn, 7777).await.unwrap().role,
        Role::Owner
    );
    assert_eq!(
        UserRepo::require(&mut conn, 4242).await.unwrap().role,
        Role::Admin
    );
}

#[tokio::test]
async fn category_cycles_are_detectable() {
    let db = setup().await;
    let mut conn = db.conn().await;
    let root = CategoryRepo::create(&mut conn, None, "Root", "", 10)
        .await
        .unwrap();
    let child = CategoryRepo::create(&mut conn, Some(root.id), "Child", "", 10)
        .await
        .unwrap();
    let grandchild = CategoryRepo::create(&mut conn, Some(child.id), "Grand", "", 10)
        .await
        .unwrap();

    // is_same_or_descendant(candidate, ancestor): is `candidate` equal to
    // `ancestor` or located in its subtree?
    assert!(
        CategoryRepo::is_same_or_descendant(&mut conn, grandchild.id, root.id)
            .await
            .unwrap()
    );
    assert!(
        CategoryRepo::is_same_or_descendant(&mut conn, child.id, root.id)
            .await
            .unwrap()
    );
    assert!(
        CategoryRepo::is_same_or_descendant(&mut conn, root.id, root.id)
            .await
            .unwrap()
    );
    assert!(
        !CategoryRepo::is_same_or_descendant(&mut conn, root.id, grandchild.id)
            .await
            .unwrap()
    );
    assert!(
        !CategoryRepo::is_same_or_descendant(&mut conn, child.id, grandchild.id)
            .await
            .unwrap()
    );

    let ancestors = CategoryRepo::ancestors(&mut conn, grandchild.id)
        .await
        .unwrap();
    let names: Vec<&str> = ancestors.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["Root", "Child", "Grand"], "root-first order");
}

#[tokio::test]
async fn material_visibility_and_search() {
    let db = setup().await;
    let mut conn = db.conn().await;

    let cat = CategoryRepo::create(&mut conn, None, "Models", "", 10)
        .await
        .unwrap();
    let hidden = CategoryRepo::create(&mut conn, None, "Secret", "", 20)
        .await
        .unwrap();
    CategoryRepo::set_hidden(&mut conn, hidden.id, true)
        .await
        .unwrap();

    let mat = MaterialRepo::create(
        &mut conn,
        NewMaterial {
            title: "Awesome Prompts",
            description: "Collection of prompts",
            version: Some("1.0"),
            status_id: None,
        },
    )
    .await
    .unwrap();
    MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
        .await
        .unwrap();
    MaterialRepo::set_tags(
        &mut conn,
        mat.id,
        &["prompts".to_string(), "GPT".to_string()],
    )
    .await
    .unwrap();
    MaterialRepo::set_search_index(
        &mut conn,
        mat.id,
        "awesome prompts collection of prompts prompts gpt models",
    )
    .await
    .unwrap();

    // Unpublished -> invisible everywhere.
    assert!(!MaterialRepo::is_visible(&mut conn, mat.id).await.unwrap());
    assert_eq!(MaterialRepo::count_latest(&mut conn).await.unwrap(), 0);

    MaterialRepo::set_published(&mut conn, mat.id, true)
        .await
        .unwrap();
    assert!(MaterialRepo::is_visible(&mut conn, mat.id).await.unwrap());
    assert_eq!(MaterialRepo::count_latest(&mut conn).await.unwrap(), 1);
    assert_eq!(
        MaterialRepo::count_by_category(&mut conn, cat.id)
            .await
            .unwrap(),
        1
    );

    // Search hits the maintained index.
    assert_eq!(
        MaterialRepo::count_search(&mut conn, "prompts")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        MaterialRepo::count_search(&mut conn, "nonexistent")
            .await
            .unwrap(),
        0
    );

    // Move the only link to a hidden category -> invisible again.
    MaterialRepo::set_categories(&mut conn, mat.id, &[hidden.id])
        .await
        .unwrap();
    assert!(!MaterialRepo::is_visible(&mut conn, mat.id).await.unwrap());
    assert_eq!(MaterialRepo::count_latest(&mut conn).await.unwrap(), 0);
    assert_eq!(
        MaterialRepo::count_search(&mut conn, "prompts")
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn files_are_idempotent_and_downloads_counted() {
    let db = setup().await;
    let mut conn = db.conn().await;

    let cat = CategoryRepo::create(&mut conn, None, "C", "", 10)
        .await
        .unwrap();
    let mat = MaterialRepo::create(
        &mut conn,
        NewMaterial {
            title: "M",
            description: "",
            version: None,
            status_id: None,
        },
    )
    .await
    .unwrap();
    MaterialRepo::add_category_link(&mut conn, mat.id, cat.id, None)
        .await
        .unwrap();

    let file = NewMediaFile {
        file_id: "BAADAAAD",
        file_unique_id: "AQAD_unique_1",
        file_name: Some("pack.zip"),
        mime_type: Some("application/zip"),
        size_bytes: Some(1024),
        kind: "document",
        position: 0,
    };
    let f1 = MaterialRepo::add_file(&mut conn, mat.id, file.clone())
        .await
        .unwrap();
    let f2 = MaterialRepo::add_file(&mut conn, mat.id, file)
        .await
        .unwrap();
    assert_eq!(f1.id, f2.id, "same file_unique_id -> same row");
    assert_eq!(
        MaterialRepo::list_files(&mut conn, mat.id)
            .await
            .unwrap()
            .len(),
        1
    );

    let mut tx = db.pool.begin().await.unwrap();
    MaterialRepo::record_download(&mut tx, mat.id, Some(f1.id), 999)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mat = MaterialRepo::require(&mut conn, mat.id).await.unwrap();
    assert_eq!(mat.downloads, 1);
}

#[tokio::test]
async fn category_deletion_keeps_materials() {
    let db = setup().await;
    let mut conn = db.conn().await;

    let parent = CategoryRepo::create(&mut conn, None, "P", "", 10)
        .await
        .unwrap();
    let child = CategoryRepo::create(&mut conn, Some(parent.id), "Ch", "", 10)
        .await
        .unwrap();
    let mat = MaterialRepo::create(
        &mut conn,
        NewMaterial {
            title: "M",
            description: "",
            version: None,
            status_id: None,
        },
    )
    .await
    .unwrap();
    MaterialRepo::add_category_link(&mut conn, mat.id, child.id, None)
        .await
        .unwrap();

    // Service-style deletion: re-parent children, then delete. Material links
    // cascade away but the material itself survives.
    let mut tx = db.pool.begin().await.unwrap();
    CategoryRepo::reparent_children(&mut tx, child.id, Some(parent.id))
        .await
        .unwrap();
    CategoryRepo::delete(&mut tx, child.id).await.unwrap();
    tx.commit().await.unwrap();

    assert!(
        MaterialRepo::get(&mut conn, mat.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        CategoryRepo::get(&mut conn, child.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        MaterialRepo::list_category_ids(&mut conn, mat.id)
            .await
            .unwrap()
            .len(),
        0
    );
}
