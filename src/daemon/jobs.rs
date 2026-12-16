use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

/// Classes of asynchronous single-shot work the daemon may run off the
/// serialized input worker. Input-ordering actions never appear here, so a
/// long read, capture, OCR, transcription, or model call cannot delay queued
/// type and paste actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobKind {
    Catalog,
}

impl JobKind {
    fn label(self) -> &'static str {
        match self {
            JobKind::Catalog => "catalog",
        }
    }
}

/// A redacted view of one in-flight asynchronous job for status reporting. It
/// never carries the job's inputs or results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSummary {
    pub id: u64,
    pub kind: String,
    pub age_ms: u64,
}

/// Why an asynchronous job must discard its result instead of returning it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discard {
    Cancelled,
    TimedOut,
}

impl Discard {
    pub fn message(self) -> &'static str {
        match self {
            Discard::Cancelled => "request cancelled",
            Discard::TimedOut => "request timed out",
        }
    }
}

/// Cooperative cancellation and deadline for one asynchronous job.
#[derive(Clone)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl CancelToken {
    /// The reason the job should stop, or `None` while it may still run.
    pub fn state(&self) -> Option<Discard> {
        if self.cancelled.load(Ordering::SeqCst) {
            Some(Discard::Cancelled)
        } else if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some(Discard::TimedOut)
        } else {
            None
        }
    }

    /// Return the computed value only while the job is still live, so a
    /// cancelled or timed-out job delivers nothing instead of a stale result.
    pub fn deliver<T>(&self, value: T) -> Result<T, Discard> {
        match self.state() {
            Some(discard) => Err(discard),
            None => Ok(value),
        }
    }
}

struct JobEntry {
    kind: JobKind,
    started: Instant,
    cancelled: Arc<AtomicBool>,
}

/// Tracks asynchronous single-shot jobs so a separate connection can cancel
/// them and status can report them, all without touching the serialized
/// worker queue.
#[derive(Default)]
pub struct JobRegistry {
    next_id: AtomicU64,
    entries: Mutex<BTreeMap<u64, JobEntry>>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a job and return its guard. Dropping the guard deregisters the
    /// job, so a finished or panicking handler never leaks an entry.
    pub fn begin(&self, kind: JobKind, timeout: Option<Duration>) -> JobGuard<'_> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let cancelled = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        self.entries.lock().expect("job registry poisoned").insert(
            id,
            JobEntry {
                kind,
                started,
                cancelled: Arc::clone(&cancelled),
            },
        );
        let token = CancelToken {
            cancelled,
            deadline: timeout.map(|limit| started + limit),
        };
        JobGuard {
            registry: self,
            id,
            token,
        }
    }

    /// Request cancellation of one job, returning whether a live job matched.
    pub fn cancel(&self, id: u64) -> bool {
        match self.entries.lock().expect("job registry poisoned").get(&id) {
            Some(entry) => {
                entry.cancelled.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// A redacted snapshot of every live job, oldest id first.
    pub fn snapshot(&self) -> Vec<JobSummary> {
        let now = Instant::now();
        self.entries
            .lock()
            .expect("job registry poisoned")
            .iter()
            .map(|(id, entry)| JobSummary {
                id: *id,
                kind: entry.kind.label().to_owned(),
                age_ms: now.saturating_duration_since(entry.started).as_millis() as u64,
            })
            .collect()
    }

    fn remove(&self, id: u64) {
        self.entries
            .lock()
            .expect("job registry poisoned")
            .remove(&id);
    }
}

/// Keeps a job registered for as long as it is in scope.
pub struct JobGuard<'registry> {
    registry: &'registry JobRegistry,
    id: u64,
    token: CancelToken,
}

impl JobGuard<'_> {
    pub fn token(&self) -> &CancelToken {
        &self.token
    }
}

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        self.registry.remove(self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Discard, JobKind, JobRegistry};

    #[test]
    fn active_jobs_appear_in_the_snapshot_and_clear_on_drop() {
        let registry = JobRegistry::new();
        let guard = registry.begin(JobKind::Catalog, None);
        let snapshot = registry.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].kind, "catalog");
        drop(guard);
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn cancelling_discards_the_result() {
        let registry = JobRegistry::new();
        let guard = registry.begin(JobKind::Catalog, None);
        assert!(guard.token().state().is_none());
        let id = registry.snapshot()[0].id;
        assert!(registry.cancel(id));
        assert_eq!(guard.token().state(), Some(Discard::Cancelled));
        assert_eq!(guard.token().deliver(7), Err(Discard::Cancelled));
    }

    #[test]
    fn an_elapsed_deadline_times_out() {
        let registry = JobRegistry::new();
        let guard = registry.begin(JobKind::Catalog, Some(Duration::ZERO));
        assert_eq!(guard.token().state(), Some(Discard::TimedOut));
        assert_eq!(guard.token().deliver("value"), Err(Discard::TimedOut));
    }

    #[test]
    fn cancelling_an_unknown_job_reports_no_match() {
        let registry = JobRegistry::new();
        assert!(!registry.cancel(4242));
    }
}
