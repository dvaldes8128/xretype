use std::{
    collections::BTreeMap,
    env,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    actions::Action,
    catalog::{CatalogEntry, CatalogKind, WorkflowExplanation},
    daemon::{
        bridge::BridgeKey,
        jobs::JobSummary,
        session::{SessionDirection, SessionInput, SessionKind, SessionSummary},
    },
};

pub const PROTOCOL_VERSION: u32 = 4;
const MAX_MESSAGE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub version: u32,
    pub request: DaemonRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonRequest {
    Execute(Action),
    Run {
        workflow: String,
        parameters: BTreeMap<String, String>,
    },
    Reload,
    Status,
    /// Query the daemon's live metadata catalog. Served off the serialized
    /// worker so it never delays queued input actions.
    Catalog(CatalogQuery),
    /// Request cancellation of an in-flight asynchronous job by its id.
    Cancel {
        job: u64,
    },
    /// Open the single interactive session. Fails while another is active.
    SessionOpen {
        kind: SessionKind,
        /// Number of fields the session buffers; at least 1.
        fields: u32,
        /// Idle lifetime in milliseconds; the daemon default and cap apply.
        timeout_ms: Option<u64>,
    },
    /// Append to the active field. `seq` must follow the last accepted input
    /// exactly, so loss, duplication, and reordering are rejected.
    SessionInput {
        id: String,
        seq: u64,
        input: SessionInput,
    },
    SessionNavigate {
        id: String,
        direction: SessionDirection,
    },
    /// Close the session with one protected paste of its buffered text.
    SessionCommit {
        id: String,
    },
    /// Discard the session and its text. Served off the worker so Escape is
    /// never delayed behind queued input, and a stale ID is not an error.
    SessionCancel {
        id: String,
    },
    SessionStatus,
    /// One key launched by stock xremap for the active session. The key names
    /// no session ID: a static xremap configuration cannot carry one, so the
    /// client's monotonic `stamp_ns` decides which session the key belongs to
    /// and its place in the order. Handled off the worker; the daemon orders
    /// and applies it shortly after acknowledging.
    SessionKey {
        /// The client's process ID. xremap launches clients one at a time and
        /// the kernel assigns IDs in launch order, so this orders keys.
        pid: u32,
        stamp_ns: u64,
        /// Optional test-only counter used by the stress gate to prove that no
        /// key was lost, duplicated, or reordered.
        tag: Option<u64>,
        key: BridgeKey,
    },
}

impl DaemonRequest {
    /// Whether this request must run on the serialized input worker because it
    /// changes input or configuration state. Everything else is an
    /// asynchronous single-shot request handled on the connection thread.
    pub fn is_serialized_input(&self) -> bool {
        matches!(
            self,
            DaemonRequest::Execute(_)
                | DaemonRequest::Run { .. }
                | DaemonRequest::Reload
                | DaemonRequest::SessionOpen { .. }
                | DaemonRequest::SessionInput { .. }
                | DaemonRequest::SessionNavigate { .. }
                | DaemonRequest::SessionCommit { .. }
        )
    }
}

/// A read-only query against the metadata catalog. It never carries or returns
/// personal-information values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CatalogQuery {
    List { kind: Option<CatalogKind> },
    Describe { id: String },
    Explain { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub version: u32,
    pub result: std::result::Result<DaemonResponse, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonResponse {
    Done,
    Status(DaemonStatus),
    CatalogEntries(Vec<CatalogEntry>),
    CatalogEntry(CatalogEntry),
    Explanation(WorkflowExplanation),
    /// Whether a live job or session matched the cancellation request.
    Cancelled(bool),
    SessionOpened {
        id: String,
    },
    /// The active session's redacted summary, or `None` when there is none.
    Session(Option<SessionSummary>),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub config_generation: u64,
    pub workflow_count: usize,
    pub active_workflow: Option<String>,
    pub queue_depth: usize,
    pub active_overlay: Option<String>,
    /// The id of the single active interactive session, if any.
    pub active_session: Option<String>,
    /// Redacted summaries of asynchronous single-shot jobs currently running
    /// off the serialized worker.
    pub active_jobs: Vec<JobSummary>,
    pub last_reload_error: Option<String>,
}

pub fn socket_path() -> PathBuf {
    runtime_root().join("xretype/xretyped.sock")
}

pub(crate) fn runtime_root() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(format!("/tmp/xretype-runtime-{}", unsafe {
                libc::geteuid()
            }))
        })
}

