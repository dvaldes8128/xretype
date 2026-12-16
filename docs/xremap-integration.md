# xremap integration

xretype turns small layout and personal-information sources into marked blocks
inside xremap's `config.yml`. It only replaces those blocks; configuration
outside the markers is preserved.

Generated actions use xremap's `launch` feature, so xremap must run with
`--allow-launch=true`.

## Source tree

The default root is `~/.config/xremap`:

```text
~/.config/xremap/
├── config.yml
├── layouts/
│   └── logic.yml
└── templates/
    ├── xremap_layouts_block.tmpl
    └── xremap_personal_info_block.tmpl
```

A complete source tree is available under `examples/xremap/`.

Configure a different root or embedded executable path in `config.toml`:

```toml
[xremap]
root = "/home/you/.config/xremap"
executable = "/home/you/.cargo/bin/xretype"
```

## Generated-block markers

`config.yml` must contain the exact marker pairs inside its top-level `keymap`
sequence:

```yaml
keymap:
  # BEGIN GENERATED PERSONAL_INFO (run: xretype xremap generate --only personal-info)
  # generated content appears here
  # END GENERATED PERSONAL_INFO

  # BEGIN GENERATED LAYOUTS (run: xretype xremap generate --only layouts)
  # generated content appears here
  # END GENERATED LAYOUTS
```

Legacy begin markers naming the former Python generator scripts are accepted
and replaced with the native markers on the next generation. End markers are
`# END GENERATED PERSONAL_INFO` and `# END GENERATED LAYOUTS`.

## Templates

The layout template must contain these literal placeholders:

```text
${trigger_block}
${menu_block}
${layers_block}
```

The personal-information template must contain:

```text
${trigger_block}
${layer0_block}
${layers_block}
```

The minimal templates in `examples/xremap/templates/` place a blank line between
sections. Placeholders are replaced textually, so surrounding comments or
additional static keymaps are allowed. Generated blocks already use the
indentation required for items under `keymap:`.

## Symbol layouts

Each `.yml` or `.yaml` file in `layouts/` defines one menu-selectable mode and
one overlay. Its filename is the layout ID used by overlay commands.

```yaml
name: Logic
selector: L
mode: logic_layer
prefix: Space
columns: 3

entries:
  - { key: a, symbol: "∧" }
  - { key: o, symbol: "∨" }
  - { key: Space-a, symbol: "∀" }
  - { key: Space-e, symbol: "∃" }
```

Fields behave as follows:

- `name` is the displayed layout name and must not be empty.
- `selector` is the single key chosen from the shared layouts menu. Selectors
  must be unique across files.
- `mode` is optional. Its default is a lowercase, underscore-separated slug of
  the name followed by `_layer`. It must be unique and cannot be `layouts`.
- `prefix` is optional and defaults to `Space`. It must be one non-combination
  key and cannot contain `-`.
- `columns` is optional, defaults to `3`, and must be positive. It is retained
  as layout metadata; the current native overlay is arranged as an ANSI
  keyboard.
- `entries` is a non-empty sequence of unique xremap key names and output
  strings. `label` is accepted as optional metadata.

An ordinary entry such as `a` applies in the base layer. An entry whose key is
`PREFIX-target`, such as `Space-a`, applies after the prefix is armed. The same
target may have both base and prefixed output. `Space-Space` is reserved: the
generated prefix layer uses it to return to the base layer and insert a literal
space. A prefixed entry also becomes the shifted symbol for its target, so
`Space-a` can be selected directly with `Shift-a` while `Space-a` remains as a
compatible alias.

Write the two characters `\\n` in a symbol to request an injected newline. The
generator converts that escape for the launch argument, and the overlay renders
it as `↵`.

The generator also emits:

