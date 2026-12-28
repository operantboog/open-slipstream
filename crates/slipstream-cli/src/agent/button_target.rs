//! A visible colour is a hint about an actual accessible control, never
//! permission to guess a coordinate or bypass the normal DSL safety checks.
use super::exact_click_control;
use slipstream_core::platform::{VerifiedSquare, verified_point_on_control};
use slipstream_core::{
    AxElement, BoundProcessIdentity, ClickConstraint, DisplayBounds, PlatformBackend,
    PlatformError, RectPx, classify_raw_label_risk_tag, element_has_messaging_submission_risk,
    extract_ax_risk_tag, verified_click_point,
};
use slipstream_ground::button::VisualCue;
use slipstream_macos::{MacOsBackend, WindowFrame};
use std::time::{Duration, Instant};

const UNCLEAR: &str =
    "I couldn't verify the colour and position on one safe, enabled button. Use its label instead.";
const CHANGED: &str = "The button or its window changed during verification. No click was sent.";

fn observation_error(error: PlatformError) -> String {
    // Explain a system stop without exposing arbitrary AX strings, process
    // details, or the contents of a protected window.
    match error {
        PlatformError::SecureInputActive
        | PlatformError::AccessibilityTimeout
        | PlatformError::AccessibilityNotTrusted
        | PlatformError::ScreenCaptureDenied
        | PlatformError::WindowCaptureUnavailable
        | PlatformError::WindowScanLimit
        | PlatformError::ProtectedWindow
        | PlatformError::PhysicalPreemption
        | PlatformError::EmergencyStop => error.to_string(),
        PlatformError::TargetObstructedOrChanged | PlatformError::ProcessIdentityMismatch(_) => {
            CHANGED.to_owned()
        }
        _ => "Slipstream could not read the window controls. No click was sent.".to_owned(),
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Selection {
    index: usize,
    point: (i32, i32),
    square: Option<VerifiedSquare>,
    norm_point: Option<(i32, i32)>,
    window_id: u64,
    window_rect: RectPx,
}

fn square_center(square: RectPx, display: &DisplayBounds) -> Option<(i32, i32)> {
    // norm1000 is relative to the primary display. Round to the nearest
    // representable point, then verify the actual (truncated) click below.
    if !display.is_primary || display.rect.x != 0 || display.rect.y != 0 {
        return None;
    }
    let normalize = |v: i32, size: u32| {
        let size = i64::from(size);
        (0..size)
            .contains(&i64::from(v))
            .then(|| ((i64::from(v) * 1000 + size / 2) / size) as i32)
    };
    let (x, y) = square.center();
    Some((
        normalize(x, display.rect.width)?,
        normalize(y, display.rect.height)?,
    ))
}

fn choose(
    cue: VisualCue,
    captured: &WindowFrame,
    pid: u32,
    elements: &[AxElement],
    display: &DisplayBounds,
) -> Option<Selection> {
    let frame = &captured.frame;
    let buttons = captured.buttons.as_deref()?;
    if pid == 0 || frame.owner_pid != Some(pid) || captured.window_id == 0 {
        return None;
    }
    // Match both complete lists one-to-one. A repeated rectangle in
    // either list cannot stand in for a missing control in the other.
    let is_button = |el: &AxElement| {
        el.role.eq_ignore_ascii_case("button") || el.role.eq_ignore_ascii_case("axbutton")
    };
    let mut remaining = std::collections::HashMap::with_capacity(buttons.len());
    for &(rect, enabled) in buttons {
        if remaining.insert(rect, enabled).is_some() {
            return None;
        }
    }
    for el in elements.iter().filter(|el| is_button(el)) {
        if el.window_id != captured.window_id
            || remaining.remove(&el.rect_px) != Some(el.is_enabled)
        {
            return None;
        }
    }
    if !remaining.is_empty() {
        return None;
    }
    let (selected, square) = match cue {
        VisualCue::Button(color) => (color.unique_button(frame, buttons)?, None),
        VisualCue::Square(color) => {
            let (control, patch) = color.unique_square(frame, buttons)?;
            (
                control,
                Some(VerifiedSquare {
                    bounds: patch,
                    color_key: color as u8,
                }),
            )
        }
    };
    let index = elements
        .iter()
        .position(|e| is_button(e) && e.rect_px == selected)?;
    let candidate = &elements[index];
    if candidate.window_id != captured.window_id
        || classify_raw_label_risk_tag(&candidate.label).is_some()
        || extract_ax_risk_tag(&candidate.native_hash).is_some()
        || element_has_messaging_submission_risk(candidate)
        || exact_click_control(&candidate.label, elements).ok()?? != candidate
    {
        return None;
    }
    let (point, norm_point) = if let Some(patch) = square {
        let norm = square_center(patch.bounds, display)?;
        let (x, y) = verified_point_on_control(candidate, elements, display, norm)?;
        if !patch.bounds.intersects_padded(x, y, -3) {
            return None;
        }
        ((x, y), Some(norm))
    } else {
        (verified_click_point(candidate, elements, display)?, None)
    };
    Some(Selection {
        index,
        point,
        square,
        norm_point,
        window_id: captured.window_id,
        window_rect: frame.captured_window_rect?,
    })
}

// Keep no pixels while rechecking a slow observation. A different control,
// even at the very same coordinates, must stop the turn.
struct Observation {
    post_controls: Option<slipstream_macos::ButtonRefresh>,
    selected: Selection,
    controls: Vec<AxElement>,
    expires: Instant,
}

impl Observation {
    fn should_recheck(&self, now: Instant, started: Instant) -> bool {
        // Leave room for the independent AX refresh and delivery checks.
        // This is a budget to take new readings, never a longer click lease.
        self.expires.saturating_duration_since(now) < Duration::from_millis(100)
            && now.saturating_duration_since(started) < Duration::from_secs(1)
    }

    fn verify_against(&self, previous: &Self) -> Result<(), &'static str> {
        if self.selected == previous.selected && self.controls == previous.controls {
            Ok(())
        } else {
            Err(CHANGED)
        }
    }

    fn pin(
        &self,
        display: &DisplayBounds,
        worker_generation: u64,
    ) -> Result<ClickConstraint, &'static str> {
        if Instant::now() >= self.expires {
            return Err(CHANGED);
        }
        Ok(ClickConstraint {
            worker_generation,
            window_id: self.selected.window_id,
            window_rect: self.selected.window_rect,
            point: self.selected.point,
            square: self.selected.square,
            display: display.clone(),
            expires: self.expires,
        })
    }
}

