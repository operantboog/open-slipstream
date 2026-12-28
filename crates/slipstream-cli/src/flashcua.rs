//! FlashCUA speed and streaming integration for Slipstream.
//!
//! 1. **Setup 1 (universal — works with every OpenAI-compatible rig or cloud API):**
//!    - Compact older-frame JPEG thumbnail compaction (`downscale_jpeg_thumbnail`).
//!    - SSE token-by-token streaming (`/chat/completions` with `"stream": true`)
//!      with live `on_delta` callbacks, mid-stream Stop/Escape preemption, usage
//!      capture, and seamless fallback when a server replies with standard JSON
//!      or rejects `stream_options` / multi-image history.
//! 2. **Setup 2 (optional Real-Time GPU Backend switch):**
//!    - Supports both persistent keep-alive `openai_stream` (for any fast
//!      vLLM / llama.cpp / SGLang server) and FlashCUA's `ninfer_serialized`
//!      protocol (`POST /v1/chat/serialized` with `cache_boundary` marks and
//!      GBNF RIL grammar).

use crate::credentials::{
    normalize_openai_base_url, normalize_realtime_gpu_protocol, normalize_realtime_gpu_url,
    private_or_frontier_endpoint,
};
use crate::guards::ModelUsage;
use image::imageops::FilterType;
use slipstream_compat::FLASHCUA_RIL_GBNF;
use std::io::Cursor;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Compact thumbnail parameters for older multi-step mission frames (~10× smaller
/// than full-resolution screenshots while keeping window layout and headings readable).
pub const HISTORY_THUMBNAIL_MAX_WIDTH: u32 = 512;
pub const HISTORY_THUMBNAIL_JPEG_QUALITY: u8 = 55;
pub const MAX_HISTORY_THUMBNAILS: usize = 3;

/// Max total HTTP/SSE response bytes buffered from a single model turn (4 MiB safety cap).
const MAX_SSE_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Sanitizes transport errors before returning them to callers or conversation history
/// (never leaks raw URLs, hostnames, or nested request internals).
fn sanitize_transport_error(err: &reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "The model service timed out."
    } else if err.is_connect() {
        "Could not connect to the model service."
    } else if err.is_builder() {
        "Check the connection settings in Models."
    } else if err.is_decode() {
        "The model service returned an unreadable reply."
    } else if err.is_body() {
        "The reply from the model service was interrupted."
    } else {
        "Could not complete the model request."
    }
}

/// Reads an HTTP response body with a strict upper byte cap so an adversarial or
/// malfunctioning endpoint cannot OOM the Slipstream process.
async fn read_bounded_bytes(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| sanitize_transport_error(&e).to_string())?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err("Model response exceeded safety size limit.".into());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Shared persistent keep-alive HTTP client for Real-Time GPU streaming turns so
/// consecutive steps reuse TCP/TLS connections without per-turn handshake latency.
/// Disables HTTP redirects so Bearer tokens can never be redirected to another host.
fn keepalive_streaming_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    match CLIENT.get_or_init(|| {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(45))
            .pool_max_idle_per_host(4)
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none());
        if cfg!(test) {
            builder = builder.no_proxy();
        }
        builder.build().map_err(|e| e.to_string())
    }) {
        Ok(c) => Ok(c),
        Err(e) => Err(e.clone()),
    }
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

/// Downscales an older mission screenshot JPEG into a compact thumbnail (`<= max_width`
/// px wide, JPEG `quality`) to slash multi-turn vision prefill tokens while keeping the
/// newest screenshot at full resolution.
pub(crate) fn downscale_jpeg_thumbnail(
    jpeg: &[u8],
    max_width: u32,
    quality: u8,
) -> Option<Vec<u8>> {
    if jpeg.len() < 256 || max_width < 64 {
        return None;
    }
    let img = image::load_from_memory(jpeg).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let resized = if w > max_width {
        let new_h = ((h as f64 * max_width as f64) / w as f64)
            .round()
            .max(1.0) as u32;
        img.resize_exact(max_width, new_h, FilterType::Triangle)
    } else {
        img
    };
    let mut out = Cursor::new(Vec::with_capacity(jpeg.len() / 4));
    let encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(25, 90));
    resized.to_rgb8().write_with_encoder(encoder).ok()?;
    let bytes = out.into_inner();
    if bytes.is_empty() || bytes.len() >= jpeg.len() {
        return None;
    }
    Some(bytes)
}

