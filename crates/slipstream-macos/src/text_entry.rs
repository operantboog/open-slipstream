//! A PID accepting a key event does not mean a field accepted an edit.
//! Check focus and the selection change first. Compare only the newly
//! inserted range with the sent chunk in memory. Never copy a whole
//! document, the previous selection, the clipboard or a screenshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    start: usize,
    length: usize,
    count: Option<usize>,
}

impl Selection {
    fn new(start: isize, length: isize, count: Option<i64>) -> Option<Self> {
        let end = start.checked_add(length)?;
        if start < 0 || length < 0 || count.is_some_and(|n| n < end as i64) {
            return None;
        }
        Some(Self {
            start: start as usize,
            length: length as usize,
            count: match count {
                Some(n) => Some(usize::try_from(n).ok()?),
                None => None,
            },
        })
    }

    fn inserting(self, units: usize) -> Option<Self> {
        let start = self.start.checked_add(units)?;
        let count = match self.count {
            Some(n) => Some(n.checked_sub(self.length)?.checked_add(units)?),
            None => None,
        };
        if units == 0
            || start > isize::MAX as usize
            || count.is_some_and(|n| n > isize::MAX as usize)
        {
            return None;
        }
        Some(Self {
            start,
            length: 0,
            count,
        })
    }
}

// Never split a UTF-16 surrogate pair at a CGEvent boundary.
pub(super) fn chunks(mut units: &[u16]) -> impl Iterator<Item = &[u16]> {
    std::iter::from_fn(move || {
        if units.is_empty() {
            return None;
        }
        let mut end = units.len().min(16);
        if end < units.len() && (0xd800..=0xdbff).contains(&units[end - 1]) {
            end -= 1;
        }
        let (chunk, rest) = units.split_at(end);
        units = rest;
        Some(chunk)
    })
}

// A successor can acquire the task without changing the cancellation
// epoch. Only the owner may compare a newly inserted range. The caller
// waits and polls outside the lease. The callback must use only fast
// interruption checks while the ownership transaction is open.
fn compare_as_owner(
    fence: Option<&dyn crate::ActuationFence>,
    check: &impl Fn() -> Result<(), crate::PlatformError>,
    mut compare: impl FnMut() -> bool,
) -> Result<(), crate::PlatformError> {
    let equal = crate::with_lease(fence, || {
        check()?;
        let matched = compare();
        check()?;
        Ok(matched)
    })?;
    if let Some(owner) = fence {
        owner.check_active()?;
    }
    check()?;
    equal
        .then_some(())
        .ok_or(crate::PlatformError::TextDeliveryUnconfirmed)
}

// An AX-focused observation has no real window ID. A clicked control
// does, so require a unique match to its live, same-process window.
pub(super) fn clicked_window(
    element: &crate::AxElement,
    owner: &crate::BoundProcessIdentity,
    windows: &[crate::WindowSummary],
) -> Result<crate::RectPx, crate::PlatformError> {
    let eligible = windows
        .iter()
        .filter(|w| w.owner_pid == owner.pid && w.start_time_ticks == owner.start_time_ticks);
    let rect = eligible
        .clone()
        .find(|w| w.window_id != 0 && w.window_id == element.window_id)
        .map(|w| w.rect)
        .ok_or(crate::PlatformError::TextFocusUnavailable)?;
    if rect.width == 0 || rect.height == 0 || eligible.filter(|w| w.rect == rect).count() != 1 {
        return Err(crate::PlatformError::TextFocusUnavailable);
    }
    Ok(rect)
}

fn same_recipients(expected: &str, observed: &str) -> bool {
    fn parts(meta: &str) -> impl Iterator<Item = &str> {
        meta.split('#').filter(|s| {
            s.starts_with("ent=") || s.starts_with("multi_recip=") || s.starts_with("ambig_recip=")
        })
    }
    parts(expected).eq(parts(observed))
}

#[cfg(target_os = "macos")]
pub(super) use native::{Field, paste_focus::PasteFocus};

#[cfg(target_os = "macos")]
mod native {
    #[cfg(not(test))]
    mod copy_selection;
    pub(super) mod paste_focus;

