//! Capture a verified macOS window without a filesystem round trip.
use crate::{BoundProcessIdentity, CapturedFrame, MacOsBackend, PlatformError, RectPx};

// WebKit can expose its window before it has populated accessibility. An
// empty, complete first observation can wait briefly before target selection.
// Never apply this rule to a revalidation, a failed read or an input event.
#[cfg(any(target_os = "macos", test))]
fn waiting_for_buttons(scan: &crate::ax_worker::WindowScan, rect: RectPx) -> bool {
    scan.windows == [rect]
        && scan.masks.is_empty()
        && scan.buttons.as_ref().is_some_and(Vec::is_empty)
}

#[cfg(target_os = "macos")]
const FIRST_TREE_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// Only a complete, unchanged AX census may authorize visual button targeting.
pub struct WindowFrame {
    pub frame: CapturedFrame,
    pub started: std::time::Instant,
    pub window_id: u64,
    pub buttons: Option<Vec<(RectPx, bool)>>,
    pub post_controls: Option<ButtonRefresh>,
}

/// One independently acquired, post-image list of scrubbed controls. The
/// caller can consume this only once, in the same visual turn. A late
/// handoff requires another full read, and a mismatch always stops input.
pub struct ButtonRefresh {
    controls: Vec<crate::AxElement>,
    completed: Option<std::time::SystemTime>,
    owner: BoundProcessIdentity,
    window: u64,
}

impl ButtonRefresh {
    const MAX_HANDOFF: std::time::Duration = std::time::Duration::from_millis(12);

    pub fn agrees_with(&self, observed: &[crate::AxElement]) -> bool {
        self.window != 0
            && !self.controls.is_empty()
            && self.controls == observed
            && self.controls.iter().all(|el| el.window_id == self.window)
    }

    fn checked(
        self,
        owner: &BoundProcessIdentity,
        observed: &[crate::AxElement],
        pin: &slipstream_core::ClickConstraint,
        now: std::time::SystemTime,
    ) -> Result<Option<Vec<crate::AxElement>>, PlatformError> {
        if self.owner != *owner
            || self.window != pin.window_id
            || !self.agrees_with(observed)
            || std::time::Instant::now() >= pin.expires
        {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        // Charge transport, queueing and verification to the age. An absent
        // timestamp or backwards clock also requires a separate snapshot.
        // The independent monotonic frame expiry is never extended.
        let timely = self
            .completed
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|d| d < Self::MAX_HANDOFF);
        Ok(timely.then_some(self.controls))
    }