/// Optional streaming hooks for live token arrival and mid-stream cancellation.
#[derive(Default)]
pub(crate) struct StreamCallbacks<'a> {
    pub on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    pub is_cancelled: Option<&'a (dyn Fn() -> bool + Send + Sync)>,
}

/// Outcome of a streaming OpenAI-compatible or FlashCUA `ninfer` call.
#[derive(Debug, Clone)]
pub(crate) struct StreamingModelReply {
    pub content: String,
    pub model_used: String,
    pub used_vision: bool,
    pub usage: ModelUsage,
    pub streamed_tokens: bool,
    pub first_token_ms: Option<u64>,
}

/// Builds an OpenAI-compatible `/chat/completions` JSON payload with optional
/// compact older-frame thumbnails (`detail: "low"`) before the full-resolution
/// current screenshot (`detail: "auto"`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_openai_streaming_body(
    model: &str,
    sys_prompt: &str,
    user_context: &str,
    frame_b64: Option<&str>,
    history_thumbnails_b64: &[String],
    disable_thinking_kwarg: bool,
    low_reasoning_effort: bool,
    enable_stream: bool,
    include_stream_usage: bool,
) -> serde_json::Value {
    let user_content = if let Some(b64) = frame_b64 {
        let mut parts = Vec::with_capacity(2 + history_thumbnails_b64.len());
        parts.push(serde_json::json!({ "type": "text", "text": user_context }));
        for thumb in history_thumbnails_b64 {
            let mut img = serde_json::json!({
                "type": "image_url",
                "image_url": { "detail": "low" }
            });
            img["image_url"]["url"] = format!("data:image/jpeg;base64,{thumb}").into();
            parts.push(img);
        }
        let mut cur = serde_json::json!({
            "type": "image_url",
            "image_url": { "detail": "auto" }
        });
        cur["image_url"]["url"] = format!("data:image/jpeg;base64,{b64}").into();
        parts.push(cur);
        serde_json::Value::Array(parts)
    } else {
        serde_json::Value::from(user_context)
    };

    let mut body = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "system", "content": sys_prompt },
            { "role": "user" }
        ]
    });
    body["messages"][1]["content"] = user_content;

    if enable_stream && let Some(obj) = body.as_object_mut() {
        obj.insert("stream".into(), serde_json::json!(true));
        if include_stream_usage {
            obj.insert(
                "stream_options".into(),
                serde_json::json!({ "include_usage": true }),
            );
        }
    }
    if low_reasoning_effort && let Some(obj) = body.as_object_mut() {
        obj.insert("reasoning_effort".into(), serde_json::json!("low"));
    }
    if disable_thinking_kwarg && let Some(obj) = body.as_object_mut() {
        obj.insert(
            "chat_template_kwargs".into(),
            serde_json::json!({ "enable_thinking": false }),
        );
    }
    body
}

