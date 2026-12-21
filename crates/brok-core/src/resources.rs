//! Resource profiles: how much of the machine indexing may use
//! (brokspace/brok#72).
//!
//! `runtime.resource_profile` picks one of three sets of defaults. A key set
//! in `brok.yml` always wins over the profile, so a profile only fills in what
//! the file leaves out. [`ResourceProfile::Balanced`] is the default and holds
//! the values brok used before profiles existed, except that the embedding
//! model is loaded when a text first needs it and freed after five minutes
//! without use (ADR 0049).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{BrokConfig, Device, EmbeddingsConfig, IndexConfig};

/// How much of the machine indexing may use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResourceProfile {
    /// Least memory and CPU, for laptops that share the machine with an IDE,
    /// containers or a local LLM. Indexing takes longer.
    Low,
    /// What brok did before profiles: every core, files in batches of 512.
    #[default]
    Balanced,
    /// Larger batches. Uses more memory for a shorter wait.
    Fast,
}

impl ResourceProfile {
    /// The name used in `brok.yml`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::Fast => "fast",
        }
    }
}

/// Whether the file system and network permissions of a shard are enforced by
/// the operating system ([ADR 0030](https://github.com/brokspace/brok/blob/staging/docs/adr/0030-landlock-for-shard-permissions.md)).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ShardSandbox {
    /// Permissions are declared and shown, not enforced: what shards had
    /// before. The default.
    #[default]
    Off,
    /// Enforce what the system can (Landlock on Linux 5.13 or newer) and start
    /// the shard anyway where it cannot, with one warning.
    Auto,
    /// Enforce every declared file system and network permission, or do not
    /// start the shard.
    Strict,
}

impl ShardSandbox {
    /// The name used in `brok.yml`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Strict => "strict",
        }
    }
}

/// `runtime:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    /// `low`, `balanced` (default, the behaviour before profiles) or `fast`.
    /// Keys set in `index:` and `embeddings:` win over what the profile says.
    pub resource_profile: ResourceProfile,
    /// `off` (default), `auto` or `strict`: whether the operating system
    /// enforces the file system and network permissions of shards (Landlock
    /// on Linux). `shards.<name>.sandbox` overrides it for one shard.
    pub shard_sandbox: ShardSandbox,
    /// Opt-in export of what the supervisor measures (brokspace/brok#96). Nothing is sent unless it is switched on.
    #[serde(skip_serializing_if = "TelemetryConfig::is_default")]
    pub telemetry: TelemetryConfig,
    /// Opt-in, read-only HTTP endpoint on `127.0.0.1` for editor plugins that
    /// cannot start processes (brokspace/brok#728, ADR 0050). Off by default.
    #[serde(skip_serializing_if = "HttpConfig::is_default")]
    pub http: HttpConfig,
}

/// Port of the loopback HTTP endpoint when `runtime.http.port` is not set.
pub const DEFAULT_HTTP_PORT: u16 = 7710;

/// `runtime.http:` section (ADR 0050).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HttpConfig {
    /// Serve `GET /v1/status` and `POST /v1/search` on `127.0.0.1` while `brok run` is running. Default off.
    pub enabled: bool,
    /// TCP port on `127.0.0.1` (default 7710). Only the loopback address is ever bound.
    pub port: u16,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self { enabled: false, port: DEFAULT_HTTP_PORT }
    }
}

impl HttpConfig {
    /// Whether this is what an absent section means.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `runtime.telemetry:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetryConfig {
    /// OpenTelemetry (OTLP over HTTP with JSON) export. Off by default.
    pub otlp: OtlpConfig,
}

impl TelemetryConfig {
    /// Whether this is what an absent section means.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What may be exported over OTLP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OtlpSignal {
    /// Counters and gauges: heartbeat, event bus counters, shard runs, memory and CPU.
    Metrics,
    /// One span per shard run, whose trace context the shard is given in `TRACEPARENT`.
    Traces,
}

impl OtlpSignal {
    /// The word used in `brok.yml`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Metrics => "metrics",
            Self::Traces => "traces",
        }
    }
}

