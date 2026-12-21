//! Opt-in, read-only HTTP endpoint on `127.0.0.1` (ADR 0050, brokspace/brok#728).
//!
//! For editor plugins that cannot start processes (Obsidian's `requestUrl`).
//! Served by `brok run` when `runtime.http.enabled` is set or `--http-port` is
//! given. Two routes, both read-only:
//!
//! - `GET /v1/status`: version, whether the workspace is initialized, its root.
//! - `POST /v1/search` with `{"query": "...", "limit": 8, "scope": "repository"}`:
//!   the JSON of `brok search --json`.
//!
//! Every request needs `Authorization: Bearer <token>` (the per-workspace
//! token from `brok daemon token`, compared in constant time). A request that
//! carries an `Origin` other than `app://obsidian.md` is refused, so a web page
//! the user visits cannot read the answer, and only that origin gets CORS
//! headers. The `Host` must name the loopback address (DNS rebinding). One
//! request per connection, with size limits and timeouts.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::cmd::scope::Scope;

/// The only origin that may call the endpoint from a browser context.
pub const ALLOWED_ORIGIN: &str = "app://obsidian.md";
/// Version of the HTTP API, reported by `/v1/status`.
pub const API_VERSION: u32 = 1;
/// Request line and headers.
const MAX_HEAD: usize = 8 * 1024;
/// Request body.
const MAX_BODY: usize = 16 * 1024;
/// Longest query accepted, in bytes.
const MAX_QUERY: usize = 2 * 1024;
/// Most results one search may ask for.
const MAX_LIMIT: usize = 100;
/// Time to send a whole request.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Time to answer one request (a search may wait for the embedding model).
const HANDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Requests handled at the same time.
const MAX_CONNECTIONS: usize = 8;

/// The bearer token of this workspace, created (owner-only) on first use.
pub fn token(workspace: &Workspace) -> Result<String> {
    let path = workspace.paths().http_token();
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim();
        if existing.len() >= 32 && existing.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(existing.to_owned());
        }
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    let token = hex::encode(bytes);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    write_private(&path, &token)?;
    Ok(token)
}

fn write_private(path: &Path, secret: &str) -> Result<()> {
    brok_core::fsutil::write_atomic(path, secret.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Equal in time that depends only on the lengths.
fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The address the endpoint binds: always the loopback address.
pub fn address(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Binds `127.0.0.1:<port>` and serves until `shutdown`. Returns the bound address.
pub async fn serve(workspace: Workspace, port: u16, shutdown: CancellationToken) -> Result<SocketAddr> {
    let token = token(&workspace)?;
    let listener = bind(address(port)).await?;
    let bound = listener.local_addr()?;
    let state = Arc::new(State { workspace, token, port: bound.port() });
    tokio::spawn(accept_loop(listener, state, shutdown));
    Ok(bound)
}

/// Binds `address`, refusing anything that is not a loopback address.
pub async fn bind(address: SocketAddr) -> Result<TcpListener> {
    if !address.ip().is_loopback() {
        bail!("the HTTP endpoint only listens on the loopback address, not {}", address.ip());
    }
    TcpListener::bind(address).await.with_context(|| format!("listening on {address}"))
}

struct State {
    workspace: Workspace,
    token: String,
    port: u16,
}

async fn accept_loop(listener: TcpListener, state: Arc<State>, shutdown: CancellationToken) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let accepted = tokio::select! {
            () = shutdown.cancelled() => return,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, peer)) = accepted else { continue };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
            let mut stream = stream;
            let _ = write_response(&mut stream, &busy(), None).await;
            continue;
        };
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(HANDLE_TIMEOUT, connection(stream, &state)).await;
        });
    }
}

/// One answer: status code and JSON body.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

fn error(status: u16, message: &str) -> Reply {
    Reply { status, body: json!({ "error": message }) }
}

fn busy() -> Reply {
    error(503, "too many requests at once")
}

/// What was read off the wire.
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

async fn connection(mut stream: TcpStream, state: &State) {
    let request = match tokio::time::timeout(READ_TIMEOUT, read_request(&mut stream)).await {
        Ok(Ok(request)) => request,
        Ok(Err(reply)) => {
            let _ = write_response(&mut stream, &reply, None).await;
            return;
        }
        Err(_) => {
            let _ = write_response(&mut stream, &error(408, "request timed out"), None).await;
            return;
        }
    };
    let origin = request.header("origin").map(str::to_owned);
    let reply = handle(state, &request).await;
    // CORS headers only for the one origin allowed, and only when it asked.
    let cors = origin.as_deref().filter(|o| *o == ALLOWED_ORIGIN);
    let _ = write_response(&mut stream, &reply, cors).await;
}

