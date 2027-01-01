//! Covers that are frames of a video rather than album art.
//!
//! YouTube gives a video's picture as a 16:9 frame (`hq720`, `maxresdefault`)
//! or a 4:3 one with black bars above and below (`hqdefault`); a song
//! uploaded with its album art is often that square art between black bars
//! at the sides. [`content`] finds the picture inside such bars, so the art
//! can be cut out of its frame; [`is_frame`] tells a cover that is still
//! wide after that, which is a frame of the video, worth replacing by the
//! real art.

/// How far from square a cover may be and still be album art (scans of
/// booklets, a few pixels cut by an encoder).
pub const SQUARE_SLACK: f32 = 0.1;

/// A channel value at or under this is black (JPEG noise lifts true black
/// a little).
const DARK: u8 = 28;
/// The share of a row's or a column's pixels that must be black for it to
/// be a bar (a logo or a subtitle may cross one).
const BAR_SHARE: f32 = 0.97;
/// Bars thinner than this share of the side are not cut: a dark edge of the
/// art itself.
const MIN_BAR: f32 = 0.04;

/// Whether a picture of `width` × `height` is about square.
pub fn squarish(width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let r = width as f32 / height as f32;
    (1.0 - SQUARE_SLACK..=1.0 / (1.0 - SQUARE_SLACK)).contains(&r)
}

/// Whether a cover of `width` × `height` (after [`content`]) is a frame of a
/// video: 4:3 or wider. A tall picture is a scan of a booklet, not a frame.
pub fn is_frame(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width as f32 >= 1.25 * height as f32
}

/// The picture inside black bars of an RGBA image (`rgba` holds `width` ×
/// `height` pixels, 4 bytes each), as `(x, y, width, height)`; `None` when
/// the image is about square already, has no bars, or is all black. Bars are
/// cut on both sides of an axis only together (a letterbox or a pillarbox),
/// each at least [`MIN_BAR`] of the side.
pub fn content(width: u32, height: u32, rgba: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    if squarish(width, height) {
        return uniform_pillarbox(w, h, rgba);
    }
    let dark = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        rgba[i] <= DARK && rgba[i + 1] <= DARK && rgba[i + 2] <= DARK
    };
    let row_bar = |y: usize| (0..w).filter(|&x| dark(x, y)).count() as f32 >= BAR_SHARE * w as f32;
    let col_bar = |x: usize| (0..h).filter(|&y| dark(x, y)).count() as f32 >= BAR_SHARE * h as f32;
    let top = (0..h).take_while(|&y| row_bar(y)).count();
    if top == h {
        return None;
    }
    let bottom = (0..h).rev().take_while(|&y| row_bar(y)).count();
    let left = (0..w).take_while(|&x| col_bar(x)).count();
    if left == w {
        return None;
    }
    let right = (0..w).rev().take_while(|&x| col_bar(x)).count();
    let min_v = (MIN_BAR * h as f32).ceil() as usize;
    let min_h = (MIN_BAR * w as f32).ceil() as usize;
    let (top, bottom) = if top >= min_v && bottom >= min_v { (top, bottom) } else { (0, 0) };
    let (left, right) = if left >= min_h && right >= min_h { (left, right) } else { (0, 0) };
    if top + bottom + left + right == 0 {
        return uniform_pillarbox(w, h, rgba);
    }
    let (Some(cw), Some(ch)) = (
        w.checked_sub(left.saturating_add(right)),
        h.checked_sub(top.saturating_add(bottom)),
    ) else {
        return None;
    };
    // What is left must still be a picture.
    if cw * 4 < w || ch * 4 < h {
        return None;
    }
    Some((left as u32, top as u32, cw as u32, ch as u32))
}