/// `runtime.telemetry.otlp:`. Needs `enabled: true` and an `endpoint`; with either missing nothing is exported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OtlpConfig {
    /// Export to `endpoint` while `brok run` is running. Default off.
    pub enabled: bool,
    /// Base URL of an OTLP/HTTP collector, such as `http://localhost:4318` (`/v1/metrics` and `/v1/traces` are added).
    /// `https` is required unless the host is this machine. No user name, password, query or fragment.
    pub endpoint: String,
    /// What is exported: `metrics`, `traces` or both. Anything not listed is not sent.
    pub signals: Vec<OtlpSignal>,
    /// Seconds between exports, 10 to 3600.
    pub interval_seconds: u32,
    /// Name of an environment variable that holds request headers as `name=value,name2=value2` (as
    /// `OTEL_EXPORTER_OTLP_HEADERS` does), for a token. The values are never written to `brok.yml`, logs or reports.
    pub headers_env: String,
}

impl Default for OtlpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            signals: vec![OtlpSignal::Metrics],
            interval_seconds: 60,
            headers_env: String::new(),
        }
    }
}

impl OtlpConfig {
    /// What is wrong with an enabled export, as messages for `brok.yml` validation. Nothing when it is off.
    pub fn problems(&self) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        let mut problems = Vec::new();
        match self.endpoint() {
            Ok(_) => {}
            Err(why) => problems.push(format!("runtime.telemetry.otlp.endpoint {why}")),
        }
        if self.signals.is_empty() {
            problems.push("runtime.telemetry.otlp.signals must list `metrics`, `traces` or both".into());
        }
        if !(10..=3600).contains(&self.interval_seconds) {
            problems.push("runtime.telemetry.otlp.interval_seconds must be between 10 and 3600".into());
        }
        let name = &self.headers_env;
        let valid = name.len() <= 128 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            problems.push("runtime.telemetry.otlp.headers_env must be the name of an environment variable".into());
        }
        problems
    }

    /// The endpoint as a URL, if it may be used: `https`, or `http` only for this machine; no credentials, query or
    /// fragment.
    pub fn endpoint(&self) -> Result<url::Url, String> {
        let url = url::Url::parse(self.endpoint.trim()).map_err(|_| "must be a URL such as http://localhost:4318")?;
        let local = match url.host() {
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => return Err("must have a host".into()),
        };
        match url.scheme() {
            "https" => {}
            "http" if local => {}
            "http" => return Err("must use https unless it is this machine".into()),
            _ => return Err("must start with https:// (or http:// for this machine)".into()),
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err("must not hold a user name, password, query or fragment (use headers_env for a token)".into());
        }
        Ok(url)
    }
}

impl RuntimeConfig {
    /// Whether this is what an absent section means (it is then left out of
    /// the file, so a brok without profiles still reads it).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A number of workers, or `auto`: as many as the machine has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Workers {
    /// `auto`.
    Auto(AutoKeyword),
    /// At least one.
    Count(usize),
}

/// The word `auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AutoKeyword {
    /// Whatever the machine has.
    Auto,
}

impl Workers {
    /// `None` for `auto`.
    pub const fn count(self) -> Option<usize> {
        match self {
            Self::Auto(_) => None,
            Self::Count(n) => Some(n),
        }
    }
}

/// Files read, hashed and chunked per batch before balanced was named.
const BALANCED_FILE_BATCH: usize = 512;
/// Chunks embedded and appended per group.
const BALANCED_CHUNK_BATCH: usize = 256;
/// Most chunks one vector pass embeds between two saves.
const BALANCED_VECTOR_JOB: usize = 4096;

/// What indexing may use, once the profile and the keys of `brok.yml` are
/// combined ([`BrokConfig::resources`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    /// The profile these values start from.
    pub profile: ResourceProfile,
    /// Files chunked at the same time. `None`: every core.
    pub parallel_files: Option<usize>,
    /// File bytes read and chunked before the result is written, a batch
    /// ending when the next file would pass it. `None`: only the file count
    /// limits a batch.
    pub inflight_bytes: Option<u64>,
    /// Most files in one batch.
    pub file_batch: usize,
    /// Chunks embedded and appended per group.
    pub chunk_batch: usize,
    /// Most chunks one vector pass embeds between two saves.
    pub vector_job_chunks: usize,
    /// Texts per inference batch.
    pub embed_batch_size: usize,
    /// Threads of the embedding model. `None`: the machine's, at most 8.
    pub embed_threads: Option<usize>,
    /// Load the embedding model when the first text needs it, not at start.
    pub lazy_model: bool,
    /// Free the embedding model after this long without use. `None`: never.
    pub unload_after: Option<Duration>,
    /// Write what was indexed to disk after this many file bytes, so the
    /// store does not hold the whole run in memory. `None`: once, at the end.
    pub commit_after_bytes: Option<u64>,
    /// Hand freed memory back to the system after every batch, rather than
    /// once after the text pass.
    pub trim_each_batch: bool,
}

