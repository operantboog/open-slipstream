use serde::{Deserialize, Serialize};
use slipstream_core::{SovereigntyError, SovereigntyMode};
use slipstream_decide::{DecisionObservation, QuestionKind, SystemOneDecider, TypedQuestion};
use thiserror::Error;

pub const BLOCK_MS: u32 = 20;
pub const END_OF_SPEECH_QUIET_BLOCKS: usize = 13; // 260 ms
pub const EARLY_STT_QUIET_BLOCKS: usize = 6; // 120 ms -> 140 ms head start!
pub const MAX_EARLY_STT_BLOCKS: usize = 150; // <= 3.0 seconds
pub const MAX_EARLY_ATTEMPTS: u8 = 2;
pub const RMS_VOICE_THRESHOLD: f64 = 380.0;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("Local STT refused non-loopback address (Voice stays on device): {0}")]
    NonLoopbackRefused(#[from] SovereigntyError),
    #[error("STT request failed: {0}")]
    SttFailed(String),
}

/// Checks if a 20 ms mono PCM16 block exceeds speech energy floor (`380` RMS threshold
/// adopted from `saadkamal/opensky` `app/speech.js`).
pub fn is_voiced_pcm16(samples: &[i16]) -> bool {
    if samples.is_empty() {
        return false;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    sum_sq > (samples.len() as f64) * (RMS_VOICE_THRESHOLD * RMS_VOICE_THRESHOLD)
}

/// Mixes 48 kHz stereo microphone PCM16 with optional system-audio loopback (attenuated -6 dB)
/// as observed in Skydive's audio mixer. System loopback defaults OFF for privacy.
pub fn mix_mic_and_system_loopback(
    mic: &[i16],
    system_loopback: Option<&[i16]>,
    loopback_enabled: bool,
) -> Vec<i16> {
    if !loopback_enabled {
        return mic.to_vec();
    }
    let Some(sys) = system_loopback else {
        return mic.to_vec();
    };
    mic.iter()
        .enumerate()
        .map(|(i, &m)| {
            let s = sys.get(i).copied().unwrap_or(0) as i32 / 2;
            (m as i32 + s).clamp(i16::MIN as i32, i16::MAX as i32) as i16
        })
        .collect()
}

/// Encodes mono PCM16 samples into an in-memory RIFF WAV byte buffer for zero-disk local Whisper/Parakeet calls.
pub fn encode_pcm16_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(data_bytes + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // Mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VadTransition {
    Idle,
    SpeechStarted,
    ContinuingSpeech {
        aborted_early_stt: bool,
    },
    TriggerSpeculativeEarlyStt {
        attempt: u8,
        buffered_samples: usize,
    },
    UtteranceComplete {
        used_early_stt: bool,
        total_samples: usize,
    },
}

/// State machine implementing OpenSky's `140 ms` Pause-Head-Start trick (`app/speech.js`):
/// - Starts speech after 4 consecutive voiced 20 ms blocks (retaining 14-block pre-roll).
/// - Fires `TriggerSpeculativeEarlyStt` at 6 quiet blocks (`120 ms`), giving local Parakeet-v3 /
///   Whisper `140 ms` to finish before block 13 (`260 ms`) commits the utterance!
/// - Discards the speculative pass immediately if the speaker resumes talking before block 13.
#[derive(Debug, Clone)]
pub struct PauseHeadStartDetector {
    active: bool,
    voiced_run: usize,
    quiet_run: usize,
    early_attempts: u8,
    early_in_flight: bool,
    blocks: Vec<Vec<i16>>,
}

impl Default for PauseHeadStartDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl PauseHeadStartDetector {
    pub fn new() -> Self {
        Self {
            active: false,
            voiced_run: 0,
            quiet_run: 0,
            early_attempts: 0,
            early_in_flight: false,
            blocks: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.voiced_run = 0;
        self.quiet_run = 0;
        self.early_attempts = 0;
        self.early_in_flight = false;
        self.blocks.clear();
    }

    pub fn buffered_pcm(&self) -> Vec<i16> {
        let total: usize = self.blocks.iter().map(|b| b.len()).sum();
        let mut out = Vec::with_capacity(total);
        for b in &self.blocks {
            out.extend_from_slice(b);
        }
        out
    }

    pub fn push_20ms_block(&mut self, block: &[i16]) -> VadTransition {
        let loud = is_voiced_pcm16(block);
        self.blocks.push(block.to_vec());

        if !self.active {
            if self.blocks.len() > 14 {
                self.blocks.remove(0);
            }
            self.voiced_run = if loud { self.voiced_run + 1 } else { 0 };
            if self.voiced_run >= 4 {
                self.active = true;
                self.quiet_run = 0;
                return VadTransition::SpeechStarted;
            }
            VadTransition::Idle
        } else if loud {
            let aborted = self.early_in_flight;
            self.early_in_flight = false;
            self.quiet_run = 0;
            VadTransition::ContinuingSpeech {
                aborted_early_stt: aborted,
            }
        } else {
            self.quiet_run += 1;
            if self.quiet_run == EARLY_STT_QUIET_BLOCKS
                && self.blocks.len() <= MAX_EARLY_STT_BLOCKS
                && self.early_attempts < MAX_EARLY_ATTEMPTS
            {
                self.early_attempts += 1;
                self.early_in_flight = true;
                return VadTransition::TriggerSpeculativeEarlyStt {
                    attempt: self.early_attempts,
                    buffered_samples: self.blocks.iter().map(|b| b.len()).sum(),
                };
            }
            if self.quiet_run >= END_OF_SPEECH_QUIET_BLOCKS || self.blocks.len() >= 1500 {
                let used_early = self.early_in_flight;
                let total_samples = self.blocks.iter().map(|b| b.len()).sum();
                self.active = false;
                self.voiced_run = 0;
                self.quiet_run = 0;
                self.early_in_flight = false;
                return VadTransition::UtteranceComplete {
                    used_early_stt: used_early,
                    total_samples,
                };
            }
            VadTransition::ContinuingSpeech {
                aborted_early_stt: false,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamingVoiceDecision {
    WaitMoreWords,
    DispatchEarlyClause { clause: String },
    BargeInInterrupt { correction: String },
}

/// Evaluates partial transcripts via System-1 (`Laya` / `JevK5`) every 80 ms to unlock
/// Skydive's mid-sentence Early Start (`>= 60%` pre-utterance dispatch) and `<100 ms` Barge-In.
pub async fn evaluate_partial_transcript(
    partial: &str,
    decider: &dyn SystemOneDecider,
) -> StreamingVoiceDecision {
    let trimmed = partial.trim();
    if trimmed.is_empty() {
        return StreamingVoiceDecision::WaitMoreWords;
    }

    let questions = [
        TypedQuestion {
            name: "is_barge_in".into(),
            instructions:
                "Is the speaker interrupting, stopping, or correcting the running action?".into(),
            kind: QuestionKind::Predicate,
        },
        TypedQuestion {
            name: "executable_now".into(),
            instructions:
                "Does this partial speech already contain a complete actionable desktop clause?"
                    .into(),
            kind: QuestionKind::Predicate,
        },
    ];

    if let Ok(ans) = decider
        .decide(
            &DecisionObservation {
                utterance: trimmed.to_string(),
                is_partial_speech: true,
                active_app: None,
                open_windows: vec![],
                ax_candidates: vec![],
                frame_jpeg: None,
            },
            &questions,
        )
        .await
    {
        let barge = ans
            .iter()
            .find(|a| a.name == "is_barge_in")
            .map(|a| a.top_choice == "yes" && a.probability >= 0.80)
            .unwrap_or(false);
        if barge {
            return StreamingVoiceDecision::BargeInInterrupt {
                correction: trimmed.to_string(),
            };
        }

        let ready = ans
            .iter()
            .find(|a| a.name == "executable_now")
            .map(|a| a.top_choice == "yes" && a.probability >= 0.85 && !a.abstain)
            .unwrap_or(false);
        if ready {
            // Split off leading clause if followed by " and " / " then "
            let clause = trimmed
                .split_once(" and ")
                .or_else(|| trimmed.split_once(" then "))
                .map(|(head, _)| head.trim().to_string())
                .unwrap_or_else(|| trimmed.to_string());
            return StreamingVoiceDecision::DispatchEarlyClause { clause };
        }
    }
    StreamingVoiceDecision::WaitMoreWords
}

/// Validates that "Voice stays on device" STT endpoints bind exclusively to `127.0.0.1` / `::1`,
/// refusing proxies, redirects, and LAN/cloud addresses (`Freefall` whisper-local contract).
pub fn verify_strict_local_stt_url(url: &str) -> Result<(), AudioError> {
    SovereigntyMode::LocalAirGap.verify_endpoint_url(url)?;
    Ok(())
}

/// Formats an optional concise end-of-task spoken summary (3-8 words max so TTS
/// never collides with user barge-in; solves the 19% silent-only reviewer complaint).
pub fn concise_tts_completion_summary(raw_summary: &str) -> String {
    let words: Vec<&str> = raw_summary.split_whitespace().take(8).collect();
    if words.is_empty() {
        "Done.".into()
    } else {
        let mut s = words.join(" ");
        if !s.ends_with('.') && !s.ends_with('!') {
            s.push('.');
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slipstream_decide::FastLocalSystemOne;

    #[test]
    fn pause_head_start_triggers_at_120ms_aborts_on_resumed_speech_and_commits_at_260ms() {
        let mut vad = PauseHeadStartDetector::new();
        let loud_block = vec![1200i16; 320];
        let quiet_block = vec![10i16; 320];

        assert_eq!(vad.push_20ms_block(&loud_block), VadTransition::Idle);
        assert_eq!(vad.push_20ms_block(&loud_block), VadTransition::Idle);
        assert_eq!(vad.push_20ms_block(&loud_block), VadTransition::Idle);
        assert_eq!(
            vad.push_20ms_block(&loud_block),
            VadTransition::SpeechStarted
        );

        // 6 quiet blocks (120 ms) -> triggers speculative early STT!
        for _ in 0..5 {
            assert!(matches!(
                vad.push_20ms_block(&quiet_block),
                VadTransition::ContinuingSpeech { .. }
            ));
        }
        assert!(matches!(
            vad.push_20ms_block(&quiet_block),
            VadTransition::TriggerSpeculativeEarlyStt { attempt: 1, .. }
        ));

        // User keeps speaking -> aborts early STT cleanly!
        assert_eq!(
            vad.push_20ms_block(&loud_block),
            VadTransition::ContinuingSpeech {
                aborted_early_stt: true
            }
        );

        // Now user finishes speaking (13 quiet blocks = 260 ms)
        let mut saw_early_2 = false;
        let mut completed = false;
        for _ in 0..13 {
            match vad.push_20ms_block(&quiet_block) {
                VadTransition::TriggerSpeculativeEarlyStt { attempt: 2, .. } => saw_early_2 = true,
                VadTransition::UtteranceComplete {
                    used_early_stt: true,
                    ..
                } => completed = true,
                _ => {}
            }
        }
        assert!(saw_early_2);
        assert!(completed);
    }

    #[tokio::test]
    async fn partial_speech_dispatches_early_clause_and_catches_barge_in() {
        let s1 = FastLocalSystemOne::default();
        let early = evaluate_partial_transcript("open Safari and search for quarterly", &s1).await;
        assert_eq!(
            early,
            StreamingVoiceDecision::DispatchEarlyClause {
                clause: "open Safari".into()
            }
        );

        let barge = evaluate_partial_transcript("wait actually click the second tab", &s1).await;
        assert!(matches!(
            barge,
            StreamingVoiceDecision::BargeInInterrupt { .. }
        ));
    }
}
