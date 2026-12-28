use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Locked-down `codex app-server --stdio` launch specification combining Freefall
/// `providers/chatgpt.py` and OpenSky `app/codex.js`:
/// - Never reads or touches raw user Codex credential files.
/// - Strips all API keys from child environment.
/// - Disables shell, apps, web search, plugins, browser, and computer_use features.
/// - The caller creates a private directory under the returned temp root.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexLaunchSpec {
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub sanitized_env: BTreeMap<String, String>,
    pub working_dir: PathBuf,
}

// Let Codex manage its own account. Avoid forwarding provider credentials,
// custom service URLs, proxies or arbitrary variables from the parent.
const CHILD_ENV: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "CODEX_HOME",
    "LANG",
    "PATH",
    "TMPDIR",
    "TEMP",
    "TMP",
    "WINDIR",
    "SystemRoot",
];

pub const DISABLED_CODEX_FEATURES: &[&str] = &[
    "shell_tool",
    "apps",
    "plugins",
    "computer_use",
    "multi_agent",
    "in_app_browser",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "code_mode",
    "code_mode_host",
    "hooks",
    "plugin_hooks",
    "remote_plugin",
    "memories",
    "shell_snapshot",
    "skill_search",
    "tool_search",
    "tool_suggest",
    "unified_exec",
];

pub fn find_codex_binary() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(explicit) = std::env::var("SLIPSTREAM_CODEX_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_absolute() {
            candidates.push(p);
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let h = Path::new(&home);
        candidates.push(h.join(".local/bin/codex"));
        candidates.push(h.join(".codex/packages/standalone/current/bin/codex"));
        if cfg!(target_os = "windows") {
            candidates.push(h.join("AppData/Roaming/npm/codex.cmd"));
            candidates.push(h.join("AppData/Roaming/npm/codex.exe"));
        }
    }
    if !cfg!(target_os = "windows") {
        candidates.push(PathBuf::from("/opt/homebrew/bin/codex"));
        candidates.push(PathBuf::from("/usr/local/bin/codex"));
        candidates.push(PathBuf::from(
            "/Applications/Codex.app/Contents/Resources/codex",
        ));
    }

    candidates
        .into_iter()
        .find(|p| p.is_absolute() && p.is_file())
}

pub fn build_locked_codex_invocation(binary: PathBuf) -> CodexLaunchSpec {
    let sanitized_env = CHILD_ENV
        .iter()
        .filter_map(|&key| {
            std::env::var(key)
                .ok()
                .map(|value| (key.to_string(), value))
        })
        .collect();

    let mut args = vec!["app-server".to_string(), "--stdio".to_string()];
    for setting in [
        r#"model_provider="openai""#,
        r#"approval_policy="never""#,
        r#"sandbox_mode="read-only""#,
        r#"web_search="disabled""#,
        r#"mcp_servers={}"#,
        r#"notify=[]"#,
        r#"project_doc_max_bytes=0"#,
        r#"analytics.enabled=false"#,
        r#"history.persistence="none""#,
    ] {
        args.extend(["-c".into(), setting.into()]);
    }
    for feature in DISABLED_CODEX_FEATURES {
        args.extend(["-c".into(), format!("features.{feature}=false")]);
    }

    CodexLaunchSpec {
        binary,
        args,
        sanitized_env,
        working_dir: std::env::temp_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_launch_spec_disables_shell_and_strips_api_keys() {
        let spec = build_locked_codex_invocation(PathBuf::from("/opt/homebrew/bin/codex"));
        assert!(spec.args.contains(&"features.shell_tool=false".to_string()));
        assert!(spec.args.contains(&"web_search=\"disabled\"".to_string()));
        assert_eq!(&spec.args[..2], &["app-server", "--stdio"]);
        assert!(
            spec.sanitized_env
                .keys()
                .all(|k| CHILD_ENV.contains(&k.as_str()))
        );
        for flag in DISABLED_CODEX_FEATURES {
            assert!(spec.args.contains(&format!("features.{flag}=false")));
        }
        for key in [
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENAI_BASE_URL",
            "HTTP_PROXY",
        ] {
            assert!(!spec.sanitized_env.contains_key(key));
        }
    }
}
