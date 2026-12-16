//! The single interactive session the daemon may own at a time.
//!
//! A session buffers typed input in per-field buffers until it is committed
//! (one protected paste) or cancelled. The buffered text is sensitive, so it is
//! never part of a summary, a status response, an error message, or a log line,
//! and it is dropped when the session is committed, cancelled, or expires.
//!
//! Ordering is explicit: every input carries a sequence number that must follow
//! the previous one exactly, so a lost, duplicated, or reordered input is
//! rejected instead of silently corrupting the buffer. The session ID is
//! checked on every call, so a client holding the ID of a finished session can
//! never write into a newer one.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// Idle lifetime of a session when the opener does not choose one.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest lifetime a client may request.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(600);
/// Most fields one session may hold.
pub const MAX_FIELDS: u32 = 64;
/// Most bytes one field may buffer.
pub const MAX_FIELD_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionKind {
    Snippet,
    Palette,
}

impl SessionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Snippet => "snippet",
            Self::Palette => "palette",
        }
    }
}

/// One input event for the active field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionInput {
    /// Append text.
    Text(String),
    /// Remove up to `count` trailing characters. A repeated key is sent as one
    /// event with its count, which is how repeats are coalesced.
    Backspace { count: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionDirection {
    Next,
    Previous,
}

/// A redacted view of the active session. It never carries buffered text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub kind: SessionKind,
    /// Zero-based index of the field receiving input.
    pub field: u32,
    pub fields: u32,
    /// The sequence number of the last accepted input; `0` before any.
    pub last_seq: u64,
    pub age_ms: u64,
}

struct Session {
    id: String,
    kind: SessionKind,
    buffers: Vec<String>,
    field: usize,
    last_seq: u64,
    started: Instant,
    deadline: Instant,
}

impl Session {
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn summary(&self) -> SessionSummary {
        SessionSummary {
            id: self.id.clone(),
            kind: self.kind,
            field: self.field as u32,
            fields: self.buffers.len() as u32,
            last_seq: self.last_seq,
            age_ms: Instant::now()
                .saturating_duration_since(self.started)
                .as_millis() as u64,
        }
    }
}

/// Owns at most one active session. Methods take `&self` so connection threads
/// (cancel, status) and the serialized worker (everything else) can share it.
#[derive(Default)]
pub struct SessionRegistry {
    next_id: AtomicU64,
    active: Mutex<Option<Session>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open the single interactive session and return its ID.
    pub fn open(
        &self,
        kind: SessionKind,
        fields: u32,
        timeout: Option<Duration>,
    ) -> Result<String> {
        if fields == 0 || fields > MAX_FIELDS {
            bail!("a session needs between 1 and {MAX_FIELDS} fields");
        }
        let timeout = timeout.unwrap_or(DEFAULT_TIMEOUT).min(MAX_TIMEOUT);
        let mut active = self.lock();
        drop_if_expired(&mut active);
        if active.is_some() {
            bail!("an interactive session is already active");
        }
        let serial = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("s{serial}-{:08x}", nonce());
        let now = Instant::now();
        *active = Some(Session {
            id: id.clone(),
            kind,
            buffers: vec![String::new(); fields as usize],
            field: 0,
            last_seq: 0,
            started: now,
            deadline: now + timeout,
        });
        Ok(id)
    }

    /// Apply one input. `seq` must be exactly one past the last accepted input.
    pub fn input(&self, id: &str, seq: u64, input: SessionInput) -> Result<()> {
        self.with_session(id, |session| {
            let expected = session.last_seq + 1;
            if seq != expected {
                bail!("out-of-order session input: expected sequence {expected}, got {seq}");
            }
            let buffer = &mut session.buffers[session.field];
            match input {
                SessionInput::Text(text) => {
                    if buffer.len() + text.len() > MAX_FIELD_BYTES {
                        bail!("session field exceeds the {MAX_FIELD_BYTES} byte limit");
                    }
                    buffer.push_str(&text);
                }
                SessionInput::Backspace { count } => {
                    for _ in 0..count {
                        if buffer.pop().is_none() {
                            break;
                        }
                    }
                }
            }
            session.last_seq = seq;
            Ok(())
        })
    }

