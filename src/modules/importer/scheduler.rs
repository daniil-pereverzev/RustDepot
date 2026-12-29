//! Per-source import scheduler: manual, interval and daily schedules.
//!
//! The scheduler is a single lightweight task per module instance. On every
//! tick it loads the enabled sources, evaluates each source's schedule
//! against the last finished run ([`ScheduleValue::is_due`]: never-run
//! sources are due immediately, intervals count from the last finish, daily
//! fires at HH:MM UTC when nothing has run since then today) and launches
//! due runs through [`RunControl`] (which enforces per-source overlap
//! protection and the global concurrency bound). Manual sources are never
//! auto-launched.
//!
//! Stopping the module cancels the scheduler token: no further runs are
//! launched and the task exits. Re-enabling starts exactly one new scheduler.

use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::database::repositories::importer::{RunRepo, SourceRepo};
use crate::domain::importer::RunTrigger;
use crate::domain::now_unix;
use crate::error::Result;
use crate::modules::importer::runner::RunControl;

/// Default delay between scheduler ticks.
pub const DEFAULT_TICK: Duration = Duration::from_secs(15);

/// The scheduler. Cheap to construct; [`Scheduler::spawn`] starts the loop.
pub struct Scheduler {
    pool: SqlitePool,
    control: Arc<dyn RunControl>,
    cancel: CancellationToken,
    tick: Duration,
}

impl Scheduler {
    pub fn new(pool: SqlitePool, control: Arc<dyn RunControl>, cancel: CancellationToken) -> Self {
        Self {
            pool,
            control,
            cancel,
            tick: DEFAULT_TICK,
        }
    }

    /// Test hook: faster ticks.
    pub fn with_tick(mut self, tick: Duration) -> Self {
        self.tick = tick.max(Duration::from_millis(10));
        self
    }

    /// Spawn the scheduler loop. The returned handle is owned by the module;
    /// cancelling `cancel` (or aborting the handle) stops the loop.
    pub fn spawn(self) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(self.tick);
            // The first tick of tokio's interval fires immediately; consume it
            // so a fresh module does not launch catch-up runs before the admin
            // has seen the panel (due runs still fire on the second tick).
            interval.tick().await;
            loop {
                tokio::select! {
                    () = self.cancel.cancelled() => break,
                    _ = interval.tick() => {}
                }
                if let Err(err) = self.tick_once().await {
                    tracing::warn!(%err, "importer scheduler tick failed");
                }
            }
            tracing::debug!("importer scheduler stopped");
        })
    }

    /// One scheduling pass. Public for tests.
    pub async fn tick_once(&self) -> Result<()> {
        let mut conn = self.pool.acquire().await?;
        let sources = SourceRepo::list(&mut conn, true).await?;
        let now = now_unix();
        for source in sources {
            if self.cancel.is_cancelled() {
                break;
            }
            if self.control.is_running(source.id) {
                continue;
            }
            let schedule = source.schedule();
            let last_finished = RunRepo::last_finished_at(&mut conn, source.id).await?;
            // Manual sources are never auto-launched; a scheduled source that
            // never finished a run is due immediately (first import), daily
            // fires at HH:MM UTC when nothing has run since then today.
            if !schedule.is_due(now, last_finished) {
                continue;
            }
            if let Err(err) = self.control.start_run(source.id, RunTrigger::Schedule) {
                tracing::warn!(source_id = source.id, %err, "scheduled import launch failed");
            }
        }
        Ok(())
    }
}
