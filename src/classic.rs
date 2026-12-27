//! Mdir-style list rows for the Classic screen: fixed-width name,
//! extension, size (or `[ SubDir ]`), date and time columns.

use std::borrow::Cow;
use std::time::SystemTime;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::clock::LocalTime;
use crate::panel::{Entry, EntryKind};

/// Width of the size column: fits `[ SubDir ]` and `1023.9K`.
pub const SIZE_W: usize = 10;
pub const DATE_W: usize = 8;
pub const TIME_W: usize = 6;
const PERM_W: usize = 9;
const OWNER_W: usize = 8;
const LINK_W: usize = 16;

/// Column widths for a list `width` cells wide; a missing column is `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cols {
    pub name: usize,
    pub ext: Option<usize>,
    pub size: bool,
    pub date: bool,
    pub time: bool,
}

/// The widest layout that still leaves the name 8 cells (Mdir's 8.3): time,
/// then date, then the extension column go first as the list narrows.
pub fn cols(width: usize) -> Cols {
    let ext = if width >= 48 { 4 } else { 3 };
    let full = ext + SIZE_W + DATE_W + TIME_W + 4;
    let no_time = ext + SIZE_W + DATE_W + 3;
    let no_date = ext + SIZE_W + 2;
    let pick = |fixed: usize, date: bool, time: bool| Cols {
        name: width - fixed,
        ext: Some(ext),
        size: true,
        date,
        time,
    };
    if width >= full + 8 {
        pick(full, true, true)
    } else if width >= no_time + 8 {
        pick(no_time, true, false)
    } else if width >= no_date + 6 {
        pick(no_date, false, false)
    } else if width > SIZE_W + 4 {
        Cols {
            name: width - SIZE_W - 1,
            ext: None,
            size: true,
            date: false,
            time: false,
        }
    } else {
        Cols {
            name: width,
            ext: None,
            size: false,
            date: false,
            time: false,
        }
    }
}

