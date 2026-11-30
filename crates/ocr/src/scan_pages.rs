//! Straightening (deskewing) a scanned page by its text lines. No OCR or models; all functions
//! are pure, panic-free and work on plain pixel buffers (`width` x `height`, `channels` bytes per
//! pixel, row-major), so the scanner flow and tests use them directly.
//!
//! **Skew** ([`detect_skew`]): the ink is sheared by each candidate angle and the row-profile score
//! (Σ profile²) peaks when the lines are level. ±5° in 0.5° steps, then ±0.5° around the best in
//! 0.05° steps. Rows and columns over 85 % ink (borders, shadows) are left out. A page is
//! straightened only when the angle is at least 0.2° and beats level by 1 % in score.

const SKEW_RANGE: f32 = 5.0;
/// Pages tilted less than this are left alone.
pub const MIN_SKEW_DEGREES: f32 = 0.2;
const SKEW_GAIN: f64 = 1.01;
const WORK_SIDE: usize = 1000;

/// A page's tilt.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SkewGuess {
    /// The text lines' angle in degrees (positive: they run downhill to the right); the best estimate even when small.
    pub degrees: f32,
    /// Whether the page should be straightened: the angle is at least [`MIN_SKEW_DEGREES`] and clearly beats level.
    pub skewed: bool,
    /// The best angle's score over level's.
    pub gain: f32,
}

/// Gray (Rec. 601 luma) of a pixel buffer; one byte per pixel. 1-channel is copied; 2 is gray + alpha; 3 or 4 are
/// RGB(A).
#[must_use]
pub fn to_gray(pixels: &[u8], channels: usize) -> Vec<u8> {
    match channels {
        0 => Vec::new(),
        1 | 2 => pixels.chunks_exact(channels).map(|p| p[0]).collect(),
        c => pixels.chunks_exact(c).map(|p| ((299 * u32::from(p[0]) + 587 * u32::from(p[1]) + 114 * u32::from(p[2])) / 1000) as u8).collect(),
    }
}

fn valid(len: usize, w: u32, h: u32, channels: usize) -> bool {
    (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(channels)) == Some(len) && w > 0 && h > 0
}

fn percentile(gray: &[u8], p: usize) -> u8 {
    let mut hist = [0usize; 256];
    for &g in gray {
        hist[usize::from(g)] += 1;
    }
    let target = gray.len() * p / 100;
    let mut seen = 0;
    hist.iter()
        .position(|&c| {
            seen += c;
            seen > target
        })
        .unwrap_or(255) as u8
}

/// `gray` averaged over square blocks so the short side is at most `side`; returns the image and the block size.
fn reduce(gray: &[u8], w: usize, h: usize, side: usize) -> (Vec<u8>, usize, usize, usize) {
    let f = w.min(h).div_ceil(side).max(1);
    if f == 1 {
        return (gray.to_vec(), w, h, 1);
    }
    let (sw, sh) = (w / f, h / f);
    let mut out = vec![0u8; sw * sh];
    for (y, row) in out.chunks_exact_mut(sw).enumerate() {
        for (x, o) in row.iter_mut().enumerate() {
            let mut sum = 0u32;
            for yy in y * f..(y + 1) * f {
                let start = yy * w + x * f;
                sum += gray[start..start + f].iter().map(|&v| u32::from(v)).sum::<u32>();
            }
            *o = (sum / (f * f) as u32) as u8;
        }
    }
    (out, sw, sh, f)
}

