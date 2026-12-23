// SPDX-License-Identifier: AGPL-3.0-only
//! The notice band: a strip across the top of the screen that says someone is connected, drawn into a plain pixel buffer so the host
//! knows exactly what should be on the screen, and the check that it is. The words are `mestra_host::notice`'s, the same as on Windows;
//! the letters are an 8x8 bitmap font, which has Basic Latin and Latin-1 (anything else shows as `?`).

use crate::frame::Frame;
use font8x8::{UnicodeFonts, BASIC_FONTS, LATIN_FONTS};
use mestra_host::notice::{self, Notice, NoticeMode};
use std::time::Instant;

/// Opaque colours, in the order the frame holds them (blue, green, red, unused).
const BACK: [u8; 4] = [30, 30, 180, 255];
const BUTTON: [u8; 4] = [255, 255, 255, 255];
const TEXT: [u8; 4] = [255, 255, 255, 255];
const BUTTON_TEXT: [u8; 4] = [30, 30, 180, 255];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x) && y >= f64::from(self.y) && x < f64::from(self.x + self.w) && y < f64::from(self.y + self.h)
    }
}

/// A drawn band: its pixels (opaque BGRA) and where its button is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Band {
    pub width: u32,
    pub height: u32,
    pub px: Vec<u8>,
    pub button: Option<Rect>,
}

/// The band's height on a screen this size: three of the notice's own units, never under 36 pixels.
pub fn height_for(screen_w: u32, screen_h: u32) -> u32 {
    ((notice::unit(screen_w as i32, screen_h as i32) * 3.0).ceil() as u32).max(36)
}

fn fill(px: &mut [u8], w: u32, r: Rect, c: [u8; 4]) {
    for y in r.y..r.y + r.h {
        for x in r.x..r.x + r.w {
            let o = (y * w + x) as usize * 4;
            px[o..o + 4].copy_from_slice(&c);
        }
    }
}

fn glyph(ch: char) -> Option<[u8; 8]> {
    let ch = if ch == '\u{2026}' { '.' } else { ch }; // the end of a text that was cut
    BASIC_FONTS.get(ch).or_else(|| LATIN_FONTS.get(ch))
}

/// The band's second line as it stands `now`: it changes about once a minute.
pub fn detail(n: &Notice, now: Instant) -> String {
    let secs = now.saturating_duration_since(n.started).as_secs();
    notice::detail_within(secs, u64::from(n.lasts).saturating_sub(secs), &n.who.note)
}

/// Draws `text` with its top-left at (x, y), each font pixel `scale` pixels; stops at `limit`. Returns where it ended.
fn text(px: &mut [u8], w: u32, h: u32, mut x: u32, y: u32, scale: u32, limit: u32, s: &str, c: [u8; 4]) -> u32 {
    for ch in s.chars() {
        if x + 8 * scale > limit {
            break;
        }
        let glyph = glyph(ch).or_else(|| glyph('?')).unwrap_or([0; 8]);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8u32 {
                if bits >> col & 1 == 1 {
                    let r = Rect { x: x + col * scale, y: y + row as u32 * scale, w: scale, h: scale };
                    if r.x + r.w <= w && r.y + r.h <= h {
                        fill(px, w, r, c);
                    }
                }
            }
        }
        x += 8 * scale;
    }
    x
}

/// Draws the band for `n` as it stands `now`, for a screen `screen_w` by `screen_h`.
pub fn render(screen_w: u32, screen_h: u32, n: &Notice, now: Instant) -> Band {
    let (w, h) = (screen_w, height_for(screen_w, screen_h));
    let mut px = vec![0u8; (w * h) as usize * 4];
    fill(&mut px, w, Rect { x: 0, y: 0, w, h }, BACK);
    // Two lines of text share the height: the scale is what fits, at least 1.
    let scale = (h / 20).max(1);
    let pad = scale * 4;
    let head = notice::headline(n.controlling, &n.who);
    let line2 = detail(n, now);
    let button = (n.mode != NoticeMode::NoticeOnly).then(|| {
        let bw = (notice::END_NOW.len() as u32 + 2) * 8 * scale;
        Rect { x: w.saturating_sub(bw + pad), y: pad, w: bw, h: h.saturating_sub(2 * pad) }
    });
    let limit = button.map_or(w, |b| b.x).saturating_sub(pad);
    text(&mut px, w, h, pad, pad, scale, limit, &head, TEXT);
    text(&mut px, w, h, pad, pad + 10 * scale, scale, limit, &line2, TEXT);
    if let Some(b) = button {
        fill(&mut px, w, b, BUTTON);
        let tx = b.x + 8 * scale;
        let ty = b.y + b.h.saturating_sub(8 * scale) / 2;
        text(&mut px, w, h, tx, ty, scale, b.x + b.w, notice::END_NOW, BUTTON_TEXT);
    }
    Band { width: w, height: h, px, button }
}

/// What the band says once its session has ended and no other is open.
pub fn render_ended(screen_w: u32, _screen_h: u32, h: u32, lines: &[&str; 2]) -> Band {
    let w = screen_w;
    let mut px = vec![0u8; (w * h) as usize * 4];
    fill(&mut px, w, Rect { x: 0, y: 0, w, h }, BACK);
    let scale = (h / 20).max(1);
    let pad = scale * 4;
    text(&mut px, w, h, pad, pad, scale, w, lines[0], TEXT);
    text(&mut px, w, h, pad, pad + 10 * scale, scale, w, lines[1], TEXT);
    Band { width: w, height: h, px, button: None }
}

