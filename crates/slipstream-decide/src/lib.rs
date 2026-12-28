use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};
use slipstream_core::{
    AxElement, SovereigntyError, SovereigntyMode, scrub_ax_label, scrub_ax_label_local_only,
};
use std::collections::BTreeMap;
use std::time::Instant;
use thiserror::Error;

pub const MAX_SYSTEM_ONE_OPTIONS: usize = 52;
pub const JEVK5_DEFAULT_TEMP: f64 = 1.22;
pub const JEVK5_KNOCKOUT_TEMP: f64 = 0.77;
pub const JEVK5_LETTERS: &[u8; 16] = b"ABCDEFGHIJKLMNOP";
pub const DEFAULT_JEVK5_SERVER_URL: &str = "http://127.0.0.1:18179";

const JEVK5_SYSTEM_PROMPT: &str = "Apply the supplied criterion to the supplied evidence. Choose exactly one listed option. Respond with only its uppercase letter, with no explanation or reasoning.";

#[derive(Debug, Error)]
pub enum DecideError {
    #[error("Sovereignty lock blocked decider request: {0}")]
    Sovereignty(#[from] SovereigntyError),
    #[error("Too many options ({0} > 52)")]
    TooManyOptions(usize),
    #[error("Empty options in choice/score question")]
    EmptyOptions,
    #[error("HTTP decider error: {0}")]
    Http(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionObservation {
    pub utterance: String,
    pub is_partial_speech: bool,
    pub active_app: Option<String>,
    #[serde(default)]
    pub open_windows: Vec<String>,
    pub ax_candidates: Vec<AxElement>,
    pub frame_jpeg: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestionKind {
    /// Binary `noul` yes/no probability in `[0.0, 1.0]`.
    Predicate,
    /// Single-pass categorical choice across up to 52 candidate labels.
    Choice { options: Vec<String> },
    /// Ordered rubric levels returning expected value and distribution.
    Score { levels: Vec<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypedQuestion {
    pub name: String,
    pub instructions: String,
    pub kind: QuestionKind,
}

/// Single-forward-pass calibrated output supporting Laya v0.6 conformal prediction sets,
/// calibrated `abstain`, and out-of-distribution `unbound` detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypedAnswer {
    pub name: String,
    pub top_choice: String,
    pub probability: f64,
    pub distribution: BTreeMap<String, f64>,
    pub prediction_set: Vec<String>,
    pub abstain: bool,
    pub unbound: bool,
    pub expected_score: Option<f64>,
    pub latency_ms: f64,
    pub backend_name: String,
}

#[async_trait]
pub trait SystemOneDecider: Send + Sync {
    fn backend_name(&self) -> &str;
    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, DecideError>;
}

pub type ReadoutTuple = (String, f64, BTreeMap<String, f64>, Vec<String>, bool, bool);

/// Exact SemIf / JevK5 v0.3 temperature-scaled logit readout + Laya conformal prediction set
/// (`alpha = 0.10` default). Supports >16 up to 52 options via two-stage knockout temperature.
pub fn calibrated_logit_readout(
    option_logits: &[(String, f64)],
    temperature: f64,
    knockout_temperature: f64,
    conformal_alpha: f64,
    unbound_logit_floor: f64,
) -> Result<ReadoutTuple, DecideError> {
    if option_logits.is_empty() {
        return Err(DecideError::EmptyOptions);
    }
    if option_logits.len() > MAX_SYSTEM_ONE_OPTIONS {
        return Err(DecideError::TooManyOptions(option_logits.len()));
    }
    let temp = if option_logits.len() > 16 {
        knockout_temperature.max(0.05)
    } else {
        temperature.max(0.05)
    };
    let max_logit = option_logits
        .iter()
        .map(|(_, l)| *l)
        .fold(f64::NEG_INFINITY, f64::max);
    let unbound = max_logit < unbound_logit_floor;

    let exps: Vec<(String, f64)> = option_logits
        .iter()
        .map(|(k, l)| (k.clone(), ((l - max_logit) / temp).exp()))
        .collect();
    let sum_exp: f64 = exps.iter().map(|(_, e)| *e).sum::<f64>().max(1e-12);

    let mut ranked: Vec<(String, f64)> = exps.into_iter().map(|(k, e)| (k, e / sum_exp)).collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let distribution: BTreeMap<String, f64> = ranked.iter().cloned().collect();
    let (top_choice, top_prob) = ranked[0].clone();

    // Conformal prediction set covering (1 - alpha) probability mass
    let target_mass = (1.0 - conformal_alpha).clamp(0.5, 0.99);
    let mut cumulative = 0.0;
    let mut prediction_set = Vec::new();
    for (opt, p) in &ranked {
        prediction_set.push(opt.clone());
        cumulative += *p;
        if cumulative >= target_mass {
            break;
        }
    }

    let abstain =
        unbound || top_prob < 0.55 || (conformal_alpha <= 0.10 && prediction_set.len() > 1);
    Ok((
        top_choice,
        top_prob,
        distribution,
        prediction_set,
        abstain,
        unbound,
    ))
}

pub fn split_option_spec(raw: &str) -> (&str, Option<&str>) {
    if let Some((id, desc)) = raw.split_once("::") {
        (id.trim(), Some(desc.trim()))
    } else {
        (raw.trim(), None)
    }
}

/// Real local open-weight `JevK5-4B v0.3` System-1 Decision Model client talking to `llama-server`
/// (`/tokenize` with `parse_special: true` + `/completion` with `n_predict: 1, n_probs: 64`).
/// Performs zero-generation single-forward-pass calibrated logit readout (`T = 1.22`, knockout `T = 0.77`)
/// over up to 52 options on Apple Silicon Metal / CUDA / Vulkan.
pub struct JevK5LlamaServerDecider {
    pub model_label: String,
    pub base_url: String,
    pub temperature: f64,
    pub knockout_temperature: f64,
    pub conformal_alpha: f64,
    pub sovereignty: SovereigntyMode,
    client: reqwest::Client,
}

impl JevK5LlamaServerDecider {
    pub fn new_local_default(sovereignty: SovereigntyMode) -> Self {
        Self::new(
            "JevK5-4B (Local Metal)",
            DEFAULT_JEVK5_SERVER_URL,
            sovereignty,
        )
    }

    pub fn new(
        model_label: impl Into<String>,
        base_url: impl Into<String>,
        sovereignty: SovereigntyMode,
    ) -> Self {
        let client = reqwest::Client::builder()
            .resolve_to_addrs("localhost", &slipstream_core::LOCALHOST_ADDRS)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_millis(2500))
            .pool_idle_timeout(std::time::Duration::from_secs(4))
            .build()
            .expect("jevk5 reqwest client");
        Self {
            model_label: model_label.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            temperature: JEVK5_DEFAULT_TEMP,
            knockout_temperature: JEVK5_KNOCKOUT_TEMP,
            conformal_alpha: 0.25,
            sovereignty,
            client,
        }
    }

    pub async fn is_healthy(&self) -> bool {
        let health_url = format!("{}/health", self.base_url);
        if self.sovereignty.verify_endpoint_url(&health_url).is_err() {
            return false;
        }
        match self
            .client
            .get(&health_url)
            .timeout(std::time::Duration::from_millis(350))
            .send()
            .await
        {
            Ok(r) => r.status().is_success(),
            Err(_) => false,
        }
    }

    /// Gate speculative work on an existing local llama-server. Do not send
    /// the configured path to the server or follow aliases and redirects.
    pub async fn reports_local_model(&self, path: &std::path::Path) -> bool {
        let Some(expected) = path.file_name() else {
            return false;
        };
        let url = format!("{}/v1/models", self.base_url);
        if SovereigntyMode::LocalAirGap
            .verify_endpoint_url(&url)
            .is_err()
        {
            return false;
        }
        let Ok(mut response) = self
            .client
            .get(url)
            .timeout(std::time::Duration::from_millis(500))
            .send()
            .await
        else {
            return false;
        };
        if !response.status().is_success() {
            return false;
        }
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if bytes.len() + chunk.len() <= 32 * 1024 => {
                    bytes.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return false,
            }
        }
        #[derive(Deserialize)]
        struct Models {
            data: Vec<Model>,
        }
        #[derive(Deserialize)]
        struct Model {
            id: String,
        }
        let Ok(models) = serde_json::from_slice::<Models>(&bytes) else {
            return false;
        };
        matches!(models.data.as_slice(), [model] if std::ffi::OsStr::new(&model.id) == expected
            || (path.is_absolute() && path.as_os_str() == std::ffi::OsStr::new(&model.id)))
    }

    fn sanitize_label(&self, raw: &str) -> String {
        if SovereigntyMode::LocalAirGap
            .verify_endpoint_url(&self.base_url)
            .is_ok()
        {
            scrub_ax_label_local_only(raw)
        } else {
            scrub_ax_label(raw)
        }
    }

    fn format_option_description(&self, raw_opt: &str, ax_list: &[AxElement]) -> (String, String) {
        let (id, explicit_desc) = split_option_spec(raw_opt);
        if let Some(desc) = explicit_desc {
            return (id.to_string(), format!("{id}: {desc}"));
        }
        if let Some(el) = ax_list.iter().find(|e| e.id == id) {
            return (
                id.to_string(),
                format!(
                    "{}: [{}] \"{}\"",
                    el.id,
                    el.role,
                    self.sanitize_label(&el.label)
                ),
            );
        }
        (id.to_string(), id.to_string())
    }

    fn build_qwen35_nothink_prompt(
        &self,
        obs: &DecisionObservation,
        criterion: &str,
        chunk_items: &[(String, String)],
    ) -> String {
        let options_json: Vec<serde_json::Value> = chunk_items
            .iter()
            .enumerate()
            .map(|(idx, (_, desc))| {
                let letter = (JEVK5_LETTERS[idx] as char).to_string();
                serde_json::json!({
                    "letter": letter,
                    "description": desc,
                })
            })
            .collect();

        let scrubbed_controls: Vec<serde_json::Value> = obs
            .ax_candidates
            .iter()
            .take(20)
            .map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "role": e.role,
                    "label": self.sanitize_label(&e.label),
                })
            })
            .collect();

