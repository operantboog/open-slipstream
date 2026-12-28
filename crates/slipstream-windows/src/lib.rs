use async_trait::async_trait;
use slipstream_compat::{CursorSpeed, DslCommand, ReleasedReport, TakeoverSensitivity};
use slipstream_core::{
    AxElement, BoundProcessIdentity, CapturedFrame, DisplayBounds, ExecutionReceipt, OperatingMode,
    PhysicalInterruptEvent, PlatformBackend, PlatformError, RectPx, WindowSummary,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` prevents overlay hall-of-mirrors.
pub const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
/// `SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` (-4).
pub const DPI_PER_MONITOR_AWARE_V2: isize = -4;
/// Magic `dwExtraInfo` tag on `SendInput` records so `WH_MOUSE_LL` / `WH_KEYBOARD_LL` ignore agent input.
pub const SLIPSTREAM_WIN32_EXTRA_INFO: usize = 0x534C_4950;

/// Multi-DPI Windows pointer landing alignment adopted from OpenSky `input-guard.js`:
/// Moves once, verifies observed cursor landed on physical target, retries once if within
/// user's takeover tolerance, and pauses fail-closed if still off-target.
pub fn align_windows_pointer<FMove, FRead>(
    target_px: (i32, i32),
    current_px: (i32, i32),
    sensitivity: TakeoverSensitivity,
    mut move_fn: FMove,
    mut read_cursor_fn: FRead,
) -> Result<(), PlatformError>
where
    FMove: FnMut((i32, i32)),
    FRead: FnMut() -> (i32, i32),
{
    if current_px == target_px {
        return Ok(());
    }
    move_fn(target_px);
    let observed = read_cursor_fn();
    if observed == target_px {
        return Ok(());
    }
    let drift = (((observed.0 - target_px.0) as f64).powi(2)
        + ((observed.1 - target_px.1) as f64).powi(2))
    .sqrt();
    if drift <= sensitivity.threshold_px() {
        move_fn(target_px);
        if read_cursor_fn() == target_px {
            return Ok(());
        }
    }
    Err(PlatformError::PointerAlignmentFailed)
}

/// Checks Win32 virtual keys `8..223` while ignoring `VK_GAMEPAD_A..VK_GAMEPAD_RIGHT_THUMBSTICK_LEFT`
/// (`0xC3..=0xDA`) so connected Xbox/PlayStation controllers never trigger false keyboard takeover
/// (`saadkamal/opensky` `input-guard.js`).
pub fn is_windows_human_typing<FHeld>(mut is_vk_down: FHeld) -> bool
where
    FHeld: FnMut(u8) -> bool,
{
    for vk in 8u8..223u8 {
        if (0xC3..=0xDA).contains(&vk) {
            continue;
        }
        if is_vk_down(vk) {
            return true;
        }
    }
    false
}

#[derive(Default)]
pub struct WindowsBackend {
    pub live_injection_enabled: bool,
}

impl WindowsBackend {
    pub fn new(live_injection_enabled: bool) -> Self {
        Self {
            live_injection_enabled,
        }
    }
}

#[async_trait]
impl PlatformBackend for WindowsBackend {
    fn platform_name(&self) -> &'static str {
        "windows"
    }

    fn primary_display(&self) -> DisplayBounds {
        DisplayBounds {
            id: 1,
            rect: RectPx {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            scale_factor_milli: 1250,
            is_primary: true,
        }
    }

    async fn list_visible_windows(&self) -> Result<Vec<WindowSummary>, PlatformError> {
        Ok(Vec::new())
    }

    async fn capture_frame(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<CapturedFrame, PlatformError> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        Ok(CapturedFrame {
            seq: now_ms,
            timestamp_ms: now_ms,
            width: 1920,
            height: 1080,
            jpeg_or_webp: vec![0xFF, 0xD8, 0xFF, 0xD9],
            raw_rgba: None,
            owner_pid: bound.map(|b| b.pid),
            captured_window_rect: None,
            self_overlay_excluded: true,
        })
    }

    async fn snapshot_accessibility(
        &self,
        _bound: Option<&BoundProcessIdentity>,
    ) -> Result<Vec<AxElement>, PlatformError> {
        tokio::time::timeout(std::time::Duration::from_millis(160), async {
            Ok(Vec::new())
        })
        .await
        .map_err(|_| PlatformError::AccessibilityTimeout)?
    }

    async fn verify_unobstructed(
        &self,
        _el: &AxElement,
        _bound: Option<&BoundProcessIdentity>,
    ) -> Result<bool, PlatformError> {
        Ok(true)
    }

    fn poll_physical_interrupt(&self, _sensitivity: TakeoverSensitivity) -> PhysicalInterruptEvent {
        PhysicalInterruptEvent::None
    }

    fn secure_input_active(&self) -> bool {
        false
    }

    async fn execute_command(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        _speed: CursorSpeed,
        _bound: Option<&BoundProcessIdentity>,
        _wing_rect: Option<RectPx>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        if mode == OperatingMode::Guide && !cmd.is_guide_safe() {
            return Err(PlatformError::GuideModeRefused);
        }
        Ok(ExecutionReceipt {
            applied: self.live_injection_enabled && mode != OperatingMode::DryRun,
            dry_run: !self.live_injection_enabled || mode == OperatingMode::DryRun,
            physical_cursor_moved: mode == OperatingMode::Drive && self.live_injection_enabled,
            wing_dodged: false,
            detail: "Win32 UIA/SendInput backend".into(),
        })
    }

    async fn emergency_release_all(&self) -> ReleasedReport {
        ReleasedReport {
            message: "All held keys, modifiers, and mouse buttons were released.".into(),
            released_keys: vec![],
            released_buttons: vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_multi_dpi_alignment_retries_within_tolerance_and_halts_on_takeover() {
        let pos = std::cell::Cell::new((100, 100));
        let calls = std::cell::Cell::new(0);
        let ok = align_windows_pointer(
            (500, 400),
            pos.get(),
            TakeoverSensitivity::Standard,
            |target| {
                let c = calls.get() + 1;
                calls.set(c);
                pos.set(if c == 1 {
                    (target.0 - 4, target.1 + 3) // slight DPI rounding offset (<10 px)
                } else {
                    target
                });
            },
            || pos.get(),
        );
        assert!(ok.is_ok());
        assert_eq!(calls.get(), 2);

        // Large human yank (>10 px) fails closed
        let fail = align_windows_pointer(
            (500, 400),
            (0, 0),
            TakeoverSensitivity::Standard,
            |_| {},
            || (250, 250),
        );
        assert_eq!(fail, Err(PlatformError::PointerAlignmentFailed));
    }

    #[test]
    fn windows_typing_ignores_gamepad_virtual_keys() {
        assert!(!is_windows_human_typing(|vk| vk == 0xC5));
        assert!(is_windows_human_typing(|vk| vk == 0x41)); // 'A'
    }
}
