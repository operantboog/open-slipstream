mod button_target;
pub(crate) mod codex_subscription;
pub(crate) mod shortcut;

use crate::credentials::StoredCredentials;
use crate::system1_sidecar::SystemOneSidecar;
use base64::Engine;
use serde::Serialize;
use slipstream_compat::{DslCommand, IncrementalDslParser, PrefixCacheBuilder, TelemetryStages};
use slipstream_core::{
    ActionSignature, AxElement, BoundProcessIdentity, OperatingMode, Orchestrator, PlatformBackend,
    PlatformError, StepOutcome, SystemOneSafetyScore, WindowSummary,
    canonicalize_app_name_for_signature, scrub_ax_label,
};
use slipstream_decide::{
    DecisionObservation, FastLocalSystemOne, QuestionKind, SystemOneDecider, TypedQuestion,
};
use slipstream_macos::MacOsBackend;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct DialogueTurn {
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub model_used: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(skip)]
    pub(crate) history_scope: Option<Arc<HistoryScope>>,
}

pub type ProgressReporter = Arc<dyn Fn(&str, &str) + Send + Sync>;

// Set by Slipstream on local inventory answers. These remain visible in
// the thread but their contents must never become planner observations.
const LOCAL_WINDOW_INFO: &str = "Local window information";

// A generic picker label cannot identify the app a turn actually observed.
// Drive's current-window planner can also see the open-app list, so its
// replies cannot be reused in a single-app request, even for the same PID.
// Pin both halves of an exchange to the settings admitted for that turn.
// A later selection can have the same model name at a different destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HistoryScope {
    App(Uuid, BoundProcessIdentity),
    Current(Uuid, BoundProcessIdentity),
    Desktop(Uuid),
}

impl HistoryScope {
    pub(crate) fn resolve(
        receipt: Uuid,
        mode: OperatingMode,
        target: &str,
        bound: Option<&BoundProcessIdentity>,
    ) -> Option<Arc<Self>> {
        if mode != OperatingMode::Background && is_whole_screen(target) {
            return Some(Arc::new(Self::Desktop(receipt)));
        }
        let app = bound.filter(|b| b.pid != 0 && b.start_time_ticks != 0)?;
        if !is_generic_target_scope(target) && !same_canonical_app(target, &app.app_name) {
            return None;
        }
        if mode != OperatingMode::Background && is_generic_target_scope(target) {
            Some(Arc::new(Self::Current(receipt, app.clone())))
        } else {
            Some(Arc::new(Self::App(receipt, app.clone())))
        }
    }
}

fn planner_history<'a>(
    history: &'a [DialogueTurn],
    scope: Option<&'a HistoryScope>,
) -> impl Iterator<Item = &'a DialogueTurn> {
    history[history.len().saturating_sub(8)..]
        .iter()
        .filter(move |turn| {
            scope.is_some()
                && turn.history_scope.as_deref() == scope
                && turn.model_used.as_deref() != Some(LOCAL_WINDOW_INFO)
        })
}

fn conversation_followup(
    prompt: &str,
    history: &[DialogueTurn],
    scope: Option<&HistoryScope>,
) -> bool {
    let mut visible = planner_history(history, scope).peekable();
    if visible.peek().is_none() {
        return false;
    }
    if looks_like_conversational_followup(prompt) {
        return true;
    }
    // If Slipstream just asked the user a clarifying question (no actions run, text ends with `?`),
    // any short reply is a direct answer to that question — skip System-1 immediately.
    visible.last().is_some_and(|last| {
        last.role != "user" && last.actions.is_empty() && last.text.trim_end().ends_with('?')
    })
}

fn report_progress(progress: &Option<ProgressReporter>, phase: &str, detail: impl AsRef<str>) {
    if let Some(cb) = progress {
        cb(phase, detail.as_ref());
    }
}

fn describe_selected_model(creds: &StoredCredentials) -> String {
    let envelope = creds.effective_envelope();
    if creds.realtime_gpu_enabled
        && creds.realtime_gpu_configured()
        && crate::credentials::private_or_frontier_endpoint(&creds.realtime_gpu_url).is_some_and(
            |(_, scope)| {
                envelope != "local" || scope == slipstream_core::SovereigntyMode::LocalAirGap
            },
        )
    {
        let model = creds.realtime_gpu_model.trim();
        return if model.is_empty() {
            "Real-Time GPU".into()
        } else {
            format!("Real-Time GPU ({model})")
        };
    }
    match envelope.as_str() {
        "local" => "On-Mac local model".into(),
        "remote" => creds
            .remote_model
            .clone()
            .unwrap_or_else(|| "Remote GPU model".into()),
        "subscription" if creds.codex_selected() => "ChatGPT via Codex".into(),
        "subscription" => "Choose a subscription connection".into(),
        _ => creds.model_for_provider(&creds.active_provider),
    }
}

// A retained plan can include steps that ran before a later interruption.
// Neither the summary nor executed_live distinguishes that from a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PlanStatus {
    Stopped,
    Confirmation,
    Preview,
    Unverified,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentTurnResponse {
    pub summary: String,
    pub dsl_plan: Vec<String>,
    pub gear_used: String,
    pub model_used: String,
    pub executed_live: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) plan_status: Option<PlanStatus>,
    pub needs_permission: Option<String>,
    pub elapsed_ms: u64,
    pub telemetry: TelemetryStages,
    #[serde(skip)]
    pub(crate) history_scope: Option<Arc<HistoryScope>>,
    #[serde(skip)]
    pub(crate) needs_mission_continuation: bool,
    #[serde(skip)]
    pub(crate) has_teardown_warning: bool,
}

