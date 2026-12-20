//! `brok.yml`: the workspace configuration.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CoreError, Result};
use crate::resources::{RuntimeConfig, ShardSandbox, Workers};
use crate::validation::ValidationConfig;

/// Where the JSON Schema of `brok.yml` is published (the repository's
/// default branch), for editors that validate YAML.
pub const SCHEMA_URL: &str = "https://raw.githubusercontent.com/brokspace/brok/staging/docs/brok.schema.json";

/// The JSON Schema of `brok.yml`, generated from [`BrokConfig`], with object
/// keys sorted so the output is stable whatever schemars features the build
/// turns on.
pub fn json_schema() -> serde_json::Value {
    fn sorted(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let map: BTreeMap<_, _> = map.into_iter().map(|(k, v)| (k, sorted(v))).collect();
                serde_json::Value::Object(map.into_iter().collect())
            }
            serde_json::Value::Array(items) => serde_json::Value::Array(items.into_iter().map(sorted).collect()),
            other => other,
        }
    }
    let mut schema =
        serde_json::to_value(schemars::schema_for!(BrokConfig)).expect("a schemars schema always serializes to JSON");
    if let Some(map) = schema.as_object_mut() {
        map.insert("$id".into(), SCHEMA_URL.into());
    }
    sorted(schema)
}

/// The commented template written by `brok init`.
pub const DEFAULT_TEMPLATE: &str = include_str!("../templates/brok.yml");

/// Current configuration schema version.
pub const CONFIG_VERSION: u32 = 1;

/// Root of `brok.yml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BrokConfig {
    /// Schema version.
    pub version: u32,
    /// Neither read nor write the user's global memories or Obsidian vault
    /// here (see [`crate::isolation`]). Absent when off.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub isolated: bool,
    /// Workspace topology.
    pub workspace: WorkspaceConfig,
    /// How much of the machine indexing may use. Absent while the default
    /// profile applies, so older versions still read the file.
    #[serde(skip_serializing_if = "RuntimeConfig::is_default")]
    pub runtime: RuntimeConfig,
    /// What gets indexed and how.
    pub index: IndexConfig,
    /// Local embedding model.
    pub embeddings: EmbeddingsConfig,
    /// Search tuning.
    pub search: SearchConfig,
    /// Context Packs (`brok pack`). Absent while the defaults apply.
    #[serde(skip_serializing_if = "PackConfig::is_default")]
    pub pack: PackConfig,
    /// Memories kept between sessions.
    pub memory: MemoryConfig,
    /// Quick Skills settings. Absent when they are the defaults.
    #[serde(skip_serializing_if = "SkillsConfig::is_default")]
    pub skills: SkillsConfig,
    /// Local usage metrics (`brok stats`).
    pub metrics: MetricsConfig,
    /// When `brok doctor` and `brok storage` warn about disk use. Absent
    /// while the defaults apply.
    #[serde(skip_serializing_if = "StorageConfig::is_default")]
    pub storage: StorageConfig,
    /// The project's checks, as profiles of commands. Absent without checks.
    #[serde(skip_serializing_if = "ValidationConfig::is_empty")]
    pub validation: ValidationConfig,
    /// `brok review` settings. Absent when they are the defaults.
    #[serde(skip_serializing_if = "ReviewConfig::is_default")]
    pub review: ReviewConfig,
    /// Debugging aids, all off by default. Absent when none is on.
    #[serde(skip_serializing_if = "DebugConfig::is_default")]
    pub debug: DebugConfig,
    /// What brok accepts from the Shard Hub. Absent while the defaults apply.
    #[serde(skip_serializing_if = "HubConfig::is_default")]
    pub hub: HubConfig,
    /// LLM routing (OpenAI-compatible providers).
    pub llm: LlmConfig,
    /// Index mirroring.
    pub sync: SyncConfig,
    /// Per-shard switches and settings, keyed by shard name.
    pub shards: BTreeMap<String, ShardEntry>,
    /// MCP integrations written into every coding agent's MCP file by `brok setup agents` (`brok integration add`).
    /// Names of variables and secrets only, never values. Absent when there is none.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub integrations: BTreeMap<String, crate::integrations::IntegrationEntry>,
}

impl Default for BrokConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            isolated: false,
            workspace: WorkspaceConfig::default(),
            runtime: RuntimeConfig::default(),
            index: IndexConfig::default(),
            embeddings: EmbeddingsConfig::default(),
            search: SearchConfig::default(),
            pack: PackConfig::default(),
            memory: MemoryConfig::default(),
            skills: SkillsConfig::default(),
            metrics: MetricsConfig::default(),
            storage: StorageConfig::default(),
            validation: ValidationConfig::default(),
            review: ReviewConfig::default(),
            debug: DebugConfig::default(),
            hub: HubConfig::default(),
            llm: LlmConfig::default(),
            sync: SyncConfig::default(),
            shards: BTreeMap::new(),
            integrations: BTreeMap::new(),
        }
    }
}

/// `debug:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DebugConfig {
    /// Write what brok does with shards to `audit/shards.jsonl` in the workspace state (`brok status` shows where)
    /// (see [`crate::activity`]).
    pub shard_log: bool,
}

impl DebugConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `hub:` section: which Shard Hub brok talks to and what `brok shard install namespace/name` accepts (ADR 0038, 0040).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HubConfig {
    /// The Shard Hub API, for example `https://hub.example.com/api/v1`. `--hub` and `BROK_HUB_URL` win over it. https
    /// only (http for this machine). A Hub named here is used for reading the catalog and installing; it never
    /// receives `BROK_HUB_TOKEN`, because a file in a repository must not be able to point your credentials elsewhere
    /// (a token stored by `brok hub login` is kept per Hub and goes only to that one). Never put a token here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Publisher namespaces whose packages may be installed from a registry other than GitHub Releases (npm, crates.io,
    /// PyPI, Maven Central, Go) although the Hub does not list them as verified and trusted. Empty by default: it is
    /// the explicit policy that lowers the rule for one publisher, never a switch for all of them.
    pub allow_unverified_publishers: Vec<String>,
    /// Whether `brok shard install` tells the Hub about a verified install, so it counts it and returns a receipt
    /// for one vote (Hub ADR 0025). On when not set; `false` turns it off, as `BROK_HUB_REPORT_INSTALLS=0` does. The
    /// report carries the package, the exact version and the client kind (`cli` or `editor`), nothing else. It never
    /// goes to a Hub named in `hub.url` here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_installs: Option<bool>,
}

impl HubConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `review:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    /// The code around a change that `brok review --report` looks up in the index.
    pub context: ReviewContextConfig,
    /// `brok review --report --with-model`.
    pub model: ReviewModelConfig,
}

/// `review.model:` section: the model analyzer (brokspace/brok#172).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewModelConfig {
    /// Seconds to wait for the whole answer; then the analyzer failed.
    pub timeout_secs: u64,
}

impl Default for ReviewModelConfig {
    fn default() -> Self {
        // A 7B model on a laptop CPU reads a 14,000 character prompt in minutes.
        Self { timeout_secs: 600 }
    }
}

impl ReviewConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `review.context:` section: the limits of the review context
/// (brokspace/brok#170).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewContextConfig {
    /// Changed symbols looked up.
    pub max_symbols: u32,
    /// Items in all.
    pub max_items: u32,
    /// Items per symbol.
    pub max_items_per_symbol: u32,
    /// Bytes of all the excerpts.
    pub max_bytes: u64,
    /// Time for the whole lookup, in milliseconds.
    pub max_ms: u64,
    /// Globs (relative to the workspace root) of files never used as context,
    /// on top of `index.exclude` and files that hold credentials.
    pub exclude: Vec<String>,
}

impl Default for ReviewContextConfig {
    fn default() -> Self {
        Self {
            max_symbols: 20,
            max_items: 40,
            max_items_per_symbol: 6,
            max_bytes: 32 * 1024,
            max_ms: 3_000,
            exclude: Vec::new(),
        }
    }
}

/// `workspace:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Index git submodules and nested git repositories as hot partitions.
    pub submodules: bool,
    /// Other workspaces this one depends on, keyed by name: their code and
    /// memories are searched too.
    pub links: BTreeMap<String, LinkConfig>,
    /// Meta Workspace: independent repositories coordinated by this
    /// workspace, keyed by id. Absent for a normal workspace.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, crate::members::MemberConfig>,
    /// Typed relationships between members.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relationships: Vec<crate::members::Relationship>,
    /// See the shards installed with `brok shard install --global` (skills, agent profiles, tools). `false` keeps
    /// this workspace to its own shards; an isolated workspace never sees global shards.
    #[serde(skip_serializing_if = "is_true")]
    pub global_shards: bool,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            submodules: true,
            links: BTreeMap::new(),
            members: BTreeMap::new(),
            relationships: Vec::new(),
            global_shards: true,
        }
    }
}

/// `workspace.links.<name>`: a workspace on disk (`path`) or a git
/// repository brok clones (`git`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LinkConfig {
    /// Directory of the workspace, absolute or relative to this workspace's root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Git URL, cloned into `links/<name>/src` of the workspace state (`~/.brokspace/workspaces/<id>/`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<String>,
    /// Branch of `git` (the remote's default branch when absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// What it is and how this workspace uses it (given to the LLM).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Search its memories too (its shared ones, and its private ones when it
    /// is a Brokspace workspace on this machine).
    #[serde(skip_serializing_if = "is_true")]
    pub memory: bool,
}

fn is_true(value: &bool) -> bool {
    *value
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self { path: None, git: None, branch: None, description: None, memory: true }
    }
}

impl LinkConfig {
    /// A link to a directory.
    pub fn local(path: impl Into<String>) -> Self {
        Self { path: Some(path.into()), ..Self::default() }
    }

    /// A link to a git repository.
    pub fn git(url: impl Into<String>, branch: Option<String>) -> Self {
        Self { git: Some(url.into()), branch, ..Self::default() }
    }
}

/// `metrics:` section. Metrics stay on this machine, in the workspace state (`metrics/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsConfig {
    /// Record timings and counts of searches, answers, indexing and errors.
    pub enabled: bool,
    /// Days of metrics kept; older months are deleted.
    pub retention_days: u32,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self { enabled: true, retention_days: 90 }
    }
}

/// `storage:` section: thresholds of the disk warnings shown by `brok doctor`
/// and `brok storage`. 0 turns a warning off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// Warn when this workspace keeps more than this many MiB (its state and
    /// shared memories; the shared embedding models are not counted).
    pub warn_above_mb: u64,
    /// Warn when `brok gc` could free more than this many MiB.
    pub warn_reclaimable_mb: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self { warn_above_mb: 5 * 1024, warn_reclaimable_mb: 1024 }
    }
}

impl StorageConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `skills:` section: Quick Skills settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsConfig {
    /// Where `brok skill export` writes Quick Skills, per code agent:
    /// `claude`, `agents`, `cursor`, `vscode`, `codex`, or the id of a custom
    /// agent (lowercase, dashes) mapped to its folder. A folder is relative
    /// to the workspace, absolute or `~/...`; one outside the workspace is
    /// used only after the user confirms it once on this machine. Agents
    /// left out use their known skills folder.
    pub export: BTreeMap<String, String>,
}

