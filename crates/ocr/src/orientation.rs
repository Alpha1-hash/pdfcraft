//! Which way up a scanned page is: 0, 90, 180 or 270 degrees, from the shape of its text lines alone (no OCR, no
//! models, so it works with recognition off).
//!
//! Method, on a grayscale raster reduced to about 1300 pixels on its short side:
//!
//! 1. **Ink** is everything darker than the midpoint between the 1st and 99th percentile of the gray levels.
//! 2. **Axis.** The page is cut into 16 strips across the candidate line direction (narrow enough that a scan a few
//!    degrees askew still separates its lines) and, in each strip, the share of empty rows between the first and the
//!    last inked row is counted. Upright or upside-down text leaves an empty row between every two lines (about half
//!    the rows); text turned a quarter has letters of several lines in every row, so almost none are empty. The axis
//!    whose rows are emptier wins when its share is at least 0.15 and beats the other by `1.5 x + 0.05`. Strips more
//!    than 30 % ink (photos) are left out.
//! 3. **Up or down.** Within each strip the text lines are the runs of inked rows; a line's core is the rows at least
//!    half as inked as its busiest row (the x-height band). Latin text has more ink above the core (ascenders, capitals,
//!    i-dots) than below it (descenders), so the side with more ink is the top when it has 1.15 x the other's. Lines
//!    over twice the median height, or over 35 % ink (pictures), are left out, as are rows inked across 80 % of the
//!    strip (rules); at least 8 lines must be measured.
//!
//! Anything less clear is "don't know" (`turns: 0, sure: false`), never a guess. Tested on generated A4 pages at
//! 100–300 dpi in six typefaces, skewed up to 3°, on gray paper with speckle and with a photo block: 110 of 113 cases
//! right, 3 left alone, none wrong.

/// The measurements behind a decision, for the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrientationGuess {
    /// Quarter turns clockwise that make the page upright (0 when upright or not known).
    pub turns: u32,
    /// Whether the decision cleared every margin (`false`: `turns` is 0 because it couldn't tell).
    pub sure: bool,
    /// Share of empty rows between lines, reading the page as it is and turned a quarter.
    pub gaps: [f32; 2],
    /// Ink above the line cores over ink below them, on the winning axis (above 1 means "this way up").
    pub ascender_ratio: f32,
    /// Text lines measured.
    pub lines: usize,
}

/// The short side the raster is reduced to (about A4 at 150 dpi).
const WORK_SIDE: u32 = 1300;
const STRIPS: usize = 16;
const PHOTO_STRIP: f32 = 0.30;
const PHOTO_LINE: f32 = 0.35;
const RULE: f32 = 0.80;
const MIN_GAPS: f32 = 0.15;
const UP_MARGIN: f32 = 1.15;
const MIN_LINES: usize = 8;

/// Which way up the page in `gray` (`width` x `height`, one byte per pixel, row-major) is. A buffer of the wrong
/// length, or an image under 32 px on a side, is "don't know".
#[must_use]
pub fn detect_orientation_gray(gray: &[u8], width: u32, height: u32) -> OrientationGuess {
    let (w, h) = (width as usize, height as usize);
    if w < 32 || h < 32 || w.checked_mul(h) != Some(gray.len()) {
        return OrientationGuess::default();
    }
    let (small, sw, sh) = reduce(gray, w, h);
    let Some(ink) = ink_of(&small) else { return OrientationGuess::default() };
    let grid = Grid { ink: &ink, w: sw, h: sh };
    let gaps = [grid.gap_share(false), grid.gap_share(true)];
    let mut guess = OrientationGuess { gaps, ..OrientationGuess::default() };
    let sideways = gaps[1] > gaps[0];
    let (hi, lo) = if sideways { (gaps[1], gaps[0]) } else { (gaps[0], gaps[1]) };
    if hi < MIN_GAPS || hi < lo * 1.5 + 0.05 {
        return guess;
    }
    let (above, below, lines) = grid.ascenders(sideways);
    guess.lines = lines;
    guess.ascender_ratio = if below > 0.0 {
        (above / below) as f32
    } else if above > 0.0 {
        f32::INFINITY
    } else {
        1.0
    };
    if lines < MIN_LINES {
        return guess;
    }
    let up = if above > below * f64::from(UP_MARGIN) {
        true
    } else if below > above * f64::from(UP_MARGIN) {
        false
    } else {
        return guess;
    };
    // Reading turned a quarter, the profile runs along x: tops toward x = 0 are fixed by one clockwise quarter turn.
    guess.turns = match (sideways, up) {
        (false, true) => 0,
        (false, false) => 2,
        (true, true) => 1,
        (true, false) => 3,
    };
    guess.sure = true;
    guess
}

