//! Layout rendering (pure: draws a `View` into a ratatui `Frame`, no IO).

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::assoc::AssocTable;
use crate::classic::Columns;
use crate::config::Mode;
use crate::favmark::{FavMarks, MARK};
use crate::gitstat::Badge;
use crate::host_name::{Owners, Top};
use crate::keymap::{Action, Context, Keymap};
use crate::panel::{Entry, EntryKind, Panel};
use crate::panels_layout::{Input, OtherView, PanelsLayout, Place, Rule, compute};
use crate::preview::Preview;
use crate::spots::{self, Spot};
use crate::theme::Theme;
use crate::trash::{TrashEntry, TrashSort, TrashView, format_local};
use crate::vfs::Location;

/// What the Dev-mode preview area shows.
#[derive(Debug, Clone, Copy)]
pub enum PreviewBody<'a> {
    /// Nothing to preview (no entry, `..`, trash view).
    Idle,
    Loading,
    Ready(&'a Preview),
}

#[derive(Debug, Clone)]
pub struct PreviewView<'a> {
    /// Name of the previewed entry.
    pub title: String,
    pub body: PreviewBody<'a>,
    /// The terminal shows 24-bit colour: what a picture is drawn with.
    pub truecolor: bool,
}

pub struct View<'a> {
    pub preview: Option<PreviewView<'a>>,
    /// Classic: Quick View is on and fits the screen, so the preview takes
    /// the inactive panel's half. Decided once, by the app.
    pub quick: bool,
    /// One panel or two ([`compute`] decides from the width).
    pub rule: Rule,
    pub mode: Mode,
    pub panels: [&'a Panel; 2],
    pub active: usize,
    pub status: Option<&'a str>,
    pub shell: &'a str,
    /// Extension rules; files matching one get the `assoc_file` color.
    pub assoc: &'a AssocTable,
    pub os: &'a str,
    /// A panel showing the trash instead of its directory.
    pub trash: [Option<&'a TrashView>; 2],
    /// Theme of the active panel: header, status line, F-key bar and preview.
    pub theme: &'a Theme,
    /// Each panel's own theme (remote panels may differ per server).
    pub panel_themes: [&'a Theme; 2],
    /// F-key bar `(key, label)` slots, see [`fkey_bar`].
    pub fkeys: &'a [(String, String)],
    /// The slots (parallel to `fkeys`; may be shorter) that do nothing now.
    pub fkeys_off: &'a [bool],
    /// The open input line as (text, cursor char index, label): the `:`
    /// command line has no label, the quick filter is labeled.
    pub cmdline: Option<(&'a str, usize, Option<&'a str>)>,
    /// Now, for the Classic info bar's date and clock.
    pub now: Option<crate::clock::LocalTime>,
    /// The mark of a newer version (`↑0.1.3`), where there is room.
    pub update: Option<&'a str>,
    /// Show file-type icons before the names (`icons = "nerd"`).
    pub icons: bool,
    /// The Classic column set each panel shows.
    pub columns: [&'a Columns; 2],
    /// The favorite folders, to mark them; `None` marks nothing.
    pub favorites: Option<&'a FavMarks>,
    /// The info column right of the panels (HDIR-246); decided by the app.
    pub third: Option<ThirdView<'a>>,
    /// The keys that undo what narrows or orders the active panel.
    pub clear: ClearKeys<'a>,
}

/// Named beside the filter and the order of the active panel (HDIR-493);
/// `None`: the key would do something else now.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClearKeys<'a> {
    pub filter: Option<&'a str>,
    pub sort: Option<&'a str>,
}

/// Folder wiki shown in the info column (`HDIR-496`).
#[derive(Debug, Clone, Copy)]
pub struct ThirdWiki<'a> {
    pub title: &'a str,
    pub kind: crate::wiki::MatchKind,
    pub doc: &'a crate::wiki::WikiDoc,
    /// Shown on the bottom border when the TOC was truncated or partially failed.
    pub partial_note: Option<&'a str>,
}

/// The third column: its width and the commands for the situation. The
/// preview on top is the view's own `preview` (unless Quick View shows it).
#[derive(Debug, Clone, Copy)]
pub struct ThirdView<'a> {
    pub width: u16,
    /// `(key, label)` rows, see `App::context_commands`.
    pub commands: &'a [(String, String)],
    /// No preview part: the commands take the whole height (Quick View
    /// shows it already, or the target is remote and not read).
    pub commands_only: bool,
    /// Folder wiki note for the active panel, if any.
    pub wiki: Option<ThirdWiki<'a>>,
}

/// `third_column = true` shows the column from this width.
pub const THIRD_COLUMN_FLOOR: u16 = 120;
/// Narrowest and widest the column gets.
pub const THIRD_MIN: u16 = 36;
pub const THIRD_MAX: u16 = 60;

/// Width of the info column for a terminal `term_width` wide (0: none). It
/// is a quarter of the width within [`THIRD_MIN`], [`THIRD_MAX`]. Under
/// [`THIRD_COLUMN_FLOOR`] the panels would be squeezed, so never then.
pub fn third_width(term_width: u16, setting: crate::config::ThirdColumn, min_width: u16) -> u16 {
    use crate::config::ThirdColumn as T;
    let fits = match setting {
        T::Off => false,
        T::On => term_width >= THIRD_COLUMN_FLOOR,
        T::Auto => term_width >= min_width.max(THIRD_COLUMN_FLOOR),
    };
    if fits {
        (term_width / 4).clamp(THIRD_MIN, THIRD_MAX)
    } else {
        0
    }
}

/// F-key bar slots: the action each slot stands for and its label.
const PANEL_BAR: [Option<(Action, &str)>; 10] = [
    Some((Action::Help, "Help")),
    Some((Action::Rename, "Rename")),
    Some((Action::View, "View")),
    Some((Action::Edit, "Edit")),
    Some((Action::Copy, "Copy")),
    Some((Action::Move, "Move")),
    Some((Action::Mkdir, "Mkdir")),
    Some((Action::Delete, "Del")),
    Some((Action::Menu, "Menu")),
    Some((Action::Quit, "Quit")),
];

/// F-key bar while a panel shows the trash; unavailable slots stay blank.
const TRASH_BAR: [Option<(Action, &str)>; 10] = [
    None,
    None,
    None,
    None,
    Some((Action::Copy, "Restore")),
    None,
    Some((Action::EmptyTrash, "Empty")),
    Some((Action::Delete, "Purge")),
    Some((Action::Cancel, "Back")),
    Some((Action::Quit, "Quit")),
];

/// A bar label in the screen language (Mdir's own words in Korean).
fn bar_label(l: &str) -> &str {
    use crate::i18n::t;
    match l {
        "Help" => t("도움", "Help"),
        "Rename" => t("이름", "Rename"),
        "View" => t("보기", "View"),
        "Edit" => t("편집", "Edit"),
        "Copy" => t("복사", "Copy"),
        "Move" => t("이동", "Move"),
        "Mkdir" => t("새폴더", "Mkdir"),
        "Del" => t("삭제", "Del"),
        "Menu" => t("메뉴", "Menu"),
        "Quit" => t("종료", "Quit"),
        "Restore" => t("복원", "Restore"),
        "Purge" => t("삭제", "Purge"),
        "Empty" => t("비우기", "Empty"),
        "Back" => t("뒤로", "Back"),
        other => other,
    }
}

/// The key to show for `action`: a plain F-key if bound (shown as its number),
/// else the shortest binding. `None` when the action has no key.
fn key_label(km: &Keymap, ctx: Context, action: Action) -> Option<String> {
    let keys = km.keys_for(ctx, action);
    if let Some(n) = keys.iter().find_map(|k| match (k.code, k.mods.is_empty()) {
        (KeyCode::F(n), true) => Some(n),
        _ => None,
    }) {
        return Some(n.to_string());
    }
    keys.iter()
        .map(ToString::to_string)
        .min_by_key(|s| s.width())
}

/// What the slots of [`fkey_bar`] do.
pub fn bar_actions(ctx: Context) -> Vec<Option<Action>> {
    let slots = match ctx {
        Context::Trash => &TRASH_BAR,
        _ => &PANEL_BAR,
    };
    slots.iter().map(|s| s.map(|(action, _)| action)).collect()
}

/// `(key, label)` for the 10 bar slots of `ctx` (`Trash` or anything else = panel),
/// generated from the keymap so remaps show immediately.
pub fn fkey_bar(km: &Keymap, ctx: Context) -> Vec<(String, String)> {
    let slots = if ctx == Context::Trash {
        &TRASH_BAR
    } else {
        &PANEL_BAR
    };
    let ctx = if ctx == Context::Trash {
        Context::Trash
    } else {
        Context::Panel
    };
    slots
        .iter()
        .enumerate()
        .map(|(i, slot)| match slot {
            None => ((i + 1).to_string(), String::new()),
            Some((action, label)) => match key_label(km, ctx, *action) {
                Some(k) => (k, bar_label(label).to_string()),
                None => (String::new(), String::new()),
            },
        })
        .collect()
}

/// Offset that keeps `cursor` within a window of `height` rows, starting from `scroll`.
pub fn visible_offset(cursor: usize, scroll: usize, height: usize) -> usize {
    if height == 0 {
        return 0;
    }
    if cursor < scroll {
        cursor
    } else if cursor >= scroll + height {
        cursor + 1 - height
    } else {
        scroll
    }
}

/// Display width of one grapheme cluster (ZWJ sequences, VS16 and combining
/// marks measured as a unit).
fn cluster_width(g: &str) -> usize {
    g.width()
}

/// Stands for the cursor behind what is typed at the end of a line of text (a
/// filter in a footer); on screen it is `_`. Text from elsewhere that has this
/// character shows a `?` for it, as for the others that are not safe.
pub(crate) const CARET: char = '\u{10FFFD}';

/// A footer of `width` while something is typed in it: the end of `typed`
/// with the caret behind it, then `keys` as far as there is room.
pub(crate) fn typing_foot(head: &str, typed: &str, keys: &str, width: usize) -> String {
    let typed = tail_width(typed, width.saturating_sub(head.width() + 1));
    let foot = format!("{head}{typed}{CARET}");
    let left = width.saturating_sub(foot.width());
    foot + &fit_width(keys, left.min(keys.width()))
}

/// Takes the marks of the carets off what is drawn so far ([`CARET`] and
/// [`crate::dialog::CARET`]) and, where text is typed, puts the cursor on the
/// first: an input method shows there what is being composed. Called after
/// each layer that may have a field: the last one drawn has the cursor.
pub(crate) fn show_caret(frame: &mut Frame, typed: bool) {
    let buf = frame.buffer_mut();
    let mut at = None;
    for (i, cell) in buf.content.iter_mut().enumerate() {
        let typed_behind = cell.symbol().starts_with(CARET);
        if !typed_behind && !cell.modifier.contains(Modifier::RAPID_BLINK) {
            continue;
        }
        if typed_behind {
            cell.set_symbol("_");
        }
        cell.modifier.remove(Modifier::RAPID_BLINK);
        at.get_or_insert(i);
    }
    let at = at.map(|i| buf.pos_of(i));
    if let Some(at) = at.filter(|_| typed) {
        frame.set_cursor_position(at);
    }
}

/// Truncate (with `…`) or right-pad `s` to exactly `width` display columns.
/// Never splits a grapheme cluster.
pub fn fit_width(s: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    if s.width() <= width {
        out.push_str(s);
        used = s.width();
    } else if width > 0 {
        for g in s.graphemes(true) {
            let w = cluster_width(g);
            if used + w > width - 1 {
                break;
            }
            out.push_str(g);
            used += w;
        }
        out.push('…');
        used += 1;
    }
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

/// `line` from display column `from`, `width` columns wide exactly, its spans
/// in their own styles. A wide character cut by either edge becomes spaces, so
/// nothing leaves the box and nothing behind it moves up.
pub fn window_spans(
    line: &Line<'static>,
    from: usize,
    width: usize,
    pad: Style,
) -> Vec<Span<'static>> {
    let mut out: Vec<(String, Style)> = Vec::new();
    let mut push = |text: &str, style: Style| match out.last_mut() {
        Some((last, own)) if *own == style => last.push_str(text),
        _ => out.push((text.to_string(), style)),
    };
    let (mut col, mut used) = (0, 0);
    'line: for span in &line.spans {
        for g in span.content.graphemes(true) {
            let w = g.width();
            let end = col + w;
            if end <= from {
                col = end;
                continue;
            }
            if col < from {
                let n = (end - from).min(width - used);
                push(&" ".repeat(n), span.style);
                used += n;
                col = end;
                continue;
            }
            if used + w > width {
                break 'line;
            }
            push(g, span.style);
            used += w;
            col = end;
        }
    }
    if used < width {
        push(&" ".repeat(width - used), pad);
    }
    out.into_iter().map(|(t, s)| Span::styled(t, s)).collect()
}

/// Keep the tail of `s` within `width` columns, prefixed with `…` when cut.
/// Never splits a grapheme cluster.
pub(crate) fn tail_width(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut tail: Vec<&str> = Vec::new();
    let mut used = 1;
    for g in s.graphemes(true).rev() {
        let w = cluster_width(g);
        if used + w > width {
            break;
        }
        tail.push(g);
        used += w;
    }
    tail.push("…");
    tail.reverse();
    tail.concat()
}

pub(crate) fn human_size(size: u64) -> String {
    const UNITS: [&str; 4] = ["K", "M", "G", "T"];
    if size < 1024 {
        return format!("{size}B");
    }
    let mut v = size as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1}{}", UNITS[i])
}

/// `path` with a leading home directory shortened to `~`.
pub fn tilde_path(path: &std::path::Path) -> String {
    tilde(path)
}

/// `path` with a leading home directory shortened to `~`.
fn tilde(path: &std::path::Path) -> String {
    tilde_with(
        &crate::platform::shown_path(path),
        dirs::home_dir().as_deref(),
    )
}

/// [`tilde`] against `home`, by whole path components (so `C:\\Users\\a`
/// is home but `C:\\Users\\ab` is not), keeping the platform separator.
pub(crate) fn tilde_with(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// The title of a panel without the keys, as far as it fits `width`.
#[cfg(test)]
fn title_for(panel: &Panel, width: usize) -> String {
    title_with(panel, width, ClearKeys::default()).0
}

/// How a mark names the key that undoes it.
#[derive(Clone, Copy)]
enum Naming {
    /// `[크기↓ · \ s x 해제]`
    Whole,
    /// `[크기↓ \sx]`
    Key,
    None,
}

/// The cells that the place, which is what the line is for, has at least
/// beside marks that name a key.
const PLACE_CELLS: usize = 12;
/// The same where only one key is still named, that of the filter.
const PLACE_CELLS_LESS: usize = 8;

/// The marks of what narrows or orders the list of `panel`: they are drawn
/// highlighted. `naming` is for the order and the filter; the filter has its
/// last `cut` cells.
fn marks_of(
    panel: &Panel,
    keys: ClearKeys,
    naming: (Naming, Naming),
    cut: Option<usize>,
) -> Vec<String> {
    let mark = |what: String, key: Option<&str>, naming| match (key, naming) {
        (Some(key), Naming::Whole) => {
            format!("[{what} · {key} {}]", crate::i18n::t("해제", "clears"))
        }
        (Some(key), Naming::Key) => format!("[{what} {}]", key.replace(' ', "")),
        _ => format!("[{what}]"),
    };
    let mut marks = Vec::new();
    if panel.sort != crate::panel::Sort::default() {
        marks.push(mark(panel.sort.label(), keys.sort, naming.0));
    }
    if let Some(f) = panel.filter() {
        // (the last letters are the ones just typed)
        let f = cut.map_or_else(|| f.to_string(), |cells| tail_width(f, cells));
        let what = format!("{}: {f}", crate::i18n::t("필터", "filter"));
        marks.push(mark(what, keys.filter, naming.1));
    }
    marks
}

/// The title of a panel within `width` cells, and its marks. The keys are
/// named where they leave room for the place.
fn title_with(panel: &Panel, width: usize, keys: ClearKeys) -> (String, Vec<String>) {
    use Naming::{Key, Whole};
    let marks_as = |naming, cut| marks_of(panel, keys, naming, cut);
    // (the shortest there are)
    let least = marks_as((Naming::None, Naming::None), Some(5));
    if least.is_empty() {
        return (title_of(panel, width, &[]), Vec::new());
    }
    let cells = |marks: &[String]| marks.iter().map(|m| m.width() + 1).sum::<usize>();
    // the branch and the like stand beside the place too (the counts give
    // way before anything else does)
    let git = git_pieces(panel);
    let branch = git.first().map_or(0, |b| b.width() + 3);
    let counts = git.iter().skip(1).map(|p| p.width() + 1).sum::<usize>();
    let beside = state_of(panel).width() + branch;
    let whole = title_of(panel, 10_000, &[]).width().saturating_sub(counts);
    let place = |cells: usize| beside + whole.saturating_sub(beside).min(cells);
    // the whole place counts more than the words beside a key, and the key
    // of the filter more than that of the order, which a menu names too
    let marks = [
        ((Whole, Whole), None, whole),
        ((Key, Key), None, place(PLACE_CELLS)),
        ((Naming::None, Key), None, place(PLACE_CELLS)),
        ((Naming::None, Key), Some(8), place(PLACE_CELLS_LESS)),
        ((Naming::None, Key), Some(5), place(PLACE_CELLS_LESS)),
        (
            (Naming::None, Naming::None),
            Some(8),
            place(PLACE_CELLS_LESS),
        ),
    ]
    .into_iter()
    .map(|(naming, cut, place)| (marks_as(naming, cut), place))
    .find(|(marks, place)| cells(marks) + place <= width)
    .map_or(least, |(marks, _)| marks);
    (title_of(panel, width, &marks), marks)
}

/// The colours of a mark on a line whose background is `line_bg`: the ones
/// of a selected row turned round, or, where a theme makes them hard to read
/// or to tell from the line, others that are not.
fn mark_style(theme: &Theme, line_bg: Color) -> Style {
    use crate::compare_view::contrast;
    // (`None`: a colour of the terminal's own, which cannot be measured)
    let at_least = |a, b, want: f64| contrast(a, b).is_none_or(|c| c >= want);
    let bg = [theme.selected, theme.fg, theme.bg]
        .into_iter()
        .find(|&bg| at_least(bg, line_bg, 1.5))
        .unwrap_or(theme.selected);
    let fg = [theme.bg, Color::Black, Color::White]
        .into_iter()
        .find(|&fg| contrast(fg, bg).is_some_and(|c| c >= 4.5));
    match fg {
        Some(fg) => Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
        None => Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED),
    }
}

/// `line` with `marks` in the style `hot`. One that was cut on its left keeps
/// it.
fn highlighted(line: &str, marks: &[String], hot: Style) -> Line<'static> {
    let mut spans = Vec::new();
    let mut rest = line;
    // from the right: the same letters may stand in the path
    for mark in marks.iter().rev() {
        let at = rest.rfind(mark.as_str()).map(|at| (at, mark.len()));
        let cut = || {
            let from = rest.find('…')? + '…'.len_utf8();
            let left = mark.char_indices().skip(1);
            left.map(|(i, _)| &mark[i..])
                .find(|part| part.width() > 1 && rest[from..].starts_with(part))
                .map(|part| (from, part.len()))
        };
        let Some((at, len)) = at.or_else(cut) else {
            continue;
        };
        spans.push(Span::raw(rest[at + len..].to_string()));
        spans.push(Span::styled(rest[at..at + len].to_string(), hot));
        rest = &rest[..at];
    }
    spans.push(Span::raw(rest.to_string()));
    spans.reverse();
    Line::from(spans)
}

/// What is going on in the panel, after its marks.
fn state_of(panel: &Panel) -> String {
    let mut state = String::new();
    if panel.filter_invalid() {
        // a half-typed condition: nothing is hidden yet
        state.push_str(crate::i18n::t(" (조건 확인)", " (check condition)"));
    }
    if panel.loading_visible() {
        state.push_str(crate::i18n::t(" 읽는 중…", " Loading…"));
    }
    state
}

/// What the title says of the repository, the most important first.
fn git_pieces(panel: &Panel) -> Vec<&str> {
    if !panel.marks.active() {
        return Vec::new();
    }
    match panel.marks.pieces() {
        [] => panel.marks.label().into_iter().collect(),
        pieces => pieces.iter().map(String::as_str).collect(),
    }
}

/// ` (a, b)`, or nothing.
fn in_parentheses(parts: &[&str]) -> String {
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}

fn title_of(panel: &Panel, width: usize, marks: &[String]) -> String {
    // what follows the place: the order, the filter, a load under way
    let mut tail = String::new();
    for mark in marks {
        tail.push(' ');
        tail.push_str(mark);
    }
    tail.push_str(&state_of(panel));
    let pieces = git_pieces(panel);
    let place = match &panel.location {
        Location::Local | Location::Archive(_) => tilde(&panel.cwd),
        Location::List(list) => {
            // what was searched stays; the folder gives way to the rest
            let shown = if panel.all.is_empty() {
                panel.entries.len()
            } else {
                panel.all.len()
            };
            let room = width.saturating_sub(unicode_width::UnicodeWidthStr::width(tail.as_str()));
            return format!("{}{tail}", crate::feed::title(list, shown, room));
        }
        Location::Remote(sess) => {
            let mut t = format!("{}:{}", sess.name, panel.cwd.to_string_lossy());
            if !sess.is_alive() {
                t.push_str(crate::i18n::t(" [끊김]", " [disconnected]"));
            }
            t
        }
    };
    let note = panel.marks.note().filter(|_| panel.marks.active());
    git_title(&place, &tail, &pieces, note, width)
}

/// `place`, `tail` and what git says within `width` cells. Git has the room
/// the place does not need: cut from the left, the place keeps half of the
/// width ([`PLACE_CELLS`] at least). Pieces that do not fit then go from the
/// end, and the first (the branch) stays, shortened if need be.
fn git_title(place: &str, tail: &str, pieces: &[&str], note: Option<&str>, width: usize) -> String {
    let whole = |parts: &[&str]| format!("{place}{tail}{}", in_parentheses(parts));
    // what git left out is told where there is room beside the whole path
    let joined = pieces.join(" ");
    let head = (!pieces.is_empty()).then_some(joined.as_str());
    let noted: Vec<&str> = head.into_iter().chain(note).collect();
    let noted = whole(&noted);
    if noted.width() <= width {
        return noted;
    }
    let Some(branch) = pieces.first() else {
        return tail_width(&whole(&[]), width);
    };
    let least = place.width().min(PLACE_CELLS.max(width / 2)) + tail.width();
    let fits = |shown: &str| least + in_parentheses(&[shown]).width() <= width;
    // the note says that not all was counted: where it gives way, `…` does
    let more = if note.is_some() { "…" } else { "" };
    for n in (2..=pieces.len()).rev() {
        let shown = format!("{}{more}", pieces[..n].join(" "));
        if fits(&shown) {
            return tail_width(&whole(&[&shown]), width);
        }
    }
    if !more.is_empty() {
        let shown = format!("{branch} {more}");
        if fits(&shown) {
            return tail_width(&whole(&[&shown]), width);
        }
    }
    // (3: the space and the parentheses)
    let room = width.saturating_sub(least + 3);
    if branch.width() > room && room >= PLACE_CELLS_LESS {
        return tail_width(&whole(&[&tail_width(branch, room)]), width);
    }
    tail_width(&whole(&[branch]), width)
}

/// The Classic path line of a panel: its title and column-set marker, cut
/// from the left to `room` cells (the marker stays).
fn classic_title(panel: &Panel, room: usize, keys: ClearKeys) -> (String, Vec<String>) {
    let marker = columns_marker(panel);
    let left = room.saturating_sub(unicode_width::UnicodeWidthStr::width(marker.as_str()));
    let (title, marks) = title_with(panel, left, keys);
    (tail_width(&format!("{title}{marker}"), room), marks)
}

/// ` [열 2]` after the Classic title of a panel on a non-default column set.
fn columns_marker(panel: &Panel) -> String {
    match panel.col_set {
        0 => String::new(),
        n => format!(" [{} {}]", crate::i18n::t("열", "cols"), n + 1),
    }
}

fn is_dirlike(e: &Entry) -> bool {
    matches!(
        e.kind,
        EntryKind::Dir
            | EntryKind::Symlink {
                target_is_dir: true
            }
    )
}

/// A file an association rule applies to: by the file's own name, not by
/// its path in a list of found files.
fn has_rule(e: &Entry, assoc: &AssocTable) -> bool {
    e.kind == EntryKind::File && assoc.find(std::ffi::OsStr::new(&e.name)).is_some()
}

/// Whether the folder the panel is in is a favorite. Only this computer's
/// folders are: a server's `/etc` is not the local one.
fn in_favorite(panel: &Panel, favorites: Option<&FavMarks>) -> bool {
    matches!(panel.location, Location::Local) && favorites.is_some_and(|f| f.contains(&panel.cwd))
}

/// Whether the row is a favorite folder. A list of found files is of this
/// computer too.
fn favorite_row(panel: &Panel, e: &Entry, favorites: Option<&FavMarks>) -> bool {
    matches!(panel.location, Location::Local | Location::List(_))
        && is_dirlike(e)
        && favorites.is_some_and(|f| f.contains(&panel.cwd.join(&e.os_name)))
}

/// `★ ` before the path of a favorite folder.
fn path_mark(favorite: bool) -> String {
    if favorite {
        format!("{MARK} ")
    } else {
        String::new()
    }
}

fn wiki_path_mark(kind: Option<crate::wiki::MatchKind>) -> &'static str {
    match kind {
        Some(crate::wiki::MatchKind::Exact) => "[W] ",
        Some(crate::wiki::MatchKind::Inherited) => "[w] ",
        None => "",
    }
}

