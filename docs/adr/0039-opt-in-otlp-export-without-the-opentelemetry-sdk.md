# 0039. Opt-in OTLP export of the supervisor, without the OpenTelemetry SDK

- **Status**: Accepted (takes effect when the pull request that carries it is merged; an agent wrote it, so the maintainer's review of that pull request is what accepts it)
- **Date**: 2026-12-11
- Issue: brokspace/brok#96 (epic brokspace/brok#101). Continues [0035](0035-local-first-shard-run-metrics.md), which deferred the export.

## Context

0035 recorded what a shard uses locally and deferred OpenTelemetry. The issue asks for it to be strictly opt-in, with
signal selection and redaction, never exporting file contents, prompts, messages or secrets, plus the cheap items left
open: heartbeat, event-bus counters and trace context in logs.

## Decision

1. **Off by default, two conditions.** `runtime.telemetry.otlp.enabled: true` and a valid `endpoint`. The endpoint must be
   `https`, or `http` for this machine only; no credentials, query or fragment in it; redirects are not followed. With
   anything wrong brok says so at start and sends nothing. An older brok refuses the key (as with every `runtime` key).
2. **Written on `reqwest`, not the OpenTelemetry SDK.** `reqwest` is already in brok. The SDK with an OTLP exporter brings
   `tonic`/`prost` or an HTTP stack of its own, plus the API, SDK and proto crates, into every build, for a feature most
   users never switch on, and brok keeps a small binary and a lean build (`SCOPE.md`). OTLP over HTTP with JSON is a stable,
   documented encoding of two documents; `crates/brok-shard/src/telemetry.rs` writes them in a few hundred lines. The
   price is that brok owns the encoding: no logs signal, no batching processor, no gRPC, no protobuf. A collector that
   speaks only gRPC needs the OpenTelemetry Collector in front. If more is needed later, the SDK belongs behind a cargo
   feature (`otel`), not in the default build; this decision does not prevent it.
3. **A closed list of what leaves**, the same as the local `shard-run` events plus bus counters and a heartbeat: shard name
   and version, outcome, exit code, restart, run time and, where measured, memory and CPU. No function accepts free text from a
   shard or from the bus, and a test checks that every word of both documents is on the list even when the event it is
   given holds unlisted fields with output, prompts and paths. The resource is `service.name` and the brok version.
4. **Signals are selected**: `metrics` (default) and `traces` (one span per shard run). What is not listed is not collected.
5. **Heartbeat and bus counters** are metrics of this export (`brok.heartbeat`, `brok.bus.*`), read from the bus's
   own counters: they count, they never see an event. They add no work to the router.
6. **Trace context**: while the export is on, each run gets a W3C trace id and span id; the shard receives `TRACEPARENT`, and
   brok's log lines for that run and the `started` activity record carry `trace_id`. With the export off nothing changes
   for the shard or the logs. The bus protocol is not changed: events keep their ids and correlation ids; carrying
   `traceparent` inside events is a change to `brok-sdk` and is left for a separate decision.
7. **A token is not in the file.** `headers_env` names a variable (`name=value,name2=value2`); values are never logged,
   shown or put in an error message.

## Consequences

- Users who do nothing see nothing: no new dependency, no network call, no new variable, no new log field.
- Export failures cost one warning until it recovers and at most 256 buffered spans; the shutdown flush takes at most 3 seconds.
- Counters are cumulative since `brok run` started, so a restart resets them (a collector reads that as a counter reset).
- Not done: resource limits, a logs signal, gRPC, tracing across bus events, and push of events of the local metrics files.