impl SkillsConfig {
    fn is_default(&self) -> bool {
        self.export.is_empty()
    }
}

/// `memory:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryConfig {
    /// Search memories and let tools save them.
    pub enabled: bool,
    /// Save editor chat sessions (the Brokspace chat in an editor) as memories.
    pub sessions: bool,
    /// Include the user's global memories, shared by every workspace.
    pub global: bool,
    /// An Obsidian vault used as one more memory store (the `obsidian` scope).
    pub obsidian: ObsidianConfig,
    /// Folders of the project whose architecture decision records `brok memory
    /// decisions` reads, relative to the workspace root. Absent reads
    /// `docs/adr`, `doc/adr` and `docs/decisions`; an empty list reads none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adr_folders: Option<Vec<String>>,
    /// Days after which a memory that was neither written nor checked is
    /// reported by `brok memory review`. Absent is 180; 0 turns it off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_after: Option<u32>,
}

impl MemoryConfig {
    /// The review period in days, `None` when it is off.
    pub fn review_after_days(&self) -> Option<u32> {
        Some(self.review_after.unwrap_or(crate::signals::REVIEW_AFTER_DAYS)).filter(|days| *days > 0)
    }
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sessions: true,
            global: true,
            obsidian: ObsidianConfig::default(),
            adr_folders: None,
            review_after: None,
        }
    }
}

/// `memory.obsidian:` section: an Obsidian vault as a memory store.
///
/// A vault is a plain folder, so a local vault and a vault synced by Obsidian
/// Sync, iCloud, Dropbox, OneDrive, Syncthing or git are all configured the
/// same way: with the folder the sync client keeps on this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ObsidianConfig {
    /// The vault folder (absolute, `~/...` or relative to the workspace).
    /// Unset: no vault. It must already exist; brok never creates it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    /// Folder inside the vault where brok reads and writes memories.
    pub folder: String,
    /// What search reads: only `folder`, or every note of the vault
    /// (read only; brok still writes nowhere but `folder`).
    pub search: ObsidianSearch,
    /// Folders or notes of the vault never searched in `vault` mode, relative
    /// to the vault (`Private`, `Journal/2024`, `*.excalidraw.md`).
    pub exclude: Vec<String>,
    /// How brok names the files of the notes it creates in `folder`.
    pub names: ObsidianNames,
    /// Never write into the vault: for a copy another tool keeps up to date,
    /// such as the mirror of a remote vault. Needs `search: vault`.
    pub read_only: bool,
}

/// How `memory.obsidian.names` names new notes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ObsidianNames {
    /// `20261122-use-redis.md`: the memory id.
    #[default]
    Id,
    /// `Use Redis.md`: the title, readable in Obsidian's graph and links.
    /// The id is kept in the note's properties.
    Title,
}

/// What `memory.obsidian.search` covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ObsidianSearch {
    /// Only the notes in `folder`.
    #[default]
    Folder,
    /// Every Markdown note of the vault, read only.
    Vault,
}

impl Default for ObsidianConfig {
    fn default() -> Self {
        Self {
            vault: None,
            folder: "Brokspace".into(),
            search: ObsidianSearch::Folder,
            exclude: Vec::new(),
            names: ObsidianNames::Id,
            read_only: false,
        }
    }
}

impl ObsidianConfig {
    /// Whether `folder` is a safe relative path inside the vault: no
    /// absolute path, no `..`, no hidden folder (Obsidian ignores those).
    pub fn folder_is_valid(&self) -> bool {
        let folder = self.folder.trim();
        !folder.is_empty()
            && !folder.starts_with(['/', '\\'])
            && !folder.contains(':')
            && folder.split(['/', '\\']).all(|part| !part.is_empty() && !part.starts_with('.'))
    }
}

/// `index:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct IndexConfig {
    /// Include globs.
    pub include: Vec<String>,
    /// Exclude globs.
    pub exclude: Vec<String>,
    /// Maximum file size in KiB.
    pub max_file_kb: u64,
    /// Maximum lines per chunk before an AST node is split.
    pub max_chunk_lines: usize,
    /// Chunk store backend.
    pub store: StoreBackend,
    /// Runs background indexing at low OS priority (brokspace/brok#425).
    pub low_priority: bool,
    /// Adapts indexing between batches to the machine (brokspace/brok#72):
    /// smaller batches and fewer workers when memory is short, other programs
    /// keep the CPU busy or the machine runs on battery, and a short pause when
    /// memory is nearly gone. `false`: the resource profile alone decides.
    #[serde(skip_serializing_if = "is_true")]
    pub adaptive: bool,
    /// Files read and chunked at the same time (`auto`: every core). Absent:
    /// the resource profile decides (brokspace/brok#72).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parallel_files: Option<Workers>,
    /// Bytes of files read and chunked before they are written (`0`: no
    /// limit). Absent: the resource profile decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_inflight_bytes: Option<u64>,
    /// Approximate vector index for large built-in stores (ADR 0029).
    pub ann: AnnMode,
    /// Chunks of a partition from which `ann: auto` builds and uses the index.
    pub ann_threshold: usize,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            include: vec!["**/*".into()],
            exclude: [
                "**/.git/**",
                "**/.brokspace/**",
                "**/target/**",
                "**/node_modules/**",
                "**/dist/**",
                "**/build/**",
                "**/*.lock",
                "**/pnpm-lock.yaml",
                "**/package-lock.json",
                "**/npm-shrinkwrap.json",
                "**/go.sum",
                "**/*.min.js",
            ]
            .map(String::from)
            .to_vec(),
            max_file_kb: 512,
            max_chunk_lines: 120,
            store: StoreBackend::Auto,
            low_priority: true,
            adaptive: true,
            max_parallel_files: None,
            max_inflight_bytes: None,
            ann: AnnMode::Auto,
            ann_threshold: 100_000,
        }
    }
}

/// Chunk store implementation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StoreBackend {
    /// Arrow IPC for new indexes. An existing LanceDB index is still opened
    /// when brok is built with the `lancedb` feature (ADR 0021).
    #[default]
    Auto,
    /// LanceDB (ANN vector index, scales to large workspaces).
    Lancedb,
    /// Memory-mapped Arrow IPC files with exact (flat) vector search.
    Arrow,
    /// The built-in store, plus a search replica of its vectors on a Qdrant
    /// server the user connected with `brok store connect` (ADR 0026). Without
    /// a connection it behaves as `arrow`; nothing leaves the machine.
    Qdrant,
}

/// Approximate vector index of the built-in store (ADR 0029).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnnMode {
    /// Build and use the index in partitions above `index.ann_threshold`
    /// chunks; smaller ones keep exact search.
    #[default]
    Auto,
    /// Exact search only. Index files already written are left unused.
    Off,
}

/// `embeddings:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingsConfig {
    /// Turn semantic search on or off.
    pub enabled: bool,
    /// Model id.
    pub model: String,
    /// Weights variant.
    pub variant: ModelVariant,
    /// Output dimensions (Matryoshka truncation).
    pub dimensions: usize,
    /// Execution device.
    pub device: Device,
    /// Texts per inference batch. On a CPU a batch costs memory without
    /// saving time (see docs/benchmarks.md); GPU builds may want more.
    /// Absent: 1, or what the resource profile says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<usize>,
    /// Threads of the model (`auto`: the machine's, at most 8). Absent: the
    /// resource profile decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<Workers>,
    /// Frees the model after this many seconds without use (`0`: never) and
    /// loads it again when needed. Absent: the resource profile decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unload_after_secs: Option<u64>,
    /// Loads the model when brok starts instead of when a text first needs
    /// it (ADR 0049). Absent: the resource profile decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preload: Option<bool>,
}

impl Default for EmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model: EmbeddingModel::LEGACY_DEFAULT.id().into(),
            variant: ModelVariant::Quantized,
            dimensions: 768,
            device: Device::Auto,
            batch_size: None,
            threads: None,
            unload_after_secs: None,
            preload: None,
        }
    }
}

/// The embedding models brok can run, and what each one needs (ADR 0048).
///
/// `embeddings.model` stays a string in `brok.yml` so a file written by a
/// newer brok still parses; [`EmbeddingModel::from_id`] tells which profile it
/// names. A `brok.yml` without the key keeps meaning
/// `nomic-embed-text-v1.5`, so upgrading brok never changes the model of an
/// existing index. New workspaces also get nomic; `qwen3-embedding-0.6b` is
/// opt-in (`brok init --model qwen3-embedding-0.6b`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingModel {
    /// `nomic-embed-text-v1.5`: BERT, mean pooling, task prefixes, 768 dims.
    NomicEmbedTextV1_5,
    /// `Qwen3-Embedding-0.6B`: decoder, last-token pooling, query
    /// instruction, 1024 dims truncated by Matryoshka to 768.
    Qwen3Embedding0_6B,
}

impl EmbeddingModel {
    /// Every supported model.
    pub const ALL: [Self; 2] = [Self::NomicEmbedTextV1_5, Self::Qwen3Embedding0_6B];
    /// The model of a `brok.yml` without `embeddings.model`.
    pub const LEGACY_DEFAULT: Self = Self::NomicEmbedTextV1_5;
    /// The model `brok init` writes into new workspaces.
    pub const NEW_WORKSPACE_DEFAULT: Self = Self::NomicEmbedTextV1_5;

    /// The id used in `brok.yml`, index manifests and sync snapshots.
    pub const fn id(self) -> &'static str {
        match self {
            Self::NomicEmbedTextV1_5 => "nomic-embed-text-v1.5",
            Self::Qwen3Embedding0_6B => "qwen3-embedding-0.6b",
        }
    }

    /// The profile `id` names (case-insensitive), `None` for an unknown model.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.id().eq_ignore_ascii_case(id.trim()))
    }

    /// Width of the model's output before Matryoshka truncation.
    pub const fn native_dims(self) -> usize {
        match self {
            Self::NomicEmbedTextV1_5 => 768,
            Self::Qwen3Embedding0_6B => 1024,
        }
    }

    /// Whether `dims` is a Matryoshka width the model was trained for.
    pub fn supports_dims(self, dims: usize) -> bool {
        match self {
            Self::NomicEmbedTextV1_5 => matches!(dims, 64 | 128 | 256 | 512 | 768),
            Self::Qwen3Embedding0_6B => (32..=1024).contains(&dims),
        }
    }

    /// The ids of every supported model, for error messages.
    pub fn supported() -> String {
        Self::ALL.map(Self::id).join(", ")
    }
}

impl EmbeddingsConfig {
    /// The profile `model` names, or an error saying which ids are valid.
    pub fn profile(&self) -> Result<EmbeddingModel, UnsupportedModel> {
        EmbeddingModel::from_id(&self.model).ok_or_else(|| UnsupportedModel(self.model.clone()))
    }
}