/// The band's pixel at (x, y) in the order the frame holds them.
fn expected(b: &Band, x: u32, y: u32) -> [u8; 3] {
    let o = (y * b.width + x) as usize * 4;
    [b.px[o + 2], b.px[o + 1], b.px[o]]
}

/// How much of the band the frame shows at `(left, top)`: (points that match, points looked at). It looks at a grid of points, not at
/// all of them: a picture is read many times a second.
pub fn compare(frame: &Frame, band: &Band, left: u32, top: u32) -> (usize, usize) {
    if left + band.width > frame.width || top + band.height > frame.height {
        return (0, 1);
    }
    let (mut ok, mut seen) = (0, 0);
    let step_x = (band.width / 160).max(1);
    let step_y = (band.height / 16).max(1);
    let mut y = 0;
    while y < band.height {
        let mut x = 0;
        while x < band.width {
            let (e, f) = (expected(band, x, y), frame.pixel(left + x, top + y));
            seen += 1;
            if e.iter().zip(f).all(|(a, b)| a.abs_diff(b) <= 10) {
                ok += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    (ok, seen)
}

/// The band is in the picture when nine in ten of the points look as drawn: the words and the clock may be a second older in a
/// picture than in what was just drawn, and they are a small part of the strip.
pub fn shown(frame: &Frame, band: &Band, left: u32, top: u32) -> bool {
    let (ok, seen) = compare(frame, band, left, top);
    seen > 0 && ok * 10 >= seen * 9
}

#[cfg(test)]
mod tests {
    use super::*;
    use mestra_host::notice::Who;

    fn notice(mode: NoticeMode) -> Notice {
        Notice {
            mode,
            controlling: true,
            started: Instant::now(),
            lasts: 3600,
            stays: 3660,
            who: Who { name: "Ada".into(), org: "Acme Support".into(), note: String::new() },
        }
    }

    pub fn paint(frame: &mut Frame, band: &Band, left: u32, top: u32) {
        for y in 0..band.height {
            for x in 0..band.width {
                let o = (top + y) as usize * frame.stride + (left + x) as usize * 4;
                let s = (y * band.width + x) as usize * 4;
                frame.data[o..o + 4].copy_from_slice(&band.px[s..s + 4]);
            }
        }
    }

    pub fn screen(w: u32, h: u32, grey: u8) -> Frame {
        Frame { seq: 1, width: w, height: h, stride: w as usize * 4, data: vec![grey; (w * h) as usize * 4], at: Instant::now() }
    }

    #[test]
    fn the_band_is_there_when_painted_and_not_when_it_is_not() {
        let b = render(1920, 1080, &notice(NoticeMode::Always), Instant::now());
        assert_eq!(b.height, 58);
        assert!(b.button.is_some());
        let mut f = screen(1920, 1080, 90);
        assert!(!shown(&f, &b, 0, 0), "a plain screen has no band");
        paint(&mut f, &b, 0, 0);
        assert!(shown(&f, &b, 0, 0));
        assert!(!shown(&f, &b, 0, 40), "the same band an inch lower is not where it was put");
    }

    #[test]
    fn a_window_over_half_of_it_is_seen() {
        let b = render(1280, 720, &notice(NoticeMode::Always), Instant::now());
        let mut f = screen(1280, 720, 90);
        paint(&mut f, &b, 0, 0);
        for y in 0..b.height {
            for x in 0..640u32 {
                let o = y as usize * f.stride + x as usize * 4;
                f.data[o..o + 4].copy_from_slice(&[10, 200, 10, 255]);
            }
        }
        assert!(!shown(&f, &b, 0, 0));
    }

    #[test]
    fn a_new_second_on_the_clock_does_not_hide_the_band() {
        let n = notice(NoticeMode::Always);
        let then = render(1920, 1080, &n, n.started);
        let now = render(1920, 1080, &n, n.started + std::time::Duration::from_secs(61));
        assert_ne!(then.px, now.px, "a minute shows");
        let mut f = screen(1920, 1080, 0);
        paint(&mut f, &then, 0, 0);
        assert!(shown(&f, &now, 0, 0));
    }

    #[test]
    fn notice_only_has_no_button_and_a_small_screen_still_gets_a_band() {
        let b = render(320, 240, &notice(NoticeMode::NoticeOnly), Instant::now());
        assert!(b.button.is_none());
        assert_eq!(b.height, 36);
        let f = screen(100, 100, 0);
        assert_eq!(compare(&f, &b, 0, 0), (0, 1), "a screen too small for it never shows it");
    }

    #[test]
    fn every_letter_of_the_notices_own_words_can_be_drawn() {
        let n = notice(NoticeMode::Always);
        let words = format!("{}{}{}{}", notice::headline(true, &n.who), detail(&n, n.started), notice::ENDED.concat(), notice::END_NOW);
        assert!(words.contains('\u{b7}'));
        for c in words.chars().chain("Zo\u{eb}\u{2026}".chars()) {
            assert!(glyph(c).is_some(), "{c:?}");
        }
    }

    #[test]
    fn long_texts_and_non_latin_letters_stay_inside_the_strip() {
        let mut n = notice(NoticeMode::Always);
        n.who.name = "Zo\u{eb} \u{4e2d}\u{6587}".repeat(10);
        n.who.note = "n".repeat(300);
        let b = render(640, 360, &n, Instant::now());
        assert_eq!(b.px.len(), (b.width * b.height) as usize * 4);
    }
}
