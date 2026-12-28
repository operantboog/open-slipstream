use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use uuid::Uuid;

fn credentials_io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) const SETTINGS_CHANGED: &str =
    "Model settings changed. Check Models before sending another command.";

/// A receipt for a settings snapshot. It holds neither prompts nor authentication material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SavedRoute {
    path: PathBuf,
    revision: Uuid,
}

impl SavedRoute {
    pub(crate) fn check(&self) -> Result<(), String> {
        settings_for_request(&self.path, Some(self.revision)).map(drop)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredentials {
    // Rotate even when only an API key changed. Never derive the UI receipt from a key.
    #[serde(default)]
    pub(crate) settings_nonce: Uuid,
    #[serde(skip)]
    pub(crate) saved_route: Option<SavedRoute>,
    #[serde(default)]
    pub selected_envelope: Option<String>, // "local" | "remote" | "subscription" | "cloud"
    #[serde(default = "default_provider")]
    pub active_provider: String,
    #[serde(default = "default_model")]
    pub active_model: String,
    #[serde(default)]
    pub provider_models: BTreeMap<String, String>,
    #[serde(default)]
    pub custom_base_url: String,
    #[serde(default)]
    pub api_keys: BTreeMap<String, String>,
    #[serde(default = "default_remote_url")]
    pub remote_server_url: String,
    #[serde(default)]
    pub remote_model: Option<String>,
    #[serde(default)]
    pub remote_bearer_token: Option<String>,
    #[serde(default)]
    pub local_server_url: String,
    #[serde(default)]
    pub local_model: Option<String>,
    #[serde(default)]
    pub chatgpt_mode: Option<String>, // "codex_cli" | "oauth"
    #[serde(default)]
    pub claude_connected: bool,
    #[serde(default = "default_true")]
    pub system1_enabled: bool,
    #[serde(default = "default_system1_mode")]
    pub system1_mode: String, // "local" | "api"
    #[serde(default = "default_system1_dialect")]
    pub system1_dialect: String, // "decisions" | "systemone" | "openai_chat"
    #[serde(default)]
    pub system1_base_url: String,
    #[serde(default)]
    pub system1_model: String,
    #[serde(default)]
    pub system1_api_key: Option<String>,
    #[serde(default)]
    pub system1_local_model_path: String,
    #[serde(default = "default_true")]
    pub ask_before_irreversible: bool,
    #[serde(default = "default_true")]
    pub budget_guard_enabled: bool,
    #[serde(default = "default_budget_cap_cents")]
    pub session_budget_cap_cents: u64,
    #[serde(default = "default_true")]
    pub idle_auto_pause_enabled: bool,
    #[serde(default = "default_idle_auto_pause_secs")]
    pub idle_auto_pause_secs: u64,
    #[serde(default)]
    pub realtime_gpu_enabled: bool,
    #[serde(default = "default_realtime_gpu_protocol")]
    pub realtime_gpu_protocol: String, // "openai_stream" | "ninfer_serialized"
    #[serde(default)]
    pub realtime_gpu_url: String,
    #[serde(default)]
    pub realtime_gpu_model: String,
    #[serde(default)]
    pub realtime_gpu_api_key: Option<String>,
    #[serde(default = "default_true")]
    pub realtime_gpu_fallback_to_primary: bool,
}

fn default_realtime_gpu_protocol() -> String {
    "openai_stream".into()
}

fn default_budget_cap_cents() -> u64 {
    200
}

fn default_idle_auto_pause_secs() -> u64 {
    25
}

fn default_true() -> bool {
    true
}

fn default_system1_mode() -> String {
    "local".into()
}

fn default_system1_dialect() -> String {
    "openai_chat".into()
}

fn default_provider() -> String {
    "openai".into()
}

fn default_model() -> String {
    "gpt-6.1-terra".into()
}

fn default_remote_url() -> String {
    "http://your-gpu-host:8000/v1".into()
}

pub fn normalize_openai_base_url(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/completions", "/models"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim_end_matches('/').to_string();
        }
    }
    s
}

/// Parse the normalized base exactly as the HTTP client will. This route
/// supports HTTP(S) only, even though other adapters also allow WebSockets.
pub(crate) fn decision_endpoint(
    base: &str,
) -> Option<(reqwest::Url, slipstream_core::SovereigntyMode)> {
    use slipstream_core::SovereigntyMode;
    let endpoint = slipstream_core::sanitize_gateway_url(base).ok()?;
    let url = reqwest::Url::parse(base).ok()?;
    if !matches!(url.scheme(), "http" | "https") || endpoint.port == 0 {
        return None;
    }
    let scope = if endpoint.is_loopback_host() {
        SovereigntyMode::LocalAirGap
    } else {
        SovereigntyMode::FrontierLive
    };
    // A declined loopback address must never become a cloud route.
    scope.verify_endpoint_url(base).ok()?;
    Some((url, scope))
}

/// Validates an HTTP(S) model or Real-Time GPU endpoint across all three
/// sovereignty boundaries:
/// - Loopback (`127.0.0.1` / `localhost` / `::1`) -> `LocalAirGap` (`http` or `https`)
/// - Private LAN / Tailscale (`RFC1918`, `100.64.0.0/10`, IPv6 ULA, `.ts.net`, `.local`) ->
///   `PrivateSelfHosted` (`http` or `https`)
/// - Public internet hosts -> `FrontierLive` (strictly `https://` only)
pub(crate) fn private_or_frontier_endpoint(
    base: &str,
) -> Option<(reqwest::Url, slipstream_core::SovereigntyMode)> {
    use slipstream_core::SovereigntyMode;
    let endpoint = slipstream_core::sanitize_gateway_url(base).ok()?;
    let url = reqwest::Url::parse(base).ok()?;
    if !matches!(url.scheme(), "http" | "https") || endpoint.port == 0 {
        return None;
    }
    let scope = if endpoint.is_loopback_host() {
        SovereigntyMode::LocalAirGap
    } else if endpoint.is_private_or_tailscale_host() {
        SovereigntyMode::PrivateSelfHosted
    } else {
        SovereigntyMode::FrontierLive
    };
    scope.verify_endpoint_url(base).ok()?;
    Some((url, scope))
}

pub fn normalize_realtime_gpu_url(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    for suffix in [
        "/v1/chat/serialized",
        "/chat/serialized",
        "/v1/chat/completions",
        "/chat/completions",
        "/v1/completions",
        "/completions",
        "/v1/models",
        "/models",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim_end_matches('/').to_string();
        }
    }
    s
}

pub fn normalize_realtime_gpu_protocol(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ninfer" | "ninfer_serialized" | "flashcua" | "flashcua_ninfer" => {
            "ninfer_serialized".into()
        }
        _ => "openai_stream".into(),
    }
}

