//! Only for an explicit Copy. Editing never uses this selection reader.
use super::{
    AX_TIMEOUT, MacOsBackend, Owned, Ref, Selection, attributes, ffi, focus_attribute, key,
    owned_by, single_selection,
};
use crate::{BoundProcessIdentity, PlatformBackend, RectPx};
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 65_536;

fn guarded<T>(active: &impl Fn() -> bool, read: impl FnOnce() -> Option<T>) -> Option<T> {
    if !active() {
        return None;
    }
    let result = read();
    if active() { result } else { None }
}

// The existing banner classifier emits only password, verification and CAPTCHA
// sentinels for static text. Do not treat a field's writability as an exemption.
fn sensitive(text: &str) -> bool {
    let digits = text.bytes().filter(u8::is_ascii_digit).count();
    let code = (4..=8).contains(&digits)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_whitespace());
    let compact = text.to_ascii_lowercase().replace([' ', '_', '-'], "");
    MacOsBackend::classify_ax_node_attributes("AXStaticText", Some(text), None, None, None, None)
        .is_some()
        || code
        || [
            "[redacted",
            "onetimecode",
            "verificationcode",
            "securitycode",
            "authcode",
            "twofactor",
            "passphrase",
            "securetext",
            "mfacode",
            "challenge",
        ]
        .iter()
        .any(|needle| compact.contains(*needle))
}

struct Source {
    window: Owned,
    field: Owned,
    window_id: u64,
    rect: RectPx,
    role: String,
    subrole: String,
    selected: Selection,
}

