//! The favorites and the recent folders in boxes of their own at the left of
//! the tree (HDIR-432). A narrow screen has them in one list with it, above.

use super::*;
use crate::spots::Spot;
use crate::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

/// The least screen with boxes.
pub const BOXES_MIN: (u16, u16) = (72, 12);
/// The box of the places is a third of the screen, but between these.
const LEFT: (u16, u16) = (28, 46);
/// The least height of a box: its border and one row.
const LEAST: u16 = 3;

/// One of the three lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Favorites,
    Recent,
    Tree,
}

/// Where each list is drawn (a list with nothing in it is not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Boxes {
    favorites: Option<Rect>,
    recent: Option<Rect>,
    tree: Rect,
    /// The keys, in the last line.
    hint: Rect,
}

/// Heights of the two boxes of places, `have` rows together: each as high as
/// its list, the lower one takes what is left; when they do not fit, neither
/// has less than half unless it needs less.
fn heights(favorites: usize, recent: usize, have: u16) -> (u16, u16) {
    let need = |n: usize| u16::try_from(n).unwrap_or(u16::MAX).saturating_add(2);
    match (favorites, recent) {
        (0, 0) => (0, 0),
        (_, 0) => (have, 0),
        (0, _) => (0, have),
        (f, r) => {
            let lower = need(r).min(have / 2).max(LEAST);
            let upper = need(f).min(have.saturating_sub(lower));
            (upper, have - upper)
        }
    }
}

impl TreeView {
    /// The rows of the favorites or of the recent folders (empty: none, and
    /// for the tree, whose rows come after them all).
    fn part_rows(&self, part: Part) -> Range<usize> {
        let [favorites, recent] = self.place_counts;
        let after = if favorites > 0 { favorites + 1 } else { 0 };
        match part {
            Part::Favorites if favorites > 0 => 1..1 + favorites,
            Part::Recent if recent > 0 => after + 1..after + 1 + recent,
            _ => 0..0,
        }
    }

    /// The list row `i` is in.
    pub fn part_of(&self, i: usize) -> Part {
        if i >= self.places.len() {
            Part::Tree
        } else if self.part_rows(Part::Favorites).contains(&i) {
            Part::Favorites
        } else {
            Part::Recent
        }
    }

    /// The list the cursor is in.
    pub fn part(&self) -> Part {
        self.on_place.map_or(Part::Tree, |i| self.part_of(i))
    }

    /// Are there favorites or recent folders to go to?
    pub fn has_places(&self) -> bool {
        !self.places.is_empty()
    }

    /// Whether the tree is currently drawn in boxed mode (wide enough for
    /// separate Favorites/Recent boxes beside the tree).
    pub fn is_boxed(&self) -> bool {
        self.boxed
    }

    /// Leave Favorites/Recent focus for the tree, keeping any folders that
    /// hover-sync opened so a later hover never closes what the user moved to.
    pub(super) fn leave_place(&mut self) {
        self.preview_opened.clear();
        self.preview_ways.clear();
        self.on_place = None;
    }

    /// Clear `Children::Loading` marks for queued folders whose reads were
    /// dropped before starting, so they are never stuck on "Loading…".
    pub fn cancel_loading(&mut self, dirs: &[PathBuf]) {
        let mut changed = false;
        for dir in dirs {
            if matches!(self.children.get(dir), Some(Children::Loading)) {
                self.children.remove(dir);
                changed = true;
            }
        }
        if changed {
            self.changed();
        }
    }

    /// Into this list, to the row the cursor left it on. Whether there is one.
    pub fn enter_part(&mut self, part: Part) -> bool {
        if part == self.part() {
            return true;
        }
        let kept = match part {
            Part::Tree => {
                self.leave_place();
                return true;
            }
            Part::Favorites => self.kept[0],
            Part::Recent => self.kept[1],
        };
        let rows = self.part_rows(part);
        if rows.is_empty() {
            return false;
        }
        self.on_place = Some((rows.start + kept).min(rows.end - 1));
        true
    }

    /// Path of the currently focused Favorite or Recent place, if any.
    pub fn selected_place_path(&self) -> Option<&Path> {
        self.on_place
            .and_then(|i| self.places.get(i))
            .map(|r| r.path.as_path())
    }

    /// Close folders that were opened only by passive hover-sync and drop
    /// their non-failed `children` entries (as `collapse` does) so opening
    /// them later by hand reads them afresh instead of sticking on `Loading`.
    fn revert_place_preview(&mut self) {
        for dir in self.preview_opened.drain() {
            self.expanded.remove(&dir);
            if !matches!(self.children.get(&dir), Some(Children::Failed(_))) {
                self.children.remove(&dir);
            }
        }
        for way in self.preview_ways.drain(..) {
            if let Some(pos) = self.ways.iter().rposition(|w| *w == way) {
                self.ways.remove(pos);
            }
        }
    }