fn canonical_realtime_base_key(raw: &str) -> Option<(String, String, u16, String)> {
    let norm = normalize_realtime_gpu_url(raw);
    let (url, _) = private_or_frontier_endpoint(&norm)?;
    let path = url
        .path()
        .trim_end_matches('/')
        .strip_suffix("/v1")
        .unwrap_or_else(|| url.path().trim_end_matches('/'))
        .to_string();
    Some((
        url.scheme().to_ascii_lowercase(),
        url.host_str()?.to_ascii_lowercase(),
        url.port_or_known_default()?,
        path,
    ))
}

pub(crate) fn same_realtime_gpu_base(old: &str, new: &str) -> bool {
    let old_n = normalize_realtime_gpu_url(old);
    let new_n = normalize_realtime_gpu_url(new);
    if old_n.is_empty() || new_n.is_empty() {
        return false;
    }
    old_n == new_n
        || matches!(
            (
                canonical_realtime_base_key(&old_n),
                canonical_realtime_base_key(&new_n)
            ),
            (Some(a), Some(b)) if a == b
        )
}

pub(crate) fn same_decision_base(old: &str, new: &str) -> bool {
    let old = normalize_openai_base_url(old);
    let new = normalize_openai_base_url(new);
    old == new
        || matches!(
            (decision_endpoint(&old), decision_endpoint(&new)),
            (Some(a), Some(b)) if a == b
        )
}

/// Validates that a local endpoint stays strictly on loopback (`127.0.0.1` / `::1` / `localhost`),
/// or is empty (auto-detect local Ollama, LM Studio, llama.cpp, vLLM/MLX-VLM, or Jan).
pub fn validate_loopback_local_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let normalized = normalize_openai_base_url(trimmed);
    slipstream_core::SovereigntyMode::LocalAirGap
        .verify_endpoint_url(&normalized)
        .map_err(|_| {
            "Local mode only allows loopback addresses (127.0.0.1, localhost, or [::1]). Use My remote server for LAN or Tailscale hosts.".to_string()
        })?;
    Ok(normalized)
}

impl Default for StoredCredentials {
    fn default() -> Self {
        Self {
            settings_nonce: Uuid::nil(),
            saved_route: None,
            selected_envelope: None,
            active_provider: default_provider(),
            active_model: default_model(),
            provider_models: BTreeMap::new(),
            custom_base_url: String::new(),
            api_keys: BTreeMap::new(),
            remote_server_url: default_remote_url(),
            remote_model: None,
            remote_bearer_token: None,
            local_server_url: String::new(),
            local_model: None,
            chatgpt_mode: None,
            claude_connected: false,
            system1_enabled: true,
            system1_mode: default_system1_mode(),
            system1_dialect: default_system1_dialect(),
            system1_base_url: String::new(),
            system1_model: String::new(),
            system1_api_key: None,
            system1_local_model_path: String::new(),
            ask_before_irreversible: true,
            budget_guard_enabled: true,
            session_budget_cap_cents: default_budget_cap_cents(),
            idle_auto_pause_enabled: true,
            idle_auto_pause_secs: default_idle_auto_pause_secs(),
            realtime_gpu_enabled: false,
            realtime_gpu_protocol: default_realtime_gpu_protocol(),
            realtime_gpu_url: String::new(),
            realtime_gpu_model: String::new(),
            realtime_gpu_api_key: None,
            realtime_gpu_fallback_to_primary: true,
        }
    }
}

impl StoredCredentials {
    // Include both public routes so legacy files with no write nonce still
    // distinguish a local selection from a subscription, URL or model change.
    pub(crate) fn settings_revision(&self) -> Uuid {
        use sha2::{Digest, Sha256};
        let routing = serde_json::json!([
            self.settings_nonce,
            self.effective_envelope(),
            self.active_provider,
            self.active_model,
            self.provider_models,
            self.custom_base_url,
            self.remote_server_url,
            self.remote_model,
            self.local_server_url,
            self.local_model,
            self.chatgpt_mode,
            self.claude_connected,
            self.system1_enabled,
            self.system1_mode,
            self.system1_dialect,
            self.system1_base_url,
            self.system1_model,
            self.system1_local_model_path,
            self.realtime_gpu_enabled,
            self.realtime_gpu_protocol,
            self.realtime_gpu_url,
            self.realtime_gpu_model,
            self.realtime_gpu_fallback_to_primary
        ]);
        let hash = Sha256::digest(routing.to_string().as_bytes());
        Uuid::from_bytes(hash[..16].try_into().expect("16-byte prefix"))
    }

    /// Reuse the computed selection on hot paths. Override probes still
    /// refer to the receipt read before applying their temporary settings.
    pub(crate) fn receipt(&self) -> Uuid {
        self.saved_route
            .as_ref()
            .map_or_else(|| self.settings_revision(), |r| r.revision)
    }

    pub(crate) fn check_receipt(&self) -> Result<(), String> {
        self.saved_route.as_ref().map_or(Ok(()), SavedRoute::check)
    }

    fn with_receipt(mut self, path: &Path) -> Self {
        self.saved_route = Some(SavedRoute {
            path: path.to_owned(),
            revision: self.settings_revision(),
        });
        self
    }

    pub(crate) fn codex_selected(&self) -> bool {
        self.chatgpt_mode.as_deref() == Some("codex_cli") && !self.claude_connected
    }

    pub(crate) fn check_subscription_choice(&self) -> Result<(), String> {
        if self.effective_envelope() == "subscription" && !self.codex_selected() {
            return Err("Choose Use Codex in Models to use ChatGPT, or select another model. Claude Code MCP previews commands separately.".into());
        }
        Ok(())
    }

    pub fn effective_envelope(&self) -> String {
        if let Some(env) = self.selected_envelope.as_deref().filter(|s| !s.is_empty()) {
            return env.to_string();
        }
        if !self.api_keys.is_empty() {
            "cloud".into()
        } else if self.chatgpt_mode.is_some() || self.claude_connected {
            "subscription".into()
        } else {
            "local".into()
        }
    }

    pub fn model_for_provider(&self, provider: &str) -> String {
        if let Some(saved) = self
            .provider_models
            .get(provider)
            .filter(|s| !s.trim().is_empty())
        {
            return saved.clone();
        }
        if self.active_provider == provider && !self.active_model.trim().is_empty() {
            return self.active_model.clone();
        }
        curated_models_for_provider(provider)
            .first()
            .map(|m| m.id.clone())
            .unwrap_or_else(default_model)
    }

