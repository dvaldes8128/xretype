use std::{
    fs,
    io::ErrorKind,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use notify::{RecursiveMode, Watcher};

use crate::{
    actions::{Action, Runtime},
    automation::WorkflowRegistry,
    catalog::Catalog,
    clipboard::Sensitivity,
    config::Config,
    daemon::{
        bridge::{BridgeEvent, monotonic_ns},
        ipc::{
            CatalogQuery, DaemonRequest, DaemonResponse, DaemonStatus, IncomingRequest,
            PROTOCOL_VERSION, ResponseEnvelope, read_request, runtime_root, write_response,
        },
        jobs::{CancelToken, JobKind, JobRegistry},
        session::{KeyOutcome, SessionRegistry},
    },
};

/// How often an abandoned session is checked for expiry, so its buffered text
/// is dropped promptly instead of lingering until the next request.
const SESSION_REAP_INTERVAL: Duration = Duration::from_secs(1);

/// How often held bridge keys are checked for release while any are pending.
const BRIDGE_FLUSH_INTERVAL: Duration = Duration::from_millis(2);

/// Upper bound on a single off-worker catalog query, after which its result is
/// discarded. Catalog loads are bounded by local files, but every asynchronous
/// single-shot request carries a deadline under the same policy.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(5);

enum Job {
    Request {
        request: DaemonRequest,
        response: Sender<std::result::Result<DaemonResponse, String>>,
    },
    Reload,
}

/// Shared state handed to every connection thread.
struct ConnectionContext {
    config: Arc<Config>,
    status: Arc<Mutex<DaemonStatus>>,
    jobs: Arc<JobRegistry>,
    sessions: Arc<SessionRegistry>,
    worker: Sender<Job>,
    /// Wakes the bridge flusher after a key is queued.
    bridge_wake: Sender<()>,
}

struct SocketGuard(PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn serve(config: Config) -> Result<()> {
    let runtime_directory = runtime_root().join("xretype");
    ensure_private_directory(&runtime_directory)?;
    let socket = runtime_directory.join("xretyped.sock");
    remove_stale_socket(&socket)?;
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("could not bind daemon socket {}", socket.display()))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
        .context("could not protect daemon socket")?;
    let _socket_guard = SocketGuard(socket);

    let config = Arc::new(config);
    let automation_path = config.automation_file();
    let registry = WorkflowRegistry::load(&automation_path)?;
    let status = Arc::new(Mutex::new(DaemonStatus {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: PROTOCOL_VERSION,
        pid: std::process::id(),
        config_generation: 1,
        workflow_count: registry.workflow_count(),
        ..DaemonStatus::default()
    }));
    let jobs = Arc::new(JobRegistry::new());
    let sessions = Arc::new(SessionRegistry::new());
    let (job_tx, job_rx) = mpsc::channel();
    spawn_worker(
        (*config).clone(),
        automation_path.clone(),
        registry,
        job_rx,
        Arc::clone(&status),
        Arc::clone(&sessions),
    );
    spawn_session_reaper(Arc::clone(&sessions));
    let bridge_wake =
        spawn_bridge_flusher(Arc::clone(&sessions), job_tx.clone(), Arc::clone(&status));
    spawn_watcher(automation_path, job_tx.clone())?;

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let context = ConnectionContext {
                    config: Arc::clone(&config),
                    status: Arc::clone(&status),
                    jobs: Arc::clone(&jobs),
                    sessions: Arc::clone(&sessions),
                    worker: job_tx.clone(),
                    bridge_wake: bridge_wake.clone(),
                };
                thread::spawn(move || handle_connection(stream, context));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error).context("daemon socket accept failed"),
        }
    }
    Ok(())
}

fn handle_connection(mut stream: UnixStream, context: ConnectionContext) {
    let response = match read_request(&mut stream) {
        Ok(IncomingRequest::Request(request)) => dispatch_request(request, &context),
        Ok(IncomingRequest::VersionMismatch(version)) => Err(format!(
            "protocol version mismatch: client {version}, server {PROTOCOL_VERSION}"
        )),
        Err(error) => Err(format!("invalid daemon request: {error:#}")),
    };
    let _ = write_response(
        &mut stream,
        &ResponseEnvelope {
            version: PROTOCOL_VERSION,
            result: response,
        },
    );
}

