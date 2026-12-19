# 0048. Qwen3-Embedding-0.6B (ONNX int8, 768-dim Matryoshka) as an opt-in embedding model

- **Status**: Accepted (2026-12-19): opt-in first
- **Date**: 2026-12-18
- Issues: brokspace/brok#679 (profiles and provenance), #680 (embedder), #681 (pinned artifacts, `brok init`), #682 (benchmark)

## Context

brok embeds with `nomic-embed-text-v1.5`: an English BERT model (WordPiece, 512 tokens, mean pooling, task prefixes). Questions in Portuguese, Spanish or CJK about English code retrieve poorly, and its code coverage is incidental. `Qwen3-Embedding-0.6B` (Alibaba Qwen, June 2025) is multilingual (100+ languages, including programming languages), tops MTEB multilingual and MTEB-Code for its size, and was trained with Matryoshka Representation Learning, so its 1024-dim output can be cut to 768 without retraining. 768 is the width every existing index stores (`FixedSizeList<Float32>(768)`), so the storage schema, sync format and LanceDB tables do not change.

Every partition manifest (`files.json`) already records `embedding: {model, dims}`; opening a partition for writing discards and rebuilds one made with other settings, and `brok sync pull` refuses snapshot partitions whose embedding differs from `brok.yml`. What was missing is a typed notion of which models exist, and a way to change the default without changing the model of workspaces that exist.

## Decision

1. **Model profiles.** `brok_core::config::EmbeddingModel` lists the supported models (`nomic-embed-text-v1.5`, `qwen3-embedding-0.6b`) with their facts (native width, valid Matryoshka widths). `embeddings.model` stays a string in `brok.yml`.
2. **Old configs keep their model.** The serde default of `embeddings.model` stays `nomic-embed-text-v1.5`, so a `brok.yml` without the key, or a binary upgrade, never re-embeds an index. The `brok init` template also writes `nomic-embed-text-v1.5`; `qwen3-embedding-0.6b` is opt-in with `brok init --model qwen3-embedding-0.6b` or an `embeddings.model` edit.
3. **Provenance is shown.** `brok status` and `brok doctor` compare the model and width each partition was built with to `brok.yml` and warn, with `brok index --rebuild` as the fix, when they differ.
4. **Inference** (#680), as the model card and the ONNX export prescribe: byte-level BPE `tokenizer.json`, whose post-processor appends `<|endoftext|>`; documents with no prefix; queries as `Instruct: Given a code search query, retrieve relevant code snippets or documentation\nQuery:{query}`; last-token pooling on the last non-padding position; first 768 dimensions; L2 normalization.
5. **Artifacts are pinned** (#681): Hugging Face URLs name a commit, not `main`, and every file has a byte size and SHA-256 that the download checks before it is renamed into place.

### Artifacts and licensing

| | nomic-embed-text-v1.5 (int8) | Qwen3-Embedding-0.6B (int8) |
|---|---|---|
| ONNX file | `onnx/model_quantized.onnx`, ~137 MB | `onnx/model_int8.onnx`, 613,527,539 bytes, one file (no `.onnx_data`) |
| tokenizer | `tokenizer.json`, ~0.7 MB | `tokenizer.json`, 11,423,705 bytes |
| Source | `nomic-ai/nomic-embed-text-v1.5` | `onnx-community/Qwen3-Embedding-0.6B-ONNX` at commit `c25a394dd583836952667c12f008335071b3f43d` |
| SHA-256 (model) | pinned in #681 | `6d0ea863f78b4a84afa3c7fcba1ec341572b5e28121aef77b7092b1dfdf679c7` |
| SHA-256 (tokenizer) | pinned in #681 | `def76fb086971c7867b829c23a26261e38d9d74e02139253b38aeb9df8b4b50a` (identical to the official `Qwen/Qwen3-Embedding-0.6B` file) |
| License | Apache-2.0 | Apache-2.0 (verified on `Qwen/Qwen3-Embedding-0.6B`, tag `license:apache-2.0`). The onnx-community conversion carries no license tag of its own; as a derivative of Apache-2.0 weights it may be redistributed with the license and notice. |

The download grows from about 140 MB to about 625 MB, and the model's resident memory from about 200 MB to about 700 MB. Text-only (`embeddings.enabled: false`) and nomic remain one line of `brok.yml` away.

### Corrections to the roadmap

- **Inputs.** The ONNX export is a decoder graph with a KV cache: besides `input_ids`, `attention_mask` and `position_ids` it requires 56 `past_key_values.{0..27}.{key,value}` inputs (`[batch, 8, past, 128]`), fed empty (`past = 0`), and it returns `present.*` outputs.
- **Sequence length.** The roadmap asked for 8192 tokens. The `present.*` outputs alone take 28 layers x 2 x 8 heads x 128 x 4 bytes, about 224 KiB per token: 1.8 GiB for one 8192-token text, before attention. brok keeps 512 tokens, as for nomic: the embedding text starts with path, symbol and signature, and BM25 covers long tails.
- **Query format.** The official format is `Query:{query}` with no space after the colon.

## Evaluation

`scripts/embedding-eval/` (docs/benchmarks.md, #682): 600 Rust functions of this repository, English queries from
their doc comments and 24 hand translations per language, both models through the same pipeline as brok.

| | nomic | qwen3 |
|---|---|---|
| Recall@5 English (600) | 0.69 | 0.84 |
| Recall@5 Portuguese / Spanish / Chinese (24) | 0.46 / 0.58 / 0.33 | 0.75 / 0.75 / 0.83 |
| Query latency, CPU 4 threads | 14 ms | 81 ms |
| Indexing | 7.5 chunks/s | 2.4 chunks/s |
| Peak RSS | 0.4 GB | 1.2 GB |

Scores are fused by rank (RRF) and pack floors are relative, so the lower raw cosines of Qwen3 need no calibration.
A brok-bench scenario with the model was not added: the runners would download 614 MB per cache miss, and the
`qwen3 model (onnx)` CI job already runs the model end to end.

## Maintainer decision (2026-12-19)

- **Opt-in first.** Qwen3 ships in 0.35.0 as an opt-in model; nomic stays the default of the `brok.yml` template and of
  files without the key. The numbers above (+15 points English Recall@5, +29 to +50 for other languages) weigh against
  4.5x the download, 3x the memory, about 6x the query latency and a third of the indexing speed on CPU. Making Qwen3
  the default for new workspaces is revisited after field feedback; it is one line of the template.
- **No mirror.** The files stay on upstream Hugging Face (`onnx-community/Qwen3-Embedding-0.6B-ONNX`), pinned by commit
  `c25a394dd583836952667c12f008335071b3f43d` and SHA-256, so they cannot change under brok. A Brokspace-controlled
  mirror is not set up for now.

## Consequences

- Existing workspaces are untouched; switching model is an explicit `brok.yml` edit followed by a rebuild, and `brok status`/`brok doctor` say so.
- Team members on different models cannot share a snapshot; `brok sync pull` already refuses with a message naming both models.
- `--no-default-features` builds keep working: the model code is behind the `onnx` feature.