/// Detects symmetric uniform neutral dark/grey pillarbox sidebars (e.g. a
/// vertical cover padded with `#3c3c3c` bars into a square or 16:9 canvas)
/// that have sharp contrast against the centered artwork.
fn uniform_pillarbox(w: usize, h: usize, rgba: &[u8]) -> Option<(u32, u32, u32, u32)> {
    if w < 16 || h < 16 {
        return None;
    }
    let col_avg = |x: usize| -> [u8; 3] {
        let mut sum = [0u64; 3];
        for y in 0..h {
            let i = (y * w + x) * 4;
            sum[0] += u64::from(rgba[i]);
            sum[1] += u64::from(rgba[i + 1]);
            sum[2] += u64::from(rgba[i + 2]);
        }
        [(sum[0] / h as u64) as u8, (sum[1] / h as u64) as u8, (sum[2] / h as u64) as u8]
    };
    let bg_l = col_avg(0);
    let bg_r = col_avg(w - 1);
    let max_diff = |a: [u8; 3], b: [u8; 3]| {
        a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]))
    };
    // Both sidebars must share one uniform neutral dark/mid-dark shade (<= 96).
    if max_diff(bg_l, bg_r) > 12 {
        return None;
    }
    let bg = [
        ((u16::from(bg_l[0]) + u16::from(bg_r[0])) / 2) as u8,
        ((u16::from(bg_l[1]) + u16::from(bg_r[1])) / 2) as u8,
        ((u16::from(bg_l[2]) + u16::from(bg_r[2])) / 2) as u8,
    ];
    let hi = bg[0].max(bg[1]).max(bg[2]);
    let lo = bg[0].min(bg[1]).min(bg[2]);
    if hi > 96 || hi - lo > 14 {
        return None;
    }
    let matches_bg = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        rgba[i].abs_diff(bg[0]) <= 14 && rgba[i + 1].abs_diff(bg[1]) <= 14 && rgba[i + 2].abs_diff(bg[2]) <= 14
    };
    let col_bar = |x: usize| (0..h).filter(|&y| matches_bg(x, y)).count() as f32 >= BAR_SHARE * h as f32;
    let left = (0..w).take_while(|&x| col_bar(x)).count();
    if left == w {
        return None;
    }
    let right = (0..w).rev().take_while(|&x| col_bar(x)).count();
    let min_bar = (0.12 * w as f32).ceil() as usize;
    let max_asym = (0.08 * w as f32).ceil() as usize;
    if left < min_bar || right < min_bar || left.abs_diff(right) > max_asym {
        return None;
    }
    let cw = w.saturating_sub(left + right);
    if cw * 4 < w {
        return None;
    }
    // Require clear contrast on the artwork edges right inside the bars so
    // genuinely dark-edged album covers are never falsely cropped.
    let inner_l = col_avg(left.min(w - 1));
    let inner_r = col_avg((w - right).saturating_sub(1));
    if max_diff(inner_l, bg) < 40 && max_diff(inner_r, bg) < 40 {
        return None;
    }
    Some((left as u32, 0, cw as u32, h as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w` × `h` black image with a grey picture at `(x, y, pw, ph)`.
    fn framed(w: u32, h: u32, (x, y, pw, ph): (u32, u32, u32, u32)) -> Vec<u8> {
        let mut out = vec![0u8; (w * h * 4) as usize];
        for py in 0..h {
            for px in 0..w {
                let i = ((py * w + px) * 4) as usize;
                let inside = px >= x && px < x + pw && py >= y && py < y + ph;
                let v = if inside { 120 + ((px + py) % 60) as u8 } else { (px % 7) as u8 };
                out[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        out
    }

    #[test]
    fn square_art_comes_out_of_a_pillarbox() {
        let img = framed(1280, 720, (280, 0, 720, 720));
        assert_eq!(content(1280, 720, &img), Some((280, 0, 720, 720)));
        assert!(!is_frame(720, 720));
    }

    #[test]
    fn a_letterboxed_thumbnail_loses_its_bars() {
        // hqdefault: 480 × 360 with a 16:9 picture.
        let img = framed(480, 360, (0, 45, 480, 270));
        let (_, _, w, h) = content(480, 360, &img).unwrap();
        assert_eq!((w, h), (480, 270));
        assert!(is_frame(w, h), "a frame of the video still");
    }

    #[test]
    fn covers_without_bars_stay() {
        // Square art is never cut, even with a dark border of its own.
        let img = framed(600, 600, (40, 40, 520, 520));
        assert_eq!(content(600, 600, &img), None);
        // A plain frame, a dark edge on one side only, an all-black frame.
        assert_eq!(content(1280, 720, &framed(1280, 720, (0, 0, 1280, 720))), None);
        assert_eq!(content(1280, 720, &framed(1280, 720, (100, 0, 1180, 720))), None);
        assert_eq!(content(1280, 720, &vec![0u8; 1280 * 720 * 4]), None);
        assert!(is_frame(1280, 720));
        assert!(is_frame(853, 480));
        assert!(is_frame(480, 360));
        assert!(!is_frame(604, 600));
        assert!(!is_frame(604, 800), "a booklet's scan");
        assert!(!is_frame(0, 0));
    }

    #[test]
    fn square_vertical_art_with_grey_pillarboxes_is_cropped() {
        let (w, h) = (400u32, 400u32);
        let mut out = vec![0u8; (w * h * 4) as usize];
        for py in 0..h {
            for px in 0..w {
                let i = ((py * w + px) * 4) as usize;
                let inside = (90..310).contains(&px);
                let v = if inside { 245u8 } else { 60u8 };
                out[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        assert_eq!(content(w, h, &out), Some((90, 0, 220, 400)));
    }

    #[test]
    fn thin_bright_strip_in_dark_frame_does_not_underflow() {
        let (w, h) = (1280u32, 720u32);
        let mut out = vec![0u8; (w * h * 4) as usize];
        // One bright row across a black 16:9 frame: row_bar(360) is false (top < h),
        // while every column is >99% dark (left == w && right == w).
        for px in 0..w {
            let i = ((360 * w + px) * 4) as usize;
            out[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
        assert_eq!(content(w, h, &out), None);
    }
}