- Esc mappings that leave the layout and hide its overlay
- exact modifier matching, so unrelated modified combinations pass through
- direct `Shift-target` access to prefixed symbols
- left-Alt transparency for occupied keys: `Alt_L-a` emits `a`, and
  `Alt_L-Shift-a` emits `Shift-a`, whether or not a shifted symbol exists;
  right Alt/AltGr remains untouched
- overlay transitions between base and prefix views
- a paste action that returns the overlay to base after a prefixed symbol

Inspect layouts before generation:

```bash
xretype xremap layouts
```

This validates every file plus cross-file selector and mode uniqueness.

## Personal-information menus

The generator reads the same JSON document as `xretype info`. Objects become
nested modes and string leaves become paste actions. Values themselves are
never copied into `config.yml`; generated actions contain only JSON paths and
resolve the current value at execution time.

```json
{
  "Contact": {
    "Email": "person@example.com",
    "Phone": "+1 555 0100"
  },
  "Work": {
    "Company": "Example Company",
    "Address": {
      "Street": "100 Example Avenue",
      "City": "Example City"
    }
  }
}
```

Generated menu keys follow a deliberately explicit naming convention:

1. The key is the first ASCII digit in a name, if present.
2. Otherwise it is the first ASCII uppercase letter.
3. A name with neither cannot produce a generated selector.
4. Keys must be unique among siblings. Top-level category keys must also be
   unique.

For example, `Email` maps to `E`, `Phone` maps to `P`, and `2FA code` maps to
`2`. Names such as `email` fail because they have no uppercase letter or digit.
Siblings `Full name` and `Family name` conflict because both map to `F`.

Only top-level objects become categories, and only string leaves generate paste
actions. Non-empty nested objects become submenus; other nested JSON types do
not produce mappings. Avoid empty top-level category objects because they can
create a selector with no corresponding actions. Direct `xretype info` commands
can still resolve number and boolean scalar values.

Generated personal-data navigation begins with the F23 double-tap trigger.
Generated layout navigation begins with the F22 double-tap trigger. Those
triggers enter their respective selection modes and display notifications with
available choices.

