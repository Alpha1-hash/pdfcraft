//! Fixing up scanned pages before they become a PDF: trimming the dark scanner border, splitting a two-page book
//! spread at its spine, and straightening (deskewing) each page by its text lines. No OCR or models; all functions
//! are pure, panic-free and work on plain pixel buffers (`width` x `height`, `channels` bytes per pixel,
//! row-major), so the scanner flow and tests use them directly.
//!
//! - **Border** ([`dark_border`]): whole rows and columns at the edges whose mean is under 60 % of the paper level
//!   (the 90th-percentile gray), up to 20 % of the side each: the scanner bed or lid beyond the paper. Past such a
//!   run, the shadow fading into the paper (under 85 %) goes too, by at most 3 % of the side. Edges without a dark
//!   run are never touched.
//! - **Spine** ([`find_spine`]): only a landscape image (width at least 1.05 x height) can be a spread. Per column,
//!   text ink is measured as local contrast (vertical edges: text strokes), which a smooth gutter shadow and blank
//!   paper don't have, so a dark fold reads as empty. The least inked column in the middle 40 % must be nearly empty;
//!   the quiet run around it (both inner margins and the fold) needs text on both sides. Its darkest column (the
//!   fold's shadow) is the split, or its middle when it isn't shaded. Anything else is one page, with the reason.
//! - **Spreads** ([`split_spread`]): border trimmed, then judged on the printed area ([`text_box`]). A book laid
//!   sideways on a portrait flatbed comes out as a portrait scan; its text says so and it is turned first. When the
//!   whole scan can't be judged (e.g. a white lid beyond the book), a spine across the scan is looked for, and the
//!   first page's text says which way to turn.
//! - **Skew** ([`detect_skew`]): the ink is sheared by each candidate angle and the row-profile score (Σ profile²)
//!   peaks when the lines are level. ±5° in 0.5° steps, then ±0.5° around the best in 0.05° steps. Rows and columns
//!   over 85 % ink (borders, shadows) are left out. A page is straightened only when the angle is at least 0.2°
//!   and beats level by 1 % in score.

/// Gray levels: how a scan's lines are measured.
const EDGE: u8 = 24;
const MAX_BORDER: f32 = 0.20;
const BORDER_DARK: f32 = 0.6;
/// Past a dark border, the lid's shadow fading into the paper (rows or columns below this share of the paper's
/// brightness) is trimmed as well, by at most `SHADOW_MAX` of the side.
const SHADOW: f32 = 0.85;
const SHADOW_MAX: f32 = 0.03;
const SPREAD_ASPECT: f32 = 1.05;
/// The spine is looked for between this share of the width and the same from the right (the middle 40 %).
const SPINE_FROM: f32 = 0.30;
/// A gap column has under this share of a text column's ink (above the least inked one).
const SPINE_QUIET: f32 = 0.25;
const SKEW_RANGE: f32 = 5.0;
/// Pages tilted less than this are left alone.
pub const MIN_SKEW_DEGREES: f32 = 0.2;
const SKEW_GAIN: f64 = 1.01;
const WORK_SIDE: usize = 1000;

/// Rows or columns to cut from each side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Border {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Border {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Border::default()
    }
}

/// Where a spread splits, or why it doesn't.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpineGuess {
    /// The column the right page starts at.
    pub split: Option<u32>,
    /// Why there is no split (or how the split was found), for the log.
    pub why: String,
}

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

