//! The folder jump popup (Alt+Z): a query line, a status line and the ranked
//! folders ([`crate::dirjump`]). Every row is in memory (favorites, hdir's
//! own record, zoxide's answer when it came), so a key is answered at once,
//! with no engine and no waiting: the rows on screen are always those of
//! the text on screen.
//!
//! The cursor starts on the best row and goes back to it when the text
//! changes. When zoxide's answer comes in later the rows are ranked again,
//! and the cursor stays on the folder it was on (wherever that went), so a
//! row chosen a moment before is the row Enter acts on.

use crate::spots;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::dirjump::{Candidate, Pool};
use crate::zoxide::{Failure, Row};

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    None,
    Close,
    /// Close and take the active panel to this folder.
    Go(PathBuf),
    /// The user took this folder out of hdir's own history: save that.
    Forget(PathBuf),
}

/// Where zoxide stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Zox {
    /// Turned off (config): not mentioned.
    Off,
    /// Asked, no answer yet.
    Loading,
    /// Answered with this many folders.
    Ready(usize),
    /// Not installed.
    Missing,
    Failed(String),
}

pub struct DirJumpView {
    pub query: String,
    /// Caret in the query, as a char index.
    pub caret: usize,
    pool: Pool,
    /// The rows shown: indexes into the pool, best first.
    rows: Vec<usize>,
    pub cursor: usize,
    pub scroll: usize,
    pub zox: Zox,
    /// A folder left out while nothing is typed (where the panel is).
    hide: Option<PathBuf>,
    /// Said instead of the status until the next key that changes something.
    note: Option<String>,
    /// Tab put the keys on the list: `8` forgets there (as F8), any other
    /// character goes back to the query and is typed.
    pub on_list: bool,
}

impl DirJumpView {
    pub fn open(pool: Pool, zox: Zox) -> Self {
        let rows = pool.rank("");
        DirJumpView {
            query: String::new(),
            caret: 0,
            pool,
            rows,
            cursor: 0,
            scroll: 0,
            zox,
            hide: None,
            note: None,
            on_list: false,
        }
    }

    /// Leave `path` out of the list while nothing is typed.
    pub fn hide_when_blank(&mut self, path: PathBuf) {
        self.hide = Some(path);
        self.rerank(None);
    }

    /// The row under the cursor.
    pub fn current(&self) -> Option<&Candidate> {
        self.pool.get(*self.rows.get(self.cursor)?)
    }

    /// How many rows are listed.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The listed rows in order.
    pub fn rows(&self) -> Vec<&Candidate> {
        self.rows.iter().filter_map(|&i| self.pool.get(i)).collect()
    }

    /// List the rows of the query again; the cursor goes to `keep`'s row
    /// when it is listed, else to the best.
    fn rerank(&mut self, keep: Option<PathBuf>) {
        self.rows = self.pool.rank(&self.query);
        if crate::fuzzy::Query::parse(&self.query).is_empty()
            && let Some(at) = self.hide.as_deref().and_then(|p| self.pool.find(p))
        {
            self.rows.retain(|r| *r != at);
        }
        self.cursor = keep
            .and_then(|p| self.pool.find(&p))
            .and_then(|i| self.rows.iter().position(|r| *r == i))
            .unwrap_or(0);
    }

