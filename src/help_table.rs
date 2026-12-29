//! The help page as framed tables (HDIR-346): a table a section, key and
//! meaning in cells of their own, several pairs side by side on a wide box.
//! [`filter`] works on the data, [`layout`] turns it into drawn lines;
//! `screen` paints them.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::screen::match_ranges;
use crate::ui::fit_width;

/// One section of the help page. An empty title has no name on its border.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    /// The part of the title a search must match to bring the whole section;
    /// `None` is all of the title.
    pub whole_by: Option<String>,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Pair {
        key: String,
        text: String,
        /// It does nothing where the panels are now: drawn dim.
        off: bool,
    },
    /// A line across the whole table.
    Note(String),
}

/// What a piece of a drawn line is, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Frame,
    Title,
    Key,
    Text,
    Hit,
    /// Key and text of a pair that does nothing now.
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawn {
    pub spans: Vec<(String, Part)>,
    /// The source rows (counted through the page) with text on this line.
    pub rows: Vec<usize>,
    /// The entries that have a place on this line, from the left: the source
    /// row and its columns. Beside a longer entry a line of it can be blank.
    pub pairs: Vec<(usize, Range<usize>)>,
}

/// Narrower than this there is no room for a table: the plain list is drawn.
const MIN_TABLE: usize = 30;
/// Most pairs side by side.
const MAX_ACROSS: usize = 3;
/// The widest key cell beside others, and alone.
const KEY_BESIDE: usize = 16;
const KEY_ALONE: usize = 28;
/// A meaning cell narrower than this is not set beside another (unless every
/// meaning is shorter).
const TEXT_BESIDE: usize = 24;
/// Columns of the key in a plain list line.
pub(crate) const KEY_COL: usize = 26;
/// A plain list line of a pair: the key padded to its column, always with a gap.
pub fn pair_line(key: &str, text: &str) -> String {
    let pad = KEY_COL.saturating_sub(key.width()).max(1);
    format!("  {key}{}{text}", " ".repeat(pad))
}

fn row_line(row: &Row) -> String {
    match row {
        Row::Pair { key, text, .. } => pair_line(key, text),
        Row::Note(n) => format!("  {n}"),
    }
}

/// The page as a plain list: `[name]`, then a line a row.
pub fn to_lines(sections: &[Section]) -> Vec<String> {
    let mut out = Vec::new();
    for s in sections {
        if !out.is_empty() {
            out.push(String::new());
        }
        if !s.title.is_empty() {
            out.push(format!("[{}]", s.title));
        }
        out.extend(s.rows.iter().map(row_line));
    }
    out
}

/// The rows that contain `query` (case-insensitive) in their key or meaning,
/// each in its section; a section name (its [`Section::whole_by`], when it has
/// one) that matches brings all of it. With the number of matches.
pub fn filter(sections: &[Section], query: &str) -> (Vec<Section>, usize) {
    let hit = |s: &str| !match_ranges(s, query).is_empty();
    let mut matches = 0;
    let mut out = Vec::new();
    for s in sections {
        let all = hit(s.whole_by.as_deref().unwrap_or(&s.title));
        let rows: Vec<Row> = s
            .rows
            .iter()
            .filter(|r| {
                all || match r {
                    Row::Pair { key, text, .. } => hit(key) || hit(text),
                    Row::Note(n) => hit(n),
                }
            })
            .cloned()
            .collect();
        if all || !rows.is_empty() {
            matches += if all { rows.len().max(1) } else { rows.len() };
            out.push(Section {
                title: s.title.clone(),
                whole_by: s.whole_by.clone(),
                rows,
            });
        }
    }
    (out, matches)
}

/// A tab or line break of a label from the config is drawn as a blank.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The byte ranges of `s` that make its lines in a cell of `width` columns,
/// broken at blanks where there is one.
fn wrap(s: &str, width: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < s.len() {
        let rest = &s[start..];
        let mut used = 0;
        let mut end = rest.len();
        for (at, g) in rest.grapheme_indices(true) {
            used += g.width();
            if used > width && at > 0 {
                end = at;
                break;
            }
        }
        if end < rest.len()
            && !rest[end..].starts_with(' ')
            && let Some(blank) = rest[..end].rfind(' ').filter(|&b| b > 0)
        {
            end = blank;
        }
        out.push((start, start + rest[..end].trim_end().len()));
        start += end;
        start += s[start..].len() - s[start..].trim_start().len();
    }
    out
}

/// `text[range]` as spans, the parts in `hits` marked.
fn marked(
    out: &mut Vec<(String, Part)>,
    text: &str,
    (from, to): (usize, usize),
    hits: &[(usize, usize)],
    plain: Part,
) {
    let mut at = from;
    for &(a, b) in hits {
        let (a, b) = (a.max(at), b.min(to));
        if a >= b {
            continue;
        }
        if a > at {
            out.push((text[at..a].to_string(), plain));
        }
        out.push((text[a..b].to_string(), Part::Hit));
        at = b;
    }
    if to > at {
        out.push((text[at..to].to_string(), plain));
    }
}

fn blanks(n: usize) -> (String, Part) {
    (" ".repeat(n), Part::Text)
}

/// The column widths that every table of a page has.
struct Shape {
    width: usize,
    key_w: usize,
    text_w: Vec<usize>,
}

impl Shape {
    fn of(sections: &[Section], width: usize) -> Shape {
        let pairs = || {
            sections
                .iter()
                .flat_map(|s| &s.rows)
                .filter_map(|r| match r {
                    Row::Pair { key, text, .. } => Some((key.width(), text.width())),
                    Row::Note(_) => None,
                })
        };
        let key_long = pairs().map(|p| p.0).max().unwrap_or(0).max(1);
        let text_long = pairs().map(|p| p.1).max().unwrap_or(0);
        // no more cells side by side than some run of pairs can fill
        let longest_run = sections
            .iter()
            .flat_map(|s| s.rows.split(|r| matches!(r, Row::Note(_))))
            .map(<[Row]>::len)
            .max()
            .unwrap_or(0);
        // a pair takes its two cells, a blank each side of both, two borders
        let beside = key_long.min(KEY_BESIDE) + text_long.clamp(8, TEXT_BESIDE) + 6;
        let across = ((width - 1) / beside).min(longest_run).clamp(1, MAX_ACROSS);
        let key_w = if across > 1 {
            // wider where the meanings have room to spare
            let pair = (width - 1) / across - 6;
            key_long.min((pair * 2 / 5).clamp(KEY_BESIDE, KEY_ALONE))
        } else {
            key_long.min(KEY_ALONE).min(width / 3)
        };
        let room = width - 1 - across * (key_w + 6);
        Shape {
            width,
            key_w,
            text_w: (0..across)
                .map(|i| room / across + usize::from(i < room % across))
                .collect(),
        }
    }

