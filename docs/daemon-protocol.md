# Daemon protocol

The client and `xretyped` exchange one JSON request and one JSON response per
connection over a private per-user Unix socket. Every message is wrapped in an
envelope carrying a protocol version:

```json
{ "version": 4, "request": { "Status": null } }
```

A response echoes the version and carries either a result or an error string:

```json
{ "version": 4, "result": { "Ok": { "Done": null } } }
```

Both sides reject a mismatched protocol version explicitly instead of guessing.
The server checks the version before it interprets the request body, so a
mismatch is reported even when the body carries a request type the running
build does not recognize. Upgrading the client therefore requires restarting
the user service.

## Request classes

Requests fall into two classes, and the daemon routes them differently.

**Serialized input requests** change input or configuration state and run on a
single worker in strict arrival order, so typing, pasting, and workflow
execution never interleave or reorder:

- `Execute` — one primitive action.
- `Run` — a named workflow with parameters.
- `Reload` — re-read the configured workflow file.
- `SessionOpen`, `SessionInput`, `SessionNavigate`, `SessionCommit` — the
  interactive session, described below.

**Asynchronous single-shot requests** are read-only or control operations.
They are answered on the connection's own thread and never enter the worker
queue, so they stay responsive while a long action runs:

- `Status` — structured runtime state.
- `Catalog` — a `list`, `describe`, or `explain` query against the live
  metadata catalog. Results never include personal-information values.
- `Cancel` — request cancellation of an in-flight asynchronous job by id.
- `SessionCancel` — discard the interactive session and its buffered text.
  It bypasses the worker queue so Escape is never delayed behind queued input.
- `SessionStatus` — the active session's redacted summary.
- `SessionKey` — one key from the xremap bridge, described below. It is
  acknowledged as soon as it is queued for ordering; the daemon applies it a
  few milliseconds later.

## Asynchronous single-shot action policy

Long operations such as capture, OCR, transcription, and model calls land in
later releases. They must never delay queued input, so the daemon runs them
under one policy, established here and exercised today by catalog queries:

- They run off the serialized worker, so queued type and paste actions are
  never blocked behind them.
- Each registers a job with a kind, a start time, and a deadline. `Status`
  reports every live job as a redacted summary (`id`, `kind`, `age_ms`) and
  never includes a job's inputs or results.
- A job is cancellable by id through `Cancel`, which returns whether a live
  job matched.
- A cancelled or timed-out job discards its result rather than delivering a
  stale value.
- Only one interactive palette or snippet session may be active at a time;
  ordinary queued workflows remain serialized.

## Interactive session

The daemon owns at most one session. It buffers text in per-field buffers
until the session is committed or cancelled, and the buffered text is
sensitive: it never appears in a summary, `Status`, an error, or a log.

- `SessionOpen { kind, fields, timeout_ms }` returns `SessionOpened { id }`, or
  an error while another session is active. `kind` is `snippet` or `palette`.
  The idle lifetime defaults to 60 seconds and is capped at 600.
- `SessionInput { id, seq, input }` appends text or removes trailing
  characters (`Backspace { count }`; a repeated key is coalesced into one
  event carrying its count). `seq` starts at 1 and must be exactly one past the
  last accepted input. A skipped, repeated, or reordered number is rejected
  without changing the buffer or consuming the number, which makes loss and
  reordering detectable by the sender.
- `SessionNavigate { id, direction }` moves to the next or previous field,
  wrapping at the ends.
- `SessionCommit { id }` closes the session and performs one protected
  (sensitive) paste of the fields concatenated in order. The session closes
  before the paste, so its text is gone even if the paste fails.
- `SessionCancel { id }` discards the session. A stale or unknown id answers
  `Cancelled(false)` rather than an error, so an Escape handler is always safe.

Every call except cancel checks the id against the live session, so a client
holding the id of a finished session can never write into a newer one. Errors
never reveal the live session's id. A session left idle past its deadline is
discarded by a one-second timer, not only on the next request.

## xremap key bridge

Stock xremap forwards a key by launching a command, once per key event, and
that command cannot carry a session ID or sequence number because the
configuration is static. `SessionKey { pid, stamp_ns, tag, key }` therefore
targets whichever session is live and leaves ordering to the daemon:

- `key` is one printable character or `Backspace`, `Next`, `Previous`,
  `Commit`, or `Cancel`.
- `pid` is the client's process ID. xremap starts clients one after another
  and the kernel assigns process IDs in `fork` order, so the ID order is the
  launch order. Process IDs wrap, which the comparison allows for.
- `stamp_ns` is `CLOCK_MONOTONIC` read as the first thing the client does. A
  client's own stamp is *not* a safe order, because a client launched first can
  reach `main` after one launched later, but it dates the event: the daemon
  holds each event until its stamp is 30 ms old, so delivery jitter under that
  window cannot reorder input, and it rejects an event stamped before the
  session opened as stale.
- An event that arrives after a later-launched event has already been applied
  can no longer be ordered, so it is rejected and counted as late instead of
  being applied out of order. Loss is therefore always visible in a counter.
- `Cancel` acts immediately and discards held keys. `Commit` is applied in
  order after the keys launched before it, then closes the session and sends
  one protected paste to the worker; keys launched after it are discarded.
- Released keys are coalesced: a run of characters becomes one text input and
  a run of backspaces one counted backspace, which is how key repeats cost one
  step instead of many.
- `tag` is an optional counter for the release gate. When every event of a run
  is tagged 1, 2, 3 in launch order, the daemon counts any tag that does not
  follow the previous one, which proves loss, duplication, and reordering
  without reading what was typed.

`SessionStatus` reports the counters in the summary's `bridge` field:
`accepted`, `applied`, `coalesced`, `late`, `stale`, `overflow`,
`tag_violations`, and `pending`. They are counts only and never carry text.

## Status fields

`Status` returns the daemon version and protocol version, the process id, the
configuration generation and workflow count, the queue depth, the active
workflow and interactive session, the active overlay, the live asynchronous
jobs, and the last reload error. None of these expose action text or parameter
values.
