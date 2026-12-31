//! Full-screen scrollable text pages (help, key settings, config warnings).
//!
//! State and key handling are pure; keys arrive as keymap [`Action`]s from the
//! viewer context. [`nav`] is what the help box has besides: tabs, a list of
//! topics and a cursor.

mod nav;

use crate::spots::{self, Spot};
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use unicode_width::UnicodeWidthStr;

use crate::help_table::{self, Drawn, Part, Row, Section};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::{Cmd, Leader, Node, with_keys};
use crate::theme::Theme;
use crate::ui::fit_width;
pub use nav::Set;

/// What a page was built from, so that a config reload can build it again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Page {
    /// Nothing that names a key, but for the footer.
    #[default]
    Text,
    Help,
    ViewerHelp,
    KeySettings {
        /// The config file was there when the page was opened (looked up
        /// once: not again while the screen is in use).
        file_exists: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextScreen {
    pub page_kind: Page,
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    pub footer: String,
    /// Visible rows as of the last render (page size for PageUp/PageDown).
    rows: usize,
    /// Help mode: drawn as a box over the screen, with a search line.
    modal: bool,
    pub query: String,
    /// The page as tables; empty for a page of plain lines and in the help
    /// box, which has them in `nav`: see [`TextScreen::sections`].
    sections: Vec<Section>,
    /// The help box's tabs, topics and cursor.
    nav: Option<nav::Nav>,
    /// What `query` leaves; `None` while it is empty.
    filtered: Option<Filtered>,
    /// Columns inside the frame as of the last render.
    width: Option<usize>,
    /// The tables laid out for `width` and `query`.
    page: Vec<Drawn>,
    /// Scroll keys that came before the first render, which tells their size.
    pending: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Filtered {
    sections: Vec<Section>,
    /// Where each of them is in the page without the search.
    from: Vec<usize>,
    lines: Vec<String>,
    matches: usize,
}

fn fold_char(c: char) -> char {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// Byte ranges of the non-overlapping, case-insensitive hits of `query` in `line`.
pub fn match_ranges(line: &str, query: &str) -> Vec<(usize, usize)> {
    let q: Vec<char> = query.chars().map(fold_char).collect();
    if q.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let folded: Vec<char> = chars.iter().map(|&(_, c)| fold_char(c)).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + q.len() <= folded.len() {
        if folded[i..i + q.len()] == q[..] {
            let end = chars.get(i + q.len()).map_or(line.len(), |&(b, _)| b);
            out.push((chars[i].0, end));
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

impl TextScreen {
    pub fn new(title: &str, lines: Vec<String>, footer: String) -> Self {
        Self {
            page_kind: Page::Text,
            title: title.to_string(),
            lines,
            scroll: 0,
            footer,
            rows: 10,
            modal: false,
            query: String::new(),
            sections: Vec::new(),
            nav: None,
            filtered: None,
            width: None,
            page: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// A page of tables on the full screen.
    pub fn table(title: &str, sections: Vec<Section>, footer: String) -> Self {
        let lines = help_table::to_lines(&sections);
        Self {
            sections,
            ..Self::new(title, lines, footer)
        }
    }

    /// A page of tables as a box that filters as you type, with nothing around
    /// the table: for the tests of the table itself.
    #[cfg(test)]
    pub(crate) fn boxed(title: &str, sections: Vec<Section>) -> Self {
        Self {
            modal: true,
            ..Self::table(title, sections, String::new())
        }
    }

    pub fn is_modal(&self) -> bool {
        self.modal
    }

    /// The tables of the page, or of the set the help box shows.
    fn sections(&self) -> &[Section] {
        match &self.nav {
            Some(nav) => nav.sections(),
            None => &self.sections,
        }
    }

    /// What the search leaves of them.
    fn offered(&self) -> &[Section] {
        match &self.filtered {
            Some(f) => &f.sections,
            None => self.sections(),
        }
    }

    /// The tables on the page: of what is on offer, the topic that is chosen.
    fn on_page(&self) -> &[Section] {
        let offered = self.offered();
        let Some(topic) = self.nav.as_ref().and_then(nav::Nav::topic) else {
            return offered;
        };
        let at = match &self.filtered {
            Some(f) => f.from.iter().position(|&i| i == topic),
            None => Some(topic),
        };
        at.and_then(|i| offered.get(i..=i)).unwrap_or(&[])
    }

    /// The rows on offer: all lines, or the ones matching the query.
    pub fn shown(&self) -> &[String] {
        self.filtered.as_ref().map_or(&self.lines, |f| &f.lines)
    }

    /// Matching rows while a query is set.
    pub fn match_count(&self) -> Option<usize> {
        self.filtered.as_ref().map(|f| f.matches)
    }

    fn refilter(&mut self) {
        self.filter();
        self.scroll = 0;
        self.pending.clear();
        if let Some(nav) = self.nav.as_mut() {
            nav.start(&self.query);
        }
        if let Some(width) = self.width {
            self.page = self.laid_out(width);
            self.settle_cursor();
        }
    }

    fn filter(&mut self) {
        if let Some(nav) = self.nav.as_mut() {
            nav.count(&self.query);
        }
        self.filtered = (!self.query.is_empty()).then(|| {
            let (mut sections, mut from, mut matches) = (Vec::new(), Vec::new(), 0);
            for (i, section) in self.sections().iter().enumerate() {
                let (left, n) = help_table::filter(std::slice::from_ref(section), &self.query);
                from.extend(left.iter().map(|_| i));
                sections.extend(left);
                matches += n;
            }
            Filtered {
                lines: help_table::to_lines(&sections),
                sections,
                from,
                matches,
            }
        });
    }

    /// Put new tables into an open page. The search stays, and so does what
    /// is in view, as far as the new page goes.
    pub fn renew(&mut self, title: &str, sets: Vec<Set>) {
        let rows = self.source_rows();
        self.title = title.to_string();
        if self.nav.is_some() {
            self.renew_sets(sets);
        } else {
            self.sections = sets.into_iter().flat_map(|s| s.sections).collect();
            self.lines = help_table::to_lines(&self.sections);
            self.filter();
        }
        let cursor = self.cursor().and_then(|at| {
            let new = self.source_rows();
            nth_same(&rows, at, &new)
        });
        if let Some(width) = self.width {
            let new = self.laid_out(width);
            let page = std::mem::replace(&mut self.page, new);
            let at = self.anchored(&rows, &page).unwrap_or(self.scroll);
            self.scroll = at.min(self.max_scroll());
        }
        self.set_cursor(cursor);
        self.settle_cursor();
    }

    /// The tables on offer, drawn `width` columns wide.
    fn laid_out(&self, width: usize) -> Vec<Drawn> {
        help_table::layout(self.on_page(), width, &self.query)
    }

    /// Takes the size of the box. A page of tables laid out anew keeps the
    /// row that was at the top in view.
    fn resize(&mut self, width: usize, rows: usize) {
        let old = self.width.replace(width);
        let sized = old != Some(width) || self.rows != rows;
        self.rows = rows;
        if old != Some(width) {
            let top = (self.scroll > 0)
                .then(|| {
                    let below = self.page.iter().skip(self.scroll);
                    below.flat_map(|l| l.rows.first()).next().copied()
                })
                .flatten();
            self.page = self.laid_out(width);
            if let Some(top) = top {
                let at = self.page.iter().position(|l| l.rows.contains(&top));
                self.scroll = at.unwrap_or(0);
            }
            // (its column is another one)
            self.set_cursor(self.cursor());
        }
        self.scroll = self.scroll.min(self.max_scroll());
        if sized || self.cursor().is_none() {
            self.settle_cursor();
        }
        for action in std::mem::take(&mut self.pending) {
            self.scroll_by(action);
        }
    }

    /// The first line of the page with text of `row` on it.
    fn line_of(&self, row: usize) -> Option<usize> {
        self.page.iter().position(|l| l.rows.contains(&row))
    }

    /// The source rows on offer, in the order `Drawn::rows` counts them.
    fn source_rows(&self) -> Vec<Row> {
        let sections = self.on_page().iter();
        sections.flat_map(|s| s.rows.clone()).collect()
    }

    /// Where the view goes after the tables changed from `rows` drawn as
    /// `page`: the first row in view that is still there as it was keeps its
    /// place on the screen. Rows are told apart by what they say, not by
    /// number: a rebound action moves to another place in the list.
    fn anchored(&self, rows: &[Row], page: &[Drawn]) -> Option<usize> {
        if self.scroll == 0 {
            return None;
        }
        let new = self.source_rows();
        let below = page.iter().skip(self.scroll);
        below.flat_map(|l| &l.rows).find_map(|&at| {
            let now = self.line_of(nth_same(rows, at, &new)?)?;
            let was = page.iter().position(|l| l.rows.contains(&at))?;
            Some((now + self.scroll).saturating_sub(was))
        })
    }

    /// Lines of the page as drawn.
    fn height(&self) -> usize {
        if self.sections().is_empty() {
            self.shown().len()
        } else {
            self.page.len()
        }
    }

    pub fn type_char(&mut self, c: char) {
        if self.modal && !c.is_control() {
            self.query.push(c);
            self.refilter();
        }
    }

    pub fn backspace(&mut self) {
        if self.modal && self.query.pop().is_some() {
            self.refilter();
        }
    }

    /// Empties the query; true when there was one.
    pub fn clear_query(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.query.clear();
        self.refilter();
        true
    }
}

/// Where row `at` of `old` is in `new`, by what it says: the second of two
/// that say the same stays the second.
fn nth_same(old: &[Row], at: usize, new: &[Row]) -> Option<usize> {
    let row = old.get(at)?;
    let nth = old[..at].iter().filter(|r| *r == row).count();
    let same = new.iter().enumerate().filter(|(_, r)| *r == row);
    same.map(|(i, _)| i).nth(nth)
}

/// Outcome of a key inside the help modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpOutcome {
    Stay,
    Close,
    OpenReadmeViewer,
    OpenReadmeBrowser,
}

impl TextScreen {
    /// Stable identifier for mouse-spot matching.
    pub fn id(&self) -> u64 {
        spots::name_of(("screen", self.page_kind))
    }

    /// A key inside the help box. Printable keys (also `q`, `j`, `?`) edit the
    /// search; `action` is what the viewer keymap makes of the key.
    pub fn help_event(&mut self, key: &KeyEvent, action: Option<Action>) -> HelpOutcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let ctrl_only = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        let has_readme = matches!(self.page_kind, Page::Help | Page::ViewerHelp);
        match key.code {
            KeyCode::F(2) if plain && has_readme => return HelpOutcome::OpenReadmeViewer,
            KeyCode::Char('r') | KeyCode::Char('R') if ctrl_only && has_readme => {
                return HelpOutcome::OpenReadmeViewer;
            }
            KeyCode::F(3) if plain && has_readme => return HelpOutcome::OpenReadmeBrowser,
            KeyCode::Char('o') | KeyCode::Char('O') if ctrl_only && has_readme => {
                return HelpOutcome::OpenReadmeBrowser;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.clear_query();
                return HelpOutcome::Stay;
            }
            KeyCode::Char(c) if plain => {
                self.type_char(c);
                return HelpOutcome::Stay;
            }
            KeyCode::Backspace => {
                self.backspace();
                return HelpOutcome::Stay;
            }
            KeyCode::Esc => {
                return if self.clear_query() {
                    HelpOutcome::Stay
                } else {
                    HelpOutcome::Close
                };
            }
            KeyCode::Enter if self.enter_goes_in() => {
                self.apply(Action::ScrollRight);
                return HelpOutcome::Stay;
            }
            KeyCode::Enter | KeyCode::F(1) => return HelpOutcome::Close,
            KeyCode::Tab | KeyCode::BackTab => {
                self.next_set();
                return HelpOutcome::Stay;
            }
            // (whatever the viewer's table has them do)
            KeyCode::Left if plain => {
                self.apply(Action::ScrollLeft);
                return HelpOutcome::Stay;
            }
            KeyCode::Right if plain => {
                self.apply(Action::ScrollRight);
                return HelpOutcome::Stay;
            }
            _ => {}
        }
        match action {
            Some(Action::Help) => HelpOutcome::Close,
            Some(a) if self.apply(a) => HelpOutcome::Close,
            _ => HelpOutcome::Stay,
        }
    }

    /// A key inside the help box. Printable keys (also `q`, `j`, `?`) edit the
    /// search; `action` is what the viewer keymap makes of the key. Returns
    /// true when the box should close.
    pub fn help_key(&mut self, key: &KeyEvent, action: Option<Action>) -> bool {
        matches!(self.help_event(key, action), HelpOutcome::Close)
    }

    fn max_scroll(&self) -> usize {
        self.height().saturating_sub(self.rows)
    }

    /// Apply a viewer-context action; returns true when the screen should close.
    pub fn apply(&mut self, action: Action) -> bool {
        match action {
            Action::Quit | Action::Cancel => return true,
            _ if self.width.is_none() => self.pending.push(action),
            _ => self.scroll_by(action),
        }
        false
    }

    fn scroll_by(&mut self, action: Action) {
        if self.nav.is_some() {
            return self.go(action);
        }
        let max = self.max_scroll();
        let page = self.rows.max(1);
        match action {
            Action::CursorUp => self.scroll = self.scroll.saturating_sub(1),
            Action::CursorDown => self.scroll = (self.scroll + 1).min(max),
            Action::PageUp => self.scroll = self.scroll.saturating_sub(page),
            Action::PageDown => self.scroll = (self.scroll + page).min(max),
            Action::Home => self.scroll = 0,
            Action::End => self.scroll = max,
            _ => {}
        }
    }
}

pub fn render(frame: &mut Frame, screen: &mut TextScreen, theme: &Theme) {
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {} ", screen.title))
        .title_bottom(format!(" {} ", screen.footer))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    screen.resize(w, inner.height as usize);
    spots::note(inner, Spot::Turns);
    let lines: Vec<Line> = if screen.sections().is_empty() {
        screen
            .lines
            .iter()
            .skip(screen.scroll)
            .take(screen.rows)
            .map(|l| Line::styled(fit_width(l, w), base))
            .collect()
    } else {
        let accent = Style::default().fg(theme.title).bg(theme.bg);
        table_lines(screen, base, accent, theme)
    };
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

/// The visible lines of a page of tables, coloured.
fn table_lines(
    screen: &TextScreen,
    base: Style,
    accent: Style,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let hit = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let of = |c: Option<Color>, or| c.unwrap_or(or);
    let off = base.fg(theme.faded(of(base.fg, theme.fg), of(base.bg, theme.bg)));
    screen
        .page
        .iter()
        .skip(screen.scroll)
        .take(screen.rows)
        .map(|l| {
            let spans: Vec<Span> = l
                .spans
                .iter()
                .map(|(text, part)| {
                    let style = match part {
                        Part::Title | Part::Key => accent,
                        Part::Hit => hit,
                        Part::Off => off,
                        Part::Frame | Part::Text => base,
                    };
                    Span::styled(text.clone(), style)
                })
                .collect();
            Line::from(spans)
        })
        .collect()
}

/// The help box: about 80% x 85% of the terminal, centred; the whole
/// terminal when that would be too small to read.
pub fn help_rect(area: Rect) -> Rect {
    // u32: a big GUI grid times 80 does not fit in u16
    let pct = |n: u16, p: u32| (u32::from(n) * p / 100) as u16;
    // (room for the list of topics on a terminal 80 columns wide)
    let w = pct(area.width, 80).max(76.min(area.width));
    let h = pct(area.height, 85).max(12.min(area.height));
    crate::dialog::centered(area, w, h)
}

/// Draw a modal [`TextScreen::table`] as a box over whatever is already on screen.
pub fn render_modal(frame: &mut Frame, screen: &mut TextScreen, theme: &Theme) {
    let rect = help_rect(frame.area());
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let accent = Style::default().fg(theme.title).bg(theme.dialog_bg);
    // (with tabs the count of each set is in them)
    let title = match screen.match_count().filter(|_| !screen.has_tabs()) {
        Some(1) => crate::tr!("{} · 1개 일치", "{} · 1 match", screen.title),
        Some(n) => crate::tr!("{} · {n}개 일치", "{} · {n} matches", screen.title),
        None => screen.title.clone(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .title(Span::styled(format!(" {title} "), accent))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    if matches!(screen.page_kind, Page::Help | Page::ViewerHelp) && rect.width > 2 {
        let of = screen.id();
        let title_end = rect.x + 1 + format!(" {title} ").width() as u16;
        let badges: [(&str, KeyCode); 2] = [
            ("[F2 README]", KeyCode::F(2)),
            (t("[F3 웹]", "[F3 Web]"), KeyCode::F(3)),
        ];
        // Draw from right to left on the top border with 1-cell padding when room remains.
        let mut right = rect.right().saturating_sub(2);
        let mut any = false;
        for &(label, code) in badges.iter().rev() {
            let w = label.width() as u16;
            let lead = if any { 1 } else { 2 };
            if right < title_end + w + lead {
                break;
            }
            let x = right - w;
            let buf = frame.buffer_mut();
            if !any && x + w < rect.right() - 1 {
                buf.set_string(x + w, rect.y, " ", accent);
            }
            buf.set_string(x, rect.y, label, accent);
            buf.set_string(x - 1, rect.y, " ", accent);
            spots::note(Rect::new(x, rect.y, w, 1), Spot::Key { code, of });
            right = x.saturating_sub(1);
            any = true;
        }
    }
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    spots::note(inner, Spot::Turns);
    let table = screen.draw_around(frame, inner, base, accent, theme);
    let body = Rect {
        height: table.height.saturating_sub(1),
        ..table
    };
    let w = usize::from(body.width);
    screen.resize(w, body.height.into());
    let lines = if screen.on_page().is_empty() {
        vec![Line::styled(fit_width(&screen.no_match_text(), w), base)]
    } else {
        table_lines(screen, base, accent, theme)
    };
    frame.render_widget(Paragraph::new(lines).style(base), body);
    screen.draw_cursor(frame, body, theme);
    // where one is, on the bottom border, when there is more than a page
    let total = screen.height();
    let mut room = usize::from(inner.width);
    if total > screen.rows {
        let at = format!(" {}/{total} ", screen.scroll + screen.rows);
        let len = at.width() as u16;
        if len < inner.width {
            room -= usize::from(len);
            let x = inner.right() - len;
            frame
                .buffer_mut()
                .set_string(x, rect.bottom() - 1, at, accent);
        }
    }
    let mut keys = screen.keys_line(room);
    if keys.width() > room {
        keys = fit_width(&keys, room);
    }
    frame
        .buffer_mut()
        .set_string(inner.x, rect.bottom() - 1, keys, base);
    // the search line, last row of the box
    let row = Rect {
        y: inner.bottom() - 1,
        height: 1,
        ..inner
    };
    let w = usize::from(inner.width);
    let prompt = t("검색: ", "Search: ");
    let dim = base.add_modifier(Modifier::DIM);
    let room = w.saturating_sub(prompt.width());
    let mut spans = vec![Span::styled(prompt, accent)];
    if screen.query.is_empty() {
        // the next letter goes to where this begins
        let hint = fit_width(t("글자를 입력하세요", "type here"), room);
        let (first, rest) = hint.split_at(hint.chars().next().map_or(0, char::len_utf8));
        let at = dim.add_modifier(Modifier::RAPID_BLINK);
        spans.push(Span::styled(first.to_string(), at));
        spans.push(Span::styled(rest.to_string(), dim));
    } else {
        let tail = crate::ui::tail_width(&screen.query, room.saturating_sub(1));
        spans.push(Span::styled(tail, base));
        spans.push(Span::styled("▏", base.add_modifier(Modifier::RAPID_BLINK)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(base), row);
}

/// Display name of an action in both languages: `(Korean, English)`.
pub fn action_texts(a: Action) -> (&'static str, &'static str) {
    match a {
        Action::CursorUp => ("위로 이동", "Move up"),
        Action::CursorDown => ("아래로 이동", "Move down"),
        Action::PageUp => ("페이지 위로", "Page up"),
        Action::PageDown => ("페이지 아래로", "Page down"),
        Action::Home => ("처음으로", "Go to top"),
        Action::End => ("끝으로", "Go to end"),
        Action::Enter => ("열기 / 실행", "Open / run"),
        Action::Parent => ("상위 디렉터리", "Parent directory"),
        Action::SwitchPanel => ("패널 전환", "Switch panel"),
        Action::FocusLeft => ("왼쪽 패널로", "Go to the left panel"),
        Action::FocusRight => ("오른쪽 패널로", "Go to the right panel"),
        Action::ToggleSelect => ("선택 토글", "Toggle selection"),
        Action::ToggleHidden => ("숨김 파일 토글", "Toggle hidden files"),
        Action::View => ("보기", "View"),
        Action::Edit => ("편집", "Edit"),
        Action::Copy => ("복사", "Copy"),
        Action::Move => ("이동", "Move"),
        Action::Mkdir => ("새 폴더", "New folder"),
        Action::NewFile => ("새 파일 (빈 파일)", "New file (empty)"),
        Action::Rename => ("이름 변경", "Rename"),
        Action::Delete => ("삭제 (휴지통)", "Delete (to trash)"),
        Action::DeletePermanent => (
            "영구 삭제 (휴지통 안 거침)",
            "Delete permanently (skips the trash)",
        ),
        Action::TrashView => ("휴지통 보기", "View trash"),
        Action::EmptyTrash => ("휴지통 비우기", "Empty trash"),
        Action::SelectOlder => (
            "오래된 항목 선택 (휴지통)",
            "Select items older than N days (trash)",
        ),
        Action::SelectAll => (
            "전체 선택 (다시 누르면 해제)",
            "Select all (again to clear)",
        ),
        Action::Menu => ("메뉴", "Menu"),
        Action::Help => ("도움말", "Help"),
        Action::Quit => ("종료", "Quit"),
        Action::QuitNoCd => ("종료 (cd 안 함)", "Quit (no cd)"),
        Action::Restart => ("hdir 다시 시작", "Restart hdir"),
        Action::Undo => ("되돌리기", "Undo"),
        Action::CommandLine => ("명령줄", "Command line"),
        Action::ToggleMode => ("모드 전환", "Switch mode"),
        Action::ConnectLeft => ("왼쪽 패널 연결", "Connect left panel"),
        Action::ConnectRight => ("오른쪽 패널 연결", "Connect right panel"),
        Action::LeaveServer => (
            "서버에서 나오기 (이 컴퓨터의 폴더로)",
            "Leave the server (back to this computer)",
        ),
        Action::Locations => ("드라이브·서버", "Drives & servers"),
        Action::OpenWith => ("연결 프로그램 선택", "Choose program"),
        Action::Favorites => ("즐겨찾기", "Favorites"),
        Action::History => ("최근 경로", "History"),
        Action::Tree => ("디렉터리 트리", "Directory tree"),
        Action::FindFiles => ("파일 찾기", "Find files"),
        Action::FindComputer => (
            "컴퓨터 전체에서 이름으로 찾기 (색인)",
            "Find by name on the whole computer (index)",
        ),
        Action::FileJump => (
            "하위 파일로 바로 이동 (퍼지)",
            "Jump to a file below (fuzzy)",
        ),
        Action::CommandPalette => (
            "명령 팔레트 (명령 검색)",
            "Command palette (search commands)",
        ),
        Action::Aliases => (
            "별칭 관리 (명령줄·셸 프로필 연동)",
            "Manage command aliases (synced to shell profile)",
        ),
        Action::DirJump => (
            "자주 가는 폴더로 점프 (퍼지)",
            "Jump to a favorite or frequent folder (fuzzy)",
        ),
        Action::FeedPanel => (
            "결과를 패널 목록으로 보내기",
            "Send the results to the panel as a list",
        ),
        Action::SearchRegex => (
            "정규식으로 다시 찾기 / 글자 그대로 찾기",
            "Search again as a regex / as plain text",
        ),
        Action::SearchCase => (
            "대소문자 구분해서 다시 찾기 / 구분 없이",
            "Search again with case mattering / not",
        ),
        Action::ShowFolder => (
            "항목이 든 폴더로 이동 (찾기 목록)",
            "Go to the entry's folder (found list)",
        ),
        Action::Sort => ("정렬", "Sort"),
        Action::Filter => ("빠른 필터", "Quick filter"),
        Action::SelectPattern => ("패턴으로 선택", "Select by pattern"),
        Action::UnselectPattern => ("패턴으로 선택 해제", "Unselect by pattern"),
        Action::InvertSelect => ("선택 반전", "Invert selection"),
        Action::SelectSameExt => (
            "커서 파일과 같은 확장자 선택",
            "Select same extension as cursor file",
        ),
        Action::UnselectSameExt => (
            "커서 파일과 같은 확장자 선택 해제",
            "Unselect same extension as cursor file",
        ),
        Action::CompareFiles => ("파일 내용 비교", "Compare files"),
        Action::CompareDirs => ("폴더 비교·동기화", "Compare folders"),
        Action::QuickView => (
            "빠른 보기 (반대편 패널에 미리보기)",
            "Quick view (preview in the other panel)",
        ),
        Action::PreviewFull => ("미리보기를 전체 화면으로", "Preview on the whole screen"),
        Action::ThirdColumn => (
            "정보 열 켜고 끄기 (미리보기·명령, 넓은 화면)",
            "Info column on or off (preview and commands, wide screens)",
        ),
        Action::ToggleMouse => (
            "터미널의 마우스 켜고 끄기 (이번 실행만)",
            "The mouse in a terminal on or off (for this run)",
        ),
        Action::PanelCount => ("패널 수 (한 개 또는 두 개)", "One or two panels"),
        Action::FollowLog => (
            "로그 따라가기 (tail -f, 커서 파일)",
            "Follow the file as it grows (tail -f)",
        ),
        Action::DiskUsage => (
            "디스크 사용량 분석 (큰 항목 찾기)",
            "Disk usage (find what is big)",
        ),
        Action::Monitor => (
            "시스템 모니터 (개요·시스템·프로세스·열린 포트·연결·네트워크)",
            "System monitor (overview, system, processes, listening ports, connections, network)",
        ),
        Action::SystemMonitor => ("시스템 모니터 (btop)", "System monitor (btop)"),
        Action::CleanDownloads => (
            "다운로드 정리 (지울 만한 것 찾기)",
            "Clean up Downloads (find what could go)",
        ),
        Action::CleanFolder => (
            "이 폴더 정리 (지울 만한 것 찾기)",
            "Clean up this folder (find what could go)",
        ),
        Action::Update => ("업데이트", "Update hdir"),
        Action::EditConfig => ("설정 파일 편집", "Edit config file"),
        Action::Settings => ("설정 (보기·바꾸기)", "Settings (see and change)"),
        Action::Reload => ("패널 새로 고침", "Reload the panel"),
        Action::Docker => (
            "Docker 컨테이너 (목록·로그·시작·중지·셸)",
            "Docker containers (list, logs, start, stop, shell)",
        ),
        Action::Services => (
            "systemd 서비스 (목록·로그·시작·중지·재시작)",
            "systemd services (list, journal, start, stop, restart)",
        ),
        Action::Packages => (
            "설치된 패키지 (brew·apt·dnf·winget 목록과 새 버전)",
            "Installed packages (brew, apt, dnf, winget: list and newer versions)",
        ),
        Action::Cron => (
            "예약 작업 (crontab 보기·추가·편집·켜기·끄기)",
            "Scheduled jobs (view, add, edit, switch crontab entries)",
        ),
        Action::Env => (
            ".env 관리 (환경 변수 보기·추가·편집·주석)",
            ".env manager (view, add, edit, toggle env vars)",
        ),
        Action::CompanionTools => (
            "동반 도구 (lazygit·lazydocker 실행 및 CLI 도구 설치)",
            "Companion tools (run lazygit, lazydocker, install CLI tools)",
        ),
        Action::Recipes => (
            "배포 레시피 (파일 올리기·서비스 재시작·확인을 순서대로)",
            "Deploy recipes (copy, restart, check in order)",
        ),
        Action::Wiki => (
            "공용 위키 (본문·목차 보기 및 폴더 이동)",
            "Shared wiki (read pages, browse index, jump to folder)",
        ),
        Action::Git => (
            "Git (바뀐 파일·diff 보기)",
            "Git (changed files and their diffs)",
        ),
        Action::Readme => ("설명서 (README) 읽기", "The manual (README)"),
        Action::Plugins => (
            "플러그인 (설정 폴더의 도구 창)",
            "Plugins (tool windows from the config folder)",
        ),
        Action::FailureLog => (
            "실패 기록 (보기·복사·비우기)",
            "Failure log (read, copy, clear)",
        ),
        Action::Journal => ("작업 저널 (한 일 기록)", "Journal (what was done)"),
        Action::FollowPause => ("따라가기 멈춤 / 재개", "Pause / resume following"),
        Action::FollowFilter => ("로그 필터 (정규식)", "Log filter (regex)"),
        Action::FollowFull => ("전체 화면 전환 (로그)", "Full screen on / off (log)"),
        Action::GoHome => (
            "홈 폴더로 (서버에서는 원격 홈)",
            "Go to the home folder (remote home on a server)",
        ),
        Action::GoToPath => (
            "경로를 입력해 바로 이동 (파일이면 커서도)",
            "Type a path and go there (cursor on a file)",
        ),
        Action::Properties => ("속성 보기 (커서 항목)", "Properties (cursor entry)"),
        Action::CycleColumns => ("열 구성 전환 (활성 패널)", "Next column set (active panel)"),
        Action::CopyPath => ("경로를 클립보드로", "Copy path to clipboard"),
        Action::Pack => (
            "선택 파일 압축 (.zip, .tar.gz, .7z)",
            "Create archive (.zip, .tar.gz, .7z)",
        ),
        Action::Unpack => (
            "압축 파일을 폴더에 풀기 (열지 않고)",
            "Unpack an archive into a folder (without opening it)",
        ),
        Action::ToggleExec => ("실행 권한 빠른 토글 (+x)", "Toggle execute permission (+x)"),
        Action::Chmod => ("권한 변경 (chmod)", "Change permissions (chmod)"),
        Action::Chown => ("소유자 변경 (chown)", "Change owner (chown)"),
        Action::MakeSymlink => ("심볼릭 링크 생성 (ln -s)", "Create symbolic link (ln -s)"),
        Action::Checksum => (
            "파일 체크섬 계산 (SHA-256, MD5)",
            "Calculate checksum (SHA-256, MD5)",
        ),
        Action::CompareChecksum => (
            "양쪽 파일 체크섬 비교 (SHA-256, MD5)",
            "Compare checksums of both files",
        ),
        Action::OpenIde => ("현재 폴더를 IDE로 열기", "Open folder in IDE"),
        Action::OpenTerminal => ("현재 폴더로 새 터미널 열기", "Open new terminal here"),
        Action::Subshell => (
            "현재 폴더에서 내 셸 열기 (exit로 돌아옴)",
            "Open a shell here (exit comes back)",
        ),
        Action::PanelShell => (
            "패널에서 셸 열기·숨기기",
            "Open or hide a shell in the panel",
        ),
        Action::ContextMenu => ("커서에 있는 파일의 메뉴", "Menu of the file at the cursor"),
        Action::CopyPathMenu => (
            "경로 복사 메뉴 (절대·상대·이름·원격)",
            "Copy path menu (absolute, relative, name, remote)",
        ),
        Action::DirToRight => ("오른쪽으로 복사로 계획", "Plan copy to the right"),
        Action::DirToLeft => ("왼쪽으로 복사로 계획", "Plan copy to the left"),
        Action::DirSkip => ("건너뛰기 전환", "Toggle skip"),
        Action::DirClear => ("계획 지우기", "Clear plan"),
        Action::DirApply => ("계획대로 복사", "Copy as planned"),
        Action::DirShowOnlyLeft => ("왼쪽에만 있는 항목 보기 전환", "Show / hide left only"),
        Action::DirShowOnlyRight => ("오른쪽에만 있는 항목 보기 전환", "Show / hide right only"),
        Action::DirShowSame => ("같은 항목 보기 전환", "Show / hide same"),
        Action::DirShowNewer => ("더 새로운 항목 보기 전환", "Show / hide newer"),
        Action::DirShowDiffer => ("다른 항목 보기 전환", "Show / hide different"),
        Action::DirSubdirs => ("하위 폴더 포함 전환", "Include subfolders"),
        Action::DirContent => ("내용 비교 전환", "Compare content"),
        Action::NextHunk => ("다음 차이", "Next difference"),
        Action::PrevHunk => ("이전 차이", "Previous difference"),
        Action::ToggleEqual => ("같은 줄 숨김 전환", "Hide / show equal lines"),
        Action::MultiRename => ("이름 일괄 변경", "Rename many"),
        Action::ToggleMarkdown => (
            "서식 / 원문 전환 (Markdown)",
            "Formatted / source (Markdown)",
        ),
        Action::ToggleJson => ("JSON 로그 보기 전환", "Toggle JSON log view"),
        Action::ToggleEnvMask => ("값 가리기 / 보기 (.env)", "Hide / show values (.env)"),
        Action::Expand => ("펼치기", "Expand"),
        Action::Collapse => ("접기 / 상위", "Collapse / up"),
        Action::ExpandAll => ("하위 폴더 모두 펼치기", "Expand all folders below"),
        Action::CollapseAll => ("하위 폴더 모두 접기", "Collapse all folders below"),
        Action::CancelJob => ("작업 취소, 필터 해제", "Cancel job, clear filter"),
        Action::JobList => (
            "작업 목록 (대기·진행·완료)",
            "Job list (waiting, running, done)",
        ),
        Action::ScrollLeft => ("왼쪽으로 스크롤", "Scroll left"),
        Action::ScrollRight => ("오른쪽으로 스크롤", "Scroll right"),
        Action::Search => ("검색", "Search"),
        Action::SearchNext => ("다음 검색 결과", "Next match"),
        Action::ItemUp => ("항목 위로 (즐겨찾기)", "Move item up (favorites)"),
        Action::ItemDown => ("항목 아래로 (즐겨찾기)", "Move item down (favorites)"),
        Action::Separator => ("구분선 넣기 (즐겨찾기)", "Insert separator (favorites)"),
        Action::AddLabeled => ("이름 붙여 추가 (즐겨찾기)", "Add with a label (favorites)"),
        Action::AddPair => (
            "좌우 폴더 쌍 추가 (즐겨찾기)",
            "Add left+right pair (favorites)",
        ),
        Action::AddPairLabeled => (
            "이름 붙여 쌍 추가 (즐겨찾기)",
            "Add pair with a label (favorites)",
        ),
        Action::Hotlist1 => ("즐겨찾기 1번으로", "Go to favorite 1"),
        Action::Hotlist2 => ("즐겨찾기 2번으로", "Go to favorite 2"),
        Action::Hotlist3 => ("즐겨찾기 3번으로", "Go to favorite 3"),
        Action::Hotlist4 => ("즐겨찾기 4번으로", "Go to favorite 4"),
        Action::Hotlist5 => ("즐겨찾기 5번으로", "Go to favorite 5"),
        Action::Hotlist6 => ("즐겨찾기 6번으로", "Go to favorite 6"),
        Action::Hotlist7 => ("즐겨찾기 7번으로", "Go to favorite 7"),
        Action::Hotlist8 => ("즐겨찾기 8번으로", "Go to favorite 8"),
        Action::Hotlist9 => ("즐겨찾기 9번으로", "Go to favorite 9"),
        Action::Confirm => ("확인", "OK"),
        Action::Cancel => ("취소", "Cancel"),
    }
}

/// Display name of an action (help screen), in the screen language.
pub fn action_label(a: Action) -> &'static str {
    let (ko, en) = action_texts(a);
    t(ko, en)
}

fn context_label(c: Context) -> &'static str {
    match c {
        Context::Panel => t("패널", "Panel"),
        Context::Trash => t("휴지통", "Trash"),
        Context::Viewer => t("뷰어 / 도움말", "Viewer / help"),
        Context::Dialog => t("대화상자", "Dialog"),
        Context::Menu => t("메뉴", "Menu"),
        Context::Tree => t("디렉터리 트리", "Directory tree"),
        Context::Search => t("파일 찾기 결과", "Find results"),
        Context::Compare => t("파일 비교", "File compare"),
        Context::DirCompare => t("폴더 비교", "Folder compare"),
        Context::Follow => t("로그 따라가기", "Log follow"),
        Context::Cleanup => t("다운로드 정리", "Cleanup"),
        Context::Docker => "Docker",
        Context::Services => t("서비스", "Services"),
        Context::Packages => t("패키지", "Packages"),
        Context::Cron => t("예약 작업", "Scheduled jobs"),
        Context::Env => ".env",
        Context::Companion => t("동반 도구", "Companion tools"),
        Context::Wiki => t("위키", "Wiki"),
        Context::Plugin => t("플러그인", "Plugins"),
        Context::Git => "Git",
        Context::Shell => t("패널 셸", "Panel shell"),
        Context::Favorites => t("즐겨찾기", "Favorites"),
        Context::Aliases => t("별칭", "Aliases"),
        Context::Locations => t("드라이브·서버", "Drives & servers"),
    }
}

/// The help page: every context's bindings, generated from the live keymap,
/// then the fixed keys of the views.
pub fn help_sections(km: &Keymap) -> Vec<Section> {
    help_sections_with(km, &Leader::default())
}

/// Which table of the panel's keys an action stands in: a place in
/// [`panel_group_titles`]. Every action is named, so a new one does not
/// compile until it has a group.
fn panel_group(a: Action) -> usize {
    use Action::*;
    if a.hotlist_number().is_some() {
        return 5;
    }
    match a {
        // files (the Mdir F3-F8 keys stay together)
        View | Edit | Copy | Move | Mkdir | NewFile | Rename | MultiRename | Delete
        | DeletePermanent | TrashView | EmptyTrash | Undo | CopyPath | CopyPathMenu | Pack
        | Unpack | ToggleExec | Chmod | Chown | MakeSymlink | Properties | JobList | CancelJob => 0,
        // moving
        CursorUp | CursorDown | PageUp | PageDown | Home | End | Enter | Parent | SwitchPanel
        | FocusLeft | FocusRight => 1,
        // selection and view
        ToggleSelect | SelectAll | SelectOlder | SelectPattern | UnselectPattern | InvertSelect
        | SelectSameExt | UnselectSameExt | ToggleHidden | Reload | Sort | Filter
        | CycleColumns | ThirdColumn | PanelCount | ToggleMode | ToggleMouse => 2,
        // find and look
        OpenWith | FindFiles | FindComputer | FileJump | FeedPanel | ShowFolder | CompareFiles
        | CompareDirs | QuickView | PreviewFull | FollowLog | Checksum | CompareChecksum => 3,
        // tools
        DiskUsage | Monitor | CleanDownloads | CleanFolder | SystemMonitor | Docker | Services
        | Packages | Cron | FailureLog | Journal | Settings | Plugins | Git | Env
        | CompanionTools | Recipes | Wiki | OpenIde | OpenTerminal | Subshell | PanelShell
        | Aliases | Update | EditConfig => 4,
        // places and servers (the hotlist returned above)
        ConnectLeft | ConnectRight | LeaveServer | Locations | Favorites | History | Tree
        | DirJump | GoHome | GoToPath | Hotlist1 | Hotlist2 | Hotlist3 | Hotlist4 | Hotlist5
        | Hotlist6 | Hotlist7 | Hotlist8 | Hotlist9 => 5,
        // others, and what only other views bind
        Menu | Help | Quit | QuitNoCd | Restart | CommandLine | CommandPalette | ContextMenu
        | Readme | FollowPause | FollowFilter | FollowFull | DirToRight | DirToLeft | DirSkip
        | DirClear | DirApply | DirShowOnlyLeft | DirShowOnlyRight | DirShowSame | DirShowNewer
        | DirShowDiffer | DirSubdirs | DirContent | NextHunk | PrevHunk | ToggleEqual
        | ToggleMarkdown | ToggleJson | ToggleEnvMask | Expand | Collapse | ExpandAll
        | CollapseAll | ScrollLeft | ScrollRight | Search | SearchNext | SearchRegex
        | SearchCase | ItemUp | ItemDown | Separator | AddLabeled | AddPair | AddPairLabeled
        | Confirm | Cancel => 6,
    }
}

fn panel_group_titles() -> [&'static str; 7] {
    [
        t("파일 작업", "Files"),
        t("이동", "Moving"),
        t("선택·화면", "Selection and view"),
        t("찾기·보기", "Find and look"),
        t("도구", "Tools"),
        t("위치·원격", "Places and servers"),
        t("기타", "Others"),
    ]
}

/// The panel's keys, a table for each group; a group with no key is left out.
/// A search for the panel's name brings them all, one for a group's name only
/// the rows that have it.
fn grouped_panel(km: &Keymap, off: Off) -> Vec<Section> {
    let panel = context_label(Context::Panel);
    let mut groups = panel_group_titles().map(|name| Section {
        title: format!("{panel} · {name}"),
        whole_by: Some(panel.to_string()),
        rows: Vec::new(),
    });
    for (action, row) in key_rows(km, Context::Panel, off) {
        groups[panel_group(action)].rows.push(row);
    }
    groups.into_iter().filter(|g| !g.rows.is_empty()).collect()
}

/// The rows of the F9 menu that no action stands for, in its order: no key can
/// be bound to them.
pub(crate) fn menu_only() -> [&'static str; 4] {
    [
        t("테마 선택", "Choose theme"),
        t("키 설정 보기", "View key settings"),
        t("설정 다시 읽기", "Reload config"),
        t("설정 경고 보기", "View config warnings"),
    ]
}

/// What a panel can do and has no key for, with the way to it: the leader
/// key's path, else the command palette; then the rows of [`menu_only`].
fn keyless_section(km: &Keymap, leader: &Leader, off: Off) -> Section {
    use crate::palette::{ORDER, Offer, offer};
    let ctx = Context::Panel;
    let pair = |key: String, text: String, off| Row::Pair { key, text, off };
    let keyless = |a: &Action| km.keys_for(ctx, *a).is_empty();
    // the nine favorites in one row, where they stand together
    let nine: Vec<Action> = (ORDER.iter().copied())
        .filter(|a| a.hotlist_number().is_some())
        .collect();
    let together = nine.iter().all(keyless).then(|| {
        let mut ways = nine.iter().map(|a| {
            let way = leader.path_text(ctx, *a)?;
            let digit = a.hotlist_number()?.to_string();
            way.strip_suffix(&digit).map(str::to_string)
        });
        let first = ways.next()??;
        ways.all(|w| w.as_ref() == Some(&first))
            .then(|| format!("{first}1-9"))
    });
    let together = together.flatten();
    let menu: Vec<String> = (leader.label_for(km, ctx, Action::Menu).into_iter())
        .chain(leader.path_text(ctx, Action::Menu))
        .collect();
    // (without a plain key the first is the path already)
    let menu = match &menu[..] {
        [] => None,
        [a, b] if a == b => Some(a.clone()),
        all => Some(all.join(", ")),
    };
    // each of the two opens the other
    let palette = leader.label_for(km, ctx, Action::CommandPalette);
    let by_palette = palette.clone().or(menu.clone()).unwrap_or_default();
    let by_menu = menu.or(palette).unwrap_or_default();
    let in_menu = |name: &str| crate::tr!("{name} (메뉴에서)", "{name} (in the menu)");
    let mut rows = Vec::new();
    // (the palette does not list itself)
    let offered = (ORDER.iter())
        .filter(|a| offer(**a) != Offer::No)
        .chain([&Action::CommandPalette]);
    for &a in offered.filter(|a| keyless(a)) {
        let dim = off(ctx, a);
        match (a.hotlist_number(), &together) {
            (Some(1), Some(ways)) => {
                let name = t("즐겨찾기 1~9번으로", "Go to favorite 1 to 9");
                rows.push(pair(ways.clone(), name.into(), dim));
                continue;
            }
            (Some(_), Some(_)) => continue,
            _ => {}
        }
        let name = action_label(a);
        rows.push(match leader.label_for(km, ctx, a) {
            Some(way) => pair(way, name.into(), dim),
            None if a == Action::CommandPalette => pair(by_menu.clone(), in_menu(name), dim),
            None => {
                let text = crate::tr!("{name} (명령 팔레트에서)", "{name} (in the palette)");
                pair(by_palette.clone(), text, dim)
            }
        });
    }
    rows.extend(menu_only().map(|name| pair(by_menu.clone(), in_menu(name), false)));
    Section {
        title: t("단축키 없는 명령", "Commands without a key").to_string(),
        // a search for "key" or "command" must not bring all of it
        whole_by: Some(String::new()),
        rows,
    }
}

/// [`help_sections`] with the leader menus in force, for the titles that
/// name the way to a window.
pub fn help_sections_with(km: &Keymap, leader: &Leader) -> Vec<Section> {
    help_sections_off(km, leader, &|_, _| false)
}

/// Whether an action does nothing now, for the pages that show it dim.
pub type Off<'a> = &'a dyn Fn(Context, Action) -> bool;

/// [`help_sections_with`], what `off` names drawn dim.
pub fn help_sections_off(km: &Keymap, leader: &Leader, off: Off) -> Vec<Section> {
    let label = |action| leader.label_for(km, Context::Panel, action);
    let mut out = grouped_panel(km, off);
    out.push(keyless_section(km, leader, off));
    out.extend(keymap_sections(
        km,
        &[
            Context::Trash,
            Context::Viewer,
            Context::Dialog,
            Context::Menu,
            Context::Tree,
            Context::Search,
            Context::Compare,
            Context::DirCompare,
            Context::Follow,
        ],
        off,
    ));
    out.extend([
        rule_section(),
        location_section(leader),
        command_line_section(),
        tree_search_section(),
        jump_section(label(Action::FileJump)),
        dir_jump_section(label(Action::DirJump)),
        cleanup_section(leader),
        update_section(leader),
        readme_section(),
        env_compare_section(),
        common_section(),
        pane_section(leader),
        fold_section(),
        log_filter_section(),
    ]);
    out
}

/// Say at the top what a dim entry is, when there is one.
pub fn explain_dim(sections: &mut [Section]) {
    let dim = |r: &Row| matches!(r, Row::Pair { off: true, .. });
    if sections.iter().any(|s| s.rows.iter().any(dim)) {
        let note = Row::Note(
            crate::i18n::t(
                "흐린 항목: 지금 안 되는 기능 (그 키를 누르면 이유가 나옴)",
                "Dim: does not work now (its key says why)",
            )
            .into(),
        );
        if let Some(first) = sections.first_mut() {
            first.rows.insert(0, note);
        }
    }
}

/// The viewer's help: its own keys and the log filter.
pub fn viewer_help_sections(km: &Keymap, off: Off) -> Vec<Section> {
    let mut out = keymap_sections(km, &[Context::Viewer], off);
    out.push(fold_section());
    out.push(log_filter_section());
    out.push(readme_section());
    out
}

/// The keys of a JSON or YAML file in the viewer (HDIR-516).
pub(crate) fn fold_section() -> Section {
    pairs(
        t(
            "JSON·YAML 접어 보기 (뷰어)",
            "JSON and YAML folded (viewer)",
        ),
        &[
            ("Enter", t("접기 / 펴기", "Fold / unfold")),
            (
                "← / →",
                t(
                    "접기(또는 위 단계로) / 펴기",
                    "Fold (or up a level) / unfold",
                ),
            ),
            ("+ / -", t("모두 펴기 / 모두 접기", "Unfold all / fold all")),
            (
                "/, n, N",
                t(
                    "검색(접힌 곳도), 다음, 이전",
                    "Find (in folds too), next, previous",
                ),
            ),
            (
                "y",
                t(
                    "커서의 항목을 JSON 복사",
                    "Copy the item under the cursor as JSON",
                ),
            ),
            ("J", t("원문 / 접어 보기", "Source / folding view")),
        ],
    )
}

/// How to open the full README from the help modal (built-in viewer or browser).
pub(crate) fn readme_section() -> Section {
    let mut section = pairs(
        t("설명서 (README)", "Manual (README)"),
        &[
            (
                "F2, Ctrl+R",
                t(
                    "내장 마크다운 뷰어로 README 보기 (오프라인)",
                    "Open README in the built-in viewer (offline)",
                ),
            ),
            (
                "F3, Ctrl+O",
                t(
                    "기본 브라우저로 GitHub README 열기",
                    "Open GitHub README in the default browser",
                ),
            ),
        ],
    );
    section.rows.push(Row::Note(crate::README_URL.to_string()));
    section
}

/// The keys of the `.env` comparison (HDIR-441).
pub(crate) fn env_compare_section() -> Section {
    pairs(
        t(".env 변수 비교", ".env comparison"),
        &[
            (
                "> / <",
                t(
                    "커서의 변수를 오른쪽 / 왼쪽 파일에 넣기 (묻고)",
                    "Put the variable into the right / left file (asks)",
                ),
            ),
            (
                "v / V",
                t("가린 값 한 줄 / 모두 보기", "Show one value row / all"),
            ),
            (
                "a, e",
                t("같은 것 숨기기·보기", "Hide or show the same ones"),
            ),
            ("/", t("이름으로 거르기", "Filter by name")),
            ("r", t("두 파일 다시 읽기", "Read both files again")),
            ("Esc, q", t("닫기", "Close")),
        ],
    )
}

/// The fixed keys of the `:` line (HDIR-350), for the help page.
pub(crate) fn command_line_section() -> Section {
    let rows: [(&str, &str); 6] = [
        (
            "Tab",
            t(
                "커서의 단어 완성 (경로·PATH 명령·별칭)",
                "complete the word (path, program, alias)",
            ),
        ),
        (
            "Tab, Shift+Tab",
            t(
                "목록에서 다음 / 이전 이름",
                "in the list: next / previous name",
            ),
        ),
        (
            "Enter",
            t(
                "목록: 보이는 이름 고르기 (실행 안 함)",
                "in the list: take the name (no run)",
            ),
        ),
        (
            "Esc",
            t(
                "목록 닫고 치던 대로 되돌림",
                "close the list, back to what was typed",
            ),
        ),
        ("↑ ↓", t("이전에 실행한 명령", "commands run before")),
        ("cd <Tab>", t("폴더만", "folders only")),
    ];
    pairs(t("명령줄 (:)", "Command line (:)"), &rows)
}

/// The list of drives and servers (HDIR-306), for the help pages.
pub(crate) fn location_section(leader: &Leader) -> Section {
    // the way to the list, and the letters of its own menu (not the digits)
    let open = leader
        .path_text(Context::Panel, Action::Locations)
        .unwrap_or_else(|| t("F9 메뉴", "F9 menu").to_string());
    let own: Vec<String> = (leader.locations.items.iter())
        .filter(|i| !i.fkey && i.node != Node::Cmd(Cmd::Action(Action::Cancel)))
        .map(|i| i.key.to_string())
        .collect();
    let own = match leader.keys.first() {
        Some(lead) if !own.is_empty() => Some(format!("{lead} {}", own.join(" "))),
        _ => None,
    };
    let mut rows: Vec<(&str, &str)> = vec![
        (
            open.as_str(),
            t(
                "활성 패널의 로컬·드라이브·서버 목록 (F9 메뉴, 팔레트)",
                "local, drives, servers of the active panel (F9, palette)",
            ),
        ),
        (
            "a-z, Backspace",
            t(
                "목록에서 글자를 치면 거르기",
                "in that list: type to narrow",
            ),
        ),
        (
            "Tab",
            t(
                "추가·편집·삭제·에디터로 열기 (행에 따라)",
                "add, edit, delete, open in editor (by row)",
            ),
        ),
        (
            "Delete",
            t(
                "ssh Host 삭제 (묻고, 기본은 취소)",
                "delete an ssh Host (asks; Cancel first)",
            ),
        ),
        (
            "F4",
            t(
                "그 서버를 적은 파일의 줄을 에디터로",
                "editor at the server's line in its file",
            ),
        ),
    ];
    if let Some(own) = &own {
        rows.push((
            own.as_str(),
            t(
                "거르기 전이면 리더 메뉴로 같은 동작",
                "before typing: the same from the leader menu",
            ),
        ));
    }
    pairs(t("드라이브·서버", "Drives & servers"), &rows)
}

/// The log filter (`&` in a followed log and the F3 viewer), for the help
/// pages: what the field syntax is and how plain lines are treated.
pub(crate) fn log_filter_section() -> Section {
    let rows: [(&str, &str); 6] = [
        (
            "level=error req_id",
            t(
                "JSON 줄의 필드 조건 (공백은 모두 만족)",
                "JSON fields (a space means all of them)",
            ),
        ),
        (
            "key=v  key!=v  key~part",
            t("같음 / 다름 / 포함", "equal / not equal / contains"),
        ),
        (
            ".key  !key",
            t("필드가 있음 / 없음", "field is set / unset"),
        ),
        (
            "tags=db",
            t(
                "배열은 원소 하나만 같아도 맞음",
                "an array matches if any element equals",
            ),
        ),
        (
            "level!=debug  !health",
            t(
                "JSON 아닌 줄은 식 전체를 글자로 찾음",
                "non-JSON lines: whole pattern as text",
            ),
        ),
        (
            "{ ...",
            t(
                "잘렸거나 64KiB 넘는 JSON 줄은 필드 조건에 안 맞음",
                "a cut or oversized JSON line never matches a field",
            ),
        ),
    ];
    pairs(t("로그 필터 (&)", "Log filter (&)"), &rows)
}

/// The keys that are the same in every pane beside the files and every tool
/// window (docs/keys.md).
pub(crate) fn common_section() -> Section {
    let rows: [(&str, &str); 7] = [
        ("f, q", t("전체 화면, 닫기", "full screen, close")),
        ("Esc", t("한 단계 뒤로", "one step back")),
        (
            "r, /",
            t(
                "새로고침, 거르기 (로그: 찾기)",
                "refresh, filter (a log: search)",
            ),
        ),
        ("&", t("로그의 줄 거르기", "filter the lines of a log")),
        (
            "d, t, R",
            t(
                "삭제·종료 (물음), 켜고 끄기, 재시작",
                "delete or end (asks), on/off, restart",
            ),
        ),
        ("o, y", t("패널에서 보기, 복사", "show in the panel, copy")),
        ("< > =, [ ]", t("정렬, 탭", "sort, tabs")),
    ];
    pairs(t("패널·도구 창 공통", "Every pane and tool window"), &rows)
}

/// The plain keys for F keys where there is no leader menu (HDIR-266); the
/// jumps and the tree search have theirs in their own sections.
pub(crate) fn pane_section(leader: &Leader) -> Section {
    // the filter in the menu of a log inside a tool window
    let by_menu = leader
        .keys
        .first()
        .map(|lead| format!(", {lead} f"))
        .unwrap_or_default();
    let log = crate::tr!(
        "Docker·서비스: 로그 (f 크기, 필터 &{by_menu})",
        "Docker, services: log (f size; filter &{by_menu})"
    );
    let rows: [(&str, &str); 9] = [
        (
            "d",
            t(
                "플러그인 목록: 플러그인 제거 (확인)",
                "plugin list: remove; asks",
            ),
        ),
        ("Enter", log.as_str()),
        (
            "Enter",
            t(
                "모니터 네트워크: 주소 목록, 복사",
                "monitor, network: copy an address",
            ),
        ),
        (
            "u U d R",
            t(
                "패키지: 업그레이드·전부·삭제·색인 (확인)",
                "packages: upgrade, all, remove, index; asks",
            ),
        ),
        (
            "a A",
            t(
                "패키지: 의존성 보기, 취약점 검사",
                "packages: dependencies, audit",
            ),
        ),
        (
            "i I",
            t(
                "패키지: 검색, 결과에서 설치 (확인)",
                "packages: search, install; asks",
            ),
        ),
        (
            "y Y d c r",
            t(
                "실패 기록: 복사·전부·지움·비움·다시",
                "failure log: copy, all, del, clear, reread",
            ),
        ),
        (
            "o [ ] y Y d c r",
            t(
                "작업 저널: 가기·기간·복사·지움·비움·다시",
                "journal: go, period, copy, del, clear, reread",
            ),
        ),
        (
            "Tab, Space",
            t(
                "일괄 이름 변경의 정규식·대소문자 칸 (F5·F6)",
                "batch rename: regex and case boxes (F5, F6)",
            ),
        ),
    ];
    pairs(
        t("F키 대신 (창·양식)", "Instead of F keys (panes, forms)"),
        &rows,
    )
}

/// The update check (HDIR-268), for the help page.
pub(crate) fn update_section(leader: &Leader) -> Section {
    let way = match leader.path_text(Context::Panel, Action::Update) {
        Some(path) => crate::tr!("{path} 또는 명령 팔레트", "{path} or the palette"),
        None => t("명령 팔레트", "the command palette").to_string(),
    };
    let update = crate::tr!(
        "업데이트: {way}(명령을 보여 주고 묻습니다).",
        "Update: {way} (shows the command and asks)."
    );
    let again = match leader.path_text(Context::Panel, Action::Restart) {
        Some(path) => crate::tr!("{path} 또는 명령 팔레트", "{path} or the palette"),
        None => t("명령 팔레트", "the command palette").to_string(),
    };
    let restart = crate::tr!(
        "hdir 다시 시작: {again}(두 패널의 폴더 그대로).",
        "Restart hdir: {again} (both folders kept)."
    );
    let notes = [
        t(
            "시작할 때와 6시간마다 새 버전 번호만 https로 읽습니다(보내는 정보 없음).",
            "At start and every 6 hours the newest version number is read (https).",
        ),
        t(
            "새 버전이 있으면 창으로 알리고 화면에 ↑버전을 남깁니다.",
            "A newer one is told in a window and marked as ↑version.",
        ),
        update.as_str(),
        restart.as_str(),
        t(
            "끄기: config.toml [update] check = false, HDIR_NO_UPDATE_CHECK=1",
            "Off: config.toml [update] check = false, or HDIR_NO_UPDATE_CHECK=1",
        ),
    ];
    Section {
        title: t("업데이트", "Updates").to_string(),
        whole_by: None,
        rows: notes
            .iter()
            .map(|note| Row::Note(note.to_string()))
            .collect(),
    }
}

/// The fixed keys of the cleanup view (HDIR-255), for the help page.
pub(crate) fn cleanup_section(leader: &Leader) -> Section {
    let title = match leader.path_text(Context::Panel, Action::CleanDownloads) {
        Some(path) => crate::tr!(
            "다운로드 정리 ({path}, 명령 팔레트)",
            "Clean up Downloads ({path}, command palette)"
        ),
        None => t(
            "다운로드 정리 (명령 팔레트)",
            "Clean up Downloads (command palette)",
        )
        .to_string(),
    };
    let rows: [(&str, &str); 6] = [
        (
            "Space",
            t(
                "항목 선택 / 해제 (처음엔 아무것도 선택 안 됨)",
                "select / unselect an item (nothing is preselected)",
            ),
        ),
        (
            "a, Ctrl+A",
            t(
                "커서가 있는 묶음 전체 선택 / 해제",
                "select / clear the group under the cursor",
            ),
        ),
        (
            "F8, Delete",
            t(
                "선택 항목을 휴지통으로 (확인, 하나씩 다시 검사)",
                "trash the selection (asks, checks each again)",
            ),
        ),
        (
            "Ctrl+Z",
            t(
                "되돌리기 (macOS는 Finder 휴지통 열기)",
                "undo (macOS: opens the Finder trash)",
            ),
        ),
        (
            "Enter",
            t(
                "활성 패널에서 그 항목으로 (창 닫음)",
                "go to the item in the panel (leaves)",
            ),
        ),
        (
            "Esc, q",
            t(
                "Esc: 검사 중지·닫기 (옮기기는 계속)",
                "Esc: stop scan, close (move goes on)",
            ),
        ),
    ];
    pairs(&title, &rows)
}

/// The fixed keys of the folder-jump popup, for the help page; `keys` open it.
pub(crate) fn dir_jump_section(keys: Option<String>) -> Section {
    let rows: [(&str, &str); 6] = [
        (
            t("글자", "any letter"),
            t(
                "모든 글자가 검색어 (폴더 이름에 맞춤)",
                "the query, on the folder name",
            ),
        ),
        (
            "Enter",
            t(
                "활성 패널을 그 폴더로 (없으면 알리고 그대로)",
                "the active panel goes there (missing: reported)",
            ),
        ),
        (
            "↑ ↓ PageUp PageDown",
            t(
                "이동 (Ctrl+P/Ctrl+N: 위/아래)",
                "move (Ctrl+P / Ctrl+N: up / down)",
            ),
        ),
        (
            "F8, Tab 8",
            t(
                "hdir 기록에서 지움 (나머지는 그대로)",
                "forget from hdir's history (rest stays)",
            ),
        ),
        (
            "F H Z",
            t(
                "줄 앞 글자: 즐겨찾기 · hdir 기록 · zoxide",
                "row letters: favorite · hdir · zoxide",
            ),
        ),
        ("Esc", t("닫기 (패널은 그대로)", "close (the panel stays)")),
    ];
    pairs(&with_keys(t("폴더 점프", "Jump to folder"), keys), &rows)
}

/// The fixed keys of the file-jump popup, for the help page; `keys` open it.
/// The words are typed with the fuzzy syntax listed under the tree search.
pub(crate) fn jump_section(keys: Option<String>) -> Section {
    let rows: [(&str, &str); 6] = [
        (
            t("글자", "any letter"),
            t(
                "모든 글자가 검색어 (문법은 위와 같음)",
                "the query (syntax as above)",
            ),
        ),
        (
            "Enter",
            t(
                "그 폴더로 가서 커서를 둠 (폴더도 같음)",
                "go to its folder, cursor on it",
            ),
        ),
        (
            "F3, Shift+Tab",
            t("파일 보기 (Esc로 돌아옴)", "view (Esc comes back)"),
        ),
        (
            "↑ ↓ PageUp PageDown",
            t(
                "이동 (Ctrl+P/Ctrl+N: 위/아래)",
                "move (Ctrl+P / Ctrl+N: up / down)",
            ),
        ),
        (
            "Tab",
            t(
                ".gitignore 켜기·끄기 (다시 훑음)",
                ".gitignore on / off (reads again)",
            ),
        ),
        ("Esc", t("닫기 (패널은 그대로)", "close (the panel stays)")),
    ];
    pairs(&with_keys(t("파일 점프", "Jump to file"), keys), &rows)
}

/// The fixed keys of the tree's search line and the fuzzy query syntax, for
/// the help page.
pub(crate) fn tree_search_section() -> Section {
    let rows: [(&str, &str); 9] = [
        (
            "PageUp / PageDown",
            t(
                "일치 목록을 한 쪽씩 (트리 오른쪽 목록)",
                "matches by a page (list beside the tree)",
            ),
        ),
        (
            "Tab",
            t(
                "열린 폴더 / 전체 폴더 범위 전환",
                "opened folders / all folders",
            ),
        ),
        (
            "Ctrl+G, Shift+Tab",
            t(
                "퍼지 검색 켜기·끄기 (트리가 열린 동안 유지)",
                "fuzzy search on / off (kept per tree)",
            ),
        ),
        (
            "foo bar",
            t(
                "퍼지: 단어마다 흩어져 있어도 됨, 모두 맞아야 함",
                "fuzzy: letters may be apart; every word must match",
            ),
        ),
        (
            "'exact",
            t(
                "퍼지: 틈 없이 그대로 포함",
                "fuzzy: that text as it is, no gaps",
            ),
        ),
        (
            "^prefix  suffix$",
            t("퍼지: 경로의 처음 / 끝", "fuzzy: start / end of the path"),
        ),
        (
            "!not",
            t(
                "퍼지: 포함하면 제외 (이것만으로는 검색 안 됨)",
                "fuzzy: leaves out what has it (not a search alone)",
            ),
        ),
        (
            "a\\ b",
            t("퍼지: 공백 자체를 찾기", "fuzzy: a space itself"),
        ),
        (
            "hdsrc",
            t(
                "퍼지: 상위 경로도 맞춤 (hdir/src 찾기)",
                "fuzzy: the path counts too (finds hdir/src)",
            ),
        ),
    ];
    pairs(t("트리 검색줄 (/)", "Tree search line (/)"), &rows)
}

/// The `+` / `-` / Ctrl+F rule syntax, for the help page.
pub(crate) fn rule_section() -> Section {
    pairs(
        t(
            "선택 규칙 (+ / - / Ctrl+F)",
            "Selection rules (+ / - / Ctrl+F)",
        ),
        &rule_help_rows(),
    )
}

fn pairs(title: &str, rows: &[(&str, &str)]) -> Section {
    Section {
        title: title.to_string(),
        whole_by: None,
        rows: rows
            .iter()
            .map(|(key, text)| Row::Pair {
                key: key.to_string(),
                text: text.to_string(),
                off: false,
            })
            .collect(),
    }
}

fn rule_help_rows() -> [(&'static str, &'static str); 9] {
    [
        (
            "*.log >10M; *.tmp older:7d",
            t(
                "공백으로 이은 조건은 모두, ; 로 이은 항목은 하나만 맞으면 됨",
                "space joins conditions (all), ; joins terms (any)",
            ),
        ),
        (
            ">10M  >=1K  <500  <=2G  =0",
            t(
                "크기 (K M G T, 1024 단위, 폴더는 안 맞음)",
                "size (K M G T, binary; never folders)",
            ),
        ),
        (
            "newer:7d  older:2h",
            t("수정 시각 (m 분, h 시간, d 일, w 주)", "modified (m h d w)"),
        ),
        (
            "newer:2024-01-31",
            t(
                "그날 0시(로컬) 이후 / older: 이전",
                "on or after that local midnight / older: before",
            ),
        ),
        (
            "ext:rs,toml",
            t("확장자 (대소문자 무시)", "extensions (case-blind)"),
        ),
        (
            "kind:dir  kind:file",
            t(
                "폴더만 / 파일만 (조건만 쓰면 모든 이름)",
                "folders / files only (conditions alone mean every name)",
            ),
        ),
        ("docs/", t("끝에 / 이면 폴더", "a trailing / means folders")),
        (
            "\\>x  \\newer:x",
            t(
                "이름으로 쓰려면 앞에 \\ (>, <, =, newer:, older:, ext:, kind:로 시작할 때)",
                "a leading \\ makes a word a name (for >, <, =, newer:, older:, ext:, kind:)",
            ),
        ),
        (
            "Ctrl+F >1M",
            t(
                "빠른 필터도 같은 규칙 (입력 중 덜 쓴 조건은 거르지 않음)",
                "the quick filter takes the same rules (a half-typed one filters nothing)",
            ),
        ),
    ]
}

/// A row for every bound action of a context, in the keymap's order.
fn key_rows<'a>(
    km: &'a Keymap,
    ctx: Context,
    off: Off<'a>,
) -> impl Iterator<Item = (Action, Row)> + 'a {
    km.describe(ctx).into_iter().map(move |(key, action)| {
        let row = Row::Pair {
            key,
            text: action_label(action).to_string(),
            off: off(ctx, action),
        };
        (action, row)
    })
}

/// The bindings of just the given contexts.
pub(crate) fn keymap_sections(km: &Keymap, contexts: &[Context], off: Off) -> Vec<Section> {
    contexts
        .iter()
        .filter_map(|&ctx| {
            let rows: Vec<Row> = key_rows(km, ctx, off).map(|(_, row)| row).collect();
            (!rows.is_empty()).then(|| Section {
                title: context_label(ctx).to_string(),
                whole_by: None,
                rows,
            })
        })
        .collect()
}

/// Key settings page: config file location, preset, then all bindings.
pub fn key_settings_sections(
    config_path: Option<&Path>,
    file_exists: bool,
    preset: &str,
    km: &Keymap,
    leader: &Leader,
) -> Vec<Section> {
    let head = Section {
        title: String::new(),
        whole_by: None,
        rows: key_settings_head(config_path, file_exists, preset)
            .into_iter()
            .map(Row::Note)
            .collect(),
    };
    std::iter::once(head)
        .chain(help_sections_with(km, leader))
        .collect()
}

fn key_settings_head(config_path: Option<&Path>, file_exists: bool, preset: &str) -> Vec<String> {
    let mut out = Vec::new();
    match config_path {
        Some(p) if file_exists => {
            out.push(crate::tr!("설정 파일: {}", "Config file: {}", p.display()))
        }
        Some(p) => out.push(crate::tr!(
            "설정 파일: {} (파일 없음 - 기본값 사용)",
            "Config file: {} (not found - using defaults)",
            p.display()
        )),
        None => out.push(
            t(
                "설정 파일: (설정 디렉터리를 알 수 없음)",
                "Config file: (config directory unknown)",
            )
            .to_string(),
        ),
    }
    out.push(crate::tr!("키 프리셋: {preset}", "Key preset: {preset}"));
    out.push(
        t(
            "[keys.bind] 등으로 재정의하고 '설정 다시 읽기'로 적용",
            "Override with [keys.bind] etc., apply with 'Reload config'",
        )
        .to_string(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::KeysConfig;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn km(src: &str) -> Keymap {
        let cfg: KeysConfig = toml::from_str(src).unwrap();
        crate::keymap::build(&cfg).0
    }

    fn numbered(n: usize) -> TextScreen {
        TextScreen::new(
            "T",
            (0..n).map(|i| format!("line{i}")).collect(),
            "Esc 닫기".into(),
        )
    }

    fn draw(s: &mut TextScreen, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, s, &th())).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// The log filter's section is in the viewer's help too: it names no key
    /// the viewer does not have.
    #[test]
    fn the_viewers_log_filter_help_names_only_the_viewers_keys() {
        let km = Keymap::preset("mdir").unwrap();
        let has: Vec<String> = km
            .keys_for(Context::Viewer, Action::FollowFilter)
            .iter()
            .map(ToString::to_string)
            .collect();
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let title = crate::i18n::with_lang(lang, || log_filter_section().title);
            let named = title.split_once('(').expect("keys named").1;
            for key in named.trim_end_matches(')').split(", ") {
                assert!(has.iter().any(|k| k == key), "{lang:?} {key}: {has:?}");
            }
        }
    }

    #[test]
    fn the_system_monitor_has_a_label_in_both_languages() {
        use crate::i18n::{Lang, with_lang};
        assert_eq!(
            with_lang(Lang::Ko, || action_label(Action::SystemMonitor)),
            "시스템 모니터 (btop)"
        );
        assert_eq!(
            with_lang(Lang::En, || action_label(Action::SystemMonitor)),
            "System monitor (btop)"
        );
    }

    #[test]
    fn the_panel_keys_are_in_groups_and_none_is_lost() {
        let km = Keymap::preset("mdir").unwrap();
        let all = help_sections(&km);
        let groups: Vec<&Section> = all
            .iter()
            .filter(|s| {
                s.title
                    .starts_with(&format!("{} · ", context_label(Context::Panel)))
            })
            .collect();
        assert_eq!(
            groups.len(),
            7,
            "{:?}",
            groups.iter().map(|s| &s.title).collect::<Vec<_>>()
        );
        let rows: usize = groups.iter().map(|s| s.rows.len()).sum();
        assert_eq!(rows, km.describe(Context::Panel).len());
        let of = |action: Action| {
            let text = action_label(action);
            let has = |r: &Row| matches!(r, Row::Pair { text: t, .. } if t == text);
            groups.iter().position(|s| s.rows.iter().any(has))
        };
        assert_eq!(of(Action::Copy), Some(0));
        assert_eq!(of(Action::View), Some(0));
        assert_eq!(of(Action::CursorUp), Some(1));
        assert_eq!(of(Action::ToggleSelect), Some(2));
        assert_eq!(of(Action::ToggleMode), Some(2));
        assert_eq!(of(Action::FindFiles), Some(3));
        assert_eq!(of(Action::Monitor), Some(4));
        assert_eq!(of(Action::History), Some(5));
        assert_eq!(of(Action::Quit), Some(6));
    }

    /// The panel's groups of the help page.
    fn panel_groups(km: &Keymap) -> Vec<Section> {
        let prefix = format!("{} · ", context_label(Context::Panel));
        let mut all = help_sections(km);
        all.retain(|s| s.title.starts_with(&prefix));
        all
    }

    /// The group an action's row stands in, without the context part.
    fn group_of(groups: &[Section], action: Action) -> Option<&str> {
        let text = action_label(action);
        let has = |r: &Row| matches!(r, Row::Pair { text: t, .. } if t == text);
        groups
            .iter()
            .find(|s| s.rows.iter().any(has))
            .and_then(|s| s.title.split_once(" · "))
            .map(|(_, name)| name)
    }

    #[test]
    fn the_panel_groups_start_with_files() {
        let groups = panel_groups(&Keymap::preset("mdir").unwrap());
        let titles: Vec<&str> = groups.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "패널 · 파일 작업",
                "패널 · 이동",
                "패널 · 선택·화면",
                "패널 · 찾기·보기",
                "패널 · 도구",
                "패널 · 위치·원격",
                "패널 · 기타",
            ]
        );
    }

    #[test]
    fn aliases_and_update_are_tools_and_a_hotlist_key_is_a_place() {
        let map = km("[bind]\nupdate = [\"ctrl+y\"]\nhotlist1 = [\"ctrl+1\"]\n");
        let groups = panel_groups(&map);
        assert_eq!(group_of(&groups, Action::Aliases), Some("도구"));
        assert_eq!(group_of(&groups, Action::Update), Some("도구"));
        assert_eq!(group_of(&groups, Action::Hotlist1), Some("위치·원격"));
    }

    #[test]
    fn editing_the_config_file_is_a_tool() {
        let map = km("[bind]\nedit_config = [\"ctrl+2\"]\n");
        let groups = panel_groups(&map);
        assert_eq!(group_of(&groups, Action::EditConfig), Some("도구"));
    }

    #[test]
    fn the_vim_preset_is_grouped_without_losing_a_row() {
        let map = Keymap::preset("vim").unwrap();
        let rows: usize = panel_groups(&map).iter().map(|s| s.rows.len()).sum();
        assert_eq!(rows, map.describe(Context::Panel).len());
    }

    #[test]
    fn a_dim_row_stays_dim_in_its_group() {
        let map = Keymap::preset("mdir").unwrap();
        let off = |c: Context, a: Action| c == Context::Panel && a == Action::Copy;
        let all = help_sections_off(&map, &Leader::default(), &off);
        let dim: Vec<(&str, &str)> = all
            .iter()
            .flat_map(|s| s.rows.iter().map(move |r| (s, r)))
            .filter_map(|(s, r)| match r {
                Row::Pair {
                    text, off: true, ..
                } => Some((s.title.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(dim, [("패널 · 파일 작업", "복사")]);
    }

    #[test]
    fn a_group_name_does_not_bring_its_whole_group() {
        use crate::i18n::{Lang, with_lang};
        let ko: &[&str] = &["이동", "보기", "파일", "작업", "선택", "화면", "찾기"];
        let en: &[&str] = &["files", "view", "find"];
        for (lang, queries) in [(Lang::Ko, ko), (Lang::En, en)] {
            with_lang(lang, || {
                let groups = panel_groups(&Keymap::preset("mdir").unwrap());
                for q in queries {
                    let hit = |s: &str| !match_ranges(s, q).is_empty();
                    let own = |r: &&Row| matches!(r, Row::Pair { key, text, .. } if hit(key) || hit(text));
                    let want: Vec<&Row> = groups.iter().flat_map(|s| &s.rows).filter(own).collect();
                    let (found, matches) = help_table::filter(&groups, q);
                    let got: Vec<&Row> = found.iter().flat_map(|s| &s.rows).collect();
                    assert_eq!(got, want, "{q}");
                    assert_eq!(matches, want.len(), "{q}");
                }
            });
        }
        let groups = panel_groups(&Keymap::preset("mdir").unwrap());
        let (found, _) = help_table::filter(&groups, "이동");
        assert!(found.iter().flat_map(|s| &s.rows).any(
            |r| matches!(r, Row::Pair { key, text, .. } if key.starts_with("F6") && text == "이동")
        ));
    }

    #[test]
    fn the_context_name_still_brings_every_panel_group() {
        use crate::i18n::{Lang, with_lang};
        for (lang, q) in [(Lang::Ko, "패널"), (Lang::En, "panel")] {
            with_lang(lang, || {
                let map = Keymap::preset("mdir").unwrap();
                let (found, matches) = help_table::filter(&panel_groups(&map), q);
                assert_eq!(found, panel_groups(&map), "{q}");
                assert_eq!(matches, map.describe(Context::Panel).len(), "{q}");
            });
        }
    }

    #[test]
    fn render_shows_title_footer_and_first_lines() {
        let mut s = numbered(50);
        let rows = draw(&mut s, 40, 8);
        assert!(rows[0].contains(" T "), "{}", rows[0]);
        assert!(
            rows[7].contains("Esc 닫기") || rows[7].contains("Esc"),
            "{}",
            rows[7]
        );
        assert!(rows[1].contains("line0") && rows[6].contains("line5"));
        assert!(!rows.join("").contains("line6"));
    }

    #[test]
    fn scroll_keys_move_and_clamp() {
        let mut s = numbered(20);
        draw(&mut s, 40, 8); // 6 visible rows
        assert!(!s.apply(Action::CursorUp));
        assert_eq!(s.scroll, 0);
        s.apply(Action::CursorDown);
        assert_eq!(s.scroll, 1);
        s.apply(Action::PageDown);
        assert_eq!(s.scroll, 7);
        s.apply(Action::End);
        assert_eq!(s.scroll, 14);
        s.apply(Action::CursorDown);
        assert_eq!(s.scroll, 14, "clamped at the last page");
        s.apply(Action::PageUp);
        assert_eq!(s.scroll, 8);
        s.apply(Action::Home);
        assert_eq!(s.scroll, 0);
        let rows = draw(&mut s, 40, 8);
        assert!(rows[1].contains("line0"));
    }

    #[test]
    fn scrolled_render_shows_the_window() {
        let mut s = numbered(20);
        draw(&mut s, 40, 8);
        s.apply(Action::End);
        let rows = draw(&mut s, 40, 8);
        assert!(
            rows[1].contains("line14") && rows[6].contains("line19"),
            "{rows:?}"
        );
    }

    #[test]
    fn short_content_never_scrolls() {
        let mut s = numbered(3);
        draw(&mut s, 40, 10);
        s.apply(Action::End);
        s.apply(Action::PageDown);
        assert_eq!(s.scroll, 0);
    }

    #[test]
    fn quit_and_cancel_close() {
        let mut s = numbered(3);
        assert!(s.apply(Action::Quit));
        assert!(s.apply(Action::Cancel));
        assert!(!s.apply(Action::Help));
    }

    #[test]
    fn render_uses_theme_colors_and_survives_tiny_areas() {
        let mut s = numbered(3);
        let mut t = Terminal::new(TestBackend::new(40, 8)).unwrap();
        t.draw(|f| render(f, &mut s, &th())).unwrap();
        assert_eq!(t.backend().buffer()[(5, 3)].bg, th().bg);
        let mut t = Terminal::new(TestBackend::new(3, 2)).unwrap();
        t.draw(|f| render(f, &mut s, &th())).unwrap();
    }

    /// The help page as text, a line a row.
    fn help_lines(km: &Keymap) -> Vec<String> {
        help_table::to_lines(&help_sections(km))
    }

    fn lines_of(section: Section) -> Vec<String> {
        help_table::to_lines(&[section])
    }

    fn help_lines_for(km: &Keymap, contexts: &[Context]) -> Vec<String> {
        help_table::to_lines(&keymap_sections(km, contexts, &|_, _| false))
    }

    fn find<'a>(lines: &'a [String], needle: &str) -> Option<&'a String> {
        lines.iter().find(|l| l.contains(needle))
    }

    #[test]
    fn help_lists_default_bindings_with_labels() {
        let h = help_lines(&Keymap::preset("mdir").unwrap());
        assert_eq!(h[0], "[패널 · 파일 작업]");
        let copy = h.iter().find(|l| l.trim_end().ends_with("  복사")).unwrap();
        assert!(copy.contains("F5, Alt+5"), "{copy}");
        assert!(find(&h, "[휴지통]").is_some() && find(&h, "[대화상자]").is_some());
        assert!(find(&h, "Alt+F8").is_some());
    }

    #[test]
    fn the_help_explains_how_plain_lines_meet_a_field_filter_in_both_languages() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let h = crate::i18n::with_lang(lang, || {
                (
                    lines_of(log_filter_section()),
                    help_lines(&Keymap::preset("mdir").unwrap()),
                )
            });
            let (own, all) = h;
            let text = own.join("\n");
            assert!(text.contains("level!=debug"), "{lang:?}");
            assert!(
                text.contains("글자") || text.contains("as text"),
                "{lang:?}: {text}"
            );
            assert!(own.iter().all(|l| l.width() <= 78), "{lang:?}: {text}");
            assert!(all.join("\n").contains(&text), "{lang:?}");
        }
    }

    #[test]
    fn the_help_lists_the_jump_popup_keys_in_both_languages() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let h = crate::i18n::with_lang(lang, || help_lines(&Keymap::preset("mdir").unwrap()));
            let at = h
                .iter()
                .position(|l| l.starts_with("[파일 점프") || l.starts_with("[Jump to file"));
            let at = at.unwrap_or_else(|| panic!("{lang:?}: {h:?}"));
            assert!(h[at..].iter().any(|l| l.contains("Enter")));
            assert!(
                h[at..]
                    .iter()
                    .any(|l| l.contains("Tab") && l.contains(".gitignore"))
            );
            assert!(h[at..].iter().all(|l| l.width() <= 78), "{lang:?}");
            // and the opening key is in the panel's list
            assert!(h.iter().any(|l| l.contains("Ctrl+P, Alt+P")), "{lang:?}");
        }
    }

    #[test]
    fn the_tree_help_lists_expand_all_collapse_all_and_search() {
        for preset in ["mdir", "vim"] {
            let h = help_lines_for(&Keymap::preset(preset).unwrap(), &[Context::Tree]);
            let ko = find(&h, "하위 폴더 모두 펼치기").unwrap_or_else(|| panic!("{h:?}"));
            assert!(ko.contains('*'), "{ko}");
            let ko = find(&h, "하위 폴더 모두 접기").unwrap();
            assert!(ko.contains('_'), "{ko}");
            let ko = find(&h, "검색").unwrap();
            assert!(ko.contains("/, Ctrl+F"), "{ko}");
        }
        let en = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            help_lines_for(&km("[tree]\nexpand_all = [\"F4\"]\n"), &[Context::Tree])
        });
        let line = find(&en, "Expand all folders below").unwrap();
        assert!(line.contains("F4") && !line.contains('*'), "{line}");
    }

    #[test]
    fn fuzzy_the_help_explains_the_tree_search_keys_and_the_fuzzy_syntax() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let h = crate::i18n::with_lang(lang, || help_lines(&Keymap::preset("mdir").unwrap()));
            let at = h
                .iter()
                // (Ctrl+G is also the panel's go-to-path key: the fuzzy line)
                .position(|l| l.contains("Ctrl+G") && (l.contains("퍼지") || l.contains("fuzzy")))
                .unwrap_or_else(|| panic!("{lang:?}: {h:?}"));
            let start = h[..at].iter().rposition(|l| l.starts_with('[')).unwrap();
            for want in ["Tab", "'exact", "^prefix", "suffix$", "!not"] {
                assert!(find(&h, want).is_some(), "{lang:?} {want}");
            }
            for l in &h[start..] {
                assert!(UnicodeWidthStr::width(l.as_str()) <= 78, "{lang:?} {l}");
            }
        }
    }

    /// The table of the commands without a key: `(way, name)`.
    fn keyless(km: &Keymap, leader: &Leader) -> Vec<(String, String)> {
        let rows = keyless_section(km, leader, &|_, _| false).rows.into_iter();
        rows.map(|r| match r {
            Row::Pair { key, text, .. } => (key, text),
            Row::Note(n) => panic!("{n}"),
        })
        .collect()
    }

    #[test]
    fn the_help_lists_what_has_no_key_and_the_way_to_it() {
        let has = |rows: &[(String, String)], key: &str, text: &str| {
            assert!(
                rows.iter().any(|(k, t)| k == key && t == text),
                "{key} {text}: {rows:?}"
            );
        };
        let mdir = Keymap::preset("mdir").unwrap();
        let leader = Leader::default();
        let rows = keyless(&mdir, &leader);
        has(&rows, "\\ F", action_label(Action::FindComputer));
        has(&rows, "F9, \\ 9", "테마 선택 (메뉴에서)");
        assert!(rows.iter().all(|(k, _)| !k.is_empty()), "{rows:?}");
        let nine: Vec<_> = rows.iter().filter(|(_, t)| t.contains("번으로")).collect();
        assert_eq!(nine.len(), 1, "{nine:?}");
        assert!(nine[0].0.ends_with(" 1-9"), "{nine:?}");
        // without a leader key: the palette, and the menu by its key
        let none = Leader {
            keys: Vec::new(),
            ..Leader::default()
        };
        let rows = keyless(&mdir, &none);
        let docker = format!("{} (명령 팔레트에서)", action_label(Action::Docker));
        has(&rows, "Ctrl+E", &docker);
        has(&rows, "F9", "테마 선택 (메뉴에서)");
        // a key of one's own takes it from here
        let own = keyless(
            &km("[bind]\ndocker = [\"D\"]\nhotlist3 = [\"3\"]\n"),
            &leader,
        );
        let name = |a| own.iter().any(|(_, t)| t == action_label(a));
        assert!(!name(Action::Docker) && !name(Action::Hotlist3), "{own:?}");
        assert!(name(Action::Hotlist1) && name(Action::Hotlist9), "{own:?}");
        // the palette and the menu open each other
        let palette = keyless(&km("[bind]\ncommand_palette = []\n"), &none);
        let itself = format!("{} (메뉴에서)", action_label(Action::CommandPalette));
        has(&palette, "F9", &itself);
        has(&palette, "F9", &docker);
        let menu = keyless(&km("[bind]\nmenu = []\n"), &none);
        has(&menu, "Ctrl+E", "테마 선택 (메뉴에서)");
    }

    #[test]
    fn what_has_no_key_is_dim_where_it_does_nothing() {
        let km = Keymap::preset("mdir").unwrap();
        let off = |_, a| matches!(a, Action::Chmod | Action::Hotlist1);
        let rows = keyless_section(&km, &Leader::default(), &off).rows;
        let dim: Vec<&str> = (rows.iter())
            .filter_map(|r| match r {
                Row::Pair { text, off, .. } => off.then_some(text.as_str()),
                Row::Note(_) => None,
            })
            .collect();
        assert_eq!(dim, [action_label(Action::Chmod), "즐겨찾기 1~9번으로"]);
    }

    #[test]
    fn a_common_word_does_not_bring_every_command_without_a_key() {
        let km = Keymap::preset("mdir").unwrap();
        let all = [keyless_section(&km, &Leader::default(), &|_, _| false)];
        for word in ["단축키", "명령"] {
            let (found, n) = help_table::filter(&all, word);
            let rows = found.iter().flat_map(|s| &s.rows);
            assert!(n < 5, "{word}: {n}");
            for r in rows {
                assert!(matches!(r, Row::Pair { text, .. } if text.contains(word)));
            }
        }
    }

    /// With a key it stands in the panel's tables, without one here.
    #[test]
    fn the_help_names_every_command_of_the_palette() {
        use crate::palette::{ORDER, Offer, offer};
        for preset in ["mdir", "vim"] {
            let km = Keymap::preset(preset).unwrap();
            let bound = km.describe(Context::Panel);
            let rows = keyless(&km, &Leader::default());
            for &a in ORDER.iter().filter(|a| offer(**a) != Offer::No) {
                let here = rows.iter().any(|(_, t)| t == action_label(a));
                let keyed = bound.iter().any(|(_, b)| *b == a);
                let nine = a.hotlist_number().is_some();
                assert!(here != keyed || nine, "{preset}: {a:?}");
            }
        }
    }

    #[test]
    fn help_reflects_remaps() {
        let h = help_lines(&km("[bind]\ncopy = [\"c\"]\nview = []\n"));
        let copy = h.iter().find(|l| l.trim_end().ends_with("  복사")).unwrap();
        assert!(copy.contains('c') && !copy.contains("F5"), "{copy}");
        // the panel list only: the results page has its own F3 "보기"
        let panel = help_lines_for(
            &km("[bind]\ncopy = [\"c\"]\nview = []\n"),
            &[Context::Panel],
        );
        assert!(
            !panel.iter().any(|l| l.trim_end().ends_with("  보기")),
            "disabled action is not listed"
        );
    }

    /// The notes at the top of the key settings page, and the rest as text.
    fn key_settings(path: Option<&Path>, exists: bool, preset: &str) -> (Vec<Row>, Vec<String>) {
        let km = Keymap::preset("mdir").unwrap();
        let mut sections = key_settings_sections(path, exists, preset, &km, &Leader::default());
        let head = sections.remove(0).rows;
        (head, help_table::to_lines(&sections))
    }

    #[test]
    fn key_settings_show_path_preset_and_bindings() {
        let p = PathBuf::from("/home/u/.config/hdir/config.toml");
        let (head, rest) = key_settings(Some(&p), true, "mdir");
        assert_eq!(head[0], Row::Note(format!("설정 파일: {}", p.display())));
        assert_eq!(head[1], Row::Note("키 프리셋: mdir".into()));
        assert!(find(&rest, "F5, Alt+5").is_some());
        let (head, _) = key_settings(Some(&p), false, "vim");
        assert!(
            matches!(&head[0], Row::Note(n) if n.contains("파일 없음")),
            "{head:?}"
        );
        assert_eq!(head[1], Row::Note("키 프리셋: vim".into()));
        let (head, _) = key_settings(None, false, "mdir");
        assert!(matches!(&head[0], Row::Note(n) if n.contains("알 수 없음")));
    }

    // ---- help modal: search ----

    fn section(title: &str, rows: &[(&str, &str)]) -> Section {
        pairs(title, rows)
    }

    fn sample() -> Vec<Section> {
        vec![
            section("Panel", &[("F5, Alt+5", "복사"), ("Ctrl+G", "Go to path")]),
            section("Dialog", &[("Enter", "확인"), ("F7", "새 폴더")]),
        ]
    }

    fn help_screen() -> TextScreen {
        TextScreen::boxed("Help", sample())
    }

    /// A help box of `n` notes, `row00` on.
    fn rows_screen(n: usize) -> TextScreen {
        let notes = Section {
            title: String::new(),
            whole_by: None,
            rows: (0..n).map(|i| Row::Note(format!("row{i:02}"))).collect(),
        };
        TextScreen::boxed("h", vec![notes])
    }

    /// The help box after typing `query`.
    fn found(query: &str) -> TextScreen {
        let mut s = help_screen();
        query.chars().for_each(|c| s.type_char(c));
        s
    }

    #[test]
    fn filter_keeps_the_section_header_of_each_match() {
        let s = found("복사");
        assert_eq!(s.shown(), ["[Panel]", "  F5, Alt+5                 복사"]);
        assert_eq!(s.match_count(), Some(1));
    }

    #[test]
    fn filter_is_case_insensitive_and_matches_key_names() {
        for q in ["ctrl+g", "CTRL+G", "Ctrl+g"] {
            let s = found(q);
            assert_eq!(s.shown().len(), 2, "{q}");
            assert!(s.shown()[1].contains("Ctrl+G"));
        }
        let s = found("f7");
        assert_eq!(s.shown()[0], "[Dialog]");
        assert!(s.shown()[1].contains("F7"));
    }

    #[test]
    fn filter_separates_sections_with_a_blank_line() {
        let s = found("e");
        let shown = s.shown();
        let blank = shown.iter().position(String::is_empty).unwrap();
        assert_eq!(shown[blank + 1], "[Dialog]", "{shown:?}");
    }

    #[test]
    fn filter_with_no_match_is_empty_and_an_empty_query_keeps_everything() {
        let mut s = found("zzzz");
        assert!(s.shown().is_empty());
        assert_eq!(s.match_count(), Some(0));
        s.clear_query();
        assert_eq!(s.shown(), help_table::to_lines(&sample()));
        assert_eq!(s.match_count(), None);
    }

    #[test]
    fn a_matching_header_brings_its_whole_section() {
        let s = found("dialog");
        assert_eq!(s.shown().len(), 3, "{:?}", s.shown());
    }

    #[test]
    fn match_ranges_are_case_insensitive_byte_ranges() {
        assert_eq!(
            match_ranges("Ctrl+G go ctrl+g", "ctrl+g"),
            vec![(0, 6), (10, 16)]
        );
        assert_eq!(match_ranges("새 폴더 복사", "복사"), vec![(11, 17)]);
        assert!(match_ranges("abc", "").is_empty());
    }

    #[test]
    fn typing_filters_and_resets_the_scroll() {
        let mut s = help_screen();
        s.scroll = 3;
        s.type_char('7');
        assert_eq!(s.query, "7");
        assert_eq!(s.scroll, 0);
        assert_eq!(s.shown().len(), 2);
        s.backspace();
        assert_eq!(s.shown(), help_table::to_lines(&sample()));
        assert!(!s.clear_query());
        s.type_char('F');
        assert!(s.clear_query());
        assert_eq!(s.query, "");
    }

    #[test]
    fn scroll_is_clamped_after_filtering() {
        let mut s = rows_screen(30);
        draw_modal(&mut s, 60, 12);
        s.apply(Action::End);
        // 32 lines with the table's borders, 9 rows in the box
        assert_eq!(s.scroll, 23);
        s.type_char('2');
        s.type_char('7');
        assert_eq!(s.scroll, 0, "only row27 matches");
        s.apply(Action::End);
        assert_eq!(s.scroll, 0);
        assert_eq!(s.shown().len(), 1);
    }

    #[test]
    fn plain_screens_ignore_typing() {
        let lines = help_table::to_lines(&sample());
        let mut s = TextScreen::new("t", lines.clone(), String::new());
        s.type_char('x');
        assert_eq!(s.shown(), lines);
        assert!(!s.is_modal());
    }

    // ---- help modal: drawing ----

    use crate::i18n::{Lang, with_lang};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Paragraph;

    /// A full screen of `x` (the panels), then the help box over it.
    fn draw_modal(s: &mut TextScreen, w: u16, h: u16) -> Buffer {
        let theme = th();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let row = "x".repeat(w as usize);
            let bg = vec![row.as_str(); h as usize].join("\n");
            f.render_widget(Paragraph::new(bg), f.area());
            render_modal(f, s, &theme);
        })
        .unwrap();
        t.backend().buffer().clone()
    }

    /// The row's text; the cell after a wide character is skipped.
    fn row_text(buf: &Buffer, y: u16) -> String {
        let mut out = String::new();
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(UnicodeWidthStr::width(sym).max(1)).unwrap();
        }
        out
    }

    #[test]
    fn the_help_box_fits_a_huge_grid_without_overflow() {
        let r = help_rect(Rect::new(0, 0, 1000, 900));
        assert_eq!((r.width, r.height), (800, 765));
        let r = help_rect(Rect::new(0, 0, u16::MAX, u16::MAX));
        assert!(r.width > 50_000 && r.height > 50_000);
    }

    #[test]
    fn the_help_box_is_about_80_by_85_percent_and_fills_a_tiny_terminal() {
        let r = help_rect(Rect::new(0, 0, 100, 40));
        assert_eq!((r.width, r.height), (80, 34));
        assert_eq!((r.x, r.y), (10, 3));
        let tiny = Rect::new(0, 0, 30, 8);
        assert_eq!(help_rect(tiny), tiny);
        assert_eq!(help_rect(Rect::new(0, 0, 0, 0)), Rect::new(0, 0, 0, 0));
    }

    #[test]
    fn the_box_floats_over_the_panels_and_is_centred() {
        with_lang(Lang::En, || {
            let mut s = help_screen();
            let buf = draw_modal(&mut s, 100, 40);
            // outside the box the panels are still there
            assert_eq!(row_text(&buf, 0), "x".repeat(100));
            assert_eq!(row_text(&buf, 39), "x".repeat(100));
            assert!(row_text(&buf, 10).starts_with("xxxxxxxxxx"));
            assert!(row_text(&buf, 10).ends_with("xxxxxxxxxx"));
            // the border sits on the centred rect
            assert_eq!(buf[(10, 3)].symbol(), "┌");
            assert_eq!(buf[(89, 3)].symbol(), "┐");
            assert_eq!(buf[(10, 36)].symbol(), "└");
            assert_eq!(buf[(89, 36)].symbol(), "┘");
            assert!(row_text(&buf, 3).contains(" Help "));
            // the box is cleared: no panel text inside
            let inside: String = row_text(&buf, 20).chars().skip(11).take(78).collect();
            assert!(!inside.contains('x'), "{inside}");
            assert!(row_text(&buf, 4).contains("─ Panel ─"));
        });
    }

    #[test]
    fn the_box_shows_the_search_line_the_hint_and_the_count() {
        with_lang(Lang::En, || {
            let mut s = help_screen();
            let buf = draw_modal(&mut s, 100, 40);
            let hint = row_text(&buf, 36);
            assert!(hint.contains("type to search"), "{hint}");
            assert!(hint.contains("Esc"), "{hint}");
            s.type_char('f');
            s.type_char('7');
            let buf = draw_modal(&mut s, 100, 40);
            let title = row_text(&buf, 3);
            assert!(title.contains("Help · 1 match"), "{title}");
            assert!(!title.contains("1 matches"), "{title}");
            assert!(row_text(&buf, 35).contains("f7"), "{}", row_text(&buf, 35));
            assert!(row_text(&buf, 36).contains("Esc"), "{}", row_text(&buf, 36));
            assert!(row_text(&buf, 4).contains("─ Dialog ─"));
            assert!(!row_text(&buf, 4).contains("Panel"));
        });
    }

    #[test]
    fn the_matched_text_is_highlighted_even_after_wide_characters() {
        with_lang(Lang::Ko, || {
            let theme = th();
            let mut s = help_screen();
            for c in "복사".chars() {
                s.type_char(c);
            }
            let buf = draw_modal(&mut s, 100, 40);
            let y = 5;
            let line = row_text(&buf, y);
            assert!(line.contains("복사"), "{line}");
            let x = (0..100u16).find(|&x| buf[(x, y)].symbol() == "복").unwrap();
            assert_eq!(buf[(x, y)].bg, theme.cursor_bg);
            assert_eq!(buf[(x, y)].fg, theme.cursor_fg);
            // the rest of the row is plain
            assert_eq!(buf[(x - 2, y)].bg, theme.dialog_bg);
            assert_eq!(buf[(x + 5, y)].bg, theme.dialog_bg);
        });
    }

    fn layouts() -> usize {
        crate::help_table::LAYOUTS.with(std::cell::Cell::get)
    }

    #[test]
    fn a_page_is_laid_out_once_for_a_width_and_a_query() {
        let mut s = rows_screen(60);
        let start = layouts();
        for _ in 0..10 {
            draw_modal(&mut s, 100, 40);
            s.apply(Action::PageDown);
            s.shown();
        }
        assert_eq!(layouts() - start, 1);
        draw_modal(&mut s, 80, 40);
        draw_modal(&mut s, 80, 40);
        assert_eq!(layouts() - start, 2, "a new width");
        draw_modal(&mut s, 80, 30);
        assert_eq!(layouts() - start, 2, "only the height");
        s.type_char('4');
        draw_modal(&mut s, 80, 30);
        draw_modal(&mut s, 80, 30);
        assert_eq!(layouts() - start, 3, "typing");
    }

    #[test]
    fn scroll_keys_before_the_first_draw_land_right_after_it() {
        // 62 lines with the table's two borders, 31 rows in the box
        let at = |keys: &[Action]| {
            let mut s = rows_screen(60);
            for &k in keys {
                assert!(!s.apply(k));
            }
            draw_modal(&mut s, 100, 40);
            s.scroll
        };
        let mut drawn = rows_screen(60);
        draw_modal(&mut drawn, 100, 40);
        let page = drawn.rows;
        drawn.apply(Action::End);
        let end = drawn.scroll;
        assert!(end > page / 2);
        assert_eq!(at(&[Action::End]), end);
        assert_eq!(at(&[Action::PageDown]), page.min(end));
        assert_eq!(at(&[Action::End, Action::CursorUp]), end - 1);
        assert_eq!(at(&[Action::CursorDown, Action::CursorDown]), 2);
    }

    #[test]
    fn no_match_says_so() {
        for (lang, text) in [(Lang::Ko, "일치하는 항목 없음"), (Lang::En, "No matches")] {
            with_lang(lang, || {
                let mut s = help_screen();
                s.type_char('z');
                s.type_char('z');
                let buf = draw_modal(&mut s, 100, 40);
                assert!(row_text(&buf, 4).contains(text), "{}", row_text(&buf, 4));
            });
        }
    }

    #[test]
    fn the_box_scrolls_the_filtered_list_and_survives_tiny_areas() {
        let mut s = rows_screen(60);
        let buf = draw_modal(&mut s, 60, 20);
        // (under the table's top border)
        assert!(row_text(&buf, 3).contains("row00"));
        s.apply(Action::End);
        let buf = draw_modal(&mut s, 60, 20);
        // over the bottom border of the table
        assert!(
            row_text(&buf, 14).contains("row59"),
            "{}",
            row_text(&buf, 14)
        );
        for (w, h) in [(1, 1), (3, 2), (20, 3), (30, 8)] {
            draw_modal(&mut s, w, h);
        }
    }
}

