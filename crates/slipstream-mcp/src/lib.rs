use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use slipstream_compat::SkydiveCompatProfile;
use slipstream_core::{
    OperatingMode, Orchestrator, PlatformBackend, SovereigntyMode, builtin_caliber_catalog,
    scrub_ax_label,
};
use slipstream_decide::{
    DecisionObservation, FastLocalSystemOne, QuestionKind, SystemOneDecider, TypedQuestion,
};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

const PREVIEW_MODES: &[OperatingMode] = &[OperatingMode::DryRun, OperatingMode::Guide];

const BACKEND_MODES: &[OperatingMode] = &[
    OperatingMode::DryRun,
    OperatingMode::Guide,
    OperatingMode::Background,
    OperatingMode::Drive,
];

pub struct SlipstreamMcpServer<B: PlatformBackend> {
    pub orchestrator: Arc<Orchestrator<B>>,
    pub decider: Arc<dyn SystemOneDecider>,
    pub mode: Mutex<OperatingMode>,
    pub sovereignty: Mutex<SovereigntyMode>,
}

impl<B: PlatformBackend> SlipstreamMcpServer<B> {
    pub fn new(backend: Arc<B>) -> Self {
        Self {
            orchestrator: Arc::new(Orchestrator::new(backend, SkydiveCompatProfile::default())),
            decider: Arc::new(FastLocalSystemOne::default()),
            mode: Mutex::new(OperatingMode::DryRun),
            sovereignty: Mutex::new(SovereigntyMode::LocalAirGap),
        }
    }

    pub async fn handle_rpc(&self, req: JsonRpcRequest) -> Option<Value> {
        self.handle_rpc_with_modes(req, BACKEND_MODES).await
    }

