use super::*;

#[test]
fn prepared_frame_preserves_the_input_and_hashes_the_delivered_pixels() {
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    let image = DynamicImage::ImageRgb8(RgbImage::from_fn(161, 93, |x, y| {
        Rgb([(x ^ y) as u8, (255 - x) as u8, (2 * y) as u8])
    }));
    let zoom = QuadrantRoi {
        crop_px: RectPx {
            x: 119,
            y: 23,
            width: 90,
            height: 47,
        },
        zoom_factor: 4,
    };
    for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::WebP] {
        let mut buf = std::io::Cursor::new(Vec::new());
        image.write_to(&mut buf, format).unwrap();
        let bytes = buf.into_inner();
        let original = bytes.clone();
        let storage = bytes.as_ptr();
        let full = prepare_mission_frame(bytes, (800, 600), None);
        assert_eq!(full.bytes.as_ptr(), storage);
        assert_eq!(full.bytes, original);
        assert_eq!(full.full_dims, (161, 93));
        assert_eq!(full.applied_roi, None);
        assert!(full.pixel_hash.is_some());
        assert_eq!(full.pixel_hash, compute_jpeg_dhash64(&original));

        let partial = prepare_mission_frame(full.bytes, (800, 600), Some(zoom));
        assert_eq!(partial.full_dims, full.full_dims);
        let mut clamped = zoom;
        clamped.crop_px.width = 42;
        assert_eq!(partial.applied_roi, Some(clamped));
        let delivered = image::load_from_memory(&partial.bytes).unwrap();
        assert_eq!((delivered.width(), delivered.height()), (42, 47));
        assert_ne!(partial.pixel_hash, full.pixel_hash);
        assert_eq!(partial.pixel_hash, compute_jpeg_dhash64(&partial.bytes));
    }
}

