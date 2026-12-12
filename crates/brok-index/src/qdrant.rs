//! A Qdrant server as a search replica of the local vectors (ADR 0026).
//!
//! The local built-in store stays complete and is the source of truth. The
//! server holds the vectors only, under opaque ids, to answer nearest-neighbour
//! searches. What leaves the machine is the vector, a point id derived from a
//! local random key and the chunk id, and a partition tag: never text, a path, a
//! symbol or a chunk id.
//!
//! The server is searched only when it has acknowledged the current local
//! state (see [`Replica::usable`]); otherwise, or when it fails, the local exact
//! search answers and a notice says why.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use brok_core::vector_server::{Connection, is_loopback};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Points in one upload or deletion request (the default request limit is 32 MB).
const BATCH: usize = 256;
/// How long a search waits for the server before the local search answers.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a write waits for the server to acknowledge a batch.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a failed server is left alone by a long-running process.
const COOLDOWN: Duration = Duration::from_secs(60);
/// Batches between two saves of what the server acknowledged.
const SAVE_EVERY: usize = 40;
/// Payload field holding the partition tag.
const TAG_FIELD: &str = "p";

/// What the server said about itself and this workspace's collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Health {
    /// The server answered its health check.
    pub reachable: bool,
    /// Server version, when it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The collection exists (`None` when that could not be asked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_exists: Option<bool>,
    /// Points in the collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub points: Option<u64>,
    /// Why it cannot be used, naming the variable and never its value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Health {
    /// Reachable, key accepted and nothing wrong.
    pub fn ok(&self) -> bool {
        self.reachable && self.error.is_none()
    }
}

/// A connection to the server of a [`Connection`].
pub struct Client {
    http: reqwest::Client,
    base: String,
    key: Option<String>,
    key_name: Option<String>,
    collection: String,
}

impl Client {
    /// Builds the client. Reads the key from the variable the connection names;
    /// the error names the variable, never the value.
    pub fn new(connection: &Connection) -> Result<Self> {
        Self::with_lookup(connection, &|name| std::env::var(name).ok())
    }

