//! Telegram-facing layer: handlers, keyboards, rendering, navigation.

pub mod app_state;
pub mod branding;
pub mod callback;
pub mod handlers;
pub mod keyboards;
pub mod navigation;
pub mod rendering;
pub mod states;

mod context;
pub mod emoji;

pub use context::Ctx;

use telers::prelude::*;

use crate::config::Config;
use crate::error::Result;
use crate::localization::Locales;

use app_state::AppState;

/// Build the root router with all handlers registered.
pub fn build_router() -> Router {
    Router::new("main")
        .on_message(|observer| {
            observer
                .register(
                    Handler::new(handlers::user::start)
                        .filter(telers::filters::CommandStart::default()),
                )
                .register(
                    Handler::new(handlers::admin::admin_command)
                        .filter(telers::filters::Command::one("admin")),
                )
                .register(
                    Handler::new(handlers::dialogs::cancel_command)
                        .filter(telers::filters::Command::one("cancel")),
                )
                .register(
                    Handler::new(handlers::dialogs::done_command)
                        .filter(telers::filters::Command::one("done")),
                )
                .register(Handler::new(handlers::dialogs::on_document).filter(
                    telers::filters::MessageType::one(telers::enums::MessageType::Document),
                ))
                .register(Handler::new(handlers::dialogs::on_photo).filter(
                    telers::filters::MessageType::one(telers::enums::MessageType::Photo),
                ))
                .register(Handler::new(handlers::dialogs::on_text).filter(
                    telers::filters::MessageType::one(telers::enums::MessageType::Text),
                ))
        })
        .on_callback_query(|observer| observer.register(Handler::new(handlers::on_callback)))
}

/// Run the bot with long polling until SIGTERM/SIGINT.
pub async fn run(config: Config, pool: sqlx::SqlitePool) -> Result<()> {
    let locales = Locales::load_embedded()?;
    let app = AppState::new(pool, config, locales);
    app.initialize_localization().await?;

    let bot = Bot::new(app.config.bot_token.clone());
    emoji::initialize(&app, &bot).await?;
    let router = build_router();

    tracing::info!("starting long polling");
    Dispatcher::builder()
        .main_router(router.configure_default())
        .bot(bot)
        .extension(app)
        .build()
        .run_polling()
        .await
        .map_err(|e| crate::error::AppError::Internal(format!("polling failed: {e}")))?;
    Ok(())
}
