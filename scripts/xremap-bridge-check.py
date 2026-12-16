#!/usr/bin/env python3
"""Check the key bridge against real, stock xremap.

`just session-stress` launches key clients the way xremap does. This script
removes that assumption: it runs the real `xremap` binary and feeds it key
events, so what is measured is xremap's own launch behavior.

It needs access to /dev/uinput and to /dev/input/event* (the `input` group on
most systems), and an `xremap` binary built with launch support. It does not
run in CI.

Safety: the virtual keyboard it creates only ever emits F13-F24, keys that no
desktop binds by default, and xremap grabs it before the first event is
written, so nothing reaches your session. xremap is limited to that one device
(`--device`), so your real keyboard is never grabbed. A throwaway xretyped runs
in a temporary runtime directory, nothing is pasted, and no typed text is ever
read; the daemon's counters are the only evidence.

Usage: scripts/xremap-bridge-check.py [--sessions N] [--gaps MS ...] [--gate-gap-ms MS]
"""

import argparse
import fcntl
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
BIN = REPO / "target" / "debug"

EV_SYN, EV_KEY = 0, 1
F13 = 183  # KEY_F13 .. KEY_F24 are 183 .. 194
KEYS = list(range(F13, F13 + 12))
# xremap only treats a device as a keyboard when it advertises ordinary keys.
# They are declared but never emitted; only F13-F24 are ever written.
KEYBOARD_CAPABILITIES = [1, 28, 30, 44, 57]  # ESC, ENTER, A, Z, SPACE
DEVICE_NAME = "xretype-bridge-check"
OUTPUT_NAME = "xretype-bridge-check-out"

UI_SET_EVBIT = 0x40045564
UI_SET_KEYBIT = 0x40045565
UI_DEV_SETUP = 0x405C5503
UI_DEV_CREATE = 0x5501
UI_DEV_DESTROY = 0x5502


def create_keyboard():
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
    fcntl.ioctl(fd, UI_SET_EVBIT, EV_KEY)
    fcntl.ioctl(fd, UI_SET_EVBIT, EV_SYN)
    for code in KEYS + KEYBOARD_CAPABILITIES:
        fcntl.ioctl(fd, UI_SET_KEYBIT, code)
    name = DEVICE_NAME.encode().ljust(80, b"\0")
    setup = struct.pack("HHHH80sI", 0x03, 0x1234, 0x9999, 1, name, 0)
    fcntl.ioctl(fd, UI_DEV_SETUP, setup)
    fcntl.ioctl(fd, UI_DEV_CREATE)
    return fd


def emit(fd, code, value):
    now = time.time()
    seconds, micros = int(now), int((now % 1) * 1_000_000)
    os.write(fd, struct.pack("llHHi", seconds, micros, EV_KEY, code, value))
    os.write(fd, struct.pack("llHHi", seconds, micros, EV_SYN, 0, 0))


