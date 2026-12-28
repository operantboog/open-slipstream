//! Bounded AX traversal in the supervised worker. A secure-only scan never
//! asks for AXValue. An explicit final refresh reads it only for an ordinary
//! button after checking the role, subrole, label, and secure input state.
use crate::{AxElement, MacOsBackend, RawSecureScanNode, RectPx, ax_worker::WindowScan, ffi};
use std::ffi::c_void;
use std::time::{Duration, Instant};

// Read a control in one IPC round trip after classifying its role.
// Unsupported attributes appear as CFNull or AXValue errors in place.
// Keep the array alive for every borrowed value and fall back to the
// individual path when the application doesn't implement bulk reads.
pub(super) struct Attributes(*const c_void);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { ffi::CFRelease(self.0) };
    }
}
impl Attributes {
    pub(super) unsafe fn read(node: ffi::AXUIElementRef, keys: &[*const c_void]) -> Option<Self> {
        if keys.iter().any(|k| k.is_null()) {
            return None;
        }
        unsafe {
            let names = ffi::CFArrayCreate(
                std::ptr::null(),
                keys.as_ptr(),
                keys.len() as isize,
                std::ptr::null(),
            );
            if names.is_null() {
                return None;
            }
            let mut result = std::ptr::null();
            let err = ffi::AXUIElementCopyMultipleAttributeValues(node, names, 0, &raw mut result);
            ffi::CFRelease(names);
            if result.is_null() {
                return None;
            }
            let values = Self(result);
            (err == ffi::K_AX_ERROR_SUCCESS
                && ffi::CFGetTypeID(result) == ffi::CFArrayGetTypeID()
                && ffi::CFArrayGetCount(result) == keys.len() as isize)
                .then_some(values)
        }
    }

    pub(super) fn value(&self, index: isize) -> *const c_void {
        unsafe {
            if index < 0 || index >= ffi::CFArrayGetCount(self.0) {
                return std::ptr::null();
            }
            ffi::CFArrayGetValueAtIndex(self.0, index)
        }
    }
}

type Ref = *const c_void;
type ScanResult<T> = Result<T, &'static str>;
const MAX_NODES: usize = 4096;
const MAX_DEPTH: usize = 64;
// Visual refresh (`InspectVisualWindow`) keeps a tight 180 ms budget so fast
// single-window click loops stay under 100 ms. Full-window security scans
// (`ScanWindow`) get 750 ms so complex real-world apps (iOS-on-Mac UIKit,
// Electron, web browsers with 1,000–3,000 AX nodes and depth 30–50) complete
// their exhaustive password scan instead of truncating and being blacked out.
const VISUAL_SCAN_BUDGET: Duration = Duration::from_millis(180);
const WINDOW_SCAN_BUDGET: Duration = Duration::from_millis(1_100);

// Created CF objects are retained until all pointers into their arrays are
// finished. Release on every error path, including budget exhaustion.
pub(super) struct Owned(pub(super) Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { ffi::CFRelease(self.0) };
    }
}