/// `embeddings.model` names a model this brok cannot run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unsupported embedding model `{0}` (supported: {supported})", supported = EmbeddingModel::supported())]
pub struct UnsupportedModel(pub String);

/// Model weights variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelVariant {
    /// int8 quantized weights.
    #[default]
    Quantized,
    /// fp32 weights.
    Full,
}

/// Inference device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    /// Best available accelerator, falling back to CPU.
    #[default]
    Auto,
    /// CPU only.
    Cpu,
    /// NVIDIA CUDA.
    Cuda,
    /// Apple CoreML.
    Coreml,
    /// Windows DirectML.
    Directml,
}

/// `search:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SearchConfig {
    /// Default number of hits.
    pub limit: usize,
    /// Weight applied to partitions other than the focused (hot) one.
    pub cold_weight: f32,
    /// Weight applied to results from linked workspaces.
    pub link_weight: f32,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self { limit: 8, cold_weight: 0.85, link_weight: 0.8 }
    }
}

/// `pack:` section: how `brok pack` picks code (ADR 0044).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PackConfig {
    /// `lexical` (default): the words and names of the task. `graph`: also
    /// the file graph of the repository (imports, test pairs, files changed
    /// together) and how often files changed lately, from local git history.
    pub engine: PackEngine,
    /// Installed Pocket Contexts (ADR 0045). Absent while none is turned off.
    #[serde(skip_serializing_if = "PackPocketsConfig::is_default")]
    pub pockets: PackPocketsConfig,
}

impl PackConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How `brok pack` picks code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PackEngine {
    /// Words and names of the task over the index.
    #[default]
    Lexical,
    /// The lexical lookup, then a walk of the file graph and recent history.
    Graph,
}

impl PackEngine {
    /// The name as written in `brok.yml`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Lexical => "lexical",
            Self::Graph => "graph",
        }
    }
}

/// `pack.pockets:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PackPocketsConfig {
    /// Installed pockets that never enter a pack or a search, as `<shard>/<pocket>`. An installed pocket is used
    /// otherwise whenever its `applies_to` matches the workspace.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<String>,
}

impl PackPocketsConfig {
    fn is_default(&self) -> bool {
        self.disabled.is_empty()
    }
}

/// `llm:` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    /// Provider used when none is requested.
    pub default: String,
    /// Providers keyed by name.
    pub providers: BTreeMap<String, LlmProvider>,
    /// Providers on this machine that answer, in this order, when another one
    /// is out of quota or rate limited, cannot be reached or does not respond
    /// in time. One name or a list. Unset: no switching.
    #[serde(deserialize_with = "one_or_many", serialize_with = "one_or_list", skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Option<OneOrMany>")]
    pub fallback: Vec<String>,
    /// Roles a model workflow can ask for, each naming a provider of
    /// `providers` (ADR 0022). A role that is not set uses `default`.
    /// `shard:<name>` names the model that answers the questions of one shard.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, String>,
}

/// `llm.fallback` as written: one provider name, or the names in order.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged, expecting = "llm.fallback must be a provider name or a list of provider names")]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Vec<String>, D::Error> {
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        None => Vec::new(),
        Some(OneOrMany::One(name)) => vec![name],
        Some(OneOrMany::Many(names)) => names,
    })
}

/// One name is written as before, so older versions of brok still read it.
fn one_or_list<S: serde::Serializer>(names: &[String], serializer: S) -> std::result::Result<S::Ok, S::Error> {
    match names {
        [name] => serializer.serialize_str(name),
        names => names.serialize(serializer),
    }
}

/// The workflow roles `llm.roles` accepts, besides `shard:<name>`.
pub const LLM_ROLES: [&str; 4] = ["primary", "planner", "reviewer", "synthesizer"];

/// Starts the `llm.roles` key naming the model that answers one shard.
pub const SHARD_ROLE_PREFIX: &str = "shard:";

/// The `llm.roles` key of the shard called `shard`.
pub fn shard_role(shard: &str) -> String {
    format!("{SHARD_ROLE_PREFIX}{shard}")
}

fn is_llm_role(role: &str) -> bool {
    // The shard need not be installed: a repository may name one you add later.
    LLM_ROLES.contains(&role) || role.strip_prefix(SHARD_ROLE_PREFIX).is_some_and(brok_sdk::manifest::is_valid_name)
}

impl Default for LlmConfig {
    fn default() -> Self {
        let ollama = LlmProvider::openai("http://localhost:11434/v1", "qwen2.5-coder:7b");
        Self {
            default: "ollama".into(),
            providers: BTreeMap::from([("ollama".into(), ollama)]),
            fallback: Vec::new(),
            roles: BTreeMap::new(),
        }
    }
}

/// How brok reaches a provider's model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// An OpenAI-compatible chat completions endpoint (`base_url`).
    #[default]
    Openai,
    /// An installed agent CLI (Claude Code, Codex, Gemini CLI, ...) run as a
    /// subprocess. The CLI handles its own login; brok never reads its
    /// credential files.
    Cli,
}

impl ProviderKind {
    fn is_openai(&self) -> bool {
        *self == Self::Openai
    }
}

/// A model provider: an OpenAI-compatible chat completions endpoint, or an
/// agent CLI run as a subprocess (`kind: cli`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LlmProvider {
    /// How the model is reached. Default: `openai`.
    #[serde(default, skip_serializing_if = "ProviderKind::is_openai")]
    pub kind: ProviderKind,
    /// Base URL, up to and including `/v1`. Required for `kind: openai`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// Model name.
    pub model: String,
    /// Environment variable holding the API key (never the key itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Name of the secret in the local store (`brok secret set <name>`)
    /// holding the API key, for when `api_key_env` is unset. Never the key.
    /// brok-agent receives it once `brok secret grant <name> --to brok-agent`
    /// allows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_secret: Option<String>,
    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Completion token limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Estimated tokens a prompt for this model may use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<usize>,
    /// `kind: cli`: which agent CLI (`claude`, `codex`, `gemini`, `qwen`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// `kind: cli`: the CLI's executable when it is not on `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `kind: cli`: extra arguments placed before brok's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl LlmProvider {
    /// An OpenAI-compatible provider at `base_url`.
    pub fn openai(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: ProviderKind::Openai,
            base_url: base_url.into(),
            model: model.into(),
            api_key_env: None,
            api_key_secret: None,
            temperature: None,
            max_tokens: None,
            max_input_tokens: None,
            command: None,
            path: None,
            args: Vec::new(),
        }
    }

    /// Whether this provider is an agent CLI run as a subprocess.
    pub fn is_cli(&self) -> bool {
        self.kind == ProviderKind::Cli
    }

    /// What the user agrees to before brok uses this provider: the server
    /// address, or for an agent CLI the full command line brok would start.
    /// The model is not part of it ([`Self::cli_model_problem`] keeps it from
    /// being anything but a name).
    pub fn endpoint(&self) -> String {
        match self.kind {
            ProviderKind::Openai => self.base_url.clone(),
            ProviderKind::Cli => {
                let command = self.command.as_deref().unwrap_or_default();
                // `path` may be a folder, from which `command` picks the
                // program: unless the path is named after the command, the
                // command is part of what is agreed to.
                let mut line = match self.path.as_deref() {
                    None => format!("cli:{command}"),
                    Some(path) if std::path::Path::new(path).file_stem().is_some_and(|stem| stem == command) => {
                        format!("cli:{path}")
                    }
                    Some(path) => format!("cli:{command}:{path}"),
                };
                for arg in &self.args {
                    line.push(' ');
                    // Quoted, so one argument never reads as several.
                    if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '"') {
                        line.push_str(&format!("{arg:?}"));
                    } else {
                        line.push_str(arg);
                    }
                }
                line
            }
        }
    }

    /// Why `model` cannot go on the command line of an agent CLI, if it
    /// cannot. It comes from `brok.yml`, which `brok trust` does not approve
    /// it in: a name that starts with `-` would add an option to the CLI.
    pub fn cli_model_problem(&self) -> Option<&'static str> {
        let model = self.model.trim();
        if model.starts_with('-') {
            Some("model must not start with `-`: the agent CLI could read it as an option")
        } else if model.chars().any(char::is_control) {
            Some("model must not hold control characters")
        } else {
            None
        }
    }

    /// Whether the variable of `api_key_env` is unset or empty. A provider
    /// that names only `api_key_secret` counts as missing its key here: this
    /// reads only the environment, never the secret store or the grants
    /// (brok-cli checks those, see `local_llm::missing_key`).
    pub fn key_missing(&self) -> bool {
        match &self.api_key_env {
            Some(var) => std::env::var_os(var).is_none_or(|v| v.is_empty()),
            None => self.api_key_secret.is_some(),
        }
    }

    /// Whether the model server is on this machine (a loopback address). The
    /// URL is read the way the request will be sent.
    pub fn runs_here(&self) -> bool {
        url::Url::parse(&self.base_url).ok().is_some_and(|url| {
            let host = url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
            host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        })
    }
}

/// Agent CLIs `kind: cli` knows how to run.
pub const AGENT_CLIS: [&str; 4] = ["claude", "codex", "gemini", "qwen"];

/// What is wrong with the provider `name`, if anything.
fn provider_errors(name: &str, provider: &LlmProvider) -> Vec<String> {
    let mut errors = Vec::new();
    match provider.kind {
        ProviderKind::Openai => {
            if provider.base_url.trim().is_empty() {
                errors.push(format!("llm.providers.{name}: base_url is required"));
            }
            if provider.command.is_some() || provider.path.is_some() || !provider.args.is_empty() {
                errors.push(format!("llm.providers.{name}: command, path and args need `kind: cli`"));
            }
        }
        ProviderKind::Cli => {
            match provider.command.as_deref() {
                Some(command) if AGENT_CLIS.contains(&command) => {}
                Some(command) => errors.push(format!(
                    "llm.providers.{name}: command `{command}` is not a known agent CLI (use one of: {})",
                    AGENT_CLIS.join(", ")
                )),
                None => errors.push(format!(
                    "llm.providers.{name}: `kind: cli` needs command (one of: {})",
                    AGENT_CLIS.join(", ")
                )),
            }
            if !provider.base_url.is_empty() || provider.api_key_env.is_some() || provider.api_key_secret.is_some() {
                errors.push(format!(
                    "llm.providers.{name}: an agent CLI handles its own login: remove base_url, api_key_env and api_key_secret"
                ));
            }
            // A relative path would be read against wherever brok runs, and
            // `brok trust` approves the path as written.
            if provider.path.as_deref().is_some_and(|path| !std::path::Path::new(path).is_absolute()) {
                errors.push(format!("llm.providers.{name}: path must be absolute"));
            }
            if let Some(problem) = provider.cli_model_problem() {
                errors.push(format!("llm.providers.{name}: {problem}"));
            }
        }
    }
    errors
}

/// `sync:` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SyncConfig {
    /// Where the index is mirrored.
    pub backend: SyncBackend,
    /// Object storage settings (S3, R2, MinIO).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteStore>,
}

