//! Local LLM discovery and model recommendation.
//!
//! Brokspace works with any OpenAI-compatible endpoint, and is tuned for the
//! two most common local servers: Ollama (`localhost:11434`) and LM Studio
//! (`localhost:1234`). The hardware tiers follow the local LLM guide in
//! `docs/local-llm.md`.

use std::time::Duration;

use brok_core::config::LlmProvider;
use serde::{Deserialize, Serialize};

/// A local server that answered `GET /v1/models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Provider key in `brok.yml` (`ollama` or `lmstudio`).
    pub provider: &'static str,
    /// Human name.
    pub label: &'static str,
    /// OpenAI-compatible base URL.
    pub base_url: &'static str,
    /// Models the server can serve.
    pub models: Vec<String>,
}

/// Known local servers, in order of preference.
pub const KNOWN: [(&str, &str, &str); 2] =
    [("ollama", "Ollama", "http://localhost:11434/v1"), ("lmstudio", "LM Studio", "http://localhost:1234/v1")];

/// A hosted OpenAI-compatible provider whose key lives in an environment
/// variable. Only the variable's name is ever read into the configuration,
/// never its value, and no other tool's credential files are consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hosted {
    /// Provider key in `brok.yml`.
    pub provider: &'static str,
    /// Human name.
    pub label: &'static str,
    /// Variable that holds the API key.
    pub variable: &'static str,
    /// OpenAI-compatible base URL.
    pub base_url: &'static str,
    /// Model offered by default.
    pub model: &'static str,
}

/// Hosted providers detected from their key variable.
pub const HOSTED: [Hosted; 7] = [
    Hosted {
        provider: "openai",
        label: "OpenAI",
        variable: "OPENAI_API_KEY",
        base_url: "https://api.openai.com/v1",
        model: "gpt-4.1-mini",
    },
    Hosted {
        provider: "anthropic",
        label: "Anthropic",
        variable: "ANTHROPIC_API_KEY",
        base_url: "https://api.anthropic.com/v1",
        model: "claude-sonnet-5-5",
    },
    Hosted {
        provider: "deepseek",
        label: "DeepSeek",
        variable: "DEEPSEEK_API_KEY",
        base_url: "https://api.deepseek.com/v1",
        model: "deepseek-chat",
    },
    Hosted {
        provider: "groq",
        label: "Groq",
        variable: "GROQ_API_KEY",
        base_url: "https://api.groq.com/openai/v1",
        model: "llama-3.3-70b-versatile",
    },
    Hosted {
        provider: "openrouter",
        label: "OpenRouter",
        variable: "OPENROUTER_API_KEY",
        base_url: "https://openrouter.ai/api/v1",
        model: "openrouter/auto",
    },
    Hosted {
        provider: "gemini",
        label: "Gemini",
        variable: "GEMINI_API_KEY",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        model: "gemini-2.5-flash",
    },
    Hosted {
        provider: "mistral",
        label: "Mistral",
        variable: "MISTRAL_API_KEY",
        base_url: "https://api.mistral.ai/v1",
        model: "codestral-latest",
    },
];

/// The hosted providers whose key variable is set and not empty, checked
/// through `is_set` so tests need not touch the process environment.
pub fn detect_hosted(is_set: impl Fn(&str) -> bool) -> Vec<Hosted> {
    HOSTED.into_iter().filter(|h| is_set(h.variable)).collect()
}

/// Whether the variable is set to a non-empty value (the value is dropped
/// right away).
pub fn env_set(var: &str) -> bool {
    std::env::var_os(var).is_some_and(|v| !v.is_empty())
}

