use base64::Engine;
use slipstream_compat::{DslCommand, IncrementalDslParser, RenderedPrompt};
use slipstream_core::SovereigntyError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("Sovereignty blocked provider egress: {0}")]
    Sovereignty(#[from] SovereigntyError),
    #[error("The model sent an invalid or incomplete response.")]
    InvalidStreamResponse,
    #[error("The local model stopped before finishing its reply (token truncation).")]
    TruncatedModelReply,
}

/// Builds fast-turn JSON payload for Ollama (`/api/chat`) or Switchyard / vLLM / MonstarX Studio
/// (`/v1/chat/completions`) with `<think>` disabled (`think: false` / `enable_thinking: false`)
/// per OpenSky `app/local-vision.js` so hybrid Qwen3.5/Qwen4 models emit actions immediately.
pub fn build_fast_local_vlm_request(
    model: &str,
    prompt: &RenderedPrompt,
    user_goal: &str,
    frame_jpeg: Option<&[u8]>,
    is_ollama_native: bool,
) -> serde_json::Value {
    let full_user_text = format!("{}\nRequest: {}", prompt.volatile_tail, user_goal);
    if is_ollama_native {
        let mut user_msg = serde_json::json!({
            "role": "user",
            "content": full_user_text,
        });
        if let Some(jpg) = frame_jpeg {
            user_msg["images"] =
                serde_json::json!([base64::engine::general_purpose::STANDARD.encode(jpg)]);
        }
        serde_json::json!({
            "model": model,
            "stream": true,
            "think": false,
            "options": { "temperature": 0, "num_predict": 384 },
            "messages": [
                { "role": "system", "content": prompt.static_prefix },
                user_msg
            ]
        })
    } else {
        let mut content = vec![serde_json::json!({ "type": "text", "text": full_user_text })];
        if let Some(jpg) = frame_jpeg {
            let b64 = base64::engine::general_purpose::STANDARD.encode(jpg);
            content.push(serde_json::json!({
                "type": "image_url",
                "image_url": { "url": format!("data:image/jpeg;base64,{b64}") }
            }));
        }
        serde_json::json!({
            "model": model,
            "stream": true,
            "temperature": 0,
            "max_tokens": 384,
            "chat_template_kwargs": { "enable_thinking": false },
            "messages": [
                { "role": "system", "content": prompt.static_prefix },
                { "role": "user", "content": content }
            ]
        })
    }
}

/// Builds Anthropic Messages payload with explicit `ephemeral` prompt caching on the
/// byte-identical `<= 32 KiB` static prefix (`Claude Opus 5.5` 81.8% / `Sonnet 5.5` 80.1% OSWorld 2.1).
pub fn build_anthropic_cached_request(
    model: &str,
    prompt: &RenderedPrompt,
    user_goal: &str,
    cropped_jpeg: Option<&[u8]>,
) -> serde_json::Value {
    let mut user_blocks = Vec::new();
    if let Some(jpg) = cropped_jpeg {
        user_blocks.push(serde_json::json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/jpeg",
                "data": base64::engine::general_purpose::STANDARD.encode(jpg),
            }
        }));
    }
    user_blocks.push(serde_json::json!({
        "type": "text",
        "text": format!("{}\nRequest: {}", prompt.volatile_tail, user_goal),
    }));

    serde_json::json!({
        "model": model,
        "max_tokens": 512,
        "stream": true,
        "system": [
            {
                "type": "text",
                "text": prompt.static_prefix,
                "cache_control": { "type": "ephemeral" }
            }
        ],
        "messages": [
            { "role": "user", "content": user_blocks }
        ]
    })
}

/// Builds OpenAI Realtime session update (`gpt-6.1-terra` / `gpt-realtime-2.1`) with
/// low reasoning effort and `260 ms` server VAD (`saadkamal/opensky` `app/realtime.js`).
pub fn build_openai_realtime_session_update(model: &str, static_prefix: &str) -> serde_json::Value {
    let mut session = serde_json::json!({
        "type": "realtime",
        "output_modalities": ["text"],
        "instructions": static_prefix,
        "audio": {
            "input": {
                "format": { "type": "audio/pcm", "rate": 24000 },
                "turn_detection": {
                    "type": "server_vad",
                    "silence_duration_ms": 260,
                    "prefix_padding_ms": 300,
                    "create_response": true,
                    "interrupt_response": true
                }
            }
        }
    });
    if model.contains("realtime-2.1") || model.contains("terra") {
        session["reasoning"] = serde_json::json!({ "effort": "low" });
    }
    serde_json::json!({
        "type": "session.update",
        "session": session,
    })
}

/// Builds Google Gemini 4 Live `BidiGenerateContent` setup with `NON_BLOCKING` tool behavior,
/// sliding-window context compression, and `sessionResumption` (`app/gemini-wire.js`).
pub fn build_gemini_live_setup(
    model: &str,
    static_prefix: &str,
    resumption_handle: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "setup": {
            "model": format!("models/{model}"),
            "generationConfig": { "responseModalities": ["AUDIO"] },
            "systemInstruction": { "parts": [{ "text": static_prefix }] },
            "inputAudioTranscription": {},
            "outputAudioTranscription": {},
            "realtimeInputConfig": {
                "automaticActivityDetection": { "silenceDurationMs": 260 }
            },
            "contextWindowCompression": { "slidingWindow": {} },
            "sessionResumption": resumption_handle
                .map(|h| serde_json::json!({ "handle": h }))
                .unwrap_or_else(|| serde_json::json!({})),
            "tools": [{
                "functionDeclarations": [{
                    "name": "slipstream_act",
                    "description": "Execute newline-delimited Slipstream desktop commands.",
                    "behavior": "NON_BLOCKING",
                    "parametersJsonSchema": {
                        "type": "object",
                        "properties": {
                            "lines": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["lines"]
                    }
                }]
            }]
        }
    })
}

