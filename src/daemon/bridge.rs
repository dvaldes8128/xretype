//! Ordering for the stock-xremap key bridge.
//!
//! Stock xremap forwards a key by launching `xretype session key KEY` once per
//! key event. Each launch is a separate process, so the events reach the daemon
//! on separate connections in whatever order the scheduler lets them through.
//! A static xremap configuration cannot carry a session ID or a sequence
//! number either, so the bridge cannot use the ID and sequence checks of the
//! explicit session RPCs.
//!
//! Instead every launched client reports its process ID and stamps its event
//! with `CLOCK_MONOTONIC` (a clock shared by every process on the host) as the
//! first thing it does.
//!
//! Order comes from the process IDs. xremap starts clients one after another
//! from a single thread, and the kernel hands out process IDs in `fork`
//! order, so the ID order is the launch order. A client's own stamp is not a
//! safe order: under load a client launched first can reach `main` after one
//! launched later. The stamp is used for time instead: the daemon holds each
//! event until its stamp is a window old, so connection and scheduling jitter
//! shorter than the window cannot reorder input, and it rejects stale events,
//! those stamped before the session opened.
//!
//! An event that arrives after a later-launched event was already released can
//! no longer be ordered, so it is rejected and counted as late rather than
//! applied out of order.
//!
//! Nothing here touches typed text beyond the single key of one event; the
//! statistics are counts only.

use std::fmt;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::daemon::session::{SessionDirection, SessionInput};

/// How long an event is held for later-arriving, earlier-stamped events.
/// Typing latency of this size is invisible; anything slower than this between
/// a client's stamp and its arrival at the daemon is rejected as late.
pub const REORDER_WINDOW_NS: u64 = 30_000_000;
/// Most events held at once for one session.
pub const MAX_PENDING: usize = 4096;

/// The shared monotonic clock, in nanoseconds.
pub fn monotonic_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec and CLOCK_MONOTONIC is
    // supported on every Linux target.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    (now.tv_sec as u64) * 1_000_000_000 + now.tv_nsec as u64
}

static PROCESS_START_NS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// Record the clock at the very start of a process. Clients call this first
/// in `main` so a key's stamp reflects when xremap launched it, not how long
/// argument parsing or connecting took.
pub fn mark_process_start() {
    PROCESS_START_NS.get_or_init(monotonic_ns);
}

/// The stamp for this process's key event.
pub fn process_start_ns() -> u64 {
    PROCESS_START_NS.get().copied().unwrap_or_else(monotonic_ns)
}

/// One key the bridge can forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeKey {
    /// A printable character, appended to the active field.
    Char(char),
    Backspace,
    /// Next field.
    Next,
    /// Previous field.
    Previous,
    /// Commit the session with one protected paste.
    Commit,
    /// Cancel the session and discard its text.
    Cancel,
}

impl BridgeKey {
    /// Parse a key argument: a named key, or exactly one printable character.
    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "space" => Self::Char(' '),
            "enter" => Self::Char('\n'),
            "backspace" => Self::Backspace,
            "tab" | "next" => Self::Next,
            "shift-tab" | "previous" => Self::Previous,
            "commit" => Self::Commit,
            "cancel" | "escape" => Self::Cancel,
            _ => {
                let mut characters = value.chars();
                match (characters.next(), characters.next()) {
                    (Some(character), None) if !character.is_control() => Self::Char(character),
                    _ => bail!(
                        "unknown session key; use one printable character or one of: space, \
                         enter, backspace, tab, shift-tab, commit, cancel"
                    ),
                }
            }
        })
    }
}

/// The kernel's largest process ID plus one: process IDs wrap at this value.
fn pid_space() -> u32 {
    static SPACE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *SPACE.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/pid_max")
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .filter(|&maximum| maximum >= 2)
            .unwrap_or(4_194_304)
    })
}

/// Whether process ID `first` was handed out before `second`, allowing for
/// wrap-around: `second` is ahead of `first` by less than half the ID space.
fn pid_before(first: u32, second: u32, space: u32) -> bool {
    first != second && (second + space - first % space) % space < space / 2
}

/// A key event as launched by xremap and stamped by its client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeEvent {
    /// The client's process ID, which orders events by launch.
    pub pid: u32,
    pub stamp_ns: u64,
    /// Optional test-only counter. When every event of a run is tagged 1, 2, 3
    /// in launch order, the daemon can prove that none was lost, duplicated, or
    /// reordered without ever looking at what was typed.
    pub tag: Option<u64>,
    pub key: BridgeKey,
}

