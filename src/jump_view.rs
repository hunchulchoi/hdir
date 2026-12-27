//! The popup of the jump to a file below the active folder (Ctrl+P): the
//! query line, the cursor, the status and the drawing. The engine behind it
//! is [`crate::jump`]; the app only opens it, feeds it keys and draws it.
//!
//! The cursor starts on the best match and follows the best one until the
//! user moves it; after that it stays on its entry while results stream in
//! (an entry pushed out of the best results stays as an extra last row).
//! A new query puts the cursor back on the best. Enter, F3 and the like act
//! on the results of the query that is on screen: while the results of the
//! last keystroke are still being worked out they do nothing.

use crate::spots;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::jump::{Config, Handle, Hit, Snapshot, Unread, Walk};
use crate::search_view::Slots;

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    None,
    /// Close the popup.
    Close,
    /// Close it and go to this path (a panel on its folder, the cursor on it).
    Go(PathBuf),
    /// View this file (the popup stays).
    View(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// No walker slot is free: the walk starts when one is.
    Waiting,
    Reading,
    Done {
        capped: bool,
        skipped: usize,
        unread: Unread,
    },
    /// The walker or the engine died, or could not start.
    Failed,
}

pub struct JumpView {
    pub root: PathBuf,
    pub query: String,
    /// Caret in the query, as a char index.
    pub caret: usize,
    pub hits: Vec<Hit>,
    pub cursor: usize,
    pub scroll: usize,
    pub matched: usize,
    pub total: usize,
    pub git_ignore: bool,
    walk: Walk,
    hidden: bool,
    /// The newest query asked, and whether `hits` answer it.
    rev: u64,
    fresh: bool,
    /// The user moved the cursor since the last query.
    moved: bool,
    /// The query has no word that has to match: nothing is searched.
    blank: bool,
    handle: Option<Handle>,
    slots: Slots,
    cfg: Config,
    /// The walk has not started: no slot was free.
    waiting: bool,
    broken: bool,
    /// Rows asked to move while the results were not those of the query: they
    /// are made on the new results.
    pending: Vec<isize>,
    /// What `poll` last reported of the state (see [`JumpView::poll`]).
    shown: (State, bool),
    /// When the wait for a slot began.
    waiting_from: Instant,
    /// When the query last changed.
    edited_at: Instant,
    clock: Clock,
}

/// Where "now" comes from (tests set their own).
pub type Clock = std::sync::Arc<dyn Fn() -> Instant + Send + Sync>;

/// Arrows pressed before the results of a new query came wait for an answer
/// that covers the whole walk, but not longer than this after the last
/// change of the query (a walk can take seconds; the keys must not stay dead
/// that long, and 300 ms is past the first, weakest answers of a typing burst).
const MOVE_WAIT: Duration = Duration::from_millis(300);

/// How long a wait for a slot is plain "waiting" before it says a search
/// may be stuck.
const WAIT_NOTE: Duration = Duration::from_secs(1);

impl JumpView {
    /// Open the popup on `root`: start the engine and (when a slot is free)
    /// the walk. `git_ignore`: leave out what `.gitignore` leaves out.
    pub fn open(root: PathBuf, hidden: bool, git_ignore: bool, slots: Slots, cfg: Config) -> Self {
        let mut view = JumpView {
            root,
            query: String::new(),
            caret: 0,
            hits: Vec::new(),
            cursor: 0,
            scroll: 0,
            matched: 0,
            total: 0,
            git_ignore,
            walk: Walk::Reading,
            hidden,
            rev: 0,
            fresh: true,
            moved: false,
            blank: true,
            handle: None,
            slots,
            cfg,
            waiting: true,
            broken: false,
            pending: Vec::new(),
            shown: (State::Waiting, false),
            waiting_from: Instant::now(),
            edited_at: Instant::now(),
            clock: std::sync::Arc::new(Instant::now),
        };
        view.begin();
        view.shown = (view.state(), view.stuck());
        view
    }

    /// Use `clock` for the wait for a slot (tests).
    #[cfg(test)]
    pub(crate) fn set_clock(&mut self, clock: Clock) {
        self.waiting_from = clock();
        self.edited_at = self.waiting_from;
        self.clock = clock;
        self.shown = (self.state(), self.stuck());
    }

    /// Make the popup believe its engine died (tests).
    #[cfg(test)]
    pub(crate) fn kill_engine(&self) {
        self.handle.as_ref().expect("a handle").kill_engine();
    }

    /// Waiting for a slot for so long that something is likely stuck.
    fn stuck(&self) -> bool {
        self.waiting && (self.clock)().saturating_duration_since(self.waiting_from) >= WAIT_NOTE
    }

    /// A view with no engine behind it: snapshots are put in by hand.
    #[cfg(test)]
    pub(crate) fn fed(root: PathBuf, cfg: Config) -> JumpView {
        let slots = Slots::new(Default::default(), 2);
        let mut view = JumpView::open(root, false, true, slots, cfg.clone());
        view.handle = Some(Handle::detached(cfg));
        view.waiting = false;
        view
    }

    /// Put a snapshot where the next poll finds it (tests).
    #[cfg(test)]
    pub(crate) fn offer(&self, snap: Snapshot) {
        self.handle.as_ref().expect("a handle").offer(snap);
    }

    /// The revision of the newest query (tests).
    #[cfg(test)]
    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    /// Start (or restart) the engine and the walk for the current settings.
    fn begin(&mut self) {
        // a new engine counts its revisions from 0
        self.rev = 0;
        self.pending.clear();
        self.waiting_from = (self.clock)();
        self.edited_at = self.waiting_from;
        self.handle = Handle::start(self.cfg.clone()).ok();
        self.broken = self.handle.is_none();
        self.waiting = true;
        self.walk = Walk::Reading;
        self.hits.clear();
        self.matched = 0;
        self.total = 0;
        self.cursor = 0;
        self.scroll = 0;
        self.moved = false;
        self.fresh = self.blank;
        if let Some(h) = &self.handle
            && !self.blank
        {
            self.rev = h.query(&self.query);
        }
        self.try_start();
    }

    /// Start the walk when a slot is free (else stay waiting).
    fn try_start(&mut self) {
        if !self.waiting || self.broken {
            return;
        }
        let Some(handle) = &self.handle else { return };
        let Some(slot) = self.slots.take() else {
            return;
        };
        self.waiting = false;
        if handle
            .walk(self.root.clone(), self.hidden, self.git_ignore, slot)
            .is_err()
        {
            self.broken = true;
        }
    }

