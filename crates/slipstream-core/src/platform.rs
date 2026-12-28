use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use slipstream_compat::{CursorSpeed, DslCommand, ReleasedReport, TakeoverSensitivity};
use std::sync::Arc;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PlatformError {
    #[error(
        "Grant Accessibility access to Slipstream in System Settings > Privacy & Security > Accessibility"
    )]
    AccessibilityNotTrusted,
    #[error("Permission missing: {0}")]
    PermissionDenied(String),
    #[error("Target process exited or PID reused (fail-closed): {0}")]
    ProcessIdentityMismatch(String),
    #[error("Guide mode refuses mutating input commands")]
    GuideModeRefused,
    #[error("Paused · The target changed or is obstructed")]
    TargetObstructedOrChanged,
    #[error("A click was sent before the action stopped. Check the result before continuing.")]
    PartialClick,
    #[error(
        "I couldn't verify an editable field. Select a text field in the target app and try again."
    )]
    TextFocusUnavailable,
    #[error(
        "I couldn't confirm the edit. Check the field for missing or repeated text before continuing."
    )]
    TextDeliveryUnconfirmed,
    #[error("Paused · The pointer moved off target")]
    PointerAlignmentFailed,
    #[error("Accessibility provider timed out")]
    AccessibilityTimeout,
    #[error("Secure Input is active. Slipstream paused to protect your input.")]
    SecureInputActive,
    #[error("Screen Recording permission is required to see this window.")]
    ScreenCaptureDenied,
    #[error("Slipstream could not capture the window. No click was sent.")]
    WindowCaptureUnavailable,
    #[error("The window exceeds the control scan limit. No click was sent.")]
    WindowScanLimit,
    #[error("This window contains a protected field. Use the control's name instead.")]
    ProtectedWindow,
    #[error("Preempted by physical user input")]
    PhysicalPreemption,
    #[error("Emergency stop (Esc×2)")]
    EmergencyStop,
    #[error("Backend error: {0}")]
    Backend(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OperatingMode {
    #[default]
    DryRun,
    Guide,
    Background,
    Drive,
}

/// Canonicalizes a planner or directive `open_app` / `focus` target argument across single-turn
/// agent parsing, mission directive parsing, reserved-target validation, and OS backend
/// activation (`P1 · Application activation`), stripping surrounding Unicode whitespace and
/// matched symmetric outer ASCII quotes without silently erasing unmatched quotes, internal path
/// separators, or characters.
pub fn normalize_app_target_argument(raw: &str) -> String {
    let mut cur = raw.trim();
    loop {
        let bytes = cur.as_bytes();
        if bytes.len() >= 2
            && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
        {
            cur = cur[1..cur.len() - 1].trim();
            continue;
        }
        if let Some(inner) = cur
            .strip_prefix("\\\"")
            .and_then(|s| s.strip_suffix("\\\""))
        {
            cur = inner.trim();
            continue;
        }
        break;
    }
    cur.to_string()
}

fn has_trailing_app_bundle_suffix(s: &str) -> bool {
    let bytes = s.trim().as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".app")
}

fn strip_trailing_app_bundle_suffix(s: &str) -> &str {
    let mut cur = s.trim();
    loop {
        let bytes = cur.as_bytes();
        // ASCII `".app"` (`0x2E 0x61 0x70 0x70`) never matches UTF-8 multi-byte continuation bytes
        // (`0x80..=0xBF`), so `cur.len() - 4` is guaranteed to be a valid UTF-8 char boundary!
        if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".app") {
            cur = cur[..cur.len() - 4].trim();
        } else {
            break;
        }
    }
    cur
}

fn looks_like_reverse_dns_bundle_id(s: &str) -> bool {
    let t = s.trim();
    if t.contains(char::is_whitespace) {
        return false;
    }
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() >= 3
        && parts.iter().all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        })
        && parts[0].chars().all(|c| c.is_ascii_alphabetic())
}

fn matches_reserved_target_core(s: &str) -> bool {
    let trimmed = s.trim();
    let base = strip_trailing_app_bundle_suffix(trimmed);
    base.is_empty()
        || trimmed.eq_ignore_ascii_case(".app")
        || base.eq_ignore_ascii_case("Whole screen")
        || base.eq_ignore_ascii_case("Entire screen")
        || base.eq_ignore_ascii_case("Full screen")
        || base.eq_ignore_ascii_case("Current window")
        || base.eq_ignore_ascii_case("Active window")
        || base.eq_ignore_ascii_case("Slipstream")
        || base.eq_ignore_ascii_case("slipstream-desktop")
        || trimmed.eq_ignore_ascii_case("dev.slipstream.app")
        || base.eq_ignore_ascii_case("dev.slipstream")
        || base.eq_ignore_ascii_case("dev.slipstream.desktop")
        || (looks_like_reverse_dns_bundle_id(trimmed)
            && trimmed.split('.').any(|seg| {
                seg.eq_ignore_ascii_case("slipstream")
                    || seg.eq_ignore_ascii_case("slipstream-desktop")
            }))
        || (looks_like_reverse_dns_bundle_id(base)
            && base.split('.').any(|seg| {
                seg.eq_ignore_ascii_case("slipstream")
                    || seg.eq_ignore_ascii_case("slipstream-desktop")
            }))
}

/// Returns `true` for scope labels and Slipstream's own control window (`""`, `"Whole screen"`,
/// `"Entire screen"`, `"Full screen"`, `"Current window"`, `"Active window"`, `"Slipstream"`,
/// `"Slipstream.app"`, `"dev.slipstream.app"`, `"dev.slipstream.desktop"`, or obfuscated
/// separator/quote variants like `"Slip/stream"`) that must NEVER be treated as an activatable
/// user target application (`P1 · Application activation`).
pub fn is_reserved_non_activatable_app_target(name: &str) -> bool {
    let t = normalize_app_target_argument(name);
    let unquoted = t.trim_matches(['"', '\'']).trim();
    if matches_reserved_target_core(&t) || matches_reserved_target_core(unquoted) {
        return true;
    }
    if let Some(last_component) = unquoted.rsplit(['/', '\\']).next()
        && matches_reserved_target_core(last_component)
    {
        return true;
    }
    let collapsed: String = unquoted
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '"' | '\'') && !c.is_control())
        .collect();
    matches_reserved_target_core(&collapsed)
}