    /// Put zoxide's answer among the rows (the cursor stays on its folder).
    pub fn merge_zoxide(&mut self, answer: Result<Vec<Row>, Failure>) {
        match answer {
            Ok(rows) => {
                let keep = self.current().map(|c| c.path.clone());
                self.pool.add_zoxide(&rows);
                self.zox = Zox::Ready(rows.len());
                self.rerank(keep);
            }
            Err(Failure::Missing) => self.zox = Zox::Missing,
            Err(Failure::Failed(why)) => self.zox = Zox::Failed(why),
        }
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    fn edit(&mut self, key: KeyEvent) {
        let before = self.query.clone();
        let _ = crate::dialog::input_key(&mut self.query, &mut self.caret, key);
        if self.query != before {
            self.note = None;
            self.rerank(None);
        }
    }

    /// F8: take the row's folder out of hdir's history.
    fn forget(&mut self) -> Event {
        let Some(&at) = self.rows.get(self.cursor) else {
            return Event::None;
        };
        let Some(path) = self.pool.get(at).map(|c| c.path.clone()) else {
            return Event::None;
        };
        if !self.pool.forget_own(at) {
            self.note = Some(crate::tr!(
                "hdir 기록에 없는 항목: 즐겨찾기·zoxide 항목은 지우지 않음",
                "Row is not in hdir's history: favorites and zoxide entries are never removed"
            ));
            return Event::None;
        }
        self.note = None;
        let was = self.cursor;
        self.rerank(None);
        self.cursor = was.min(self.rows.len().saturating_sub(1));
        Event::Forget(path)
    }

    /// What a key does. Every character is query text (`j k q + -` too); the
    /// keys below are fixed, as in the file jump.
    pub fn key(&mut self, key: KeyEvent, page: usize) -> Event {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = page.max(1) as isize;
        match key.code {
            KeyCode::Esc => return Event::Close,
            KeyCode::Enter => {
                if let Some(c) = self.current() {
                    return Event::Go(c.path.clone());
                }
            }
            KeyCode::F(8) => return self.forget(),
            KeyCode::Tab => self.on_list = !self.on_list,
            KeyCode::Char('8') if self.on_list && !ctrl && !alt => return self.forget(),
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('p') if ctrl && !alt => self.move_by(-1),
            KeyCode::Char('n') if ctrl && !alt => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            _ => {
                if matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
                    self.on_list = false;
                }
                self.edit(key);
            }
        }
        Event::None
    }

    /// The line under the query: a note, or the count, what the letters at
    /// the start of a row mean, and where zoxide stands.
    pub fn status(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        let n = self.rows.len();
        let mut out = crate::tr!(
            "{n}개 · F 즐겨찾기 · H hdir",
            "{n} folders · F favorite · H hdir"
        );
        if self.zox != Zox::Off {
            out.push_str(" · Z zoxide");
        }
        match &self.zox {
            Zox::Off => {}
            Zox::Loading => out.push_str(&crate::tr!(" · zoxide 읽는 중…", " · zoxide loading…")),
            Zox::Ready(k) => out.push_str(&crate::tr!(" · zoxide {k}개", " · zoxide {k} folders")),
            Zox::Missing => out.push_str(&crate::tr!(" · zoxide 없음", " · zoxide not found")),
            Zox::Failed(why) => {
                let why = crate::search_view::clean(why);
                out.push_str(&crate::tr!(
                    " · zoxide 실패: {why}",
                    " · zoxide failed: {why}"
                ));
            }
        }
        out
    }

    /// What the list says when it has no rows.
    fn empty_note(&self) -> Option<&'static str> {
        if !self.rows.is_empty() {
            None
        } else if crate::fuzzy::Query::parse(&self.query).is_empty() {
            Some(crate::i18n::t(
                "아직 폴더가 없음: 머문 폴더가 여기에 쌓임",
                "No folders yet: the ones you stay in are listed here",
            ))
        } else {
            Some(crate::i18n::t("일치하는 폴더 없음", "No match"))
        }
    }
}

/// How wide the popup is in a window `frame_width` columns wide.
pub fn popup_width(frame_width: u16) -> usize {
    (frame_width as usize).min(MAX_WIDTH)
}

const MAX_WIDTH: usize = 100;
const MAX_HEIGHT: u16 = 24;

