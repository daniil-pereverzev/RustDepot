//! Statistics facade.

use sqlx::SqlitePool;

use crate::database::repositories::stats::{Stats, StatsRepo};
use crate::error::Result;

pub async fn collect(pool: &SqlitePool) -> Result<Stats> {
    let mut conn = pool.acquire().await?;
    StatsRepo::collect(&mut conn).await
}

pub async fn popular(pool: &SqlitePool, limit: i64) -> Result<Vec<(String, i64)>> {
    let mut conn = pool.acquire().await?;
    StatsRepo::popular_materials(&mut conn, limit).await
}
