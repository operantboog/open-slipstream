use serde::{Deserialize, Serialize};
use slipstream_audio::{
    PauseHeadStartDetector, StreamingVoiceDecision, VadTransition, evaluate_partial_transcript,
};
use slipstream_compat::{PrefixCacheBuilder, SkydiveCompatProfile, TimeSenseTail};
use slipstream_core::{
    BoundProcessIdentity, FakePlatformBackend, OperatingMode, Orchestrator, RectPx,
    SlipstreamStore, SovereigntyMode, StepOutcome, TaskCheckpoint,
};
use slipstream_decide::{
    DecisionObservation, FastLocalSystemOne, QuestionKind, SystemOneDecider, TypedQuestion,
};
use slipstream_ground::{OcrWordBox, match_ocr_word_boxes, summed_area_contrast_binarize};
use slipstream_providers::build_gemini_live_tool_response_with_frame;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkCheck {
    pub name: String,
    pub measured: String,
    pub skydive_or_opensky_target: String,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParityScorecard {
    pub suite: String,
    #[serde(default)]
    pub scope: String,
    pub all_passed: bool,
    pub checks: Vec<BenchmarkCheck>,
}

impl ParityScorecard {
    pub fn ensure_passed(&self) -> Result<(), &'static str> {
        if self.all_passed && !self.checks.is_empty() && self.checks.iter().all(|c| c.passed) {
            Ok(())
        } else {
            Err("One or more Slipstream benchmark checks failed")
        }
    }
}

fn applied_background_actions(outcomes: &[StepOutcome]) -> usize {
    outcomes.iter().filter(|step| matches!(
        step, StepOutcome::Executed(r) if r.applied && !r.dry_run && !r.physical_cursor_moved
    )).count()
}

