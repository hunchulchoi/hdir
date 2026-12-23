//! From text to coverage masks: which font draws a character, where it sits in
//! its cell box, and a byte-bounded cache of the results.
//!
//! There is no shaping. Every character is drawn on its own, in a box
//! `unicode_width * cell_w` wide, whatever advance the font claims.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

use unicode_normalization::UnicodeNormalization;
use unicode_width::UnicodeWidthChar;

use super::boxdraw;
use super::grid::CellSize;
use super::mask::Mask;

/// One rasterized glyph. The origin is at the left edge of the box on the
/// baseline; the bitmap's position is relative to the top-left of the box.
pub struct Glyph {
    pub bitmap: Mask,
    /// The font's advance in pixels (only used to place marks).
    pub advance: f32,
    /// The font had a real bold face for it (otherwise bold is faked).
    pub native_bold: bool,
}

/// Where glyph outlines come from.
pub trait GlyphSource {
    /// Pixels from the top of the cell box to the baseline.
    fn baseline(&self) -> i32;
    /// `ch` at `scale` (1.0 is the natural size for the cell) from the first
    /// font that has it; `None` when no font does.
    fn glyph(&self, ch: char, bold: bool, scale: f32) -> Option<Glyph>;
    /// Whether some font has `ch`, without rasterizing it.
    fn has(&self, ch: char) -> bool {
        self.glyph(ch, false, 1.0).is_some()
    }
    /// Make the glyphs for a font `px` pixels high and give the new cell, or
    /// `None` (nothing changed) when there is no usable one.
    fn rescale(&mut self, _px: u32) -> Option<CellSize> {
        None
    }
}

const BOLD: u64 = 1;
const ITALIC: u64 = 2;
const MARK: u64 = 4;
/// Drawn in the cell after the base (halfwidth voiced marks).
const NEXT_CELL: u64 = 8;

/// Slant of synthetic italics: pixels of shift per pixel of height (about 11
/// degrees).
const SLANT: f32 = 0.2;

/// The key in [`Glyphs::broken`] of the question whether a font has a
/// character (no mask key has this bit).
const ASKED: u64 = 1 << 63;

/// Turns characters into masks and keeps them. The cache is bounded in bytes:
/// when a new mask would go over the limit the whole cache is dropped
/// (browsing Hangul fills it with thousands of glyphs, most of which are never
/// seen again).
pub struct Glyphs {
    src: Box<dyn GlyphSource>,
    cell_w: u32,
    cell_h: u32,
    map: HashMap<u64, Mask>,
    bytes: usize,
    limit: usize,
    /// Masks and questions that made the source panic: not tried again.
    broken: HashSet<u64>,
    /// The panic has been reported.
    noted: bool,
    note: Box<dyn FnMut(String)>,
}

impl Glyphs {
    pub fn new(src: Box<dyn GlyphSource>, cell_w: u32, cell_h: u32, limit: usize) -> Self {
        Self {
            src,
            cell_w,
            cell_h,
            map: HashMap::new(),
            bytes: 0,
            limit,
            broken: HashSet::new(),
            noted: false,
            // not `eprintln!`, which panics when nobody can read
            note: Box::new(|line| {
                let _ = writeln!(std::io::stderr(), "hdir-gui: {line}");
            }),
        }
    }

    /// Where the note about a glyph that could not be drawn goes.
    pub fn on_fault(&mut self, note: Box<dyn FnMut(String)>) {
        self.note = note;
    }

    /// The font is now `px` pixels high: masks of the old size are dropped.
    /// Gives the new cell, or `None` when nothing changed.
    pub fn rescale(&mut self, px: u32) -> Option<CellSize> {
        let cell = self.src.rescale(px)?;
        (self.cell_w, self.cell_h) = (cell.w, cell.h);
        self.map.clear();
        self.bytes = 0;
        // another size may well work: each broken glyph is tried once more
        // after every rescale (`noted` stays, so hdir says nothing again; the
        // default panic hook prints its own line each time)
        self.broken.clear();
        Some(cell)
    }

