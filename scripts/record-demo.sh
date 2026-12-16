#!/usr/bin/env bash
# Record scripts/demo.sh into an asciicast, an animated GIF, and an MP4.
#
# Requires: asciinema (record), agg (asciinema/agg, cast -> gif), and ffmpeg
# (gif -> mp4). Install the first two with:
#   pipx install asciinema
#   cargo install --git https://github.com/asciinema/agg
#
# The recording runs the same safe, self-contained demo used by `just demo`,
# so it never injects input or touches your real service or configuration.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"

out_dir="${OUT_DIR:-$repo_root/demo}"
cols="${COLS:-110}"
rows="${ROWS:-34}"
pace="${DEMO_PACE:-1}"
mkdir -p "$out_dir"
cast="$out_dir/xretype-demo.cast"
gif="$out_dir/xretype-demo.gif"
mp4="$out_dir/xretype-demo.mp4"

for tool in asciinema agg ffmpeg; do
    command -v "$tool" >/dev/null || {
        echo "missing required tool: $tool" >&2
        exit 1
    }
done

echo ">> pre-building binaries so the recording is not dominated by compilation"
cargo build --quiet --bins

echo ">> recording $cast (${cols}x${rows})"
rm -f "$cast"
TERM=xterm-256color asciinema rec --overwrite -q \
    --cols "$cols" --rows "$rows" \
    --command "DEMO_PACE=$pace bash scripts/demo.sh" \
    "$cast" </dev/null

echo ">> rendering $gif"
agg --idle-time-limit 2 "$cast" "$gif"

echo ">> encoding $mp4"
ffmpeg -y -loglevel error -i "$gif" \
    -movflags +faststart -pix_fmt yuv420p \
    -vf "scale=trunc(iw/2)*2:trunc(ih/2)*2" \
    "$mp4"

echo ">> done:"
ls -lh "$cast" "$gif" "$mp4"
