//! Outlines from the user's font files, through ab_glyph. No shaping: a glyph
//! is looked up by character and rasterized at its natural size from the font's
//! own units, with the baseline of the main font.

use ab_glyph::{Font, FontVec, GlyphId, PxScale, ScaleFont, point};
use anyhow::anyhow;

use super::glyphs::{Glyph, GlyphSource};
use super::grid::{CellSize, cell_width_px};
use super::mask::Mask;

pub struct FontSet {
    /// Fallback order; the first one sets the baseline.
    regular: Vec<FontVec>,
    bold: Vec<FontVec>,
    /// Font height in pixels: the height of a cell.
    px: u32,
    baseline: i32,
}

impl FontSet {
    /// Parse the font files (a collection's first face). Files that are not
    /// fonts are skipped; it is an error when no regular font is left.
    pub fn new(regular: Vec<Vec<u8>>, bold: Vec<Vec<u8>>, px: u32) -> anyhow::Result<Self> {
        let parse = |files: Vec<Vec<u8>>| -> Vec<FontVec> {
            files
                .into_iter()
                .filter_map(|data| FontVec::try_from_vec_and_index(data, 0).ok())
                .collect()
        };
        let (regular, bold) = (parse(regular), parse(bold));
        let main = regular
            .first()
            .ok_or_else(|| anyhow!("the main font cannot be parsed"))?;
        let baseline = (main.ascent_unscaled() * px as f32 / main.height_unscaled()).round() as i32;
        Ok(Self {
            regular,
            bold,
            px,
            baseline,
        })
    }

    /// The cell: as high as the font, as wide as the narrowest font's `m`.
    pub fn cell_size(&self) -> CellSize {
        let w = self
            .regular
            .iter()
            .chain(&self.bold)
            .map(|font| {
                let advance = font.h_advance_unscaled(font.glyph_id('m'));
                cell_width_px(advance, font.height_unscaled(), self.px)
            })
            .filter(|&w| w > 0)
            .min()
            .unwrap_or(0);
        CellSize { w, h: self.px }
    }

