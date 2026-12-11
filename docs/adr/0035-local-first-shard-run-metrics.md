# 0035. Local first metrics of shard runs, before any export

- **Status**: Accepted (takes effect when the pull request that carries it is merged; an agent wrote it, so the maintainer's review of that pull request is what accepts it)
- **Date**: 2026-12-10
- Issue: brokspace/brok#96 (epic brokspace/brok#101). Builds on the local metrics described in `docs/troubleshooting.md`.

## Context

`brok run` already restarts a crashing shard with backoff and a limit, stops it gracefully, captures its output and (when
`debug.shard_log` is on) records its life cycle in the activity log. It records nothing about what a shard uses, so neither
a user nor the VS Code Brok Agents view can say "this shard uses 800 MiB". The issue also asks for OpenTelemetry, trace
context, event-bus metrics, heartbeats and resource limits. They are separate decisions with a larger surface (a new
dependency tree, a network export that must be opt-in and redacted, a protocol change for heartbeats).

## Decision

1. The first slice is **local only** and uses what exists: the workspace metrics (`metrics/YYYY-MM.jsonl`, off with
   `metrics.enabled: false`, 90 days of retention). The supervisor appends one `shard-run` event when a run ends.
2. The fields are a closed list (`brok_shard::usage::EVENT_FIELDS`) and a test fails if an event has another one: shard
   name and version, outcome, exit code, restart number, run time, and peak resident memory, CPU time, peak threads and
   number of samples. Nothing a shard prints or is given can enter an event.
3. Memory and CPU are read from `/proc/<pid>` on Linux every 5 seconds, with the standard library only. Elsewhere the fields
   are **absent** and shown as `not measured`: brok does not report zero for something it did not measure. Child
   processes of the shard are not added up (the process count and the group's use need cgroups or job objects, which are
   the same platform work as the sandbox of [0030](0030-landlock-for-shard-permissions.md)).
4. `brok shard metrics [--days N] [--json]` (schema 1) summarizes the events. `brok stats --json` is unchanged.
5. **OpenTelemetry/OTLP is deferred**, not rejected. When it is done it is off by default, needs an explicit endpoint,
   exports only a signal list the user selected, applies redaction, and exports nothing of the events above that the user
   did not select. The local events here are what it would export, which is why they are shaped as names and numbers.

## Consequences

- With `metrics.enabled` true (the default) a workspace that runs shards gets a few small lines per run in its local
  metrics. No network, no new dependency.
- The metrics work with no remote export configured, as required.
- Heartbeats, event-bus counters, trace context and configurable limits remain open on the issue.
