//! One isolated Codex process per selected task. Only the official app-server
//! protocol handles sign-in. No prompt or pixels leave before preflight.
use super::ModelContext;
use serde_json::{Value, json};
use slipstream_providers::{
    CodexLaunchSpec, build_locked_codex_invocation, codex_bridge::DISABLED_CODEX_FEATURES,
    find_codex_binary,
};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};

const ACCOUNT: &str = "Sign in to ChatGPT in Codex, then select Use Codex in Models.";
const PROFILE: &str = "This Codex profile has tools or settings that Slipstream cannot isolate. Choose a Codex profile without MCP servers or select another model.";
const REROUTED: &str =
    "Codex changed models during this request. Slipstream did not accept the response.";
const PROTOCOL: &str =
    "Codex did not return a verified response. Check the installed Codex version.";
const START: &str = "Could not start the Codex app server. Check the local Codex installation.";
const FAILED: &str = "Codex could not complete the request. Check the selected ChatGPT account.";
const TIMED_OUT: &str = "The Codex request timed out.";
const MAX_LINE: u64 = 2 * 1024 * 1024;

struct Scratch(PathBuf);
impl Scratch {
    fn new(root: &Path) -> Result<Self, String> {
        let path = root.join(format!("slipstream-codex-{}", uuid::Uuid::new_v4()));
        let mut dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&path).map_err(|_| START)?;
        let mut scratch = Self(path);
        scratch.0 = std::fs::canonicalize(&scratch.0).map_err(|_| START)?;
        Ok(scratch)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Request<'a> {
    instructions: &'a str,
    context: ModelContext<'a>,
    jpeg: Option<&'a [u8]>,
}

struct Answer {
    message: String,
    model: String,
}

// Notifications may arrive before the thread/start reply. Bind the first
// reported thread and model, then require all later reports to agree.
struct ThreadProfile {
    cwd: PathBuf,
    thread_id: Option<String>,
    model: Option<String>,
}

impl ThreadProfile {
    fn bind(slot: &mut Option<String>, value: &Value) -> Result<(), String> {
        let value = nonempty(value)?;
        match slot {
            Some(bound) if bound.as_str() != value => return Err(PROFILE.into()),
            None => *slot = Some(value.to_owned()),
            _ => {}
        }
        Ok(())
    }

    fn check_thread(&mut self, thread: &Value) -> Result<(), String> {
        if thread["cwd"].as_str() != self.cwd.to_str()
            || thread["ephemeral"] != true
            || thread["modelProvider"] != "openai"
            || !thread["turns"].as_array().is_some_and(Vec::is_empty)
        {
            return Err(PROFILE.into());
        }
        Self::bind(&mut self.thread_id, &thread["id"])
    }

    fn check_settings(
        &mut self,
        id: &Value,
        settings: &Value,
        sandbox: &Value,
    ) -> Result<(), String> {
        if settings["approvalPolicy"] != "never"
            || settings["modelProvider"] != "openai"
            || settings["cwd"].as_str() != self.cwd.to_str()
            || sandbox["type"] != "readOnly"
            || !matches!(
                sandbox.get("networkAccess"),
                None | Some(Value::Bool(false))
            )
        {
            return Err(PROFILE.into());
        }
        Self::bind(&mut self.thread_id, id)?;
        Self::bind(&mut self.model, &settings["model"])
    }
}

fn check_item(item: &Value) -> Result<(), String> {
    match nonempty(&item["type"])? {
        "agentMessage" | "userMessage" | "reasoning" => Ok(()),
        _ => Err(PROFILE.into()),
    }
}

struct Peer {
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    profile: Option<ThreadProfile>,
}

impl Peer {
    async fn send(&mut self, message: Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(&message).map_err(|_| PROTOCOL)?;
        line.push(b'\n');
        let input = self.input.as_mut().ok_or(START)?;
        input.write_all(&line).await.map_err(|_| PROTOCOL)?;
        input.flush().await.map_err(|_| PROTOCOL.to_string())
    }

