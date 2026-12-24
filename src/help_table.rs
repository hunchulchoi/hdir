//! The help page as framed tables (HDIR-346): a table a section, key and
//! meaning in cells of their own, several pairs side by side on a wide box.
//! [`parse`] and [`filter`] work on the data, [`layout`] turns it into drawn
//! lines; `screen` paints them.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::screen::match_ranges;
use crate::ui::fit_width;

/// One section of the help page. An empty title has no name on its border.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Pair {
        key: String,
        text: String,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawn {
    pub spans: Vec<(String, Part)>,
    /// The source rows (counted through the page) with text on this line.
    pub rows: Vec<usize>,
}

impl Drawn {
    pub fn plain(&self) -> String {
        self.spans.iter().map(|(s, _)| s.as_str()).collect()
    }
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
/// Columns of the key in the leader menu's lines (see `leader::help_lines_for`).
const LEADER_KEY_COL: usize = 14;

/// A plain list line of a pair: the key padded to its column, always with a gap.
pub fn pair_line(key: &str, text: &str) -> String {
    let pad = KEY_COL.saturating_sub(key.width()).max(1);
    format!("  {key}{}{text}", " ".repeat(pad))
}

fn is_header(l: &str) -> bool {
    l.starts_with('[') && l.trim_end().ends_with(']')
}

fn pair(key: &str, text: &str) -> Row {
    Row::Pair {
        key: key.to_string(),
        text: text.to_string(),
    }
}

/// Where the strings of the leader menu's help come from.
enum Source {
    Other,
    /// One entry a line, the keys from the leader key on.
    Leader(char),
    /// Entries run together with ` · `.
    LeaderRun,
}

fn source_of(title: &str) -> Source {
    let run = ["리더 키 메뉴:", "Leader key menu:"];
    let one = ["리더 키 메뉴 (", "Leader key menu ("];
    if run.iter().any(|p| title.starts_with(p)) {
        return Source::LeaderRun;
    }
    match title.trim_end_matches(')').chars().last() {
        Some(lead) if one.iter().any(|p| title.starts_with(p)) => Source::Leader(lead),
        _ => Source::Other,
    }
}

/// `s` cut after `width` display columns.
fn split_at_width(s: &str, width: usize) -> (&str, &str) {
    let mut used = 0;
    for (at, g) in s.grapheme_indices(true) {
        if used >= width {
            return s.split_at(at);
        }
        used += g.width();
    }
    (s, "")
}

/// The rows of one plain line under a section of this source.
fn parse_line(source: &Source, line: &str, out: &mut Vec<Row>) {
    let note = || Row::Note(line.trim().to_string());
    let Some(body) = line.strip_prefix("  ") else {
        out.push(note());
        return;
    };
    match source {
        Source::Leader(lead) => {
            if body.starts_with(&format!("{lead} ")) {
                let (key, text) = split_at_width(body, LEADER_KEY_COL);
                out.push(pair(key.trim_end(), text));
            } else {
                out.push(note());
            }
        }
        Source::LeaderRun => {
            let mut entries: Vec<(char, String)> = Vec::new();
            for piece in body.split(" · ") {
                let mut chars = piece.chars();
                match (chars.next(), chars.next(), entries.last_mut()) {
                    (Some(key), Some(' '), _) => entries.push((key, chars.collect())),
                    // a ` · ` inside a label
                    (_, _, Some((_, text))) => {
                        text.push_str(" · ");
                        text.push_str(piece);
                    }
                    _ => out.push(Row::Note(piece.to_string())),
                }
            }
            out.extend(entries.iter().map(|(k, text)| pair(&k.to_string(), text)));
        }
        Source::Other => out.push(note()),
    }
}

/// Sections from the leader menu's help lines: `[name]` headers, then the
/// lines of each. A line of another kind is a note; the other pages give
/// their pairs as data.
pub fn parse(lines: &[String]) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut source = Source::Other;
    for l in lines.iter().filter(|l| !l.trim().is_empty()) {
        if is_header(l) {
            let title = l.trim_end();
            let title = &title[1..title.len() - 1];
            source = source_of(title);
            out.push(Section {
                title: title.to_string(),
                rows: Vec::new(),
            });
            continue;
        }
        if out.is_empty() {
            out.push(Section {
                title: String::new(),
                rows: Vec::new(),
            });
        }
        if let Some(section) = out.last_mut() {
            parse_line(&source, l, &mut section.rows);
        }
    }
    out
}

