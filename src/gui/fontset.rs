//! Outlines from the user's font files, through ab_glyph. No shaping: a glyph
//! is looked up by character and rasterized at its natural size from the font's
//! own units, with the baseline of the main font.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};

use ab_glyph::{Font, FontVec, GlyphId, PxScale, ScaleFont, VariableFont, point};
use anyhow::anyhow;
use unicode_width::UnicodeWidthChar;

use super::font::{FONT_ENV, Face, pick_face};
use super::glyphs::{Glyph, GlyphSource};
use super::grid::{CellSize, MIN_FONT_PX, cell_width_px};
use super::mask::Mask;

/// A glyph bitmap is at most this many font heights on a side.
const MAX_SIDE: u32 = 8;

/// Faces of a collection that are looked at.
const MAX_FACES: u32 = 256;

/// How the fallback's files are read.
pub type ReadFont = Box<dyn Fn(&Path) -> std::io::Result<Vec<u8>>>;

/// The fallback font, read on first use (once; a failure is remembered too).
struct Lazy {
    /// The files to try, best first.
    paths: Vec<PathBuf>,
    read: ReadFont,
    warn: Box<dyn Fn(String)>,
    font: OnceCell<Option<FontVec>>,
}

/// What a fallback is for: a character of simplified Chinese, which the font
/// in the program does not have.
const LACKED: char = '这';

impl Lazy {
    /// The first of the files that is a font with [`LACKED`]; `warn` is told of
    /// each one before it. No file is read twice.
    fn load(&self) -> Option<FontVec> {
        self.paths.iter().find_map(|path| {
            let font = (self.read)(path)
                .map_err(|e| e.to_string())
                .and_then(|data| parse_font(data).map_err(Unfit::reason))
                .and_then(|font| {
                    if unpanicked(|| Some(draws(&font, LACKED))) == Some(true) {
                        Ok(font)
                    } else {
                        Err(crate::tr!(
                            "중국어 글자가 없는 글꼴",
                            "a font without Chinese characters"
                        ))
                    }
                });
            font.map_err(|why| {
                let file = path.display();
                (self.warn)(crate::tr!(
                    "{file}: {why}, 건너뜁니다",
                    "{file}: {why}, skipped"
                ));
            })
            .ok()
        })
    }
}

/// Whether `ch` puts anything on screen: controls, spaces and zero-width
/// characters never need a fallback font.
fn visible(ch: char) -> bool {
    !ch.is_whitespace() && !ch.is_control() && ch.width().is_some_and(|w| w > 0)
}

/// Why a file is not used as a font.
#[derive(Debug, Clone, Copy)]
enum Unfit {
    NotAFont,
    /// A table ends past the end of the file.
    CutShort,
    /// No `m` with a shape.
    NoText,
    /// A cell as wide as its `m` would be under a pixel.
    TooNarrow,
}

impl Unfit {
    fn reason(self) -> String {
        match self {
            Self::NotAFont => crate::tr!("글꼴이 아닙니다", "not a font"),
            Self::CutShort => crate::tr!("파일이 잘렸습니다", "the file is cut short"),
            Self::NoText => crate::tr!(
                "칸 크기를 정할 'm' 글자가 없습니다",
                "no 'm' to size the cells by"
            ),
            Self::TooNarrow => crate::tr!("글자 폭이 너무 좁습니다", "too narrow to draw with"),
        }
    }
}

/// Parse a font file; of a collection, the face [`pick_face`] names; of a
/// variable font, the regular weight.
fn parse_font(data: Vec<u8>) -> Result<FontVec, Unfit> {
    checked(|| {
        let index = face_index(&data);
        let mut font = parse_face(data, index)?;
        // a variable font's default instance need not be the regular one; a
        // static font has no such axis and stays as it is
        font.set_variation(b"wght", 400.0);
        Ok(font)
    })
}

/// Face `index` of a font file that has all of its tables. The parser just
/// leaves out a table that does not lie inside the file, so a cut-off file
/// would pass and draw blanks. Padding after the last table is not required.
fn parse_face(data: Vec<u8>, index: u32) -> Result<FontVec, Unfit> {
    let face = ttf_parser::RawFace::parse(&data, index).map_err(|_| Unfit::NotAFont)?;
    let whole = face
        .table_records
        .into_iter()
        .all(|t| u64::from(t.offset) + u64::from(t.length) <= data.len() as u64);
    if !whole {
        return Err(Unfit::CutShort);
    }
    FontVec::try_from_vec_and_index(data, index).map_err(|_| Unfit::NotAFont)
}

/// A corrupt file must not take the window down: the font parser asserts on
/// some of them (debug builds).
fn unpanicked<T>(parse: impl FnOnce() -> Option<T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(parse))
        .ok()
        .flatten()
}

/// [`unpanicked`] for a check that gives its reason: a panic means the file is
/// no font.
fn checked<T>(check: impl FnOnce() -> Result<T, Unfit>) -> Result<T, Unfit> {
    unpanicked(|| Some(check())).unwrap_or(Err(Unfit::NotAFont))
}