def find_event_node(name, timeout=5.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        text = Path("/proc/bus/input/devices").read_text()
        for block in text.split("\n\n"):
            if f'Name="{name}"' in block:
                match = re.search(r"event(\d+)", block)
                node = f"/dev/input/event{match.group(1)}" if match else None
                # udev hands the node to the `input` group a moment after it
                # appears; xremap skips nodes it cannot open yet.
                if node and os.access(node, os.R_OK | os.W_OK):
                    return node
        time.sleep(0.05)
    raise SystemExit(f"input device {name!r} did not appear")


def run(*arguments, **options):
    return subprocess.run(
        [str(BIN / arguments[0]), *arguments[1:]],
        check=True,
        capture_output=True,
        text=True,
        **options,
    ).stdout


def bridge_stats():
    """Parse the `key bridge: accepted N, applied N, ...` status line."""
    status = run("xretype", "session", "status")
    match = re.search(r"key bridge: (.*)", status)
    if not match:
        return {}
    stats = {}
    for item in match.group(1).split(", "):
        name, _, value = item.rpartition(" ")
        stats[name] = int(value)
    return stats


def settle():
    # The daemon holds keys for its reorder window, then applies them.
    deadline = time.time() + 3.0
    while time.time() < deadline:
        if bridge_stats().get("pending", 0) == 0:
            return
        time.sleep(0.02)


def open_session():
    run("xretype", "session", "open", "--kind", "palette", "--timeout-ms", "120000")


def cancel_session():
    status = run("xretype", "daemon", "status")
    session = re.search(r"active session: (\S+)", status).group(1)
    run("xretype", "session", "cancel", "--id", session)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--sessions", type=int, default=100,
                        help="12-key bursts per spacing")
    parser.add_argument("--gaps", type=float, nargs="+", default=[10, 5, 2, 1, 0],
                        help="milliseconds between keys, one run per value")
    parser.add_argument("--gate-gap-ms", type=float, default=5,
                        help="spacings at or above this must be clean; faster ones are reported")
    arguments = parser.parse_args()

    if shutil.which("xremap") is None:
        raise SystemExit("xremap is not installed")
    subprocess.run(["cargo", "build", "--quiet", "--bins"], cwd=REPO, check=True)

    fixture = Path(tempfile.mkdtemp(prefix="xretype-bridge-"))
    (fixture / "xretype").mkdir()
    (fixture / "run").mkdir()
    for name in ("config.toml", "automations.yml"):
        shutil.copy(REPO / "examples" / name, fixture / "xretype" / name)
    shutil.copy(REPO / "examples" / "personal_info.json", fixture / "personal_info.json")
    env = {**os.environ, "XDG_CONFIG_HOME": str(fixture), "XDG_RUNTIME_DIR": str(fixture / "run")}
    os.environ.update(env)

    daemon = xremap = None
    uinput = None
    try:
        daemon = subprocess.Popen(
            [str(BIN / "xretyped"), "--config", str(fixture / "xretype" / "config.toml")]
        )
        socket = fixture / "run" / "xretype" / "xretyped.sock"
        for _ in range(100):
            if socket.exists():
                break
            time.sleep(0.05)
        else:
            raise SystemExit("daemon socket did not appear")

        # Each key launches the lightweight client with a fixed tag 1..12, so a
        # session of exactly one 12-key burst must show tags 1..12 in order.
        lines = ["keymap:", "  - name: bridge check", "    remap:"]
        for index, code in enumerate(KEYS):
            lines.append(f"      F{13 + index}:")
            lines.append(
                f'        - launch: ["{BIN / "xretype-key"}", "--tag", "{index + 1}", "x"]'
            )
        config = fixture / "xremap.yml"
        config.write_text("\n".join(lines) + "\n")
        subprocess.run(["xremap", "--validate-config", str(config)], check=True)

        uinput = create_keyboard()
        node = find_event_node(DEVICE_NAME)
        xremap = subprocess.Popen(
            [
                "xremap",
                "--device", node,
                "--allow-launch=true",
                "--desktop", "none",
                "--output-device-name", OUTPUT_NAME,
                str(config),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        # Never write an event until xremap has grabbed the device: its output
        # device appearing proves it started and is reading ours.
        find_event_node(OUTPUT_NAME)
        time.sleep(0.5)

        problems = []
        for gap_ms in arguments.gaps:
            totals = {"accepted": 0, "applied": 0, "late": 0, "stale": 0,
                      "overflow": 0, "tag violations": 0}
            started = time.time()
            for _ in range(arguments.sessions):
                open_session()
                for code in KEYS:
                    emit(uinput, code, 1)
                    emit(uinput, code, 0)
                    if gap_ms:
                        time.sleep(gap_ms / 1000.0)
                settle()
                stats = bridge_stats()
                for key in totals:
                    totals[key] += stats.get(key, 0)
                cancel_session()
            expected = arguments.sessions * len(KEYS)
            clean = (
                totals["accepted"] == expected
                and totals["applied"] == expected
                and not any(totals[key] for key in ("late", "stale", "overflow", "tag violations"))
            )
            gated = gap_ms >= arguments.gate_gap_ms
            verdict = "ok" if clean else ("FAIL" if gated else "limit reached")
            print(
                f"{gap_ms:>5} ms apart: {expected} keys in {time.time() - started:.0f} s, "
                + ", ".join(f"{k} {v}" for k, v in totals.items())
                + f" -> {verdict}"
                + ("" if gated else " (informational)")
            )
            if gated and not clean:
                problems.append(f"{gap_ms} ms spacing")

        # Probe: does xremap launch on key repeat and on key release?
        open_session()
        emit(uinput, KEYS[0], 1)
        for _ in range(5):
            emit(uinput, KEYS[0], 2)
        emit(uinput, KEYS[0], 0)
        time.sleep(0.3)
        settle()
        probe = bridge_stats().get("accepted", 0)
        cancel_session()
        print(f"probe: 1 press + 5 repeats + 1 release launched {probe} client(s)")

        if problems:
            print("FAIL:", "; ".join(problems))
            return 1
        print("PASS: real xremap delivered every gated key once and in order")
        return 0
    finally:
        if xremap:
            xremap.terminate()
            xremap.wait(timeout=5)
        if uinput is not None:
            fcntl.ioctl(uinput, UI_DEV_DESTROY)
            os.close(uinput)
        if daemon:
            daemon.terminate()
            daemon.wait(timeout=5)
        shutil.rmtree(fixture, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