const DSL_AGENT_INSTRUCTIONS: &str = r#"You are Slipstream, a real-time desktop computer-use agent viewing and controlling the user's whole macOS computer.
Emit ONLY valid Slipstream newline-DSL commands (one per line) followed by `# summary: ...` explaining in plain everyday English what you did or saw.
Never wrap output in markdown ``` code fences.

Valid newline-DSL commands (normalized 0..1000 coordinates relative to the attached screenshot image, where 0,0 is top-left of the image and 1000,1000 is bottom-right, OR @eN accessibility IDs when provided):
- open_app "AppName"  (opens or brings any macOS app to the front, e.g. open_app "Safari", open_app "Notes", open_app "Finder")
- release all         (releases held modifiers before hotkey or text)
- click @eN
- click X,Y
- double_click X,Y
- move X,Y
- scroll DY,DX        (e.g. scroll -6,0 scrolls down; scroll 6,0 scrolls up)
- hotkey cmd+t        (modifiers: cmd, shift, alt, ctrl + key like t, l, n, w, r, c, v, space, return, tab, escape)
- text "exact string"
- press return
- sleep 120

Rules:
1. If the user asks an informational, visual, or follow-up question (e.g. "what's on my screen?", "did that work?", "why didn't it click?", "what happened?", "explain this error"), emit ZERO mutating commands and answer clearly in plain everyday English using `# summary: <answer>` (you may use multiple `# summary:` lines for thorough multi-sentence answers). Include concrete visible facts (names, numbers, statuses) so a blind or non-visual user gets the complete answer. For actions, keep `# summary:` to one concise plain-English receipt explaining what you actually did.
2. Never type into or read password fields.
3. Prefer `click @eN` for a matching accessibility control. Only use image coordinates when the image is present. If `Installed macOS Apps Matching Request` lists an installed app that matches what the user asked for, open it directly with `open_app "<Exact Name>"` instead of asking which app they mean.
4. Keep action bursts compact (1 to 6 lines max) followed by `# summary: ...`.
5. When recent conversation history is provided, use it to understand follow-ups, corrections ("no, click the second one", "try Chrome instead", "keep going"), or questions about the previous command. Only ask a clarifying question when the request is genuinely ambiguous between multiple apps or targets.
6. If fulfilling the user's request still requires additional steps after this turn (for example, you only switched apps or opened a page and still need to navigate, fill fields, save, or verify), emit `# continue: <short description of what remains>` after `# summary: ...` so Slipstream automatically continues in autonomous mission mode instead of stopping early."#;

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub async fn run_live_agent_turn_with_admission(
    mac: Arc<MacOsBackend>,
    orch: &Orchestrator<MacOsBackend>,
    creds: &StoredCredentials,
    sidecar: Option<&SystemOneSidecar>,
    prompt: &str,
    target_app: &str,
    mode: OperatingMode,
    admission_gen: u64,
    admission_epoch: u64,
) -> Result<AgentTurnResponse, String> {
    run_live_agent_turn_with_context(
        mac,
        orch,
        creds,
        sidecar,
        prompt,
        target_app,
        mode,
        admission_gen,
        admission_epoch,
        &[],
        None,
        Instant::now(),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_live_agent_turn_with_context(
    mac: Arc<MacOsBackend>,
    orch: &Orchestrator<MacOsBackend>,
    creds: &StoredCredentials,
    sidecar: Option<&SystemOneSidecar>,
    prompt: &str,
    target_app: &str,
    mode: OperatingMode,
    admission_gen: u64,
    admission_epoch: u64,
    history: &[DialogueTurn],
    progress: Option<ProgressReporter>,
    t0: Instant,
    admission: Option<(
        &crate::mission::MissionManager,
        crate::mission::CommandAdmission,
    )>,
) -> Result<AgentTurnResponse, String> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return Err("Empty command".into());
    }
    verify_turn_not_cancelled(&mac, orch, admission_gen, admission_epoch)?;
    if !is_generic_target_scope(target_app) {
        slipstream_core::validate_and_canonicalize_app_target(target_app)?;
    }
    let is_live_actuation = mode != OperatingMode::Guide && mode != OperatingMode::DryRun;
    if is_live_actuation && mac.has_active_mission_hardware_fence() {
        return Err(
            "An autonomous mission is actively running; pause or stop the active mission before running a separate live command."
                .into(),
        );
    }
    // `P1 · Overlapping live requests`: Serialize live (`Drive` / `Background`) single-turn requests
    // BEFORE claiming `SingleTurnActuationFence` (polling cancellation every 25 ms while waiting so
    // `Stop` / `Esc×2` immediately aborts queued turns), preventing a concurrent request that fails
    // target resolution or planning from usurping an active request's single-turn cleanup token!
    let _live_turn_guard = if is_live_actuation {
        let mut lock_fut = std::pin::pin!(mac.lock_live_single_turn_gate());
        let mut cancel_poll = tokio::time::interval(Duration::from_millis(25));
        cancel_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let guard = loop {
            tokio::select! {
                g = &mut lock_fut => break g,
                _ = cancel_poll.tick() => {
                    verify_turn_not_cancelled(&mac, orch, admission_gen, admission_epoch)?;
                }
            }
        };
        verify_turn_not_cancelled(&mac, orch, admission_gen, admission_epoch)?;
        if mac.has_active_mission_hardware_fence() {
            return Err(
                "An autonomous mission is actively running; pause or stop the active mission before running a separate live command."
                    .into(),
            );
        }
        Some(guard)
    } else {
        None
    };

    struct SingleTurnEmergencyCleanupGuard {
        mac: Arc<MacOsBackend>,
        fence: Option<Arc<dyn slipstream_core::ActuationFence>>,
        _hw_reg: Option<slipstream_macos::HardwareFenceRegistrationGuard>,
        armed: bool,
    }
    impl Drop for SingleTurnEmergencyCleanupGuard {
        fn drop(&mut self) {
            if self.armed
                && let Some(ref f) = self.fence
                && !self.mac.has_active_mission_hardware_fence()
                && self.mac.has_local_held_inputs_fast()
            {
                let _ = self
                    .mac
                    .release_all_fenced_with_kind(false, Some(f.as_ref()));
            }
        }
    }

    let (turn_fence, turn_hw_reg) = if is_live_actuation {
        let (f, reg) = MacOsBackend::acquire_single_turn_lease_fence(&mac)?;
        (Some(f), reg)
    } else {
        (None, None)
    };
    // Keep `armed = false` during read-only target resolution and observation so an early validation
    // error NEVER attempts cleanup against pre-existing holds (`P1 · Concurrent execution isolation`);
    // arm immediately once live execution begins!
    let mut turn_cleanup_guard = SingleTurnEmergencyCleanupGuard {
        mac: Arc::clone(&mac),
        fence: turn_fence.clone(),
        _hw_reg: turn_hw_reg,
        armed: false,
    };
    let turn_fence_ref: Option<&dyn slipstream_core::ActuationFence> = turn_fence.as_deref();

    let mut history_scope = None;
    let turn_outcome: Result<AgentTurnResponse, String> = async {
        // A peer may have stopped this command while it waited for the
        // live gate. Its new lease alone would accept the updated epoch.
        // Keep this check inside the normal lease teardown path.
        if admission.is_some_and(|(manager, ticket)| !ticket.current(manager)) {
            return Err("Stopped by user before execution began.".into());
        }
        report_progress(
            &progress,
            "Checking windows",
            format!("Inspecting open windows for {target_app}"),
        );
        // Resolve bound target process if open, plus verified frontmost non-Slipstream user app (`P0-F`)
        let visible_windows = if mode == OperatingMode::Background && !is_generic_target_scope(target_app) {
            mac.background_windows(Some(target_app))
        } else {
            mac.list_visible_windows().await.unwrap_or_default()
        };
    // Whole-screen questions are about the window list itself. Do this
    // before choosing a single frontmost app as a default action target.
    if creds.system1_enabled
        && let Some(summary) = local_app_question(trimmed, target_app, mode, &visible_windows)
    {
        verify_turn_and_fence_active(
            &mac, orch, admission_gen, admission_epoch, turn_fence_ref,
        )?;
        return Ok(AgentTurnResponse {
            history_scope: None,
            summary,
            dsl_plan: vec![],
            gear_used: "Gear 0 · Window list".into(),
            model_used: LOCAL_WINDOW_INFO.into(),
            plan_status: None,
            executed_live: false,
            needs_permission: None,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            telemetry: TelemetryStages::default(),
            needs_mission_continuation: false,
            has_teardown_warning: false,
        });
    }
    let front_user_win = resolve_verified_front_user_window(&visible_windows);
    let front_user_app = front_user_win
        .map(|w| w.app_name.as_str())
        .unwrap_or(target_app);
    let is_explicit_named_target = !is_generic_target_scope(target_app);
    let is_current_window_scope = target_app.eq_ignore_ascii_case("Current window")
        || target_app.eq_ignore_ascii_case("Active window");
    // Never override an explicitly selected target application (e.g. `Notes`), and in `Background`
    // mode (`SPEC.md:9`) stay strictly inside the single bound target application!
    let mentioned_app = if is_explicit_named_target || mode == OperatingMode::Background {
        None
    } else {
        detect_mentioned_app(trimmed, &visible_windows)
    };
    let effective_scope_app = if is_explicit_named_target {
        target_app
    } else {
        mentioned_app.as_deref().unwrap_or(front_user_app)
    };

    let front_user_bound = front_user_win
        .filter(|fw| fw.owner_pid > 0 && fw.start_time_ticks > 0)
        .map(|fw| BoundProcessIdentity {
            pid: fw.owner_pid,
            start_time_ticks: fw.start_time_ticks,
            app_name: fw.app_name.clone(),
            bundle_or_exe: fw.app_name.clone(),
        });

    let mut bound = if mode == OperatingMode::Background {
        // Enforce single-application isolation BEFORE capture, AX snapshot, or prompt construction (`SPEC.md:9`)!
        Some(resolve_background_bound_strict(
            target_app,
            None,
            &visible_windows,
        )?)
    } else if is_current_window_scope && mentioned_app.is_none() {
        // Fail closed when Current-window's focused window has unverifiable `(pid, start_time_ticks)` (`P0-04`)!
        Some(resolve_current_window_strict(&visible_windows)?)
    } else if is_explicit_named_target {
        if visible_windows
            .iter()
            .any(|w| w.app_name.eq_ignore_ascii_case(target_app))
        {
            Some(resolve_named_window_strict(target_app, &visible_windows)?)
        } else {
            None
        }
    } else if let Some(ref mentioned) = mentioned_app {
        if visible_windows
            .iter()
            .any(|w| w.app_name.eq_ignore_ascii_case(mentioned))
        {
            Some(resolve_named_window_strict(mentioned, &visible_windows)?)
        } else {
            None
        }
    } else {
        // `P0-F`: Preserve the exact verified `(owner_pid, start_time_ticks)` of `front_user_win`
        // directly instead of re-looking up by `app_name` (which could pick a different same-named PID)!
        front_user_bound.clone()
    };
    let receipt = creds.receipt();
    history_scope = HistoryScope::resolve(receipt, mode, target_app, bound.as_ref());

    // -------------------------------------------------------------------------
    // An explicit colour cue is reserved before reflex, fuzzy AX and model
    // routing. Once selected, ambiguity must not fall through to another plan.
    if mode == OperatingMode::Background
        && let Some(cue) = slipstream_ground::button::VisualCue::parse_request(trimmed)
    {
        let target = bound.as_ref().ok_or("Select one target application first.")?;
        let fence = turn_fence_ref.ok_or("A live background lease is required.")?;
        if !creds.system1_enabled {
            return Err("Local button matching is off. Use the control's name instead.".into());
        }
        report_progress(&progress, "Checking the button", "Verifying its colour and position");
        let check = || verify_turn_and_fence_active(
            &mac, orch, admission_gen, admission_epoch, turn_fence_ref,
        );
        let button_target::VerifiedButton { controls, index, norm_point, rechecked, post_controls } =
            button_target::resolve(&mac, target, cue, fence, check).await?;
        let selected = &controls[index];
        let action = match norm_point {
            Some((x, y)) => format!("click {x},{y}\n"),
            None => format!("click @{}\n", selected.id),
        };
        turn_cleanup_guard.armed = is_live_actuation;
        return dispatch_dsl_plan_opts_fenced(
            &mac, orch, admission_gen, admission_epoch,
            &action,
            format!("Dispatched a click to \"{}\" in {effective_scope_app}", selected.label),
            if rechecked { "Gear 1 · Visual button (rechecked)" } else { "Gear 1 · Visual button" },
            "Local window pixels and accessibility".into(),
            effective_scope_app, Some(target), mode, &controls, &[SystemOneSafetyScore::default()],
            false, turn_fence_ref, t0, post_controls,
        ).await;
    }

    // -------------------------------------------------------------------------
    // GEAR 0A (< 1 ms): Deterministic Single-Step Reflexes (Zero API calls)
    // -------------------------------------------------------------------------
    if let Some((dsl_line, human_summary)) = try_deterministic_reflex(trimmed) {
        report_progress(&progress, "Running action", &human_summary);
        turn_cleanup_guard.armed = is_live_actuation;
        return dispatch_dsl_plan(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            &dsl_line,
            human_summary,
            "Gear 0 · Reflex",
            "Local reflex".into(),
            if is_explicit_named_target {
                target_app
            } else {
                effective_scope_app
            },
            bound.as_ref(),
            mode,
            &[],
            &[],
            turn_fence_ref,
            t0,
        )
        .await;
    }

    // -------------------------------------------------------------------------
    // GEAR 0B (< 5 ms compile, ~180–280 ms live execution):
    // Deterministic Compound Computer-Use Workflows (Type, New Note, URL Navigate, Search)
    // -------------------------------------------------------------------------
    if let Some((workflow_app, dsl_script, summary)) =
        try_compound_computer_use_workflow(trimmed, effective_scope_app)
    {
        if (is_explicit_named_target || mode == OperatingMode::Background)
            && !workflow_app.is_empty()
            && !same_canonical_app(&workflow_app, effective_scope_app)
        {
            return Err(format!(
                "Target scope is locked to \"{effective_scope_app}\"; switch Target or Mode before acting on \"{workflow_app}\"."
            ));
        }
        if mode == OperatingMode::Background && dsl_contains_open_app(&dsl_script) {
            return Err(format!(
                "Background mode stays bound to \"{effective_scope_app}\" without switching foreground focus; switch to Move cursor to open \"{workflow_app}\"."
            ));
        }
        verify_turn_and_fence_active(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            turn_fence_ref,
        )?;
        let explicit_open_prefix = trimmed
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("open "))
            || trimmed
                .get(..10)
                .is_some_and(|p| p.eq_ignore_ascii_case("switch to "));
        if dsl_contains_open_app(&dsl_script) || explicit_open_prefix {
            slipstream_core::validate_and_canonicalize_app_target(&workflow_app)?;
        }
        turn_cleanup_guard.armed = is_live_actuation;
        let pure_open = dsl_is_pure_open_app(&dsl_script);
        // `P0-F`: Preserve the exact verified foreground `(owner_pid, start_time_ticks)` whenever
        // `workflow_app` matches `bound` (e.g. `type hello` with two running `Notes` processes!),
        // and fail closed via `resolve_named_window_strict` if switching to an ambiguous multi-PID app!
        let mut wf_bound = if mode == OperatingMode::Background
            || bound
                .as_ref()
                .is_some_and(|b| same_canonical_app(&b.app_name, &workflow_app))
        {
            bound.clone()
        } else if !slipstream_core::is_reserved_non_activatable_app_target(&workflow_app)
            && visible_windows
                .iter()
                .any(|w| same_canonical_app(&w.app_name, &workflow_app))
        {
            Some(resolve_named_window_strict(&workflow_app, &visible_windows)?)
        } else {
            None
        };
        let mut already_activated = pure_open;
        if !pure_open
            && mode == OperatingMode::Drive
            && !slipstream_core::is_reserved_non_activatable_app_target(&workflow_app)
        {
            let activated_id = mac
                .activate_bound_or_named_application_returning_identity(
                    wf_bound.as_ref(),
                    &workflow_app,
                    admission_epoch,
                    turn_fence_ref,
                )
                .await
                .map_err(|e| e.to_string())?;
            if wf_bound.is_none() {
                wf_bound = activated_id;
            }
            verify_turn_and_fence_active(
                &mac,
                orch,
                admission_gen,
                admission_epoch,
                turn_fence_ref,
            )?;
            already_activated = true;
        }
        if wf_bound.is_none()
            && !pure_open
            && mode == OperatingMode::Drive
            && !workflow_app.is_empty()
            && !is_generic_target_scope(&workflow_app)
        {
            let refreshed_wins = mac.list_visible_windows().await.unwrap_or(visible_windows);
            if mac.is_live_injection() || mac.has_synthetic_windows_override() {
                wf_bound = Some(resolve_named_window_strict(&workflow_app, &refreshed_wins)?);
            } else {
                wf_bound = resolve_bound_window(&workflow_app, &refreshed_wins);
            }
        }
        if wf_bound != bound && matches!(history_scope.as_deref(), Some(HistoryScope::Current(..))) {
            history_scope = None;
        }
        return dispatch_dsl_plan_opts_fenced(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            &dsl_script,
            summary,
            "Gear 1 · Local Workflow",
            "Local accelerator".into(),
            &workflow_app,
            wf_bound.as_ref(),
            mode,
            &[],
            &[],
            already_activated,
            turn_fence_ref,
            t0,
            None,
        )
        .await;
    }

    turn_cleanup_guard.armed = is_live_actuation;

    // -------------------------------------------------------------------------
    // Snapshot live macOS Accessibility controls via fast native AXUIElement C FFI
    // whenever the command might interact with a UI control (including click + type!)
    // -------------------------------------------------------------------------
    let observation_generation = mac.ax_worker_generation();
    let ax_elements = if mode == OperatingMode::Background
        && creds.system1_enabled
        && mac.is_live_injection()
        && direct_click_label(trimmed).is_some()
        && let Some(target) = bound.as_ref()
    {
        let active = || verify_turn_and_fence_active(
            &mac, orch, admission_gen, admission_epoch, turn_fence_ref,
        ).is_ok();
        mac.initial_button_controls(target, &active).await
            .map_err(|err| err.to_string())?
    } else {
        decision_controls(
            trimmed,
            mode,
            creds.system1_enabled,
            is_explicit_named_target,
            bound.is_some(),
            || mac.snapshot_accessibility(bound.as_ref()),
        ).await
    };

    // A literal button name on a verified window is already a complete local
    // instruction. Do not wait for a model to choose between that and a hotkey.
    if creds.system1_enabled
        && bound.is_some()
        && let Some(label) = direct_click_label(trimmed)
        && let Some(el) = exact_click_control(label, &ax_elements)?
    {
        verify_turn_and_fence_active(&mac, orch, admission_gen, admission_epoch, turn_fence_ref)?;
        report_progress(&progress, "Running action", "Checking the selected control");
        let target = bound.as_ref().ok_or("Select a target window first.")?;
        let window = visible_windows.iter().find(|w|
            w.owner_pid == target.pid && w.start_time_ticks == target.start_time_ticks
                && w.window_id == el.window_id
        );
        // Never reactivate a verified foreground target. If focus changes
        // during the turn, the final Drive checks must stop the click.
        let already_focused = mode == OperatingMode::Drive
            && window.is_some_and(|w| w.is_focused);
        if (mode == OperatingMode::Background || already_focused) && mac.is_live_injection() {
            let window = window.ok_or("The target window changed. No click was sent.")?;
            let display = mac.primary_display();
            let point = slipstream_core::verified_click_point(el, &ax_elements, &display)
                .ok_or("The control has no safe click position.")?;
            turn_fence_ref.and_then(|f| f.click_constraint())
                .ok_or("Cannot verify the click lease.")?
                .set(slipstream_core::ClickConstraint {
                    worker_generation: observation_generation,
                    window_id: window.window_id,
                    window_rect: window.rect,
                    point,
                    square: None,
                    display,
                    expires: Instant::now() + Duration::from_millis(300),
                }).map_err(|_| "The click lease already has a target.")?;
        }
        return dispatch_dsl_plan_opts_fenced(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            &format!("click @{}\n", el.id),
            format!("Dispatched a click to \"{}\" in {effective_scope_app}", el.label),
            "Gear 1 · Exact control",
            "Local accessibility".into(),
            effective_scope_app,
            bound.as_ref(),
            mode,
            &ax_elements,
            &[SystemOneSafetyScore::default()],
            already_focused,
            turn_fence_ref,
            t0,
            None,
        )
        .await;
    }

    let mut open_apps: Vec<String> = Vec::new();
    let mut seen_app_names: Vec<String> = Vec::new();
    for w in &visible_windows {
        if w.app_name.eq_ignore_ascii_case("Slipstream")
            || seen_app_names.iter().any(|s| s.eq_ignore_ascii_case(&w.app_name))
        {
            continue;
        }
        // Single-application privacy boundary (`SPEC.md:9`): in `Background` mode or when locked to
        // an explicit target application, NEVER expose foreign window names or titles!
        if mode == OperatingMode::Background || is_explicit_named_target {
            let matches_bound = match bound.as_ref() {
                Some(b) => w.owner_pid == b.pid,
                None => w.app_name.eq_ignore_ascii_case(effective_scope_app),
            };
            if !matches_bound {
                continue;
            }
        }
        seen_app_names.push(w.app_name.clone());
        if w.title != w.app_name && !w.title.is_empty() {
            open_apps.push(format!("{} (\"{}\")", w.app_name, w.title));
        } else {
            open_apps.push(w.app_name.clone());
        }
    }

    // -------------------------------------------------------------------------
    // GEAR 1A (~200–320 ms local Metal, zero screenshot, zero cloud wait):
    // Real JevK5-4B Single-Forward-Pass Decision Model (Routes, App Switch, AX Click, Click+Type)
    // -------------------------------------------------------------------------
    let control_entry = click_then_type(trimmed);
    let is_conversational_followup = conversation_followup(trimmed, history, history_scope.as_deref());
    // Never turn a deferred field entry into just a local click.
    let mut allow_local_match = control_entry.is_none();
    let sidecar = sidecar.filter(|_| creds.system1_enabled
        && !is_conversational_followup
        && (!requires_multistep_or_text_entry(trimmed) || control_entry.is_some()));
    if sidecar.is_some() {
        verify_turn_and_fence_active(&mac, orch, admission_gen, admission_epoch, turn_fence_ref)?;
    }
    if let Some(sc) = sidecar
        && let Some((decider, decider_label)) = wait_for_turn_request(
            resolve_turn_decider(control_entry.is_some(), &ax_elements, || sc.resolve_decider(creds)),
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            turn_fence_ref,
        )
        .await?
    {
        verify_turn_and_fence_active(&mac, orch, admission_gen, admission_epoch, turn_fence_ref)?;
        report_progress(
            &progress,
            "Fast check",
            format!("Checking {decider_label}"),
        );
        match try_jevk5_system1_turn(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            sc,
            &*decider,
            &decider_label,
            trimmed,
            effective_scope_app,
            is_explicit_named_target,
            bound.as_ref(),
            mode,
            &visible_windows,
            &open_apps,
            &ax_elements,
            turn_fence_ref,
            t0,
        )
        .await?
        {
            DecisionRoute::Handled(response) => return Ok(*response),
            DecisionRoute::Deferred => allow_local_match = false,
            DecisionRoute::Unavailable => {}
        }
    }
    // Stop can arrive during a failed lookup as well as a successful decision.
    // Do not start any fallback observation after the turn was cancelled.
    verify_turn_and_fence_active(&mac, orch, admission_gen, admission_epoch, turn_fence_ref)?;

    // -------------------------------------------------------------------------
    // GEAR 1B (< 5 ms fallback when JevK5 is disabled or still warming up):
    // FastLocalSystemOne Conformal AX Match
    // -------------------------------------------------------------------------
    if creds.system1_enabled
        && allow_local_match
        && is_direct_click_phrase(trimmed)
        && !ax_elements.is_empty()
    {
        let decider = FastLocalSystemOne::default();
        let options: Vec<String> = ax_elements.iter().map(|e| e.id.clone()).collect();
        if options.len() <= 52 {
            let obs = DecisionObservation {
                utterance: trimmed.to_string(),
                is_partial_speech: false,
                active_app: Some(effective_scope_app.to_string()),
                open_windows: open_apps.clone(),
                ax_candidates: ax_elements.clone(),
                frame_jpeg: None,
            };
            let q = vec![TypedQuestion {
                name: "target_ax".into(),
                instructions: "Select matching UI element or abstain".into(),
                kind: QuestionKind::Choice { options },
            }];
            if let Ok(ans) = decider.decide(&obs, &q).await
                && let Some(first) = ans.first()
                && !first.abstain
                && !first.unbound
                && let Some(matched_el) = ax_elements.iter().find(|e| e.id == first.top_choice)
            {
                let dsl = format!("click @{}\n", matched_el.id);
                let summary = format!("Clicked \"{}\" in {}", matched_el.label, effective_scope_app);
                let s1_scores = [SystemOneSafetyScore {
                    irreversible_risk_prob: 0.0,
                    target_confidence_prob: first.probability,
                    abstained: first.abstain,
                }];
                return dispatch_dsl_plan(
                    &mac,
                    orch,
                    admission_gen,
                    admission_epoch,
                    &dsl,
                    summary,
                    "Gear 1 · System-1 AX",
                    "Local accelerator".into(),
                    effective_scope_app,
                    bound.as_ref(),
                    mode,
                    &ax_elements,
                    &s1_scores,
                    turn_fence_ref,
                    t0,
                )
                .await;
            }
        }
    }

    // Keep deterministic local actions independent. A stale account flag
    // cannot authorize a planner request or its speculative application switch.
    creds.check_subscription_choice()?;

    // Speculative Head-Start (Skydive pattern): if the user explicitly asked to act inside a
    // named app ("in Notes...", "open Safari and...") in Drive mode, bring it forward BEFORE capture
    // ONLY when it is not already frontmost (`P1 Duplicate activation`)!
    let mut speculative_activated_app: Option<String> = None;
    let mut did_prefocus = false;
    let mut speculative_activated_bound: Option<BoundProcessIdentity> = None;
    let pre_focus_target: Option<String> = if is_explicit_named_target {
        Some(target_app.to_string())
    } else {
        mentioned_app.clone()
    };
    if mode == OperatingMode::Drive
        && let Some(ref named_app) = pre_focus_target
    {
        // `P0-F` + `P1`: Require ACTUAL keyboard focus (`w.is_focused` directly on `named_app`,
        // NEVER substituting the window underneath when Slipstream itself is key!) before treating
        // `named_app` as already activated!
        let actual_focused_win = visible_windows.iter().find(|w| w.is_focused);
        let already_front = bound.is_some()
            && actual_focused_win.is_some_and(|fw| {
                !fw.app_name.eq_ignore_ascii_case("Slipstream")
                    && same_canonical_app(&fw.app_name, named_app)
            });
        if already_front {
            speculative_activated_app = Some(named_app.clone());
            speculative_activated_bound = bound.clone();
        } else {
            verify_turn_and_fence_active(
                &mac,
                orch,
                admission_gen,
                admission_epoch,
                turn_fence_ref,
            )?;
            let spec_b = mac
                .activate_bound_or_named_application_returning_identity(
                    bound.as_ref(),
                    named_app,
                    admission_epoch,
                    turn_fence_ref,
                )
                .await
                .map_err(|e| e.to_string())?;
            verify_turn_and_fence_active(
                &mac,
                orch,
                admission_gen,
                admission_epoch,
                turn_fence_ref,
            )?;
            speculative_activated_app = Some(named_app.clone());
            speculative_activated_bound = spec_b.clone();
            did_prefocus = true;
            if let Some(sb) = spec_b {
                bound = Some(sb);
                history_scope = HistoryScope::resolve(receipt, mode, target_app, bound.as_ref());
            }
        }
    }

    // `P0-F`: When locked to an explicit named target application (`is_explicit_named_target`),
    // NEVER allow `capture_frame(None)` or `snapshot_accessibility(None)` to observe another
    // application or the whole screen! Fail closed whenever no verified bound window exists.
    if is_explicit_named_target
        && bound.is_none()
        && (mac.is_live_injection()
            || mac.has_synthetic_windows_override()
            || !visible_windows.is_empty())
    {
        return Err(format!(
            "Target application \"{target_app}\" has no open verifiable window; refusing unbound observation."
        ));
    }

    // -------------------------------------------------------------------------
    // GEAR 2 / 3: Capture 1080px Q72 Screen JPEG (+ parallel native AX snapshot)
    // -------------------------------------------------------------------------
    report_progress(
        &progress,
        "Looking at screen",
        format!("Capturing {effective_scope_app} and window controls"),
    );
    let allow_bound_or_whole_obs = !is_explicit_named_target || bound.is_some();
    let (frame_res, mut ax_elements) = if allow_bound_or_whole_obs {
        tokio::join!(
            mac.capture_frame(bound.as_ref()),
            planner_controls(ax_elements, pre_focus_target.is_some(), || {
                mac.snapshot_accessibility(bound.as_ref())
            })
        )
    } else {
        (
            Ok(slipstream_core::CapturedFrame {
                seq: 0,
                width: 0,
                height: 0,
                timestamp_ms: 0,
                jpeg_or_webp: Vec::new(),
                raw_rgba: None,
                owner_pid: None,
                self_overlay_excluded: true,
                captured_window_rect: None,
            }),
            Vec::new(),
        )
    };
    let mut frame = frame_res.map_err(|e| e.to_string())?;
    let mut has_real_frame = frame.jpeg_or_webp.len() > 256;

    // Use the EXACT window rectangle captured by `capture_frame` (`P1-03`), never a separate enumeration!
    let mut captured_win_rect = frame.captured_window_rect;
    let disp = mac.primary_display();
    let display_dims = (disp.rect.width.max(1), disp.rect.height.max(1));

    let context_target = if mode == OperatingMode::Background {
        bound.as_ref().map(|b| b.app_name.as_str()).unwrap_or(effective_scope_app)
    } else {
        target_app
    };
    let installed_matches: Vec<String> =
        if mode == OperatingMode::Drive && is_whole_screen(target_app) {
            slipstream_macos::match_installed_apps_for_prompt(trimmed, 6)
                .into_iter()
                .map(|app| app.prompt_label())
                .collect()
        } else {
            Vec::new()
        };
    let user_context = format_observation_context_with_installed(
        trimmed,
        context_target,
        &open_apps,
        &installed_matches,
        &ax_elements,
        has_real_frame,
        if has_real_frame {
            captured_win_rect.as_ref()
        } else {
            None
        },
        display_dims,
        history,
        history_scope.as_deref(),
    );

    verify_turn_and_fence_active(
        &mac,
        orch,
        admission_gen,
        admission_epoch,
        turn_fence_ref,
    )?;

    let active_model_label = describe_selected_model(creds);
    report_progress(
        &progress,
        "Thinking",
        if planner_history(history, history_scope.as_deref()).next().is_none() {
            format!("Asking {active_model_label} to plan next step")
        } else {
            format!("Asking {active_model_label} with conversation context")
        },
    );
    let budget_guard = admission.as_ref().map(|(mgr, _)| mgr.guards.as_ref());
    let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let request = query_system2_with_instructions_and_vision_receipt(
        creds,
        DSL_AGENT_INSTRUCTIONS,
        ModelContext {
            full: &user_context,
            saved_route: None,
            projected: None,
            budget_guard,
            enforce_idle_pause: false,
            history_thumbnails: &[],
            live_delta_tx: Some(&delta_tx),
        },
        has_real_frame.then_some(frame.jpeg_or_webp.as_slice()),
    );
    // Stream live SSE tokens for real-time progress feedback while keeping ALL desktop input
    // strictly gated behind post-reply `SafetyGate`, `has_interleaved_or_multi_app_switches`,
    // and `dispatch_dsl_plan_opts_fenced` verification (never injecting unvalidated mid-stream input).
    let (raw_model_reply, mut model_used, mut gear_label, used_image) = {
        let mut req_fut = std::pin::pin!(wait_for_turn_request(
            request,
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            turn_fence_ref,
        ));
        let mut saw_first_token = false;
        let mut delta_closed = false;
        loop {
            tokio::select! {
                res = &mut req_fut => break res??,
                maybe_chunk = delta_rx.recv(), if !delta_closed => {
                    match maybe_chunk {
                        Some(_) => {
                            if !saw_first_token {
                                saw_first_token = true;
                                report_progress(
                                    &progress,
                                    "Streaming",
                                    format!("Receiving live tokens from {active_model_label}"),
                                );
                            }
                        }
                        None => {
                            delta_closed = true;
                        }
                    }
                }
            }
        }
    };
    drop(delta_tx);

    verify_turn_and_fence_active(
        &mac,
        orch,
        admission_gen,
        admission_epoch,
        turn_fence_ref,
    )?;

    let (mut dsl_script, mut extracted_summary, mut apps_to_open) =
        extract_dsl_and_summary(&raw_model_reply, trimmed);
    let mut model_requested_continue = reply_requests_continuation(&raw_model_reply);
    if has_interleaved_or_multi_app_switches(&raw_model_reply) {
        return Err(
            "Refused multi-application or interleaved switch sequence in a single turn; run multi-app sequences step-by-step or via Mission mode."
                .into(),
        );
    }

    for app_target in &mut apps_to_open {
        *app_target = slipstream_core::validate_and_canonicalize_app_target(app_target)?;
    }

    if (is_explicit_named_target || mode == OperatingMode::Background)
        && let Some(cross_app) = apps_to_open
            .iter()
            .find(|a| !same_canonical_app(a, effective_scope_app))
    {
        return Err(if mode == OperatingMode::Background {
            format!(
                "Background mode stays bound to \"{effective_scope_app}\"; refused switch to \"{cross_app}\"."
            )
        } else {
            format!(
                "Target scope is locked to \"{effective_scope_app}\"; switch Target or Mode before acting on \"{cross_app}\"."
            )
        });
    }
    if mode == OperatingMode::Background && !apps_to_open.is_empty() {
        if dsl_script.trim().is_empty() {
            return Err(format!(
                "Background mode stays bound to \"{effective_scope_app}\" without activating or switching foreground application focus."
            ));
        }
        // Strip unexecuted `open_app` header in Background mode so `dsl_plan` only reports actions actually executed!
        apps_to_open.clear();
    }

    // Refresh live window focus snapshot AFTER awaiting System-2 planning (`P1 · Named-target activation`)
    // so keyboard focus drift during planning NEVER causes post-planner activation to be skipped or
    // pure `open_app` turns to report false live activation against stale pre-planner focus!
    let post_plan_windows = mac
        .list_visible_windows()
        .await
        .unwrap_or_else(|_| visible_windows.clone());
    let obs_hash = compute_turn_window_ax_hash(&visible_windows, &ax_elements);
    let switched_to_different_app = did_plan_switch_bound_app(&apps_to_open, bound.as_ref(), effective_scope_app);
    // A model can fall back to text even though capture succeeded. Validate
    // each selected plan using its own receipt and its own displayed controls.
    let check_plan = |script: &str, used_image: bool, controls: &[AxElement], window| {
        if is_live_actuation && mac.is_live_injection() && !used_image {
            crate::mission::PlannerView::single_turn(display_dims, window)
                .check_text_only_turn(script, controls, mode)?;
        }
        Ok::<(), String>(())
    };
    if !switched_to_different_app {
        check_plan(
            &dsl_script,
            has_real_frame && used_image,
            &ax_elements,
            captured_win_rect.filter(|_| has_real_frame),
        )?;
    }
    if switched_to_different_app && matches!(history_scope.as_deref(), Some(HistoryScope::Current(..))) {
        history_scope = None;
    }
    let mut switched_dest_app: Option<String> = None;
    let mut already_activated = post_plan_windows
        .iter()
        .find(|w| w.is_focused)
        .is_some_and(|fw| {
            !fw.app_name.eq_ignore_ascii_case("Slipstream")
                && same_canonical_app(&fw.app_name, effective_scope_app)
                && bound.as_ref().is_none_or(|b| {
                    !same_canonical_app(&b.app_name, effective_scope_app)
                        || (fw.owner_pid == b.pid && fw.start_time_ticks == b.start_time_ticks)
                })
        });

    if mode == OperatingMode::Drive && !apps_to_open.is_empty() {
        report_progress(
            &progress,
            "Switching app",
            format!("Bringing {} to the front", apps_to_open.join(", ")),
        );
        if switched_to_different_app {
            switched_dest_app = apps_to_open.last().cloned();
        }
        let mut pending_open_sigs: Vec<Option<ActionSignature>> = Vec::new();
        if dsl_script.trim().is_empty() {
            // Pure `open_app` turn: check `NoOpLoopBreaker` BEFORE activation and record ONLY AFTER
            // activation AND current keyboard focus verification succeed (`P1 · No-op recovery`)!
            for app_name in &apps_to_open {
                let sig = ActionSignature::from_command(
                    &DslCommand::OpenApp {
                        name: app_name.clone(),
                    },
                    None,
                );
                orch.check_action_signature(sig.as_ref(), obs_hash)
                    .map_err(|e| e.to_string())?;
                pending_open_sigs.push(sig);
            }
        }
        let activated_last_bound = activate_extracted_apps_once_returning_identity(
            &mac,
            orch,
            &apps_to_open,
            switched_to_different_app,
            &post_plan_windows,
            speculative_activated_app.as_deref(),
            speculative_activated_bound.as_ref(),
            admission_gen,
            admission_epoch,
            turn_fence_ref,
        )
        .await?;
        if let Some(expected_app) = apps_to_open.last()
            && (mac.is_live_injection() || mac.simulates_focus_on_activate_for_test())
        {
            let after_act_wins = mac.list_visible_windows().await.unwrap_or_default();
            let focus_verified = after_act_wins
                .iter()
                .find(|w| w.is_focused)
                .is_some_and(|fw| {
                    !fw.app_name.eq_ignore_ascii_case("Slipstream")
                        && same_app_or_installed_alias(&fw.app_name, expected_app)
                        && activated_last_bound.as_ref().is_none_or(|ab| {
                            fw.owner_pid == ab.pid && fw.start_time_ticks == ab.start_time_ticks
                        })
                });
            if !focus_verified {
                return Err(format!(
                    "Target application \"{expected_app}\" did not acquire keyboard focus after activation (fail-closed)."
                ));
            }
        }
        for sig in pending_open_sigs {
            orch.record_action_signature(sig, obs_hash);
        }
        already_activated = true;
        // `P0-F`: Preserve and verify the EXACT `(pid, start_time_ticks)` returned during
        // activation (`activated_last_bound`) rather than re-resolving by application name!
        if switched_to_different_app || bound.is_none() {
            if let Some(ab) = activated_last_bound {
                mac.verify_bound_window_rect(&ab)
                    .map_err(|e| e.to_string())?;
                bound = Some(ab);
            } else if !dsl_script.trim().is_empty()
                && (mac.is_live_injection() || mac.has_synthetic_windows_override())
            {
                return Err(
                    "Application launch did not yield a verified process identity; refusing queued post-switch input."
                        .into(),
                );
            }
        } else if let Some(ref obs_b) = bound {
            mac.verify_bound_window_rect(obs_b)
                .map_err(|e| e.to_string())?;
        }
    }

    // `P1-03` + `P0-F`: If the planner switched to a DIFFERENT application AND emitted pointer/element
    // actions planned before observing that application, take a fresh observation of the newly activated app
    // and replan once against the new app's actual screenshot & AX tree (preserving the exact activated
    // `(pid, start_time_ticks)` in `bound` and failing closed on ANY second app switch)!
    if switched_to_different_app && dsl_contains_pointer_or_element_actions(&dsl_script) {
        if mode != OperatingMode::Drive {
            return Err(
                "Refused stale pre-switch pointer coordinates without active application observation."
                    .into(),
            );
        }
        let dest_app = apps_to_open
            .last()
            .cloned()
            .unwrap_or_else(|| effective_scope_app.to_string());
        if let Some(ref ab) = bound {
            mac.verify_bound_window_rect(ab)
                .map_err(|e| e.to_string())?;
        } else if mac.is_live_injection() || mac.has_synthetic_windows_override() {
            return Err(
                "Switched application lacks verified process identity; refusing post-switch pointer replan."
                    .into(),
            );
        }
        let (re_frame_res, re_ax_res) = tokio::join!(
            mac.capture_frame(bound.as_ref()),
            mac.snapshot_accessibility(bound.as_ref())
        );
        frame = re_frame_res.map_err(|e| e.to_string())?;
        ax_elements = re_ax_res.unwrap_or_default();
        has_real_frame = frame.jpeg_or_webp.len() > 256;
        captured_win_rect = frame.captured_window_rect;
            let re_ctx = format_observation_context(
            trimmed,
            &dest_app,
            std::slice::from_ref(&dest_app),
            &ax_elements,
            has_real_frame,
            if has_real_frame {
                captured_win_rect.as_ref()
            } else {
                None
            },
            display_dims,
            // A cross-app replan cannot inherit a private conversation
            // from either the original app or the newly opened app.
            &[],
            None,
        );
        verify_turn_and_fence_active(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            turn_fence_ref,
        )?;
        report_progress(
            &progress,
            "Re-checking screen",
            format!("Planning actions inside {dest_app}"),
        );
        let request = query_system2_with_instructions_and_vision_receipt(
            creds,
            DSL_AGENT_INSTRUCTIONS,
            ModelContext {
                full: &re_ctx,
                saved_route: None,
                projected: None,
                budget_guard,
                enforce_idle_pause: false,
                history_thumbnails: &[],
                live_delta_tx: None,
            },
            has_real_frame.then_some(frame.jpeg_or_webp.as_slice()),
        );
        let (re_reply, re_model, re_gear, re_used_image) = wait_for_turn_request(
            request, &mac, orch, admission_gen, admission_epoch, turn_fence_ref,
        )
        .await??;
        verify_turn_and_fence_active(
            &mac,
            orch,
            admission_gen,
            admission_epoch,
            turn_fence_ref,
        )?;
        let (re_dsl, re_sum, mut re_apps) = extract_dsl_and_summary(&re_reply, trimmed);
        model_requested_continue |= reply_requests_continuation(&re_reply);
        for app_target in &mut re_apps {
            *app_target = slipstream_core::validate_and_canonicalize_app_target(app_target)?;
        }
        if has_interleaved_or_multi_app_switches(&re_reply)
            || did_plan_switch_bound_app(&re_apps, bound.as_ref(), &dest_app)
        {
            return Err(
                "Refused consecutive application switch during single-turn replanning without settled observation."
                    .into(),
            );
        }
        check_plan(
            &re_dsl,
            has_real_frame && re_used_image,
            &ax_elements,
            captured_win_rect.filter(|_| has_real_frame),
        )?;
        dsl_script = re_dsl;
        extracted_summary = re_sum;
        apps_to_open = re_apps;
        model_used = re_model;
        gear_label = re_gear;

        // `P1 · Post-switch replanning focus drift`: Refresh actual keyboard focus AFTER the second
        // planner wait! If the second planner emitted a pure `open_app` (or if focus drifted away from
        // `dest_app` during the second planner wait), enforce `NoOpLoopBreaker`, re-activate `dest_app`,
        // verify actual keyboard focus, and record the signature before returning!
        let post_replan_windows = mac.list_visible_windows().await.unwrap_or_default();
        let replan_obs_hash = compute_turn_window_ax_hash(&post_replan_windows, &ax_elements);
        already_activated = post_replan_windows
            .iter()
            .find(|w| w.is_focused)
            .is_some_and(|fw| {
                !fw.app_name.eq_ignore_ascii_case("Slipstream")
                    && same_canonical_app(&fw.app_name, &dest_app)
                    && bound.as_ref().is_none_or(|b| {
                        fw.owner_pid == b.pid && fw.start_time_ticks == b.start_time_ticks
                    })
            });
        if mode == OperatingMode::Drive && !apps_to_open.is_empty() {
            let mut replan_open_sigs: Vec<Option<ActionSignature>> = Vec::new();
            if dsl_script.trim().is_empty() {
                for app_name in &apps_to_open {
                    let sig = ActionSignature::from_command(
                        &DslCommand::OpenApp {
                            name: app_name.clone(),
                        },
                        None,
                    );
                    orch.check_action_signature(sig.as_ref(), replan_obs_hash)
                        .map_err(|e| e.to_string())?;
                    replan_open_sigs.push(sig);
                }
            }
            let re_act_bound = activate_extracted_apps_once_returning_identity(
                &mac,
                orch,
                &apps_to_open,
                false,
                &post_replan_windows,
                None,
                bound.as_ref(),
                admission_gen,
                admission_epoch,
                turn_fence_ref,
            )
            .await?;
            if let Some(expected_app) = apps_to_open.last()
                && (mac.is_live_injection() || mac.simulates_focus_on_activate_for_test())
            {
                let after_re_wins = mac.list_visible_windows().await.unwrap_or_default();
                let focus_ok = after_re_wins
                    .iter()
                    .find(|w| w.is_focused)
                    .is_some_and(|fw| {
                        !fw.app_name.eq_ignore_ascii_case("Slipstream")
                            && same_canonical_app(&fw.app_name, expected_app)
                            && re_act_bound.as_ref().is_none_or(|ab| {
                                fw.owner_pid == ab.pid && fw.start_time_ticks == ab.start_time_ticks
                            })
                    });
                if !focus_ok {
                    return Err(format!(
                        "Target application \"{expected_app}\" did not acquire keyboard focus after post-replan activation (fail-closed)."
                    ));
                }
            }
            for sig in replan_open_sigs {
                orch.record_action_signature(sig, replan_obs_hash);
            }
            already_activated = true;
            if let Some(ab) = re_act_bound {
                mac.verify_bound_window_rect(&ab)
                    .map_err(|e| e.to_string())?;
                bound = Some(ab);
            }
        }
    }

    if dsl_script.trim().is_empty() {
        verify_turn_and_fence_active(&mac, orch, admission_gen, admission_epoch, turn_fence_ref)?;
        // Keep permission guidance independent of actions already taken.
        let needs_permission = if apps_to_open.is_empty()
            && !has_real_frame
            && !mac.probe_permissions().screen_capture_granted
        {
            Some("screen".into())
        } else {
            None
        };
        // A summary-only answer may follow a successful focus change. Keep
        // actual switches in order, without counting an already-focused app.
        for name in [switched_dest_app, speculative_activated_app.filter(|_| did_prefocus)]
            .into_iter()
            .flatten()
        {
            if !apps_to_open.first().is_some_and(|app| same_canonical_app(app, &name)) {
                apps_to_open.insert(0, name);
            }
        }
        let plan: Vec<String> = apps_to_open
            .iter()
            .map(|a| format!("open_app \"{a}\""))
            .collect();
        let opened_app_only_for_larger_goal = mode == OperatingMode::Drive
            && !apps_to_open.is_empty()
            && !is_pure_open_app_prompt(trimmed);
        let has_no_missing_permission = needs_permission.is_none();
        return Ok(AgentTurnResponse {
            history_scope: None,
            summary: if mode == OperatingMode::Guide || mode == OperatingMode::DryRun {
                format!("Preview — {extracted_summary}")
            } else {
                extracted_summary
            },
            dsl_plan: plan,
            gear_used: gear_label,
            model_used,
            plan_status: (!is_live_actuation).then_some(PlanStatus::Preview),
            executed_live: mode == OperatingMode::Drive && !apps_to_open.is_empty(),
            needs_permission,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            telemetry: TelemetryStages::default(),
            needs_mission_continuation: mode == OperatingMode::Drive
                && has_no_missing_permission
                && (model_requested_continue || opened_app_only_for_larger_goal),
            has_teardown_warning: false,
        });
    }

    let (final_target_app, matching_bound) = resolve_post_replan_target_and_bound(
        &apps_to_open,
        switched_dest_app.as_deref(),
        is_explicit_named_target,
        target_app,
        effective_scope_app,
        bound.as_ref(),
    );

    // Unproject window-cropped screenshot `0..1000` coordinates back to full-display `0..1000`
    // coordinates (`P1-03`) using `frame.captured_window_rect` whenever the plan stays within the
    // captured window (even if the planner redundantly emitted `open_app "Notes"` while bound to Notes)!
    let stays_in_captured_app = !did_plan_switch_bound_app(
        &apps_to_open,
        bound.as_ref(),
        bound
            .as_ref()
            .map(|b| b.app_name.as_str())
            .unwrap_or(effective_scope_app),
    );
    let projected_dsl = if has_real_frame
        && stays_in_captured_app
        && let Some(ref wrect) = captured_win_rect
    {
        let frame_dims = (frame.width.max(1), frame.height.max(1));
        let mut unproj_lines = Vec::new();
        for raw_line in dsl_script.lines() {
            let t = raw_line.trim();
            if t.is_empty() {
                continue;
            }
            let (mapped, _, _) = crate::mission::unproject_dsl_preserving_ax(
                t,
                None,
                frame_dims,
                Some(wrect),
                display_dims,
                &ax_elements,
            )?;
            unproj_lines.push(mapped);
        }
        format!("{}\n", unproj_lines.join("\n"))
    } else {
        dsl_script
    };

    let step_lines: Vec<&str> = projected_dsl
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if !step_lines.is_empty() {
        let preview = step_lines
            .iter()
            .take(2)
            .copied()
            .collect::<Vec<_>>()
            .join(" · ");
        report_progress(
            &progress,
            if mode == OperatingMode::Guide || mode == OperatingMode::DryRun {
                "Preparing preview"
            } else {
                "Running actions"
            },
            format!(
                "{} step{}: {}",
                step_lines.len(),
                if step_lines.len() == 1 { "" } else { "s" },
                preview
            ),
        );
    }

    let mut dispatched = dispatch_dsl_plan_opts_fenced(
        &mac,
        orch,
        admission_gen,
        admission_epoch,
        &projected_dsl,
        extracted_summary,
        &gear_label,
        model_used,
        final_target_app,
        matching_bound,
        mode,
        &ax_elements,
        &[],
        already_activated,
        turn_fence_ref,
        t0,
        None,
    )
    .await?;
    if mode == OperatingMode::Drive
        && model_requested_continue
        && dispatched.plan_status.is_none()
        && dispatched.needs_permission.is_none()
    {
        dispatched.needs_mission_continuation = true;
    }
    Ok(dispatched)
    }
    .await;
    let mut teardown_notes: Vec<String> = Vec::new();
    if turn_cleanup_guard.armed
        && !mac.has_active_mission_hardware_fence()
        && mac.has_local_held_inputs_fast()
    {
        let rel_rep = mac.release_all_fenced_with_kind(false, turn_fence_ref);
        turn_cleanup_guard.armed = false;
        if crate::mission::release_warning_present(&rel_rep.message)
            && !rel_rep.message.contains("Skipped stale-worker OS release")
        {
            teardown_notes.push(rel_rep.message);
        }
    }
    drop(turn_cleanup_guard);
    let explicit_teardown_err = turn_fence
        .as_ref()
        .and_then(|f| f.finish_ephemeral_turn_lease_explicit().err());
    drop(turn_fence);
    if let Some(te) = explicit_teardown_err
        && !teardown_notes
            .iter()
            .any(|existing| existing.contains(&te) || te.contains(existing))
    {
        teardown_notes.push(te);
    }
    if let Some(w) = mac.drain_owner_release_warnings()
        && !teardown_notes
            .iter()
            .any(|existing| existing.contains(&w) || w.contains(existing))
    {
        teardown_notes.push(w);
    }
    let combined_teardown = if teardown_notes.is_empty() {
        None
    } else {
        Some(teardown_notes.join(" — "))
    };
    match turn_outcome {
        Ok(mut resp) => {
            // A switch can combine observations of two apps. Never assign
            // that exchange to either app's current-window history.
            let switched = matches!(history_scope.as_deref(), Some(HistoryScope::Current(..)))
                && resp.dsl_plan.iter().any(|line| dsl_contains_open_app(line));
            if !switched && resp.plan_status != Some(PlanStatus::Stopped) {
                resp.history_scope = history_scope;
            }
            if let Some(teardown_warn) = combined_teardown {
                resp.has_teardown_warning = true;
                resp.needs_mission_continuation = false;
                if !resp.summary.contains(&teardown_warn) {
                    resp.summary = format!("{} — {teardown_warn}", resp.summary);
                }
            }
            Ok(resp)
        }
        Err(err) => {
            if let Some(teardown_warn) = combined_teardown
                && !err.contains(&teardown_warn)
            {
                Err(format!("{err} — {teardown_warn}"))
            } else {
                Err(err)
            }
        }
    }
}

pub(crate) fn resolve_post_replan_target_and_bound<'a>(
    apps_to_open: &'a [String],
    switched_dest_app: Option<&'a str>,
    is_explicit_named_target: bool,
    target_app: &'a str,
    effective_scope_app: &'a str,
    bound: Option<&'a BoundProcessIdentity>,
) -> (&'a str, Option<&'a BoundProcessIdentity>) {
    let final_target_app = if is_explicit_named_target {
        target_app
    } else {
        apps_to_open
            .last()
            .map(String::as_str)
            .or(switched_dest_app)
            .unwrap_or(effective_scope_app)
    };
    let matching_bound = bound.filter(|b| {
        is_generic_target_scope(final_target_app)
            || same_canonical_app(&b.app_name, final_target_app)
    });
    (final_target_app, matching_bound)
}

fn is_generic_target_scope(target_app: &str) -> bool {
    let norm = slipstream_core::normalize_app_target_argument(target_app);
    norm.eq_ignore_ascii_case("Whole screen")
        || norm.eq_ignore_ascii_case("Entire screen")
        || norm.eq_ignore_ascii_case("Full screen")
        || norm.eq_ignore_ascii_case("Current window")
        || norm.eq_ignore_ascii_case("Active window")
}