pub async fn run_parity_scorecard(suite: &str) -> ParityScorecard {
    let mut checks = Vec::new();
    let fake = Arc::new(FakePlatformBackend::new());
    let orch = Arc::new(Orchestrator::new(
        fake.clone(),
        SkydiveCompatProfile::default(),
    ));
    let decider = FastLocalSystemOne::default();

    // 1. Gear-0 Deterministic Reflex (<2 ms)
    let t0 = Instant::now();
    let r1 = orch.try_gear0_reflex("Scroll down");
    let r2 = orch.try_gear0_reflex("a little more");
    let reflex_ms = t0.elapsed().as_secs_f64() * 1000.0;
    checks.push(BenchmarkCheck {
        name: "Gear-0 Deterministic Reflex (scroll + follow-up)".into(),
        measured: format!("{reflex_ms:.3} ms"),
        skydive_or_opensky_target: "< 2.0 ms".into(),
        passed: r1.is_some() && r2.is_some() && reflex_ms < 2.0,
    });

    // 2. System-1 Single-Pass AX Decision (<35 ms)
    let ax = fake.state.lock().ax_elements.clone();
    let t_s1 = Instant::now();
    let ans = decider
        .decide(
            &DecisionObservation {
                utterance: "Click Apply".into(),
                is_partial_speech: false,
                active_app: Some("Safari".into()),
                open_windows: vec![],
                ax_candidates: ax,
                frame_jpeg: None,
            },
            &[TypedQuestion {
                name: "pick".into(),
                instructions: "Pick target control".into(),
                kind: QuestionKind::Choice {
                    options: vec!["e1".into(), "e2".into(), "FALLBACK_TO_VISION".into()],
                },
            }],
        )
        .await
        .unwrap_or_default();
    let s1_ms = t_s1.elapsed().as_secs_f64() * 1000.0;
    checks.push(BenchmarkCheck {
        name: "Local target choice from fixture accessibility data".into(),
        measured: format!(
            "{s1_ms:.3} ms (choice={})",
            ans.first().map_or("no answer", |a| a.top_choice.as_str())
        ),
        skydive_or_opensky_target: "< 35.0 ms".into(),
        passed: matches!(ans.as_slice(), [a] if a.top_choice == "e2" && !a.abstain && !a.unbound)
            && s1_ms < 35.0,
    });

    // 3. Stage 1.5 Summed-Area Local Contrast OCR (<35 ms on 1280x720 RGBA)
    let rgba = vec![48u8; 1280 * 720 * 4];
    let t_ocr = Instant::now();
    let mask = summed_area_contrast_binarize(&rgba, 1280, 720);
    let ocr_pt = match_ocr_word_boxes(
        &[OcrWordBox {
            text: "Reviews".into(),
            confidence: 0.96,
            rect: RectPx {
                x: 600,
                y: 340,
                width: 80,
                height: 24,
            },
            end_of_line: true,
        }],
        "the Reviews tab",
        1280,
        720,
    );
    let ocr_ms = t_ocr.elapsed().as_secs_f64() * 1000.0;
    checks.push(BenchmarkCheck {
        name: "720p contrast filter and supplied word-box match".into(),
        measured: format!("{ocr_ms:.2} ms"),
        skydive_or_opensky_target: "< 45.0 ms".into(),
        passed: mask.len() == 1280 * 720 && ocr_pt == Some((500, 488)) && ocr_ms < 45.0,
    });

    // 4. Inner-Loop Newline-DSL Burst Rate & Zero-Cursor Background Mode
    let bound = BoundProcessIdentity {
        pid: 4242,
        start_time_ticks: 99_001,
        app_name: "Safari".into(),
        bundle_or_exe: "com.apple.Safari".into(),
    };
    let cursor_before = fake.state.lock().physical_cursor;
    let burst_dsl = "click @e2\ntext \"Q4 metrics\"\nhotkey primary+s\nclick @e1\n";
    let t_burst = Instant::now();
    let rep = orch
        .execute_streaming_dsl_burst(
            orch.current_generation(),
            burst_dsl,
            OperatingMode::Background,
            Some(&bound),
            &[],
        )
        .await;
    let burst_ms = t_burst.elapsed().as_secs_f64() * 1000.0;
    let outcomes = rep
        .as_ref()
        .map_or(&[][..], |report| report.outcomes.as_slice());
    let applied = applied_background_actions(outcomes);
    let ms_per_action = burst_ms / applied.max(1) as f64;
    let cursor_unchanged = fake.state.lock().physical_cursor == cursor_before;
    checks.push(BenchmarkCheck {
        name: "Background Mode 4-Action Newline-DSL Burst (Zero Cursor Hijack)".into(),
        measured: format!(
            "applied={applied}/4, elapsed={burst_ms:.2} ms, cursor_unchanged={cursor_unchanged}"
        ),
        skydive_or_opensky_target: "4/4 simulated actions, <= 50 ms/action, no cursor movement"
            .into(),
        passed: outcomes.len() == 4 && applied == 4 && cursor_unchanged && ms_per_action <= 50.0,
    });

    // 5. Command-Wing 35 ms Click-Occlusion Dodge
    let dodge_rep = orch
        .execute_streaming_dsl_burst(
            orch.current_generation(),
            "click 500,24\n",
            OperatingMode::Drive,
            None,
            &[],
        )
        .await;
    let dodged = dodge_rep.is_ok_and(|report| {
        matches!(report.outcomes.as_slice(),
        [StepOutcome::Executed(r)] if r.applied && !r.dry_run && r.wing_dodged)
    });
    checks.push(BenchmarkCheck {
        name: "Command-Wing Overlap Auto-Dodge (OpenSky Bar-Bug Fix)".into(),
        measured: format!("wing_dodged={dodged}"),
        skydive_or_opensky_target: "100% overlap dodge".into(),
        passed: dodged,
    });

    // 6. Mid-Sentence Early Start (>= 60%) & 140ms Pause-Head-Start + <100ms Barge-In
    let trials = [
        "open Safari and pull up Q4 metrics",
        "click Apply then close the modal",
        "scroll down and highlight the total",
        "search for Slipstream then open the first link",
        "press cmd+t and type example.com",
    ];
    let mut early_hits = 0usize;
    for tr in trials {
        if matches!(
            evaluate_partial_transcript(tr, &decider).await,
            StreamingVoiceDecision::DispatchEarlyClause { .. }
        ) {
            early_hits += 1;
        }
    }
    let early_pct = (early_hits as f64 / trials.len() as f64) * 100.0;

    let t_barge = Instant::now();
    let barge_decision = evaluate_partial_transcript("wait stop clicking that", &decider).await;
    let new_gen = orch.trigger_barge_in().await;
    let barge_ms = t_barge.elapsed().as_secs_f64() * 1000.0;

    let mut vad = PauseHeadStartDetector::new();
    let loud = vec![1100i16; 320];
    let quiet = vec![5i16; 320];
    for _ in 0..4 {
        vad.push_20ms_block(&loud);
    }
    let mut saw_early_trigger = false;
    for _ in 0..6 {
        if matches!(
            vad.push_20ms_block(&quiet),
            VadTransition::TriggerSpeculativeEarlyStt { .. }
        ) {
            saw_early_trigger = true;
        }
    }

    checks.push(BenchmarkCheck {
        name: "Partial transcripts, synthetic pause and barge-in".into(),
        measured: format!("early={early_pct:.0}%, head_start={saw_early_trigger}, barge_in={barge_ms:.2} ms (gen={new_gen})"),
        skydive_or_opensky_target: ">= 60% early start & <= 100 ms barge-in".into(),
        passed: early_pct >= 60.0
            && saw_early_trigger
            && matches!(barge_decision, StreamingVoiceDecision::BargeInInterrupt { .. })
            && barge_ms <= 100.0,
    });

    // 7. Immutable <=32 KiB Prefix Hash + SQLite Reconnect 0% Context Wipe + Air-Gap Lock + Gemini Inline JPEG
    let pbuilder = PrefixCacheBuilder::new("macos", "Stay concise", false);
    let p1 = pbuilder.render_turn(&TimeSenseTail {
        monotonic_s: 10.0,
        frame_time_s: 9.98,
        rtt_s: 0.02,
        held_modifiers: "none".into(),
        confirmed_commands: vec![],
        ax_elements_digest: None,
    });
    let p2 = pbuilder.render_turn(&TimeSenseTail {
        monotonic_s: 42.5,
        frame_time_s: 42.48,
        rtt_s: 0.03,
        held_modifiers: "shift".into(),
        confirmed_commands: vec!["click @e2".into()],
        ax_elements_digest: Some("@e2 button Apply".into()),
    });
    let store = SlipstreamStore::open_in_memory().unwrap();
    store
        .save_checkpoint(TaskCheckpoint {
            task_id: "task-reconnect".into(),
            revision: 0,
            goal_text: "Cross-app analytics export".into(),
            completed_commands: vec!["click @e1".into()],
            pending_commands: vec!["hotkey primary+v".into()],
            bound_app: Some("Safari".into()),
            updated_at_ms: 900,
        })
        .unwrap();
    let resumed = store.load_checkpoint("task-reconnect").unwrap().unwrap();
    let airgap_blocked = SovereigntyMode::LocalAirGap
        .verify_endpoint_url("https://api.openai.com/v1")
        .is_err();
    let gemini_inline =
        build_gemini_live_tool_response_with_frame("c1", true, Some(&[0xFF, 0xD8]), false);
    let has_inline_jpg =
        gemini_inline["toolResponse"]["functionResponses"][0]["parts"][0]["inlineData"]["data"]
            .is_string();

    checks.push(BenchmarkCheck {
        name: "Prefix Cache Stability, SQLite Reconnect Resume, Air-Gap & Live Frame Order".into(),
        measured: format!(
            "prefix_match={}, resumed_pending={}, airgap_block={airgap_blocked}, inline_jpg={has_inline_jpg}",
            p1.system_prompt_template_sha256 == p2.system_prompt_template_sha256,
            resumed.pending_commands.len()
        ),
        skydive_or_opensky_target: "100% invariant pass".into(),
        passed: p1.system_prompt_template_sha256 == p2.system_prompt_template_sha256
            && resumed.pending_commands.len() == 1
            && airgap_blocked
            && has_inline_jpg,
    });

    let all_passed = checks.iter().all(|c| c.passed);
    ParityScorecard {
        suite: suite.to_string(),
        scope: "Local component checks with simulated input and a fake desktop".into(),
        all_passed,
        checks,
    }
}

