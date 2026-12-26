//! The box that says an operation the user asked for ended badly (the pure
//! part and the drawing; `app/fail_glue.rs` puts it in the app). The status
//! line keeps its short summary: the box holds every item and its reason.

use crate::dialog::clean;
use crate::remote::SshTarget;
use crate::theme::Theme;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Boxes that may wait; further failures are only counted.
pub const MAX_WAITING: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Failure {
    pub title: String,
    pub summary: String,
    /// Always on screen, above the key hint ("part may be done already").
    pub note: Option<String>,
    /// One line per failed item with its reason.
    pub details: Vec<String>,
    /// Already printed by another report when hdir quits.
    pub said_at_exit: bool,
    /// The server it is about, for the record.
    pub server: Option<String>,
    /// The item of the box is this command line: the record names only its
    /// program.
    pub command: Option<String>,
    /// The names of what it was about, for the record.
    pub items: Vec<String>,
    /// Their folder (and where to), for the record.
    pub place: Option<String>,
    /// `t` opens a terminal in this folder, where it can go on.
    pub terminal: Option<PathBuf>,
    /// `c` looks where the connection to this server is stuck.
    pub check: Option<SshTarget>,
}

impl Failure {
    pub fn new(title: impl Into<String>, summary: impl Into<String>, details: Vec<String>) -> Self {
        Failure {
            title: title.into(),
            summary: summary.into(),
            note: None,
            details,
            said_at_exit: false,
            server: None,
            command: None,
            items: Vec::new(),
            place: None,
            terminal: None,
            check: None,
        }
    }

    pub fn on(mut self, server: Option<String>) -> Self {
        self.server = server;
        self
    }

    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// Items one box lists, and characters of one item.
pub(crate) const MAX_ITEMS: usize = 500;
const MAX_ITEM_CHARS: usize = 4000;
/// Widest the box gets.
const MAX_WIDTH: u16 = 90;

/// `text` wrapped, its own line breaks kept.
fn lines(text: &str, width: usize) -> Vec<String> {
    text.lines()
        .flat_map(|l| crate::dialog::wrap(&clean(l), width))
        .collect()
}

/// What the check of the front box says so far.
struct CheckLines {
    lines: Vec<String>,
    running: bool,
}

/// The scrolled part of a box.
fn body_rows(f: &Failure, extra: usize, check: Option<&CheckLines>, text_w: usize) -> Vec<String> {
    let mut body = lines(&f.summary, text_w);
    if !f.details.is_empty() {
        body.push(String::new());
    }
    for d in &f.details {
        let rows = lines(d, text_w.saturating_sub(2).max(2));
        for (i, row) in rows.into_iter().enumerate() {
            let lead = if i == 0 { "• " } else { "  " };
            body.push(format!("{lead}{row}"));
        }
    }
    if extra > 0 {
        body.push(String::new());
        body.extend(crate::dialog::wrap(
            &crate::tr!(
                "그 밖에 실패한 작업 {}건은 생략",
                "{} more failed operations not shown",
                extra
            ),
            text_w,
        ));
    }
    if let Some(check) = check {
        body.push(String::new());
        body.extend(lines(
            crate::i18n::t("접속 점검", "Connection check"),
            text_w,
        ));
        for line in &check.lines {
            body.extend(lines(line, text_w));
        }
        if check.running {
            body.extend(lines(crate::i18n::t("확인 중…", "checking…"), text_w));
        }
    }
    body
}

#[derive(Default)]
pub struct FailBox {
    /// The keys to the failure log, for the hint.
    pub record_keys: Option<String>,
    queue: VecDeque<Failure>,
    extra: usize,
    scroll: usize,
    /// Body rows the last drawing had room for.
    page: usize,
    /// The front box has been drawn: only then can a key close it.
    seen: bool,
    /// When it came up, or the last key since.
    since: Option<Instant>,
    /// The screen has no room to draw it: its keys still close it.
    tiny: bool,
    /// Goes up whenever what waits changes, for the redraw.
    rev: u64,
    /// The front box wrapped to a width: done once, not on every frame.
    wrapped: Option<(usize, Vec<String>)>,
    /// The widest line of the front box.
    longest: Option<usize>,
    /// Where the box that was closed last wants a terminal.
    terminal: Option<PathBuf>,
    /// The last drawing showed the end: new lines of a check are followed.
    at_end: bool,
    /// The check of the front box, once `c` asked for it.
    check: Option<CheckLines>,
    /// What `c` asked to check, until it is taken.
    wanted: Option<SshTarget>,
}

impl FailBox {
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn waiting(&self) -> impl Iterator<Item = &Failure> {
        self.queue.iter()
    }

