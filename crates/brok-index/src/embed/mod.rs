//! Local text embeddings.
//!
//! Two models run in-process on ONNX Runtime (feature `onnx`):
//! `nomic-embed-text-v1.5` ([`nomic`], the model of a `brok.yml` without
//! `embeddings.model`) and `Qwen3-Embedding-0.6B` ([`qwen3`], ADR 0048). Weights are downloaded once
//! into `.brokspace/cache/models/` (or `$BROK_MODELS_DIR` to share them
//! between workspaces).

mod lazy;
#[cfg(feature = "onnx")]
mod nomic;
#[cfg(feature = "onnx")]
mod qwen3;

pub use lazy::{LazyEmbedder, Loader};

use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "onnx")]
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result, bail};
use brok_core::BrokConfig;
use brok_core::config::{EmbeddingModel, EmbeddingsConfig, IndexConfig, ModelVariant};
use brok_core::resources::{ResourceProfile, Resources};
use futures::StreamExt;
use tokio::io::AsyncWriteExt;

/// Environment variable overriding the model cache directory.
pub use brok_core::user::MODELS_DIR_ENV;

const NOMIC_BASE_URL: &str = "https://huggingface.co/nomic-ai/nomic-embed-text-v1.5/resolve/main";
/// The int8 ONNX export of Qwen3-Embedding-0.6B, pinned to a commit so the
/// files cannot change under a released brok (ADR 0048).
const QWEN3_BASE_URL: &str =
    "https://huggingface.co/onnx-community/Qwen3-Embedding-0.6B-ONNX/resolve/c25a394dd583836952667c12f008335071b3f43d";

/// What a text is used for; nomic models are trained with task prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedKind {
    /// Indexed content.
    Document,
    /// Search query.
    Query,
}

/// A text embedding model.
pub trait Embedder: Send + Sync {
    /// Output dimensions.
    fn dims(&self) -> usize;
    /// Model identifier.
    fn model_id(&self) -> &str;
    /// Embeds texts into L2-normalized vectors. Blocking (CPU/GPU bound):
    /// call it from `spawn_blocking` in async code.
    fn embed(&self, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>>;
}

/// Local files of a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    /// Model directory.
    pub dir: PathBuf,
    /// ONNX graph.
    pub model: PathBuf,
    /// HuggingFace `tokenizer.json`.
    pub tokenizer: PathBuf,
    remote: Vec<(String, PathBuf)>,
}

impl ModelFiles {
    /// Where the configured model lives: a copy already inside the workspace
    /// (older installs) wins, otherwise the per-user cache shared by every
    /// workspace ([`MODELS_DIR_ENV`] or the OS cache directory).
    pub fn locate(workspace_models_dir: &Path, config: &EmbeddingsConfig) -> Result<Self> {
        let profile = config.profile()?;
        let id = profile.id();
        let local = workspace_models_dir.join(id);
        let dir = if std::env::var_os(MODELS_DIR_ENV).is_none() && local.join("tokenizer.json").is_file() {
            local
        } else {
            brok_core::user::models_dir().unwrap_or_else(|| workspace_models_dir.to_path_buf()).join(id)
        };
        let (base, onnx_name) = match (profile, config.variant) {
            (EmbeddingModel::NomicEmbedTextV1_5, ModelVariant::Quantized) => (NOMIC_BASE_URL, "model_quantized.onnx"),
            (EmbeddingModel::NomicEmbedTextV1_5, ModelVariant::Full) => (NOMIC_BASE_URL, "model.onnx"),
            (EmbeddingModel::Qwen3Embedding0_6B, ModelVariant::Quantized) => (QWEN3_BASE_URL, "model_int8.onnx"),
            (EmbeddingModel::Qwen3Embedding0_6B, ModelVariant::Full) => {
                bail!("{id} is available as int8 weights only: set embeddings.variant: quantized")
            }
        };
        if !profile.supports_dims(config.dimensions) {
            bail!("{id} cannot produce {} dimensions (embeddings.dimensions)", config.dimensions);
        }
        let model = dir.join(onnx_name);
        let tokenizer = dir.join("tokenizer.json");
        let remote = vec![
            (format!("{base}/tokenizer.json"), tokenizer.clone()),
            (format!("{base}/onnx/{onnx_name}"), model.clone()),
        ];
        Ok(Self { dir, model, tokenizer, remote })
    }