    /// Columns of the borders between cells.
    fn bars(&self) -> Vec<usize> {
        let mut x = 0;
        let mut out = Vec::new();
        for w in &self.text_w {
            x += self.key_w + 3;
            out.push(x);
            x += w + 3;
            out.push(x);
        }
        out.pop();
        out
    }
}

/// A pair to be drawn, with its row number.
#[derive(Clone, Copy)]
struct Cell<'a> {
    row: usize,
    key: &'a str,
    text: &'a str,
    off: bool,
}

/// What stands between two horizontal lines.
enum Block<'a> {
    /// Across the table: a note, or a name too long for the border.
    Wide(String, Part, usize),
    Cells(Vec<Cell<'a>>),
}

/// A horizontal line; `above` and `below` say whether there are cells whose
/// borders it joins, `ends` are its first and last character.
fn rule(
    shape: &Shape,
    ends: (char, char),
    above: bool,
    below: bool,
    title: &str,
    query: &str,
) -> Drawn {
    let mut line = vec!['─'; shape.width];
    let joint = match (above, below) {
        (true, true) => Some('┼'),
        (true, false) => Some('┴'),
        (false, true) => Some('┬'),
        (false, false) => None,
    };
    if let Some(joint) = joint {
        for x in shape.bars() {
            line[x] = joint;
        }
    }
    line[0] = ends.0;
    line[shape.width - 1] = ends.1;
    let spans = if title.is_empty() {
        vec![(line.iter().collect(), Part::Frame)]
    } else {
        let mut spans = vec![(format!("{}─ ", ends.0), Part::Frame)];
        let hits = match_ranges(title, query);
        marked(&mut spans, title, (0, title.len()), &hits, Part::Title);
        // `┌─ ` before the name; a blank after it, unless a border is there
        let after = title.width() + 3;
        if line[after] == '─' {
            line[after] = ' ';
        }
        spans.push((line[after..].iter().collect(), Part::Frame));
        spans
    };
    Drawn {
        spans,
        rows: Vec::new(),
        pairs: Vec::new(),
    }
}

fn wide(shape: &Shape, text: &str, part: Part, row: usize, query: &str, out: &mut Vec<Drawn>) {
    let room = shape.width - 4;
    let hits = match_ranges(text, query);
    for range in wrap(text, room) {
        let mut spans = vec![("│".to_string(), Part::Frame), blanks(1)];
        marked(&mut spans, text, range, &hits, part);
        let used = text[range.0..range.1].width();
        spans.push(blanks(room.saturating_sub(used) + 1));
        spans.push(("│".to_string(), Part::Frame));
        out.push(Drawn {
            spans,
            rows: vec![row],
            pairs: Vec::new(),
        });
    }
}

/// Pairs side by side, filled column by column; the columns differ by one
/// row at most, so that none stays empty while there are pairs enough.
fn cells(shape: &Shape, pairs: &[Cell], query: &str, out: &mut Vec<Drawn>) {
    let across = shape.text_w.len();
    let (base, longer) = (pairs.len() / across, pairs.len() % across);
    for y in 0..pairs.len().div_ceil(across) {
        let row: Vec<_> = (0..across)
            .map(|x| {
                let rows = base + usize::from(x < longer);
                (y < rows).then(|| pairs[x * base + x.min(longer) + y])
            })
            .collect();
        // each cell's text, its lines and its matches
        let contents: Vec<_> = row
            .iter()
            .zip(&shape.text_w)
            .flat_map(|(p, &text_w)| {
                let (key, text) = p.map_or(("", ""), |c| (c.key, c.text));
                let (of_key, of_text) = match p.is_some_and(|c| c.off) {
                    true => (Part::Off, Part::Off),
                    false => (Part::Key, Part::Text),
                };
                [(key, shape.key_w, of_key), (text, text_w, of_text)]
            })
            .map(|(s, w, part)| (s, w, part, wrap(s, w), match_ranges(s, query)))
            .collect();
        let lines = contents.iter().map(|c| c.3.len()).max().unwrap_or(1).max(1);
        // each entry's two cells, without the borders around them
        let mut x = 0;
        let mut pairs = Vec::new();
        for (p, text_w) in row.iter().zip(&shape.text_w) {
            let end = x + shape.key_w + text_w + 6;
            pairs.extend(p.map(|c| (c.row, x + 1..end)));
            x = end;
        }
        for i in 0..lines {
            let mut spans = Vec::new();
            for (s, w, part, ranges, hits) in &contents {
                spans.push(("│".to_string(), Part::Frame));
                spans.push(blanks(1));
                let mut used = 0;
                if let Some(&range) = ranges.get(i) {
                    marked(&mut spans, s, range, hits, *part);
                    used = s[range.0..range.1].width();
                }
                spans.push(blanks(w.saturating_sub(used) + 1));
            }
            spans.push(("│".to_string(), Part::Frame));
            let rows = row
                .iter()
                .enumerate()
                .filter(|(x, _)| contents[x * 2].3.len() > i || contents[x * 2 + 1].3.len() > i)
                .filter_map(|(_, p)| p.map(|c| c.row))
                .collect();
            out.push(Drawn {
                spans,
                rows,
                pairs: pairs.clone(),
            });
        }
    }
}

