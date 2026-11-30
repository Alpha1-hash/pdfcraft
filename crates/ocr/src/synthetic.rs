//! Deterministic synthetic scans for tests: no photographs, no fonts, no third-party text.
//!
//! "Letters" are geometric strokes with a Latin-like mix of ascenders (twice as common) and
//! descenders, so [`crate::detect_orientation_gray`] can tell up from down the same way it does
//! in `orientation` tests. Pages can be tilted, joined as a two-page book with a shaded spine,
//! given a dark scanner-bed border, and turned on their side as a portrait flatbed would
//! deliver them.

use crate::rotate_pixels;

/// White-ish paper the deskew tests also use.
pub const PAPER: u8 = 245;
/// Ink.
const INK: u8 = 30;
/// The flatbed / lid around the paper.
const BED: u8 = 16;

/// A page of block "text" lines, `width` x `height`, gray, paper [`PAPER`], lines tilted `degrees`
/// (downhill to the right). `seed` picks a different layout of letters.
#[must_use]
pub fn text_page(width: u32, height: u32, degrees: f32, seed: u64) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut g = vec![PAPER; w * h];
    let slope = f64::from(degrees).to_radians().tan();
    let mut seed = seed;
    let mut rnd = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let margin = width / 10;
    let mut base = height / 10 + 14;
    while base < height - height / 10 {
        let mut x = margin;
        while x < width - margin {
            let letters = rnd(6) + 2;
            for _ in 0..letters {
                let lw = rnd(4) as u32 + 4;
                // Ascenders twice as common as descenders, as in Latin text (see orientation tests).
                let (above, below) = match rnd(6) {
                    0 | 1 => (16, 0),
                    2 => (10, 5),
                    _ => (10, 0),
                };
                for dx in 0..lw {
                    let xx = x + dx;
                    let yb = f64::from(base) + (f64::from(xx) - f64::from(width) / 2.0) * slope;
                    let put = |g: &mut [u8], yy: i32| {
                        if xx < width && yy >= 0 && (yy as u32) < height {
                            g[(yy as usize) * w + xx as usize] = INK;
                        }
                    };
                    // Top and bottom of the x-height, and the outer stem, so the letter is an outline.
                    for dy in 0..above {
                        if dx < 2 || dy < 2 || dx + 2 >= lw || dy + 2 >= above.min(10) {
                            put(&mut g, (yb - f64::from(dy)).round() as i32);
                        }
                    }
                    for dy in 1..=below {
                        if dx < 2 || dx + 2 >= lw {
                            put(&mut g, (yb + f64::from(dy)).round() as i32);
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

/// Two pages side by side (left tilted `left` degrees, right `right`), with a soft gutter shadow
/// around the fold. Landscape, no scanner bed. Each page is 700 x 900.
#[must_use]
pub fn upright_spread(left: f32, right: f32) -> (Vec<u8>, u32, u32) {
    let (pw, ph) = (700u32, 900u32);
    let (l, r) = (text_page(pw, ph, left, 1), text_page(pw, ph, right, 2));
    let w = 2 * pw;
    let mut g = vec![PAPER; (w * ph) as usize];
    for y in 0..ph {
        for x in 0..w {
            let v = if x < pw { l[(y * pw + x) as usize] } else { r[(y * pw + x - pw) as usize] };
            // A soft shadow 30 px either side of the fold; smooth, so local-contrast ink reads empty.
            let d = (x as i64 - pw as i64).unsigned_abs() as u32;
            let shade = if d < 30 { (30 - d) * 3 } else { 0 };
            g[(y * w + x) as usize] = v.saturating_sub(shade as u8);
        }
    }
    (g, w, ph)
}

/// `gray` (`width` x `height`) on a dark scanner bed, `bed` pixels on every side.
#[must_use]
pub fn on_scanner_bed(gray: &[u8], width: u32, height: u32, bed: u32) -> (Vec<u8>, u32, u32) {
    let (w, h) = (width + 2 * bed, height + 2 * bed);
    let mut out = vec![BED; (w * h) as usize];
    if gray.len() == (width * height) as usize {
        for y in 0..height {
            let dst = ((y + bed) * w + bed) as usize;
            let src = (y * width) as usize;
            out[dst..dst + width as usize].copy_from_slice(&gray[src..src + width as usize]);
        }
    }
    (out, w, h)
}

/// An upright two-page scan on a dark flatbed: pages side by side, shaded spine, scanner-bed border.
#[must_use]
pub fn upright_book_scan(left: f32, right: f32) -> (Vec<u8>, u32, u32) {
    let (g, w, h) = upright_spread(left, right);
    on_scanner_bed(&g, w, h, 32)
}

/// The same book laid sideways on a portrait flatbed: taller than wide, as WIA hands it over.
/// Built by turning [`upright_book_scan`] three quarter turns clockwise.
#[must_use]
pub fn sideways_book_scan(left: f32, right: f32) -> (Vec<u8>, u32, u32) {
    let (g, w, h) = upright_book_scan(left, right);
    rotate_pixels(&g, w, h, 1, 3)
}

/// [`upright_book_scan`] with `extra` rows of light lid / paper below the book.
#[must_use]
pub fn upright_book_scan_on_white_lid(left: f32, right: f32, extra: u32) -> (Vec<u8>, u32, u32) {
    let (g, w, h) = upright_book_scan(left, right);
    let mut out = g;
    out.extend(std::iter::repeat_n(250u8, (w * extra) as usize));
    (out, w, h + extra)
}

/// [`upright_book_scan_on_white_lid`] turned sideways (three quarter turns clockwise).
#[must_use]
pub fn sideways_book_scan_on_white_lid(left: f32, right: f32, extra: u32) -> (Vec<u8>, u32, u32) {
    let (g, w, h) = upright_book_scan_on_white_lid(left, right, extra);
    rotate_pixels(&g, w, h, 1, 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sideways_book_scan_is_portrait_and_wider_once_turned_back() {
        let (g, w, h) = sideways_book_scan(0.5, -2.0);
        assert!(h > w, "portrait as the scanner gives it: {w} x {h}");
        assert_eq!(g.len(), (w * h) as usize);
        let (u, uw, uh) = rotate_pixels(&g, w, h, 1, 1);
        assert!(uw > uh, "landscape after a quarter turn: {uw} x {uh}");
        assert_eq!(u.len(), (uw * uh) as usize);
    }
}
