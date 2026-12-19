# Embedding model evaluation

A throwaway-sized harness behind ADR 0048: it compares `nomic-embed-text-v1.5` and `qwen3-embedding-0.6b` on code
retrieval from English and translated (Portuguese, Spanish, Chinese) questions. `emb.py` mirrors brok's Rust
pipelines (`crates/brok-index/src/embed/`): prefixes or instruction, padding, position ids, empty KV cache, pooling,
768-dim truncation, L2 normalization, 512 tokens. It is Python so it runs on machines whose glibc is too old for
the prebuilt ONNX Runtime that `ort` links.

The corpus is the brok repository itself: Rust functions that have a `///` doc comment, without the comment. A
function's query is the first line of its comment (English, every function) or a hand translation of it
(`queries.json`, 24 functions). Recall@5 counts a query when its function is among the 5 nearest of the corpus.

```sh
pip install onnxruntime tokenizers numpy
python3 extract.py <brok checkout> corpus.json
python3 evaluate.py "$PWD" nomic <models>/nomic-embed-text-v1.5 corpus.json queries.json 600
python3 evaluate.py "$PWD" qwen3 <models>/qwen3-embedding-0.6b corpus.json queries.json 600
```

Download the models with `brok model download nomic-embed-text-v1.5` and `brok model download qwen3-embedding-0.6b`
(`brok model status` shows where they are).