    /// Move to the next or previous field, wrapping at the ends.
    pub fn navigate(&self, id: &str, direction: SessionDirection) -> Result<()> {
        self.with_session(id, |session| {
            let count = session.buffers.len();
            session.field = match direction {
                SessionDirection::Next => (session.field + 1) % count,
                SessionDirection::Previous => (session.field + count - 1) % count,
            };
            Ok(())
        })
    }

    /// Close the session and hand back its text, fields concatenated in order,
    /// for exactly one protected paste.
    pub fn commit(&self, id: &str) -> Result<String> {
        let mut active = self.lock();
        check(&mut active, id)?;
        let session = active.take().expect("checked above");
        Ok(session.buffers.concat())
    }

    /// Close the session and discard its text. A stale or unknown ID is not an
    /// error, so an Escape handler can always cancel safely. Returns whether a
    /// live session matched.
    pub fn cancel(&self, id: &str) -> bool {
        let mut active = self.lock();
        drop_if_expired(&mut active);
        if active.as_ref().is_some_and(|session| session.id == id) {
            *active = None;
            true
        } else {
            false
        }
    }

    /// Discard the session if it has timed out. The daemon calls this on a timer
    /// so an abandoned session's text does not linger until the next request.
    pub fn expire(&self) {
        drop_if_expired(&mut self.lock());
    }

    pub fn summary(&self) -> Option<SessionSummary> {
        let mut active = self.lock();
        drop_if_expired(&mut active);
        active.as_ref().map(Session::summary)
    }

    fn with_session<R>(
        &self,
        id: &str,
        apply: impl FnOnce(&mut Session) -> Result<R>,
    ) -> Result<R> {
        let mut active = self.lock();
        check(&mut active, id)?;
        apply(active.as_mut().expect("checked above"))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Session>> {
        self.active.lock().expect("session registry poisoned")
    }
}

fn drop_if_expired(active: &mut Option<Session>) {
    if active.as_ref().is_some_and(Session::expired) {
        *active = None;
    }
}

/// Verify `id` names the live session, expiring it first. Errors never reveal
/// the active session's ID.
fn check(active: &mut Option<Session>, id: &str) -> Result<()> {
    match active.as_ref() {
        None => bail!("no active session; the session ID is stale"),
        Some(session) if session.id != id => bail!("stale session ID"),
        Some(session) if session.expired() => {
            *active = None;
            bail!("session expired")
        }
        Some(_) => Ok(()),
    }
}

fn nonce() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or_default();
    nanos ^ std::process::id().rotate_left(16)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{MAX_FIELD_BYTES, SessionDirection, SessionInput, SessionKind, SessionRegistry};

    fn text(value: &str) -> SessionInput {
        SessionInput::Text(value.to_owned())
    }

    #[test]
    fn only_one_session_may_be_active() {
        let registry = SessionRegistry::new();
        let id = registry.open(SessionKind::Snippet, 1, None).unwrap();
        let error = registry.open(SessionKind::Palette, 1, None).unwrap_err();
        assert!(error.to_string().contains("already active"));
        assert!(registry.cancel(&id));
        assert!(registry.open(SessionKind::Palette, 1, None).is_ok());
    }

    #[test]
    fn inputs_must_arrive_in_exact_sequence() {
        let registry = SessionRegistry::new();
        let id = registry.open(SessionKind::Snippet, 1, None).unwrap();
        registry.input(&id, 1, text("ab")).unwrap();
        // A repeated, skipped, or reordered sequence number is rejected and
        // leaves the buffer untouched.
        for bad in [1, 3, 0] {
            let error = registry.input(&id, bad, text("x")).unwrap_err();
            assert!(error.to_string().contains("expected sequence 2"));
        }
        registry
            .input(&id, 2, SessionInput::Backspace { count: 1 })
            .unwrap();
        registry.input(&id, 3, text("c")).unwrap();
        assert_eq!(registry.summary().unwrap().last_seq, 3);
        assert_eq!(registry.commit(&id).unwrap(), "ac");
    }

