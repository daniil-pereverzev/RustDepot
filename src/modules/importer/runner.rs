//! Run control: in-process registry of in-flight import runs, overlap
//! protection, a global concurrency bound and cancellation.
//!
//! Guarantees:
//! - one run per source at a time (a second start is rejected, never queued
//!   into a duplicate);
//! - a global semaphore bounds concurrent runs across all sources;
//! - every run owns a cancellation token; stopping cancels promptly and
//!   aborts only after a grace period;
//! - a stopping run keeps its registry entry until its task has fully
//!   terminated, so a concurrent start of the same source can never overlap
//!   with the dying run (no duplicate materials);
//! - registration, spawn and handle storage happen under one lock hold, so
//!   stop can never detach an untracked task;
//! - run tasks are panic-isolated and always remove themselves from the
//!   registry (sequence-guarded), so a panic never wedges a source;
//! - stop waits for actual task termination (also after abort) before
//!   returning, so no commit can land after a new run was allowed to start.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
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
    /// Taken by stop while the entry stays registered (stopping).
    handle: Option<JoinHandle<()>>,
    /// Set when a stop was requested; the entry stays until the task exits.
    stopping: bool,
}

/// Registry of in-flight runs, keyed by source id.
pub struct RunRegistry {
    runs: Mutex<HashMap<i64, RunningRun>>,
    next_seq: AtomicU64,
    semaphore: Arc<tokio::sync::Semaphore>,
    /// False while `stop_all` is draining: new starts are rejected so a
    /// manual run cannot slip into the snapshot window of a module stop.
    /// Accessed only while holding the runs lock (atomic with insert /
    /// snapshot). Restored to true when stop_all finishes.
    accepting: AtomicBool,
}

impl RunRegistry {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            runs: Mutex::new(HashMap::new()),
            next_seq: AtomicU64::new(1),
            semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent.max(1))),
            accepting: AtomicBool::new(true),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, RunningRun>> {
        self.runs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a run exists for the source, including one that is stopping
    /// (new starts are rejected until the old task has fully terminated).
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

    /// Whether the entry with this sequence is still registered.
    fn contains_seq(&self, source_id: i64, seq: u64) -> bool {
        self.lock()
            .get(&source_id)
            .is_some_and(|run| run.seq == seq)
    }
}