pub(super) fn key(name: &str) -> ScanResult<Owned> {
    let ptr = unsafe {
        ffi::CFStringCreateWithBytes(
            std::ptr::null(),
            name.as_ptr(),
            name.len() as isize,
            ffi::K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    if ptr.is_null() {
        return Err("ax_key_allocation");
    }
    Ok(Owned(ptr))
}

fn is_absent_ax_error(error: i32, extra_absent: Option<i32>) -> bool {
    matches!(error, -25205 | -25212) || extra_absent == Some(error)
}

impl Attributes {
    // Array slots may contain an AXError, even when the bulk call succeeded.
    // Only "unsupported" and "no value" are valid absent attributes.
    pub(super) fn checked(&self, slot: isize) -> ScanResult<Option<Ref>> {
        self.checked_with_extra_absent(slot, None)
    }

    // On macOS 26/27, WKWebView remote web content processes with no active
    // focused element return AXError -25238 for AXFocusedUIElement. Allow that
    // specific absent-focus sentinel ONLY on the optional AXFocusedUIElement
    // root hint after AXWindows has already succeeded.
    fn checked_optional_focused(&self, slot: isize) -> ScanResult<Option<Ref>> {
        self.checked_with_extra_absent(slot, Some(-25238))
    }

    fn checked_with_extra_absent(
        &self,
        slot: isize,
        extra_absent: Option<i32>,
    ) -> ScanResult<Option<Ref>> {
        let value = self.value(slot);
        if value.is_null() {
            return Err("ax_null_slot");
        }
        unsafe {
            let ty = ffi::CFGetTypeID(value);
            if ty == ffi::CFNullGetTypeID() {
                return Ok(None);
            }
            let mut error = 0i32;
            if ty == ffi::AXValueGetTypeID()
                && ffi::AXValueGetValue(value, 5, (&raw mut error).cast())
            {
                if is_absent_ax_error(error, extra_absent) {
                    return Ok(None);
                }
                return Err("ax_attribute_error");
            }
        }
        Ok(Some(value))
    }

    pub(super) fn string(&self, slot: isize) -> ScanResult<Option<String>> {
        let Some(value) = self.checked(slot)? else {
            return Ok(None);
        };
        unsafe {
            if ffi::CFGetTypeID(value) != ffi::CFStringGetTypeID() {
                return Err("ax_malformed_string");
            }
            let count = ffi::CFStringGetLength(value);
            if !(0..=65536).contains(&count) {
                return Err("ax_string_length");
            }
            let mut bytes = vec![0u8; count as usize * 4 + 1];
            if ffi::CFStringGetCString(
                value,
                bytes.as_mut_ptr().cast(),
                bytes.len() as isize,
                ffi::K_CF_STRING_ENCODING_UTF8,
            ) == 0
            {
                return Err("ax_string_conversion");
            }
            let end = bytes
                .iter()
                .position(|b| *b == 0)
                .ok_or("ax_string_length")?;
            let text = std::str::from_utf8(&bytes[..end]).map_err(|_| "ax_string_encoding")?;
            if text.encode_utf16().count() != count as usize {
                return Err("ax_embedded_nul");
            }
            Ok(Some(text.into()))
        }
    }

    fn rect(&self) -> ScanResult<Option<RectPx>> {
        self.bounds(6, 7)
    }

    pub(super) fn bounds(&self, pos: isize, size: isize) -> ScanResult<Option<RectPx>> {
        let (Some(pos), Some(size)) = (self.checked(pos)?, self.checked(size)?) else {
            return Ok(None);
        };
        let mut p = ffi::CGPoint::default();
        let mut s = ffi::CGSize::default();
        unsafe {
            if ffi::CFGetTypeID(pos) != ffi::AXValueGetTypeID()
                || ffi::CFGetTypeID(size) != ffi::AXValueGetTypeID()
                || !ffi::AXValueGetValue(pos, ffi::K_AX_VALUE_CGPOINT_TYPE, (&raw mut p).cast())
                || !ffi::AXValueGetValue(size, ffi::K_AX_VALUE_CGSIZE_TYPE, (&raw mut s).cast())
            {
                return Err("ax_malformed_geometry");
            }
        }
        if !p.x.is_finite() || !p.y.is_finite() || !s.width.is_finite() || !s.height.is_finite() {
            return Err("ax_invalid_geometry");
        }
        // Virtualized carousels / infinite-scroll containers (e.g. React Native / UIKit
        // iOS-on-Mac views) legitimately use large sentinel coordinates or widths (> 1M px).
        // Treat such unbounded containers as having no usable on-screen rect (`Ok(None)`)
        // rather than aborting the entire window scan. Window roots (`depth == 0`) and
        // any password/secure nodes still fail closed if their rect is `None`.
        if [p.x, p.y, s.width, s.height]
            .iter()
            .any(|v| v.abs() > 1_000_000.0)
        {
            return Ok(None);
        }
        Ok((s.width > 0.0 && s.height > 0.0).then_some(RectPx {
            x: p.x as i32,
            y: p.y as i32,
            width: s.width as u32,
            height: s.height as u32,
        }))
    }

    fn enabled(&self) -> ScanResult<Option<bool>> {
        self.boolean(9)
    }

    pub(super) fn boolean(&self, slot: isize) -> ScanResult<Option<bool>> {
        let Some(value) = self.checked(slot)? else {
            return Ok(None);
        };
        unsafe {
            let ty = ffi::CFGetTypeID(value);
            if ty == ffi::CFBooleanGetTypeID() {
                return Ok(Some(ffi::CFBooleanGetValue(value) != 0));
            }
            // UIKitForMac (iOS-on-Mac) apps and some cross-platform toolkits return
            // `AXEnabled` as a 0/1 `CFNumber` instead of a `CFBoolean`.
            if ty == ffi::CFNumberGetTypeID() {
                let mut n: i64 = 0;
                if ffi::CFNumberGetValue(value, ffi::K_CF_NUMBER_SINT64_TYPE, (&raw mut n).cast())
                    != 0
                {
                    return Ok(Some(n != 0));
                }
            }
            Err("ax_malformed_boolean")
        }
    }
}

// A button without an accessible name can cover or resemble a named
// control. Keep its geometry as a blocker in both snapshots.
pub(super) fn has_button_name(fields: [Option<&str>; 4]) -> bool {
    fields
        .into_iter()
        .flatten()
        .any(|field| !field.trim().is_empty())
}

// Keep these buttons in the visual census to detect ambiguous colour
// requests and overlap, but never dispatch a content action to window chrome.
pub(super) fn is_window_button(subrole: Option<&str>) -> bool {
    matches!(
        subrole,
        Some("AXCloseButton" | "AXZoomButton" | "AXMinimizeButton" | "AXFullScreenButton")
    )
}

struct Walk {
    pid: i32,
    nodes: Vec<(Ref, usize)>,
    // A root can also appear as a focused element or child. Hash by
    // CF identity and use CFEqual for collisions, not pointer equality.
    seen: std::collections::HashMap<usize, Vec<Ref>>,
    started: Instant,
    budget: Duration,
}

impl Walk {
    fn add(&mut self, element: Ref, depth: usize) -> ScanResult<()> {
        let mut pid = 0;
        unsafe {
            if element.is_null()
                || ffi::CFGetTypeID(element) != ffi::AXUIElementGetTypeID()
                || ffi::AXUIElementGetPid(element, &raw mut pid) != 0
                || pid != self.pid
            {
                return Err("ax_invalid_owner");
            }
            let bucket = self.seen.entry(ffi::CFHash(element)).or_default();
            if bucket.iter().any(|node| ffi::CFEqual(*node, element) != 0) {
                return Ok(());
            }
            bucket.push(element);
        }
        if self.started.elapsed() >= self.budget {
            return Err("secure_scan_timeout");
        }
        if self.nodes.len() >= MAX_NODES || depth > MAX_DEPTH {
            return Err("secure_scan_truncated");
        }
        self.nodes.push((element, depth));
        Ok(())
    }

    fn extend(&mut self, children: Ref, depth: usize) -> ScanResult<isize> {
        unsafe {
            if ffi::CFGetTypeID(children) != ffi::CFArrayGetTypeID() {
                return Err("ax_invalid_children");
            }
            let count = ffi::CFArrayGetCount(children);
            if !(0..=MAX_NODES as isize).contains(&count) {
                return Err("secure_scan_truncated");
            }
            for i in 0..count {
                self.add(ffi::CFArrayGetValueAtIndex(children, i), depth)?;
            }
            Ok(count)
        }
    }
}

// A background WebKit input can report AXFocused directly while its
// owning application returns no AXFocusedUIElement. Only consider one
// explicit focus inside a web area of the app's actual focused window.
// A truncated, timed out or cross-process tree never supplies a target.
// SAFETY: window must be a live AX object retained by the caller.
pub(super) unsafe fn focused_web_input(
    pid: i32,
    window: Ref,
    active: &impl Fn() -> bool,
) -> Option<Owned> {
    let mut walk = Walk {
        pid,
        nodes: Vec::new(),
        seen: std::collections::HashMap::new(),
        started: Instant::now(),
        budget: Duration::from_millis(60),
    };
    walk.add(window, 0).ok()?;
    let keys = [
        key("AXRole").ok()?,
        key("AXFocused").ok()?,
        key("AXChildren").ok()?,
    ];
    let refs = keys.each_ref().map(|key| key.0);
    let mut parents = Vec::new();
    let mut in_web = vec![false];
    let mut found = None;
    while parents.len() < walk.nodes.len() {
        let i = parents.len();
        let (node, depth) = walk.nodes[i];
        if walk.nodes.len() > 96
            || walk.started.elapsed() >= Duration::from_millis(60)
            || !active()
            || unsafe { ffi::AXUIElementSetMessagingTimeout(node, 0.025) } != 0
        {
            return None;
        }
        let attrs = unsafe { Attributes::read(node, &refs) }?;
        let role = attrs.string(0).ok()??;
        if i == 0 && role != "AXWindow" {
            return None;
        }
        let text = matches!(
            role.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
        );
        let focus = attrs.boolean(1).ok()?;
        if text && focus.is_none() {
            return None;
        }
        if depth > 0 && focus == Some(true) {
            if !in_web[i] || !text || found.is_some() {
                return None;
            }
            found = Some(node);
        }
        if let Some(children) = attrs.checked(2).ok()? {
            walk.extend(children, depth + 1).ok()?;
            let web = in_web[i] || role == "AXWebArea";
            in_web.resize(walk.nodes.len(), web);
        }
        // The keys of the ownership/cycle check and the queue borrow these children.
        parents.push(attrs);
    }
    if !active() || walk.started.elapsed() >= Duration::from_millis(60) {
        return None;
    }
    Some(Owned(unsafe { ffi::CFRetain(found?) }))
}

pub(super) fn scan(pid: u32, scope: &[RectPx]) -> ScanResult<WindowScan> {
    inspect(pid, scope, None).map(|(scan, _)| scan)
}

/// Both the general snapshot and the visual refresh must produce identical
/// element IDs, risk metadata and normalized coordinates.
pub(super) struct NativeControl<'a> {
    pub role: &'a str,
    pub label: String,
    pub metadata: String,
    pub is_password: bool,
    pub is_enabled: bool,
}

impl NativeControl<'_> {
    pub(super) fn positioned(
        self,
        index: usize,
        window_id: u64,
        rect: RectPx,
        display: RectPx,
    ) -> AxElement {
        let (x, y) = rect.center();
        let norm = |v: i32, size: u32| {
            ((i64::from(v) * 1000) / i64::from(size.max(1))).clamp(0, 1000) as i32
        };
        AxElement {
            id: format!("e{index}"),
            native_hash: format!("ax-{index}-{}-{}{}", rect.x, rect.y, self.metadata),
            role: self.role.trim_start_matches("AX").to_ascii_lowercase(),
            label: self.label,
            norm_center: (norm(x, display.width), norm(y, display.height)),
            rect_px: rect,
            is_password: self.is_password,
            is_enabled: self.is_enabled,
            window_id,
        }
    }
}