    /// Call `f` with the mask of each part of `symbol` (the base character and
    /// the marks laid over it), drawn in a box `cells` cells wide.
    pub fn each_mask(
        &mut self,
        symbol: &str,
        cells: u32,
        bold: bool,
        italic: bool,
        f: &mut dyn FnMut(&Mask),
    ) {
        let cells = cells.max(1);
        let flags = (u64::from(bold) * BOLD) | (u64::from(italic) * ITALIC);
        let mut chars = symbol.chars();
        match (chars.next(), chars.next()) {
            (None, _) => {}
            (Some(ch), None) => self.part(ch, cells, 0, flags, false, f),
            _ => {
                // decomposed Hangul (macOS file names) and accents compose first
                let mut composed: Vec<char> = symbol.nfc().collect();
                // unless no font has the composed character: then lay the parts
                if composed.iter().any(|&c| {
                    !symbol.contains(c)
                        && boxdraw::mask(c, 1, 1).is_none()
                        && !self.has(c).unwrap_or(false)
                }) {
                    composed = symbol.chars().collect();
                }
                // the cells taken by halfwidth voiced marks are not the base's
                let voiced = composed
                    .iter()
                    .skip(1)
                    .filter(|c| matches!(c, '\u{FF9E}' | '\u{FF9F}'))
                    .count() as u32;
                let base = cells.saturating_sub(voiced).max(1);
                // each voiced mark takes the next cell after the base
                let mut slot = base;
                for (i, &ch) in composed.iter().enumerate() {
                    let own = if i == 0 { base } else { cells };
                    self.part(ch, own, slot, flags, i > 0, f);
                    if i > 0 && matches!(ch, '\u{FF9E}' | '\u{FF9F}') {
                        slot += 1;
                    }
                }
            }
        }
    }

    fn part(
        &mut self,
        ch: char,
        cells: u32,
        slot: u32,
        flags: u64,
        later: bool,
        f: &mut dyn FnMut(&Mask),
    ) {
        // a character without width (a combining mark) is laid over the one before
        // except halfwidth katakana voiced marks: ratatui gives them a cell
        let next_cell = later && matches!(ch, '\u{FF9E}' | '\u{FF9F}');
        let mark = (later || ch.width() == Some(0)) && !next_cell;
        let flags = flags | (u64::from(mark) * MARK) | (u64::from(next_cell) * NEXT_CELL);
        let slot = if next_cell { slot } else { 0 };
        let key = u64::from(ch) | u64::from(cells) << 24 | flags << 40 | u64::from(slot) << 48;
        if !self.map.contains_key(&key) {
            let m = self
                .guarded(key, ch, |g| g.build(ch, cells, slot, flags))
                .unwrap_or_else(|| {
                    // a replacement cell; nothing where it would cover the base
                    if mark || next_cell {
                        Mask::empty()
                    } else {
                        placeholder(cells * self.cell_w, self.cell_h)
                    }
                });
            // a font that panics on the question is taken to have the glyph:
            // the mask is kept
            if mark && m.is_empty() && !self.has(ch).unwrap_or(true) {
                f(&m); // not kept: the fallback font may be read later
                return;
            }
            let size = m.bytes();
            if size > self.limit {
                f(&m); // too big to keep: drawn once
                return;
            }
            if self.bytes + size > self.limit {
                self.map.clear();
                self.bytes = 0;
            }
            self.bytes += size;
            self.map.insert(key, m);
        }
        f(&self.map[&key]);
    }

    /// What `f` asks of the source, or `None` when it panics (a font that
    /// parses can still fail on one of its outlines): one bad glyph must not
    /// end the window in the middle of a paint. The first panic is noted, and
    /// `key` is not tried again.
    fn guarded<T>(&mut self, key: u64, ch: char, f: impl FnOnce(&Self) -> T) -> Option<T> {
        if self.broken.contains(&key) {
            return None;
        }
        let result = catch_unwind(AssertUnwindSafe(|| f(self))).ok();
        if result.is_none() {
            self.broken.insert(key);
            if !std::mem::replace(&mut self.noted, true) {
                let code = u32::from(ch);
                (self.note)(crate::tr!(
                    "글꼴이 U+{code:04X} 글자를 그리지 못합니다. 빈 상자로 표시합니다",
                    "the font fails to draw U+{code:04X}, shown as an empty box"
                ));
            }
        }
        result
    }

    /// Whether a font has `ch`; `None` when asking panics.
    fn has(&mut self, ch: char) -> Option<bool> {
        self.guarded(ASKED | u64::from(ch), ch, |g| g.src.has(ch))
    }

    /// Pixels from the top of the cell to the baseline.
    pub fn baseline(&self) -> i32 {
        self.src.baseline()
    }

    /// Bytes held by the cache.
    pub fn cache_bytes(&self) -> usize {
        self.bytes
    }

    /// Masks held by the cache.
    pub fn cache_len(&self) -> usize {
        self.map.len()
    }

