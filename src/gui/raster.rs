//! The CPU renderer: a ratatui [`Backend`] that keeps a grid of cells and draws
//! them into a `0RGB` pixel buffer. It knows nothing about windows; the window
//! code copies the damaged rectangles to the screen.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::rc::Rc;

use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::{Cell, CellWidth};
use ratatui::layout::{Position, Size};
use ratatui::style::Modifier;
use unicode_segmentation::UnicodeSegmentation;

use super::color::{DEFAULT_BG, blend, dim, resolve};
use super::glyphs::{GlyphSource, Glyphs};
use super::grid::{CellSize, grid_size};
use super::mask::Mask;
use crate::picture_layer::Shown;

#[path = "raster_picture.rs"]
mod overlay;

/// Budget for cached glyph masks (about 4000 two-cell glyphs at 12x24).
pub const CACHE_BYTES: usize = 8 << 20;

/// A rectangle of pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PxRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// What changed since [`Raster::clear_damage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Damage {
    None,
    /// Everything (after a resize, a clear or an invalidate).
    Full,
    Rects(Vec<PxRect>),
}

/// What a cell of the grid is part of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// A one-cell glyph or blank.
    Narrow,
    /// The left cell of a two-cell glyph.
    Head,
    /// The right cell of a two-cell glyph (drawn together with its head).
    Tail,
}

/// Draw one frame of `terminal`, then repaint the cells that clearing a wide
/// glyph blanked and ratatui did not send again: it compares buffers, and a
/// cell that is "a space in this style" in both the old and the new buffer
/// is unchanged to it, however black this renderer made it. The new buffer is
/// the truth for those cells.
///
/// The cursor and the text the input method is making are drawn over the
/// finished picture, and taken off it before the next.
pub fn draw_frame(terminal: &mut Terminal<Raster>, render: impl FnOnce(&mut Frame)) {
    draw_screen(terminal, |f| {
        render(f);
        None
    });
}

/// [`draw_frame`] of a screen with a real picture over its half blocks, the
/// one `render` gives: under the cursor and the composed text.
pub fn draw_screen(
    terminal: &mut Terminal<Raster>,
    render: impl FnOnce(&mut Frame) -> Option<Shown>,
) {
    terminal.backend_mut().lift_cursor();
    let mut picture = None;
    draw_cells(terminal, |f| picture = render(f));
    terminal.backend_mut().lay_picture(picture.as_ref());
    terminal.backend_mut().lay_cursor();
}

fn draw_cells(terminal: &mut Terminal<Raster>, render: impl FnOnce(&mut Frame)) {
    let orphans = Rc::clone(&terminal.backend().orphans);
    let Ok(frame) = terminal.draw(render);
    if orphans.borrow().is_empty() {
        return;
    }
    // a wide glyph went away (scrolling Hangul names does that). Repairing a
    // cell can clear the next glyph, and so on along the row, never to the
    // left: one pass over the whole row reaches the end of any such chain.
    let rows: BTreeSet<u16> = orphans.borrow().iter().map(|&(_, y)| y).collect();
    let area = frame.buffer.area;
    let rows: Vec<(u16, Vec<Cell>)> = rows
        .into_iter()
        .filter(|&y| y < area.height)
        .map(|y| {
            (
                y,
                (0..area.width)
                    .map(|x| frame.buffer[(x, y)].clone())
                    .collect(),
            )
        })
        .collect();
    for (y, cells) in &rows {
        terminal.backend_mut().repair_row(*y, cells);
    }
    orphans.borrow_mut().clear();
}

pub struct Raster {
    glyphs: Glyphs,
    cell: CellSize,
    cols: u16,
    rows: u16,
    px_w: u32,
    px_h: u32,
    pixels: Vec<u32>,
    /// What each cell shows, row by row, to skip cells that did not change.
    cells: Vec<Cell>,
    parts: Vec<Part>,
    /// Per row, the columns `[from, to)` redrawn since the last present.
    dirty: Vec<Option<(u16, u16)>>,
    /// Everything is damaged (after a resize, a clear or an invalidate).
    all_dirty: bool,
    /// Cells blanked because a wide glyph over them went away; see [`draw_frame`].
    orphans: Rc<RefCell<Vec<(u16, u16)>>>,
    /// Where the next letter goes, while the app shows a cursor.
    cursor: Option<(u16, u16)>,
    /// What the input method is still making (a Hangul syllable).
    preedit: String,
    /// The row and the columns `[from, to)` these two are drawn over.
    laid: Option<(u16, u16, u16)>,
    /// The picture that lies over its cells.
    picture: Option<Shown>,
    /// Some of those cells were painted since: the picture goes on again.
    picture_stale: bool,
    fitted: Option<overlay::Fitted>,
    /// Test seam: how many times a picture was scaled.
    pub fits: usize,
}

impl Raster {
    pub fn new(src: Box<dyn GlyphSource>, cell: CellSize) -> Self {
        Self::with_cache_limit(src, cell, CACHE_BYTES)
    }

    pub fn with_cache_limit(src: Box<dyn GlyphSource>, cell: CellSize, limit: usize) -> Self {
        Self {
            glyphs: Glyphs::new(src, cell.w, cell.h, limit),
            cell,
            cols: 0,
            rows: 0,
            px_w: 0,
            px_h: 0,
            pixels: Vec::new(),
            cells: Vec::new(),
            parts: Vec::new(),
            dirty: Vec::new(),
            all_dirty: true,
            orphans: Rc::default(),
            cursor: None,
            preedit: String::new(),
            laid: None,
            picture: None,
            picture_stale: false,
            fitted: None,
            fits: 0,
        }
    }

    /// The text being made, "" for none. True when it is another one: the
    /// picture has to be drawn again.
    pub fn set_preedit(&mut self, text: &str) -> bool {
        let new = self.preedit != text;
        if new {
            self.preedit = text.to_string();
        }
        new
    }

    /// The cell the app's cursor is on.
    pub fn cursor(&self) -> Option<(u16, u16)> {
        self.cursor.filter(|&(x, y)| x < self.cols && y < self.rows)
    }

    /// Size the picture to a `px_w` x `px_h` window. Everything is black and
    /// the whole picture is damaged; the caller clears the terminal so the
    /// next draw sends every cell.
    pub fn resize(&mut self, px_w: u32, px_h: u32) {
        let (cols, rows) = grid_size(px_w, px_h, self.cell);
        self.cols = cols;
        self.rows = rows;
        self.px_w = px_w;
        self.px_h = px_h;
        self.pixels = vec![DEFAULT_BG; px_w as usize * px_h as usize];
        let n = usize::from(cols) * usize::from(rows);
        self.cells = vec![Cell::default(); n];
        self.parts = vec![Part::Narrow; n];
        self.dirty = vec![None; usize::from(rows)];
        self.all_dirty = true;
        self.laid = None;
        self.picture = None;
    }

    /// The font is now `px` pixels high (the display scale changed). Gives
    /// the new cell; the picture keeps its pixel size and is blank, so the
    /// caller clears the terminal as after [`Raster::resize`]. `None` when the
    /// font cannot be that size: nothing changed.
    pub fn rescale(&mut self, px: u32) -> Option<CellSize> {
        let cell = self.glyphs.rescale(px)?;
        self.cell = cell;
        self.resize(self.px_w, self.px_h);
        Some(cell)
    }

    pub fn cell_size(&self) -> CellSize {
        self.cell
    }

    /// Masks held by the glyph cache.
    pub fn cache_len(&self) -> usize {
        self.glyphs.cache_len()
    }