    /// Undo any transient hover-sync expansion.
    pub fn clear_place_preview(&mut self) {
        if !self.preview_opened.is_empty() || !self.preview_ways.is_empty() {
            self.revert_place_preview();
            self.changed();
        }
    }

    /// Synchronize the tree to the currently focused Favorite or Recent folder
    /// while keeping focus on that place (`on_place` unchanged).
    ///
    /// Only active in boxed mode (`self.boxed`) and outside search.
    /// Folders opened only by this preview are closed again when the cursor
    /// moves to another place; user-opened folders stay untouched. Places
    /// already known to be missing/failed or still unanswered are not re-read.
    /// Returns `None` while searching, when not boxed, when not on a place, or
    /// when the place is outside `self.root` (another drive).
    pub fn sync_place(&mut self) -> Option<Vec<PathBuf>> {
        if !self.boxed || self.search_active() {
            return None;
        }
        let path = self.places.get(self.on_place?)?.path.clone();
        self.revert_place_preview();
        if !crate::platform::within(&path, &self.root) {
            self.changed();
            return None;
        }
        if path != self.start && !self.ways.contains(&path) {
            self.ways.push(path.clone());
            self.preview_ways.push(path.clone());
        }
        let mut reads = Vec::new();
        for dir in chain(&path) {
            if let Some(skip) = self.walk_skip.as_mut() {
                skip.remove(&dir);
            }
            if self.expanded.insert(dir.clone()) {
                self.preview_opened.insert(dir.clone());
            }
            match self.children.remove(&dir) {
                Some(Children::Ready(subs)) => self.store(&dir, Ok(subs)),
                Some(Children::Loading) => {
                    self.children.insert(dir, Children::Loading);
                }
                Some(Children::Failed(msg)) => {
                    // Do not re-read places already known to be missing/unreadable.
                    self.children.insert(dir, Children::Failed(msg));
                }
                None => {
                    self.children.insert(dir.clone(), Children::Loading);
                    reads.push(dir);
                }
            }
        }
        self.cursor = path;
        self.changed();
        Some(reads)
    }

    /// The next list: from the tree to the favorites, the recent folders, and
    /// back.
    pub fn next_part(&mut self) {
        let order = match self.part() {
            Part::Tree => [Part::Favorites, Part::Recent],
            Part::Favorites => [Part::Recent, Part::Tree],
            Part::Recent => [Part::Tree, Part::Favorites],
        };
        let _ = self.enter_part(order[0]) || self.enter_part(order[1]);
    }

    /// The cursor is on place `i`: where to come back to in its list.
    pub(super) fn keep_place(&mut self, i: usize) {
        for (k, part) in [Part::Favorites, Part::Recent].into_iter().enumerate() {
            let rows = self.part_rows(part);
            if rows.contains(&i) {
                self.kept[k] = i - rows.start;
            }
        }
    }

    /// The cursor to a row that was pressed. Whether that is what was drawn
    /// there: a listing may have come since.
    pub fn pick(&mut self, index: usize) -> bool {
        let rows = self.rows();
        let there = (rows.get(index))
            .is_some_and(|r| matches!(r.kind, RowKind::Folder { .. } | RowKind::Place));
        if !there || self.drawn_rev != Some(self.rev.get()) {
            return false;
        }
        self.goto_row(&rows, index);
        true
    }

    /// Opens the tree down to the favorite or recent folder the cursor is on,
    /// and goes there: the folders to read for that. `None`: it is not below
    /// the root of this tree (another drive).
    pub fn show_place(&mut self) -> Option<Vec<PathBuf>> {
        let path = self.places[self.on_place?].path.clone();
        if !crate::platform::within(&path, &self.root) {
            return None;
        }
        // Promote any previewed folders so explicit `→` keeps them open.
        self.preview_opened.clear();
        self.preview_ways.clear();
        if path != self.start && !self.ways.contains(&path) {
            self.ways.push(path.clone());
        }
        let mut reads = Vec::new();
        for dir in chain(&path) {
            if let Some(skip) = self.walk_skip.as_mut() {
                skip.remove(&dir);
            }
            self.expanded.insert(dir.clone());
            match self.children.remove(&dir) {
                // (a folder on the way may be hidden, or newer than the list)
                Some(Children::Ready(subs)) => self.store(&dir, Ok(subs)),
                Some(Children::Loading) => {
                    self.children.insert(dir, Children::Loading);
                }
                None | Some(Children::Failed(_)) => {
                    self.children.insert(dir.clone(), Children::Loading);
                    reads.push(dir);
                }
            }
        }
        self.leave_place();
        self.cursor = path;
        self.changed();
        Some(reads)
    }

