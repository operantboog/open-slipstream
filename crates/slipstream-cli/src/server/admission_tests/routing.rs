//! Only simulated settings, an in-memory task store and loopback servers.
use super::*;
use serde_json::{Value, json};
use std::sync::atomic::AtomicUsize;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("slipstream-routing-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Fixture(dir)
    }

    fn state(&self) -> UiAppState {
        fixture_at(
            MissionDatabase::open_in_memory().unwrap(),
            self.0.join("selected.json"),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn backup_is_never_permission_to_dispatch_or_restore_a_retired_provider() {
    let tmp = Fixture::new();
    let st = tmp.state();
    let path = &st.secrets_path;
    let before = mutate_credentials_preserving_keys(path, None, |c| {
        c.selected_envelope = Some("cloud".into());
        c.api_keys.insert("openai".into(), "fixture".into());
    })
    .unwrap()
    .settings_revision();
    let original = settings_for_request(path, Some(before)).unwrap();
    let after = mutate_credentials_preserving_keys(path, Some(before), |c| {
        c.selected_envelope = Some("local".into());
    })
    .unwrap()
    .settings_revision();
    assert_ne!(before, after);
    let backup = path.with_extension("json.bak");
    let bytes = std::fs::read(&backup).unwrap();
    for missing in [false, true] {
        if missing {
            std::fs::remove_file(path).unwrap();
        } else {
            std::fs::write(path, b"{").unwrap();
        }
        for receipt in [None, Some(before), Some(after)] {
            assert!(
                settings_for_request(path, receipt).is_err(),
                "old settings used for dispatch"
            );
            assert!(
                mutate_credentials_preserving_keys(path, receipt, |p| p.system1_enabled = false)
                    .is_err(),
                "unreadable primary was replaced by a settings update"
            );
            assert!(remove_provider_api_key(path, receipt, "openai").is_err());
        }
        assert!(original.saved_route.as_ref().unwrap().check().is_err());
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        assert_eq!(path.exists(), !missing);
    }
}

#[test]
fn late_settings_conflict_preserves_the_thread_and_requires_reselection() {
    let body = command_error_body(SETTINGS_CHANGED, &[]);
    assert_eq!(body["settings_changed"], true);
    assert_eq!(body["thread"], json!([]));
    assert!(
        command_error_body("A window changed.", &[])
            .get("settings_changed")
            .is_none()
    );
}

#[tokio::test]
async fn stale_probe_reply_cannot_verify_a_replacement_with_the_same_address() {
    for decision in [false, true] {
        for change in [false, true] {
            let tmp = Fixture::new();
            let st = tmp.state();
            let path = st.secrets_path.clone();
            let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", sock.local_addr().unwrap());
            let chosen = mutate_credentials_preserving_keys(&path, None, |p| {
                p.remote_server_url = url.clone();
                p.remote_model = Some("fixture".into());
                p.selected_envelope = Some("remote".into());
                p.remote_bearer_token = Some("first".into());
                p.system1_mode = "api".into();
                p.system1_enabled = true;
                p.system1_base_url = url;
                p.system1_model = "fixture".into();
                p.system1_api_key = Some("first".into());
            })
            .unwrap();
            let revision = chosen.settings_revision();
            let requests = Arc::new(AtomicUsize::new(0));
            let received = requests.clone();
            let app=Router::new().route("/v1/chat/completions",post(move || {
                received.fetch_add(1,Ordering::SeqCst);
                // Perform the edit strictly between receiving and replying.
                if change {
                    mutate_credentials_preserving_keys(&path,Some(revision),|c|{
                        if decision { c.system1_api_key=Some("second".into()); }
                        else { c.remote_bearer_token=Some("second".into()); }
                    }).unwrap();
                }
                async move {
                    let answer=if decision {
                        json!({"answers":{"probe_route":{"choice":"list_open_apps","probability":0.97,"abstain":false}}}).to_string()
                    } else {"OK".to_string()};
                    Json(json!({"model":"fixture","choices":[{"message":{"content":answer}}]}))
                }
            }));
            let server = tokio::spawn(async move { axum::serve(sock, app).await.unwrap() });
            let req: TestConnectionReq =
                serde_json::from_value(json!({"settings_revision":revision})).unwrap();
            let resp = if decision {
                api_test_decision_model(State(st), Some(Json(req)))
                    .await
                    .into_response()
            } else {
                api_test_connection(State(st), Json(req))
                    .await
                    .into_response()
            };
            let status = resp.status();
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), 8192).await.unwrap(),
            )
            .unwrap();
            server.abort();
            assert_eq!(requests.load(Ordering::SeqCst), 1);
            assert_eq!(
                status,
                if change {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::OK
                },
                "decision={decision} change={change}"
            );
            if change {
                assert_eq!(body["settings_changed"], true);
                assert_ne!(body["ok"], true);
            } else {
                assert_eq!(body["ok"], true);
            }
        }
    }
}

