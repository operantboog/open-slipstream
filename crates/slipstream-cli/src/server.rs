use crate::agent::{DialogueTurn, PlanStatus, ProgressReporter, run_live_agent_turn_with_context};
use crate::credentials::{
    SETTINGS_CHANGED, StoredCredentials, build_public_status, default_secrets_file,
    discover_provider_models, mutate_credentials_preserving_keys,
    mutate_guard_settings_preserving_model_revision, remove_provider_api_key, settings_for_request,
    update_remote_endpoint,
};
use crate::mission::{
    INTERRUPT_PENDING, InterruptGuard, MissionManager, MissionSelection, MissionStart,
    TASK_APPEARED, should_run_autonomous_mission,
};
use crate::system1_sidecar::SystemOneSidecar;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse},
    routing::{get, post},
};
use serde::Deserialize;
use slipstream_compat::SkydiveCompatProfile;
use slipstream_core::{OperatingMode, Orchestrator, PlatformBackend, builtin_caliber_catalog};
use slipstream_macos::MacOsBackend;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const INDEX_HTML: &str = include_str!("../../../apps/slipstream-desktop/public/index.html");
const STYLES_CSS: &str = include_str!("../../../apps/slipstream-desktop/public/styles.css");
const APP_JS: &str = include_str!("../../../apps/slipstream-desktop/public/app.js");
const MANIFEST_JSON: &str =
    include_str!("../../../apps/slipstream-desktop/public/manifest.webmanifest");
const APPLE_TOUCH_PNG: &[u8] =
    include_bytes!("../../../apps/slipstream-desktop/public/apple-touch-icon.png");
const ICON_192_PNG: &[u8] = include_bytes!("../../../apps/slipstream-desktop/public/icon-192.png");
const ICON_512_PNG: &[u8] = include_bytes!("../../../apps/slipstream-desktop/public/icon-512.png");
const FAVICON_32_PNG: &[u8] =
    include_bytes!("../../../apps/slipstream-desktop/public/favicon-32.png");

#[derive(Debug, Clone, serde::Serialize)]
struct LiveStep {
    phase: String,
    detail: String,
    elapsed_ms: u64,
}

#[derive(Debug, Clone, serde::Serialize)]
struct LiveExecutionState {
    active: bool,
    #[serde(skip)]
    thread_epoch: u64,
    run_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress_id: Option<uuid::Uuid>,
    prompt: String,
    target: String,
    mode: String,
    phase: String,
    detail: String,
    started_at_ms: u64,
    elapsed_ms: u64,
    steps: Vec<LiveStep>,
}

impl Default for LiveExecutionState {
    fn default() -> Self {
        Self {
            active: false,
            thread_epoch: 0,
            run_id: 0,
            progress_id: None,
            prompt: String::new(),
            target: String::new(),
            mode: String::new(),
            phase: "Idle".into(),
            detail: String::new(),
            started_at_ms: 0,
            elapsed_ms: 0,
            steps: Vec::new(),
        }
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct UiAppState {
    mac_backend: Arc<MacOsBackend>,
    orchestrator: Arc<Orchestrator<MacOsBackend>>,
    sidecar: SystemOneSidecar,
    missions: MissionManager,
    guards: Arc<crate::guards::DesktopBudgetGuard>,
    secrets_path: PathBuf,
    subscription_epoch: Arc<AtomicU64>,
    thread_epoch: Arc<AtomicU64>,
    dialogue_thread: Arc<Mutex<DialogueThread>>,
    live_exec: Arc<Mutex<LiveExecutionState>>,
}

#[derive(Deserialize)]
struct ExecuteReq {
    settings_revision: Option<Uuid>,
    // Echo only in transient progress. This never grants access or selects
    // a mission, worker, application, conversation or cancellation target.
    #[serde(default)]
    progress_id: Option<uuid::Uuid>,
    prompt: String,
    #[serde(default)]
    mission_id: Option<String>,
    mode: String,
    #[serde(default = "default_target")]
    target: String,
}

fn default_target() -> String {
    "Whole screen".into()
}

#[derive(Deserialize)]
struct SaveApiKeyReq {
    settings_revision: Option<Uuid>,
    provider: String,
    model: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    #[serde(default)]
    clear: bool,
}

#[derive(Deserialize)]
struct SelectModelReq {
    settings_revision: Option<Uuid>,
    envelope: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    custom_base_url: Option<String>,
    local_server_url: Option<String>,
    system1_enabled: Option<bool>,
}

#[derive(Deserialize)]
struct SaveLocalReq {
    settings_revision: Option<Uuid>,
    #[serde(default)]
    server_url: String,
    model: Option<String>,
}

#[derive(Deserialize)]
struct TestConnectionReq {
    settings_revision: Option<Uuid>,
    envelope: Option<String>,
    provider: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize)]
struct SaveDecisionModelReq {
    settings_revision: Option<Uuid>,
    enabled: Option<bool>,
    mode: Option<String>,
    dialect: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    local_model_path: Option<String>,
    #[serde(default)]
    clear_key: bool,
}

#[derive(Deserialize)]
struct SaveRealtimeGpuReq {
    settings_revision: Option<Uuid>,
    enabled: Option<bool>,
    protocol: Option<String>,
    url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    fallback_to_primary: Option<bool>,
    #[serde(default)]
    clear_key: bool,
}

#[derive(Deserialize)]
struct SaveRemoteReq {
    settings_revision: Option<Uuid>,
    server_url: String,
    model: Option<String>,
    bearer_token: Option<String>,
    #[serde(default)]
    clear_token: bool,
}

#[derive(Deserialize)]
struct ChatGptAuthReq {
    settings_revision: Option<Uuid>,
    method: String, // "codex" | "disconnect"
}

#[derive(Deserialize)]
struct ClaudeAuthReq {
    action: String, // "connect" | "disconnect"
}

#[derive(Deserialize)]
struct OpenPrivacyReq {
    pane: String, // "accessibility" | "screen"
}

#[derive(Deserialize)]
struct StartMissionReq {
    settings_revision: Option<Uuid>,
    prompt: String,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default = "default_target")]
    target: String,
    duration_mins: Option<u64>,
}

fn default_mode() -> String {
    "background".into()
}

#[derive(Deserialize)]
struct ControlMissionReq {
    settings_revision: Option<Uuid>,
    action: String, // "pause" | "resume" | "stop"
    mission_id: Option<String>,
}

#[derive(Deserialize)]
struct SteerMissionReq {
    settings_revision: Option<Uuid>,
    message: String,
    mission_id: Option<String>,
}

#[derive(Deserialize)]
struct UpdateGuardsReq {
    settings_revision: Option<Uuid>,
    ask_before_irreversible: Option<bool>,
    budget_guard_enabled: Option<bool>,
    session_budget_cap_usd: Option<f64>,
    idle_auto_pause_enabled: Option<bool>,
    idle_auto_pause_secs: Option<u64>,
}

#[derive(Clone)]
pub struct UiShutdownGuard {
    mac_backend: Arc<MacOsBackend>,
    orchestrator: Arc<Orchestrator<MacOsBackend>>,
    missions: MissionManager,
}

impl UiShutdownGuard {
    #[cfg(test)]
    pub fn new(
        mac_backend: Arc<MacOsBackend>,
        orchestrator: Arc<Orchestrator<MacOsBackend>>,
        missions: MissionManager,
    ) -> Self {
        Self {
            mac_backend,
            orchestrator,
            missions,
        }
    }

    /// Pauses any currently running mission worker (preserving all `Paused` and `PausedHumanGate`
    /// resumable checkpoints per `SPEC.md:28`!) and releases all held OS modifiers and mouse buttons
    /// synchronously before process teardown (`P0-A` + `P0-H`).
    pub async fn shutdown_and_release(&self) -> Option<String> {
        // 1. Signal `< 1 µs` pause-kind atomic cancellation FIRST (WITHOUT bumping orchestrator
        //    generation yet, because generation invalidation maps to terminal `Stopped` in workers!).
        let _ = self.mac_backend.signal_cancel_epoch_fast(true);
        // 2. Pause ONLY currently running missions (`status = 'running'`), fencing & joining any
        //    active worker while preserving `Paused` and `PausedHumanGate` checkpoints intact!
        let mut pause_err_warn: Option<String> = None;
        let paused_ids = match self
            .missions
            .pause_running_on_shutdown("Paused on application exit — press Resume to continue.")
            .await
        {
            Ok(ids) => ids,
            Err(e) => {
                pause_err_warn = Some(format!(
                    "Unable to verify durable OS release/pause on shutdown ({e})."
                ));
                Vec::new()
            }
        };
        let _ = self.orchestrator.advance_generation_for_shutdown();
        let local_warn = self.missions.db.release_local_holds_if_no_running_owner();
        let drained = self.mac_backend.drain_owner_release_warnings();
        let mut combined_warn: Option<String> = None;
        for msg_opt in [
            pause_err_warn.as_deref(),
            local_warn.as_deref(),
            drained.as_deref(),
        ] {
            if let Some(m) = msg_opt
                && crate::mission::release_warning_present(m)
            {
                match combined_warn.as_mut() {
                    Some(existing) => {
                        if !existing.contains(m) {
                            existing.push_str(" — ");
                            existing.push_str(m);
                        }
                    }
                    None => combined_warn = Some(m.to_string()),
                }
            }
        }
        if let Some(ref warn) = combined_warn {
            eprintln!("[slipstream] shutdown release warning: {warn}");
            let reason_with_warn =
                format!("Paused on application exit — press Resume to continue. — {warn}");
            for mid in &paused_ids {
                let _ = self
                    .missions
                    .db
                    .append_release_warning_to_paused_mission(mid, &reason_with_warn);
            }
        }
        combined_warn
    }
}

pub fn build_ui_router_and_guard(sidecar: SystemOneSidecar) -> (Router, UiShutdownGuard) {
    let mac = Arc::new(MacOsBackend::new(true));
    let profile = SkydiveCompatProfile::default();
    mac.set_takeover_sensitivity(profile.takeover.sensitivity);
    // `P0-I`: Start sub-millisecond (`500 µs`) zero-TCC hardware Escape×2 & takeover monitor!
    MacOsBackend::start_hardware_interrupt_monitor(&mac);
    #[cfg(target_os = "macos")]
    mac.prepare_ui_accessibility();
    let secrets_path = default_secrets_file();
    if let Ok(initial_creds) = settings_for_request(&secrets_path, None) {
        sidecar.prepare_on_launch(&initial_creds);
    }

    let orchestrator = Arc::new(Orchestrator::new(Arc::clone(&mac), profile));
    let missions = MissionManager::new(
        Arc::clone(&mac),
        Arc::clone(&orchestrator),
        sidecar.clone(),
        secrets_path.clone(),
    );
    build_ui_router_with_manager(mac, orchestrator, sidecar, missions, secrets_path)
}

pub(crate) fn build_ui_router_with_manager(
    mac: Arc<MacOsBackend>,
    orchestrator: Arc<Orchestrator<MacOsBackend>>,
    sidecar: SystemOneSidecar,
    missions: MissionManager,
    secrets_path: PathBuf,
) -> (Router, UiShutdownGuard) {
    let guard = UiShutdownGuard {
        mac_backend: Arc::clone(&mac),
        orchestrator: Arc::clone(&orchestrator),
        missions: missions.clone(),
    };

    let guards = Arc::clone(&missions.guards);
    let state = UiAppState {
        mac_backend: Arc::clone(&mac),
        orchestrator,
        sidecar,
        missions,
        guards,
        secrets_path,
        subscription_epoch: Default::default(),
        thread_epoch: Default::default(),
        dialogue_thread: Default::default(),
        live_exec: Arc::new(Mutex::new(LiveExecutionState::default())),
    };

    let router = Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route(
            "/styles.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    STYLES_CSS,
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    APP_JS,
                )
            }),
        )
        .route(
            "/manifest.webmanifest",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/manifest+json")],
                    MANIFEST_JSON,
                )
            }),
        )
        .route(
            "/apple-touch-icon.png",
            get(|| async { png_resp(APPLE_TOUCH_PNG) }),
        )
        .route("/icon-192.png", get(|| async { png_resp(ICON_192_PNG) }))
        .route("/icon-512.png", get(|| async { png_resp(ICON_512_PNG) }))
        .route(
            "/favicon-32.png",
            get(|| async { png_resp(FAVICON_32_PNG) }),
        )
        .route(
            "/api/calibers",
            get(|| async { Json(builtin_caliber_catalog()) }),
        )
        .route("/api/credentials/status", get(api_credentials_status))
        .route("/api/credentials/select", post(api_select_model))
        .route("/api/credentials/api-key", post(api_save_api_key))
        .route("/api/credentials/remote", post(api_save_remote))
        .route("/api/credentials/local", post(api_save_local))
        .route("/api/credentials/test", post(api_test_connection))
        .route(
            "/api/credentials/decision-model",
            post(api_save_decision_model),
        )
        .route(
            "/api/credentials/decision-model/test",
            post(api_test_decision_model),
        )
        .route(
            "/api/credentials/realtime-gpu",
            post(api_save_realtime_gpu),
        )
        .route(
            "/api/credentials/realtime-gpu/test",
            post(api_test_realtime_gpu),
        )
        .route("/api/providers/models", get(api_provider_models))
        .route("/api/auth/chatgpt", post(api_auth_chatgpt))
        .route("/api/auth/callback", get(api_oauth_callback))
        .route("/api/auth/claude", post(api_auth_claude))
        .route("/api/system/windows", get(api_list_windows))
        .route(
            "/api/system/permissions/open",
            post(api_open_privacy_settings),
        )
        .route("/api/execute", post(api_execute))
        .route("/api/execution/status", get(api_execution_status))
        .route("/api/thread", get(api_thread_get))
        .route("/api/thread/clear", post(api_thread_clear))
        .route("/api/missions/status", get(api_missions_status))
        .route("/api/missions/screenshot", get(api_mission_screenshot))
        .route("/api/missions/start", post(api_missions_start))
        .route("/api/missions/control", post(api_missions_control))
        .route("/api/missions/steer", post(api_missions_steer))
        .route("/api/guards/status", get(api_guards_status))
        .route("/api/guards/settings", post(api_guards_settings))
        .route("/api/guards/acknowledge-budget", post(api_guards_ack_budget))
        .route("/api/guards/reset-spend", post(api_guards_reset_spend))
        .route("/api/guards/activity", post(api_guards_activity))
        .route("/api/barge-in", post(api_barge_in))
        .with_state(state);
    (router, guard)
}

pub async fn bind_local_ui_server(
    port: u16,
    companion_remote: bool,
) -> std::io::Result<(SocketAddr, tokio::net::TcpListener)> {
    let host = if companion_remote {
        [0, 0, 0, 0]
    } else {
        [127, 0, 0, 1]
    };
    let listener = tokio::net::TcpListener::bind(SocketAddr::from((host, port))).await?;
    let local_addr = listener.local_addr()?;
    Ok((local_addr, listener))
}

pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

pub async fn run_ui_server(port: u16, companion_remote: bool) -> std::io::Result<()> {
    let (addr, listener) = bind_local_ui_server(port, companion_remote).await?;
    let sidecar = SystemOneSidecar::new();
    let (router, shutdown_guard) = build_ui_router_and_guard(sidecar.clone());
    println!("Slipstream local IPC listening on http://{addr}");
    let res = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    shutdown_guard.shutdown_and_release().await;
    sidecar.stop().await;
    res
}

fn png_resp(bytes: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/png")], bytes)
}

async fn status_for_state(
    st: &UiAppState,
    creds: &crate::credentials::StoredCredentials,
) -> crate::credentials::PublicAuthStatus {
    st.guards.sync_from_creds(creds);
    let perm = st.mac_backend.probe_permissions();
    let s1 = st.sidecar.status(creds).await;
    let mut pub_status = build_public_status(
        creds,
        perm.accessibility_trusted,
        perm.screen_capture_granted,
        Some(&s1),
    );
    pub_status.guards = st.guards.snapshot(now_epoch_ms());
    pub_status
}