/// Route serialized input and configuration requests to the worker queue, and
/// handle asynchronous single-shot requests on this connection thread so they
/// never delay queued input actions.
fn dispatch_request(
    request: DaemonRequest,
    context: &ConnectionContext,
) -> std::result::Result<DaemonResponse, String> {
    if request.is_serialized_input() {
        run_on_worker(request, context)
    } else {
        handle_offworker(request, context)
    }
}

fn run_on_worker(
    request: DaemonRequest,
    context: &ConnectionContext,
) -> std::result::Result<DaemonResponse, String> {
    submit_to_worker(&context.worker, &context.status, request)
}

fn submit_to_worker(
    worker: &Sender<Job>,
    status: &Mutex<DaemonStatus>,
    request: DaemonRequest,
) -> std::result::Result<DaemonResponse, String> {
    let (response_tx, response_rx) = mpsc::channel();
    status.lock().expect("status mutex poisoned").queue_depth += 1;
    if worker
        .send(Job::Request {
            request,
            response: response_tx,
        })
        .is_err()
    {
        return Err("xretyped execution worker stopped".to_owned());
    }
    response_rx
        .recv()
        .unwrap_or_else(|_| Err("xretyped execution worker stopped".to_owned()))
}

fn handle_offworker(
    request: DaemonRequest,
    context: &ConnectionContext,
) -> std::result::Result<DaemonResponse, String> {
    match request {
        DaemonRequest::Status => {
            let mut snapshot = context
                .status
                .lock()
                .expect("status mutex poisoned")
                .clone();
            snapshot.active_overlay = crate::visual::active_overlay_name();
            snapshot.active_jobs = context.jobs.snapshot();
            snapshot.active_session = context.sessions.summary().map(|session| session.id);
            Ok(DaemonResponse::Status(snapshot))
        }
        DaemonRequest::Cancel { job } => Ok(DaemonResponse::Cancelled(context.jobs.cancel(job))),
        DaemonRequest::Catalog(query) => run_catalog_query(query, context),
        DaemonRequest::SessionCancel { id } => {
            Ok(DaemonResponse::Cancelled(context.sessions.cancel(&id)))
        }
        DaemonRequest::SessionStatus => Ok(DaemonResponse::Session(context.sessions.summary())),
        DaemonRequest::SessionKey {
            pid,
            stamp_ns,
            tag,
            key,
        } => {
            let outcome = context
                .sessions
                .bridge_key(BridgeEvent {
                    pid,
                    stamp_ns,
                    tag,
                    key,
                })
                .map_err(|error| format!("{error:#}"))?;
            if outcome == KeyOutcome::Queued {
                let _ = context.bridge_wake.send(());
            }
            Ok(DaemonResponse::Done)
        }
        // Serialized requests are routed to the worker before reaching here.
        DaemonRequest::Execute(_)
        | DaemonRequest::Run { .. }
        | DaemonRequest::Reload
        | DaemonRequest::SessionOpen { .. }
        | DaemonRequest::SessionInput { .. }
        | DaemonRequest::SessionNavigate { .. }
        | DaemonRequest::SessionCommit { .. } => {
            Err("request must run on the serialized worker".to_owned())
        }
    }
}

fn run_catalog_query(
    query: CatalogQuery,
    context: &ConnectionContext,
) -> std::result::Result<DaemonResponse, String> {
    let guard = context.jobs.begin(JobKind::Catalog, Some(CATALOG_TIMEOUT));
    let token = guard.token().clone();
    let response = build_catalog_response(query, &context.config, &token)?;
    // Discard the result if the job was cancelled or timed out while loading.
    token
        .deliver(response)
        .map_err(|discard| discard.message().to_owned())
}

fn build_catalog_response(
    query: CatalogQuery,
    config: &Config,
    token: &CancelToken,
) -> std::result::Result<DaemonResponse, String> {
    if let Some(discard) = token.state() {
        return Err(discard.message().to_owned());
    }
    let catalog = Catalog::load(config).map_err(|error| format!("{error:#}"))?;
    match query {
        CatalogQuery::List { kind } => Ok(DaemonResponse::CatalogEntries(
            catalog.list(kind).cloned().collect(),
        )),
        CatalogQuery::Describe { id } => catalog
            .describe(&id)
            .map(|entry| DaemonResponse::CatalogEntry(entry.clone()))
            .map_err(|error| format!("{error:#}")),
        CatalogQuery::Explain { id } => catalog
            .explain_workflow(&id)
            .map(DaemonResponse::Explanation)
            .map_err(|error| format!("{error:#}")),
    }
}