    async fn next(&mut self) -> Result<Value, String> {
        let mut bytes = Vec::new();
        let count = (&mut self.output)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut bytes)
            .await
            .map_err(|_| PROTOCOL)?;
        if count as u64 > MAX_LINE || bytes.last() != Some(&b'\n') {
            return Err(PROTOCOL.into());
        }
        let message: Value = serde_json::from_slice(&bytes).map_err(|_| PROTOCOL)?;
        // A server request for approval, elicitation, or tool execution is never
        // a model response. End the exchange without replying to the request.
        if !message.is_object() || (message.get("id").is_some() && message.get("method").is_some())
        {
            return Err(PROTOCOL.into());
        }
        if !message["error"].is_null() {
            // Never include arbitrary upstream error details in the UI.
            return Err(FAILED.into());
        }
        // Check notifications here, including those interleaved with pending
        // RPCs. Waiting for the final answer is too late to catch a profile
        // change during the thread-scoped MCP check.
        let p = &message["params"];
        match message["method"].as_str() {
            Some("model/rerouted") => return Err(REROUTED.into()),
            Some("thread/started") => {
                self.profile
                    .as_mut()
                    .ok_or(PROFILE)?
                    .check_thread(&p["thread"])?;
            }
            Some("thread/settings/updated") => {
                let settings = &p["threadSettings"];
                self.profile.as_mut().ok_or(PROFILE)?.check_settings(
                    &p["threadId"],
                    settings,
                    &settings["sandboxPolicy"],
                )?;
            }
            Some(m)
                if m.starts_with("hook/")
                    || m.starts_with("mcpServer/")
                    || m.starts_with("item/mcpToolCall/")
                    || m.starts_with("item/commandExecution/")
                    || m.starts_with("item/fileChange/")
                    || m.starts_with("command/exec/")
                    || m.starts_with("process/") =>
            {
                return Err(PROFILE.into());
            }
            _ => {}
        }
        if p.get("item").is_some()
            || matches!(
                message["method"].as_str(),
                Some("item/started" | "item/completed")
            )
        {
            check_item(&p["item"])?;
        }
        // The protocol also carries items inside turn replies/notifications.
        // They cannot introduce tools just because no item event was seen.
        for turn in [&message["result"]["turn"], &p["turn"]] {
            if !turn.is_null() {
                for item in turn["items"].as_array().ok_or(PROTOCOL)? {
                    check_item(item)?;
                }
            }
        }
        Ok(message)
    }

    // Startup and shutdown can emit informational notifications, but neither
    // should contain a task result, a new account or an unexpected reply.
    fn check_notification(message: &Value) -> Result<(), String> {
        if message.get("id").is_some()
            || !message["method"].is_string()
            || matches!(
                message["method"].as_str(),
                Some("item/completed" | "turn/completed" | "account/updated" | "error")
            )
        {
            return Err(PROTOCOL.into());
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<(), String> {
        drop(self.input.take());
        // Inspect buffered and shutdown events with the same protocol and
        // per-line limits. EOF is only expected after we close stdin.
        while !self
            .output
            .fill_buf()
            .await
            .map_err(|_| PROTOCOL)?
            .is_empty()
        {
            Self::check_notification(&self.next().await?)?;
        }
        Ok(())
    }

    async fn call(&mut self, id: u8, method: &str, params: Value) -> Result<Value, String> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut message = self.next().await?;
            if message["id"] == id {
                return message
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or_else(|| PROTOCOL.into());
            }
            Self::check_notification(&message)?;
        }
    }

    async fn preflight(&mut self, cwd: &Path) -> Result<(), String> {
        self.call(1,"initialize",json!({"clientInfo":{"name":"slipstream","version":env!("CARGO_PKG_VERSION"),"title":"Slipstream"}})).await?;
        self.send(json!({"method":"initialized","params":{}}))
            .await?;
        let account = self
            .call(2, "account/read", json!({"refreshToken":false}))
            .await?;
        if account["account"]["type"] != "chatgpt" || account["requiresOpenaiAuth"] != true {
            return Err(ACCOUNT.into());
        }
        // CLI config overlays merge existing tables. An empty override alone
        // cannot prove that the user's MCP servers have been excluded.
        let config = self
            .call(3, "config/read", json!({"includeLayers":false,"cwd":cwd}))
            .await?;
        let cfg = &config["config"];
        if cfg["model_provider"] != "openai"
            || cfg["approval_policy"] != "never"
            || cfg["sandbox_mode"] != "read-only"
            || cfg["web_search"] != "disabled"
            || !cfg["mcp_servers"]
                .as_object()
                .is_some_and(|map| map.is_empty())
            || !cfg["notify"].as_array().is_some_and(Vec::is_empty)
            || cfg["project_doc_max_bytes"] != 0
            || DISABLED_CODEX_FEATURES
                .iter()
                .any(|k| cfg["features"][*k] != false)
        {
            return Err(PROFILE.into());
        }
        let mcp = self
            .call(4, "mcpServerStatus/list", json!({"limit":1}))
            .await?;
        if !mcp["data"].as_array().is_some_and(Vec::is_empty) || !mcp["nextCursor"].is_null() {
            return Err(PROFILE.into());
        }
        Ok(())
    }

    async fn plan(&mut self, cwd: &Path, request: Request<'_>) -> Result<Answer, String> {
        use base64::Engine;
        request.context.check_settings()?;
        self.profile = Some(ThreadProfile {
            cwd: cwd.to_path_buf(),
            thread_id: None,
            model: None,
        });
        let opened = self
            .call(
                5,
                "thread/start",
                json!({
                    "cwd":cwd,"ephemeral":true,"modelProvider":"openai",
                    "approvalPolicy":"never","sandbox":"read-only",
                    "developerInstructions":request.instructions
                }),
            )
            .await?;
        let thread = &opened["thread"];
        let profile = self.profile.as_mut().ok_or(PROFILE)?;
        profile.check_thread(thread)?;
        profile.check_settings(&thread["id"], &opened, &opened["sandbox"])?;
        if !opened["instructionSources"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            return Err(PROFILE.into());
        }
        let model = nonempty(&opened["model"])?;
        let thread_id = nonempty(&thread["id"])?;
        let servers = self
            .call(
                6,
                "mcpServerStatus/list",
                json!({"threadId":thread_id,"limit":1}),
            )
            .await?;
        if !servers["data"].as_array().is_some_and(Vec::is_empty)
            || !servers["nextCursor"].is_null()
        {
            return Err(PROFILE.into());
        }
        let mut input =
            vec![json!({"type":"text","text":request.context.for_image(request.jpeg.is_some())})];
        if let Some(bytes) = request.jpeg {
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            input.push(json!({"type":"image","url":format!("data:image/jpeg;base64,{encoded}")}));
        }
        request.context.check_settings()?;
        let started=self.call(7,"turn/start",json!({
            "threadId":thread_id,"input":input,"effort":"low",
            "approvalPolicy":"never","sandboxPolicy":{"type":"readOnly","networkAccess":false}
        })).await?;
        if started["turn"]["status"] != "inProgress" {
            return Err(FAILED.into());
        }
        let turn_id = nonempty(&started["turn"]["id"])?;
        let message = self.answer(thread_id, turn_id).await?;
        Ok(Answer {
            message,
            model: model.into(),
        })
    }

    async fn answer(&mut self, thread: &str, turn: &str) -> Result<String, String> {
        let mut answer = None;
        loop {
            let event = self.next().await?;
            let method = nonempty(&event["method"])?;
            let p = &event["params"];
            if event.get("id").is_some()
                || p.get("threadId").is_some_and(|id| id != thread)
                || p.get("turnId").is_some_and(|id| id != turn)
                || p.get("turn").is_some_and(|v| v["id"] != turn)
            {
                return Err(PROTOCOL.into());
            }
            match method {
                "item/started" | "item/completed" => {
                    let item = &p["item"];
                    if p["threadId"] != thread || p["turnId"] != turn {
                        return Err(PROTOCOL.into());
                    }
                    if item["type"] == "agentMessage"
                        && method == "item/completed"
                        && item["phase"] == "final_answer"
                    {
                        let text = nonempty(&item["text"])?;
                        if text.len() > 128 * 1024
                            || answer.replace(text.trim().to_owned()).is_some()
                        {
                            return Err(PROTOCOL.into());
                        }
                    }
                }
                "turn/completed" => {
                    if p["threadId"] != thread
                        || p["turn"]["id"] != turn
                        || p["turn"]["status"] != "completed"
                        || !p["turn"]["error"].is_null()
                    {
                        return Err(FAILED.into());
                    }
                    return answer.ok_or_else(|| PROTOCOL.into());
                }
                "account/updated" | "error" => {
                    return Err(FAILED.into());
                }
                _ => {}
            }
        }
    }
}

