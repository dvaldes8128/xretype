//! The lightweight key client launched by generated xremap session mappings.
//!
//! xremap starts one process per key event, so start-up time is the bridge's
//! latency and jitter budget. This binary does one thing: stamp the event,
//! send it to the daemon, and exit. It reads no configuration, parses no
//! command-line framework, and shows no notification.

use std::process::ExitCode;

fn main() -> ExitCode {
    // Stamp before anything else: events are ordered by launch time.
    xretype::daemon::mark_process_start();
    let mut arguments = std::env::args().skip(1);
    let mut tag = None;
    let mut key = None;
    while let Some(argument) = arguments.next() {
        match (argument.as_str(), key.is_some()) {
            ("--tag", false) => tag = arguments.next().and_then(|value| value.parse().ok()),
            (_, false) => key = Some(argument),
            _ => {
                eprintln!("xretype-key: unexpected argument");
                return ExitCode::from(2);
            }
        }
    }
    let Some(key) = key else {
        eprintln!("usage: xretype-key [--tag N] KEY");
        return ExitCode::from(2);
    };
    match xretype::send_session_key(&key, tag) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xretype-key: {error:#}");
            ExitCode::FAILURE
        }
    }
}
