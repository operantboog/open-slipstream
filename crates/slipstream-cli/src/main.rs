mod agent;
mod arena;
mod bench;
mod credentials;
mod flashcua;
mod guards;
mod mission;
mod server;
mod system1_sidecar;

use clap::{Parser, Subcommand};
use slipstream_compat::SkydiveCompatProfile;
use slipstream_core::{
    BoundProcessIdentity, FakePlatformBackend, OperatingMode, Orchestrator, SovereigntyMode,
    builtin_caliber_catalog,
};
use slipstream_macos::MacOsBackend;
use slipstream_mcp::SlipstreamMcpServer;
use slipstream_providers::{
    builtin_local_model_packs, default_appdata_root, default_jevk5_model_path,
    discover_local_and_private_endpoints, find_codex_binary, find_llama_server_binary,
};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "slipstream",
    version,
    about = "Slipstream: native cross-platform voice and screen computer-use app"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the native Slipstream desktop app (Full Window, Floating Typing Bar, or Voice Pill)
    Desktop {
        /// Initial window mode: "full", "bar", or "pill"
        #[arg(long, default_value = "full")]
        mode: String,
        /// Quit any older running Slipstream.app instance first and relaunch detached
        #[arg(long, default_value_t = false)]
        relaunch: bool,
        /// Internal flag for detached background desktop supervisor
        #[arg(long, hide = true, default_value_t = false)]
        foreground_child: bool,
        /// Also allow Tailscale iPhone 18 Companion Remote connections on port 18420
        #[arg(long, default_value_t = false)]
        companion: bool,
    },
    /// Diagnose OS permissions, app data storage, local/remote endpoints, and auth keys
    Doctor {
        #[arg(long, default_value = "local-air-gap")]
        sovereignty: String,
        #[arg(long)]
        switchyard_url: Option<String>,
    },
    /// Run local component and scripted desktop checks
    Bench {
        #[arg(long, default_value = "parity-scorecard",
            value_parser = ["parity-scorecard", "autonomous-arena", "autonomous", "wp10", "all"])]
        suite: String,
        #[arg(long)]
        json: bool,
    },
    /// Headless loopback or Companion Remote daemon (used by Slipstream.app and iPhone 18 remote)
    Serve {
        #[arg(long, default_value_t = 18420)]
        port: u16,
        /// Bind 0.0.0.0 for Tailscale iPhone 18 Portrait Companion Remote (off by default: 127.0.0.1)
        #[arg(long, default_value_t = false)]
        companion: bool,
    },
    /// Execute a single command or newline-DSL burst through the 4-Gear Orchestrator
    Run {
        #[arg(long)]
        text: String,
        #[arg(long, default_value = "dry-run")]
        mode: String,
        #[arg(long, default_value_t = false)]
        live: bool,
        #[arg(long)]
        fake: bool,
    },
    /// List local model packs and example configurations with their trade-offs
    Models,
    /// Retired browser sign-in. Use ChatGPT via Codex in Models
    Auth {
        // Give callers of the old command the same guidance with or without a port.
        #[arg(long = "callback-port", hide = true)]
        _callback_port: Option<u16>,
    },
    /// Probe the active (or specified) main model or fast decision model connection and latency
    TestModel {
        #[arg(long)]
        envelope: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Test the System-1 fast decision model (local GGUF or Decision API) instead of the main model
        #[arg(long, conflicts_with_all = ["envelope", "provider", "model"])]
        decision: bool,
        #[arg(long)]
        json: bool,
    },
    /// Start the Model Context Protocol (MCP) stdio server in preview mode (dry-run and guide only)
    Mcp,
    /// Internal supervised macOS Accessibility worker (JSON-lines over stdio)
    #[command(hide = true)]
    AxWorker,
}

fn parse_sovereignty(s: &str) -> SovereigntyMode {
    match s.to_ascii_lowercase().as_str() {
        "private-self-hosted" | "private" | "switchyard" => SovereigntyMode::PrivateSelfHosted,
        "hybrid-split" | "hybrid" => SovereigntyMode::HybridSplit,
        "frontier-live" | "live" => SovereigntyMode::FrontierLive,
        _ => SovereigntyMode::LocalAirGap,
    }
}

fn parse_mode(s: &str) -> OperatingMode {
    match s.to_ascii_lowercase().as_str() {
        "guide" => OperatingMode::Guide,
        "background" => OperatingMode::Background,
        "drive" => OperatingMode::Drive,
        _ => OperatingMode::DryRun,
    }
}