    use super::Selection;
    use crate::{
        MacOsBackend, ffi,
        window_scan::{Attributes, Owned, key},
    };
    use std::ffi::c_void;

    type Ref = *const c_void;
    const AX_CF_RANGE: u32 = 4;
    const CF_NUMBER_SINT64: isize = 4;
    const AX_TIMEOUT: f32 = 0.040;

    #[derive(Default)]
    #[repr(C)]
    struct Range {
        location: isize,
        length: isize,
    }

    // Text roles are not enough. Read-only views can still accept selection.
    pub(crate) struct Field {
        input: Owned,
        window: Owned,
        selection: Selection,
        role: String,
        label: String,
        metadata: String,
        bounds: Option<crate::RectPx>,
    }

    // Query focus independently. Some WebKit hosts return an opaque AX
    // error in a successful bulk read even though the individual query
    // returns kAXErrorNoValue. Only that explicit absence permits a search.
    fn focus_attribute(app: Ref, name: &str) -> Option<Option<Owned>> {
        let attr = key(name).ok()?;
        let mut value = std::ptr::null();
        let status = unsafe { ffi::AXUIElementCopyAttributeValue(app, attr.0, &raw mut value) };
        let owned = (!value.is_null()).then_some(value).map(Owned);
        match status {
            0 => Some(Some(owned?)),
            -25212 if owned.is_none() => Some(None),
            _ => None,
        }
    }

    fn attributes(node: Ref, names: &[&str]) -> Option<Attributes> {
        let names: Vec<_> = names
            .iter()
            .map(|name| key(name))
            .collect::<Result<_, _>>()
            .ok()?;
        let refs: Vec<_> = names.iter().map(|name| name.0).collect();
        unsafe { Attributes::read(node, &refs) }
    }

    fn owned_by(node: Ref, pid: i32) -> bool {
        let mut owner = 0;
        unsafe {
            !node.is_null()
                && ffi::CFGetTypeID(node) == ffi::AXUIElementGetTypeID()
                && ffi::AXUIElementGetPid(node, &raw mut owner) == 0
                && owner == pid
        }
    }

    fn selection(range: Ref, count: Option<Ref>) -> Option<Selection> {
        let mut indices = Range::default();
        unsafe {
            if ffi::CFGetTypeID(range) != ffi::AXValueGetTypeID()
                || !ffi::AXValueGetValue(range, AX_CF_RANGE, (&raw mut indices).cast())
            {
                return None;
            }
            let count = match count {
                Some(number) => {
                    let mut n = 0i64;
                    if ffi::CFGetTypeID(number) != ffi::CFNumberGetTypeID()
                        || ffi::CFNumberGetValue(number, CF_NUMBER_SINT64, (&raw mut n).cast()) == 0
                    {
                        return None;
                    }
                    Some(n)
                }
                None => None,
            };
            Selection::new(indices.location, indices.length, count)
        }
    }

    // A second caret can be added without changing the primary range or
    // character count. Use the same proof for typing, paste and explicit Copy.
    fn single_selection(range: Ref, count: Option<Ref>, ranges: Option<Ref>) -> Option<Selection> {
        let primary = selection(range, count)?;
        if let Some(ranges) = ranges {
            // SAFETY: the caller holds the backing attribute array throughout.
            unsafe {
                if ranges.is_null()
                    || ffi::CFGetTypeID(ranges) != ffi::CFArrayGetTypeID()
                    || ffi::CFArrayGetCount(ranges) != 1
                {
                    return None;
                }
                let only = ffi::CFArrayGetValueAtIndex(ranges, 0);
                if only.is_null() || selection(only, count)? != primary {
                    return None;
                }
            }
        }
        Some(primary)
    }

    impl Field {
        pub(crate) fn read(
            pid: i32,
            first: bool,
            window_rect: Option<crate::RectPx>,
            check: &impl Fn() -> Result<(), crate::PlatformError>,
        ) -> Result<Self, crate::PlatformError> {
            check()?;
            let field = Self::snapshot(pid, first, window_rect, &|| check().is_ok());
            check()?;
            field.ok_or(crate::PlatformError::TextFocusUnavailable)
        }