    /// The mask of one character, inside its box.
    fn build(&self, ch: char, cells: u32, slot: u32, flags: u64) -> Mask {
        let (bw, bh) = (cells * self.cell_w, self.cell_h);
        if flags & NEXT_CELL != 0 {
            let own = self.build(ch, 1, 0, flags & !NEXT_CELL);
            return own
                .moved((slot * self.cell_w) as i32, 0)
                .cropped_to_box(bw, bh);
        }
        let (bold, italic, mark) = (flags & BOLD != 0, flags & ITALIC != 0, flags & MARK != 0);
        if !mark && let Some(m) = boxdraw::mask(ch, bw, bh) {
            return m;
        }
        // blank by design: spaces, controls and the Hangul/Halfwidth fillers
        if ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}')
        {
            return Mask::empty();
        }
        // the outline at `scale`, bolder if the font has no bold face
        let render = |scale: f32| {
            let g = self.src.glyph(ch, bold, scale)?;
            let m = if bold && !g.native_bold {
                embolden(&g.bitmap, (self.cell_h / 24).max(1))
            } else {
                g.bitmap.trimmed()
            };
            Some((m, g.advance))
        };
        let Some((mut m, advance)) = render(1.0) else {
            return if mark {
                Mask::empty()
            } else {
                placeholder(bw, bh)
            };
        };
        if !mark && m.is_empty() && ch != '\u{2800}' {
            // a glyph with nothing in it that is not blank: show that it is there
            return placeholder(bw, bh);
        }
        let slanted = |m: Mask| {
            if italic {
                slant(&m, self.src.baseline())
            } else {
                m
            }
        };
        if mark {
            // a mark with no advance sits at the end of the base; one with an
            // advance of its own sits in a cell of its own
            let dx = if advance < self.cell_w as f32 / 2.0 {
                bw as i32
            } else {
                0
            };
            return slanted(m).moved(dx, 0).cropped_to_box(bw, bh);
        }
        // never enlarged; shrunk only while it does not fit
        let mut scale = 1.0f32;
        for _ in 0..8 {
            if m.is_empty() || (m.w <= bw && m.h <= bh) {
                break;
            }
            scale *= (bw as f32 / m.w as f32).min(bh as f32 / m.h as f32);
            match render(scale) {
                Some((smaller, _)) => m = smaller,
                None => break,
            }
        }
        let m = slanted(m);
        if m.is_empty() {
            return m;
        }
        // moved in when it sticks out: centred sideways, nudged up or down;
        // a glyph that fits inside its own advance, which is narrower than
        // the box, is centred on that advance
        let dx = if m.x < 0 || m.x + m.w as i32 > bw as i32 {
            (bw as i32 - m.w as i32) / 2 - m.x
        } else if scale == 1.0 && advance < bw as f32 && (m.x + m.w as i32) as f32 <= advance + 0.5
        {
            ((bw as f32 - advance) / 2.0) as i32
        } else {
            0
        };
        let dy = if m.y < 0 {
            -m.y
        } else {
            (bh as i32 - (m.y + m.h as i32)).min(0)
        };
        m.moved(dx, dy).cropped_to_box(bw, bh)
    }
}

/// The box a character no font has is shown as.
fn placeholder(w: u32, h: u32) -> Mask {
    let mut m = Mask::new(0, 0, w, h);
    let ix = i32::from(w >= 5);
    let iy = if h >= 8 { (h / 8) as i32 } else { 0 };
    let (x0, y0, x1, y1) = (ix, iy, w as i32 - ix, h as i32 - iy);
    m.fill(x0, y0, x1, y0 + 1, 255);
    m.fill(x0, y1 - 1, x1, y1, 255);
    m.fill(x0, y0, x0 + 1, y1, 255);
    m.fill(x1 - 1, y0, x1, y1, 255);
    m.trimmed()
}

/// Fake bold: every pixel smears `n` pixels to the right.
fn embolden(m: &Mask, n: u32) -> Mask {
    let m = m.trimmed();
    if m.is_empty() {
        return m;
    }
    let mut out = Mask::new(m.x, m.y, m.w + n, m.h);
    for y in 0..m.h as usize {
        for x in 0..out.w as usize {
            let lo = x.saturating_sub(n as usize);
            let hi = x.min(m.w as usize - 1);
            out.cov[y * out.w as usize + x] = (lo..=hi)
                .map(|sx| m.cov[y * m.w as usize + sx])
                .max()
                .unwrap_or(0);
        }
    }
    out
}