/// The tilt of the page's text lines (see the module docs).
#[must_use]
pub fn detect_skew(gray: &[u8], width: u32, height: u32) -> SkewGuess {
    if !valid(gray.len(), width, height, 1) || width < 64 || height < 64 {
        return SkewGuess::default();
    }
    let (g, w, h, _) = reduce(gray, width as usize, height as usize, WORK_SIDE);
    let (lo, hi) = (percentile(&g, 1), percentile(&g, 99));
    if hi <= lo.saturating_add(32) {
        return SkewGuess::default();
    }
    let t = (u16::from(lo) + u16::from(hi)) / 2;
    let mut ink: Vec<bool> = g.iter().map(|&v| u16::from(v) < t).collect();
    // Rows and columns that are mostly ink are borders or shadows, not text.
    let rows: Vec<bool> = (0..h).map(|y| ink[y * w..(y + 1) * w].iter().filter(|&&i| i).count() * 20 > w * 17).collect();
    let cols: Vec<bool> = (0..w).map(|x| (0..h).filter(|&y| ink[y * w + x]).count() * 20 > h * 17).collect();
    for (i, v) in ink.iter_mut().enumerate() {
        if rows[i / w] || cols[i % w] {
            *v = false;
        }
    }
    let points: Vec<(f32, f32)> =
        ink.iter().enumerate().filter(|(_, on)| **on).map(|(i, _)| ((i % w) as f32 - w as f32 / 2.0, (i / w) as f32)).collect();
    if points.len() < 200 {
        return SkewGuess::default();
    }
    let pad = (w as f32 / 2.0 * SKEW_RANGE.to_radians().tan()).ceil() as usize + 2;
    let mut profile = vec![0u32; h + 2 * pad + 1];
    let mut score = |deg: f32| -> f64 {
        profile.iter_mut().for_each(|p| *p = 0);
        let slope = deg.to_radians().tan();
        for &(x, y) in &points {
            let r = (y - x * slope).round() as i64 + pad as i64;
            if let Some(p) = usize::try_from(r).ok().and_then(|r| profile.get_mut(r)) {
                *p += 1;
            }
        }
        profile.iter().map(|&p| f64::from(p) * f64::from(p)).sum()
    };
    let level = score(0.0);
    let mut best = (0.0f32, level);
    let mut search = |from: f32, to: f32, step: f32, best: &mut (f32, f64)| {
        let n = ((to - from) / step).round() as i32;
        for i in 0..=n {
            let deg = from + i as f32 * step;
            let s = score(deg);
            if s > best.1 {
                *best = (deg, s);
            }
        }
    };
    search(-SKEW_RANGE, SKEW_RANGE, 0.5, &mut best);
    let centre = best.0;
    search(centre - 0.5, centre + 0.5, 0.05, &mut best);
    let gain = if level > 0.0 { best.1 / level } else { 1.0 };
    let degrees = (best.0 * 100.0).round() / 100.0;
    SkewGuess { degrees, skewed: degrees.abs() >= MIN_SKEW_DEGREES && gain >= SKEW_GAIN, gain: gain as f32 }
}

/// The paper colour: the 90th-percentile level of each channel (alpha opaque).
#[must_use]
pub fn background(pixels: &[u8], channels: usize) -> Vec<u8> {
    (0..channels)
        .map(|c| {
            if channels == 2 && c == 1 || channels == 4 && c == 3 {
                return 255;
            }
            let values: Vec<u8> = pixels.iter().skip(c).step_by(channels.max(1)).copied().collect();
            percentile(&values, 90)
        })
        .collect()
}

