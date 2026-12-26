//! The commit form of the Git pane (HDIR-329 2b): a title, a text of several
//! lines, two buttons. Pure state and drawing; `app/git_write_glue.rs` opens
//! it and has the commit made.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::theme::Theme;

/// A title longer than this is cut in many lists of commits.
const TITLE: usize = 50;
/// A button is not pressed sooner than this after the key before (ms): what
/// is pasted (`…<Tab><Enter>`) comes as keys too, and is no decision.
pub const SETTLE_MS: u64 = 300;
/// The most of a title and a text together, in bytes.
pub const MOST: usize = 64 * 1024;

/// Text of several lines with a cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextBox {
    text: Vec<char>,
    cursor: usize,
    /// Columns it was drawn with last: up and down go by the rows as drawn.
    width: usize,
}

impl TextBox {
    pub fn new(text: &str) -> TextBox {
        let text: Vec<char> = text.chars().filter(|c| *c != '\r').collect();
        TextBox {
            cursor: text.len(),
            text,
            width: 60,
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    /// The rows on the screen, from and to: a long line takes several. The
    /// line break belongs to none.
    fn rows(&self) -> Vec<(usize, usize)> {
        let mut rows = Vec::new();
        let (mut from, mut used) = (0, 0);
        for (i, c) in self.text.iter().enumerate() {
            if *c == '\n' {
                rows.push((from, i));
                (from, used) = (i + 1, 0);
                continue;
            }
            let wide = c.width().unwrap_or(0);
            if used + wide > self.width.max(2) {
                rows.push((from, i));
                (from, used) = (i, 0);
            }
            used += wide;
        }
        rows.push((from, self.text.len()));
        rows
    }

    /// The row the cursor is on, among `rows`.
    fn row(&self, rows: &[(usize, usize)]) -> usize {
        rows.iter()
            .rposition(|(from, _)| *from <= self.cursor)
            .unwrap_or(0)
    }

    /// Columns from `from` to `to`.
    fn columns(&self, from: usize, to: usize) -> usize {
        let wide = |c: &char| c.width().unwrap_or(0);
        self.text[from..to].iter().map(wide).sum()
    }

    /// Move `by` rows, about in the same column; false: there is none.
    fn move_rows(&mut self, by: isize) -> bool {
        let rows = self.rows();
        let row = self.row(&rows);
        let Some(&(from, to)) = row.checked_add_signed(by).and_then(|to| rows.get(to)) else {
            return false;
        };
        let column = self.columns(rows[row].0, self.cursor);
        // (at the end of a row that goes on, the cursor is on the next one)
        let goes_on = to < self.text.len() && self.text[to] != '\n';
        let last = if goes_on { to.max(from + 1) - 1 } else { to };
        self.cursor = (from..=last)
            .take_while(|at| self.columns(from, *at) <= column)
            .last()
            .unwrap_or(from);
        true
    }

    fn key(&mut self, key: &KeyEvent) {
        let rows = self.rows();
        let (from, to) = rows[self.row(&rows)];
        let chord = KeyModifiers::CONTROL | KeyModifiers::ALT;
        match key.code {
            KeyCode::Enter => self.insert('\n'),
            KeyCode::Char(c) if !key.modifiers.intersects(chord) && !c.is_control() => {
                self.insert(c)
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.text.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.cursor = from,
            KeyCode::End => self.cursor = to,
            _ => {}
        }
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    Body,
    Commit,
    Editor,
    Cancel,
}

const FIELDS: [Field; 5] = [
    Field::Title,
    Field::Body,
    Field::Commit,
    Field::Editor,
    Field::Cancel,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    None,
    /// The form goes; what was typed is kept by the caller.
    Cancel,
    Commit,
    /// The text is to be written in the user's editor; the form stays.
    Editor,
}

/// What was typed, kept until it is committed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub title: String,
    pub body: String,
}

impl Draft {
    /// The message for git, without control characters: git keeps them, and
    /// `git log` would send them to a terminal.
    pub fn message(&self) -> String {
        let title: String = self.title.chars().filter(|c| !c.is_control()).collect();
        let shown = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
        let body: String = self.body.chars().filter(shown).collect();
        let (title, body) = (title.trim(), body.trim_end());
        // (blank lines before the text say nothing, spaces of its first line
        // may)
        let body = body.trim_start_matches('\n');
        if body.trim().is_empty() {
            format!("{title}\n")
        } else {
            format!("{title}\n\n{body}\n")
        }
    }

    /// What an editor saved: the first line that says something is the
    /// title. True: it was too long, and the end is gone.
    pub fn parse(text: &str) -> (Draft, bool) {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        // (a tab does not show in the form)
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = text.replace('\t', "    ");
        let text: String = (text.chars())
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        let mut lines = text.split_inclusive('\n');
        let title = lines.by_ref().find(|line| !line.trim().is_empty());
        let body: String = lines.collect();
        let mut draft = Draft {
            title: title.unwrap_or_default().trim().into(),
            body: body.trim_start_matches('\n').trim_end().into(),
        };
        // (as the form counts)
        let cut = shorten(&mut draft.title, MOST);
        let cut = shorten(&mut draft.body, MOST - draft.title.len()) || cut;
        (draft, cut)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitForm {
    title: String,
    cursor: usize,
    body: TextBox,
    field: Field,
    /// Where it goes: the branch, or that there is none.
    pub branch: String,
    pub files: usize,
    /// The hooks that will run.
    pub hooks: Vec<String>,
    /// `name <mail>`; `None`: git knows none.
    pub author: Option<String>,
    /// It gets a signature.
    pub signs: bool,
    /// The key for it that the repository, not the user, chose.
    pub key: Option<String>,
    /// There is a terminal for the user's editor, and for signing.
    pub editor: bool,
    /// Why it is not committed yet; stays until the text changes.
    pub error: Option<String>,
    /// When the last key came.
    last_ms: u64,
}

impl CommitForm {
    /// `now`: milliseconds on the clock that [`Self::key`] is told.
    pub fn new(draft: Draft, branch: String, files: usize, hooks: Vec<String>, now: u64) -> Self {
        CommitForm {
            cursor: draft.title.chars().count(),
            title: draft.title,
            body: TextBox::new(&draft.body),
            field: Field::Title,
            branch,
            files,
            hooks,
            author: None,
            signs: false,
            key: None,
            editor: false,
            error: None,
            last_ms: now,
        }
    }

    pub fn draft(&self) -> Draft {
        Draft {
            title: self.title.clone(),
            body: self.body.text(),
        }
    }

    pub fn field(&self) -> Field {
        self.field
    }

    fn step(&mut self, by: usize) {
        let at = FIELDS.iter().position(|f| *f == self.field);
        let mut at = (at.unwrap_or(0) + by) % FIELDS.len();
        if FIELDS[at] == Field::Editor && !self.editor {
            at = (at + by) % FIELDS.len();
        }
        self.field = FIELDS[at];
    }

    /// The next button, or the one before; around at the ends.
    fn next_button(&mut self, by: usize) {
        self.step(by);
        while matches!(self.field, Field::Title | Field::Body) {
            self.step(by);
        }
    }

    /// Take what the editor saved, or say why not.
    pub fn edited(&mut self, text: Result<Draft, String>, now: u64) {
        self.last_ms = now;
        self.error = text.map(|draft| self.set(draft)).err();
    }

    fn set(&mut self, draft: Draft) {
        self.cursor = draft.title.chars().count();
        self.title = draft.title;
        self.body = TextBox {
            width: self.body.width,
            ..TextBox::new(&draft.body)
        };
    }

    /// Say why not, on the field it is about.
    fn commit(&mut self) -> Event {
        if self.title.trim().is_empty() {
            self.field = Field::Title;
            self.error = Some(t("제목이 비어 있음", "The title is empty").into());
            return Event::None;
        }
        Event::Commit
    }

    pub fn key(&mut self, key: KeyEvent, now: u64) -> Event {
        // (a clock that went back is one that was changed)
        let settled = now < self.last_ms || now - self.last_ms >= SETTLE_MS;
        self.last_ms = now;
        let on_text = matches!(self.field, Field::Title | Field::Body);
        let more = match key.code {
            KeyCode::Char(c) => c.len_utf8(),
            KeyCode::Enter if self.field == Field::Body => 1,
            _ => 0,
        };
        if on_text && more > 0 {
            let text: usize = self.body.text.iter().map(|c| c.len_utf8()).sum();
            if self.title.len() + text + more > MOST {
                self.error = Some(
                    t(
                        "글은 64 KiB까지입니다",
                        "The message can have 64 KiB at the most",
                    )
                    .into(),
                );
                return Event::None;
            }
        }
        match (key.code, self.field) {
            (KeyCode::Esc, _) => return Event::Cancel,
            (KeyCode::Tab, _) => self.step(1),
            (KeyCode::BackTab, _) => self.step(FIELDS.len() - 1),
            (KeyCode::Enter | KeyCode::Down, Field::Title) => self.field = Field::Body,
            (KeyCode::Up, Field::Body) => {
                if !self.body.move_rows(-1) {
                    self.field = Field::Title;
                }
            }
            (KeyCode::Down, Field::Body) => {
                if !self.body.move_rows(1) {
                    self.field = Field::Commit;
                }
            }
            // (they do not show)
            (KeyCode::Char(c), Field::Title) if c.is_control() => {}
            (_, Field::Title) => {
                let was = self.title.clone();
                crate::dialog::input_key_with(&mut self.title, &mut self.cursor, key, true);
                if self.title != was {
                    self.error = None;
                }
            }
            (_, Field::Body) => self.body.key(&key),
            (KeyCode::Up, _) => self.field = Field::Body,
            (KeyCode::Right, _) => self.next_button(1),
            (KeyCode::Left, _) => self.next_button(FIELDS.len() - 1),
            (KeyCode::Enter, _) if !settled || key.kind == KeyEventKind::Repeat => {}
            (KeyCode::Enter, Field::Commit) => return self.commit(),
            (KeyCode::Enter, Field::Editor) => return Event::Editor,
            (KeyCode::Enter, Field::Cancel) => return Event::Cancel,
            _ => {}
        }
        Event::None
    }
}

const WIDTH: u16 = 76;
/// Rows of the text, where the screen has them.
const ROWS: usize = 12;

/// The spans of a line with the cursor on the cell `under`.
fn with_cursor(before: String, under: String, after: String, base: Style) -> Vec<Span<'static>> {
    vec![
        Span::raw(before),
        Span::styled(under, base.add_modifier(crate::dialog::CARET)),
        Span::raw(after),
    ]
}

pub fn render(frame: &mut Frame, form: &mut CommitForm, theme: &Theme) {
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let screen = frame.area();
    let width = screen.width.min(WIDTH);
    let inside = usize::from(width).saturating_sub(2);
    // ` │ text`, and a cell for the cursor behind the last character
    form.body.width = inside.saturating_sub(5).max(2);
    let info = if form.hooks.is_empty() {
        t("훅: 없음", "Hooks: none").to_string()
    } else {
        crate::tr!("훅: {}", "Hooks: {}", form.hooks.join(", "))
    };
    // (first: the names of the hooks can be long)
    let info = match (form.signs, form.editor) {
        (false, _) => info,
        (true, true) => crate::tr!(
            "서명: 터미널에서 · {info}",
            "Signed in the terminal · {info}"
        ),
        (true, false) => crate::tr!("서명: 켬 · {info}", "Signed · {info}"),
    };
    let author = match &form.author {
        Some(author) => crate::tr!("작성자: {author}", "Author: {author}"),
        None => t(
            "작성자: 없음 (git config user.name, user.email)",
            "Author: not set (git config user.name, user.email)",
        )
        .into(),
    };
    // each has its own rows: none of them pushes another out
    let room = inside.saturating_sub(2);
    let mut notes: Vec<String> = Vec::new();
    let alone = match form.signs && !form.editor {
        true => t(
            "암호를 물을 터미널이 없음: agent나 암호 창을 쓰거나 터미널에서 커밋하세요",
            "No terminal to ask for a passphrase: use an agent or a pin window, or commit in a terminal",
        ),
        false => "",
    };
    // (who chose it is not cut away)
    let key = form.key.as_ref().map(|key| {
        let (label, whose) = (t("열쇠: ", "Key: "), t(" (저장소 설정)", " (repository)"));
        let room = room.saturating_sub(label.width() + whose.width());
        format!("{label}{}{whose}", crate::dialog::middle(key, room))
    });
    for (text, most) in [
        (form.error.as_deref().unwrap_or_default(), 3),
        (alone, 3),
        (&author, 1),
        (key.as_deref().unwrap_or_default(), 1),
        (&info, 2),
    ] {
        if text.is_empty() {
            continue;
        }
        if most == 1 {
            // (its start is the name)
            notes.push(crate::ui::fit_width(&sanitize(text), room));
        } else {
            let mut lines = crate::dialog::wrap_line(&sanitize(text), room);
            if lines.len() > most {
                // (the cut is seen)
                let last = lines[most - 1..].concat();
                lines.truncate(most - 1);
                lines.push(crate::ui::fit_width(&last, room));
            }
            notes.extend(lines);
        }
    }
    // the frame, the title, the word above the text, the buttons
    let taken = 5 + notes.len();
    let room = usize::from(screen.height).saturating_sub(taken);
    let rows = room.clamp(1, ROWS);
    let area = crate::dialog::centered(screen, width, (taken + rows) as u16);
    crate::dialog::clear(frame, area);

    let frame_style = crate::dialog::frame_style(theme);
    let edge = |text: &str| {
        let text = crate::ui::tail_width(&format!(" {text} "), inside);
        Span::styled(text, frame_style)
    };
    let files = form.files;
    let head = crate::tr!(
        "커밋 · 파일 {files}개 · {}",
        "Commit · {files} files · {}",
        sanitize(&form.branch)
    );
    let head = crate::dialog::middle(&head, inside.saturating_sub(2));
    let hint = t(
        "Tab 다음 칸 · Enter 줄바꿈/버튼 · Esc 닫기(글은 남음)",
        "Tab next · Enter new line/button · Esc close (text kept)",
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(frame_style)
        .title(edge(&head))
        .title_bottom(edge(hint))
        .style(base);

    let mark = |field: Field| if form.field == field { ">" } else { " " };
    let label = t("제목", "Title");
    let count = form.title.width();
    let count = format!(" {count}/{TITLE}");
    let room = inside.saturating_sub(label.width() + count.len() + 4);
    let mut spans = vec![Span::raw(format!("{}{label} ", mark(Field::Title)))];
    if form.field == Field::Title {
        let (before, under, after) = crate::server_form::window(&form.title, form.cursor, room);
        let used = before.width() + under.width() + after.width();
        spans.extend(with_cursor(before, under, after, base));
        spans.push(Span::raw(" ".repeat(room.saturating_sub(used))));
    } else {
        let text = crate::ui::tail_width(&form.title, room);
        let pad = " ".repeat(room.saturating_sub(text.width()));
        spans.push(Span::raw(text + &pad));
    }
    let long = form.title.width() > TITLE;
    let style = if long { frame_style } else { base };
    spans.push(Span::styled(count, style));
    let mut lines = vec![
        Line::from(spans),
        Line::from(format!("{}{}", mark(Field::Body), t("본문", "Text"))),
    ];

    let all = form.body.rows();
    let at = form.body.row(&all);
    let first = (at + 1).saturating_sub(rows);
    for i in first..first + rows {
        let mut spans = vec![Span::raw(" │ ")];
        if let Some(&(from, to)) = all.get(i) {
            let part = |a: usize, b: usize| form.body.text[a..b].iter().collect::<String>();
            if i == at && form.field == Field::Body {
                let cursor = form.body.cursor;
                let next = (cursor + 1).min(to).max(cursor);
                let under = part(cursor, next);
                let under = if under.is_empty() { " ".into() } else { under };
                spans.extend(with_cursor(part(from, cursor), under, part(next, to), base));
            } else {
                spans.push(Span::raw(part(from, to)));
            }
        }
        lines.push(Line::from(spans));
    }
    lines.extend(notes.into_iter().map(|n| Line::from(format!(" {n}"))));
    let button = |field: Field, text: &str| {
        let on = form.field == field;
        let style = if on {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        };
        Span::styled(format!("[ {text} ]"), style)
    };
    let gap = || Span::raw(if inside < 40 { " " } else { "  " });
    let mut buttons = vec![gap(), button(Field::Commit, t("커밋", "Commit"))];
    if form.editor {
        buttons.extend([gap(), button(Field::Editor, t("편집기로", "Editor"))]);
    }
    buttons.extend([gap(), button(Field::Cancel, t("취소", "Cancel"))]);
    lines.push(Line::from(buttons));
    // a screen too low for all keeps what the keys go to
    let shown = usize::from(area.height).saturating_sub(2).max(1);
    let on = match form.field {
        Field::Title => 0,
        Field::Body => 2 + at - first,
        _ => lines.len() - 1,
    };
    let skip = (on + 1).saturating_sub(shown);
    let text = Paragraph::new(lines)
        .block(block)
        .style(base)
        .scroll((skip as u16, 0));
    frame.render_widget(text, area);
}

/// Cut `text` to `most` bytes; true if there was more.
fn shorten(text: &mut String, most: usize) -> bool {
    let long = text.len() > most;
    if long {
        let end = (0..=most).rev().find(|at| text.is_char_boundary(*at));
        text.truncate(end.unwrap_or(0));
    }
    long
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> CommitForm {
        CommitForm::new(Draft::default(), "main".into(), 3, Vec::new(), 0)
    }

    /// Each key a second after the other.
    fn press(f: &mut CommitForm, code: KeyCode) -> Event {
        let now = f.last_ms + 1000;
        f.key(KeyEvent::new(code, KeyModifiers::NONE), now)
    }

    fn typed(f: &mut CommitForm, text: &str) {
        for c in text.chars() {
            match c {
                '\n' => press(f, KeyCode::Enter),
                c => press(f, KeyCode::Char(c)),
            };
        }
    }

    #[test]
    fn a_title_and_lines_of_text_make_the_message() {
        let mut f = form();
        typed(&mut f, "제목 하나\n첫 줄\n\n# 셋째");
        assert_eq!(f.field(), Field::Body);
        press(&mut f, KeyCode::Tab);
        assert_eq!(press(&mut f, KeyCode::Enter), Event::Commit);
        assert_eq!(f.draft().message(), "제목 하나\n\n첫 줄\n\n# 셋째\n");
        let only = Draft {
            title: " a ".into(),
            body: " \n\n".into(),
        };
        assert_eq!(only.message(), "a\n");
        let indented = Draft {
            title: "a".into(),
            body: "\n    code\n\n".into(),
        };
        assert_eq!(indented.message(), "a\n\n    code\n");
    }

    #[test]
    fn without_a_title_nothing_is_committed_and_the_cursor_goes_there() {
        let mut f = form();
        typed(&mut f, " \ntext");
        press(&mut f, KeyCode::Tab);
        assert_eq!(press(&mut f, KeyCode::Enter), Event::None);
        assert!(f.error.is_some() && f.field() == Field::Title);
        typed(&mut f, "x");
        assert!(f.error.is_none());
    }

    /// What is pasted comes as keys, and Enter that is held repeats.
    #[test]
    fn keys_that_come_at_once_press_no_button() {
        let mut f = form();
        for code in [
            KeyCode::Char('a'),
            KeyCode::Tab,
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Enter,
        ] {
            assert_eq!(f.key(code.into(), 5000), Event::None);
        }
        assert_eq!(f.field(), Field::Commit);
        let held = |f: &mut CommitForm, now| f.key(KeyCode::Enter.into(), now);
        assert_eq!(held(&mut f, 5000 + SETTLE_MS - 1), Event::None);
        assert_eq!(held(&mut f, 5000 + 2 * SETTLE_MS - 2), Event::None);
        assert_eq!(held(&mut f, 5000 + 3 * SETTLE_MS), Event::Commit);
    }

    #[test]
    fn control_characters_get_into_neither_the_fields_nor_the_message() {
        let odd = ['\x07', '\x1b', '\0', '\u{9b}'];
        let mut f = form();
        for field in [Field::Title, Field::Body] {
            f.field = field;
            for c in odd.into_iter().chain(['a']) {
                press(&mut f, KeyCode::Char(c));
            }
        }
        let draft = f.draft();
        assert_eq!((&*draft.title, &*draft.body), ("a", "a"));
        // nor from a draft that has them all the same
        let odd: String = odd.iter().collect();
        let draft = Draft {
            title: format!("a{odd}b"),
            body: format!("c{odd}\n\td"),
        };
        assert_eq!(draft.message(), "ab\n\nc\n\td\n");
    }

    #[test]
    fn the_editor_has_a_button_where_there_is_a_terminal() {
        let mut f = form();
        assert!(!drawn(&mut f, 80, 24).contains("편집기로"));
        f.field = Field::Commit;
        for want in [Field::Cancel, Field::Commit] {
            press(&mut f, KeyCode::Right);
            assert_eq!(f.field(), want);
        }
        f.editor = true;
        for want in [Field::Editor, Field::Cancel, Field::Commit] {
            press(&mut f, KeyCode::Right);
            assert_eq!(f.field(), want);
        }
        for want in [Field::Cancel, Field::Editor] {
            press(&mut f, KeyCode::Left);
            assert_eq!(f.field(), want);
        }
        // not at once, as the others
        assert_eq!(f.key(KeyCode::Enter.into(), f.last_ms + 1), Event::None);
        assert_eq!(press(&mut f, KeyCode::Enter), Event::Editor);
    }

    #[test]
    fn what_an_editor_saved_is_a_title_and_a_text() {
        let draft = |title: &str, body: &str| Draft {
            title: title.into(),
            body: body.into(),
        };
        // there and back
        for d in [
            draft("제목", ""),
            draft("a", "    code\n\n# not a comment"),
            draft("# a", "b"),
        ] {
            assert_eq!(Draft::parse(&d.message()), (d, false));
        }
        for (text, want) in [
            ("", draft("", "")),
            ("\n \n t \nb\n\n", draft("t", "b")),
            ("\u{feff}t\r\n\r\nb\r\nc\r\n", draft("t", "b\nc")),
            ("t\n\n\tb\x1b[31m\0", draft("t", "    b[31m")),
        ] {
            assert_eq!(Draft::parse(text), (want, false), "{text:?}");
        }
        let full = draft("t", &"x".repeat(MOST - 1));
        assert_eq!(Draft::parse(&full.message()), (full, false));
        let (long, cut) = Draft::parse(&format!("t\n\n{}", "가".repeat(MOST)));
        assert!(cut && long.body.len() <= MOST && long.body.ends_with('가'));
    }

    #[test]
    fn what_the_editor_gives_is_in_the_form_and_an_error_changes_nothing() {
        let mut f = form();
        typed(&mut f, "old\ntext");
        f.edited(Err("why".into()), 9000);
        assert_eq!(f.error.as_deref(), Some("why"));
        assert_eq!(f.draft().title, "old");
        let new = Draft::parse("new\n\nlines").0;
        f.edited(Ok(new.clone()), 9000);
        assert_eq!((f.draft(), &f.error), (new, &None));
        press(&mut f, KeyCode::Char('!'));
        assert_eq!(f.draft().body, "lines!");
    }

    #[test]
    fn a_text_that_is_too_long_takes_no_more() {
        let draft = Draft {
            title: "제목".into(),
            body: "x".repeat(MOST - "제목".len() - 2),
        };
        let mut f = CommitForm::new(draft, "main".into(), 1, Vec::new(), 0);
        f.field = Field::Body;
        // (three bytes, then two of one)
        press(&mut f, KeyCode::Char('가'));
        assert!(f.error.take().is_some());
        press(&mut f, KeyCode::Char('a'));
        press(&mut f, KeyCode::Enter);
        assert!(f.error.is_none());
        let full = f.draft();
        assert_eq!(full.title.len() + full.body.len(), MOST);
        for field in [Field::Title, Field::Body] {
            f.field = field;
            press(&mut f, KeyCode::Char('a'));
            assert!(f.error.take().is_some() && f.draft() == full);
        }
        // what takes out goes on working
        press(&mut f, KeyCode::Backspace);
        assert_ne!(f.draft(), full);
    }

    #[test]
    fn an_enter_that_repeats_presses_no_button() {
        let mut form = form();
        form.title = "t".into();
        form.field = Field::Commit;
        let mut enter = KeyEvent::from(KeyCode::Enter);
        enter.kind = KeyEventKind::Repeat;
        assert_eq!(form.key(enter, 1_000_000), Event::None);
        enter.kind = KeyEventKind::Press;
        assert_eq!(form.key(enter, 2_000_000), Event::Commit);
    }

    #[test]
    fn escape_and_cancel_keep_what_was_typed() {
        let mut f = form();
        typed(&mut f, "a\nb");
        assert_eq!(press(&mut f, KeyCode::Esc), Event::Cancel);
        let draft = f.draft();
        let mut again = CommitForm::new(draft.clone(), "main".into(), 1, Vec::new(), 0);
        assert_eq!(again.draft(), draft);
        press(&mut again, KeyCode::BackTab);
        assert_eq!(again.field(), Field::Cancel);
        assert_eq!(press(&mut again, KeyCode::Enter), Event::Cancel);
    }

    #[test]
    fn up_and_down_go_by_the_rows_as_drawn_and_leave_at_the_ends() {
        let mut f = form();
        typed(&mut f, "t\nabcdefgh\nxy");
        f.body.width = 5;
        assert_eq!(f.body.rows(), [(0, 5), (5, 8), (9, 11)]);
        press(&mut f, KeyCode::Up);
        assert_eq!(f.body.cursor, 7);
        press(&mut f, KeyCode::Up);
        assert_eq!(f.body.cursor, 2);
        // the end of a row that goes on is the start of the next one
        press(&mut f, KeyCode::End);
        assert_eq!(f.body.cursor, 5);
        press(&mut f, KeyCode::End);
        press(&mut f, KeyCode::Up);
        assert_eq!(f.body.cursor, 3);
        press(&mut f, KeyCode::Up);
        assert_eq!(f.field(), Field::Title);
        for _ in 0..4 {
            press(&mut f, KeyCode::Down);
        }
        assert_eq!(f.field(), Field::Commit);
        press(&mut f, KeyCode::Up);
        assert_eq!(f.field(), Field::Body);
    }

    #[test]
    fn text_is_taken_out_and_put_in_where_the_cursor_is() {
        let mut b = TextBox::new("한글\r\n끝");
        assert_eq!(b.text(), "한글\n끝");
        let mut key = |code: KeyCode| {
            b.key(&code.into());
            b.text()
        };
        key(KeyCode::Home);
        assert_eq!(key(KeyCode::Backspace), "한글끝");
        assert_eq!(key(KeyCode::Delete), "한글");
        assert_eq!(key(KeyCode::Delete), "한글");
        key(KeyCode::Left);
        assert_eq!(key(KeyCode::Enter), "한\n글");
        key(KeyCode::Right);
        assert_eq!(key(KeyCode::Char('!')), "한\n글!");
        // a chord is no text
        b.key(&KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(b.text(), "한\n글!");
    }

    fn drawn(f: &mut CommitForm, w: u16, h: u16) -> String {
        drawn_in(crate::i18n::Lang::Ko, f, w, h)
    }

    fn drawn_in(lang: crate::i18n::Lang, f: &mut CommitForm, w: u16, h: u16) -> String {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        crate::i18n::with_lang(lang, || {
            t.draw(|frame| render(frame, f, &theme)).unwrap();
        });
        let buf = t.backend().buffer();
        let mut out = String::new();
        for y in 0..h {
            let mut x = 0;
            while x < w {
                let s = buf[(x, y)].symbol();
                out.push_str(s);
                x += if s.width() > 1 { 2 } else { 1 };
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn it_shows_where_to_what_and_which_hooks_at_every_size() {
        let mut f = form();
        f.hooks = vec!["pre-commit".into(), "commit-msg".into()];
        f.author = Some(format!("홍길동 <{}@t>", "long".repeat(20)));
        f.editor = true;
        f.signs = true;
        typed(&mut f, "제목\n본문의 글");
        f.error = Some("까닭".repeat(60));
        for (w, h) in [(120, 30), (80, 24), (60, 18), (40, 14)] {
            let shown = drawn(&mut f, w, h);
            for want in [
                "커밋 · 파일 3개 · main",
                "제목",
                "4/50",
                "본문의 글",
                "작성자: 홍길동",
                "까닭",
                "서명: 터미널에서",
                "pre-commit",
                "[ 커밋 ]",
                "[ 편집기로 ]",
                "[ 취소 ]",
            ] {
                assert!(shown.contains(want), "{w}x{h} {want}\n{shown}");
            }
            let shown = drawn_in(crate::i18n::Lang::En, &mut f, w, h);
            for want in [
                "Commit · 3 files · main",
                "Title",
                "본문의 글",
                "Author: 홍길동",
                "까닭",
                "Signed in the terminal",
                "pre-commit",
                "[ Commit ]",
                "[ Editor ]",
                "[ Cancel ]",
            ] {
                assert!(shown.contains(want), "{w}x{h} {want}\n{shown}");
            }
        }
        f.error = None;
        assert!(!drawn(&mut f, 80, 24).contains("agent"));
        // the window: who signs there cannot be asked
        f.editor = false;
        for (w, h) in [(120, 30), (80, 24), (60, 18), (40, 14)] {
            let shown = drawn(&mut f, w, h);
            for want in ["agent", "커밋하세요", "서명: 켬", "본문의 글", "[ 취소 ]"] {
                assert!(shown.contains(want), "{w}x{h} {want}\n{shown}");
            }
            let shown = drawn_in(crate::i18n::Lang::En, &mut f, w, h);
            for want in ["passphrase", "agent", "Signed", "[ Cancel ]"] {
                assert!(shown.contains(want), "{w}x{h} {want}\n{shown}");
            }
        }
        f.editor = true;
        assert!(!drawn(&mut f, 80, 24).contains("열쇠"));
        f.key = Some(format!("~/{}/work_key", "folder".repeat(20)));
        for (w, h) in [(120, 30), (80, 24), (60, 18), (40, 14)] {
            let shown = drawn(&mut f, w, h);
            let line = shown.lines().find(|l| l.contains("열쇠: ~/")).unwrap();
            assert!(line.contains("work_key (저장소 설정)"), "{w}x{h}\n{shown}");
            assert!(shown.contains("[ 커밋 ]") && shown.contains("본문의 글"));
            let shown = drawn_in(crate::i18n::Lang::En, &mut f, w, h);
            let line = shown.lines().find(|l| l.contains("Key: ~/")).unwrap();
            assert!(line.contains("work_key (repository)"), "{w}x{h}\n{shown}");
        }
        f.hooks = vec!["pre-commit".into(); 9];
        let shown = drawn(&mut f, 40, 14);
        let hooks = shown.lines().rfind(|line| line.contains("pre-commit"));
        assert!(hooks.unwrap().contains('…'), "{shown}");
        for (w, h) in [(1, 1), (10, 3), (20, 6)] {
            drawn(&mut f, w, h);
        }
    }

    #[test]
    fn a_long_text_keeps_the_row_of_the_cursor_on_the_screen() {
        let mut f = form();
        let text: String = (1..=40).map(|i| format!("\nrow {i}.")).collect();
        typed(&mut f, &format!("t{text}"));
        for (w, h) in [(80, 24), (40, 8), (80, 5)] {
            let shown = drawn(&mut f, w, h);
            assert!(shown.contains("row 40."), "{w}x{h}\n{shown}");
        }
        for _ in 0..39 {
            press(&mut f, KeyCode::Up);
        }
        let shown = drawn(&mut f, 80, 24);
        assert!(
            shown.contains("row 1.") && !shown.contains("row 40."),
            "{shown}"
        );
    }
}
