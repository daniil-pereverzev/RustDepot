//! Load custom emoji IDs from Telegram using the same path for startup and admin import.

use telers::Bot;
use telers::methods::GetStickerSet;

use crate::bot::app_state::AppState;
use crate::database::repositories::emoji::NewEmoji;
use crate::error::{AppError, Result};
use crate::services::emoji::{self, DESIGN_PACK, DESIGN_PACK_SIZE};

pub async fn fetch_pack(bot: &Bot, name: &str) -> Result<(Box<str>, Vec<NewEmoji>)> {
    let set = bot
        .send(GetStickerSet::new(name))
        .await
        .map_err(|_| AppError::Telegram("getStickerSet failed".into()))?;
    let items = set
        .stickers
        .iter()
        .map(|sticker| {
            let id = sticker
                .custom_emoji_id()
                .ok_or_else(|| AppError::validation("expected a custom emoji sticker set"))?;
            Ok(NewEmoji {
                custom_emoji_id: id.to_string(),
                fallback_emoji: sticker.emoji().map(str::to_string),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((set.name, items))
}

pub async fn initialize(app: &AppState, bot: &Bot) -> Result<()> {
    if app.refresh_design_icons().await? {
        return Ok(());
    }
    // The public pack is optional. Start with Unicode when Telegram is
    // unavailable, and allow a subsequent import from the admin panel.
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        fetch_pack(bot, DESIGN_PACK),
    )
    .await
    {
        Ok(Ok((name, items)))
            if name.eq_ignore_ascii_case(DESIGN_PACK) && items.len() >= DESIGN_PACK_SIZE =>
        {
            emoji::import_design_pack(&app.pool, items).await?;
            app.refresh_design_icons().await?;
        }
        _ => tracing::warn!("default custom emoji pack unavailable; using Unicode fallbacks"),
    }
    Ok(())
}