async fn api_guards_status(State(st): State<UiAppState>) -> impl IntoResponse {
    if let Ok(creds) = settings_for_request(&st.secrets_path, None) {
        st.guards.sync_from_creds(&creds);
    }
    (
        StatusCode::OK,
        Json(serde_json::to_value(st.guards.snapshot(now_epoch_ms())).unwrap()),
    )
}

async fn api_guards_settings(
    State(st): State<UiAppState>,
    Json(req): Json<UpdateGuardsReq>,
) -> impl IntoResponse {
    if let Some(cap) = req.session_budget_cap_usd
        && (!cap.is_finite() || !(0.0..=1000.0).contains(&cap))
    {
        return account_error(
            StatusCode::BAD_REQUEST,
            "Enter a spending cap between $0.00 (off) and $1,000.00.",
        );
    }
    if let Some(secs) = req.idle_auto_pause_secs
        && secs > 3600
    {
        return account_error(
            StatusCode::BAD_REQUEST,
            "Idle auto-pause must be between 0 and 3600 seconds.",
        );
    }
    let mutated = mutate_guard_settings_preserving_model_revision(
        &st.secrets_path,
        req.settings_revision,
        |creds| {
            if let Some(ask) = req.ask_before_irreversible {
                creds.ask_before_irreversible = ask;
            }
            if let Some(enabled) = req.budget_guard_enabled {
                creds.budget_guard_enabled = enabled;
            }
            if let Some(cap) = req.session_budget_cap_usd {
                creds.session_budget_cap_cents = (cap.clamp(0.0, 1000.0) * 100.0).round() as u64;
            }
            if let Some(idle_en) = req.idle_auto_pause_enabled {
                creds.idle_auto_pause_enabled = idle_en;
            }
            if let Some(secs) = req.idle_auto_pause_secs {
                creds.idle_auto_pause_secs = secs.min(3600);
            }
        });
    match mutated {
        Ok(creds) => {
            st.guards.sync_from_creds(&creds);
            st.guards.record_user_activity(now_epoch_ms());
            let st_pub = status_for_state(&st, &creds).await;
            (StatusCode::OK, Json(serde_json::to_value(st_pub).unwrap()))
        }
        Err(e) => settings_write_error(e),
    }
}

async fn api_guards_ack_budget(State(st): State<UiAppState>) -> impl IntoResponse {
    let snap = st.guards.acknowledge_50_percent(now_epoch_ms());
    (StatusCode::OK, Json(serde_json::to_value(snap).unwrap()))
}

async fn api_guards_reset_spend(State(st): State<UiAppState>) -> impl IntoResponse {
    let snap = st.guards.reset_session_spend(now_epoch_ms());
    (StatusCode::OK, Json(serde_json::to_value(snap).unwrap()))
}

async fn api_guards_activity(State(st): State<UiAppState>) -> impl IntoResponse {
    let ts = now_epoch_ms();
    st.guards.record_user_activity(ts);
    (
        StatusCode::OK,
        Json(serde_json::to_value(st.guards.snapshot(ts)).unwrap()),
    )
}

type CommandFailure = (StatusCode, Json<serde_json::Value>);

fn command_error_status(message: &str) -> StatusCode {
    if matches!(
        message,
        TASK_APPEARED | SETTINGS_CHANGED | INTERRUPT_PENDING
    ) {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn task_error(message: String) -> CommandFailure {
    if message == SETTINGS_CHANGED {
        settings_conflict()
    } else {
        (
            command_error_status(&message),
            Json(serde_json::json!({"error":message})),
        )
    }
}

fn settings_conflict() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({"error":SETTINGS_CHANGED,"settings_changed":true})),
    )
}

fn settings_write_error(err: std::io::Error) -> (StatusCode, Json<serde_json::Value>) {
    if err.kind() == std::io::ErrorKind::InvalidInput {
        settings_conflict()
    } else {
        account_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the model selection. Check Models before continuing.",
        )
    }
}

fn checked_settings(
    st: &UiAppState,
    expected: Option<Uuid>,
) -> Result<StoredCredentials, (StatusCode, Json<serde_json::Value>)> {
    settings_for_request(&st.secrets_path, expected).map_err(|msg| {
        if msg == SETTINGS_CHANGED {
            settings_conflict()
        } else {
            account_error(StatusCode::INTERNAL_SERVER_ERROR, &msg)
        }
    })
}

async fn api_credentials_status(State(st): State<UiAppState>) -> impl IntoResponse {
    let creds = match checked_settings(&st, None) {
        Ok(c) => c,
        Err(response) => return response,
    };
    let status = status_for_state(&st, &creds).await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    (StatusCode::OK, Json(serde_json::json!(status)))
}

async fn api_provider_models(
    State(st): State<UiAppState>,
    Query(params): Query<BTreeMap<String, String>>,
) -> impl IntoResponse {
    let Ok(expected) = params
        .get("settings_revision")
        .map(|r| Uuid::parse_str(r))
        .transpose()
    else {
        return settings_conflict();
    };
    let creds = match checked_settings(&st, expected) {
        Ok(c) => c,
        Err(response) => return response,
    };
    let provider = params
        .get("provider")
        .map(String::as_str)
        .unwrap_or(&creds.active_provider);
    let models = discover_provider_models(&creds, provider).await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "provider": provider,
            "selected_model": match provider {
                "local" => creds.local_model.clone().unwrap_or_default(),
                "remote" => creds.remote_model.clone().unwrap_or_else(|| "qwen3-vl-8b".into()),
                _ => creds.model_for_provider(provider),
            },
            "models": models,
        })),
    )
}

async fn api_select_model(
    State(st): State<UiAppState>,
    Json(req): Json<SelectModelReq>,
) -> impl IntoResponse {
    if req.envelope.is_some() {
        st.subscription_epoch.fetch_add(1, Ordering::SeqCst);
    }
    let mutated = mutate_credentials_preserving_keys(
        &st.secrets_path,
        req.settings_revision,
        |creds| {
            if let Some(env) = req
                .envelope
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                creds.selected_envelope = Some(env.to_string());
            }
            creds.select_provider_model(req.provider.as_deref(), req.model.as_deref());
            if let Some(base) = req.custom_base_url {
                creds.custom_base_url = base.trim().to_string();
            }
            if let Some(local_url) = req.local_server_url
                && let Ok(valid) = crate::credentials::validate_loopback_local_url(&local_url)
            {
                creds.local_server_url = valid;
            }
            if let Some(s1_en) = req.system1_enabled {
                creds.system1_enabled = s1_en;
            }
        });

    match mutated {
        Ok(creds) => {
            if let Some(s1_en) = req.system1_enabled {
                if s1_en && !creds.system1_mode.eq_ignore_ascii_case("api") {
                    st.sidecar.ensure_started_for_creds(Some(&creds)).await;
                } else if !s1_en {
                    st.sidecar.stop().await;
                }
            }
            let st_pub = status_for_state(&st, &creds).await;
            if creds.check_receipt().is_err() {
                return settings_conflict();
            }
            (StatusCode::OK, Json(serde_json::to_value(st_pub).unwrap()))
        }
        Err(e) => settings_write_error(e),
    }
}

async fn api_save_api_key(
    State(st): State<UiAppState>,
    Json(req): Json<SaveApiKeyReq>,
) -> impl IntoResponse {
    let prov = req.provider.trim().to_ascii_lowercase();
    if req.clear && !prov.is_empty() {
        return match remove_provider_api_key(&st.secrets_path, req.settings_revision, &prov) {
            Ok(creds) => {
                let st_pub = status_for_state(&st, &creds).await;
                if creds.check_receipt().is_err() {
                    return settings_conflict();
                }
                (StatusCode::OK, Json(serde_json::to_value(st_pub).unwrap()))
            }
            Err(e) => settings_write_error(e),
        };
    }

    let mutated = mutate_credentials_preserving_keys(
        &st.secrets_path,
        req.settings_revision,
        |creds| {
            creds.selected_envelope = Some("cloud".into());
            creds.select_provider_model(Some(&prov), req.model.as_deref());
            if !prov.is_empty()
                && let Some(key) = req
                    .api_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                creds.api_keys.insert(prov, key.to_string());
            }
            if let Some(url) = req.base_url {
                creds.custom_base_url = url.trim().to_string();
            }
        });

    match mutated {
        Ok(creds) => {
            let st_pub = status_for_state(&st, &creds).await;
            if creds.check_receipt().is_err() {
                return settings_conflict();
            }
            (StatusCode::OK, Json(serde_json::to_value(st_pub).unwrap()))
        }
        Err(e) => settings_write_error(e),
    }
}

async fn api_save_remote(
    State(st): State<UiAppState>,
    Json(req): Json<SaveRemoteReq>,
) -> impl IntoResponse {
    let mut wiped = false;
    let mutated = mutate_credentials_preserving_keys(
        &st.secrets_path,
        req.settings_revision,
        |creds| {
            creds.selected_envelope = Some("remote".into());
            wiped = update_remote_endpoint(
                creds,
                &req.server_url,
                req.model.as_deref(),
                req.bearer_token.as_deref(),
                req.clear_token,
            );
        });
    match mutated {
        Ok(creds) => {
            let st_pub = status_for_state(&st, &creds).await;
            if creds.check_receipt().is_err() {
                return settings_conflict();
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "wiped_previous_token": wiped,
                    "status": st_pub,
                })),
            )
        }
        Err(e) => settings_write_error(e),
    }
}

async fn api_save_local(
    State(st): State<UiAppState>,
    Json(req): Json<SaveLocalReq>,
) -> impl IntoResponse {
    let valid_url = match crate::credentials::validate_loopback_local_url(&req.server_url) {
        Ok(u) => u,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            );
        }
    };

    let mutated = mutate_credentials_preserving_keys(
        &st.secrets_path,
        req.settings_revision,
        |creds| {
            creds.selected_envelope = Some("local".into());
            creds.local_server_url = valid_url.clone();
            if let Some(m) = req.model.as_deref().map(str::trim) {
                creds.local_model = if m.is_empty() {
                    None
                } else {
                    Some(m.to_string())
                };
            }
        });
    match mutated {
        Ok(creds) => {
            let st_pub = status_for_state(&st, &creds).await;
            if creds.check_receipt().is_err() {
                return settings_conflict();
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "status": st_pub })),
            )
        }
        Err(e) => settings_write_error(e),
    }
}

async fn api_test_connection(
    State(st): State<UiAppState>,
    Json(req): Json<TestConnectionReq>,
) -> impl IntoResponse {
    let creds = match checked_settings(&st, req.settings_revision) {
        Ok(c) => c,
        Err(response) => return response,
    };
    let result = crate::agent::test_model_connection(
        &creds,
        req.envelope.as_deref(),
        req.provider.as_deref(),
        req.model.as_deref(),
    )
    .await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    let status = if result.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(serde_json::to_value(result).unwrap()))
}

fn store_decision_settings(
    path: &std::path::Path,
    req: SaveDecisionModelReq,
) -> Result<(StoredCredentials, bool), CommandFailure> {
    let mut local_path_changed = false;
    let mut needs_replacement = false;
    let replacement = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mutated = mutate_credentials_preserving_keys(path, req.settings_revision, |creds| {
        // A preset can omit the key entirely. Check the current pairing
        // under the write lock before applying any part of this save.
        if !req.clear_key
            && replacement.is_none()
            && creds
                .system1_api_key
                .as_deref()
                .is_some_and(|k| !k.trim().is_empty())
            && req.base_url.as_deref().is_some_and(|url| {
                !crate::credentials::same_decision_base(&creds.system1_base_url, url)
            })
        {
            needs_replacement = true;
            return;
        }
        if let Some(en) = req.enabled {
            creds.system1_enabled = en;
        }
        if let Some(m) = req.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            creds.system1_mode = if m.eq_ignore_ascii_case("api") {
                "api".into()
            } else {
                "local".into()
            };
        }
        if let Some(d) = req
            .dialect
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            creds.system1_dialect = d.to_ascii_lowercase();
        }
        if let Some(url) = req.base_url.as_deref() {
            creds.system1_base_url = crate::credentials::normalize_openai_base_url(url);
        }
        if let Some(model) = req.model.as_deref() {
            creds.system1_model = model.trim().to_string();
        }
        if let Some(local_p) = req.local_model_path.as_deref() {
            let trimmed_p = local_p.trim().to_string();
            if trimmed_p != creds.system1_local_model_path {
                local_path_changed = true;
            }
            creds.system1_local_model_path = trimmed_p;
        }
        if req.clear_key {
            creds.system1_api_key = None;
        } else if let Some(k) = replacement {
            creds.system1_api_key = Some(k.to_string());
        }
    });

    match mutated {
        Ok(_) if needs_replacement => Err(account_error(
            StatusCode::BAD_REQUEST,
            "Use Replace key or Remove before changing the Decision API address. Then choose your main model again.",
        )),
        Ok(creds) => Ok((creds, local_path_changed)),
        Err(e) => Err(settings_write_error(e)),
    }
}

async fn api_save_decision_model(
    State(st): State<UiAppState>,
    Json(req): Json<SaveDecisionModelReq>,
) -> impl IntoResponse {
    let (creds, local_path_changed) = match store_decision_settings(&st.secrets_path, req) {
        Ok(saved) => saved,
        Err(response) => return response,
    };
    if creds.system1_enabled && !creds.system1_mode.eq_ignore_ascii_case("api") {
        if local_path_changed {
            st.sidecar.stop().await;
        }
        st.sidecar.ensure_started_for_creds(Some(&creds)).await;
    } else {
        st.sidecar.stop().await;
    }
    let st_pub = status_for_state(&st, &creds).await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    (StatusCode::OK, Json(serde_json::to_value(st_pub).unwrap()))
}

fn store_realtime_gpu_settings(
    path: &std::path::Path,
    req: SaveRealtimeGpuReq,
) -> Result<StoredCredentials, CommandFailure> {
    let mut needs_replacement = false;
    let mut invalid_url = false;
    let mut missing_url_for_enable = false;
    let replacement = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mutated = mutate_credentials_preserving_keys(path, req.settings_revision, |creds| {
        if let Some(raw_url) = req.url.as_deref() {
            let normalized = crate::credentials::normalize_realtime_gpu_url(raw_url);
            if !normalized.is_empty()
                && crate::credentials::private_or_frontier_endpoint(&normalized).is_none()
            {
                invalid_url = true;
                return;
            }
            if !req.clear_key
                && replacement.is_none()
                && creds
                    .realtime_gpu_api_key
                    .as_deref()
                    .is_some_and(|k| !k.trim().is_empty())
                && !normalized.is_empty()
                && !crate::credentials::same_realtime_gpu_base(&creds.realtime_gpu_url, &normalized)
            {
                needs_replacement = true;
                return;
            }
        }
        let next_url = req
            .url
            .as_deref()
            .map(crate::credentials::normalize_realtime_gpu_url)
            .unwrap_or_else(|| {
                crate::credentials::normalize_realtime_gpu_url(&creds.realtime_gpu_url)
            });
        if req.enabled == Some(true)
            && (next_url.is_empty()
                || crate::credentials::private_or_frontier_endpoint(&next_url).is_none())
        {
            missing_url_for_enable = true;
            return;
        }
        if let Some(en) = req.enabled {
            creds.realtime_gpu_enabled = en;
        }
        if let Some(p) = req
            .protocol
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            creds.realtime_gpu_protocol = crate::credentials::normalize_realtime_gpu_protocol(p);
        }
        if req.url.is_some() {
            creds.realtime_gpu_url = next_url;
            if creds.realtime_gpu_url.is_empty() {
                creds.realtime_gpu_enabled = false;
                creds.realtime_gpu_api_key = None;
            }
        }
        if let Some(model) = req.model.as_deref() {
            creds.realtime_gpu_model = model.trim().to_string();
        }
        if let Some(fb) = req.fallback_to_primary {
            creds.realtime_gpu_fallback_to_primary = fb;
        }
        if req.clear_key {
            creds.realtime_gpu_api_key = None;
        } else if let Some(k) = replacement {
            creds.realtime_gpu_api_key = Some(k.to_string());
        }
    });

    match mutated {
        Ok(_) if invalid_url => Err(account_error(
            StatusCode::BAD_REQUEST,
            "Enter a valid https:// address, or an http:// localhost/LAN/Tailscale address for your Real-Time GPU server.",
        )),
        Ok(_) if needs_replacement => Err(account_error(
            StatusCode::BAD_REQUEST,
            "Use Replace key or Remove before changing the Real-Time GPU server address.",
        )),
        Ok(_) if missing_url_for_enable => Err(account_error(
            StatusCode::BAD_REQUEST,
            "Save a valid Real-Time GPU server address before turning on GPU mode.",
        )),
        Ok(creds) => Ok(creds),
        Err(e) => Err(settings_write_error(e)),
    }
}