/// Counts of what the bridge did with a session's events. Never carries text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeStats {
    /// Events queued for ordering.
    pub accepted: u64,
    /// Events applied to the session buffer (or navigation or commit).
    pub applied: u64,
    /// Applied events merged into a neighbor, as repeated keys are.
    pub coalesced: u64,
    /// Rejected because an event stamped later had already been released.
    pub late: u64,
    /// Rejected because it was stamped before the session opened or after it
    /// closed, so it belongs to no live session.
    pub stale: u64,
    /// Rejected because the field or the ordering buffer was full.
    pub overflow: u64,
    /// Tagged events released out of consecutive order: a lost, duplicated, or
    /// reordered event.
    pub tag_violations: u64,
    /// Events still waiting to be released.
    pub pending: u64,
}

/// Why an event was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Stale,
    Late,
    Overflow,
}

impl fmt::Display for Rejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Stale => "stale session key: it predates the active session",
            Self::Late => "late session key: a later key was already applied",
            Self::Overflow => "session key buffer is full",
        })
    }
}

/// One step to apply to a session after ordering and coalescing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Input(SessionInput),
    Navigate(SessionDirection),
    Commit,
}

/// Holds events until it is safe to release them in stamp order.
#[derive(Debug, Default)]
pub struct Reorder {
    /// In launch order; events of one client keep stamp then arrival order.
    pending: Vec<BridgeEvent>,
    /// The last event released, in launch order. Nothing launched before it
    /// may follow it.
    released: Option<BridgeEvent>,
    last_tag: Option<u64>,
    stats: BridgeStats,
}

impl Reorder {
    /// Queue an event for a session opened at `opened_ns`.
    pub fn ingest(
        &mut self,
        event: BridgeEvent,
        opened_ns: u64,
    ) -> std::result::Result<(), Rejection> {
        if event.stamp_ns < opened_ns {
            self.stats.stale += 1;
            return Err(Rejection::Stale);
        }
        if self
            .released
            .is_some_and(|released| launched_before(&event, &released))
        {
            self.stats.late += 1;
            return Err(Rejection::Late);
        }
        if self.pending.len() >= MAX_PENDING {
            self.stats.overflow += 1;
            return Err(Rejection::Overflow);
        }
        let position = self
            .pending
            .partition_point(|queued| !launched_before(&event, queued));
        self.pending.insert(position, event);
        self.stats.accepted += 1;
        Ok(())
    }

    /// Release, in launch order, the leading events that are old enough that
    /// no earlier-launched event can still be in flight. An old event waits
    /// behind a younger one launched before it.
    pub fn release(&mut self, now_ns: u64) -> Vec<BridgeEvent> {
        let cutoff = now_ns.saturating_sub(REORDER_WINDOW_NS);
        let ready = self
            .pending
            .iter()
            .take_while(|queued| queued.stamp_ns <= cutoff)
            .count();
        let released: Vec<BridgeEvent> = self.pending.drain(..ready).collect();
        for event in &released {
            self.released = Some(*event);
            if let Some(tag) = event.tag {
                if self.last_tag.is_some_and(|previous| tag != previous + 1) {
                    self.stats.tag_violations += 1;
                }
                self.last_tag = Some(tag);
            }
        }
        released
    }

    /// Drop everything still held, for a session that is ending.
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    pub fn stats(&self) -> BridgeStats {
        BridgeStats {
            pending: self.pending.len() as u64,
            ..self.stats
        }
    }

    pub fn record_applied(&mut self, applied: u64, coalesced: u64) {
        self.stats.applied += applied;
        self.stats.coalesced += coalesced;
    }

    pub fn record_overflow(&mut self) {
        self.stats.overflow += 1;
    }

    /// Count events that were released after the session had already decided to
    /// commit, so they belong to no live session.
    pub fn record_stale(&mut self, count: u64) {
        self.stats.stale += count;
    }
}

/// Whether `first` was launched before `second`.
fn launched_before(first: &BridgeEvent, second: &BridgeEvent) -> bool {
    if first.pid == second.pid {
        first.stamp_ns < second.stamp_ns
    } else {
        pid_before(first.pid, second.pid, pid_space())
    }
}