#[test]
fn prepared_frame_distinguishes_a_valid_zero_hash_from_missing_pixels() {
    for raw in [vec![], vec![0x4f; 640]] {
        let broken = prepare_mission_frame(raw.clone(), (45, 19), None);
        assert_eq!(broken.bytes, raw);
        assert_eq!(broken.full_dims, (45, 19));
        assert_eq!(broken.applied_roi, None);
        assert_eq!(broken.pixel_hash, None);
    }
    let blank = image::DynamicImage::new_rgb8(40, 32);
    let mut data = std::io::Cursor::new(Vec::new());
    blank.write_to(&mut data, image::ImageFormat::Jpeg).unwrap();
    let observed = prepare_mission_frame(data.into_inner(), (1, 1), None);
    assert_eq!(observed.full_dims, (40, 32));
    assert_eq!(observed.pixel_hash, Some(0));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn mission_clock_keeps_calendar_and_prompt_in_sync() {
    // 2024-02-29 12:00 UTC. The process's local timezone may differ.
    let seconds = 1_709_208_000;
    let day = local_calendar_at(seconds, c"%Y-%m-%d", c"C").unwrap();
    let full = local_calendar_at(seconds, c"%Y-%m-%d %H:%M (%A)", c"C").unwrap();
    let weekday = match day.as_str() {
        "2024-02-28" => "Wednesday",
        "2024-02-29" => "Thursday",
        "2024-03-01" => "Friday",
        _ => panic!("unexpected local date {day}"),
    };
    assert!(full.starts_with(&format!("{day} ")));
    assert!(full.ends_with(&format!(" ({weekday})")));
    assert_eq!(full.as_bytes()[13], b':');
    assert!(full[11..13].parse::<u8>().unwrap() < 24);
    assert!(full[14..16].parse::<u8>().unwrap() < 60);

    let tomorrow = local_calendar_at(seconds + 86_400, c"%Y-%m-%d", c"C").unwrap();
    assert_ne!(day, tomorrow, "the clock must not retain an earlier day");
    assert!(local_calendar_at(seconds, c"", c"C").is_none());
}

#[test]
fn settle_poll_and_empty_frame_backoff_share_one_deadline() {
    let start = Instant::now();
    let ms = Duration::from_millis;
    let wait = SettleWait {
        deadline: start + ms(800),
        generation: 1,
    };
    assert_eq!(wait.wake(start, ms(55)), start + ms(55));
    assert_eq!(wait.wake(start + ms(300), ms(300)), start + ms(600));
    for delay in [55, 300, 500, 800, 1000] {
        for elapsed in [746, 800, 801] {
            assert_eq!(wait.wake(start + ms(elapsed), ms(delay)), wait.deadline);
        }
    }
}

#[tokio::test]
async fn settle_needs_three_verified_pixel_and_ax_samples_from_one_window() {
    let fixture = SafetyAndFenceTestEnv {
        gen_valid: AtomicBool::new(true),
        delivery_error: None,
        dispatched: Mutex::default(),
        activated: Mutex::default(),
    };
    let observed = fixture.observe("Mail", None).await.unwrap();
    let frame = || {
        let mut observation = observed.clone();
        observation.frame_jpeg = Some(vec![0; 300]);
        LiveRead {
            observation,
            // Simulate a decoded uniform image. A valid zero is not missing.
            pixel_hash: Some(0),
            source: Some((301, 90210, 7)),
        }
    };
    let mut stable = SettleStreak::default();
    assert!(!stable.record(frame().settle_sample(1)));
    let mut near = frame();
    near.pixel_hash = Some(1);
    assert!(!stable.record(near.settle_sample(1)));
    assert!(stable.record(frame().settle_sample(1)));

    for case in [
        "ax",
        "invalid",
        "uncertain",
        "secure",
        "missing",
        "changed",
        "worker",
        "window",
        "process",
        "pin",
        "pixels",
        "shape",
    ] {
        let mut interrupted = frame();
        let mut worker = 1;
        match case {
            "ax" => interrupted.observation.frame_jpeg = None,
            "invalid" => {
                interrupted.pixel_hash =
                    compute_jpeg_dhash64(interrupted.observation.frame_jpeg.as_deref().unwrap());
            }
            "uncertain" => interrupted.observation.observation_uncertain = true,
            "secure" => interrupted.observation.secure_input_active = true,
            "missing" => interrupted.source = None,
            "changed" => interrupted.observation.ax_digest_sha256.push('0'),
            "worker" => worker += 1,
            "window" => interrupted.source = Some((301, 90210, 8)),
            "process" => interrupted.source = Some((301, 90211, 7)),
            "pin" => {
                interrupted.observation.pinned_bound = Some(BoundProcessIdentity {
                    pid: 301,
                    start_time_ticks: 90211,
                    app_name: "Mail".into(),
                    bundle_or_exe: "Mail".into(),
                });
            }
            "pixels" => interrupted.pixel_hash = Some(3),
            "shape" => interrupted.observation.frame_dims.0 += 1,
            _ => unreachable!(),
        }
        let mut streak = SettleStreak::default();
        assert!(!streak.record(frame().settle_sample(1)));
        assert!(!streak.record(frame().settle_sample(1)));
        assert!(!streak.record(interrupted.settle_sample(worker)), "{case}");
        assert!(!streak.record(frame().settle_sample(1)), "{case}");
        assert!(!streak.record(frame().settle_sample(1)), "{case}");
        assert!(streak.record(frame().settle_sample(1)), "{case}");
    }
}

#[test]
fn settle_requires_the_front_window_and_actual_frame_to_agree() {
    let front = WindowSummary {
        window_id: 9,
        owner_pid: 7,
        start_time_ticks: 102,
        app_name: "Editor".into(),
        title: String::new(),
        rect: RectPx {
            x: 10,
            y: 20,
            width: 480,
            height: 320,
        },
        is_focused: true,
    };
    let accept = |window, rect| settle_window_matches(Some(&front), window, rect);
    let rect = Some(front.rect);
    assert!(accept(Some(&front), rect));
    assert!(!accept(None, rect));
    assert!(!accept(Some(&front), None));
    assert!(!accept(
        Some(&front),
        Some(RectPx {
            x: 11,
            ..front.rect
        })
    ));
    let mut panel = front.clone();
    panel.window_id += 1;
    assert!(!accept(Some(&panel), rect));
    let mut replaced = front.clone();
    replaced.start_time_ticks += 1;
    assert!(!accept(Some(&replaced), rect));
}

#[tokio::test]
async fn settle_deadline_skips_new_reads_and_keeps_secure_and_worker_guards() {
    use std::sync::atomic::AtomicUsize;
    let (_scratch, path) = test_scratch_sqlite("settle-check");
    let db = MissionDatabase::open_isolated_process_simulation(&path).unwrap();
    let mac = Arc::new(MacOsBackend::with_escape_sampler_for_test(
        false,
        Arc::new(|| false),
    ));
    mac.set_synthetic_windows_for_test(Some(vec![WindowSummary {
        window_id: 7,
        owner_pid: 301,
        start_time_ticks: 90301,
        app_name: "Notes".into(),
        title: String::new(),
        rect: RectPx {
            x: 10,
            y: 50,
            width: 300,
            height: 200,
        },
        is_focused: true,
    }]));
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    mac.set_list_windows_hook_for_test(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    let orch = Arc::new(Orchestrator::new(
        mac.clone(),
        SkydiveCompatProfile::default(),
    ));
    let id = "settle_check";
    db.create_mission(id, "Read note", "Notes", "background", 10, 120)
        .unwrap();
    let token = db.allocate_and_claim_worker_ownership(id).unwrap();
    let mut env = LiveMacMissionEnv::new(mac.clone(), orch.clone(), db.clone(), id.into(), token);
    let expired = SettleWait {
        deadline: Instant::now(),
        generation: orch.current_generation(),
    };
    let stopped = SettleWait {
        generation: expired.generation.wrapping_add(1),
        ..expired
    };
    assert_eq!(
        env.settle_active(stopped),
        Err(PlatformError::EmergencyStop.to_string())
    );
    assert!(
        env.observe_until("Notes", None, Some(expired))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    let fixture = SafetyAndFenceTestEnv {
        gen_valid: AtomicBool::new(true),
        delivery_error: None,
        dispatched: Mutex::default(),
        activated: Mutex::default(),
    };
    env.synthetic_ax = Some(fixture.observe("Mail", None).await.unwrap().ax_elements);
    let ordinary = env.observe("Notes", None).await.unwrap();
    assert!(!ordinary.observation_uncertain);
    assert!(ordinary.frame_jpeg.is_none());
    assert_eq!(
        ordinary.dhash64,
        compute_ax_digest(&ordinary.window_title, &ordinary.ax_elements).1
    );
    let before = reads.load(Ordering::SeqCst);
    let elapsed = env.wait_for_settle("Notes", 260).await.unwrap();
    assert_eq!(
        reads.load(Ordering::SeqCst) - before,
        1,
        "unavailable pixels must not trigger repeated probes"
    );
    assert!(
        elapsed >= 260,
        "AX fallback must not establish screen stability"
    );
    assert!(settle_receipt(260, elapsed).contains("unconfirmed"));

    env.secure_during_next_bound_capture
        .store(true, Ordering::SeqCst);
    let err = env.wait_for_settle("Notes", 2000).await.unwrap_err();
    assert_eq!(err, PlatformError::SecureInputActive.to_string());
    assert_eq!(
        classify_interrupt_error(&err),
        Some(MissionStatus::PausedHumanGate)
    );
    assert!(env.last_obs_binding.lock().ax_source_bound.is_none());

    // Stop between window lookup and capture must also forbid the frame.
    let during_lookup = SettleWait {
        deadline: Instant::now() + Duration::from_secs(2),
        generation: orch.current_generation(),
    };
    let stop = orch.clone();
    mac.set_list_windows_hook_for_test(Some(Arc::new(move || {
        let _ = stop.bump_generation_fast();
    })));
    env.secure_during_next_bound_capture
        .store(true, Ordering::SeqCst);
    let result = env.observe_until("Notes", None, Some(during_lookup)).await;
    mac.set_list_windows_hook_for_test(None);
    assert!(matches!(
        result,
        Err(err) if err == PlatformError::EmergencyStop.to_string()
    ));
    assert!(env.secure_during_next_bound_capture.load(Ordering::SeqCst));

    let expired = SettleWait {
        deadline: Instant::now(),
        generation: orch.current_generation(),
    };
    let counter = reads.clone();
    mac.set_list_windows_hook_for_test(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    let previous_reads = reads.load(Ordering::SeqCst);
    let _replacement = db.allocate_and_claim_worker_ownership(id).unwrap();
    assert!(matches!(
        env.observe_until("Notes", None, Some(expired)).await,
        Err(err) if err == "STALE_WORKER_FENCED"
    ));
    assert_eq!(reads.load(Ordering::SeqCst), previous_reads);
}

#[test]
fn settle_receipt_never_claims_success_at_or_after_the_deadline() {
    for (requested, budget) in [(0, 60), (800, 800), (u64::MAX, 15_000)] {
        assert_eq!(
            settle_receipt(requested, budget - 1),
            format!("Screen settled in {} ms", budget - 1)
        );
        for elapsed in [budget, budget + 55] {
            assert_eq!(
                settle_receipt(requested, elapsed),
                format!("Waited {elapsed} ms. Screen stability unconfirmed within {budget} ms.")
            );
        }
    }
}

#[tokio::test]
async fn unmatched_pointer_needs_the_planning_image_even_after_resume() {
    struct Fixture {
        observation: MissionObservation,
        script: &'static str,
        zoom: bool,
        delivered: bool,
        case: &'static str,
        planned: AtomicBool,
        dispatched: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl MissionEnvironment for Fixture {
        async fn observe(
            &self,
            _: &str,
            _: Option<QuadrantRoi>,
        ) -> Result<MissionObservation, String> {
            let mut value = self.observation.clone();
            if self.planned.load(Ordering::SeqCst) {
                match self.case {
                    "late" => {
                        let el = &mut value.ax_elements[0];
                        el.rect_px.x = 750;
                        el.rect_px.y = 784;
                        el.norm_center = (800, 800);
                    }
                    "replacement" => value.ax_elements[0].native_hash.push_str("-new"),
                    "lost-id" => value.ax_elements.clear(),
                    _ => (),
                }
            }
            Ok(value)
        }

        async fn activate_app(&self, _: &str, _: OperatingMode) -> Result<(), String> {
            panic!("unexpected activation")
        }

        async fn wait_for_settle(&self, _: &str, _: u64) -> Result<u64, String> {
            Ok(5)
        }

        async fn execute_dsl(
            &self,
            script: &str,
            _: OperatingMode,
            _: &str,
            _: Option<&BoundProcessIdentity>,
            _: &[AxElement],
            _: &[SystemOneSafetyScore],
            _: bool,
            _: u64,
        ) -> Result<String, String> {
            self.dispatched.lock().push(script.trim().to_string());
            Ok("ok".into())
        }
    }

    #[async_trait]
    impl SystemTwoPlanner for Fixture {
        async fn plan_next_batch(
            &self,
            _: &str,
            snap: &MissionStatusSnapshot,
            obs: &MissionObservation,
            _: Option<&str>,
        ) -> Result<PlannerBatchOutput, String> {
            assert!(obs.frame_jpeg.is_some());
            if self.zoom && snap.system2_batches == 0 {
                return Ok(parse_planner_batch_reply(
                    "zoom 500,500",
                    "V".into(),
                    "Test".into(),
                ));
            }
            assert_eq!(snap.system2_batches, u32::from(self.zoom));
            let mut plan = parse_planner_batch_reply(self.script, "M".into(), "Test".into());
            plan.delivered_vision_image = self.delivered;
            self.planned.store(true, Ordering::SeqCst);
            Ok(plan)
        }
    }

    let mail = SafetyAndFenceTestEnv {
        gen_valid: AtomicBool::new(true),
        delivery_error: None,
        dispatched: Mutex::default(),
        activated: Mutex::default(),
    };
    let mut sample = mail.observe("Mail", None).await.unwrap();
    sample.frame_jpeg = Some(vec![0; 300]);
    sample.frame_dims = (1000, 1000);
    sample.display_dims = sample.frame_dims;
    sample.ax_elements.retain(|el| el.id == "e3");
    sample.ax_elements[0].norm_center = (250, 216);

    let click = "click 800,800\nstop";
    let queued = "wait_settle 5\nclick 800,800\nstop";
    for (case, script, delivered, allow) in [
        ("text", click, false, false),
        ("zoom", "drag 100,100 800,800\nstop", false, false),
        ("no-controls", click, false, false),
        ("canvas", click, true, true),
        ("matched", "click 250,216\nstop", false, true),
        ("both-ends", "drag 245,214 255,218\nstop", false, true),
        ("partial-vision", "drag 250,216 800,800\nstop", true, true),
        ("missing-end", "drag 250,216 800,800\nstop", false, false),
        ("missing-start", "drag 800,800 250,216\nstop", false, false),
        ("late", click, false, false),
        ("replacement", "click 250,216\nstop", false, false),
        ("disabled", "click 250,216\nstop", false, false),
        ("container", "click 250,216\nstop", false, false),
        ("motion", "move 800,800 fast\nstop", false, false),
        (
            "recursive",
            "zoom 400,400\nclick 800,800\nstop",
            true,
            false,
        ),
        (
            "invalid-zoom",
            "zoom 3000,2000\nclick 800,800\nstop",
            true,
            false,
        ),
        ("edge", "click 300,216\nstop", false, false),
        ("padded", "click 302,216\nstop", false, false),
        ("duplicate", "click 250,216\nstop", false, false),
        ("listed", "click @e36\nstop", false, true),
        ("absent-only", "click @e99\nclick 250,216", false, false),
        ("absent-id", "click @e99\nclick 250,216\nstop", false, false),
        ("lost-id", "click @e3\nclick 250,216\nhangup", false, false),
        (
            "absent-name",
            "click @Missing\nclick 250,216\nstop",
            false,
            false,
        ),
        ("outside-id", "click @e37\nstop", false, false),
        ("outside-label", "click @Field37\nstop", false, false),
        ("outside-point", "click 740,216\nstop", false, false),
        ("resume-text", queued, false, false),
        ("resume-vision", queued, true, true),
        ("missing-receipt", queued, true, false),
    ] {
        let mut observation = sample.clone();
        if matches!(case, "no-controls" | "canvas") {
            observation.ax_elements.clear();
        }
        if case == "disabled" {
            observation.ax_elements[0].is_enabled = false;
        }
        if case == "listed" || case.starts_with("outside-") {
            let template = &sample.ax_elements[0];
            observation.ax_elements = (1..=37)
                .map(|i| {
                    let mut el = template.clone();
                    el.id = format!("e{i}");
                    el.label = format!("Field{i}");
                    el.native_hash = format!("card{i}");
                    el.rect_px.x = 20 * i - 5;
                    el.rect_px.width = 10;
                    el.norm_center = (i * 20, 216);
                    el
                })
                .collect();
        }
        if case == "duplicate" {
            let mut other = observation.ax_elements[0].clone();
            other.id = "e5".into();
            other.native_hash.push_str("-two");
            observation.ax_elements.push(other);
        }
        if case == "container" {
            observation.ax_elements[0].role = "AXGroup".into();
        }
        let fixture = Arc::new(Fixture {
            case,
            planned: AtomicBool::new(false),
            observation,
            script,
            zoom: matches!(case, "zoom" | "recursive"),
            delivered,
            dispatched: Mutex::default(),
        });
        let db = MissionDatabase::open_in_memory().unwrap();
        let resume = script == queued;
        let budget = if resume { 1 } else { 8 };
        db.create_mission(case, "Inspect a draft", "Mail", "drive", budget, 120)
            .unwrap();
        let engine = MissionEngine {
            db: db.clone(),
            env: fixture.clone(),
            planner: fixture.clone(),
            system1: Arc::new(FastLocalSystemOne::default()),
        };
        let run = || {
            engine.execute_mission_loop(case, OperatingMode::Drive, MissionControlFlags::default())
        };
        let mut snap = run().await.unwrap();
        if resume {
            assert_eq!(snap.status, MissionStatus::Paused, "{case}");
            let state = db.load_queue_state(case).unwrap();
            assert_eq!(state.queue.front().unwrap(), "click 800,800");
            if case == "missing-receipt" {
                let mut old = serde_json::to_value(state.batch_binding.unwrap()).unwrap();
                old.as_object_mut()
                    .unwrap()
                    .remove("planner_received_image");
                db.conn
                    .lock()
                    .execute(
                        "UPDATE missions SET batch_binding_json = ?1 WHERE id = ?2",
                        params![old.to_string(), case],
                    )
                    .unwrap();
            }
            snap = run().await.unwrap();
        }
        let sent = fixture.dispatched.lock();
        if matches!(
            case,
            "recursive" | "invalid-zoom" | "absent-id" | "lost-id" | "absent-name"
        ) {
            assert_eq!(snap.system2_batches, 1 + u32::from(fixture.zoom), "{case}");
            assert_eq!(sent.as_slice(), [script.lines().last().unwrap()], "{case}");
            assert_eq!(
                snap.status,
                MissionStatus::Stopped,
                "{case}: {:?}",
                snap.pause_reason
            );
            let state = db.load_queue_state(case).unwrap();
            assert!(state.active_roi.is_none() && state.batch_binding.is_none());
            assert!(state.queue.is_empty(), "{case}");
        } else if allow {
            assert_eq!(
                snap.status,
                MissionStatus::Stopped,
                "{case}: {:?}",
                snap.pause_reason
            );
            let point = script.lines().nth(usize::from(resume)).unwrap();
            assert_eq!(sent.as_slice(), [point, "stop"], "{case}");
        } else {
            assert!(sent.is_empty(), "{case}: {sent:?}");
            assert_eq!(snap.status, MissionStatus::PausedHumanGate, "{case}");
            assert!(snap.pause_reason.unwrap().contains("Low target confidence"));
            let state = db.load_queue_state(case).unwrap();
            assert!(!state.claim_submission_used && !state.unclaimed_submission_used);
            assert!(!state.batch_binding.unwrap().in_flight_step);
        }
    }
}

#[tokio::test]
async fn drained_batch_uses_the_next_verified_planner_read_once() {
    use std::sync::atomic::AtomicUsize;

    struct Fixture {
        case: &'static str,
        mail: SafetyAndFenceTestEnv,
        flags: MissionControlFlags,
        reads: AtomicUsize,
        clicks_at: Mutex<Vec<usize>>,
        plans: Mutex<Vec<(usize, bool, bool)>>,
    }

    #[async_trait]
    impl MissionEnvironment for Fixture {
        async fn observe(
            &self,
            scope: &str,
            roi: Option<QuadrantRoi>,
        ) -> Result<MissionObservation, String> {
            let n = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
            let mut obs = self.mail.observe(scope, roi).await?;
            match self.case {
                "changed" if n >= 3 => obs.ax_digest_sha256 = "changed".into(),
                "poll" if n >= 4 => obs.ax_digest_sha256 = "changed".into(),
                "pixels" if n >= 3 => obs.dhash64 ^= 1,
                "window" if n >= 3 => obs.window_title = "Draft".into(),
                "rebound" | "queued-edit" => {
                    obs.pinned_bound = Some(BoundProcessIdentity {
                        pid: 101,
                        start_time_ticks: if n < 3 { 50_001 } else { 60_002 },
                        app_name: "Mail".into(),
                        bundle_or_exe: "Mail".into(),
                    });
                }
                "secure" if n == 3 => obs.secure_input_active = true,
                "retry" if n == 3 => return Err("Target process exited or PID reused".into()),
                _ => {}
            }
            Ok(obs)
        }

        async fn activate_app(&self, _: &str, _: OperatingMode) -> Result<(), String> {
            panic!("unexpected activation")
        }

        async fn wait_for_settle(&self, _: &str, _: u64) -> Result<u64, String> {
            assert_eq!(self.case, "poll");
            Ok(5)
        }

        async fn execute_dsl(
            &self,
            script: &str,
            _: OperatingMode,
            _: &str,
            _: Option<&BoundProcessIdentity>,
            _: &[AxElement],
            _: &[SystemOneSafetyScore],
            _: bool,
            _: u64,
        ) -> Result<String, String> {
            if script.trim() != "stop" {
                assert!(script.starts_with("click "));
                self.clicks_at
                    .lock()
                    .push(self.reads.load(Ordering::SeqCst));
                if self.case == "stop" {
                    self.flags.request_stop();
                }
            }
            Ok("ok".into())
        }
    }

    #[async_trait]
    impl SystemTwoPlanner for Fixture {
        async fn plan_next_batch(
            &self,
            _: &str,
            _: &MissionStatusSnapshot,
            obs: &MissionObservation,
            feedback: Option<&str>,
        ) -> Result<PlannerBatchOutput, String> {
            let mut plans = self.plans.lock();
            let feedback = feedback.unwrap_or_default();
            plans.push((
                self.reads.load(Ordering::SeqCst),
                feedback.contains("[STATE UNCHANGED]"),
                obs.ax_digest_sha256 == "changed",
            ));
            if self.case == "retry" && plans.len() == 2 {
                assert!(feedback.contains("[WINDOW CHANGED REPLAN]"));
            }
            if self.case == "queued-edit" && plans.len() == 2 {
                assert!(feedback.contains("[TARGET DRIFT REPLAN]"));
                assert!(!feedback.contains("QueuedMarker"));
            }
            let script = match (plans.len(), self.case) {
                (1, "queued-edit") => "click @e3\ntype QueuedMarker",
                (1, "queued") => "click @e3\nstop",
                (1, _) => "click @e3",
                (2, "poll") => "wait_settle 500",
                _ => "stop",
            };
            Ok(parse_planner_batch_reply(
                script,
                "Local".into(),
                "Test".into(),
            ))
        }
    }

    use MissionStatus::{Paused, PausedHumanGate, Stopped};
    for (case, status, reads) in [
        ("same", Stopped, 3),
        ("changed", Stopped, 3),
        ("pixels", Stopped, 3),
        ("window", Stopped, 3),
        ("rebound", Stopped, 3),
        ("queued-edit", Stopped, 4),
        ("poll", Stopped, 5),
        ("retry", Stopped, 4),
        ("secure", PausedHumanGate, 3),
        ("stop", Stopped, 2),
        ("queued", Stopped, 2),
        ("budget", Paused, 2),
    ] {
        let db = MissionDatabase::open_in_memory().unwrap();
        let budget = if case == "budget" { 1 } else { 10 };
        let (mode, name) = if case == "retry" {
            (OperatingMode::Drive, "drive")
        } else {
            (OperatingMode::Background, "background")
        };
        db.create_mission(case, "Inspect a draft", "Whole screen", name, budget, 120)
            .unwrap();
        let fixture = Arc::new(Fixture {
            case,
            mail: SafetyAndFenceTestEnv {
                gen_valid: AtomicBool::new(true),
                delivery_error: None,
                dispatched: Mutex::default(),
                activated: Mutex::default(),
            },
            flags: MissionControlFlags::default(),
            reads: AtomicUsize::new(0),
            clicks_at: Mutex::default(),
            plans: Mutex::default(),
        });
        let engine = MissionEngine {
            db,
            env: fixture.clone(),
            planner: fixture.clone(),
            system1: Arc::new(FastLocalSystemOne::default()),
        };
        let snap = engine
            .execute_mission_loop(case, mode, fixture.flags.clone())
            .await
            .unwrap();
        assert_eq!(snap.status, status, "{case}: {}", snap.latest_action);
        assert_eq!(
            snap.step_count,
            if case == "poll" { 2 } else { 1 },
            "{case}"
        );
        assert_eq!(fixture.clicks_at.lock().as_slice(), &[2], "{case}");
        assert_eq!(fixture.reads.load(Ordering::SeqCst), reads, "{case}");
        // Each tuple records the read index, unchanged feedback and changed AX digest.
        let mut expected = vec![(1, false, false)];
        match case {
            "stop" | "queued" | "secure" | "budget" => {}
            "poll" => expected.extend([(3, true, false), (5, false, true)]),
            "retry" | "queued-edit" => expected.push((4, false, false)),
            _ => expected.push((3, case == "same", case == "changed")),
        }
        assert_eq!(*fixture.plans.lock(), expected, "{case}");
    }
}

#[tokio::test]
async fn text_and_paste_receipts_and_replans_omit_arguments() {
    struct ReceiptPlanner {
        directive: &'static str,
        receipt: Option<&'static str>,
    }

    #[async_trait]
    impl SystemTwoPlanner for ReceiptPlanner {
        async fn plan_next_batch(
            &self,
            goal: &str,
            snap: &MissionStatusSnapshot,
            obs: &MissionObservation,
            feedback: Option<&str>,
        ) -> Result<PlannerBatchOutput, String> {
            let script = if snap.system2_batches == 0 {
                self.directive
            } else {
                let (prompt, _) =
                    LiveSystemTwoPlanner::format_mission_prompts(goal, snap, obs, None, feedback);
                if let Some(receipt) = self.receipt {
                    assert_eq!(snap.latest_action, receipt);
                    assert!(prompt.contains(receipt));
                    assert!(prompt.contains("[STATE UNCHANGED]"));
                } else {
                    assert!(prompt.contains("[ACTION ERROR]"));
                }
                assert!(!prompt.contains("ReceiptMarker"));
                "stop"
            };
            Ok(parse_planner_batch_reply(
                script,
                "Local".into(),
                "Test".into(),
            ))
        }
    }

    for (directive, receipt, unverified) in [
        ("TeXt \"ReceiptMarker\"", Some("Executed text"), false),
        ("type ReceiptMarker", Some("Executed type"), false),
        ("type ReceiptMarker", None, false),
        (
            "PASTE_TSV \"Cell\\tReceiptMarker\"",
            Some("Sent a paste shortcut. Insertion unverified."),
            true,
        ),
    ] {
        let db = MissionDatabase::open_in_memory().unwrap();
        db.create_mission(
            "receipt",
            "Edit a note",
            "Whole screen",
            "background",
            8,
            120,
        )
        .unwrap();
        let env = Arc::new(SafetyAndFenceTestEnv {
            gen_valid: AtomicBool::new(true),
            delivery_error: receipt.is_none().then(|| SimulatedFailure {
                message: "HALTED:Malformed arguments".into(),
                paste_posted: None,
            }),
            dispatched: Mutex::default(),
            activated: Mutex::default(),
        });
        let engine = MissionEngine {
            db,
            env: env.clone(),
            planner: Arc::new(ReceiptPlanner { directive, receipt }),
            system1: Arc::new(FastLocalSystemOne::default()),
        };
        let snap = engine
            .execute_mission_loop(
                "receipt",
                OperatingMode::Background,
                MissionControlFlags::default(),
            )
            .await
            .unwrap();
        assert_eq!(snap.status, MissionStatus::Stopped);
        assert_eq!(snap.system2_batches, 2);
        assert_eq!(snap.step_count, u32::from(receipt.is_some()));
        assert_eq!(snap.paste_unverified, unverified);
        assert!(env.dispatched.lock()[0].contains("ReceiptMarker"));
        if let Some(expected) = receipt {
            assert!(
                snap.recent_events
                    .iter()
                    .any(|e| e.action_summary == expected)
            );
        }
        assert!(
            snap.recent_events
                .iter()
                .all(|e| !e.action_summary.contains("ReceiptMarker"))
        );
    }
}

#[tokio::test]
async fn zoomed_plan_uses_full_coordinates_on_first_text_fallback() {
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use std::sync::atomic::AtomicUsize;

    let lists = Arc::new(AtomicUsize::new(0));
    let probes = lists.clone();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let posts = requests.clone();
    let app = Router::new()
        .route(
            "/v1/models",
            get(move || async move {
                probes.fetch_add(1, Ordering::SeqCst);
                Json(json!({"data": [{"id": "fixture"}]}))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                let mut log = posts.lock();
                let reject = log.is_empty() && body["messages"][1]["content"].is_array();
                log.push(body);
                if reject {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": {"message": "Unsupported image input"}})),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({"choices": [{"message": {"content": "stop"}}]})),
                )
            }),
        );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let (_scratch, path) = test_scratch_sqlite("zoom-plan");
    let path = path.with_extension("prefs.json");
    let creds = StoredCredentials {
        selected_envelope: Some("local".into()),
        local_server_url: url.clone(),
        local_model: Some("fixture".into()),
        ..Default::default()
    };
    std::fs::write(&path, serde_json::to_vec(&creds).unwrap()).unwrap();
    assert_eq!(load_credentials(&path).local_server_url, url);
    let planner = LiveSystemTwoPlanner::new(path);
    let db = MissionDatabase::open_in_memory().unwrap();
    let goal = "Inspect a draft";
    let snap = db
        .create_mission("zoom", goal, "Mail", "background", 10, 120)
        .unwrap();
    let fixture = SafetyAndFenceTestEnv {
        gen_valid: AtomicBool::new(true),
        delivery_error: None,
        dispatched: Mutex::default(),
        activated: Mutex::default(),
    };
    let mut obs = fixture.observe("Mail", None).await.unwrap();
    obs.frame_jpeg = Some(vec![0; 300]);
    // Offset the window in both axes. The model sees either the window or
    // a crop within it, never the original full-display coordinates.
    obs.display_dims = (2000, 2000);
    obs.frame_dims = (1000, 1000);
    obs.window_capture_rect = Some(RectPx {
        x: 500,
        y: 400,
        width: 1000,
        height: 1000,
    });
    obs.ax_elements[0].label = "Inside".into();
    obs.ax_elements[0].norm_center = (400, 375);
    obs.ax_elements[1].label = "Outside".into();
    obs.ax_elements[1].norm_center = (650, 600);
    obs.ax_elements[2].label = "Private".into();
    obs.ax_elements[2].norm_center = (400, 375);
    obs.ax_elements[2].is_password = true;
    for el in &mut obs.ax_elements {
        el.rect_px = RectPx {
            x: el.norm_center.0 * 2 - 5,
            y: el.norm_center.1 * 2 - 5,
            width: 10,
            height: 10,
        };
    }
    let roi = QuadrantRoi {
        zoom_factor: 4,
        crop_px: RectPx {
            x: 250,
            y: 250,
            width: 250,
            height: 250,
        },
    };

    // The next turn accepts the image. A prior refusal must not disable vision.
    for (turn, feedback, vision) in [(1, "first", false), (2, "next", true)] {
        let plan = planner
            .plan_next_batch_with_roi(goal, &snap, &obs, Some(&roi), Some(feedback))
            .await
            .unwrap();
        assert_eq!(plan.delivered_vision_image, vision);
        assert_eq!(plan.directives, ["stop"]);
        assert_eq!(plan.model_used, "fixture");
        let log = requests.lock();
        assert_eq!(log.len(), turn + 1, "one successful plan per turn");
        assert_eq!(lists.load(Ordering::SeqCst), turn);
        let image = &log[if vision { 2 } else { 0 }];
        assert_eq!(image["model"], "fixture");
        let content = &image["messages"][1]["content"];
        assert_eq!(content[1]["type"], "image_url");
        let cropped = content[0]["text"].as_str().unwrap();
        assert!(cropped.contains(&format!("Observation Feedback: {feedback}")));
        assert!(cropped.contains("center=(500,500)"));
        assert!(
            !cropped.contains("NOT y=500") && !cropped.contains("1000x1000 px"),
            "Do not describe the original frame as the attached crop"
        );
        assert!(cropped.contains("\"Inside\" at 200,400"));
        assert!(!cropped.contains("Outside") && !cropped.contains("Private"));
        if !vision {
            let full = log[1]["messages"][1]["content"].as_str().unwrap();
            assert!(full.contains("\"Inside\" at 300,350"));
            assert!(full.contains("\"Outside\" at 800,800"));
            assert!(!full.contains("200,400") && !full.contains("Private"));
            let prefix = "Live Accessibility Controls:";
            assert_eq!(full.split(prefix).next(), cropped.split(prefix).next());
            let mut expected = image.clone();
            expected["messages"][1]["content"] = json!(full);
            assert_eq!(log[1], expected);
        }
    }
    server.abort();

    // A projected view can have no usable controls even if the uncropped
    // observation contains password fields or controls outside the crop.
    obs.ax_elements.remove(0);
    let (window, cropped) =
        LiveSystemTwoPlanner::format_mission_prompts(goal, &snap, &obs, Some(&roi), None);
    assert!(window.contains("Outside") && !window.contains("Private"));
    let cropped = cropped.unwrap();
    assert!(!cropped.contains("Outside") && !cropped.contains("Private"));
    assert!(!cropped.contains("Live Accessibility Controls:") && cropped.contains("ax_count=0"));

    obs.frame_jpeg = None;
    obs.ax_elements.clear();
    let (plain, projected) =
        LiveSystemTwoPlanner::format_mission_prompts(goal, &snap, &obs, None, None);
    assert!(projected.is_none());
    assert!(plain.contains("ax_count=0") && plain.contains("human.gate"));
    assert!(
        !plain.contains("This screenshot is") && !plain.contains("Live Accessibility Controls:")
    );
}

#[tokio::test]
async fn prompt_excludes_centers_outside_the_captured_window_or_crop() {
    let fixture = SafetyAndFenceTestEnv {
        gen_valid: AtomicBool::new(true),
        delivery_error: None,
        dispatched: Mutex::default(),
        activated: Mutex::default(),
    };
    let mut obs = fixture.observe("Mail", None).await.unwrap();
    obs.ax_elements.truncate(1);
    obs.display_dims = (1000, 1000);
    obs.frame_dims = (800, 800);
    let crop = QuadrantRoi {
        zoom_factor: 4,
        crop_px: RectPx {
            x: 0,
            y: 0,
            width: 200,
            height: 200,
        },
    };
    // A center outside the view used to be clamped to its edge. Even a
    // one-pixel overlap does not establish that the center is visible.
    for (left, top, x, y, in_window, in_crop) in [
        (200, 100, 100, 150, false, false),
        (200, 100, 199, 150, false, false),
        (200, 100, 200, 100, true, true),
        (200, 100, 299, 199, true, true),
        (200, 100, 300, 150, true, false),
        (200, 100, 250, 200, true, false),
        (200, 100, 599, 499, true, false),
        (200, 100, 600, 150, false, false),
        (200, 100, 250, 500, false, false),
        (0, 0, -1, 35, false, false),
        (-10, -10, -1, 25, false, false),
        (700, 700, 1000, 880, false, false),
        (700, 700, 880, 1000, false, false),
    ] {
        obs.window_capture_rect = Some(RectPx {
            x: left,
            y: top,
            width: 400,
            height: 400,
        });
        let el = &mut obs.ax_elements[0];
        el.label = "Marker".into();
        el.rect_px = RectPx {
            x: x - 5,
            y: y - 5,
            width: 10,
            height: 10,
        };
        el.norm_center = (x.clamp(0, 1000), y.clamp(0, 1000));
        for (roi, expected) in [(None, in_window), (Some(&crop), in_crop)] {
            let context = LiveSystemTwoPlanner::append_controls(String::new(), &obs, roi);
            assert_eq!(
                context.contains("Marker"),
                expected,
                "point {x},{y}, crop {}",
                roi.is_some()
            );
            assert_eq!(context.contains("ax_count=0"), !expected);
        }
    }
    obs.window_capture_rect = None;
    obs.ax_elements[0].rect_px = RectPx {
        x: 5,
        y: 5,
        width: 0,
        height: 5,
    };
    assert!(!LiveSystemTwoPlanner::append_controls(String::new(), &obs, None).contains("Marker"));
}
