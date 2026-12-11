//! A fake Qdrant in the test process: no real server is needed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One request the fake saw.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub method: String,
    pub path: String,
    pub api_key: Option<String>,
    pub body: String,
}

#[derive(Default)]
pub(crate) struct Collection {
    pub dims: usize,
    pub points: BTreeMap<String, (Vec<f32>, String)>,
}

#[derive(Default)]
pub(crate) struct Fake {
    pub collections: BTreeMap<String, Collection>,
    pub seen: Vec<Seen>,
    pub key: Option<String>,
    /// Answer every request but the health check with this status.
    pub fail_with: Option<u16>,
    /// Redirect everything.
    pub redirect: bool,
}

pub(crate) type Shared = Arc<Mutex<Fake>>;

/// Starts the fake on a free local port. Returns its address and its state.
pub(crate) async fn serve(key: Option<&str>) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(Fake { key: key.map(str::to_owned), ..Fake::default() }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let shared = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            let state = shared.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                loop {
                    let Some((head, body)) = read_request(&mut stream, &mut buffer).await else { return };
                    let (status, answer) = route(&state, &head, &body);
                    let text = answer.to_string();
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
                        text.len()
                    );
                    if stream.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (address, state)
}

async fn read_request(stream: &mut tokio::net::TcpStream, buffer: &mut Vec<u8>) -> Option<(String, String)> {
    loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))
                })
                .unwrap_or(0usize);
            let total = end + 4 + length;
            if buffer.len() >= total {
                let body = String::from_utf8_lossy(&buffer[end + 4..total]).into_owned();
                buffer.drain(..total);
                return Some((head, body));
            }
        }
        let mut chunk = [0u8; 16384];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