/// Turn ordered events into the fewest steps. Adjacent characters become one
/// text input and adjacent backspaces one counted backspace, which is how key
/// repeats are coalesced. Returns the steps and how many events were merged
/// away. `Cancel` never reaches here; the registry handles it on arrival.
pub fn coalesce(events: &[BridgeEvent]) -> (Vec<Step>, u64) {
    let mut steps: Vec<Step> = Vec::new();
    for event in events {
        match (event.key, steps.last_mut()) {
            (BridgeKey::Char(character), Some(Step::Input(SessionInput::Text(text)))) => {
                text.push(character);
            }
            (BridgeKey::Char(character), _) => {
                steps.push(Step::Input(SessionInput::Text(character.to_string())));
            }
            (BridgeKey::Backspace, Some(Step::Input(SessionInput::Backspace { count }))) => {
                *count += 1;
            }
            (BridgeKey::Backspace, _) => {
                steps.push(Step::Input(SessionInput::Backspace { count: 1 }));
            }
            (BridgeKey::Next, _) => steps.push(Step::Navigate(SessionDirection::Next)),
            (BridgeKey::Previous, _) => steps.push(Step::Navigate(SessionDirection::Previous)),
            (BridgeKey::Commit, _) => steps.push(Step::Commit),
            (BridgeKey::Cancel, _) => {}
        }
    }
    let merged = events.len() as u64 - steps.len() as u64;
    (steps, merged)
}

#[cfg(test)]
mod tests {
    use super::{BridgeEvent, BridgeKey, REORDER_WINDOW_NS, Reorder, Step, coalesce, monotonic_ns};
    use crate::daemon::session::SessionInput;

    /// An event whose process ID follows its stamp, as when clients start in
    /// launch order.
    fn event(stamp_ns: u64, key: BridgeKey) -> BridgeEvent {
        BridgeEvent {
            pid: (stamp_ns % 1000) as u32 + 1,
            stamp_ns,
            tag: None,
            key,
        }
    }

    fn tagged(stamp_ns: u64, tag: u64) -> BridgeEvent {
        BridgeEvent {
            pid: (stamp_ns % 1000) as u32 + 1,
            stamp_ns,
            tag: Some(tag),
            key: BridgeKey::Char('x'),
        }
    }

