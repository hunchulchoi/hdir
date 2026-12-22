//! A font made of rectangles, for tests that must not depend on installed
//! fonts. It is deliberately awkward in the ways real fonts are:
//!
//! * Hangul syllables are two cells wide in ink but claim one cell of advance
//!   (D2Coding Nerd Font Mono does this),
//! * `W` is far bigger than any cell,
//! * U+F115 sticks out of the right edge of its cell,
//! * U+0301 is a mark with no advance and ink to the left of its origin,
//! * everything else (emoji, private use) is missing.

use super::glyphs::{Glyph, GlyphSource};
use super::mask::Mask;

pub struct FakeFont {
    pub cell_w: u32,
    pub cell_h: u32,
    pub baseline: i32,
    /// Bold requests get a real bold glyph (a rectangle one pixel wider).
    pub native_bold: bool,
}

impl FakeFont {
    pub fn new(cell_w: u32, cell_h: u32) -> Self {
        Self {
            cell_w,
            cell_h,
            baseline: (cell_h * 4 / 5) as i32,
            native_bold: false,
        }
    }

    /// Ink rectangle `[x0, x1) x [y0, y1)` at natural size and the advance.
    fn shape(&self, ch: char) -> Option<(i32, i32, i32, i32, f32)> {
        let (cw, h, base) = (self.cell_w as i32, self.cell_h as i32, self.baseline);
        let adv = cw as f32;
        Some(match ch {
            ' ' => (0, 0, 0, 0, adv),
            '.' => (cw / 2 - 1, base - 2, cw / 2 + 1, base, adv),
            '-' => (0, h / 2 - 1, cw, h / 2, adv),
            '>' => (1, base - h / 2, cw - 1, base, adv),
            '\u{AC00}'..='\u{D7A3}' => (1, 3, 2 * cw - 1, h - 3, adv),
            'W' => (-cw, -5, 3 * cw, h + 5, adv),
            '\u{F115}' => (2, base - h / 2, cw + 1, base, adv),
            '\u{E001}' => (0, 0, 0, 0, adv),
            '\u{3131}' => (1, base - h / 2, cw - 1, base, adv),
            '\u{301}' => (-cw + 2, 1, -2, 4, 0.0),
            c if c.is_ascii_graphic() => (1, base - h * 2 / 3, cw - 1, base, adv),
            _ => return None,
        })
    }
}

impl GlyphSource for FakeFont {
    fn rescale(&mut self, px: u32) -> Option<crate::gui::grid::CellSize> {
        (self.cell_w, self.cell_h) = (px / 2, px);
        self.baseline = (px * 4 / 5) as i32;
        Some(crate::gui::grid::CellSize { w: px / 2, h: px })
    }

    fn baseline(&self) -> i32 {
        self.baseline
    }

    fn glyph(&self, ch: char, bold: bool, scale: f32) -> Option<Glyph> {
        let (x0, y0, x1, y1, advance) = self.shape(ch)?;
        let bold = bold && self.native_bold;
        let x1 = x1 + i32::from(bold);
        let base = self.baseline as f32;
        let sx = |v: i32| (v as f32 * scale).floor() as i32;
        let sx_hi = |v: i32| (v as f32 * scale).ceil() as i32;
        let sy = |v: i32| (base + (v as f32 - base) * scale).floor() as i32;
        let sy_hi = |v: i32| (base + (v as f32 - base) * scale).ceil() as i32;
        let (ax0, ay0, ax1, ay1) = (sx(x0), sy(y0), sx_hi(x1), sy_hi(y1));
        let bitmap = if x1 <= x0 || y1 <= y0 {
            Mask::empty()
        } else {
            let mut m = Mask::new(ax0, ay0, (ax1 - ax0) as u32, (ay1 - ay0) as u32);
            m.fill(ax0, ay0, ax1, ay1, 255);
            m
        };
        Some(Glyph {
            bitmap,
            advance: advance * scale,
            native_bold: bold,
        })
    }
}