/// `pixels` straightened: the content turned by `-degrees` about the centre (undoing a tilt of `degrees`, as
/// [`detect_skew`] reports it), bilinear, same size, uncovered corners filled with `fill` (one value per channel).
#[must_use]
pub fn deskew(pixels: &[u8], width: u32, height: u32, channels: usize, degrees: f32, fill: &[u8]) -> Vec<u8> {
    if !valid(pixels.len(), width, height, channels) || fill.len() != channels || degrees == 0.0 {
        return pixels.to_vec();
    }
    let (w, h, c) = (width as usize, height as usize, channels);
    let phi = f64::from(degrees).to_radians();
    let (cos, sin) = (phi.cos(), phi.sin());
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let mut out = vec![0u8; pixels.len()];
    for y in 0..h {
        for x in 0..w {
            // Where this output pixel's centre was in the scan (the content was tilted by `degrees`).
            let (dx, dy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
            let sx = cos * dx - sin * dy + cx - 0.5;
            let sy = sin * dx + cos * dy + cy - 0.5;
            let dst = (y * w + x) * c;
            if sx < -0.5 || sy < -0.5 || sx > w as f64 - 0.5 || sy > h as f64 - 0.5 {
                out[dst..dst + c].copy_from_slice(fill);
                continue;
            }
            let (x0, y0) = (sx.floor().max(0.0) as usize, sy.floor().max(0.0) as usize);
            let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
            let (fx, fy) = ((sx - x0 as f64).clamp(0.0, 1.0), (sy - y0 as f64).clamp(0.0, 1.0));
            for ch in 0..c {
                let p = |xx: usize, yy: usize| f64::from(pixels[(yy * w + xx) * c + ch]);
                let v = p(x0, y0) * (1.0 - fx) * (1.0 - fy) + p(x1, y0) * fx * (1.0 - fy) + p(x0, y1) * (1.0 - fx) * fy + p(x1, y1) * fx * fy;
                out[dst + ch] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of block "text" lines, `w` x `h`, gray, white paper, lines tilted `degrees` (downhill to the right).
    pub(crate) fn text_page(w: u32, h: u32, degrees: f32, seed: u64) -> Vec<u8> {
        let mut g = vec![245u8; (w * h) as usize];
        let slope = degrees.to_radians().tan();
        let mut seed = seed;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let margin = w / 10;
        let mut base = h / 10 + 14;
        while base < h - h / 10 {
            let mut x = margin;
            while x < w - margin {
                let letters = rnd(6) + 2;
                for _ in 0..letters {
                    let lw = rnd(4) as u32 + 4;
                    let tall = match rnd(6) {
                        0 | 1 => 16,
                        _ => 10,
                    };
                    for dx in 0..lw {
                        let xx = x + dx;
                        let yb = base as f32 + (xx as f32 - w as f32 / 2.0) * slope;
                        for dy in 0..tall {
                            let yy = (yb - dy as f32).round();
                            if (dx < 2 || dy < 2 || dx + 2 >= lw || dy + 2 >= tall.min(10)) && yy >= 0.0 && (yy as u32) < h && xx < w {
                                g[(yy as u32 * w + xx) as usize] = 30;
                            }
                        }
                    }
                    x += lw + 2;
                }
                x += 7;
            }
            base += 24;
        }
        g
    }

    #[test]
    fn skew_is_measured_to_a_tenth_of_a_degree_and_level_pages_are_left_alone() {
        for degrees in [-3.0f32, -1.5, -0.6, 0.4, 1.2, 2.5, 4.0] {
            let page = text_page(700, 900, degrees, 5);
            let guess = detect_skew(&page, 700, 900);
            assert!((guess.degrees - degrees).abs() <= 0.1, "{degrees}°: {guess:?}");
            assert!(guess.skewed, "{degrees}°: {guess:?}");
        }
        let level = detect_skew(&text_page(700, 900, 0.0, 5), 700, 900);
        assert!(!level.skewed && level.degrees.abs() < MIN_SKEW_DEGREES, "{level:?}");
        let tiny = detect_skew(&text_page(700, 900, 0.1, 5), 700, 900);
        assert!(!tiny.skewed, "under the threshold: {tiny:?}");
        assert_eq!(detect_skew(&[255; 100 * 100], 100, 100), SkewGuess::default(), "blank");
        assert_eq!(detect_skew(&[0; 10], 100, 100), SkewGuess::default(), "wrong size");
    }

    #[test]
    fn deskewing_levels_the_lines_and_fills_the_corners() {
        let page = text_page(700, 900, 2.0, 9);
        let guess = detect_skew(&page, 700, 900);
        let fixed = deskew(&page, 700, 900, 1, guess.degrees, &[245]);
        let after = detect_skew(&fixed, 700, 900);
        assert!(after.degrees.abs() < MIN_SKEW_DEGREES && !after.skewed, "{after:?}");
        // The corners were outside the scan: paper, not black.
        assert_eq!(fixed[0], 245);
        assert_eq!(fixed[fixed.len() - 1], 245);
        // RGB with a coloured fill.
        let rgb: Vec<u8> = page.iter().flat_map(|&g| [g, g, g]).collect();
        let out = deskew(&rgb, 700, 900, 3, 2.0, &[250, 240, 230]);
        assert_eq!(&out[..3], &[250, 240, 230]);
        assert_eq!(deskew(&rgb, 700, 900, 3, 0.0, &[0, 0, 0]), rgb, "no tilt, no change");
    }

    #[test]
    fn gray_and_background_of_any_channel_count() {
        assert_eq!(to_gray(&[10, 20, 30, 255, 200, 200, 200, 255], 4), [18, 200]);
        assert_eq!(to_gray(&[7, 255, 9, 255], 2), [7, 9]);
        let rgb: Vec<u8> = (0..100).flat_map(|i| if i < 95 { [250, 240, 230] } else { [0, 0, 0] }).collect();
        assert_eq!(background(&rgb, 3), [250, 240, 230]);
        assert_eq!(background(&[0, 0, 200, 0], 2), [200, 255]);
    }
}