fn spawn_worker(
    config: Config,
    automation_path: PathBuf,
    initial_registry: WorkflowRegistry,
    jobs: Receiver<Job>,
    status: Arc<Mutex<DaemonStatus>>,
    sessions: Arc<SessionRegistry>,
) {
    thread::spawn(move || {
        let mut runtime = Runtime::new(config);
        let mut registry = initial_registry;
        while let Ok(job) = jobs.recv() {
            match job {
                Job::Reload => reload_registry(&automation_path, &mut registry, &status),
                Job::Request { request, response } => {
                    {
                        let mut current = status.lock().expect("status mutex poisoned");
                        current.queue_depth = current.queue_depth.saturating_sub(1);
                        current.active_workflow = match &request {
                            DaemonRequest::Run { workflow, .. } => Some(workflow.clone()),
                            _ => None,
                        };
                    }
                    let result = match request {
                        DaemonRequest::Execute(action) => {
                            runtime.execute(action).map(|_| DaemonResponse::Done)
                        }
                        DaemonRequest::Run {
                            workflow,
                            parameters,
                        } => registry
                            .execute_strings(&workflow, &parameters, &mut runtime)
                            .map(|_| DaemonResponse::Done),
                        DaemonRequest::Reload => {
                            reload_registry(&automation_path, &mut registry, &status);
                            let current = status.lock().expect("status mutex poisoned");
                            match &current.last_reload_error {
                                Some(error) => Err(anyhow::anyhow!(error.clone())),
                                None => Ok(DaemonResponse::Done),
                            }
                        }
                        DaemonRequest::SessionOpen {
                            kind,
                            fields,
                            timeout_ms,
                        } => sessions
                            .open(kind, fields, timeout_ms.map(Duration::from_millis))
                            .map(|id| DaemonResponse::SessionOpened { id }),
                        DaemonRequest::SessionInput { id, seq, input } => sessions
                            .input(&id, seq, input)
                            .map(|_| DaemonResponse::Done),
                        DaemonRequest::SessionNavigate { id, direction } => sessions
                            .navigate(&id, direction)
                            .map(|_| DaemonResponse::Done),
                        DaemonRequest::SessionCommit { id } => {
                            // The session closes before the paste, so its text
                            // is gone even when the paste fails.
                            sessions.commit(&id).and_then(|text| {
                                if text.is_empty() {
                                    return Ok(DaemonResponse::Done);
                                }
                                runtime
                                    .execute(Action::Paste {
                                        text,
                                        sensitivity: Sensitivity::Sensitive,
                                        overlay_reset: None,
                                    })
                                    .map(|_| DaemonResponse::Done)
                            })
                        }
                        DaemonRequest::Status
                        | DaemonRequest::Catalog(_)
                        | DaemonRequest::Cancel { .. }
                        | DaemonRequest::SessionCancel { .. }
                        | DaemonRequest::SessionKey { .. }
                        | DaemonRequest::SessionStatus => Err(anyhow::anyhow!(
                            "request must be handled off the serialized worker"
                        )),
                    }
                    .map_err(|error| format!("{error:#}"));
                    status
                        .lock()
                        .expect("status mutex poisoned")
                        .active_workflow = None;
                    let _ = response.send(result);
                }
            }
        }
    });
}

/// Release held bridge keys in stamp order once they are old enough, apply
/// them, and send a due commit to the serialized worker. The returned sender
/// wakes it; while idle it blocks, so an unused bridge costs nothing.
fn spawn_bridge_flusher(
    sessions: Arc<SessionRegistry>,
    worker: Sender<Job>,
    status: Arc<Mutex<DaemonStatus>>,
) -> Sender<()> {
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    thread::spawn(move || {
        while wake_rx.recv().is_ok() {
            loop {
                // Drain wake-ups before checking, so one sent after the final
                // pending check is still waiting when this loop ends.
                while wake_rx.try_recv().is_ok() {}
                let outcome = sessions.bridge_flush(monotonic_ns());
                if let Some(id) = outcome.commit {
                    // The commit key was already acknowledged to its client, so
                    // a failure can only be logged, never returned. The log
                    // line names no text.
                    if let Err(error) =
                        submit_to_worker(&worker, &status, DaemonRequest::SessionCommit { id })
                    {
                        eprintln!("xretyped: session commit failed: {error}");
                    }
                }
                if sessions.bridge_pending() == 0 {
                    break;
                }
                thread::sleep(BRIDGE_FLUSH_INTERVAL);
            }
        }
    });
    wake_tx
}