/// The entry `brok.yml` gets for a hosted provider: the variable's name,
/// never the key.
pub fn hosted_entry(hosted: &Hosted) -> LlmProvider {
    LlmProvider { api_key_env: Some(hosted.variable.to_owned()), ..LlmProvider::openai(hosted.base_url, hosted.model) }
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

/// Lists the models of an OpenAI-compatible endpoint (`None` when it does
/// not answer within a second or two).
pub async fn list_models(base_url: &str) -> Option<Vec<String>> {
    let client = reqwest::Client::builder().timeout(Duration::from_millis(1500)).build().ok()?;
    let response = client.get(format!("{}/models", base_url.trim_end_matches('/'))).send().await.ok()?;
    let list: ModelList = response.error_for_status().ok()?.json().await.ok()?;
    let mut models: Vec<String> = list.data.into_iter().map(|m| m.id).collect();
    models.sort();
    Some(models)
}

/// Whether the configured model can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    /// The server answers and has the model.
    Ready,
    /// The server does not answer.
    Unreachable,
    /// The server answers without the model.
    NotInstalled,
    /// The variable that holds the API key is not set, or the provider names
    /// only a secret that is not stored or not granted to brok-agent.
    MissingKey,
    /// `llm.default` names no provider.
    NotConfigured,
    /// A server elsewhere that was not contacted.
    Unchecked,
}

/// Whether requests to the provider would go without the key it needs. A
/// provider that names only `api_key_secret` has its key when the secret is
/// stored for the workspace at `root` (or globally) and granted to
/// brok-agent there.
pub fn missing_key(provider: &LlmProvider, root: Option<&std::path::Path>) -> bool {
    match (&provider.api_key_env, &provider.api_key_secret, root) {
        (None, Some(secret), Some(root)) => !secret_ready(root, secret),
        _ => provider.key_missing(),
    }
}

/// Whether brok-agent of the workspace at `root` receives the secret `name`:
/// stored and granted. Reads the index and the grants, never the value.
pub fn secret_ready(root: &std::path::Path, name: &str) -> bool {
    let stored = brok_core::secrets::SecretStore::open().is_ok_and(|store| store.find(Some(root), name).is_some());
    stored && brok_core::trust::Trust::user().is_some_and(|trust| trust.secret(root, brok_shard::SYSTEM_AGENT, name))
}

/// Checks the key variable, then asks the server for its models.
pub async fn check(provider: &LlmProvider, root: Option<&std::path::Path>) -> ModelState {
    if missing_key(provider, root) {
        return ModelState::MissingKey;
    }
    match list_models(&provider.base_url).await {
        Some(models) if models.is_empty() || has_model(&models, &provider.model) => ModelState::Ready,
        Some(_) => ModelState::NotInstalled,
        None => ModelState::Unreachable,
    }
}

/// Whether the server of `base_url` runs on this machine.
pub fn is_this_machine(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).ok().is_some_and(|url| {
        url.host_str().is_some_and(|host| {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        })
    })
}

/// The default-model rule: Ollama when it answers, otherwise the first local
/// server detected. Hosted providers and agent CLIs are never chosen by it:
/// they become the default only when the user picks them.
pub fn default_server(servers: &[Server]) -> Option<usize> {
    servers.iter().position(|s| s.provider == "ollama").or(if servers.is_empty() { None } else { Some(0) })
}

/// Probes every known local server concurrently.
pub async fn probe() -> Vec<Server> {
    let probes = KNOWN.map(|(provider, label, base_url)| async move {
        list_models(base_url).await.map(|models| Server { provider, label, base_url, models })
    });
    futures_join(probes).await.into_iter().flatten().collect()
}

async fn futures_join<F: std::future::Future>(futures: [F; 2]) -> [F::Output; 2] {
    let [a, b] = futures;
    let (a, b) = tokio::join!(a, b);
    [a, b]
}

/// What the machine can run comfortably.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hardware {
    /// Total system memory in GiB.
    pub ram_gb: u64,
    /// Dedicated NVIDIA GPU memory in GiB, when detectable.
    pub vram_gb: Option<u64>,
    /// Apple Silicon: memory is unified, so RAM doubles as VRAM.
    pub apple_silicon: bool,
}

/// Reads total memory and, when `nvidia-smi` is available, GPU memory.
pub fn detect_hardware() -> Hardware {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let ram_gb = system.total_memory() / (1024 * 1024 * 1024);
    let vram_gb = std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().parse::<u64>().ok()).max())
        .map(|mib| mib / 1024);
    let apple_silicon = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    Hardware { ram_gb, vram_gb, apple_silicon }
}

/// A model size class from the local LLM guide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier {
    /// e.g. "7B to 9B".
    pub size: &'static str,
    /// Recommended Ollama model.
    pub ollama_model: &'static str,
    /// What to search for in LM Studio.
    pub lmstudio_hint: &'static str,
    /// Good alternatives.
    pub alternatives: &'static [&'static str],
    /// Why this tier was picked.
    pub reason: String,
}

