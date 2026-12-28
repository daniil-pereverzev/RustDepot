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

    // Interactive importer authorization happens in the terminal only.
    if std::env::args().nth(1).as_deref() == Some("import-auth") {
        let logout = std::env::args().nth(2).as_deref() == Some("--logout");
        if let Err(err) = run_import_auth(logout).await {
            eprintln!("import-auth failed: {err}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(err) = run().await {
        tracing::error!(%err, "fatal error");
        std::process::exit(1);
    }
}

#[cfg(feature = "importer-telegram")]
async fn run_import_auth(logout: bool) -> rustdepot::error::Result<()> {
    let config = Config::from_env()?;
    rustdepot::modules::importer::auth_cli::run(&config, logout).await
}

#[cfg(not(feature = "importer-telegram"))]
async fn run_import_auth(_logout: bool) -> rustdepot::error::Result<()> {
    Err(rustdepot::error::AppError::Config(
        "this binary was built without the importer-telegram feature".into(),
    ))
}

async fn run() -> rustdepot::error::Result<()> {
    let config = Config::from_env()?;
    let pool = database::init_pool(&config).await?;
    database::migrate(&pool).await?;
    database::seed(&pool, &config).await?;
    tracing::info!("database ready at {:?}", config.db_path());

    rustdepot::bot::run(config, pool).await
}