fn locate_native_macos_binary() -> Option<PathBuf> {
    let appdata_bin = default_appdata_root()
        .join("Slipstream.app")
        .join("Contents")
        .join("MacOS")
        .join("Slipstream");
    if appdata_bin.exists() {
        return Some(appdata_bin);
    }
    let apps_bin = PathBuf::from("/Applications/Slipstream.app/Contents/MacOS/Slipstream");
    if apps_bin.exists() {
        return Some(apps_bin);
    }
    None
}

async fn launch_native_desktop(
    mode: &str,
    relaunch: bool,
    foreground_child: bool,
    companion: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(target_os = "macos"))]
    let _ = (relaunch, foreground_child);
    let normalized_mode = match mode {
        "bar" | "pill" => mode,
        _ => "full",
    };

    #[cfg(target_os = "macos")]
    if relaunch && !foreground_child {
        // Terminate older Slipstream UI window & engine cleanly
        let _ = tokio::process::Command::new("/usr/bin/pkill")
            .args(["-TERM", "-f", "Slipstream.app/Contents/MacOS"])
            .status()
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;

        // Spawn a detached child directly from this Terminal process (preserving Terminal's
        // already-granted macOS Accessibility & Screen Recording TCC attribution!)
        let self_exe = std::env::current_exe()?;
        let mut cmd = std::process::Command::new(self_exe);
        cmd.args(["desktop", "--mode", normalized_mode, "--foreground-child"]);
        if companion {
            cmd.arg("--companion");
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd.spawn()?;
        println!(
            "Relaunched Slipstream ({normalized_mode} mode) with live Accessibility trust and local Metal accelerator."
        );
        return Ok(());
    }

    let bind_port = if companion { 18420 } else { 0 };
    let (addr, listener) = server::bind_local_ui_server(bind_port, companion).await?;
    let port = addr.port();
    let target_url = format!("http://127.0.0.1:{port}/?native=1&mode={normalized_mode}");

    #[cfg(target_os = "macos")]
    {
        if let Some(native_bin) = locate_native_macos_binary() {
            println!("Launching native Slipstream desktop app ({normalized_mode} mode)...");
            let sidecar = system1_sidecar::SystemOneSidecar::new();
            let (router, shutdown_guard) = server::build_ui_router_and_guard(sidecar.clone());
            let server_task = tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });
            let mut child = tokio::process::Command::new(native_bin)
                .args(["--url", &target_url, "--mode", normalized_mode])
                .spawn()?;
            let _ = child.wait().await;
            // `P0-A`: Explicitly stop any active mission and release all held OS keys/mouse buttons
            // BEFORE aborting the local UI server task on desktop window exit!
            shutdown_guard.shutdown_and_release().await;
            server_task.abort();
            sidecar.stop().await;
            return Ok(());
        }
    }

    println!(
        "Native Slipstream.app binary not built yet; run `bash scripts/build-macos-app.sh` first."
    );
    println!("Listening on {target_url}");
    let sidecar = system1_sidecar::SystemOneSidecar::new();
    let (router, shutdown_guard) = server::build_ui_router_and_guard(sidecar.clone());
    let serve_res = axum::serve(listener, router)
        .with_graceful_shutdown(server::shutdown_signal())
        .await;
    shutdown_guard.shutdown_and_release().await;
    sidecar.stop().await;
    serve_res?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Desktop {
        mode: "full".into(),
        relaunch: false,
        foreground_child: false,
        companion: false,
    });

    // The supervised reader only handles synchronous stdin requests. Avoid
    // starting one idle runtime thread per CPU in that child process.
    let runtime = if matches!(command, Commands::AxWorker) {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    }
    .enable_all()
    .build()?;
    runtime.block_on(run_command(command))
}