    #[test]
    fn keys_parse_as_names_or_one_printable_character() {
        assert_eq!(BridgeKey::parse("a").unwrap(), BridgeKey::Char('a'));
        assert_eq!(BridgeKey::parse("-").unwrap(), BridgeKey::Char('-'));
        assert_eq!(BridgeKey::parse("é").unwrap(), BridgeKey::Char('é'));
        assert_eq!(BridgeKey::parse("space").unwrap(), BridgeKey::Char(' '));
        assert_eq!(BridgeKey::parse("enter").unwrap(), BridgeKey::Char('\n'));
        assert_eq!(BridgeKey::parse("shift-tab").unwrap(), BridgeKey::Previous);
        assert_eq!(BridgeKey::parse("cancel").unwrap(), BridgeKey::Cancel);
        for bad in ["", "ab", "\n", "\u{7}", "Ctrl-a"] {
            assert!(BridgeKey::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn events_are_released_in_stamp_order_after_the_window() {
        let mut reorder = Reorder::default();
        let base = 1_000_000_000;
        // Arrival order differs from stamp order.
        for stamp in [base + 30, base + 10, base + 20] {
            reorder
                .ingest(event(stamp, BridgeKey::Backspace), base)
                .unwrap();
        }
        // Too soon: still inside the window.
        assert!(reorder.release(base + 20).is_empty());
        let released = reorder.release(base + 30 + REORDER_WINDOW_NS);
        let stamps: Vec<u64> = released.iter().map(|event| event.stamp_ns).collect();
        assert_eq!(stamps, [base + 10, base + 20, base + 30]);
        assert_eq!(reorder.pending(), 0);
    }

    #[test]
    fn an_event_older_than_a_released_one_is_rejected_as_late() {
        let mut reorder = Reorder::default();
        let base = 1_000_000_000;
        reorder
            .ingest(event(base + 50, BridgeKey::Char('b')), base)
            .unwrap();
        reorder.release(base + 50 + REORDER_WINDOW_NS);
        let error = reorder
            .ingest(event(base + 40, BridgeKey::Char('a')), base)
            .unwrap_err();
        assert_eq!(error, super::Rejection::Late);
        // An event stamped after the released one is still fine.
        assert!(
            reorder
                .ingest(event(base + 60, BridgeKey::Char('c')), base)
                .is_ok()
        );
        let stats = reorder.stats();
        assert_eq!((stats.accepted, stats.late, stats.pending), (2, 1, 1));
    }

    #[test]
    fn an_event_stamped_before_the_session_opened_is_stale() {
        let mut reorder = Reorder::default();
        let error = reorder
            .ingest(event(99, BridgeKey::Char('a')), 100)
            .unwrap_err();
        assert_eq!(error, super::Rejection::Stale);
        assert_eq!(reorder.stats().stale, 1);
        assert_eq!(reorder.pending(), 0);
    }

    #[test]
    fn the_buffer_is_bounded() {
        let mut reorder = Reorder::default();
        for index in 0..super::MAX_PENDING as u64 {
            reorder
                .ingest(event(index, BridgeKey::Char('a')), 0)
                .unwrap();
        }
        assert_eq!(
            reorder
                .ingest(event(1, BridgeKey::Char('a')), 0)
                .unwrap_err(),
            super::Rejection::Overflow
        );
    }

    #[test]
    fn tags_prove_that_nothing_was_lost_duplicated_or_reordered() {
        let mut reorder = Reorder::default();
        for (stamp, tag) in [(10, 2), (5, 1), (20, 3)] {
            reorder.ingest(tagged(stamp, tag), 0).unwrap();
        }
        reorder.release(u64::MAX);
        assert_eq!(reorder.stats().tag_violations, 0);

        // A missing tag and a repeated tag are both violations.
        let mut reorder = Reorder::default();
        for (stamp, tag) in [(1, 1), (2, 3), (3, 3)] {
            reorder.ingest(tagged(stamp, tag), 0).unwrap();
        }
        reorder.release(u64::MAX);
        assert_eq!(reorder.stats().tag_violations, 2);
    }

    #[test]
    fn repeats_coalesce_into_single_steps() {
        let events: Vec<BridgeEvent> = [
            BridgeKey::Char('a'),
            BridgeKey::Char('a'),
            BridgeKey::Char('b'),
            BridgeKey::Backspace,
            BridgeKey::Backspace,
            BridgeKey::Backspace,
            BridgeKey::Next,
            BridgeKey::Char('c'),
            BridgeKey::Commit,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, key)| event(index as u64, key))
        .collect();
        let (steps, merged) = coalesce(&events);
        assert_eq!(
            steps,
            [
                Step::Input(SessionInput::Text("aab".to_owned())),
                Step::Input(SessionInput::Backspace { count: 3 }),
                Step::Navigate(crate::daemon::session::SessionDirection::Next),
                Step::Input(SessionInput::Text("c".to_owned())),
                Step::Commit,
            ]
        );
        assert_eq!(merged, 4);
    }

    /// Simulate xremap launching one client per key at a fixed rate. Clients
    /// reach `main` (and take their stamp) up to 8 ms after launch, so stamps
    /// are not in launch order, and then reach the daemon after a further
    /// delay. Process IDs follow launch order. The daemon must still see every
    /// key exactly once in launch order.
    #[test]
    fn jittered_bursts_are_released_without_loss_or_reordering() {
        const KEYS: u64 = 5_000;
        const SPACING_NS: u64 = 200_000; // 5,000 keys per second
        const START_JITTER_NS: u64 = 8_000_000;
        let delivery_bound = REORDER_WINDOW_NS - START_JITTER_NS - 1_000_000;
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let base = 10_000_000_000;
        let mut arrivals: Vec<(u64, BridgeEvent)> = (1..=KEYS)
            .map(|tag| {
                let stamp = base + tag * SPACING_NS + next() % START_JITTER_NS;
                let event = BridgeEvent {
                    pid: 1000 + tag as u32,
                    stamp_ns: stamp,
                    tag: Some(tag),
                    key: BridgeKey::Char('x'),
                };
                (stamp + next() % delivery_bound, event)
            })
            .collect();
        arrivals.sort_by_key(|(arrival, _)| *arrival);

        let mut reorder = Reorder::default();
        let mut released = Vec::new();
        for (arrival, event) in arrivals {
            reorder.ingest(event, base).expect("within the window");
            released.extend(reorder.release(arrival));
        }
        released.extend(reorder.release(u64::MAX));

        let tags: Vec<u64> = released.iter().filter_map(|event| event.tag).collect();
        assert_eq!(tags, (1..=KEYS).collect::<Vec<_>>());
        let stats = reorder.stats();
        assert_eq!((stats.late, stats.stale, stats.tag_violations), (0, 0, 0));
    }

    #[test]
    fn process_ids_order_events_across_wrap_around() {
        use super::pid_before;
        let space = 1000;
        assert!(pid_before(10, 11, space));
        assert!(!pid_before(11, 10, space));
        assert!(!pid_before(10, 10, space));
        // After the ID space wraps, small IDs come after large ones.
        assert!(pid_before(998, 301, space));
        assert!(!pid_before(301, 998, space));
    }

    #[test]
    fn the_monotonic_clock_never_goes_backwards() {
        let first = monotonic_ns();
        let second = monotonic_ns();
        assert!(second >= first && first > 0);
    }
}