    pub fn dropped(&self) -> usize {
        self.extra
    }

    pub fn clear(&mut self) {
        let rev = self.rev + 1;
        *self = FailBox {
            rev,
            ..FailBox::default()
        };
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// What waits, taken away, and how many more there were.
    pub fn take(&mut self) -> (Vec<Failure>, usize) {
        let taken = (self.queue.drain(..).collect(), self.extra);
        self.clear();
        taken
    }

    pub fn push(&mut self, mut f: Failure, now: Instant) {
        self.rev += 1;
        if self.queue.len() >= MAX_WAITING {
            self.extra += 1;
            self.wrapped = None;
            return;
        }
        if f.details.len() > MAX_ITEMS {
            let more = f.details.len() - MAX_ITEMS;
            f.details.truncate(MAX_ITEMS);
            f.details.push(crate::tr!("외 {more}개", "and {more} more"));
        }
        let texts = [&mut f.title, &mut f.summary]
            .into_iter()
            .chain(f.note.as_mut())
            .chain(f.details.iter_mut());
        for d in texts {
            if let Some((at, _)) = d.char_indices().nth(MAX_ITEM_CHARS) {
                d.truncate(at);
                d.push('…');
            }
        }
        if self.queue.is_empty() {
            self.front_is_new(now);
        }
        self.queue.push_back(f);
    }

    fn front_is_new(&mut self, now: Instant) {
        self.scroll = 0;
        self.seen = false;
        self.wrapped = None;
        self.longest = None;
        self.check = None;
        self.wanted = None;
        self.since = Some(now);
    }

    /// The box is not on screen: it has not been seen.
    pub fn hide(&mut self) {
        self.seen = false;
    }

    /// A key pressed while the box is on screen; `true` = it closed the front one.
    pub fn key(&mut self, key: &KeyEvent, now: Instant, settle: Duration) -> bool {
        if key.kind == KeyEventKind::Release || self.queue.is_empty() {
            return false;
        }
        let page = self.page.max(1);
        // the drawing keeps `scroll` within what there is
        match key.code {
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(page),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = usize::MAX,
            _ => {}
        }
        if key.kind == KeyEventKind::Repeat {
            return false;
        }
        let settled = self
            .since
            .is_none_or(|at| now.saturating_duration_since(at) >= settle);
        self.since = Some(now);
        let opens = self.seen && opens(key) && self.queue[0].terminal.is_some();
        if self.seen
            && settled
            && checks(key)
            && let Some(target) = &self.queue[0].check
        {
            self.wanted = Some(target.clone());
            self.check = Some(CheckLines {
                lines: Vec::new(),
                running: true,
            });
            self.at_end = true;
            self.show_end();
            return false;
        }
        if !((self.seen || self.tiny) && settled && (closes(key) || opens)) {
            return false;
        }
        self.rev += 1;
        let front = self.queue.pop_front();
        self.terminal = front.and_then(|f| f.terminal).filter(|_| opens);
        if self.queue.is_empty() {
            self.extra = 0;
        }
        self.front_is_new(now);
        true
    }

    /// Is `key` the front box's own, whatever it is bound to?
    pub fn owns(&self, key: &KeyEvent) -> bool {
        let front = self.queue.front();
        closes(key)
            || opens(key) && front.is_some_and(|f| f.terminal.is_some())
            || checks(key) && front.is_some_and(|f| f.check.is_some())
    }

    /// The front box shows a check, running or done.
    pub fn has_check(&self) -> bool {
        self.check.is_some()
    }

    /// What to check, after `c` was pressed.
    pub fn wants_check(&mut self) -> Option<SshTarget> {
        self.wanted.take()
    }

    pub fn check_line(&mut self, line: String) {
        if let Some(check) = &mut self.check {
            check.lines.push(line);
            self.show_end();
        }
    }

    pub fn check_done(&mut self) {
        if let Some(check) = &mut self.check {
            check.running = false;
            self.show_end();
        }
    }

    /// Wrap again and scroll to the newest line, unless the user scrolled up.
    fn show_end(&mut self) {
        self.rev += 1;
        self.wrapped = None;
        if self.at_end {
            // (the drawing keeps it within what there is)
            self.scroll = usize::MAX;
        }
    }

    /// The folder, after [`key`](Self::key) closed a box with `t`.
    pub fn wants_terminal(&mut self) -> Option<PathBuf> {
        self.terminal.take()
    }

    pub fn render(&mut self, frame: &mut Frame, theme: &Theme, now: Instant) {
        let area = frame.area();
        let Some(f) = self.queue.front() else {
            return;
        };
        if area.width < 8 || area.height < 3 {
            self.seen = false;
            self.tiny = true;
            return;
        }
        self.tiny = false;
        let title = match self.queue.len() {
            1 => clean(&f.title),
            n => format!("{} (1/{n})", clean(&f.title)),
        };
        let longest = *self.longest.get_or_insert_with(|| {
            std::iter::once(&f.summary)
                .chain(f.note.iter())
                .chain(f.details.iter())
                .flat_map(|l| l.split('\n'))
                .map(|l| l.width() + 2)
                .max()
                .unwrap_or(0)
        });
        let max_w = area.width.min(MAX_WIDTH);
        let wanted = u16::try_from((longest.max(title.width()) + 4).min(usize::from(MAX_WIDTH)))
            .unwrap_or(MAX_WIDTH);
        // the check's lines are long, and a box that grows with each would jump
        let width = match self.check {
            Some(_) => max_w,
            None => wanted.max(max_w.min(50)).min(max_w),
        };
        let text_w = usize::from(width) - 4;

        if self.wrapped.as_ref().is_none_or(|(w, _)| *w != text_w) {
            let rows = body_rows(f, self.extra, self.check.as_ref(), text_w);
            self.wrapped = Some((text_w, rows));
        }
        let body: &[String] = self.wrapped.as_ref().map_or(&[], |(_, b)| b);
        // the warning stands apart from the list, on rows of its own
        let note = f.note.as_ref().map_or_else(Vec::new, |n| {
            let mut rows = lines(n, text_w);
            if usize::from(area.height) >= rows.len() + 6 {
                rows.insert(0, String::new());
            }
            rows
        });

        let height = u16::try_from(body.len() + note.len() + 2)
            .unwrap_or(u16::MAX)
            .min(area.height);
        let inner = usize::from(height) - 2;
        // the warning first: it is not scrolled away
        let note_rows = note.len().min(inner);
        let view = inner - note_rows;
        self.page = view;
        self.scroll = self.scroll.min(body.len().saturating_sub(view));
        let above = self.scroll > 0;
        let below = self.scroll + view < body.len();
        self.at_end = !below;

        // (it has to fit between the corners, with the marks)
        let mut tight = f.terminal.is_some() && usize::from(width) < 54;
        let mut hint = String::from(" ");
        if f.terminal.is_some() {
            hint += match tight {
                true => crate::i18n::t("t: 터미널 · ", "t: terminal · "),
                false => crate::i18n::t("t: 터미널 열기 · ", "t: open terminal · "),
            };
        }
        let close = crate::i18n::t("Enter/Esc: 닫기", "Enter/Esc: close");
        let arrows = usize::from(above) + usize::from(below);
        if f.check.is_some() {
            let long = crate::i18n::t("c: 어디서 막혔는지 확인 · ", "c: find where it is stuck · ");
            // the corners and the last space
            let used = hint.width() + close.width() + 3;
            let room = usize::from(width).saturating_sub(used);
            let marks = |sep: usize| if arrows > 0 { sep + arrows } else { 0 };
            if long.width() + marks(1) <= room {
                hint += long;
                tight |= long.width() + marks(" · ↑↓/PgDn ".width()) > room;
            } else {
                let short = crate::i18n::t("c: 막힌 곳 확인 · ", "c: where stuck · ");
                // (`c` works without it; how to close the box must be read)
                if short.width() + marks(1) <= room {
                    hint += short;
                }
                tight = true;
            }
        }
        hint += close;
        if arrows > 0 {
            hint.push_str(if tight { " " } else { " · ↑↓/PgDn " });
            if above {
                hint.push('▲');
            }
            if below {
                hint.push('▼');
            }
        }
        // where to read it again, when it fits
        if let Some(keys) = &self.record_keys {
            let more = crate::tr!(" · 실패 기록 {keys}", " · log {keys}");
            if hint.width() + more.width() + 3 <= usize::from(width) {
                hint.push_str(&more);
            }
        }
        hint.push(' ');

        let base = Style::default().fg(theme.danger_fg).bg(theme.danger_bg);
        let bold = base.add_modifier(Modifier::BOLD);
        let lines: Vec<Line> = body
            .iter()
            .skip(self.scroll)
            .take(view)
            .map(|l| Line::raw(format!(" {l}")))
            .chain(
                note.iter()
                    .take(note_rows)
                    .map(|l| Line::styled(format!(" {l}"), bold)),
            )
            .collect();
        let title = format!(
            " {} ",
            crate::dialog::middle(&title, usize::from(width).saturating_sub(4))
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .title(Span::styled(title, bold))
            .title_bottom(hint)
            .style(base);
        let rect = crate::dialog::centered(area, width, height);
        crate::dialog::clear(frame, rect);
        frame.render_widget(Paragraph::new(lines).block(block), rect);
        if !self.seen {
            self.seen = true;
            self.since = Some(now);
        }
    }
}

/// `ㅅ` is `t` with the Korean input source on.
fn opens(key: &KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        && matches!(key.code, KeyCode::Char('t' | 'T' | 'ㅅ'))
}

/// `ㅊ` is `c` with the Korean input source on.
fn checks(key: &KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        && matches!(key.code, KeyCode::Char('c' | 'C' | 'ㅊ'))
}

/// Does `key` close the box? `ㅂ` is `q` with the Korean input source on.
pub fn closes(key: &KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        && matches!(
            key.code,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char(' ' | 'q' | 'ㅂ')
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const SETTLE: Duration = Duration::from_millis(crate::dialog::SETTLE_MS);

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn screen(b: &mut FailBox, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::builtin("mdir").unwrap();
        let now = Instant::now();
        term.draw(|f| b.render(f, &theme, now)).unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut skip = 0;
                for x in 0..w {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let s = buf[(x, y)].symbol();
                    skip = s.width().saturating_sub(1);
                    row.push_str(s);
                }
                row
            })
            .collect()
    }

    fn one(f: Failure) -> FailBox {
        let mut b = FailBox::default();
        b.push(f, Instant::now());
        b
    }

    /// The text inside the frame, rows joined without the borders.
    fn inner(rows: &[String]) -> String {
        rows.iter()
            .filter_map(|r| {
                let a = r.find('│')?;
                let z = r.rfind('│')?;
                (z > a).then(|| r[a + '│'.len_utf8()..z].trim().to_string())
            })
            .collect::<Vec<_>>()
            .join("")
    }

    fn delete_failure() -> Failure {
        Failure::new(
            "영구 삭제 실패",
            "영구 삭제 실패 1개",
            (0..30)
                .map(|i| format!("프로젝트 파일 {i}: Permission denied (os error 13)"))
                .collect(),
        )
        .note("일부는 이미 지워졌을 수 있음")
    }

    #[test]
    fn title_summary_note_and_hint_fit_a_small_screen() {
        for (w, h) in [(40, 12), (80, 24), (200, 60)] {
            let mut b = one(delete_failure());
            let rows = screen(&mut b, w, h);
            let all = rows.join("\n");
            assert!(all.contains("영구 삭제 실패"), "{all}");
            assert!(all.contains("일부는 이미 지워졌을 수 있음"), "{all}");
            assert!(all.contains("Esc"), "{all}");
            assert!(all.contains("프로젝트 파일 0"), "{all}");
            assert!(rows.iter().all(|r| r.width() <= usize::from(w)), "{all}");
        }
    }

    #[test]
    fn what_does_not_fit_is_marked_and_scrolls_to_the_last_item() {
        let mut b = one(delete_failure());
        let first = screen(&mut b, 40, 12).join("\n");
        assert!(first.contains('▼'), "{first}");
        assert!(!first.contains('▲'), "{first}");
        let now = Instant::now();
        assert!(!b.key(&press(KeyCode::PageDown), now, SETTLE));
        let second = screen(&mut b, 40, 12).join("\n");
        assert!(second.contains('▲'), "{second}");
        // the warning does not scroll away
        assert!(second.contains("일부는 이미 지워졌을 수 있음"), "{second}");
        b.key(&press(KeyCode::End), now, SETTLE);
        let last = screen(&mut b, 40, 12).join("\n");
        assert!(last.contains("파일 29"), "{last}");
        assert!(!last.contains('▼'), "{last}");
        b.key(&press(KeyCode::Home), now, SETTLE);
        b.key(&press(KeyCode::Down), now, SETTLE);
        b.key(&press(KeyCode::Up), now, SETTLE);
        assert_eq!(screen(&mut b, 40, 12).join("\n"), first);
    }

    #[test]
    fn a_long_path_wraps_and_loses_nothing() {
        let path = format!("/tmp/{}/끝-it's \"x\".txt", "아주긴폴더이름".repeat(6));
        let mut b = one(Failure::new("복사 실패", "오류", vec![path.clone()]));
        let rows = screen(&mut b, 40, 30);
        let got = inner(&rows).replace(' ', "");
        assert!(got.contains(&path.replace(' ', "")), "{got}");
    }

    #[test]
    fn control_characters_do_not_reach_the_screen() {
        let mut b = one(Failure::new(
            "t\u{1b}",
            "s\nnext",
            vec!["a\u{202e}b: \u{7}no".into()],
        ));
        let all = screen(&mut b, 60, 20).join("\n");
        assert!(all.contains("a?b: ?no"), "{all}");
        // a line break is a row of its own
        assert!(!all.contains("s?next") && all.contains("next"), "{all}");
        assert!(!all.contains('\u{1b}'));
    }

    #[test]
    fn english_hint_and_wide_text() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut b = one(delete_failure());
            let all = screen(&mut b, 40, 12).join("\n");
            assert!(all.contains("Enter/Esc: close"), "{all}");
        });
    }

    fn with_terminal() -> Failure {
        let mut f = delete_failure();
        f.terminal = Some("there".into());
        f
    }

    #[test]
    fn t_closes_only_the_front_box_and_wants_its_terminal() {
        let t = press(KeyCode::Char('t'));
        let mut b = one(with_terminal());
        b.push(delete_failure(), Instant::now());
        let mut now = Instant::now() + SETTLE * 9;
        // not drawn yet; no room to draw it
        assert!(!b.key(&t, now, SETTLE));
        screen(&mut b, 7, 2);
        now += SETTLE * 9;
        assert!(!b.key(&t, now, SETTLE));
        screen(&mut b, 60, 20);
        // (it was drawn at the time of the clock)
        now = b.since.unwrap() + SETTLE / 2;
        assert!(!b.key(&t, now, SETTLE), "too early");
        now += SETTLE * 9;
        let mut held = t;
        held.kind = KeyEventKind::Repeat;
        assert!(!b.key(&held, now, SETTLE));
        assert_eq!(b.wants_terminal(), None);
        now += SETTLE * 9;
        assert!(b.owns(&t) && b.key(&t, now, SETTLE));
        assert_eq!(b.wants_terminal(), Some("there".into()));
        assert_eq!(b.wants_terminal(), None);
        // the next has none
        screen(&mut b, 60, 20);
        now += SETTLE * 9;
        assert!(!b.owns(&t) && !b.key(&t, now, SETTLE));
        assert!(b.key(&press(KeyCode::Enter), now + SETTLE * 9, SETTLE));
        assert_eq!(b.wants_terminal(), None);
    }

    #[test]
    fn a_narrow_box_with_a_terminal_keeps_the_scroll_marks() {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                let mut b = one(with_terminal());
                screen(&mut b, 40, 12);
                b.key(&press(KeyCode::Down), Instant::now(), SETTLE);
                let all = screen(&mut b, 40, 12).join("\n");
                for text in ["t: ", "Enter/Esc: ", "▲▼"] {
                    assert!(all.contains(text), "no {text:?} in\n{all}");
                }
            });
        }
    }

    #[test]
    fn a_key_typed_ahead_does_not_close_it() {
        let t0 = Instant::now();
        let mut b = FailBox::default();
        b.push(delete_failure(), t0);
        // not drawn yet
        assert!(!b.key(&press(KeyCode::Enter), t0 + SETTLE * 3, SETTLE));
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
        let drawn = t0 + SETTLE * 10;
        term.draw(|f| b.render(f, &theme, drawn)).unwrap();
        assert!(!b.key(&press(KeyCode::Enter), drawn + SETTLE / 2, SETTLE));
        // the dropped key started the wait again
        assert!(!b.key(&press(KeyCode::Enter), drawn + SETTLE, SETTLE));
        let mut held = press(KeyCode::Enter);
        held.kind = KeyEventKind::Repeat;
        assert!(!b.key(&held, drawn + SETTLE * 3, SETTLE));
        assert!(b.key(&press(KeyCode::Enter), drawn + SETTLE * 3, SETTLE));
        assert!(b.is_empty());
    }

    #[test]
    fn plain_keys_close_and_others_do_not() {
        for c in [
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Char(' '),
            KeyCode::Char('q'),
        ] {
            assert!(closes(&press(c)), "{c:?}");
        }
        // q with the Korean input source on
        assert!(closes(&press(KeyCode::Char('ㅂ'))));
        assert!(!closes(&press(KeyCode::Char('y'))));
        assert!(!closes(&KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL
        )));
    }

    #[test]
    fn failures_wait_their_turn_and_are_bounded() {
        let mut b = FailBox::default();
        for i in 0..MAX_WAITING + 3 {
            b.push(Failure::new(format!("t{i}"), "s", vec![]), Instant::now());
        }
        assert_eq!(b.waiting().count(), MAX_WAITING);
        assert_eq!(b.dropped(), 3);
        let first = screen(&mut b, 60, 20).join("\n");
        assert!(first.contains("t0"), "{first}");
        assert!(first.contains(&format!("(1/{MAX_WAITING})")), "{first}");
        let later = Instant::now() + SETTLE * 4;
        assert!(b.key(&press(KeyCode::Esc), later, SETTLE));
        let next = screen(&mut b, 60, 20).join("\n");
        assert!(next.contains("t1"), "{next}");
        while !b.is_empty() {
            screen(&mut b, 60, 20);
            b.key(&press(KeyCode::Esc), Instant::now() + SETTLE * 4, SETTLE);
        }
        assert_eq!(b.dropped(), 0);
    }

    #[test]
    fn line_breaks_become_rows_and_a_screen_too_small_still_closes() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let t0 = Instant::now();
        let mut b = FailBox::default();
        b.push(Failure::new("t", "첫 줄\n둘째 줄", vec!["a\nb".into()]), t0);
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| b.render(f, &theme, t0)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(!text.contains('?'), "{text}");
        // shrunk below the smallest size: its keys still close it there
        let mut small = Terminal::new(TestBackend::new(7, 2)).unwrap();
        small.draw(|f| b.render(f, &theme, t0)).unwrap();
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let late = t0 + Duration::from_secs(5);
        assert!(b.key(&esc, late, Duration::ZERO));
        assert!(b.is_empty());
    }

    #[test]
    fn a_long_title_summary_and_note_are_cut() {
        let long = "가".repeat(MAX_ITEM_CHARS + 10);
        let mut b = FailBox::default();
        b.push(
            Failure::new(long.clone(), long.clone(), vec![]).note(long),
            Instant::now(),
        );
        let f = b.waiting().next().unwrap();
        for text in [&f.title, &f.summary, f.note.as_ref().unwrap()] {
            assert_eq!(text.chars().count(), MAX_ITEM_CHARS + 1);
        }
    }

    fn server(host: &str) -> SshTarget {
        SshTarget {
            host: host.into(),
            port: Some(2222),
            control_path: "/tmp/hdir %C".into(),
        }
    }

    fn connect_failure() -> Failure {
        let mut f = Failure::new(
            "서버 연결 실패",
            "대상: box.example",
            vec!["ssh: connect to host box.example port 22: Connection refused".into()],
        );
        f.check = Some(server("box.example"));
        f
    }

    /// Drawn, and long enough ago for a key.
    fn seen(b: &mut FailBox) -> Instant {
        screen(b, 80, 24);
        b.since.unwrap() + SETTLE * 2
    }

    #[test]
    fn fail_c_asks_for_a_check_and_keeps_the_box() {
        for c in ['c', 'C', 'ㅊ'] {
            let key = press(KeyCode::Char(c));
            let mut b = one(connect_failure());
            assert!(b.owns(&key));
            let early = Instant::now() + SETTLE * 9;
            assert!(!b.key(&key, early, SETTLE));
            assert_eq!(b.wants_check(), None, "not drawn yet");
            let now = seen(&mut b);
            b.key(&key, b.since.unwrap() + SETTLE / 2, SETTLE);
            assert_eq!(b.wants_check(), None, "too early");
            let mut held = key;
            held.kind = KeyEventKind::Repeat;
            b.key(&held, now + SETTLE * 3, SETTLE);
            assert_eq!(b.wants_check(), None, "held");
            let rev = b.rev();
            assert!(!b.key(&key, now + SETTLE * 9, SETTLE), "it stays open");
            assert_eq!(b.wants_check(), Some(server("box.example")), "{c}");
            assert_eq!(b.wants_check(), None);
            assert!(b.has_check() && !b.is_empty() && b.rev() != rev);
        }
        let chord = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let mut b = one(connect_failure());
        let now = seen(&mut b);
        assert!(!b.owns(&chord));
        b.key(&chord, now, SETTLE);
        assert_eq!(b.wants_check(), None);
        // a box with nothing to check has no `c`
        let c = press(KeyCode::Char('c'));
        let mut b = one(delete_failure());
        let now = seen(&mut b);
        assert!(!b.owns(&c));
        b.key(&c, now, SETTLE);
        assert_eq!(b.wants_check(), None);
        assert!(!b.has_check());
        let all = screen(&mut b, 80, 24).join("\n");
        assert!(!all.contains(" c: "), "{all}");
    }

    fn checking() -> FailBox {
        let mut b = one(connect_failure());
        let now = seen(&mut b);
        b.key(&press(KeyCode::Char('c')), now, SETTLE);
        b.wants_check();
        b
    }

    #[test]
    fn fail_check_lines_show_under_the_details_as_they_come() {
        let mut b = checking();
        let text = |b: &mut FailBox| screen(b, 80, 14).join("\n");
        let first = text(&mut b);
        assert!(
            first.contains("접속 점검") && first.contains("확인 중…"),
            "{first}"
        );
        for i in 0..8 {
            let rev = b.rev();
            b.check_line(format!("줄 {i}\u{1b}"));
            assert_ne!(b.rev(), rev);
            // the newest is in view
            let all = text(&mut b);
            assert!(all.contains(&format!("줄 {i}?")), "{all}");
            assert!(all.contains("확인 중…"), "{all}");
        }
        b.check_done();
        let all = text(&mut b);
        assert!(all.contains("줄 7") && !all.contains("확인 중"), "{all}");
        // the rest is a scroll away, and who reads there is left there
        b.key(&press(KeyCode::Home), Instant::now(), SETTLE);
        assert!(text(&mut b).contains("대상: box.example"));
        b.check_line("줄 8".into());
        let all = text(&mut b);
        assert!(
            all.contains("대상: box.example") && !all.contains("줄 8"),
            "{all}"
        );
        b.key(&press(KeyCode::End), Instant::now(), SETTLE);
        assert!(text(&mut b).contains("줄 8"));
        b.check_line("줄 9".into());
        assert!(text(&mut b).contains("줄 9"));
        // `c` again starts from the beginning
        b.key(
            &press(KeyCode::Char('c')),
            Instant::now() + SETTLE * 9,
            SETTLE,
        );
        assert!(b.wants_check().is_some());
        let all = screen(&mut b, 80, 40).join("\n");
        assert!(!all.contains("줄 7") && all.contains("확인 중…"), "{all}");
    }

    #[test]
    fn fail_check_is_forgotten_with_its_box() {
        let mut b = checking();
        b.check_line("첫 상자의 줄".into());
        b.push(connect_failure(), Instant::now());
        assert!(b.has_check(), "one that waits changes nothing");
        let now = seen(&mut b);
        assert!(b.key(&press(KeyCode::Esc), now, SETTLE));
        assert!(!b.has_check() && !b.is_empty());
        let rev = b.rev();
        b.check_line("늦은 줄".into());
        b.check_done();
        assert_eq!(b.rev(), rev);
        let all = screen(&mut b, 80, 24).join("\n");
        assert!(!all.contains("접속 점검") && !all.contains("줄"), "{all}");
        let mut b = checking();
        b.take();
        assert!(!b.has_check());
    }

    #[test]
    fn fail_check_hint_fits_narrow_and_wide_boxes() {
        use crate::i18n::Lang;
        for (lang, long, short, close) in [
            (
                Lang::Ko,
                "c: 어디서 막혔는지 확인",
                "c: 막힌 곳 확인",
                "Enter/Esc: 닫기",
            ),
            (
                Lang::En,
                "c: find where it is stuck",
                "c: where stuck",
                "Enter/Esc: close",
            ),
        ] {
            crate::i18n::with_lang(lang, || {
                for (w, c) in [(40, short), (50, long), (80, long)] {
                    let mut b = one(connect_failure());
                    let all = screen(&mut b, w, 24).join("\n");
                    assert!(all.contains(c) && all.contains(close), "{w}\n{all}");
                }
                // too narrow for both: how to close it stays
                for w in 20..40 {
                    let mut b = one(connect_failure());
                    let all = screen(&mut b, w, 24).join("\n");
                    assert!(all.contains(close), "{w}\n{all}");
                    let now = seen(&mut b);
                    b.key(&press(KeyCode::Char('c')), now, SETTLE);
                    let all = screen(&mut b, w, 6).join("\n");
                    assert!(all.contains(close) && all.contains('┘'), "{w}\n{all}");
                }
                // with the scroll marks, between the corners
                for w in [40, 50, 60, 80] {
                    let mut b = one(connect_failure());
                    for _ in 0..9 {
                        let now = seen(&mut b);
                        b.key(&press(KeyCode::Char('c')), now, SETTLE);
                        b.check_line("line".into());
                    }
                    for _ in 0..3 {
                        b.check_line("line".into());
                    }
                    screen(&mut b, w, 8);
                    b.key(&press(KeyCode::Up), Instant::now(), SETTLE);
                    let all = screen(&mut b, w, 8).join("\n");
                    for text in ["c: ", close, "▲▼", "┘"] {
                        assert!(all.contains(text), "{w}: no {text:?} in\n{all}");
                    }
                }
            });
        }
    }
}
