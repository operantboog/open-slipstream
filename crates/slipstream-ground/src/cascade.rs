use crate::ocr_fast::{OcrWordBox, match_ocr_word_boxes};
use serde::{Deserialize, Serialize};
use slipstream_core::{AxElement, RectPx};
use slipstream_decide::{DecisionObservation, QuestionKind, SystemOneDecider, TypedQuestion};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroundingVia {
    AxSystemOne { element_id: String },
    LocalContrastOcr,
    GroundCascadeZoom { zoom_factor: u8 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroundedTarget {
    pub norm_point: (i32, i32),
    pub via: GroundingVia,
    pub confidence: f64,
    pub latency_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuadrantRoi {
    pub crop_px: RectPx,
    pub zoom_factor: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoomGuardError {
    /// Mirrors NVIDIA NOCA's `visual_tools.py` invariant: a zoomed screenshot crop is retained
    /// evidence and MUST NOT be zoomed recursively.
    RecursiveZoomForbidden,
}

impl std::fmt::Display for ZoomGuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RecursiveZoomForbidden => {
                write!(
                    f,
                    "Zooms cannot be zoomed again; inspect or act on the current crop or capture a fresh full frame."
                )
            }
        }
    }
}

impl std::error::Error for ZoomGuardError {}

/// Checked wrapper around `compute_quadrant_roi` that forbids recursive zoom-on-zoom crops.
pub fn compute_quadrant_roi_checked(
    coarse_norm: (i32, i32),
    frame_w: u32,
    frame_h: u32,
    zoom_factor: u8,
    already_zoomed: bool,
) -> Result<QuadrantRoi, ZoomGuardError> {
    if already_zoomed {
        return Err(ZoomGuardError::RecursiveZoomForbidden);
    }
    Ok(compute_quadrant_roi(
        coarse_norm,
        frame_w,
        frame_h,
        zoom_factor,
    ))
}

/// Computes a 3x-4x native-resolution zoom crop centered around a coarse `norm1000`
/// hint so 4B-8B local VLMs (`GroundGUI-8B` / `Qwen3-VL-4B`) resolve tiny 4K CAD/IDE icons.
pub fn compute_quadrant_roi(
    coarse_norm: (i32, i32),
    frame_w: u32,
    frame_h: u32,
    zoom_factor: u8,
) -> QuadrantRoi {
    let z = zoom_factor.clamp(2, 4) as u32;
    let crop_w = (frame_w / z).max(64).min(frame_w);
    let crop_h = (frame_h / z).max(64).min(frame_h);
    let cx = ((coarse_norm.0.clamp(0, 1000) as i64 * frame_w as i64) / 1000) as i32;
    let cy = ((coarse_norm.1.clamp(0, 1000) as i64 * frame_h as i64) / 1000) as i32;

    let x = (cx - (crop_w as i32) / 2).clamp(0, (frame_w - crop_w) as i32);
    let y = (cy - (crop_h as i32) / 2).clamp(0, (frame_h - crop_h) as i32);

    QuadrantRoi {
        crop_px: RectPx {
            x,
            y,
            width: crop_w,
            height: crop_h,
        },
        zoom_factor: z as u8,
    }
}

/// Crops an RGBA buffer to `roi.crop_px` for Stage-2 `GroundCascade` high-DPI magnification.
pub fn crop_quadrant_roi_rgba(
    rgba: &[u8],
    frame_w: u32,
    frame_h: u32,
    roi: &QuadrantRoi,
) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(frame_w, frame_h, rgba.to_vec())?;
    let sub = image::imageops::crop_imm(
        &img,
        roi.crop_px.x as u32,
        roi.crop_px.y as u32,
        roi.crop_px.width,
        roi.crop_px.height,
    )
    .to_image();
    Some(sub.into_raw())
}

/// Maps local `norm1000` coordinates predicted inside a zoomed ROI crop back to full-screen `norm1000`.
pub fn unproject_roi_norm1000(
    roi_norm: (i32, i32),
    roi: &QuadrantRoi,
    frame_w: u32,
    frame_h: u32,
) -> (i32, i32) {
    let px = roi.crop_px.x as f64 + (roi_norm.0 as f64 / 1000.0) * roi.crop_px.width as f64;
    let py = roi.crop_px.y as f64 + (roi_norm.1 as f64 / 1000.0) * roi.crop_px.height as f64;
    let full_nx = ((px / frame_w.max(1) as f64) * 1000.0).round() as i32;
    let full_ny = ((py / frame_h.max(1) as f64) * 1000.0).round() as i32;
    (full_nx.clamp(0, 1000), full_ny.clamp(0, 1000))
}