/// Launches and stops import runs. Shared by the admin handlers (manual
/// runs), the scheduler (scheduled runs) and the module lifecycle.
#[derive(Clone)]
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
    /// in-flight (or stopping) run or the global concurrency bound is
    /// reached. The permit, the registry entry and the task handle are
    /// established atomically under one lock hold.
    pub fn start_run(&self, source_id: i64, trigger: RunTrigger) -> Result<()> {
        let permit = self
            .registry
            .semaphore
            .clone()
            .try_acquire_owned()
            .map_err(|_| AppError::conflict("the global import concurrency limit is reached"))?;
        let seq = self.registry.next_seq.fetch_add(1, Ordering::SeqCst);
        let cancel = CancellationToken::new();
        let mut runs = self.registry.lock();
        if !self.registry.accepting.load(Ordering::SeqCst) {
            return Err(AppError::conflict("the module is stopping"));
        }
        if runs.contains_key(&source_id) {
            return Err(AppError::conflict(
                "an import run is already active for this source",
            ));
        }
        let pipeline = self.pipeline.clone();
        let registry = self.registry.clone();
        let token = cancel.clone();
        // Spawn while holding the registry lock: the task cannot remove
        // itself before the entry exists, and stop cannot observe a
        // half-registered run. No await happens while the lock is held.
        let handle = tokio::spawn(async move {
            let _permit = permit;
            let result = AssertUnwindSafe(pipeline.run_source(source_id, trigger, &token))
                .catch_unwind()
                .await;
            match result {
                Ok(summary) => {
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
                }
                Err(panic) => {
                    // Panic isolation: log, mark the source's stale run rows
                    // failed and always unregister so the source can run again.
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_string());
                    tracing::error!(source_id, %message, "import run task panicked");
                    if let Ok(mut conn) = pipeline.pool().acquire().await
                        && let Err(err) =
                            crate::database::repositories::importer::RunRepo::fail_running_for_source(
                                &mut conn,
                                source_id,
                                "interrupted: run task panicked",
                            )
                            .await
                    {
                        tracing::warn!(%err, source_id, "failed to mark panicked run rows");
                    }
                }
            }
            registry.remove_if(source_id, seq);
        });
        runs.insert(
            source_id,
            RunningRun {
                seq,
                cancel,
                handle: Some(handle),
                stopping: false,
            },
        );
        Ok(())
    }

    /// Cancel one source's run: mark it stopping, signal cancellation, wait
    /// out the grace period, then abort and wait for actual termination.
    /// The registry entry is kept until the task is gone, so a new run of
    /// the same source can only start after the old one fully exited.
    /// Returns whether a run was active.
    pub async fn stop_run(&self, source_id: i64) -> bool {
        let (cancel, handle, seq) = {
            let mut runs = self.registry.lock();
            let Some(run) = runs.get_mut(&source_id) else {
                return false;
            };
            run.stopping = true;
            (
                run.cancel.clone(),
                // Take the handle out; the entry itself stays registered.
                run.handle.take(),
                run.seq,
            )
        };
        cancel.cancel();
        match handle {
            Some(handle) => {
                terminate(handle).await;
                // The task removes itself on normal exit; after an abort it
                // never runs, so remove the entry here (sequence-guarded).
                self.registry.remove_if(source_id, seq);
            }
            None => {
                // Another stop holds the handle and is waiting for the task.
                // Removing the entry here would reopen the source for a new
                // run while the old task is still alive (duplicate materials),
                // so wait for the holder to finish and remove it instead.
                self.wait_entry_gone(source_id, seq).await;
            }
        }
        true
    }

    /// Cancel every in-flight run (module stop). Entries stay registered
    /// until each task has terminated. Returns the number of active runs.
    pub async fn stop_all(&self) -> usize {
        let stopping: Vec<(i64, CancellationToken, Option<JoinHandle<()>>, u64)> = {
            let mut runs = self.registry.lock();
            // Close the registry to new starts BEFORE snapshotting, under
            // the same lock start_run uses for its check+insert, so no run
            // can slip into the drain window.
            self.registry.accepting.store(false, Ordering::SeqCst);
            runs.iter_mut()
                .map(|(id, run)| {
                    run.stopping = true;
                    (*id, run.cancel.clone(), run.handle.take(), run.seq)
                })
                .collect()
        };
        let count = stopping.len();
        for (source_id, cancel, handle, seq) in stopping {
            cancel.cancel();
            match handle {
                Some(handle) => {
                    terminate(handle).await;
                    self.registry.remove_if(source_id, seq);
                }
                None => self.wait_entry_gone(source_id, seq).await,
            }
        }
        self.registry.accepting.store(true, Ordering::SeqCst);
        count
    }

    /// Bounded wait for an entry another stop is removing. Never removes the
    /// entry itself: only the stop holding the task handle (or the task) may
    /// do that, and only after the task has terminated.
    async fn wait_entry_gone(&self, source_id: i64, seq: u64) {
        let budget = STOP_GRACE * 2 + Duration::from_secs(1);
        let start = std::time::Instant::now();
        while self.registry.contains_seq(source_id, seq) && start.elapsed() < budget {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

/// Wait for a task to finish; after the grace period abort it and wait for
/// the abort to take effect, so no code of the task runs after this returns.
async fn terminate(mut handle: JoinHandle<()>) {
    if tokio::time::timeout(STOP_GRACE, &mut handle).await.is_err() {
        handle.abort();
        // Awaiting an aborted handle returns once the task is actually
        // cancelled; this closes the window where a dying task could still
        // commit after a new run of the same source was allowed to start.
        let _ = handle.await;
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