fn same_canonical_app(a: &str, b: &str) -> bool {
    canonicalize_app_name_for_signature(a) == canonicalize_app_name_for_signature(b)
}

fn same_app_or_installed_alias(a: &str, b: &str) -> bool {
    if same_canonical_app(a, b) {
        return true;
    }
    let ca = canonicalize_app_name_for_signature(a);
    let cb = canonicalize_app_name_for_signature(b);
    if let Some(entry) = slipstream_macos::resolve_installed_app(b)
        && entry.matches_canonical(&ca)
    {
        return true;
    }
    if let Some(entry) = slipstream_macos::resolve_installed_app(a)
        && entry.matches_canonical(&cb)
    {
        return true;
    }
    false
}

pub(crate) fn did_plan_switch_bound_app(
    apps_to_open: &[String],
    bound: Option<&BoundProcessIdentity>,
    fallback_app: &str,
) -> bool {
    if apps_to_open.is_empty() {
        return false;
    }
    let baseline = bound.map(|b| b.app_name.as_str()).unwrap_or(fallback_app);
    if is_generic_target_scope(baseline) {
        return true;
    }
    apps_to_open
        .iter()
        .any(|requested| !same_canonical_app(requested, baseline))
}

pub(crate) fn dsl_contains_pointer_or_element_actions(dsl_script: &str) -> bool {
    let mut parser = IncrementalDslParser::new(2000.0);
    for line in dsl_script.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(cmd) = parser.parse_and_track_line(t)
            && matches!(
                cmd,
                DslCommand::Click { .. }
                    | DslCommand::DoubleClick { .. }
                    | DslCommand::RightClick { .. }
                    | DslCommand::Move { .. }
                    | DslCommand::Drag { .. }
            )
        {
            return true;
        }
    }
    false
}

pub(crate) fn dsl_contains_open_app(dsl_script: &str) -> bool {
    let mut parser = IncrementalDslParser::new(2000.0);
    for line in dsl_script.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(DslCommand::OpenApp { .. }) = parser.parse_and_track_line(t) {
            return true;
        }
    }
    false
}

pub(crate) fn dsl_is_pure_open_app(dsl_script: &str) -> bool {
    let mut parser = IncrementalDslParser::new(2000.0);
    let mut saw_open = false;
    for line in dsl_script.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match parser.parse_and_track_line(t) {
            Ok(DslCommand::OpenApp { .. }) => saw_open = true,
            _ => return false,
        }
    }
    saw_open
}

fn compute_turn_window_ax_hash(windows: &[WindowSummary], ax_elements: &[AxElement]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for w in windows.iter().take(12) {
        h.update(w.window_id.to_le_bytes());
        h.update(w.owner_pid.to_le_bytes());
        h.update(w.app_name.as_bytes());
        h.update([u8::from(w.is_focused)]);
    }
    for el in ax_elements.iter().take(24) {
        h.update(el.id.as_bytes());
        h.update(el.label.as_bytes());
    }
    let out = h.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Selects a non-Slipstream target window ONLY when focus is verified (`w.is_focused` directly on
/// that application, OR `w.is_focused` on Slipstream's window/floating bar directly above it).
/// Returns `None` whenever foreground PID discovery failed or belongs to a filtered system panel (`P0-F`)!
pub(crate) fn resolve_verified_front_user_window(
    windows: &[slipstream_core::WindowSummary],
) -> Option<&slipstream_core::WindowSummary> {
    if let Some(focused_target) = windows
        .iter()
        .find(|w| w.is_focused && !w.app_name.eq_ignore_ascii_case("Slipstream"))
    {
        return Some(focused_target);
    }
    let slipstream_is_focused = windows
        .iter()
        .any(|w| w.is_focused && w.app_name.eq_ignore_ascii_case("Slipstream"));
    if slipstream_is_focused {
        windows
            .iter()
            .find(|w| !w.app_name.eq_ignore_ascii_case("Slipstream"))
    } else {
        None
    }
}

/// Fail-closed Current-window resolver (`P0-04` + `P0-G`):
/// - Selects an explicitly focused non-Slipstream target window (`w.is_focused`),
/// - Falls back to the topmost non-Slipstream window ONLY when Slipstream itself is verified as
///   owning keyboard focus (`w.is_focused && Slipstream`), and
/// - Fails closed whenever foreground identity is unavailable or belongs to a filtered/nonzero-layer
///   process (`!windows.iter().any(|w| w.is_focused)`), NEVER substituting an unrelated background app!
pub(crate) fn resolve_current_window_strict(
    windows: &[slipstream_core::WindowSummary],
) -> Result<BoundProcessIdentity, String> {
    let slipstream_is_focused = windows
        .iter()
        .any(|w| w.is_focused && w.app_name.eq_ignore_ascii_case("Slipstream"));
    let candidate = if let Some(focused_target) = windows
        .iter()
        .find(|w| w.is_focused && !w.app_name.eq_ignore_ascii_case("Slipstream"))
    {
        focused_target
    } else if slipstream_is_focused {
        windows
            .iter()
            .find(|w| !w.app_name.eq_ignore_ascii_case("Slipstream"))
            .ok_or_else(|| {
                "No target application window is open underneath Slipstream".to_string()
            })?
    } else {
        return Err(
            "Foreground application has no verifiable target window in Current window scope (fail-closed)"
                .to_string(),
        );
    };
    if candidate.owner_pid == 0 || candidate.start_time_ticks == 0 {
        return Err(format!(
            "Focused application \"{}\" lacks verified process identity (fail-closed)",
            candidate.app_name
        ));
    }
    Ok(BoundProcessIdentity {
        pid: candidate.owner_pid,
        start_time_ticks: candidate.start_time_ticks,
        app_name: candidate.app_name.clone(),
        bundle_or_exe: candidate.app_name.clone(),
    })
}

/// Finalizes CLI `drive` hold release & warning propagation (`P0-I` + `P1 · Lost release warnings`):
/// executes `emergency_release_all`, drains retained skipped-release & allocation-failure warnings,
/// surfaces any skipped-release warning to the caller, and returns `Err` (leaving unreleased holds
/// durably recorded in `PersistentHoldStore`) if any OS release event allocation failed!
#[cfg(test)]
pub(crate) async fn finalize_cli_drive_cleanup(
    backend: &slipstream_macos::MacOsBackend,
) -> Result<Option<String>, String> {
    finalize_cli_drive_cleanup_fenced(backend, None).await
}

pub(crate) async fn finalize_cli_drive_cleanup_fenced(
    backend: &slipstream_macos::MacOsBackend,
    fence: Option<&dyn slipstream_core::ActuationFence>,
) -> Result<Option<String>, String> {
    let release_rep = if let Some(f) = fence {
        backend.release_all_fenced_with_kind(false, Some(f))
    } else {
        slipstream_core::PlatformBackend::emergency_release_all(backend).await
    };
    if release_rep
        .message
        .contains("Skipped stale-worker OS release")
    {
        return Ok(None);
    }
    let drained_warn = backend.drain_owner_release_warnings();
    let mut combined: Option<String> = None;
    for msg_opt in [Some(release_rep.message.as_str()), drained_warn.as_deref()] {
        if let Some(m) = msg_opt
            && crate::mission::release_warning_present(m)
        {
            match combined.as_mut() {
                Some(existing) => {
                    if !existing.contains(m) {
                        existing.push_str(" — ");
                        existing.push_str(m);
                    }
                }
                None => combined = Some(m.to_string()),
            }
        }
    }
    if let Some(ref warn) = combined
        && warn.contains("Failed to allocate OS release event")
    {
        return Err(warn.clone());
    }
    Ok(combined)
}

pub(crate) fn combine_cli_run_and_cleanup_result<T, E: std::fmt::Display>(
    run_res: Result<T, E>,
    cleanup_res: Result<Option<String>, String>,
) -> Result<(T, Option<String>), String> {
    match (run_res, cleanup_res) {
        (Ok(val), Ok(cleanup_warn)) => Ok((val, cleanup_warn)),
        (Err(run_err), Err(clean_err)) => Err(format!(
            "{run_err} — physical input release also failed: {clean_err}"
        )),
        (Ok(_), Err(clean_err)) => Err(clean_err),
        (Err(run_err), Ok(Some(warn))) => Err(format!("{run_err} — {warn}")),
        (Err(run_err), Ok(None)) => Err(run_err.to_string()),
    }
}

pub(crate) fn resolve_named_window_strict(
    target_app: &str,
    windows: &[slipstream_core::WindowSummary],
) -> Result<BoundProcessIdentity, String> {
    let matches: Vec<&slipstream_core::WindowSummary> = windows
        .iter()
        .filter(|w| w.app_name.eq_ignore_ascii_case(target_app))
        .collect();
    if matches.is_empty() {
        return Err(format!(
            "Bound target application \"{target_app}\" is not currently open"
        ));
    }
    // `P0-F`: If multiple distinct processes share `target_app` (`(owner_pid, start_time_ticks)`),
    // select the explicitly focused one if unique; otherwise fail closed rather than guessing PID[0]!
    let candidate = if let Some(&focused_match) = matches.iter().find(|w| w.is_focused) {
        focused_match
    } else {
        let first = matches[0];
        let has_distinct_second_pid = matches[1..].iter().any(|w| {
            (w.owner_pid, w.start_time_ticks) != (first.owner_pid, first.start_time_ticks)
        });
        if has_distinct_second_pid {
            return Err(format!(
                "Ambiguous target application \"{target_app}\" matches multiple running processes; focus the intended window first (fail-closed)"
            ));
        }
        first
    };
    if candidate.owner_pid == 0 || candidate.start_time_ticks == 0 {
        return Err(format!(
            "Target application \"{}\" lacks verified process identity (fail-closed)",
            candidate.app_name
        ));
    }
    Ok(BoundProcessIdentity {
        pid: candidate.owner_pid,
        start_time_ticks: candidate.start_time_ticks,
        app_name: candidate.app_name.clone(),
        bundle_or_exe: candidate.app_name.clone(),
    })
}

pub(crate) async fn resolve_live_bound_for_clarification(
    mac: &MacOsBackend,
    mode: OperatingMode,
    target_app: &str,
) -> Option<BoundProcessIdentity> {
    if is_whole_screen(target_app) {
        return None;
    }
    let windows = if mode == OperatingMode::Background && !is_generic_target_scope(target_app) {
        mac.background_windows(Some(target_app))
    } else {
        mac.list_visible_windows().await.unwrap_or_default()
    };
    if mode == OperatingMode::Background {
        resolve_background_bound_strict(target_app, None, &windows).ok()
    } else if is_generic_target_scope(target_app) {
        resolve_current_window_strict(&windows).ok()
    } else {
        resolve_named_window_strict(target_app, &windows).ok()
    }
}

fn resolve_bound_window(
    target_app: &str,
    windows: &[slipstream_core::WindowSummary],
) -> Option<BoundProcessIdentity> {
    if target_app.eq_ignore_ascii_case("Whole screen") {
        // Whole-computer scope: do not pin clicks to a single window PID
        return None;
    }
    if target_app.eq_ignore_ascii_case("Current window")
        || target_app.eq_ignore_ascii_case("Active window")
    {
        return resolve_current_window_strict(windows).ok();
    }
    resolve_named_window_strict(target_app, windows).ok()
}

/// Fail-closed Background target resolver (`SPEC.md:9`, `P0-04`): NEVER falls back to an unrelated
/// open application when a named destination or focused window lacks verified `(pid, start_time_ticks)`,
/// and verifies any provided binding is still live with identical `(pid, start_time_ticks)`.
pub(crate) fn resolve_background_bound_strict(
    target_app: &str,
    provided_bound: Option<&BoundProcessIdentity>,
    windows: &[slipstream_core::WindowSummary],
) -> Result<BoundProcessIdentity, String> {
    if let Some(b) = provided_bound {
        if b.pid == 0 || b.start_time_ticks == 0 {
            return Err(format!(
                "Bound target application \"{}\" lacks verified process identity (fail-closed)",
                b.app_name
            ));
        }
        if !is_generic_target_scope(target_app) && !b.app_name.eq_ignore_ascii_case(target_app) {
            return Err(format!(
                "Bound target \"{}\" does not match requested scope \"{target_app}\"",
                b.app_name
            ));
        }
        let still_alive = windows
            .iter()
            .any(|w| w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks);
        if !still_alive {
            return Err(format!(
                "Bound target application \"{}\" (pid {}) exited or restarted (fail-closed)",
                b.app_name, b.pid
            ));
        }
        return Ok(b.clone());
    }
    if is_generic_target_scope(target_app) {
        return resolve_current_window_strict(windows);
    }
    resolve_named_window_strict(target_app, windows)
}

pub(crate) fn is_direct_click_phrase(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    (low.starts_with("click ") || low.starts_with("press ") || low.starts_with("tap "))
        && !low.contains(" and ")
        && !low.contains(" then ")
}

pub(crate) fn direct_click_label(text: &str) -> Option<&str> {
    let (verb, label) = text.split_once(' ')?;
    if !(verb.eq_ignore_ascii_case("click") || verb.eq_ignore_ascii_case("tap"))
        || !is_direct_click_phrase(text)
        || text.contains(['\n', '\r', '?', ';'])
    {
        return None;
    }
    let label = label.trim();
    let label = label
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(label);
    (!label.is_empty() && !label.contains('"')).then_some(label)
}

/// Inspect the whole available snapshot before ranking or truncation. A disabled
/// duplicate, overlapping control or missing geometry cannot be resolved by order.
pub(crate) fn exact_click_control<'a>(
    label: &str,
    controls: &'a [AxElement],
) -> Result<Option<&'a AxElement>, String> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() >= 72 || label.contains(['[', ']', '\n', '\r']) {
        return Ok(None);
    }
    let mut candidates = controls
        .iter()
        .filter(|e| e.label.trim().eq_ignore_ascii_case(label));
    let Some(el) = candidates.next() else {
        return Ok(None);
    };
    if el.window_id == 0 {
        return Err("The window controls could not be fully verified.".into());
    }
    if candidates.next().is_some() || !el.is_enabled || el.is_password {
        return Err("The requested control is disabled, protected or ambiguous.".into());
    }
    if !matches!(
        el.role.to_ascii_lowercase().as_str(),
        "button"
            | "axbutton"
            | "tab"
            | "axtab"
            | "link"
            | "axlink"
            | "checkbox"
            | "axcheckbox"
            | "radiobutton"
            | "axradiobutton"
            | "menuitem"
            | "axmenuitem"
    ) || el.id.is_empty()
        || !el
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || el.rect_px.width == 0
        || el.rect_px.height == 0
        || !(1..1000).contains(&el.norm_center.0)
        || !(1..1000).contains(&el.norm_center.1)
    {
        return Ok(None);
    }
    let (x, y) = el.rect_px.center();
    if controls.iter().any(|other| {
        !std::ptr::eq(el, other)
            && (other.id == el.id
                || (slipstream_core::is_actionable_ax_role(&other.role)
                    && (other.rect_px.intersects_padded(x, y, 2)
                        || other.norm_center == el.norm_center)))
    }) {
        return Err("The requested control overlaps another control.".into());
    }
    let click = DslCommand::Click {
        target: Some(slipstream_compat::TargetSpec::ElementRef { id: el.id.clone() }),
    };
    if !matches!(
        slipstream_core::SafetyGate::default().evaluate(
            &click,
            Some(el),
            false,
            &SystemOneSafetyScore::default(),
        ),
        slipstream_core::SafetyVerdict::Allow
    ) {
        return Ok(None);
    }
    Ok(Some(el))
}

async fn decision_controls<F>(
    prompt: &str,
    mode: OperatingMode,
    quick_decisions: bool,
    named_target: bool,
    bound: bool,
    read: impl FnOnce() -> F,
) -> Vec<AxElement>
where
    F: std::future::Future<Output = Result<Vec<AxElement>, PlatformError>>,
{
    if named_target && !bound {
        return Vec::new();
    }
    // Only quick decisions can consume these early controls. In a named
    // Background turn the main model always uses the later bound read.
    if named_target && mode == OperatingMode::Background && !quick_decisions {
        return Vec::new();
    }
    if might_target_ui_control(prompt) {
        read().await.unwrap_or_default()
    } else {
        Vec::new()
    }
}

// A named or potentially refocused target always requires a fresh read
// alongside the frame, even when the early snapshot contained controls.
async fn planner_controls<F>(
    earlier: Vec<AxElement>,
    pre_focus_target: bool,
    read: impl FnOnce() -> F,
) -> Vec<AxElement>
where
    F: std::future::Future<Output = Result<Vec<AxElement>, PlatformError>>,
{
    if earlier.is_empty() || pre_focus_target {
        read().await.unwrap_or_default()
    } else {
        earlier
    }
}

