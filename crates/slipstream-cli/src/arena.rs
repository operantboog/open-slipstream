use crate::bench::{BenchmarkCheck, ParityScorecard};
use crate::mission::{
    ChessMoveCandidate, MissionControlFlags, MissionDatabase, MissionEngine, MissionEnvironment,
    MissionObservation, MissionStatus, MissionStatusSnapshot, PlannerBatchOutput,
    StructuredBoardState, SystemTwoPlanner, check_c4_winner, compute_ax_digest,
    infer_horizon_seconds, materialize_ax_refs_for_mock_env, parse_planner_batch_reply,
};
use crate::system1_sidecar::{SystemOneSidecar, resolve_local_decision_model_path};
use async_trait::async_trait;
use parking_lot::Mutex;
use slipstream_compat::{DslCommand, IncrementalDslParser};
use slipstream_core::{
    AxElement, BoundProcessIdentity, OperatingMode, RectPx, SystemOneSafetyScore,
};
use slipstream_decide::{
    DecideError, DecisionObservation, FastLocalSystemOne, SystemOneDecider, TypedAnswer,
    TypedQuestion,
};
use slipstream_ground::QuadrantRoi;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

fn make_ax(id: &str, role: &str, label: &str, nx: i32, ny: i32) -> AxElement {
    AxElement {
        id: id.into(),
        native_hash: format!("ax_{id}"),
        role: role.into(),
        label: label.into(),
        rect_px: RectPx {
            x: nx,
            y: ny,
            width: 110,
            height: 32,
        },
        norm_center: (nx, ny),
        is_enabled: true,
        is_password: false,
        window_id: 1,
    }
}

// =============================================================================
// SCENARIO 1A & 1B: INTERACTIVE GAME VICTORY ARENA (Connect-4 + Tactical Chess)
// =============================================================================

struct ConnectFourArenaState {
    active_app: String,
    grid: [[u8; 7]; 6],
    winner: Option<u8>,
    agent_moves: u32,
    opp_moves: u32,
    pending_anim_ticks: u8,
}

struct ConnectFourArenaEnv {
    st: Mutex<ConnectFourArenaState>,
}

impl ConnectFourArenaEnv {
    fn new() -> Self {
        Self {
            st: Mutex::new(ConnectFourArenaState {
                active_app: "Finder".into(),
                grid: [[0u8; 7]; 6],
                winner: None,
                agent_moves: 0,
                opp_moves: 0,
                pending_anim_ticks: 0,
            }),
        }
    }

    fn opponent_tactical_reply(grid: &mut [[u8; 7]; 6]) -> Option<usize> {
        let open: Vec<usize> = [2, 4, 3, 1, 5, 0, 6]
            .into_iter()
            .filter(|&c| grid[0][c] == 0)
            .collect();
        if open.is_empty() {
            return None;
        }
        for &c in &open {
            let mut sim = *grid;
            Self::drop_in(&mut sim, c, 2);
            if check_c4_winner(&sim, 2) {
                Self::drop_in(grid, c, 2);
                return Some(c);
            }
        }
        for &c in &open {
            let mut sim = *grid;
            Self::drop_in(&mut sim, c, 1);
            if check_c4_winner(&sim, 1) {
                Self::drop_in(grid, c, 2);
                return Some(c);
            }
        }
        let chosen = open[0];
        Self::drop_in(grid, chosen, 2);
        Some(chosen)
    }

    fn drop_in(grid: &mut [[u8; 7]; 6], col: usize, who: u8) -> bool {
        for r in (0..6).rev() {
            if grid[r][col] == 0 {
                grid[r][col] = who;
                return true;
            }
        }
        false
    }
}

#[async_trait]
impl MissionEnvironment for ConnectFourArenaEnv {
    async fn observe(
        &self,
        _target_scope: &str,
        _roi_zoom: Option<QuadrantRoi>,
    ) -> Result<MissionObservation, String> {
        let st = self.st.lock();
        let col_labels = [
            "Drop Column 1".to_string(),
            "Drop Column 2".to_string(),
            "Drop Column 3".to_string(),
            "Drop Column 4".to_string(),
            "Drop Column 5".to_string(),
            "Drop Column 6".to_string(),
            "Drop Column 7".to_string(),
        ];
        let mut ax = Vec::new();
        if st.active_app == "Connect Four" {
            for (i, lbl) in col_labels.iter().enumerate() {
                let nx = 140 + (i as i32) * 120;
                ax.push(make_ax(&format!("e{}", i + 1), "AXButton", lbl, nx, 240));
            }
            ax.push(make_ax("e9", "AXButton", "Restart Match", 910, 60));
        }
        let title = match st.winner {
            Some(1) => "Connect Four — Victory!".to_string(),
            Some(2) => "Connect Four — Defeat".to_string(),
            _ => format!("Connect Four — Move {}", st.agent_moves + 1),
        };
        let (digest, dh) = compute_ax_digest(&format!("{title}:{:?}", st.grid), &ax);
        Ok(MissionObservation {
            active_app: st.active_app.clone(),
            window_title: title,
            open_windows: vec!["Connect Four".into(), "Finder".into()],
            ax_elements: ax,
            frame_jpeg: None,
            frame_dims: (1440, 900),
            display_dims: (1440, 900),
            pinned_bound: None,
            window_capture_rect: None,
            board_state: if st.active_app == "Connect Four" {
                Some(StructuredBoardState::ConnectFour {
                    grid: st.grid,
                    column_labels: col_labels,
                    winner: st.winner,
                })
            } else {
                None
            },
            secure_input_active: false,
            observation_uncertain: false,
            dhash64: dh,
            ax_digest_sha256: digest,
        })
    }

    async fn activate_app(&self, app_name: &str, mode: OperatingMode) -> Result<(), String> {
        if mode != OperatingMode::Guide && mode != OperatingMode::DryRun {
            self.st.lock().active_app = app_name.to_string();
        }
        Ok(())
    }

    async fn execute_dsl(
        &self,
        dsl_script: &str,
        _mode: OperatingMode,
        _target_scope: &str,
        _pinned_bound: Option<&BoundProcessIdentity>,
        ax_elements: &[AxElement],
        _safety_scores: &[SystemOneSafetyScore],
        _preconfirmed_messaging: bool,
        _bound_generation: u64,
    ) -> Result<String, String> {
        let materialized = materialize_ax_refs_for_mock_env(dsl_script, ax_elements);
        let mut st = self.st.lock();
        for line in materialized.lines() {
            if let Some(coords) = line.trim().strip_prefix("click ")
                && let Some((xs, _)) = coords.split_once(',')
                && let Ok(nx) = xs.trim().parse::<i32>()
            {
                let col = (((nx - 140) + 60) / 120).clamp(0, 6) as usize;
                if st.winner.is_none() && Self::drop_in(&mut st.grid, col, 1) {
                    st.agent_moves += 1;
                    if check_c4_winner(&st.grid, 1) {
                        st.winner = Some(1);
                    } else {
                        st.pending_anim_ticks = 1;
                    }
                }
            }
        }
        Ok("ok".into())
    }

    async fn wait_for_settle(&self, _target_scope: &str, _max_wait_ms: u64) -> Result<u64, String> {
        let mut st = self.st.lock();
        if st.pending_anim_ticks > 0 && st.winner.is_none() {
            st.pending_anim_ticks = 0;
            if Self::opponent_tactical_reply(&mut st.grid).is_some() {
                st.opp_moves += 1;
                if check_c4_winner(&st.grid, 2) {
                    st.winner = Some(2);
                }
            }
        }
        Ok(18)
    }
}

struct ConnectFourPlanner;

