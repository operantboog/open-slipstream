//! Resolve a literal colour cue inside known button bounds. A square may
//! select a position inside a control, never a free-standing window point.
use image::{ImageBuffer, Rgba};
use slipstream_core::{CapturedFrame, RectPx};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ButtonColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VisualCue {
    Button(ButtonColor),
    Square(ButtonColor),
}

impl VisualCue {
    pub fn parse_request(prompt: &str) -> Option<Self> {
        if prompt.contains(['\r', '\n']) {
            return None;
        }
        let text = prompt.trim().trim_end_matches('.').to_ascii_lowercase();
        let words: Vec<_> = text.split_ascii_whitespace().collect();
        let (color, shape) = match words.as_slice() {
            ["click" | "tap", color, shape] | ["click" | "tap", "the", color, shape] => {
                (*color, *shape)
            }
            _ => return None,
        };
        let color = match color {
            "red" => ButtonColor::Red,
            "orange" => ButtonColor::Orange,
            "yellow" => ButtonColor::Yellow,
            "green" => ButtonColor::Green,
            "blue" => ButtonColor::Blue,
            "purple" => ButtonColor::Purple,
            _ => return None,
        };
        match shape {
            "button" => Some(Self::Button(color)),
            "square" => Some(Self::Square(color)),
            _ => None,
        }
    }
}

type RawImage<'a> = ImageBuffer<Rgba<u8>, &'a [u8]>;
const MIN_SQUARE_SIDE: u32 = 12;

// A rounded window can leave transparent corners. Ignore only a uniform
// outer strip narrower than the smallest detectable square and wholly
// outside every button, including disabled controls. Rounding down keeps
// fractional pixels touching any button inside the opacity check.
fn clear_margin(frame: &CapturedFrame, space: RectPx, buttons: &[(RectPx, bool)]) -> Option<u32> {
    let margin = |start: i32, length: u32, origin: i32, extent: u32, pixels: u32| {
        let before = u32::try_from(start.checked_sub(origin)?).ok()?;
        let after = extent.checked_sub(before.checked_add(length)?)?;
        Some((u64::from(before.min(after)) * u64::from(pixels) / u64::from(extent)) as u32)
    };
    let mut clear = MIN_SQUARE_SIDE - 1;
    for &(b, _) in buttons {
        if b.width == 0 || b.height == 0 {
            return None;
        }
        clear = clear
            .min(margin(b.x, b.width, space.x, space.width, frame.width)?)
            .min(margin(b.y, b.height, space.y, space.height, frame.height)?);
    }
    Some(clear)
}

fn local_image(frame: &CapturedFrame) -> Option<(RectPx, RawImage<'_>)> {
    let space = frame.captured_window_rect?;
    if frame.width == 0
        || frame.height == 0
        || space.width == 0
        || space.height == 0
        || !frame.self_overlay_excluded
        || !frame.jpeg_or_webp.is_empty()
    {
        return None;
    }
    let data = frame.raw_rgba.as_deref()?;
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)?
        .checked_mul(4)?;
    if data.len() != expected {
        return None;
    }
    Some((
        space,
        ImageBuffer::from_raw(frame.width, frame.height, data)?,
    ))
}

const MIN_BRIGHTNESS: i16 = 72;
const MIN_SATURATION_PERCENT: i16 = 35;

// A match must satisfy spread * 100 >= brightness * 35 and brightness >= 72.
// First skip opaque groups below the minimum spread. For other full groups,
// keep every lane if any pixel matches or is translucent. Always keep the
// partial group so the caller can check the row in its original order.
fn square_row(row: &[[u8; 4]], color: ButtonColor) -> impl Iterator<Item = (u32, [u8; 4])> + '_ {
    const GROUP: usize = 16;
    const MAX_NEUTRAL: u8 = ((MIN_BRIGHTNESS * MIN_SATURATION_PERCENT - 1) / 100) as u8;
    row.chunks(GROUP)
        .enumerate()
        .filter(move |(_, pixels)| {
            let Some(group) = pixels.first_chunk::<GROUP>() else {
                return true;
            };
            let mut possible = 0u8;
            for &[r, g, b, a] in group {
                let spread = r.max(g).max(b) - r.min(g).min(b);
                possible |= !a | spread.saturating_sub(MAX_NEUTRAL);
            }
            possible != 0 && color.needs_check(group)
        })
        .flat_map(|(index, pixels)| {
            pixels
                .iter()
                .enumerate()
                .map(move |(offset, &pixel)| ((index * GROUP + offset) as u32, pixel))
        })
}