/// Whether `font` can size the cells: it has an `m` with a shape, and a width
/// of a pixel or more at every font height (the display scale is not known yet
/// when fonts are chosen).
fn sizes_cells(font: &FontVec) -> Result<(), Unfit> {
    let m = font.glyph_id('m');
    if m.0 == 0 || font.height_unscaled() <= 0.0 || font.outline(m).is_none() {
        return Err(Unfit::NoText);
    }
    let advance = font.h_advance_unscaled(m);
    if cell_width_px(advance, font.height_unscaled(), MIN_FONT_PX) == 0 {
        return Err(Unfit::TooNarrow);
    }
    Ok(())
}

/// Whether `font` has `ch`, with an advance and a shape.
fn draws(font: &FontVec, ch: char) -> bool {
    let id = font.glyph_id(ch);
    id.0 != 0
        && font.height_unscaled() > 0.0
        && font.h_advance_unscaled(id) > 0.0
        && font.outline(id).is_some()
}

/// A font for the cells from the bytes of a file, taken as it is (face 0, the
/// default instance); the reason when it cannot draw text.
pub fn load_font(data: Vec<u8>) -> Result<FontVec, String> {
    checked(|| parse_face(data, 0))
        .and_then(|font| checked(|| sizes_cells(&font)).map(|()| font))
        .map_err(Unfit::reason)
}

/// The bytes of a font file. A directory, a pipe or a device is not read.
pub fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    // asked first: reading a pipe would wait for a writer
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other(crate::tr!(
            "파일이 아닙니다",
            "not a file"
        )));
    }
    std::fs::read(path)
}

/// The font in the program: D2Coding of Nerd Fonts, unchanged (see
/// `assets/fonts/README.md`). It has every Hangul syllable, kana, some 7,700
/// Hanja, the file icons and the symbols hdir draws.
const REGULAR: &[u8] =
    include_bytes!("../../assets/fonts/D2KodingLigatureNerdFontMono-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../assets/fonts/D2KodingLigatureNerdFontMono-Bold.ttf");

/// The fonts loaded at the start.
pub struct MainFonts {
    /// Fallback order; the first one sizes the cells.
    pub regular: Vec<FontVec>,
    /// Bold faces, may be empty (bold is then faked).
    pub bold: Vec<FontVec>,
}

/// The font in the program, after the file the user named (`custom`) when that
/// one can draw text; `warn` is told when it cannot.
pub fn load_main(
    custom: Option<&Path>,
    read: &dyn Fn(&Path) -> std::io::Result<Vec<u8>>,
    warn: &mut dyn FnMut(String),
) -> Result<MainFonts, String> {
    let users = custom.and_then(|path| {
        read(path)
            .map_err(|e| e.to_string())
            .and_then(load_font)
            .map_err(|why| {
                let file = path.display();
                warn(crate::tr!(
                    "{FONT_ENV}: {file}: {why}, 기본 글꼴을 씁니다",
                    "{FONT_ENV}: {file}: {why}, using the built-in font"
                ));
            })
            .ok()
    });
    let own = load_font(REGULAR.to_vec())?;
    Ok(match users {
        // bold is drawn from the user's font, not taken from another family
        Some(users) => MainFonts {
            regular: vec![users, own],
            bold: Vec::new(),
        },
        None => MainFonts {
            regular: vec![own],
            bold: vec![load_font(BOLD.to_vec())?],
        },
    })
}

/// 0 for a plain font file.
fn face_index(data: &[u8]) -> u32 {
    let Some(count) = ttf_parser::fonts_in_collection(data) else {
        return 0;
    };
    // the count comes from the file: not to be trusted
    let faces: Vec<Face> = (0..count.min(MAX_FACES))
        .map(|i| describe(data, i))
        .collect();
    pick_face(&faces)
}

fn describe(data: &[u8], index: u32) -> Face {
    let Ok(face) = ttf_parser::Face::parse(data, index) else {
        // never preferred over a face that can be read
        return Face {
            family: String::new(),
            weight: u16::MAX,
            italic: true,
        };
    };
    let family: Vec<String> = face
        .names()
        .into_iter()
        .filter(|n| {
            matches!(
                n.name_id,
                ttf_parser::name_id::FAMILY | ttf_parser::name_id::TYPOGRAPHIC_FAMILY
            )
        })
        .filter_map(|n| n.to_string())
        .collect();
    Face {
        family: family.join(" "),
        weight: face.weight().to_number(),
        italic: face.is_italic() || face.is_oblique(),
    }
}

/// Pixels from the top of a cell `px` high to the baseline of `main`.
fn baseline_px(main: &FontVec, px: u32) -> i32 {
    (main.ascent_unscaled() * px as f32 / main.height_unscaled()).round() as i32
}

pub struct FontSet {
    /// Fallback order; the first one sets the baseline.
    regular: Vec<FontVec>,
    bold: Vec<FontVec>,
    /// The last resort, read when first needed.
    lazy: Option<Lazy>,
    /// Font height in pixels: the height of a cell.
    px: u32,
    baseline: i32,
}

impl FontSet {
    /// Parse the font files (a collection's regular face). Files that are not
    /// fonts are skipped; it is an error when no regular font is left.
    pub fn new(regular: Vec<Vec<u8>>, bold: Vec<Vec<u8>>, px: u32) -> anyhow::Result<Self> {
        let parse = |files: Vec<Vec<u8>>| -> Vec<FontVec> {
            files
                .into_iter()
                .filter_map(|data| parse_font(data).ok())
                .collect()
        };
        Self::from_fonts(parse(regular), parse(bold), px)
    }

