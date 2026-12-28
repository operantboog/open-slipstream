use crate::credentials::{SavedRoute, StoredCredentials, normalize_openai_base_url};
use serde::Serialize;
use slipstream_core::SovereigntyMode;
use slipstream_decide::{
    DecisionObservation, JevK5LlamaServerDecider, QuestionKind, SystemOneDecider,
    SystemOneHttpDecider, SystemOneWireDialect, TypedAnswer, TypedQuestion,
};
use slipstream_providers::{default_jevk5_model_path, find_llama_server_binary};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, watch};

#[derive(Debug, Clone, Serialize)]
pub struct SystemOneRuntimeStatus {
    pub enabled: bool,
    pub ready: bool,
    pub weights_installed: bool,
    pub runtime_installed: bool,
    pub model_label: String,
    pub status_summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DecisionModelTestResult {
    pub ok: bool,
    pub mode: String,
    pub dialect: String,
    pub model: String,
    pub endpoint: String,
    pub latency_ms: u64,
    pub message: String,
    pub hint: Option<String>,
}

/// The connection probe and live routing share an admission threshold. A
/// model must select an offered action for this turn, even if its backend
/// already performed its own validation.
pub(crate) fn route_answer<'a>(
    answers: &'a [TypedAnswer],
    question: &TypedQuestion,
) -> Option<&'a TypedAnswer> {
    let [answer] = answers else { return None };
    let QuestionKind::Choice { options } = &question.kind else {
        return None;
    };
    (answer.name == question.name
        && !answer.abstain
        && !answer.unbound
        && (0.58..=1.0).contains(&answer.probability)
        && options
            .iter()
            .filter(|o| slipstream_decide::split_option_spec(o).0 == answer.top_choice)
            .count()
            == 1)
        .then_some(answer)
}

pub fn resolve_local_decision_model_path(creds: Option<&StoredCredentials>) -> PathBuf {
    if let Some(c) = creds
        && !c.system1_local_model_path.trim().is_empty()
    {
        return PathBuf::from(c.system1_local_model_path.trim());
    }
    if let Ok(env_path) = std::env::var("SLIPSTREAM_DECISION_MODEL_PATH")
        && !env_path.trim().is_empty()
    {
        return PathBuf::from(env_path.trim());
    }
    default_jevk5_model_path()
}

pub fn parse_system1_dialect(raw: &str) -> SystemOneWireDialect {
    match raw.trim().to_ascii_lowercase().as_str() {
        "systemone" | "system_one" | "laya" => SystemOneWireDialect::SystemOne,
        "decisions" | "decision" => SystemOneWireDialect::Decisions,
        _ => SystemOneWireDialect::OpenAiChat,
    }
}

fn decision_api_scope(base: &str) -> Option<SovereigntyMode> {
    crate::credentials::decision_endpoint(base).map(|(_, scope)| scope)
}

// A self-hosted HTTPS service can intentionally accept requests without
// authentication. A configured route does not prove the service answered.
fn decision_api_status(
    model: &str,
    scope: Option<SovereigntyMode>,
    has_key: bool,
) -> (bool, String) {
    if model.is_empty() || scope.is_none() {
        (
            false,
            "Enter a model ID and an HTTPS or local HTTP address.".into(),
        )
    } else if scope == Some(SovereigntyMode::FrontierLive) && !has_key {
        (
            true,
            "No API key. Test whether this server accepts requests without one.".into(),
        )
    } else {
        (
            true,
            format!("Configured · {model}. Test the connection to verify."),
        )
    }
}

#[derive(Default)]
struct LocalRuntime {
    child: Option<Child>,
    startup: Option<tokio::task::JoinHandle<()>>,
    warmup: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for LocalRuntime {
    fn drop(&mut self) {
        for task in [&self.startup, &self.warmup].into_iter().flatten() {
            task.abort();
        }
    }
}

// A worker can outlive a change to either routing setting. Keep the original
// destination and check it immediately before disclosing any observation.
struct ApiSelection {
    route: Option<SavedRoute>,
    decider: SystemOneHttpDecider,
}

#[async_trait::async_trait]
impl SystemOneDecider for ApiSelection {
    fn backend_name(&self) -> &str {
        self.decider.backend_name()
    }

    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, slipstream_decide::DecideError> {
        if let Some(route) = self.route.as_ref() {
            route
                .check()
                .map_err(slipstream_decide::DecideError::Http)?;
        }
        self.decider.decide(obs, questions).await
    }
}

// A queued request can subscribe after a settings change has already fired
// Stop. Check its original receipt too, then catch any Stop during that read.
fn check_local_route(
    stopped: &watch::Receiver<()>,
    route: Option<&SavedRoute>,
) -> Result<(), String> {
    if let Some(route) = route {
        route.check()?;
    }
    if stopped.has_changed().unwrap_or(true) {
        return Err("local model selection expired".into());
    }
    Ok(())
}

// A mission can hold a selected model across several requests. Invalidate that
// selection on Stop or a settings change, including a pending tokenization.
struct LocalSelection {
    route: Option<SavedRoute>,
    stopped: watch::Receiver<()>,
    model_path: PathBuf,
    decider: Arc<JevK5LlamaServerDecider>,
}

#[async_trait::async_trait]
impl SystemOneDecider for LocalSelection {
    fn backend_name(&self) -> &str {
        self.decider.backend_name()
    }

    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, slipstream_decide::DecideError> {
        use slipstream_decide::DecideError;
        let current =
            || check_local_route(&self.stopped, self.route.as_ref()).map_err(DecideError::Http);
        let mut stopped = self.stopped.clone();
        tokio::select! {
            biased;
            _ = stopped.changed() => Err(DecideError::Http("local model selection expired".into())),
            result = async {
                current()?;
                if !self.decider.reports_local_model(&self.model_path).await {
                    return Err(DecideError::Http("local server did not confirm the selected model".into()));
                }
                current()?;
                self.decider.decide(obs, questions).await
            } => result,
        }
    }
}

/// Manages the local `llama-server` Metal sidecar hosting `jevk5-4b-v0.3-Q4_K_M.gguf`
/// on `127.0.0.1:18179` (`-ngl 99 -c 2048 -np 1`) AND routes optional paid or remote
/// decision-model APIs (`/v1/decisions`, `/v1/systemone`, or `/v1/chat/completions`).
#[derive(Clone)]
pub struct SystemOneSidecar {
    local: Arc<Mutex<LocalRuntime>>,
    stopped: watch::Sender<()>,
    known_healthy: Arc<AtomicBool>,
    pub decider: Arc<JevK5LlamaServerDecider>,
}

impl SystemOneSidecar {
    pub fn new() -> Self {
        Self {
            local: Arc::default(),
            stopped: watch::Sender::new(()),
            known_healthy: Arc::new(AtomicBool::new(false)),
            decider: Arc::new(JevK5LlamaServerDecider::new_local_default(
                SovereigntyMode::LocalAirGap,
            )),
        }
    }