    pub fn state(&self) -> State {
        let dead = self.broken || self.handle.as_ref().is_none_or(Handle::failed);
        match self.walk {
            _ if dead => State::Failed,
            Walk::Failed => State::Failed,
            _ if self.waiting => State::Waiting,
            Walk::Reading => State::Reading,
            Walk::Done {
                capped,
                skipped,
                unread,
            } => State::Done {
                capped,
                skipped,
                unread,
            },
        }
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.cursor)
    }

    /// The results of the query on screen are in.
    pub fn is_fresh(&self) -> bool {
        self.fresh
    }

    pub fn path_of(&self, hit: &Hit) -> PathBuf {
        self.root.join(&hit.rel)
    }

    /// Take what the engine published; true when the screen has to change:
    /// new results, or a different state (also one that happened between two
    /// polls, like an engine that died, or a wait that began to look stuck).
    pub fn poll(&mut self) -> bool {
        self.try_start();
        let mut changed = false;
        if let Some(snap) = self.handle.as_ref().and_then(Handle::take) {
            changed |= self.apply(snap);
        }
        changed |= self.release_moves();
        let now = (self.state(), self.stuck());
        changed |= now != self.shown;
        self.shown = now;
        changed
    }

    fn apply(&mut self, snap: Snapshot) -> bool {
        if snap.rev != self.rev {
            return false; // for a query that was changed since
        }
        // the entry the user moved to keeps the cursor
        let kept = self
            .moved
            .then(|| self.hits.get(self.cursor).cloned())
            .flatten();
        self.hits = snap.hits;
        self.matched = snap.matched;
        self.total = snap.total;
        self.walk = snap.walk;
        self.fresh = true;
        self.cursor = 0;
        if let Some(hit) = kept {
            match self.hits.iter().position(|h| h.rel == hit.rel) {
                Some(at) => self.cursor = at,
                None => {
                    self.hits.push(hit);
                    self.cursor = self.hits.len() - 1;
                }
            }
        }
        true
    }

    /// Make the moves queued before the results came, in the order they were
    /// pressed (each stops at the ends): at the first answer that has hits
    /// and is either complete (the walk ended) or has stood [`MOVE_WAIT`]
    /// since the query last changed. Until then the cursor follows the best,
    /// which may be a weak early one. A finished walk with no hits drops
    /// them. True when the cursor moved.
    fn release_moves(&mut self) -> bool {
        if self.pending.is_empty() || !self.fresh {
            return false;
        }
        let ended = self.walk != Walk::Reading;
        if self.hits.is_empty() {
            if ended {
                self.pending.clear();
            }
            return false;
        }
        let waited = (self.clock)().saturating_duration_since(self.edited_at) >= MOVE_WAIT;
        if !ended && !waited {
            return false;
        }
        self.replay_moves()
    }

    /// Make the queued moves on the rows now shown (there are some). True
    /// when the cursor moved.
    fn replay_moves(&mut self) -> bool {
        let last = self.hits.len() - 1;
        let before = self.cursor;
        for delta in std::mem::take(&mut self.pending) {
            self.cursor = self.cursor.saturating_add_signed(delta).min(last);
        }
        self.moved = true;
        self.cursor != before
    }

    /// A key that acts on the row: the arrows pressed before it come first,
    /// on the answer the screen shows, so the row acted on is the one the
    /// user pressed Enter on. With no usable answer yet they stay queued.
    fn settle_moves(&mut self) {
        if self.fresh && !self.hits.is_empty() && !self.pending.is_empty() {
            self.replay_moves();
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        if !self.fresh || !self.pending.is_empty() {
            // the rows on screen are the old query's, or moves are waiting
            // for the walk to end: this one waits behind them
            self.pending.push(delta);
            return;
        }
        let last = self.hits.len().saturating_sub(1);
        let to = self.cursor.saturating_add_signed(delta).min(last);
        if !self.hits.is_empty() {
            self.moved = true;
        }
        self.cursor = to;
    }

    /// Ignore files on or off: the walk starts again.
    pub fn toggle_git_ignore(&mut self) {
        self.git_ignore = !self.git_ignore;
        self.begin();
    }

    fn edit(&mut self, key: KeyEvent) {
        let before = self.query.clone();
        let _ = crate::dialog::input_key(&mut self.query, &mut self.caret, key);
        if self.query == before {
            return;
        }
        self.blank = crate::fuzzy::Query::parse(&self.query).is_empty();
        self.moved = false;
        self.pending.clear();
        self.edited_at = (self.clock)();
        self.cursor = 0;
        if let Some(h) = &self.handle {
            self.rev = h.query(&self.query);
        }
        if self.blank {
            self.hits.clear();
            self.matched = 0;
            self.fresh = true;
        } else {
            self.fresh = false;
        }
    }

    /// What a key does. Every character is query text; the keys below are
    /// fixed (this is a text line, like the tree's search).
    pub fn key(&mut self, key: KeyEvent, page: usize) -> Event {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = page.max(1) as isize;
        match key.code {
            KeyCode::Esc => return Event::Close,
            KeyCode::Enter => {
                self.settle_moves();
                if let Some(hit) = self.current().filter(|_| self.fresh) {
                    return Event::Go(self.path_of(hit));
                }
            }
            KeyCode::F(3) | KeyCode::BackTab => {
                self.settle_moves();
                if let Some(hit) = self.current().filter(|h| self.fresh && !h.is_dir) {
                    return Event::View(self.path_of(hit));
                }
            }
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('p') if ctrl && !alt => self.move_by(-1),
            KeyCode::Char('n') if ctrl && !alt => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Tab => self.toggle_git_ignore(),
            _ => self.edit(key),
        }
        Event::None
    }

    /// The line under the query: counts, how the walk stands, the limits.
    pub fn status(&self) -> String {
        let (m, t) = (self.matched, self.total);
        let mut out = match self.state() {
            // a wait of a moment is the old walk still winding down
            State::Waiting if !self.stuck() => {
                return crate::tr!("대기 중…", "Waiting…");
            }
            State::Waiting => {
                return crate::tr!(
                    "대기 중… 응답 없는 폴더에서 이전 탐색이 멈춘 듯",
                    "Waiting… earlier search stuck? (folder not answering)"
                );
            }
            State::Failed => crate::tr!("{m}/{t} · 오류로 중단됨", "{m}/{t} · stopped by an error"),
            State::Reading if self.blank => crate::tr!("{t}개 · 읽는 중…", "{t} paths · reading…"),
            State::Reading => crate::tr!("{m}/{t} · 읽는 중…", "{m}/{t} · reading…"),
            State::Done { .. } if self.blank => crate::tr!("{t}개", "{t} paths"),
            State::Done { .. } => crate::tr!("{m}/{t}", "{m}/{t}"),
        };
        if let State::Done {
            capped,
            skipped,
            unread,
        } = self.state()
        {
            if capped {
                // the paths kept, whichever limit (count or text) stopped it
                out.push_str(&crate::tr!(" · 처음 {}개만", " · first {} only", t));
            }
            // no room for both: what was said of the rules matters more
            if skipped > 0 && !(self.git_ignore && unread != Unread::No) {
                out.push_str(&crate::tr!(" · 읽지 못함 {}", " · {} not read", skipped));
            }
        }
        let unread = match self.state() {
            State::Done { unread, .. } => unread,
            _ => Unread::No,
        };
        out.push_str(if self.git_ignore && unread == Unread::All {
            crate::i18n::t(
                " · .gitignore 못 읽어 전부 검색 (Tab)",
                " · .gitignore unread: all searched (Tab)",
            )
        } else if self.git_ignore && unread == Unread::Cut {
            crate::i18n::t(
                " · .gitignore 못 읽어 일부 (Tab 해제는 더 느림)",
                " · .gitignore unread: part (Tab off: slower)",
            )
        } else if self.git_ignore {
            crate::i18n::t(" · .gitignore 적용 (Tab)", " · .gitignore on (Tab)")
        } else {
            crate::i18n::t(" · .gitignore 해제 (Tab)", " · .gitignore off (Tab)")
        });
        out
    }

    /// What the list says when it has no rows.
    fn empty_note(&self) -> Option<&'static str> {
        if !self.hits.is_empty() {
            None
        } else if self.blank {
            Some(crate::i18n::t(
                "찾을 이름을 입력하세요 (띄어쓰기로 여러 단어, ' ^ $ ! 문법)",
                "Type part of a name (words split by spaces; ' ^ $ ! work)",
            ))
        } else if !self.fresh {
            Some(crate::i18n::t("찾는 중…", "Searching…"))
        } else if matches!(self.state(), State::Reading | State::Waiting) {
            Some(crate::i18n::t(
                "아직 일치 없음 (읽는 중…)",
                "No match yet (still reading…)",
            ))
        } else {
            Some(crate::i18n::t("일치하는 항목 없음", "No match"))
        }
    }
}