/// `s` cut to `width` cells, ending in `~` when cut, padded with spaces to
/// exactly `width`.
pub fn fit_tilde(s: &str, width: usize) -> String {
    let clean;
    let s = if s.chars().any(cell_unsafe) {
        clean = clean_cell(s);
        &clean
    } else {
        s
    };
    if s.width() <= width {
        return format!("{s}{}", " ".repeat(width - s.width()));
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in s.graphemes(true) {
        let w = g.width();
        if used + w > width - 1 {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push('~');
    let pad = width.saturating_sub(out.width());
    out.push_str(&" ".repeat(pad));
    out
}

/// Characters a list cell must not carry: terminals and ratatui handle
/// controls and bidi overrides / isolates in ways the width count misses.
/// Joiners (ZWJ, ZWNJ, ZWSP) are part of real names and stay.
fn cell_unsafe(c: char) -> bool {
    c.is_control()
        || c == crate::ui::CARET
        || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `s` with [`cell_unsafe`] characters turned into `?`.
fn clean_cell(s: &str) -> String {
    s.chars()
        .map(|c| if cell_unsafe(c) { '?' } else { c })
        .collect()
}

/// `s` cut from the left (`…` first) to `width` cells, padded to `width`:
/// the end of a path stays visible. Unsafe characters become `?`.
fn fit_tail(s: &str, width: usize) -> String {
    let t = crate::ui::tail_width(&clean_cell(s), width);
    format!("{t}{}", " ".repeat(width.saturating_sub(t.width())))
}

/// Optional `*` + `lead` + `s`; no copy when there is neither.
fn marked_lead<'a>(selected: bool, lead: &str, s: &'a str) -> Cow<'a, str> {
    match (selected, lead.is_empty()) {
        (false, true) => Cow::Borrowed(s),
        (false, false) => Cow::Owned(format!("{lead}{s}")),
        (true, true) => Cow::Owned(format!("*{s}")),
        (true, false) => Cow::Owned(format!("*{lead}{s}")),
    }
}

/// [`fit_tilde`] of [`marked_lead`].
fn fit_marked_lead(selected: bool, lead: &str, s: &str, width: usize) -> String {
    fit_tilde(&marked_lead(selected, lead, s), width)
}

/// The name and extension cells, `name_w + 1 + ext_w` wide together. An
/// extension longer than `ext_w` borrows the cells the name leaves free,
/// still ending where its column does and two cells or more from the stem; a
/// stem cut by its column lends none.
/// A name without an extension takes both cells.
fn fit_name_ext(
    selected: bool,
    lead: &str,
    stem: &str,
    ext: &str,
    name_w: usize,
    ext_w: usize,
) -> String {
    let room = name_w + 1 + ext_w;
    if ext.is_empty() {
        return fit_marked_lead(selected, lead, stem, room);
    }
    // measured as `fit_tilde` draws them; widths do not add up across a join
    // (`*` + U+FE0F), so the marked text is measured whole
    let stem_w = clean_cell(&marked_lead(selected, lead, stem)).width();
    let ext_w = if stem_w > name_w {
        ext_w
    } else {
        let free = room.saturating_sub(2 + stem_w).max(ext_w);
        clean_cell(ext).width().clamp(ext_w, free)
    };
    let mut out = fit_marked_lead(selected, lead, stem, room - 1 - ext_w);
    out.push(' ');
    out.push_str(&fit_tilde(ext, ext_w));
    out
}

pub fn is_dirlike(e: &Entry) -> bool {
    matches!(
        e.kind,
        EntryKind::Dir
            | EntryKind::Symlink {
                target_is_dir: true
            }
    )
}

/// `(stem, extension)` of a file name: `a.tar.gz` -> (`a.tar`, `gz`).
/// Folders, `..`, dotfiles like `.bashrc` and names ending in `.` keep the
/// whole name.
pub fn split_name(e: &Entry) -> (&str, &str) {
    if is_dirlike(e) || e.kind == EntryKind::Parent {
        return (&e.name, "");
    }
    match e.name.rfind('.') {
        Some(i) if i > 0 && i + 1 < e.name.len() => (&e.name[..i], &e.name[i + 1..]),
        _ => (&e.name, ""),
    }
}

/// `[ UpDir ]`, `[ SubDir ]`, or the size with a unit (`1.5K`, `95.4M`).
pub fn size_text(e: &Entry) -> String {
    if e.kind == EntryKind::Parent {
        return "[ UpDir ]".to_string();
    }
    size_label(is_dirlike(e), e.size)
}

/// The size cell of a folder (`[ SubDir ]`) or a file (`1.5K`).
pub fn size_label(dir: bool, size: u64) -> String {
    if dir {
        "[ SubDir ]".to_string()
    } else {
        crate::ui::human_size(size)
    }
}

/// One list row, exactly `width` cells. `local` turns the modification time
/// into local time (injected so tests do not depend on the time zone).
pub fn row(e: &Entry, width: usize, local: impl Fn(SystemTime) -> Option<LocalTime>) -> String {
    row_icons(e, width, false, local)
}

/// [`row`] with an optional icon (plus a space) at the start of the name
/// column; it takes 2 of the name cells, so every other column stays put.
pub fn row_icons(
    e: &Entry,
    width: usize,
    icons: bool,
    local: impl Fn(SystemTime) -> Option<LocalTime>,
) -> String {
    row_icons_marked(e, false, false, width, icons, local).0
}

/// What goes before a name: the favorite mark, then the icon.
fn lead_text(e: &Entry, favorite: bool, icons: bool) -> String {
    let mark = if favorite { crate::favmark::MARK } else { "" };
    let icon = if icons {
        crate::icons::icon_for(&e.kind, &e.name, e.mode)
    } else {
        ""
    };
    format!("{mark}{icon}")
}

fn row_icons_marked(
    e: &Entry,
    selected: bool,
    favorite: bool,
    width: usize,
    icons: bool,
    local: impl Fn(SystemTime) -> Option<LocalTime>,
) -> (String, Option<usize>) {
    let c = cols(width);
    let lead = &lead_text(e, favorite, icons);
    let mut out = String::new();
    match c.ext {
        Some(ext_w) => {
            let (stem, ext) = split_name(e);
            out.push_str(&fit_name_ext(selected, lead, stem, ext, c.name, ext_w));
        }
        None => out.push_str(&fit_marked_lead(selected, lead, &e.name, c.name)),
    }
    let mark = (selected && out.starts_with('*')).then_some(0);
    if c.size {
        out.push_str(&format!(" {:>SIZE_W$}", size_text(e)));
    }
    let when = (e.kind != EntryKind::Parent)
        .then_some(e.modified)
        .flatten()
        .and_then(&local);
    if c.date {
        let d = when.map(|l| l.short_date()).unwrap_or_default();
        out.push_str(&format!(" {d:>DATE_W$}"));
    }
    if c.time {
        let t = when.map(|l| l.short_time()).unwrap_or_default();
        out.push_str(&format!(" {t:>TIME_W$}"));
    }
    (out, mark)
}

/// A column of the Classic list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    Ext,
    Size,
    Date,
    Time,
    Mtime,
    Perm,
    Owner,
    Link,
}

impl Column {
    pub const ALL: [Column; 9] = [
        Column::Name,
        Column::Ext,
        Column::Size,
        Column::Date,
        Column::Time,
        Column::Mtime,
        Column::Perm,
        Column::Owner,
        Column::Link,
    ];

    /// The name used in `config.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Column::Name => "name",
            Column::Ext => "ext",
            Column::Size => "size",
            Column::Date => "date",
            Column::Time => "time",
            Column::Mtime => "mtime",
            Column::Perm => "perm",
            Column::Owner => "owner",
            Column::Link => "link",
        }
    }

    /// Case-insensitive; `None` for an unknown name.
    pub fn parse(s: &str) -> Option<Column> {
        let s = s.trim().to_ascii_lowercase();
        Column::ALL.into_iter().find(|c| c.key() == s)
    }

    /// Natural width; `name` has none (it takes the rest). `ext_w` is the
    /// extension width of this list.
    fn width(self, ext_w: usize) -> usize {
        match self {
            Column::Name => 0,
            Column::Ext => ext_w,
            Column::Size => SIZE_W,
            Column::Date => DATE_W,
            Column::Time => TIME_W,
            Column::Mtime => DATE_W + 1 + TIME_W,
            Column::Perm => PERM_W,
            Column::Owner => OWNER_W,
            Column::Link => LINK_W,
        }
    }
}

/// The columns of one Classic layout, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Columns(Vec<Column>);

impl Columns {
    /// Today's layout: name, extension, size, date, time.
    pub fn default_set() -> Columns {
        Columns(vec![
            Column::Name,
            Column::Ext,
            Column::Size,
            Column::Date,
            Column::Time,
        ])
    }

    pub fn new(list: Vec<Column>) -> Columns {
        Columns(list)
    }

    pub fn list(&self) -> &[Column] {
        &self.0
    }

    /// The legacy layout, which has its own narrowing rules.
    pub fn is_default(&self) -> bool {
        self.0 == Columns::default_set().0
    }
}

impl Default for Columns {
    fn default() -> Self {
        Columns::default_set()
    }
}

/// The name column keeps at least this many cells (Mdir's 8.3).
const MIN_NAME: usize = 8;

/// `(column, width)` of a list `width` cells wide: the columns that fit, in
/// order. `name` takes what the others leave; columns go from the right
/// (never `name`) until it has [`MIN_NAME`] cells.
pub fn layout(cols: &Columns, width: usize) -> Vec<(Column, usize)> {
    let ext_w = if width >= 48 { 4 } else { 3 };
    let mut list: Vec<Column> = cols.0.clone();
    if !list.contains(&Column::Name) {
        list.insert(0, Column::Name);
    }
    let name_room = |list: &[Column]| {
        let fixed: usize = list.iter().map(|c| c.width(ext_w)).sum();
        (width as isize) - (fixed + list.len() - 1) as isize
    };
    while name_room(&list) < MIN_NAME as isize {
        match list.iter().rposition(|c| *c != Column::Name) {
            Some(i) => {
                list.remove(i);
            }
            None => break,
        }
    }
    let name_w = if list.len() == 1 {
        width
    } else {
        name_room(&list).max(0) as usize
    };
    list.into_iter()
        .map(|c| {
            let w = if c == Column::Name {
                name_w
            } else {
                c.width(ext_w)
            };
            (c, w)
        })
        .collect()
}