fn entry_style(e: &Entry, selected: bool, favorite: bool, has_rule: bool, theme: &Theme) -> Style {
    let base = Style::default().bg(theme.bg);
    if selected {
        return base.fg(theme.selected);
    }
    if favorite {
        let style = base.fg(theme.favorite);
        return if theme.dir_bold {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        };
    }
    if is_dirlike(e) || e.kind == EntryKind::Parent {
        let style = base.fg(theme.dir);
        return if theme.dir_bold {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        };
    }
    if matches!(e.kind, EntryKind::Symlink { .. }) {
        return base.fg(theme.symlink);
    }
    if e.hidden {
        return base.fg(theme.hidden);
    }
    if e.kind == EntryKind::File && e.mode & 0o111 != 0 {
        return base.fg(theme.exec);
    }
    // Precedence: selected > dir > symlink > hidden > exec > ext group >
    // assoc_file (any rule matches) > file.
    let plain = if has_rule {
        theme.assoc_file
    } else {
        theme.file
    };
    base.fg(theme.color_for_ext(&e.name).unwrap_or(plain))
}

fn row_text(e: &Entry, selected: bool, favorite: bool, width: usize, icons: bool) -> String {
    let right = if e.kind == EntryKind::Parent {
        "<UP-DIR>".to_string()
    } else if is_dirlike(e) {
        "<DIR>".to_string()
    } else {
        human_size(e.size)
    };
    let lead = if icons {
        crate::icons::icon_for(&e.kind, &e.name, e.mode)
    } else {
        ""
    };
    // the mark takes the blank before the name, so the columns stay
    let before = match (selected, favorite) {
        (true, true) => format!("*{MARK}"),
        (true, false) => "*".to_string(),
        (false, true) => MARK.to_string(),
        (false, false) => " ".to_string(),
    };
    let name = format!("{before}{lead}{}", e.name);
    if width < 10 {
        return fit_width(&name, width);
    }
    format!("{} {:>8}", fit_width(&name, width - 9), right)
}

/// A slot of the key bar, `x` cells into its row.
fn note_slot(row: Rect, x: usize, width: usize, (key, label): &(String, String)) {
    if !key.is_empty() && !label.is_empty() {
        let at = Rect {
            x: row.x.saturating_add(x as u16),
            width: width as u16,
            ..row
        };
        spots::note(at.intersection(row), Spot::Bar(key.clone()));
    }
}

/// Panel `side` is drawn at `area`, its list at `list`.
fn note_panel(area: Rect, list: Rect, side: usize, first: usize) {
    spots::note(area, Spot::Side(side));
    spots::note(list, Spot::Rows { side, first });
}

/// The Dev box of panel `i`; `side` numbers it when it is shown alone.
fn draw_panel(
    frame: &mut Frame,
    area: Rect,
    view: &View,
    i: usize,
    side: Option<&str>,
    wiki_mark: Option<crate::wiki::MatchKind>,
) {
    let (panel, theme) = (view.panels[i], view.panel_themes[i]);
    let (active, assoc, icons) = (view.active == i, view.assoc, view.icons);
    let border = if active {
        theme.border_active
    } else {
        theme.border
    };
    let mark = side.map_or_else(String::new, |s| format!(" {s} "));
    // the star and wiki badge are in front of the path, which is cut from the left
    let star = path_mark(in_favorite(panel, view.favorites));
    let wiki = wiki_path_mark(wiki_mark);
    let room = (area.width as usize).saturating_sub(4 + mark.width() + star.width() + wiki.width());
    let keys = if active {
        view.clear
    } else {
        ClearKeys::default()
    };
    let (title, marks) = title_with(panel, room, keys);
    let title = highlighted(
        &format!("{mark}{star}{wiki}{title}"),
        &marks,
        mark_style(theme, theme.bg),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border).bg(theme.bg))
        .title(title)
        .style(Style::default().fg(theme.fg).bg(theme.bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    note_panel(area, inner, i, panel.scroll);
    let look = RowLook {
        favorites: view.favorites,
        classic: None,
        icons,
    };
    let lines = panel_lines(panel, active, assoc, theme, inner, look);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Style for the leading `*` on selected rows: red (`theme.error`) and bold so
/// selected entries stay distinct from file types that are already yellow (e.g.
/// `.ps1`, `.sh`). Where red cannot be read on the row's background (a red or
/// cyan cursor, a green theme) it has the colour of the row.
fn selected_mark_style(row_style: Style, theme: &Theme) -> Style {
    let bg = row_style.bg.unwrap_or(theme.bg);
    let readable = crate::compare_view::contrast(theme.error, bg).is_none_or(|c| c >= 3.0);
    let style = row_style.add_modifier(Modifier::BOLD);
    if readable {
        style.fg(theme.error)
    } else {
        style
    }
}

/// The badge column of one row: the marker in a theme colour (the row's own
/// colours on the cursor row), or a blank.
fn badge_span(badge: Option<Badge>, row: Style, theme: &Theme) -> Span<'static> {
    let Some(badge) = badge else {
        return Span::styled(" ", row);
    };
    // the cursor row keeps its readable pair of colours
    if row.bg == Some(theme.cursor_bg) {
        return Span::styled(badge.marker().to_string(), row);
    }
    let style = Style::default().bg(row.bg.unwrap_or(theme.bg));
    let style = match badge {
        Badge::Modified => style.fg(theme.exec),
        Badge::Staged | Badge::Renamed => style.fg(theme.dir),
        Badge::Untracked => style.fg(theme.symlink),
        Badge::Conflicted => style.fg(theme.error).add_modifier(Modifier::BOLD),
        Badge::Ignored => style.fg(theme.hidden).add_modifier(Modifier::DIM),
        Badge::Contains => style.fg(theme.assoc_file),
    };
    Span::styled(badge.marker().to_string(), style)
}

fn styled_row_line(
    text: String,
    mark_pos: Option<usize>,
    style: Style,
    theme: &Theme,
) -> Line<'static> {
    let Some(pos) = mark_pos.filter(|&p| text.as_bytes().get(p) == Some(&b'*')) else {
        return Line::from(Span::styled(text, style));
    };
    let mark_style = selected_mark_style(style, theme);
    let mut spans = Vec::with_capacity(3);
    if pos > 0 {
        spans.push(Span::styled(text[..pos].to_string(), style));
    }
    spans.push(Span::styled("*".to_string(), mark_style));
    if pos + 1 < text.len() {
        spans.push(Span::styled(text[pos + 1..].to_string(), style));
    }
    Line::from(spans)
}

/// How [`panel_lines`] draws its rows.
struct RowLook<'a> {
    favorites: Option<&'a FavMarks>,
    /// Mdir columns, else name + size.
    classic: Option<&'a Columns>,
    icons: bool,
}

/// The visible entry rows of `panel` in `area`, plus its error on the last
/// row. `classic`: Mdir columns, else name + size; selected rows prefix a red `*`.
fn panel_lines(
    panel: &Panel,
    active: bool,
    assoc: &AssocTable,
    theme: &Theme,
    area: Rect,
    look: RowLook,
) -> Vec<Line<'static>> {
    let RowLook {
        favorites,
        classic,
        icons,
    } = look;
    let w = area.width as usize;
    // in a git work tree the last column is the badge column (and only
    // there: elsewhere every row is laid out as before)
    let badges = panel.marks.active() && w >= 2;
    let row_w = if badges { w - 1 } else { w };
    let mut rows = area.height as usize;
    let err_row = panel.error.is_some() && rows > 0;
    if err_row {
        rows -= 1;
    }
    let offset = visible_offset(panel.cursor, panel.scroll, rows);
    let mut lines: Vec<Line> = panel
        .entries
        .iter()
        .enumerate()
        .skip(offset)
        .take(rows)
        .map(|(i, e)| {
            let sel = panel.selected.contains(&e.os_name);
            let has_rule = has_rule(e, assoc);
            let fav = favorite_row(panel, e, favorites);
            let entry = e;
            // a list shows each entry's folder after its name, to tell same
            // names apart; the Classic name and extension columns would cut
            // or split that text, so there the status row says the path
            let shown;
            let e = if panel.is_list() && classic.is_none() {
                shown = Entry {
                    name: crate::feed::row_name(e),
                    ..e.clone()
                };
                &shown
            } else {
                e
            };
            let (text, mark_pos) = match classic {
                Some(cols) => {
                    crate::classic::row_cols_starred(e, sel, fav, row_w, icons, cols, |t| {
                        crate::clock::local(crate::clock::unix_secs(t))
                    })
                }
                None => (row_text(e, sel, fav, row_w, icons), sel.then_some(0)),
            };
            // never the color alone: a column too narrow for the star
            // leaves the row as it was
            let marked = fav && text.contains(MARK);
            let mut style = entry_style(entry, sel, marked, has_rule, theme);
            if classic.is_some() && sel {
                style = style.add_modifier(Modifier::BOLD);
            }
            if active && i == panel.cursor {
                style = style.bg(theme.cursor_bg).fg(theme.cursor_fg);
            }
            let mut line = styled_row_line(text, mark_pos, style, theme);
            if badges {
                line.spans.push(badge_span(
                    panel.marks.get(&e.os_name).copied(),
                    style,
                    theme,
                ));
            }
            line
        })
        .collect();
    if let (true, Some(err)) = (err_row, &panel.error) {
        while lines.len() < rows {
            lines.push(Line::default());
        }
        lines.push(Line::from(Span::styled(
            fit_width(err, w),
            Style::default().fg(theme.error).bg(theme.bg),
        )));
    }
    lines
}

const TIME_W: usize = 16;
const SIZE_W: usize = 7;

fn trash_row_text(e: &TrashEntry, selected: bool, width: usize, icons: bool) -> String {
    let mark = if selected { "*" } else { " " };
    let size = if e.is_dir {
        "<DIR>".to_string()
    } else {
        e.size.map_or_else(|| "-".to_string(), human_size)
    };
    let mut name = e.name();
    if icons {
        let kind = if e.is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        name.insert_str(0, crate::icons::icon_for(&kind, &name, 0));
    }
    let time = e.deleted_at().map_or_else(|| "-".to_string(), format_local);
    // mark + name + ' ' + time + ' ' + size
    let fixed = 1 + 1 + TIME_W + 1 + SIZE_W;
    if width < fixed + 4 {
        return fit_width(&format!("{mark}{name}"), width);
    }
    let time = fit_width(&time, TIME_W);
    // Room for a parent column only when both columns stay readable.
    if width >= fixed + 1 + 28 {
        let rest = width - fixed - 1;
        let name_w = rest / 2;
        let parent = e.original_parent().map_or_else(|| "-".to_string(), tilde);
        return format!(
            "{mark}{} {} {time} {size:>SIZE_W$}",
            fit_width(&name, name_w),
            fit_width(&tail_width(&parent, rest - name_w), rest - name_w),
        );
    }
    format!(
        "{mark}{} {time} {size:>SIZE_W$}",
        fit_width(&name, width - fixed)
    )
}

fn draw_trash_panel(
    frame: &mut Frame,
    area: Rect,
    tv: &TrashView,
    active: bool,
    theme: &Theme,
    icons: bool,
    side: Option<&str>,
) {
    let border = if active {
        theme.border_active
    } else {
        theme.border
    };
    let mark = side.map_or_else(String::new, |s| format!(" {s} "));
    let room = (area.width as usize).saturating_sub(4 + mark.width());
    let title = format!("{mark}{}", trash_title(tv, room));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border).bg(theme.bg))
        .title(tail_width(&title, (area.width as usize).saturating_sub(4)))
        .style(Style::default().fg(theme.fg).bg(theme.bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(trash_lines(tv, active, theme, inner, icons)),
        inner,
    );
}

/// "Trash · newest first · Esc ← folder": the order, and the name of the
/// folder Esc (or Backspace) goes back to, so the way out is on screen.
/// What does not fit in `room` is left out: "Trash" (and that it is still
/// being read) must stay readable, and an order other than the usual one
/// matters more than the way back.
fn trash_title(tv: &TrashView, room: usize) -> String {
    let back = tv
        .prev_cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| tv.prev_cwd.to_string_lossy().into_owned());
    let back = crate::search_view::clean(&back);
    let loading = if tv.loading {
        crate::i18n::t(" 읽는 중…", " Loading…")
    } else {
        ""
    };
    let head = format!("{}{loading}", crate::i18n::t("휴지통", "Trash"));
    let order = tv.sort.label();
    let second = if tv.sort == TrashSort::Newest {
        format!("{head} · Esc ← {back}")
    } else {
        format!("{head} · {order}")
    };
    [format!("{head} · {order} · Esc ← {back}"), second]
        .into_iter()
        .find(|t| unicode_width::UnicodeWidthStr::width(t.as_str()) <= room)
        .unwrap_or(head)
}

/// The visible rows of a trash view in `area`, plus its error.
fn trash_lines(
    tv: &TrashView,
    active: bool,
    theme: &Theme,
    area: Rect,
    icons: bool,
) -> Vec<Line<'static>> {
    let w = area.width as usize;
    let mut rows = area.height as usize;
    let err_row = tv.error.is_some() && rows > 0;
    if err_row {
        rows -= 1;
    }
    let offset = visible_offset(tv.cursor, tv.scroll, rows);
    let mut lines: Vec<Line> = tv
        .entries
        .iter()
        .enumerate()
        .skip(offset)
        .take(rows)
        .map(|(i, e)| {
            let sel = tv.selected.contains(e.id());
            let mut style = Style::default().bg(theme.bg).fg(if sel {
                theme.selected
            } else if e.is_dir {
                theme.dir
            } else {
                theme.fg
            });
            if e.is_dir {
                style = style.add_modifier(Modifier::BOLD);
            }
            if active && i == tv.cursor {
                style = style.bg(theme.cursor_bg).fg(theme.cursor_fg);
            }
            styled_row_line(
                trash_row_text(e, sel, w, icons),
                sel.then_some(0),
                style,
                theme,
            )
        })
        .collect();
    if let (true, Some(err)) = (err_row, &tv.error) {
        while lines.len() < rows {
            lines.push(Line::default());
        }
        lines.push(Line::from(Span::styled(
            fit_width(err, w),
            Style::default().fg(theme.error).bg(theme.bg),
        )));
    }
    lines
}

fn trash_status(tv: &TrashView) -> String {
    if tv.loading {
        return crate::i18n::t("읽는 중…", "Loading…").to_string();
    }
    let place = match tv.current() {
        Some(e) => match e.original_path() {
            Some(p) => crate::tr!("원래 위치: {} · ", "Original: {} · ", tilde(&p)),
            None => crate::i18n::t("원래 위치: 알 수 없음 · ", "Original: unknown · ").to_string(),
        },
        None => String::new(),
    };
    let n = tv.entries.len();
    let s = crate::tr!("{place}휴지통 {n}개", "{place}{n} in trash");
    // the selection first: a long path must not push it off the line
    match tv.selection_summary() {
        Some(summary) => format!("{summary} · {s}"),
        None => s,
    }
}

pub fn default_status(panel: &Panel) -> String {
    if panel.loading_visible() {
        return crate::i18n::t("읽는 중…", "Loading…").to_string();
    }
    let dirs = panel.entries.iter().filter(|e| is_dirlike(e)).count();
    let files = panel
        .entries
        .iter()
        .filter(|e| e.kind != EntryKind::Parent && !is_dirlike(e))
        .count();
    format!("{files} files · {dirs} dirs")
}

/// The style of a bar slot's part that is `off`: what does nothing now.
fn slot_style(style: Style, off: bool, theme: &Theme) -> Style {
    match (off, style.fg, style.bg) {
        (true, Some(fg), Some(bg)) => style.fg(theme.faded(fg, bg)),
        _ => style,
    }
}

fn fkey_line(
    width: usize,
    keys: &[(String, String)],
    off: &[bool],
    theme: &Theme,
) -> Line<'static> {
    let label_style = Style::default()
        .fg(theme.fkey_label_fg)
        .bg(theme.fkey_label_bg);
    let num_style = Style::default().fg(theme.fkey_num_fg).bg(theme.fkey_num_bg);
    let slot = width / keys.len().max(1);
    let mut spans = Vec::new();
    for (i, (n, l)) in keys.iter().enumerate() {
        let w = if i == keys.len() - 1 {
            width - slot * i
        } else {
            slot
        };
        let key_w = n.width().min(w);
        let off = off.get(i) == Some(&true);
        spans.push(Span::styled(
            if key_w == n.width() {
                n.clone()
            } else {
                fit_width(n, key_w)
            },
            slot_style(num_style, off, theme),
        ));
        spans.push(Span::styled(
            fit_width(l, w - key_w),
            slot_style(label_style, off, theme),
        ));
    }
    Line::from(spans)
}

/// Screen regions for a layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    pub header: Rect,
    pub panels: Rect,
    /// Dev only, and only when the terminal is tall enough.
    pub preview: Option<Rect>,
    /// Dev only: the `>` prompt row.
    pub command: Option<Rect>,
    pub status: Rect,
    pub fkeys: Rect,
}

/// Rows outside the panel/preview body: header, status, F-key bar (+ command
/// row in Dev).
fn fixed_rows(mode: Mode) -> u16 {
    match mode {
        Mode::Classic => 3,
        Mode::Dev => 4,
    }
}

/// Narrowest screen that still has room for Quick View's two halves.
pub const QUICK_VIEW_MIN_WIDTH: u16 = 60;

/// Smallest body (panels + preview) that still gets a preview area.
const MIN_BODY_FOR_PREVIEW: u16 = 12;

/// `(panel rows, preview rows)` of a body `body` rows tall (Dev: the bottom
/// third is the preview).
fn body_split(mode: Mode, body: u16) -> (u16, u16) {
    if mode == Mode::Dev && body >= MIN_BODY_FOR_PREVIEW {
        let preview = body / 3;
        (body - preview, preview)
    } else {
        (body, 0)
    }
}

/// Where the log follow pane goes: the half of the panels that is not the
/// active one (Classic: the body's half, as Quick View's; Dev: the panel's box).
pub fn follow_area(mode: Mode, area: Rect, active: usize) -> Rect {
    let covered = 1 - active.min(1);
    if mode == Mode::Classic {
        return halves(classic_areas(area).body)[covered];
    }
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(layout(mode, area).panels)[covered]
}

/// Something is drawn in the other panel's place next: a press there is not
/// for that panel.
pub fn cover_side(mode: Mode, area: Rect, active: usize) {
    spots::note(follow_area(mode, area, active), Spot::Beside);
    if mode == Mode::Classic {
        let path = halves(classic_areas(area).path)[1 - active.min(1)];
        spots::note(path.intersection(area), Spot::Beside);
    }
}

/// Classic: the path row of the half the follow pane covers names the
/// followed file, as Quick View's does. Dev has no such row.
pub fn draw_follow_path(frame: &mut Frame, mode: Mode, active: usize, title: &str, theme: &Theme) {
    let label = crate::i18n::t("로그 따라가기", "Log follow");
    draw_side_path(frame, mode, active, label, title, theme);
}

/// [`draw_follow_path`] for any pane in that place: `label: title`.
pub fn draw_side_path(
    frame: &mut Frame,
    mode: Mode,
    active: usize,
    label: &str,
    title: &str,
    theme: &Theme,
) {
    if mode != Mode::Classic {
        return;
    }
    let area = frame.area();
    let r = halves(classic_areas(area).path)[1 - active.min(1)].intersection(area);
    if r.width == 0 || r.height == 0 {
        return;
    }
    let room = (r.width as usize).saturating_sub(2);
    let text = if title.is_empty() {
        label.to_string()
    } else {
        tail_width(&format!("{label}: {title}"), room)
    };
    let mut style = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    if active == 1 {
        style = style.add_modifier(Modifier::BOLD);
    }
    frame.render_widget(
        Paragraph::new(fit_width(&format!(" {text}"), r.width as usize)).style(style),
        r,
    );
}

pub fn layout(mode: Mode, area: Rect) -> Areas {
    let body = area.height.saturating_sub(fixed_rows(mode));
    let (panels_h, preview_h) = body_split(mode, body);
    let mut constraints = vec![Constraint::Length(1), Constraint::Length(panels_h)];
    if preview_h > 0 {
        constraints.push(Constraint::Length(preview_h));
    }
    if mode == Mode::Dev {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(1));
    constraints.push(Constraint::Length(1));
    let r = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    let mut it = r.iter().copied();
    let header = it.next().unwrap_or_default();
    let panels = it.next().unwrap_or_default();
    let preview = (preview_h > 0).then(|| it.next().unwrap_or_default());
    let command = (mode == Mode::Dev).then(|| it.next().unwrap_or_default());
    let status = it.next().unwrap_or_default();
    let fkeys = it.next().unwrap_or_default();
    Areas {
        header,
        panels,
        preview,
        command,
        status,
        fkeys,
    }
}

/// Visible entry rows inside a panel for a terminal of `total_height` rows.
pub fn panel_rows(mode: Mode, total_height: u16) -> usize {
    if mode == Mode::Classic {
        return total_height.saturating_sub(CLASSIC_FIXED) as usize;
    }
    let body = total_height.saturating_sub(fixed_rows(mode));
    body_split(mode, body).0.saturating_sub(2) as usize
}

/// Where the panels of `view` go in `body`, on a screen `width` wide.
fn panels_in(view: &View, width: u16, body: Rect) -> PanelsLayout {
    compute(&Input {
        term_width: width,
        threshold: view.rule.threshold,
        user: view.rule.user,
        screen: view.mode,
        body,
        active: view.active,
        view: view.quick.then_some(OtherView::QuickView),
        input_open: view.cmdline.is_some(),
    })
}

/// `1/2 ` before the place of the one panel shown.
fn side_mark(side: Option<&str>) -> String {
    side.map_or_else(String::new, |s| format!("{s} "))
}

pub fn draw(frame: &mut Frame, view: &View) {
    draw_with_wiki(frame, view, [None, None]);
}

fn draw_with_wiki(frame: &mut Frame, view: &View, wiki_marks: [Option<crate::wiki::MatchKind>; 2]) {
    if view.mode == Mode::Classic {
        return draw_classic(
            frame,
            view,
            &Top::default(),
            &Default::default(),
            wiki_marks,
        );
    }
    let area = frame.area();
    let theme = view.theme;
    let areas = layout(view.mode, area);

    let header = format!(
        " ■ {} {}{} · {} · {} · UTF-8",
        crate::APP_NAME,
        crate::VERSION,
        view.update.map(|m| format!(" {m}")).unwrap_or_default(),
        view.shell,
        view.os
    );
    frame.render_widget(
        Paragraph::new(fit_width(&header, area.width as usize))
            .style(Style::default().fg(theme.fg).bg(theme.bg)),
        areas.header,
    );

    let shown = panels_in(view, area.width, areas.panels);
    for i in 0..2 {
        let Some(r) = shown.panels[i] else {
            continue;
        };
        let side = shown.label();
        match view.trash[i] {
            Some(tv) => {
                draw_trash_panel(
                    frame,
                    r,
                    tv,
                    view.active == i,
                    view.panel_themes[i],
                    view.icons,
                    side,
                );
                let inner = Block::default().borders(Borders::ALL).inner(r);
                note_panel(r, inner, i, tv.scroll);
            }
            None => draw_panel(frame, r, view, i, side, wiki_marks[i]),
        }
    }

    if let Some(r) = areas.preview {
        draw_preview(frame, r, view.preview.as_ref(), theme);
    }
    // Dev mode edits in its `>` row, Classic borrows the status row.
    let input_row = areas.command.unwrap_or(areas.status);
    let prompt = input_prompt(view, areas.command.is_some());
    let prompt = prompt.as_str();
    // Scroll the input horizontally so the cursor cell stays on screen.
    // The status row is drawn with one leading space.
    let lead = if areas.command.is_some() { 0 } else { 1 };
    let avail = (input_row.width as usize).saturating_sub(lead + UnicodeWidthStr::width(prompt));
    let (line, cursor_col) = view.cmdline.map_or((String::new(), 0), |(v, c, _)| {
        let start = crate::dialog::input_window_start(v, c, avail);
        let before: usize = v
            .chars()
            .skip(start)
            .take(c.saturating_sub(start))
            .map(|ch| ch.width().unwrap_or(0))
            .sum();
        (v.chars().skip(start).collect(), before)
    });
    if let Some(r) = areas.command {
        frame.render_widget(
            Paragraph::new(fit_width(&format!("{prompt}{line}"), r.width as usize))
                .style(Style::default().fg(theme.fg).bg(theme.bg)),
            r,
        );
    }

    let active = view.active.min(1);
    let status = match (view.status, view.trash[active]) {
        _ if view.cmdline.is_some() && areas.command.is_none() => format!("{prompt}{line}"),
        (Some(s), _) => s.to_string(),
        (None, Some(tv)) => trash_status(tv),
        (None, None) => default_status(view.panels[active]),
    };
    frame.render_widget(
        Paragraph::new(fit_width(&format!(" {status}"), area.width as usize))
            .style(Style::default().fg(theme.status_fg).bg(theme.status_bg)),
        areas.status,
    );
    frame.render_widget(
        Paragraph::new(fkey_line(
            area.width as usize,
            view.fkeys,
            view.fkeys_off,
            view.theme,
        )),
        areas.fkeys,
    );
    let slot_w = area.width as usize / view.fkeys.len().max(1);
    for (i, slot) in view.fkeys.iter().enumerate() {
        note_slot(areas.fkeys, i * slot_w, slot_w, slot);
    }
    if view.cmdline.is_some() {
        let x = UnicodeWidthStr::width(prompt) + cursor_col + lead;
        let x = input_row.x + (x as u16).min(input_row.width.saturating_sub(1));
        frame.set_cursor_position((x, input_row.y));
    }
}

