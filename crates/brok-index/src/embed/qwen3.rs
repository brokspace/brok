//! Qwen3-Embedding-0.6B on ONNX Runtime (ADR 0048).
//!
//! The model is a decoder: the export takes a KV cache (fed empty) and
//! position ids, and the embedding is the hidden state of the last real token,
//! the `<|endoftext|>` the tokenizer appends. Its 1024 dimensions are cut to
//! the configured Matryoshka width before L2 normalization.

use std::borrow::Cow;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use brok_core::config::EmbeddingsConfig;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionInputValue};
use ort::value::Tensor;
use tokenizers::{PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};

use super::nomic::{environment, execution_providers};
use super::{EmbedKind, Embedder, ModelFiles, Tuning, last_token_pool, position_ids};

/// Longest input in tokens. The model accepts 32k, but the export returns the
/// KV cache of every layer (about 224 KiB per token), and the embedding text
/// starts with path, symbol and signature; BM25 covers long tails.
const MAX_TOKENS: usize = 512;
/// `<|endoftext|>`: appended by the tokenizer, used for padding.
const PAD_ID: u32 = 151_643;
const PAD_TOKEN: &str = "<|endoftext|>";
/// Key/value heads and head width of the KV cache inputs (config.json).
const KV_HEADS: usize = 8;
const HEAD_DIM: usize = 128;
/// The instruction queries get; documents are embedded as they are.
const QUERY_INSTRUCTION: &str = "Given a code search query, retrieve relevant code snippets or documentation";

/// The text the model sees for `text` (the model card's format, with no space
/// after `Query:`).
pub(super) fn format(text: &str, kind: EmbedKind) -> Cow<'_, str> {
    match kind {
        EmbedKind::Document => Cow::Borrowed(text),
        EmbedKind::Query => Cow::Owned(format!("Instruct: {QUERY_INSTRUCTION}\nQuery:{text}")),
    }
}

pub(super) struct Qwen3Embedder {
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    input_names: Vec<String>,
    dims: usize,
    batch_size: usize,
}

impl Qwen3Embedder {
    pub(super) fn load(files: &ModelFiles, config: &EmbeddingsConfig, tuning: Tuning) -> Result<Self> {
        let environment = environment()?;
        let threads =
            tuning.threads.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get().min(8)));
        let mut builder = Session::builder(&environment)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(ort::Error::<()>::from)?
            .with_intra_threads(threads)
            .map_err(ort::Error::<()>::from)?
            .with_execution_providers(execution_providers(config.device))
            .map_err(ort::Error::<()>::from)?;
        let session =
            builder.commit_from_file(&files.model).with_context(|| format!("loading {}", files.model.display()))?;
        let input_names: Vec<String> = session.inputs().iter().map(|input| input.name().to_owned()).collect();
        if !session.outputs().iter().any(|o| o.name() == "last_hidden_state") {
            bail!("{} has no `last_hidden_state` output; is it a Qwen3-Embedding export?", files.model.display());
        }

        let mut tokenizer = Tokenizer::from_file(&files.tokenizer).map_err(|e| anyhow!("loading tokenizer: {e}"))?;
        tokenizer.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            direction: PaddingDirection::Right,
            pad_id: PAD_ID,
            pad_token: PAD_TOKEN.to_owned(),
            ..Default::default()
        }));
        tokenizer
            .with_truncation(Some(TruncationParams { max_length: MAX_TOKENS, ..Default::default() }))
            .map_err(|e| anyhow!("configuring tokenizer: {e}"))?;

        tracing::info!(model = %files.model.display(), dims = config.dimensions, "embedding model loaded");
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            input_names,
            dims: config.dimensions,
            // One text per run: the int8 export quantizes activations per
            // tensor, so a text's vector would depend on the texts batched
            // with it (cosine 0.94 against the same text alone).
            batch_size: 1,
        })
    }

    fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
        let encodings = self.tokenizer.encode_batch(texts, true).map_err(|e| anyhow!("tokenizing: {e}"))?;
        let batch = encodings.len();
        let seq_len = encodings.first().map_or(0, |e| e.get_ids().len());
        if batch == 0 || seq_len == 0 {
            return Ok(vec![vec![0.0; self.dims]; batch]);
        }

        let mut ids = Vec::with_capacity(batch * seq_len);
        let mut mask = Vec::with_capacity(batch * seq_len);
        for encoding in &encodings {
            ids.extend(encoding.get_ids().iter().map(|&id| i64::from(id)));
            mask.extend(encoding.get_attention_mask().iter().map(|&m| i64::from(m)));
        }
        let positions = position_ids(&mask, seq_len);
        let shape = [batch, seq_len];
        let mut inputs: Vec<(Cow<'_, str>, SessionInputValue<'_>)> = Vec::with_capacity(self.input_names.len());
        for name in &self.input_names {
            let value: SessionInputValue<'_> = match name.as_str() {
                "input_ids" => Tensor::from_array((shape, ids.clone()))?.into(),
                "attention_mask" => Tensor::from_array((shape, mask.clone()))?.into(),
                "position_ids" => Tensor::from_array((shape, positions.clone()))?.into(),
                past if past.starts_with("past_key_values.") => {
                    // No earlier tokens: an empty cache.
                    Tensor::from_array(([batch, KV_HEADS, 0, HEAD_DIM], Vec::<f32>::new()))?.into()
                }
                other => bail!("unexpected model input `{other}`"),
            };
            inputs.push((Cow::Owned(name.clone()), value));
        }

        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let outputs = session.run(inputs)?;
        let (out_shape, hidden) = outputs["last_hidden_state"].try_extract_tensor::<f32>()?;
        let hidden_dim = usize::try_from(*out_shape.last().context("empty output shape")?)?;
        if self.dims > hidden_dim {
            bail!("embeddings.dimensions is {} but the model outputs {hidden_dim}", self.dims);
        }

        Ok((0..batch)
            .map(|b| {
                let start = b * seq_len * hidden_dim;
                let rows = &hidden[start..start + seq_len * hidden_dim];
                last_token_pool(rows, &mask[b * seq_len..(b + 1) * seq_len], hidden_dim, self.dims)
            })
            .collect())
    }
}

impl Embedder for Qwen3Embedder {
    fn dims(&self) -> usize {
        self.dims
    }

    fn model_id(&self) -> &str {
        brok_core::config::EmbeddingModel::Qwen3Embedding0_6B.id()
    }

    fn embed(&self, texts: &[String], kind: EmbedKind) -> Result<Vec<Vec<f32>>> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(self.batch_size) {
            vectors.extend(self.embed_batch(batch.iter().map(|t| format(t, kind).into_owned()).collect())?);
        }
        Ok(vectors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_get_the_instruction_and_documents_nothing() {
        assert_eq!(format("fn a() {}", EmbedKind::Document), "fn a() {}");
        assert_eq!(
            format("onde validamos o token jwt", EmbedKind::Query),
            "Instruct: Given a code search query, retrieve relevant code snippets or documentation\nQuery:onde validamos o token jwt"
        );
    }
}