#[cfg(test)]
mod en_tests {
    use super::*;
    use crate::help_table::KEY_COL;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    fn rows(s: &mut TextScreen, w: u16, h: u16) -> Vec<String> {
        let th = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, s, &th)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    fn help_lines(km: &Keymap) -> Vec<String> {
        help_table::to_lines(&help_sections(km))
    }

    #[test]
    fn english_help_screen_snapshot() {
        with_lang(Lang::En, || {
            let km = crate::keymap::build(&Default::default()).0;
            let mut s = TextScreen::new("Help", help_lines(&km), "Esc/q/F3/F10: close".into());
            let r = rows(&mut s, 50, 8);
            assert!(r[0].starts_with("┌ Help "), "{:?}", r[0]);
            assert_eq!(r[1].trim_matches(['│', ' ']), "[Panel · Files]");
            assert!(r[2].contains("View"), "{:?}", r[2]);
            assert!(r[7].contains("Esc/q/F3/F10: close"), "{:?}", r[7]);
        });
    }

    #[test]
    fn english_help_descriptions_start_in_one_column() {
        with_lang(Lang::En, || {
            let km = crate::keymap::build(&Default::default()).0;
            let lines = help_lines(&km);
            assert!(
                lines
                    .iter()
                    .all(|l| !l.chars().any(|c| ('가'..='힣').contains(&c)))
            );
            for l in lines.iter().filter(|l| l.starts_with("  ")) {
                // keys are padded to KEY_COL after the 2-space indent
                let desc_col = 2 + KEY_COL;
                assert!(UnicodeWidthStr::width(l.as_str()) > desc_col, "{l:?}");
            }
            assert!(lines.contains(&"[Dialog]".to_string()));
            assert!(lines.iter().any(|l| l.ends_with("Toggle hidden files")));
        });
    }