fn spawn_session_reaper(sessions: Arc<SessionRegistry>) {
    thread::spawn(move || {
        loop {
            thread::sleep(SESSION_REAP_INTERVAL);
            sessions.expire();
        }
    });
}

fn reload_registry(
    path: &Path,
    registry: &mut WorkflowRegistry,
    status: &Arc<Mutex<DaemonStatus>>,
) {
    match WorkflowRegistry::load(path) {
        Ok(candidate) => {
            let count = candidate.workflow_count();
            *registry = candidate;
            let mut current = status.lock().expect("status mutex poisoned");
            current.config_generation += 1;
            current.workflow_count = count;
            current.last_reload_error = None;
        }
        Err(error) => {
            status
                .lock()
                .expect("status mutex poisoned")
                .last_reload_error = Some(format!("{error:#}"));
        }
    }
}

fn spawn_watcher(path: PathBuf, jobs: Sender<Job>) -> Result<()> {
    let watch_path = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&watch_path).with_context(|| {
        format!(
            "could not create automation directory {}",
            watch_path.display()
        )
    })?;
    let (events_tx, events_rx) = mpsc::channel();
    let target_path = path.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else {
            return;
        };
        if event_changes_target(&event.kind, &event.paths, &target_path) {
            let _ = events_tx.send(());
        }
    })
    .context("could not create automation file watcher")?;
    watcher
        .watch(&watch_path, RecursiveMode::NonRecursive)
        .with_context(|| format!("could not watch {}", watch_path.display()))?;
    thread::spawn(move || {
        let _watcher = watcher;
        while events_rx.recv().is_ok() {
            thread::sleep(Duration::from_millis(150));
            while events_rx.try_recv().is_ok() {}
            if jobs.send(Job::Reload).is_err() {
                break;
            }
        }
    });
    Ok(())
}

fn event_changes_target(kind: &notify::EventKind, paths: &[PathBuf], target: &Path) -> bool {
    paths.iter().any(|path| path == target)
        && matches!(
            kind,
            notify::EventKind::Create(_)
                | notify::EventKind::Modify(_)
                | notify::EventKind::Remove(_)
        )
}

fn ensure_private_directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .with_context(|| format!("could not create runtime directory {}", path.display()))?;
    let metadata = fs::metadata(path)?;
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid {
        bail!(
            "runtime directory {} is not owned by the current user",
            path.display()
        );
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if UnixStream::connect(path).is_ok() {
        bail!("xretyped is already running at {}", path.display());
    }
    fs::remove_file(path)
        .with_context(|| format!("could not remove stale socket {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use notify::{
        EventKind,
        event::{AccessKind, ModifyKind},
    };

    use crate::{
        config::Config,
        daemon::{
            ipc::CatalogQuery,
            jobs::{JobKind, JobRegistry},
        },
    };

    use super::{build_catalog_response, ensure_private_directory, event_changes_target};

    #[test]
    fn a_cancelled_catalog_query_is_discarded_before_loading() {
        let registry = JobRegistry::new();
        let guard = registry.begin(JobKind::Catalog, None);
        let id = registry.snapshot()[0].id;
        assert!(registry.cancel(id));
        let token = guard.token().clone();
        let result = build_catalog_response(
            CatalogQuery::List { kind: None },
            &Config::default(),
            &token,
        );
        assert_eq!(result.unwrap_err(), "request cancelled");
    }

    #[test]
    fn runtime_directory_is_user_only() {
        let path = std::env::temp_dir().join(format!("xretyped-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        ensure_private_directory(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn watcher_ignores_reads_and_unrelated_files() {
        let target = std::path::Path::new("/config/automations.yml");
        assert!(!event_changes_target(
            &EventKind::Access(AccessKind::Any),
            &[target.to_path_buf()],
            target
        ));
        assert!(!event_changes_target(
            &EventKind::Modify(ModifyKind::Any),
            &[std::path::PathBuf::from("/config/other.yml")],
            target
        ));
        assert!(event_changes_target(
            &EventKind::Modify(ModifyKind::Any),
            &[target.to_path_buf()],
            target
        ));
    }
}