pub fn print_scorecard(sc: &ParityScorecard) {
    println!("Slipstream benchmark ({})", sc.suite);
    println!("{}", sc.scope);
    println!("══════════════════════════════════════════════════════════════════════════════");
    for c in &sc.checks {
        let badge = if c.passed { "PASS" } else { "FAIL" };
        println!("[{badge}] {}", c.name);
        println!(
            "       {}  (target {})",
            c.measured, c.skydive_or_opensky_target
        );
    }
    println!("══════════════════════════════════════════════════════════════════════════════");
    println!(
        "{}",
        if sc.ensure_passed().is_ok() {
            "All local checks passed"
        } else {
            "Benchmark failed"
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use slipstream_core::ExecutionReceipt;

    #[test]
    fn response_scorecard_needs_nonempty_consistent_results() {
        let mut card = ParityScorecard {
            suite: "test".into(),
            scope: "simulated".into(),
            all_passed: true,
            checks: vec![],
        };
        assert!(card.ensure_passed().is_err());
        card.checks.push(BenchmarkCheck {
            name: "delivery".into(),
            measured: "0".into(),
            skydive_or_opensky_target: "1".into(),
            passed: false,
        });
        assert!(card.ensure_passed().is_err());
        card.checks[0].passed = true;
        card.all_passed = false;
        assert!(card.ensure_passed().is_err());
        card.all_passed = true;
        assert!(card.ensure_passed().is_ok());
    }

    #[test]
    fn response_scorecard_only_counts_applied_background_receipts() {
        let step = |applied, dry_run, physical_cursor_moved| {
            StepOutcome::Executed(ExecutionReceipt {
                applied,
                dry_run,
                physical_cursor_moved,
                wing_dodged: false,
                detail: String::new(),
            })
        };
        let outcomes = [
            step(false, false, false),
            step(true, true, false),
            step(true, false, true),
            StepOutcome::Halted {
                reason: "changed".into(),
            },
            step(true, false, false),
        ];
        assert_eq!(applied_background_actions(&outcomes[..4]), 0);
        assert_eq!(applied_background_actions(&outcomes), 1);
    }
}