/// The Dev-mode preview area.
/// Text rows describing a preview (one per screen row, uncut).
fn preview_lines(p: &Preview) -> Vec<String> {
    match p {
        Preview::Text { lines, .. } => lines.clone(),
        Preview::Styled { lines, .. } => lines.iter().map(crate::ansi::plain).collect(),
        Preview::Binary { kind, .. } if *kind == crate::preview::special_file_kind() => {
            vec![kind.to_string()]
        }
        Preview::Binary { size, kind } => {
            vec![crate::tr!(
                "바이너리 파일 ({kind}, {})",
                "Binary file ({kind}, {})",
                human_size(*size)
            )]
        }
        Preview::Empty => vec![crate::i18n::t("빈 파일", "Empty file").to_string()],
        Preview::Error(e) => vec![crate::tr!("오류: {e}", "Error: {e}")],
        Preview::Info(m) => vec![m.clone()],
        Preview::Picture(p) => vec![p.line()],
        Preview::Dir {
            files,
            dirs,
            total_size,
            truncated,
            errors,
        } => {
            let mut v = vec![
                crate::tr!(
                    "폴더 {dirs}개, 파일 {files}개",
                    "{dirs} folders, {files} files"
                ),
                crate::tr!("총 크기 {}", "Total size {}", human_size(*total_size)),
            ];
            if *errors > 0 {
                v.push(crate::tr!("읽지 못함 {errors}개", "{errors} unreadable"));
            }
            if *truncated {
                v.push(
                    crate::i18n::t(
                        "일부만 집계됨 (항목이 너무 많음)",
                        "Partial count (too many entries)",
                    )
                    .to_string(),
                );
            }
            v
        }
    }
}

/// The Dev-mode preview area.
pub(crate) fn draw_preview(frame: &mut Frame, area: Rect, pv: Option<&PreviewView>, theme: &Theme) {
    draw_preview_box(frame, area, pv, theme, None);
}

/// The preview on the whole screen (`f`): the bottom edge says what the
/// status line would.
pub(crate) fn draw_full_preview(
    frame: &mut Frame,
    area: Rect,
    pv: Option<&PreviewView>,
    theme: &Theme,
    said: &str,
) {
    draw_preview_box(frame, area, pv, theme, Some(said));
}

fn draw_preview_box(
    frame: &mut Frame,
    area: Rect,
    pv: Option<&PreviewView>,
    theme: &Theme,
    said: Option<&str>,
) {
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let mut title = crate::i18n::t(" 미리보기", " Preview").to_string();
    if let Some(pv) = pv {
        if !pv.title.is_empty() {
            title.push_str(": ");
            title.push_str(&crate::search_view::clean(&pv.title));
        }
        if let PreviewBody::Ready(
            Preview::Text {
                truncated: true, ..
            }
            | Preview::Styled {
                truncated: true, ..
            },
        ) = pv.body
        {
            title.push_str(crate::i18n::t(" · 잘림", " · truncated"));
        }
    }
    title.push(' ');
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.preview_bg))
        .title(tail_width(&title, (area.width as usize).saturating_sub(2)))
        .style(base);
    let block = match said {
        Some(said) => {
            let room = (area.width as usize).saturating_sub(4);
            let said = fit_width(&crate::search_view::clean(said), room);
            block.title_bottom(format!(" {} ", said.trim_end()))
        }
        None => block,
    };
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(pv) = pv else {
        return;
    };
    let w = inner.width as usize;
    if let PreviewBody::Ready(Preview::Picture(p)) = pv.body {
        draw_picture(frame, inner, p, pv.truecolor, base);
        return;
    }
    if let PreviewBody::Ready(Preview::Styled { lines, .. }) = pv.body {
        let lines: Vec<Line> = lines
            .iter()
            .take(inner.height as usize)
            .map(|l| {
                let mut l = crate::ansi::clip_line(l, w);
                l.style = base;
                l
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let (text, style) = match pv.body {
        PreviewBody::Idle => return,
        PreviewBody::Loading => (
            vec![crate::i18n::t("읽는 중…", "Loading…").to_string()],
            base,
        ),
        PreviewBody::Ready(p @ Preview::Error(_)) => (preview_lines(p), base.fg(theme.error)),
        PreviewBody::Ready(p) => (preview_lines(p), base),
    };
    let lines: Vec<Line> = text
        .iter()
        .take(inner.height as usize)
        .map(|l| Line::styled(fit_width(l, w), style))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The text line of a picture and, where there is room for one, the picture
/// below it.
pub(crate) fn draw_picture(
    frame: &mut Frame,
    inner: Rect,
    picture: &std::sync::Arc<crate::picture::Picture>,
    truecolor: bool,
    base: Style,
) {
    let line = Line::styled(fit_width(&picture.line(), inner.width as usize), base);
    frame.render_widget(Paragraph::new(line), inner);
    if inner.width < 8 || inner.height < 3 {
        return;
    }
    let below = Rect {
        y: inner.y + 1,
        height: inner.height - 1,
        ..inner
    };
    let background = base.bg.unwrap_or(Color::Reset);
    let place = crate::picture::fit_in(
        picture.width,
        picture.height,
        below.width,
        below.height,
        crate::picture_layer::cell(),
    );
    let lines = crate::picture::cells_cached(picture, place, truecolor, background);
    if lines.is_empty() {
        return;
    }
    frame.render_widget(Paragraph::new(lines), below);
    // where a real picture can be laid over it
    let area = Rect {
        x: below.x + place.left,
        y: below.y + place.top,
        width: place.width as u16,
        height: place.height.div_ceil(2) as u16,
    };
    let background = if truecolor {
        background
    } else {
        crate::theme::to_256(background)
    };
    let area = area.intersection(below);
    crate::picture_layer::note(area, picture, background, frame.buffer_mut());
}

// ---- Classic (Mdir) screen ----

/// Rows of the Classic screen, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassicAreas {
    /// F2-F9 bar.
    pub fkeys: Rect,
    /// Each panel's path.
    pub path: Rect,
    pub top_line: Rect,
    /// The lists (each with its scroll bar).
    pub body: Rect,
    pub bottom_line: Rect,
    /// Counts and free space, a message, or the `:` line.
    pub status: Rect,
    /// The current entry, today, the clock, F1 / F10.
    pub info: Rect,
    /// The info column (HDIR-246): from the path row to the bottom line, at
    /// the right edge. The rows above are narrowed to the panels.
    pub third: Option<Rect>,
}

/// Rows around the Classic body.
const CLASSIC_FIXED: u16 = 6;

pub fn classic_areas(area: Rect) -> ClassicAreas {
    classic_areas_with(area, 0)
}

/// [`classic_areas`] with an info column `third_width` wide at the right
/// (0, or no room for it: none).
pub fn classic_areas_with(area: Rect, third_width: u16) -> ClassicAreas {
    let r = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);
    let mut a = ClassicAreas {
        fkeys: r[0],
        path: r[1],
        top_line: r[2],
        body: r[3],
        bottom_line: r[4],
        status: r[5],
        info: r[6],
        third: None,
    };
    if third_width > 0 && third_width < area.width {
        let main = area.width - third_width;
        let narrow = |r: Rect| Rect { width: main, ..r };
        a.third = Some(Rect {
            x: area.x + main,
            y: a.path.y,
            width: third_width,
            height: a.bottom_line.bottom().saturating_sub(a.path.y),
        });
        (a.path, a.top_line, a.body, a.bottom_line) = (
            narrow(a.path),
            narrow(a.top_line),
            narrow(a.body),
            narrow(a.bottom_line),
        );
    }
    a
}

/// Which panel (0 left, 1 right) a click at `(col, row)` lands in, given the
/// info column's width; None for anything but a panel's rows.
pub fn panel_at(area: Rect, third_width: u16, col: u16, row: u16) -> Option<usize> {
    let body = classic_areas_with(area, third_width).body;
    halves(body)
        .iter()
        .position(|h| h.contains(ratatui::layout::Position::new(col, row)))
}

/// The two panel columns of a row.
fn halves(r: Rect) -> [Rect; 2] {
    let left = r.width / 2;
    [
        Rect { width: left, ..r },
        Rect {
            x: r.x + left,
            width: r.width - left,
            ..r
        },
    ]
}

/// `rwxr-xr-x` of the low nine mode bits.
pub fn mode_text(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

/// What the current entry is, Mdir-style ("압축파일", "폴더", ...).
pub fn kind_text(e: &Entry, theme: &Theme) -> &'static str {
    use crate::i18n::t;
    match e.kind {
        EntryKind::Parent => return t("상위폴더", "Parent"),
        EntryKind::Dir => return t("폴더", "Folder"),
        EntryKind::Symlink { .. } => return t("링크", "Link"),
        _ => {}
    }
    match theme.group_for_ext(&e.name).map(|g| g.name.as_str()) {
        Some("archive") => t("압축파일", "Archive"),
        Some("image") => t("그림파일", "Image"),
        Some("doc") => t("문서", "Document"),
        Some("code") => t("소스", "Source"),
        Some("script") => t("배치파일", "Script"),
        Some("exec") => t("실행파일", "Program"),
        Some("binary") => t("바이너리", "Binary"),
        _ if e.kind == EntryKind::File && e.mode & 0o111 != 0 => t("실행파일", "Program"),
        _ => t("파일", "File"),
    }
}

/// Status row: `16 File  5 Dir  19.0M` and, for a local panel, the free
/// space (`188.7G(19%) free`); with a selection, its count and size instead.
pub fn classic_status(panel: &Panel) -> String {
    if panel.loading_visible() {
        return crate::i18n::t("읽는 중…", "Loading…").to_string();
    }
    let real = || panel.entries.iter().filter(|e| e.kind != EntryKind::Parent);
    let mut s = if panel.selected.is_empty() {
        let dirs = real().filter(|e| is_dirlike(e)).count();
        let files: Vec<&Entry> = real().filter(|e| !is_dirlike(e)).collect();
        let bytes: u64 = files.iter().map(|e| e.size).sum();
        format!("{} File  {dirs} Dir  {}", files.len(), human_size(bytes))
    } else {
        let sel: Vec<&Entry> = real()
            .filter(|e| panel.selected.contains(&e.os_name))
            .collect();
        let bytes: u64 = sel.iter().filter(|e| !is_dirlike(e)).map(|e| e.size).sum();
        format!("{} Selected  {}", sel.len(), human_size(bytes))
    };
    if panel.is_list()
        && let Some(e) = panel.current()
    {
        // the folder of the entry under the cursor, in full
        s.push_str(&format!("  {}", crate::feed::path_text(e)));
    }
    if let (Location::Local, Some((free, total))) = (&panel.location, panel.space) {
        let pct = (free as u128 * 100).checked_div(total as u128).unwrap_or(0);
        s.push_str(&format!("  {}({pct}%) free", human_size(free)));
    }
    s
}

/// The bottom bar: the current entry's kind, date, time and mode, today and
/// the clock, then the F1 / F10 slots.
fn info_line(
    view: &View,
    entry: Option<&Entry>,
    owners: &Owners,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let bar = Style::default()
        .fg(theme.fkey_label_fg)
        .bg(theme.fkey_label_bg);
    let key = Style::default()
        .fg(theme.key_fg_on(theme.fkey_label_bg))
        .bg(theme.fkey_label_bg);
    let sep = Style::default().fg(theme.bg).bg(theme.fkey_label_bg);
    let mut left: Vec<String> = Vec::new();
    let mut owner = None;
    if let Some(e) = entry {
        left.push(kind_text(e, theme).to_string());
        let when = (e.kind != EntryKind::Parent)
            .then_some(e.modified)
            .flatten()
            .and_then(|t| crate::clock::local(crate::clock::unix_secs(t)));
        if let Some(l) = when {
            left.push(l.short_date());
            left.push(format!("{:02}:{:02}", l.hour, l.minute));
        }
        if e.kind != EntryKind::Parent {
            left.push(mode_text(e.mode));
            owner = owners.of(e).and_then(crate::host_name::owner_label);
        }
    }
    let today = view.now.map_or_else(Vec::new, |now| {
        vec![
            now.short_date(),
            now.weekday_name().to_string(),
            format!("{}m", now.short_time()),
        ]
    });
    // F1 and F10, as `F1=도움`
    let hint = |i: usize| {
        view.fkeys
            .get(i)
            .filter(|(k, l)| !k.is_empty() && !l.is_empty())
            .map(|(k, l)| {
                let k = if k.chars().all(|c| c.is_ascii_digit()) {
                    format!("F{k}")
                } else {
                    k.clone()
                };
                (k, format!("={l}"))
            })
    };
    let hints: Vec<(String, String)> = [hint(0), hint(9)].into_iter().flatten().collect();
    let hints_w: usize = hints.iter().map(|(k, l)| 1 + k.width() + l.width()).sum();
    let mut spans = Vec::new();
    let mut used = 0;
    let room = width.saturating_sub(hints_w);
    for part in crate::host_name::info_cells(left, owner, today, room) {
        let piece = format!(" {part} ");
        if used + piece.width() + 1 > room {
            break;
        }
        used += piece.width() + 1;
        spans.push(Span::styled(piece, bar));
        spans.push(Span::styled("│", sep));
    }
    spans.push(Span::styled(" ".repeat(room.saturating_sub(used)), bar));
    used = room.saturating_sub(used) + used;
    for (k, l) in hints {
        if used + 1 + k.width() + l.width() > width {
            break;
        }
        used += 1 + k.width() + l.width();
        spans.push(Span::styled("│", sep));
        spans.push(Span::styled(k, key));
        spans.push(Span::styled(l, bar));
    }
    spans.push(Span::styled(" ".repeat(width.saturating_sub(used)), bar));
    Line::from(spans)
}

/// The cells of the computer's name and its load, each with its divider: the
/// bar's colours turned round (title on background) unless the config has its
/// own, so that they do not read as keys. A high load stands out as danger.
/// Beside them where the load is.
fn top_cells(
    top: &Top,
    width: usize,
    keys: &[(String, String)],
    theme: &Theme,
    icons: bool,
) -> (Vec<Span<'static>>, Option<std::ops::Range<usize>>) {
    let own = Style::default()
        .fg(top.colors.0.unwrap_or(theme.bg))
        .bg(top.colors.1.unwrap_or(theme.title));
    let alarm = Style::default()
        .fg(theme.danger_fg)
        .bg(theme.danger_bg)
        .add_modifier(Modifier::BOLD);
    let sep = Style::default().fg(theme.bg).bg(theme.fkey_label_bg);
    let pieces = |form| {
        top.load
            .map_or_else(Vec::new, |(load, style)| load.pieces(style, form))
    };
    let room = |form| pieces(form).iter().map(|(t, _)| t.width()).sum();
    let (name, form) = crate::host_name::cells_with_icons(top.host, room, width, keys, icons);
    let mut spans = Vec::new();
    let mut used = 0;
    if let Some(name) = name {
        used = name.width() + 1;
        spans.push(Span::styled(name, own));
        spans.push(Span::styled("│", sep));
    }
    let Some(form) = form else {
        return (spans, None);
    };
    for (text, hot) in pieces(form) {
        spans.push(Span::styled(text, if hot { alarm } else { own }));
    }
    spans.push(Span::styled("│", sep));
    (spans, Some(used..used + room(form)))
}

/// The columns for key and label in each of `n` slots of a bar `width` wide:
/// the divider takes a slot's last cell, and the last slot the remainder.
pub(crate) fn fkey_bodies(width: usize, n: usize) -> impl Iterator<Item = usize> {
    let slot = width / n.max(1);
    (0..n).map(move |i| match i + 1 == n {
        true => width - slot * i,
        false => slot.saturating_sub(1),
    })
}

/// Mdir's top bar: `2이름│3보기│…`, each slot a number and its label
/// with a divider between slots.
fn classic_fkey_line(
    width: usize,
    keys: &[(String, String)],
    off: &[bool],
    theme: &Theme,
) -> Line<'static> {
    let label = Style::default()
        .fg(theme.fkey_label_fg)
        .bg(theme.fkey_label_bg);
    let num = Style::default()
        .fg(theme.key_fg_on(theme.fkey_label_bg))
        .bg(theme.fkey_label_bg);
    let sep = Style::default().fg(theme.bg).bg(theme.fkey_label_bg);
    let mut spans = Vec::new();
    for (i, ((k, l), body)) in keys.iter().zip(fkey_bodies(width, keys.len())).enumerate() {
        let last = i + 1 == keys.len();
        let key_w = k.width().min(body);
        let off = off.get(i) == Some(&true);
        spans.push(Span::styled(
            fit_width(k, key_w),
            slot_style(num, off, theme),
        ));
        spans.push(Span::styled(
            fit_width(l, body - key_w),
            slot_style(label, off, theme),
        ));
        if !last && width >= keys.len() {
            spans.push(Span::styled("│", sep));
        }
    }
    Line::from(spans)
}

/// A one-column scroll bar: ▲ / ▼ ends and a thumb at the list position.
fn draw_scrollbar(
    frame: &mut Frame,
    r: Rect,
    total: usize,
    offset: usize,
    rows: usize,
    theme: &Theme,
) {
    let h = r.height as usize;
    if h == 0 || r.width == 0 {
        return;
    }
    let track = Style::default().fg(theme.status_bg).bg(theme.border);
    let arrow = Style::default()
        .fg(theme.key_fg_on(theme.border))
        .bg(theme.border);
    let mut cells: Vec<Line> = vec![Line::from(Span::styled(" ", track)); h];
    if h >= 3 {
        cells[0] = Line::from(Span::styled("▲", arrow));
        cells[h - 1] = Line::from(Span::styled("▼", arrow));
        let inner = h - 2;
        if total > rows && inner > 0 {
            let size = (inner * rows / total).clamp(1, inner);
            let span = total - rows;
            let pos = ((inner - size) * offset.min(span))
                .checked_div(span)
                .unwrap_or(0);
            for c in cells.iter_mut().skip(1 + pos).take(size) {
                *c = Line::from(Span::styled("█", track));
            }
        }
    }
    frame.render_widget(Paragraph::new(cells), r);
}

fn hline(width: u16, theme: &Theme) -> Paragraph<'static> {
    Paragraph::new("─".repeat(width as usize)).style(Style::default().fg(theme.border).bg(theme.bg))
}

/// The status row with `mark` at its right end, where the text leaves room
/// for it (the text is never cut for it).
fn with_mark(status: &str, mark: &str, width: usize) -> String {
    let text = format!(" {status}");
    let end = mark.width() + 1;
    if text.width() + 1 + end > width {
        return fit_width(&text, width);
    }
    format!("{}{mark} ", fit_width(&text, width - end))
}

/// The Classic status row with the current version (`vX.Y.Z`) and, when a
/// newer release is known, its update mark (`↑X.Y.Z`) at the right end.
/// Status text is never cut; if `vX.Y.Z ↑X.Y.Z` does not fit, falls back to
/// `↑X.Y.Z` alone, then to `status` alone.
fn status_with_version(status: &str, version: &str, update: Option<&str>, width: usize) -> String {
    let ver = format!("v{version}");
    let full = match update {
        Some(mark) => format!("{ver} {mark}"),
        None => ver,
    };
    let text_w = format!(" {status}").width();
    if text_w + 1 + full.width() < width {
        return with_mark(status, &full, width);
    }
    if let Some(mark) = update {
        return with_mark(status, mark, width);
    }
    fit_width(&format!(" {status}"), width)
}

/// [`draw`] with the computer named in front of the Classic F-key bar, and
/// owners in the bottom bar.
pub fn draw_hosted(frame: &mut Frame, view: &View, top: &Top, owners: &Owners) {
    draw_hosted_with_wiki(frame, view, top, owners, [None, None]);
}

/// [`draw_hosted`] with per-panel folder wiki marks (`[W]` / `[w]`).
pub fn draw_hosted_with_wiki(
    frame: &mut Frame,
    view: &View,
    top: &Top,
    owners: &Owners,
    wiki_marks: [Option<crate::wiki::MatchKind>; 2],
) {
    if view.mode != Mode::Classic {
        return draw_with_wiki(frame, view, wiki_marks);
    }
    draw_classic(frame, view, top, owners, wiki_marks)
}

/// The Classic (Mdir) screen.
fn draw_classic(
    frame: &mut Frame,
    view: &View,
    ahead: &Top,
    owners: &Owners,
    wiki_marks: [Option<crate::wiki::MatchKind>; 2],
) {
    let area = frame.area();
    let theme = view.theme;
    let a = classic_areas_with(area, view.third.map_or(0, |t| t.width));
    let w = area.width as usize;

    let top: Vec<(String, String)> = view.fkeys.iter().skip(1).take(8).cloned().collect();
    let (mut named, load) = top_cells(ahead, w, &top, theme, view.icons);
    if let (Some(at), Some((shown, _))) = (load, ahead.load) {
        shown.note_seen();
        let at = Rect {
            x: a.fkeys.x + at.start as u16,
            width: at.len() as u16,
            ..a.fkeys
        };
        spots::note(at.intersection(a.fkeys), Spot::Load);
    }
    let used: usize = named.iter().map(Span::width).sum();
    let off = view.fkeys_off.get(1..).unwrap_or_default();
    named.extend(classic_fkey_line(w - used, &top, off, theme).spans);
    frame.render_widget(Paragraph::new(Line::from(named)), a.fkeys);
    let mut x = used;
    for (slot, body) in top.iter().zip(fkey_bodies(w - used, top.len())) {
        note_slot(a.fkeys, x, body, slot);
        x += body + 1;
    }

    let path_style = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let path = panels_in(view, area.width, a.path);
    for i in 0..2 {
        // the half a preview covers has no path of its own to label
        let (r, covered) = match (path.panels[i], path.other) {
            (Some(r), _) => (r, false),
            (None, Place::Side(r)) => (r, true),
            (None, _) => continue,
        };
        if !covered {
            spots::note(r, Spot::Side(i));
        }
        let label = if covered {
            ""
        } else {
            crate::i18n::t("경로 ", "Path ")
        };
        let side = side_mark(path.label().filter(|_| i == view.active));
        // fixed in front: the path after it is cut from the left
        let star = path_mark(
            !covered && view.trash[i].is_none() && in_favorite(view.panels[i], view.favorites),
        );
        let wiki_kind = (!covered && view.trash[i].is_none())
            .then_some(wiki_marks[i])
            .flatten();
        let wiki = wiki_path_mark(wiki_kind);
        let room = (r.width as usize)
            .saturating_sub(side.width() + label.width() + star.width() + wiki.width() + 1);
        let mut marks = Vec::new();
        let place = match view.trash[i] {
            // the half the preview covers has no path to show
            _ if covered => {
                let title = view.preview.as_ref().map_or("", |p| p.title.as_str());
                let label = crate::i18n::t("빠른 보기", "Quick view");
                if title.is_empty() {
                    label.to_string()
                } else {
                    tail_width(&format!("{label}: {title}"), room)
                }
            }
            Some(tv) => trash_title(tv, room),
            None => {
                let keys = if i == view.active {
                    view.clear
                } else {
                    ClearKeys::default()
                };
                let (title, shown) = classic_title(view.panels[i], room, keys);
                marks = shown;
                title
            }
        };
        let mut style = path_style;
        if i == view.active {
            style = style.add_modifier(Modifier::BOLD);
        }
        let line = if wiki_kind == Some(crate::wiki::MatchKind::Inherited) {
            let lead = format!(" {side}{label}{star}");
            let used = lead.width() + wiki.width();
            if used <= r.width as usize {
                let tail = highlighted(
                    &fit_width(&place, (r.width as usize).saturating_sub(used)),
                    &marks,
                    mark_style(theme, theme.status_bg),
                );
                let mut spans = vec![
                    Span::styled(lead, style),
                    Span::styled(wiki, path_style.add_modifier(Modifier::DIM)),
                ];
                spans.extend(tail.spans);
                Line::from(spans)
            } else {
                highlighted(
                    &fit_width(
                        &format!(" {side}{label}{star}{wiki}{place}"),
                        r.width as usize,
                    ),
                    &marks,
                    mark_style(theme, theme.status_bg),
                )
            }
        } else {
            highlighted(
                &fit_width(
                    &format!(" {side}{label}{star}{wiki}{place}"),
                    r.width as usize,
                ),
                &marks,
                mark_style(theme, theme.status_bg),
            )
        };
        frame.render_widget(Paragraph::new(line).style(style), r);
    }
    frame.render_widget(hline(a.top_line.width, theme), a.top_line);
    frame.render_widget(hline(a.bottom_line.width, theme), a.bottom_line);
    if let (Some(r), Some(third)) = (a.third, view.third) {
        draw_third(frame, r, view, &third);
    }

    let rows = a.body.height as usize;
    let body = panels_in(view, area.width, a.body);
    for i in 0..2 {
        let r = match (body.panels[i], body.other) {
            (Some(r), _) => r,
            // Quick View: the preview takes the other half's place
            (None, Place::Side(r)) => {
                draw_preview(frame, r, view.preview.as_ref(), theme);
                continue;
            }
            (None, _) => continue,
        };
        let pt = view.panel_themes[i];
        let list = Rect {
            width: r.width.saturating_sub(1),
            ..r
        };
        let bar = Rect {
            x: r.x + list.width,
            width: r.width - list.width,
            ..r
        };
        let active = view.active == i;
        let (lines, total, cursor, scroll) = match view.trash[i] {
            Some(tv) => (
                trash_lines(tv, active, pt, list, view.icons),
                tv.entries.len(),
                tv.cursor,
                tv.scroll,
            ),
            None => {
                let p = view.panels[i];
                (
                    panel_lines(
                        p,
                        active,
                        view.assoc,
                        pt,
                        list,
                        RowLook {
                            favorites: view.favorites,
                            classic: Some(view.columns[i]),
                            icons: view.icons,
                        },
                    ),
                    p.entries.len(),
                    p.cursor,
                    p.scroll,
                )
            }
        };
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().fg(pt.fg).bg(pt.bg)),
            list,
        );
        note_panel(r, list, i, scroll);
        draw_scrollbar(
            frame,
            bar,
            total,
            visible_offset(cursor, scroll, rows),
            rows,
            theme,
        );
    }

    let active = view.active.min(1);
    let prompt = input_prompt(view, false);
    let (avail, line, cursor_col) = cmdline_window(view, a.status.width as usize, 1, &prompt);
    let _ = avail;
    let status = match (view.status, view.trash[active]) {
        _ if view.cmdline.is_some() => format!("{prompt}{line}"),
        (Some(s), _) => s.to_string(),
        (None, Some(tv)) => trash_status(tv),
        (None, None) => classic_status(view.panels[active]),
    };
    let row = if view.cmdline.is_none() {
        status_with_version(&status, crate::VERSION, view.update, w)
    } else {
        fit_width(&format!(" {status}"), w)
    };
    frame.render_widget(
        Paragraph::new(row).style(Style::default().fg(theme.status_fg).bg(theme.status_bg)),
        a.status,
    );
    let current = match view.trash[active] {
        Some(_) => None,
        None => view.panels[active].current(),
    };
    let info = info_line(view, current, owners, w, theme);
    let mut x = 0;
    for (i, span) in info.spans.iter().enumerate() {
        // `F1` and `=Help`
        let label = info
            .spans
            .get(i + 1)
            .and_then(|l| l.content.strip_prefix('='));
        if let Some(label) = label {
            let slot = (span.content.to_string(), label.to_string());
            note_slot(a.info, x, span.width() + 1 + label.width(), &slot);
        }
        x += span.width();
    }
    frame.render_widget(Paragraph::new(info), a.info);
    if view.cmdline.is_some() {
        let x = 1 + UnicodeWidthStr::width(prompt.as_str()) + cursor_col;
        let x = a.status.x + (x as u16).min(a.status.width.saturating_sub(1));
        frame.set_cursor_position((x, a.status.y));
    }
}

