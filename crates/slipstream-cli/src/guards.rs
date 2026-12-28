//! Desktop runtime guards: real session spending cap, 50% budget pause brake,
//! 25-second idle silence auto-pause, token metering, and persisted safety controls (D-005).

use crate::credentials::StoredCredentials;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use slipstream_core::{BudgetGateStatus, SessionBudgetMeter, estimate_cloud_turn_cost_usd};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reported_cost_usd: Option<f64>,
}

impl ModelUsage {
    pub fn from_openai_json(val: &serde_json::Value) -> Self {
        let Some(u) = val.get("usage") else {
            return Self::default();
        };
        let input_tokens = u
            .get("prompt_tokens")
            .or_else(|| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = u
            .get("completion_tokens")
            .or_else(|| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let reported_cost_usd = u
            .get("cost")
            .or_else(|| u.get("total_cost"))
            .and_then(|v| v.as_f64())
            .filter(|c| c.is_finite() && *c >= 0.0);
        Self {
            input_tokens,
            output_tokens,
            reported_cost_usd,
        }
    }

    pub fn from_anthropic_json(val: &serde_json::Value) -> Self {
        let Some(u) = val.get("usage") else {
            return Self::default();
        };
        let input_tokens = u
            .get("input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            .saturating_add(
                u.get("cache_creation_input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
            );
        let output_tokens = u
            .get("output_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        Self {
            input_tokens,
            output_tokens,
            reported_cost_usd: None,
        }
    }

    pub fn from_gemini_json(val: &serde_json::Value) -> Self {
        let Some(u) = val.get("usageMetadata") else {
            return Self::default();
        };
        let input_tokens = u
            .get("promptTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = u
            .get("candidatesTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        Self {
            input_tokens,
            output_tokens,
            reported_cost_usd: None,
        }
    }

    pub fn from_ollama_json(val: &serde_json::Value) -> Self {
        let input_tokens = val
            .get("prompt_eval_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = val.get("eval_count").and_then(|v| v.as_u64()).unwrap_or(0);
        Self {
            input_tokens,
            output_tokens,
            reported_cost_usd: Some(0.0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopGuardSnapshot {
    pub ask_before_irreversible: bool,
    pub budget_guard_enabled: bool,
    pub session_budget_cap_usd: f64,
    pub session_spent_usd: f64,
    pub session_input_tokens: u64,
    pub session_output_tokens: u64,
    pub cloud_turns: u64,
    pub budget_gate_status: String,
    pub paused_at_50_percent_ack: bool,
    pub idle_auto_pause_enabled: bool,
    pub idle_auto_pause_secs: u64,
    pub last_user_activity_ms: u64,
}

#[derive(Debug, Clone)]
struct GuardState {
    meter: SessionBudgetMeter,
    budget_guard_enabled: bool,
    idle_auto_pause_enabled: bool,
    ask_before_irreversible: bool,
    input_tokens: u64,
    output_tokens: u64,
    cloud_turns: u64,
}

impl Default for GuardState {
    fn default() -> Self {
        let now = now_ms();
        let mut meter = SessionBudgetMeter::default();
        meter.record_user_activity(now);
        Self {
            meter,
            budget_guard_enabled: true,
            idle_auto_pause_enabled: true,
            ask_before_irreversible: true,
            input_tokens: 0,
            output_tokens: 0,
            cloud_turns: 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct DesktopBudgetGuard {
    inner: Mutex<GuardState>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn gate_status_label(status: BudgetGateStatus) -> &'static str {
    match status {
        BudgetGateStatus::Active => "active",
        BudgetGateStatus::AutoPausedIdle => "auto_paused_idle",
        BudgetGateStatus::PausedAt50PercentConfirmationRequired => "paused_50_percent",
        BudgetGateStatus::HardCapReached => "hard_cap_reached",
    }
}

impl DesktopBudgetGuard {
    pub fn new_from_creds(creds: &StoredCredentials) -> Self {
        let guard = Self::default();
        guard.sync_from_creds(creds);
        guard
    }

    pub fn sync_from_creds(&self, creds: &StoredCredentials) {
        let mut st = self.inner.lock();
        st.ask_before_irreversible = creds.ask_before_irreversible;
        st.budget_guard_enabled = creds.budget_guard_enabled;
        st.idle_auto_pause_enabled = creds.idle_auto_pause_enabled;
        let new_cap = if creds.budget_guard_enabled {
            creds.session_budget_cap_cents as f64 / 100.0
        } else {
            0.0
        };
        if (st.meter.session_budget_cap_usd - new_cap).abs() > 1e-6 {
            st.meter.session_budget_cap_usd = new_cap;
            if new_cap > 0.0 && st.meter.spent_usd < new_cap * 0.5 {
                st.meter.paused_at_50_percent_ack = false;
            }
        }
        st.meter.idle_auto_pause_after_ms = if creds.idle_auto_pause_enabled {
            creds.idle_auto_pause_secs.saturating_mul(1_000)
        } else {
            0
        };
    }

    pub fn record_user_activity(&self, ts_ms: u64) {
        let mut st = self.inner.lock();
        st.meter.record_user_activity(ts_ms);
    }

    pub fn record_model_usage(
        &self,
        envelope: &str,
        provider: &str,
        model: &str,
        usage: &ModelUsage,
    ) -> f64 {
        let cost = estimate_cloud_turn_cost_usd(
            envelope,
            provider,
            model,
            usage.input_tokens,
            usage.output_tokens,
            usage.reported_cost_usd,
        );
        let mut st = self.inner.lock();
        st.input_tokens = st.input_tokens.saturating_add(usage.input_tokens);
        st.output_tokens = st.output_tokens.saturating_add(usage.output_tokens);
        if envelope.eq_ignore_ascii_case("cloud") {
            st.cloud_turns = st.cloud_turns.saturating_add(1);
            st.meter.record_usage_usd(cost);
        }
        cost
    }

    pub fn evaluate_before_cloud_turn(&self, ts_ms: u64, enforce_idle: bool) -> BudgetGateStatus {
        let mut st = self.inner.lock();
        let saved_idle = st.meter.idle_auto_pause_after_ms;
        if !enforce_idle || !st.idle_auto_pause_enabled {
            st.meter.idle_auto_pause_after_ms = 0;
        }
        let saved_cap = st.meter.session_budget_cap_usd;
        if !st.budget_guard_enabled {
            st.meter.session_budget_cap_usd = 0.0;
        }
        let status = st.meter.evaluate(ts_ms);
        st.meter.idle_auto_pause_after_ms = saved_idle;
        st.meter.session_budget_cap_usd = saved_cap;
        status
    }

    pub fn format_pause_message(&self, status: BudgetGateStatus) -> Option<String> {
        let st = self.inner.lock();
        match status {
            BudgetGateStatus::Active => None,
            BudgetGateStatus::HardCapReached => Some(format!(
                "Session spending cap reached (${:.2} of ${:.2}). Raise the cap or reset session spend in Settings to continue.",
                st.meter.spent_usd, st.meter.session_budget_cap_usd
            )),
            BudgetGateStatus::PausedAt50PercentConfirmationRequired => Some(format!(
                "Reached 50% of your ${:.2} session spending cap (${:.2} spent). Choose Continue in Settings or the bar to keep going.",
                st.meter.session_budget_cap_usd, st.meter.spent_usd
            )),
            BudgetGateStatus::AutoPausedIdle => Some(format!(
                "Auto-paused after {} seconds of silence to prevent unintended cloud usage. Send a reply or press Resume to continue.",
                (st.meter.idle_auto_pause_after_ms / 1_000).max(1)
            )),
        }
    }

    pub fn acknowledge_50_percent(&self, ts_ms: u64) -> DesktopGuardSnapshot {
        {
            let mut st = self.inner.lock();
            st.meter.acknowledge_50_percent_continue();
            st.meter.record_user_activity(ts_ms);
        }
        self.snapshot(ts_ms)
    }

    pub fn reset_session_spend(&self, ts_ms: u64) -> DesktopGuardSnapshot {
        {
            let mut st = self.inner.lock();
            st.meter.spent_usd = 0.0;
            st.meter.paused_at_50_percent_ack = false;
            st.meter.record_user_activity(ts_ms);
            st.input_tokens = 0;
            st.output_tokens = 0;
            st.cloud_turns = 0;
        }
        self.snapshot(ts_ms)
    }

    #[cfg(test)]
    pub fn ask_before_irreversible(&self) -> bool {
        self.inner.lock().ask_before_irreversible
    }

    pub fn snapshot(&self, ts_ms: u64) -> DesktopGuardSnapshot {
        let mut st = self.inner.lock();
        let saved_cap = st.meter.session_budget_cap_usd;
        let saved_idle = st.meter.idle_auto_pause_after_ms;
        if !st.budget_guard_enabled {
            st.meter.session_budget_cap_usd = 0.0;
        }
        if !st.idle_auto_pause_enabled {
            st.meter.idle_auto_pause_after_ms = 0;
        }
        let status = st.meter.evaluate(ts_ms);
        st.meter.session_budget_cap_usd = saved_cap;
        st.meter.idle_auto_pause_after_ms = saved_idle;
        DesktopGuardSnapshot {
            ask_before_irreversible: st.ask_before_irreversible,
            budget_guard_enabled: st.budget_guard_enabled,
            session_budget_cap_usd: (saved_cap * 100.0).round() / 100.0,
            session_spent_usd: (st.meter.spent_usd * 10_000.0).round() / 10_000.0,
            session_input_tokens: st.input_tokens,
            session_output_tokens: st.output_tokens,
            cloud_turns: st.cloud_turns,
            budget_gate_status: gate_status_label(status).to_string(),
            paused_at_50_percent_ack: st.meter.paused_at_50_percent_ack,
            idle_auto_pause_enabled: st.idle_auto_pause_enabled,
            idle_auto_pause_secs: saved_idle / 1_000,
            last_user_activity_ms: st.meter.last_user_activity_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_guard_enforces_idle_50_percent_and_hard_cap_and_reset() {
        let creds = StoredCredentials {
            budget_guard_enabled: true,
            session_budget_cap_cents: 100, // $1.00
            idle_auto_pause_enabled: true,
            idle_auto_pause_secs: 25,
            ..Default::default()
        };

        let guard = DesktopBudgetGuard::new_from_creds(&creds);
        guard.record_user_activity(10_000);
        assert_eq!(
            guard.evaluate_before_cloud_turn(34_999, true),
            BudgetGateStatus::Active
        );
        assert_eq!(
            guard.evaluate_before_cloud_turn(35_000, true),
            BudgetGateStatus::AutoPausedIdle
        );
        assert_eq!(
            guard.evaluate_before_cloud_turn(35_000, false),
            BudgetGateStatus::Active
        );

        guard.record_user_activity(36_000);
        let cost = guard.record_model_usage(
            "cloud",
            "openai",
            "gpt-6.1-terra",
            &ModelUsage {
                input_tokens: 100_000,
                output_tokens: 25_000,
                reported_cost_usd: None,
            },
        );
        assert!((cost - 0.50).abs() < 1e-6);
        assert_eq!(
            guard.evaluate_before_cloud_turn(36_100, true),
            BudgetGateStatus::PausedAt50PercentConfirmationRequired
        );

        guard.acknowledge_50_percent(36_200);
        assert_eq!(
            guard.evaluate_before_cloud_turn(36_300, true),
            BudgetGateStatus::Active
        );

        guard.record_model_usage(
            "cloud",
            "openai",
            "gpt-6.1-terra",
            &ModelUsage {
                input_tokens: 100_000,
                output_tokens: 25_000,
                reported_cost_usd: None,
            },
        );
        assert_eq!(
            guard.evaluate_before_cloud_turn(36_400, true),
            BudgetGateStatus::HardCapReached
        );

        let snap = guard.reset_session_spend(37_000);
        assert_eq!(snap.session_spent_usd, 0.0);
        assert_eq!(snap.session_input_tokens, 0);
        assert_eq!(snap.budget_gate_status, "active");
    }

    #[test]
    fn parses_usage_from_openai_anthropic_gemini_and_ollama() {
        let oai = serde_json::json!({
            "usage": { "prompt_tokens": 1200, "completion_tokens": 300, "cost": 0.0042 }
        });
        assert_eq!(
            ModelUsage::from_openai_json(&oai),
            ModelUsage {
                input_tokens: 1200,
                output_tokens: 300,
                reported_cost_usd: Some(0.0042)
            }
        );

        let ant = serde_json::json!({
            "usage": { "input_tokens": 900, "cache_creation_input_tokens": 100, "output_tokens": 250 }
        });
        assert_eq!(
            ModelUsage::from_anthropic_json(&ant),
            ModelUsage {
                input_tokens: 1000,
                output_tokens: 250,
                reported_cost_usd: None
            }
        );

        let gem = serde_json::json!({
            "usageMetadata": { "promptTokenCount": 800, "candidatesTokenCount": 120 }
        });
        assert_eq!(
            ModelUsage::from_gemini_json(&gem),
            ModelUsage {
                input_tokens: 800,
                output_tokens: 120,
                reported_cost_usd: None
            }
        );
    }

    #[test]
    fn daily_driver_tasks_route_to_missions_match_skills_and_gate_server_mutations() {
        use crate::mission::should_run_autonomous_mission;
        use slipstream_compat::{DslCommand, TargetSpec};
        use slipstream_core::{
            AxElement, RectPx, SafetyGate, SafetyVerdict, SkillLibrary, SystemOneSafetyScore,
        };

        let prompts = [
            (
                "Go find and record all the text in a specific Discord server and channel and save it to a file",
                "chat-history-collection",
            ),
            (
                "Hunt for a specific email from billing through a browser",
                "browser-email-hunt",
            ),
            (
                "Update a server inside of DigitalOcean to the latest security image",
                "cloud-server-admin",
            ),
            (
                "Play an idle game on my desktop after researching strategy inside of Discord",
                "research-and-idle-game",
            ),
            (
                "Operate Photoshop or an open source version and create an image",
                "creative-image-editor",
            ),
        ];
        let lib = SkillLibrary::with_builtins_and_dir(None);
        for (prompt, expected_skill) in prompts {
            assert!(
                should_run_autonomous_mission(prompt),
                "expected mission routing for: {prompt}"
            );
            let matched = lib.match_for_goal(prompt);
            assert!(
                matched.iter().any(|s| s.name == expected_skill),
                "expected skill {expected_skill} for: {prompt}, got {:?}",
                matched.iter().map(|s| &s.name).collect::<Vec<_>>()
            );
        }

        let gate = SafetyGate::default();
        let click = DslCommand::Click {
            target: Some(TargetSpec::ElementRef { id: "e1".into() }),
        };
        for risky_label in [
            "Destroy Droplet",
            "Rebuild Droplet",
            "Reboot Server",
            "Resize Droplet",
            "Power Off",
            "Update Billing Details",
        ] {
            let el = AxElement {
                id: "e1".into(),
                native_hash: "btn".into(),
                role: "AXButton".into(),
                label: risky_label.into(),
                norm_center: (500, 500),
                rect_px: RectPx {
                    x: 450,
                    y: 480,
                    width: 100,
                    height: 36,
                },
                is_password: false,
                is_enabled: true,
                window_id: 1,
            };
            assert!(
                matches!(
                    gate.evaluate(&click, Some(&el), false, &SystemOneSafetyScore::default()),
                    SafetyVerdict::RequireConfirmation { .. }
                ),
                "expected confirmation gate on {risky_label}"
            );
        }
        let email_row = AxElement {
            id: "e2".into(),
            native_hash: "btn".into(),
            role: "AXButton".into(),
            label: "Acme Cloud Billing December GPU Invoice INV-2026-8841".into(),
            norm_center: (200, 300),
            rect_px: RectPx {
                x: 40,
                y: 280,
                width: 320,
                height: 44,
            },
            is_password: false,
            is_enabled: true,
            window_id: 1,
        };
        assert!(
            matches!(
                gate.evaluate(
                    &click,
                    Some(&email_row),
                    false,
                    &SystemOneSafetyScore::default()
                ),
                SafetyVerdict::Allow
            ),
            "reading an email from a billing sender must not falsely trigger destructive confirmation"
        );
        assert!(DesktopBudgetGuard::default().ask_before_irreversible());
    }
}