/// A one-line version of a path for the screen: control characters and
/// invisible format characters become `?`.
fn clean(s: &str) -> String {
    crate::search_view::clean(s)
}

/// The bottom line: a message (an editor that did not start), a note (a job
/// waits for an answer) and the keys. Enter and Esc always stay: the other
/// keys are dropped first, then the message is cut; the note stays whole.
pub fn hint_line(msg: Option<&str>, note: Option<&str>, width: usize) -> String {
    let full = crate::i18n::t(
        "Enter 이동 · F3/Shift+Tab 보기 · Tab .gitignore · Esc 닫기",
        "Enter go · F3/Shift+Tab view · Tab .gitignore · Esc close",
    );
    let short = crate::i18n::t("Enter 이동 · Esc 닫기", "Enter go · Esc close");
    hint_line_with(full, short, msg, note, width)
}

/// [`hint_line`] for another popup: its own `full` and `short` key lists.
pub fn hint_line_with(
    full: &str,
    short: &str,
    msg: Option<&str>,
    note: Option<&str>,
    width: usize,
) -> String {
    use unicode_width::UnicodeWidthStr;
    let msg = msg.map(clean).filter(|m| !m.is_empty());
    let note = note.map(clean).filter(|m| !m.is_empty());
    // the title is drawn between the borders with a space on each side
    let avail = width.saturating_sub(4);
    let join = |parts: &[&str]| parts.join(" · ");
    for keys in [full, short] {
        let mut parts: Vec<&str> = msg.iter().chain(note.iter()).map(String::as_str).collect();
        parts.push(keys);
        let line = join(&parts);
        if line.width() <= avail {
            return line;
        }
    }
    let mut parts: Vec<String> = Vec::new();
    let fixed = note.as_ref().map_or(0, |n| n.width() + 3) + short.width();
    if let Some(m) = &msg {
        let room = avail.saturating_sub(fixed + 3);
        if room >= 8 {
            parts.push(crate::ui::fit_width(m, room).trim_end().to_string());
        }
    }
    parts.extend(note);
    parts.push(short.to_string());
    parts.join(" · ")
}