Protect the source JSON with mode `0600`. Generated actions paste sensitively by
default, but the [safety model](index.md#safety-and-scope) still applies.

## Generate, inspect, and check

Preview the complete prospective configuration without writing:

```bash
xretype xremap generate --dry-run
```

Generate both blocks:

```bash
xretype xremap generate
```

Generate one block:

```bash
xretype xremap generate --only layouts
xretype xremap generate --only personal-info
```

Check for stale generated output in a verification script:

```bash
xretype xremap generate --check
```

Normal generation reads and validates every required source before replacing
`config.yml` atomically. If content changes, the immediately previous file is
written to `config.yml.bak` first. An unchanged run does not rewrite either
file.

`--root DIR` overrides the configured xremap root for `layouts` and `generate`.

## Install the complete example

On a new setup with no existing xremap configuration:

```bash
mkdir -p ~/.config/xremap/layouts ~/.config/xremap/templates
cp examples/xremap/config.yml ~/.config/xremap/config.yml
cp examples/xremap/layouts/logic.yml ~/.config/xremap/layouts/
cp examples/xremap/templates/*.tmpl ~/.config/xremap/templates/
xretype xremap generate
```

Do not replace an existing `config.yml`; instead add the two marker pairs to its
`keymap` sequence and copy only the source files you want.

The companion `contrib/systemd/xremap.service` is an example, not a portable
drop-in. Adjust its xremap executable and `--device` selector for the host before
enabling it.

## Session mode (key bridge)

This feature is experimental. It lets stock xremap drive the daemon's single
interactive session, which the palette and snippets of later releases build on:
while a session is open, xremap captures the keyboard and forwards each key to
the daemon, which buffers the text until you commit it as one protected paste.

Opt in by adding a marker pair inside `keymap`, then generate it:

```yaml
keymap:
  # BEGIN GENERATED SESSION (run: xretype xremap generate --only session)
  # END GENERATED SESSION
```

```bash
xretype xremap generate --only session
```

Plain `xretype xremap generate` fills the block only where the markers exist.
The generated mappings are:

- `F21` sets xremap to the `xretype_session` mode and runs
  `xretype session open --kind palette`.
- In that mode every printable key of a US keyboard, with and without Shift,
  plus Space, Enter, Backspace, Tab, and Shift-Tab, launches
  `xretype-key KEY`. Other key combinations pass through unchanged
  (`exact_match`), and a US layout is assumed because xremap names physical
  keys.
- `Esc` cancels and `Ctrl-Enter` commits. Both set the mode back to `default`
  *before* launching their command, so the keyboard returns to normal even when
  xretyped is stopped. A key typed while no session is open is rejected by the
  client and dropped; it never reaches the application.

Mappings launch `xretype-key`, installed beside `xretype`, rather than the full
CLI. xremap starts one process per key event, and the full CLI loads the
graphical libraries on every start (measured here: roughly 50 to 80 ms per
launch against about 5 ms for `xretype-key`). In a saturating burst of 1,000
keys, the full CLI had more than 80% of its keys rejected as late, because its
clients took longer to start than the daemon's ordering window; `xretype-key`
passes the same burst at 2,000 keys. Generation warns when `xretype-key` is
missing next to the configured executable.

### How ordering works

Each launched process reports its process ID and a monotonic timestamp. The
daemon orders keys by process ID, which is launch order, holds each for 30 ms
so earlier launches can catch up, and rejects any key it can no longer place
instead of applying it out of order. See the
[daemon protocol](daemon-protocol.md#xremap-key-bridge) for the details.

### The release gate

Two checks decide whether this transport is reliable enough to ship:

- `just session-stress` runs in CI. It launches `xretype-key` clients the way
  xremap does against a throwaway daemon, at 100 keys/s, at 500 keys/s, and one
  client at a time, and fails unless the daemon's counters show every key once
  and in order. A saturation run, as fast as the host can spawn processes, is
  reported but does not gate.
- `scripts/xremap-bridge-check.py` removes the simulation. It runs the real
  `xremap` against a virtual keyboard that only ever emits F13 to F24, with a
  separate throwaway daemon, and checks the same counters. It needs access to
  `/dev/uinput`, so it runs by hand (`just xremap-bridge-check`), not in CI.

Results with xremap 0.15.20 on the development machine, 1,200 keys per spacing
(100 bursts of 12 keys):

| Keys apart | Result                                              |
| ---------- | --------------------------------------------------- |
| 10 ms      | no key lost, duplicated, or reordered               |
| 5 ms       | no key lost, duplicated, or reordered               |
| 2 ms       | clean in this run                                   |
| 1 ms       | none lost; about 1% of keys swapped with a neighbor |
| 0 ms       | none lost; about half of the keys out of order      |

The limit comes from xremap, not from the daemon. In these runs the clients
were not xremap's direct children, and their process IDs only approximate the
order of the events when those arrive within a millisecond or so of each other;
no later stage can recover what the process IDs and timestamps no longer
record. (Ordering by process ID is still the better signal: in a side experiment
with the same setup, ordering by the clients' own timestamps produced more
swaps at every spacing under 5 ms.) Human typing and key repeat are an order
of magnitude slower than the gated 5 ms. Programmatic input that arrives
faster, such as macros, voice typing, or another tool injecting keys, can be
reordered when it passes through the session mode. If that matters, the
roadmap's fallback is a pinned companion xremap runner with in-process
forwarding.

### Repeats and release events

xremap launches the mapping again for every key-repeat event, so holding a key
produces one launch per repeat, which the daemon coalesces into one input. It
does **not** launch on key release: in the probe, one press, five repeats, and
one release launched six clients, not seven. Stock xremap therefore cannot
forward release events through `launch`, so a hold-to-talk interaction (which
needs the release) is not available on this transport, while toggle-style
dictation, which needs only presses, is.