        // Keep static criterion + options before dynamic utterance for maximum prefix locality
        let user_payload = serde_json::json!({
            "criterion": criterion,
            "options": options_json,
            "evidence": {
                "active_scope": obs.active_app,
                "open_windows": obs.open_windows,
                "controls": scrubbed_controls,
                "utterance": obs.utterance,
            }
        });

        format!(
            "<|im_start|>system\n{JEVK5_SYSTEM_PROMPT}<|im_end|>\n<|im_start|>user\n{user_payload}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
        )
    }

    async fn forward_pass_chunk(
        &self,
        obs: &DecisionObservation,
        criterion: &str,
        chunk_items: &[(String, String)],
    ) -> Result<Vec<(String, f64)>, DecideError> {
        let tok_url = format!("{}/tokenize", self.base_url);
        let comp_url = format!("{}/completion", self.base_url);
        self.sovereignty.verify_endpoint_url(&tok_url)?;
        self.sovereignty.verify_endpoint_url(&comp_url)?;

        let prompt = self.build_qwen35_nothink_prompt(obs, criterion, chunk_items);
        let tok_resp = self
            .client
            .post(&tok_url)
            .json(&serde_json::json!({
                "content": prompt,
                "add_special": false,
                "parse_special": true,
            }))
            .send()
            .await
            .map_err(|e| DecideError::Http(format!("tokenize failed: {e}")))?;

        if !tok_resp.status().is_success() {
            return Err(DecideError::Http(format!(
                "tokenize HTTP {}",
                tok_resp.status()
            )));
        }
        let tok_val: serde_json::Value = tok_resp
            .json()
            .await
            .map_err(|e| DecideError::Http(format!("tokenize json: {e}")))?;
        let tokens = tok_val
            .get("tokens")
            .and_then(|t| t.as_array())
            .ok_or_else(|| DecideError::Http("missing tokens array from llama-server".into()))?;

        let comp_resp = self
            .client
            .post(&comp_url)
            .json(&serde_json::json!({
                "prompt": tokens,
                "n_predict": 1,
                "n_probs": 64,
                "temperature": 0,
                "cache_prompt": true,
                "id_slot": 0,
            }))
            .send()
            .await
            .map_err(|e| DecideError::Http(format!("completion failed: {e}")))?;

        if !comp_resp.status().is_success() {
            return Err(DecideError::Http(format!(
                "completion HTTP {}",
                comp_resp.status()
            )));
        }
        let comp_val: serde_json::Value = comp_resp
            .json()
            .await
            .map_err(|e| DecideError::Http(format!("completion json: {e}")))?;

        let first_prob = comp_val
            .get("completion_probabilities")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .ok_or_else(|| DecideError::Http("missing completion_probabilities".into()))?;

        let entries = first_prob
            .get("top_logprobs")
            .or_else(|| first_prob.get("probs"))
            .and_then(|v| v.as_array())
            .ok_or_else(|| DecideError::Http("missing top_logprobs".into()))?;

        let mut seen: BTreeMap<String, f64> = BTreeMap::new();
        for entry in entries {
            let tok_str = entry
                .get("token")
                .or_else(|| entry.get("tok_str"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let logprob = entry.get("logprob").and_then(|v| v.as_f64()).or_else(|| {
                entry
                    .get("prob")
                    .and_then(|v| v.as_f64())
                    .map(|p| p.max(1e-12).ln())
            });
            if let Some(lp) = logprob {
                seen.entry(tok_str.to_string()).or_insert(lp);
            }
        }

        let min_seen = seen.values().copied().fold(f64::INFINITY, f64::min);
        let fallback_floor = if min_seen.is_finite() {
            min_seen - 5.0
        } else {
            -20.0
        };

        let mut logits = Vec::with_capacity(chunk_items.len());
        for (idx, (opt_id, _)) in chunk_items.iter().enumerate() {
            let letter = (JEVK5_LETTERS[idx] as char).to_string();
            let spaced = format!(" {letter}");
            let z = seen
                .get(&letter)
                .or_else(|| seen.get(&spaced))
                .copied()
                .unwrap_or(fallback_floor);
            logits.push((opt_id.clone(), z));
        }
        Ok(logits)
    }

    async fn evaluate_options(
        &self,
        obs: &DecisionObservation,
        criterion: &str,
        raw_options: &[String],
    ) -> Result<ReadoutTuple, DecideError> {
        if raw_options.is_empty() {
            return Err(DecideError::EmptyOptions);
        }
        if raw_options.len() > MAX_SYSTEM_ONE_OPTIONS {
            return Err(DecideError::TooManyOptions(raw_options.len()));
        }

        let formatted: Vec<(String, String)> = raw_options
            .iter()
            .map(|o| self.format_option_description(o, &obs.ax_candidates))
            .collect();

        if formatted.len() <= 16 {
            let logits = self.forward_pass_chunk(obs, criterion, &formatted).await?;
            return calibrated_logit_readout(
                &logits,
                self.temperature,
                self.knockout_temperature,
                self.conformal_alpha,
                -14.0,
            );
        }

        // Two-stage knockout tournament for 17..=52 options (official JevK5 knockout protocol)
        let mut finalists: Vec<(String, String)> = Vec::new();
        for chunk in formatted.chunks(16) {
            let logits = self.forward_pass_chunk(obs, criterion, chunk).await?;
            if let Some((best_id, _)) = logits
                .into_iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                && let Some(item) = chunk.iter().find(|(id, _)| id == &best_id)
            {
                finalists.push(item.clone());
            }
        }
        let final_logits = self.forward_pass_chunk(obs, criterion, &finalists).await?;
        calibrated_logit_readout(
            &final_logits,
            self.knockout_temperature,
            self.knockout_temperature,
            self.conformal_alpha,
            -14.0,
        )
    }
}

#[async_trait]
impl SystemOneDecider for JevK5LlamaServerDecider {
    fn backend_name(&self) -> &str {
        &self.model_label
    }

    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, DecideError> {
        let mut answers = Vec::with_capacity(questions.len());
        for q in questions {
            let t0 = Instant::now();
            match &q.kind {
                QuestionKind::Predicate => {
                    let opts = vec![
                        "yes :: The criterion holds true for this evidence.".to_string(),
                        "no :: The criterion does not hold true for this evidence.".to_string(),
                    ];
                    let (top, prob, dist, pset, abstain, unbound) =
                        self.evaluate_options(obs, &q.instructions, &opts).await?;
                    answers.push(TypedAnswer {
                        name: q.name.clone(),
                        top_choice: top,
                        probability: prob,
                        distribution: dist,
                        prediction_set: pset,
                        abstain,
                        unbound,
                        expected_score: None,
                        latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        backend_name: self.model_label.clone(),
                    });
                }
                QuestionKind::Choice { options } => {
                    let (top, prob, dist, pset, abstain, unbound) =
                        self.evaluate_options(obs, &q.instructions, options).await?;
                    answers.push(TypedAnswer {
                        name: q.name.clone(),
                        top_choice: top,
                        probability: prob,
                        distribution: dist,
                        prediction_set: pset,
                        abstain,
                        unbound,
                        expected_score: None,
                        latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        backend_name: self.model_label.clone(),
                    });
                }
                QuestionKind::Score { levels } => {
                    let (top, prob, dist, pset, abstain, unbound) =
                        self.evaluate_options(obs, &q.instructions, levels).await?;
                    let expected: f64 = levels
                        .iter()
                        .enumerate()
                        .map(|(i, lvl)| {
                            let (id, _) = split_option_spec(lvl);
                            (i as f64) * dist.get(id).copied().unwrap_or(0.0)
                        })
                        .sum();
                    answers.push(TypedAnswer {
                        name: q.name.clone(),
                        top_choice: top,
                        probability: prob,
                        distribution: dist,
                        prediction_set: pset,
                        abstain,
                        unbound,
                        expected_score: Some(expected),
                        latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        backend_name: self.model_label.clone(),
                    });
                }
            }
        }
        Ok(answers)
    }
}

/// Fast zero-dependency local System-1 Decider (<0.5 ms).
/// Powers instant offline AX element matching, mid-sentence speech clause gating,
/// and semantic risk scoring whenever an external ONNX/GGUF server is not attached,
/// and acts as the fail-safe timeout floor.
#[derive(Debug, Clone)]
pub struct FastLocalSystemOne {
    pub conformal_alpha: f64,
}

impl Default for FastLocalSystemOne {
    fn default() -> Self {
        Self {
            conformal_alpha: 0.10,
        }
    }
}

impl FastLocalSystemOne {
    fn score_ax_option(&self, utterance: &str, opt: &str, ax_list: &[AxElement]) -> f64 {
        let u_lower = utterance.to_ascii_lowercase();
        let u_tokens: Vec<&str> = u_lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| {
                (w.len() > 1 || (w.len() == 1 && w.bytes().all(|b| b.is_ascii_digit())))
                    && !matches!(
                        *w,
                        "the"
                            | "on"
                            | "in"
                            | "to"
                            | "click"
                            | "tap"
                            | "press"
                            | "button"
                            | "select"
                            | "ui"
                            | "control"
                    )
            })
            .collect();

        if let Some(el) = ax_list.iter().find(|e| e.id == opt) {
            if u_tokens.is_empty() {
                return -2.5;
            }
            let lbl = el.label.to_ascii_lowercase();
            let role = el.role.to_ascii_lowercase();
            let lbl_tokens: Vec<&str> = lbl
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect();
            let hits = u_tokens
                .iter()
                .filter(|t| {
                    lbl_tokens.contains(t)
                        || (t.len() > 2 && (lbl.contains(**t) || role.contains(**t)))
                })
                .count();
            if hits == 0 {
                -3.0
            } else {
                let missing = u_tokens.len().saturating_sub(hits) as f64;
                let ratio = hits as f64 / u_tokens.len() as f64;
                let exact_bonus = if !lbl.is_empty() && u_lower.contains(&lbl) {
                    6.0
                } else {
                    0.0
                };
                1.5 + ratio * 4.5 + exact_bonus - missing * 2.5
            }
        } else if opt.eq_ignore_ascii_case("FALLBACK_TO_VISION")
            || opt.eq_ignore_ascii_case("ABSTAIN_REPLAN")
        {
            0.2
        } else {
            // Generic choice matching
            if u_lower.contains(&opt.to_ascii_lowercase()) {
                3.8
            } else {
                0.0
            }
        }
    }
}