/// Picks the largest tier that answers in reasonable time.
///
/// With a GPU (6 GB+ of NVIDIA memory, or Apple Silicon's unified memory)
/// memory decides: 14B-class with 12 GB VRAM or 32 GB, 7B-class with 6 GB
/// VRAM or 16 GB. On the CPU alone speed decides: a laptop reads a review
/// prompt into a 7B model at ~15 tokens/s, minutes per answer, so CPU-only
/// machines get one size smaller: 7B with 32 GB, 3B with 16 GB.
pub fn recommend(hardware: Hardware) -> Tier {
    let vram = hardware.vram_gb.unwrap_or(0);
    // Reported totals are slightly below the marketing size (16 GB -> 15.x GiB).
    let (ram_mid, ram_high) = (15, 30);
    let ram = hardware.ram_gb;
    let gpu = vram >= 6 || hardware.apple_silicon;
    let memory = if hardware.apple_silicon { "unified memory" } else { "RAM" };
    let note = if vram > 0 {
        vram_note(vram)
    } else if hardware.apple_silicon {
        String::new()
    } else {
        ", no GPU found".to_owned()
    };
    let reason = format!("{ram} GB {memory}{note}");
    let tier = |size, ollama_model, lmstudio_hint, alternatives| Tier {
        size,
        ollama_model,
        lmstudio_hint,
        alternatives,
        reason: reason.clone(),
    };

    if vram >= 12 || (gpu && ram >= ram_high) {
        tier(
            "14B to 32B",
            "qwen2.5-coder:14b",
            "Qwen2.5-Coder-14B-Instruct (Q4_K_M)",
            &["deepseek-r1:32b", "qwen2.5-coder:7b"],
        )
    } else if (gpu && ram >= ram_mid) || vram >= 6 || ram >= ram_high {
        tier("7B to 9B", "qwen2.5-coder:7b", "Qwen2.5-Coder-7B-Instruct (Q4_K_M)", &["llama3:8b", "deepseek-r1:8b"])
    } else if ram >= ram_mid {
        tier("3B", "qwen2.5-coder:3b", "Qwen2.5-Coder-3B-Instruct (Q4_K_M)", &["llama3.2:3b", "qwen2.5-coder:7b"])
    } else {
        tier("1B to 3B", "qwen2.5-coder:1.5b", "Qwen2.5-Coder-1.5B-Instruct (Q4_K_M)", &["llama3.2:3b"])
    }
}

fn vram_note(vram: u64) -> String {
    if vram > 0 { format!(", {vram} GB GPU memory") } else { String::new() }
}

/// Whether `models` already contains `wanted` (Ollama adds `:latest`).
pub fn has_model(models: &[String], wanted: &str) -> bool {
    models.iter().any(|m| m == wanted || m.strip_suffix(":latest") == Some(wanted))
}

/// Picks the best installed model: the recommended one, else any coder
/// model, else the first one.
pub fn pick_installed(models: &[String], recommended: &str) -> Option<String> {
    if has_model(models, recommended) {
        return Some(recommended.to_owned());
    }
    models.iter().find(|m| m.contains("coder")).or_else(|| models.first()).cloned()
}