    async fn handle_rpc_with_modes(
        &self,
        req: JsonRpcRequest,
        modes: &[OperatingMode],
    ) -> Option<Value> {
        // JSON-RPC notifications (no id) require no response frame
        let id = req.id.clone()?;
        let result = match req.method.as_str() {
            "initialize" => Ok(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "slipstream-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            })),
            "tools/list" => Ok(json!({
                "tools": [
                    {
                        "name": "slipstream_observe",
                        "description": "Read latest screen frame metadata, operating mode, sovereignty badge, and scrubbed accessibility controls.",
                        "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
                    },
                    {
                        "name": "slipstream_act",
                        "description": if modes == PREVIEW_MODES {
                            "Preview Slipstream/Skydive DSL commands without sending input. Use one command per line."
                        } else {
                            "Execute newline-delimited Slipstream/Skydive DSL commands through the client-enforced Safety Gate."
                        },
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "dsl": { "type": "string", "description": "One plain-text command per line (move, click, scroll, hotkey, text, label, circle...)." }
                            },
                            "required": ["dsl"],
                            "additionalProperties": false
                        }
                    },
                    {
                        "name": "slipstream_decide",
                        "description": "Ask the single-forward-pass System-1 Decider a binary (noul) or categorical choice question.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "question": { "type": "string" },
                                "options": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["question"],
                            "additionalProperties": false
                        }
                    },
                    {
                        "name": "slipstream_set_mode",
                        "description": "Switch between the operating modes available in this session.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "mode": { "type": "string", "enum": modes }
                            },
                            "required": ["mode"]
                        }
                    },
                    {
                        "name": "slipstream_set_sovereignty",
                        "description": "Switch sovereignty envelope (local-air-gap, private-self-hosted, hybrid-split, frontier-live).",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "sovereignty": { "type": "string", "enum": ["local-air-gap", "private-self-hosted", "hybrid-split", "frontier-live"] }
                            },
                            "required": ["sovereignty"]
                        }
                    },
                    {
                        "name": "slipstream_calibers",
                        "description": "List example model configurations and their trade-offs. Unmeasured performance and cost fields are null.",
                        "inputSchema": { "type": "object", "properties": {} }
                    },
                    {
                        "name": "slipstream_stop",
                        "description": "Stop work in this MCP session and request release of its held inputs. Check the returned message for release warnings.",
                        "inputSchema": { "type": "object", "properties": {} }
                    }
                ]
            })),
            "tools/call" => self.call_tool(&req.params, modes).await,
            other => Err((-32601, format!("Unknown method: {other}"))),
        };

        Some(match result {
            Ok(val) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
            Err((code, msg)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": msg }
            }),
        })
    }

    async fn call_tool(
        &self,
        params: &Value,
        modes: &[OperatingMode],
    ) -> Result<Value, (i32, String)> {
        let check_mode = |mode: OperatingMode| {
            if modes.contains(&mode) {
                Ok(())
            } else {
                Err((
                    -32602,
                    "Live input is unavailable in this MCP session. Choose dry-run or guide."
                        .to_string(),
                ))
            }
        };
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or((-32602, "Missing tool name".to_string()))?;
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        match name {
            "slipstream_observe" => {
                let frame = self
                    .orchestrator
                    .backend
                    .capture_frame(None)
                    .await
                    .map_err(|e| (-32000, e.to_string()))?;
                let ax = self
                    .orchestrator
                    .backend
                    .snapshot_accessibility(None)
                    .await
                    .unwrap_or_default();
                let controls: Vec<Value> = ax
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "role": c.role,
                            "label": scrub_ax_label(&c.label),
                            "norm_center": c.norm_center
                        })
                    })
                    .collect();
                let mode = *self.mode.lock();
                let sov = *self.sovereignty.lock();
                let payload = json!({
                    "mode": mode,
                    "sovereignty": sov,
                    "leaves_computer": sov.leaves_computer_badge(None),
                    "frame": { "seq": frame.seq, "width": frame.width, "height": frame.height },
                    "controls": controls
                });
                Ok(Self::text_content(&payload))
            }
            "slipstream_act" => {
                let dsl = args
                    .get("dsl")
                    .and_then(|v| v.as_str())
                    .ok_or((-32602, "Missing dsl string".to_string()))?;
                let mode = *self.mode.lock();
                check_mode(mode)?;
                let cur_gen = self.orchestrator.current_generation();
                let report = self
                    .orchestrator
                    .execute_streaming_dsl_burst(cur_gen, dsl, mode, None, &[])
                    .await
                    .map_err(|e| (-32000, e.to_string()))?;
                Ok(Self::text_content(&serde_json::to_value(report).unwrap()))
            }
            "slipstream_decide" => {
                let q_text = args
                    .get("question")
                    .and_then(|v| v.as_str())
                    .ok_or((-32602, "Missing question".to_string()))?;
                let kind = if let Some(opts) = args.get("options").and_then(|v| v.as_array()) {
                    let parsed: Vec<String> = opts
                        .iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect();
                    QuestionKind::Choice { options: parsed }
                } else {
                    QuestionKind::Predicate
                };
                let ax = self
                    .orchestrator
                    .backend
                    .snapshot_accessibility(None)
                    .await
                    .unwrap_or_default();
                let ans = self
                    .decider
                    .decide(
                        &DecisionObservation {
                            utterance: q_text.to_string(),
                            is_partial_speech: false,
                            active_app: None,
                            open_windows: vec![],
                            ax_candidates: ax,
                            frame_jpeg: None,
                        },
                        &[TypedQuestion {
                            name: "mcp_q".into(),
                            instructions: q_text.to_string(),
                            kind,
                        }],
                    )
                    .await
                    .map_err(|e| (-32000, e.to_string()))?;
                Ok(Self::text_content(&serde_json::to_value(ans).unwrap()))
            }
            "slipstream_set_mode" => {
                let m: OperatingMode = serde_json::from_value(
                    args.get("mode")
                        .cloned()
                        .unwrap_or_else(|| json!("dry-run")),
                )
                .map_err(|e| (-32602, e.to_string()))?;
                check_mode(m)?;
                *self.mode.lock() = m;
                Ok(Self::text_content(&json!({ "mode": m })))
            }
            "slipstream_set_sovereignty" => {
                let s: SovereigntyMode = serde_json::from_value(
                    args.get("sovereignty")
                        .cloned()
                        .unwrap_or_else(|| json!("local-air-gap")),
                )
                .map_err(|e| (-32602, e.to_string()))?;
                *self.sovereignty.lock() = s;
                Ok(Self::text_content(&json!({
                    "sovereignty": s,
                    "leaves_computer": s.leaves_computer_badge(None)
                })))
            }
            "slipstream_calibers" => {
                let cards = builtin_caliber_catalog();
                Ok(Self::text_content(&serde_json::to_value(cards).unwrap()))
            }
            "slipstream_stop" => {
                let (next_gen, report) = self.orchestrator.trigger_barge_in_with_report().await;
                Ok(Self::text_content(&json!({
                    "stopped": true,
                    "generation": next_gen,
                    "message": report.message
                })))
            }
            other => Err((-32601, format!("Unknown tool: {other}"))),
        }
    }

    fn text_content(val: &Value) -> Value {
        json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(val).unwrap_or_default()
            }]
        })
    }

    pub async fn serve_stdio(&self) -> std::io::Result<()> {
        self.serve_stdio_with_modes(BACKEND_MODES).await
    }

    /// For backends configured to preview actions without delivering input.
    pub async fn serve_preview_stdio(&self) -> std::io::Result<()> {
        self.serve_stdio_with_modes(PREVIEW_MODES).await
    }

    async fn serve_stdio_with_modes(&self, modes: &[OperatingMode]) -> std::io::Result<()> {
        let stdin = tokio::io::stdin();
        let mut stdout = tokio::io::stdout();
        let mut lines = BufReader::new(stdin).lines();
        while let Some(line) = lines.next_line().await? {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(req) = serde_json::from_str::<JsonRpcRequest>(trimmed)
                && let Some(resp) = self.handle_rpc_with_modes(req, modes).await
            {
                let out = format!("{}\n", serde_json::to_string(&resp).unwrap());
                stdout.write_all(out.as_bytes()).await?;
                stdout.flush().await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slipstream_core::FakePlatformBackend;

    #[tokio::test]
    async fn preview_mcp_never_claims_live_dispatch() {
        let fake = Arc::new(FakePlatformBackend::new());
        let mcp = SlipstreamMcpServer::new(Arc::clone(&fake));
        let request = |method: &str, params| {
            mcp.handle_rpc_with_modes(
                JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(1)),
                    method: method.into(),
                    params,
                },
                PREVIEW_MODES,
            )
        };
        let set_mode = |mode: &str| {
            request(
                "tools/call",
                json!({"name": "slipstream_set_mode", "arguments": {"mode": mode}}),
            )
        };
        let act = || {
            request(
                "tools/call",
                json!({"name": "slipstream_act", "arguments": {"dsl": "click @e2\n"}}),
            )
        };
        for mode in ["drive", "background"] {
            let denied = set_mode(mode).await.unwrap();
            assert_eq!(denied["error"]["code"], -32602);
            assert_eq!(*mcp.mode.lock(), OperatingMode::DryRun);
        }
        let list = request("tools/list", json!({})).await.unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let switch = tools
            .iter()
            .find(|t| t["name"] == "slipstream_set_mode")
            .unwrap();
        assert_eq!(
            switch["inputSchema"]["properties"]["mode"]["enum"],
            json!(["dry-run", "guide"])
        );

        // A host can also set the public mode field directly.
        *mcp.mode.lock() = OperatingMode::Drive;
        assert_eq!(act().await.unwrap()["error"]["code"], -32602);
        assert!(fake.state.lock().executed_log.is_empty());
        assert!(set_mode("guide").await.unwrap()["error"].is_null());
        assert_eq!(*mcp.mode.lock(), OperatingMode::Guide);
        assert!(set_mode("dry-run").await.unwrap()["error"].is_null());
        let response = act().await.unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        let report: Value = serde_json::from_str(text).unwrap();
        let receipt = &report["outcomes"][0]["Executed"];
        assert_eq!(receipt["applied"], false);
        assert_eq!(receipt["dry_run"], true);
        assert!(report["telemetry"]["first_action_dispatch_ms"].is_null());

        *mcp.mode.lock() = OperatingMode::Drive;
        let before = mcp.orchestrator.current_generation();
        let stop = request("tools/call", json!({"name": "slipstream_stop"}))
            .await
            .unwrap();
        assert!(stop["error"].is_null());
        assert!(mcp.orchestrator.current_generation() > before);
    }

    #[tokio::test]
    async fn stop_propagates_release_warning_without_exposing_held_keys() {
        let fake = Arc::new(FakePlatformBackend::new());
        let mcp = SlipstreamMcpServer::new(Arc::clone(&fake));
        let start = mcp.orchestrator.current_generation();
        let warning = "Skipped OS release delivery for 1 held input(s)";
        fake.state.lock().release_warning = Some(warning.into());
        fake.state.lock().held_keys.push("test-key".into());

        for (id, message) in [
            (1, warning),
            (
                2,
                "All held keys, modifiers, and mouse buttons were released.",
            ),
        ] {
            let response = mcp
                .handle_rpc(JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(id)),
                    method: "tools/call".into(),
                    params: json!({"name": "slipstream_stop", "arguments": {}}),
                })
                .await
                .unwrap();
            let text = response["result"]["content"][0]["text"].as_str().unwrap();
            let result: Value = serde_json::from_str(text).unwrap();
            assert_eq!(
                result,
                json!({"stopped": true, "generation": start + id, "message": message})
            );
            assert!(fake.state.lock().held_keys.is_empty());
        }
    }

    #[tokio::test]
    async fn mcp_server_enforces_safety_gate_on_destructive_commands() {
        let fake = Arc::new(FakePlatformBackend::new());
        let mcp = SlipstreamMcpServer::new(fake);

        // Switch to background mode
        let _ = mcp
            .handle_rpc(JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "tools/call".into(),
                params: json!({
                    "name": "slipstream_set_mode",
                    "arguments": { "mode": "background" }
                }),
            })
            .await;

        assert_eq!(*mcp.mode.lock(), OperatingMode::Background);

        // Clicking e4 ("Delete Forever") via MCP must pause at Safety Gate!
        let resp = mcp
            .handle_rpc(JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(2)),
                method: "tools/call".into(),
                params: json!({
                    "name": "slipstream_act",
                    "arguments": { "dsl": "click @e4\n" }
                }),
            })
            .await
            .unwrap();
        let body_txt = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(body_txt.contains("PausedForConfirmation"));
    }
}