    /// A set of fonts already loaded (see [`load_main`]); it is an error
    /// when there is no regular one.
    pub fn from_fonts(regular: Vec<FontVec>, bold: Vec<FontVec>, px: u32) -> anyhow::Result<Self> {
        let main = regular
            .first()
            .ok_or_else(|| anyhow!("the main font cannot be parsed"))?;
        let baseline = baseline_px(main, px);
        Ok(Self {
            regular,
            bold,
            lazy: None,
            px,
            baseline,
        })
    }

    /// The cell: as high as the font, as wide as the `m` of the main font (of
    /// its bold face when that is narrower). The fonts after it only lend what
    /// it lacks: they do not change its look.
    pub fn cell_size(&self) -> CellSize {
        let w = self
            .regular
            .first()
            .into_iter()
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

    /// Name the fonts to read, the first fit one of them, when a character is
    /// missing from all the others (Hiragino Sans GB is 23 MB, and hardly any
    /// text needs it). `read` is called at most once for each, on the window
    /// thread, in the middle of a paint: a one-time stall (Apple SD Gothic
    /// Neo, 55 MB, took under 100 ms on a Mac mini) rather than
    /// holding it for text that never asks. A failure is remembered. The font
    /// is not dropped again afterwards: that would mean re-reading it whenever
    /// text needs it.
    pub fn with_fallback(
        mut self,
        paths: Vec<PathBuf>,
        read: ReadFont,
        warn: Box<dyn Fn(String)>,
    ) -> Self {
        self.lazy = Some(Lazy {
            paths,
            read,
            warn,
            font: OnceCell::new(),
        });
        self
    }

    /// `ch` from the lazy fallback, reading it if this is the first time a
    /// visible character needs it.
    fn lookup_fallback(&self, ch: char) -> Option<(&FontVec, GlyphId)> {
        let lazy = self.lazy.as_ref()?;
        if ch.is_whitespace() || ch.is_control() {
            return None;
        }
        let font = if visible(ch) {
            lazy.font.get_or_init(|| lazy.load())
        } else {
            // zero width: use the font if something else already loaded it, but
            // never read 23 MB for a mark
            lazy.font.get()?
        }
        .as_ref()?;
        let id = font.glyph_id(ch);
        (id.0 != 0).then_some((font, id))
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
                // an odd font (or a huge scale) must not cost megabytes
                let cap = MAX_SIDE * self.px;
                if w > cap || h > cap {
                    return Mask::empty();
                }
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

    fn rescale(&mut self, px: u32) -> Option<CellSize> {
        let old = std::mem::replace(&mut self.px, px);
        let cell = self.cell_size();
        if cell.w == 0 {
            self.px = old;
            return None;
        }
        // `new` made sure there is a main font
        self.baseline = baseline_px(&self.regular[0], px);
        Some(cell)
    }

    fn has(&self, ch: char) -> bool {
        self.regular.iter().any(|f| f.glyph_id(ch).0 != 0) || self.lookup_fallback(ch).is_some()
    }

    fn glyph(&self, ch: char, bold: bool, scale: f32) -> Option<Glyph> {
        let has = |font: &FontVec| {
            let id = font.glyph_id(ch);
            (id.0 != 0).then_some(id)
        };
        if bold && let Some((font, id)) = self.bold.iter().find_map(|f| Some((f, has(f)?))) {
            return Some(self.rasterize(font, id, scale, true));
        }
        let (font, id) = self
            .regular
            .iter()
            .find_map(|f| Some((f, has(f)?)))
            .or_else(|| self.lookup_fallback(ch))?;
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
        tiny_font_for('m')
    }

    /// The same font whose square glyph is for `first` instead of `m`.
    fn tiny_font_for(first: char) -> Vec<u8> {
        tiny_font_with(&[first])
    }

    /// The same font with the square glyph for each of `chars` (ascending,
    /// all below U+AC00) and the Hangul rectangle for U+AC00.
    fn tiny_font_with(chars: &[char]) -> Vec<u8> {
        tiny_font_named(chars, '가', None)
    }

    /// The same font with the Hangul rectangle for `hangul` and, if given, a
    /// family name.
    fn tiny_font_named(chars: &[char], hangul: char, family: Option<&str>) -> Vec<u8> {
        let hangul = hangul as i32;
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
        // one segment per character, then Hangul, then the end marker
        let mut starts: Vec<i32> = chars.iter().map(|&c| c as i32).collect();
        starts.extend([hangul, 0xFFFF]);
        let mut deltas: Vec<i32> = chars.iter().map(|&c| 1 - c as i32).collect();
        deltas.extend([2 - hangul, 1]);
        let segs = starts.len() as i32;
        let entry = segs.ilog2() as i32;
        let search = 2 * (1 << entry);
        let mut sub = Vec::new();
        for v in [
            4,
            16 + 8 * segs,
            0,
            2 * segs,
            search,
            entry,
            2 * segs - search,
        ] {
            be16(&mut sub, v);
        }
        for &end in &starts {
            be16(&mut sub, end);
        }
        be16(&mut sub, 0);
        for &start in &starts {
            be16(&mut sub, start);
        }
        for &delta in &deltas {
            be16(&mut sub, delta);
        }
        for _ in 0..segs {
            be16(&mut sub, 0);
        }
        let mut cmap = Vec::new();
        for v in [0, 1, 3, 1] {
            be16(&mut cmap, v);
        }
        be32(&mut cmap, 12);
        cmap.extend_from_slice(&sub);

        let mut tables = vec![
            (*b"cmap", cmap),
            (*b"glyf", glyf),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
        ];
        if let Some(family) = family {
            let text: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let mut name = Vec::new();
            // one record: Windows, Unicode BMP, English, family
            for v in [0, 1, 18, 3, 1, 0x409, 1, text.len() as i32, 0] {
                be16(&mut name, v);
            }
            name.extend_from_slice(&text);
            tables.push((*b"name", name));
        }
        tables.sort_by_key(|t| t.0);
        let mut out = Vec::new();
        be32(&mut out, 0x0001_0000);
        // search hints: nothing reads them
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

    /// `tiny_font` as a variable font: its `wght` axis runs from 100 (the
    /// default) to 900, where the square is 800 units wider.
    fn tiny_variable_font() -> Vec<u8> {
        let be = |values: &[i32]| -> Vec<u8> {
            values
                .iter()
                .flat_map(|&v| (v as u16).to_be_bytes())
                .collect()
        };
        let mut fvar = be(&[1, 0, 16, 2, 1, 20, 0, 8]);
        fvar.extend_from_slice(b"wght");
        // min, default, max as 16.16; flags, name
        fvar.extend(be(&[100, 0, 100, 0, 900, 0, 0, 256]));
        // version, one axis, no shared tuples, 3 glyphs, short offsets
        let mut gvar = be(&[1, 0, 1, 0, 0, 28, 3, 0, 0, 28]);
        // only glyph 1 varies: 30 bytes
        gvar.extend(be(&[0, 0, 15, 15]));
        // one tuple at the axis maximum, with its own (all) points
        gvar.extend(be(&[1, 10, 19, 0xA000, 0x4000]));
        gvar.push(0);
        // 4 points and 4 phantom points: x deltas as words, y deltas zero
        gvar.push(0x47);
        gvar.extend(be(&[0, 800, 800, 0, 0, 0, 0, 0]));
        gvar.extend([0x87, 0]);
        with_tables(tiny_font(), &[(*b"fvar", fvar), (*b"gvar", gvar)])
    }

    /// `font` with more tables.
    fn with_tables(font: Vec<u8>, more: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let word = |at: usize| u32::from_be_bytes(font[at..at + 4].try_into().unwrap()) as usize;
        let count = u16::from_be_bytes([font[4], font[5]]) as usize;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = (0..count)
            .map(|i| {
                let at = 12 + 16 * i;
                let (offset, len) = (word(at + 8), word(at + 12));
                let tag = font[at..at + 4].try_into().unwrap();
                (tag, font[offset..offset + len].to_vec())
            })
            .collect();
        tables.extend_from_slice(more);
        tables.sort_by_key(|t| t.0);
        let mut out = font[..4].to_vec();
        for v in [tables.len() as u16, 0, 0, 0] {
            out.extend(v.to_be_bytes());
        }
        let mut offset = 12 + 16 * tables.len();
        for (tag, data) in &tables {
            out.extend_from_slice(tag);
            for v in [0, offset as u32, data.len() as u32] {
                out.extend(v.to_be_bytes());
            }
            offset += data.len().div_ceil(4) * 4;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(4) * 4, 0);
        }
        out
    }

    #[test]
    fn a_variable_font_is_drawn_at_the_regular_weight() {
        let width = |s: &FontSet| s.glyph('m', false, 1.0).unwrap().bitmap.w;
        // wght 400 is 3/8 of the way: 500 + 300 units at 20 / 1000
        let s = FontSet::new(vec![tiny_variable_font()], vec![], 20).unwrap();
        assert_eq!(width(&s), 16);
        assert_eq!(width(&set(20)), 10, "a static font is untouched");
    }

    /// A font collection of the given fonts.
    fn collection(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut at = 12 + 4 * fonts.len();
        let mut offsets = Vec::new();
        let mut body = Vec::new();
        for font in fonts {
            let mut font = font.clone();
            // table offsets count from the start of the file
            let tables = u16::from_be_bytes([font[4], font[5]]) as usize;
            for t in 0..tables {
                let o = 12 + 16 * t + 8;
                let old = u32::from_be_bytes(font[o..o + 4].try_into().unwrap());
                font[o..o + 4].copy_from_slice(&(old + at as u32).to_be_bytes());
            }
            offsets.extend_from_slice(&(at as u32).to_be_bytes());
            at += font.len();
            body.extend(font);
        }
        let mut out = b"ttcf".to_vec();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
        out.extend(offsets);
        out.extend(body);
        out
    }

    #[test]
    fn the_korean_face_of_a_collection_is_loaded() {
        let ttc = collection(&[
            tiny_font_named(&['m'], LACKED, Some("Test CJK JP")),
            tiny_font_named(&['m', 'x'], LACKED, Some("Test CJK KR")),
        ]);
        let s = FontSet::new(vec![ttc.clone()], vec![], 20).unwrap();
        assert!(s.has('x'), "the main font");
        let s = FontSet::new(vec![tiny_font()], vec![], 20)
            .unwrap()
            .with_fake(Box::new(move || Some(ttc.clone())));
        assert!(s.has('x'), "the fallback");
    }

    #[test]
    fn the_users_file_is_loaded_as_it_is() {
        let ttc = collection(&[
            tiny_font_named(&['m'], LACKED, Some("Test CJK JP")),
            tiny_font_named(&['m', 'x'], LACKED, Some("Test CJK KR")),
        ]);
        let set = |data: Vec<u8>| {
            let font = load_font(data).expect("a font");
            FontSet::from_fonts(vec![font], vec![], 20).unwrap()
        };
        let width = |s: &FontSet| s.glyph('m', false, 1.0).unwrap().bitmap.w;
        // face 0 of a collection, the default instance of a variable font
        assert!(!set(ttc.clone()).has('x'));
        assert_eq!(width(&set(tiny_variable_font())), 10);
        // the face of an installed fallback is picked
        let s = set(tiny_font()).with_fake(Box::new(move || Some(ttc.clone())));
        assert!(s.has('x'));
    }

    #[test]
    fn a_font_that_cannot_draw_text_is_refused() {
        let mut truncated = tiny_font();
        truncated.truncate(truncated.len() / 2);
        assert!(load_font(tiny_font()).is_ok());
        for bad in [b"not a font".to_vec(), Vec::new(), truncated] {
            assert!(load_font(bad.clone()).is_err());
            assert!(parse_font(bad).is_err());
        }
        // it parses, but there is no `m` to size the cells by
        assert!(load_font(tiny_font_for('x')).is_err());
    }

    /// `tiny_font` with a table nothing needs at the end, the file cut in the
    /// middle of it: it parses and draws `m`.
    fn cut_font() -> Vec<u8> {
        let mut font = with_tables(tiny_font(), &[(*b"zzzz", vec![7; 64])]);
        font.truncate(font.len() - 32);
        font
    }

    #[test]
    fn a_font_with_a_table_cut_off_is_refused() {
        // the premise: the parser accepts it and `m` is there
        let parsed = FontVec::try_from_vec_and_index(cut_font(), 0).expect("parses");
        assert!(sizes_cells(&parsed).is_ok());
        let whole = with_tables(tiny_font(), &[(*b"zzzz", vec![7; 64])]);
        assert!(load_font(whole.clone()).is_ok());
        assert!(parse_font(whole).is_ok());
        // in a collection, the face that is loaded counts
        for bad in [cut_font(), collection(&[cut_font()])] {
            assert!(load_font(bad.clone()).is_err());
            assert!(parse_font(bad).is_err());
        }
        assert!(FontSet::new(vec![cut_font()], vec![], 20).is_err());
    }

    #[test]
    fn only_the_tables_of_the_chosen_face_are_checked() {
        // the last face of the collection is cut, the one loaded is whole
        let whole = tiny_font_named(&['m'], '가', Some("Test CJK KR"));
        let other = with_tables(
            tiny_font_named(&['m'], '가', Some("Test CJK JP")),
            &[(*b"zzzz", vec![7; 64])],
        );
        let mut ttc = collection(&[whole, other]);
        ttc.truncate(ttc.len() - 32);
        assert!(load_font(ttc.clone()).is_ok());
        assert!(parse_font(ttc).is_ok());
    }

    #[test]
    fn a_table_that_ends_at_the_end_of_the_file_needs_no_padding() {
        let mut font = with_tables(tiny_font(), &[(*b"zzzz", vec![7; 62])]);
        font.truncate(font.len() - 2);
        assert!(load_font(font).is_ok());
    }

    /// `tiny_font` whose glyphs all advance by `units` (of 1000 to the font
    /// height).
    fn tiny_font_advancing(units: u16) -> Vec<u8> {
        let mut font = tiny_font();
        let face = ttf_parser::RawFace::parse(&font, 0).unwrap();
        let at = face
            .table_records
            .into_iter()
            .find(|t| t.tag == ttf_parser::Tag::from_bytes(b"hmtx"))
            .unwrap()
            .offset as usize;
        for glyph in 0..3 {
            font[at + 4 * glyph..][..2].copy_from_slice(&units.to_be_bytes());
        }
        font
    }

    #[test]
    fn a_font_whose_cell_would_have_no_width_is_refused() {
        // at the smallest font height, 99 units are less than a pixel
        assert!(load_font(tiny_font_advancing(99)).is_err());
        let font = load_font(tiny_font_advancing(100)).expect("one pixel");
        let mut s = FontSet::from_fonts(vec![font], vec![], 20).unwrap();
        for scale in [0.1, 1.0, 100.0] {
            assert!(
                s.rescale(crate::gui::grid::font_px(crate::gui::grid::FONT, scale))
                    .is_some()
            );
        }
    }

    #[test]
    fn the_reason_a_font_is_refused_matches_the_cause() {
        use crate::i18n::{Lang, with_lang};
        let mut cut_in_half = tiny_font();
        cut_in_half.truncate(cut_in_half.len() / 2);
        let causes = [
            (b"not a font".to_vec(), "글꼴이 아닙니다", "not a font"),
            (cut_font(), "잘렸습니다", "cut short"),
            (cut_in_half, "잘렸습니다", "cut short"),
            (tiny_font_advancing(99), "너무 좁습니다", "too narrow"),
            (tiny_font_for('x'), "'m'", "no 'm'"),
        ];
        for (data, ko, en) in &causes {
            for (lang, word) in [(Lang::Ko, ko), (Lang::En, en)] {
                let why = with_lang(lang, || load_font(data.clone()).err());
                let why = why.expect("refused");
                assert!(why.contains(word), "{word}: {why}");
            }
        }
    }

    #[test]
    fn the_face_that_would_be_drawn_is_the_one_checked() {
        // a whole JP face first, then the KR face, which is picked, with a
        // table cut off
        let jp = tiny_font_named(&['m'], '가', Some("Test CJK JP"));
        let kr = with_tables(
            tiny_font_named(&['m'], '가', Some("Test CJK KR")),
            &[(*b"zzzz", vec![7; 64])],
        );
        let mut ttc = collection(&[jp, kr]);
        ttc.truncate(ttc.len() - 32);
        assert_eq!(face_index(&ttc), 1, "the premise");
        assert!(parse_font(ttc.clone()).is_err());
        // as it is, face 0 is drawn, which is whole
        assert!(load_font(ttc).is_ok());
    }

    #[test]
    fn a_directory_is_not_read_as_a_font() {
        let tmp = tempfile::tempdir().unwrap();
        let why = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            read_file(tmp.path()).unwrap_err().to_string()
        });
        assert!(why.contains("not a file"), "{why}");
    }