    pub fn mark_unhealthy(&self) {
        self.known_healthy.store(false, Ordering::Release);
    }

    /// Resolves the active System-1 decision model backend for the current credentials:
    /// - `"api"` mode -> `SystemOneHttpDecider` (paid cloud or private GPU decision API)
    /// - `"local"` mode -> local `JevK5LlamaServerDecider` when `:18179` is healthy
    pub async fn resolve_decider(
        &self,
        creds: &StoredCredentials,
    ) -> Option<(Arc<dyn SystemOneDecider>, String)> {
        if !creds.system1_enabled {
            return None;
        }
        if creds.system1_mode.eq_ignore_ascii_case("api") {
            let base = normalize_openai_base_url(&creds.system1_base_url);
            let model = creds.system1_model.trim();
            if base.is_empty() || model.is_empty() {
                return None;
            }
            let dialect = parse_system1_dialect(&creds.system1_dialect);
            let sovereignty = decision_api_scope(&base)?;
            let api_key = creds.resolve_system1_api_key();
            let http_decider = Arc::new(ApiSelection {
                route: creds.saved_route.clone(),
                decider: SystemOneHttpDecider::new(
                    model.to_string(),
                    base,
                    api_key,
                    dialect,
                    sovereignty,
                ),
            });
            return Some((
                http_decider as Arc<dyn SystemOneDecider>,
                format!("Decision API · {model}"),
            ));
        }

        let model_path = resolve_local_decision_model_path(Some(creds));
        let stopped = self
            .start_local(model_path.clone(), false, creds.saved_route.as_ref())
            .await?;
        Some((
            Arc::new(LocalSelection {
                route: creds.saved_route.clone(),
                stopped,
                model_path,
                decider: Arc::clone(&self.decider),
            }),
            "Local accelerator (JevK5 4B)".to_string(),
        ))
    }

    /// UI launch only. Keep only the model path and settings receipt.
    /// Interactive commands and connection probes do not queue speculative work
    /// on a server that was already running.
    pub fn prepare_on_launch(&self, creds: &StoredCredentials) {
        if !creds.system1_enabled || !creds.system1_mode.eq_ignore_ascii_case("local") {
            return;
        }
        let Ok(mut local) = self.local.try_lock() else {
            return;
        };
        if local.startup.is_some() || local.child.is_some() {
            return;
        }
        let model_path = resolve_local_decision_model_path(Some(creds));
        let route = creds.saved_route.clone();
        let sidecar = self.clone();
        local.startup = Some(tokio::spawn(async move {
            let _ = sidecar.start_local(model_path, true, route.as_ref()).await;
        }));
    }

    // The arena creates a dedicated owner. A matching server may already
    // exist even when its weights are not installed in our data directory.
    pub(crate) async fn local_for_arena(
        &self,
        model_path: PathBuf,
    ) -> Option<Arc<dyn SystemOneDecider>> {
        let stopped = self.stopped.subscribe();
        let attached = if model_path.is_file() {
            self.start_local(model_path.clone(), false, None)
                .await
                .is_some()
        } else {
            self.decider.is_healthy().await && self.decider.reports_local_model(&model_path).await
        };
        if !attached && !self.wait_for_arena_child().await {
            // A failed start should not compete with the fallback benchmark.
            self.stop().await;
            return None;
        }
        if stopped.has_changed().unwrap_or(true) {
            return None;
        }
        Some(Arc::new(LocalSelection {
            route: None,
            stopped,
            model_path,
            decider: Arc::clone(&self.decider),
        }))
    }

