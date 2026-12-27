//! Custom emoji registry: import results storage and icon assignment.
//! The telegram `getStickerSet` call itself happens in the bot layer (it needs
//! a `Bot`); this service persists and assigns the results.

use sqlx::{Acquire, SqlitePool};

use crate::database::repositories::emoji::{EmojiRepo, NewEmoji};
use crate::domain::CustomEmoji;
use crate::domain::settings::keys;
use crate::error::{AppError, Result};

pub async fn list(pool: &SqlitePool) -> Result<Vec<CustomEmoji>> {
    let mut conn = pool.acquire().await?;
    EmojiRepo::list(&mut conn).await
}

pub async fn list_by_set(pool: &SqlitePool, set_name: &str) -> Result<Vec<CustomEmoji>> {
    let mut conn = pool.acquire().await?;
    EmojiRepo::list_by_set(&mut conn, set_name).await
}

/// Persist emoji imported from a sticker set and remember the active pack.
pub async fn import(
    pool: &SqlitePool,
    actor_id: i64,
    set_name: &str,
    items: Vec<NewEmoji>,
) -> Result<usize> {
    if items.is_empty() {
        return Err(AppError::validation(
            "the sticker set contains no custom emoji",
        ));
    }
    let set_name = set_name.trim();
    if set_name.is_empty() || set_name.chars().count() > 100 {
        return Err(AppError::validation("invalid sticker set name"));
    }
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let count = EmojiRepo::upsert_many(&mut tx, set_name, &items).await?;
    crate::database::repositories::settings::SettingsRepo::set(&mut tx, keys::EMOJI_PACK, set_name)
        .await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "emoji.import",
        set_name,
        "ok",
        &format!("{count} emoji"),
    )
    .await;
    Ok(count)
}

/// Register a custom emoji id that arrived inside a real telegram message
/// entity (an admin sent the emoji itself into the chat). Telegram
/// authenticates entity ids, so such an id is genuine even when its sticker
/// set was never imported; registering it keeps the "no invented ids"
/// invariant (ids only ever enter via telegram) while letting admins assign
/// icons from any pack by sending the emoji directly. Already-registered ids
/// are left untouched (a later pack import updates their set name).
pub async fn register_sent(pool: &SqlitePool, actor_id: i64, custom_emoji_id: &str) -> Result<()> {
    // Custom emoji ids are numeric strings; reject anything else up front.
    if custom_emoji_id.is_empty()
        || custom_emoji_id.len() > 32
        || !custom_emoji_id.chars().all(|c| c.is_ascii_digit())
    {
        return Err(AppError::validation("invalid custom emoji id"));
    }
    let mut conn = pool.acquire().await?;
    if EmojiRepo::get(&mut conn, custom_emoji_id).await?.is_some() {
        return Ok(());
    }
    EmojiRepo::upsert_many(
        &mut conn,
        "(sent in chat)",
        &[NewEmoji {
            custom_emoji_id: custom_emoji_id.to_string(),
            fallback_emoji: None,
        }],
    )
    .await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "emoji.register_sent",
        custom_emoji_id,
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn set_label(
    pool: &SqlitePool,
    actor_id: i64,
    custom_emoji_id: &str,
    label: &str,
) -> Result<()> {
    let label = label.trim();
    if label.chars().count() > 60 {
        return Err(AppError::validation("label is too long (max 60)"));
    }
    let mut conn = pool.acquire().await?;
    if EmojiRepo::get(&mut conn, custom_emoji_id).await?.is_none() {
        return Err(AppError::not_found(format!("emoji {custom_emoji_id}")));
    }
    EmojiRepo::set_label(&mut conn, custom_emoji_id, label).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "emoji.set_label",
        custom_emoji_id,
        "ok",
        label,
    )
    .await;
    Ok(())
}

/// Assign an icon to a category. `None` clears the icon. The emoji must exist
/// in the registry (no invented ids).
pub async fn assign_category_icon(
    pool: &SqlitePool,
    actor_id: i64,
    category_id: i64,
    custom_emoji_id: Option<&str>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    crate::database::repositories::categories::CategoryRepo::require(&mut conn, category_id)
        .await?;
    if let Some(emoji_id) = custom_emoji_id
        && EmojiRepo::get(&mut conn, emoji_id).await?.is_none()
    {
        return Err(AppError::validation(
            "emoji is not in the registry; import its sticker set first",
        ));
    }
    crate::database::repositories::categories::CategoryRepo::set_icon(
        &mut conn,
        category_id,
        custom_emoji_id,
    )
    .await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "emoji.assign_category",
        &category_id.to_string(),
        "ok",
        custom_emoji_id.unwrap_or(""),
    )
    .await;
    Ok(())
}

/// Assign an icon to a verification status.
pub async fn assign_status_icon(
    pool: &SqlitePool,
    actor_id: i64,
    status_id: i64,
    custom_emoji_id: Option<&str>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    crate::database::repositories::statuses::StatusRepo::require(&mut conn, status_id).await?;
    if let Some(emoji_id) = custom_emoji_id
        && EmojiRepo::get(&mut conn, emoji_id).await?.is_none()
    {
        return Err(AppError::validation(
            "emoji is not in the registry; import its sticker set first",
        ));
    }
    crate::database::repositories::statuses::StatusRepo::set_icon(
        &mut conn,
        status_id,
        custom_emoji_id,
    )
    .await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "emoji.assign_status",
        &status_id.to_string(),
        "ok",
        custom_emoji_id.unwrap_or(""),
    )
    .await;
    Ok(())
}