async fn api_save_realtime_gpu(
    State(st): State<UiAppState>,
    Json(req): Json<SaveRealtimeGpuReq>,
) -> impl IntoResponse {
    let creds = match store_realtime_gpu_settings(&st.secrets_path, req) {
        Ok(saved) => saved,
        Err(response) => return response,
    };
    let st_pub = status_for_state(&st, &creds).await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    (StatusCode::OK, Json(serde_json::to_value(st_pub).unwrap()))
}

async fn api_test_realtime_gpu(
    State(st): State<UiAppState>,
    request: Option<Json<TestConnectionReq>>,
) -> impl IntoResponse {
    let settings_revision = request.as_ref().and_then(|r| r.settings_revision);
    let creds = match checked_settings(&st, settings_revision) {
        Ok(c) => c,
        Err(response) => return response,
    };
    let api_key = creds.resolve_realtime_gpu_api_key();
    let result = crate::flashcua::test_realtime_gpu_endpoint(
        &creds.realtime_gpu_url,
        &creds.realtime_gpu_protocol,
        &creds.realtime_gpu_model,
        api_key.as_deref(),
    )
    .await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    let status = if result.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(serde_json::to_value(result).unwrap()))
}

async fn api_test_decision_model(
    State(st): State<UiAppState>,
    request: Option<Json<TestConnectionReq>>,
) -> impl IntoResponse {
    if request
        .as_ref()
        .is_some_and(|req| req.model.is_some() || req.provider.is_some() || req.envelope.is_some())
    {
        return account_error(
            StatusCode::BAD_REQUEST,
            "A decision model test cannot override the main model.",
        );
    }
    let expected = request.and_then(|req| req.settings_revision);
    let creds = match checked_settings(&st, expected) {
        Ok(c) => c,
        Err(response) => return response,
    };
    let result = st.sidecar.test_connection(&creds).await;
    if creds.check_receipt().is_err() {
        return settings_conflict();
    }
    let status = if result.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(serde_json::to_value(result).unwrap()))
}

fn account_error(status: StatusCode, message: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        status,
        Json(serde_json::json!({"ok":false, "error":message})),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountChoice {
    UseCodex,
    Disconnect,
    ClearLegacyClaude,
}

// An account check can complete after another client changed the model or
// disconnected. Compare the revision inside the serialized settings write.
fn store_account_choice(
    st: &UiAppState,
    choice: AccountChoice,
    epoch: u64,
    expected: Option<Uuid>,
) -> std::io::Result<Option<crate::credentials::StoredCredentials>> {
    let mut applied = false;
    let saved = mutate_credentials_preserving_keys(&st.secrets_path, expected, |creds| {
        let subscription = creds.effective_envelope() == "subscription";
        if st.subscription_epoch.load(Ordering::SeqCst) != epoch
            || (choice == AccountChoice::UseCodex && !subscription)
            || (choice == AccountChoice::ClearLegacyClaude && !creds.claude_connected)
        {
            return;
        }
        if subscription {
            // Keep a disconnected route explicit. Never switch to a saved
            // API key just because the user disconnected their subscription.
            creds.selected_envelope = Some("subscription".into());
        }
        creds.chatgpt_mode = (choice == AccountChoice::UseCodex).then(|| "codex_cli".into());
        creds.claude_connected = false;
        applied = true;
    })?;
    Ok(applied.then_some(saved))
}

async fn save_subscription_choice(
    st: &UiAppState,
    choice: AccountChoice,
    epoch: u64,
    expected: Option<Uuid>,
) -> (StatusCode, Json<serde_json::Value>) {
    let saved = store_account_choice(st, choice, epoch, expected);
    let creds = match saved {
        Ok(c) => c,
        Err(e) => return settings_write_error(e),
    };
    let Some(creds) = creds else {
        return account_error(
            StatusCode::CONFLICT,
            "The selected model changed. Choose ChatGPT again to use Codex.",
        );
    };
    let status = status_for_state(st, &creds).await;
    if st.subscription_epoch.load(Ordering::SeqCst) != epoch
        || settings_for_request(&st.secrets_path, Some(status.settings_revision)).is_err()
    {
        return settings_conflict();
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({"ok":true,"status":status})),
    )
}

async fn api_auth_chatgpt(
    State(st): State<UiAppState>,
    Json(req): Json<ChatGptAuthReq>,
) -> impl IntoResponse {
    match req.method.as_str() {
        "disconnect" => {
            let epoch = st.subscription_epoch.fetch_add(1, Ordering::SeqCst) + 1;
            save_subscription_choice(&st, AccountChoice::Disconnect, epoch, req.settings_revision)
                .await
        }
        "codex" => {
            // Reserve before any potentially blocking settings read.
            let epoch = st.subscription_epoch.fetch_add(1, Ordering::SeqCst) + 1;
            let prefs = match checked_settings(&st, req.settings_revision) {
                Ok(c) => c,
                Err(response) => return response,
            };
            if prefs.effective_envelope() != "subscription" {
                return account_error(
                    StatusCode::CONFLICT,
                    "Choose ChatGPT in Models before connecting.",
                );
            }
            if let Err(message) = crate::agent::codex_subscription::check_account().await {
                return account_error(StatusCode::BAD_REQUEST, &message);
            }
            save_subscription_choice(
                &st,
                AccountChoice::UseCodex,
                epoch,
                Some(prefs.settings_revision()),
            )
            .await
        }
        _ => account_error(
            StatusCode::BAD_REQUEST,
            "Sign in to ChatGPT in Codex, then choose Use Codex in Models.",
        ),
    }
}

// The retired redirect never exchanged an authorization code. Keep stale
// browser tabs from reporting a connection or changing the user's model.
async fn api_oauth_callback() -> impl IntoResponse {
    (
        StatusCode::GONE,
        Html(
            "<!doctype html><html><body><h2>Return to Slipstream</h2><p>Sign in to ChatGPT in Codex, then choose Use Codex in Models.</p></body></html>",
        ),
    )
}

async fn api_auth_claude(
    State(st): State<UiAppState>,
    Json(req): Json<ClaudeAuthReq>,
) -> impl IntoResponse {
    // Legacy clients may clear their old preference, but MCP registration
    // belongs to Claude Code and never switches the desktop planner.
    if req.action == "disconnect" {
        let epoch = st.subscription_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let prefs = match checked_settings(&st, None) {
            Ok(c) => c,
            Err(response) => return response,
        };
        if prefs.claude_connected {
            return save_subscription_choice(
                &st,
                AccountChoice::ClearLegacyClaude,
                epoch,
                Some(prefs.settings_revision()),
            )
            .await;
        }
    }
    account_error(
        StatusCode::GONE,
        "Use Copy MCP setup in Models to register the preview server in Claude Code.",
    )
}

async fn api_list_windows(State(st): State<UiAppState>) -> impl IntoResponse {
    // The picker needs live names in window order. Only command resolution
    // needs to ask LaunchServices which process owns the keyboard.
    let names: Vec<String> = st
        .mac_backend
        .background_windows(None)
        .into_iter()
        .map(|w| w.app_name)
        .collect();
    Json(serde_json::json!({ "apps": names }))
}

async fn api_open_privacy_settings(
    State(st): State<UiAppState>,
    Json(req): Json<OpenPrivacyReq>,
) -> impl IntoResponse {
    let _ = MacOsBackend::open_privacy_settings(&req.pane);
    api_credentials_status(State(st)).await
}

fn mission_receipt(
    thread: &RequestThread<'_>,
    req: &ExecuteReq,
    snap: crate::mission::MissionStatusSnapshot,
    admitted_at: std::time::Instant,
    steering: bool,
) -> (StatusCode, Json<serde_json::Value>) {
    // This measures admission only. The worker has its own clock and action log.
    let elapsed_ms = admitted_at.elapsed().as_millis() as u64;
    let (status, summary) = if steering {
        (
            "mission-resumed",
            format!(
                "Resumed the task with your guidance. {}",
                snap.active_milestone
            ),
        )
    } else {
        (
            "mission-started",
            format!("Started autonomous mission — {}", snap.active_milestone),
        )
    };
    // Add guidance only after matching the task, mode and scope. A rejected
    // request must not introduce another task's milestone into this thread.
    let turns = thread.finish(
        steering.then_some(req),
        DialogueTurn {
            history_scope: None,
            role: "assistant".into(),
            text: summary.clone(),
            actions: Vec::new(),
            target: req.target.clone(),
            model_used: Some("Autonomous mission".into()),
            elapsed_ms: Some(elapsed_ms),
            status: Some(status.into()),
        },
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "summary": summary,
            "dsl_plan": [],
            "gear_used": "System-1 + System-2 Mission",
            "model_used": "Autonomous mission",
            "executed_live": false,
            "needs_permission": null,
            "elapsed_ms": elapsed_ms,
            "timing_kind": status,
            "mission": snap,
            "thread": turns,
        })),
    )
}

fn requires_drive_selection_for_prompt(prompt: &str, target: &str, mode: OperatingMode) -> bool {
    let target = slipstream_core::normalize_app_target_argument(target);
    if mode != OperatingMode::Background
        || !matches!(
            target.to_ascii_lowercase().as_str(),
            "current window" | "active window" | "whole screen" | "entire screen" | "full screen"
        )
    {
        return false;
    }
    let prompt_low = crate::agent::shortcut::unquoted(prompt).to_ascii_lowercase();
    let padded = format!(" {} ", prompt_low.trim());
    let has_explicit_phrase = [
        " switch to ",
        " launch ",
        " signed-in browser",
        " save it to my desktop",
        " save to desktop",
    ]
    .iter()
    .any(|phrase| padded.contains(phrase));
    if has_explicit_phrase {
        return true;
    }
    // Any unquoted `open <app/site/profile>` command (excluding in-app items like "open a tab" or
    // "open the email/message/link/file/menu/dialog") requires Move cursor mode instead of Background.
    padded.match_indices(" open ").any(|(idx, _)| {
        let rest = padded[idx + 6..].trim_start();
        let in_app_only = [
            "a tab",
            "new tab",
            "the link",
            "this link",
            "the email",
            "that email",
            "the message",
            "this message",
            "the menu",
            "the dialog",
            "the sidebar",
            "the channel",
            "the #",
        ]
        .iter()
        .any(|p| rest.starts_with(p));
        !rest.is_empty() && !in_app_only
    })
}

fn command_blocker(st: &UiAppState) -> Option<&'static str> {
    const BUSY: &str = "An autonomous mission or live CLI session is actively running; pause or stop it before running a separate live command.";
    if st.mac_backend.has_active_mission_hardware_fence() {
        return Some(BUSY);
    }
    match st.missions.db_has_running_mission_or_cli() {
        Ok(false) => None,
        Ok(true) => Some(BUSY),
        Err(_) => Some("Could not verify that the input controls are available. Try again."),
    }
}

fn admission_unavailable() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"error":"Could not verify the active task. Try again."})),
    )
}

fn stopped_before_execution() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({"error":"Stopped by user before execution began."})),
    )
}

fn resolve_clarified_mission_prompt(
    ctx: &[DialogueTurn],
    mode: OperatingMode,
    req_target_norm: &str,
    cur_receipt: uuid::Uuid,
    current_bound: Option<&slipstream_core::BoundProcessIdentity>,
    prompt: &str,
) -> String {
    if matches!(mode, OperatingMode::Guide | OperatingMode::DryRun) {
        return prompt.to_string();
    }
    let Some(expected_scope) =
        crate::agent::HistoryScope::resolve(cur_receipt, mode, req_target_norm, current_bound)
    else {
        return prompt.to_string();
    };
    let Some(last) = ctx.last() else {
        return prompt.to_string();
    };
    if last.history_scope.as_deref() != Some(expected_scope.as_ref())
        || last.role == "user"
        || !last.actions.is_empty()
        || !last.text.trim_end().ends_with('?')
        || last.model_used.as_deref() == Some("Local window information")
    {
        return prompt.to_string();
    }
    let Some(prev_user) = ctx
        .iter()
        .rev()
        .skip(1)
        .find(|t| t.role == "user" && t.history_scope.as_deref() == Some(expected_scope.as_ref()))
    else {
        return prompt.to_string();
    };
    format!("{} (User clarification: {})", prev_user.text.trim(), prompt.trim())
}