/// The plain list, cut to the width: for a box too narrow for a table.
fn plain(sections: &[Section], width: usize, query: &str) -> Vec<Drawn> {
    let mut out = Vec::new();
    let mut push = |line: &str, part: Part, rows: Vec<usize>, entry: bool| {
        let fitted = fit_width(&clean(line), width);
        let hits = match_ranges(fitted.trim_end(), query);
        let mut spans = Vec::new();
        marked(&mut spans, &fitted, (0, fitted.len()), &hits, part);
        let pairs = rows.iter().filter(|_| entry).map(|&r| (r, 0..width));
        let pairs = pairs.collect();
        out.push(Drawn { spans, rows, pairs });
    };
    let mut row = 0;
    for (n, s) in sections.iter().enumerate() {
        if n > 0 {
            push("", Part::Text, Vec::new(), false);
        }
        if !s.title.is_empty() {
            push(&format!("[{}]", s.title), Part::Title, Vec::new(), false);
        }
        for r in &s.rows {
            let part = match r {
                Row::Pair { off: true, .. } => Part::Off,
                _ => Part::Text,
            };
            let entry = matches!(r, Row::Pair { .. });
            push(&row_line(r), part, vec![row], entry);
            row += 1;
        }
    }
    out
}

#[cfg(test)]
thread_local! {
    /// How often this thread has laid a page out.
    pub(crate) static LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The page drawn `width` columns wide, the matches of `query` marked. Every
/// line is exactly that wide.
pub fn layout(sections: &[Section], width: usize, query: &str) -> Vec<Drawn> {
    #[cfg(test)]
    LAYOUTS.with(|n| n.set(n.get() + 1));
    if width < MIN_TABLE {
        return plain(sections, width, query);
    }
    let sections: Vec<Section> = sections
        .iter()
        .map(|s| Section {
            title: clean(&s.title),
            whole_by: s.whole_by.clone(),
            rows: s
                .rows
                .iter()
                .map(|r| match r {
                    Row::Pair { key, text, off } => Row::Pair {
                        key: clean(key),
                        text: clean(text),
                        off: *off,
                    },
                    Row::Note(n) => Row::Note(clean(n)),
                })
                .collect(),
        })
        .collect();
    let shape = Shape::of(&sections, width);
    let mut out = Vec::new();
    let mut row = 0;
    let mut above = false;
    for (n, s) in sections.iter().enumerate() {
        let fits = s.title.width() + 4 < width;
        let mut blocks: Vec<Block> = Vec::new();
        if !fits {
            blocks.push(Block::Wide(s.title.clone(), Part::Title, row));
        }
        for r in &s.rows {
            match r {
                Row::Note(text) => blocks.push(Block::Wide(text.clone(), Part::Text, row)),
                Row::Pair { key, text, off } => {
                    let cell = Cell {
                        row,
                        key,
                        text,
                        off: *off,
                    };
                    match blocks.last_mut() {
                        Some(Block::Cells(run)) => run.push(cell),
                        _ => blocks.push(Block::Cells(vec![cell])),
                    }
                }
            }
            row += 1;
        }
        let ends = if n == 0 {
            ('┌', '┐')
        } else {
            ('├', '┤')
        };
        let below = matches!(blocks.first(), Some(Block::Cells(_)));
        let title = if fits { s.title.as_str() } else { "" };
        out.push(rule(&shape, ends, above, below, title, query));
        // a section without rows leaves nothing for the next rule to join
        above = false;
        let mut before: Option<&Block> = None;
        for block in &blocks {
            let is_cells = matches!(block, Block::Cells(_));
            // the columns are closed or opened where notes and pairs meet
            if before.is_some_and(|b| matches!(b, Block::Cells(_)) != is_cells) {
                out.push(rule(&shape, ('├', '┤'), above, is_cells, "", query));
            }
            before = Some(block);
            match block {
                Block::Wide(text, part, row) => wide(&shape, text, *part, *row, query, &mut out),
                Block::Cells(run) => cells(&shape, run, query, &mut out),
            }
            above = is_cells;
        }
    }
    if !out.is_empty() {
        out.push(rule(&shape, ('└', '┘'), above, false, "", query));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::keymap::{Context, Keymap};
    use crate::leader::{Leader, Node};
    use crate::screen::{TextScreen, help_rect, help_sections, render_modal};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use unicode_width::UnicodeWidthStr;

    const SIZES: [(u16, u16); 5] = [(163, 49), (120, 40), (80, 24), (60, 18), (40, 15)];
    const LANGS: [Lang; 2] = [Lang::Ko, Lang::En];

    fn pair(key: &str, text: &str) -> Row {
        Row::Pair {
            off: false,
            key: key.into(),
            text: text.into(),
        }
    }

    fn section(title: &str, rows: Vec<Row>) -> Section {
        Section {
            title: title.into(),
            whole_by: None,
            rows,
        }
    }

    /// The whole page of F1, as the app puts it together.
    fn page_with(l: &Leader) -> Vec<Section> {
        let mut s = help_sections(&Keymap::preset("mdir").unwrap());
        s.extend(crate::leader::help_sections(l, Context::Panel, &|_| false));
        s.extend(crate::leader::help_other_sections(l, &|_, _| false));
        s
    }

    fn whole_help() -> Vec<Section> {
        page_with(&Leader::default())
    }

    /// A menu whose names are hard on anything that reads them back.
    fn users_menu() -> Leader {
        let cfg: crate::keymap::KeysConfig = toml::from_str(
            r#"
            leader_key = ")"
            [leader.Z]
            title = "Copy · a b"
            a = "undo"
            [leader.Y]
            title = "[x] (y)  two  blanks"
            a = "undo"
            [leader.W.b.c.d.e]
            a = "undo"
            [leader_docker.Z]
            title = "Copy · a b"
            a = "docker"
            "#,
        )
        .unwrap();
        let km = Keymap::preset("mdir").unwrap();
        crate::leader::build(&cfg, &km).0
    }

    fn inner_width(w: u16, h: u16) -> usize {
        usize::from(help_rect(Rect::new(0, 0, w, h)).width - 2)
    }

    fn text_of(line: &Drawn) -> String {
        line.spans.iter().map(|(s, _)| s.as_str()).collect()
    }

    fn texts(d: &[Drawn]) -> Vec<String> {
        d.iter().map(text_of).collect()
    }

    /// The cells of a line between borders, without blanks.
    fn line_cells(line: &str) -> Vec<String> {
        assert!(line.starts_with('│') && line.ends_with('│'), "{line:?}");
        let inner = &line['│'.len_utf8()..line.len() - '│'.len_utf8()];
        inner.split('│').map(squeeze).collect()
    }

    /// Takes wide lines from `at` on until they read `want`.
    fn read_wide(lines: &[String], at: &mut usize, want: &str) {
        let want = squeeze(want);
        let mut got = String::new();
        while got != want {
            let cells = line_cells(&lines[*at]);
            assert_eq!(cells.len(), 1, "{want:?}: {:?}", lines[*at]);
            got.push_str(&cells[0]);
            assert!(want.starts_with(&got), "{want:?} != {got:?}");
            *at += 1;
        }
    }

    /// Takes the rows of a run of pairs from `at` on: every pair whole, its
    /// meaning beside its key, nothing else in the cells.
    fn read_pairs(lines: &[String], at: &mut usize, pairs: &[(&str, &str)]) {
        let across = line_cells(&lines[*at]).len() / 2;
        assert!(across > 0, "{:?}", lines[*at]);
        let (base, longer) = (pairs.len() / across, pairs.len() % across);
        for y in 0..pairs.len().div_ceil(across) {
            let start = *at;
            let mut ends = vec![start; across];
            for (x, end) in ends.iter_mut().enumerate() {
                if y >= base + usize::from(x < longer) {
                    continue;
                }
                let (key, text) = pairs[x * base + x.min(longer) + y];
                let (key, text) = (squeeze(key), squeeze(text));
                let (mut k, mut t) = (String::new(), String::new());
                while k != key || t != text {
                    let cells = line_cells(&lines[*end]);
                    assert_eq!(cells.len(), across * 2, "{:?}", lines[*end]);
                    if *end == start {
                        assert!(!cells[x * 2].is_empty() && !cells[x * 2 + 1].is_empty());
                    }
                    k.push_str(&cells[x * 2]);
                    t.push_str(&cells[x * 2 + 1]);
                    let line = &lines[*end];
                    assert!(key.starts_with(&k), "{key:?} != {k:?}: {line}");
                    assert!(text.starts_with(&t), "{text:?} != {t:?}: {line}");
                    *end += 1;
                }
            }
            *at = ends.iter().copied().max().unwrap_or(start);
            for (x, &end) in ends.iter().enumerate() {
                for line in &lines[end..*at] {
                    let cells = line_cells(line);
                    assert!(cells[x * 2].is_empty() && cells[x * 2 + 1].is_empty());
                }
            }
        }
    }

    /// Reads a drawn page of tables back and compares it with its source,
    /// row by row.
    fn read_back(src: &[Section], lines: &[String]) {
        let is_rule = |l: &str| l.starts_with(['┌', '├']);
        let mut at = 0;
        for sec in src {
            assert!(is_rule(&lines[at]), "{:?}", lines[at]);
            // after the name: a blank, or the border that stands there
            let inset = !sec.title.is_empty()
                && lines[at]
                    .split_once(&format!("─ {}", sec.title))
                    .is_some_and(|(_, rest)| rest.starts_with([' ', '┬', '┼', '┴']));
            at += 1;
            // whether what was last read goes across the table
            let mut wide = None;
            if !inset && !sec.title.is_empty() {
                read_wide(lines, &mut at, &sec.title);
                wide = Some(true);
            }
            let note = |r: &Row| matches!(r, Row::Note(_));
            for run in sec.rows.chunk_by(|a, b| note(a) == note(b)) {
                if wide.is_some_and(|w| w != note(&run[0])) {
                    assert!(is_rule(&lines[at]), "{}: {:?}", sec.title, lines[at]);
                    let joint = if note(&run[0]) { '┴' } else { '┬' };
                    assert!(lines[at].contains(joint), "{:?}", lines[at]);
                    at += 1;
                }
                wide = Some(note(&run[0]));
                let mut pairs = Vec::new();
                for row in run {
                    match row {
                        Row::Note(n) => read_wide(lines, &mut at, n),
                        Row::Pair { key, text, .. } => pairs.push((key.as_str(), text.as_str())),
                    }
                }
                if !pairs.is_empty() {
                    read_pairs(lines, &mut at, &pairs);
                }
            }
        }
        assert!(lines[at].starts_with('└'), "{:?}", lines[at]);
        assert_eq!(at + 1, lines.len());
    }

    fn squeeze(s: &str) -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn everything_of_the_whole_help_is_on_the_page_at_every_size() {
        for lang in LANGS {
            with_lang(lang, || {
                for l in [Leader::default(), users_menu()] {
                    let src = page_with(&l);
                    assert!(src.len() > 20);
                    assert!(src.iter().map(|s| s.rows.len()).sum::<usize>() > 200);
                    for (w, h) in SIZES {
                        read_back(&src, &texts(&layout(&src, inner_width(w, h), "")));
                    }
                }
            });
        }
    }

    #[test]
    fn the_sources_give_whole_keys_and_every_binding() {
        for lang in LANGS {
            with_lang(lang, || {
                let km = Keymap::preset("mdir").unwrap();
                let all = help_sections(&km);
                for ctx in [Context::Panel, Context::Viewer, Context::Follow] {
                    for (keys, action) in km.describe(ctx) {
                        let want = pair(&keys, crate::screen::action_label(action));
                        assert!(all.iter().any(|s| s.rows.contains(&want)), "{want:?}");
                    }
                }
                let rules = pair(">10M  >=1K  <500  <=2G  =0", "");
                let Row::Pair { key, .. } = rules else {
                    unreachable!()
                };
                assert!(
                    all.iter()
                        .flat_map(|s| &s.rows)
                        .any(|r| matches!(r, Row::Pair { key: k, .. } if *k == key))
                );
            });
        }
    }

    #[test]
    fn all_lines_have_one_width_and_the_verticals_stand_under_each_other() {
        for lang in LANGS {
            with_lang(lang, || {
                let src = whole_help();
                for (w, h) in SIZES {
                    let inner = inner_width(w, h);
                    let lines = texts(&layout(&src, inner, ""));
                    // columns of the borders of the pair rows
                    let at = |l: &str, pick: fn(char) -> bool| -> Vec<usize> {
                        let mut x = 0;
                        let mut out = Vec::new();
                        for c in l.chars() {
                            if pick(c) {
                                out.push(x);
                            }
                            x += UnicodeWidthStr::width(c.to_string().as_str());
                        }
                        out
                    };
                    let mut seen: Option<Vec<usize>> = None;
                    for l in &lines {
                        assert_eq!(l.width(), inner, "{lang:?} {w}x{h} {l:?}");
                        let bars = at(l, |c| c == '│');
                        if bars.len() > 2 {
                            let want = seen.get_or_insert_with(|| bars.clone());
                            assert_eq!(&bars, want, "{lang:?} {w}x{h} {l:?}");
                        }
                    }
                    let want = seen.expect("there are pair rows");
                    for l in &lines {
                        for x in at(l, |c| "┬┼┴".contains(c)) {
                            assert!(want.contains(&x), "{l:?}");
                        }
                    }
                }
            });
        }
    }

    fn pairs_across(lines: &[String]) -> usize {
        let bars = lines
            .iter()
            .map(|l| l.matches('│').count())
            .max()
            .unwrap_or(0);
        (bars - 1) / 2
    }

    #[test]
    fn a_wide_box_sets_pairs_side_by_side_and_a_narrow_one_does_not() {
        with_lang(Lang::En, || {
            let src = whole_help();
            let across = |w, h| pairs_across(&texts(&layout(&src, inner_width(w, h), "")));
            assert_eq!(across(163, 49), 2);
            assert_eq!(across(120, 40), 2);
            assert_eq!(across(80, 24), 1);
            assert_eq!(across(60, 18), 1);
            assert_eq!(across(40, 15), 1);
            assert_eq!(pairs_across(&texts(&layout(&src, 200, ""))), 3);
        });
    }

    #[test]
    fn beside_others_the_key_cell_grows_where_there_is_room() {
        let keys = "F2, Shift+F6, Alt+2";
        let src = [section("T", vec![pair(keys, &"m".repeat(30))])];
        assert!(texts(&layout(&src, 128, ""))[1].contains(keys));
    }

    /// Columns of the cells of the pair lines, and which of them have text.
    fn filled(lines: &[String]) -> Vec<bool> {
        let mut out: Vec<bool> = Vec::new();
        for l in lines.iter().filter(|l| l.starts_with('│')) {
            let cells: Vec<&str> = l.trim_matches('│').split('│').collect();
            if cells.len() > 1 {
                out.resize(cells.len(), false);
                for (used, cell) in out.iter_mut().zip(cells) {
                    *used |= !cell.trim().is_empty();
                }
            }
        }
        out
    }

    #[test]
    fn a_search_leaves_no_column_empty() {
        with_lang(Lang::Ko, || {
            let (kept, _) = filter(&whole_help(), "압축");
            let most = kept.iter().map(|s| s.rows.len()).max().unwrap();
            let lines = texts(&layout(&kept, inner_width(163, 49), "압축"));
            let cols = filled(&lines);
            assert!(cols.len() / 2 <= most, "{most}: {lines:#?}");
            assert!(cols.iter().all(|&u| u), "{lines:#?}");
        });
    }

    #[test]
    fn no_more_pairs_across_than_a_section_has() {
        let of = |n: usize| {
            let rows = (0..n).map(|i| pair("k", &i.to_string())).collect();
            let src = [section("One", rows), section("Two", vec![pair("z", "z")])];
            filled(&texts(&layout(&src, 128, "")))
        };
        for (hits, across) in [(1, 1), (2, 2), (3, 3), (4, 3), (7, 3)] {
            assert_eq!(of(hits), vec![true; across * 2], "{hits}");
        }
    }

    #[test]
    fn pairs_fill_column_by_column_and_sections_share_a_border() {
        let src = [
            section("One", vec![pair("a", "1"), pair("b", "2"), pair("c", "3")]),
            section("Two", vec![pair("d", "4")]),
        ];
        let lines = texts(&layout(&src, 40, ""));
        assert_eq!(lines.len(), 6, "{lines:#?}");
        assert!(lines[0].starts_with("┌─ One ") && lines[0].contains('┬'));
        let cells = |l: &str| -> Vec<String> {
            l.trim_matches('│')
                .split('│')
                .map(|c| c.trim().to_string())
                .collect()
        };
        assert_eq!(cells(&lines[1]), ["a", "1", "c", "3"]);
        assert_eq!(cells(&lines[2]), ["b", "2", "", ""]);
        assert!(lines[3].starts_with("├─ Two ") && lines[3].contains('┼'));
        assert!(lines[5].starts_with('└') && lines[5].contains('┴'));
    }

    #[test]
    fn a_long_cell_goes_on_in_the_next_line_breaking_at_words() {
        let text = "하나 둘 셋 넷 다섯 여섯 일곱 여덟 아홉 열 하나 둘 셋 넷 다섯";
        let src = [section(
            "T",
            vec![pair("Alt+F1, Ctrl+Shift+PageDown", text)],
        )];
        let lines = texts(&layout(&src, 40, ""));
        assert!(lines.len() > 4, "{lines:#?}");
        let words: Vec<&str> = lines[1..lines.len() - 1]
            .iter()
            .flat_map(|l| l.split('│').nth(2).unwrap().split_whitespace())
            .collect();
        assert_eq!(words, text.split_whitespace().collect::<Vec<_>>());
    }

    #[test]
    fn a_rule_closes_the_columns_where_notes_and_pairs_meet() {
        let note = || Row::Note("plain words".into());
        let rows = vec![pair("a", "b"), pair("c", "d"), note(), pair("e", "f")];
        let src = [section("T", rows)];
        let lines = texts(&layout(&src, 40, ""));
        assert_eq!(lines.len(), 7, "{lines:#?}");
        assert!(
            lines[2].starts_with('├') && lines[2].contains('┴'),
            "{lines:#?}"
        );
        assert!(!lines[2].contains('┬') && !lines[2].contains('┼'));
        assert!(
            lines[4].starts_with('├') && lines[4].contains('┬'),
            "{lines:#?}"
        );
        read_back(&src, &lines);
    }

    #[test]
    fn a_note_goes_across_the_table() {
        let src = [section(
            "T",
            vec![
                Row::Note("plain words".into()),
                pair("a", "b"),
                pair("c", "d"),
            ],
        )];
        let lines = texts(&layout(&src, 40, ""));
        assert_eq!(lines[1].matches('│').count(), 2, "{lines:#?}");
        assert!(lines[1].contains("plain words"));
        assert!(!lines[0].contains('┬'), "nothing to join above a note");
        assert!(lines[2].contains('┬'), "{lines:#?}");
        assert_eq!(lines[3].matches('│').count(), 5);
        assert!(lines[4].contains('┴'));
    }

    #[test]
    fn a_title_too_long_for_the_border_is_still_whole() {
        let title = "a very long name of a section that no border holds";
        let src = [section(title, vec![pair("a", "b")])];
        read_back(&src, &texts(&layout(&src, 38, "")));
    }

    #[test]
    fn below_what_a_table_needs_it_is_the_plain_list() {
        let src = [section("T", vec![pair("a", "b")])];
        let lines = texts(&layout(&src, 25, ""));
        assert_eq!(lines[0].trim_end(), "[T]");
        assert_eq!(lines[1], format!("  a{}…", " ".repeat(21)));
        assert!(lines.iter().all(|l| l.width() == 25 && !l.contains('│')));
        for w in 0..45 {
            layout(&src, w, "a");
        }
    }

    #[test]
    fn matches_are_marked_also_across_a_wrap() {
        let src = [section(
            "Find",
            vec![pair("k", "aaaa bbbb cccc dddd eeee ffff")],
        )];
        let d = layout(&src, 30, "bbbb cccc dddd eeee");
        let hit: String = d
            .iter()
            .flat_map(|l| &l.spans)
            .filter(|(_, p)| *p == Part::Hit)
            .map(|(s, _)| squeeze(s))
            .collect();
        assert_eq!(hit, "bbbbccccddddeeee");
        let d = layout(&src, 93, "find");
        assert!(d[0].spans.contains(&("Find".to_string(), Part::Hit)));
    }

    #[test]
    fn filter_matches_key_or_meaning_and_a_name_brings_its_section() {
        let src = [
            section("Panel", vec![pair("F5", "copy"), pair("F6", "move")]),
            section("Dialog", vec![pair("Enter", "ok")]),
        ];
        let (s, n) = filter(&src, "move");
        assert_eq!(
            (s, n),
            (vec![section("Panel", vec![pair("F6", "move")])], 1)
        );
        let (s, n) = filter(&src, "f5");
        assert_eq!((s[0].rows.len(), n), (1, 1));
        let (s, n) = filter(&src, "dial");
        assert_eq!((s, n), (vec![src[1].clone()], 1));
        assert_eq!(filter(&src, "zzz"), (Vec::new(), 0));
    }

    fn entries(g: &crate::leader::Group, prefix: &str, deep: bool, out: &mut Vec<Row>) {
        for it in &g.items {
            let key = format!("{prefix}{}", it.key);
            out.push(pair(&key, &it.text()));
            if let Node::Group(sub) = &it.node
                && deep
            {
                entries(sub, &format!("{key} "), deep, out);
            }
        }
    }

    const VIEWS: [Context; 17] = [
        Context::Viewer,
        Context::Trash,
        Context::Search,
        Context::Cleanup,
        Context::Docker,
        Context::Services,
        Context::Packages,
        Context::Cron,
        Context::Env,
        Context::Companion,
        Context::Wiki,
        Context::Plugin,
        Context::Git,
        Context::Shell,
        Context::Favorites,
        Context::Aliases,
        Context::Locations,
    ];

    #[test]
    fn the_leader_rows_are_the_menus_entries() {
        for lang in LANGS {
            with_lang(lang, || {
                for l in [Leader::default(), users_menu()] {
                    let lead = l.keys[0];
                    for ctx in [Context::Panel, Context::Viewer] {
                        let menu = l.menu_for(ctx).unwrap();
                        // the menu, then all of each sub-menu
                        let mut want = vec![Vec::new()];
                        entries(menu, &format!("{lead} "), false, &mut want[0]);
                        for it in &menu.items {
                            if let Node::Group(sub) = &it.node {
                                let mut rows = Vec::new();
                                entries(sub, &format!("{lead} {} ", it.key), true, &mut rows);
                                want.push(rows);
                            }
                        }
                        let mut got = crate::leader::help_sections(&l, ctx, &|_| false);
                        for s in &got {
                            assert!(s.title.starts_with(&format!("{lead} ")), "{}", s.title);
                        }
                        let (notes, pairs): (Vec<_>, Vec<_>) = std::mem::take(&mut got[0].rows)
                            .into_iter()
                            .partition(|r| matches!(r, Row::Note(_)));
                        got[0].rows = pairs;
                        let got: Vec<_> = got.into_iter().map(|s| s.rows).collect();
                        assert_eq!(got, want, "{lang:?} {ctx:?}");
                        let fkeys = menu.items.iter().any(|i| i.fkey);
                        assert_eq!(notes.len(), 2 + usize::from(fkeys), "{notes:?}");
                    }
                    let want: Vec<Vec<Row>> = VIEWS
                        .iter()
                        .filter_map(|&c| l.menu_for(c).filter(|m| !m.items.is_empty()))
                        .map(|m| {
                            let mut rows = Vec::new();
                            entries(m, &format!("{lead} "), false, &mut rows);
                            rows
                        })
                        .collect();
                    let got: Vec<Vec<Row>> = crate::leader::help_other_sections(&l, &|_, _| false)
                        .into_iter()
                        .map(|s| s.rows)
                        .collect();
                    assert_eq!(got, want, "{lang:?}");
                }
            });
        }
    }

    #[test]
    fn a_users_names_stay_as_written() {
        with_lang(Lang::En, || {
            let l = users_menu();
            let panel = crate::leader::help_sections(&l, Context::Panel, &|_| false);
            assert_eq!(panel[0].title, ") menu");
            assert!(panel.iter().any(|s| s.title == ") Z Copy · a b"));
            let undo = crate::screen::action_label(crate::keymap::Action::Undo);
            for (key, text) in [
                (") Z", "Copy · a b ▸"),
                (") Y", "[x] (y)  two  blanks ▸"),
                (") Z a", undo),
                (") W b c d e a", undo),
            ] {
                let has = |s: &Section| s.rows.contains(&pair(key, text));
                assert!(panel.iter().any(has), "{key} {text}");
            }
            let docker = crate::leader::help_other_sections(&l, &|_, _| false)
                .into_iter()
                .find(|s| s.title.contains("Docker"))
                .unwrap();
            assert!(docker.rows.contains(&pair(") Z", "Copy · a b ▸")));
            let made_up =
                |r: &Row| matches!(r, Row::Pair { key, .. } if key == ") a" || key == ") b");
            let z = docker.rows.iter().filter(|r| made_up(r)).count();
            let real = l.menu_for(Context::Docker).unwrap();
            assert_eq!(
                z,
                real.items.iter().filter(|i| "ab".contains(i.key)).count()
            );
        });
    }

    /// The box drawn: its inner rows without the search line, and its bottom.
    fn draw(s: &mut TextScreen, w: u16, h: u16) -> (Vec<String>, String) {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_modal(f, s, &theme)).unwrap();
        let buf = t.backend().buffer().clone();
        let r = help_rect(Rect::new(0, 0, w, h));
        let row = |y: u16| {
            let mut out = String::new();
            let mut x = r.x + 1;
            while x < r.right() - 1 {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += u16::try_from(sym.width().max(1)).unwrap();
            }
            out
        };
        (
            (r.y + 1..r.bottom() - 2).map(row).collect(),
            row(r.bottom() - 1),
        )
    }

    fn screen() -> TextScreen {
        TextScreen::boxed("Help", whole_help())
    }

    #[test]
    fn the_box_draws_the_layout_scrolls_by_its_lines_and_says_where_it_is() {
        use crate::keymap::Action;
        with_lang(Lang::Ko, || {
            let mut s = screen();
            let (body, bottom) = draw(&mut s, 120, 40);
            let inner = inner_width(120, 40);
            let page = texts(&layout(&whole_help(), inner, ""));
            assert_eq!(body, page[..body.len()]);
            let at = |last: usize| format!(" {last}/{} ", page.len());
            assert!(bottom.contains(&at(body.len())), "{bottom}");
            s.apply(Action::End);
            assert_eq!(s.scroll, page.len() - body.len());
            let (body, bottom) = draw(&mut s, 120, 40);
            assert_eq!(body.last(), page.last());
            assert!(bottom.contains(&at(page.len())), "{bottom}");
            s.apply(Action::PageDown);
            s.apply(Action::CursorDown);
            assert_eq!(s.scroll, page.len() - body.len());
            s.apply(Action::Home);
            s.apply(Action::PageDown);
            assert_eq!(s.scroll, body.len());
        });
    }

    #[test]
    fn a_resize_keeps_the_place_and_clamps() {
        use crate::keymap::Action;
        with_lang(Lang::En, || {
            let mut s = screen();
            let (body, _) = draw(&mut s, 80, 24);
            for _ in 0..3 {
                s.apply(Action::PageDown);
            }
            let top = layout(&whole_help(), inner_width(80, 24), "")[s.scroll]
                .rows
                .clone();
            assert!(!body.is_empty() && !top.is_empty());
            let (_, _) = draw(&mut s, 163, 49);
            let wide = layout(&whole_help(), inner_width(163, 49), "");
            assert!(
                wide[s.scroll].rows.contains(&top[0]),
                "{top:?} {:?}",
                wide[s.scroll]
            );
            s.apply(Action::End);
            let (body, _) = draw(&mut s, 163, 90);
            assert_eq!(s.scroll, wide.len() - body.len());
        });
    }

    #[test]
    fn the_search_lays_the_rest_out_anew() {
        use crate::keymap::Action;
        with_lang(Lang::En, || {
            let mut s = screen();
            draw(&mut s, 163, 49);
            s.apply(Action::End);
            for c in "docker".chars() {
                s.type_char(c);
            }
            assert_eq!(s.scroll, 0);
            let (kept, n) = filter(&whole_help(), "docker");
            assert_eq!(s.match_count(), Some(n));
            let want = texts(&layout(&kept, inner_width(163, 49), "docker"));
            let (body, bottom) = draw(&mut s, 163, 49);
            let shown = want.len().min(body.len());
            assert_eq!(body[..shown], want[..shown]);
            assert_eq!(!bottom.contains('/'), want.len() <= body.len());
            s.apply(Action::End);
            assert_eq!(s.scroll, want.len().saturating_sub(body.len()));
        });
    }

    /// Every rule of a drawn table page has a junction exactly where a
    /// vertical line of the line above or below meets it; only the columns of
    /// its own section name are exempt.
    fn joined(lines: &[Drawn], what: &str) {
        // a character a column, a wide one followed by fillers
        let grid: Vec<Vec<char>> = lines
            .iter()
            .map(|l| {
                text_of(l)
                    .chars()
                    .flat_map(|c| {
                        let w = UnicodeWidthStr::width(c.to_string().as_str());
                        std::iter::once(c).chain(std::iter::repeat_n('\0', w.saturating_sub(1)))
                    })
                    .collect()
            })
            .collect();
        let is_rule = |l: &[char]| matches!(l.first(), Some('┌' | '├' | '└'));
        for (i, line) in grid.iter().enumerate() {
            if !is_rule(line) {
                continue;
            }
            let mut named = Vec::new();
            let mut x = 0;
            for (text, part) in &lines[i].spans {
                if matches!(part, Part::Title | Part::Hit) {
                    named.extend(x..x + text.width());
                }
                x += text.width();
            }
            let bar = |j: Option<usize>, x: usize| {
                j.and_then(|j| grid.get(j))
                    .is_some_and(|l| !is_rule(l) && l[x] == '│')
            };
            for x in (1..line.len() - 1).filter(|x| !named.contains(x)) {
                let allowed: &[char] = match (bar(i.checked_sub(1), x), bar(Some(i + 1), x)) {
                    (true, true) => &['┼'],
                    (true, false) => &['┴'],
                    (false, true) => &['┬'],
                    // `─ ` before the name and the blank after it
                    (false, false) => &['─', ' '],
                };
                assert!(
                    allowed.contains(&line[x]),
                    "{what}: line {i} column {x}: {:?}\n{}",
                    line[x],
                    texts(&lines[i.saturating_sub(1)..(i + 2).min(lines.len())]).join("\n")
                );
            }
        }
    }

    #[test]
    fn every_vertical_line_has_its_junction_and_no_junction_stands_alone() {
        for lang in LANGS {
            with_lang(lang, || {
                let km = Keymap::preset("mdir").unwrap();
                let pages = [
                    whole_help(),
                    page_with(&users_menu()),
                    crate::screen::viewer_help_sections(&km, &|_, _| false),
                    crate::screen::key_settings_sections(
                        None,
                        false,
                        "mdir",
                        &km,
                        &crate::leader::Leader::default(),
                    ),
                ];
                for src in &pages {
                    // every narrow width, then steps: the names change places
                    for width in (MIN_TABLE..60).chain((60..=170).step_by(7)) {
                        for query in ["", "docker", "F5", "복사", "Git", "a"] {
                            let (kept, _) = filter(src, query);
                            let kept = if query.is_empty() { src } else { &kept };
                            joined(&layout(kept, width, query), &format!("{width} {query}"));
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn junctions_hold_around_names_of_any_length_and_empty_sections() {
        for len in 1..50 {
            let name = "n".repeat(len);
            let rows = || vec![pair("a", "b"), pair("c", "d")];
            let src = [
                section("One", rows()),
                section(&name, rows()),
                section(&name, Vec::new()),
                section("", vec![Row::Note("words".into())]),
                section(&name, vec![Row::Note("words".into()), pair("e", "f")]),
                section("", Vec::new()),
                section("Last", rows()),
            ];
            for width in MIN_TABLE..=100 {
                joined(&layout(&src, width, ""), &format!("{len} at {width}"));
            }
        }
    }

    #[test]
    fn at_the_narrowest_table_widths_nothing_is_lost() {
        for lang in LANGS {
            with_lang(lang, || {
                for l in [Leader::default(), users_menu()] {
                    let src = page_with(&l);
                    for width in 30..=37 {
                        read_back(&src, &texts(&layout(&src, width, "")));
                    }
                }
            });
        }
    }

    #[test]
    fn a_korean_query_splitting_the_marks_keeps_one_width() {
        with_lang(Lang::Ko, || {
            let src = whole_help();
            for query in ["한", "파일 ", "동", "로 이동", "ㅎ"] {
                let (kept, _) = filter(&src, query);
                for width in 25..=170 {
                    for l in layout(&kept, width, query) {
                        assert_eq!(text_of(&l).width(), width, "{query:?} {width} {l:?}");
                    }
                }
            }
            // one that has to be split over two lines
            let src = [section("T", vec![pair("k", &"가나다라 ".repeat(12))])];
            for width in 30..=60 {
                let d = layout(&src, width, "라 가나");
                assert!(d.iter().all(|l| text_of(l).width() == width), "{width}");
                assert!(d.iter().flat_map(|l| &l.spans).any(|s| s.1 == Part::Hit));
            }
        });
    }

    #[test]
    fn a_new_width_while_searching_keeps_the_search_and_the_place() {
        use crate::keymap::Action;
        with_lang(Lang::En, || {
            let mut s = screen();
            draw(&mut s, 80, 24);
            for c in "file".chars() {
                s.type_char(c);
            }
            s.apply(Action::PageDown);
            let (kept, _) = filter(&whole_help(), "file");
            let narrow = layout(&kept, inner_width(80, 24), "file");
            // (a divider on top holds no entry to keep)
            while narrow[s.scroll].rows.is_empty() {
                s.apply(Action::CursorDown);
            }
            let top = narrow[s.scroll].rows.clone();
            assert!(s.scroll > 0 && !top.is_empty());
            let (body, bottom) = draw(&mut s, 163, 20);
            let wide = layout(&kept, inner_width(163, 20), "file");
            assert!(wide.len() > body.len(), "{}", wide.len());
            assert_eq!(body, texts(&wide)[s.scroll..s.scroll + body.len()]);
            let in_view = &wide[s.scroll..s.scroll + body.len()];
            assert!(in_view.iter().any(|l| l.rows.contains(&top[0])));
            let at = format!(" {}/{} ", s.scroll + body.len(), wide.len());
            assert!(bottom.contains(&at), "{at}: {bottom}");
        });
    }

    #[test]
    fn a_cleared_search_is_the_whole_page_from_the_top() {
        use crate::keymap::Action;
        with_lang(Lang::Ko, || {
            let mut s = screen();
            draw(&mut s, 120, 40);
            s.type_char('복');
            s.type_char('사');
            s.apply(Action::End);
            assert!(s.clear_query());
            assert_eq!((s.scroll, s.match_count()), (0, None));
            let (body, bottom) = draw(&mut s, 120, 40);
            let page = texts(&layout(&whole_help(), inner_width(120, 40), ""));
            assert_eq!(body, page[..body.len()]);
            let at = format!(" {}/{} ", body.len(), page.len());
            assert!(bottom.contains(&at), "{at}: {bottom}");
        });
    }

    #[test]
    fn scrolling_across_the_border_of_table_and_plain_list_keeps_the_row() {
        use crate::keymap::Action;
        with_lang(Lang::En, || {
            // inner 30 is the narrowest table, 29 the widest plain list
            assert_eq!((inner_width(32, 24), inner_width(31, 24)), (30, 29));
            let mut s = screen();
            draw(&mut s, 32, 24);
            for _ in 0..4 {
                s.apply(Action::PageDown);
            }
            let row = |s: &TextScreen, width: usize| {
                let page = layout(&whole_help(), width, "");
                page[s.scroll..]
                    .iter()
                    .flat_map(|l| l.rows.first())
                    .next()
                    .copied()
                    .unwrap()
            };
            let top = row(&s, 30);
            for (w, width) in [(31, 29), (32, 30), (31, 29)] {
                let (body, _) = draw(&mut s, w, 24);
                let page = texts(&layout(&whole_help(), width, ""));
                let want = &page[s.scroll..s.scroll + body.len()];
                let squeezed = |v: &[String]| v.iter().map(|l| squeeze(l)).collect::<Vec<_>>();
                assert_eq!(squeezed(&body), squeezed(want), "{width}");
                assert_eq!(row(&s, width), top, "{width}");
                s.apply(Action::CursorDown);
                s.apply(Action::CursorUp);
            }
        });
    }
}