fn nonempty(v: &Value) -> Result<&str, String> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| PROTOCOL.to_string())
}

fn spec() -> Result<CodexLaunchSpec, String> {
    find_codex_binary()
        .map(build_locked_codex_invocation)
        .ok_or_else(|| START.into())
}

pub(crate) async fn check_account() -> Result<(), String> {
    run(spec()?, None, Duration::from_secs(15))
        .await
        .map(|_| ())
}

pub(super) async fn plan(
    instructions: &str,
    context: ModelContext<'_>,
    frame_jpeg: Option<&[u8]>,
) -> Result<(String, String, String, bool), String> {
    let jpeg = frame_jpeg.filter(|bytes| bytes.len() > 256);
    let request = Request {
        instructions,
        context,
        jpeg,
    };
    let reply = run(spec()?, Some(request), Duration::from_secs(60))
        .await?
        .ok_or(PROTOCOL)?;
    Ok((
        reply.message,
        reply.model,
        "Gear 3 · ChatGPT via Codex".into(),
        jpeg.is_some(),
    ))
}

// A cancelled future skips run's error branch. Kill immediately, then
// finish waiting off the Stop path before removing this child's directory.
struct RunningPeer(Option<(tokio::process::Child, Scratch)>);

impl Drop for RunningPeer {
    fn drop(&mut self) {
        let Some((mut child, cwd)) = self.0.take() else {
            return;
        };
        if child.id().is_none() {
            return; // Already waited on the normal success or failure path.
        }
        let _ = child.start_kill();
        // Keep kill_on_drop as a fallback if the runtime is shutting down.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            drop(handle.spawn(async move {
                let _ = child.wait().await;
                drop(cwd);
            }));
        }
    }
}