        fn snapshot(
            pid: i32,
            first: bool,
            window_rect: Option<crate::RectPx>,
            active: &impl Fn() -> bool,
        ) -> Option<Self> {
            if pid <= 0 || !unsafe { ffi::AXIsProcessTrusted() } {
                return None;
            }
            let app = unsafe { ffi::AXUIElementCreateApplication(pid) };
            if app.is_null() {
                return None;
            }
            let app = Owned(app);
            if unsafe { ffi::AXUIElementSetMessagingTimeout(app.0, AX_TIMEOUT) } != 0 {
                return None;
            }
            let window = focus_attribute(app.0, "AXFocusedWindow")??;
            if !owned_by(window.0, pid) {
                return None;
            }
            if let Some(rect) = window_rect
                && (unsafe { ffi::AXUIElementSetMessagingTimeout(window.0, AX_TIMEOUT) } != 0
                    || attributes(window.0, &["AXPosition", "AXSize"])?
                        .bounds(0, 1)
                        .ok()??
                        != rect)
            {
                return None;
            }
            let input = match focus_attribute(app.0, "AXFocusedUIElement")? {
                Some(field) => field,
                None => unsafe { crate::window_scan::focused_web_input(pid, window.0, active) }?,
            };
            let field = input.0;
            if !owned_by(field, pid)
                || unsafe { ffi::AXUIElementSetMessagingTimeout(field, AX_TIMEOUT) } != 0
            {
                return None;
            }
            // Only ask whether replacement is supported. Never copy or set the selection's text.
            let selected = key("AXSelectedText").ok()?;
            let mut writable = 0;
            if unsafe { ffi::AXUIElementIsAttributeSettable(field, selected.0, &raw mut writable) }
                != 0
                || writable == 0
                || (first && !Self::can_confirm_range(field))
                || !active()
            {
                return None;
            }
            let info = attributes(
                field,
                &[
                    "AXRole",
                    "AXSubrole",
                    "AXWindow",
                    "AXFocused",
                    "AXEnabled",
                    "AXTitle",
                    "AXDescription",
                    "AXHelp",
                    "AXPlaceholderValue",
                    "AXSelectedTextRange",
                    "AXNumberOfCharacters",
                    "AXPosition",
                    "AXSize",
                    "AXSelectedTextRanges",
                ],
            )?;
            let role = info.string(0).ok()??;
            let subrole = info
                .string(1)
                .ok()?
                .unwrap_or_default()
                .to_ascii_lowercase();
            let parent = info.checked(2).ok()??;
            if !matches!(
                role.as_str(),
                "AXTextField" | "AXSearchField" | "AXTextArea" | "AXComboBox"
            ) || subrole.contains("secure")
                || subrole.contains("password")
                || !owned_by(parent, pid)
                || unsafe { ffi::CFEqual(window.0, parent) } == 0
                || info.boolean(3).ok()? != Some(true)
                || info.boolean(4).ok()? == Some(false)
            {
                return None;
            }
            let fields = [
                info.string(5).ok()?,
                info.string(6).ok()?,
                info.string(7).ok()?,
                info.string(8).ok()?,
            ];
            let [title, description, help, placeholder] = fields.each_ref().map(|s| s.as_deref());
            let (label, protected, sentinel) = MacOsBackend::classify_ax_node_attributes(
                &role,
                title,
                description,
                help,
                placeholder,
                None,
            )?;
            if protected || sentinel || label.starts_with("[REDACTED_") {
                return None;
            }
            let selection = single_selection(
                info.checked(9).ok()??,
                info.checked(10).ok()?,
                info.checked(13).ok()?,
            )?;
            Some(Self {
                input,
                window,
                selection,
                metadata: MacOsBackend::build_ax_native_metadata_suffix(
                    &role,
                    title,
                    description,
                    help,
                    placeholder,
                    None,
                ),
                role,
                label,
                bounds: info.bounds(11, 12).ok()?,
            })
        }