    /// The main fonts with the user's file `custom`, and what was said.
    fn main_with(custom: Option<&Path>) -> (MainFonts, Vec<String>) {
        let mut warnings = Vec::new();
        let fonts = load_main(custom, &read_file, &mut |w| warnings.push(w));
        (fonts.expect("the font in the program"), warnings)
    }

    /// Every character of a string literal `\u{…}` in `source`.
    fn escapes(source: &str) -> Vec<char> {
        source
            .split("\\u{")
            .skip(1)
            .filter_map(|rest| u32::from_str_radix(rest.split('}').next()?, 16).ok())
            .filter_map(char::from_u32)
            .collect()
    }

    #[test]
    fn the_font_in_the_program_draws_hangul_the_icons_and_the_symbols() {
        let (fonts, warnings) = main_with(None);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!((fonts.regular.len(), fonts.bold.len()), (1, 1));
        let icons = include_str!("../icons.rs");
        let icons = escapes(&icons[..icons.find("#[cfg(test)]").unwrap()]);
        assert!(icons.len() > 40, "{}", icons.len());
        // the symbols of the menus, lists and turning dots
        // and kana and Hanja
        let symbols = "あア漢語·…→←↑↓▸▾✓★●○×│─⣷⣯⣟⡿⢿⣻⣽⣾";
        // no installed font helps: there is no fallback in this set
        let set = FontSet::from_fonts(fonts.regular, fonts.bold, 20).unwrap();
        for ch in (' '..='~')
            .chain('가'..='힣')
            .chain(icons)
            .chain(symbols.chars())
        {
            assert!(set.has(ch), "U+{:04X}", ch as u32);
        }
        // the fallback is chosen by what this one lacks
        assert!(!set.has(LACKED));
        for ch in ['m', '한'] {
            let bold = set.glyph(ch, true, 1.0).expect("bold");
            assert!(bold.native_bold, "{ch}");
        }
        let cell = set.cell_size();
        assert!(cell.w > 6 && cell.w < 20 && cell.h == 20, "{cell:?}");
        for ch in ['가', '힣'] {
            let w = set.glyph(ch, false, 1.0).unwrap().bitmap.w;
            assert!(w <= 2 * cell.w + 2, "{ch}: {w}");
        }
    }