fn route(state: &Shared, head: &str, body: &str) -> (u16, Value) {
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default();
    let mut words = first.split(' ');
    let (method, target) = (words.next().unwrap_or_default().to_owned(), words.next().unwrap_or_default().to_owned());
    let api_key = lines.find_map(|l| l.strip_prefix("api-key: ").map(str::to_owned));
    let path = target.split('?').next().unwrap_or_default().to_owned();
    let mut fake = state.lock().unwrap();
    fake.seen.push(Seen {
        method: method.clone(),
        path: target.clone(),
        api_key: api_key.clone(),
        body: body.to_owned(),
    });
    if path == "/healthz" {
        return (200, json!({ "text": "healthz check passed" }));
    }
    if fake.redirect {
        return (307, json!({}));
    }
    if fake.key.is_some() && fake.key != api_key {
        return (403, json!({ "status": { "error": "Invalid api-key" } }));
    }
    if let Some(code) = fake.fail_with {
        return (code, json!({ "status": { "error": "boom" } }));
    }
    let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), parts.as_slice()) {
        ("GET", [""]) => (200, json!({ "title": "qdrant - vector search engine", "version": "1.16.0" })),
        ("GET", ["collections", name]) => match fake.collections.get(*name) {
            Some(c) => (
                200,
                json!({ "result": { "points_count": c.points.len(), "config": { "params": { "vectors": { "size": c.dims, "distance": "Cosine" } } } } }),
            ),
            None => (404, json!({ "status": { "error": "Not found: collection doesn't exist" } })),
        },
        ("PUT", ["collections", name]) => {
            let dims = body["vectors"]["size"].as_u64().unwrap_or(0) as usize;
            fake.collections.insert((*name).to_owned(), Collection { dims, points: BTreeMap::new() });
            (200, json!({ "result": true }))
        }
        ("DELETE", ["collections", name]) => {
            fake.collections.remove(*name);
            (200, json!({ "result": true }))
        }
        ("PUT", ["collections", _, "index"]) => (200, json!({ "result": {} })),
        ("PUT", ["collections", name, "points"]) => {
            let Some(c) = fake.collections.get_mut(*name) else { return (404, json!({})) };
            for p in body["points"].as_array().cloned().unwrap_or_default() {
                let vector: Vec<f32> =
                    p["vector"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
                c.points.insert(
                    p["id"].as_str().unwrap().to_owned(),
                    (vector, p["payload"][TAG_FIELD].as_str().unwrap_or_default().to_owned()),
                );
            }
            (200, json!({ "result": {} }))
        }
        ("POST", ["collections", name, "points", "delete"]) => {
            let Some(c) = fake.collections.get_mut(*name) else { return (404, json!({})) };
            for id in body["points"].as_array().cloned().unwrap_or_default() {
                c.points.remove(id.as_str().unwrap());
            }
            (200, json!({ "result": {} }))
        }
        ("POST", ["collections", name, "points", "query"]) => {
            let Some(c) = fake.collections.get(*name) else { return (404, json!({})) };
            let query: Vec<f32> =
                body["query"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
            let tag = body["filter"]["must"][0]["match"]["value"].as_str().unwrap_or_default();
            let mut scored: Vec<(f32, &String)> = c
                .points
                .iter()
                .filter(|(_, (_, t))| t == tag)
                .map(|(id, (v, _))| (v.iter().zip(&query).map(|(a, b)| a * b).sum::<f32>(), id))
                .collect();
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            let limit = body["limit"].as_u64().unwrap_or(10) as usize;
            let points: Vec<Value> =
                scored.into_iter().take(limit).map(|(s, id)| json!({ "id": id, "score": s })).collect();
            (200, json!({ "result": { "points": points } }))
        }
        _ => (400, json!({ "status": { "error": format!("unexpected {method} {path}") } })),
    }
}

fn connection(url: &str, key_env: Option<&str>) -> Connection {
    Connection {
        url: url.to_owned(),
        api_key_env: key_env.map(str::to_owned),
        collection: "brok_test".into(),
        point_key: "k".repeat(64),
        workspace_id: None,
    }
}

type Point = (String, Vec<f32>);

fn unit(i: usize, dims: usize) -> Vec<f32> {
    let mut v = vec![0.0; dims];
    v[i % dims] = 1.0;
    v
}

fn local(ids: &[&str]) -> (Vec<String>, impl Fn(&[String]) -> Vec<Point>) {
    let all: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
    let copy = all.clone();
    (all, move |wanted: &[String]| {
        wanted.iter().map(|id| (id.clone(), unit(copy.iter().position(|c| c == id).unwrap(), 4))).collect()
    })
}

#[tokio::test]
async fn a_synced_replica_answers_searches_and_sends_no_chunk_text_or_id() {
    let (url, fake) = serve(None).await;
    let dir = tempfile::tempdir().unwrap();
    let conn = connection(&url, None);
    let mut replica = Replica::open(dir.path(), "root", &conn);
    let (ids, read) = local(&["chunk-a", "chunk-b", "chunk-c"]);

    assert!(replica.search("fp1", &unit(1, 4), 2).await.is_none(), "nothing is acknowledged yet");
    assert_eq!(fake.lock().unwrap().seen.len(), 0, "no request before the first upload");

    let report = replica.sync("fp1", 4, &ids, &read).await.unwrap();
    assert_eq!(report, SyncReport { uploaded: 3, deleted: 0 });
    let hits = replica.search("fp1", &unit(1, 4), 2).await.unwrap();
    assert_eq!(hits[0].0, "chunk-b");
    assert!((hits[0].1 - 1.0).abs() < 1e-6);

    let sent: String =
        fake.lock().unwrap().seen.iter().map(|s| format!("{} {} {}\n", s.method, s.path, s.body)).collect();
    for secret in ["chunk-a", "chunk-b", "chunk-c", "\"root\"", "kkkk"] {
        assert!(!sent.contains(secret), "{secret} reached the server: {sent}");
    }
    let c = &fake.lock().unwrap().collections["brok_test"];
    assert_eq!(c.points.len(), 3);
    assert!(c.points.keys().all(|id| id.len() == 36), "points are named by opaque UUIDs");
    assert!(c.points.keys().any(|id| *id == point_id(&conn.point_key, "chunk-a")));
}

#[tokio::test]
async fn a_stale_replica_is_not_searched_and_a_change_converges() {
    let (url, fake) = serve(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(dir.path(), "root", &connection(&url, None));
    let (ids, read) = local(&["a", "b", "c"]);
    replica.sync("fp1", 4, &ids, &read).await.unwrap();

    // The local state moved on: the replica is not used until it catches up.
    assert!(replica.search("fp2", &unit(0, 4), 3).await.is_none());
    assert!(replica.notice().unwrap().contains("does not hold the current index"));

    let (ids, read) = local(&["a", "c", "d"]);
    let report = replica.sync("fp2", 4, &ids, &read).await.unwrap();
    assert_eq!(report, SyncReport { uploaded: 1, deleted: 1 });
    assert_eq!(fake.lock().unwrap().collections["brok_test"].points.len(), 3);
    let found: Vec<String> = replica.search("fp2", &unit(0, 4), 5).await.unwrap().into_iter().map(|h| h.0).collect();
    assert!(!found.contains(&"b".to_owned()), "a deleted chunk does not come back: {found:?}");

    // A new process reads what was acknowledged.
    let reopened = Replica::open(dir.path(), "root", &connection(&url, None));
    assert!(reopened.usable("fp2") && !reopened.usable("fp1"));

    // Nothing changed: nothing is sent.
    let before = fake.lock().unwrap().seen.len();
    let mut again = reopened;
    again.sync("fp2", 4, &ids, &read).await.unwrap();
    assert_eq!(fake.lock().unwrap().seen.len(), before);
}

#[tokio::test]
async fn an_interrupted_upload_is_not_trusted_and_finishes_next_time() {
    let (url, fake) = serve(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(dir.path(), "root", &connection(&url, None));
    let (ids, read) = local(&["a", "b"]);
    replica.sync("fp1", 4, &ids, &read).await.unwrap();

    let (ids, read) = local(&["a", "b", "c"]);
    fake.lock().unwrap().fail_with = Some(500);
    let error = replica.sync("fp2", 4, &ids, &read).await.unwrap_err().to_string();
    assert!(error.contains("500"), "{error}");
    assert!(!replica.usable("fp2"), "the new state is not on the server");

    fake.lock().unwrap().fail_with = None;
    let report = replica.sync("fp2", 4, &ids, &read).await.unwrap();
    assert_eq!(report.uploaded, 1);
    assert!(replica.usable("fp2"));
}

#[tokio::test]
async fn a_failing_server_falls_back_and_is_left_alone_for_a_while() {
    let (url, fake) = serve(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(dir.path(), "root", &connection(&url, None));
    let (ids, read) = local(&["a", "b"]);
    replica.sync("fp1", 4, &ids, &read).await.unwrap();

    fake.lock().unwrap().fail_with = Some(503);
    assert!(replica.search("fp1", &unit(0, 4), 2).await.is_none());
    assert!(replica.notice().unwrap().contains("searching locally"));
    let seen = fake.lock().unwrap().seen.len();
    assert!(replica.search("fp1", &unit(0, 4), 2).await.is_none());
    assert_eq!(fake.lock().unwrap().seen.len(), seen, "no second request within the cool-down");
}

#[tokio::test]
async fn an_unreachable_server_is_a_message_not_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(dir.path(), "root", &connection("http://127.0.0.1:1", None));
    let (ids, read) = local(&["a"]);
    let error = replica.sync("fp1", 4, &ids, &read).await.unwrap_err().to_string();
    assert!(error.contains("cannot connect"), "{error}");
}

#[tokio::test]
async fn the_key_goes_in_a_header_and_never_in_output() {
    let (url, fake) = serve(Some("s3cret-value")).await;
    let vars = |name: &str| match name {
        "KEY_OK" => Some("s3cret-value".to_owned()),
        "KEY_WRONG" => Some("wrong-value".to_owned()),
        _ => None,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open_with(dir.path(), "root", &connection(&url, Some("KEY_OK")), &vars);
    let (ids, read) = local(&["a"]);
    replica.sync("fp1", 4, &ids, &read).await.unwrap();
    assert!(
        fake.lock()
            .unwrap()
            .seen
            .iter()
            .filter(|s| s.path != "/healthz")
            .all(|s| s.api_key.as_deref() == Some("s3cret-value"))
    );
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        assert!(!std::fs::read_to_string(entry.path()).unwrap().contains("s3cret"));
    }

    // A wrong key and a missing variable name the variable, not the value.
    let client = Client::with_lookup(&connection(&url, Some("KEY_WRONG")), &vars).unwrap();
    let error = client.health().await.error.unwrap();
    assert!(error.contains("KEY_WRONG") && !error.contains("wrong-value"), "{error}");
    let missing = Client::with_lookup(&connection(&url, Some("KEY_NOT_SET")), &vars).err().unwrap().to_string();
    assert!(missing.contains("KEY_NOT_SET is not set"), "{missing}");
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (url, fake) = serve(None).await;
    fake.lock().unwrap().redirect = true;
    let client = Client::new(&connection(&url, None)).unwrap();
    let error = client.call(Method::GET, "/collections/x", None, Duration::from_secs(2)).await.unwrap_err().to_string();
    assert!(error.contains("redirect"), "{error}");
}

#[tokio::test]
async fn health_says_what_is_missing() {
    let (url, _fake) = serve(None).await;
    let client = Client::new(&connection(&url, None)).unwrap();
    let health = client.health().await;
    assert!(health.ok() && health.reachable);
    assert_eq!(health.version.as_deref(), Some("1.16.0"));
    assert_eq!(health.collection_exists, Some(false));
    let down = Client::new(&connection("http://127.0.0.1:1", None)).unwrap().health().await;
    assert!(!down.reachable && !down.ok() && down.error.unwrap().contains("cannot connect"));
}

#[tokio::test]
async fn another_model_replaces_the_collection() {
    let (url, fake) = serve(None).await;
    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(dir.path(), "root", &connection(&url, None));
    let (ids, read) = local(&["a", "b"]);
    replica.sync("fp1", 4, &ids, &read).await.unwrap();
    let read8 = |wanted: &[String]| wanted.iter().map(|id| (id.clone(), unit(0, 8))).collect::<Vec<_>>();
    let report = replica.sync("fp2", 8, &ids, &read8).await.unwrap();
    assert_eq!(report.uploaded, 2);
    assert_eq!(fake.lock().unwrap().collections["brok_test"].dims, 8);
}

#[test]
fn point_ids_are_stable_uuids_that_depend_on_the_key() {
    let id = point_id("one", "chunk");
    assert_eq!(id, point_id("one", "chunk"));
    assert_ne!(id, point_id("two", "chunk"));
    assert_eq!(id.len(), 36);
    assert_eq!(id.matches('-').count(), 4);
    assert!(!id.contains("chunk"));
}