async fn run_command(command: Commands) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Commands::Desktop {
            mode,
            relaunch,
            foreground_child,
            companion,
        } => {
            launch_native_desktop(&mode, relaunch, foreground_child, companion).await?;
        }
        Commands::Doctor {
            sovereignty,
            switchyard_url,
        } => {
            let sov = parse_sovereignty(&sovereignty);
            let appdata = default_appdata_root();
            let mac = MacOsBackend::new(false);
            let perm = mac.probe_permissions();
            let endpoints =
                discover_local_and_private_endpoints(sov, switchyard_url.as_deref()).await;
            let codex_bin = find_codex_binary();
            let creds = credentials::load_credentials(&credentials::default_secrets_file());
            let auth_status = credentials::build_public_status(
                &creds,
                perm.accessibility_trusted,
                perm.screen_capture_granted,
                None,
            );
            let jevk5_path = default_jevk5_model_path();
            let llama_bin = find_llama_server_binary();

            println!("Slipstream Doctor");
            println!("─────────────────");
            println!(
                "Sovereignty envelope : {:?} ({})",
                sov,
                sov.leaves_computer_badge(None)
            );
            println!("AppData storage root : {}", appdata.display());
            println!(
                "Native macOS app     : {}",
                locate_native_macos_binary()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Run `bash scripts/build-macos-app.sh`".into())
            );
            println!(
                "Primary display      : {}x{} (scale {:.1}x)",
                perm.primary_display.rect.width,
                perm.primary_display.rect.height,
                perm.primary_display.scale_factor_milli as f64 / 1000.0
            );
            println!(
                "Accessibility trust  : {}",
                if perm.accessibility_trusted {
                    "Granted"
                } else {
                    "Pending (System Settings -> Privacy & Security -> Accessibility)"
                }
            );
            println!(
                "Screen Recording     : {}",
                if perm.screen_capture_granted {
                    "Granted"
                } else {
                    "Pending (System Settings -> Privacy & Security -> Screen Recording)"
                }
            );
            println!(
                "OS Secure Input      : {}",
                if perm.secure_event_input_active {
                    "Active (typing blocked while password field focused)"
                } else {
                    "Clear"
                }
            );
            println!(
                "Codex CLI            : {}",
                if auth_status.codex_selected && codex_bin.is_some() {
                    "Selected for ChatGPT (account checked at request time)"
                } else if codex_bin.is_some() {
                    "Installed (account not checked)"
                } else {
                    "Not installed (optional)"
                }
            );
            let configured_keys: Vec<String> = auth_status
                .saved_keys
                .iter()
                .filter_map(|(k, v)| v.as_ref().map(|h| format!("{k} ({h})")))
                .collect();
            println!(
                "System-1 Accelerator : {}",
                if !creds.system1_enabled {
                    "Paused in settings".to_string()
                } else if jevk5_path.exists() && llama_bin.is_some() {
                    format!("Ready (JevK5-4B on Metal · {})", jevk5_path.display())
                } else {
                    "Not installed yet".to_string()
                }
            );
            println!(
                "Configured API keys  : {}",
                if configured_keys.is_empty() {
                    "none (Offline / Codex sign-in / Switchyard ready)".into()
                } else {
                    configured_keys.join(", ")
                }
            );
            println!("\nDiscovered Local & Private Endpoints:");
            for ep in endpoints {
                println!(
                    "  - {:<36} {:<10} {}",
                    ep.name,
                    if ep.reachable {
                        format!("{:.1} ms", ep.latency_ms.unwrap_or(0.0))
                    } else {
                        "offline".into()
                    },
                    ep.url
                );
            }
        }
        Commands::Bench { suite, json } => {
            let scorecard = match suite.as_str() {
                "autonomous-arena" | "autonomous" | "wp10" => {
                    arena::run_autonomous_arena_scorecard().await
                }
                "all" => {
                    let mut base = bench::run_parity_scorecard("parity-scorecard").await;
                    let auto = arena::run_autonomous_arena_scorecard().await;
                    base.suite = "all (parity-scorecard + autonomous-arena)".into();
                    base.scope = format!("{}. {}", base.scope, auto.scope);
                    base.checks.extend(auto.checks);
                    base.all_passed = base.checks.iter().all(|c| c.passed);
                    base
                }
                _ => bench::run_parity_scorecard(&suite).await,
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&scorecard)?);
            } else {
                bench::print_scorecard(&scorecard);
            }
            scorecard.ensure_passed()?;
        }
        Commands::Serve { port, companion } => {
            server::run_ui_server(port, companion).await?;
        }
        Commands::Run {
            text,
            mode,
            live,
            fake,
        } => {
            let op_mode = if live {
                parse_mode(&mode)
            } else {
                OperatingMode::DryRun
            };
            if fake {
                let backend = Arc::new(FakePlatformBackend::new());
                let orch = Orchestrator::new(backend, SkydiveCompatProfile::default());
                let dsl = if let Some(reflex_cmd) = orch.try_gear0_reflex(&text) {
                    format!("{reflex_cmd:?}")
                } else {
                    text.clone()
                };
                let bound = BoundProcessIdentity {
                    pid: 4242,
                    start_time_ticks: 99_001,
                    app_name: "Safari".into(),
                    bundle_or_exe: "com.apple.Safari".into(),
                };
                let rep = orch
                    .execute_streaming_dsl_burst(
                        orch.current_generation(),
                        if text.contains('\n')
                            || text.starts_with("click")
                            || text.starts_with("move")
                        {
                            &text
                        } else {
                            "click @e2\n"
                        },
                        op_mode,
                        if op_mode == OperatingMode::Background {
                            Some(&bound)
                        } else {
                            None
                        },
                        &[],
                    )
                    .await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "input": text,
                        "resolved_hint": dsl,
                        "report": rep
                    }))?
                );
            } else {
                let (rep, cleanup_warn) = execute_cli_macos_run(
                    &text,
                    op_mode,
                    live,
                    &mission::default_missions_db_path(),
                    None,
                )
                .await?;
                if let Some(ref warn) = cleanup_warn {
                    eprintln!("[slipstream] release warning: {warn}");
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "report": rep,
                        "release_warning": cleanup_warn,
                    }))?
                );
            }
        }
        Commands::Models => {
            println!(
                "Local model pack catalog (model directory {})",
                default_appdata_root().join("models").display()
            );
            for p in builtin_local_model_packs() {
                println!(
                    "  - {:<22} [{:<16}] {:>5} MB  {:10}  {}",
                    p.id, p.role, p.size_mb, p.license, p.hf_repo
                );
            }
            println!("\nExample model configurations");
            println!("Latency, throughput, accuracy and hourly cost are unmeasured.");
            for c in builtin_caliber_catalog() {
                println!("\n  {}", c.title);
                println!("    {}", c.stack_summary);
                println!("    {} {}", c.leaves_computer, c.footprint_label);
                println!("    {}", c.plain_tradeoff);
            }
        }
        Commands::Auth { .. } => {
            return Err("Browser sign-in was retired. Sign in to ChatGPT in Codex, then open Models in Slipstream and choose Use Codex.".into());
        }
        Commands::Mcp => {
            let backend = Arc::new(MacOsBackend::new(false));
            let server = SlipstreamMcpServer::new(backend);
            server.serve_preview_stdio().await?;
        }
        Commands::TestModel {
            envelope,
            provider,
            model,
            decision,
            json,
        } => {
            let fail_selection = |message: String| -> ! {
                if json {
                    println!("{}", serde_json::json!({"ok":false,"message":message}));
                } else {
                    eprintln!("{message}");
                }
                std::process::exit(1)
            };
            let creds =
                match credentials::settings_for_request(&credentials::default_secrets_file(), None)
                {
                    Ok(prefs) => prefs,
                    Err(e) => fail_selection(e),
                };
            if decision {
                let sidecar = system1_sidecar::SystemOneSidecar::new();
                let res = sidecar.test_connection(&creds).await;
                // An early process exit skips Drop. Reap only a server this
                // short-lived CLI probe started, never an attached instance.
                sidecar.stop().await;
                if let Err(e) = creds.check_receipt() {
                    fail_selection(e);
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                    if !res.ok {
                        std::process::exit(1);
                    }
                } else if res.ok {
                    println!(
                        "[PASS] decision {} ({} / {} @ {}): {}",
                        res.model, res.mode, res.dialect, res.endpoint, res.message
                    );
                } else {
                    eprintln!(
                        "[FAIL] decision {} ({} / {} @ {}): {}",
                        res.model, res.mode, res.dialect, res.endpoint, res.message
                    );
                    if let Some(hint) = res.hint {
                        eprintln!("Hint: {hint}");
                    }
                    std::process::exit(1);
                }
            } else {
                let res = agent::test_model_connection(
                    &creds,
                    envelope.as_deref(),
                    provider.as_deref(),
                    model.as_deref(),
                )
                .await;
                if let Err(e) = creds.check_receipt() {
                    fail_selection(e);
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                    if !res.ok {
                        std::process::exit(1);
                    }
                } else if res.ok {
                    println!(
                        "[PASS] {} ({} / {} @ {}): {}",
                        res.model, res.envelope, res.provider, res.endpoint, res.message
                    );
                } else {
                    eprintln!(
                        "[FAIL] {} ({} / {} @ {}): {}",
                        res.model, res.envelope, res.provider, res.endpoint, res.message
                    );
                    if let Some(hint) = res.hint {
                        eprintln!("Hint: {hint}");
                    }
                    std::process::exit(1);
                }
            }
        }
        Commands::AxWorker => {
            MacOsBackend::run_ax_worker_stdio_loop()?;
        }
    }
    Ok(())
}