async fn read_request(stream: &mut TcpStream) -> std::result::Result<Request, Reply> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let (head_len, method, path, headers) = loop {
        let n = stream.read(&mut chunk).await.map_err(|_| error(400, "cannot read the request"))?;
        if n == 0 {
            return Err(error(400, "incomplete request"));
        }
        buffer.extend_from_slice(&chunk[..n]);
        let mut slots = [httparse::EMPTY_HEADER; 32];
        let mut parsed = httparse::Request::new(&mut slots);
        match parsed.parse(&buffer) {
            Ok(httparse::Status::Complete(len)) => {
                let headers = parsed
                    .headers
                    .iter()
                    .map(|h| (h.name.to_owned(), String::from_utf8_lossy(h.value).into_owned()))
                    .collect::<Vec<_>>();
                break (len, parsed.method.unwrap_or("").to_owned(), parsed.path.unwrap_or("").to_owned(), headers);
            }
            Ok(httparse::Status::Partial) if buffer.len() < MAX_HEAD => {}
            Ok(httparse::Status::Partial) => return Err(error(431, "request headers too large")),
            Err(_) => return Err(error(400, "malformed request")),
        }
    };
    if head_len > MAX_HEAD {
        return Err(error(431, "request headers too large"));
    }
    let mut request = Request { method, path, headers, body: Vec::new() };
    if request.header("transfer-encoding").is_some() {
        return Err(error(411, "send a Content-Length, not chunked data"));
    }
    let length = match request.header("content-length") {
        None => 0,
        Some(value) => value.trim().parse::<usize>().map_err(|_| error(400, "bad Content-Length"))?,
    };
    if length > MAX_BODY {
        return Err(error(413, "request body too large"));
    }
    let mut body = buffer.split_off(head_len);
    while body.len() < length {
        let n = stream.read(&mut chunk).await.map_err(|_| error(400, "cannot read the request"))?;
        if n == 0 {
            return Err(error(400, "incomplete request body"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    request.body = body;
    Ok(request)
}

/// Checks that apply to every request, in order: origin, host, token.
fn admit(state: &State, request: &Request) -> Option<Reply> {
    if let Some(origin) = request.header("origin")
        && origin != ALLOWED_ORIGIN
    {
        return Some(error(403, "origin not allowed"));
    }
    let host_ok = request.header("host").is_some_and(|host| {
        let host = host.trim();
        [format!("127.0.0.1:{}", state.port), format!("localhost:{}", state.port)]
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    });
    if !host_ok {
        return Some(error(403, "host not allowed"));
    }
    if request.method == "OPTIONS" {
        return None;
    }
    let presented = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer ").or_else(|| value.strip_prefix("bearer ")))
        .map(str::trim)
        .unwrap_or("");
    if !same(presented.as_bytes(), state.token.as_bytes()) {
        return Some(error(401, "missing or wrong token (see `brok daemon token`)"));
    }
    None
}

async fn handle(state: &State, request: &Request) -> Reply {
    if let Some(refused) = admit(state, request) {
        return refused;
    }
    let path = request.path.split('?').next().unwrap_or("");
    match (request.method.as_str(), path) {
        ("OPTIONS", "/v1/status" | "/v1/search") => Reply { status: 204, body: Value::Null },
        ("GET", "/v1/status") => Reply { status: 200, body: status(&state.workspace) },
        ("POST", "/v1/search") => search(&state.workspace, &request.body).await,
        (_, "/v1/status" | "/v1/search") => error(405, "method not allowed"),
        _ => error(404, "not found"),
    }
}

/// The body of `GET /v1/status`.
pub fn status(workspace: &Workspace) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "api": API_VERSION,
        "initialized": true,
        "workspace": workspace.root(),
    })
}

async fn search(workspace: &Workspace, body: &[u8]) -> Reply {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        query: String,
        limit: Option<usize>,
        scope: Option<String>,
    }
    let Ok(body) = serde_json::from_slice::<Body>(body) else {
        return error(400, "expected {\"query\": \"...\", \"limit\": 8, \"scope\": \"repository\"}");
    };
    let query = body.query.trim().to_owned();
    if query.is_empty() || query.len() > MAX_QUERY {
        return error(400, "the query must be 1 to 2048 bytes");
    }
    let scope = match body.scope.as_deref() {
        None | Some("repository") => Scope::Repository,
        Some("workspace") => Scope::Workspace,
        Some(_) => return error(400, "scope is `repository` or `workspace`"),
    };
    let limit = body.limit.unwrap_or(workspace.config().search.limit).clamp(1, MAX_LIMIT);
    let found = match crate::cmd::search::find(workspace, query, limit, None, scope).await {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "HTTP search failed");
            return error(500, "search failed (see `brok logs`)");
        }
    };
    match found.to_json(scope) {
        Ok(body) => Reply { status: 200, body },
        Err(_) => error(500, "search failed"),
    }
}