fn ordinary_button(fields: &RawSecureScanNode, value: Option<&str>) -> ScanResult<String> {
    if fields.role != "AXButton" {
        return Err("ax_unexpected_role");
    }
    let (label, password, sentinel) = MacOsBackend::classify_ax_node_attributes(
        &fields.role,
        fields.title.as_deref(),
        fields.desc.as_deref(),
        fields.help.as_deref(),
        fields.placeholder.as_deref(),
        value,
    )
    .ok_or("ax_missing_button")?;
    if password || sentinel || label.is_empty() || label.starts_with("[REDACTED_") {
        return Err("ax_protected_button");
    }
    Ok(label)
}

// Only for an explicitly requested post-image refresh of a single window.
// A normal secure census never asks for AXValue. Only a fully identified
// ordinary button is eligible for the additional value read.
fn refresh_button(
    node: Ref,
    key: Ref,
    fields: &RawSecureScanNode,
    index: usize,
    window_id: u64,
    display: RectPx,
) -> ScanResult<AxElement> {
    let label = ordinary_button(fields, None)?;
    if unsafe { ffi::IsSecureEventInputEnabled() != 0 } {
        return Err("ax_secure_input");
    }
    if !unsafe { ffi::AXIsProcessTrusted() } {
        return Err("ax_untrusted_or_missing_pid");
    }
    let val = unsafe { Attributes::read(node, &[key]) }.ok_or("ax_button_value_unavailable")?;
    let value = match val.checked(0)? {
        Some(v) if unsafe { ffi::CFGetTypeID(v) == ffi::CFStringGetTypeID() } => val.string(0)?,
        _ => None,
    };
    let title = fields.title.as_deref();
    let desc = fields.desc.as_deref();
    let help = fields.help.as_deref();
    let placeholder = fields.placeholder.as_deref();
    if value.is_some() && ordinary_button(fields, value.as_deref())? != label {
        return Err("ax_button_changed");
    }
    let metadata = MacOsBackend::build_ax_native_metadata_suffix(
        &fields.role,
        title,
        desc,
        help,
        placeholder,
        value.as_deref(),
    );
    let rect = fields.rect.ok_or("ax_missing_rect")?;
    Ok(NativeControl {
        role: &fields.role,
        label,
        metadata,
        is_password: false,
        is_enabled: true,
    }
    .positioned(index, window_id, rect, display))
}

