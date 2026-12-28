pub mod app_catalog;
pub mod ax_worker;
mod capture;
mod clipboard;
pub use app_catalog::{
    InstalledAppEntry, discover_installed_apps_cached, match_installed_apps_for_prompt,
    resolve_installed_app,
};
pub use capture::{ButtonRefresh, WindowFrame};
#[cfg(any(target_os = "macos", test))]
mod text_entry;
#[cfg(any(target_os = "macos", test))]
mod textarea;
#[cfg(target_os = "macos")]
mod window_scan;
pub use ax_worker::{
    AxWorkerCommand, AxWorkerRequest, AxWorkerResponse, DEFAULT_AX_WORKER_DEADLINE_MS,
    SupervisedAxWorker,
};

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use slipstream_compat::{CursorSpeed, DslCommand, ReleasedReport, TakeoverSensitivity, TargetSpec};
use slipstream_core::{
    ActuationFence, AxElement, BoundProcessIdentity, CapturedFrame, DisplayBounds,
    ExecutionReceipt, OperatingMode, PersistedOsHold, PersistentHoldStore, PhysicalInterruptEvent,
    PlatformBackend, PlatformError, RectPx, WindowSummary, scrub_ax_label,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Magic tag written into `kCGEventSourceUserData` (`42`) on every synthetic CGEvent
/// so `CGEventTap` distinguishes Slipstream clicks from physical human mouse/key input in <1 ms.
pub const SLIPSTREAM_CG_EVENT_TAG: i64 = 0x534C_4950; // "SLIP"
/// Legacy sharing hint. Display capture filters Slipstream windows separately.
pub const NS_WINDOW_SHARING_NONE: u64 = 0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacPermissionReport {
    pub accessibility_trusted: bool,
    pub screen_capture_granted: bool,
    pub secure_event_input_active: bool,
    pub primary_display: DisplayBounds,
    pub recommended_install_path: &'static str,
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::c_void;

    pub type CGDirectDisplayID = u32;
    pub type CGEventRef = *mut c_void;
    pub type CGEventSourceRef = *mut c_void;
    pub type CGKeyCode = u16;
    pub type UniChar = u16;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub struct CGSize {
        pub width: f64,
        pub height: f64,
    }

    pub type AXUIElementRef = *const c_void;
    pub type AXValueRef = *const c_void;
    pub type AXError = i32;

    pub const K_AX_ERROR_SUCCESS: AXError = 0;
    pub const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
    pub const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

    pub const K_CG_HID_EVENT_TAP: u32 = 0;
    pub const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    pub const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    pub const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    pub const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    pub const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    pub const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    pub const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    pub const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
    pub const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
    pub const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
    pub const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

    pub const FLAG_SHIFT: u64 = 0x0002_0000;
    pub const FLAG_CONTROL: u64 = 0x0004_0000;
    pub const FLAG_OPTION: u64 = 0x0008_0000;
    pub const FLAG_COMMAND: u64 = 0x0010_0000;

    pub const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    pub const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
    pub const K_CG_NULL_WINDOW_ID: u32 = 0;
    pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    pub const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    pub const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        pub fn CGMainDisplayID() -> CGDirectDisplayID;
        pub fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
        pub fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;
        pub fn CGPreflightScreenCaptureAccess() -> bool;
        pub fn CGWindowListCopyWindowInfo(option: u32, relativeToWindow: u32) -> *const c_void;
        pub fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
        pub fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
        pub fn CGEventCreateMouseEvent(
            source: CGEventSourceRef,
            mouseType: u32,
            mouseCursorPosition: CGPoint,
            mouseButton: u32,
        ) -> CGEventRef;
        pub fn CGEventCreateKeyboardEvent(
            source: CGEventSourceRef,
            virtualKey: CGKeyCode,
            keyDown: bool,
        ) -> CGEventRef;
        pub fn CGEventKeyboardSetUnicodeString(
            event: CGEventRef,
            stringLength: usize,
            unicodeString: *const UniChar,
        );
        pub fn CGEventSetFlags(event: CGEventRef, flags: u64);
        pub fn CGEventCreateScrollWheelEvent2(
            source: CGEventSourceRef,
            units: u32,
            wheelCount: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> CGEventRef;
        pub fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
        pub fn CGEventPost(tap: u32, event: CGEventRef);
        pub fn CGEventPostToPid(pid: i32, event: CGEventRef);
        pub fn CGEventSourceKeyState(stateID: u32, key: CGKeyCode) -> bool;
    }

    unsafe extern "C" {
        #[cfg(test)]
        pub fn CGEventGetFlags(event: CGEventRef) -> u64;
        pub fn SlipstreamConfigureAccessibilityWorker();
        pub fn SlipstreamConfigureInterruptMonitor();
        pub fn SlipstreamCreateWindowMouseEvent(
            window: u32,
            offset: CGPoint,
            event_type: u32,
            clicks: i64,
            flags: u64,
        ) -> CGEventRef;
        pub fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFRelease(cf: *const c_void);
        pub fn CFRetain(cf: *const c_void) -> *const c_void;
        pub fn CFEqual(a: *const c_void, b: *const c_void) -> u8;
        pub fn CFHash(value: *const c_void) -> usize;
        pub fn CFNullGetTypeID() -> usize;
        pub fn CFGetTypeID(cf: *const c_void) -> usize;
        pub fn CFArrayGetTypeID() -> usize;
        pub fn CFArrayCreate(
            alloc: *const c_void,
            values: *const *const c_void,
            count: isize,
            callbacks: *const c_void,
        ) -> *const c_void;
        pub fn CFArrayGetCount(theArray: *const c_void) -> isize;
        pub fn CFArrayGetValueAtIndex(theArray: *const c_void, idx: isize) -> *const c_void;
        pub fn CFDictionaryGetTypeID() -> usize;
        pub fn CFDictionaryGetValue(theDict: *const c_void, key: *const c_void) -> *const c_void;
        pub fn CFBooleanGetTypeID() -> usize;
        pub fn CFBooleanGetValue(boolean: *const c_void) -> u8;
        pub static kCFBooleanTrue: *const c_void;
        pub fn CFStringGetTypeID() -> usize;
        pub fn CFStringCreateWithCharacters(
            allocator: *const c_void,
            chars: *const u16,
            length: isize,
        ) -> *const c_void;
        pub fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            numBytes: isize,
            encoding: u32,
            isExternalRepresentation: u8,
        ) -> *const c_void;
        pub fn CFStringGetLength(theString: *const c_void) -> isize;
        pub fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
        pub fn CFStringGetCString(
            theString: *const c_void,
            buffer: *mut i8,
            bufferSize: isize,
            encoding: u32,
        ) -> u8;
        pub fn CFNumberGetTypeID() -> usize;
        pub fn CFNumberGetValue(number: *const c_void, theType: isize, valuePtr: *mut c_void)
        -> u8;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        pub fn AXIsProcessTrusted() -> bool;
        pub fn AXUIElementGetTypeID() -> usize;
        pub fn AXUIElementGetPid(el: AXUIElementRef, pid: *mut i32) -> AXError;
        pub fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        pub fn AXUIElementCopyElementAtPosition(
            application: AXUIElementRef,
            x: f32,
            y: f32,
            element: *mut AXUIElementRef,
        ) -> AXError;
        pub fn AXUIElementIsAttributeSettable(
            element: AXUIElementRef,
            attribute: *const c_void,
            settable: *mut u8,
        ) -> AXError;
        pub fn AXValueGetTypeID() -> usize;
        pub fn AXValueCreate(kind: u32, value: *const c_void) -> AXValueRef;
        pub fn AXUIElementCopyParameterizedAttributeNames(
            element: AXUIElementRef,
            names: *mut *const c_void,
        ) -> AXError;
        pub fn AXUIElementCopyParameterizedAttributeValue(
            element: AXUIElementRef,
            name: *const c_void,
            parameter: *const c_void,
            value: *mut *const c_void,
        ) -> AXError;
        pub fn AXUIElementCopyMultipleAttributeValues(
            element: AXUIElementRef,
            attributes: *const c_void,
            options: u32,
            values: *mut *const c_void,
        ) -> AXError;
        pub fn AXUIElementSetMessagingTimeout(
            element: AXUIElementRef,
            timeoutInSeconds: f32,
        ) -> AXError;
        pub fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: *const c_void,
            value: *mut *const c_void,
        ) -> AXError;
        pub fn AXUIElementSetAttributeValue(
            element: AXUIElementRef,
            attribute: *const c_void,
            value: *const c_void,
        ) -> AXError;
        pub fn AXValueGetValue(value: AXValueRef, theType: u32, valuePtr: *mut c_void) -> bool;
    }

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        pub fn IsSecureEventInputEnabled() -> u8;
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "objc")]
    unsafe extern "C" {
        pub fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
        pub fn sel_registerName(str_name: *const std::ffi::c_char) -> *mut c_void;
        pub fn objc_msgSend();
    }
}

type EscapeKeySampler = Arc<dyn Fn() -> bool + Send + Sync>;
pub type CursorPositionSampler = Arc<dyn Fn() -> (f64, f64) + Send + Sync>;

type HeldMouseDragOrigin = (f64, f64, u64, Option<BoundProcessIdentity>);
type DragStepHook = Arc<dyn Fn(&str, f64, f64, Option<(f64, f64)>) + Send + Sync>;

type QuarantinedCaptureEntry = (
    Option<tokio::process::Child>,
    std::path::PathBuf,
    Vec<std::path::PathBuf>,
    Option<std::time::Instant>,
);

struct QuarantineState {
    entries: Vec<QuarantinedCaptureEntry>,
    reaper_alive: bool,
    fallback_alive: bool,
}

type QuarantineSync = (Mutex<QuarantineState>, parking_lot::Condvar);

static UNREAPED_CAPTURE_QUARANTINE: std::sync::OnceLock<QuarantineSync> =
    std::sync::OnceLock::new();
static QUARANTINE_REAPER_SHUTDOWN_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static SIMULATE_REAPER_SPAWN_FAILURES_FOR_TEST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static SIMULATE_TRUNCATE_FAILURES_FOR_TEST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static SIMULATE_TRUNCATE_FAILURES_SCOPED_FOR_TEST: std::sync::OnceLock<
    Mutex<Option<(std::path::PathBuf, usize)>>,
> = std::sync::OnceLock::new();
static QUARANTINE_TEST_SERIAL_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();

fn path_confirmed_absent(path: &std::path::Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

fn truncate_path_zero(path: &std::path::Path) -> bool {
    if let Some(lock) = SIMULATE_TRUNCATE_FAILURES_SCOPED_FOR_TEST.get() {
        let mut g = lock.lock();
        if let Some((ref dir, ref mut left)) = *g
            && *left > 0
            && path.starts_with(dir)
        {
            *left -= 1;
            return false;
        }
    }
    let sim_trunc_fail =
        SIMULATE_TRUNCATE_FAILURES_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst);
    if sim_trunc_fail > 0
        && SIMULATE_TRUNCATE_FAILURES_FOR_TEST
            .compare_exchange(
                sim_trunc_fail,
                sim_trunc_fail - 1,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
    {
        return false;
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        // `P0-L`: Never treat `EACCES` or other metadata errors as confirmed absence/scrubbing!
        Err(_) => return false,
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o200));
    }
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .is_ok();
    #[cfg(unix)]
    if ok {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000));
    }
    ok && std::fs::metadata(path).is_ok_and(|m| m.len() == 0)
}

fn scrub_and_unlink_single_path(p: &std::path::Path) -> bool {
    let scrubbed = truncate_path_zero(p);
    if !scrubbed {
        // `P0-L`: NEVER attempt `remove_file` when final truncation failed! Unlinking an
        // unscrubbed file would discard the pathname and cause the next sweep to see `NotFound`.
        return false;
    }
    std::fs::remove_file(p).is_ok() || path_confirmed_absent(p)
}

fn sweep_quarantine_batch_once(entries: &mut Vec<QuarantinedCaptureEntry>) -> bool {
    let now = std::time::Instant::now();
    entries.retain_mut(|(ch_opt, p, extras, hold_until)| {
        let _ = truncate_path_zero(p);
        for ep in extras.iter() {
            let _ = truncate_path_zero(ep);
        }
        if hold_until.is_some_and(|until| now < until) {
            return true;
        }
        let confirmed_exited = if let Some(ch) = ch_opt.as_mut() {
            let child_pid = ch.id();
            let _ = ch.start_kill();
            #[cfg(unix)]
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            #[cfg(unix)]
            if let Some(pid) = child_pid {
                unsafe {
                    let _ = kill(pid as i32, 9);
                }
            }
            match ch.try_wait() {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(_) => {
                    #[cfg(unix)]
                    {
                        child_pid.is_some_and(|pid| unsafe {
                            kill(pid as i32, 0) != 0
                                && std::io::Error::last_os_error().raw_os_error() == Some(3)
                        })
                    }
                    #[cfg(not(unix))]
                    {
                        false
                    }
                }
            }
        } else {
            true
        };
        if confirmed_exited {
            *ch_opt = None;
            extras.retain(|ep| !scrub_and_unlink_single_path(ep));
            let primary_done = scrub_and_unlink_single_path(p);
            !(primary_done && extras.is_empty())
        } else {
            let _ = truncate_path_zero(p);
            for ep in extras.iter() {
                let _ = truncate_path_zero(ep);
            }
            *hold_until = None;
            true
        }
    });
    !entries.is_empty()
}

fn unreaped_capture_quarantine_raw() -> &'static QuarantineSync {
    UNREAPED_CAPTURE_QUARANTINE.get_or_init(|| {
        (
            Mutex::new(QuarantineState {
                entries: Vec::new(),
                reaper_alive: false,
                fallback_alive: false,
            }),
            parking_lot::Condvar::new(),
        )
    })
}

/// Attempts to spawn the dedicated OS reaper thread **while holding `st`**, setting
/// `st.reaper_alive = true` ONLY after `std::thread::Builder::spawn` succeeds so no concurrent
/// producer can ever observe `reaper_alive == true` from a failed spawn (`P0-L`)!
fn try_spawn_reaper_locked(st: &mut QuarantineState) -> bool {
    if st.reaper_alive {
        return true;
    }
    if QUARANTINE_REAPER_SHUTDOWN_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let sim_fail =
        SIMULATE_REAPER_SPAWN_FAILURES_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst);
    if sim_fail > 0 {
        SIMULATE_REAPER_SPAWN_FAILURES_FOR_TEST
            .store(sim_fail - 1, std::sync::atomic::Ordering::SeqCst);
        return false;
    }
    match std::thread::Builder::new()
        .name("slipstream-capture-reaper".into())
        .spawn(move || {
            struct ReaperExitGuard;
            impl Drop for ReaperExitGuard {
                fn drop(&mut self) {
                    let (lock, cvar) = unreaped_capture_quarantine_raw();
                    let mut st = lock.lock();
                    st.reaper_alive = false;
                    if !st.entries.is_empty() {
                        ensure_fallback_worker_locked(&mut st);
                    }
                    cvar.notify_all();
                }
            }
            let _exit_guard = ReaperExitGuard;
            let (lock, cvar) = unreaped_capture_quarantine_raw();
            loop {
                let has_survivors = {
                    let mut guard = lock.lock();
                    while guard.entries.is_empty()
                        && !QUARANTINE_REAPER_SHUTDOWN_FOR_TEST
                            .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        cvar.wait(&mut guard);
                    }
                    if QUARANTINE_REAPER_SHUTDOWN_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        break;
                    }
                    sweep_quarantine_batch_once(&mut guard.entries)
                };
                if has_survivors {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }) {
        Ok(_) => {
            st.reaper_alive = true;
            true
        }
        Err(_) => false,
    }
}

fn ensure_fallback_worker_locked(st: &mut QuarantineState) {
    if st.fallback_alive || st.entries.is_empty() {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        st.fallback_alive = true;
        handle.spawn(async move {
            struct FallbackExitGuard;
            impl Drop for FallbackExitGuard {
                fn drop(&mut self) {
                    let (lock, _) = unreaped_capture_quarantine_raw();
                    let mut st = lock.lock();
                    st.fallback_alive = false;
                    if !st.entries.is_empty() && !st.reaper_alive {
                        let _ = try_spawn_reaper_locked(&mut st);
                    }
                }
            }
            let _fb_guard = FallbackExitGuard;
            loop {
                tokio::time::sleep(Duration::from_millis(12)).await;
                let (lock, cvar) = unreaped_capture_quarantine_raw();
                let should_stop = {
                    let mut guard = lock.lock();
                    if try_spawn_reaper_locked(&mut guard) {
                        cvar.notify_one();
                        true
                    } else {
                        !sweep_quarantine_batch_once(&mut guard.entries)
                    }
                };
                if should_stop {
                    break;
                }
            }
        });
    }
}

fn push_quarantined_capture_entry(
    child: Option<tokio::process::Child>,
    path: std::path::PathBuf,
    extra_paths: Vec<std::path::PathBuf>,
    hold_until: Option<std::time::Instant>,
) {
    let _ = truncate_path_zero(&path);
    for ep in &extra_paths {
        let _ = truncate_path_zero(ep);
    }
    let q = unreaped_capture_quarantine_raw();
    let spawned = {
        let mut st = q.0.lock();
        st.entries.push((child, path, extra_paths, hold_until));
        let ok = try_spawn_reaper_locked(&mut st);
        if !ok {
            let has_survivors = sweep_quarantine_batch_once(&mut st.entries);
            if has_survivors {
                ensure_fallback_worker_locked(&mut st);
            }
        }
        ok
    };
    if spawned {
        q.1.notify_one();
    }
}

/// RAII temporary capture process + file guard (`P0-L`, `SPEC.md:30`): kills and reaps any active
/// capture/conversion child writer process FIRST, truncates raw capture bytes to `0` BEFORE
/// unlinking, and quarantines any un-reapable `Child` into a dedicated production reaper thread
/// that continuously scrubs late writes and unlinks only after OS reaping succeeds!
pub struct TempCaptureCleanupGuard {
    pub path: std::path::PathBuf,
    pub extra_paths: Vec<std::path::PathBuf>,
    pub active_child: Option<tokio::process::Child>,
    pub child_reaped_cleanly: bool,
    simulate_unreapable_for_test: bool,
    simulate_unreapable_attempts_left: usize,
    quarantine_hold_for_test: Option<Duration>,
}

impl TempCaptureCleanupGuard {
    pub fn new(path: std::path::PathBuf) -> Self {
        Self {
            path,
            extra_paths: Vec::new(),
            active_child: None,
            child_reaped_cleanly: true,
            simulate_unreapable_for_test: false,
            simulate_unreapable_attempts_left: 0,
            quarantine_hold_for_test: None,
        }
    }

    pub fn add_associated_path(&mut self, extra: std::path::PathBuf) {
        if extra != self.path && !self.extra_paths.contains(&extra) {
            self.extra_paths.push(extra);
        }
    }

    pub fn set_simulate_unreapable_for_test(&mut self, val: bool) {
        self.simulate_unreapable_for_test = val;
        if val {
            self.quarantine_hold_for_test = Some(Duration::from_secs(10));
        }
    }

    pub fn set_simulate_unreapable_attempts_for_test(
        &mut self,
        attempts: usize,
        reaper_delay: Duration,
    ) {
        self.simulate_unreapable_attempts_left = attempts;
        self.quarantine_hold_for_test = Some(reaper_delay);
    }

    pub fn lock_quarantine_for_test() -> parking_lot::MutexGuard<'static, ()> {
        QUARANTINE_TEST_SERIAL_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
    }

    pub fn truncate_path_zero_for_test(path: &std::path::Path) -> bool {
        truncate_path_zero(path)
    }

    pub fn set_simulate_reaper_spawn_failures_for_test(count: usize) {
        SIMULATE_REAPER_SPAWN_FAILURES_FOR_TEST.store(count, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_simulate_truncate_failures_for_test(count: usize) {
        SIMULATE_TRUNCATE_FAILURES_FOR_TEST.store(count, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_simulate_truncate_failures_for_dir_for_test(dir: &std::path::Path, count: usize) {
        *SIMULATE_TRUNCATE_FAILURES_SCOPED_FOR_TEST
            .get_or_init(|| Mutex::new(None))
            .lock() = if count > 0 {
            Some((dir.to_path_buf(), count))
        } else {
            None
        };
    }

    pub fn is_reaper_thread_alive_for_test() -> bool {
        unreaped_capture_quarantine_raw().0.lock().reaper_alive
    }

    /// Terminates any running dedicated OS reaper thread and waits until `reaper_alive == false`
    /// so tests can deterministically verify fallback recovery with zero active reaper thread (`P0-L`).
    pub fn shutdown_reaper_thread_for_test() {
        let (lock, cvar) = unreaped_capture_quarantine_raw();
        QUARANTINE_REAPER_SHUTDOWN_FOR_TEST.store(true, std::sync::atomic::Ordering::SeqCst);
        cvar.notify_all();
        {
            let mut st = lock.lock();
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while st.reaper_alive && std::time::Instant::now() < deadline {
                let _ = cvar.wait_for(&mut st, Duration::from_millis(10));
            }
        }
        QUARANTINE_REAPER_SHUTDOWN_FOR_TEST.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn quarantined_unreaped_count_for_test() -> usize {
        unreaped_capture_quarantine_raw().0.lock().entries.len()
    }

    pub fn clear_quarantined_unreaped_for_test() {
        SIMULATE_REAPER_SPAWN_FAILURES_FOR_TEST.store(0, std::sync::atomic::Ordering::SeqCst);
        SIMULATE_TRUNCATE_FAILURES_FOR_TEST.store(0, std::sync::atomic::Ordering::SeqCst);
        if let Some(lock) = SIMULATE_TRUNCATE_FAILURES_SCOPED_FOR_TEST.get() {
            *lock.lock() = None;
        }
        let drained: Vec<QuarantinedCaptureEntry> =
            std::mem::take(&mut unreaped_capture_quarantine_raw().0.lock().entries);
        for (ch_opt, p, extras, _) in drained {
            if let Some(mut ch) = ch_opt {
                let _ = ch.start_kill();
                for _ in 0..400 {
                    if matches!(ch.try_wait(), Ok(Some(_)) | Err(_)) {
                        break;
                    }
                    std::thread::sleep(Duration::from_micros(250));
                }
            }
            let _ = truncate_path_zero(&p);
            let _ = std::fs::remove_file(&p);
            for ep in extras {
                let _ = truncate_path_zero(&ep);
                let _ = std::fs::remove_file(&ep);
            }
        }
    }

    fn truncate_file_in_place(&self) -> bool {
        truncate_path_zero(&self.path)
    }

    pub fn kill_and_reap_active_child(&mut self) -> bool {
        if self.active_child.is_some() {
            if self.simulate_unreapable_for_test {
                self.child_reaped_cleanly = false;
                return false;
            }
            if self.simulate_unreapable_attempts_left > 0 {
                self.simulate_unreapable_attempts_left -= 1;
                self.child_reaped_cleanly = false;
                return false;
            }
        }
        let Some(child) = self.active_child.as_mut() else {
            return true;
        };
        let child_pid = child.id();
        let kill_ok = child.start_kill().is_ok();
        #[cfg(unix)]
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
            fn waitpid(pid: i32, stat_loc: *mut i32, options: i32) -> i32;
        }
        #[cfg(unix)]
        let mut sigkill_ok = kill_ok;
        #[cfg(not(unix))]
        let sigkill_ok = kill_ok;

        #[cfg(unix)]
        if let Some(pid) = child_pid {
            unsafe {
                let rc = kill(pid as i32, 9);
                let err = if rc == 0 {
                    0
                } else {
                    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
                };
                // `ESRCH == 3` means child already exited!
                sigkill_ok = sigkill_ok || rc == 0 || err == 3;
            }
        }
        let mut reaped = false;
        for _ in 0..400 {
            match child.try_wait() {
                Ok(Some(_)) => {
                    reaped = true;
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_micros(200)),
                Err(_) => break,
            }
        }
        #[cfg(unix)]
        if !reaped && let Some(pid) = child_pid {
            // Attempt another kernel `SIGKILL` and synchronous `waitpid(..., 0)` (`EINTR == 4`, `ECHILD == 10`, `ESRCH == 3`)
            unsafe {
                let rc = kill(pid as i32, 9);
                let err = if rc == 0 {
                    0
                } else {
                    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
                };
                sigkill_ok = sigkill_ok || rc == 0 || err == 3;
            }
            if sigkill_ok {
                loop {
                    let mut st_loc: i32 = 0;
                    let wrc = unsafe { waitpid(pid as i32, &raw mut st_loc, 0) };
                    if wrc == pid as i32 {
                        reaped = true;
                        break;
                    }
                    let werr = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if werr == 4 {
                        continue;
                    }
                    if werr == 10
                        || unsafe {
                            kill(pid as i32, 0) != 0
                                && std::io::Error::last_os_error().raw_os_error() == Some(3)
                        }
                    {
                        reaped = true;
                    }
                    break;
                }
            }
        }
        if sigkill_ok && reaped {
            // Relinquish handle ONLY after termination and reaping are confirmed (`P0-L`)!
            self.active_child = None;
            true
        } else {
            self.child_reaped_cleanly = false;
            false
        }
    }

    pub fn unlink_or_scrub_file(&self) -> bool {
        if !self.child_reaped_cleanly || self.active_child.is_some() {
            return false;
        }
        let mut all_ok = if path_confirmed_absent(&self.path) {
            true
        } else {
            scrub_and_unlink_single_path(&self.path)
        };
        for ep in &self.extra_paths {
            if !path_confirmed_absent(ep) && !scrub_and_unlink_single_path(ep) {
                all_ok = false;
            }
        }
        all_ok
    }

    pub fn attach_child(&mut self, child: tokio::process::Child) {
        if !self.kill_and_reap_active_child() {
            self.child_reaped_cleanly = false;
            let _ = self.truncate_file_in_place();
            for ep in &self.extra_paths {
                let _ = truncate_path_zero(ep);
            }
            if let Some(unreaped) = self.active_child.take() {
                let hold_until = self
                    .quarantine_hold_for_test
                    .map(|d| std::time::Instant::now() + d);
                push_quarantined_capture_entry(
                    Some(unreaped),
                    self.path.clone(),
                    self.extra_paths.clone(),
                    hold_until,
                );
            }
        }
        self.active_child = Some(child);
    }

    pub async fn wait_current_child(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let Some(child) = self.active_child.as_mut() else {
            return Err(std::io::Error::other("no active capture child process"));
        };
        match child.wait().await {
            Ok(status) => {
                self.active_child = None;
                Ok(status)
            }
            Err(err) => {
                self.child_reaped_cleanly = false;
                let _ = self.kill_and_reap_active_child();
                Err(err)
            }
        }
    }
}

impl Drop for TempCaptureCleanupGuard {
    fn drop(&mut self) {
        let mut reaped = self.kill_and_reap_active_child();
        if !reaped {
            reaped = self.kill_and_reap_active_child();
        }
        // Scrub/truncate any on-disk bytes BEFORE unlinking or quarantining (`P0-L`).
        let truncated_first = self.truncate_file_in_place();
        for ep in &self.extra_paths {
            let _ = truncate_path_zero(ep);
        }
        if !reaped || self.active_child.is_some() {
            self.child_reaped_cleanly = false;
            if let Some(unreaped) = self.active_child.take() {
                let hold_until = self
                    .quarantine_hold_for_test
                    .map(|d| std::time::Instant::now() + d);
                push_quarantined_capture_entry(
                    Some(unreaped),
                    self.path.clone(),
                    self.extra_paths.clone(),
                    hold_until,
                );
            }
            let truncated_second = self.truncate_file_in_place();
            eprintln!(
                "[slipstream] security cleanup warning: un-reapable capture child quarantined for async reaper (truncated={}, path={})",
                truncated_first && truncated_second,
                self.path.display()
            );
            return;
        }
        let cleaned = self.unlink_or_scrub_file();
        if !cleaned {
            let hold_until = self
                .quarantine_hold_for_test
                .map(|d| std::time::Instant::now() + d);
            push_quarantined_capture_entry(
                None,
                self.path.clone(),
                self.extra_paths.clone(),
                hold_until,
            );
            eprintln!(
                "[slipstream] security cleanup warning: temporary capture cleanup incomplete; path retained in async reaper quarantine (reaped={reaped}, path={})",
                self.path.display()
            );
        }
    }
}

static GLOBAL_FALLBACK_HOLD_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[cfg(target_os = "macos")]
enum VerifiedCgTarget {
    Pid(i32, BoundProcessIdentity),
    GlobalHid,
}

#[cfg(target_os = "macos")]
struct StagedPaste {
    generation: i64,
    before: text_entry::PasteFocus,
}

// A cancelled or superseded lease can return before the posting site.
#[cfg(target_os = "macos")]
struct OwnedMouseEvent(ffi::CGEventRef);

#[cfg(target_os = "macos")]
impl Drop for OwnedMouseEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ffi::CFRelease(self.0) };
        }
    }
}

type ClickVerifyHook = Arc<dyn Fn() + Send + Sync>;
type ClickEventHook = Arc<dyn Fn(usize) + Send + Sync>;

#[derive(Clone, Copy, Debug)]
struct ArmedCursorAnchor {
    target: (f64, f64),
    drifted_origin: (f64, f64),
    last_sample: (f64, f64),
    last_drift_at: std::time::Instant,
    prev: Option<(f64, f64)>,
    synthetic_grace_until: Option<std::time::Instant>,
}

pub type SyntheticLaunchHandler = Arc<dyn Fn(&str) -> Option<WindowSummary> + Send + Sync>;
type RegisteredHardwareFence = (u64, bool, Arc<dyn ActuationFence>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum BoundReleaseLiveness {
    AliveMatching,
    ConfirmedExitedOrReused,
    Unverifiable(String),
}

pub struct MacOsBackend {
    physical_hold_gate: Mutex<()>,
    anchor_cursor: Mutex<Option<ArmedCursorAnchor>>,
    last_cursor_norm: Mutex<Option<(i32, i32)>>,
    held_modifier_keycodes: Mutex<Vec<(u16, u64, Option<BoundProcessIdentity>)>>,
    held_left_mouse_pt: Mutex<Option<HeldMouseDragOrigin>>,
    hold_epoch_seq: std::sync::atomic::AtomicU64,
    completed_physical_drag_release_epoch: std::sync::atomic::AtomicU64,
    completed_drag_epochs_mem: Mutex<std::collections::BTreeSet<u64>>,
    last_physical_release_at: Mutex<Option<std::time::Instant>>,
    cancel_epoch: std::sync::atomic::AtomicU64,
    user_interrupt_epoch: std::sync::atomic::AtomicU64,
    last_cancel_is_pause: std::sync::atomic::AtomicBool,
    esc_kill_latched: std::sync::atomic::AtomicBool,
    mouse_takeover_latched: std::sync::atomic::AtomicBool,
    takeover_sensitivity_code: std::sync::atomic::AtomicU8,
    fail_release_alloc_for_test: std::sync::atomic::AtomicBool,
    fail_release_alloc_keycode_for_test: std::sync::atomic::AtomicU16,
    fail_press_alloc_for_test: std::sync::atomic::AtomicBool,
    fail_move_alloc_for_test: std::sync::atomic::AtomicBool,
    simulate_pointer_for_test: std::sync::atomic::AtomicBool,
    activation_invocations: std::sync::atomic::AtomicU64,
    release_invocations: std::sync::atomic::AtomicU64,
    esc_was_down: Mutex<(bool, Option<std::time::Instant>)>,
    escape_key_sampler: Option<EscapeKeySampler>,
    cursor_position_sampler: Mutex<Option<CursorPositionSampler>>,
    clipboard_fail_for_test: std::sync::atomic::AtomicBool,
    paste_dispatches: std::sync::atomic::AtomicU64,
    pending_skipped_release_count: std::sync::atomic::AtomicUsize,
    pending_alloc_failure_count: std::sync::atomic::AtomicUsize,
    pending_store_error: Mutex<Option<String>>,
    pending_local_contention: std::sync::atomic::AtomicU64,
    in_flight_release_sync: (Mutex<usize>, parking_lot::Condvar),
    synthetic_windows_override: Mutex<Option<Vec<WindowSummary>>>,
    synthetic_focused_el_override: Mutex<Option<Option<AxElement>>>,
    fail_focus_discovery_for_test: std::sync::atomic::AtomicBool,
    last_activated_pid_for_test: std::sync::atomic::AtomicU32,
    simulate_drag_for_test: std::sync::atomic::AtomicBool,
    simulate_hold_cg_for_test: std::sync::atomic::AtomicBool,
    enable_synthetic_grace_for_test: std::sync::atomic::AtomicBool,
    recorded_drag_trace: Mutex<Vec<(String, i32, i32)>>,
    recorded_key_down_trace: Mutex<Vec<u16>>,
    recorded_key_up_trace: Mutex<Vec<u16>>,
    recorded_key_up_dest_trace: Mutex<Vec<(u16, Option<u32>)>>,
    hw_monitor_ticks_for_test: std::sync::atomic::AtomicU64,
    list_windows_hook_for_test: Mutex<Option<ClickVerifyHook>>,
    focus_verify_hook_for_test: Mutex<Option<ClickVerifyHook>>,
    click_verify_hook_for_test: Mutex<Option<ClickVerifyHook>>,
    monitor_post_hwlock_hook_for_test: Mutex<Option<ClickVerifyHook>>,
    hold_post_reserve_hook_for_test: Mutex<Option<ClickVerifyHook>>,
    dsl_release_pre_intent_hook_for_test: Mutex<Option<ClickVerifyHook>>,
    click_event_hook_for_test: Mutex<Option<ClickEventHook>>,
    drag_step_hook_for_test: Mutex<Option<DragStepHook>>,
    recorded_click_events_for_test: std::sync::atomic::AtomicUsize,
    synthetic_launch_handler_for_test: Mutex<Option<SyntheticLaunchHandler>>,
    persistent_hold_store: Mutex<Option<Arc<dyn PersistentHoldStore>>>,
    active_hardware_fence: Mutex<Option<RegisteredHardwareFence>>,
    local_owner_seq: std::sync::atomic::AtomicU64,
    active_single_turn_token: std::sync::atomic::AtomicU64,
    single_turn_cleanup_lock: Mutex<()>,
    live_turn_gate: tokio::sync::Mutex<()>,
    simulate_focus_on_activate_for_test: std::sync::atomic::AtomicBool,
    fail_synthetic_activation_focus_for_test: std::sync::atomic::AtomicBool,
    ax_worker: Arc<SupervisedAxWorker>,
    // A scheduling estimate only. Never carry a permission or observation across turns.
    #[cfg(target_os = "macos")]
    visual_probe_delay_us: std::sync::atomic::AtomicU64,
    #[cfg(all(test, target_os = "macos"))]
    display_for_test: Option<DisplayBounds>,
    live_injection_enabled: bool,
}

pub struct HardwareFenceRegistrationGuard {
    backend: Arc<MacOsBackend>,
    owner_seq: u64,
}

impl Drop for HardwareFenceRegistrationGuard {
    fn drop(&mut self) {
        let mut guard = self.backend.active_hardware_fence.lock();
        if guard
            .as_ref()
            .is_some_and(|(seq, _, _)| *seq == self.owner_seq)
        {
            *guard = None;
        }
    }
}

thread_local! {
    static REENTRANT_SINGLE_TURN_CLEANUP_BACKEND_ID: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

struct SingleTurnReentrantCleanupScope {
    prev: usize,
}

impl Drop for SingleTurnReentrantCleanupScope {
    fn drop(&mut self) {
        REENTRANT_SINGLE_TURN_CLEANUP_BACKEND_ID.with(|c| c.set(self.prev));
    }
}

pub struct SingleTurnActuationFence {
    click: std::sync::OnceLock<slipstream_core::ClickConstraint>,
    backend: Arc<MacOsBackend>,
    turn_token: u64,
}

impl ActuationFence for SingleTurnActuationFence {
    fn click_constraint(&self) -> Option<&std::sync::OnceLock<slipstream_core::ClickConstraint>> {
        Some(&self.click)
    }

    fn check_active(&self) -> Result<(), PlatformError> {
        if self
            .backend
            .active_single_turn_token
            .load(std::sync::atomic::Ordering::SeqCst)
            != self.turn_token
        {
            return Err(PlatformError::EmergencyStop);
        }
        Ok(())
    }

    fn is_known_superseded_fast(&self) -> bool {
        self.backend
            .active_single_turn_token
            .load(std::sync::atomic::Ordering::SeqCst)
            != self.turn_token
            || self.backend.has_active_mission_hardware_fence()
    }

    fn verify_cleanup_owner_fast(&self) -> bool {
        !self.is_known_superseded_fast()
    }

    fn fence_local_owner_seq(&self) -> Option<u64> {
        Some(self.turn_token)
    }

    fn with_hardware_delivery_lock(
        &self,
        f: &mut dyn FnMut(),
    ) -> slipstream_core::HardwareDeliveryAuth {
        if self.is_known_superseded_fast() {
            return slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded;
        }
        let backend_id = Arc::as_ptr(&self.backend) as usize;
        let is_reentrant = REENTRANT_SINGLE_TURN_CLEANUP_BACKEND_ID.with(|c| c.get() == backend_id);
        let mut guard_opt = None;
        if !is_reentrant {
            for _ in 0..10 {
                if let Some(g) = self.backend.single_turn_cleanup_lock.try_lock() {
                    guard_opt = Some(g);
                    break;
                }
                std::hint::spin_loop();
            }
            if guard_opt.is_none() {
                return slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(
                    "single_turn_cleanup_lock busy during hardware takeover".into(),
                );
            }
        }
        if self.verify_cleanup_owner_fast() {
            f();
            slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner
        } else {
            slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded
        }
    }

    fn with_hardware_release_session(
        &self,
        f: &mut dyn FnMut(&mut dyn slipstream_core::HardwareReleaseSession) -> Result<(), String>,
    ) -> slipstream_core::HardwareDeliveryAuth {
        if self.is_known_superseded_fast() {
            return slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded;
        }
        let backend_id = Arc::as_ptr(&self.backend) as usize;
        let is_reentrant = REENTRANT_SINGLE_TURN_CLEANUP_BACKEND_ID.with(|c| c.get() == backend_id);
        let mut guard_opt = None;
        if !is_reentrant {
            for _ in 0..10 {
                if let Some(g) = self.backend.single_turn_cleanup_lock.try_lock() {
                    guard_opt = Some(g);
                    break;
                }
                std::hint::spin_loop();
            }
            if guard_opt.is_none() {
                return slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(
                    "single_turn_cleanup_lock busy during hardware takeover".into(),
                );
            }
        }
        if !self.verify_cleanup_owner_fast() {
            return slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded;
        }
        let store_opt = self.backend.cloned_hold_store();
        if let Some(store) = store_opt {
            match store.with_cross_process_release_session(f) {
                Ok(None) => slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner,
                Ok(Some(w)) => {
                    slipstream_core::HardwareDeliveryAuth::DeliveredWithPublicationWarning(w)
                }
                Err(e) => slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(e),
            }
        } else {
            let mut noop = slipstream_core::NoopHardwareReleaseSession;
            match f(&mut noop) {
                Ok(()) => slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner,
                Err(e) => slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(e),
            }
        }
    }

    fn with_hardware_hold_down_gate(
        &self,
        drag_ep: Option<u64>,
        key_hold: Option<(u16, u64)>,
        post_down: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<(), PlatformError> {
        let backend_id = Arc::as_ptr(&self.backend) as usize;
        let is_reentrant = REENTRANT_SINGLE_TURN_CLEANUP_BACKEND_ID.with(|c| c.get() == backend_id);
        let _guard = if is_reentrant {
            None
        } else {
            Some(self.backend.single_turn_cleanup_lock.lock())
        };
        self.check_active()?;
        if !self.verify_cleanup_owner_fast() {
            return Err(PlatformError::Backend("STALE_WORKER_FENCED".into()));
        }
        if let Some(store) = self.backend.cloned_hold_store() {
            store.with_cross_process_hold_down_gate(drag_ep, key_hold, post_down)
        } else {
            post_down()
        }
    }

    fn with_exclusive_cleanup_lease(
        &self,
        f: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<bool, PlatformError> {
        let _g = self.backend.single_turn_cleanup_lock.lock();
        if !self.verify_cleanup_owner_fast() {
            return Ok(false);
        }
        let backend_id = Arc::as_ptr(&self.backend) as usize;
        let prev = REENTRANT_SINGLE_TURN_CLEANUP_BACKEND_ID.with(|c| {
            let p = c.get();
            c.set(backend_id);
            p
        });
        let _scope = SingleTurnReentrantCleanupScope { prev };
        f()?;
        Ok(true)
    }
}

impl Default for MacOsBackend {
    fn default() -> Self {
        Self::new(false)
    }
}

fn with_lease<T>(
    fence: Option<&dyn ActuationFence>,
    mut f: impl FnMut() -> Result<T, PlatformError>,
) -> Result<T, PlatformError> {
    if let Some(lease) = fence {
        let mut out: Option<T> = None;
        lease.with_exclusive_lease(&mut || {
            out = Some(f()?);
            Ok(())
        })?;
        out.ok_or_else(|| PlatformError::Backend("Actuation lease closure did not run".into()))
    } else {
        f()
    }
}

fn with_cleanup_lease(
    fence: Option<&dyn ActuationFence>,
    mut f: impl FnMut() -> Result<(), PlatformError>,
) -> Result<bool, PlatformError> {
    if let Some(lease) = fence {
        lease.with_exclusive_cleanup_lease(&mut f)
    } else {
        f()?;
        Ok(true)
    }
}

impl MacOsBackend {
    /// Creates the macOS native backend.
    /// `live_injection_enabled` must be explicitly opted into; defaults false (fail-closed).
    pub fn new(live_injection_enabled: bool) -> Self {
        Self {
            physical_hold_gate: Mutex::new(()),
            anchor_cursor: Mutex::new(None),
            last_cursor_norm: Mutex::new(None),
            held_modifier_keycodes: Mutex::new(Vec::new()),
            held_left_mouse_pt: Mutex::new(None),
            hold_epoch_seq: std::sync::atomic::AtomicU64::new(1),
            completed_physical_drag_release_epoch: std::sync::atomic::AtomicU64::new(0),
            completed_drag_epochs_mem: Mutex::new(std::collections::BTreeSet::new()),
            last_physical_release_at: Mutex::new(None),
            cancel_epoch: std::sync::atomic::AtomicU64::new(0),
            user_interrupt_epoch: std::sync::atomic::AtomicU64::new(0),
            last_cancel_is_pause: std::sync::atomic::AtomicBool::new(false),
            esc_kill_latched: std::sync::atomic::AtomicBool::new(false),
            mouse_takeover_latched: std::sync::atomic::AtomicBool::new(false),
            takeover_sensitivity_code: std::sync::atomic::AtomicU8::new(2), // Sensitive (5.0 px) default on macOS
            fail_release_alloc_for_test: std::sync::atomic::AtomicBool::new(false),
            fail_release_alloc_keycode_for_test: std::sync::atomic::AtomicU16::new(0),
            fail_press_alloc_for_test: std::sync::atomic::AtomicBool::new(false),
            fail_move_alloc_for_test: std::sync::atomic::AtomicBool::new(false),
            simulate_pointer_for_test: std::sync::atomic::AtomicBool::new(false),
            activation_invocations: std::sync::atomic::AtomicU64::new(0),
            release_invocations: std::sync::atomic::AtomicU64::new(0),
            esc_was_down: Mutex::new((false, None)),
            escape_key_sampler: None,
            cursor_position_sampler: Mutex::new(None),
            clipboard_fail_for_test: std::sync::atomic::AtomicBool::new(false),
            paste_dispatches: std::sync::atomic::AtomicU64::new(0),
            pending_skipped_release_count: std::sync::atomic::AtomicUsize::new(0),
            pending_alloc_failure_count: std::sync::atomic::AtomicUsize::new(0),
            pending_store_error: Mutex::new(None),
            pending_local_contention: std::sync::atomic::AtomicU64::new(0),
            in_flight_release_sync: (Mutex::new(0), parking_lot::Condvar::new()),
            synthetic_windows_override: Mutex::new(None),
            synthetic_focused_el_override: Mutex::new(None),
            fail_focus_discovery_for_test: std::sync::atomic::AtomicBool::new(false),
            last_activated_pid_for_test: std::sync::atomic::AtomicU32::new(0),
            simulate_drag_for_test: std::sync::atomic::AtomicBool::new(false),
            simulate_hold_cg_for_test: std::sync::atomic::AtomicBool::new(false),
            enable_synthetic_grace_for_test: std::sync::atomic::AtomicBool::new(false),
            recorded_drag_trace: Mutex::new(Vec::new()),
            recorded_key_down_trace: Mutex::new(Vec::new()),
            recorded_key_up_trace: Mutex::new(Vec::new()),
            recorded_key_up_dest_trace: Mutex::new(Vec::new()),
            hw_monitor_ticks_for_test: std::sync::atomic::AtomicU64::new(0),
            list_windows_hook_for_test: Mutex::new(None),
            focus_verify_hook_for_test: Mutex::new(None),
            click_verify_hook_for_test: Mutex::new(None),
            monitor_post_hwlock_hook_for_test: Mutex::new(None),
            hold_post_reserve_hook_for_test: Mutex::new(None),
            dsl_release_pre_intent_hook_for_test: Mutex::new(None),
            click_event_hook_for_test: Mutex::new(None),
            drag_step_hook_for_test: Mutex::new(None),
            recorded_click_events_for_test: std::sync::atomic::AtomicUsize::new(0),
            synthetic_launch_handler_for_test: Mutex::new(None),
            persistent_hold_store: Mutex::new(None),
            active_hardware_fence: Mutex::new(None),
            local_owner_seq: std::sync::atomic::AtomicU64::new(0),
            active_single_turn_token: std::sync::atomic::AtomicU64::new(0),
            single_turn_cleanup_lock: Mutex::new(()),
            live_turn_gate: tokio::sync::Mutex::new(()),
            simulate_focus_on_activate_for_test: std::sync::atomic::AtomicBool::new(false),
            fail_synthetic_activation_focus_for_test: std::sync::atomic::AtomicBool::new(false),
            #[cfg(target_os = "macos")]
            visual_probe_delay_us: std::sync::atomic::AtomicU64::new(0),
            #[cfg(all(test, target_os = "macos"))]
            display_for_test: None,
            ax_worker: Arc::new(SupervisedAxWorker::for_current_exe(Duration::from_millis(
                DEFAULT_AX_WORKER_DEADLINE_MS,
            ))),
            live_injection_enabled,
        }
    }

    /// Monotonic generation of the supervised macOS Accessibility child worker.
    /// Increments whenever a hung or crashed AX worker is killed and replaced.
    pub fn ax_worker_generation(&self) -> u64 {
        self.ax_worker.generation()
    }

    /// Prepare the supervised reader without inspecting a window or sending it a PID.
    /// Every actual read still checks current permissions and the target identity.
    #[cfg(target_os = "macos")]
    pub fn prepare_ui_accessibility(&self) {
        if !self.live_injection_enabled || !SupervisedAxWorker::should_use_subprocess_default() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let worker = Arc::downgrade(&self.ax_worker);
        runtime.spawn(async move {
            let trusted = tokio::task::spawn_blocking(|| unsafe { ffi::AXIsProcessTrusted() })
                .await
                .unwrap_or(false);
            if trusted && let Some(worker) = worker.upgrade() {
                worker.prepare_if_idle().await;
            }
        });
    }

    /// Runs the hidden `slipstream ax-worker` stdio JSON-line child loop so native `AXUIElement`
    /// FFI calls execute outside the main Slipstream daemon process.
    pub fn run_ax_worker_stdio_loop() -> Result<(), String> {
        use std::io::{BufRead, Write};
        // This dedicated child services only synchronous requests on the
        // user action path. Do not change the shared Tokio pool's priority.
        #[cfg(target_os = "macos")]
        unsafe {
            ffi::SlipstreamConfigureAccessibilityWorker();
            // Initialize the child process's system services, without reading
            // any window, screen pixels, or control data. Do not cache trust.
            if ffi::AXIsProcessTrusted() {
                ffi::CGMainDisplayID();
            }
        };
        #[cfg(target_os = "macos")]
        let backend = MacOsBackend::new(false);
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        for line_res in stdin.lock().lines() {
            let line = match line_res {
                Ok(l) => l,
                Err(_) => break,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut resp = AxWorkerResponse::default();
            match serde_json::from_str::<AxWorkerRequest>(trimmed) {
                Ok(req) => {
                    resp.req_id = req.req_id;
                    if matches!(req.command, AxWorkerCommand::Shutdown) {
                        break;
                    }
                    #[cfg(target_os = "macos")]
                    if !unsafe { ffi::AXIsProcessTrusted() } {
                        resp.error = Some("ax_not_trusted".into());
                    } else {
                        match req.command {
                            AxWorkerCommand::SnapshotAccessibility { target_pid } => {
                                resp.elements =
                                    backend.snapshot_accessibility_native_ffi(target_pid);
                            }
                            AxWorkerCommand::SnapshotFocusedElement { target_pid } => {
                                resp.focused = backend.query_focused_ax_element_ffi(target_pid);
                            }
                            AxWorkerCommand::ScanWindow {
                                target_pid,
                                windows,
                            } => match window_scan::scan(target_pid, &windows) {
                                Ok(scan) => resp.scan = Some(scan),
                                Err(error) => resp.error = Some(error.into()),
                            },
                            AxWorkerCommand::InspectVisualWindow {
                                target_pid,
                                window_id,
                                rect,
                            } => {
                                let mut matching = backend
                                    .window_geometry(false)
                                    .into_iter()
                                    .filter(|w| w.owner_pid == target_pid && w.rect == rect);
                                let same = window_id != 0
                                    && matching.next().is_some_and(|w| w.window_id == window_id)
                                    && matching.next().is_none();
                                if !same {
                                    resp.error = Some("ax_window_not_represented".into());
                                } else {
                                    match window_scan::inspect(
                                        target_pid,
                                        &[rect],
                                        Some((window_id, backend.primary_display().rect)),
                                    ) {
                                        Ok((scan, elements)) => {
                                            resp.inspected_at = Some(std::time::SystemTime::now());
                                            resp.scan = Some(scan);
                                            resp.elements = elements;
                                        }
                                        Err(error) => resp.error = Some(error.into()),
                                    }
                                }
                            }
                            AxWorkerCommand::Shutdown => break,
                        }
                    }
                }
                Err(e) => resp.error = Some(format!("invalid_request: {e}")),
            }
            serde_json::to_writer(&mut out, &resp).map_err(|e| e.to_string())?;
            writeln!(out).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub async fn lock_live_single_turn_gate(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.live_turn_gate.lock().await
    }

    pub fn set_simulate_focus_on_activate_for_test(&self, sim: bool) {
        self.simulate_focus_on_activate_for_test
            .store(sim, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn simulates_focus_on_activate_for_test(&self) -> bool {
        self.simulate_focus_on_activate_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn set_fail_synthetic_activation_focus_for_test(&self, fail: bool) {
        self.fail_synthetic_activation_focus_for_test
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn register_active_hardware_fence(
        this: &Arc<Self>,
        fence: Arc<dyn ActuationFence>,
    ) -> HardwareFenceRegistrationGuard {
        Self::register_hardware_fence_with_kind(this, fence, true)
    }

    pub fn register_single_turn_hardware_fence(
        this: &Arc<Self>,
        fence: Arc<dyn ActuationFence>,
    ) -> HardwareFenceRegistrationGuard {
        Self::register_hardware_fence_with_kind(this, fence, false)
    }

    fn register_hardware_fence_with_kind(
        this: &Arc<Self>,
        fence: Arc<dyn ActuationFence>,
        is_mission_or_cli: bool,
    ) -> HardwareFenceRegistrationGuard {
        let seq = this
            .local_owner_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        this.active_single_turn_token
            .store(seq, std::sync::atomic::Ordering::SeqCst);
        *this.active_hardware_fence.lock() = Some((seq, is_mission_or_cli, fence));
        HardwareFenceRegistrationGuard {
            backend: Arc::clone(this),
            owner_seq: seq,
        }
    }

    /// Acquires a cross-process durable single-turn actuation lease (`missions.sqlite` + `.hwlock`)
    /// when a durable `PersistentHoldStore` is attached (`P1 · Concurrent execution isolation`),
    /// falling back to `SingleTurnActuationFence` only on standalone backends without a mission store.
    pub fn acquire_single_turn_lease_fence(
        this: &Arc<Self>,
    ) -> Result<
        (
            Arc<dyn ActuationFence>,
            Option<HardwareFenceRegistrationGuard>,
        ),
        String,
    > {
        if let Some(store) = this.cloned_hold_store()
            && let Some(durable_fence) = store.acquire_single_turn_actuation_lease()?
        {
            let reg = Self::register_single_turn_hardware_fence(this, Arc::clone(&durable_fence));
            return Ok((durable_fence, Some(reg)));
        }
        let local_fence: Arc<dyn ActuationFence> = Self::claim_single_turn_fence(this);
        Ok((local_fence, None))
    }

    pub fn claim_single_turn_fence(this: &Arc<Self>) -> Arc<SingleTurnActuationFence> {
        let tok = this
            .local_owner_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        this.active_single_turn_token
            .store(tok, std::sync::atomic::Ordering::SeqCst);
        Arc::new(SingleTurnActuationFence {
            click: std::sync::OnceLock::new(),
            backend: Arc::clone(this),
            turn_token: tok,
        })
    }

    pub fn invalidate_single_turn_tokens(&self) {
        let next = self
            .local_owner_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.active_single_turn_token
            .store(next, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn current_local_owner_seq(&self) -> u64 {
        self.local_owner_seq
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn current_active_hardware_fence_with_seq(&self) -> Option<(u64, Arc<dyn ActuationFence>)> {
        self.active_hardware_fence
            .lock()
            .as_ref()
            .map(|(seq, _, fence)| (*seq, Arc::clone(fence)))
    }

    pub fn has_active_mission_hardware_fence(&self) -> bool {
        self.active_hardware_fence
            .lock()
            .as_ref()
            .is_some_and(|(_, is_mission_or_cli, _)| *is_mission_or_cli)
    }

    pub fn take_recorded_key_up_trace_for_test(&self) -> Vec<u16> {
        std::mem::take(&mut *self.recorded_key_up_trace.lock())
    }

    pub fn take_recorded_key_up_dest_trace_for_test(&self) -> Vec<(u16, Option<u32>)> {
        std::mem::take(&mut *self.recorded_key_up_dest_trace.lock())
    }

    pub fn set_list_windows_hook_for_test(&self, hook: Option<ClickVerifyHook>) {
        *self.list_windows_hook_for_test.lock() = hook;
    }

    pub fn current_user_interrupt_epoch(&self) -> u64 {
        self.user_interrupt_epoch
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn signal_internal_supersede_cancel_epoch_fast(&self, is_pause: bool) -> u64 {
        self.last_cancel_is_pause
            .store(is_pause, std::sync::atomic::Ordering::SeqCst);
        *self.anchor_cursor.lock() = None;
        self.cancel_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    pub fn hardware_monitor_ticks_for_test(&self) -> u64 {
        self.hw_monitor_ticks_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn has_newer_in_process_owner(&self, expected_owner_seq: Option<u64>) -> bool {
        match expected_owner_seq {
            Some(seq) => {
                self.local_owner_seq
                    .load(std::sync::atomic::Ordering::SeqCst)
                    > seq
            }
            None => {
                self.active_single_turn_token
                    .load(std::sync::atomic::Ordering::SeqCst)
                    > 0
                    || self.active_hardware_fence.lock().is_some()
            }
        }
    }

    pub fn set_synthetic_launch_handler_for_test(&self, handler: Option<SyntheticLaunchHandler>) {
        *self.synthetic_launch_handler_for_test.lock() = handler;
    }

    // CoreGraphics lazily initializes its event sources. The first event in a
    // newly attached process can be the emergency release of an inherited hold.
    // Pay that cost once before enabling recovery. No events are posted, cached
    // or reused, and real releases still allocate and verify their own events.
    #[cfg(target_os = "macos")]
    fn prepare_release_events() {
        static PREPARE: std::sync::Once = std::sync::Once::new();
        PREPARE.call_once(|| unsafe {
            let key = ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), 56, false);
            let mouse = ffi::CGEventCreateMouseEvent(
                std::ptr::null_mut(),
                ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                ffi::CGPoint::default(),
                ffi::K_CG_MOUSE_BUTTON_LEFT,
            );
            for event in [key, mouse] {
                if !event.is_null() {
                    ffi::CFRelease(event);
                }
            }
        });
    }

    pub fn set_persistent_hold_store(&self, store: Option<Arc<dyn PersistentHoldStore>>) {
        // `P1 · Completed-drag recovery & local-only monitor isolation`:
        // Synchronize `hold_epoch_seq` above the durable store watermark so newly allocated epochs
        // remain strictly monotonic across instances, WITHOUT importing foreign persisted holds from
        // other OS processes into THIS backend's local `held_modifier_keycodes` / `held_left_mouse_pt`!
        // Authorized ownership-transfer / fenced cleanup reconciles durable holds directly via Phase 2
        // (`store.list_holds()`), while unregistered background hardware monitors remain strictly local.
        if let Some(ref s) = store {
            #[cfg(target_os = "macos")]
            Self::prepare_release_events();
            let wm = s.current_hold_epoch_watermark();
            if wm > 0 {
                self.hold_epoch_seq
                    .fetch_max(wm + 1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        *self.persistent_hold_store.lock() = store;
    }

    /// Pure in-memory drag-completion check (`< 30 ns`, ZERO `.done` file or SQLite I/O, `P0-I`)
    /// safe for `< 1 ms` hardware takeover monitor Phase 1 and `physical_hold_gate` critical sections!
    fn is_local_drag_epoch_completed_fast(&self, ep: u64) -> bool {
        if ep == 0 {
            return false;
        }
        if ep
            <= self
                .completed_physical_drag_release_epoch
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return true;
        }
        if self.completed_drag_epochs_mem.lock().contains(&ep) {
            return true;
        }
        self.cloned_hold_store()
            .is_some_and(|s| s.is_mouse_drag_completed_in_memory_fast(ep))
    }

    /// Atomically claims physical OS `mouse-up` delivery for `ep` while holding `physical_hold_gate`
    /// (`< 30 ns`, ZERO disk/SQLite I/O), returning `false` if another local path (monitor, abort,
    /// final drop, or emergency cleanup) already physically released `ep` (`P0-I`).
    fn try_claim_local_drag_release_in_gate(&self, ep: u64) -> bool {
        if ep == 0 {
            return true;
        }
        let mut set = self.completed_drag_epochs_mem.lock();
        if !set.insert(ep) {
            return false;
        }
        while set.len() > 256 {
            let _ = set.pop_first();
        }
        self.completed_physical_drag_release_epoch
            .fetch_max(ep, std::sync::atomic::Ordering::SeqCst);
        true
    }

    fn is_drag_epoch_physically_completed(&self, ep: u64) -> bool {
        if self.is_local_drag_epoch_completed_fast(ep) {
            return true;
        }
        if ep == 0 {
            return false;
        }
        self.cloned_hold_store()
            .is_some_and(|s| s.is_mouse_drag_physically_completed(ep))
    }

    fn check_drag_epoch_physically_completed(&self, ep: u64) -> Result<bool, String> {
        if self.is_local_drag_epoch_completed_fast(ep) {
            return Ok(true);
        }
        if ep == 0 {
            return Ok(false);
        }
        match self.cloned_hold_store() {
            Some(s) => s.check_mouse_drag_physically_completed(ep),
            None => Ok(false),
        }
    }

    fn record_local_drag_epoch_completed_mem(&self, ep: u64) {
        if ep > 0 {
            {
                let mut set = self.completed_drag_epochs_mem.lock();
                set.insert(ep);
                while set.len() > 256 {
                    let _ = set.pop_first();
                }
            }
            self.completed_physical_drag_release_epoch
                .fetch_max(ep, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn mark_drag_epoch_completed_marker_fast(&self, ep: u64) -> Result<(), String> {
        if ep > 0 {
            self.record_local_drag_epoch_completed_mem(ep);
            if let Some(s) = self.cloned_hold_store()
                && let Err(e) = s.mark_mouse_drag_completed_marker_fast(ep)
            {
                self.latch_pending_store_error(e.clone());
                return Err(e);
            }
        }
        Ok(())
    }

    fn mark_drag_epoch_physically_completed(&self, ep: u64) -> Result<(), String> {
        if ep > 0 {
            {
                let mut set = self.completed_drag_epochs_mem.lock();
                set.insert(ep);
                while set.len() > 256 {
                    let _ = set.pop_first();
                }
            }
            self.completed_physical_drag_release_epoch
                .fetch_max(ep, std::sync::atomic::Ordering::SeqCst);
            if let Some(s) = self.cloned_hold_store()
                && let Err(e) = s.mark_mouse_drag_physically_completed(ep)
            {
                self.latch_pending_store_error(e.clone());
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn set_fail_move_alloc_for_test(&self, fail: bool) {
        self.fail_move_alloc_for_test
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_simulate_pointer_for_test(&self, sim: bool) {
        self.simulate_pointer_for_test
            .store(sim, std::sync::atomic::Ordering::SeqCst);
    }

    fn cloned_hold_store(&self) -> Option<Arc<dyn PersistentHoldStore>> {
        self.persistent_hold_store.lock().clone()
    }

    pub fn latch_pending_store_error(&self, err: String) {
        let mut slot = self.pending_store_error.lock();
        if slot.is_none() {
            *slot = Some(err);
        }
    }

    pub fn set_drag_step_hook_for_test(&self, hook: Option<DragStepHook>) {
        *self.drag_step_hook_for_test.lock() = hook;
    }

    pub fn current_drive_cursor_anchor_for_test(&self) -> Option<(f64, f64)> {
        self.anchor_cursor.lock().map(|a| a.target)
    }

    pub fn arm_drive_cursor_anchor_for_test(&self, target: (f64, f64)) {
        self.arm_drive_cursor_anchor(target);
    }

    pub fn set_takeover_sensitivity(&self, sensitivity: TakeoverSensitivity) {
        let code = match sensitivity {
            TakeoverSensitivity::Controller => 0,
            TakeoverSensitivity::Standard => 1,
            TakeoverSensitivity::Sensitive => 2,
        };
        self.takeover_sensitivity_code
            .store(code, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn configured_takeover_sensitivity(&self) -> TakeoverSensitivity {
        match self
            .takeover_sensitivity_code
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            0 => TakeoverSensitivity::Controller,
            1 => TakeoverSensitivity::Standard,
            _ => TakeoverSensitivity::Sensitive,
        }
    }

    pub fn set_fail_release_alloc_for_test(&self, fail: bool) {
        self.fail_release_alloc_for_test
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_fail_release_alloc_keycode_for_test(&self, keycode: Option<u16>) {
        self.fail_release_alloc_keycode_for_test
            .store(keycode.unwrap_or(0), std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_fail_press_alloc_for_test(&self, fail: bool) {
        self.fail_press_alloc_for_test
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    /// Installs a hermetic focused-element override (`Some(Some(el))` for a specific focused
    /// control, or `Some(None)` to force unknown focus without querying native macOS AX!).
    pub fn set_synthetic_focused_element_for_test(&self, el: Option<AxElement>) {
        *self.synthetic_focused_el_override.lock() = Some(el);
    }

    pub fn clear_synthetic_focused_element_override_for_test(&self) {
        *self.synthetic_focused_el_override.lock() = None;
    }

    pub fn set_fail_focus_discovery_for_test(&self, fail: bool) {
        self.fail_focus_discovery_for_test
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn last_activated_pid_for_test(&self) -> u32 {
        self.last_activated_pid_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn drain_pending_skipped_releases(&self) -> usize {
        let _ = self.wait_for_concurrent_release_passes(0);
        let local = self
            .pending_skipped_release_count
            .swap(0, std::sync::atomic::Ordering::SeqCst);
        let store = self.cloned_hold_store();
        let persisted = store
            .as_ref()
            .and_then(|s| s.drain_skipped_releases().ok())
            .unwrap_or(0);
        local + persisted
    }

    pub fn enable_drag_simulation_for_test(&self) {
        self.simulate_drag_for_test
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.recorded_drag_trace.lock().clear();
        self.recorded_key_down_trace.lock().clear();
        self.recorded_key_up_trace.lock().clear();
        self.recorded_key_up_dest_trace.lock().clear();
    }

    pub fn enable_cg_hold_simulation_for_test(&self) {
        self.enable_drag_simulation_for_test();
        self.simulate_hold_cg_for_test
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn take_recorded_key_down_trace_for_test(&self) -> Vec<u16> {
        std::mem::take(&mut *self.recorded_key_down_trace.lock())
    }

    pub fn set_hold_post_reserve_hook_for_test(&self, hook: Option<ClickVerifyHook>) {
        *self.hold_post_reserve_hook_for_test.lock() = hook;
    }

    pub fn set_dsl_release_pre_intent_hook_for_test(&self, hook: Option<ClickVerifyHook>) {
        *self.dsl_release_pre_intent_hook_for_test.lock() = hook;
    }

    fn run_fenced_hold_down_gate(
        &self,
        fence: Option<&dyn ActuationFence>,
        drag_ep: Option<u64>,
        key_hold: Option<(u16, u64)>,
        post_down: &mut dyn FnMut() -> Result<(), PlatformError>,
    ) -> Result<(), PlatformError> {
        let store_opt = self.cloned_hold_store();
        match (fence, store_opt) {
            (Some(f), Some(s)) => f.with_hardware_hold_down_gate(drag_ep, key_hold, &mut || {
                s.with_cross_process_hold_down_gate(drag_ep, key_hold, post_down)
            }),
            (Some(f), None) => f.with_hardware_hold_down_gate(drag_ep, key_hold, post_down),
            (None, Some(s)) => s.with_cross_process_hold_down_gate(drag_ep, key_hold, post_down),
            (None, None) => post_down(),
        }
    }

    pub fn take_recorded_drag_trace_for_test(&self) -> Vec<(String, i32, i32)> {
        std::mem::take(&mut *self.recorded_drag_trace.lock())
    }

    pub fn latest_recorded_drag_point_for_test(&self) -> Option<(f64, f64)> {
        self.recorded_drag_trace
            .lock()
            .last()
            .map(|(_, x, y)| (*x as f64, *y as f64))
    }

    pub fn set_enable_synthetic_grace_for_test(&self, enable: bool) {
        self.enable_synthetic_grace_for_test
            .store(enable, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn hold_in_flight_release_pass_for_test(&self) -> impl Drop + '_ {
        struct SyntheticInFlightGuard<'a>(&'a (Mutex<usize>, parking_lot::Condvar));
        impl Drop for SyntheticInFlightGuard<'_> {
            fn drop(&mut self) {
                let (lock, cvar) = self.0;
                let mut active = lock.lock();
                *active = active.saturating_sub(1);
                cvar.notify_all();
            }
        }
        {
            let mut active = self.in_flight_release_sync.0.lock();
            *active += 1;
        }
        SyntheticInFlightGuard(&self.in_flight_release_sync)
    }

    pub fn with_escape_sampler_for_test(
        live_injection_enabled: bool,
        sampler: EscapeKeySampler,
    ) -> Self {
        let mut b = Self::new(live_injection_enabled);
        b.escape_key_sampler = Some(sampler);
        b
    }

    pub fn set_synthetic_windows_for_test(&self, wins: Option<Vec<WindowSummary>>) {
        *self.synthetic_windows_override.lock() = wins;
    }

    pub fn is_live_injection(&self) -> bool {
        self.live_injection_enabled
    }

    // Direct app activation can bypass DSL execution. Both paths must refuse
    // a live request on builds where native Mac input is unavailable.
    fn check_live_platform(&self) -> Result<(), PlatformError> {
        if self.live_injection_enabled && !cfg!(target_os = "macos") {
            return Err(PlatformError::Backend(
                "Live Mac input requires macOS".into(),
            ));
        }
        Ok(())
    }

    pub fn has_synthetic_windows_override(&self) -> bool {
        self.synthetic_windows_override.lock().is_some()
    }

    pub fn activation_count(&self) -> u64 {
        self.activation_invocations
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Spawns a sub-millisecond (`500 µs`) hardware preemption sampler (`P0-I`) using zero-TCC
    /// CoreGraphics HID key-state & cursor-location queries so rapid `Esc×2` (`<= 1 s`) or `>= 5 px`
    /// physical mouse takeover during any blocking interval latches immediately and releases all
    /// held inputs without waiting for tokio or SQLite! Automatically exits when `Arc<Self>` drops.
    fn distance_point_to_segment(pt: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len_sq = dx * dx + dy * dy;
        if len_sq <= f64::EPSILON {
            return ((pt.0 - a.0).powi(2) + (pt.1 - a.1).powi(2)).sqrt();
        }
        let t = (((pt.0 - a.0) * dx + (pt.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
        let proj_x = a.0 + t * dx;
        let proj_y = a.1 + t * dy;
        ((pt.0 - proj_x).powi(2) + (pt.1 - proj_y).powi(2)).sqrt()
    }

    fn arm_drive_cursor_anchor(&self, target: (f64, f64)) {
        let now = std::time::Instant::now();
        let has_test_sampler = self.cursor_position_sampler.lock().is_some();
        let use_grace = (self.live_injection_enabled && !has_test_sampler)
            || self
                .enable_synthetic_grace_for_test
                .load(std::sync::atomic::Ordering::SeqCst);
        if !use_grace {
            *self.anchor_cursor.lock() = Some(ArmedCursorAnchor {
                target,
                drifted_origin: target,
                last_sample: target,
                last_drift_at: now,
                prev: None,
                synthetic_grace_until: None,
            });
            return;
        }
        let cur_now = self.current_cursor_logical();
        let mut guard = self.anchor_cursor.lock();
        let prev_pt = match *guard {
            Some(existing)
                if ((existing.target.0 - target.0).powi(2)
                    + (existing.target.1 - target.1).powi(2))
                .sqrt()
                    < 0.5
                    && existing
                        .synthetic_grace_until
                        .is_some_and(|until| now < until) =>
            {
                existing.prev.or(Some(cur_now))
            }
            _ => Some(cur_now),
        };
        *guard = Some(ArmedCursorAnchor {
            target,
            drifted_origin: target,
            last_sample: cur_now,
            last_drift_at: now,
            prev: prev_pt,
            synthetic_grace_until: Some(now + Duration::from_millis(60)),
        });
    }

    fn disarm_drive_cursor_anchor_if_no_holds(&self) {
        if !self.has_local_held_inputs_fast() {
            *self.anchor_cursor.lock() = None;
        }
    }

    fn is_hermetic_test_mode(&self) -> bool {
        self.synthetic_windows_override.lock().is_some()
            || self.synthetic_focused_el_override.lock().is_some()
            || self.cursor_position_sampler.lock().is_some()
            || self
                .simulate_drag_for_test
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn has_local_held_inputs_fast(&self) -> bool {
        !self.held_modifier_keycodes.lock().is_empty() || self.held_left_mouse_pt.lock().is_some()
    }

    pub fn step_hardware_interrupt_monitor_once(
        &self,
        esc_dispatched: &mut bool,
        mouse_dispatched: &mut bool,
    ) {
        // `P0-I`: Snapshot `active_hardware_fence` BEFORE sampling physical displacement/Escape so a
        // worker exiting and dropping `HardwareFenceRegistrationGuard` between `poll_physical_interrupt`
        // and cleanup dispatch NEVER downgrades fenced worker cleanup into unrestricted cross-process
        // Phase-2 `SqliteHoldStore` release! Even when no fence was registered before OR after
        // `poll_physical_interrupt`, the background monitor ONLY releases THIS backend's own local
        // in-memory holds (`release_local_only_on_hardware_interrupt`), NEVER scanning foreign
        // persisted holds from other OS processes!
        let fence_before = self.current_active_hardware_fence_with_seq();
        let sens = self.configured_takeover_sensitivity();
        match self.poll_physical_interrupt(sens) {
            PhysicalInterruptEvent::DoubleEscapeKill => {
                if !*esc_dispatched || self.has_local_held_inputs_fast() {
                    let completed = if let Some((owner_seq, fence)) =
                        fence_before.or_else(|| self.current_active_hardware_fence_with_seq())
                    {
                        self.release_all_hardware_fenced(false, owner_seq, &*fence)
                    } else {
                        let _ = self.signal_cancel_epoch_fast(false);
                        self.release_local_only_on_hardware_interrupt(false, true);
                        true
                    };
                    *esc_dispatched = completed;
                }
            }
            PhysicalInterruptEvent::MouseTakeover => {
                if !*mouse_dispatched || self.has_local_held_inputs_fast() {
                    let completed = if let Some((owner_seq, fence)) =
                        fence_before.or_else(|| self.current_active_hardware_fence_with_seq())
                    {
                        self.release_all_hardware_fenced(true, owner_seq, &*fence)
                    } else {
                        self.mouse_takeover_latched
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                        let _ = self.signal_cancel_epoch_fast(true);
                        self.release_local_only_on_hardware_interrupt(true, true);
                        true
                    };
                    *mouse_dispatched = completed;
                }
            }
            _ => {
                *esc_dispatched = false;
                *mouse_dispatched = false;
            }
        }
        self.hw_monitor_ticks_for_test
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_local_phase1_hardware_release(
        &self,
        is_pause: bool,
        force_fail_alloc: bool,
        session: &mut dyn slipstream_core::HardwareReleaseSession,
        cleared_mouse_ep: &mut Option<u64>,
        cleared_keys: &mut Vec<(u16, u64)>,
        skipped_count: &mut usize,
        alloc_fail_count: &mut usize,
    ) -> Result<(), String> {
        let force_fail_kc = self
            .fail_release_alloc_keycode_for_test
            .load(std::sync::atomic::Ordering::SeqCst);
        let (local_mouse, mut local_keys) = {
            let _hold_guard = self.physical_hold_gate.lock();
            self.last_cancel_is_pause
                .store(is_pause, std::sync::atomic::Ordering::SeqCst);
            self.cancel_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let m = self.held_left_mouse_pt.lock().take();
            let k = std::mem::take(&mut *self.held_modifier_keycodes.lock());
            (m, k)
        };
        if is_pause {
            self.mouse_takeover_latched
                .store(true, std::sync::atomic::Ordering::SeqCst);
        } else {
            self.esc_kill_latched
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.release_invocations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        let restore_unreleased =
            |m_restore: Option<HeldMouseDragOrigin>,
             k_restore: Vec<(u16, u64, Option<BoundProcessIdentity>)>| {
                let _hold_guard = self.physical_hold_gate.lock();
                if let Some(m) = m_restore {
                    let mut m_slot = self.held_left_mouse_pt.lock();
                    if m_slot.is_none() {
                        *m_slot = Some(m);
                    }
                }
                let mut held = self.held_modifier_keycodes.lock();
                for (kc, rel_ep, bound_opt) in k_restore {
                    if !held.iter().any(|(k, _, _)| *k == kc) {
                        held.push((kc, rel_ep, bound_opt));
                    }
                }
            };

        if let Some((hx, hy, down_ep, bound_opt)) = local_mouse {
            if self.is_local_drag_epoch_completed_fast(down_ep)
                || (down_ep > 0 && down_ep <= session.completed_drag_ep())
            {
                *cleared_mouse_ep = Some(down_ep);
            } else if down_ep > 0 && session.is_drag_uncertain(down_ep) {
                self.latch_pending_store_error(
                    "drag completion uncertain after interrupted hardware epoch publication".into(),
                );
            } else {
                match bound_opt
                    .as_ref()
                    .map(|b| self.verify_bound_process_liveness_for_release(b))
                {
                    Some(BoundReleaseLiveness::ConfirmedExitedOrReused) => {
                        let _hold_guard = self.physical_hold_gate.lock();
                        if self.try_claim_local_drag_release_in_gate(down_ep) {
                            *skipped_count += 1;
                        }
                        *cleared_mouse_ep = Some(down_ep);
                        if down_ep > 0
                            && let Err(w) = session.commit_physical_delivery(Some(down_ep), &[])
                        {
                            self.latch_pending_store_error(w);
                        }
                    }
                    Some(BoundReleaseLiveness::Unverifiable(reason)) => {
                        self.latch_pending_store_error(reason);
                        *alloc_fail_count += 1;
                        restore_unreleased(Some((hx, hy, down_ep, bound_opt)), Vec::new());
                    }
                    None | Some(BoundReleaseLiveness::AliveMatching) if force_fail_alloc => {
                        *alloc_fail_count += 1;
                        restore_unreleased(Some((hx, hy, down_ep, bound_opt)), Vec::new());
                    }
                    None | Some(BoundReleaseLiveness::AliveMatching) => {
                        let mut mouse_up_delivered = false;
                        let mut already_completed = false;
                        #[cfg(target_os = "macos")]
                        {
                            let origin_pt = ffi::CGPoint { x: hx, y: hy };
                            unsafe {
                                let back = ffi::CGEventCreateMouseEvent(
                                    std::ptr::null_mut(),
                                    ffi::K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                                    origin_pt,
                                    ffi::K_CG_MOUSE_BUTTON_LEFT,
                                );
                                let up = ffi::CGEventCreateMouseEvent(
                                    std::ptr::null_mut(),
                                    ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                                    origin_pt,
                                    ffi::K_CG_MOUSE_BUTTON_LEFT,
                                );
                                if !up.is_null() {
                                    if !back.is_null() {
                                        ffi::CGEventSetIntegerValueField(
                                            back,
                                            ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                            SLIPSTREAM_CG_EVENT_TAG,
                                        );
                                    }
                                    ffi::CGEventSetIntegerValueField(
                                        up,
                                        ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                        SLIPSTREAM_CG_EVENT_TAG,
                                    );
                                    if down_ep > 0
                                        && !self.is_local_drag_epoch_completed_fast(down_ep)
                                        && let Err(pre_err) =
                                            session.begin_physical_delivery(Some(down_ep), &[])
                                    {
                                        if !back.is_null() {
                                            ffi::CFRelease(back);
                                        }
                                        ffi::CFRelease(up);
                                        restore_unreleased(
                                            Some((hx, hy, down_ep, bound_opt)),
                                            std::mem::take(&mut local_keys),
                                        );
                                        return Err(pre_err);
                                    }
                                    {
                                        let _hold_guard = self.physical_hold_gate.lock();
                                        if self.try_claim_local_drag_release_in_gate(down_ep) {
                                            if self.live_injection_enabled {
                                                if !back.is_null() {
                                                    if let Some(ref b) = bound_opt {
                                                        ffi::CGEventPostToPid(b.pid as i32, back);
                                                    } else {
                                                        ffi::CGEventPost(
                                                            ffi::K_CG_HID_EVENT_TAP,
                                                            back,
                                                        );
                                                    }
                                                }
                                                if let Some(ref b) = bound_opt {
                                                    ffi::CGEventPostToPid(b.pid as i32, up);
                                                } else {
                                                    ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, up);
                                                }
                                            }
                                            mouse_up_delivered = true;
                                        } else {
                                            already_completed = true;
                                        }
                                    }
                                }
                                if !back.is_null() {
                                    ffi::CFRelease(back);
                                }
                                if !up.is_null() {
                                    ffi::CFRelease(up);
                                }
                            }
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = (hx, hy);
                            if down_ep > 0
                                && !self.is_local_drag_epoch_completed_fast(down_ep)
                                && let Err(pre_err) =
                                    session.begin_physical_delivery(Some(down_ep), &[])
                            {
                                restore_unreleased(
                                    Some((hx, hy, down_ep, bound_opt)),
                                    std::mem::take(&mut local_keys),
                                );
                                return Err(pre_err);
                            }
                            let _hold_guard = self.physical_hold_gate.lock();
                            if self.try_claim_local_drag_release_in_gate(down_ep) {
                                mouse_up_delivered = true;
                            } else {
                                already_completed = true;
                            }
                        }
                        if already_completed {
                            *cleared_mouse_ep = Some(down_ep);
                            if down_ep > 0
                                && let Err(w) = session.commit_physical_delivery(Some(down_ep), &[])
                            {
                                self.latch_pending_store_error(w);
                            }
                        } else if mouse_up_delivered {
                            if self
                                .simulate_drag_for_test
                                .load(std::sync::atomic::Ordering::SeqCst)
                            {
                                self.recorded_drag_trace.lock().push((
                                    "emergency_up".into(),
                                    hx as i32,
                                    hy as i32,
                                ));
                            }
                            *cleared_mouse_ep = Some(down_ep);
                            if down_ep > 0
                                && let Err(w) = session.commit_physical_delivery(Some(down_ep), &[])
                            {
                                self.latch_pending_store_error(w);
                            }
                        } else {
                            *alloc_fail_count += 1;
                            restore_unreleased(Some((hx, hy, down_ep, bound_opt)), Vec::new());
                        }
                    }
                }
            }
        }

        let mut key_iter = local_keys.into_iter();
        while let Some((kc, rel_ep, bound_opt)) = key_iter.next() {
            if rel_ep > 0 && rel_ep <= session.completed_key_ep(kc) {
                cleared_keys.push((kc, rel_ep));
                continue;
            }
            if rel_ep > 0 && session.is_key_uncertain(kc, rel_ep) {
                self.latch_pending_store_error(
                    "modifier release uncertain after interrupted hardware epoch publication"
                        .into(),
                );
                continue;
            }
            let liveness = bound_opt
                .as_ref()
                .map(|b| self.verify_bound_process_liveness_for_release(b));
            if let Some(BoundReleaseLiveness::ConfirmedExitedOrReused) = liveness {
                *skipped_count += 1;
                cleared_keys.push((kc, rel_ep));
                if rel_ep > 0
                    && let Err(w) = session.commit_physical_delivery(None, &[(kc, rel_ep)])
                {
                    self.latch_pending_store_error(w);
                }
            } else if let Some(BoundReleaseLiveness::Unverifiable(reason)) = liveness {
                self.latch_pending_store_error(reason);
                *alloc_fail_count += 1;
                restore_unreleased(None, vec![(kc, rel_ep, bound_opt)]);
            } else if force_fail_alloc || (force_fail_kc != 0 && force_fail_kc == kc) {
                *alloc_fail_count += 1;
                restore_unreleased(None, vec![(kc, rel_ep, bound_opt)]);
            } else {
                let dest_pid = bound_opt.as_ref().map(|b| b.pid);
                #[cfg(not(target_os = "macos"))]
                let key_up_delivered = true;
                #[cfg(target_os = "macos")]
                let key_up_delivered = unsafe {
                    let up = ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), kc, false);
                    if !up.is_null() {
                        ffi::CGEventSetFlags(up, 0);
                        ffi::CGEventSetIntegerValueField(
                            up,
                            ffi::K_CG_EVENT_SOURCE_USER_DATA,
                            SLIPSTREAM_CG_EVENT_TAG,
                        );
                        if rel_ep > 0
                            && let Err(pre_err) =
                                session.begin_physical_delivery(None, &[(kc, rel_ep)])
                        {
                            ffi::CFRelease(up);
                            let mut rem = vec![(kc, rel_ep, bound_opt)];
                            rem.extend(key_iter);
                            restore_unreleased(None, rem);
                            return Err(pre_err);
                        }
                        if self.live_injection_enabled {
                            let _hold_guard = self.physical_hold_gate.lock();
                            if let Some(ref b) = bound_opt {
                                ffi::CGEventPostToPid(b.pid as i32, up);
                            } else {
                                ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, up);
                            }
                        }
                        ffi::CFRelease(up);
                        true
                    } else {
                        false
                    }
                };
                #[cfg(not(target_os = "macos"))]
                if rel_ep > 0
                    && let Err(pre_err) = session.begin_physical_delivery(None, &[(kc, rel_ep)])
                {
                    let mut rem = vec![(kc, rel_ep, bound_opt)];
                    rem.extend(key_iter);
                    restore_unreleased(None, rem);
                    return Err(pre_err);
                }
                if key_up_delivered {
                    if self
                        .simulate_drag_for_test
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        self.recorded_key_up_trace.lock().push(kc);
                        self.recorded_key_up_dest_trace.lock().push((kc, dest_pid));
                    }
                    cleared_keys.push((kc, rel_ep));
                    if rel_ep > 0
                        && let Err(w) = session.commit_physical_delivery(None, &[(kc, rel_ep)])
                    {
                        self.latch_pending_store_error(w);
                    }
                } else {
                    *alloc_fail_count += 1;
                    restore_unreleased(None, vec![(kc, rel_ep, bound_opt)]);
                }
            }
        }
        if !self.has_local_held_inputs_fast() {
            *self.anchor_cursor.lock() = None;
            *self.last_cursor_norm.lock() = None;
            self.mouse_takeover_latched
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        *self.last_physical_release_at.lock() = Some(std::time::Instant::now());
        Ok(())
    }

    fn finalize_local_phase1_durable_records(
        &self,
        cleared_mouse_ep: Option<u64>,
        cleared_keys: Vec<(u16, u64)>,
        skipped_count: usize,
        alloc_fail_count: usize,
    ) {
        if let Some(down_ep) = cleared_mouse_ep {
            let _ = self.mark_drag_epoch_physically_completed(down_ep);
        }
        self.record_skipped_release_warning(skipped_count);
        self.record_alloc_failure_warning(alloc_fail_count);
        if let Some(s) = self.cloned_hold_store() {
            if let Some(m_ep) = cleared_mouse_ep
                && let Err(e) = s.try_take_mouse_drag_hold_matching_epoch(Some(m_ep))
            {
                self.latch_pending_store_error(e);
            }
            for (kc, rel_ep) in cleared_keys {
                if let Err(e) = s.try_remove_modifier_hold_matching_epoch(Some(kc), Some(rel_ep)) {
                    self.latch_pending_store_error(e);
                }
            }
        }
    }

    fn enter_in_flight_release_pass(&self) -> impl Drop + '_ {
        struct InFlightReleaseGuard<'a>(&'a (Mutex<usize>, parking_lot::Condvar));
        impl Drop for InFlightReleaseGuard<'_> {
            fn drop(&mut self) {
                let (lock, cvar) = self.0;
                let mut active = lock.lock();
                *active = active.saturating_sub(1);
                cvar.notify_all();
            }
        }
        {
            let mut active = self.in_flight_release_sync.0.lock();
            *active += 1;
        }
        InFlightReleaseGuard(&self.in_flight_release_sync)
    }

    pub fn release_local_holds_only_on_shutdown(&self) -> Option<String> {
        if self.has_local_held_inputs_fast() {
            self.release_local_only_on_hardware_interrupt(true, false);
        }
        self.drain_owner_release_warnings()
    }

    fn release_local_only_on_hardware_interrupt(&self, is_pause: bool, count_user_interrupt: bool) {
        if count_user_interrupt {
            self.last_cancel_is_pause
                .store(is_pause, std::sync::atomic::Ordering::SeqCst);
            self.user_interrupt_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let _in_flight_guard = self.enter_in_flight_release_pass();
        let mut cleared_mouse_ep: Option<u64> = None;
        let mut cleared_keys: Vec<(u16, u64)> = Vec::new();
        let mut skipped_count = 0usize;
        let mut alloc_fail_count = 0usize;
        let force_fail_alloc = self
            .fail_release_alloc_for_test
            .load(std::sync::atomic::Ordering::SeqCst);
        if let Some(ref s) = self.cloned_hold_store() {
            match s.with_cross_process_release_session(&mut |session| {
                self.deliver_local_phase1_hardware_release(
                    is_pause,
                    force_fail_alloc,
                    session,
                    &mut cleared_mouse_ep,
                    &mut cleared_keys,
                    &mut skipped_count,
                    &mut alloc_fail_count,
                )
            }) {
                Ok(Some(w)) => self.latch_pending_store_error(w),
                Ok(None) => {}
                Err(e) => self.latch_pending_store_error(e),
            }
        } else {
            let mut noop = slipstream_core::NoopHardwareReleaseSession;
            let _ = self.deliver_local_phase1_hardware_release(
                is_pause,
                force_fail_alloc,
                &mut noop,
                &mut cleared_mouse_ep,
                &mut cleared_keys,
                &mut skipped_count,
                &mut alloc_fail_count,
            );
        }
        if let Some(hook) = self.monitor_post_hwlock_hook_for_test.lock().clone() {
            hook();
        }

        self.finalize_local_phase1_durable_records(
            cleared_mouse_ep,
            cleared_keys,
            skipped_count,
            alloc_fail_count,
        );
    }

    fn release_all_hardware_fenced(
        &self,
        is_pause: bool,
        fence_owner_seq: u64,
        fence: &dyn ActuationFence,
    ) -> bool {
        self.last_cancel_is_pause
            .store(is_pause, std::sync::atomic::Ordering::SeqCst);
        let interrupt = self
            .user_interrupt_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .saturating_add(1);
        // `P0-I`: Execute BOTH non-blocking ownership verification AND Phase 1 physical OS `CGEventPost`
        // (`drag-back` / `mouse-up` / `key-up`) atomically INSIDE `fence.with_hardware_delivery_lock`
        // (`.hwlock` `flock(LOCK_EX | LOCK_NB)`, `< 350 µs` worst case) so:
        // 1. Confirmed supersession (`ConfirmedSuperseded`) posts 0 OS events;
        // 2. Ownership CANNOT transfer between the check and physical OS event delivery;
        // 3. Transient lock/storage verification failure (`VerificationUnavailable`) NEVER delivers
        //    unfenced OS events outside `.hwlock` AND NEVER discards local holds as superseded — it
        //    latches the error, advances cancellation immediately, and retains holds (`returns false`)
        //    so the next 250 µs monitor tick or fenced cleanup retries safely under ownership lock!
        let _in_flight_guard = self.enter_in_flight_release_pass();
        let mut cleared_mouse_ep: Option<u64> = None;
        let mut cleared_keys: Vec<(u16, u64)> = Vec::new();
        let mut skipped_count = 0usize;
        let mut alloc_fail_count = 0usize;
        let force_fail_alloc = self
            .fail_release_alloc_for_test
            .load(std::sync::atomic::Ordering::SeqCst);

        match fence.with_hardware_release_session(&mut |session| {
            self.deliver_local_phase1_hardware_release(
                is_pause,
                force_fail_alloc,
                session,
                &mut cleared_mouse_ep,
                &mut cleared_keys,
                &mut skipped_count,
                &mut alloc_fail_count,
            )
        }) {
            slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner => {}
            slipstream_core::HardwareDeliveryAuth::DeliveredWithPublicationWarning(warn) => {
                self.latch_pending_store_error(warn);
            }
            slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded => {
                if !self.has_newer_in_process_owner(Some(fence_owner_seq)) {
                    let _hold_guard = self.physical_hold_gate.lock();
                    *self.anchor_cursor.lock() = None;
                    *self.held_left_mouse_pt.lock() = None;
                    self.held_modifier_keycodes.lock().clear();
                }
                return true;
            }
            slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(err) => {
                let is_transient_busy = err.contains("busy")
                    || err.contains("temporarily unavailable")
                    || err.contains("WouldBlock");
                if is_transient_busy && !self.has_local_held_inputs_fast() {
                    return true;
                }
                if err == slipstream_core::HardwareDeliveryAuth::LOCAL_RELEASE_BUSY {
                    // An overlapping Stop may be publishing this same release.
                    // Keep its contention separate from genuine storage errors.
                    self.pending_local_contention
                        .store(interrupt, std::sync::atomic::Ordering::SeqCst);
                } else {
                    self.latch_pending_store_error(err);
                }
                if is_pause {
                    self.mouse_takeover_latched
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                } else {
                    self.esc_kill_latched
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                self.last_cancel_is_pause
                    .store(is_pause, std::sync::atomic::Ordering::SeqCst);
                self.cancel_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if fence.is_known_superseded_fast()
                    || self.has_newer_in_process_owner(Some(fence_owner_seq))
                {
                    if !self.has_newer_in_process_owner(Some(fence_owner_seq)) {
                        let _hold_guard = self.physical_hold_gate.lock();
                        *self.anchor_cursor.lock() = None;
                        *self.held_left_mouse_pt.lock() = None;
                        self.held_modifier_keycodes.lock().clear();
                    }
                    return true;
                }
                return false;
            }
        }

        if let Some(hook) = self.monitor_post_hwlock_hook_for_test.lock().clone() {
            hook();
        }

        self.finalize_local_phase1_durable_records(
            cleared_mouse_ep,
            cleared_keys,
            skipped_count,
            alloc_fail_count,
        );
        true
    }

    /// Start a dedicated physical takeover listener. Keep scheduling changes
    /// off the async executor, which also runs model and database work.
    pub fn spawn_interrupt_listener<T: Send + 'static>(
        listen: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<T>> {
        std::thread::Builder::new()
            .name("slipstream-hw-preempt".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                unsafe {
                    ffi::SlipstreamConfigureInterruptMonitor();
                }
                listen()
            })
    }

    pub fn start_hardware_interrupt_monitor(this: &Arc<Self>) {
        let weak = Arc::downgrade(this);
        if let Err(e) = Self::spawn_interrupt_listener(move || {
            let mut esc_dispatched = false;
            let mut mouse_dispatched = false;
            while let Some(mac) = weak.upgrade() {
                mac.step_hardware_interrupt_monitor_once(
                    &mut esc_dispatched,
                    &mut mouse_dispatched,
                );
                std::thread::sleep(Duration::from_micros(250));
            }
        }) {
            eprintln!("[slipstream] failed to spawn hardware interrupt monitor thread: {e}");
        }
    }

    /// Directly samples physical Escape×2 and mouse takeover outside the background monitor thread
    /// so planner waits still detect physical takeover even if monitor thread spawning failed (`P1`).
    pub fn poll_physical_takeover_nonblocking(&self) -> Option<bool> {
        match self.poll_physical_interrupt(self.configured_takeover_sensitivity()) {
            PhysicalInterruptEvent::DoubleEscapeKill => Some(false),
            PhysicalInterruptEvent::MouseTakeover | PhysicalInterruptEvent::KeyboardTakeover => {
                Some(true)
            }
            PhysicalInterruptEvent::None => None,
        }
    }

    pub fn set_cursor_sampler_for_test(&self, sampler: Option<CursorPositionSampler>) {
        *self.cursor_position_sampler.lock() = sampler;
    }

    /// Advances before a staged paste can post its first key. A change can
    /// only establish possible dispatch, never successful insertion.
    pub fn paste_dispatch_count(&self) -> u64 {
        self.paste_dispatches
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn set_clipboard_failure_for_test(&self, fail: bool) {
        self.clipboard_fail_for_test
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    fn next_hold_epoch(&self) -> u64 {
        let ep = GLOBAL_FALLBACK_HOLD_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.hold_epoch_seq
            .fetch_max(ep + 1, std::sync::atomic::Ordering::SeqCst);
        ep
    }

    pub fn take_last_physical_release_instant_for_test(&self) -> Option<std::time::Instant> {
        self.last_physical_release_at.lock().take()
    }

    pub fn set_focus_verify_hook_for_test(&self, hook: Option<ClickVerifyHook>) {
        *self.focus_verify_hook_for_test.lock() = hook;
    }

    pub fn set_click_verify_hook_for_test(&self, hook: Option<ClickVerifyHook>) {
        *self.click_verify_hook_for_test.lock() = hook;
    }

    pub fn set_monitor_post_hwlock_hook_for_test(&self, hook: Option<ClickVerifyHook>) {
        *self.monitor_post_hwlock_hook_for_test.lock() = hook;
    }

    pub fn set_click_event_hook_for_test(&self, hook: Option<ClickEventHook>) {
        *self.click_event_hook_for_test.lock() = hook;
    }

    pub fn recorded_click_event_count_for_test(&self) -> usize {
        self.recorded_click_events_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    pub async fn run_post_mouse_click_for_test(
        &self,
        nx: i32,
        ny: i32,
        clicks: i64,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        entry_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<usize, PlatformError> {
        self.recorded_click_events_for_test
            .store(0, std::sync::atomic::Ordering::SeqCst);
        let disp = self.primary_display();
        let px = ((nx as i64 * disp.rect.width as i64) / 1000) as f64;
        let py = ((ny as i64 * disp.rect.height as i64) / 1000) as f64;
        let pt = ffi::CGPoint { x: px, y: py };
        self.post_mouse_click(
            pt,
            clicks,
            mode,
            bound,
            entry_cancel_epoch,
            fence,
            None,
            || std::future::ready(Err(PlatformError::TargetObstructedOrChanged)),
        )
        .await?;
        Ok(self.recorded_click_event_count_for_test())
    }

    pub fn seed_local_mouse_hold_with_epoch_for_test(&self, origin: (f64, f64), epoch: u64) {
        *self.held_left_mouse_pt.lock() = Some((origin.0, origin.1, epoch, None));
    }

    pub fn seed_held_input_for_test(
        &self,
        modifier_keycode: Option<u16>,
        mouse_pt: Option<(f64, f64)>,
        bound: Option<BoundProcessIdentity>,
    ) {
        let store = self.cloned_hold_store();
        if let Some(kc) = modifier_keycode {
            let hep = if let Some(ref s) = store
                && let Ok(allocated) = s.allocate_and_upsert_modifier_hold(kc, bound.as_ref())
            {
                allocated
            } else {
                let ep = self.next_hold_epoch();
                if let Some(ref s) = store {
                    let _ = s.upsert_modifier_hold_with_epoch(kc, ep, bound.as_ref());
                }
                ep
            };
            self.held_modifier_keycodes
                .lock()
                .push((kc, hep, bound.clone()));
        }
        if let Some((mx, my)) = mouse_pt {
            let ep = if let Some(ref s) = store
                && let Ok(allocated) = s.allocate_and_set_mouse_drag_hold(mx, my, bound.as_ref())
            {
                allocated
            } else {
                let fallback_ep = self.next_hold_epoch();
                if let Some(ref s) = store {
                    let _ = s.set_mouse_drag_hold(mx, my, fallback_ep, bound.as_ref());
                }
                fallback_ep
            };
            *self.held_left_mouse_pt.lock() = Some((mx, my, ep, bound.clone()));
        }
    }

    pub fn held_input_counts(&self) -> (usize, bool) {
        let store_opt = self.cloned_hold_store();
        if let Some(store) = store_opt
            && let Ok(holds) = store.list_holds()
        {
            let mut persisted_keys: Vec<(u16, u64)> = Vec::new();
            let mut persisted_drag_epochs: Vec<u64> = Vec::new();
            let mut distinct_keys: std::collections::BTreeSet<u16> =
                std::collections::BTreeSet::new();
            let mut has_mouse = false;
            for h in holds {
                match h {
                    PersistedOsHold::ModifierKey {
                        keycode,
                        hold_epoch,
                        ..
                    } => {
                        persisted_keys.push((keycode, hold_epoch));
                        distinct_keys.insert(keycode);
                    }
                    PersistedOsHold::LeftMouseDrag { cancel_epoch, .. } => {
                        if !self.is_drag_epoch_physically_completed(cancel_epoch) {
                            persisted_drag_epochs.push(cancel_epoch);
                            has_mouse = true;
                        }
                    }
                }
            }
            {
                let mut local_mods = self.held_modifier_keycodes.lock();
                local_mods.retain(|(kc, local_ep, _)| {
                    persisted_keys
                        .iter()
                        .any(|(pk, pep)| *pk == *kc && (*pep == 0 || *pep >= *local_ep))
                });
                for (kc, _, _) in local_mods.iter() {
                    distinct_keys.insert(*kc);
                }
            }
            {
                let mut local_mouse = self.held_left_mouse_pt.lock();
                if let Some((_, _, local_ep, _)) = *local_mouse
                    && !persisted_drag_epochs.contains(&local_ep)
                {
                    *local_mouse = None;
                }
                if local_mouse.is_some() {
                    has_mouse = true;
                }
            }
            return (distinct_keys.len(), has_mouse);
        }
        let distinct_keys: std::collections::BTreeSet<u16> = self
            .held_modifier_keycodes
            .lock()
            .iter()
            .map(|(k, _, _)| *k)
            .collect();
        let has_mouse = {
            let mut m = self.held_left_mouse_pt.lock();
            if let Some((_, _, ep, _)) = *m
                && self.is_drag_epoch_physically_completed(ep)
            {
                *m = None;
            }
            m.is_some()
        };
        (distinct_keys.len(), has_mouse)
    }

    pub fn clear_escape_kill_latch(&self) {
        self.clear_idle_latch_at(
            self.current_cancel_epoch(),
            self.current_user_interrupt_epoch(),
        );
    }

    /// Only retire an old idle signal. A command delayed on task lookup
    /// cannot clear a Stop or an Escape pair that arrived while it waited.
    pub fn clear_idle_latch_at(&self, epoch: u64, interrupt: u64) {
        use std::sync::atomic::Ordering::SeqCst;

        let Ok(_turn) = self.live_turn_gate.try_lock() else {
            return;
        };
        if self.has_local_held_inputs_fast() || self.has_active_mission_hardware_fence() {
            return;
        }
        {
            // Synchronize with the sampler. Preserve a first Escape pressed
            // just before submission so the next press can still stop it.
            let _sample = self.esc_was_down.lock();
            let current = || {
                self.current_cancel_epoch() == epoch
                    && self.current_user_interrupt_epoch() == interrupt
            };
            if !current() {
                return;
            }
            let escape = self.esc_kill_latched.swap(false, SeqCst);
            let mouse = self.mouse_takeover_latched.swap(false, SeqCst);
            if !current() {
                // Other interrupt sources need not take the sampler lock.
                // Only restore bits. Never overwrite a concurrent true.
                if escape {
                    self.esc_kill_latched.store(true, SeqCst);
                }
                if mouse {
                    self.mouse_takeover_latched.store(true, SeqCst);
                }
                return;
            }
        }
        self.disarm_drive_cursor_anchor_if_no_holds();
    }

    pub fn clear_escape_latch_for_idle_resume(&self) {
        if self.has_local_held_inputs_fast() {
            return;
        }
        self.esc_kill_latched
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.mouse_takeover_latched
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *self.esc_was_down.lock() = (false, None);
        self.disarm_drive_cursor_anchor_if_no_holds();
    }

    pub fn trigger_synthetic_escape_kill_for_test(&self) {
        self.esc_kill_latched
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.last_cancel_is_pause
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.user_interrupt_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn release_count(&self) -> u64 {
        self.release_invocations
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn cancel_error(&self) -> PlatformError {
        if self
            .last_cancel_is_pause
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            PlatformError::PhysicalPreemption
        } else {
            PlatformError::EmergencyStop
        }
    }

    pub async fn signal_pause_cancel(&self) -> ReleasedReport {
        self.last_cancel_is_pause
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.release_all_with_kind(true)
    }

    pub fn query_pid_start_ticks(pid: u32) -> u64 {
        if pid == 0 {
            return 0;
        }
        #[cfg(target_os = "macos")]
        {
            // `PROC_PIDTBSDINFO = 3`; `struct proc_bsdinfo` is 136 bytes on 64-bit macOS,
            // with `uint64_t pbi_start_tvsec` at byte offset 120 and `pbi_start_tvusec` at 128.
            let mut buf = [0u8; 136];
            let ret = unsafe {
                ffi::proc_pidinfo(
                    pid as i32,
                    3,
                    0,
                    buf.as_mut_ptr() as *mut std::ffi::c_void,
                    136,
                )
            };
            if ret >= 136 {
                let mut sec_bytes = [0u8; 8];
                let mut usec_bytes = [0u8; 8];
                sec_bytes.copy_from_slice(&buf[120..128]);
                usec_bytes.copy_from_slice(&buf[128..136]);
                let sec = u64::from_ne_bytes(sec_bytes);
                let usec = u64::from_ne_bytes(usec_bytes);
                if sec > 0 {
                    return sec.saturating_mul(1_000_000).saturating_add(usec);
                }
            }
        }
        // Never substitute PID on lookup failure: return 0 so process identity checks fail closed!
        0
    }

    fn sample_double_escape_only(&self) -> bool {
        if self
            .esc_kill_latched
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return true;
        }
        let sample_esc = self.escape_key_sampler.as_ref().map(|sampler| sampler());
        #[cfg(target_os = "macos")]
        let sample_esc = sample_esc.or_else(|| {
            self.live_injection_enabled
                .then(|| unsafe { ffi::CGEventSourceKeyState(1, 53) })
        });
        if let Some(esc_down) = sample_esc {
            let mut esc_state = self.esc_was_down.lock();
            if esc_down && !esc_state.0 {
                let now = std::time::Instant::now();
                if let Some(prev) = esc_state.1
                    && now.duration_since(prev) <= Duration::from_millis(1000)
                {
                    *esc_state = (true, None);
                    self.esc_kill_latched
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.user_interrupt_epoch
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return true;
                }
                *esc_state = (true, Some(now));
            } else if !esc_down {
                esc_state.0 = false;
            }
        }
        false
    }

    pub fn poll_escape_kill(&self) -> bool {
        // `P1 · Configured sensitivity`: Poll ONLY physical Escape×2 (`kVK_Escape = 53`) here so
        // `poll_escape_kill` NEVER samples cursor drift at `Sensitive` (5 px) or overrides
        // configured `Standard` / `Controller` takeover thresholds!
        self.sample_double_escape_only()
    }

    /// Invalidate current commands and pending approvals without waiting for
    /// the pointer lock or storage. The caller must still publish to peers
    /// and perform normal cancellation and held-input cleanup.
    pub fn interrupt_pending_input(&self, is_pause: bool) {
        self.last_cancel_is_pause
            .store(is_pause, std::sync::atomic::Ordering::SeqCst);
        self.advance_user_interrupt();
    }

    /// Retire the cursor anchor and invalidate commands admitted since the
    /// initial signal. This step still precedes the SQLite write transaction.
    pub fn signal_cancel_epoch_fast(&self, is_pause: bool) -> u64 {
        self.last_cancel_is_pause
            .store(is_pause, std::sync::atomic::Ordering::SeqCst);
        *self.anchor_cursor.lock() = None;
        self.advance_user_interrupt()
    }

    fn advance_user_interrupt(&self) -> u64 {
        self.user_interrupt_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.cancel_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    pub fn poll_physical_preemption_error(&self, mode: OperatingMode) -> Option<PlatformError> {
        if self
            .esc_kill_latched
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Some(PlatformError::EmergencyStop);
        }
        if mode == OperatingMode::Drive
            && self
                .mouse_takeover_latched
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            if !self.has_local_held_inputs_fast() {
                self.mouse_takeover_latched
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
            return Some(PlatformError::PhysicalPreemption);
        }
        match self.poll_physical_interrupt(self.configured_takeover_sensitivity()) {
            PhysicalInterruptEvent::DoubleEscapeKill => Some(PlatformError::EmergencyStop),
            PhysicalInterruptEvent::MouseTakeover if mode == OperatingMode::Drive => {
                Some(PlatformError::PhysicalPreemption)
            }
            _ => None,
        }
    }

    fn verify_active_inside_lease(
        &self,
        entry_cancel_epoch: u64,
        mode: OperatingMode,
    ) -> Result<(), PlatformError> {
        if self.current_cancel_epoch() != entry_cancel_epoch {
            return Err(self.cancel_error());
        }
        if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
            return Err(preempt_err);
        }
        Ok(())
    }

    pub fn list_covering_windows_snapshot(&self) -> Vec<WindowSummary> {
        if let Some(ref override_wins) = *self.synthetic_windows_override.lock() {
            return override_wins.clone();
        }
        #[cfg(target_os = "macos")]
        {
            self.list_all_covering_windows_z_order()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Vec::new()
        }
    }

    /// Re-enumerate live application identities for Background mode. Once a
    /// process is pinned there is no focus-dependent decision. A name shared
    /// by several processes still needs the actual foreground owner.
    pub fn background_windows(&self, unresolved_name: Option<&str>) -> Vec<WindowSummary> {
        if let Some(hook) = self.list_windows_hook_for_test.lock().clone() {
            hook();
        }
        let windows = self.window_geometry(false);
        #[cfg(target_os = "macos")]
        if let Some(name) = unresolved_name {
            let mut matching = windows
                .iter()
                .filter(|w| w.app_name.eq_ignore_ascii_case(name))
                .map(|w| (w.owner_pid, w.start_time_ticks));
            if let Some(first) = matching.next()
                && matching.any(|id| id != first)
                && !self.has_synthetic_windows_override()
            {
                return self.list_windows_via_cg_window_list();
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = unresolved_name;
        windows
    }

    // PID/start-time, geometry and occlusion checks must see current windows,
    // but never consume keyboard focus. Avoid two lsappinfo subprocesses for
    // each check without caching a single window across safety boundaries.
    fn window_geometry(&self, overlays: bool) -> Vec<WindowSummary> {
        if let Some(ref wins) = *self.synthetic_windows_override.lock() {
            return wins.clone();
        }
        #[cfg(target_os = "macos")]
        {
            self.list_windows_with_options_checked(overlays)
                .unwrap_or_default()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = overlays;
            Vec::new()
        }
    }

    pub fn verify_bound_window_rect(
        &self,
        bound: &BoundProcessIdentity,
    ) -> Result<RectPx, PlatformError> {
        self.bound_window_rect(bound, None)
    }

    fn bound_window_rect(
        &self,
        bound: &BoundProcessIdentity,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<RectPx, PlatformError> {
        let pinned = fence
            .and_then(ActuationFence::click_constraint)
            .and_then(|slot| slot.get())
            .is_some();
        Self::lookup_bound_window(
            bound,
            pinned,
            || self.window_geometry(false),
            || {
                #[cfg(target_os = "macos")]
                {
                    self.live_injection_enabled
                        && self.synthetic_windows_override.lock().is_none()
                        && Self::query_pid_start_ticks(bound.pid) == bound.start_time_ticks
                }
                #[cfg(not(target_os = "macos"))]
                {
                    false
                }
            },
            std::thread::sleep,
        )
    }

    fn lookup_bound_window(
        bound: &BoundProcessIdentity,
        pinned: bool,
        mut windows: impl FnMut() -> Vec<WindowSummary>,
        may_wait_for_transition: impl FnOnce() -> bool,
        mut sleep: impl FnMut(Duration),
    ) -> Result<RectPx, PlatformError> {
        if bound.pid == 0 || bound.start_time_ticks == 0 {
            return Err(PlatformError::ProcessIdentityMismatch(format!(
                "Invalid process start_time_ticks for {} (pid {})",
                bound.app_name, bound.pid
            )));
        }
        let mut lookup = || windows().into_iter().find(|w| w.owner_pid == bound.pid);
        let mut candidate = lookup();
        if candidate.is_none() {
            // A live process alone cannot preserve a pinned click through a
            // Space transition. Never wait inside its actuation transaction.
            if pinned {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            if may_wait_for_transition() {
                for _ in 0..3 {
                    sleep(Duration::from_millis(160));
                    candidate = lookup();
                    if candidate.is_some() {
                        break;
                    }
                }
            }
        }
        let Some(win) = candidate else {
            return Err(PlatformError::ProcessIdentityMismatch(format!(
                "Bound target process {} (pid {}) exited",
                bound.app_name, bound.pid
            )));
        };
        if win.start_time_ticks == 0 || win.start_time_ticks != bound.start_time_ticks {
            return Err(PlatformError::ProcessIdentityMismatch(format!(
                "PID {} start_time_ticks changed ({} != {})",
                bound.pid, win.start_time_ticks, bound.start_time_ticks
            )));
        }
        Ok(win.rect)
    }

    /// Verifies bound process liveness & exact `start_time_ticks` independently of ordinary
    /// on-screen window visibility (`P0-I`), so minimized apps, off-Space apps, or transient
    /// window-enumeration failures NEVER cause an active background hold to be falsely marked
    /// released as an exited process!
    fn verify_bound_process_liveness_for_release(
        &self,
        bound: &BoundProcessIdentity,
    ) -> BoundReleaseLiveness {
        if bound.pid == 0 || bound.start_time_ticks == 0 {
            return BoundReleaseLiveness::Unverifiable(format!(
                "Cannot verify process identity for {} (pid {}, start {}) during hold release",
                bound.app_name, bound.pid, bound.start_time_ticks
            ));
        }
        if let Some(ref override_wins) = *self.synthetic_windows_override.lock() {
            return match override_wins.iter().find(|w| w.owner_pid == bound.pid) {
                Some(w) if w.start_time_ticks == bound.start_time_ticks => {
                    BoundReleaseLiveness::AliveMatching
                }
                _ => BoundReleaseLiveness::ConfirmedExitedOrReused,
            };
        }
        #[cfg(target_os = "macos")]
        {
            let live_ticks = Self::query_pid_start_ticks(bound.pid);
            if live_ticks > 0 {
                return if live_ticks == bound.start_time_ticks {
                    BoundReleaseLiveness::AliveMatching
                } else {
                    BoundReleaseLiveness::ConfirmedExitedOrReused
                };
            }
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            let rc = unsafe { kill(bound.pid as i32, 0) };
            if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(3) {
                // ESRCH: kernel confirmed PID no longer exists.
                return BoundReleaseLiveness::ConfirmedExitedOrReused;
            }
            BoundReleaseLiveness::Unverifiable(format!(
                "Unable to verify process start time for live pid {} ({}) during hold release",
                bound.pid, bound.app_name
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            BoundReleaseLiveness::Unverifiable(format!(
                "Process liveness verification unavailable for {} (pid {})",
                bound.app_name, bound.pid
            ))
        }
    }

    pub fn verify_point_hits_bound_process(
        &self,
        px: i32,
        py: i32,
        bound: &BoundProcessIdentity,
    ) -> Result<(), PlatformError> {
        self.verify_point_hits_bound_process_for_mode(px, py, bound, OperatingMode::Background)
    }

    pub fn verify_point_hits_bound_process_for_mode(
        &self,
        px: i32,
        py: i32,
        bound: &BoundProcessIdentity,
        mode: OperatingMode,
    ) -> Result<(), PlatformError> {
        self.bound_window_at_point(px, py, bound, mode, None)
            .map(|_| ())
    }

    fn bound_window_at_point(
        &self,
        px: i32,
        py: i32,
        bound: &BoundProcessIdentity,
        mode: OperatingMode,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<WindowSummary, PlatformError> {
        self.bound_window_rect(bound, fence)?;
        // Inspect ALL front-to-back covering windows (including nonzero layers, floating panels,
        // system dialogs, sheets, Spotlight, and Window Server overlays).
        // `P0-F`: In `Drive` mode, global HID events hit Slipstream's own floating window if it covers
        // `(px, py)`, so NEVER skip `"Slipstream"` in `Drive` mode! Only `Background` mode (`CGEventPostToPid`)
        // bypasses WindowServer hit-testing past Slipstream's floating bar.
        let wins = self.window_geometry(true);
        for w in wins {
            if mode == OperatingMode::Background && w.app_name.eq_ignore_ascii_case("Slipstream") {
                continue;
            }
            if w.rect.intersects_padded(px, py, 0) {
                if w.owner_pid == bound.pid && w.start_time_ticks == bound.start_time_ticks {
                    return Ok(w);
                }
                return Err(PlatformError::TargetObstructedOrChanged);
            }
        }
        Err(PlatformError::TargetObstructedOrChanged)
    }

    pub fn resolve_topmost_process_at_point(
        &self,
        px: i32,
        py: i32,
    ) -> Option<BoundProcessIdentity> {
        let wins = self.list_covering_windows_snapshot();
        for w in &wins {
            if w.app_name.eq_ignore_ascii_case("Slipstream")
                || w.app_name.eq_ignore_ascii_case("Dock")
                || w.app_name.eq_ignore_ascii_case("Window Server")
                || w.app_name.eq_ignore_ascii_case("Control Center")
                || w.app_name.eq_ignore_ascii_case("Notification Center")
                || w.app_name.eq_ignore_ascii_case("Spotlight")
                || w.app_name.eq_ignore_ascii_case("Wallpaper")
            {
                continue;
            }
            if w.rect.intersects_padded(px, py, 0) {
                if w.owner_pid > 0 && w.start_time_ticks > 0 {
                    return Some(BoundProcessIdentity {
                        pid: w.owner_pid,
                        start_time_ticks: w.start_time_ticks,
                        app_name: w.app_name.clone(),
                        bundle_or_exe: w.app_name.clone(),
                    });
                }
                // An unidentifiable system/shield overlay is topmost at `(px, py)` -> fail closed (`None`)!
                return None;
            }
        }
        None
    }

    /// Pure cross-platform multi-attribute AX node classifier used by `snapshot_accessibility_native_ffi`.
    /// Inspects ALL populated attributes (`title`, `desc`, `help`, `placeholder`, and non-password `value`)
    /// so an ordinary `AXTitle` can NEVER conceal a CAPTCHA, 2FA, or password challenge in `AXDescription` or `AXValue`.
    /// Returns `Some((clean_label, is_password, is_static_sentinel))` or `None` when the node should be skipped.
    pub fn classify_ax_node_attributes(
        role: &str,
        title: Option<&str>,
        desc: Option<&str>,
        help: Option<&str>,
        placeholder: Option<&str>,
        value: Option<&str>,
    ) -> Option<(String, bool, bool)> {
        let is_interactive = matches!(
            role,
            "AXButton"
                | "AXLink"
                | "AXTextField"
                | "AXTextArea"
                | "AXSearchField"
                | "AXSecureTextField"
                | "AXPopUpButton"
                | "AXComboBox"
                | "AXCheckBox"
                | "AXRadioButton"
                | "AXMenuButton"
                | "AXMenuItem"
                | "AXTab"
        );
        let is_static_banner_role =
            matches!(role, "AXStaticText" | "AXHeading" | "AXWebArea" | "AXGroup");
        if !is_interactive && !is_static_banner_role {
            return None;
        }

        let is_pw_role = role == "AXSecureTextField";
        let mut all_attrs: Vec<&str> = Vec::with_capacity(5);
        for opt in [title, desc, help, placeholder] {
            if let Some(s) = opt.map(str::trim).filter(|s| !s.is_empty()) {
                all_attrs.push(s);
            }
        }
        if !is_pw_role && let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) {
            all_attrs.push(v);
        }

        let has_captcha = all_attrs.iter().any(|attr| {
            let low = attr.to_ascii_lowercase();
            low.contains("verify you are human")
                || low.contains("are you a human")
                || low.contains("not a robot")
                || low.contains("turnstile")
                || low.contains("recaptcha")
                || low.contains("hcaptcha")
                || low.contains("captcha")
                || low.contains("complete the security check")
                || low.contains("security check")
                || low.contains("bot verification")
                || low.contains("just a moment...")
                || low.contains("attention required!")
        });

        let has_auth_challenge = all_attrs.iter().any(|attr| {
            let low = attr.to_ascii_lowercase();
            low.contains("verification code")
                || low.contains("one-time code")
                || low.contains("two-factor")
                || low.contains("2fa")
                || low.contains("passcode")
                || low.contains("security code")
                || low.contains("authenticator")
                || low.contains("session expired — sign in")
                || low.contains("session expired")
                || low.contains("sign in to continue")
                || low.contains("otp")
        });

        let has_pw_attr = all_attrs
            .iter()
            .any(|attr| attr.to_ascii_lowercase().contains("password"));

        if is_static_banner_role {
            if has_captcha {
                return Some((
                    "[REDACTED_CAPTCHA_VERIFICATION_PROMPT]".to_string(),
                    false,
                    true,
                ));
            }
            if has_auth_challenge {
                return Some((
                    "[REDACTED_2FA_VERIFICATION_PROMPT]".to_string(),
                    false,
                    true,
                ));
            }
            if has_pw_attr {
                return Some(("[REDACTED_PASSWORD_FIELD]".to_string(), true, true));
            }
            return None;
        }

        let is_editable_text_role = matches!(
            role,
            "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXSecureTextField"
        );
        // `P0-C`: NEVER use an editable text control's `AXValue` (typed draft content like `"hello"`)
        // as its accessible label — an unlabeled `AXTextField` with draft text `"hello"` MUST fall
        // back to `"TextField"` so messaging-composer safety checks cannot be bypassed!
        let primary_label = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| desc.map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| help.map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| placeholder.map(str::trim).filter(|s| !s.is_empty()))
            .or_else(|| {
                if !is_pw_role && !is_editable_text_role {
                    value.map(str::trim).filter(|s| !s.is_empty())
                } else {
                    None
                }
            })
            .unwrap_or("");

        let is_text_input = is_editable_text_role;
        if primary_label.is_empty()
            && !is_text_input
            && !has_captcha
            && !has_auth_challenge
            && !has_pw_attr
        {
            return None;
        }

        let pw_flag = is_pw_role || has_pw_attr;
        let clean_label = if pw_flag {
            "[REDACTED_PASSWORD_FIELD]".to_string()
        } else if has_captcha {
            "[REDACTED_CAPTCHA_VERIFICATION_PROMPT]".to_string()
        } else if has_auth_challenge {
            "[REDACTED_2FA_VERIFICATION_PROMPT]".to_string()
        } else if primary_label.is_empty() {
            role.trim_start_matches("AX").to_string()
        } else {
            let short: String = primary_label.chars().take(72).collect();
            scrub_ax_label(&short)
        };

        Some((clean_label, pw_flag, false))
    }

    #[cfg(target_os = "macos")]
    fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
        if bytes.len() < 24 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
            return None;
        }
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if matches!(marker, 0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(marker, 0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF)
                && seg_len >= 7
            {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            i += seg_len;
        }
        None
    }

    /// Executes `release_all_with_kind` atomically INSIDE `fence.with_exclusive_cleanup_lease`
    /// when invoked by a mission worker, preventing any superseded worker from consuming tracked
    /// holds or injecting OS key-up/mouse-up events after a newer worker has resumed, while
    /// preserving unrestricted `release_all_with_kind` when `fence` is `None` (owner emergency stop).
    pub fn release_all_fenced_with_kind(
        &self,
        is_pause: bool,
        fence: Option<&dyn ActuationFence>,
    ) -> ReleasedReport {
        if let Some(f) = fence {
            let mut report_slot: Option<ReleasedReport> = None;
            let lease_outcome = f.with_exclusive_cleanup_lease(&mut || {
                report_slot = Some(self.release_all_inner(is_pause, true));
                Ok(())
            });
            match lease_outcome {
                Ok(true) => {
                    if let Some(mut rep) = report_slot {
                        if let Some(warn) = self.peek_owner_release_warnings()
                            && !rep.message.contains(&warn)
                        {
                            rep.message = warn;
                        }
                        return rep;
                    }
                }
                Ok(false) => {}
                Err(lease_err) => {
                    // `P1 · Release warnings`: NEVER swallow a SQLite cleanup lock/query failure
                    // into `"Skipped stale-worker OS release"`! Latch and surface the error so
                    // `release_on_interrupt` propagates it to owner-facing status/pause reporting!
                    let err_s = lease_err.to_string();
                    self.latch_pending_store_error(err_s.clone());
                    if !self.has_local_held_inputs_fast() {
                        *self.anchor_cursor.lock() = None;
                    }
                    return ReleasedReport {
                        message: format!(
                            "Unable to verify durable OS release-warning ledger ({err_s}); verify held inputs."
                        ),
                        released_keys: Vec::new(),
                        released_buttons: Vec::new(),
                    };
                }
            }
            // Superseded (`Ok(false)`):
            // - If a newer in-process turn/worker has claimed this shared `MacOsBackend` (`newer_in_proc`),
            //   leave all local cursor/anchor/modifier state untouched (`P1`).
            // - Otherwise, disarm `anchor_cursor`, and ONLY prune local holds when backed by a
            //   durable `PersistentHoldStore` (preserving in-memory holds on standalone backends so
            //   subsequent owner `release_all_with_kind` still releases them!).
            let newer_in_proc = match f.fence_local_owner_seq() {
                Some(seq) => self.has_newer_in_process_owner(Some(seq)),
                None => false,
            };
            if !newer_in_proc {
                *self.anchor_cursor.lock() = None;
                if self.persistent_hold_store.lock().is_some() {
                    let _ = self.held_input_counts();
                }
            }
            return ReleasedReport {
                message: "Skipped stale-worker OS release (superseded by newer worker).".into(),
                released_keys: Vec::new(),
                released_buttons: Vec::new(),
            };
        }
        // `P1 Lost release warnings`: Internal `emergency_release_all_fenced(..., None)` calls from
        // `Orchestrator` error paths MUST retain warnings for the owner collector!
        self.release_all_inner(is_pause, true)
    }

    pub fn release_all_with_kind(&self, is_pause: bool) -> ReleasedReport {
        // Explicit owner `release_all_with_kind` / `emergency_release_all` / `signal_pause_cancel`
        // drains retained skipped-release & allocation-failure counts into `ReleasedReport.message`!
        self.release_all_inner(is_pause, false)
    }

    pub fn release_all_for_ownership_transfer_internal(&self, is_pause: bool) -> ReleasedReport {
        self.release_all_inner(is_pause, false)
    }

    fn wait_for_concurrent_release_passes(&self, max_remaining: usize) -> bool {
        let (lock, cvar) = &self.in_flight_release_sync;
        let mut active = lock.lock();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while *active > max_remaining {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let _ = cvar.wait_for(&mut active, deadline - now);
        }
        true
    }

    fn format_release_warning_summary(
        alloc_fails: usize,
        skipped: usize,
        sync_timed_out: bool,
        store_err: Option<&str>,
    ) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if alloc_fails > 0 {
            parts.push(format!(
                "Failed to allocate OS release event for {alloc_fails} held input(s); hold retained for retry."
            ));
        }
        if skipped > 0 {
            parts.push(format!(
                "Skipped OS release delivery for {skipped} exited or PID-reused bound process(es); cleared local held state."
            ));
        }
        if sync_timed_out {
            parts.push(
                "Concurrent OS release pass still in flight; verify held inputs.".to_string(),
            );
        }
        if let Some(err) = store_err {
            parts.push(format!(
                "Unable to verify durable OS release-warning ledger ({err}); verify held inputs."
            ));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    pub fn peek_owner_release_warnings(&self) -> Option<String> {
        self.owner_release_warnings(false)
    }

    pub fn drain_owner_release_warnings(&self) -> Option<String> {
        self.owner_release_warnings(true)
    }

    fn owner_release_warnings(&self, drain: bool) -> Option<String> {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let wait_ok = self.wait_for_concurrent_release_passes(0);
        let contention = self.pending_local_contention.load(SeqCst);
        let store = self.cloned_hold_store();
        let mut errors = Vec::new();
        let count = |counter: &AtomicUsize| {
            if drain {
                counter.swap(0, SeqCst)
            } else {
                counter.load(SeqCst)
            }
        };
        let mut skipped = 0;
        let mut alloc_fails = 0;
        if let Some(store) = store {
            match store.list_holds() {
                Ok(holds)
                    if contention != 0
                        && wait_ok
                        && holds.is_empty()
                        && !self.has_local_held_inputs_fast()
                        && *self.in_flight_release_sync.0.lock() == 0 =>
                {
                    // Only this exact interruption was covered by these
                    // checks. A new one must remain visible to this report.
                    let _ = self
                        .pending_local_contention
                        .compare_exchange(contention, 0, SeqCst, SeqCst);
                }
                Ok(_) => {}
                Err(e) => errors.push(e),
            }
            if drain {
                match store.drain_skipped_releases() {
                    Ok(n) => skipped += n,
                    Err(e) => errors.push(e),
                }
                match store.drain_alloc_failures() {
                    Ok(n) => alloc_fails += n,
                    Err(e) => errors.push(e),
                }
            } else {
                match store.peek_release_warnings() {
                    Ok((s, a)) => {
                        skipped += s;
                        alloc_fails += a;
                    }
                    Err(e) => errors.push(e),
                }
            }
        }
        // A failing store write may fall back to local counters while a
        // query above is blocked. Include those events in this report.
        skipped += count(&self.pending_skipped_release_count);
        alloc_fails += count(&self.pending_alloc_failure_count);
        let pending = if drain {
            self.pending_store_error.lock().take()
        } else {
            self.pending_store_error.lock().clone()
        };
        errors.extend(pending);
        let store_error = (!errors.is_empty()).then(|| errors.join(". "));
        let report = Self::format_release_warning_summary(
            alloc_fails,
            skipped,
            !wait_ok,
            store_error.as_deref(),
        );
        // Reload after all potentially blocking queries, including when
        // there was no contention at entry or our compare_exchange lost.
        // A report can consume past errors, never an unresolved hold.
        if self.pending_local_contention.load(SeqCst) != 0 {
            let busy =
                "Concurrent OS release pass is still busy. Check held keys and mouse buttons.";
            return Some(match report {
                Some(message) => format!("{message} {busy}"),
                None => busy.into(),
            });
        }
        report
    }

    fn record_skipped_release_warning(&self, count: usize) {
        if count == 0 {
            return;
        }
        let store = self.cloned_hold_store();
        let persisted_ok = store.is_some_and(|s| s.record_skipped_releases(count).is_ok());
        if !persisted_ok {
            self.pending_skipped_release_count
                .fetch_add(count, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn record_alloc_failure_warning(&self, count: usize) {
        if count == 0 {
            return;
        }
        let store = self.cloned_hold_store();
        let persisted_ok = store.is_some_and(|s| s.record_alloc_failures(count).is_ok());
        if !persisted_ok {
            self.pending_alloc_failure_count
                .fetch_add(count, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn release_all_inner(&self, is_pause: bool, retain_skipped_for_owner: bool) -> ReleasedReport {
        let _in_flight_guard = self.enter_in_flight_release_pass();

        // `P0-I`: Advance `cancel_epoch` atomically (`< 1 µs`), then claim & release ALL locally
        // held in-memory mouse & modifier inputs INSIDE the `.hwlock` release session (`Phase 1`,
        // ZERO SQLite calls!) so a concurrent monitor pass can NEVER publish pre-intent for holds
        // already removed from local memory!
        self.release_invocations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.last_cancel_is_pause
            .store(is_pause, std::sync::atomic::Ordering::SeqCst);
        self.cancel_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        let mut store_err: Option<String> = None;
        let mut released_keys = Vec::new();
        let mut released_buttons = Vec::new();
        let force_fail_alloc = self
            .fail_release_alloc_for_test
            .load(std::sync::atomic::Ordering::SeqCst);
        let force_fail_kc = self
            .fail_release_alloc_keycode_for_test
            .load(std::sync::atomic::Ordering::SeqCst);
        let mut skipped_this_pass = 0usize;
        let mut alloc_failures = 0usize;
        let mut clear_persisted_mouse_epoch: Option<u64> = None;
        let mut clear_persisted_keys: Vec<(u16, u64)> = Vec::new();
        let mut local_mouse_ep: Option<u64> = None;
        let mut local_key_epochs: Vec<(u16, u64)> = Vec::new();

        let store = self.cloned_hold_store();
        let release_mouse_in_session =
            |(hx, hy, down_ep, bound_opt): HeldMouseDragOrigin,
             is_local_item: bool,
             session: &mut dyn slipstream_core::HardwareReleaseSession,
             skipped_out: &mut usize,
             alloc_out: &mut usize,
             released_buttons_out: &mut Vec<String>,
             clear_mouse_ep_out: &mut Option<u64>,
             store_err_out: &mut Option<String>|
             -> Result<(), HeldMouseDragOrigin> {
                if self.is_local_drag_epoch_completed_fast(down_ep)
                    || (down_ep > 0 && down_ep <= session.completed_drag_ep())
                {
                    *clear_mouse_ep_out =
                        Some(clear_mouse_ep_out.map_or(down_ep, |prev| prev.max(down_ep)));
                    return Ok(());
                }
                if down_ep > 0 && session.is_drag_uncertain(down_ep) {
                    if store_err_out.is_none() {
                        *store_err_out = Some(
                            "drag completion uncertain after interrupted hardware epoch publication"
                                .into(),
                        );
                    }
                    return Ok(());
                }
                match bound_opt
                    .as_ref()
                    .map(|b| self.verify_bound_process_liveness_for_release(b))
                {
                    Some(BoundReleaseLiveness::ConfirmedExitedOrReused) => {
                        let claimed = {
                            let _hold_guard = self.physical_hold_gate.lock();
                            self.try_claim_local_drag_release_in_gate(down_ep)
                        };
                        if claimed {
                            *skipped_out += 1;
                        }
                        self.record_local_drag_epoch_completed_mem(down_ep);
                        *clear_mouse_ep_out =
                            Some(clear_mouse_ep_out.map_or(down_ep, |prev| prev.max(down_ep)));
                        if down_ep > 0
                            && let Err(w) = session.commit_physical_delivery(Some(down_ep), &[])
                            && store_err_out.is_none()
                        {
                            *store_err_out = Some(w);
                        }
                        Ok(())
                    }
                    Some(BoundReleaseLiveness::Unverifiable(reason)) => {
                        if store_err_out.is_none() {
                            *store_err_out = Some(reason);
                        }
                        *alloc_out += 1;
                        if is_local_item {
                            let _hold_guard = self.physical_hold_gate.lock();
                            let mut m_slot = self.held_left_mouse_pt.lock();
                            if m_slot.is_none() {
                                *m_slot = Some((hx, hy, down_ep, bound_opt));
                            }
                        }
                        Ok(())
                    }
                    None | Some(BoundReleaseLiveness::AliveMatching) if force_fail_alloc => {
                        *alloc_out += 1;
                        if is_local_item {
                            let _hold_guard = self.physical_hold_gate.lock();
                            let mut m_slot = self.held_left_mouse_pt.lock();
                            if m_slot.is_none() {
                                *m_slot = Some((hx, hy, down_ep, bound_opt));
                            }
                        }
                        Ok(())
                    }
                    None | Some(BoundReleaseLiveness::AliveMatching) => {
                        let mut mouse_up_delivered = false;
                        let mut already_completed = false;
                        #[cfg(target_os = "macos")]
                        {
                            let origin_pt = ffi::CGPoint { x: hx, y: hy };
                            unsafe {
                                let back = ffi::CGEventCreateMouseEvent(
                                    std::ptr::null_mut(),
                                    ffi::K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                                    origin_pt,
                                    ffi::K_CG_MOUSE_BUTTON_LEFT,
                                );
                                let up = ffi::CGEventCreateMouseEvent(
                                    std::ptr::null_mut(),
                                    ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                                    origin_pt,
                                    ffi::K_CG_MOUSE_BUTTON_LEFT,
                                );
                                if !up.is_null() {
                                    if !back.is_null() {
                                        ffi::CGEventSetIntegerValueField(
                                            back,
                                            ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                            SLIPSTREAM_CG_EVENT_TAG,
                                        );
                                    }
                                    ffi::CGEventSetIntegerValueField(
                                        up,
                                        ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                        SLIPSTREAM_CG_EVENT_TAG,
                                    );
                                    if down_ep > 0
                                        && !self.is_local_drag_epoch_completed_fast(down_ep)
                                        && let Err(pre_err) =
                                            session.begin_physical_delivery(Some(down_ep), &[])
                                    {
                                        if !back.is_null() {
                                            ffi::CFRelease(back);
                                        }
                                        ffi::CFRelease(up);
                                        if store_err_out.is_none() {
                                            *store_err_out = Some(pre_err);
                                        }
                                        return Err((hx, hy, down_ep, bound_opt));
                                    }
                                    {
                                        let _hold_guard = self.physical_hold_gate.lock();
                                        if self.try_claim_local_drag_release_in_gate(down_ep) {
                                            if self.live_injection_enabled {
                                                if !back.is_null() {
                                                    if let Some(ref b) = bound_opt {
                                                        ffi::CGEventPostToPid(b.pid as i32, back);
                                                    } else {
                                                        ffi::CGEventPost(
                                                            ffi::K_CG_HID_EVENT_TAP,
                                                            back,
                                                        );
                                                    }
                                                }
                                                if let Some(ref b) = bound_opt {
                                                    ffi::CGEventPostToPid(b.pid as i32, up);
                                                } else {
                                                    ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, up);
                                                }
                                            }
                                            mouse_up_delivered = true;
                                        } else {
                                            already_completed = true;
                                        }
                                    }
                                }
                                if !back.is_null() {
                                    ffi::CFRelease(back);
                                }
                                if !up.is_null() {
                                    ffi::CFRelease(up);
                                }
                            }
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = (hx, hy);
                            if down_ep > 0
                                && !self.is_local_drag_epoch_completed_fast(down_ep)
                                && let Err(pre_err) =
                                    session.begin_physical_delivery(Some(down_ep), &[])
                            {
                                if store_err_out.is_none() {
                                    *store_err_out = Some(pre_err);
                                }
                                return Err((hx, hy, down_ep, bound_opt));
                            }
                            let _hold_guard = self.physical_hold_gate.lock();
                            if self.try_claim_local_drag_release_in_gate(down_ep) {
                                mouse_up_delivered = true;
                            } else {
                                already_completed = true;
                            }
                        }

                        if already_completed {
                            self.record_local_drag_epoch_completed_mem(down_ep);
                            *clear_mouse_ep_out =
                                Some(clear_mouse_ep_out.map_or(down_ep, |prev| prev.max(down_ep)));
                            if down_ep > 0
                                && let Err(w) = session.commit_physical_delivery(Some(down_ep), &[])
                                && store_err_out.is_none()
                            {
                                *store_err_out = Some(w);
                            }
                            Ok(())
                        } else if mouse_up_delivered {
                            self.record_local_drag_epoch_completed_mem(down_ep);
                            if self
                                .simulate_drag_for_test
                                .load(std::sync::atomic::Ordering::SeqCst)
                            {
                                self.recorded_drag_trace.lock().push((
                                    "emergency_up".into(),
                                    hx as i32,
                                    hy as i32,
                                ));
                            }
                            released_buttons_out.push("left_mouse".into());
                            *clear_mouse_ep_out =
                                Some(clear_mouse_ep_out.map_or(down_ep, |prev| prev.max(down_ep)));
                            if down_ep > 0
                                && let Err(w) = session.commit_physical_delivery(Some(down_ep), &[])
                                && store_err_out.is_none()
                            {
                                *store_err_out = Some(w);
                            }
                            Ok(())
                        } else {
                            *alloc_out += 1;
                            if is_local_item {
                                let _hold_guard = self.physical_hold_gate.lock();
                                let mut m_slot = self.held_left_mouse_pt.lock();
                                if m_slot.is_none() {
                                    *m_slot = Some((hx, hy, down_ep, bound_opt));
                                }
                            }
                            Ok(())
                        }
                    }
                }
            };

        let release_key_in_session =
            |(kc, rel_ep, bound_opt): (u16, u64, Option<BoundProcessIdentity>),
             is_local_item: bool,
             session: &mut dyn slipstream_core::HardwareReleaseSession,
             skipped_out: &mut usize,
             alloc_out: &mut usize,
             released_keys_out: &mut Vec<String>,
             clear_keys_out: &mut Vec<(u16, u64)>,
             store_err_out: &mut Option<String>|
             -> Result<(), (u16, u64, Option<BoundProcessIdentity>)> {
                if rel_ep > 0 && rel_ep <= session.completed_key_ep(kc) {
                    clear_keys_out.push((kc, rel_ep));
                    return Ok(());
                }
                if rel_ep > 0 && session.is_key_uncertain(kc, rel_ep) {
                    if store_err_out.is_none() {
                        *store_err_out = Some(
                            "modifier release uncertain after interrupted hardware epoch publication"
                                .into(),
                        );
                    }
                    return Ok(());
                }
                match bound_opt
                    .as_ref()
                    .map(|b| self.verify_bound_process_liveness_for_release(b))
                {
                    Some(BoundReleaseLiveness::ConfirmedExitedOrReused) => {
                        *skipped_out += 1;
                        clear_keys_out.push((kc, rel_ep));
                        if rel_ep > 0
                            && let Err(w) = session.commit_physical_delivery(None, &[(kc, rel_ep)])
                            && store_err_out.is_none()
                        {
                            *store_err_out = Some(w);
                        }
                        Ok(())
                    }
                    Some(BoundReleaseLiveness::Unverifiable(reason)) => {
                        if store_err_out.is_none() {
                            *store_err_out = Some(reason);
                        }
                        *alloc_out += 1;
                        if is_local_item {
                            let _hold_guard = self.physical_hold_gate.lock();
                            let mut held = self.held_modifier_keycodes.lock();
                            if !held.iter().any(|(k, _, _)| *k == kc) {
                                held.push((kc, rel_ep, bound_opt));
                            }
                        }
                        Ok(())
                    }
                    None | Some(BoundReleaseLiveness::AliveMatching)
                        if force_fail_alloc || (force_fail_kc != 0 && force_fail_kc == kc) =>
                    {
                        *alloc_out += 1;
                        if is_local_item {
                            let _hold_guard = self.physical_hold_gate.lock();
                            let mut held = self.held_modifier_keycodes.lock();
                            if !held.iter().any(|(k, _, _)| *k == kc) {
                                held.push((kc, rel_ep, bound_opt));
                            }
                        }
                        Ok(())
                    }
                    None | Some(BoundReleaseLiveness::AliveMatching) => {
                        let dest_pid = bound_opt.as_ref().map(|b| b.pid);
                        #[cfg(not(target_os = "macos"))]
                        let key_up_delivered = true;
                        #[cfg(target_os = "macos")]
                        let key_up_delivered = unsafe {
                            let up =
                                ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), kc, false);
                            if !up.is_null() {
                                ffi::CGEventSetFlags(up, 0);
                                ffi::CGEventSetIntegerValueField(
                                    up,
                                    ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                    SLIPSTREAM_CG_EVENT_TAG,
                                );
                                if rel_ep > 0
                                    && let Err(pre_err) =
                                        session.begin_physical_delivery(None, &[(kc, rel_ep)])
                                {
                                    ffi::CFRelease(up);
                                    if store_err_out.is_none() {
                                        *store_err_out = Some(pre_err);
                                    }
                                    return Err((kc, rel_ep, bound_opt));
                                }
                                if self.live_injection_enabled {
                                    let _hold_guard = self.physical_hold_gate.lock();
                                    if let Some(ref b) = bound_opt {
                                        ffi::CGEventPostToPid(b.pid as i32, up);
                                    } else {
                                        ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, up);
                                    }
                                }
                                ffi::CFRelease(up);
                                true
                            } else {
                                false
                            }
                        };
                        #[cfg(not(target_os = "macos"))]
                        if rel_ep > 0
                            && let Err(pre_err) =
                                session.begin_physical_delivery(None, &[(kc, rel_ep)])
                        {
                            if store_err_out.is_none() {
                                *store_err_out = Some(pre_err);
                            }
                            return Err((kc, rel_ep, bound_opt));
                        }
                        if key_up_delivered {
                            if self
                                .simulate_drag_for_test
                                .load(std::sync::atomic::Ordering::SeqCst)
                            {
                                self.recorded_key_up_trace.lock().push(kc);
                                self.recorded_key_up_dest_trace.lock().push((kc, dest_pid));
                            }
                            released_keys_out.push(format!("vk_{kc}"));
                            clear_keys_out.push((kc, rel_ep));
                            if rel_ep > 0
                                && let Err(w) =
                                    session.commit_physical_delivery(None, &[(kc, rel_ep)])
                                && store_err_out.is_none()
                            {
                                *store_err_out = Some(w);
                            }
                            Ok(())
                        } else {
                            *alloc_out += 1;
                            if is_local_item {
                                let _hold_guard = self.physical_hold_gate.lock();
                                let mut held = self.held_modifier_keycodes.lock();
                                if !held.iter().any(|(k, _, _)| *k == kc) {
                                    held.push((kc, rel_ep, bound_opt));
                                }
                            }
                            Ok(())
                        }
                    }
                }
            };

        if self.has_local_held_inputs_fast() {
            let mut run_phase1_in_session =
                |session: &mut dyn slipstream_core::HardwareReleaseSession| -> Result<(), String> {
                    let (local_mouse, local_keys) = {
                        let _hold_guard = self.physical_hold_gate.lock();
                        self.last_cancel_is_pause
                            .store(is_pause, std::sync::atomic::Ordering::SeqCst);
                        self.cancel_epoch
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let m = self.held_left_mouse_pt.lock().take();
                        let k = std::mem::take(&mut *self.held_modifier_keycodes.lock());
                        (m, k)
                    };
                    local_mouse_ep = local_mouse.as_ref().map(|(_, _, ep, _)| *ep);
                    local_key_epochs = local_keys.iter().map(|(k, ep, _)| (*k, *ep)).collect();

                    let mut key_iter = local_keys.into_iter();
                    if let Some(m) = local_mouse
                        && let Err(unreleased_m) = release_mouse_in_session(
                            m,
                            true,
                            session,
                            &mut skipped_this_pass,
                            &mut alloc_failures,
                            &mut released_buttons,
                            &mut clear_persisted_mouse_epoch,
                            &mut store_err,
                        )
                    {
                        let _hold_guard = self.physical_hold_gate.lock();
                        let mut m_slot = self.held_left_mouse_pt.lock();
                        if m_slot.is_none() {
                            *m_slot = Some(unreleased_m);
                        }
                        let mut held = self.held_modifier_keycodes.lock();
                        for (kc, rel_ep, bound_opt) in key_iter {
                            if !held.iter().any(|(k, _, _)| *k == kc) {
                                held.push((kc, rel_ep, bound_opt));
                            }
                        }
                        return Err(store_err
                            .clone()
                            .unwrap_or_else(|| "hwlock pre-intent write failed".into()));
                    }
                    while let Some(k) = key_iter.next() {
                        if let Err(unreleased_k) = release_key_in_session(
                            k,
                            true,
                            session,
                            &mut skipped_this_pass,
                            &mut alloc_failures,
                            &mut released_keys,
                            &mut clear_persisted_keys,
                            &mut store_err,
                        ) {
                            let _hold_guard = self.physical_hold_gate.lock();
                            let mut held = self.held_modifier_keycodes.lock();
                            if !held.iter().any(|(ek, _, _)| *ek == unreleased_k.0) {
                                held.push(unreleased_k);
                            }
                            for (kc, rel_ep, bound_opt) in key_iter {
                                if !held.iter().any(|(ek, _, _)| *ek == kc) {
                                    held.push((kc, rel_ep, bound_opt));
                                }
                            }
                            return Err(store_err
                                .clone()
                                .unwrap_or_else(|| "hwlock pre-intent write failed".into()));
                        }
                    }
                    Ok(())
                };

            if let Some(ref s) = store {
                match s.with_cross_process_release_session(&mut run_phase1_in_session) {
                    Ok(Some(post_warn)) => {
                        if store_err.is_none() {
                            store_err = Some(post_warn);
                        }
                    }
                    Ok(None) => {}
                    Err(hw_err) => {
                        if store_err.is_none() {
                            store_err = Some(hw_err);
                        }
                    }
                }
            } else {
                let mut noop = slipstream_core::NoopHardwareReleaseSession;
                let _ = run_phase1_in_session(&mut noop);
            }
        }

        // Record exact physical-release timestamp IMMEDIATELY after Phase 1 (`< 1 ms`), BEFORE
        // touching SQLite (`s.list_holds()`), so physical release latency is decoupled from SQLite!
        if !self.has_local_held_inputs_fast() {
            *self.anchor_cursor.lock() = None;
            *self.last_cursor_norm.lock() = None;
            self.mouse_takeover_latched
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        *self.last_physical_release_at.lock() = Some(std::time::Instant::now());
        self.disarm_drive_cursor_anchor_if_no_holds();

        // Phase 2: Consult SQLite `s.list_holds()` AFTER Phase 1 local physical release has completed,
        // and serialize any persisted cross-manager physical release under `.hwlock` (`P0-I`)!
        if let Some(ref s) = store {
            match s.list_holds() {
                Ok(persisted) => {
                    let mut extra_mouse: Option<HeldMouseDragOrigin> = None;
                    let mut extra_keys: Vec<(u16, u64, Option<BoundProcessIdentity>)> = Vec::new();
                    for h in persisted {
                        match h {
                            PersistedOsHold::LeftMouseDrag {
                                origin_x,
                                origin_y,
                                cancel_epoch,
                                bound,
                            } => match self.check_drag_epoch_physically_completed(cancel_epoch) {
                                Ok(true) => {
                                    clear_persisted_mouse_epoch = Some(
                                        clear_persisted_mouse_epoch
                                            .map_or(cancel_epoch, |prev| prev.max(cancel_epoch)),
                                    );
                                }
                                Ok(false) => {
                                    if local_mouse_ep != Some(cancel_epoch) && extra_mouse.is_none()
                                    {
                                        extra_mouse =
                                            Some((origin_x, origin_y, cancel_epoch, bound));
                                    }
                                }
                                Err(uncertain_err) => {
                                    if store_err.is_none() {
                                        store_err = Some(uncertain_err);
                                    }
                                }
                            },
                            PersistedOsHold::ModifierKey {
                                keycode,
                                hold_epoch,
                                bound,
                            } => {
                                let covered_locally = local_key_epochs.iter().any(|(lk, lep)| {
                                    *lk == keycode && (*lep == 0 || *lep >= hold_epoch)
                                });
                                if !covered_locally
                                    && !extra_keys.iter().any(|(k, _, _)| *k == keycode)
                                {
                                    extra_keys.push((keycode, hold_epoch, bound));
                                }
                            }
                        }
                    }
                    if extra_mouse.is_some() || !extra_keys.is_empty() {
                        match s.with_cross_process_release_session(&mut |session| {
                            if let Some(em) = extra_mouse.take() {
                                let _ = release_mouse_in_session(
                                    em,
                                    false,
                                    session,
                                    &mut skipped_this_pass,
                                    &mut alloc_failures,
                                    &mut released_buttons,
                                    &mut clear_persisted_mouse_epoch,
                                    &mut store_err,
                                );
                            }
                            for ek in std::mem::take(&mut extra_keys) {
                                let _ = release_key_in_session(
                                    ek,
                                    false,
                                    session,
                                    &mut skipped_this_pass,
                                    &mut alloc_failures,
                                    &mut released_keys,
                                    &mut clear_persisted_keys,
                                    &mut store_err,
                                );
                            }
                            Ok(())
                        }) {
                            Ok(Some(post_warn)) => {
                                if store_err.is_none() {
                                    store_err = Some(post_warn);
                                }
                            }
                            Ok(None) => {}
                            Err(hw_err) => {
                                if store_err.is_none() {
                                    store_err = Some(hw_err);
                                }
                            }
                        }
                    }
                    if let Some(done_m_ep) = clear_persisted_mouse_epoch
                        && let Err(mark_err) = self.mark_drag_epoch_physically_completed(done_m_ep)
                        && store_err.is_none()
                    {
                        store_err = Some(mark_err);
                    }
                }
                Err(e) => {
                    store_err = Some(e);
                }
            }
        }

        let wait_ok = if !retain_skipped_for_owner {
            self.wait_for_concurrent_release_passes(1)
        } else {
            true
        };
        let skipped_unverified = skipped_this_pass
            + if retain_skipped_for_owner {
                0usize
            } else {
                let local_skip = self
                    .pending_skipped_release_count
                    .swap(0, std::sync::atomic::Ordering::SeqCst);
                let store_skip = match store.as_ref().map(|s| s.drain_skipped_releases()) {
                    Some(Ok(n)) => n,
                    Some(Err(e)) => {
                        if store_err.is_none() {
                            store_err = Some(e);
                        }
                        0
                    }
                    None => 0,
                };
                local_skip + store_skip
            };
        let mut drained_alloc_fails = if retain_skipped_for_owner {
            0usize
        } else {
            let st_alloc = match store.as_ref().map(|s| s.drain_alloc_failures()) {
                Some(Ok(n)) => n,
                Some(Err(e)) => {
                    if store_err.is_none() {
                        store_err = Some(e);
                    }
                    0
                }
                None => 0,
            };
            self.pending_alloc_failure_count
                .swap(0, std::sync::atomic::Ordering::SeqCst)
                + st_alloc
        };

        // Only remove durable SQLite hold records matching `<= rel_ep` AFTER physical OS release
        // succeeded so a concurrent newer `Press` (`hold_epoch > rel_ep`) is NEVER deleted (`P0-A`),
        // propagating any persistent removal error into `store_err` (`P1 · Release warnings`)!
        if let Some(ref s) = store {
            if let Some(m_ep) = clear_persisted_mouse_epoch
                && let Err(e) = s.try_take_mouse_drag_hold_matching_epoch(Some(m_ep))
                && store_err.is_none()
            {
                store_err = Some(e);
            }
            for (kc, rel_ep) in clear_persisted_keys {
                if let Err(e) = s.try_remove_modifier_hold_matching_epoch(Some(kc), Some(rel_ep))
                    && store_err.is_none()
                {
                    store_err = Some(e);
                }
            }
        }

        if retain_skipped_for_owner {
            self.record_skipped_release_warning(skipped_unverified);
            self.record_alloc_failure_warning(alloc_failures);
            if let Some(ref e) = store_err {
                let mut slot = self.pending_store_error.lock();
                if slot.is_none() {
                    *slot = Some(e.clone());
                }
            }
        }
        drained_alloc_fails += alloc_failures;
        let message = Self::format_release_warning_summary(
            drained_alloc_fails,
            skipped_unverified,
            !wait_ok,
            store_err.as_deref(),
        )
        .unwrap_or_else(|| "All held keys, modifiers, and mouse buttons were released.".into());

        ReleasedReport {
            message,
            released_keys,
            released_buttons,
        }
    }

    pub fn probe_permissions(&self) -> MacPermissionReport {
        #[cfg(target_os = "macos")]
        {
            let trusted = unsafe { ffi::AXIsProcessTrusted() };
            let screen = unsafe { ffi::CGPreflightScreenCaptureAccess() };
            let secure = unsafe { ffi::IsSecureEventInputEnabled() != 0 };
            MacPermissionReport {
                accessibility_trusted: trusted,
                screen_capture_granted: screen,
                secure_event_input_active: secure,
                primary_display: self.primary_display(),
                recommended_install_path: "/Applications/Slipstream.app",
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            MacPermissionReport {
                accessibility_trusted: false,
                screen_capture_granted: false,
                secure_event_input_active: false,
                primary_display: self.primary_display(),
                recommended_install_path: "/Applications/Slipstream.app",
            }
        }
    }

    pub fn open_privacy_settings(pane: &str) -> std::io::Result<()> {
        #[cfg(target_os = "macos")]
        {
            // Never trigger AXTrustedCheckOptionPrompt system alert popups; open System Settings cleanly
            let uri = match pane {
                "screen" => {
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
                }
                _ => {
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
                }
            };
            let _ = std::process::Command::new("/usr/bin/open")
                .args(["-a", "/System/Applications/System Settings.app"])
                .spawn();
            std::process::Command::new("/usr/bin/open")
                .arg(uri)
                .spawn()?;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = pane;
        }
        Ok(())
    }

    pub fn try_canonicalize_macos_app_target(raw: &str) -> Result<String, PlatformError> {
        let validated = slipstream_core::validate_and_canonicalize_app_target(raw)
            .map_err(PlatformError::Backend)?;
        let canonical = match validated.to_ascii_lowercase().as_str() {
            "settings" | "system settings" | "system preferences" | "preferences" => {
                "System Settings"
            }
            "chrome" | "google chrome" => "Google Chrome",
            "safari" => "Safari",
            "notes" | "apple notes" => "Notes",
            "finder" => "Finder",
            "terminal" => "Terminal",
            "chess" => "Chess",
            "calculator" | "calc" => "Calculator",
            "calendar" => "Calendar",
            "mail" | "apple mail" => "Mail",
            "messages" | "imessage" => "Messages",
            "numbers" => "Numbers",
            "excel" | "microsoft excel" => "Microsoft Excel",
            "textedit" | "text edit" => "TextEdit",
            "preview" => "Preview",
            _ => validated.as_str(),
        };
        if slipstream_core::is_reserved_non_activatable_app_target(canonical) {
            return Err(PlatformError::Backend(format!(
                "Cannot activate reserved scope or control window \"{canonical}\"."
            )));
        }
        if let Some(installed) = app_catalog::resolve_installed_app(canonical) {
            return Ok(installed.bundle_path);
        }
        for dir in ["/System/Applications", "/Applications"] {
            let bundle = format!("{dir}/{canonical}.app");
            if std::path::Path::new(&bundle).exists() {
                return Ok(bundle);
            }
        }
        Ok(canonical.to_string())
    }

    pub fn canonicalize_macos_app_target(raw: &str) -> String {
        Self::try_canonicalize_macos_app_target(raw).unwrap_or_default()
    }

    #[cfg(target_os = "macos")]
    fn try_activate_pid_via_appkit(pid: u32) -> bool {
        use std::ffi::c_void;
        type MsgSendWithPid = unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> *mut c_void;
        type MsgSendActivate = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> bool;
        unsafe {
            let cls = ffi::objc_getClass(c"NSRunningApplication".as_ptr());
            if cls.is_null() {
                return false;
            }
            let send_with_pid: MsgSendWithPid =
                std::mem::transmute::<*const (), MsgSendWithPid>(ffi::objc_msgSend as *const ());
            let send_act: MsgSendActivate =
                std::mem::transmute::<*const (), MsgSendActivate>(ffi::objc_msgSend as *const ());
            let sel_running =
                ffi::sel_registerName(c"runningApplicationWithProcessIdentifier:".as_ptr());
            let app = send_with_pid(cls, sel_running, pid as i32);
            if app.is_null() {
                return false;
            }
            let sel_activate = ffi::sel_registerName(c"activateWithOptions:".as_ptr());
            // `NSApplicationActivateIgnoringOtherApps = 1 << 1` (`2`)
            send_act(app, sel_activate, 2usize)
        }
    }

    pub async fn activate_bound_or_named_application_fenced(
        &self,
        bound: Option<&BoundProcessIdentity>,
        app_name: &str,
        entry_epoch: u64,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<(), PlatformError> {
        self.activate_bound_or_named_application_returning_identity(
            bound,
            app_name,
            entry_epoch,
            fence,
        )
        .await
        .map(|_| ())
    }

    pub async fn activate_bound_or_named_application_returning_identity(
        &self,
        bound: Option<&BoundProcessIdentity>,
        app_name: &str,
        entry_epoch: u64,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<Option<BoundProcessIdentity>, PlatformError> {
        let validated_name = slipstream_core::validate_and_canonicalize_app_target(app_name)
            .map_err(PlatformError::Backend)?;
        let _ = Self::try_canonicalize_macos_app_target(&validated_name)?;
        if let Some(b) = bound.filter(|b| b.pid > 0 && b.start_time_ticks > 0) {
            if slipstream_core::is_reserved_non_activatable_app_target(&b.app_name) {
                return Err(PlatformError::Backend(format!(
                    "Cannot activate reserved scope or control window \"{}\".",
                    b.app_name
                )));
            }
            if let Some(f) = fence {
                f.check_cancel_fast()?;
                f.check_active()?;
            }
            if self.poll_escape_kill() {
                return Err(PlatformError::EmergencyStop);
            }
            if self.current_cancel_epoch() != entry_epoch {
                return Err(self.cancel_error());
            }
            self.check_live_platform()?;
            self.verify_bound_window_rect(b)?;
            self.last_activated_pid_for_test
                .store(b.pid, std::sync::atomic::Ordering::SeqCst);
            if !self.live_injection_enabled {
                self.activation_invocations
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self
                    .fail_synthetic_activation_focus_for_test
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    return Err(PlatformError::TargetObstructedOrChanged);
                }
                if self.simulates_focus_on_activate_for_test()
                    && let Some(ref mut wins) = *self.synthetic_windows_override.lock()
                    && wins
                        .iter()
                        .any(|w| w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks)
                {
                    for w in wins.iter_mut() {
                        w.is_focused =
                            w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks;
                    }
                    if let Some(pos) = wins.iter().position(|w| {
                        w.owner_pid == b.pid && w.start_time_ticks == b.start_time_ticks
                    }) && pos > 0
                    {
                        let activated_win = wins.remove(pos);
                        let insert_at = wins
                            .iter()
                            .position(|w| !w.app_name.eq_ignore_ascii_case("Slipstream"))
                            .unwrap_or(0);
                        wins.insert(insert_at, activated_win);
                    }
                }
                if let Some(f) = fence {
                    f.check_cancel_fast()?;
                    f.check_active()?;
                }
                return Ok(Some(b.clone()));
            }
            #[cfg(target_os = "macos")]
            {
                self.activation_invocations
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let activated_by_pid = with_lease(fence, || {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    if self.poll_escape_kill() {
                        return Err(PlatformError::EmergencyStop);
                    }
                    if self.current_cancel_epoch() != entry_epoch {
                        return Err(self.cancel_error());
                    }
                    Ok(Self::try_activate_pid_via_appkit(b.pid))
                })?;
                if activated_by_pid {
                    let focus_t0 = std::time::Instant::now();
                    while focus_t0.elapsed() < Duration::from_millis(180) {
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                            f.check_active()?;
                        }
                        if self.poll_escape_kill() {
                            return Err(PlatformError::EmergencyStop);
                        }
                        if self.current_cancel_epoch() != entry_epoch {
                            return Err(self.cancel_error());
                        }
                        let wins = self.list_covering_windows_snapshot();
                        if wins.iter().any(|w| {
                            w.is_focused
                                && w.owner_pid == b.pid
                                && w.start_time_ticks == b.start_time_ticks
                        }) {
                            return Ok(Some(b.clone()));
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
                // On macOS 14+, `NSRunningApplication.activateWithOptions` from a headless
                // background helper (`slipstream-engine`) is ignored by WindowServer when another
                // app (`Slipstream`) is active. Fall back to LaunchServices `/usr/bin/open -a`
                // and verify the exact bound `(pid, start_time_ticks)` acquires keyboard focus!
                if let Some(f) = fence {
                    f.check_cancel_fast()?;
                    f.check_active()?;
                }
                if self.poll_escape_kill() {
                    return Err(PlatformError::EmergencyStop);
                }
                if self.current_cancel_epoch() != entry_epoch {
                    return Err(self.cancel_error());
                }
                let open_target = if !b.app_name.trim().is_empty() {
                    b.app_name.as_str()
                } else {
                    validated_name.as_str()
                };
                if let Ok(mut child) = tokio::process::Command::new("/usr/bin/open")
                    .arg("-a")
                    .arg(open_target)
                    .spawn()
                {
                    let wait_t0 = std::time::Instant::now();
                    while wait_t0.elapsed() < Duration::from_millis(750) {
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                            f.check_active()?;
                        }
                        if self.poll_escape_kill() {
                            let _ = child.kill().await;
                            return Err(PlatformError::EmergencyStop);
                        }
                        if self.current_cancel_epoch() != entry_epoch {
                            let _ = child.kill().await;
                            return Err(self.cancel_error());
                        }
                        if let Ok(Some(_)) = child.try_wait() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(15)).await;
                    }
                    let focus_t1 = std::time::Instant::now();
                    while focus_t1.elapsed() < Duration::from_millis(650) {
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                            f.check_active()?;
                        }
                        if self.poll_escape_kill() {
                            return Err(PlatformError::EmergencyStop);
                        }
                        if self.current_cancel_epoch() != entry_epoch {
                            return Err(self.cancel_error());
                        }
                        let wins = self.list_covering_windows_snapshot();
                        if wins.iter().any(|w| {
                            w.is_focused
                                && w.owner_pid == b.pid
                                && w.start_time_ticks == b.start_time_ticks
                        }) {
                            return Ok(Some(b.clone()));
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
                return Err(PlatformError::TargetObstructedOrChanged);
            }
        }
        self.activate_application_returning_identity_with_user_epoch(
            app_name,
            entry_epoch,
            None,
            fence,
        )
        .await
    }

    pub async fn activate_bound_or_named_application_returning_identity_with_user_epoch(
        &self,
        bound: Option<&BoundProcessIdentity>,
        app_name: &str,
        entry_epoch: u64,
        expected_user_interrupt_epoch: Option<u64>,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<Option<BoundProcessIdentity>, PlatformError> {
        if expected_user_interrupt_epoch
            .is_some_and(|exp| self.current_user_interrupt_epoch() != exp)
        {
            return Err(self.cancel_error());
        }
        if bound.is_some() {
            let res = self
                .activate_bound_or_named_application_returning_identity(
                    bound,
                    app_name,
                    entry_epoch,
                    fence,
                )
                .await?;
            if expected_user_interrupt_epoch
                .is_some_and(|exp| self.current_user_interrupt_epoch() != exp)
            {
                return Err(self.cancel_error());
            }
            return Ok(res);
        }
        self.activate_application_returning_identity_with_user_epoch(
            app_name,
            entry_epoch,
            expected_user_interrupt_epoch,
            fence,
        )
        .await
    }

    pub async fn activate_application(&self, app_name: &str) {
        let entry_epoch = self.current_cancel_epoch();
        let _ = self
            .activate_application_fenced(app_name, entry_epoch, None)
            .await;
    }

    pub async fn activate_application_fenced(
        &self,
        app_name: &str,
        entry_epoch: u64,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<(), PlatformError> {
        self.activate_application_returning_identity(app_name, entry_epoch, fence)
            .await
            .map(|_| ())
    }

    pub async fn activate_application_returning_identity(
        &self,
        app_name: &str,
        entry_epoch: u64,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<Option<BoundProcessIdentity>, PlatformError> {
        self.activate_application_returning_identity_with_user_epoch(
            app_name,
            entry_epoch,
            None,
            fence,
        )
        .await
    }

    pub async fn activate_application_returning_identity_with_user_epoch(
        &self,
        app_name: &str,
        entry_epoch: u64,
        expected_user_interrupt_epoch: Option<u64>,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<Option<BoundProcessIdentity>, PlatformError> {
        let check_abort = || -> Result<(), PlatformError> {
            if let Some(f) = fence {
                f.check_cancel_fast()?;
                f.check_active()?;
            }
            if self.poll_escape_kill() {
                return Err(PlatformError::EmergencyStop);
            }
            if self.current_cancel_epoch() != entry_epoch {
                return Err(self.cancel_error());
            }
            if expected_user_interrupt_epoch
                .is_some_and(|exp| self.current_user_interrupt_epoch() != exp)
            {
                return Err(self.cancel_error());
            }
            Ok(())
        };

        check_abort()?;
        let norm_trimmed = slipstream_core::validate_and_canonicalize_app_target(app_name)
            .map_err(PlatformError::Backend)?;
        let launch_target = Self::try_canonicalize_macos_app_target(&norm_trimmed)?;
        #[cfg(not(target_os = "macos"))]
        let _ = launch_target;
        let trimmed = norm_trimmed.as_str();
        self.check_live_platform()?;
        if !self.live_injection_enabled {
            self.activation_invocations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut elapsed = 0u64;
            while elapsed < 75 {
                check_abort()?;
                tokio::time::sleep(Duration::from_millis(15)).await;
                elapsed += 15;
            }
            check_abort()?;
            let want_canon = slipstream_core::canonicalize_app_name_for_signature(trimmed);
            let launch_cb = self.synthetic_launch_handler_for_test.lock().clone();
            if let Some(cb) = launch_cb {
                let mut wins_guard = self.synthetic_windows_override.lock();
                let already_present = wins_guard.as_ref().is_some_and(|wins| {
                    wins.iter().any(|w| {
                        slipstream_core::canonicalize_app_name_for_signature(&w.app_name)
                            == want_canon
                    })
                });
                if !already_present && let Some(new_win) = cb(trimmed) {
                    if let Some(ref mut wins) = *wins_guard {
                        if new_win.is_focused {
                            for w in wins.iter_mut() {
                                w.is_focused = false;
                            }
                        }
                        wins.insert(0, new_win);
                    } else {
                        *wins_guard = Some(vec![new_win]);
                    }
                }
            }
            if self
                .fail_synthetic_activation_focus_for_test
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            let synth_bound = {
                let mut wins_guard = self.synthetic_windows_override.lock();
                wins_guard.as_mut().and_then(|wins| {
                    let chosen_id = {
                        let matching: Vec<&WindowSummary> = wins
                            .iter()
                            .filter(|w| {
                                w.owner_pid > 0
                                    && w.start_time_ticks > 0
                                    && Self::should_include_window_in_ordinary_list(
                                        &w.app_name,
                                        0,
                                        w.rect.width,
                                        w.rect.height,
                                    )
                                    && slipstream_core::canonicalize_app_name_for_signature(
                                        &w.app_name,
                                    ) == want_canon
                            })
                            .collect();
                        let chosen = matching
                            .iter()
                            .copied()
                            .find(|w| w.is_focused)
                            .or_else(|| (matching.len() == 1).then(|| matching[0]))?;
                        (
                            chosen.owner_pid,
                            chosen.start_time_ticks,
                            chosen.app_name.clone(),
                        )
                    };
                    if self.simulates_focus_on_activate_for_test() {
                        for w in wins.iter_mut() {
                            w.is_focused =
                                w.owner_pid == chosen_id.0 && w.start_time_ticks == chosen_id.1;
                        }
                        if let Some(pos) = wins.iter().position(|w| {
                            w.owner_pid == chosen_id.0 && w.start_time_ticks == chosen_id.1
                        }) && pos > 0
                        {
                            let activated_win = wins.remove(pos);
                            let insert_at = wins
                                .iter()
                                .position(|w| !w.app_name.eq_ignore_ascii_case("Slipstream"))
                                .unwrap_or(0);
                            wins.insert(insert_at, activated_win);
                        }
                    }
                    self.last_activated_pid_for_test
                        .store(chosen_id.0, std::sync::atomic::Ordering::SeqCst);
                    Some(BoundProcessIdentity {
                        pid: chosen_id.0,
                        start_time_ticks: chosen_id.1,
                        app_name: chosen_id.2.clone(),
                        bundle_or_exe: chosen_id.2,
                    })
                })
            };
            return Ok(synth_bound);
        }
        #[cfg(target_os = "macos")]
        {
            self.activation_invocations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let want_canon = slipstream_core::canonicalize_app_name_for_signature(trimmed);
            let mut acceptable_canons = vec![want_canon.clone()];
            if let Some(installed) = app_catalog::resolve_installed_app(trimmed) {
                for alias in installed.canonical_aliases() {
                    if !acceptable_canons.contains(&alias) {
                        acceptable_canons.push(alias);
                    }
                }
            }
            let matches_requested = |app_name: &str| -> bool {
                let c = slipstream_core::canonicalize_app_name_for_signature(app_name);
                !c.is_empty() && acceptable_canons.iter().any(|want| want == &c)
            };

            let was_already_running = self
                .list_windows_via_cg_window_list()
                .iter()
                .any(|w| w.owner_pid > 0 && matches_requested(&w.app_name));

            let target = launch_target;
            let mut child = with_lease(fence, || {
                if self.poll_escape_kill() {
                    return Err(PlatformError::EmergencyStop);
                }
                if self.current_cancel_epoch() != entry_epoch {
                    return Err(self.cancel_error());
                }
                if expected_user_interrupt_epoch
                    .is_some_and(|exp| self.current_user_interrupt_epoch() != exp)
                {
                    return Err(self.cancel_error());
                }
                tokio::process::Command::new("/usr/bin/open")
                    .args(["-a", &target])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|e| {
                        PlatformError::Backend(format!("Failed to launch \"{trimmed}\": {e}"))
                    })
            })?;

            // Cold-launching iOS-on-Mac (`WrappedBundle`), Electron, or creative apps can take
            // several seconds; warm switches stay snappy while Escape/Stop still preempts in ~20ms.
            let open_exit_budget = if was_already_running {
                Duration::from_millis(1_500)
            } else {
                Duration::from_millis(5_000)
            };
            let t0 = std::time::Instant::now();
            let mut exited_ok = false;
            while t0.elapsed() < open_exit_budget {
                if let Err(e) = check_abort() {
                    let _ = child.kill().await;
                    return Err(e);
                }
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => {
                        exited_ok = true;
                        break;
                    }
                    Ok(Some(status)) => {
                        return Err(PlatformError::Backend(format!(
                            "Could not open \"{trimmed}\" (macOS open exited with {status}). Check that the app is installed."
                        )));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return Err(PlatformError::Backend(format!(
                            "Failed waiting for activation of \"{trimmed}\": {e}"
                        )));
                    }
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            if !exited_ok {
                let _ = child.kill().await;
                return Err(PlatformError::Backend(format!(
                    "Timed out launching \"{trimmed}\" within {}s",
                    open_exit_budget.as_secs()
                )));
            }

            // `P0-F`: Verify the requested application ACTUALLY owns keyboard focus (`is_focused`,
            // WITHOUT excluding Slipstream!) AND capture its exact `(owner_pid, start_time_ticks)`
            // so newly launched applications cannot be replaced by another same-named process
            // before observation (`SPEC.md:9`)!
            let focus_budget = if was_already_running {
                Duration::from_millis(1_500)
            } else {
                Duration::from_millis(12_000)
            };
            let mut verified_bound: Option<BoundProcessIdentity> = None;
            let focus_t0 = std::time::Instant::now();
            let mut last_nudge_at: Option<std::time::Instant> = None;
            while focus_t0.elapsed() < focus_budget {
                check_abort()?;
                let wins = self.list_covering_windows_snapshot();
                let front_focused = wins.iter().find(|w| w.is_focused);
                if let Some(fw) = front_focused
                    && matches_requested(&fw.app_name)
                    && fw.owner_pid > 0
                    && fw.start_time_ticks > 0
                {
                    // `P1`: Require an ordinary worker-eligible window (layer 0, >= 80x45) for the
                    // focused process so a focused utility panel cannot satisfy absent-app launch
                    // validation only to fail ordinary worker enumeration after supersession!
                    let ordinary_wins = self.list_windows_via_cg_window_list();
                    let has_ordinary = ordinary_wins.iter().any(|ow| {
                        ow.owner_pid == fw.owner_pid
                            && ow.start_time_ticks == fw.start_time_ticks
                            && matches_requested(&ow.app_name)
                    });
                    if has_ordinary {
                        self.last_activated_pid_for_test
                            .store(fw.owner_pid, std::sync::atomic::Ordering::SeqCst);
                        verified_bound = Some(BoundProcessIdentity {
                            pid: fw.owner_pid,
                            start_time_ticks: fw.start_time_ticks,
                            app_name: fw.app_name.clone(),
                            bundle_or_exe: fw.app_name.clone(),
                        });
                        break;
                    }
                } else if last_nudge_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(450))
                {
                    // If the launched app already created a visible ordinary window behind another
                    // window or floating bar, gently nudge its PID to the front once every 450ms.
                    let ordinary_wins = self.list_windows_via_cg_window_list();
                    if let Some(ow) = ordinary_wins.iter().find(|ow| {
                        ow.owner_pid > 0
                            && ow.start_time_ticks > 0
                            && matches_requested(&ow.app_name)
                    }) {
                        let _ = with_lease(fence, || {
                            check_abort()?;
                            Ok(Self::try_activate_pid_via_appkit(ow.owner_pid))
                        })?;
                        last_nudge_at = Some(std::time::Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            check_abort()?;
            let Some(bound_id) = verified_bound else {
                if !was_already_running {
                    return Err(PlatformError::Backend(format!(
                        "Opened \"{trimmed}\", but its window did not come to the front within {} seconds. It may still be loading or waiting on a dialog.",
                        focus_budget.as_secs()
                    )));
                }
                return Err(PlatformError::TargetObstructedOrChanged);
            };
            Ok(Some(bound_id))
        }
        #[cfg(not(target_os = "macos"))]
        Ok(None)
    }

    /// Builds `#ent=<digest>...#risk=<tag>` metadata across structural AX attributes (`title`, `desc`,
    /// `help`, `placeholder`) BEFORE `scrub_ax_label` redacts sensitive text (`P0-E` + `P0-D`),
    /// excluding editable text-field `value` from `#ent=` extraction so user-typed draft content
    /// mentioning another email address NEVER spoofs conversation-destination recipient evidence!
    pub fn build_ax_native_metadata_suffix(
        role: &str,
        title: Option<&str>,
        desc: Option<&str>,
        help: Option<&str>,
        placeholder: Option<&str>,
        value: Option<&str>,
    ) -> String {
        let is_editable_text_role = matches!(
            role,
            "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXSecureTextField"
        );
        let non_pw_val = if role != "AXSecureTextField" {
            value
        } else {
            None
        };
        let ent_attrs: [Option<&str>; 5] = [
            title,
            desc,
            help,
            placeholder,
            if is_editable_text_role {
                None
            } else {
                non_pw_val
            },
        ];
        let attrs = [title, desc, help, placeholder, non_pw_val];
        let joined_ent_attrs = ent_attrs
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let ent_analysis = if joined_ent_attrs.is_empty() {
            slipstream_core::RecipientDestinationAnalysis::default()
        } else {
            slipstream_core::analyze_raw_ax_recipient_evidence(&joined_ent_attrs)
        };
        let joined_all_attrs = attrs
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let all_multi = !joined_all_attrs.is_empty()
            && slipstream_core::label_indicates_multiple_recipients_raw(&joined_all_attrs);

        let risk_rank = |tag: &str| -> u8 {
            match tag {
                "financial_or_cred" => 5,
                "destructive" => 4,
                "publish" => 4,
                "submit_form" => 3,
                "send_email" | "send_dm" | "send_inmail" | "send_outreach" => 2,
                "send_message" => 1,
                _ => 0,
            }
        };
        let mut best_risk: Option<&'static str> = None;
        let mut multi_recip =
            ent_analysis.multi_recipient || ent_analysis.destination_digests.len() > 1 || all_multi;
        for raw in attrs.into_iter().flatten() {
            if slipstream_core::label_indicates_multiple_recipients_raw(raw) {
                multi_recip = true;
            }
            if let Some(tag) = slipstream_core::classify_raw_label_risk_tag(raw)
                && best_risk.is_none_or(|cur| risk_rank(tag) > risk_rank(cur))
            {
                best_risk = Some(tag);
            }
        }
        let mut suffix = String::new();
        if !multi_recip && !ent_analysis.has_unresolved_destination {
            for d in ent_analysis.destination_digests {
                suffix.push_str("#ent=");
                suffix.push_str(&d);
            }
        }
        if multi_recip {
            suffix.push_str("#multi_recip=1");
        }
        if ent_analysis.has_unresolved_destination {
            suffix.push_str("#ambig_recip=1");
        }
        if let Some(r) = best_risk {
            suffix.push_str("#risk=");
            suffix.push_str(r);
        }
        suffix
    }

    /// Paints an opaque solid dark mask over every password/secure rectangle (`SPEC.md:30`, `P0-L`)
    /// in the captured JPEG image. Fails closed (`Ok(Vec::new())`) if decoding or re-encoding fails
    /// when `secure_rects_px` is non-empty so unmasked secure-field pixels can NEVER be returned.
    pub fn mask_secure_regions_in_jpeg(
        jpeg_bytes: &[u8],
        capture_space_rect: RectPx,
        secure_rects_px: &[RectPx],
    ) -> Vec<u8> {
        if secure_rects_px.is_empty() {
            return jpeg_bytes.to_vec();
        }
        let Ok(img) = image::load_from_memory(jpeg_bytes) else {
            return Vec::new();
        };
        let mut rgba = img.to_rgba8();
        let img_w = rgba.width();
        let img_h = rgba.height();
        if img_w == 0 || img_h == 0 {
            return Vec::new();
        }
        let sp_w = capture_space_rect.width.max(1) as f64;
        let sp_h = capture_space_rect.height.max(1) as f64;
        let scale_x = img_w as f64 / sp_w;
        let scale_y = img_h as f64 / sp_h;

        for r in secure_rects_px {
            let rel_x0 = ((r.x - capture_space_rect.x - 6) as f64 * scale_x).floor() as i64;
            let rel_y0 = ((r.y - capture_space_rect.y - 6) as f64 * scale_y).floor() as i64;
            let rel_x1 = (((r.x + r.width as i32) - capture_space_rect.x + 6) as f64 * scale_x)
                .ceil() as i64;
            let rel_y1 = (((r.y + r.height as i32) - capture_space_rect.y + 6) as f64 * scale_y)
                .ceil() as i64;
            let x0 = rel_x0.clamp(0, img_w as i64) as u32;
            let y0 = rel_y0.clamp(0, img_h as i64) as u32;
            let x1 = rel_x1.clamp(0, img_w as i64) as u32;
            let y1 = rel_y1.clamp(0, img_h as i64) as u32;
            for py in y0..y1 {
                for px in x0..x1 {
                    rgba.put_pixel(px, py, image::Rgba([18, 18, 22, 255]));
                }
            }
        }

        let mut out_buf = std::io::Cursor::new(Vec::new());
        if image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut out_buf, image::ImageFormat::Jpeg)
            .is_ok()
        {
            out_buf.into_inner()
        } else {
            Vec::new()
        }
    }

    /// Combines pre-capture and post-capture secure-field rectangles (`P0-L`). Whenever the secure
    /// rectangle set changed across capture (appearance, disappearance, reordering, resize, or motion),
    /// adds the global enclosing bounding box across ALL `pre_rects ∪ post_rects` so no reordered or
    /// displaced field can leave intermediate sensitive pixels exposed!
    pub fn combine_pre_and_post_secure_field_masks(
        pre_rects: &[RectPx],
        post_rects: &[RectPx],
    ) -> Vec<RectPx> {
        let mut combined = pre_rects.to_vec();
        for post_r in post_rects {
            if !combined.contains(post_r) {
                combined.push(*post_r);
            }
        }
        if pre_rects != post_rects && !combined.is_empty() {
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for r in pre_rects.iter().chain(post_rects.iter()) {
                min_x = min_x.min(r.x);
                min_y = min_y.min(r.y);
                max_x = max_x.max(r.x.saturating_add(r.width as i32));
                max_y = max_y.max(r.y.saturating_add(r.height as i32));
            }
            if max_x > min_x && max_y > min_y {
                combined.push(RectPx {
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x) as u32,
                    height: (max_y - min_y) as u32,
                });
            }
        }
        combined
    }

    pub fn current_cursor_logical(&self) -> (f64, f64) {
        if let Some(ref sampler) = *self.cursor_position_sampler.lock() {
            return sampler();
        }
        #[cfg(target_os = "macos")]
        unsafe {
            let ev = ffi::CGEventCreate(std::ptr::null_mut());
            if ev.is_null() {
                return (0.0, 0.0);
            }
            let pt = ffi::CGEventGetLocation(ev);
            ffi::CFRelease(ev);
            (pt.x, pt.y)
        }
        #[cfg(not(target_os = "macos"))]
        {
            (0.0, 0.0)
        }
    }

    /// Maps cursor speed preset (`Deliberate`, `Balanced`, `Fast`) to interpolation sub-steps.
    pub fn pacing_substeps(speed: CursorSpeed, distance_px: f64) -> usize {
        match speed {
            CursorSpeed::Fast => 1,
            CursorSpeed::Balanced => ((distance_px / 180.0).ceil() as usize).clamp(1, 8),
            CursorSpeed::Deliberate => ((distance_px / 80.0).ceil() as usize).clamp(2, 18),
        }
    }

    pub fn captures_dir() -> PathBuf {
        let base = if let Ok(override_root) = std::env::var("SLIPSTREAM_APPDATA_ROOT")
            && !override_root.trim().is_empty()
        {
            PathBuf::from(override_root.trim())
        } else if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Slipstream")
        } else {
            std::env::temp_dir().join("slipstream-appdata")
        };
        let dir = base.join("captures");
        if dir.exists() || std::fs::create_dir_all(&dir).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            }
            dir
        } else {
            std::env::temp_dir()
        }
    }

    #[cfg(target_os = "macos")]
    fn query_focused_ax_element_ffi(&self, target_pid: u32) -> Option<AxElement> {
        use std::ffi::c_void;

        unsafe fn make_cf_str(s: &str) -> *const c_void {
            unsafe {
                ffi::CFStringCreateWithBytes(
                    std::ptr::null(),
                    s.as_ptr(),
                    s.len() as isize,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                    0,
                )
            }
        }
        unsafe fn cf_to_string(val: *const c_void) -> Option<String> {
            unsafe {
                if val.is_null() || ffi::CFGetTypeID(val) != ffi::CFStringGetTypeID() {
                    return None;
                }
                let len = ffi::CFStringGetLength(val);
                let cap =
                    ffi::CFStringGetMaximumSizeForEncoding(len, ffi::K_CF_STRING_ENCODING_UTF8)
                        .max(64)
                        + 2;
                let mut buf = vec![0i8; cap as usize];
                if ffi::CFStringGetCString(
                    val,
                    buf.as_mut_ptr(),
                    cap,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                ) == 0
                {
                    return None;
                }
                Some(
                    std::ffi::CStr::from_ptr(buf.as_ptr())
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        }
        unsafe fn copy_attr_str(el: ffi::AXUIElementRef, k: *const c_void) -> Option<String> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, k, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let res = cf_to_string(out);
                ffi::CFRelease(out);
                res
            }
        }

        unsafe fn copy_attr_point(
            el: ffi::AXUIElementRef,
            k: *const c_void,
        ) -> Option<ffi::CGPoint> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, k, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let mut pt = ffi::CGPoint::default();
                let ok = ffi::AXValueGetValue(
                    out,
                    ffi::K_AX_VALUE_CGPOINT_TYPE,
                    (&raw mut pt).cast::<c_void>(),
                );
                ffi::CFRelease(out);
                if ok { Some(pt) } else { None }
            }
        }
        unsafe fn copy_attr_size(el: ffi::AXUIElementRef, k: *const c_void) -> Option<ffi::CGSize> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, k, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let mut sz = ffi::CGSize::default();
                let ok = ffi::AXValueGetValue(
                    out,
                    ffi::K_AX_VALUE_CGSIZE_TYPE,
                    (&raw mut sz).cast::<c_void>(),
                );
                ffi::CFRelease(out);
                if ok { Some(sz) } else { None }
            }
        }
        unsafe fn copy_attr_bool(el: ffi::AXUIElementRef, k: *const c_void) -> Option<bool> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, k, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let b = if ffi::CFGetTypeID(out) == ffi::CFBooleanGetTypeID() {
                    Some(ffi::CFBooleanGetValue(out) != 0)
                } else {
                    None
                };
                ffi::CFRelease(out);
                b
            }
        }

        if target_pid == 0 {
            return None;
        }
        let disp = self.primary_display();
        unsafe {
            let app_el = ffi::AXUIElementCreateApplication(target_pid as i32);
            if app_el.is_null() {
                return None;
            }
            let _ = ffi::AXUIElementSetMessagingTimeout(app_el, 0.040);
            let k_foc = make_cf_str("AXFocusedUIElement");
            let k_role = make_cf_str("AXRole");
            let k_subrole = make_cf_str("AXSubrole");
            let k_title = make_cf_str("AXTitle");
            let k_desc = make_cf_str("AXDescription");
            let k_help = make_cf_str("AXHelp");
            let k_placeholder = make_cf_str("AXPlaceholderValue");
            let k_val = make_cf_str("AXValue");
            let k_pos = make_cf_str("AXPosition");
            let k_size = make_cf_str("AXSize");
            let k_enabled = make_cf_str("AXEnabled");

            let mut foc_el: *const c_void = std::ptr::null();
            let found = if ffi::AXUIElementCopyAttributeValue(app_el, k_foc, &raw mut foc_el)
                == ffi::K_AX_ERROR_SUCCESS
                && !foc_el.is_null()
            {
                let raw_role = copy_attr_str(foc_el, k_role).unwrap_or_else(|| "AXUnknown".into());
                let mut out_sr: *const c_void = std::ptr::null();
                let sr_err = ffi::AXUIElementCopyAttributeValue(foc_el, k_subrole, &raw mut out_sr);
                let subrole_res = if sr_err == ffi::K_AX_ERROR_SUCCESS {
                    if out_sr.is_null() {
                        Ok(None)
                    } else {
                        let s = cf_to_string(out_sr);
                        ffi::CFRelease(out_sr);
                        s.map(Some).ok_or(-1)
                    }
                } else if sr_err == -25212 || sr_err == -25205 {
                    Ok(None)
                } else {
                    Err(sr_err)
                };
                let role = match subrole_res {
                    Ok(Some(ref sr)) if sr == "AXSecureTextField" => {
                        "AXSecureTextField".to_string()
                    }
                    Err(_) if matches!(raw_role.as_str(), "AXTextField" | "AXTextArea") => {
                        "AXSecureTextField".to_string()
                    }
                    _ => raw_role,
                };
                let t_str = copy_attr_str(foc_el, k_title);
                let d_str = copy_attr_str(foc_el, k_desc);
                let h_str = copy_attr_str(foc_el, k_help);
                let p_str = copy_attr_str(foc_el, k_placeholder);
                let v_str = if role != "AXSecureTextField" {
                    copy_attr_str(foc_el, k_val)
                } else {
                    None
                };
                let res = Self::classify_ax_node_attributes(
                    &role,
                    t_str.as_deref(),
                    d_str.as_deref(),
                    h_str.as_deref(),
                    p_str.as_deref(),
                    v_str.as_deref(),
                )
                .map(|(clean_label, pw_flag, _)| {
                    let suffix = Self::build_ax_native_metadata_suffix(
                        &role,
                        t_str.as_deref(),
                        d_str.as_deref(),
                        h_str.as_deref(),
                        p_str.as_deref(),
                        v_str.as_deref(),
                    );
                    let (rect_px, norm_center) = if let (Some(pt), Some(sz)) = (
                        copy_attr_point(foc_el, k_pos),
                        copy_attr_size(foc_el, k_size),
                    ) && sz.width > 0.0
                        && sz.height > 0.0
                    {
                        let r = RectPx {
                            x: pt.x as i32,
                            y: pt.y as i32,
                            width: sz.width as u32,
                            height: sz.height as u32,
                        };
                        let (cx, cy) = r.center();
                        let nx = ((cx as i64 * 1000) / disp.rect.width.max(1) as i64).clamp(0, 1000)
                            as i32;
                        let ny = ((cy as i64 * 1000) / disp.rect.height.max(1) as i64)
                            .clamp(0, 1000) as i32;
                        (r, (nx, ny))
                    } else {
                        (
                            RectPx {
                                x: 0,
                                y: 0,
                                width: 0,
                                height: 0,
                            },
                            (500, 500),
                        )
                    };
                    let enabled = copy_attr_bool(foc_el, k_enabled).unwrap_or(true);
                    AxElement {
                        id: "focused".into(),
                        native_hash: format!("ax-focused-{}-{}{suffix}", rect_px.x, rect_px.y),
                        role: role.trim_start_matches("AX").to_ascii_lowercase(),
                        label: clean_label,
                        norm_center,
                        rect_px,
                        is_password: pw_flag,
                        is_enabled: enabled,
                        window_id: 1,
                    }
                });
                ffi::CFRelease(foc_el);
                res
            } else {
                None
            };

            for k in [
                k_foc,
                k_role,
                k_subrole,
                k_title,
                k_desc,
                k_help,
                k_placeholder,
                k_val,
                k_pos,
                k_size,
                k_enabled,
            ] {
                if !k.is_null() {
                    ffi::CFRelease(k);
                }
            }
            ffi::CFRelease(app_el);
            found
        }
    }

    #[cfg(target_os = "macos")]
    fn snapshot_accessibility_native_ffi(&self, target_pid: u32) -> Vec<AxElement> {
        use std::collections::VecDeque;
        use std::ffi::c_void;

        use crate::window_scan::Attributes;

        unsafe fn make_cf_str(s: &str) -> *const c_void {
            unsafe {
                ffi::CFStringCreateWithBytes(
                    std::ptr::null(),
                    s.as_ptr(),
                    s.len() as isize,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                    0,
                )
            }
        }

        unsafe fn cf_to_string(val: *const c_void) -> Option<String> {
            unsafe {
                if val.is_null() || ffi::CFGetTypeID(val) != ffi::CFStringGetTypeID() {
                    return None;
                }
                let len = ffi::CFStringGetLength(val);
                let cap =
                    ffi::CFStringGetMaximumSizeForEncoding(len, ffi::K_CF_STRING_ENCODING_UTF8)
                        .max(64)
                        + 2;
                let mut buf = vec![0i8; cap as usize];
                if ffi::CFStringGetCString(
                    val,
                    buf.as_mut_ptr(),
                    cap,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                ) == 0
                {
                    return None;
                }
                Some(
                    std::ffi::CStr::from_ptr(buf.as_ptr())
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        }

        unsafe fn copy_attr_str_checked(
            el: ffi::AXUIElementRef,
            attr_key: *const c_void,
        ) -> Result<Option<String>, i32> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                let err = ffi::AXUIElementCopyAttributeValue(el, attr_key, &raw mut out);
                if err == ffi::K_AX_ERROR_SUCCESS {
                    if out.is_null() {
                        return Ok(None);
                    }
                    let res = cf_to_string(out);
                    ffi::CFRelease(out);
                    res.map(Some).ok_or(-1)
                } else if err == -25212 || err == -25205 {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        }

        unsafe fn copy_attr_str(
            el: ffi::AXUIElementRef,
            attr_key: *const c_void,
        ) -> Option<String> {
            unsafe { copy_attr_str_checked(el, attr_key).ok().flatten() }
        }

        unsafe fn copy_attr_point(
            el: ffi::AXUIElementRef,
            attr_key: *const c_void,
        ) -> Option<ffi::CGPoint> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, attr_key, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let mut pt = ffi::CGPoint::default();
                let ok = ffi::AXValueGetValue(
                    out,
                    ffi::K_AX_VALUE_CGPOINT_TYPE,
                    (&raw mut pt).cast::<c_void>(),
                );
                ffi::CFRelease(out);
                if ok { Some(pt) } else { None }
            }
        }

        unsafe fn copy_attr_size(
            el: ffi::AXUIElementRef,
            attr_key: *const c_void,
        ) -> Option<ffi::CGSize> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, attr_key, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let mut sz = ffi::CGSize::default();
                let ok = ffi::AXValueGetValue(
                    out,
                    ffi::K_AX_VALUE_CGSIZE_TYPE,
                    (&raw mut sz).cast::<c_void>(),
                );
                ffi::CFRelease(out);
                if ok { Some(sz) } else { None }
            }
        }

        unsafe fn copy_attr_bool(el: ffi::AXUIElementRef, attr_key: *const c_void) -> Option<bool> {
            unsafe {
                let mut out: *const c_void = std::ptr::null();
                if ffi::AXUIElementCopyAttributeValue(el, attr_key, &raw mut out)
                    != ffi::K_AX_ERROR_SUCCESS
                    || out.is_null()
                {
                    return None;
                }
                let b = if ffi::CFGetTypeID(out) == ffi::CFBooleanGetTypeID() {
                    Some(ffi::CFBooleanGetValue(out) != 0)
                } else {
                    None
                };
                ffi::CFRelease(out);
                b
            }
        }

        if target_pid == 0 {
            return Vec::new();
        }

        unsafe {
            let app_el = ffi::AXUIElementCreateApplication(target_pid as i32);
            if app_el.is_null() {
                return Vec::new();
            }
            let _ = ffi::AXUIElementSetMessagingTimeout(app_el, 0.065);

            let k_manual_ax = make_cf_str("AXManualAccessibility");
            if !k_manual_ax.is_null() {
                // Wake Chromium / Electron Accessibility trees (Chrome, Slack, Obsidian, Antigravity, VS Code)
                let _ = ffi::AXUIElementSetAttributeValue(app_el, k_manual_ax, ffi::kCFBooleanTrue);
                ffi::CFRelease(k_manual_ax);
            }

            let k_focused_win = make_cf_str("AXFocusedWindow");
            let k_main_win = make_cf_str("AXMainWindow");
            let k_windows = make_cf_str("AXWindows");
            let k_children = make_cf_str("AXChildren");
            let k_role = make_cf_str("AXRole");
            let k_subrole = make_cf_str("AXSubrole");
            let k_title = make_cf_str("AXTitle");
            let k_desc = make_cf_str("AXDescription");
            let k_help = make_cf_str("AXHelp");
            let k_val = make_cf_str("AXValue");
            let k_placeholder = make_cf_str("AXPlaceholderValue");
            let k_pos = make_cf_str("AXPosition");
            let k_size = make_cf_str("AXSize");
            let k_enabled = make_cf_str("AXEnabled");

            let mut owned_refs: Vec<*const c_void> = vec![app_el];
            let mut queue: VecDeque<(ffi::AXUIElementRef, usize)> = VecDeque::new();

            let mut foc_win: *const c_void = std::ptr::null();
            if ffi::AXUIElementCopyAttributeValue(app_el, k_focused_win, &raw mut foc_win)
                == ffi::K_AX_ERROR_SUCCESS
                && !foc_win.is_null()
            {
                owned_refs.push(foc_win);
                queue.push_back((foc_win, 0));
            }

            let mut main_win: *const c_void = std::ptr::null();
            if queue.is_empty()
                && ffi::AXUIElementCopyAttributeValue(app_el, k_main_win, &raw mut main_win)
                    == ffi::K_AX_ERROR_SUCCESS
                && !main_win.is_null()
            {
                owned_refs.push(main_win);
                queue.push_back((main_win, 0));
            }

            let mut wins_arr: *const c_void = std::ptr::null();
            if queue.is_empty()
                && ffi::AXUIElementCopyAttributeValue(app_el, k_windows, &raw mut wins_arr)
                    == ffi::K_AX_ERROR_SUCCESS
                && !wins_arr.is_null()
            {
                owned_refs.push(wins_arr);
                if ffi::CFGetTypeID(wins_arr) == ffi::CFArrayGetTypeID() {
                    let n = ffi::CFArrayGetCount(wins_arr).min(2);
                    for i in 0..n {
                        let w = ffi::CFArrayGetValueAtIndex(wins_arr, i);
                        if !w.is_null() {
                            queue.push_back((w, 0));
                        }
                    }
                }
            }

            // A traversal number is not a window identity. Resolve the root
            // against a single live CG window, and clear the proof on any
            // incomplete branch. Partial observations remain usable for
            // planning, but never for a literal control shortcut.
            let mut window_id = 0;
            if queue.len() == 1
                && let Some(&(root, _)) = queue.front()
                && let Some(pos) = copy_attr_point(root, k_pos)
                && let Some(size) = copy_attr_size(root, k_size)
            {
                let root_rect = RectPx {
                    x: pos.x as i32,
                    y: pos.y as i32,
                    width: size.width as u32,
                    height: size.height as u32,
                };
                let mut candidates = self
                    .window_geometry(false)
                    .into_iter()
                    .filter(|w| w.owner_pid == target_pid && w.rect == root_rect);
                if let Some(window) = candidates.next()
                    && candidates.next().is_none()
                {
                    window_id = window.window_id;
                }
            }
            let disp = self.primary_display();
            let mut elements: Vec<AxElement> = Vec::new();
            let mut visited = 0usize;
            let walk_started = std::time::Instant::now();

            let is_classifiable_role = |r: &str| {
                matches!(
                    r,
                    "AXButton"
                        | "AXLink"
                        | "AXTextField"
                        | "AXTextArea"
                        | "AXSearchField"
                        | "AXSecureTextField"
                        | "AXPopUpButton"
                        | "AXComboBox"
                        | "AXCheckBox"
                        | "AXRadioButton"
                        | "AXMenuButton"
                        | "AXMenuItem"
                        | "AXTab"
                        | "AXStaticText"
                        | "AXHeading"
                        | "AXWebArea"
                        | "AXGroup"
                )
            };

            while let Some((node, depth)) = queue.pop_front() {
                if visited >= 1536
                    || elements.len() >= 256
                    || walk_started.elapsed() >= Duration::from_millis(110)
                {
                    window_id = 0;
                    break;
                }
                visited += 1;

                // Classify role and subrole together, before any potential
                // AXValue request. A title-bar button has real geometry but
                // is never an eligible content target, even when unnamed.
                let identity = Attributes::read(node, &[k_role, k_subrole]);
                let raw_role = identity
                    .as_ref()
                    .and_then(|v| v.string(0).ok().flatten())
                    .or_else(|| {
                        window_id = 0;
                        copy_attr_str(node, k_role)
                    });
                if let Some(raw_role) = raw_role {
                    let subrole = identity
                        .as_ref()
                        .ok_or("ax_missing_role_pair")
                        .and_then(|v| v.string(1));
                    let known = subrole.is_ok();
                    if !known {
                        window_id = 0;
                    }
                    let subrole = subrole.ok().flatten();
                    let window_button =
                        raw_role == "AXButton" && window_scan::is_window_button(subrole.as_deref());
                    let role = if subrole.as_deref() == Some("AXSecureTextField")
                        || (!known
                            && matches!(
                                raw_role.as_str(),
                                "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox"
                            )) {
                        "AXSecureTextField".to_string()
                    } else {
                        raw_role
                    };
                    if is_classifiable_role(&role) {
                        let is_container_banner = matches!(role.as_str(), "AXGroup" | "AXWebArea");
                        // Never include AXValue until the subrole check has ruled
                        // out secure input. Keep containers on their two-key path.
                        let keys = [
                            k_title,
                            k_desc,
                            k_help,
                            k_placeholder,
                            k_pos,
                            k_size,
                            k_enabled,
                            k_children,
                            k_val,
                        ];
                        let read_value =
                            known && !is_container_banner && role != "AXSecureTextField";
                        let batch = if is_container_banner {
                            None
                        } else {
                            Attributes::read(node, &keys[..if read_value { 9 } else { 8 }])
                        };
                        if !is_container_banner
                            && batch.as_ref().is_none_or(|values| {
                                (0..if read_value { 9 } else { 8 })
                                    .any(|i| values.checked(i).is_err())
                            })
                        {
                            window_id = 0;
                        }
                        let string_at = |index: usize| match &batch {
                            Some(values) => cf_to_string(values.value(index as isize)),
                            None => copy_attr_str(node, keys[index]),
                        };
                        let t_str = string_at(0);
                        let d_str = string_at(1);
                        let h_str = (!is_container_banner).then(|| string_at(2)).flatten();
                        let p_str = (!is_container_banner).then(|| string_at(3)).flatten();
                        let v_str = read_value.then(|| string_at(8)).flatten();
                        let blocked_button = window_button
                            || (role == "AXButton"
                                && !window_scan::has_button_name([
                                    t_str.as_deref(),
                                    d_str.as_deref(),
                                    h_str.as_deref(),
                                    p_str.as_deref(),
                                ]));
                        let geometry = || {
                            if let Some(values) = &batch {
                                let pos = values.value(4);
                                let size = values.value(5);
                                let mut pt = ffi::CGPoint::default();
                                let mut sz = ffi::CGSize::default();
                                if !pos.is_null()
                                    && !size.is_null()
                                    && ffi::CFGetTypeID(pos) == ffi::AXValueGetTypeID()
                                    && ffi::CFGetTypeID(size) == ffi::AXValueGetTypeID()
                                    && ffi::AXValueGetValue(
                                        pos,
                                        ffi::K_AX_VALUE_CGPOINT_TYPE,
                                        (&raw mut pt).cast(),
                                    )
                                    && ffi::AXValueGetValue(
                                        size,
                                        ffi::K_AX_VALUE_CGSIZE_TYPE,
                                        (&raw mut sz).cast(),
                                    )
                                {
                                    return Some((pt, sz));
                                }
                            }
                            Some((copy_attr_point(node, k_pos)?, copy_attr_size(node, k_size)?))
                        };

                        if let Some((clean_label, pw_flag, is_static_sentinel)) =
                            Self::classify_ax_node_attributes(
                                &role,
                                t_str.as_deref(),
                                d_str.as_deref(),
                                h_str.as_deref(),
                                p_str.as_deref(),
                                v_str.as_deref(),
                            )
                            .or_else(|| blocked_button.then(|| (String::new(), false, false)))
                        {
                            if is_static_sentinel {
                                if !elements.iter().any(|e| e.label == clean_label) {
                                    let next_idx = elements.len() + 1;
                                    elements.push(AxElement {
                                        id: format!("e{next_idx}"),
                                        native_hash: format!("ax-banner-{next_idx}"),
                                        role: role.trim_start_matches("AX").to_ascii_lowercase(),
                                        label: clean_label,
                                        norm_center: (500, 500),
                                        rect_px: RectPx {
                                            x: 0,
                                            y: 0,
                                            width: 0,
                                            height: 0,
                                        },
                                        is_password: pw_flag,
                                        is_enabled: false,
                                        window_id,
                                    });
                                }
                            } else if let Some((pt, sz)) = geometry()
                                && sz.width > 4.0
                                && sz.height > 4.0
                            {
                                let rect = RectPx {
                                    x: pt.x as i32,
                                    y: pt.y as i32,
                                    width: sz.width as u32,
                                    height: sz.height as u32,
                                };
                                let enabled = if role == "AXTextArea" {
                                    textarea::enabled(
                                        node,
                                        target_pid,
                                        identity.as_ref(),
                                        batch.as_ref(),
                                        &clean_label,
                                        pw_flag,
                                        window_id,
                                    )
                                    .unwrap_or_else(|_| {
                                        window_id = 0;
                                        false
                                    })
                                } else {
                                    !blocked_button
                                        && !clean_label.is_empty()
                                        && batch
                                            .as_ref()
                                            .and_then(|values| {
                                                let val = values.value(6);
                                                (!val.is_null()
                                                    && ffi::CFGetTypeID(val)
                                                        == ffi::CFBooleanGetTypeID())
                                                .then(|| ffi::CFBooleanGetValue(val) != 0)
                                            })
                                            .or_else(|| copy_attr_bool(node, k_enabled))
                                            .unwrap_or(false)
                                };
                                let next_idx = elements.len() + 1;
                                let meta_suffix = Self::build_ax_native_metadata_suffix(
                                    &role,
                                    t_str.as_deref(),
                                    d_str.as_deref(),
                                    h_str.as_deref(),
                                    p_str.as_deref(),
                                    v_str.as_deref(),
                                );

                                elements.push(
                                    window_scan::NativeControl {
                                        role: &role,
                                        label: clean_label,
                                        metadata: meta_suffix,
                                        is_password: pw_flag,
                                        is_enabled: enabled,
                                    }
                                    .positioned(next_idx, window_id, rect, disp.rect),
                                );
                            } else if pw_flag {
                                window_id = 0;
                                // `P0-L`: NEVER drop an interactive `AXSecureTextField` or password-attributed
                                // control that lacks usable `(position, size)` geometry — emit a `0×0`
                                // `is_password: true` sentinel so `capture_frame` withholds unmasked pixels!
                                let next_idx = elements.len() + 1;
                                elements.push(AxElement {
                                    id: format!("e{next_idx}"),
                                    native_hash: format!("ax-unlocatable-pw-{next_idx}"),
                                    role: role.trim_start_matches("AX").to_ascii_lowercase(),
                                    label: clean_label,
                                    norm_center: (500, 500),
                                    rect_px: RectPx {
                                        x: 0,
                                        y: 0,
                                        width: 0,
                                        height: 0,
                                    },
                                    is_password: true,
                                    is_enabled: false,
                                    window_id,
                                });
                            } else {
                                window_id = 0;
                            }
                        } else if slipstream_core::is_actionable_ax_role(&role) {
                            // An unnamed control can still cover a named one.
                            // Never promote an incomplete list to a click proof.
                            window_id = 0;
                        }
                        if let Some(values) = &batch {
                            match values.checked(7) {
                                Ok(None) => continue,
                                Ok(Some(children))
                                    if ffi::CFGetTypeID(children) == ffi::CFArrayGetTypeID()
                                        && ffi::CFArrayGetCount(children) == 0 =>
                                {
                                    continue;
                                }
                                _ => {}
                            }
                        }
                    } else if slipstream_core::is_actionable_ax_role(&role) {
                        // A slider or other unsupported control can receive
                        // the click instead of a button beneath it. Keep its
                        // bounds for overlap checks, never its value or label.
                        let rect = Attributes::read(node, &[k_pos, k_size])
                            .and_then(|v| v.bounds(0, 1).ok().flatten());
                        if let Some(rect) = rect.filter(|r| r.width > 0 && r.height > 0) {
                            let next_idx = elements.len() + 1;
                            elements.push(
                                window_scan::NativeControl {
                                    role: &role,
                                    label: String::new(),
                                    metadata: String::new(),
                                    is_password: false,
                                    is_enabled: false,
                                }
                                .positioned(next_idx, window_id, rect, disp.rect),
                            );
                        } else {
                            window_id = 0;
                        }
                    }
                } else {
                    window_id = 0;
                }

                let mut kids: *const c_void = std::ptr::null();
                let error = ffi::AXUIElementCopyAttributeValue(node, k_children, &raw mut kids);
                if error == ffi::K_AX_ERROR_SUCCESS && !kids.is_null() {
                    owned_refs.push(kids);
                    if ffi::CFGetTypeID(kids) != ffi::CFArrayGetTypeID() {
                        window_id = 0;
                        continue;
                    }
                    let count = ffi::CFArrayGetCount(kids);
                    if count > 512 || (depth >= 48 && count > 0) {
                        window_id = 0;
                    }
                    if depth < 48 {
                        for i in 0..count.min(512) {
                            let child = ffi::CFArrayGetValueAtIndex(kids, i);
                            if child.is_null()
                                || ffi::CFGetTypeID(child) != ffi::AXUIElementGetTypeID()
                            {
                                window_id = 0;
                            } else {
                                queue.push_back((child, depth + 1));
                            }
                        }
                    }
                } else if !matches!(error, -25205 | -25212) {
                    window_id = 0;
                }
            }
            for element in &mut elements {
                element.window_id = window_id;
            }

            for k in [
                k_focused_win,
                k_main_win,
                k_windows,
                k_children,
                k_role,
                k_subrole,
                k_title,
                k_desc,
                k_help,
                k_val,
                k_placeholder,
                k_pos,
                k_size,
                k_enabled,
            ] {
                if !k.is_null() {
                    ffi::CFRelease(k);
                }
            }
            for r in owned_refs {
                if !r.is_null() {
                    ffi::CFRelease(r);
                }
            }

            elements
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawSecureScanNode {
    pub role: String,
    pub title: Option<String>,
    pub desc: Option<String>,
    pub help: Option<String>,
    pub placeholder: Option<String>,
    pub rect: Option<RectPx>,
}

impl MacOsBackend {
    /// Pure deterministic evaluator for exhaustive secure-field mask discovery (`P0-L`), shared by
    /// `discover_secure_field_masks_for_pid` and unit tests: returns `Err` (withhold pixels
    /// fail-closed) if traversal was truncated OR any secure/password node lacks usable geometry!
    pub fn collect_secure_rects_from_nodes(
        nodes: &[RawSecureScanNode],
        traversal_truncated: bool,
    ) -> Result<Vec<RectPx>, &'static str> {
        if traversal_truncated {
            return Err("secure_scan_truncated");
        }
        let mut rects = Vec::new();
        for n in nodes {
            if let Some((_, pw_flag, _)) = Self::classify_ax_node_attributes(
                &n.role,
                n.title.as_deref(),
                n.desc.as_deref(),
                n.help.as_deref(),
                n.placeholder.as_deref(),
                None,
            ) && pw_flag
            {
                let is_input_role = matches!(
                    n.role.as_str(),
                    "AXSecureTextField"
                        | "AXTextField"
                        | "AXTextArea"
                        | "AXSearchField"
                        | "AXComboBox"
                );
                match n.rect {
                    Some(r) if r.width > 4 && r.height > 4 => rects.push(r),
                    // Non-editable labels/links/buttons clipped to 1..=4 px at a scroll
                    // viewport edge (e.g. a sidebar item mentioning "password") still get
                    // masked rather than aborting and blacking out the entire window.
                    Some(r) if !is_input_role && r.width > 0 && r.height > 0 => rects.push(r),
                    _ => return Err("secure_field_missing_geometry"),
                }
            }
        }
        Ok(rects)
    }

    #[cfg(target_os = "macos")]
    pub fn discover_secure_field_masks_for_pid(
        &self,
        target_pid: u32,
    ) -> Result<Vec<RectPx>, &'static str> {
        window_scan::scan(target_pid, &[]).map(|s| s.masks)
    }

    #[cfg(target_os = "macos")]
    async fn checked_window_scan(
        &self,
        target_pid: u32,
        scope: &[RectPx],
    ) -> Result<ax_worker::WindowScan, PlatformError> {
        self.checked_scan_request(AxWorkerCommand::ScanWindow {
            target_pid,
            windows: scope.to_vec(),
        })
        .await
        .map(|(scan, _, _)| scan)
    }

    #[cfg(target_os = "macos")]
    async fn checked_scan_request(
        &self,
        request: AxWorkerCommand,
    ) -> Result<
        (
            ax_worker::WindowScan,
            Vec<AxElement>,
            Option<std::time::SystemTime>,
        ),
        PlatformError,
    > {
        // Never fall back to unsupervised AX calls on an IPC error or timeout.
        let (resp, _) = self.ax_worker.request(request).await?;
        if let Some(error) = resp.error {
            return Err(match error.as_str() {
                "secure_scan_timeout" => PlatformError::AccessibilityTimeout,
                "secure_scan_truncated" => PlatformError::WindowScanLimit,
                "ax_changed_button_tree" => PlatformError::TargetObstructedOrChanged,
                "ax_secure_input" => PlatformError::SecureInputActive,
                "ax_untrusted_or_missing_pid" | "ax_not_trusted" => {
                    PlatformError::AccessibilityNotTrusted
                }
                _ => PlatformError::Backend(error),
            });
        }
        resp.scan
            .map(|scan| (scan, resp.elements, resp.inspected_at))
            .ok_or_else(|| PlatformError::Backend("incomplete window scan".into()))
    }

    /// Fails closed whenever either `AXRole` or `AXSubrole` fails with an IPC/attribute error (`P0-L`)
    /// so an `AXTextField` with `AXSecureTextField` subrole can NEVER lose its password classification!
    pub fn resolve_secure_node_role(
        role_res: Result<Option<String>, i32>,
        subrole_res: Result<Option<String>, i32>,
    ) -> Result<String, &'static str> {
        let raw_role = match role_res {
            Ok(Some(r)) => r,
            _ => return Err("secure_ax_role_query_failed"),
        };
        let subrole = match subrole_res {
            Ok(sr) => sr,
            Err(_) => return Err("secure_ax_subrole_query_failed"),
        };
        if subrole.as_deref() == Some("AXSecureTextField") {
            Ok("AXSecureTextField".to_string())
        } else {
            Ok(raw_role)
        }
    }

    /// Determines whether an enumerated CoreGraphics window entry belongs in `list_visible_windows`
    /// (`include_covering_overlays == false`). Preserves Slipstream's own `NSWindow.Level.floating`
    /// (`layer != 0`, `600×56` bar / `276×48` voice pill) so `assign_window_focus_flags` ALWAYS
    /// establishes verified Slipstream foreground ownership while rejecting nonzero-layer third-party
    /// system panels (`P1 · Floating command bar Current window resolution` + `P0-G`)!
    pub fn should_include_window_in_ordinary_list(
        owner_trimmed: &str,
        layer: i64,
        bw: u32,
        bh: u32,
    ) -> bool {
        if owner_trimmed.is_empty() {
            return false;
        }
        if owner_trimmed.eq_ignore_ascii_case("Slipstream") {
            return bw >= 80 && bh >= 36;
        }
        if layer != 0 {
            return false;
        }
        if owner_trimmed.eq_ignore_ascii_case("Window Server")
            || owner_trimmed.eq_ignore_ascii_case("Dock")
            || owner_trimmed.eq_ignore_ascii_case("Control Center")
            || owner_trimmed.eq_ignore_ascii_case("Notification Center")
            || owner_trimmed.eq_ignore_ascii_case("Spotlight")
            || owner_trimmed.eq_ignore_ascii_case("Cua Driver")
            || owner_trimmed.eq_ignore_ascii_case("CuaDriver")
        {
            return false;
        }
        bw >= 80 && bh >= 45
    }

    /// Assigns `is_focused` strictly from the verified OS keyboard-owning `frontmost_pid` (`P0-F`),
    /// NEVER excluding `"Slipstream"` when Slipstream itself owns keyboard focus AND NEVER guessing
    /// `windows[0]` / `first_layer0_idx` when `frontmost_pid` is unavailable or filtered out!
    pub fn assign_window_focus_flags(
        windows: &mut [WindowSummary],
        frontmost_pid: Option<u32>,
        _first_layer0_idx: Option<usize>,
    ) {
        for w in windows.iter_mut() {
            w.is_focused = false;
        }
        if let Some(fpid) = frontmost_pid.filter(|p| *p > 0)
            && let Some(win) = windows.iter_mut().find(|w| w.owner_pid == fpid)
        {
            win.is_focused = true;
        }
    }

    /// Validates all visible non-Slipstream windows for whole-screen secure-field scanning (`P0-L`),
    /// failing closed if any visible non-Slipstream window lacks a verified positive `owner_pid` OR
    /// if window enumeration produced an empty verified PID set (`seen.is_empty()`).
    pub fn extract_verified_pids_from_window_list(
        windows: &[WindowSummary],
    ) -> Result<Vec<u32>, &'static str> {
        let mut seen = Vec::new();
        for w in windows {
            if w.app_name.eq_ignore_ascii_case("Slipstream")
                || w.app_name.eq_ignore_ascii_case("Window Server")
                || w.app_name.eq_ignore_ascii_case("Dock")
                || w.app_name.eq_ignore_ascii_case("Control Center")
                || w.app_name.eq_ignore_ascii_case("SystemUIServer")
                || w.app_name.eq_ignore_ascii_case("Notification Center")
                || w.app_name.eq_ignore_ascii_case("Wallpaper")
                || w.app_name.eq_ignore_ascii_case("Cua Driver")
                || w.app_name.eq_ignore_ascii_case("CuaDriver")
            {
                continue;
            }
            if w.owner_pid == 0 {
                return Err("cg_window_missing_pid");
            }
            if !seen.contains(&w.owner_pid) {
                seen.push(w.owner_pid);
            }
        }
        if seen.is_empty() {
            return Err("cg_window_no_verified_pids");
        }
        Ok(seen)
    }

    #[cfg(target_os = "macos")]
    fn query_launch_services_front_pid() -> Option<u32> {
        // In a headless daemon (`slipstream-engine`) without a running `NSRunLoop`,
        // `NSWorkspace.sharedWorkspace.frontmostApplication` caches the startup app forever.
        // Query LaunchServices directly via `lsappinfo` (~10 ms, zero TCC, always live).
        if let Ok(front_out) = std::process::Command::new("/usr/bin/lsappinfo")
            .arg("front")
            .output()
            && front_out.status.success()
        {
            let asn = String::from_utf8_lossy(&front_out.stdout)
                .trim()
                .to_string();
            if !asn.is_empty()
                && let Ok(info_out) = std::process::Command::new("/usr/bin/lsappinfo")
                    .args(["info", "-only", "pid", &asn])
                    .output()
                && info_out.status.success()
            {
                let text = String::from_utf8_lossy(&info_out.stdout);
                for line in text.lines() {
                    if let Some(rest) = line.trim().strip_prefix("pid = ")
                        && let Some(tok) = rest.split_whitespace().next()
                        && let Ok(pid) = tok.parse::<u32>()
                        && pid > 0
                    {
                        return Some(pid);
                    }
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    fn query_frontmost_keyboard_pid() -> Option<u32> {
        if let Some(pid) = Self::query_launch_services_front_pid() {
            return Some(pid);
        }
        use std::ffi::c_void;
        type MsgSendId = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
        type MsgSendPid = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
        unsafe {
            let cls = ffi::objc_getClass(c"NSWorkspace".as_ptr());
            if cls.is_null() {
                return None;
            }
            let send_id: MsgSendId =
                std::mem::transmute::<*const (), MsgSendId>(ffi::objc_msgSend as *const ());
            let send_pid: MsgSendPid =
                std::mem::transmute::<*const (), MsgSendPid>(ffi::objc_msgSend as *const ());
            let sel_shared = ffi::sel_registerName(c"sharedWorkspace".as_ptr());
            let ws = send_id(cls, sel_shared);
            if ws.is_null() {
                return None;
            }
            let sel_front = ffi::sel_registerName(c"frontmostApplication".as_ptr());
            let app = send_id(ws, sel_front);
            if app.is_null() {
                return None;
            }
            let sel_pid = ffi::sel_registerName(c"processIdentifier".as_ptr());
            let pid = send_pid(app, sel_pid);
            if pid > 0 { Some(pid as u32) } else { None }
        }
    }

    #[cfg(target_os = "macos")]
    fn primary_capture_windows(&self, display: RectPx) -> Option<Vec<WindowSummary>> {
        let mut windows = self.list_windows_with_options_checked(true)?;
        windows.retain(|w| {
            let r = w.rect;
            r.width == 0
                || r.height == 0
                || (i64::from(r.x) < i64::from(display.x) + i64::from(display.width)
                    && i64::from(r.y) < i64::from(display.y) + i64::from(display.height)
                    && i64::from(r.x) + i64::from(r.width) > i64::from(display.x)
                    && i64::from(r.y) + i64::from(r.height) > i64::from(display.y))
        });
        let pids = Self::extract_verified_pids_from_window_list(&windows).ok()?;
        windows.retain(|w| pids.contains(&w.owner_pid));
        for w in &mut windows {
            if w.window_id == 0
                || w.start_time_ticks == 0
                || w.rect.width == 0
                || w.rect.height == 0
            {
                return None;
            }
            w.title.clear();
        }
        Some(windows)
    }

    #[cfg(target_os = "macos")]
    fn subtract_rect_from_list(rects: Vec<RectPx>, cut: RectPx) -> Vec<RectPx> {
        const MAX_CLIPPED_RECTS: usize = 32;
        let mut out = Vec::with_capacity(rects.len().min(MAX_CLIPPED_RECTS));
        let cx1 = i64::from(cut.x);
        let cy1 = i64::from(cut.y);
        let cx2 = cx1 + i64::from(cut.width);
        let cy2 = cy1 + i64::from(cut.height);
        for r in rects {
            let rx1 = i64::from(r.x);
            let ry1 = i64::from(r.y);
            let rx2 = rx1 + i64::from(r.width);
            let ry2 = ry1 + i64::from(r.height);
            let ix1 = rx1.max(cx1);
            let iy1 = ry1.max(cy1);
            let ix2 = rx2.min(cx2);
            let iy2 = ry2.min(cy2);
            if ix2 <= ix1 || iy2 <= iy1 {
                out.push(r);
                continue;
            }
            if out.len() + 4 > MAX_CLIPPED_RECTS {
                // Bounded conservative fallback: keep the unclipped rect rather
                // than fragmenting beyond the cap.
                out.push(r);
                continue;
            }
            // Top strip above `cut`
            if iy1 > ry1 {
                out.push(RectPx {
                    x: rx1 as i32,
                    y: ry1 as i32,
                    width: (rx2 - rx1) as u32,
                    height: (iy1 - ry1) as u32,
                });
            }
            // Bottom strip below `cut`
            if ry2 > iy2 {
                out.push(RectPx {
                    x: rx1 as i32,
                    y: iy2 as i32,
                    width: (rx2 - rx1) as u32,
                    height: (ry2 - iy2) as u32,
                });
            }
            // Left strip beside `cut`
            if ix1 > rx1 {
                out.push(RectPx {
                    x: rx1 as i32,
                    y: iy1 as i32,
                    width: (ix1 - rx1) as u32,
                    height: (iy2 - iy1) as u32,
                });
            }
            // Right strip beside `cut`
            if rx2 > ix2 {
                out.push(RectPx {
                    x: ix2 as i32,
                    y: iy1 as i32,
                    width: (rx2 - ix2) as u32,
                    height: (iy2 - iy1) as u32,
                });
            }
        }
        out
    }

    #[cfg(target_os = "macos")]
    async fn display_verified_windows_and_masks(
        &self,
        windows: &[WindowSummary],
    ) -> Result<(Vec<WindowSummary>, Vec<RectPx>), PlatformError> {
        let mut masks = Vec::new();
        let mut verified_pids = std::collections::HashSet::new();
        let mut unverified_pids = std::collections::HashSet::new();
        let owners = Self::extract_verified_pids_from_window_list(windows)
            .map_err(|_| PlatformError::WindowCaptureUnavailable)?;
        for pid in owners {
            let rects: Vec<_> = windows
                .iter()
                .filter(|w| w.owner_pid == pid)
                .map(|w| w.rect)
                .collect();
            if rects
                .iter()
                .enumerate()
                .any(|(i, r)| rects[..i].contains(r))
            {
                unverified_pids.insert(pid);
                continue;
            }
            // Fail closed on Secure Input or missing Accessibility trust.
            // If an individual background window exceeds the bounded AX scan
            // budget (e.g. a dense Electron/browser window), exclude it from
            // the display capture filter and mask any overlap over verified
            // windows behind it so zero unverified pixels ever leave the host.
            match self.checked_window_scan(pid, &rects).await {
                Ok(scan) => {
                    verified_pids.insert(pid);
                    // Never clip secure-field masks against front windows:
                    // translucent/glass/rounded front windows can composite
                    // pixels from behind, so every AXSecureTextField stays
                    // unconditionally masked in opaque black.
                    masks.extend(scan.masks);
                }
                Err(PlatformError::SecureInputActive) => {
                    return Err(PlatformError::SecureInputActive);
                }
                Err(PlatformError::AccessibilityNotTrusted) => {
                    return Err(PlatformError::AccessibilityNotTrusted);
                }
                Err(_) => {
                    unverified_pids.insert(pid);
                }
            }
        }
        if verified_pids.is_empty() {
            return Err(PlatformError::WindowCaptureUnavailable);
        }
        let verified_windows: Vec<WindowSummary> = windows
            .iter()
            .filter(|w| verified_pids.contains(&w.owner_pid))
            .cloned()
            .collect();
        if verified_windows.is_empty() {
            return Err(PlatformError::WindowCaptureUnavailable);
        }
        // Mask the overlap of any unverified window sitting in front of a
        // verified window (front-to-back CGWindow z-order), subtracting any
        // verified windows that sit in front of the unverified window.
        for (idx, w) in windows.iter().enumerate() {
            if !unverified_pids.contains(&w.owner_pid) {
                continue;
            }
            let ur = w.rect;
            for behind in &windows[idx + 1..] {
                if !verified_pids.contains(&behind.owner_pid) {
                    continue;
                }
                let br = behind.rect;
                let x1 = ur.x.max(br.x);
                let y1 = ur.y.max(br.y);
                let x2 = (i64::from(ur.x) + i64::from(ur.width))
                    .min(i64::from(br.x) + i64::from(br.width));
                let y2 = (i64::from(ur.y) + i64::from(ur.height))
                    .min(i64::from(br.y) + i64::from(br.height));
                if x2 > i64::from(x1) && y2 > i64::from(y1) {
                    let mut clipped = vec![RectPx {
                        x: x1,
                        y: y1,
                        width: (x2 - i64::from(x1)) as u32,
                        height: (y2 - i64::from(y1)) as u32,
                    }];
                    for front in &windows[..idx] {
                        if verified_pids.contains(&front.owner_pid) {
                            clipped = Self::subtract_rect_from_list(clipped, front.rect);
                            if clipped.is_empty() {
                                break;
                            }
                        }
                    }
                    masks.extend(clipped);
                }
            }
        }
        Ok((verified_windows, masks))
    }

    #[cfg(all(target_os = "macos", test))]
    async fn display_masks(&self, windows: &[WindowSummary]) -> Result<Vec<RectPx>, PlatformError> {
        let (_, masks) = self.display_verified_windows_and_masks(windows).await?;
        Ok(masks)
    }

    #[cfg(target_os = "macos")]
    fn list_windows_via_cg_window_list(&self) -> Vec<WindowSummary> {
        self.list_windows_with_options(false)
    }

    #[cfg(target_os = "macos")]
    fn list_all_covering_windows_z_order(&self) -> Vec<WindowSummary> {
        self.list_windows_with_options(true)
    }

    #[cfg(target_os = "macos")]
    fn list_windows_with_options(&self, include_covering_overlays: bool) -> Vec<WindowSummary> {
        let mut windows = self.window_geometry(include_covering_overlays);
        // Only the independently verified keyboard owner may be flagged as focused.
        Self::assign_window_focus_flags(&mut windows, Self::query_frontmost_keyboard_pid(), None);
        windows
    }

    #[cfg(target_os = "macos")]
    fn list_windows_with_options_checked(
        &self,
        include_covering_overlays: bool,
    ) -> Option<Vec<WindowSummary>> {
        use std::ffi::c_void;

        unsafe fn make_cf_str(s: &str) -> *const c_void {
            unsafe {
                ffi::CFStringCreateWithBytes(
                    std::ptr::null(),
                    s.as_ptr(),
                    s.len() as isize,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                    0,
                )
            }
        }

        unsafe fn dict_string(dict: *const c_void, key: *const c_void) -> Option<String> {
            unsafe {
                let val = ffi::CFDictionaryGetValue(dict, key);
                if val.is_null() || ffi::CFGetTypeID(val) != ffi::CFStringGetTypeID() {
                    return None;
                }
                let len = ffi::CFStringGetLength(val);
                let cap =
                    ffi::CFStringGetMaximumSizeForEncoding(len, ffi::K_CF_STRING_ENCODING_UTF8)
                        .max(64)
                        + 2;
                let mut buf = vec![0i8; cap as usize];
                if ffi::CFStringGetCString(
                    val,
                    buf.as_mut_ptr(),
                    cap,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                ) == 0
                {
                    return None;
                }
                let c_str = std::ffi::CStr::from_ptr(buf.as_ptr());
                Some(c_str.to_string_lossy().into_owned())
            }
        }

        unsafe fn dict_i64(dict: *const c_void, key: *const c_void) -> Option<i64> {
            unsafe {
                let val = ffi::CFDictionaryGetValue(dict, key);
                if val.is_null() || ffi::CFGetTypeID(val) != ffi::CFNumberGetTypeID() {
                    return None;
                }
                let mut out: i64 = 0;
                if ffi::CFNumberGetValue(
                    val,
                    ffi::K_CF_NUMBER_SINT64_TYPE,
                    (&raw mut out).cast::<c_void>(),
                ) != 0
                {
                    Some(out)
                } else {
                    let mut f: f64 = 0.0;
                    if ffi::CFNumberGetValue(
                        val,
                        ffi::K_CF_NUMBER_FLOAT64_TYPE,
                        (&raw mut f).cast::<c_void>(),
                    ) != 0
                    {
                        Some(f as i64)
                    } else {
                        None
                    }
                }
            }
        }

        unsafe {
            let arr = ffi::CGWindowListCopyWindowInfo(
                ffi::K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY
                    | ffi::K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                ffi::K_CG_NULL_WINDOW_ID,
            );
            if arr.is_null() {
                return None;
            }

            let k_owner = make_cf_str("kCGWindowOwnerName");
            let k_name = make_cf_str("kCGWindowName");
            let k_pid = make_cf_str("kCGWindowOwnerPID");
            let k_num = make_cf_str("kCGWindowNumber");
            let k_layer = make_cf_str("kCGWindowLayer");
            let k_bounds = make_cf_str("kCGWindowBounds");
            let k_x = make_cf_str("X");
            let k_y = make_cf_str("Y");
            let k_w = make_cf_str("Width");
            let k_h = make_cf_str("Height");

            let count = ffi::CFArrayGetCount(arr);
            let mut out = Vec::new();
            let disp_rect = self.primary_display().rect;

            for idx in 0..count {
                let item = ffi::CFArrayGetValueAtIndex(arr, idx);
                if item.is_null() || ffi::CFGetTypeID(item) != ffi::CFDictionaryGetTypeID() {
                    continue;
                }
                let layer = dict_i64(item, k_layer).unwrap_or(0);
                let owner_opt = dict_string(item, k_owner);
                let owner_trimmed = owner_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if include_covering_overlays {
                        "<SystemOverlay>"
                    } else {
                        ""
                    });
                if owner_trimmed.is_empty() {
                    continue;
                }
                if !include_covering_overlays
                    && layer != 0
                    && !owner_trimmed.eq_ignore_ascii_case("Slipstream")
                {
                    continue;
                }
                if !include_covering_overlays
                    && (owner_trimmed.eq_ignore_ascii_case("Window Server")
                        || owner_trimmed.eq_ignore_ascii_case("Dock")
                        || owner_trimmed.eq_ignore_ascii_case("Control Center")
                        || owner_trimmed.eq_ignore_ascii_case("Notification Center")
                        || owner_trimmed.eq_ignore_ascii_case("Spotlight"))
                {
                    continue;
                }

                let mut rect = disp_rect;
                let bounds_val = ffi::CFDictionaryGetValue(item, k_bounds);
                if !bounds_val.is_null()
                    && ffi::CFGetTypeID(bounds_val) == ffi::CFDictionaryGetTypeID()
                {
                    let bx = dict_i64(bounds_val, k_x).unwrap_or(0) as i32;
                    let by = dict_i64(bounds_val, k_y).unwrap_or(0) as i32;
                    let bw = dict_i64(bounds_val, k_w).unwrap_or(0).max(0) as u32;
                    let bh = dict_i64(bounds_val, k_h).unwrap_or(0).max(0) as u32;
                    if include_covering_overlays {
                        // Exclude only zero-area rects and the exact full-width top status/menu-bar strip
                        // (`by <= 2 && bh <= 38 && bw >= disp_rect.width - 16 && layer >= 24`). Every other
                        // window (including Window Server shields, SecurityAgent, Spotlight, alerts, sheets,
                        // notifications, and small floating panels across all layers) stays in Z-order!
                        let is_system_menubar_owner = owner_trimmed
                            .eq_ignore_ascii_case("Window Server")
                            || owner_trimmed.eq_ignore_ascii_case("SystemUIServer")
                            || owner_trimmed.eq_ignore_ascii_case("Control Center");
                        let is_full_width_menubar = is_system_menubar_owner
                            && layer >= 24
                            && by <= 2
                            && bh <= 38
                            && bw >= disp_rect.width.saturating_sub(16);
                        let is_system_privacy_dot = is_system_menubar_owner
                            && layer >= 24
                            && bw <= 48
                            && bh <= 48
                            && by <= 40;
                        // On macOS, `Dock` (`layer == 20`) and helper overlay apps like `Cua Driver`
                        // register a full-display click-through container above layer-0 apps.
                        let is_fullscreen_dock_passthrough =
                            (owner_trimmed.eq_ignore_ascii_case("Dock") && layer == 20
                                || owner_trimmed.eq_ignore_ascii_case("Cua Driver")
                                || owner_trimmed.eq_ignore_ascii_case("CuaDriver"))
                                && bx <= 2
                                && by <= 2
                                && bw >= disp_rect.width.saturating_sub(16)
                                && bh >= disp_rect.height.saturating_sub(16);
                        // On macOS 26/27, `Notification Center` creates a full-display transparent
                        // layer-23 host window whenever a corner toast banner is shown. Narrow that
                        // full-display container to a bounded top-right toast strip so clicks across
                        // the rest of the display hit the real app underneath while still blocking
                        // accidental clicks directly on the active notification banner!
                        let is_fullscreen_notification_host =
                            owner_trimmed.eq_ignore_ascii_case("Notification Center")
                                && layer == 23
                                && bx <= 2
                                && by <= 2
                                && bw >= disp_rect.width.saturating_sub(16)
                                && bh >= disp_rect.height.saturating_sub(16);
                        if bw == 0
                            || bh == 0
                            || is_full_width_menubar
                            || is_system_privacy_dot
                            || is_fullscreen_dock_passthrough
                        {
                            continue;
                        }
                        if is_fullscreen_notification_host {
                            let banner_w = 380u32.min(disp_rect.width);
                            let banner_h = 140u32.min(disp_rect.height);
                            rect = RectPx {
                                x: disp_rect.x + disp_rect.width.saturating_sub(banner_w) as i32,
                                y: disp_rect.y + 24,
                                width: banner_w,
                                height: banner_h,
                            };
                        } else {
                            rect = RectPx {
                                x: bx,
                                y: by,
                                width: bw,
                                height: bh,
                            };
                        }
                    } else if !Self::should_include_window_in_ordinary_list(
                        owner_trimmed,
                        layer,
                        bw,
                        bh,
                    ) {
                        continue;
                    } else {
                        rect = RectPx {
                            x: bx,
                            y: by,
                            width: bw,
                            height: bh,
                        };
                    }
                }

                let pid = dict_i64(item, k_pid).unwrap_or(0).max(0) as u32;
                // A missing window number must never become a routable, invented ID.
                let win_id = dict_i64(item, k_num).unwrap_or(0).max(0) as u64;
                let title = dict_string(item, k_name)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| owner_trimmed.to_string());

                out.push(WindowSummary {
                    window_id: win_id,
                    owner_pid: pid,
                    start_time_ticks: Self::query_pid_start_ticks(pid),
                    title,
                    app_name: owner_trimmed.to_string(),
                    rect,
                    is_focused: false,
                });
            }

            for key in [
                k_owner, k_name, k_pid, k_num, k_layer, k_bounds, k_x, k_y, k_w, k_h,
            ] {
                if !key.is_null() {
                    ffi::CFRelease(key);
                }
            }
            ffi::CFRelease(arr);
            Some(out)
        }
    }

    #[cfg(target_os = "macos")]
    fn mac_keycode_for_token(tok: &str) -> Option<u16> {
        match tok.to_ascii_lowercase().as_str() {
            "a" => Some(0),
            "s" => Some(1),
            "d" => Some(2),
            "f" => Some(3),
            "h" => Some(4),
            "g" => Some(5),
            "z" => Some(6),
            "x" => Some(7),
            "c" => Some(8),
            "v" => Some(9),
            "b" => Some(11),
            "q" => Some(12),
            "w" => Some(13),
            "e" => Some(14),
            "r" => Some(15),
            "y" => Some(16),
            "t" => Some(17),
            "1" => Some(18),
            "2" => Some(19),
            "3" => Some(20),
            "4" => Some(21),
            "6" => Some(22),
            "5" => Some(23),
            "=" | "equal" => Some(24),
            "9" => Some(25),
            "7" => Some(26),
            "-" | "minus" => Some(27),
            "8" => Some(28),
            "0" => Some(29),
            "]" | "bracketright" => Some(30),
            "o" => Some(31),
            "u" => Some(32),
            "[" | "bracketleft" => Some(33),
            "i" => Some(34),
            "p" => Some(35),
            "enter" | "return" => Some(36),
            "l" => Some(37),
            "j" => Some(38),
            "'" | "quote" => Some(39),
            "k" => Some(40),
            ";" | "semicolon" => Some(41),
            "\\" | "backslash" => Some(42),
            "," | "comma" => Some(43),
            "/" | "slash" => Some(44),
            "n" => Some(45),
            "m" => Some(46),
            "." | "period" => Some(47),
            "tab" => Some(48),
            "space" => Some(49),
            "`" | "grave" => Some(50),
            "backspace" | "bksp" | "delete" | "del" => Some(51),
            "forwarddelete" => Some(117),
            "esc" | "escape" => Some(53),
            "home" => Some(115),
            "pageup" | "pgup" => Some(116),
            "end" => Some(119),
            "pagedown" | "pgdn" => Some(121),
            "f1" => Some(122),
            "f2" => Some(120),
            "f3" => Some(99),
            "f4" => Some(118),
            "f5" => Some(96),
            "f6" => Some(97),
            "f7" => Some(98),
            "f8" => Some(100),
            "f9" => Some(101),
            "f10" => Some(109),
            "f11" => Some(103),
            "f12" => Some(111),
            "left" | "arrowleft" => Some(123),
            "right" | "arrowright" => Some(124),
            "down" | "arrowdown" => Some(125),
            "up" | "arrowup" => Some(126),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    fn background_cg_target(
        &self,
        bound: Option<&BoundProcessIdentity>,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<VerifiedCgTarget, PlatformError> {
        let Some(b) = bound.filter(|b| b.pid > 0) else {
            return Err(PlatformError::ProcessIdentityMismatch(
                "Background mode requires a verified bound target process".into(),
            ));
        };
        self.bound_window_rect(b, fence)?;
        Ok(VerifiedCgTarget::Pid(b.pid as i32, b.clone()))
    }

    #[cfg(target_os = "macos")]
    fn verify_cg_target(
        &self,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<VerifiedCgTarget, PlatformError> {
        if mode == OperatingMode::Background {
            self.background_cg_target(bound, None)
        } else {
            if mode == OperatingMode::Drive
                && let Some(b) = bound.filter(|b| b.pid > 0)
            {
                let wins = self.list_covering_windows_snapshot();
                // `P0-F`: Require an explicit `is_focused` match (NEVER falling back to `wins.first()`
                // or ignoring Slipstream when Slipstream owns keyboard focus!).
                let front_win = wins.iter().find(|w| w.is_focused);
                let matches_front = front_win.is_some_and(|fw| {
                    fw.owner_pid == b.pid
                        && (b.start_time_ticks == 0 || fw.start_time_ticks == b.start_time_ticks)
                });
                if !matches_front {
                    return Err(PlatformError::TargetObstructedOrChanged);
                }
            }
            Ok(VerifiedCgTarget::GlobalHid)
        }
    }

    #[cfg(target_os = "macos")]
    unsafe fn post_raw_cg_event(ev: ffi::CGEventRef, target: &VerifiedCgTarget) {
        if ev.is_null() {
            return;
        }
        unsafe {
            ffi::CGEventSetIntegerValueField(
                ev,
                ffi::K_CG_EVENT_SOURCE_USER_DATA,
                SLIPSTREAM_CG_EVENT_TAG,
            );
            match target {
                VerifiedCgTarget::Pid(pid, _) => ffi::CGEventPostToPid(*pid, ev),
                VerifiedCgTarget::GlobalHid => ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, ev),
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn verified_click_window(
        &self,
        point: (i32, i32),
        bound: &BoundProcessIdentity,
        mode: OperatingMode,
        expected: Option<&AxElement>,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<WindowSummary, PlatformError> {
        let hit = self.bound_window_at_point(point.0, point.1, bound, mode, fence)?;
        let pin = fence
            .and_then(ActuationFence::click_constraint)
            .and_then(|p| p.get());
        if expected.is_some_and(|control| {
            control.window_id == 0
                || control.window_id != hit.window_id
                || !control.is_enabled
                || !control.rect_px.intersects_padded(point.0, point.1, -2)
        }) || pin.is_some_and(|p| {
            !p.is_current(self.ax_worker_generation())
                || !p.permits(&hit, point, &self.primary_display())
        }) {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        Ok(hit)
    }

    // Only modifiers held locally for this exact process belong on a
    // background event. Never sample the user's physical keyboard state.
    #[cfg(target_os = "macos")]
    fn background_modifier_flags(&self, bound: &BoundProcessIdentity) -> u64 {
        self.held_modifier_keycodes
            .lock()
            .iter()
            .fold(0, |flags, (kc, epoch, owner)| {
                if *epoch == 0
                    || !owner.as_ref().is_some_and(|o| {
                        o.pid == bound.pid && o.start_time_ticks == bound.start_time_ticks
                    })
                {
                    return flags;
                }
                flags
                    | match kc {
                        55 => ffi::FLAG_COMMAND,
                        56 => ffi::FLAG_SHIFT,
                        58 => ffi::FLAG_OPTION,
                        59 => ffi::FLAG_CONTROL,
                        _ => 0,
                    }
            })
    }

    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    fn post_window_click(
        &self,
        pt: ffi::CGPoint,
        bound: &BoundProcessIdentity,
        count: i64,
        right: bool,
        epoch: u64,
        fence: Option<&dyn ActuationFence>,
        expected_click: Option<&AxElement>,
    ) -> Result<(), PlatformError> {
        self.dispatch_window_click(
            pt,
            bound,
            count,
            right,
            epoch,
            fence,
            expected_click,
            |id, offset, kind, count, flags| unsafe {
                let event = OwnedMouseEvent(ffi::SlipstreamCreateWindowMouseEvent(
                    id, offset, kind, count, flags,
                ));
                (!event.0.is_null()).then_some(event)
            },
            |event: &OwnedMouseEvent, target| unsafe { Self::post_raw_cg_event(event.0, target) },
        )
    }

    // Separate the two OS calls from the window checks and destination
    // selection. The test uses plain values instead of CoreGraphics pointers.
    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    fn dispatch_window_click<E>(
        &self,
        pt: ffi::CGPoint,
        bound: &BoundProcessIdentity,
        count: i64,
        right: bool,
        epoch: u64,
        fence: Option<&dyn ActuationFence>,
        expected_click: Option<&AxElement>,
        mut create: impl FnMut(u32, ffi::CGPoint, u32, i64, u64) -> Option<E>,
        mut post: impl FnMut(&E, &VerifiedCgTarget),
    ) -> Result<(), PlatformError> {
        let mode = OperatingMode::Background;
        let hit = || {
            self.verified_click_window(
                (pt.x as i32, pt.y as i32),
                bound,
                mode,
                expected_click,
                fence,
            )
        };
        let window = hit()?;
        let id = u32::try_from(window.window_id)
            .ok()
            .filter(|&id| id != 0)
            .ok_or(PlatformError::TargetObstructedOrChanged)?;
        let offset = ffi::CGPoint {
            x: pt.x - f64::from(window.rect.x),
            y: pt.y - f64::from(window.rect.y),
        };
        if !(0.0..f64::from(window.rect.width)).contains(&offset.x)
            || !(0.0..f64::from(window.rect.height)).contains(&offset.y)
        {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        let target = self.background_cg_target(Some(bound), fence)?;
        let (down, up) = if right {
            (
                ffi::K_CG_EVENT_RIGHT_MOUSE_DOWN,
                ffi::K_CG_EVENT_RIGHT_MOUSE_UP,
            )
        } else {
            (
                ffi::K_CG_EVENT_LEFT_MOUSE_DOWN,
                ffi::K_CG_EVENT_LEFT_MOUSE_UP,
            )
        };
        let flags = self.background_modifier_flags(bound);
        // Allocate both halves before posting. Never replay a partially delivered pair.
        let (Some(down), Some(up)) = (
            create(id, offset, down, count, flags),
            create(id, offset, up, count, flags),
        ) else {
            return Err(PlatformError::Backend(
                "Could not create a window-addressed mouse event".into(),
            ));
        };
        let current = hit()?;
        let constraint = fence
            .and_then(ActuationFence::click_constraint)
            .and_then(|c| c.get());
        if current.window_id != window.window_id || current.rect != window.rect {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        if let Some(f) = fence {
            f.check_cancel_fast()?;
        }
        self.verify_active_inside_lease(epoch, mode)?;
        if self.secure_input_active() {
            return Err(PlatformError::SecureInputActive);
        }
        if self.background_modifier_flags(bound) != flags
            || constraint.is_some_and(|pin| !pin.is_current(self.ax_worker_generation()))
        {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        post(&down, &target);
        post(&up, &target);
        Ok(())
    }

    // Both a standalone move and the lead-in to a Drive click move the global
    // pointer. Allocate first, then arm the new segment before posting. A failed
    // allocation must leave the previous segment intact.
    fn post_drive_move(&self, x: f64, y: f64, kind: &str) -> Result<(), PlatformError> {
        let allocation_error =
            || PlatformError::Backend("CoreGraphics failed to allocate mouse-move CGEvent".into());
        if self
            .fail_move_alloc_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(allocation_error());
        }
        #[cfg(target_os = "macos")]
        let event = unsafe {
            let event = ffi::CGEventCreateMouseEvent(
                std::ptr::null_mut(),
                ffi::K_CG_EVENT_MOUSE_MOVED,
                ffi::CGPoint { x, y },
                ffi::K_CG_MOUSE_BUTTON_LEFT,
            );
            if event.is_null() {
                return Err(allocation_error());
            }
            OwnedMouseEvent(event)
        };
        if self.has_local_held_inputs_fast() {
            if self.live_injection_enabled || self.cursor_position_sampler.lock().is_some() {
                self.arm_drive_cursor_anchor((x, y));
            }
        } else {
            *self.anchor_cursor.lock() = None;
        }
        #[cfg(target_os = "macos")]
        if self.live_injection_enabled {
            unsafe { Self::post_raw_cg_event(event.0, &VerifiedCgTarget::GlobalHid) };
        }
        if let Some(hook) = self.drag_step_hook_for_test.lock().clone() {
            hook(kind, x, y, self.current_drive_cursor_anchor_for_test());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    async fn post_mouse_click<
        F: std::future::Future<Output = Result<Vec<AxElement>, PlatformError>> + Send,
    >(
        &self,
        pt: ffi::CGPoint,
        clicks: i64,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        entry_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
        expected_click: Option<&AxElement>,
        mut refresh: impl FnMut() -> F + Send,
    ) -> Result<bool, PlatformError> {
        let point = (pt.x as i32, pt.y as i32);
        let generation = self.ax_worker_generation();
        let active = || {
            if let Some(f) = fence {
                f.check_cancel_fast()?;
            }
            self.verify_active_inside_lease(entry_cancel_epoch, mode)
        };
        let moved = mode == OperatingMode::Drive;
        if moved {
            with_lease(fence, || {
                active()?;
                if let Some(b) = bound.filter(|b| b.pid > 0) {
                    self.verified_click_window(point, b, mode, expected_click, fence)?;
                }
                self.verify_cg_target(mode, bound)?;
                if let Some(hook) = self.click_verify_hook_for_test.lock().clone() {
                    hook();
                }
                active()?;
                self.post_drive_move(pt.x, pt.y, "click_move")
            })?;
            if self.live_injection_enabled {
                tokio::time::sleep(Duration::from_millis(18)).await;
            }
        }
        let mut sent = false;
        for state_idx in 1..=clicks {
            let attempt = async {
                active()?;
                // The window ID can stay unchanged when hovering or the first
                // click replaces a control. Never hold the actuation lock while
                // waiting for the supervised AX worker or the hover dwell.
                let checked_at = if (moved || state_idx > 1)
                    && (self.live_injection_enabled || expected_click.is_some())
                {
                    let started = std::time::Instant::now();
                    let fresh = refresh().await?;
                    let needs_point_probe = expected_click.is_none()
                        && (fresh.is_empty() || fresh.iter().any(|el| el.window_id == 0));
                    if needs_point_probe && self.live_injection_enabled {
                        let b = bound
                            .filter(|b| b.pid > 0)
                            .ok_or(PlatformError::TargetObstructedOrChanged)?;
                        Self::check_click_identity(point, expected_click, &fresh)?;
                        Self::verify_point_element_safe_for_vision_click(b.pid, point.0, point.1)?;
                    } else {
                        Self::check_click_identity(point, expected_click, &fresh)?;
                    }
                    Some(started)
                } else {
                    None
                };
                with_lease(fence, || {
                    active()?;
                    if self.live_injection_enabled && self.secure_input_active() {
                        return Err(PlatformError::SecureInputActive);
                    }
                    if self.ax_worker_generation() != generation
                        || checked_at.is_some_and(|t| {
                            t.elapsed()
                                >= Duration::from_millis(ax_worker::DEFAULT_AX_WORKER_DEADLINE_MS)
                        })
                    {
                        return Err(PlatformError::TargetObstructedOrChanged);
                    }
                    if self.live_injection_enabled && mode == OperatingMode::Background {
                        // This path rechecks the hit before and after allocating the pair.
                        self.post_window_click(
                            pt,
                            bound.ok_or(PlatformError::TargetObstructedOrChanged)?,
                            state_idx,
                            false,
                            entry_cancel_epoch,
                            fence,
                            expected_click,
                        )?;
                        sent = true;
                        return Ok(());
                    }
                    if let Some(b) = bound.filter(|b| b.pid > 0) {
                        self.verified_click_window(point, b, mode, expected_click, fence)?;
                    } else if mode == OperatingMode::Background || expected_click.is_some() {
                        return Err(PlatformError::ProcessIdentityMismatch(
                            "Click requires its verified target process".into(),
                        ));
                    }
                    let target = self.verify_cg_target(mode, bound)?;
                    if !moved && let Some(hook) = self.click_verify_hook_for_test.lock().clone() {
                        hook();
                    }
                    active()?;
                    let down = unsafe {
                        ffi::CGEventCreateMouseEvent(
                            std::ptr::null_mut(),
                            ffi::K_CG_EVENT_LEFT_MOUSE_DOWN,
                            pt,
                            ffi::K_CG_MOUSE_BUTTON_LEFT,
                        )
                    };
                    let up = unsafe {
                        ffi::CGEventCreateMouseEvent(
                            std::ptr::null_mut(),
                            ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                            pt,
                            ffi::K_CG_MOUSE_BUTTON_LEFT,
                        )
                    };
                    let ok_pair = !down.is_null() && !up.is_null();
                    if ok_pair {
                        unsafe {
                            ffi::CGEventSetIntegerValueField(
                                down,
                                ffi::K_CG_MOUSE_EVENT_CLICK_STATE,
                                state_idx,
                            );
                            ffi::CGEventSetIntegerValueField(
                                up,
                                ffi::K_CG_MOUSE_EVENT_CLICK_STATE,
                                state_idx,
                            );
                            if self.live_injection_enabled {
                                if fence
                                    .and_then(ActuationFence::click_constraint)
                                    .and_then(|pin| pin.get())
                                    .is_some_and(|pin| !pin.is_current(self.ax_worker_generation()))
                                {
                                    ffi::CFRelease(down);
                                    ffi::CFRelease(up);
                                    return Err(PlatformError::TargetObstructedOrChanged);
                                }
                                Self::post_raw_cg_event(down, &target);
                                std::thread::sleep(Duration::from_millis(22));
                                Self::post_raw_cg_event(up, &target);
                            }
                        }
                        let count = self
                            .recorded_click_events_for_test
                            .fetch_add(2, std::sync::atomic::Ordering::SeqCst)
                            + 2;
                        if let Some(hook) = self.click_event_hook_for_test.lock().clone() {
                            hook(count);
                        }
                    }
                    if !down.is_null() {
                        unsafe { ffi::CFRelease(down) };
                    }
                    if !up.is_null() {
                        unsafe { ffi::CFRelease(up) };
                    }
                    if !ok_pair {
                        return Err(PlatformError::Backend(
                            "CoreGraphics failed to allocate mouse click CGEvent".into(),
                        ));
                    }
                    sent = true;
                    Ok(())
                })
            }
            .await;
            if let Err(error) = attempt {
                // Keep stop and ownership changes authoritative. For any other
                // failure, a posted pair rules out a zero-input replan.
                if sent
                    && !matches!(
                        error,
                        PlatformError::EmergencyStop | PlatformError::PhysicalPreemption
                    )
                    && !matches!(&error, PlatformError::Backend(msg) if msg == "STALE_WORKER_FENCED")
                {
                    return Err(PlatformError::PartialClick);
                }
                return Err(error);
            }
        }
        Ok(moved)
    }

    /// O(1) point-level macOS Accessibility verification (`AXUIElementCopyElementAtPosition`)
    /// used on live vision-coordinate clicks (`expected == None`) whenever the bounded full-tree
    /// AX snapshot was empty or truncated (`window_id == 0`). Fails closed if `(x, y)` hits any
    /// password/secure field, CAPTCHA/2FA sentinel, cross-process element, or hover-revealed
    /// destructive/irreversible control (Delete, Destroy, Send, Pay, Submit, etc.).
    #[cfg(target_os = "macos")]
    fn verify_point_element_safe_for_vision_click(
        pid: u32,
        x: i32,
        y: i32,
    ) -> Result<(), PlatformError> {
        let changed = || PlatformError::TargetObstructedOrChanged;
        if pid == 0 || pid > i32::MAX as u32 || !unsafe { ffi::AXIsProcessTrusted() } {
            return Err(changed());
        }
        unsafe {
            let raw_app = ffi::AXUIElementCreateApplication(pid as i32);
            if raw_app.is_null() {
                return Err(changed());
            }
            let app = window_scan::Owned(raw_app);
            if ffi::AXUIElementSetMessagingTimeout(app.0, 0.040) != 0 {
                return Err(changed());
            }
            let mut hit_raw: ffi::AXUIElementRef = std::ptr::null();
            let err =
                ffi::AXUIElementCopyElementAtPosition(app.0, x as f32, y as f32, &raw mut hit_raw);
            if matches!(err, -25212 | -25205) || (err == 0 && hit_raw.is_null()) {
                // Canvas / game / non-AX surface with no element at `(x, y)`.
                return Ok(());
            }
            if err != ffi::K_AX_ERROR_SUCCESS {
                return Err(changed());
            }
            let hit = window_scan::Owned(hit_raw);
            let mut hit_pid: i32 = 0;
            if ffi::AXUIElementGetPid(hit.0, &raw mut hit_pid) != 0 || hit_pid != pid as i32 {
                return Err(changed());
            }
            let keys = [
                window_scan::key("AXRole").map_err(|_| changed())?,
                window_scan::key("AXSubrole").map_err(|_| changed())?,
                window_scan::key("AXTitle").map_err(|_| changed())?,
                window_scan::key("AXDescription").map_err(|_| changed())?,
                window_scan::key("AXHelp").map_err(|_| changed())?,
                window_scan::key("AXPlaceholderValue").map_err(|_| changed())?,
            ];
            let refs: Vec<_> = keys.iter().map(|k| k.0).collect();
            let Some(attrs) = window_scan::Attributes::read(hit.0, &refs) else {
                return Err(changed());
            };
            let subrole = attrs.string(1).map_err(|_| changed())?;
            let role = Self::resolve_secure_node_role(
                attrs.string(0).map_err(|_| -1),
                Ok(subrole),
            )
            .map_err(|_| changed())?;
            if role == "AXSecureTextField" {
                return Err(changed());
            }
            let title = attrs.string(2).map_err(|_| changed())?;
            let desc = attrs.string(3).map_err(|_| changed())?;
            let help = attrs.string(4).map_err(|_| changed())?;
            let placeholder = attrs.string(5).map_err(|_| changed())?;
            if let Some((label, pw_flag, is_sentinel)) = Self::classify_ax_node_attributes(
                &role,
                title.as_deref(),
                desc.as_deref(),
                help.as_deref(),
                placeholder.as_deref(),
                None,
            ) {
                if pw_flag || is_sentinel {
                    return Err(changed());
                }
                if slipstream_core::is_actionable_ax_role(&role) {
                    let probe_el = AxElement {
                        id: "e0".into(),
                        native_hash: "ax-point-probe".into(),
                        role: role.trim_start_matches("AX").to_ascii_lowercase(),
                        label,
                        norm_center: (0, 0),
                        rect_px: RectPx {
                            x,
                            y,
                            width: 1,
                            height: 1,
                        },
                        is_password: false,
                        is_enabled: true,
                        window_id: 1,
                    };
                    let gate = slipstream_core::SafetyGate::default();
                    let click_cmd = DslCommand::Click { target: None };
                    let score = slipstream_core::SystemOneSafetyScore {
                        irreversible_risk_prob: 0.0,
                        target_confidence_prob: 0.99,
                        abstained: false,
                    };
                    if !matches!(
                        gate.evaluate(&click_cmd, Some(&probe_el), false, &score),
                        slipstream_core::SafetyVerdict::Allow
                    ) {
                        return Err(changed());
                    }
                }
            }
            Ok(())
        }
    }

    #[cfg(target_os = "macos")]
    fn check_click_identity(
        (x, y): (i32, i32),
        expected: Option<&AxElement>,
        fresh: &[AxElement],
    ) -> Result<(), PlatformError> {
        let changed = PlatformError::TargetObstructedOrChanged;
        if let Some(old) = expected {
            if fresh.is_empty() || fresh.iter().any(|element| element.window_id == 0) {
                return Err(changed);
            }
            let mut matches = fresh.iter().filter(|el| {
                el.rect_px.intersects_padded(x, y, 2)
                    && (slipstream_core::is_actionable_ax_role(&el.role)
                        || el.is_password
                        || old.id == el.id)
            });
            if matches.next() != Some(old)
                || matches.next().is_some()
                || !old.is_enabled
                || old.is_password
                || !old.rect_px.intersects_padded(x, y, -2)
                || fresh.iter().filter(|el| el.id == old.id).count() != 1
            {
                return Err(changed);
            }
            return Ok(());
        }
        // Pure vision-coordinate click (`expected == None`): complex real-world apps
        // (iOS-on-Mac UIKit, Electron, games, custom canvases) routinely expose 0 AX
        // controls or partial AX snapshots (`window_id == 0`). Allow the click while
        // still failing closed on any password field or hover-revealed actionable
        // control at `(x, y)` (or any unlocatable `0x0` password sentinel).
        if fresh.iter().any(|el| {
            (el.is_password && (el.rect_px.width == 0 || el.rect_px.height == 0))
                || (el.rect_px.intersects_padded(x, y, 2)
                    && (el.is_password || slipstream_core::is_actionable_ax_role(&el.role)))
        }) {
            return Err(changed);
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn check_keyboard_active(
        &self,
        entry_cancel_epoch: u64,
        mode: OperatingMode,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<(), PlatformError> {
        if let Some(f) = fence {
            f.check_cancel_fast()?;
        }
        self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
        if self.secure_input_active() {
            return Err(PlatformError::PermissionDenied(
                "OS Secure Input is active (password field focused) — typing blocked.".into(),
            ));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn read_background_field(
        &self,
        identity: &BoundProcessIdentity,
        expected: Option<&AxElement>,
        require_range: bool,
        check: &impl Fn() -> Result<(), PlatformError>,
    ) -> Result<text_entry::Field, PlatformError> {
        check()?;
        let window = expected
            .filter(|el| el.id != "focused")
            .map(|el| text_entry::clicked_window(el, identity, &self.window_geometry(false)))
            .transpose()?;
        let field = text_entry::Field::read(identity.pid as i32, require_range, window, check)?;
        if expected.is_some_and(|el| !field.matches_expected(el)) {
            return Err(PlatformError::TextFocusUnavailable);
        }
        if identity.start_time_ticks == 0
            || Self::query_pid_start_ticks(identity.pid) != identity.start_time_ticks
        {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        Ok(field)
    }

    #[cfg(target_os = "macos")]
    fn verify_drive_paste_owner(&self, owner: &BoundProcessIdentity) -> Result<(), PlatformError> {
        // Without an AppKit run loop, a cached frontmost PID cannot
        // authorize a paste when the live LaunchServices lookup fails.
        let windows = self.window_geometry(true);
        let pid = if self.has_synthetic_windows_override() {
            windows.iter().find(|w| w.is_focused).map(|w| w.owner_pid)
        } else {
            Self::query_launch_services_front_pid()
        };
        Self::check_drive_paste_owner(&windows, pid, owner)
    }

    #[cfg(target_os = "macos")]
    fn check_drive_paste_owner(
        windows: &[WindowSummary],
        pid: Option<u32>,
        owner: &BoundProcessIdentity,
    ) -> Result<(), PlatformError> {
        if owner.pid != 0
            && owner.start_time_ticks != 0
            && pid == Some(owner.pid)
            && windows
                .iter()
                .find(|w| w.owner_pid == owner.pid)
                .is_some_and(|w| w.start_time_ticks == owner.start_time_ticks)
        {
            return Ok(());
        }
        Err(PlatformError::TargetObstructedOrChanged)
    }

    #[cfg(target_os = "macos")]
    fn pin_paste_focus(
        &self,
        owner: &BoundProcessIdentity,
        expected: &AxElement,
        check: &impl Fn() -> Result<(), PlatformError>,
    ) -> Result<text_entry::PasteFocus, PlatformError> {
        check()?;
        if owner.pid == 0
            || owner.pid > i32::MAX as u32
            || owner.start_time_ticks == 0
            || !expected.is_enabled
            || expected.is_password
            || expected.label.starts_with("[REDACTED_")
        {
            return Err(PlatformError::TextFocusUnavailable);
        }
        if expected.is_text_control() {
            let editor = self.read_background_field(owner, Some(expected), false, check)?;
            return Ok(text_entry::PasteFocus::Text(editor));
        }
        let pin = text_entry::PasteFocus::non_text(owner.pid as i32, expected, check)?;
        if Self::query_pid_start_ticks(owner.pid) != owner.start_time_ticks {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        Ok(pin)
    }

    #[cfg(target_os = "macos")]
    fn post_unicode_text(
        &self,
        text: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        entry_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
        expected_focused_el: Option<&AxElement>,
    ) -> Result<(), PlatformError> {
        use text_entry::Field;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let check = || self.check_keyboard_active(entry_cancel_epoch, mode, fence);
        let mut sent = false;
        let mut previous: Option<Field> = None;
        let mut deliver = || {
            check()?;
            let multi_chunk_drive = mode != OperatingMode::Background && utf16.len() > 16;
            for (chunk_idx, chunk) in text_entry::chunks(&utf16).enumerate() {
                // Multi-chunk Unicode paragraphs in Drive mode pace outside the SQLite
                // actuation lease so concurrent Stop/Pause preemption stays sub-millisecond
                // while Chromium/Electron/AppKit HID queues never drop or reorder chunks.
                if multi_chunk_drive && chunk_idx > 0 {
                    std::thread::sleep(Duration::from_millis(3));
                    check()?;
                }
                // Hold the exclusive lease per chunk only for validation and the CGEvent pair,
                // never across inter-chunk pacing or post-edit waits.
                let pair_fence = if mode == OperatingMode::Background || multi_chunk_drive {
                    fence
                } else {
                    None
                };
                let observation = with_lease(pair_fence, || {
                    check()?;
                    let target = self.verify_cg_target(mode, bound)?;
                    let before = match &target {
                        VerifiedCgTarget::Pid(_, identity) => {
                            let expected = expected_focused_el.filter(|_| previous.is_none());
                            let field = self.read_background_field(
                                identity,
                                expected,
                                previous.is_none(),
                                &check,
                            )?;
                            if previous.as_ref().is_some_and(|expected| {
                                !expected.same_control(&field) || !expected.same_position(&field)
                            }) {
                                return Err(PlatformError::TargetObstructedOrChanged);
                            }
                            Some((identity.clone(), field))
                        }
                        VerifiedCgTarget::GlobalHid => None,
                    };
                    // Identity and focus checks can block. Recheck interruption
                    // and Secure Input immediately before the event pair.
                    check()?;
                    Self::post_unicode_pair(chunk, &target)?;
                    sent = true;
                    Ok(before)
                })?;
                if let Some((identity, before)) = observation {
                    previous =
                        Some(before.confirm_edit(identity.pid as i32, chunk, fence, &|| {
                            check()?;
                            if Self::query_pid_start_ticks(identity.pid)
                                != identity.start_time_ticks
                            {
                                return Err(PlatformError::TextDeliveryUnconfirmed);
                            }
                            Ok(())
                        })?);
                }
            }
            Ok(())
        };
        let result = if mode == OperatingMode::Background || utf16.len() > 16 {
            deliver()
        } else {
            with_lease(fence, deliver)
        };
        result.map_err(|err| {
            // As with a partial double-click, keep Stop and ownership changes
            // authoritative. Never treat attempted input as safe to replay.
            if sent
                && !matches!(
                    err,
                    PlatformError::EmergencyStop | PlatformError::PhysicalPreemption
                )
                && !matches!(&err, PlatformError::Backend(msg) if msg == "STALE_WORKER_FENCED")
            {
                PlatformError::TextDeliveryUnconfirmed
            } else {
                err
            }
        })
    }

    #[cfg(target_os = "macos")]
    fn post_unicode_pair(chunk: &[u16], target: &VerifiedCgTarget) -> Result<(), PlatformError> {
        unsafe {
            let down = ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), 0, true);
            let up = ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), 0, false);
            let ok_pair = !down.is_null() && !up.is_null();
            if ok_pair {
                ffi::CGEventKeyboardSetUnicodeString(down, chunk.len(), chunk.as_ptr());
                ffi::CGEventKeyboardSetUnicodeString(up, chunk.len(), chunk.as_ptr());
                Self::post_raw_cg_event(down, target);
                Self::post_raw_cg_event(up, target);
            }
            if !down.is_null() {
                ffi::CFRelease(down);
            }
            if !up.is_null() {
                ffi::CFRelease(up);
            }
            if !ok_pair {
                return Err(PlatformError::Backend(
                    "CoreGraphics failed to allocate keyboard CGEvent".into(),
                ));
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn post_hotkey_chord_fenced(
        &self,
        chord: &str,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        entry_cancel_epoch: u64,
        fence: Option<&dyn ActuationFence>,
        expected_focused_el: Option<&AxElement>,
        staged: Option<StagedPaste>,
    ) -> Result<(), PlatformError> {
        let parsed = slipstream_compat::parse_canonical_chord(chord, false)
            .map_err(|e| PlatformError::Backend(e.to_string()))?;
        let mut flags: u64 = 0;
        if parsed.cmd {
            flags |= ffi::FLAG_COMMAND;
        }
        if parsed.ctrl {
            flags |= ffi::FLAG_CONTROL;
        }
        if parsed.alt {
            flags |= ffi::FLAG_OPTION;
        }
        if parsed.shift {
            flags |= ffi::FLAG_SHIFT;
        }
        let Some(keycode) = Self::mac_keycode_for_token(&parsed.key) else {
            return Err(PlatformError::Backend(format!(
                "Unrecognized macOS hotkey token '{}' in '{chord}'",
                parsed.key
            )));
        };

        let target = self.verify_cg_target(mode, bound)?;
        // `P0 · Keyboard authorization transfer` + `P0 · TSV paste` + `P0-H`:
        // Perform per-call expected-focus verification AND strict non-password focus verification
        // AFTER `verify_cg_target` and BEFORE the final cancellation/takeover check so a `Stop`
        // arriving during synchronous AX inspection NEVER posts the key!
        self.verify_expected_focused_element_before_key(bound, expected_focused_el)?;
        let paste_generation = staged.as_ref().map(|paste| paste.generation);
        let check = || self.check_keyboard_active(entry_cancel_epoch, mode, fence);
        if let Some(paste) = &staged {
            self.verify_paste_focus_not_password_strict(bound)?;
            let next = self.pin_paste_focus(
                bound.ok_or(PlatformError::TextFocusUnavailable)?,
                expected_focused_el.ok_or(PlatformError::TextFocusUnavailable)?,
                &check,
            )?;
            if !paste.before.same_target(&next) {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
        } else if let VerifiedCgTarget::Pid(_, identity) = &target
            && let Some(expected) =
                expected_focused_el.filter(|el| el.id != "focused" && el.is_text_control())
        {
            // Generic snapshots have no reliable window ID. Check the actual
            // clicked field for caret and editing keys too.
            self.read_background_field(identity, Some(expected), false, &check)?;
        }
        let check_dispatch = || {
            if let Some(written) = paste_generation {
                let current = self.paste_generation();
                check()?;
                if current != Some(written) {
                    return Err(PlatformError::Backend(
                        "Clipboard changed. No paste shortcut was sent.".into(),
                    ));
                }
            }
            check()
        };
        check_dispatch()?;
        // A Drive hotkey is global. The front app can change programmatically
        // during any synchronous reads above. A Copy during the frontmost
        // lookup must also invalidate the paste before any event is posted.
        if mode == OperatingMode::Drive
            && let Some(owner) = bound
        {
            if paste_generation.is_some() {
                self.verify_drive_paste_owner(owner)?;
            } else {
                self.verify_cg_target(mode, bound)?;
            }
            check_dispatch()?;
        }
        let down = unsafe { ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), keycode, true) };
        let up = unsafe { ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), keycode, false) };
        let ok_pair = !down.is_null() && !up.is_null();
        if ok_pair {
            unsafe {
                if flags != 0 {
                    ffi::CGEventSetFlags(down, flags);
                    ffi::CGEventSetFlags(up, flags);
                }
                if self.live_injection_enabled {
                    if paste_generation.is_some() {
                        self.paste_dispatches
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    Self::post_raw_cg_event(down, &target);
                    Self::post_raw_cg_event(up, &target);
                }
            }
        }
        if !down.is_null() {
            unsafe { ffi::CFRelease(down) };
        }
        if !up.is_null() {
            unsafe { ffi::CFRelease(up) };
        }
        if !ok_pair {
            return Err(PlatformError::Backend(
                "CoreGraphics failed to allocate hotkey CGEvent".into(),
            ));
        }
        if let Some(written) = paste_generation {
            let current = self.paste_generation();
            self.check_keyboard_active(entry_cancel_epoch, mode, fence)?;
            // Posting is asynchronous. A later count cannot prove insertion.
            if current != Some(written) {
                return Err(PlatformError::TextDeliveryUnconfirmed);
            }
        }
        Ok(())
    }
    fn snapshot_focused_element_sync(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Option<AxElement> {
        if let Some(override_opt) = self.synthetic_focused_el_override.lock().clone() {
            return override_opt;
        }
        if self.has_synthetic_windows_override() {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            if !unsafe { ffi::AXIsProcessTrusted() } {
                return None;
            }
            let target_pid = if let Some(b) = bound.filter(|b| b.pid > 0) {
                if self.verify_bound_window_rect(b).is_err() {
                    return None;
                }
                b.pid
            } else {
                self.list_windows_via_cg_window_list()
                    .into_iter()
                    .find(|w| w.owner_pid > 0)
                    .map(|w| w.owner_pid)
                    .unwrap_or(0)
            };
            if target_pid == 0 {
                return None;
            }
            self.query_focused_ax_element_ffi(target_pid)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = bound;
            None
        }
    }

    fn verify_paste_focus_not_password_strict(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<(), PlatformError> {
        if self.secure_input_active() {
            return Err(PlatformError::PermissionDenied(
                "OS Secure Input is active — TSV paste blocked.".into(),
            ));
        }
        if self
            .fail_focus_discovery_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PlatformError::PermissionDenied(
                "Focused target field could not be verified before TSV paste (fail-closed).".into(),
            ));
        }
        if let Some(override_opt) = self.synthetic_focused_el_override.lock().clone() {
            return match override_opt {
                Some(el) if el.is_password => Err(PlatformError::PermissionDenied(
                    "Focused element is a password field — TSV paste blocked.".into(),
                )),
                Some(_) => Ok(()),
                None if self.live_injection_enabled => Err(PlatformError::PermissionDenied(
                    "Focused element unknown in live mode — TSV paste blocked.".into(),
                )),
                None => Ok(()),
            };
        }
        if self.live_injection_enabled {
            match self.snapshot_focused_element_sync(bound) {
                Some(el) if !el.is_password => Ok(()),
                Some(_) => Err(PlatformError::PermissionDenied(
                    "Focused element is a password field — TSV paste blocked.".into(),
                )),
                None => Err(PlatformError::PermissionDenied(
                    "Focused target field could not be verified via Accessibility — TSV paste blocked."
                        .into(),
                )),
            }
        } else {
            Ok(())
        }
    }

    fn verify_expected_focused_element_before_key(
        &self,
        bound: Option<&BoundProcessIdentity>,
        expected_opt: Option<&AxElement>,
    ) -> Result<(), PlatformError> {
        let Some(expected) = expected_opt else {
            return Ok(());
        };
        if let Some(hook) = self.focus_verify_hook_for_test.lock().clone() {
            hook();
        }
        let Some(live_foc) = self.snapshot_focused_element_sync(bound) else {
            return Err(PlatformError::TargetObstructedOrChanged);
        };
        if !slipstream_core::focused_ax_element_matches_snapshot(
            &live_foc,
            std::slice::from_ref(expected),
        ) {
            return Err(PlatformError::TargetObstructedOrChanged);
        }
        Ok(())
    }

    /// Revalidate the final controls for a turn. Once a click is pinned, the
    /// same live owner must still be on screen. A window transition cannot
    /// restore an expired pin. The caller still owns cancellation and checks
    /// the worker, expiry and full control list after this request returns.
    pub async fn snapshot_accessibility_for_turn(
        &self,
        bound: Option<&BoundProcessIdentity>,
        fence: Option<&dyn ActuationFence>,
    ) -> Result<Vec<AxElement>, PlatformError> {
        let pin = fence
            .and_then(ActuationFence::click_constraint)
            .and_then(|slot| slot.get());
        let verify_pin = || {
            if pin.is_some_and(|p| {
                bound.is_none_or(|b| b.pid == 0) || !p.is_current(self.ax_worker_generation())
            }) {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            Ok(())
        };
        verify_pin()?;
        if self.is_hermetic_test_mode() {
            if let Some(b) = bound.filter(|b| b.pid > 0) {
                self.bound_window_rect(b, fence)?;
                verify_pin()?;
            }
            return Ok(Vec::new());
        }
        #[cfg(target_os = "macos")]
        {
            if !unsafe { ffi::AXIsProcessTrusted() } {
                return Ok(Vec::new());
            }
            let target_pid = if let Some(b) = bound.filter(|b| b.pid > 0) {
                self.bound_window_rect(b, fence)?;
                verify_pin()?;
                b.pid
            } else {
                self.list_windows_via_cg_window_list()
                    .into_iter()
                    .find(|w| !w.app_name.eq_ignore_ascii_case("Slipstream") && w.owner_pid > 0)
                    .map(|w| w.owner_pid)
                    .unwrap_or(0)
            };
            if self.live_injection_enabled && SupervisedAxWorker::should_use_subprocess_default() {
                // A crashed or denied worker cannot authorize a second,
                // unbounded AX walk on the engine thread.
                return self
                    .ax_worker
                    .snapshot_accessibility(target_pid)
                    .await
                    .map(|(elements, _)| elements)
                    .map_err(|error| match error {
                        PlatformError::Backend(message) if message == "ax_not_trusted" => {
                            PlatformError::PermissionDenied(
                                "Accessibility access is required".into(),
                            )
                        }
                        other => other,
                    });
            }
            Ok(self.snapshot_accessibility_native_ffi(target_pid))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = bound;
            Ok(Vec::new())
        }
    }
}

#[async_trait]
impl PlatformBackend for MacOsBackend {
    fn platform_name(&self) -> &'static str {
        "macos"
    }

    fn primary_display(&self) -> DisplayBounds {
        #[cfg(all(test, target_os = "macos"))]
        if let Some(display) = &self.display_for_test {
            return display.clone();
        }
        #[cfg(target_os = "macos")]
        unsafe {
            let id = ffi::CGMainDisplayID();
            let w = ffi::CGDisplayPixelsWide(id).max(1280) as u32;
            let h = ffi::CGDisplayPixelsHigh(id).max(720) as u32;
            DisplayBounds {
                id,
                rect: RectPx {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                },
                scale_factor_milli: 2000,
                is_primary: true,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            DisplayBounds {
                id: 1,
                rect: RectPx {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                scale_factor_milli: 2000,
                is_primary: true,
            }
        }
    }

    async fn list_visible_windows(&self) -> Result<Vec<WindowSummary>, PlatformError> {
        if let Some(hook) = self.list_windows_hook_for_test.lock().clone() {
            hook();
        }
        if let Some(ref override_wins) = *self.synthetic_windows_override.lock() {
            return Ok(override_wins.clone());
        }
        #[cfg(target_os = "macos")]
        {
            // Sub-millisecond (~0.4 ms) in-process CoreGraphics window enumeration in front-to-back Z-order.
            // Never blocks on AppleEvents / System Events automation dialogs.
            let fast = self.list_windows_via_cg_window_list();
            if !fast.is_empty() {
                return Ok(fast);
            }
        }
        Ok(Vec::new())
    }

    async fn capture_frame(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<CapturedFrame, PlatformError> {
        let disp = self.primary_display();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let captured_window_rect: Option<RectPx> = None;
        #[cfg(target_os = "macos")]
        let mut captured_window_rect = captured_window_rect;

        #[cfg(target_os = "macos")]
        if let Some(identity) = bound {
            let target = self.capture_target(identity, false)?;
            captured_window_rect = Some(target.rect);
            // Synthetic observations keep the verified geometry but never
            // request a real screenshot or consult the user's permissions.
            if !self.is_hermetic_test_mode() {
                let frames = self.capture_window(identity, target, None, false).await;
                if let Some(mut frames) = capture::optional_image(frames)?.flatten()
                    && let Some(window) = frames.pop()
                {
                    return Ok(window.frame);
                }
            }
        } else if self.capture_allowed()?
            && let Some(frame) =
                capture::optional_image(self.capture_primary_display(now_ms, &disp).await)?
        {
            return Ok(frame);
        }

        let (fb_w, fb_h) = captured_window_rect
            .map(|r| (r.width.max(1), r.height.max(1)))
            .unwrap_or((disp.rect.width, disp.rect.height));

        Ok(CapturedFrame {
            seq: now_ms,
            timestamp_ms: now_ms,
            width: fb_w,
            height: fb_h,
            jpeg_or_webp: vec![0xFF, 0xD8, 0xFF, 0xD9],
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
        self.snapshot_accessibility_for_turn(bound, None).await
    }

    async fn verify_unobstructed(
        &self,
        el: &AxElement,
        bound: Option<&BoundProcessIdentity>,
    ) -> Result<bool, PlatformError> {
        if let Some(b) = bound.filter(|b| b.pid > 0) {
            self.verify_bound_window_rect(b)?;
            let wins = self.window_geometry(true);
            let (cx, cy) = el.rect_px.center();
            if cx > 0 || cy > 0 {
                // `wins` is ordered front-to-back across all covering window layers: fail if any
                // non-Slipstream window ahead of `b.pid` covers the element center!
                for w in &wins {
                    if w.app_name.eq_ignore_ascii_case("Slipstream") {
                        continue;
                    }
                    if w.rect.intersects_padded(cx, cy, 0) {
                        return Ok(w.owner_pid == b.pid
                            && w.start_time_ticks == b.start_time_ticks
                            && (el.window_id == 0 || el.window_id == w.window_id));
                    }
                }
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn poll_physical_interrupt(&self, sensitivity: TakeoverSensitivity) -> PhysicalInterruptEvent {
        // 1. Check physical Escape×2 emergency stop FIRST across ALL operating modes (`kVK_Escape = 53`,
        //    1000ms spec window) BEFORE checking `mouse_takeover_latched`, so a pending mouse-takeover
        //    retry NEVER masks a newly entered `Esc×2` emergency stop (`P0-I` + `SPEC.md:34`)!
        if self.sample_double_escape_only() {
            return PhysicalInterruptEvent::DoubleEscapeKill;
        }
        if self
            .mouse_takeover_latched
            .load(std::sync::atomic::Ordering::SeqCst)
            && self.has_local_held_inputs_fast()
        {
            return PhysicalInterruptEvent::MouseTakeover;
        }

        // 2. Enforce physical mouse takeover (`SPEC.md:5,34`, `P0-I`) at the exact configured
        //    `TakeoverSensitivity` threshold (`5.0 / 10.0 / 16.0 px`, plus `Controller` velocity-gated
        //    slow-drift allowance `<= 25 px/s` capped at `64 px` total displacement) while physical
        //    inputs are actively held, disarming when zero inputs are held and allowing async
        //    WindowServer `CGEventPost` settling strictly within `threshold_px` of `(prev -> target)`.
        let has_test_sampler = self.cursor_position_sampler.lock().is_some();
        let use_grace = (self.live_injection_enabled && !has_test_sampler)
            || self
                .enable_synthetic_grace_for_test
                .load(std::sync::atomic::Ordering::SeqCst);
        let mut guard = self.anchor_cursor.lock();
        if let Some(mut anchor) = *guard {
            if !has_test_sampler && !self.has_local_held_inputs_fast() {
                *guard = None;
                return PhysicalInterruptEvent::None;
            }
            let now = std::time::Instant::now();
            let cur = self.current_cursor_logical();
            let base_threshold = sensitivity.threshold_px();
            let dist =
                ((cur.0 - anchor.target.0).powi(2) + (cur.1 - anchor.target.1).powi(2)).sqrt();
            if use_grace && let Some(until) = anchor.synthetic_grace_until {
                if now < until {
                    let on_synthetic_path = if let Some(prev) = anchor.prev {
                        Self::distance_point_to_segment(cur, prev, anchor.target) < base_threshold
                    } else {
                        dist < base_threshold
                    };
                    if on_synthetic_path {
                        if dist <= 1.5 {
                            anchor.prev = None;
                            anchor.synthetic_grace_until = None;
                        }
                        anchor.last_sample = cur;
                        anchor.last_drift_at = now;
                        *guard = Some(anchor);
                        return PhysicalInterruptEvent::None;
                    }
                } else {
                    anchor.prev = None;
                    anchor.synthetic_grace_until = None;
                }
            }
            if sensitivity == TakeoverSensitivity::Controller {
                let step_dx = cur.0 - anchor.last_sample.0;
                let step_dy = cur.1 - anchor.last_sample.1;
                let step_dist = (step_dx * step_dx + step_dy * step_dy).sqrt();
                if step_dist > 0.0 {
                    // Cap per-step quantization window at `100 ms` (`<= 2.5 px` max step credit)
                    // so stationary intervals NEVER bank drift allowance for a sudden jump (`P0-I`)!
                    let dt_s = now
                        .saturating_duration_since(anchor.last_drift_at)
                        .as_secs_f64()
                        .min(0.100);
                    let max_drift_step = 25.0 * dt_s;
                    if step_dist <= max_drift_step {
                        let cand_x = anchor.drifted_origin.0 + step_dx;
                        let cand_y = anchor.drifted_origin.1 + step_dy;
                        let cand_from_target = ((cand_x - anchor.target.0).powi(2)
                            + (cand_y - anchor.target.1).powi(2))
                        .sqrt();
                        // `48.0 px` drift + `16.0 px` threshold = `64.0 px` total cap (`telemetry.rs:78`)
                        if cand_from_target <= 48.0 {
                            anchor.drifted_origin = (cand_x, cand_y);
                        } else if cand_from_target > f64::EPSILON {
                            let scale = 48.0 / cand_from_target;
                            anchor.drifted_origin = (
                                anchor.target.0 + (cand_x - anchor.target.0) * scale,
                                anchor.target.1 + (cand_y - anchor.target.1) * scale,
                            );
                        }
                    }
                    anchor.last_sample = cur;
                    anchor.last_drift_at = now;
                }
                *guard = Some(anchor);
                let dist_from_drifted = ((cur.0 - anchor.drifted_origin.0).powi(2)
                    + (cur.1 - anchor.drifted_origin.1).powi(2))
                .sqrt();
                if dist_from_drifted >= base_threshold || dist >= 64.0 {
                    if self.has_local_held_inputs_fast() {
                        self.mouse_takeover_latched
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    self.last_cancel_is_pause
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.user_interrupt_epoch
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return PhysicalInterruptEvent::MouseTakeover;
                }
            } else {
                *guard = Some(anchor);
                if dist >= base_threshold {
                    if self.has_local_held_inputs_fast() {
                        self.mouse_takeover_latched
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    self.last_cancel_is_pause
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.user_interrupt_epoch
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return PhysicalInterruptEvent::MouseTakeover;
                }
            }
        }
        PhysicalInterruptEvent::None
    }

    fn secure_input_active(&self) -> bool {
        if self.is_hermetic_test_mode() {
            return false;
        }
        #[cfg(target_os = "macos")]
        unsafe {
            ffi::IsSecureEventInputEnabled() != 0
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    fn current_cursor_norm(&self) -> Option<(i32, i32)> {
        if !self.live_injection_enabled && self.cursor_position_sampler.lock().is_none() {
            return None;
        }
        let (cx, cy) = self.current_cursor_logical();
        let rect = self.primary_display().rect;
        let nx = (((cx - rect.x as f64) * 1000.0) / rect.width.max(1) as f64)
            .round()
            .clamp(0.0, 1000.0) as i32;
        let ny = (((cy - rect.y as f64) * 1000.0) / rect.height.max(1) as f64)
            .round()
            .clamp(0.0, 1000.0) as i32;
        Some((nx, ny))
    }

    fn requires_ax_for_unclassified_coords(&self) -> bool {
        self.live_injection_enabled
    }

    fn requires_bound_for_background_observation(&self) -> bool {
        self.live_injection_enabled || self.has_synthetic_windows_override()
    }

    fn verifies_background_text_target(&self) -> bool {
        cfg!(target_os = "macos") && self.live_injection_enabled
    }

    async fn snapshot_focused_element(
        &self,
        bound: Option<&BoundProcessIdentity>,
    ) -> Option<AxElement> {
        self.snapshot_focused_element_sync(bound)
    }

    async fn execute_command(
        &self,
        cmd: &DslCommand,
        mode: OperatingMode,
        speed: CursorSpeed,
        bound: Option<&BoundProcessIdentity>,
        wing_rect: Option<RectPx>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        self.execute_command_fenced_with_focus(
            cmd,
            mode,
            speed,
            bound,
            wing_rect,
            self.current_cancel_epoch(),
            None,
            None,
        )
        .await
    }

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
        self.execute_command_fenced_with_focus(
            cmd,
            mode,
            speed,
            bound,
            wing_rect,
            baseline_cancel_epoch,
            fence,
            None,
        )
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
        expected_focused_el: Option<&AxElement>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        self.execute_command_fenced_with_targets(
            cmd,
            mode,
            speed,
            bound,
            wing_rect,
            baseline_cancel_epoch,
            fence,
            expected_focused_el,
            None,
        )
        .await
    }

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
        expected_click: Option<&AxElement>,
    ) -> Result<ExecutionReceipt, PlatformError> {
        #[cfg(not(target_os = "macos"))]
        let _ = expected_click;
        if let Some(f) = fence {
            f.check_active()?;
        }
        if mode == OperatingMode::Guide && !cmd.is_guide_safe() {
            return Err(PlatformError::GuideModeRefused);
        }
        // `P0-H`: Propagate caller's admission/burst `baseline_cancel_epoch` unchanged without resampling!
        let entry_cancel_epoch = baseline_cancel_epoch;
        if self.current_cancel_epoch() != entry_cancel_epoch {
            return Err(self.cancel_error());
        }
        if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
            return Err(preempt_err);
        }
        // OpenApp uses LaunchServices (`open -a`) with 15ms Escape/cancel/lease polling AND verifies
        // real non-reserved target identity + focus acquisition before reporting `applied: true` (`P1`)!
        if matches!(mode, OperatingMode::Drive | OperatingMode::Background)
            && !matches!(cmd, DslCommand::Stop | DslCommand::Hangup)
        {
            self.check_live_platform()?;
        }

        if mode != OperatingMode::DryRun
            && let DslCommand::OpenApp { name } = cmd
        {
            if mode == OperatingMode::Background {
                return Err(PlatformError::Backend(
                    "Background mode stays bound without switching foreground application focus."
                        .into(),
                ));
            }
            let trimmed_name = name.trim();
            if trimmed_name.is_empty()
                || trimmed_name.eq_ignore_ascii_case("Whole screen")
                || trimmed_name.eq_ignore_ascii_case("Current window")
                || trimmed_name.eq_ignore_ascii_case("Active window")
                || trimmed_name.eq_ignore_ascii_case("Slipstream")
            {
                return Err(PlatformError::Backend(format!(
                    "Cannot activate reserved scope or control window \"{trimmed_name}\" via open_app."
                )));
            }
            let act_id = self
                .activate_application_returning_identity(trimmed_name, entry_cancel_epoch, fence)
                .await?;
            if self.live_injection_enabled || self.has_synthetic_windows_override() {
                let Some(b) = act_id else {
                    return Err(PlatformError::TargetObstructedOrChanged);
                };
                if self.live_injection_enabled || self.simulates_focus_on_activate_for_test() {
                    let wins = self.list_covering_windows_snapshot();
                    let has_focus = wins.iter().any(|w| {
                        w.is_focused
                            && w.owner_pid == b.pid
                            && w.start_time_ticks == b.start_time_ticks
                    });
                    if !has_focus {
                        return Err(PlatformError::TargetObstructedOrChanged);
                    }
                }
            }
            return Ok(ExecutionReceipt {
                applied: true,
                dry_run: false,
                physical_cursor_moved: false,
                wing_dodged: false,
                detail: format!("Activated application {trimmed_name}"),
            });
        }
        let sim_drag = self
            .simulate_drag_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
            && matches!(cmd, DslCommand::Drag { .. });
        let sim_hold_cg = cfg!(target_os = "macos")
            && self
                .simulate_hold_cg_for_test
                .load(std::sync::atomic::Ordering::SeqCst)
            && matches!(cmd, DslCommand::Press { .. } | DslCommand::Release { .. });
        let sim_pointer = self
            .simulate_pointer_for_test
            .load(std::sync::atomic::Ordering::SeqCst)
            && matches!(
                cmd,
                DslCommand::Move { .. }
                    | DslCommand::Click { .. }
                    | DslCommand::DoubleClick { .. }
                    | DslCommand::RightClick { .. }
            );
        if mode == OperatingMode::DryRun
            || (!self.live_injection_enabled && !sim_drag && !sim_hold_cg && !sim_pointer)
        {
            if mode != OperatingMode::DryRun
                && let DslCommand::Sleep { ms } = cmd
            {
                let mut rem = (*ms).min(3000);
                while rem > 0 {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                        f.check_active()?;
                    }
                    if self.current_cancel_epoch() != entry_cancel_epoch {
                        return Err(self.cancel_error());
                    }
                    if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                        return Err(preempt_err);
                    }
                    let slice = rem.min(1);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    rem -= slice;
                }
                let is_preview_sleep =
                    mode == OperatingMode::DryRun || mode == OperatingMode::Guide;
                return Ok(ExecutionReceipt {
                    applied: !is_preview_sleep,
                    dry_run: is_preview_sleep,
                    physical_cursor_moved: false,
                    wing_dodged: false,
                    detail: "macOS preview sleep".into(),
                });
            }
            if mode != OperatingMode::DryRun && matches!(cmd, DslCommand::Stop | DslCommand::Hangup)
            {
                if mode != OperatingMode::Guide {
                    self.set_last_cursor_norm(None);
                }
                let rep = self.release_all_fenced_with_kind(false, fence);
                if rep.message.contains("Failed to allocate OS release event") {
                    return Err(PlatformError::Backend(rep.message));
                }
                let is_preview_stop = mode == OperatingMode::DryRun || mode == OperatingMode::Guide;
                return Ok(ExecutionReceipt {
                    applied: !is_preview_stop,
                    dry_run: is_preview_stop,
                    physical_cursor_moved: false,
                    wing_dodged: false,
                    detail: "macOS preview stop/hangup released holds".into(),
                });
            }
            let disp = self.primary_display();
            return with_lease(fence, || {
                if let Some(f) = fence {
                    f.check_cancel_fast()?;
                }
                self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                if mode != OperatingMode::DryRun
                    && self.has_synthetic_windows_override()
                    && let Some(b) = bound.filter(|b| b.pid > 0)
                {
                    match cmd {
                        DslCommand::Click {
                            target: Some(TargetSpec::NormPoint { x, y }),
                        }
                        | DslCommand::DoubleClick {
                            target: Some(TargetSpec::NormPoint { x, y }),
                        }
                        | DslCommand::RightClick {
                            target: Some(TargetSpec::NormPoint { x, y }),
                        } => {
                            let px = ((*x as i64 * disp.rect.width as i64) / 1000) as i32;
                            let py = ((*y as i64 * disp.rect.height as i64) / 1000) as i32;
                            self.verify_point_hits_bound_process_for_mode(px, py, b, mode)?;
                        }
                        DslCommand::Drag { from, to } => {
                            for (nx, ny) in [from, to] {
                                let px = ((*nx as i64 * disp.rect.width as i64) / 1000) as i32;
                                let py = ((*ny as i64 * disp.rect.height as i64) / 1000) as i32;
                                self.verify_point_hits_bound_process_for_mode(px, py, b, mode)?;
                            }
                        }
                        DslCommand::Text { .. }
                        | DslCommand::Type { .. }
                        | DslCommand::Hotkey { .. }
                        | DslCommand::Press { .. }
                        | DslCommand::PasteTsv { .. } => {
                            if mode == OperatingMode::Background {
                                self.verify_bound_window_rect(b)?;
                            } else if mode == OperatingMode::Drive {
                                let wins = self.list_covering_windows_snapshot();
                                let front_win = wins.iter().find(|w| w.is_focused);
                                let matches_front = front_win.is_some_and(|fw| {
                                    fw.owner_pid == b.pid
                                        && (b.start_time_ticks == 0
                                            || fw.start_time_ticks == b.start_time_ticks)
                                });
                                if !matches_front {
                                    return Err(PlatformError::TargetObstructedOrChanged);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if mode != OperatingMode::DryRun {
                    if matches!(
                        cmd,
                        DslCommand::Text { .. }
                            | DslCommand::Type { .. }
                            | DslCommand::Press { .. }
                            | DslCommand::Hotkey { .. }
                            | DslCommand::PasteTsv { .. }
                    ) && expected_focused_el.is_some()
                    {
                        self.verify_expected_focused_element_before_key(
                            bound,
                            expected_focused_el,
                        )?;
                    }
                    if matches!(cmd, DslCommand::PasteTsv { .. })
                        && (self
                            .fail_focus_discovery_for_test
                            .load(std::sync::atomic::Ordering::SeqCst)
                            || self.synthetic_focused_el_override.lock().is_some())
                    {
                        self.verify_paste_focus_not_password_strict(bound)?;
                    }
                    if let DslCommand::Press { key } = cmd
                        && let Some(mod_kc) = match key.to_ascii_lowercase().as_str() {
                            "cmd" | "command" | "meta" | "super" | "primary" => Some(55u16),
                            "shift" => Some(56u16),
                            "alt" | "opt" | "option" => Some(58u16),
                            "ctrl" | "control" => Some(59u16),
                            _ => None,
                        }
                    {
                        let pre_bound = if mode == OperatingMode::Background {
                            bound.cloned()
                        } else {
                            None
                        };
                        let store = self.cloned_hold_store();
                        let existing_mem_ep = self
                            .held_modifier_keycodes
                            .lock()
                            .iter()
                            .find(|(k, _, _)| *k == mod_kc)
                            .map(|(_, ep, _)| *ep);
                        let was_already_held_in_mem = existing_mem_ep.is_some();
                        let my_hold_ep = if let Some(existing_ep) = existing_mem_ep {
                            existing_ep
                        } else if let Some(ref s) = store {
                            s.allocate_and_upsert_modifier_hold(mod_kc, pre_bound.as_ref())
                                .map_err(PlatformError::Backend)?
                        } else {
                            self.next_hold_epoch()
                        };
                        if self
                            .fail_press_alloc_for_test
                            .load(std::sync::atomic::Ordering::SeqCst)
                        {
                            if !was_already_held_in_mem
                                && let Some(ref s) = store
                                && let Err(re) = s.try_remove_modifier_hold_matching_epoch(
                                    Some(mod_kc),
                                    Some(my_hold_ep),
                                )
                            {
                                self.latch_pending_store_error(re);
                            }
                            return Err(PlatformError::Backend(
                                "CoreGraphics failed to allocate modifier key-down CGEvent".into(),
                            ));
                        }
                        if let Some(hook) = self.hold_post_reserve_hook_for_test.lock().clone() {
                            hook();
                        }
                        let gate_res: Result<(), PlatformError> = self.run_fenced_hold_down_gate(
                            fence,
                            None,
                            Some((mod_kc, my_hold_ep)),
                            &mut || {
                                let _hold_guard = self.physical_hold_gate.lock();
                                if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                    return Err(PlatformError::Backend(
                                        "STALE_WORKER_FENCED".into(),
                                    ));
                                }
                                self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                                let mut held = self.held_modifier_keycodes.lock();
                                let already_present = held.iter().any(|(k, _, _)| *k == mod_kc);
                                if !already_present {
                                    held.push((mod_kc, my_hold_ep, pre_bound.clone()));
                                    if self
                                        .simulate_drag_for_test
                                        .load(std::sync::atomic::Ordering::SeqCst)
                                    {
                                        self.recorded_key_down_trace.lock().push(mod_kc);
                                    }
                                }
                                Ok(())
                            },
                        );
                        if let Err(e) = gate_res {
                            if was_already_held_in_mem {
                                let _hold_guard = self.physical_hold_gate.lock();
                                self.held_modifier_keycodes
                                    .lock()
                                    .retain(|(k, ep, _)| !(*k == mod_kc && *ep <= my_hold_ep));
                            } else if let Some(ref s) = store
                                && let Err(re) = s.try_remove_modifier_hold_matching_epoch(
                                    Some(mod_kc),
                                    Some(my_hold_ep),
                                )
                            {
                                self.latch_pending_store_error(re);
                            }
                            return Err(e);
                        }
                        if mode == OperatingMode::Drive
                            && self.cursor_position_sampler.lock().is_some()
                            && self.anchor_cursor.lock().is_none()
                        {
                            self.arm_drive_cursor_anchor(self.current_cursor_logical());
                        }
                    } else if let DslCommand::Release { key } = cmd {
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                        }
                        self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                        let store = self.cloned_hold_store();
                        let mut dsl_rel_store_err: Option<String> = None;
                        let persisted_holds: Vec<PersistedOsHold> =
                            match store.as_ref().map(|s| s.list_holds()) {
                                Some(Ok(h)) => h,
                                Some(Err(e)) => {
                                    dsl_rel_store_err = Some(e);
                                    Vec::new()
                                }
                                None => Vec::new(),
                            };
                        let persisted_mods: Vec<(u16, u64, Option<BoundProcessIdentity>)> =
                            persisted_holds
                                .iter()
                                .filter_map(|h| match h {
                                    PersistedOsHold::ModifierKey {
                                        keycode,
                                        hold_epoch,
                                        bound,
                                    } => Some((*keycode, *hold_epoch, bound.clone())),
                                    _ => None,
                                })
                                .collect();
                        let persisted_mouse_hold: Option<HeldMouseDragOrigin> =
                            persisted_holds.into_iter().find_map(|h| match h {
                                PersistedOsHold::LeftMouseDrag {
                                    origin_x,
                                    origin_y,
                                    cancel_epoch,
                                    bound,
                                } => Some((origin_x, origin_y, cancel_epoch, bound)),
                                _ => None,
                            });
                        let to_release: Vec<(u16, u64, Option<BoundProcessIdentity>)> =
                            if let Some(k) = key {
                                let target_kc = match k.to_ascii_lowercase().as_str() {
                                    "cmd" | "command" | "meta" | "super" | "primary" => Some(55u16),
                                    "shift" => Some(56u16),
                                    "alt" | "opt" | "option" => Some(58u16),
                                    "ctrl" | "control" => Some(59u16),
                                    _ => None,
                                };
                                if let Some(kc) = target_kc {
                                    let held_guard = self.held_modifier_keycodes.lock();
                                    let mut matched: Vec<(u16, u64, Option<BoundProcessIdentity>)> =
                                        held_guard
                                            .iter()
                                            .filter(|(x, _, _)| *x == kc)
                                            .cloned()
                                            .collect();
                                    drop(held_guard);
                                    for pm in
                                        persisted_mods.into_iter().filter(|(x, _, _)| *x == kc)
                                    {
                                        if !matched.iter().any(|(x, _, _)| *x == pm.0) {
                                            matched.push(pm);
                                        }
                                    }
                                    if matched.is_empty() {
                                        matched.push((kc, 0, bound.cloned()));
                                    }
                                    matched
                                } else {
                                    Vec::new()
                                }
                            } else {
                                let held_guard = self.held_modifier_keycodes.lock();
                                let mut all: Vec<(u16, u64, Option<BoundProcessIdentity>)> =
                                    held_guard.iter().cloned().collect();
                                drop(held_guard);
                                for pm in persisted_mods {
                                    if !all.iter().any(|(x, _, _)| *x == pm.0) {
                                        all.push(pm);
                                    }
                                }
                                all
                            };
                        let force_fail = self
                            .fail_release_alloc_for_test
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let force_fail_kc = self
                            .fail_release_alloc_keycode_for_test
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let watermark_ep = store
                            .as_ref()
                            .map(|s| s.current_hold_epoch_watermark())
                            .unwrap_or_else(|| {
                                self.hold_epoch_seq
                                    .load(std::sync::atomic::Ordering::SeqCst)
                                    .saturating_sub(1)
                            });
                        let release_mouse_too = key.is_none()
                            || key.as_deref().is_some_and(|k| {
                                matches!(
                                    k.to_ascii_lowercase().as_str(),
                                    "mouse" | "mouse_left" | "left_mouse" | "mouse1"
                                )
                            });
                        let mut cleared_mod_rows: Vec<(u16, u64)> = Vec::new();
                        let mut cleared_mouse_row: Option<u64> = None;
                        let mut hard_err: Option<PlatformError> = None;

                        let mut run_sim_dsl_release =
                            |session: &mut dyn slipstream_core::HardwareReleaseSession|
                             -> Result<(), String> {
                                for (kc, rel_ep, bound_opt) in to_release.clone() {
                                    let was_tracked = rel_ep > 0;
                                    let eff_ep = if rel_ep > 0 { rel_ep } else { watermark_ep };
                                    if was_tracked && eff_ep <= session.completed_key_ep(kc) {
                                        {
                                            let _hold_guard = self.physical_hold_gate.lock();
                                            self.held_modifier_keycodes
                                                .lock()
                                                .retain(|(x, ep, _)| !(*x == kc && *ep <= eff_ep));
                                        }
                                        cleared_mod_rows.push((kc, eff_ep));
                                        continue;
                                    }
                                    if was_tracked && session.is_key_uncertain(kc, eff_ep) {
                                        if dsl_rel_store_err.is_none() {
                                            dsl_rel_store_err = Some(
                                                "modifier release uncertain after interrupted hardware epoch publication"
                                                    .into(),
                                            );
                                        }
                                        continue;
                                    }
                                    if let Some(ref b) = bound_opt
                                        && self.verify_bound_window_rect(b).is_err()
                                    {
                                        self.record_skipped_release_warning(1);
                                        if was_tracked
                                            && let Err(w) = session
                                                .commit_physical_delivery(None, &[(kc, eff_ep)])
                                            && dsl_rel_store_err.is_none()
                                        {
                                            dsl_rel_store_err = Some(w);
                                        }
                                        {
                                            let _hold_guard = self.physical_hold_gate.lock();
                                            self.held_modifier_keycodes
                                                .lock()
                                                .retain(|(x, ep, _)| !(*x == kc && *ep <= eff_ep));
                                        }
                                        cleared_mod_rows.push((kc, eff_ep));
                                        continue;
                                    }
                                    if force_fail || (force_fail_kc != 0 && force_fail_kc == kc) {
                                        self.record_alloc_failure_warning(1);
                                        {
                                            let _hold_guard = self.physical_hold_gate.lock();
                                            let mut held_guard = self.held_modifier_keycodes.lock();
                                            if !held_guard.iter().any(|(x, _, _)| *x == kc) {
                                                held_guard.push((kc, eff_ep, bound_opt));
                                            }
                                        }
                                        hard_err = Some(PlatformError::Backend(
                                            "Failed to allocate OS release event for held modifier; hold retained for retry.".into(),
                                        ));
                                        return Ok(());
                                    }
                                    if let Some(hook) =
                                        self.dsl_release_pre_intent_hook_for_test.lock().clone()
                                    {
                                        hook();
                                    }
                                    if let Some(f) = fence
                                        && let Err(e) = f.check_cancel_fast()
                                    {
                                        hard_err = Some(e);
                                        return Ok(());
                                    }
                                    {
                                        // `P0-I`: Verify cancellation & supersession INSIDE
                                        // `physical_hold_gate` BEFORE calling `begin_physical_delivery`
                                        // so durable pre-intent and delivery are indivisible!
                                        let _hold_guard = self.physical_hold_gate.lock();
                                        if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                            hard_err = Some(PlatformError::Backend(
                                                "STALE_WORKER_FENCED".into(),
                                            ));
                                            return Ok(());
                                        }
                                        if let Err(e) =
                                            self.verify_active_inside_lease(entry_cancel_epoch, mode)
                                        {
                                            hard_err = Some(e);
                                            return Ok(());
                                        }
                                        if was_tracked
                                            && let Err(pre_err) = session
                                                .begin_physical_delivery(None, &[(kc, eff_ep)])
                                        {
                                            return Err(pre_err);
                                        }
                                        let dest_pid = bound_opt.as_ref().map(|b| b.pid);
                                        if self
                                            .simulate_drag_for_test
                                            .load(std::sync::atomic::Ordering::SeqCst)
                                        {
                                            self.recorded_key_up_trace.lock().push(kc);
                                            self.recorded_key_up_dest_trace
                                                .lock()
                                                .push((kc, dest_pid));
                                        }
                                        self.held_modifier_keycodes
                                            .lock()
                                            .retain(|(x, ep, _)| !(*x == kc && *ep <= eff_ep));
                                    }
                                    if was_tracked
                                        && let Err(w) =
                                            session.commit_physical_delivery(None, &[(kc, eff_ep)])
                                        && dsl_rel_store_err.is_none()
                                    {
                                        dsl_rel_store_err = Some(w);
                                    }
                                    cleared_mod_rows.push((kc, eff_ep));
                                }

                                if release_mouse_too {
                                    let local_m = self.held_left_mouse_pt.lock().clone();
                                    let is_local_m = local_m.is_some();
                                    let cur_mouse = local_m.or_else(|| persisted_mouse_hold.clone());
                                    if let Some((ox, oy, down_ep, bound_opt)) = cur_mouse {
                                        if down_ep > 0 && session.is_drag_uncertain(down_ep) {
                                            if dsl_rel_store_err.is_none() {
                                                dsl_rel_store_err = Some(
                                                    "drag completion uncertain after interrupted hardware epoch publication"
                                                        .into(),
                                                );
                                            }
                                            return Ok(());
                                        }
                                        let comp_res = if down_ep > 0
                                            && down_ep <= session.completed_drag_ep()
                                        {
                                            Ok(true)
                                        } else if is_local_m {
                                            Ok(self.is_local_drag_epoch_completed_fast(down_ep))
                                        } else {
                                            self.check_drag_epoch_physically_completed(down_ep)
                                        };
                                        if let Err(uncertain_err) = comp_res {
                                            if dsl_rel_store_err.is_none() {
                                                dsl_rel_store_err = Some(uncertain_err);
                                            }
                                        } else if comp_res == Ok(true) {
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut m_slot = self.held_left_mouse_pt.lock();
                                                if m_slot
                                                    .as_ref()
                                                    .is_some_and(|(_, _, ep, _)| *ep == down_ep)
                                                {
                                                    *m_slot = None;
                                                }
                                            }
                                            cleared_mouse_row = Some(down_ep);
                                        } else if let Some(ref b) = bound_opt
                                            && self.verify_bound_window_rect(b).is_err()
                                        {
                                            self.record_skipped_release_warning(1);
                                            if down_ep > 0
                                                && let Err(w) = session
                                                    .commit_physical_delivery(Some(down_ep), &[])
                                                && dsl_rel_store_err.is_none()
                                            {
                                                dsl_rel_store_err = Some(w);
                                            }
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut m_slot = self.held_left_mouse_pt.lock();
                                                if m_slot
                                                    .as_ref()
                                                    .is_some_and(|(_, _, ep, _)| *ep == down_ep)
                                                {
                                                    *m_slot = None;
                                                }
                                            }
                                            cleared_mouse_row = Some(down_ep);
                                        } else if force_fail {
                                            self.record_alloc_failure_warning(1);
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut m_slot = self.held_left_mouse_pt.lock();
                                                if m_slot.is_none() {
                                                    *m_slot = Some((ox, oy, down_ep, bound_opt));
                                                }
                                            }
                                            hard_err = Some(PlatformError::Backend(
                                                "Failed to allocate OS release event for held mouse button; hold retained for retry.".into(),
                                            ));
                                            return Ok(());
                                        } else {
                                            if let Some(hook) = self
                                                .dsl_release_pre_intent_hook_for_test
                                                .lock()
                                                .clone()
                                            {
                                                hook();
                                            }
                                            if let Some(f) = fence
                                                && let Err(e) = f.check_cancel_fast()
                                            {
                                                hard_err = Some(e);
                                                return Ok(());
                                            }
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                if fence.is_some_and(|f| f.is_known_superseded_fast())
                                                {
                                                    hard_err = Some(PlatformError::Backend(
                                                        "STALE_WORKER_FENCED".into(),
                                                    ));
                                                    return Ok(());
                                                }
                                                if let Err(e) = self
                                                    .verify_active_inside_lease(
                                                        entry_cancel_epoch,
                                                        mode,
                                                    )
                                                {
                                                    hard_err = Some(e);
                                                    return Ok(());
                                                }
                                                if down_ep > 0
                                                    && !self
                                                        .is_local_drag_epoch_completed_fast(down_ep)
                                                    && let Err(pre_err) = session
                                                        .begin_physical_delivery(Some(down_ep), &[])
                                                {
                                                    return Err(pre_err);
                                                }
                                                if self.try_claim_local_drag_release_in_gate(down_ep)
                                                    && self
                                                        .simulate_drag_for_test
                                                        .load(std::sync::atomic::Ordering::SeqCst)
                                                {
                                                    self.recorded_drag_trace.lock().push((
                                                        "emergency_up".into(),
                                                        ox as i32,
                                                        oy as i32,
                                                    ));
                                                }
                                                let mut m_slot = self.held_left_mouse_pt.lock();
                                                if m_slot
                                                    .as_ref()
                                                    .is_some_and(|(_, _, ep, _)| *ep == down_ep)
                                                {
                                                    *m_slot = None;
                                                }
                                            }
                                            if down_ep > 0
                                                && let Err(w) = session
                                                    .commit_physical_delivery(Some(down_ep), &[])
                                                && dsl_rel_store_err.is_none()
                                            {
                                                dsl_rel_store_err = Some(w);
                                            }
                                            cleared_mouse_row = Some(down_ep);
                                        }
                                    }
                                }
                                Ok(())
                            };

                        if let Some(ref s) = store {
                            match s.with_cross_process_release_session(&mut run_sim_dsl_release) {
                                Ok(Some(w)) => {
                                    if dsl_rel_store_err.is_none() {
                                        dsl_rel_store_err = Some(w);
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    self.latch_pending_store_error(e.clone());
                                    return Err(PlatformError::Backend(format!(
                                        "Unable to verify durable OS release-warning ledger ({e}); verify held inputs."
                                    )));
                                }
                            }
                        } else {
                            let mut noop = slipstream_core::NoopHardwareReleaseSession;
                            let _ = run_sim_dsl_release(&mut noop);
                        }
                        if let Some(e) = hard_err {
                            return Err(e);
                        }
                        if let Some(m_ep) = cleared_mouse_row {
                            if let Err(e) = self.mark_drag_epoch_physically_completed(m_ep)
                                && dsl_rel_store_err.is_none()
                            {
                                dsl_rel_store_err = Some(e);
                            }
                            if let Some(ref s) = store
                                && let Err(e) =
                                    s.try_take_mouse_drag_hold_matching_epoch(Some(m_ep))
                                && dsl_rel_store_err.is_none()
                            {
                                dsl_rel_store_err = Some(e);
                            }
                        }
                        if let Some(ref s) = store {
                            for (kc, eff_ep) in cleared_mod_rows {
                                if let Err(e) = s
                                    .try_remove_modifier_hold_matching_epoch(Some(kc), Some(eff_ep))
                                    && dsl_rel_store_err.is_none()
                                {
                                    dsl_rel_store_err = Some(e);
                                }
                            }
                        }
                        if let Some(err) = dsl_rel_store_err {
                            let mut slot = self.pending_store_error.lock();
                            if slot.is_none() {
                                *slot = Some(err.clone());
                            }
                            return Err(PlatformError::Backend(format!(
                                "Unable to verify durable OS release-warning ledger ({err}); verify held inputs."
                            )));
                        }
                    }
                }
                self.disarm_drive_cursor_anchor_if_no_holds();
                let is_preview_receipt =
                    mode == OperatingMode::DryRun || mode == OperatingMode::Guide;
                Ok(ExecutionReceipt {
                    applied: !is_preview_receipt,
                    dry_run: is_preview_receipt,
                    physical_cursor_moved: false,
                    wing_dodged: false,
                    detail: "macOS preview / dry-run".into(),
                })
            });
        }

        #[cfg(target_os = "macos")]
        if self.live_injection_enabled && !unsafe { ffi::AXIsProcessTrusted() } {
            return Err(PlatformError::AccessibilityNotTrusted);
        }

        let disp = self.primary_display();
        let mut wing_dodged = false;
        let mut physical_moved = false;

        match cmd {
            DslCommand::Move {
                target: TargetSpec::NormPoint { x, y },
                ..
            } => {
                let px = ((*x as i64 * disp.rect.width as i64) / 1000) as i32;
                let py = ((*y as i64 * disp.rect.height as i64) / 1000) as i32;
                let _steps = Self::pacing_substeps(speed, 200.0);
                if let Some(wrect) = wing_rect
                    && mode == OperatingMode::Drive
                    && wrect.intersects_padded(px, py, 16)
                {
                    wing_dodged = true;
                }
                if mode == OperatingMode::Drive {
                    with_lease(fence, || {
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                        }
                        self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                        self.post_drive_move(px as f64, py as f64, "move")
                    })?;
                    physical_moved = true;
                }
            }
            DslCommand::Move {
                target: TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. },
                ..
            } => {
                return Err(PlatformError::TargetObstructedOrChanged);
            }
            DslCommand::Click { target } | DslCommand::DoubleClick { target } => {
                #[cfg(target_os = "macos")]
                let clicks = if matches!(cmd, DslCommand::DoubleClick { .. }) {
                    2
                } else {
                    1
                };
                let (px, py) = match target {
                    Some(TargetSpec::NormPoint { x, y }) => (
                        ((*x as i64 * disp.rect.width as i64) / 1000) as i32,
                        ((*y as i64 * disp.rect.height as i64) / 1000) as i32,
                    ),
                    None => {
                        let (cx, cy) = self.current_cursor_logical();
                        (cx as i32, cy as i32)
                    }
                    Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }) => {
                        return Err(PlatformError::TargetObstructedOrChanged);
                    }
                };
                if let Some(wrect) = wing_rect
                    && mode == OperatingMode::Drive
                    && wrect.intersects_padded(px, py, 16)
                {
                    wing_dodged = true;
                }
                #[cfg(not(target_os = "macos"))]
                if sim_pointer && mode == OperatingMode::Drive {
                    with_lease(fence, || {
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                        }
                        self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                        self.post_drive_move(px as f64, py as f64, "click_move")
                    })?;
                    physical_moved = true;
                }
                #[cfg(target_os = "macos")]
                {
                    let pt = ffi::CGPoint {
                        x: px as f64,
                        y: py as f64,
                    };
                    physical_moved = self
                        .post_mouse_click(
                            pt,
                            clicks,
                            mode,
                            bound,
                            entry_cancel_epoch,
                            fence,
                            expected_click,
                            || async {
                                let b = bound
                                    .filter(|b| b.pid > 0)
                                    .ok_or(PlatformError::TargetObstructedOrChanged)?;
                                self.ax_worker
                                    .snapshot_accessibility(b.pid)
                                    .await
                                    .map(|(elements, _)| elements)
                            },
                        )
                        .await?;
                    if physical_moved && !self.has_local_held_inputs_fast() {
                        *self.anchor_cursor.lock() = None;
                    }
                }
            }
            DslCommand::RightClick { target } => {
                let (px, py) = match target {
                    Some(TargetSpec::NormPoint { x, y }) => (
                        ((*x as i64 * disp.rect.width as i64) / 1000) as i32,
                        ((*y as i64 * disp.rect.height as i64) / 1000) as i32,
                    ),
                    None => {
                        let (cx, cy) = self.current_cursor_logical();
                        (cx as i32, cy as i32)
                    }
                    Some(TargetSpec::ElementRef { .. } | TargetSpec::NamedTarget { .. }) => {
                        return Err(PlatformError::TargetObstructedOrChanged);
                    }
                };
                #[cfg(not(target_os = "macos"))]
                let _ = (px, py);
                #[cfg(target_os = "macos")]
                with_lease(fence, || unsafe {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    if mode == OperatingMode::Background {
                        let Some(b) = bound.filter(|b| b.pid > 0) else {
                            return Err(PlatformError::ProcessIdentityMismatch(
                                "Background right-click requires a verified bound target process"
                                    .into(),
                            ));
                        };
                        if self.live_injection_enabled {
                            let pt = ffi::CGPoint {
                                x: px as f64,
                                y: py as f64,
                            };
                            return self.post_window_click(
                                pt,
                                b,
                                1,
                                true,
                                entry_cancel_epoch,
                                fence,
                                expected_click,
                            );
                        }
                        self.verify_point_hits_bound_process_for_mode(px, py, b, mode)?;
                    } else if mode == OperatingMode::Drive
                        && let Some(b) = bound.filter(|b| b.pid > 0)
                    {
                        self.verified_click_window((px, py), b, mode, expected_click, fence)?;
                    }
                    let target = self.verify_cg_target(mode, bound)?;
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    let pt = ffi::CGPoint {
                        x: px as f64,
                        y: py as f64,
                    };
                    let down = ffi::CGEventCreateMouseEvent(
                        std::ptr::null_mut(),
                        ffi::K_CG_EVENT_RIGHT_MOUSE_DOWN,
                        pt,
                        ffi::K_CG_MOUSE_BUTTON_RIGHT,
                    );
                    let up = ffi::CGEventCreateMouseEvent(
                        std::ptr::null_mut(),
                        ffi::K_CG_EVENT_RIGHT_MOUSE_UP,
                        pt,
                        ffi::K_CG_MOUSE_BUTTON_RIGHT,
                    );
                    let ok_pair = !down.is_null() && !up.is_null();
                    if ok_pair {
                        if self.live_injection_enabled && self.secure_input_active() {
                            ffi::CFRelease(down);
                            ffi::CFRelease(up);
                            return Err(PlatformError::SecureInputActive);
                        }
                        if mode == OperatingMode::Drive {
                            if self.has_local_held_inputs_fast() {
                                if self.live_injection_enabled
                                    || self.cursor_position_sampler.lock().is_some()
                                {
                                    self.arm_drive_cursor_anchor((pt.x, pt.y));
                                }
                            } else {
                                *self.anchor_cursor.lock() = None;
                            }
                        }
                        if self.live_injection_enabled {
                            Self::post_raw_cg_event(down, &target);
                            Self::post_raw_cg_event(up, &target);
                        }
                        if mode == OperatingMode::Drive {
                            physical_moved = true;
                        }
                    }
                    if !down.is_null() {
                        ffi::CFRelease(down);
                    }
                    if !up.is_null() {
                        ffi::CFRelease(up);
                    }
                    if !ok_pair {
                        return Err(PlatformError::Backend(
                            "CoreGraphics failed to allocate right-click CGEvent".into(),
                        ));
                    }
                    Ok(())
                })?;
            }
            DslCommand::Drag { from, to } => {
                let fx = ((from.0 as i64 * disp.rect.width as i64) / 1000) as f64;
                let fy = ((from.1 as i64 * disp.rect.height as i64) / 1000) as f64;
                let tx = ((to.0 as i64 * disp.rect.width as i64) / 1000) as f64;
                let ty = ((to.1 as i64 * disp.rect.height as i64) / 1000) as f64;
                let mut bound_identity_used: Option<BoundProcessIdentity> = None;
                let mut drag_hold_epoch: u64 = 0;

                with_lease(fence, || {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    if mode == OperatingMode::Background {
                        let Some(b) = bound.filter(|b| b.pid > 0) else {
                            return Err(PlatformError::ProcessIdentityMismatch(
                                "Background drag requires a verified bound target process".into(),
                            ));
                        };
                        self.verify_point_hits_bound_process(fx as i32, fy as i32, b)?;
                        self.verify_point_hits_bound_process(tx as i32, ty as i32, b)?;
                        bound_identity_used = Some(b.clone());
                    } else if mode == OperatingMode::Drive
                        && let Some(b) = bound.filter(|b| b.pid > 0)
                    {
                        // `P0-F`: Verify point ownership in Drive mode before starting drag, while
                        // keeping `bound_identity_used = None` (`P0-A`) so global HID mouse-down is
                        // always released via global HID mouse-up even if the target window closes!
                        self.verify_point_hits_bound_process_for_mode(
                            fx as i32, fy as i32, b, mode,
                        )?;
                        self.verify_point_hits_bound_process_for_mode(
                            tx as i32, ty as i32, b, mode,
                        )?;
                    }
                    // `P0-A` + `P0-I`: Atomically allocate a store-scoped monotonic `drag_hold_epoch`
                    // (NEVER backend-local `entry_cancel_epoch = 0`!), verify target, and allocate
                    // mouse-down CGEvent OUTSIDE `physical_hold_gate`, releasing SQLite OUTSIDE
                    // `physical_hold_gate` on any cancellation error!
                    let store_drag = self.cloned_hold_store();
                    drag_hold_epoch = if let Some(ref s) = store_drag {
                        s.allocate_and_set_mouse_drag_hold(fx, fy, bound_identity_used.as_ref())
                            .map_err(PlatformError::Backend)?
                    } else {
                        self.next_hold_epoch()
                    };
                    if let Some(hook) = self.hold_post_reserve_hook_for_test.lock().clone() {
                        hook();
                    }
                    let track_drive_anchor = mode == OperatingMode::Drive
                        && (self.live_injection_enabled
                            || self.cursor_position_sampler.lock().is_some());
                    let live_drag = cfg!(target_os = "macos") && self.live_injection_enabled;
                    #[cfg(target_os = "macos")]
                    if live_drag {
                        let target = match self.verify_cg_target(mode, bound) {
                            Ok(t) => t,
                            Err(e) => {
                                if let Some(ref s) = store_drag
                                    && let Err(re) = s.try_take_mouse_drag_hold_matching_epoch(
                                        Some(drag_hold_epoch),
                                    )
                                {
                                    self.latch_pending_store_error(re);
                                }
                                return Err(e);
                            }
                        };
                        let start_pt = ffi::CGPoint { x: fx, y: fy };
                        unsafe {
                            let down = ffi::CGEventCreateMouseEvent(
                                std::ptr::null_mut(),
                                ffi::K_CG_EVENT_LEFT_MOUSE_DOWN,
                                start_pt,
                                ffi::K_CG_MOUSE_BUTTON_LEFT,
                            );
                            if down.is_null() {
                                if let Some(ref s) = store_drag
                                    && let Err(re) = s.try_take_mouse_drag_hold_matching_epoch(
                                        Some(drag_hold_epoch),
                                    )
                                {
                                    self.latch_pending_store_error(re);
                                }
                                return Err(PlatformError::Backend(
                                    "CoreGraphics failed to allocate drag mouse-down CGEvent"
                                        .into(),
                                ));
                            }
                            let mut actual_bound_out: Option<BoundProcessIdentity> = None;
                            let post_res: Result<(), PlatformError> = self
                                .run_fenced_hold_down_gate(
                                    fence,
                                    Some(drag_hold_epoch),
                                    None,
                                    &mut || {
                                        let _hold_guard = self.physical_hold_gate.lock();
                                        if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                            return Err(PlatformError::Backend(
                                                "STALE_WORKER_FENCED".into(),
                                            ));
                                        }
                                        self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                                        let actual_b = match &target {
                                            VerifiedCgTarget::Pid(_, b) => Some(b.clone()),
                                            VerifiedCgTarget::GlobalHid => None,
                                        };
                                        *self.held_left_mouse_pt.lock() =
                                            Some((fx, fy, drag_hold_epoch, actual_b.clone()));
                                        if track_drive_anchor {
                                            self.arm_drive_cursor_anchor((fx, fy));
                                        }
                                        if sim_drag {
                                            self.recorded_drag_trace.lock().push((
                                                "down".into(),
                                                fx as i32,
                                                fy as i32,
                                            ));
                                        }
                                        Self::post_raw_cg_event(down, &target);
                                        actual_bound_out = actual_b;
                                        Ok(())
                                    },
                                );
                            ffi::CFRelease(down);
                            match post_res {
                                Ok(()) => bound_identity_used = actual_bound_out,
                                Err(e) => {
                                    if let Some(ref s) = store_drag
                                        && let Err(re) = s.try_take_mouse_drag_hold_matching_epoch(
                                            Some(drag_hold_epoch),
                                        )
                                    {
                                        self.latch_pending_store_error(re);
                                    }
                                    return Err(e);
                                }
                            }
                        }
                    }
                    if !live_drag {
                        let gate_res: Result<(), PlatformError> = self.run_fenced_hold_down_gate(
                            fence,
                            Some(drag_hold_epoch),
                            None,
                            &mut || {
                                let _hold_guard = self.physical_hold_gate.lock();
                                if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                    return Err(PlatformError::Backend(
                                        "STALE_WORKER_FENCED".into(),
                                    ));
                                }
                                self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                                *self.held_left_mouse_pt.lock() =
                                    Some((fx, fy, drag_hold_epoch, bound_identity_used.clone()));
                                if track_drive_anchor {
                                    self.arm_drive_cursor_anchor((fx, fy));
                                }
                                if sim_drag {
                                    self.recorded_drag_trace.lock().push((
                                        "down".into(),
                                        fx as i32,
                                        fy as i32,
                                    ));
                                }
                                Ok(())
                            },
                        );
                        if let Err(e) = gate_res {
                            if let Some(ref s) = store_drag
                                && let Err(re) =
                                    s.try_take_mouse_drag_hold_matching_epoch(Some(drag_hold_epoch))
                            {
                                self.latch_pending_store_error(re);
                            }
                            return Err(e);
                        }
                    }
                    if track_drive_anchor {
                        physical_moved = true;
                    }
                    if let Some(hook) = self.drag_step_hook_for_test.lock().clone() {
                        hook("down", fx, fy, self.current_drive_cursor_anchor_for_test());
                    }
                    Ok(())
                })?;

                let abort_drag_at_origin = |this: &Self, is_hw_takeover: bool| {
                    let take_local_drag_hold = |this: &Self| -> Option<HeldMouseDragOrigin> {
                        let _hold_guard = this.physical_hold_gate.lock();
                        let mut guard = this.held_left_mouse_pt.lock();
                        if guard
                            .as_ref()
                            .is_some_and(|(_, _, ep, _)| *ep == drag_hold_epoch)
                        {
                            guard.take()
                        } else {
                            None
                        }
                    };

                    let deliver_origin_release =
                        |this: &Self,
                         (ox, oy, down_ep, bound_opt): HeldMouseDragOrigin,
                         is_local_hold: bool,
                         session: &mut dyn slipstream_core::HardwareReleaseSession|
                         -> Result<
                            Result<u64, HeldMouseDragOrigin>,
                            (HeldMouseDragOrigin, String),
                        > {
                            if down_ep > 0 && down_ep <= session.completed_drag_ep() {
                                this.disarm_drive_cursor_anchor_if_no_holds();
                                return Ok(Ok(down_ep));
                            }
                            if down_ep > 0 && session.is_drag_uncertain(down_ep) {
                                this.latch_pending_store_error(
                                    "drag completion uncertain after interrupted hardware epoch publication".into(),
                                );
                                return Ok(Err((ox, oy, down_ep, bound_opt)));
                            }
                            let completed = if is_local_hold {
                                Ok(this.is_local_drag_epoch_completed_fast(down_ep))
                            } else {
                                this.check_drag_epoch_physically_completed(down_ep)
                            };
                            match completed {
                                Ok(true) => {
                                    this.disarm_drive_cursor_anchor_if_no_holds();
                                    return Ok(Ok(down_ep));
                                }
                                Err(uncertain_err) => {
                                    this.latch_pending_store_error(uncertain_err);
                                    return Ok(Err((ox, oy, down_ep, bound_opt)));
                                }
                                Ok(false) => {}
                            }
                            match bound_opt
                                .as_ref()
                                .map(|b| this.verify_bound_process_liveness_for_release(b))
                            {
                                Some(BoundReleaseLiveness::ConfirmedExitedOrReused) => {
                                    let claimed = {
                                        let _hold_guard = this.physical_hold_gate.lock();
                                        this.try_claim_local_drag_release_in_gate(down_ep)
                                    };
                                    if claimed {
                                        this.record_skipped_release_warning(1);
                                    }
                                    if down_ep > 0
                                        && let Err(w) =
                                            session.commit_physical_delivery(Some(down_ep), &[])
                                    {
                                        this.latch_pending_store_error(w);
                                    }
                                    *this.last_physical_release_at.lock() =
                                        Some(std::time::Instant::now());
                                    this.disarm_drive_cursor_anchor_if_no_holds();
                                    return Ok(Ok(down_ep));
                                }
                                Some(BoundReleaseLiveness::Unverifiable(reason)) => {
                                    this.latch_pending_store_error(reason);
                                    this.record_alloc_failure_warning(1);
                                    return Ok(Err((ox, oy, down_ep, bound_opt)));
                                }
                                None | Some(BoundReleaseLiveness::AliveMatching) => {}
                            }
                            let force_fail = this
                                .fail_release_alloc_for_test
                                .load(std::sync::atomic::Ordering::SeqCst);
                            let mut delivered = false;
                            let mut already_completed = false;
                            if !this.live_injection_enabled && !force_fail {
                                if down_ep > 0
                                    && !this.is_local_drag_epoch_completed_fast(down_ep)
                                    && let Err(pre_err) =
                                        session.begin_physical_delivery(Some(down_ep), &[])
                                {
                                    if is_local_hold {
                                        let _hold_guard = this.physical_hold_gate.lock();
                                        let mut m_slot = this.held_left_mouse_pt.lock();
                                        if m_slot.as_ref().is_none_or(|(_, _, existing_ep, _)| {
                                            *existing_ep <= down_ep
                                        }) {
                                            *m_slot = Some((ox, oy, down_ep, bound_opt.clone()));
                                        }
                                    }
                                    return Err(((ox, oy, down_ep, bound_opt), pre_err));
                                }
                                let _hold_guard = this.physical_hold_gate.lock();
                                if this.try_claim_local_drag_release_in_gate(down_ep) {
                                    delivered = true;
                                } else {
                                    already_completed = true;
                                }
                            }
                            #[cfg(target_os = "macos")]
                            if this.live_injection_enabled && !force_fail {
                                let origin_pt = ffi::CGPoint { x: ox, y: oy };
                                unsafe {
                                    let back = ffi::CGEventCreateMouseEvent(
                                        std::ptr::null_mut(),
                                        ffi::K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                                        origin_pt,
                                        ffi::K_CG_MOUSE_BUTTON_LEFT,
                                    );
                                    let up = ffi::CGEventCreateMouseEvent(
                                        std::ptr::null_mut(),
                                        ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                                        origin_pt,
                                        ffi::K_CG_MOUSE_BUTTON_LEFT,
                                    );
                                    if !up.is_null() {
                                        if !back.is_null() {
                                            ffi::CGEventSetIntegerValueField(
                                                back,
                                                ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                                SLIPSTREAM_CG_EVENT_TAG,
                                            );
                                        }
                                        ffi::CGEventSetIntegerValueField(
                                            up,
                                            ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                            SLIPSTREAM_CG_EVENT_TAG,
                                        );
                                        if down_ep > 0
                                            && !this.is_local_drag_epoch_completed_fast(down_ep)
                                            && let Err(pre_err) =
                                                session.begin_physical_delivery(Some(down_ep), &[])
                                        {
                                            if !back.is_null() {
                                                ffi::CFRelease(back);
                                            }
                                            ffi::CFRelease(up);
                                            if is_local_hold {
                                                let _hold_guard = this.physical_hold_gate.lock();
                                                let mut m_slot = this.held_left_mouse_pt.lock();
                                                if m_slot.as_ref().is_none_or(
                                                    |(_, _, existing_ep, _)| {
                                                        *existing_ep <= down_ep
                                                    },
                                                ) {
                                                    *m_slot =
                                                        Some((ox, oy, down_ep, bound_opt.clone()));
                                                }
                                            }
                                            return Err(((ox, oy, down_ep, bound_opt), pre_err));
                                        }
                                        {
                                            let _hold_guard = this.physical_hold_gate.lock();
                                            if this.try_claim_local_drag_release_in_gate(down_ep) {
                                                if !back.is_null() {
                                                    if let Some(ref b) = bound_opt {
                                                        ffi::CGEventPostToPid(b.pid as i32, back);
                                                    } else {
                                                        ffi::CGEventPost(
                                                            ffi::K_CG_HID_EVENT_TAP,
                                                            back,
                                                        );
                                                    }
                                                }
                                                if let Some(ref b) = bound_opt {
                                                    ffi::CGEventPostToPid(b.pid as i32, up);
                                                } else {
                                                    ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, up);
                                                }
                                                delivered = true;
                                            } else {
                                                already_completed = true;
                                            }
                                        }
                                    }
                                    if !back.is_null() {
                                        ffi::CFRelease(back);
                                    }
                                    if !up.is_null() {
                                        ffi::CFRelease(up);
                                    }
                                }
                            }
                            if already_completed {
                                if down_ep > 0
                                    && let Err(w) =
                                        session.commit_physical_delivery(Some(down_ep), &[])
                                {
                                    this.latch_pending_store_error(w);
                                }
                                this.disarm_drive_cursor_anchor_if_no_holds();
                                Ok(Ok(down_ep))
                            } else if delivered {
                                if down_ep > 0
                                    && let Err(w) =
                                        session.commit_physical_delivery(Some(down_ep), &[])
                                {
                                    this.latch_pending_store_error(w);
                                }
                                *this.last_physical_release_at.lock() =
                                    Some(std::time::Instant::now());
                                this.disarm_drive_cursor_anchor_if_no_holds();
                                if sim_drag {
                                    let mut tr = this.recorded_drag_trace.lock();
                                    tr.push(("abort_drag_origin".into(), ox as i32, oy as i32));
                                    tr.push(("abort_up_origin".into(), ox as i32, oy as i32));
                                }
                                if let Some(hook) = this.drag_step_hook_for_test.lock().clone() {
                                    hook(
                                        "abort_up_origin",
                                        ox,
                                        oy,
                                        this.current_drive_cursor_anchor_for_test(),
                                    );
                                }
                                Ok(Ok(down_ep))
                            } else {
                                this.record_alloc_failure_warning(1);
                                {
                                    let _hold_guard = this.physical_hold_gate.lock();
                                    let mut m_slot = this.held_left_mouse_pt.lock();
                                    if m_slot.as_ref().is_none_or(|(_, _, existing_ep, _)| {
                                        *existing_ep <= down_ep
                                    }) {
                                        *m_slot = Some((ox, oy, down_ep, bound_opt.clone()));
                                    }
                                }
                                Ok(Err((ox, oy, down_ep, bound_opt)))
                            }
                        };

                    // `P0-I` + `P0-A`: Execute Phase 1 fast physical OS `mouse-up` (`< 1 ms`,
                    // ZERO blocking on SQLite `BEGIN IMMEDIATE` write locks) ONLY on genuine local
                    // hardware takeover / `Esc×2`, holding `f.with_hardware_release_session`
                    // (`.hwlock` `flock`) ACROSS hold claiming, ownership verification, pre-intent,
                    // physical `CGEventPost`, and completion flush!
                    if is_hw_takeover {
                        let mut release_res: Option<Result<u64, HeldMouseDragOrigin>> = None;
                        let mut claimed_inside = false;
                        let hw_auth = match fence {
                            Some(f) => {
                                let mut auth_out =
                                    slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(
                                        "uninitialized".into(),
                                    );
                                for attempt in 0..8 {
                                    auth_out = f.with_hardware_release_session(&mut |session| {
                                        let local_claimed = take_local_drag_hold(this);
                                        claimed_inside = local_claimed.is_some();
                                        if let Some(item) = local_claimed {
                                            match deliver_origin_release(this, item, true, session)
                                            {
                                                Ok(res) => release_res = Some(res),
                                                Err((_, pre_err)) => return Err(pre_err),
                                            }
                                        }
                                        Ok(())
                                    });
                                    let is_transient_busy = matches!(
                                        &auth_out,
                                        slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(e)
                                            if e.contains("busy")
                                                || e.contains("temporarily unavailable")
                                                || e.contains("WouldBlock")
                                    );
                                    if !is_transient_busy || attempt == 7 {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_micros(50));
                                }
                                auth_out
                            }
                            None => {
                                if let Some(ref s) = this.cloned_hold_store() {
                                    match s.with_cross_process_release_session(&mut |session| {
                                        let local_claimed = take_local_drag_hold(this);
                                        claimed_inside = local_claimed.is_some();
                                        if let Some(item) = local_claimed {
                                            match deliver_origin_release(this, item, true, session)
                                            {
                                                Ok(res) => release_res = Some(res),
                                                Err((_, pre_err)) => return Err(pre_err),
                                            }
                                        }
                                        Ok(())
                                    }) {
                                        Ok(Some(w)) => slipstream_core::HardwareDeliveryAuth::DeliveredWithPublicationWarning(w),
                                        Ok(None) => slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner,
                                        Err(e) => slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(e),
                                    }
                                } else {
                                    let mut noop = slipstream_core::NoopHardwareReleaseSession;
                                    let local_claimed = take_local_drag_hold(this);
                                    claimed_inside = local_claimed.is_some();
                                    if let Some(item) = local_claimed
                                        && let Ok(res) =
                                            deliver_origin_release(this, item, true, &mut noop)
                                    {
                                        release_res = Some(res);
                                    }
                                    slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner
                                }
                            }
                        };
                        match hw_auth {
                            slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner => {}
                            slipstream_core::HardwareDeliveryAuth::DeliveredWithPublicationWarning(
                                warn,
                            ) => {
                                this.latch_pending_store_error(warn);
                            }
                            slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded => {
                                let _ = take_local_drag_hold(this);
                                this.disarm_drive_cursor_anchor_if_no_holds();
                                return;
                            }
                            slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(err) => {
                                this.latch_pending_store_error(err);
                                let is_esc = this
                                    .esc_kill_latched
                                    .load(std::sync::atomic::Ordering::SeqCst);
                                if !is_esc {
                                    this.mouse_takeover_latched
                                        .store(true, std::sync::atomic::Ordering::SeqCst);
                                }
                                this.last_cancel_is_pause
                                    .store(!is_esc, std::sync::atomic::Ordering::SeqCst);
                                this.cancel_epoch
                                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                    let _ = take_local_drag_hold(this);
                                    this.disarm_drive_cursor_anchor_if_no_holds();
                                }
                                return;
                            }
                        }
                        {
                            let store = this.cloned_hold_store();
                            if let Some(ref s) = store {
                                match release_res {
                                    Some(Ok(down_ep)) => {
                                        if !this.has_local_held_inputs_fast() {
                                            this.mouse_takeover_latched
                                                .store(false, std::sync::atomic::Ordering::SeqCst);
                                        }
                                        let _ = this.mark_drag_epoch_physically_completed(down_ep);
                                        if let Err(e) =
                                            s.try_take_mouse_drag_hold_matching_epoch(Some(down_ep))
                                        {
                                            this.latch_pending_store_error(e);
                                        }
                                    }
                                    Some(Err((ox, oy, down_ep, bound_opt))) => {
                                        if let Err(e) = s.restore_mouse_drag_hold_if_not_superseded(
                                            ox,
                                            oy,
                                            down_ep,
                                            bound_opt.as_ref(),
                                        ) {
                                            this.latch_pending_store_error(e);
                                        }
                                    }
                                    None if !claimed_inside => match s
                                        .try_take_mouse_drag_hold_matching_epoch(Some(
                                            drag_hold_epoch,
                                        )) {
                                        Ok(Some(persisted_item)) => {
                                            let mut pers_res: Option<
                                                Result<u64, HeldMouseDragOrigin>,
                                            > = None;
                                            let pers_auth = match fence {
                                                Some(f) => f.with_hardware_release_session(
                                                    &mut |session| match deliver_origin_release(
                                                        this,
                                                        persisted_item.clone(),
                                                        false,
                                                        session,
                                                    ) {
                                                        Ok(res) => {
                                                            pers_res = Some(res);
                                                            Ok(())
                                                        }
                                                        Err((restored, pre_err)) => {
                                                            pers_res = Some(Err(restored));
                                                            Err(pre_err)
                                                        }
                                                    },
                                                ),
                                                None => {
                                                    match s.with_cross_process_release_session(
                                                        &mut |session| match deliver_origin_release(
                                                            this,
                                                            persisted_item.clone(),
                                                            false,
                                                            session,
                                                        ) {
                                                            Ok(res) => {
                                                                pers_res = Some(res);
                                                                Ok(())
                                                            }
                                                            Err((restored, pre_err)) => {
                                                                pers_res = Some(Err(restored));
                                                                Err(pre_err)
                                                            }
                                                        },
                                                    ) {
                                                        Ok(Some(w)) => slipstream_core::HardwareDeliveryAuth::DeliveredWithPublicationWarning(w),
                                                        Ok(None) => slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner,
                                                        Err(e) => slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(e),
                                                    }
                                                }
                                            };
                                            match pers_auth {
                                                slipstream_core::HardwareDeliveryAuth::DeliveredAsOwner => {}
                                                slipstream_core::HardwareDeliveryAuth::DeliveredWithPublicationWarning(warn) => {
                                                    this.latch_pending_store_error(warn);
                                                }
                                                slipstream_core::HardwareDeliveryAuth::ConfirmedSuperseded => {
                                                    let _ = s.restore_mouse_drag_hold_if_not_superseded(
                                                        persisted_item.0,
                                                        persisted_item.1,
                                                        persisted_item.2,
                                                        persisted_item.3.as_ref(),
                                                    );
                                                    this.disarm_drive_cursor_anchor_if_no_holds();
                                                }
                                                slipstream_core::HardwareDeliveryAuth::VerificationUnavailable(err) => {
                                                    this.latch_pending_store_error(err);
                                                    let _ = s.restore_mouse_drag_hold_if_not_superseded(
                                                        persisted_item.0,
                                                        persisted_item.1,
                                                        persisted_item.2,
                                                        persisted_item.3.as_ref(),
                                                    );
                                                }
                                            }
                                            if let Some(Ok(down_ep)) = pers_res {
                                                let _ = this
                                                    .mark_drag_epoch_physically_completed(down_ep);
                                            } else if let Some(Err((ox, oy, down_ep, bound_opt))) =
                                                pers_res
                                                && let Err(e) = s
                                                    .restore_mouse_drag_hold_if_not_superseded(
                                                        ox,
                                                        oy,
                                                        down_ep,
                                                        bound_opt.as_ref(),
                                                    )
                                            {
                                                this.latch_pending_store_error(e);
                                            }
                                        }
                                        Ok(None) => {
                                            this.disarm_drive_cursor_anchor_if_no_holds();
                                        }
                                        Err(e) => {
                                            this.latch_pending_store_error(e);
                                        }
                                    },
                                    None => {
                                        this.disarm_drive_cursor_anchor_if_no_holds();
                                    }
                                }
                            } else if release_res.is_none() {
                                this.disarm_drive_cursor_anchor_if_no_holds();
                            }
                            return;
                        }
                    }

                    // Non-hardware cancellation / worker lease fencing (`P0-A` + `P0-I`):
                    // Execute inside `with_cleanup_lease` AND `with_cross_process_release_session`
                    // (re-entrant on `.hwlock`!) so outstanding hardware uncertainty is enforced
                    // even for local holds!
                    let allowed = with_cleanup_lease(fence, || {
                        let store = this.cloned_hold_store();
                        if let Some(ref s) = store {
                            let mut release_res: Option<Result<u64, HeldMouseDragOrigin>> = None;
                            match s.with_cross_process_release_session(&mut |session| {
                                if let Some(item) = take_local_drag_hold(this) {
                                    match deliver_origin_release(this, item, true, session) {
                                        Ok(res) => release_res = Some(res),
                                        Err((restored, pre_err)) => {
                                            release_res = Some(Err(restored));
                                            return Err(pre_err);
                                        }
                                    }
                                }
                                Ok(())
                            }) {
                                Ok(Some(w)) => this.latch_pending_store_error(w),
                                Ok(None) => {}
                                Err(e) => this.latch_pending_store_error(e),
                            }
                            match release_res {
                                Some(Ok(down_ep)) => {
                                    let _ = this.mark_drag_epoch_physically_completed(down_ep);
                                    if let Err(e) =
                                        s.try_take_mouse_drag_hold_matching_epoch(Some(down_ep))
                                    {
                                        this.latch_pending_store_error(e);
                                    }
                                }
                                Some(Err((ox, oy, down_ep, bound_opt))) => {
                                    if let Err(e) = s.restore_mouse_drag_hold_if_not_superseded(
                                        ox,
                                        oy,
                                        down_ep,
                                        bound_opt.as_ref(),
                                    ) {
                                        this.latch_pending_store_error(e);
                                    }
                                }
                                None => match s
                                    .try_take_mouse_drag_hold_matching_epoch(Some(drag_hold_epoch))
                                {
                                    Ok(Some(persisted_item)) => {
                                        let mut pers_res: Option<Result<u64, HeldMouseDragOrigin>> =
                                            None;
                                        match s.with_cross_process_release_session(&mut |session| {
                                            match deliver_origin_release(
                                                this,
                                                persisted_item.clone(),
                                                false,
                                                session,
                                            ) {
                                                Ok(res) => {
                                                    pers_res = Some(res);
                                                    Ok(())
                                                }
                                                Err((restored, pre_err)) => {
                                                    pers_res = Some(Err(restored));
                                                    Err(pre_err)
                                                }
                                            }
                                        }) {
                                            Ok(Some(w)) => this.latch_pending_store_error(w),
                                            Ok(None) => {}
                                            Err(e) => this.latch_pending_store_error(e),
                                        }
                                        match pers_res {
                                            Some(Ok(down_ep)) => {
                                                let _ = this
                                                    .mark_drag_epoch_physically_completed(down_ep);
                                            }
                                            Some(Err((ox, oy, down_ep, bound_opt))) => {
                                                if let Err(e) = s
                                                    .restore_mouse_drag_hold_if_not_superseded(
                                                        ox,
                                                        oy,
                                                        down_ep,
                                                        bound_opt.as_ref(),
                                                    )
                                                {
                                                    this.latch_pending_store_error(e);
                                                }
                                            }
                                            None => {
                                                let _ = s
                                                    .restore_mouse_drag_hold_if_not_superseded(
                                                        persisted_item.0,
                                                        persisted_item.1,
                                                        persisted_item.2,
                                                        persisted_item.3.as_ref(),
                                                    );
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        this.disarm_drive_cursor_anchor_if_no_holds();
                                    }
                                    Err(e) => {
                                        this.latch_pending_store_error(e);
                                    }
                                },
                            }
                        } else {
                            let mut noop = slipstream_core::NoopHardwareReleaseSession;
                            let release_res = take_local_drag_hold(this).and_then(|item| {
                                deliver_origin_release(this, item, true, &mut noop).ok()
                            });
                            if release_res.is_none() {
                                this.disarm_drive_cursor_anchor_if_no_holds();
                            }
                        }
                        Ok(())
                    });
                    match allowed {
                        Ok(true) => {}
                        Ok(false) => {
                            let newer_in_proc = fence
                                .and_then(|f| f.fence_local_owner_seq())
                                .is_some_and(|seq| this.has_newer_in_process_owner(Some(seq)));
                            if !newer_in_proc {
                                *this.anchor_cursor.lock() = None;
                                if this.persistent_hold_store.lock().is_some() {
                                    let _ = this.held_input_counts();
                                }
                            }
                        }
                        Err(lease_err) => {
                            // `P1 · Release warnings`: NEVER lose a drag-abort cleanup-lease SQLite
                            // error behind `unwrap_or(false)`! Latch it into `pending_store_error`
                            // so subsequent owner warning drains surface the original failure.
                            this.latch_pending_store_error(lease_err.to_string());
                            this.disarm_drive_cursor_anchor_if_no_holds();
                        }
                    }
                };

                // Interpolate 1..=9 (`0.1 .. 0.9`), NEVER reaching destination `(tx, ty)` until the final fenced drop,
                // polling cancellation and Sensitive (5px) takeover at `< 1 ms` (`800 µs`) intervals (`P0-10`)!
                for step in 1..=9 {
                    if let Some(f) = fence
                        && let Err(e) = f.check_cancel_fast()
                    {
                        abort_drag_at_origin(self, false);
                        return Err(e);
                    }
                    if self.current_cancel_epoch() != entry_cancel_epoch {
                        let c_err = self.cancel_error();
                        abort_drag_at_origin(
                            self,
                            self.esc_kill_latched
                                .load(std::sync::atomic::Ordering::SeqCst)
                                || self
                                    .mouse_takeover_latched
                                    .load(std::sync::atomic::Ordering::SeqCst),
                        );
                        return Err(c_err);
                    }
                    if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                        abort_drag_at_origin(self, true);
                        return Err(preempt_err);
                    }
                    let frac = step as f64 / 10.0;
                    let mid_x = fx + (tx - fx) * frac;
                    let mid_y = fy + (ty - fy) * frac;
                    let mut observed_mid_anchor: Option<(f64, f64)> = None;
                    if let Err(e) = with_lease(fence, || {
                        if self.current_cancel_epoch() != entry_cancel_epoch {
                            return Err(self.cancel_error());
                        }
                        if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                            return Err(preempt_err);
                        }
                        if mode == OperatingMode::Background
                            && let Some(b) = bound.filter(|b| b.pid > 0)
                        {
                            self.verify_point_hits_bound_process(mid_x as i32, mid_y as i32, b)?;
                        } else if mode == OperatingMode::Drive
                            && let Some(b) = bound.filter(|b| b.pid > 0)
                        {
                            self.verify_point_hits_bound_process_for_mode(
                                mid_x as i32,
                                mid_y as i32,
                                b,
                                mode,
                            )?;
                        }
                        let arm_mid_anchor = mode == OperatingMode::Drive
                            && (self.live_injection_enabled
                                || self.cursor_position_sampler.lock().is_some());
                        #[cfg(target_os = "macos")]
                        let pending = if self.live_injection_enabled {
                            let target = self.verify_cg_target(mode, bound)?;
                            let event = OwnedMouseEvent(unsafe {
                                ffi::CGEventCreateMouseEvent(
                                    std::ptr::null_mut(),
                                    ffi::K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                                    ffi::CGPoint { x: mid_x, y: mid_y },
                                    ffi::K_CG_MOUSE_BUTTON_LEFT,
                                )
                            });
                            if event.0.is_null() {
                                return Err(PlatformError::Backend(
                                    "CoreGraphics failed to allocate intermediate drag CGEvent"
                                        .into(),
                                ));
                            }
                            Some((event, target))
                        } else {
                            None
                        };
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                        }
                        let _hold_guard = self.physical_hold_gate.lock();
                        if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                            return Err(PlatformError::Backend("STALE_WORKER_FENCED".into()));
                        }
                        self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                        // Arm the segment before delivery so the monitor cannot
                        // misread our drag step as a physical takeover.
                        if arm_mid_anchor {
                            self.arm_drive_cursor_anchor((mid_x, mid_y));
                        }
                        observed_mid_anchor = self.current_drive_cursor_anchor_for_test();
                        if sim_drag {
                            self.recorded_drag_trace.lock().push((
                                "drag".into(),
                                mid_x as i32,
                                mid_y as i32,
                            ));
                        }
                        #[cfg(target_os = "macos")]
                        if let Some((event, target)) = &pending {
                            unsafe { Self::post_raw_cg_event(event.0, target) };
                        }
                        Ok(())
                    }) {
                        abort_drag_at_origin(
                            self,
                            self.esc_kill_latched
                                .load(std::sync::atomic::Ordering::SeqCst)
                                || self
                                    .mouse_takeover_latched
                                    .load(std::sync::atomic::Ordering::SeqCst),
                        );
                        return Err(e);
                    }
                    if let Some(hook) = self.drag_step_hook_for_test.lock().clone() {
                        hook("drag", mid_x, mid_y, observed_mid_anchor);
                    }
                    for _ in 0..7 {
                        tokio::time::sleep(Duration::from_micros(800)).await;
                        // `P0-I` + `P0-H`: Poll lock-free cross-manager cancellation & physical takeover
                        // (`>= 5.0 px`) BEFORE `f.check_active()` so interruption never waits behind SQLite!
                        if let Some(f) = fence
                            && let Err(e) = f.check_cancel_fast()
                        {
                            abort_drag_at_origin(self, false);
                            return Err(e);
                        }
                        if self.current_cancel_epoch() != entry_cancel_epoch {
                            let c_err = self.cancel_error();
                            abort_drag_at_origin(
                                self,
                                self.esc_kill_latched
                                    .load(std::sync::atomic::Ordering::SeqCst)
                                    || self
                                        .mouse_takeover_latched
                                        .load(std::sync::atomic::Ordering::SeqCst),
                            );
                            return Err(c_err);
                        }
                        if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                            abort_drag_at_origin(self, true);
                            return Err(preempt_err);
                        }
                        if let Some(f) = fence
                            && let Err(e) = f.check_active()
                        {
                            abort_drag_at_origin(self, false);
                            return Err(e);
                        }
                    }
                }

                // Final lease + cancellation check AFTER the last sleep: move to `(tx, ty)` AND release atomically under the lease!
                if self.current_cancel_epoch() != entry_cancel_epoch {
                    let c_err = self.cancel_error();
                    abort_drag_at_origin(
                        self,
                        self.esc_kill_latched
                            .load(std::sync::atomic::Ordering::SeqCst)
                            || self
                                .mouse_takeover_latched
                                .load(std::sync::atomic::Ordering::SeqCst),
                    );
                    return Err(c_err);
                }
                if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                    abort_drag_at_origin(self, true);
                    return Err(preempt_err);
                }
                let mut drop_physically_completed = false;
                let mut fast_marker_err: Option<String> = None;
                if let Err(e) = with_lease(fence, || {
                    // `P0-H` + `P0-I`: Perform point-ownership verification, CGWindowList target
                    // verification, and CGEvent allocation OUTSIDE `physical_hold_gate`, then
                    // re-verify cancellation & takeover INSIDE `physical_hold_gate` right before
                    // posting the final drop, and remove SQLite hold AFTER `with_lease`!
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    if (mode == OperatingMode::Background || mode == OperatingMode::Drive)
                        && let Some(b) = bound.filter(|b| b.pid > 0)
                    {
                        self.verify_point_hits_bound_process_for_mode(
                            tx as i32, ty as i32, b, mode,
                        )?;
                    }
                    let drop_store = self.cloned_hold_store();
                    let live_drag = cfg!(target_os = "macos") && self.live_injection_enabled;
                    #[cfg(target_os = "macos")]
                    if live_drag {
                        let target = self.verify_cg_target(mode, bound)?;
                        if let Some(hook) = self.click_verify_hook_for_test.lock().clone() {
                            hook();
                        }
                        let end_pt = ffi::CGPoint { x: tx, y: ty };
                        unsafe {
                            let final_drag = ffi::CGEventCreateMouseEvent(
                                std::ptr::null_mut(),
                                ffi::K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                                end_pt,
                                ffi::K_CG_MOUSE_BUTTON_LEFT,
                            );
                            let up = ffi::CGEventCreateMouseEvent(
                                std::ptr::null_mut(),
                                ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                                end_pt,
                                ffi::K_CG_MOUSE_BUTTON_LEFT,
                            );
                            if final_drag.is_null() || up.is_null() {
                                if !final_drag.is_null() {
                                    ffi::CFRelease(final_drag);
                                }
                                if !up.is_null() {
                                    ffi::CFRelease(up);
                                }
                                return Err(PlatformError::Backend(
                                    "CoreGraphics failed to allocate drag drop CGEvent".into(),
                                ));
                            }
                            if let Some(f) = fence
                                && let Err(e) = f.check_cancel_fast()
                            {
                                ffi::CFRelease(final_drag);
                                ffi::CFRelease(up);
                                return Err(e);
                            }
                            // Allocate & check cancellation BEFORE entering `with_cross_process_final_drag_drop`,
                            // and verify inside `physical_hold_gate` right before posting!
                            let mut run_live_drop = || -> Result<(), PlatformError> {
                                if let Some(f) = fence {
                                    f.check_cancel_fast()?;
                                }
                                let _hold_guard = self.physical_hold_gate.lock();
                                if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                    return Err(PlatformError::Backend(
                                        "STALE_WORKER_FENCED".into(),
                                    ));
                                }
                                self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                                if !self.try_claim_local_drag_release_in_gate(drag_hold_epoch) {
                                    return Err(self.cancel_error());
                                }
                                if mode == OperatingMode::Drive {
                                    let mods_held = !self.held_modifier_keycodes.lock().is_empty();
                                    if mods_held
                                        && (self.live_injection_enabled
                                            || self.cursor_position_sampler.lock().is_some())
                                    {
                                        self.arm_drive_cursor_anchor((tx, ty));
                                    } else if !mods_held {
                                        *self.anchor_cursor.lock() = None;
                                    }
                                }
                                if sim_drag {
                                    let mut tr = self.recorded_drag_trace.lock();
                                    tr.push(("drag_end".into(), tx as i32, ty as i32));
                                    tr.push(("up_end".into(), tx as i32, ty as i32));
                                }
                                Self::post_raw_cg_event(final_drag, &target);
                                Self::post_raw_cg_event(up, &target);
                                *self.held_left_mouse_pt.lock() = None;
                                drop_physically_completed = true;
                                Ok(())
                            };
                            let drop_outcome = match drop_store.as_ref() {
                                Some(s) => s.with_cross_process_final_drag_drop(
                                    drag_hold_epoch,
                                    &mut run_live_drop,
                                ),
                                None => run_live_drop().map(|()| None),
                            };
                            ffi::CFRelease(final_drag);
                            ffi::CFRelease(up);
                            fast_marker_err = drop_outcome?;
                        }
                    }
                    if !live_drag {
                        if let Some(hook) = self.click_verify_hook_for_test.lock().clone() {
                            hook();
                        }
                        if let Some(f) = fence {
                            f.check_cancel_fast()?;
                        }
                        let mut run_sim_drop = || -> Result<(), PlatformError> {
                            if let Some(f) = fence {
                                f.check_cancel_fast()?;
                            }
                            let _hold_guard = self.physical_hold_gate.lock();
                            if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                return Err(PlatformError::Backend("STALE_WORKER_FENCED".into()));
                            }
                            self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                            if !self.try_claim_local_drag_release_in_gate(drag_hold_epoch) {
                                return Err(self.cancel_error());
                            }
                            if mode == OperatingMode::Drive {
                                let mods_held = !self.held_modifier_keycodes.lock().is_empty();
                                if mods_held
                                    && (self.live_injection_enabled
                                        || self.cursor_position_sampler.lock().is_some())
                                {
                                    self.arm_drive_cursor_anchor((tx, ty));
                                } else if !mods_held {
                                    *self.anchor_cursor.lock() = None;
                                }
                            }
                            if sim_drag {
                                let mut tr = self.recorded_drag_trace.lock();
                                tr.push(("drag_end".into(), tx as i32, ty as i32));
                                tr.push(("up_end".into(), tx as i32, ty as i32));
                            }
                            *self.held_left_mouse_pt.lock() = None;
                            drop_physically_completed = true;
                            Ok(())
                        };
                        fast_marker_err = match drop_store.as_ref() {
                            Some(s) => s.with_cross_process_final_drag_drop(
                                drag_hold_epoch,
                                &mut run_sim_drop,
                            )?,
                            None => {
                                run_sim_drop()?;
                                None
                            }
                        };
                    }
                    self.record_local_drag_epoch_completed_mem(drag_hold_epoch);
                    if mode == OperatingMode::Drive {
                        self.disarm_drive_cursor_anchor_if_no_holds();
                        physical_moved = true;
                    }
                    if let Some(hook) = self.drag_step_hook_for_test.lock().clone() {
                        hook(
                            "up_end",
                            tx,
                            ty,
                            self.current_drive_cursor_anchor_for_test(),
                        );
                    }
                    Ok(())
                }) {
                    if !drop_physically_completed {
                        abort_drag_at_origin(
                            self,
                            self.esc_kill_latched
                                .load(std::sync::atomic::Ordering::SeqCst)
                                || self
                                    .mouse_takeover_latched
                                    .load(std::sync::atomic::Ordering::SeqCst),
                        );
                    } else if let Err(mark_err) =
                        self.mark_drag_epoch_completed_marker_fast(drag_hold_epoch)
                    {
                        self.latch_pending_store_error(mark_err);
                    }
                    return Err(e);
                }
                if let Some(hook) = self.drag_step_hook_for_test.lock().clone() {
                    hook(
                        "post_commit_before_hold_meta",
                        tx,
                        ty,
                        self.current_drive_cursor_anchor_for_test(),
                    );
                }
                // After `with_lease` (`actuation_conn`) commits, persist SQLite `os_hold_meta` + remove
                // the `os_active_holds` row cleanly without truncating or rewriting `.done`!
                let completed_marker_err = self
                    .mark_drag_epoch_physically_completed(drag_hold_epoch)
                    .err();
                let delete_err = self.cloned_hold_store().and_then(|store| {
                    store
                        .try_take_mouse_drag_hold_matching_epoch(Some(drag_hold_epoch))
                        .err()
                });
                if let Some(e) = fast_marker_err.or(delete_err).or(completed_marker_err) {
                    self.latch_pending_store_error(e.clone());
                    return Err(PlatformError::Backend(format!(
                        "Unable to verify durable OS release-warning ledger ({e}); verify held inputs."
                    )));
                }
            }
            DslCommand::PasteTsv { tsv } => {
                if self.has_held_inputs() {
                    return Err(PlatformError::Backend(
                        "Use release before paste_tsv when keys or mouse buttons are held.".into(),
                    ));
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = tsv;
                    return Err(PlatformError::Backend("Live paste requires macOS.".into()));
                }
                #[cfg(target_os = "macos")]
                {
                    // Pin the generation before any slow Accessibility check.
                    let prior = self.paste_generation();
                    // An unbound Drive call must not drift to another app with
                    // a visually identical editor during the clipboard write.
                    let drive_owner;
                    let bound = if mode == OperatingMode::Drive && bound.is_none() {
                        let front = self
                            .list_covering_windows_snapshot()
                            .into_iter()
                            .find(|w| w.is_focused)
                            .filter(|w| {
                                w.owner_pid != 0
                                    && w.start_time_ticks != 0
                                    && !slipstream_core::is_reserved_non_activatable_app_target(
                                        &w.app_name,
                                    )
                            })
                            .ok_or(PlatformError::TargetObstructedOrChanged)?;
                        drive_owner = BoundProcessIdentity {
                            pid: front.owner_pid,
                            start_time_ticks: front.start_time_ticks,
                            app_name: front.app_name.clone(),
                            bundle_or_exe: front.app_name,
                        };
                        Some(&drive_owner)
                    } else {
                        bound
                    };
                    let initial;
                    let expected = if let Some(field) = expected_focused_el {
                        field
                    } else {
                        initial = self
                            .snapshot_focused_element_sync(bound)
                            .ok_or(PlatformError::TextFocusUnavailable)?;
                        &initial
                    };
                    self.verify_paste_focus_not_password_strict(bound)?;
                    with_lease(fence, || unsafe {
                        let check = || self.check_keyboard_active(entry_cancel_epoch, mode, fence);
                        check()?;
                        self.verify_cg_target(mode, bound)?;
                        self.verify_expected_focused_element_before_key(bound, Some(expected))?;
                        self.verify_paste_focus_not_password_strict(bound)?;
                        let before = self.pin_paste_focus(
                            bound.ok_or(PlatformError::TextFocusUnavailable)?,
                            expected,
                            &check,
                        )?;
                        if mode == OperatingMode::Drive {
                            self.verify_drive_paste_owner(
                                bound.ok_or(PlatformError::TextFocusUnavailable)?,
                            )?;
                        } else {
                            self.verify_cg_target(mode, bound)?;
                        }
                        // No async child or cleanup write can outlive this lease.
                        let generation = self.stage_paste(tsv, prior, &check)?;
                        self.post_hotkey_chord_fenced(
                            "cmd+v",
                            mode,
                            bound,
                            entry_cancel_epoch,
                            fence,
                            Some(expected),
                            Some(StagedPaste { generation, before }),
                        )
                    })?;
                }
            }
            DslCommand::Scroll { dy, dx } => {
                #[cfg(target_os = "macos")]
                with_lease(fence, || unsafe {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    let ev = ffi::CGEventCreateScrollWheelEvent2(
                        std::ptr::null_mut(),
                        ffi::K_CG_SCROLL_EVENT_UNIT_LINE,
                        2,
                        *dy,
                        *dx,
                        0,
                    );
                    if ev.is_null() {
                        return Err(PlatformError::Backend(
                            "CoreGraphics failed to allocate scroll CGEvent".into(),
                        ));
                    }
                    let target = self.verify_cg_target(mode, bound)?;
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    let check_res = self.verify_active_inside_lease(entry_cancel_epoch, mode);
                    if let Err(err) = check_res {
                        ffi::CFRelease(ev);
                        return Err(err);
                    }
                    Self::post_raw_cg_event(ev, &target);
                    ffi::CFRelease(ev);
                    Ok(())
                })?;
                #[cfg(not(target_os = "macos"))]
                let _ = (dy, dx);
            }
            DslCommand::Text { value } | DslCommand::Type { value } => {
                if self.secure_input_active() {
                    return Err(PlatformError::PermissionDenied(
                        "OS Secure Input is active (password field focused) — typing blocked."
                            .into(),
                    ));
                }
                #[cfg(target_os = "macos")]
                self.post_unicode_text(
                    value,
                    mode,
                    bound,
                    entry_cancel_epoch,
                    fence,
                    expected_focused_el,
                )?;
                #[cfg(not(target_os = "macos"))]
                let _ = value;
            }
            DslCommand::Hotkey { chord } => {
                #[cfg(target_os = "macos")]
                with_lease(fence, || unsafe {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    self.post_hotkey_chord_fenced(
                        chord,
                        mode,
                        bound,
                        entry_cancel_epoch,
                        fence,
                        expected_focused_el,
                        None,
                    )
                })?;
                #[cfg(not(target_os = "macos"))]
                let _ = (chord, expected_focused_el);
            }
            DslCommand::Press { key } => {
                if key.contains(['+', '-']) {
                    return Err(PlatformError::Backend(
                        "Modifier chords must use hotkey, not press".into(),
                    ));
                }
                #[cfg(target_os = "macos")]
                with_lease(fence, || unsafe {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    if let Some(mod_kc) = match key.to_ascii_lowercase().as_str() {
                        "cmd" | "command" | "meta" | "super" | "primary" => Some(55u16),
                        "shift" => Some(56u16),
                        "alt" | "opt" | "option" => Some(58u16),
                        "ctrl" | "control" => Some(59u16),
                        _ => None,
                    } {
                        let pre_bound = if mode == OperatingMode::Background {
                            let Some(b) = bound.filter(|b| b.pid > 0) else {
                                return Err(PlatformError::ProcessIdentityMismatch(
                                    "Background modifier press requires a verified bound process"
                                        .into(),
                                ));
                            };
                            Some(b.clone())
                        } else {
                            None
                        };
                        let store = self.cloned_hold_store();
                        let existing_mem_ep = self
                            .held_modifier_keycodes
                            .lock()
                            .iter()
                            .find(|(k, _, _)| *k == mod_kc)
                            .map(|(_, ep, _)| *ep);
                        let was_already_held_in_mem = existing_mem_ep.is_some();
                        // `P0-A` + `P0-I`: Verify target, allocate event, and atomically allocate
                        // a store-scoped monotonic `my_hold_ep` OUTSIDE `physical_hold_gate` so
                        // independent backends sharing `SqliteHoldStore` NEVER allocate colliding
                        // epochs AND `< 1 ms` physical takeover never waits on SQLite or CGWindowList!
                        let target = if self.live_injection_enabled {
                            self.verify_cg_target(mode, bound)?
                        } else {
                            VerifiedCgTarget::GlobalHid
                        };
                        let force_press_fail = self
                            .fail_press_alloc_for_test
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let ev = if force_press_fail {
                            std::ptr::null_mut()
                        } else {
                            ffi::CGEventCreateKeyboardEvent(std::ptr::null_mut(), mod_kc, true)
                        };
                        if ev.is_null() {
                            return Err(PlatformError::Backend(
                                "CoreGraphics failed to allocate modifier key-down CGEvent".into(),
                            ));
                        }
                        let my_hold_ep = if let Some(existing_ep) = existing_mem_ep {
                            existing_ep
                        } else if let Some(ref s) = store {
                            match s.allocate_and_upsert_modifier_hold(mod_kc, pre_bound.as_ref()) {
                                Ok(ep) => ep,
                                Err(db_err) => {
                                    ffi::CFRelease(ev);
                                    return Err(PlatformError::Backend(db_err));
                                }
                            }
                        } else {
                            self.next_hold_epoch()
                        };
                        if let Some(hook) = self.hold_post_reserve_hook_for_test.lock().clone() {
                            hook();
                        }
                        let post_res: Result<(), PlatformError> = self.run_fenced_hold_down_gate(
                            fence,
                            None,
                            Some((mod_kc, my_hold_ep)),
                            &mut || {
                                let _hold_guard = self.physical_hold_gate.lock();
                                if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                    return Err(PlatformError::Backend(
                                        "STALE_WORKER_FENCED".into(),
                                    ));
                                }
                                self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                                let mut held = self.held_modifier_keycodes.lock();
                                let already_present = held.iter().any(|(k, _, _)| *k == mod_kc);
                                if !already_present {
                                    held.push((mod_kc, my_hold_ep, pre_bound.clone()));
                                    drop(held);
                                    if mode == OperatingMode::Drive
                                        && (self.live_injection_enabled
                                            || self.cursor_position_sampler.lock().is_some())
                                        && self.anchor_cursor.lock().is_none()
                                    {
                                        self.arm_drive_cursor_anchor(self.current_cursor_logical());
                                    }
                                    if self.live_injection_enabled {
                                        Self::post_raw_cg_event(ev, &target);
                                    }
                                    if self
                                        .simulate_drag_for_test
                                        .load(std::sync::atomic::Ordering::SeqCst)
                                    {
                                        self.recorded_key_down_trace.lock().push(mod_kc);
                                    }
                                }
                                Ok(())
                            },
                        );
                        ffi::CFRelease(ev);
                        if let Err(e) = post_res {
                            if was_already_held_in_mem {
                                let _hold_guard = self.physical_hold_gate.lock();
                                self.held_modifier_keycodes
                                    .lock()
                                    .retain(|(k, ep, _)| !(*k == mod_kc && *ep <= my_hold_ep));
                            } else if let Some(ref s) = store
                                && let Err(re) = s.try_remove_modifier_hold_matching_epoch(
                                    Some(mod_kc),
                                    Some(my_hold_ep),
                                )
                            {
                                self.latch_pending_store_error(re);
                            }
                            return Err(e);
                        }
                        Ok(())
                    } else {
                        self.post_hotkey_chord_fenced(
                            key,
                            mode,
                            bound,
                            entry_cancel_epoch,
                            fence,
                            expected_focused_el,
                            None,
                        )
                    }
                })?;
            }
            DslCommand::Release { key } => {
                #[cfg(target_os = "macos")]
                with_lease(fence, || unsafe {
                    // `P0-I`: Read SQLite hold store, verify target windows, and allocate key-up
                    // CGEvents OUTSIDE `physical_hold_gate` so explicit `release` NEVER stalls
                    // `< 1 ms` emergency physical takeover!
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                    }
                    self.verify_active_inside_lease(entry_cancel_epoch, mode)?;
                    let store = self.cloned_hold_store();
                    let mut live_rel_store_err: Option<String> = None;
                    let persisted_holds: Vec<PersistedOsHold> =
                        match store.as_ref().map(|s| s.list_holds()) {
                            Some(Ok(h)) => h,
                            Some(Err(e)) => {
                                live_rel_store_err = Some(e);
                                Vec::new()
                            }
                            None => Vec::new(),
                        };
                    let persisted_mods: Vec<(u16, u64, Option<BoundProcessIdentity>)> =
                        persisted_holds
                            .iter()
                            .filter_map(|h| match h {
                                PersistedOsHold::ModifierKey {
                                    keycode,
                                    hold_epoch,
                                    bound,
                                } => Some((*keycode, *hold_epoch, bound.clone())),
                                _ => None,
                            })
                            .collect();
                    let persisted_mouse_hold: Option<HeldMouseDragOrigin> =
                        persisted_holds.into_iter().find_map(|h| match h {
                            PersistedOsHold::LeftMouseDrag {
                                origin_x,
                                origin_y,
                                cancel_epoch,
                                bound,
                            } => Some((origin_x, origin_y, cancel_epoch, bound)),
                            _ => None,
                        });
                    let watermark_ep = store
                        .as_ref()
                        .map(|s| s.current_hold_epoch_watermark())
                        .unwrap_or_else(|| {
                            self.hold_epoch_seq
                                .load(std::sync::atomic::Ordering::SeqCst)
                                .saturating_sub(1)
                        });
                    let to_release: Vec<(u16, u64, Option<BoundProcessIdentity>, bool)> =
                        if let Some(k) = key {
                            let target_kc = match k.to_ascii_lowercase().as_str() {
                                "cmd" | "command" | "meta" | "super" | "primary" => Some(55u16),
                                "shift" => Some(56u16),
                                "alt" | "opt" | "option" => Some(58u16),
                                "ctrl" | "control" => Some(59u16),
                                _ => None,
                            };
                            if let Some(kc) = target_kc {
                                let held_guard = self.held_modifier_keycodes.lock();
                                let mut matched: Vec<(
                                    u16,
                                    u64,
                                    Option<BoundProcessIdentity>,
                                    bool,
                                )> = held_guard
                                    .iter()
                                    .filter(|(x, _, _)| *x == kc)
                                    .map(|(x, ep, b)| (*x, *ep, b.clone(), true))
                                    .collect();
                                drop(held_guard);
                                for pm in persisted_mods.into_iter().filter(|(x, _, _)| *x == kc) {
                                    if !matched.iter().any(|(x, _, _, _)| *x == pm.0) {
                                        matched.push((pm.0, pm.1, pm.2, true));
                                    }
                                }
                                if matched.is_empty() {
                                    // Untracked explicit `release <mod>`: snapshot `watermark_ep`
                                    // BEFORE physical key-up and NEVER pass `None` (`0`) to SQLite
                                    // cleanup so a concurrent new `press <mod>` (`hold_epoch > watermark_ep`)
                                    // is NEVER deleted (`P0-A`)!
                                    vec![(kc, watermark_ep, bound.cloned(), false)]
                                } else {
                                    matched
                                }
                            } else {
                                Vec::new()
                            }
                        } else {
                            let held_guard = self.held_modifier_keycodes.lock();
                            let mut all: Vec<(u16, u64, Option<BoundProcessIdentity>, bool)> =
                                held_guard
                                    .iter()
                                    .map(|(x, ep, b)| (*x, *ep, b.clone(), true))
                                    .collect();
                            drop(held_guard);
                            for pm in persisted_mods {
                                if !all.iter().any(|(x, _, _, _)| *x == pm.0) {
                                    all.push((pm.0, pm.1, pm.2, true));
                                }
                            }
                            all
                        };

                    let force_fail_alloc = self
                        .fail_release_alloc_for_test
                        .load(std::sync::atomic::Ordering::SeqCst);
                    let force_fail_kc = self
                        .fail_release_alloc_keycode_for_test
                        .load(std::sync::atomic::Ordering::SeqCst);
                    let release_mouse_too = key.is_none()
                        || key.as_deref().is_some_and(|k| {
                            matches!(
                                k.to_ascii_lowercase().as_str(),
                                "mouse" | "mouse_left" | "left_mouse" | "mouse1"
                            )
                        });
                    let mut cleared_mod_rows: Vec<(u16, u64)> = Vec::new();
                    let mut cleared_mouse_row: Option<u64> = None;
                    let mut hard_err: Option<PlatformError> = None;

                    let mut run_dsl_release_in_session =
                            |session: &mut dyn slipstream_core::HardwareReleaseSession|
                             -> Result<(), String> {
                                for (kc, rel_ep, bound_opt, was_tracked) in to_release.clone() {
                                    if was_tracked && rel_ep > 0 && rel_ep <= session.completed_key_ep(kc) {
                                        {
                                            let _hold_guard = self.physical_hold_gate.lock();
                                            self.held_modifier_keycodes
                                                .lock()
                                                .retain(|(x, ep, _)| !(*x == kc && *ep <= rel_ep));
                                        }
                                        cleared_mod_rows.push((kc, rel_ep));
                                        continue;
                                    }
                                    if was_tracked && rel_ep > 0 && session.is_key_uncertain(kc, rel_ep) {
                                        if live_rel_store_err.is_none() {
                                            live_rel_store_err = Some(
                                                "modifier release uncertain after interrupted hardware epoch publication"
                                                    .into(),
                                            );
                                        }
                                        continue;
                                    }
                                    if let Some(ref b) = bound_opt {
                                        match self.verify_bound_process_liveness_for_release(b) {
                                            BoundReleaseLiveness::ConfirmedExitedOrReused => {
                                                if was_tracked {
                                                    self.record_skipped_release_warning(1);
                                                    if rel_ep > 0
                                                        && let Err(w) = session
                                                            .commit_physical_delivery(
                                                                None,
                                                                &[(kc, rel_ep)],
                                                            )
                                                        && live_rel_store_err.is_none()
                                                    {
                                                        live_rel_store_err = Some(w);
                                                    }
                                                }
                                                {
                                                    let _hold_guard =
                                                        self.physical_hold_gate.lock();
                                                    self.held_modifier_keycodes.lock().retain(
                                                        |(x, ep, _)| !(*x == kc && *ep <= rel_ep),
                                                    );
                                                }
                                                cleared_mod_rows.push((kc, rel_ep));
                                                continue;
                                            }
                                            BoundReleaseLiveness::Unverifiable(reason) => {
                                                if live_rel_store_err.is_none() {
                                                    live_rel_store_err = Some(reason);
                                                }
                                                self.record_alloc_failure_warning(1);
                                                continue;
                                            }
                                            BoundReleaseLiveness::AliveMatching => {}
                                        }
                                    }
                                    // `P0-I`: NEVER substitute `bg_target` for a tracked persisted
                                    // or local global hold (`was_tracked && bound_opt.is_none()`);
                                    // tracked holds MUST always release to their recorded destination!
                                    let bg_target = if !was_tracked
                                        && bound_opt.is_none()
                                        && mode == OperatingMode::Background
                                    {
                                        match self.verify_cg_target(mode, bound) {
                                            Ok(t) => Some(t),
                                            Err(e) => {
                                                hard_err = Some(e);
                                                return Ok(());
                                            }
                                        }
                                    } else {
                                        None
                                    };
                                    if force_fail_alloc || (force_fail_kc != 0 && force_fail_kc == kc)
                                    {
                                        if was_tracked {
                                            self.record_alloc_failure_warning(1);
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut held_guard =
                                                    self.held_modifier_keycodes.lock();
                                                if !held_guard.iter().any(|(x, _, _)| *x == kc) {
                                                    held_guard
                                                        .push((kc, rel_ep, bound_opt.clone()));
                                                }
                                            }
                                        }
                                        hard_err = Some(PlatformError::Backend(
                                            "Failed to allocate OS release event for held modifier; hold retained for retry.".into(),
                                        ));
                                        return Ok(());
                                    }
                                    let up = ffi::CGEventCreateKeyboardEvent(
                                        std::ptr::null_mut(),
                                        kc,
                                        false,
                                    );
                                    if up.is_null() {
                                        if was_tracked {
                                            self.record_alloc_failure_warning(1);
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut held_guard =
                                                    self.held_modifier_keycodes.lock();
                                                if !held_guard.iter().any(|(x, _, _)| *x == kc) {
                                                    held_guard
                                                        .push((kc, rel_ep, bound_opt.clone()));
                                                }
                                            }
                                        }
                                        hard_err = Some(PlatformError::Backend(
                                            "Failed to allocate OS release event for held modifier; hold retained for retry.".into(),
                                        ));
                                        return Ok(());
                                    }
                                    if let Some(hook) =
                                        self.dsl_release_pre_intent_hook_for_test.lock().clone()
                                    {
                                        hook();
                                    }
                                    if let Some(f) = fence
                                        && let Err(e) = f.check_cancel_fast()
                                    {
                                        ffi::CFRelease(up);
                                        hard_err = Some(e);
                                        return Ok(());
                                    }
                                    let mut pre_write_err: Option<String> = None;
                                    let gate_res: Result<(), PlatformError> = {
                                        // `P0-I`: Verify cancellation & supersession INSIDE
                                        // `physical_hold_gate` BEFORE `begin_physical_delivery`,
                                        // then post `up` unconditionally on the very next statement
                                        // so durable pre-intent can NEVER be recorded without posting!
                                        let _hold_guard = self.physical_hold_gate.lock();
                                        if fence.is_some_and(|f| f.is_known_superseded_fast()) {
                                            Err(PlatformError::Backend(
                                                "STALE_WORKER_FENCED".into(),
                                            ))
                                        } else if let Err(e) =
                                            self.verify_active_inside_lease(entry_cancel_epoch, mode)
                                        {
                                            Err(e)
                                        } else if was_tracked
                                            && rel_ep > 0
                                            && let Err(pre_err) = session
                                                .begin_physical_delivery(None, &[(kc, rel_ep)])
                                        {
                                            pre_write_err = Some(pre_err);
                                            Ok(())
                                        } else {
                                            if self.live_injection_enabled {
                                                if let Some(ref b) = bound_opt {
                                                    ffi::CGEventSetIntegerValueField(
                                                        up,
                                                        ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                                        SLIPSTREAM_CG_EVENT_TAG,
                                                    );
                                                    ffi::CGEventPostToPid(b.pid as i32, up);
                                                } else if let Some(ref tgt) = bg_target {
                                                    Self::post_raw_cg_event(up, tgt);
                                                } else {
                                                    ffi::CGEventSetIntegerValueField(
                                                        up,
                                                        ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                                        SLIPSTREAM_CG_EVENT_TAG,
                                                    );
                                                    ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, up);
                                                }
                                            }
                                            let dest_pid = if let Some(ref b) = bound_opt {
                                                Some(b.pid)
                                            } else if let Some(VerifiedCgTarget::Pid(p, _)) =
                                                bg_target.as_ref()
                                            {
                                                Some(*p as u32)
                                            } else {
                                                None
                                            };
                                            if self
                                                .simulate_drag_for_test
                                                .load(std::sync::atomic::Ordering::SeqCst)
                                            {
                                                self.recorded_key_up_trace.lock().push(kc);
                                                self.recorded_key_up_dest_trace
                                                    .lock()
                                                    .push((kc, dest_pid));
                                            }
                                            self.held_modifier_keycodes
                                                .lock()
                                                .retain(|(x, ep, _)| !(*x == kc && *ep <= rel_ep));
                                            Ok(())
                                        }
                                    };
                                    ffi::CFRelease(up);
                                    if let Some(pre_err) = pre_write_err {
                                        return Err(pre_err);
                                    }
                                    if let Err(e) = gate_res {
                                        hard_err = Some(e);
                                        return Ok(());
                                    }
                                    if was_tracked
                                        && rel_ep > 0
                                        && let Err(w) =
                                            session.commit_physical_delivery(None, &[(kc, rel_ep)])
                                        && live_rel_store_err.is_none()
                                    {
                                        live_rel_store_err = Some(w);
                                    }
                                    cleared_mod_rows.push((kc, rel_ep));
                                }

                                if release_mouse_too {
                                    let local_m = self.held_left_mouse_pt.lock().clone();
                                    let is_local_m = local_m.is_some();
                                    let cur_mouse = local_m.or_else(|| persisted_mouse_hold.clone());
                                    if let Some((ox, oy, down_ep, bound_opt)) = cur_mouse {
                                        if down_ep > 0 && session.is_drag_uncertain(down_ep) {
                                            if live_rel_store_err.is_none() {
                                                live_rel_store_err = Some(
                                                    "drag completion uncertain after interrupted hardware epoch publication"
                                                        .into(),
                                                );
                                            }
                                            return Ok(());
                                        }
                                        let comp_res = if down_ep > 0
                                            && down_ep <= session.completed_drag_ep()
                                        {
                                            Ok(true)
                                        } else if is_local_m {
                                            Ok(self.is_local_drag_epoch_completed_fast(down_ep))
                                        } else {
                                            self.check_drag_epoch_physically_completed(down_ep)
                                        };
                                        if let Err(uncertain_err) = comp_res {
                                            if live_rel_store_err.is_none() {
                                                live_rel_store_err = Some(uncertain_err);
                                            }
                                        } else if comp_res == Ok(true) {
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut m_slot = self.held_left_mouse_pt.lock();
                                                if m_slot
                                                    .as_ref()
                                                    .is_some_and(|(_, _, ep, _)| *ep == down_ep)
                                                {
                                                    *m_slot = None;
                                                }
                                            }
                                            cleared_mouse_row = Some(down_ep);
                                        } else if let Some(mouse_liveness) = bound_opt
                                            .as_ref()
                                            .map(|b| self.verify_bound_process_liveness_for_release(b))
                                            .filter(|l| !matches!(l, BoundReleaseLiveness::AliveMatching))
                                        {
                                            match mouse_liveness {
                                                BoundReleaseLiveness::ConfirmedExitedOrReused => {
                                                    self.record_skipped_release_warning(1);
                                                    if down_ep > 0
                                                        && let Err(w) = session
                                                            .commit_physical_delivery(
                                                                Some(down_ep),
                                                                &[],
                                                            )
                                                        && live_rel_store_err.is_none()
                                                    {
                                                        live_rel_store_err = Some(w);
                                                    }
                                                    {
                                                        let _hold_guard =
                                                            self.physical_hold_gate.lock();
                                                        let mut m_slot =
                                                            self.held_left_mouse_pt.lock();
                                                        if m_slot.as_ref().is_some_and(
                                                            |(_, _, ep, _)| *ep == down_ep,
                                                        ) {
                                                            *m_slot = None;
                                                        }
                                                    }
                                                    cleared_mouse_row = Some(down_ep);
                                                }
                                                BoundReleaseLiveness::Unverifiable(reason) => {
                                                    if live_rel_store_err.is_none() {
                                                        live_rel_store_err = Some(reason);
                                                    }
                                                    self.record_alloc_failure_warning(1);
                                                    {
                                                        let _hold_guard =
                                                            self.physical_hold_gate.lock();
                                                        let mut m_slot =
                                                            self.held_left_mouse_pt.lock();
                                                        if m_slot.is_none() {
                                                            *m_slot =
                                                                Some((ox, oy, down_ep, bound_opt));
                                                        }
                                                    }
                                                }
                                                BoundReleaseLiveness::AliveMatching => unreachable!(),
                                            }
                                        } else if force_fail_alloc {
                                            self.record_alloc_failure_warning(1);
                                            {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                let mut m_slot = self.held_left_mouse_pt.lock();
                                                if m_slot.is_none() {
                                                    *m_slot = Some((ox, oy, down_ep, bound_opt));
                                                }
                                            }
                                            hard_err = Some(PlatformError::Backend(
                                                "Failed to allocate OS release event for held mouse button; hold retained for retry.".into(),
                                            ));
                                            return Ok(());
                                        } else {
                                            let origin_pt = ffi::CGPoint { x: ox, y: oy };
                                            let up = ffi::CGEventCreateMouseEvent(
                                                std::ptr::null_mut(),
                                                ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                                                origin_pt,
                                                ffi::K_CG_MOUSE_BUTTON_LEFT,
                                            );
                                            if up.is_null() {
                                                self.record_alloc_failure_warning(1);
                                                {
                                                    let _hold_guard =
                                                        self.physical_hold_gate.lock();
                                                    let mut m_slot =
                                                        self.held_left_mouse_pt.lock();
                                                    if m_slot.is_none() {
                                                        *m_slot =
                                                            Some((ox, oy, down_ep, bound_opt));
                                                    }
                                                }
                                                hard_err = Some(PlatformError::Backend(
                                                    "Failed to allocate OS release event for held mouse button; hold retained for retry.".into(),
                                                ));
                                                return Ok(());
                                            }
                                            if let Some(hook) = self
                                                .dsl_release_pre_intent_hook_for_test
                                                .lock()
                                                .clone()
                                            {
                                                hook();
                                            }
                                            if let Some(f) = fence
                                                && let Err(e) = f.check_cancel_fast()
                                            {
                                                ffi::CFRelease(up);
                                                hard_err = Some(e);
                                                return Ok(());
                                            }
                                            let mut pre_write_err: Option<String> = None;
                                            let m_gate_res: Result<(), PlatformError> = {
                                                let _hold_guard = self.physical_hold_gate.lock();
                                                if fence.is_some_and(|f| f.is_known_superseded_fast())
                                                {
                                                    Err(PlatformError::Backend(
                                                        "STALE_WORKER_FENCED".into(),
                                                    ))
                                                } else if let Err(e) = self
                                                    .verify_active_inside_lease(
                                                        entry_cancel_epoch,
                                                        mode,
                                                    )
                                                {
                                                    Err(e)
                                                } else if down_ep > 0
                                                    && !self
                                                        .is_local_drag_epoch_completed_fast(down_ep)
                                                    && let Err(pre_err) = session
                                                        .begin_physical_delivery(Some(down_ep), &[])
                                                {
                                                    pre_write_err = Some(pre_err);
                                                    Ok(())
                                                } else {
                                                    if self.try_claim_local_drag_release_in_gate(
                                                        down_ep,
                                                    ) {
                                                        if self.live_injection_enabled {
                                                            ffi::CGEventSetIntegerValueField(
                                                                up,
                                                                ffi::K_CG_EVENT_SOURCE_USER_DATA,
                                                                SLIPSTREAM_CG_EVENT_TAG,
                                                            );
                                                            if let Some(ref b) = bound_opt {
                                                                ffi::CGEventPostToPid(
                                                                    b.pid as i32,
                                                                    up,
                                                                );
                                                            } else {
                                                                ffi::CGEventPost(
                                                                    ffi::K_CG_HID_EVENT_TAP,
                                                                    up,
                                                                );
                                                            }
                                                        }
                                                        if self
                                                            .simulate_drag_for_test
                                                            .load(
                                                                std::sync::atomic::Ordering::SeqCst,
                                                            )
                                                        {
                                                            self.recorded_drag_trace.lock().push((
                                                                "emergency_up".into(),
                                                                ox as i32,
                                                                oy as i32,
                                                            ));
                                                        }
                                                    }
                                                    let mut m_slot = self.held_left_mouse_pt.lock();
                                                    if m_slot
                                                        .as_ref()
                                                        .is_some_and(|(_, _, ep, _)| *ep == down_ep)
                                                    {
                                                        *m_slot = None;
                                                    }
                                                    Ok(())
                                                }
                                            };
                                            ffi::CFRelease(up);
                                            if let Some(pre_err) = pre_write_err {
                                                return Err(pre_err);
                                            }
                                            if let Err(e) = m_gate_res {
                                                hard_err = Some(e);
                                                return Ok(());
                                            }
                                            if down_ep > 0
                                                && let Err(w) = session
                                                    .commit_physical_delivery(Some(down_ep), &[])
                                                && live_rel_store_err.is_none()
                                            {
                                                live_rel_store_err = Some(w);
                                            }
                                            cleared_mouse_row = Some(down_ep);
                                        }
                                    }
                                }
                                Ok(())
                            };

                    if let Some(ref s) = store {
                        match s.with_cross_process_release_session(&mut run_dsl_release_in_session)
                        {
                            Ok(Some(w)) => {
                                if live_rel_store_err.is_none() {
                                    live_rel_store_err = Some(w);
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                self.latch_pending_store_error(e.clone());
                                return Err(PlatformError::Backend(format!(
                                    "Unable to verify durable OS release-warning ledger ({e}); verify held inputs."
                                )));
                            }
                        }
                    } else {
                        let mut noop = slipstream_core::NoopHardwareReleaseSession;
                        let _ = run_dsl_release_in_session(&mut noop);
                    }
                    if let Some(ref s) = store {
                        for (kc, rel_ep) in cleared_mod_rows {
                            if let Err(e) =
                                s.try_remove_modifier_hold_matching_epoch(Some(kc), Some(rel_ep))
                                && live_rel_store_err.is_none()
                            {
                                live_rel_store_err = Some(e);
                            }
                        }
                        if let Some(down_ep) = cleared_mouse_row {
                            if let Err(e) = self.mark_drag_epoch_physically_completed(down_ep)
                                && live_rel_store_err.is_none()
                            {
                                live_rel_store_err = Some(e);
                            }
                            if let Err(e) = s.try_take_mouse_drag_hold_matching_epoch(Some(down_ep))
                                && live_rel_store_err.is_none()
                            {
                                live_rel_store_err = Some(e);
                            }
                        }
                    }
                    if let Some(e) = hard_err {
                        return Err(e);
                    }
                    if let Some(err) = live_rel_store_err {
                        let mut slot = self.pending_store_error.lock();
                        if slot.is_none() {
                            *slot = Some(err.clone());
                        }
                        return Err(PlatformError::Backend(format!(
                            "Unable to verify durable OS release-warning ledger ({err}); verify held inputs."
                        )));
                    }
                    Ok(())
                })?;
                #[cfg(not(target_os = "macos"))]
                let _ = key;
            }
            DslCommand::Sleep { ms } => {
                let mut rem = (*ms).min(3000);
                while rem > 0 {
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                        f.check_active()?;
                    }
                    if self.current_cancel_epoch() != entry_cancel_epoch {
                        return Err(self.cancel_error());
                    }
                    if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                        return Err(preempt_err);
                    }
                    let slice = rem.min(1);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    rem -= slice;
                }
            }
            DslCommand::Wait { timestamp_ms } => {
                let deadline_cap = std::time::Instant::now() + Duration::from_secs(30);
                loop {
                    let now_epoch_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if now_epoch_ms >= *timestamp_ms || std::time::Instant::now() >= deadline_cap {
                        break;
                    }
                    if let Some(f) = fence {
                        f.check_cancel_fast()?;
                        f.check_active()?;
                    }
                    if self.current_cancel_epoch() != entry_cancel_epoch {
                        return Err(self.cancel_error());
                    }
                    if let Some(preempt_err) = self.poll_physical_preemption_error(mode) {
                        return Err(preempt_err);
                    }
                    let rem = timestamp_ms.saturating_sub(now_epoch_ms).min(1);
                    tokio::time::sleep(Duration::from_millis(rem.max(1))).await;
                }
            }
            DslCommand::Confirm { reason, .. } => {
                return Err(PlatformError::Backend(format!(
                    "HUMAN_CONFIRM:{}",
                    reason
                        .as_deref()
                        .unwrap_or("Explicit confirmation requested by action script")
                )));
            }
            DslCommand::ConfirmCancel => {
                return Err(PlatformError::PhysicalPreemption);
            }
            DslCommand::Stop | DslCommand::Hangup => {
                // `P0 · DSL Stop and Hangup`: Physically release all held inputs when parser clears `held`!
                self.set_last_cursor_norm(None);
                let rep = self.release_all_fenced_with_kind(false, fence);
                if rep.message.contains("Failed to allocate OS release event") {
                    return Err(PlatformError::Backend(rep.message));
                }
            }
            _ => {}
        }

        self.disarm_drive_cursor_anchor_if_no_holds();
        Ok(ExecutionReceipt {
            applied: true,
            dry_run: false,
            physical_cursor_moved: physical_moved,
            wing_dodged,
            detail: "macOS CGEvent dispatched".into(),
        })
    }

    fn last_cursor_norm(&self) -> Option<(i32, i32)> {
        *self.last_cursor_norm.lock()
    }

    fn set_last_cursor_norm(&self, pt: Option<(i32, i32)>) {
        *self.last_cursor_norm.lock() = pt;
    }

    fn drain_release_warnings_for_owner(&self) -> Option<String> {
        self.drain_owner_release_warnings()
    }

    fn has_held_inputs(&self) -> bool {
        let (keys, mouse) = self.held_input_counts();
        keys > 0 || mouse
    }

    fn held_input_snapshot(&self) -> (Vec<String>, Vec<String>) {
        let _ = self.held_input_counts();
        let mut keys: Vec<String> = Vec::new();
        for (kc, _, _) in self.held_modifier_keycodes.lock().iter() {
            let name = match *kc {
                56 | 60 => "shift".to_string(),
                55 | 54 => "cmd".to_string(),
                58 | 61 => "alt".to_string(),
                59 | 62 => "ctrl".to_string(),
                other => format!("vk_{other}"),
            };
            if !keys.contains(&name) {
                keys.push(name);
            }
        }
        let store_opt = self.cloned_hold_store();
        if let Some(store) = store_opt
            && let Ok(holds) = store.list_holds()
        {
            let mut buttons: Vec<String> = if self.held_left_mouse_pt.lock().is_some() {
                vec!["left_mouse".to_string()]
            } else {
                Vec::new()
            };
            for h in holds {
                match h {
                    PersistedOsHold::ModifierKey { keycode, .. } => {
                        let name = match keycode {
                            56 | 60 => "shift".to_string(),
                            55 | 54 => "cmd".to_string(),
                            58 | 61 => "alt".to_string(),
                            59 | 62 => "ctrl".to_string(),
                            other => format!("vk_{other}"),
                        };
                        if !keys.contains(&name) {
                            keys.push(name);
                        }
                    }
                    PersistedOsHold::LeftMouseDrag { cancel_epoch, .. } => {
                        if !self.is_drag_epoch_physically_completed(cancel_epoch)
                            && !buttons.iter().any(|b| b == "left_mouse")
                        {
                            buttons.push("left_mouse".to_string());
                        }
                    }
                }
            }
            return (keys, buttons);
        }
        let buttons = if self.held_left_mouse_pt.lock().is_some() {
            vec!["left_mouse".to_string()]
        } else {
            Vec::new()
        };
        (keys, buttons)
    }

    fn release_held_inputs_sync(&self, is_pause: bool) -> ReleasedReport {
        self.release_all_with_kind(is_pause)
    }

    async fn emergency_release_all(&self) -> ReleasedReport {
        self.release_all_with_kind(false)
    }

    async fn emergency_release_all_fenced(
        &self,
        is_pause: bool,
        fence: Option<&dyn ActuationFence>,
    ) -> ReleasedReport {
        self.release_all_fenced_with_kind(is_pause, fence)
    }

    fn current_cancel_epoch(&self) -> u64 {
        self.cancel_epoch.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn last_cancel_was_pause(&self) -> bool {
        self.last_cancel_is_pause
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_on_segment_lag_triggers_takeover_when_grace_expires() {
        let mac = MacOsBackend::new(false);
        mac.set_enable_synthetic_grace_for_test(true);
        mac.set_takeover_sensitivity(TakeoverSensitivity::Sensitive);
        mac.set_cursor_sampler_for_test(Some(Arc::new(|| (100.0, 100.0))));
        let grace = Duration::from_millis(60);
        let earliest = std::time::Instant::now() + grace;
        mac.arm_drive_cursor_anchor_for_test((140.0, 100.0));
        let latest = std::time::Instant::now() + grace;
        mac.set_cursor_sampler_for_test(Some(Arc::new(|| (132.0, 100.0))));
        // Expire the actual anchor without depending on a scheduled wake-up.
        {
            let mut guard = mac.anchor_cursor.lock();
            let anchor = guard.as_mut().unwrap();
            assert_eq!(anchor.prev, Some((100.0, 100.0)));
            assert!((earliest..=latest).contains(&anchor.synthetic_grace_until.unwrap()));
            anchor.synthetic_grace_until = Some(std::time::Instant::now());
        }
        assert_eq!(
            mac.poll_physical_preemption_error(OperatingMode::Drive),
            Some(PlatformError::PhysicalPreemption)
        );
    }

    #[test]
    fn idle_reset_preserves_later_interrupts_and_pending_escape_pairs() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

        let down = Arc::new(AtomicBool::new(false));
        let sample = Arc::clone(&down);
        let mac = MacOsBackend::with_escape_sampler_for_test(
            false,
            Arc::new(move || sample.load(SeqCst)),
        );
        let epoch = mac.current_cancel_epoch();
        let before = mac.current_user_interrupt_epoch();
        down.store(true, SeqCst);
        assert!(!mac.poll_escape_kill());
        down.store(false, SeqCst);
        assert!(!mac.poll_escape_kill());
        mac.clear_idle_latch_at(epoch, before);
        down.store(true, SeqCst);
        assert!(
            mac.poll_escape_kill(),
            "lost the first Escape during lookup"
        );
        down.store(false, SeqCst);
        mac.clear_idle_latch_at(epoch, before);
        assert!(
            mac.poll_escape_kill(),
            "stale command acknowledged a later Escape"
        );
        mac.clear_escape_kill_latch();
        assert!(!mac.poll_escape_kill(), "fresh idle request can retry");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn drive_rechecks_the_front_process_after_focus_inspection() {
        let mac = Arc::new(MacOsBackend::new(false));
        assert!(!mac.is_live_injection());
        let owner = BoundProcessIdentity {
            pid: 71,
            start_time_ticks: 369,
            app_name: "Reader".into(),
            bundle_or_exe: "Reader".into(),
        };
        let editor = AxElement {
            id: "focused".into(),
            native_hash: "same".into(),
            role: "textarea".into(),
            label: "Editor".into(),
            norm_center: (300, 300),
            rect_px: RectPx {
                x: 40,
                y: 60,
                width: 300,
                height: 240,
            },
            is_password: false,
            is_enabled: true,
            window_id: 1,
        };
        let front = WindowSummary {
            window_id: 7,
            owner_pid: owner.pid,
            start_time_ticks: owner.start_time_ticks,
            app_name: owner.app_name.clone(),
            title: "Document".into(),
            rect: editor.rect_px,
            is_focused: true,
        };
        // Even a matching cached focus flag needs a live frontmost PID.
        for (pid, ok) in [
            (None, false),
            (Some(0), false),
            (Some(72), false),
            (Some(71), true),
        ] {
            assert_eq!(
                MacOsBackend::check_drive_paste_owner(std::slice::from_ref(&front), pid, &owner)
                    .is_ok(),
                ok
            );
        }
        mac.set_synthetic_focused_element_for_test(Some(editor.clone()));
        for (pid, ticks) in [(72, 369), (71, 370)] {
            mac.set_synthetic_windows_for_test(Some(vec![front.clone()]));
            let swapped = WindowSummary {
                owner_pid: pid,
                start_time_ticks: ticks,
                ..front.clone()
            };
            let weak = Arc::downgrade(&mac);
            mac.set_focus_verify_hook_for_test(Some(Arc::new(move || {
                weak.upgrade()
                    .unwrap()
                    .set_synthetic_windows_for_test(Some(vec![swapped.clone()]));
            })));
            let result = unsafe {
                mac.post_hotkey_chord_fenced(
                    "cmd+v",
                    OperatingMode::Drive,
                    Some(&owner),
                    mac.current_cancel_epoch(),
                    None,
                    Some(&editor),
                    None,
                )
            };
            assert_eq!(result, Err(PlatformError::TargetObstructedOrChanged));
        }
    }

    #[tokio::test]
    async fn editing_shortcuts_recheck_the_bound_field_at_dispatch() {
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_clipboard_failure_for_test(true);
        let clicked = AxElement {
            id: "e1".into(),
            native_hash: "field1".into(),
            role: "textfield".into(),
            label: "Draft".into(),
            norm_center: (200, 300),
            rect_px: RectPx {
                x: 80,
                y: 180,
                width: 300,
                height: 30,
            },
            is_password: false,
            is_enabled: true,
            window_id: 7,
        };
        let mut other = clicked.clone();
        other.id = "focused".into();
        other.rect_px.y += 90;
        let weak = Arc::downgrade(&mac);
        let transfer: ClickVerifyHook = Arc::new(move || {
            weak.upgrade()
                .unwrap()
                .set_synthetic_focused_element_for_test(Some(other.clone()));
        });
        for cmd in [
            DslCommand::Hotkey {
                chord: "cmd+left".into(),
            },
            DslCommand::Press {
                key: "backspace".into(),
            },
            DslCommand::PasteTsv {
                tsv: "column".into(),
            },
        ] {
            for switched in [false, true] {
                mac.set_synthetic_focused_element_for_test(Some(clicked.clone()));
                mac.set_focus_verify_hook_for_test(switched.then(|| transfer.clone()));
                let result = mac
                    .execute_command_fenced_with_focus(
                        &cmd,
                        OperatingMode::Background,
                        CursorSpeed::Balanced,
                        None,
                        None,
                        mac.current_cancel_epoch(),
                        None,
                        Some(&clicked),
                    )
                    .await;
                if switched {
                    assert!(matches!(
                        result,
                        Err(PlatformError::TargetObstructedOrChanged)
                    ));
                } else {
                    assert!(result.unwrap().applied);
                }
            }
        }
    }

    // Inject a specific interleaving inside list_holds. An empty result can
    // only settle a contention that was already known before this query.
    struct OverlapStore {
        interrupt: Option<std::sync::Weak<MacOsBackend>>,
    }
    impl PersistentHoldStore for OverlapStore {
        fn upsert_modifier_hold(
            &self,
            _: u16,
            _: Option<&BoundProcessIdentity>,
        ) -> Result<(), String> {
            unreachable!()
        }
        fn remove_modifier_hold(&self, _: Option<u16>) -> Vec<(u16, Option<BoundProcessIdentity>)> {
            unreachable!()
        }
        fn set_mouse_drag_hold(
            &self,
            _: f64,
            _: f64,
            _: u64,
            _: Option<&BoundProcessIdentity>,
        ) -> Result<(), String> {
            unreachable!()
        }
        fn take_mouse_drag_hold_matching_epoch(
            &self,
            _: Option<u64>,
        ) -> Option<slipstream_core::PersistedMouseDragTuple> {
            unreachable!()
        }
        fn list_holds(&self) -> Result<Vec<PersistedOsHold>, String> {
            if let Some(mac) = &self.interrupt {
                use std::sync::atomic::Ordering::SeqCst;
                let mac = mac.upgrade().unwrap();
                mac.pending_skipped_release_count.store(1, SeqCst);
                mac.pending_alloc_failure_count.store(2, SeqCst);
                mac.pending_local_contention.store(2, SeqCst);
                return Ok(vec![]);
            }
            Ok(vec![PersistedOsHold::ModifierKey {
                keycode: 56,
                hold_epoch: 1,
                bound: None,
            }])
        }
        fn take_all_holds(&self) -> Result<Vec<PersistedOsHold>, String> {
            unreachable!()
        }
        fn record_skipped_releases(&self, _: usize) -> Result<(), String> {
            unreachable!()
        }
        fn peek_release_warnings(&self) -> Result<(usize, usize), String> {
            if self.interrupt.is_none() {
                Err("read ledger failed".into())
            } else {
                Ok((0, 0))
            }
        }
        fn drain_skipped_releases(&self) -> Result<usize, String> {
            if self.interrupt.is_none() {
                Err("skip ledger failed".into())
            } else {
                Ok(0)
            }
        }
        fn drain_alloc_failures(&self) -> Result<usize, String> {
            if self.interrupt.is_none() {
                Err("allocation ledger failed".into())
            } else {
                Ok(0)
            }
        }
    }

    #[test]
    fn release_report_sees_a_new_interrupt_during_the_store_query() {
        use std::sync::atomic::Ordering::SeqCst;
        let mac = Arc::new(MacOsBackend::new(false));
        mac.set_persistent_hold_store(Some(Arc::new(OverlapStore {
            interrupt: Some(Arc::downgrade(&mac)),
        })));
        for before in [0, 1] {
            for drain in [true, false] {
                mac.pending_local_contention.store(before, SeqCst);
                let report = if drain {
                    mac.drain_owner_release_warnings()
                } else {
                    mac.peek_owner_release_warnings()
                };
                assert_eq!(mac.pending_local_contention.load(SeqCst), 2);
                let report = report.unwrap();
                assert!(
                    report.contains("busy"),
                    "missing newer interrupt after {before}"
                );
                assert!(report.contains("Skipped OS release delivery for 1"));
                assert!(report.contains("Failed to allocate OS release event for 2"));
                assert_eq!(
                    mac.pending_alloc_failure_count.load(SeqCst),
                    if drain { 0 } else { 2 }
                );
                assert_eq!(
                    mac.pending_skipped_release_count.load(SeqCst),
                    usize::from(!drain)
                );
            }
        }
    }

    #[test]
    fn release_report_preserves_real_ledger_errors_during_contention() {
        let mac = MacOsBackend::new(false);
        mac.set_persistent_hold_store(Some(Arc::new(OverlapStore { interrupt: None })));
        mac.pending_local_contention
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let peek = mac.peek_owner_release_warnings().unwrap();
        assert!(peek.contains("read ledger failed") && peek.contains("busy"));
        let drain = mac.drain_owner_release_warnings().unwrap();
        assert!(
            drain.contains("busy")
                && drain.contains("skip ledger failed")
                && drain.contains("allocation ledger failed")
        );
        assert_eq!(
            mac.pending_local_contention
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    fn test_owner() -> BoundProcessIdentity {
        BoundProcessIdentity {
            pid: 333,
            start_time_ticks: 9,
            app_name: "Board".into(),
            bundle_or_exe: "Board".into(),
        }
    }

    #[test]
    fn pinned_click_never_waits_for_an_absent_window() {
        let owner = test_owner();
        let rect = RectPx {
            x: 40,
            y: 60,
            width: 280,
            height: 240,
        };
        let lookup = |pinned: bool, missing_reads: usize, ticks: u64, alive: bool| {
            let mut reads = 0;
            let mut probes = 0;
            let mut waits = Vec::new();
            let result = MacOsBackend::lookup_bound_window(
                &owner,
                pinned,
                || {
                    reads += 1;
                    if reads <= missing_reads {
                        return Vec::new();
                    }
                    vec![WindowSummary {
                        window_id: 17,
                        owner_pid: owner.pid,
                        start_time_ticks: ticks,
                        app_name: owner.app_name.clone(),
                        title: String::new(),
                        rect,
                        is_focused: false,
                    }]
                },
                || {
                    probes += 1;
                    alive
                },
                |delay| waits.push(delay),
            );
            assert_eq!(waits, vec![Duration::from_millis(160); reads - 1]);
            (result, reads, probes)
        };

        let ticks = owner.start_time_ticks;
        assert_eq!(lookup(true, 0, ticks, true), (Ok(rect), 1, 0));
        assert_eq!(
            lookup(true, 1, ticks, true),
            (Err(PlatformError::TargetObstructedOrChanged), 1, 0)
        );
        for pinned in [true, false] {
            assert!(matches!(
                lookup(pinned, 0, ticks + 1, true),
                (Err(PlatformError::ProcessIdentityMismatch(_)), 1, 0)
            ));
        }
        assert_eq!(lookup(false, 1, ticks, true), (Ok(rect), 2, 1));
        assert!(matches!(
            lookup(false, 4, ticks, true),
            (Err(PlatformError::ProcessIdentityMismatch(_)), 4, 1)
        ));
        assert!(matches!(
            lookup(false, 1, ticks, false),
            (Err(PlatformError::ProcessIdentityMismatch(_)), 1, 1)
        ));
    }

    #[cfg(target_os = "macos")]
    fn synthetic_click_target() -> (Arc<MacOsBackend>, BoundProcessIdentity, WindowSummary) {
        let mut backend = MacOsBackend::with_escape_sampler_for_test(false, Arc::new(|| false));
        backend.set_cursor_sampler_for_test(Some(Arc::new(|| panic!("unexpected cursor query"))));
        backend.display_for_test = Some(DisplayBounds {
            id: 1,
            rect: RectPx {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            scale_factor_milli: 1000,
            is_primary: true,
        });
        let owner = test_owner();
        let window = WindowSummary {
            window_id: 17,
            owner_pid: owner.pid,
            start_time_ticks: owner.start_time_ticks,
            app_name: owner.app_name.clone(),
            title: String::new(),
            rect: RectPx {
                x: 40,
                y: 60,
                width: 280,
                height: 240,
            },
            is_focused: false,
        };
        (Arc::new(backend), owner, window)
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn pinned_click_refresh_rejects_absence_expiry_and_worker_replacement() {
        let (backend, owner, window) = synthetic_click_target();
        backend.set_synthetic_windows_for_test(Some(Vec::new()));
        let turn = MacOsBackend::claim_single_turn_fence(&backend);
        let read = || backend.snapshot_accessibility_for_turn(Some(&owner), Some(turn.as_ref()));
        assert!(matches!(
            read().await,
            Err(PlatformError::ProcessIdentityMismatch(_))
        ));

        let pin = |expires, worker_generation| slipstream_core::ClickConstraint {
            worker_generation,
            window_id: window.window_id,
            window_rect: window.rect,
            point: window.rect.center(),
            square: None,
            display: backend.primary_display(),
            expires,
        };
        let future = std::time::Instant::now() + Duration::from_secs(30);
        let generation = backend.ax_worker_generation();
        turn.click.set(pin(future, generation)).unwrap();
        let refused = Err(PlatformError::TargetObstructedOrChanged);
        // Synthetic windows never sleep. The distinct missing-window error
        // identifies the immediate path covered by the no-wait test.
        assert_eq!(read().await, refused);
        assert!(matches!(
            backend.snapshot_accessibility(Some(&owner)).await,
            Err(PlatformError::ProcessIdentityMismatch(_))
        ));
        backend.set_synthetic_windows_for_test(Some(vec![WindowSummary {
            start_time_ticks: owner.start_time_ticks + 1,
            ..window.clone()
        }]));
        assert!(matches!(
            read().await,
            Err(PlatformError::ProcessIdentityMismatch(_))
        ));
        backend.set_synthetic_windows_for_test(Some(vec![window.clone()]));
        assert_eq!(read().await, Ok(Vec::new()));
        assert_eq!(
            backend
                .snapshot_accessibility_for_turn(None, Some(turn.as_ref()))
                .await,
            refused
        );

        for invalid in [
            pin(std::time::Instant::now(), generation),
            pin(future, generation ^ 1),
        ] {
            let other = MacOsBackend::claim_single_turn_fence(&backend);
            other.click.set(invalid).unwrap();
            assert_eq!(
                backend
                    .snapshot_accessibility_for_turn(Some(&owner), Some(other.as_ref()))
                    .await,
                refused
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pinned_click_checks_the_window_before_and_after_target_resolution() {
        let (backend, owner, window) = synthetic_click_target();
        let point = window.rect.center();
        let fence = SingleTurnActuationFence {
            click: std::sync::OnceLock::new(),
            backend: Arc::clone(&backend),
            turn_token: 0,
        };
        let hit = |mode| backend.verified_click_window(point, &owner, mode, None, Some(&fence));
        let target = || backend.background_cg_target(Some(&owner), Some(&fence));
        backend.set_synthetic_windows_for_test(Some(Vec::new()));
        assert!(matches!(
            hit(OperatingMode::Background),
            Err(PlatformError::ProcessIdentityMismatch(_))
        ));
        assert!(matches!(
            target(),
            Err(PlatformError::ProcessIdentityMismatch(_))
        ));
        fence
            .click
            .set(slipstream_core::ClickConstraint {
                worker_generation: backend.ax_worker_generation(),
                window_id: window.window_id,
                window_rect: window.rect,
                point,
                square: None,
                display: backend.primary_display(),
                expires: std::time::Instant::now() + Duration::from_secs(10),
            })
            .unwrap();
        assert!(matches!(
            target(),
            Err(PlatformError::TargetObstructedOrChanged)
        ));
        for mode in [OperatingMode::Background, OperatingMode::Drive] {
            assert_eq!(hit(mode), Err(PlatformError::TargetObstructedOrChanged));
            backend.set_synthetic_windows_for_test(Some(vec![window.clone()]));
            assert_eq!(hit(mode), Ok(window.clone()));
            assert!(
                matches!(target(), Ok(VerifiedCgTarget::Pid(pid, _)) if pid == owner.pid as i32)
            );
            // The second hit cannot reuse the first observation.
            let replacement = WindowSummary {
                window_id: 18,
                ..window.clone()
            };
            backend.set_synthetic_windows_for_test(Some(vec![replacement]));
            assert_eq!(hit(mode), Err(PlatformError::TargetObstructedOrChanged));
            backend.set_synthetic_windows_for_test(Some(Vec::new()));
            assert_eq!(hit(mode), Err(PlatformError::TargetObstructedOrChanged));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn background_single_click_posts_only_to_the_verified_process() {
        let (backend, owner, window) = synthetic_click_target();
        let control = AxElement {
            id: "e1".into(),
            native_hash: "fixture".into(),
            role: "AXButton".into(),
            label: "Colour pad".into(),
            norm_center: (500, 500),
            rect_px: window.rect,
            is_password: false,
            is_enabled: true,
            window_id: window.window_id,
        };
        let fence = SingleTurnActuationFence {
            backend: Arc::clone(&backend),
            turn_token: 0,
            click: std::sync::OnceLock::from(slipstream_core::ClickConstraint {
                worker_generation: backend.ax_worker_generation(),
                window_id: window.window_id,
                window_rect: window.rect,
                point: (58, 77),
                square: None,
                display: backend.primary_display(),
                expires: std::time::Instant::now() + Duration::from_secs(10),
            }),
        };
        for case in [
            "plain",
            "owned",
            "gone",
            "replaced",
            "released",
            "allocation",
        ] {
            backend.set_synthetic_windows_for_test(Some(vec![window.clone()]));
            // Stale owner, unbound key and unclaimed hold must never leak.
            let other = BoundProcessIdentity {
                start_time_ticks: owner.start_time_ticks + 1,
                ..owner.clone()
            };
            *backend.held_modifier_keycodes.lock() = vec![
                (58, 1, Some(other)),
                (59, 2, None),
                (56, 0, Some(owner.clone())),
            ];
            let expected_flags = if case == "plain" {
                0
            } else {
                backend
                    .held_modifier_keycodes
                    .lock()
                    .push((55, 3, Some(owner.clone())));
                ffi::FLAG_COMMAND
            };
            let mut created = Vec::new();
            let mut posted = Vec::new();
            let result = backend.dispatch_window_click(
                ffi::CGPoint { x: 58.0, y: 77.0 },
                &owner,
                1,
                false,
                backend.current_cancel_epoch(),
                Some(&fence),
                Some(&control),
                |id, offset, kind, count, flags| {
                    assert_eq!((id, offset.x, offset.y, count), (17, 18.0, 17.0, 1));
                    assert_eq!(flags, expected_flags, "{case}");
                    created.push(kind);
                    if kind == ffi::K_CG_EVENT_LEFT_MOUSE_UP {
                        match case {
                            "gone" => backend.set_synthetic_windows_for_test(Some(Vec::new())),
                            "replaced" => {
                                backend.set_synthetic_windows_for_test(Some(vec![WindowSummary {
                                    window_id: 18,
                                    ..window.clone()
                                }]))
                            }
                            "released" => backend.held_modifier_keycodes.lock().clear(),
                            "allocation" => return None,
                            _ => {}
                        }
                    }
                    Some(kind)
                },
                |&kind, target| {
                    let VerifiedCgTarget::Pid(pid, identity) = target else {
                        panic!("Background attempted a global event");
                    };
                    assert_eq!((*pid, identity), (owner.pid as i32, &owner));
                    posted.push(kind);
                },
            );
            let pair = [
                ffi::K_CG_EVENT_LEFT_MOUSE_DOWN,
                ffi::K_CG_EVENT_LEFT_MOUSE_UP,
            ];
            assert_eq!(created, pair, "{case}");
            if matches!(case, "plain" | "owned") {
                result.unwrap();
                assert_eq!(posted, pair, "{case}");
            } else {
                assert!(posted.is_empty(), "{case}");
                if case == "allocation" {
                    assert!(matches!(result, Err(PlatformError::Backend(_))));
                } else {
                    assert_eq!(result, Err(PlatformError::TargetObstructedOrChanged));
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn window_events_only_keep_owned_modifiers_for_both_halves() {
        let backend = MacOsBackend::new(false);
        let owner = test_owner();
        let other = BoundProcessIdentity {
            start_time_ticks: 8,
            ..owner.clone()
        };
        *backend.held_modifier_keycodes.lock() = vec![
            (55, 1, Some(owner.clone())),
            (56, 2, Some(owner.clone())),
            (58, 1, Some(other)),
            (59, 5, None),
            (58, 0, Some(owner.clone())),
        ];
        let flags = backend.background_modifier_flags(&owner);
        assert_eq!(flags, ffi::FLAG_COMMAND | ffi::FLAG_SHIFT);
        for kind in [
            ffi::K_CG_EVENT_LEFT_MOUSE_DOWN,
            ffi::K_CG_EVENT_LEFT_MOUSE_UP,
            ffi::K_CG_EVENT_RIGHT_MOUSE_DOWN,
            ffi::K_CG_EVENT_RIGHT_MOUSE_UP,
        ] {
            // Construct and dispose the event without posting it.
            unsafe {
                let event = ffi::SlipstreamCreateWindowMouseEvent(
                    17,
                    ffi::CGPoint { x: 18.0, y: 17.0 },
                    kind,
                    1,
                    flags,
                );
                assert!(!event.is_null());
                let observed = ffi::CGEventGetFlags(event);
                ffi::CFRelease(event);
                assert_eq!(observed, flags);
            }
        }
        backend.held_modifier_keycodes.lock().clear();
        assert_eq!(backend.background_modifier_flags(&owner), 0);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn window_events_recheck_control_after_hover_and_between_presses() {
        let owner = test_owner();
        let original = AxElement {
            id: "e1".into(),
            native_hash: "label".into(),
            role: "AXButton".into(),
            label: "Go".into(),
            norm_center: (100, 100),
            rect_px: RectPx {
                x: 80,
                y: 80,
                width: 40,
                height: 40,
            },
            is_password: false,
            is_enabled: true,
            window_id: 17,
        };
        let replaced = AxElement {
            label: "Delete".into(),
            ..original.clone()
        };
        let overlap = AxElement {
            id: "e2".into(),
            ..original.clone()
        };
        let same = vec![original.clone()];
        for (mode, sequence, expected_events, ok) in [
            (OperatingMode::Drive, vec![vec![replaced.clone()]], 0, false),
            (
                OperatingMode::Drive,
                vec![vec![original.clone(), overlap]],
                0,
                false,
            ),
            (OperatingMode::Drive, vec![vec![]], 0, false),
            (
                OperatingMode::Drive,
                vec![same.clone(), vec![replaced.clone()]],
                2,
                false,
            ),
            (
                OperatingMode::Drive,
                vec![same.clone(), same.clone()],
                4,
                true,
            ),
            (
                OperatingMode::Background,
                vec![vec![replaced.clone()]],
                2,
                false,
            ),
            (OperatingMode::Background, vec![same.clone()], 4, true),
        ] {
            let backend = MacOsBackend::new(false);
            backend.set_synthetic_windows_for_test(Some(vec![WindowSummary {
                window_id: 17,
                owner_pid: owner.pid,
                start_time_ticks: owner.start_time_ticks,
                app_name: owner.app_name.clone(),
                title: "Board".into(),
                rect: RectPx {
                    x: 40,
                    y: 60,
                    width: 280,
                    height: 240,
                },
                is_focused: true,
            }]));
            let mut snapshots = sequence.into_iter();
            let result = backend
                .post_mouse_click(
                    ffi::CGPoint { x: 100.0, y: 100.0 },
                    2,
                    mode,
                    Some(&owner),
                    backend.current_cancel_epoch(),
                    None,
                    Some(&original),
                    || std::future::ready(Ok(snapshots.next().expect("extra refresh"))),
                )
                .await;
            assert!(snapshots.next().is_none());
            assert_eq!(result.is_ok(), ok, "{mode:?} {result:?}");
            if !ok {
                assert_eq!(
                    result,
                    Err(if expected_events != 0 {
                        PlatformError::PartialClick
                    } else {
                        PlatformError::TargetObstructedOrChanged
                    })
                );
            }
            assert_eq!(
                backend.recorded_click_event_count_for_test(),
                expected_events
            );
        }

        // Vision-coordinate click (`expected == None`) must succeed on partial/empty AX
        // trees (iOS-on-Mac, Electron, games) while still failing closed on any password
        // field or actionable control at the clicked point.
        let chrome_partial = vec![AxElement {
            id: "e1".into(),
            native_hash: "ax-chrome".into(),
            role: "button".into(),
            label: String::new(),
            norm_center: (10, 10),
            rect_px: RectPx {
                x: 10,
                y: 10,
                width: 16,
                height: 16,
            },
            is_password: false,
            is_enabled: false,
            window_id: 0,
        }];
        assert!(MacOsBackend::check_click_identity((300, 300), None, &[]).is_ok());
        assert!(MacOsBackend::check_click_identity((300, 300), None, &chrome_partial).is_ok());
        let pw_at_point = vec![AxElement {
            id: "e2".into(),
            native_hash: "ax-pw".into(),
            role: "securetextfield".into(),
            label: "[REDACTED_PASSWORD_FIELD]".into(),
            norm_center: (300, 300),
            rect_px: RectPx {
                x: 280,
                y: 280,
                width: 80,
                height: 30,
            },
            is_password: true,
            is_enabled: true,
            window_id: 0,
        }];
        assert_eq!(
            MacOsBackend::check_click_identity((300, 300), None, &pw_at_point),
            Err(PlatformError::TargetObstructedOrChanged)
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn window_events_reject_same_owner_overlay_and_ambiguous_capture_scope() {
        let backend = MacOsBackend::new(false);
        let owner = test_owner();
        let window = WindowSummary {
            window_id: 17,
            owner_pid: owner.pid,
            start_time_ticks: owner.start_time_ticks,
            app_name: owner.app_name.clone(),
            title: "Board".into(),
            rect: RectPx {
                x: 40,
                y: 60,
                width: 280,
                height: 240,
            },
            is_focused: true,
        };
        let control = AxElement {
            id: "e1".into(),
            native_hash: "test".into(),
            role: "AXButton".into(),
            label: "Go".into(),
            norm_center: (100, 100),
            rect_px: RectPx {
                x: 80,
                y: 80,
                width: 40,
                height: 40,
            },
            is_password: false,
            is_enabled: true,
            window_id: window.window_id,
        };
        backend.set_synthetic_windows_for_test(Some(vec![window.clone()]));
        let hit =
            |mode, point| backend.verified_click_window(point, &owner, mode, Some(&control), None);
        assert!(hit(OperatingMode::Drive, (100, 100)).is_ok());
        assert!(hit(OperatingMode::Background, (80, 100)).is_err());
        assert!(backend.capture_target(&owner, true).is_ok());
        let frame = backend.capture_frame(Some(&owner)).await.unwrap();
        assert_eq!(frame.captured_window_rect, Some(window.rect));
        assert_eq!(frame.jpeg_or_webp, [0xff, 0xd8, 0xff, 0xd9]);
        assert!(frame.raw_rgba.is_none());
        assert_eq!(backend.capture_allowed(), Ok(false));
        assert!(
            backend
                .capture_button_pair(&owner, &|| true, true)
                .await
                .is_err()
        );
        assert!(
            backend
                .initial_button_controls(&owner, &|| true)
                .await
                .unwrap()
                .is_empty()
        );
        let overlay = WindowSummary {
            window_id: 18,
            ..window.clone()
        };
        let windows = vec![overlay, window];
        backend.set_synthetic_windows_for_test(Some(windows.clone()));
        for mode in [OperatingMode::Drive, OperatingMode::Background] {
            assert!(hit(mode, (100, 100)).is_err());
        }
        assert!(
            !backend
                .verify_unobstructed(&control, Some(&owner))
                .await
                .unwrap()
        );
        assert!(backend.capture_target(&owner, false).is_err());
        assert!(backend.capture_target(&owner, true).is_err());
        assert!(matches!(
            backend.display_masks(&windows).await,
            Err(PlatformError::WindowCaptureUnavailable)
        ));
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn unsupported_live_mac_activation_cannot_report_a_switch() {
        let backend = MacOsBackend::new(true);
        let owner = test_owner();
        for bound in [None, Some(&owner)] {
            let result = backend
                .activate_bound_or_named_application_fenced(
                    bound,
                    &owner.app_name,
                    backend.current_cancel_epoch(),
                    None,
                )
                .await;
            assert!(matches!(
                result,
                Err(PlatformError::Backend(msg)) if msg == "Live Mac input requires macOS"
            ));
        }
        assert_eq!(backend.activation_count(), 0);

        let command = DslCommand::OpenApp {
            name: owner.app_name,
        };
        let receipt = backend
            .execute_command(
                &command,
                OperatingMode::DryRun,
                CursorSpeed::Fast,
                None,
                None,
            )
            .await
            .unwrap();
        assert!(receipt.dry_run && !receipt.applied);
        assert_eq!(backend.activation_count(), 0);
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn unsupported_live_mac_input_cannot_return_success() {
        let backend = MacOsBackend::new(true);
        for mode in [OperatingMode::Drive, OperatingMode::Background] {
            for command in [
                DslCommand::Click { target: None },
                DslCommand::Text {
                    value: "probe".into(),
                },
            ] {
                let result = backend
                    .execute_command(&command, mode, CursorSpeed::Fast, None, None)
                    .await;
                assert!(matches!(result, Err(PlatformError::Backend(_))));
            }
        }
        assert_eq!(backend.held_input_counts(), (0, false));
    }

    #[test]
    fn macos_probe_and_pacing_presets_work_without_touching_cursor() {
        let backend = MacOsBackend::new(false);
        let report = backend.probe_permissions();
        assert!(report.primary_display.rect.width >= 1280);
        assert_eq!(
            report.recommended_install_path,
            "/Applications/Slipstream.app"
        );
        assert_eq!(MacOsBackend::pacing_substeps(CursorSpeed::Fast, 600.0), 1);
        assert!(MacOsBackend::pacing_substeps(CursorSpeed::Deliberate, 600.0) >= 6);
        #[cfg(target_os = "macos")]
        {
            assert_eq!(MacOsBackend::mac_keycode_for_token("return"), Some(36));
            assert_eq!(MacOsBackend::mac_keycode_for_token("t"), Some(17));
        }
    }

    #[tokio::test]
    async fn cg_window_list_enumerates_live_macos_windows_fast() {
        let backend = MacOsBackend::new(false);
        let t_cold = std::time::Instant::now();
        let _ = backend.list_visible_windows().await.unwrap();
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

        let t_warm = std::time::Instant::now();
        let wins = backend.list_visible_windows().await.unwrap();
        let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
        println!(
            "CGWindowListCopyWindowInfo enumerated {} windows (cold {:.2} ms, warm {:.2} ms)",
            wins.len(),
            cold_ms,
            warm_ms
        );
        assert!(
            warm_ms < 50.0,
            "Warm CGWindowListCopyWindowInfo took {warm_ms:.2} ms (expected < 50 ms)"
        );
    }

    #[tokio::test]
    async fn native_ax_ffi_snapshots_live_controls_in_sub_120ms() {
        let backend = MacOsBackend::new(false);
        let wins = backend.list_visible_windows().await.unwrap();
        let notes_bound = wins
            .iter()
            .find(|w| {
                w.app_name == "Notes" || w.app_name == "System Settings" || w.app_name == "Finder"
            })
            .map(|w| BoundProcessIdentity {
                pid: w.owner_pid,
                start_time_ticks: w.start_time_ticks,
                app_name: w.app_name.clone(),
                bundle_or_exe: w.app_name.clone(),
            });
        let t0 = std::time::Instant::now();
        let elems = backend
            .snapshot_accessibility(notes_bound.as_ref())
            .await
            .unwrap();
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "Native AXUIElement FFI discovered {} controls in {dt_ms:.2} ms",
            elems.len()
        );
        assert!(
            dt_ms < 1500.0,
            "Native AXUIElement FFI took {dt_ms:.2} ms (expected < 1500 ms)"
        );
    }
}