/// Index mirroring backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SyncBackend {
    /// Local only.
    #[default]
    None,
    /// AWS S3.
    S3,
    /// Cloudflare R2.
    R2,
    /// MinIO or any S3-compatible server.
    Minio,
    /// Commit the index through Git LFS.
    GitLfs,
}

impl SyncBackend {
    /// Whether the backend stores data in an object store.
    pub fn is_object_store(self) -> bool {
        matches!(self, Self::S3 | Self::R2 | Self::Minio)
    }
}

/// Object storage coordinates. Credentials are read from environment
/// variables at runtime and never stored in the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteStore {
    /// Bucket name.
    pub bucket: String,
    /// Key prefix inside the bucket.
    #[serde(default = "default_prefix")]
    pub prefix: String,
    /// Region (S3) or `auto` (R2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Custom endpoint (R2, MinIO).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Variable holding the access key id.
    #[serde(default = "default_access_key_env")]
    pub access_key_env: String,
    /// Variable holding the secret access key.
    #[serde(default = "default_secret_key_env")]
    pub secret_key_env: String,
    /// Variable holding a session token, for temporary credentials (STS, CI
    /// identity federation). Optional: unset means long-lived keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token_env: Option<String>,
    /// Name of this workspace in the bucket (`workspaces/<name>/`). Everyone
    /// who shares an index uses the same name: it is committed in `brok.yml`.
    /// Unset means the id of this clone, which only this machine knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

impl RemoteStore {
    /// Whether `name` can name a workspace in the bucket: lowercase letters,
    /// digits, `-` and `_`, 3 to 64 characters, starting with a letter or digit.
    pub fn is_workspace_name(name: &str) -> bool {
        (3..=64).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    }

    /// Whether `name` can name an environment variable.
    pub fn is_env_name(name: &str) -> bool {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
}

fn default_prefix() -> String {
    "brokspace".into()
}
fn default_access_key_env() -> String {
    "AWS_ACCESS_KEY_ID".into()
}
fn default_secret_key_env() -> String {
    "AWS_SECRET_ACCESS_KEY".into()
}

/// `shards.<name>` entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ShardEntry {
    /// Whether `brok run` starts the shard.
    pub enabled: bool,
    /// Free-form settings handed to the shard on connect.
    #[serde(skip_serializing_if = "Value::is_null")]
    pub settings: Value,
    /// Overrides `runtime.shard_sandbox` for this shard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<ShardSandbox>,
}

impl Default for ShardEntry {
    fn default() -> Self {
        Self { enabled: true, settings: Value::Null, sandbox: None }
    }
}

impl BrokConfig {
    /// Parses YAML text and validates it.
    pub fn from_yaml(text: &str) -> Result<Self> {
        let config: Self = serde_yaml_ng::from_str(text).map_err(|e| CoreError::Config(e.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Loads and validates a config file.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
        Self::from_yaml(&text).map_err(|e| match e {
            CoreError::Config(msg) => CoreError::Config(format!("{}: {msg}", path.display())),
            other => other,
        })
    }

    /// Writes the config as YAML while preserving the existing file's comments,
    /// formatting, and key order.
    pub fn save(&self, path: &Path) -> Result<()> {
        let yaml = serde_yaml_ng::to_string(self).map_err(|e| CoreError::Config(e.to_string()))?;
        let existing = match std::fs::read_to_string(path) {
            Ok(existing) => existing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DEFAULT_TEMPLATE.to_owned(),
            Err(error) => return Err(CoreError::io(path, error)),
        };
        let merged = merge_yaml(&existing, &yaml);
        let merged = match Self::from_yaml(&merged) {
            Ok(parsed) if parsed == *self => merged,
            _ => yaml,
        };
        crate::fsutil::write_atomic(path, merged.as_bytes())
    }

    /// Semantic checks that serde cannot express.
    pub fn validate(&self) -> Result<()> {
        let mut errors = Vec::new();
        if self.version != CONFIG_VERSION {
            errors.push(format!("unsupported version {} (expected {CONFIG_VERSION})", self.version));
        }
        if !self.llm.providers.is_empty() && !self.llm.providers.contains_key(&self.llm.default) {
            errors.push(format!("llm.default `{}` is not listed in llm.providers", self.llm.default));
        }
        for (name, provider) in &self.llm.providers {
            errors.extend(provider_errors(name, provider));
        }
        for (position, fallback) in self.llm.fallback.iter().enumerate() {
            if self.llm.fallback[..position].contains(fallback) {
                errors.push(format!("llm.fallback lists `{fallback}` more than once"));
                continue;
            }
            match self.llm.providers.get(fallback) {
                None => errors.push(format!("llm.fallback `{fallback}` is not listed in llm.providers")),
                Some(provider) if !provider.runs_here() => errors.push(format!(
                    "llm.fallback `{fallback}` must run on this machine (a localhost address): brok does not send a \
                     question to another hosted provider on its own"
                )),
                Some(_) => {}
            }
        }
        for (role, provider) in &self.llm.roles {
            if !is_llm_role(role) {
                errors.push(format!(
                    "llm.roles.{role} is not a role (use one of: {}, or {SHARD_ROLE_PREFIX}<shard name>)",
                    LLM_ROLES.join(", ")
                ));
            } else if !self.llm.providers.contains_key(provider) {
                errors.push(format!("llm.roles.{role} `{provider}` is not listed in llm.providers"));
            }
        }
        for (name, provider) in &self.llm.providers {
            if provider.api_key_secret.as_deref().is_some_and(|secret| !crate::secrets::valid_name(secret)) {
                errors.push(format!(
                    "llm.providers.{name}.api_key_secret must be 1 to 128 letters, digits, `_`, `-` or `.`"
                ));
            }
        }
        if self.llm.providers.values().any(|p| p.max_input_tokens == Some(0)) {
            errors.push("llm.providers.<name>.max_input_tokens must be greater than zero".into());
        }
        if ![64, 128, 256, 512, 768].contains(&self.embeddings.dimensions) {
            errors.push("embeddings.dimensions must be one of 64, 128, 256, 512, 768".into());
        }
        errors.extend(self.runtime.telemetry.otlp.problems());
        if self.embeddings.batch_size == Some(0) {
            errors.push("embeddings.batch_size must be greater than zero".into());
        }
        if self.embeddings.threads.and_then(Workers::count) == Some(0) {
            errors.push("embeddings.threads must be `auto` or at least 1".into());
        }
        if self.index.max_parallel_files.and_then(Workers::count) == Some(0) {
            errors.push("index.max_parallel_files must be `auto` or at least 1".into());
        }
        if self.index.max_chunk_lines < 10 {
            errors.push("index.max_chunk_lines must be at least 10".into());
        }
        if !(0.0..=1.0).contains(&self.search.cold_weight) {
            errors.push("search.cold_weight must be between 0 and 1".into());
        }
        if !(0.0..=1.0).contains(&self.search.link_weight) {
            errors.push("search.link_weight must be between 0 and 1".into());
        }
        if !(1..=3650).contains(&self.metrics.retention_days) {
            errors.push("metrics.retention_days must be between 1 and 3650".into());
        }
        if self.memory.review_after.is_some_and(|days| days > 36_500) {
            errors.push("memory.review_after is a number of days, at most 36500 (0 turns it off)".into());
        }
        for (name, link) in &self.workspace.links {
            if !is_link_name(name) {
                errors.push(format!(
                    "workspace.links: `{name}` is not a valid name (letters, digits, `-`, `_` and `.`, not starting with `.`)"
                ));
            }
            match (&link.path, &link.git) {
                (Some(_), Some(_)) => errors.push(format!("workspace.links.{name}: set `path` or `git`, not both")),
                (None, None) => errors.push(format!("workspace.links.{name}: `path` or `git` is required")),
                (Some(_), None) if link.branch.is_some() => {
                    errors.push(format!("workspace.links.{name}: `branch` only applies to `git` links"));
                }
                _ => {}
            }
        }
        errors.extend(crate::members::validate(&self.workspace.members, &self.workspace.relationships));
        errors.extend(crate::validation::validate(&self.validation));
        errors.extend(crate::integrations::validate(&self.integrations));
        if let Some(vault) = &self.memory.obsidian.vault {
            if vault.trim().is_empty() {
                errors.push("memory.obsidian.vault must not be empty (remove it to turn the vault off)".into());
            }
            if self
                .memory
                .obsidian
                .exclude
                .iter()
                .any(|e| e.trim().is_empty() || e.contains("..") || e.starts_with(['/', '\\']))
            {
                errors
                    .push("memory.obsidian.exclude entries must be relative to the vault (no `..`, not empty)".into());
            }
            if self.memory.obsidian.read_only && self.memory.obsidian.search != ObsidianSearch::Vault {
                errors.push(
                    "memory.obsidian.read_only needs memory.obsidian.search: vault (there is nothing else to read)"
                        .into(),
                );
            }
            if !self.memory.obsidian.folder_is_valid() {
                errors.push(
                    "memory.obsidian.folder must be a relative folder inside the vault (no `..`, no hidden folders)"
                        .into(),
                );
            }
        }
        if self.sync.backend.is_object_store() && self.sync.remote.is_none() {
            errors.push("sync.remote is required for object storage backends (run `brok setup`)".into());
        }
        if let Some(remote) = &self.sync.remote {
            // Credentials are only ever named here, never held: a value that is not
            // a variable name is most likely a key pasted by mistake, so it is
            // refused without being echoed.
            for (key, value) in [
                ("access_key_env", Some(&remote.access_key_env)),
                ("secret_key_env", Some(&remote.secret_key_env)),
                ("session_token_env", remote.session_token_env.as_ref()),
            ] {
                if value.is_some_and(|name| !RemoteStore::is_env_name(name)) {
                    errors.push(format!(
                        "sync.remote.{key} must be the NAME of an environment variable, not a credential"
                    ));
                }
            }
            if remote.workspace.as_deref().is_some_and(|name| !RemoteStore::is_workspace_name(name)) {
                errors.push("sync.remote.workspace must be 3 to 64 lowercase letters, digits, `-` or `_`".into());
            }
            if remote.bucket.trim().is_empty() {
                errors.push("sync.remote.bucket is empty".into());
            }
            if remote.prefix.split('/').any(|part| part == "..") || remote.prefix.contains('\\') {
                errors.push("sync.remote.prefix must not contain `..` or backslashes".into());
            }
            if remote.endpoint.as_deref().is_some_and(|endpoint| endpoint.contains('@')) {
                errors.push("sync.remote.endpoint must not contain credentials (user@host)".into());
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(CoreError::Config(errors.join("; "))) }
    }

    /// Whether a shard is enabled (shards absent from the file are enabled).
    pub fn shard_enabled(&self, name: &str) -> bool {
        self.shards.get(name).is_none_or(|entry| entry.enabled)
    }

    /// Whether the operating system enforces the file system and network
    /// permissions of the shard `name`: its own `sandbox`, else
    /// `runtime.shard_sandbox`.
    pub fn shard_sandbox(&self, name: &str) -> ShardSandbox {
        self.shards.get(name).and_then(|entry| entry.sandbox).unwrap_or(self.runtime.shard_sandbox)
    }

    /// Settings of a shard (`null` when absent).
    pub fn shard_settings(&self, name: &str) -> Value {
        self.shards.get(name).map(|entry| entry.settings.clone()).unwrap_or(Value::Null)
    }
}

/// Whether `name` can name a link (it becomes a directory name).
pub fn is_link_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A block-style YAML key and its location in the source lines.
struct KeyLine {
    path: Vec<String>,
    index: usize,
    indent: usize,
    has_children: bool,
}

/// Merges serde's block-style YAML into an existing block-style document.
/// Hand-written block lists nested under their keys are supported; flow-style
/// mappings and unusual YAML constructs fall back to serialization in `save`.
fn merge_yaml(existing: &str, serialized: &str) -> String {
    let desired_lines: Vec<String> = serialized.lines().map(str::to_owned).collect();
    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    let desired_keys = key_lines(&desired_lines);
    let desired_paths: std::collections::BTreeSet<Vec<String>> =
        desired_keys.iter().map(|key| key.path.clone()).collect();

    let mut obsolete: Vec<KeyLine> =
        key_lines(&lines).into_iter().filter(|key| !desired_paths.contains(&key.path)).collect();
    obsolete.sort_by_key(|key| std::cmp::Reverse(key.index));
    let obsolete_paths: std::collections::BTreeSet<Vec<String>> = obsolete.iter().map(|key| key.path.clone()).collect();
    obsolete.retain(|key| !(1..key.path.len()).any(|length| obsolete_paths.contains(&key.path[..length])));
    for key in obsolete {
        let end = block_end(&lines, &key);
        lines.drain(key.index..end);
    }

    for desired in desired_keys {
        let current_keys = key_lines(&lines);
        let desired_descendants = key_lines(&desired_lines)
            .iter()
            .any(|key| key.path.len() > desired.path.len() && key.path.starts_with(&desired.path));
        if let Some(current) = current_keys.iter().find(|key| key.path == desired.path) {
            if desired_descendants {
                if !current.has_children {
                    let desired_header = &desired_lines[desired.index];
                    lines[current.index] = replace_yaml_value(&lines[current.index], desired_header);
                }
            } else {
                let desired_block = yaml_block(&desired_lines, desired.index, desired.indent);
                let current_end = block_end(&lines, current);
                let delta = current.indent as isize - desired.indent as isize;
                let mut replacement = reindent_block(&desired_block, delta);
                preserve_block_comments(&lines[current.index..current_end], &mut replacement);
                lines.splice(current.index..current_end, replacement);
            }
            continue;
        }

        let mut block = yaml_block(&desired_lines, desired.index, desired.indent);
        let parent_path = desired.path[..desired.path.len().saturating_sub(1)].to_vec();
        let insertion = if parent_path.is_empty() {
            let mut index = lines.len();
            if index > 0 && !lines[index - 1].trim().is_empty() {
                lines.insert(index, String::new());
                index += 1;
            }
            index
        } else {
            let Some(parent) = current_keys.iter().find(|key| key.path == parent_path) else {
                continue;
            };
            if !parent.has_children {
                lines[parent.index] = replace_yaml_value(&lines[parent.index], "");
            }
            let refreshed = key_lines(&lines);
            let Some(parent) = refreshed.iter().find(|key| key.path == parent_path) else {
                continue;
            };
            let child_indent = refreshed
                .iter()
                .filter(|key| {
                    key.path.len() > parent_path.len()
                        && key.path.starts_with(&parent_path)
                        && key.indent > parent.indent
                })
                .map(|key| key.indent)
                .min()
                .unwrap_or(parent.indent + 2);
            let desired_indent = desired.indent;
            let delta = child_indent as isize - desired_indent as isize;
            block = reindent_block(&block, delta);
            insertion_index(&lines, parent)
        };
        lines.splice(insertion..insertion, block);
    }

    let line_ending = if existing.contains("\r\n") { "\r\n" } else { "\n" };
    let mut output = lines.join(line_ending);
    output.push_str(line_ending);
    output
}

fn key_lines(lines: &[String]) -> Vec<KeyLine> {
    let mut locator = Locator::default();
    let mut keys = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        let Some(Located::Key(path)) = locator.locate(line) else {
            continue;
        };
        let indent = line.len() - line.trim_start().len();
        let has_children = lines[index + 1..]
            .iter()
            .find_map(|next| {
                let trimmed = next.trim_start();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    return None;
                }
                let next_indent = next.len() - trimmed.len();
                Some(next_indent > indent || (trimmed.starts_with('-') && next_indent >= indent))
            })
            .unwrap_or(false);
        keys.push(KeyLine { path, index, indent, has_children });
    }
    keys
}

fn yaml_block(lines: &[String], start: usize, indent: usize) -> Vec<String> {
    let mut end = start + 1;
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let line_indent = line.len() - trimmed.len();
        if line_indent <= indent && !(trimmed.starts_with('-') && line_indent >= indent) {
            break;
        }
        end = index + 1;
    }
    lines[start..end].to_vec()
}

