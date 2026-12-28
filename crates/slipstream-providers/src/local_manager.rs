use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use slipstream_core::SovereigntyMode;
use std::path::{Path, PathBuf};

/// Routes mutable weights, captures, and state cleanly across platforms.
/// Respects `SLIPSTREAM_APPDATA_ROOT`, defaulting to `~/Library/Application Support/Slipstream`
/// on macOS, `%LOCALAPPDATA%\Slipstream` on Windows, and `$XDG_DATA_HOME/slipstream` (or
/// `~/.local/share/slipstream`) on Linux.
pub fn default_appdata_root() -> PathBuf {
    if let Ok(override_root) = std::env::var("SLIPSTREAM_APPDATA_ROOT")
        && !override_root.trim().is_empty()
    {
        return PathBuf::from(override_root.trim());
    }
    if cfg!(target_os = "macos")
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Slipstream");
    }
    if cfg!(target_os = "windows")
        && let Ok(local_app_data) = std::env::var("LOCALAPPDATA")
        && !local_app_data.trim().is_empty()
    {
        return PathBuf::from(local_app_data).join("Slipstream");
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("slipstream");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("slipstream");
    }
    std::env::temp_dir().join("slipstream-appdata")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelPack {
    pub id: String,
    pub role: &'static str,
    pub hf_repo: &'static str,
    pub filename: &'static str,
    pub license: &'static str,
    pub size_mb: u32,
    pub commercial_safe: bool,
}

pub fn default_jevk5_model_path() -> PathBuf {
    default_appdata_root()
        .join("models")
        .join("jevk5-4b-v0.3-Q4_K_M.gguf")
}

pub fn find_llama_server_binary() -> Option<PathBuf> {
    for candidate in [
        "/opt/homebrew/bin/llama-server",
        "/usr/local/bin/llama-server",
    ] {
        let p = Path::new(candidate);
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let bin = dir.join("llama-server");
            if bin.exists() {
                return Some(bin);
            }
        }
    }
    None
}

pub fn builtin_local_model_packs() -> Vec<LocalModelPack> {
    vec![
        LocalModelPack {
            id: "parakeet-v3-onnx".into(),
            role: "voice-stt",
            hf_repo: "onnx-community/parakeet-tdt-0.6b-v3",
            filename: "model_quantized.onnx",
            license: "CC-BY-4.0",
            size_mb: 670,
            commercial_safe: true,
        },
        LocalModelPack {
            id: "laya-v0.6-gguf".into(),
            role: "system1-decider",
            hf_repo: "ggml-org/Laya-GGUF",
            filename: "laya-v0.6-q8_0.gguf",
            license: "Apache-2.0",
            size_mb: 420,
            commercial_safe: true,
        },
        LocalModelPack {
            id: "jevk5-4b-gguf".into(),
            role: "system1-decider",
            hf_repo: "alibiserikbay/JevK5-GGUF",
            filename: "jevk5-4b-v0.3-Q4_K_M.gguf",
            license: "Apache-2.0",
            size_mb: 2580,
            commercial_safe: true,
        },
        LocalModelPack {
            id: "strands-decider-2b".into(),
            role: "system1-decider",
            hf_repo: "ArminBurkhardt/strands-decider-2B-qwen3.5-v1-2610-GGUF",
            filename: "strands-decider-2b-q4_k_m.gguf",
            license: "Apache-2.0",
            size_mb: 1340,
            commercial_safe: true,
        },
        LocalModelPack {
            id: "groundgui-8b-gguf".into(),
            role: "vision-grounder",
            hf_repo: "mradermacher/GroundGUI-8B-GGUF",
            filename: "GroundGUI-8B.Q4_K_M.gguf",
            license: "Apache-2.0",
            size_mb: 5120,
            commercial_safe: true,
        },
        LocalModelPack {
            id: "qwen3-vl-4b-gguf".into(),
            role: "vision-planner",
            hf_repo: "Qwen/Qwen3-VL-8B-Instruct-GGUF",
            filename: "qwen3-vl-4b-instruct-q4_k_m.gguf",
            license: "Apache-2.0",
            size_mb: 2890,
            commercial_safe: true,
        },
    ]
}

pub fn verify_sha256_bytes(bytes: &[u8], expected_hex: &str) -> bool {
    let mut h = Sha256::new();
    h.update(bytes);
    let actual: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    actual.eq_ignore_ascii_case(expected_hex.trim())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredEndpoint {
    pub name: String,
    pub url: String,
    pub reachable: bool,
    pub latency_ms: Option<f64>,
    pub models: Vec<String>,
}

/// Probes loopback local inference servers (Ollama `:11434`, LM Studio `:1234`,
/// MonstarX Studio / llama-server `:8080`, Local Whisper/Parakeet `:8178`) and,
/// when `SovereigntyMode` permits non-loopback LAN/Tailscale, Switchyard (`:18100`).
pub async fn discover_local_and_private_endpoints(
    sovereignty: SovereigntyMode,
    switchyard_url: Option<&str>,
) -> Vec<DiscoveredEndpoint> {
    let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    let builder = if sovereignty == SovereigntyMode::LocalAirGap {
        builder
            .no_proxy()
            .resolve_to_addrs("localhost", &slipstream_core::LOCALHOST_ADDRS)
    } else {
        builder
    };
    let client = builder
        .timeout(std::time::Duration::from_millis(450))
        .build()
        .expect("discovery client");

    let mut targets = vec![
        (
            "System-1 JevK5 Metal (:18179)",
            "http://127.0.0.1:18179/health",
        ),
        ("Ollama (Local)", "http://127.0.0.1:11434/api/tags"),
        ("LM Studio (Local)", "http://127.0.0.1:1234/v1/models"),
        (
            "MonstarX Studio / llama.cpp (Local)",
            "http://127.0.0.1:8080/v1/models",
        ),
        ("Local STT Server (:8178)", "http://127.0.0.1:8178/health"),
    ];
    let sw_formatted;
    if let Some(sw) = switchyard_url {
        sw_formatted = format!("{}/models", sw.trim_end_matches('/'));
        if sovereignty.verify_endpoint_url(&sw_formatted).is_ok() {
            targets.push(("Switchyard Private GPU (:18100)", &sw_formatted));
        }
    }

    let mut out = Vec::new();
    for (name, url) in targets {
        if sovereignty.verify_endpoint_url(url).is_err() {
            continue;
        }
        let t0 = std::time::Instant::now();
        match client.get(url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                let json: serde_json::Value = resp.json().await.unwrap_or_default();
                let mut models = Vec::new();
                if let Some(arr) = json.get("data").and_then(|v| v.as_array()) {
                    for m in arr.iter().take(12) {
                        if let Some(id) = m.get("id").and_then(|v| v.as_str()) {
                            models.push(id.to_string());
                        }
                    }
                } else if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
                    for m in arr.iter().take(12) {
                        if let Some(id) = m.get("name").and_then(|v| v.as_str()) {
                            models.push(id.to_string());
                        }
                    }
                }
                out.push(DiscoveredEndpoint {
                    name: name.into(),
                    url: url.into(),
                    reachable: true,
                    latency_ms: Some(ms),
                    models,
                });
            }
            _ => {
                out.push(DiscoveredEndpoint {
                    name: name.into(),
                    url: url.into(),
                    reachable: false,
                    latency_ms: None,
                    models: vec![],
                });
            }
        }
    }
    out
}