async fn api_execute(
    State(st): State<UiAppState>,
    Json(req): Json<ExecuteReq>,
) -> impl IntoResponse {
    let admitted_at = std::time::Instant::now();
    st.guards.record_user_activity(now_epoch_ms());
    let thread = RequestThread::capture(&st);
    if st.missions.interrupt_pending() {
        return task_error(INTERRUPT_PENDING.into());
    }
    let mode = match req.mode.as_str() {
        "drive" => OperatingMode::Drive,
        "guide" => OperatingMode::Guide,
        "dry-run" => OperatingMode::DryRun,
        _ => OperatingMode::Background,
    };
    let is_preview = mode == OperatingMode::Guide || mode == OperatingMode::DryRun;
    // Capture before task lookup, history and provider startup. A Stop
    // during any of them also invalidates a command with no current task.
    let admission = match (!is_preview)
        .then(|| st.missions.admit_command())
        .transpose()
    {
        Ok(ticket) => ticket,
        Err(e) if e == INTERRUPT_PENDING => return task_error(e),
        Err(_) => return admission_unavailable(),
    };
    let creds = match checked_settings(&st, req.settings_revision) {
        Ok(c) => c,
        Err(response) => return response,
    };
    if let Err(message) = creds.check_subscription_choice() {
        return account_error(StatusCode::BAD_REQUEST, &message);
    }
    let admission = admission.map(|ticket| ticket.with_settings(creds.receipt()));
    let (admission_gen, admission_epoch) = admission.map_or_else(
        || {
            (
                st.orchestrator.current_generation(),
                st.mac_backend.current_cancel_epoch(),
            )
        },
        |ticket| ticket.local_epochs(),
    );
    // If Slipstream's immediately preceding turn in the SAME verified `HistoryScope`
    // (settings receipt + mode/target variant + live `(pid, start_time_ticks)` binding)
    // was a clarifying question (no actions, ends with `?`), combine the prior user goal
    // with this clarification so answering a question preserves the multi-step goal
    // without ever leaking across apps, restarted processes, modes, or settings revisions.
    let effective_mission_prompt: String = {
        let cur_receipt = creds.receipt();
        let req_target_norm = slipstream_core::normalize_app_target_argument(&req.target);
        let needs_live_bound = thread.lock().is_some_and(|hist| {
            let ctx = hist.planner_context();
            ctx.last().is_some_and(|last| {
                last.role != "user"
                    && last.actions.is_empty()
                    && last.text.trim_end().ends_with('?')
                    && matches!(
                        last.history_scope.as_deref(),
                        Some(crate::agent::HistoryScope::App(r, _))
                            | Some(crate::agent::HistoryScope::Current(r, _))
                            if *r == cur_receipt
                    )
            })
        });
        let live_bound = if needs_live_bound {
            crate::agent::resolve_live_bound_for_clarification(
                &st.mac_backend,
                mode,
                &req_target_norm,
            )
            .await
        } else {
            None
        };
        thread
            .lock()
            .map(|hist| {
                resolve_clarified_mission_prompt(
                    &hist.planner_context(),
                    mode,
                    &req_target_norm,
                    cur_receipt,
                    live_bound.as_ref(),
                    &req.prompt,
                )
            })
            .unwrap_or_else(|| req.prompt.clone())
    };
    let is_auto_mission = !is_preview && should_run_autonomous_mission(&effective_mission_prompt);

    // The command bar may only steer the task it showed when the user
    // submitted the reply. Never turn stale guidance into a new command.
    if let Some(ticket) = admission {
        let selected = match st.missions.selection_at(ticket) {
            Ok(s) => s,
            Err(_) => return admission_unavailable(),
        };
        if !thread.current() {
            return stopped_before_execution();
        }
        if selected.is_some() || req.mission_id.is_some() {
            let Some(task) =
                selected.filter(|s| s.matches(req.mission_id.as_deref(), mode, &req.target))
            else {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "The task, mode or target changed. Check the active task and its scope before replying."
                    })),
                );
            };
            return match st.missions.steer_active_mission(task, &req.prompt).await {
                Ok(Some(snap)) => mission_receipt(&thread, &req, snap, admitted_at, true),
                Ok(None) => (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "No active task to steer." })),
                ),
                Err(err) => task_error(err),
            };
        }
    }

    if is_auto_mission
        && requires_drive_selection_for_prompt(&effective_mission_prompt, &req.target, mode)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Background stays in one app. Choose Move cursor and Whole screen to switch apps."
            })),
        );
    }

    if !is_preview
        && !is_auto_mission
        && let Some(err) = command_blocker(&st)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": err})),
        );
    }

    if admission.is_some_and(|ticket| !ticket.prepare_idle(&st.missions)) {
        return stopped_before_execution();
    }

    // A one-shot command only needs the local sidecar if it gets as far as
    // model routing. Keep the mission startup path independent.
    if is_auto_mission && creds.system1_enabled && !creds.system1_mode.eq_ignore_ascii_case("api") {
        st.sidecar.ensure_started_for_creds(Some(&creds)).await;
    }

    if admission.is_some_and(|ticket| !ticket.current(&st.missions)) {
        return stopped_before_execution();
    }

    // Register the prompt and live run together. Clear takes the same locks
    // in this order. Never retain either guard over an await.
    let started_ms = now_epoch_ms();
    let (prior_history, run_id) = {
        let Some(mut history) = thread.lock() else {
            return (
                StatusCode::CONFLICT,
                Json(
                    serde_json::json!({"error": "The conversation changed. Submit the command again."}),
                ),
            );
        };
        let prior = history.planner_context();
        let mut live = st.live_exec.lock().unwrap_or_else(|e| e.into_inner());
        live.run_id = live.run_id.wrapping_add(1);
        history.append(Some(live.run_id), req.user_turn());
        live.thread_epoch = thread.revision;
        live.active = true;
        live.progress_id = req.progress_id;
        live.prompt = req.prompt.clone();
        live.target = req.target.clone();
        live.mode = req.mode.clone();
        live.phase = "Starting".into();
        live.detail = format!("Preparing command on {}", req.target);
        live.started_at_ms = started_ms;
        live.elapsed_ms = 0;
        live.steps.clear();
        live.steps.push(LiveStep {
            phase: "Starting".into(),
            detail: format!("Preparing command on {}", req.target),
            elapsed_ms: 0,
        });
        (prior, live.run_id)
    };
    let thread = RequestThread {
        run_id: Some(run_id),
        ..thread
    };

    let finish_live_exec =
        |live_arc: &Arc<Mutex<LiveExecutionState>>, phase: &str, detail: &str| {
            if let Ok(mut live) = live_arc.lock()
                && live.run_id == run_id
                && thread.current()
            {
                let elapsed = now_epoch_ms().saturating_sub(live.started_at_ms);
                live.active = false;
                live.elapsed_ms = elapsed;
                live.phase = phase.into();
                live.detail = detail.into();
                if live
                    .steps
                    .last()
                    .is_none_or(|s| s.phase != phase || s.detail != detail)
                {
                    live.steps.push(LiveStep {
                        phase: phase.into(),
                        detail: detail.into(),
                        elapsed_ms: elapsed,
                    });
                }
            }
        };

    // A multi-step task keeps the exact scope selected by the user.
    if let Some(ticket) = admission.filter(|_| is_auto_mission) {
        return match st
            .missions
            .start_admitted_mission(
                &effective_mission_prompt,
                &req.target,
                mode,
                None,
                ticket,
                MissionStart::IfIdle,
            )
            .await
        {
            Ok(snap) => {
                let summary = format!("Started autonomous mission — {}", snap.active_milestone);
                finish_live_exec(&st.live_exec, "Mission started", &summary);
                mission_receipt(&thread, &req, snap, admitted_at, false)
            }
            Err(err) => {
                finish_live_exec(&st.live_exec, "Error", &err);
                let snapshot = thread.finish(
                    None,
                    DialogueTurn {
                        history_scope: None,
                        role: "assistant".into(),
                        text: err.clone(),
                        actions: Vec::new(),
                        target: req.target.clone(),
                        model_used: None,
                        elapsed_ms: Some(now_epoch_ms().saturating_sub(started_ms)),
                        status: Some("error".into()),
                    },
                );
                (
                    command_error_status(&err),
                    Json(command_error_body(&err, &snapshot)),
                )
            }
        };
    }

    if !is_preview && let Some(err) = command_blocker(&st) {
        finish_live_exec(&st.live_exec, "Blocked", err);
        let _ = thread.finish(
            None,
            DialogueTurn {
                history_scope: None,
                role: "assistant".into(),
                text: err.into(),
                actions: Vec::new(),
                target: req.target.clone(),
                model_used: None,
                elapsed_ms: Some(now_epoch_ms().saturating_sub(started_ms)),
                status: Some("error".into()),
            },
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": err
            })),
        );
    }

    let live_for_cb = Arc::clone(&st.live_exec);
    let epoch = Arc::clone(&st.thread_epoch);
    let progress_cb: ProgressReporter = Arc::new(move |phase: &str, detail: &str| {
        if let Ok(mut live) = live_for_cb.lock()
            && live.run_id == run_id
            && live.thread_epoch == epoch.load(Ordering::SeqCst)
        {
            let elapsed = now_epoch_ms().saturating_sub(live.started_at_ms);
            live.elapsed_ms = elapsed;
            live.phase = phase.to_string();
            live.detail = detail.to_string();
            if live
                .steps
                .last()
                .is_none_or(|s| s.phase != phase || s.detail != detail)
            {
                live.steps.push(LiveStep {
                    phase: phase.to_string(),
                    detail: detail.to_string(),
                    elapsed_ms: elapsed,
                });
                if live.steps.len() > 24 {
                    live.steps.remove(0);
                }
            }
        }
    });

    match run_live_agent_turn_with_context(
        Arc::clone(&st.mac_backend),
        &st.orchestrator,
        &creds,
        Some(&st.sidecar),
        &req.prompt,
        &req.target,
        mode,
        admission_gen,
        admission_epoch,
        &prior_history,
        Some(progress_cb),
        admitted_at,
        admission.map(|ticket| (&st.missions, ticket)),
    )
    .await
    {
        Ok(turn) => {
            // Seamless single-turn -> autonomous mission escalation: if a live Drive turn only
            // completed an opening step (such as switching to a browser/app) or explicitly
            // requested `# continue:` for a larger goal, hand off cleanly to `MissionManager`
            // instead of declaring "Done" and dropping the rest of the user's request.
            if mode == OperatingMode::Drive
                && turn.needs_mission_continuation
                && turn.needs_permission.is_none()
                && turn.plan_status.is_none()
                && !turn.has_teardown_warning
                && thread.current()
                && let Some(ticket) = admission
                && ticket.current(&st.missions)
            {
                if creds.system1_enabled && !creds.system1_mode.eq_ignore_ascii_case("api") {
                    st.sidecar.ensure_started_for_creds(Some(&creds)).await;
                }
                if !thread.current() || !ticket.current(&st.missions) {
                    finish_live_exec(
                        &st.live_exec,
                        "Stopped",
                        "Stopped by user before continuing task.",
                    );
                    return stopped_before_execution();
                }
                // Always preserve the trusted user prompt verbatim as `snap.goal` — never
                // concatenate model-generated `turn.summary` into the authorization boundary.
                match st
                    .missions
                    .start_admitted_mission(
                        &effective_mission_prompt,
                        &req.target,
                        mode,
                        None,
                        ticket,
                        MissionStart::IfIdle,
                    )
                    .await
                {
                    Ok(snap) => {
                        let summary =
                            format!("Continuing in autonomous task — {}", snap.active_milestone);
                        finish_live_exec(&st.live_exec, "Mission started", &summary);
                        let elapsed_ms = admitted_at.elapsed().as_millis() as u64;
                        let turns = thread.finish(
                            None,
                            DialogueTurn {
                                history_scope: None,
                                role: "assistant".into(),
                                text: summary.clone(),
                                actions: turn.dsl_plan.clone(),
                                target: req.target.clone(),
                                model_used: Some("Autonomous mission".into()),
                                elapsed_ms: Some(elapsed_ms),
                                status: Some("mission-started".into()),
                            },
                        );
                        return (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "summary": summary,
                                "dsl_plan": turn.dsl_plan,
                                "gear_used": "System-1 + System-2 Mission",
                                "model_used": "Autonomous mission",
                                "executed_live": turn.executed_live,
                                "needs_permission": null,
                                "elapsed_ms": elapsed_ms,
                                "timing_kind": "mission-started",
                                "mission": snap,
                                "thread": turns,
                            })),
                        );
                    }
                    Err(err) => {
                        finish_live_exec(&st.live_exec, "Error", &err);
                        let snapshot = thread.finish(
                            None,
                            DialogueTurn {
                                history_scope: None,
                                role: "assistant".into(),
                                text: err.clone(),
                                actions: turn.dsl_plan,
                                target: req.target.clone(),
                                model_used: Some(turn.model_used),
                                elapsed_ms: Some(now_epoch_ms().saturating_sub(started_ms)),
                                status: Some("error".into()),
                            },
                        );
                        return (
                            command_error_status(&err),
                            Json(command_error_body(&err, &snapshot)),
                        );
                    }
                }
            }
            let (reply, phase) = history_reply(&turn, &req.target);
            finish_live_exec(&st.live_exec, phase, &turn.summary);
            let turns_snapshot = thread.finish(None, reply);
            let mut val = serde_json::to_value(turn).unwrap();
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "thread".into(),
                    serde_json::to_value(turns_snapshot).unwrap(),
                );
            }
            (StatusCode::OK, Json(val))
        }
        Err(err) => {
            let guard_paused = err.starts_with("GUARD_PAUSE:");
            let clean_err = err
                .strip_prefix("GUARD_PAUSE:")
                .map(str::trim)
                .unwrap_or(&err)
                .to_string();
            let status_label = if guard_paused {
                "guard-paused"
            } else if clean_err.to_ascii_lowercase().contains("stopped by user") {
                "stopped"
            } else {
                "error"
            };
            finish_live_exec(
                &st.live_exec,
                if guard_paused { "Guard paused" } else { "Stopped" },
                &clean_err,
            );
            let turns_snapshot = thread.finish(
                None,
                DialogueTurn {
                    history_scope: None,
                    role: "assistant".into(),
                    text: clean_err.clone(),
                    actions: Vec::new(),
                    target: req.target.clone(),
                    model_used: None,
                    elapsed_ms: Some(now_epoch_ms().saturating_sub(started_ms)),
                    status: Some(status_label.into()),
                },
            );
            let mut body = command_error_body(&clean_err, &turns_snapshot);
            if guard_paused && let Some(obj) = body.as_object_mut() {
                obj.insert("guard_paused".into(), serde_json::json!(true));
                obj.insert(
                    "guards".into(),
                    serde_json::to_value(st.guards.snapshot(now_epoch_ms())).unwrap(),
                );
            }
            (
                if guard_paused {
                    StatusCode::CONFLICT
                } else {
                    command_error_status(&clean_err)
                },
                Json(body),
            )
        }
    }
}

pub(crate) fn history_reply(
    turn: &crate::agent::AgentTurnResponse,
    target: &str,
) -> (DialogueTurn, &'static str) {
    let (status, phase) = reply_labels(
        turn.needs_permission.is_some(),
        turn.plan_status,
        turn.executed_live,
    );
    let reply = DialogueTurn {
        history_scope: turn.history_scope.clone(),
        role: "assistant".into(),
        text: turn.summary.clone(),
        actions: if turn.plan_status == Some(PlanStatus::Unverified) {
            Vec::new()
        } else {
            turn.dsl_plan.clone()
        },
        target: target.into(),
        model_used: Some(turn.model_used.clone()),
        elapsed_ms: Some(turn.elapsed_ms),
        status: Some(status.into()),
    };
    (reply, phase)
}

// Keep a refusal a failed request. The UI can offer the relevant settings
// without treating arbitrary text mentioning permissions as a denial.
fn command_error_body(error: &str, thread: &[DialogueTurn]) -> serde_json::Value {
    let mut body = serde_json::json!({ "error": error, "thread": thread });
    if error == SETTINGS_CHANGED {
        body["settings_changed"] = true.into();
    }
    if error == slipstream_core::PlatformError::ScreenCaptureDenied.to_string() {
        body["needs_permission"] = "screen".into();
    }
    body
}

fn reply_labels(
    permission: bool,
    plan: Option<PlanStatus>,
    executed: bool,
) -> (&'static str, &'static str) {
    match (permission, plan) {
        // Drive may have already changed focus before the screen-access hint.
        (true, None) if executed => ("permission-after-action", "Permission required"),
        (true, _) => ("permission", "Permission required"),
        (_, Some(PlanStatus::Stopped)) => ("stopped", "Stopped"),
        (_, Some(PlanStatus::Confirmation)) => ("confirmation", "Confirmation required"),
        (_, Some(PlanStatus::Preview)) => ("preview", "Preview"),
        (_, Some(PlanStatus::Unverified)) => ("unverified", "Paste unverified"),
        (_, None) => ("done", "Done"),
    }
}

impl ExecuteReq {
    fn user_turn(&self) -> DialogueTurn {
        DialogueTurn {
            history_scope: None,
            role: "user".into(),
            text: self.prompt.clone(),
            actions: Vec::new(),
            target: self.target.clone(),
            model_used: None,
            elapsed_ms: None,
            status: None,
        }
    }
}

#[derive(Default)]
struct DialogueThread {
    // A prompt is visible immediately, but is only shared with the next
    // planner once its own reply has arrived in the same conversation.
    turns: Vec<(Option<u64>, DialogueTurn)>,
}

impl DialogueThread {
    fn push(&mut self, turn: DialogueTurn) {
        self.append(None, turn);
    }

    fn append(&mut self, pending: Option<u64>, turn: DialogueTurn) {
        self.turns.push((pending, turn));
        if self.turns.len() > 40 {
            self.turns.drain(..self.turns.len() - 40);
        }
    }

    fn snapshot(&self) -> Vec<DialogueTurn> {
        self.turns.iter().map(|(_, turn)| turn.clone()).collect()
    }

    fn planner_context(&self) -> Vec<DialogueTurn> {
        self.turns
            .iter()
            .rev()
            .take(8)
            .filter(|(pending, turn)| pending.is_none() && turn.history_scope.is_some())
            .map(|(_, turn)| turn.clone())
            .rev()
            .collect()
    }
}