    /// Whether every file is present.
    pub fn is_present(&self) -> bool {
        self.model.is_file() && self.tokenizer.is_file()
    }

    /// Downloads missing files. `progress(file, downloaded, total)` is
    /// called as bytes arrive.
    pub async fn download(&self, progress: &(dyn Fn(&str, u64, Option<u64>) + Send + Sync)) -> Result<()> {
        tokio::fs::create_dir_all(&self.dir).await.with_context(|| format!("creating {}", self.dir.display()))?;
        let client = reqwest::Client::builder()
            .user_agent(concat!("brok/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()?;
        for (url, path) in &self.remote {
            if path.is_file() {
                continue;
            }
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let response = client.get(url).send().await?.error_for_status().with_context(|| format!("GET {url}"))?;
            let total = response.content_length();
            let partial = path.with_extension("part");
            let mut file = tokio::fs::File::from_std(brok_core::fsutil::create_replacing(&partial)?);
            let mut stream = response.bytes_stream();
            let mut downloaded = 0u64;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.with_context(|| format!("downloading {name}"))?;
                file.write_all(&chunk).await?;
                downloaded += chunk.len() as u64;
                progress(&name, downloaded, total);
            }
            file.sync_all().await?;
            drop(file);
            tokio::fs::rename(&partial, path).await?;
        }
        Ok(())
    }
}

/// Loads the configured embedder with the behaviour of brok before resource
/// profiles: the model is read at once and kept. Returns `Ok(None)` when
/// embeddings are disabled, and an error when they are enabled but cannot be
/// loaded.
///
/// A model is loaded once per process: workspaces that use the same files and
/// settings share it.
pub fn load_embedder(config: &EmbeddingsConfig, workspace_models_dir: &Path) -> Result<Option<Arc<dyn Embedder>>> {
    let resources = Resources::resolve(ResourceProfile::Balanced, &IndexConfig::default(), config);
    load_with(config, workspace_models_dir, &resources)
}

/// [`load_embedder`] as the resource profile and keys of `config` ask: with
/// `low`, or with `embeddings.unload_after_secs`, the model is loaded when a
/// text first needs it and freed after a time without use.
pub fn load_embedder_for(config: &BrokConfig, workspace_models_dir: &Path) -> Result<Option<Arc<dyn Embedder>>> {
    load_with(&config.embeddings, workspace_models_dir, &config.resources())
}

fn load_with(
    config: &EmbeddingsConfig,
    workspace_models_dir: &Path,
    resources: &Resources,
) -> Result<Option<Arc<dyn Embedder>>> {
    if !config.enabled {
        return Ok(None);
    }
    let files = ModelFiles::locate(workspace_models_dir, config)?;
    if !files.is_present() {
        bail!(
            "embedding model not found in {} (run `brok model download`, or set embeddings.enabled: false)",
            files.dir.display()
        );
    }
    #[cfg(feature = "onnx")]
    {
        let tuning = Tuning { batch_size: resources.embed_batch_size, threads: resources.embed_threads };
        if resources.loads_on_demand() {
            let id = config.profile()?.id();
            let (dims, config) = (config.dimensions, config.clone());
            let load: Loader = Box::new(move || shared(&files, &config, tuning));
            let lazy: Arc<dyn Embedder> = LazyEmbedder::new(dims, id, resources.unload_after, load);
            return Ok(Some(lazy));
        }
        Ok(Some(loaded(&files, config, tuning)?))
    }
    #[cfg(not(feature = "onnx"))]
    {
        let _ = resources;
        bail!("this brok build has no ONNX support (feature `onnx`); set embeddings.enabled: false")
    }
}

/// What the profile and the keys of `brok.yml` ask of the model.
#[cfg(feature = "onnx")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tuning {
    /// Texts per inference batch.
    pub(crate) batch_size: usize,
    /// Threads of the model; `None`: the machine's, at most 8.
    pub(crate) threads: Option<usize>,
}

