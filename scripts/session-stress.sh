#!/usr/bin/env bash
# Release gate for the stock-xremap key bridge.
#
# Stock xremap forwards a key by launching `xretype-key KEY` once per key
# event. This script starts a throwaway daemon in an isolated runtime
# directory, opens a session, and has `xretype session stress` launch key
# clients exactly that way in several shapes: paced typing, a sustained fast
# stream, and one client at a time, plus an informational saturation run. The
# daemon verifies that every key arrived once and in launch order, using
# counters only; typed text is never read or printed, nothing is pasted, and
# your real service, clipboard, and configuration are untouched.
#
# Usage: scripts/session-stress.sh [KEYS]   (default 2000 keys per scenario)
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

keys="${1:-2000}"
bin_dir="$repo_root/target/debug"
xretype="$bin_dir/xretype"
xretyped="$bin_dir/xretyped"

daemon_pid=""
fixture=""

cleanup() {
    if [[ -n "$daemon_pid" ]] && kill -0 "$daemon_pid" 2>/dev/null; then
        kill "$daemon_pid" 2>/dev/null || true
        wait "$daemon_pid" 2>/dev/null || true
    fi
    if [[ -n "$fixture" && -d "$fixture" ]]; then
        rm -rf -- "$fixture"
    fi
}
trap cleanup EXIT

cargo build --quiet --bins

fixture="$(mktemp -d /tmp/xretype-stress-XXXXXX)"
export XDG_CONFIG_HOME="$fixture"
export XDG_RUNTIME_DIR="$fixture/run"
mkdir -p "$fixture/xretype" "$fixture/run"
cp examples/config.toml "$fixture/xretype/config.toml"
cp examples/automations.yml "$fixture/xretype/automations.yml"
cp examples/personal_info.json "$fixture/personal_info.json"

"$xretyped" --config "$fixture/xretype/config.toml" &
daemon_pid=$!
socket="$fixture/run/xretype/xretyped.sock"
for _ in $(seq 1 50); do
    [[ -S "$socket" ]] && break
    sleep 0.1
done
[[ -S "$socket" ]] || { echo "daemon socket did not appear at $socket" >&2; exit 1; }

# Run one scenario and return its verdict. The session is always cancelled
# afterwards so the next scenario starts clean.
scenario() {
    local name="$1"
    shift
    local verdict=0
    printf '\n== %s ==\n' "$name"
    "$xretype" session open --kind palette --timeout-ms 120000 > /dev/null
    "$xretype" session stress "$@" || verdict=1
    id="$("$xretype" daemon status | sed -n 's/^active session: //p')"
    "$xretype" session cancel --id "$id" > /dev/null
    return "$verdict"
}

failed=0

# The gate: realistic typing, key repeat, and a sustained fast stream. Any lost,
# duplicated, or reordered key fails the release.
scenario "typing: $((keys / 2)) keys, 10 ms apart (100 keys/s)" \
    --keys "$((keys / 2))" --gap-us 10000 || failed=1
scenario "fast stream: ${keys} keys, 2 ms apart (500 keys/s)" \
    --keys "$keys" --gap-us 2000 || failed=1
scenario "serial: ${keys} keys, one client at a time" \
    --keys "$keys" --max-in-flight 1 || failed=1

# Capacity, reported but not gated: every client is launched as fast as the
# host can spawn processes, far beyond any keyboard. Keys that cannot be
# ordered are rejected and counted, never applied out of order.
scenario "capacity (informational): ${keys} keys, launched as fast as possible" \
    --keys "$keys" || echo "capacity limit reached; this scenario does not gate the release"

echo
if [[ "$failed" -ne 0 ]]; then
    echo "key bridge gate: FAILED" >&2
    exit 1
fi
echo "key bridge gate: passed"
