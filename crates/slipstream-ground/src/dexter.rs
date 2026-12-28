use serde::{Deserialize, Serialize};
use slipstream_core::{SovereigntyError, SovereigntyMode};

/// 7-vertex cursor arrow polygon adopted from Freefall `point/dexter.py` so
/// `Dexter-1-0.8B` perceives the virtual Background-Mode cursor without moving the real pointer.
pub const VIRTUAL_CURSOR_POLYGON: [(i32, i32); 7] = [
    (0, 0),
    (0, 17),
    (4, 13),
    (7, 20),
    (10, 19),
    (7, 12),
    (12, 12),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DexterConfig {
    pub ws_url: String,
    pub max_seconds: f64,
    pub max_presses: u32,
}

impl Default for DexterConfig {
    fn default() -> Self {
        Self {
            ws_url: "ws://127.0.0.1:8770/ws".into(),
            max_seconds: 15.0,
            max_presses: 12,
        }
    }
}

impl DexterConfig {
    pub fn validate(&self, sovereignty: SovereigntyMode) -> Result<(), SovereigntyError> {
        sovereignty.verify_endpoint_url(&self.ws_url)?;
        Ok(())
    }
}

/// Paints a crisp high-contrast virtual cursor marker onto a target window's RGBA buffer
/// at `(vx, vy)` for Background-Mode VLA tracking.
pub fn draw_virtual_cursor_rgba(rgba: &mut [u8], width: u32, height: u32, vx: i32, vy: i32) {
    for (dx, dy) in VIRTUAL_CURSOR_POLYGON {
        let px = vx + dx;
        let py = vy + dy;
        if px >= 0 && py >= 0 && (px as u32) < width && (py as u32) < height {
            let idx = ((py as u32 * width + px as u32) * 4) as usize;
            if idx + 3 < rgba.len() {
                rgba[idx] = 0x3E; // Machined Cobalt R
                rgba[idx + 1] = 0x63; // G
                rgba[idx + 2] = 0xDD; // B
                rgba[idx + 3] = 0xFF;
            }
        }
    }
}