#[cfg(feature = "onnx")]
type Key = (PathBuf, usize, Tuning, brok_core::config::Device);

/// The embedder for `files` and `config`, loading it on first use and keeping
/// it for the life of the process.
#[cfg(feature = "onnx")]
fn loaded(files: &ModelFiles, config: &EmbeddingsConfig, tuning: Tuning) -> Result<Arc<dyn Embedder>> {
    static LOADED: Mutex<Vec<(Key, Arc<dyn Embedder>)>> = Mutex::new(Vec::new());
    let key: Key = (files.model.clone(), config.dimensions, tuning, config.device);
    let mut models = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, embedder)) = models.iter().find(|(k, _)| *k == key) {
        return Ok(Arc::clone(embedder));
    }
    let embedder = load_model(files, config, tuning)?;
    models.push((key, Arc::clone(&embedder)));
    Ok(embedder)
}

/// Like [`loaded`], but the process does not keep the model: workspaces that
/// are using it share it, and it goes when the last of them lets it go.
#[cfg(feature = "onnx")]
fn shared(files: &ModelFiles, config: &EmbeddingsConfig, tuning: Tuning) -> Result<Arc<dyn Embedder>> {
    use std::sync::Weak;
    static SHARED: Mutex<Vec<(Key, Weak<dyn Embedder>)>> = Mutex::new(Vec::new());
    let key: Key = (files.model.clone(), config.dimensions, tuning, config.device);
    let mut models = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    models.retain(|(_, model)| model.strong_count() > 0);
    if let Some(model) = models.iter().find(|(k, _)| *k == key).and_then(|(_, model)| model.upgrade()) {
        return Ok(model);
    }
    let embedder = load_model(files, config, tuning)?;
    models.push((key, Arc::downgrade(&embedder)));
    Ok(embedder)
}

/// Reads the model `config` names from `files`.
#[cfg(feature = "onnx")]
fn load_model(files: &ModelFiles, config: &EmbeddingsConfig, tuning: Tuning) -> Result<Arc<dyn Embedder>> {
    Ok(match config.profile()? {
        EmbeddingModel::NomicEmbedTextV1_5 => Arc::new(nomic::NomicEmbedder::load(files, config, tuning)?),
        EmbeddingModel::Qwen3Embedding0_6B => Arc::new(qwen3::Qwen3Embedder::load(files, config, tuning)?),
    })
}

/// Position ids of a right-padded `[batch, seq_len]` batch: the running count
/// of real tokens minus one, `0` on padding (decoder models such as Qwen3
/// take them as an input).
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub(crate) fn position_ids(mask: &[i64], seq_len: usize) -> Vec<i64> {
    let mut out = Vec::with_capacity(mask.len());
    for row in mask.chunks(seq_len.max(1)) {
        let mut seen = 0i64;
        for &m in row {
            seen += m;
            out.push(if m == 0 { 0 } else { (seen - 1).max(0) });
        }
    }
    out
}

/// Last-token pooling + Matryoshka truncation + L2 normalization, as
/// prescribed for Qwen3-Embedding: the hidden state of the last real token
/// (the appended `<|endoftext|>`), cut to `dims` before normalizing.
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub(crate) fn last_token_pool(hidden: &[f32], mask: &[i64], hidden_dim: usize, dims: usize) -> Vec<f32> {
    let last = mask.iter().rposition(|&m| m != 0).unwrap_or(0);
    let row = &hidden[last * hidden_dim..(last + 1) * hidden_dim];
    let mut out: Vec<f32> = row.iter().take(dims).copied().collect();
    let norm = out.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-12);
    out.iter_mut().for_each(|v| *v /= norm);
    out
}

