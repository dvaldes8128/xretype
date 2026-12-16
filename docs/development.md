# Development

## Just recipes

The root `justfile` is the canonical interface for recurring development,
installation, and deployment commands. Install
[`just`](https://just.systems/man/en/packages.html) (or run `cargo install just`),
then list the current recipes and descriptions:

```bash
just --list
```

The recipes are grouped by intent:

- Development: `build`, `build-release`, `format`, `format-check`, `test`,
  `lint`, `run`, and the aggregate `check`.
- Documentation and generated CLI support: `docs-build`, `docs-test`,
  `docs-check`, `docs-serve`, `docs-deploy`, `completions`, and
  `completions-check`.
- Example and configuration verification: `examples-check`,
  `automations-check`, `xremap-preview`, `xremap-check`, and `schema`.
- Key bridge release gate: `session-stress` (synthetic, runs in CI) and
  `xremap-bridge-check` (real xremap, run by hand; see
  [xremap integration](xremap-integration.md#session-mode-key-bridge)).
- Explicit state changes: `schema-generate`, `xremap-generate`,
  `install-binaries`, `install-examples`, `install-service`, `install`, and
  `deploy-local`.
- Installed service operations: `service-restart`, `service-status`, and
  `service-logs`.

Run the full pre-merge suite with:

```bash
just check
```

Run the working-tree CLI by placing its arguments after `--`:

```bash
just run -- --help
just run -- xremap generate --dry-run
just completions fish
```

`docs-deploy` validates the book and uses an authenticated GitHub CLI (`gh`) to
dispatch the committed `main` branch's GitHub Pages workflow; it does not
publish uncommitted files.
Recipes that install files, restart services, regenerate xremap configuration,
or dispatch a workflow are intentionally named as state-changing operations.

## Versioning and releases

xretype follows [Semantic Versioning](https://semver.org/). While the project
is on `0.y.z`, increment the minor version for an incompatible public CLI,
configuration, workflow-schema, or IPC change, and increment the patch version
for backward-compatible fixes. Backward-compatible features may ship in a
minor release. After `1.0.0`, incompatible public changes require a major
version increment.

The workflow document version and daemon IPC protocol version are explicit
compatibility boundaries, separate from the package version. A release may
continue accepting an older workflow version, but must reject an incompatible
IPC peer explicitly. Document migrations and compatibility changes in both
`CHANGELOG.md` and the release notes.

Release preparation is intentionally manual until the packaging milestone:

1. Move the relevant entries from `Unreleased` in `CHANGELOG.md` into a dated
   version section and update `Cargo.toml`.
2. Run `just check` and verify completions for every supported shell with
   `xretype completions SHELL`.
3. Draft the announcement from `.github/RELEASE_TEMPLATE.md`, including any
   configuration, workflow-schema, or IPC compatibility notes.
4. Tag the verified commit as `vMAJOR.MINOR.PATCH`. Never move a published
   version tag.

Every release note should distinguish user-visible changes from internal
work, name any required migration, and report the exact validation performed.

## Repository layout

The crate builds a shared library plus three binaries:

```text
src/
├── main.rs                 xretype CLI entry point
├── bin/xretyped.rs         daemon entry point and Wayland startup recovery
├── bin/xretype-key.rs      lightweight key client launched by xremap
├── cli.rs                  clap command definitions
├── config.rs               strict TOML configuration
├── actions/                primitive action model and executor
├── automation/             workflow parser, validator, binder, and runner
├── clipboard/              temporary sensitive/public clipboard offers
├── daemon/                 Unix-socket protocol, queue, watcher, and status
├── input/                  libei/Enigo and ydotool backends
├── sources/                literal, stdin, and JSON value resolution
├── visual/                 notifications and GTK layer-shell overlays
└── xremap/                 layout model and marked-block generator
```

`src/schema.rs` derives the JSON Schemas for both hand-edited configuration
files from those same types and renders them into the committed `schemas/`
directory. `just check` fails when a type change is not followed by
`just schema-generate`.

The daemon uses one worker queue for actions and workflows. That serialization
prevents concurrent input sequences and clipboard offers from interleaving.
Socket connections are handled independently, while the worker owns the warm
input runtime and current workflow registry.

## Local checks

Run the standard checks from the repository root:

```bash
cargo fmt --all --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
```

The documentation recipes use mdBook 0.5.4:

```bash
just docs-build
just docs-serve
```

The generated `book/` directory is ignored by Git. GitHub Actions runs the same
build for documentation pull requests and publishes successful `main` builds
to GitHub Pages.

### Continuous integration

`.github/workflows/check.yml` runs on every push and pull request:

- The `check` job installs the GTK4, gtk4-layer-shell, and graphene development
  libraries, then runs the full `just check` suite on stable Rust.
- The `msrv` job compiles all targets on Rust 1.89, the minimum supported
  version declared by `rust-version` in `Cargo.toml`.

Both jobs pin the `ubuntu-26.04` runner because `libgtk4-layer-shell-dev` is
not packaged for Ubuntu 24.04. Documentation builds stay in
`.github/workflows/docs.yml`, which also publishes to GitHub Pages.

Exercise parser help after changing CLI definitions:

```bash
cargo run -- --help
cargo run -- paste --help
cargo run -- xremap generate --help
```

Validate the checked-in workflow example without depending on the user's
configuration:

```bash
example_root="$(mktemp -d)"
mkdir -p "$example_root/xretype"
cp examples/config.toml "$example_root/xretype/config.toml"
cp examples/automations.yml "$example_root/xretype/automations.yml"
XDG_CONFIG_HOME="$example_root" cargo run -- validate
```

Copy `examples/personal_info.json` and `examples/xremap/` to the corresponding
paths below the same temporary root to exercise layout loading and generation.

## Testing principles

Most logic is deliberately separated from desktop side effects:

- key parsing and ydotool event generation are pure functions;
- workflow parsing and static validation do not initialize input;
- marked-block replacement and layout rendering can be tested as strings;
- clipboard timing helpers can be tested with supplied readers;
- daemon watcher filters and runtime-directory permissions are unit-tested.

Desktop smoke tests should use dummy text, a disposable target, and an explicit
backend. Do not place secrets in test commands, fixtures, logs, or process
arguments.

## Generator compatibility

Generator changes should preserve text outside marked blocks and continue to
accept the two legacy Python begin markers. A normal write must remain atomic,
preserve the destination mode, and save the immediately previous configuration
as `config.yml.bak`.

When changing layout generation, verify base mappings, prefix mappings, literal
prefix insertion, modifier passthrough, Esc cleanup, overlay transitions, and
newline conversion. When changing personal-info generation, verify that output
contains only paths and never resolved values.

## IPC compatibility

The client and daemon exchange one newline-terminated JSON envelope over a
user-only Unix socket. Requests are limited to 1 MiB and include a protocol
version. An incompatible protocol must fail explicitly rather than being
interpreted as an older request.

Avoid adding sensitive values to status, debug formatting, or error context.
The request protocol necessarily carries action payloads locally, but normal
status and reload errors must remain metadata-only.

## Documentation updates

Behavior changes should update all three relevant surfaces:

1. clap help or schema validation in code;
2. the focused page under `docs/`;
3. a checked-in example when the file format changes.

Keep the README as an entry point rather than duplicating the full references.
All example personal information must be visibly fictitious.