impl ButtonColor {
    // The original hue divides toward zero in sectors centered at 0, 120
    // and 240 degrees. Compare its signed numerator before division. A
    // lower limit of -35, for example, means strictly greater than -36.
    // All products fit in i16, including 255 * 100.
    fn needs_check<const N: usize>(self, pixels: &[[u8; 4]; N]) -> bool {
        // Dispatch the hue once per group so the compiler can evaluate the
        // channels in parallel. Always send nonopaque pixels to the caller.
        #[inline(always)]
        fn any<const N: usize>(
            pixels: &[[u8; 4]; N],
            in_sector: impl Fn(i16, i16, i16, i16, i16) -> bool,
        ) -> bool {
            let mut mask = 0u8;
            for &[r, g, b, a] in pixels {
                let (r, g, b) = (i16::from(r), i16::from(g), i16::from(b));
                let peak = r.max(g).max(b);
                let spread = peak - r.min(g).min(b);
                let hit = (peak >= MIN_BRIGHTNESS)
                    & (spread * 100 >= peak * MIN_SATURATION_PERCENT)
                    & in_sector(r, g, b, peak, spread);
                mask |= !a | u8::from(hit);
            }
            mask != 0
        }
        match self {
            Self::Red => any(pixels, |r, g, b, peak, d| {
                (peak == r) & (60 * (g - b).abs() < 16 * d)
            }),
            Self::Orange => any(pixels, |r, g, b, peak, d| {
                let shift = 60 * (g - b);
                (peak == r) & (shift >= 21 * d) & (shift < 44 * d)
            }),
            // Yellow spans the red and green sectors (48 through 69).
            Self::Yellow => any(pixels, |r, g, b, _, d| {
                (60 * (g - b) >= 48 * d) & (60 * (r - b) >= (120 - 69) * d)
            }),
            Self::Green => any(pixels, |r, g, b, peak, d| {
                let shift = 60 * (b - r);
                (peak == g) & (shift > -36 * d) & (shift < 45 * d)
            }),
            Self::Blue => any(pixels, |r, g, b, peak, d| {
                let shift = 60 * (r - g);
                (peak == b) & (shift > -44 * d) & (shift < 11 * d)
            }),
            // Purple spans the blue and red sectors (260 through 305).
            Self::Purple => any(pixels, |r, g, b, _, d| {
                (60 * (r - g) >= (260 - 240) * d) & (60 * (b - g) >= (360 - 305) * d)
            }),
        }
    }

    fn matches(self, [r, g, b]: [u8; 3]) -> bool {
        self.needs_check(&[[r, g, b, 255]])
    }

    fn coverage(
        self,
        img: &ImageBuffer<Rgba<u8>, &[u8]>,
        space: RectPx,
        button: RectPx,
    ) -> Option<u32> {
        let x = u32::try_from(button.x.checked_sub(space.x)?).ok()?;
        let y = u32::try_from(button.y.checked_sub(space.y)?).ok()?;
        if button.width < 12
            || button.height < 12
            || x.checked_add(button.width)? > space.width
            || y.checked_add(button.height)? > space.height
        {
            return None;
        }
        // Sample a regular interior grid. Map in 64-bit fixed point so
        // subpixel scaling on Retina displays doesn't move the sample out.
        let sample = |start: u32, extent: u32, i: u64, src: u32, dst: u32| {
            let pos = u64::from(start) * 20 + u64::from(extent) * (3 + 2 * i);
            (pos * u64::from(dst) / (20 * u64::from(src))) as u32
        };
        let mut matching = 0;
        for row in 0..8 {
            let py = sample(y, button.height, row, space.height, img.height());
            for col in 0..8 {
                let px = sample(x, button.width, col, space.width, img.width());
                let [r, g, b, alpha] = img.get_pixel_checked(px, py)?.0;
                // A translucent sample depends on the unknown background.
                if alpha != 255 {
                    return None;
                }
                matching += u32::from(self.matches([r, g, b]));
            }
        }
        Some(matching)
    }