        fn element(&self) -> Ref {
            self.input.0
        }

        pub(crate) fn matches_expected(&self, expected: &crate::AxElement) -> bool {
            let role = expected.role.to_ascii_lowercase();
            expected.is_enabled
                && !expected.is_password
                && expected.is_text_control()
                && role
                    .strip_prefix("ax")
                    .unwrap_or(&role)
                    .eq_ignore_ascii_case(self.role.trim_start_matches("AX"))
                && self.label == expected.label
                && super::same_recipients(&expected.native_hash, &self.metadata)
                && self.bounds.is_some_and(|rect| {
                    let target = expected.rect_px;
                    target.width > 0
                        && target.height > 0
                        && rect.x.abs_diff(target.x) <= 6
                        && rect.y.abs_diff(target.y) <= 6
                        && rect.width.abs_diff(target.width) <= 6
                        && rect.height.abs_diff(target.height) <= 6
                })
        }

        // Decline before sending if this control cannot confirm a narrow edit.
        fn can_confirm_range(field: Ref) -> bool {
            let Ok(name) = key("AXStringForRange") else {
                return false;
            };
            let mut list = std::ptr::null();
            unsafe {
                let status = ffi::AXUIElementCopyParameterizedAttributeNames(field, &raw mut list);
                if list.is_null() {
                    return false;
                }
                let list = Owned(list);
                if status != 0 || ffi::CFGetTypeID(list.0) != ffi::CFArrayGetTypeID() {
                    return false;
                }
                let len = ffi::CFArrayGetCount(list.0);
                (1..=256).contains(&len)
                    && (0..len).any(|i| {
                        let attr = ffi::CFArrayGetValueAtIndex(list.0, i);
                        !attr.is_null() && ffi::CFEqual(attr, name.0) != 0
                    })
            }
        }

        // Only after selection, count and field identity match. Ask for at
        // most one newly inserted chunk. No conversion to a Rust string,
        // no logs and no read of text either side of the edit.
        fn inserted(&self, start: usize, chunk: &[u16]) -> bool {
            if !(1..=16).contains(&chunk.len()) {
                return false;
            }
            let Ok(name) = key("AXStringForRange") else {
                return false;
            };
            let range = Range {
                location: start as isize,
                length: chunk.len() as isize,
            };
            unsafe {
                let parameter = ffi::AXValueCreate(AX_CF_RANGE, (&raw const range).cast());
                if parameter.is_null() {
                    return false;
                }
                let parameter = Owned(parameter);
                let mut result = std::ptr::null();
                let status = ffi::AXUIElementCopyParameterizedAttributeValue(
                    self.element(),
                    name.0,
                    parameter.0,
                    &raw mut result,
                );
                if result.is_null() {
                    return false;
                }
                let result = Owned(result);
                if status != 0
                    || ffi::CFGetTypeID(result.0) != ffi::CFStringGetTypeID()
                    || ffi::CFStringGetLength(result.0) != range.length
                {
                    return false;
                }
                let expected = ffi::CFStringCreateWithCharacters(
                    std::ptr::null(),
                    chunk.as_ptr(),
                    range.length,
                );
                if expected.is_null() {
                    return false;
                }
                let expected = Owned(expected);
                ffi::CFEqual(result.0, expected.0) != 0
            }
        }

        // Stop on an unexpected change instead of typing another chunk.
        pub(crate) fn confirm_edit(
            &self,
            pid: i32,
            chunk: &[u16],
            fence: Option<&dyn crate::ActuationFence>,
            check: &impl Fn() -> Result<(), crate::PlatformError>,
        ) -> Result<Self, crate::PlatformError> {
            use crate::PlatformError::TextDeliveryUnconfirmed;
            use std::time::{Duration, Instant};
            let start = Instant::now();
            let current = || {
                check()?;
                if start.elapsed() >= Duration::from_millis(100) {
                    return Err(TextDeliveryUnconfirmed);
                }
                Ok(())
            };
            for delay in [0, 2, 4, 8, 12, 16, 16] {
                current()?;
                if delay > 0 {
                    std::thread::sleep(Duration::from_millis(delay));
                }
                if let Some(owner) = fence {
                    owner.check_active()?;
                }
                let next = Self::read(pid, false, None, &current)?;
                if !self.same_control(&next) {
                    break;
                }
                if self.selection.inserting(chunk.len()) == Some(next.selection) {
                    current()?;
                    super::compare_as_owner(fence, &current, || {
                        next.inserted(self.selection.start, chunk)
                    })?;
                    return Ok(next);
                }
                if !self.same_position(&next) {
                    break;
                }
            }
            Err(TextDeliveryUnconfirmed)
        }

