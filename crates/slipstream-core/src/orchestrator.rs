use crate::platform::{
    ActuationFence, AxElement, BoundProcessIdentity, CommandWingBounds, ExecutionReceipt,
    OperatingMode, PhysicalInterruptEvent, PlatformBackend, PlatformError,
};
use crate::ring::FrameRing;
use crate::safety::{
    ActionSignature, NoOpLoopBreaker, SafetyGate, SafetyVerdict, SystemOneSafetyScore,
    has_ambiguous_actionable_overlap, is_actionable_ax_role, matching_ax_elements_at_norm_point,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use slipstream_compat::{
    DslCommand, IncrementalDslParser, LabelStyle, ReleasedReport, SkydiveCompatProfile, TargetSpec,
    TelemetryStages,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Gear-0 `<2 ms` deterministic reflex matcher (combines Freefall instant commands
/// and OpenSky built-in zero-model local commands, including `"again"` / `"a little more"`).
#[derive(Debug, Default)]
pub struct ReflexMemory {
    last_scroll_dy: Option<i32>,
}

impl ReflexMemory {
    pub fn try_match(&mut self, utterance: &str) -> Option<DslCommand> {
        let cleaned = utterance.trim().trim_end_matches(['.', '!', '?']).trim();
        // Most short commands already arrive in lowercase. Borrow them and
        // keep the original text untouched for type and label payloads.
        let folded = cleaned
            .bytes()
            .any(|b| b.is_ascii_uppercase())
            .then(|| cleaned.to_ascii_lowercase());
        let lower = folded
            .as_deref()
            .unwrap_or(cleaned)
            .trim_start_matches("hey slipstream ")
            .trim_start_matches("slipstream ")
            .trim_start_matches("please ")
            .trim_end_matches(" please")
            .trim();

        match lower {
            "scroll down" | "page down" => {
                self.last_scroll_dy = Some(600);
                Some(DslCommand::Scroll { dy: 600, dx: 0 })
            }
            "scroll up" | "page up" => {
                self.last_scroll_dy = Some(-600);
                Some(DslCommand::Scroll { dy: -600, dx: 0 })
            }
            "again" => self
                .last_scroll_dy
                .map(|dy| DslCommand::Scroll { dy, dx: 0 }),
            "a little more" => self
                .last_scroll_dy
                .map(|dy| DslCommand::Scroll { dy: dy / 2, dx: 0 }),
            "new tab" => Some(DslCommand::Hotkey {
                chord: "primary+t".into(),
            }),
            "close tab" => Some(DslCommand::Hotkey {
                chord: "primary+w".into(),
            }),
            "next tab" => Some(DslCommand::Hotkey {
                chord: "ctrl+tab".into(),
            }),
            "previous tab" => Some(DslCommand::Hotkey {
                chord: "ctrl+shift+tab".into(),
            }),
            "zoom in" => Some(DslCommand::Hotkey {
                chord: "primary+=".into(),
            }),
            "zoom out" => Some(DslCommand::Hotkey {
                chord: "primary+-".into(),
            }),
            "back" | "go back" => Some(DslCommand::Hotkey {
                chord: "primary+[".into(),
            }),
            "copy" => Some(DslCommand::Hotkey {
                chord: "primary+c".into(),
            }),
            "paste" => Some(DslCommand::Hotkey {
                chord: "primary+v".into(),
            }),
            "undo" => Some(DslCommand::Hotkey {
                chord: "primary+z".into(),
            }),
            "stop" | "cancel" => Some(DslCommand::Stop),
            "clear" | "clear drawings" => Some(DslCommand::Clear { canvas: None }),
            _ => {
                if let Some(rest) = cleaned
                    .strip_prefix("type ")
                    .or_else(|| cleaned.strip_prefix("Type "))
                {
                    return Some(DslCommand::Type {
                        value: rest.to_string(),
                    });
                }
                if let Some(rest) = cleaned
                    .strip_prefix("label ")
                    .or_else(|| cleaned.strip_prefix("Label "))
                {
                    return Some(DslCommand::Label {
                        point: (500, 500),
                        style: LabelStyle::Headline,
                        text: rest.to_string(),
                        mods: Default::default(),
                    });
                }
                if let Some(chord) = lower.strip_prefix("press ") {
                    if chord.contains('+') {
                        return Some(DslCommand::Hotkey {
                            chord: chord.replace("cmd+", "primary+"),
                        });
                    } else {
                        return Some(DslCommand::Press {
                            key: chord.to_string(),
                        });
                    }
                }
                None
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StepOutcome {
    Executed(ExecutionReceipt),
    PausedForConfirmation {
        command: DslCommand,
        reason: String,
        require_biometric: bool,
    },
    Halted {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurstReport {
    pub generation: u64,
    pub outcomes: Vec<StepOutcome>,
    pub telemetry: TelemetryStages,
}

/// A mission dispatches one burst per directive. Keep the destination of a
/// successful click with its batch, never in process-wide cursor state.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum BackgroundInputTarget {
    CurrentFocus,
    #[default]
    Unverified,
    Clicked {
        owner: Option<(u32, u64)>,
        field: Box<AxElement>,
    },
}

impl BackgroundInputTarget {
    fn after_click(
        owner: Option<(u32, u64)>,
        clicked: Option<&AxElement>,
        hits: &[&AxElement],
    ) -> Self {
        // A container can surround a field. Two actionable controls, even
        // identically labelled ones, cannot establish a unique destination.
        let Some(el) = clicked else {
            return Self::Unverified;
        };
        if !el.is_enabled
            || el.is_password
            || el.window_id == 0
            || el.rect_px.width == 0
            || el.rect_px.height == 0
            || hits
                .iter()
                .filter(|e| is_actionable_ax_role(&e.role) || e.is_text_control())
                .nth(1)
                .is_some()
        {
            return Self::Unverified;
        }
        if el.is_text_control() {
            Self::Clicked {
                owner,
                field: Box::new(el.clone()),
            }
        } else if is_actionable_ax_role(&el.role) {
            Self::CurrentFocus
        } else {
            Self::Unverified
        }
    }

    fn expected_text_focus(
        &self,
        owner: Option<(u32, u64)>,
        is_batch: bool,
        live: Option<&AxElement>,
        verifies_at_dispatch: bool,
    ) -> Result<Option<AxElement>, PlatformError> {
        let (clicked_owner, field) = match self {
            Self::CurrentFocus => return Ok(live.cloned()),
            Self::Unverified => return Err(PlatformError::TextFocusUnavailable),
            Self::Clicked { owner, field } => (*owner, field.as_ref()),
        };
        // Some web views expose focus only through the backend's narrow
        // field query. In that case it still receives the original field and
        // must verify it before sending any text. A mismatch always blocks.
        let focus_matches = live.map_or(verifies_at_dispatch && owner.is_some(), |el| {
            el.is_enabled
                && !el.is_password
                && el.rect_px.width > 0
                && el.rect_px.height > 0
                && (el.id == "focused"
                    || (el.window_id == field.window_id && el.rect_px == field.rect_px))
                && crate::safety::focused_ax_element_matches_snapshot(
                    el,
                    std::slice::from_ref(field),
                )
        });
        if clicked_owner != owner
            || (is_batch && owner.is_none())
            || !field.is_text_control()
            || !field.is_enabled
            || field.is_password
            || field.window_id == 0
            || field.id == "focused"
            || !focus_matches
        {
            return Err(PlatformError::TextFocusUnavailable);
        }
        Ok(Some(field.clone()))
    }
}

/// Keep the planner's controls separate from the live safety snapshot.
/// An explicitly empty refresh must not be replaced with a later observation.
pub struct BurstObservation<'a> {
    pub observed: &'a [AxElement],
    pub refreshed: Option<&'a [AxElement]>,
    pub input_target: Option<&'a mut BackgroundInputTarget>,
    pub visual_hash: Option<[u8; 32]>,
}

impl<'a> BurstObservation<'a> {
    fn current(observed: &'a [AxElement]) -> Self {
        Self {
            observed,
            refreshed: None,
            input_target: None,
            visual_hash: None,
        }
    }
}

/// Core 4-Gear Speculative Orchestrator with synchronous barge-in generation fencing.
pub struct Orchestrator<B: PlatformBackend> {
    pub backend: Arc<B>,
    pub frame_ring: FrameRing,
    pub safety_gate: SafetyGate,
    pub profile: SkydiveCompatProfile,
    pub wing_bounds: CommandWingBounds,
    generation: AtomicU64,
    reflex: Mutex<ReflexMemory>,
    loop_breaker: Mutex<NoOpLoopBreaker>,
}

impl<B: PlatformBackend> Orchestrator<B> {
    pub fn new(backend: Arc<B>, profile: SkydiveCompatProfile) -> Self {
        let disp = backend.primary_display();
        Self {
            backend,
            frame_ring: FrameRing::new(profile.stream.frame_ring_slots),
            safety_gate: SafetyGate::default(),
            profile,
            wing_bounds: CommandWingBounds::new_for_display(&disp),
            generation: AtomicU64::new(1),
            reflex: Mutex::new(ReflexMemory::default()),
            loop_breaker: Mutex::new(NoOpLoopBreaker::default()),
        }
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Synchronous `< 1 µs` atomic generation fence bump (`P0-H`), allowing `Stop`/`Pause`/shutdown
    /// to invalidate in-flight bursts BEFORE acquiring any SQLite lock or draining release reports.
    pub fn bump_generation_fast(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Synchronous speech barge-in / human takeover fence: immediately invalidates
    /// any in-flight speculative burst and releases held OS keys/buttons.
    pub async fn trigger_barge_in(&self) -> u64 {
        self.trigger_barge_in_with_report().await.0
    }

    /// Bumps generation, resets the loop breaker, releases verified held OS input, and returns
    /// both the new generation and the exact `ReleasedReport` (including any skipped stale-PID items).
    pub async fn trigger_barge_in_with_report(&self) -> (u64, ReleasedReport) {
        let next = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.loop_breaker.lock().reset();
        let mut report = self.backend.emergency_release_all().await;
        if let Some(warn) = self.backend.drain_release_warnings_for_owner()
            && !report.message.contains(&warn)
        {
            if report.message == "All held keys, modifiers, and mouse buttons were released." {
                report.message = warn;
            } else {
                report.message = format!("{} — {warn}", report.message);
            }
        }
        (next, report)
    }

    /// Advances orchestrator generation and resets the loop breaker on process shutdown after
    /// durable hold release and `.hwlock` revocation have already completed inside `BEGIN IMMEDIATE`
    /// (`P0-I`), avoiding a delayed post-revocation Phase-2 `holds.sqlite` sweep that could clobber
    /// a newly admitted successor CLI process.
    pub fn advance_generation_for_shutdown(&self) -> u64 {
        let next = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.loop_breaker.lock().reset();
        next
    }

    pub fn try_gear0_reflex(&self, utterance: &str) -> Option<DslCommand> {
        self.reflex.lock().try_match(utterance)
    }

    pub fn check_action_signature(
        &self,
        sig: Option<&ActionSignature>,
        current_frame_hash: [u8; 32],
    ) -> Result<(), &'static str> {
        self.loop_breaker.lock().check(sig, current_frame_hash)
    }

    pub fn record_action_signature(
        &self,
        sig: Option<ActionSignature>,
        current_frame_hash: [u8; 32],
    ) {
        self.loop_breaker.lock().record(sig, current_frame_hash);
    }

    pub fn check_and_record_action_signature(
        &self,
        sig: Option<ActionSignature>,
        current_frame_hash: [u8; 32],
    ) -> Result<(), &'static str> {
        self.loop_breaker
            .lock()
            .check_and_record(sig, current_frame_hash)
    }

    /// Streams newline-DSL output chunks (`\n` immediate dispatch), validates binary
    /// grammar invariants, runs the Two-Tier Safety Gate + unobstructed hit-test +
    /// Command-Wing occlusion dodge, and verifies frame progress between speculative steps.
    pub async fn execute_streaming_dsl_burst(
        &self,
        expected_gen: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
    ) -> Result<BurstReport, PlatformError> {
        self.execute_dsl_burst_with_options(
            expected_gen,
            self.backend.current_cancel_epoch(),
            dsl_stream,
            mode,
            bound,
            s1_scores,
            BurstObservation::current(&[]),
            false,
            true,
            None,
        )
        .await
    }

    /// Fast execution path for System-1, keyboard workflows, and pre-grounded coordinates:
    /// runs the full grammar, barge-in fence, physical interrupt check, and Two-Tier Safety Gate
    /// without spawning redundant before/after screen-capture processes (~250 ms faster & zero TCC popups).
    pub async fn execute_fast_dsl_burst(
        &self,
        expected_gen: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
    ) -> Result<BurstReport, PlatformError> {
        self.execute_dsl_burst_with_options(
            expected_gen,
            self.backend.current_cancel_epoch(),
            dsl_stream,
            mode,
            bound,
            s1_scores,
            BurstObservation::current(&[]),
            false,
            false,
            None,
        )
        .await
    }

    /// Fast execution path supplying an already-captured Accessibility snapshot so `@eN` target identity,
    /// password-field flags, destructive button labels, and measured System-1 confidence scores are preserved
    /// all the way through `SafetyGate::evaluate` and `NoOpLoopBreaker`.
    pub async fn execute_fast_dsl_burst_with_ax(
        &self,
        expected_gen: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
        provided_ax: &[AxElement],
    ) -> Result<BurstReport, PlatformError> {
        self.execute_dsl_burst_with_options(
            expected_gen,
            self.backend.current_cancel_epoch(),
            dsl_stream,
            mode,
            bound,
            s1_scores,
            BurstObservation::current(provided_ax),
            false,
            false,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_fast_dsl_burst_scoped(
        &self,
        expected_gen: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
        provided_ax: &[AxElement],
        preconfirmed_messaging: bool,
    ) -> Result<BurstReport, PlatformError> {
        self.execute_fast_dsl_burst_scoped_with_epoch(
            expected_gen,
            self.backend.current_cancel_epoch(),
            dsl_stream,
            mode,
            bound,
            s1_scores,
            provided_ax,
            preconfirmed_messaging,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_fast_dsl_burst_scoped_with_epoch(
        &self,
        expected_gen: u64,
        baseline_cancel_epoch: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
        provided_ax: &[AxElement],
        preconfirmed_messaging: bool,
    ) -> Result<BurstReport, PlatformError> {
        self.execute_dsl_burst_with_options(
            expected_gen,
            baseline_cancel_epoch,
            dsl_stream,
            mode,
            bound,
            s1_scores,
            BurstObservation::current(provided_ax),
            preconfirmed_messaging,
            false,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute_fast_dsl_burst_fenced(
        &self,
        expected_gen: u64,
        baseline_cancel_epoch: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
        provided_ax: &[AxElement],
        preconfirmed_messaging: bool,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<BurstReport, PlatformError> {
        self.execute_observed_dsl_burst_fenced(
            expected_gen,
            baseline_cancel_epoch,
            dsl_stream,
            mode,
            bound,
            s1_scores,
            BurstObservation::current(provided_ax),
            preconfirmed_messaging,
            fence,
        )
        .await
    }

    /// Execute the observed plan against the controls verified after activation.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_observed_dsl_burst_fenced(
        &self,
        expected_gen: u64,
        baseline_cancel_epoch: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
        observation: BurstObservation<'_>,
        preconfirmed_messaging: bool,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<BurstReport, PlatformError> {
        self.execute_dsl_burst_with_options(
            expected_gen,
            baseline_cancel_epoch,
            dsl_stream,
            mode,
            bound,
            s1_scores,
            observation,
            preconfirmed_messaging,
            false,
            fence,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_dsl_burst_with_options(
        &self,
        expected_gen: u64,
        baseline_cancel_epoch: u64,
        dsl_stream: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        s1_scores: &[SystemOneSafetyScore],
        observation: BurstObservation<'_>,
        preconfirmed_messaging: bool,
        capture_frames: bool,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<BurstReport, PlatformError> {
        let t0 = Instant::now();
        // `P0-G`: Never collect unbound whole-screen accessibility or screenshot observations
        // in `Background` mode on platforms enforcing strict process-bound background isolation!
        if mode == OperatingMode::Background
            && bound.filter(|b| b.pid > 0).is_none()
            && self.backend.requires_bound_for_background_observation()
        {
            return Err(PlatformError::ProcessIdentityMismatch(
                "Background mode requires a verified bound target process before observation or actuation"
                    .into(),
            ));
        }
        let mut ax_snapshot = if let Some(refreshed) = observation.refreshed {
            refreshed.to_vec()
        } else if !observation.observed.is_empty() {
            observation.observed.to_vec()
        } else {
            self.backend
                .snapshot_accessibility(bound)
                .await
                .unwrap_or_default()
        };

        let mut current_hash: [u8; 32] = if capture_frames {
            let frame = self.backend.capture_frame(bound).await?;
            self.frame_ring.push(frame)
        } else if let Some(visual_hash) = observation.visual_hash {
            visual_hash
        } else {
            compute_ax_state_hash(&ax_snapshot, bound)
        };
        let capture_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let disp = self.backend.primary_display();
        let wing_rect = self.wing_bounds.place(&disp.rect, None);

        let mut parser = IncrementalDslParser::default();
        let max_step_delta = parser.max_step_delta;
        // Propagate physically held OS modifiers/buttons AND last tracked cursor position across
        // separate single-directive bursts so `SPEC.md:19` (release before confirm/text/hotkey) AND
        // `SPEC.md:20` (per-step move delta cap `DslError::MoveTooLarge`) hold across mission steps!
        let mut tracked_move_cursor: Option<(i32, i32)> = self.backend.last_cursor_norm();
        parser.held.last_cursor = tracked_move_cursor;
        let (held_keys, held_buttons) = self.backend.held_input_snapshot();
        if !held_keys.is_empty() || !held_buttons.is_empty() {
            for k in held_keys {
                parser.held.keys.insert(k);
            }
            for b in held_buttons {
                parser.held.mouse_buttons.insert(b);
            }
        } else if self.backend.has_held_inputs() {
            parser.held.keys.insert("os_held_input".into());
        }
        let mut parsed_lines = parser.feed_chunk(dsl_stream);
        if let Some(tail) = parser.flush_trailing() {
            parsed_lines.push(tail);
        }
        let total_lines = parsed_lines.len();
        // Later references in one parsed plan still refer to the original
        // observation, even after a mutation or wait has refreshed the tree.
        let captured_plan =
            (total_lines > 1 && observation.refreshed.is_none() && observation.observed.is_empty())
                .then(|| ax_snapshot.clone());
        let planned_controls = captured_plan.as_deref().unwrap_or(observation.observed);

        let mut outcomes = Vec::new();
        let mut first_dispatch_ms = None;
        let mut first_injection_ms = None;
        let mut virtual_cursor_norm: Option<(i32, i32)> =
            self.backend.last_cursor_norm().or_else(|| {
                if mode == OperatingMode::Drive {
                    self.backend.current_cursor_norm()
                } else {
                    None
                }
            });
        // Pointer-only bursts never consume keyboard focus. Mixed bursts still
        // bind the original focus before their first action and refresh after changes.
        let uses_keyboard = parsed_lines.iter().flatten().any(is_keyboard_command);
        let mut last_focused_el = if uses_keyboard {
            self.backend.snapshot_focused_element(bound).await
        } else {
            None
        };
        // `P0 · Keyboard authorization transfer`: Bind keyboard messaging authorization strictly to
        // the exact focused control observed when authorization was granted so mid-turn focus
        // shifts into another recipient's composer (`Bob` while `Alice` was authorized) NEVER
        // inherit `preconfirmed_messaging`!
        let mut bound_authorized_focus: Option<AxElement> = last_focused_el.clone();
        let owner = bound
            .filter(|b| b.pid != 0 && b.start_time_ticks != 0)
            .map(|b| (b.pid, b.start_time_ticks));
        let is_batch = observation.input_target.is_some();
        let mut local_target = BackgroundInputTarget::CurrentFocus;
        let input_target = observation.input_target.unwrap_or(&mut local_target);

        let is_preview_mode = mode == OperatingMode::DryRun || mode == OperatingMode::Guide;

        for (idx, line_res) in parsed_lines.into_iter().enumerate() {
            if let Some(f) = fence
                && let Err(e) = f.check_active()
            {
                if !is_preview_mode && e != PlatformError::PhysicalPreemption {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                return Err(e);
            }
            if self.backend.current_cancel_epoch() != baseline_cancel_epoch {
                let was_pause = self.backend.last_cancel_was_pause();
                if !is_preview_mode && !was_pause {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                return Err(if was_pause {
                    PlatformError::PhysicalPreemption
                } else {
                    PlatformError::EmergencyStop
                });
            }
            if self.current_generation() != expected_gen {
                if !is_preview_mode {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                outcomes.push(StepOutcome::Halted {
                    reason: "Interrupted by spoken barge-in".into(),
                });
                break;
            }
            match self
                .backend
                .poll_physical_interrupt(self.profile.takeover.sensitivity)
            {
                PhysicalInterruptEvent::DoubleEscapeKill => {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                    return Err(PlatformError::EmergencyStop);
                }
                PhysicalInterruptEvent::MouseTakeover
                | PhysicalInterruptEvent::KeyboardTakeover
                    if mode == OperatingMode::Drive =>
                {
                    let _ = self.backend.emergency_release_all_fenced(true, fence).await;
                    return Err(PlatformError::PhysicalPreemption);
                }
                _ => {}
            }

            let mut cmd = match line_res {
                Ok(c) => c,
                Err(e) => {
                    if !is_preview_mode {
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(false, fence)
                            .await;
                    }
                    outcomes.push(StepOutcome::Halted {
                        reason: e.to_string(),
                    });
                    break;
                }
            };

            // `P0-E` / `P0-12`: Never allow a targetless `click`, `right_click`, or `double_click`
            // to bypass AX control classification and `SafetyGate`! Materialize against the tracked
            // cursor position (or live physical cursor in Drive mode), or halt fail-closed if unknown.
            let targetless_click = matches!(
                &cmd,
                DslCommand::Click { target: None }
                    | DslCommand::RightClick { target: None }
                    | DslCommand::DoubleClick { target: None }
            );
            if targetless_click {
                let fallback_pt = virtual_cursor_norm.or_else(|| {
                    if mode == OperatingMode::Drive {
                        self.backend.current_cursor_norm()
                    } else {
                        None
                    }
                });
                let Some((cx, cy)) = fallback_pt else {
                    if !is_preview_mode {
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(false, fence)
                            .await;
                    }
                    outcomes.push(StepOutcome::Halted {
                        reason:
                            "Targetless click requires an explicit target or prior move; refusing blind click."
                                .into(),
                    });
                    break;
                };
                let materialized_target = Some(TargetSpec::NormPoint { x: cx, y: cy });
                cmd = match cmd {
                    DslCommand::Click { .. } => DslCommand::Click {
                        target: materialized_target,
                    },
                    DslCommand::RightClick { .. } => DslCommand::RightClick {
                        target: materialized_target,
                    },
                    DslCommand::DoubleClick { .. } => DslCommand::DoubleClick {
                        target: materialized_target,
                    },
                    other => other,
                };
            }

            let check_live_target =
                !is_preview_mode && self.backend.requires_ax_for_unclassified_coords();
            let changed_at = |point, live: &[&AxElement]| {
                check_live_target
                    && (idx > 0 || observation.refreshed.is_some())
                    && matching_ax_elements_at_norm_point(point, disp.rect, planned_controls)
                        .as_slice()
                        != live
            };
            let mut coordinate_changed = false;
            let mut coordinate_ambiguous_overlap = false;
            let matched_els: Vec<&AxElement> = match &cmd {
                DslCommand::Click {
                    target: Some(TargetSpec::ElementRef { id }),
                }
                | DslCommand::RightClick {
                    target: Some(TargetSpec::ElementRef { id }),
                }
                | DslCommand::DoubleClick {
                    target: Some(TargetSpec::ElementRef { id }),
                } => {
                    let found: Vec<&AxElement> =
                        ax_snapshot.iter().filter(|e| &e.id == id).collect();
                    if found.iter().any(|e| !e.is_enabled) {
                        return Err(PlatformError::Backend(format!(
                            "Target control @{id} is disabled; refusing click."
                        )));
                    }
                    found
                }
                DslCommand::Move {
                    target: TargetSpec::ElementRef { id },
                    ..
                } => ax_snapshot.iter().filter(|e| &e.id == id).collect(),
                DslCommand::Click {
                    target: Some(TargetSpec::NamedTarget { label }),
                }
                | DslCommand::RightClick {
                    target: Some(TargetSpec::NamedTarget { label }),
                }
                | DslCommand::DoubleClick {
                    target: Some(TargetSpec::NamedTarget { label }),
                } => {
                    let found: Vec<&AxElement> = ax_snapshot
                        .iter()
                        .filter(|e| e.label.eq_ignore_ascii_case(label))
                        .collect();
                    if found.iter().any(|e| !e.is_enabled) {
                        return Err(PlatformError::Backend(format!(
                            "Target control @\"{label}\" is disabled; refusing click."
                        )));
                    }
                    found
                }
                DslCommand::Move {
                    target: TargetSpec::NamedTarget { label },
                    ..
                } => ax_snapshot
                    .iter()
                    .filter(|e| e.label.eq_ignore_ascii_case(label))
                    .collect(),
                DslCommand::Click {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::RightClick {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::DoubleClick {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::Move {
                    target: TargetSpec::NormPoint { x, y },
                    ..
                } => {
                    let hits =
                        matching_ax_elements_at_norm_point((*x, *y), disp.rect, &ax_snapshot);
                    // A Background move updates only the virtual cursor.
                    coordinate_changed = (cmd.is_mutating() || mode == OperatingMode::Drive)
                        && changed_at((*x, *y), &hits);
                    if cmd.is_mutating() && has_ambiguous_actionable_overlap(&hits) {
                        coordinate_ambiguous_overlap = true;
                    }
                    if cmd.is_mutating() && !hits.is_empty() && hits.iter().all(|e| !e.is_enabled) {
                        return Err(PlatformError::Backend(
                            "Target control at coordinates is disabled; refusing click.".into(),
                        ));
                    }
                    hits
                }
                DslCommand::Drag { from, to } => {
                    let to_hits = matching_ax_elements_at_norm_point(*to, disp.rect, &ax_snapshot);
                    let from_hits =
                        matching_ax_elements_at_norm_point(*from, disp.rect, &ax_snapshot);
                    // Compare each endpoint before merging the hits for safety evaluation.
                    coordinate_changed = changed_at(*from, &from_hits) || changed_at(*to, &to_hits);
                    // Check overlap ambiguity per endpoint so two distinct source/destination controls
                    // never trigger a false drag-ambiguity pause (`P1 False drag ambiguity`)!
                    if has_ambiguous_actionable_overlap(&to_hits)
                        || has_ambiguous_actionable_overlap(&from_hits)
                    {
                        coordinate_ambiguous_overlap = true;
                    }
                    let mut hits = to_hits;
                    for h in from_hits {
                        if !hits.iter().any(|existing| existing.id == h.id) {
                            hits.push(h);
                        }
                    }
                    hits
                }
                _ => Vec::new(),
            };
            let resolved_el: Option<&AxElement> = matched_els.first().copied();

            let requires_element_resolution = matches!(
                &cmd,
                DslCommand::Click {
                    target: Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }),
                } | DslCommand::RightClick {
                    target: Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }),
                } | DslCommand::DoubleClick {
                    target: Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }),
                } | DslCommand::Move {
                    target: TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. },
                    ..
                }
            );
            let rebound = idx > 0
                && requires_element_resolution
                && resolved_el.is_some_and(|el| {
                    let mut matches = planned_controls.iter().filter(|old| old.id == el.id);
                    matches.next() != Some(el) || matches.next().is_some()
                });
            if requires_element_resolution && (matched_els.len() != 1 || rebound) {
                if !is_preview_mode {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                outcomes.push(StepOutcome::Halted {
                    reason: if rebound {
                        "The control changed after the previous step. Refresh the plan.".into()
                    } else if resolved_el.is_none() {
                        "Unresolved UI element reference; refusing blind click".into()
                    } else {
                        "Ambiguous UI element reference. Choose a single control.".into()
                    },
                });
                break;
            }

            // A numeric click (including a materialized "move @eN; click")
            // must be bound to the same window and control as a reference.
            // Keep the requested point, even when it is off-centre.
            let coordinate_click = match &cmd {
                DslCommand::Click {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::RightClick {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::DoubleClick {
                    target: Some(TargetSpec::NormPoint { x, y }),
                } => Some((*x, *y)),
                _ => None,
            };
            let expected_click = if coordinate_click.is_some() {
                matched_els
                    .iter()
                    .copied()
                    .find(|el| is_actionable_ax_role(&el.role))
            } else if requires_element_resolution && cmd.is_mutating() {
                resolved_el
            } else {
                None
            };
            if (targetless_click && coordinate_changed)
                || (check_live_target
                    && expected_click.is_some_and(|el| {
                        !el.is_enabled
                            || el.window_id == 0
                            || crate::platform::verified_point_on_control(
                                el,
                                &ax_snapshot,
                                &disp,
                                coordinate_click.unwrap_or(el.norm_center),
                            )
                            .is_none()
                    }))
            {
                let _ = self
                    .backend
                    .emergency_release_all_fenced(false, fence)
                    .await;
                outcomes.push(StepOutcome::Halted {
                    reason: PlatformError::TargetObstructedOrChanged.to_string(),
                });
                break;
            }

            if let Some(el) = resolved_el {
                let unobstructed = match self.backend.verify_unobstructed(el, bound).await {
                    Ok(v) => v,
                    Err(e) => {
                        if !is_preview_mode {
                            let _ = self
                                .backend
                                .emergency_release_all_fenced(false, fence)
                                .await;
                        }
                        return Err(e);
                    }
                };
                if !unobstructed {
                    if !is_preview_mode {
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(false, fence)
                            .await;
                    }
                    outcomes.push(StepOutcome::Halted {
                        reason: PlatformError::TargetObstructedOrChanged.to_string(),
                    });
                    break;
                }
            }

            let sig = ActionSignature::from_command(&cmd, resolved_el);
            // Only a one-click Background turn can carry a verified visual
            // change. Coordinates in a plan alone are never evidence. Match
            // the refreshed control, display and actual delivery point.
            let square = (|| {
                if mode != OperatingMode::Background
                    || capture_frames
                    || total_lines != 1
                    || observation.refreshed.is_none()
                    || coordinate_changed
                    || !matches!(&cmd, DslCommand::Click { .. })
                {
                    return None;
                }
                let pin = fence?.click_constraint()?.get()?;
                let patch = pin.square?;
                let el = expected_click?;
                let point = crate::platform::verified_point_on_control(
                    el,
                    &ax_snapshot,
                    &disp,
                    coordinate_click?,
                )?;
                (el.window_id == pin.window_id
                    && pin.display == disp
                    && point == pin.point
                    && patch.bounds.intersects_padded(point.0, point.1, -3)
                    && Instant::now() < pin.expires)
                    .then_some(patch)
            })();
            // `P1 · Recovery`: Check `NoOpLoopBreaker` BEFORE execution, and record `sig` ONLY
            // AFTER `execute_command_fenced` succeeds so a verified pre-actuation failure never
            // poisons the immediate retry on an unchanged screen!
            let loop_check =
                self.loop_breaker
                    .lock()
                    .check_observed(sig.as_ref(), current_hash, square);
            if let Err(loop_msg) = loop_check {
                if !is_preview_mode {
                    let _ = self.backend.emergency_release_all_fenced(true, fence).await;
                }
                outcomes.push(StepOutcome::Halted {
                    reason: loop_msg.to_string(),
                });
                break;
            }

            let default_s1 = SystemOneSafetyScore::default();
            let unclassified_coord_s1 = SystemOneSafetyScore {
                irreversible_risk_prob: 0.0,
                target_confidence_prob: 0.40,
                abstained: false,
            };
            let is_mutating_pointer = matches!(
                &cmd,
                DslCommand::Click { .. }
                    | DslCommand::DoubleClick { .. }
                    | DslCommand::RightClick { .. }
                    | DslCommand::Drag { .. }
            );
            let is_plain_enter_key = match &cmd {
                DslCommand::Press { key } | DslCommand::Hotkey { chord: key } => {
                    crate::safety::normalize_hotkey_chord(key) == "enter"
                }
                _ => false,
            };
            let is_activation_key = match &cmd {
                DslCommand::Press { key } | DslCommand::Hotkey { chord: key } => {
                    matches!(
                        crate::safety::normalize_hotkey_chord(key).as_str(),
                        "enter" | "space"
                    )
                }
                _ => false,
            };
            let is_keyboard_cmd = is_keyboard_command(&cmd);
            // `P0-E`: Always re-query live keyboard focus immediately before any subsequent
            // keyboard command (`idx > 0` or missing cached focus) so asynchronous modals/dialogs
            // opening during `sleep` / `wait` cannot inherit a stale benign element!
            if is_keyboard_cmd && (idx > 0 || last_focused_el.is_none()) {
                last_focused_el = self.backend.snapshot_focused_element(bound).await;
            }
            let context_focused_el = if matched_els.is_empty() && is_keyboard_cmd {
                last_focused_el.as_ref()
            } else {
                None
            };
            let s1 = if let Some(explicit_s1) = s1_scores.get(idx) {
                explicit_s1
            } else if (is_mutating_pointer && matched_els.is_empty())
                || (is_activation_key && matched_els.is_empty() && context_focused_el.is_none())
            {
                if !ax_snapshot.is_empty() || self.backend.requires_ax_for_unclassified_coords() {
                    // `P0-E`: Never assign default 95% confidence to a mutating coordinate action
                    // matching zero known AX controls OR an `Enter`/`Space` activation key press
                    // with unknown focus!
                    &unclassified_coord_s1
                } else {
                    &default_s1
                }
            } else {
                &default_s1
            };
            let secure_active = self.backend.secure_input_active();
            // `P0-C` + `P1 Native keyboard authorization` + `P0 Authorization transfer`:
            // A keyboard action (`Press` / `Hotkey`) inherits `preconfirmed_messaging` ONLY when:
            // 1. `ax_snapshot` scopes recipient authorization unambiguously to a single approved
            //    recipient digest (`snapshot_recipient_digests.len() == 1`), AND
            // 2. Live `context_focused_el` matches BOTH `ax_snapshot` AND `bound_authorized_focus`,
            //    carrying that exact single recipient digest (never another composer!).
            let is_untargeted_key_press = matched_els.is_empty()
                && matches!(&cmd, DslCommand::Press { .. } | DslCommand::Hotkey { .. });
            let effective_step_preconfirmed = if is_untargeted_key_press {
                let mut snap_digests: Vec<String> = Vec::new();
                let mut snap_ambig_or_multi = false;
                for sel in &ax_snapshot {
                    let sel_a = crate::safety::analyze_ax_element_recipient_evidence(sel);
                    if sel_a.multi_recipient || sel_a.has_unresolved_destination {
                        snap_ambig_or_multi = true;
                    }
                    for d in sel_a.destination_digests {
                        if !snap_digests.contains(&d) {
                            snap_digests.push(d);
                        }
                    }
                }
                preconfirmed_messaging
                    && !snap_ambig_or_multi
                    && snap_digests.len() == 1
                    && context_focused_el.is_some_and(|fel| {
                        let fel_a = crate::safety::analyze_ax_element_recipient_evidence(fel);
                        !fel_a.multi_recipient
                            && !fel_a.has_unresolved_destination
                            && crate::safety::focused_ax_element_matches_snapshot(fel, &ax_snapshot)
                            && bound_authorized_focus.as_ref().is_some_and(|auth_el| {
                                crate::safety::focused_ax_element_matches_snapshot(
                                    fel,
                                    std::slice::from_ref(auth_el),
                                )
                            })
                    })
            } else {
                preconfirmed_messaging
            };
            let mut combined_verdict = if is_untargeted_key_press
                && preconfirmed_messaging
                && !effective_step_preconfirmed
            {
                // `P0 · Keyboard authorization transfer`: Whenever the caller requested recipient-bound
                // `preconfirmed_messaging` for an untargeted keyboard submission (in ANY app, including
                // generic web `<textarea>` composers in Chrome/Safari without `#risk=` tags!) and live
                // focus drifted away from the single approved control, pause fail-closed!
                SafetyVerdict::RequireConfirmation {
                    reason:
                        "Focused control changed away from the authorized recipient composer before key dispatch."
                            .into(),
                    require_biometric: false,
                }
            } else if matched_els.is_empty() {
                self.safety_gate.evaluate_with_scope(
                    &cmd,
                    context_focused_el,
                    secure_active,
                    s1,
                    effective_step_preconfirmed,
                )
            } else {
                let mut strictest = SafetyVerdict::Allow;
                for candidate_el in &matched_els {
                    let v = self.safety_gate.evaluate_with_scope(
                        &cmd,
                        Some(*candidate_el),
                        secure_active,
                        s1,
                        effective_step_preconfirmed,
                    );
                    match v {
                        SafetyVerdict::BlockHard { .. } => {
                            strictest = v;
                            break;
                        }
                        SafetyVerdict::RequireConfirmation {
                            require_biometric: new_bio,
                            ..
                        } => match &strictest {
                            SafetyVerdict::Allow => strictest = v,
                            SafetyVerdict::RequireConfirmation {
                                require_biometric: old_bio,
                                ..
                            } if new_bio && !*old_bio => strictest = v,
                            _ => {}
                        },
                        SafetyVerdict::Allow => {}
                    }
                }
                strictest
            };
            if is_plain_enter_key
                && matched_els.is_empty()
                && !effective_step_preconfirmed
                && matches!(combined_verdict, SafetyVerdict::Allow)
                && context_focused_el.is_some_and(crate::safety::element_is_editable_text_input)
                && bound.is_some_and(|b| {
                    matches!(
                        b.app_name.to_ascii_lowercase().as_str(),
                        "messages"
                            | "slack"
                            | "discord"
                            | "telegram"
                            | "whatsapp"
                            | "signal"
                            | "teams"
                    )
                })
            {
                combined_verdict = SafetyVerdict::RequireConfirmation {
                    reason:
                        "Return/Enter inside messaging text input requires recipient confirmation."
                            .into(),
                    require_biometric: false,
                };
            }
            if coordinate_ambiguous_overlap && matches!(combined_verdict, SafetyVerdict::Allow) {
                let names: Vec<&str> = matched_els
                    .iter()
                    .filter(|e| is_actionable_ax_role(&e.role))
                    .map(|e| e.label.as_str())
                    .take(3)
                    .collect();
                combined_verdict = SafetyVerdict::RequireConfirmation {
                    reason: format!(
                        "Ambiguous coordinate target overlaps multiple controls ({}); confirmation required.",
                        names.join(" / ")
                    ),
                    require_biometric: false,
                };
            }
            // Preserve the safety gate's specific warning for explicit points
            // (e.g. a newly exposed Delete button or a failed AX refresh).
            // Even a benign or preconfirmed replacement must stop the gesture.
            if coordinate_changed && matches!(combined_verdict, SafetyVerdict::Allow) {
                combined_verdict = SafetyVerdict::BlockHard {
                    reason: PlatformError::TargetObstructedOrChanged.to_string(),
                };
            }
            match combined_verdict {
                SafetyVerdict::BlockHard { reason } => {
                    if !is_preview_mode {
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(false, fence)
                            .await;
                    }
                    outcomes.push(StepOutcome::Halted { reason });
                    break;
                }
                SafetyVerdict::RequireConfirmation {
                    reason,
                    require_biometric,
                } => {
                    if !is_preview_mode {
                        let _ = self.backend.emergency_release_all_fenced(true, fence).await;
                    }
                    outcomes.push(StepOutcome::PausedForConfirmation {
                        command: cmd,
                        reason,
                        require_biometric,
                    });
                    break;
                }
                SafetyVerdict::Allow => {}
            }

            let speed = match &cmd {
                DslCommand::Move {
                    speed: Some(explicit),
                    ..
                } => *explicit,
                _ => self.profile.cursor_speed,
            };

            // Final lease + generation + cancel_epoch + physical interrupt check immediately prior to OS command dispatch!
            if let Some(f) = fence
                && let Err(e) = f.check_active()
            {
                if !is_preview_mode && e != PlatformError::PhysicalPreemption {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                return Err(e);
            }
            if self.backend.current_cancel_epoch() != baseline_cancel_epoch {
                let was_pause = self.backend.last_cancel_was_pause();
                if !is_preview_mode && !was_pause {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                return Err(if was_pause {
                    PlatformError::PhysicalPreemption
                } else {
                    PlatformError::EmergencyStop
                });
            }
            if self.current_generation() != expected_gen {
                if !is_preview_mode {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                }
                outcomes.push(StepOutcome::Halted {
                    reason: "Interrupted by spoken barge-in".into(),
                });
                break;
            }
            match self
                .backend
                .poll_physical_interrupt(self.profile.takeover.sensitivity)
            {
                PhysicalInterruptEvent::DoubleEscapeKill => {
                    let _ = self
                        .backend
                        .emergency_release_all_fenced(false, fence)
                        .await;
                    return Err(PlatformError::EmergencyStop);
                }
                PhysicalInterruptEvent::MouseTakeover
                | PhysicalInterruptEvent::KeyboardTakeover
                    if mode == OperatingMode::Drive =>
                {
                    let _ = self.backend.emergency_release_all_fenced(true, fence).await;
                    return Err(PlatformError::PhysicalPreemption);
                }
                _ => {}
            }

            // `P0-E` + `P0-C`: NEVER infer post-click keyboard focus from the pre-click target
            // element (`resolved_el`), because clicking a button can open a modal dialog whose
            // default focused control is `Delete` or move focus to another composer! Invalidate
            // `last_focused_el` immediately on any click or focus-shifting command and re-query
            // `snapshot_focused_element` after mutation.
            let (invalidates_keyboard_focus, changes_destination) = match &cmd {
                DslCommand::Click { .. }
                | DslCommand::DoubleClick { .. }
                | DslCommand::RightClick { .. }
                | DslCommand::Drag { .. }
                | DslCommand::OpenApp { .. }
                | DslCommand::Stop
                | DslCommand::Hangup => (true, true),
                DslCommand::Press { key } | DslCommand::Hotkey { chord: key } => {
                    // Refresh after caret movement, but retain the clicked field.
                    // Only explicit focus navigation may choose a new destination.
                    // Keep Control distinct from Command (e.g. Ctrl+L vs Cmd+L).
                    let chord = crate::safety::canonicalize_chord_for_signature(key);
                    let refresh = chord.starts_with("cmd+")
                        || chord.starts_with("ctrl+")
                        || matches!(
                            chord.rsplit('+').next(),
                            Some(
                                "tab"
                                    | "escape"
                                    | "up"
                                    | "down"
                                    | "left"
                                    | "right"
                                    | "home"
                                    | "end"
                                    | "pageup"
                                    | "pagedown"
                            )
                        );
                    let navigate = mode == OperatingMode::Background
                        && matches!(
                            chord.as_str(),
                            "tab" | "shift+tab" | "cmd+l" | "cmd+f" | "cmd+t"
                        )
                        // The parser already disallows a hotkey during a hold.
                        && (matches!(cmd, DslCommand::Hotkey { .. })
                            || !self.backend.has_held_inputs());
                    (refresh, navigate)
                }
                _ => (false, false),
            };
            // Selection, clipboard and individual keys can modify the wrong field
            // before a later text command gets a chance to check its destination.
            let unicode = matches!(cmd, DslCommand::Text { .. } | DslCommand::Type { .. });
            let bound_key = is_keyboard_cmd
                && !changes_destination
                && !matches!(input_target, BackgroundInputTarget::CurrentFocus);
            let expected_key_focus = if mode == OperatingMode::Background && (unicode || bound_key)
            {
                match input_target.expected_text_focus(
                    owner,
                    is_batch,
                    context_focused_el,
                    unicode && self.backend.verifies_background_text_target(),
                ) {
                    Ok(expected) => expected,
                    Err(error) => {
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(false, fence)
                            .await;
                        return Err(error);
                    }
                }
            } else if is_untargeted_key_press && effective_step_preconfirmed {
                context_focused_el.cloned()
            } else {
                None
            };
            if invalidates_keyboard_focus {
                last_focused_el = None;
                bound_authorized_focus = None;
            }
            let exec_cmd = materialize_element_coords(&cmd, resolved_el);
            // `SPEC.md:20`: Enforce `max_step_delta` AFTER late `@eN` / `@"Label"` target resolution
            // as well as numeric coordinates so `move 100,100` -> `move @e2` (`900,900`) cannot
            // bypass the 950-unit step move delta cap!
            if let DslCommand::Move {
                target: TargetSpec::NormPoint { x, y },
                ..
            } = &exec_cmd
                && let Some((lx, ly)) = tracked_move_cursor
            {
                let dist = (((*x - lx) as f64).powi(2) + ((*y - ly) as f64).powi(2)).sqrt();
                if dist > max_step_delta {
                    if !is_preview_mode {
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(false, fence)
                            .await;
                    }
                    outcomes.push(StepOutcome::Halted {
                        reason: slipstream_compat::DslError::MoveTooLarge.to_string(),
                    });
                    break;
                }
            }
            let mut pending_shared_cursor_update: Option<Option<(i32, i32)>> = None;
            match &exec_cmd {
                DslCommand::Move {
                    target: TargetSpec::NormPoint { x, y },
                    ..
                }
                | DslCommand::Click {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::RightClick {
                    target: Some(TargetSpec::NormPoint { x, y }),
                }
                | DslCommand::DoubleClick {
                    target: Some(TargetSpec::NormPoint { x, y }),
                } => {
                    tracked_move_cursor = Some((*x, *y));
                    virtual_cursor_norm = Some((*x, *y));
                    pending_shared_cursor_update = Some(virtual_cursor_norm);
                }
                DslCommand::Drag { to, .. } => {
                    tracked_move_cursor = Some(*to);
                    virtual_cursor_norm = Some(*to);
                    pending_shared_cursor_update = Some(virtual_cursor_norm);
                }
                DslCommand::OpenApp { .. } | DslCommand::Stop | DslCommand::Hangup => {
                    tracked_move_cursor = None;
                    virtual_cursor_norm = None;
                    pending_shared_cursor_update = Some(None);
                }
                _ => {}
            }
            let t_inj = Instant::now();
            let exec_res = self
                .backend
                .execute_command_fenced_with_targets(
                    &exec_cmd,
                    mode,
                    speed,
                    bound,
                    Some(wing_rect),
                    baseline_cancel_epoch,
                    fence,
                    expected_key_focus.as_ref(),
                    expected_click,
                )
                .await;
            let input_elapsed = t_inj.elapsed();
            let receipt = match exec_res {
                Ok(r) => r,
                Err(e) => {
                    if !is_preview_mode
                        && matches!(
                            e,
                            PlatformError::PartialClick | PlatformError::TextDeliveryUnconfirmed
                        )
                    {
                        // Count dispatched input even when the second click or
                        // confirmation of an edit never arrived.
                        self.loop_breaker.lock().record(sig, current_hash);
                    }
                    // `P1 · Preview pointer-state isolation`: In `DryRun`/`Guide`, only invoke
                    // emergency release when a FRESH `DoubleEscapeKill` (`EmergencyStop` while
                    // `current_cancel_epoch() == baseline_cancel_epoch`) occurred during this call —
                    // NEVER when a stale preview lost `cancel_epoch` after a later `Drive` turn!
                    let fresh_preview_esc_kill = is_preview_mode
                        && matches!(e, PlatformError::EmergencyStop)
                        && self.backend.current_cancel_epoch() == baseline_cancel_epoch;
                    if !is_preview_mode || fresh_preview_esc_kill {
                        let is_pause = matches!(e, PlatformError::PhysicalPreemption);
                        let _ = self
                            .backend
                            .emergency_release_all_fenced(is_pause, fence)
                            .await;
                    }
                    // A field can change after the generic observation, while
                    // the backend is verifying the actual recipient. Replanning
                    // that edit without its clicked destination would be unsafe.
                    if mode == OperatingMode::Background
                        && bound_key
                        && matches!(e, PlatformError::TargetObstructedOrChanged)
                    {
                        return Err(PlatformError::TextFocusUnavailable);
                    }
                    return Err(e);
                }
            };
            if mode == OperatingMode::Background && changes_destination {
                // Use the actual resolved click, including a materialized cursor
                // position, after dispatch. A missing or ambiguous point must
                // never silently authorize the previously focused field.
                *input_target = match &cmd {
                    _ if !receipt.applied || receipt.dry_run || (is_batch && owner.is_none()) => {
                        BackgroundInputTarget::Unverified
                    }
                    DslCommand::Click { .. }
                    | DslCommand::DoubleClick { .. }
                    | DslCommand::RightClick { .. } => {
                        BackgroundInputTarget::after_click(owner, expected_click, &matched_els)
                    }
                    _ => BackgroundInputTarget::CurrentFocus,
                };
            }
            // `P1 · Preview pointer-state isolation` + `P1 · No-op recovery`:
            // Persist shared cursor position and loop-breaker signatures ONLY after a live,
            // non-preview command actually applies (`receipt.applied`), so `DryRun` / `Guide`
            // previews never leak simulated cursor positions or no-op signatures into `Drive`!
            if !is_preview_mode && receipt.applied {
                if let Some(next_shared_cursor) = pending_shared_cursor_update {
                    self.backend.set_last_cursor_norm(next_shared_cursor);
                }
                self.loop_breaker
                    .lock()
                    .record_observed(sig, current_hash, square);
            }
            // Parsing, hesitation and safety decisions are not actions. Only
            // record a dispatch if the backend accepted a real input command.
            // Keep the two stages disjoint, even in a multi-action burst.
            if first_dispatch_ms.is_none()
                && !is_preview_mode
                && receipt.applied
                && !receipt.dry_run
                && (exec_cmd.is_mutating()
                    || (mode == OperatingMode::Drive
                        && receipt.physical_cursor_moved
                        && matches!(exec_cmd, DslCommand::Move { .. })))
            {
                let start_ms = t_inj.duration_since(t0).as_secs_f64() * 1000.0;
                first_dispatch_ms = Some((start_ms - capture_ms).max(0.0));
                first_injection_ms = Some(input_elapsed.as_secs_f64() * 1000.0);
            }
            outcomes.push(StepOutcome::Executed(receipt));
            if matches!(&exec_cmd, DslCommand::Stop | DslCommand::Hangup) {
                break;
            }

            // Refresh perception ring / live AX observation hash after mutating steps (never
            // fabricating synthetic hash progress, so identical actions on an unchanged screen
            // trip `NoOpLoopBreaker` per `SPEC.md:33`!).
            if capture_frames
                && cmd.is_mutating()
                && let Ok(next_frame) = self.backend.capture_frame(bound).await
            {
                current_hash = self.frame_ring.push(next_frame);
            }
            // `P0-E`: Refresh `ax_snapshot` AND `last_focused_el` after every mutating command AND
            // after any time-advancing wait (`Sleep` / `Wait`) so delayed modal dialogs that open
            // during `sleep 300` are observed before a subsequent `press enter`!
            // A move can also open a panel underneath the next click.
            let requires_post_step_refresh = cmd.is_mutating()
                || matches!(&cmd, DslCommand::Sleep { .. } | DslCommand::Wait { .. })
                || (matches!(&cmd, DslCommand::Move { .. })
                    && self.backend.requires_ax_for_unclassified_coords());
            if requires_post_step_refresh && idx + 1 < total_lines {
                match self.backend.snapshot_accessibility(bound).await {
                    Ok(next_ax) => {
                        ax_snapshot = next_ax;
                    }
                    Err(_) => {
                        ax_snapshot.clear();
                    }
                }
                if uses_keyboard {
                    last_focused_el = self.backend.snapshot_focused_element(bound).await;
                }
                if !capture_frames {
                    current_hash = compute_ax_state_hash(&ax_snapshot, bound);
                }
            }
        }

        let telemetry = TelemetryStages {
            capture_to_ready_ms: Some(capture_ms),
            first_action_dispatch_ms: first_dispatch_ms,
            injected_to_completed_ms: first_injection_ms,
            ..Default::default()
        };

        Ok(BurstReport {
            generation: expected_gen,
            outcomes,
            telemetry,
        })
    }
}

fn materialize_element_coords(cmd: &DslCommand, resolved_el: Option<&AxElement>) -> DslCommand {
    let Some(el) = resolved_el else {
        return cmd.clone();
    };
    let pt = Some(TargetSpec::NormPoint {
        x: el.norm_center.0,
        y: el.norm_center.1,
    });
    match cmd {
        DslCommand::Click {
            target: Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }),
        } => DslCommand::Click { target: pt },
        DslCommand::RightClick {
            target: Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }),
        } => DslCommand::RightClick { target: pt },
        DslCommand::DoubleClick {
            target: Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }),
        } => DslCommand::DoubleClick { target: pt },
        DslCommand::Move {
            target: TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. },
            speed,
        } => DslCommand::Move {
            target: TargetSpec::NormPoint {
                x: el.norm_center.0,
                y: el.norm_center.1,
            },
            speed: *speed,
        },
        _ => cmd.clone(),
    }
}

fn is_keyboard_command(cmd: &DslCommand) -> bool {
    matches!(
        cmd,
        DslCommand::Press { .. }
            | DslCommand::Hotkey { .. }
            | DslCommand::Text { .. }
            | DslCommand::Type { .. }
            | DslCommand::PasteTsv { .. }
    )
}

fn compute_ax_state_hash(ax: &[AxElement], bound: Option<&BoundProcessIdentity>) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    if let Some(b) = bound {
        hasher.update(b.pid.to_le_bytes());
        hasher.update(b.start_time_ticks.to_le_bytes());
        hasher.update(b.app_name.as_bytes());
    }
    for el in ax {
        hasher.update(el.id.as_bytes());
        hasher.update(el.role.as_bytes());
        hasher.update(el.label.as_bytes());
        hasher.update([u8::from(el.is_enabled)]);
        hasher.update(el.norm_center.0.to_le_bytes());
        hasher.update(el.norm_center.1.to_le_bytes());
    }
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::FakePlatformBackend;

    #[tokio::test]
    async fn response_clock_ignores_preview_wait_and_rejected_input() {
        let fake = Arc::new(FakePlatformBackend::new());
        let orch = Orchestrator::new(fake, SkydiveCompatProfile::default());
        let guide = orch
            .execute_fast_dsl_burst_scoped(
                orch.current_generation(),
                "click @e2\n",
                OperatingMode::Guide,
                None,
                &[],
                &[],
                false,
            )
            .await;
        assert!(matches!(guide, Err(PlatformError::GuideModeRefused)));
        for (mode, script, sent) in [
            (OperatingMode::DryRun, "click @e2\n", false),
            (OperatingMode::Drive, "sleep 1\n", false),
            (OperatingMode::Drive, "click @unknown\n", false),
            (OperatingMode::Drive, "click @e2\n", true),
        ] {
            let report = orch
                .execute_fast_dsl_burst_scoped(
                    orch.current_generation(),
                    script,
                    mode,
                    None,
                    &[],
                    &[],
                    false,
                )
                .await
                .unwrap();
            assert_eq!(
                report.telemetry.first_action_dispatch_ms.is_some(),
                sent,
                "{mode:?} {script}"
            );
            assert_eq!(
                report.telemetry.injected_to_completed_ms.is_some(),
                sent,
                "{mode:?} {script}"
            );
        }
    }

    #[tokio::test]
    async fn response_live_click_checks_the_requested_point_and_window() {
        for command in ["click", "right_click", "double_click"] {
            for (x, duplicate, window, accepted) in [
                (465, false, 101, true),  // Valid off-centre point
                (430, false, 101, false), // At the left edge after rounding
                (450, true, 101, false),  // Even an identically named overlay
                (450, false, 0, false),
            ] {
                let fake = Arc::new(FakePlatformBackend::new());
                {
                    let mut state = fake.state.lock();
                    state.check_live_points = true;
                    state.ax_elements[1].window_id = window;
                    if duplicate {
                        let mut copy = state.ax_elements[1].clone();
                        copy.id = "extra".to_owned();
                        state.ax_elements.push(copy);
                    }
                }
                let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
                let report = orch
                    .execute_fast_dsl_burst_scoped(
                        orch.current_generation(),
                        &format!("{command} {x},400\n"),
                        OperatingMode::Drive,
                        None,
                        &[],
                        &[],
                        false,
                    )
                    .await
                    .unwrap();
                let log = &fake.state.lock().executed_log;
                assert_eq!(
                    log.iter().any(|(_, c)| c.is_mutating()),
                    accepted,
                    "{command} {x} {duplicate} {window}: {:?}",
                    report.outcomes
                );
                if accepted {
                    let target = match &log[0].1 {
                        DslCommand::Click { target }
                        | DslCommand::RightClick { target }
                        | DslCommand::DoubleClick { target } => target.as_ref(),
                        _ => None,
                    };
                    assert_eq!(target, Some(&TargetSpec::NormPoint { x, y: 400 }));
                }
            }
        }
    }

    #[tokio::test]
    async fn response_unsupported_pointer_controls_block_only_overlapping_clicks() {
        for (command, x, sent) in [
            ("click @e2", 864, false),
            ("click 465,400", 892, false),
            ("click @e2", 760, true),
            ("click 465,400", 760, true),
        ] {
            let fake = Arc::new(FakePlatformBackend::new());
            {
                let mut state = fake.state.lock();
                state.check_live_points = true;
                let mut slider = state.ax_elements[1].clone();
                slider.id = "e5".into();
                slider.native_hash = "slider".into();
                slider.role = "slider".into();
                slider.label.clear();
                slider.is_enabled = false;
                slider.rect_px.x = x - 4;
                slider.rect_px.width = 8;
                slider.norm_center.0 = x * 1000 / 1920;
                state.ax_elements.push(slider);
            }
            let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
            let report = orch
                .execute_fast_dsl_burst_scoped(
                    orch.current_generation(),
                    &format!("{command}\n"),
                    OperatingMode::Background,
                    None,
                    &[],
                    &[],
                    false,
                )
                .await
                .unwrap();
            assert_eq!(fake.state.lock().executed_log.len(), usize::from(sent));
            assert_eq!(report.telemetry.first_action_dispatch_ms.is_some(), sent);
        }
    }

    #[tokio::test]
    async fn response_targetless_click_cannot_follow_a_replaced_or_missing_control() {
        for command in ["click", "right_click", "double_click"] {
            for removed in [true, false] {
                let fake = Arc::new(FakePlatformBackend::new());
                let before = fake.state.lock().ax_elements.clone();
                {
                    let mut state = fake.state.lock();
                    state.check_live_points = true;
                    if removed {
                        state.ax_elements.remove(1);
                    } else {
                        state.ax_elements[1].window_id = 102;
                    }
                }
                let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
                let report = orch
                    .execute_fast_dsl_burst_scoped(
                        orch.current_generation(),
                        &format!("move @e2\n{command}\n"),
                        OperatingMode::Drive,
                        None,
                        &[],
                        &before,
                        false,
                    )
                    .await
                    .unwrap();
                assert!(matches!(
                    report.outcomes.last(),
                    Some(StepOutcome::Halted { .. })
                ));
                assert!(matches!(
                    fake.state.lock().executed_log.as_slice(),
                    [(_, DslCommand::Move { .. })]
                ));
            }
        }
    }

    #[tokio::test]
    async fn response_refreshed_gestures_preserve_each_live_endpoint() {
        use OperatingMode::{Background, Drive};

        let drag = "drag 450,400 700,600\n";
        let pointer = "move 700,600\n";
        for (mode, command, change, sent) in [
            (Drive, drag, "lost source", false),
            (Background, drag, "lost destination", false),
            (Background, drag, "new source", false),
            (Drive, drag, "new destination", false),
            (Drive, pointer, "lost destination", false),
            (Drive, pointer, "new destination", false),
            (Drive, pointer, "new source", true),
            (Background, pointer, "new destination", true),
            (Background, drag, "same", true),
            (Drive, drag, "canvas", true),
        ] {
            let fake = Arc::new(FakePlatformBackend::new());
            fake.state.lock().check_live_points = true;
            let mut before = fake.state.lock().ax_elements.clone();
            before[3].label = "Preview".into();
            before[3].native_hash = "preview".into();
            if change == "canvas" {
                before.clear();
            }
            let mut live = before.clone();
            match change {
                "lost source" => drop(live.remove(1)),
                "lost destination" => drop(live.remove(3)),
                "new source" => live[1].native_hash = "replacement".into(),
                "new destination" => live[3].window_id = 102,
                _ => {}
            }
            let scores = (change == "canvas").then(SystemOneSafetyScore::default);
            let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
            let report = orch
                .execute_observed_dsl_burst_fenced(
                    orch.current_generation(),
                    0,
                    command,
                    mode,
                    None,
                    scores.as_slice(),
                    BurstObservation {
                        observed: &before,
                        refreshed: Some(&live),
                        input_target: None,
                        visual_hash: None,
                    },
                    false,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(
                fake.state.lock().executed_log.len(),
                usize::from(sent),
                "{mode:?} {command:?} {change}: {:?}",
                report.outcomes
            );
            if !sent {
                assert!(matches!(
                    report.outcomes.as_slice(),
                    [StepOutcome::Halted { reason }]
                        if *reason == PlatformError::TargetObstructedOrChanged.to_string()
                ));
            }
        }
    }

    #[tokio::test]
    async fn response_first_numeric_click_uses_the_observation_before_activation() {
        for mode in [OperatingMode::Drive, OperatingMode::Background] {
            for command in ["click", "right_click", "double_click"] {
                for change in ["same", "other", "new", "empty", "danger", "unrelated"] {
                    let fake = Arc::new(FakePlatformBackend::new());
                    fake.state.lock().check_live_points = true;
                    let mut before = fake.state.lock().ax_elements.clone();
                    let mut live = before.clone();
                    match change {
                        "other" => live[1].label = "Close".into(),
                        "new" => before.clear(),
                        "empty" => live.clear(),
                        "danger" => {
                            live[1].label = "Delete Account".into();
                            live[1].native_hash = "button#risk=destructive".into();
                        }
                        "unrelated" => live[0].label = "Search".into(),
                        _ => {}
                    }
                    let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
                    let report = orch
                        .execute_observed_dsl_burst_fenced(
                            orch.current_generation(),
                            0,
                            &format!("{command} 465,400\n"),
                            mode,
                            None,
                            &[],
                            BurstObservation {
                                observed: &before,
                                refreshed: Some(&live),
                                input_target: None,
                                visual_hash: None,
                            },
                            false,
                            None,
                        )
                        .await
                        .unwrap();
                    let sent = matches!(change, "same" | "unrelated");
                    assert_eq!(
                        fake.state.lock().executed_log.len(),
                        usize::from(sent),
                        "{mode:?} {command} {change}: {:?}",
                        report.outcomes
                    );
                    if change == "danger" {
                        assert!(
                            matches!(report.outcomes.first(),
                                Some(StepOutcome::PausedForConfirmation { reason, .. })
                                if reason.contains("Delete Account") || reason.contains("Destructive")
                            ),
                            "{command}: {:?}",
                            report.outcomes
                        );
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn response_explicit_point_cannot_follow_a_benign_replacement() {
        let fake = Arc::new(FakePlatformBackend::new());
        let before = fake.state.lock().ax_elements.clone();
        {
            let mut state = fake.state.lock();
            state.check_live_points = true;
            state.ax_elements[1].window_id = 102;
        }
        let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
        let report = orch
            .execute_fast_dsl_burst_scoped(
                orch.current_generation(),
                "sleep 1\nclick 465,400\n",
                OperatingMode::Drive,
                None,
                &[],
                &before,
                false,
            )
            .await
            .unwrap();
        assert!(matches!(
            report.outcomes.last(),
            Some(StepOutcome::Halted { reason }) if *reason == PlatformError::TargetObstructedOrChanged.to_string()
        ));
        assert!(
            !fake
                .state
                .lock()
                .executed_log
                .iter()
                .any(|(_, c)| c.is_mutating())
        );
    }

    #[tokio::test]
    async fn background_entry_requires_the_clicked_field_across_wait_and_release() {
        for (changed, edit, verb, allowed) in [
            (true, "", "text", false),
            (true, "", "type", false),
            (false, "", "text", true),
            (true, "hotkey primary+a\n", "text", false),
            (true, "hotkey cmd+left\n", "text", false),
            (true, "hotkey shift+cmd+left\n", "type", false),
            (true, "hotkey cmd+x\n", "text", false),
            (true, "hotkey cmd+v\n", "text", false),
            (true, "hotkey cmd+shift+v\n", "text", false),
            (true, "hotkey ctrl+l\n", "text", false),
            (true, "press backspace\n", "text", false),
            (true, "press forwarddelete\n", "text", false),
            (true, "press x\n", "text", false),
            (true, "paste_tsv \"Draft\"\n", "text", false),
            (true, "press left\n", "type", false),
            (true, "press tab\n", "text", true),
            (true, "hotkey primary+l\n", "text", true),
        ] {
            let fake = Arc::new(FakePlatformBackend::new());
            let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
            let mut field = fake.state.lock().ax_elements[0].clone();
            if changed {
                // Identical visible labels in two distinct writable fields.
                field.id = "e20".into();
                field.native_hash = "other_search".into();
                field.rect_px.y += 130;
                fake.state.lock().ax_elements.push(field.clone());
            }
            fake.state.lock().focused_input = Some(field);
            let script = format!("click @e1\nsleep 1\n{edit}release all\n{verb} \"Draft\"\n");
            let status = orch
                .execute_fast_dsl_burst_scoped(
                    orch.current_generation(),
                    &script,
                    OperatingMode::Background,
                    None,
                    &[],
                    &[],
                    false,
                )
                .await;
            let state = fake.state.lock();
            assert!(
                state
                    .executed_log
                    .iter()
                    .any(|(_, c)| matches!(c, DslCommand::Click { .. }))
            );
            let typed = state
                .executed_log
                .iter()
                .any(|(_, c)| matches!(c, DslCommand::Text { .. } | DslCommand::Type { .. }));
            assert_eq!(
                typed, allowed,
                "expected a matching field, changed={changed}, edit={edit}, verb={verb}"
            );
            if !allowed {
                assert!(matches!(status, Err(PlatformError::TextFocusUnavailable)));
                assert!(
                    !state
                        .executed_log
                        .iter()
                        .any(|(_, c)| is_keyboard_command(c)),
                    "an editing command reached a different field: {edit}"
                );
            } else {
                status.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn background_entry_preserves_the_field_across_caret_movement_and_late_drift() {
        let fake = Arc::new(FakePlatformBackend::new());
        let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
        let bound = BoundProcessIdentity {
            pid: 4242,
            start_time_ticks: 99_001,
            app_name: "Safari".into(),
            bundle_or_exe: "com.apple.Safari".into(),
        };
        let field = fake.state.lock().ax_elements[0].clone();
        fake.state.lock().focused_input = Some(field.clone());
        let mut target = BackgroundInputTarget::CurrentFocus;
        for (script, allowed) in [
            ("click @e1\n", true),
            ("hotkey cmd+left\n", true),
            ("hotkey shift+cmd+left\n", true),
            ("text \"Draft\"\n", false),
        ] {
            if !allowed {
                let mut other = field.clone();
                other.id = "e20".into();
                other.rect_px.y += 130;
                fake.state.lock().focused_input = Some(other);
            }
            let result = orch
                .execute_observed_dsl_burst_fenced(
                    orch.current_generation(),
                    0,
                    script,
                    OperatingMode::Background,
                    Some(&bound),
                    &[],
                    BurstObservation {
                        observed: &[],
                        refreshed: None,
                        input_target: Some(&mut target),
                        visual_hash: None,
                    },
                    false,
                    None,
                )
                .await;
            if allowed {
                assert!(matches!(
                    result.unwrap().outcomes.as_slice(),
                    [StepOutcome::Executed(_)]
                ));
            } else {
                assert!(matches!(result, Err(PlatformError::TextFocusUnavailable)));
            }
            assert!(
                matches!(&target, BackgroundInputTarget::Clicked { field: pinned, .. }
                if **pinned == field)
            );
        }
        assert_eq!(fake.state.lock().executed_log.len(), 3);
    }

    #[tokio::test]
    async fn background_entry_refuses_blind_paste_only_when_a_target_is_required() {
        for (prefix, allowed) in [("click @e1\n", false), ("", true)] {
            let fake = Arc::new(FakePlatformBackend::new());
            let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
            let result = orch
                .execute_fast_dsl_burst_scoped(
                    orch.current_generation(),
                    &format!("{prefix}hotkey cmd+v\n"),
                    OperatingMode::Background,
                    None,
                    &[],
                    &[],
                    false,
                )
                .await;
            assert_eq!(result.is_ok(), allowed);
            assert_eq!(
                fake.state
                    .lock()
                    .executed_log
                    .iter()
                    .any(|(_, c)| is_keyboard_command(c)),
                allowed
            );
        }
    }

    #[test]
    fn background_entry_only_defers_missing_focus_to_a_verifying_backend() {
        let fake = FakePlatformBackend::new();
        let field = fake.state.lock().ax_elements[0].clone();
        let owner = Some((4242, 99_001));
        let target = BackgroundInputTarget::after_click(owner, Some(&field), &[&field]);
        assert_eq!(
            target.expected_text_focus(owner, true, None, false),
            Err(PlatformError::TextFocusUnavailable)
        );
        assert_eq!(
            target.expected_text_focus(owner, true, None, true),
            Ok(Some(field.clone()))
        );
        let other = AxElement {
            window_id: 102,
            ..field
        };
        assert_eq!(
            target.expected_text_focus(owner, true, Some(&other), true),
            Err(PlatformError::TextFocusUnavailable)
        );
    }

    #[tokio::test]
    async fn background_entry_refuses_identical_overlapping_fields_at_one_point() {
        let fake = Arc::new(FakePlatformBackend::new());
        let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
        {
            let mut state = fake.state.lock();
            let mut duplicate = state.ax_elements[0].clone();
            state.focused_input = Some(duplicate.clone());
            duplicate.id = "e20".into();
            state.ax_elements.push(duplicate);
        }
        let result = orch
            .execute_fast_dsl_burst_scoped(
                orch.current_generation(),
                "click 500,24\nhotkey cmd+v\ntext \"Draft\"\n",
                OperatingMode::Background,
                None,
                &[],
                &[],
                false,
            )
            .await;
        assert!(matches!(result, Err(PlatformError::TextFocusUnavailable)));
        assert!(
            !fake
                .state
                .lock()
                .executed_log
                .iter()
                .any(|(_, command)| is_keyboard_command(command))
        );
    }

    #[tokio::test]
    async fn response_burst_cannot_rebind_an_element_after_a_wait() {
        let fake = Arc::new(FakePlatformBackend::new());
        let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
        let before = fake.state.lock().ax_elements.clone();
        fake.state.lock().ax_elements[1].label = "Another control".into();
        let report = orch
            .execute_fast_dsl_burst_scoped(
                orch.current_generation(),
                "sleep 1\nclick @e2\n",
                OperatingMode::Drive,
                None,
                &[],
                &before,
                false,
            )
            .await
            .unwrap();
        assert!(matches!(
            report.outcomes.last(),
            Some(StepOutcome::Halted { reason }) if reason.contains("control changed")
        ));
        assert!(report.telemetry.first_action_dispatch_ms.is_none());
        assert!(
            !fake
                .state
                .lock()
                .executed_log
                .iter()
                .any(|(_, c)| c.is_mutating())
        );
    }

    #[tokio::test]
    async fn background_mode_never_moves_physical_cursor_and_drive_mode_dodges_command_wing() {
        let fake = Arc::new(FakePlatformBackend::new());
        let orch = Orchestrator::new(fake.clone(), SkydiveCompatProfile::default());
        let bound = BoundProcessIdentity {
            pid: 4242,
            start_time_ticks: 99_001,
            app_name: "Safari".into(),
            bundle_or_exe: "com.apple.Safari".into(),
        };

        let before_cursor = fake.state.lock().physical_cursor;
        let bg_report = orch
            .execute_streaming_dsl_burst(
                orch.current_generation(),
                "click @e2\ntext \"Slipstream\"\n",
                OperatingMode::Background,
                Some(&bound),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(bg_report.outcomes.len(), 2);
        assert_eq!(fake.state.lock().physical_cursor, before_cursor);

        // Now click right under the top-center Command Wing (500, 24 -> px 960, 25) in Drive Mode
        let drive_report = orch
            .execute_streaming_dsl_burst(
                orch.current_generation(),
                "click 500,24\n",
                OperatingMode::Drive,
                None,
                &[],
            )
            .await
            .unwrap();
        match &drive_report.outcomes[0] {
            StepOutcome::Executed(r) => {
                assert!(r.physical_cursor_moved);
                assert!(
                    r.wing_dodged,
                    "Command Wing must auto-dodge overlapping click"
                );
            }
            other => panic!("expected executed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn gear0_reflex_handles_scroll_and_again_in_sub_millisecond() {
        let fake = Arc::new(FakePlatformBackend::new());
        let orch = Orchestrator::new(fake, SkydiveCompatProfile::default());
        let t0 = Instant::now();
        let c1 = orch.try_gear0_reflex("Scroll down.").unwrap();
        let c2 = orch.try_gear0_reflex("a little more").unwrap();
        assert!(t0.elapsed().as_secs_f64() * 1000.0 < 2.0);
        assert_eq!(c1, DslCommand::Scroll { dy: 600, dx: 0 });
        assert_eq!(c2, DslCommand::Scroll { dy: 300, dx: 0 });
        assert_eq!(
            orch.try_gear0_reflex("Hey Slipstream PLEASE scroll up!"),
            Some(DslCommand::Scroll { dy: -600, dx: 0 })
        );
        assert_eq!(
            orch.try_gear0_reflex("Type Café Q4"),
            Some(DslCommand::Type {
                value: "Café Q4".into()
            })
        );
    }
}