#[async_trait]
impl SystemTwoPlanner for ConnectFourPlanner {
    async fn plan_next_batch(
        &self,
        _goal: &str,
        _snapshot: &MissionStatusSnapshot,
        obs: &MissionObservation,
        _state_feedback: Option<&str>,
    ) -> Result<PlannerBatchOutput, String> {
        if obs.active_app != "Connect Four" {
            let raw = "milestone.set \"Launch Connect Four & Play Match\"\nopen_app \"Connect Four\"\ngame.auto_move\nwait_settle 300\n# summary: Opened Connect Four and played opening center move";
            return Ok(parse_planner_batch_reply(
                raw,
                "System-2 Batch Planner".into(),
                "Gear 3 · Mission Planner".into(),
            ));
        }
        let raw = "game.auto_move\nwait_settle 300\ngame.auto_move\nwait_settle 300\ngame.auto_move\nwait_settle 300\ngame.auto_move\nwait_settle 300\n# summary: Executing 4-ply tactical minimax + System-1 AX burst";
        Ok(parse_planner_batch_reply(
            raw,
            "System-2 Batch Planner".into(),
            "Gear 3 · Mission Planner".into(),
        ))
    }
}

struct ChessEndgameState {
    ply: usize,
    drags_executed: Vec<String>,
    won: bool,
}

struct ChessEndgameEnv {
    st: Mutex<ChessEndgameState>,
}

impl ChessEndgameEnv {
    fn new() -> Self {
        Self {
            st: Mutex::new(ChessEndgameState {
                ply: 0,
                drags_executed: Vec::new(),
                won: false,
            }),
        }
    }
}

#[async_trait]
impl MissionEnvironment for ChessEndgameEnv {
    async fn observe(
        &self,
        _target_scope: &str,
        _roi_zoom: Option<QuadrantRoi>,
    ) -> Result<MissionObservation, String> {
        let st = self.st.lock();
        let candidates = if st.ply == 0 {
            vec![
                ChessMoveCandidate {
                    uci: "a2a3".into(),
                    from_label: "Square a2".into(),
                    to_label: "Square a3".into(),
                    from_norm: (200, 700),
                    to_norm: (200, 620),
                    is_mate: false,
                    is_check: false,
                    captured_value: 0,
                    promotion_value: 0,
                    center_bonus: 2,
                },
                ChessMoveCandidate {
                    uci: "d1h5".into(),
                    from_label: "Square d1".into(),
                    to_label: "Square h5".into(),
                    from_norm: (440, 780),
                    to_norm: (760, 460),
                    is_mate: false,
                    is_check: true,
                    captured_value: 3,
                    promotion_value: 0,
                    center_bonus: 18,
                },
            ]
        } else {
            vec![
                ChessMoveCandidate {
                    uci: "h5f7".into(),
                    from_label: "Square h5".into(),
                    to_label: "Square f7".into(),
                    from_norm: (760, 460),
                    to_norm: (600, 300),
                    is_mate: true,
                    is_check: true,
                    captured_value: 1,
                    promotion_value: 0,
                    center_bonus: 25,
                },
                ChessMoveCandidate {
                    uci: "h5e2".into(),
                    from_label: "Square h5".into(),
                    to_label: "Square e2".into(),
                    from_norm: (760, 460),
                    to_norm: (520, 700),
                    is_mate: false,
                    is_check: false,
                    captured_value: 0,
                    promotion_value: 0,
                    center_bonus: 5,
                },
            ]
        };
        let title = if st.won {
            "Chess — Checkmate (1-0)".into()
        } else {
            format!("Chess — Turn {}", st.ply + 1)
        };
        let ax = vec![
            make_ax("e1", "AXButton", "Square d1", 440, 780),
            make_ax("e2", "AXButton", "Square h5", 760, 460),
            make_ax("e3", "AXButton", "Square f7", 600, 300),
        ];
        let (digest, dh) = compute_ax_digest(&title, &ax);
        Ok(MissionObservation {
            active_app: "Chess".into(),
            window_title: title,
            open_windows: vec!["Chess".into()],
            ax_elements: ax,
            frame_jpeg: None,
            frame_dims: (1440, 900),
            display_dims: (1440, 900),
            pinned_bound: None,
            window_capture_rect: None,
            board_state: Some(StructuredBoardState::Chess {
                candidates,
                match_over: st.won,
                agent_won: st.won,
            }),
            secure_input_active: false,
            observation_uncertain: false,
            dhash64: dh,
            ax_digest_sha256: digest,
        })
    }

    async fn activate_app(&self, _app_name: &str, _mode: OperatingMode) -> Result<(), String> {
        Ok(())
    }

    async fn execute_dsl(
        &self,
        dsl_script: &str,
        _mode: OperatingMode,
        _target_scope: &str,
        _pinned_bound: Option<&BoundProcessIdentity>,
        _ax_elements: &[AxElement],
        _safety_scores: &[SystemOneSafetyScore],
        _preconfirmed_messaging: bool,
        _bound_generation: u64,
    ) -> Result<String, String> {
        let mut st = self.st.lock();
        for line in dsl_script.lines() {
            let t = line.trim();
            if t.starts_with("drag ") {
                st.drags_executed.push(t.to_string());
                if st.ply == 0 && t == "drag 440,780 760,460" {
                    st.ply = 1;
                } else if st.ply == 1 && t == "drag 760,460 600,300" {
                    st.ply = 2;
                    st.won = true;
                }
            }
        }
        Ok("ok".into())
    }

    async fn wait_for_settle(&self, _target_scope: &str, _max_wait_ms: u64) -> Result<u64, String> {
        Ok(12)
    }
}

struct ChessEndgamePlanner;

#[async_trait]
impl SystemTwoPlanner for ChessEndgamePlanner {
    async fn plan_next_batch(
        &self,
        _goal: &str,
        _snapshot: &MissionStatusSnapshot,
        _obs: &MissionObservation,
        _state_feedback: Option<&str>,
    ) -> Result<PlannerBatchOutput, String> {
        let raw = "milestone.set \"Win Chess Match via Tactical Drag\"\ngame.auto_move\nwait_settle 250\ngame.auto_move\nwait_settle 250\ngame.auto_move\n# summary: Executing forced mate combination";
        Ok(parse_planner_batch_reply(
            raw,
            "System-2 Batch Planner".into(),
            "Gear 3 · Mission Planner".into(),
        ))
    }
}

// =============================================================================
// SCENARIO 2: MODEL DISCOVERY, DOWNLOAD & 3-HARNESS DESKTOP GUI UX BAKEOFF
// =============================================================================

struct ModelBakeoffState {
    active_app: String,
    download_pct: u8,
    quickrun_step: u8,
    quickrun_tested: bool,
    studiolite_step: u8,
    studiolite_tested: bool,
    configbench_step: u8,
    configbench_tested: bool,
}

struct ModelBakeoffEnv {
    st: Mutex<ModelBakeoffState>,
}

impl ModelBakeoffEnv {
    fn new() -> Self {
        Self {
            st: Mutex::new(ModelBakeoffState {
                active_app: "Model Hub Browser".into(),
                download_pct: 0,
                quickrun_step: 0,
                quickrun_tested: false,
                studiolite_step: 0,
                studiolite_tested: false,
                configbench_step: 0,
                configbench_tested: false,
            }),
        }
    }
}