    /// Switch the tree to `drive_root`: if it is within `self.root` (macOS/Linux
    /// volumes under `/`), expand down to it in the same tree; otherwise switch
    /// `self.root` to its filesystem root while preserving favorites, recent
    /// folders, layout and search preferences. Returns the folders to read.
    pub fn go_to_drive(&mut self, drive_root: PathBuf) -> Vec<PathBuf> {
        self.search = None;
        self.revert_place_preview();
        self.leave_place();
        if crate::platform::within(&drive_root, &self.root) {
            if drive_root != self.start && !self.ways.contains(&drive_root) {
                self.ways.push(drive_root.clone());
            }
            let mut reads = Vec::new();
            for dir in chain(&drive_root) {
                if let Some(skip) = self.walk_skip.as_mut() {
                    skip.remove(&dir);
                }
                self.expanded.insert(dir.clone());
                match self.children.remove(&dir) {
                    Some(Children::Ready(subs)) => self.store(&dir, Ok(subs)),
                    Some(Children::Loading) => {
                        self.children.insert(dir, Children::Loading);
                    }
                    None | Some(Children::Failed(_)) => {
                        self.children.insert(dir.clone(), Children::Loading);
                        reads.push(dir);
                    }
                }
            }
            self.cursor = drive_root;
            self.changed();
            reads
        } else {
            let ch: Vec<PathBuf> = chain(&drive_root)
                .into_iter()
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            let new_root = ch.first().cloned().unwrap_or_else(|| drive_root.clone());
            self.root = new_root;
            self.start = drive_root.clone();
            self.expanded = ch.iter().cloned().collect();
            self.children.clear();
            self.ways.clear();
            self.walk_skip = None;
            self.reads.clear();
            self.cursor = drive_root;
            self.scroll = 0;
            for dir in &ch {
                self.children.insert(dir.clone(), Children::Loading);
            }
            self.changed();
            ch
        }
    }

    /// The boxes on a screen of this size; `None`: one list.
    fn boxes(&self, area: Rect) -> Option<Boxes> {
        if !self.has_places() || area.width < BOXES_MIN.0 || area.height < BOXES_MIN.1 {
            return None;
        }
        let left = (area.width / 3).clamp(LEFT.0, LEFT.1);
        let right = area.width - left;
        // the matches of a search need the room more
        if self.search_split() && usize::from(right) < SPLIT_MIN + 2 {
            return None;
        }
        let height = area.height - 1;
        let [f, r] = self.place_counts;
        let (upper, lower) = heights(f, r, height);
        let at = |y: u16, h: u16| (h > 0).then(|| Rect::new(area.x, area.y + y, left, h));
        Some(Boxes {
            favorites: at(0, upper),
            recent: at(upper, lower),
            tree: Rect::new(area.x + left, area.y, right, height),
            hint: Rect::new(area.x, area.y + height, area.width, 1),
        })
    }
}

/// A place in `w` columns: its label or name, and the folder it is in (or
/// for a label, the whole path) to be drawn dimmed after two blanks.
fn place_line(row: &Row, home: Option<&Path>, w: usize) -> (String, String) {
    if !row.labeled {
        return hit_line(&row.path, home, w);
    }
    let path = crate::ui::tilde_path(&row.path);
    let label = match row.name.strip_suffix(path.as_str()) {
        Some(l) => l.trim_end(),
        None => row.name.as_str(),
    };
    let label = crate::compare_view::sanitize_upto(label, w);
    let used = label.width();
    if used > w {
        let cut = crate::ui::fit_width(&label, w).trim_end().to_string();
        return (cut, String::new());
    }
    match (w - used).checked_sub(2).filter(|room| *room >= 2) {
        Some(room) => {
            let path = crate::compare_view::sanitize(&path);
            (label, crate::ui::tail_width(&path, room))
        }
        None => (label, String::new()),
    }
}

/// The border of a list; the one the keys are in stands out.
fn frame_of<'a>(title: String, here: bool, theme: &Theme) -> Block<'a> {
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let (edge, name) = match here {
        true => (theme.border_active, base.fg(theme.title)),
        false => (theme.border, base.fg(theme.hidden)),
    };
    Block::default()
        .borders(Borders::ALL)
        .border_style(base.fg(edge))
        .title(Span::styled(
            format!(" {title} "),
            name.add_modifier(Modifier::BOLD),
        ))
        .style(base)
}

/// Draws the boxes; `false`: there is no room for them, or nothing to put in.
pub(super) fn render(
    frame: &mut Frame,
    tree: &mut TreeView,
    theme: &Theme,
    hint: &str,
    icons: bool,
    footer: &Footer,
) -> bool {
    let boxes = tree.boxes(frame.area());
    tree.boxed = boxes.is_some();
    tree.drawn_rev = Some(tree.rev.get());
    let Some(boxes) = boxes else {
        return false;
    };
    let here = tree.part();
    let home = dirs::home_dir();
    let lists = [
        (Part::Favorites, boxes.favorites),
        (Part::Recent, boxes.recent),
    ];
    for (k, (part, area)) in lists.into_iter().enumerate() {
        let Some(area) = area else { continue };
        let title = tree.place_title(part == Part::Favorites);
        let block = frame_of(title, here == part, theme);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        render_places(frame, inner, tree, k, part, home.as_deref(), theme);
    }
    let title = crate::i18n::t("디렉터리 트리", "Directory tree").to_string();
    let block = frame_of(title, here == Part::Tree, theme);
    let inner = block.inner(boxes.tree);
    frame.render_widget(block, boxes.tree);
    render_inside(frame, inner, tree, theme, icons, footer);
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let text = crate::ui::fit_width(&format!(" {hint}"), boxes.hint.width.into());
    frame.render_widget(Paragraph::new(text).style(bar), boxes.hint);
    true
}