    /// The picture, `px_size().0` pixels per row.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn px_size(&self) -> (u32, u32) {
        (self.px_w, self.px_h)
    }

    /// What was redrawn since the last [`Raster::clear_damage`].
    pub fn damage(&self) -> Damage {
        if self.all_dirty {
            return Damage::Full;
        }
        let rects: Vec<PxRect> = self
            .dirty
            .iter()
            .enumerate()
            .filter_map(|(row, span)| {
                let (from, to) = (*span)?;
                Some(PxRect {
                    x: u32::from(from) * self.cell.w,
                    y: row as u32 * self.cell.h,
                    w: u32::from(to - from) * self.cell.w,
                    h: self.cell.h,
                })
            })
            .collect();
        if rects.is_empty() {
            Damage::None
        } else {
            Damage::Rects(rects)
        }
    }

    /// The picture reached the screen: nothing is damaged any more.
    pub fn clear_damage(&mut self) {
        self.all_dirty = false;
        self.dirty.fill(None);
    }

    /// The screen lost the picture: send everything again.
    pub fn invalidate(&mut self) {
        self.all_dirty = true;
        self.picture_stale = true;
    }

    /// The characters on screen, one line per row (for `HDIR_GUI_DEBUG`).
    pub fn text(&self) -> String {
        let mut out = String::new();
        for y in 0..usize::from(self.rows) {
            for x in 0..usize::from(self.cols) {
                let i = y * usize::from(self.cols) + x;
                if self.parts[i] == Part::Tail {
                    continue;
                }
                let symbol = self.cells[i].symbol();
                out.push_str(if symbol.is_empty() { " " } else { symbol });
            }
            out.push('\n');
        }
        out
    }

    /// Show `cell` at (`x`, `y`), repairing the glyphs it overlaps.
    fn put(&mut self, x: u16, y: u16, cell: &Cell) {
        if x >= self.cols || y >= self.rows {
            return;
        }
        // as many cells as the symbol is wide (two for most, more for odd
        // sequences), as far as the row goes
        let n = cell.cell_width().max(1).min(self.cols - x);
        let want = if n > 1 { Part::Head } else { Part::Narrow };
        let i = usize::from(y) * usize::from(self.cols) + usize::from(x);
        // ratatui also sends the blank behind an emoji with U+FE0F (some
        // terminals fail to clear it); here it is part of the emoji
        if self.parts[i] == Part::Tail && cell.symbol().trim().is_empty() {
            return;
        }
        if self.parts[i] == want && self.cells[i] == *cell {
            return;
        }
        // every glyph this one lands on is cleared whole
        for cx in x..x + n {
            self.clear_glyph(cx, y);
        }
        self.cells[i].clone_from(cell);
        self.parts[i] = want;
        for k in 1..usize::from(n) {
            self.cells[i + k] = Cell::default();
            self.parts[i + k] = Part::Tail;
        }
        self.paint(x, y, u32::from(n));
    }

    /// If the cell at (`x`, `y`) is part of a multi-cell glyph, blank all of it.
    fn clear_glyph(&mut self, x: u16, y: u16) {
        let row = usize::from(y) * usize::from(self.cols);
        if self.parts[row + usize::from(x)] == Part::Narrow {
            return;
        }
        let mut from = x;
        while from > 0 && self.parts[row + usize::from(from)] == Part::Tail {
            from -= 1;
        }
        let mut to = from + 1;
        while to < self.cols && self.parts[row + usize::from(to)] == Part::Tail {
            to += 1;
        }
        for cx in from..to {
            self.blank(cx, y);
            self.orphans.borrow_mut().push((cx, y));
        }
    }

    /// Show `shown` in row `y`, where it differs from the picture.
    fn repair_row(&mut self, y: u16, shown: &[Cell]) {
        let mut x = 0;
        while let Some(cell) = shown.get(usize::from(x)).filter(|_| x < self.cols) {
            self.put(x, y, cell);
            // what lies under the right half of a wide glyph is hidden to
            // ratatui, whatever its buffer holds (a box border)
            x += cell.cell_width().max(1);
        }
    }

    /// An empty default cell at (`x`, `y`).
    fn blank(&mut self, x: u16, y: u16) {
        let i = usize::from(y) * usize::from(self.cols) + usize::from(x);
        self.cells[i] = Cell::default();
        self.parts[i] = Part::Narrow;
        self.paint(x, y, 1);
    }

    /// The columns `[from, to)` of the glyph that covers (`x`, `y`).
    fn glyph_at(&self, x: u16, y: u16) -> (u16, u16) {
        let row = usize::from(y) * usize::from(self.cols);
        let tail = |x: u16| self.parts[row + usize::from(x)] == Part::Tail;
        let from = (0..=x).rev().find(|&x| !tail(x)).unwrap_or(0);
        let to = (from + 1..self.cols).find(|&x| !tail(x));
        (from, to.unwrap_or(self.cols))
    }

    /// Take the cursor off the picture: the cells under it show again.
    fn lift_cursor(&mut self) {
        let Some((y, from, to)) = self.laid.take() else {
            return;
        };
        let mut x = from;
        while x < to {
            let (_, end) = self.glyph_at(x, y);
            self.paint(x, y, u32::from(end - x));
            x = end;
        }
    }

    /// Draw the cursor over the picture, a block in the colours of the cell
    /// swapped; or in its place the text that is being made, underlined.
    fn lay_cursor(&mut self) {
        let Some((x, y)) = self.cursor() else {
            return;
        };
        let row = usize::from(y) * usize::from(self.cols);
        let made: Vec<Cell> = (self.preedit.graphemes(true))
            .filter(|g| !g.contains(char::is_control))
            .map(|g| {
                let mut cell = Cell::default();
                cell.set_symbol(g);
                cell
            })
            .filter(|c| c.cell_width() > 0)
            .collect();
        let (head, end) = self.glyph_at(x, y);
        let mut under = self.cells[row + usize::from(head)].clone();
        if made.is_empty() {
            // a field that draws a block of its own there keeps it, with a
            // line, so that the two do not undo each other
            under.modifier.insert(match under.modifier {
                m if m.contains(Modifier::REVERSED) => Modifier::UNDERLINED,
                _ => Modifier::REVERSED,
            });
            self.paint_cell(&under, head, y, u32::from(end - head));
            self.laid = Some((y, head, end));
            return;
        }
        let wide = (made.iter()).fold(0, |n: u16, c| n.saturating_add(c.cell_width()));
        // at the right edge it moves to the left, to be seen whole
        let mut at = x.min(self.cols.saturating_sub(wide));
        let (from, _) = self.glyph_at(at, y);
        let last = (at.saturating_add(wide) - 1).min(self.cols - 1);
        let (_, to) = self.glyph_at(last, y);
        under.set_symbol(" ");
        for x in from..to {
            self.paint_cell(&under, x, y, 1);
        }
        under.modifier.insert(Modifier::UNDERLINED);
        for cell in &made {
            let n = cell.cell_width();
            if at + n > self.cols {
                break;
            }
            under.set_symbol(cell.symbol());
            self.paint_cell(&under, at, y, u32::from(n));
            at += n;
        }
        self.laid = Some((y, from, to));
    }

    /// Draw the cell at (`x`, `y`) into a box `cells` cells wide.
    fn paint(&mut self, x: u16, y: u16, cells: u32) {
        let i = usize::from(y) * usize::from(self.cols) + usize::from(x);
        let cell = self.cells[i].clone();
        self.paint_cell(&cell, x, y, cells);
    }

    /// Draw `cell` there without noting that it is.
    fn paint_cell(&mut self, cell: &Cell, x: u16, y: u16, cells: u32) {
        let Self {
            glyphs,
            cell: size,
            px_w,
            pixels,
            dirty,
            picture,
            picture_stale,
            ..
        } = self;
        if let Some(over) = picture {
            let area = over.area;
            let across = x < area.right() && u32::from(x) + cells > u32::from(area.x);
            *picture_stale |= across && (area.y..area.bottom()).contains(&y);
        }
        let (ox, oy) = (u32::from(x) * size.w, u32::from(y) * size.h);
        let (box_w, stride) = (cells * size.w, *px_w as usize);
        let mut fg = resolve(cell.fg, true);
        let mut bg = resolve(cell.bg, false);
        let mods = cell.modifier;
        if mods.contains(Modifier::REVERSED) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if mods.contains(Modifier::DIM) {
            fg = dim(fg, bg);
        }
        let hidden = mods.contains(Modifier::HIDDEN);
        if hidden {
            fg = bg;
        }
        for row in oy..oy + size.h {
            let start = row as usize * stride + ox as usize;
            pixels[start..start + box_w as usize].fill(bg);
        }
        let symbol = cell.symbol();
        if !hidden && !symbol.trim().is_empty() {
            let (bold, italic) = (
                mods.contains(Modifier::BOLD),
                mods.contains(Modifier::ITALIC),
            );
            glyphs.each_mask(symbol, cells, bold, italic, &mut |m| {
                blit(pixels, stride, (ox as i32, oy as i32), m, fg, bg);
            });
        }
        if !hidden {
            let base = glyphs.baseline().clamp(0, size.h as i32);
            let t = (size.h / 16).max(1);
            let mut line = |y0: u32| {
                let y0 = y0.min(size.h.saturating_sub(t));
                for row in oy + y0..oy + (y0 + t).min(size.h) {
                    let start = row as usize * stride + ox as usize;
                    pixels[start..start + box_w as usize].fill(fg);
                }
            };
            if mods.contains(Modifier::UNDERLINED) {
                line(base as u32 + (size.h - base as u32) / 2);
            }
            if mods.contains(Modifier::CROSSED_OUT) {
                line((base as u32 * 5 / 8).saturating_sub(t / 2));
            }
        }
        let span = &mut dirty[usize::from(y)];
        let (from, to) = (x, x + cells as u16);
        *span = Some(span.map_or((from, to), |(a, b)| (a.min(from), b.max(to))));
    }
}