fn might_target_ui_control(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    [
        "click ", "press ", "tap ", "select ", "choose ", "toggle ", "check ", "uncheck ",
        "focus ", "button", "checkbox", "menu", "field", "search",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

fn strip_typed_payload_for_app_detection(prompt: &str) -> String {
    if let Some(input) = shortcut::entry(prompt) {
        return input.app_hint();
    }
    if let Some(nav) = shortcut::navigation(prompt) {
        return nav.browser.unwrap_or_default().to_owned();
    }
    let plain = shortcut::unquoted(prompt);
    let head = plain.trim();
    let low = head.to_ascii_lowercase();
    if ["type ", "write ", "text "]
        .iter()
        .any(|direct| low.starts_with(direct))
        && !low.contains(" and ")
        && !low.contains(" then ")
    {
        return String::new();
    }
    let end = [
        " and type ",
        " then type ",
        " and write ",
        " then write ",
        " saying ",
        " with text ",
    ]
    .iter()
    .filter_map(|m| low.find(m))
    .min()
    .unwrap_or(head.len());
    head[..end].to_owned()
}

fn contains_whole_phrase_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.to_ascii_lowercase();
    let n = needle.trim().to_ascii_lowercase();
    if n.is_empty() {
        return false;
    }
    let h_bytes = h.as_bytes();
    let n_bytes = n.as_bytes();
    for (idx, _) in h.match_indices(&n) {
        let before_ok = idx == 0 || !h_bytes[idx - 1].is_ascii_alphanumeric();
        let end = idx + n_bytes.len();
        let after_ok = end >= h_bytes.len() || !h_bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn detect_mentioned_app(prompt: &str, windows: &[WindowSummary]) -> Option<String> {
    let command_head = strip_typed_payload_for_app_detection(prompt)
        .split_whitespace()
        .map(|word| {
            if shortcut::address_token(word) {
                ""
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    if command_head.trim().is_empty() {
        return None;
    }
    for w in windows {
        if w.app_name.eq_ignore_ascii_case("Slipstream") {
            continue;
        }
        if contains_whole_phrase_ascii_ci(&command_head, &w.app_name) {
            return Some(w.app_name.clone());
        }
    }
    for known in [
        "Safari",
        "Notes",
        "Finder",
        "Terminal",
        "System Settings",
        "Google Chrome",
        "Calculator",
        "Calendar",
        "Mail",
        "Messages",
        "Slack",
        "Obsidian",
        "TextEdit",
    ] {
        if contains_whole_phrase_ascii_ci(&command_head, known) {
            return Some(known.to_string());
        }
    }
    None
}

fn strip_wrapping_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn escape_dsl_text(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Only a complete command may supply a suffix for a grounded control.
fn click_then_type(prompt: &str) -> Option<(&str, &str)> {
    let entry = shortcut::entry(prompt)?;
    matches!(entry.target, shortcut::Target::Control).then_some((entry.head, entry.value))
}

/// Compile a narrow set of complete instructions. The usual scope, consent,
/// interruption and live input checks still run before dispatch.
pub fn try_compound_computer_use_workflow(
    prompt: &str,
    default_app: &str,
) -> Option<(String, String, String)> {
    use shortcut::Target;
    let trimmed = prompt.trim();
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    if let Some(entry) = shortcut::entry(trimmed) {
        let value = entry.value;
        let text = format!("release all\ntext \"{}\"\n", escape_dsl_text(value));
        let (app, script, summary) = match entry.target {
            Target::Control => return None,
            Target::Current => (
                default_app,
                text,
                format!("Typed \"{value}\" in {default_app}"),
            ),
            Target::App(app) => (app, text, format!("Opened {app} and typed \"{value}\"")),
            Target::NewItem { notes } => {
                let app = if notes { "Notes" } else { default_app };
                (
                    app,
                    format!("release all\nhotkey cmd+n\nsleep 140\n{text}"),
                    format!("Created new item in {app} and typed \"{value}\""),
                )
            }
        };
        return Some((app.to_owned(), script, summary));
    }

    if let Some(nav) = shortcut::navigation(trimmed) {
        let browser = if let Some(name) = nav.browser {
            name
        } else if ["Google Chrome", "Safari", "Arc"]
            .iter()
            .any(|s| default_app.eq_ignore_ascii_case(s))
        {
            default_app
        } else {
            "Safari"
        };
        return Some((
            browser.to_owned(),
            format!(
                "release all\nhotkey cmd+t\nsleep 90\nhotkey cmd+l\nsleep 50\nrelease all\ntext \"{}\"\npress return\n",
                escape_dsl_text(nav.url)
            ),
            format!("Opened {} in {browser}", nav.url),
        ));
    }
    let low = trimmed.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "new note" | "create a new note" | "open a new note"
    ) {
        return Some((
            "Notes".into(),
            "release all\nhotkey cmd+n\n".into(),
            "Created a new note in Notes".into(),
        ));
    }

    // 0. Direct single-app open / launch / switch: `open system settings`, `launch chess`, `switch to notes`
    for verb_prefix in ["open ", "launch ", "switch to ", "focus "] {
        if let Some(rest_raw) = low.strip_prefix(verb_prefix) {
            let rest_clean = rest_raw.trim().trim_end_matches(['.', '!']);
            let is_non_app_phrase = rest_clean.starts_with("a ")
                || rest_clean.starts_with("new ")
                || rest_clean.starts_with("url ")
                || rest_clean.starts_with("tab")
                || rest_clean.contains(" and ")
                || rest_clean.contains(" then ")
                || rest_clean.split_whitespace().any(shortcut::address_token);
            if !is_non_app_phrase
                && !rest_clean.is_empty()
                && rest_clean.split_whitespace().count() <= 3
            {
                let orig_slice = trimmed[verb_prefix.len()..]
                    .trim()
                    .trim_end_matches(['.', '!']);
                let app_clean = strip_wrapping_quotes(orig_slice);
                let dsl = format!("open_app \"{}\"\n", escape_dsl_text(&app_clean));
                let summary = format!("Opened {app_clean}");
                return Some((app_clean, dsl, summary));
            }
        }
    }

    None
}

fn requires_multistep_or_text_entry(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains(" and ")
        || low.contains(" then ")
        || low.contains("http://")
        || low.contains("https://")
        || low.contains('"')
        || low.starts_with("type ")
        || low.starts_with("write ")
        || low.starts_with("search ")
        || low.contains(" search for ")
}

fn select_app_candidates(prompt: &str, windows: &[WindowSummary]) -> Vec<String> {
    let common_apps = [
        "Safari",
        "Finder",
        "Notes",
        "Terminal",
        "Calendar",
        "Mail",
        "Messages",
        "System Settings",
        "Calculator",
        "Preview",
        "Music",
        "Xcode",
        "Slack",
        "Google Chrome",
        "Arc",
    ];
    let low = prompt.to_ascii_lowercase();
    let mut ordered: Vec<String> = Vec::new();

    for w in windows {
        if !w.app_name.eq_ignore_ascii_case("Slipstream")
            && !ordered.iter().any(|a| a.eq_ignore_ascii_case(&w.app_name))
        {
            ordered.push(w.app_name.clone());
        }
    }
    for app in common_apps {
        if !ordered.iter().any(|a| a.eq_ignore_ascii_case(app)) {
            ordered.push(app.to_string());
        }
    }

    ordered.sort_by_key(|app| {
        let app_low = app.to_ascii_lowercase();
        let mentioned = low.contains(&app_low)
            || app_low
                .split_whitespace()
                .any(|part| part.len() >= 4 && low.contains(part));
        if mentioned { 0usize } else { 1usize }
    });
    ordered.truncate(5);
    ordered
}

fn eligible_ax_candidate(element: &AxElement, text_only: bool) -> bool {
    element.is_enabled
        && !element.is_password
        && !element.label.trim().is_empty()
        && (!text_only || element.is_text_control())
}

async fn resolve_turn_decider<T, F>(
    control_entry: bool,
    ax_elements: &[AxElement],
    resolve: impl FnOnce() -> F,
) -> Option<T>
where
    F: std::future::Future<Output = Option<T>>,
{
    // Field commands have no non-AX choices. Ranking has no minimum
    // score, so only an empty eligible set guarantees deferral.
    if control_entry && !ax_elements.iter().any(|e| eligible_ax_candidate(e, true)) {
        return None;
    }
    resolve().await
}

fn select_top_ax_candidates(
    prompt: &str,
    ax_elements: &[AxElement],
    limit: usize,
    text_only: bool,
) -> Vec<AxElement> {
    let low = prompt.to_ascii_lowercase();
    let words: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| {
            w.len() >= 2
                && !matches!(
                    *w,
                    "the" | "click" | "press" | "tap" | "button" | "on" | "in"
                )
        })
        .collect();

    let mut candidates: Vec<(usize, &AxElement)> = ax_elements
        .iter()
        .filter(|e| eligible_ax_candidate(e, text_only))
        .map(|e| {
            let lbl = e.label.to_ascii_lowercase();
            let hits = words.iter().filter(|w| lbl.contains(**w)).count();
            (hits, e)
        })
        .collect();

    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    candidates
        .into_iter()
        .take(limit)
        .map(|(_, el)| el.clone())
        .collect()
}

fn is_whole_screen(target: &str) -> bool {
    ["Whole screen", "Entire screen", "Full screen"]
        .iter()
        .any(|s| target.trim().eq_ignore_ascii_case(s))
}

/// Only stand-alone questions with an explicit whole-desktop scope. Names
/// are sufficient here. Document titles never enter the reply or a model.
fn local_app_question(
    prompt: &str,
    target: &str,
    mode: OperatingMode,
    windows: &[WindowSummary],
) -> Option<String> {
    if mode != OperatingMode::Drive || !is_whole_screen(target) {
        return None;
    }
    let question = prompt
        .trim()
        .trim_end_matches(['?', '.'])
        .trim_end()
        .to_ascii_lowercase();
    match question.as_str() {
        "what apps are open"
        | "which apps are open"
        | "what apps are open on my computer"
        | "which applications are open"
        | "what applications are open"
        | "list open apps"
        | "list my open apps"
        | "show open apps" => {
            let mut names: Vec<&str> = Vec::new();
            for window in windows {
                let name = window.app_name.trim();
                if name.is_empty()
                    || name.eq_ignore_ascii_case("Slipstream")
                    || names.iter().any(|n| name.eq_ignore_ascii_case(n))
                {
                    continue;
                }
                names.push(name);
            }
            Some(match names.as_slice() {
                [] => "I couldn't verify any other visible apps.".into(),
                [only] => format!("I can see {only}."),
                [first, second] => format!("I can see {first} and {second}."),
                [rest @ .., last] => format!("I can see {}, and {last}.", rest.join(", ")),
            })
        }
        "which app is active"
        | "what app is active"
        | "what is the active app"
        | "what's the active app"
        | "which app is in focus"
        | "which app is frontmost" => {
            let Some(front) = resolve_verified_front_user_window(windows)
                .filter(|w| !w.app_name.trim().is_empty())
            else {
                return Some("I couldn't verify the active app.".into());
            };
            Some(if front.is_focused {
                format!("{} is active.", front.app_name)
            } else {
                format!("{} is the frontmost app behind Slipstream.", front.app_name)
            })
        }
        _ => None,
    }
}

pub fn format_open_apps_summary(windows: &[WindowSummary]) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut seen_apps: Vec<String> = Vec::new();

    for w in windows {
        if w.app_name.eq_ignore_ascii_case("Slipstream") {
            continue;
        }
        if seen_apps
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&w.app_name))
        {
            continue;
        }
        seen_apps.push(w.app_name.clone());
        let clean_title = w.title.trim();
        if !clean_title.is_empty() && !clean_title.eq_ignore_ascii_case(&w.app_name) {
            let short_title: String = clean_title.chars().take(42).collect();
            entries.push(format!("{} ({})", w.app_name, short_title));
        } else {
            entries.push(w.app_name.clone());
        }
    }

    if entries.is_empty() {
        return "Slipstream is active; no other desktop app windows are currently visible.".into();
    }
    format!("Open apps: {}", entries.join(", "))
}

pub fn format_active_window_summary(windows: &[WindowSummary]) -> String {
    let front = windows
        .iter()
        .find(|w| w.is_focused && !w.app_name.eq_ignore_ascii_case("Slipstream"))
        .or_else(|| {
            windows
                .iter()
                .find(|w| !w.app_name.eq_ignore_ascii_case("Slipstream"))
        })
        .or_else(|| windows.first());

    match front {
        Some(w) if !w.title.trim().is_empty() && !w.title.eq_ignore_ascii_case(&w.app_name) => {
            format!("Active window: {} — \"{}\"", w.app_name, w.title.trim())
        }
        Some(w) => format!("Active app: {}", w.app_name),
        None => "No active application window detected.".into(),
    }
}

// Never overturn an abstention, an explicit vision request or a
// sovereignty failure with the approximate local matcher.
enum DecisionRoute {
    Handled(Box<AgentTurnResponse>),
    Deferred,
    Unavailable,
}

impl DecisionRoute {
    fn handled(response: AgentTurnResponse) -> Self {
        Self::Handled(Box::new(response))
    }
}

#[allow(clippy::too_many_arguments)]
async fn try_jevk5_system1_turn(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
    sidecar: &SystemOneSidecar,
    decider: &dyn slipstream_decide::SystemOneDecider,
    decider_label: &str,
    prompt: &str,
    target_app: &str,
    is_explicit_named_target: bool,
    bound: Option<&BoundProcessIdentity>,
    mode: OperatingMode,
    visible_windows: &[WindowSummary],
    open_apps: &[String],
    ax_elements: &[AxElement],
    turn_fence: Option<&dyn slipstream_core::ActuationFence>,
    t0: Instant,
) -> Result<DecisionRoute, String> {
    // Only the control instruction belongs in ranking and the decision
    // request. The text is used locally after accepting a control choice.
    let (prompt, trailing_typed_text) =
        click_then_type(prompt).map_or((prompt, None), |(head, value)| (head, Some(value)));
    let scoped_windows: Vec<WindowSummary> =
        if mode == OperatingMode::Background || !is_generic_target_scope(target_app) {
            visible_windows
                .iter()
                .filter(|w| match bound {
                    Some(b) => w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks,
                    None => same_canonical_app(&w.app_name, target_app),
                })
                .cloned()
                .collect()
        } else {
            visible_windows.to_vec()
        };

    let mut options: Vec<String> = Vec::new();

    if trailing_typed_text.is_none() {
        if mode != OperatingMode::Background {
            options.push("list_open_apps :: Ask which apps or windows are open/running".into());
        }
        options.push(
            "describe_active_window :: Ask which single app or window is active/focused".into(),
        );

        if mode != OperatingMode::Background {
            for app in select_app_candidates(prompt, &scoped_windows) {
                if is_explicit_named_target && !same_canonical_app(&app, target_app) {
                    continue;
                }
                options.push(format!("open_app:{app} :: Open or switch to {app}"));
            }
        }

        options.extend([
            "hotkey:cmd+t :: Open new tab".into(),
            "hotkey:cmd+w :: Close current tab".into(),
            "hotkey:cmd+r :: Reload or refresh page".into(),
            "hotkey:cmd+n :: Create new note, window, or document".into(),
            "scroll:down :: Scroll down".into(),
            "scroll:up :: Scroll up".into(),
        ]);
    }

    let ax_limit = if trailing_typed_text.is_some() {
        12
    } else {
        15usize.saturating_sub(options.len())
    };
    let candidates =
        select_top_ax_candidates(prompt, ax_elements, ax_limit, trailing_typed_text.is_some());
    if trailing_typed_text.is_some() && candidates.is_empty() {
        return Ok(DecisionRoute::Deferred);
    }
    for el in &candidates {
        options.push(format!(
            "click_ax:{} :: Click {} \"{}\"",
            el.id,
            el.role,
            scrub_ax_label(&el.label)
        ));
    }

    options.push(
        "escalate_vision_vlm :: Needs screenshot/VLM (reading screen text/images, visual icons, or complex question)".into(),
    );

    let compact_windows: Vec<String> = open_apps.iter().take(6).cloned().collect();
    let obs = DecisionObservation {
        utterance: prompt.to_string(),
        is_partial_speech: false,
        active_app: Some(target_app.to_string()),
        open_windows: compact_windows,
        ax_candidates: if trailing_typed_text.is_some() {
            candidates
        } else {
            ax_elements.to_vec()
        },
        frame_jpeg: None,
    };

    let q = [TypedQuestion {
        name: "system1_route".into(),
        instructions: "Pick a direct action ONLY if it completely fulfills the utterance without viewing screen pixels; else pick escalate_vision_vlm.".into(),
        kind: QuestionKind::Choice { options },
    }];

    let reply = wait_for_turn_request(
        decider.decide(&obs, &q),
        mac,
        orch,
        admission_gen,
        admission_epoch,
        turn_fence,
    )
    .await?;
    // A late answer can be informational and skip the input dispatcher.
    // Stop invalidates this turn even when the model call itself succeeded.
    verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
    let answers = match reply {
        Ok(a) => a,
        Err(slipstream_decide::DecideError::Http(_)) => {
            if decider_label.starts_with("Local") {
                sidecar.mark_unhealthy();
            }
            return Ok(DecisionRoute::Unavailable);
        }
        Err(_) => return Ok(DecisionRoute::Deferred),
    };
    let Some(first) = crate::system1_sidecar::route_answer(&answers, &q[0]) else {
        return Ok(DecisionRoute::Deferred);
    };

    let choice = first.top_choice.as_str();
    let gear_label = "Gear 1 · System-1 Decision";
    let model_label = decider_label.to_string();

    if choice == "escalate_vision_vlm" {
        return Ok(DecisionRoute::Deferred);
    }

    if matches!(choice, "list_open_apps" | "describe_active_window") {
        return Ok(DecisionRoute::handled(AgentTurnResponse {
            history_scope: None,
            summary: if choice == "list_open_apps" {
                format_open_apps_summary(&scoped_windows)
            } else {
                format_active_window_summary(&scoped_windows)
            },
            dsl_plan: vec![],
            gear_used: gear_label.into(),
            model_used: model_label,
            plan_status: None,
            executed_live: false,
            needs_permission: None,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            telemetry: TelemetryStages::default(),
            needs_mission_continuation: false,
            has_teardown_warning: false,
        }));
    }

    if let Some(app_name) = choice.strip_prefix("open_app:")
        && first.probability >= 0.62
    {
        if mode == OperatingMode::Background {
            return Ok(DecisionRoute::Deferred);
        }
        if slipstream_core::is_reserved_non_activatable_app_target(app_name) {
            return Err(format!(
                "Cannot activate reserved scope or control window \"{app_name}\" via open_app."
            ));
        }
        if is_explicit_named_target && !same_canonical_app(app_name, target_app) {
            return Err(format!(
                "Target scope is locked to \"{target_app}\"; switch Target or Mode before acting on \"{app_name}\"."
            ));
        }
        verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
        let obs_hash = compute_turn_window_ax_hash(&scoped_windows, ax_elements);
        let sig = ActionSignature::from_command(
            &DslCommand::OpenApp {
                name: app_name.to_string(),
            },
            None,
        );
        orch.check_action_signature(sig.as_ref(), obs_hash)
            .map_err(|e| e.to_string())?;
        if mode != OperatingMode::Guide && mode != OperatingMode::DryRun {
            let existing_b = if visible_windows
                .iter()
                .any(|w| same_canonical_app(&w.app_name, app_name))
            {
                Some(resolve_named_window_strict(app_name, visible_windows)?)
            } else {
                None
            };
            mac.activate_bound_or_named_application_fenced(
                existing_b.as_ref(),
                app_name,
                admission_epoch,
                turn_fence,
            )
            .await
            .map_err(|e| e.to_string())?;
            verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
            orch.record_action_signature(sig, obs_hash);
        }
        let summary = if mode == OperatingMode::Guide || mode == OperatingMode::DryRun {
            format!("Preview: open_app \"{app_name}\"")
        } else {
            format!("Switched to {app_name}")
        };
        return Ok(DecisionRoute::handled(AgentTurnResponse {
            history_scope: None,
            summary,
            dsl_plan: vec![format!("open_app \"{app_name}\"")],
            gear_used: gear_label.into(),
            model_used: model_label,
            plan_status: matches!(mode, OperatingMode::Guide | OperatingMode::DryRun)
                .then_some(PlanStatus::Preview),
            executed_live: mode != OperatingMode::Guide && mode != OperatingMode::DryRun,
            needs_permission: None,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            telemetry: TelemetryStages::default(),
            needs_mission_continuation: false,
            has_teardown_warning: false,
        }));
    }

    if let Some(hk) = choice.strip_prefix("hotkey:")
        && first.probability >= 0.62
    {
        let (dsl, summary) = match hk {
            "cmd+t" => ("release all\nhotkey cmd+t\n", "Opened new tab (⌘T)"),
            "cmd+w" => ("release all\nhotkey cmd+w\n", "Closed tab (⌘W)"),
            "cmd+r" => ("release all\nhotkey cmd+r\n", "Reloaded page (⌘R)"),
            "cmd+n" => ("release all\nhotkey cmd+n\n", "Opened new item (⌘N)"),
            _ => return Ok(DecisionRoute::Deferred),
        };
        let resp = dispatch_dsl_plan(
            mac,
            orch,
            admission_gen,
            admission_epoch,
            dsl,
            summary.into(),
            gear_label,
            model_label,
            target_app,
            bound,
            mode,
            ax_elements,
            &[],
            turn_fence,
            t0,
        )
        .await?;
        return Ok(DecisionRoute::handled(resp));
    }

    if let Some(dir) = choice.strip_prefix("scroll:")
        && first.probability >= 0.62
    {
        let (dsl, summary) = if dir == "up" {
            ("scroll 6,0\n", "Scrolled up")
        } else {
            ("scroll -6,0\n", "Scrolled down")
        };
        let resp = dispatch_dsl_plan(
            mac,
            orch,
            admission_gen,
            admission_epoch,
            dsl,
            summary.into(),
            gear_label,
            model_label,
            target_app,
            bound,
            mode,
            ax_elements,
            &[],
            turn_fence,
            t0,
        )
        .await?;
        return Ok(DecisionRoute::handled(resp));
    }

    if let Some(el_id) = choice.strip_prefix("click_ax:")
        && first.probability >= 0.64
        && let Some(matched) = obs.ax_candidates.iter().find(|e| e.id == el_id)
    {
        let (dsl, summary) = if let Some(txt) = trailing_typed_text {
            (
                format!(
                    "click @{}\nsleep 90\nrelease all\ntext \"{}\"\n",
                    matched.id,
                    escape_dsl_text(txt)
                ),
                format!("Clicked \"{}\" and typed \"{txt}\"", matched.label),
            )
        } else {
            (
                format!("click @{}\n", matched.id),
                format!("Clicked \"{}\" in {target_app}", matched.label),
            )
        };
        let s1_scores = [SystemOneSafetyScore {
            irreversible_risk_prob: 0.0,
            target_confidence_prob: first.probability,
            abstained: first.abstain,
        }];
        let resp = dispatch_dsl_plan(
            mac,
            orch,
            admission_gen,
            admission_epoch,
            &dsl,
            summary,
            gear_label,
            model_label,
            target_app,
            bound,
            mode,
            ax_elements,
            &s1_scores,
            turn_fence,
            t0,
        )
        .await?;
        return Ok(DecisionRoute::handled(resp));
    }

    Ok(DecisionRoute::Deferred)
}

pub(crate) fn try_deterministic_reflex(text: &str) -> Option<(String, String)> {
    let low = text.trim().to_ascii_lowercase();
    match low.as_str() {
        "scroll down" | "page down" => Some(("scroll -6,0\n".into(), "Scrolled down".into())),
        "scroll up" | "page up" => Some(("scroll 6,0\n".into(), "Scrolled up".into())),
        "new tab" | "open new tab" | "open a new tab" => {
            Some(("hotkey cmd+t\n".into(), "Opened new tab (⌘T)".into()))
        }
        "close tab" => Some(("hotkey cmd+w\n".into(), "Closed tab (⌘W)".into())),
        "reload" | "refresh" | "reload page" => {
            Some(("hotkey cmd+r\n".into(), "Reloaded window (⌘R)".into()))
        }
        "copy" => Some(("hotkey cmd+c\n".into(), "Copied selection (⌘C)".into())),
        "paste" => Some(("hotkey cmd+v\n".into(), "Paste from clipboard (⌘V)".into())),
        "press enter" | "hit enter" | "enter" => {
            Some(("press return\n".into(), "Pressed Return".into()))
        }
        "go back" | "back" => Some(("hotkey cmd+[\n".into(), "Navigated back (⌘[)".into())),
        "go forward" | "forward" => {
            Some(("hotkey cmd+]\n".into(), "Navigated forward (⌘])".into()))
        }
        _ => None,
    }
}

fn looks_like_conversational_followup(prompt: &str) -> bool {
    let lower = prompt.trim().to_ascii_lowercase();
    lower.ends_with('?')
        || lower.starts_with("why ")
        || lower.starts_with("did ")
        || lower.starts_with("what ")
        || lower.starts_with("how ")
        || lower.starts_with("is it")
        || lower.starts_with("are you")
        || lower.starts_with("wait")
        || lower.starts_with("actually")
        || lower.starts_with("no,")
        || lower.starts_with("no ")
        || lower.starts_with("instead")
        || lower.starts_with("can you explain")
        || lower.starts_with("tell me")
}

#[allow(clippy::too_many_arguments)]
fn format_observation_context(
    prompt: &str,
    target_app: &str,
    open_apps: &[String],
    ax_elements: &[AxElement],
    has_screenshot: bool,
    window_capture_rect: Option<&slipstream_core::RectPx>,
    display_dims: (u32, u32),
    history: &[DialogueTurn],
    scope: Option<&HistoryScope>,
) -> String {
    format_observation_context_with_installed(
        prompt,
        target_app,
        open_apps,
        &[],
        ax_elements,
        has_screenshot,
        window_capture_rect,
        display_dims,
        history,
        scope,
    )
}

#[allow(clippy::too_many_arguments)]
fn format_observation_context_with_installed(
    prompt: &str,
    target_app: &str,
    open_apps: &[String],
    installed_matches: &[String],
    ax_elements: &[AxElement],
    has_screenshot: bool,
    window_capture_rect: Option<&slipstream_core::RectPx>,
    display_dims: (u32, u32),
    history: &[DialogueTurn],
    scope: Option<&HistoryScope>,
) -> String {
    let installed_line = if installed_matches.is_empty() {
        String::new()
    } else {
        format!(
            "Installed macOS Apps Matching Request (open directly with open_app): {}\n",
            installed_matches.join(", ")
        )
    };
    let mut ctx = format!(
        "Target window: {target_app}\nOpen desktop apps: {}\n{installed_line}{}\n",
        if open_apps.is_empty() {
            "unknown".into()
        } else {
            open_apps.join(", ")
        },
        if has_screenshot {
            "If no image is attached, use only the listed controls for pointer actions."
        } else {
            "No image is available. Use only the listed controls for pointer actions."
        }
    );
    let view = crate::mission::PlannerView::single_turn(display_dims, window_capture_rect.copied());
    let mut shown = view.controls(ax_elements).peekable();
    if shown.peek().is_some() {
        ctx.push_str("Accessibility Elements:\n");
        for (el, (shown_x, shown_y)) in shown {
            ctx.push_str(&format!(
                "  @{} [{}] \"{}\" at {},{}\n",
                el.id,
                el.role,
                scrub_ax_label(&el.label),
                shown_x,
                shown_y
            ));
        }
    }
    let mut visible = planner_history(history, scope).peekable();
    if visible.peek().is_some() {
        ctx.push_str("\nRecent conversation in this thread (oldest to newest):\n");
        for turn in visible {
            let speaker = if turn.role == "user" {
                "User"
            } else {
                "Slipstream"
            };
            let clipped: String = turn.text.chars().take(280).collect();
            // Retained plans may include steps after a stop or confirmation.
            // Only send lists whose execution the server actually confirmed.
            if turn.role != "user"
                && !turn.actions.is_empty()
                && matches!(
                    turn.status.as_deref(),
                    Some("done" | "permission-after-action")
                )
            {
                ctx.push_str(&format!(
                    "- {speaker} [actions: {}]: {clipped}\n",
                    turn.actions.join("; ")
                ));
            } else {
                ctx.push_str(&format!("- {speaker}: {clipped}\n"));
            }
        }
    }
    ctx.push_str(&format!("\nUser command: {prompt}\n"));
    ctx
}

/// Coordinates projected into a zoomed frame are valid only in a request that
/// actually includes that frame. Keep both views local to this one observation.
#[derive(Clone, Copy)]
pub(crate) struct ModelContext<'a> {
    pub(crate) full: &'a str,
    pub(crate) saved_route: Option<&'a crate::credentials::SavedRoute>,
    pub(crate) projected: Option<&'a str>,
    pub(crate) budget_guard: Option<&'a crate::guards::DesktopBudgetGuard>,
    pub(crate) enforce_idle_pause: bool,
    pub(crate) history_thumbnails: &'a [Vec<u8>],
    pub(crate) live_delta_tx: Option<&'a tokio::sync::mpsc::UnboundedSender<String>>,
}

impl<'a> ModelContext<'a> {
    fn check_settings(self) -> Result<(), String> {
        self.saved_route.map_or(Ok(()), |route| route.check())
    }

    fn for_image(self, attached: bool) -> &'a str {
        if attached {
            self.projected.unwrap_or(self.full)
        } else {
            self.full
        }
    }
}

impl<'a> From<&'a str> for ModelContext<'a> {
    fn from(full: &'a str) -> Self {
        Self {
            full,
            saved_route: None,
            projected: None,
            budget_guard: None,
            enforce_idle_pause: false,
            history_thumbnails: &[],
            live_delta_tx: None,
        }
    }
}

impl<'a> From<&'a String> for ModelContext<'a> {
    fn from(full: &'a String) -> Self {
        full.as_str().into()
    }
}

pub(crate) async fn query_system2_with_instructions_and_vision_receipt<'a>(
    creds: &StoredCredentials,
    sys_instructions: &str,
    user_context: impl Into<ModelContext<'a>>,
    frame_jpeg: Option<&[u8]>,
) -> Result<(String, String, String, bool), String> {
    query_main_model(
        creds,
        ModelInstructions::Desktop(sys_instructions),
        user_context.into(),
        frame_jpeg,
    )
    .await
}

#[derive(Clone, Copy)]
enum ModelInstructions<'a> {
    Desktop(&'a str),
    ConnectionTest,
}

impl<'a> ModelInstructions<'a> {
    fn text(self) -> &'a str {
        match self {
            Self::Desktop(text) => text,
            Self::ConnectionTest => "You are verifying API connectivity. Reply with exactly: OK",
        }
    }

    fn compatible_prompt(self) -> String {
        match self {
            Self::ConnectionTest => self.text().to_owned(),
            Self::Desktop(text) => {
                // Only the fixed desktop grammar is shared. Never retain a
                // caller's instructions, credentials or screen contents.
                static PREFIX: std::sync::LazyLock<PrefixCacheBuilder> =
                    std::sync::LazyLock::new(|| PrefixCacheBuilder::new("macos", "", false));
                format!("{}\n\n{}", PREFIX.static_prefix(), text)
            }
        }
    }
}

async fn query_main_model(
    creds: &StoredCredentials,
    sys_instructions: ModelInstructions<'_>,
    user_context: ModelContext<'_>,
    frame_jpeg: Option<&[u8]>,
) -> Result<(String, String, String, bool), String> {
    // Carry the same selection through retries and image-to-text fallbacks.
    let user_context = ModelContext {
        saved_route: creds.saved_route.as_ref(),
        ..user_context
    };
    user_context.check_settings()?;
    let envelope = creds.effective_envelope();
    // Setup 2: Optional Real-Time GPU Backend switch (FlashCUA `ninfer` or dedicated
    // keep-alive SSE GPU server). Respects `LocalAirGap` sovereignty (`local` envelope
    // only permits loopback), enforces `idle_auto_pause` and external `FrontierLive`
    // spending caps, and cleanly falls back to the primary route only if allowed.
    if creds.realtime_gpu_enabled
        && creds.realtime_gpu_configured()
        && matches!(sys_instructions, ModelInstructions::Desktop(_))
        && let Some((_, gpu_scope)) =
            crate::credentials::private_or_frontier_endpoint(&creds.realtime_gpu_url)
    {
        let airgap_blocks_gpu = envelope == "local"
            && gpu_scope != slipstream_core::SovereigntyMode::LocalAirGap;
        if !airgap_blocks_gpu {
            if let Some(guard) = user_context.budget_guard {
                guard.sync_from_creds(creds);
                if gpu_scope == slipstream_core::SovereigntyMode::FrontierLive {
                    let status = guard.evaluate_before_cloud_turn(
                        crate::guards::now_ms(),
                        user_context.enforce_idle_pause,
                    );
                    if status != slipstream_core::BudgetGateStatus::Active
                        && let Some(msg) = guard.format_pause_message(status)
                    {
                        return Err(format!("GUARD_PAUSE:{msg}"));
                    }
                } else if user_context.enforce_idle_pause {
                    let status = guard.evaluate_before_cloud_turn(crate::guards::now_ms(), true);
                    if status == slipstream_core::BudgetGateStatus::AutoPausedIdle
                        && let Some(msg) = guard.format_pause_message(status)
                    {
                        return Err(format!("GUARD_PAUSE:{msg}"));
                    }
                }
            }

            let encoded_frame =
                frame_jpeg.map(|jpeg| base64::engine::general_purpose::STANDARD.encode(jpeg));
            let thumbs_b64: Vec<String> = user_context
                .history_thumbnails
                .iter()
                .take(crate::flashcua::MAX_HISTORY_THUMBNAILS)
                .map(|t| base64::engine::general_purpose::STANDARD.encode(t))
                .collect();
            let proto =
                crate::credentials::normalize_realtime_gpu_protocol(&creds.realtime_gpu_protocol);
            let rt_model = if creds.realtime_gpu_model.trim().is_empty() {
                "qwen4-35b-a3b".to_string()
            } else {
                creds.realtime_gpu_model.trim().to_string()
            };
            let rt_key = creds.resolve_realtime_gpu_api_key();
            let sys_prompt = sys_instructions.compatible_prompt();
            let check_fn = || user_context.check_settings();
            let delta_tx = user_context.live_delta_tx;
            let mut on_delta = |chunk: &str| {
                if let Some(tx) = delta_tx {
                    let _ = tx.send(chunk.to_string());
                }
            };
            let mut cbs = crate::flashcua::StreamCallbacks {
                on_delta: delta_tx
                    .is_some()
                    .then_some(&mut on_delta as &mut (dyn FnMut(&str) + Send)),
                is_cancelled: None,
            };
            let rt_res = if proto == "ninfer_serialized" {
                crate::flashcua::query_flashcua_ninfer_serialized(
                    &creds.realtime_gpu_url,
                    rt_key.as_deref(),
                    &rt_model,
                    &sys_prompt,
                    user_context.for_image(encoded_frame.is_some()),
                    encoded_frame.as_deref(),
                    &thumbs_b64,
                    false,
                    &check_fn,
                    &mut cbs,
                )
                .await
            } else {
                crate::flashcua::query_openai_streaming(
                    &creds.realtime_gpu_url,
                    rt_key.as_deref(),
                    &rt_model,
                    &sys_prompt,
                    user_context.for_image(true),
                    user_context.for_image(false),
                    encoded_frame.as_deref(),
                    &thumbs_b64,
                    true,
                    true,
                    &check_fn,
                    &mut cbs,
                )
                .await
            };
            match rt_res {
                Ok(rep) => {
                    if let Some(guard) = user_context.budget_guard {
                        let billing_env = if gpu_scope == slipstream_core::SovereigntyMode::FrontierLive {
                            "cloud"
                        } else {
                            "realtime_gpu"
                        };
                        guard.record_model_usage(billing_env, &proto, &rep.model_used, &rep.usage);
                    }
                    let gear = if proto == "ninfer_serialized" {
                        "Gear 1.5 · FlashCUA ninfer GPU".to_string()
                    } else {
                        "Gear 1.5 · Real-Time GPU".to_string()
                    };
                    return Ok((rep.content, rep.model_used, gear, rep.used_vision));
                }
                Err(err) if !creds.realtime_gpu_fallback_to_primary => {
                    return Err(format!(
                        "Real-Time GPU backend failed (fallback is off): {err}"
                    ));
                }
                Err(_) => {
                    // Fallback enabled: continue seamlessly to the configured primary route below.
                }
            }
        }
    }
    if envelope == "cloud"
        && let Some(guard) = user_context.budget_guard
    {
        guard.sync_from_creds(creds);
        let status = guard.evaluate_before_cloud_turn(
            crate::guards::now_ms(),
            user_context.enforce_idle_pause,
        );
        if status != slipstream_core::BudgetGateStatus::Active
            && let Some(msg) = guard.format_pause_message(status)
        {
            return Err(format!("GUARD_PAUSE:{msg}"));
        }
    }
    // Keep one original frame. The subscription transport encodes it only
    // after its account and thread checks pass. Other providers use HTTP.
    if envelope == "subscription" {
        creds.check_subscription_choice()?;
        return codex_subscription::plan(sys_instructions.text(), user_context, frame_jpeg).await;
    }
    let encoded = frame_jpeg.map(|jpeg| base64::engine::general_purpose::STANDARD.encode(jpeg));
    let frame_b64 = encoded.as_deref();
    let (reply, model_used, gear_label, used_vision, usage) = match envelope.as_str() {
        "cloud" => query_cloud_provider(creds, sys_instructions, user_context, frame_b64).await?,
        "remote" => {
            let (txt, m, used_vision, usage) = query_openai_compatible(
                &creds.remote_server_url,
                creds.remote_bearer_token.as_deref(),
                &creds
                    .remote_model
                    .clone()
                    .unwrap_or_else(|| "qwen3-vl-8b".into()),
                sys_instructions,
                user_context,
                frame_b64,
                true,
            )
            .await?;
            (txt, m, "Gear 2 · Remote GPU".to_string(), used_vision, usage)
        }
        "local" => query_local_airgap(creds, sys_instructions, user_context, frame_b64).await?,
        _ => return Err("Unknown model source. Choose a model in Models.".into()),
    };
    if let Some(guard) = user_context.budget_guard {
        guard.record_model_usage(&envelope, &creds.active_provider, &model_used, &usage);
    }
    Ok((reply, model_used, gear_label, used_vision))
}

async fn query_cloud_provider(
    creds: &StoredCredentials,
    sys_instructions: ModelInstructions<'_>,
    user_context: ModelContext<'_>,
    frame_b64: Option<&str>,
) -> Result<(String, String, String, bool, crate::guards::ModelUsage), String> {
    let provider = creds.active_provider.as_str();
    let model = creds.model_for_provider(provider);

    match provider {
        "openai" => {
            let key = creds.resolve_api_key("openai").ok_or_else(|| {
                "No OpenAI API key saved yet. Open Models -> Live cloud API to save your key."
                    .to_string()
            })?;
            // A missing model must not cause a second request with the user's
            // task or screenshot on a different, possibly more expensive model.
            let (reply, used, used_vision, usage) = query_openai_compatible(
                "https://api.openai.com/v1",
                Some(&key),
                &model,
                sys_instructions,
                user_context,
                frame_b64,
                false,
            )
            .await?;
            Ok((reply, used, "Gear 3 · OpenAI API".into(), used_vision, usage))
        }
        "anthropic" => {
            let key = creds.resolve_api_key("anthropic").ok_or_else(|| {
                "No Anthropic API key saved yet. Open Models -> Live cloud API to save your key.".to_string()
            })?;
            let (reply, used, usage) = query_anthropic(
                &key,
                &model,
                sys_instructions.text(),
                user_context,
                frame_b64,
            )
            .await?;
            Ok((
                reply,
                used,
                "Gear 3 · Anthropic API".into(),
                frame_b64.is_some(),
                usage,
            ))
        }
        "gemini" => {
            let key = creds.resolve_api_key("gemini").ok_or_else(|| {
                "No Gemini API key saved yet. Open Models -> Live cloud API to save your key."
                    .to_string()
            })?;
            let (reply, used, usage) = query_gemini(
                &key,
                &model,
                sys_instructions.text(),
                user_context,
                frame_b64,
            )
            .await?;
            Ok((
                reply,
                used,
                "Gear 3 · Gemini API".into(),
                frame_b64.is_some(),
                usage,
            ))
        }
        _ => {
            if creds.custom_base_url.trim().is_empty() {
                return Err(
                    "Set a custom OpenAI-compatible base URL in Models -> Live cloud API.".into(),
                );
            }
            let key = creds.resolve_api_key("custom");
            let (reply, used, used_vision, usage) = query_openai_compatible(
                &creds.custom_base_url,
                key.as_deref(),
                &model,
                sys_instructions,
                user_context,
                frame_b64,
                false,
            )
            .await?;
            Ok((reply, used, "Gear 3 · Custom API".into(), used_vision, usage))
        }
    }
}

// These messages can be saved in a shared conversation. Neither a
// request URL nor a nested transport error is safe to include verbatim.
fn format_reqwest_error(err: &reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "The request timed out."
    } else if err.is_connect() {
        "Could not connect to the model service."
    } else if err.is_builder() {
        "Check the connection settings in Models."
    } else if err.is_decode() {
        "The service returned an unreadable reply."
    } else if err.is_body() {
        "The reply was interrupted."
    } else {
        "Could not complete the model request."
    }
}

fn is_retryable_http_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

async fn send_json_with_retry<F>(
    context: ModelContext<'_>,
    body: axum::body::Bytes,
    build_req: F,
    service: &'static str,
) -> Result<(reqwest::StatusCode, serde_json::Value), String>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    const MAX_ATTEMPTS: usize = 3;
    let mut last_err = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        // Only the bytes are reused. Revalidate the saved destination
        // and construct a fresh HTTP request before every attempt.
        context.check_settings()?;
        let request = build_req()
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.clone());
        match request.send().await {
            Ok(resp) => {
                let status = resp.status();
                match resp.json::<serde_json::Value>().await {
                    Ok(val) => {
                        if is_retryable_http_status(status) && attempt < MAX_ATTEMPTS {
                            last_err = format!("HTTP {status} from {service}");
                        } else {
                            return Ok((status, val));
                        }
                    }
                    Err(e) => {
                        let detail = format_reqwest_error(&e);
                        last_err = format!("Could not read the reply from {service}. {detail}");
                        if attempt >= MAX_ATTEMPTS
                            || !(e.is_timeout() || e.is_body() || e.is_request())
                        {
                            return Err(last_err);
                        }
                    }
                }
            }
            Err(e) => {
                let detail = format_reqwest_error(&e);
                last_err = format!("Request to {service} failed. {detail}");
                if e.is_builder() || attempt >= MAX_ATTEMPTS {
                    return Err(last_err);
                }
            }
        }
        let backoff_ms = 600u64 * (1u64 << (attempt - 1));
        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
    }
    Err(last_err)
}