    pub(crate) fn select_provider_model(&mut self, provider: Option<&str>, model: Option<&str>) {
        // Omission keeps the prior selection. An explicit empty value is
        // the local picker's Automatic option. "auto" can be a real ID.
        if provider.is_some_and(|p| p.trim().eq_ignore_ascii_case("local"))
            && model.is_some_and(|m| m.trim().is_empty())
        {
            self.local_model = None;
            return;
        }
        let model = model.map(str::trim).filter(|s| !s.is_empty());
        let provider = match provider.map(str::trim).filter(|s| !s.is_empty()) {
            Some(provider) => provider.to_ascii_lowercase(),
            None if model.is_some() => self.active_provider.clone(),
            None => return,
        };
        if matches!(provider.as_str(), "local" | "remote") {
            if let Some(model) = model {
                if provider == "local" {
                    self.local_model = Some(model.to_owned());
                } else {
                    self.remote_model = Some(model.to_owned());
                }
            }
            return;
        }

        // Older settings store the selected model only in active_model.
        // Keep it with its original provider when switching away.
        if self.active_provider != provider && !self.active_model.trim().is_empty() {
            let saved = self
                .provider_models
                .entry(self.active_provider.clone())
                .or_default();
            if saved.trim().is_empty() {
                saved.clone_from(&self.active_model);
            }
        }
        if let Some(model) = model {
            self.provider_models
                .insert(provider.clone(), model.to_owned());
        }
        // Resolve the destination while the active-model fallback still belongs
        // to the previous provider.
        self.active_model = self.model_for_provider(&provider);
        self.active_provider = provider;
    }

    pub fn resolve_api_key(&self, provider: &str) -> Option<String> {
        if let Some(k) = self.api_keys.get(provider).filter(|s| !s.trim().is_empty()) {
            return Some(k.trim().to_string());
        }
        let env_var = match provider {
            "openai" => "OPENAI_API_KEY",
            "anthropic" => "ANTHROPIC_API_KEY",
            "gemini" => "GEMINI_API_KEY",
            _ => "AI_GATEWAY_API_KEY",
        };
        std::env::var(env_var).ok().filter(|v| !v.trim().is_empty())
    }

    pub fn resolve_realtime_gpu_api_key(&self) -> Option<String> {
        if let Some(k) = self
            .realtime_gpu_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(k.to_string());
        }
        if let Ok(env_k) = std::env::var("SLIPSTREAM_REALTIME_GPU_API_KEY")
            && !env_k.trim().is_empty()
        {
            return Some(env_k.trim().to_string());
        }
        // Only reuse the saved remote_bearer_token when the normalized endpoint matches remote_server_url.
        if same_realtime_gpu_base(&self.realtime_gpu_url, &self.remote_server_url) {
            return self
                .remote_bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        None
    }

    pub fn realtime_gpu_configured(&self) -> bool {
        let base = normalize_realtime_gpu_url(&self.realtime_gpu_url);
        !base.is_empty() && private_or_frontier_endpoint(&base).is_some()
    }

    pub fn resolve_system1_api_key(&self) -> Option<String> {
        if let Some(k) = self
            .system1_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(k.to_string());
        }
        if let Ok(env_k) = std::env::var("SLIPSTREAM_DECISION_API_KEY")
            && !env_k.trim().is_empty()
        {
            return Some(env_k.trim().to_string());
        }
        self.shared_decision_key().map(|(_, key)| key)
    }

    // Both the request and the public hint use the same eligible provider.
    fn shared_decision_key(&self) -> Option<(&'static str, String)> {
        let base = normalize_openai_base_url(&self.system1_base_url);
        let (url, _) = decision_endpoint(&base)?;
        let (provider, label) = if url.scheme() == "https"
            && url.host_str() == Some("api.openai.com")
            && url.port_or_known_default() == Some(443)
        {
            ("openai", "OpenAI")
        } else if same_decision_base(&self.system1_base_url, &self.custom_base_url) {
            ("custom", "Custom API")
        } else {
            return None;
        };
        self.resolve_api_key(provider).map(|key| (label, key))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelChoice {
    pub id: String,
    pub label: String,
    pub note: String,
    pub live_verified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicAuthStatus {
    pub settings_revision: Uuid,
    pub selected_envelope: String,
    pub active_provider: String,
    pub active_model: String,
    pub provider_models: BTreeMap<String, String>,
    pub custom_base_url: String,
    pub saved_keys: BTreeMap<String, Option<String>>,
    pub remote_server_url: String,
    pub remote_model: String,
    pub remote_token_hint: Option<String>,
    pub local_server_url: String,
    pub local_model: String,
    pub codex_cli_available: bool,
    pub codex_selected: bool,
    // A saved preference cannot assert that an account is still signed in.
    pub codex_signed_in: Option<bool>,
    pub claude_cli_available: bool,
    pub chatgpt_connected: Option<bool>,
    pub chatgpt_method: Option<String>,
    pub claude_connected: bool,
    pub claude_mcp_command: String,
    pub accessibility_granted: bool,
    pub screen_capture_granted: bool,
    pub system1_enabled: bool,
    pub system1_mode: String,
    pub system1_dialect: String,
    pub system1_base_url: String,
    pub system1_model: String,
    pub system1_key_hint: Option<String>,
    pub system1_local_model_path: String,
    pub system1_ready: bool,
    pub system1_weights_installed: bool,
    pub system1_status_summary: String,
    pub realtime_gpu_enabled: bool,
    pub realtime_gpu_protocol: String,
    pub realtime_gpu_url: String,
    pub realtime_gpu_model: String,
    pub realtime_gpu_key_hint: Option<String>,
    pub realtime_gpu_fallback_to_primary: bool,
    pub realtime_gpu_configured: bool,
    pub guards: crate::guards::DesktopGuardSnapshot,
}

pub fn curated_models_for_provider(provider: &str) -> Vec<ModelChoice> {
    match provider {
        "openai" => vec![
            ModelChoice {
                id: "gpt-6.1-terra".into(),
                label: "GPT-6.1 Terra".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gpt-6.3-astra".into(),
                label: "GPT-6.3 Astra".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gpt-6.2-sol".into(),
                label: "GPT-6.2 Sol".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gpt-6-luna".into(),
                label: "GPT-6 Luna".into(),
                note: "Preset".into(),
                live_verified: false,
            },
        ],
        "anthropic" => vec![
            ModelChoice {
                id: "claude-sonnet-5.5".into(),
                label: "Claude Sonnet 5.5".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "claude-opus-5.5".into(),
                label: "Claude Opus 5.5".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "claude-haiku-5.5".into(),
                label: "Claude Haiku 5.5".into(),
                note: "Preset".into(),
                live_verified: false,
            },
        ],
        "gemini" => vec![
            ModelChoice {
                id: "gemini-4-neon".into(),
                label: "Gemini 4 Neon".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gemini-4-hydrogen".into(),
                label: "Gemini 4 Hydrogen".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gemini-4-carbon".into(),
                label: "Gemini 4 Carbon".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gemini-3.5-flash-lite".into(),
                label: "Gemini 3.5 Flash-Lite".into(),
                note: "Preset".into(),
                live_verified: false,
            },
        ],
        "remote" => vec![
            ModelChoice {
                id: "muse-glimmer-1.5-30b".into(),
                label: "Muse Glimmer 1.5 30B".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "qwen3-vl-8b".into(),
                label: "Qwen3-VL 8B".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "groundgui-8b".into(),
                label: "GroundGUI 8B".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "openjev-1.1".into(),
                label: "OpenJev 1.1".into(),
                note: "Preset".into(),
                live_verified: false,
            },
        ],
        _ => vec![
            ModelChoice {
                id: "qwen3-vl-8b".into(),
                label: "Qwen3-VL 8B".into(),
                note: "Preset".into(),
                live_verified: false,
            },
            ModelChoice {
                id: "gpt-6.1-terra".into(),
                label: "GPT-6.1 Terra".into(),
                note: "Preset".into(),
                live_verified: false,
            },
        ],
    }
}

pub(crate) struct LocalRuntime {
    pub label: &'static str,
    pub base: String,
    pub ollama: bool,
}

pub(crate) fn local_runtimes(raw: &str) -> Result<Vec<LocalRuntime>, String> {
    let base = validate_loopback_local_url(raw)?;
    if !base.is_empty() {
        return Ok(vec![LocalRuntime {
            label: "Local Server",
            ollama: reqwest::Url::parse(&base).ok().and_then(|u| u.port()) == Some(11434)
                && !base.ends_with("/v1"),
            base,
        }]);
    }
    Ok([
        ("Ollama", "http://127.0.0.1:11434", true),
        ("LM Studio", "http://127.0.0.1:1234/v1", false),
        ("llama.cpp", "http://127.0.0.1:8080/v1", false),
        ("vLLM / MLX", "http://127.0.0.1:8000/v1", false),
        ("Jan", "http://127.0.0.1:1337/v1", false),
    ]
    .into_iter()
    .map(|(label, base, ollama)| LocalRuntime {
        label,
        base: base.into(),
        ollama,
    })
    .collect())
}

// A loopback model request should finish at the configured server.
pub(crate) fn local_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .resolve_to_addrs("localhost", &slipstream_core::LOCALHOST_ADDRS)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
}

// Direct providers use custom key headers. Never forward them to a
// different destination, even when the original endpoint redirects.
pub(crate) fn direct_api_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
}