async fn write_response(stream: &mut TcpStream, reply: &Reply, cors: Option<&str>) -> std::io::Result<()> {
    let reason = match reply.status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let body = if reply.status == 204 { String::new() } else { reply.body.to_string() };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n",
        reply.status,
        body.len()
    );
    if reply.status == 401 {
        head.push_str("WWW-Authenticate: Bearer\r\n");
    }
    if let Some(origin) = cors {
        head.push_str(&format!(
            "Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Methods: GET, POST\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nVary: Origin\r\n"
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".brokspace/run")).unwrap();
        // No model: the search ranks by keywords and downloads nothing.
        std::fs::write(dir.path().join(".brokspace/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n").unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        (dir, workspace)
    }

    async fn send(addr: SocketAddr, raw: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        let status = out[9..12].parse().unwrap();
        (status, out)
    }

    async fn started() -> (tempfile::TempDir, Workspace, SocketAddr, String, CancellationToken) {
        let (dir, workspace) = workspace();
        let shutdown = CancellationToken::new();
        let addr = serve(workspace.clone(), 0, shutdown.clone()).await.unwrap();
        let token = token(&workspace).unwrap();
        (dir, workspace, addr, token, shutdown)
    }

    fn get(addr: SocketAddr, token: Option<&str>, origin: Option<&str>) -> String {
        let mut raw = format!("GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n", addr.port());
        if let Some(token) = token {
            raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if let Some(origin) = origin {
            raw.push_str(&format!("Origin: {origin}\r\n"));
        }
        raw + "\r\n"
    }

    #[tokio::test]
    async fn status_needs_the_token() {
        let (_dir, workspace, addr, token, _stop) = started().await;
        let (code, _) = send(addr, &get(addr, None, None)).await;
        assert_eq!(code, 401);
        let (code, _) = send(addr, &get(addr, Some("0".repeat(64).as_str()), None)).await;
        assert_eq!(code, 401);
        let (code, out) = send(addr, &get(addr, Some(&token), None)).await;
        assert_eq!(code, 200);
        assert!(out.contains(&format!("\"version\":\"{}\"", env!("CARGO_PKG_VERSION"))));
        assert!(out.contains("\"initialized\":true"));
        assert!(!out.contains("Access-Control-Allow-Origin"));
        let root = serde_json::to_string(&workspace.root()).unwrap();
        assert!(out.contains(&root));
    }

    #[tokio::test]
    async fn only_the_obsidian_origin_is_let_in() {
        let (_dir, _workspace, addr, token, _stop) = started().await;
        let (code, out) = send(addr, &get(addr, Some(&token), Some("https://evil.example"))).await;
        assert_eq!(code, 403);
        assert!(!out.contains("Access-Control-Allow-Origin"));
        let (code, out) = send(addr, &get(addr, Some(&token), Some(ALLOWED_ORIGIN))).await;
        assert_eq!(code, 200);
        assert!(out.contains("Access-Control-Allow-Origin: app://obsidian.md"));
    }

    #[tokio::test]
    async fn a_foreign_host_is_refused() {
        let (_dir, _workspace, addr, token, _stop) = started().await;
        let raw = format!("GET /v1/status HTTP/1.1\r\nHost: attacker.example\r\nAuthorization: Bearer {token}\r\n\r\n");
        assert_eq!(send(addr, &raw).await.0, 403);
    }

    #[tokio::test]
    async fn only_loopback_is_bound() {
        assert!(bind("0.0.0.0:0".parse().unwrap()).await.is_err());
        assert!(bind("192.168.1.10:0".parse().unwrap()).await.is_err());
        let listener = bind(address(0)).await.unwrap();
        assert!(listener.local_addr().unwrap().ip().is_loopback());
    }

    #[tokio::test]
    async fn large_or_bad_bodies_are_refused() {
        let (_dir, _workspace, addr, token, _stop) = started().await;
        let head = |len: usize| {
            format!(
                "POST /v1/search HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\nContent-Length: {len}\r\n\r\n",
                addr.port()
            )
        };
        assert_eq!(send(addr, &head(MAX_BODY + 1)).await.0, 413);
        let body = "{\"nope\":1}";
        assert_eq!(send(addr, &(head(body.len()) + body)).await.0, 400);
        let raw = format!(
            "DELETE /v1/search HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\n\r\n",
            addr.port()
        );
        assert_eq!(send(addr, &raw).await.0, 405);
    }

    #[tokio::test]
    async fn search_answers_with_the_json_of_brok_search() {
        let (_dir, workspace, addr, token, _stop) = started().await;
        let body = "{\"query\":\"anything\",\"limit\":3}";
        let raw = format!(
            "POST /v1/search HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            addr.port(),
            body.len()
        );
        let (code, out) = send(addr, &raw).await;
        assert_eq!(code, 200, "{out}");
        let json: Value = serde_json::from_str(out.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let cli = crate::cmd::search::find(&workspace, "anything".into(), 3, None, Scope::Repository)
            .await
            .unwrap()
            .to_json(Scope::Repository)
            .unwrap();
        assert_eq!(json, cli);
        assert!(json.get("hits").is_some_and(Value::is_array));
    }

    #[test]
    fn the_token_is_kept_and_private() {
        let (_dir, workspace) = workspace();
        let first = token(&workspace).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(token(&workspace).unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(workspace.paths().http_token()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"ab"));
    }
}