    async fn wait_for_arena_child(&self) -> bool {
        // Only wait when we actually started a process. The background task
        // already checks its health and identity. Avoid a second probe loop.
        for _ in 0..35 {
            {
                let mut runtime = self.local.lock().await;
                let running = runtime
                    .child
                    .as_mut()
                    .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                if !running {
                    return false;
                }
                if self.known_healthy.load(Ordering::Acquire) {
                    return true;
                }
                if runtime
                    .warmup
                    .as_ref()
                    .is_none_or(|task| task.is_finished())
                {
                    return false;
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        self.known_healthy.load(Ordering::Acquire)
    }

    pub async fn ensure_started_for_creds(&self, creds: Option<&StoredCredentials>) {
        if let Some(c) = creds
            && (!c.system1_enabled || c.system1_mode.eq_ignore_ascii_case("api"))
        {
            return;
        }
        if self.known_healthy.load(Ordering::Acquire) {
            return;
        }
        let _ = self
            .start_local(
                resolve_local_decision_model_path(creds),
                false,
                creds.and_then(|c| c.saved_route.as_ref()),
            )
            .await;
    }

    async fn start_local(
        &self,
        model_path: PathBuf,
        launch: bool,
        route: Option<&SavedRoute>,
    ) -> Option<watch::Receiver<()>> {
        let stopped = self.stopped.subscribe();
        let current = || check_local_route(&stopped, route).ok();
        current()?;
        if !model_path.is_file() {
            return None;
        }
        // Health alone never authorizes a live model request. LocalSelection
        // checks the selected model directly before sending each observation.
        if !launch && self.known_healthy.load(Ordering::Acquire) {
            return Some(stopped);
        }
        let healthy = self.decider.is_healthy().await;
        current()?;
        let matching = healthy && self.decider.reports_local_model(&model_path).await;
        let mut local = self.local.lock().await;
        // A settings change or shutdown invalidates even untracked interactive
        // probes. A stale result must not publish readiness or spawn a child.
        current()?;
        if healthy {
            self.known_healthy.store(matching, Ordering::Release);
            let attached = launch && local.child.is_none();
            drop(local);
            if attached && matching {
                Self::warm_local(&self.decider).await;
            }
            return matching.then_some(stopped);
        }
        if self.decider.base_url != slipstream_decide::DEFAULT_JEVK5_SERVER_URL {
            return None;
        }
        let llama_bin = find_llama_server_binary()?;
        if let Some(existing) = local.child.as_mut() {
            if let Ok(None) = existing.try_wait() {
                return None;
            }
            local.child = None;
        }

        let mut cmd = Command::new(llama_bin);
        cmd.args([
            "-m",
            &model_path.to_string_lossy(),
            "--host",
            "127.0.0.1",
            "--port",
            "18179",
            "-ngl",
            "99",
            "-c",
            "2048",
            "-np",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

        if let Ok(spawned) = cmd.spawn() {
            self.track_child(&mut local, spawned, model_path).await;
        }
        None
    }

    async fn track_child(&self, local: &mut LocalRuntime, child: Child, model_path: PathBuf) {
        if let Some(previous) = local.warmup.take() {
            previous.abort();
            let _ = previous.await;
        }
        local.child = Some(child);
        let decider = Arc::clone(&self.decider);
        let healthy_flag = Arc::clone(&self.known_healthy);
        let runtime = Arc::downgrade(&self.local);
        local.warmup = Some(tokio::spawn(async move {
            for _ in 0..80 {
                if decider.is_healthy().await {
                    // A successful spawn does not prove that the child won the
                    // port. Another server could have just finished loading.
                    if !decider.reports_local_model(&model_path).await {
                        return;
                    }
                    let Some(runtime) = runtime.upgrade() else {
                        return;
                    };
                    let mut state = runtime.lock().await;
                    if !state
                        .child
                        .as_mut()
                        .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
                    {
                        return;
                    }
                    healthy_flag.store(true, Ordering::Release);
                    drop(state);
                    drop(runtime);
                    Self::warm_local(&decider).await;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }));
    }

    async fn warm_local(decider: &JevK5LlamaServerDecider) {
        let _ = decider
            .decide(
                &DecisionObservation {
                    utterance: "What apps are open?".into(),
                    is_partial_speech: false,
                    active_app: Some("Whole screen".into()),
                    open_windows: vec!["Safari".into(), "Finder".into()],
                    ax_candidates: vec![],
                    frame_jpeg: None,
                },
                &[TypedQuestion {
                    name: "warmup".into(),
                    instructions: "Choose route".into(),
                    kind: QuestionKind::Choice {
                        options: vec![
                            "list_open_apps :: Answer open apps".into(),
                            "escalate_vision_vlm :: Escalate to VLM".into(),
                        ],
                    },
                }],
            )
            .await;
    }

    pub async fn stop(&self) {
        let mut local = self.local.lock().await;
        self.stopped.send_replace(());
        for task in [local.startup.take(), local.warmup.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
            let _ = task.await;
        }
        self.mark_unhealthy();
        if let Some(mut child) = local.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    pub async fn status(&self, creds: &StoredCredentials) -> SystemOneRuntimeStatus {
        let enabled = creds.system1_enabled;
        if !enabled {
            return SystemOneRuntimeStatus {
                enabled: false,
                ready: false,
                weights_installed: resolve_local_decision_model_path(Some(creds)).exists(),
                runtime_installed: find_llama_server_binary().is_some(),
                model_label: "Off".into(),
                status_summary: "Off — commands go straight to your main model".into(),
            };
        }

        if creds.system1_mode.eq_ignore_ascii_case("api") {
            let base = normalize_openai_base_url(&creds.system1_base_url);
            let model = creds.system1_model.trim();
            let scope = decision_api_scope(&base);
            let has_key = scope.is_some() && creds.resolve_system1_api_key().is_some();
            let (ready, status_summary) = decision_api_status(model, scope, has_key);
            return SystemOneRuntimeStatus {
                enabled: true,
                ready,
                weights_installed: resolve_local_decision_model_path(Some(creds)).exists(),
                runtime_installed: true,
                model_label: if model.is_empty() {
                    "Decision API".into()
                } else {
                    model.to_string()
                },
                status_summary,
            };
        }

        let model_path = resolve_local_decision_model_path(Some(creds));
        let weights_installed = model_path.exists();
        let runtime_installed = find_llama_server_binary().is_some();
        let stopped = self.stopped.subscribe();
        let current = || check_local_route(&stopped, creds.saved_route.as_ref());
        let confirmed = weights_installed
            && current().is_ok()
            && self.decider.is_healthy().await
            && current().is_ok()
            && self.decider.reports_local_model(&model_path).await;
        let validity = current();
        let ready = confirmed && validity.is_ok();

        let status_summary = if let Err(message) = validity {
            message
        } else if ready {
            "Ready · Local Metal via llama-server (single-pass routing)".into()
        } else if !weights_installed {
            "Enabled · Local model file not found. Set a path below or use Decision API.".into()
        } else if !runtime_installed {
            "Enabled · llama-server not found (install with brew install llama.cpp).".into()
        } else {
            "Enabled · Warming up local decision model on Metal...".into()
        };

        SystemOneRuntimeStatus {
            enabled: true,
            ready,
            weights_installed,
            runtime_installed,
            model_label: model_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("jevk5-4b-v0.3-Q4_K_M.gguf")
                .to_string(),
            status_summary,
        }
    }

    pub async fn test_connection(&self, creds: &StoredCredentials) -> DecisionModelTestResult {
        let mut probe_creds = creds.clone();
        probe_creds.system1_enabled = true;
        let mode = if probe_creds.system1_mode.eq_ignore_ascii_case("api") {
            "api".to_string()
        } else {
            "local".to_string()
        };
        let dialect = if mode == "local" {
            "llama_server_logprobs".to_string()
        } else {
            probe_creds.system1_dialect.clone()
        };

        let endpoint = if mode == "api" {
            normalize_openai_base_url(&probe_creds.system1_base_url)
        } else {
            "http://127.0.0.1:18179".into()
        };
        let expected_model = if mode == "api" {
            probe_creds.system1_model.clone()
        } else {
            resolve_local_decision_model_path(Some(&probe_creds))
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("jevk5-4b-v0.3-Q4_K_M.gguf")
                .to_string()
        };

        let Some((decider, label)) = self.resolve_decider(&probe_creds).await else {
            let hint = if mode == "api" {
                Some("Save a valid URL and model ID. Use HTTPS for remote services. Add a key if the service requires one.".into())
            } else {
                Some("Install llama.cpp (`brew install llama.cpp`) and place a GGUF decision model at the local path, or switch to Decision API.".into())
            };
            return DecisionModelTestResult {
                ok: false,
                mode,
                dialect,
                model: expected_model,
                endpoint,
                latency_ms: 0,
                message: "Decision model is not ready yet.".into(),
                hint,
            };
        };

        let obs = DecisionObservation {
            utterance: "What apps are open?".into(),
            is_partial_speech: false,
            active_app: Some("Whole screen".into()),
            open_windows: vec!["Safari".into(), "Finder".into()],
            ax_candidates: vec![],
            frame_jpeg: None,
        };
        let q = [TypedQuestion {
            name: "probe_route".into(),
            instructions: "Choose list_open_apps if asking which apps are open.".into(),
            kind: QuestionKind::Choice {
                options: vec![
                    "list_open_apps :: Answer open apps".into(),
                    "escalate_vision_vlm :: Escalate to main model".into(),
                ],
            },
        }];

        let t0 = Instant::now();
        match decider.decide(&obs, &q).await {
            Ok(ans) if route_answer(&ans, &q[0]).is_some_and(|a| a.top_choice == "list_open_apps") => {
                let ms = t0.elapsed().as_millis() as u64;
                DecisionModelTestResult {
                    ok: true,
                    mode,
                    dialect,
                    model: expected_model,
                    endpoint,
                    latency_ms: ms,
                    message: format!(
                        "{label} responded in {ms} ms (choice: {})",
                        ans[0].top_choice
                    ),
                    hint: None,
                }
            }
            Ok(_) => DecisionModelTestResult {
                ok: false,
                mode,
                dialect,
                model: expected_model,
                endpoint,
                latency_ms: t0.elapsed().as_millis() as u64,
                message: "The model responded but did not reliably choose list_open_apps.".into(),
                hint: Some("Check the model and protocol. The test requires the correct action and a confidence score of at least 58%, without abstention.".into()),
            },
            Err(e) => {
                let ms = t0.elapsed().as_millis() as u64;
                let msg = e.to_string();
                let low = msg.to_ascii_lowercase();
                let hint = if low.contains("401") || low.contains("403") {
                    Some("Check your decision model API key and save again.".into())
                } else if low.contains("404") {
                    Some("This endpoint may not serve that dialect path. Try switching Protocol to OpenAI Chat (/v1/chat/completions).".into())
                } else {
                    None
                };
                DecisionModelTestResult {
                    ok: false,
                    mode,
                    dialect,
                    model: expected_model,
                    endpoint,
                    latency_ms: ms,
                    message: msg,
                    hint,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, Uri},
    };
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn decision_match_status_and_selection_agree_before_any_request() {
        let sidecar = SystemOneSidecar::new();
        let mut prefs = StoredCredentials {
            system1_enabled: true,
            system1_mode: "api".into(),
            system1_model: "fixture".into(),
            system1_api_key: Some("fixture".into()),
            system1_local_model_path: "fixture-only".into(),
            ..Default::default()
        };
        for (base, allowed) in [
            ("http://localhost:8000/v1", true),
            ("https://service.invalid/v1", true),
            ("http://service.invalid/v1", false),
            ("ws://localhost:8000/v1", false),
            ("wss://service.invalid/v1", false),
            ("https://service.invalid:0/v1", false),
            ("https:///v1", false),
        ] {
            prefs.system1_base_url = base.into();
            let status = sidecar.status(&prefs).await;
            assert_eq!(status.ready, allowed, "{base}");
            assert_eq!(
                sidecar.resolve_decider(&prefs).await.is_some(),
                allowed,
                "{base}"
            );
        }
        let (available, message) =
            decision_api_status("fixture", Some(SovereigntyMode::FrontierLive), false);
        assert!(available && message.contains("No API key"));
        prefs.system1_base_url = "http://service.invalid/v1".into();
        let refused = sidecar.test_connection(&prefs).await;
        assert!(!refused.ok);
        assert!(
            refused
                .hint
                .unwrap()
                .contains("if the service requires one")
        );
    }

    #[test]
    fn air_gap_rejected_decision_address_never_selects_cloud() {
        for base in [
            "http://localhost/v1",
            "http://[::1]/v1",
            "http://127.0.0.1/v1",
        ] {
            assert_eq!(decision_api_scope(base), Some(SovereigntyMode::LocalAirGap));
        }
        assert_eq!(decision_api_scope("http://127.0.0.2/v1"), None);
        assert_eq!(
            decision_api_scope("https://example.invalid/v1"),
            Some(SovereigntyMode::FrontierLive)
        );
    }

    #[derive(Clone)]
    enum Behavior {
        Normal,
        BlockTokenizer,
        PauseModels(Arc<tokio::sync::Notify>),
        PauseHealthOnce(Arc<tokio::sync::Notify>, Arc<AtomicBool>),
        LoadingOnce(Arc<AtomicBool>),
    }

    async fn fake_local(
        models: Value,
        behavior: Behavior,
    ) -> (
        SystemOneSidecar,
        StoredCredentials,
        mpsc::UnboundedReceiver<(String, HeaderMap, Bytes)>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let models = models.clone();
            let behavior = behavior.clone();
            let tx = tx.clone();
            async move {
                tx.send((uri.path().into(), headers, body)).unwrap();
                use axum::response::IntoResponse;
                if uri.path() == "/health" {
                    match &behavior {
                        Behavior::PauseHealthOnce(permit, first)
                            if first.swap(false, Ordering::AcqRel) =>
                        {
                            permit.notified().await
                        }
                        Behavior::LoadingOnce(flag) if flag.swap(false, Ordering::AcqRel) => {
                            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        _ => {}
                    }
                }
                Json(match uri.path() {
                    "/health" => json!({"status":"ok"}),
                    "/v1/models" => {
                        if let Behavior::PauseModels(permit) = &behavior {
                            permit.notified().await;
                        }
                        models
                    }
                    "/tokenize" if matches!(behavior, Behavior::BlockTokenizer) => {
                        std::future::pending().await
                    }
                    "/tokenize" => json!({"tokens":[24,37]}),
                    "/completion" => json!({"completion_probabilities":[{"top_logprobs":[
                        {"token":"A", "logprob":-0.01},{"token":"B","logprob":-6.2}
                    ]}]}),
                    _ => Value::Null,
                })
                .into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let sidecar = SystemOneSidecar {
            decider: Arc::new(JevK5LlamaServerDecider::new(
                "local",
                format!("http://{addr}"),
                SovereigntyMode::LocalAirGap,
            )),
            ..SystemOneSidecar::new()
        };
        let creds = StoredCredentials {
            system1_enabled: true,
            system1_mode: "local".into(),
            system1_api_key: Some("never-send-test-value".into()),
            system1_local_model_path: std::env::current_exe().unwrap().to_string_lossy().into(),
            ..StoredCredentials::default()
        };
        (sidecar, creds, rx, handle)
    }

    async fn await_launch(sidecar: &SystemOneSidecar) {
        let startup = sidecar.local.lock().await.startup.take().unwrap();
        tokio::time::timeout(Duration::from_secs(5), startup)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn arena_selection_requires_the_matching_server_and_never_stops_a_borrowed_one() {
        for matches in [true, false] {
            let id = if matches {
                "selected.gguf"
            } else {
                "different.gguf"
            };
            let (owner, _, mut requests, server) =
                fake_local(json!({"data":[{"id":id}]}), Behavior::Normal).await;
            let absent = std::env::temp_dir()
                .join(uuid::Uuid::new_v4().to_string())
                .join("selected.gguf");
            let selected = owner.local_for_arena(absent).await;
            assert_eq!(selected.is_some(), matches);
            assert_eq!(requests.try_recv().unwrap().0, "/health");
            assert_eq!(requests.try_recv().unwrap().0, "/v1/models");
            assert!(requests.is_empty());
            owner.stop().await;
            assert!(owner.decider.is_healthy().await);
            server.abort();
        }
    }

    #[tokio::test]
    async fn arena_without_a_model_or_child_skips_the_startup_wait() {
        let (owner, _, mut requests, server) = fake_local(
            json!({"data":[]}),
            Behavior::LoadingOnce(Arc::new(AtomicBool::new(true))),
        )
        .await;
        let absent = std::env::temp_dir()
            .join(uuid::Uuid::new_v4().to_string())
            .join("absent.gguf");
        let selected = tokio::time::timeout(Duration::from_secs(2), owner.local_for_arena(absent))
            .await
            .expect("a missing model cannot become ready without a process");
        assert!(selected.is_none());
        assert_eq!(requests.try_recv().unwrap().0, "/health");
        assert!(requests.is_empty());
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn arena_keeps_its_child_until_the_scorecard_is_finished() {
        let path = std::env::current_exe().unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let (owner, _, mut requests, server) = fake_local(
            json!({"data":[{"id":path.to_str().unwrap()}]}),
            Behavior::PauseHealthOnce(release.clone(), Arc::new(AtomicBool::new(true))),
        )
        .await;
        let child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        {
            let mut runtime = owner.local.lock().await;
            owner.track_child(&mut runtime, child, path.clone()).await;
        }
        let route = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(route.0, "/health");
        {
            let mut ready = std::pin::pin!(owner.wait_for_arena_child());
            tokio::select! {
                biased;
                _ = &mut ready => panic!("accepted child before its model was checked"),
                _ = tokio::task::yield_now() => {}
            }
            release.notify_one();
            assert!(
                tokio::time::timeout(Duration::from_secs(5), ready)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(requests.try_recv().unwrap().0, "/v1/models");
        // Finish warmup first. The next model check must come from scoring.
        let warmup = owner.local.lock().await.warmup.take().unwrap();
        tokio::time::timeout(Duration::from_secs(5), warmup)
            .await
            .unwrap()
            .unwrap();
        while requests.try_recv().is_ok() {}
        let backend = owner.decider.backend_name().to_owned();
        let runtime = Arc::downgrade(&owner.local);
        let mut scoring = std::pin::pin!(crate::arena::run_arena_with_owner(owner, path));
        let request = tokio::select! {
            _ = &mut scoring => panic!("completed without a decision server request"),
            next = tokio::time::timeout(Duration::from_secs(10), requests.recv()) => next.unwrap().unwrap(),
        };
        assert_eq!(request.0, "/v1/models");
        let live = runtime
            .upgrade()
            .expect("lost the server owner while scoring");
        {
            let mut state = live.lock().await;
            let child = state.child.as_mut().unwrap();
            assert_eq!(child.id(), Some(pid));
            assert!(child.try_wait().unwrap().is_none());
        }
        let score = tokio::time::timeout(Duration::from_secs(30), scoring)
            .await
            .unwrap();
        assert!(score.scope.contains(&backend));
        assert_eq!(score.checks.len(), 4);
        assert!(std::iter::from_fn(|| requests.try_recv().ok()).any(|r| r.0 == "/completion"));
        assert!(live.lock().await.child.is_none());
        server.abort();
    }

    #[tokio::test]
    async fn launch_warms_only_an_attached_matching_local_model_once() {
        let path = std::env::current_exe().unwrap();
        for id in [path.as_os_str(), path.file_name().unwrap()] {
            let models = json!({"data":[{"id":id.to_str().unwrap()}]});
            let (sidecar, mut creds, mut rx, server) = fake_local(models, Behavior::Normal).await;
            creds.system1_enabled = false;
            sidecar.prepare_on_launch(&creds);
            creds.system1_enabled = true;
            creds.system1_mode = "api".into();
            sidecar.prepare_on_launch(&creds);
            assert!(sidecar.local.lock().await.startup.is_none());
            creds.system1_mode = "local".into();
            sidecar.ensure_started_for_creds(Some(&creds)).await;
            assert_eq!(rx.try_recv().unwrap().0, "/health");
            assert_eq!(rx.try_recv().unwrap().0, "/v1/models");
            assert!(rx.is_empty());
            sidecar.prepare_on_launch(&creds);
            sidecar.prepare_on_launch(&creds);
            await_launch(&sidecar).await;
            for endpoint in ["/health", "/v1/models", "/tokenize", "/completion"] {
                let (route, headers, body) = rx.try_recv().unwrap();
                assert_eq!(route, endpoint);
                assert!(!headers.contains_key("authorization"));
                let text = std::str::from_utf8(&body).unwrap();
                assert!(!text.contains("never-send-test-value"));
                assert!(!text.contains(&creds.system1_local_model_path));
                match endpoint {
                    "/tokenize" => assert!(text.contains("What apps are open?")),
                    "/completion" => {
                        let payload = serde_json::from_slice::<Value>(&body).unwrap();
                        assert_eq!(payload["n_predict"], 1);
                        assert_eq!(payload["prompt"], json!([24, 37]));
                    }
                    _ => assert!(text.is_empty()),
                }
            }
            assert!(rx.is_empty());
            sidecar.stop().await;
            assert!(!sidecar.known_healthy.load(Ordering::Acquire));
            server.abort();
        }
    }

    #[tokio::test]
    async fn unknown_or_ambiguous_servers_get_no_warmup() {
        let path = std::env::current_exe().unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        for models in [
            json!({"data":[{"id":"other.gguf"}]}),
            json!({"data":[{"id":format!("/other/{name}")}]}),
            json!({"data":[{"id":name},{"id":"other.gguf"}]}),
            json!({"data":[{"id":name}], "padding":"x".repeat(32768)}),
            json!({"data":[]}),
        ] {
            let (sidecar, creds, mut rx, server) = fake_local(models, Behavior::Normal).await;
            sidecar.prepare_on_launch(&creds);
            await_launch(&sidecar).await;
            assert_eq!(rx.try_recv().unwrap().0, "/health");
            assert_eq!(rx.try_recv().unwrap().0, "/v1/models");
            assert!(rx.is_empty());
            assert!(!sidecar.known_healthy.load(Ordering::Acquire));
            assert!(sidecar.resolve_decider(&creds).await.is_none());
            assert_eq!(rx.try_recv().unwrap().0, "/health");
            assert_eq!(rx.try_recv().unwrap().0, "/v1/models");
            assert!(rx.is_empty());
            sidecar.stop().await;
            server.abort();
        }
    }

    #[tokio::test]
    async fn disabling_during_startup_cancels_work_and_clears_readiness() {
        let models = json!({"data":[{"id":std::env::current_exe().unwrap()}]});
        let (sidecar, creds, mut rx, server) = fake_local(models, Behavior::BlockTokenizer).await;
        sidecar.prepare_on_launch(&creds);
        tokio::time::timeout(Duration::from_secs(5), async {
            for endpoint in ["/health", "/v1/models", "/tokenize"] {
                assert_eq!(rx.recv().await.unwrap().0, endpoint);
            }
            sidecar.stop().await;
        })
        .await
        .unwrap();
        assert!(rx.is_empty());
        assert!(!sidecar.known_healthy.load(Ordering::Acquire));
        assert!(sidecar.local.lock().await.startup.is_none());
        server.abort();
    }

    #[tokio::test]
    async fn stale_local_settings_cannot_revive_or_use_a_disabled_decider() {
        use crate::credentials::{
            SETTINGS_CHANGED, save_credentials_preserving_keys, settings_for_request,
        };
        let permit = Arc::new(tokio::sync::Notify::new());
        let models = json!({"data":[{"id":std::env::current_exe().unwrap()}]});
        let (sidecar, mut creds, mut rx, server) =
            fake_local(models, Behavior::PauseModels(permit.clone())).await;
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let path = root.join("synthetic.json");
        creds.system1_api_key = None;
        save_credentials_preserving_keys(&path, &mut creds).unwrap();
        let queued = settings_for_request(&path, None).unwrap();
        permit.notify_one();
        let (held, _) = sidecar.resolve_decider(&queued).await.unwrap();
        assert_eq!(rx.try_recv().unwrap().0, "/health");
        assert_eq!(rx.try_recv().unwrap().0, "/v1/models");
        assert!(sidecar.known_healthy.load(Ordering::Acquire));

        // Disable while the held selection is verifying its model. Even before
        // Stop is delivered the old settings must not reach tokenization.
        let obs = DecisionObservation {
            utterance: "Never transmitted".into(),
            is_partial_speech: false,
            active_app: None,
            open_windows: vec![],
            ax_candidates: vec![],
            frame_jpeg: None,
        };
        let questions = [TypedQuestion {
            name: "probe".into(),
            instructions: "Choose yes".into(),
            kind: QuestionKind::Predicate,
        }];
        let disable = async {
            let req = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(req.0, "/v1/models");
            creds.system1_enabled = false;
            save_credentials_preserving_keys(&path, &mut creds).unwrap();
            permit.notify_one();
        };
        let (answer, ()) = tokio::join!(held.decide(&obs, &questions), disable);
        assert!(
            matches!(answer, Err(slipstream_decide::DecideError::Http(message)) if message == SETTINGS_CHANGED)
        );
        assert!(held.decide(&obs, &questions).await.is_err());
        assert!(sidecar.resolve_decider(&queued).await.is_none());
        assert!(rx.is_empty());

        // The queued worker subscribes after Stop. No cached selection,
        // startup, connection test or status refresh may probe the old server.
        sidecar.stop().await;
        assert!(sidecar.resolve_decider(&queued).await.is_none());
        sidecar.ensure_started_for_creds(Some(&queued)).await;
        assert!(!sidecar.test_connection(&queued).await.ok);
        let status = sidecar.status(&queued).await;
        assert!(!status.ready);
        assert_eq!(status.status_summary, SETTINGS_CHANGED);
        sidecar.prepare_on_launch(&queued);
        await_launch(&sidecar).await;
        assert!(rx.is_empty());
        assert!(!sidecar.known_healthy.load(Ordering::Acquire));
        assert!(sidecar.local.lock().await.child.is_none());
        server.abort();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn late_health_checks_cannot_resurrect_a_disabled_server() {
        for interactive_start in [true, false] {
            let permit = Arc::new(tokio::sync::Notify::new());
            let models = json!({"data":[{"id":std::env::current_exe().unwrap()}]});
            let (sidecar, creds, mut rx, server) = fake_local(
                models,
                Behavior::PauseHealthOnce(Arc::clone(&permit), Arc::new(AtomicBool::new(true))),
            )
            .await;
            let session = sidecar.clone();
            let pending = tokio::spawn(async move {
                if interactive_start {
                    session.ensure_started_for_creds(Some(&creds)).await;
                } else {
                    assert!(!session.test_connection(&creds).await.ok);
                }
            });
            let req = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(req.0, "/health");
            sidecar.stop().await;
            permit.notify_one();
            pending.await.unwrap();
            assert!(rx.is_empty());
            assert!(!sidecar.known_healthy.load(Ordering::Acquire));
            assert!(sidecar.local.lock().await.child.is_none());
            server.abort();
        }
    }

    #[tokio::test]
    async fn stop_during_failed_model_resolution_blocks_screen_fallback() {
        use slipstream_core::{OperatingMode, Orchestrator, PlatformBackend};
        use slipstream_macos::MacOsBackend;
        let permit = Arc::new(tokio::sync::Notify::new());
        let (sidecar, mut creds, mut rx, server) = fake_local(
            json!({"data":[{"id":"other.gguf"}]}),
            Behavior::PauseHealthOnce(permit.clone(), Arc::new(AtomicBool::new(true))),
        )
        .await;
        creds.selected_envelope = Some("local".into());
        creds.local_server_url = "http://127.0.0.1:1/v1".into();
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_synthetic_windows_for_test(Some(Vec::new()));
        let orch = Orchestrator::new(
            mac.clone(),
            slipstream_compat::SkydiveCompatProfile::default(),
        );
        let capture = Arc::new(AtomicBool::new(false));
        let observed = capture.clone();
        let progress: crate::agent::ProgressReporter = Arc::new(move |phase, _| {
            if phase == "Looking at screen" {
                observed.store(true, Ordering::Release);
            }
        });
        let command = crate::agent::run_live_agent_turn_with_context(
            mac.clone(),
            &orch,
            &creds,
            Some(&sidecar),
            "Describe what you see",
            "Whole screen",
            OperatingMode::Drive,
            orch.current_generation(),
            mac.current_cancel_epoch(),
            &[],
            Some(progress),
            Instant::now(),
            None,
        );
        let cancel = async {
            assert_eq!(rx.recv().await.unwrap().0, "/health");
            mac.signal_cancel_epoch_fast(false);
            permit.notify_one();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(command, cancel)
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert!(!capture.load(Ordering::Acquire));
        assert!(
            rx.is_empty(),
            "a cancelled lookup made another model request"
        );
        server.abort();
    }

    #[tokio::test]
    async fn stop_detaches_a_stalled_tokenizer_without_stopping_the_shared_model() {
        use slipstream_core::{OperatingMode, Orchestrator, PlatformBackend};
        use slipstream_macos::MacOsBackend;
        let models = json!({"data":[{"id":std::env::current_exe().unwrap()}]});
        let (sidecar, mut creds, mut rx, server) =
            fake_local(models, Behavior::BlockTokenizer).await;
        creds.selected_envelope = Some("local".into());
        creds.local_server_url = "http://127.0.0.1:1/v1".into();
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_synthetic_windows_for_test(Some(Vec::new()));
        let orch = Orchestrator::new(
            mac.clone(),
            slipstream_compat::SkydiveCompatProfile::default(),
        );
        let before = sidecar.stopped.subscribe();
        let command = crate::agent::run_live_agent_turn_with_context(
            mac.clone(),
            &orch,
            &creds,
            Some(&sidecar),
            "Describe what you see",
            "Whole screen",
            OperatingMode::Drive,
            orch.current_generation(),
            mac.current_cancel_epoch(),
            &[],
            None,
            Instant::now(),
            None,
        );
        let cancel = async {
            for route in ["/health", "/v1/models", "/v1/models", "/tokenize"] {
                assert_eq!(rx.recv().await.unwrap().0, route);
            }
            orch.bump_generation_fast();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(command, cancel)
        })
        .await
        .expect("Stop must retire a pending local decision before the tokenizer responds");
        assert!(matches!(result, Err(e) if e.contains("Cancelled")));
        assert!(rx.is_empty(), "no completion or fallback after Stop");
        assert!(!before.has_changed().unwrap());
        assert!(sidecar.known_healthy.load(Ordering::Acquire));
        server.abort();
    }

    #[tokio::test]
    async fn stop_invalidates_a_held_selection_and_a_pending_decision() {
        let models = json!({"data":[{"id":std::env::current_exe().unwrap()}]});
        let (sidecar, creds, mut rx, server) = fake_local(models, Behavior::BlockTokenizer).await;
        let (held, _) = sidecar.resolve_decider(&creds).await.unwrap();
        let session = sidecar.clone();
        tokio::time::timeout(Duration::from_secs(5), async {
            let pending = tokio::spawn(async move { session.test_connection(&creds).await });
            for route in ["/health", "/v1/models", "/v1/models", "/tokenize"] {
                assert_eq!(rx.recv().await.unwrap().0, route);
            }
            sidecar.stop().await;
            assert!(!pending.await.unwrap().ok);
            let obs = DecisionObservation {
                utterance: "Never transmitted".into(),
                is_partial_speech: false,
                active_app: None,
                open_windows: vec![],
                ax_candidates: vec![],
                frame_jpeg: None,
            };
            assert!(held.decide(&obs, &[]).await.is_err());
            assert!(rx.is_empty());
        })
        .await
        .unwrap();
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn warming_a_spawned_server_requires_a_live_child_and_matching_model() {
        let path = std::env::current_exe().unwrap();
        for (exited, matches) in [(false, false), (true, true), (false, true)] {
            let id = if matches {
                path.to_str().unwrap()
            } else {
                "unrelated.gguf"
            };
            let (sidecar, _, mut rx, server) = fake_local(
                json!({"data":[{"id":id}]}),
                Behavior::LoadingOnce(Arc::new(AtomicBool::new(true))),
            )
            .await;
            assert!(!sidecar.decider.is_healthy().await);
            let mut child = Command::new(if exited { "true" } else { "cat" })
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            if exited {
                child.wait().await.unwrap();
            }
            let work = {
                let mut local = sidecar.local.lock().await;
                sidecar.track_child(&mut local, child, path.clone()).await;
                local.warmup.take().unwrap()
            };
            tokio::time::timeout(Duration::from_secs(5), work)
                .await
                .unwrap()
                .unwrap();
            for endpoint in ["/health", "/health", "/v1/models"] {
                assert_eq!(rx.try_recv().unwrap().0, endpoint);
            }
            if !exited && matches {
                assert_eq!(rx.try_recv().unwrap().0, "/tokenize");
                assert_eq!(rx.try_recv().unwrap().0, "/completion");
            }
            assert_eq!(
                sidecar.known_healthy.load(Ordering::Acquire),
                !exited && matches
            );
            assert!(rx.is_empty());
            sidecar.stop().await;
            server.abort();
        }
    }

    async fn probe_reply(
        dialect: &'static str,
        answer: serde_json::Value,
    ) -> DecisionModelTestResult {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let answers = serde_json::json!({"answers":{"probe_route":answer}});
            let body = if dialect == "openai_chat" {
                assert!(req.contains("POST /v1/chat/completions"));
                serde_json::json!({"choices":[{"message":{"content":answers.to_string()}}]})
                    .to_string()
            } else {
                assert!(req.contains(&format!("POST /v1/{dialect}")));
                answers.to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let sidecar = SystemOneSidecar::new();
        let creds = StoredCredentials {
            system1_enabled: true,
            system1_mode: "api".into(),
            system1_dialect: dialect.into(),
            system1_base_url: format!("http://{addr}/v1"),
            system1_model: "gpt-6-luna".into(),
            system1_api_key: Some("sk-test-decision".into()),
            ..StoredCredentials::default()
        };

        let status = sidecar.status(&creds).await;
        assert!(status.enabled);
        assert!(status.ready);
        assert!(status.status_summary.contains("gpt-6-luna"));

        let res = sidecar.test_connection(&creds).await;
        server.await.unwrap();
        res
    }

    #[tokio::test]
    async fn sidecar_test_connection_probes_decision_api_mode_and_reports_choice() {
        let reply =
            serde_json::json!({"choice":"list_open_apps","probability":0.97,"abstain":false});
        for dialect in ["openai_chat", "decisions", "systemone"] {
            let res = probe_reply(dialect, reply.clone()).await;
            assert!(res.ok, "expected ok, got: {res:?}");
            assert_eq!(res.mode, "api");
            assert!(res.message.contains("list_open_apps"));
        }
    }

    #[tokio::test]
    async fn sidecar_probe_requires_the_expected_confident_decision() {
        use serde_json::json;
        for dialect in ["openai_chat", "decisions", "systemone"] {
            for answer in [
                json!({"choice":"escalate_vision_vlm","probability":0.99}),
                json!({"choice":"list_open_apps","probability":0.99,"abstain":true}),
                json!({"choice":"list_open_apps","probability":0.99,"unbound":true}),
                json!({"choice":"list_open_apps","probability":0.99,"abstain":"false"}),
                json!({"choice":"list_open_apps","probability":0.99,"unbound":1}),
                json!({"choice":"list_open_apps","probability":0.57}),
                json!({"choice":"list_open_apps","probability":1.1}),
                json!({"choice":"list_open_apps","noul":0.99,"probability":0.01}),
                json!({"choice":"list_open_apps","probability":0.99,
                    "probabilities":{"list_open_apps":0.01,"escalate_vision_vlm":0.99}}),
                json!({"choice":"list_open_apps"}),
                json!({"probability":1}),
            ] {
                let result = probe_reply(dialect, answer.clone()).await;
                assert!(!result.ok, "{dialect} accepted {answer}");
            }
        }
    }
}