/// The dark scanner border around the paper (see the module docs). Empty for a wrong-sized buffer.
#[must_use]
pub fn dark_border(gray: &[u8], width: u32, height: u32) -> Border {
    let (w, h) = (width as usize, height as usize);
    if !valid(gray.len(), width, height, 1) || w < 16 || h < 16 {
        return Border::default();
    }
    let dark = f32::from(percentile(gray, 90)) * BORDER_DARK;
    let shade = f32::from(percentile(gray, 90)) * SHADOW;
    let row_mean = |y: usize| gray[y * w..(y + 1) * w].iter().map(|&g| u64::from(g)).sum::<u64>() as f32 / w as f32;
    let col_mean = |x: usize, y0: usize, y1: usize| (y0..y1).map(|y| u64::from(gray[y * w + x])).sum::<u64>() as f32 / (y1 - y0).max(1) as f32;
    // A dark run from the edge, then (only if there was one) its shadow.
    let run = |n: usize, side: usize, mean: &dyn Fn(usize) -> f32| {
        let dark_run = (0..(side as f32 * MAX_BORDER) as usize).take_while(|&i| mean(i) < dark).count();
        if dark_run == 0 || dark_run >= n {
            return dark_run;
        }
        dark_run + (dark_run..n.min(dark_run + (side as f32 * SHADOW_MAX) as usize)).take_while(|&i| mean(i) < shade).count()
    };
    let top = run(h, h, &|i| row_mean(i));
    let bottom = run(h - top, h, &|i| row_mean(h - 1 - i));
    let (y0, y1) = (top, h - bottom);
    let left = run(w, w, &|i| col_mean(i, y0, y1));
    let right = run(w - left, w, &|i| col_mean(w - 1 - i, y0, y1));
    Border { left: left as u32, top: top as u32, right: right as u32, bottom: bottom as u32 }
}