fn row_line(row: &Row) -> String {
    match row {
        Row::Pair { key, text } => pair_line(key, text),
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
/// each in its section; a section name that matches brings all of it. With
/// the number of matches.
pub fn filter(sections: &[Section], query: &str) -> (Vec<Section>, usize) {
    let hit = |s: &str| !match_ranges(s, query).is_empty();
    let mut matches = 0;
    let mut out = Vec::new();
    for s in sections {
        let all = hit(&s.title);
        let rows: Vec<Row> = s
            .rows
            .iter()
            .filter(|r| {
                all || match r {
                    Row::Pair { key, text } => hit(key) || hit(text),
                    Row::Note(n) => hit(n),
                }
            })
            .cloned()
            .collect();
        if all || !rows.is_empty() {
            matches += if all { rows.len().max(1) } else { rows.len() };
            out.push(Section {
                title: s.title.clone(),
                rows,
            });
        }
    }
    (out, matches)
}

/// A tab or line break of a label from the config is drawn as a blank.
fn clean(s: &str) -> String {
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
                    Row::Pair { key, text } => Some((key.width(), text.width())),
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

/// What stands between two horizontal lines.
enum Block<'a> {
    /// Across the table: a note, or a name too long for the border.
    Wide(String, Part, usize),
    /// A run of pairs, with their row numbers.
    Cells(Vec<(usize, &'a str, &'a str)>),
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
        // `┌─ ` before the name, a blank after it
        let rest: String = line[title.width() + 4..].iter().collect();
        spans.push((format!(" {rest}"), Part::Frame));
        spans
    };
    Drawn {
        spans,
        rows: Vec::new(),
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
        });
    }
}

/// Pairs side by side, filled column by column; the columns differ by one
/// row at most, so that none stays empty while there are pairs enough.
fn cells(shape: &Shape, pairs: &[(usize, &str, &str)], query: &str, out: &mut Vec<Drawn>) {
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
                let (key, text) = p.map_or(("", ""), |(_, k, t)| (k, t));
                [(key, shape.key_w, Part::Key), (text, text_w, Part::Text)]
            })
            .map(|(s, w, part)| (s, w, part, wrap(s, w), match_ranges(s, query)))
            .collect();
        let lines = contents.iter().map(|c| c.3.len()).max().unwrap_or(1).max(1);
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
                .filter_map(|(_, p)| p.map(|p| p.0))
                .collect();
            out.push(Drawn { spans, rows });
        }
    }
}

/// The plain list, cut to the width: for a box too narrow for a table.
fn plain(sections: &[Section], width: usize, query: &str) -> Vec<Drawn> {
    let mut row = 0;
    to_lines(sections)
        .iter()
        .map(|l| {
            let fitted = fit_width(&clean(l), width);
            let part = if is_header(l) {
                Part::Title
            } else {
                Part::Text
            };
            let mut spans = Vec::new();
            let hits = match_ranges(fitted.trim_end(), query);
            marked(&mut spans, &fitted, (0, fitted.len()), &hits, part);
            let rows = if is_header(l) || l.is_empty() {
                Vec::new()
            } else {
                row += 1;
                vec![row - 1]
            };
            Drawn { spans, rows }
        })
        .collect()
}