// The provider can finish long after Stop returned and the user cleared
// the conversation. Never append to or send back the next conversation.
struct RequestThread<'a> {
    st: &'a UiAppState,
    revision: u64,
    run_id: Option<u64>,
}

impl<'a> RequestThread<'a> {
    fn capture(st: &'a UiAppState) -> Self {
        let revision = st.thread_epoch.load(Ordering::SeqCst);
        Self {
            st,
            revision,
            run_id: None,
        }
    }

    fn current(&self) -> bool {
        self.st.thread_epoch.load(Ordering::SeqCst) == self.revision
    }

    fn lock(&self) -> Option<std::sync::MutexGuard<'_, DialogueThread>> {
        let guard = self
            .st
            .dialogue_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.current().then_some(guard)
    }

    fn finish(&self, guidance: Option<&ExecuteReq>, mut reply: DialogueTurn) -> Vec<DialogueTurn> {
        let Some(mut thread) = self.lock() else {
            return Vec::new();
        };
        if let Some(req) = guidance {
            thread.push(req.user_turn());
        }
        // Bind both halves atomically after the authoritative target was
        // resolved. A stale or evicted prompt cannot seed a later planner.
        if let Some(id) = self.run_id
            && let Some((pending, prompt)) = thread.turns.iter_mut().find(|(p, _)| *p == Some(id))
        {
            prompt.history_scope.clone_from(&reply.history_scope);
            *pending = None;
        } else {
            reply.history_scope = None;
        }
        thread.push(reply);
        thread.snapshot()
    }
}

async fn api_execution_status(State(st): State<UiAppState>) -> impl IntoResponse {
    let mut snap = st.live_exec.lock().map(|g| g.clone()).unwrap_or_default();
    if snap.thread_epoch != st.thread_epoch.load(Ordering::SeqCst) {
        snap = LiveExecutionState {
            run_id: snap.run_id,
            ..Default::default()
        };
    } else if snap.active {
        snap.elapsed_ms = now_epoch_ms().saturating_sub(snap.started_at_ms);
    }
    Json(snap)
}

async fn api_thread_get(State(st): State<UiAppState>) -> impl IntoResponse {
    let turns = st
        .dialogue_thread
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot();
    Json(serde_json::json!({ "turns": turns }))
}

async fn api_thread_clear(State(st): State<UiAppState>) -> impl IntoResponse {
    let mut thread = st.dialogue_thread.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = st.live_exec.lock().unwrap_or_else(|e| e.into_inner());
    st.thread_epoch.fetch_add(1, Ordering::SeqCst);
    thread.turns.clear();
    *live = LiveExecutionState {
        run_id: live.run_id.wrapping_add(1),
        ..Default::default()
    };
    Json(serde_json::json!({ "ok": true, "turns": [] }))
}

// Take the interruption ticket before reading model settings. An Escape
// or Pause while another client is saving must still invalidate the request.
fn control_selection(
    missions: &MissionManager,
    read_settings: impl FnOnce() -> Result<StoredCredentials, CommandFailure>,
) -> Result<Option<MissionSelection>, CommandFailure> {
    let selected = missions.selection_for_control().map_err(task_error)?;
    let prefs = read_settings()?;
    Ok(selected.map(|task| task.with_settings(prefs.receipt())))
}

async fn api_missions_steer(
    State(st): State<UiAppState>,
    Json(req): Json<SteerMissionReq>,
) -> impl IntoResponse {
    st.guards.record_user_activity(now_epoch_ms());
    let outcome = match control_selection(&st.missions, || {
        checked_settings(&st, req.settings_revision)
    }) {
        Ok(Some(task)) if task.has_id(req.mission_id.as_deref()) => {
            st.missions.steer_active_mission(task, &req.message).await
        }
        Ok(Some(_)) => Err("The selected task changed. Check the task before replying.".into()),
        Ok(None) => Ok(None),
        Err(response) => return response,
    };
    match outcome {
        Ok(Some(m)) => (StatusCode::OK, Json(serde_json::json!({ "mission": m }))),
        Ok(None) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "No active or paused task to steer." })),
        ),
        Err(e) => task_error(e),
    }
}

async fn api_missions_status(State(st): State<UiAppState>) -> impl IntoResponse {
    match st.missions.current_status() {
        Ok(mission) => (
            StatusCode::OK,
            Json(serde_json::json!({ "mission": mission })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        ),
    }
}

#[derive(Deserialize)]
struct MissionScreenshotQuery {
    id: String,
}

async fn api_mission_screenshot(
    State(st): State<UiAppState>,
    axum::extract::Query(q): axum::extract::Query<MissionScreenshotQuery>,
) -> impl IntoResponse {
    let mission_id = q.id.trim().to_string();
    let missions = st.missions.clone();
    let read_res =
        tokio::task::spawn_blocking(move || missions.read_verified_screenshot(&mission_id)).await;
    let (bytes, content_type) = match read_res {
        Ok(Ok(Some(v))) => v,
        Ok(Ok(None)) => return StatusCode::NOT_FOUND.into_response(),
        Ok(Err(_)) | Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn api_missions_start(
    State(st): State<UiAppState>,
    Json(req): Json<StartMissionReq>,
) -> impl IntoResponse {
    let mode = match req.mode.as_str() {
        "drive" => OperatingMode::Drive,
        "guide" | "dry-run" => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "Switch mode from Preview to In background or Move cursor to run a live autonomous mission."
                })),
            );
        }
        _ => OperatingMode::Background,
    };
    let ticket = match st.missions.admit_command() {
        Ok(ticket) => ticket,
        Err(e) if e == INTERRUPT_PENDING => return task_error(e),
        Err(_) => return admission_unavailable(),
    };
    if !ticket.prepare_idle(&st.missions) {
        return stopped_before_execution();
    }
    let creds = match checked_settings(&st, req.settings_revision) {
        Ok(c) => c,
        Err(response) => return response,
    };
    if let Err(message) = creds.check_subscription_choice() {
        return account_error(StatusCode::BAD_REQUEST, &message);
    }
    let ticket = ticket.with_settings(creds.receipt());
    st.guards.sync_from_creds(&creds);
    st.guards.record_user_activity(now_epoch_ms());
    if creds.system1_enabled && !creds.system1_mode.eq_ignore_ascii_case("api") {
        st.sidecar.ensure_started_for_creds(Some(&creds)).await;
    }
    if !ticket.current(&st.missions) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Stopped by user before mission start." })),
        );
    }
    match st
        .missions
        .start_admitted_mission(
            &req.prompt,
            &req.target,
            mode,
            req.duration_mins,
            ticket,
            MissionStart::Replace,
        )
        .await
    {
        Ok(snap) => (StatusCode::OK, Json(serde_json::json!({ "mission": snap }))),
        Err(e) => task_error(e),
    }
}

fn interrupt_command(st: &UiAppState, is_pause: bool) -> InterruptGuard<'_> {
    let guard = st.missions.block_admission();
    // A stopped request can finish as soon as it sees the local signal.
    // Retire its reply first. Pause preserves the resumable conversation.
    if !is_pause {
        st.thread_epoch.fetch_add(1, Ordering::SeqCst);
    }
    st.mac_backend.interrupt_pending_input(is_pause);
    st.missions.db.signal_cross_manager_cancel_fast(is_pause);

    // Also cancel requests that arrived during peer file I/O. Keep the
    // ownership and release paths intact, including later cleanup warnings.
    if !is_pause {
        st.mac_backend.invalidate_single_turn_tokens();
    }
    st.mac_backend.signal_cancel_epoch_fast(is_pause);
    if !is_pause {
        st.orchestrator.bump_generation_fast();
        st.thread_epoch.fetch_add(1, Ordering::SeqCst);
    }
    guard
}

async fn api_missions_control(
    State(st): State<UiAppState>,
    Json(req): Json<ControlMissionReq>,
) -> impl IntoResponse {
    match req.action.as_str() {
        "pause" => {
            let _interrupt = interrupt_command(&st, true);
            match st.missions.pause_active().await {
                Ok(m) => (StatusCode::OK, Json(serde_json::json!({ "mission": m }))),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e })),
                ),
            }
        }
        "resume" => {
            st.guards.record_user_activity(now_epoch_ms());
            let outcome = match control_selection(&st.missions, || {
                checked_settings(&st, req.settings_revision)
            }) {
                Ok(Some(task)) if task.has_id(req.mission_id.as_deref()) => {
                    st.missions.resume_selected(task).await
                }
                Ok(_) => Err("The selected task changed. Check the task before resuming.".into()),
                Err(response) => return response,
            };
            match outcome {
                Ok(Some(m)) => (StatusCode::OK, Json(serde_json::json!({ "mission": m }))),
                Ok(None) => (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": "The selected task no longer exists." })),
                ),
                Err(e) if e == SETTINGS_CHANGED => settings_conflict(),
                Err(e) => (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": e })),
                ),
            }
        }
        "stop" => {
            let _interrupt = interrupt_command(&st, false);
            let (next_gen, mut release) = st.orchestrator.trigger_barge_in_with_report().await;
            let initial_stop_summary = format!("Stopped by user. {}", release.message);
            match st
                .missions
                .stop_active_with_summary(&initial_stop_summary)
                .await
            {
                Ok((m, mut merged_summary)) => {
                    sanitize_stop_release_summary(&mut merged_summary, &mut release);
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "stopped": true,
                            "generation": next_gen,
                            "mission": m,
                            "release": release,
                            "message": merged_summary
                        })),
                    )
                }
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "stopped": false,
                        "generation": next_gen,
                        "release": release,
                        "error": e,
                        "message": format!("{} Failed to persist stopped mission checkpoint.", release.message)
                    })),
                ),
            }
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Unsupported mission control action" })),
        ),
    }
}

async fn api_barge_in(State(st): State<UiAppState>) -> impl IntoResponse {
    let _interrupt = interrupt_command(&st, false);
    let (next_gen, mut release) = st.orchestrator.trigger_barge_in_with_report().await;
    let initial_msg = format!("Stopped active task. {}", release.message);
    match st.missions.stop_active_with_summary(&initial_msg).await {
        Ok((m, mut merged_msg)) => {
            sanitize_stop_release_summary(&mut merged_msg, &mut release);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "stopped": true,
                    "generation": next_gen,
                    "mission": m,
                    "release": release,
                    "message": merged_msg
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "stopped": false,
                "generation": next_gen,
                "release": release,
                "error": e,
                "message": format!("{} Failed to persist stopped mission checkpoint.", release.message)
            })),
        ),
    }
}

