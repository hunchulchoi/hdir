//! The leader menu drawn as a table (HDIR-309): a cell for every entry, the
//! key as a badge, a band each for the F keys, the commands and the
//! sub-menus. [`layout`] decides the shape, [`render`] draws it.

use crate::spots::{self, Spot};
use crate::theme::Theme;
use crate::ui::fit_width;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

/// Most columns of the table.
const MAX_COLUMNS: usize = 5;
/// Cells widen to use the screen up to here.
const GROW_CELL: usize = 24;
/// A cell is never wider for its label: a longer one is cut with `…`. A
/// little over [`GROW_CELL`], so the longest built-in label stays whole.
const MAX_CELL: usize = 26;

/// Entries that stand together, under their name.
#[derive(Debug, Clone)]
pub struct Band {
    pub name: String,
    /// `(key, label)`, in menu order.
    pub items: Vec<(String, String)>,
}

/// The shape of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grid {
    pub columns: usize,
    /// Rows of each band that has entries.
    pub band_rows: Vec<usize>,
    /// Columns inside one cell, between its border lines.
    pub cell_w: usize,
    /// Columns of the widest key.
    pub key_w: usize,
    /// Whether the rows of one band have lines between them.
    pub row_lines: bool,
}

impl Grid {
    /// The whole box, borders included.
    pub fn width(&self) -> usize {
        self.columns * (self.cell_w + 1) + 1
    }

    /// The whole box, borders included.
    pub fn height(&self) -> usize {
        let rows: usize = self.band_rows.iter().sum();
        let bands = self.band_rows.len();
        // top and bottom; the first band's name has a line of its own
        let frame = if bands > 1 { 3 } else { 2 };
        let lines = if self.row_lines {
            rows.saturating_sub(1)
        } else {
            bands.saturating_sub(1)
        };
        frame + rows + lines
    }
}

/// Columns of a cell that are not the label: a blank, the badge (the key
/// between two blanks), a blank before the label and a blank after it.
fn chrome(key_w: usize) -> usize {
    key_w + 5
}

/// The table for `bands` on a screen of this size, leaving the last row (the
/// key bar) free. `min_width` is what the title and hint need. `None` when
/// the table does not fit: the compact list is drawn then.
pub fn layout(bands: &[Band], min_width: usize, screen: (u16, u16)) -> Option<Grid> {
    let (w, h) = (usize::from(screen.0), usize::from(screen.1));
    let bands: Vec<&Band> = bands.iter().filter(|b| !b.items.is_empty()).collect();
    let items = || bands.iter().flat_map(|b| &b.items);
    let key_w = items().map(|(k, _)| k.width()).max()?;
    let label_w = items().map(|(_, l)| l.width()).max()?;
    let largest = bands.iter().map(|b| b.items.len()).max()?;
    // a band's name stays inside the first cell: ` name ` after a dash
    let name_w = match bands.len() {
        1 => 0,
        _ => bands.iter().map(|b| b.name.width() + 3).max()?,
    };
    let natural = (chrome(key_w) + label_w).min(MAX_CELL).max(name_w);
    // the two border lines around one column
    if natural + 2 > w {
        return None;
    }
    let columns = ((w - 1) / (natural + 1)).min(MAX_COLUMNS).min(largest);
    let room = (w - columns - 1) / columns;
    let needed = min_width
        .min(w)
        .saturating_sub(columns + 1)
        .div_ceil(columns);
    let cell_w = natural.max(room.min(GROW_CELL)).max(needed.min(room));
    let mut grid = Grid {
        columns,
        band_rows: bands
            .iter()
            .map(|b| b.items.len().div_ceil(columns))
            .collect(),
        cell_w,
        key_w,
        row_lines: true,
    };
    let height = h.saturating_sub(1);
    if grid.height() > height {
        grid.row_lines = false;
    }
    (grid.height() <= height).then_some(grid)
}

/// The styles of the table.
struct Paint {
    base: Style,
    title: Style,
    badge: Style,
}

impl Paint {
    fn of(theme: &Theme) -> Paint {
        let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
        Paint {
            base,
            title: Style::default()
                .fg(theme.title)
                .bg(theme.dialog_bg)
                .add_modifier(Modifier::BOLD),
            // the dialog's own colours swapped: as readable as its text in
            // any theme, and unlike the box around it
            badge: Style::default()
                .fg(theme.dialog_bg)
                .bg(theme.dialog_fg)
                .add_modifier(Modifier::BOLD),
        }
    }
}

/// A horizontal line of the box: its ends and what stands between columns.
fn rule(buf: &mut Buffer, rect: Rect, y: u16, grid: &Grid, ends: [&str; 3], style: Style) {
    let [left, joint, right] = ends;
    let cells = vec!["─".repeat(grid.cell_w); grid.columns];
    let line = format!("{left}{}{right}", cells.join(joint));
    buf.set_string(rect.x, y, line, style);
}