fn third_preview_empty(view: &View, commands_only: bool) -> bool {
    if view.quick || commands_only {
        return true;
    }
    match view.preview.as_ref().map(|pv| &pv.body) {
        None | Some(PreviewBody::Idle) | Some(PreviewBody::Ready(Preview::Empty)) => true,
        Some(_) => false,
    }
}

fn draw_wiki_box(frame: &mut Frame, area: Rect, wiki: &ThirdWiki, theme: &Theme) -> usize {
    if area.height == 0 || area.width == 0 {
        return 0;
    }
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let title = fit_width(wiki.title, (area.width as usize).saturating_sub(2));
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.bg))
        .title(title)
        .style(base);
    if let Some(note) = wiki.partial_note {
        let room = (area.width as usize).saturating_sub(4);
        let note = fit_width(note, room);
        block = block.title_bottom(Span::styled(
            format!(" {} ", note.trim_end()),
            Style::default().fg(theme.hidden).bg(theme.bg),
        ));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return 0;
    }
    let lines = wiki
        .doc
        .styled_lines_take(inner.width as usize, inner.height as usize, theme);
    let shown: Vec<Line<'static>> = lines
        .into_iter()
        .map(|l| crate::ansi::clip_line(&l, inner.width as usize))
        .collect();
    let count = shown.len();
    frame.render_widget(Paragraph::new(shown), inner);
    count
}