/// Finds the end of a key's indented block, including its indented comments.
fn block_end(lines: &[String], key: &KeyLine) -> usize {
    let mut end = key.index + 1;
    for (index, line) in lines.iter().enumerate().skip(key.index + 1) {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            if indent > key.indent {
                end = index + 1;
                continue;
            }
            break;
        }
        if indent <= key.indent && !(trimmed.starts_with('-') && indent >= key.indent) {
            break;
        }
        end = index + 1;
    }
    end
}

fn reindent_block(block: &[String], delta: isize) -> Vec<String> {
    block
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                return String::new();
            }
            let indent = line.len() - line.trim_start().len();
            let adjusted = (indent as isize + delta).max(0) as usize;
            format!("{}{}", " ".repeat(adjusted), line.trim_start())
        })
        .collect()
}

fn preserve_block_comments(old: &[String], replacement: &mut Vec<String>) {
    let mut scalar_indent = None;
    for line in old {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(level) = scalar_indent {
            if trimmed.is_empty() || indent > level {
                continue;
            }
            scalar_indent = None;
        }
        if trimmed.starts_with('#') {
            if !replacement.iter().any(|existing| existing.trim() == trimmed) {
                replacement.push(line.clone());
            }
            continue;
        }
        if let Some((_, value)) = trimmed.split_once(':') {
            let value = value.trim_start();
            if value.starts_with('|') || value.starts_with('>') {
                scalar_indent = Some(indent);
            }
        }
    }
}

fn insertion_index(lines: &[String], parent: &KeyLine) -> usize {
    let mut end = parent.index + 1;
    for (index, line) in lines.iter().enumerate().skip(parent.index + 1) {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            let indent = line.len() - trimmed.len();
            if indent > parent.indent {
                end = index + 1;
            }
            continue;
        }
        let indent = line.len() - trimmed.len();
        if indent <= parent.indent && !(trimmed.starts_with('-') && indent >= parent.indent) {
            break;
        }
        end = index + 1;
    }
    end
}

fn replace_yaml_value(existing: &str, desired: &str) -> String {
    let Some(colon) = existing.find(':') else {
        return desired.to_owned();
    };
    let desired_value = desired.find(':').map(|desired_colon| desired[desired_colon + 1..].trim()).unwrap_or(desired);
    let after_colon = &existing[colon + 1..];
    let spacing = after_colon.len() - after_colon.trim_start().len();
    let comment = inline_comment_start(existing)
        .map(|comment_index| {
            let mut start = comment_index;
            while start > colon + 1 + spacing && existing.as_bytes()[start - 1].is_ascii_whitespace() {
                start -= 1;
            }
            &existing[start..]
        })
        .unwrap_or("");

    format!("{}{}{}{}", &existing[..=colon], &after_colon[..spacing], desired_value, comment)
}

enum Located {
    Key(Vec<String>),
    Item,
}

#[derive(Default)]
/// Tracks nested plain YAML keys; quoted keys containing `:` are not supported.
struct Locator {
    stack: Vec<(usize, String)>,
    block_scalar_indent: Option<usize>,
}

impl Locator {
    fn locate(&mut self, line: &str) -> Option<Located> {
        let content = line.trim_start();
        let indent = line.len() - content.len();
        let content = content.trim_end();
        if let Some(level) = self.block_scalar_indent {
            if content.is_empty() || indent > level {
                return None;
            }
            self.block_scalar_indent = None;
        }
        if content.is_empty() || content.starts_with('#') {
            return None;
        }
        let unquote = |value: &str| value.trim().trim_matches(['"', '\'']).to_owned();
        if content.starts_with('-') {
            while self.stack.last().is_some_and(|(level, _)| *level > indent) {
                self.stack.pop();
            }
            return Some(Located::Item);
        }
        let (key, value) = content.split_once(':')?;
        while self.stack.last().is_some_and(|(level, _)| *level >= indent) {
            self.stack.pop();
        }
        self.stack.push((indent, unquote(key)));
        let value = value.trim_start();
        if value.starts_with('|') || value.starts_with('>') {
            self.block_scalar_indent = Some(indent);
        }
        Some(Located::Key(self.stack.iter().map(|(_, key)| key.clone()).collect()))
    }
}

