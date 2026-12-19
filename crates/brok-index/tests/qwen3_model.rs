//! Qwen3-Embedding-0.6B end to end, with the real model (614 MB).
//!
//! Ignored by default. Run it where the model is downloaded:
//! `BROK_MODELS_DIR=<dir holding qwen3-embedding-0.6b/> cargo test -p brok-index --test qwen3_model -- --ignored`

#![cfg(feature = "onnx")]

use std::path::Path;

use brok_core::config::{EmbeddingModel, EmbeddingsConfig};
use brok_index::{EmbedKind, load_embedder};

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
#[ignore = "needs the Qwen3-Embedding-0.6B model files (BROK_MODELS_DIR)"]
fn portuguese_questions_find_english_code() {
    let config = EmbeddingsConfig {
        model: EmbeddingModel::Qwen3Embedding0_6B.id().into(),
        batch_size: Some(4), // ignored: qwen3 embeds one text per run
        ..EmbeddingsConfig::default()
    };
    let embedder = load_embedder(&config, Path::new("/nonexistent")).unwrap().unwrap();
    assert_eq!(embedder.dims(), 768);
    assert_eq!(embedder.model_id(), "qwen3-embedding-0.6b");

    let docs: Vec<String> = [
        "fn validate_token(token: &str, key: &DecodingKey) -> Result<Claims> {\n    let data = decode::<Claims>(token, key, &Validation::new(Algorithm::HS256))?;\n    Ok(data.claims)\n}",
        "export function formatCurrency(value: number, locale = 'en-US'): string {\n  return new Intl.NumberFormat(locale, { style: 'currency', currency: 'USD' }).format(value);\n}",
        "def resize_image(path, width, height):\n    img = Image.open(path)\n    return img.resize((width, height))",
    ]
    .map(String::from)
    .to_vec();
    let queries: Vec<String> =
        ["onde validamos o token jwt", "dónde se valida el token jwt", "JWT 토큰은 어디에서 검증하나요"]
            .map(String::from)
            .to_vec();

    let d = embedder.embed(&docs, EmbedKind::Document).unwrap();
    let q = embedder.embed(&queries, EmbedKind::Query).unwrap();
    for v in d.iter().chain(&q) {
        assert_eq!(v.len(), 768);
        assert!((v.iter().map(|x| x * x).sum::<f32>().sqrt() - 1.0).abs() < 1e-4);
    }
    for (query, qv) in queries.iter().zip(&q) {
        let scores: Vec<f32> = d.iter().map(|dv| cosine(qv, dv)).collect();
        println!("{query}: {scores:?}");
        assert!(scores[0] > scores[1] && scores[0] > scores[2], "{query}: {scores:?}");
    }
    // Vectors do not depend on the other texts of a call.
    let alone = embedder.embed(&docs[..1], EmbedKind::Document).unwrap();
    let batched = embedder.embed(&docs, EmbedKind::Document).unwrap();
    assert!(cosine(&alone[0], &batched[0]) > 0.999);
}
