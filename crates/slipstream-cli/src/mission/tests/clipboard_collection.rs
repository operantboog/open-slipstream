use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Confirmed,
    UnrelatedWrite,
    CancelBeforeRead,
    CancelAfterRead,
    NewOwner,
    Unchanged,
    ExtraChange,
    Unavailable,
    FailedKey,
    Resume,
    CopyOnly,
    CollectOnly,
}

struct CopyEnv {
    case: Case,
    db: MissionDatabase,
    canceled: AtomicBool,
    ui: SafetyAndFenceTestEnv,
    generations: Mutex<Vec<Option<i64>>>,
    reads: Mutex<Vec<i64>>,
}

#[async_trait]
impl MissionEnvironment for CopyEnv {
    fn current_cancel_epoch(&self) -> u64 {
        u64::from(self.canceled.load(Ordering::SeqCst))
    }

    async fn observe(
        &self,
        scope: &str,
        roi: Option<QuadrantRoi>,
    ) -> Result<MissionObservation, String> {
        let mut obs = self.ui.observe(scope, roi).await?;
        obs.pinned_bound = Some(BoundProcessIdentity {
            pid: 101,
            start_time_ticks: 801,
            app_name: obs.active_app.clone(),
            bundle_or_exe: "test.mail".into(),
        });
        Ok(obs)
    }

    async fn clipboard_generation(&self) -> Option<i64> {
        let dispatched = !self.ui.dispatched.lock().is_empty();
        let value = match self.case {
            Case::CollectOnly | Case::CopyOnly => panic!("unpaired clipboard access"),
            Case::Unavailable => None,
            _ if !dispatched => Some(40),
            Case::Unchanged => Some(40),
            Case::ExtraChange => Some(42),
            _ => Some(41),
        };
        let mut calls = self.generations.lock();
        calls.push(value);
        match (self.case, calls.len()) {
            (Case::CancelBeforeRead, 3) | (Case::CancelAfterRead, 4) => {
                self.canceled.store(true, Ordering::SeqCst);
            }
            (Case::NewOwner, 3) => {
                self.db.allocate_and_claim_worker_ownership("copy").unwrap();
            }
            _ => {}
        }
        value
    }

    async fn copy_contents(
        &self,
        generation: i64,
        owner: &BoundProcessIdentity,
        epoch: u64,
        expires: Instant,
    ) -> Option<(String, String)> {
        assert_eq!((owner.pid, owner.start_time_ticks), (101, 801));
        assert_eq!(epoch, self.current_cancel_epoch());
        assert!(Instant::now() < expires);
        assert!(matches!(
            self.case,
            Case::Confirmed | Case::UnrelatedWrite | Case::CancelAfterRead
        ));
        self.reads.lock().push(generation);
        let selected = "  2026-12-22 café\n";
        // One generation change may be a foreground copy that occurred
        // while the background app ignored the shortcut.
        let actual = if self.case == Case::UnrelatedWrite {
            "unrelated"
        } else {
            selected
        };
        Some((selected.into(), actual.into()))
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
        let key = script.trim();
        assert!(matches!(key, "hotkey cmd+c" | "stop"), "unexpected {key}");
        self.ui.dispatched.lock().push(key.into());
        if key == "hotkey cmd+c" && self.case == Case::FailedKey {
            return Err("HALTED:copy rejected".into());
        }
        Ok("ok".into())
    }

    async fn activate_app(&self, _: &str, _: OperatingMode) -> Result<(), String> {
        panic!("unexpected app activation")
    }

    async fn wait_for_settle(&self, _: &str, _: u64) -> Result<u64, String> {
        Ok(1)
    }
}