    pub fn consume(
        self,
        mac: &MacOsBackend,
        owner: &BoundProcessIdentity,
        observed: &[crate::AxElement],
        pin: &slipstream_core::ClickConstraint,
    ) -> Result<Option<Vec<crate::AxElement>>, PlatformError> {
        #[cfg(target_os = "macos")]
        let window = {
            mac.check_scan_access()?;
            Some(mac.capture_target(owner, true)?)
        };
        #[cfg(not(target_os = "macos"))]
        let window: Option<crate::WindowSummary> = None;
        use crate::PlatformBackend;
        if !mac.is_live_injection()
            || !pin.is_current(mac.ax_worker_generation())
            || window.is_none_or(|w| !pin.permits(&w, pin.point, &mac.primary_display()))
        {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        self.checked(owner, observed, pin, std::time::SystemTime::now())
    }
}

impl MacOsBackend {
    /// Used only before the first observation of a literal button request.
    /// All later identity, hover and dispatch checks use a single fresh read.
    pub async fn initial_button_controls(
        &self,
        bound: &BoundProcessIdentity,
        active: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<crate::AxElement>, PlatformError> {
        use crate::PlatformBackend;
        if !active() {
            return Err(PlatformError::EmergencyStop);
        }
        if self.is_hermetic_test_mode() {
            return self.snapshot_accessibility(Some(bound)).await;
        }
        #[cfg(target_os = "macos")]
        let generation = self.ax_worker_generation();
        #[cfg(target_os = "macos")]
        if self.is_live_injection() {
            self.check_scan_access()?;
        }
        let first = self.snapshot_accessibility(Some(bound)).await?;
        #[cfg(target_os = "macos")]
        if self.is_live_injection() {
            self.check_scan_access()?;
        }
        #[cfg(target_os = "macos")]
        if first.is_empty() && self.is_live_injection() {
            let window = self.capture_target(bound, true)?;
            let check = || -> Result<(), PlatformError> {
                if !active() {
                    return Err(PlatformError::EmergencyStop);
                }
                self.check_scan_access()?;
                if self.ax_worker_generation() != generation
                    || self.capture_target(bound, true)? != window
                {
                    return Err(PlatformError::TargetObstructedOrChanged);
                }
                Ok(())
            };
            check()?;
            let scan = self.checked_window_scan(bound.pid, &[window.rect]).await?;
            if scan.windows != [window.rect] || !scan.masks.is_empty() || scan.buttons.is_none() {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            if waiting_for_buttons(&scan, window.rect) {
                tokio::time::sleep(FIRST_TREE_DELAY).await;
            }
            check()?;
            let ready = self.snapshot_accessibility(Some(bound)).await?;
            check()?;
            return Ok(ready);
        }
        Ok(first)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn capture_target(
        &self,
        bound: &BoundProcessIdentity,
        single: bool,
    ) -> Result<crate::WindowSummary, PlatformError> {
        if bound.pid == 0 || bound.start_time_ticks == 0 {
            return Err(PlatformError::ProcessIdentityMismatch(
                "Missing bound process identity".into(),
            ));
        }
        let mut windows = self
            .window_geometry(true)
            .into_iter()
            .filter(|w| w.owner_pid == bound.pid);
        let Some(window) = windows.next() else {
            return Err(PlatformError::ProcessIdentityMismatch(
                "Bound process is no longer visible".into(),
            ));
        };
        if window.start_time_ticks != bound.start_time_ticks {
            return Err(PlatformError::ProcessIdentityMismatch(
                "Bound process changed".into(),
            ));
        }
        if !(1..=u32::MAX as u64).contains(&window.window_id)
            || window.rect.width == 0
            || window.rect.height == 0
            || windows.any(|other| single || other.rect == window.rect)
        {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        Ok(window)
    }

    /// A visual command requires a single on-screen window, even when the same
    /// process owns multiple overlapping documents. Never capture the display
    /// as a fallback. No pixels are returned when the scan was incomplete.
    pub async fn capture_button_pair(
        &self,
        bound: &BoundProcessIdentity,
        active: &(dyn Fn() -> bool + Sync),
        initial: bool,
    ) -> Result<[WindowFrame; 2], PlatformError> {
        #[cfg(target_os = "macos")]
        {
            use crate::PlatformBackend;
            let window = self.capture_target(bound, true)?;
            let display = self.primary_display().rect;
            if window.rect.x < 0
                || window.rect.y < 0
                || (window.rect.x as u32).saturating_add(window.rect.width) > display.width
                || (window.rect.y as u32).saturating_add(window.rect.height) > display.height
            {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            self.capture_window(bound, window, Some(active), initial)
                .await?
                .ok_or(PlatformError::TargetObstructedOrChanged)?
                .try_into()
                .map_err(|_| PlatformError::TargetObstructedOrChanged)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (bound, active, initial);
            Err(PlatformError::TargetObstructedOrChanged)
        }
    }
}

// Only ordinary observation may use AX when no pixels are available.
// Secure Input is a stop even if it clears before the next local check.
#[cfg(any(target_os = "macos", test))]
pub(super) fn optional_image<T>(
    image: Result<T, PlatformError>,
) -> Result<Option<T>, PlatformError> {
    match image {
        Ok(value) => Ok(Some(value)),
        Err(
            PlatformError::ScreenCaptureDenied
            | PlatformError::WindowCaptureUnavailable
            | PlatformError::WindowScanLimit
            | PlatformError::AccessibilityTimeout
            | PlatformError::Backend(_),
        ) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(any(target_os = "macos", test))]
async fn join_delayed_preflight<S, P>(
    scan: impl Future<Output = S>,
    delay: impl Future<Output = ()>,
    permission: impl Future<Output = P>,
) -> (S, P) {
    // The delay only estimates when the AX walk will finish. Once it
    // finishes, waiting longer cannot improve overlap or grant freshness.
    // If the timer wins, keep polling the same supervised scan.
    tokio::pin!(scan);
    tokio::select! {
        biased;
        completed = &mut scan => return (completed, permission.await),
        _ = delay => {}
    }
    tokio::join!(scan, permission)
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use crate::{PlatformBackend, ffi};
    use std::ffi::c_void;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    // One screen authorization per boundary, never shared across captures.
    // The OS permission query and the secure AX walk are independent IPCs.
    // If a slow walk or scheduling delay separated them, check again.
    struct ScreenCheck(Instant);

    // Aim to finish the independent permission query in the middle of
    // its 8 ms freshness window. An estimate is never an authorization.
    fn probe_delay(delay: Duration, gap: Duration, limit: Duration) -> Duration {
        delay
            .saturating_add(gap)
            .saturating_sub(Duration::from_millis(4))
            .min(limit)
    }

    impl ScreenCheck {
        fn query() -> Option<Self> {
            unsafe { ffi::CGPreflightScreenCaptureAccess() }.then(|| Self(Instant::now()))
        }

        fn consume(self) -> bool {
            self.0.elapsed() < Duration::from_millis(8) || Self::query().is_some()
        }

        fn require(
            scan: Result<crate::ax_worker::WindowScan, PlatformError>,
            permission: Option<Self>,
        ) -> Result<(crate::ax_worker::WindowScan, Self), PlatformError> {
            // An unavailable screenshot must never be reported as evidence
            // that a button was disabled, unsafe or ambiguous.
            if matches!(scan, Err(PlatformError::SecureInputActive)) {
                return Err(PlatformError::SecureInputActive);
            }
            let granted = permission.ok_or(PlatformError::ScreenCaptureDenied)?;
            Ok((scan?, granted))
        }
    }

    #[repr(C)]
    struct ScreenWindow {
        wid: u32,
        owner: i32,
        origin: ffi::CGPoint,
        size: ffi::CGSize,
    }

    impl ScreenWindow {
        fn checked(window: &crate::WindowSummary) -> Option<Self> {
            let r = window.rect;
            if window.window_id == 0
                || window.start_time_ticks == 0
                || window.owner_pid == 0
                || r.width == 0
                || r.height == 0
            {
                return None;
            }
            Some(Self {
                wid: window.window_id.try_into().ok()?,
                owner: window.owner_pid.try_into().ok()?,
                origin: ffi::CGPoint {
                    x: r.x.into(),
                    y: r.y.into(),
                },
                size: ffi::CGSize {
                    width: r.width.into(),
                    height: r.height.into(),
                },
            })
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct GridSize {
        width: u32,
        height: u32,
    }

    enum WindowImage {
        Jpeg(Vec<u8>),
        Rgba(GridSize, Vec<u8>),
    }

    unsafe extern "C" {
        fn SlipstreamCopyDisplayJPEG(
            display_id: u32,
            origin: ffi::CGPoint,
            size: ffi::CGSize,
            windows: *const ScreenWindow,
            count: usize,
            status: *mut u8,
        ) -> *const c_void;
        fn SlipstreamCopyWindowFrame(
            id: u32,
            owner: i32,
            start: u64,
            origin: ffi::CGPoint,
            size: ffi::CGSize,
            grid: *mut GridSize,
            status: *mut u8,
        ) -> *const c_void;
        fn CFDataGetLength(data: *const c_void) -> isize;
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    }

    fn window_image(
        check: ScreenCheck,
        wid: u64,
        pid: u32,
        start: u64,
        rect: RectPx,
        button_grid: bool,
    ) -> Result<WindowImage, PlatformError> {
        if !check.consume() {
            return Err(PlatformError::ScreenCaptureDenied);
        }
        unsafe {
            let mut size = GridSize::default();
            let mut status = 0u8;
            let data = SlipstreamCopyWindowFrame(
                wid.try_into()
                    .map_err(|_| PlatformError::TargetObstructedOrChanged)?,
                pid.try_into()
                    .map_err(|_| PlatformError::TargetObstructedOrChanged)?,
                start,
                ffi::CGPoint {
                    x: rect.x.into(),
                    y: rect.y.into(),
                },
                ffi::CGSize {
                    width: rect.width.into(),
                    height: rect.height.into(),
                },
                if button_grid {
                    &mut size
                } else {
                    std::ptr::null_mut()
                },
                &mut status,
            );
            let bytes = capture_bytes(data, status)?;
            if !button_grid {
                return Ok(WindowImage::Jpeg(bytes));
            }
            if !(1..=1920).contains(&size.width)
                || !(1..=3840).contains(&size.height)
                || bytes.len() != (size.width * size.height * 4) as usize
            {
                return Err(PlatformError::WindowCaptureUnavailable);
            }
            Ok(WindowImage::Rgba(size, bytes))
        }
    }

    // Shared with window_capture.m for both window and display frames.
    // Discard even an unexpected payload alongside a refusal.
    unsafe fn capture_bytes(data: *const c_void, status: u8) -> Result<Vec<u8>, PlatformError> {
        if status != 0 {
            if !data.is_null() {
                unsafe { ffi::CFRelease(data) };
            }
            return Err(match status {
                1 => PlatformError::ScreenCaptureDenied,
                2 => PlatformError::SecureInputActive,
                _ => PlatformError::TargetObstructedOrChanged,
            });
        }
        unsafe { take_data(data) }.ok_or(PlatformError::WindowCaptureUnavailable)
    }

    // The native functions return a +1 reference or NULL. Release on every
    // success and rejection, including oversized or unreadable image data.
    unsafe fn take_data(data: *const c_void) -> Option<Vec<u8>> {
        if data.is_null() {
            return None;
        }
        unsafe {
            let length = CFDataGetLength(data);
            let ptr = CFDataGetBytePtr(data);
            let bytes = (!ptr.is_null() && (257..=32 * 1024 * 1024).contains(&length))
                .then(|| std::slice::from_raw_parts(ptr, length as usize).to_vec());
            ffi::CFRelease(data);
            bytes
        }
    }

    impl MacOsBackend {
        pub(crate) fn capture_allowed(&self) -> Result<bool, PlatformError> {
            if self.is_hermetic_test_mode() {
                return Ok(false);
            }
            let perms = self.probe_permissions();
            if perms.secure_event_input_active {
                return Err(PlatformError::SecureInputActive);
            }
            Ok(perms.accessibility_trusted && perms.screen_capture_granted)
        }

        // AX-only work needs no screen permission. Keep the Secure Input
        // and Accessibility checks immediately on both sides of each read.
        pub(super) fn check_scan_access(&self) -> Result<(), PlatformError> {
            if self.is_hermetic_test_mode() {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            if self.secure_input_active() {
                return Err(PlatformError::SecureInputActive);
            }
            if !unsafe { ffi::AXIsProcessTrusted() } {
                return Err(PlatformError::AccessibilityNotTrusted);
            }
            Ok(())
        }

        async fn check_boundary(
            &self,
            pid: u32,
            rect: RectPx,
            preflight_delay: Duration,
            refresh: Option<(&BoundProcessIdentity, u64)>,
        ) -> Result<
            (
                crate::ax_worker::WindowScan,
                ScreenCheck,
                Option<ButtonRefresh>,
            ),
            PlatformError,
        > {
            let request = if let Some((_, wid)) = refresh {
                crate::AxWorkerCommand::InspectVisualWindow {
                    target_pid: pid,
                    window_id: wid,
                    rect,
                }
            } else {
                crate::AxWorkerCommand::ScanWindow {
                    target_pid: pid,
                    windows: vec![rect],
                }
            };
            let scan = self.checked_scan_request(request);
            let permission = async { tokio::task::spawn_blocking(ScreenCheck::query).await };
            let (scan, permission) = if preflight_delay.is_zero() {
                tokio::join!(scan, permission)
            } else {
                join_delayed_preflight(
                    scan,
                    async { tokio::time::sleep(preflight_delay).await },
                    permission,
                )
                .await
            };
            self.check_scan_access()?;
            let mut fresh = None;
            let scan = scan.and_then(|(scan, controls, completed)| {
                if let Some((owner, wid)) = refresh {
                    if !scan.has_complete_refresh(controls.len()) {
                        return Err(PlatformError::TargetObstructedOrChanged);
                    }
                    fresh = Some(ButtonRefresh {
                        controls,
                        completed,
                        owner: owner.clone(),
                        window: wid,
                    });
                }
                Ok(scan)
            });
            let (scan, check) = ScreenCheck::require(
                scan,
                permission.map_err(|_| PlatformError::WindowCaptureUnavailable)?,
            )?;
            Ok((scan, check, fresh))
        }

        pub(crate) async fn capture_primary_display(
            &self,
            now_ms: u64,
            disp: &crate::DisplayBounds,
        ) -> Result<CapturedFrame, PlatformError> {
            // The desktop is an explicit mode. Never call this on failure
            // to capture a bound window. No raw image passes through a file.
            let rect = disp.rect;
            let generation = self.ax_worker_generation();
            let before = self
                .primary_capture_windows(rect)
                .ok_or(PlatformError::WindowCaptureUnavailable)?;
            if !disp.is_primary || !(1..=512).contains(&before.len()) {
                return Err(PlatformError::WindowCaptureUnavailable);
            }
            let stable = || {
                self.primary_display() == *disp
                    && self.ax_worker_generation() == generation
                    && self.primary_capture_windows(rect).as_ref() == Some(&before)
            };
            let (verified_before, pre_masks) =
                self.display_verified_windows_and_masks(&before).await?;
            let windows = verified_before
                .iter()
                .map(ScreenWindow::checked)
                .collect::<Option<Vec<_>>>()
                .ok_or(PlatformError::WindowCaptureUnavailable)?;
            if windows.is_empty() || !stable() || !self.capture_allowed()? {
                return Err(PlatformError::WindowCaptureUnavailable);
            }
            let did = disp.id;
            let raw = tokio::task::spawn_blocking(move || unsafe {
                let mut status = 0;
                let data = SlipstreamCopyDisplayJPEG(
                    did,
                    ffi::CGPoint {
                        x: rect.x.into(),
                        y: rect.y.into(),
                    },
                    ffi::CGSize {
                        width: rect.width.into(),
                        height: rect.height.into(),
                    },
                    windows.as_ptr(),
                    windows.len(),
                    &mut status,
                );
                capture_bytes(data, status)
            })
            .await
            .map_err(|_| PlatformError::WindowCaptureUnavailable)??;
            if !self.capture_allowed()? || !stable() {
                return Err(PlatformError::WindowCaptureUnavailable);
            }
            let (verified_after, post_masks) =
                self.display_verified_windows_and_masks(&before).await?;
            if verified_after != verified_before {
                return Err(PlatformError::WindowCaptureUnavailable);
            }
            let masks = Self::combine_pre_and_post_secure_field_masks(&pre_masks, &post_masks);
            let bytes = if masks.is_empty() {
                raw
            } else {
                Self::mask_secure_regions_in_jpeg(&raw, rect, &masks)
            };
            if bytes.len() <= 256 || !stable() || !self.capture_allowed()? {
                return Err(PlatformError::WindowCaptureUnavailable);
            }
            let (width, height) = Self::parse_jpeg_dimensions(&bytes)
                .ok_or(PlatformError::WindowCaptureUnavailable)?;
            Ok(CapturedFrame {
                seq: now_ms,
                timestamp_ms: now_ms,
                width,
                height,
                jpeg_or_webp: bytes,
                raw_rgba: None,
                owner_pid: None,
                captured_window_rect: None,
                self_overlay_excluded: true,
            })
        }

        pub(crate) async fn capture_window(
            &self,
            bound: &BoundProcessIdentity,
            window: crate::WindowSummary,
            verify_turn: Option<&(dyn Fn() -> bool + Sync)>,
            initial: bool,
        ) -> Result<Option<Vec<WindowFrame>>, PlatformError> {
            let single = verify_turn.is_some();
            self.check_scan_access()?;
            let pid = bound.pid;
            let start = bound.start_time_ticks;
            let generation = self.ax_worker_generation();
            use std::sync::atomic::Ordering;
            let initial_delay = if single {
                Duration::from_micros(self.visual_probe_delay_us.load(Ordering::Relaxed))
            } else {
                Duration::ZERO
            };
            let (mut before, mut check, _) = self
                .check_boundary(pid, window.rect, initial_delay, None)
                .await?;
            let wid = window.window_id;
            let rect = window.rect;
            let verify = || -> Result<(), PlatformError> {
                if verify_turn.is_some_and(|active| !active()) {
                    return Err(PlatformError::EmergencyStop);
                }
                let current = self.capture_target(bound, single)?;
                if current.window_id != wid
                    || current.rect != rect
                    || self.ax_worker_generation() != generation
                {
                    return Err(PlatformError::TargetObstructedOrChanged);
                }
                Ok(())
            };
            if single && initial && waiting_for_buttons(&before, rect) {
                // No pixels have been requested and no button has been
                // identified. Discard the old permission and scan together.
                verify()?;
                tokio::time::sleep(FIRST_TREE_DELAY).await;
                verify()?;
                self.check_scan_access()?;
                (before, check, _) = self.check_boundary(pid, rect, Duration::ZERO, None).await?;
            }
            if single && !before.masks.is_empty() {
                return Err(PlatformError::ProtectedWindow);
            }
            if single
                && (before.windows != [rect] || before.buttons.as_ref().is_none_or(Vec::is_empty))
            {
                return Ok(None);
            }
            // Two separate, sequential OS reads for a colour request. The
            // supervised scan between them is both the first post-check and
            // the second pre-check. Never expose an intermediate frame. Check
            // permission before each OS read and again before returning.
            // On large trees the permission query can finish well before the
            // scan, forcing an immediate second query. Use the first gap to
            // queue the next queries a little later, still during the walk.
            // Only carry the delay, never reuse a grant. The same freshness
            // check remains mandatory for each capture and before returning.
            // The additional AX value reads save a separate walk of
            // a large, flat button collection. For small or mixed views
            // the regular final snapshot keeps the shorter path simple.
            let large = single && before.buttons.as_ref().is_some_and(|b| b.len() >= 64);
            let eligible = large && before.flat_buttons;
            let mut delay = if large {
                probe_delay(initial_delay, check.0.elapsed(), Duration::from_millis(14))
            } else if single {
                check
                    .0
                    .elapsed()
                    .saturating_sub(Duration::from_millis(3))
                    .min(Duration::from_millis(6))
            } else {
                Duration::ZERO
            };
            let mut next_delay = Duration::ZERO;
            let count = if single { 2 } else { 1 };
            let mut frames = Vec::with_capacity(count);
            for index in 0..count {
                verify()?;
                let started = std::time::Instant::now();
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                let raw = tokio::task::spawn_blocking(move || {
                    window_image(check, wid, pid, start, rect, single)
                })
                .await;
                let access = self.check_scan_access();
                if matches!(raw, Ok(Err(PlatformError::SecureInputActive))) {
                    return Err(PlatformError::SecureInputActive);
                }
                access?;
                let raw = raw.map_err(|_| PlatformError::WindowCaptureUnavailable)??;
                verify()?;
                let review = (eligible && index + 1 == count).then_some((bound, wid));
                let scan_start = Instant::now();
                let (after, post, post_controls) =
                    self.check_boundary(pid, window.rect, delay, review).await?;
                if index == 0 && large {
                    let elapsed = scan_start.elapsed();
                    next_delay = probe_delay(delay, post.0.elapsed(), Duration::from_millis(18));
                    // On simple trees the final scan also reads the AX value of
                    // every confirmed button. Allow part of the measured walk
                    // for that work. The actual freshness check never changes.
                    delay = if eligible {
                        (next_delay + elapsed / 2).min(Duration::from_millis(29))
                    } else {
                        next_delay
                    };
                }
                check = post;
                if before.windows != [rect] || after.windows != [rect] {
                    return Ok(None);
                }
                let masks =
                    Self::combine_pre_and_post_secure_field_masks(&before.masks, &after.masks);
                if single && (before != after || !masks.is_empty()) {
                    return Ok(None);
                }
                let buttons = if single { after.buttons.clone() } else { None };
                before = after;
                let (width, height, jpeg_or_webp, raw_rgba) = match raw {
                    // This branch is local to the two-read button resolver. No
                    // raw pixels are returned to the model or the display path.
                    WindowImage::Rgba(size, data) if single && masks.is_empty() => {
                        (size.width, size.height, Vec::new(), Some(data))
                    }
                    WindowImage::Jpeg(raw) if !single => {
                        let bytes = if masks.is_empty() {
                            raw
                        } else {
                            Self::mask_secure_regions_in_jpeg(&raw, rect, &masks)
                        };
                        let (width, height) = Self::parse_jpeg_dimensions(&bytes)
                            .ok_or(PlatformError::WindowCaptureUnavailable)?;
                        if width == 0 || height == 0 || bytes.len() <= 256 {
                            return Err(PlatformError::WindowCaptureUnavailable);
                        }
                        (width, height, bytes, None)
                    }
                    _ => return Err(PlatformError::WindowCaptureUnavailable),
                };
                verify()?;
                self.check_scan_access()?;
                frames.push(WindowFrame {
                    post_controls,
                    started,
                    window_id: wid,
                    buttons,
                    frame: CapturedFrame {
                        seq: now_ms,
                        timestamp_ms: now_ms,
                        width,
                        height,
                        jpeg_or_webp,
                        raw_rgba,
                        owner_pid: Some(pid),
                        captured_window_rect: Some(rect),
                        self_overlay_excluded: true,
                    },
                });
            }
            self.check_scan_access()?;
            if !check.consume() {
                return Err(PlatformError::ScreenCaptureDenied);
            }
            verify()?;
            if single {
                self.visual_probe_delay_us
                    .store(next_delay.as_micros() as u64, Ordering::Relaxed);
            }
            Ok(Some(frames))
        }
    }

    #[test]
    fn explicit_window_denial_stays_distinct_from_a_missing_frame() {
        let missing = std::ptr::null();
        assert!(matches!(
            unsafe { capture_bytes(missing, 1) },
            Err(PlatformError::ScreenCaptureDenied)
        ));
        assert!(matches!(
            unsafe { capture_bytes(missing, 0) },
            Err(PlatformError::WindowCaptureUnavailable)
        ));
    }

    #[test]
    fn secure_capture_stops_even_after_input_clears() {
        let missing = std::ptr::null();
        let observed = unsafe { capture_bytes(missing, 2) };
        assert_eq!(observed, Err(PlatformError::SecureInputActive));
        assert_eq!(
            optional_image(observed),
            Err(PlatformError::SecureInputActive)
        );
        assert_eq!(
            optional_image(unsafe { capture_bytes(missing, 255) }),
            Err(PlatformError::TargetObstructedOrChanged)
        );
        for reason in [0, 1] {
            assert_eq!(
                optional_image(unsafe { capture_bytes(missing, reason) }),
                Ok(None)
            );
        }
        assert!(matches!(
            ScreenCheck::require(Err(PlatformError::SecureInputActive), None),
            Err(PlatformError::SecureInputActive)
        ));
    }

    #[test]
    fn permission_delay_is_only_a_bounded_scheduling_estimate() {
        let ms = Duration::from_millis;
        assert_eq!(probe_delay(ms(1), ms(1), ms(14)), Duration::ZERO);
        assert_eq!(probe_delay(ms(8), ms(2), ms(14)), ms(6));
        assert_eq!(probe_delay(ms(8), ms(6), ms(14)), ms(10));
        assert_eq!(probe_delay(ms(8), ms(80), ms(14)), ms(14));
    }

    #[test]
    fn a_failed_preflight_or_worker_is_never_an_empty_button_scan() {
        let scan = crate::ax_worker::WindowScan {
            windows: vec![RectPx {
                x: 0,
                y: 0,
                width: 200,
                height: 140,
            }],
            masks: vec![],
            buttons: Some(vec![]),
            flat_buttons: false,
        };
        assert!(matches!(
            ScreenCheck::require(Ok(scan), None),
            Err(PlatformError::ScreenCaptureDenied)
        ));
        assert!(matches!(
            ScreenCheck::require(
                Err(PlatformError::AccessibilityTimeout),
                Some(ScreenCheck(Instant::now()))
            ),
            Err(PlatformError::AccessibilityTimeout)
        ));
        assert!(matches!(
            ScreenCheck::require(Err(PlatformError::WindowScanLimit), None),
            Err(PlatformError::ScreenCaptureDenied)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax_worker::WindowScan;

    #[test]
    fn delayed_preflight_starts_when_scan_finishes_and_waits_for_the_grant() {
        use std::cell::Cell;
        use std::task::{Context, Poll, Waker};
        use tokio::sync::oneshot;

        let mut cx = Context::from_waker(Waker::noop());
        let (finish, scan) = oneshot::channel();
        let (reply, permission) = oneshot::channel();
        let calls = Cell::new(0);
        let mut pair = std::pin::pin!(join_delayed_preflight(
            async { scan.await.unwrap() },
            std::future::pending(),
            async {
                calls.set(calls.get() + 1);
                permission.await.unwrap()
            },
        ));
        assert!(pair.as_mut().poll(&mut cx).is_pending());
        assert_eq!(calls.get(), 0);
        finish.send(17).unwrap();
        assert!(pair.as_mut().poll(&mut cx).is_pending());
        assert_eq!(calls.get(), 1);
        reply.send(None::<()>).unwrap();
        assert_eq!(pair.as_mut().poll(&mut cx), Poll::Ready((17, None)));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn delayed_preflight_timer_overlaps_one_pending_scan_and_preserves_its_error() {
        use std::cell::Cell;
        use std::task::{Context, Poll, Waker};
        use tokio::sync::oneshot;

        let mut cx = Context::from_waker(Waker::noop());
        let (finish, scan) = oneshot::channel();
        let (fire, delay) = oneshot::channel();
        let scans = Cell::new(0);
        let queries = Cell::new(0);
        let mut pair = std::pin::pin!(join_delayed_preflight(
            async {
                scans.set(scans.get() + 1);
                scan.await.unwrap()
            },
            async { delay.await.unwrap() },
            async {
                queries.set(queries.get() + 1);
                Some(())
            },
        ));
        assert!(pair.as_mut().poll(&mut cx).is_pending());
        assert_eq!((scans.get(), queries.get()), (1, 0));
        fire.send(()).unwrap();
        assert!(pair.as_mut().poll(&mut cx).is_pending());
        assert_eq!((scans.get(), queries.get()), (1, 1));
        finish
            .send(Err::<(), _>(PlatformError::SecureInputActive))
            .unwrap();
        assert_eq!(
            pair.as_mut().poll(&mut cx),
            Poll::Ready((Err(PlatformError::SecureInputActive), Some(())))
        );
        assert_eq!((scans.get(), queries.get()), (1, 1));
    }

    #[test]
    fn delayed_preflight_cancellation_before_either_signal_starts_no_query() {
        use std::cell::Cell;
        use std::task::{Context, Waker};
        use tokio::sync::oneshot;

        let (finish, scan) = oneshot::channel::<()>();
        let (fire, delay) = oneshot::channel::<()>();
        let calls = Cell::new(0);
        {
            let mut pair = std::pin::pin!(join_delayed_preflight(
                async { scan.await.unwrap() },
                async { delay.await.unwrap() },
                async { calls.set(calls.get() + 1) },
            ));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(pair.as_mut().poll(&mut cx).is_pending());
        }
        assert!(finish.send(()).is_err());
        assert!(fire.send(()).is_err());
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn delayed_preflight_prefers_a_ready_scan_and_drops_both_waiters_on_cancellation() {
        use std::cell::Cell;
        use std::task::{Context, Poll, Waker};
        use tokio::sync::oneshot;

        let mut cx = Context::from_waker(Waker::noop());
        let timer_polled = Cell::new(false);
        let mut immediate = std::pin::pin!(join_delayed_preflight(
            std::future::ready(19),
            async { timer_polled.set(true) },
            std::future::ready(false),
        ));
        assert_eq!(immediate.as_mut().poll(&mut cx), Poll::Ready((19, false)));
        assert!(!timer_polled.get());

        let (finish, scan) = oneshot::channel::<()>();
        let (reply, grant) = oneshot::channel::<()>();
        let requested = Cell::new(false);
        {
            let mut waiting = std::pin::pin!(join_delayed_preflight(
                scan,
                std::future::ready(()),
                async {
                    requested.set(true);
                    grant.await
                },
            ));
            assert!(waiting.as_mut().poll(&mut cx).is_pending());
            assert!(requested.get());
        }
        assert!(finish.send(()).is_err());
        assert!(reply.send(()).is_err());
    }

    #[test]
    fn ordinary_capture_cannot_substitute_ax_after_secure_input() {
        use PlatformError::*;
        assert_eq!(optional_image(Ok(42)), Ok(Some(42)));
        for error in [
            ScreenCaptureDenied,
            WindowCaptureUnavailable,
            AccessibilityTimeout,
        ] {
            assert_eq!(optional_image::<()>(Err(error)), Ok(None));
        }
        for error in [SecureInputActive, EmergencyStop, TargetObstructedOrChanged] {
            assert_eq!(optional_image::<()>(Err(error.clone())), Err(error));
        }
    }

    #[test]
    fn only_a_timely_and_identical_post_image_read_can_replace_a_snapshot() {
        use std::time::{Duration, Instant, SystemTime};
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(500);
        let owner = BoundProcessIdentity {
            pid: 72,
            start_time_ticks: 44,
            app_name: "Test".into(),
            bundle_or_exe: "Test".into(),
        };
        let rect = RectPx {
            x: 10,
            y: 12,
            width: 100,
            height: 100,
        };
        let pin = slipstream_core::ClickConstraint {
            worker_generation: 5,
            window_id: 21,
            window_rect: rect,
            point: (60, 62),
            square: None,
            display: crate::DisplayBounds {
                id: 1,
                rect,
                scale_factor_milli: 1000,
                is_primary: true,
            },
            expires: Instant::now() + Duration::from_secs(10),
        };
        let list = vec![crate::AxElement {
            id: "e1".into(),
            native_hash: "ax-1-10-12".into(),
            role: "button".into(),
            label: "Tile".into(),
            norm_center: (600, 620),
            rect_px: rect,
            is_password: false,
            is_enabled: true,
            window_id: 21,
        }];
        let read = || ButtonRefresh {
            controls: list.clone(),
            completed: Some(time),
            owner: owner.clone(),
            window: 21,
        };
        assert_eq!(
            read()
                .checked(&owner, &list, &pin, time + Duration::from_millis(11))
                .unwrap(),
            Some(list.clone())
        );
        let late = time + ButtonRefresh::MAX_HANDOFF;
        for at in [late, time - Duration::from_millis(1)] {
            assert!(read().checked(&owner, &list, &pin, at).unwrap().is_none());
        }
        let missing = ButtonRefresh {
            completed: None,
            ..read()
        };
        assert!(
            missing
                .checked(&owner, &list, &pin, time)
                .unwrap()
                .is_none()
        );
        for mismatch in [
            BoundProcessIdentity {
                pid: 73,
                ..owner.clone()
            },
            BoundProcessIdentity {
                start_time_ticks: 45,
                ..owner.clone()
            },
        ] {
            assert!(read().checked(&mismatch, &list, &pin, late).is_err());
        }
        let mut changed = read();
        changed.window = 22;
        assert!(changed.checked(&owner, &list, &pin, late).is_err());
        for change in 0..8 {
            let mut new = read();
            match change {
                0 => new.controls[0].window_id = 0,
                1 => new.controls[0].is_enabled = false,
                2 => new.controls[0].is_password = true,
                3 => new.controls[0].label = "Delete".into(),
                4 => new.controls[0].role = "text".into(),
                5 => new.controls[0].native_hash.push('x'),
                6 => new.controls[0].rect_px.x += 1,
                _ => new.controls.clear(),
            }
            assert!(!new.agrees_with(&list));
            assert!(new.checked(&owner, &list, &pin, late).is_err());
        }
        let expired = slipstream_core::ClickConstraint {
            expires: Instant::now(),
            ..pin
        };
        assert!(read().checked(&owner, &list, &expired, time).is_err());
    }

    #[test]
    fn only_a_complete_empty_single_window_can_wait_for_buttons() {
        let rect = RectPx {
            x: 10,
            y: 10,
            width: 500,
            height: 300,
        };
        let mut scan = WindowScan {
            windows: vec![rect],
            masks: vec![],
            buttons: Some(vec![]),
            flat_buttons: false,
        };
        assert!(waiting_for_buttons(&scan, rect));
        assert!(!waiting_for_buttons(&scan, RectPx { x: 15, ..rect }));
        scan.masks.push(rect);
        assert!(!waiting_for_buttons(&scan, rect));
        scan.masks.clear();
        scan.windows.push(rect);
        assert!(!waiting_for_buttons(&scan, rect));
        scan.windows.pop();
        scan.buttons = None;
        assert!(!waiting_for_buttons(&scan, rect));
        for enabled in [true, false] {
            scan.buttons = Some(vec![(rect, enabled)]);
            assert!(!waiting_for_buttons(&scan, rect));
        }
    }
}