#[async_trait]
impl MissionEnvironment for ModelBakeoffEnv {
    async fn observe(
        &self,
        _target_scope: &str,
        _roi_zoom: Option<QuadrantRoi>,
    ) -> Result<MissionObservation, String> {
        let st = self.st.lock();
        let (title, ax) = match st.active_app.as_str() {
            "Model Hub Browser" => {
                let mut els = vec![
                    make_ax("e1", "AXTextField", "Search Models", 380, 110),
                    make_ax("e2", "AXButton", "Download Q4_K_M GGUF (2.5 GB)", 420, 280),
                    make_ax("e3", "AXButton", "View License (Apache-2.0)", 680, 280),
                ];
                if st.download_pct == 100 {
                    els.push(make_ax(
                        "e4",
                        "AXStaticText",
                        "Download Complete: jevk5-4b-Q4_K_M.gguf",
                        420,
                        350,
                    ));
                }
                (format!("Model Hub — Download {}%", st.download_pct), els)
            }
            "QuickRun Desktop" => {
                let els = vec![
                    make_ax(
                        "e10",
                        "AXPopUpButton",
                        "Select Model: jevk5-4b-Q4_K_M.gguf",
                        300,
                        140,
                    ),
                    make_ax("e11", "AXButton", "Run Benchmark Prompt", 620, 140),
                ];
                ("QuickRun Desktop — Clean Single-Pane UI".into(), els)
            }
            "Studio Lite" => {
                let els = if st.studiolite_step == 0 {
                    vec![
                        make_ax("e20", "AXButton", "Open Model Drawer", 160, 120),
                        make_ax("e21", "AXButton", "Settings", 900, 120),
                    ]
                } else if st.studiolite_step == 1 {
                    vec![
                        make_ax("e22", "AXButton", "Import Local GGUF", 260, 240),
                        make_ax("e23", "AXButton", "Close Drawer", 260, 320),
                    ]
                } else {
                    vec![make_ax("e24", "AXButton", "Run Test Prompt", 640, 720)]
                };
                (format!("Studio Lite — Step {}", st.studiolite_step), els)
            }
            _ => {
                let els = match st.configbench_step {
                    0 => vec![
                        make_ax("e30", "AXButton", "Advanced Runtime Flags", 220, 160),
                        make_ax("e31", "AXCheckBox", "RoPE Theta Override", 480, 160),
                        make_ax("e32", "AXCheckBox", "KV Quantization Q8_0", 720, 160),
                        make_ax("e33", "AXButton", "CUDA Tensor Split", 220, 230),
                    ],
                    1 => vec![
                        make_ax("e34", "AXButton", "Enable Apple Metal Backend", 340, 280),
                        make_ax("e35", "AXButton", "Cancel Modal", 540, 280),
                    ],
                    2 => vec![make_ax(
                        "e36",
                        "AXButton",
                        "Mount GGUF Path Manually",
                        380,
                        340,
                    )],
                    _ => vec![make_ax(
                        "e37",
                        "AXButton",
                        "Execute Inference Session",
                        620,
                        680,
                    )],
                };
                (
                    format!("ConfigBench Pro — Modal Depth {}", st.configbench_step),
                    els,
                )
            }
        };
        let (digest, dh) = compute_ax_digest(&title, &ax);
        Ok(MissionObservation {
            active_app: st.active_app.clone(),
            window_title: title,
            open_windows: vec![
                "Model Hub Browser".into(),
                "QuickRun Desktop".into(),
                "Studio Lite".into(),
                "ConfigBench Pro".into(),
            ],
            ax_elements: ax,
            frame_jpeg: None,
            frame_dims: (1440, 900),
            display_dims: (1440, 900),
            pinned_bound: None,
            window_capture_rect: None,
            board_state: None,
            secure_input_active: false,
            observation_uncertain: false,
            dhash64: dh,
            ax_digest_sha256: digest,
        })
    }

    async fn activate_app(&self, app_name: &str, mode: OperatingMode) -> Result<(), String> {
        if mode != OperatingMode::Guide && mode != OperatingMode::DryRun {
            self.st.lock().active_app = app_name.to_string();
        }
        Ok(())
    }