/// How to install a local server on this OS.
pub fn install_instructions() -> Vec<String> {
    let ollama = if cfg!(windows) {
        "winget install Ollama.Ollama        (or download from https://ollama.com)"
    } else if cfg!(target_os = "macos") {
        "brew install ollama                 (or download from https://ollama.com)"
    } else {
        "curl -fsSL https://ollama.com/install.sh | sh"
    };
    vec![
        format!("Ollama (recommended): {ollama}"),
        "LM Studio (graphical): https://lmstudio.ai, then Developer > Start Server".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(provider: &'static str) -> Server {
        Server { provider, label: provider, base_url: "http://localhost/v1", models: Vec::new() }
    }

    #[test]
    fn ollama_is_the_default_when_present() {
        assert_eq!(default_server(&[server("lmstudio"), server("ollama")]), Some(1));
        assert_eq!(default_server(&[server("ollama"), server("lmstudio")]), Some(0));
    }

    #[test]
    fn otherwise_the_first_detected_local_server() {
        assert_eq!(default_server(&[server("lmstudio"), server("other")]), Some(0));
        assert_eq!(default_server(&[]), None);
    }

    fn hw(ram_gb: u64, vram_gb: Option<u64>) -> Hardware {
        Hardware { ram_gb, vram_gb, apple_silicon: false }
    }

    #[test]
    fn detects_each_hosted_key_variable() {
        for hosted in HOSTED {
            let found = detect_hosted(|var| var == hosted.variable);
            assert_eq!(found, vec![hosted], "{}", hosted.variable);
            let entry = hosted_entry(&hosted);
            assert_eq!(entry.api_key_env.as_deref(), Some(hosted.variable));
            assert!(entry.base_url.starts_with("https://"), "{}", entry.base_url);
        }
        assert!(detect_hosted(|_| false).is_empty());
        let vars: Vec<_> = detect_hosted(|_| true).iter().map(|h| h.variable).collect();
        for var in ["OPENAI", "ANTHROPIC", "DEEPSEEK", "GROQ", "OPENROUTER", "GEMINI", "MISTRAL"] {
            assert!(vars.contains(&format!("{var}_API_KEY").as_str()), "{var}");
        }
    }

    #[test]
    fn hosted_keys_go_to_their_own_owner_without_asking() {
        for hosted in HOSTED {
            let key =
                brok_core::trust::KeyUse { variable: hosted.variable.to_owned(), base_url: hosted.base_url.to_owned() };
            assert!(brok_core::trust::is_expected(&key), "{}", hosted.provider);
        }
    }

    #[test]
    fn only_loopback_servers_are_on_this_machine() {
        for url in ["http://localhost:11434/v1", "http://127.0.0.1:1234/v1", "http://[::1]:8080/v1"] {
            assert!(is_this_machine(url), "{url}");
        }
        for url in ["https://api.example.com/v1", "http://192.168.1.2:11434/v1", "http://localhost.example.com", "nope"]
        {
            assert!(!is_this_machine(url), "{url}");
        }
    }

    #[test]
    fn tiers_follow_the_local_llm_guide() {
        let model = |hardware| recommend(hardware).ollama_model;
        let apple = |ram_gb| Hardware { ram_gb, vram_gb: None, apple_silicon: true };
        // GPU: memory decides.
        assert_eq!(model(hw(8, Some(8))), "qwen2.5-coder:7b");
        assert_eq!(model(hw(15, Some(8))), "qwen2.5-coder:7b");
        assert_eq!(model(hw(31, Some(8))), "qwen2.5-coder:14b");
        assert_eq!(model(hw(16, Some(12))), "qwen2.5-coder:14b");
        assert_eq!(model(apple(15)), "qwen2.5-coder:7b");
        assert_eq!(model(apple(31)), "qwen2.5-coder:14b");
        // CPU only (or a small GPU): one size smaller, for speed.
        assert_eq!(model(hw(7, None)), "qwen2.5-coder:1.5b");
        assert_eq!(model(hw(15, None)), "qwen2.5-coder:3b");
        assert_eq!(model(hw(15, Some(4))), "qwen2.5-coder:3b");
        assert_eq!(model(hw(31, None)), "qwen2.5-coder:7b");
        assert_eq!(model(apple(8)), "qwen2.5-coder:1.5b");
    }

    #[test]
    fn the_reason_says_when_no_gpu_was_found() {
        assert_eq!(recommend(hw(15, None)).reason, "15 GB RAM, no GPU found");
        assert_eq!(recommend(hw(15, Some(8))).reason, "15 GB RAM, 8 GB GPU memory");
    }

    #[test]
    fn model_matching() {
        let models = vec!["llama3:8b".to_owned(), "qwen2.5-coder:7b".to_owned()];
        assert!(has_model(&models, "qwen2.5-coder:7b"));
        assert!(has_model(&["qwen2.5-coder:7b:latest".to_owned()], "qwen2.5-coder:7b"));
        assert_eq!(pick_installed(&models, "qwen2.5-coder:14b").unwrap(), "qwen2.5-coder:7b");
        assert_eq!(pick_installed(&["llama3:8b".to_owned()], "x").unwrap(), "llama3:8b");
        assert!(pick_installed(&[], "x").is_none());
    }
}
