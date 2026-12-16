# xretype

[![Check](https://github.com/dvaldes8128/xretype/actions/workflows/check.yml/badge.svg)](https://github.com/dvaldes8128/xretype/actions/workflows/check.yml)

`xretype` is a Linux/Wayland automation runtime for
[xremap](https://github.com/xremap/xremap). xremap recognizes devices,
shortcuts, and modes; xretype handles the stateful work behind them: serialized
input, protected paste, personal-information lookup, workflows, notifications,
and keyboard-layout overlays.

The package installs three binaries:

- `xretype` is the command-line client and standalone recovery tool.
- `xretyped` is the persistent per-user service used by normal commands.
- `xretype-key` is a tiny client that generated xremap session mappings launch
  once per key event. It is separate so it starts in milliseconds.

## Highlights

- Type text or paste it through libei or ydotool.
- Keep sensitive paste values out of compatible clipboard histories by default,
  then clear xretype's temporary clipboard value after the paste.
- Resolve values from a local JSON file without copying them into xremap's
  configuration.
- Define typed, composable YAML workflows with load-time validation.
- Validate `automations.yml` and `config.toml` in an editor with JSON Schemas
  generated from the loader's own types.
- Generate xremap personal-data menus and symbol layouts from small source
  files.
- Show native, non-focusable GTK4 layer-shell keyboard overlays.
- Keep input sessions and validated workflows warm in a daemon that serializes
  requests.

## Quick start

xretype requires Linux on Wayland, Rust 1.89 or newer, and the native
development libraries used by libei, D-Bus, GTK4, and gtk4-layer-shell. For a
fresh setup:

```bash
cargo install --path . --force

mkdir -p ~/.config/xretype ~/.config/systemd/user
cp -n examples/config.toml ~/.config/xretype/config.toml
cp -n examples/automations.yml ~/.config/xretype/automations.yml
cp -n examples/personal_info.json ~/.config/personal_info.json
chmod 600 ~/.config/personal_info.json
cp -n contrib/systemd/xretyped.service ~/.config/systemd/user/

systemctl --user daemon-reload
systemctl --user enable --now xretyped.service

xretype doctor
xretype daemon status
xretype validate
xretype notify "xretype is ready"
```

`xretype doctor` prints an `ok`, `warn`, or `fail` row for the session,
runtime directory, configuration, workflow file, daemon socket, daemon
reachability, version match, and last reload error, and exits non-zero only
when a check failed.

The copied personal-information values are fictitious; replace them before
creating real shortcuts.

Commands contact `xretyped` by default. Use the global `--standalone` option
when recovering from a daemon problem:

```bash
xretype type "hello world"
printf 'hello from stdin\n' | xretype paste --stdin
xretype info Contact Email
xretype run delayed-paste --param text='hello' --param delay-ms=50
xretype catalog list --kind workflow
xretype explain workflow:delayed-paste

xretype --standalone notify "running without the daemon"
```

If the daemon is unavailable, xretype reports the socket path and suggests
`--standalone`; it never falls back silently.

## Documentation

Read the [hosted documentation](https://dvaldes8128.github.io/xretype/) or
browse the source guides below:

- [Getting started](docs/getting-started.md) — prerequisites, installation, and
  a first end-to-end setup
- [Configuration](docs/configuration.md) — every TOML setting and backend
  choice
- [CLI reference](docs/cli-reference.md) — commands, options, and accepted key
  names
- [Workflows](docs/workflows.md) — the version 1 YAML schema and every action
- [xremap integration](docs/xremap-integration.md) — layouts, personal-data
  menus, templates, generated blocks, and overlays
- [Troubleshooting](docs/troubleshooting.md) — daemon, Wayland, clipboard,
  workflow, and generator diagnostics
- [Development](docs/development.md) — architecture, checks, and contribution
  notes
- [Examples](examples/README.md) — a complete configuration that can be copied
  into a fresh account

## Project workflows

The repository includes a `justfile` as the canonical interface for development,
installation, and deployment tasks. Install
[`just`](https://just.systems/man/en/packages.html), then discover every recipe:

```bash
just --list
```

Common flows are:

```bash
just check          # formatting, tests, lint, docs, examples, and completions
just docs-serve     # local documentation with live reload
just completions zsh # print a shell completion script
just install        # binaries, starter files, and the systemd user service
just deploy-local   # verify, reinstall, restart, and inspect the daemon
just docs-deploy    # validate docs and trigger the Pages workflow for main
```

Installation and deployment recipes change user configuration or service state.
Review their descriptions with `just --list` before running them. See the
[development guide](docs/development.md#just-recipes) for the complete grouping.

## Safety model

Sensitive paste is the default. It asks compatible clipboard managers not to
retain the value and clears the clipboard afterward if the value is still
there. This protects against accidental history retention; it is not a
security boundary against a compromised desktop session or a clipboard manager
that ignores the exclusion request.

Workflow errors and daemon status do not include resolved text or parameter
values. Command-line `--param NAME=VALUE` arguments can still be briefly visible
to local process inspection, so stored secrets should be read with `info`
actions instead.

## Scope

Version 1 intentionally keeps workflows deterministic and sequential. It does
not provide branches, loops, retries, parallel execution, interpolation, or
arbitrary shell commands.

Licensed under the [MIT License](LICENSE).