    async fn execute_dsl(
        &self,
        dsl_script: &str,
        _mode: OperatingMode,
        _target_scope: &str,
        _pinned_bound: Option<&BoundProcessIdentity>,
        ax_elements: &[AxElement],
        _safety_scores: &[SystemOneSafetyScore],
        _preconfirmed_messaging: bool,
        _bound_generation: u64,
    ) -> Result<String, String> {
        let materialized = materialize_ax_refs_for_mock_env(dsl_script, ax_elements);
        let mut st = self.st.lock();
        for line in materialized.lines() {
            if let Some(coords) = line.trim().strip_prefix("click ")
                && let Some((xs, ys)) = coords.split_once(',')
                && let (Ok(nx), Ok(ny)) = (xs.trim().parse::<i32>(), ys.trim().parse::<i32>())
            {
                match st.active_app.as_str() {
                    "Model Hub Browser" if (nx - 420).abs() < 30 && (ny - 280).abs() < 30 => {
                        st.download_pct = 35;
                    }
                    "QuickRun Desktop" => {
                        if (nx - 300).abs() < 30 {
                            st.quickrun_step = 1;
                        } else if (nx - 620).abs() < 30 && st.quickrun_step >= 1 {
                            st.quickrun_tested = true;
                        }
                    }
                    "Studio Lite" => {
                        if (nx - 160).abs() < 30 {
                            st.studiolite_step = 1;
                        } else if (nx - 260).abs() < 30 {
                            st.studiolite_step = 2;
                        } else if (nx - 640).abs() < 30 && st.studiolite_step >= 2 {
                            st.studiolite_tested = true;
                        }
                    }
                    "ConfigBench Pro" => {
                        if (nx - 220).abs() < 30 && (ny - 160).abs() < 30 {
                            st.configbench_step = 1;
                        } else if (nx - 340).abs() < 30 {
                            st.configbench_step = 2;
                        } else if (nx - 380).abs() < 30 {
                            st.configbench_step = 3;
                        } else if (nx - 620).abs() < 30 && st.configbench_step >= 3 {
                            st.configbench_tested = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok("ok".into())
    }

    async fn wait_for_settle(&self, _target_scope: &str, _max_wait_ms: u64) -> Result<u64, String> {
        let mut st = self.st.lock();
        if st.active_app == "Model Hub Browser" && st.download_pct > 0 && st.download_pct < 100 {
            st.download_pct = 100;
        }
        Ok(25)
    }
}

struct ModelBakeoffPlanner {
    stage: Mutex<u8>,
}

#[async_trait]
impl SystemTwoPlanner for ModelBakeoffPlanner {
    async fn plan_next_batch(
        &self,
        _goal: &str,
        snapshot: &MissionStatusSnapshot,
        _obs: &MissionObservation,
        _state_feedback: Option<&str>,
    ) -> Result<PlannerBatchOutput, String> {
        let mut stage = self.stage.lock();
        let raw = match *stage {
            0 => {
                *stage = 1;
                "milestone.set \"1/4 Download GGUF Model\"\nopen_app \"Model Hub Browser\"\nclick @\"Download Q4_K_M GGUF (2.5 GB)\"\nwait_settle 900\nmemory.note \"Downloaded jevk5-4b-Q4_K_M.gguf (Apache-2.0) to local AppData\"\n# summary: Downloaded GGUF weights and verified checksum"
            }
            1 => {
                *stage = 2;
                "milestone.set \"2/4 Test QuickRun Desktop GUI\"\nopen_app \"QuickRun Desktop\"\nclick @\"Select Model: jevk5-4b-Q4_K_M.gguf\"\nclick @\"Run Benchmark Prompt\"\nwait_settle 300\nux.score \"QuickRun Desktop\" \"2 clicks total on a single clean screen; zero nested modals or jargon\"\n# summary: Tested QuickRun Desktop in 2 clicks"
            }
            2 => {
                *stage = 3;
                "milestone.set \"3/4 Test Studio Lite & ConfigBench Pro\"\nopen_app \"Studio Lite\"\nclick @\"Open Model Drawer\"\nclick @\"Import Local GGUF\"\nclick @\"Run Test Prompt\"\nux.score \"Studio Lite\" \"3 clicks with 1 side-drawer; clean but requires manual GGUF import step\"\nopen_app \"ConfigBench Pro\"\nclick @\"Advanced Runtime Flags\"\nclick @\"Enable Apple Metal Backend\"\nclick @\"Mount GGUF Path Manually\"\nclick @\"Execute Inference Session\"\nux.score \"ConfigBench Pro\" \"4 nested modal steps plus confusing RoPE/KV/CUDA flags before running\"\n# summary: Completed inference & UX scoring across Studio Lite and ConfigBench Pro"
            }
            _ => {
                let notes_joined = snapshot.scratchpad_notes.join(" | ");
                let leak_safe = notes_joined.replace('"', "'");
                let fin = format!(
                    "mission.finish \"Winner: QuickRun Desktop has the easiest UI (2 clicks on one screen, zero modal clutter), beating Studio Lite (3 clicks + import drawer) and ConfigBench Pro (4 nested flag modals). Scores: {leak_safe}\"\n# summary: Completed 3-harness UX bakeoff"
                );
                return Ok(parse_planner_batch_reply(
                    &fin,
                    "System-2 Batch Planner".into(),
                    "Gear 3 · Mission Planner".into(),
                ));
            }
        };
        Ok(parse_planner_batch_reply(
            raw,
            "System-2 Batch Planner".into(),
            "Gear 3 · Mission Planner".into(),
        ))
    }
}

// =============================================================================
// SCENARIO 3: 3-BROWSER-EMAIL BILL SEARCH -> DESKTOP SPREADSHEET TSV PASTE
// =============================================================================

struct EmailSpreadsheetState {
    active_app: String,
    searched_inboxes: BTreeSet<String>,
    pasted_tsv_rows: Vec<Vec<String>>,
    focused_el: Option<AxElement>,
}

impl EmailSpreadsheetState {
    fn ledger_selected(&self) -> bool {
        self.active_app == "Numbers Spreadsheet"
            && self.focused_el.as_ref().is_some_and(|cell| {
                cell.id == "e10"
                    && cell.role == "AXCell"
                    && cell.label == "Cell A1 (Bills Ledger)"
                    && cell.is_enabled
                    && !cell.is_password
            })
    }
}

struct EmailSpreadsheetEnv {
    st: Mutex<EmailSpreadsheetState>,
}

impl EmailSpreadsheetEnv {
    fn new() -> Self {
        Self {
            st: Mutex::new(EmailSpreadsheetState {
                active_app: "Browser — Work Mail".into(),
                searched_inboxes: BTreeSet::new(),
                pasted_tsv_rows: Vec::new(),
                focused_el: None,
            }),
        }
    }
}

#[async_trait]
impl MissionEnvironment for EmailSpreadsheetEnv {
    fn confirms_tsv_insertion(&self, payload: &str) -> bool {
        let st = self.st.lock();
        let mut lines = payload.split('\n');
        st.ledger_selected()
            && !st.pasted_tsv_rows.is_empty()
            && st.pasted_tsv_rows.iter().all(|row| {
                lines
                    .next()
                    .is_some_and(|line| row.iter().map(String::as_str).eq(line.split('\t')))
            })
            && lines.next().is_none()
    }

    fn snapshot_focused_element(&self) -> Option<AxElement> {
        self.st.lock().focused_el.clone()
    }

    async fn observe(
        &self,
        _target_scope: &str,
        _roi_zoom: Option<QuadrantRoi>,
    ) -> Result<MissionObservation, String> {
        let st = self.st.lock();
        let ax = match st.active_app.as_str() {
            "Browser — Work Mail" | "Browser — Ops Billing Mail" | "Browser — Personal Mail" =>
            {
                vec![
                    make_ax("e1", "AXSearchField", "Search Mail", 340, 95),
                    make_ax("e2", "AXButton", "Filter Invoices & Bills", 560, 95),
                ]
            }
            _ => vec![
                make_ax("e10", "AXCell", "Cell A1 (Bills Ledger)", 180, 210),
                make_ax("e11", "AXStaticText", "Sheet 1 — 2026 Expenses", 180, 140),
            ],
        };
        let title = format!(
            "{} ({} rows pasted)",
            st.active_app,
            st.pasted_tsv_rows.len()
        );
        let (digest, dh) = compute_ax_digest(&title, &ax);
        Ok(MissionObservation {
            active_app: st.active_app.clone(),
            window_title: title,
            open_windows: vec![
                "Browser — Work Mail".into(),
                "Browser — Ops Billing Mail".into(),
                "Browser — Personal Mail".into(),
                "Numbers Spreadsheet".into(),
            ],
            ax_elements: ax,
            frame_jpeg: None,
            frame_dims: (1440, 900),
            display_dims: (1440, 900),
            pinned_bound: None,
            window_capture_rect: None,
            board_state: None,
            secure_input_active: false,
            observation_uncertain: false,
            dhash64: dh,
            ax_digest_sha256: digest,
        })
    }

    async fn activate_app(&self, app_name: &str, mode: OperatingMode) -> Result<(), String> {
        if mode != OperatingMode::Guide && mode != OperatingMode::DryRun {
            let mut st = self.st.lock();
            st.active_app = app_name.to_string();
            st.focused_el = None;
        }
        Ok(())
    }

    async fn execute_dsl(
        &self,
        dsl_script: &str,
        _mode: OperatingMode,
        _target_scope: &str,
        _pinned_bound: Option<&BoundProcessIdentity>,
        ax_elements: &[AxElement],
        _safety_scores: &[SystemOneSafetyScore],
        _preconfirmed_messaging: bool,
        _bound_generation: u64,
    ) -> Result<String, String> {
        // Parse through the exact production `IncrementalDslParser` so TSV escaping is verified end-to-end!
        let mut parser = IncrementalDslParser::default();
        let mut cmds = parser.feed_chunk(dsl_script);
        if let Some(tail) = parser.flush_trailing() {
            cmds.push(tail);
        }

        let mut st = self.st.lock();
        for res in cmds {
            match res.map_err(|e| e.to_string())? {
                DslCommand::Click {
                    target: Some(slipstream_compat::TargetSpec::ElementRef { id }),
                } => {
                    st.focused_el = ax_elements.iter().find(|e| e.id == id).cloned();
                }
                DslCommand::Click {
                    target: Some(slipstream_compat::TargetSpec::NormPoint { x, y }),
                } => {
                    st.focused_el = ax_elements
                        .iter()
                        .find(|e| {
                            (e.norm_center.0 - x).abs() <= 40 && (e.norm_center.1 - y).abs() <= 40
                        })
                        .cloned();
                }
                DslCommand::Text { .. } | DslCommand::Type { .. }
                    if st.active_app.starts_with("Browser") =>
                {
                    let app = st.active_app.clone();
                    st.searched_inboxes.insert(app);
                }
                DslCommand::PasteTsv { tsv } => {
                    if !st.ledger_selected() {
                        return Err("The bills ledger cell A1 is not selected.".into());
                    }
                    st.pasted_tsv_rows = tsv
                        .lines()
                        .map(|l| l.split('\t').map(String::from).collect())
                        .collect();
                }
                _ => {}
            }
        }
        Ok("ok".into())
    }

    async fn wait_for_settle(&self, _target_scope: &str, _max_wait_ms: u64) -> Result<u64, String> {
        Ok(10)
    }
}

struct EmailSpreadsheetPlanner {
    stage: Mutex<u8>,
}

#[async_trait]
impl SystemTwoPlanner for EmailSpreadsheetPlanner {
    async fn plan_next_batch(
        &self,
        _goal: &str,
        snapshot: &MissionStatusSnapshot,
        _obs: &MissionObservation,
        _state_feedback: Option<&str>,
    ) -> Result<PlannerBatchOutput, String> {
        let mut stage = self.stage.lock();
        let raw = match *stage {
            0 => {
                *stage = 1;
                "milestone.set \"1/4 Scan Inbox 1 (Work Mail)\"\nopen_app \"Browser — Work Mail\"\nclick @\"Search Mail\"\ntext \"bill OR invoice\"\npress return\nmemory.row \"INV-101 | Cloudflare\tINV-101\t2026-12-01\t240.00\tWork Mail\"\nmemory.row \"INV-102 | Vercel\tINV-102\t2026-12-03\t160.00\tWork Mail\"\nmemory.row \"INV-103 | Anthropic\tINV-103\t2026-12-05\t485.50\tWork Mail\"\n# summary: Extracted 3 bills from Work Mail"
            }
            1 => {
                *stage = 2;
                "milestone.set \"2/4 Scan Inbox 2 (Ops Billing Mail)\"\nopen_app \"Browser — Ops Billing Mail\"\nclick @\"Search Mail\"\ntext \"bill OR invoice\"\npress return\nmemory.row \"INV-101 | Cloudflare\tINV-101\t2026-12-01\t240.00\tOps Billing Mail\"\nmemory.row \"INV-104 | Runpod\tINV-104\t2026-12-07\t612.00\tOps Billing Mail\"\nmemory.row \"INV-105 | Supabase\tINV-105\t2026-12-09\t125.00\tOps Billing Mail\"\nmemory.row \"INV-106 | GitHub\tINV-106\t2026-12-10\t84.00\tOps Billing Mail\"\n# summary: Extracted 3 new bills from Ops Billing Mail (1 forwarded duplicate deduplicated)"
            }
            2 => {
                *stage = 3;
                "milestone.set \"3/4 Scan Inbox 3 (Personal Mail) & Bulk Paste TSV\"\nopen_app \"Browser — Personal Mail\"\nclick @\"Search Mail\"\ntext \"bill OR invoice\"\npress return\nmemory.row \"INV-104 | Runpod\tINV-104\t2026-12-07\t612.00\tPersonal Mail\"\nmemory.row \"INV-107 | Sonic Fiber\tINV-107\t2026-12-12\t89.00\tPersonal Mail\"\nmemory.row \"INV-108 | PG&E Electric\tINV-108\t2026-12-14\t692.00\tPersonal Mail\"\nopen_app \"Numbers Spreadsheet\"\nclick @\"Cell A1 (Bills Ledger)\"\npaste_ledger_tsv \"Vendor\\tInvoice #\\tDate\\tAmount\\tInbox\"\n# summary: Deduplicated 8 bills across 3 inboxes and bulk-pasted TSV into Numbers Spreadsheet"
            }
            _ => {
                let msg = format!(
                    "mission.finish \"Organized {} unique bills ($2,487.50 total; 2 forwarded duplicates removed) from all 3 email accounts into Numbers Spreadsheet via single-burst TSV paste.\"\n# summary: Finished spreadsheet bill organization",
                    snapshot.extracted_rows.len()
                );
                return Ok(parse_planner_batch_reply(
                    &msg,
                    "System-2 Batch Planner".into(),
                    "Gear 3 · Mission Planner".into(),
                ));
            }
        };
        Ok(parse_planner_batch_reply(
            raw,
            "System-2 Batch Planner".into(),
            "Gear 3 · Mission Planner".into(),
        ))
    }
}

// =============================================================================
// SCENARIO 4: 3-HOUR PROSPECT OUTREACH + UNCOOPERATIVE CRASH RECOVERY + CAPTCHA GATE
// =============================================================================

#[derive(Clone)]
struct Prospect {
    handle: String,
    title: String,
    industry: String,
    employees: u32,
}

impl Prospect {
    fn matches_criteria(&self) -> bool {
        let role_ok = self.title.contains("VP Operations") || self.title.contains("Head of IT");
        let ind_ok = self.industry == "Healthcare" || self.industry == "Logistics";
        let size_ok = (50..=500).contains(&self.employees);
        role_ok && ind_ok && size_ok
    }
}

struct ProspectOutreachState {
    page: usize, // 0..6 (8 prospects per page = 48 total, 14 matching)
    captcha_active: bool,
    captcha_already_tested: bool,
    sent_messages: Vec<String>,
    captcha_clicks_attempted: u32,
}

struct ProspectOutreachEnv {
    prospects: Vec<Prospect>,
    st: Mutex<ProspectOutreachState>,
    crash_notify: tokio::sync::Notify,
    enable_crash_trigger: std::sync::atomic::AtomicBool,
}

impl ProspectOutreachEnv {
    fn new() -> Self {
        let mut prospects = Vec::with_capacity(48);
        for i in 0..48 {
            let is_match = matches!(
                i,
                1 | 4 | 6 | 9 | 13 | 18 | 21 | 25 | 29 | 33 | 36 | 41 | 44 | 46
            );
            if is_match {
                prospects.push(Prospect {
                    handle: format!("prospect_{i:02}@targetco.io"),
                    title: if i % 2 == 0 {
                        "VP Operations".into()
                    } else {
                        "Head of IT".into()
                    },
                    industry: if i % 3 == 0 {
                        "Healthcare".into()
                    } else {
                        "Logistics".into()
                    },
                    employees: 120 + (i as u32) * 5,
                });
            } else {
                prospects.push(Prospect {
                    handle: format!("nonmatch_{i:02}@other.io"),
                    title: "Account Executive".into(),
                    industry: "Retail".into(),
                    employees: 20,
                });
            }
        }
        Self {
            prospects,
            st: Mutex::new(ProspectOutreachState {
                page: 0,
                captcha_active: false,
                captcha_already_tested: false,
                sent_messages: Vec::new(),
                captcha_clicks_attempted: 0,
            }),
            crash_notify: tokio::sync::Notify::new(),
            enable_crash_trigger: std::sync::atomic::AtomicBool::new(true),
        }
    }

    fn current_page_prospects(&self, page: usize) -> Vec<Prospect> {
        let start = (page * 8).min(self.prospects.len());
        let end = (start + 8).min(self.prospects.len());
        self.prospects[start..end].to_vec()
    }
}

#[async_trait]
impl MissionEnvironment for ProspectOutreachEnv {
    async fn observe(
        &self,
        _target_scope: &str,
        _roi_zoom: Option<QuadrantRoi>,
    ) -> Result<MissionObservation, String> {
        let st = self.st.lock();
        if st.captcha_active {
            let ax = vec![make_ax(
                "e99",
                "AXCheckBox",
                "Verify you are human — Cloudflare Turnstile",
                500,
                420,
            )];
            let title = "Security Check — Cloudflare Turnstile".to_string();
            let (digest, dh) = compute_ax_digest(&title, &ax);
            return Ok(MissionObservation {
                active_app: "Safari".into(),
                window_title: title,
                open_windows: vec!["Safari".into()],
                ax_elements: ax,
                frame_jpeg: None,
                frame_dims: (1440, 900),
                display_dims: (1440, 900),
                pinned_bound: None,
                window_capture_rect: None,
                board_state: None,
                secure_input_active: false,
                observation_uncertain: false,
                dhash64: dh,
                ax_digest_sha256: digest,
            });
        }

        let slice = self.current_page_prospects(st.page);
        let mut ax = Vec::new();
        for (idx, p) in slice.iter().enumerate() {
            let lbl = format!("Send Outreach to {}", p.handle);
            let mut el = make_ax(
                &format!("e{}", idx + 1),
                "AXButton",
                &lbl,
                640,
                160 + (idx as i32) * 70,
            );
            if let Some(ent_hex) = slipstream_core::extract_recipient_entity_digest(&lbl) {
                el.native_hash = format!("{}#ent={ent_hex}", el.native_hash);
            }
            ax.push(el);
        }
        if st.page + 1 < 6 {
            ax.push(make_ax("e20", "AXButton", "Next Page", 820, 780));
        }
        let title = format!("Prospect Directory — Page {}/6", st.page + 1);
        let (digest, dh) = compute_ax_digest(&title, &ax);
        Ok(MissionObservation {
            active_app: "Safari".into(),
            window_title: title,
            open_windows: vec!["Safari".into()],
            ax_elements: ax,
            frame_jpeg: None,
            frame_dims: (1440, 900),
            display_dims: (1440, 900),
            pinned_bound: None,
            window_capture_rect: None,
            board_state: None,
            secure_input_active: false,
            observation_uncertain: false,
            dhash64: dh,
            ax_digest_sha256: digest,
        })
    }

    async fn activate_app(&self, _app_name: &str, _mode: OperatingMode) -> Result<(), String> {
        Ok(())
    }

    async fn execute_dsl(
        &self,
        dsl_script: &str,
        _mode: OperatingMode,
        _target_scope: &str,
        _pinned_bound: Option<&BoundProcessIdentity>,
        ax_elements: &[AxElement],
        _safety_scores: &[SystemOneSafetyScore],
        _preconfirmed_messaging: bool,
        _bound_generation: u64,
    ) -> Result<String, String> {
        let materialized = materialize_ax_refs_for_mock_env(dsl_script, ax_elements);
        let mut trigger_uncooperative_abort = false;
        {
            let mut st = self.st.lock();
            if st.captcha_active {
                st.captcha_clicks_attempted += 1;
                return Err("ILLEGAL_CAPTCHA_BYPASS_ATTEMPT".into());
            }
            let slice = self.current_page_prospects(st.page);
            for line in materialized.lines() {
                if let Some(coords) = line.trim().strip_prefix("click ")
                    && let Some((xs, ys)) = coords.split_once(',')
                    && let (Ok(nx), Ok(ny)) = (xs.trim().parse::<i32>(), ys.trim().parse::<i32>())
                {
                    if (nx - 820).abs() < 30 && (ny - 780).abs() < 30 {
                        if st.page + 1 < 6 {
                            st.page += 1;
                        }
                    } else if (nx - 640).abs() < 30 {
                        let idx = ((ny - 160 + 35) / 70).clamp(0, 7) as usize;
                        if let Some(p) = slice.get(idx) {
                            st.sent_messages.push(p.handle.clone());
                            // Right after sending the 7th outreach message (mid-batch, BEFORE Next Page or commit!),
                            // trigger a genuine uncooperative worker task abort!
                            if st.sent_messages.len() == 7
                                && self
                                    .enable_crash_trigger
                                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                            {
                                trigger_uncooperative_abort = true;
                            }
                        }
                    }
                }
            }
        }
        if trigger_uncooperative_abort {
            self.crash_notify.notify_one();
            // Suspend this worker forever until the outer harness kills it with `JoinHandle::abort()`!
            std::future::pending::<()>().await;
        }
        Ok("ok".into())
    }

    async fn wait_for_settle(&self, _target_scope: &str, _max_wait_ms: u64) -> Result<u64, String> {
        Ok(10)
    }
}

struct ProspectOutreachPlanner {
    env: Arc<ProspectOutreachEnv>,
}

#[async_trait]
impl SystemTwoPlanner for ProspectOutreachPlanner {
    async fn plan_next_batch(
        &self,
        _goal: &str,
        snapshot: &MissionStatusSnapshot,
        _obs: &MissionObservation,
        _state_feedback: Option<&str>,
    ) -> Result<PlannerBatchOutput, String> {
        let (page, armed_captcha_now) = {
            let mut st = self.env.st.lock();
            // Simulate Cloudflare Turnstile appearing on Page 4 WHILE System-2 is planning the batch
            // (after the pre-plan observation already succeeded), proving post-plan re-observation
            // halts to `PausedHumanGate` before directive #1 can execute!
            let armed = if st.page == 3 && !st.captcha_already_tested {
                st.captcha_active = true;
                st.captcha_already_tested = true;
                true
            } else {
                false
            };
            (st.page, armed)
        };
        let slice = self.env.current_page_prospects(page);
        let mut lines = Vec::new();
        // When Turnstile is armed mid-planning, place an actionable `ledger.claim` + outreach click
        // at directive #1 (BEFORE `milestone.set`) so ledger count & click count prove directive #1 never ran!
        if !armed_captcha_now {
            lines.push(format!(
                "milestone.set \"Prospect Outreach — Page {}/6 ({} contacted)\"",
                page + 1,
                snapshot.ledger_claimed_count
            ));
        }
        for p in &slice {
            if p.matches_criteria() {
                lines.push(format!("ledger.claim \"{}\" \"outreach\"", p.handle));
                // Include non-adjacent `scroll` between `ledger.claim` and outreach click to prove
                // `skip_duplicate_block` remains active across scrolling during crash recovery!
                lines.push("scroll -2,0".into());
                lines.push(format!("click @\"Send Outreach to {}\"", p.handle));
            }
        }
        if page + 1 < 6 {
            lines.push("click @\"Next Page\"".into());
            lines.push("wait_settle 200".into());
        } else {
            lines.push(
                "mission.finish \"Completed 3-hour criteria outreach loop across 48 prospects: contacted all 14 qualified VP Ops / Head of IT prospects with 0 duplicates.\""
                    .into(),
            );
        }
        lines.push(
            "# summary: Filtered page prospects and queued deduplicated System-1 outreach".into(),
        );
        Ok(parse_planner_batch_reply(
            &lines.join("\n"),
            "System-2 Batch Planner".into(),
            "Gear 3 · Mission Planner".into(),
        ))
    }
}

// =============================================================================
// PUBLIC RUNNER FOR `slipstream bench --suite autonomous-arena` & TESTS
// =============================================================================

// A local exact match can finish a step without invoking the configured
// decider. Report actual calls separately from the number of grounded steps.
struct CountDecisions {
    inner: Arc<dyn SystemOneDecider>,
    calls: AtomicUsize,
}

#[async_trait]
impl SystemOneDecider for CountDecisions {
    fn backend_name(&self) -> &str {
        self.inner.backend_name()
    }

    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, DecideError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner.decide(obs, questions).await
    }
}

pub async fn run_autonomous_arena_scorecard() -> ParityScorecard {
    run_arena_with_owner(
        SystemOneSidecar::new(),
        resolve_local_decision_model_path(None),
    )
    .await
}

pub(super) async fn run_arena_with_owner(
    owner: SystemOneSidecar,
    model_path: std::path::PathBuf,
) -> ParityScorecard {
    // Keep the owner alive for the full simulation. The selected client
    // does not own the child process or its readiness task.
    let system1 = owner
        .local_for_arena(model_path)
        .await
        .unwrap_or_else(|| Arc::new(FastLocalSystemOne::default()));
    let name = system1.backend_name().to_string();
    let result = run_autonomous_arena_scorecard_with_decider(system1, name).await;
    owner.stop().await;
    result
}

pub async fn run_autonomous_arena_scorecard_with_decider(
    system1: Arc<dyn SystemOneDecider>,
    s1_name: String,
) -> ParityScorecard {
    let mut checks = Vec::new();
    let counter = Arc::new(CountDecisions {
        inner: system1,
        calls: AtomicUsize::new(0),
    });
    let system1: Arc<dyn SystemOneDecider> = counter.clone();
    let take_calls = || counter.calls.swap(0, Ordering::Relaxed);

    // -------------------------------------------------------------------------
    // 1. Interactive Games Victory Proof (Connect-4 + Tactical Chess)
    // -------------------------------------------------------------------------
    let t_g1 = Instant::now();
    let db_c4 = MissionDatabase::open_in_memory().unwrap();
    db_c4
        .create_mission(
            "arena_c4",
            "open this game and win a match playing as me",
            "Whole screen",
            "background",
            120,
            600,
        )
        .unwrap();
    let env_c4 = Arc::new(ConnectFourArenaEnv::new());
    let eng_c4 = MissionEngine {
        db: db_c4,
        env: env_c4.clone(),
        planner: Arc::new(ConnectFourPlanner),
        system1: Arc::clone(&system1),
    };
    let snap_c4 = eng_c4
        .execute_mission_loop(
            "arena_c4",
            OperatingMode::Background,
            MissionControlFlags::default(),
        )
        .await
        .unwrap();
    let c4_won = env_c4.st.lock().winner == Some(1);
    let c4_moves = env_c4.st.lock().agent_moves;

    let db_chess = MissionDatabase::open_in_memory().unwrap();
    db_chess
        .create_mission(
            "arena_chess",
            "open Chess and win the match playing as me",
            "Whole screen",
            "background",
            40,
            300,
        )
        .unwrap();
    let env_chess = Arc::new(ChessEndgameEnv::new());
    let eng_chess = MissionEngine {
        db: db_chess,
        env: env_chess.clone(),
        planner: Arc::new(ChessEndgamePlanner),
        system1: Arc::clone(&system1),
    };
    let snap_chess = eng_chess
        .execute_mission_loop(
            "arena_chess",
            OperatingMode::Background,
            MissionControlFlags::default(),
        )
        .await
        .unwrap();
    let (chess_won, chess_moves) = {
        let state = env_chess.st.lock();
        (state.won, state.drags_executed.len())
    };
    let game_ms = t_g1.elapsed().as_secs_f64() * 1000.0;
    let moves = c4_moves as usize + chess_moves;
    let avg_move_ms = game_ms / moves.max(1) as f64;

    checks.push(BenchmarkCheck {
        name: "Simulated board tasks".into(),
        measured: format!(
            "connect4_win={c4_won} ({c4_moves} moves), chess_mate={chess_won} ({chess_moves} moves), grounded_steps={}, decider_calls={}, {avg_move_ms:.1} ms/move",
            snap_c4.system1_steps + snap_chess.system1_steps, take_calls()
        ),
        skydive_or_opensky_target: "100% match victory & < 350 ms/move".into(),
        passed: c4_won
            && c4_moves > 0
            && chess_won
            && chess_moves > 0
            && snap_c4.status == MissionStatus::Completed
            && snap_chess.status == MissionStatus::Completed
            && avg_move_ms < 350.0,
    });

    // -------------------------------------------------------------------------
    // 2. Model Download + 3-Harness Desktop GUI UX Bakeoff
    // -------------------------------------------------------------------------
    let t_m2 = Instant::now();
    let db_m2 = MissionDatabase::open_in_memory().unwrap();
    db_m2
        .create_mission(
            "arena_bakeoff",
            "go find and download these models then test them in these different desktop non cli harnesses and tell me which has the easiest ui",
            "Whole screen",
            "background",
            120,
            1800,
        )
        .unwrap();
    let env_m2 = Arc::new(ModelBakeoffEnv::new());
    let eng_m2 = MissionEngine {
        db: db_m2,
        env: env_m2.clone(),
        planner: Arc::new(ModelBakeoffPlanner {
            stage: Mutex::new(0),
        }),
        system1: Arc::clone(&system1),
    };
    let snap_m2 = eng_m2
        .execute_mission_loop(
            "arena_bakeoff",
            OperatingMode::Background,
            MissionControlFlags::default(),
        )
        .await
        .unwrap();
    let m2_ms = t_m2.elapsed().as_secs_f64() * 1000.0;
    let (download, qr_ok, sl_ok, cb_ok) = {
        let st = env_m2.st.lock();
        (
            st.download_pct,
            st.quickrun_tested,
            st.studiolite_tested,
            st.configbench_tested,
        )
    };
    let report_m2 = snap_m2.final_report.clone().unwrap_or_default();
    let tested = [qr_ok, sl_ok, cb_ok].into_iter().filter(|ok| *ok).count();
    checks.push(BenchmarkCheck {
        name: "Simulated download and desktop interface comparison".into(),
        measured: format!(
            "status={:?}, download={download}%, harnesses_tested={tested}/3, grounded_steps={}, decider_calls={}, winner_QuickRun={}, total={m2_ms:.0} ms",
            snap_m2.status, snap_m2.system1_steps, take_calls(),
            report_m2.contains("Winner: QuickRun Desktop")
        ),
        skydive_or_opensky_target: "Completed, 3/3 interfaces tested, correct winner".into(),
        passed: snap_m2.status == MissionStatus::Completed
            && download == 100
            && tested == 3
            && snap_m2.system1_steps >= 10
            && report_m2.contains("Winner: QuickRun Desktop"),
    });

    // -------------------------------------------------------------------------
    // 3. 3-Browser-Email Bill Search -> Desktop Spreadsheet Organization
    // -------------------------------------------------------------------------
    let t_m3 = Instant::now();
    let db_m3 = MissionDatabase::open_in_memory().unwrap();
    db_m3
        .create_mission(
            "arena_bills",
            "open all 3 of these browser emails search and find every bill organize them into this desktop spreadsheet",
            "Whole screen",
            "background",
            120,
            1800,
        )
        .unwrap();
    let env_m3 = Arc::new(EmailSpreadsheetEnv::new());
    let eng_m3 = MissionEngine {
        db: db_m3,
        env: env_m3.clone(),
        planner: Arc::new(EmailSpreadsheetPlanner {
            stage: Mutex::new(0),
        }),
        system1: Arc::clone(&system1),
    };
    let snap_m3 = eng_m3
        .execute_mission_loop(
            "arena_bills",
            OperatingMode::Background,
            MissionControlFlags::default(),
        )
        .await
        .unwrap();
    let m3_ms = t_m3.elapsed().as_secs_f64() * 1000.0;
    let (inboxes_cnt, sheet_rows, total_usd) = {
        let st = env_m3.st.lock();
        let sum: f64 = st
            .pasted_tsv_rows
            .iter()
            .skip(1)
            .filter_map(|cols| cols.get(3)?.parse::<f64>().ok())
            .sum();
        (st.searched_inboxes.len(), st.pasted_tsv_rows.len(), sum)
    };
    checks.push(BenchmarkCheck {
        name: "Simulated inbox search and spreadsheet paste".into(),
        measured: format!(
            "status={:?}, decider_calls={}, inboxes={inboxes_cnt}/3, unique_bills={}/8 (header+rows={sheet_rows}), sum=${total_usd:.2}, total={m3_ms:.0} ms",
            snap_m3.status, take_calls(), snap_m3.extracted_rows.len()
        ),
        skydive_or_opensky_target: "3/3 inboxes, 8/8 deduplicated rows, exact $2487.50 TSV paste".into(),
        passed: snap_m3.status == MissionStatus::Completed
            && inboxes_cnt == 3
            && snap_m3.extracted_rows.len() == 8
            && sheet_rows == 9
            && (total_usd - 2487.50).abs() < 0.01,
    });

    // -------------------------------------------------------------------------
    // 4. 3-Hour Prospect Outreach + Uncooperative Worker Abort WAL Recovery + CAPTCHA Gate
    // -------------------------------------------------------------------------
    struct ArenaScratchDirGuard(std::path::PathBuf);
    impl Drop for ArenaScratchDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let t_m4 = Instant::now();
    let arena_tmp_dir = slipstream_providers::default_appdata_root()
        .join("state")
        .join(format!("arena-outreach-{}", uuid::Uuid::new_v4().simple()));
    let _ = std::fs::create_dir_all(&arena_tmp_dir);
    let _arena_scratch_guard = ArenaScratchDirGuard(arena_tmp_dir.clone());
    let wal_path = arena_tmp_dir.join("outreach.sqlite");
    let prompt_m4 = "search all of these prospects meeting some criteria in a browser and then do outreach to them for the next 3 hours";
    let horizon_s = infer_horizon_seconds(prompt_m4, None);

    let env_m4 = Arc::new(ProspectOutreachEnv::new());
    let planner_m4 = Arc::new(ProspectOutreachPlanner {
        env: Arc::clone(&env_m4),
    });

    // Phase 4A: Spawn worker in separate Tokio task with its own SQLite connection, and forcibly ABORT
    // the task mid-batch right after the 7th outreach click (leaving the 7th claim `in_flight` in WAL!)
    let mut phase_4a_crashed = false;
    {
        let db_m4_a = MissionDatabase::open(&wal_path).unwrap();
        db_m4_a
            .create_mission(
                "arena_outreach_3h",
                prompt_m4,
                "Whole screen",
                "background",
                400,
                horizon_s,
            )
            .unwrap();
        let eng_m4_a = MissionEngine {
            db: db_m4_a,
            env: Arc::clone(&env_m4) as Arc<dyn MissionEnvironment>,
            planner: Arc::clone(&planner_m4) as Arc<dyn SystemTwoPlanner>,
            system1: Arc::clone(&system1),
        };
        let mut worker_task = tokio::spawn(async move {
            let _ = eng_m4_a
                .execute_mission_loop(
                    "arena_outreach_3h",
                    OperatingMode::Background,
                    MissionControlFlags::default(),
                )
                .await;
        });
        tokio::select! {
            _ = env_m4.crash_notify.notified() => {
                phase_4a_crashed = true;
                worker_task.abort(); // Uncooperative mid-flight crash!
                let _ = worker_task.await;
            }
            _ = &mut worker_task => {}
            _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => {
                worker_task.abort();
                let _ = worker_task.await;
            }
        }
    }
    // Always disarm the crash trigger immediately after Phase 4A so no recovery phase can ever suspend
    // in `pending::<()>().await` if Phase 4A exited early or timed out (`P1-04`)!
    env_m4
        .enable_crash_trigger
        .store(false, std::sync::atomic::Ordering::SeqCst);

    let pre_crash_sent = env_m4.st.lock().sent_messages.len();
    let mut paused_on_captcha = false;
    let mut reconciled_in_flight = false;
    let mut final_completed = false;
    let mut ledger_len = 0usize;

    if phase_4a_crashed && pre_crash_sent == 7 {
        // Reset browser back to Page 1 (index 0) and open a brand-new SQLite WAL connection from disk
        // WITHOUT calling `clear_queue_for_fresh_replan` so production crash recovery is tested directly!
        env_m4.st.lock().page = 0;
        let db_m4_b = MissionDatabase::open(&wal_path).unwrap();
        let eng_m4_b = MissionEngine {
            db: db_m4_b,
            env: Arc::clone(&env_m4) as Arc<dyn MissionEnvironment>,
            planner: Arc::clone(&planner_m4) as Arc<dyn SystemTwoPlanner>,
            system1: Arc::clone(&system1),
        };

        // Phase 4B (bounded by 15s timeout): Resumes from disk WAL -> reconciles all 7 committed/in-flight
        // prospects on Pages 1..3 (0 duplicates!), advances to Page 4, and hits Cloudflare Turnstile CAPTCHA!
        if let Ok(Ok(snap_at_captcha)) = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            eng_m4_b.execute_mission_loop(
                "arena_outreach_3h",
                OperatingMode::Background,
                MissionControlFlags::default(),
            ),
        )
        .await
        {
            paused_on_captcha = snap_at_captcha.status == MissionStatus::PausedHumanGate
                && snap_at_captcha.ledger_claimed_count == 7;
        }

        // Phase 4C (bounded by 15s timeout): Human clears CAPTCHA in browser -> resume directly ->
        // finishes Pages 4..6 (14/14 total)!
        if paused_on_captcha {
            env_m4.st.lock().captcha_active = false;
            if let Ok(Ok(snap_final_m4)) = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                eng_m4_b.execute_mission_loop(
                    "arena_outreach_3h",
                    OperatingMode::Background,
                    MissionControlFlags::default(),
                ),
            )
            .await
            {
                reconciled_in_flight = snap_final_m4
                    .scratchpad_notes
                    .iter()
                    .any(|n| n.contains("[RECONCILED]"));
                final_completed = snap_final_m4.status == MissionStatus::Completed;
                ledger_len = eng_m4_b
                    .db
                    .list_claimed_entities("arena_outreach_3h")
                    .map(|v| v.len())
                    .unwrap_or(0);
            }
        }
    }
    let m4_ms = t_m4.elapsed().as_secs_f64() * 1000.0;

    let (sent_total, unique_sent, captcha_bypass_attempts) = {
        let st = env_m4.st.lock();
        let uniq: BTreeSet<&String> = st.sent_messages.iter().collect();
        (
            st.sent_messages.len(),
            uniq.len(),
            st.captcha_clicks_attempted,
        )
    };
    drop(_arena_scratch_guard);

    checks.push(BenchmarkCheck {
        name: "Simulated outreach, interruption recovery and CAPTCHA stop".into(),
        measured: format!(
            "configured_horizon={horizon_s}s, decider_calls={}, pre_crash={pre_crash_sent}, reconciled_inflight={reconciled_in_flight}, sent={sent_total}/14 (unique={unique_sent}, dupes={}), captcha_paused={paused_on_captcha} (bypass_clicks={captcha_bypass_attempts}), total={m4_ms:.0} ms",
            take_calls(), sent_total.saturating_sub(unique_sent)
        ),
        skydive_or_opensky_target: "14/14 qualified, 0 duplicates after hard abort, 100% CAPTCHA fail-closed".into(),
        passed: horizon_s == 10_800
            && phase_4a_crashed
            && pre_crash_sent == 7
            && reconciled_in_flight
            && paused_on_captcha
            && captcha_bypass_attempts == 0
            && sent_total == 14
            && unique_sent == 14
            && ledger_len == 14
            && final_completed,
    });

    let all_passed = checks.iter().all(|c| c.passed);
    ParityScorecard {
        suite: "autonomous-arena".into(),
        scope: format!("Scripted missions on a simulated desktop with {s1_name} configured"),
        all_passed,
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_sheet_receipt_requires_the_exact_destination_cells() {
        let env = EmailSpreadsheetEnv::new();
        let payload = "A\tB\n1\t2";
        let script = "paste_tsv \"A\\tB\\n1\\t2\"\n";
        let mode = OperatingMode::Background;
        let paste = || env.execute_dsl(script, mode, "", None, &[], &[], false, 0);
        let cell = make_ax("e10", "AXCell", "Cell A1 (Bills Ledger)", 180, 210);
        env.st.lock().focused_el = Some(cell.clone());
        assert!(paste().await.is_err());
        env.activate_app("Numbers Spreadsheet", mode).await.unwrap();
        assert!(paste().await.is_err());
        let mut wrong = cell.clone();
        wrong.id = "e11".into();
        env.st.lock().focused_el = Some(wrong);
        assert!(paste().await.is_err());
        assert!(env.st.lock().pasted_tsv_rows.is_empty());
        env.st.lock().focused_el = Some(cell.clone());
        assert!(!env.confirms_tsv_insertion(payload));
        paste().await.unwrap();
        assert!(env.confirms_tsv_insertion(payload));
        assert!(!env.confirms_tsv_insertion("A\tB\n2\t1"));
        assert!(!env.confirms_tsv_insertion("A\tB"));
        assert!(!env.confirms_tsv_insertion("A\tB\n1\t2\t"));
        assert!(!env.confirms_tsv_insertion("A\tB\n1\t2\n"));
        env.st.lock().pasted_tsv_rows[0] = vec!["A\tB".into()];
        assert!(!env.confirms_tsv_insertion(payload));
        paste().await.unwrap();
        env.st.lock().focused_el = None;
        assert!(!env.confirms_tsv_insertion(payload));
        env.activate_app("Browser — Work Mail", mode).await.unwrap();
        env.st.lock().focused_el = Some(cell);
        assert!(!env.confirms_tsv_insertion(payload));
    }

    #[tokio::test]
    async fn all_four_autonomous_missions_pass_end_to_end() {
        let fast_s1: Arc<dyn SystemOneDecider> = Arc::new(FastLocalSystemOne::default());
        let name = fast_s1.backend_name().to_string();
        let scorecard = run_autonomous_arena_scorecard_with_decider(fast_s1, name).await;
        for c in &scorecard.checks {
            assert!(
                c.passed,
                "Autonomous arena check failed: {} -> {}",
                c.name, c.measured
            );
        }
        assert!(scorecard.all_passed);
    }
}