    #[test]
    fn the_license_of_the_font_goes_with_it() {
        let text = include_str!("../../assets/fonts/OFL.txt");
        assert!(text.contains("NAVER Corporation"));
        assert!(text.contains("SIL OPEN FONT LICENSE Version 1.1"));
    }

    #[test]
    fn the_users_font_comes_first_and_the_one_in_the_program_helps_out() {
        let tmp = tempfile::tempdir().unwrap();
        let mine = tmp.path().join("내 글꼴.ttf");
        // wider than the font in the program: 600 units of 1000
        std::fs::write(&mine, tiny_font()).unwrap();
        let (fonts, warnings) = main_with(Some(&mine));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(fonts.bold.is_empty(), "no bold of another family");
        let mut set = FontSet::from_fonts(fonts.regular, fonts.bold, 20).unwrap();
        // the cell and the baseline are those of the user's font, also after
        // the letter size changed
        assert_eq!(set.cell_size(), CellSize { w: 12, h: 20 });
        assert_eq!(set.baseline(), 16);
        assert_eq!(set.rescale(40), Some(CellSize { w: 24, h: 40 }));
        assert_eq!(set.baseline(), 32);
        assert_eq!(set.rescale(20), Some(CellSize { w: 12, h: 20 }));
        assert_eq!(set.glyph('m', false, 1.0).unwrap().bitmap.w, 10);
        // what it lacks comes from the font in the program
        for ch in ['x', '힣', '\u{f07b}'] {
            assert!(set.glyph(ch, false, 1.0).is_some(), "{ch:?}");
        }
    }