/// The info column: optional folder wiki on top (exact match always above
/// preview when room allows while keeping cursor preview priority; inherited
/// match only when the preview is empty), the preview, and the commands below.
fn draw_third(frame: &mut Frame, area: Rect, view: &View, third: &ThirdView) {
    let theme = view.theme;
    let commands = third.commands;
    let preview_empty = third_preview_empty(view, third.commands_only);
    let show_preview = !(view.quick || third.commands_only) && !preview_empty;
    let show_wiki = match third.wiki {
        Some(w) if w.kind == crate::wiki::MatchKind::Exact => true,
        Some(_) => preview_empty,
        None => false,
    };

    let cmd_rows = commands.len() as u16 + 2;
    let mut rest = area;
    match (show_wiki, third.wiki, show_preview) {
        (true, Some(wiki), false) => {
            // Only wiki + commands (remote panel, Quick View, or `..` / empty preview).
            let top_h = area
                .height
                .saturating_sub(cmd_rows)
                .max(area.height / 3)
                .min(area.height);
            let top = Rect {
                height: top_h,
                ..area
            };
            draw_wiki_box(frame, top, &wiki, theme);
            rest = Rect {
                y: area.y + top_h,
                height: area.height - top_h,
                ..area
            };
        }
        (true, Some(wiki), true) => {
            // Exact folder wiki on top (at most half of the upper area),
            // leaving at least half (and at least 5 rows) for the cursor preview.
            let top_total = area
                .height
                .saturating_sub(cmd_rows)
                .max(area.height * 3 / 5)
                .min(area.height);
            if top_total >= 9 {
                let inner_w = area.width.saturating_sub(2).max(1) as usize;
                let doc_lines = wiki.doc.md_lines(inner_w).len() as u16;
                let wiki_h = doc_lines
                    .saturating_add(2)
                    .clamp(4, (top_total / 2).max(4))
                    .min(top_total.saturating_sub(5));
                let prev_h = top_total - wiki_h;
                let wiki_rect = Rect {
                    height: wiki_h,
                    ..area
                };
                let prev_rect = Rect {
                    y: area.y + wiki_h,
                    height: prev_h,
                    ..area
                };
                draw_wiki_box(frame, wiki_rect, &wiki, theme);
                draw_preview(frame, prev_rect, view.preview.as_ref(), theme);
                rest = Rect {
                    y: area.y + top_total,
                    height: area.height - top_total,
                    ..area
                };
            } else {
                // Screen too short for 3 boxes: cursor preview takes priority.
                let top_h = area
                    .height
                    .saturating_sub(cmd_rows)
                    .max(area.height / 3)
                    .min(area.height);
                let top = Rect {
                    height: top_h,
                    ..area
                };
                draw_preview(frame, top, view.preview.as_ref(), theme);
                rest = Rect {
                    y: area.y + top_h,
                    height: area.height - top_h,
                    ..area
                };
            }
        }
        _ => {
            if !(view.quick || third.commands_only) {
                let top_h = area
                    .height
                    .saturating_sub(cmd_rows)
                    .max(area.height / 3)
                    .min(area.height);
                let top = Rect {
                    height: top_h,
                    ..area
                };
                draw_preview(frame, top, view.preview.as_ref(), theme);
                rest = Rect {
                    y: area.y + top_h,
                    height: area.height - top_h,
                    ..area
                };
            }
        }
    }
    if rest.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let title = crate::i18n::t(" 명령 ", " Commands ");
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border).bg(theme.bg))
        .title(title)
        .style(base);
    let inner = block.inner(rest);
    frame.render_widget(block, rest);
    let key_w = commands
        .iter()
        .map(|(k, _)| k.width())
        .max()
        .unwrap_or(0)
        .min((inner.width as usize) / 2);
    let key_style = Style::default().fg(theme.key_fg_on(theme.bg)).bg(theme.bg);
    let lines: Vec<Line> = commands
        .iter()
        .take(inner.height as usize)
        .map(|(k, l)| {
            let k = fit_width(k, key_w);
            let room = (inner.width as usize).saturating_sub(key_w + 2);
            Line::from(vec![
                Span::styled(format!(" {k}"), key_style),
                Span::styled(format!(" {}", fit_width(l, room)), base),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// What leads the input line: `: ` (`> ` in the boxed layout) for the
/// command line, `필터: ` for the quick filter.
fn input_prompt(view: &View, boxed: bool) -> String {
    match view.cmdline {
        Some((_, _, Some(label))) => format!("{label}: "),
        _ if boxed => "> ".into(),
        _ => ": ".into(),
    }
}

/// The visible part of the `:` line in a row `width` wide that starts with
/// `lead` cells and `prompt`: (room, text, cursor column within the text).
fn cmdline_window(view: &View, width: usize, lead: usize, prompt: &str) -> (usize, String, usize) {
    let avail = width.saturating_sub(lead + UnicodeWidthStr::width(prompt));
    let (line, col) = view.cmdline.map_or((String::new(), 0), |(v, c, _)| {
        let start = crate::dialog::input_window_start(v, c, avail);
        let before: usize = v
            .chars()
            .skip(start)
            .take(c.saturating_sub(start))
            .map(|ch| ch.width().unwrap_or(0))
            .sum();
        (v.chars().skip(start).collect(), before)
    });
    (avail, line, col)
}

#[cfg(test)]
mod rule_tests {
    use super::*;

    #[test]
    fn a_rule_is_looked_up_by_the_file_name_not_the_path_of_a_found_entry() {
        let rule = crate::assoc::AssocRule {
            ext: None,
            glob: Some("d*".into()),
            cmd: "cat {}".into(),
            wait: false,
            background: false,
            name: None,
        };
        let (table, _) = AssocTable::from_rules(vec![rule]);
        let mk = |name: &str, os: &str| Entry {
            name: name.into(),
            os_name: os.into(),
            kind: EntryKind::File,
            size: 0,
            modified: None,
            mode: 0,
            hidden: false,
            extra: Default::default(),
        };
        assert!(has_rule(&mk("data.txt", "data.txt"), &table));
        assert!(
            !has_rule(&mk("README", "dir/README"), &table),
            "the folder is not the file"
        );
    }
}

#[cfg(test)]
mod tests {
    /// Layout of the tests that check the shared list styles: the boxed
    /// panels (Dev). Classic has its own tests below.
    const BOXED: Mode = Mode::Dev;
    use super::*;
    use crate::keymap::{Context, Keymap};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::fs;
    use std::path::PathBuf;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    #[test]
    fn a_wide_letter_cut_by_an_edge_lets_nothing_move_up() {
        let red = Style::default().fg(Color::Red);
        let line = Line::from(vec![
            Span::raw("한글"),
            Span::styled("ab", red),
            Span::raw("c"),
        ]);
        let shown = |from, width| -> String {
            let spans = window_spans(&line, from, width, Style::default());
            spans.iter().map(|s| s.content.as_ref()).collect()
        };
        assert_eq!(shown(0, 9), "한글abc  ");
        assert_eq!(shown(0, 5), "한글a");
        assert_eq!(shown(0, 3), "한 ", "`a` does not take the place");
        assert_eq!(shown(1, 5), " 글ab");
        assert_eq!(shown(3, 3), " ab");
        assert_eq!(shown(9, 2), "  ");
        assert_eq!(shown(0, 0), "");
    }

    #[test]
    fn fit_width_never_splits_grapheme_clusters() {
        // ZWJ emoji (2 cols), VS16 heart (2 cols), e + combining acute (1 col)
        let zwj = "👩\u{200d}💻";
        assert_eq!(fit_width(&format!("{zwj}ab"), 3), format!("{zwj}…"));
        assert_eq!(fit_width(zwj, 3), format!("{zwj} "));
        // width 2 for "a" + 2-wide cluster does not fit in 2 columns: cut before it
        assert_eq!(fit_width(&format!("a{zwj}"), 2), "a…");
        let heart = "❤\u{fe0f}";
        assert_eq!(
            fit_width(&format!("{heart}{heart}{heart}"), 5),
            format!("{heart}{heart}…")
        );
        let e = "e\u{301}";
        assert_eq!(fit_width(&format!("{e}{e}{e}{e}"), 3), format!("{e}{e}…"));
        assert_eq!(fit_width(&format!("{e}{e}"), 4), format!("{e}{e}  "));
        assert_eq!(fit_width("한글한글", 5), "한글…");
    }

    #[test]
    fn tail_width_never_splits_grapheme_clusters() {
        let zwj = "👩\u{200d}💻";
        assert_eq!(tail_width(&format!("ab{zwj}"), 3), format!("…{zwj}"));
        assert_eq!(tail_width(zwj, 1), "…");
        let e = "e\u{301}";
        assert_eq!(tail_width(&format!("{e}{e}{e}{e}"), 3), format!("…{e}{e}"));
        assert_eq!(tail_width("가나다라", 5), "…다라");
    }

    #[test]
    fn fit_width_truncates_ascii() {
        assert_eq!(fit_width("abcdefgh", 5), "abcd…");
    }

    #[test]
    fn fit_width_pads_exact() {
        assert_eq!(fit_width("ab", 5), "ab   ");
        assert_eq!(fit_width("abcde", 5), "abcde");
        assert_eq!(fit_width("abc", 0), "");
    }

    #[test]
    fn fit_width_korean() {
        let r = fit_width("한글파일.txt", 6);
        assert_eq!(r.width(), 6);
        assert_eq!(r, "한글… ");
        assert_eq!(fit_width("한글", 5).width(), 5);
    }

    #[test]
    fn visible_offset_cases() {
        assert_eq!(visible_offset(10, 0, 5), 6);
        assert_eq!(visible_offset(2, 5, 5), 2);
        assert_eq!(visible_offset(7, 5, 5), 5);
        assert_eq!(visible_offset(3, 2, 0), 0);
    }

    #[test]
    fn human_size_format() {
        assert_eq!(human_size(10), "10B");
        assert_eq!(human_size(1536), "1.5K");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0M");
        assert_eq!(human_size(2_000_000_000_000), "1.8T");
    }

    fn render(a: &Panel, b: &Panel, active: usize, status: Option<&str>, w: u16, h: u16) -> Buffer {
        render_in(BOXED, a, b, active, status, w, h)
    }

    fn render_in(
        mode: Mode,
        a: &Panel,
        b: &Panel,
        active: usize,
        status: Option<&str>,
        w: u16,
        h: u16,
    ) -> Buffer {
        render_icons(mode, false, a, b, active, status, w, h)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_icons(
        mode: Mode,
        icons: bool,
        a: &Panel,
        b: &Panel,
        active: usize,
        status: Option<&str>,
        w: u16,
        h: u16,
    ) -> Buffer {
        let d = Columns::default_set();
        render_cols(mode, icons, [&d, &d], a, b, active, status, w, h)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_cols(
        mode: Mode,
        icons: bool,
        columns: [&Columns; 2],
        a: &Panel,
        b: &Panel,
        active: usize,
        status: Option<&str>,
        w: u16,
        h: u16,
    ) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns,
            third: None,
            favorites: None,
            panels: [a, b],
            active,
            status,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    fn render_in_themed(
        mode: Mode,
        a: &Panel,
        b: &Panel,
        active: usize,
        theme: &Theme,
        w: u16,
        h: u16,
    ) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let d = Columns::default_set();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&d, &d],
            third: None,
            favorites: None,
            panels: [a, b],
            active,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme,
            panel_themes: [theme, theme],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    fn render_cmdline(mode: Mode, text: &str, cursor: usize, w: u16) -> (Buffer, (u16, u16)) {
        render_input(mode, (text, cursor, None), w)
    }

    fn render_input(
        mode: Mode,
        input: (&str, usize, Option<&str>),
        w: u16,
    ) -> (Buffer, (u16, u16)) {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let mut t = Terminal::new(TestBackend::new(w, 24)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [&pa, &pb],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: Some(input),
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        let pos = t.get_cursor_position().unwrap();
        (t.backend().buffer().clone(), (pos.x, pos.y))
    }

    #[test]
    fn the_filter_input_line_is_labeled_and_the_cursor_follows_the_text() {
        for mode in [Mode::Classic, Mode::Dev] {
            let (buf, (cx, cy)) = render_input(mode, ("한글.rs", 5, Some("필터")), 60);
            let r = row(&buf, cy);
            let packed: String = r.chars().filter(|c| *c != ' ').collect();
            assert!(packed.contains("필터:한글.rs"), "{mode:?}: {r:?}");
            // after `한글.rs`: label 4 cells + ": " 2 + 7, plus the lead
            let lead = if mode == Mode::Dev { 0 } else { 1 };
            assert_eq!((cx, cy), (4 + 2 + 7 + lead, cy), "{mode:?}");
        }
    }

    #[test]
    fn a_panel_title_shows_the_filter_after_the_sort() {
        let (a, _) = setup();
        let mut pa = Panel::new(a.path());
        pa.set_sort(crate::panel::Sort {
            key: crate::panel::SortKey::Size,
            reverse: false,
        });
        pa.set_filter("rs;*.md");
        let t = title_for(&pa, 200);
        let f = crate::i18n::t("필터", "filter");
        assert!(t.ends_with(&format!(" [{f}: rs;*.md]")), "{t}");
        assert!(t.contains("[크기↓]") || t.contains("[Size↓]"), "{t}");
        pa.clear_filter();
        assert!(!title_for(&pa, 200).contains(f));
    }

    #[test]
    fn a_title_names_the_keys_that_clear_where_there_is_room() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let (a, _) = setup();
            let mut pa = Panel::new(a.path());
            pa.cwd = std::path::PathBuf::from("/srv/some/long/folder/of/a/project");
            pa.set_sort(crate::panel::Sort {
                key: crate::panel::SortKey::Size,
                reverse: false,
            });
            pa.set_filter("rs");
            let keys = ClearKeys {
                filter: Some("Esc"),
                sort: Some("\\ s x"),
            };
            let at = |width| title_with(&pa, width, keys).0;
            let whole = at(100);
            assert!(
                whole.ends_with(" [크기↓ · \\ s x 해제] [필터: rs · Esc 해제]"),
                "{whole}"
            );
            // the whole place counts more than the words beside the keys
            let place = title_for(&pa, 200);
            let place = &place[..place.find(" [").unwrap()];
            let marks = " [크기↓ \\sx] [필터: rs Esc]";
            assert_eq!(at(place.width() + 42), format!("{place}{marks}"));
            // it keeps its room, and the keys give way first
            for (width, marks, room) in [
                (39, " [크기↓ \\sx] [필터: rs Esc]", PLACE_CELLS),
                // Esc is named longer than the keys of the order
                (38, " [크기↓] [필터: rs Esc]", PLACE_CELLS),
                (31, " [크기↓] [필터: rs Esc]", PLACE_CELLS_LESS),
                (30, " [크기↓] [필터: rs]", PLACE_CELLS_LESS),
            ] {
                let t = at(width);
                assert!(t.ends_with(marks) && t.width() <= width, "{width}: {t}");
                let place = t.strip_suffix(marks).unwrap();
                assert!(place.width() >= room, "{width}: {t}");
            }
            // half of 80 columns, with one of them
            pa.clear_filter();
            assert!(title_with(&pa, 33, keys).0.ends_with(" [크기↓ \\sx]"));
            // a short place needs less
            pa.set_filter("rs");
            pa.cwd = std::path::PathBuf::from("/etc");
            let t = title_with(&pa, 33, keys).0;
            assert_eq!(t, "/etc [크기↓ \\sx] [필터: rs Esc]");
            // a long filter does not take the place's room
            pa.set_filter("*.first;*.second;*.third");
            let t = title_with(&pa, 33, keys).0;
            assert!(t.starts_with("/etc ") && t.ends_with("third Esc]"), "{t}");
            let t = title_with(&pa, 30, keys).0;
            assert!(t.starts_with("/etc ") && t.ends_with("ird Esc]"), "{t}");
        });
    }

    #[test]
    fn a_mark_can_be_read_in_every_theme() {
        use crate::compare_view::contrast;
        for name in crate::theme::builtin_names() {
            let theme = crate::theme::builtin(name).unwrap();
            for line in [theme.bg, theme.status_bg] {
                let style = mark_style(&theme, line);
                let (fg, bg) = (style.fg.unwrap(), style.bg.unwrap());
                assert!(contrast(fg, bg).is_none_or(|c| c >= 4.5), "{name}");
                assert!(contrast(bg, line).is_none_or(|c| c >= 1.5), "{name}");
            }
        }
        // the terminal's own background is of no known colour
        let mut own = th();
        own.bg = Color::Reset;
        assert_eq!(mark_style(&own, own.bg).fg, Some(Color::Black));
        own.selected = Color::Reset;
        let style = mark_style(&own, own.bg);
        assert!(style.add_modifier.contains(Modifier::REVERSED));
        // a theme whose selected rows have the colour of the line
        let mut same = th();
        same.selected = same.status_bg;
        assert_ne!(mark_style(&same, same.status_bg).bg, Some(same.status_bg));
    }

    #[test]
    fn a_mark_is_highlighted_also_when_it_is_cut() {
        let hot_style = mark_style(&th(), th().status_bg);
        let marks = vec!["[Size↓]".to_string(), "[filter: rs]".to_string()];
        let hot = |line: &str| -> Vec<String> {
            let line = highlighted(line, &marks, hot_style);
            assert!(line.spans.iter().all(|s| !s.content.contains('\n')));
            (line.spans.iter())
                .filter(|s| s.style == hot_style)
                .map(|s| s.content.to_string())
                .collect()
        };
        // the folder has the name of the mark
        assert_eq!(hot("/x/[Size↓] [Size↓] [filter: rs]  "), marks);
        assert_eq!(hot("…ize↓] [filter: rs]"), ["ize↓]", "[filter: rs]"]);
        assert_eq!(hot("…ter: rs]"), ["ter: rs]"]);
        assert!(hot("/x/y").is_empty());
        let line = highlighted("/x/[Size↓] [Size↓] [filter: rs]  ", &marks, hot_style);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "/x/[Size↓] [Size↓] [filter: rs]  ");
    }

    #[test]
    fn a_title_hints_at_a_filter_that_is_not_a_valid_rule() {
        let (a, _) = setup();
        let mut pa = Panel::new(a.path());
        pa.set_filter(">1");
        assert!(!title_for(&pa, 200).contains("확인") && !title_for(&pa, 200).contains("check"));
        pa.set_filter(">1Q");
        let t = title_for(&pa, 200);
        assert!(
            t.contains(">1Q") && (t.contains("(조건 확인)") || t.contains("(check condition)")),
            "{t}"
        );
    }

    #[test]
    fn cmdline_long_input_scrolls_to_keep_cursor_visible_both_modes() {
        let text = "0123456789".repeat(8); // 80 cols, window is narrower
        for mode in [Mode::Classic, Mode::Dev] {
            let (buf, (cx, cy)) = render_cmdline(mode, &text, text.len(), 40);
            assert!(cx < 40, "{mode:?}: cursor on screen, x={cx}");
            let r = row(&buf, cy);
            assert!(r.contains("789"), "{mode:?}: tail visible: {r:?}");
            assert!(!r.contains("0123456789 0123"), "{mode:?}");
            assert!(
                r.contains("> ") || r.contains(": "),
                "{mode:?}: prompt kept: {r:?}"
            );
            // cursor sits right after the last shown char
            let shown = r.trim_end();
            assert_eq!(
                cx as usize,
                UnicodeWidthStr::width(shown),
                "{mode:?}: {r:?}"
            );
        }
    }

    #[test]
    fn cmdline_korean_cursor_positions_with_scrolling() {
        let text = "가나다라마바사아자차카타파하".repeat(2); // 28 chars, 56 cols
        let n = text.chars().count();
        for mode in [Mode::Classic, Mode::Dev] {
            for cursor in [0, 3, 10, n - 1, n] {
                let (buf, (cx, cy)) = render_cmdline(mode, &text, cursor, 30);
                assert!(cx < 30, "{mode:?} c={cursor}: x={cx}");
                let r = row(&buf, cy);
                // the char under the cursor is exactly at cx
                if cursor < n {
                    let c = text.chars().nth(cursor).unwrap().to_string();
                    assert_eq!(buf[(cx, cy)].symbol(), c, "{mode:?} c={cursor}: {r:?}");
                }
            }
        }
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    fn setup() -> (tempfile::TempDir, tempfile::TempDir) {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        fs::create_dir(a.path().join("sub")).unwrap();
        fs::write(a.path().join("f1.txt"), "hello").unwrap();
        fs::write(a.path().join("f2.txt"), "hello").unwrap();
        fs::create_dir(b.path().join("sub")).unwrap();
        (a, b)
    }

    #[test]
    fn draw_basic_layout() {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let buf = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            render_in(Mode::Classic, &pa, &pb, 0, None, 100, 24)
        });
        let all: String = (0..24).map(|y| row(&buf, y)).collect();
        // F2-F9 on top, F1 / F10 at the bottom
        assert!(row(&buf, 0).contains("5Copy") && !row(&buf, 0).contains("Quit"));
        assert!(row(&buf, 1).starts_with(" Path "), "{}", row(&buf, 1));
        assert!(row(&buf, 2).starts_with("──"));
        assert!(all.contains("[ SubDir ]"));
        assert!(all.contains("[ UpDir ]"));
        assert!(row(&buf, 21).starts_with("──"));
        assert!(
            row(&buf, 22).starts_with(" 2 File  1 Dir  10B  "),
            "{}",
            row(&buf, 22)
        );
        assert!(row(&buf, 22).contains(") free"), "{}", row(&buf, 22));
        assert!(row(&buf, 23).contains("F1=Help"), "{}", row(&buf, 23));
        assert!(row(&buf, 23).ends_with("F10=Quit"), "{}", row(&buf, 23));
    }

    #[test]
    fn titles_present() {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let buf = render(&pa, &pb, 0, None, 250, 24);
        let top = row(&buf, 1);
        // the home part may show as `~`
        for d in [&a, &b] {
            let name = d.path().file_name().unwrap().to_string_lossy();
            assert!(top.contains(&*name), "{top}");
        }
    }

    #[test]
    fn cursor_only_in_active_panel() {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let buf = render(&pa, &pb, 0, None, 80, 24);
        assert_eq!(buf[(5, 2)].bg, th().cursor_bg);
        assert_ne!(buf[(45, 2)].bg, th().cursor_bg);
        let buf = render(&pa, &pb, 1, None, 80, 24);
        assert_ne!(buf[(5, 2)].bg, th().cursor_bg);
        assert_eq!(buf[(45, 2)].bg, th().cursor_bg);
    }

    #[test]
    fn custom_status_and_error() {
        let (a, b) = setup();
        let mut pa = Panel::new(a.path());
        pa.error = Some("boom failure".into());
        let pb = Panel::new(b.path());
        for mode in [Mode::Classic, BOXED] {
            let buf = render_in(mode, &pa, &pb, 0, Some("custom msg"), 80, 24);
            assert!(row(&buf, 22).contains("custom msg"), "{mode:?}");
            let last = if mode == Mode::Classic { 20 } else { 13 };
            assert!(row(&buf, last).contains("boom failure"), "{mode:?}");
        }
    }

    fn fixed_panel(cwd: &str, names: &[(&str, EntryKind, u64)]) -> Panel {
        let mut entries = vec![Entry {
            name: "..".into(),
            os_name: "..".into(),
            kind: EntryKind::Parent,
            size: 0,
            modified: None,
            mode: 0,
            hidden: false,
            extra: Default::default(),
        }];
        for (n, kind, size) in names {
            entries.push(Entry {
                name: (*n).into(),
                os_name: (*n).into(),
                kind: kind.clone(),
                size: *size,
                modified: None,
                mode: 0o644,
                hidden: false,
                extra: Default::default(),
            });
        }
        Panel {
            location: Default::default(),
            cwd: cwd.into(),
            entries,
            all: Vec::new(),
            filter: None,
            filter_now: std::time::SystemTime::now(),
            editing: false,
            cursor: 0,
            scroll: 0,
            show_hidden: false,
            selected: Default::default(),
            error: None,
            loading: None,
            reload_after_load: false,
            focus_missed: None,
            space: None,
            env_file: None,
            shown_load: None,
            col_set: 0,
            marks: Default::default(),
            listing_gen: 0,
            removed: None,
            sort: Default::default(),
        }
    }

    #[test]
    fn full_buffer_snapshot_60x12() {
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("src", EntryKind::Dir, 0),
                ("a.txt", EntryKind::File, 5),
                ("b.bin", EntryKind::File, 1536),
            ],
        );
        pa.selected.insert("b.bin".into());
        let pb = fixed_panel("/tmp/b", &[("docs", EntryKind::Dir, 0)]);
        let buf = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            render_in(Mode::Classic, &pa, &pb, 0, None, 60, 12)
        });
        let got: Vec<String> = (0..12).map(|y| row(&buf, y)).collect();
        let status_row = status_with_version("1 Selected  1.5K", crate::VERSION, None, 60);
        let expected = [
            "2Rena…│3View │4Edit │5Copy │6Move │7Mkdir│8Del  │9Menu",
            " Path /tmp/a                   Path /tmp/b",
            &"─".repeat(60),
            "..                  [ UpDir ]▲..                  [ UpDir ]▲",
            "src                [ SubDir ] docs               [ SubDir ]",
            "a              txt         5B",
            "*b             bin       1.5K",
            "",
            "                             ▼                             ▼",
            &"─".repeat(60),
            status_row.as_str(),
            " Parent │                                  │F1=Help│F10=Quit",
        ]
        .map(|l| fit_width(l, 60));
        assert_eq!(got.join("\n"), expected.join("\n"));

        // cursor row, folder, selection (red `*` + yellow name) and the scroll bar
        assert_eq!(buf[(2, 3)].bg, th().cursor_bg);
        assert_eq!(buf[(2, 3)].fg, th().cursor_fg);
        assert_eq!(buf[(2, 4)].fg, th().dir);
        assert_eq!(buf[(2, 4)].bg, th().bg);
        assert_eq!(buf[(0, 6)].symbol(), "*");
        assert_eq!(buf[(0, 6)].fg, th().error);
        assert!(buf[(0, 6)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(1, 6)].fg, th().selected);
        assert!(buf[(1, 6)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(29, 5)].bg, th().border, "scroll bar track");
        assert_eq!(buf[(29, 3)].fg, th().fkey_num_fg, "scroll bar arrow");
        // only the active panel has a cursor row
        assert_ne!(buf[(32, 3)].bg, th().cursor_bg);
        // bars: cyan key bar with yellow numbers, gray path and status
        assert_eq!(buf[(0, 0)].fg, th().fkey_num_fg);
        assert_eq!(buf[(1, 0)].bg, th().fkey_label_bg);
        assert_eq!(buf[(3, 1)].bg, th().status_bg);
        assert_eq!(buf[(3, 10)].bg, th().status_bg);
        assert_eq!(buf[(5, 2)].fg, th().border, "cyan line");
    }

    // ---- HDIR-175: git badges ----

    fn with_badges(mut p: Panel, items: &[(&str, crate::gitstat::Badge)]) -> Panel {
        use crate::fetcher::{FetchResult, Fetched};
        let names: Vec<std::ffi::OsString> = p.entries.iter().map(|e| e.os_name.clone()).collect();
        p.marks.plan(&p.cwd, 1, &names);
        p.marks.apply(FetchResult {
            key: 0,
            dir: p.cwd.clone(),
            generation: 1,
            fetched: Fetched {
                notes: items.iter().map(|(n, b)| ((*n).into(), *b)).collect(),
                complete: true,
                active: true,
                label: Some("main".into()),
                pieces: Vec::new(),
                note: None,
            },
        });
        p
    }

    fn badge_panels() -> (Panel, Panel) {
        let pa = fixed_panel(
            "/tmp/a",
            &[
                ("src", EntryKind::Dir, 0),
                ("a.txt", EntryKind::File, 5),
                ("b.bin", EntryKind::File, 1536),
                ("c.log", EntryKind::File, 1),
            ],
        );
        (pa, fixed_panel("/tmp/b", &[("docs", EntryKind::Dir, 0)]))
    }

    #[test]
    fn badges_sit_in_the_last_column_of_the_row() {
        use crate::gitstat::Badge;
        let (pa, pb) = badge_panels();
        let pa = with_badges(
            pa,
            &[
                ("src", Badge::Contains),
                ("a.txt", Badge::Modified),
                ("c.log", Badge::Ignored),
            ],
        );
        for mode in [Mode::Classic, BOXED] {
            let buf = render_in(mode, &pa, &pb, 1, None, 60, 14);
            let at = |needle: &str| {
                let y = row_with(&buf, needle);
                (y, cells(&buf, y, 28, 29))
            };
            assert_eq!(at("5B").1, "M", "{mode:?}");
            assert_eq!(at("1B").1, "·", "{mode:?}");
            // an entry without a badge keeps the column blank, the row its text
            let (y, b) = at("1.5K");
            assert_eq!(b, " ");
            assert!(row(&buf, y).contains("1.5K"));
            assert_eq!(buf[(28, row_with(&buf, "5B"))].fg, th().exec, "{mode:?}");
            assert!(
                buf[(28, row_with(&buf, " 1B"))]
                    .modifier
                    .contains(Modifier::DIM),
                "ignored is dim"
            );
        }
    }

    #[test]
    fn badges_snapshot_60x12() {
        use crate::gitstat::Badge;
        let (pa, pb) = badge_panels();
        let pa = with_badges(
            pa,
            &[
                ("src", Badge::Contains),
                ("a.txt", Badge::Modified),
                ("b.bin", Badge::Untracked),
                ("c.log", Badge::Ignored),
            ],
        );
        let buf = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            render_in(Mode::Classic, &pa, &pb, 1, None, 60, 12)
        });
        let got: Vec<String> = (3..8).map(|y| row(&buf, y)).collect();
        let expected = [
            "..                 [ UpDir ] ▲..                  [ UpDir ]▲",
            "src               [ SubDir ]● docs               [ SubDir ] ",
            "a             txt         5BM                               ",
            "b             bin       1.5K?                               ",
            "c             log         1B·                               ",
        ];
        assert_eq!(got.join("\n"), expected.join("\n"));
    }

    #[test]
    fn badges_snapshot_dev_mode_60x14() {
        use crate::gitstat::Badge;
        let (pa, pb) = badge_panels();
        let pa = with_badges(
            pa,
            &[
                ("src", Badge::Contains),
                ("a.txt", Badge::Modified),
                ("b.bin", Badge::Untracked),
                ("c.log", Badge::Ignored),
            ],
        );
        let buf = render_in(BOXED, &pa, &pb, 1, None, 60, 14);
        let marks: Vec<String> = ["<DIR>", "5B", "1.5K", " 1B"]
            .iter()
            .map(|n| cells(&buf, row_with(&buf, n), 20, 29))
            .collect();
        assert_eq!(marks, ["   <DIR>●", "      5BM", "    1.5K?", "      1B·"]);
    }

    #[test]
    fn the_cursor_row_keeps_its_colours_under_the_badge_in_classic_too() {
        use crate::gitstat::Badge;
        let (mut pa, pb) = badge_panels();
        pa.cursor = 2;
        let pa = with_badges(pa, &[("a.txt", Badge::Conflicted)]);
        let buf = render_in(Mode::Classic, &pa, &pb, 0, None, 60, 12);
        let y = row_with(&buf, "5B");
        assert_eq!(cells(&buf, y, 28, 29), "!");
        assert_eq!(buf[(28, y)].bg, th().cursor_bg);
        assert_eq!(buf[(28, y)].fg, th().cursor_fg);
        // the same row without the cursor shows the badge's own colour
        let buf = render_in(Mode::Classic, &pa, &pb, 1, None, 60, 12);
        assert_eq!(buf[(28, y)].fg, th().error);
        assert_eq!(buf[(28, y)].bg, th().bg);
    }

    #[test]
    fn very_narrow_panels_with_the_badge_column_do_not_panic() {
        use crate::gitstat::Badge;
        let (pa, _) = badge_panels();
        let pa = with_badges(pa, &[("a.txt", Badge::Modified), ("src", Badge::Contains)]);
        let theme = th();
        let assoc = AssocTable::default();
        let cols = Columns::default_set();
        for w in 0..=12u16 {
            for classic in [None, Some(&cols)] {
                for icons in [false, true] {
                    let area = Rect::new(0, 0, w, 8);
                    let look = RowLook {
                        favorites: None,
                        classic,
                        icons,
                    };
                    let lines = panel_lines(&pa, true, &assoc, &theme, area, look);
                    for l in &lines {
                        let width: usize = l.spans.iter().map(|s| s.content.width()).sum();
                        assert!(width <= w as usize, "w={w}: {width}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_title_names_the_branch_only_in_a_repository() {
        let (pa, _) = badge_panels();
        assert!(!title_for(&pa, 200).contains("(main)"));
        let pa = with_badges(pa, &[]);
        assert!(
            title_for(&pa, 200).ends_with(" (main)"),
            "{}",
            title_for(&pa, 200)
        );
        assert!(
            classic_title(&pa, 200, ClearKeys::default())
                .0
                .contains("(main)")
        );
    }

    fn with_pieces(p: Panel, pieces: &[&str]) -> Panel {
        use crate::fetcher::{FetchResult, Fetched};
        let mut p = p;
        p.marks.plan(&p.cwd, 1, &[]);
        p.marks.apply(FetchResult {
            key: 0,
            dir: p.cwd.clone(),
            generation: 1,
            fetched: Fetched {
                notes: Vec::new(),
                complete: true,
                active: true,
                label: Some("main".into()),
                pieces: pieces.iter().map(|s| s.to_string()).collect(),
                note: None,
            },
        });
        p
    }

    const BUSY: [&str; 7] = ["main", "⇡2", "⇣1", "+3", "!2", "?1", "~1"];

    #[test]
    fn the_title_shows_the_git_pieces_in_both_modes() {
        let (pa, pb) = badge_panels();
        let pa = with_pieces(pa, &BUSY);
        for mode in [Mode::Classic, BOXED] {
            let buf = render_in(mode, &pa, &pb, 0, None, 100, 14);
            let y = row_with(&buf, "(main");
            assert!(
                row(&buf, y).contains("/tmp/a (main ⇡2 ⇣1 +3 !2 ?1 ~1)"),
                "{}",
                row(&buf, y)
            );
        }
    }

    #[test]
    fn a_clean_repository_names_the_branch_and_nothing_else() {
        let (pa, pb) = badge_panels();
        let pa = with_pieces(pa, &["main"]);
        for mode in [Mode::Classic, BOXED] {
            let buf = render_in(mode, &pa, &pb, 0, None, 100, 14);
            let y = row_with(&buf, "(main");
            let row = row(&buf, y);
            assert!(row.contains("/tmp/a (main)"), "{row}");
            assert!(!row.contains(['⇡', '⇣', '+', '!', '?', '~']), "{row}");
        }
    }

    #[test]
    fn a_narrow_title_drops_the_pieces_from_the_end() {
        let (pa, _) = badge_panels();
        let pa = with_pieces(pa, &BUSY);
        for n in (1..=BUSY.len()).rev() {
            let want = format!("/tmp/a ({})", BUSY[..n].join(" "));
            assert_eq!(title_for(&pa, want.width()), want);
            if n > 1 {
                let less = format!("/tmp/a ({})", BUSY[..n - 1].join(" "));
                assert_eq!(title_for(&pa, want.width() - 1), less);
            }
        }
    }

    #[test]
    fn a_narrow_panel_keeps_the_branch_and_the_commits() {
        let (pa, pb) = badge_panels();
        let pa = with_pieces(pa, &BUSY);
        for mode in [Mode::Classic, BOXED] {
            // the screen narrows until the last count is gone
            let shown = (20..=100u16).rev().find_map(|w| {
                let buf = render_in(mode, &pa, &pb, 0, None, w, 14);
                let y = row_with(&buf, "(main");
                let line = row(&buf, y);
                (!line.contains("~1")).then_some(line)
            });
            let line = shown.expect("a width without the last count");
            assert!(line.contains("(main ⇡2 ⇣1 +3 !2 ?1)"), "{line}");
        }
    }

    #[test]
    fn a_long_place_keeps_half_of_a_narrow_title() {
        let (mut pa, pb) = badge_panels();
        pa.cwd = PathBuf::from("/srv/a-rather-long/folder/with/a/long/name/here");
        let pa = with_pieces(pa, &BUSY);
        // half of 40 is left to the path: `?1` and `~1` do not fit
        let got = title_for(&pa, 40);
        let git = " (main ⇡2 ⇣1 +3 !2)";
        assert!(got.starts_with('…') && got.ends_with(git), "{got}");
        assert_eq!(got.width(), 40);
        assert!(got.width() - git.width() >= 20, "{got}");
        // two panels of 40 columns each
        let buf = render_in(BOXED, &pa, &pb, 0, None, 80, 14);
        let line = row(&buf, row_with(&buf, "(main"));
        assert!(line.contains("name/here (main ⇡2 ⇣1 +3)"), "{line}");
    }

    #[test]
    fn a_long_place_is_cut_before_the_counts_are_dropped() {
        let (mut pa, _) = badge_panels();
        pa.cwd = PathBuf::from("/srv/a-rather-long/folder/name/here");
        let pa = with_pieces(pa, &BUSY);
        let git = format!(" ({})", BUSY.join(" "));
        // the narrowest title whose half is left beside all of it
        let width = 2 * git.width() - 1;
        let got = title_for(&pa, width);
        assert!(got.starts_with('…') && got.ends_with(&git), "{got}");
        assert_eq!(got.width(), width);
        // one cell less and the last count goes, not more of the place
        let got = title_for(&pa, width - 1);
        assert!(got.ends_with(" ?1)"), "{got}");
    }

    #[test]
    fn counts_that_are_partial_are_marked_where_the_note_does_not_fit() {
        let (pa, _) = badge_panels();
        let mut pa = with_pieces(pa, &["main", "?52113"]);
        pa.marks.apply(crate::fetcher::FetchResult {
            key: 0,
            dir: pa.cwd.clone(),
            generation: 1,
            fetched: crate::fetcher::Fetched {
                notes: Vec::new(),
                complete: true,
                active: true,
                label: Some("main".into()),
                pieces: vec!["main".into(), "?52113".into()],
                note: Some("3개 제외".into()),
            },
        });
        let full = "/tmp/a (main ?52113, 3개 제외)";
        assert_eq!(title_for(&pa, full.width()), full);
        let marked = "/tmp/a (main ?52113…)";
        assert_eq!(title_for(&pa, full.width() - 1), marked);
        assert_eq!(title_for(&pa, marked.width()), marked);
        // the count gives way: that there is more is still told
        assert_eq!(title_for(&pa, marked.width() - 1), "/tmp/a (main …)");
    }

    #[test]
    fn a_long_branch_is_shortened_and_stays() {
        let (pa, _) = badge_panels();
        let pa = with_pieces(pa, &["feature/very-long-branch-name", "+1"]);
        assert_eq!(title_for(&pa, 20), "/tmp/a (…ranch-name)");
    }

    #[test]
    fn no_width_makes_a_git_title_too_wide() {
        let (mut pa, pb) = badge_panels();
        pa.sort = crate::panel::Sort {
            key: crate::panel::SortKey::Size,
            ..Default::default()
        };
        pa.set_filter("a");
        let pa = with_pieces(pa, &BUSY);
        for width in 0..=80 {
            let t = title_for(&pa, width);
            assert!(t.width() <= width, "{width}: {t}");
            let (t, _) = classic_title(&pa, width, ClearKeys::default());
            assert!(t.width() <= width, "{width}: {t}");
        }
        for width in 0..=90 {
            for mode in [Mode::Classic, BOXED] {
                render_in(mode, &pa, &pb, 0, None, width, 14);
            }
        }
    }

    #[test]
    fn the_title_tells_what_git_left_out_and_gives_it_up_before_the_path() {
        use crate::fetcher::{FetchResult, Fetched};
        let (pa, _) = badge_panels();
        let place = title_for(&pa, 200);
        let with = |label: Option<&str>, note: &str| {
            let mut p = pa.clone();
            p.marks.plan(&p.cwd, 1, &[]);
            p.marks.apply(FetchResult {
                key: 0,
                dir: p.cwd.clone(),
                generation: 1,
                fetched: Fetched {
                    notes: Vec::new(),
                    complete: true,
                    active: true,
                    label: label.map(str::to_string),
                    pieces: Vec::new(),
                    note: Some(note.to_string()),
                },
            });
            p
        };
        let cells = |s: &str| unicode_width::UnicodeWidthStr::width(s);
        for (label, note, full, short) in [
            (Some("main"), "3개 제외", " (main, 3개 제외)", " (main …)"),
            (
                None,
                "git: 확인할 파일이 많음",
                " (git: 확인할 파일이 많음)",
                "",
            ),
        ] {
            let mut p = with(label, note);
            let full = format!("{place}{full}");
            assert_eq!(title_for(&p, cells(&full)), full);
            let short = format!("{place}{short}");
            assert_eq!(title_for(&p, cells(&full) - 1), short);
            // the Classic marker of the columns counts too
            p.col_set = 1;
            let marker = columns_marker(&p);
            let room = cells(&full) + cells(&marker);
            assert_eq!(
                classic_title(&p, room, ClearKeys::default()).0,
                format!("{full}{marker}")
            );
            assert_eq!(
                classic_title(&p, room - 1, ClearKeys::default()).0,
                format!("{short}{marker}")
            );
        }
    }

    #[test]
    fn a_folder_with_changes_shows_the_dot() {
        use crate::gitstat::Badge;
        let (pa, pb) = badge_panels();
        let pa = with_badges(pa, &[("src", Badge::Contains)]);
        let buf = render_in(BOXED, &pa, &pb, 1, None, 60, 14);
        assert_eq!(cells(&buf, row_with(&buf, "src"), 28, 29), "●");
    }

    #[test]
    fn without_badges_the_screen_is_byte_identical() {
        use crate::fetcher::{FetchResult, Fetched};
        let (pa, pb) = badge_panels();
        let plain: Vec<Buffer> = [Mode::Classic, BOXED]
            .iter()
            .map(|m| render_in(*m, &pa, &pb, 0, None, 60, 14))
            .collect();
        // git answered "not a repository": nothing may move
        let mut off = pa.clone();
        off.marks.plan(&off.cwd, 1, &[]);
        off.marks.apply(FetchResult {
            key: 0,
            dir: off.cwd.clone(),
            generation: 1,
            fetched: Fetched::<crate::gitstat::Badge>::inactive(),
        });
        for (i, m) in [Mode::Classic, BOXED].iter().enumerate() {
            let buf = render_in(*m, &off, &pb, 0, None, 60, 14);
            assert_eq!(buf, plain[i], "{m:?}");
        }
    }

    #[test]
    fn a_repository_without_changes_reserves_the_column_only_there() {
        let (pa, pb) = badge_panels();
        let a = with_badges(pa.clone(), &[]);
        let buf = render_in(BOXED, &a, &pb, 1, None, 60, 14);
        let plain = render_in(BOXED, &pa, &pb, 1, None, 60, 14);
        // the other panel is untouched
        for y in 0..14 {
            assert_eq!(cells(&buf, y, 30, 60), cells(&plain, y, 30, 60), "row {y}");
        }
        assert_eq!(cells(&buf, row_with(&buf, "5B"), 28, 29), " ");
    }

    #[test]
    fn selected_and_cursor_rows_keep_their_marks_with_a_badge() {
        use crate::gitstat::Badge;
        let (mut pa, pb) = badge_panels();
        pa.selected.insert("b.bin".into());
        pa.cursor = 2;
        let pa = with_badges(pa, &[("a.txt", Badge::Conflicted)]);
        let buf = render_in(BOXED, &pa, &pb, 0, None, 60, 14);
        let y = row_with(&buf, "1.5K");
        assert_eq!(cells(&buf, y, 1, 2), "*");
        assert_eq!(buf[(1, y)].fg, th().error);
        let y = row_with(&buf, "5B");
        assert_eq!(cells(&buf, y, 28, 29), "!");
        // the cursor row's colours reach the badge column too
        assert_eq!(buf[(28, y)].bg, th().cursor_bg);
        assert_eq!(buf[(28, y)].fg, th().cursor_fg);
    }

    // ---- HDIR-143: file-type icons ----

    fn icon_panels() -> (Panel, Panel) {
        let pa = fixed_panel(
            "/tmp/a",
            &[
                ("src", EntryKind::Dir, 0),
                ("main.rs", EntryKind::File, 5),
                ("a.zip", EntryKind::File, 1536),
                ("very_long_file_name.rs", EntryKind::File, 1),
                ("한글 파일.pdf", EntryKind::File, 1),
            ],
        );
        (pa, fixed_panel("/tmp/b", &[]))
    }

    fn row_with(buf: &Buffer, needle: &str) -> u16 {
        (0..buf.area.height)
            .find(|&y| row(buf, y).contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle}"))
    }

    #[test]
    fn dev_rows_show_icon_and_one_space_before_the_name() {
        let (pa, pb) = icon_panels();
        let buf = render_icons(BOXED, true, &pa, &pb, 0, None, 60, 20);
        let rows: Vec<String> = ["<UP-DIR>", "<DIR>", "5B", "1.5K"]
            .iter()
            .map(|n| cells(&buf, row_with(&buf, n), 1, 29))
            .collect();
        assert_eq!(
            rows,
            [
                " \u{e5fe} ..               <UP-DIR>",
                " \u{f07b} src                 <DIR>",
                " \u{e7a8} main.rs                5B",
                " \u{f410} a.zip                1.5K",
            ]
        );
        // a long name still truncates with an ellipsis and keeps the size column
        let y = row_with(&buf, "very_long");
        assert_eq!(cells(&buf, y, 1, 29), " \u{e7a8} very_long_file_…       1B");
        // Korean name: icon + wide chars stay inside the 19-cell name column
        let y = row_with(&buf, "pdf");
        assert_eq!(cells(&buf, y, 1, 29), " \u{f1c1} 한글 파일.pdf          1B");
        // the border is intact on every row
        for y in 0..14 {
            assert_eq!(buf[(29, y)].symbol().width(), 1, "row {y}");
        }
    }

    #[test]
    fn dev_icons_keep_the_entry_colors() {
        let (pa, pb) = icon_panels();
        let buf = render_icons(BOXED, true, &pa, &pb, 1, None, 60, 14);
        let y = row_with(&buf, "src");
        // glyph cell uses the folder color like the name does
        assert_eq!(buf[(2, y)].fg, th().dir);
        assert_eq!(buf[(4, y)].fg, th().dir);
    }

    #[test]
    fn classic_rows_show_icons_inside_the_name_column() {
        let (pa, pb) = icon_panels();
        let buf = render_icons(Mode::Classic, true, &pa, &pb, 0, None, 80, 20);
        let rows: Vec<String> = ["UpDir", "SubDir", "main", "1.5K", "very", "pdf"]
            .iter()
            .map(|n| (row_with(&buf, n), n))
            .map(|(y, _)| cells(&buf, y, 0, 24))
            .collect();
        assert_eq!(
            rows,
            [
                "\u{e5fe} ..          [ UpDir ] ",
                "\u{f07b} src        [ SubDir ] ",
                "\u{e7a8} main   rs          5B ",
                "\u{f410} a      zip       1.5K ",
                "\u{e7a8} very_~ rs          1B ",
                "\u{f1c1} 한글 ~ pdf         1B ",
            ]
        );
    }

    /// Text of the left panel's list rows `y0..y0 + n`, cells `0..w`.
    fn left_rows(buf: &Buffer, y0: u16, n: u16, w: u16) -> Vec<String> {
        (y0..y0 + n).map(|y| cells(buf, y, 0, w)).collect()
    }

    #[test]
    fn icons_off_renders_exactly_as_before() {
        // Literals captured from origin/main (5628b43) with the same panels.
        let (pa, pb) = icon_panels();
        let dev = render_icons(BOXED, false, &pa, &pb, 0, None, 60, 14);
        assert_eq!(
            left_rows(&dev, 2, 4, 30),
            [
                "│ ..                 <UP-DIR>│",
                "│ src                   <DIR>│",
                "│ main.rs                  5B│",
                "│ a.zip                  1.5K│",
            ]
        );
        let classic = render_icons(Mode::Classic, false, &pa, &pb, 0, None, 80, 14);
        assert_eq!(
            left_rows(&classic, 3, 4, 40),
            [
                "..            [ UpDir ]                ▲",
                "src          [ SubDir ]                 ",
                "main     rs          5B                 ",
                "a        zip       1.5K                 ",
            ]
        );
        for (mode, buf) in [(BOXED, &dev), (Mode::Classic, &classic)] {
            for y in 0..14 {
                assert!(
                    !row(buf, y)
                        .chars()
                        .any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c)),
                    "{mode:?} row {y}"
                );
            }
        }
    }

    #[test]
    fn dev_selected_row_puts_the_mark_before_the_icon_and_cjk_truncates() {
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("한글로만이루어진아주긴파일이름.pdf", EntryKind::File, 1),
                ("short.rs", EntryKind::File, 1),
            ],
        );
        pa.selected.insert("short.rs".into());
        pa.selected
            .insert("한글로만이루어진아주긴파일이름.pdf".into());
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_icons(BOXED, true, &pa, &pb, 1, None, 60, 14);
        let y = row_with(&buf, "short");
        assert_eq!(cells(&buf, y, 1, 29), "*\u{e7a8} short.rs               1B");
        // 19-cell name column: mark + icon + space + 7 wide chars + "…" (+1 pad)
        let y = row_with(&buf, "…");
        assert_eq!(cells(&buf, y, 1, 29), "*\u{f1c1} 한글로만이루어…        1B");
        // the right border and the size column are where they always are
        for y in [row_with(&buf, "short"), y] {
            assert_eq!(buf[(29, y)].symbol(), "│", "row {y}");
            assert_eq!(buf[(28, y)].symbol(), "B", "row {y}");
        }
    }

    #[test]
    fn selected_ps1_shows_red_asterisk_in_classic_and_dev_modes() {
        let theme = th();
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("plain.ps1", EntryKind::File, 10),
                ("picked.ps1", EntryKind::File, 20),
            ],
        );
        pa.selected.insert("picked.ps1".into());
        let pb = fixed_panel("/tmp/b", &[]);

        // Classic mode: both .ps1 files are yellow, so selected gets a red bold `*`
        let cbuf = render_in(Mode::Classic, &pa, &pb, 0, None, 60, 12);
        let y_plain = row_with(&cbuf, "plain");
        let y_picked = row_with(&cbuf, "picked");
        assert_eq!(cbuf[(0, y_plain)].symbol(), "p");
        assert_eq!(cbuf[(0, y_plain)].fg, theme.selected);
        assert_eq!(cbuf[(0, y_picked)].symbol(), "*");
        assert_eq!(cbuf[(0, y_picked)].fg, theme.error);
        assert!(cbuf[(0, y_picked)].modifier.contains(Modifier::BOLD));
        assert_eq!(cbuf[(1, y_picked)].symbol(), "p");
        assert_eq!(cbuf[(1, y_picked)].fg, theme.selected);

        // Dev mode: leading `*` is red bold, filename stays yellow
        let dbuf = render_in(Mode::Dev, &pa, &pb, 0, None, 60, 12);
        let dy = row_with(&dbuf, "picked.ps1");
        assert_eq!(dbuf[(1, dy)].symbol(), "*");
        assert_eq!(dbuf[(1, dy)].fg, theme.error);
        assert!(dbuf[(1, dy)].modifier.contains(Modifier::BOLD));
        assert_eq!(dbuf[(2, dy)].symbol(), "p");
        assert_eq!(dbuf[(2, dy)].fg, theme.selected);
    }

    #[test]
    fn selected_row_under_cursor_keeps_asterisk_readable() {
        let mut pa = fixed_panel("/tmp/a", &[("picked.ps1", EntryKind::File, 20)]);
        pa.selected.insert("picked.ps1".into());
        pa.cursor = 1; // cursor on picked.ps1
        let pb = fixed_panel("/tmp/b", &[]);

        // In `mdir`, cursor_bg == error (#FF5555), so `*` uses cursor_fg to stay visible
        let mdir = crate::theme::builtin("mdir").unwrap();
        let buf = render_in_themed(Mode::Classic, &pa, &pb, 0, &mdir, 60, 12);
        let y = row_with(&buf, "picked");
        assert_eq!(buf[(0, y)].symbol(), "*");
        assert_eq!(buf[(0, y)].bg, mdir.cursor_bg);
        assert_eq!(buf[(0, y)].fg, mdir.cursor_fg);
        assert_ne!(buf[(0, y)].fg, buf[(0, y)].bg);

        // every built-in theme: red where it can be read, else the row's colour
        for name in [
            "mdir",
            "mdir-blue",
            "mdir-red",
            "mdir-green",
            "dark",
            "light",
        ] {
            let full = crate::theme::builtin(name).unwrap();
            for theme in [full.to_256(), full] {
                for on_cursor in [true, false] {
                    pa.cursor = usize::from(on_cursor);
                    let buf = render_in_themed(Mode::Classic, &pa, &pb, 0, &theme, 60, 12);
                    let y = row_with(&buf, "picked");
                    let (mark, text) = (&buf[(0, y)], &buf[(1, y)]);
                    assert_eq!(mark.symbol(), "*");
                    let c = |fg| crate::compare_view::contrast(fg, mark.bg).unwrap();
                    assert!(
                        c(mark.fg) >= 3.0 || mark.fg == text.fg,
                        "{name}, cursor {on_cursor}: {}",
                        c(mark.fg)
                    );
                    assert_eq!(mark.fg == theme.error, c(theme.error) >= 3.0, "{name}");
                }
            }
        }
    }

    #[test]
    fn classic_icons_in_a_narrow_list() {
        let (pa, pb) = icon_panels();
        // 56 wide: each list is 27 cells, so Classic drops the date column
        let buf = render_icons(Mode::Classic, true, &pa, &pb, 0, None, 56, 14);
        let rows = left_rows(&buf, 3, 4, 28);
        assert_eq!(rows.len(), 4);
        for (r, want) in
            rows.iter()
                .zip(["\u{e5fe} ..", "\u{f07b} src", "\u{e7a8} main", "\u{f410} a"])
        {
            assert!(r.starts_with(want), "{r:?} vs {want:?}");
        }
        // the size column keeps its place with and without icons
        let off = render_icons(Mode::Classic, false, &pa, &pb, 0, None, 56, 14);
        for y in 3..7 {
            let tail = |b: &Buffer| cells(b, y, 12, 27);
            assert_eq!(tail(&buf), tail(&off), "row {y}");
        }
    }

    #[test]
    fn trash_rows_show_icons_when_on() {
        let tv = trash_view();
        let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
        let (pa, pb) = icon_panels();
        let tvs = [Some(&tv), None];
        t.draw(|f| {
            draw(
                f,
                &View {
                    clear: ClearKeys::default(),
                    columns: [&Columns::default_set(), &Columns::default_set()],
                    third: None,
                    favorites: None,
                    panels: [&pa, &pb],
                    active: 0,
                    status: None,
                    shell: "zsh",
                    assoc: &AssocTable::default(),
                    os: "macos",
                    mode: BOXED,
                    preview: None,
                    quick: false,
                    rule: Rule::TWO,
                    trash: tvs,
                    theme: &th(),
                    panel_themes: [&th(), &th()],
                    fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
                    fkeys_off: &[],
                    cmdline: None,
                    now: None,
                    update: None,
                    icons: true,
                },
            )
        })
        .unwrap();
        let buf = t.backend().buffer().clone();
        let glyphs = (0..12)
            .flat_map(|y| (1..29).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                ('\u{e000}'..='\u{f8ff}')
                    .contains(&buf[(x, y)].symbol().chars().next().unwrap_or(' '))
            })
            .count();
        assert_eq!(glyphs, tv.entries.len());
    }

    // ---- HDIR-21/22/23: theme-driven colors ----

    fn remote_panel(name: &str, cwd: &str) -> Panel {
        use crate::remote::{RemoteOs, ScpMode, SshTarget};
        use crate::session::{RemoteSession, SystemCmd};
        let mut p = fixed_panel(cwd, &[("a.txt", EntryKind::File, 1)]);
        p.location = crate::vfs::Location::Remote(std::sync::Arc::new(RemoteSession::new(
            name.into(),
            SshTarget {
                host: "h".into(),
                port: None,
                control_path: "/tmp/x".into(),
            },
            RemoteOs::Linux,
            ScpMode::Sftp,
            std::sync::Arc::new(SystemCmd),
        )));
        p
    }

    fn render_two_themes(a: &Panel, b: &Panel, active: usize, ta: &Theme, tb: &Theme) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [a, b],
            active,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: BOXED,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme: if active == 0 { ta } else { tb },
            panel_themes: [ta, tb],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    #[test]
    fn each_panel_draws_with_its_own_theme_and_chrome_follows_active() {
        let local = th();
        let red = crate::theme::builtin("mdir-red").unwrap();
        assert_ne!(local.bg, red.bg);
        let pa = fixed_panel("/tmp/a", &[("a.txt", EntryKind::File, 1)]);
        let pb = remote_panel("prod", "/srv");
        // left (local mdir) active: header follows it
        let buf = render_two_themes(&pa, &pb, 0, &local, &red);
        assert_eq!(buf[(5, 5)].bg, local.bg, "left panel body");
        assert_eq!(buf[(35, 5)].bg, red.bg, "right panel body");
        assert_eq!(buf[(0, 0)].bg, local.bg, "header follows active");
        // right (remote mdir-red) active
        let buf = render_two_themes(&pa, &pb, 1, &local, &red);
        assert_eq!(buf[(5, 5)].bg, local.bg);
        assert_eq!(buf[(35, 5)].bg, red.bg);
        assert_eq!(buf[(0, 0)].bg, red.bg, "header follows active");
        assert_eq!(buf[(1, 10)].bg, red.status_bg, "status follows active");
    }

    #[test]
    fn remote_panel_title_shows_server_and_path_and_disconnect() {
        let pa = fixed_panel("/tmp/a", &[]);
        let pb = remote_panel("prod", "/srv/한글");
        let buf = render_two_themes(&pa, &pb, 0, &th(), &th());
        let row: String = (30..60).map(|x| buf[(x, 1)].symbol().to_string()).collect();
        assert!(row.replace(' ', "").contains("prod:/srv/한글"), "{row:?}");
        pb.location.session().unwrap().set_alive(false);
        let buf = render_two_themes(&pa, &pb, 0, &th(), &th());
        let row: String = (30..60).map(|x| buf[(x, 1)].symbol().to_string()).collect();
        assert!(row.replace(' ', "").contains("끊김"), "{row:?}");
    }

    fn render_themed(a: &Panel, b: &Panel, theme: &Theme) -> Buffer {
        render_assoc(a, b, theme, &AssocTable::default())
    }

    fn render_assoc(a: &Panel, b: &Panel, theme: &Theme, assoc: &AssocTable) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [a, b],
            active: 0,
            status: None,
            shell: "zsh",
            assoc,
            os: "macos",
            mode: BOXED,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme,
            panel_themes: [theme, theme],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    #[test]
    fn theme_slots_drive_every_region() {
        let mut theme = th();
        theme.bg = Color::Rgb(1, 2, 3);
        theme.status_bg = Color::Rgb(4, 5, 6);
        theme.fkey_label_bg = Color::Rgb(7, 8, 9);
        theme.border_active = Color::Rgb(10, 11, 12);
        let pa = fixed_panel("/tmp/a", &[]);
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_themed(&pa, &pb, &theme);
        assert_eq!(buf[(0, 0)].bg, theme.bg); // header
        assert_eq!(buf[(5, 5)].bg, theme.bg); // panel body
        assert_eq!(buf[(0, 1)].fg, theme.border_active);
        assert_eq!(buf[(1, 10)].bg, theme.status_bg);
        assert_eq!(buf[(5, 11)].bg, theme.fkey_label_bg);
    }

    /// Color of the first name cell of entry `idx` (0 is `..`) in the left panel.
    fn name_fg(buf: &Buffer, idx: u16) -> Color {
        buf[(2, 2 + idx)].fg
    }

    #[test]
    fn extension_groups_color_file_names() {
        let theme = th();
        let pa = fixed_panel(
            "/tmp/a",
            &[
                ("a.zip", EntryKind::File, 1),
                ("b.TXT", EntryKind::File, 1),
                ("c.xyz", EntryKind::File, 1),
                ("noext", EntryKind::File, 1),
            ],
        );
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_themed(&pa, &pb, &theme);
        assert_eq!(name_fg(&buf, 1), Color::Rgb(0xFF, 0x55, 0xFF), "archive");
        assert_eq!(
            name_fg(&buf, 2),
            Color::Rgb(0xFF, 0xFF, 0xFF),
            "doc, case-insensitive"
        );
        assert_eq!(name_fg(&buf, 3), theme.file, "unknown ext");
        assert_eq!(name_fg(&buf, 4), theme.file, "no ext");
    }

    #[test]
    fn style_precedence_selected_dir_symlink_hidden_exec_ext() {
        let theme = th();
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("d.zip", EntryKind::Dir, 0),
                (
                    "l",
                    EntryKind::Symlink {
                        target_is_dir: false,
                    },
                    0,
                ),
                (".h.zip", EntryKind::File, 1),
                ("run.zip", EntryKind::File, 1),
                ("sel.zip", EntryKind::File, 1),
            ],
        );
        pa.entries[3].hidden = true;
        pa.entries[3].mode = 0o755; // exec bit but hidden: hidden wins
        pa.entries[4].mode = 0o755;
        pa.selected.insert("sel.zip".into());
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_themed(&pa, &pb, &theme);
        assert_eq!(name_fg(&buf, 1), theme.dir, "dir beats ext");
        assert_eq!(name_fg(&buf, 2), theme.symlink);
        assert_eq!(name_fg(&buf, 3), theme.hidden, "hidden beats exec");
        assert_eq!(name_fg(&buf, 4), theme.exec, "exec beats ext");
        assert_eq!(name_fg(&buf, 5), theme.selected, "selected beats ext");
    }

    fn assoc_table(exts: &[&str]) -> AssocTable {
        let rule = crate::assoc::AssocRule {
            ext: Some(exts.iter().map(|e| e.to_string()).collect()),
            glob: None,
            cmd: "true".into(),
            wait: false,
            background: false,
            name: None,
        };
        AssocTable::from_rules(vec![rule]).0
    }

    #[test]
    fn assoc_files_use_the_assoc_file_color() {
        let mut theme = th();
        theme.assoc_file = Color::Rgb(7, 7, 7);
        let pa = fixed_panel(
            "/tmp/a",
            &[
                ("a.xyz", EntryKind::File, 1),
                ("b.other", EntryKind::File, 1),
                ("dir.xyz", EntryKind::Dir, 0),
            ],
        );
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_assoc(&pa, &pb, &theme, &assoc_table(&["xyz"]));
        assert_eq!(name_fg(&buf, 1), Color::Rgb(7, 7, 7));
        assert_eq!(name_fg(&buf, 2), theme.file, "no rule: plain file color");
        assert_eq!(name_fg(&buf, 3), theme.dir, "dirs ignore rules");
    }

    #[test]
    fn assoc_color_sits_below_ext_group_exec_and_hidden() {
        let mut theme = th();
        theme.assoc_file = Color::Rgb(7, 7, 7);
        theme.ext_colors = vec![crate::theme::ExtGroup {
            name: "mine".into(),
            exts: vec!["rs".into()],
            color: Color::Rgb(9, 9, 9),
        }];
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("m.rs", EntryKind::File, 1),
                ("x.sh", EntryKind::File, 1),
                (".h.sh", EntryKind::File, 1),
            ],
        );
        pa.entries[2].mode = 0o755;
        pa.entries[3].mode = 0o755;
        pa.entries[3].hidden = true;
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_assoc(&pa, &pb, &theme, &assoc_table(&["rs", "sh"]));
        assert_eq!(name_fg(&buf, 1), Color::Rgb(9, 9, 9), "ext group wins");
        assert_eq!(name_fg(&buf, 2), theme.exec, "exec wins");
        assert_eq!(name_fg(&buf, 3), theme.hidden, "hidden wins");
    }

    #[test]
    fn exec_bit_beats_extension_color() {
        let theme = th();
        let mut pa = fixed_panel("/tmp/a", &[("x.zip", EntryKind::File, 1)]);
        pa.entries[1].mode = 0o755;
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_themed(&pa, &pb, &theme);
        assert_eq!(name_fg(&buf, 1), theme.exec);
    }

    #[test]
    fn dir_bold_follows_theme() {
        let mut theme = th();
        let pa = fixed_panel("/tmp/a", &[("sub", EntryKind::Dir, 0)]);
        let pb = fixed_panel("/tmp/b", &[]);
        theme.dir_bold = true;
        let buf = render_themed(&pa, &pb, &theme);
        assert!(buf[(2, 3)].modifier.contains(Modifier::BOLD));
        theme.dir_bold = false;
        let buf = render_themed(&pa, &pb, &theme);
        assert!(!buf[(2, 3)].modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn user_ext_groups_apply() {
        let mut theme = th();
        theme.ext_colors = vec![crate::theme::ExtGroup {
            name: "mine".into(),
            exts: vec!["rs".into()],
            color: Color::Rgb(9, 9, 9),
        }];
        let pa = fixed_panel("/tmp/a", &[("main.rs", EntryKind::File, 1)]);
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_themed(&pa, &pb, &theme);
        assert_eq!(name_fg(&buf, 1), Color::Rgb(9, 9, 9));
    }

    // ---- HDIR-20: F-key bar from the keymap ----

    fn km_with(src: &str) -> Keymap {
        let cfg: crate::keymap::KeysConfig = toml::from_str(src).unwrap();
        crate::keymap::build(&cfg).0
    }

    /// The bar with its English labels.
    fn bar(km: &Keymap, ctx: Context) -> Vec<(String, String)> {
        crate::i18n::with_lang(crate::i18n::Lang::En, || bar_ko(km, ctx))
    }

    fn bar_ko(km: &Keymap, ctx: Context) -> Vec<(String, String)> {
        fkey_bar(km, ctx)
    }

    fn pair(n: &str, l: &str) -> (String, String) {
        (n.to_string(), l.to_string())
    }

    #[test]
    fn default_panel_bar_matches_the_classic_f_keys() {
        let got = bar(&Keymap::preset("mdir").unwrap(), Context::Panel);
        let want = [
            ("1", "Help"),
            ("2", "Rename"),
            ("3", "View"),
            ("4", "Edit"),
            ("5", "Copy"),
            ("6", "Move"),
            ("7", "Mkdir"),
            ("8", "Del"),
            ("9", "Menu"),
            ("10", "Quit"),
        ]
        .map(|(n, l)| pair(n, l));
        assert_eq!(got, want);
    }

    #[test]
    fn trash_bar_labels_only_available_actions() {
        let got = bar(&Keymap::preset("mdir").unwrap(), Context::Trash);
        assert_eq!(got.len(), 10);
        assert_eq!(got[0], pair("1", ""));
        assert_eq!(got[4], pair("5", "Restore"));
        assert_eq!(got[6], pair("7", "Empty"));
        assert_eq!(got[7], pair("8", "Purge"));
        assert_eq!(got[8], pair("Esc", "Back"));
        assert_eq!(got[9], pair("10", "Quit"));
        assert!(got.iter().all(|(_, l)| l != "Copy" && l != "Mkdir"));
    }

    #[test]
    fn remapped_keys_show_in_the_bar_f_key_preferred_else_shortest() {
        let km = km_with(
            "[bind]\ncopy = [\"c\"]\nmove = [\"Alt+6\", \"F6\"]\nmkdir = [\"Ctrl+Shift+x\", \"Alt+m\"]\nview = []\n",
        );
        let got = bar(&km, Context::Panel);
        assert_eq!(got[4], pair("c", "Copy"));
        assert_eq!(got[5], pair("6", "Move"), "F-key preferred over Alt+6");
        assert_eq!(got[6], pair("Alt+M", "Mkdir"), "shortest of the rest");
        assert_eq!(
            got[2],
            pair("", ""),
            "disabled action leaves the slot blank"
        );
    }

    #[test]
    fn draw_shows_remapped_key_in_fkey_row() {
        let km = km_with("[bind]\ncopy = [\"c\"]\n");
        let pa = fixed_panel("/tmp/a", &[]);
        let pb = fixed_panel("/tmp/b", &[]);
        let fkeys = crate::i18n::with_lang(crate::i18n::Lang::En, || fkey_bar(&km, Context::Panel));
        let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [&pa, &pb],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: BOXED,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkeys,
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        let row11 = row(t.backend().buffer(), 11);
        assert!(row11.contains("cCopy"), "{row11}");
        assert!(!row11.contains("5Copy"));
    }

    #[test]
    fn long_korean_name_stays_inside_border() {
        let (a, b) = setup();
        fs::write(
            a.path()
                .join("아주아주아주긴한글파일이름입니다아주아주아주긴한글파일이름.txt"),
            "x",
        )
        .unwrap();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let buf = render(&pa, &pb, 0, None, 80, 24);
        for y in 2..14 {
            assert_eq!(buf[(39, y)].symbol(), "│", "row {y}: {}", row(&buf, y));
        }
        // Classic: every list row ends right before the scroll bar
        let buf = render_in(Mode::Classic, &pa, &pb, 0, None, 80, 24);
        for y in 3..21 {
            let r = cells(&buf, y, 0, 40);
            assert_eq!(r.width(), 40, "row {y}: {r}");
            assert_eq!(buf[(39, y)].bg, th().border, "scroll bar at row {y}");
        }
    }

    #[test]
    fn loading_panel_snapshot_60x12() {
        let mut pa = fixed_panel("/tmp/a", &[("src", EntryKind::Dir, 0)]);
        pa.loading = Some(crate::panel::LoadRequest {
            id: 1,
            dir: "/tmp/a".into(),
            focus: None,
            kind: crate::panel::LoadKind::Enter,
            location: None,
            quiet: false,
        });
        let pb = fixed_panel("/tmp/b", &[("docs", EntryKind::Dir, 0)]);
        let buf = render_in(Mode::Classic, &pa, &pb, 0, None, 60, 12);
        let got: Vec<String> = (0..12).map(|y| row(&buf, y)).collect();
        // Wide glyphs leave blank continuation cells in the buffer.
        assert_eq!(
            got[1],
            " 경 로  /tmp/a 읽 는  중 …          경 로  /tmp/b                  "
        );
        assert!(got[10].starts_with(" 읽 는  중 …"), "{}", got[10]);
        assert!(
            got[4].starts_with("src"),
            "the old listing stays: {}",
            got[4]
        );
        // the active panel's path is bold, the idle one carries no marker
        assert!(buf[(1, 1)].modifier.contains(Modifier::BOLD));
        assert!(!buf[(31, 1)].modifier.contains(Modifier::BOLD));
        assert!(!got[1].chars().skip(30).any(|c| c == '읽'));
    }

    // ---- HDIR-152: an archive panel ----

    #[test]
    fn archive_panel_snapshot_60x12() {
        let archive = std::path::PathBuf::from("/tmp/a/x 한글.zip");
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("docs", EntryKind::Dir, 0),
                ("it's.txt", EntryKind::File, 1234),
                (
                    "link",
                    EntryKind::Symlink {
                        target_is_dir: false,
                    },
                    0,
                ),
            ],
        );
        pa.cwd = archive.join("inner dir");
        pa.location = crate::vfs::Location::Archive(std::sync::Arc::new(
            crate::archive_io::ArchiveSession::new(archive, crate::archive::Kind::Zip),
        ));
        let pb = fixed_panel("/tmp/b", &[("docs", EntryKind::Dir, 0)]);
        let buf = render_in(Mode::Classic, &pa, &pb, 0, None, 60, 12);
        let got: Vec<String> = (0..12).map(|y| row(&buf, y)).collect();
        let sep = std::path::MAIN_SEPARATOR;
        // wide glyphs leave blank continuation cells in the buffer, so the
        // title is looked at without its spaces
        let title: String = got[1].chars().filter(|c| !c.is_whitespace()).collect();
        let want = format!("x한글.zip{sep}innerdir");
        assert!(title.contains(&want), "{title}");
        assert!(got[3].starts_with(".."), "{}", got[3]);
        assert!(got[4].starts_with("docs"), "{}", got[4]);
        assert!(got[5].starts_with("it's"), "{}", got[5]);
        assert!(got[6].starts_with("link"), "{}", got[6]);
        // no disk space line: it is not a disk
        assert!(
            !got[10].contains("free") && !got[10].contains("여유"),
            "{}",
            got[10]
        );
    }

    // ---- HDIR-62: trash view ----

    use crate::trash::{TrashEntry, TrashView, format_local};

    const TS: i64 = 1_700_000_000;

    fn tentry(name: &str, parent: Option<&str>, at: Option<i64>, size: Option<u64>) -> TrashEntry {
        let item = trash::TrashItem {
            id: format!("id-{name}").into(),
            name: name.into(),
            original_parent: parent.map(PathBuf::from).unwrap_or_default(),
            time_deleted: at.unwrap_or(0),
        };
        TrashEntry::new(item, size, size.is_none() && at.is_some())
    }

    fn trash_view() -> TrashView {
        let mut v = TrashView::new(PathBuf::from("/prev"));
        v.set_entries(vec![
            tentry("report.pdf", Some("/srv/data"), Some(TS), Some(1536)),
            tentry("한글 문서", Some("/srv/data/a"), Some(TS + 60), None),
            tentry("stray", None, None, Some(3)),
        ]);
        v
    }

    fn render_trash(tv: &TrashView, active: usize, w: u16) -> Buffer {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Panel::new(dir.path()), Panel::new(dir.path()));
        let mut t = Terminal::new(TestBackend::new(w, 24)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [&a, &b],
            active,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: BOXED,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [Some(tv), None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Trash),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    /// Text of cells `x0..x1` with the filler cell after a wide char skipped.
    fn cells(buf: &Buffer, y: u16, x0: u16, x1: u16) -> String {
        let mut out = String::new();
        let mut x = x0;
        while x < x1 {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += if sym.width() > 1 { 2 } else { 1 };
        }
        out
    }

    fn left_half(buf: &Buffer, y: u16) -> String {
        cells(buf, y, 0, 40)
    }

    fn trow(buf: &Buffer, y: u16) -> String {
        cells(buf, y, 0, buf.area.width)
    }

    #[test]
    fn the_trash_title_hides_bidi_and_zero_width_characters_of_the_folder() {
        let mut tv = trash_view();
        tv.prev_cwd = PathBuf::from("/home/u/a\u{202E}txt.exe\u{200B}b");
        let buf = render_trash(&tv, 0, 80);
        let title = left_half(&buf, 1);
        assert!(
            !title.contains('\u{202E}') && !title.contains('\u{200B}'),
            "{title:?}"
        );
        assert!(title.contains("a?txt.exe?b"), "{title}");
    }

    #[test]
    fn a_narrow_trash_title_keeps_saying_it_is_loading() {
        let mut tv = TrashView::new(PathBuf::from("/srv/archive-2026-q4-long-name"));
        tv.loading = true;
        let buf = render_trash(&tv, 0, 40);
        let title = trow(&buf, 1);
        assert!(title.contains("읽는 중"), "{title}");
    }

    #[test]
    fn the_trash_title_says_esc_goes_back_to_the_folder_it_came_from() {
        let mut tv = trash_view();
        tv.prev_cwd = PathBuf::from("/home/u/한글 폴더");
        let buf = render_trash(&tv, 0, 80);
        let title = left_half(&buf, 1);
        assert!(title.contains("Esc"), "{title}");
        assert!(title.contains("한글 폴더"), "{title}");
    }

    #[test]
    fn trash_view_80x24_rows_snapshot() {
        let buf = render_trash(&trash_view(), 0, 80);
        let title = left_half(&buf, 1);
        assert!(title.starts_with("┌휴지통"), "{title}");
        assert_eq!(
            left_half(&buf, 2),
            format!("│ report.pdf   {}    1.5K│", format_local(TS))
        );
        assert!(left_half(&buf, 3).contains("<DIR>"));
        assert!(left_half(&buf, 3).contains(&format_local(TS + 60)));
        assert_eq!(
            left_half(&buf, 4),
            format!(
                "│ {} {} {:>7}│",
                fit_width("stray", 12),
                fit_width("-", 16),
                "3B"
            )
        );
        assert_eq!(left_half(&buf, 5), format!("│{}│", " ".repeat(38)));
        let keys = trow(&buf, 23);
        for want in ["5복원", "8삭제", "Esc뒤로", "10종료"] {
            assert!(keys.contains(want), "{want} missing in {keys}");
        }
        assert!(!keys.contains("복사") && !keys.contains("새폴더"));
        assert!(!keys.contains('…'), "{keys}");
        // the other half is a normal panel
        assert!(cells(&buf, 2, 40, 80).contains(".."));
    }

    #[test]
    fn trash_view_cursor_selection_and_active_border() {
        let mut v = trash_view();
        v.toggle_current(); // select report.pdf, cursor -> 한글 문서
        let buf = render_trash(&v, 0, 80);
        assert!(left_half(&buf, 2).starts_with("│*report.pdf"));
        assert_eq!(buf[(20, 3)].bg, th().cursor_bg);
        assert_ne!(buf[(20, 2)].bg, th().cursor_bg);
        let inactive = render_trash(&v, 1, 80);
        assert_ne!(inactive[(20, 3)].bg, th().cursor_bg);
        assert_eq!(buf[(0, 1)].fg, th().border_active);
        assert_eq!(inactive[(0, 1)].fg, th().border);
    }

    #[cfg(unix)]
    #[test]
    fn trash_view_wide_shows_original_parent_column() {
        let buf = render_trash(&trash_view(), 0, 140);
        let r = trow(&buf, 2);
        assert!(r.contains("report.pdf") && r.contains("/srv/data"), "{r}");
        assert!(r.find("report.pdf") < r.find("/srv/data"));
        assert!(r.find("/srv/data") < r.find(&format_local(TS)));
    }

    #[cfg(unix)]
    #[test]
    fn trash_view_status_shows_original_path_of_current() {
        let mut v = trash_view();
        let buf = render_trash(&v, 0, 80);
        assert!(trow(&buf, 22).contains("원래 위치: /srv/data/report.pdf"));
        v.end();
        let buf = render_trash(&v, 0, 80);
        assert!(trow(&buf, 22).contains("원래 위치: 알 수 없음"));
    }

    #[test]
    fn trash_view_shows_its_order_and_the_selection_total() {
        let mut v = trash_view();
        let buf = render_trash(&v, 0, 80);
        assert!(
            left_half(&buf, 1).contains("최신순"),
            "{}",
            left_half(&buf, 1)
        );
        v.set_sort(crate::trash::TrashSort::Largest);
        v.select_all();
        let buf = render_trash(&v, 0, 80);
        assert!(
            left_half(&buf, 1).contains("크기순"),
            "{}",
            left_half(&buf, 1)
        );
        let status = trow(&buf, 22);
        assert!(
            status.contains("3개 선택 · 1.5K 이상 (크기 모름 1개)"),
            "{status}"
        );
    }

    #[test]
    fn a_narrow_trash_title_keeps_a_changed_order() {
        let mut v = TrashView::new(PathBuf::from("/srv/archive-2026-q4-long-name"));
        v.set_entries(Vec::new());
        v.set_sort(crate::trash::TrashSort::Largest);
        let buf = render_trash(&v, 0, 80);
        let title = left_half(&buf, 1);
        assert!(title.contains("크기순"), "{title}");
    }

    #[test]
    fn trash_view_loading_and_error_and_empty() {
        let mut v = TrashView::new(PathBuf::from("/prev"));
        let buf = render_trash(&v, 0, 80);
        assert!(left_half(&buf, 1).contains("휴지통 읽는 중…"));
        assert!(trow(&buf, 22).contains("읽는 중…"));
        v.set_entries(vec![]);
        v.error = Some("휴지통 접근 권한 없음".into());
        let buf = render_trash(&v, 0, 80);
        assert!(!left_half(&buf, 1).contains("읽는 중"));
        assert!(left_half(&buf, 13).contains("휴지통 접근 권한 없음"));
        assert!(trow(&buf, 22).contains("휴지통 0개"));
    }

    #[test]
    fn trash_view_scrolls_with_cursor() {
        let mut v = TrashView::new(PathBuf::from("/prev"));
        v.set_entries(
            (0..40)
                .map(|i| tentry(&format!("file{i:02}"), Some("/x"), Some(TS + i), Some(1)))
                .collect(),
        );
        v.cursor = 30;
        let buf = render_trash(&v, 0, 80);
        let text: String = (2..21).map(|y| left_half(&buf, y)).collect();
        assert!(text.contains("file30") && !text.contains("file00"));
    }
    fn rows_of(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height).map(|y| row(buf, y)).collect()
    }

    fn render_mode(mode: Mode, w: u16, h: u16) -> Vec<String> {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [&pa, &pb],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        rows_of(t.backend().buffer())
    }

    fn render_quick(active: usize, p: &Preview, w: u16, h: u16) -> Vec<String> {
        render_quick_with(active, true, p, w, h)
    }

    fn render_quick_flag(quick: bool, p: &Preview, w: u16, h: u16) -> Vec<String> {
        render_quick_with(0, quick, p, w, h)
    }

    fn render_quick_with(active: usize, quick: bool, p: &Preview, w: u16, h: u16) -> Vec<String> {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            quick,
            rule: Rule::TWO,
            panels: [&pa, &pb],
            active,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: Mode::Classic,
            preview: Some(PreviewView {
                title: "my file.txt".into(),
                body: PreviewBody::Ready(p),
                truecolor: true,
            }),
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        rows_of(t.backend().buffer())
    }

    #[test]
    fn the_follow_area_is_the_inactive_half_in_both_layouts() {
        let area = Rect::new(0, 0, 100, 30);
        for active in [0usize, 1] {
            let r = follow_area(Mode::Classic, area, active);
            let body = classic_areas(area).body;
            assert_eq!(r.y, body.y);
            assert_eq!(r.height, body.height);
            assert_eq!(r.width, 50);
            assert_eq!(r.x, if active == 0 { 50 } else { 0 });
            let d = follow_area(Mode::Dev, area, active);
            let panels = layout(Mode::Dev, area).panels;
            assert_eq!((d.y, d.height), (panels.y, panels.height));
            assert_eq!(d.x, if active == 0 { 50 } else { 0 });
        }
        // a window of nothing does not panic
        let _ = follow_area(Mode::Classic, Rect::new(0, 0, 0, 0), 0);
        let _ = follow_area(Mode::Dev, Rect::new(0, 0, 1, 1), 1);
    }

    #[test]
    fn quick_view_replaces_the_inactive_half_with_the_preview() {
        let p = Preview::Text {
            lines: vec!["첫 줄".into(), "second".into()],
            truncated: false,
        };
        let packed = |s: &str| s.replace(' ', "");
        // active left: the box is the right half
        let rows = render_quick(0, &p, 100, 30);
        let all = packed(&rows.join("\n"));
        assert!(all.contains("미리보기:myfile.txt"), "{rows:?}");
        assert!(all.contains("첫줄") && all.contains("second"), "{rows:?}");
        let y = rows
            .iter()
            .position(|r| packed(r).contains("미리보기"))
            .unwrap();
        assert!(
            !rows[y].starts_with('┌'),
            "the left half is the list: {:?}",
            rows[y]
        );
        assert!(rows[y].trim_end().ends_with('┐'), "{:?}", rows[y]);
        assert!(rows[y + 1].trim_end().ends_with('│'), "{:?}", rows[y + 1]);
        // the active (left) list still shows its entries; the covered one does not
        let left: String = rows
            .iter()
            .map(|r| r.chars().take(48).collect::<String>())
            .collect();
        assert!(left.contains("SubDir"), "{left}");
        assert_eq!(packed(&rows.join("")).matches("SubDir").count(), 1);
        // active right: the box is the left half
        let rows = render_quick(1, &p, 100, 30);
        let y = rows
            .iter()
            .position(|r| packed(r).contains("미리보기"))
            .unwrap();
        assert!(rows[y].starts_with('┌'), "{:?}", rows[y]);
        assert_eq!(packed(&rows.join("")).matches("SubDir").count(), 1);
    }

    #[test]
    fn a_preview_without_the_quick_flag_does_not_cover_a_classic_panel() {
        // the app decides (it knows the width); the screen just obeys
        let p = Preview::Text {
            lines: vec!["secret preview".into()],
            truncated: false,
        };
        let rows = render_quick_flag(false, &p, 50, 20);
        assert!(!rows.join("").contains("secret"), "{rows:?}");
        assert!(!rows.join("").replace(' ', "").contains("미리보기"));
    }

    #[test]
    fn classic_layout_has_no_preview_or_command_row() {
        let rows = render_mode(Mode::Classic, 100, 30);
        // (wide characters are followed by a blank filler cell)
        let packed = |i: usize| rows[i].replace(' ', "");
        assert!(packed(0).contains("5복사"), "{:?}", rows[0]);
        assert!(packed(1).starts_with("경로"), "{:?}", rows[1]);
        assert!(rows[2].starts_with("──") && rows[27].starts_with("──"));
        assert!(rows[28].contains("File"), "status: {:?}", rows[28]);
        assert!(packed(29).contains("F1=도움"), "{:?}", rows[29]);
        assert!(!rows.iter().any(|r| r.starts_with("> ")));
        assert!(!rows.iter().any(|r| r.contains("미리보기")));
        let a = classic_areas(Rect::new(0, 0, 100, 30));
        assert_eq!((a.body.y, a.body.height), (3, 24));
        assert_eq!((a.status.y, a.info.y), (28, 29));
    }

    #[test]
    fn dev_layout_adds_preview_area_and_command_prompt() {
        let rows =
            crate::i18n::with_lang(crate::i18n::Lang::En, || render_mode(Mode::Dev, 100, 30));
        assert!(rows[0].contains("hdir"));
        assert!(rows[27].starts_with("> "), "command row: {:?}", rows[27]);
        assert!(rows[28].contains("files"), "status: {:?}", rows[28]);
        assert!(rows[29].contains("Copy"));
        let a = layout(Mode::Dev, Rect::new(0, 0, 100, 30));
        let pv = a.preview.unwrap();
        assert_eq!((a.panels.height, pv.height), (18, 8));
        assert_eq!(pv.y, a.panels.y + a.panels.height);
        assert_eq!(a.command.unwrap().y, 27);
        assert!(
            rows[pv.y as usize].contains("Preview"),
            "{:?}",
            rows[pv.y as usize]
        );
        assert!(rows[pv.y as usize].starts_with('┌'));
        // panels still render above the preview
        assert!(rows[1].starts_with('┌') && rows[18].starts_with('└'));
    }

    #[test]
    fn panel_rows_follow_the_active_layout() {
        assert_eq!(panel_rows(Mode::Classic, 24), 18);
        assert_eq!(panel_rows(Mode::Classic, 3), 0);
        assert_eq!(panel_rows(Mode::Classic, 0), 0);
        for h in 0..80u16 {
            let a = classic_areas(Rect::new(0, 0, 80, h));
            assert_eq!(
                a.body.height as usize,
                panel_rows(Mode::Classic, h),
                "h={h}"
            );
        }
        assert_eq!(panel_rows(Mode::Dev, 30), 16);
        assert_eq!(panel_rows(Mode::Dev, 0), 0);
        // small terminals drop the preview area but keep the command row
        assert_eq!(panel_rows(Mode::Dev, 14), 14 - 4 - 2);
        for mode in [Mode::Dev] {
            for h in 6..80u16 {
                let a = layout(mode, Rect::new(0, 0, 80, h));
                assert_eq!(
                    a.panels.height.saturating_sub(2) as usize,
                    panel_rows(mode, h),
                    "{mode:?} h={h}"
                );
                let used = 1
                    + a.panels.height
                    + a.preview.map_or(0, |r| r.height)
                    + a.command.map_or(0, |r| r.height)
                    + 2;
                assert_eq!(used, h, "{mode:?} h={h}: regions tile the screen");
            }
        }
    }

    // ---- Classic (Mdir) screen ----

    fn now() -> crate::clock::LocalTime {
        crate::clock::LocalTime {
            year: 2026,
            month: 10,
            day: 27,
            hour: 21,
            minute: 0,
            weekday: 2,
        }
    }

    #[test]
    fn classic_status_row_shows_version_and_update_mark_when_room() {
        let ver = format!("v{}", crate::VERSION);
        // normal status: version sits at the right end
        let row = status_with_version("2 File  1 Dir  1.2K", crate::VERSION, None, 60);
        assert!(row.starts_with(" 2 File  1 Dir  1.2K"), "{row:?}");
        assert!(row.ends_with(&format!(" {ver} ")), "{row:?}");
        assert_eq!(row.width(), 60);

        // with a newer version: version and update mark together
        let row = status_with_version("2 File  1 Dir  1.2K", crate::VERSION, Some("↑0.2.0"), 60);
        assert!(row.ends_with(&format!(" {ver} ↑0.2.0 ")), "{row:?}");
        assert_eq!(row.width(), 60);

        // when version + update does not fit, keep the update mark if it fits
        let status = "a".repeat(38);
        let row = status_with_version(&status, crate::VERSION, Some("↑0.2.0"), 48);
        assert!(row.starts_with(&format!(" {status}")), "{row:?}");
        assert!(row.ends_with(" ↑0.2.0 "), "{row:?}");
        assert!(!row.contains(&ver), "{row:?}");

        // when even the version does not fit, status is never cut
        let status = "b".repeat(30);
        let row = status_with_version(&status, crate::VERSION, None, 32);
        assert_eq!(row, format!(" {status} "));
        assert!(!row.contains(&ver), "{row:?}");
    }

    #[test]
    fn draw_classic_shows_version_on_status_row_unless_cmdline_open() {
        let ver = format!("v{}", crate::VERSION);
        let p = fixed_panel("/tmp/a", &[("a.txt", EntryKind::File, 10)]);
        let t = th();
        let fk = fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel);
        let assoc = AssocTable::default();
        let cols = crate::classic::Columns::default();
        let render_status = |cmdline: Option<(&str, usize, Option<&str>)>, update: Option<&str>| {
            let v = View {
                clear: ClearKeys::default(),
                panels: [&p, &p],
                active: 0,
                status: None,
                shell: "zsh",
                assoc: &assoc,
                os: "macos",
                mode: Mode::Classic,
                preview: None,
                quick: false,
                rule: Rule::TWO,
                trash: [None, None],
                theme: &t,
                panel_themes: [&t, &t],
                fkeys: &fk,
                fkeys_off: &[],
                cmdline,
                now: None,
                update,
                icons: false,
                columns: [&cols, &cols],
                favorites: None,
                third: None,
            };
            let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
            term.draw(|f| draw(f, &v)).unwrap();
            let buf = term.backend().buffer();
            let y = classic_areas(Rect::new(0, 0, 80, 20)).status.y;
            (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>()
        };
        let plain = render_status(None, None);
        assert!(plain.ends_with(&format!(" {ver} ")), "{plain:?}");
        let with_up = render_status(None, Some("↑0.2.0"));
        assert!(with_up.ends_with(&format!(" {ver} ↑0.2.0 ")), "{with_up:?}");
        let editing = render_status(Some(("ls", 2, None)), None);
        assert!(!editing.contains(&ver), "{editing:?}");
    }

    #[test]
    fn classic_status_counts_bytes_free_space_and_selection() {
        let mut p = fixed_panel(
            "/tmp/a",
            &[
                ("d", EntryKind::Dir, 0),
                ("a.zip", EntryKind::File, 1_000),
                ("b", EntryKind::File, 234),
            ],
        );
        assert_eq!(classic_status(&p), "2 File  1 Dir  1.2K");
        p.space = Some((202_584_666_112, 1_066_235_084_800));
        assert_eq!(classic_status(&p), "2 File  1 Dir  1.2K  188.7G(19%) free");
        p.selected.insert("a.zip".into());
        p.selected.insert("d".into());
        assert!(classic_status(&p).starts_with("2 Selected  1000B  "));
        p.location =
            crate::vfs::Location::Remote(std::sync::Arc::new(crate::session::RemoteSession::new(
                "srv".into(),
                crate::remote::SshTarget {
                    host: "h".into(),
                    port: None,
                    control_path: PathBuf::new(),
                },
                crate::remote::RemoteOs::Linux,
                crate::remote::ScpMode::Sftp,
                std::sync::Arc::new(crate::session::SystemCmd),
            )));
        assert!(
            !classic_status(&p).contains("free"),
            "no local space for a remote panel"
        );
    }

    #[test]
    fn kinds_and_modes_for_the_info_bar() {
        let t = th();
        let e = |n: &str, k: EntryKind, mode: u32| Entry {
            name: n.into(),
            os_name: n.into(),
            kind: k,
            size: 0,
            modified: None,
            mode,
            hidden: false,
            extra: Default::default(),
        };
        assert_eq!(
            kind_text(&e("a.ZIP", EntryKind::File, 0o644), &t),
            "압축파일"
        );
        assert_eq!(
            kind_text(&e("a.jpg", EntryKind::File, 0o644), &t),
            "그림파일"
        );
        assert_eq!(kind_text(&e("run", EntryKind::File, 0o755), &t), "실행파일");
        assert_eq!(kind_text(&e("x", EntryKind::Dir, 0o755), &t), "폴더");
        assert_eq!(kind_text(&e("..", EntryKind::Parent, 0), &t), "상위폴더");
        assert_eq!(kind_text(&e("notes", EntryKind::File, 0o600), &t), "파일");
        let en = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            kind_text(&e("a.zip", EntryKind::File, 0o644), &t)
        });
        assert_eq!(en, "Archive");
        assert_eq!(mode_text(0o754), "rwxr-xr--");
        assert_eq!(mode_text(0o4755), "rwxr-xr-x");
    }

    fn render_classic_now(a: &Panel, b: &Panel, w: u16, h: u16) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            panels: [a, b],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: Mode::Classic,
            preview: None,
            quick: false,
            rule: Rule::TWO,
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: Some(now()),
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    #[test]
    fn the_info_bar_describes_the_current_entry_and_today() {
        let mut pa = fixed_panel("/tmp/a", &[("ARJ.ZIP", EntryKind::File, 1)]);
        pa.cursor = 1;
        pa.entries[1].mode = 0o644;
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_classic_now(&pa, &pb, 100, 12);
        let info = cells(&buf, 11, 0, 100);
        for want in [
            "압축파일",
            "rw-r--r--",
            "26-10-27",
            "화",
            "9:00pm",
            "F1=도움",
            "F10=종료",
        ] {
            assert!(info.contains(want), "{want} missing: {info}");
        }
        assert!(info.find("압축파일") < info.find("26-10-27"));
        assert_eq!(buf[(1, 11)].bg, th().fkey_label_bg);
        let f1 = info.find("F1").unwrap();
        // the cell holding `F` of F1
        let x = (0..100u16).find(|&x| buf[(x, 11)].symbol() == "F").unwrap();
        assert_eq!(buf[(x, 11)].fg, th().fkey_num_fg, "{f1}");
        // a narrow bar drops the tail of the left part, never the keys
        let buf = render_classic_now(&pa, &pb, 50, 12);
        let info = cells(&buf, 11, 0, 50);
        assert!(
            info.contains("F1=도움") && info.contains("F10=종료"),
            "{info}"
        );
        assert!(info.contains("압축파일"), "{info}");
    }

    #[test]
    fn classic_mode_keys_stay_readable_in_tokyo_night_and_light_themes() {
        use crate::compare_view::contrast;
        for name in ["tokyo-night", "dark", "light"] {
            let theme = crate::theme::builtin(name).unwrap();
            let pa = fixed_panel("/tmp/a", &[("a.txt", EntryKind::File, 10)]);
            let pb = fixed_panel("/tmp/b", &[]);
            let cmds = vec![("F4".to_string(), "Edit".to_string())];
            let mut term = Terminal::new(TestBackend::new(100, 12)).unwrap();
            let view = View {
                clear: ClearKeys::default(),
                columns: [&Columns::default_set(), &Columns::default_set()],
                third: Some(ThirdView {
                    width: 24,
                    commands: &cmds,
                    commands_only: true,
                    wiki: None,
                }),
                favorites: None,
                panels: [&pa, &pb],
                active: 0,
                status: None,
                shell: "zsh",
                assoc: &AssocTable::default(),
                os: "macos",
                mode: Mode::Classic,
                preview: None,
                quick: false,
                rule: Rule::TWO,
                trash: [None, None],
                theme: &theme,
                panel_themes: [&theme, &theme],
                fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
                fkeys_off: &[],
                cmdline: None,
                now: Some(now()),
                update: None,
                icons: false,
            };
            term.draw(|f| draw(f, &view)).unwrap();
            let buf = term.backend().buffer();

            // Top Classic F-key bar: first key cell
            let top_cell = &buf[(0, 0)];
            assert!(
                contrast(top_cell.fg, top_cell.bg).unwrap() >= 4.0,
                "{name} top bar key unreadable: {:?} on {:?}",
                top_cell.fg,
                top_cell.bg
            );

            // Bottom info bar: `F` of `F1=...`
            let f1_x = (0..100u16)
                .find(|&x| buf[(x, 11)].symbol() == "F" && buf[(x + 1, 11)].symbol() == "1")
                .expect("F1 in info bar");
            let f1_cell = &buf[(f1_x, 11)];
            assert!(
                contrast(f1_cell.fg, f1_cell.bg).unwrap() >= 4.0,
                "{name} bottom F1 key unreadable: {:?} on {:?}",
                f1_cell.fg,
                f1_cell.bg
            );

            // Right Commands column: `F` of `F4`
            let (cmd_x, cmd_y) = (60..100u16)
                .flat_map(|x| (1..10u16).map(move |y| (x, y)))
                .find(|&(x, y)| buf[(x, y)].symbol() == "F" && buf[(x + 1, y)].symbol() == "4")
                .expect("F4 in Commands column");
            let cmd_cell = &buf[(cmd_x, cmd_y)];
            assert!(
                contrast(cmd_cell.fg, cmd_cell.bg).unwrap() >= 4.0,
                "{name} Commands key unreadable: {:?} on {:?}",
                cmd_cell.fg,
                cmd_cell.bg
            );
        }
    }

    #[test]
    fn a_custom_column_set_snapshot_and_the_default_stays_as_it_was() {
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                ("문서", EntryKind::Dir, 0),
                ("이력서.HWP", EntryKind::File, 45_056),
                ("a \"b\" 'c'.sh", EntryKind::File, 83),
            ],
        );
        pa.entries[3].mode = 0o755;
        let pb = fixed_panel("/tmp/b", &[]);
        let custom = Columns::new(vec![
            crate::classic::Column::Name,
            crate::classic::Column::Size,
            crate::classic::Column::Perm,
        ]);
        let d = Columns::default_set();
        let buf = render_cols(
            Mode::Classic,
            false,
            [&custom, &d],
            &pa,
            &pb,
            0,
            None,
            80,
            12,
        );
        let got: Vec<String> = (3..7).map(|y| cells(&buf, y, 0, 40)).collect();
        assert_eq!(
            got,
            [
                "..                  [ UpDir ]          ▲",
                "문서               [ SubDir ] rw-r--r-- ",
                "이력서.HWP              44.0K rw-r--r-- ",
                "a \"b\" 'c'.sh              83B rwxr-xr-x ",
            ]
        );
        // the other panel keeps its own (default) layout
        let right = cells(&buf, 3, 40, 79);
        assert_eq!(right, "..            [ UpDir ]                ");
        // the same panels with the default set are the unchanged layout
        let buf = render_cols(Mode::Classic, false, [&d, &d], &pa, &pb, 0, None, 80, 12);
        assert_eq!(
            cells(&buf, 4, 0, 40),
            "문서         [ SubDir ]                 "
        );
    }

    #[test]
    fn a_marked_title_never_exceeds_its_room() {
        let (a, _) = setup();
        let mut pa = Panel::new(a.path());
        pa.col_set = 1;
        for room in 0..40 {
            let t = classic_title(&pa, room, ClearKeys::default()).0;
            assert!(t.width() <= room, "{room}: {t:?}");
        }
        assert!(
            classic_title(&pa, 30, ClearKeys::default())
                .0
                .ends_with("[열 2]")
                || classic_title(&pa, 30, ClearKeys::default())
                    .0
                    .ends_with("[cols 2]")
        );
    }

    #[test]
    fn the_title_marks_a_non_default_column_set_in_classic_only() {
        let (a, b) = setup();
        let (mut pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let d = Columns::default_set();
        let title = |pa: &Panel, mode| {
            let buf = crate::i18n::with_lang(crate::i18n::Lang::En, || {
                render_cols(mode, false, [&d, &d], pa, &pb, 0, None, 100, 24)
            });
            (0..24).map(|y| row(&buf, y)).collect::<String>()
        };
        assert!(!title(&pa, Mode::Classic).contains("cols"));
        pa.col_set = 2;
        assert!(title(&pa, Mode::Classic).contains("[cols 3]"));
        assert!(!title(&pa, Mode::Dev).contains("[cols"));
    }

    /// HDIR-454: one panel under 80 columns, the long extension on the
    /// cursor row of a selected entry.
    #[test]
    fn classic_one_panel_shows_a_long_extension_whole_on_the_cursor_row() {
        let mut pa = fixed_panel(
            "/tmp/a",
            &[
                (".env.example", EntryKind::File, 1),
                (".gitignore", EntryKind::File, 1),
                ("a.yaml", EntryKind::File, 1),
            ],
        );
        pa.selected.insert(".env.example".into());
        pa.cursor = 1;
        let pb = fixed_panel("/tmp/b", &[]);
        let d = Columns::default_set();
        let mut t = Terminal::new(TestBackend::new(78, 12)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&d, &d],
            third: None,
            favorites: None,
            panels: [&pa, &pb],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: Mode::Classic,
            preview: None,
            quick: false,
            rule: Rule {
                threshold: 80,
                ..Rule::TWO
            },
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        let buf = t.backend().buffer().clone();

        let y = row_with(&buf, ".env");
        let line = cells(&buf, y, 0, 78);
        // the column after the last cell of `needle`
        let end = |line: &str, needle: &str| {
            let at = line.find(needle).unwrap_or_else(|| panic!("{line:?}"));
            line[..at + needle.len()].width()
        };
        let yaml = cells(&buf, row_with(&buf, "yaml"), 0, 78);
        assert!(line.starts_with("*.env "), "{line:?}");
        assert_eq!(end(&line, "example"), end(&yaml, "yaml"), "{line:?}");
        // one panel: its ext column is past the middle of the screen
        assert!(end(&line, "example") > 39, "{line:?}");
        assert_eq!(buf[(1, y)].bg, th().cursor_bg);
        assert!(row_with(&buf, ".gitignore") > y);
    }

    #[test]
    fn classic_korean_rows_snapshot() {
        let pa = fixed_panel(
            "/tmp/a",
            &[
                ("문서", EntryKind::Dir, 0),
                ("이력서.HWP", EntryKind::File, 45_056),
                ("2026 여행 계획.docx", EntryKind::File, 28_734),
                ("졸업앨범.zip", EntryKind::File, 5_242_880),
            ],
        );
        let pb = fixed_panel("/tmp/b", &[]);
        let buf = render_in(Mode::Classic, &pa, &pb, 0, None, 80, 12);
        let got: Vec<String> = (3..8).map(|y| cells(&buf, y, 0, 40)).collect();
        assert_eq!(
            got,
            [
                "..            [ UpDir ]                ▲",
                "문서         [ SubDir ]                 ",
                "이력서   HWP      44.0K                 ",
                "2026 여~ do~      28.1K                 ",
                "졸업앨범 zip       5.0M                 ",
            ]
        );
        // the extension column starts at the same cell on every file row
        for y in 5..8 {
            assert_eq!(buf[(9, y)].fg, buf[(10, y)].fg, "row {y}");
        }
        assert_eq!(buf[(0, 4)].fg, th().dir);
        assert_eq!(buf[(0, 7)].fg, th().color_for_ext("a.zip").unwrap());
    }

    #[test]
    fn the_scroll_bar_thumb_follows_the_list_position() {
        let names: Vec<String> = (0..60).map(|i| format!("f{i:02}")).collect();
        let list: Vec<(&str, EntryKind, u64)> = names
            .iter()
            .map(|n| (n.as_str(), EntryKind::File, 1))
            .collect();
        let mut pa = fixed_panel("/tmp/a", &list);
        let pb = fixed_panel("/tmp/b", &[]);
        let thumb = |buf: &Buffer| -> Vec<u16> {
            (3..21).filter(|&y| buf[(39, y)].symbol() == "█").collect()
        };
        let buf = render_in(Mode::Classic, &pa, &pb, 0, None, 80, 24);
        assert_eq!(buf[(39, 3)].symbol(), "▲");
        assert_eq!(buf[(39, 20)].symbol(), "▼");
        let top = thumb(&buf);
        assert_eq!(top.first(), Some(&4), "{top:?}");
        pa.cursor = 60;
        pa.scroll = 60;
        let bottom = thumb(&render_in(Mode::Classic, &pa, &pb, 0, None, 80, 24));
        assert_eq!(bottom.last(), Some(&19), "{bottom:?}");
        assert_eq!(top.len(), bottom.len());
        // everything fits: no thumb
        let empty = render_in(Mode::Classic, &pb, &pb, 0, None, 80, 24);
        assert!(thumb(&empty).is_empty());
    }

    #[test]
    fn classic_rows_keep_their_columns_for_korean_names_at_any_size() {
        let (a, b) = setup();
        fs::write(
            a.path().join("아주아주긴한글파일이름입니다아주아주.한글"),
            "x",
        )
        .unwrap();
        fs::create_dir(a.path().join("한글 폴더 이름이 긴 경우")).unwrap();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        for (w, h) in [(80, 24), (60, 12), (120, 40), (41, 10), (200, 50), (20, 8)] {
            let buf = render_in(Mode::Classic, &pa, &pb, 0, None, w, h);
            let half = w / 2;
            for y in 3..h.saturating_sub(3) {
                let left = cells(&buf, y, 0, half - 1);
                assert_eq!(left.width(), (half - 1) as usize, "{w}x{h} row {y}: {left}");
                assert_eq!(buf[(half - 1, y)].bg, th().border, "{w}x{h} bar at row {y}");
                assert_eq!(
                    buf[(w - 1, y)].bg,
                    th().border,
                    "{w}x{h} right bar at row {y}"
                );
            }
        }
        for (w, h) in [(0, 0), (1, 1), (10, 3), (30, 5), (100, 7)] {
            render_in(Mode::Classic, &pa, &pb, 0, None, w, h);
        }
    }

    #[test]
    fn dev_layout_survives_tiny_terminals() {
        for (w, h) in [(0, 0), (1, 1), (10, 3), (30, 5), (100, 9)] {
            render_mode(Mode::Dev, w, h);
            render_mode(Mode::Classic, w, h);
        }
    }
    #[test]
    fn preview_lines_cover_every_kind() {
        let l = |p: &Preview| preview_lines(p);
        assert_eq!(l(&Preview::Empty), ["빈 파일"]);
        assert_eq!(
            l(&Preview::Info("원격 디렉터리 · 항목 3개".into())),
            ["원격 디렉터리 · 항목 3개"]
        );
        assert_eq!(
            l(&Preview::Binary {
                size: 2048,
                kind: "PNG 이미지"
            }),
            ["바이너리 파일 (PNG 이미지, 2.0K)"]
        );
        assert_eq!(
            l(&Preview::Binary {
                size: 0,
                kind: "특수 파일"
            }),
            ["특수 파일"]
        );
        assert_eq!(l(&Preview::Error("권한 없음".into())), ["오류: 권한 없음"]);
        assert_eq!(
            l(&Preview::Text {
                lines: vec!["a".into(), "b".into()],
                truncated: true
            }),
            ["a", "b"]
        );
        let dir = l(&Preview::Dir {
            files: 3,
            dirs: 2,
            total_size: 1536,
            truncated: false,
            errors: 0,
        });
        assert_eq!(dir, ["폴더 2개, 파일 3개", "총 크기 1.5K"]);
        let dir = l(&Preview::Dir {
            files: 1,
            dirs: 0,
            total_size: 10,
            truncated: true,
            errors: 4,
        });
        assert_eq!(dir.len(), 4, "{dir:?}");
        assert_eq!(dir[2], "읽지 못함 4개");
        assert!(dir[3].contains("일부만"));
    }

    fn render_preview(pv: PreviewView, theme: &Theme, w: u16, h: u16) -> Buffer {
        let (a, b) = setup();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third: None,
            favorites: None,
            quick: false,
            rule: Rule::TWO,
            preview: Some(pv),
            panels: [&pa, &pb],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: Mode::Dev,
            trash: [None, None],
            theme,
            panel_themes: [theme, theme],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        t.backend().buffer().clone()
    }

    #[test]
    fn preview_area_shows_text_title_and_truncation() {
        let p = Preview::Text {
            lines: (0..20).map(|i| format!("줄{i}")).collect(),
            truncated: true,
        };
        let buf = render_preview(
            PreviewView {
                title: "a.txt".into(),
                body: PreviewBody::Ready(&p),
                truecolor: true,
            },
            &th(),
            100,
            30,
        );
        let rows = rows_of(&buf);
        // preview block: y 19..27, 6 inner rows
        let top = rows[19].replace(' ', "");
        assert!(
            top.contains("미리보기:a.txt") && top.contains("잘림"),
            "{top}"
        );
        assert!(
            rows[20].replace(' ', "").starts_with("│줄0"),
            "{:?}",
            rows[20]
        );
        assert!(
            rows[25].replace(' ', "").starts_with("│줄5"),
            "{:?}",
            rows[25]
        );
        assert!(
            !rows.join("").replace(' ', "").contains("줄6"),
            "clipped to the area"
        );
    }

    #[test]
    fn preview_area_shows_loading_idle_and_binary() {
        let buf = render_preview(
            PreviewView {
                title: "x".into(),
                body: PreviewBody::Loading,
                truecolor: true,
            },
            &th(),
            100,
            30,
        );
        assert!(rows_of(&buf)[20].replace(' ', "").contains("읽는중"));
        let buf = render_preview(
            PreviewView {
                title: String::new(),
                body: PreviewBody::Idle,
                truecolor: true,
            },
            &th(),
            100,
            30,
        );
        assert!(rows_of(&buf)[20].replace(' ', "").starts_with("│"));
        let bin = Preview::Binary {
            size: 5,
            kind: "ELF 실행파일",
        };
        let buf = render_preview(
            PreviewView {
                title: "bin".into(),
                body: PreviewBody::Ready(&bin),
                truecolor: true,
            },
            &th(),
            100,
            30,
        );
        assert!(
            rows_of(&buf)[20]
                .replace(' ', "")
                .contains("바이너리파일(ELF실행파일,5B)")
        );
    }

    #[test]
    fn preview_area_uses_the_preview_bg_slot() {
        let mut theme = th();
        theme.preview_bg = Color::Rgb(1, 2, 3);
        let p = Preview::Empty;
        let buf = render_preview(
            PreviewView {
                title: "e".into(),
                body: PreviewBody::Ready(&p),
                truecolor: true,
            },
            &theme,
            100,
            30,
        );
        assert_eq!(buf[(5, 22)].bg, Color::Rgb(1, 2, 3));
        assert_eq!(buf[(40, 20)].bg, Color::Rgb(1, 2, 3));
        assert_ne!(buf[(5, 5)].bg, Color::Rgb(1, 2, 3), "panels keep bg");
    }

    #[test]
    fn preview_long_lines_are_cut_to_the_width() {
        let p = Preview::Text {
            lines: vec!["한".repeat(100)],
            truncated: false,
        };
        let buf = render_preview(
            PreviewView {
                title: "w".into(),
                body: PreviewBody::Ready(&p),
                truecolor: true,
            },
            &th(),
            40,
            30,
        );
        let r = rows_of(&buf);
        assert!(r[20].contains('…'), "cut with an ellipsis: {:?}", r[20]);
    }
}