/// Mean pooling + layer norm + Matryoshka truncation + L2 normalization,
/// as prescribed for nomic-embed-text-v1.5.
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub(crate) fn postprocess(hidden: &[f32], mask: &[i64], seq_len: usize, hidden_dim: usize, dims: usize) -> Vec<f32> {
    let mut pooled = vec![0f32; hidden_dim];
    let mut count = 0f32;
    for (token, &m) in mask.iter().enumerate().take(seq_len) {
        if m == 0 {
            continue;
        }
        count += 1.0;
        let row = &hidden[token * hidden_dim..(token + 1) * hidden_dim];
        pooled.iter_mut().zip(row).for_each(|(acc, v)| *acc += v);
    }
    let count = count.max(1.0);
    pooled.iter_mut().for_each(|v| *v /= count);

    let mean = pooled.iter().sum::<f32>() / hidden_dim as f32;
    let var = pooled.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / hidden_dim as f32;
    let std = (var + 1e-5).sqrt();
    let mut out: Vec<f32> = pooled.iter().take(dims).map(|v| (v - mean) / std).collect();

    let norm = out.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-12);
    out.iter_mut().for_each(|v| *v /= norm);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postprocess_pools_masks_and_normalizes() {
        // 2 tokens x 4 dims, second token masked out.
        let hidden = [1.0, 2.0, 3.0, 4.0, 100.0, 100.0, 100.0, 100.0];
        let v = postprocess(&hidden, &[1, 0], 2, 4, 2);
        assert_eq!(v.len(), 2);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
        assert!(v[0] < 0.0 && v[1] < 0.0, "below-mean dims are negative after layer norm: {v:?}");
    }

    #[test]
    fn position_ids_count_real_tokens_and_zero_padding() {
        // Two right-padded rows of 4: lengths 4 and 2.
        let mask = [1, 1, 1, 1, 1, 1, 0, 0];
        assert_eq!(position_ids(&mask, 4), vec![0, 1, 2, 3, 0, 1, 0, 0]);
        assert_eq!(position_ids(&[0, 0], 2), vec![0, 0], "an empty row stays at 0");
    }

    #[test]
    fn last_token_pool_reads_the_last_real_token_and_truncates() {
        // 3 tokens x 4 dims; the third is padding.
        let hidden = [9.0, 9.0, 9.0, 9.0, 3.0, 4.0, 100.0, 100.0, 7.0, 7.0, 7.0, 7.0];
        let v = last_token_pool(&hidden, &[1, 1, 0], 4, 2);
        assert_eq!(v.len(), 2);
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6, "{v:?}");
        // At full width: 768 of 1024, unit norm.
        let hidden: Vec<f32> = (0..2 * 1024).map(|i| (i % 7) as f32 - 3.0).collect();
        let v = last_token_pool(&hidden, &[1, 1], 1024, 768);
        assert_eq!(v.len(), 768);
        assert!((v.iter().map(|x| x * x).sum::<f32>().sqrt() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn locate_knows_both_models() {
        let qwen =
            EmbeddingsConfig { model: EmbeddingModel::Qwen3Embedding0_6B.id().into(), ..EmbeddingsConfig::default() };
        let files = ModelFiles::locate(Path::new("/m"), &qwen).unwrap();
        assert!(files.model.ends_with("qwen3-embedding-0.6b/model_int8.onnx"), "{}", files.model.display());
        assert!(files.remote.iter().all(|(url, _)| url.contains("/resolve/c25a394d")), "pinned to a commit");
        let full = EmbeddingsConfig { variant: ModelVariant::Full, ..qwen.clone() };
        assert!(ModelFiles::locate(Path::new("/m"), &full).is_err());
        let wide = EmbeddingsConfig { dimensions: 2048, ..qwen };
        assert!(ModelFiles::locate(Path::new("/m"), &wide).is_err());
    }

    #[test]
    fn locate_rejects_unknown_models() {
        let config = EmbeddingsConfig { model: "other".into(), ..EmbeddingsConfig::default() };
        assert!(ModelFiles::locate(Path::new("/m"), &config).is_err());
        let files = ModelFiles::locate(Path::new("/m"), &EmbeddingsConfig::default()).unwrap();
        assert!(files.model.ends_with("model_quantized.onnx"));
    }
}