pub(crate) fn private_api_header(key: &str) -> Result<reqwest::header::HeaderValue, &'static str> {
    let mut header = reqwest::header::HeaderValue::from_str(key)
        .map_err(|_| "Check the saved API key in Models.")?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) fn gemini_request(
    client: &reqwest::Client,
    model: Option<&str>,
    key: &reqwest::header::HeaderValue,
) -> reqwest::RequestBuilder {
    const MODELS: &str = "https://generativelanguage.googleapis.com/v1beta/models";
    let builder = match model {
        Some(id) => client.post(format!("{MODELS}/{id}:generateContent")),
        None => client.get(MODELS),
    };
    builder.header("x-goog-api-key", key.clone())
}

impl LocalRuntime {
    pub async fn models(&self, client: &reqwest::Client) -> Option<Vec<String>> {
        let (path, list, key) = if self.ollama {
            ("api/tags", "models", "name")
        } else {
            ("models", "data", "id")
        };
        let url = format!("{}/{path}", self.base.trim_end_matches('/'));
        slipstream_core::SovereigntyMode::LocalAirGap
            .verify_endpoint_url(&url)
            .ok()?;
        let response = client.get(url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = response.json::<serde_json::Value>().await.ok()?;
        Some(
            body.get(list)?
                .as_array()?
                .iter()
                .filter_map(|entry| entry.get(key)?.as_str())
                .filter(|id| !id.trim().is_empty() && !id.to_ascii_lowercase().contains("embed"))
                .map(String::from)
                .collect(),
        )
    }
}

// The picker needs every catalog. Overlap only these read-only probes,
// keeping the same priority as the sequential inference path. Dropping
// the JoinSet also cancels pending probes when the request is abandoned.
async fn local_catalog(servers: Vec<LocalRuntime>) -> Vec<ModelChoice> {
    let Ok(client) = local_client()
        .connect_timeout(Duration::from_millis(350))
        .timeout(Duration::from_millis(900))
        .build()
    else {
        return Vec::new();
    };
    let mut tasks = tokio::task::JoinSet::new();
    let mut lists = vec![None; servers.len()];
    for (index, server) in servers.into_iter().enumerate() {
        let client = client.clone();
        tasks.spawn(async move { (index, server.label, server.models(&client).await) });
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok((index, label, Some(ids))) = result {
            lists[index] = Some((label, ids));
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (label, ids) in lists.into_iter().flatten() {
        for id in ids {
            if seen.insert(id.clone()) {
                out.push(ModelChoice {
                    label: id.clone(),
                    id,
                    note: format!("Listed by {label}"),
                    live_verified: true,
                });
            }
        }
    }
    out
}

pub async fn discover_provider_models(
    creds: &StoredCredentials,
    provider: &str,
) -> Vec<ModelChoice> {
    if provider == "local" {
        return local_catalog(local_runtimes(&creds.local_server_url).unwrap_or_default()).await;
    }
    let mut out = curated_models_for_provider(provider);
    let mut seen: BTreeSet<String> = out.iter().map(|m| m.id.clone()).collect();

    let builder = match provider {
        "gemini" | "anthropic" => direct_api_client(),
        _ => reqwest::Client::builder(),
    };
    let client = match builder.timeout(Duration::from_millis(3200)).build() {
        Ok(c) => c,
        Err(_) => return out,
    };

    match provider {
        "openai" | "custom" | "remote" => {
            let (url, token_opt) = if provider == "openai" {
                (
                    "https://api.openai.com/v1/models".to_string(),
                    creds.resolve_api_key("openai"),
                )
            } else if provider == "remote" {
                (
                    format!(
                        "{}/models",
                        normalize_openai_base_url(&creds.remote_server_url)
                    ),
                    creds.remote_bearer_token.clone(),
                )
            } else if !creds.custom_base_url.trim().is_empty() {
                (
                    format!(
                        "{}/models",
                        normalize_openai_base_url(&creds.custom_base_url)
                    ),
                    creds.resolve_api_key("custom"),
                )
            } else {
                return out;
            };

            let mut req = client.get(&url);
            if let Some(tok) = token_opt {
                req = req.bearer_auth(tok);
            } else if provider == "openai" {
                return out;
            }

            if let Ok(resp) = req.send().await
                && resp.status().is_success()
                && let Ok(val) = resp.json::<serde_json::Value>().await
                && let Some(arr) = val.get("data").and_then(|d| d.as_array())
            {
                let mut live_ids: Vec<String> = arr
                    .iter()
                    .filter_map(|item| item.get("id").and_then(|s| s.as_str()).map(String::from))
                    .filter(|id| is_relevant_interactive_model(provider, id))
                    .collect();
                live_ids.sort();
                live_ids.reverse();

                for m in &mut out {
                    if live_ids.iter().any(|lid| lid == &m.id) {
                        m.live_verified = true;
                    }
                }
                for id in live_ids.into_iter().take(18) {
                    if seen.insert(id.clone()) {
                        out.push(ModelChoice {
                            label: humanize_model_id(&id),
                            id,
                            note: "Available on your account".into(),
                            live_verified: true,
                        });
                    }
                }
            }
        }
        "anthropic" => {
            if let Some(key) = creds.resolve_api_key("anthropic")
                && let Ok(key) = private_api_header(&key)
                && let Ok(resp) = client
                    .get("https://api.anthropic.com/v1/models")
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01")
                    .send()
                    .await
                && resp.status().is_success()
                && let Ok(val) = resp.json::<serde_json::Value>().await
                && let Some(arr) = val.get("data").and_then(|d| d.as_array())
            {
                for item in arr.iter().take(14) {
                    if let Some(id) = item.get("id").and_then(|s| s.as_str()) {
                        let disp = item
                            .get("display_name")
                            .and_then(|s| s.as_str())
                            .unwrap_or(id);
                        if seen.insert(id.to_string()) {
                            out.push(ModelChoice {
                                id: id.to_string(),
                                label: disp.to_string(),
                                note: "Available on your account".into(),
                                live_verified: true,
                            });
                        }
                    }
                }
            }
        }
        "gemini" => {
            if let Some(key) = creds.resolve_api_key("gemini")
                && let Ok(key) = private_api_header(&key)
                && let Ok(resp) = gemini_request(&client, None, &key).send().await
                && resp.status().is_success()
                && let Ok(val) = resp.json::<serde_json::Value>().await
                && let Some(arr) = val.get("models").and_then(|d| d.as_array())
            {
                for item in arr.iter().take(40) {
                    let supports_gen = item
                        .get("supportedGenerationMethods")
                        .and_then(|m| m.as_array())
                        .map(|methods| {
                            methods
                                .iter()
                                .any(|m| m.as_str() == Some("generateContent"))
                        })
                        .unwrap_or(true);
                    if !supports_gen {
                        continue;
                    }
                    if let Some(raw_name) = item.get("name").and_then(|s| s.as_str()) {
                        let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                        if id.contains("embedding") || id.contains("aqa") {
                            continue;
                        }
                        let disp = item
                            .get("displayName")
                            .and_then(|s| s.as_str())
                            .unwrap_or(id);
                        for m in &mut out {
                            if m.id == id {
                                m.live_verified = true;
                            }
                        }
                        if seen.insert(id.to_string()) {
                            out.push(ModelChoice {
                                id: id.to_string(),
                                label: disp.to_string(),
                                note: "Available on your Gemini key".into(),
                                live_verified: true,
                            });
                        }
                    }
                }
            }
        }
        _ => {}
    }

    out
}

fn is_relevant_interactive_model(provider: &str, id: &str) -> bool {
    if provider != "openai" {
        return true;
    }
    let low = id.to_ascii_lowercase();
    let blocked = [
        "embedding",
        "whisper",
        "tts",
        "dall-e",
        "moderation",
        "babbage",
        "davinci",
        "audio",
        "transcribe",
        "search",
        "instruct",
    ];
    if blocked.iter().any(|b| low.contains(b)) {
        return false;
    }
    low.starts_with("gpt-")
        || low.starts_with("o3")
        || low.starts_with("o4")
        || low.contains("computer-use")
}

fn humanize_model_id(id: &str) -> String {
    id.to_string()
}

pub fn default_secrets_file() -> PathBuf {
    if let Ok(override_dir) = std::env::var("SLIPSTREAM_SECRETS_DIR") {
        return PathBuf::from(override_dir).join("credentials.json");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    #[cfg(target_os = "macos")]
    {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Slipstream")
            .join("secrets")
            .join("credentials.json")
    }
    #[cfg(not(target_os = "macos"))]
    {
        PathBuf::from(home)
            .join(".config")
            .join("slipstream")
            .join("secrets")
            .join("credentials.json")
    }
}

pub fn mask_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        let tail: String = chars
            .iter()
            .rev()
            .take(2)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .copied()
            .collect();
        format!("••••{tail}")
    } else {
        let head: String = chars.iter().take(4).collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}••••{tail}")
    }
}

fn backup_file_for(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

// Explicit backup-recovery fixture. No HTTP mutation or dispatch calls it.
#[cfg(test)]
fn try_load_existing_credentials(path: &Path) -> io::Result<Option<StoredCredentials>> {
    let bak = backup_file_for(path);
    if path.exists() {
        let raw = fs::read_to_string(path)?;
        if let Ok(parsed) = serde_json::from_str::<StoredCredentials>(&raw) {
            return Ok(Some(parsed));
        }
        // Primary exists but failed JSON parse: try .bak before failing closed!
        if bak.exists() {
            let raw_bak = fs::read_to_string(&bak)?;
            let parsed_bak = serde_json::from_str::<StoredCredentials>(&raw_bak)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            return Ok(Some(parsed_bak));
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Existing credentials.json is corrupt and no valid backup exists; refusing destructive overwrite",
        ));
    }
    if bak.exists() {
        let raw_bak = fs::read_to_string(&bak)?;
        if let Ok(parsed_bak) = serde_json::from_str::<StoredCredentials>(&raw_bak) {
            return Ok(Some(parsed_bak));
        }
    }
    Ok(None)
}

/// Backups can contain a previous provider. Only explicit maintenance of
/// saved keys may use them. A request needs the current primary settings.
fn read_current(path: &Path) -> io::Result<Option<StoredCredentials>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !backup_file_for(path).try_exists()? => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub fn load_credentials(path: &Path) -> StoredCredentials {
    let _guard = credentials_io_lock().lock();
    read_current(path).ok().flatten().unwrap_or_default()
}

/// Use the same read for receipt validation and request routing. Never
/// silently replace a failed read with a different model for a dispatch.
pub(crate) fn settings_for_request(
    path: &Path,
    expected: Option<Uuid>,
) -> Result<StoredCredentials, String> {
    let prefs = {
        let _guard = credentials_io_lock().lock();
        read_current(path)
            .map_err(|_| "Cannot read model settings. Check Models before continuing.".to_string())?
            .unwrap_or_default()
    };
    let prefs = prefs.with_receipt(path);
    if expected.is_some_and(|v| v != prefs.receipt()) {
        return Err(SETTINGS_CHANGED.into());
    }
    Ok(prefs)
}

fn check_expected_revision(creds: &StoredCredentials, expected: Option<Uuid>) -> io::Result<()> {
    if expected.is_some_and(|r| r != creds.settings_revision()) {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            SETTINGS_CHANGED,
        ))
    } else {
        Ok(())
    }
}