/// The bottom line of the popup: a message, a note (a job waits for an
/// answer) and the keys; Enter and Esc always stay.
pub fn hint_line(on_list: bool, msg: Option<&str>, note: Option<&str>, width: usize) -> String {
    let full = if on_list {
        crate::i18n::t(
            "Enter 이동 · 8 기록에서 지움 · Tab 입력 · Esc 닫기",
            "Enter go · 8 forget · Tab type · Esc close",
        )
    } else {
        crate::i18n::t(
            "Enter 이동 · F8 지움 · Tab 목록 · Esc 닫기",
            "Enter go · F8 forget · Tab list · Esc close",
        )
    };
    let short = crate::i18n::t("Enter 이동 · Esc 닫기", "Enter go · Esc close");
    crate::jump_view::hint_line_with(full, short, msg, note, width)
}

/// The three letters before a row: F (favorite), H (hdir's history), Z
/// (zoxide), or a dot where the source does not have the folder.
fn tags(c: &Candidate) -> String {
    let s = c.sources;
    [(s.favorite, 'F'), (s.own, 'H'), (s.zoxide, 'Z')]
        .iter()
        .map(|(on, ch)| if *on { *ch } else { '·' })
        .collect()
}

/// One row as text: the tags, the label, the path (its front is cut when
/// the row is too wide: the name is the end).
fn row_text(c: &Candidate, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let clean = crate::search_view::clean;
    let path = clean(&crate::ui::tilde_path(&c.path));
    let head = format!("{} ", tags(c));
    let label = c
        .label
        .as_deref()
        .map(|l| format!("{}  ", clean(l)))
        .filter(|l| width.saturating_sub(head.width() + l.width()) >= 12)
        .unwrap_or_default();
    let room = width.saturating_sub(head.width() + label.width());
    format!("{head}{label}{}", crate::ui::tail_width(&path, room))
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut DirJumpView,
    theme: &crate::theme::Theme,
    hint: &str,
) {
    use ratatui::layout::Rect;
    use ratatui::style::Style;
    use ratatui::text::Line;
    use ratatui::widgets::{Block, Borders, Paragraph};

    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let area = crate::dialog::centered(
        frame.area(),
        frame.area().width.min(MAX_WIDTH as u16),
        frame.area().height.min(MAX_HEIGHT),
    );
    crate::dialog::clear(frame, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(crate::ui::tail_width(
            &format!(" {} ", crate::i18n::t("폴더 점프", "Jump to folder")),
            (area.width as usize).saturating_sub(2),
        ))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = inner.width as usize;
    let query_row = Rect { height: 1, ..inner };
    crate::jump_view::draw_query_line(frame, query_row, &view.query, view.caret, base);
    if inner.height < 2 {
        return;
    }
    frame.render_widget(
        Paragraph::new(crate::ui::fit_width(&view.status(), w))
            .style(Style::default().fg(theme.status_fg).bg(theme.status_bg)),
        Rect {
            y: inner.y + 1,
            height: 1,
            ..inner
        },
    );
    if inner.height < 3 {
        return;
    }
    let list = Rect {
        y: inner.y + 2,
        height: inner.height - 2,
        ..inner
    };
    if let Some(note) = view.empty_note() {
        frame.render_widget(
            Paragraph::new(crate::ui::fit_width(note, w)).style(base),
            list,
        );
        return;
    }
    let rows = list.height as usize;
    view.scroll = crate::ui::visible_offset(view.cursor, view.scroll, rows);
    spots::note_lines(list, view.scroll, view.cursor, view.rows().len());
    let lines: Vec<Line> = view
        .rows()
        .into_iter()
        .enumerate()
        .skip(view.scroll)
        .take(rows)
        .map(|(i, c)| {
            let style = if i == view.cursor {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            } else {
                base.fg(theme.dir)
            };
            Line::styled(row_text(c, w), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frecency::{Frecency, Rules};
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::Path;

    const T0: u64 = 1_700_000_000;
    const UNIX: Rules = Rules {
        windows: false,
        fold_case: false,
        compose: false,
    };

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_text(v: &mut DirJumpView, text: &str) {
        for c in text.chars() {
            assert_eq!(v.key(key(KeyCode::Char(c)), 10), Event::None, "{c}");
        }
    }

    fn zrow(p: &str, s: f64) -> Row {
        Row {
            path: PathBuf::from(p),
            score: s,
        }
    }

    /// Favorites, hdir's visits (path, count) and optionally zoxide's rows.
    fn view(favs: &[(&str, Option<&str>)], visits: &[(&str, usize)], zox: Zox) -> DirJumpView {
        let mut pool = Pool::new(UNIX);
        let favs: Vec<(PathBuf, Option<String>)> = favs
            .iter()
            .map(|(p, l)| (PathBuf::from(p), l.map(String::from)))
            .collect();
        pool.add_favorites(&favs);
        let mut db = Frecency::default();
        for (p, n) in visits {
            for _ in 0..*n {
                db.visit(Path::new(p), T0);
            }
        }
        pool.add_own(&db, T0 + 5);
        DirJumpView::open(pool, zox)
    }

    fn paths(v: &DirJumpView) -> Vec<String> {
        v.rows()
            .iter()
            .map(|c| c.path.display().to_string())
            .collect()
    }

    fn cur(v: &DirJumpView) -> String {
        v.current().unwrap().path.display().to_string()
    }

    #[test]
    fn dirjump_view_opens_on_the_best_row_with_everything_listed() {
        let v = view(
            &[("/fav", Some("즐겨찾기"))],
            &[("/hot", 9), ("/cold", 1)],
            Zox::Off,
        );
        assert_eq!(paths(&v), ["/hot", "/fav", "/cold"]);
        assert_eq!(v.cursor, 0);
        assert_eq!(cur(&v), "/hot");
        assert_eq!(v.len(), 3);
    }

    #[test]
    fn dirjump_view_typing_narrows_the_rows_and_puts_the_cursor_on_the_best() {
        let mut v = view(
            &[],
            &[("/a/src", 1), ("/b/docs", 5), ("/c/srcs-old", 9)],
            Zox::Off,
        );
        v.key(key(KeyCode::Down), 10);
        v.key(key(KeyCode::Down), 10);
        assert_eq!(v.cursor, 2);
        type_text(&mut v, "src");
        assert_eq!(v.cursor, 0);
        assert!(!paths(&v).contains(&"/b/docs".to_string()));
        assert_eq!(cur(&v), "/a/src", "the tighter match first");
        // every letter is query text, whatever it would be elsewhere
        let mut v = view(&[], &[("/a/jkq", 1)], Zox::Off);
        type_text(&mut v, "jkq+-*");
        assert_eq!(v.query, "jkq+-*");
        assert!(v.is_empty());
    }

    #[test]
    fn dirjump_view_enter_goes_to_the_row_under_the_cursor() {
        let mut v = view(&[], &[("/a/한글 폴더", 3), ("/b/it's", 1)], Zox::Off);
        assert_eq!(
            v.key(key(KeyCode::Enter), 10),
            Event::Go(PathBuf::from("/a/한글 폴더"))
        );
        v.key(key(KeyCode::Down), 10);
        assert_eq!(
            v.key(key(KeyCode::Enter), 10),
            Event::Go(PathBuf::from("/b/it's"))
        );
        type_text(&mut v, "zzzz");
        assert!(v.is_empty());
        assert_eq!(v.key(key(KeyCode::Enter), 10), Event::None, "no row");
        assert_eq!(v.key(key(KeyCode::Esc), 10), Event::Close);
    }

    #[test]
    fn dirjump_view_arrows_stop_at_the_ends_and_pages_move_by_the_page() {
        let visits: Vec<(String, usize)> = (0..30).map(|i| (format!("/d{i:02}"), 30 - i)).collect();
        let visits: Vec<(&str, usize)> = visits.iter().map(|(p, n)| (p.as_str(), *n)).collect();
        let mut v = view(&[], &visits, Zox::Off);
        v.key(key(KeyCode::Up), 10);
        assert_eq!(v.cursor, 0);
        v.key(key(KeyCode::Down), 10);
        v.key(ctrl('n'), 10);
        assert_eq!(v.cursor, 2);
        v.key(ctrl('p'), 10);
        assert_eq!(v.cursor, 1);
        v.key(key(KeyCode::PageDown), 10);
        assert_eq!(v.cursor, 11);
        v.key(key(KeyCode::PageUp), 10);
        assert_eq!(v.cursor, 1);
        for _ in 0..5 {
            v.key(key(KeyCode::PageDown), 10);
        }
        assert_eq!(v.cursor, 29, "stops at the last row");
        v.key(key(KeyCode::Down), 10);
        assert_eq!(v.cursor, 29);
    }

    #[test]
    fn dirjump_view_the_query_line_edits_with_the_caret_keys() {
        let mut v = view(&[], &[("/proj", 1)], Zox::Off);
        type_text(&mut v, "prox");
        v.key(key(KeyCode::Backspace), 10);
        assert_eq!((v.query.as_str(), v.caret), ("pro", 3));
        v.key(key(KeyCode::Left), 10);
        v.key(key(KeyCode::Char('x')), 10);
        assert_eq!((v.query.as_str(), v.caret), ("prxo", 3));
        v.key(key(KeyCode::Home), 10);
        v.key(key(KeyCode::Delete), 10);
        assert_eq!(v.query, "rxo");
        v.key(ctrl('u'), 10);
        assert_eq!((v.query.as_str(), v.caret), ("", 0));
        assert_eq!(v.len(), 1, "back to everything");
    }

    #[test]
    fn dirjump_view_zoxide_rows_arrive_while_the_cursor_stays_on_its_folder() {
        let mut v = view(&[], &[("/a", 3), ("/b", 2), ("/c", 1)], Zox::Loading);
        v.key(key(KeyCode::Down), 10);
        assert_eq!(cur(&v), "/b");
        // zoxide knows two folders hotter than all of these
        v.merge_zoxide(Ok(vec![zrow("/z/one", 900.0), zrow("/z/two", 800.0)]));
        assert_eq!(v.zox, Zox::Ready(2));
        assert_eq!(cur(&v), "/b", "the chosen row did not change");
        assert_eq!(v.len(), 5);
        assert_eq!(v.key(key(KeyCode::Enter), 10), Event::Go("/b".into()));
    }

    #[test]
    fn dirjump_view_zoxide_arriving_after_typing_keeps_the_best_row_the_user_sees() {
        let mut v = view(&[], &[("/a/proj", 1)], Zox::Loading);
        type_text(&mut v, "proj");
        assert_eq!(cur(&v), "/a/proj");
        v.merge_zoxide(Ok(vec![zrow("/z/proj", 5000.0), zrow("/a/proj", 1.0)]));
        assert_eq!(cur(&v), "/a/proj", "still the row that was on screen");
        assert_eq!(v.len(), 2);
        assert!(v.rows()[v.cursor].sources.zoxide, "now also from zoxide");
    }

    #[test]
    fn dirjump_view_zoxide_arriving_into_an_empty_list_puts_the_cursor_on_the_first_row() {
        let mut v = view(&[], &[], Zox::Loading);
        assert!(v.current().is_none());
        v.merge_zoxide(Ok(vec![zrow("/z/a", 5.0), zrow("/z/b", 9.0)]));
        assert_eq!(cur(&v), "/z/b");
        assert_eq!(v.cursor, 0);
    }

    #[test]
    fn dirjump_view_zoxide_that_is_missing_or_failed_changes_no_rows_and_is_named() {
        with_lang(Lang::En, || {
            let mut v = view(&[], &[("/a", 1)], Zox::Loading);
            assert!(v.status().contains("zoxide"), "{}", v.status());
            v.merge_zoxide(Err(Failure::Missing));
            assert_eq!(v.zox, Zox::Missing);
            assert!(v.status().contains("zoxide not found"), "{}", v.status());
            assert_eq!(paths(&v), ["/a"]);
            let mut v = view(&[], &[("/a", 1)], Zox::Loading);
            v.merge_zoxide(Err(Failure::Failed("database locked".into())));
            assert!(v.status().contains("database locked"), "{}", v.status());
            assert_eq!(paths(&v), ["/a"]);
            let off = view(&[], &[("/a", 1)], Zox::Off);
            assert!(!off.status().contains("zoxide"), "{}", off.status());
            assert!(!off.status().contains("Z "), "{}", off.status());
        });
        with_lang(Lang::Ko, || {
            let mut v = view(&[], &[("/a", 1)], Zox::Loading);
            v.merge_zoxide(Err(Failure::Missing));
            assert!(v.status().contains("zoxide 없음"), "{}", v.status());
        });
    }

    #[test]
    fn dirjump_view_f8_takes_a_folder_out_of_hdirs_history_only() {
        with_lang(Lang::En, || {
            let mut v = view(&[("/fav", None)], &[("/gone", 3), ("/fav", 2)], Zox::Off);
            // the cursor is on /gone (hottest)
            assert_eq!(cur(&v), "/fav");
            v.key(key(KeyCode::Down), 10);
            assert_eq!(cur(&v), "/gone");
            assert_eq!(
                v.key(key(KeyCode::F(8)), 10),
                Event::Forget(PathBuf::from("/gone"))
            );
            assert_eq!(paths(&v), ["/fav"]);
            assert_eq!(v.cursor, 0, "the cursor stays on a valid row");
            // a favorite that has history loses the history, not the row
            assert_eq!(
                v.key(key(KeyCode::F(8)), 10),
                Event::Forget(PathBuf::from("/fav"))
            );
            assert_eq!(paths(&v), ["/fav"]);
            // now nothing of hdir's is left on it: F8 says why it did nothing
            assert_eq!(v.key(key(KeyCode::F(8)), 10), Event::None);
            assert!(v.status().contains("not in hdir"), "{}", v.status());
            // the note goes with the next change
            type_text(&mut v, "f");
            assert!(!v.status().contains("not in hdir"));
        });
    }

    #[test]
    fn dirjump_view_a_zoxide_only_row_cannot_be_forgotten() {
        let mut v = view(&[], &[], Zox::Loading);
        v.merge_zoxide(Ok(vec![zrow("/z/only", 5.0)]));
        assert_eq!(v.key(key(KeyCode::F(8)), 10), Event::None);
        assert_eq!(v.len(), 1);
    }

    fn draw(v: &mut DirJumpView, w: u16, h: u16) -> Vec<String> {
        let theme = crate::theme::resolve("mdir", &[]).0;
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let hint = hint_line(false, None, None, popup_width(w));
        t.draw(|f| render(f, v, &theme, &hint)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                // a wide letter fills two cells: its text is in the first
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let symbol = buf[(x, y)].symbol();
                    row.push_str(symbol);
                    x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
                }
                row
            })
            .collect()
    }

    #[test]
    fn dirjump_view_is_drawn_at_80_columns_in_both_languages() {
        for (lang, title, hint, legend) in [
            (Lang::En, "Jump to folder", "Enter go", "favorite"),
            (Lang::Ko, "폴더 점프", "Enter 이동", "즐겨찾기"),
        ] {
            with_lang(lang, || {
                let mut v = view(
                    &[("/w/docs", Some("회사 문서"))],
                    &[("/w/docs", 3), ("/w/한글 폴더", 2)],
                    Zox::Loading,
                );
                v.merge_zoxide(Ok(vec![zrow("/w/docs", 10.0), zrow("/z/only", 4.0)]));
                let rows = draw(&mut v, 80, 12);
                assert!(rows[0].contains(title), "{}", rows[0]);
                assert!(rows[1].starts_with("│> "), "{}", rows[1]);
                assert!(rows[2].contains(legend), "{}", rows[2]);
                assert!(rows[11].contains(hint), "{}", rows[11]);
                // the best row has the three sources and the label
                assert!(rows[3].contains("FHZ"), "{}", rows[3]);
                assert!(rows[3].contains("회사 문서"), "{}", rows[3]);
                assert!(rows[3].contains("/w/docs"), "{}", rows[3]);
                assert!(rows[4].contains("·H·"), "{}", rows[4]);
                assert!(rows.iter().any(|r| r.contains("한글 폴더")));
                assert!(
                    rows.iter()
                        .any(|r| r.contains("··Z") && r.contains("/z/only"))
                );
                for r in &rows {
                    assert_eq!(unicode_width::UnicodeWidthStr::width(r.as_str()), 80, "{r}");
                }
            });
        }
    }

    #[test]
    fn dirjump_view_a_long_path_loses_its_front_not_its_name() {
        let long = format!("/{}/deep/project-name", "very-long-folder".repeat(8));
        let mut v = view(&[], &[(&long, 1)], Zox::Off);
        let rows = draw(&mut v, 60, 8);
        let row = rows.iter().find(|r| r.contains("project-name")).unwrap();
        assert!(row.contains("deep/project-name"), "{row}");
    }

    #[test]
    fn dirjump_view_a_small_window_still_draws_without_failing() {
        for (w, h) in [
            (80, 24),
            (40, 6),
            (30, 4),
            (20, 3),
            (12, 2),
            (5, 1),
            (1, 1),
            (0, 0),
        ] {
            let mut v = view(
                &[("/f", Some("라벨"))],
                &[("/a/한글", 1), ("/b", 1)],
                Zox::Loading,
            );
            type_text(&mut v, "a");
            let rows = draw(&mut v, w, h);
            assert_eq!(rows.len(), h as usize);
        }
        let mut v = view(&[], &[("/a", 1)], Zox::Off);
        let rows = draw(&mut v, 40, 6);
        assert!(
            rows[0].contains("Jump") || rows[0].contains("폴더"),
            "{}",
            rows[0]
        );
        assert!(
            rows[5].contains("Enter") && rows[5].contains("Esc"),
            "{}",
            rows[5]
        );
    }

    #[test]
    fn dirjump_view_an_empty_list_says_what_to_do() {
        with_lang(Lang::En, || {
            let mut v = view(&[], &[], Zox::Off);
            let rows = draw(&mut v, 80, 8);
            assert!(
                rows.iter().any(|r| r.contains("No folders yet")),
                "{rows:?}"
            );
            let mut v = view(&[], &[("/a", 1)], Zox::Off);
            type_text(&mut v, "zzz");
            let rows = draw(&mut v, 80, 8);
            assert!(rows.iter().any(|r| r.contains("No match")), "{rows:?}");
        });
        with_lang(Lang::Ko, || {
            let mut v = view(&[], &[], Zox::Off);
            let rows = draw(&mut v, 80, 8);
            assert!(
                rows.iter().any(|r| r.contains("아직 폴더가 없음")),
                "{rows:?}"
            );
        });
    }

    #[test]
    fn dirjump_view_the_hint_keeps_enter_and_esc_and_the_job_note() {
        with_lang(Lang::En, || {
            let wide = hint_line(false, None, None, 100);
            assert!(wide.contains("Enter") && wide.contains("F8") && wide.contains("Esc"));
            let narrow = hint_line(false, None, None, 24);
            assert!(
                narrow.contains("Enter") && narrow.contains("Esc"),
                "{narrow}"
            );
            let both = hint_line(
                false,
                Some("an editor failed"),
                Some("Job #3 needs an answer"),
                100,
            );
            assert!(
                both.contains("an editor failed") && both.contains("Job #3"),
                "{both}"
            );
            assert!(both.contains("Enter") && both.contains("Esc"));
            let tight = hint_line(false, Some("a long message here"), Some("Job #3"), 40);
            assert!(tight.contains("Job #3") && tight.contains("Esc"), "{tight}");
            assert!(
                unicode_width::UnicodeWidthStr::width(tight.as_str()) <= 36,
                "{tight}"
            );
        });
        assert_eq!(popup_width(200), 100, "a wide window gets a bounded popup");
        assert_eq!(popup_width(50), 50);
    }
}