#[tokio::test]
async fn interrupt_during_settings_lookup_blocks_resume_and_guidance() {
    for steer in [true, false] {
        let tmp = Fixture::new();
        let st = tmp.state();
        paused_task(&st, "a", "background");
        let selected = control_selection(&st.missions, || {
            // Exact interleaving while waiting for the model settings.
            st.mac_backend.signal_cancel_epoch_fast(true);
            checked_settings(&st, None)
        })
        .unwrap()
        .unwrap();
        if steer {
            assert!(
                st.missions
                    .steer_active_mission(selected, "test guidance")
                    .await
                    .is_err()
            );
        } else {
            assert!(st.missions.resume_selected(selected).await.is_err());
        }
        let snap = st.missions.current_status().unwrap().unwrap();
        assert_eq!(snap.status, MissionStatus::Paused);
        assert!(snap.scratchpad_notes.is_empty());
        assert!(!st.mac_backend.has_active_mission_hardware_fence());
    }
}

#[tokio::test]
async fn retry_never_replays_a_request_after_changing_models() {
    let tmp = Fixture::new();
    let st = tmp.state();
    let path = st.secrets_path.clone();
    let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", sock.local_addr().unwrap());
    let prefs = mutate_credentials_preserving_keys(&path, None, |p| {
        p.remote_server_url = url;
        p.remote_model = Some("fixture".into());
        p.selected_envelope = Some("remote".into());
        p.remote_bearer_token = Some("fixture".into());
    })
    .unwrap();
    let revision = prefs.settings_revision();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
            if first {
                mutate_credentials_preserving_keys(&path, Some(revision), |c| {
                    c.selected_envelope = Some("local".into());
                })
                .unwrap();
            }
            async move {
                if first {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"retry"})),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(json!({"model":"fixture","choices":[{"message":{"content":"OK"}}]})),
                    )
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(sock, app).await.unwrap() });
    let settings = settings_for_request(&st.secrets_path, Some(revision)).unwrap();
    let result = crate::agent::test_model_connection(&settings, None, None, None).await;
    server.abort();
    assert!(!result.ok);
    assert_eq!(result.message, SETTINGS_CHANGED);
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn held_decision_client_cannot_send_after_main_or_decision_changes() {
    use slipstream_decide::{DecisionObservation, QuestionKind, TypedQuestion};
    for main in [false, true] {
        let tmp = Fixture::new();
        let st = tmp.state();
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chosen = mutate_credentials_preserving_keys(&st.secrets_path, None, |p| {
            p.system1_enabled = true;
            p.system1_mode = "api".into();
            p.system1_base_url = format!("http://{}/v1", sock.local_addr().unwrap());
            p.system1_model = "fixture".into();
            p.system1_api_key = Some("fixture".into());
        })
        .unwrap();
        let snapshot = settings_for_request(&st.secrets_path, Some(chosen.receipt())).unwrap();
        let (decider, _) = st.sidecar.resolve_decider(&snapshot).await.unwrap();
        mutate_credentials_preserving_keys(&st.secrets_path, Some(snapshot.receipt()), |p| {
            if main {
                p.local_model = Some("new".into());
            } else {
                p.system1_enabled = false;
            }
        })
        .unwrap();
        let obs = DecisionObservation {
            utterance: "example".into(),
            is_partial_speech: false,
            active_app: None,
            open_windows: vec![],
            ax_candidates: vec![],
            frame_jpeg: None,
        };
        let q = [TypedQuestion {
            name: "route".into(),
            instructions: "choose".into(),
            kind: QuestionKind::Choice {
                options: vec!["a".into(), "b".into()],
            },
        }];
        tokio::select! {
            _=sock.accept()=>panic!("sent to the earlier decision model"),
            response=decider.decide(&obs,&q)=>assert!(response.unwrap_err().to_string().contains(SETTINGS_CHANGED)),
        }
    }
}

#[tokio::test]
async fn stale_catalog_probe_and_resume_are_rejected_before_access() {
    let tmp = Fixture::new();
    let st = tmp.state();
    paused_task(&st, "a", "background");
    let old = Uuid::new_v4();
    let catalog = api_provider_models(
        State(st.clone()),
        Query(BTreeMap::from([
            ("provider".to_string(), "local".to_string()),
            ("settings_revision".to_string(), old.to_string()),
        ])),
    )
    .await
    .into_response();
    assert_eq!(catalog.status(), StatusCode::CONFLICT);
    let req =
        serde_json::from_value(json!({"action":"resume","mission_id":"a","settings_revision":old}))
            .unwrap();
    let res = api_missions_control(State(st.clone()), Json(req))
        .await
        .into_response();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let req = serde_json::from_value(
        json!({"message":"example","mission_id":"a","settings_revision":old}),
    )
    .unwrap();
    let res = api_missions_steer(State(st.clone()), Json(req))
        .await
        .into_response();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let snap = st.missions.current_status().unwrap().unwrap();
    assert_eq!(snap.status, MissionStatus::Paused);
    assert!(snap.scratchpad_notes.is_empty());
}
