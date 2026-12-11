//! Opt-in OpenTelemetry export of what the supervisor measures (brokspace/brok#96, ADR 0039).
//!
//! Off unless `runtime.telemetry.otlp.enabled` is true and an `endpoint` is set. Then, while `brok run` is running,
//! this module sends OTLP over HTTP with JSON (`POST <endpoint>/v1/metrics` and `/v1/traces`) every
//! `interval_seconds` and once more when brok stops. It is a small encoder of the two documents on top of the
//! `reqwest` brok already has, not the OpenTelemetry SDK: that would bring `tonic`, `prost` and a large tree of
//! crates into every build for something most users never switch on.
//!
//! What can be exported is a closed list, and the same one as the local `shard-run` events ([`crate::usage`]): the
//! shard's name and version, how a run ended, exit code, restart number, run time, memory, CPU time and threads,
//! plus counters of the event bus (never its events) and a heartbeat. No output of a shard, message, prompt, file
//! content, path, environment value or workspace name enters it: there is no function that accepts such text, and a
//! test checks every string in a document against the list.
//!
//! Each run of a shard gets a W3C trace context (`traceparent`). The shard is given it as `TRACEPARENT` so that its
//! own logs and spans can join the trace, and the supervisor's log lines carry `trace_id`. This happens only while
//! the export is on: a workspace that does not opt in sees no new variable and no new log field.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use brok_core::resources::{OtlpConfig, OtlpSignal};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::usage::Outcome;

/// The most spans kept between two exports; older ones are dropped and counted.
const MAX_SPANS: usize = 256;
/// Time one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Time the last export at shutdown may take.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
/// The most header text read from the environment variable.
const MAX_HEADERS: usize = 4096;

/// What a validated configuration says.
#[derive(Debug, Clone)]
pub struct Settings {
    endpoint: String,
    /// Scheme, host and port only, for log lines.
    origin: String,
    signals: Vec<OtlpSignal>,
    interval: Duration,
    headers: Vec<(String, String)>,
}

impl Settings {
    /// `None` when the export is off. An error says what is wrong with an enabled one; nothing is then sent.
    /// `env` reads an environment variable (tests pass their own).
    pub fn from_config(config: &OtlpConfig, env: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        if !config.enabled {
            return Ok(None);
        }
        if let Some(problem) = config.problems().into_iter().next() {
            return Err(problem);
        }
        let headers = if config.headers_env.is_empty() {
            Vec::new()
        } else {
            let text = env(&config.headers_env).ok_or_else(|| {
                format!("the variable {} (runtime.telemetry.otlp.headers_env) is not set", config.headers_env)
            })?;
            parse_headers(&text)?
        };
        let url = config.endpoint()?;
        Ok(Some(Self {
            endpoint: url.as_str().to_owned(),
            origin: url.origin().ascii_serialization(),
            signals: config.signals.clone(),
            interval: Duration::from_secs(u64::from(config.interval_seconds)),
            headers,
        }))
    }

    fn url(&self, signal: OtlpSignal) -> String {
        let base = self.endpoint.trim_end_matches('/');
        format!("{base}/v1/{}", signal.name())
    }
}

/// `name=value,name2=value2`. The error never repeats a value.
fn parse_headers(text: &str) -> Result<Vec<(String, String)>, String> {
    if text.len() > MAX_HEADERS {
        return Err("the headers variable is too long".into());
    }
    let mut headers = Vec::new();
    for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, value) =
            pair.split_once('=').ok_or("the headers variable must look like name=value,name2=value2")?;
        let (name, value) = (name.trim(), value.trim());
        let valid = !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && value.bytes().all(|b| (b' '..0x7f).contains(&b));
        if !valid {
            return Err("the headers variable holds a header that is not valid".into());
        }
        headers.push((name.to_owned(), value.to_owned()));
    }
    Ok(headers)
}

/// A W3C trace context for one run of a shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    trace_id: String,
    span_id: String,
}