pub(super) fn inspect(
    pid: u32,
    scope: &[RectPx],
    target: Option<(u64, RectPx)>,
) -> ScanResult<(WindowScan, Vec<AxElement>)> {
    if pid == 0 || pid > i32::MAX as u32 || !unsafe { ffi::AXIsProcessTrusted() } {
        return Err("ax_untrusted_or_missing_pid");
    }
    let requested = target.is_some();
    let budget = if requested {
        VISUAL_SCAN_BUDGET
    } else {
        WINDOW_SCAN_BUDGET
    };
    let mut walk = Walk {
        pid: pid as i32,
        nodes: Vec::new(),
        seen: Default::default(),
        started: Instant::now(),
        budget,
    };
    let raw = unsafe { ffi::AXUIElementCreateApplication(walk.pid) };
    if raw.is_null() {
        return Err("ax_app_null");
    }
    let app = Owned(raw);
    let msg_timeout = if requested { 0.065 } else { 0.150 };
    if unsafe { ffi::AXUIElementSetMessagingTimeout(app.0, msg_timeout) } != 0 {
        return Err("ax_timeout_setup");
    }
    let roots = [
        "AXWindows",
        "AXFocusedWindow",
        "AXMainWindow",
        "AXFocusedUIElement",
    ];
    let keys = roots.into_iter().map(key).collect::<Result<Vec<_>, _>>()?;
    let names: Vec<_> = keys.iter().map(|k| k.0).collect();
    let roots = unsafe { Attributes::read(app.0, &names) }.ok_or("ax_roots_unavailable")?;
    let count = walk.extend(roots.checked(0)?.ok_or("ax_missing_windows")?, 0)?;
    if count == 0 {
        return Err("ax_empty_windows");
    }
    for slot in 1..=2 {
        if let Some(root) = roots.checked(slot)? {
            walk.add(root, 0)?;
        }
    }
    if let Some(root) = roots.checked_optional_focused(3)? {
        walk.add(root, 0)?;
    }

    let keys = [
        "AXRole",
        "AXSubrole",
        "AXTitle",
        "AXDescription",
        "AXHelp",
        "AXPlaceholderValue",
        "AXPosition",
        "AXSize",
        "AXChildren",
        "AXEnabled",
    ]
    .into_iter()
    .map(key)
    .collect::<Result<Vec<_>, _>>()?;
    let names: Vec<_> = keys.iter().map(|k| k.0).collect();
    // Additional roots can change the traversal order relative to the
    // independent AX read. Refresh those hierarchies through its usual path.
    let mut flat = walk.nodes.len() == 1 && count == 1;
    let value_key = target.map(|_| key("AXValue")).transpose()?;
    let mut controls = Vec::new();
    let mut retained = Vec::new();
    let mut fields = Vec::new();
    let mut windows = Vec::new();
    let mut buttons = (count == 1).then(Vec::new);
    while let Some(&(node, depth)) = walk.nodes.get(retained.len()) {
        if walk.started.elapsed() >= walk.budget {
            return Err("secure_scan_timeout");
        }
        let values = unsafe { Attributes::read(node, &names) }.ok_or("ax_node_unavailable")?;
        let subrole = values.string(1)?;
        let plain = subrole.is_none();
        let window_button = is_window_button(subrole.as_deref());
        let role =
            MacOsBackend::resolve_secure_node_role(values.string(0).map_err(|_| -1), Ok(subrole))?;
        if role.is_empty() {
            return Err("ax_missing_role");
        }
        let rect = values.rect()?;
        if retained.len() < count as usize && role != "AXWindow" {
            return Err("ax_window_root_malformed");
        }
        if depth == 0 && role == "AXWindow" {
            let window = rect.ok_or("ax_window_geometry_missing")?;
            if !scope.is_empty() && !scope.contains(&window) {
                // A positively identified different document (often minimized
                // or on another display) isn't in this capture.
                retained.push(values);
                continue;
            }
            windows.push(window);
        }
        let title = values.string(2)?;
        let desc = values.string(3)?;
        let help = values.string(4)?;
        let placeholder = values.string(5)?;
        if role == "AXButton" {
            let named = has_button_name([
                title.as_deref(),
                desc.as_deref(),
                help.as_deref(),
                placeholder.as_deref(),
            ]);
            match (buttons.as_mut(), rect, values.enabled()?) {
                (Some(list), Some(r), Some(enabled)) => {
                    list.push((r, enabled && named && !window_button))
                }
                _ => buttons = None,
            }
        }
        let children = if let Some(children) = values.checked(8)? {
            walk.extend(children, depth + 1)?
        } else {
            0
        };
        fields.push(RawSecureScanNode {
            role,
            title,
            desc,
            help,
            placeholder,
            rect,
        });
        let node_info = fields.last().ok_or("ax_node_unavailable")?;
        if depth == 0 {
            if node_info.role != "AXWindow"
                || children == 0
                || children > 256
                || walk.nodes.len() != 1 + children as usize
            {
                flat = false;
            }
        } else if flat {
            let named_button = buttons
                .as_ref()
                .and_then(|list| list.last())
                .is_some_and(|(_, enabled)| *enabled);
            if depth == 1
                && children == 0
                && plain
                && node_info.role == "AXButton"
                && named_button
                && node_info.rect.is_some_and(|r| r.width > 4 && r.height > 4)
            {
                if let Some((wid, display)) = target {
                    let k = value_key.as_ref().ok_or("ax_no_value_key")?;
                    controls.push(refresh_button(
                        node,
                        k.0,
                        node_info,
                        controls.len() + 1,
                        wid,
                        display,
                    )?);
                }
            } else {
                flat = false;
            }
        }
        retained.push(values);
    }
    if walk.started.elapsed() >= walk.budget {
        return Err("secure_scan_timeout");
    }
    if !unsafe { ffi::AXIsProcessTrusted() } {
        return Err("ax_untrusted_or_missing_pid");
    }
    let masks = MacOsBackend::collect_secure_rects_from_nodes(&fields, false)?;
    if scope.iter().enumerate().any(|(i, wanted)| {
        scope[..i].contains(wanted) || windows.iter().filter(|&&rect| rect == *wanted).count() != 1
    }) {
        return Err("ax_window_not_represented");
    }
    let flat_buttons = flat
        && masks.is_empty()
        && windows == scope
        && buttons
            .as_ref()
            .is_some_and(|b| !b.is_empty() && b.len() + 1 == fields.len());
    let scan = WindowScan {
        masks,
        windows,
        buttons,
        flat_buttons,
    };
    finish_inspection(scan, requested, controls)
}

