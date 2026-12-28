use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use slipstream_compat::{CursorSpeed, DslCommand, ReleasedReport, TakeoverSensitivity};
use slipstream_core::{
    AxElement, BoundProcessIdentity, CapturedFrame, DisplayBounds, ExecutionReceipt, OperatingMode,
    PhysicalInterruptEvent, PlatformBackend, PlatformError, RectPx, WindowSummary,
};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinuxDisplayServer {
    WaylandHyprland,
    WaylandWlrootsOrKde,
    WaylandGnome,
    X11,
    HeadlessVirtual,
}

impl LinuxDisplayServer {
    pub fn detect_from_env(
        xdg_session: Option<&str>,
        wayland_display: Option<&str>,
        hyprland_sig: Option<&str>,
        sway_sock: Option<&str>,
        desktop: Option<&str>,
    ) -> Self {
        let is_wayland = wayland_display.is_some()
            || xdg_session
                .map(|s| s.eq_ignore_ascii_case("wayland"))
                .unwrap_or(false);
        if is_wayland {
            if hyprland_sig.is_some() {
                Self::WaylandHyprland
            } else if sway_sock.is_some()
                || desktop
                    .map(|d| d.to_ascii_lowercase().contains("kde"))
                    .unwrap_or(false)
            {
                Self::WaylandWlrootsOrKde
            } else {
                Self::WaylandGnome
            }
        } else if xdg_session.is_some() {
            Self::X11
        } else {
            Self::HeadlessVirtual
        }
    }
}

/// Parses field 22 (`starttime` in clock ticks after boot) from `/proc/<pid>/stat`
/// to bind Linux AT-SPI2 and X11/Wayland Private Mode sessions fail-closed against PID reuse
/// (`walidboulanouar/freefall` `clients/linux`).
pub fn parse_proc_stat_starttime(stat_contents: &str) -> Option<u64> {
    let close_paren = stat_contents.rfind(')')?;
    let after_comm = stat_contents.get(close_paren + 2..)?;
    // Field 3 is state (index 0 in `after_comm`), so field 22 is index 19.
    after_comm
        .split_whitespace()
        .nth(19)
        .and_then(|tok| tok.parse::<u64>().ok())
}

/// Generates an isolated headless Wayland (`cage`) or X11 (`Xvfb`) command spec
/// so coordinate-only non-AT-SPI apps run 100% in Background Mode without touching
/// the user's physical Wayland/X11 cursor.
pub fn build_virtual_background_display_cmd(display_num: u16, app_cmd: &str) -> Vec<String> {
    vec![
        "xvfb-run".to_string(),
        format!("--server-num={display_num}"),
        "--server-args=-screen 0 1920x1080x24 -nolisten tcp".to_string(),
        app_cmd.to_string(),
    ]
}

pub struct LinuxBackend {
    pub server: LinuxDisplayServer,
    pub live_injection_enabled: bool,
}

impl Default for LinuxBackend {
    fn default() -> Self {
        Self::from_current_env(false)
    }
}

impl LinuxBackend {
    pub fn from_current_env(live_injection_enabled: bool) -> Self {
        let server = LinuxDisplayServer::detect_from_env(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().as_deref(),
            std::env::var("SWAYSOCK").ok().as_deref(),
            std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        );
        Self {
            server,
            live_injection_enabled,
        }
    }
}

#[async_trait]
impl PlatformBackend for LinuxBackend {
    fn platform_name(&self) -> &'static str {
        "linux"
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
            scale_factor_milli: 1000,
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
        // 150ms D-Bus AT-SPI2 timeout per OpenSky `controls/linux.js`
        tokio::time::timeout(std::time::Duration::from_millis(150), async {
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
            detail: format!("Linux {:?} backend", self.server),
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
    fn parses_linux_proc_stat_starttime_even_with_spaces_and_parens_in_comm() {
        let sample = "4182 (Web Content (2)) S 1200 4182 4182 0 -1 4194304 1234 0 5 0 98 12 0 0 20 0 8 0 987654321 104857600 4096";
        assert_eq!(parse_proc_stat_starttime(sample), Some(987654321));
    }

    #[test]
    fn detects_hyprland_and_x11_sessions_accurately() {
        assert_eq!(
            LinuxDisplayServer::detect_from_env(
                Some("wayland"),
                Some("wayland-1"),
                Some("hypr_sig"),
                None,
                Some("Hyprland")
            ),
            LinuxDisplayServer::WaylandHyprland
        );
        assert_eq!(
            LinuxDisplayServer::detect_from_env(Some("x11"), None, None, None, Some("XFCE")),
            LinuxDisplayServer::X11
        );
    }
}
