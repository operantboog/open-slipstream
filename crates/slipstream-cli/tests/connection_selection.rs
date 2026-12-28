use std::process::Command;

fn isolated_cli() -> Command {
    // A file cannot contain a settings directory.
    let binary = env!("CARGO_BIN_EXE_slipstream");
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("HOME", binary)
        .env("SLIPSTREAM_SECRETS_DIR", binary)
        .env("SLIPSTREAM_APPDATA_ROOT", binary);
    command
}

#[test]
fn retired_auth_directs_users_to_codex_without_issuing_a_url() {
    for args in [&["auth"][..], &["auth", "--callback-port", "24419"][..]] {
        let output = isolated_cli().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("Sign in to ChatGPT in Codex"));
        assert!(error.contains("Use Codex"));
        assert!(!error.contains("://") && !error.contains("24419"));
    }
}

#[test]
fn decision_probe_rejects_main_model_overrides_before_startup() {
    for (flag, value) in [
        ("--envelope", "local"),
        ("--provider", "local"),
        ("--model", "chosen-local"),
    ] {
        for args in [
            &["--decision", "--json", flag, value][..],
            &[flag, value, "--decision"][..],
        ] {
            let output = isolated_cli()
                // If parsing ever accepts this combination, fail runtime
                // startup before the child can contact a decision model.
                .env("TOKIO_WORKER_THREADS", "0")
                .arg("test-model")
                .args(args)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2), "{args:?}");
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(
                error.contains("--decision") && error.contains(flag),
                "{args:?}"
            );
        }
    }
}

#[test]
fn failed_main_model_json_probe_exits_unsuccessfully() {
    // The missing custom URL fails locally before any provider request.
    // Use an absent directory, not an unreadable one. Corrupt or inaccessible
    // settings fail before a destination can be selected.
    let dir = std::env::temp_dir().join(format!("slipstream-empty-{}", uuid::Uuid::new_v4()));
    let output = isolated_cli()
        .env("SLIPSTREAM_SECRETS_DIR", &dir)
        .args([
            "test-model",
            "--envelope",
            "cloud",
            "--provider",
            "custom",
            "--json",
        ])
        .output()
        .unwrap();
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["provider"], "custom");
    assert_eq!(result["endpoint"], "");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn inaccessible_settings_do_not_select_a_model() {
    let output = isolated_cli()
        .args([
            "test-model",
            "--envelope",
            "cloud",
            "--provider",
            "custom",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("Cannot read model settings")
    );
    assert!(result.get("provider").is_none());
}