/// Serialized read-modify-write helper preventing concurrent settings requests from losing saved keys or changes.
pub fn mutate_credentials_preserving_keys<F>(
    path: &Path,
    expected: Option<Uuid>,
    mutator: F,
) -> io::Result<StoredCredentials>
where
    F: FnOnce(&mut StoredCredentials),
{
    let _guard = credentials_io_lock().lock();
    // Even an older client without a receipt must not silently restore a
    // previous destination when the primary settings cannot be read.
    let existing_opt = read_current(path)?;
    let mut creds = existing_opt.clone().unwrap_or_default();
    check_expected_revision(&creds, expected)?;
    mutator(&mut creds);
    if let Some(previous) = &existing_opt {
        for (key, value) in &previous.api_keys {
            creds
                .api_keys
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
    if existing_opt.as_ref() != Some(&creds) {
        creds.settings_nonce = Uuid::new_v4();
        write_credentials_atomic_locked(path, &creds)?;
    }
    Ok(creds.with_receipt(path))
}

/// Atomic guard-only update: persists safety/budget/idle guard preferences while preserving
/// all `api_keys` and keeping `settings_nonce` unchanged so adjusting a spending cap or idle
/// timer never invalidates a paused mission's model-routing `settings_revision`.
pub fn mutate_guard_settings_preserving_model_revision<F>(
    path: &Path,
    expected: Option<Uuid>,
    mutator: F,
) -> io::Result<StoredCredentials>
where
    F: FnOnce(&mut StoredCredentials),
{
    let _guard = credentials_io_lock().lock();
    let existing_opt = read_current(path)?;
    let mut creds = existing_opt.clone().unwrap_or_default();
    check_expected_revision(&creds, expected)?;
    mutator(&mut creds);
    if let Some(previous) = &existing_opt {
        for (key, value) in &previous.api_keys {
            creds
                .api_keys
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
    if existing_opt.as_ref() != Some(&creds) {
        write_credentials_atomic_locked(path, &creds)?;
    }
    Ok(creds.with_receipt(path))
}

/// Atomic, non-destructive save: preserves all existing `api_keys` unless explicitly removed
/// via `remove_provider_api_key`, writes a `0600` `.bak` backup whenever keys exist, and
/// atomically renames a unique `0600` temp file into place so user keys can never be truncated.
#[cfg(test)]
pub fn save_credentials_preserving_keys(
    path: &Path,
    creds: &mut StoredCredentials,
) -> io::Result<()> {
    let _guard = credentials_io_lock().lock();
    if let Some(existing) = try_load_existing_credentials(path)? {
        for (k, v) in existing.api_keys {
            creds.api_keys.entry(k).or_insert(v);
        }
    }
    creds.settings_nonce = Uuid::new_v4();
    write_credentials_atomic_locked(path, creds)
}

pub fn remove_provider_api_key(
    path: &Path,
    expected: Option<Uuid>,
    provider: &str,
) -> io::Result<StoredCredentials> {
    let _guard = credentials_io_lock().lock();
    let mut creds = read_current(path)?.unwrap_or_default();
    check_expected_revision(&creds, expected)?;
    if creds.api_keys.remove(provider).is_some() {
        creds.settings_nonce = Uuid::new_v4();
    }
    write_credentials_atomic_locked(path, &creds)?;
    Ok(creds.with_receipt(path))
}

fn write_credentials_atomic_locked(path: &Path, creds: &StoredCredentials) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    // Preserve a 0600 .bak snapshot ONLY when the primary file itself parses cleanly and holds API keys
    // (never overwrite a valid .bak with a corrupt primary file!)
    if path.exists()
        && let Ok(raw_primary) = fs::read_to_string(path)
        && let Ok(valid_primary) = serde_json::from_str::<StoredCredentials>(&raw_primary)
        && !valid_primary.api_keys.is_empty()
    {
        let bak = backup_file_for(path);
        let _ = fs::copy(path, &bak);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&bak, fs::Permissions::from_mode(0o600));
        }
    }

    let body = serde_json::to_string_pretty(creds)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension(format!("{}.json.tmp", Uuid::new_v4().simple()));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, body)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn update_remote_endpoint(
    creds: &mut StoredCredentials,
    new_url: &str,
    new_model: Option<&str>,
    new_token: Option<&str>,
    clear_token: bool,
) -> bool {
    let normalized_new = new_url.trim();
    let host_changed =
        !normalized_new.is_empty() && normalized_new != creds.remote_server_url.trim();
    let mut wiped_previous_token = false;

    if !normalized_new.is_empty() {
        creds.remote_server_url = normalized_new.to_string();
    }
    if let Some(m) = new_model.map(str::trim).filter(|s| !s.is_empty()) {
        creds.remote_model = Some(m.to_string());
    }

    if clear_token {
        creds.remote_bearer_token = None;
    } else if let Some(tok) = new_token.map(str::trim).filter(|s| !s.is_empty()) {
        creds.remote_bearer_token = Some(tok.to_string());
    } else if host_changed && creds.remote_bearer_token.is_some() {
        creds.remote_bearer_token = None;
        wiped_previous_token = true;
    }

    wiped_previous_token
}

pub fn build_public_status(
    creds: &StoredCredentials,
    accessibility_granted: bool,
    screen_capture_granted: bool,
    s1_status: Option<&crate::system1_sidecar::SystemOneRuntimeStatus>,
) -> PublicAuthStatus {
    let home = std::env::var("HOME").unwrap_or_default();
    let codex_cli_available = slipstream_providers::find_codex_binary().is_some();
    let claude_cli_available = ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"]
        .iter()
        .any(|p| Path::new(p).exists())
        || (!home.is_empty() && PathBuf::from(&home).join(".local/bin/claude").exists());

    let mut saved_keys = BTreeMap::new();
    let mut provider_models = BTreeMap::new();
    for (prov, env_key) in [
        ("openai", "OPENAI_API_KEY"),
        ("anthropic", "ANTHROPIC_API_KEY"),
        ("gemini", "GEMINI_API_KEY"),
        ("custom", "AI_GATEWAY_API_KEY"),
    ] {
        let hint = creds
            .api_keys
            .get(prov)
            .filter(|v| !v.trim().is_empty())
            .map(|v| mask_secret(v))
            .or_else(|| {
                std::env::var(env_key)
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map(|_| format!("From {env_key}"))
            });
        saved_keys.insert(prov.to_string(), hint);
        provider_models.insert(prov.to_string(), creds.model_for_provider(prov));
    }

    let exe_path = std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("slipstream"))
        .display()
        .to_string();

    let active_model = creds.model_for_provider(&creds.active_provider);

    PublicAuthStatus {
        settings_revision: creds.receipt(),
        selected_envelope: creds.effective_envelope(),
        active_provider: creds.active_provider.clone(),
        active_model,
        provider_models,
        custom_base_url: creds.custom_base_url.clone(),
        saved_keys,
        remote_server_url: creds.remote_server_url.clone(),
        remote_model: creds
            .remote_model
            .clone()
            .unwrap_or_else(|| "qwen3-vl-8b".into()),
        remote_token_hint: creds
            .remote_bearer_token
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(mask_secret),
        local_server_url: creds.local_server_url.clone(),
        local_model: creds.local_model.clone().unwrap_or_default(),
        codex_cli_available,
        codex_selected: creds.codex_selected(),
        codex_signed_in: None,
        claude_cli_available,
        chatgpt_connected: (!creds.codex_selected()).then_some(false),
        chatgpt_method: creds.codex_selected().then(|| "codex_cli".into()),
        claude_connected: false,
        claude_mcp_command: format!("claude mcp add slipstream -- \"{exe_path}\" mcp"),
        accessibility_granted,
        screen_capture_granted,
        system1_enabled: creds.system1_enabled,
        system1_mode: if creds.system1_mode.trim().is_empty() {
            "local".into()
        } else {
            creds.system1_mode.clone()
        },
        system1_dialect: if creds.system1_dialect.trim().is_empty() {
            "openai_chat".into()
        } else {
            creds.system1_dialect.clone()
        },
        system1_base_url: creds.system1_base_url.clone(),
        system1_model: creds.system1_model.clone(),
        system1_key_hint: creds
            .system1_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .map(mask_secret)
            .or_else(|| {
                std::env::var("SLIPSTREAM_DECISION_API_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map(|_| "From SLIPSTREAM_DECISION_API_KEY".into())
            })
            .or_else(|| {
                creds
                    .shared_decision_key()
                    .map(|(label, key)| format!("Shared {label} ({})", mask_secret(&key)))
            }),
        system1_local_model_path: creds.system1_local_model_path.clone(),
        system1_ready: s1_status.map(|s| s.ready).unwrap_or(false),
        system1_weights_installed: s1_status
            .map(|s| s.weights_installed)
            .unwrap_or_else(|| slipstream_providers::default_jevk5_model_path().exists()),
        system1_status_summary: s1_status
            .map(|s| s.status_summary.clone())
            .unwrap_or_else(|| {
                if creds.system1_enabled {
                    "Local JevK5 4B Metal accelerator enabled".into()
                } else {
                    "Off — commands go straight to your selected model".into()
                }
            }),
        realtime_gpu_enabled: creds.realtime_gpu_enabled,
        realtime_gpu_protocol: normalize_realtime_gpu_protocol(&creds.realtime_gpu_protocol),
        realtime_gpu_url: creds.realtime_gpu_url.clone(),
        realtime_gpu_model: creds.realtime_gpu_model.clone(),
        realtime_gpu_key_hint: creds
            .realtime_gpu_api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .map(mask_secret)
            .or_else(|| {
                std::env::var("SLIPSTREAM_REALTIME_GPU_API_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map(|_| "From SLIPSTREAM_REALTIME_GPU_API_KEY".into())
            })
            .or_else(|| {
                same_realtime_gpu_base(&creds.realtime_gpu_url, &creds.remote_server_url)
                    .then(|| {
                        creds
                            .remote_bearer_token
                            .as_deref()
                            .filter(|k| !k.trim().is_empty())
                            .map(|k| format!("Shared Remote Server ({})", mask_secret(k)))
                    })
                    .flatten()
            }),
        realtime_gpu_fallback_to_primary: creds.realtime_gpu_fallback_to_primary,
        realtime_gpu_configured: creds.realtime_gpu_configured(),
        guards: crate::guards::DesktopBudgetGuard::new_from_creds(creds)
            .snapshot(crate::guards::now_ms()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_match_shares_only_the_selected_provider() {
        let mut prefs = StoredCredentials {
            api_keys: BTreeMap::from([
                ("openai".into(), "fixture-a".into()),
                ("custom".into(), "fixture-b".into()),
            ]),
            custom_base_url: "https://service.invalid/Team/v1".into(),
            ..Default::default()
        };
        for (base, expected) in [
            ("https://api.openai.com/v1", Some(("OpenAI", "fixture-a"))),
            (
                "https://API.OPENAI.COM:443/v1/",
                Some(("OpenAI", "fixture-a")),
            ),
            ("http://api.openai.com/v1", None),
            ("https://api.openai.com:8443/v1", None),
            ("https://service.invalid/api.openai.com/v1", None),
            (
                "https://service.invalid/Team/v1/",
                Some(("Custom API", "fixture-b")),
            ),
            ("https://service.invalid/team/v1", None),
            ("https://service.invalid/Team/v2", None),
        ] {
            prefs.system1_base_url = base.into();
            let shared = prefs.shared_decision_key();
            assert_eq!(
                shared.as_ref().map(|(label, key)| (*label, key.as_str())),
                expected,
                "{base}"
            );
        }
    }

    #[test]
    fn air_gap_local_setup_keeps_the_host_and_explicit_port() {
        for (base, host) in [
            ("https://LocalHost:9443/v1", "localhost"),
            ("http://[::1]:9443/v1", "[::1]"),
            ("http://127.0.0.1:9443/v1", "127.0.0.1"),
        ] {
            let servers = local_runtimes(base).unwrap();
            let [server] = servers.as_slice() else {
                panic!("expected one server")
            };
            let request = local_client()
                .build()
                .unwrap()
                .get(format!("{}/models", server.base))
                .build()
                .unwrap();
            assert_eq!(request.url().host_str(), Some(host));
            assert_eq!(request.url().port(), Some(9443));
            assert_eq!(request.url().path(), "/v1/models");
        }
        assert!(local_runtimes("http://127.0.0.2:11434").is_err());
    }

    #[test]
    fn local_picker_and_execution_use_the_same_runtime_and_selection() {
        let mut prefs = StoredCredentials::default();
        prefs.select_provider_model(Some("local"), Some("auto"));
        prefs.select_provider_model(Some("local"), None);
        assert_eq!(prefs.local_model.as_deref(), Some("auto"));
        prefs.select_provider_model(Some("Local"), Some(""));
        assert!(prefs.local_model.is_none());
        let automatic = local_runtimes("").unwrap();
        assert_eq!(automatic.len(), 5);
        assert!(automatic[0].ollama);
        let explicit = local_runtimes("http://localhost:11434/v1/models").unwrap();
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].base, "http://localhost:11434/v1");
        assert!(!explicit[0].ollama);
        assert!(local_runtimes("http://127.0.0.1:11434").unwrap()[0].ollama);
        assert!(local_runtimes("http://example.invalid/v1").is_err());
    }

    #[tokio::test]
    async fn concurrent_catalog_keeps_priority_deduplicates_and_tolerates_a_failed_server() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;
        use std::sync::Arc;

        // The first server cannot respond until the second has been probed.
        // No wall-clock performance threshold is needed.
        let ready = Arc::new(tokio::sync::Notify::new());
        let signal = ready.clone();
        let app = Router::new()
            .route(
                "/a/api/tags",
                get(move || async move {
                    ready.notified().await;
                    Json(json!({"models":[{"name":"shared"},{"name":"a"},{"name":"Embeddings"}]}))
                }),
            )
            .route(
                "/b/models",
                get(move || async move {
                    signal.notify_one();
                    Json(
                        json!({"data":[{"id":"b"},{"id":"shared"},{"id":" "},{"id":"embed-only"}]}),
                    )
                }),
            )
            .route(
                "/unavailable/models",
                get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let choices = local_catalog(
            ["a", "unavailable", "b"]
                .into_iter()
                .map(|label| LocalRuntime {
                    label,
                    base: format!("{origin}/{label}"),
                    ollama: label == "a",
                })
                .collect(),
        )
        .await;
        server.abort();
        assert_eq!(
            choices.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["shared", "a", "b"]
        );
        assert_eq!(choices[0].note, "Listed by a");
        assert!(choices.iter().all(|c| c.live_verified));
    }

    #[test]
    fn provider_switch_keeps_legacy_and_explicit_model_choices() {
        let mut prefs = StoredCredentials {
            active_model: "legacy-openai-id".into(),
            ..Default::default()
        };
        prefs.select_provider_model(Some(" Anthropic "), None);
        assert_eq!(prefs.active_provider, "anthropic");
        assert_eq!(
            prefs.active_model,
            curated_models_for_provider("anthropic")[0].id
        );
        assert_eq!(prefs.model_for_provider("openai"), "legacy-openai-id");

        prefs.select_provider_model(None, Some(" chosen-claude-id "));
        prefs.select_provider_model(Some("openai"), None);
        assert_eq!(prefs.active_model, "legacy-openai-id");
        prefs.select_provider_model(Some("anthropic"), Some(" "));
        assert_eq!(prefs.active_model, "chosen-claude-id");
        prefs.select_provider_model(Some("openai"), Some("replacement-id"));
        assert_eq!(prefs.model_for_provider("openai"), "replacement-id");
        assert_eq!(prefs.model_for_provider("anthropic"), "chosen-claude-id");
    }

    #[test]
    fn provider_switch_preserves_saved_models_and_independent_routes() {
        let mut prefs = StoredCredentials {
            provider_models: BTreeMap::from([
                ("openai".into(), "saved-openai-id".into()),
                ("custom".into(), "saved-custom-id".into()),
            ]),
            ..Default::default()
        };
        prefs.select_provider_model(Some("custom"), None);
        assert_eq!(prefs.active_model, "saved-custom-id");
        prefs.select_provider_model(Some("local"), Some("local-id"));
        prefs.select_provider_model(Some("remote"), Some("remote-id"));
        prefs.select_provider_model(Some("local"), None);
        prefs.select_provider_model(None, None);
        assert_eq!(prefs.local_model.as_deref(), Some("local-id"));
        assert_eq!(prefs.remote_model.as_deref(), Some("remote-id"));
        assert_eq!(prefs.active_provider, "custom");
        assert_eq!(prefs.active_model, "saved-custom-id");
        prefs.select_provider_model(Some("openai"), None);
        assert_eq!(prefs.active_model, "saved-openai-id");
    }

    #[test]
    fn atomic_save_preserves_existing_api_keys_across_model_and_provider_switches() {
        let dir =
            std::env::temp_dir().join(format!("slipstream-cred-test-{}", uuid::Uuid::new_v4()));
        let file = dir.join("secrets").join("credentials.json");

        let mut creds = StoredCredentials::default();
        creds
            .api_keys
            .insert("openai".into(), "sk-proj-1234567890abcdef".into());
        creds.remote_bearer_token = Some("swy_secret_token_9876".into());
        save_credentials_preserving_keys(&file, &mut creds).unwrap();

        // Simulate switching provider/model with an empty api_keys struct: existing openai key MUST survive!
        let mut partial_update = StoredCredentials {
            selected_envelope: Some("cloud".into()),
            active_provider: "anthropic".into(),
            active_model: "claude-sonnet-5.5".into(),
            ..StoredCredentials::default()
        };
        save_credentials_preserving_keys(&file, &mut partial_update).unwrap();

        let reloaded = load_credentials(&file);
        assert_eq!(
            reloaded.api_keys.get("openai").map(String::as_str),
            Some("sk-proj-1234567890abcdef")
        );
        assert!(backup_file_for(&file).exists());

        let pub_status = build_public_status(&reloaded, false, false, None);
        let json = serde_json::to_string(&pub_status).unwrap();
        assert!(!json.contains("1234567890abcdef"));
        assert_eq!(pub_status.selected_envelope, "cloud");

        let mut updated = reloaded;
        updated.remote_bearer_token = Some("swy_secret_token_9876".into());
        let wiped = update_remote_endpoint(
            &mut updated,
            "http://100.90.9.9:18100/v1",
            Some("groundgui-8b"),
            None,
            false,
        );
        assert!(wiped);
        assert!(updated.remote_bearer_token.is_none());

        let after_explicit_remove = remove_provider_api_key(&file, None, "openai").unwrap();
        assert!(!after_explicit_remove.api_keys.contains_key("openai"));

        // Verify corrupt-primary recovery NEVER overwrites a valid `.bak` with corrupt bytes!
        let mut fresh = StoredCredentials::default();
        fresh
            .api_keys
            .insert("openai".into(), "sk-proj-keep-safe-9999".into());
        save_credentials_preserving_keys(&file, &mut fresh).unwrap();
        // Force a valid backup copy, then corrupt the primary file
        save_credentials_preserving_keys(&file, &mut fresh).unwrap();
        fs::write(&file, "{corrupt_json!!!").unwrap();
        assert!(
            mutate_credentials_preserving_keys(&file, None, |c| {
                c.active_model = "gpt-6.2-sol".into();
            })
            .is_err()
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "{corrupt_json!!!");
        // Explicit recovery can carry over the saved keys. It must never
        // replace the known-good backup with the corrupt primary bytes.
        let mut selection = StoredCredentials {
            active_model: "gpt-6.2-sol".into(),
            selected_envelope: Some("local".into()),
            ..Default::default()
        };
        save_credentials_preserving_keys(&file, &mut selection).unwrap();
        let recovered = load_credentials(&file);
        assert_eq!(recovered.effective_envelope(), "local");
        assert_eq!(
            recovered.api_keys.get("openai").map(String::as_str),
            Some("sk-proj-keep-safe-9999")
        );
        let bak_after = fs::read_to_string(backup_file_for(&file)).unwrap();
        assert!(
            serde_json::from_str::<StoredCredentials>(&bak_after).is_ok(),
            ".bak must never be overwritten with corrupt primary bytes"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
