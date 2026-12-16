# Daemon protocol

The client and `xretyped` exchange one JSON request and one JSON response per
connection over a private per-user Unix socket. Every message is wrapped in an
envelope carrying a protocol version:

```json
{ "version": 2, "request": { "Status": null } }
```

A response echoes the version and carries either a result or an error string:

```json
{ "version": 2, "result": { "Ok": { "Done": null } } }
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

**Asynchronous single-shot requests** are read-only or control operations.
They are answered on the connection's own thread and never enter the worker
queue, so they stay responsive while a long action runs:

- `Status` — structured runtime state.
- `Catalog` — a `list`, `describe`, or `explain` query against the live
  metadata catalog. Results never include personal-information values.
- `Cancel` — request cancellation of an in-flight asynchronous job by id.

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
  ordinary queued workflows remain serialized. The reserved `active_session`
  field in `Status` is populated when that flagship session lands.

## Status fields

`Status` returns the daemon version and protocol version, the process id, the
configuration generation and workflow count, the queue depth, the active
workflow and interactive session, the active overlay, the live asynchronous
jobs, and the last reload error. None of these expose action text or parameter
values.