    #[test]
    fn a_users_file_that_cannot_be_used_gives_way_with_a_note() {
        use crate::i18n::{Lang, with_lang};
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, data: Vec<u8>| {
            let path = tmp.path().join(name);
            std::fs::write(&path, data).unwrap();
            path
        };
        for bad in [
            tmp.path().join("없음.ttf"),
            tmp.path().to_path_buf(),
            file("글.ttf", b"hello".to_vec()),
            file("cut.ttf", cut_font()),
            file("narrow.ttf", tiny_font_advancing(1)),
        ] {
            for (lang, word) in [
                (Lang::Ko, "기본 글꼴을 씁니다"),
                (Lang::En, "using the built-in font"),
            ] {
                let (fonts, warnings) = with_lang(lang, || main_with(Some(&bad)));
                assert_eq!((fonts.regular.len(), fonts.bold.len()), (1, 1));
                assert_eq!(warnings.len(), 1, "{warnings:?}");
                assert!(warnings[0].starts_with(FONT_ENV), "{warnings:?}");
                assert!(warnings[0].contains(&bad.display().to_string()));
                assert!(warnings[0].ends_with(word), "{warnings:?}");
            }
        }
    }

    /// A set with these fallback files (`None`: cannot be read), and what was
    /// read and said.
    type Notes = std::rc::Rc<std::cell::RefCell<Vec<String>>>;
    fn with_files(files: Vec<(&str, Option<Vec<u8>>)>) -> (FontSet, Notes, Notes) {
        let (reads, warnings) = (Notes::default(), Notes::default());
        let paths = files.iter().map(|f| PathBuf::from(f.0)).collect();
        let files: std::collections::HashMap<PathBuf, Option<Vec<u8>>> =
            files.into_iter().map(|(p, d)| (p.into(), d)).collect();
        let (read, warned) = (reads.clone(), warnings.clone());
        let set = set(20).with_fallback(
            paths,
            Box::new(move |p| {
                read.borrow_mut().push(p.display().to_string());
                files[p]
                    .clone()
                    .ok_or_else(|| std::io::Error::other("unread"))
            }),
            Box::new(move |w| warned.borrow_mut().push(w)),
        );
        (set, reads, warnings)
    }