/// Text set into a line of the box, after the corner; cut to stay inside it.
fn inset(buf: &mut Buffer, rect: Rect, x: u16, y: u16, text: &str, style: Style) {
    let room = usize::from(rect.right().saturating_sub(x + 1));
    let text = if text.width() > room {
        fit_width(text, room)
    } else {
        text.to_string()
    };
    buf.set_string(x, y, text, style);
}

/// Draw one cell of a row, between its border lines.
fn cell(buf: &mut Buffer, x: u16, y: u16, grid: &Grid, item: &(String, String), paint: &Paint) {
    let (key, label) = item;
    // a label from the config may hold a tab or a line break
    let label: String = label
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let badge = format!(" {} ", fit_width(key, grid.key_w));
    let badge_x = x + 1;
    buf.set_string(badge_x, y, &badge, paint.badge);
    let label_x = badge_x + badge.width() as u16 + 1;
    let room = grid.cell_w.saturating_sub(chrome(grid.key_w));
    buf.set_string(label_x, y, fit_width(&label, room), paint.base);
}

/// Where the table with this title and hint stands on a screen of `area`;
/// `None` when it does not fit.
fn place(bands: &[Band], title: &str, hint: &str, area: Rect) -> Option<(Grid, Rect)> {
    // each has a blank on both sides, and a corner on both sides of those
    let min_width = title.width().max(hint.width()) + 4;
    let grid = layout(bands, min_width, (area.width, area.height))?;
    // `layout` keeps both inside the screen
    let (width, height) = (grid.width() as u16, grid.height() as u16);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - 1 - height) / 2,
        width,
        height,
    );
    Some((grid, rect))
}

/// One screen line of the table, top to bottom.
#[derive(Debug, Clone, Copy)]
enum Row {
    Top,
    /// The line with the name of this band.
    Name(usize),
    /// A line between two rows of entries.
    Rule,
    /// Row `1` of the entries of band `0`.
    Items(usize, usize),
    Bottom,
}

fn rows_of(grid: &Grid) -> Vec<Row> {
    let mut out = vec![Row::Top];
    for (i, &rows) in grid.band_rows.iter().enumerate() {
        if grid.band_rows.len() > 1 {
            out.push(Row::Name(i));
        }
        for row in 0..rows {
            if row > 0 && grid.row_lines {
                out.push(Row::Rule);
            }
            out.push(Row::Items(i, row));
        }
    }
    out.push(Row::Bottom);
    out
}

/// The place of each entry of the table (between its border lines), band
/// after band in menu order; `None` when the table does not fit and the
/// compact list is drawn.
pub fn cells(bands: &[Band], title: &str, hint: &str, area: Rect) -> Option<Vec<Rect>> {
    let (grid, rect) = place(bands, title, hint, area)?;
    let counts: Vec<usize> = bands
        .iter()
        .map(|b| b.items.len())
        .filter(|&n| n > 0)
        .collect();
    let step = grid.cell_w as u16 + 1;
    let mut out = Vec::new();
    for (y, row) in (rect.y..).zip(rows_of(&grid)) {
        let Row::Items(band, row) = row else { continue };
        let first = row * grid.columns;
        for column in 0..grid.columns.min(counts[band].saturating_sub(first)) {
            let x = rect.x + 1 + column as u16 * step;
            out.push(Rect::new(x, y, grid.cell_w as u16, 1));
        }
    }
    Some(out)
}

/// Draw the table in the middle of the screen. `false` when it does not fit
/// and nothing was drawn. `said` stands in the bottom line instead of the
/// hint, cut to the box: the table keeps its shape.
pub fn render(
    frame: &mut Frame,
    title: &str,
    hint: &str,
    said: Option<&str>,
    bands: &[Band],
    theme: &Theme,
) -> bool {
    let area = frame.area();
    let (Some((grid, rect)), Some(places)) = (
        place(bands, title, hint, area),
        cells(bands, title, hint, area),
    ) else {
        return false;
    };
    let title = format!(" {title} ");
    let hint = format!(" {} ", said.unwrap_or(hint));
    let paint = Paint::of(theme);
    let line = paint.base;
    let bands: Vec<&Band> = bands.iter().filter(|b| !b.items.is_empty()).collect();
    let named = bands.len() > 1;
    crate::dialog::clear(frame, rect);
    let buf = frame.buffer_mut();
    buf.set_style(rect, paint.base);
    let step = grid.cell_w as u16 + 1;
    for (y, row) in (rect.y..).zip(rows_of(&grid)) {
        match row {
            Row::Top => {
                let top = if named {
                    ["┌", "─", "┐"]
                } else {
                    ["┌", "┬", "┐"]
                };
                rule(buf, rect, y, &grid, top, line);
                inset(buf, rect, rect.x + 1, y, &title, paint.title);
            }
            Row::Name(i) => {
                // the first one opens the columns, the others cross them
                let joint = if i == 0 { "┬" } else { "┼" };
                rule(buf, rect, y, &grid, ["├", joint, "┤"], line);
                let name = format!(" {} ", bands[i].name);
                inset(buf, rect, rect.x + 2, y, &name, paint.title);
            }
            Row::Rule => rule(buf, rect, y, &grid, ["├", "┼", "┤"], line),
            Row::Items(..) => {
                let mut x = rect.x;
                for _ in 0..=grid.columns {
                    buf.set_string(x, y, "│", line);
                    x += step;
                }
            }
            Row::Bottom => {
                rule(buf, rect, y, &grid, ["└", "┴", "┘"], line);
                inset(buf, rect, rect.x + 1, y, &hint, paint.base);
            }
        }
    }
    let of = spots::name_of(&title);
    for (item, at) in bands.iter().flat_map(|b| &b.items).zip(places) {
        cell(buf, at.x, at.y, &grid, item, &paint);
        if let (Some(c), 1) = (item.0.chars().next(), item.0.chars().count()) {
            let code = KeyCode::Char(c);
            spots::note(at, Spot::Key { code, of });
        }
    }
    true
}