        pub(crate) fn same_control(&self, other: &Self) -> bool {
            self.role == other.role
                && self.label == other.label
                && self.metadata == other.metadata
                && unsafe {
                    ffi::CFEqual(self.element(), other.element()) != 0
                        && ffi::CFEqual(self.window.0, other.window.0) != 0
                }
        }

        pub(crate) fn same_position(&self, other: &Self) -> bool {
            self.selection == other.selection
        }
    }

    #[test]
    fn entry_requires_a_single_matching_range_when_reported() {
        // Local AXValue and CFArray objects only. No application or input.
        let caret = |location| {
            let range = Range {
                location,
                length: 0,
            };
            let value = unsafe { ffi::AXValueCreate(AX_CF_RANGE, (&raw const range).cast()) };
            assert!(!value.is_null());
            Owned(value)
        };
        let primary = caret(2);
        let same = caret(2);
        let other = caret(6);
        let malformed = key("not a range").unwrap();
        let reported = |values: &[Ref]| {
            // The array borrows the objects above until the check returns.
            let array = unsafe {
                ffi::CFArrayCreate(
                    std::ptr::null(),
                    values.as_ptr(),
                    values.len() as isize,
                    std::ptr::null(),
                )
            };
            assert!(!array.is_null());
            let array = Owned(array);
            single_selection(primary.0, None, Some(array.0))
        };
        let expected = Selection::new(2, 0, None);
        assert_eq!(single_selection(primary.0, None, None), expected);
        assert_eq!(reported(&[same.0]), expected);
        assert!(reported(&[]).is_none());
        assert!(reported(&[other.0]).is_none());
        assert!(reported(&[same.0, other.0]).is_none());
        assert!(reported(&[malformed.0]).is_none());
        assert!(single_selection(primary.0, None, Some(malformed.0)).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_owner_blocks_range_read_without_a_cancel_epoch_change() {
        use crate::{ActuationFence, PlatformError};
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        struct Owner {
            current: AtomicBool,
            locked: AtomicBool,
        }
        impl ActuationFence for Owner {
            fn check_active(&self) -> Result<(), PlatformError> {
                assert!(!self.locked.load(SeqCst), "recursive ownership check");
                if self.current.load(SeqCst) {
                    Ok(())
                } else {
                    Err(PlatformError::Backend("STALE_WORKER_FENCED".into()))
                }
            }
            fn with_exclusive_lease(
                &self,
                f: &mut dyn FnMut() -> Result<(), PlatformError>,
            ) -> Result<(), PlatformError> {
                self.check_active()?;
                assert!(!self.locked.swap(true, SeqCst));
                let status = f();
                self.locked.store(false, SeqCst);
                status
            }
        }
        for transferred in [false, true] {
            let owner = Owner {
                current: AtomicBool::new(true),
                locked: AtomicBool::new(false),
            };
            let mut sent = false;
            crate::with_lease(Some(&owner), || {
                sent = true;
                Ok(())
            })
            .unwrap();
            assert!(sent);
            owner.current.store(!transferred, SeqCst);
            assert!(owner.check_cancel_fast().is_ok());
            let mut reads = 0;
            let result = compare_as_owner(Some(&owner), &|| owner.check_cancel_fast(), || {
                assert!(owner.locked.load(SeqCst));
                reads += 1;
                true
            });
            if transferred {
                assert_eq!(reads, 0);
                assert_eq!(
                    result,
                    Err(PlatformError::Backend("STALE_WORKER_FENCED".into()))
                );
            } else {
                assert_eq!(reads, 1);
                result.unwrap();
            }
        }
    }

    #[test]
    fn recipient_changes_are_significant_even_behind_the_same_label() {
        let recipient = |help: &str| {
            crate::MacOsBackend::build_ax_native_metadata_suffix(
                "AXTextArea",
                Some("Message"),
                None,
                Some(help),
                None,
                None,
            )
        };
        let before = recipient("To: alice@example.test");
        let changed = recipient("To: bob@example.test");
        assert!(before.contains("#ent="));
        assert!(!same_recipients(&before, &changed));
        assert!(same_recipients(&format!("ax-2-20-30{before}"), &before));
        for tag in ["#multi_recip=1", "#ambig_recip=1"] {
            assert!(!same_recipients(&format!("{before}{tag}"), &before));
        }
    }

    #[test]
    fn clicked_input_needs_one_window_with_the_original_identity() {
        let fake = slipstream_core::platform::FakePlatformBackend::new();
        let state = fake.state.lock();
        let mut field = state.ax_elements[0].clone();
        let window = state.windows[0].clone();
        let owner = crate::BoundProcessIdentity {
            pid: window.owner_pid,
            start_time_ticks: window.start_time_ticks,
            app_name: window.app_name.clone(),
            bundle_or_exe: String::new(),
        };
        field.window_id = window.window_id;
        let check = |rows: &[crate::WindowSummary]| clicked_window(&field, &owner, rows);
        assert_eq!(check(std::slice::from_ref(&window)), Ok(window.rect));
        let mut sibling = window.clone();
        sibling.window_id += 1;
        assert!(check(std::slice::from_ref(&sibling)).is_err());
        assert!(check(&[window.clone(), sibling]).is_err());
        let mut replacement = window;
        replacement.start_time_ticks += 1;
        assert!(check(&[replacement]).is_err());
    }

    #[test]
    fn edit_proof_tracks_insertions_replacements_and_missing_counts() {
        let at = Selection::new(5, 3, Some(12)).unwrap();
        let expected = at.inserting(2);
        assert_eq!(expected, Selection::new(7, 0, Some(11)));
        assert_ne!(expected, Some(at));
        assert_ne!(expected, Selection::new(7, 0, Some(12)));
        assert_ne!(expected, Selection::new(7, 1, Some(11)));
        assert_ne!(expected, Selection::new(7, 0, None));
        assert_eq!(
            Selection::new(2, 0, None).unwrap().inserting(8),
            Selection::new(10, 0, None)
        );
        // Same-length replacement must still move and collapse the selection.
        assert_eq!(at.inserting(3), Selection::new(8, 0, Some(12)));
    }

    #[test]
    fn unusable_or_overflowing_ranges_never_confirm_input() {
        for range in [
            Selection::new(-1, 0, None),
            Selection::new(1, -1, None),
            Selection::new(4, 2, Some(5)),
            Selection::new(0, 0, Some(-1)),
            Selection::new(isize::MAX, 1, None),
            Selection::new(isize::MAX, 0, None).unwrap().inserting(1),
            Selection::new(0, 0, None).unwrap().inserting(0),
            Selection::new(0, 0, Some(isize::MAX as i64))
                .unwrap()
                .inserting(1),
        ] {
            assert!(range.is_none());
        }
    }

    #[test]
    fn keyboard_chunks_preserve_surrogates_and_count_utf16_positions() {
        for pad in 0..50 {
            let text = format!("{}🌊abcd🔭木e\u{301}", "A".repeat(pad));
            let input: Vec<_> = text.encode_utf16().collect();
            let mut all = String::new();
            let mut state = Selection::new(0, 0, Some(0)).unwrap();
            for c in chunks(&input) {
                assert!((1..=16).contains(&c.len()));
                all.push_str(&String::from_utf16(c).unwrap());
                state = state.inserting(c.len()).unwrap();
            }
            assert_eq!(state.count, Some(input.len()));
            assert_eq!(state.start, input.len());
            assert_eq!(all, text);
        }
        assert_eq!(chunks(&[]).count(), 0);
    }
}