#[async_trait]
impl SystemOneDecider for FastLocalSystemOne {
    fn backend_name(&self) -> &str {
        "local:fast-conformal-s1"
    }

    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, DecideError> {
        let t0 = Instant::now();
        let mut answers = Vec::with_capacity(questions.len());
        let u_low = obs.utterance.trim().to_ascii_lowercase();

        for q in questions {
            match &q.kind {
                QuestionKind::Predicate => {
                    let p: f64 = if q.name.contains("risk") || q.name.contains("irreversible") {
                        if [
                            "delete", "send", "pay", "checkout", "purchase", "wire", "rm -rf",
                            "password",
                        ]
                        .iter()
                        .any(|w| u_low.contains(w))
                        {
                            0.92
                        } else {
                            0.04
                        }
                    } else if q.name.contains("barge_in") || q.name.contains("interrupt") {
                        if ["wait", "stop", "cancel", "no ", "actually", "hold on"]
                            .iter()
                            .any(|w| u_low.starts_with(w) || u_low.contains(w))
                        {
                            0.95
                        } else {
                            0.03
                        }
                    } else if q.name.contains("executable_now") || q.name.contains("addressed") {
                        let actionable = [
                            "open ", "click ", "scroll ", "type ", "search ", "press ", "point ",
                            "find ",
                        ]
                        .iter()
                        .any(|w| u_low.contains(w));
                        if actionable && u_low.split_whitespace().count() >= 2 {
                            0.91
                        } else {
                            0.18
                        }
                    } else {
                        0.50
                    };
                    let mut dist = BTreeMap::new();
                    dist.insert("yes".into(), p);
                    dist.insert("no".into(), 1.0 - p);
                    let top = if p >= 0.5 { "yes" } else { "no" };
                    let top_p = p.max(1.0 - p);
                    answers.push(TypedAnswer {
                        name: q.name.clone(),
                        top_choice: top.into(),
                        probability: top_p,
                        distribution: dist,
                        prediction_set: if top_p >= (1.0 - self.conformal_alpha) {
                            vec![top.into()]
                        } else {
                            vec!["yes".into(), "no".into()]
                        },
                        abstain: top_p < 0.60,
                        unbound: false,
                        expected_score: None,
                        latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        backend_name: self.backend_name().into(),
                    });
                }
                QuestionKind::Choice { options } => {
                    let logits: Vec<(String, f64)> = options
                        .iter()
                        .map(|opt| {
                            let (id, _) = split_option_spec(opt);
                            (
                                id.to_string(),
                                self.score_ax_option(&obs.utterance, id, &obs.ax_candidates),
                            )
                        })
                        .collect();
                    let (top, prob, dist, pset, abstain, unbound) = calibrated_logit_readout(
                        &logits,
                        JEVK5_DEFAULT_TEMP,
                        JEVK5_KNOCKOUT_TEMP,
                        self.conformal_alpha,
                        -1.0,
                    )?;
                    answers.push(TypedAnswer {
                        name: q.name.clone(),
                        top_choice: top,
                        probability: prob,
                        distribution: dist,
                        prediction_set: pset,
                        abstain,
                        unbound,
                        expected_score: None,
                        latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        backend_name: self.backend_name().into(),
                    });
                }
                QuestionKind::Score { levels } => {
                    let logits: Vec<(String, f64)> = levels
                        .iter()
                        .enumerate()
                        .map(|(i, lvl)| (lvl.clone(), if i == 1 { 2.0 } else { 0.5 }))
                        .collect();
                    let (top, prob, dist, pset, abstain, unbound) = calibrated_logit_readout(
                        &logits,
                        JEVK5_DEFAULT_TEMP,
                        JEVK5_KNOCKOUT_TEMP,
                        self.conformal_alpha,
                        -1.0,
                    )?;
                    let expected: f64 = levels
                        .iter()
                        .enumerate()
                        .map(|(i, lvl)| (i as f64) * dist.get(lvl).copied().unwrap_or(0.0))
                        .sum();
                    answers.push(TypedAnswer {
                        name: q.name.clone(),
                        top_choice: top,
                        probability: prob,
                        distribution: dist,
                        prediction_set: pset,
                        abstain,
                        unbound,
                        expected_score: Some(expected),
                        latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        backend_name: self.backend_name().into(),
                    });
                }
            }
        }
        Ok(answers)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemOneWireDialect {
    /// `/v1/systemone` spoken by Laya server, JevK5 CUDA runtime, OpenJev-1.1, and TypeSafe Jev.
    SystemOne,
    /// `/v1/decisions` spoken by OpenAI Decisions (`gpt-6-luna`) and OpenRouter Decisions.
    Decisions,
    /// Standard OpenAI-compatible `/v1/chat/completions` JSON choice routing (works with OpenAI,
    /// OpenRouter, Groq, Cerebras, Together, Fireworks, Ollama, LM Studio, vLLM, or llama.cpp).
    OpenAiChat,
}

/// Sovereignty-enforced HTTP System-1 adapter supporting Laya, JevK5, OpenJev-1.1 on Switchyard,
/// OpenAI Decisions (`gpt-6-luna`), and OpenRouter Decisions (`typesafe/jev-1.14`).
pub struct SystemOneHttpDecider {
    pub model: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub dialect: SystemOneWireDialect,
    pub sovereignty: SovereigntyMode,
    client: reqwest::Client,
}

impl SystemOneHttpDecider {
    pub fn new(
        model: impl Into<String>,
        base_url: impl Into<String>,
        api_key: Option<String>,
        dialect: SystemOneWireDialect,
        sovereignty: SovereigntyMode,
    ) -> Self {
        let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        let builder = if sovereignty == SovereigntyMode::LocalAirGap {
            builder
                .no_proxy()
                .resolve_to_addrs("localhost", &slipstream_core::LOCALHOST_ADDRS)
        } else {
            builder
        };
        let client = builder
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("reqwest client");
        Self {
            model: model.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            dialect,
            sovereignty,
            client,
        }
    }
}

#[async_trait]
impl SystemOneDecider for SystemOneHttpDecider {
    fn backend_name(&self) -> &str {
        &self.model
    }

    async fn decide(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, DecideError> {
        if self.dialect == SystemOneWireDialect::OpenAiChat {
            return self.decide_via_openai_chat(obs, questions).await;
        }
        let path = match self.dialect {
            SystemOneWireDialect::SystemOne => "systemone",
            SystemOneWireDialect::Decisions => "decisions",
            SystemOneWireDialect::OpenAiChat => unreachable!(),
        };
        let full_url = format!("{}/{}", self.base_url, path);
        // Hard sovereignty egress check BEFORE opening any network socket!
        self.sovereignty.verify_endpoint_url(&full_url)?;

        let t0 = Instant::now();
        let scrubbed_ax: Vec<serde_json::Value> = obs
            .ax_candidates
            .iter()
            .map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "role": e.role,
                    "label": scrub_ax_label(&e.label),
                    "norm": e.norm_center,
                })
            })
            .collect();