    #[test]
    fn every_rule_help_row_has_a_gap_before_its_description() {
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                for (syntax, what) in rule_help_rows() {
                    let line = help_table::pair_line(syntax, what);
                    let rest = line.strip_prefix(&format!("  {syntax}")).unwrap();
                    assert!(rest.starts_with(' '), "{line:?}");
                    assert!(rest.ends_with(what) && !rest.trim_start().is_empty());
                    // descriptions line up where the syntax is short enough
                    if UnicodeWidthStr::width(syntax) < KEY_COL {
                        assert_eq!(
                            UnicodeWidthStr::width(&line[..line.len() - what.len()]),
                            2 + KEY_COL
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn english_key_settings_header() {
        with_lang(Lang::En, || {
            let km = crate::keymap::build(&Default::default()).0;
            let head = key_settings_sections(None, false, "mdir", &km, &Leader::default())
                .remove(0)
                .rows;
            assert_eq!(
                head[..2],
                [
                    Row::Note("Config file: (config directory unknown)".into()),
                    Row::Note("Key preset: mdir".into()),
                ]
            );
        });
    }

    #[test]
    fn help_event_triggers_readme_viewer_and_browser() {
        let km = crate::keymap::build(&Default::default()).0;
        let mut s = TextScreen::boxed("도움말", help_sections(&km));
        s.page_kind = Page::Help;
        assert_eq!(
            s.help_event(&KeyEvent::from(KeyCode::F(2)), None),
            HelpOutcome::OpenReadmeViewer
        );
        assert_eq!(
            s.help_event(
                &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                None
            ),
            HelpOutcome::OpenReadmeViewer
        );
        assert_eq!(
            s.help_event(&KeyEvent::from(KeyCode::F(3)), None),
            HelpOutcome::OpenReadmeBrowser
        );
        assert_eq!(
            s.help_event(
                &KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                None
            ),
            HelpOutcome::OpenReadmeBrowser
        );
        // plain 'r' and 'o' still go to the search box
        assert_eq!(
            s.help_event(&KeyEvent::from(KeyCode::Char('r')), None),
            HelpOutcome::Stay
        );
        assert_eq!(
            s.help_event(&KeyEvent::from(KeyCode::Char('o')), None),
            HelpOutcome::Stay
        );
        assert_eq!(s.query, "ro");
    }

    #[test]
    fn help_modal_renders_readme_links_on_top_border_and_in_sections() {
        let km = crate::keymap::build(&Default::default()).0;
        let theme = crate::theme::builtin("mdir").unwrap();
        for (lang, web) in [(Lang::Ko, "[F3 웹]"), (Lang::En, "[F3 Web]")] {
            with_lang(lang, || {
                let mut s = TextScreen::boxed("Help", help_sections(&km));
                s.page_kind = Page::Help;
                assert!(
                    s.lines.iter().any(|l| l.contains(crate::README_URL)),
                    "help sections should mention README_URL"
                );
                let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
                t.draw(|f| render_modal(f, &mut s, &theme)).unwrap();
                let buf = t.backend().buffer();
                let rect = help_rect(Rect::new(0, 0, 100, 30));
                let mut top = String::new();
                let mut x = rect.x;
                while x < rect.right() {
                    let sym = buf[(x, rect.y)].symbol();
                    top.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                assert!(top.contains(" [F2 README] "), "{top:?}");
                assert!(top.contains(&format!(" {web} ")), "{top:?}");
                // narrow screen does not panic
                let mut tiny = Terminal::new(TestBackend::new(24, 12)).unwrap();
                tiny.draw(|f| render_modal(f, &mut s, &theme)).unwrap();
            });
        }
    }
}