/// Runs of blanks as one, for tests: the table sets a key apart from its
/// label.
#[cfg(test)]
pub(crate) fn squeeze(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if !(c == ' ' && out.ends_with(' ')) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;
    use unicode_width::UnicodeWidthStr;

    fn band(name: &str, n: usize, label: &str) -> Band {
        let keys = ('a'..='z').chain('A'..='Z').chain('0'..='9');
        Band {
            name: name.to_string(),
            items: keys
                .take(n)
                .map(|k| (k.to_string(), label.into()))
                .collect(),
        }
    }

    fn shape(bands: &[Band], w: u16, h: u16) -> Grid {
        layout(bands, 0, (w, h)).unwrap_or_else(|| panic!("no table at {w}x{h}"))
    }

    #[test]
    fn as_many_columns_as_the_longest_label_allows_at_most_five() {
        // a cell is a blank, the badge ` k `, a blank, the label and a blank
        let g = shape(&[band("", 40, "123456789012")], 80, 40);
        assert_eq!((g.columns, g.cell_w), (4, 18));
        assert_eq!(g.band_rows, [10]);
        assert!(g.width() <= 80, "{g:?}");
        assert_eq!(shape(&[band("", 40, "ab")], 200, 40).columns, 5);
        // no more columns than the largest band fills
        assert_eq!(shape(&[band("", 2, "ab")], 200, 40).columns, 2);
    }

    #[test]
    fn cells_widen_with_the_screen_up_to_24_columns() {
        let bands = [band("", 10, "abcd")];
        assert_eq!(shape(&bands, 66, 30).cell_w, 12);
        assert_eq!(shape(&bands, 300, 30).cell_w, GROW_CELL);
    }

    #[test]
    fn a_hangul_label_is_two_columns_a_syllable() {
        let g = shape(&[band("", 1, "가나다라마바사아자")], 26, 30);
        assert_eq!(g.cell_w, 24);
    }

    #[test]
    fn a_long_label_does_not_widen_the_cells_past_the_cap() {
        let g = shape(&[band("", 20, &"x".repeat(80))], 100, 40);
        assert_eq!(g.cell_w, MAX_CELL);
        assert_eq!(g.columns, 3);
    }

    #[test]
    fn a_low_screen_drops_the_row_lines_then_the_table() {
        let bands = [band("F", 10, "abcd"), band("C", 10, "abcd")];
        // 5 columns: 2 rows a band
        let full = shape(&bands, 80, 40);
        assert!(full.row_lines);
        assert_eq!(full.band_rows, [2, 2]);
        // top, band line, row, line, row, band line, row, line, row, bottom
        assert_eq!(full.height(), 10);
        assert!(shape(&bands, 80, 11).row_lines);
        let low = shape(&bands, 80, 10);
        assert!(!low.row_lines);
        assert_eq!(low.height(), 8);
        assert!(shape(&bands, 80, 9).height() == 8);
        assert_eq!(layout(&bands, 0, (80, 8)), None);
    }

    #[test]
    fn a_narrow_screen_has_no_table_rather_than_cut_labels() {
        assert_eq!(layout(&[band("", 3, "abcdefgh")], 0, (15, 40)), None);
        assert!(layout(&[band("", 3, "abcdefgh")], 0, (16, 40)).is_some());
        assert_eq!(layout(&[band("", 3, "a")], 0, (0, 0)), None);
        assert_eq!(layout(&[], 0, (80, 24)), None);
    }

    #[test]
    fn the_cells_widen_to_hold_the_title_and_hint() {
        let g = layout(&[band("", 1, "ab")], 40, (80, 24)).unwrap();
        assert!(g.width() >= 40, "{g:?}");
    }

    fn drawn(w: u16, h: u16, bands: &[Band], theme: &Theme) -> Buffer {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            assert!(render(f, "\\ Menu", "Esc closes", None, bands, theme));
        })
        .unwrap();
        term.backend().buffer().clone()
    }

    /// One string a screen row, wide characters once.
    fn lines(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < buf.area.width {
                    let s = buf[(x, y)].symbol();
                    row.push_str(s);
                    x += u16::try_from(s.width().max(1)).unwrap();
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    /// The screen columns that hold a vertical line or a junction.
    fn borders(buf: &Buffer, y: u16) -> Vec<u16> {
        (0..buf.area.width)
            .filter(|&x| "│┌┬┐├┼┤└┴┘".contains(buf[(x, y)].symbol()))
            .collect()
    }

    fn theme() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    #[test]
    fn every_row_has_its_borders_in_the_same_columns() {
        let bands = [
            band("F키", 7, "새 폴더"),
            band("명령", 9, "it's 파일"),
            band("하위 메뉴", 3, "정렬 ▸"),
        ];
        let buf = drawn(80, 30, &bands, &theme());
        let g = shape(&bands, 80, 30);
        let text = lines(&buf);
        let top = text.iter().position(|s| s.contains('┌')).unwrap();
        let bottom = text.iter().position(|s| s.contains('└')).unwrap();
        assert_eq!(bottom - top + 1, g.height(), "{text:#?}");
        let want = borders(&buf, u16::try_from(top + 2).unwrap());
        assert_eq!(want.len(), g.columns + 1, "{text:#?}");
        for pair in want.windows(2) {
            assert_eq!(usize::from(pair[1] - pair[0]), g.cell_w + 1);
        }
        // between the top and bottom borders, which hold the title and hint;
        // a band line has its name over a stretch of the first cell
        for (y, line) in text.iter().enumerate().take(bottom).skip(top + 1) {
            let got = borders(&buf, u16::try_from(y).unwrap());
            assert_eq!(got, want, "{line}");
        }
        assert!(text[top].contains("\\ Menu"), "{text:#?}");
        assert!(text[bottom].contains("Esc closes"), "{text:#?}");
        for (i, name) in ["F키", "명령", "하위 메뉴"].iter().enumerate() {
            let line = text.iter().find(|s| s.contains(name)).unwrap();
            assert!(line.contains(&format!("├─ {name} ─")), "{i}: {line}");
        }
        // centred, and the key bar stays free
        assert_eq!(top, (29 - g.height()) / 2);
        assert_eq!(text[29], "");
    }

    #[test]
    fn one_band_has_no_name_and_junctions_in_its_top_border() {
        let buf = drawn(80, 24, &[band("명령", 12, "abcd")], &theme());
        let text = lines(&buf).join("\n");
        assert!(!text.contains("명령"), "{text}");
        assert!(text.contains('┬') && text.contains('┼') && text.contains('┴'));
    }

    fn luminance(c: Color) -> f64 {
        let Color::Rgb(r, g, b) = c else {
            panic!("not an RGB colour: {c:?}")
        };
        let lin = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    #[test]
    fn the_key_badge_stands_out_in_every_builtin_theme() {
        for name in crate::theme::builtin_names() {
            let theme = crate::theme::builtin(name).unwrap();
            let buf = drawn(60, 20, &[band("", 1, "label")], &theme);
            let y = (0..20)
                .find(|&y| lines(&buf)[usize::from(y)].contains("label"))
                .unwrap();
            let x = (0..60).find(|&x| buf[(x, y)].symbol() == "a").unwrap();
            // ` a `: the blanks around the key are part of the badge
            for x in x - 1..=x + 1 {
                let cell = &buf[(x, y)];
                assert_ne!(cell.fg, cell.bg, "{name}");
                assert_ne!(cell.bg, theme.dialog_bg, "{name}");
                let (a, b) = (luminance(cell.fg), luminance(cell.bg));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(ratio >= 4.5, "{name}: {ratio}");
            }
            assert_eq!(buf[(x + 2, y)].bg, theme.dialog_bg, "{name}");
        }
    }

    #[test]
    fn a_long_label_is_cut_with_an_ellipsis_inside_its_cell() {
        let bands = [band("", 4, &"아주 긴 이름 ".repeat(10))];
        let buf = drawn(80, 24, &bands, &theme());
        let text = lines(&buf);
        let row = text.iter().position(|s| s.contains("아주")).unwrap();
        assert!(text[row].contains('…'), "{text:#?}");
        let want = borders(&buf, u16::try_from(row - 1).unwrap());
        assert_eq!(borders(&buf, u16::try_from(row).unwrap()), want);
    }
}