/// Executes `slipstream run` on macOS (`P1 · CLI previews & active-mission isolation`):
/// - Preview modes (`OperatingMode::DryRun` / `OperatingMode::Guide`, including `slipstream run ... --live`
///   with default `--mode dry-run`) NEVER enable live OS event injection, NEVER attach the shared
///   durable `missions.sqlite.holds.sqlite` store, and NEVER execute exit emergency release against
///   another mission's active drag or modifier holds!
/// - Live actuation modes (`Drive` / `Background` with `--live`) verify no autonomous mission is
///   currently `'running'` in `missions.sqlite` BEFORE attaching `.holds.sqlite`, then run target
///   resolution + burst + `finalize_cli_drive_cleanup` so orphaned holds from crashed sessions are
///   still recovered cleanly without ever preempting an active desktop mission.
pub(crate) async fn execute_cli_macos_run(
    text: &str,
    op_mode: OperatingMode,
    live_flag: bool,
    missions_db_path: &std::path::Path,
    backend_override: Option<Arc<MacOsBackend>>,
) -> Result<(slipstream_core::BurstReport, Option<String>), String> {
    let is_live_actuation =
        live_flag && !matches!(op_mode, OperatingMode::DryRun | OperatingMode::Guide);
    let backend =
        backend_override.unwrap_or_else(|| Arc::new(MacOsBackend::new(is_live_actuation)));
    let profile = SkydiveCompatProfile::default();
    backend.set_takeover_sensitivity(profile.takeover.sensitivity);

    let cli_lease = if is_live_actuation {
        let db = mission::MissionDatabase::open(missions_db_path)?;
        db.attach_mac_backend(&backend);
        let (cli_id, cli_tok, cli_fence) = db.acquire_cli_live_lease()?;
        let hw_guard =
            MacOsBackend::register_active_hardware_fence(&backend, Arc::clone(&cli_fence));
        MacOsBackend::start_hardware_interrupt_monitor(&backend);
        Some((db, cli_id, cli_tok, cli_fence, hw_guard))
    } else {
        None
    };

    let cli_fence_ref: Option<&dyn slipstream_core::ActuationFence> = cli_lease
        .as_ref()
        .map(|(_, _, _, f, _)| f.as_ref() as &dyn slipstream_core::ActuationFence);

    let orch = Orchestrator::new(Arc::clone(&backend), profile);
    let run_res: Result<slipstream_core::BurstReport, String> = async {
        let bound_for_run = if op_mode == OperatingMode::Background || is_live_actuation {
            let wins = slipstream_core::PlatformBackend::list_visible_windows(&*backend)
                .await
                .unwrap_or_default();
            Some(agent::resolve_current_window_strict(&wins)?)
        } else {
            None
        };
        if let Some(fence_ref) = cli_fence_ref {
            orch.execute_fast_dsl_burst_fenced(
                orch.current_generation(),
                slipstream_core::PlatformBackend::current_cancel_epoch(&*backend),
                text,
                op_mode,
                bound_for_run.as_ref(),
                &[],
                &[],
                false,
                Some(fence_ref),
            )
            .await
            .map_err(|e| e.to_string())
        } else {
            orch.execute_streaming_dsl_burst(
                orch.current_generation(),
                text,
                op_mode,
                bound_for_run.as_ref(),
                &[],
            )
            .await
            .map_err(|e| e.to_string())
        }
    }
    .await;

    let Some((db, cli_id, cli_tok, cli_fence, hw_guard)) = cli_lease else {
        return run_res.map(|rep| (rep, None));
    };

    let mut cleanup_res =
        agent::finalize_cli_drive_cleanup_fenced(&backend, Some(cli_fence.as_ref())).await;
    drop(hw_guard);
    if let Err(teardown_err) = db.try_finish_cli_live_lease(&cli_id, cli_tok) {
        let msg = format!("CLI live lease teardown failed: {teardown_err}");
        cleanup_res = match cleanup_res {
            Ok(None) => Ok(Some(msg)),
            Ok(Some(existing)) => Ok(Some(format!("{existing} — {msg}"))),
            Err(existing_err) => Err(format!("{existing_err} — {msg}")),
        };
    }
    agent::combine_cli_run_and_cleanup_result(run_res, cleanup_res)
}
