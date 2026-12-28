// Native NSTextView may lack AXEnabled. Only a confirmed unsupported
// attribute can be replaced by evidence that both edit operations work.
type Check<T> = Result<T, &'static str>;
const UNSUPPORTED: i32 = -25205;

fn candidate(role: &str, subrole: Option<&str>, label: &str, protected: bool) -> bool {
    role == "AXTextArea"
        && subrole.is_none()
        && !protected
        && !label.trim().is_empty()
        && !label.trim_start().starts_with("[REDACTED_")
}

fn owner(pid: u32, status: i32, actual: i32) -> Check<()> {
    if status != 0 || actual <= 0 || actual as u32 != pid {
        return Err("ax_textarea_owner");
    }
    Ok(())
}

fn settable(status: i32, flag: u8) -> Check<bool> {
    match (status, flag) {
        (0, 1) => Ok(true),
        (0, 0) => Ok(false),
        _ => Err("ax_textarea_settable"),
    }
}

enum Output {
    Null,
    Malformed,
    Boolean(bool),
}

fn resolve(
    batch: Check<Option<bool>>,
    individual: impl FnOnce() -> Check<(i32, Output)>,
    writable: impl Fn(&str) -> Check<bool>,
) -> Check<bool> {
    if let Some(value) = batch? {
        return Ok(value);
    }
    match individual()? {
        (0, Output::Boolean(value)) => Ok(value),
        (UNSUPPORTED, Output::Null) => Ok(writable("AXSelectedText")? && writable("AXValue")?),
        _ => Err("ax_textarea_enabled"),
    }
}

#[cfg(target_os = "macos")]
use crate::{
    ffi,
    window_scan::{Attributes, Owned, key},
};

// SAFETY: node must be a live borrowed AX element from this traversal.
// Both batches belong to that same node. No extra read of draft or selection.
#[cfg(target_os = "macos")]
pub(super) unsafe fn enabled(
    node: ffi::AXUIElementRef,
    pid: u32,
    identity: Option<&Attributes>,
    batch: Option<&Attributes>,
    label: &str,
    protected: bool,
    window_id: u64,
) -> Check<bool> {
    if label.is_empty() {
        return Ok(false);
    }
    let values = batch.ok_or("ax_textarea_missing_batch")?;
    let state = values.boolean(6);
    if matches!(state, Ok(None)) {
        if window_id == 0 {
            return Ok(false);
        }
        let pair = identity.ok_or("ax_textarea_missing_role")?;
        let role = pair.string(0)?.ok_or("ax_textarea_missing_role")?;
        if !candidate(&role, pair.string(1)?.as_deref(), label, protected) {
            return Ok(false);
        }
        // Check the already-cached strings strictly, including embedded NULs.
        for index in [0, 1, 2, 3, 8] {
            let _ = values.string(index)?;
        }
        values.bounds(4, 5)?.ok_or("ax_textarea_missing_geometry")?;
        if let Some(children) = values.checked(7)?
            && unsafe { ffi::CFGetTypeID(children) != ffi::CFArrayGetTypeID() }
        {
            return Err("ax_textarea_children");
        }
    }
    resolve(
        state,
        || unsafe {
            if node.is_null()
                || ffi::CFGetTypeID(node) != ffi::AXUIElementGetTypeID()
                || ffi::AXUIElementSetMessagingTimeout(node, 0.012) != 0
            {
                return Err("ax_textarea_unavailable");
            }
            let mut actual = 0;
            let status = ffi::AXUIElementGetPid(node, &raw mut actual);
            owner(pid, status, actual)?;
            let enabled = key("AXEnabled")?;
            let mut out = std::ptr::null();
            let status = ffi::AXUIElementCopyAttributeValue(node, enabled.0, &raw mut out);
            let output = match (!out.is_null()).then_some(out).map(Owned) {
                None => Output::Null,
                Some(v) if ffi::CFGetTypeID(v.0) == ffi::CFBooleanGetTypeID() => {
                    Output::Boolean(ffi::CFBooleanGetValue(v.0) != 0)
                }
                Some(_) => Output::Malformed,
            };
            Ok((status, output))
        },
        |name| unsafe {
            let attr = key(name)?;
            let mut flag = 0;
            let status = ffi::AXUIElementIsAttributeSettable(node, attr.0, &raw mut flag);
            settable(status, flag)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unprotected_ordinary_text_areas() {
        let label = "Entry alpha";
        assert!(candidate("AXTextArea", None, label, false));
        for role in [
            "AXTextField",
            "AXSecureTextField",
            "AXButton",
            "AXSearchField",
            "",
        ] {
            assert!(!candidate(role, None, label, false));
        }
        for subrole in ["AXSecureTextField", "AXUnknown", ""] {
            assert!(!candidate("AXTextArea", Some(subrole), label, false));
        }
        for unsafe_label in ["", " ", "[REDACTED_PASSWORD_FIELD]"] {
            assert!(!candidate("AXTextArea", None, unsafe_label, false));
        }
        assert!(!candidate("AXTextArea", None, label, true));
        for help in [
            "Password",
            "Verification code",
            "Complete the security check",
        ] {
            let (label, protected, _) = crate::MacOsBackend::classify_ax_node_attributes(
                "AXTextArea",
                Some(label),
                None,
                Some(help),
                None,
                None,
            )
            .unwrap();
            assert!(!candidate("AXTextArea", None, &label, protected));
        }
    }

    #[test]
    fn invalid_or_explicit_readings_never_consult_setters() {
        for batch in [
            Err("null_slot"),
            Err("malformed"),
            Ok(Some(false)),
            Ok(Some(true)),
        ] {
            assert_eq!(
                resolve(batch, || panic!(), |_| panic!()),
                batch.map(Option::unwrap)
            );
        }
        let one = |status, output| resolve(Ok(None), || Ok((status, output)), |_| panic!());
        for flag in [false, true] {
            assert_eq!(one(0, Output::Boolean(flag)), Ok(flag));
            assert!(one(UNSUPPORTED, Output::Boolean(flag)).is_err());
        }
        for status in [0, -25212, -25204, -25201] {
            assert!(one(status, Output::Null).is_err());
            assert!(one(status, Output::Malformed).is_err());
        }
        assert!(one(UNSUPPORTED, Output::Malformed).is_err());
        assert!(resolve(Ok(None), || Err("timeout"), |_| panic!()).is_err());
    }

    #[test]
    fn unsupported_requires_both_setters_and_exact_owner() {
        assert_eq!(owner(17, 0, 17), Ok(()));
        for (pid, status, actual) in [(0, 0, 0), (17, -1, 17), (17, 0, 18), (17, 0, -1)] {
            assert!(owner(pid, status, actual).is_err());
        }
        for selection in [0, 1, 2] {
            for value in [0, 1, 2] {
                let answer = resolve(
                    Ok(None),
                    || Ok((UNSUPPORTED, Output::Null)),
                    |attr| {
                        settable(
                            0,
                            match attr {
                                "AXSelectedText" => selection,
                                "AXValue" => value,
                                _ => panic!(),
                            },
                        )
                    },
                );
                assert_eq!(answer == Ok(true), selection == 1 && value == 1);
            }
        }
        for bad in ["AXSelectedText", "AXValue"] {
            assert!(
                resolve(
                    Ok(None),
                    || Ok((UNSUPPORTED, Output::Null)),
                    |attr| { settable(if attr == bad { -25204 } else { 0 }, 1) }
                )
                .is_err()
            );
        }
    }
}