fn finish_inspection(
    scan: WindowScan,
    requested: bool,
    controls: Vec<AxElement>,
) -> ScanResult<(WindowScan, Vec<AxElement>)> {
    // Eligibility was established before the second image. Losing it at
    // the final boundary is a change, never permission to discard evidence.
    if requested && !scan.has_complete_refresh(controls.len()) {
        return Err("ax_changed_button_tree");
    }
    Ok((scan, controls))
}

#[test]
fn a_late_static_child_must_not_erase_an_observed_change() {
    let rect = RectPx {
        x: 0,
        y: 0,
        width: 40,
        height: 40,
    };
    let control = |label: &str| {
        NativeControl {
            role: "AXButton",
            label: label.into(),
            metadata: String::new(),
            is_password: false,
            is_enabled: true,
        }
        .positioned(1, 31, rect, rect)
    };
    let before = vec![control("Next")];
    let scan = WindowScan {
        masks: vec![],
        windows: vec![rect],
        buttons: Some(vec![(rect, true)]),
        flat_buttons: true,
    };
    // The first button changed, then a static sibling disqualified this
    // refresh without affecting any of the button rectangles.
    let mixed = WindowScan {
        flat_buttons: false,
        ..scan.clone()
    };
    assert_ne!(scan, mixed);
    assert!(finish_inspection(mixed.clone(), false, vec![]).is_ok());
    let result = finish_inspection(mixed, true, vec![control("Delete")]);
    assert!(
        result.is_err(),
        "a later read of Next must never hide Delete"
    );
    assert!(finish_inspection(scan.clone(), true, vec![]).is_err());
    assert!(finish_inspection(scan, true, before).is_ok());
}

