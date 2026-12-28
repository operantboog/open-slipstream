//! A paste can target an editor or a spreadsheet control. Hold the actual
//! AX objects while publishing, even when the planner had only a focus hint.
use super::{AX_TIMEOUT, Field, Owned, attributes, ffi, focus_attribute, owned_by};
use crate::{AxElement, PlatformError};

pub(crate) enum PasteFocus {
    Text(Field),
    Other { input: Owned, window: Owned },
}

impl PasteFocus {
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(before), Self::Text(after)) => {
                before.same_control(after) && before.same_position(after)
            }
            (
                Self::Other { input, window },
                Self::Other {
                    input: next,
                    window: parent,
                },
            ) => unsafe {
                ffi::CFEqual(input.0, next.0) != 0 && ffi::CFEqual(window.0, parent.0) != 0
            },
            _ => false,
        }
    }

    pub(crate) fn non_text(
        pid: i32,
        expected: &AxElement,
        check: &impl Fn() -> Result<(), PlatformError>,
    ) -> Result<Self, PlatformError> {
        check()?;
        let focus = Self::snapshot(pid, expected);
        check()?;
        focus.ok_or(PlatformError::TextFocusUnavailable)
    }

    fn snapshot(pid: i32, expected: &AxElement) -> Option<Self> {
        if pid <= 0 || !unsafe { ffi::AXIsProcessTrusted() } || expected.is_text_control() {
            return None;
        }
        let raw = unsafe { ffi::AXUIElementCreateApplication(pid) };
        let app = Owned((!raw.is_null()).then_some(raw)?);
        let verified = |item: &Owned| {
            owned_by(item.0, pid)
                && unsafe { ffi::AXUIElementSetMessagingTimeout(item.0, AX_TIMEOUT) } == 0
        };
        if !verified(&app) {
            return None;
        }
        let window = focus_attribute(app.0, "AXFocusedWindow")??;
        let input = focus_attribute(app.0, "AXFocusedUIElement")??;
        if !verified(&window) || !verified(&input) {
            return None;
        }
        let info = attributes(
            input.0,
            &["AXRole", "AXSubrole", "AXWindow", "AXFocused", "AXEnabled"],
        )?;
        let role = info.string(0).ok()??;
        let subrole = info
            .string(1)
            .ok()?
            .unwrap_or_default()
            .to_ascii_lowercase();
        let parent = info.checked(2).ok()??;
        if !role
            .trim_start_matches("AX")
            .eq_ignore_ascii_case(&expected.role)
            || subrole.contains("secure")
            || subrole.contains("password")
            || subrole.contains("protected")
            || !owned_by(parent, pid)
            || unsafe { ffi::CFEqual(parent, window.0) } == 0
            || info.boolean(3).ok()? != Some(true)
            || info.boolean(4).ok()? == Some(false)
        {
            return None;
        }
        Some(Self::Other { input, window })
    }
}