    /// Like [`Self::new`], reading variables through `lookup`.
    pub fn with_lookup(connection: &Connection, lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let key = match &connection.api_key_env {
            Some(name) => match lookup(name) {
                Some(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
                _ => bail!("the variable {name} is not set; it must hold the API key of the vector server"),
            },
            None => None,
        };
        // Redirects are never followed: the `api-key` header would go along.
        let mut http = reqwest::Client::builder()
            .user_agent(concat!("brok/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10));
        let url = url::Url::parse(&connection.url).context("the vector server address")?;
        if url.host_str().is_some_and(is_loopback) {
            http = http.no_proxy();
        }
        Ok(Self {
            http: http.build()?,
            base: connection.url.clone(),
            key,
            key_name: connection.api_key_env.clone(),
            collection: connection.collection.clone(),
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(StatusCode, Value)> {
        let mut request = self.http.request(method, format!("{}{path}", self.base)).timeout(timeout);
        if let Some(key) = &self.key {
            let mut value = reqwest::header::HeaderValue::from_str(key)
                .map_err(|_| anyhow!("the variable {} holds something that cannot be a key", self.key_name()))?;
            value.set_sensitive(true);
            request = request.header("api-key", value);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| self.transport(&e))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| self.transport(&e))?;
        let value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "text": text }));
        if status.is_redirection() {
            bail!("the server answered with a redirect, which brok does not follow (the key would go along)");
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            bail!(
                "the server refused the key in {}: check that the variable holds a valid, writable key",
                self.key_name()
            );
        }
        Ok((status, value))
    }

    fn key_name(&self) -> &str {
        self.key_name.as_deref().unwrap_or("(no key variable is set for this server)")
    }

    fn transport(&self, error: &reqwest::Error) -> anyhow::Error {
        let host = url::Url::parse(&self.base).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let why = if error.is_timeout() {
            "timed out"
        } else if error.is_connect() {
            "cannot connect"
        } else if error.is_builder() {
            "bad request"
        } else {
            "request failed"
        };
        anyhow!("vector server {host}: {why}")
    }

    fn failed(&self, what: &str, status: StatusCode, body: &Value) -> anyhow::Error {
        let detail = body["status"]["error"].as_str().or_else(|| body["text"].as_str()).unwrap_or_default();
        let detail: String = detail.chars().filter(|c| !c.is_control()).take(200).collect();
        anyhow!("vector server: {what} failed ({status}) {detail}")
    }

    /// Asks the server for its health and for this workspace's collection.
    pub async fn health(&self) -> Health {
        let mut health = Health { reachable: false, version: None, collection_exists: None, points: None, error: None };
        match self.call(Method::GET, "/healthz", None, SEARCH_TIMEOUT * 2).await {
            Ok((status, _)) if status.is_success() => health.reachable = true,
            Ok((status, _)) => {
                health.error = Some(format!("the health check answered {status}"));
                return health;
            }
            Err(e) => {
                health.error = Some(format!("{e:#}"));
                return health;
            }
        }
        let (about, collection) =
            tokio::join!(self.call(Method::GET, "/", None, SEARCH_TIMEOUT * 2), self.collection_info());
        if let Ok((status, body)) = about
            && status.is_success()
        {
            health.version = body["version"].as_str().map(str::to_owned);
        }
        match collection {
            Ok(Some(info)) => {
                health.collection_exists = Some(true);
                health.points = Some(info.points);
            }
            Ok(None) => health.collection_exists = Some(false),
            Err(e) => health.error = Some(format!("{e:#}")),
        }
        health
    }

    async fn collection_info(&self) -> Result<Option<CollectionInfo>> {
        let path = format!("/collections/{}", self.collection);
        let (status, body) = self.call(Method::GET, &path, None, SEARCH_TIMEOUT * 2).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(self.failed("reading the collection", status, &body));
        }
        let result = &body["result"];
        let dims = result["config"]["params"]["vectors"]["size"].as_u64();
        Ok(Some(CollectionInfo { points: result["points_count"].as_u64().unwrap_or(0), dims }))
    }

    /// Makes the collection (cosine, `float16`) when it is missing, and makes it
    /// again when it was made for vectors of other dimensions. Says whether it
    /// had to be made.
    async fn ensure_collection(&self, dims: usize) -> Result<bool> {
        let path = format!("/collections/{}", self.collection);
        match self.collection_info().await? {
            Some(info) if info.dims == Some(dims as u64) => return Ok(false),
            Some(_) => {
                let (status, body) = self.call(Method::DELETE, &path, None, WRITE_TIMEOUT).await?;
                if !status.is_success() {
                    return Err(self.failed("replacing the collection", status, &body));
                }
            }
            None => {}
        }
        let create = json!({ "vectors": { "size": dims, "distance": "Cosine", "datatype": "float16" } });
        let (status, body) = self.call(Method::PUT, &path, Some(&create), WRITE_TIMEOUT).await?;
        if !status.is_success() {
            return Err(self.failed("creating the collection", status, &body));
        }
        let index = json!({ "field_name": TAG_FIELD, "field_schema": "keyword" });
        let (status, body) =
            self.call(Method::PUT, &format!("{path}/index?wait=true"), Some(&index), WRITE_TIMEOUT).await?;
        if !status.is_success() {
            return Err(self.failed("indexing the partition tag", status, &body));
        }
        Ok(true)
    }

    async fn upsert(&self, points: &[(String, Vec<f32>)], tag: &str) -> Result<()> {
        let points: Vec<Value> = points
            .iter()
            .map(|(id, vector)| json!({ "id": id, "vector": vector, "payload": { TAG_FIELD: tag } }))
            .collect();
        let path = format!("/collections/{}/points?wait=true", self.collection);
        let (status, body) = self.call(Method::PUT, &path, Some(&json!({ "points": points })), WRITE_TIMEOUT).await?;
        if !status.is_success() {
            return Err(self.failed("uploading vectors", status, &body));
        }
        Ok(())
    }

    async fn delete_points(&self, ids: &[String]) -> Result<()> {
        let path = format!("/collections/{}/points/delete?wait=true", self.collection);
        let (status, body) = self.call(Method::POST, &path, Some(&json!({ "points": ids })), WRITE_TIMEOUT).await?;
        // A collection that is gone has nothing left to delete.
        if !status.is_success() && status != StatusCode::NOT_FOUND {
            return Err(self.failed("deleting vectors", status, &body));
        }
        Ok(())
    }

    async fn query(&self, vector: &[f32], k: usize, tag: &str) -> Result<Vec<(String, f32)>> {
        let body = json!({
            "query": vector,
            "limit": k,
            "filter": { "must": [{ "key": TAG_FIELD, "match": { "value": tag } }] },
            "with_payload": false,
            "with_vector": false,
        });
        let path = format!("/collections/{}/points/query", self.collection);
        let (status, answer) = self.call(Method::POST, &path, Some(&body), SEARCH_TIMEOUT).await?;
        if !status.is_success() {
            return Err(self.failed("searching", status, &answer));
        }
        let points =
            answer["result"]["points"].as_array().ok_or_else(|| anyhow!("vector server: unexpected answer"))?;
        Ok(points.iter().filter_map(|p| Some((p["id"].as_str()?.to_owned(), p["score"].as_f64()? as f32))).collect())
    }

    /// Deletes this workspace's collection, and with it every vector it sent.
    pub async fn delete_collection(&self) -> Result<()> {
        let path = format!("/collections/{}", self.collection);
        let (status, body) = self.call(Method::DELETE, &path, None, WRITE_TIMEOUT).await?;
        if !status.is_success() && status != StatusCode::NOT_FOUND {
            return Err(self.failed("deleting the collection", status, &body));
        }
        Ok(())
    }
}

struct CollectionInfo {
    points: u64,
    dims: Option<u64>,
}

/// What the server holds for one partition, as of the last upload.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    collection: String,
    dims: usize,
    /// The local state the server holds, when the last upload finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    /// Chunk ids with a point on the server, sorted.
    acked: Vec<String>,
}