    /// Count disabled and risky controls too. A second partially matching
    /// button makes a colour request ambiguous, irrespective of eligibility.
    pub fn unique_button(
        self,
        frame: &CapturedFrame,
        buttons: &[(RectPx, bool)],
    ) -> Option<RectPx> {
        let (space, image) = local_image(frame)?;
        let mut selected = None;
        for &(rect, enabled) in buttons {
            let matches = self.coverage(&image, space, rect)?;
            if matches < 10 {
                continue;
            }
            if matches < 36 || selected.is_some() {
                return None;
            }
            selected = Some((rect, enabled));
        }
        selected
            .filter(|(_, enabled)| *enabled)
            .map(|(rect, _)| rect)
    }

    /// Require one solid, uncut square across the whole window. Bounding all
    /// matching pixels and counting them rejects holes, text and a second
    /// patch (including on an unnamed or disabled control) in one pass.
    /// Return the owning control and the smaller visual target in screen points.
    pub fn unique_square(
        self,
        frame: &CapturedFrame,
        buttons: &[(RectPx, bool)],
    ) -> Option<(RectPx, RectPx)> {
        let (space, image) = local_image(frame)?;
        let clear = clear_margin(frame, space, buttons)?;
        let (mut left, mut top) = image.dimensions();
        let (mut right, mut bottom) = (0, 0);
        let mut count = 0u64;
        let mut fill: Option<[u8; 3]> = None;
        let (pixels, _) = image.as_raw().as_chunks::<4>();
        for (y, row) in pixels.chunks_exact(frame.width as usize).enumerate() {
            let y = y as u32;
            for (x, [r, g, b, a]) in square_row(row, self) {
                let rgb = [r, g, b];
                // Premultiplication can push a visible colour below the
                // brightness threshold. Check opacity before filtering by hue.
                if a != 255 {
                    let edge = x.min(y).min(frame.width - 1 - x).min(frame.height - 1 - y);
                    if edge >= clear || self.matches(rgb) {
                        return None;
                    }
                    continue;
                }
                if !self.matches(rgb) {
                    continue;
                }
                let original = fill.get_or_insert(rgb);
                if original.iter().zip(rgb).any(|(&v, c)| v.abs_diff(c) > 12) {
                    return None;
                }
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
                count += 1;
            }
        }
        if count == 0
            || left == 0
            || top == 0
            || right == frame.width
            || bottom == frame.height
            || (right - left).min(bottom - top) < MIN_SQUARE_SIDE
            || count != u64::from(right - left) * u64::from(bottom - top)
        {
            return None;
        }
        // Round outwards. Every point covered by the source pixels must
        // belong to the same control, even if the window was scaled.
        let span = |lo: u32, hi: u32, pixels: u32, extent: u32, origin: i32| {
            let start = u64::from(lo) * u64::from(extent) / u64::from(pixels);
            let end = (u64::from(hi) * u64::from(extent)).div_ceil(u64::from(pixels));
            let first = origin.checked_add(i32::try_from(start).ok()?)?;
            let last = origin.checked_add(i32::try_from(end).ok()?)?;
            Some((first, last.abs_diff(first)))
        };
        let (x, width) = span(left, right, frame.width, space.width, space.x)?;
        let (y, height) = span(top, bottom, frame.height, space.height, space.y)?;
        let side = width.min(height);
        if side < MIN_SQUARE_SIDE || width.abs_diff(height) > (side / 20).max(1) {
            return None;
        }
        let square = RectPx {
            x,
            y,
            width,
            height,
        };
        let edges = |r: RectPx| {
            let (x, y) = (i64::from(r.x), i64::from(r.y));
            (x, y, x + i64::from(r.width), y + i64::from(r.height))
        };
        let (x0, y0, x1, y1) = edges(square);
        let mut owner = None;
        for &(button, enabled) in buttons {
            let (l, t, r, b) = edges(button);
            if l >= x1 || r <= x0 || t >= y1 || b <= y0 {
                continue;
            }
            if !enabled || owner.is_some() || l > x0 || t > y0 || r < x1 || b < y1 {
                return None;
            }
            owner = Some(button);
        }
        Some((owner?, square))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: RectPx = RectPx {
        x: 110,
        y: 210,
        width: 60,
        height: 40,
    };
    const RIGHT: RectPx = RectPx { x: 190, ..LEFT };

    fn frame(green_left: bool, green_right: bool) -> CapturedFrame {
        let img = image::RgbaImage::from_fn(320, 120, |x, _| {
            let green = if x < 160 { green_left } else { green_right };
            Rgba(if green {
                [18, 151, 73, 255]
            } else {
                [62, 62, 62, 255]
            })
        });
        CapturedFrame {
            seq: 1,
            timestamp_ms: 0,
            width: 320,
            height: 120,
            jpeg_or_webp: Vec::new(),
            raw_rgba: Some(img.into_raw()),
            owner_pid: Some(42),
            self_overlay_excluded: true,
            captured_window_rect: Some(RectPx {
                x: 100,
                y: 200,
                width: 160,
                height: 60,
            }),
        }
    }

    #[test]
    fn solid_square_is_grounded_in_one_control_at_window_scale() {
        let mut sample = frame(false, false);
        let blue = ButtonColor::Blue;
        let paint = |sample: &mut CapturedFrame, x: usize, y: usize, colour: [u8; 4]| {
            let start = 4 * (y * sample.width as usize + x);
            sample.raw_rgba.as_mut().unwrap()[start..start + 4].copy_from_slice(&colour);
        };
        let fill = [24, 137, 237, 255];
        let blank = [62, 62, 62, 255];
        let buttons = [(LEFT, true), (RIGHT, true)];
        let find = |sample: &CapturedFrame| blue.unique_square(sample, &buttons);
        assert_eq!(find(&sample), None);
        for y in 32..72 {
            for x in 192..232 {
                paint(&mut sample, x, y, fill);
            }
        }
        let patch = RectPx {
            x: 196,
            y: 216,
            width: 20,
            height: 20,
        };
        assert_eq!(find(&sample), Some((RIGHT, patch)));
        assert_eq!(ButtonColor::Red.unique_square(&sample, &buttons), None);
        assert_eq!(blue.unique_button(&sample, &buttons), None);
        for controls in [
            vec![],
            vec![(LEFT, true)],
            vec![(RIGHT, false)],
            vec![(RIGHT, true), (patch, false)],
            vec![(RIGHT, true), (RIGHT, true)],
            vec![(RectPx { width: 25, ..RIGHT }, true)],
            vec![(RIGHT, true), (RectPx { x: 208, ..LEFT }, true)],
        ] {
            assert_eq!(blue.unique_square(&sample, &controls), None);
        }
        for (x, y, colour) in [
            (200, 40, blank),
            (200, 40, [24, 137, 237, 254]),
            (222, 39, [55, 111, 245, 255]),
            (50, 38, fill),
        ] {
            let mut bad = sample.clone();
            paint(&mut bad, x, y, colour);
            assert_eq!(find(&bad), None);
        }
        // The OS stores premultiplied RGB. A second blue patch can render
        // blue on grey even though its stored channels look too dark.
        let mut ambiguous = sample.clone();
        for y in 32..72 {
            for x in 40..80 {
                paint(&mut ambiguous, x, y, [15, 38, 63, 64]);
            }
        }
        assert_eq!(find(&ambiguous), None);
        // An unpainted corner outside every control can be cropped. Even
        // a disabled control extending into that strip makes it ineligible.
        let mut rounded = sample.clone();
        paint(&mut rounded, 1, 1, [0; 4]);
        assert_eq!(find(&rounded), Some((RIGHT, patch)));
        let edge = RectPx {
            x: 100,
            y: 200,
            width: 20,
            height: 20,
        };
        assert_eq!(
            blue.unique_square(&rounded, &[(RIGHT, true), (edge, false)]),
            None
        );
        paint(&mut rounded, 11, 31, [0; 4]);
        assert_eq!(find(&rounded), None);
        let mut tinted = sample.clone();
        paint(&mut tinted, 2, 4, [25, 64, 210, 230]);
        assert_eq!(find(&tinted), None);
        sample.self_overlay_excluded = false;
        assert_eq!(find(&sample), None);
        sample.self_overlay_excluded = true;
        sample.raw_rgba.as_mut().unwrap().pop();
        assert_eq!(find(&sample), None);
    }

    #[test]
    fn square_checks_every_lane_and_an_incomplete_last_group() {
        // A spread of 25 is below the saturation floor even at brightness
        // 72. A spread of 26 can already be a valid red.
        let neutral = [72, 47, 47, 255];
        let red = [72, 46, 46, 255];
        let mut sample = frame(false, false);
        sample.width = 67;
        sample.height = 43;
        let owner = RectPx {
            x: -8,
            y: 22,
            width: 67,
            height: 43,
        };
        sample.captured_window_rect = Some(owner);
        sample.raw_rgba = Some(neutral.repeat(67 * 43));
        let paint = |s: &mut CapturedFrame, x: usize, y: usize, rgba: [u8; 4]| {
            s.raw_rgba.as_mut().unwrap().as_chunks_mut::<4>().0[y * 67 + x] = rgba;
        };
        for y in 8..25 {
            for x in 48..65 {
                paint(&mut sample, x, y, red);
            }
        }
        let detect = |f: &CapturedFrame| ButtonColor::Red.unique_square(f, &[(owner, true)]);
        let patch = RectPx {
            x: 40,
            y: 30,
            width: 17,
            height: 17,
        };
        assert_eq!(detect(&sample), Some((owner, patch)));
        for x in 0..67 {
            for extra in [red, [72, 47, 47, 254]] {
                paint(&mut sample, x, 36, extra);
                assert_eq!(detect(&sample), None, "missed a change at column {x}");
                paint(&mut sample, x, 36, neutral);
            }
        }
        assert_eq!(detect(&sample), Some((owner, patch)));
    }

    #[test]
    fn square_rejects_small_clipped_split_and_oblong_patches() {
        let mut sample = frame(false, false);
        let control = sample.captured_window_rect.unwrap();
        for (left, top, w, h) in [
            (0, 1, 40, 40),
            (1, 0, 40, 40),
            (280, 2, 40, 40),
            (2, 80, 40, 40),
            (22, 22, 20, 20),
            (25, 35, 82, 40),
        ] {
            sample.raw_rgba = Some(
                image::RgbaImage::from_fn(320, 120, |x, y| {
                    Rgba(
                        if (left..left + w).contains(&x) && (top..top + h).contains(&y) {
                            [250, 196, 7, 255]
                        } else {
                            [62, 62, 62, 255]
                        },
                    )
                })
                .into_raw(),
            );
            assert_eq!(
                ButtonColor::Yellow.unique_square(&sample, &[(control, true)]),
                None
            );
        }
    }

    #[test]
    fn grammar_is_literal_and_singular() {
        assert_eq!(
            VisualCue::parse_request("Tap the BLUE button."),
            Some(VisualCue::Button(ButtonColor::Blue))
        );
        assert_eq!(
            VisualCue::parse_request("click ORANGE square"),
            Some(VisualCue::Square(ButtonColor::Orange))
        );
        for text in [
            "green button",
            "click green",
            "click green button then buy",
            "click\ngreen button",
            "tap both green buttons",
            "click the green button?",
            "tap the green squares",
            "click a square",
            "click red square then stop",
            "click green square\nclick blue square",
        ] {
            assert!(VisualCue::parse_request(text).is_none());
        }
    }

    #[test]
    fn colours_use_chroma_and_hue() {
        use ButtonColor::*;
        let samples = [
            (Red, [230, 24, 30]),
            (Orange, [250, 139, 20]),
            (Yellow, [250, 225, 20]),
            (Green, [0, 150, 34]),
            (Blue, [0, 110, 240]),
            (Purple, [130, 20, 180]),
        ];
        for (color, pixel) in samples {
            for (other, _) in samples {
                assert_eq!(other.matches(pixel), color == other);
            }
            assert!(!color.matches([233, 232, 231]));
            assert!(!color.matches([4, 32, 6]));
        }
    }

    #[test]
    fn hue_boundaries_preserve_signed_rounding_in_every_lane() {
        use ButtonColor::*;
        // At a spread of 180, three channel steps equal one degree. Check
        // an included pixel and its excluded neighbour at each end.
        let edges = [
            (Red, [240, 60, 107], [240, 60, 108]),
            (Red, [240, 107, 60], [240, 108, 60]),
            (Orange, [240, 123, 60], [240, 122, 60]),
            (Orange, [240, 191, 60], [240, 192, 60]),
            (Yellow, [240, 204, 60], [240, 203, 60]),
            (Yellow, [213, 240, 60], [212, 240, 60]),
            (Green, [167, 240, 60], [168, 240, 60]),
            (Green, [60, 240, 194], [60, 240, 195]),
            (Blue, [60, 191, 240], [60, 192, 240]),
            (Blue, [92, 60, 240], [93, 60, 240]),
            (Purple, [120, 60, 240], [119, 60, 240]),
            (Purple, [240, 60, 225], [240, 60, 224]),
        ];
        for (color, inside, outside) in edges {
            assert!(color.matches(inside));
            assert!(!color.matches(outside));
            for lane in 0..16 {
                let mut row = [[72, 47, 47, 255]; 16];
                row[lane][..3].copy_from_slice(&inside);
                assert_eq!(square_row(&row, color).count(), row.len());
                row[lane][..3].copy_from_slice(&outside);
                assert_eq!(square_row(&row, color).count(), 0);
                row[lane][3] = 254;
                assert_eq!(square_row(&row, color).count(), row.len());
            }
        }
        // A tied maximum lies on the boundary between two hue sectors.
        for (color, [r, g, b]) in [(Yellow, [240, 240, 60]), (Purple, [240, 60, 240])] {
            assert!(color.matches([r, g, b]));
            assert_eq!(square_row(&[[r, g, b, 255]; 16], color).count(), 16);
        }
    }

    #[test]
    fn colour_only_changes_are_observable_without_an_ax_change() {
        let buttons = [(LEFT, true), (RIGHT, true)];
        let green = ButtonColor::Green;
        assert_eq!(
            green.unique_button(&frame(true, false), &buttons),
            Some(LEFT)
        );
        assert_eq!(
            green.unique_button(&frame(false, true), &buttons),
            Some(RIGHT)
        );
        assert_eq!(green.unique_button(&frame(true, true), &buttons), None);
        assert_eq!(green.unique_button(&frame(false, false), &buttons), None);
        assert_eq!(
            green.unique_button(&frame(true, true), &[(LEFT, true), (RIGHT, false)]),
            None
        );
        assert_eq!(
            green.unique_button(&frame(true, false), &[(LEFT, false), (RIGHT, true)]),
            None
        );
        let off_window = RectPx { x: 230, ..RIGHT };
        assert_eq!(
            green.unique_button(&frame(true, false), &[(LEFT, true), (off_window, true)]),
            None
        );
        let mut corrupted = frame(true, false);
        corrupted.raw_rgba.as_mut().unwrap().truncate(4);
        assert_eq!(green.unique_button(&corrupted, &buttons), None);
        let mut translucent = frame(true, false);
        let (pixels, tail) = translucent.raw_rgba.as_mut().unwrap().as_chunks_mut::<4>();
        assert!(tail.is_empty());
        for pixel in pixels {
            pixel[3] = 160;
        }
        assert_eq!(green.unique_button(&translucent, &buttons), None);
        let mut mixed = frame(true, false);
        mixed.jpeg_or_webp.push(1);
        assert_eq!(green.unique_button(&mixed, &buttons), None);
        let mut invalid = frame(true, false);
        invalid.width = u32::MAX;
        invalid.height = u32::MAX;
        assert_eq!(green.unique_button(&invalid, &buttons), None);
    }
}