#[cfg(test)]
mod tilde_tests {
    use super::tilde_with;
    use std::path::{MAIN_SEPARATOR as S, Path};

    #[test]
    fn home_is_shortened_by_whole_components() {
        let home = Path::new("/home/a");
        assert_eq!(tilde_with(Path::new("/home/a"), Some(home)), "~");
        assert_eq!(
            tilde_with(&home.join("x").join("y"), Some(home)),
            format!("~{S}x{S}y")
        );
        assert_eq!(tilde_with(Path::new("/home/ab"), Some(home)), "/home/ab");
        assert_eq!(tilde_with(Path::new("/srv"), None), "/srv");
    }
}

#[cfg(test)]
mod en_tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn english_preview_lines() {
        with_lang(Lang::En, || {
            assert_eq!(
                preview_lines(&Preview::Binary {
                    size: 5,
                    kind: "ELF executable"
                }),
                ["Binary file (ELF executable, 5B)"]
            );
            assert_eq!(
                preview_lines(&Preview::Binary {
                    size: 0,
                    kind: crate::preview::special_file_kind()
                }),
                ["Special file"]
            );
            assert_eq!(preview_lines(&Preview::Empty), ["Empty file"]);
            assert_eq!(
                preview_lines(&Preview::Error("boom".into())),
                ["Error: boom"]
            );
            let dir = preview_lines(&Preview::Dir {
                files: 3,
                dirs: 2,
                total_size: 10,
                truncated: true,
                errors: 1,
            });
            assert_eq!(dir[0], "2 folders, 3 files");
            assert!(dir[1].starts_with("Total size "));
            assert_eq!(dir[2], "1 unreadable");
            assert_eq!(dir[3], "Partial count (too many entries)");
        });
    }

    #[test]
    fn english_preview_panel_title_and_binary_label_render() {
        with_lang(Lang::En, || {
            let th = crate::theme::builtin("mdir").unwrap();
            let p = Preview::Binary {
                size: 5,
                kind: "ELF executable",
            };
            let pv = PreviewView {
                title: "a.out".into(),
                body: PreviewBody::Ready(&p),
                truecolor: true,
            };
            let mut t = Terminal::new(TestBackend::new(50, 6)).unwrap();
            t.draw(|f| draw_preview(f, f.area(), Some(&pv), &th))
                .unwrap();
            let buf = t.backend().buffer().clone();
            let r: Vec<String> = (0..6u16)
                .map(|y| (0..50u16).map(|x| buf[(x, y)].symbol()).collect())
                .collect();
            assert!(r[0].contains(" Preview: a.out "), "{:?}", r[0]);
            assert!(
                r[1].contains("Binary file (ELF executable, 5B)"),
                "{:?}",
                r[1]
            );
        });
    }

    #[test]
    fn a_styled_preview_keeps_its_colours_and_is_cut_to_the_width() {
        use ratatui::style::Color;
        let th = crate::theme::builtin("mdir").unwrap();
        let p = Preview::Styled {
            lines: crate::ansi::parse_lines("\x1b[31mred\x1b[0m plain 한글한글한글한글\nsecond\n"),
            truncated: true,
        };
        let pv = PreviewView {
            title: "a.json".into(),
            body: PreviewBody::Ready(&p),
            truecolor: true,
        };
        let mut t = Terminal::new(TestBackend::new(20, 6)).unwrap();
        t.draw(|f| draw_preview(f, f.area(), Some(&pv), &th))
            .unwrap();
        let buf = t.backend().buffer().clone();
        let row = |y: u16| -> String { (0..20u16).map(|x| buf[(x, y)].symbol()).collect() };
        assert!(row(1).contains("red plain"), "{:?}", row(1));
        assert!(row(2).contains("second"), "{:?}", row(2));
        assert_eq!(buf[(1, 1)].fg, Color::Red);
        assert_ne!(buf[(5, 1)].fg, Color::Red, "after the reset");
        // the right border stays where it is: the long line did not spill
        assert_eq!(buf[(19, 1)].symbol(), "│");
        let wide = Terminal::new(TestBackend::new(60, 3)).unwrap();
        let mut wide = wide;
        wide.draw(|f| draw_preview(f, f.area(), Some(&pv), &th))
            .unwrap();
        let top: String = (0..60u16)
            .map(|x| wide.backend().buffer()[(x, 0)].symbol().to_string())
            .collect();
        let top = top.replace(' ', "");
        assert!(top.contains("잘림") || top.contains("truncated"), "{top:?}");
    }
}