/// Attaches the freshly captured post-action JPEG directly inside Gemini Live's
/// `functionResponses` (`inlineData`) so the model never acts on a pre-click frame
/// (fixes OpenSky's "yellow" stale-frame race).
pub fn build_gemini_live_tool_response_with_frame(
    call_id: &str,
    ok: bool,
    fresh_post_action_jpeg: Option<&[u8]>,
    task_finished: bool,
) -> serde_json::Value {
    let mut fn_resp = serde_json::json!({
        "id": call_id,
        "name": "slipstream_act",
        "response": { "ok": ok }
    });
    if task_finished {
        fn_resp["scheduling"] = serde_json::json!("SILENT");
    } else if let Some(jpg) = fresh_post_action_jpeg {
        fn_resp["parts"] = serde_json::json!([{
            "inlineData": {
                "mimeType": "image/jpeg",
                "data": base64::engine::general_purpose::STANDARD.encode(jpg),
            }
        }]);
    }
    serde_json::json!({
        "toolResponse": {
            "functionResponses": [fn_resp]
        }
    })
}

/// Parses SSE `data: ...` chunks into immediate `\n`-dispatched DSL commands while
/// sanitizing JSON errors so raw private model text never leaks into error logs.
pub fn extract_sse_dsl_lines(
    sse_payload: &str,
    parser: &mut IncrementalDslParser,
) -> Result<(Vec<DslCommand>, Option<f64>), ProviderError> {
    let mut commands = Vec::new();
    let mut openrouter_cost = None;

    for raw_line in sse_payload.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if line.eq_ignore_ascii_case("event: error") {
            return Err(ProviderError::InvalidStreamResponse);
        }
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let parsed: serde_json::Value =
            serde_json::from_str(data).map_err(|_| ProviderError::InvalidStreamResponse)?;

        if parsed.get("error").is_some() {
            return Err(ProviderError::InvalidStreamResponse);
        }
        if parsed.get("type").and_then(|v| v.as_str()) == Some("openrouter.session.cost") {
            openrouter_cost = parsed.get("cost_dollars").and_then(|v| v.as_f64());
        }

        // OpenAI / Switchyard / OpenRouter delta
        if let Some(choices) = parsed.get("choices").and_then(|v| v.as_array())
            && let Some(c0) = choices.first()
        {
            if let Some(reason) = c0.get("finish_reason").and_then(|v| v.as_str())
                && reason == "length"
            {
                return Err(ProviderError::TruncatedModelReply);
            }
            if let Some(txt) = c0
                .get("delta")
                .and_then(|d| d.get("content"))
                .and_then(|v| v.as_str())
            {
                for cmd in parser.feed_chunk(txt).into_iter().flatten() {
                    commands.push(cmd);
                }
            }
        }
        // Anthropic content_block_delta
        if let Some(txt) = parsed
            .get("delta")
            .and_then(|d| d.get("text"))
            .and_then(|v| v.as_str())
        {
            for cmd in parser.feed_chunk(txt).into_iter().flatten() {
                commands.push(cmd);
            }
        }
    }

    Ok((commands, openrouter_cost))
}

#[cfg(test)]
mod tests {
    use super::*;
    use slipstream_compat::{PrefixCacheBuilder, TimeSenseTail};

    #[test]
    fn fast_local_request_disables_thinking_and_gemini_attaches_inline_post_click_frame() {
        let builder = PrefixCacheBuilder::new("macos", "", false);
        let rendered = builder.render_turn(&TimeSenseTail {
            monotonic_s: 1.0,
            frame_time_s: 0.99,
            rtt_s: 0.01,
            held_modifiers: "none".into(),
            confirmed_commands: vec![],
            ax_elements_digest: None,
        });
        let ollama =
            build_fast_local_vlm_request("qwen3-vl:4b", &rendered, "click Apply", None, true);
        assert_eq!(ollama["think"], serde_json::json!(false));

        let vllm =
            build_fast_local_vlm_request("Qwen4-35B-A3B", &rendered, "click Apply", None, false);
        assert_eq!(
            vllm["chat_template_kwargs"]["enable_thinking"],
            serde_json::json!(false)
        );

        let gem =
            build_gemini_live_tool_response_with_frame("call-7", true, Some(&[1, 2, 3]), false);
        assert!(
            gem["toolResponse"]["functionResponses"][0]["parts"][0]["inlineData"]["data"]
                .as_str()
                .is_some()
        );
    }

    #[test]
    fn sse_stream_dispatches_commands_at_newline_and_rejects_length_truncation() {
        let mut parser = IncrementalDslParser::default();
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"move 300,400 fast\\ncli\"}}]}\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"ck\\n\"}}]}\n\
                   data: [DONE]\n";
        let (cmds, _) = extract_sse_dsl_lines(sse, &mut parser).unwrap();
        assert_eq!(cmds.len(), 2);

        let truncated = "data: {\"choices\":[{\"delta\":{\"content\":\"click\"},\"finish_reason\":\"length\"}]}\n";
        assert!(matches!(
            extract_sse_dsl_lines(truncated, &mut parser),
            Err(ProviderError::TruncatedModelReply)
        ));
    }
}