/// Validates and canonicalizes an `open_app` / `focus` application target before ANY launch or
/// activation (`P1 · Application activation`), rejecting empty strings, unmatched quotes, path
/// separators (`/` or `\`), `.app` bundle filenames, reverse-DNS bundle identifiers, control
/// characters, and reserved scope/self targets while preserving valid multilingual display names.
pub fn validate_and_canonicalize_app_target(raw: &str) -> Result<String, String> {
    let norm = normalize_app_target_argument(raw);
    if norm.is_empty() {
        return Err("open_app/focus requires a non-empty target application.".into());
    }
    if norm.starts_with('\'') || norm.ends_with('\'') {
        return Err(format!(
            "Malformed application target \"{norm}\"; unmatched enclosing quotes are not permitted."
        ));
    }
    if norm
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '"' | '\0') || c.is_control())
    {
        return Err(format!(
            "Malformed application target \"{norm}\"; path separators, quotes, and control characters are not permitted."
        ));
    }
    if is_reserved_non_activatable_app_target(&norm) {
        return Err(format!(
            "Cannot activate reserved scope or control window \"{norm}\"."
        ));
    }
    if has_trailing_app_bundle_suffix(&norm) {
        return Err(format!(
            "Malformed application target \"{norm}\"; specify the plain application display name without a .app suffix."
        ));
    }
    if looks_like_reverse_dns_bundle_id(&norm) {
        return Err(format!(
            "Malformed application target \"{norm}\"; bundle identifiers are not permitted—specify the application display name."
        ));
    }
    Ok(norm)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundProcessIdentity {
    pub pid: u32,
    pub start_time_ticks: u64,
    pub app_name: String,
    pub bundle_or_exe: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RectPx {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl RectPx {
    pub fn center(&self) -> (i32, i32) {
        (
            self.x + (self.width as i32) / 2,
            self.y + (self.height as i32) / 2,
        )
    }

    pub fn intersects_padded(&self, px: i32, py: i32, pad: i32) -> bool {
        px >= (self.x - pad)
            && px <= (self.x + self.width as i32 + pad)
            && py >= (self.y - pad)
            && py <= (self.y + self.height as i32 + pad)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayBounds {
    pub id: u32,
    pub rect: RectPx,
    pub scale_factor_milli: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSummary {
    pub window_id: u64,
    pub owner_pid: u32,
    pub start_time_ticks: u64,
    pub app_name: String,
    pub title: String,
    pub rect: RectPx,
    pub is_focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxElement {
    pub id: String, // e.g., "e1", "e2"
    pub native_hash: String,
    pub role: String,
    pub label: String,
    pub norm_center: (i32, i32),
    pub rect_px: RectPx,
    pub is_password: bool,
    pub is_enabled: bool,
    pub window_id: u64,
}

impl AxElement {
    /// Includes search and URL fields, which messaging checks handle separately.
    pub fn is_text_control(&self) -> bool {
        let role = self.role.trim().to_ascii_lowercase();
        matches!(
            role.strip_prefix("ax").unwrap_or(&role),
            "textfield" | "textarea" | "searchfield" | "combobox" | "edit" | "input" | "textbox"
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedFrame {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    pub jpeg_or_webp: Vec<u8>,
    pub raw_rgba: Option<Vec<u8>>,
    pub owner_pid: Option<u32>,
    #[serde(default)]
    pub captured_window_rect: Option<RectPx>,
    pub self_overlay_excluded: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistedOsHold {
    ModifierKey {
        keycode: u16,
        #[serde(default)]
        hold_epoch: u64,
        bound: Option<BoundProcessIdentity>,
    },
    LeftMouseDrag {
        origin_x: f64,
        origin_y: f64,
        cancel_epoch: u64,
        bound: Option<BoundProcessIdentity>,
    },
}

static GLOBAL_FALLBACK_HOLD_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

pub type PersistedMouseDragTuple = (f64, f64, u64, Option<BoundProcessIdentity>);

pub trait PersistentHoldStore: Send + Sync {
    fn upsert_modifier_hold(
        &self,
        keycode: u16,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<(), String>;
    fn upsert_modifier_hold_with_epoch(
        &self,
        keycode: u16,
        _hold_epoch: u64,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<(), String> {
        self.upsert_modifier_hold(keycode, bound)
    }
    /// Returns the highest currently allocated store-scoped `hold_epoch` (`0` if empty) so an
    /// untracked explicit `release <key>` only cleans up records `<= watermark` and NEVER deletes
    /// a hold acquired concurrently after the snapshot (`P0-A`)!
    fn current_hold_epoch_watermark(&self) -> u64 {
        GLOBAL_FALLBACK_HOLD_EPOCH
            .load(std::sync::atomic::Ordering::SeqCst)
            .saturating_sub(1)
    }
    /// Atomically allocates a store-scoped globally monotonic `hold_epoch` AND records `keycode`
    /// inside a single durable transaction so independent backends/processes sharing the store
    /// can NEVER allocate colliding `hold_epoch` values (`P0-A`)!
    fn allocate_and_upsert_modifier_hold(
        &self,
        keycode: u16,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<u64, String> {
        let ep = GLOBAL_FALLBACK_HOLD_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.upsert_modifier_hold_with_epoch(keycode, ep, bound)?;
        Ok(ep)
    }
    fn remove_modifier_hold(
        &self,
        keycode: Option<u16>,
    ) -> Vec<(u16, Option<BoundProcessIdentity>)>;
    fn remove_modifier_hold_matching_epoch(
        &self,
        keycode: Option<u16>,
        _max_hold_epoch: Option<u64>,
    ) -> Vec<(u16, Option<BoundProcessIdentity>)> {
        self.remove_modifier_hold(keycode)
    }
    fn try_remove_modifier_hold_matching_epoch(
        &self,
        keycode: Option<u16>,
        max_hold_epoch: Option<u64>,
    ) -> Result<Vec<(u16, Option<BoundProcessIdentity>)>, String> {
        Ok(self.remove_modifier_hold_matching_epoch(keycode, max_hold_epoch))
    }
    fn set_mouse_drag_hold(
        &self,
        origin_x: f64,
        origin_y: f64,
        cancel_epoch: u64,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<(), String>;
    /// Atomically allocates a store-scoped globally monotonic `hold_epoch` AND records the mouse
    /// drag hold inside a single durable transaction so two fresh backends sharing the store can
    /// NEVER collide on backend-local epoch `0` (`P0-A`)!
    fn allocate_and_set_mouse_drag_hold(
        &self,
        origin_x: f64,
        origin_y: f64,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<u64, String> {
        let ep = GLOBAL_FALLBACK_HOLD_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.set_mouse_drag_hold(origin_x, origin_y, ep, bound)?;
        Ok(ep)
    }
    fn take_mouse_drag_hold_matching_epoch(
        &self,
        expected_cancel_epoch: Option<u64>,
    ) -> Option<PersistedMouseDragTuple>;
    fn try_take_mouse_drag_hold_matching_epoch(
        &self,
        expected_cancel_epoch: Option<u64>,
    ) -> Result<Option<PersistedMouseDragTuple>, String> {
        Ok(self.take_mouse_drag_hold_matching_epoch(expected_cancel_epoch))
    }
    /// Transactionally restores a retained mouse drag hold after a failed OS release event
    /// allocation ONLY if no newer drag hold (`existing_epoch > cancel_epoch`) has superseded it (`P0-A`)!
    fn restore_mouse_drag_hold_if_not_superseded(
        &self,
        origin_x: f64,
        origin_y: f64,
        cancel_epoch: u64,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<bool, String> {
        self.set_mouse_drag_hold(origin_x, origin_y, cancel_epoch, bound)?;
        Ok(true)
    }
    fn list_holds(&self) -> Result<Vec<PersistedOsHold>, String>;
    fn take_all_holds(&self) -> Result<Vec<PersistedOsHold>, String>;
    fn record_skipped_releases(&self, count: usize) -> Result<(), String>;
    fn drain_skipped_releases(&self) -> Result<usize, String>;
    fn record_alloc_failures(&self, _count: usize) -> Result<(), String> {
        Ok(())
    }
    fn drain_alloc_failures(&self) -> Result<usize, String> {
        Ok(0)
    }
    fn peek_release_warnings(&self) -> Result<(usize, usize), String> {
        Ok((0, 0))
    }
    /// Durably records that physical OS `mouse-up` delivery for `cancel_epoch` already completed so
    /// even if subsequent SQLite row deletion fails, a fresh or pre-attached backend instance will
    /// ONLY retry durable row deletion without replaying `drag-back` / `mouse-up` (`P1`).
    fn mark_mouse_drag_physically_completed(&self, _cancel_epoch: u64) -> Result<(), String> {
        Ok(())
    }
    /// Publishes physical drag completion immediately via lock-free memory + filesystem `.done`
    /// marker WITHOUT acquiring a SQLite write lock, safe to call while an exclusive actuation
    /// transaction is still open (`P1 · Completed-drag recovery`).
    fn mark_mouse_drag_completed_marker_fast(&self, cancel_epoch: u64) -> Result<(), String> {
        self.mark_mouse_drag_physically_completed(cancel_epoch)
    }
    fn is_mouse_drag_physically_completed(&self, _cancel_epoch: u64) -> bool {
        false
    }
    /// Lock-free in-memory completion check (`AtomicU64`, zero file/SQLite I/O) safe for `< 1 ms`
    /// hardware monitor and local Phase-1 takeover release paths (`P0-I`).
    fn is_mouse_drag_completed_in_memory_fast(&self, _cancel_epoch: u64) -> bool {
        false
    }
    /// Verifies physical drag completion across all durable and cross-process sources, returning
    /// `Err` if any completion marker or table is corrupt, truncated, or unreadable so recovery
    /// NEVER replays physical OS events when completion evidence is uncertain (`P1`).
    fn check_mouse_drag_physically_completed(&self, cancel_epoch: u64) -> Result<bool, String> {
        Ok(self.is_mouse_drag_physically_completed(cancel_epoch))
    }
    /// Acquires a cross-process durable single-turn actuation lease (`turn_live_<uuid>`) backed by
    /// `missions.sqlite` + `.hwlock` when attached to a shared mission database (`P1`).
    fn acquire_single_turn_actuation_lease(
        &self,
    ) -> Result<Option<Arc<dyn ActuationFence>>, String> {
        Ok(None)
    }
    /// Serializes emergency/explicit OS hold release across processes under `.hwlock` (`P0-I`),
    /// exposing per-drag and per-keycode completion/uncertainty inspection plus write-ahead
    /// `begin_physical_delivery` and post-delivery `commit_physical_delivery` INSIDE the lock so
    /// hold claiming, pre-intent flush, `CGEventPost`, and completion flush execute as one
    /// serialized operation.
    fn with_cross_process_release_session(
        &self,
        f: &mut dyn FnMut(&mut dyn HardwareReleaseSession) -> Result<(), String>,
    ) -> Result<Option<String>, String> {
        let mut noop = NoopHardwareReleaseSession;
        f(&mut noop)?;
        Ok(None)
    }
    /// Serializes physical `key-down` / `mouse-down` hold acquisition against cross-process
    /// emergency recovery under `.hwlock` (`P0-I`), verifying that no peer recovery pass has
    /// already started or completed `drag_ep` / `key_hold` before `post_down` delivers the down event.
    fn with_cross_process_hold_down_gate(
        &self,
        drag_ep: Option<u64>,
        key_hold: Option<(u16, u64)>,
        post_down: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<(), PlatformError> {
        let _ = (drag_ep, key_hold);
        post_down()
    }
    /// Serializes emergency/explicit OS hold release across processes under `.hwlock`, writing
    /// pre-intent epochs BEFORE `f(completed_drag_ep, prior_in_flight_drag_ep, completed_key_ep, prior_in_flight_key_ep)`
    /// posts OS events and persisting `(released_drag_ep, released_key_ep)` BEFORE unlocking (`P0-I`).
    fn with_cross_process_release_exclusion(
        &self,
        _planned_drag_ep: Option<u64>,
        _planned_key_ep: Option<u64>,
        f: HardwarePreIntentCallback<'_>,
    ) -> Result<Option<String>, String> {
        let _ = f(0, 0, 0, 0);
        Ok(None)
    }
    /// Serializes final drag drop (`up_end`) + monotonic `.done` completion publication under
    /// `.hwlock`, flushing pre-intent BEFORE `f()` posts OS events and recording durable completion
    /// in `.hwlock` BEFORE unlocking even if `.done` staging fails (`P1 · Completed-drag recovery`).
    fn with_cross_process_final_drag_drop(
        &self,
        drag_epoch: u64,
        f: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<Option<String>, PlatformError> {
        f()?;
        Ok(self.mark_mouse_drag_completed_marker_fast(drag_epoch).err())
    }
}

pub trait HardwareReleaseSession {
    fn completed_drag_ep(&self) -> u64;
    fn is_drag_uncertain(&self, ep: u64) -> bool;
    fn completed_key_ep(&self, keycode: u16) -> u64;
    fn is_key_uncertain(&self, keycode: u16, ep: u64) -> bool;
    fn begin_physical_delivery(
        &mut self,
        drag_ep: Option<u64>,
        key_eps: &[(u16, u64)],
    ) -> Result<(), String>;
    fn commit_physical_delivery(
        &mut self,
        drag_ep: Option<u64>,
        key_eps: &[(u16, u64)],
    ) -> Result<(), String>;
}

pub struct NoopHardwareReleaseSession;

impl HardwareReleaseSession for NoopHardwareReleaseSession {
    fn completed_drag_ep(&self) -> u64 {
        0
    }
    fn is_drag_uncertain(&self, _ep: u64) -> bool {
        false
    }
    fn completed_key_ep(&self, _keycode: u16) -> u64 {
        0
    }
    fn is_key_uncertain(&self, _keycode: u16, _ep: u64) -> bool {
        false
    }
    fn begin_physical_delivery(
        &mut self,
        _drag_ep: Option<u64>,
        _key_eps: &[(u16, u64)],
    ) -> Result<(), String> {
        Ok(())
    }
    fn commit_physical_delivery(
        &mut self,
        _drag_ep: Option<u64>,
        _key_eps: &[(u16, u64)],
    ) -> Result<(), String> {
        Ok(())
    }
}

pub type HardwarePreIntentCallback<'a> =
    &'a mut dyn FnMut(u64, u64, u64, u64) -> (Option<u64>, Option<u64>, bool);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareDeliveryAuth {
    /// Verified active owner; physical release closure executed and hardware watermark persisted.
    DeliveredAsOwner,
    /// Physical release closure executed (with pre-intent watermark already persisted on disk so
    /// cross-process replay is blocked), but post-delivery hardware watermark flush failed;
    /// caller MUST latch the warning (`P0-I`).
    DeliveredWithPublicationWarning(String),
    /// Positively confirmed superseded, revoked, or already completed.
    ConfirmedSuperseded,
    /// Non-blocking lock contention or pre-delivery storage write error; zero OS events were
    /// posted and caller MUST retain local holds for retry (`P0-I`).
    VerificationUnavailable(String),
}

impl HardwareDeliveryAuth {
    /// This contention can be resolved by the other local release pass.
    /// Cross-process lock failures and storage errors must stay latched.
    pub const LOCAL_RELEASE_BUSY: &'static str =
        "in-process hw_delivery_mutex busy during hardware takeover";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PhysicalInterruptEvent {
    None,
    MouseTakeover,
    KeyboardTakeover,
    DoubleEscapeKill,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionReceipt {
    pub applied: bool,
    pub dry_run: bool,
    pub physical_cursor_moved: bool,
    pub wing_dodged: bool,
    pub detail: String,
}

// The OS sees the rounded normalized point, which can differ from the centre
// by multiple pixels at 4K. Verify the point the backend will actually send.
pub fn verified_click_point(
    control: &AxElement,
    elements: &[AxElement],
    display: &DisplayBounds,
) -> Option<(i32, i32)> {
    verified_point_on_control(control, elements, display, control.norm_center)
}

/// Resolve a normalized point to the backend's actual integer delivery
/// point. The caller must additionally check control identity and policy.
pub fn verified_point_on_control(
    control: &AxElement,
    elements: &[AxElement],
    display: &DisplayBounds,
    (nx, ny): (i32, i32),
) -> Option<(i32, i32)> {
    if !(1..1000).contains(&nx) || !(1..1000).contains(&ny) {
        return None;
    }
    let x = (i64::from(nx) * i64::from(display.rect.width) / 1000) as i32;
    let y = (i64::from(ny) * i64::from(display.rect.height) / 1000) as i32;
    if !control.rect_px.intersects_padded(x, y, -2)
        || elements.iter().any(|other| {
            !std::ptr::eq(control, other)
                && other.rect_px.intersects_padded(x, y, 2)
                && crate::is_actionable_ax_role(&other.role)
        })
    {
        return None;
    }
    Some((x, y))
}

/// A unique solid patch observed in two sequential local window images.
/// The colour key identifies the same hue test within this process. Neither
/// the pixel data nor this temporary evidence is serialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedSquare {
    pub bounds: RectPx,
    pub color_key: u8,
}

impl VerifiedSquare {
    pub(crate) fn moved_from(self, old: Self) -> bool {
        let a = self.bounds;
        let b = old.bounds;
        let end = |start, length| i64::from(start) + i64::from(length);
        self.color_key == old.color_key
            && a.width.min(a.height).min(b.width).min(b.height) >= 12
            && (end(a.x, a.width) <= i64::from(b.x)
                || end(b.x, b.width) <= i64::from(a.x)
                || end(a.y, a.height) <= i64::from(b.y)
                || end(b.y, b.height) <= i64::from(a.y))
    }
}

/// An optional, write-once constraint on one live pointer action. Keep the
/// verified window and delivery point attached to the same actuation lease
/// through the last OS event check. No screenshots live in this record.
#[derive(Debug)]
pub struct ClickConstraint {
    pub worker_generation: u64,
    pub window_id: u64,
    pub window_rect: RectPx,
    pub point: (i32, i32),
    pub square: Option<VerifiedSquare>,
    pub display: DisplayBounds,
    pub expires: std::time::Instant,
}

impl ClickConstraint {
    pub fn is_current(&self, worker_generation: u64) -> bool {
        self.worker_generation == worker_generation && std::time::Instant::now() < self.expires
    }

    pub fn permits(
        &self,
        window: &WindowSummary,
        point: (i32, i32),
        display: &DisplayBounds,
    ) -> bool {
        self.window_id != 0
            && self.window_id == window.window_id
            && self.window_rect == window.rect
            && self.point == point
            && self.display == *display
            && std::time::Instant::now() < self.expires
    }
}

#[async_trait]
pub trait ActuationFence: Send + Sync {
    fn click_constraint(&self) -> Option<&std::sync::OnceLock<ClickConstraint>> {
        None
    }
    fn check_active(&self) -> Result<(), PlatformError>;
    /// Lock-free / sidecar cross-manager cancellation poll (`< 2 µs`, zero SQLite locks) safe to
    /// call inside an active `with_exclusive_lease` transaction (`P0-H`).
    fn check_cancel_fast(&self) -> Result<(), PlatformError> {
        Ok(())
    }
    /// Lock-free ownership check (`< 2 µs`, zero SQLite locks) returning `true` when a newer
    /// worker token is already known to have superseded this worker (`P0-I` + `P0-A`).
    fn is_known_superseded_fast(&self) -> bool {
        false
    }
    /// Non-blocking cross-process cleanup ownership check (`< 20 µs` via 0 ms read-only WAL
    /// snapshot, never waiting behind SQLite `BEGIN IMMEDIATE` write locks) returning `true` ONLY
    /// when durable state confirms no newer worker has superseded this worker (`P0-I` + `P0-A`).
    fn verify_cleanup_owner_fast(&self) -> bool {
        !self.is_known_superseded_fast()
    }
    /// Optional backend-local owner sequence number so a shared in-process backend never clears
    /// a newer in-process owner's local cursor/modifier state when a stale request is fenced (`P1`).
    fn fence_local_owner_seq(&self) -> Option<u64> {
        None
    }
    /// Executes sub-millisecond physical OS input release (`CGEventPost` mouse-up / key-up) INSIDE
    /// an exclusive non-blocking cross-process hardware-delivery lock (`.hwlock` `LOCK_EX | LOCK_NB`
    /// + `try_lock`, `< 250 µs` static upper bound, independent of SQLite `BEGIN IMMEDIATE` locks)
    /// so ownership CANNOT transfer between verification and physical OS event delivery (`P0-I`).
    fn with_hardware_delivery_lock(&self, f: &mut dyn FnMut()) -> HardwareDeliveryAuth {
        if self.verify_cleanup_owner_fast() {
            f();
            HardwareDeliveryAuth::DeliveredAsOwner
        } else {
            HardwareDeliveryAuth::ConfirmedSuperseded
        }
    }
    /// Executes sub-millisecond physical OS input release INSIDE the non-blocking hardware
    /// ownership lock AND atomically records any physically released drag epoch (`Some(ep)`) into
    /// `.hwlock` BEFORE unlocking so an independent successor process can NEVER replay `ep` (`P0-I`).
    fn with_hardware_delivery_lock_recording_drag(
        &self,
        f: &mut dyn FnMut() -> Option<u64>,
    ) -> HardwareDeliveryAuth {
        self.with_hardware_delivery_lock_pre_intent(None, None, &mut |_, _, _, _| {
            (f(), None, false)
        })
    }
    /// Flushes `(planned_drag_ep, planned_key_ep)` pre-intent to `.hwlock` BEFORE invoking
    /// `f(completed_drag_ep, prior_in_flight_drag_ep, completed_key_ep, prior_in_flight_key_ep)`
    /// and flushes `(released_drag_ep, released_key_ep)` BEFORE unlocking `flock(.hwlock)` (`P0-I`).
    fn with_hardware_delivery_lock_pre_intent(
        &self,
        _planned_drag_ep: Option<u64>,
        _planned_key_ep: Option<u64>,
        f: HardwarePreIntentCallback<'_>,
    ) -> HardwareDeliveryAuth {
        self.with_hardware_delivery_lock(&mut || {
            let _ = f(0, 0, 0, 0);
        })
    }
    fn with_hardware_release_session(
        &self,
        f: &mut dyn FnMut(&mut dyn HardwareReleaseSession) -> Result<(), String>,
    ) -> HardwareDeliveryAuth {
        let mut cb_err: Option<String> = None;
        let auth = self.with_hardware_delivery_lock(&mut || {
            let mut noop = NoopHardwareReleaseSession;
            if let Err(e) = f(&mut noop) {
                cb_err = Some(e);
            }
        });
        if let Some(e) = cb_err
            && matches!(auth, HardwareDeliveryAuth::DeliveredAsOwner)
        {
            return HardwareDeliveryAuth::VerificationUnavailable(e);
        }
        auth
    }
    /// Executes physical `key-down` / `mouse-down` hold acquisition atomically under `.hwlock`
    /// (`P0-I`), checking cross-process cancellation, `.hwlock` active ownership, and that no peer
    /// recovery pass has already started or completed `drag_ep` / `key_hold` before `post_down` runs!
    fn with_hardware_hold_down_gate(
        &self,
        drag_ep: Option<u64>,
        key_hold: Option<(u16, u64)>,
        post_down: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<(), PlatformError> {
        let _ = (drag_ep, key_hold);
        self.check_cancel_fast()?;
        if self.is_known_superseded_fast() {
            return Err(PlatformError::Backend("STALE_WORKER_FENCED".into()));
        }
        post_down()
    }
    fn with_exclusive_lease(
        &self,
        f: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<(), PlatformError> {
        self.check_active()?;
        f()
    }
    /// Executes synchronous OS hold-cleanup (e.g. cancelling an aborted drag back to its origin)
    /// INSIDE the same exclusive lease/transaction that verifies no newer running worker has
    /// superseded this worker (`Ok(true)` if `f` ran under the lock, `Ok(false)` if superseded).
    fn with_exclusive_cleanup_lease(
        &self,
        f: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<bool, PlatformError> {
        f()?;
        Ok(true)
    }
    /// Explicitly and idempotently tears down an ephemeral single-turn actuation lease on the
    /// originating request thread (`P1`), returning any durable revocation failure synchronously
    /// even if a background hardware monitor temporarily retains a cloned `Arc` reference.
    fn finish_ephemeral_turn_lease_explicit(&self) -> Result<(), String> {
        Ok(())
    }
}

#[async_trait]
pub trait PlatformBackend: Send + Sync {
    fn platform_name(&self) -> &'static str;
    fn primary_display(&self) -> DisplayBounds;
    async fn list_visible_windows(&self) -> Result<Vec<WindowSummary>, PlatformError>;
    async fn capture_frame(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<CapturedFrame, PlatformError>;
    async fn snapshot_accessibility(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<Vec<AxElement>, PlatformError>;
    async fn verify_unobstructed(
        &self,
        el: &AxElement,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<bool, PlatformError>;
    fn poll_physical_interrupt(&self, sensitivity: TakeoverSensitivity) -> PhysicalInterruptEvent;
    fn secure_input_active(&self) -> bool;
    async fn execute_command(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        speed: CursorSpeed,
        bound: Option<&BoundProcessIdentity>,
        wing_rect: Option<RectPx>,
    ) -> Result<ExecutionReceipt, PlatformError>;
    #[allow(clippy::too_many_arguments)]
    async fn execute_command_fenced(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        speed: CursorSpeed,
        bound: Option<&BoundProcessIdentity>,
        wing_rect: Option<RectPx>,
        baseline_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        if let Some(f) = fence {
            f.check_active()?;
        }
        if self.current_cancel_epoch() != baseline_cancel_epoch {
            return Err(if self.last_cancel_was_pause() {
                PlatformError::PhysicalPreemption
            } else {
                PlatformError::EmergencyStop
            });
        }
        self.execute_command(cmd, mode, speed, bound, wing_rect)
            .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn execute_command_fenced_with_focus(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        speed: CursorSpeed,
        bound: Option<&BoundProcessIdentity>,
        wing_rect: Option<RectPx>,
        baseline_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
        _expected_focused_el: Option<&AxElement>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        self.execute_command_fenced(
            cmd,
            mode,
            speed,
            bound,
            wing_rect,
            baseline_cancel_epoch,
            fence,
        )
        .await
    }
    /// Retain the resolved window identity after lowering a control reference
    /// to integer coordinates. Backends without window-specific dispatch use
    /// the same focus and lease checks as before.
    #[allow(clippy::too_many_arguments)]
    async fn execute_command_fenced_with_targets(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        speed: CursorSpeed,
        bound: Option<&BoundProcessIdentity>,
        wing_rect: Option<RectPx>,
        baseline_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
        expected_focused_el: Option<&AxElement>,
        _expected_click: Option<&AxElement>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        self.execute_command_fenced_with_focus(
            cmd,
            mode,
            speed,
            bound,
            wing_rect,
            baseline_cancel_epoch,
            fence,
            expected_focused_el,
        )
        .await
    }

    fn current_cursor_norm(&self) -> Option<(i32, i32)> {
        None
    }
    fn last_cursor_norm(&self) -> Option<(i32, i32)> {
        None
    }
    fn set_last_cursor_norm(&self, _pt: Option<(i32, i32)>) {}
    fn drain_release_warnings_for_owner(&self) -> Option<String> {
        None
    }
    fn requires_ax_for_unclassified_coords(&self) -> bool {
        false
    }
    fn requires_bound_for_background_observation(&self) -> bool {
        false
    }
    /// True only if native background text delivery independently checks a
    /// supplied field against live focus before sending any input. Some web
    /// controls expose focus only through the native window's accessibility tree.
    fn verifies_background_text_target(&self) -> bool {
        false
    }
    async fn snapshot_focused_element(
        &self,
        _bound: Option<&BoundProcessIdentity>,
    ) -> Option<AxElement> {
        None
    }
    fn has_held_inputs(&self) -> bool {
        false
    }
    fn held_input_snapshot(&self) -> (Vec<String>, Vec<String>) {
        (Vec::new(), Vec::new())
    }
    fn release_held_inputs_sync(&self, _is_pause: bool) -> ReleasedReport {
        ReleasedReport {
            message: "All held keys, modifiers, and mouse buttons were released.".into(),
            released_keys: Vec::new(),
            released_buttons: Vec::new(),
        }
    }
    async fn emergency_release_all(&self) -> ReleasedReport {
        self.release_held_inputs_sync(false)
    }
    async fn emergency_release_all_fenced(
        &self,
        is_pause: bool,
        fence: Option<&dyn ActuationFence>,
    ) -> ReleasedReport {
        if let Some(f) = fence {
            let mut report_slot: Option<ReleasedReport> = None;
            let allowed = f
                .with_exclusive_cleanup_lease(&mut || {
                    report_slot = Some(self.release_held_inputs_sync(is_pause));
                    Ok(())
                })
                .unwrap_or(false);
            if allowed && let Some(rep) = report_slot {
                return rep;
            }
            return ReleasedReport {
                message: "Skipped stale-worker OS release (superseded by newer worker).".into(),
                released_keys: Vec::new(),
                released_buttons: Vec::new(),
            };
        }
        self.emergency_release_all().await
    }
    fn current_cancel_epoch(&self) -> u64 {
        0
    }
    fn last_cancel_was_pause(&self) -> bool {
        false
    }
}

/// Top-center anchor + occlusion dodge logic adopted from OpenSky `bar-bounds.js`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandWingBounds {
    pub anchor_center_x: i32,
    pub anchor_top_y: i32,
    pub compact_size: (u32, u32),
}

impl CommandWingBounds {
    pub fn new_for_display(display: &DisplayBounds) -> Self {
        Self {
            anchor_center_x: display.rect.x + (display.rect.width as i32) / 2,
            anchor_top_y: display.rect.y + 16,
            compact_size: (480, 46),
        }
    }

    pub fn place(&self, area: &RectPx, expanded_size: Option<(u32, u32)>) -> RectPx {
        let (req_w, req_h) = expanded_size.unwrap_or(self.compact_size);
        let width = req_w.min(area.width);
        let height = req_h.min(area.height).max(self.compact_size.1);
        let ideal_x = self.anchor_center_x - (width as i32) / 2;
        let max_x = area.x + (area.width.saturating_sub(width)) as i32;
        let max_y = area.y + (area.height.saturating_sub(height)) as i32;
        RectPx {
            x: ideal_x.clamp(area.x, max_x),
            y: self.anchor_top_y.clamp(area.y, max_y),
            width,
            height,
        }
    }
}

/// Deterministic cross-OS fake platform backend for zero-cursor, zero-screen
/// automated testing on any host.
#[derive(Clone)]
pub struct FakePlatformBackend {
    pub state: Arc<Mutex<FakeState>>,
}

pub struct FakeState {
    #[cfg(test)]
    pub check_live_points: bool,
    #[cfg(test)]
    pub focused_input: Option<AxElement>,
    pub display: DisplayBounds,
    pub windows: Vec<WindowSummary>,
    pub ax_elements: Vec<AxElement>,
    pub frame_seq: u64,
    pub frame_bytes: Vec<u8>,
    pub physical_cursor: (i32, i32),
    pub background_virtual_cursor: (i32, i32),
    pub interrupt: PhysicalInterruptEvent,
    pub secure_input: bool,
    pub ax_timeout: bool,
    pub obstructed_ids: Vec<String>,
    pub executed_log: Vec<(OperatingMode, DslCommand)>,
    pub held_keys: Vec<String>,
    /// An outstanding release warning, consumed by the next Stop report.
    pub release_warning: Option<String>,
    pub last_cursor_norm: Option<(i32, i32)>,
}

impl Default for FakePlatformBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FakePlatformBackend {
    pub fn new() -> Self {
        let display = DisplayBounds {
            id: 1,
            rect: RectPx {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            scale_factor_milli: 2000,
            is_primary: true,
        };
        let windows = vec![
            WindowSummary {
                window_id: 101,
                owner_pid: 4242,
                start_time_ticks: 99_001,
                app_name: "Safari".into(),
                title: "Research".into(),
                rect: RectPx {
                    x: 40,
                    y: 40,
                    width: 1400,
                    height: 900,
                },
                is_focused: true,
            },
            WindowSummary {
                window_id: 102,
                owner_pid: 5151,
                start_time_ticks: 99_500,
                app_name: "Notes".into(),
                title: "Scratchpad".into(),
                rect: RectPx {
                    x: 200,
                    y: 100,
                    width: 900,
                    height: 700,
                },
                is_focused: false,
            },
        ];
        let ax_elements = vec![
            AxElement {
                id: "e1".into(),
                native_hash: "hash_search".into(),
                role: "textfield".into(),
                label: "Search or enter website name".into(),
                norm_center: (500, 24),
                rect_px: RectPx {
                    x: 860,
                    y: 18,
                    width: 200,
                    height: 28,
                },
                is_password: false,
                is_enabled: true,
                window_id: 101,
            },
            AxElement {
                id: "e2".into(),
                native_hash: "hash_apply".into(),
                role: "button".into(),
                label: "Apply".into(),
                norm_center: (450, 400),
                rect_px: RectPx {
                    x: 824,
                    y: 416,
                    width: 80,
                    height: 32,
                },
                is_password: false,
                is_enabled: true,
                window_id: 101,
            },
            AxElement {
                id: "e3".into(),
                native_hash: "hash_pw".into(),
                role: "password".into(),
                label: "Master Password".into(),
                norm_center: (450, 500),
                rect_px: RectPx {
                    x: 824,
                    y: 520,
                    width: 180,
                    height: 32,
                },
                is_password: true,
                is_enabled: true,
                window_id: 101,
            },
            AxElement {
                id: "e4".into(),
                native_hash: "hash_delete".into(),
                role: "button".into(),
                label: "Delete Forever".into(),
                norm_center: (700, 600),
                rect_px: RectPx {
                    x: 1300,
                    y: 630,
                    width: 120,
                    height: 34,
                },
                is_password: false,
                is_enabled: true,
                window_id: 101,
            },
        ];
        Self {
            state: Arc::new(Mutex::new(FakeState {
                #[cfg(test)]
                check_live_points: false,
                #[cfg(test)]
                focused_input: None,
                display,
                windows,
                ax_elements,
                frame_seq: 0,
                frame_bytes: vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4],
                physical_cursor: (300, 300),
                background_virtual_cursor: (500, 500),
                interrupt: PhysicalInterruptEvent::None,
                secure_input: false,
                ax_timeout: false,
                obstructed_ids: Vec::new(),
                executed_log: Vec::new(),
                held_keys: Vec::new(),
                release_warning: None,
                last_cursor_norm: None,
            })),
        }
    }
}

#[async_trait]
impl PlatformBackend for FakePlatformBackend {
    #[cfg(test)]
    async fn snapshot_focused_element(
        &self,
        _bound: Option<&BoundProcessIdentity>,
    ) -> Option<AxElement> {
        self.state.lock().focused_input.clone()
    }

    #[cfg(test)]
    fn requires_ax_for_unclassified_coords(&self) -> bool {
        self.state.lock().check_live_points
    }

    fn platform_name(&self) -> &'static str {
        "macos"
    }

    fn primary_display(&self) -> DisplayBounds {
        self.state.lock().display.clone()
    }

    async fn list_visible_windows(&self) -> Result<Vec<WindowSummary>, PlatformError> {
        Ok(self.state.lock().windows.clone())
    }

    async fn capture_frame(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<CapturedFrame, PlatformError> {
        let mut st = self.state.lock();
        if let Some(b) = bound {
            let alive = st
                .windows
                .iter()
                .any(|w| w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks);
            if !alive {
                return Err(PlatformError::ProcessIdentityMismatch(format!(
                    "pid={} start={}",
                    b.pid, b.start_time_ticks
                )));
            }
        }
        let captured_window_rect = bound.and_then(|b| {
            st.windows
                .iter()
                .find(|w| w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks)
                .map(|w| w.rect)
        });
        st.frame_seq += 1;
        let seq = st.frame_seq;
        Ok(CapturedFrame {
            seq,
            timestamp_ms: seq * 16,
            width: st.display.rect.width,
            height: st.display.rect.height,
            jpeg_or_webp: st.frame_bytes.clone(),
            raw_rgba: None,
            owner_pid: bound.map(|b| b.pid),
            captured_window_rect,
            self_overlay_excluded: true,
        })
    }

    async fn snapshot_accessibility(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<Vec<AxElement>, PlatformError> {
        let st = self.state.lock();
        if st.ax_timeout {
            return Err(PlatformError::AccessibilityTimeout);
        }
        if let Some(b) = bound {
            let valid_windows: Vec<u64> = st
                .windows
                .iter()
                .filter(|w| w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks)
                .map(|w| w.window_id)
                .collect();
            if valid_windows.is_empty() {
                return Err(PlatformError::ProcessIdentityMismatch(b.app_name.clone()));
            }
            Ok(st
                .ax_elements
                .iter()
                .filter(|e| !e.is_password && valid_windows.contains(&e.window_id))
                .cloned()
                .collect())
        } else {
            Ok(st
                .ax_elements
                .iter()
                .filter(|e| !e.is_password)
                .cloned()
                .collect())
        }
    }

    async fn verify_unobstructed(
        &self,
        el: &AxElement,
        _bound: Option<&BoundProcessIdentity>,
    ) -> Result<bool, PlatformError> {
        let st = self.state.lock();
        Ok(!st.obstructed_ids.contains(&el.id))
    }

    fn poll_physical_interrupt(&self, _sensitivity: TakeoverSensitivity) -> PhysicalInterruptEvent {
        self.state.lock().interrupt
    }

    fn secure_input_active(&self) -> bool {
        self.state.lock().secure_input
    }

    async fn execute_command(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        _speed: CursorSpeed,
        bound: Option<&BoundProcessIdentity>,
        wing_rect: Option<RectPx>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        if mode == OperatingMode::Guide && !cmd.is_guide_safe() {
            return Err(PlatformError::GuideModeRefused);
        }
        let mut st = self.state.lock();
        if st.interrupt == PhysicalInterruptEvent::DoubleEscapeKill {
            st.held_keys.clear();
            return Err(PlatformError::EmergencyStop);
        }
        if st.interrupt == PhysicalInterruptEvent::MouseTakeover
            || st.interrupt == PhysicalInterruptEvent::KeyboardTakeover
        {
            st.held_keys.clear();
            return Err(PlatformError::PhysicalPreemption);
        }
        if let Some(b) = bound {
            let alive = st
                .windows
                .iter()
                .any(|w| w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks);
            if !alive {
                return Err(PlatformError::ProcessIdentityMismatch(b.app_name.clone()));
            }
        }
        if mode == OperatingMode::DryRun || mode == OperatingMode::Guide {
            st.executed_log.push((mode, cmd.clone()));
            return Ok(ExecutionReceipt {
                applied: false,
                dry_run: true,
                physical_cursor_moved: false,
                wing_dodged: false,
                detail: "dry-run planned".into(),
            });
        }

        let mut physical_moved = false;
        let mut wing_dodged = false;
        let disp_w = st.display.rect.width as i32;
        let disp_h = st.display.rect.height as i32;

        if let DslCommand::Press { key } = cmd {
            st.held_keys.push(key.clone());
        } else if let DslCommand::Release { key } = cmd {
            match key {
                Some(k) => st.held_keys.retain(|x| x != k),
                None => st.held_keys.clear(),
            }
        } else if matches!(cmd, DslCommand::Stop | DslCommand::Hangup) {
            st.held_keys.clear();
            st.last_cursor_norm = None;
        }

        let target_norm = match cmd {
            DslCommand::Move {
                target: slipstream_compat::TargetSpec::NormPoint { x, y },
                ..
            }
            | DslCommand::Click {
                target: Some(slipstream_compat::TargetSpec::NormPoint { x, y }),
            } => Some((*x, *y)),
            DslCommand::Click {
                target: Some(slipstream_compat::TargetSpec::ElementRef { id }),
            } => st
                .ax_elements
                .iter()
                .find(|e| &e.id == id)
                .map(|e| e.norm_center),
            _ => None,
        };

        if let Some((nx, ny)) = target_norm {
            let px = (nx * disp_w) / 1000;
            let py = (ny * disp_h) / 1000;
            if mode == OperatingMode::Background {
                st.background_virtual_cursor = (px, py);
            } else if mode == OperatingMode::Drive {
                if let Some(wrect) = wing_rect
                    && wrect.intersects_padded(px, py, 16)
                {
                    wing_dodged = true;
                }
                st.physical_cursor = (px, py);
                physical_moved = true;
            }
        }

        // Mutating commands advance simulated screen bytes so post-click diff sees progress
        if cmd.is_mutating() {
            let next_byte = (st.executed_log.len() as u8).wrapping_add(17);
            st.frame_bytes.push(next_byte);
        }
        st.executed_log.push((mode, cmd.clone()));

        Ok(ExecutionReceipt {
            applied: true,
            dry_run: false,
            physical_cursor_moved: physical_moved,
            wing_dodged,
            detail: "executed".into(),
        })
    }

    fn last_cursor_norm(&self) -> Option<(i32, i32)> {
        self.state.lock().last_cursor_norm
    }

    fn set_last_cursor_norm(&self, pt: Option<(i32, i32)>) {
        self.state.lock().last_cursor_norm = pt;
    }

    fn has_held_inputs(&self) -> bool {
        !self.state.lock().held_keys.is_empty()
    }

    fn held_input_snapshot(&self) -> (Vec<String>, Vec<String>) {
        let keys = self
            .state
            .lock()
            .held_keys
            .iter()
            .map(|k| k.to_ascii_lowercase())
            .collect();
        (keys, Vec::new())
    }

    fn release_held_inputs_sync(&self, _is_pause: bool) -> ReleasedReport {
        let mut st = self.state.lock();
        let keys = std::mem::take(&mut st.held_keys);
        st.last_cursor_norm = None;
        ReleasedReport {
            message: "All held keys, modifiers, and mouse buttons were released.".into(),
            released_keys: keys,
            released_buttons: vec![],
        }
    }

    async fn emergency_release_all(&self) -> ReleasedReport {
        self.release_held_inputs_sync(false)
    }

    fn drain_release_warnings_for_owner(&self) -> Option<String> {
        self.state.lock().release_warning.take()
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn normalized_point_must_still_land_safely_after_rounding() {
        let fake = FakePlatformBackend::new();
        let mut display = fake.primary_display();
        let mut controls = fake.state.lock().ax_elements.clone();
        let target = &controls[1];
        let point = verified_click_point(target, &controls, &display).unwrap();
        assert_eq!(point, target.rect_px.center());
        controls[0].rect_px = controls[1].rect_px;
        controls[0].role = "AXLink".into();
        assert!(verified_click_point(&controls[1], &controls, &display).is_none());

        display.rect.width = 4096;
        let mut tiny = controls[1].clone();
        tiny.rect_px.x = 9;
        tiny.rect_px.width = 5;
        tiny.norm_center.0 = 2; // centre 11, delivered x = 8
        assert!(verified_click_point(&tiny, std::slice::from_ref(&tiny), &display).is_none());
    }

    #[test]
    fn pin_rejects_window_replacement_motion_display_changes_and_expiry() {
        let fake = FakePlatformBackend::new();
        let display = fake.primary_display();
        let mut window = fake.state.lock().windows[0].clone();
        let point = window.rect.center();
        let mut pin = ClickConstraint {
            worker_generation: 9,
            window_id: window.window_id,
            window_rect: window.rect,
            point,
            square: None,
            display: display.clone(),
            expires: Instant::now() + Duration::from_secs(2),
        };
        assert!(pin.is_current(9));
        assert!(!pin.is_current(10));
        assert!(pin.permits(&window, point, &display));
        window.window_id += 1;
        assert!(!pin.permits(&window, point, &display));
        window.window_id = pin.window_id;
        window.rect.x += 1;
        assert!(!pin.permits(&window, point, &display));
        window.rect = pin.window_rect;
        assert!(!pin.permits(&window, (point.0 + 1, point.1), &display));
        let mut changed = display.clone();
        changed.scale_factor_milli += 1;
        assert!(!pin.permits(&window, point, &changed));
        pin.expires = Instant::now();
        assert!(!pin.is_current(9));
        assert!(!pin.permits(&window, point, &display));
    }
}