#[cfg(test)]
mod third_tests {
    use super::*;
    use crate::config::ThirdColumn as Tc;
    use crate::keymap::{Context, Keymap};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    #[test]
    fn auto_shows_the_column_from_the_threshold_only() {
        assert_eq!(third_width(179, Tc::Auto, 180), 0);
        assert!(third_width(180, Tc::Auto, 180) > 0);
        assert!(third_width(200, Tc::Auto, 180) > 0);
        // the threshold is the config's
        assert_eq!(third_width(149, Tc::Auto, 150), 0);
        assert!(third_width(150, Tc::Auto, 150) > 0);
    }

    #[test]
    fn off_never_shows_and_on_needs_the_floor() {
        for w in [80, 120, 179, 200, 400] {
            assert_eq!(third_width(w, Tc::Off, 180), 0, "{w}");
        }
        assert_eq!(third_width(119, Tc::On, 180), 0);
        assert!(third_width(THIRD_COLUMN_FLOOR, Tc::On, 180) > 0);
        assert!(
            third_width(150, Tc::On, 180) > 0,
            "true ignores the threshold"
        );
        // a threshold under the floor does not squeeze the panels either
        assert_eq!(third_width(100, Tc::Auto, 60), 0);
    }

    #[test]
    fn the_column_is_a_quarter_to_a_third_of_the_width_within_bounds() {
        for w in [120u16, 150, 180, 200, 240, 400, 1000] {
            let c = third_width(w, Tc::On, 180);
            assert!((THIRD_MIN..=THIRD_MAX).contains(&c), "{w}: {c}");
            assert!(c <= w / 3, "{w}: {c}");
        }
        assert_eq!(third_width(200, Tc::Auto, 180), 50);
        assert_eq!(third_width(1000, Tc::Auto, 180), THIRD_MAX);
    }