/// Calls an OpenAI-compatible `/chat/completions` endpoint with SSE token-by-token
/// streaming, compact older-frame thumbnails, persistent keep-alive connections,
/// and automatic compatibility fallback for non-streaming or single-image servers.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn query_openai_streaming(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    sys_prompt: &str,
    user_context_with_img: &str,
    user_context_text_only: &str,
    frame_b64: Option<&str>,
    history_thumbnails_b64: &[String],
    disable_thinking_kwarg: bool,
    use_keepalive_pool: bool,
    check_settings: &(dyn Fn() -> Result<(), String> + Send + Sync),
    callbacks: &mut StreamCallbacks<'_>,
) -> Result<StreamingModelReply, String> {
    check_settings()?;
    let normalized_base = normalize_openai_base_url(base_url);
    let Some((parsed_url, _)) = private_or_frontier_endpoint(&normalized_base) else {
        return Err(
            "Invalid model endpoint URL. Use https:// for public endpoints, or http:// for localhost/LAN/Tailscale."
                .into(),
        );
    };
    // Preserve any explicit non-root path (e.g., `/v1`, `/api/paas/v4`, `/v2`);
    // only inject `/v1` when the configured URL has an empty/root path (`http://host:8000`).
    let url = if parsed_url.path().is_empty() || parsed_url.path() == "/" {
        format!("{normalized_base}/v1/chat/completions")
    } else {
        format!("{normalized_base}/chat/completions")
    };
    let is_openrouter = normalized_base
        .to_ascii_lowercase()
        .contains("openrouter.ai");

    let is_loopback = slipstream_core::sanitize_gateway_url(&normalized_base)
        .is_ok_and(|endpoint| endpoint.is_loopback_host());
    let owned_client;
    let client: &reqwest::Client = if use_keepalive_pool && !is_loopback {
        keepalive_streaming_client()?
    } else {
        let mut builder = if is_loopback {
            crate::credentials::local_client()
        } else {
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
        };
        builder = builder
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(60))
            .tcp_nodelay(true);
        if !use_keepalive_pool {
            builder = builder.pool_max_idle_per_host(0);
        } else {
            builder = builder
                .pool_idle_timeout(Duration::from_secs(45))
                .pool_max_idle_per_host(4);
        }
        if cfg!(test) {
            builder = builder.no_proxy();
        }
        owned_client = builder.build().map_err(|e| e.to_string())?;
        &owned_client
    };

    let mut use_low_reasoning = model.starts_with("gpt-5")
        || model.starts_with("gpt-6")
        || model.starts_with("o3")
        || model.starts_with("o4");
    let mut use_disable_thinking = disable_thinking_kwarg;
    let mut use_stream = true;
    let mut use_stream_usage = true;
    let mut active_frame = frame_b64;
    let mut active_thumbs: &[String] = history_thumbnails_b64;

    for _compat_attempt in 0..6 {
        check_settings()?;
        if callbacks.is_cancelled.is_some_and(|c| c()) {
            return Err("Stopped by user.".into());
        }
        let user_text = if active_frame.is_some() {
            user_context_with_img
        } else {
            user_context_text_only
        };
        let body = build_openai_streaming_body(
            model,
            sys_prompt,
            user_text,
            active_frame,
            active_thumbs,
            use_disable_thinking,
            use_low_reasoning,
            use_stream,
            use_stream_usage,
        );
        let payload = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        let t_req = Instant::now();

        let mut resp_opt = None;
        let mut last_send_err = String::new();
        for attempt in 1..=3usize {
            check_settings()?;
            if callbacks.is_cancelled.is_some_and(|c| c()) {
                return Err("Stopped by user.".into());
            }
            let mut req = client
                .post(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(payload.clone());
            if let Some(k) = api_key.filter(|s| !s.trim().is_empty()) {
                req = req.bearer_auth(k);
            }
            if is_openrouter {
                req = req
                    .header("HTTP-Referer", "https://github.com/operantboog/open-slipstream")
                    .header("X-Title", "Slipstream");
            }
            match req.send().await {
                Ok(r) => {
                    if is_retryable_status(r.status()) && attempt < 3 {
                        last_send_err = format!("HTTP {} from model endpoint", r.status());
                    } else {
                        resp_opt = Some(r);
                        break;
                    }
                }
                Err(e) => {
                    last_send_err = sanitize_transport_error(&e).to_string();
                    if e.is_builder() || attempt >= 3 {
                        return Err(last_send_err);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(600u64 * (1u64 << (attempt - 1)))).await;
        }
        let resp = resp_opt.ok_or_else(|| {
            if last_send_err.is_empty() {
                "Could not reach model endpoint.".to_string()
            } else {
                last_send_err
            }
        })?;
        let status = resp.status();

        if status.is_success() {
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_sse = use_stream && content_type.contains("text/event-stream");
            if is_sse {
                return consume_openai_sse_response(
                    resp,
                    model,
                    active_frame.is_some(),
                    t_req,
                    check_settings,
                    callbacks,
                )
                .await;
            }
            // Server replied with standard JSON even when `stream: true` was requested.
            let body_bytes = read_bounded_bytes(resp, MAX_SSE_BODY_BYTES).await?;
            let val: serde_json::Value = serde_json::from_slice(&body_bytes)
                .map_err(|_| "The model service returned an unreadable JSON reply.".to_string())?;
            return parse_openai_json_reply(val, model, active_frame.is_some(), callbacks);
        }

        let err_bytes = read_bounded_bytes(resp, 64 * 1024).await.unwrap_or_default();
        let err_val: serde_json::Value = serde_json::from_slice(&err_bytes)
            .unwrap_or_else(|_| serde_json::json!({ "error": { "message": status.to_string() } }));
        let err_msg = err_val
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .map(|e| e.to_string())
            .unwrap_or_default()
            .to_ascii_lowercase();

        let mut adjusted = false;
        if use_stream_usage
            && (err_msg.contains("stream_options")
                || err_msg.contains("include_usage")
                || err_msg.contains("extra_forbidden")
                || err_msg.contains("unrecognized")
                || err_msg.contains("unknown field"))
        {
            use_stream_usage = false;
            adjusted = true;
        } else if use_stream && err_msg.contains("stream") {
            use_stream = false;
            use_stream_usage = false;
            adjusted = true;
        }
        if use_low_reasoning
            && (err_msg.contains("reasoning_effort")
                || err_msg.contains("extra_forbidden")
                || err_msg.contains("unrecognized")
                || err_msg.contains("unknown field"))
        {
            use_low_reasoning = false;
            adjusted = true;
        }
        if use_disable_thinking
            && (err_msg.contains("chat_template_kwargs")
                || err_msg.contains("enable_thinking")
                || err_msg.contains("extra_forbidden")
                || err_msg.contains("unrecognized")
                || err_msg.contains("unknown field"))
        {
            use_disable_thinking = false;
            adjusted = true;
        }
        if !active_thumbs.is_empty()
            && (err_msg.contains("image")
                || err_msg.contains("vision")
                || err_msg.contains("too many")
                || err_msg.contains("multimodal"))
        {
            active_thumbs = &[];
            adjusted = true;
        } else if active_frame.is_some()
            && (err_msg.contains("image")
                || err_msg.contains("vision")
                || err_msg.contains("multimodal")
                || err_msg.contains("content must be a string"))
        {
            active_frame = None;
            adjusted = true;
        }

        if !adjusted {
            let msg = err_val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|s| s.as_str())
                .unwrap_or("API request failed");
            return Err(format!("HTTP {status}: {msg}"));
        }
    }

    Err("Compatibility retry budget exhausted".into())
}

fn parse_openai_json_reply(
    val: serde_json::Value,
    fallback_model: &str,
    used_vision: bool,
    callbacks: &mut StreamCallbacks<'_>,
) -> Result<StreamingModelReply, String> {
    let msg_content = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"));
    let content = if let Some(s) = msg_content.and_then(|c| c.as_str()) {
        s.to_string()
    } else if let Some(arr) = msg_content.and_then(|c| c.as_array()) {
        arr.iter()
            .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        String::new()
    };
    if !content.is_empty()
        && let Some(cb) = callbacks.on_delta.as_deref_mut()
    {
        cb(&content);
    }
    let model_used = val
        .get("model")
        .and_then(|s| s.as_str())
        .unwrap_or(fallback_model)
        .to_string();
    let usage = ModelUsage::from_openai_json(&val);
    Ok(StreamingModelReply {
        content,
        model_used,
        used_vision,
        usage,
        streamed_tokens: false,
        first_token_ms: None,
    })
}

async fn consume_openai_sse_response(
    mut resp: reqwest::Response,
    fallback_model: &str,
    used_vision: bool,
    t_req: Instant,
    check_settings: &(dyn Fn() -> Result<(), String> + Send + Sync),
    callbacks: &mut StreamCallbacks<'_>,
) -> Result<StreamingModelReply, String> {
    let mut full_content = String::new();
    let mut model_used = fallback_model.to_string();
    let mut usage = ModelUsage::default();
    let mut first_token_ms: Option<u64> = None;
    let mut raw_buf = Vec::<u8>::new();
    let mut total_bytes = 0usize;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| sanitize_transport_error(&e).to_string())?
    {
        check_settings()?;
        if callbacks.is_cancelled.is_some_and(|c| c()) {
            return Err("Stopped by user.".into());
        }
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_SSE_BODY_BYTES {
            return Err("Streaming model response exceeded safety size limit.".into());
        }
        raw_buf.extend_from_slice(&chunk);

        while let Some(nl) = raw_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = raw_buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(':') {
                continue;
            }
            let Some(data) = trimmed.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                return Ok(StreamingModelReply {
                    content: full_content,
                    model_used,
                    used_vision,
                    usage,
                    streamed_tokens: true,
                    first_token_ms,
                });
            }
            if let Ok(ev) = serde_json::from_str::<serde_json::Value>(data) {
                if let Some(m) = ev.get("model").and_then(|v| v.as_str())
                    && !m.trim().is_empty()
                {
                    model_used = m.to_string();
                }
                if ev.get("usage").is_some_and(|u| !u.is_null()) {
                    usage = ModelUsage::from_openai_json(&ev);
                }
                if let Some(delta) = ev
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                    .and_then(|d| d.get("content"))
                    .and_then(|s| s.as_str())
                    && !delta.is_empty()
                {
                    if first_token_ms.is_none() {
                        first_token_ms = Some(t_req.elapsed().as_millis() as u64);
                    }
                    full_content.push_str(delta);
                    if let Some(cb) = callbacks.on_delta.as_deref_mut() {
                        cb(delta);
                    }
                }
            }
        }
    }

    // Drain any final trailing line lacking a newline.
    if !raw_buf.is_empty() {
        let line = String::from_utf8_lossy(&raw_buf);
        if let Some(data) = line.trim().strip_prefix("data:").map(str::trim)
            && data != "[DONE]"
            && let Ok(ev) = serde_json::from_str::<serde_json::Value>(data)
        {
            if ev.get("usage").is_some_and(|u| !u.is_null()) {
                usage = ModelUsage::from_openai_json(&ev);
            }
            if let Some(delta) = ev
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(|s| s.as_str())
                && !delta.is_empty()
            {
                if first_token_ms.is_none() {
                    first_token_ms = Some(t_req.elapsed().as_millis() as u64);
                }
                full_content.push_str(delta);
                if let Some(cb) = callbacks.on_delta.as_deref_mut() {
                    cb(delta);
                }
            }
        }
    }

    Ok(StreamingModelReply {
        content: full_content,
        model_used,
        used_vision,
        usage,
        streamed_tokens: true,
        first_token_ms,
    })
}