/// Copy the `rects` of `src` to the same places in `dst`, two pictures of
/// `stride` pixels per row. A rectangle that does not fit is skipped.
pub fn copy_rects(dst: &mut [u32], src: &[u32], stride: usize, rects: &[PxRect]) {
    for r in rects {
        for row in r.y as usize..(r.y + r.h) as usize {
            let at = row * stride + r.x as usize;
            let end = at + r.w as usize;
            if r.x as usize + r.w as usize > stride || end > dst.len() || end > src.len() {
                break;
            }
            dst[at..end].copy_from_slice(&src[at..end]);
        }
    }
}

/// Blend `mask` (positioned inside the box at `origin`) over the pixels.
fn blit(pixels: &mut [u32], stride: usize, origin: (i32, i32), m: &Mask, fg: u32, _bg: u32) {
    let rows = pixels.len() / stride.max(1);
    for r in 0..m.h as usize {
        let y = origin.1 + m.y + r as i32;
        if y < 0 || y as usize >= rows {
            continue;
        }
        let line = &mut pixels[y as usize * stride..(y as usize + 1) * stride];
        for (c, &cov) in m.cov[r * m.w as usize..(r + 1) * m.w as usize]
            .iter()
            .enumerate()
        {
            let x = origin.0 + m.x + c as i32;
            if cov == 0 || x < 0 || x as usize >= stride {
                continue;
            }
            let p = &mut line[x as usize];
            *p = if cov == 255 { fg } else { blend(fg, *p, cov) };
        }
    }
}

