//! Telegram-facing layer: handlers, keyboards, rendering, navigation.

pub mod app_state;
pub mod branding;
pub mod callback;
pub mod handlers;
pub mod keyboards;
pub mod navigation;
pub mod polling;
pub mod rendering;
pub mod send;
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

    // Start optional modules whose persisted flag is enabled. Failures are
    // isolated inside the manager and never prevent the bot from starting.
    let module_ctx = crate::modules::ModuleContext {
        pool: app.pool.clone(),
        config: app.config.clone(),
        bot: bot.clone(),
    };
    app.modules.start_all(&module_ctx).await;

    let router = build_router();

    // Long polling with strict RetryAfter/backoff compliance (see polling.rs):
    // telers' own run_polling retries a 429 after its generic backoff delay
    // instead of the retry_after Telegram asked for. Returns on a shutdown
    // signal (Ctrl+C/SIGTERM) or when the listener dies.
    let dispatcher = Dispatcher::builder()
        .main_router(router.configure_default())
        .bot(bot.clone())
        .extension(app.clone())
        .build();
    let result = polling::run(dispatcher, bot).await;

    // Polling ended (signal or error): release every module's runtime
    // resources before exiting. Persisted flags are preserved for next boot.
    app.modules.stop_all().await;
    result?;
    Ok(())
}
