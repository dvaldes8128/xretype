//! The key-bridge release gate: launch key clients the way stock xremap does
//! and verify that the daemon saw every key exactly once, in launch order.
//!
//! xremap runs a `launch` mapping by spawning the command without waiting for
//! it, once per key event. This harness does the same against a running
//! daemon: it spawns `xretype session key` clients back to back, each tagged
//! with its launch number, then reads the session's bridge counters. The
//! daemon checks the tags itself, so the run proves ordering and completeness
//! without the daemon ever exposing what was typed.

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{
    cli::SessionStressArgs,
    daemon::{self, BridgeStats, DaemonRequest, DaemonResponse},
};

/// How long to wait for the daemon to release the last held keys.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Keys the stress run cycles through. Printable keys, repeats, and backspace
/// exercise coalescing; none navigates, commits, or cancels, so the session
/// stays open for the verdict.
const PATTERN: &[&str] = &[
    "a",
    "a",
    "a",
    "b",
    "space",
    "-",
    "c",
    "backspace",
    "backspace",
    "d",
];

/// The lightweight key client installed next to `xretype`.
pub fn key_client(xretype: &Path) -> PathBuf {
    xretype.with_file_name("xretype-key")
}

pub fn describe(stats: &BridgeStats) -> String {
    format!(
        "accepted {}, applied {}, coalesced {}, pending {}, late {}, stale {}, overflow {}, \
         tag violations {}",
        stats.accepted,
        stats.applied,
        stats.coalesced,
        stats.pending,
        stats.late,
        stats.stale,
        stats.overflow,
        stats.tag_violations
    )
}

pub fn run(args: &SessionStressArgs) -> Result<()> {
    if args.keys == 0 || args.max_in_flight == 0 {
        bail!("--keys and --max-in-flight must be positive");
    }
    let baseline = session_stats()?;
    if baseline != BridgeStats::default() {
        bail!("the active session already received bridge keys; open a fresh one");
    }

    let executable = std::env::current_exe().context("could not locate the xretype executable")?;
    let client = key_client(&executable);
    if !args.full_cli && !client.exists() {
        bail!(
            "the key client {} is missing; build all binaries or pass --full-cli",
            client.display()
        );
    }
    let started = Instant::now();
    let mut running: std::collections::VecDeque<Child> = Default::default();
    let mut failed_clients = 0_u64;
    for tag in 1..=args.keys {
        if running.len() >= args.max_in_flight {
            failed_clients += reap(running.pop_front().expect("checked non-empty"));
        }
        let key = PATTERN[(tag as usize - 1) % PATTERN.len()];
        let mut command = if args.full_cli {
            let mut command = Command::new(&executable);
            command.args(["session", "key"]);
            command
        } else {
            Command::new(&client)
        };
        let child = command
            .args(["--tag", &tag.to_string(), key])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("could not launch a key client")?;
        running.push_back(child);
        if args.gap_us > 0 {
            thread::sleep(Duration::from_micros(args.gap_us));
        }
    }
    for child in running {
        failed_clients += reap(child);
    }
    let launch_elapsed = started.elapsed();

    let settle_deadline = Instant::now() + SETTLE_TIMEOUT;
    let stats = loop {
        let stats = session_stats()?;
        if stats.pending == 0 || Instant::now() >= settle_deadline {
            break stats;
        }
        thread::sleep(Duration::from_millis(5));
    };

    println!(
        "launched {} key clients in {:.2} s ({:.0} keys/s)",
        args.keys,
        launch_elapsed.as_secs_f64(),
        args.keys as f64 / launch_elapsed.as_secs_f64().max(f64::EPSILON)
    );
    println!("clients that failed: {failed_clients}");
    println!("daemon: {}", describe(&stats));

    let mut problems = Vec::new();
    if failed_clients > 0 {
        problems.push(format!("{failed_clients} key clients failed (lost keys)"));
    }
    if stats.accepted != args.keys || stats.applied != args.keys {
        problems.push(format!(
            "expected {} keys accepted and applied, saw {} and {}",
            args.keys, stats.accepted, stats.applied
        ));
    }
    for (name, count) in [
        ("late", stats.late),
        ("stale", stats.stale),
        ("overflow", stats.overflow),
        ("tag violations", stats.tag_violations),
        ("still pending", stats.pending),
    ] {
        if count > 0 {
            problems.push(format!("{count} {name}"));
        }
    }
    if problems.is_empty() {
        println!("PASS: no key was lost, duplicated, or reordered");
        Ok(())
    } else {
        bail!("FAIL: {}", problems.join("; "))
    }
}

/// Wait for a client and return 1 when it failed.
fn reap(mut child: Child) -> u64 {
    match child.wait() {
        Ok(status) if status.success() => 0,
        _ => 1,
    }
}

fn session_stats() -> Result<BridgeStats> {
    match daemon::call(DaemonRequest::SessionStatus)? {
        DaemonResponse::Session(Some(session)) => Ok(session.bridge),
        DaemonResponse::Session(None) => {
            bail!("no active session; run `xretype session open` first")
        }
        _ => bail!("xretyped returned an unexpected session response"),
    }
}
