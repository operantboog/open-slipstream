use crate::platform::CapturedFrame;
use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const DEFAULT_RING_CAPACITY: usize = 8;

#[derive(Debug, Clone)]
pub struct RingSlot {
    pub frame: CapturedFrame,
    pub content_sha256: [u8; 32],
}

/// Decoupled Clock-1 O(1) frame ring buffer (`N=8` observed in Skydive).
/// Never queues linearly; inference always samples the freshest frame at or after
/// a given timestamp and skips re-uploading byte-identical screens.
#[derive(Clone)]
pub struct FrameRing {
    capacity: usize,
    inner: Arc<RwLock<RingInner>>,
}

struct RingInner {
    slots: Vec<Option<RingSlot>>,
    write_idx: usize,
    total_pushed: u64,
    last_sent_hash: Option<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub enum SampledFrame {
    Fresh(RingSlot),
    Unchanged { seq: u64, timestamp_ms: u64 },
    Empty,
}

impl Default for FrameRing {
    fn default() -> Self {
        Self::new(DEFAULT_RING_CAPACITY)
    }
}

impl FrameRing {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(2);
        Self {
            capacity: cap,
            inner: Arc::new(RwLock::new(RingInner {
                slots: (0..cap).map(|_| None).collect(),
                write_idx: 0,
                total_pushed: 0,
                last_sent_hash: None,
            })),
        }
    }

    pub fn push(&self, frame: CapturedFrame) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(&frame.jpeg_or_webp);
        let digest: [u8; 32] = hasher.finalize().into();

        let mut g = self.inner.write();
        let idx = g.write_idx;
        g.slots[idx] = Some(RingSlot {
            frame,
            content_sha256: digest,
        });
        g.write_idx = (idx + 1) % self.capacity;
        g.total_pushed += 1;
        digest
    }

    pub fn latest(&self) -> Option<RingSlot> {
        let g = self.inner.read();
        if g.total_pushed == 0 {
            return None;
        }
        let last_idx = (g.write_idx + self.capacity - 1) % self.capacity;
        g.slots[last_idx].clone()
    }

    pub fn latest_at_or_after(&self, min_timestamp_ms: u64) -> Option<RingSlot> {
        let latest = self.latest()?;
        if latest.frame.timestamp_ms >= min_timestamp_ms {
            Some(latest)
        } else {
            None
        }
    }

    /// Samples the newest frame and deduplicates against the last transmitted
    /// hash (OpenSky unchanged-screen optimization saving ~1,100 image tokens/step).
    pub fn sample_for_model(&self) -> SampledFrame {
        let mut g = self.inner.write();
        if g.total_pushed == 0 {
            return SampledFrame::Empty;
        }
        let last_idx = (g.write_idx + self.capacity - 1) % self.capacity;
        let Some(slot) = g.slots[last_idx].clone() else {
            return SampledFrame::Empty;
        };
        if g.last_sent_hash == Some(slot.content_sha256) {
            SampledFrame::Unchanged {
                seq: slot.frame.seq,
                timestamp_ms: slot.frame.timestamp_ms,
            }
        } else {
            g.last_sent_hash = Some(slot.content_sha256);
            SampledFrame::Fresh(slot)
        }
    }

    pub fn total_pushed(&self) -> u64 {
        self.inner.read().total_pushed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_overwrites_in_o1_and_deduplicates_unchanged_frames() {
        let ring = FrameRing::new(8);
        for seq in 1..=12 {
            ring.push(CapturedFrame {
                seq,
                timestamp_ms: seq * 16,
                width: 1280,
                height: 720,
                jpeg_or_webp: vec![42; 64],
                raw_rgba: None,
                owner_pid: None,
                captured_window_rect: None,
                self_overlay_excluded: true,
            });
        }
        assert_eq!(ring.total_pushed(), 12);
        assert_eq!(ring.latest().unwrap().frame.seq, 12);

        match ring.sample_for_model() {
            SampledFrame::Fresh(s) => assert_eq!(s.frame.seq, 12),
            other => panic!("expected fresh, got {other:?}"),
        }
        match ring.sample_for_model() {
            SampledFrame::Unchanged { seq, .. } => assert_eq!(seq, 12),
            other => panic!("expected unchanged deduplication, got {other:?}"),
        }
    }
}
