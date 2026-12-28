use crate::sovereignty::SovereigntyMode;
use serde::{Deserialize, Serialize};

/// A model configuration with optional measurements. A JSON null means the
/// measurement is unavailable. A numeric zero remains a distinct value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaliberCard {
    pub id: String,
    pub title: String,
    pub stack_summary: String,
    pub sovereignty: SovereigntyMode,
    pub leaves_computer: String,
    pub ax_click_ms: Option<u32>,
    pub vision_click_ms: Option<u32>,
    pub estimated_cpm: Option<u32>,
    pub ui_precision_score_12: Option<u8>,
    pub ui_precision_label: String,
    pub osworld21_horizon_score_12: Option<u8>,
    pub osworld21_horizon_label: String,
    pub hourly_cost_usd: Option<f64>,
    pub footprint_label: String,
    pub plain_tradeoff: String,
}

/// Example configurations for comparing data flows and resource needs.
/// This catalog does not inspect installed models or the active connection.
pub fn builtin_caliber_catalog() -> Vec<CaliberCard> {
    fn example(
        id: &str,
        title: &str,
        sovereignty: SovereigntyMode,
        stack_summary: &str,
        footprint_label: &str,
        plain_tradeoff: &str,
    ) -> CaliberCard {
        let leaves_computer = match sovereignty {
            SovereigntyMode::LocalAirGap => "Model requests stay on this computer.",
            SovereigntyMode::PrivateSelfHosted => "Prompts and images go to your server.",
            SovereigntyMode::HybridSplit => "Selected text or images go to a cloud provider.",
            SovereigntyMode::FrontierLive => {
                "The provider receives microphone audio and screen video."
            }
        };
        CaliberCard {
            id: id.into(),
            title: title.into(),
            stack_summary: stack_summary.into(),
            sovereignty,
            leaves_computer: leaves_computer.into(),
            ax_click_ms: None,
            vision_click_ms: None,
            estimated_cpm: None,
            ui_precision_score_12: None,
            ui_precision_label: "Unmeasured".into(),
            osworld21_horizon_score_12: None,
            osworld21_horizon_label: "Unmeasured".into(),
            hourly_cost_usd: None,
            footprint_label: footprint_label.into(),
            plain_tradeoff: plain_tradeoff.into(),
        }
    }

    vec![
        example(
            "local-featherweight",
            "Small local model",
            SovereigntyMode::LocalAirGap,
            "A compact model reads control labels and recognized text.",
            "Uses local memory and processing time.",
            "Skipping network calls can save time. Unlabeled icons may be hard to identify.",
        ),
        example(
            "local-pro-airgap",
            "Local vision model",
            SovereigntyMode::LocalAirGap,
            "A larger model reads screenshots alongside control labels.",
            "The model and images need more local memory.",
            "Images can help distinguish similar controls. Processing each screenshot takes time.",
        ),
        example(
            "switchyard-private-gpu",
            "Self-hosted GPU",
            SovereigntyMode::PrivateSelfHosted,
            "A server you manage runs the vision model.",
            "You cover server and power costs.",
            "Running the model remotely frees local memory. Network delays can slow responses.",
        ),
        example(
            "hybrid-frontier-split",
            "Local controls with cloud planning",
            SovereigntyMode::HybridSplit,
            "A local model handles routine steps and a cloud model plans more complex tasks.",
            "Cloud requests may incur usage fees.",
            "Sharing less context limits exposure but can hide details the planner needs.",
        ),
        example(
            "frontier-live-stream",
            "Live audio and screen sharing",
            SovereigntyMode::FrontierLive,
            "A remote model follows changes on screen and listens for instructions.",
            "Streaming uses bandwidth and may incur charges during pauses.",
            "A live feed can show moving controls. Network delays can make the view stale.",
        ),
    ]
}

/// Tracks caller-reported spending and activity. The caller decides how to
/// enforce the status returned by `SessionBudgetMeter::evaluate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBudgetMeter {
    pub idle_auto_pause_after_ms: u64, // Default 25_000 ms (0 = disabled)
    pub session_budget_cap_usd: f64,   // e.g. $2.00 session cap
    pub spent_usd: f64,
    pub paused_at_50_percent_ack: bool,
    pub stream_suspended_for_idle: bool,
    pub last_user_activity_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetGateStatus {
    Active,
    AutoPausedIdle,
    PausedAt50PercentConfirmationRequired,
    HardCapReached,
}

