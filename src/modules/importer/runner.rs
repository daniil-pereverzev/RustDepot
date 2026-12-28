//! Run control: in-process registry of in-flight import runs, overlap
//! protection, a global concurrency bound and cancellation.
//!
//! Guarantees:
//! - one run per source at a time (a second start is rejected, never queued
//!   into a duplicate);
//! - a global semaphore bounds concurrent runs across all sources;
//! - every run owns a cancellation token; stopping cancels promptly and
//!   aborts only after a grace period;
//! - run tasks remove themselves from the registry with a sequence guard, so
//!   a finished old run can never remove a newer run of the same source.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::domain::importer::RunTrigger;
use crate::error::{AppError, Result};
use crate::modules::importer::pipeline::Pipeline;

/// Grace period between cancellation and forced abort of a run task.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// Default bound of concurrent import runs across all sources.
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 2;

/// One in-flight run.
struct RunningRun {
    seq: u64,
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

/// Registry of in-flight runs, keyed by source id.
pub struct RunRegistry {
    runs: Mutex<HashMap<i64, RunningRun>>,
    next_seq: AtomicU64,
    semaphore: Arc<tokio::sync::Semaphore>,
}

impl RunRegistry {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            runs: Mutex::new(HashMap::new()),
            next_seq: AtomicU64::new(1),
            semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent.max(1))),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, RunningRun>> {
        self.runs.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_running(&self, source_id: i64) -> bool {
        self.lock().contains_key(&source_id)
    }

    pub fn running_sources(&self) -> Vec<i64> {
        self.lock().keys().copied().collect()
    }

    pub fn active_count(&self) -> usize {
        self.lock().len()
    }

    /// Remove a run only if it is still the registered one (sequence guard).
    fn remove_if(&self, source_id: i64, seq: u64) {
        let mut runs = self.lock();
        if runs.get(&source_id).is_some_and(|run| run.seq == seq) {
            runs.remove(&source_id);
        }
    }

    fn remove(&self, source_id: i64) -> Option<RunningRun> {
        self.lock().remove(&source_id)
    }
}

/// Launches and stops import runs. Shared by the admin handlers (manual
/// runs), the scheduler (scheduled runs) and the module lifecycle.
pub struct RunController {
    pipeline: Arc<Pipeline>,
    registry: Arc<RunRegistry>,
}

/// The scheduler-facing subset of run control.
pub trait RunControl: Send + Sync {
    fn start_run(&self, source_id: i64, trigger: RunTrigger) -> Result<()>;
    fn is_running(&self, source_id: i64) -> bool;
}

impl RunController {
    pub fn new(pipeline: Arc<Pipeline>, registry: Arc<RunRegistry>) -> Self {
        Self { pipeline, registry }
    }

    pub fn registry(&self) -> &Arc<RunRegistry> {
        &self.registry
    }

    /// Spawn a run for one source. Fails when the source already has an
    /// in-flight run or the global concurrency bound is reached.
    pub fn start_run(&self, source_id: i64, trigger: RunTrigger) -> Result<()> {
        let seq = self.registry.next_seq.fetch_add(1, Ordering::SeqCst);
        let cancel = CancellationToken::new();
        {
            let mut runs = self.registry.lock();
            if runs.contains_key(&source_id) {
                return Err(AppError::conflict(
                    "an import run is already active for this source",
                ));
            }
            runs.insert(
                source_id,
                RunningRun {
                    seq,
                    cancel: cancel.clone(),
                    handle: None,
                },
            );
        }
        let permit = match self.registry.semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                self.registry.remove_if(source_id, seq);
                return Err(AppError::conflict(
                    "the global import concurrency limit is reached",
                ));
            }
        };
        let pipeline = self.pipeline.clone();
        let registry = self.registry.clone();
        let token = cancel.clone();
        let handle = tokio::spawn(async move {
            let _permit = permit;
            let summary = pipeline.run_source(source_id, trigger, &token).await;
            tracing::info!(
                source_id,
                run_id = summary.run_id,
                status = summary.status.as_str(),
                fetched = summary.counters.fetched,
                imported = summary.counters.imported,
                skipped = summary.counters.skipped,
                failed = summary.counters.failed,
                "import run finished"
            );
            if !summary.error.is_empty() {
                tracing::warn!(source_id, error = %summary.error, "import run error");
            }
            registry.remove_if(source_id, seq);
        });
        let mut runs = self.registry.lock();
        if let Some(run) = runs.get_mut(&source_id)
            && run.seq == seq
        {
            run.handle = Some(handle);
        }
        Ok(())
    }

    /// Cancel one source's run: signal cancellation, wait out the grace
    /// period, then abort. Returns whether a run was active.
    pub async fn stop_run(&self, source_id: i64) -> bool {
        let Some(run) = self.registry.remove(source_id) else {
            return false;
        };
        run.cancel.cancel();
        if let Some(mut handle) = run.handle
            && tokio::time::timeout(STOP_GRACE, &mut handle).await.is_err()
        {
            handle.abort();
        }
        true
    }

    /// Cancel every in-flight run (module stop). Returns the number of runs
    /// that were active.
    pub async fn stop_all(&self) -> usize {
        let runs: Vec<RunningRun> = {
            let mut guard = self.registry.lock();
            guard.drain().map(|(_, run)| run).collect()
        };
        let count = runs.len();
        for run in runs {
            run.cancel.cancel();
            if let Some(mut handle) = run.handle
                && tokio::time::timeout(STOP_GRACE, &mut handle).await.is_err()
            {
                handle.abort();
            }
        }
        count
    }
}

impl RunControl for RunController {
    fn start_run(&self, source_id: i64, trigger: RunTrigger) -> Result<()> {
        RunController::start_run(self, source_id, trigger)
    }

    fn is_running(&self, source_id: i64) -> bool {
        self.registry.is_running(source_id)
    }
}