/// `gray` averaged over square blocks so the short side is about [`WORK_SIDE`].
fn reduce(gray: &[u8], w: usize, h: usize) -> (Vec<u8>, usize, usize) {
    let f = (w.min(h) / WORK_SIDE as usize).max(1);
    if f == 1 {
        return (gray.to_vec(), w, h);
    }
    let (sw, sh) = (w / f, h / f);
    let mut out = vec![0u8; sw * sh];
    for (y, row) in out.chunks_exact_mut(sw).enumerate() {
        for (x, o) in row.iter_mut().enumerate() {
            let mut sum = 0u32;
            for yy in y * f..(y + 1) * f {
                let start = yy * w + x * f;
                sum += gray.get(start..start + f).map_or(0, |s| s.iter().map(|&v| u32::from(v)).sum());
            }
            *o = (sum / (f * f) as u32) as u8;
        }
    }
    (out, sw, sh)
}

/// Ink: darker than the midpoint of the 1st and 99th percentile gray levels. `None` for a flat (blank) page.
fn ink_of(gray: &[u8]) -> Option<Vec<bool>> {
    let mut hist = [0usize; 256];
    for &g in gray {
        hist[usize::from(g)] += 1;
    }
    let percentile = |p: usize| {
        let target = gray.len() * p / 100;
        let mut seen = 0;
        hist.iter().position(|&c| {
            seen += c;
            seen > target
        })
    };
    let (lo, hi) = (percentile(1)?, percentile(99)?);
    if hi <= lo + 32 {
        return None;
    }
    let t = (lo + hi) / 2;
    Some(gray.iter().map(|&g| usize::from(g) < t).collect())
}

struct Grid<'a> {
    ink: &'a [bool],
    w: usize,
    h: usize,
}

impl Grid<'_> {
    /// The row profiles of the strips: `turned` reads the page a quarter turn round (profile along x, strips across
    /// y). Each strip's profile counts inked pixels per line position; strips over [`PHOTO_STRIP`] ink are dropped.
    fn strips(&self, turned: bool) -> Vec<(Vec<u32>, usize)> {
        let (along, across) = if turned { (self.w, self.h) } else { (self.h, self.w) };
        let width = (across / STRIPS).max(8);
        let mut out = Vec::new();
        let mut start = 0;
        while start + width / 2 < across {
            let end = (start + width).min(across);
            let mut profile = vec![0u32; along];
            for (i, p) in profile.iter_mut().enumerate() {
                *p = (start..end).filter(|&j| if turned { self.ink[j * self.w + i] } else { self.ink[i * self.w + j] }).count() as u32;
            }
            let inked: u64 = profile.iter().map(|&p| u64::from(p)).sum();
            if (inked as f32) < PHOTO_STRIP * (along * (end - start)) as f32 {
                out.push((profile, end - start));
            }
            start = end;
        }
        out
    }

    /// Share of empty positions between the first and last inked one, over all strips.
    fn gap_share(&self, turned: bool) -> f32 {
        let (mut empty, mut span) = (0usize, 0usize);
        for (p, _) in self.strips(turned) {
            let (Some(first), Some(last)) = (p.iter().position(|&v| v > 0), p.iter().rposition(|&v| v > 0)) else { continue };
            if last > first {
                empty += p[first..=last].iter().filter(|&&v| v == 0).count();
                span += last - first + 1;
            }
        }
        if span == 0 { 0.0 } else { empty as f32 / span as f32 }
    }

    /// Ink above and below the line cores, and the lines measured.
    fn ascenders(&self, turned: bool) -> (f64, f64, usize) {
        let mut strips = self.strips(turned);
        for (p, width) in &mut strips {
            for v in p.iter_mut() {
                if *v as f32 > RULE * *width as f32 {
                    *v = 0;
                }
            }
        }
        let mut heights: Vec<usize> = strips.iter().flat_map(|(p, _)| bands(p)).map(|(s, e)| e - s).filter(|&n| n >= 4).collect();
        if heights.is_empty() {
            return (0.0, 0.0, 0);
        }
        heights.sort_unstable();
        let median = heights[heights.len() / 2];
        let (mut above, mut below, mut lines) = (0.0f64, 0.0f64, 0usize);
        for (p, width) in &strips {
            for (s, e) in bands(p) {
                let line = &p[s..e];
                let ink: u64 = line.iter().map(|&v| u64::from(v)).sum();
                if e - s < 4 || e - s > 2 * median || ink as f32 > PHOTO_LINE * ((e - s) * width) as f32 {
                    continue;
                }
                let busiest = line.iter().copied().max().unwrap_or(0);
                let core = |v: &u32| 2 * *v >= busiest;
                let (Some(c0), Some(c1)) = (line.iter().position(core), line.iter().rposition(core)) else { continue };
                above += line[..c0].iter().map(|&v| f64::from(v)).sum::<f64>();
                below += line[c1 + 1..].iter().map(|&v| f64::from(v)).sum::<f64>();
                lines += 1;
            }
        }
        (above, below, lines)
    }
}