pub(crate) fn sanitize_stop_release_summary(
    summary: &mut String,
    release: &mut slipstream_core::ReleasedReport,
) {
    if crate::mission::release_warning_present(summary)
        || crate::mission::release_warning_present(&release.message)
    {
        for affirmative in [
            "All held keys, modifiers, and mouse buttons were released. — ",
            "All held keys, modifiers, and mouse buttons were released. ",
            "All held keys, modifiers, and mouse buttons were released.",
        ] {
            if summary.contains(affirmative) {
                *summary = summary.replace(affirmative, "");
            }
            if release.message.contains(affirmative) {
                release.message = release.message.replace(affirmative, "");
            }
        }
        *summary = summary.trim().to_string();
        if !crate::mission::release_warning_present(&release.message) {
            release.message = summary.clone();
        }
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use crate::credentials::load_credentials;
    mod routing;
    use crate::mission::{MissionDatabase, MissionStatus};
    use std::time::Duration;

    #[test]
    fn decision_match_rejected_save_keeps_the_key_address_and_revision_together() {
        use serde_json::json;
        let dir = std::env::temp_dir().join(format!("slipstream-decision-{}", Uuid::new_v4()));
        let path = dir.join("fixture.json");
        let save = |data| store_decision_settings(&path, serde_json::from_value(data).unwrap());
        let (initial, _) = save(json!({
            "base_url": "https://service.invalid/Team/v1", "model":"one",
            "mode":"api", "api_key":"fixture-a"
        }))
        .unwrap();
        let unchanged = std::fs::read(&path).unwrap();
        // A preset sends the endpoint and model without any key field.
        assert_eq!(
            save(json!({"base_url":"https://other.invalid/v1", "model":"two"}))
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(std::fs::read(&path).unwrap(), unchanged);
        for base in [
            "https://other.invalid/Team/v1",
            "https://service.invalid:8443/Team/v1",
            "https://service.invalid/team/v1",
            "http://service.invalid/Team/v1",
            "",
        ] {
            let (status, Json(body)) = save(json!({
                "settings_revision":initial.receipt(), "base_url":base, "model":"two",
                "enabled":false, "api_key":" "
            }))
            .unwrap_err();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(body["error"].as_str().unwrap().contains("Replace key"));
            assert!(
                body["error"]
                    .as_str()
                    .unwrap()
                    .contains("choose your main model again")
            );
            assert_eq!(std::fs::read(&path).unwrap(), unchanged);
        }
        let (equivalent, _) = save(json!({
            "settings_revision":initial.receipt(), "model":"two",
            "base_url":"https://SERVICE.invalid:443/Team/v1/"
        }))
        .unwrap();
        assert_eq!(equivalent.system1_api_key.as_deref(), Some("fixture-a"));
        assert_ne!(equivalent.receipt(), initial.receipt());
        assert_eq!(
            save(json!({
                "settings_revision":initial.receipt(), "base_url":"https://other.invalid/v1"
            }))
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
        let (replaced, _) = save(json!({
            "base_url":"https://other.invalid/v1", "api_key":"fixture-b"
        }))
        .unwrap();
        assert_eq!(replaced.system1_api_key.as_deref(), Some("fixture-b"));
        assert_eq!(replaced.system1_base_url, "https://other.invalid/v1");
        let (cleared, _) = save(json!({
            "base_url":"http://localhost:8000/v1", "clear_key":true
        }))
        .unwrap();
        assert!(cleared.system1_api_key.is_none());
        assert_eq!(cleared.system1_base_url, "http://localhost:8000/v1");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn fixture() -> UiAppState {
        fixture_with_db(MissionDatabase::open_in_memory().unwrap())
    }

    fn fixture_with_db(db: MissionDatabase) -> UiAppState {
        let path = std::env::temp_dir().join(format!("slipstream-{}.json", Uuid::new_v4()));
        fixture_at(db, path)
    }

    fn fixture_at(db: MissionDatabase, secrets_path: PathBuf) -> UiAppState {
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_synthetic_windows_for_test(Some(Vec::new()));
        let orchestrator = Arc::new(Orchestrator::new(
            mac.clone(),
            SkydiveCompatProfile::default(),
        ));
        let sidecar = SystemOneSidecar::new();
        let prefs = crate::credentials::StoredCredentials {
            selected_envelope: Some("local".into()),
            local_server_url: "http://127.0.0.1:1/v1".into(),
            local_model: Some("fixture".into()),
            system1_enabled: false,
            ..Default::default()
        };
        std::fs::write(&secrets_path, serde_json::to_vec(&prefs).unwrap()).unwrap();
        let missions = MissionManager::with_db(
            db,
            mac.clone(),
            orchestrator.clone(),
            sidecar.clone(),
            secrets_path.clone(),
        );
        let guards = Arc::clone(&missions.guards);
        UiAppState {
            mac_backend: mac,
            orchestrator,
            sidecar,
            missions,
            guards,
            secrets_path,
            subscription_epoch: Default::default(),
            thread_epoch: Default::default(),
            dialogue_thread: Default::default(),
            live_exec: Default::default(),
        }
    }

    #[tokio::test]
    async fn stale_settings_reject_commands_before_prompt_admission() {
        let st = fixture();
        let request: ExecuteReq = serde_json::from_value(serde_json::json!({
            "prompt": "preview a local test", "mode": "guide",
            "settings_revision": Uuid::new_v4()
        }))
        .unwrap();
        let out = api_execute(State(st.clone()), Json(request))
            .await
            .into_response();
        assert_eq!(out.status(), StatusCode::CONFLICT);
        assert_eq!(st.live_exec.lock().unwrap().run_id, 0);
        std::fs::remove_file(&st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn subscription_selection_never_redirects_or_reactivates_a_stale_account() {
        let st = fixture();
        let read = || load_credentials(&st.secrets_path);
        let api = |method: &str| {
            api_auth_chatgpt(
                State(st.clone()),
                Json(ChatGptAuthReq {
                    settings_revision: None,
                    method: method.into(),
                }),
            )
        };
        // No account process can be started by a disabled transport, a callback,
        // an external MCP setup, or an explicit local model choice.
        for method in ["oauth", "unknown"] {
            assert!(!api(method).await.into_response().status().is_success());
        }
        assert_eq!(
            api_oauth_callback().await.into_response().status(),
            StatusCode::GONE
        );
        let connect = api_auth_claude(
            State(st.clone()),
            Json(ClaudeAuthReq {
                action: "connect".into(),
            }),
        )
        .await;
        assert_eq!(connect.into_response().status(), StatusCode::GONE);
        assert_eq!(read().effective_envelope(), "local");
        assert!(
            store_account_choice(&st, AccountChoice::UseCodex, 0, None)
                .unwrap()
                .is_none()
        );
        mutate_credentials_preserving_keys(&st.secrets_path, None, |s| {
            s.selected_envelope = Some("subscription".into());
            s.claude_connected = true;
            s.chatgpt_mode = Some("oauth".into());
        })
        .unwrap();
        assert!(read().check_subscription_choice().is_err());
        let selected = store_account_choice(&st, AccountChoice::UseCodex, 0, None)
            .unwrap()
            .unwrap();
        assert!(selected.codex_selected() && !selected.claude_connected);
        assert!(
            store_account_choice(&st, AccountChoice::ClearLegacyClaude, 0, None)
                .unwrap()
                .is_none()
        );
        st.subscription_epoch.store(1, Ordering::SeqCst);
        let off = store_account_choice(&st, AccountChoice::Disconnect, 1, None)
            .unwrap()
            .unwrap();
        assert_eq!(off.effective_envelope(), "subscription");
        assert!(off.check_subscription_choice().is_err());
        assert!(
            store_account_choice(&st, AccountChoice::UseCodex, 0, None)
                .unwrap()
                .is_none()
        );
        assert!(!read().codex_selected());
        let _ = std::fs::remove_file(&st.secrets_path);
    }

    // No mission can acquire the gate, start a worker or use the desktop,
    // even if a regression lets a forbidden request through admission.
    async fn refused(st: &UiAppState, req: serde_json::Value) -> String {
        let _gate = st.mac_backend.lock_live_single_turn_gate().await;
        let request = Json(serde_json::from_value::<ExecuteReq>(req).unwrap());
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            api_execute(State(st.clone()), request),
        )
        .await
        .expect("request reached the mission gate instead of being rejected")
        .into_response();
        assert!(response.status().is_client_error());
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!value.to_string().contains("ForeignMilestone"));
        assert!(st.dialogue_thread.lock().unwrap().turns.is_empty());
        value["error"].as_str().unwrap().to_owned()
    }

    #[test]
    fn recording_denial_in_a_failed_turn_has_a_specific_settings_hint() {
        use slipstream_core::PlatformError;
        let denied = PlatformError::ScreenCaptureDenied.to_string();
        let result = command_error_body(&denied, &[]);
        assert_eq!(result["needs_permission"], "screen");
        assert_eq!(result["error"], denied);
        assert!(result.get("executed_live").is_none());
        for other in [
            format!("Other error: {denied}"),
            PlatformError::WindowCaptureUnavailable.to_string(),
            PlatformError::SecureInputActive.to_string(),
        ] {
            assert!(
                command_error_body(&other, &[])
                    .get("needs_permission")
                    .is_none()
            );
        }
    }

    #[test]
    fn plans_use_the_same_status_in_replies_and_history() {
        for (status, label, phase) in [
            (PlanStatus::Stopped, "stopped", "Stopped"),
            (
                PlanStatus::Confirmation,
                "confirmation",
                "Confirmation required",
            ),
            (PlanStatus::Preview, "preview", "Preview"),
            (PlanStatus::Unverified, "unverified", "Paste unverified"),
        ] {
            assert_eq!(serde_json::to_value(status).unwrap(), label);
            assert_eq!(reply_labels(false, Some(status), false), (label, phase));
        }
        assert_eq!(reply_labels(false, None, true), ("done", "Done"));
        assert_eq!(reply_labels(false, None, false), ("done", "Done"));
        assert_eq!(
            reply_labels(true, None, false),
            ("permission", "Permission required")
        );
        assert_eq!(
            reply_labels(true, None, true),
            ("permission-after-action", "Permission required")
        );
    }

    #[test]
    fn discarded_or_evicted_prompts_cannot_seed_followups() {
        let st = fixture();
        let req = ExecuteReq {
            settings_revision: None,
            progress_id: None,
            prompt: "Discarded prompt".into(),
            mission_id: None,
            mode: "drive".into(),
            target: "Whole screen".into(),
        };
        let mut reply = req.user_turn();
        reply.role = "assistant".into();
        reply.text = "Discarded reply".into();
        reply.history_scope = Some(Arc::new(crate::agent::HistoryScope::Desktop(Uuid::nil())));
        let request = RequestThread {
            run_id: Some(7),
            ..RequestThread::capture(&st)
        };
        request.lock().unwrap().append(Some(7), req.user_turn());
        st.thread_epoch.fetch_add(1, Ordering::SeqCst);
        assert!(request.finish(None, reply.clone()).is_empty());
        let next = RequestThread {
            run_id: Some(8),
            ..RequestThread::capture(&st)
        };
        {
            let mut history = next.lock().unwrap();
            assert!(history.planner_context().is_empty());
            history.append(Some(8), req.user_turn());
            for _ in 0..40 {
                history.push(req.user_turn());
            }
        }
        next.finish(None, reply);
        assert!(next.lock().unwrap().planner_context().is_empty());
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn target_picker_only_returns_current_app_names_in_window_order() {
        let st = fixture();
        for names in [vec!["Reader", "Editor", "Reader"], vec![], vec!["Calendar"]] {
            let windows = names
                .iter()
                .enumerate()
                .map(|(index, app)| slipstream_core::WindowSummary {
                    window_id: index as u64 + 1,
                    owner_pid: index as u32 + 100,
                    start_time_ticks: 7,
                    app_name: (*app).into(),
                    title: "Private document".into(),
                    rect: slipstream_core::RectPx {
                        x: 20,
                        y: 40,
                        width: 400,
                        height: 300,
                    },
                    is_focused: index == 1,
                })
                .collect();
            st.mac_backend.set_synthetic_windows_for_test(Some(windows));
            let reply = api_list_windows(State(st.clone())).await.into_response();
            let bytes = axum::body::to_bytes(reply.into_body(), 1024).await.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value, serde_json::json!({"apps": names}));
        }
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn current_window_followups_send_only_the_verified_app_exchange() {
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = requests.clone();
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(serde_json::json!({"data":[{"id":"fixture"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(move |Json(body): Json<serde_json::Value>| {
                    let captured = captured.clone();
                    async move {
                        let mut requests = captured.lock().unwrap();
                        let answer = format!("# summary: AnswerToken{}.", requests.len());
                        requests.push(body.to_string());
                        Json(serde_json::json!({
                            "model":"fixture", "choices":[{"message":{"content":answer}}]
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for mode in ["background", "drive"] {
            let st = fixture();
            assert!(!st.mac_backend.is_live_injection());
            let mut prefs = load_credentials(&st.secrets_path);
            prefs.local_server_url = url.clone();
            std::fs::write(&st.secrets_path, serde_json::to_vec(&prefs).unwrap()).unwrap();
            requests.lock().unwrap().clear();
            for (index, (app, pid, ticks, prompt)) in [
                ("Reader", 211, 123, "What does FirstTopic mean?"),
                ("Reader", 211, 123, "Why is SecondTopic different?"),
                ("Mail", 212, 124, "What about ThirdTopic?"),
                ("Reader", 211, 125, "What about FourthTopic?"),
                ("Reader", 211, 125, "What about FifthTopic?"),
                ("Reader", 211, 125, "What about SixthTopic?"),
            ]
            .into_iter()
            .enumerate()
            {
                // Same target and model name, different selection. Both
                // destinations use the isolated loopback fixture.
                if index == 4 {
                    prefs.selected_envelope = Some("remote".into());
                    prefs.remote_server_url = url.clone();
                    prefs.remote_model = Some("fixture".into());
                    std::fs::write(&st.secrets_path, serde_json::to_vec(&prefs).unwrap()).unwrap();
                }
                st.mac_backend.set_synthetic_windows_for_test(Some(vec![
                    slipstream_core::WindowSummary {
                        window_id: 1,
                        owner_pid: pid,
                        start_time_ticks: ticks,
                        app_name: app.into(),
                        title: "Example".into(),
                        rect: slipstream_core::RectPx {
                            x: 0,
                            y: 0,
                            width: 600,
                            height: 400,
                        },
                        is_focused: true,
                    },
                ]));
                let req = ExecuteReq {
                    settings_revision: None,
                    progress_id: None,
                    prompt: prompt.into(),
                    mode: mode.into(),
                    target: "Current window".into(),
                    mission_id: None,
                };
                let response = api_execute(State(st.clone()), Json(req))
                    .await
                    .into_response();
                assert_eq!(response.status(), StatusCode::OK, "{mode} {app}");
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert!(value.get("history_scope").is_none());
                assert!(value["thread"].as_array().unwrap().iter().all(|item| {
                    item["target"] == "Current window" && item.get("history_scope").is_none()
                }));
                assert_eq!(value["thread"].as_array().unwrap().len(), (index + 1) * 2);
            }
            let sent = requests.lock().unwrap();
            assert_eq!(sent.len(), 6);
            assert!(sent[1].contains("FirstTopic") && sent[1].contains("AnswerToken0"));
            for body in &sent[2..5] {
                assert!(!body.contains("FirstTopic") && !body.contains("SecondTopic"));
                assert!(!body.contains("AnswerToken"));
            }
            assert!(!sent[3].contains("ThirdTopic"));
            for body in &sent[4..] {
                assert!(!body.contains("FourthTopic") && !body.contains("AnswerToken3"));
            }
            assert!(sent[5].contains("FifthTopic") && sent[5].contains("AnswerToken4"));
            std::fs::remove_file(&st.secrets_path).unwrap();
        }
        server.abort();
    }

    #[tokio::test]
    async fn literal_text_submission_stays_a_single_command_in_the_selected_app() {
        // Each comparison needs its own unchanged simulated desktop. Reusing
        // it must trigger the guard against repeating an ineffective action.
        for (target, mode) in [
            ("TextEdit", "background"),
            ("Current window", "drive"),
            ("TextEdit", "dry-run"),
            ("TextEdit", "guide"),
        ] {
            let st = fixture();
            assert!(!st.mac_backend.is_live_injection());
            st.mac_backend.set_synthetic_windows_for_test(Some(
                ["TextEdit", "Notes", "Safari"]
                    .into_iter()
                    .enumerate()
                    .map(|(index, name)| slipstream_core::WindowSummary {
                        window_id: index as u64 + 7,
                        owner_pid: index as u32 + 12345,
                        start_time_ticks: 77,
                        app_name: name.into(),
                        title: "Fixture".into(),
                        rect: slipstream_core::RectPx {
                            x: 30,
                            y: 30,
                            width: 400,
                            height: 160,
                        },
                        is_focused: index == 0,
                    })
                    .collect(),
            ));
            // No real desktop, external model, saved credentials, or mission worker.
            let payload = "Open Notes and copy all the text for the next hour";
            let prompt = format!("Type \"{payload}\"");
            assert!(!should_run_autonomous_mission(&prompt));
            let req = serde_json::json!({"target":target, "mode":mode, "prompt":prompt});
            let response = api_execute(
                State(st.clone()),
                Json(serde_json::from_value(req).unwrap()),
            )
            .await
            .into_response();
            let status = response.status();
            let data = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let receipt: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(status, StatusCode::OK, "{mode} {receipt}");
            assert_eq!(receipt["model_used"], "Local accelerator", "{mode}");
            if matches!(mode, "dry-run" | "guide") {
                assert_eq!(receipt["executed_live"], false);
                assert_eq!(receipt["plan_status"], "preview");
                assert_eq!(receipt["thread"][1]["status"], "preview");
                assert_eq!(st.live_exec.lock().unwrap().phase, "Preview");
            } else {
                assert!(receipt.get("plan_status").is_none());
                assert_eq!(receipt["thread"][1]["status"], "done");
                assert_eq!(st.live_exec.lock().unwrap().phase, "Done");
            }
            assert_eq!(
                receipt["dsl_plan"],
                serde_json::json!(["release all", format!("text \"{payload}\"")])
            );
            assert!(
                receipt["summary"].as_str().unwrap().contains("TextEdit"),
                "{mode} {}",
                receipt["summary"]
            );
            assert!(receipt.get("mission").is_none());
            assert!(st.missions.current_status().unwrap().is_none());
            if mode == "drive" {
                let req = serde_json::json!({"target":target, "mode":mode, "prompt":prompt});
                let repeated = api_execute(
                    State(st.clone()),
                    Json(serde_json::from_value(req).unwrap()),
                )
                .await
                .into_response();
                let bytes = axum::body::to_bytes(repeated.into_body(), 64 * 1024)
                    .await
                    .unwrap();
                let stopped: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(stopped["executed_live"], false);
                assert_eq!(stopped["plan_status"], "stopped");
                let turn = stopped["thread"].as_array().unwrap().last().unwrap();
                assert_eq!(turn["status"], "stopped");
                assert_eq!(turn["actions"], receipt["dsl_plan"]);
                // Keep the original successful exchange. The stopped retry
                // remains visible to the user but cannot guide a later turn.
                let context = st.dialogue_thread.lock().unwrap().planner_context();
                assert_eq!(context.len(), 2);
                assert_eq!(context[1].status.as_deref(), Some("done"));
                let live = st.live_exec.lock().unwrap();
                assert!(!live.active);
                assert_eq!(live.phase, "Stopped");
                assert_eq!(live.steps.last().unwrap().phase, "Stopped");
                assert_eq!(
                    stopped["summary"],
                    "Stopped: Paused · That action had no visible effect."
                );
            }
            std::fs::remove_file(st.secrets_path).unwrap();
        }
    }

    #[tokio::test]
    async fn background_request_cannot_promote_itself_to_drive() {
        let st = fixture();
        let prompt = "Copy all the text and open Notes";
        assert!(should_run_autonomous_mission(prompt));
        for target in ["Current window", "Active window", "Whole screen"] {
            let req = serde_json::json!({"prompt":prompt,"target":target,"mode":"background"});
            assert!(refused(&st, req).await.contains("Move cursor"));
            assert!(st.missions.current_status().unwrap().is_none());
        }
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn steering_cannot_change_a_paused_mission_outside_the_selected_scope() {
        let st = fixture();
        let db = &st.missions.db;
        db.create_mission("a", "ForeignMilestone", "Whole screen", "drive", 30, 300)
            .unwrap();
        db.force_status("a", MissionStatus::Paused, "Waiting for guidance")
            .unwrap();
        let before = serde_json::to_value(db.load_snapshot("a").unwrap()).unwrap();
        for (mode, target, id) in [
            ("background", "Whole screen", Some("a")),
            ("drive", "Notes", Some("a")),
            ("drive", "Whole screen", Some("old")),
            ("drive", "Whole screen", None),
        ] {
            let req = serde_json::json!({"prompt":"Please continue","mode":mode,
                "target":target,"mission_id":id});
            refused(&st, req).await;
            let after = serde_json::to_value(db.load_snapshot("a").unwrap()).unwrap();
            assert_eq!(
                before, after,
                "even the conversation and queue must be untouched"
            );
        }
        db.force_status("a", MissionStatus::Stopped, "Stopped")
            .unwrap();
        let old = serde_json::json!({"prompt":"Open Notes","mode":"drive",
            "target":"Whole screen","mission_id":"a"});
        refused(&st, old).await;
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    fn paused_task(st: &UiAppState, id: &str, mode: &str) {
        st.missions
            .db
            .create_mission(id, "Read", "Notes", mode, 15, 120)
            .unwrap();
        st.missions
            .db
            .force_status(id, MissionStatus::Paused, "Waiting")
            .unwrap();
    }

    async fn resume_card(st: &UiAppState, id: Option<&str>) -> StatusCode {
        let req = serde_json::from_value(serde_json::json!({"action":"resume", "mission_id":id}))
            .unwrap();
        api_missions_control(State(st.clone()), Json(req))
            .await
            .into_response()
            .status()
    }

    #[tokio::test]
    async fn task_admission_resume_and_steer_reject_absent_or_replaced_card() {
        let st = fixture();
        paused_task(&st, "b", "drive");
        for id in [Some("a"), None] {
            let req =
                serde_json::from_value(serde_json::json!({"message":"Stale", "mission_id":id}))
                    .unwrap();
            assert!(
                api_missions_steer(State(st.clone()), Json(req))
                    .await
                    .into_response()
                    .status()
                    .is_client_error()
            );
            assert!(resume_card(&st, id).await.is_client_error());
            let snapshot = st.missions.db.load_snapshot("b").unwrap().unwrap();
            assert_eq!(snapshot.status, MissionStatus::Paused);
            assert!(snapshot.scratchpad_notes.is_empty());
        }
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn task_admission_resume_rechecks_after_waiting_for_input() {
        for replace in [true, false] {
            let st = fixture();
            paused_task(&st, "a", "background");
            let gate = st.mac_backend.lock_live_single_turn_gate().await;
            let mut resume = std::pin::pin!(resume_card(&st, Some("a")));
            tokio::select! {
                biased;
                _ = &mut resume => panic!("resumed without the input gate"),
                _ = tokio::task::yield_now() => {}
            }
            if replace {
                st.missions
                    .db
                    .force_status("a", MissionStatus::Stopped, "Stopped")
                    .unwrap();
                paused_task(&st, "b", "drive");
            } else {
                st.mac_backend.signal_cancel_epoch_fast(true);
            }
            drop(gate);
            assert!(resume.await.is_client_error());
            let snapshot = st.missions.current_status().unwrap().unwrap();
            assert_eq!(snapshot.status, MissionStatus::Paused);
            assert!(snapshot.scratchpad_notes.is_empty());
            std::fs::remove_file(&st.secrets_path).unwrap();
        }
    }

    #[tokio::test]
    async fn task_admission_matching_resume_preserves_the_paused_task() {
        let st = fixture();
        paused_task(&st, "a", "background");
        assert_eq!(resume_card(&st, Some("a")).await, StatusCode::OK);
        let snapshot = st.missions.current_status().unwrap().unwrap();
        assert_eq!(snapshot.id, "a");
        assert_eq!(snapshot.status, MissionStatus::Running);
        assert!(snapshot.scratchpad_notes.is_empty());
        st.missions.stop_active().await.unwrap();
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn steering_a_matching_running_or_paused_task_preserves_its_scope() {
        for running in [false, true] {
            let st = fixture();
            let manager = &st.missions;
            manager
                .db
                .create_mission("a", "Review", "Notes", "background", 15, 120)
                .unwrap();
            if !running {
                manager
                    .db
                    .force_status("a", MissionStatus::Paused, "Waiting")
                    .unwrap();
            }
            let selected = manager.selection_for_control().unwrap().unwrap();
            assert!(selected.matches(Some("a"), OperatingMode::Background, "Notes"));
            let resumed = manager
                .steer_active_mission(selected, "Read only")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(resumed.id, "a");
            assert_eq!(resumed.operating_mode, "background");
            assert_eq!(resumed.target_scope, "Notes");
            assert_eq!(resumed.scratchpad_notes, ["User guidance: Read only"]);
            assert_eq!(resumed.status, MissionStatus::Running);
            manager.stop_active().await.unwrap();
            std::fs::remove_file(st.secrets_path).unwrap();
        }
    }

    #[tokio::test]
    async fn steering_rechecks_the_selected_id_and_stop_after_waiting() {
        let st = fixture();
        let manager = &st.missions;
        manager
            .db
            .create_mission("a", "One", "Current window", "background", 25, 300)
            .unwrap();
        manager
            .db
            .force_status("a", MissionStatus::Paused, "Waiting")
            .unwrap();
        let original = manager.selection_for_control().unwrap().unwrap();
        assert!(original.matches(Some("a"), OperatingMode::Background, "Active window"));
        assert!(!original.matches(Some("a"), OperatingMode::Background, "Whole screen"));
        manager
            .db
            .force_status("a", MissionStatus::Stopped, "Stopped")
            .unwrap();
        manager
            .db
            .create_mission("b", "Two", "Current window", "background", 25, 300)
            .unwrap();
        manager
            .db
            .force_status("b", MissionStatus::Paused, "Waiting")
            .unwrap();
        assert!(
            manager
                .steer_active_mission(original, "Do not apply")
                .await
                .is_err()
        );

        let selected = manager.selection_for_control().unwrap().unwrap();
        let gate = st.mac_backend.lock_live_single_turn_gate().await;
        let mut reply = std::pin::pin!(manager.steer_active_mission(selected, "Stale"));
        // First poll takes the lifecycle gate and reaches the held input gate.
        tokio::select! {
            biased;
            _ = &mut reply => panic!("mission resumed without the input gate"),
            _ = tokio::task::yield_now() => {}
        }
        st.mac_backend.signal_cancel_epoch_fast(false);
        st.orchestrator.bump_generation_fast();
        drop(gate);
        assert!(reply.await.is_err());
        for id in ["a", "b"] {
            let snapshot = manager.db.load_snapshot(id).unwrap().unwrap();
            assert!(snapshot.scratchpad_notes.is_empty());
            assert_ne!(snapshot.status, MissionStatus::Running);
        }
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn peer_stop_while_waiting_for_the_input_gate_invalidates_a_one_shot() {
        let temp = std::env::temp_dir().join(format!("slipstream-{}", Uuid::new_v4()));
        std::fs::create_dir(&temp).unwrap();
        let path = temp.join("missions.sqlite3");
        {
            let st = fixture_with_db(MissionDatabase::open(&path).unwrap());
            let peer = MissionDatabase::open_isolated_process_simulation(&path).unwrap();
            assert!(!st.mac_backend.is_live_injection());
            let gate = st.mac_backend.lock_live_single_turn_gate().await;
            let epoch = st.mac_backend.current_cancel_epoch();
            let req = ExecuteReq {
                settings_revision: None,
                progress_id: None,
                prompt: "paste".into(),
                mission_id: None,
                mode: "drive".into(),
                target: "Whole screen".into(),
            };
            let mut command = std::pin::pin!(api_execute(State(st.clone()), Json(req)));
            tokio::select! {
                biased;
                _ = &mut command => panic!("command bypassed the held input gate"),
                _ = tokio::task::yield_now() => {}
            }
            assert!(st.live_exec.lock().unwrap().active);
            peer.signal_cross_manager_cancel_fast(false);
            assert_eq!(st.mac_backend.current_cancel_epoch(), epoch);
            drop(gate);
            let response = tokio::time::timeout(Duration::from_secs(5), command)
                .await
                .unwrap()
                .into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(result["error"], "Stopped by user before execution began.");
            let live = st.live_exec.lock().unwrap();
            assert!(!live.active);
            assert!(!live.steps.iter().any(|s| s.phase == "Checking windows"));
            assert!(!st.missions.db.has_running_mission_or_cli().unwrap());
            std::fs::remove_file(st.secrets_path).unwrap();
        }
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[tokio::test]
    async fn one_shot_paste_reports_dispatch_without_claiming_insertion() {
        let st = fixture();
        assert!(!st.mac_backend.is_live_injection());
        st.mac_backend
            .set_synthetic_windows_for_test(Some(vec![slipstream_core::WindowSummary {
                window_id: 4,
                owner_pid: 12345,
                start_time_ticks: 77,
                app_name: "TextEdit".into(),
                title: "Fixture".into(),
                rect: slipstream_core::RectPx {
                    x: 30,
                    y: 30,
                    width: 400,
                    height: 160,
                },
                is_focused: true,
            }]));
        let req = ExecuteReq {
            settings_revision: None,
            progress_id: None,
            prompt: "paste".into(),
            mission_id: None,
            mode: "background".into(),
            target: "TextEdit".into(),
        };
        let response = api_execute(State(st.clone()), Json(req))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["plan_status"], "unverified", "{result}");
        assert_eq!(result["executed_live"], true);
        assert_eq!(result["thread"][1]["status"], "unverified");
        assert_eq!(result["thread"][1]["actions"], serde_json::json!([]));
        assert_eq!(st.live_exec.lock().unwrap().phase, "Paste unverified");
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn no_task_does_not_adopt_a_stop_or_interrupt_while_looking_up_the_task() {
        let st = fixture();
        for source in ["stop", "escape", "shared"] {
            let ticket = st.missions.admit_command().unwrap();
            match source {
                "stop" => {
                    let response = api_barge_in(State(st.clone())).await.into_response();
                    assert_eq!(response.status(), StatusCode::OK);
                }
                "escape" => st.mac_backend.trigger_synthetic_escape_kill_for_test(),
                _ => {
                    let _ = st.missions.db.signal_cross_manager_cancel_fast(false);
                }
            }
            assert!(st.missions.selection_at(ticket).unwrap().is_none());
            assert!(!ticket.prepare_idle(&st.missions), "{source}");
            if source == "escape" {
                assert!(st.mac_backend.poll_escape_kill());
            }
            let fresh = st.missions.admit_command().unwrap();
            assert!(fresh.prepare_idle(&st.missions), "{source}");
        }
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    async fn send_interrupt(st: &UiAppState, action: &str) {
        if action == "barge-in" {
            let _ = api_barge_in(State(st.clone())).await;
        } else {
            let request = ControlMissionReq {
                action: action.into(),
                mission_id: None,
                settings_revision: None,
            };
            let _ = api_missions_control(State(st.clone()), Json(request)).await;
        }
    }

    #[tokio::test]
    async fn cancelling_a_suspended_control_reopens_admission_only_on_drop() {
        for action in ["pause", "stop", "barge-in"] {
            let st = fixture();
            let lifecycle = st.missions.lock_controls_for_test().await;
            let mut handler = Box::pin(send_interrupt(&st, action));
            tokio::select! {
                biased;
                _ = &mut handler => panic!("{action} finished with the lifecycle lock held"),
                _ = tokio::task::yield_now() => {}
            }
            assert!(st.missions.interrupt_pending(), "{action}");
            assert!(st.missions.admit_command().is_err(), "{action}");
            drop(handler);
            assert!(!st.missions.interrupt_pending(), "{action}");
            assert!(st.missions.admit_command().is_ok(), "{action}");
            drop(lifecycle);
            std::fs::remove_file(&st.secrets_path).unwrap();
        }
    }

    #[tokio::test]
    async fn local_interruption_precedes_shared_storage_and_fences_late_arrivals() {
        use slipstream_core::PlatformError;

        for action in ["pause", "stop", "barge-in"] {
            let st = fixture();
            let pause = action == "pause";
            let before = RequestThread::capture(&st);
            let generation = st.orchestrator.current_generation();
            let mac = Arc::clone(&st.mac_backend);
            let local = mac.current_cancel_epoch();
            let user = mac.current_user_interrupt_epoch();
            let observer = st.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            crate::mission::BEFORE_SHARED_CANCEL.set(Some(Box::new(move || {
                assert!(observer.missions.admit_command().is_err());
                assert!(observer.missions.selection_for_control().is_err());
                tx.send((
                    mac.current_cancel_epoch(),
                    mac.current_user_interrupt_epoch(),
                    mac.cancel_error(),
                    observer.thread_epoch.load(Ordering::SeqCst),
                ))
                .unwrap();
            })));
            send_interrupt(&st, action).await;
            std::fs::remove_file(&st.secrets_path).unwrap();
            let (during_local, during_user, reason, revision) = rx.try_recv().unwrap();
            assert_ne!(during_local, local, "{action} waited for storage");
            assert_ne!(during_user, user, "{action} left pending tickets valid");
            assert_eq!(revision == before.revision, pause);
            assert_eq!(
                reason,
                if pause {
                    PlatformError::PhysicalPreemption
                } else {
                    PlatformError::EmergencyStop
                }
            );
            // Also retire commands that arrived during shared publication.
            assert_ne!(st.mac_backend.current_cancel_epoch(), during_local);
            assert_ne!(st.mac_backend.current_user_interrupt_epoch(), during_user);
            assert_eq!(st.thread_epoch.load(Ordering::SeqCst) == revision, pause);
            assert_eq!(st.orchestrator.current_generation() == generation, pause);
            assert!(st.missions.admit_command().is_ok());
        }
    }

    #[tokio::test]
    async fn overlapping_controls_keep_admission_closed_until_the_last_handler_exits() {
        let st = fixture();
        let peer = st.clone();
        let pause = interrupt_command(&st, true);
        let stop = interrupt_command(&peer, false);
        drop(pause);

        let execute = serde_json::from_value(serde_json::json!({
            "prompt": "next", "mode": "background"
        }))
        .unwrap();
        let start = serde_json::from_value(serde_json::json!({"prompt":"next"})).unwrap();
        let steer = serde_json::from_value(serde_json::json!({"message":"next"})).unwrap();
        let resume = serde_json::from_value(serde_json::json!({"action":"resume"})).unwrap();
        for reply in [
            api_execute(State(st.clone()), Json(execute))
                .await
                .into_response(),
            api_missions_start(State(st.clone()), Json(start))
                .await
                .into_response(),
            api_missions_steer(State(st.clone()), Json(steer))
                .await
                .into_response(),
            api_missions_control(State(st.clone()), Json(resume))
                .await
                .into_response(),
        ] {
            assert_eq!(reply.status(), StatusCode::CONFLICT);
            let bytes = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["error"],
                INTERRUPT_PENDING
            );
        }
        assert!(st.dialogue_thread.lock().unwrap().turns.is_empty());
        drop(stop);
        assert!(st.missions.admit_command().is_ok());
        std::fs::remove_file(&st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn stop_and_clear_retire_a_delayed_provider_reply_and_run_status() {
        delayed_reply_after_stop(AfterStop::Clear).await;
    }

    #[tokio::test]
    async fn stop_alone_keeps_a_late_reply_out_of_the_next_turn() {
        delayed_reply_after_stop(AfterStop::Preview).await;
    }

    #[tokio::test]
    async fn stop_releases_the_input_gate_before_a_slow_provider_responds() {
        delayed_reply_after_stop(AfterStop::Live).await;
    }

    #[tokio::test]
    async fn stop_during_model_discovery_does_not_send_the_prompt() {
        delayed_reply_after_stop(AfterStop::Discovery).await;
    }

    #[tokio::test]
    async fn stop_releases_the_input_gate_while_the_decision_api_is_stalled() {
        delayed_reply_after_stop(AfterStop::Decision).await;
    }

    enum AfterStop {
        Clear,
        Preview,
        Live,
        Discovery,
        Decision,
    }

    async fn delayed_reply_after_stop(action: AfterStop) {
        use tokio::sync::Notify;

        let clear = matches!(action, AfterStop::Clear);
        let decision = matches!(action, AfterStop::Decision);
        let execute = matches!(action, AfterStop::Live | AfterStop::Decision);
        let discovery = matches!(action, AfterStop::Discovery);
        let st = fixture();
        assert!(!st.mac_backend.is_live_injection());
        st.mac_backend
            .set_synthetic_windows_for_test(Some(vec![slipstream_core::WindowSummary {
                window_id: 1,
                owner_pid: 211,
                start_time_ticks: 123,
                app_name: "Reader".into(),
                title: "Example".into(),
                rect: slipstream_core::RectPx {
                    x: 0,
                    y: 0,
                    width: 600,
                    height: 400,
                },
                is_focused: true,
            }]));
        let arrived = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let posts = Arc::new(AtomicU64::new(0));
        let submitted = Arc::clone(&posts);
        let listing_seen = Arc::clone(&arrived);
        let listing_wait = Arc::clone(&release);
        let seen = Arc::clone(&arrived);
        let wait = Arc::clone(&release);
        let app = Router::new()
            .route(
                "/v1/models",
                get(move || {
                    let seen = Arc::clone(&listing_seen);
                    let wait = Arc::clone(&listing_wait);
                    async move {
                        if discovery {
                            seen.notify_one();
                            wait.notified().await;
                        }
                        Json(serde_json::json!({"data":[{"id":"fixture"}]}))
                    }
                }),
            )
            .route(
                "/v1/chat/completions",
                post(move || {
                    submitted.fetch_add(1, Ordering::SeqCst);
                    let seen = Arc::clone(&seen);
                    let wait = Arc::clone(&wait);
                    async move {
                        if !discovery {
                            seen.notify_one();
                            wait.notified().await;
                        }
                        Json(serde_json::json!({
                            "model":"fixture",
                            "choices":[{"message":{"content":"# summary: Delayed answer."}}]
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut prefs = load_credentials(&st.secrets_path);
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        if decision {
            // Leave the main model on the fixture's closed port. Only the
            // decision client can satisfy the request-arrived barrier.
            prefs.system1_enabled = true;
            prefs.system1_mode = "api".into();
            prefs.system1_base_url = url;
            prefs.system1_dialect = "openai_chat".into();
            prefs.system1_model = "fixture".into();
            prefs.system1_api_key = Some("fixture-only".into());
        } else {
            prefs.local_server_url = url;
        }
        std::fs::write(&st.secrets_path, serde_json::to_vec(&prefs).unwrap()).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let progress_id = uuid::Uuid::new_v4();
        let req = ExecuteReq {
            settings_revision: None,
            progress_id: Some(progress_id),
            prompt: "What does this heading mean?".into(),
            mission_id: None,
            mode: "drive".into(),
            target: "Reader".into(),
        };
        let next = ExecuteReq {
            settings_revision: None,
            progress_id: None,
            prompt: "paste".into(),
            mission_id: None,
            mode: if execute { "background" } else { "guide" }.into(),
            target: "Reader".into(),
        };
        let mut pending = std::pin::pin!(api_execute(State(st.clone()), Json(req)));
        tokio::select! {
            _ = arrived.notified() => {}
            response = &mut pending => panic!("unexpected early status {}",response.into_response().status()),
            _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("local model did not receive prompt"),
        }
        assert!(st.live_exec.lock().unwrap().active);
        let active = api_execution_status(State(st.clone()))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(active.into_body(), 65536)
            .await
            .unwrap();
        let progress: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(progress["progress_id"], progress_id.to_string());
        let stop = api_barge_in(State(st.clone())).await.into_response();
        assert_eq!(stop.status(), StatusCode::OK);
        let status = api_execution_status(State(st.clone()))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(status.into_body(), 65536)
            .await
            .unwrap();
        let retired: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(retired["active"], false);
        let response = if execute {
            // The model is still blocked. Keep polling the original request so it
            // can retire its lease normally and let the next live turn proceed.
            let (stopped, later) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(pending, api_execute(State(st.clone()), Json(next)))
            })
            .await
            .expect("the next live request was blocked by an abandoned model response");
            let later = later.into_response();
            assert_eq!(later.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(later.into_body(), 65536)
                .await
                .unwrap();
            let receipt: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(receipt["plan_status"], "unverified");
            release.notify_one();
            stopped.into_response()
        } else {
            if clear {
                let _ = api_thread_clear(State(st.clone())).await;
                RequestThread::capture(&st)
                    .lock()
                    .unwrap()
                    .append(Some(999), next.user_turn());
            } else {
                let preview = api_execute(State(st.clone()), Json(next))
                    .await
                    .into_response();
                assert_eq!(preview.status(), StatusCode::OK);
            }
            release.notify_one();
            tokio::time::timeout(Duration::from_secs(10), pending)
                .await
                .expect("pending request never retired")
                .into_response()
        };
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["thread"], serde_json::json!([]));
        let history = api_thread_get(State(st.clone())).await.into_response();
        let bytes = axum::body::to_bytes(history.into_body(), 65536)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(posts.load(Ordering::SeqCst), u64::from(!discovery));
        let turns = value["turns"].as_array().unwrap();
        let context = st.dialogue_thread.lock().unwrap().planner_context();
        assert!(
            context
                .iter()
                .all(|t| t.text != "What does this heading mean?")
        );
        assert_eq!(
            context
                .iter()
                .any(|t| t.role == "user" && t.text == "paste"),
            !clear
        );
        let live = st.live_exec.lock().unwrap();
        assert!(!live.active);
        if clear {
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0]["text"], "paste");
            assert!(live.steps.is_empty() && live.prompt.is_empty());
            assert_eq!(live.phase, "Idle");
        } else {
            assert_eq!(turns.len(), 3);
            assert_eq!(turns[1]["text"], "paste");
            assert_eq!(
                turns[2]["status"],
                if execute { "unverified" } else { "preview" }
            );
            assert_eq!(
                live.phase,
                if execute {
                    "Paste unverified"
                } else {
                    "Preview"
                }
            );
        }
        server.abort();
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[tokio::test]
    async fn task_receipts_use_the_admission_clock_and_do_not_claim_input() {
        let st = fixture();
        let snap = st
            .missions
            .db
            .create_mission("a", "Read", "Notes", "background", 25, 300)
            .unwrap();
        let req = ExecuteReq {
            settings_revision: None,
            progress_id: None,
            prompt: "Continue reading".into(),
            mission_id: Some("a".into()),
            target: "Notes".into(),
            mode: "background".into(),
        };
        for (steering, expected) in [(false, "mission-started"), (true, "mission-resumed")] {
            let start = std::time::Instant::now() - Duration::from_millis(41);
            let thread = RequestThread::capture(&st);
            let (_, Json(receipt)) = mission_receipt(&thread, &req, snap.clone(), start, steering);
            let turn = receipt["thread"].as_array().unwrap().last().unwrap();
            assert!(receipt["elapsed_ms"].as_u64().unwrap() >= 41);
            assert_eq!(receipt["elapsed_ms"], turn["elapsed_ms"]);
            assert_eq!(receipt["timing_kind"], expected);
            assert_eq!(turn["status"], expected);
            assert_eq!(receipt["executed_live"], false);
            assert!(receipt["dsl_plan"].as_array().unwrap().is_empty());
        }
        let earlier = RequestThread::capture(&st);
        let _ = api_thread_clear(State(st.clone())).await;
        let (_, Json(receipt)) =
            mission_receipt(&earlier, &req, snap, std::time::Instant::now(), true);
        assert_eq!(receipt["thread"], serde_json::json!([]));
        assert!(st.dialogue_thread.lock().unwrap().turns.is_empty());
        std::fs::remove_file(st.secrets_path).unwrap();
    }

    #[test]
    fn clarification_stitching_pins_live_process_identity_and_scope() {
        use slipstream_core::BoundProcessIdentity;

        let receipt = uuid::Uuid::new_v4();
        let other_receipt = uuid::Uuid::new_v4();
        let private_app = BoundProcessIdentity {
            pid: 101,
            start_time_ticks: 555_001,
            app_name: "PrivateMail".into(),
            bundle_or_exe: "PrivateMail".into(),
        };
        let private_app_restarted = BoundProcessIdentity {
            pid: 101,
            start_time_ticks: 999_999,
            app_name: "PrivateMail".into(),
            bundle_or_exe: "PrivateMail".into(),
        };
        let public_app = BoundProcessIdentity {
            pid: 202,
            start_time_ticks: 777_002,
            app_name: "PublicBrowser".into(),
            bundle_or_exe: "PublicBrowser".into(),
        };

        let make_turns = |scope: Option<Arc<crate::agent::HistoryScope>>, target: &str| {
            vec![
                DialogueTurn {
                    role: "user".into(),
                    text: "Find my private payroll draft and read the total".into(),
                    actions: vec![],
                    target: target.into(),
                    model_used: None,
                    elapsed_ms: None,
                    status: None,
                    history_scope: scope.clone(),
                },
                DialogueTurn {
                    role: "assistant".into(),
                    text: "Which folder should I check?".into(),
                    actions: vec![],
                    target: target.into(),
                    model_used: Some("cloud".into()),
                    elapsed_ms: Some(120),
                    status: None,
                    history_scope: scope,
                },
            ]
        };

        // 1. Current window switched from PrivateMail -> PublicBrowser must NOT stitch.
        let current_private_scope = crate::agent::HistoryScope::resolve(
            receipt,
            OperatingMode::Drive,
            "Current window",
            Some(&private_app),
        );
        let turns_current = make_turns(current_private_scope, "Current window");
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_current,
                OperatingMode::Drive,
                "Current window",
                receipt,
                Some(&public_app),
                "Drafts",
            ),
            "Drafts",
            "switching frontmost app under Current window must never leak Turn 1's prompt"
        );

        // 2. Unverified live process (None) under Current window must fail closed.
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_current,
                OperatingMode::Drive,
                "Current window",
                receipt,
                None,
                "Drafts",
            ),
            "Drafts"
        );

        // 3. Restarted process (changed start_time_ticks) must NOT stitch.
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_current,
                OperatingMode::Drive,
                "Current window",
                receipt,
                Some(&private_app_restarted),
                "Drafts",
            ),
            "Drafts"
        );

        // 4. Same live process, mode, target, and receipt DOES stitch.
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_current,
                OperatingMode::Drive,
                "Current window",
                receipt,
                Some(&private_app),
                "Drafts",
            ),
            "Find my private payroll draft and read the total (User clarification: Drafts)"
        );

        // 5. Switching from Drive Current-window to Background Current-window (same PID) must NOT stitch.
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_current,
                OperatingMode::Background,
                "Current window",
                receipt,
                Some(&private_app),
                "Drafts",
            ),
            "Drafts"
        );

        // 6. Desktop scope stitches in Drive + Whole screen with same receipt, fails closed on different receipt or Background.
        let desktop_scope = crate::agent::HistoryScope::resolve(
            receipt,
            OperatingMode::Drive,
            "Whole screen",
            None,
        );
        let turns_desktop = make_turns(desktop_scope, "Whole screen");
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_desktop,
                OperatingMode::Drive,
                "Whole screen",
                receipt,
                None,
                "Open Sleeper",
            ),
            "Find my private payroll draft and read the total (User clarification: Open Sleeper)"
        );
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_desktop,
                OperatingMode::Drive,
                "Whole screen",
                other_receipt,
                None,
                "Open Sleeper",
            ),
            "Open Sleeper"
        );
        assert_eq!(
            resolve_clarified_mission_prompt(
                &turns_desktop,
                OperatingMode::Background,
                "Whole screen",
                receipt,
                None,
                "Open Sleeper",
            ),
            "Open Sleeper"
        );
    }

    #[tokio::test]
    async fn realtime_gpu_settings_enforce_url_key_pairing_and_revision_rotation() {
        let st = fixture();
        let rev0 = crate::credentials::load_credentials(&st.secrets_path).settings_revision();

        // 1. Turning on GPU mode without a saved valid URL must fail closed (400).
        let bad_enable = api_save_realtime_gpu(
            State(st.clone()),
            Json(SaveRealtimeGpuReq {
                settings_revision: Some(rev0),
                enabled: Some(true),
                protocol: None,
                url: None,
                model: None,
                api_key: None,
                fallback_to_primary: None,
                clear_key: false,
            }),
        )
        .await
        .into_response();
        assert_eq!(bad_enable.status(), StatusCode::BAD_REQUEST);

        // 2. Saving a valid FlashCUA ninfer URL + bearer key succeeds and rotates revision.
        let saved_resp = api_save_realtime_gpu(
            State(st.clone()),
            Json(SaveRealtimeGpuReq {
                settings_revision: Some(rev0),
                enabled: Some(true),
                protocol: Some("ninfer_serialized".into()),
                url: Some("http://127.0.0.1:8000/v1/chat/serialized".into()),
                model: Some("qwen4-35b-a3b".into()),
                api_key: Some("rig-secret-token-123456".into()),
                fallback_to_primary: Some(true),
                clear_key: false,
            }),
        )
        .await
        .into_response();
        assert_eq!(saved_resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(saved_resp.into_body(), 65536)
            .await
            .unwrap();
        let pub_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(pub_json["realtime_gpu_enabled"], true);
        assert_eq!(pub_json["realtime_gpu_protocol"], "ninfer_serialized");
        assert_eq!(pub_json["realtime_gpu_url"], "http://127.0.0.1:8000");
        assert_eq!(pub_json["realtime_gpu_model"], "qwen4-35b-a3b");
        let hint = pub_json["realtime_gpu_key_hint"].as_str().unwrap();
        assert!(!hint.contains("rig-secret-token") && hint.contains("•"));
        let rev1: Uuid = pub_json["settings_revision"].as_str().unwrap().parse().unwrap();
        assert_ne!(rev0, rev1);

        // 3. Changing host while a dedicated key is saved without Replace/Remove fails closed!
        let bad_host_swap = api_save_realtime_gpu(
            State(st.clone()),
            Json(SaveRealtimeGpuReq {
                settings_revision: Some(rev1),
                enabled: Some(true),
                protocol: None,
                url: Some("http://127.0.0.1:9999".into()),
                model: None,
                api_key: None,
                fallback_to_primary: None,
                clear_key: false,
            }),
        )
        .await
        .into_response();
        assert_eq!(bad_host_swap.status(), StatusCode::BAD_REQUEST);

        // 4. Private LAN/Tailscale http:// succeeds (with clear_key), while cleartext WAN http:// fails closed!
        let lan_ok = api_save_realtime_gpu(
            State(st.clone()),
            Json(SaveRealtimeGpuReq {
                settings_revision: Some(rev1),
                enabled: Some(true),
                protocol: Some("openai_stream".into()),
                url: Some("http://192.168.1.50:8000/v1".into()),
                model: Some("qwen4-35b-a3b".into()),
                api_key: None,
                fallback_to_primary: Some(true),
                clear_key: true,
            }),
        )
        .await
        .into_response();
        assert_eq!(lan_ok.status(), StatusCode::OK);
        let lan_bytes = axum::body::to_bytes(lan_ok.into_body(), 65536).await.unwrap();
        let lan_json: serde_json::Value = serde_json::from_slice(&lan_bytes).unwrap();
        let rev2: Uuid = lan_json["settings_revision"].as_str().unwrap().parse().unwrap();

        let wan_http_bad = api_save_realtime_gpu(
            State(st.clone()),
            Json(SaveRealtimeGpuReq {
                settings_revision: Some(rev2),
                enabled: Some(true),
                protocol: None,
                url: Some("http://8.8.8.8:8000/v1".into()),
                model: None,
                api_key: None,
                fallback_to_primary: None,
                clear_key: false,
            }),
        )
        .await
        .into_response();
        assert_eq!(wan_http_bad.status(), StatusCode::BAD_REQUEST);

        std::fs::remove_file(st.secrets_path).unwrap();
    }
}