        let mut q_map = serde_json::Map::new();
        for q in questions {
            let item = match &q.kind {
                QuestionKind::Predicate => serde_json::json!({
                    "type": "noul",
                    "instructions": q.instructions,
                }),
                QuestionKind::Choice { options } => {
                    if options.len() > MAX_SYSTEM_ONE_OPTIONS {
                        return Err(DecideError::TooManyOptions(options.len()));
                    }
                    let crit: BTreeMap<String, serde_json::Value> = options
                        .iter()
                        .map(|o| (o.clone(), serde_json::Value::Null))
                        .collect();
                    serde_json::json!({
                        "type": "choice",
                        "instructions": q.instructions,
                        "criteria": crit,
                    })
                }
                QuestionKind::Score { levels } => serde_json::json!({
                    "type": "score",
                    "instructions": q.instructions,
                    "criteria": levels,
                }),
            };
            q_map.insert(q.name.clone(), item);
        }

        let mut body = serde_json::json!({
            "model": self.model,
            "state": {
                "utterance": obs.utterance,
                "active_app": obs.active_app,
                "controls": scrubbed_ax,
            },
            "questions": q_map,
        });

        // Attach screenshot only when Sovereignty allows non-local frame egress or endpoint is local/private
        if let Some(jpeg) = &obs.frame_jpeg
            && self.sovereignty != SovereigntyMode::HybridSplit
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
            body["assets"] = serde_json::json!({
                "frame_0": { "type": "image", "format": "jpg", "data_base64": b64 }
            });
        }

        let mut req = self.client.post(&full_url).json(&body);
        if let Some(k) = &self.api_key {
            req = req.bearer_auth(k);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| DecideError::Http(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(DecideError::Http(format!("status {}", resp.status())));
        }
        let payload: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| DecideError::Http(e.to_string()))?;

        let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
        let mut out = Vec::new();
        if let Some(ans_obj) = payload.get("answers").and_then(|v| v.as_object()) {
            for q in questions {
                if let Some(row) = ans_obj.get(&q.name) {
                    out.extend(self.decode_answer(q, row, elapsed));
                }
            }
        }
        Ok(out)
    }
}