/// `pixels` cut to the rectangle `(x0, y0, x1, y1)`, i.e. `[x0, x1) x [y0, y1)` (clamped to the image). Returns the buffer and its size.
#[must_use]
pub fn crop(pixels: &[u8], width: u32, height: u32, channels: usize, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> (Vec<u8>, u32, u32) {
    if !valid(pixels.len(), width, height, channels) {
        return (pixels.to_vec(), width, height);
    }
    let (x1, y1) = (x1.min(width), y1.min(height));
    let (x0, y0) = (x0.min(x1), y0.min(y1));
    let (nw, nh) = (x1 - x0, y1 - y0);
    let mut out = Vec::with_capacity(nw as usize * nh as usize * channels);
    for y in y0..y1 {
        let start = (y as usize * width as usize + x0 as usize) * channels;
        out.extend_from_slice(&pixels[start..start + nw as usize * channels]);
    }
    (out, nw, nh)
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

/// Where a two-page spread splits (see the module docs). `gray` should already be trimmed of the scanner border and
/// turned so the pages stand side by side ([`split_spread`] does both).
#[must_use]
pub fn find_spine(gray: &[u8], width: u32, height: u32) -> SpineGuess {
    let one = |why: String| SpineGuess { split: None, why };
    if !valid(gray.len(), width, height, 1) || width < 64 || height < 64 {
        return one("too small to be a spread".into());
    }
    if (width as f32) < SPREAD_ASPECT * height as f32 {
        return one(format!("{width} x {height} is not a landscape image, so not a two-page spread"));
    }
    let (g, w, h, f) = reduce(gray, width as usize, height as usize, WORK_SIDE);
    // Text ink per column, as local contrast: vertical edges (up/down steps between neighbouring rows) count text
    // strokes and line ends, while a gutter shadow, which darkens whole columns smoothly from left to right, and
    // blank paper have none. The top and bottom tenth (headers, the lid's edge) are left out.
    let (y0, y1) = (h / 10, h - h / 10);
    let mut activity = vec![0f32; w];
    for y in y0.max(1)..y1 {
        for (x, a) in activity.iter_mut().enumerate() {
            if g[y * w + x].abs_diff(g[(y - 1) * w + x]) > EDGE {
                *a += 1.0;
            }
        }
    }
    let k = (w / 150).max(1);
    let smooth: Vec<f32> = (0..w)
        .map(|x| {
            let (a, b) = (x.saturating_sub(k), (x + k + 1).min(w));
            activity[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect();
    let mut sorted = smooth.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let busy = sorted[sorted.len() * 3 / 4];
    if busy <= 0.0 {
        return one("no text found".into());
    }
    // The least inked column in the middle 40 %, and the quiet run of columns around it (the two inner margins and
    // the fold).
    let (lo, hi) = ((w as f32 * SPINE_FROM) as usize, (w as f32 * (1.0 - SPINE_FROM)) as usize);
    let Some(least) = (lo..hi).min_by(|&a, &b| smooth[a].total_cmp(&smooth[b])) else { return one("too narrow".into()) };
    if smooth[least] > SPINE_QUIET * busy {
        return one(format!("no column without text in the middle 40 % (least ink {:.1} at x {}, text {busy:.1})", smooth[least], least * f));
    }
    let quiet = smooth[least] + SPINE_QUIET * (busy - smooth[least]);
    let start = (0..=least).rev().take_while(|&x| smooth[x] < quiet).last().unwrap_or(least);
    let end = (least..w).take_while(|&x| smooth[x] < quiet).last().unwrap_or(least) + 1;
    let side = w / 4;
    let mean = |a: usize, b: usize| if b > a { smooth[a..b].iter().sum::<f32>() / (b - a) as f32 } else { 0.0 };
    let (left, right) = (mean(start.saturating_sub(side), start), mean(end, (end + side).min(w)));
    if left < 0.5 * busy || right < 0.5 * busy {
        return one(format!(
            "text on only one side of the gap at x {}..{} (ink {left:.1} left, {right:.1} right, text {busy:.1})",
            start * f,
            end * f
        ));
    }
    // The fold: the darkest column of the gap, if the gap is shaded; else its middle.
    let darkness = |x: usize| (y0..y1).map(|y| u32::from(g[y * w + x])).sum::<u32>();
    let (darkest, lightest) = ((start..end).map(darkness).min().unwrap_or(0), (start..end).map(darkness).max().unwrap_or(0));
    let rows = (y1 - y0).max(1) as u32;
    let split = if lightest - darkest > 6 * rows { (start..end).min_by_key(|&x| darkness(x)).unwrap_or(least) } else { (start + end) / 2 };
    let split = ((split * f + f / 2) as u32).clamp(1, width - 1);
    SpineGuess { split: Some(split), why: format!("fold at x {split}, gap {}..{} of {width}", start * f, end * f) }
}

/// A scan made ready to be split: see [`split_spread`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpreadSplit {
    /// The dark scanner border cut off first.
    pub border: Border,
    /// Quarter turns clockwise given to the whole scan (a spread scanned sideways or upside down) before looking for
    /// the spine.
    pub turns: u32,
    /// The orientation check on the whole scan, when one was made.
    pub orientation: Option<crate::OrientationGuess>,
    /// Where it split, or why it didn't.
    pub spine: SpineGuess,
    /// The pages, left then right; one when there is no spine. `(pixels, width, height)`.
    pub pages: Vec<(Vec<u8>, u32, u32)>,
}

/// The printed area: the rows and columns with text strokes (local contrast, not shading), padded by 2 % of the side;
/// the whole image when there is none. `(x0, y0, x1, y1)`.
#[must_use]
pub fn text_box(gray: &[u8], width: u32, height: u32) -> (u32, u32, u32, u32) {
    let (w, h) = (width as usize, height as usize);
    let whole = (0, 0, width, height);
    if !valid(gray.len(), width, height, 1) || w < 16 || h < 16 {
        return whole;
    }
    let (mut rows, mut cols) = (vec![0u32; h], vec![0u32; w]);
    for y in 1..h {
        for x in 1..w {
            let v = gray[y * w + x];
            if v.abs_diff(gray[(y - 1) * w + x]) > EDGE && v.abs_diff(gray[y * w + x - 1]) <= EDGE * 4 {
                rows[y] += 1;
                cols[x] += 1;
            }
        }
    }
    let span = |counts: &[u32]| {
        let mut sorted = counts.to_vec();
        sorted.sort_unstable();
        let floor = (sorted[sorted.len() * 9 / 10] / 20).max(1);
        let first = counts.iter().position(|&c| c >= floor)?;
        let last = counts.iter().rposition(|&c| c >= floor)?;
        let pad = counts.len() / 50;
        Some((first.saturating_sub(pad), (last + 1 + pad).min(counts.len())))
    };
    match (span(&cols), span(&rows)) {
        (Some((x0, x1)), Some((y0, y1))) if x1 > x0 + 16 && y1 > y0 + 16 => (x0 as u32, y0 as u32, x1 as u32, y1 as u32),
        _ => whole,
    }
}

/// An open book scanned as one image, cut into its pages: the dark scanner border is trimmed, the scan is turned so
/// the pages stand side by side, and it is cut at the spine. A book scanned sideways on a portrait flatbed comes out
/// of the scanner as a portrait image with the pages one above the other, so a portrait scan whose text runs
/// sideways is always turned (that's needed to split it). With `turn_upright`, any turn (also 180°) is made first, so
/// the left page comes first. `pixels` has `channels` bytes per pixel.
#[must_use]
pub fn split_spread(pixels: &[u8], width: u32, height: u32, channels: usize, turn_upright: bool) -> SpreadSplit {
    let mut out = SpreadSplit::default();
    if !valid(pixels.len(), width, height, channels) {
        out.spine.why = "not an image".into();
        out.pages.push((pixels.to_vec(), width, height));
        return out;
    }
    let gray = to_gray(pixels, channels);
    out.border = dark_border(&gray, width, height);
    let b = out.border;
    let rect = (b.left, b.top, width - b.right, height - b.bottom);
    let (mut px, mut w, mut h) = crop(pixels, width, height, channels, rect);
    let g = if b.is_empty() { gray } else { crop(&gray, width, height, 1, rect).0 };
    // Orientation and the spine are judged on the printed area, so blank paper or a closed white lid beyond the
    // book doesn't dilute them.
    let (cx0, cy0, cx1, cy1) = text_box(&g, w, h);
    let (cw, ch) = (cx1 - cx0, cy1 - cy0);
    let text = crop(&g, w, h, 1, (cx0, cy0, cx1, cy1)).0;
    drop(g);
    // The scan turned `turns` quarters clockwise, and the spine of its printed area in the scan's new coordinates.
    let spine_after = |turns: u32| {
        let (t, tw, th) = crate::rotate_pixels(&text, cw, ch, 1, turns);
        // Where the printed area's left edge lands once the whole scan is turned.
        let text_x = match turns {
            1 => h - cy1,
            2 => w - cx1,
            3 => cy0,
            _ => cx0,
        };
        let full_w = if turns % 2 == 1 { h } else { w };
        let mut spine = find_spine(&t, tw, th);
        // Two pages side by side: each half of the printed area is taller than wide. (A single page lying sideways
        // would split into two wide strips at a paragraph gap.)
        if let Some(x) = spine.split
            && (x >= th || tw - x >= th)
        {
            spine = SpineGuess { split: None, why: format!("the halves either side of x {x} are wider than tall, so not two pages") };
        }
        if let Some(x) = &mut spine.split {
            *x = (*x + text_x).clamp(1, full_w - 1);
            spine.why = format!("spine at x {x} of {full_w} ({})", spine.why);
        }
        spine
    };
    let portrait = (cw as f32) < SPREAD_ASPECT * ch as f32;
    let mut turns = 0;
    if turn_upright || portrait {
        let guess = crate::detect_orientation_gray(&text, cw, ch);
        if guess.sure && (turn_upright || guess.turns % 2 == 1) {
            turns = guess.turns;
        }
        out.orientation = Some(guess);
    }
    out.spine = spine_after(turns);
    let unclear = out.orientation.as_ref().is_some_and(|g| !g.sure);
    if out.spine.split.is_none() && portrait && unclear {
        // A sideways spread whose orientation couldn't be told as a whole: look for a spine across it, then let its
        // first page say which way up it is.
        let across = spine_after(1);
        if let Some(x) = across.split {
            let (t, tw, th) = crate::rotate_pixels(&text, cw, ch, 1, 1);
            let first = x.saturating_sub(h - cy1).min(tw);
            let left = crate::detect_orientation_gray(&crop(&t, tw, th, 1, (0, 0, first, th)).0, first, th);
            turns = if left.sure && left.turns == 2 { 3 } else { 1 };
            out.spine = if turns == 1 { across } else { spine_after(3) };
            out.spine.why = format!("{}; a sideways spread, turned by its pages' text", out.spine.why);
        }
    }
    if turns != 0 {
        (px, w, h) = crate::rotate_pixels(&px, w, h, channels, turns);
        out.turns = turns;
    }
    finish(out, px, w, h, channels)
}

/// `out` with the pages cut from `px` (`w` x `h`) at its spine.
fn finish(mut out: SpreadSplit, px: Vec<u8>, w: u32, h: u32, channels: usize) -> SpreadSplit {
    match out.spine.split {
        Some(x) => {
            out.pages.push(crop(&px, w, h, channels, (0, 0, x, h)));
            out.pages.push(crop(&px, w, h, channels, (x, 0, w, h)));
        }
        None => out.pages.push((px, w, h)),
    }
    out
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

    /// Two pages side by side with a gutter shadow between them.
    fn spread(left_tilt: f32, shadow: bool) -> (Vec<u8>, u32, u32) {
        let (pw, h) = (600u32, 800u32);
        let (l, r) = (text_page(pw, h, left_tilt, 1), text_page(pw, h, 0.0, 2));
        let w = 2 * pw;
        let mut g = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let v = if x < pw { l[(y * pw + x) as usize] } else { r[(y * pw + x - pw) as usize] };
                // A soft shadow 30 px either side of the fold.
                let d = (x as i64 - pw as i64).unsigned_abs() as u32;
                let shade = if shadow && d < 30 { (30 - d) * 3 } else { 0 };
                g[(y * w + x) as usize] = v.saturating_sub(shade as u8);
            }
        }
        (g, w, h)
    }

    #[test]
    fn a_spread_splits_at_its_spine() {
        for shadow in [true, false] {
            let (g, w, h) = spread(1.5, shadow);
            let guess = find_spine(&g, w, h);
            let x = guess.split.unwrap_or_else(|| panic!("shadow {shadow}: {}", guess.why));
            assert!(x.abs_diff(600) <= 40, "shadow {shadow}: split at {x}");
        }
    }

    #[test]
    fn single_pages_and_unclear_spreads_stay_whole() {
        // Portrait: one page.
        let page = text_page(700, 900, 0.0, 3);
        assert_eq!(find_spine(&page, 700, 900).split, None);
        // Landscape, but one block of text straight across (no gutter).
        let wide = text_page(1400, 800, 0.0, 4);
        let guess = find_spine(&wide, 1400, 800);
        assert_eq!(guess.split, None, "{}", guess.why);
        // Text on the left half only.
        let (mut g, w, h) = spread(0.0, false);
        for y in 0..h {
            for x in w / 2..w {
                g[(y * w + x) as usize] = 245;
            }
        }
        assert_eq!(find_spine(&g, w, h).split, None);
        assert_eq!(find_spine(&[255; 100], 10, 10).split, None);
    }

    #[test]
    fn the_dark_border_is_trimmed_and_paper_is_not() {
        let (pw, ph) = (400u32, 500u32);
        let page = text_page(pw, ph, 0.0, 6);
        // 20 px of black above and to the left, 12 px of dark gray to the right.
        let (w, h) = (pw + 32, ph + 20);
        let mut g = vec![10u8; (w * h) as usize];
        for y in 0..ph {
            for x in 0..pw {
                g[((y + 20) * w + x + 20) as usize] = page[(y * pw + x) as usize];
            }
            for x in pw + 20..w {
                g[((y + 20) * w + x) as usize] = 60;
            }
        }
        let b = dark_border(&g, w, h);
        assert_eq!((b.left, b.top, b.right, b.bottom), (20, 20, 12, 0), "{b:?}");
        assert!(dark_border(&page, pw, ph).is_empty(), "plain paper keeps its edges");
        let (c, cw, ch) = crop(&g, w, h, 1, (b.left, b.top, w - b.right, h - b.bottom));
        assert_eq!((cw, ch), (pw, ph));
        assert!(c == page);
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

/// Synthetic sideways book spreads (see [`crate::synthetic`]): the regression for a portrait
/// scan of a book laid sideways on a flatbed. The spine used to be looked for only in landscape
/// images, so the scan was kept whole, turned upright and deskewed by one page's angle.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // assertions on a found spine
mod synthetic_scans {
    use super::*;
    use crate::synthetic;

    /// Splits in two near the middle, and each page measures `angles` (left, right) and is level once deskewed.
    fn check(name: &str, gray: &[u8], width: u32, height: u32, angles: [f32; 2]) {
        assert!(height > width, "{name}: a portrait scan, as the scanner gives it");
        for turn_upright in [false, true] {
            let spread = split_spread(gray, width, height, 1, turn_upright);
            assert_eq!(spread.pages.len(), 2, "{name}: {:?}", spread.spine);
            assert_eq!(spread.turns % 2, 1, "{name}: turned to landscape");
            let total: u32 = spread.pages.iter().map(|p| p.1).sum();
            let x = spread.spine.split.expect("split");
            assert!((total * 2 / 5..total * 3 / 5).contains(&x), "{name}: spine at {x} of {total}");
            for ((px, pw, ph), want) in spread.pages.iter().zip(angles) {
                assert!(ph > pw, "{name}: a page is portrait ({pw} x {ph})");
                let skew = detect_skew(px, *pw, *ph);
                assert!(skew.skewed && (skew.degrees - want).abs() < 0.3, "{name}: {skew:?}, expected about {want}°");
                let level = deskew(px, *pw, *ph, 1, skew.degrees, &[255]);
                let after = detect_skew(&level, *pw, *ph);
                assert!(after.degrees.abs() < MIN_SKEW_DEGREES, "{name}: after deskew {after:?}");
            }
        }
    }

    #[test]
    fn a_sideways_spread_splits_and_both_pages_are_straightened() {
        let (g, w, h) = synthetic::sideways_book_scan(0.5, -2.0);
        check("0.5 and -2.0", &g, w, h, [0.5, -2.0]);
    }

    #[test]
    fn a_second_sideways_spread_with_other_angles_splits_too() {
        let (g, w, h) = synthetic::sideways_book_scan(1.75, -0.8);
        check("1.75 and -0.8", &g, w, h, [1.75, -0.8]);
    }

    #[test]
    fn a_spread_on_a_white_lid_and_upright_spreads_split_too() {
        let (up, uw, uh) = synthetic::upright_book_scan(0.5, -2.0);
        let (lid, lw, lh) = synthetic::upright_book_scan_on_white_lid(0.5, -2.0, 300);
        for (px, pw, ph) in [(up, uw, uh), (lid, lw, lh)] {
            let spread = split_spread(&px, pw, ph, 1, false);
            assert_eq!((spread.pages.len(), spread.turns), (2, 0), "{pw} x {ph}: {:?}", spread.spine);
        }
        // Sideways on a white lid (the whole scan's orientation may be unclear; the pages say which way up).
        let (side, sw, sh) = synthetic::sideways_book_scan_on_white_lid(0.5, -2.0, 300);
        let spread = split_spread(&side, sw, sh, 1, false);
        assert_eq!(spread.pages.len(), 2, "{:?}", spread.spine);
    }
}
