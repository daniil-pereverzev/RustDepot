//! Per-update context: user upsert, locale resolution, renderer/keyboard
//! construction. One choke point for identity (AGENTS.md §5.5).

use telers::types::User as TgUser;

use crate::bot::app_state::AppState;
use crate::bot::keyboards::Kb;
use crate::bot::rendering::Renderer;
use crate::database::repositories::users::UserRepo;
use crate::domain::User;
use crate::error::Result;
use crate::services;

#[derive(Clone)]
pub struct Ctx {
    pub app: AppState,
    pub user: User,
    pub locale: String,
}

impl Ctx {
    /// Upsert the telegram user and resolve the effective locale.
    /// Returns `Ok(None)` for blocked users (the update is ignored).
    pub async fn new(app: &AppState, tg: &TgUser) -> Result<Option<Self>> {
        let mut conn = app.pool.acquire().await?;
        let user = UserRepo::upsert_telegram_user(
            &mut conn,
            tg.id,
            tg.username.as_deref(),
            Some(tg.first_name.as_ref()),
        )
        .await?;
        drop(conn);
        if user.is_blocked {
            return Ok(None);
        }
        let locale = services::settings::locale_for(&app.pool, Some(&user)).await?;
        Ok(Some(Self {
            app: app.clone(),
            user,
            locale,
        }))
    }

    pub fn renderer(&self) -> Renderer<'_> {
        Renderer::new(&self.app.locales, &self.locale)
    }

    pub fn kb(&self) -> Kb<'_> {
        Kb::new(&self.app.locales, &self.locale, self.app.icons_enabled())
            .with_design_icons(&self.app.design_icons)
    }

    pub async fn settings(&self) -> Result<services::settings::SettingsView> {
        services::settings::view(&self.app.pool).await
    }
}