pub fn model_supports_vision_heuristic(model_id: &str) -> bool {
    let low = model_id.to_ascii_lowercase();
    const VISION_HINTS: &[&str] = &[
        "vl",
        "vision",
        "llava",
        "gemma",
        "pixtral",
        "minicpm",
        "llama-3.2",
        "llama3.2",
        "llama-4",
        "llama4",
        "internvl",
        "mistral-small",
        "glimmer",
        "molmo",
        "ui-tars",
        "kimi",
        "phi-4",
        "qwen2.5",
        "qwen3",
        "qwen4",
        "deepseek-v4",
        "deepseek-vl",
        "inkling",
        "qvq",
        "smolvlm",
        "moondream",
        "cogvlm",
        "omni",
        "claude",
        "gpt-4",
        "gpt-5",
        "gpt-6",
        "gemini",
        "o3",
        "o4",
    ];
    VISION_HINTS.iter().any(|h| low.contains(h))
}

async fn query_openai_compatible(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    sys_instructions: ModelInstructions<'_>,
    user_context: ModelContext<'_>,
    frame_b64: Option<&str>,
    disable_thinking_kwarg: bool,
) -> Result<(String, String, bool, crate::guards::ModelUsage), String> {
    // Local runtimes already passed the strict address check. Custom
    // loopback endpoints also keep their no-proxy, no-redirect transport.
    let builder = if slipstream_core::sanitize_gateway_url(base_url)
        .is_ok_and(|endpoint| endpoint.is_loopback_host())
    {
        crate::credentials::local_client()
    } else {
        reqwest::Client::builder()
    };
    let client = builder
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| e.to_string())?;

    let sys_prompt = sys_instructions.compatible_prompt();
    let normalized_base = crate::credentials::normalize_openai_base_url(base_url);
    // Setup 1: Use SSE token-by-token streaming + compact older-frame thumbnails for all
    // Desktop turns across OpenAI-compatible rig and cloud endpoints (with seamless JSON
    // fallback if a server ignores `stream: true` or rejects `stream_options`).
    if matches!(sys_instructions, ModelInstructions::Desktop(_)) {
        let thumbs_b64: Vec<String> = user_context
            .history_thumbnails
            .iter()
            .take(crate::flashcua::MAX_HISTORY_THUMBNAILS)
            .map(|t| base64::engine::general_purpose::STANDARD.encode(t))
            .collect();
        let check_fn = || user_context.check_settings();
        let delta_tx = user_context.live_delta_tx;
        let mut on_delta = |chunk: &str| {
            if let Some(tx) = delta_tx {
                let _ = tx.send(chunk.to_string());
            }
        };
        let mut cbs = crate::flashcua::StreamCallbacks {
            on_delta: delta_tx.is_some().then_some(&mut on_delta as &mut (dyn FnMut(&str) + Send)),
            is_cancelled: None,
        };
        let rep = crate::flashcua::query_openai_streaming(
            &normalized_base,
            api_key,
            model,
            &sys_prompt,
            user_context.for_image(true),
            user_context.for_image(false),
            frame_b64,
            &thumbs_b64,
            disable_thinking_kwarg,
            disable_thinking_kwarg, // Keep-alive pool for LAN/remote GPU servers
            &check_fn,
            &mut cbs,
        )
        .await?;
        return Ok((rep.content, rep.model_used, rep.used_vision, rep.usage));
    }

    let url = format!("{normalized_base}/chat/completions");
    let is_openrouter = normalized_base
        .to_ascii_lowercase()
        .contains("openrouter.ai");

    let mut use_low_reasoning = model.starts_with("gpt-5")
        || model.starts_with("gpt-6")
        || model.starts_with("o3")
        || model.starts_with("o4");
    let mut use_disable_thinking = disable_thinking_kwarg;
    let mut active_frame = frame_b64;

    let (status, val) = {
        let mut final_pair = None;
        for _compat_attempt in 0..4 {
            let user = user_context.for_image(active_frame.is_some());
            let body = build_openai_chat_body(
                model,
                &sys_prompt,
                user,
                active_frame,
                use_disable_thinking,
                use_low_reasoning,
            );
            let (st, v) = send_json_with_retry(
                user_context,
                encode_chat_body(body, model, &sys_prompt, user, active_frame)?,
                || {
                    let mut req = client.post(&url);
                    if let Some(k) = api_key.filter(|s| !s.trim().is_empty()) {
                        req = req.bearer_auth(k);
                    }
                    if is_openrouter {
                        req = req
                            .header("HTTP-Referer", "https://github.com/operantboog/open-slipstream")
                            .header("X-Title", "Slipstream");
                    }
                    req
                },
                "the selected model service",
            )
            .await?;

            if st.is_success() {
                final_pair = Some((st, v));
                break;
            }
            let err_msg = v
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .map(|e| e.to_string())
                .unwrap_or_default()
                .to_ascii_lowercase();

            let mut adjusted = false;
            if use_low_reasoning
                && (err_msg.contains("reasoning_effort")
                    || err_msg.contains("extra_forbidden")
                    || err_msg.contains("unrecognized")
                    || err_msg.contains("unknown field"))
            {
                use_low_reasoning = false;
                adjusted = true;
            }
            if use_disable_thinking
                && (err_msg.contains("chat_template_kwargs")
                    || err_msg.contains("enable_thinking")
                    || err_msg.contains("extra_forbidden")
                    || err_msg.contains("unrecognized")
                    || err_msg.contains("unknown field"))
            {
                use_disable_thinking = false;
                adjusted = true;
            }
            if active_frame.is_some()
                && (err_msg.contains("image")
                    || err_msg.contains("vision")
                    || err_msg.contains("multimodal")
                    || err_msg.contains("content must be a string"))
            {
                active_frame = None;
                adjusted = true;
            }
            if !adjusted {
                final_pair = Some((st, v));
                break;
            }
        }
        final_pair.ok_or_else(|| "Compatibility retry budget exhausted".to_string())?
    };

    if !status.is_success() {
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|s| s.as_str())
            .unwrap_or("API request failed");
        return Err(format!("HTTP {status}: {msg}"));
    }

    let msg_content = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"));

    let content = if let Some(s) = msg_content.and_then(|c| c.as_str()) {
        s.to_string()
    } else if let Some(arr) = msg_content.and_then(|c| c.as_array()) {
        arr.iter()
            .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        String::new()
    };
    let actual_model = val
        .get("model")
        .and_then(|s| s.as_str())
        .unwrap_or(model)
        .to_string();
    let usage = crate::guards::ModelUsage::from_openai_json(&val);

    Ok((content, actual_model, active_frame.is_some(), usage))
}

fn build_openai_chat_body(
    model: &str,
    sys_prompt: &str,
    user_context: &str,
    frame_b64: Option<&str>,
    disable_thinking_kwarg: bool,
    low_reasoning_effort: bool,
) -> serde_json::Value {
    // json! serializes nested values by reference. Move the large data
    // URL and the finished message into place instead of copying both.
    let user_content = if let Some(b64) = frame_b64 {
        let mut image = serde_json::json!({
            "type": "image_url",
            "image_url": { "detail": "auto" }
        });
        image["image_url"]["url"] = format!("data:image/jpeg;base64,{b64}").into();
        serde_json::Value::Array(vec![
            serde_json::json!({ "type": "text", "text": user_context }),
            image,
        ])
    } else {
        serde_json::Value::from(user_context)
    };

    // Never send `temperature`: OpenAI GPT-5 / GPT-6 / o-series models only allow default (1).
    let mut body = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "system", "content": sys_prompt },
            { "role": "user" }
        ]
    });
    body["messages"][1]["content"] = user_content;

    if low_reasoning_effort && let Some(obj) = body.as_object_mut() {
        obj.insert("reasoning_effort".into(), serde_json::json!("low"));
    }
    if disable_thinking_kwarg && let Some(obj) = body.as_object_mut() {
        obj.insert(
            "chat_template_kwargs".into(),
            serde_json::json!({ "enable_thinking": false }),
        );
    }
    body
}

/// Serialize once for transient retries of this exact body. A changed
/// compatibility option or a text fallback builds a new request.
fn encode_chat_body(
    body: serde_json::Value,
    model: &str,
    system: &str,
    user: &str,
    frame: Option<&str>,
) -> Result<axum::body::Bytes, String> {
    // Leave room for JSON punctuation and common escapes. Underestimates
    // simply grow the Vec. The data URL is already base64.
    let hint = [
        model.len(),
        system.len(),
        user.len(),
        frame.map_or(0, str::len),
    ]
    .into_iter()
    .fold(512usize, usize::saturating_add);
    let mut bytes = Vec::new();
    bytes
        .try_reserve(hint)
        .map_err(|_| "Not enough memory for the model request.")?;
    serde_json::to_writer(&mut bytes, &body).map_err(|_| "Could not encode the model request.")?;
    Ok(bytes.into())
}

fn build_anthropic_body(
    model: &str,
    sys_instructions: &str,
    user_context: &str,
    frame_b64: Option<&str>,
) -> Result<axum::body::Bytes, String> {
    let mut content_blocks = Vec::new();
    if let Some(b64) = frame_b64 {
        content_blocks.push(serde_json::json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/jpeg",
                "data": b64
            }
        }));
    }
    content_blocks.push(serde_json::json!({ "type": "text", "text": user_context }));

    let mut body = serde_json::json!({
        "model": model,
        "max_tokens": 2048,
        "system": [{
            "type": "text",
            "text": sys_instructions,
            "cache_control": { "type": "ephemeral" }
        }],
        "messages": [{ "role": "user" }]
    });
    body["messages"][0]["content"] = serde_json::Value::Array(content_blocks);
    encode_chat_body(body, model, sys_instructions, user_context, frame_b64)
}

async fn query_anthropic(
    api_key: &str,
    model: &str,
    sys_instructions: &str,
    context: ModelContext<'_>,
    frame_b64: Option<&str>,
) -> Result<(String, String, crate::guards::ModelUsage), String> {
    let user_context = context.for_image(frame_b64.is_some());
    let key = crate::credentials::private_api_header(api_key)?;
    let client = crate::credentials::direct_api_client()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| e.to_string())?;

    let body = build_anthropic_body(model, sys_instructions, user_context, frame_b64)?;
    let (status, val) = send_json_with_retry(
        context,
        body,
        || {
            client
                .post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", key.clone())
                .header("anthropic-version", "2023-06-01")
        },
        "Anthropic",
    )
    .await?;
    if !status.is_success() {
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|s| s.as_str())
            .unwrap_or("Anthropic API error");
        return Err(format!("HTTP {status}: {msg}"));
    }

    let text = val
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|arr| {
            arr.iter()
                .find_map(|b| b.get("text").and_then(|t| t.as_str()))
        })
        .unwrap_or("")
        .to_string();
    let usage = crate::guards::ModelUsage::from_anthropic_json(&val);
    Ok((text, model.to_string(), usage))
}

fn build_gemini_body(
    model: &str,
    sys_instructions: &str,
    user_context: &str,
    frame_b64: Option<&str>,
) -> Result<axum::body::Bytes, String> {
    let mut parts = vec![serde_json::json!({
        "text": format!("{sys_instructions}\n\n{user_context}")
    })];
    if let Some(b64) = frame_b64 {
        parts.push(serde_json::json!({
            "inline_data": {
                "mime_type": "image/jpeg",
                "data": b64
            }
        }));
    }

    let mut body = serde_json::json!({ "contents": [{}] });
    body["contents"][0]["parts"] = serde_json::Value::Array(parts);
    encode_chat_body(body, model, sys_instructions, user_context, frame_b64)
}

async fn query_gemini(
    api_key: &str,
    model: &str,
    sys_instructions: &str,
    context: ModelContext<'_>,
    frame_b64: Option<&str>,
) -> Result<(String, String, crate::guards::ModelUsage), String> {
    let user_context = context.for_image(frame_b64.is_some());
    let key = crate::credentials::private_api_header(api_key)?;
    let client = crate::credentials::direct_api_client()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| e.to_string())?;

    let body = build_gemini_body(model, sys_instructions, user_context, frame_b64)?;
    let (status, val) = send_json_with_retry(
        context,
        body,
        || crate::credentials::gemini_request(&client, Some(model), &key),
        "Gemini",
    )
    .await?;
    if !status.is_success() {
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|s| s.as_str())
            .unwrap_or("Gemini API error");
        return Err(format!("Gemini HTTP {status}: {msg}"));
    }
    let text = val
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.get(0))
        .and_then(|p| p.get("text"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let usage = crate::guards::ModelUsage::from_gemini_json(&val);
    Ok((text, model.to_string(), usage))
}

// Retain the legacy file-output fixtures solely to exercise interrupted
// subprocess cleanup. Production requests use the stdio protocol.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_subscription_codex_with_guard<'a>(
    program: &std::path::Path,
    base_args: &[&str],
    out_file: &std::path::Path,
    img_candidate: &std::path::Path,
    sys_instructions: &str,
    user_context: impl Into<ModelContext<'a>>,
    frame_jpeg: Option<&[u8]>,
    has_screenshot: bool,
) -> Result<(String, String, String, bool), String> {
    run_subscription_codex_with_timeout(
        program,
        base_args,
        out_file,
        img_candidate,
        sys_instructions,
        user_context,
        frame_jpeg,
        has_screenshot,
        Duration::from_secs(60),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_subscription_codex_with_timeout<'a>(
    program: &std::path::Path,
    base_args: &[&str],
    out_file: &std::path::Path,
    img_candidate: &std::path::Path,
    sys_instructions: &str,
    user_context: impl Into<ModelContext<'a>>,
    frame_jpeg: Option<&[u8]>,
    has_screenshot: bool,
    wait_budget: Duration,
) -> Result<(String, String, String, bool), String> {
    // `P1 · Subscription screenshot cleanup` + `P0-L`: Own BOTH `out_file` and any masked
    // screenshot temp file inside `TempCaptureCleanupGuard` BEFORE spawning or awaiting stdin /
    // child completion, so `tokio::select!` mission cancellation immediately kills & reaps the
    // subprocess, truncates both files to `0` bytes, and unlinks them (or hands off to the async
    // quarantine reaper if un-reapable)!
    let mut cleanup_guard = slipstream_macos::TempCaptureCleanupGuard::new(out_file.to_path_buf());
    let temp_img_path = if has_screenshot && let Some(bytes) = frame_jpeg.filter(|b| b.len() > 256)
    {
        cleanup_guard.add_associated_path(img_candidate.to_path_buf());
        let write_ok = {
            #[cfg(unix)]
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .mode(0o600)
                    .open(img_candidate)
                    .and_then(|mut f| f.write_all(bytes))
                    .is_ok()
            }
            #[cfg(not(unix))]
            {
                std::fs::write(img_candidate, bytes).is_ok()
            }
        };
        if write_ok {
            Some(img_candidate.to_path_buf())
        } else {
            None
        }
    } else {
        None
    };

    let mut cmd = tokio::process::Command::new(program);
    cmd.kill_on_drop(true);
    cmd.args(base_args);
    cmd.args(["-o", &out_file.to_string_lossy()]);
    if let Some(ref img_p) = temp_img_path {
        cmd.args(["-i", &img_p.to_string_lossy()]);
    }
    cmd.arg("-");
    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let stdin_pipe = child.stdin.take();
    cleanup_guard.attach_child(child);

    // `P1 · Subscription screenshot cleanup`: `cleanup_guard` (`TempCaptureCleanupGuard`) is the
    // SOLE owner of killing/reaping `child`, zero-byte truncation scrubbing, unlinking, and
    // failed-scrub quarantine for BOTH `out_file` and `img_candidate` across normal completion,
    // non-zero exit, internal timeout, and `tokio::select!` cancellation!
    // Include asynchronous `stdin.write_all(...)` INSIDE `tokio::time::timeout(wait_budget, ...)`
    // so a stalled subprocess that stops consuming stdin on a >64 KB payload cannot hang!
    let attached_img = temp_img_path.is_some();
    let user_context = user_context.into().for_image(attached_img);
    let full_stdin = format!("{sys_instructions}\n\n{user_context}");
    let wait_res = tokio::time::timeout(wait_budget, async {
        if let Some(mut stdin) = stdin_pipe {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(full_stdin.as_bytes()).await;
            drop(stdin);
        }
        cleanup_guard.wait_current_child().await
    })
    .await;
    let status = match wait_res {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return Err(format!("Codex subscription process error: {e}"));
        }
        Err(_) => {
            return Err("Codex subscription request timed out".to_string());
        }
    };
    let reply = validate_codex_process_output(status.success(), &status.to_string(), out_file)?;
    Ok((
        reply,
        "ChatGPT Subscription (Codex)".into(),
        "Gear 3 · Connected Plan".into(),
        attached_img,
    ))
}

#[cfg(test)]
pub(crate) fn validate_codex_process_output(
    exit_ok: bool,
    status_desc: &str,
    out_file: &std::path::Path,
) -> Result<String, String> {
    if !exit_ok {
        return Err(format!(
            "Codex subscription exited with non-zero status ({status_desc})"
        ));
    }
    let reply = std::fs::read_to_string(out_file)
        .map_err(|e| format!("Codex subscription produced no readable output: {e}"))?;
    if reply.trim().is_empty() {
        return Err("Codex subscription returned an empty response".to_string());
    }
    Ok(reply)
}

fn select_local_model<'a>(
    models: &'a [String],
    preferred: Option<&'a str>,
    explicit_endpoint: bool,
) -> Option<&'a str> {
    if let Some(preferred) = preferred {
        // A user-configured URL can serve a private alias. During discovery
        // only send to a runtime that actually listed the selection.
        return (explicit_endpoint || models.iter().any(|m| m == preferred)).then_some(preferred);
    }
    models
        .iter()
        .find(|m| model_supports_vision_heuristic(m))
        .or_else(|| models.first())
        .map(String::as_str)
}

async fn query_local_airgap(
    creds: &StoredCredentials,
    sys_instructions: ModelInstructions<'_>,
    user_context: ModelContext<'_>,
    frame_b64: Option<&str>,
) -> Result<(String, String, String, bool, crate::guards::ModelUsage), String> {
    let runtimes = crate::credentials::local_runtimes(&creds.local_server_url)?;
    let explicit_endpoint = !creds.local_server_url.trim().is_empty();
    let preferred_model = creds
        .local_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let probe_client = crate::credentials::local_client()
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_millis(2000))
        .build()
        .map_err(|e| e.to_string())?;

    // Stop at the first suitable runtime. Only the picker needs a complete
    // catalog. Never fan out a prompt or screenshot.
    let mut chosen_runtime = None;
    for server in runtimes {
        if let Some(models) = server.models(&probe_client).await
            && let Some(model) = select_local_model(&models, preferred_model, explicit_endpoint)
        {
            chosen_runtime = Some((server.label, server.base, server.ollama, model.to_owned()));
            break;
        }
    }

    let (runtime_label, base_url, is_ollama, chosen_model) = chosen_runtime.ok_or_else(|| {
        if explicit_endpoint {
            return "The configured local server did not return a usable model list. Check the URL and start the server.".into();
        }
        if preferred_model.is_some() {
            return "No detected local server listed the selected model. Start it or choose a different model in Models.".into();
        }
        "No local model server responded on loopback (checked Ollama :11434, LM Studio :1234, llama.cpp :8080, vLLM/MLX :8000, Jan :1337). Start a local server or configure a custom loopback URL in Models.".to_string()
    })?;

    if !is_ollama {
        let (content, actual_model, used_vision, usage) = query_openai_compatible(
            &base_url,
            None,
            &chosen_model,
            sys_instructions,
            user_context,
            frame_b64,
            true,
        )
        .await?;
        return Ok((
            content,
            actual_model,
            format!("Gear 2 · Local ({runtime_label})"),
            used_vision,
            usage,
        ));
    }

    query_ollama(
        &base_url,
        chosen_model,
        sys_instructions,
        user_context,
        frame_b64,
    )
    .await
}

fn build_ollama_body(
    model: &str,
    sys_instructions: &str,
    user_context: &str,
    frame_b64: Option<&str>,
) -> Result<axum::body::Bytes, String> {
    let mut body = serde_json::json!({
        "model": model,
        "stream": false,
        "think": false,
        "messages": [
            { "role": "system", "content": sys_instructions },
            { "role": "user", "content": user_context }
        ]
    });
    if let Some(b64) = frame_b64 {
        body["messages"][1]["images"] = serde_json::json!([b64]);
    }
    encode_chat_body(body, model, sys_instructions, user_context, frame_b64)
}

async fn query_ollama(
    base_url: &str,
    chosen_model: String,
    sys_instructions: ModelInstructions<'_>,
    user_context: ModelContext<'_>,
    frame_b64: Option<&str>,
) -> Result<(String, String, String, bool, crate::guards::ModelUsage), String> {
    let client = crate::credentials::local_client()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| e.to_string())?;

    let mut attached_img = frame_b64.is_some() && model_supports_vision_heuristic(&chosen_model);
    let chat_url = format!("{}/api/chat", base_url.trim_end_matches('/'));
    for attempt in 0..2 {
        let frame = frame_b64.filter(|_| attached_img);
        let body = build_ollama_body(
            &chosen_model,
            sys_instructions.text(),
            user_context.for_image(attached_img),
            frame,
        )?;
        let (status, val) =
            send_json_with_retry(user_context, body, || client.post(&chat_url), "Ollama").await?;
        if status.is_success() {
            let content = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string();
            let usage = crate::guards::ModelUsage::from_ollama_json(&val);
            return Ok((
                content,
                chosen_model,
                "Gear 2 · Local (Ollama)".into(),
                attached_img,
                usage,
            ));
        }
        let err_msg = val
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("Ollama request failed");
        if attempt == 0
            && attached_img
            && (err_msg.to_ascii_lowercase().contains("image")
                || err_msg.to_ascii_lowercase().contains("vision")
                || err_msg.to_ascii_lowercase().contains("multimodal"))
        {
            attached_img = false;
            continue;
        }
        return Err(format!("Ollama HTTP {status}: {err_msg}"));
    }

    Err("Ollama local request failed".into())
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelConnectionTestResult {
    pub ok: bool,
    pub envelope: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub latency_ms: u64,
    pub message: String,
    pub hint: Option<String>,
}

fn prepare_model_probe(
    creds: &StoredCredentials,
    override_envelope: Option<&str>,
    override_provider: Option<&str>,
    override_model: Option<&str>,
) -> Result<StoredCredentials, &'static str> {
    let requested = override_provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let envelope = match override_envelope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(source) => source.to_ascii_lowercase(),
        // A loopback-only probe must never inherit a paid or remote route.
        None if requested.as_deref() == Some("local") => "local".into(),
        None => creds.effective_envelope(),
    };
    let provider = requested.as_deref().unwrap_or(match envelope.as_str() {
        "cloud" => &creds.active_provider,
        source => source,
    });
    match (envelope.as_str(), provider) {
        ("local", "local")
        | ("remote", "remote")
        | ("subscription", "subscription")
        | ("cloud", "openai" | "anthropic" | "gemini" | "custom") => {}
        _ => return Err("Choose a matching model source and provider before testing."),
    }
    if envelope == "subscription" && override_model.is_some_and(|m| !m.trim().is_empty()) {
        return Err("Codex chooses the subscription model. Omit the model override.");
    }
    let mut probe = creds.clone();
    if envelope != "subscription" {
        probe.select_provider_model(Some(provider), override_model);
    }
    probe.selected_envelope = Some(envelope);
    Ok(probe)
}

pub async fn test_model_connection(
    creds: &StoredCredentials,
    override_envelope: Option<&str>,
    override_provider: Option<&str>,
    override_model: Option<&str>,
) -> ModelConnectionTestResult {
    let probe_creds =
        match prepare_model_probe(creds, override_envelope, override_provider, override_model) {
            Ok(probe) => probe,
            Err(message) => {
                return ModelConnectionTestResult {
                    ok: false,
                    envelope: override_envelope
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| creds.effective_envelope()),
                    provider: override_provider.unwrap_or_default().trim().into(),
                    model: String::new(),
                    endpoint: String::new(),
                    latency_ms: 0,
                    message: message.into(),
                    hint: None,
                };
            }
        };
    let envelope = probe_creds.effective_envelope();
    let provider = match envelope.as_str() {
        "local" => "local".to_string(),
        "remote" => "remote".to_string(),
        "subscription" => "subscription".to_string(),
        _ => probe_creds.active_provider.clone(),
    };
    let endpoint = match envelope.as_str() {
        "local" => {
            if probe_creds.local_server_url.trim().is_empty() {
                "auto-detect loopback (127.0.0.1)".into()
            } else {
                probe_creds.local_server_url.clone()
            }
        }
        "remote" => probe_creds.remote_server_url.clone(),
        "subscription" => "local Codex CLI / ChatGPT".into(),
        _ => match probe_creds.active_provider.as_str() {
            "openai" => "https://api.openai.com/v1".into(),
            "anthropic" => "https://api.anthropic.com/v1".into(),
            "gemini" => "https://generativelanguage.googleapis.com/v1beta".into(),
            _ => probe_creds.custom_base_url.clone(),
        },
    };
    let expected_model = match envelope.as_str() {
        "local" => probe_creds
            .local_model
            .clone()
            .unwrap_or_else(|| "auto".into()),
        "remote" => probe_creds
            .remote_model
            .clone()
            .unwrap_or_else(|| "qwen3-vl-8b".into()),
        "subscription" => "codex".into(),
        _ => probe_creds.model_for_provider(&probe_creds.active_provider),
    };

    let t0 = Instant::now();
    match query_main_model(
        &probe_creds,
        ModelInstructions::ConnectionTest,
        "Ping. Reply with OK.".into(),
        None,
    )
    .await
    {
        Ok((reply, used_model, _gear, _)) => {
            let ms = t0.elapsed().as_millis() as u64;
            let ok = reply.trim().eq_ignore_ascii_case("OK") && !used_model.trim().is_empty();
            ModelConnectionTestResult {
                ok,
                envelope,
                provider,
                endpoint,
                latency_ms: ms,
                message: if ok {
                    let elapsed = if ms == 0 {
                        "<1 ms".to_owned()
                    } else {
                        format!("{ms} ms")
                    };
                    format!("Connected to {used_model} ({elapsed})")
                } else {
                    "Server responded, but the model did not confirm the test.".into()
                },
                model: used_model,
                hint: None,
            }
        }
        Err(err) => {
            let ms = t0.elapsed().as_millis() as u64;
            let low = err.to_ascii_lowercase();
            let hint = if low.contains("401") || low.contains("403") || low.contains("unauthorized")
            {
                Some("Check your API key or bearer token and save again.".into())
            } else if low.contains("404") || low.contains("model_not_found") {
                Some("The selected model ID was not found on this endpoint. Pick a live model from the list or type the exact model ID.".into())
            } else if low.contains("no local model server") {
                Some("Start Ollama, LM Studio, llama-server, or vLLM locally, or enter your custom loopback URL.".into())
            } else if low.contains("network") || low.contains("connect") {
                Some("Verify the server URL, port, and that the host is reachable from this machine.".into())
            } else {
                None
            };
            ModelConnectionTestResult {
                ok: false,
                envelope,
                provider,
                model: expected_model,
                endpoint,
                latency_ms: ms,
                message: err,
                hint,
            }
        }
    }
}

pub(crate) fn reply_requests_continuation(raw: &str) -> bool {
    raw.lines().any(|line| {
        let trimmed = line.trim();
        trimmed
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("# continue"))
            && trimmed
                .as_bytes()
                .get(10)
                .is_none_or(|b| *b == b':' || b.is_ascii_whitespace())
    })
}

pub(crate) fn is_pure_open_app_prompt(prompt: &str) -> bool {
    let low = prompt.trim().to_ascii_lowercase();
    for prefix in ["open ", "launch ", "switch to ", "focus ", "bring up ", "pull up "] {
        if let Some(rest) = low.strip_prefix(prefix) {
            let clean = rest.trim().trim_end_matches(['.', '!']);
            let words = clean.split_whitespace().count();
            if words > 0
                && words <= 3
                && !clean.contains(" and ")
                && !clean.contains(" then ")
                && !clean.contains(" to ")
                && !clean.contains(':')
            {
                return true;
            }
        }
    }
    false
}