    #[test]
    fn a_broken_fallback_gives_way_to_the_next_with_one_note_each() {
        let (s, reads, warnings) = with_files(vec![
            ("못 읽음 'a'.ttf", None),
            ("garbage.ttf", Some(b"ttcf garbage".to_vec())),
            // parses, but has nothing to add
            ("latin.ttf", Some(tiny_font_named(&['x'], '가', None))),
            ("cut.ttf", Some(cut_font())),
            ("good.ttf", Some(tiny_fallback(&['x']))),
            ("unused.ttf", Some(tiny_fallback(&['q']))),
        ]);
        assert!(reads.borrow().is_empty());
        assert!(s.has('x'));
        assert!(s.has(LACKED) && s.glyph('x', true, 1.0).is_some());
        assert!(!s.has('q'));
        let tried = [
            "못 읽음 'a'.ttf",
            "garbage.ttf",
            "latin.ttf",
            "cut.ttf",
            "good.ttf",
        ];
        assert_eq!(*reads.borrow(), tried);
        let warnings = warnings.borrow();
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        for (note, name) in warnings.iter().zip(tried) {
            assert!(note.starts_with(name), "{note}");
        }
    }

    #[test]
    fn when_no_fallback_is_good_each_is_read_once() {
        let (s, reads, warnings) = with_files(vec![
            ("a.ttf", Some(b"no".to_vec())),
            ("b.ttf", Some(tiny_font())),
        ]);
        for _ in 0..3 {
            assert!(!s.has('x'));
            assert!(s.glyph('x', false, 1.0).is_none());
        }
        assert_eq!(reads.borrow().len(), 2);
        assert_eq!(warnings.borrow().len(), 2);
    }

    #[test]
    fn a_corrupt_lazy_fallback_leaves_boxes() {
        let s = set(20).with_fake(Box::new(|| Some(b"ttcf garbage".to_vec())));
        assert!(!s.has('x'));
        assert!(s.glyph('x', false, 1.0).is_none());
        assert!(s.has('m'));
    }

    /// A fallback that is one file in memory.
    trait Fake {
        fn with_fake(self, load: Box<dyn Fn() -> Option<Vec<u8>>>) -> Self;
    }

    impl Fake for FontSet {
        fn with_fake(self, load: Box<dyn Fn() -> Option<Vec<u8>>>) -> Self {
            self.with_fallback(
                vec![PathBuf::from("fake")],
                Box::new(move |_| load().ok_or_else(|| std::io::Error::other("unread"))),
                Box::new(|_| {}),
            )
        }
    }

