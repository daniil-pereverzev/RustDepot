use rustdepot::config::Config;
use rustdepot::database;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    if let Err(err) = run().await {
        tracing::error!(%err, "fatal error");
        std::process::exit(1);
    }
}

async fn run() -> rustdepot::error::Result<()> {
    let config = Config::from_env()?;
    let pool = database::init_pool(&config).await?;
    database::migrate(&pool).await?;
    database::seed(&pool, &config).await?;
    tracing::info!("database ready at {:?}", config.db_path());

    rustdepot::bot::run(config, pool).await
}