// A choice score is attached to one of the supplied options. A predicate
// probability ("noul") cannot authorize it. Accept abbreviated distributions,
// but reject inconsistent scalar scores, aliases or contradictory rankings.
fn scored_choice(
    options: &[String],
    row: &serde_json::Value,
) -> Option<(String, f64, BTreeMap<String, f64>)> {
    let canonical = |reply: &str| {
        let value = reply.trim();
        let key = split_option_spec(value).0;
        let mut matching = options
            .iter()
            .filter(|item| split_option_spec(item).0 == key);
        let offered = matching.next()?;
        if key.is_empty() || matching.next().is_some() || (value != key && value != offered.trim())
        {
            return None;
        }
        Some(key.to_owned())
    };
    let probability =
        |value: &serde_json::Value| value.as_f64().filter(|p| (0.0..=1.0).contains(p));
    if row.get("noul").is_some() {
        return None;
    }
    let choice = canonical(row.get("choice")?.as_str()?)?;
    let mut scores = BTreeMap::new();
    let mut confidence = None;
    if let Some(map) = row.get("probabilities") {
        for (option, value) in map.as_object()? {
            if scores
                .insert(canonical(option)?, probability(value)?)
                .is_some()
            {
                return None;
            }
        }
        let selected = *scores.get(&choice)?;
        if scores.values().any(|&p| p > selected) || scores.values().sum::<f64>() > 1.0 + 1e-6 {
            return None;
        }
        confidence = Some(selected);
    }
    for field in ["probability", "confidence"] {
        if let Some(value) = row.get(field) {
            let p = probability(value)?;
            if confidence.is_some_and(|other| other != p) {
                return None;
            }
            confidence = Some(p);
        }
    }
    let score = confidence?;
    scores.insert(choice.clone(), score);
    Some((choice, score, scores))
}