fn render_places(
    frame: &mut Frame,
    area: Rect,
    tree: &mut TreeView,
    k: usize,
    part: Part,
    home: Option<&Path>,
    theme: &Theme,
) {
    let range = tree.part_rows(part);
    let cursor = tree.on_place.filter(|i| range.contains(i));
    let (h, w) = (usize::from(area.height), usize::from(area.width));
    let at = cursor.map_or(tree.kept[k], |i| i - range.start);
    let at = at.min(range.len().saturating_sub(1));
    tree.place_scroll[k] = crate::ui::visible_offset(at, tree.place_scroll[k], h);
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    spots::note(area, Spot::Turns);
    let mut lines = Vec::new();
    for (y, i) in (area.y..).zip(range.skip(tree.place_scroll[k]).take(h)) {
        spots::note(Rect::new(area.x, y, area.width, 1), Spot::Pick(i));
        let row = &tree.places[i];
        // (all in the first box are favorites)
        let star = part == Part::Recent && tree.favorites.contains(&row.path);
        let mark = if star { MARK } else { "" };
        // a blank before the text, as in the panels
        let (name, dir) = place_line(row, home, w.saturating_sub(1 + mark.width()));
        let name = format!(" {mark}{name}");
        lines.push(if cursor == Some(i) {
            let text = match dir.is_empty() {
                true => name,
                false => format!("{name}  {dir}"),
            };
            Line::styled(
                crate::ui::fit_width(&text, w),
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg),
            )
        } else {
            let color = if star { theme.favorite } else { theme.dir };
            let mut spans = vec![Span::styled(name, base.fg(color))];
            if !dir.is_empty() {
                spans.push(Span::styled(format!("  {dir}"), base.fg(theme.hidden)));
            }
            Line::from(spans)
        });
    }
    frame.render_widget(Paragraph::new(lines).style(base), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn sub(dir: &str, name: &str) -> Sub {
        Sub {
            name: name.into(),
            path: Path::new(dir).join(name),
            link: false,
        }
    }

    /// `/` with home (me, you) and srv; it started on `/home/me`. Two
    /// favorites, the first with a label, and three recent folders.
    fn tree() -> TreeView {
        let mut t = TreeView::new(Path::new("/home/me"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "home"), sub("/", "srv")]));
        t.loaded(
            Path::new("/home"),
            Ok(vec![sub("/home", "me"), sub("/home", "you")]),
        );
        t.loaded(Path::new("/home/me"), Ok(Vec::new()));
        t.set_places(
            &[
                (PathBuf::from("/srv/web"), Some("서버".into())),
                (PathBuf::from("/home/you"), None),
            ],
            &[
                PathBuf::from("/usr/lib"),
                PathBuf::from("/home/you"),
                PathBuf::from("/opt"),
            ],
        );
        t
    }

    fn draw(t: &mut TreeView, w: u16, h: u16) -> Buffer {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| super::super::render(f, t, &theme, "KEYS", false, &Footer::default()))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn text(b: &Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| {
                let (mut row, mut x) = (String::new(), 0);
                while x < b.area.width {
                    let sym = b[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row
            })
            .collect()
    }

    /// Where the cursor is, as list and folder (joined with `\\` on Windows).
    fn at(t: &TreeView) -> (Part, String) {
        (t.part(), t.shown().to_string_lossy().replace('\\', "/"))
    }

    #[test]
    fn the_places_have_boxes_beside_the_tree_and_the_keys_the_last_line() {
        with_lang(Lang::Ko, || {
            let mut t = tree();
            let b = draw(&mut t, 80, 14);
            let rows = text(&b);
            assert!(rows[0].starts_with("┌ ★ 즐겨찾기 (F11) ─"), "{}", rows[0]);
            assert!(rows[0].contains("┐┌ 디렉터리 트리 ─"), "{}", rows[0]);
            assert!(rows[1].starts_with("│ 서버  /srv/web "), "{}", rows[1]);
            assert!(rows[2].starts_with("│ you  /home "), "{}", rows[2]);
            assert!(rows[3].starts_with("└──"), "as high as its list");
            assert!(rows[4].starts_with("┌ 최근 방문 (F12) ─"), "{}", rows[4]);
            assert!(rows[5].starts_with("│ lib  /usr "), "{}", rows[5]);
            assert!(rows[7].starts_with("│ opt  / "), "{}", rows[7]);
            assert!(rows[1].contains("││[-] /"), "{}", rows[1]);
            assert!(rows[12].starts_with("└──"), "{}", rows[12]);
            assert!(rows[13].starts_with(" KEYS "), "{}", rows[13]);
            // not once more above the tree
            assert_eq!(rows.join("\n").matches("즐겨찾기").count(), 1);
        });
    }

    #[test]
    fn a_small_screen_and_a_tree_without_places_have_no_boxes() {
        for (w, h) in [(BOXES_MIN.0 - 1, 24), (100, BOXES_MIN.1 - 1)] {
            let mut t = tree();
            let rows = text(&draw(&mut t, w, h));
            assert!(rows[h as usize - 1].starts_with('└'), "{rows:?}");
            assert!(!t.boxed);
        }
        let mut t = tree();
        t.set_places(&[], &[]);
        let rows = text(&draw(&mut t, 100, 24));
        assert!(rows[1].starts_with("│[-] /"), "{rows:?}");
        // one list alone has the whole height
        t.set_places(&[], &[PathBuf::from("/opt")]);
        let rows = text(&draw(&mut t, 100, 24));
        assert!(rows[1].starts_with("│ opt  /"), "{rows:?}");
        assert!(rows[22].starts_with('└') && rows[21].starts_with('│'));
    }

    #[test]
    fn tab_goes_round_the_lists_and_each_keeps_its_row() {
        let mut t = tree();
        draw(&mut t, 80, 14);
        assert_eq!(at(&t), (Part::Tree, "/home/me".into()));
        t.next_part();
        assert_eq!(at(&t), (Part::Favorites, "/srv/web".into()));
        t.next_part();
        assert_eq!(at(&t), (Part::Recent, "/usr/lib".into()));
        t.move_by(1);
        t.next_part();
        assert_eq!(at(&t), (Part::Tree, "/home/me".into()), "where it was");
        t.next_part();
        t.next_part();
        assert_eq!(at(&t), (Part::Recent, "/home/you".into()));
        // an empty list is left out
        t.set_places(&[], &[PathBuf::from("/opt")]);
        t.next_part();
        assert_eq!(at(&t), (Part::Recent, "/opt".into()));
        t.next_part();
        assert_eq!(t.part(), Part::Tree);
        assert!(!t.enter_part(Part::Favorites));
        assert_eq!(t.part(), Part::Tree);
    }

    #[test]
    fn the_arrows_stay_on_their_side_of_the_boxes() {
        let mut t = tree();
        draw(&mut t, 80, 14);
        t.home();
        t.move_by(-1);
        assert_eq!(at(&t), (Part::Tree, "/".into()), "the top");
        t.move_by(-20);
        assert_eq!(at(&t), (Part::Tree, "/".into()), "a page up as well");
        t.enter_part(Part::Favorites);
        t.move_by(1);
        assert_eq!(at(&t), (Part::Favorites, "/home/you".into()));
        t.move_by(1);
        assert_eq!(at(&t), (Part::Recent, "/usr/lib".into()), "right below");
        t.end();
        assert_eq!(at(&t), (Part::Recent, "/opt".into()), "not into the tree");
        t.move_by(-1);
        t.move_by(-1);
        t.move_by(-1);
        assert_eq!(at(&t), (Part::Favorites, "/home/you".into()));
        // in one list they go through all, as before
        draw(&mut t, 60, 14);
        t.home();
        t.move_by(-1);
        assert_eq!(at(&t), (Part::Recent, "/opt".into()));
    }

    #[test]
    fn a_long_list_scrolls_in_its_box_and_leaves_the_other_room() {
        let many: Vec<PathBuf> = (0..30).map(|i| format!("/many/p{i:02}").into()).collect();
        let favorites: Vec<_> = many.iter().map(|p| (p.clone(), None)).collect();
        let mut t = tree();
        t.set_places(&favorites, &many[..10]);
        draw(&mut t, 80, 24);
        t.enter_part(Part::Favorites);
        t.move_by(29);
        assert_eq!(at(&t), (Part::Favorites, "/many/p29".into()));
        let rows = text(&draw(&mut t, 80, 24));
        let left: Vec<&str> = rows.iter().map(|r| r.split("││").next().unwrap()).collect();
        assert!(left.iter().any(|r| r.contains("p29")), "{left:?}");
        assert!(!left[..9].iter().any(|r| r.contains("p00")), "{left:?}");
        assert!(left[13..].iter().any(|r| r.contains("p00")), "{left:?}");
        assert_eq!(heights(30, 10, 23), (12, 11));
        assert_eq!(heights(2, 10, 23), (4, 19), "no more than it needs");
        assert_eq!(heights(30, 1, 23), (20, 3));
        assert_eq!(heights(30, 0, 23), (23, 0));
    }

    #[test]
    fn a_place_opens_in_the_tree_also_hidden_or_behind_a_link() {
        let mut t = tree();
        t.set_places(&[(PathBuf::from("/srv/.data/link/deep"), None)], &[]);
        draw(&mut t, 80, 20);
        t.enter_part(Part::Favorites);
        // `/` is listed already
        let mut reads = t.show_place().unwrap();
        let below = [
            "/srv",
            "/srv/.data",
            "/srv/.data/link",
            "/srv/.data/link/deep",
        ];
        assert_eq!(reads, below.map(PathBuf::from));
        // (hidden folders are not shown: `.data` is not in the listing)
        t.loaded(Path::new("/srv"), Ok(vec![sub("/srv", "web")]));
        let link = Sub {
            link: true,
            ..sub("/srv/.data", "link")
        };
        t.loaded(Path::new("/srv/.data"), Ok(vec![link]));
        t.loaded(Path::new(below[2]), Ok(vec![sub(below[2], "deep")]));
        t.loaded(Path::new(below[3]), Ok(vec![sub(below[3], "in")]));
        assert_eq!(at(&t), (Part::Tree, below[3].into()));
        let rows = text(&draw(&mut t, 80, 20)).join("\n");
        for name in ["[-] .data", "[-] link", "[-] deep", "[+] in"] {
            assert!(rows.contains(name), "{name}: {rows}");
        }
        // again: nothing to read
        t.enter_part(Part::Favorites);
        reads = t.show_place().unwrap();
        assert!(reads.is_empty(), "{reads:?}");
        // not a place
        assert_eq!(t.show_place(), None);
    }

    #[test]
    fn a_place_that_is_gone_shows_that_it_cannot_be_read() {
        with_lang(Lang::Ko, || {
            let mut t = tree();
            t.set_places(&[(PathBuf::from("/srv/gone/deep"), None)], &[]);
            t.enter_part(Part::Favorites);
            t.show_place().unwrap();
            t.loaded(Path::new("/srv"), Ok(vec![sub("/srv", "web")]));
            for gone in ["/srv/gone", "/srv/gone/deep"] {
                t.loaded(Path::new(gone), Err("No such file".into()));
            }
            assert_eq!(at(&t), (Part::Tree, "/srv/gone".into()));
            let rows = text(&draw(&mut t, 90, 20)).join("\n");
            assert!(rows.contains("읽을 수 없음: No such file"), "{rows}");
        });
    }

    #[test]
    fn a_search_from_a_place_that_is_left_goes_back_to_it() {
        for w in [80, 120] {
            let mut t = tree();
            draw(&mut t, w, 14);
            t.enter_part(Part::Recent);
            t.move_by(2);
            t.search_open();
            t.search_edit(|q, c| {
                q.push_str("srv");
                *c += 3;
            });
            draw(&mut t, w, 14);
            assert_ne!(at(&t), (Part::Recent, "/opt".into()));
            t.search_cancel();
            draw(&mut t, w, 14);
            assert_eq!(at(&t), (Part::Recent, "/opt".into()));
            // the tree has fewer rows than before: nothing else changes
            t.next_part();
            t.home();
            t.collapse();
            let rows = text(&draw(&mut t, w, 14));
            assert!(rows[1].contains("││[+] /"), "{rows:?}");
        }
    }

    #[test]
    fn a_place_outside_the_root_is_not_shown_in_the_tree() {
        let mut t = tree();
        t.root = PathBuf::from("/home");
        t.enter_part(Part::Favorites);
        assert_eq!(t.show_place(), None);
        assert_eq!(at(&t), (Part::Favorites, "/srv/web".into()), "it stays");
    }

    #[test]
    fn a_search_with_little_room_takes_that_of_the_boxes() {
        let mut t = tree();
        t.search_open();
        draw(&mut t, 80, 14);
        assert!(t.boxed, "nothing typed yet");
        t.search_edit(|q, c| {
            q.push('y');
            *c += 1;
        });
        let rows = text(&draw(&mut t, 80, 14)).join("\n");
        assert!(!t.boxed);
        assert!(rows.contains("3/3"), "the list of matches: {rows}");
        draw(&mut t, 120, 14);
        assert!(t.boxed, "room for all of them");
        t.search_cancel();
        draw(&mut t, 80, 14);
        assert!(t.boxed);
    }

    #[test]
    fn the_box_with_the_keys_stands_out_and_only_there_is_a_cursor() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        let cursors = |b: &Buffer, x: std::ops::Range<u16>| {
            (0..13)
                .filter(|y| x.clone().any(|x| b[(x, *y)].bg == theme.cursor_bg))
                .count()
        };
        let b = draw(&mut t, 90, 14);
        assert_eq!(b[(0, 1)].fg, theme.border);
        assert_eq!(b[(30, 1)].fg, theme.border_active);
        assert_eq!((cursors(&b, 0..30), cursors(&b, 30..90)), (0, 1));
        t.next_part();
        let b = draw(&mut t, 90, 14);
        assert_eq!(b[(0, 1)].fg, theme.border_active);
        assert_eq!(b[(30, 1)].fg, theme.border);
        assert_eq!((cursors(&b, 0..30), cursors(&b, 30..90)), (1, 0));
    }

    #[test]
    fn a_row_is_picked_only_as_it_was_drawn() {
        let mut t = tree();
        let _ = spots::take();
        draw(&mut t, 80, 14);
        let drawn = spots::take();
        let pick = |x: u16, y: u16| match drawn.at(x, y) {
            Some((Spot::Pick(i), _)) => Some(*i),
            _ => None,
        };
        // the second favorite, a recent folder, and the second row of the tree
        for (x, y, to) in [
            (2, 2, (Part::Favorites, "/home/you")),
            (2, 5, (Part::Recent, "/usr/lib")),
            (40, 2, (Part::Tree, "/home")),
        ] {
            assert!(t.pick(pick(x, y).unwrap()));
            assert_eq!(at(&t), (to.0, to.1.into()));
        }
        assert_eq!((pick(2, 0), pick(2, 9)), (None, None), "a border, no row");
        assert!(!t.pick(0), "a heading");
        t.loaded(Path::new("/srv"), Ok(Vec::new()));
        assert!(!t.pick(1), "changed since");
    }

    #[test]
    fn a_label_is_cut_last() {
        let row = |name: &str, labeled| Row {
            path: "/srv/projects/the-end".into(),
            name: name.into(),
            depth: 0,
            kind: RowKind::Place,
            labeled,
            lasts: Vec::new(),
        };
        let labeled = row("웹 서버  /srv/projects/the-end", true);
        let line = |w| place_line(&labeled, None, w);
        assert_eq!(line(40).0, "웹 서버");
        assert_eq!(line(40).1, "/srv/projects/the-end");
        assert_eq!(line(20), ("웹 서버".into(), "…ts/the-end".into()));
        assert_eq!(line(9), ("웹 서버".into(), String::new()));
        assert_eq!(line(5), ("웹 …".into(), String::new()));
        let plain = row("/srv/projects/the-end", false);
        let (name, dir) = place_line(&plain, None, 40);
        assert_eq!((name.as_str(), dir.as_str()), ("the-end", "/srv/projects"));
    }

    #[test]
    fn sync_place_expands_transiently_keeps_user_opened_and_marks_inactive_folder() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        // Narrow mode (not boxed): sync_place does nothing
        let _ = draw(&mut t, 40, 10);
        assert!(!t.is_boxed());
        assert!(t.enter_part(Part::Favorites));
        assert!(t.sync_place().is_none(), "no sync when not boxed");
        assert!(t.enter_part(Part::Tree));

        // Wide mode (boxed): sync_place is active
        let _ = draw(&mut t, 90, 14);
        assert!(t.is_boxed());
        // User has `/`, `/home`, `/home/me` expanded originally.
        let orig_expanded = t.expanded.clone();
        assert!(!t.is_expanded(Path::new("/srv")));

        // Enter Favorites (on `/srv/web`) and sync: focus STAYS in Favorites,
        // tree opens `/srv` and `/srv/web` transiently and moves tree.cursor there.
        assert!(t.enter_part(Part::Favorites));
        let reads = t.sync_place().expect("within root");
        assert_eq!(t.part(), Part::Favorites, "focus stays in Favorites");
        assert_eq!(t.cursor, PathBuf::from("/srv/web"));
        assert!(t.is_expanded(Path::new("/srv")));
        assert!(reads.contains(&PathBuf::from("/srv")));

        // Simulate `/srv` loaded and `/srv/web` loaded
        t.loaded(Path::new("/srv"), Ok(vec![sub("/srv", "web")]));
        t.loaded(Path::new("/srv/web"), Ok(Vec::new()));

        // Move to second favorite (`/home/you`) and sync: `/srv` and `/srv/web`
        // (which only passing opened) MUST close again!
        t.move_by(1);
        let _ = t.sync_place();
        assert_eq!(t.part(), Part::Favorites);
        assert_eq!(t.cursor, PathBuf::from("/home/you"));
        assert!(
            !t.is_expanded(Path::new("/srv")),
            "branch opened only by passing must close when moving on"
        );
        assert!(
            !t.is_expanded(Path::new("/srv/web")),
            "leaf opened only by passing must close when moving on"
        );
        // User's own open folders remain untouched
        for d in &orig_expanded {
            assert!(t.is_expanded(d), "user-opened {d:?} must stay open");
        }

        // Inactive synced mark in tree: bold + underlined + title color, NOT cursor_bg
        let b = draw(&mut t, 90, 14);
        let rows = text(&b);
        let y_you = rows
            .iter()
            .position(|r| r.contains("└─") && r.contains("you"))
            .expect("synced folder visible in tree") as u16;
        // Find `y` of `you` in the tree box (x >= 30)
        let x_you = (30..90u16)
            .find(|&x| b[(x, y_you)].symbol() == "y")
            .expect("you cell in tree");
        assert_ne!(
            b[(x_you, y_you)].bg,
            theme.cursor_bg,
            "only the focused box may have cursor_bg"
        );
        assert!(
            b[(x_you, y_you)]
                .modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED),
            "synced folder mark must be bold + underlined for monochrome visibility"
        );

        // Pass over all remaining places and revert: expanded set matches original
        t.enter_part(Part::Recent);
        for _ in 0..3 {
            let _ = t.sync_place();
            t.move_by(1);
        }
        t.clear_place_preview();
        assert_eq!(
            t.expanded, orig_expanded,
            "after passing over places and reverting, tree must be as before"
        );

        // Failed / still-loading place is NOT re-queued by sync_place
        t.children
            .insert(PathBuf::from("/opt"), Children::Failed("missing".into()));
        t.enter_part(Part::Recent);
        t.end(); // `/opt`
        let reads_failed = t.sync_place().unwrap_or_default();
        assert!(
            !reads_failed.contains(&PathBuf::from("/opt")),
            "failed place must not be re-read on hover: {reads_failed:?}"
        );

        // No sync while search is active
        t.search_open();
        assert!(t.sync_place().is_none());
        t.search_cancel();

        // Tab from box to Tree keeps the synced folder open and lands cursor on it
        t.enter_part(Part::Favorites);
        t.move_by(-1); // back to `/srv/web`
        let _ = t.sync_place();
        assert!(t.enter_part(Part::Tree));
        assert_eq!(t.part(), Part::Tree);
        assert_eq!(t.cursor, PathBuf::from("/srv/web"));
        assert!(
            t.is_expanded(Path::new("/srv")),
            "Tab to tree keeps the synced branch open"
        );
    }

    #[test]
    fn go_to_drive_within_root_jumps_in_same_tree() {
        let mut t = TreeView::new(Path::new("/home/me"));
        t.loaded(Path::new("/"), Ok(vec![sub("/", "home"), sub("/", "mnt")]));
        t.loaded(Path::new("/home"), Ok(vec![sub("/home", "me")]));
        t.loaded(Path::new("/home/me"), Ok(Vec::new()));
        t.set_places(
            &[(PathBuf::from("/home/me"), Some("home".into()))],
            &[PathBuf::from("/tmp")],
        );
        let _ = draw(&mut t, 90, 14);
        assert!(t.enter_part(Part::Favorites));

        let reads = t.go_to_drive(PathBuf::from("/mnt/usb"));
        assert_eq!(t.root, PathBuf::from("/"));
        assert_eq!(t.part(), Part::Tree);
        assert_eq!(t.cursor, PathBuf::from("/mnt/usb"));
        assert!(t.is_expanded(Path::new("/mnt")));
        assert!(t.is_expanded(Path::new("/mnt/usb")));
        assert!(reads.contains(&PathBuf::from("/mnt")));
        assert!(reads.contains(&PathBuf::from("/mnt/usb")));
        assert!(t.has_places());
    }

    #[test]
    fn go_to_drive_outside_root_switches_root_and_keeps_places() {
        let mut t = TreeView::new(Path::new("/home/me"));
        t.loaded(Path::new("/"), Ok(vec![sub("/", "home")]));
        t.set_places(
            &[(PathBuf::from("/home/me"), Some("home".into()))],
            &[PathBuf::from("/tmp")],
        );
        t.search_open();
        assert!(t.search_active());

        // A synthetic root outside `/` (analogous to switching `C:\` -> `D:\` on Windows).
        let other = PathBuf::from("other_drive_root");
        let reads = t.go_to_drive(other.clone());
        assert_eq!(t.root, other);
        assert_eq!(t.start, other);
        assert_eq!(t.cursor, other);
        assert!(!t.search_active());
        assert!(t.has_places(), "favorites and recent must be preserved");
        assert_eq!(reads, vec![other.clone()]);
        assert!(!t.children.contains_key(Path::new("/")));
        assert!(matches!(t.children.get(&other), Some(Children::Loading)));

        // Operations on the new root stay on it and never pull in the old drive.
        t.loaded(&other, Ok(vec![sub(&other.to_string_lossy(), "sub")]));
        t.home();
        assert_eq!(t.cursor, other);
        assert!(
            t.rows()
                .iter()
                .filter(|r| matches!(r.kind, RowKind::Folder { .. }))
                .all(|r| !r.path.starts_with("/home")),
            "folder rows after cross-root switch must not include old drive"
        );
        t.collapse_all();
        assert_eq!(t.cursor, other);
    }
}