/// Reads the vectors of some local chunks, by id.
pub type VectorReader<'a> = dyn Fn(&[String]) -> Vec<(String, Vec<f32>)> + Sync + 'a;

/// What an upload did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Points uploaded.
    pub uploaded: usize,
    /// Points deleted.
    pub deleted: usize,
}

/// The server's copy of one partition's vectors.
pub struct Replica {
    client: std::result::Result<Client, String>,
    connection: Connection,
    tag: String,
    state_path: PathBuf,
    state: State,
    /// Point id back to chunk id, for the chunks the server holds.
    by_point: OnceLock<HashMap<String, String>>,
    /// When the server last failed a search (a long-running process leaves it alone for a while).
    failed_at: Mutex<Option<Instant>>,
    /// Why the last search or upload did not use the server.
    notice: Mutex<Option<String>>,
}

impl Replica {
    /// Opens the replica of `partition` kept by `connection`; the record of what
    /// the server acknowledged is in `state_dir`.
    pub fn open(state_dir: &Path, partition: &str, connection: &Connection) -> Self {
        Self::open_with(state_dir, partition, connection, &|name| std::env::var(name).ok())
    }

    /// Like [`Self::open`], reading variables through `lookup`.
    pub fn open_with(
        state_dir: &Path,
        partition: &str,
        connection: &Connection,
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Self {
        let tag = partition_tag(connection, partition);
        let state_path = state_dir.join(format!("{tag}.json"));
        let state = std::fs::read(&state_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
            .filter(|state| state.collection == connection.collection)
            .unwrap_or_default();
        Self {
            client: Client::with_lookup(connection, lookup).map_err(|e| format!("{e:#}")),
            connection: connection.clone(),
            tag,
            state_path,
            state,
            by_point: OnceLock::new(),
            failed_at: Mutex::new(None),
            notice: Mutex::new(None),
        }
    }

    /// Why the server was not used the last time, if it was not.
    pub fn notice(&self) -> Option<String> {
        self.notice.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn set_notice(&self, text: Option<String>) {
        *self.notice.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = text;
    }

    /// Whether the server has acknowledged exactly the local state `fingerprint`.
    pub fn usable(&self, fingerprint: &str) -> bool {
        self.state.fingerprint.as_deref() == Some(fingerprint)
            && !self.state.acked.is_empty()
            && self.state.collection == self.connection.collection
    }

    /// The `k` nearest chunks on the server, as (chunk id, cosine similarity).
    /// `None` when the server is not used: not up to date, failing, or recently
    /// failed. The reason is in [`Self::notice`].
    pub async fn search(&self, fingerprint: &str, query: &[f32], k: usize) -> Option<Vec<(String, f32)>> {
        if !self.usable(fingerprint) {
            self.set_notice(Some("the vector server does not hold the current index yet; searching locally".into()));
            return None;
        }
        {
            let failed = self.failed_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if failed.is_some_and(|at| at.elapsed() < COOLDOWN) {
                return None;
            }
        }
        let client = match &self.client {
            Ok(client) => client,
            Err(e) => {
                self.set_notice(Some(format!("{e}; searching locally")));
                return None;
            }
        };
        match client.query(query, k, &self.tag).await {
            Ok(points) => {
                self.set_notice(None);
                let by_point = self.by_point();
                // A point the local store does not know is dropped before fusion.
                Some(points.into_iter().filter_map(|(id, score)| Some((by_point.get(&id)?.clone(), score))).collect())
            }
            Err(e) => {
                tracing::warn!("vector server search failed; searching locally: {e:#}");
                *self.failed_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
                self.set_notice(Some(format!("{e:#}; searching locally")));
                None
            }
        }
    }

    fn by_point(&self) -> &HashMap<String, String> {
        self.by_point.get_or_init(|| {
            self.state.acked.iter().map(|id| (point_id(&self.connection.point_key, id), id.clone())).collect()
        })
    }

    /// Brings the server to the local state: uploads the vectors it lacks and
    /// deletes the points of chunks that are gone. `ids` are the local chunks
    /// that have a vector and `vectors` reads some of them. Interrupted, it
    /// converges on the next run.
    pub async fn sync(
        &mut self,
        fingerprint: &str,
        dims: usize,
        ids: &[String],
        vectors: &VectorReader<'_>,
    ) -> Result<SyncReport> {
        let client = self.client.as_ref().map_err(|e| anyhow!("{e}"))?;
        if self.state.dims != dims && self.state.dims != 0 {
            // Another model or size: the points on the server are of no use.
            self.state.acked.clear();
        }
        let wanted: BTreeSet<&String> = ids.iter().collect();
        let held: BTreeSet<String> = self.state.acked.iter().cloned().collect();
        let to_delete: Vec<String> = held.iter().filter(|id| !wanted.contains(id)).cloned().collect();
        let to_upload: Vec<String> = ids.iter().filter(|id| !held.contains(*id)).cloned().collect();
        if to_delete.is_empty() && to_upload.is_empty() && self.state.dims == dims {
            self.state.fingerprint = Some(fingerprint.to_owned());
            self.save()?;
            return Ok(SyncReport::default());
        }
        let recreated = client.ensure_collection(dims).await?;
        if recreated {
            // Whatever it held went with the old collection.
            self.state.acked.clear();
        }
        let held: BTreeSet<String> = self.state.acked.iter().cloned().collect();
        let to_upload: Vec<String> = ids.iter().filter(|id| !held.contains(*id)).cloned().collect();
        self.state.dims = dims;
        self.state.collection = self.connection.collection.clone();
        // From here the server holds something other than the last state.
        self.state.fingerprint = None;

        let mut acked: BTreeSet<String> = held;
        let mut report = SyncReport::default();
        let key = self.connection.point_key.clone();
        let mut batches = 0usize;
        let mut outcome: Result<()> = Ok(());
        for batch in to_delete.chunks(BATCH) {
            let points: Vec<String> = batch.iter().map(|id| point_id(&key, id)).collect();
            if let Err(e) = client.delete_points(&points).await {
                outcome = Err(e);
                break;
            }
            for id in batch {
                acked.remove(id);
            }
            report.deleted += batch.len();
            batches += 1;
        }
        if outcome.is_ok() {
            for batch in to_upload.chunks(BATCH) {
                let points: Vec<(String, Vec<f32>)> =
                    vectors(batch).into_iter().map(|(id, vector)| (point_id(&key, &id), vector)).collect();
                if let Err(e) = client.upsert(&points, &self.tag).await {
                    outcome = Err(e);
                    break;
                }
                acked.extend(batch.iter().cloned());
                report.uploaded += batch.len();
                batches += 1;
                if batches.is_multiple_of(SAVE_EVERY) {
                    self.state.acked = acked.iter().cloned().collect();
                    self.save()?;
                }
            }
        }
        self.state.acked = acked.into_iter().collect();
        self.by_point = OnceLock::new();
        if outcome.is_ok() {
            self.state.fingerprint = Some(fingerprint.to_owned());
        }
        self.save()?;
        outcome.map(|()| report)
    }

    fn save(&self) -> Result<()> {
        if let Some(dir) = self.state_path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let json = serde_json::to_vec(&self.state)?;
        brok_core::fsutil::write_atomic(&self.state_path, &json)?;
        Ok(())
    }

    /// Deletes the collection on the server and forgets what it acknowledged, so
    /// the next upload sends everything again (no embedding is repeated).
    pub async fn reset_server(&mut self) -> Result<()> {
        let client = self.client.as_ref().map_err(|e| anyhow!("{e}"))?;
        client.delete_collection().await?;
        self.state = State::default();
        self.by_point = OnceLock::new();
        let _ = std::fs::remove_file(&self.state_path);
        Ok(())
    }

    /// Points this replica believes the server holds.
    pub fn held(&self) -> usize {
        self.state.acked.len()
    }

    /// Whether the server holds exactly the local state `fingerprint`.
    pub fn current(&self, fingerprint: &str) -> bool {
        self.state.fingerprint.as_deref() == Some(fingerprint)
    }
}

/// The id of the point of `chunk`: 128 bits of `SHA-256(key || chunk id)` in
/// UUID form. The chunk id is a hash of the path and the content, which would
/// let anyone reading the server test a guess; this is not.
pub fn point_id(key: &str, chunk: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    hasher.update([0]);
    hasher.update(chunk.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// A hash of the partition id, so a submodule's name is not sent in plain.
fn partition_tag(connection: &Connection, partition: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(connection.point_key.as_bytes());
    hasher.update(b"\0partition\0");
    hasher.update(partition.as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

#[cfg(test)]
pub(crate) mod tests;