async fn run(
    launch: CodexLaunchSpec,
    request: Option<Request<'_>>,
    budget: Duration,
) -> Result<Option<Answer>, String> {
    let cwd = Scratch::new(&launch.working_dir)?;
    let child = Command::new(&launch.binary)
        .args(&launch.args)
        .current_dir(&cwd.0)
        .env_clear()
        .envs(launch.sanitized_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| START)?;
    let mut running = RunningPeer(Some((child, cwd)));
    let (child, cwd) = running.0.as_mut().ok_or(START)?;
    let result = tokio::time::timeout(budget, async {
        let mut peer = Peer {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().ok_or(START)?),
            profile: None,
        };
        peer.preflight(&cwd.0).await?;
        let answer = match request {
            Some(task) => Some(peer.plan(&cwd.0, task).await?),
            None => None,
        };
        peer.finish().await?;
        if !child.wait().await.map_err(|_| PROTOCOL)?.success() {
            return Err(FAILED.into());
        }
        Ok(answer)
    })
    .await
    .unwrap_or_else(|_| Err(TIMED_OUT.into()));
    if result.is_err() {
        let _ = child.kill().await;
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    const PEER: &str = include_str!("../../tests/fixtures/subscription_peer.py");

    fn fixture(case: &str, root: &Path) -> CodexLaunchSpec {
        let mut launch = build_locked_codex_invocation("/usr/bin/python3".into());
        launch.args.splice(
            0..0,
            ["-I", "-B", "-c", PEER, case, "--markers"]
                .into_iter()
                .map(str::to_owned),
        );
        launch.sanitized_env.clear();
        launch
            .sanitized_env
            .insert("HOME".into(), root.to_string_lossy().into_owned());
        launch
            .sanitized_env
            .insert("TMPDIR".into(), root.to_string_lossy().into_owned());
        launch.working_dir = root.to_path_buf();
        launch
    }

    #[tokio::test]
    async fn codex_account_and_message_must_match_the_selected_turn() {
        let root = Scratch::new(&std::env::temp_dir()).unwrap();
        let budget = Duration::from_secs(10);
        let check = run(fixture("account-only", &root.0), None, budget)
            .await
            .unwrap();
        assert!(check.is_none());
        let image = vec![8; 400];
        for case in [
            "text",
            "image",
            "locked",
            "settings-ok",
            "wrong-account",
            "signed-out",
            "mcp",
            "mcp-page",
            "merged-config",
            "shell",
            "web",
            "browser_use",
            "browser_use_external",
            "browser_use_full_cdp_access",
            "mcp-startup",
            "mcp-event",
            "thread-mcp",
            "provider",
            "sandbox",
            "network",
            "persistent",
            "instructions",
            "approval",
            "denied",
            "other-turn",
            "other-thread",
            "other-completion",
            "missing",
            "interrupted",
            "failed",
            "oversize",
            "truncated",
            "exit",
        ] {
            let request = Request {
                instructions: "fixture-system",
                context: ModelContext {
                    full: "fixture-user full",
                    saved_route: None,
                    projected: Some("fixture-user projected"),
                    budget_guard: None,
                    enforce_idle_pause: false,
                    history_thumbnails: &[],
                    live_delta_tx: None,
                },
                jpeg: (case == "image").then_some(image.as_slice()),
            };
            let r = run(fixture(case, &root.0), Some(request), budget).await;
            match case {
                "text" | "image" | "locked" | "settings-ok" => {
                    let answer = r.unwrap_or_else(|e| panic!("{case}: {e}")).unwrap();
                    assert_eq!(answer.message, "stop");
                    assert_eq!(answer.model, "gpt-5.4");
                }
                _ => {
                    let message = r.err().unwrap_or_else(|| panic!("accepted {case}"));
                    assert!(!message.contains("fixture"), "{case}");
                    if matches!(case, "wrong-account" | "signed-out") {
                        assert_eq!(message, ACCOUNT, "{case}");
                    }
                    if matches!(
                        case,
                        "mcp"
                            | "mcp-page"
                            | "merged-config"
                            | "web"
                            | "shell"
                            | "browser_use"
                            | "browser_use_external"
                            | "browser_use_full_cdp_access"
                            | "mcp-startup"
                            | "mcp-event"
                            | "thread-mcp"
                            | "provider"
                            | "sandbox"
                            | "network"
                            | "persistent"
                            | "instructions"
                    ) {
                        assert_eq!(message, PROFILE, "{case}");
                    }
                }
            }
            assert!(
                std::fs::read_dir(&root.0).unwrap().next().is_none(),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn codex_rejects_profile_changes_reroutes_and_interleaved_tools() {
        let root = Scratch::new(&std::env::temp_dir()).unwrap();
        for case in [
            "settings-early-model",
            "settings-provider",
            "settings-sandbox",
            "settings-network",
            "settings-cwd",
            "settings-approval",
            "settings-thread",
            "settings-model",
            "reroute-early",
            "reroute",
            "hook-started",
            "hook-completed",
            "shutdown-hook",
            "early-tool",
            "reply-tool",
            "started-tool",
            "completion-tool",
        ] {
            let request = Request {
                instructions: "fixture-system",
                context: "fixture-user full".into(),
                jpeg: None,
            };
            let result = run(
                fixture(case, &root.0),
                Some(request),
                Duration::from_secs(10),
            )
            .await;
            let expected = if case.starts_with("reroute") {
                REROUTED
            } else {
                PROFILE
            };
            assert_eq!(result.err().as_deref(), Some(expected), "{case}");
            assert!(
                std::fs::read_dir(&root.0).unwrap().next().is_none(),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn codex_timeout_and_cancellation_remove_ephemeral_task() {
        let root = Scratch::new(&std::env::temp_dir()).unwrap();
        let request = || {
            Some(Request {
                instructions: "fixture-system",
                context: "fixture-user full".into(),
                jpeg: None,
            })
        };
        let r = run(
            fixture("wait", &root.0),
            request(),
            Duration::from_millis(250),
        )
        .await;
        assert_eq!(r.err().as_deref(), Some(TIMED_OUT));
        assert!(std::fs::read_dir(&root.0).unwrap().next().is_none());
        let task = tokio::spawn(run(
            fixture("cancel", &root.0),
            request(),
            Duration::from_secs(30),
        ));
        // Only the waiting child can publish this marker, after turn/started.
        let pid = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                assert!(!task.is_finished(), "peer exited before starting the turn");
                if let Some(work) = std::fs::read_dir(&root.0).unwrap().next()
                    && let Some(entry) = std::fs::read_dir(work.unwrap().path()).unwrap().next()
                {
                    let marker = entry.unwrap().file_name();
                    break marker
                        .to_str()
                        .unwrap()
                        .strip_prefix("waiting-")
                        .unwrap()
                        .parse::<libc::pid_t>()
                        .unwrap();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("peer never started the turn");
        assert!(pid > 0);
        // Signal zero only checks existence. A zombie still has a PID.
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        task.abort();
        assert!(task.await.is_err_and(|e| e.is_cancelled()));
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if unsafe { libc::kill(pid, 0) } == -1 {
                    assert_eq!(
                        std::io::Error::last_os_error().raw_os_error(),
                        Some(libc::ESRCH)
                    );
                    if std::fs::read_dir(&root.0).unwrap().next().is_none() {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("cancelled peer or private task directory survived");
    }
}