/// The page drawn `width` columns wide, the matches of `query` marked. Every
/// line is exactly that wide.
pub fn layout(sections: &[Section], width: usize, query: &str) -> Vec<Drawn> {
    if width < MIN_TABLE {
        return plain(sections, width, query);
    }
    let sections: Vec<Section> = sections
        .iter()
        .map(|s| Section {
            title: clean(&s.title),
            rows: s
                .rows
                .iter()
                .map(|r| match r {
                    Row::Pair { key, text } => pair(&clean(key), &clean(text)),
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
                Row::Pair { key, text } => match blocks.last_mut() {
                    Some(Block::Cells(run)) => run.push((row, key, text)),
                    _ => blocks.push(Block::Cells(vec![(row, key, text)])),
                },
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
        for block in &blocks {
            match block {
                Block::Wide(text, part, row) => wide(&shape, text, *part, *row, query, &mut out),
                Block::Cells(run) => cells(&shape, run, query, &mut out),
            }
            above = matches!(block, Block::Cells(_));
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
            key: key.into(),
            text: text.into(),
        }
    }

    fn section(title: &str, rows: Vec<Row>) -> Section {
        Section {
            title: title.into(),
            rows,
        }
    }

    /// The whole page of F1, as the app puts it together.
    fn whole_help() -> Vec<Section> {
        let l = Leader::default();
        let mut extra = vec![String::new()];
        extra.extend(crate::leader::help_lines_for(&l, Context::Panel));
        extra.extend(crate::leader::help_other_views(&l));
        let mut s = help_sections(&Keymap::preset("mdir").unwrap());
        s.extend(parse(&extra));
        s
    }

    fn inner_width(w: u16, h: u16) -> usize {
        usize::from(help_rect(Rect::new(0, 0, w, h)).width - 2)
    }

    fn texts(d: &[Drawn]) -> Vec<String> {
        d.iter().map(Drawn::plain).collect()
    }

    fn squeeze(s: &str) -> String {
        s.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// What stands in each column of the page, top to bottom, without blanks:
    /// a wrapped cell reads as one again. Lines with no inner border (notes,
    /// long titles) read together as one more "column".
    fn columns(lines: &[String]) -> Vec<String> {
        let mut cols: Vec<String> = Vec::new();
        let mut wide = String::new();
        for l in lines {
            if !l.starts_with('│') {
                continue;
            }
            let cells: Vec<&str> = l.trim_matches('│').split('│').collect();
            if cells.len() == 1 {
                wide.push_str(&squeeze(cells[0]));
                continue;
            }
            if cols.len() < cells.len() {
                cols.resize(cells.len(), String::new());
            }
            for (i, c) in cells.iter().enumerate() {
                cols[i].push_str(&squeeze(c));
            }
        }
        cols.push(wide);
        cols
    }

    #[test]
    fn everything_of_the_whole_help_is_on_the_page_at_every_size() {
        for lang in LANGS {
            with_lang(lang, || {
                let src = whole_help();
                assert!(src.len() > 20 && src.iter().map(|s| s.rows.len()).sum::<usize>() > 200);
                for (w, h) in SIZES {
                    let lines = texts(&layout(&src, inner_width(w, h), ""));
                    let cols = columns(&lines);
                    let all = lines.join("\n");
                    let has = |s: &str| cols.iter().any(|c| c.contains(&squeeze(s)));
                    let at = format!("{lang:?} {w}x{h}");
                    for sec in &src {
                        assert!(
                            all.contains(&format!("─ {} ", sec.title)) || has(&sec.title),
                            "{at} title {}",
                            sec.title
                        );
                        for row in &sec.rows {
                            match row {
                                Row::Pair { key, text } => {
                                    assert!(has(key), "{at} key {key:?}\n{all}");
                                    assert!(has(text), "{at} text {text:?}\n{all}");
                                }
                                Row::Note(n) => assert!(has(n), "{at} note {n:?}\n{all}"),
                            }
                        }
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
        for l in &lines[1..lines.len() - 1] {
            let cell = l.split('│').nth(2).unwrap().trim();
            for word in cell.split_whitespace() {
                assert!(text.split(' ').any(|w| w == word), "cut word {word:?}");
            }
        }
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
        assert_eq!(lines[2].matches('│').count(), 5);
        assert!(lines[3].contains('┴'));
    }

    #[test]
    fn a_title_too_long_for_the_border_is_still_whole() {
        let title = "a very long name of a section that no border holds";
        let src = [section(title, vec![pair("a", "b")])];
        let cols = columns(&texts(&layout(&src, 38, "")));
        assert!(cols.iter().any(|c| c.contains(&squeeze(title))));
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

    /// The leader writes strings: these are read back to the menu's entries.
    #[test]
    fn the_leader_lines_are_read_exactly() {
        for lang in LANGS {
            with_lang(lang, || {
                let l = Leader::default();
                let lead = l.keys[0];
                for ctx in [Context::Panel, Context::Viewer] {
                    let mut want = Vec::new();
                    fn walk(g: &crate::leader::Group, prefix: &str, out: &mut Vec<Row>) {
                        for it in &g.items {
                            let keys = format!("{prefix} {}", it.key);
                            out.push(pair(&keys, &it.text()));
                            if let Node::Group(sub) = &it.node {
                                walk(sub, &keys, out);
                            }
                        }
                    }
                    let menu = l.menu_for(ctx).unwrap();
                    walk(menu, &lead.to_string(), &mut want);
                    let got = parse(&crate::leader::help_lines_for(&l, ctx));
                    assert_eq!(got.len(), 1);
                    let (notes, pairs): (Vec<_>, Vec<_>) = got[0]
                        .rows
                        .iter()
                        .cloned()
                        .partition(|r| matches!(r, Row::Note(_)));
                    assert_eq!(pairs, want, "{lang:?} {ctx:?}");
                    let fkeys = menu.items.iter().any(|i| i.fkey);
                    assert_eq!(notes.len(), 1 + usize::from(fkeys), "{notes:?}");
                }
                let others = parse(&crate::leader::help_other_views(&l));
                let views = [
                    Context::Search,
                    Context::Cleanup,
                    Context::Docker,
                    Context::Services,
                    Context::Cron,
                    Context::Git,
                    Context::Favorites,
                    Context::Aliases,
                    Context::Locations,
                ];
                let want: Vec<Vec<Row>> = views
                    .iter()
                    .filter_map(|&c| l.menu_for(c).filter(|m| !m.items.is_empty()))
                    .map(|m| {
                        m.items
                            .iter()
                            .map(|it| pair(&it.key.to_string(), &it.text()))
                            .collect()
                    })
                    .collect();
                let got: Vec<Vec<Row>> = others.into_iter().map(|s| s.rows).collect();
                assert_eq!(got, want, "{lang:?}");
            });
        }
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
        TextScreen::table("Help", whole_help(), String::new(), true)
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
}
