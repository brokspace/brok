//! The optional vector server (ADR 0026), through the binary and a fake server
//! on this machine: nothing is sent unless both `index.store: qdrant` and a
//! connection are set, a key is only ever a variable's name, and an unreachable
//! server is a message, not a failure.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::Value;

const SECRET: &str = "top-secret-value-1234";

/// A server that answers like a healthy, empty Qdrant and remembers what it was asked.
struct Fake {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || answer(stream, &log));
            }
        });
        Self { url, seen }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn answer(mut stream: std::net::TcpStream, log: &Mutex<Vec<String>>) {
    let mut buffer = [0u8; 8192];
    loop {
        let Ok(n) = stream.read(&mut buffer) else { return };
        if n == 0 {
            return;
        }
        let text = String::from_utf8_lossy(&buffer[..n]).into_owned();
        let first = text.lines().next().unwrap_or_default().to_owned();
        let key = text.lines().find_map(|l| l.strip_prefix("api-key: ")).unwrap_or("none").to_owned();
        log.lock().unwrap().push(format!("{first} key={key}"));
        let (status, body) = if first.contains("/healthz") {
            (200, r#"{"text":"healthz check passed"}"#)
        } else if first.starts_with("GET / ") {
            (200, r#"{"title":"qdrant - vector search engine","version":"1.16.0"}"#)
        } else {
            (404, r#"{"status":{"error":"Not found: collection doesn't exist"}}"#)
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(response.as_bytes()).is_err() {
            return;
        }
    }
}

struct Lab {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".brokspace")).unwrap();
        std::fs::write(ws.join(".brokspace/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n").unwrap();
        std::fs::write(ws.join("main.rs"), "fn quokka() {}\n").unwrap();
        Self { dir, ws }
    }

    fn brok(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(&self.ws)
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_TEST_VECTOR_KEY", SECRET)
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        let text = said(&output);
        assert!(output.status.success(), "{args:?}: {text}");
        text
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.brok(args);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {}", said(&output)))
    }

    /// Every file brok keeps in the user's folders and the project.
    fn everything(&self) -> String {
        let mut text = String::new();
        read_all(self.dir.path(), &mut text);
        text
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

fn read_all(dir: &std::path::Path, out: &mut String) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            read_all(&path, out);
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            out.push_str(&text);
        }
    }
}

#[test]
fn nothing_is_sent_without_both_the_setting_and_a_connection() {
    let lab = Lab::new();
    let fake = Fake::start();

    // Connected, but `index.store` is not `qdrant`: the server is never contacted.
    let text = lab.run(&["store", "connect", &fake.url, "--api-key-env", "BROK_TEST_VECTOR_KEY", "--yes"]);
    assert!(text.contains("never stored") && text.contains("BROK_TEST_VECTOR_KEY"), "{text}");
    let before = fake.requests().len();
    lab.run(&["index"]);
    lab.run(&["search", "quokka"]);
    let status = lab.json(&["status", "--json"]);
    assert_eq!(status["store"]["setting"], "auto");
    assert_eq!(status["store"]["active"], false);
    assert_eq!(status["store"]["server"]["collection"].as_str().map(|c| c.starts_with("brok_")), Some(true));
    assert!(status["store"]["server"].get("health").is_none());
    assert_eq!(fake.requests().len(), before, "{:?}", fake.requests());
    let doctor = lab.json(&["doctor", "--json"]);
    let line = doctor.as_array().unwrap().iter().find(|c| c["name"] == "vector server").unwrap();
    assert_eq!(line["status"], "warn");
    assert!(line["detail"].as_str().unwrap().contains("nothing is sent"));
    assert_eq!(fake.requests().len(), before);

    // The connection holds the variable's name and never its value.
    let kept = lab.everything();
    assert!(kept.contains("BROK_TEST_VECTOR_KEY") && !kept.contains(SECRET));
}

#[test]
fn a_setting_alone_does_not_connect_and_says_so() {
    let lab = Lab::new();
    lab.run(&["config", "set", "index.store", "qdrant"]);
    let status = lab.json(&["status", "--json"]);
    assert_eq!(status["store"]["setting"], "qdrant");
    assert_eq!(status["store"]["active"], false);
    assert!(status["store"]["server"].is_null());
    let doctor = lab.json(&["doctor", "--json"]);
    let line = doctor.as_array().unwrap().iter().find(|c| c["name"] == "vector server").unwrap();
    assert!(line["detail"].as_str().unwrap().contains("no server is connected"), "{line}");
    assert!(line["fix"].as_str().unwrap().contains("brok store connect"));
    // It works as the built-in store.
    lab.run(&["index"]);
    assert!(lab.run(&["search", "quokka"]).contains("main.rs"));
}

#[test]
fn test_connection_checks_the_server_with_the_key_in_a_header() {
    let lab = Lab::new();
    let fake = Fake::start();
    lab.run(&["config", "set", "index.store", "qdrant"]);
    lab.run(&["store", "connect", &fake.url, "--api-key-env", "BROK_TEST_VECTOR_KEY", "--yes"]);

    let checks = lab.json(&["store", "test", "--json"]);
    let check = &checks.as_array().unwrap()[0];
    assert_eq!(check["status"], "ok", "{check}");
    let detail = check["detail"].as_str().unwrap();
    assert!(detail.contains("reachable") && detail.contains("Qdrant 1.16.0") && !detail.contains(SECRET), "{detail}");
    assert!(
        fake.requests().iter().any(|r| r.contains("/healthz") && r.ends_with(&format!("key={SECRET}"))),
        "{:?}",
        fake.requests()
    );

    // `brok status` is polled by editors and never contacts the server; `brok store status` does.
    let seen = fake.requests().len();
    let status = lab.json(&["status", "--json"]);
    assert_eq!(status["store"]["active"], true);
    assert!(status["store"]["server"].get("health").is_none());
    assert_eq!(fake.requests().len(), seen, "status asked the server");
    let detail = lab.json(&["store", "status", "--json"]);
    assert_eq!(detail["server"]["health"]["reachable"], true);
    assert!(!detail.to_string().contains(SECRET));
    assert_eq!(status["store"]["large_index"], false);
    assert!(status["store"]["warning"].is_null());
    assert!(!status.to_string().contains(SECRET));

    // Embeddings are off, so there is nothing to send and no upload is attempted.
    lab.run(&["index"]);
    assert!(fake.requests().iter().all(|r| !r.starts_with("PUT")), "{:?}", fake.requests());
}

#[test]
fn an_unreachable_server_is_a_message_and_search_still_works() {
    let lab = Lab::new();
    lab.run(&["config", "set", "index.store", "qdrant"]);
    lab.run(&["store", "connect", "http://127.0.0.1:1", "--yes"]);
    lab.run(&["index"]);
    let checks = lab.json(&["store", "test", "--json"]);
    let check = &checks.as_array().unwrap()[0];
    assert_eq!(check["status"], "warn", "{check}");
    assert!(check["detail"].as_str().unwrap().contains("searches use the local index"), "{check}");
    let status = lab.json(&["store", "status", "--json"]);
    assert_eq!(status["server"]["health"]["reachable"], false);
    assert!(lab.run(&["search", "quokka"]).contains("main.rs"));
}

#[test]
fn a_missing_key_variable_names_the_variable() {
    let lab = Lab::new();
    lab.run(&["config", "set", "index.store", "qdrant"]);
    lab.run(&["store", "connect", "http://127.0.0.1:1", "--api-key-env", "BROK_TEST_NOT_SET_ANYWHERE", "--yes"]);
    let checks = lab.json(&["store", "test", "--json"]);
    let check = &checks.as_array().unwrap()[0];
    assert_eq!(check["status"], "fail");
    assert!(check["detail"].as_str().unwrap().contains("BROK_TEST_NOT_SET_ANYWHERE is not set"), "{check}");
    assert!(!lab.brok(&["store", "test"]).status.success(), "a missing key is a failure");
}

#[test]
fn an_address_or_key_that_is_not_allowed_is_refused_without_repeating_it() {
    let lab = Lab::new();
    for args in [
        vec!["store", "connect", "http://qdrant.example.com:6333", "--yes"],
        vec!["store", "connect", "https://user:hunter2@qdrant.example.com", "--yes"],
        vec!["store", "connect", "https://qdrant.example.com", "--api-key-env", "sk-live-hunter2", "--yes"],
    ] {
        let output = lab.brok(&args);
        let text = said(&output);
        assert!(!output.status.success(), "{args:?}: {text}");
        assert!(!text.contains("hunter2"), "{text}");
    }
    assert!(!lab.everything().contains("hunter2"));
    // Without a terminal to ask in, it takes --yes.
    let output = lab.brok(&["store", "connect", "https://qdrant.example.com"]);
    assert!(!output.status.success() && said(&output).contains("--yes"));
}

#[test]
fn disconnect_and_purge_touch_only_what_they_say() {
    let lab = Lab::new();
    let fake = Fake::start();
    lab.run(&["store", "connect", &fake.url, "--yes"]);
    let text = lab.run(&["store", "disconnect"]);
    assert!(text.contains("stays on the server"), "{text}");
    assert!(lab.json(&["status", "--json"])["store"]["server"].is_null());
    assert!(lab.run(&["store", "disconnect"]).contains("not connected"));
    assert!(!lab.brok(&["store", "purge", "--yes"]).status.success());
}
