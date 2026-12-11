//! The OTLP export against a real HTTP listener on this machine (brokspace/brok#96, ADR 0039): what is sent, where,
//! with which header, and that a collector that fails costs nothing.

use std::time::Duration;

use brok_core::resources::{OtlpConfig, OtlpSignal};
use brok_shard::telemetry::{BusCounters, Settings, Telemetry};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

struct Request {
    path: String,
    headers: String,
    body: Value,
}

/// A collector that answers `status` to everything and hands over what it received.
async fn collector(status: u16) -> (String, tokio::sync::mpsc::UnboundedReceiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, length) = loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..n]);
                    if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..at]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break (at + 4, length);
                    }
                };
                while data.len() < head_end + length {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&data[..head_end]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
                let body = serde_json::from_slice(&data[head_end..head_end + length]).unwrap_or(Value::Null);
                let _ = tx.send(Request { path, headers: head.to_lowercase(), body });
                let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}");
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });
    (address, rx)
}

fn telemetry(endpoint: &str, signals: Vec<OtlpSignal>) -> Telemetry {
    let config = OtlpConfig {
        enabled: true,
        endpoint: endpoint.into(),
        signals,
        headers_env: "OTLP_TEST_HEADERS".into(),
        ..OtlpConfig::default()
    };
    let env = |_: &str| Some("authorization=Bearer test-secret-value".to_owned());
    Telemetry::new(Settings::from_config(&config, env).unwrap().unwrap())
}

async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Request>) -> Request {
    tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("the collector got nothing").unwrap()
}

#[tokio::test]
async fn metrics_and_traces_reach_the_collector_with_the_configured_header() {
    let (address, mut rx) = collector(200).await;
    let telemetry = telemetry(&address, vec![OtlpSignal::Metrics, OtlpSignal::Traces]);
    let run = telemetry.run_started("demo");
    let event = brok_shard::usage::event(
        "demo",
        "1.0.0",
        brok_shard::usage::Outcome::Exited,
        Some(0),
        0,
        &brok_shard::usage::Peaks::default(),
    );
    telemetry.run_ended("demo", &run, brok_shard::usage::Outcome::Exited, &event, Duration::from_secs(2));

    let stop = CancellationToken::new();
    let counters = || async { BusCounters { connections: 3, published: 7, ..BusCounters::default() } };
    let task = tokio::spawn(telemetry.export_loop(counters, stop.clone()));

    let metrics = next(&mut rx).await;
    assert_eq!(metrics.path, "/v1/metrics");
    assert!(metrics.headers.contains("authorization: bearer test-secret-value"), "{}", metrics.headers);
    assert!(metrics.headers.contains("application/json"));
    let text = metrics.body.to_string();
    for name in ["brok.heartbeat", "brok.bus.published", "brok.bus.dropped", "brok.shard.runs"] {
        assert!(text.contains(name), "{name} is missing from {text}");
    }
    let traces = next(&mut rx).await;
    assert_eq!(traces.path, "/v1/traces");
    assert_eq!(traces.body["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["name"], "shard.run");

    // Stopping sends what is left once more, then ends.
    stop.cancel();
    assert_eq!(next(&mut rx).await.path, "/v1/metrics");
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the export did not end").unwrap();
}

#[tokio::test]
async fn a_collector_that_fails_does_not_stop_brok() {
    let (address, mut rx) = collector(503).await;
    let telemetry = telemetry(&address, vec![OtlpSignal::Metrics]);
    let stop = CancellationToken::new();
    let task = tokio::spawn(telemetry.export_loop(|| async { BusCounters::default() }, stop.clone()));
    assert_eq!(next(&mut rx).await.path, "/v1/metrics");
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the export did not end").unwrap();
}

#[tokio::test]
async fn an_unreachable_collector_ends_in_time() {
    // Nothing listens here.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let telemetry = telemetry(&address, vec![OtlpSignal::Metrics]);
    let stop = CancellationToken::new();
    stop.cancel();
    let task = tokio::spawn(telemetry.export_loop(|| async { BusCounters::default() }, stop));
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the export did not end").unwrap();
}