    #[test]
    fn a_finished_sessions_id_is_stale_for_the_next_one() {
        let registry = SessionRegistry::new();
        let old = registry.open(SessionKind::Snippet, 1, None).unwrap();
        registry.input(&old, 1, text("secret")).unwrap();
        registry.commit(&old).unwrap();

        let new = registry.open(SessionKind::Snippet, 1, None).unwrap();
        assert_ne!(old, new);
        for error in [
            registry.input(&old, 1, text("leak")).unwrap_err(),
            registry.navigate(&old, SessionDirection::Next).unwrap_err(),
            registry.commit(&old).unwrap_err(),
        ] {
            assert!(error.to_string().contains("stale"));
            // The error must not disclose the live session's ID.
            assert!(!error.to_string().contains(&new));
        }
        assert_eq!(registry.commit(&new).unwrap(), "");
    }

    #[test]
    fn navigation_wraps_and_commit_concatenates_fields_in_order() {
        let registry = SessionRegistry::new();
        let id = registry.open(SessionKind::Snippet, 3, None).unwrap();
        registry.input(&id, 1, text("a")).unwrap();
        registry.navigate(&id, SessionDirection::Next).unwrap();
        registry.input(&id, 2, text("b")).unwrap();
        registry.navigate(&id, SessionDirection::Previous).unwrap();
        registry.navigate(&id, SessionDirection::Previous).unwrap();
        assert_eq!(registry.summary().unwrap().field, 2);
        registry.input(&id, 3, text("c")).unwrap();
        assert_eq!(registry.commit(&id).unwrap(), "abc");
        assert!(registry.summary().is_none());
    }

    #[test]
    fn cancel_discards_text_and_tolerates_stale_ids() {
        let registry = SessionRegistry::new();
        let id = registry.open(SessionKind::Snippet, 1, None).unwrap();
        registry.input(&id, 1, text("secret")).unwrap();
        assert!(!registry.cancel("s999-deadbeef"));
        assert!(registry.summary().is_some());
        assert!(registry.cancel(&id));
        assert!(registry.summary().is_none());
        assert!(!registry.cancel(&id));
    }

    #[test]
    fn an_elapsed_timeout_clears_the_session() {
        let registry = SessionRegistry::new();
        let id = registry
            .open(SessionKind::Snippet, 1, Some(Duration::ZERO))
            .unwrap();
        let error = registry.input(&id, 1, text("late")).unwrap_err();
        assert!(error.to_string().contains("expired"));
        assert!(registry.summary().is_none());

        let id = registry
            .open(SessionKind::Snippet, 1, Some(Duration::ZERO))
            .unwrap();
        registry.expire();
        assert!(!registry.cancel(&id));
        // A new session can open once the old one is gone.
        assert!(registry.open(SessionKind::Snippet, 1, None).is_ok());
    }

    #[test]
    fn summaries_and_limits_never_expose_buffered_text() {
        let registry = SessionRegistry::new();
        assert!(registry.open(SessionKind::Snippet, 0, None).is_err());
        assert!(registry.open(SessionKind::Snippet, 65, None).is_err());

        let id = registry.open(SessionKind::Snippet, 1, None).unwrap();
        registry.input(&id, 1, text("do-not-log-this")).unwrap();
        let summary = serde_json::to_string(&registry.summary().unwrap()).unwrap();
        assert!(!summary.contains("do-not-log-this"));

        let oversized = "x".repeat(MAX_FIELD_BYTES + 1);
        let error = registry.input(&id, 2, text(&oversized)).unwrap_err();
        assert!(error.to_string().contains("byte limit"));
        // A rejected input does not consume its sequence number.
        registry.input(&id, 2, text("ok")).unwrap();
    }
}