/// The runs of non-zero positions, as `[start, end)`.
fn bands(p: &[u32]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, &v) in p.iter().chain(std::iter::once(&0)).enumerate() {
        match (start, v > 0) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// `pixels` (`width` x `height`, `channels` bytes per pixel, row-major) turned `turns` quarter turns clockwise; returns
/// the new buffer and its width and height. An exact permutation of the pixels.
#[must_use]
pub fn rotate_pixels(pixels: &[u8], width: u32, height: u32, channels: usize, turns: u32) -> (Vec<u8>, u32, u32) {
    let (w, h, c) = (width as usize, height as usize, channels.max(1));
    let turns = turns % 4;
    if turns == 0 || pixels.len() != w * h * c {
        return (pixels.to_vec(), width, height);
    }
    let (nw, nh) = if turns == 2 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; pixels.len()];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match turns {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let (src, dst) = ((y * w + x) * c, (ny * nw + nx) * c);
            out[dst..dst + c].copy_from_slice(&pixels[src..src + c]);
        }
    }
    (out, nw as u32, nh as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic A4-ish page at 100 dpi: `lines` lines of block "letters", x-height 10 px, with ascenders (6 px
    /// above) twice as common as descenders (5 px below), as in Latin text, plus a heading.
    pub(crate) fn text_page() -> (Vec<u8>, u32, u32) {
        let (w, h) = (827u32, 1169u32);
        let mut g = vec![255u8; (w * h) as usize];
        let mut fill = |x0: u32, y0: u32, fw: u32, fh: u32| {
            for y in y0..(y0 + fh).min(h) {
                for x in x0..(x0 + fw).min(w) {
                    g[(y * w + x) as usize] = 20;
                }
            }
        };
        let mut seed = 0x2545_f491_u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for line in 0..40u32 {
            let base = 100 + line * 24;
            let mut x = 80u32;
            while x < 740 {
                let letters = rnd(6) + 2;
                for _ in 0..letters {
                    let lw = rnd(4) as u32 + 4;
                    match rnd(6) {
                        0 | 1 => fill(x, base - 16, 2, 16), // ascender stem
                        2 => fill(x, base - 10, 2, 15),     // descender stem
                        _ => {}
                    }
                    fill(x, base - 10, lw, 2);
                    fill(x, base - 2, lw, 2);
                    fill(x + lw - 2, base - 10, 2, 10);
                    x += lw + 2;
                }
                x += 7;
            }
        }
        (g, w, h)
    }

    #[test]
    fn upright_text_is_left_alone_and_turned_text_is_found() {
        let (g, w, h) = text_page();
        let upright = detect_orientation_gray(&g, w, h);
        assert_eq!((upright.turns, upright.sure), (0, true), "{upright:?}");
        for scanned in 1..4u32 {
            let (r, rw, rh) = rotate_pixels(&g, w, h, 1, scanned);
            let guess = detect_orientation_gray(&r, rw, rh);
            assert_eq!(guess.turns, (4 - scanned) % 4, "scanned turned {scanned}: {guess:?}");
            assert!(guess.sure);
            // Turning it back gives the original page.
            let (back, bw, bh) = rotate_pixels(&r, rw, rh, 1, guess.turns);
            assert_eq!((bw, bh), (w, h));
            assert!(back == g);
        }
    }

    #[test]
    fn blank_tiny_photo_and_broken_inputs_are_dont_know() {
        assert_eq!(detect_orientation_gray(&vec![255; 400 * 500], 400, 500), OrientationGuess::default());
        assert_eq!(detect_orientation_gray(&[0; 31 * 31], 31, 31), OrientationGuess::default());
        assert_eq!(detect_orientation_gray(&[0; 10], 40, 40), OrientationGuess::default());
        // Noise (a photo) has no lines.
        let mut seed = 7u64;
        let noise: Vec<u8> = (0..300 * 400)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                (seed >> 56) as u8
            })
            .collect();
        let guess = detect_orientation_gray(&noise, 300, 400);
        assert_eq!((guess.turns, guess.sure), (0, false), "{guess:?}");
    }

    #[test]
    fn large_scans_are_reduced_first() {
        let (g, w, h) = text_page();
        // The same page at 3x (300 dpi), turned a quarter.
        let mut big = vec![0u8; (w * 3 * h * 3) as usize];
        for y in 0..h * 3 {
            for x in 0..w * 3 {
                big[(y * w * 3 + x) as usize] = g[((y / 3) * w + x / 3) as usize];
            }
        }
        let (r, rw, rh) = rotate_pixels(&big, w * 3, h * 3, 1, 1);
        assert_eq!(detect_orientation_gray(&r, rw, rh).turns, 3);
    }

    #[test]
    fn pixels_rotate_exactly_with_any_channel_count() {
        // 3 x 2 RGB: a b c / d e f.
        let px: Vec<u8> = (0..18).collect();
        let (r, w, h) = rotate_pixels(&px, 3, 2, 3, 1);
        assert_eq!((w, h), (2, 3));
        // Clockwise: first row becomes d a, then e b, then f c.
        assert_eq!(r, [9, 10, 11, 0, 1, 2, 12, 13, 14, 3, 4, 5, 15, 16, 17, 6, 7, 8]);
        let (r2, ..) = rotate_pixels(&px, 3, 2, 3, 2);
        assert_eq!(&r2[..3], &[15, 16, 17]);
        let (r4, w4, h4) = rotate_pixels(&px, 3, 2, 3, 4);
        assert_eq!((r4, w4, h4), (px.clone(), 3, 2));
        // A buffer of the wrong size is handed back unchanged.
        assert_eq!(rotate_pixels(&px[..5], 3, 2, 3, 1).0, &px[..5]);
    }

    /// The generated test set (see the scanner README): `PDFCRAFT_ORIENTATION_PAGES` names a folder of
    /// `*_r<k>.png` pages, each turned k quarter turns clockwise. Never wrong; at most a few left alone.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "needs generated pages"]
    fn generated_pages() {
        let Some(dir) = std::env::var_os("PDFCRAFT_ORIENTATION_PAGES") else { return };
        let (mut right, mut unsure, mut wrong) = (0, 0, Vec::new());
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            let Some(k) = name.rsplit_once("_r").and_then(|(_, r)| r.trim_end_matches(".png").parse::<u32>().ok()) else { continue };
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Ok(img) = craft_image_codecs::decode(&bytes) else { continue };
            let gray = img.convert(craft_image_codecs::ChannelLayout::Gray, craft_image_codecs::SampleType::U8).into_data();
            let guess = detect_orientation_gray(&gray, img.width(), img.height());
            if guess.turns == (4 - k) % 4 && (guess.sure || k == 0) {
                right += 1;
            } else if !guess.sure {
                eprintln!("left alone: {name} {guess:?}");
                unsure += 1;
            } else {
                wrong.push((name, guess));
            }
        }
        eprintln!("right {right}, left alone {unsure}, wrong {}", wrong.len());
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