impl Source {
    fn inspect(
        mac: &MacOsBackend,
        owner: &BoundProcessIdentity,
        app: Ref,
        active: &impl Fn() -> bool,
    ) -> Option<Self> {
        let windows = guarded(active, || Some(mac.window_geometry(false)))?;
        let mut candidates = windows.iter().filter(|w| w.owner_pid == owner.pid);
        let win = candidates.next()?;
        if candidates.next().is_some()
            || win.window_id == 0
            || win.start_time_ticks != owner.start_time_ticks
        {
            return None;
        }
        let focused = |name| {
            let node = guarded(active, || focus_attribute(app, name)?)?;
            guarded(active, || {
                (owned_by(node.0, owner.pid as i32)
                    && unsafe { ffi::AXUIElementSetMessagingTimeout(node.0, AX_TIMEOUT) } == 0)
                    .then_some(node)
            })
        };
        let window = focused("AXFocusedWindow")?;
        let bounds = guarded(active, || {
            attributes(window.0, &["AXRole", "AXPosition", "AXSize", "AXTitle"])
        })?;
        let rect = bounds.bounds(1, 2).ok()??;
        if rect != win.rect
            || rect.width == 0
            || rect.height == 0
            || bounds.string(0).ok()?? != "AXWindow"
            || bounds.string(3).ok()?.as_deref().is_some_and(sensitive)
        {
            return None;
        }
        let field = focused("AXFocusedUIElement")?;
        let info = guarded(active, || {
            attributes(
                field.0,
                &[
                    "AXRole",
                    "AXSubrole",
                    "AXWindow",
                    "AXFocused",
                    "AXEnabled",
                    "AXSelectedTextRange",
                    "AXNumberOfCharacters",
                    "AXSelectedTextRanges",
                    "AXTitle",
                    "AXDescription",
                    "AXHelp",
                    "AXPlaceholderValue",
                    "AXIdentifier",
                ],
            )
        })?;
        let role = info.string(0).ok()??;
        let subrole = info
            .string(1)
            .ok()?
            .unwrap_or_default()
            .to_ascii_lowercase();
        let parent = info.checked(2).ok()??;
        if !matches!(
            role.as_str(),
            "AXTextField"
                | "AXSearchField"
                | "AXTextArea"
                | "AXComboBox"
                | "AXStaticText"
                | "AXHeading"
                | "AXWebArea"
        ) || subrole.contains("secure")
            || subrole.contains("protected")
            || sensitive(&subrole)
            || unsafe { ffi::CFEqual(window.0, parent) } == 0
            || info.boolean(3).ok()? != Some(true)
            || info.boolean(4).ok()? == Some(false)
        {
            return None;
        }
        for index in 8..=12 {
            if info.string(index).ok()?.as_deref().is_some_and(sensitive) {
                return None;
            }
        }
        let selected = single_selection(
            info.checked(5).ok()??,
            info.checked(6).ok()?,
            info.checked(7).ok()?,
        )?;
        if !(1..=MAX_BYTES).contains(&selected.length) {
            return None;
        }
        Some(Self {
            window,
            field,
            window_id: win.window_id,
            rect,
            role,
            subrole,
            selected,
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.window_id == other.window_id
            && self.rect == other.rect
            && self.role == other.role
            && self.subrole == other.subrole
            && self.selected == other.selected
            && unsafe {
                ffi::CFEqual(self.window.0, other.window.0) != 0
                    && ffi::CFEqual(self.field.0, other.field.0) != 0
            }
    }

    fn text(&self, active: &impl Fn() -> bool) -> Option<String> {
        let attr = key("AXStringForRange").ok()?;
        let range = super::Range {
            location: self.selected.start as isize,
            length: self.selected.length as isize,
        };
        let param = unsafe { ffi::AXValueCreate(super::AX_CF_RANGE, (&raw const range).cast()) };
        let parameter = Owned((!param.is_null()).then_some(param)?);
        let value = guarded(active, || {
            let mut result = std::ptr::null();
            let status = unsafe {
                ffi::AXUIElementCopyParameterizedAttributeValue(
                    self.field.0,
                    attr.0,
                    parameter.0,
                    &raw mut result,
                )
            };
            let value = Owned((!result.is_null()).then_some(result)?);
            (status == 0).then_some(value)
        })?;
        let mut bytes = vec![0u8; MAX_BYTES + 1];
        unsafe {
            if ffi::CFGetTypeID(value.0) != ffi::CFStringGetTypeID()
                || ffi::CFStringGetLength(value.0) != range.length
                || ffi::CFStringGetCString(
                    value.0,
                    bytes.as_mut_ptr().cast(),
                    bytes.len() as isize,
                    ffi::K_CF_STRING_ENCODING_UTF8,
                ) == 0
            {
                return None;
            }
        }
        let text = std::ffi::CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()?;
        if text.encode_utf16().count() != self.selected.length
            || text.trim().is_empty()
            || sensitive(text)
        {
            return None;
        }
        Some(text.to_owned())
    }
}

impl MacOsBackend {
    pub(crate) fn selected_copy_text(
        &self,
        owner: &BoundProcessIdentity,
        active: &impl Fn() -> bool,
    ) -> Option<String> {
        let pid = i32::try_from(owner.pid).ok()?;
        if pid == 0
            || owner.start_time_ticks == 0
            || !self.is_live_injection()
            || self.is_hermetic_test_mode()
        {
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        let current = || {
            active()
                && Instant::now() < deadline
                && !self.secure_input_active()
                && Self::query_pid_start_ticks(owner.pid) == owner.start_time_ticks
        };
        let app = guarded(&current, || {
            if !unsafe { ffi::AXIsProcessTrusted() } {
                return None;
            }
            let raw = unsafe { ffi::AXUIElementCreateApplication(pid) };
            let app = Owned((!raw.is_null()).then_some(raw)?);
            (owned_by(app.0, pid)
                && unsafe { ffi::AXUIElementSetMessagingTimeout(app.0, AX_TIMEOUT) } == 0)
                .then_some(app)
        })?;
        let before = Source::inspect(self, owner, app.0, &current)?;
        let text = before.text(&current)?;
        let after = Source::inspect(self, owner, app.0, &current)?;
        (before.same(&after) && current()).then_some(text)
    }
}