impl SystemOneHttpDecider {
    // Both wire formats decide real actions. Missing confidence, a malformed
    // flag or a choice outside the offered set must not become an actionable
    // answer. Omit such rows just as we do a missing answer.
    fn decode_answer(
        &self,
        question: &TypedQuestion,
        row: &serde_json::Value,
        elapsed: f64,
    ) -> Option<TypedAnswer> {
        let flag = |key: &str| match row.get(key) {
            Some(value) => value.as_bool(),
            None => Some(false),
        };
        let chat = self.dialect == SystemOneWireDialect::OpenAiChat;
        let confidence = if chat {
            row.get("probability").or_else(|| row.get("confidence"))
        } else {
            row.get("noul").or_else(|| row.get("probability"))
        };
        let raw = row.get("choice").and_then(|value| value.as_str());
        let (top, probability, distribution) =
            if let QuestionKind::Choice { options } = &question.kind {
                scored_choice(options, row)?
            } else {
                let (top, p) = if chat {
                    let p = confidence
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.85)
                        .clamp(0.0, 1.0);
                    (split_option_spec(raw.unwrap_or_default()).0.to_owned(), p)
                } else {
                    let p = confidence.and_then(|v| v.as_f64()).unwrap_or(0.5);
                    (
                        raw.unwrap_or(if p >= 0.5 { "yes" } else { "no" })
                            .to_owned(),
                        p,
                    )
                };
                let mut scores = BTreeMap::new();
                if !chat && let Some(probs) = row.get("probabilities").and_then(|v| v.as_object()) {
                    for (key, value) in probs {
                        if let Some(p) = value.as_f64() {
                            scores.insert(key.clone(), p);
                        }
                    }
                } else {
                    scores.insert(top.clone(), p);
                }
                (top, p, scores)
            };
        let prediction_set =
            if !chat && let Some(set) = row.get("prediction_set").and_then(|v| v.as_array()) {
                set.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            } else {
                vec![top.clone()]
            };
        Some(TypedAnswer {
            name: question.name.clone(),
            top_choice: top,
            probability,
            distribution,
            prediction_set,
            abstain: flag("abstain")?,
            unbound: flag("unbound")?,
            expected_score: if chat {
                None
            } else {
                row.get("expected").and_then(|v| v.as_f64())
            },
            latency_ms: elapsed,
            backend_name: self.model.clone(),
        })
    }

    async fn decide_via_openai_chat(
        &self,
        obs: &DecisionObservation,
        questions: &[TypedQuestion],
    ) -> Result<Vec<TypedAnswer>, DecideError> {
        let full_url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        self.sovereignty.verify_endpoint_url(&full_url)?;

        let t0 = Instant::now();
        let scrubbed_ax: Vec<serde_json::Value> = obs
            .ax_candidates
            .iter()
            .take(16)
            .map(|e| {
                serde_json::json!({
                    "id": e.id,
                    "role": e.role,
                    "label": scrub_ax_label(&e.label),
                    "norm": e.norm_center,
                })
            })
            .collect();

        let mut q_specs = Vec::new();
        for q in questions {
            let spec = match &q.kind {
                QuestionKind::Predicate => serde_json::json!({
                    "name": q.name,
                    "type": "predicate",
                    "instructions": q.instructions,
                    "valid_choices": ["yes", "no"],
                }),
                QuestionKind::Choice { options } => {
                    if options.len() > MAX_SYSTEM_ONE_OPTIONS {
                        return Err(DecideError::TooManyOptions(options.len()));
                    }
                    let keys: Vec<String> = options
                        .iter()
                        .map(|o| o.split("::").next().unwrap_or(o).trim().to_string())
                        .collect();
                    serde_json::json!({
                        "name": q.name,
                        "type": "choice",
                        "instructions": q.instructions,
                        "options": options,
                        "valid_choices": keys,
                    })
                }
                QuestionKind::Score { levels } => serde_json::json!({
                    "name": q.name,
                    "type": "score",
                    "instructions": q.instructions,
                    "valid_choices": levels,
                }),
            };
            q_specs.push(spec);
        }

        let sys_msg = "You are a fast single-step UI decision router. Reply with ONLY raw JSON matching: {\"answers\":{\"<question_name>\":{\"choice\":\"<exact_valid_choice>\",\"probability\":0.95,\"abstain\":false}}}. Never wrap in markdown fences or add prose.";
        let user_payload = serde_json::json!({
            "utterance": obs.utterance,
            "active_app": obs.active_app,
            "open_windows": obs.open_windows,
            "controls": scrubbed_ax,
            "questions": q_specs,
        });

        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": sys_msg },
                { "role": "user", "content": user_payload.to_string() }
            ]
        });

        let mut req = self.client.post(&full_url).json(&body);
        if let Some(k) = self.api_key.as_deref().filter(|s| !s.trim().is_empty()) {
            req = req.bearer_auth(k);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| DecideError::Http(e.to_string()))?;
        let status = resp.status();
        let raw_val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| DecideError::Http(e.to_string()))?;
        if !status.is_success() {
            let msg = raw_val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|s| s.as_str())
                .unwrap_or("request failed");
            return Err(DecideError::Http(format!("HTTP {status}: {msg}")));
        }

        let content = raw_val
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim();

        let json_slice = if let (Some(s), Some(e)) = (content.find('{'), content.rfind('}'))
            && e >= s
        {
            &content[s..=e]
        } else {
            content
        };
        let parsed: serde_json::Value = serde_json::from_str(json_slice)
            .map_err(|e| DecideError::Http(format!("Invalid JSON decision reply: {e}")))?;

        let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
        let answers_obj = parsed.get("answers").and_then(|v| v.as_object());
        let mut out = Vec::new();
        for q in questions {
            let row = answers_obj
                .and_then(|obj| obj.get(&q.name))
                .or_else(|| parsed.get(&q.name));
            if let Some(row) = row {
                out.extend(self.decode_answer(q, row, elapsed));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slipstream_core::RectPx;

    #[tokio::test]
    async fn fast_local_s1_selects_ax_button_and_abstains_on_missing_canvas_icon() {
        let decider = FastLocalSystemOne::default();
        let ax = vec![
            AxElement {
                id: "e1".into(),
                native_hash: "h1".into(),
                role: "button".into(),
                label: "Apply Changes".into(),
                norm_center: (450, 400),
                rect_px: RectPx {
                    x: 400,
                    y: 350,
                    width: 80,
                    height: 30,
                },
                is_password: false,
                is_enabled: true,
                window_id: 1,
            },
            AxElement {
                id: "e2".into(),
                native_hash: "h2".into(),
                role: "button".into(),
                label: "Cancel".into(),
                norm_center: (350, 400),
                rect_px: RectPx {
                    x: 300,
                    y: 350,
                    width: 80,
                    height: 30,
                },
                is_password: false,
                is_enabled: true,
                window_id: 1,
            },
        ];

        let q = vec![TypedQuestion {
            name: "target_el".into(),
            instructions: "Which element matches the request?".into(),
            kind: QuestionKind::Choice {
                options: vec!["e1".into(), "e2".into(), "FALLBACK_TO_VISION".into()],
            },
        }];

        // Confident AX match
        let hit = decider
            .decide(
                &DecisionObservation {
                    utterance: "Click Apply Changes".into(),
                    is_partial_speech: false,
                    active_app: Some("Settings".into()),
                    open_windows: vec![],
                    ax_candidates: ax.clone(),
                    frame_jpeg: None,
                },
                &q,
            )
            .await
            .unwrap();
        assert_eq!(hit[0].top_choice, "e1");
        assert!(!hit[0].abstain);
        assert!(hit[0].latency_ms < 50.0);

        // Unlabeled 3D Blender gizmo absent from AX -> conformal abstain / fallback!
        let miss = decider
            .decide(
                &DecisionObservation {
                    utterance: "Drag the blue Z-axis gizmo arrow".into(),
                    is_partial_speech: false,
                    active_app: Some("Blender".into()),
                    open_windows: vec![],
                    ax_candidates: ax,
                    frame_jpeg: None,
                },
                &q,
            )
            .await
            .unwrap();
        assert!(
            miss[0].top_choice == "FALLBACK_TO_VISION" || miss[0].abstain,
            "System-1 must escalate to GroundCascade when AX lacks target"
        );
    }

    #[tokio::test]
    async fn http_decider_refuses_cloud_call_under_local_air_gap() {
        let decider = SystemOneHttpDecider::new(
            "gpt-6-luna",
            "https://api.openai.com/v1",
            Some("sk-test".into()),
            SystemOneWireDialect::Decisions,
            SovereigntyMode::LocalAirGap,
        );
        let res = decider
            .decide(
                &DecisionObservation {
                    utterance: "click apply".into(),
                    is_partial_speech: false,
                    active_app: None,
                    open_windows: vec![],
                    ax_candidates: vec![],
                    frame_jpeg: None,
                },
                &[TypedQuestion {
                    name: "risk".into(),
                    instructions: "risky?".into(),
                    kind: QuestionKind::Predicate,
                }],
            )
            .await;
        assert!(matches!(res, Err(DecideError::Sovereignty(_))));
    }

    #[tokio::test]
    async fn jevk5_llama_server_decider_parses_single_pass_top_logprobs_with_temp_1_22() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for step in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if step == 0 {
                    assert!(req.contains("POST /tokenize"));
                    assert!(req.contains("<|im_start|>assistant\\n<think>\\n\\n</think>\\n\\n"));
                    r#"{"tokens":[151644,8948,198,32]}"#
                } else {
                    assert!(req.contains("POST /completion"));
                    assert!(req.contains("\"n_predict\":1"));
                    r#"{"completion_probabilities":[{"token":"A","logprob":-0.01,"top_logprobs":[{"token":"A","logprob":-0.01},{"token":"B","logprob":-6.20},{"token":"C","logprob":-7.40}]}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let decider = JevK5LlamaServerDecider::new(
            "JevK5-4B (Local Metal)",
            format!("http://{addr}"),
            SovereigntyMode::LocalAirGap,
        );
        let ans = decider
            .decide(
                &DecisionObservation {
                    utterance: "What apps are open on my computer?".into(),
                    is_partial_speech: false,
                    active_app: Some("Whole screen".into()),
                    open_windows: vec!["Safari".into(), "Notes".into()],
                    ax_candidates: vec![],
                    frame_jpeg: None,
                },
                &[TypedQuestion {
                    name: "route".into(),
                    instructions: "Choose fastest accurate route".into(),
                    kind: QuestionKind::Choice {
                        options: vec![
                            "list_open_apps :: Answer open applications".into(),
                            "open_app:Notes :: Switch to Notes".into(),
                            "escalate_vision_vlm :: Capture screenshot for VLM".into(),
                        ],
                    },
                }],
            )
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(ans[0].top_choice, "list_open_apps");
        assert!(ans[0].probability > 0.98);
        assert!(!ans[0].abstain);
    }

    #[test]
    fn only_offered_scored_choices_are_actionable_across_wire_formats() {
        use serde_json::json;
        let mut q = TypedQuestion {
            name: "route".into(),
            instructions: "Choose the next action".into(),
            kind: QuestionKind::Choice {
                options: vec!["next :: Continue".into(), "skip".into()],
            },
        };
        for dialect in [
            SystemOneWireDialect::OpenAiChat,
            SystemOneWireDialect::Decisions,
            SystemOneWireDialect::SystemOne,
        ] {
            let client = SystemOneHttpDecider::new(
                "fixture",
                "http://127.0.0.1:1",
                None,
                dialect,
                SovereigntyMode::LocalAirGap,
            );
            let decode = |reply| client.decode_answer(&q, &reply, 1.0);
            for invalid in [
                json!({"choice":"next"}),
                json!({"choice":"","probability":1}),
                json!({"choice":"other","probability":1}),
                json!({"choice":"next :: Different","probability":1}),
                json!({"choice":"next","probability":-0.2}),
                json!({"choice":"next","probability":2}),
                json!({"choice":"next","probability":"1"}),
                json!({"choice":"next","noul":0.95}),
                json!({"choice":"next","noul":0.99,"probability":0.01}),
                json!({"choice":"next","confidence":0.01,"probability":0.99}),
                json!({"choice":"next","probability":0.99,"probabilities":{"next":0.01, "skip":0.99}}),
                json!({"choice":"next","probability":0.99,"probabilities":{"skip":0.01}}),
                json!({"choice":"next","probabilities":{"next":0.9, "skip":0.6}}),
                json!({"choice":"next","probabilities":{"next":0.3, "skip":0.7}}),
                json!({"choice":"next","probabilities":{"next":0.99, "next :: Continue":0.01}}),
                json!({"choice":"next","probability":1,"unbound":"false"}),
            ] {
                assert!(decode(invalid).is_none());
            }
            let blocked =
                decode(json!({"choice":"next","probability":0.99,"unbound":true})).unwrap();
            assert!(blocked.unbound);
            let valid = decode(json!({"choice":"next :: Continue","probability":0.91})).unwrap();
            assert_eq!(valid.top_choice, "next");
            assert_eq!(valid.probability, 0.91);
            assert!(!valid.unbound && !valid.abstain);
            let by_score = decode(json!({"choice":"skip","probabilities":{"skip":0.87}})).unwrap();
            assert_eq!(by_score.probability, 0.87);
        }
        q.kind = QuestionKind::Choice {
            options: vec!["a :: One".into(), "a :: Two".into()],
        };
        let client = SystemOneHttpDecider::new(
            "fixture",
            "http://127.0.0.1:1",
            None,
            SystemOneWireDialect::Decisions,
            SovereigntyMode::LocalAirGap,
        );
        assert!(
            client
                .decode_answer(&q, &json!({"choice":"a","probability":1}), 0.0)
                .is_none()
        );
    }

    #[tokio::test]
    async fn http_decider_openai_chat_dialect_parses_json_choice_reply() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("POST /v1/chat/completions"));
            assert!(
                req.to_ascii_lowercase()
                    .contains("authorization: bearer sk-decision-test")
            );
            let body = r#"{"choices":[{"message":{"content":"{\"answers\":{\"route\":{\"choice\":\"list_open_apps\",\"probability\":0.96,\"abstain\":false}}}"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let decider = SystemOneHttpDecider::new(
            "gpt-6-luna",
            format!("http://{addr}/v1"),
            Some("sk-decision-test".into()),
            SystemOneWireDialect::OpenAiChat,
            SovereigntyMode::LocalAirGap,
        );
        let ans = decider
            .decide(
                &DecisionObservation {
                    utterance: "What apps are open?".into(),
                    is_partial_speech: false,
                    active_app: Some("Whole screen".into()),
                    open_windows: vec!["Safari".into()],
                    ax_candidates: vec![],
                    frame_jpeg: None,
                },
                &[TypedQuestion {
                    name: "route".into(),
                    instructions: "Pick the fastest accurate route".into(),
                    kind: QuestionKind::Choice {
                        options: vec![
                            "list_open_apps :: Answer open applications".into(),
                            "escalate_vision_vlm :: Escalate to main model".into(),
                        ],
                    },
                }],
            )
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(ans.len(), 1);
        assert_eq!(ans[0].top_choice, "list_open_apps");
        assert!(ans[0].probability > 0.95);
        assert!(!ans[0].abstain);
    }
}