impl Default for SessionBudgetMeter {
    fn default() -> Self {
        Self {
            idle_auto_pause_after_ms: 25_000,
            session_budget_cap_usd: 2.00,
            spent_usd: 0.0,
            paused_at_50_percent_ack: false,
            stream_suspended_for_idle: false,
            last_user_activity_ms: 0,
        }
    }
}

impl SessionBudgetMeter {
    pub fn record_user_activity(&mut self, now_ms: u64) {
        self.last_user_activity_ms = now_ms;
        self.stream_suspended_for_idle = false;
    }

    pub fn record_usage_usd(&mut self, delta_usd: f64) {
        self.spent_usd += delta_usd.max(0.0);
    }

    pub fn acknowledge_50_percent_continue(&mut self) {
        self.paused_at_50_percent_ack = true;
    }

    pub fn evaluate(&mut self, now_ms: u64) -> BudgetGateStatus {
        if self.session_budget_cap_usd > 0.0 && self.spent_usd >= self.session_budget_cap_usd {
            return BudgetGateStatus::HardCapReached;
        }
        if self.session_budget_cap_usd > 0.0
            && !self.paused_at_50_percent_ack
            && self.spent_usd >= (self.session_budget_cap_usd * 0.5)
        {
            return BudgetGateStatus::PausedAt50PercentConfirmationRequired;
        }
        if self.idle_auto_pause_after_ms > 0
            && now_ms.saturating_sub(self.last_user_activity_ms) >= self.idle_auto_pause_after_ms
        {
            self.stream_suspended_for_idle = true;
            return BudgetGateStatus::AutoPausedIdle;
        }
        BudgetGateStatus::Active
    }
}

