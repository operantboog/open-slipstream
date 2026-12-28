use serde::{Deserialize, Serialize};
use slipstream_core::RectPx;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrWordBox {
    pub text: String,
    pub confidence: f32,
    pub rect: RectPx,
    pub end_of_line: bool,
}

/// Constant-time `O(W * H)` integral-image (summed-area table) local-contrast UI glyph filter
/// adopted from `saadkamal/opensky` `app/label-worker.js` (`radius = 16 px`).
/// Isolates crisp light-on-dark and dark-on-light UI button text into a binary mask (`0` = ink, `255` = background).
pub fn summed_area_contrast_binarize(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return Vec::new();
    }
    let stride = w + 1;
    let mut sum = vec![0u32; stride * (h + 1)];
    let mut gray = vec![0u8; w * h];

    for (y, rgba_row) in rgba[..w * h * 4].chunks_exact(w * 4).enumerate() {
        let mut row_acc = 0u32;
        let prev_sum_off = y * stride;
        let cur_sum_off = (y + 1) * stride;
        let gray_off = y * w;
        for (x, px) in rgba_row.as_chunks::<4>().0.iter().enumerate() {
            let lum = ((px[0] as u32 * 3 + px[1] as u32 * 6 + px[2] as u32) / 10) as u8;
            gray[gray_off + x] = lum;
            row_acc += lum as u32;
            sum[cur_sum_off + x + 1] = sum[prev_sum_off + x + 1] + row_acc;
        }
    }

    let radius: usize = 16;
    let mut mask = vec![255u8; w * h];
    for y in 0..h {
        let top = y.saturating_sub(radius);
        let bottom = (y + radius).min(h);
        let h_span = (bottom - top) as u32;
        let sum_top = &sum[top * stride..top * stride + stride];
        let sum_bot = &sum[bottom * stride..bottom * stride + stride];
        let gray_row = &gray[y * w..(y + 1) * w];
        let mask_row = &mut mask[y * w..(y + 1) * w];

        for x in 0..w {
            let left = x.saturating_sub(radius);
            let right = (x + radius).min(w);
            let area = ((right - left) as u32 * h_span).max(1);
            let region_sum = (sum_bot[right] + sum_top[left]) - (sum_bot[left] + sum_top[right]);
            let mean = (region_sum / area) as i32;
            let g = gray_row[x] as i32;

            let light_ink = g > 194 && g > mean + 33 && mean < 165;
            let dark_ink = g < 68 && g + 33 < mean && mean > 120;
            if light_ink || dark_ink {
                mask_row[x] = 0;
            }
        }
    }
    mask
}

fn clean_phrase(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Unambiguous Stage-1.5 local OCR label matcher adopted from OpenSky `app/pointing.js`:
/// - Strips leading `"the "` and trailing `" button|tab|link"`.
/// - Drops low-confidence (`<0.65`) leading vertical-bar icon artifacts (`ii`, `ll`, `1`).
/// - Returns normalized `0..1000` coordinates ONLY when exactly one high-confidence (`>=0.78`)
///   line match exists on screen.
pub fn match_ocr_word_boxes(
    words: &[OcrWordBox],
    target_query: &str,
    frame_w: u32,
    frame_h: u32,
) -> Option<(i32, i32)> {
    if frame_w == 0 || frame_h == 0 {
        return None;
    }
    let cleaned = clean_phrase(target_query);
    let full = cleaned.strip_prefix("the ").unwrap_or(&cleaned).to_string();
    let stripped = full
        .strip_suffix(" button")
        .or_else(|| full.strip_suffix(" tab"))
        .or_else(|| full.strip_suffix(" link"))
        .unwrap_or(&full)
        .to_string();
    if stripped.len() < 2 {
        return None;
    }

    let mut matches = Vec::new();
    let mut line: Vec<&OcrWordBox> = Vec::new();

    for w in words {
        let wt = clean_phrase(&w.text);
        if !wt.is_empty() {
            line.push(w);
        }
        if !w.end_of_line {
            continue;
        }
        if line.len() > 1 && line[0].confidence < 0.65 {
            let first_t = clean_phrase(&line[0].text);
            if matches!(first_t.as_str(), "ii" | "ll" | "il" | "li" | "1") {
                line.remove(0);
            }
        }
        let joined = line
            .iter()
            .map(|x| clean_phrase(&x.text))
            .collect::<Vec<_>>()
            .join(" ");
        if (joined == full || joined == stripped) && line.iter().all(|x| x.confidence >= 0.78) {
            let left = line.first().unwrap().rect.x;
            let last_r = line.last().unwrap().rect;
            let right = last_r.x + last_r.width as i32;
            let top = line.iter().map(|x| x.rect.y).min().unwrap_or(0);
            let bottom = line
                .iter()
                .map(|x| x.rect.y + x.rect.height as i32)
                .max()
                .unwrap_or(0);

            let nx = ((500i64 * (left + right) as i64) / frame_w as i64) as i32;
            let ny = ((500i64 * (top + bottom) as i64) / frame_h as i64) as i32;
            if (0..=1000).contains(&nx) && (0..=1000).contains(&ny) {
                matches.push((nx, ny));
            }
        }
        line.clear();
    }

    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summed_area_binarizer_and_ocr_matcher_locate_unique_mute_button() {
        let mut rgba = vec![40u8; 64 * 64 * 4];
        // Paint bright white glyph pixel at (32, 32)
        let idx = (32 * 64 + 32) * 4;
        rgba[idx] = 250;
        rgba[idx + 1] = 250;
        rgba[idx + 2] = 250;
        rgba[idx + 3] = 255;
        let mask = summed_area_contrast_binarize(&rgba, 64, 64);
        assert_eq!(mask[32 * 64 + 32], 0); // detected as crisp ink!

        let boxes = vec![
            OcrWordBox {
                text: "||".into(), // leading icon noise
                confidence: 0.40,
                rect: RectPx {
                    x: 180,
                    y: 900,
                    width: 12,
                    height: 20,
                },
                end_of_line: false,
            },
            OcrWordBox {
                text: "Mute".into(),
                confidence: 0.94,
                rect: RectPx {
                    x: 200,
                    y: 900,
                    width: 80,
                    height: 24,
                },
                end_of_line: true,
            },
        ];
        let pt = match_ocr_word_boxes(&boxes, "the Mute button", 1000, 1000).unwrap();
        assert_eq!(pt, (240, 912));
    }
}
