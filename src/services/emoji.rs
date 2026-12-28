//! Custom emoji registry: import results storage and icon assignment.
//! The telegram `getStickerSet` call itself happens in the bot layer (it needs
//! a `Bot`); this service persists and assigns the results.

use sqlx::SqlitePool;

use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::emoji::{EmojiRepo, NewEmoji};
use crate::domain::settings::keys;
use crate::domain::{Category, CustomEmoji};
use crate::error::{AppError, Result};

pub async fn list(pool: &SqlitePool) -> Result<Vec<CustomEmoji>> {
    let mut conn = pool.acquire().await?;
    EmojiRepo::list(&mut conn).await
}

pub const DESIGN_PACK: &str = "IconsEmoji_JABA";
pub const DESIGN_PACK_SIZE: usize = 200;

#[derive(Clone, Copy)]
pub enum DesignIcon {
    Sponsor = 5,
    Telegram = 24,
    ChatGpt = 34,
    Gemini = 35,
    Grok = 37,
    Midjourney = 38,
    Claude = 39,
    Perplexity = 40,
    Confirm = 146,
    Cancel = 147,
    Information = 156,
    Language = 158,
    Settings = 161,
    Warning = 165,
    Categories = 166,
    Latest = 168,
    Back = 178,
    Next = 179,
}

impl DesignIcon {
    pub fn id(self, icons: &[String]) -> Option<&str> {
        icons.get(self as usize - 1).map(String::as_str)
    }
}

pub(super) async fn design_icons(conn: &mut sqlx::SqliteConnection) -> Result<Vec<String>> {
    let items = EmojiRepo::list_by_set(conn, DESIGN_PACK).await?;
    // Refuse ambiguous positions from older imports. A fresh import repairs them.
    if items.len() < DESIGN_PACK_SIZE
        || items
            .iter()
            .enumerate()
            .any(|(index, item)| item.position != index as i64 || !valid_id(&item.custom_emoji_id))
    {
        return Ok(Vec::new());
    }
    Ok(items.into_iter().map(|item| item.custom_emoji_id).collect())
}

pub async fn initialize_design_icons(pool: &SqlitePool) -> Result<Vec<String>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let icons = apply_design_defaults(&mut tx).await?;
    tx.commit().await?;
    Ok(icons)
}

async fn apply_design_defaults(conn: &mut sqlx::SqliteConnection) -> Result<Vec<String>> {
    let icons = design_icons(conn).await?;
    if !icons.is_empty() {
        for category in CategoryRepo::list_all(conn).await? {
            apply_category_default(conn, &icons, &category).await?;
        }
    }
    Ok(icons)
}

pub(super) async fn apply_category_default(
    conn: &mut sqlx::SqliteConnection,
    icons: &[String],
    category: &Category,
) -> Result<()> {
    use DesignIcon::*;
    let icon = match category.name.to_ascii_lowercase().as_str() {
        "chatgpt" => Some(ChatGpt),
        "gemini" => Some(Gemini),
        "grok" => Some(Grok),
        "midjourney" => Some(Midjourney),
        "claude" => Some(Claude),
        "perplexity" => Some(Perplexity),
        "telegram" => Some(Telegram),
        _ => None,
    };
    let id = icon.and_then(|icon| icon.id(icons));
    if category.icon_emoji_id.as_deref() == id {
        return Ok(());
    }
    CategoryRepo::apply_default_icon(conn, category.id, id).await
}

/// Persist emoji imported from a sticker set and remember the active pack.
pub async fn import(
    pool: &SqlitePool,
    actor_id: i64,
    set_name: &str,
    items: Vec<NewEmoji>,
) -> Result<usize> {
    let count = persist_pack(pool, set_name, &items, true).await?;
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "emoji.import",
        set_name.trim(),
        "ok",
        &format!("{count} emoji"),
    )
    .await;
    Ok(count)
}

/// Register the bundled design's public pack without changing the active pack
/// chosen by an admin.
pub async fn import_design_pack(pool: &SqlitePool, items: Vec<NewEmoji>) -> Result<()> {
    persist_pack(pool, DESIGN_PACK, &items, false).await?;
    Ok(())
}

async fn persist_pack(
    pool: &SqlitePool,
    set_name: &str,
    items: &[NewEmoji],
    activate: bool,
) -> Result<usize> {
    if items.is_empty() {
        return Err(AppError::validation(
            "the sticker set contains no custom emoji",
        ));
    }
    let ids: std::collections::HashSet<_> =
        items.iter().map(|item| &item.custom_emoji_id).collect();
    if ids.len() != items.len() || ids.iter().any(|id| !valid_id(id)) {
        return Err(AppError::validation("invalid or duplicate custom emoji id"));
    }
    let set_name = set_name.trim();
    if set_name.is_empty() || set_name.chars().count() > 100 {
        return Err(AppError::validation("invalid sticker set name"));
    }
    let is_design = set_name.eq_ignore_ascii_case(DESIGN_PACK);
    if is_design && items.len() < DESIGN_PACK_SIZE {
        return Err(AppError::validation("the default emoji pack is incomplete"));
    }
    let mut tx = pool.begin().await?;
    let set_name = if is_design { DESIGN_PACK } else { set_name };
    if is_design {
        EmojiRepo::retire_positions(&mut tx, set_name).await?;
    }
    let count = EmojiRepo::upsert_many(&mut tx, set_name, items).await?;
    if activate {
        crate::database::repositories::settings::SettingsRepo::set(
            &mut tx,
            keys::EMOJI_PACK,
            set_name,
        )
        .await?;
    }
    if is_design {
        apply_design_defaults(&mut tx).await?;
    }
    tx.commit().await?;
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
    if !valid_id(custom_emoji_id) {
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

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|byte| byte.is_ascii_digit())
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