impl TraceContext {
    fn new() -> Self {
        let trace = uuid::Uuid::new_v4().simple().to_string();
        let span = uuid::Uuid::new_v4().simple().to_string();
        Self { trace_id: trace, span_id: span[..16].to_owned() }
    }

    /// The 32 hex digits that name the trace, for log lines.
    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    /// The `traceparent` header (and `TRACEPARENT` variable) value: version 00, sampled.
    pub fn traceparent(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }
}

/// The event bus counters at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BusCounters {
    /// Open sessions.
    pub connections: u64,
    /// Events accepted for routing.
    pub published: u64,
    /// Deliveries to clients.
    pub delivered: u64,
    /// Deliveries dropped because a client was too slow.
    pub dropped: u64,
    /// Publications refused by the ACL.
    pub denied: u64,
}

#[derive(Default)]
struct ShardTotals {
    runs: BTreeMap<&'static str, u64>,
    run_ms: u64,
    cpu_ms: u64,
    peak_rss_kb: Option<u64>,
    running: bool,
}

struct Span {
    trace: TraceContext,
    start_ns: u64,
    end_ns: u64,
    attributes: Vec<(&'static str, Value)>,
    failed: bool,
}

#[derive(Default)]
struct State {
    shards: BTreeMap<String, ShardTotals>,
    spans: VecDeque<Span>,
    spans_dropped: u64,
}

struct Inner {
    settings: Settings,
    state: Mutex<State>,
    started: Instant,
    started_ns: u64,
}

/// The collector of one `brok run`. Cheap to clone.
#[derive(Clone)]
pub struct Telemetry(Arc<Inner>);

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

impl Telemetry {
    /// A collector for validated settings.
    pub fn new(settings: Settings) -> Self {
        Self(Arc::new(Inner {
            settings,
            state: Mutex::new(State::default()),
            started: Instant::now(),
            started_ns: now_ns(),
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A shard process is about to start: a new trace context for the run.
    pub fn run_started(&self, shard: &str) -> RunTrace {
        self.state().shards.entry(shard.to_owned()).or_default().running = true;
        RunTrace { context: TraceContext::new(), start_ns: now_ns() }
    }

    /// A run ended. `event` is the `shard-run` event of [`crate::usage::event`], and only its listed fields are read.
    pub fn run_ended(&self, shard: &str, run: &RunTrace, outcome: Outcome, event: &Value, run_time: Duration) {
        let number = |key: &str| event.get(key).and_then(Value::as_u64);
        let mut state = self.state();
        let totals = state.shards.entry(shard.to_owned()).or_default();
        totals.running = false;
        *totals.runs.entry(outcome.as_str()).or_default() += 1;
        totals.run_ms += u64::try_from(run_time.as_millis()).unwrap_or(u64::MAX);
        totals.cpu_ms += number("cpu_ms").unwrap_or(0);
        if let Some(rss) = number("peak_rss_kb") {
            totals.peak_rss_kb = Some(rss);
        }
        if self.0.settings.signals.contains(&OtlpSignal::Traces) {
            let mut attributes = vec![("brok.shard", json!(shard))];
            for key in ["version", "outcome"] {
                if let Some(text) = event.get(key).and_then(Value::as_str) {
                    attributes.push((
                        if key == "version" { "brok.shard.version" } else { "brok.shard.outcome" },
                        json!(text),
                    ));
                }
            }
            for (key, name) in [
                ("restart", "brok.shard.restart"),
                ("exit_code", "brok.shard.exit_code"),
                ("peak_rss_kb", "brok.shard.peak_rss_kib"),
                ("cpu_ms", "brok.shard.cpu_ms"),
            ] {
                if let Some(n) = event.get(key).and_then(Value::as_i64) {
                    attributes.push((name, json!(n)));
                }
            }
            if state.spans.len() >= MAX_SPANS {
                state.spans.pop_front();
                state.spans_dropped += 1;
            }
            state.spans.push_back(Span {
                trace: run.context.clone(),
                start_ns: run.start_ns,
                end_ns: now_ns(),
                attributes,
                failed: matches!(outcome, Outcome::Crashed | Outcome::Killed),
            });
        }
    }

    /// The metrics document, with the bus counters read just now.
    pub fn metrics_document(&self, bus: &BusCounters) -> Value {
        let now = now_ns().to_string();
        let start = self.0.started_ns.to_string();
        let state = self.state();
        let int = |n: u64| json!(n.to_string());
        let gauge = |name: &str, unit: &str, points: Vec<Value>| json!({ "name": name, "unit": unit, "gauge": { "dataPoints": points } });
        let counter = |name: &str, unit: &str, points: Vec<Value>| json!({ "name": name, "unit": unit, "sum": { "aggregationTemporality": 2, "isMonotonic": true, "dataPoints": points } });
        let point = |value: u64, attributes: Value| json!({ "attributes": attributes, "startTimeUnixNano": start, "timeUnixNano": now, "asInt": int(value) });
        let shard_attr = |shard: &str| json!([{ "key": "brok.shard", "value": { "stringValue": shard } }]);
        let mut metrics = vec![
            // The heartbeat: a point per interval says brok run is alive; a gap says it is not.
            gauge("brok.heartbeat", "1", vec![point(1, json!([]))]),
            gauge("brok.uptime", "s", vec![point(self.0.started.elapsed().as_secs(), json!([]))]),
            gauge(
                "brok.shards.running",
                "{shard}",
                vec![point(state.shards.values().filter(|s| s.running).count() as u64, json!([]))],
            ),
            gauge("brok.bus.connections", "{connection}", vec![point(bus.connections, json!([]))]),
            counter("brok.bus.published", "{event}", vec![point(bus.published, json!([]))]),
            counter("brok.bus.delivered", "{event}", vec![point(bus.delivered, json!([]))]),
            counter("brok.bus.dropped", "{event}", vec![point(bus.dropped, json!([]))]),
            counter("brok.bus.denied", "{event}", vec![point(bus.denied, json!([]))]),
            counter("brok.telemetry.spans_dropped", "{span}", vec![point(state.spans_dropped, json!([]))]),
        ];
        let mut runs = Vec::new();
        let (mut run_time, mut cpu, mut memory) = (Vec::new(), Vec::new(), Vec::new());
        for (shard, totals) in &state.shards {
            for (outcome, count) in &totals.runs {
                let attributes = json!([
                    { "key": "brok.shard", "value": { "stringValue": shard } },
                    { "key": "brok.shard.outcome", "value": { "stringValue": outcome } },
                ]);
                runs.push(point(*count, attributes));
            }
            run_time.push(point(totals.run_ms, shard_attr(shard)));
            // Absent, not zero, where nothing was measured (not Linux).
            if let Some(rss) = totals.peak_rss_kb {
                cpu.push(point(totals.cpu_ms, shard_attr(shard)));
                memory.push(point(rss, shard_attr(shard)));
            }
        }
        if !runs.is_empty() {
            metrics.push(counter("brok.shard.runs", "{run}", runs));
            metrics.push(counter("brok.shard.run_time", "ms", run_time));
        }
        if !memory.is_empty() {
            metrics.push(counter("brok.shard.cpu_time", "ms", cpu));
            metrics.push(gauge("brok.shard.peak_memory", "KiBy", memory));
        }
        json!({ "resourceMetrics": [{
            "resource": self.resource(),
            "scopeMetrics": [{ "scope": { "name": "brok" }, "metrics": metrics }],
        }] })
    }

    /// The spans finished since the last call, or `None` when there are none.
    pub fn traces_document(&self) -> Option<Value> {
        let spans: Vec<Span> = self.state().spans.drain(..).collect();
        if spans.is_empty() {
            return None;
        }
        let spans: Vec<Value> = spans
            .into_iter()
            .map(|span| {
                let attributes: Vec<Value> = span
                    .attributes
                    .iter()
                    .map(|(key, value)| json!({ "key": key, "value": any_value(value) }))
                    .collect();
                let mut status = json!({ "code": 1 });
                if span.failed {
                    status = json!({ "code": 2 });
                }
                json!({
                    "traceId": span.trace.trace_id,
                    "spanId": span.trace.span_id,
                    "name": "shard.run",
                    "kind": 1,
                    "startTimeUnixNano": span.start_ns.to_string(),
                    "endTimeUnixNano": span.end_ns.to_string(),
                    "attributes": attributes,
                    "status": status,
                })
            })
            .collect();
        Some(json!({ "resourceSpans": [{
            "resource": self.resource(),
            "scopeSpans": [{ "scope": { "name": "brok" }, "spans": spans }],
        }] }))
    }

    /// Who is exporting: the program and its version, nothing about this machine or workspace.
    fn resource(&self) -> Value {
        json!({ "attributes": [
            { "key": "service.name", "value": { "stringValue": "brok" } },
            { "key": "service.version", "value": { "stringValue": env!("CARGO_PKG_VERSION") } },
        ] })
    }

    /// Exports every `interval_seconds` until `shutdown`, then once more. `bus` reads the counters.
    pub async fn export_loop<F, Fut>(self, bus: F, shutdown: CancellationToken)
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = BusCounters>,
    {
        let client = match reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(client) => client,
            Err(e) => {
                tracing::warn!(error = %e, "telemetry export is not started");
                return;
            }
        };
        tracing::info!(endpoint = %self.0.settings.origin, "OTLP export is on");
        let mut ticker = tokio::time::interval(self.0.settings.interval);
        let mut failing = false;
        loop {
            let last = tokio::select! {
                _ = ticker.tick() => false,
                () = shutdown.cancelled() => true,
            };
            let counters = bus().await;
            let send = self.send_all(&client, &counters);
            let result = if last {
                tokio::time::timeout(FLUSH_TIMEOUT, send).await.unwrap_or(Err("timed out".into()))
            } else {
                send.await
            };
            match (result, failing) {
                (Err(why), false) => {
                    tracing::warn!(reason = %why, "OTLP export failed; it is tried again at the next interval");
                    failing = true;
                }
                (Ok(()), true) => {
                    tracing::info!("OTLP export works again");
                    failing = false;
                }
                _ => {}
            }
            if last {
                return;
            }
        }
    }

    async fn send_all(&self, client: &reqwest::Client, bus: &BusCounters) -> Result<(), String> {
        let settings = &self.0.settings;
        let mut first_error = None;
        if settings.signals.contains(&OtlpSignal::Metrics) {
            first_error = self.post(client, OtlpSignal::Metrics, &self.metrics_document(bus)).await.err();
        }
        if settings.signals.contains(&OtlpSignal::Traces)
            && let Some(document) = self.traces_document()
        {
            let result = self.post(client, OtlpSignal::Traces, &document).await;
            first_error = first_error.or(result.err());
        }
        first_error.map_or(Ok(()), Err)
    }

    /// One request. The error is a word or a status, never a header value or a response body.
    async fn post(&self, client: &reqwest::Client, signal: OtlpSignal, document: &Value) -> Result<(), String> {
        let settings = &self.0.settings;
        let body = serde_json::to_vec(document).map_err(|_| "cannot encode".to_owned())?;
        let mut request = client.post(settings.url(signal)).header("content-type", "application/json").body(body);
        for (name, value) in &settings.headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                "timed out".into()
            } else if e.is_connect() {
                "cannot connect".into()
            } else {
                "request failed".to_owned()
            }
        })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("the collector answered {}", response.status().as_u16()))
        }
    }
}