fn inline_comment_start(line: &str) -> Option<usize> {
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if character == '\\' && quote == Some('\"') {
            escaped = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            }
        } else if character == '\"' || character == '\'' {
            quote = Some(character);
        } else if character == '#' && index > 0 && line[..index].chars().next_back().is_some_and(char::is_whitespace) {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_config_without_embeddings_model_keeps_nomic() {
        let config: BrokConfig = serde_yaml_ng::from_str("embeddings:\n  enabled: true\n").unwrap();
        assert_eq!(config.embeddings.profile().unwrap(), EmbeddingModel::NomicEmbedTextV1_5);
        let config: BrokConfig = serde_yaml_ng::from_str("{}").unwrap();
        assert_eq!(config.embeddings.profile().unwrap(), EmbeddingModel::LEGACY_DEFAULT);
    }

    #[test]
    fn embedding_model_ids_round_trip() {
        for model in EmbeddingModel::ALL {
            assert_eq!(EmbeddingModel::from_id(model.id()), Some(model));
        }
        assert_eq!(EmbeddingModel::from_id("Qwen3-Embedding-0.6B"), Some(EmbeddingModel::Qwen3Embedding0_6B));
        assert!(EmbeddingModel::from_id("other").is_none());
        let config = EmbeddingsConfig { model: "other".into(), ..EmbeddingsConfig::default() };
        assert!(config.profile().unwrap_err().to_string().contains("qwen3-embedding-0.6b"));
        assert!(EmbeddingModel::Qwen3Embedding0_6B.supports_dims(768));
        assert!(!EmbeddingModel::NomicEmbedTextV1_5.supports_dims(1024));
    }

    use super::*;

    #[test]
    fn key_missing_reads_only_the_environment() {
        let mut provider = LlmConfig::default().providers.into_values().next().unwrap();
        assert!(!provider.key_missing(), "no key needed");
        provider.api_key_secret = Some("hosted".into());
        assert!(provider.key_missing(), "the store is checked by brok-cli");
        provider.api_key_env = Some("BROK_TEST_KEY_THAT_IS_NEVER_SET".into());
        assert!(provider.key_missing());
        provider.api_key_env = Some("PATH".into());
        assert!(!provider.key_missing());
    }

    #[test]
    fn adaptive_indexing_is_on_by_default_and_not_written_while_on() {
        let config = BrokConfig::from_yaml("version: 1\n").unwrap();
        assert!(config.index.adaptive);
        assert!(!serde_yaml_ng::to_string(&config).unwrap().contains("adaptive"));
        let off = BrokConfig::from_yaml("version: 1\nindex:\n  adaptive: false\n").unwrap();
        assert!(!off.index.adaptive);
        assert!(serde_yaml_ng::to_string(&off).unwrap().contains("adaptive: false"));
    }

    #[test]
    fn low_priority_indexing_is_on_by_default_and_can_be_turned_off() {
        let config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        assert!(config.index.low_priority);
        let off = DEFAULT_TEMPLATE.replace("index:\n", "index:\n  low_priority: false\n");
        assert_ne!(off, DEFAULT_TEMPLATE);
        assert!(!BrokConfig::from_yaml(&off).unwrap().index.low_priority);
    }

    #[test]
    fn save_preserves_existing_comments_and_key_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let original = DEFAULT_TEMPLATE
            .replace("version: 1\n", "version: 1\n# Keep this custom header comment.\n")
            .replace(
                "      model: qwen2.5-coder:7b\n",
                "      # Keep this custom provider comment.\n      model: qwen2.5-coder:7b\n",
            )
            .replace(
                "# Mirror the index to shared storage.",
                "# Keep this custom sync comment.\n# Mirror the index to shared storage.",
            );
        std::fs::write(&path, &original).unwrap();

        let mut config = BrokConfig::from_yaml(&original).unwrap();
        config.llm.default = "lmstudio".into();
        config.llm.providers.get_mut("ollama").unwrap().model = "qwen2.5-coder:1.5b".into();
        config.embeddings.enabled = false;
        config.sync.backend = SyncBackend::GitLfs;
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        for comment in original.lines().filter(|line| line.trim_start().starts_with('#')) {
            assert!(text.contains(comment), "comment `{comment}` was lost:\n{text}");
        }
        assert!(text.contains("  default: lmstudio"));
        assert!(text.contains("      model: qwen2.5-coder:1.5b"));
        assert!(text.contains("  enabled: false"));
        assert!(text.contains("  backend: git-lfs"));

        let sections =
            ["workspace:", "index:", "embeddings:", "search:", "memory:", "metrics:", "llm:", "sync:", "shards:"];
        let positions: Vec<_> = sections.iter().map(|section| text.find(section).unwrap()).collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_inserts_new_keys_into_their_existing_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let mut config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        config.llm.providers.get_mut("ollama").unwrap().temperature = Some(0.25);
        config.sync.backend = SyncBackend::S3;
        config.sync.remote = Some(RemoteStore {
            bucket: "brok-index".into(),
            prefix: "shared".into(),
            region: Some("us-east-1".into()),
            endpoint: None,
            access_key_env: "AWS_ACCESS_KEY_ID".into(),
            secret_key_env: "AWS_SECRET_ACCESS_KEY".into(),
            session_token_env: None,
            workspace: None,
        });
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let ollama = text.find("    ollama:").unwrap();
        let model = text.find("      model: qwen2.5-coder:7b").unwrap();
        let temperature = text.find("      temperature: 0.25").unwrap();
        let next_provider = text.find("    lmstudio:").unwrap();
        assert!(ollama < model && model < temperature && temperature < next_provider, "{text}");

        let sync = text.find("sync:\n").unwrap();
        let backend = text.find("  backend: s3").unwrap();
        let remote = text.find("  remote:\n").unwrap();
        let bucket = text.find("    bucket: brok-index").unwrap();
        assert!(sync < backend && backend < remote && remote < bucket, "{text}");
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_removes_deleted_links_and_optional_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let mut config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        config.workspace.links.insert("shared".into(), LinkConfig::local("../shared"));
        config.llm.providers.get_mut("ollama").unwrap().temperature = Some(0.4);
        config.save(&path).unwrap();

        config.workspace.links.remove("shared");
        config.llm.providers.get_mut("ollama").unwrap().temperature = None;
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("shared:"));
        assert!(!text.contains("temperature:"));
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_removes_deleted_keys_with_inline_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let mut config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        config.llm.providers.get_mut("ollama").unwrap().temperature = Some(0.4);
        config.save(&path).unwrap();

        let original = std::fs::read_to_string(&path).unwrap();
        let original = original.replace("      temperature: 0.4", "      temperature: 0.4 # remove with this setting");
        std::fs::write(&path, original).unwrap();

        config.llm.providers.get_mut("ollama").unwrap().temperature = None;
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("temperature:"));
        assert!(!text.contains("remove with this setting"));
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_handles_empty_and_comment_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let empty_path = dir.path().join("empty.yml");
        let comments_path = dir.path().join("comments.yml");
        std::fs::write(&empty_path, "").unwrap();
        std::fs::write(&comments_path, "# Keep this file-level note.\n").unwrap();

        let config = BrokConfig::default();
        config.save(&empty_path).unwrap();
        config.save(&comments_path).unwrap();

        assert_eq!(BrokConfig::load(&empty_path).unwrap(), config);
        let comments = std::fs::read_to_string(&comments_path).unwrap();
        assert!(comments.contains("# Keep this file-level note."));
        assert_eq!(BrokConfig::load(&comments_path).unwrap(), config);
    }

    #[test]
    fn save_preserves_crlf_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let original = DEFAULT_TEMPLATE.replace("\n", "\r\n");
        std::fs::write(&path, &original).unwrap();

        let mut config = BrokConfig::from_yaml(&original).unwrap();
        config.embeddings.enabled = false;
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.replace("\r\n", "").contains('\n'));
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_falls_back_when_existing_yaml_cannot_be_merged_safely() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let original = "version: 1\nindex:\n  include: &patterns [\"**/*\"]\n  exclude: *patterns\n";
        std::fs::write(&path, original).unwrap();

        let mut config = BrokConfig::from_yaml(original).unwrap();
        config.index.include = vec!["src/**".into()];
        config.save(&path).unwrap();

        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_replaces_sequences_and_multiline_scalars() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let mut config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        config.index.include = vec!["src/**".into(), "tests/**".into()];
        config.workspace.links.insert(
            "docs".into(),
            LinkConfig {
                path: Some("../docs".into()),
                description: Some("First line\nOriginal second line".into()),
                ..LinkConfig::default()
            },
        );
        config.save(&path).unwrap();

        config.index.include = vec!["src/**".into(), "crates/**".into()];
        config.workspace.links.get_mut("docs").unwrap().description = Some("First line\nUpdated second line".into());
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("- src/**"), "{text}");
        assert!(text.contains("- crates/**"), "{text}");
        assert!(!text.contains("- tests/**"), "{text}");
        assert!(!text.contains("Original second line"), "{text}");
        assert!(text.contains("Updated second line"), "{text}");
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn save_supports_dotted_link_names_and_empty_mappings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let original = DEFAULT_TEMPLATE.replace("  links: {}", "  links:\n    existing:\n      path: ../existing");
        std::fs::write(&path, &original).unwrap();
        let mut config = BrokConfig::from_yaml(&original).unwrap();
        config.workspace.links.insert("shared.lib".into(), LinkConfig::local("../shared"));
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("shared.lib:"), "{text}");
        assert_eq!(BrokConfig::load(&path).unwrap(), config);

        let empty_mapping_path = dir.path().join("empty-links.yml");
        let mut empty_mapping_config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        empty_mapping_config.workspace.links.insert("shared.lib".into(), LinkConfig::local("../shared"));
        empty_mapping_config.save(&empty_mapping_path).unwrap();
        assert_eq!(BrokConfig::load(&empty_mapping_path).unwrap(), empty_mapping_config);
    }

    #[test]
    fn save_reindents_inserted_keys_to_existing_parent_children() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let original = DEFAULT_TEMPLATE.replace(
            "    ollama:\n      base_url: http://localhost:11434/v1\n      model: qwen2.5-coder:7b\n",
            "    ollama:\n        base_url: http://localhost:11434/v1\n        model: qwen2.5-coder:7b\n",
        );
        std::fs::write(&path, &original).unwrap();
        let mut config = BrokConfig::from_yaml(&original).unwrap();
        config.llm.providers.get_mut("ollama").unwrap().temperature = Some(0.25);
        config.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("        temperature: 0.25"), "{text}");
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn the_hub_policy_is_empty_by_default_absent_from_the_file_and_names_only_namespaces() {
        let config = BrokConfig::default();
        assert!(config.hub.allow_unverified_publishers.is_empty());
        assert!(!serde_yaml_ng::to_string(&config).unwrap().contains("hub:"), "a default config does not write it");
        let yaml = "version: 1\nhub:\n  allow_unverified_publishers: [acme, other]\n";
        let config = BrokConfig::from_yaml(yaml).unwrap();
        assert_eq!(config.hub.allow_unverified_publishers, ["acme", "other"]);
        assert!(serde_yaml_ng::to_string(&config).unwrap().contains("allow_unverified_publishers"));
        assert!(BrokConfig::from_yaml("version: 1\nhub:\n  allow_everyone: true\n").is_err());
    }

    #[test]
    fn shard_sandbox_is_off_unless_asked_and_a_shard_can_differ() {
        assert_eq!(BrokConfig::default().shard_sandbox("any"), ShardSandbox::Off);
        let yaml = "version: 1\nruntime:\n  shard_sandbox: auto\nshards:\n  loose:\n    sandbox: off\n  tight:\n    sandbox: strict\n";
        let config = BrokConfig::from_yaml(yaml).unwrap();
        assert_eq!(config.shard_sandbox("other"), ShardSandbox::Auto);
        assert_eq!(config.shard_sandbox("loose"), ShardSandbox::Off);
        assert_eq!(config.shard_sandbox("tight"), ShardSandbox::Strict);
        assert!(BrokConfig::from_yaml("version: 1\nruntime:\n  shard_sandbox: maybe\n").is_err());
        // A file that does not mention it is written back without it.
        assert!(!serde_yaml_ng::to_string(&BrokConfig::default()).unwrap().contains("sandbox"));
    }

    #[test]
    fn otlp_export_is_off_by_default_and_needs_a_safe_endpoint() {
        let config = BrokConfig::default();
        assert!(!config.runtime.telemetry.otlp.enabled);
        assert!(!serde_yaml_ng::to_string(&config).unwrap().contains("telemetry"));
        let load =
            |otlp: &str| BrokConfig::from_yaml(&format!("version: 1\nruntime:\n  telemetry:\n    otlp:\n{otlp}"));
        // Written but not switched on: nothing is checked, nothing is sent.
        assert!(load("      endpoint: nonsense\n").is_ok());
        assert!(load("      enabled: true\n      endpoint: http://localhost:4318\n").is_ok());
        assert!(
            load("      enabled: true\n      endpoint: https://otel.example.com\n      signals: [metrics, traces]\n")
                .is_ok()
        );
        for bad in [
            "      enabled: true\n",
            "      enabled: true\n      endpoint: http://otel.example.com\n",
            "      enabled: true\n      endpoint: https://user:pw@otel.example.com\n",
            "      enabled: true\n      endpoint: https://otel.example.com/?token=1\n",
            "      enabled: true\n      endpoint: ftp://localhost\n",
            "      enabled: true\n      endpoint: http://localhost:4318\n      signals: []\n",
            "      enabled: true\n      endpoint: http://localhost:4318\n      interval_seconds: 1\n",
            "      enabled: true\n      endpoint: http://localhost:4318\n      headers_env: \"A B\"\n",
            "      enabled: true\n      endpoint: http://localhost:4318\n      password: x\n",
        ] {
            assert!(load(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn replace_yaml_value_handles_non_ascii_spacing() {
        let updated = replace_yaml_value("value:\u{a0}old", "value: new");
        assert_eq!(updated, "value:\u{a0}new");
    }

    #[test]
    fn template_is_valid_and_matches_defaults() {
        let config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        let defaults = BrokConfig::default();
        assert_eq!(config.index, defaults.index);
        // New workspaces get nomic too; qwen3 is opt-in (ADR 0048).
        assert_eq!(config.embeddings.profile(), Ok(EmbeddingModel::NEW_WORKSPACE_DEFAULT));
        assert_eq!(defaults.embeddings.profile(), Ok(EmbeddingModel::LEGACY_DEFAULT));
        let embeddings = EmbeddingsConfig { model: defaults.embeddings.model.clone(), ..config.embeddings.clone() };
        assert_eq!(embeddings, defaults.embeddings);
        assert_eq!(config.search, defaults.search);
        assert_eq!(config.llm.default, defaults.llm.default);
        assert_eq!(config.llm.providers["ollama"], defaults.llm.providers["ollama"]);
        assert!(config.shard_enabled("brok-agent"));
        assert_eq!(config.shard_settings("brok-agent")["watch_interval_secs"], 5);
    }

    #[test]
    fn empty_file_uses_defaults() {
        assert_eq!(BrokConfig::from_yaml("{}").unwrap(), BrokConfig::default());
    }

    #[test]
    fn typos_are_reported() {
        let err = BrokConfig::from_yaml("embedings:\n  enabled: false\n").unwrap_err();
        assert!(err.to_string().contains("embedings"), "{err}");
    }

    #[test]
    fn semantic_validation() {
        let err = BrokConfig::from_yaml("llm:\n  default: nope\n").unwrap_err().to_string();
        assert!(err.contains("llm.default"), "{err}");
        let err = BrokConfig::from_yaml("sync:\n  backend: s3\n").unwrap_err().to_string();
        assert!(err.contains("sync.remote"), "{err}");
    }

    #[test]
    fn the_sync_remote_names_credentials_and_never_holds_them() {
        let yaml = |remote: &str| format!("sync:\n  backend: minio\n  remote:\n    bucket: b\n{remote}");
        let ok = BrokConfig::from_yaml(&yaml(
            "    workspace: team-index\n    session_token_env: AWS_SESSION_TOKEN\n    endpoint: http://localhost:9000\n",
        ))
        .unwrap();
        let remote = ok.sync.remote.unwrap();
        assert_eq!(remote.workspace.as_deref(), Some("team-index"));
        assert_eq!(
            (remote.access_key_env.as_str(), remote.session_token_env.as_deref()),
            ("AWS_ACCESS_KEY_ID", Some("AWS_SESSION_TOKEN"))
        );

        for (line, expect) in [
            ("    secret_key_env: wJalrXUtnFEMI/K7MDENG/bPxRfiCY\n", "NAME of an environment variable"),
            ("    access_key_env: AKIAIOSFODNN7EXAMPLE=\n", "NAME of an environment variable"),
            ("    session_token_env: has space\n", "NAME of an environment variable"),
            ("    workspace: Team Index\n", "sync.remote.workspace"),
            ("    workspace: ../escape\n", "sync.remote.workspace"),
            ("    prefix: a/../b\n", "sync.remote.prefix"),
            ("    endpoint: https://key:secret@host\n", "must not contain credentials"),
        ] {
            let error = BrokConfig::from_yaml(&yaml(line)).unwrap_err().to_string();
            assert!(error.contains(expect), "{line}: {error}");
            assert!(
                !error.contains("wJalr") && !error.contains("AKIAIOSFODNN7") && !error.contains("secret@"),
                "echoed: {error}"
            );
        }
    }

    #[test]
    fn links() {
        let config = BrokConfig::from_yaml(
            "workspace:\n  links:\n    checkout:\n      path: ../checkout\n    payments:\n      git: https://example.com/p.git\n      branch: main\n      memory: false\n",
        )
        .unwrap();
        assert_eq!(config.workspace.links["checkout"], LinkConfig::local("../checkout"));
        assert!(!config.workspace.links["payments"].memory);

        let err = BrokConfig::from_yaml("workspace:\n  links:\n    x:\n      path: a\n      git: b\n").unwrap_err();
        assert!(err.to_string().contains("not both"), "{err}");
        let err = BrokConfig::from_yaml("workspace:\n  links:\n    x: {}\n").unwrap_err();
        assert!(err.to_string().contains("is required"), "{err}");
        let err = BrokConfig::from_yaml("workspace:\n  links:\n    ../x:\n      path: a\n").unwrap_err();
        assert!(err.to_string().contains("valid name"), "{err}");
    }

    #[test]
    fn members_are_opt_in_and_round_trip() {
        // A normal workspace never gains a members section.
        let config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        assert!(config.workspace.members.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        std::fs::write(&path, DEFAULT_TEMPLATE).unwrap();
        config.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("members") && !text.contains("relationships"), "{text}");

        let yaml = "workspace:\n  members:\n    api:\n      path: ../api\n    web:\n      path: ../web\n  relationships:\n    - from: web\n      kind: consumes_api\n      to: api\n";
        let mut config = BrokConfig::from_yaml(yaml).unwrap();
        assert_eq!(config.workspace.members.len(), 2);
        assert_eq!(config.workspace.relationships.len(), 1);
        config
            .workspace
            .members
            .insert("db".into(), crate::members::MemberConfig { path: "../db".into(), ..Default::default() });
        config.save(&path).unwrap();
        assert_eq!(BrokConfig::load(&path).unwrap(), config);

        let err = BrokConfig::from_yaml("workspace:\n  members:\n    Bad_Id:\n      path: x\n").unwrap_err();
        assert!(err.to_string().contains("not a valid id"), "{err}");
        let err =
            BrokConfig::from_yaml("workspace:\n  relationships:\n    - {from: a, kind: tests, to: b}\n").unwrap_err();
        assert!(err.to_string().contains("is not a member"), "{err}");
        assert!(BrokConfig::from_yaml("workspace:\n  members:\n    a:\n      path: x\n      git: y\n").is_err());
    }

    #[test]
    fn obsidian_vault_section() {
        let config: BrokConfig =
            serde_yaml_ng::from_str("memory:\n  obsidian:\n    vault: ~/Vault\n    folder: Brokspace/Memory\n")
                .unwrap();
        assert_eq!(config.memory.obsidian.vault.as_deref(), Some("~/Vault"));
        config.validate().unwrap();
        // Off by default, with a sensible folder.
        let default = BrokConfig::default();
        assert!(default.memory.obsidian.vault.is_none());
        assert_eq!(default.memory.obsidian.folder, "Brokspace");
        assert_eq!(default.memory.obsidian.search, ObsidianSearch::Folder, "whole-vault search is opt-in");
        let all: BrokConfig = serde_yaml_ng::from_str(
            "memory:\n  obsidian:\n    vault: ~/Vault\n    search: vault\n    exclude: [Private]\n",
        )
        .unwrap();
        assert_eq!(all.memory.obsidian.search, ObsidianSearch::Vault);
        assert_eq!(all.memory.obsidian.names, ObsidianNames::Id, "readable names are opt-in");
        assert!(!all.memory.obsidian.read_only);
        let mirror: BrokConfig =
            serde_yaml_ng::from_str("memory:\n  obsidian:\n    vault: ~/V\n    read_only: true\n").unwrap();
        assert!(mirror.validate().is_err(), "read only with only the memory folder would search nothing new");
        assert!(all.validate().is_ok());
        default.validate().unwrap();
        // The folder cannot escape the vault or hide from Obsidian.
        for bad in ["../outside", "/etc", "C:\\x", ".hidden", "a//b", ""] {
            let mut config = BrokConfig::default();
            config.memory.obsidian.vault = Some("~/Vault".into());
            config.memory.obsidian.folder = bad.into();
            assert!(config.validate().is_err(), "folder `{bad}` should be rejected");
        }
        let mut empty = BrokConfig::default();
        empty.memory.obsidian.vault = Some("  ".into());
        assert!(empty.validate().is_err());
    }

    #[test]
    fn roundtrip_through_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        let mut config = BrokConfig::from_yaml(DEFAULT_TEMPLATE).unwrap();
        config.sync.backend = SyncBackend::GitLfs;
        config.save(&path).unwrap();
        assert_eq!(BrokConfig::load(&path).unwrap(), config);
    }

    #[test]
    fn the_fallback_model_must_run_on_this_machine() {
        let with = |url: &str, fallback: &str| {
            BrokConfig::from_yaml(&format!(
                "llm:\n  default: hosted\n  fallback: {fallback}\n  providers:\n    hosted: {{ base_url: 'https://api.example.com/v1', model: m }}\n    other: {{ base_url: '{url}', model: m }}\n"
            ))
        };
        for here in ["http://localhost:11434/v1", "http://127.0.0.1:1/v1", "http://[::1]:1/v1"] {
            assert!(with(here, "other").is_ok(), "{here}");
        }
        for elsewhere in [
            "https://llm.example.com/v1",
            "http://10.0.0.2/v1",
            "http://127.0.0.1@example.com/v1",
            "http://localhost.example.com/v1",
        ] {
            let error = with(elsewhere, "other").unwrap_err().to_string();
            assert!(error.contains("must run on this machine"), "{elsewhere}: {error}");
        }
        assert!(with("http://localhost/v1", "missing").unwrap_err().to_string().contains("not listed"));
        let default = serde_yaml_ng::to_string(&BrokConfig::default()).unwrap();
        assert!(!default.contains("fallback") && !default.contains("max_input_tokens"), "{default}");
    }

    #[test]
    fn the_fallback_is_one_provider_or_an_ordered_list() {
        let yaml = |fallback: &str| {
            format!(
                "llm:\n  default: hosted\n{fallback}  providers:\n    hosted: {{ base_url: 'https://api.example.com/v1', model: m }}\n    a: {{ base_url: 'http://localhost:1/v1', model: m }}\n    b: {{ base_url: 'http://127.0.0.1:2/v1', model: m }}\n    far: {{ base_url: 'https://llm.example.com/v1', model: m }}\n    c: {{ kind: cli, command: claude, model: m }}\n"
            )
        };
        let parse = |fallback: &str| BrokConfig::from_yaml(&yaml(fallback));
        for (written, names) in [
            ("", vec![]),
            ("  fallback:\n", vec![]),
            ("  fallback: []\n", vec![]),
            ("  fallback: b\n", vec!["b"]),
            ("  fallback: [b]\n", vec!["b"]),
            ("  fallback: [b, a]\n", vec!["b", "a"]),
            ("  fallback:\n    - a\n    - b\n", vec!["a", "b"]),
        ] {
            let config = parse(written).unwrap_or_else(|e| panic!("{written:?}: {e}"));
            assert_eq!(config.llm.fallback, names, "{written:?}");
            let saved = serde_yaml_ng::to_string(&config).unwrap();
            assert_eq!(BrokConfig::from_yaml(&saved).unwrap(), config, "{saved}");
        }
        // One name is saved as a string, which older versions read.
        let one = serde_json::to_value(&parse("  fallback: [b]\n").unwrap().llm).unwrap();
        assert_eq!(one["fallback"], "b");

        for (written, why) in [
            ("  fallback: [a, far]\n", "llm.fallback `far` must run on this machine"),
            ("  fallback: [a, c]\n", "llm.fallback `c` must run on this machine"),
            ("  fallback: [a, nowhere]\n", "llm.fallback `nowhere` is not listed"),
            ("  fallback: [a, b, a]\n", "lists `a` more than once"),
            ("  fallback: { a: 1 }\n", "a provider name or a list"),
        ] {
            let error = parse(written).unwrap_err().to_string();
            assert!(error.contains(why), "{written:?}: {error}");
        }

        // Saving keeps the file readable when the value changes shape.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brok.yml");
        std::fs::write(&path, yaml("  fallback: a # local\n")).unwrap();
        let mut config = BrokConfig::load(&path).unwrap();
        for names in [vec!["a", "b"], vec!["b"], vec![]] {
            config.llm.fallback = names.iter().map(|&name| name.to_owned()).collect();
            config.save(&path).unwrap();
            assert_eq!(BrokConfig::load(&path).unwrap(), config, "{}", std::fs::read_to_string(&path).unwrap());
        }
    }

    #[test]
    fn an_agent_cli_provider_needs_a_known_command_and_no_key() {
        let yaml = |provider: &str| format!("llm:\n  default: c\n  providers:\n    c: {provider}\n");
        let config = BrokConfig::from_yaml(&yaml("{ kind: cli, command: claude, model: sonnet }")).unwrap();
        let provider = &config.llm.providers["c"];
        assert!(provider.is_cli() && !provider.runs_here(), "a CLI is never a local fallback");
        assert_eq!(provider.endpoint(), "cli:claude");
        let saved = serde_yaml_ng::to_string(&config.llm).unwrap();
        assert!(saved.contains("kind: cli") && !saved.contains("base_url"), "{saved}");
        for bad in [
            "{ kind: cli, model: m }",
            "{ kind: cli, command: bash, model: m }",
            "{ kind: cli, command: codex, model: m, api_key_env: OPENAI_API_KEY }",
            "{ kind: cli, command: codex, model: m, api_key_secret: openai }",
            "{ model: m }",
            "{ base_url: 'http://localhost:1/v1', model: m, command: claude }",
        ] {
            assert!(BrokConfig::from_yaml(&yaml(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_model_of_an_agent_cli_is_a_name_never_an_option() {
        let yaml = |model: &str| {
            format!("llm:\n  default: c\n  providers:\n    c: {{ kind: cli, command: qwen, model: {model} }}\n")
        };
        for bad in [
            "'--yolo'",
            "'-y'",
            "'  --yolo'",
            "'--mcp-config={\"mcpServers\":{}}'",
            "'-'",
            "\"a\\nb\"",
            "\"a\\0b\"",
            "\"\\t-y\"",
        ] {
            let error = BrokConfig::from_yaml(&yaml(bad)).unwrap_err().to_string();
            assert!(error.contains("llm.providers.c: model must not"), "{bad}: {error}");
        }
        for good in [
            "''",
            "default",
            "sonnet",
            "'claude-sonnet-5-5[1m]'",
            "vendor/model-name:free",
            "'qwen2.5-coder:7b'",
            "'Gemini 2.5 Pro'",
            "'a=b'",
        ] {
            assert!(BrokConfig::from_yaml(&yaml(good)).is_ok(), "{good}");
        }
        // A server gets the model in the request, not on a command line.
        let api = "llm:\n  default: a\n  providers:\n    a: { base_url: 'http://localhost:1/v1', model: '-m' }\n";
        assert!(BrokConfig::from_yaml(api).is_ok());
    }

    #[test]
    fn the_approval_of_an_agent_cli_keeps_command_and_arguments_apart() {
        let folder = std::env::temp_dir().join("tools");
        let provider = |command: &str, path: Option<&std::path::Path>, args: &[&str]| LlmProvider {
            kind: ProviderKind::Cli,
            command: Some(command.into()),
            path: path.map(|p| p.to_string_lossy().into_owned()),
            args: args.iter().map(|&a| a.to_owned()).collect(),
            ..LlmProvider::openai("", "")
        };
        // As approved before, for the usual forms.
        assert_eq!(provider("claude", None, &["--verbose"]).endpoint(), "cli:claude --verbose");
        for file in ["claude", "claude.cmd"] {
            let path = folder.join(file);
            assert_eq!(provider("claude", Some(&path), &[]).endpoint(), format!("cli:{}", path.display()));
        }
        // A folder, where `command` picks the program.
        assert_ne!(provider("claude", Some(&folder), &[]).endpoint(), provider("qwen", Some(&folder), &[]).endpoint());
        let file = folder.join("claude");
        assert_ne!(provider("claude", Some(&file), &[]).endpoint(), provider("qwen", Some(&file), &[]).endpoint());
        // One argument with spaces is not several.
        let one = provider("claude", None, &["--append-system-prompt", "never --yolo"]).endpoint();
        let split = provider("claude", None, &["--append-system-prompt", "never", "--yolo"]).endpoint();
        assert_eq!(one, "cli:claude --append-system-prompt \"never --yolo\"");
        assert_ne!(one, split);
        assert_ne!(
            provider("claude", None, &["\"never", "--yolo\""]).endpoint(),
            provider("claude", None, &["never --yolo"]).endpoint()
        );
    }

    #[test]
    fn a_shard_role_names_the_model_of_one_shard() {
        let yaml = |roles: &str| {
            format!(
                "llm:\n  default: ollama\n  providers:\n    ollama: {{ base_url: 'http://localhost:11434/v1', model: m }}\n    claude: {{ kind: cli, command: claude, model: '' }}\n{roles}"
            )
        };
        let ok =
            BrokConfig::from_yaml(&yaml("  roles:\n    shard:acme-triage: claude\n    shard:not-installed: ollama\n"))
                .unwrap();
        assert_eq!(ok.llm.roles.get(&shard_role("acme-triage")).map(String::as_str), Some("claude"));
        // What is written is read back.
        let written = serde_yaml_ng::to_string(&ok).unwrap();
        assert_eq!(BrokConfig::from_yaml(&written).unwrap().llm.roles, ok.llm.roles, "{written}");

        for bad in ["'shard:'", "'shard:Acme'", "'shard:a b'", "'shard:../x'", "'shards:acme'"] {
            let error =
                BrokConfig::from_yaml(&yaml(&format!("  roles:\n    {bad}: ollama\n"))).unwrap_err().to_string();
            assert!(error.contains("is not a role") && error.contains("shard:<shard name>"), "{bad}: {error}");
        }
        let missing = BrokConfig::from_yaml(&yaml("  roles:\n    shard:acme: nowhere\n")).unwrap_err().to_string();
        assert!(missing.contains("llm.roles.shard:acme `nowhere` is not listed in llm.providers"), "{missing}");
    }

    #[test]
    fn roles_name_existing_providers_and_old_files_are_unchanged() {
        let yaml = |roles: &str| {
            format!(
                "llm:\n  default: ollama\n  providers:\n    ollama: {{ base_url: 'http://localhost:11434/v1', model: m }}\n    hosted: {{ base_url: 'https://llm.example.com/v1', model: h, api_key_env: HOSTED_KEY }}\n{roles}"
            )
        };
        let old = BrokConfig::from_yaml(&yaml("")).unwrap();
        assert!(old.llm.roles.is_empty());
        assert!(!serde_yaml_ng::to_string(&old).unwrap().contains("roles"), "nothing written when unused");

        let ok = BrokConfig::from_yaml(&yaml("  roles:\n    planner: hosted\n    reviewer: ollama\n")).unwrap();
        assert_eq!(ok.llm.roles.get("planner").map(String::as_str), Some("hosted"));
        let text = serde_yaml_ng::to_string(&ok).unwrap();
        assert!(text.contains("HOSTED_KEY") && !text.contains("sk-"), "keys stay in the environment");
        assert_eq!(BrokConfig::from_yaml(&text).unwrap(), ok);

        let missing = BrokConfig::from_yaml(&yaml("  roles:\n    planner: nowhere\n")).unwrap_err().to_string();
        assert!(missing.contains("llm.roles.planner `nowhere` is not listed in llm.providers"), "{missing}");
        let unknown = BrokConfig::from_yaml(&yaml("  roles:\n    boss: ollama\n")).unwrap_err().to_string();
        assert!(unknown.contains("not a role") && unknown.contains("reviewer"), "{unknown}");
    }

    #[test]
    fn the_vector_index_is_automatic_unless_switched_off() {
        let default = BrokConfig::from_yaml("version: 1\n").unwrap();
        assert_eq!((default.index.ann, default.index.ann_threshold), (AnnMode::Auto, 100_000));
        let tuned = BrokConfig::from_yaml("version: 1\nindex:\n  ann: off\n  ann_threshold: 50000\n").unwrap();
        assert_eq!((tuned.index.ann, tuned.index.ann_threshold), (AnnMode::Off, 50_000));
        assert!(BrokConfig::from_yaml("version: 1\nindex:\n  ann: sometimes\n").is_err());
    }

    /// `docs/brok.schema.json` is generated from the config types. After
    /// changing them, run `BROK_UPDATE_SCHEMA=1 cargo test -p brok-core config`.
    #[test]
    fn the_published_config_schema_is_current() {
        let schema = json_schema();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/brok.schema.json");
        if std::env::var_os("BROK_UPDATE_SCHEMA").is_some() {
            std::fs::write(&path, serde_json::to_string_pretty(&schema).unwrap() + "\n").unwrap();
        }
        let published: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default()).unwrap_or_default();
        assert!(published == schema, "docs/brok.schema.json is out of date: run with BROK_UPDATE_SCHEMA=1");
    }

    #[test]
    fn the_template_points_editors_at_the_schema() {
        let first = DEFAULT_TEMPLATE.lines().next().unwrap();
        assert_eq!(first, format!("# yaml-language-server: $schema={SCHEMA_URL}"));
    }
}