pub fn extract_dsl_and_summary(raw: &str, fallback_prompt: &str) -> (String, String, Vec<String>) {
    let mut dsl_lines = Vec::new();
    let mut apps_to_open = Vec::new();
    let mut summary_lines: Vec<String> = Vec::new();
    let mut prose_lines: Vec<String> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# summary:") {
            let clean = rest.trim();
            if !clean.is_empty() {
                summary_lines.push(clean.to_string());
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        // Native FlashCUA RIL support (`«click!511,413»`, `«type!"..."»`, `«key!cmd,l»`, `«done!"..."»`)
        let ril_events = slipstream_compat::extract_ril_events(trimmed);
        if !ril_events.is_empty() {
            for ev in ril_events {
                match slipstream_compat::parse_ril_event(&ev, None) {
                    Some(slipstream_compat::RilOutcome::DslLines(lines)) => {
                        for l in lines {
                            if l == "open_app" || l.starts_with("open_app ") {
                                let rest = l.strip_prefix("open_app").unwrap_or("");
                                let arg = slipstream_core::normalize_app_target_argument(rest);
                                if arg.is_empty() {
                                    if !apps_to_open.iter().any(|e: &String| e.is_empty()) {
                                        apps_to_open.push(String::new());
                                    }
                                } else if !apps_to_open
                                    .iter()
                                    .any(|e: &String| !e.is_empty() && same_canonical_app(e, &arg))
                                {
                                    apps_to_open.push(arg);
                                }
                            } else {
                                dsl_lines.push(l);
                            }
                        }
                    }
                    Some(slipstream_compat::RilOutcome::Done(msg)) if !msg.is_empty() => {
                        summary_lines.push(msg);
                    }
                    Some(slipstream_compat::RilOutcome::Fail(msg)) if !msg.is_empty() => {
                        summary_lines.push(msg);
                    }
                    _ => {}
                }
            }
            continue;
        }
        if let Some(outcome) = slipstream_compat::parse_ril_event(trimmed, None) {
            match outcome {
                slipstream_compat::RilOutcome::DslLines(lines) => {
                    for l in lines {
                        if l == "open_app" || l.starts_with("open_app ") {
                            let rest = l.strip_prefix("open_app").unwrap_or("");
                            let arg = slipstream_core::normalize_app_target_argument(rest);
                            if arg.is_empty() {
                                if !apps_to_open.iter().any(|e: &String| e.is_empty()) {
                                    apps_to_open.push(String::new());
                                }
                            } else if !apps_to_open
                                .iter()
                                .any(|e: &String| !e.is_empty() && same_canonical_app(e, &arg))
                            {
                                apps_to_open.push(arg);
                            }
                        } else {
                            dsl_lines.push(l);
                        }
                    }
                }
                slipstream_compat::RilOutcome::Done(msg) if !msg.is_empty() => {
                    summary_lines.push(msg);
                }
                slipstream_compat::RilOutcome::Fail(msg) if !msg.is_empty() => {
                    summary_lines.push(msg);
                }
                _ => {}
            }
            continue;
        }
        let first_tok = trimmed.split_whitespace().next().unwrap_or("");
        if first_tok.eq_ignore_ascii_case("open_app") || first_tok.eq_ignore_ascii_case("focus") {
            let arg = slipstream_core::normalize_app_target_argument(&trimmed[first_tok.len()..]);
            if arg.is_empty() {
                if !apps_to_open
                    .iter()
                    .any(|existing: &String| existing.is_empty())
                {
                    apps_to_open.push(String::new());
                }
            } else if !apps_to_open
                .iter()
                .any(|existing: &String| !existing.is_empty() && same_canonical_app(existing, &arg))
            {
                apps_to_open.push(arg);
            }
            continue;
        }
        let low_tok = first_tok.to_ascii_lowercase();
        let has_rest = trimmed[first_tok.len()..].chars().any(char::is_whitespace);
        let is_action_verb = matches!(
            low_tok.as_str(),
            "click"
                | "right_click"
                | "context_click"
                | "double_click"
                | "release"
                | "stop"
                | "hangup"
                | "confirm.cancel"
        ) || (has_rest
            && matches!(
                low_tok.as_str(),
                "move"
                    | "drag"
                    | "scroll"
                    | "press"
                    | "hotkey"
                    | "text"
                    | "type"
                    | "paste_tsv"
                    | "sleep"
                    | "wait"
                    | "confirm"
            ));
        if is_action_verb {
            dsl_lines.push(trimmed.to_string());
        } else {
            prose_lines.push(trimmed.to_string());
        }
    }

    let mut summary = if !summary_lines.is_empty() {
        summary_lines.join("\n")
    } else if dsl_lines.is_empty() && !prose_lines.is_empty() {
        prose_lines.join("\n")
    } else {
        prose_lines.into_iter().next().unwrap_or_default()
    };

    let script = if dsl_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", dsl_lines.join("\n"))
    };

    if summary.is_empty() {
        summary = if !apps_to_open.is_empty() && dsl_lines.is_empty() {
            format!("Opened {}", apps_to_open.join(", "))
        } else if dsl_lines.is_empty() {
            "Completed inspection".into()
        } else {
            format!("Executed: {fallback_prompt}")
        };
    }

    (script, summary, apps_to_open)
}

/// Detects multi-application switch sequences or mid-script `open_app`/`focus` lines appearing
/// AFTER any action command (`P0-F`), preventing `extract_dsl_and_summary` from ever running
/// actions intended for App 1 inside App 2!
pub(crate) fn has_interleaved_or_multi_app_switches(raw: &str) -> bool {
    let mut distinct_canon_apps: Vec<String> = Vec::new();
    let mut saw_action = false;

    // Expand any FlashCUA RIL events (bracketed `«...»` or bare `verb!...`) into
    // normalized DSL lines so interleaved/multi-app RIL sequences cannot bypass `P0-F`.
    let mut expanded_lines: Vec<String> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") || trimmed.starts_with('#') {
            continue;
        }
        let rils = slipstream_compat::extract_ril_events(trimmed);
        if !rils.is_empty() {
            for ev in rils {
                if let Some(slipstream_compat::RilOutcome::DslLines(lines)) =
                    slipstream_compat::parse_ril_event(&ev, None)
                {
                    expanded_lines.extend(lines);
                }
            }
            continue;
        }
        if let Some(slipstream_compat::RilOutcome::DslLines(lines)) =
            slipstream_compat::parse_ril_event(trimmed, None)
        {
            expanded_lines.extend(lines);
            continue;
        }
        expanded_lines.push(trimmed.to_string());
    }

    for line in &expanded_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") || trimmed.starts_with('#') {
            continue;
        }
        let first_tok = trimmed.split_whitespace().next().unwrap_or("");
        if first_tok.eq_ignore_ascii_case("open_app") || first_tok.eq_ignore_ascii_case("focus") {
            let arg_owned =
                slipstream_core::normalize_app_target_argument(&trimmed[first_tok.len()..]);
            let arg = arg_owned.as_str();
            if saw_action {
                return true;
            }
            if !arg.is_empty() {
                let canon = canonicalize_app_name_for_signature(arg);
                if !distinct_canon_apps.contains(&canon) {
                    distinct_canon_apps.push(canon);
                    if distinct_canon_apps.len() > 1 {
                        return true;
                    }
                }
            }
            continue;
        }
        let low_tok = first_tok.to_ascii_lowercase();
        let has_rest = trimmed[first_tok.len()..].chars().any(char::is_whitespace);
        let is_action_verb = matches!(
            low_tok.as_str(),
            "click"
                | "right_click"
                | "context_click"
                | "double_click"
                | "release"
                | "stop"
                | "hangup"
                | "confirm.cancel"
        ) || (has_rest
            && matches!(
                low_tok.as_str(),
                "move"
                    | "drag"
                    | "scroll"
                    | "press"
                    | "hotkey"
                    | "text"
                    | "type"
                    | "paste_tsv"
                    | "sleep"
                    | "wait"
                    | "confirm"
            ));
        if is_action_verb {
            saw_action = true;
        }
    }
    false
}