pub fn call(request: DaemonRequest) -> Result<DaemonResponse> {
    let path = socket_path();
    let stream = UnixStream::connect(&path).with_context(|| {
        format!(
            "could not connect to xretyped at {}; start the user service or use --standalone",
            path.display()
        )
    })?;
    exchange(stream, request)
}

/// Like [`call`], but return `Ok(None)` when the daemon is not running so a
/// caller can transparently fall back to a local, daemon-independent path.
pub fn try_call(request: DaemonRequest) -> Result<Option<DaemonResponse>> {
    let path = socket_path();
    match UnixStream::connect(&path) {
        Ok(stream) => exchange(stream, request).map(Some),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error)
            .with_context(|| format!("could not connect to xretyped at {}", path.display())),
    }
}

fn exchange(mut stream: UnixStream, request: DaemonRequest) -> Result<DaemonResponse> {
    write_envelope(
        &mut stream,
        &RequestEnvelope {
            version: PROTOCOL_VERSION,
            request,
        },
    )?;
    let response: ResponseEnvelope = read_json_line(&mut stream)?;
    if response.version != PROTOCOL_VERSION {
        bail!(
            "xretyped protocol version mismatch: client {}, server {}",
            PROTOCOL_VERSION,
            response.version
        );
    }
    response.result.map_err(anyhow::Error::msg)
}

/// A request read from a connection, or a protocol-version mismatch detected
/// before the request body is interpreted.
pub(crate) enum IncomingRequest {
    Request(DaemonRequest),
    VersionMismatch(u32),
}

#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

pub(crate) fn read_request(stream: &mut UnixStream) -> Result<IncomingRequest> {
    classify_request(&read_line(stream)?)
}

/// Check the protocol version before decoding the request body, so a version
/// mismatch is reported explicitly even when the body carries a request type
/// this version does not recognize.
fn classify_request(line: &str) -> Result<IncomingRequest> {
    let probe: VersionProbe =
        serde_json::from_str(line).context("could not decode daemon message")?;
    if probe.version != PROTOCOL_VERSION {
        return Ok(IncomingRequest::VersionMismatch(probe.version));
    }
    let envelope: RequestEnvelope =
        serde_json::from_str(line).context("could not decode daemon message")?;
    Ok(IncomingRequest::Request(envelope.request))
}

pub(crate) fn write_response(stream: &mut UnixStream, response: &ResponseEnvelope) -> Result<()> {
    write_envelope(stream, response)
}

fn write_envelope<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<()> {
    serde_json::to_writer(&mut *stream, value).context("could not encode daemon message")?;
    stream
        .write_all(b"\n")
        .context("could not write daemon message")?;
    stream.flush().context("could not flush daemon message")
}

fn read_line(stream: &mut UnixStream) -> Result<String> {
    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_MESSAGE_BYTES));
    let bytes = reader
        .read_line(&mut line)
        .context("could not read daemon message")?;
    if bytes == 0 {
        bail!("daemon closed the connection without a message");
    }
    if bytes as u64 >= MAX_MESSAGE_BYTES {
        bail!("daemon message exceeds the 1 MiB limit");
    }
    Ok(line)
}