    #[test]
    fn three_columns_split_the_rows_and_keep_the_bars_full_width() {
        let area = Rect::new(0, 0, 200, 40);
        let plain = classic_areas(area);
        assert!(plain.third.is_none());
        let a = classic_areas_with(area, 50);
        let third = a.third.unwrap();
        assert_eq!((third.x, third.width), (150, 50));
        assert_eq!(a.body.width, 150);
        assert_eq!(
            (a.path.width, a.top_line.width, a.bottom_line.width),
            (150, 150, 150)
        );
        assert_eq!(
            (third.y, third.bottom()),
            (a.path.y, a.bottom_line.bottom())
        );
        for full in [a.fkeys, a.status, a.info] {
            assert_eq!(full.width, 200);
        }
        assert_eq!(a.body.height, plain.body.height);
        // a width of 0 is the old layout
        assert_eq!(classic_areas_with(area, 0), plain);
        // no room: no column
        assert!(
            classic_areas_with(Rect::new(0, 0, 40, 10), 50)
                .third
                .is_none()
        );
    }

    #[test]
    fn a_click_in_the_right_half_of_the_panels_is_the_right_panel_with_three_columns() {
        let area = Rect::new(0, 0, 200, 40);
        let a = classic_areas_with(area, 50);
        let (l, r) = (halves(a.body)[0], halves(a.body)[1]);
        let y = a.body.y + 1;
        assert_eq!(panel_at(area, 50, l.x + 1, y), Some(0));
        assert_eq!(panel_at(area, 50, r.x + 1, y), Some(1));
        assert_eq!(panel_at(area, 50, 149, y), Some(1), "last panel column");
        assert_eq!(
            panel_at(area, 50, 150, y),
            None,
            "the info column is no panel"
        );
        assert_eq!(panel_at(area, 50, 199, y), None);
        // the same x is the right panel while the column is off
        assert_eq!(panel_at(area, 0, 160, y), Some(1));
        assert_eq!(panel_at(area, 50, 10, 0), None, "the F-key bar");
    }

    fn render(w: u16, third: Option<ThirdView>, p: &Preview, quick: bool) -> Vec<String> {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(a.path().join("f1.txt"), "hello").unwrap();
        let (pa, pb) = (Panel::new(a.path()), Panel::new(b.path()));
        let mut t = Terminal::new(TestBackend::new(w, 30)).unwrap();
        let view = View {
            clear: ClearKeys::default(),
            columns: [&Columns::default_set(), &Columns::default_set()],
            third,
            favorites: None,
            quick,
            rule: Rule::TWO,
            panels: [&pa, &pb],
            active: 0,
            status: None,
            shell: "zsh",
            assoc: &AssocTable::default(),
            os: "macos",
            mode: Mode::Classic,
            preview: Some(PreviewView {
                title: "note.txt".into(),
                body: PreviewBody::Ready(p),
                truecolor: true,
            }),
            trash: [None, None],
            theme: &th(),
            panel_themes: [&th(), &th()],
            fkeys: &fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel),
            fkeys_off: &[],
            cmdline: None,
            now: None,
            update: None,
            icons: false,
        };
        t.draw(|f| draw(f, &view)).unwrap();
        let buf = t.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    fn cmds() -> Vec<(String, String)> {
        vec![
            ("Ctrl+A".into(), "전체 선택".into()),
            ("F5".into(), "복사".into()),
        ]
    }

    /// The column's cells of a row (the last `width` cells).
    fn tail(row: &str, width: usize) -> String {
        let cells: Vec<char> = row.chars().collect();
        cells[cells.len() - width..].iter().collect()
    }

    #[test]
    fn a_text_file_shows_its_lines_on_top_and_the_commands_below() {
        let p = Preview::Text {
            lines: vec!["첫 줄".into(), "second line".into()],
            truncated: false,
        };
        let c = cmds();
        let rows = render(
            200,
            Some(ThirdView {
                width: 50,
                commands_only: false,
                commands: &c,
                wiki: None,
            }),
            &p,
            false,
        );
        let col: Vec<String> = rows.iter().map(|r| tail(r, 50).replace(' ', "")).collect();
        let all = col.join("\n");
        assert!(all.contains("미리보기:note.txt"), "{all}");
        assert!(all.contains("첫줄") && all.contains("secondline"), "{all}");
        assert!(all.contains("명령"), "{all}");
        assert!(all.contains("Ctrl+A") && all.contains("전체선택"), "{all}");
        assert!(all.contains("F5") && all.contains("복사"), "{all}");
        // the preview is above the commands
        let at = |s: &str| col.iter().position(|r| r.contains(s)).unwrap();
        assert!(at("secondline") < at("명령") && at("명령") < at("Ctrl+A"));
        // the panels keep their entries on the left
        assert!(
            rows.iter()
                .any(|r| r.chars().take(150).collect::<String>().contains("f1"))
        );
        // the bars span the whole width
        assert!(rows[0].replace(' ', "").contains("5복사"), "{:?}", rows[0]);
        // the panels are not drawn into the column
        assert!(!rows.iter().any(|r| tail(r, 50).contains("f1")));
    }

    #[test]
    fn a_folder_shows_its_counts() {
        let p = Preview::Dir {
            files: 3,
            dirs: 2,
            total_size: 2048,
            truncated: false,
            errors: 0,
        };
        let c = cmds();
        let rows = render(
            200,
            Some(ThirdView {
                width: 50,
                commands_only: false,
                commands: &c,
                wiki: None,
            }),
            &p,
            false,
        );
        let all: String = rows.iter().map(|r| tail(r, 50).replace(' ', "")).collect();
        assert!(all.contains("폴더2개,파일3개"), "{all}");
        assert!(all.contains("Ctrl+A"), "{all}");
    }

    #[test]
    fn with_quick_view_the_column_is_the_commands_only_at_full_height() {
        let p = Preview::Text {
            lines: vec!["only once".into()],
            truncated: false,
        };
        let c = cmds();
        let rows = render(
            200,
            Some(ThirdView {
                width: 50,
                commands_only: false,
                commands: &c,
                wiki: None,
            }),
            &p,
            true,
        );
        let all = rows.join("\n");
        assert_eq!(all.matches("only once").count(), 1, "shown once: the half");
        let col = tail(&rows[1], 50).replace(' ', "");
        assert!(col.contains("명령"), "the box starts at the top: {col}");
        assert!(tail(&rows[2], 50).contains("Ctrl+A"));
    }

    #[test]
    fn without_a_third_column_the_screen_is_the_old_one() {
        let p = Preview::Empty;
        let rows = render(200, None, &p, false);
        assert!(!rows.join("").replace(' ', "").contains("명령"));
        assert!(!rows.join("").replace(' ', "").contains("미리보기"));
        // the right panel reaches the edge
        assert!(rows[2].starts_with("──") && rows[2].ends_with("──"));
    }

    /// `classic_areas` as it was before the info column: one vertical split.
    fn old_classic_areas(area: Rect) -> [Rect; 7] {
        let r = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(area);
        [r[0], r[1], r[2], r[3], r[4], r[5], r[6]]
    }

    #[test]
    fn without_a_column_the_areas_are_the_old_ones_at_every_size() {
        for (w, h) in [
            (80, 24),
            (120, 40),
            (179, 50),
            (250, 60),
            (1, 1),
            (0, 0),
            (3, 2),
            (10, 7),
        ] {
            let area = Rect::new(0, 0, w, h);
            let a = classic_areas_with(area, 0);
            let got = [
                a.fkeys,
                a.path,
                a.top_line,
                a.body,
                a.bottom_line,
                a.status,
                a.info,
            ];
            assert_eq!(got, old_classic_areas(area), "{w}x{h}");
            assert!(a.third.is_none());
            assert_eq!(classic_areas(area), a);
        }
    }
}

#[cfg(test)]
#[path = "ui_fav_tests.rs"]
mod fav_tests;