impl Backend for Raster {
    type Error = Infallible;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        for (x, y, cell) in content {
            self.put(x, y, cell);
        }
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor = None;
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        Ok(Position::new(0, 0))
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        let at = position.into();
        self.cursor = Some((at.x, at.y));
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        // the terminal only ever clears all of it
        if clear_type == ClearType::All {
            self.cells.fill(Cell::default());
            self.parts.fill(Part::Narrow);
            self.pixels.fill(DEFAULT_BG);
            self.all_dirty = true;
            self.laid = None;
            self.picture = None;
        }
        Ok(())
    }

    fn size(&self) -> Result<Size, Self::Error> {
        Ok(Size::new(self.cols, self.rows))
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        Ok(WindowSize {
            columns_rows: Size::new(self.cols, self.rows),
            pixels: Size::new(
                u16::try_from(self.px_w).unwrap_or(u16::MAX),
                u16::try_from(self.px_h).unwrap_or(u16::MAX),
            ),
        })
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::widgets::Paragraph;

    use super::super::fakefont::FakeFont;
    use super::*;

    const BG: Color = Color::Blue;
    const FG: Color = Color::White;
    const BLUE: u32 = 0x0000AA;
    const WHITE: u32 = 0xFFFFFF;

    /// Cell sizes to try everything at.
    const SIZES: [(u32, u32); 3] = [(8, 16), (11, 22), (14, 29)];

    type Frame = Vec<(u16, u16, String, Style)>;

    fn raster(cw: u32, ch: u32, cols: u16, rows: u16) -> Raster {
        let mut r = Raster::new(Box::new(FakeFont::new(cw, ch)), CellSize { w: cw, h: ch });
        r.resize(u32::from(cols) * cw, u32::from(rows) * ch);
        r
    }

    fn term(cw: u32, ch: u32, cols: u16, rows: u16) -> Terminal<Raster> {
        Terminal::new(raster(cw, ch, cols, rows)).unwrap()
    }

    fn draw(t: &mut Terminal<Raster>, frame: &Frame) {
        draw_frame(t, |f| {
            for (x, y, s, style) in frame {
                f.buffer_mut().set_string(*x, *y, s, *style);
            }
        });
    }

    fn plain(x: u16, y: u16, s: &str) -> (u16, u16, String, Style) {
        (x, y, s.to_string(), Style::new().fg(FG).bg(BG))
    }

    /// The picture a fresh terminal draws for `frame`.
    fn fresh(cw: u32, ch: u32, cols: u16, rows: u16, frame: &Frame) -> Vec<u32> {
        let mut t = term(cw, ch, cols, rows);
        draw(&mut t, frame);
        t.backend().pixels().to_vec()
    }

    fn px(r: &Raster, x: u32, y: u32) -> u32 {
        r.pixels()[(y * r.px_size().0 + x) as usize]
    }

    /// Pixels in the pixel rectangle that differ from `bg`.
    fn inked(r: &Raster, x0: u32, y0: u32, x1: u32, y1: u32, bg: u32) -> usize {
        (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| px(r, x, y) != bg)
            .count()
    }

    #[test]
    fn a_fresh_picture_is_black_and_sized_to_the_window() {
        let r = raster(10, 20, 5, 3);
        assert_eq!(r.px_size(), (50, 60));
        assert_eq!(r.pixels().len(), 50 * 60);
        assert!(r.pixels().iter().all(|&p| p == 0));
        assert_eq!(r.size().unwrap(), Size::new(5, 3));
        // a window that is not a whole number of cells: the margin stays black
        let mut r = r;
        r.resize(57, 69);
        assert_eq!(r.size().unwrap(), Size::new(5, 3));
        assert_eq!(r.pixels().len(), 57 * 69);
    }

    #[test]
    fn default_cells_are_gray_text_on_black() {
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 4, 2);
            t.draw(|f| f.buffer_mut().set_string(0, 0, "a", Style::new()))
                .unwrap();
            let r = t.backend();
            assert_eq!(px(r, cw - 1, 0), 0, "black background");
            let ink: Vec<u32> = (0..ch)
                .flat_map(|y| (0..cw).map(move |x| (x, y)))
                .map(|(x, y)| px(r, x, y))
                .filter(|&p| p != 0)
                .collect();
            assert!(!ink.is_empty());
            assert!(ink.iter().all(|&p| p == 0xAAAAAA), "gray text");
        }
    }

    #[test]
    fn a_hangul_syllable_has_ink_in_both_halves_and_none_outside() {
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 8, 3);
            draw(&mut t, &vec![plain(2, 1, "한")]);
            let r = t.backend();
            let (x0, y0) = (2 * cw, ch);
            let left = inked(r, x0, y0, x0 + cw, y0 + ch, BLUE);
            let right = inked(r, x0 + cw, y0, x0 + 2 * cw, y0 + ch, BLUE);
            assert!(left > 0 && right > 0, "{cw}x{ch}: {left} / {right}");
            // outside the two cells everything is still black
            let (w, h) = r.px_size();
            for y in 0..h {
                for x in 0..w {
                    let inside = (x0..x0 + 2 * cw).contains(&x) && (y0..y0 + ch).contains(&y);
                    if !inside {
                        assert_eq!(px(r, x, y), 0, "{cw}x{ch}: ({x},{y}) is outside the glyph");
                    }
                }
            }
            // the glyph's own cells are blue behind it, white in front
            assert_eq!(px(r, x0, y0), BLUE);
            assert!((y0..y0 + ch).any(|y| px(r, x0 + cw + 3, y) == WHITE));
        }
    }

    /// `frame` with the cursor at `at`.
    fn draw_at(t: &mut Terminal<Raster>, frame: &Frame, at: Option<(u16, u16)>) {
        draw_frame(t, |f| {
            for (x, y, s, style) in frame {
                f.buffer_mut().set_string(*x, *y, s, *style);
            }
            if let Some(at) = at {
                f.set_cursor_position(at);
            }
        });
    }

    #[test]
    fn the_cursor_is_a_block_that_leaves_no_trace() {
        for (cw, ch) in SIZES {
            // on a letter, on either half of a syllable, on a blank
            let frame: Frame = vec![plain(0, 0, "a한 b"), plain(0, 1, "     ")];
            let without = fresh(cw, ch, 5, 2, &frame);
            let mut t = term(cw, ch, 5, 2);
            for (x, from, to) in [(0, 0, 1), (1, 1, 3), (2, 1, 3), (3, 3, 4), (4, 4, 5)] {
                draw_at(&mut t, &frame, Some((x, 0)));
                let r = t.backend();
                assert_eq!(r.cursor(), Some((x, 0)));
                for px_x in 0..5 * cw {
                    let on = (from * cw..to * cw).contains(&px_x);
                    // (the first row of pixels has no ink in it)
                    let want = if on { WHITE } else { BLUE };
                    assert_eq!(px(r, px_x, 0), want, "{cw}x{ch}: cursor {x}, pixel {px_x}");
                }
            }
            draw_at(&mut t, &frame, None);
            assert_eq!(t.backend().cursor(), None);
            assert_eq!(t.backend().pixels(), without, "{cw}x{ch}");
        }
    }

    #[test]
    fn the_cursor_on_a_block_that_a_field_drew_is_seen() {
        let block = Style::new().fg(FG).bg(BG).add_modifier(Modifier::REVERSED);
        for (cw, ch) in SIZES {
            let frame: Frame = vec![plain(0, 0, "ab "), (2, 0, " ".into(), block)];
            let mut t = term(cw, ch, 3, 1);
            draw_at(&mut t, &frame, Some((2, 0)));
            let r = t.backend();
            assert_eq!(px(r, 2 * cw, 0), WHITE, "still a block");
            assert!(inked(r, 2 * cw, 0, 3 * cw, ch, WHITE) > 0, "with a line");
            draw_at(&mut t, &frame, None);
            assert_eq!(t.backend().pixels(), fresh(cw, ch, 3, 1, &frame));
        }
    }

    #[test]
    fn a_syllable_that_is_being_made_stands_at_the_cursor() {
        for (cw, ch) in SIZES {
            let frame: Frame = vec![plain(0, 0, "ab한글c ")];
            let without = fresh(cw, ch, 7, 1, &frame);
            let mut t = term(cw, ch, 7, 1);
            draw_at(&mut t, &frame, Some((1, 0)));
            assert!(t.backend_mut().set_preedit("ㅎ"));
            assert!(!t.backend_mut().set_preedit("ㅎ"), "nothing new to draw");
            t.backend_mut().set_preedit("하");
            // over `b` and the left half of a syllable: that one goes whole
            draw_at(&mut t, &frame, Some((1, 0)));
            let r = t.backend();
            assert!(inked(r, cw, 0, 3 * cw, ch, BLUE) > 0);
            assert_eq!(inked(r, 3 * cw, 0, 4 * cw, ch, BLUE), 0, "no half is left");
            assert_eq!(px(r, 0, 0), BLUE);
            // at the right edge it is seen whole
            draw_at(&mut t, &frame, Some((6, 0)));
            let r = t.backend();
            assert!(inked(r, 5 * cw, 0, 6 * cw, ch, BLUE) > 0);
            assert!(inked(r, 6 * cw, 0, 7 * cw, ch, BLUE) > 0);
            // made: the cursor is back, and nothing of it is left behind
            t.backend_mut().set_preedit("");
            draw_at(&mut t, &frame, None);
            assert_eq!(t.backend().pixels(), without, "{cw}x{ch}");
        }
    }

    #[test]
    fn odd_text_from_an_input_method_and_a_cursor_outside_do_no_harm() {
        let frame: Frame = vec![plain(0, 0, "abc")];
        let mut t = term(8, 16, 3, 1);
        for made in ["\u{301}", "\n", "한글한글한글", "👩\u{200d}💻", "\u{200d}"] {
            t.backend_mut().set_preedit(made);
            for at in [(0, 0), (2, 0), (3, 0), (0, 1), (u16::MAX, u16::MAX)] {
                draw_at(&mut t, &frame, Some(at));
                draw_at(&mut t, &frame, None);
                assert_eq!(t.backend().pixels(), fresh(8, 16, 3, 1, &frame), "{made:?}");
            }
        }
        t.backend_mut().set_preedit(&"한".repeat(40_000));
        draw_at(&mut t, &frame, Some((1, 0)));
        t.backend_mut().resize(8, 16);
        draw_at(&mut t, &vec![plain(0, 0, "a")], Some((0, 0)));
        t.backend_mut().resize(0, 0);
        draw_at(&mut t, &Vec::new(), Some((0, 0)));
    }

    #[test]
    fn text_is_drawn_one_character_at_a_time() {
        for (cw, ch) in SIZES {
            for text in ["..", "->", "==", "!=", "www"] {
                let whole = fresh(cw, ch, 6, 2, &vec![plain(1, 0, text)]);
                let parts: Frame = text
                    .chars()
                    .enumerate()
                    .map(|(i, c)| plain(1 + i as u16, 0, &c.to_string()))
                    .collect();
                assert_eq!(whole, fresh(cw, ch, 6, 2, &parts), "{text} at {cw}x{ch}");
            }
            // '-' reaches both edges of its cell but not the next one
            let mut t = term(cw, ch, 4, 1);
            draw(&mut t, &vec![plain(0, 0, "-")]);
            let r = t.backend();
            assert!((0..ch).any(|y| px(r, 0, y) == WHITE && px(r, cw - 1, y) == WHITE));
            assert_eq!(
                inked(r, cw, 0, 4 * cw, ch, 0),
                0,
                "nothing spills into the next cell"
            );
        }
    }

    #[test]
    fn box_lines_meet_between_cells() {
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 5, 3);
            let frame: Frame = vec![
                plain(0, 0, "┌───┐"),
                plain(0, 1, "│   │"),
                plain(0, 2, "└───┘"),
            ];
            draw(&mut t, &frame);
            let r = t.backend();
            // a ─ row runs unbroken across the whole width of the run
            let row = (0..ch)
                .find(|&y| px(r, cw, y) == WHITE)
                .expect("a line row");
            for x in cw / 2..5 * cw - cw / 2 - 1 {
                assert_eq!(
                    px(r, x, row),
                    WHITE,
                    "{cw}x{ch}: gap in the top line at x={x}"
                );
            }
            // the │ column runs unbroken from the top corner to the bottom corner
            let col = (0..cw)
                .find(|&x| px(r, x, ch + 2) == WHITE)
                .expect("a column");
            for y in ch / 2..3 * ch - ch / 2 - 1 {
                assert_eq!(
                    px(r, col, y),
                    WHITE,
                    "{cw}x{ch}: gap in the left side at y={y}"
                );
            }
            assert_eq!(px(r, col, ch / 2 + 1), WHITE, "corner joins the side");
            assert_eq!(
                px(r, 4 * cw + col, 2 * ch + ch / 2 - 1),
                WHITE,
                "bottom-right corner joins"
            );
        }
    }

    #[test]
    fn full_blocks_leave_no_seams() {
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 4, 3);
            draw(&mut t, &vec![plain(0, 0, "████"), plain(0, 1, "████")]);
            let r = t.backend();
            assert_eq!(
                inked(r, 0, 0, 4 * cw, 2 * ch, WHITE),
                0,
                "{cw}x{ch}: all white"
            );
            let mut t = term(cw, ch, 4, 3);
            draw(&mut t, &vec![plain(0, 0, "▀▀▀▀"), plain(0, 1, "▄▄▄▄")]);
            let r = t.backend();
            // upper half of row 0 and lower half of row 1 are white, the rest blue
            assert_eq!(px(r, 3, 0), WHITE);
            assert_eq!(px(r, 3, ch - 1), BLUE, "▀ stops at the middle");
            assert_eq!(px(r, 3, ch), BLUE);
            assert_eq!(px(r, 3, 2 * ch - 1), WHITE, "▄ reaches the bottom");
            assert_eq!(px(r, 4 * cw - 1, 0), WHITE, "no gap at the right edge");
        }
    }

    #[test]
    fn a_wide_glyph_replaced_by_narrow_text_leaves_nothing_behind() {
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 6, 2);
            draw(&mut t, &vec![plain(1, 0, "한"), plain(4, 0, "가")]);
            draw(&mut t, &vec![plain(1, 0, "ab"), plain(4, 0, "  ")]);
            let want = fresh(cw, ch, 6, 2, &vec![plain(1, 0, "ab"), plain(4, 0, "  ")]);
            assert_eq!(t.backend().pixels(), want.as_slice(), "{cw}x{ch}");
        }
    }

    #[test]
    fn overwriting_half_of_a_wide_glyph_clears_the_other_half() {
        for (cw, ch) in SIZES {
            // narrow text over the right half, then over the left half
            for (second, at) in [("x", 2u16), ("x", 1)] {
                let mut t = term(cw, ch, 6, 2);
                draw(&mut t, &vec![plain(1, 0, "한")]);
                // the next frame rewrites the pair: [a][x-cell]
                t.draw(|f| {
                    f.buffer_mut()
                        .set_string(1, 0, " ", Style::new().fg(FG).bg(BG));
                    f.buffer_mut()
                        .set_string(2, 0, " ", Style::new().fg(FG).bg(BG));
                    f.buffer_mut()
                        .set_string(at, 0, second, Style::new().fg(FG).bg(BG));
                })
                .unwrap();
                let want = fresh(
                    cw,
                    ch,
                    6,
                    2,
                    &vec![plain(1, 0, " "), plain(2, 0, " "), plain(at, 0, second)],
                );
                assert_eq!(t.backend().pixels(), want.as_slice(), "{cw}x{ch} at {at}");
            }
            // a wide glyph moved by one cell
            let mut t = term(cw, ch, 6, 2);
            draw(&mut t, &vec![plain(1, 0, "한")]);
            t.draw(|f| {
                f.buffer_mut()
                    .set_string(2, 0, "한", Style::new().fg(FG).bg(BG))
            })
            .unwrap();
            let want = fresh(cw, ch, 6, 2, &vec![plain(2, 0, "한")]);
            assert_eq!(t.backend().pixels(), want.as_slice(), "{cw}x{ch} moved");
        }
    }

    fn cell_pixels(cw: u32, ch: u32, sym: &str, style: Style) -> Vec<u32> {
        let mut t = term(cw, ch, 3, 1);
        t.draw(|f| f.buffer_mut().set_string(1, 0, sym, style))
            .unwrap();
        let r = t.backend();
        (0..ch)
            .flat_map(|y| (0..cw).map(move |x| (x, y)))
            .map(|(x, y)| px(r, cw + x, y))
            .collect()
    }

    #[test]
    fn reversed_swaps_the_colors() {
        for (cw, ch) in SIZES {
            let normal = cell_pixels(cw, ch, "a", Style::new().fg(FG).bg(BG));
            let reversed = cell_pixels(
                cw,
                ch,
                "a",
                Style::new().fg(FG).bg(BG).add_modifier(Modifier::REVERSED),
            );
            assert_eq!(normal[0], BLUE);
            assert_eq!(reversed[0], WHITE, "background is the text color");
            assert!(reversed.contains(&BLUE), "text is the background color");
            let swapped: Vec<u32> = normal
                .iter()
                .map(|&p| if p == BLUE { WHITE } else { BLUE })
                .collect();
            assert_eq!(reversed, swapped, "{cw}x{ch}");
        }
    }

    #[test]
    fn bold_makes_the_stems_wider() {
        for (cw, ch) in SIZES {
            let n = |s: Style| {
                cell_pixels(cw, ch, "a", s)
                    .iter()
                    .filter(|&&p| p == WHITE)
                    .count()
            };
            let base = Style::new().fg(FG).bg(BG);
            assert!(n(base.add_modifier(Modifier::BOLD)) > n(base), "{cw}x{ch}");
        }
    }

    #[test]
    fn dim_text_is_darker() {
        for (cw, ch) in SIZES {
            let base = Style::new().fg(FG).bg(BG);
            let dim = cell_pixels(cw, ch, "a", base.add_modifier(Modifier::DIM));
            let ink: Vec<u32> = dim.into_iter().filter(|&p| p != BLUE).collect();
            assert!(!ink.is_empty());
            // two thirds white over a third blue
            assert!(
                ink.iter().all(|&p| p == 0xAAAAE2),
                "{cw}x{ch}: {:06X}",
                ink[0]
            );
        }
    }

    #[test]
    fn italic_slants_the_glyph() {
        for (cw, ch) in SIZES {
            let base = Style::new().fg(FG).bg(BG);
            let upright = cell_pixels(cw, ch, "a", base);
            let slanted = cell_pixels(cw, ch, "a", base.add_modifier(Modifier::ITALIC));
            assert_ne!(upright, slanted, "{cw}x{ch}");
            let centre = |px: &Vec<u32>, y: u32| {
                let xs: Vec<u32> = (0..cw)
                    .filter(|&x| px[(y * cw + x) as usize] != BLUE)
                    .collect();
                (xs[0] + xs[xs.len() - 1]) as f32 / 2.0
            };
            let rows: Vec<u32> = (0..ch)
                .filter(|&y| (0..cw).any(|x| upright[(y * cw + x) as usize] != BLUE))
                .collect();
            let (top, bottom) = (rows[0], *rows.last().unwrap());
            assert!(
                centre(&slanted, top) - centre(&upright, top)
                    > centre(&slanted, bottom) - centre(&upright, bottom)
            );
        }
    }

    #[test]
    fn underline_and_strikethrough_are_lines_across_the_cell() {
        for (cw, ch) in SIZES {
            let full_rows = |m: Modifier| -> Vec<u32> {
                let px = cell_pixels(cw, ch, " ", Style::new().fg(FG).bg(BG).add_modifier(m));
                (0..ch)
                    .filter(|&y| (0..cw).all(|x| px[(y * cw + x) as usize] == WHITE))
                    .collect()
            };
            assert!(full_rows(Modifier::empty()).is_empty());
            let under = full_rows(Modifier::UNDERLINED);
            let cross = full_rows(Modifier::CROSSED_OUT);
            assert!(!under.is_empty() && !cross.is_empty(), "{cw}x{ch}");
            assert!(
                under[0] > cross[0],
                "{cw}x{ch}: underline is below the strike line"
            );
            assert!(*under.last().unwrap() < ch, "inside the cell");
            assert!(
                cross[0] > ch / 4 && cross[0] < ch * 3 / 4,
                "strike line near the middle"
            );
        }
    }

    #[test]
    fn hidden_text_is_not_drawn() {
        for (cw, ch) in SIZES {
            let base = Style::new().fg(FG).bg(BG);
            let hidden = cell_pixels(cw, ch, "a", base.add_modifier(Modifier::HIDDEN));
            assert!(hidden.iter().all(|&p| p == BLUE));
        }
    }

    #[test]
    fn colors_come_from_the_palette_indexes_and_rgb() {
        let cw = 8;
        let ch = 16;
        let c = |fg, bg| cell_pixels(cw, ch, "█", Style::new().fg(fg).bg(bg));
        assert!(
            c(Color::LightYellow, Color::Black)
                .iter()
                .all(|&p| p == 0xFFFF55)
        );
        assert!(
            c(Color::Indexed(196), Color::Black)
                .iter()
                .all(|&p| p == 0xFF0000)
        );
        assert!(
            c(Color::Rgb(1, 2, 3), Color::Black)
                .iter()
                .all(|&p| p == 0x010203)
        );
        let bg = cell_pixels(cw, ch, " ", Style::new().bg(Color::Rgb(9, 8, 7)));
        assert!(bg.iter().all(|&p| p == 0x090807));
    }

    #[test]
    fn a_wide_cell_paints_its_background_across_both_cells() {
        let (cw, ch) = (10, 20);
        let mut t = term(cw, ch, 4, 1);
        draw(&mut t, &vec![plain(1, 0, "한")]);
        let r = t.backend();
        assert_eq!(px(r, cw, 0), BLUE);
        assert_eq!(px(r, 3 * cw - 1, ch - 1), BLUE);
        assert_eq!(px(r, 0, 0), 0, "the neighbours are untouched");
        assert_eq!(px(r, 3 * cw, 0), 0);
    }

    #[test]
    fn only_damaged_cells_change() {
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 8, 4);
            draw(&mut t, &vec![plain(0, 0, "hello"), plain(0, 2, "한글")]);
            assert_eq!(t.backend().damage(), Damage::Full, "first picture");
            t.backend_mut().clear_damage();
            assert_eq!(t.backend().damage(), Damage::None);
            let before = t.backend().pixels().to_vec();

            // the same frame again changes nothing
            draw(&mut t, &vec![plain(0, 0, "hello"), plain(0, 2, "한글")]);
            assert_eq!(t.backend().damage(), Damage::None, "{cw}x{ch}");
            assert_eq!(t.backend().pixels(), before.as_slice());

            // one cell changes
            draw(
                &mut t,
                &vec![plain(0, 0, "hello"), plain(0, 2, "한글"), plain(3, 0, ".")],
            );
            let Damage::Rects(rects) = t.backend().damage() else {
                panic!("rects expected");
            };
            assert_eq!(
                rects,
                vec![PxRect {
                    x: 3 * cw,
                    y: 0,
                    w: cw,
                    h: ch
                }]
            );
            let after = t.backend().pixels();
            let (w, _) = t.backend().px_size();
            for (i, (&a, &b)) in before.iter().zip(after).enumerate() {
                let (x, y) = (i as u32 % w, i as u32 / w);
                let inside = (3 * cw..4 * cw).contains(&x) && y < ch;
                if !inside {
                    assert_eq!(a, b, "{cw}x{ch}: ({x},{y}) is outside the damage");
                }
            }
            assert_ne!(&before, after);

            // a wide glyph damages both its cells
            t.backend_mut().clear_damage();
            draw(
                &mut t,
                &vec![plain(0, 0, "hello"), plain(0, 2, "한국"), plain(3, 0, ".")],
            );
            let Damage::Rects(rects) = t.backend().damage() else {
                panic!("rects expected");
            };
            assert_eq!(
                rects,
                vec![PxRect {
                    x: 2 * cw,
                    y: 2 * ch,
                    w: 2 * cw,
                    h: ch
                }]
            );
        }
    }

    #[test]
    fn damage_on_one_row_is_one_rect_spanning_the_changes() {
        let (cw, ch) = (10, 20);
        let mut t = term(cw, ch, 10, 3);
        draw(&mut t, &vec![plain(0, 1, "abcdefghij")]);
        t.backend_mut().clear_damage();
        draw(&mut t, &vec![plain(0, 1, "a.cdefg-ij")]);
        assert_eq!(
            t.backend().damage(),
            Damage::Rects(vec![PxRect {
                x: cw,
                y: ch,
                w: 7 * cw,
                h: ch
            }])
        );
    }

    #[test]
    fn resize_and_clear_damage_everything_and_invalidate_too() {
        let mut t = term(10, 20, 4, 2);
        draw(&mut t, &vec![plain(0, 0, "ab")]);
        t.backend_mut().clear_damage();
        t.backend_mut().invalidate();
        assert_eq!(t.backend().damage(), Damage::Full);
        t.backend_mut().clear_damage();
        t.clear().unwrap();
        assert_eq!(t.backend().damage(), Damage::Full);
        assert!(t.backend().pixels().iter().all(|&p| p == 0));
    }

    #[test]
    fn a_window_that_goes_from_a_to_b_and_back_between_two_draws_is_redrawn() {
        for (cw, ch) in SIZES {
            let frame: Frame = vec![plain(0, 0, "abc"), plain(1, 1, "한"), plain(0, 2, "───")];
            let mut t = term(cw, ch, 6, 3);
            draw(&mut t, &frame);
            // A -> B -> A without a draw in between (what the window does)
            let (aw, ah) = t.backend().px_size();
            t.backend_mut().resize(aw + 3 * cw, ah + ch);
            t.backend_mut().resize(aw, ah);
            t.clear().unwrap();
            draw(&mut t, &frame);
            assert_eq!(
                t.backend().pixels(),
                fresh(cw, ch, 6, 3, &frame).as_slice(),
                "{cw}x{ch}"
            );
            assert_eq!(t.backend().damage(), Damage::Full);
        }
    }

    #[test]
    fn growing_and_shrinking_matches_a_fresh_draw() {
        let (cw, ch) = (9, 18);
        let frame: Frame = vec![plain(0, 0, "abc"), plain(2, 1, "한"), plain(0, 2, "███")];
        let mut t = term(cw, ch, 5, 3);
        draw(&mut t, &frame);
        t.backend_mut().resize(8 * cw + 4, 5 * ch + 3);
        draw(&mut t, &frame);
        assert_eq!(t.backend().size().unwrap(), Size::new(8, 5));
        let mut scratch = term(cw, ch, 5, 3);
        scratch.backend_mut().resize(8 * cw + 4, 5 * ch + 3);
        scratch.clear().unwrap();
        draw(&mut scratch, &frame);
        assert!(
            t.backend().pixels() == scratch.backend().pixels(),
            "same as a fresh draw"
        );
        assert_eq!(
            t.backend().pixels().len(),
            (8 * cw as usize + 4) * (5 * ch as usize + 3)
        );
        // the margin right of and below the grid is black
        let r = t.backend();
        assert_eq!(px(r, 8 * cw + 3, 0), 0);
        assert_eq!(px(r, 0, 5 * ch + 2), 0);
    }

    #[test]
    fn a_minimized_window_is_an_empty_picture_and_drawing_survives() {
        let mut r = raster(10, 20, 4, 2);
        r.resize(0, 0);
        assert_eq!(r.size().unwrap(), Size::new(0, 0));
        assert!(r.pixels().is_empty());
        // cells arriving for a grid that is gone are ignored
        let cell = Cell::new("a");
        r.draw([(0u16, 0u16, &cell), (5, 5, &cell)].into_iter())
            .unwrap();
        r.clear().unwrap();
    }

    #[test]
    fn no_panic_at_tiny_cell_sizes() {
        for (cw, ch) in [(1, 1), (2, 2), (1, 3), (3, 1), (2, 5)] {
            let mut t = term(cw, ch, 6, 3);
            let all =
                Modifier::BOLD | Modifier::ITALIC | Modifier::UNDERLINED | Modifier::CROSSED_OUT;
            let style = Style::new().fg(FG).bg(BG).add_modifier(all);
            t.draw(|f| {
                for (y, s) in ["a한W😀", "x\u{301}█─", "╬\u{F115} ░"].iter().enumerate()
                {
                    f.buffer_mut().set_string(0, y as u16, s, style);
                }
            })
            .unwrap();
        }
    }

    #[test]
    fn a_wide_glyph_in_the_last_column_stays_in_its_cell() {
        let (cw, ch) = (8, 16);
        let mut r = raster(cw, ch, 3, 1);
        // a margin of 5 pixels right of the grid
        r.resize(3 * cw + 5, ch);
        let mut cell = Cell::new("한");
        cell.set_style(Style::new().fg(FG).bg(BG));
        r.draw([(2u16, 0u16, &cell)].into_iter()).unwrap();
        let (w, _) = r.px_size();
        assert_eq!(r.pixels().len(), (3 * cw + 5) as usize * ch as usize);
        assert!(
            inked(&r, 2 * cw, 0, 3 * cw, ch, 0) > 0,
            "drawn in the last cell"
        );
        assert_eq!(px(&r, 2 * cw, 0), BLUE);
        assert_eq!(
            inked(&r, 0, 0, 2 * cw, ch, 0),
            0,
            "cells before it untouched"
        );
        assert_eq!(inked(&r, 3 * cw, 0, w, ch, 0), 0, "the margin stays black");
        assert_eq!(r.damage(), Damage::Full);
        r.clear_damage();
        r.draw([(2u16, 0u16, &cell)].into_iter()).unwrap();
        assert_eq!(
            r.damage(),
            Damage::None,
            "the same cell again changes nothing"
        );
    }

    #[test]
    fn an_emoji_with_vs16_is_not_erased_by_the_blank_after_it() {
        // ratatui sends the blank cell behind such an emoji when something was
        // there before; that blank must not wipe the emoji
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 6, 1);
            draw(&mut t, &vec![plain(0, 0, "xab.")]);
            let frame: Frame = vec![plain(0, 0, "x"), plain(1, 0, "\u{2764}\u{FE0F}")];
            draw(&mut t, &frame);
            assert_eq!(
                t.backend().pixels(),
                fresh(cw, ch, 6, 1, &frame).as_slice(),
                "{cw}x{ch}"
            );
            assert!(inked(t.backend(), cw, 0, 3 * cw, ch, 0) > 0);
        }
    }

    /// Lines drawn the way the app draws a status line: a `Paragraph` whose
    /// style also covers the cells behind wide characters.
    fn paragraphs(t: &mut Terminal<Raster>, lines: &[String], style: Style) {
        draw_frame(t, |f| {
            for (y, line) in lines.iter().enumerate() {
                let area = ratatui::layout::Rect::new(0, y as u16, f.area().width, 1);
                f.render_widget(Paragraph::new(line.as_str()).style(style), area);
            }
        });
    }

    /// One missing cell can uncover the next, all along the row.
    #[test]
    fn a_long_chain_of_cleared_wide_glyphs_is_repaired_to_the_end() {
        let style = Style::new().fg(FG).bg(BG);
        let text = format!(" {}", "한".repeat(9));
        let line = vec![(0, 0, text, style)];
        let mut clean = term(10, 20, 20, 1);
        draw(&mut clean, &line);
        let mut t = term(10, 20, 20, 1);
        draw(&mut t, &line);
        // the picture is one cell off from what ratatui believes it sent
        let mut cell = Cell::new("한");
        cell.set_style(style);
        for x in (0..20).step_by(2) {
            t.backend_mut().put(x, 0, &cell);
        }
        *t.backend().orphans.borrow_mut() = vec![(0, 0)];
        draw(&mut t, &line);
        assert!(t.backend().pixels() == clean.backend().pixels());
        assert!(t.backend().orphans.borrow().is_empty());
    }

    #[test]
    fn a_wide_character_that_moves_left_leaves_no_black_cell() {
        let style = Style::new().fg(Color::Gray).bg(BG);
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 16, 1);
            // what a window showing only the damaged rectangles would hold
            let mut screen = t.backend().pixels().to_vec();
            for text in [
                "휴지통: 10개",
                "휴지통: 9개",
                "휴지통: 10개",
                "휴지통: 1개",
                "a",
            ] {
                let lines = vec![text.to_string()];
                paragraphs(&mut t, &lines, style);
                let r = t.backend_mut();
                match r.damage() {
                    Damage::Full => screen.copy_from_slice(r.pixels()),
                    Damage::Rects(rects) => {
                        let stride = r.px_size().0 as usize;
                        copy_rects(&mut screen, r.pixels(), stride, &rects);
                    }
                    Damage::None => {}
                }
                r.clear_damage();
                assert!(
                    screen == r.pixels(),
                    "{cw}x{ch}: {text}: damage missed a cell"
                );
                let mut scratch = term(cw, ch, 16, 1);
                paragraphs(&mut scratch, &lines, style);
                assert!(
                    t.backend().pixels() == scratch.backend().pixels(),
                    "{cw}x{ch}: {text}"
                );
            }
        }
    }

    /// A box whose left border lies on the right half of a wide character,
    /// opened, the text changing under it, and closed again.
    #[test]
    fn a_box_over_half_a_wide_character_leaves_nothing_behind() {
        let style = Style::new().fg(Color::Gray).bg(BG);
        let draw = |t: &mut Terminal<Raster>, text: &str, open: bool| {
            draw_frame(t, |f| {
                f.render_widget(Paragraph::new([text; 4].join("\n")).style(style), f.area());
                if open {
                    let at = ratatui::layout::Rect::new(3, 0, 6, 4);
                    f.render_widget(ratatui::widgets::Clear, at);
                    f.render_widget(ratatui::widgets::Block::bordered().style(style), at);
                }
            });
        };
        for (cw, ch) in SIZES {
            let mut t = term(cw, ch, 14, 4);
            for (text, open) in [
                ("한글한글한글", false),
                ("한글한글한글", true),
                ("한한글글한글", true),
                ("한한글글한글", false),
                ("한글한글한글", true),
                ("a한글한글", true),
                ("a한글한글", false),
            ] {
                draw(&mut t, text, open);
                let mut scratch = term(cw, ch, 14, 4);
                draw(&mut scratch, text, open);
                assert!(
                    t.backend().pixels() == scratch.backend().pixels(),
                    "{cw}x{ch}: {text} open={open}"
                );
            }
        }
    }

    #[test]
    fn hangul_status_lines_of_changing_lengths_equal_a_full_redraw() {
        const POOL: [&str; 8] = ["한", "글", "개", "a", "1", " ", "─", "x\u{301}"];
        let style = Style::new().fg(Color::Gray).bg(BG);
        for (cw, ch) in [(8, 16), (11, 22)] {
            let (cols, rows) = (18u16, 3usize);
            let mut rng = Rng(0xD1B5_4A32_D192_ED03);
            let mut t = term(cw, ch, cols, rows as u16);
            for step in 0..120 {
                let lines: Vec<String> = (0..rows)
                    .map(|_| {
                        (0..rng.below(14))
                            .map(|_| POOL[rng.below(POOL.len())])
                            .collect()
                    })
                    .collect();
                paragraphs(&mut t, &lines, style);
                let mut scratch = term(cw, ch, cols, rows as u16);
                paragraphs(&mut scratch, &lines, style);
                assert!(
                    t.backend().pixels() == scratch.backend().pixels(),
                    "{cw}x{ch} step {step}: {lines:?}"
                );
            }
        }
    }

    #[test]
    fn a_symbol_three_cells_wide_repaints_all_its_cells() {
        for (cw, ch) in SIZES {
            fn styled(s: &'static str) -> Cell {
                let mut c = Cell::new(s);
                c.set_style(Style::new().fg(FG).bg(BG));
                c
            }
            let mut r = raster(cw, ch, 5, 1);
            let old: Vec<Cell> = ["x", "y", "z", "w", "v"]
                .iter()
                .map(|s| styled(s))
                .collect();
            r.draw(old.iter().enumerate().map(|(i, c)| (i as u16, 0u16, c)))
                .unwrap();
            let wide = styled("abc");
            r.draw([(0u16, 0u16, &wide)].into_iter()).unwrap();
            // cells 3 and 4 keep what they had; 0..3 hold only the wide symbol
            let mut fresh_r = raster(cw, ch, 5, 1);
            fresh_r
                .draw([(0u16, 0u16, &wide), (3, 0, &old[3]), (4, 0, &old[4])].into_iter())
                .unwrap();
            assert!(r.pixels() == fresh_r.pixels(), "{cw}x{ch}");
            assert_eq!(r.text().trim_end(), "abcwv");
            // and it can be overwritten by narrow text again
            let blank = styled(" ");
            r.draw([(0u16, 0u16, &blank)].into_iter()).unwrap();
            let mut fresh_r = raster(cw, ch, 5, 1);
            fresh_r
                .draw([(0u16, 0u16, &blank), (3, 0, &old[3]), (4, 0, &old[4])].into_iter())
                .unwrap();
            assert!(
                r.pixels() == fresh_r.pixels(),
                "{cw}x{ch}: nothing of it is left"
            );
        }
    }

    #[test]
    fn marks_and_decomposed_hangul_draw_in_one_cell_box() {
        let (cw, ch) = (10, 20);
        let a = fresh(cw, ch, 4, 1, &vec![plain(0, 0, "한")]);
        let b = fresh(cw, ch, 4, 1, &vec![plain(0, 0, "\u{1112}\u{1161}\u{11AB}")]);
        assert_eq!(a, b);
        let e = fresh(cw, ch, 4, 1, &vec![plain(0, 0, "x\u{301}")]);
        let plain_e = fresh(cw, ch, 4, 1, &vec![plain(0, 0, "x")]);
        assert_ne!(e, plain_e, "the mark adds ink");
    }

    #[test]
    fn copying_damage_changes_only_the_damaged_rectangles() {
        let src: Vec<u32> = (0..6 * 4).collect();
        let mut dst = vec![99; 6 * 4];
        let rects = [
            PxRect {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
            },
            PxRect {
                x: 5,
                y: 3,
                w: 1,
                h: 1,
            },
        ];
        copy_rects(&mut dst, &src, 6, &rects);
        let copied: Vec<usize> = (0..24).filter(|&i| dst[i] != 99).collect();
        assert_eq!(copied, [7, 8, 13, 14, 23]);
        assert!(copied.iter().all(|&i| dst[i] == src[i]));
        // a rectangle that does not fit is ignored, not a panic
        copy_rects(
            &mut dst,
            &src,
            6,
            &[
                PxRect {
                    x: 5,
                    y: 0,
                    w: 4,
                    h: 1,
                },
                PxRect {
                    x: 0,
                    y: 9,
                    w: 1,
                    h: 1,
                },
            ],
        );
        assert_eq!(dst[5], 99);
        // a short buffer (the surface has another size) is not written past its end
        let mut short = vec![0; 10];
        copy_rects(&mut short, &src, 6, &rects);
    }

    #[test]
    fn the_debug_text_lists_the_characters() {
        let mut t = term(10, 20, 6, 2);
        draw(&mut t, &vec![plain(0, 0, "hi"), plain(1, 1, "한")]);
        assert_eq!(t.backend().text(), "hi    \n 한   \n");
    }

    /// Small deterministic generator for the property test.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn random_frame(rng: &mut Rng, cols: u16, rows: u16) -> Frame {
        const SYMS: [&str; 15] = [
            "a",
            "b",
            " ",
            "한",
            "글",
            "W",
            "─",
            "│",
            "█",
            "▀",
            "x\u{301}",
            "😀",
            "->",
            "\u{F115}",
            "\u{2764}\u{FE0F}",
        ];
        const COLORS: [Color; 5] = [
            Color::Reset,
            Color::Blue,
            Color::White,
            Color::Indexed(200),
            Color::Rgb(5, 99, 200),
        ];
        const MODS: [Modifier; 6] = [
            Modifier::empty(),
            Modifier::BOLD,
            Modifier::ITALIC,
            Modifier::REVERSED,
            Modifier::UNDERLINED,
            Modifier::DIM,
        ];
        let mut frame = Vec::new();
        for y in 0..rows {
            let mut x = 0;
            while x < cols {
                let mut s = SYMS[rng.below(SYMS.len())];
                let width = unicode_width::UnicodeWidthStr::width(s) as u16;
                if x + width > cols {
                    s = " ";
                }
                let width = unicode_width::UnicodeWidthStr::width(s) as u16;
                let style = Style::new()
                    .fg(COLORS[rng.below(COLORS.len())])
                    .bg(COLORS[rng.below(COLORS.len())])
                    .add_modifier(MODS[rng.below(MODS.len())]);
                frame.push((x, y, s.to_string(), style));
                x += width;
            }
        }
        frame
    }

    #[test]
    fn updating_step_by_step_equals_drawing_from_scratch() {
        for (cw, ch) in [(8, 16), (11, 22)] {
            let (cols, rows) = (14, 5);
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
            let mut t = term(cw, ch, cols, rows);
            for step in 0..60 {
                // each step rewrites a random part of the screen, like scrolling does
                let mut frame = random_frame(&mut rng, cols, rows);
                if step % 3 == 0 {
                    frame.retain(|(x, y, _, _)| (x + y) % 2 == 0);
                }
                let mut shown = None;
                draw_frame(&mut t, |f| {
                    for (x, y, s, style) in &frame {
                        f.buffer_mut().set_string(*x, *y, s, *style);
                    }
                    shown = Some(f.buffer_mut().clone());
                });
                // what ratatui holds is what a fresh terminal must draw
                let b = shown.unwrap();
                let mut cells: Frame = Vec::new();
                for y in 0..rows {
                    for x in 0..cols {
                        let c = &b[(x, y)];
                        let style = Style::new().fg(c.fg).bg(c.bg).add_modifier(c.modifier);
                        cells.push((x, y, c.symbol().to_string(), style));
                    }
                }
                let mut scratch = term(cw, ch, cols, rows);
                scratch
                    .draw(|f| {
                        for (x, y, s, style) in &cells {
                            f.buffer_mut().set_string(*x, *y, s, *style);
                        }
                    })
                    .unwrap();
                assert!(
                    t.backend().pixels() == scratch.backend().pixels(),
                    "{cw}x{ch} step {step}: differs from a fresh draw"
                );
            }
        }
    }

    /// Timing of a full redraw at 1920x1100 (190x44 cells of 10x25). Run with
    /// `cargo test --release --features gui --lib full_redraw -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing, run by hand in release mode"]
    fn full_redraw_timing() {
        let (cw, ch, cols, rows) = (10, 25, 190, 44);
        let mut rng = Rng(7);
        let frame = random_frame(&mut rng, cols, rows);
        let mut t = term(cw, ch, cols, rows);
        draw(&mut t, &frame); // fills the glyph cache
        let start = std::time::Instant::now();
        let runs = 20;
        for _ in 0..runs {
            t.clear().unwrap();
            draw(&mut t, &frame);
        }
        eprintln!(
            "full redraw {cols}x{rows}: {:?} per frame",
            start.elapsed() / runs
        );
    }
}

#[cfg(test)]
#[path = "raster_picture_tests.rs"]
mod picture_tests;