fn verify_pair(
    cue: VisualCue,
    pair: &[WindowFrame; 2],
    pid: u32,
    controls: Vec<AxElement>,
    display: &DisplayBounds,
) -> Result<Observation, &'static str> {
    let [first, second] = pair;
    let original = choose(cue, first, pid, &controls, display).ok_or(UNCLEAR)?;
    let fresh = choose(cue, second, pid, &controls, display).ok_or(UNCLEAR)?;
    if original != fresh || first.started >= second.started {
        return Err(CHANGED);
    }
    Ok(Observation {
        post_controls: None,
        selected: fresh,
        controls,
        // Start at the second image request, before it crosses WindowServer.
        expires: second.started + Duration::from_millis(300),
    })
}

pub(super) struct VerifiedButton {
    pub controls: Vec<AxElement>,
    pub index: usize,
    pub norm_point: Option<(i32, i32)>,
    pub rechecked: bool,
    pub post_controls: Option<slipstream_macos::ButtonRefresh>,
}

pub(super) async fn resolve(
    mac: &MacOsBackend,
    target: &BoundProcessIdentity,
    cue: VisualCue,
    fence: &dyn slipstream_core::ActuationFence,
    check_active: impl Fn() -> Result<(), String> + Sync,
) -> Result<VerifiedButton, String> {
    let guard = fence.click_constraint().ok_or(UNCLEAR)?;
    let generation = mac.ax_worker_generation();
    let display = mac.primary_display();
    let observe = async |initial: bool| {
        check_active()?;
        let active = || check_active().is_ok();
        // The worker serializes the AX calls but can read control metadata
        // while ScreenCaptureKit is obtaining the first image.
        let (pair, controls) = tokio::join!(
            biased;
            mac.capture_button_pair(target, &active, initial),
            async {
                if initial {
                    mac.initial_button_controls(target, &active).await
                } else {
                    mac.snapshot_accessibility(Some(target)).await
                }
            },
        );
        check_active()?;
        let mut pair = pair.map_err(observation_error)?;
        let controls = controls.map_err(observation_error)?;
        // A slow observation can be repeated only after all reads agreed.
        if pair[1]
            .post_controls
            .as_ref()
            .is_some_and(|s| !s.agrees_with(&controls))
        {
            return Err(CHANGED.into());
        }
        let mut observation = verify_pair(cue, &pair, target.pid, controls, &display)?;
        observation.post_controls = pair[1].post_controls.take();
        if mac.ax_worker_generation() != generation || mac.primary_display() != display {
            return Err::<Observation, String>(CHANGED.into());
        }
        Ok(observation)
    };

    let started = Instant::now();
    let mut observation = observe(true).await?;
    let rechecked = observation.should_recheck(Instant::now(), started);
    if rechecked {
        // At most one new pair, only after *successful*, agreeing reads.
        // Never retry a refusal, changed target, permission failure or action.
        let fresh = observe(false).await?;
        fresh.verify_against(&observation)?;
        observation = fresh;
    }
    check_active()?;
    guard
        .set(observation.pin(&display, generation)?)
        .map_err(|_| CHANGED)?;
    Ok(VerifiedButton {
        post_controls: observation.post_controls,
        controls: observation.controls,
        index: observation.selected.index,
        norm_point: observation.selected.norm_point,
        rechecked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use slipstream_core::CapturedFrame;
    use slipstream_ground::button::ButtonColor;

    const GREEN: VisualCue = VisualCue::Button(ButtonColor::Green);

    const WINDOW: RectPx = RectPx {
        x: 80,
        y: 200,
        width: 200,
        height: 80,
    };
    const LEFT: RectPx = RectPx {
        x: 90,
        y: 210,
        width: 80,
        height: 40,
    };
    const RIGHT: RectPx = RectPx { x: 190, ..LEFT };
    const SCREEN: DisplayBounds = DisplayBounds {
        id: 1,
        rect: RectPx {
            x: 0,
            y: 0,
            width: 1000,
            height: 1000,
        },
        scale_factor_milli: 1000,
        is_primary: true,
    };

    fn elements() -> [AxElement; 2] {
        [("e1", "Details", LEFT), ("e2", "Preview", RIGHT)].map(|(id, label, rect)| AxElement {
            id: id.into(),
            native_hash: id.into(),
            role: "AXButton".into(),
            label: label.into(),
            norm_center: rect.center(),
            rect_px: rect,
            is_password: false,
            is_enabled: true,
            window_id: 42,
        })
    }

    fn frames(move_color: bool) -> [WindowFrame; 2] {
        let mut pair = [false, move_color].map(|green_on_right| {
            let img = RgbaImage::from_fn(200, 80, |x, _| {
                Rgba(if (x >= 100) == green_on_right {
                    [14, 163, 53, 255]
                } else {
                    [45, 45, 45, 255]
                })
            });
            WindowFrame {
                post_controls: None,
                window_id: 42,
                buttons: Some(vec![(LEFT, true), (RIGHT, true)]),
                started: Instant::now(),
                frame: CapturedFrame {
                    seq: 1,
                    timestamp_ms: 1,
                    width: 200,
                    height: 80,
                    jpeg_or_webp: Vec::new(),
                    raw_rgba: Some(img.into_raw()),
                    owner_pid: Some(73),
                    captured_window_rect: Some(WINDOW),
                    self_overlay_excluded: true,
                },
            }
        });
        pair[0].started = pair[1].started - Duration::from_millis(1);
        pair
    }

    fn check(
        pair: &[WindowFrame; 2],
        controls: &[AxElement],
    ) -> Result<(usize, ClickConstraint), &'static str> {
        let observation = verify_pair(GREEN, pair, 73, controls.to_vec(), &SCREEN)?;
        Ok((observation.selected.index, observation.pin(&SCREEN, 9)?))
    }

    #[test]
    fn system_stops_are_distinct_from_an_unverified_button() {
        assert!(observation_error(PlatformError::SecureInputActive).contains("Secure Input"));
        assert!(observation_error(PlatformError::AccessibilityTimeout).contains("timed out"));
        assert!(observation_error(PlatformError::ScreenCaptureDenied).contains("Screen Recording"));
        assert!(
            observation_error(PlatformError::WindowCaptureUnavailable)
                .contains("could not capture")
        );
        let unavailable = observation_error(PlatformError::Backend("window detail".into()));
        assert!(!unavailable.contains("window detail"));
        assert_ne!(unavailable, UNCLEAR);
        assert_eq!(
            observation_error(PlatformError::TargetObstructedOrChanged),
            CHANGED
        );
    }

    #[test]
    fn literal_label_requires_a_single_unambiguous_action() {
        use super::super::direct_click_label;
        assert_eq!(direct_click_label("Tap \"Details\""), Some("Details"));
        assert_eq!(direct_click_label("CLICK Details"), Some("Details"));
        for prompt in [
            "press enter",
            "click",
            "click \"\"",
            "click Details and Preview",
            "click Details then stop",
            "click Details?",
            "tap Details\nclick Preview",
        ] {
            assert!(direct_click_label(prompt).is_none(), "{prompt}");
        }
        let mut controls = elements();
        assert_eq!(
            exact_click_control("details", &controls).unwrap(),
            Some(&controls[0])
        );
        assert!(exact_click_control("detail", &controls).unwrap().is_none());
        controls[1].is_enabled = false;
        assert!(exact_click_control("Preview", &controls).is_err());
        controls[1].label = "DETAILS".into();
        assert!(exact_click_control("Details", &controls).is_err());
        controls = elements();
        controls[0].window_id = 0;
        assert!(exact_click_control("Details", &controls).is_err());
        controls = elements();
        controls[1].id = "e1".into();
        assert!(exact_click_control("Details", &controls).is_err());
        controls = elements();
        controls[0].id = "e1\nstop".into();
        assert!(exact_click_control("Details", &controls).unwrap().is_none());
    }

    #[test]
    fn refreshing_must_preserve_the_actual_target_for_both_reference_forms() {
        use crate::mission::verify_refreshed_targets;
        for script in ["click @e1\n", "click @\"Details\"\n"] {
            let old = elements();
            let check = |new: &[AxElement]| verify_refreshed_targets(script, &old, new);
            assert!(check(&old).is_ok());
            assert!(check(&old[1..]).is_err());
            let mut fresh = old.clone();
            fresh[0].native_hash.push_str("#risk=submit");
            assert!(check(&fresh).is_err());
            fresh = old.clone();
            fresh[0].window_id += 1;
            assert!(check(&fresh).is_err());
            fresh = old.clone();
            fresh[0].rect_px.x += 1;
            assert!(check(&fresh).is_err());
            fresh = old.clone();
            fresh[1].label = "Details".into();
            assert!(check(&fresh).is_err());
            fresh = old.clone();
            fresh[1].rect_px = LEFT;
            assert!(check(&fresh).is_err());
            assert!(exact_click_control("Details", &fresh).is_err());
        }
    }

    #[test]
    fn square_binds_the_off_center_point_and_not_just_the_owning_button() {
        fn pair_at(offset: u32, side: u32) -> [WindowFrame; 2] {
            let mut pair = frames(false);
            for (item, (x0, size)) in pair.iter_mut().zip([(20, 16), (offset, side)]) {
                let y0 = 28 - size / 2;
                item.frame.raw_rgba = Some(
                    RgbaImage::from_fn(200, 80, |x, y| {
                        Rgba(
                            if (x0..x0 + size).contains(&x) && (y0..y0 + size).contains(&y) {
                                [35, 111, 239, 255]
                            } else {
                                [45, 45, 45, 255]
                            },
                        )
                    })
                    .into_raw(),
                );
            }
            pair
        }
        let cue = VisualCue::Square(ButtonColor::Blue);
        let pair = pair_at(20, 16);
        let verify = |p: &[WindowFrame; 2], els| verify_pair(cue, p, 73, els, &SCREEN);
        let read = verify(&pair, elements().to_vec()).unwrap();
        let pin = read.pin(&SCREEN, 9).unwrap();
        assert_eq!(pin.point, (108, 228));
        assert_ne!(pin.point, LEFT.center());
        assert_eq!(read.selected.norm_point, Some(pin.point));
        assert_eq!(pin.expires, pair[1].started + Duration::from_millis(300));
        // A size change with the very same center must stop the click too.
        for changed in [pair_at(21, 16), pair_at(19, 18)] {
            assert!(matches!(
                verify(&changed, elements().to_vec()),
                Err(CHANGED)
            ));
        }
        let mut blocked = elements();
        blocked[0].label = "Delete".into();
        assert!(verify(&pair, blocked.to_vec()).is_err());
        blocked = elements();
        blocked[0].native_hash.push_str("#risk=submit");
        assert!(verify(&pair, blocked.to_vec()).is_err());
        let mut overlap = elements().to_vec();
        let mut link = overlap[1].clone();
        link.id = "e3".into();
        link.role = "AXLink".into();
        link.label = "Open".into();
        link.rect_px = RectPx {
            x: 104,
            y: 224,
            width: 8,
            height: 8,
        };
        link.norm_center = link.rect_px.center();
        overlap.push(link);
        assert!(verify(&pair, overlap.clone()).is_err());
        // The swatch is away from the button centre. A slider over just
        // the requested point must also stop this visual shortcut.
        let slider = &mut overlap[2];
        slider.role = "AXSlider".into();
        slider.label.clear();
        slider.is_enabled = false;
        assert!(verify(&pair, overlap.clone()).is_err());
        overlap[2].rect_px.x = LEFT.center().0 - 4;
        overlap[2].norm_center = overlap[2].rect_px.center();
        assert!(exact_click_control("Details", &overlap).is_err());
        assert!(check(&frames(false), &overlap).is_err());
        let mut scaled = SCREEN;
        scaled.rect.width = 3840;
        scaled.rect.height = 2160;
        let reading = verify_pair(cue, &pair, 73, elements().to_vec(), &scaled).unwrap();
        assert_eq!(reading.selected.norm_point, Some((28, 106)));
        assert_eq!(reading.pin(&scaled, 9).unwrap().point, (107, 228));
        scaled.rect.width = 64000;
        assert!(verify_pair(cue, &pair, 73, elements().to_vec(), &scaled).is_err());
        scaled.rect.width = 0;
        assert!(verify_pair(cue, &pair, 73, elements().to_vec(), &scaled).is_err());
    }

    #[test]
    fn matching_reads_bind_the_point_window_display_and_original_deadline() {
        let pair = frames(false);
        let (index, pin) = check(&pair, &elements()).unwrap();
        assert_eq!(index, 0);
        assert_eq!(pin.window_id, 42);
        assert_eq!(pin.window_rect, WINDOW);
        assert_eq!(pin.point, LEFT.center());
        assert_eq!(pin.display, SCREEN);
        assert_eq!(pin.expires, pair[1].started + Duration::from_millis(300));
    }

    #[test]
    fn slow_readings_require_new_evidence_for_the_same_control() {
        let pair = frames(false);
        let read = || verify_pair(GREEN, &pair, 73, elements().to_vec(), &SCREEN).unwrap();
        let mut first = read();
        let now = Instant::now();
        assert!(!first.should_recheck(now, now));
        first.expires = now;
        assert!(first.pin(&SCREEN, 9).is_err());
        assert!(first.should_recheck(now, now));
        assert!(!first.should_recheck(now, now - Duration::from_secs(1)));
        let mut fresh = read();
        assert!(fresh.verify_against(&first).is_ok());
        assert!(fresh.pin(&SCREEN, 9).is_ok());
        fresh.selected.index = 1;
        assert_eq!(fresh.verify_against(&first), Err(CHANGED));
        fresh = read();
        fresh.controls[0].label = "Other".into();
        assert_eq!(fresh.verify_against(&first), Err(CHANGED));
    }

    #[test]
    fn identical_control_tree_cannot_conceal_moving_colour_or_stale_frame() {
        assert_eq!(check(&frames(true), &elements()).unwrap_err(), CHANGED);
        let mut pair = frames(false);
        pair[0].started = pair[1].started;
        assert_eq!(check(&pair, &elements()).unwrap_err(), CHANGED);
        pair[0].started -= Duration::from_secs(2);
        pair[1].started -= Duration::from_secs(1);
        assert_eq!(check(&pair, &elements()).unwrap_err(), CHANGED);
    }

    #[test]
    fn both_reads_require_one_known_window_and_complete_button_census() {
        let controls = elements();
        let mut pair = frames(false);
        assert!(check(&pair, &controls[..1]).is_err());
        pair[1].frame.owner_pid = Some(19);
        assert!(check(&pair, &controls).is_err());
        pair[1].frame.owner_pid = Some(73);
        pair[0].window_id = 43;
        assert!(check(&pair, &controls).is_err());
        pair[0].window_id = 42;
        pair[1].buttons.as_mut().unwrap()[1].1 = false;
        assert!(check(&pair, &controls).is_err());
        pair[1].buttons = None;
        assert!(check(&pair, &controls).is_err());
        let mut pair = frames(false);
        for frame in &mut pair {
            frame.buttons = Some(vec![(RIGHT, true), (RIGHT, true)]);
        }
        assert!(check(&pair, &controls).is_err());
        let pair = frames(false);
        let mut other = elements();
        other[1].window_id += 1;
        assert!(check(&pair, &other).is_err());
    }

    #[test]
    fn colour_cannot_override_risk_disabled_protected_or_ambiguous_metadata() {
        let mut pair = frames(false);
        let mut controls = elements();
        controls[0].label = "Delete".into();
        assert!(check(&pair, &controls).is_err());
        controls[0].label = controls[1].label.clone();
        assert!(check(&pair, &controls).is_err());
        controls = elements();
        controls[0].native_hash.push_str("#risk=submit");
        assert!(check(&pair, &controls).is_err());
        controls = elements();
        controls[0].is_password = true;
        assert!(check(&pair, &controls).is_err());
        controls[0].is_password = false;
        controls[0].is_enabled = false;
        for frame in &mut pair {
            frame.buttons.as_mut().unwrap()[0].1 = false;
        }
        assert!(check(&pair, &controls).is_err());
    }
}
