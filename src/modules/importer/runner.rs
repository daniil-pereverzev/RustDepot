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
//! - termination is delegated to a dedicated reaper task that OWNS the join
//!   handle: even when the stop future itself is dropped (handler abort,
//!   shutdown race), the reaper still terminates the run, cleans up the run
//!   row and unregisters the entry — task ownership is never lost;
//! - run tasks are panic-isolated and always remove themselves from the
//!   registry (sequence-guarded), so a panic never wedges a source;
//! - stop waits for actual task termination (also after abort) before
//!   returning, so no commit can land after a new run was allowed to start;
//! - a forced abort never leaves a `running` row behind: the reaper marks
//!   the source's stale run rows failed before unregistering;
//! - `stop_all` closes the registry for good: a stopped controller never
//!   accepts new runs (a module restart builds a fresh controller), so no
//!   run can start on a stopped module whose resources were released.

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
    /// Taken by a stop while the entry stays registered (stopping); the
    /// taken handle is immediately moved into a reaper task.
    handle: Option<JoinHandle<()>>,
    /// Set when a stop was requested; the entry stays until the task exits.
    stopping: bool,
}

/// Registry of in-flight runs, keyed by source id.
pub struct RunRegistry {
    runs: Mutex<HashMap<i64, RunningRun>>,
    next_seq: AtomicU64,
    semaphore: Arc<tokio::sync::Semaphore>,
    /// Grace period before a cancelled run task is force-aborted.
    stop_grace: Duration,
    /// False once `stop_all` has run: the controller is closed for good and
    /// never accepts new starts (a module restart builds a fresh registry).
    /// Accessed only while holding the runs lock (atomic with insert /
    /// snapshot).
    accepting: AtomicBool,
}

impl RunRegistry {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            runs: Mutex::new(HashMap::new()),
            next_seq: AtomicU64::new(1),
            semaphore: Arc::new(tokio::sync::Semaphore::new(max_concurrent.max(1))),
            stop_grace: STOP_GRACE,
            accepting: AtomicBool::new(true),
        }
    }

    /// Test hook: shorter grace period so abort paths stay fast.
    pub fn with_stop_grace(mut self, grace: Duration) -> Self {
        self.stop_grace = grace;
        self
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
    /// in-flight (or stopping) run, the global concurrency bound is
    /// reached, or the controller was closed by `stop_all`. The permit, the
    /// registry entry and the task handle are established atomically under
    /// one lock hold.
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
            return Err(AppError::conflict("the module is stopped"));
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

    /// Spawn the reaper that owns a taken join handle: wait out the grace
    /// period, abort if needed, wait for actual termination, clean up stale
    /// run rows after a forced abort, then unregister the entry. Because the
    /// reaper is its own task, dropping the stop future that spawned it can
    /// never detach the run task or wedge the registry entry.
    fn spawn_reaper(
        &self,
        source_id: i64,
        seq: u64,
        handle: JoinHandle<()>,
        abort_reason: &'static str,
    ) -> JoinHandle<()> {
        let registry = self.registry.clone();
        let pipeline = self.pipeline.clone();
        let grace = registry.stop_grace;
        tokio::spawn(async move {
            let aborted = terminate(handle, grace).await;
            if aborted {
                // The task was force-aborted mid-run: run_source never got to
                // finish its run row, so mark the source's stale `running`
                // rows failed here. The registry entry is still present, so
                // no new run of this source can interleave with the cleanup.
                if let Ok(mut conn) = pipeline.pool().acquire().await
                    && let Err(err) =
                        crate::database::repositories::importer::RunRepo::fail_running_for_source(
                            &mut conn,
                            source_id,
                            abort_reason,
                        )
                        .await
                {
                    tracing::warn!(%err, source_id, "failed to mark aborted run rows");
                }
            }
            registry.remove_if(source_id, seq);
        })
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
                // Take the handle out; the entry itself stays registered and
                // the reaper task takes ownership of the handle.
                run.handle.take(),
                run.seq,
            )
        };
        cancel.cancel();
        match handle {
            Some(handle) => {
                let reaper = self.spawn_reaper(source_id, seq, handle, "interrupted: run stopped");
                // Wait for the reaper; if THIS future is dropped, the reaper
                // still finishes termination and unregisters the entry.
                let _ = reaper.await;
            }
            None => {
                // Another stop holds the handle (its reaper is working).
                // Removing the entry here would reopen the source for a new
                // run while the old task is still alive (duplicate materials),
                // so wait for the holder to finish and remove it instead.
                self.wait_entry_gone(source_id, seq).await;
            }
        }
        true
    }

    /// Cancel every in-flight run (module stop) and close the registry:
    /// after this, the controller never accepts new starts. Entries stay
    /// registered until each task has terminated. Returns the number of
    /// active runs.
    pub async fn stop_all(&self) -> usize {
        let stopping: Vec<(i64, CancellationToken, Option<JoinHandle<()>>, u64)> = {
            let mut runs = self.registry.lock();
            // Close the registry to new starts BEFORE snapshotting, under
            // the same lock start_run uses for its check+insert, so no run
            // can slip into the drain window. The registry stays closed
            // after the drain: a stopped controller is never reopened.
            self.registry.accepting.store(false, Ordering::SeqCst);
            runs.iter_mut()
                .map(|(id, run)| {
                    run.stopping = true;
                    (*id, run.cancel.clone(), run.handle.take(), run.seq)
                })
                .collect()
        };
        let count = stopping.len();
        // Cancel every token and spawn every reaper before the first await,
        // so dropping this future mid-drain can never detach a run task.
        let mut reapers = Vec::with_capacity(stopping.len());
        for (source_id, cancel, handle, seq) in stopping {
            cancel.cancel();
            match handle {
                Some(handle) => reapers.push(self.spawn_reaper(
                    source_id,
                    seq,
                    handle,
                    "interrupted: module stopped",
                )),
                None => {
                    // Another stop holds the handle; wait for its reaper.
                    let registry = self.registry.clone();
                    reapers.push(tokio::spawn(async move {
                        wait_entry_gone_with(&registry, source_id, seq).await;
                    }));
                }
            }
        }
        for reaper in reapers {
            let _ = reaper.await;
        }
        count
    }

    /// Bounded wait for an entry another stop is removing. Never removes the
    /// entry itself: only the reaper holding the task handle (or the task)
    /// may do that, and only after the task has terminated.
    async fn wait_entry_gone(&self, source_id: i64, seq: u64) {
        wait_entry_gone_with(&self.registry, source_id, seq).await;
    }
}

/// Bounded wait for an entry another stop is removing.
async fn wait_entry_gone_with(registry: &RunRegistry, source_id: i64, seq: u64) {
    let budget = registry.stop_grace * 2 + Duration::from_secs(1);
    let start = std::time::Instant::now();
    while registry.contains_seq(source_id, seq) && start.elapsed() < budget {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Wait for a task to finish; after the grace period abort it and wait for
/// the abort to take effect, so no code of the task runs after this returns.
/// Returns whether the task had to be force-aborted.
async fn terminate(mut handle: JoinHandle<()>, grace: Duration) -> bool {
    if tokio::time::timeout(grace, &mut handle).await.is_err() {
        handle.abort();
        // Awaiting an aborted handle returns once the task is actually
        // cancelled; this closes the window where a dying task could still
        // commit after a new run of the same source was allowed to start.
        let _ = handle.await;
        true
    } else {
        false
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
