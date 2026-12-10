//! What actually goes over the wire to an S3 endpoint, checked against a throwaway local
//! HTTP server: requests are signed (SigV4, with the in-crate crypto provider), the secret key
//! never leaves the process, and the conditional writes the protocol relies on are real
//! `If-None-Match` / `If-Match` headers.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use brok_core::config::{RemoteStore, SyncBackend};
use brok_sync::Target;
use bytes::Bytes;

/// Answers every request with an empty 200 and keeps the raw requests.
fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let log = log.clone();
            std::thread::spawn(move || {
                let mut raw = Vec::new();
                let mut buffer = [0u8; 4096];
                // Headers, then as much body as Content-Length says.
                loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if raw.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                log.lock().unwrap().push(String::from_utf8_lossy(&raw).into_owned());
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nETag: \"abc\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            });
        }
    });
    (address, seen)
}

#[tokio::test]
async fn requests_are_signed_conditional_and_carry_no_secret() {
    let (endpoint, seen) = serve();
    let config = RemoteStore {
        bucket: "bucket".into(),
        prefix: "brokspace".into(),
        region: Some("us-east-1".into()),
        endpoint: Some(endpoint),
        access_key_env: "WIRE_KEY".into(),
        secret_key_env: "WIRE_SECRET".into(),
        session_token_env: None,
        workspace: None,
    };
    let env = |name: &str| match name {
        "WIRE_KEY" => Some("AKIAWIRETEST".to_owned()),
        "WIRE_SECRET" => Some("wire-secret-value-0123456789".to_owned()),
        _ => None,
    };
    let remote = brok_sync::connect(
        &Target { backend: SyncBackend::Minio, remote: &config, workspace: "team-index".into() },
        &env,
    )
    .unwrap()
    .remote;

    assert!(remote.create(&remote.history_key(1), Bytes::from_static(b"{}")).await.unwrap());
    let version = object_store::UpdateVersion { e_tag: Some("\"abc\"".into()), version: None };
    assert!(remote.replace(&remote.manifest_key(), Bytes::from_static(b"{}"), Some(version)).await.unwrap());

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let create = requests[0].to_ascii_lowercase();
    let replace = requests[1].to_ascii_lowercase();
    assert!(create.starts_with("put /bucket/brokspace/workspaces/team-index/history/0000000001.json "), "{create}");
    assert!(create.contains("if-none-match: *"), "{create}");
    assert!(replace.starts_with("put /bucket/brokspace/workspaces/team-index/manifest.json "), "{replace}");
    assert!(replace.contains("if-match: \"abc\""), "{replace}");
    for request in [&create, &replace] {
        assert!(request.contains("authorization: aws4-hmac-sha256 credential=akiawiretest/"), "{request}");
        assert!(request.contains("signedheaders=") && request.contains("signature="), "{request}");
        assert!(request.contains("x-amz-content-sha256:"), "{request}");
        assert!(!request.contains("wire-secret-value"), "the secret key must never be sent");
    }
}