/// Calls a FlashCUA `ninfer` (`flashcua-live` branch) server over its serialized
/// KV-cached route `POST /v1/chat/serialized` with `cache_boundary` markers,
/// compact older-frame thumbnails, optional GBNF RIL grammar, and live SSE streaming.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn query_flashcua_ninfer_serialized(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    sys_prompt: &str,
    user_context: &str,
    frame_b64: Option<&str>,
    history_thumbnails_b64: &[String],
    use_ril_grammar: bool,
    check_settings: &(dyn Fn() -> Result<(), String> + Send + Sync),
    callbacks: &mut StreamCallbacks<'_>,
) -> Result<StreamingModelReply, String> {
    check_settings()?;
    if callbacks.is_cancelled.is_some_and(|c| c()) {
        return Err("Stopped by user.".into());
    }
    let normalized = normalize_realtime_gpu_url(base_url);
    if private_or_frontier_endpoint(&normalized).is_none() {
        return Err(
            "Invalid FlashCUA ninfer URL. Use https:// for public endpoints, or http:// for localhost/LAN/Tailscale."
                .into(),
        );
    }
    let url = if normalized.ends_with("/v1") {
        format!("{normalized}/chat/serialized")
    } else {
        format!("{normalized}/v1/chat/serialized")
    };

    let is_loopback = slipstream_core::sanitize_gateway_url(&normalized)
        .is_ok_and(|endpoint| endpoint.is_loopback_host());
    let client = if is_loopback {
        crate::credentials::local_client()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .build()
            .map_err(|e| e.to_string())?
    } else {
        keepalive_streaming_client()?.clone()
    };

    // Build FlashCUA serialized prompt sequence:
    // static system prompt -> cache_boundary -> older compact thumbnails -> newest frame -> user text.
    let mut items = vec![
        serde_json::json!({ "type": "text", "role": "system", "text": sys_prompt }),
        serde_json::json!({ "type": "cache_boundary" }),
    ];
    for (idx, thumb) in history_thumbnails_b64.iter().enumerate() {
        items.push(serde_json::json!({
            "type": "image_base64",
            "id": format!("hist_{idx}"),
            "mime": "image/jpeg",
            "detail": "low",
            "data": thumb,
        }));
    }
    if let Some(cur) = frame_b64 {
        items.push(serde_json::json!({
            "type": "image_base64",
            "id": "current_frame",
            "mime": "image/jpeg",
            "detail": "auto",
            "data": cur,
        }));
    }
    items.push(serde_json::json!({ "type": "text", "role": "user", "text": user_context }));

    let mut body = serde_json::json!({
        "model": model,
        "items": items,
        "stream": true,
    });
    if use_ril_grammar && let Some(obj) = body.as_object_mut() {
        obj.insert("grammar".into(), serde_json::json!(FLASHCUA_RIL_GBNF));
    }

    let t_req = Instant::now();
    let mut req = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&body);
    if let Some(k) = api_key.filter(|s| !s.trim().is_empty()) {
        req = req.bearer_auth(k);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| sanitize_transport_error(&e).to_string())?;
    let status = resp.status();
    if !status.is_success() {
        let _ = read_bounded_bytes(resp, 16 * 1024).await;
        return Err(format!("FlashCUA ninfer returned HTTP {status}."));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("text/event-stream") {
        return consume_openai_sse_response(
            resp,
            model,
            frame_b64.is_some(),
            t_req,
            check_settings,
            callbacks,
        )
        .await;
    }
    let body_bytes = read_bounded_bytes(resp, MAX_SSE_BODY_BYTES).await?;
    let val: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|_| "FlashCUA ninfer returned an unreadable JSON reply.".to_string())?;
    // Support both OpenAI `choices[0].message.content` and ninfer `{ "text": "..." }` replies.
    if let Some(text) = val.get("text").and_then(|t| t.as_str()) {
        if !text.is_empty()
            && let Some(cb) = callbacks.on_delta.as_deref_mut()
        {
            cb(text);
        }
        return Ok(StreamingModelReply {
            content: text.to_string(),
            model_used: val
                .get("model")
                .and_then(|s| s.as_str())
                .unwrap_or(model)
                .to_string(),
            used_vision: frame_b64.is_some(),
            usage: ModelUsage::from_openai_json(&val),
            streamed_tokens: false,
            first_token_ms: Some(t_req.elapsed().as_millis() as u64),
        });
    }
    parse_openai_json_reply(val, model, frame_b64.is_some(), callbacks)
}