#[tokio::test]
async fn only_a_fresh_explicit_copy_can_create_a_note_and_receipt_once() {
    use Case::*;
    for case in [
        Confirmed,
        UnrelatedWrite,
        CancelBeforeRead,
        CancelAfterRead,
        NewOwner,
        Unchanged,
        ExtraChange,
        Unavailable,
        FailedKey,
        Resume,
        CopyOnly,
        CollectOnly,
    ] {
        let db = MissionDatabase::open_in_memory().unwrap();
        let id = "copy";
        let budget = if case == Resume { 1 } else { 10 };
        db.create_mission(id, "Inspect a draft", "Mail", "background", budget, 120)
            .unwrap();
        let env = Arc::new(CopyEnv {
            case,
            db: db.clone(),
            canceled: AtomicBool::new(false),
            ui: SafetyAndFenceTestEnv {
                gen_valid: AtomicBool::new(true),
                delivery_error: None,
                dispatched: Mutex::new(Vec::new()),
                activated: Mutex::new(Vec::new()),
            },
            generations: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
        });
        // The second collect cannot reuse a successful ticket. Any unconfirmed
        // collect must discard the dependent paste while retaining Stop.
        let script = match case {
            CopyOnly => "hotkey cmd+c\nstop",
            CollectOnly => "clipboard.collect\nhotkey cmd+v\nstop",
            Confirmed => "hotkey cmd+c\nclipboard.collect\nclipboard.collect\nhotkey cmd+v\nstop",
            _ => "hotkey cmd+c\nclipboard.collect\nhotkey cmd+v\nstop",
        };
        let engine = MissionEngine {
            db: db.clone(),
            env: env.clone(),
            planner: Arc::new(StaticBatchPlanner {
                script: script.into(),
                invalidate_gen_during_plan: None,
            }),
            system1: Arc::new(FastLocalSystemOne::default()),
        };
        let run = || {
            engine.execute_mission_loop_bound(
                id,
                OperatingMode::Background,
                MissionControlFlags::default(),
                1,
                db.allocate_and_claim_worker_ownership(id).unwrap(),
            )
        };
        let mut snap = run().await.unwrap();
        if case == Resume {
            assert_eq!(snap.status, MissionStatus::Paused);
            let saved = db.load_queue_state(id).unwrap();
            assert!(saved.batch_binding.is_some());
            assert_eq!(saved.queue.front().unwrap(), "clipboard.collect");
            snap = run().await.unwrap();
        }
        let (status, keys): (_, &[&str]) = match case {
            FailedKey => (MissionStatus::Paused, &["hotkey cmd+c"]),
            CollectOnly | Unavailable => (MissionStatus::Stopped, &["stop"]),
            NewOwner => (MissionStatus::Running, &["hotkey cmd+c"]),
            _ => (MissionStatus::Stopped, &["hotkey cmd+c", "stop"]),
        };
        assert_eq!(snap.status, status, "{case:?}: {}", snap.latest_action);
        assert_eq!(snap.system2_batches, 1, "{case:?}");
        assert_eq!(env.ui.dispatched.lock().as_slice(), keys, "{case:?}");
        let generations = env.generations.lock();
        match case {
            CopyOnly | CollectOnly => assert!(generations.is_empty()),
            Unavailable => assert_eq!(*generations, [None]),
            FailedKey => assert_eq!(*generations, [Some(40)]),
            Unchanged => {
                assert!(generations.len() > 1 && generations.iter().all(|n| *n == Some(40)))
            }
            ExtraChange => assert_eq!(*generations, [Some(40), Some(42)]),
            Resume => assert_eq!(*generations, [Some(40), Some(41)]),
            CancelBeforeRead | NewOwner | UnrelatedWrite => {
                assert_eq!(*generations, [Some(40), Some(41), Some(41)])
            }
            Confirmed | CancelAfterRead => {
                assert_eq!(*generations, [Some(40), Some(41), Some(41), Some(41)])
            }
        }
        let rel = db.load_reliability_state(id).unwrap();
        let receipts: Vec<_> = rel
            .evidence_log
            .iter()
            .filter(|ev| ev.kind == EvidenceKind::ClipboardCollect)
            .collect();
        if case == Confirmed {
            assert_eq!(*env.reads.lock(), [41]);
            assert_eq!(snap.scratchpad_notes, ["CLIPBOARD: 2026-12-22 café"]);
            assert_eq!(receipts.len(), 1);
            assert_eq!(receipts[0].byte_count, Some("2026-12-22 café".len()));
            assert_eq!(receipts[0].observed_dates_ymd, ["2026-12-22"]);
            assert!(receipts[0].eligible_for_citation);
        } else {
            let reads = env.reads.lock();
            if matches!(case, UnrelatedWrite | CancelAfterRead) {
                assert_eq!(*reads, [41]);
            } else {
                assert!(reads.is_empty(), "{case:?}");
            }
            assert!(snap.scratchpad_notes.is_empty(), "{case:?}");
            assert!(receipts.is_empty(), "{case:?}");
        }
    }
}
