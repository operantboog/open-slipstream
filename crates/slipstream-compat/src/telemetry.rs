use crate::dsl::{CursorSpeed, DslError, validate_envelope_size};
use serde::{Deserialize, Serialize};

/// All 18 binary-observed latency stage metrics from Skydive E-17.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TelemetryStages {
    pub capture_to_ready_ms: Option<f64>,
    pub first_frame_preparation_ms: Option<f64>,
    pub video_queue_to_send_ms: Option<f64>,
    pub network_round_trip_ms: Option<f64>,
    pub offer_to_ready_ms: Option<f64>,
    pub data_channel_open_to_session_created_ms: Option<f64>,
    pub time_to_first_token_ms: Option<f64>,
    pub ttft_ms: Option<f64>,
    pub tbt_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub capture_to_first_accepted_token_ms: Option<f64>,
    pub speech_to_first_frame_ms: Option<f64>,
    pub speech_to_first_action_ms: Option<f64>,
    pub submit_to_first_frame_ms: Option<f64>,
    /// Receipt-backed interval from request admission to the first input dispatch.
    pub submit_to_first_action_ms: Option<f64>,
    /// Time from a ready burst observation to its first accepted input dispatch.
    pub first_action_dispatch_ms: Option<f64>,
    pub wait_to_inject_ms: Option<f64>,
    pub injected_to_completed_ms: Option<f64>,
}

impl TelemetryStages {
    pub fn total_perceive_to_click_ms(&self) -> f64 {
        if let Some(from_submit) = self.submit_to_first_action_ms {
            return from_submit + self.injected_to_completed_ms.unwrap_or_default();
        }
        self.capture_to_ready_ms.unwrap_or(0.0)
            + self.video_queue_to_send_ms.unwrap_or(0.0)
            + self.network_round_trip_ms.unwrap_or(0.0)
            + self.ttft_ms.or(self.time_to_first_token_ms).unwrap_or(0.0)
            + self.first_action_dispatch_ms.unwrap_or(0.0)
            + self.wait_to_inject_ms.unwrap_or(0.0)
            + self.injected_to_completed_ms.unwrap_or(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamCodec {
    H264LowLatency,
    DirtyTileWebp,
    DualWebRtcAndDelta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamProfile {
    pub idle_fps: u8,
    pub active_fps: u8,
    pub max_long_edge_px: u32,
    pub gop_seconds: u8,
    pub zero_b_frames: bool,
    pub frame_ring_slots: usize,
    pub codec: StreamCodec,
}

impl Default for StreamProfile {
    fn default() -> Self {
        Self {
            idle_fps: 2,
            active_fps: 20,
            max_long_edge_px: 1440,
            gop_seconds: 1,
            zero_b_frames: true,
            frame_ring_slots: 8,
            codec: StreamCodec::DualWebRtcAndDelta,
        }
    }
}

/// 3-tier pointer takeover sensitivity adopted from OpenSky `input-guard.js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TakeoverSensitivity {
    Sensitive,  // 5 logical px (macOS trackpad default)
    Standard,   // 10 logical px (Windows mouse default)
    Controller, // 16 logical px + <=25 px/s slow drift capped at 64 px
}

impl TakeoverSensitivity {
    pub fn threshold_px(self) -> f64 {
        match self {
            Self::Sensitive => 5.0,
            Self::Standard => 10.0,
            Self::Controller => 16.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeoverHysteresis {
    pub sensitivity: TakeoverSensitivity,
    pub double_esc_window_ms: u64,
    pub click_quiet_period_ms: u64,
    pub keyboard_quiet_period_ms: u64,
    pub pointer_quiet_period_ms: u64,
}

impl Default for TakeoverHysteresis {
    fn default() -> Self {
        Self {
            sensitivity: if cfg!(target_os = "windows") {
                TakeoverSensitivity::Standard
            } else {
                TakeoverSensitivity::Sensitive
            },
            double_esc_window_ms: 1_000,
            click_quiet_period_ms: 350,
            keyboard_quiet_period_ms: 450,
            pointer_quiet_period_ms: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SkydiveCompatProfile {
    pub stream: StreamProfile,
    pub takeover: TakeoverHysteresis,
    pub cursor_speed: CursorSpeed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub tag: String,
    pub t: String,
    pub id: String,
    pub session: String,
    pub rev: u64,
    pub ts_ms: u64,
    pub data: serde_json::Value,
}

impl Envelope {
    pub fn new(
        event_type: impl Into<String>,
        session: impl Into<String>,
        rev: u64,
        ts_ms: u64,
        data: serde_json::Value,
    ) -> Self {
        Self {
            tag: "slipstream_v1_event".to_string(),
            t: event_type.into(),
            id: uuid::Uuid::new_v4().to_string(),
            session: session.into(),
            rev,
            ts_ms,
            data,
        }
    }

    pub fn to_wire_bytes(&self) -> Result<Vec<u8>, DslError> {
        let bytes = serde_json::to_vec(self).map_err(|e| DslError::MalformedArgs {
            verb: "envelope".into(),
            detail: e.to_string(),
        })?;
        validate_envelope_size(&bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn admission_clock_includes_waits_before_dispatch_exactly_once() {
        let mut timing = TelemetryStages {
            capture_to_ready_ms: Some(7.0),
            first_action_dispatch_ms: Some(5.0),
            ttft_ms: Some(8.0),
            injected_to_completed_ms: Some(2.0),
            ..Default::default()
        };
        assert_eq!(timing.total_perceive_to_click_ms(), 22.0);
        timing.submit_to_first_action_ms = Some(34.0);
        assert_eq!(timing.total_perceive_to_click_ms(), 36.0);
        timing.submit_to_first_action_ms = Some(0.0);
        assert_eq!(timing.total_perceive_to_click_ms(), 2.0);
    }
}