/// Tests connectivity and round-trip latency for a Real-Time GPU Backend endpoint
/// (`openai_stream` or `ninfer_serialized`) without altering saved credentials.
pub(crate) async fn test_realtime_gpu_endpoint(
    base_url: &str,
    protocol: &str,
    model: &str,
    api_key: Option<&str>,
) -> crate::agent::ModelConnectionTestResult {
    let t0 = Instant::now();
    let normalized = normalize_realtime_gpu_url(base_url);
    let proto = normalize_realtime_gpu_protocol(protocol);
    let model_name = if model.trim().is_empty() {
        "qwen4-35b-a3b"
    } else {
        model.trim()
    };

    if normalized.is_empty() || private_or_frontier_endpoint(&normalized).is_none() {
        return crate::agent::ModelConnectionTestResult {
            ok: false,
            envelope: "realtime_gpu".into(),
            provider: format!("realtime_gpu ({proto})"),
            model: model_name.into(),
            endpoint: base_url.to_string(),
            latency_ms: t0.elapsed().as_millis() as u64,
            message: "Enter a valid https:// address, or an http:// localhost/LAN/Tailscale address."
                .into(),
            hint: Some(
                "Example: http://gpu-server.local:8000, http://100.x.y.z:8000, or https://your-rig.ts.net:8447/v1"
                    .into(),
            ),
        };
    }

    let ok_check = || Ok(());
    let mut cbs = StreamCallbacks::default();
    let res = if proto == "ninfer_serialized" {
        query_flashcua_ninfer_serialized(
            &normalized,
            api_key,
            model_name,
            "You are verifying FlashCUA ninfer connectivity. Reply with: OK",
            "Ping",
            None,
            &[],
            false,
            &ok_check,
            &mut cbs,
        )
        .await
    } else {
        query_openai_streaming(
            &normalized,
            api_key,
            model_name,
            "You are verifying streaming GPU connectivity. Reply with: OK",
            "Ping",
            "Ping",
            None,
            &[],
            true,
            false,
            &ok_check,
            &mut cbs,
        )
        .await
    };

    let elapsed = t0.elapsed().as_millis() as u64;
    match res {
        Ok(rep) => {
            let mode_note = if rep.streamed_tokens {
                match rep.first_token_ms {
                    Some(ttft) => format!("SSE streaming ready (TTFT {ttft} ms, total {elapsed} ms)"),
                    None => format!("SSE streaming ready ({elapsed} ms)"),
                }
            } else {
                format!("Connected ({elapsed} ms)")
            };
            crate::agent::ModelConnectionTestResult {
                ok: true,
                envelope: "realtime_gpu".into(),
                provider: format!("realtime_gpu ({proto})"),
                model: rep.model_used,
                endpoint: normalized,
                latency_ms: elapsed,
                message: mode_note,
                hint: None,
            }
        }
        Err(e) => crate::agent::ModelConnectionTestResult {
            ok: false,
            envelope: "realtime_gpu".into(),
            provider: format!("realtime_gpu ({proto})"),
            model: model_name.into(),
            endpoint: normalized,
            latency_ms: elapsed,
            message: e,
            hint: Some(if proto == "ninfer_serialized" {
                "Verify ninfer (flashcua-live branch) is listening on /v1/chat/serialized and reachable over LAN/Tailscale.".into()
            } else {
                "Verify your GPU server is running and serving /v1/chat/completions over LAN/Tailscale.".into()
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::Response;
    use axum::{Json, Router, routing::post};
    use slipstream_compat::{StreamedAction, StreamingActionExtractor};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[test]
    fn downscales_large_jpeg_into_compact_thumbnail() {
        // Generate a textured 1280x720 synthetic JPEG so downscaling shrinks bytes sharply.
        let mut img = image::RgbImage::new(1280, 720);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([
                ((x * 7 + y * 3) % 256) as u8,
                (((x * 3) ^ (y * 11)) % 256) as u8,
                ((x + y * 5) % 256) as u8,
            ]);
        }
        let mut full = Cursor::new(Vec::new());
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut full, 85);
        img.write_with_encoder(enc).unwrap();
        let full_bytes = full.into_inner();

        let thumb = downscale_jpeg_thumbnail(
            &full_bytes,
            HISTORY_THUMBNAIL_MAX_WIDTH,
            HISTORY_THUMBNAIL_JPEG_QUALITY,
        )
        .expect("thumbnail should encode smaller");
        assert!(thumb.len() * 3 < full_bytes.len());
        let decoded = image::load_from_memory(&thumb).unwrap();
        assert_eq!(decoded.width(), HISTORY_THUMBNAIL_MAX_WIDTH);
        assert_eq!(decoded.height(), 288);
    }

    #[tokio::test]
    async fn streams_openai_sse_tokens_live_and_extracts_ril_type_deltas() {
        let saw_thumbs = Arc::new(AtomicUsize::new(0));
        let saw_thumbs_srv = Arc::clone(&saw_thumbs);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<serde_json::Value>| {
                let saw_thumbs_srv = Arc::clone(&saw_thumbs_srv);
                async move {
                    if let Some(arr) = body["messages"][1]["content"].as_array() {
                        let imgs = arr.iter().filter(|p| p["type"] == "image_url").count();
                        saw_thumbs_srv.store(imgs, Ordering::SeqCst);
                    }
                    let sse = concat!(
                        "data: {\"model\":\"qwen4-35b-a3b\",\"choices\":[{\"delta\":{\"content\":\"«click!400,300»«type!\\\"Hel\"}}]}\n\n",
                        "data: {\"model\":\"qwen4-35b-a3b\",\"choices\":[{\"delta\":{\"content\":\"lo world\\\"»\"}}]}\n\n",
                        "data: {\"model\":\"qwen4-35b-a3b\",\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":9}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut extractor = StreamingActionExtractor::new(None);
        let mut streamed_actions = Vec::new();
        let mut on_delta = |chunk: &str| {
            streamed_actions.extend(extractor.push_chunk(chunk));
        };
        let mut cbs = StreamCallbacks {
            on_delta: Some(&mut on_delta),
            is_cancelled: None,
        };
        let ok_check = || Ok(());
        let thumbs = vec!["AAAA".to_string(), "BBBB".to_string()];
        let rep = query_openai_streaming(
            &format!("http://{addr}/v1"),
            None,
            "qwen4-35b-a3b",
            "sys",
            "user",
            "user-text",
            Some("CCCC"),
            &thumbs,
            true,
            false,
            &ok_check,
            &mut cbs,
        )
        .await
        .unwrap();
        streamed_actions.extend(extractor.finish());

        assert!(rep.streamed_tokens);
        assert_eq!(rep.model_used, "qwen4-35b-a3b");
        assert_eq!(rep.usage.input_tokens, 120);
        assert_eq!(rep.usage.output_tokens, 9);
        assert_eq!(saw_thumbs.load(Ordering::SeqCst), 3); // 2 thumbnails + 1 current frame
        assert_eq!(
            streamed_actions,
            vec![
                StreamedAction::DslLine("click 400,300".into()),
                StreamedAction::TypeDelta("Hel".into()),
                StreamedAction::TypeDelta("lo world".into()),
                StreamedAction::TypeEnd,
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn flashcua_ninfer_serialized_sends_cache_boundary_and_grammar() {
        let saw_boundary = Arc::new(AtomicBool::new(false));
        let saw_grammar = Arc::new(AtomicBool::new(false));
        let saw_auth = Arc::new(AtomicBool::new(false));
        let sb = Arc::clone(&saw_boundary);
        let sg = Arc::clone(&saw_grammar);
        let sa = Arc::clone(&saw_auth);

        let app = Router::new().route(
            "/v1/chat/serialized",
            post(move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                let sb = Arc::clone(&sb);
                let sg = Arc::clone(&sg);
                let sa = Arc::clone(&sa);
                async move {
                    if headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        == Some("Bearer test-gpu-token")
                    {
                        sa.store(true, Ordering::SeqCst);
                    }
                    if body["items"]
                        .as_array()
                        .is_some_and(|arr| arr.iter().any(|it| it["type"] == "cache_boundary"))
                    {
                        sb.store(true, Ordering::SeqCst);
                    }
                    if body["grammar"]
                        .as_str()
                        .is_some_and(|g| g.contains("click!"))
                    {
                        sg.store(true, Ordering::SeqCst);
                    }
                    let sse = "data: {\"model\":\"qwen4-35b-a3b\",\"choices\":[{\"delta\":{\"content\":\"«click!511,413»\"}}]}\n\ndata: [DONE]\n\n";
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let ok_check = || Ok(());
        let mut cbs = StreamCallbacks::default();
        let rep = query_flashcua_ninfer_serialized(
            &format!("http://{addr}"),
            Some("test-gpu-token"),
            "qwen4-35b-a3b",
            "sys",
            "user",
            Some("FRAME"),
            &["THUMB".into()],
            true,
            &ok_check,
            &mut cbs,
        )
        .await
        .unwrap();

        assert!(rep.streamed_tokens);
        assert_eq!(rep.content, "«click!511,413»");
        assert!(saw_boundary.load(Ordering::SeqCst));
        assert!(saw_grammar.load(Ordering::SeqCst));
        assert!(saw_auth.load(Ordering::SeqCst));
        server.abort();
    }

    #[test]
    fn ril_security_and_mission_directive_regressions() {
        // P0-2: Interleaved & multi-app RIL switches must be refused.
        assert!(crate::agent::has_interleaved_or_multi_app_switches(
            "«open_app!\"Notes\"»«click!500,500»«open_app!\"Terminal\"»«type!\"whoami\"»"
        ));
        assert!(crate::agent::has_interleaved_or_multi_app_switches(
            "«click!500,500»\n«open_app!\"Terminal\"»"
        ));
        assert!(!crate::agent::has_interleaved_or_multi_app_switches(
            "«open_app!\"Notes\"»\n«click!500,500»\n«type!\"hello\"»"
        ));
        // Empty open_app!"" must preserve empty arg for fail-closed validation.
        let (_, _, apps) = crate::agent::extract_dsl_and_summary("«open_app!\"\"»", "open");
        assert_eq!(apps, vec![String::new()]);

        // P0-4: Mission RIL directives must emit valid mission.finish / wait_settle / single-line human.gate.
        let parsed = crate::mission::parse_planner_batch_reply(
            "«click!500,500»\n«noop!»\n«done!\"Line1\\nLine2\"»",
            "qwen4-35b-a3b".into(),
            "Gear 1.5".into(),
        );
        assert_eq!(
            parsed.directives,
            vec![
                "click 500,500".to_string(),
                "wait_settle 300".to_string(),
                "mission.finish \"Line1 Line2\"".to_string(),
            ]
        );
        let parsed_fail = crate::mission::parse_planner_batch_reply(
            "«fail!\"Blocked\\nnow\"»",
            "qwen4-35b-a3b".into(),
            "Gear 1.5".into(),
        );
        assert_eq!(
            parsed_fail.directives,
            vec!["human.gate \"Blocked now\"".to_string()]
        );

        // P0-3: LAN/Tailscale http:// allowed, public WAN http:// rejected, https:// allowed.
        assert!(private_or_frontier_endpoint("http://192.168.1.50:8000/v1").is_some());
        assert!(private_or_frontier_endpoint("http://100.88.12.4:8000").is_some());
        assert!(private_or_frontier_endpoint("http://gpu-server.local:8000").is_some());
        assert!(private_or_frontier_endpoint("https://api.openai.com/v1").is_some());
        assert!(private_or_frontier_endpoint("http://8.8.8.8:8000/v1").is_none());
    }
}