impl Resources {
    /// The values of `profile` alone, as if `brok.yml` set no key.
    pub fn of(profile: ResourceProfile) -> Self {
        match profile {
            ResourceProfile::Low => Self {
                profile,
                parallel_files: Some(2),
                inflight_bytes: Some(8 * 1024 * 1024),
                file_batch: 64,
                chunk_batch: 64,
                vector_job_chunks: 512,
                embed_batch_size: 1,
                embed_threads: Some(2),
                lazy_model: true,
                unload_after: Some(Duration::from_secs(300)),
                commit_after_bytes: Some(16 * 1024 * 1024),
                trim_each_batch: true,
            },
            ResourceProfile::Balanced => Self {
                profile,
                parallel_files: None,
                inflight_bytes: None,
                file_batch: BALANCED_FILE_BATCH,
                chunk_batch: BALANCED_CHUNK_BATCH,
                vector_job_chunks: BALANCED_VECTOR_JOB,
                embed_batch_size: 1,
                embed_threads: None,
                lazy_model: true,
                unload_after: Some(BALANCED_UNLOAD_AFTER),
                commit_after_bytes: None,
                trim_each_batch: false,
            },
            ResourceProfile::Fast => {
                // Loaded on demand, then kept: no wait to load it again.
                Self {
                    profile,
                    file_batch: 1024,
                    chunk_batch: 512,
                    unload_after: None,
                    ..Self::of(ResourceProfile::Balanced)
                }
            }
        }
    }

    /// The profile's values, with every key `brok.yml` sets on top.
    pub fn resolve(profile: ResourceProfile, index: &IndexConfig, embeddings: &EmbeddingsConfig) -> Self {
        let mut resources = Self::of(profile);
        if let Some(workers) = index.max_parallel_files {
            resources.parallel_files = workers.count();
        }
        if let Some(bytes) = index.max_inflight_bytes {
            // 0 turns the budget off.
            resources.inflight_bytes = (bytes > 0).then_some(bytes);
        }
        // A GPU gains from larger batches, a CPU only pays memory for them
        // (docs/benchmarks.md): `fast` asks for 4 only where it helps.
        if profile == ResourceProfile::Fast
            && matches!(embeddings.device, Device::Cuda | Device::Coreml | Device::Directml)
        {
            resources.embed_batch_size = 4;
        }
        if let Some(size) = embeddings.batch_size {
            resources.embed_batch_size = size.max(1);
        }
        if let Some(workers) = embeddings.threads {
            resources.embed_threads = workers.count();
        }
        if let Some(secs) = embeddings.unload_after_secs {
            // 0 keeps the model once loaded.
            resources.unload_after = (secs > 0).then(|| Duration::from_secs(secs));
        }
        if let Some(preload) = embeddings.preload {
            resources.lazy_model = !preload;
            if preload && embeddings.unload_after_secs.is_none() {
                // Loaded at start and kept, as before ADR 0049.
                resources.unload_after = None;
            }
        }
        resources
    }

    /// One line for `brok status` and `brok doctor`: the profile and what
    /// limits it sets, so a key that overrides it shows.
    pub fn summary(&self) -> String {
        let mut limits = Vec::new();
        if let Some(files) = self.parallel_files {
            limits.push(format!("{files} files at a time"));
        }
        if let Some(bytes) = self.inflight_bytes {
            limits.push(format!("{} MiB in flight", bytes.div_ceil(1024 * 1024)));
        }
        if let Some(threads) = self.embed_threads {
            limits.push(format!("{threads} model threads"));
        }
        if self.embed_batch_size > 1 {
            limits.push(format!("{} texts per batch", self.embed_batch_size));
        }
        match (self.lazy_model, self.unload_after) {
            (_, Some(idle)) => limits.push(format!("model loaded when needed, freed after {}s idle", idle.as_secs())),
            (true, None) => limits.push("model loaded when needed".to_owned()),
            (false, None) => {}
        }
        if limits.is_empty() {
            self.profile.name().to_owned()
        } else {
            format!("{} ({})", self.profile.name(), limits.join(", "))
        }
    }