/// An attribute value as OTLP writes it.
fn any_value(value: &Value) -> Value {
    match value {
        Value::String(text) => json!({ "stringValue": text }),
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({ "intValue": n.to_string() }),
        other => json!({ "stringValue": other.to_string() }),
    }
}

/// The trace context and start of one run of a shard.
#[derive(Debug, Clone)]
pub struct RunTrace {
    context: TraceContext,
    start_ns: u64,
}

impl RunTrace {
    /// The context to give the shard.
    pub fn context(&self) -> &TraceContext {
        &self.context
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(extra: impl FnOnce(&mut OtlpConfig)) -> OtlpConfig {
        let mut config =
            OtlpConfig { enabled: true, endpoint: "http://localhost:4318".into(), ..OtlpConfig::default() };
        extra(&mut config);
        config
    }

    fn telemetry(signals: Vec<OtlpSignal>) -> Telemetry {
        let settings = Settings::from_config(&config(|c| c.signals = signals), |_| None).unwrap().unwrap();
        Telemetry::new(settings)
    }

    #[test]
    fn nothing_is_exported_unless_switched_on() {
        assert!(Settings::from_config(&OtlpConfig::default(), |_| None).unwrap().is_none());
        let off = OtlpConfig { endpoint: "https://otel.example.com".into(), ..OtlpConfig::default() };
        assert!(Settings::from_config(&off, |_| None).unwrap().is_none());
    }

    #[test]
    fn a_bad_endpoint_or_header_variable_refuses_to_start() {
        assert!(Settings::from_config(&config(|c| c.endpoint = "http://otel.example.com".into()), |_| None).is_err());
        assert!(Settings::from_config(&config(|c| c.headers_env = "OTEL_TOKEN".into()), |_| None).is_err());
        let error =
            Settings::from_config(&config(|c| c.headers_env = "OTEL_TOKEN".into()), |_| Some("not a header\n".into()))
                .unwrap_err();
        assert!(!error.contains("not a header"), "{error}");
        let ok = Settings::from_config(&config(|c| c.headers_env = "T".into()), |_| {
            Some("authorization=Bearer abc, x-team=1".into())
        });
        assert_eq!(ok.unwrap().unwrap().headers.len(), 2);
    }

    #[test]
    fn the_urls_are_the_standard_paths() {
        let settings = Settings::from_config(&config(|c| c.endpoint = "http://localhost:4318/".into()), |_| None)
            .unwrap()
            .unwrap();
        assert_eq!(settings.url(OtlpSignal::Metrics), "http://localhost:4318/v1/metrics");
        assert_eq!(settings.url(OtlpSignal::Traces), "http://localhost:4318/v1/traces");
    }

    #[test]
    fn a_trace_context_is_w3c() {
        let context = TraceContext::new();
        let parts: Vec<String> = context.traceparent().split('-').map(str::to_owned).collect();
        assert_eq!([parts[0].len(), parts[1].len(), parts[2].len(), parts[3].len()], [2, 32, 16, 2]);
        assert!(parts[1].chars().chain(parts[2].chars()).all(|c| c.is_ascii_hexdigit()));
        assert_ne!(context, TraceContext::new());
    }

    fn strings(value: &Value, into: &mut Vec<String>) {
        match value {
            Value::String(s) => into.push(s.clone()),
            Value::Array(items) => items.iter().for_each(|v| strings(v, into)),
            Value::Object(map) => map.iter().for_each(|(k, v)| {
                into.push(k.clone());
                strings(v, into);
            }),
            _ => {}
        }
    }

    /// What the exported documents are made of, whatever a shard did. The event given is the one a hostile shard
    /// could try to shape: unlisted fields holding its output.
    #[test]
    fn a_document_holds_only_names_and_numbers_never_payload() {
        let telemetry = telemetry(vec![OtlpSignal::Metrics, OtlpSignal::Traces]);
        let run = telemetry.run_started("demo");
        let mut event = crate::usage::event(
            "demo",
            "1.2.3",
            Outcome::Crashed,
            Some(2),
            1,
            &crate::usage::Peaks { rss_kb: 2048, cpu_ms: 30, threads: 2, samples: 3 },
        );
        for (key, secret) in [
            ("stdout", "SECRET-OUTPUT"),
            ("prompt", "SECRET-PROMPT"),
            ("path", "/home/someone/secret"),
            ("env", "TOKEN=SECRET"),
        ] {
            event[key] = json!(secret);
        }
        telemetry.run_ended("demo", &run, Outcome::Crashed, &event, Duration::from_millis(1500));

        let mut text = Vec::new();
        strings(
            &telemetry.metrics_document(&BusCounters {
                connections: 2,
                published: 10,
                delivered: 9,
                dropped: 1,
                denied: 0,
            }),
            &mut text,
        );
        strings(&telemetry.traces_document().unwrap(), &mut text);
        let joined = text.join("\n");
        assert!(!joined.contains("SECRET"), "{joined}");
        assert!(!joined.contains("/home/"), "{joined}");
        // Every key and every word is on a short list; the rest are numbers as text and ids.
        let allowed = [
            "resourceMetrics",
            "resource",
            "attributes",
            "key",
            "value",
            "stringValue",
            "intValue",
            "scopeMetrics",
            "scope",
            "name",
            "metrics",
            "unit",
            "gauge",
            "sum",
            "dataPoints",
            "aggregationTemporality",
            "isMonotonic",
            "startTimeUnixNano",
            "timeUnixNano",
            "asInt",
            "resourceSpans",
            "scopeSpans",
            "spans",
            "traceId",
            "spanId",
            "kind",
            "endTimeUnixNano",
            "status",
            "code",
            "service.name",
            "service.version",
            "brok",
            "demo",
            "1.2.3",
            "crashed",
            "shard.run",
            "brok.shard",
            "brok.shard.version",
            "brok.shard.outcome",
            "brok.shard.restart",
            "brok.shard.exit_code",
            "brok.shard.peak_rss_kib",
            "brok.shard.cpu_ms",
            "brok.heartbeat",
            "brok.uptime",
            "brok.shards.running",
            "brok.bus.connections",
            "brok.bus.published",
            "brok.bus.delivered",
            "brok.bus.dropped",
            "brok.bus.denied",
            "brok.telemetry.spans_dropped",
            "brok.shard.runs",
            "brok.shard.run_time",
            "brok.shard.cpu_time",
            "brok.shard.peak_memory",
            "1",
            "s",
            "ms",
            "KiBy",
            "{shard}",
            "{connection}",
            "{event}",
            "{span}",
            "{run}",
        ];
        for word in &text {
            let numeric = word.chars().all(|c| c.is_ascii_digit());
            let hex_id = word.len() >= 16 && word.chars().all(|c| c.is_ascii_hexdigit());
            let version = word == env!("CARGO_PKG_VERSION");
            assert!(
                numeric || hex_id || version || allowed.contains(&word.as_str()),
                "`{word}` is not on the list of what is exported"
            );
        }
    }

    #[test]
    fn signals_not_selected_are_not_collected_and_unmeasured_is_absent() {
        let telemetry = telemetry(vec![OtlpSignal::Metrics]);
        let run = telemetry.run_started("demo");
        let event = crate::usage::event("demo", "1.0.0", Outcome::Exited, Some(0), 0, &crate::usage::Peaks::default());
        telemetry.run_ended("demo", &run, Outcome::Exited, &event, Duration::from_secs(1));
        assert!(telemetry.traces_document().is_none());
        let document = telemetry.metrics_document(&BusCounters::default()).to_string();
        assert!(document.contains("brok.shard.runs") && document.contains("brok.heartbeat"));
        // No sample was taken: no memory and no CPU reported, not zeros.
        assert!(!document.contains("peak_memory") && !document.contains("cpu_time"), "{document}");
    }

    #[test]
    fn spans_are_bounded() {
        let telemetry = telemetry(vec![OtlpSignal::Traces]);
        let event = crate::usage::event("demo", "1.0.0", Outcome::Exited, Some(0), 0, &crate::usage::Peaks::default());
        for _ in 0..MAX_SPANS + 5 {
            let run = telemetry.run_started("demo");
            telemetry.run_ended("demo", &run, Outcome::Exited, &event, Duration::ZERO);
        }
        let spans = telemetry.traces_document().unwrap()["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(spans, MAX_SPANS);
        assert!(telemetry.metrics_document(&BusCounters::default()).to_string().contains("\"asInt\":\"5\""));
    }
}