/// Fake italic: each row moves right by its height above the baseline times
/// [`SLANT`], with the fraction spread over two pixels.
fn slant(m: &Mask, baseline: i32) -> Mask {
    if m.is_empty() {
        return m.clone();
    }
    let shift = |row: u32| (baseline as f32 - (m.y + row as i32) as f32 - 0.5) * SLANT;
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for row in [0, m.h - 1] {
        lo = lo.min(shift(row));
        hi = hi.max(shift(row));
    }
    let (lo, hi) = (lo.floor() as i32, hi.ceil() as i32 + 1);
    let mut out = Mask::new(m.x + lo, m.y, (m.w as i32 + hi - lo) as u32, m.h);
    for row in 0..m.h {
        let s = shift(row);
        let whole = s.floor();
        let frac = s - whole;
        for col in 0..m.w {
            let c = f32::from(m.cov[(row * m.w + col) as usize]);
            if c == 0.0 {
                continue;
            }
            let at = col as i32 + whole as i32 - lo;
            for (i, part) in [(at, c * (1.0 - frac)), (at + 1, c * frac)] {
                let cell = &mut out.cov[(row * out.w) as usize + i as usize];
                *cell = (*cell).max(part.round() as u8);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::fakefont::FakeFont;
    use super::*;

    const SIZES: [(u32, u32); 4] = [(7, 14), (10, 20), (12, 24), (17, 36)];

    fn glyphs(w: u32, h: u32) -> Glyphs {
        Glyphs::new(Box::new(FakeFont::new(w, h)), w, h, 1 << 20)
    }

    fn masks(g: &mut Glyphs, sym: &str, cells: u32, bold: bool, italic: bool) -> Vec<Mask> {
        let mut out = Vec::new();
        g.each_mask(sym, cells, bold, italic, &mut |m| out.push(m.clone()));
        out
    }

    fn inside(m: &Mask, w: u32, h: u32) -> bool {
        m.x >= 0 && m.y >= 0 && m.x + m.w as i32 <= w as i32 && m.y + m.h as i32 <= h as i32
    }

    fn ink_cols(m: &Mask) -> Vec<i32> {
        (m.x..m.x + m.w as i32)
            .filter(|&x| (m.y..m.y + m.h as i32).any(|y| m.at(x, y) > 0))
            .collect()
    }

    #[test]
    fn a_narrow_glyph_keeps_its_natural_size() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let ms = masks(&mut g, "a", 1, false, false);
            assert_eq!(ms.len(), 1, "{w}x{h}");
            let font = FakeFont::new(w, h);
            let natural = font.glyph('a', false, 1.0).unwrap().bitmap;
            assert_eq!(
                (ms[0].w, ms[0].h),
                (natural.w, natural.h),
                "{w}x{h}: not enlarged"
            );
            assert_eq!(
                (ms[0].x, ms[0].y),
                (natural.x, natural.y),
                "{w}x{h}: not moved"
            );
        }
    }

    #[test]
    fn a_space_has_no_ink() {
        let mut g = glyphs(10, 20);
        assert!(
            masks(&mut g, " ", 1, false, false)
                .iter()
                .all(Mask::is_empty)
        );
        assert!(
            masks(&mut g, "", 1, false, false)
                .iter()
                .all(Mask::is_empty)
        );
    }

    #[test]
    fn hangul_with_a_one_cell_advance_fills_its_two_cell_box() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let ms = masks(&mut g, "한", 2, false, false);
            assert_eq!(ms.len(), 1);
            let m = &ms[0];
            assert!(inside(m, 2 * w, h), "{w}x{h}: clipped to the box");
            let cols = ink_cols(m);
            assert!(
                cols.iter().any(|&x| x < w as i32),
                "{w}x{h}: ink in the left cell"
            );
            assert!(
                cols.iter().any(|&x| x >= w as i32),
                "{w}x{h}: ink in the right cell"
            );
            assert_eq!(
                m.w,
                2 * w - 2,
                "{w}x{h}: natural width, neither squeezed nor stretched"
            );
        }
    }

    #[test]
    fn decomposed_hangul_is_composed() {
        let mut g = glyphs(10, 20);
        let composed = masks(&mut g, "한", 2, false, false);
        let decomposed = masks(&mut g, "\u{1112}\u{1161}\u{11AB}", 2, false, false);
        assert_eq!(decomposed.len(), 1, "one syllable, not three jamo");
        assert_eq!(decomposed, composed);
    }

    #[test]
    fn a_glyph_bigger_than_the_box_is_shrunk_to_fit() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let ms = masks(&mut g, "W", 1, false, false);
            assert_eq!(ms.len(), 1);
            let m = &ms[0];
            assert!(!m.is_empty(), "{w}x{h}");
            assert!(inside(m, w, h), "{w}x{h}: {m:?} fits");
            assert!(
                m.w + 1 >= w || m.h + 1 >= h,
                "{w}x{h}: as big as it can be, got {}x{}",
                m.w,
                m.h
            );
        }
    }

    #[test]
    fn ink_sticking_out_of_the_box_is_moved_in_not_shrunk() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let font = FakeFont::new(w, h);
            let natural = font.glyph('\u{F115}', false, 1.0).unwrap().bitmap;
            assert!(
                natural.x + natural.w as i32 > w as i32,
                "the fake does stick out"
            );
            let ms = masks(&mut g, "\u{F115}", 1, false, false);
            assert_eq!(ms[0].w, natural.w, "{w}x{h}: same size");
            assert!(inside(&ms[0], w, h), "{w}x{h}");
        }
    }

    #[test]
    fn a_glyph_that_is_narrower_than_its_box_is_centred_on_its_advance() {
        // a font whose wide glyphs are one em wide in a box of two cells
        // (Malgun Gothic under Consolas): the glyph sits in the middle
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let ms = masks(&mut g, "\u{3131}", 2, false, false);
            assert_eq!(ms[0].x, (w / 2) as i32 + 1, "{w}x{h}");
            // alone in a one-cell box it stays where the font put it
            assert_eq!(
                masks(&mut g, "\u{3131}", 1, false, false)[0].x,
                1,
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn halfwidth_voiced_marks_get_a_cell_of_their_own() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            // a base in the first cell, then U+FF9E: two cells wide in all
            let ms = masks(&mut g, "a\u{FF9E}", 2, false, false);
            assert_eq!(ms.len(), 2, "{w}x{h}");
            assert!(
                ms[0].x + (ms[0].w as i32) <= w as i32,
                "{w}x{h}: base in cell 0"
            );
            assert!(
                ms[1].x >= w as i32,
                "{w}x{h}: the mark in cell 1: {:?}",
                ms[1]
            );
            assert!(inside(&ms[1], 2 * w, h));
        }
    }

    #[test]
    fn voiced_marks_follow_the_whole_base_and_take_successive_cells() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            // a fullwidth base (two cells) and one mark: the mark is in cell 2
            let ms = masks(&mut g, "한\u{FF9E}", 3, false, false);
            assert_eq!(ms.len(), 2, "{w}x{h}");
            assert!(ms[1].x >= 2 * w as i32, "{w}x{h}: {:?}", ms[1]);
            assert!(inside(&ms[1], 3 * w, h));
            // two marks after a narrow base: cells 1 and 2
            let ms = masks(&mut g, "a\u{FF9E}\u{FF9F}", 3, false, false);
            assert_eq!(ms.len(), 3, "{w}x{h}");
            assert!(ms[1].x >= w as i32 && ms[1].x + ms[1].w as i32 <= 2 * w as i32);
            assert!(ms[2].x >= 2 * w as i32, "{w}x{h}: {:?}", ms[2]);
        }
    }

    #[test]
    fn blank_filler_characters_show_nothing() {
        let mut g = glyphs(10, 20);
        for ch in ['\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}'] {
            for cells in [1, 2] {
                let ms = masks(&mut g, &ch.to_string(), cells, false, false);
                assert!(ms.iter().all(Mask::is_empty), "{ch:?} in {cells} cells");
            }
        }
    }

    #[test]
    fn a_glyph_without_an_outline_that_is_not_blank_shows_the_box() {
        let mut g = glyphs(10, 20);
        let ms = masks(&mut g, "\u{E001}", 1, false, false);
        assert_eq!(ms.len(), 1);
        assert!(!ms[0].is_empty(), "a placeholder, not nothing");
        // zero-width format characters stay invisible
        assert!(
            masks(&mut g, "\u{200B}", 1, false, false)
                .iter()
                .all(Mask::is_empty)
        );
        assert!(
            masks(&mut g, " ", 1, false, false)
                .iter()
                .all(Mask::is_empty)
        );
    }

    /// Counts how often the font is asked to rasterize.
    struct Counting {
        inner: FakeFont,
        glyphs: std::cell::Cell<usize>,
        has: std::cell::Cell<usize>,
    }
    impl GlyphSource for Counting {
        fn baseline(&self) -> i32 {
            self.inner.baseline()
        }
        fn glyph(&self, ch: char, bold: bool, scale: f32) -> Option<Glyph> {
            self.glyphs.set(self.glyphs.get() + 1);
            self.inner.glyph(ch, bold, scale)
        }
        fn has(&self, ch: char) -> bool {
            self.has.set(self.has.get() + 1);
            self.inner.glyph(ch, false, 1.0).is_some()
        }
    }

    #[test]
    fn decomposed_hangul_is_not_rasterized_again_on_every_paint() {
        let src = std::rc::Rc::new(Counting {
            inner: FakeFont::new(10, 20),
            glyphs: Default::default(),
            has: Default::default(),
        });
        struct Shared(std::rc::Rc<Counting>);
        impl GlyphSource for Shared {
            fn baseline(&self) -> i32 {
                self.0.baseline()
            }
            fn glyph(&self, c: char, b: bool, s: f32) -> Option<Glyph> {
                self.0.glyph(c, b, s)
            }
            fn has(&self, c: char) -> bool {
                self.0.has(c)
            }
        }
        let mut g = Glyphs::new(Box::new(Shared(src.clone())), 10, 20, 1 << 20);
        masks(&mut g, "\u{1112}\u{1161}\u{11AB}", 2, false, false);
        let rasterized = src.glyphs.get();
        for _ in 0..5 {
            masks(&mut g, "\u{1112}\u{1161}\u{11AB}", 2, false, false);
        }
        assert_eq!(
            src.glyphs.get(),
            rasterized,
            "later paints only look the character up"
        );
        assert!(src.has.get() >= 6, "the cheap check ran each time");
    }

    #[test]
    fn a_mark_no_font_had_is_looked_up_again() {
        // the fallback font may be loaded later
        struct Later(std::rc::Rc<std::cell::Cell<bool>>, FakeFont);
        impl GlyphSource for Later {
            fn baseline(&self) -> i32 {
                self.1.baseline()
            }
            fn glyph(&self, c: char, b: bool, s: f32) -> Option<Glyph> {
                let known = c != '\u{302}' || self.0.get();
                known.then(|| self.1.glyph('a', b, s)).flatten()
            }
        }
        let loaded = std::rc::Rc::new(std::cell::Cell::new(false));
        let src = Later(loaded.clone(), FakeFont::new(10, 20));
        let mut g = Glyphs::new(Box::new(src), 10, 20, 1 << 20);
        let drawn = |g: &mut Glyphs| {
            let ms = masks(g, "x\u{302}", 1, false, false);
            ms.iter().filter(|m| !m.is_empty()).count()
        };
        assert_eq!(drawn(&mut g), 1, "only the base");
        loaded.set(true);
        assert_eq!(drawn(&mut g), 2, "the mark too, once a font has it");
    }

    #[test]
    fn a_missing_character_shows_a_box() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            for (sym, cells) in [("\u{E999}", 1), ("😀", 2)] {
                let ms = masks(&mut g, sym, cells, false, false);
                assert_eq!(ms.len(), 1, "{sym}");
                let m = &ms[0];
                let bw = cells * w;
                assert!(inside(m, bw, h), "{sym} {w}x{h}");
                assert!(
                    m.w >= bw / 2 && m.h >= h / 2,
                    "{sym} {w}x{h}: a visible size"
                );
                assert!(m.at(m.x, m.y) > 0, "{sym}: corner");
                assert_eq!(
                    m.at(m.x + m.w as i32 / 2, m.y + m.h as i32 / 2),
                    0,
                    "{sym}: hollow"
                );
            }
        }
    }

    #[test]
    fn a_combining_mark_is_laid_over_the_base() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let ms = masks(&mut g, "x\u{301}", 1, false, false);
            assert_eq!(ms.len(), 2, "{w}x{h}: base and mark");
            for m in &ms {
                assert!(inside(m, w, h), "{w}x{h}");
            }
            assert!(
                ms[1].y < ms[0].y + ms[0].h as i32 / 2,
                "the mark is above the middle"
            );
            // a mark with no base of its own is still drawn, not boxed
            let alone = masks(&mut g, "\u{301}", 1, false, false);
            assert!(alone.iter().all(|m| inside(m, w, h)));
        }
    }

    #[test]
    fn synthetic_bold_widens_the_stems() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let plain = masks(&mut g, "a", 1, false, false);
            let bold = masks(&mut g, "a", 1, true, false);
            assert!(bold[0].w > plain[0].w, "{w}x{h}");
            assert!(inside(&bold[0], w, h));
        }
    }

    #[test]
    fn a_real_bold_face_is_used_as_is() {
        let mut font = FakeFont::new(10, 20);
        font.native_bold = true;
        let mut g = Glyphs::new(Box::new(font), 10, 20, 1 << 20);
        let plain = masks(&mut g, "a", 1, false, false);
        let bold = masks(&mut g, "a", 1, true, false);
        assert_eq!(
            bold[0].w,
            plain[0].w + 1,
            "the face's own bold glyph, not widened twice"
        );
    }

    #[test]
    fn italic_leans_to_the_right_at_the_top() {
        for (w, h) in SIZES {
            let mut g = glyphs(w, h);
            let upright = masks(&mut g, "a", 1, false, false);
            let slanted = masks(&mut g, "a", 1, false, true);
            let row_centre = |m: &Mask, y: i32| {
                let xs: Vec<i32> = (m.x..m.x + m.w as i32)
                    .filter(|&x| m.at(x, y) > 0)
                    .collect();
                (xs[0] + xs[xs.len() - 1]) as f32 / 2.0
            };
            let (u, s) = (&upright[0], &slanted[0]);
            let (top, bottom) = (u.y, u.y + u.h as i32 - 1);
            let lean_top = row_centre(s, top) - row_centre(u, top);
            let lean_bottom = row_centre(s, bottom) - row_centre(u, bottom);
            assert!(
                lean_top > lean_bottom + 0.5,
                "{w}x{h}: {lean_top} vs {lean_bottom}"
            );
            assert!(inside(s, w, h));
        }
    }

    #[test]
    fn box_characters_come_from_geometry_not_the_font() {
        let mut g = glyphs(10, 20);
        let ms = masks(&mut g, "█", 1, false, false);
        assert_eq!((ms[0].w, ms[0].h), (10, 20));
    }

    #[test]
    fn the_cache_returns_the_same_masks_and_reuses_them() {
        let mut g = glyphs(10, 20);
        let first = masks(&mut g, "a", 1, false, false);
        let n = g.cache_len();
        assert!(n >= 1);
        let again = masks(&mut g, "a", 1, false, false);
        assert_eq!(first, again);
        assert_eq!(g.cache_len(), n, "no second entry");
    }

    #[test]
    fn the_cache_never_goes_over_its_byte_limit() {
        let limit = 6000;
        let mut g = Glyphs::new(Box::new(FakeFont::new(10, 20)), 10, 20, limit);
        let mut expected = Vec::new();
        for c in ('가'..='힣').step_by(7).take(300) {
            let s = c.to_string();
            let ms = masks(&mut g, &s, 2, false, false);
            assert!(
                g.cache_bytes() <= limit,
                "{} > {limit} after {s}",
                g.cache_bytes()
            );
            expected.push((s, ms));
        }
        assert!(g.cache_len() < 300, "old entries were dropped");
        assert!(g.cache_bytes() > 0);
        // dropping entries changes nothing about what is drawn
        for (s, ms) in expected.iter().step_by(23) {
            assert_eq!(&masks(&mut g, s, 2, false, false), ms, "{s}");
        }
    }

    // HDIR-163: a full cache must never hand out a mask of another size
    #[test]
    fn widths_stay_right_after_the_full_cache_is_cleared() {
        for (w, h) in SIZES {
            let limit = (w * h * 40) as usize;
            let mut g = Glyphs::new(Box::new(FakeFont::new(w, h)), w, h, limit);
            // the same characters in one-cell and two-cell boxes, so that a
            // slot confused between them would show
            let probes = [("한", 2), ("한", 1), ("a", 1), ("a", 2), ("W", 1)];
            for (sym, cells) in probes {
                masks(&mut g, sym, cells, false, false);
            }
            let (mut clears, mut len) = (0, g.cache_len());
            let many = ('가'..='힣').step_by(11).map(|c| (c, 2));
            let ascii = ('!'..='~').cycle().map(|c| (c, 1));
            for ((hangul, two), (narrow, one)) in many.zip(ascii).take(600) {
                masks(&mut g, &hangul.to_string(), two, false, false);
                masks(&mut g, &narrow.to_string(), one, false, false);
                if g.cache_len() < len {
                    clears += 1;
                }
                len = g.cache_len();
                assert!(g.cache_bytes() <= limit, "{w}x{h}");
            }
            assert!(clears > 0, "{w}x{h}: the cache was cleared");

            let wide = masks(&mut g, "한", 2, false, false);
            assert_eq!(wide[0].w, 2 * w - 2, "{w}x{h}: two cells, not squashed");
            assert!(inside(&wide[0], 2 * w, h), "{w}x{h}");
            let narrow = masks(&mut g, "a", 1, false, false);
            assert!(inside(&narrow[0], w, h), "{w}x{h}: one cell");
            for (sym, cells) in probes {
                assert_eq!(
                    masks(&mut g, sym, cells, false, false),
                    masks(&mut glyphs(w, h), sym, cells, false, false),
                    "{sym} in {cells} cells at {w}x{h}: as freshly built"
                );
            }
        }
    }

    #[test]
    fn a_mask_bigger_than_the_whole_limit_is_still_drawn() {
        let mut g = Glyphs::new(Box::new(FakeFont::new(10, 20)), 10, 20, 10);
        let ms = masks(&mut g, "█", 1, false, false);
        assert_eq!((ms[0].w, ms[0].h), (10, 20));
        assert!(g.cache_bytes() <= 10);
    }

    /// [`FakeFont`] that panics on `X`, `한` and U+0301, and counts the calls
    /// that do.
    struct Bomb {
        font: FakeFont,
        blasts: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl GlyphSource for Bomb {
        fn baseline(&self) -> i32 {
            self.font.baseline()
        }

        fn glyph(&self, ch: char, bold: bool, scale: f32) -> Option<Glyph> {
            if matches!(ch, 'X' | '한' | '\u{301}') {
                self.blasts.set(self.blasts.get() + 1);
                panic!("bad outline");
            }
            self.font.glyph(ch, bold, scale)
        }

        fn rescale(&mut self, px: u32) -> Option<CellSize> {
            self.font.rescale(px)
        }
    }

    type Counts = (
        std::rc::Rc<std::cell::Cell<usize>>,
        std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    );

    fn bomb(limit: usize) -> (Glyphs, Counts) {
        let blasts = std::rc::Rc::default();
        let notes = std::rc::Rc::<std::cell::RefCell<Vec<String>>>::default();
        let src = Bomb {
            font: FakeFont::new(10, 20),
            blasts: std::rc::Rc::clone(&blasts),
        };
        let mut g = Glyphs::new(Box::new(src), 10, 20, limit);
        let sink = notes.clone();
        g.on_fault(Box::new(move |n| sink.borrow_mut().push(n)));
        (g, (blasts, notes))
    }

    #[test]
    fn a_glyph_that_panics_is_shown_as_the_box_of_a_missing_one() {
        let (mut g, (_, notes)) = bomb(1 << 20);
        let missing = masks(&mut g, "😀", 1, false, false);
        assert_eq!(masks(&mut g, "X", 1, false, false), missing);
        // the others are drawn as before
        assert_eq!(
            masks(&mut g, "a", 1, false, false),
            masks(&mut glyphs(10, 20), "a", 1, false, false)
        );
        assert_eq!(masks(&mut g, "X", 1, true, true), missing);
        assert_eq!(notes.borrow().len(), 1, "{:?}", notes.borrow());
        assert!(notes.borrow()[0].contains("U+0058"), "{:?}", notes.borrow());
    }

    #[test]
    fn a_mark_that_panics_is_left_off() {
        let (mut g, _) = bomb(1 << 20);
        let base = masks(&mut g, "q", 1, false, false);
        // alone, and laid over a base (no font can be asked about the composed
        // character either)
        assert!(masks(&mut g, "\u{301}", 1, false, false)[0].is_empty());
        let both = masks(&mut g, "q\u{301}", 1, false, false);
        assert_eq!(both.len(), 2);
        assert_eq!(both[0], base[0]);
        assert!(both[1].is_empty());
    }

    #[test]
    fn a_panic_while_asking_for_a_composed_character_lays_the_parts() {
        let (mut g, _) = bomb(1 << 20);
        let ms = masks(&mut g, "\u{1112}\u{1161}\u{11AB}", 2, false, false);
        assert_eq!(ms.len(), 3);
    }

    #[test]
    fn a_glyph_that_panicked_is_not_tried_again() {
        // nothing fits the cache: every paint rebuilds
        let (mut g, (blasts, notes)) = bomb(0);
        for _ in 0..3 {
            masks(&mut g, "X", 1, false, false);
            masks(&mut g, "q\u{301}", 1, false, false);
            masks(&mut g, "\u{1112}\u{1161}\u{11AB}", 2, false, false);
        }
        // `X`, the mark, and the question about the composed syllable and
        // about U+0301 on the mark's way
        let once = blasts.get();
        masks(&mut g, "X", 1, false, false);
        masks(&mut g, "q\u{301}", 1, false, false);
        masks(&mut g, "\u{1112}\u{1161}\u{11AB}", 2, false, false);
        assert_eq!(blasts.get(), once);
        assert_eq!(once, 4);
        assert_eq!(notes.borrow().len(), 1);
    }

    #[test]
    fn a_glyph_that_panicked_is_tried_once_more_after_a_rescale() {
        let (mut g, (blasts, notes)) = bomb(1 << 20);
        masks(&mut g, "X", 1, false, false);
        for (round, px) in [(2, 40), (3, 20)] {
            assert!(g.rescale(px).is_some());
            let missing = masks(&mut g, "😀", 1, false, false);
            for _ in 0..3 {
                assert_eq!(masks(&mut g, "X", 1, false, false), missing);
            }
            assert_eq!(blasts.get(), round);
        }
        // but hdir says so only once
        assert_eq!(notes.borrow().len(), 1);
    }

    #[test]
    fn tiny_boxes_do_not_panic() {
        for (w, h) in [(1, 1), (1, 2), (2, 1), (2, 3), (3, 3)] {
            let mut g = glyphs(w, h);
            for sym in [
                "a", "한", "W", "😀", "x\u{301}", "█", "─", "╬", " ", "\u{F115}",
            ] {
                for cells in [1, 2] {
                    for (bold, italic) in [(false, false), (true, true)] {
                        for m in masks(&mut g, sym, cells, bold, italic) {
                            assert!(inside(&m, cells * w, h), "{sym} {w}x{h}");
                        }
                    }
                }
            }
        }
    }
}