/// 3-Stage Progressive Target Resolver:
/// 1. Stage 1: Scoped AX Tree + System-1 Decision Model (`13-35 ms`)
/// 2. Stage 1.5: Summed-Area Local Contrast OCR (`~30 ms`)
/// 3. Stage 2: `GroundCascade` 4x ROI Zoom VLM callback (`60-290 ms`)
pub struct GroundCascadeResolver<'a> {
    pub decider: &'a dyn SystemOneDecider,
}

impl<'a> GroundCascadeResolver<'a> {
    pub async fn resolve<FVlm>(
        &self,
        target_description: &str,
        ax_candidates: &[AxElement],
        ocr_boxes: &[OcrWordBox],
        frame_dims: (u32, u32),
        mut zoom_vlm_fn: FVlm,
    ) -> Option<GroundedTarget>
    where
        FVlm: FnMut(&str, QuadrantRoi) -> Option<((i32, i32), f64)>,
    {
        let t0 = Instant::now();

        // Stage 1: AX + System-1 Decision Model (up to 51 AX nodes + FALLBACK_TO_VISION = 52 max)
        if !ax_candidates.is_empty() {
            let mut options: Vec<String> = ax_candidates
                .iter()
                .take(51)
                .map(|e| e.id.clone())
                .collect();
            options.push("FALLBACK_TO_VISION".into());

            let q = [TypedQuestion {
                name: "pick_ax".into(),
                instructions: format!("Pick the UI control matching: {target_description}"),
                kind: QuestionKind::Choice { options },
            }];
            if let Ok(ans) = self
                .decider
                .decide(
                    &DecisionObservation {
                        utterance: target_description.to_string(),
                        is_partial_speech: false,
                        active_app: None,
                        open_windows: vec![],
                        ax_candidates: ax_candidates.to_vec(),
                        frame_jpeg: None,
                    },
                    &q,
                )
                .await
                && let Some(first) = ans.first()
                && !first.abstain
                && first.top_choice != "FALLBACK_TO_VISION"
                && let Some(el) = ax_candidates.iter().find(|e| e.id == first.top_choice)
            {
                return Some(GroundedTarget {
                    norm_point: el.norm_center,
                    via: GroundingVia::AxSystemOne {
                        element_id: el.id.clone(),
                    },
                    confidence: first.probability,
                    latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
                });
            }
        }

        // Stage 1.5: Summed-Area Local Contrast OCR Fast-Path
        if let Some(pt) =
            match_ocr_word_boxes(ocr_boxes, target_description, frame_dims.0, frame_dims.1)
        {
            return Some(GroundedTarget {
                norm_point: pt,
                via: GroundingVia::LocalContrastOcr,
                confidence: 0.88,
                latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
            });
        }

        // Stage 2: 4x ROI Zoom GroundCascade
        let roi = compute_quadrant_roi((500, 500), frame_dims.0, frame_dims.1, 4);
        let (local_norm, conf) = zoom_vlm_fn(target_description, roi)?;
        let full_norm = unproject_roi_norm1000(local_norm, &roi, frame_dims.0, frame_dims.1);
        Some(GroundedTarget {
            norm_point: full_norm,
            via: GroundingVia::GroundCascadeZoom {
                zoom_factor: roi.zoom_factor,
            },
            confidence: conf,
            latency_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slipstream_decide::FastLocalSystemOne;

    #[tokio::test]
    async fn cascade_escalates_cleanly_from_ax_to_ocr_to_4x_zoom() {
        let s1 = FastLocalSystemOne::default();
        let resolver = GroundCascadeResolver { decider: &s1 };

        // No AX match, no OCR match -> hits 4x GroundCascade zoom and unprojects cleanly
        let hit = resolver
            .resolve(
                "tiny timeline razor icon",
                &[],
                &[],
                (3840, 2160),
                |_desc, roi| {
                    assert_eq!(roi.zoom_factor, 4);
                    assert_eq!(roi.crop_px.width, 960);
                    Some(((500, 500), 0.91))
                },
            )
            .await
            .unwrap();
        assert_eq!(hit.norm_point, (500, 500));
        assert_eq!(hit.via, GroundingVia::GroundCascadeZoom { zoom_factor: 4 });
    }
}