    fn rasterize(&self, font: &FontVec, id: GlyphId, scale: f32, native_bold: bool) -> Glyph {
        let size = PxScale::from(self.px as f32 * scale);
        let advance = font.as_scaled(size).h_advance(id);
        let glyph = id.with_scale_and_position(size, point(0.0, self.baseline as f32));
        let bitmap = font
            .outline_glyph(glyph)
            .map_or_else(Mask::empty, |outline| {
                let b = outline.px_bounds();
                let (x0, y0) = (b.min.x.floor() as i32, b.min.y.floor() as i32);
                let (w, h) = (
                    (b.max.x.ceil() as i32 - x0).max(0) as u32,
                    (b.max.y.ceil() as i32 - y0).max(0) as u32,
                );
                let mut mask = Mask::new(x0, y0, w, h);
                outline.draw(|x, y, c| {
                    if x < w && y < h {
                        mask.cov[(y * w + x) as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                });
                mask
            });
        Glyph {
            bitmap,
            advance,
            native_bold,
        }
    }
}

impl GlyphSource for FontSet {
    fn baseline(&self) -> i32 {
        self.baseline
    }

    fn glyph(&self, ch: char, bold: bool, scale: f32) -> Option<Glyph> {
        let has = |font: &FontVec| {
            let id = font.glyph_id(ch);
            (id.0 != 0).then_some(id)
        };
        if bold && let Some((font, id)) = self.bold.iter().find_map(|f| Some((f, has(f)?))) {
            return Some(self.rasterize(font, id, scale, true));
        }
        let (font, id) = self.regular.iter().find_map(|f| Some((f, has(f)?)))?;
        Some(self.rasterize(font, id, scale, false))
    }
}

#[cfg(test)]
mod tests {
    use super::super::raster::Raster;
    use super::*;
    use ratatui::Terminal;
    use ratatui::style::{Color, Style};

    /// A TrueType font made in code: units per em 1000, ascent 800, descent
    /// 200. `m` is a 500x500 square with an advance of 600; the syllable U+AC00
    /// is a 1100x700 rectangle that claims the same advance of 600 (the way
    /// D2Coding Nerd Font Mono lies about Hangul).
    fn tiny_font() -> Vec<u8> {
        fn be16(v: &mut Vec<u8>, x: i32) {
            v.extend_from_slice(&(x as i16).to_be_bytes());
        }
        fn be32(v: &mut Vec<u8>, x: u32) {
            v.extend_from_slice(&x.to_be_bytes());
        }
        // a rectangle glyph
        let rect = |x0: i32, y0: i32, x1: i32, y1: i32| {
            let mut g = Vec::new();
            for v in [1, x0, y0, x1, y1] {
                be16(&mut g, v);
            }
            be16(&mut g, 3); // last point of the contour
            be16(&mut g, 0); // no instructions
            g.extend_from_slice(&[1, 1, 1, 1]); // on-curve, 16-bit deltas
            for dx in [x0, x1 - x0, 0, x0 - x1] {
                be16(&mut g, dx);
            }
            for dy in [y0, 0, y1 - y0, 0] {
                be16(&mut g, dy);
            }
            g
        };
        let glyphs = [Vec::new(), rect(50, 0, 550, 500), rect(50, 0, 1150, 700)];
        let (mut glyf, mut loca) = (Vec::new(), Vec::new());
        for g in &glyphs {
            be16(&mut loca, glyf.len() as i32 / 2);
            glyf.extend_from_slice(g);
            if glyf.len() % 2 == 1 {
                glyf.push(0);
            }
        }
        be16(&mut loca, glyf.len() as i32 / 2);

        let mut head = Vec::new();
        be32(&mut head, 0x0001_0000);
        be32(&mut head, 0);
        be32(&mut head, 0);
        be32(&mut head, 0x5F0F_3CF5);
        be16(&mut head, 0);
        be16(&mut head, 1000); // units per em
        head.extend_from_slice(&[0; 16]); // created, modified
        for v in [0, 0, 1150, 700, 0, 8, 2, 0, 0] {
            be16(&mut head, v);
        }
        let mut hhea = Vec::new();
        be32(&mut hhea, 0x0001_0000);
        for v in [800, -200, 0, 600, 0, 0, 1150, 1, 0, 0, 0, 0, 0, 0, 0, 3] {
            be16(&mut hhea, v);
        }
        let mut maxp = Vec::new();
        be32(&mut maxp, 0x0000_5000);
        be16(&mut maxp, 3);
        let mut hmtx = Vec::new();
        for lsb in [0, 50, 50] {
            be16(&mut hmtx, 600);
            be16(&mut hmtx, lsb);
        }
        // cmap format 4: 'm' -> 1, U+AC00 -> 2
        let mut sub = Vec::new();
        for v in [4, 16 + 8 * 3, 0, 3 * 2, 4, 1, 2] {
            be16(&mut sub, v);
        }
        for end in [0x6D, 0xAC00, 0xFFFF] {
            be16(&mut sub, end);
        }
        be16(&mut sub, 0);
        for start in [0x6D, 0xAC00, 0xFFFF] {
            be16(&mut sub, start);
        }
        for delta in [1 - 0x6D, 2 - 0xAC00, 1] {
            be16(&mut sub, delta);
        }
        for _ in 0..3 {
            be16(&mut sub, 0);
        }
        let mut cmap = Vec::new();
        for v in [0, 1, 3, 1] {
            be16(&mut cmap, v);
        }
        be32(&mut cmap, 12);
        cmap.extend_from_slice(&sub);

        let mut tables = [
            (*b"cmap", cmap),
            (*b"glyf", glyf),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
        ];
        tables.sort_by_key(|t| t.0);
        let mut out = Vec::new();
        be32(&mut out, 0x0001_0000);
        for v in [tables.len() as i32, 64, 2, 48] {
            be16(&mut out, v);
        }
        let mut offset = 12 + 16 * tables.len();
        for (tag, data) in &tables {
            out.extend_from_slice(tag);
            be32(&mut out, 0);
            be32(&mut out, offset as u32);
            be32(&mut out, data.len() as u32);
            offset += data.len().div_ceil(4) * 4;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(4) * 4, 0);
        }
        out
    }

    fn set(px: u32) -> FontSet {
        FontSet::new(vec![tiny_font()], vec![], px).expect("the test font parses")
    }

    #[test]
    fn the_cell_is_as_high_as_the_font_and_as_wide_as_its_m() {
        assert_eq!(set(20).cell_size(), CellSize { w: 12, h: 20 });
        assert_eq!(set(40).cell_size(), CellSize { w: 24, h: 40 });
        assert_eq!(set(10).cell_size(), CellSize { w: 6, h: 10 });
    }

    #[test]
    fn the_baseline_is_the_scaled_ascent() {
        assert_eq!(set(20).baseline(), 16);
        assert_eq!(set(30).baseline(), 24);
    }

    #[test]
    fn a_glyph_is_drawn_at_its_natural_size_on_the_baseline() {
        let s = set(20);
        let g = s.glyph('m', false, 1.0).unwrap();
        // 500 units wide and high at 20/1000 per unit, from x = 1, standing on y = 16
        assert_eq!(
            (g.bitmap.x, g.bitmap.y, g.bitmap.w, g.bitmap.h),
            (1, 6, 10, 10)
        );
        assert!(g.bitmap.cov.iter().all(|&c| c == 255));
        assert!((g.advance - 12.0).abs() < 0.01);
        // half the scale, half the size (x runs from 0.5 to 5.5: six pixels touched)
        let small = s.glyph('m', false, 0.5).unwrap();
        assert_eq!((small.bitmap.w, small.bitmap.h), (6, 5));
    }

    #[test]
    fn a_character_no_font_has_is_missing() {
        let s = set(20);
        assert!(s.glyph('x', false, 1.0).is_none());
        assert!(s.glyph('😀', true, 1.0).is_none());
        assert!(
            !s.glyph('m', true, 1.0).unwrap().native_bold,
            "no bold face: faked"
        );
    }

    #[test]
    fn bad_font_data_is_an_error_not_a_panic() {
        assert!(FontSet::new(vec![b"not a font".to_vec()], vec![], 20).is_err());
        assert!(FontSet::new(vec![], vec![], 20).is_err());
        // a bad fallback is skipped
        assert!(FontSet::new(vec![tiny_font(), vec![1, 2, 3]], vec![], 20).is_ok());
    }

    #[test]
    fn a_bold_face_is_used_for_bold_when_it_has_the_character() {
        let s = FontSet::new(vec![tiny_font()], vec![tiny_font()], 20).unwrap();
        assert!(s.glyph('m', true, 1.0).unwrap().native_bold);
        assert!(!s.glyph('m', false, 1.0).unwrap().native_bold);
    }

    /// Everything together: a font that lies about its Hangul advance, drawn
    /// through the raster, has ink in both cells and nothing outside them.
    #[test]
    fn hangul_that_claims_one_cell_fills_two() {
        let s = set(20);
        let cell = s.cell_size();
        let mut r = Raster::new(Box::new(s), cell);
        r.resize(8 * cell.w, 2 * cell.h);
        let mut t = Terminal::new(r).unwrap();
        t.draw(|f| {
            f.buffer_mut()
                .set_string(2, 0, "가", Style::new().fg(Color::White).bg(Color::Blue));
        })
        .unwrap();
        let r = t.backend();
        let (w, _) = r.px_size();
        let ink = |x0: u32, x1: u32| {
            (0..cell.h)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| r.pixels()[(y * w + x) as usize] == 0xFFFFFF)
                .count()
        };
        assert!(ink(2 * cell.w, 3 * cell.w) > 0, "left cell");
        assert!(ink(3 * cell.w, 4 * cell.w) > 0, "right cell");
        assert_eq!(ink(0, 2 * cell.w), 0);
        assert_eq!(ink(4 * cell.w, 8 * cell.w), 0, "nothing past the box");
    }

    /// The fonts on this machine, when there are any: the cell must come out
    /// the way the old renderer computed it, and Hangul must fit its box.
    #[test]
    fn installed_fonts_give_sane_cells() {
        let env = |k: &str| std::env::var(k).ok();
        let (local, system) = super::super::font::font_dirs(&env);
        for dir in [local, system].into_iter().flatten() {
            for name in ["D2KodingLigatureNerdFontMono-Regular.ttf", "consola.ttf"] {
                let Ok(data) = std::fs::read(dir.join(name)) else {
                    continue;
                };
                let s = FontSet::new(vec![data], vec![], 24).unwrap();
                let cell = s.cell_size();
                assert!(
                    cell.w > 6 && cell.w < 24 && cell.h == 24,
                    "{name}: {cell:?}"
                );
                if let Some(g) = s.glyph('가', false, 1.0) {
                    assert!(g.bitmap.w <= 2 * cell.w + 2, "{name}: {}", g.bitmap.w);
                }
            }
        }
    }
}
