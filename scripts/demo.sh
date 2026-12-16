#!/usr/bin/env bash
# Safe, self-contained xretype feature demo.
#
# It builds the working-tree binaries, assembles an isolated configuration
# fixture, and walks through the capabilities that have no side effects:
# validation, the redacted catalog and explanations, xremap generation,
# environment diagnostics, and the daemon IPC (catalog over the socket,
# structured status with protocol version 2 and asynchronous jobs).
#
# It never injects input and never touches your real service, clipboard, or
# configuration: the client and a throwaway daemon run against temporary
# XDG_CONFIG_HOME and XDG_RUNTIME_DIR directories. Input-producing workflows
# are printed as suggested live steps at the end rather than executed.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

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

# Optional pacing for screen recordings. Set DEMO_PACE to a number of seconds
# to pause after each banner and command; it defaults to no pause so `just
# demo` stays fast.
pace() {
    local seconds="${DEMO_PACE:-0}"
    if [[ "$seconds" != "0" ]]; then
        sleep "$seconds"
    fi
}

banner() {
    printf '\n\033[1;36m== %s ==\033[0m\n' "$*"
    pace
}

step() {
    printf '\033[1;32m$ %s\033[0m\n' "$*"
    "$@"
    pace
}

banner "Building the working-tree binaries"
cargo build --quiet --bins
echo "built $xretype and $xretyped"

# Assemble an isolated configuration fixture that mirrors examples/.
fixture="$(mktemp -d /tmp/xretype-demo-XXXXXX)"
export XDG_CONFIG_HOME="$fixture"
export XDG_RUNTIME_DIR="$fixture/run"
mkdir -p "$fixture/xretype" "$fixture/xremap/layouts" "$fixture/xremap/templates" "$fixture/run"
cp examples/config.toml "$fixture/xretype/config.toml"
cp examples/automations.yml "$fixture/xretype/automations.yml"
cp examples/personal_info.json "$fixture/personal_info.json"
cp examples/xremap/config.yml "$fixture/xremap/config.yml"
cp examples/xremap/layouts/logic.yml "$fixture/xremap/layouts/logic.yml"
cp examples/xremap/templates/xremap_layouts_block.tmpl "$fixture/xremap/templates/"
cp examples/xremap/templates/xremap_personal_info_block.tmpl "$fixture/xremap/templates/"

banner "Version and workflow validation"
step "$xretype" --version
step "$xretype" validate

banner "Metadata catalog (no personal values) — served locally, daemon not running yet"
step "$xretype" catalog list

banner "Redacted workflow explanation"
step "$xretype" explain workflow:delayed-paste

banner "xremap layouts and a non-destructive generation preview"
step "$xretype" xremap layouts
step "$xretype" xremap generate --dry-run

banner "Diagnostics before the daemon starts"
"$xretype" doctor || true

banner "Starting a throwaway daemon against the fixture"
"$xretyped" --config "$fixture/xretype/config.toml" &
daemon_pid=$!
socket="$fixture/run/xretype/xretyped.sock"
for _ in $(seq 1 50); do
    [[ -S "$socket" ]] && break
    sleep 0.1
done
if [[ ! -S "$socket" ]]; then
    echo "daemon socket did not appear at $socket" >&2
    exit 1
fi
echo "daemon ready (pid $daemon_pid)"

banner "Structured status over IPC (versioned protocol, async jobs)"
step "$xretype" daemon status

banner "Catalog queries now answered by the live daemon over the socket"
step "$xretype" catalog describe 'info:/Contact/Email'
step "$xretype" explain workflow:paste-contact-email --json

banner "Confirming the catalog never leaks personal values"
leak="$("$xretype" catalog list --json; "$xretype" catalog describe 'info:/Contact/Email' --json)"
if grep -Eq 'person@example|555 0100|Example Company|100 Example Avenue' <<<"$leak"; then
    echo "FAIL: a personal-information value appeared in catalog output" >&2
    exit 1
fi
echo "ok: no personal values in catalog or describe output"

banner "Diagnostics with the daemon responding"
"$xretype" doctor || true

banner "Suggested live steps (run manually against a focused scratch editor)"
cat <<'LIVE'
These inject real input or notifications, so they are not run automatically:

  xretype run announce --param message='hello from a workflow'
  xretype run delayed-paste --param text='sensitive by default'
  xretype run delayed-paste --param text='public value' --param public=true
  xretype run paste-contact-email
  xretype run show-logic-overlay
LIVE

banner "Demo complete — the throwaway daemon and fixture are being removed"