/// The `> text` line of a popup in `row`: the text scrolls to keep the caret
/// in view, and the terminal cursor goes to the caret.
pub(crate) fn draw_query_line(
    frame: &mut ratatui::Frame,
    row: ratatui::layout::Rect,
    query: &str,
    caret: usize,
    base: ratatui::style::Style,
) {
    use ratatui::layout::Rect;
    use ratatui::widgets::Paragraph;
    use unicode_width::UnicodeWidthStr;

    let w = row.width as usize;
    let prompt = "> ";
    let shown = clean(query);
    frame.render_widget(
        Paragraph::new(prompt).style(base),
        Rect {
            width: (prompt.width() as u16).min(row.width),
            ..row
        },
    );
    // the text scrolls to keep the caret in view
    let room = w.saturating_sub(prompt.width());
    if room > 0 {
        let line = crate::dialog::input_line(&shown, caret, room, base);
        frame.render_widget(
            Paragraph::new(line).style(base),
            Rect {
                x: row.x + prompt.width() as u16,
                width: room as u16,
                ..row
            },
        );
        let start = crate::dialog::input_window_start(&shown, caret, room);
        let before: usize = shown
            .chars()
            .skip(start)
            .take(caret.saturating_sub(start))
            .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
            .sum();
        let x = (prompt.width() + before).min(w.saturating_sub(1)) as u16;
        frame.set_cursor_position((row.x + x, row.y));
    }
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut JumpView,
    theme: &crate::theme::Theme,
    hint: &str,
    preview: Option<crate::ui::PreviewView>,
) {
    use ratatui::layout::{Constraint, Direction, Layout, Rect};
    use ratatui::style::Style;
    use ratatui::text::Line;
    use ratatui::widgets::{Block, Borders, Paragraph};
    use unicode_width::UnicodeWidthStr;

    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    // the label stays whole; a long folder loses its front
    let label = format!(" {} · ", crate::i18n::t("파일 점프", "Jump to file"));
    let room = (area.width as usize).saturating_sub(2 + label.width() + 1);
    let title = format!(
        "{label}{} ",
        crate::ui::tail_width(&clean(&crate::ui::tilde_path(&view.root)), room)
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(crate::ui::tail_width(
            &title,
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
    // the query line, the status line, then the list (and the preview)
    let query_row = Rect { height: 1, ..inner };
    draw_query_line(frame, query_row, &view.query, view.caret, base);
    if inner.height < 2 {
        return;
    }
    let status_row = Rect {
        y: inner.y + 1,
        height: 1,
        ..inner
    };
    frame.render_widget(
        Paragraph::new(crate::ui::fit_width(&view.status(), w))
            .style(Style::default().fg(theme.status_fg).bg(theme.status_bg)),
        status_row,
    );
    if inner.height < 3 {
        return;
    }
    let body = Rect {
        y: inner.y + 2,
        height: inner.height - 2,
        ..inner
    };
    let (list, pane) = match preview {
        Some(pv) if body.width >= 60 => {
            let halves = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                .split(body);
            (halves[0], Some((halves[1], pv)))
        }
        _ => (body, None),
    };
    if let Some((rect, pv)) = pane {
        crate::ui::draw_preview(frame, rect, Some(&pv), theme);
    }
    let rows = list.height as usize;
    let width = list.width as usize;
    if let Some(note) = view.empty_note() {
        frame.render_widget(
            Paragraph::new(crate::ui::fit_width(note, width)).style(base),
            list,
        );
        return;
    }
    view.scroll = crate::ui::visible_offset(view.cursor, view.scroll, rows);
    spots::note_lines(list, view.scroll, view.cursor, view.hits.len());
    let lines: Vec<Line> = view
        .hits
        .iter()
        .enumerate()
        .skip(view.scroll)
        .take(rows)
        .map(|(i, hit)| {
            let style = if i == view.cursor {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            } else if hit.is_dir {
                base.fg(theme.dir)
            } else {
                base
            };
            let mut text = clean(&hit.text);
            if hit.is_dir {
                text.push('/');
            }
            // the name is the end of the path: cut the front
            Line::styled(crate::ui::tail_width(&text, width), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::jump::Walk;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_text(v: &mut JumpView, text: &str) {
        for c in text.chars() {
            assert_eq!(v.key(key(KeyCode::Char(c)), 10), Event::None);
        }
    }

    fn hit(text: &str) -> Hit {
        Hit {
            text: text.into(),
            rel: text.split('/').collect(),
            is_dir: false,
            score: 1,
        }
    }

    fn snap(rev: u64, texts: &[&str]) -> Snapshot {
        Snapshot {
            rev,
            hits: texts.iter().map(|t| hit(t)).collect(),
            matched: texts.len(),
            total: 100,
            walk: Walk::Reading,
        }
    }

    fn cfg() -> Config {
        Config {
            cap: 500,
            ..Config::system()
        }
    }

    /// A view with no engine, on a folder that need not exist.
    fn fed() -> JumpView {
        JumpView::fed(PathBuf::from("/r"), cfg())
    }

    /// A view that has asked `q` and got `texts` back.
    fn answered(q: &str, texts: &[&str]) -> JumpView {
        let mut v = fed();
        type_text(&mut v, q);
        v.offer(snap(v.rev(), texts));
        assert!(v.poll());
        v
    }

    fn names(v: &JumpView) -> Vec<&str> {
        v.hits.iter().map(|h| h.text.as_str()).collect()
    }

    // ---- the query ----

    #[test]
    fn only_the_answer_to_the_newest_query_is_taken() {
        let mut v = fed();
        type_text(&mut v, "a");
        let first = v.rev();
        type_text(&mut v, "b");
        assert!(v.rev() > first);
        assert!(!v.is_fresh(), "the results are for the old text");
        v.offer(snap(first, &["old"]));
        assert!(!v.poll(), "an answer to an older query changes nothing");
        assert!(v.hits.is_empty());
        v.offer(snap(v.rev(), &["new"]));
        assert!(v.poll());
        assert_eq!(names(&v), ["new"]);
        assert!(v.is_fresh());
        assert_eq!((v.matched, v.total), (1, 100));
    }

    #[test]
    fn keys_that_act_on_a_hit_wait_for_the_results_of_what_was_typed() {
        let mut v = answered("a", &["src/a.rs", "b/a.txt"]);
        type_text(&mut v, "b");
        assert!(!v.is_fresh());
        assert_eq!(v.key(key(KeyCode::Enter), 10), Event::None);
        assert_eq!(v.key(key(KeyCode::F(3)), 10), Event::None);
        v.offer(snap(v.rev(), &["b/a.txt"]));
        v.poll();
        let want: PathBuf = ["/r", "b", "a.txt"].iter().collect();
        assert_eq!(v.key(key(KeyCode::Enter), 10), Event::Go(want.clone()));
        assert_eq!(v.key(key(KeyCode::F(3)), 10), Event::View(want));
    }

    #[test]
    fn a_blank_query_clears_the_list_and_says_what_to_do() {
        with_lang(Lang::En, || {
            let mut v = answered("ab", &["ab"]);
            for _ in 0..2 {
                v.key(key(KeyCode::Backspace), 10);
            }
            assert!(v.hits.is_empty() && v.is_fresh());
            assert!(v.empty_note().unwrap().starts_with("Type"));
            // only a negated word is no search either
            type_text(&mut v, "!x");
            assert!(v.hits.is_empty() && v.is_fresh());
            assert!(v.empty_note().unwrap().starts_with("Type"));
            type_text(&mut v, " y");
            assert!(!v.is_fresh(), "now it is a search");
            assert_eq!(v.empty_note(), Some("Searching…"));
        });
    }

    #[test]
    fn the_query_line_edits_like_a_text_line_and_keeps_vim_letters() {
        let mut v = fed();
        type_text(&mut v, "jkq+-*");
        assert_eq!(v.query, "jkq+-*");
        v.key(key(KeyCode::Left), 10);
        v.key(key(KeyCode::Char('x')), 10);
        assert_eq!(v.query, "jkq+-x*");
        v.key(key(KeyCode::Home), 10);
        v.key(key(KeyCode::Delete), 10);
        assert_eq!(v.query, "kq+-x*");
        v.key(ctrl('u'), 10);
        assert_eq!(v.query, "");
    }

    // ---- the cursor ----

    #[test]
    fn the_cursor_follows_the_best_until_moved_then_stays_on_its_entry() {
        let mut v = answered("a", &["best", "second", "third"]);
        assert_eq!(v.cursor, 0);
        // not moved: a better one arriving takes the cursor
        v.offer(snap(v.rev(), &["better", "best", "second", "third"]));
        v.poll();
        assert_eq!(
            (v.cursor, v.current().unwrap().text.as_str()),
            (0, "better")
        );
        // moved: results reorder around the entry the cursor is on
        v.move_by(2);
        assert_eq!(v.current().unwrap().text, "second");
        v.offer(snap(
            v.rev(),
            &["x", "y", "better", "best", "second", "third"],
        ));
        v.poll();
        assert_eq!(v.current().unwrap().text, "second");
        assert_eq!(v.cursor, 4);
    }

    #[test]
    fn an_entry_pushed_out_of_the_results_stays_as_the_last_row() {
        let mut v = answered("a", &["one", "two", "three"]);
        v.move_by(1);
        v.offer(snap(v.rev(), &["x", "y", "z"]));
        v.poll();
        assert_eq!(names(&v), ["x", "y", "z", "two"]);
        assert_eq!(v.current().unwrap().text, "two");
        // and it goes back in place when it is among the best again
        v.offer(snap(v.rev(), &["two", "x"]));
        v.poll();
        assert_eq!((v.cursor, names(&v)), (0, vec!["two", "x"]));
    }

    #[test]
    fn a_new_query_puts_the_cursor_back_on_the_best() {
        let mut v = answered("a", &["one", "two", "three"]);
        v.move_by(2);
        type_text(&mut v, "b");
        v.offer(snap(v.rev(), &["ab", "cab"]));
        v.poll();
        assert_eq!(v.cursor, 0);
        // not even the old entry is looked for
        v.move_by(1);
        type_text(&mut v, "c");
        v.offer(snap(v.rev(), &["abc", "cab"]));
        v.poll();
        assert_eq!(v.current().unwrap().text, "abc");
    }

    #[test]
    fn moves_clamp_and_ctrl_p_n_and_pages_move_too() {
        let texts: Vec<String> = (0..30).map(|i| format!("f{i:02}")).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let mut v = answered("f", &refs);
        v.key(key(KeyCode::Up), 10);
        assert_eq!(v.cursor, 0);
        v.key(key(KeyCode::Down), 10);
        v.key(ctrl('n'), 10);
        assert_eq!(v.cursor, 2);
        v.key(ctrl('p'), 10);
        assert_eq!(v.cursor, 1);
        v.key(key(KeyCode::PageDown), 10);
        assert_eq!(v.cursor, 11);
        v.key(key(KeyCode::PageDown), 100);
        assert_eq!(v.cursor, 29);
        v.key(key(KeyCode::PageUp), 10);
        assert_eq!(v.cursor, 19);
        let mut empty = fed();
        empty.key(key(KeyCode::Down), 10);
        assert_eq!(empty.cursor, 0);
        assert!(empty.current().is_none());
    }

    #[test]
    fn esc_closes_and_f3_views_files_not_folders() {
        let mut v = answered("a", &["dir", "dir/a.txt"]);
        v.hits[0].is_dir = true;
        assert_eq!(v.key(key(KeyCode::F(3)), 10), Event::None, "a folder");
        assert!(matches!(v.key(key(KeyCode::Enter), 10), Event::Go(_)));
        v.key(key(KeyCode::Down), 10);
        assert!(matches!(v.key(key(KeyCode::F(3)), 10), Event::View(_)));
        assert_eq!(v.key(key(KeyCode::Esc), 10), Event::Close);
    }

    // ---- the walk ----

    fn tree() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for p in ["src/app.rs", "application/x/y.txt", "docs/notes.md"] {
            let f = t.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "").unwrap();
        }
        t
    }

    fn settle(v: &mut JumpView) {
        let start = Instant::now();
        while !(v.is_fresh() && matches!(v.state(), State::Done { .. })) {
            v.poll();
            assert!(start.elapsed() < Duration::from_secs(30), "{:?}", v.state());
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn slots(limit: usize) -> (Slots, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let live = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (Slots::new(std::sync::Arc::clone(&live), limit), live)
    }

    #[test]
    fn a_real_walk_finds_the_file_and_enter_goes_to_it() {
        let t = tree();
        let mut v = JumpView::open(t.path().to_path_buf(), false, true, slots(2).0, cfg());
        type_text(&mut v, "app");
        settle(&mut v);
        assert_eq!(v.hits[0].text, "src/app.rs");
        assert_eq!(v.current().unwrap().text, "src/app.rs");
        assert_eq!(
            v.key(key(KeyCode::Enter), 10),
            Event::Go(t.path().join("src").join("app.rs"))
        );
        assert_eq!(v.matched, 4, "application, its x, y.txt and app.rs");
        assert_eq!(v.total, 7);
    }

    #[test]
    fn tab_turns_the_ignore_rules_over_and_walks_again() {
        let t = tree();
        std::fs::create_dir(t.path().join(".git")).unwrap();
        std::fs::write(t.path().join(".gitignore"), "application/\n").unwrap();
        let mut v = JumpView::open(t.path().to_path_buf(), true, true, slots(2).0, cfg());
        type_text(&mut v, "app");
        settle(&mut v);
        assert_eq!(v.matched, 1, "{:?}", names(&v));
        v.key(key(KeyCode::Tab), 10);
        assert!(!v.git_ignore);
        settle(&mut v);
        assert_eq!(v.matched, 4);
        assert_eq!(v.query, "app", "the query stays");
        v.key(key(KeyCode::Tab), 10);
        settle(&mut v);
        assert_eq!(v.matched, 1);
    }

    #[test]
    fn with_no_walker_slot_free_the_popup_waits_and_starts_when_one_frees() {
        let t = tree();
        let (slots, live) = slots(1);
        live.store(1, std::sync::atomic::Ordering::SeqCst); // a stuck walk holds it
        let mut v = JumpView::open(t.path().to_path_buf(), false, true, slots, cfg());
        assert_eq!(v.state(), State::Waiting);
        assert!(v.status().contains("대기 중") || v.status().contains("Waiting"));
        v.poll();
        assert_eq!(v.state(), State::Waiting, "still");
        live.store(0, std::sync::atomic::Ordering::SeqCst);
        type_text(&mut v, "notes");
        settle(&mut v);
        assert_eq!(v.hits[0].text, "docs/notes.md");
    }

    #[test]
    fn dropping_the_popup_stops_its_walk() {
        let t = tree();
        let (slots, live) = slots(2);
        let v = JumpView::open(t.path().to_path_buf(), false, true, slots, cfg());
        drop(v);
        let start = Instant::now();
        while live.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            assert!(start.elapsed() < Duration::from_secs(30), "the slot stayed");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ---- what the review found ----

    #[test]
    fn a_blank_query_then_tab_still_reads_everything_even_twice() {
        let t = tree();
        let mut v = JumpView::open(t.path().to_path_buf(), false, true, slots(2).0, cfg());
        type_text(&mut v, "a");
        settle(&mut v);
        v.key(key(KeyCode::Backspace), 10);
        assert!(v.query.is_empty());
        for _ in 0..2 {
            v.key(key(KeyCode::Tab), 10);
            settle(&mut v); // `Done`, not "0 paths, reading" for ever
            assert_eq!(v.total, 7);
        }
        // and a search still works after it
        type_text(&mut v, "notes");
        settle(&mut v);
        assert_eq!(v.hits[0].text, "docs/notes.md");
    }

    fn snap_walk(rev: u64, texts: &[&str], walk: Walk) -> Snapshot {
        Snapshot {
            walk,
            ..snap(rev, texts)
        }
    }

    const DONE: Walk = Walk::Done {
        capped: false,
        skipped: 0,
        unread: Unread::No,
    };

    #[test]
    fn moves_made_for_an_old_query_are_forgotten_when_the_query_changes() {
        let mut v = answered("a", &["o1", "o2", "o3", "o4"]);
        type_text(&mut v, "b");
        for _ in 0..3 {
            v.key(key(KeyCode::Down), 10);
        }
        type_text(&mut v, "c");
        v.offer(snap_walk(v.rev(), &["n1", "n2", "n3", "n4"], DONE));
        v.poll();
        assert_eq!(v.cursor, 0, "the three Downs were for the query before");
    }

    /// A clock the test moves (milliseconds since the start).
    fn fake_clock(v: &mut JumpView) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        use std::sync::atomic::{AtomicU64, Ordering};
        let (base, ms) = (Instant::now(), std::sync::Arc::new(AtomicU64::new(0)));
        let m = std::sync::Arc::clone(&ms);
        v.set_clock(std::sync::Arc::new(move || {
            base + Duration::from_millis(m.load(Ordering::SeqCst))
        }));
        ms
    }

    #[test]
    fn queued_moves_are_made_once_the_walk_ended_or_the_answer_has_stood_300_ms() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut v = answered("a", &["o1", "o2"]);
        let ms = fake_clock(&mut v);
        type_text(&mut v, "b");
        v.key(key(KeyCode::Down), 10);
        // an early answer, the walk still reading, just after the keys
        ms.store(100, SeqCst);
        v.offer(snap_walk(v.rev(), &["weak", "w2", "w3"], Walk::Reading));
        assert!(v.poll());
        assert_eq!(v.cursor, 0, "held: the cursor follows the best");
        // arrows pressed meanwhile join the queue
        v.key(key(KeyCode::Down), 10);
        ms.store(299, SeqCst);
        assert!(!v.poll());
        assert_eq!(v.cursor, 0);
        // time passes with no new answer: the poll makes the moves
        ms.store(300, SeqCst);
        assert!(v.poll(), "the screen has to change on its own");
        assert_eq!((v.cursor, v.current().unwrap().text.as_str()), (2, "w3"));
        // later arrows act at once
        v.key(key(KeyCode::Up), 10);
        assert_eq!(v.cursor, 1);
        // a walk that ended makes them at the first answer, however fresh
        type_text(&mut v, "c");
        v.key(key(KeyCode::Down), 10);
        v.offer(snap_walk(v.rev(), &["best", "b2", "b3"], DONE));
        v.poll();
        assert_eq!(v.cursor, 1);
    }

    #[test]
    fn the_hint_keeps_enter_and_esc_beside_a_long_message_in_both_languages() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                let note = crate::tr!(
                    "작업 #12 답 대기: Esc 후 Alt+J",
                    "Job #12 needs an answer: Esc, then Alt+J"
                );
                let line = hint_line(Some("Copying 0/1 · 0%"), Some(&note), 80);
                assert!(line.contains("Enter") && line.contains("Esc"), "{line}");
                assert!(line.contains(&note), "{line}");
                assert!(line.width() <= 76, "{line}");
                let long = "x".repeat(80);
                let line = hint_line(Some(&long), Some(&note), 80);
                assert!(line.contains("Enter") && line.contains("Esc"), "{line}");
                assert!(line.contains(&note), "{line}");
                assert!(line.width() <= 76, "{line}");
                assert!(hint_line(None, None, 80).contains("F3"));
            });
        }
    }

    #[test]
    fn enter_and_f3_act_on_the_row_the_queued_arrows_lead_to() {
        use std::sync::atomic::Ordering::SeqCst;
        let go = |code| {
            let mut v = answered("a", &["o1"]);
            let ms = fake_clock(&mut v);
            type_text(&mut v, "b");
            v.key(key(KeyCode::Down), 10);
            v.key(key(KeyCode::Down), 10);
            // an early answer inside the 300 ms hold, then the key at once
            ms.store(50, SeqCst);
            v.offer(snap_walk(v.rev(), &["w1", "w2", "w3"], Walk::Reading));
            v.poll();
            assert_eq!(v.cursor, 0, "held until now");
            let e = v.key(key(code), 10);
            assert_eq!(v.cursor, 2, "the highlight is the row acted on");
            e
        };
        assert_eq!(go(KeyCode::Enter), Event::Go(PathBuf::from("/r/w3")));
        assert_eq!(go(KeyCode::F(3)), Event::View(PathBuf::from("/r/w3")));
    }

    #[test]
    fn enter_before_any_answer_does_nothing_and_the_arrows_keep_their_order() {
        let mut v = answered("a", &["o1"]);
        type_text(&mut v, "b");
        v.key(key(KeyCode::Down), 10);
        assert_eq!(v.key(key(KeyCode::Enter), 10), Event::None);
        v.key(key(KeyCode::Down), 10);
        v.offer(snap_walk(v.rev(), &["x1", "x2", "x3"], DONE));
        v.poll();
        assert_eq!(v.cursor, 2);
        assert_eq!(
            v.key(key(KeyCode::Enter), 10),
            Event::Go(PathBuf::from("/r/x3"))
        );
    }

    #[test]
    fn queued_moves_wait_for_a_non_empty_answer_and_a_query_with_no_hits_drops_them() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut v = answered("a", &["o1"]);
        let ms = fake_clock(&mut v);
        type_text(&mut v, "b");
        v.key(key(KeyCode::Down), 10);
        // nothing yet, the time is up: still held
        v.offer(snap_walk(v.rev(), &[], Walk::Reading));
        ms.store(500, SeqCst);
        v.poll();
        assert_eq!(v.pending.len(), 1);
        // the first non-empty answer takes them
        v.offer(snap_walk(v.rev(), &["p", "q"], Walk::Reading));
        v.poll();
        assert_eq!(v.cursor, 1);
        assert!(v.pending.is_empty());
        // nothing found when the walk ends: the queue goes
        type_text(&mut v, "c");
        v.key(key(KeyCode::Down), 10);
        v.offer(snap_walk(v.rev(), &[], DONE));
        v.poll();
        assert!(v.pending.is_empty());
        assert_eq!(v.cursor, 0);
        // and moves in an empty list do nothing
        v.key(key(KeyCode::Down), 10);
        assert!(v.pending.is_empty());
    }

    #[test]
    fn queued_moves_are_replayed_in_order_not_summed() {
        let mut v = answered("a", &["o1"]);
        type_text(&mut v, "b");
        for k in [KeyCode::Up, KeyCode::Down, KeyCode::Down] {
            v.key(key(k), 10);
        }
        v.offer(snap_walk(v.rev(), &["a", "b", "c", "d"], DONE));
        v.poll();
        assert_eq!(v.cursor, 2, "Up stops at the top, then two Downs");
        // and the bottom stops it the same way
        type_text(&mut v, "c");
        for k in [KeyCode::PageDown, KeyCode::Up] {
            v.key(key(k), 10);
        }
        v.offer(snap_walk(v.rev(), &["a", "b", "c"], DONE));
        v.poll();
        assert_eq!(v.cursor, 1, "PageDown to the last row, then one up");
    }

    #[test]
    fn an_arrow_before_the_new_results_waits_for_them_and_moves_there() {
        let mut v = answered("a", &["old1", "old2", "old3"]);
        type_text(&mut v, "b");
        assert!(!v.is_fresh());
        v.key(key(KeyCode::Down), 10);
        v.key(key(KeyCode::Down), 10);
        assert_eq!(
            v.hits.len(),
            3,
            "nothing is pinned or moved among the old ones"
        );
        v.offer(snap_walk(v.rev(), &["new1", "new2", "new3", "new4"], DONE));
        v.poll();
        assert_eq!(
            names(&v),
            ["new1", "new2", "new3", "new4"],
            "no old entry kept"
        );
        assert_eq!(
            v.current().unwrap().text,
            "new3",
            "two rows down in the new results"
        );
        // fewer rows than moves: the last one
        type_text(&mut v, "c");
        for _ in 0..5 {
            v.key(key(KeyCode::Down), 10);
        }
        v.offer(snap_walk(v.rev(), &["x", "y"], DONE));
        v.poll();
        assert_eq!(v.current().unwrap().text, "y");
        // a new query forgets moves made for the old one
        v.key(key(KeyCode::Up), 10);
        type_text(&mut v, "d");
        v.offer(snap(v.rev(), &["p", "q"]));
        v.poll();
        assert_eq!(v.cursor, 0);
    }

    #[test]
    fn the_status_fits_80_columns_at_the_real_maximum_in_both_languages() {
        use unicode_width::UnicodeWidthStr;
        let inner = 78;
        for lang in [Lang::En, Lang::Ko] {
            with_lang(lang, || {
                let mut v = JumpView::fed(
                    PathBuf::from("/r"),
                    Config {
                        cap: crate::jump::MAX_CANDIDATES,
                        ..Config::system()
                    },
                );
                v.blank = false;
                v.matched = 500_000;
                v.total = 500_000;
                for git in [true, false] {
                    v.git_ignore = git;
                    for walk in [
                        Walk::Done {
                            capped: true,
                            skipped: 9_999_999,
                            unread: Unread::No,
                        },
                        Walk::Done {
                            capped: true,
                            skipped: 9_999_999,
                            unread: Unread::All,
                        },
                        Walk::Done {
                            capped: true,
                            skipped: 9_999_999,
                            unread: Unread::Cut,
                        },
                        Walk::Reading,
                        Walk::Failed,
                    ] {
                        v.walk = walk;
                        let s = v.status();
                        assert!(
                            s.width() <= inner,
                            "{lang:?} {git} {walk:?}: {} {s}",
                            s.width()
                        );
                        if git {
                            assert!(s.contains(".gitignore") && s.contains("Tab"), "{s}");
                        }
                    }
                }
                // and on the screen nothing is cut off
                v.walk = Walk::Done {
                    capped: true,
                    skipped: 9_999_999,
                    unread: Unread::No,
                };
                let rows = drawn(&mut v, 80, 6, None);
                assert!(!rows[2].contains('…'), "{}", rows[2]);
                assert!(rows[2].contains("Tab"), "{}", rows[2]);
            });
        }
    }

    #[test]
    fn a_stopped_walk_names_the_paths_it_kept_not_the_cap() {
        with_lang(Lang::En, || {
            let t = tree();
            let tiny = Config {
                max_bytes: 30, // the text limit stops it long before the count
                cap: 500_000,
                ..Config::system()
            };
            let mut v = JumpView::open(t.path().to_path_buf(), false, true, slots(2).0, tiny);
            type_text(&mut v, "a");
            settle(&mut v);
            assert!(matches!(v.state(), State::Done { capped: true, .. }));
            let kept = v.total;
            assert!(kept > 0 && kept < 7, "{kept}");
            let s = v.status();
            assert!(s.contains(&format!("first {kept} only")), "{s}");
            assert!(!s.contains("500000"), "{s}");
        });
    }

    #[test]
    fn a_long_query_scrolls_and_keeps_the_caret_in_view() {
        with_lang(Lang::En, || {
            let mut v = fed();
            let long = format!("{}ZEND", "a".repeat(100));
            type_text(&mut v, &long);
            let rows = drawn(&mut v, 40, 6, None);
            assert!(rows[1].contains("ZEND"), "the end is in view: {}", rows[1]);
            assert!(
                !rows[1].starts_with("│> aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa│"),
                "{}",
                rows[1]
            );
            // Home brings the start back
            v.key(key(KeyCode::Home), 10);
            let rows = drawn(&mut v, 40, 6, None);
            assert!(rows[1].starts_with("│> aaaa"), "{}", rows[1]);
            assert!(!rows[1].contains("ZEND"), "{}", rows[1]);
        });
    }

    #[test]
    fn an_engine_that_dies_between_ticks_is_a_change_once() {
        let mut v = fed();
        assert!(!v.poll());
        v.kill_engine();
        assert!(v.poll(), "the screen has to say it failed");
        assert_eq!(v.state(), State::Failed);
        assert!(!v.poll(), "once");
    }

    #[test]
    fn a_quick_wait_for_a_slot_is_plain_waiting_and_the_stuck_note_comes_later() {
        use std::sync::atomic::{AtomicU64, Ordering};
        with_lang(Lang::En, || {
            // no engine behind it: nothing but the clock changes the screen
            let (slots, live) = slots(1);
            live.store(1, Ordering::SeqCst);
            let mut v = fed();
            v.slots = slots;
            v.waiting = true;
            let (base, ms) = (Instant::now(), std::sync::Arc::new(AtomicU64::new(0)));
            let m = std::sync::Arc::clone(&ms);
            v.set_clock(std::sync::Arc::new(move || {
                base + Duration::from_millis(m.load(Ordering::SeqCst))
            }));
            assert_eq!(v.status(), "Waiting…");
            ms.store(500, Ordering::SeqCst);
            assert!(!v.poll());
            assert_eq!(v.status(), "Waiting…");
            ms.store(1500, Ordering::SeqCst);
            assert!(v.poll(), "the note appears on its own");
            assert!(v.status().contains("stuck"), "{}", v.status());
        });
        with_lang(Lang::Ko, || {
            let t = tree();
            let (slots, live) = slots(1);
            live.store(1, std::sync::atomic::Ordering::SeqCst);
            let v = JumpView::open(t.path().to_path_buf(), false, true, slots, cfg());
            assert_eq!(v.status(), "대기 중…");
        });
    }

    // ---- the words ----

    #[test]
    fn the_status_says_where_the_walk_stands_and_which_limits_were_hit() {
        let mut v = fed();
        v.matched = 12;
        v.total = 3456;
        with_lang(Lang::En, || {
            v.blank = false;
            assert_eq!(v.status(), "12/3456 · reading… · .gitignore on (Tab)");
            v.walk = Walk::Done {
                capped: true,
                skipped: 2,
                unread: Unread::No,
            };
            v.git_ignore = false;
            assert_eq!(
                v.status(),
                "12/3456 · first 3456 only · 2 not read · .gitignore off (Tab)"
            );
            v.walk = Walk::Failed;
            assert!(v.status().contains("stopped by an error"), "{}", v.status());
            v.blank = true;
            v.walk = Walk::Reading;
            assert_eq!(v.status(), "3456 paths · reading… · .gitignore off (Tab)");
        });
        with_lang(Lang::Ko, || {
            v.blank = false;
            v.git_ignore = true;
            assert_eq!(v.status(), "12/3456 · 읽는 중… · .gitignore 적용 (Tab)");
            v.walk = Walk::Done {
                capped: true,
                skipped: 0,
                unread: Unread::No,
            };
            assert!(v.status().contains("처음 3456개만"), "{}", v.status());
        });
    }

    // ---- the screen ----

    fn drawn(
        v: &mut JumpView,
        w: u16,
        h: u16,
        preview: Option<crate::ui::PreviewView>,
    ) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        let hint = crate::i18n::t(
            "Enter 이동 · F3 보기 · Tab .gitignore · Esc 닫기",
            "Enter go · F3 view · Tab .gitignore · Esc close",
        );
        t.draw(|f| render(f, v, &theme, hint, preview.clone()))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    fn screen_view() -> JumpView {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "자료/월간 보고서.txt".nfd().collect();
        let mut v = answered(
            "app",
            &[
                "src/app.rs",
                "application/x/y.txt",
                &nfd,
                "odd\nname",
                "dir",
            ],
        );
        v.hits[4].is_dir = true;
        v.total = 5123;
        v.matched = 5;
        v.walk = Walk::Done {
            capped: false,
            skipped: 0,
            unread: Unread::No,
        };
        v.move_by(1);
        v
    }

    #[test]
    fn the_popup_at_80_columns_in_english() {
        with_lang(Lang::En, || {
            let mut v = screen_view();
            // the name is drawn as macOS stores it (decomposed): compared
            // composed, which is how a terminal shows it
            let rows: Vec<String> = drawn(&mut v, 80, 9, None)
                .iter()
                .map(|r| unicode_normalization::UnicodeNormalization::nfc(r.as_str()).collect())
                .collect();
            let want = [
                "┌ Jump to file · /r ───────────────────────────────────────────────────────────┐",
                "│> app                                                                         │",
                "│5/5123 · .gitignore on (Tab)                                                  │",
                "│src/app.rs                                                                    │",
                "│application/x/y.txt                                                           │",
                "│자료/월간 보고서.txt                                                          │",
                "│odd?name                                                                      │",
                "│dir/                                                                          │",
                "└ Enter go · F3 view · Tab .gitignore · Esc close ─────────────────────────────┘",
            ];
            assert_eq!(rows, want, "\n{}", rows.join("\n"));
        });
    }

    #[test]
    fn the_popup_at_80_columns_in_korean() {
        with_lang(Lang::Ko, || {
            let mut v = screen_view();
            let rows = drawn(&mut v, 80, 9, None);
            assert!(rows[0].starts_with("┌ 파일 점프 · /r "), "{}", rows[0]);
            assert!(rows[1].starts_with("│> app"), "{}", rows[1]);
            assert!(
                rows[2].contains("5/5123 · .gitignore 적용 (Tab)"),
                "{}",
                rows[2]
            );
            let composed: String =
                unicode_normalization::UnicodeNormalization::nfc(rows[5].as_str()).collect();
            assert!(composed.starts_with("│자료/월간 보고서.txt"), "{composed}");
            assert!(rows[8].contains("Enter 이동 · F3 보기"), "{}", rows[8]);
            assert!(
                rows.iter()
                    .all(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) <= 80)
            );
        });
    }

    #[test]
    fn long_paths_lose_their_front_and_keep_the_name() {
        with_lang(Lang::En, || {
            let long = format!("{}/target-file.rs", "very-long-folder/".repeat(8));
            let mut v = answered("t", &[&long]);
            let rows = drawn(&mut v, 40, 6, None);
            assert!(rows[3].starts_with("│…"), "{}", rows[3]);
            assert!(rows[3].contains("target-file.rs"), "{}", rows[3]);
        });
    }

    #[test]
    fn an_empty_list_says_why() {
        with_lang(Lang::En, || {
            let mut v = fed();
            let rows = drawn(&mut v, 80, 6, None);
            assert!(rows[3].contains("Type part of a name"), "{}", rows[3]);
            type_text(&mut v, "zzz");
            v.offer(Snapshot {
                walk: Walk::Done {
                    capped: false,
                    skipped: 0,
                    unread: Unread::No,
                },
                ..snap(v.rev(), &[])
            });
            v.poll();
            let rows = drawn(&mut v, 80, 6, None);
            assert!(rows[3].contains("No match"), "{}", rows[3]);
        });
    }

    #[test]
    fn the_preview_takes_the_right_half_when_there_is_room() {
        with_lang(Lang::En, || {
            let mut v = screen_view();
            let p = crate::preview::Preview::Text {
                lines: vec!["fn main() {}".into()],
                truncated: false,
            };
            let pv = crate::ui::PreviewView {
                title: "app.rs".into(),
                body: crate::ui::PreviewBody::Ready(&p),
                truecolor: true,
            };
            let rows = drawn(&mut v, 80, 9, Some(pv.clone()));
            assert!(rows[3].contains("src/app.rs"), "{}", rows[3]);
            assert!(rows[3].contains("Preview: app.rs"), "{}", rows[3]);
            assert!(rows[4].contains("fn main() {}"), "{}", rows[4]);
            // too narrow for two panes: the list alone
            let rows = drawn(&mut v, 50, 9, Some(pv));
            assert!(!rows.iter().any(|r| r.contains("Preview")), "{rows:?}");
        });
    }

    #[test]
    fn tiny_screens_do_not_panic() {
        for (w, h) in [(1, 1), (5, 2), (10, 3), (20, 4), (3, 12)] {
            let mut v = screen_view();
            drawn(&mut v, w, h, None);
        }
    }

    #[test]
    fn the_status_says_that_the_ignore_rules_could_not_be_read() {
        for (lang, all, cut) in [
            (
                Lang::En,
                ".gitignore unread: all",
                ".gitignore unread: part",
            ),
            (
                Lang::Ko,
                ".gitignore 못 읽어 전부",
                ".gitignore 못 읽어 일부",
            ),
        ] {
            with_lang(lang, || {
                let mut v = JumpView::fed(PathBuf::from("/r"), Config::system());
                v.git_ignore = true;
                for (unread, want) in [(Unread::All, all), (Unread::Cut, cut)] {
                    v.walk = Walk::Done {
                        capped: false,
                        skipped: 0,
                        unread,
                    };
                    let s = v.status();
                    assert!(s.contains(want), "{s}");
                    // a walk cut short: turning the rules off takes longer
                    let slower = s.contains("slower") || s.contains("더 느림");
                    assert_eq!(slower, unread == Unread::Cut, "{s}");
                }
            });
        }
    }
}