/// Conservative USD cost estimator for cloud API turns when a provider returns
/// token counts without an explicit dollar total. Local, self-hosted remote,
/// and subscription envelopes report `0.0` metered API spend.
pub fn estimate_cloud_turn_cost_usd(
    envelope: &str,
    provider: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    reported_cost_usd: Option<f64>,
) -> f64 {
    if !envelope.eq_ignore_ascii_case("cloud") {
        return 0.0;
    }
    if let Some(exact) = reported_cost_usd
        && exact.is_finite()
        && exact >= 0.0
    {
        return exact;
    }
    if input_tokens == 0 && output_tokens == 0 {
        return 0.0;
    }
    let m = model.trim().to_ascii_lowercase();
    let (in_per_million, out_per_million) = match provider.trim().to_ascii_lowercase().as_str() {
        "openai" => {
            if m.contains("nano") || m.contains("mini") || m.contains("luna") {
                (0.50, 2.00)
            } else if m.contains("astra") || m.contains("pro") || m.contains("o3") {
                (5.00, 20.00)
            } else {
                (2.50, 10.00)
            }
        }
        "anthropic" => {
            if m.contains("haiku") {
                (1.00, 5.00)
            } else if m.contains("opus") {
                (15.00, 75.00)
            } else {
                (3.00, 15.00)
            }
        }
        "gemini" => {
            if m.contains("flash-lite") || m.contains("lite") {
                (0.15, 0.60)
            } else if m.contains("flash") || m.contains("hydrogen") || m.contains("carbon") {
                (0.50, 3.00)
            } else {
                (2.50, 12.00)
            }
        }
        _ => (2.00, 8.00),
    };
    let in_cost = (input_tokens as f64 / 1_000_000.0) * in_per_million;
    let out_cost = (output_tokens as f64 / 1_000_000.0) * out_per_million;
    (in_cost + out_cost).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_cards_keep_their_order_and_explicit_null_measurements() {
        let expected = [
            ("local-featherweight", "local-air-gap"),
            ("local-pro-airgap", "local-air-gap"),
            ("switchyard-private-gpu", "private-self-hosted"),
            ("hybrid-frontier-split", "hybrid-split"),
            ("frontier-live-stream", "frontier-live"),
        ];
        let value = serde_json::to_value(builtin_caliber_catalog()).unwrap();
        let cards = value.as_array().unwrap();
        assert_eq!(cards.len(), expected.len());
        for (card, (id, mode)) in cards.iter().zip(expected) {
            assert_eq!(card["id"], id);
            assert_eq!(card["sovereignty"], mode);
            assert_eq!(card["ui_precision_label"], "Unmeasured");
            assert_eq!(card["osworld21_horizon_label"], "Unmeasured");
            for key in [
                "ax_click_ms",
                "vision_click_ms",
                "estimated_cpm",
                "ui_precision_score_12",
                "osworld21_horizon_score_12",
                "hourly_cost_usd",
            ] {
                // Indexing by a missing key would also return a null value.
                assert_eq!(card.get(key), Some(&serde_json::Value::Null), "{id} {key}");
            }
        }
    }

    #[test]
    fn legacy_card_round_trips_numeric_measurements_including_zero_cost() {
        let legacy = serde_json::json!({
            "id": "fixture",
            "title": "Test model",
            "stack_summary": "Test configuration",
            "sovereignty": "local-air-gap",
            "leaves_computer": "Local",
            "ax_click_ms": 1,
            "vision_click_ms": 2,
            "estimated_cpm": 3,
            "ui_precision_score_12": 4,
            "ui_precision_label": "Test precision",
            "osworld21_horizon_score_12": 5,
            "osworld21_horizon_label": "Test horizon",
            "hourly_cost_usd": 0.0,
            "footprint_label": "Test resources",
            "plain_tradeoff": "Test trade-off"
        });
        let card: CaliberCard = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(card.hourly_cost_usd, Some(0.0));
        assert_eq!(serde_json::to_value(card).unwrap(), legacy);
    }

    #[test]
    fn budget_meter_triggers_25s_idle_pause_and_50_percent_brake() {
        use BudgetGateStatus::*;

        let mut meter = SessionBudgetMeter::default();
        meter.record_user_activity(1_000);
        assert_eq!(meter.evaluate(999), Active);
        assert_eq!(meter.evaluate(25_999), Active);
        assert_eq!(meter.evaluate(26_000), AutoPausedIdle);
        assert_eq!(meter.evaluate(26_500), AutoPausedIdle);
        assert!(meter.stream_suspended_for_idle);

        meter.record_user_activity(27_000);
        assert!(!meter.stream_suspended_for_idle);
        meter.record_usage_usd(0.99);
        assert_eq!(meter.evaluate(27_000), Active);
        meter.record_usage_usd(0.01);
        assert_eq!(
            meter.evaluate(27_500),
            PausedAt50PercentConfirmationRequired
        );
        assert_eq!(
            meter.evaluate(52_000),
            PausedAt50PercentConfirmationRequired
        );
        meter.acknowledge_50_percent_continue();
        assert_eq!(meter.evaluate(52_000), AutoPausedIdle);
        meter.record_user_activity(52_001);
        meter.record_usage_usd(0.99);
        assert_eq!(meter.evaluate(52_001), Active);
        meter.record_usage_usd(0.01);
        assert_eq!(meter.evaluate(52_002), HardCapReached);
        assert_eq!(meter.evaluate(77_001), HardCapReached);
    }

    #[test]
    fn budget_meter_handles_direct_cap_crossings_and_disabled_limits() {
        let mut meter = SessionBudgetMeter::default();
        meter.record_usage_usd(2.01);
        assert_eq!(meter.evaluate(25_000), BudgetGateStatus::HardCapReached);
        meter.session_budget_cap_usd = 0.0;
        assert_eq!(meter.evaluate(25_000), BudgetGateStatus::AutoPausedIdle);
        meter.record_user_activity(25_001);
        meter.idle_auto_pause_after_ms = 0;
        assert_eq!(meter.evaluate(u64::MAX), BudgetGateStatus::Active);
    }

    #[test]
    fn cloud_turn_cost_estimator_respects_envelope_exact_cost_and_tiers() {
        assert_eq!(
            estimate_cloud_turn_cost_usd("local", "openai", "gpt-6.1-terra", 10_000, 1_000, None),
            0.0
        );
        assert_eq!(
            estimate_cloud_turn_cost_usd(
                "remote",
                "remote",
                "muse-glimmer-1.5-30b",
                10_000,
                1_000,
                None
            ),
            0.0
        );
        assert_eq!(
            estimate_cloud_turn_cost_usd(
                "cloud",
                "custom",
                "openai/gpt-6.1-terra",
                1_000,
                500,
                Some(0.0123)
            ),
            0.0123
        );
        let terra = estimate_cloud_turn_cost_usd(
            "cloud",
            "openai",
            "gpt-6.1-terra",
            100_000,
            10_000,
            None,
        );
        assert!((terra - 0.35).abs() < 1e-6, "got {terra}");
        let sonnet = estimate_cloud_turn_cost_usd(
            "cloud",
            "anthropic",
            "claude-sonnet-5.5",
            100_000,
            10_000,
            None,
        );
        assert!((sonnet - 0.45).abs() < 1e-6, "got {sonnet}");
    }
}