    /// A fake font fit to be a fallback: `chars` and [`LACKED`].
    fn tiny_fallback(chars: &[char]) -> Vec<u8> {
        tiny_font_named(chars, LACKED, None)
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

    /// A fallback font that has `x` (and Chinese) and counts how often it is read.
    fn with_counting_fallback(ok: bool) -> (FontSet, std::rc::Rc<std::cell::Cell<usize>>) {
        let loads = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = loads.clone();
        let set = set(20).with_fake(Box::new(move || {
            counter.set(counter.get() + 1);
            ok.then(|| tiny_fallback(&['x']))
        }));
        (set, loads)
    }

    #[test]
    fn the_fallback_is_not_read_while_the_first_fonts_have_everything() {
        let (s, loads) = with_counting_fallback(true);
        for ch in ['m', '가'] {
            assert!(s.has(ch));
            assert!(s.glyph(ch, false, 1.0).is_some());
            assert!(s.glyph(ch, true, 1.0).is_some());
        }
        assert_eq!(loads.get(), 0);
    }

    #[test]
    fn characters_that_draw_nothing_do_not_load_the_fallback() {
        let (s, loads) = with_counting_fallback(true);
        for ch in [
            ' ', '\n', '\t', '\u{200B}', '\u{301}', '\u{FE0F}', '\u{A0}', '\u{7}',
        ] {
            assert!(!s.has(ch), "{ch:?}");
            assert!(s.glyph(ch, false, 1.0).is_none(), "{ch:?}");
        }
        assert_eq!(loads.get(), 0);
    }

    #[test]
    fn a_character_only_the_fallback_has_loads_it_once() {
        let (s, loads) = with_counting_fallback(true);
        assert!(s.has('x'));
        assert_eq!(loads.get(), 1);
        for _ in 0..5 {
            assert!(s.glyph('x', false, 1.0).is_some());
            assert!(s.glyph('x', true, 1.0).is_some());
            assert!(s.has('x'));
        }
        // a character nobody has asks again of the loaded font, not of the file
        assert!(!s.has('q'));
        assert_eq!(loads.get(), 1);
    }

    #[test]
    fn a_zero_width_character_may_use_the_fallback_once_it_is_loaded() {
        let loads = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = loads.clone();
        let s = set(20).with_fake(Box::new(move || {
            counter.set(counter.get() + 1);
            Some(tiny_fallback(&['x', '\u{301}']))
        }));
        // not loaded yet: the mark does not load it, and is not found
        assert!(!s.has('\u{301}'));
        assert!(s.glyph('\u{301}', false, 1.0).is_none());
        assert_eq!(loads.get(), 0);
        // a visible character loads it ...
        assert!(s.has('x'));
        assert_eq!(loads.get(), 1);
        // ... and then the mark comes from it too
        assert!(s.has('\u{301}'));
        assert!(s.glyph('\u{301}', false, 1.0).is_some());
        assert_eq!(loads.get(), 1);
        // spaces and controls are never drawn from it
        assert!(!s.has(' ') && !s.has('\n'));
    }

    #[test]
    fn a_fallback_that_cannot_be_read_is_tried_once() {
        let (s, loads) = with_counting_fallback(false);
        for _ in 0..4 {
            assert!(!s.has('x'));
            assert!(s.glyph('x', false, 1.0).is_none());
            assert!(s.glyph('q', true, 1.0).is_none());
        }
        assert_eq!(loads.get(), 1, "the failure is remembered");
        // the fonts before it still work
        assert!(s.glyph('m', false, 1.0).is_some());
    }

    #[test]
    fn an_absurdly_large_glyph_is_not_rasterized() {
        let s = set(20);
        // 1100 units at a hundred times the size is far beyond any cell
        let g = s.glyph('가', false, 100.0).expect("the font has it");
        assert!(g.bitmap.is_empty(), "{}x{}", g.bitmap.w, g.bitmap.h);
        assert!(!s.glyph('가', false, 2.0).unwrap().bitmap.is_empty());
        assert!(s.has('가') && s.has('m') && !s.has('x'));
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

    /// The fallbacks of this machine, when there are any, pass the
    /// check that they are put through on first use.
    #[test]
    fn an_installed_font_is_accepted_as_a_fallback() {
        use super::super::font::{Os, fallback_files, font_dirs};
        use super::super::fontwalk::{finder, search_folders};
        let os = Os::current();
        let env = |k: &str| std::env::var(k).ok();
        let home = env("HOME").map(PathBuf::from);
        let roots = font_dirs(os, &env, home.as_deref());
        let dirs = search_folders(os, &roots, &mut |_| {});
        let paths = fallback_files(os, &dirs, &finder(os));
        if paths.is_empty() {
            eprintln!("SKIPPED an_installed_font_is_accepted_as_a_fallback: none here");
            return;
        }
        let warnings = Notes::default();
        let warned = warnings.clone();
        let (fonts, _) = main_with(None);
        let own = FontSet::from_fonts(fonts.regular, fonts.bold, 20).unwrap();
        let s = own.with_fallback(
            paths,
            Box::new(read_file),
            Box::new(move |w| warned.borrow_mut().push(w)),
        );
        assert!(s.has(LACKED));
        assert!(warnings.borrow().is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_new_font_height_gives_new_cells_and_baseline() {
        let mut s = set(20);
        assert_eq!(s.rescale(40), Some(CellSize { w: 24, h: 40 }));
        assert_eq!(s.cell_size(), CellSize { w: 24, h: 40 });
        assert_eq!(s.baseline(), set(40).baseline());
        assert_eq!(
            s.glyph('m', false, 1.0).unwrap().advance,
            set(40).glyph('m', false, 1.0).unwrap().advance
        );
        // no usable width: nothing changes
        assert_eq!(s.rescale(0), None);
        assert_eq!(s.cell_size(), CellSize { w: 24, h: 40 });
    }

    #[test]
    fn embedded_font_has_every_os_icon() {
        let face = ttf_parser::Face::parse(REGULAR, 0).expect("embedded regular font");
        for icon in crate::icons::ALL_OS_ICONS {
            let ch = icon.chars().next().expect("icon char");
            let gid = face.glyph_index(ch);
            assert!(
                gid.is_some_and(|g| g.0 != 0),
                "missing glyph U+{:04X} ({icon:?}) in embedded font",
                ch as u32
            );
        }
    }
}