fn read_json_line<T: for<'de> Deserialize<'de>>(stream: &mut UnixStream) -> Result<T> {
    serde_json::from_str(&read_line(stream)?).context("could not decode daemon message")
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogQuery, DaemonRequest, IncomingRequest, PROTOCOL_VERSION, RequestEnvelope,
        SessionDirection, SessionInput, SessionKind, classify_request,
    };

    #[test]
    fn an_older_protocol_version_is_detected_before_the_body() {
        let line = r#"{"version":0,"request":{"Status":null}}"#;
        match classify_request(line).unwrap() {
            IncomingRequest::VersionMismatch(version) => assert_eq!(version, 0),
            IncomingRequest::Request(_) => panic!("expected a version mismatch"),
        }
    }

    #[test]
    fn a_matching_protocol_version_decodes_the_request() {
        let line = format!(r#"{{"version":{PROTOCOL_VERSION},"request":{{"Status":null}}}}"#);
        match classify_request(&line).unwrap() {
            IncomingRequest::Request(request) => assert!(!request.is_serialized_input()),
            IncomingRequest::VersionMismatch(_) => panic!("expected a decoded request"),
        }
    }

    #[test]
    fn protocol_round_trips_without_sensitive_debug_output_requirement() {
        let envelope = RequestEnvelope {
            version: PROTOCOL_VERSION,
            request: DaemonRequest::Run {
                workflow: "example".to_owned(),
                parameters: [("value".to_owned(), "secret".to_owned())]
                    .into_iter()
                    .collect(),
            },
        };
        let encoded = serde_json::to_string(&envelope).unwrap();
        let decoded: RequestEnvelope = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.version, PROTOCOL_VERSION);
    }

    #[test]
    fn catalog_and_cancel_round_trip_and_stay_off_the_worker() {
        for request in [
            DaemonRequest::Catalog(CatalogQuery::List { kind: None }),
            DaemonRequest::Catalog(CatalogQuery::Describe {
                id: "workflow:hello".to_owned(),
            }),
            DaemonRequest::Cancel { job: 1 },
            DaemonRequest::Status,
        ] {
            assert!(!request.is_serialized_input());
            let encoded = serde_json::to_string(&request).unwrap();
            let decoded: DaemonRequest = serde_json::from_str(&encoded).unwrap();
            assert!(!decoded.is_serialized_input());
        }
    }

    #[test]
    fn session_input_is_serialized_but_cancel_and_status_are_not() {
        let serialized = [
            DaemonRequest::SessionOpen {
                kind: SessionKind::Snippet,
                fields: 1,
                timeout_ms: None,
            },
            DaemonRequest::SessionInput {
                id: "s1".to_owned(),
                seq: 1,
                input: SessionInput::Text("x".to_owned()),
            },
            DaemonRequest::SessionNavigate {
                id: "s1".to_owned(),
                direction: SessionDirection::Next,
            },
            DaemonRequest::SessionCommit {
                id: "s1".to_owned(),
            },
        ];
        for request in serialized {
            assert!(request.is_serialized_input());
            let encoded = serde_json::to_string(&request).unwrap();
            let decoded: DaemonRequest = serde_json::from_str(&encoded).unwrap();
            assert!(decoded.is_serialized_input());
        }
        // Escape must never queue behind input, and status must stay live.
        assert!(
            !DaemonRequest::SessionCancel {
                id: "s1".to_owned()
            }
            .is_serialized_input()
        );
        assert!(!DaemonRequest::SessionStatus.is_serialized_input());
    }

    #[test]
    fn bridge_keys_are_acknowledged_off_the_worker() {
        let request = DaemonRequest::SessionKey {
            pid: 1,
            stamp_ns: 42,
            tag: Some(7),
            key: crate::daemon::bridge::BridgeKey::Char('a'),
        };
        // Ordering happens in the daemon's flusher, so a launched client is
        // never held behind queued input and Escape is never delayed.
        assert!(!request.is_serialized_input());
        let decoded: DaemonRequest =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
        assert!(matches!(
            decoded,
            DaemonRequest::SessionKey {
                stamp_ns: 42,
                tag: Some(7),
                ..
            }
        ));
    }

    #[test]
    fn input_and_configuration_requests_stay_serialized() {
        assert!(DaemonRequest::Reload.is_serialized_input());
        assert!(
            DaemonRequest::Run {
                workflow: "w".to_owned(),
                parameters: Default::default(),
            }
            .is_serialized_input()
        );
    }
}