// Drop only the pending model request after Stop. Keep the shared model
// alive and let the caller finish the usual input lease teardown. Cancellation
// is separate from model errors so it never starts a fallback or marks a
// healthy local server unavailable. Never use this wrapper for input dispatch.
async fn wait_for_turn_request<T>(
    request: impl std::future::Future<Output = T>,
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
    turn_fence: Option<&dyn slipstream_core::ActuationFence>,
) -> Result<T, String> {
    tokio::pin!(request);
    // A wake can advance from a model listing to sending the prompt, or
    // start a compatibility retry. Check before resuming the future even
    // if it wakes sooner than our fallback timer.
    let guarded = std::future::poll_fn(|cx| {
        verify_turn_not_cancelled(mac, orch, admission_gen, admission_epoch)?;
        if let Some(fence) = turn_fence {
            fence.check_cancel_fast().map_err(|e| e.to_string())?;
        }
        request.as_mut().poll(cx).map(Ok)
    });
    tokio::pin!(guarded);
    loop {
        tokio::select! {
            biased;
            result = &mut guarded => return result,
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }
}

fn verify_turn_and_fence_active(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
    turn_fence: Option<&dyn slipstream_core::ActuationFence>,
) -> Result<(), String> {
    verify_turn_not_cancelled(mac, orch, admission_gen, admission_epoch)?;
    if let Some(f) = turn_fence {
        f.check_cancel_fast().map_err(|e| e.to_string())?;
        f.check_active().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn verify_turn_not_cancelled(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
) -> Result<(), String> {
    if orch.current_generation() != admission_gen
        || mac.current_cancel_epoch() != admission_epoch
        || mac.poll_escape_kill()
    {
        return Err("Cancelled before dispatch (Stop / barge-in received during planning).".into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_dsl_plan(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
    dsl_script: &str,
    summary: String,
    gear_label: &str,
    model_used: String,
    target_app: &str,
    bound: Option<&BoundProcessIdentity>,
    mode: OperatingMode,
    ax_elements: &[AxElement],
    s1_scores: &[SystemOneSafetyScore],
    turn_fence: Option<&dyn slipstream_core::ActuationFence>,
    t0: Instant,
) -> Result<AgentTurnResponse, String> {
    dispatch_dsl_plan_opts_fenced(
        mac,
        orch,
        admission_gen,
        admission_epoch,
        dsl_script,
        summary,
        gear_label,
        model_used,
        target_app,
        bound,
        mode,
        ax_elements,
        s1_scores,
        false,
        turn_fence,
        t0,
        None,
    )
    .await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn activate_extracted_apps_once(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    apps_to_open: &[String],
    switched_to_different_app: bool,
    visible_windows: &[slipstream_core::WindowSummary],
    speculative_activated_app: Option<&str>,
    admission_gen: u64,
    admission_epoch: u64,
) -> Result<(), String> {
    activate_extracted_apps_once_returning_identity(
        mac,
        orch,
        apps_to_open,
        switched_to_different_app,
        visible_windows,
        speculative_activated_app,
        None,
        admission_gen,
        admission_epoch,
        None,
    )
    .await
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn activate_extracted_apps_once_returning_identity(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    apps_to_open: &[String],
    switched_to_different_app: bool,
    visible_windows: &[slipstream_core::WindowSummary],
    speculative_activated_app: Option<&str>,
    speculative_activated_bound: Option<&BoundProcessIdentity>,
    admission_gen: u64,
    admission_epoch: u64,
    turn_fence: Option<&dyn slipstream_core::ActuationFence>,
) -> Result<Option<BoundProcessIdentity>, String> {
    let mut activated_canon: Vec<String> = Vec::new();
    let mut last_bound: Option<BoundProcessIdentity> = None;
    for app_name in apps_to_open {
        let canon = canonicalize_app_name_for_signature(app_name);
        if activated_canon.contains(&canon) {
            continue;
        }
        activated_canon.push(canon);
        // `P0-F` + `P1`: Require ACTUAL current keyboard focus (`w.is_focused` in `visible_windows`,
        // WITHOUT trusting earlier `speculative_activated_app` if focus changed during planning!)
        // before treating `app_name` as already frontmost!
        let _ = speculative_activated_app;
        let expected_spec_bound =
            speculative_activated_bound.filter(|sb| same_canonical_app(&sb.app_name, app_name));
        let front_match = (!switched_to_different_app)
            .then(|| {
                visible_windows.iter().find(|w| {
                    w.is_focused
                        && !w.app_name.eq_ignore_ascii_case("Slipstream")
                        && same_canonical_app(&w.app_name, app_name)
                        && expected_spec_bound.is_none_or(|sb| {
                            w.owner_pid == sb.pid && w.start_time_ticks == sb.start_time_ticks
                        })
                })
            })
            .flatten();
        if let Some(fw) = front_match {
            if fw.owner_pid > 0 && fw.start_time_ticks > 0 {
                last_bound = Some(BoundProcessIdentity {
                    pid: fw.owner_pid,
                    start_time_ticks: fw.start_time_ticks,
                    app_name: fw.app_name.clone(),
                    bundle_or_exe: fw.app_name.clone(),
                });
            }
            continue;
        }
        verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
        let existing_b = if let Some(sb) = expected_spec_bound {
            Some(sb.clone())
        } else if visible_windows
            .iter()
            .any(|w| same_canonical_app(&w.app_name, app_name))
        {
            Some(resolve_named_window_strict(app_name, visible_windows)?)
        } else {
            None
        };
        let act_b = mac
            .activate_bound_or_named_application_returning_identity(
                existing_b.as_ref(),
                app_name,
                admission_epoch,
                turn_fence,
            )
            .await
            .map_err(|e| e.to_string())?;
        verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
        last_bound = act_b.or(existing_b);
    }
    Ok(last_bound)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_dsl_plan_opts(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
    dsl_script: &str,
    summary: String,
    gear_label: &str,
    model_used: String,
    target_app: &str,
    bound: Option<&BoundProcessIdentity>,
    mode: OperatingMode,
    ax_elements: &[AxElement],
    s1_scores: &[SystemOneSafetyScore],
    already_activated: bool,
    t0: Instant,
) -> Result<AgentTurnResponse, String> {
    dispatch_dsl_plan_opts_fenced(
        mac,
        orch,
        admission_gen,
        admission_epoch,
        dsl_script,
        summary,
        gear_label,
        model_used,
        target_app,
        bound,
        mode,
        ax_elements,
        s1_scores,
        already_activated,
        None,
        t0,
        None,
    )
    .await
}

// A successful key event cannot tell us what the destination inserted.
// Parse the DSL itself so quoted text, labels and model claims never count.
fn plan_requests_paste(plan: &[String]) -> bool {
    use slipstream_compat::parse_canonical_chord;

    let mut parser = IncrementalDslParser::default();
    plan.iter()
        .any(|line| match parser.parse_and_track_line(line) {
            Ok(DslCommand::PasteTsv { .. }) => true,
            Ok(DslCommand::Hotkey { chord } | DslCommand::Press { key: chord }) => {
                // Command may also have been pressed separately. The parser
                // tracks its aliases and clears them on release.
                parse_canonical_chord(&chord, true).is_ok_and(|key| {
                    key.key == "v"
                        && (key.cmd
                            || parser.held.keys.iter().any(|held| {
                                parse_canonical_chord(held, true).is_ok_and(|k| k.key == "cmd")
                            }))
                })
            }
            _ => false,
        })
}

// Apply only after handling confirmation and explicit stops. A terminal
// command can be applied without executing the remainder of its plan.
fn plan_receipt(
    mode: OperatingMode,
    plan: &[String],
    outcomes: &[StepOutcome],
    summary: String,
) -> (String, Option<PlanStatus>, bool) {
    if matches!(mode, OperatingMode::Guide | OperatingMode::DryRun) {
        return (
            format!("Preview — {summary}"),
            Some(PlanStatus::Preview),
            false,
        );
    }
    let dispatched = !plan.is_empty()
        && outcomes.len() == plan.len()
        && outcomes
            .iter()
            .all(|o| matches!(o, StepOutcome::Executed(r) if r.applied && !r.dry_run));
    if !dispatched {
        return (
            "Stopped before all steps were confirmed.".into(),
            Some(PlanStatus::Stopped),
            false,
        );
    }
    if plan_requests_paste(plan) {
        return (
            "I sent the paste shortcut. I couldn’t verify the result. Check the destination before trying again.".into(),
            Some(PlanStatus::Unverified),
            true,
        );
    }
    (summary, None, true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_dsl_plan_opts_fenced(
    mac: &MacOsBackend,
    orch: &Orchestrator<MacOsBackend>,
    admission_gen: u64,
    admission_epoch: u64,
    dsl_script: &str,
    summary: String,
    gear_label: &str,
    model_used: String,
    target_app: &str,
    bound: Option<&BoundProcessIdentity>,
    mode: OperatingMode,
    ax_elements: &[AxElement],
    s1_scores: &[SystemOneSafetyScore],
    already_activated: bool,
    turn_fence: Option<&dyn slipstream_core::ActuationFence>,
    t0: Instant,
    post_controls: Option<slipstream_macos::ButtonRefresh>,
) -> Result<AgentTurnResponse, String> {
    let dsl_plan: Vec<String> = dsl_script
        .lines()
        .map(str::trim)
        // Keep the receipt count aligned with IncrementalDslParser.
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("```"))
        .map(String::from)
        .collect();

    if mode == OperatingMode::Guide {
        return Ok(AgentTurnResponse {
            summary: format!("Preview — {summary}"),
            dsl_plan,
            gear_used: gear_label.to_string(),
            model_used,
            plan_status: Some(PlanStatus::Preview),
            history_scope: None,
            executed_live: false,
            needs_permission: None,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            telemetry: TelemetryStages::default(),
            needs_mission_continuation: false,
            has_teardown_warning: false,
        });
    }

    verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
    let entry_epoch = admission_epoch;
    let expected_gen = admission_gen;

    let normalized_dsl = dsl_plan.join("\n") + "\n";
    let pure_open = dsl_is_pure_open_app(&normalized_dsl);

    let mut post_activation_bound: Option<BoundProcessIdentity> = bound.cloned();
    if mode == OperatingMode::Drive && !already_activated && !pure_open {
        let mut activation_bound: Option<BoundProcessIdentity> = bound.cloned();
        let focus_name = if let Some(b) = bound {
            b.app_name.clone()
        } else if !is_generic_target_scope(target_app) {
            if mac.is_live_injection() || mac.has_synthetic_windows_override() {
                let wins = mac.list_visible_windows().await.unwrap_or_default();
                if wins
                    .iter()
                    .any(|w| same_canonical_app(&w.app_name, target_app))
                {
                    activation_bound = Some(resolve_named_window_strict(target_app, &wins)?);
                }
            }
            target_app.to_string()
        } else if mac.is_live_injection() || mac.has_synthetic_windows_override() {
            // `P0-F`: Under `Whole screen` / generic scope with no explicitly mentioned app,
            // NEVER guess `visible_windows[0]` when foreground ownership is unavailable or
            // belongs to a filtered nonzero-layer system dialog, AND preserve `(owner_pid, start_time_ticks)`!
            let wins = mac.list_visible_windows().await.unwrap_or_default();
            let verified_win = resolve_verified_front_user_window(&wins).ok_or_else(|| {
                "Foreground application could not be verified; refusing to guess target window."
                    .to_string()
            })?;
            if verified_win.owner_pid == 0 || verified_win.start_time_ticks == 0 {
                return Err(format!(
                    "Focused application \"{}\" lacks verified process identity (fail-closed)",
                    verified_win.app_name
                ));
            }
            activation_bound = Some(BoundProcessIdentity {
                pid: verified_win.owner_pid,
                start_time_ticks: verified_win.start_time_ticks,
                app_name: verified_win.app_name.clone(),
                bundle_or_exe: verified_win.app_name.clone(),
            });
            verified_win.app_name.clone()
        } else {
            target_app.to_string()
        };
        if !slipstream_core::is_reserved_non_activatable_app_target(&focus_name) {
            let launched_or_verified = mac
                .activate_bound_or_named_application_returning_identity(
                    activation_bound.as_ref(),
                    &focus_name,
                    admission_epoch,
                    turn_fence,
                )
                .await
                .map_err(|e| e.to_string())?;
            if post_activation_bound.is_none() {
                post_activation_bound = launched_or_verified.or(activation_bound);
            }
        }
        verify_turn_and_fence_active(mac, orch, admission_gen, admission_epoch, turn_fence)?;
    }

    let mut refreshed_drive_ax: Option<Vec<AxElement>> = None;
    if (mode == OperatingMode::Drive || mode == OperatingMode::Background)
        && !pure_open
        && mac.is_live_injection()
    {
        const CLICK_CHANGED: &str = "The target may have changed. No click was sent.";
        let click_pin = || {
            turn_fence
                .and_then(|f| f.click_constraint())
                .and_then(|slot| slot.get())
        };
        // For a single visual click the supervised worker can provide
        // the equivalent final AX snapshot at the post-capture boundary.
        // Any disagreement fails closed, even if a new snapshot could succeed.
        let checked = if let Some(controls) = post_controls {
            if mode != OperatingMode::Background || dsl_plan.len() != 1 {
                return Err("Invalid visual click scope. No input was sent.".into());
            }
            let pin = click_pin().ok_or("The verified click target is missing.")?;
            let owner = post_activation_bound
                .as_ref()
                .ok_or("The verified app is missing.")?;
            controls
                .consume(mac, owner, ax_elements, pin)
                .map_err(|e| e.to_string())?
        } else {
            None
        };
        let fresh = if let Some(verified) = checked {
            verified
        } else {
            mac.snapshot_accessibility_for_turn(post_activation_bound.as_ref(), turn_fence)
                .await
                .map_err(|e| match e {
                    PlatformError::TargetObstructedOrChanged if click_pin().is_some() => {
                        CLICK_CHANGED.to_owned()
                    }
                    other => format!("Failed to revalidate controls after activation: {other}"),
                })?
        };
        if let Some(pin) = click_pin()
            && (!pin.is_current(mac.ax_worker_generation()) || ax_elements != fresh)
        {
            return Err(CLICK_CHANGED.into());
        }
        crate::mission::verify_refreshed_targets(&normalized_dsl, ax_elements, &fresh)?;
        refreshed_drive_ax = Some(fresh);
    }

    let strict_bound = if mode == OperatingMode::Background {
        let wins = if bound.is_some() {
            mac.background_windows(None)
        } else {
            mac.list_visible_windows().await.unwrap_or_default()
        };
        Some(resolve_background_bound_strict(target_app, bound, &wins)?)
    } else if mode == OperatingMode::Drive
        && !pure_open
        && (mac.is_live_injection() || mac.has_synthetic_windows_override())
    {
        let wins = mac.list_visible_windows().await.unwrap_or_default();
        let resolved = if let Some(ref obs_b) = post_activation_bound {
            mac.verify_bound_window_rect(obs_b)
                .map_err(|e| e.to_string())?;
            Some(obs_b.clone())
        } else if !is_generic_target_scope(target_app) {
            Some(resolve_named_window_strict(target_app, &wins)?)
        } else {
            Some(resolve_current_window_strict(&wins)?)
        };
        if let Some(ref b) = resolved {
            let front_win = if mac.is_live_injection() {
                wins.iter().find(|w| w.is_focused)
            } else {
                resolve_verified_front_user_window(&wins)
            };
            let is_front = front_win.is_some_and(|fw| {
                fw.owner_pid == b.pid
                    && (b.start_time_ticks == 0 || fw.start_time_ticks == b.start_time_ticks)
            });
            if !is_front {
                return Err(format!(
                    "Target application \"{}\" is not frontmost; refused to inject input into another focused window.",
                    b.app_name
                ));
            }
        }
        resolved
    } else {
        bound.cloned()
    };
    let effective_bound = strict_bound.as_ref();

    // Preserve the pre-activation controls even for a single numeric click.
    let before_burst_ms = t0.elapsed().as_secs_f64() * 1000.0;
    match orch
        .execute_observed_dsl_burst_fenced(
            expected_gen,
            entry_epoch,
            &normalized_dsl,
            mode,
            if mode == OperatingMode::Background || mode == OperatingMode::Drive {
                effective_bound
            } else {
                None
            },
            s1_scores,
            slipstream_core::BurstObservation {
                observed: ax_elements,
                refreshed: refreshed_drive_ax.as_deref(),
                input_target: None,
                visual_hash: None,
            },
            false,
            turn_fence,
        )
        .await
    {
        Ok(mut rep) => {
            rep.telemetry.submit_to_first_action_ms =
                rep.telemetry.first_action_dispatch_ms.map(|ms| {
                    before_burst_ms + rep.telemetry.capture_to_ready_ms.unwrap_or_default() + ms
                });
            if let Some(confirm_reason) = rep.outcomes.iter().find_map(|o| match o {
                StepOutcome::PausedForConfirmation { reason, .. } => Some(reason.clone()),
                _ => None,
            }) {
                return Ok(AgentTurnResponse {
                    history_scope: None,
                    summary: format!("Confirmation required: {confirm_reason}"),
                    dsl_plan,
                    gear_used: gear_label.to_string(),
                    model_used,
                    plan_status: Some(PlanStatus::Confirmation),
                    executed_live: false,
                    needs_permission: None,
                    elapsed_ms: t0.elapsed().as_millis() as u64,
                    telemetry: rep.telemetry,
                    needs_mission_continuation: false,
                    has_teardown_warning: false,
                });
            }
            if let Some(halt_reason) = rep.outcomes.iter().find_map(|o| match o {
                StepOutcome::Halted { reason } => Some(reason.clone()),
                _ => None,
            }) {
                return Ok(AgentTurnResponse {
                    history_scope: None,
                    summary: format!("Stopped: {halt_reason}"),
                    dsl_plan,
                    gear_used: gear_label.to_string(),
                    model_used,
                    plan_status: Some(PlanStatus::Stopped),
                    executed_live: false,
                    needs_permission: None,
                    elapsed_ms: t0.elapsed().as_millis() as u64,
                    telemetry: rep.telemetry,
                    needs_mission_continuation: false,
                    has_teardown_warning: false,
                });
            }
            let (summary, plan_status, executed_live) =
                plan_receipt(mode, &dsl_plan, &rep.outcomes, summary);
            Ok(AgentTurnResponse {
                history_scope: None,
                summary,
                dsl_plan,
                gear_used: gear_label.to_string(),
                model_used,
                plan_status,
                executed_live,
                needs_permission: None,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                telemetry: rep.telemetry,
                needs_mission_continuation: false,
                has_teardown_warning: false,
            })
        }
        Err(err @ PlatformError::AccessibilityNotTrusted) => Ok(AgentTurnResponse {
            history_scope: None,
            summary: format!("Stopped: {err}"),
            dsl_plan,
            gear_used: gear_label.to_string(),
            model_used,
            plan_status: None,
            executed_live: false,
            needs_permission: Some("accessibility".into()),
            elapsed_ms: t0.elapsed().as_millis() as u64,
            telemetry: TelemetryStages::default(),
            needs_mission_continuation: false,
            has_teardown_warning: false,
        }),
        Err(PlatformError::PermissionDenied(reason)) => Err(format!("Stopped: {reason}")),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_turn_context_preserves_actual_visibility_on_fallback() {
        let mut el = AxElement {
            id: "e3".into(),
            native_hash: "button".into(),
            role: "AXButton".into(),
            label: "Inspect".into(),
            norm_center: (100, 150),
            rect_px: slipstream_core::RectPx {
                x: 90,
                y: 140,
                width: 20,
                height: 20,
            },
            is_password: false,
            is_enabled: true,
            window_id: 4,
        };
        let window = slipstream_core::RectPx {
            x: 200,
            y: 300,
            width: 400,
            height: 200,
        };
        let render = |e| {
            format_observation_context(
                "Review",
                "Reader",
                &[],
                &[e],
                true,
                Some(&window),
                (1000, 1000),
                &[],
                None,
            )
        };
        let text = render(el.clone());
        assert!(!text.contains("@e3"), "{text}");
        assert!(!text.contains("Screenshot attached: true"));
        el.rect_px.x = 390;
        el.rect_px.y = 390;
        el.norm_center = (400, 400);
        assert!(render(el).contains("at 500,500"));
    }

    #[test]
    fn single_turn_text_only_requires_each_listed_control() {
        use OperatingMode::Drive;
        let control = |i: usize| AxElement {
            id: format!("e{i}"),
            native_hash: format!("button{i}"),
            role: "AXButton".into(),
            label: format!("Field{i}"),
            norm_center: (20 + (i as i32) * 30, 400),
            rect_px: slipstream_core::RectPx {
                x: 10 + (i as i32) * 30,
                y: 390,
                width: 20,
                height: 20,
            },
            is_password: false,
            is_enabled: true,
            window_id: 4,
        };
        let view = crate::mission::PlannerView::single_turn((1000, 1000), None);
        let mut els: Vec<_> = (0..=29).map(control).collect();
        els[0].is_password = true;
        els[7].is_enabled = false;
        for script in [
            "click @e28",
            "double 50,400",
            "drag 50,400 860,400",
            "move 110,400 fast",
            "press enter",
            "stop",
            "click @\"Field2\"",
        ] {
            assert!(
                view.check_text_only_turn(script, &els, Drive).is_ok(),
                "{script}"
            );
        }
        for script in [
            "click",
            "double @e29",
            "click @e0",
            "click @e7",
            "click 890,400",
            "context_click 700,900",
            "drag 50,400 800,800",
            "drag 800,800 50,400",
            "press tab\nmove 800,800 fast",
            "click @\"Field29\"",
            "press tab\nclick \"Field2\"",
        ] {
            assert!(
                view.check_text_only_turn(script, &els, Drive).is_err(),
                "{script}"
            );
        }
        els[3].label = "Field2".into();
        assert!(
            view.check_text_only_turn("click @\"Field2\"", &els, Drive)
                .is_err()
        );
    }

    #[tokio::test]
    async fn named_background_ax_reads_only_the_controls_that_reach_the_planner() {
        use std::cell::Cell;
        use std::future::ready;

        let prompt = "What does the search field show?";
        let control = |label: &str| AxElement {
            id: "input".into(),
            native_hash: "synthetic".into(),
            role: "AXTextField".into(),
            label: label.into(),
            norm_center: (500, 500),
            rect_px: slipstream_core::RectPx {
                x: 50,
                y: 50,
                width: 180,
                height: 30,
            },
            is_password: false,
            is_enabled: true,
            window_id: 7,
        };
        let context = |controls: &[AxElement]| {
            format_observation_context(
                prompt,
                "Reader",
                &[],
                controls,
                false,
                None,
                (800, 600),
                &[],
                None,
            )
        };
        let mut fresh = vec![control("Current")];
        let mut private = control("Protected");
        private.is_password = true;
        fresh.push(private);
        let expected = context(&fresh);
        assert!(expected.contains("Current") && !expected.contains("Protected"));

        for (mode, quick, named, early_count, late_count) in [
            (OperatingMode::Background, false, true, 0, 1),
            (OperatingMode::Background, true, true, 1, 1),
            (OperatingMode::Drive, false, true, 1, 1),
            (OperatingMode::Guide, false, true, 1, 1),
            (OperatingMode::DryRun, false, true, 1, 1),
            (OperatingMode::Background, false, false, 1, 0),
        ] {
            let early = Cell::new(0);
            let late = Cell::new(0);
            let before = decision_controls(prompt, mode, quick, named, true, || {
                early.set(early.get() + 1);
                ready(Ok(vec![control("Earlier")]))
            })
            .await;
            let selected = planner_controls(before, named, || {
                late.set(late.get() + 1);
                ready(Ok(fresh.clone()))
            })
            .await;
            assert_eq!((early.get(), late.get()), (early_count, late_count));
            if named {
                assert_eq!(context(&selected), expected);
            } else {
                assert_eq!(selected, [control("Earlier")]);
            }
        }

        // An unavailable fresh read cannot resurrect a superseded control.
        for outcome in [
            Ok(Vec::new()),
            Err(PlatformError::TargetObstructedOrChanged),
        ] {
            let selected =
                planner_controls(vec![control("Earlier")], true, || ready(outcome)).await;
            assert!(selected.is_empty());
        }
        // No early read against an unbound named target, irrespective of settings.
        for quick in [true, false] {
            let before = decision_controls(
                prompt,
                OperatingMode::Background,
                quick,
                true,
                false,
                || async { panic!("an unbound named target must not be read") },
            )
            .await;
            assert!(before.is_empty());
        }
    }

    #[test]
    fn local_discovery_keeps_an_explicit_model_or_declines_the_server() {
        let models = ["text-only".to_owned(), "vision-model".to_owned()];
        assert_eq!(select_local_model(&models, Some("missing"), false), None);
        assert_eq!(select_local_model(&[], Some("missing"), false), None);
        assert_eq!(
            select_local_model(&models, Some("text-only"), false),
            Some("text-only")
        );
        assert_eq!(
            select_local_model(&models, Some("alias"), true),
            Some("alias")
        );
        assert_eq!(
            select_local_model(&models, None, false),
            Some("vision-model")
        );
        assert_eq!(
            select_local_model(&models[..1], None, false),
            Some("text-only")
        );
        assert_eq!(select_local_model(&[], None, false), None);
    }

    #[test]
    fn connection_probe_preserves_the_requested_route() {
        let mut creds = StoredCredentials {
            selected_envelope: Some("subscription".into()),
            local_model: Some("saved-local".into()),
            ..Default::default()
        };
        assert!(prepare_model_probe(&creds, None, None, Some("unavailable")).is_err());
        let local = prepare_model_probe(&creds, None, Some(" LoCaL "), Some("chosen")).unwrap();
        assert_eq!(local.effective_envelope(), "local");
        assert_eq!(local.local_model.as_deref(), Some("chosen"));
        assert_eq!(creds.effective_envelope(), "subscription");
        assert_eq!(creds.local_model.as_deref(), Some("saved-local"));

        creds.selected_envelope = Some("local".into());
        for provider in ["openai", "custom", "remote", "subscription"] {
            assert!(prepare_model_probe(&creds, None, Some(provider), None).is_err());
        }
        for (source, provider) in [
            ("cloud", "local"),
            ("remote", "openai"),
            ("subscription", "anthropic"),
            ("cloud", "typo"),
            ("typo", "local"),
        ] {
            assert!(prepare_model_probe(&creds, Some(source), Some(provider), None).is_err());
        }
        let automatic = prepare_model_probe(&creds, None, None, Some("")).unwrap();
        assert_eq!(automatic.effective_envelope(), "local");
        assert_eq!(automatic.local_model, None);
        let remote = prepare_model_probe(&creds, Some("remote"), None, Some("gpu")).unwrap();
        assert_eq!(remote.remote_model.as_deref(), Some("gpu"));
        for provider in ["openai", "anthropic", "gemini", "custom"] {
            let cloud = prepare_model_probe(&creds, Some("cloud"), Some(provider), None).unwrap();
            assert_eq!(cloud.effective_envelope(), "cloud");
            assert_eq!(cloud.active_provider, provider);
            assert_eq!(
                prepare_model_probe(&cloud, None, Some(provider), None)
                    .unwrap()
                    .active_provider,
                provider
            );
        }
    }

    #[tokio::test]
    async fn connection_probe_uses_destination_provider_when_only_provider_changes() {
        let creds = StoredCredentials {
            active_provider: "anthropic".into(),
            active_model: "only-at-the-previous-provider".into(),
            custom_base_url: String::new(), // fail locally before making a request
            ..Default::default()
        };
        let result = test_model_connection(&creds, Some("cloud"), Some("CuSTom"), None).await;
        assert!(!result.ok);
        assert_eq!(result.provider, "custom");
        assert_eq!(result.model, creds.model_for_provider("custom"));
        assert_ne!(result.model, creds.active_model);
    }

    #[test]
    fn extracts_newline_dsl_and_summary_cleanly() {
        let raw = "open_app \"Safari\"\nhotkey cmd+t\ntext \"https://rust-lang.org\"\npress return\n# summary: Opened rust-lang.org in a new tab";
        let (dsl, summary, apps) = extract_dsl_and_summary(raw, "open rust");
        assert_eq!(apps, vec!["Safari".to_string()]);
        assert_eq!(
            dsl,
            "hotkey cmd+t\ntext \"https://rust-lang.org\"\npress return\n"
        );
        assert_eq!(summary, "Opened rust-lang.org in a new tab");
    }

    #[test]
    fn quoted_control_names_do_not_select_an_app_or_launch_a_task() {
        let windows: Vec<_> = ["TextEdit", "Notes", "Safari"]
            .into_iter()
            .enumerate()
            .map(|(i, app)| WindowSummary {
                window_id: 10 + i as u64,
                owner_pid: 120 + i as u32,
                start_time_ticks: 1,
                app_name: app.to_string(),
                title: String::new(),
                rect: slipstream_core::RectPx {
                    x: 0,
                    y: 0,
                    width: 300,
                    height: 120,
                },
                is_focused: i == 0,
            })
            .collect();
        for prompt in [
            "Click \"Notes\" and type \"hello\"",
            "Click Notes and type \"hello\"",
            "Click “Notes” and type “Safari”",
            "Click \"Copy all the text\" and type \"Hello\"",
            "Type \"copy all the text\".",
            "Please type “copy all the text”",
            "Type \"for the next hour\" please",
            "Type “Notes and Safari”.",
            "Please type ‘Taylor’s notes for the next hour’.",
            "Click “copy all the text”",
        ] {
            assert_eq!(detect_mentioned_app(prompt, &windows), None, "{prompt}");
            assert!(
                !crate::mission::should_run_autonomous_mission(prompt),
                "{prompt}"
            );
        }
        assert_eq!(
            detect_mentioned_app("Click Search in Safari and type \"Notes\"", &windows).as_deref(),
            Some("Safari")
        );
        assert_eq!(
            detect_mentioned_app("Open TextEdit and type \"Notes\"", &windows).as_deref(),
            Some("TextEdit")
        );
        assert!(crate::mission::should_run_autonomous_mission(
            "Find “Notes” and copy all the text"
        ));
        assert!(crate::mission::should_run_autonomous_mission(
            "Type 'Taylor's' then copy all the text"
        ));
    }

    #[test]
    fn direct_navigation_fallback_ignores_apps_in_addresses() {
        for command in [
            "Go to https://example.org:bad/Notes",
            "Do not go to https://example.org/Notes",
            "Go to example.edu/Notes",
            "Please open https://example.org?view=Notes#Mail",
            "Open example.edu/Notes",
            "Open example.edu/Notes and type \"Hello\"",
            "Switch to example.edu/Notes and write \"Hello\"",
            "Explain mailto:Notes@example.org",
            "Click search in example.edu/Notes and type \"Hello\"",
            "Open URL https://example.org:bad/Notes and type \"Hello\"",
        ] {
            assert_eq!(detect_mentioned_app(command, &[]), None, "{command}");
            assert!(
                try_compound_computer_use_workflow(command, "Finder").is_none(),
                "{command}"
            );
        }
        for (command, want) in [
            ("Please go to example.edu/Notes in Safari", "Safari"),
            ("Open Safari then go to example.edu/Notes", "Safari"),
            ("In Notes, find this address example.edu/Safari", "Notes"),
            (
                "Look up example.edu/Notes in Google Chrome.",
                "Google Chrome",
            ),
            ("Open Notes.", "Notes"),
            ("In System Settings, read the label.", "System Settings"),
        ] {
            assert_eq!(
                detect_mentioned_app(command, &[]).as_deref(),
                Some(want),
                "{command}"
            );
        }
    }

    #[test]
    fn direct_navigation_requires_an_unambiguous_complete_destination() {
        for bad in [
            "https://example.org:bad/",
            "https://example.org:65536/",
            "https://example.org:443@other.example/",
            "example.org:443@other.example",
            "https://@example.org/",
            "https:///example.org",
        ] {
            let command = format!("Go to {bad}");
            assert!(
                try_compound_computer_use_workflow(&command, "Notes").is_none(),
                "{command}"
            );
        }
        for url in [
            "https://example.org:8443/a?name=A%20B#section",
            "example.org:8080/chrome?show=notes",
            "https://example.org/path?q=a@b",
        ] {
            let (_, script, _) =
                try_compound_computer_use_workflow(&format!("Go to {url}"), "Safari").unwrap();
            assert!(script.contains(&format!("text \"{url}\"\npress return\n")));
        }
    }

    #[tokio::test]
    async fn fieldless_entry_defers_before_resolving_the_decision_model() {
        use std::cell::Cell;
        use std::future::ready;

        let prompt = "Click Search and type \"draft\"";
        let entry = click_then_type(prompt);
        let (head, _) = entry.unwrap();
        assert!(!is_direct_click_phrase(prompt));
        assert!(try_compound_computer_use_workflow(prompt, "Reader").is_none());

        let field = AxElement {
            id: "search".into(),
            native_hash: "fixture".into(),
            role: "AXTextField".into(),
            label: "Search".into(),
            norm_center: (500, 500),
            rect_px: slipstream_core::RectPx {
                x: 50,
                y: 50,
                width: 180,
                height: 30,
            },
            is_password: false,
            is_enabled: true,
            window_id: 7,
        };
        let mut button = field.clone();
        button.role = "AXButton".into();
        let mut protected = field.clone();
        protected.is_password = true;
        let mut disabled = field.clone();
        disabled.is_enabled = false;
        let mut blank = field.clone();
        blank.label = "  ".into();

        let calls = Cell::new(0);
        let resolve = || {
            calls.set(calls.get() + 1);
            ready(Some("fixture"))
        };
        for controls in [vec![], vec![button, protected, disabled, blank]] {
            assert!(select_top_ax_candidates(head, &controls, 12, true).is_empty());
            let result = resolve_turn_decider(entry.is_some(), &controls, resolve).await;
            assert_eq!(calls.get(), 0);
            assert_eq!(result, None);
        }

        // Ambiguity and low rank are still for the model to handle.
        let mut duplicate = field.clone();
        duplicate.id = "second".into();
        duplicate.native_hash = "other".into();
        let mut unrelated = field.clone();
        unrelated.role = "AXSearchField".into();
        unrelated.label = "Subject".into();
        for controls in [
            vec![field.clone()],
            vec![field.clone(), duplicate],
            vec![unrelated],
        ] {
            assert!(!select_top_ax_candidates(head, &controls, 12, true).is_empty());
            calls.set(0);
            let result = resolve_turn_decider(entry.is_some(), &controls, resolve).await;
            assert_eq!(calls.get(), 1);
            assert_eq!(result, Some("fixture"));
        }

        // A valid field with an unavailable model still falls through.
        calls.set(0);
        let unavailable = resolve_turn_decider(entry.is_some(), &[field], || {
            calls.set(calls.get() + 1);
            ready(None::<()>)
        })
        .await;
        assert_eq!(calls.get(), 1);
        assert_eq!(unavailable, None);

        // Ordinary decisions have non-field choices even without AX controls.
        calls.set(0);
        let direct = "Click Search";
        assert!(is_direct_click_phrase(direct));
        let result = resolve_turn_decider(click_then_type(direct).is_some(), &[], resolve).await;
        assert_eq!(calls.get(), 1);
        assert_eq!(result, Some("fixture"));

        // The outer command gate still excludes malformed multi-step requests.
        for invalid in [
            "Click Search and type \"\"",
            "Click Search and type \"draft\" and press Return",
        ] {
            assert!(click_then_type(invalid).is_none());
            assert!(requires_multistep_or_text_entry(invalid));
            assert!(!is_direct_click_phrase(invalid));
        }
    }

    #[tokio::test]
    async fn field_decision_uses_the_control_instruction_without_the_typed_payload() {
        use axum::{Json, Router, routing::post};
        use slipstream_decide::{SystemOneHttpDecider, SystemOneWireDialect};
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_synthetic_windows_for_test(Some(vec![]));
        let orch = Orchestrator::new(
            mac.clone(),
            slipstream_compat::SkydiveCompatProfile::default(),
        );
        let inspected = Arc::new(std::sync::Mutex::new(None));
        let request = inspected.clone();
        let app=Router::new().route("/v1/chat/completions", post(move |Json(body):Json<serde_json::Value>| async move {
            *request.lock().unwrap()=Some(body.to_string());
            let answer=serde_json::json!({"answers":{"system1_route":{"choice":"escalate_vision_vlm","probability":0.98,"abstain":false}}});
            Json(serde_json::json!({"choices":[{"message":{"content":answer.to_string()}}]}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let decider = SystemOneHttpDecider::new(
            "fixture",
            format!("http://{}/v1", listener.local_addr().unwrap()),
            None,
            SystemOneWireDialect::OpenAiChat,
            slipstream_core::SovereigntyMode::LocalAirGap,
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let controls: Vec<_> = (0..=13)
            .map(|i| AxElement {
                id: format!("e{i}"),
                native_hash: format!("fixture{i}"),
                role: if i == 0 { "AXButton" } else { "AXTextField" }.into(),
                label: if i == 0 {
                    "Search button".into()
                } else if i == 13 {
                    "Search".into()
                } else {
                    format!("Order details row {i}")
                },
                norm_center: (50, 50),
                rect_px: slipstream_core::RectPx {
                    x: 0,
                    y: 0,
                    width: 300,
                    height: 120,
                },
                is_password: false,
                is_enabled: true,
                window_id: 101,
            })
            .collect();
        let prompt = "Click Search and type \"order details reference777\"";
        assert_eq!(
            click_then_type(prompt),
            Some(("Click Search", "order details reference777"))
        );
        let route = try_jevk5_system1_turn(
            &mac,
            &orch,
            orch.current_generation(),
            mac.current_cancel_epoch(),
            &SystemOneSidecar::new(),
            &decider,
            "Decision API · fixture",
            prompt,
            "TextEdit",
            true,
            None,
            OperatingMode::DryRun,
            &[],
            &[],
            &controls,
            None,
            Instant::now(),
        )
        .await
        .unwrap();
        server.abort();
        assert!(matches!(route, DecisionRoute::Deferred));
        let captured = inspected.lock().unwrap().take().unwrap();
        assert!(!captured.contains("reference777"));
        assert!(captured.contains("Click Search") && captured.contains("click_ax:e13"));
        assert!(!captured.contains("Search button"));
        assert!(!captured.contains("Order details row 12"));
    }

    #[test]
    fn literal_instructions_are_text_in_the_current_app() {
        for (prompt, value) in [
            ("Type \"Milk and bread\"", "Milk and bread"),
            ("Write 'First then last'", "First then last"),
            ("Type 'I'm here and ready'", "I'm here and ready"),
            (
                "Type ‘Taylor’s schedule for the next hour’",
                "Taylor’s schedule for the next hour",
            ),
            ("Type “München and 東京 📝”", "München and 東京 📝"),
            ("type \"  First then last  \"", "  First then last  "),
            ("type \"copy all of the text\"", "copy all of the text"),
            ("Type \"for the next hour\"", "for the next hour"),
            (
                "Type \"new note and type hello\"",
                "new note and type hello",
            ),
            (
                "Type \"read and go to example.org\"",
                "read and go to example.org",
            ),
            (
                "Type \"Notes and Slack for the next hour\"",
                "Notes and Slack for the next hour",
            ),
            ("Write ‘A and B’", "A and B"),
            (
                r#"Type "path \notes\temporary and more""#,
                r"path \notes\temporary and more",
            ),
            (
                "Type ‘He said \"do this and that\"’",
                "He said \"do this and that\"",
            ),
        ] {
            assert!(
                !crate::mission::should_run_autonomous_mission(prompt),
                "{prompt}"
            );
            assert_eq!(detect_mentioned_app(prompt, &[]), None, "{prompt}");
            let (app, script, _) = try_compound_computer_use_workflow(prompt, "TextEdit")
                .unwrap_or_else(|| panic!("missing literal shortcut {prompt}"));
            assert_eq!(app, "TextEdit");
            let mut parser = IncrementalDslParser::new(2000.0);
            let mut lines = script.lines();
            assert_eq!(lines.next(), Some("release all"));
            assert!(
                matches!(parser.parse_and_track_line(lines.next().unwrap()),
                    Ok(DslCommand::Text {value: actual}) if actual == value),
                "literal changed for {prompt}"
            );
            assert!(lines.next().is_none());
        }
    }

    #[test]
    fn quick_workflows_bind_the_first_instruction_and_preserve_quoted_remainders() {
        for (prompt, app, value, new_item) in [
            (
                "Open TextEdit then write \"new note and type hello\"",
                "TextEdit",
                "new note and type hello",
                false,
            ),
            (
                "Open TextEdit and type \"notes for the next week\"",
                "TextEdit",
                "notes for the next week",
                false,
            ),
            (
                "Create a new note saying \"Open Mail and type Hello\"",
                "Notes",
                "Open Mail and type Hello",
                true,
            ),
            (
                "Create a new note and type \"save it to my desktop\"",
                "Notes",
                "save it to my desktop",
                true,
            ),
            (
                "New document and write \"read and type twice\"",
                "TextEdit",
                "read and type twice",
                true,
            ),
            (
                "New file with text “first and then last”",
                "TextEdit",
                "first and then last",
                true,
            ),
        ] {
            assert!(
                !crate::mission::should_run_autonomous_mission(prompt),
                "{prompt}"
            );
            let (actual, script, _) =
                try_compound_computer_use_workflow(prompt, "TextEdit").unwrap();
            assert_eq!(actual, app, "{prompt}");
            assert_eq!(script.contains("hotkey cmd+n"), new_item, "{prompt}");
            assert_eq!(script.lines().filter(|s| s.starts_with("text ")).count(), 1);
            assert_eq!(
                script.lines().last(),
                Some(format!("text \"{value}\"").as_str())
            );
        }
        assert_eq!(
            click_then_type("Click Search then write “read and type twice”"),
            Some(("Click Search", "read and type twice"))
        );
        assert_eq!(click_then_type("click \"save and type later\""), None);
    }

    #[test]
    fn shortcuts_decline_indirect_or_incomplete_instructions() {
        for prompt in [
            "Do not go to example.org",
            "Where do I go to example.org?",
            "Explain how to go to example.org",
            "Do not create a new note and type hello",
            "Explain how to make a new note and type hello",
            "Read new notebook and write notes",
            "Type \"one\" and press enter",
            "Type \"one\" then go to example.org",
            "Type \"one\" then create a new note and type two",
            "Type ‘one’ followed by two",
            "Type 'one' then 'two'",
            "Type ‘one’ then ‘two’",
            "Type “unclosed",
            "Type \"\"",
            "Type \"one\nsecond line\"",
        ] {
            assert!(
                try_compound_computer_use_workflow(prompt, "Notes").is_none(),
                "{prompt}"
            );
        }
        for goal in [
            "Type \"one and two\" then copy all the text",
            "Open this game and win a match playing as me",
            "Download these models and compare the UI",
        ] {
            assert!(
                crate::mission::should_run_autonomous_mission(goal),
                "{goal}"
            );
        }
    }

    #[test]
    fn navigation_uses_the_requested_browser_and_never_a_name_in_the_url() {
        for (prompt, browser, url) in [
            (
                "Open Chrome and go to example.org",
                "Google Chrome",
                "example.org",
            ),
            ("Go to example.org/chrome", "Safari", "example.org/chrome"),
            ("Go to example.org/safari", "Safari", "example.org/safari"),
            (
                "Open Safari then navigate to example.org/chrome",
                "Safari",
                "example.org/chrome",
            ),
        ] {
            let (app, script, _) = try_compound_computer_use_workflow(prompt, "Notes").unwrap();
            assert_eq!(app, browser, "{prompt}");
            assert!(script.contains(&format!("text \"{url}\"\npress return\n")));
        }
        assert_eq!(detect_mentioned_app("go to example.org/notes", &[]), None);
        assert_eq!(
            try_compound_computer_use_workflow("Go to example.org/safari", "Arc")
                .unwrap()
                .0,
            "Arc"
        );
    }

    #[test]
    fn deterministic_reflex_catches_common_desktop_commands_instantly() {
        let (dsl, sum) = try_deterministic_reflex("scroll down").unwrap();
        assert_eq!(dsl, "scroll -6,0\n");
        assert!(sum.contains("Scrolled"));
    }

    #[test]
    fn request_encoding_keeps_each_turn_and_provider_separate() {
        use serde_json::json;
        let prefix = PrefixCacheBuilder::new("macos", "", false);
        for text in ["Read A", "Inspect B\n\"表\""] {
            assert_eq!(
                ModelInstructions::Desktop(text).compatible_prompt(),
                format!("{}\n\n{text}", prefix.static_prefix())
            );
            assert_eq!(
                ModelInstructions::ConnectionTest.compatible_prompt(),
                ModelInstructions::ConnectionTest.text()
            );
        }

        let sys = "Keep\nthis separate";
        // Force JSON escaping beyond the allocation hint.
        let user = &"\\\"\n🔍".repeat(512);
        let expected = |payload: axum::body::Bytes, value: serde_json::Value| {
            assert_eq!(payload.as_ref(), serde_json::to_vec(&value).unwrap());
        };
        for frame in [Some("AAEC"), None] {
            let mut blocks = vec![];
            let mut parts = vec![json!({"text": format!("{sys}\n\n{user}")})];
            let mut message = json!({"role": "user", "content": user});
            if let Some(image) = frame {
                blocks.push(json!({"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":image}}));
                parts.push(json!({"inline_data":{"mime_type":"image/jpeg","data":image}}));
                message["images"] = json!([image]);
            }
            blocks.push(json!({"type":"text","text":user}));
            expected(
                build_anthropic_body("a", sys, user, frame).unwrap(),
                json!({"model":"a","max_tokens":2048,
                     "system":[{"type":"text","text":sys,"cache_control":{"type":"ephemeral"}}],
                     "messages":[{"role":"user","content":blocks}]}),
            );
            expected(
                build_gemini_body("b", sys, user, frame).unwrap(),
                json!({"contents":[{"parts":parts}]}),
            );
            expected(
                build_ollama_body("c", sys, user, frame).unwrap(),
                json!({"model":"c","stream":false,"think":false,
                     "messages":[{"role":"system","content":sys}, message]}),
            );
            let content = match frame {
                Some(data) => json!([
                    {"type":"text","text":user},
                    {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{data}"),"detail":"auto"}}
                ]),
                None => json!(user),
            };
            let body = build_openai_chat_body("d", sys, user, frame, true, true);
            expected(
                encode_chat_body(body, "d", sys, user, frame).unwrap(),
                json!({"model":"d","reasoning_effort":"low","chat_template_kwargs":{"enable_thinking":false},
                   "messages":[{"role":"system","content":sys},{"role":"user","content":content}]}),
            );
        }
    }

    #[tokio::test]
    async fn model_transport_keeps_request_details_out_of_history() {
        use crate::credentials::{direct_api_client, gemini_request, private_api_header};
        let client = direct_api_client().build().unwrap();
        let marker = "fixture-only";
        let header = private_api_header(marker).unwrap();
        for model in [None, Some("demo")] {
            let req = gemini_request(&client, model, &header).build().unwrap();
            assert!(req.url().query().is_none());
            assert_eq!(
                req.url().host_str(),
                Some("generativelanguage.googleapis.com")
            );
            assert_eq!(req.headers()["x-goog-api-key"], marker);
            assert!(req.headers()["x-goog-api-key"].is_sensitive());
            assert!(!format!("{req:?}").contains(marker));
            if model.is_some() {
                assert_eq!(req.method(), "POST");
                assert_eq!(req.url().path(), "/v1beta/models/demo:generateContent");
            } else {
                assert_eq!(req.method(), "GET");
                assert_eq!(req.url().path(), "/v1beta/models");
            }
        }
        assert!(private_api_header("bad\nvalue").is_err());
        let attached =
            reqwest::Url::parse("https://example.invalid/fixture-only?test=private").unwrap();
        let error = client
            .post("invalid")
            .build()
            .unwrap_err()
            .with_url(attached);
        assert_eq!(
            format_reqwest_error(&error),
            "Check the connection settings in Models."
        );

        // An invalid builder cannot send any bytes. Retrying the same
        // malformed request would only delay an actionable error.
        let calls = std::cell::Cell::new(0);
        let error = send_json_with_retry(
            ModelContext::from("dummy"),
            axum::body::Bytes::from_static(b"{}"),
            || {
                calls.set(calls.get() + 1);
                client.post("invalid")
            },
            "the selected model service",
        )
        .await
        .unwrap_err();
        assert_eq!(calls.get(), 1);
        assert_eq!(
            error,
            "Request to the selected model service failed. Check the connection settings in Models."
        );
    }

    #[test]
    fn openai_body_omits_temperature_and_whole_screen_stays_unbound() {
        let body = build_openai_chat_body(
            "gpt-6.3-astra",
            "sys",
            "what is on my screen?",
            Some("AA=="),
            false,
            true,
        );
        assert!(body.get("temperature").is_none());
        assert_eq!(
            body.get("reasoning_effort").and_then(|s| s.as_str()),
            Some("low")
        );
        assert_eq!(
            body.get("model").and_then(|s| s.as_str()),
            Some("gpt-6.3-astra")
        );

        let (wf_app, wf_dsl, _) =
            try_compound_computer_use_workflow("new note and type hello i am fast", "Finder")
                .unwrap();
        assert_eq!(wf_app, "Notes");
        assert!(wf_dsl.contains("hotkey cmd+n"));
        assert!(wf_dsl.contains("text \"hello i am fast\""));

        assert_eq!(
            click_then_type("Click Search and type Bluetooth"),
            Some(("Click Search", "Bluetooth"))
        );

        let (sys_app, sys_dsl, sys_sum) =
            try_compound_computer_use_workflow("open system settings", "Finder").unwrap();
        assert_eq!(sys_app, "system settings");
        assert_eq!(sys_dsl, "open_app \"system settings\"\n");
        assert!(sys_sum.contains("Opened"));

        let fake_wins = vec![slipstream_core::WindowSummary {
            window_id: 1,
            owner_pid: 999,
            start_time_ticks: 999,
            app_name: "Safari".into(),
            title: "GitHub".into(),
            rect: slipstream_core::RectPx {
                x: 0,
                y: 0,
                width: 1440,
                height: 900,
            },
            is_focused: true,
        }];
        assert!(resolve_bound_window("Whole screen", &fake_wins).is_none());
        let missing_notes = resolve_background_bound_strict("Notes", None, &fake_wins).unwrap_err();
        assert!(
            missing_notes.contains("\"Notes\" is not currently open"),
            "Background mode targeting an unavailable named app must fail closed instead of falling back to Safari!"
        );
    }

    // Deliver a real loopback reply only after the original turn was admitted.
    // Cancel in the handler so the ordering does not depend on a sleep.
    async fn window_decision_fixture(
        choice: &'static str,
        invalidate: bool,
    ) -> Result<DecisionRoute, String> {
        use axum::{Json, Router, routing::post};
        use slipstream_decide::{SystemOneHttpDecider, SystemOneWireDialect};
        let mac = Arc::new(MacOsBackend::new(false));
        let orch = Arc::new(Orchestrator::new(
            mac.clone(),
            slipstream_compat::SkydiveCompatProfile::default(),
        ));
        let signal = mac.clone();
        let turn = orch.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                if invalidate {
                    if choice == "list_open_apps" {
                        signal.signal_cancel_epoch_fast(false);
                    } else {
                        turn.bump_generation_fast();
                    }
                }
                let answer = serde_json::json!({"answers":{"system1_route":{
                    "choice":choice, "probability":0.98, "abstain":false
                }}});
                Json(serde_json::json!({"choices":[{"message":{"content":answer.to_string()}}]}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let decider = SystemOneHttpDecider::new(
            "fixture",
            format!("http://{}/v1", listener.local_addr().unwrap()),
            None,
            SystemOneWireDialect::OpenAiChat,
            slipstream_core::SovereigntyMode::LocalAirGap,
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let reply = try_jevk5_system1_turn(
            &mac,
            &orch,
            orch.current_generation(),
            mac.current_cancel_epoch(),
            &SystemOneSidecar::new(),
            &decider,
            "Decision API · fixture",
            "Describe the current workspace",
            "Whole screen",
            false,
            None,
            OperatingMode::Drive,
            &[],
            &[],
            &[],
            None,
            Instant::now(),
        )
        .await;
        server.abort();
        reply
    }

    #[tokio::test]
    async fn stopped_window_decision_cannot_complete_the_turn() {
        for choice in ["list_open_apps", "describe_active_window"] {
            let result = window_decision_fixture(choice, true).await;
            assert!(
                matches!(result, Err(e) if e.contains("Cancelled")),
                "{choice}"
            );
        }
    }

    #[tokio::test]
    async fn current_window_decision_carries_no_input_receipt() {
        for choice in ["list_open_apps", "describe_active_window"] {
            let DecisionRoute::Handled(answer) =
                window_decision_fixture(choice, false).await.unwrap()
            else {
                panic!("the fixture must reach the {choice} branch");
            };
            assert!(!answer.summary.is_empty() && answer.dsl_plan.is_empty());
            assert!(!answer.executed_live, "{choice}");
            assert!(answer.plan_status.is_none());
        }
    }

    #[tokio::test]
    async fn terminal_receipts_cannot_confirm_the_rest_of_a_plan() {
        for terminal in ["stop", "hangup"] {
            for suffix in ["\npress return", "\n# done\n```"] {
                let mac = Arc::new(MacOsBackend::new(false));
                let orch = Orchestrator::new(
                    mac.clone(),
                    slipstream_compat::SkydiveCompatProfile::default(),
                );
                let reply = dispatch_dsl_plan_opts(
                    &mac,
                    &orch,
                    orch.current_generation(),
                    mac.current_cancel_epoch(),
                    &format!("{terminal}{suffix}"),
                    "Model claim".into(),
                    "Test",
                    "Local".into(),
                    "Current window",
                    None,
                    OperatingMode::Drive,
                    &[],
                    &[],
                    true,
                    Instant::now(),
                )
                .await
                .unwrap();
                if suffix.contains("press") {
                    assert!(!reply.executed_live);
                    assert_eq!(reply.dsl_plan, [terminal, "press return"]);
                    assert_eq!(reply.plan_status, Some(PlanStatus::Stopped));
                    assert!(!reply.summary.contains("Model claim"));
                } else {
                    assert!(reply.executed_live);
                    assert_eq!(reply.dsl_plan, [terminal]);
                    assert_eq!(reply.plan_status, None);
                }
            }
        }
    }

    #[test]
    fn paste_receipts_distinguish_dispatch_from_insertion() {
        let (reflex, progress) = try_deterministic_reflex("paste").unwrap();
        assert!(!progress.contains("Pasted"));
        let sent = StepOutcome::Executed(slipstream_core::ExecutionReceipt {
            applied: true,
            dry_run: false,
            physical_cursor_moved: false,
            wing_dodged: false,
            detail: String::new(),
        });
        for script in [
            reflex.as_str(),
            "hotkey COMMAND-V",
            "hotkey shift+primary+v",
            "hotkey option+shift+meta+v",
            "press super\npress v\nrelease all",
            "release all\npaste_tsv \"a\\tb\"\npress return",
        ] {
            let plan: Vec<String> = script.lines().map(String::from).collect();
            let outcomes = vec![sent.clone(); plan.len()];
            let (summary, status, live) = plan_receipt(
                OperatingMode::Background,
                &plan,
                &outcomes,
                "Model claims success".into(),
            );
            assert!(live, "{script}");
            assert_eq!(status, Some(PlanStatus::Unverified), "{script}");
            assert!(summary.contains("verify") && !summary.contains("Model"));
        }
        for literal in [
            r#"text "hotkey cmd+v""#,
            r#"type "paste_tsv x""#,
            "hotkey ctrl+v",
            "hotkey cmd+c",
            "press command\nrelease cmd\npress v",
        ] {
            let plan: Vec<String> = literal.lines().map(String::from).collect();
            assert!(!plan_requests_paste(&plan), "{literal}");
        }
        let plan = ["hotkey cmd+v".into()];
        let mut skipped = sent.clone();
        if let StepOutcome::Executed(receipt) = &mut skipped {
            receipt.applied = false;
        }
        for (mode, steps, status) in [
            (
                OperatingMode::DryRun,
                vec![sent.clone()],
                PlanStatus::Preview,
            ),
            (OperatingMode::Drive, vec![skipped], PlanStatus::Stopped),
        ] {
            let (_, actual, live) = plan_receipt(mode, &plan, &steps, "Claim".into());
            assert!(!live);
            assert_eq!(actual, Some(status));
        }
        let partial = ["stop".into(), "hotkey cmd+v".into()];
        let (_, status, live) =
            plan_receipt(OperatingMode::Drive, &partial, &[sent], "Claim".into());
        assert_eq!((status, live), (Some(PlanStatus::Stopped), false));
    }

    fn history_identity(name: &str) -> BoundProcessIdentity {
        BoundProcessIdentity {
            pid: 211,
            start_time_ticks: 123,
            app_name: name.into(),
            bundle_or_exe: name.into(),
        }
    }

    #[test]
    fn followup_routing_uses_the_verified_process_and_observation_scope() {
        let reader = history_identity("Reader");
        let other = history_identity("Mail");
        let restarted = BoundProcessIdentity {
            start_time_ticks: 124,
            ..reader.clone()
        };
        let lookup = |mode, target, bound| HistoryScope::resolve(Uuid::nil(), mode, target, bound);
        let background = OperatingMode::Background;
        let drive = OperatingMode::Drive;
        let mut turn = DialogueTurn {
            role: "user".into(),
            text: "PrivateReaderQuestion".into(),
            actions: vec![],
            target: "Current window".into(),
            model_used: None,
            elapsed_ms: None,
            status: None,
            history_scope: lookup(background, "Current window", Some(&reader)),
        };
        let follows = |turn: &DialogueTurn, scope: Option<Arc<HistoryScope>>| {
            conversation_followup("Why?", std::slice::from_ref(turn), scope.as_deref())
        };
        assert!(follows(
            &turn,
            lookup(background, "Active window", Some(&reader))
        ));
        assert!(follows(&turn, lookup(background, "Reader", Some(&reader))));
        assert!(!follows(
            &turn,
            lookup(background, "Current window", Some(&restarted))
        ));
        assert!(!follows(&turn, lookup(background, "Reader", Some(&other))));
        assert!(!follows(
            &turn,
            lookup(background, "Current window", Some(&other))
        ));
        assert!(!follows(
            &turn,
            lookup(drive, "Whole screen", Some(&reader))
        ));
        assert!(!follows(&turn, None));
        turn.history_scope = lookup(drive, "Current window", Some(&reader));
        assert!(follows(
            &turn,
            lookup(drive, "Current window", Some(&reader))
        ));
        assert!(!follows(
            &turn,
            lookup(drive, "Current window", Some(&other))
        ));
        assert!(!follows(&turn, lookup(background, "Reader", Some(&reader))));
        let public = serde_json::to_value(&turn).unwrap();
        assert!(public.get("history_scope").is_none());
        let unbound = serde_json::from_value::<DialogueTurn>(public).unwrap();
        assert!(!follows(&unbound, None));
        assert!(!follows(&unbound, turn.history_scope));
    }

    #[test]
    fn planner_history_stays_with_the_selected_destination() {
        let reader = history_identity("Reader");
        let mut prefs = StoredCredentials {
            selected_envelope: Some("remote".into()),
            remote_server_url: "http://127.0.0.1:9001/v1".into(),
            remote_model: Some("fixture".into()),
            ..Default::default()
        };
        let original = prefs.receipt();
        prefs.remote_server_url = "http://127.0.0.1:9002/v1".into();
        let other = prefs.receipt();
        for (mode, target) in [
            (OperatingMode::Background, "Reader"),
            (OperatingMode::Drive, "Current window"),
            (OperatingMode::Drive, "Whole screen"),
        ] {
            let scope = |id| HistoryScope::resolve(id, mode, target, Some(&reader));
            let history = [DialogueTurn {
                history_scope: scope(original),
                role: "assistant".into(),
                text: "PrivateReply".into(),
                actions: vec!["type PrivateAction".into()],
                target: target.into(),
                model_used: Some("fixture".into()),
                elapsed_ms: None,
                status: Some("done".into()),
            }];
            for (id, visible) in [(original, true), (other, false)] {
                let bound = scope(id);
                let scope = bound.as_deref();
                assert_eq!(conversation_followup("Why?", &history, scope), visible);
                let context = format_observation_context(
                    "Why?",
                    target,
                    &[],
                    &[],
                    false,
                    None,
                    (800, 600),
                    &history,
                    scope,
                );
                assert_eq!(context.contains("PrivateReply"), visible);
                assert_eq!(context.contains("PrivateAction"), visible);
            }
        }
        let desktop_scope = HistoryScope::resolve(original, OperatingMode::Drive, "Whole screen", None);
        assert!(conversation_followup(
            "the fantasy football sleeper app",
            &[
                DialogueTurn {
                    role: "user".into(),
                    text: "Open sleeper".into(),
                    actions: Vec::new(),
                    target: "Whole screen".into(),
                    model_used: None,
                    elapsed_ms: None,
                    status: None,
                    history_scope: desktop_scope.clone(),
                },
                DialogueTurn {
                    role: "assistant".into(),
                    text: "Which app do you mean by sleeper?".into(),
                    actions: Vec::new(),
                    target: "Whole screen".into(),
                    model_used: Some("gpt-6.1-terra".into()),
                    elapsed_ms: Some(1200),
                    status: Some("done".into()),
                    history_scope: desktop_scope.clone(),
                },
            ],
            desktop_scope.as_deref(),
        ));
    }

    #[test]
    fn planner_history_omits_unconfirmed_actions_but_keeps_actual_switches() {
        let scope = Arc::new(HistoryScope::App(Uuid::nil(), history_identity("Reader")));
        for (status, visible) in [
            ("stopped", false),
            ("confirmation", false),
            ("permission", false),
            ("preview", false),
            ("unverified", false),
            ("done", true),
            ("permission-after-action", true),
        ] {
            let turn = DialogueTurn {
                history_scope: Some(scope.clone()),
                role: "assistant".into(),
                text: "Earlier reply".into(),
                actions: vec![r#"open_app "Reader""#.into()],
                target: "Reader".into(),
                model_used: None,
                elapsed_ms: None,
                status: Some(status.into()),
            };
            let ctx = format_observation_context(
                "Continue",
                "Reader",
                &[],
                &[],
                false,
                None,
                (800, 600),
                &[turn],
                Some(scope.as_ref()),
            );
            assert!(ctx.contains("Earlier reply"));
            assert_eq!(ctx.contains("open_app"), visible, "{status}");
        }
    }

    #[tokio::test]
    async fn summary_only_planner_reply_cannot_claim_an_action() {
        use axum::{Json, Router, routing::post};
        let app = Router::new()
            .route(
                "/v1/models",
                axum::routing::get(|| async {
                    Json(serde_json::json!({"data":[{"id":"fixture"}]}))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(|| async {
                    Json(serde_json::json!({
                        "model": "fixture",
                        "choices": [{"message": {"content": "# summary: Example answer."}}]
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let creds = StoredCredentials {
            selected_envelope: Some("local".into()),
            local_server_url: format!("http://{}/v1", listener.local_addr().unwrap()),
            local_model: Some("fixture".into()),
            system1_enabled: false,
            ..Default::default()
        };
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_simulate_focus_on_activate_for_test(true);
        for (target, focused, switched) in [
            ("Whole screen", true, false),
            ("Reader", true, false),
            ("Reader", false, true),
        ] {
            mac.set_synthetic_windows_for_test(Some(vec![WindowSummary {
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
                is_focused: focused,
            }]));
            let orch = Orchestrator::new(
                mac.clone(),
                slipstream_compat::SkydiveCompatProfile::default(),
            );
            let result = run_live_agent_turn_with_admission(
                mac.clone(),
                &orch,
                &creds,
                None,
                "What does this heading mean?",
                target,
                OperatingMode::Drive,
                orch.current_generation(),
                mac.current_cancel_epoch(),
            )
            .await
            .unwrap();
            assert_eq!(result.summary, "Example answer.");
            assert_eq!(result.executed_live, switched, "{target} focused={focused}");
            assert!(result.plan_status.is_none());
            if switched {
                assert_eq!(result.dsl_plan, [r#"open_app "Reader""#]);
            } else {
                assert!(result.dsl_plan.is_empty());
            }
            assert!(result.telemetry.submit_to_first_action_ms.is_none());
            // Simulate a missing screen grant without depending on the
            // test machine's permission settings. Focus already happened.
            let denied = AgentTurnResponse {
                needs_permission: Some("screen".into()),
                ..result
            };
            let (reply, phase) = crate::server::history_reply(&denied, target);
            assert_eq!(phase, "Permission required");
            let expected = if switched {
                "permission-after-action"
            } else {
                "permission"
            };
            assert_eq!(reply.status.as_deref(), Some(expected));
            let ctx = format_observation_context(
                "Continue",
                target,
                &[],
                &[],
                false,
                None,
                (800, 600),
                &[reply],
                denied.history_scope.as_deref(),
            );
            assert_eq!(ctx.contains(r#"open_app "Reader""#), switched);
        }
        server.abort();
    }

    #[tokio::test]
    async fn visible_apps_question_uses_the_requested_scope_without_a_model_or_titles() {
        use axum::{Json, Router, routing::post};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let tally = calls.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                tally.fetch_add(1, Ordering::SeqCst);
                let answer = serde_json::json!({"answers":{"system1_route":{
                    "choice":"list_open_apps", "probability":0.98, "abstain":false
                }}});
                Json(serde_json::json!({"choices":[{"message":{"content":answer.to_string()}}]}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let creds = StoredCredentials {
            selected_envelope: Some("local".into()),
            local_server_url: url.clone(),
            system1_enabled: true,
            system1_mode: "api".into(),
            system1_base_url: url,
            system1_model: "fixture".into(),
            system1_dialect: "openai_chat".into(),
            ..Default::default()
        };
        let window = |id, app: &str, focused| WindowSummary {
            window_id: id,
            owner_pid: 100 + id as u32,
            start_time_ticks: 101,
            app_name: app.to_owned(),
            title: "Private document".into(),
            rect: slipstream_core::RectPx {
                x: 0,
                y: 0,
                width: 600,
                height: 400,
            },
            is_focused: focused,
        };
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_synthetic_windows_for_test(Some(vec![
            window(1, "Slipstream", true),
            window(2, "Safari", false),
            window(3, "Notes", false),
            window(4, "Safari", false),
        ]));
        let orch = Orchestrator::new(
            mac.clone(),
            slipstream_compat::SkydiveCompatProfile::default(),
        );
        let sidecar = SystemOneSidecar::new();
        for (prompt, expected) in [
            ("What apps are open?", "I can see Safari and Notes."),
            (
                "Which app is active?",
                "Safari is the frontmost app behind Slipstream.",
            ),
        ] {
            let result = run_live_agent_turn_with_admission(
                mac.clone(),
                &orch,
                &creds,
                Some(&sidecar),
                prompt,
                "Whole screen",
                OperatingMode::Drive,
                orch.current_generation(),
                mac.current_cancel_epoch(),
            )
            .await
            .unwrap();
            assert_eq!(result.summary, expected);
            assert!(result.dsl_plan.is_empty());
            assert_eq!(result.gear_used, "Gear 0 · Window list");
            assert_eq!(result.model_used, LOCAL_WINDOW_INFO);
            assert!(!result.executed_live);
        }
        server.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn local_window_answers_stay_in_the_thread_and_out_of_planner_requests() {
        let scope_for = |target: &str| {
            HistoryScope::resolve(
                Uuid::nil(),
                OperatingMode::Drive,
                target,
                Some(&history_identity(target)),
            )
        };
        let answer = |text: &str, scope: &str, model: &str| DialogueTurn {
            history_scope: scope_for(scope),
            role: "assistant".into(),
            text: text.into(),
            target: scope.into(),
            model_used: Some(model.into()),
            actions: vec![],
            elapsed_ms: None,
            status: None,
        };
        let history = [
            answer(
                "AppNameSentinel",
                "Whole screen",
                "Local window information",
            ),
            answer("PreviousGlobalResult", "Whole screen", "fixture"),
            answer("NotesResult", "Notes", "fixture"),
            answer("MailResult", "Mail", "fixture"),
        ];
        let build = |target| {
            format_observation_context(
                "Try again",
                target,
                &[],
                &[],
                false,
                None,
                (1440, 900),
                &history,
                scope_for(target).as_deref(),
            )
        };
        for target in ["Whole screen", "Notes", "Mail"] {
            assert!(!build(target).contains("AppNameSentinel"));
        }
        let desktop = build("Whole screen");
        assert!(desktop.contains("PreviousGlobalResult"));
        assert!(!desktop.contains("NotesResult") && !desktop.contains("MailResult"));
        let notes = build("Notes");
        assert!(!notes.contains("PreviousGlobalResult") && !notes.contains("MailResult"));
        assert!(notes.contains("NotesResult"));
        let mail = build("Mail");
        assert!(!mail.contains("PreviousGlobalResult") && !mail.contains("NotesResult"));
        assert!(mail.contains("MailResult"));
        assert!(
            serde_json::to_string(&history)
                .unwrap()
                .contains("AppNameSentinel")
        );
    }

    #[test]
    fn local_app_questions_respect_scope_intent_and_uncertain_focus() {
        let ask = |prompt, target, mode| local_app_question(prompt, target, mode, &[]);
        for scope in ["Current window", "Active window", "Notes", ""] {
            assert!(ask("List open apps", scope, OperatingMode::Drive).is_none());
        }
        for mode in [
            OperatingMode::Background,
            OperatingMode::DryRun,
            OperatingMode::Guide,
        ] {
            assert!(ask("List open apps", "Whole screen", mode).is_none());
        }
        for prompt in [
            "Close open apps",
            "List open apps and quit",
            "Which app is active in Notes?",
            "Type what apps are open",
            "What windows are open?",
            "What did I have open?",
        ] {
            assert!(ask(prompt, "Whole screen", OperatingMode::Drive).is_none());
        }
        assert_eq!(
            ask("Which app is active?", "Whole screen", OperatingMode::Drive).as_deref(),
            Some("I couldn't verify the active app.")
        );
    }

    #[test]
    fn system1_window_summaries_filter_overlay_and_prioritize_mentioned_apps() {
        let wins = vec![
            slipstream_core::WindowSummary {
                window_id: 10,
                owner_pid: 100,
                start_time_ticks: 100,
                app_name: "Slipstream".into(),
                title: "Slipstream".into(),
                rect: slipstream_core::RectPx {
                    x: 0,
                    y: 0,
                    width: 600,
                    height: 56,
                },
                is_focused: true,
            },
            slipstream_core::WindowSummary {
                window_id: 11,
                owner_pid: 101,
                start_time_ticks: 101,
                app_name: "Safari".into(),
                title: "GitHub — slipstream".into(),
                rect: slipstream_core::RectPx {
                    x: 0,
                    y: 0,
                    width: 1440,
                    height: 900,
                },
                is_focused: false,
            },
            slipstream_core::WindowSummary {
                window_id: 12,
                owner_pid: 102,
                start_time_ticks: 102,
                app_name: "Notes".into(),
                title: "Notes".into(),
                rect: slipstream_core::RectPx {
                    x: 20,
                    y: 20,
                    width: 800,
                    height: 600,
                },
                is_focused: false,
            },
        ];

        assert_eq!(
            format_open_apps_summary(&wins),
            "Open apps: Safari (GitHub — slipstream), Notes"
        );
        assert_eq!(
            format_active_window_summary(&wins),
            "Active window: Safari — \"GitHub — slipstream\""
        );

        let cands = select_app_candidates("Switch over to Calculator", &wins);
        assert_eq!(cands.first().map(String::as_str), Some("Calculator"));
        assert!(!requires_multistep_or_text_entry(
            "What apps are open on my computer?"
        ));
        assert!(requires_multistep_or_text_entry(
            "Open Safari and search for Rust"
        ));
    }

    #[tokio::test]
    async fn v11_word_boundary_app_detection_admission_cancel_and_window_unprojection() {
        let mail_win = slipstream_core::WindowSummary {
            window_id: 21,
            owner_pid: 201,
            start_time_ticks: 201,
            app_name: "Mail".into(),
            title: "Inbox".into(),
            rect: slipstream_core::RectPx {
                x: 400,
                y: 200,
                width: 600,
                height: 400,
            },
            is_focused: false,
        };
        let notes_win = slipstream_core::WindowSummary {
            window_id: 22,
            owner_pid: 202,
            start_time_ticks: 202,
            app_name: "Notes".into(),
            title: "Scratch".into(),
            rect: slipstream_core::RectPx {
                x: 40,
                y: 60,
                width: 700,
                height: 500,
            },
            is_focused: true,
        };
        let wins = vec![notes_win, mail_win.clone()];

        // P0-04: Typed payload `"type email"` or substring `"gmail"` MUST NEVER match `Mail`!
        assert_eq!(detect_mentioned_app("type email", &wins), None);
        assert_eq!(detect_mentioned_app("write notes to team", &wins), None);
        assert_eq!(detect_mentioned_app("click Search in gmail", &wins), None);
        assert_eq!(
            detect_mentioned_app("open Mail", &wins),
            Some("Mail".into())
        );

        // P0-07: Stop / barge-in arriving after request admission MUST reject dispatch!
        let mac = Arc::new(MacOsBackend::new(false));
        let orch = Orchestrator::new(
            Arc::clone(&mac),
            slipstream_compat::SkydiveCompatProfile::default(),
        );
        let adm_gen = orch.current_generation();
        let adm_ep = mac.current_cancel_epoch();
        assert!(verify_turn_not_cancelled(&mac, &orch, adm_gen, adm_ep).is_ok());
        let _ = orch.trigger_barge_in().await;
        assert!(verify_turn_not_cancelled(&mac, &orch, adm_gen, adm_ep).is_err());

        // P1-05: Window-cropped `0..1000` coordinate `(500, 500)` on offset window `x=400, y=200, w=600, h=400`
        // maps to display pixel `(700, 400)` -> `(486, 444)` on `1440×900` full display!
        let (unproj_line, _, _) = crate::mission::unproject_dsl_preserving_ax(
            "click 500,500",
            None,
            (600, 400),
            Some(&mail_win.rect),
            (1440, 900),
            &[],
        )
        .unwrap();
        assert_eq!(unproj_line, "click 486,444");
    }

    #[test]
    fn zoom_context_requires_an_actual_attachment() {
        let zoom = ModelContext {
            full: "full",
            saved_route: None,
            projected: Some("crop"),
            budget_guard: None,
            enforce_idle_pause: false,
            history_thumbnails: &[],
            live_delta_tx: None,
        };
        // Subscription can omit an image even when a screenshot was requested.
        assert_eq!(zoom.for_image(true), "crop");
        assert_eq!(zoom.for_image(false), "full");
        let plain = ModelContext::from("plain");
        assert_eq!(plain.for_image(true), "plain");
        assert_eq!(plain.for_image(false), "plain");
    }

    #[tokio::test]
    async fn ollama_zoom_context_tracks_each_outgoing_image() {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use serde_json::{Value, json};

        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let posts = requests.clone();
        let app = Router::new().route(
            "/api/chat",
            post(move |Json(body): Json<Value>| async move {
                let mut log = posts.lock().unwrap();
                log.push(body);
                if log.len() == 1 {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "Unsupported image input"})),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({"message": {"content": "stop"}})),
                )
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let context = ModelContext {
            full: "full",
            saved_route: None,
            projected: Some("crop"),
            budget_guard: None,
            enforce_idle_pause: false,
            history_thumbnails: &[],
            live_delta_tx: None,
        };
        // Reject the first image, accept the next, then omit one by model capability.
        let cases = [
            ("test-vision", false),
            ("test-vision", true),
            ("test-text", false),
        ];
        for (model, attached) in cases {
            let (reply, used, _, vision, _) = query_ollama(
                &base,
                model.into(),
                ModelInstructions::Desktop("system"),
                context,
                Some("AAAA"),
            )
            .await
            .unwrap();
            assert_eq!(reply, "stop");
            assert_eq!(used, model);
            assert_eq!(vision, attached);
        }
        server.abort();

        let log = requests.lock().unwrap();
        let expected = [
            ("test-vision", true),
            ("test-vision", false),
            ("test-vision", true),
            ("test-text", false),
        ];
        assert_eq!(log.len(), expected.len());
        for (body, (model, image)) in log.iter().zip(expected) {
            let user = if image {
                json!({"role": "user", "content": "crop", "images": ["AAAA"]})
            } else {
                json!({"role": "user", "content": "full"})
            };
            assert_eq!(
                body,
                &json!({
                    "model": model, "stream": false, "think": false,
                    "messages": [{"role": "system", "content": "system"}, user]
                })
            );
        }
    }

    #[tokio::test]
    async fn universal_openai_compat_degrades_strict_fields_retries_503_and_supports_local_servers()
    {
        use axum::{
            Json, Router,
            http::StatusCode,
            routing::{get, post},
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. URL normalization + loopback sovereignty enforcement + broad vision heuristic
        assert_eq!(
            crate::credentials::normalize_openai_base_url(
                "https://openrouter.ai/api/v1/chat/completions/"
            ),
            "https://openrouter.ai/api/v1"
        );
        assert!(
            crate::credentials::validate_loopback_local_url("http://127.0.0.1:1234/v1").is_ok()
        );
        assert!(crate::credentials::validate_loopback_local_url("http://8.8.8.8:8080/v1").is_err());
        assert!(model_supports_vision_heuristic("gemma3:12b"));
        assert!(model_supports_vision_heuristic("muse-glimmer-1.5-30b"));
        assert!(model_supports_vision_heuristic("llama-3.2-11b-vision"));
        assert!(!model_supports_vision_heuristic("deepseek-r1-distill-7b"));

        // 2. Mock strict local OpenAI-compatible server (like LM Studio / llama.cpp / LiteLLM):
        //    - First chat request fails with transient 503 (tests retry recovery)
        //    - Next rejects `chat_template_kwargs` + `reasoning_effort` with 400 extra_forbidden
        //    - Next rejects `image_url` array on a text-only local model with 400
        //    - Final text-only request succeeds with 200 OK!
        let call_count = Arc::new(AtomicUsize::new(0));
        let calls_for_route = Arc::clone(&call_count);
        let payloads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captures = payloads.clone();

        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(serde_json::json!({
                        "data": [
                            { "id": "local-text-only-7b" },
                            { "id": "qwen3-vl-8b-local" }
                        ]
                    }))
                }),
            )
            .route(
                "/v1/chat/completions",
                post(move |headers: axum::http::HeaderMap, bytes: axum::body::Bytes| {
                    let c = Arc::clone(&calls_for_route);
                    let captures = captures.clone();
                    async move {
                        assert_eq!(headers[axum::http::header::CONTENT_TYPE], "application/json");
                        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                        captures.lock().unwrap().push(bytes);
                        let n = c.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            return (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({ "error": { "message": "transient overload" } })),
                            );
                        }
                        if body.get("chat_template_kwargs").is_some()
                            || body.get("reasoning_effort").is_some()
                        {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": { "message": "extra_forbidden: chat_template_kwargs and reasoning_effort are not supported" }
                                })),
                            );
                        }
                        let user_content = &body["messages"][1]["content"];
                        if user_content.is_array() {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({
                                    "error": { "message": "This model does not support image input; content must be a string" }
                                })),
                            );
                        }
                        if user_content == "Ping. Reply with OK." {
                            assert_eq!(body["messages"][0]["content"], ModelInstructions::ConnectionTest.text());
                        } else {
                            assert!(body["messages"][0]["content"].as_str().unwrap()
                                .starts_with(PrefixCacheBuilder::new("macos", "", false).static_prefix()));
                        }
                        let reply = match body["model"].as_str() {
                            Some("unexpected-reply") => "OK. Fixture data",
                            Some("empty-reply") => " ",
                            _ => "OK",
                        };
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "model": body["model"],
                                "choices": [{ "message": { "content": reply } }]
                            })),
                        )
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 3. Test local loopback envelope against our mock strict OpenAI-compatible server
        let creds = StoredCredentials {
            selected_envelope: Some("local".into()),
            local_server_url: format!("http://{addr}/v1"),
            local_model: Some("local-text-only-7b".into()),
            ..Default::default()
        };

        let (reply, model_used, gear, used_vision) =
            query_system2_with_instructions_and_vision_receipt(
                &creds,
                "System",
                "User ping",
                Some(&[0, 0, 0]),
            )
            .await
            .expect("Strict local OpenAI-compatible server should succeed via automatic fallback");
        {
            let requests = payloads.lock().unwrap();
            assert_eq!(requests.len(), 4);
            assert_eq!(requests[0], requests[1], "503 retries the same bytes");
            assert_ne!(requests[1], requests[2], "unsupported options dropped");
            assert_ne!(requests[2], requests[3], "image removed on text fallback");
        }
        assert_eq!(reply, "OK");
        assert_eq!(model_used, "local-text-only-7b");
        assert!(gear.contains("Local"));
        assert!(
            !used_vision,
            "Must report used_vision=false after text-only fallback"
        );
        assert!(call_count.load(Ordering::SeqCst) >= 4);

        // 4. Test `test_model_connection` end-to-end against the same mock local server
        let probe =
            test_model_connection(&creds, Some("local"), None, Some("local-text-only-7b")).await;
        assert!(probe.ok, "Connection test should pass: {:?}", probe);
        assert_eq!(probe.model, "local-text-only-7b");
        for model in ["unexpected-reply", "empty-reply"] {
            let bad = test_model_connection(&creds, Some("local"), None, Some(model)).await;
            assert!(
                !bad.ok,
                "rejected model reply cannot produce a passing time"
            );
            assert!(!bad.message.contains("Fixture data"));
        }

        srv.abort();
    }
}