#[test]
fn refresh_requires_an_ordinary_button_before_and_after_the_value_read() {
    let mut fields = RawSecureScanNode {
        role: "AXButton".into(),
        title: Some("Next".into()),
        desc: None,
        help: None,
        placeholder: None,
        rect: None,
    };
    assert_eq!(ordinary_button(&fields, None).unwrap(), "Next");
    for sensitive in [
        "password",
        "Verification code",
        "Complete the security check",
    ] {
        assert!(ordinary_button(&fields, Some(sensitive)).is_err());
        fields.help = Some(sensitive.into());
        assert!(ordinary_button(&fields, None).is_err());
        fields.help = None;
    }
    fields.title = None;
    assert!(ordinary_button(&fields, None).is_err());
    fields.title = Some("Next".into());
    for role in ["AXSecureTextField", "AXTextField", "AXLink", "AXWindow"] {
        fields.role = role.into();
        assert!(ordinary_button(&fields, None).is_err());
    }
}

#[test]
fn webkit_absent_focus_code_is_rejected_for_ordinary_attributes() {
    assert!(is_absent_ax_error(-25205, None));
    assert!(is_absent_ax_error(-25212, None));
    assert!(
        !is_absent_ax_error(-25238, None),
        "-25238 must fail closed on AXWindows/AXRole/AXSubrole/AXChildren"
    );
    assert!(
        is_absent_ax_error(-25238, Some(-25238)),
        "-25238 is only allowed on the optional AXFocusedUIElement root hint"
    );
    assert!(!is_absent_ax_error(-25204, Some(-25238)));
}