/// `rwxr-xr-x` of unix permission bits (setuid/setgid/sticky as `s`/`t`).
pub fn unix_perm(mode: u32) -> String {
    let bit = |m: u32, c: char| if mode & m != 0 { c } else { '-' };
    // the execute slot: x, or s/t (S/T when the execute bit is off)
    let x = |m: u32, special: u32, on: char| match (mode & m != 0, mode & special != 0) {
        (true, true) => on,
        (false, true) => on.to_ascii_uppercase(),
        (true, false) => 'x',
        (false, false) => '-',
    };
    [
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        x(0o100, 0o4000, 's'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        x(0o010, 0o2000, 's'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        x(0o001, 0o1000, 't'),
    ]
    .iter()
    .collect()
}

/// Windows attribute bits as `RHSA` (`-` for each one that is off).
pub fn win_attrs(attrs: u32) -> String {
    [
        (0x1, 'R'),  // read-only
        (0x2, 'H'),  // hidden
        (0x4, 'S'),  // system
        (0x20, 'A'), // archive
    ]
    .iter()
    .map(|&(m, c)| if attrs & m != 0 { c } else { '-' })
    .collect()
}

/// The `perm` cell text of an entry: Windows attributes when the listing
/// has them, else the unix mode; blank for `..`.
pub fn perm_text(e: &Entry) -> String {
    if e.kind == EntryKind::Parent {
        String::new()
    } else if e.extra.attrs != 0 {
        win_attrs(e.extra.attrs)
    } else if e.extra.no_mode {
        // no mode known (an archive entry without one)
        String::new()
    } else {
        unix_perm(e.mode)
    }
}

/// [`row_icons`] for any column set, plus an optional `*` mark at the start of
/// the name column when `selected` is true. Returns the formatted row and the
/// byte offset of the `*` mark if it fit in the name column.
pub fn row_cols_marked(
    e: &Entry,
    selected: bool,
    width: usize,
    icons: bool,
    cols: &Columns,
    local: impl Fn(SystemTime) -> Option<LocalTime>,
) -> (String, Option<usize>) {
    row_cols_starred(e, selected, false, width, icons, cols, local)
}

/// [`row_cols_marked`] with the favorite mark before the name; the name
/// column gives it its cells.
pub fn row_cols_starred(
    e: &Entry,
    selected: bool,
    favorite: bool,
    width: usize,
    icons: bool,
    cols: &Columns,
    local: impl Fn(SystemTime) -> Option<LocalTime>,
) -> (String, Option<usize>) {
    if cols.is_default() {
        return row_icons_marked(e, selected, favorite, width, icons, local);
    }
    let lay = layout(cols, width);
    let lead = &lead_text(e, favorite, icons);
    let has_ext = lay.iter().any(|c| c.0 == Column::Ext);
    let when = (e.kind != EntryKind::Parent)
        .then_some(e.modified)
        .flatten()
        .and_then(&local);
    let date = || when.map(|l| l.short_date()).unwrap_or_default();
    let time = || when.map(|l| l.short_time()).unwrap_or_default();
    let (stem, ext) = split_name(e);
    let mut out = String::new();
    let mut mark = None;
    let mut i = 0;
    while i < lay.len() {
        let (col, w) = lay[i];
        if i > 0 {
            out.push(' ');
        }
        i += 1;
        match col {
            Column::Name if !has_ext => {
                let start = out.len();
                out.push_str(&fit_marked_lead(selected, lead, &e.name, w));
                if selected && out.as_bytes().get(start) == Some(&b'*') {
                    mark = Some(start);
                }
            }
            Column::Name => {
                let start = out.len();
                match lay.get(i) {
                    // the two columns share their cells
                    Some(&(Column::Ext, ew)) => {
                        out.push_str(&fit_name_ext(selected, lead, stem, ext, w, ew));
                        i += 1;
                    }
                    _ => out.push_str(&fit_marked_lead(selected, lead, stem, w)),
                }
                if selected && out.as_bytes().get(start) == Some(&b'*') {
                    mark = Some(start);
                }
            }
            Column::Ext => out.push_str(&fit_tilde(ext, w)),
            Column::Size => out.push_str(&format!("{:>w$}", size_text(e))),
            Column::Date => out.push_str(&format!("{:>w$}", date())),
            Column::Time => out.push_str(&format!("{:>w$}", time())),
            Column::Mtime => {
                let t = if when.is_some() {
                    format!("{:>DATE_W$} {:>TIME_W$}", date(), time())
                } else {
                    String::new()
                };
                out.push_str(&format!("{t:>w$}"));
            }
            Column::Perm => out.push_str(&fit_tilde(&perm_text(e), w)),
            Column::Owner => {
                out.push_str(&fit_tilde(e.extra.owner_name().as_deref().unwrap_or(""), w))
            }
            Column::Link => out.push_str(&fit_tail(e.extra.link.as_deref().unwrap_or(""), w)),
        }
    }
    (out, mark)
}

/// [`row_icons`] for any column set.
pub fn row_cols(
    e: &Entry,
    width: usize,
    icons: bool,
    cols: &Columns,
    local: impl Fn(SystemTime) -> Option<LocalTime>,
) -> String {
    row_cols_marked(e, false, width, icons, cols, local).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn entry(name: &str, kind: EntryKind, size: u64) -> Entry {
        Entry {
            name: name.to_string(),
            os_name: OsString::from(name),
            kind,
            size,
            modified: Some(SystemTime::UNIX_EPOCH),
            mode: 0o644,
            hidden: false,
            extra: Default::default(),
        }
    }

    fn fixed(_: SystemTime) -> Option<LocalTime> {
        Some(LocalTime {
            year: 2025,
            month: 11,
            day: 17,
            hour: 22,
            minute: 20,
            weekday: 1,
        })
    }

    #[test]
    fn rows_line_up_like_mdir_at_its_usual_width() {
        let w = 39;
        assert_eq!(
            row(&entry("GAMES", EntryKind::Dir, 0), w, fixed),
            "GAMES        [ SubDir ] 25-11-17 10:20p"
        );
        assert_eq!(
            row(&entry("ARJ.ZIP", EntryKind::File, 1_238_417), w, fixed),
            "ARJ      ZIP       1.2M 25-11-17 10:20p"
        );
        assert_eq!(
            row(&entry("..", EntryKind::Parent, 0), w, fixed),
            "..            [ UpDir ]                "
        );
        assert_eq!(
            row(&entry("README", EntryKind::File, 83), w, fixed),
            "README              83B 25-11-17 10:20p"
        );
        for r in [
            row(&entry("GAMES", EntryKind::Dir, 0), w, fixed),
            row(&entry("..", EntryKind::Parent, 0), w, fixed),
        ] {
            assert_eq!(r.width(), w, "{r:?}");
        }
    }

    #[test]
    fn long_and_korean_names_are_cut_with_a_tilde() {
        let w = 39;
        let r = row(
            &entry("2026 여행 계획.docx", EntryKind::File, 28_734),
            w,
            fixed,
        );
        assert_eq!(r, "2026 여~ do~      28.1K 25-11-17 10:20p");
        assert_eq!(r.width(), w);
        // a wide character never straddles the cut
        assert_eq!(fit_tilde("가나다라", 6), "가나~ ");
        assert_eq!(fit_tilde("ab", 4), "ab  ");
    }

    #[test]
    fn names_split_at_the_last_dot_except_folders_and_dotfiles() {
        let f = |n: &str| entry(n, EntryKind::File, 0);
        assert_eq!(split_name(&f("a.tar.gz")), ("a.tar", "gz"));
        assert_eq!(split_name(&f(".bashrc")), (".bashrc", ""));
        assert_eq!(split_name(&f("trail.")), ("trail.", ""));
        assert_eq!(split_name(&entry("v1.2", EntryKind::Dir, 0)), ("v1.2", ""));
    }

    #[test]
    fn sizes_are_shown_with_units() {
        let size = |n| size_text(&entry("a", EntryKind::File, n));
        assert_eq!(size(9_999_999_999), "9.3G");
        assert_eq!(size(99_999_999), "95.4M");
        assert_eq!(size(1536), "1.5K");
        assert_eq!(size(10), "10B");
    }

    #[test]
    fn narrow_lists_drop_time_then_date_then_the_extension() {
        assert!(cols(39).time && cols(39).date);
        let c = cols(33);
        assert!(!c.time && c.date, "{c:?}");
        let c = cols(22);
        assert!(!c.date && c.ext.is_some(), "{c:?}");
        let c = cols(16);
        assert!(c.ext.is_none() && c.size, "{c:?}");
        let c = cols(8);
        assert!(!c.size && c.name == 8, "{c:?}");
        for w in 1..120 {
            for e in [
                entry("한글 이름이 아주 긴 파일.txt", EntryKind::File, 5),
                entry("dir", EntryKind::Dir, 0),
            ] {
                assert_eq!(row(&e, w, fixed).width(), w, "width {w}");
            }
        }
    }

    // ---- HDIR-154: custom columns ----

    fn set(names: &[&str]) -> Columns {
        Columns::new(names.iter().map(|n| Column::parse(n).unwrap()).collect())
    }

    #[test]
    fn column_names_parse_and_round_trip() {
        for c in Column::ALL {
            assert_eq!(Column::parse(c.key()), Some(c));
        }
        assert_eq!(Column::parse("Size"), Some(Column::Size));
        assert_eq!(Column::parse("bogus"), None);
        assert!(Columns::default_set().is_default());
        assert_eq!(
            Columns::default_set().list(),
            [
                Column::Name,
                Column::Ext,
                Column::Size,
                Column::Date,
                Column::Time
            ]
        );
        assert!(!set(&["name", "size"]).is_default());
    }

    #[test]
    fn the_default_set_is_byte_for_byte_the_legacy_row() {
        let d = Columns::default_set();
        for w in 1..120 {
            for icons in [false, true] {
                for e in [
                    entry("한글 이름이 아주 긴 파일.txt", EntryKind::File, 5),
                    entry("dir", EntryKind::Dir, 0),
                    entry("..", EntryKind::Parent, 0),
                    entry("README", EntryKind::File, 83),
                ] {
                    assert_eq!(
                        row_cols(&e, w, icons, &d, fixed),
                        row_icons(&e, w, icons, fixed),
                        "width {w}"
                    );
                }
            }
        }
    }

    #[test]
    fn layout_gives_name_the_rest_and_fixed_columns_their_natural_width() {
        let l = layout(&set(&["name", "size", "mtime", "perm"]), 60);
        // 10 + 15 + 9 and three separators
        assert_eq!(
            l,
            [
                (Column::Name, 60 - 34 - 3),
                (Column::Size, 10),
                (Column::Mtime, 15),
                (Column::Perm, 9)
            ]
        );
        // a column may come before the name
        let l = layout(&set(&["size", "name"]), 30);
        assert_eq!(l, [(Column::Size, 10), (Column::Name, 19)]);
    }

    #[test]
    fn narrow_lists_drop_columns_from_the_right_never_the_name() {
        let s = set(&["name", "size", "mtime", "perm"]);
        let cols_at = |w| layout(&s, w).iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(cols_at(60).len(), 4);
        assert_eq!(cols_at(40), [Column::Name, Column::Size, Column::Mtime]);
        assert_eq!(cols_at(20), [Column::Name, Column::Size]);
        assert_eq!(cols_at(10), [Column::Name]);
        assert_eq!(layout(&s, 5), [(Column::Name, 5)]);
        for w in 1..120 {
            for names in [
                &["name", "size", "mtime", "perm", "owner", "link"][..],
                &["perm", "name", "ext", "time"][..],
                &["link", "name"][..],
            ] {
                let l = layout(&set(names), w);
                assert!(l.iter().any(|c| c.0 == Column::Name), "{w} {names:?}");
                let total: usize = l.iter().map(|c| c.1).sum::<usize>() + l.len() - 1;
                assert!(total == w || (l.len() == 1 && l[0].1 == w), "{w} {l:?}");
            }
        }
    }

    #[test]
    fn custom_rows_are_exactly_as_wide_as_the_list_with_wide_chars_and_icons() {
        let mut e = entry("한글 이름이 아주 긴 파일.txt", EntryKind::File, 5);
        e.mode = 0o755;
        e.extra.link = Some("대상/경로/파일".into());
        e.extra.owner = Some("최".into());
        for names in [
            &["name", "size", "mtime", "perm", "owner", "link"][..],
            &["perm", "name", "ext", "time"][..],
            &["link", "name"][..],
        ] {
            let s = set(names);
            for w in 1..120 {
                for icons in [false, true] {
                    for e in [
                        &e,
                        &entry("..", EntryKind::Parent, 0),
                        &entry("d", EntryKind::Dir, 0),
                    ] {
                        let r = row_cols(e, w, icons, &s, fixed);
                        assert_eq!(r.width(), w, "{names:?} width {w}: {r:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_custom_row_shows_each_cell() {
        let mut e = entry("a.txt", EntryKind::File, 1536);
        e.mode = 0o644;
        let s = set(&["name", "size", "mtime", "perm"]);
        assert_eq!(
            row_cols(&e, 60, false, &s, fixed),
            format!("{:<23} {:>10} 25-11-17 10:20p rw-r--r--", "a.txt", "1.5K")
        );
        // size before the name, ext cell merged for a name without extension
        let s = set(&["size", "name", "ext"]);
        assert_eq!(
            row_cols(&e, 30, false, &s, fixed),
            format!("{:>10} {:<15} txt", "1.5K", "a")
        );
        let none = entry("README", EntryKind::File, 83);
        assert_eq!(
            row_cols(&none, 30, false, &s, fixed),
            format!("{:>10} {:<19}", "83B", "README")
        );
        // `..` has no perm or link
        let up = entry("..", EntryKind::Parent, 0);
        let s = set(&["name", "perm", "link"]);
        assert_eq!(row_cols(&up, 40, false, &s, fixed), format!("{:<40}", ".."));
    }

    #[test]
    fn missing_owner_and_link_are_blank_and_a_link_shows_its_target() {
        let s = set(&["name", "owner", "link"]);
        let f = entry("f", EntryKind::File, 1);
        let r = row_cols(&f, 60, false, &s, fixed);
        assert_eq!(r.trim_end(), "f", "{r:?}");
        let mut l = entry(
            "l",
            EntryKind::Symlink {
                target_is_dir: false,
            },
            1,
        );
        l.extra.link = Some("../real/한글.txt".into());
        l.extra.owner = Some("root".into());
        let r = row_cols(&l, 60, false, &s, fixed);
        assert!(
            r.contains("root") && r.contains("../real/한글.txt"),
            "{r:?}"
        );
        let mut long = l.clone();
        long.extra.link = Some("a/very/long/target/path/that/does/not/fit.txt".into());
        let r = row_cols(&long, 60, false, &s, fixed);
        assert!(r.contains('…') && r.width() == 60, "{r:?}");
    }

    #[test]
    fn unix_perm_text_covers_bits_and_special_flags() {
        assert_eq!(unix_perm(0o755), "rwxr-xr-x");
        assert_eq!(unix_perm(0o640), "rw-r-----");
        assert_eq!(unix_perm(0), "---------");
        assert_eq!(unix_perm(0o4755), "rwsr-xr-x");
        assert_eq!(unix_perm(0o4644), "rwSr--r--");
        assert_eq!(unix_perm(0o2755), "rwxr-sr-x");
        assert_eq!(unix_perm(0o1777), "rwxrwxrwt");
        assert_eq!(unix_perm(0o1776), "rwxrwxrwT");
    }

    #[test]
    fn windows_attributes_show_as_rhsa() {
        assert_eq!(win_attrs(0x1), "R---");
        assert_eq!(win_attrs(0x2), "-H--");
        assert_eq!(win_attrs(0x4), "--S-");
        assert_eq!(win_attrs(0x20), "---A");
        assert_eq!(win_attrs(0x1 | 0x2 | 0x4 | 0x20 | 0x80), "RHSA");
        assert_eq!(win_attrs(0x80), "----");
        let mut e = entry("a", EntryKind::File, 1);
        e.mode = 0o444;
        assert_eq!(perm_text(&e), "r--r--r--");
        e.extra.attrs = 0x21;
        assert_eq!(perm_text(&e), "R--A");
        assert_eq!(perm_text(&entry("..", EntryKind::Parent, 0)), "");
    }

    #[test]
    fn the_default_set_matches_hard_coded_legacy_rows() {
        let d = Columns::default_set();
        let f = |n: &str, k: EntryKind, s: u64, w: usize| {
            let mut e = entry(n, k, s);
            e.mode = 0o644;
            row_cols(&e, w, false, &d, fixed)
        };
        let doc = "2026 여행 계획.docx";
        let g = EntryKind::Dir;
        let (fl, up) = (EntryKind::File, EntryKind::Parent);
        assert_eq!(f("GAMES", g.clone(), 0, 16), "GAMES [ SubDir ]");
        assert_eq!(f(doc, fl.clone(), 28_734, 16), "2026~      28.1K");
        assert_eq!(f("..", up.clone(), 0, 16), "..     [ UpDir ]");
        assert_eq!(f("GAMES", g.clone(), 0, 22), "GAMES       [ SubDir ]");
        assert_eq!(f(doc, fl.clone(), 28_734, 22), "2026 ~  do~      28.1K");
        assert_eq!(
            f("GAMES", g.clone(), 0, 33),
            "GAMES         [ SubDir ] 25-11-17"
        );
        assert_eq!(
            f(doc, fl.clone(), 28_734, 33),
            "2026 여~  do~      28.1K 25-11-17"
        );
        assert_eq!(
            f(doc, fl.clone(), 28_734, 60),
            "2026 여행 계획               docx      28.1K 25-11-17 10:20p"
        );
        assert_eq!(
            f("..", up, 0, 60),
            "..                                 [ UpDir ]                "
        );
        assert_eq!(
            f("GAMES", g, 0, 100),
            format!("GAMES{:>79} 25-11-17 10:20p", "[ SubDir ]")
        );
    }

    #[test]
    fn control_characters_in_cells_become_question_marks_and_keep_the_width() {
        let mut e = entry("a\nb\u{1b}[31m.txt", EntryKind::File, 5);
        e.extra.link = Some("a\nb\u{1b}c\td\u{202e}e".into());
        e.extra.owner = Some("ow\nner".into());
        for names in [&["name", "owner", "link"][..], &["link", "name", "ext"][..]] {
            let s = set(names);
            for w in 1..100 {
                let r = row_cols(&e, w, false, &s, fixed);
                assert_eq!(r.width(), w, "{names:?} {w}");
                assert!(!r.chars().any(|c| c.is_control()), "{r:?}");
            }
        }
        let s = set(&["name", "link"]);
        let r = row_cols(&e, 60, false, &s, fixed);
        assert!(r.contains("a?b?c?d?e"), "{r:?}");
        assert!(r.starts_with("a?b?[31m"), "{r:?}");
        // the default layout too
        let r = row_icons(&e, 40, false, fixed);
        assert!(
            !r.chars().any(|c| c.is_control()) && r.width() == 40,
            "{r:?}"
        );
    }

    #[test]
    fn a_long_link_target_keeps_its_end_visible() {
        let mut l = entry(
            "l",
            EntryKind::Symlink {
                target_is_dir: false,
            },
            1,
        );
        l.extra.link = Some("/very/long/directory/chain/to/real-file.txt".into());
        let s = set(&["name", "link"]);
        let r = row_cols(&l, 40, false, &s, fixed);
        assert!(r.trim_end().ends_with("real-file.txt"), "{r:?}");
        assert!(r.contains('…') && r.width() == 40, "{r:?}");
    }

    #[test]
    fn an_unknown_mode_shows_a_blank_perm() {
        let mut e = entry("a.zip", EntryKind::File, 1);
        e.mode = 0;
        e.extra.no_mode = true;
        assert_eq!(perm_text(&e), "");
        let s = set(&["name", "perm"]);
        assert_eq!(
            row_cols(&e, 30, false, &s, fixed),
            format!("{:<30}", "a.zip")
        );
        e.mode = 0o600;
        e.extra.no_mode = false;
        assert_eq!(perm_text(&e), "rw-------");
        e.mode = 0;
        e.extra.attrs = 0x1;
        assert_eq!(perm_text(&e), "R---");
    }

    #[test]
    fn the_default_set_matches_hard_coded_legacy_rows_with_icons() {
        let d = Columns::default_set();
        let f =
            |n: &str, k: EntryKind, s: u64, w: usize| row_cols(&entry(n, k, s), w, true, &d, fixed);
        let doc = "2026 여행 계획.docx";
        let (g, fl, up) = (EntryKind::Dir, EntryKind::File, EntryKind::Parent);
        assert_eq!(f("GAMES", g.clone(), 0, 16), "\u{f07b} GA~ [ SubDir ]");
        assert_eq!(f(doc, fl.clone(), 28_734, 16), "\u{f1c2} 20~      28.1K");
        assert_eq!(f("..", up.clone(), 0, 16), "\u{e5fe} ..   [ UpDir ]");
        assert_eq!(
            f("GAMES", g.clone(), 0, 33),
            "\u{f07b} GAMES       [ SubDir ] 25-11-17"
        );
        assert_eq!(
            f(doc, fl.clone(), 28_734, 33),
            "\u{f1c2} 2026 ~  do~      28.1K 25-11-17"
        );
        assert_eq!(
            f("..", up.clone(), 0, 33),
            "\u{e5fe} ..           [ UpDir ]         "
        );
        assert_eq!(
            f("GAMES", g, 0, 60),
            "\u{f07b} GAMES                           [ SubDir ] 25-11-17 10:20p"
        );
        assert_eq!(
            f(doc, fl, 28_734, 60),
            "\u{f1c2} 2026 여행 계획             docx      28.1K 25-11-17 10:20p"
        );
        assert_eq!(
            f("..", up, 0, 60),
            "\u{e5fe} ..                               [ UpDir ]                "
        );
    }

    #[test]
    fn joiners_stay_and_only_controls_and_bidi_overrides_become_question_marks() {
        let zwj = "👩\u{200d}💻.txt";
        let zwnj = "می\u{200c}خواهم";
        let s = set(&["name", "size"]);
        for name in [zwj, zwnj] {
            let e = entry(name, EntryKind::File, 1);
            let r = row_cols(&e, 60, false, &s, fixed);
            assert!(r.starts_with(name), "{r:?}");
            assert!(!r.contains('?'), "{r:?}");
        }
        assert_eq!(fit_tilde("a\u{200b}b", 5), "a\u{200b}b   ");
        assert_eq!(fit_tilde("a\u{202e}b\u{2066}c\u{7}", 8), "a?b?c?  ");
        let mut e = entry(
            "l",
            EntryKind::Symlink {
                target_is_dir: false,
            },
            1,
        );
        e.extra.link = Some("x\u{200d}y\u{202a}z".into());
        let r = row_cols(&e, 40, false, &set(&["name", "link"]), fixed);
        assert!(r.contains("x\u{200d}y?z"), "{r:?}");
    }

    #[test]
    fn mode_000_is_shown_but_an_absent_mode_is_blank() {
        let mut e = entry("secret", EntryKind::File, 1);
        e.mode = 0;
        assert_eq!(perm_text(&e), "---------");
        e.extra.no_mode = true;
        assert_eq!(perm_text(&e), "");
    }

    #[test]
    fn selected_row_prefixes_asterisk_before_name_and_keeps_columns_aligned() {
        let e = entry("deploy.ps1", EntryKind::File, 42);
        let def = Columns::default_set();
        let (plain, plain_mark) = row_cols_marked(&e, false, 40, false, &def, fixed);
        let (sel, sel_mark) = row_cols_marked(&e, true, 40, false, &def, fixed);
        assert_eq!(plain_mark, None);
        assert_eq!(sel_mark, Some(0));
        assert_eq!(sel.width(), 40);
        assert_eq!(plain.width(), 40);
        assert!(sel.starts_with("*deploy"));
        // ext and size columns remain at the exact same offsets
        assert_eq!(plain.find("ps1"), sel.find("ps1"));
        assert_eq!(plain.find("42B"), sel.find("42B"));

        // With Nerd Font icons, `*` comes before the icon and ext stays at the same display column
        let (sel_ic, sel_ic_mark) = row_cols_marked(&e, true, 40, true, &def, fixed);
        assert_eq!(sel_ic_mark, Some(0));
        assert_eq!(sel_ic.width(), 40);
        assert!(sel_ic.starts_with('*'));
        let col_of = |s: &str, needle: &str| s[..s.find(needle).unwrap()].width();
        assert_eq!(col_of(&plain, "ps1"), col_of(&sel_ic, "ps1"));
        assert_eq!(col_of(&plain, "42B"), col_of(&sel_ic, "42B"));

        // Custom column order where perm precedes name
        let custom = set(&["perm", "name", "size"]);
        let (c_sel, c_mark) = row_cols_marked(&e, true, 40, false, &custom, fixed);
        let pos = c_mark.expect("mark offset in custom layout");
        assert_eq!(&c_sel[pos..pos + 1], "*");
        assert!(c_sel[pos..].starts_with("*deploy.ps1"));
        assert_eq!(c_sel.width(), 40);

        // Width 1 cannot fit `*` + name (becomes `~`), so mark offset is None
        let (tiny, tiny_mark) = row_cols_marked(&e, true, 1, false, &def, fixed);
        assert_eq!(tiny, "~");
        assert_eq!(tiny_mark, None);
    }

    // ---- HDIR-454: a long extension borrows the name column's free cells ----

    fn file_row(name: &str, w: usize) -> String {
        row(&entry(name, EntryKind::File, 83), w, fixed)
    }

    /// Everything after the name and extension cells of [`file_row`] at 60.
    const TAIL_60: &str = "        83B 25-11-17 10:20p";

    #[test]
    fn a_long_extension_shows_whole_and_ends_where_the_ext_column_does() {
        // 28 name cells + space + 4 ext cells = 33
        for (name, ext) in [(".env.example", "example"), (".env.local", "local")] {
            let w = 33 - ext.len();
            assert_eq!(file_row(name, 60), format!("{:<w$}{ext}{TAIL_60}", ".env"));
        }
    }

    #[test]
    fn a_long_extension_takes_only_what_the_stem_leaves() {
        let stem = "a".repeat(25);
        assert_eq!(
            file_row(&format!("{stem}.abcdefghijklmno"), 60),
            format!("{stem}  abcde~{TAIL_60}")
        );
    }

    #[test]
    fn an_extension_within_its_column_is_drawn_as_before() {
        assert_eq!(file_row("a.yaml", 60), format!("{:<28} yaml{TAIL_60}", "a"));
        assert_eq!(file_row("a.md", 60), format!("{:<28} md  {TAIL_60}", "a"));
    }

    #[test]
    fn a_stem_that_fills_the_name_column_keeps_the_short_extension() {
        let full = "a".repeat(28);
        assert_eq!(
            file_row(&format!("{full}.example"), 60),
            format!("{full} exa~{TAIL_60}")
        );
        assert_eq!(
            file_row(&format!("{full}bb.example"), 60),
            format!("{}~ exa~{TAIL_60}", "a".repeat(27))
        );
    }

    #[test]
    fn a_narrow_list_borrows_for_its_extension_too() {
        // width 40: 9 name cells + space + 3 ext cells
        assert!(file_row(".env.example", 40).starts_with(".env  example        83B "));
        assert!(file_row("a.toml", 40).starts_with("a        toml        83B "));
    }

    #[test]
    fn the_selection_mark_and_the_lead_count_as_part_of_the_stem() {
        let d = Columns::default_set();
        let e = entry(".env.example", EntryKind::File, 83);
        let (r, mark) = row_cols_marked(&e, true, 60, false, &d, fixed);
        assert_eq!(mark, Some(0));
        assert_eq!(r, format!("{:<26}example{TAIL_60}", "*.env"));
        // a stem that leaves 6 cells past the gap: `*` takes one of them
        let stem = "a".repeat(25);
        let e = entry(&format!("{stem}.example"), EntryKind::File, 83);
        let (r, _) = row_cols_marked(&e, false, 60, false, &d, fixed);
        assert_eq!(r, format!("{stem}  examp~{TAIL_60}"));
        let (r, _) = row_cols_marked(&e, true, 60, false, &d, fixed);
        assert_eq!(r, format!("*{stem}  exam~{TAIL_60}"));
        // custom columns: the mark sits where the name starts
        let e = entry(".env.example", EntryKind::File, 83);
        let custom = set(&["perm", "name", "ext"]);
        let (r, mark) = row_cols_marked(&e, true, 40, false, &custom, fixed);
        assert_eq!(mark.map(|at| &r[at..at + 5]), Some("*.env"), "{r:?}");
        assert!(r.ends_with(" example"), "{r:?}");
        // the favorite star and the icon
        let e = entry(".env.example", EntryKind::File, 83);
        let (r, _) = row_cols_starred(&e, false, true, 60, true, &d, fixed);
        let at = r.find("example").expect("whole extension");
        assert_eq!(r[..at].width(), 26, "{r:?}");
    }

    #[test]
    fn a_wide_stem_and_extension_borrow_by_display_width() {
        // stem 4 cells, extension 8 cells
        assert_eq!(
            file_row("설정.예시파일", 60),
            format!("설정{}예시파일{TAIL_60}", " ".repeat(33 - 4 - 8))
        );
    }

    #[test]
    fn custom_columns_borrow_only_when_the_extension_follows_the_name() {
        let e = entry(".env.example", EntryKind::File, 83);
        // 15 name cells + space + 3 ext cells
        assert_eq!(
            row_cols(&e, 30, false, &set(&["name", "ext", "size"]), fixed),
            format!(".env{}example {:>10}", " ".repeat(8), "83B")
        );
        assert_eq!(
            row_cols(&e, 30, false, &set(&["name", "size", "ext"]), fixed),
            format!("{:<15} {:>10} ex~", ".env", "83B")
        );
    }

    /// The name cell as it was before an extension could borrow from it.
    fn old_name_cell(
        e: &Entry,
        selected: bool,
        favorite: bool,
        width: usize,
        icons: bool,
        s: &Columns,
    ) -> String {
        let (stem, ext) = split_name(e);
        let both = |name_w: usize, ext_w: usize| {
            if ext.is_empty() {
                name_w + 1 + ext_w
            } else {
                name_w
            }
        };
        let (text, w) = if s.is_default() {
            let c = cols(width);
            match c.ext {
                Some(ext_w) => (stem, both(c.name, ext_w)),
                None => (e.name.as_str(), c.name),
            }
        } else {
            let lay = layout(s, width);
            let at = lay.iter().position(|c| c.0 == Column::Name).unwrap();
            let w = lay[at].1;
            if !lay.iter().any(|c| c.0 == Column::Ext) {
                (e.name.as_str(), w)
            } else {
                match lay.get(at + 1) {
                    Some(&(Column::Ext, ew)) => (stem, both(w, ew)),
                    _ => (stem, w),
                }
            }
        };
        fit_marked_lead(selected, &lead_text(e, favorite, icons), text, w)
    }

    #[test]
    fn long_extensions_never_change_the_row_width() {
        let sets = [
            Columns::default_set(),
            set(&["perm", "name", "ext", "size"]),
            set(&["size", "ext", "name"]),
            set(&["name", "ext"]),
            set(&["ext", "name"]),
            set(&["name", "ext", "ext"]),
            set(&["name", "size"]),
        ];
        let names = [
            ".env.example",
            "설정.아주긴확장자이름입니다",
            "아주 긴 한글 파일 이름.example",
            "a.ex\nam\u{202e}ple-long-extension",
            "a.👩\u{200d}💻👩\u{200d}💻👩\u{200d}💻",
            "README",
            "확장자가 없는 아주 긴 한글 파일 이름 그리고 더 긴 이름",
            ".gitignore",
            ".env.local",
            "it's \"quoted\" name.ex'ample",
            "가나다라마바사아자차카타파하.가나다라마바사아자차카타파하",
            "my file.backup",
            "\u{FE0F}a.xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        ];
        let mut entries: Vec<Entry> = names.iter().map(|n| entry(n, EntryKind::File, 5)).collect();
        entries.push(entry("v1.2.folder", EntryKind::Dir, 0));
        entries.push(entry("..", EntryKind::Parent, 0));
        for s in &sets {
            for e in &entries {
                let name = &e.name;
                for w in 1..=200 {
                    for flags in 0..8 {
                        let (sel, fav, icons) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                        let (r, mark) = row_cols_starred(e, sel, fav, w, icons, s, fixed);
                        assert_eq!(r.width(), w, "{name:?} {w} {flags}: {r:?}");
                        assert!(!r.chars().any(|c| c.is_control()), "{r:?}");
                        assert!(
                            mark.is_none_or(|m| r[m..].starts_with('*')),
                            "{name:?} {w} {flags}: {r:?}"
                        );
                        // the name keeps priority over the extension
                        let old = old_name_cell(e, sel, fav, w, icons, s);
                        let shown = old.trim_end();
                        assert!(r.contains(shown), "{name:?} {w} {flags}: {shown:?} {r:?}");
                        if old.starts_with('*') {
                            assert!(mark.is_some(), "{name:?} {w} {flags}: {r:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_wide_extension_is_never_split_at_the_borrowing_edge() {
        let ext = "가나다라마"; // 10 cells
        // 23 cells of stem and the gap leave 8
        for stem in ["a".repeat(23), format!("{}a", "가".repeat(11))] {
            // three whole characters, `~` and a space
            assert_eq!(
                file_row(&format!("{stem}.{ext}"), 60),
                format!("{stem}  가나다~ {TAIL_60}")
            );
            // 8 cells of extension fit exactly
            assert_eq!(
                file_row(&format!("{stem}.가나다라"), 60),
                format!("{stem}  가나다라{TAIL_60}")
            );
        }
        // 24 cells of stem leave 7, 26 leave 5, 27 leave the column's own 4
        for (stem, cut) in [
            ("가".repeat(12), "가나다~"),
            ("가".repeat(13), "가나~"),
            (format!("{}a", "가".repeat(13)), "가~ "),
        ] {
            assert_eq!(
                file_row(&format!("{stem}.{ext}"), 60),
                format!("{stem}  {cut}{TAIL_60}")
            );
        }
        // 28 fill the name column: nothing to borrow
        let stem = "가".repeat(14);
        assert_eq!(
            file_row(&format!("{stem}.{ext}"), 60),
            format!("{stem} 가~ {TAIL_60}")
        );
    }

    #[test]
    fn a_borrowed_extension_stays_two_cells_from_the_stem() {
        // 9 name cells + space + 3 ext cells; the stem takes 7
        assert!(file_row("my file.backup", 40).starts_with("my file  bac~        83B "));
        assert!(file_row("my file.backup", 41).starts_with("my file  back~        83B "));
        // with room to spare the extension is whole
        assert!(file_row("my file.backup", 43).starts_with("my file   backup        83B "));
    }

    #[test]
    fn the_mark_is_measured_as_it_is_drawn() {
        // `*` + U+FE0F is 2 cells, more than 1 + the width of U+FE0F
        let stem = "\u{FE0F}a";
        let e = entry(&format!("{stem}.{}", "x".repeat(31)), EntryKind::File, 83);
        let d = Columns::default_set();
        let (r, mark) = row_cols_marked(&e, true, 60, false, &d, fixed);
        assert_eq!(mark, Some(0), "{r:?}");
        assert!(r.starts_with(&format!("*{stem}  x")), "{r:?}");
        assert_eq!(r.width(), 60);
    }

    #[test]
    fn names_without_an_extension_and_plain_dotfiles_are_drawn_as_before() {
        for name in ["README", ".gitignore", ".env"] {
            assert_eq!(file_row(name, 60), format!("{name:<33}{TAIL_60}"));
        }
    }

    #[test]
    fn a_one_panel_row_under_80_columns_shows_the_whole_extension() {
        // width 78: 46 name cells + space + 4 ext cells
        assert_eq!(
            file_row(".env.example", 78),
            format!("{:<44}example{TAIL_60}", ".env")
        );
    }
}