    /// Whether the embedding model is loaded on first use rather than at
    /// start: asked for by the profile, or implied by a time to unload it.
    pub fn loads_on_demand(&self) -> bool {
        self.lazy_model || self.unload_after.is_some()
    }
}

/// How long `balanced` keeps an unused model (ADR 0049): a search after a
/// pause of five minutes or more waits about 0.2 s to load it again.
const BALANCED_UNLOAD_AFTER: Duration = Duration::from_secs(300);

impl BrokConfig {
    /// What indexing may use: the profile of `runtime.resource_profile` with
    /// the keys of `index:` and `embeddings:` applied on top.
    pub fn resources(&self) -> Resources {
        Resources::resolve(self.runtime.resource_profile, &self.index, &self.embeddings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values brok 0.26 used before profiles existed, but for the model
    /// loaded on demand (ADR 0049). If this fails the default behaviour of
    /// existing workspaces changed.
    #[test]
    fn the_default_is_what_brok_did_before_profiles() {
        let r = BrokConfig::default().resources();
        assert_eq!(r.profile, ResourceProfile::Balanced);
        assert_eq!(r.parallel_files, None, "every core (rayon's default)");
        assert_eq!(r.inflight_bytes, None, "bounded by 512 files only");
        assert_eq!(r.file_batch, 512, "FILE_BATCH");
        assert_eq!(r.chunk_batch, 256, "CHUNK_BATCH");
        assert_eq!(r.vector_job_chunks, 4096, "MAX_JOB");
        assert_eq!(r.embed_batch_size, 1, "embeddings.batch_size");
        assert_eq!(r.embed_threads, None, "min(cores, 8)");
        assert!(r.lazy_model, "ADR 0049: loaded when a text needs it");
        assert_eq!(r.unload_after, Some(Duration::from_secs(300)), "ADR 0049: freed after 5 minutes idle");
        assert_eq!(r.commit_after_bytes, None, "one commit at the end of a partition");
        assert!(!r.trim_each_batch, "memory was handed back once, after the text pass");
        assert!(r.loads_on_demand());
    }

    #[test]
    fn preload_restores_loading_the_model_at_start() {
        for profile in ["low", "balanced", "fast"] {
            let yaml = format!("runtime:\n  resource_profile: {profile}\nembeddings:\n  preload: true\n");
            let r = BrokConfig::from_yaml(&yaml).unwrap().resources();
            assert!(!r.loads_on_demand(), "{profile}");
            assert_eq!(r.unload_after, None, "{profile}");
        }
        let lazy =
            BrokConfig::from_yaml("runtime:\n  resource_profile: fast\nembeddings:\n  preload: false\n").unwrap();
        assert!(lazy.resources().loads_on_demand());
    }

    #[test]
    fn the_template_and_an_old_config_resolve_to_the_default() {
        let template = BrokConfig::from_yaml(crate::config::DEFAULT_TEMPLATE).unwrap();
        assert_eq!(template.resources(), Resources::of(ResourceProfile::Balanced));
        // A file written by brok 0.9, with the old batch size.
        let old = BrokConfig::from_yaml("embeddings:\n  batch_size: 16\n").unwrap();
        assert_eq!(old.resources().embed_batch_size, 16);
        assert_eq!(old.resources().file_batch, 512);
    }

    #[test]
    fn explicit_keys_win_over_every_profile() {
        let yaml = |profile: &str| {
            format!(
                "runtime:\n  resource_profile: {profile}\nindex:\n  max_parallel_files: 3\n  max_inflight_bytes: 1000\n\
                 embeddings:\n  batch_size: 2\n  threads: 5\n  unload_after_secs: 9\n"
            )
        };
        for profile in ["low", "balanced", "fast"] {
            let r = BrokConfig::from_yaml(&yaml(profile)).unwrap().resources();
            assert_eq!(r.parallel_files, Some(3), "{profile}");
            assert_eq!(r.inflight_bytes, Some(1000), "{profile}");
            assert_eq!(r.embed_batch_size, 2, "{profile}");
            assert_eq!(r.embed_threads, Some(5), "{profile}");
            assert_eq!(r.unload_after, Some(Duration::from_secs(9)), "{profile}");
        }
    }

    #[test]
    fn auto_and_zero_turn_a_profile_limit_off() {
        let config = BrokConfig::from_yaml(
            "runtime:\n  resource_profile: low\nindex:\n  max_parallel_files: auto\n  max_inflight_bytes: 0\n\
             embeddings:\n  threads: auto\n  unload_after_secs: 0\n",
        )
        .unwrap();
        let r = config.resources();
        assert_eq!((r.parallel_files, r.inflight_bytes, r.embed_threads, r.unload_after), (None, None, None, None));
        assert!(r.lazy_model, "the profile still loads on demand");
        // The other profile values stay.
        assert_eq!(r.file_batch, 64);
    }

    #[test]
    fn the_profiles_are_ordered_by_what_they_may_use() {
        let (low, balanced, fast) = (
            Resources::of(ResourceProfile::Low),
            Resources::of(ResourceProfile::Balanced),
            Resources::of(ResourceProfile::Fast),
        );
        assert!(low.file_batch < balanced.file_batch && balanced.file_batch < fast.file_batch);
        assert!(low.chunk_batch < balanced.chunk_batch && balanced.chunk_batch < fast.chunk_batch);
        assert!(low.vector_job_chunks < balanced.vector_job_chunks);
        assert!(low.inflight_bytes.is_some() && balanced.inflight_bytes.is_none());
        assert!(low.loads_on_demand() && balanced.loads_on_demand() && fast.loads_on_demand());
        assert!(fast.unload_after.is_none(), "fast keeps the model once loaded");
        assert_eq!(fast.embed_batch_size, 1, "a CPU gains nothing from a larger batch");
    }

    #[test]
    fn fast_batches_texts_on_a_gpu_only() {
        let gpu = BrokConfig::from_yaml("runtime:\n  resource_profile: fast\nembeddings:\n  device: cuda\n").unwrap();
        assert_eq!(gpu.resources().embed_batch_size, 4);
        let cpu = BrokConfig::from_yaml("runtime:\n  resource_profile: fast\nembeddings:\n  device: cpu\n").unwrap();
        assert_eq!(cpu.resources().embed_batch_size, 1);
    }

    #[test]
    fn a_default_runtime_section_is_not_written_and_a_chosen_one_is() {
        let mut config = BrokConfig::default();
        assert!(!serde_yaml_ng::to_string(&config).unwrap().contains("runtime"));
        config.runtime.resource_profile = ResourceProfile::Low;
        let text = serde_yaml_ng::to_string(&config).unwrap();
        assert!(text.contains("runtime:") && text.contains("resource_profile: low"), "{text}");
        assert_eq!(BrokConfig::from_yaml(&text).unwrap(), config);
    }

    #[test]
    fn the_summary_names_the_profile_and_what_overrides_it() {
        assert_eq!(
            BrokConfig::default().resources().summary(),
            "balanced (model loaded when needed, freed after 300s idle)"
        );
        let low =
            BrokConfig::from_yaml("runtime:\n  resource_profile: low\nindex:\n  max_parallel_files: auto\n").unwrap();
        let text = low.resources().summary();
        assert!(text.starts_with("low (") && text.contains("8 MiB in flight"), "{text}");
        assert!(!text.contains("files at a time"), "auto lifts the profile's limit: {text}");
    }

    #[test]
    fn bad_values_are_refused() {
        for yaml in [
            "runtime:\n  resource_profile: turbo\n",
            "index:\n  max_parallel_files: 0\n",
            "index:\n  max_parallel_files: many\n",
            "embeddings:\n  threads: 0\n",
            "embeddings:\n  batch_size: 0\n",
        ] {
            assert!(BrokConfig::from_yaml(yaml).is_err(), "{yaml}");
        }
    }
}
