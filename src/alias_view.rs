//! The alias manager popup (Alt+A): its state, keys and drawing. No IO: the
//! caller saves after `Event::Changed`, asks before `Event::Delete` and opens
//! the command line for `Event::Cmdline`.
//!
//! The popup is a table of the aliases. Add and edit open a form over it with
//! two fields (name and command); a wrong entry stays in the form with what
//! was typed.

use crate::spots;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;

use crate::aliases::{AliasStore, is_hdir_only, validate_cmd, validate_name};
use crate::keymap::{Action, Context, Keymap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Cmd,
}

/// The add / edit form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    /// The row being edited; `None` for a new alias.
    pub row: Option<usize>,
    pub name: String,
    pub name_cursor: usize,
    pub cmd: String,
    pub cmd_cursor: usize,
    pub field: Field,
    /// Why the last Enter did not save; stays until the text changes.
    pub error: Option<String>,
}

impl Form {
    fn new(row: Option<usize>, name: &str, cmd: &str) -> Self {
        Form {
            row,
            name: name.to_string(),
            name_cursor: name.chars().count(),
            cmd: cmd.to_string(),
            cmd_cursor: cmd.chars().count(),
            // a new alias starts with its name; an edit with its command
            field: if row.is_some() {
                Field::Cmd
            } else {
                Field::Name
            },
            error: None,
        }
    }

    fn other(&mut self) {
        self.field = match self.field {
            Field::Name => Field::Cmd,
            Field::Cmd => Field::Name,
        };
    }
}

/// What the app has to do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    None,
    Close,
    /// The list changed (added, edited, moved): save it.
    Changed,
    /// Delete was asked for row `n`: the app asks first.
    Delete(usize),
    /// Close the popup and open the command line with this text typed.
    Cmdline(String),
}

#[derive(Debug, Clone)]
pub struct AliasView {
    pub cursor: usize,
    pub(crate) table: TableState,
    pub form: Option<Form>,
}

impl AliasView {
    pub fn open(cursor: usize) -> Self {
        AliasView {
            cursor,
            table: TableState::default(),
            form: None,
        }
    }

    /// Keep the cursor on a row after the list changed under it.
    pub fn clamp(&mut self, len: usize) {
        self.cursor = self.cursor.min(len.saturating_sub(1));
    }

    fn go(&mut self, to: usize, len: usize) {
        self.cursor = to.min(len.saturating_sub(1));
    }

    pub fn key(
        &mut self,
        key: KeyEvent,
        store: &mut AliasStore,
        keymap: &Keymap,
        page: usize,
    ) -> Event {
        if self.form.is_some() {
            return self.form_key(key, store);
        }
        let len = store.entries().len();
        self.clamp(len);
        if keymap.lookup(Context::Panel, &key) == Some(Action::Aliases) {
            return Event::Close;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::PageUp if plain => self.go(self.cursor.saturating_sub(page.max(1)), len),
            KeyCode::PageDown if plain => self.go(self.cursor + page.max(1), len),
            _ => {}
        }
        match keymap.lookup(Context::Menu, &key) {
            Some(action) => self.act(action, store),
            None => Event::None,
        }
    }

    /// A menu-context action on the list (not the form).
    pub fn act(&mut self, action: Action, store: &mut AliasStore) -> Event {
        let len = store.entries().len();
        self.clamp(len);
        let current = store.entries().get(self.cursor).cloned();
        match Some(action) {
            Some(Action::CursorUp) => self.go(self.cursor.saturating_sub(1), len),
            Some(Action::CursorDown) => self.go(self.cursor + 1, len),
            Some(Action::Home) => self.go(0, len),
            Some(Action::End) => self.go(len, len),
            Some(Action::Enter | Action::Rename) => match current {
                Some(e) => self.form = Some(Form::new(Some(self.cursor), &e.name, &e.cmd)),
                // nothing to edit: Enter starts a new one
                None if action == Action::Enter => {
                    self.form = Some(Form::new(None, "", ""));
                }
                None => {}
            },
            Some(Action::AddLabeled) => self.form = Some(Form::new(None, "", "")),
            Some(Action::Delete) if current.is_some() => return Event::Delete(self.cursor),
            Some(Action::ItemUp | Action::ItemDown) => {
                let delta = if action == Action::ItemUp { -1 } else { 1 };
                if let Some(to) = store.move_by(self.cursor, delta) {
                    self.cursor = to;
                    return Event::Changed;
                }
            }
            Some(Action::CommandLine) => {
                if let Some(e) = current {
                    return Event::Cmdline(format!("{} ", e.name));
                }
            }
            Some(Action::Cancel) => return Event::Close,
            _ => {}
        }
        Event::None
    }

    fn form_key(&mut self, key: KeyEvent, store: &mut AliasStore) -> Event {
        let Some(form) = self.form.as_mut() else {
            return Event::None;
        };
        let chord = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                self.form = None;
                return Event::None;
            }
            // two fields: every way of moving goes to the other one
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down if !chord => {
                form.other();
                return Event::None;
            }
            KeyCode::Enter if form.field == Field::Name => {
                form.field = Field::Cmd;
                return Event::None;
            }
            KeyCode::Enter => return self.submit(store),
            _ => {}
        }
        let (value, cursor) = match form.field {
            Field::Name => (&mut form.name, &mut form.name_cursor),
            Field::Cmd => (&mut form.cmd, &mut form.cmd_cursor),
        };
        let before = value.clone();
        crate::dialog::input_key(value, cursor, key);
        if *value != before {
            form.error = None;
        }
        Event::None
    }

    /// Enter in the command field: save, or say why not and stay.
    fn submit(&mut self, store: &mut AliasStore) -> Event {
        let Some(form) = self.form.as_mut() else {
            return Event::None;
        };
        let checked = validate_name(&form.name)
            .map_err(|e| (Field::Name, e))
            .and_then(|n| {
                validate_cmd(&form.cmd)
                    .map(|c| (n, c))
                    .map_err(|e| (Field::Cmd, e))
            });
        let saved = checked.and_then(|(name, cmd)| {
            match form.row {
                Some(i) => store.edit(i, &name, &cmd).map(|()| i),
                None => store.add(&name, &cmd),
            }
            .map_err(|e| (Field::Name, e))
        });
        match saved {
            Ok(at) => {
                self.cursor = at;
                self.form = None;
                Event::Changed
            }
            Err((field, why)) => {
                form.field = field;
                form.error = Some(why);
                Event::None
            }
        }
    }
}

/// The keys the popup shows, from the live keymap (empty when unbound).
#[derive(Debug, Clone, Default)]
pub struct Keys {
    pub edit: String,
    pub add: String,
    pub delete: String,
    pub up: String,
    pub down: String,
    pub cmdline: String,
    pub close: String,
    /// The leader key, when the list has its menu.
    pub menu: String,
}

impl Keys {
    pub fn of(km: &Keymap) -> Keys {
        let first = |a: Action| {
            km.keys_for(Context::Menu, a)
                .first()
                .map(|k| k.to_string())
                .unwrap_or_default()
        };
        Keys {
            edit: first(Action::Enter),
            add: first(Action::AddLabeled),
            delete: first(Action::Delete),
            up: first(Action::ItemUp),
            down: first(Action::ItemDown),
            cmdline: first(Action::CommandLine),
            close: first(Action::Cancel),
            menu: String::new(),
        }
    }

    fn part(key: &str, text: &str) -> Option<String> {
        (!key.is_empty()).then(|| format!("{key} {text}"))
    }

    /// The bottom line of the table popup; the short form keeps what is
    /// needed to leave and to start.
    pub fn list_hint(&self, width: usize) -> String {
        use unicode_width::UnicodeWidthStr;
        let t = crate::i18n::t;
        // `Shift+Up` and `Shift+Down` are shown as `Shift+Up/Down`
        let order = if self.up.is_empty() || self.down.is_empty() {
            None
        } else {
            let head = self.up.rsplit_once('+').map(|(h, _)| h);
            let down = match self.down.rsplit_once('+') {
                Some((h, d)) if Some(h) == head => d,
                _ => &self.down,
            };
            let up = &self.up;
            Some(format!("{up}/{down} {}", t("순서", "move")))
        };
        let base = [
            Self::part(&self.edit, t("편집", "edit")),
            Self::part(&self.add, t("추가", "add")),
            Self::part(&self.delete, t("삭제", "delete")),
            order,
        ];
        let cmdline = Self::part(&self.cmdline, t("명령줄", "cmd"));
        let close = Self::part(&self.close, t("닫기", "close"));
        let menu = Self::part(&self.menu, t("메뉴", "menu"));
        // everything, then without the command line, then what is needed to
        // start and to leave
        let mut full: Vec<Option<String>> = base.to_vec();
        full.extend([cmdline, menu.clone(), close.clone()]);
        let mut mid: Vec<Option<String>> = base.to_vec();
        mid.extend([menu.clone(), close.clone()]);
        let short: Vec<Option<String>> = vec![Self::part(&self.add, t("추가", "add")), menu, close];
        // the title is drawn between the borders with a space on each side
        let avail = width.saturating_sub(4);
        for parts in [full, mid, short] {
            let line = parts.into_iter().flatten().collect::<Vec<_>>().join(" · ");
            if line.width() <= avail {
                return line;
            }
        }
        Self::part(&self.close, t("닫기", "close")).unwrap_or_default()
    }

    fn empty_note(&self) -> String {
        let add = if self.add.is_empty() {
            crate::keymap::with_key_names("Alt+A").into_owned()
        } else {
            self.add.clone()
        };
        crate::tr!(
            "별칭이 없습니다. {add} 키로 추가하세요 (예: 이름 gs, 명령 git status -sb)",
            "No aliases yet. Press {add} to add one (for example name gs, command git status -sb)"
        )
    }
}

const MAX_WIDTH: u16 = 100;
const MAX_HEIGHT: u16 = 22;
const FORM_WIDTH: u16 = 76;
const FORM_HEIGHT: u16 = 7;

/// The column widths `(name, command, where)` for `width` columns; the last
/// is 0 when the window is too narrow to show where an alias runs.
fn columns(width: usize, longest_name: usize, where_w: usize) -> (usize, usize, usize) {
    let spacing = 2;
    let name = longest_name.clamp(4, 16).min((width / 3).max(1));
    if width < name + where_w + 14 + spacing * 2 {
        let cmd = width.saturating_sub(name + 1);
        return (name, cmd, 0);
    }
    let cmd = width - name - where_w - spacing * 2;
    (name, cmd, where_w)
}

pub fn render(
    frame: &mut ratatui::Frame,
    view: &mut AliasView,
    store: &AliasStore,
    theme: &crate::theme::Theme,
    keys: &Keys,
) {
    use ratatui::layout::{Constraint, Rect};
    use ratatui::style::Style;
    use ratatui::widgets::{
        Block, Borders, Cell, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState,
        Table,
    };
    use unicode_width::UnicodeWidthStr;

    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let entries = store.entries();
    let want = (entries.len().max(3) as u16).saturating_add(4);
    let area = crate::dialog::centered(
        frame.area(),
        frame.area().width.min(MAX_WIDTH),
        frame.area().height.min(MAX_HEIGHT).min(want),
    );
    crate::dialog::clear(frame, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(crate::ui::tail_width(
            &format!(" {} ", crate::i18n::t("별칭 관리", "Aliases")),
            (area.width as usize).saturating_sub(2),
        ))
        .title_bottom(format!(" {} ", keys.list_hint(area.width as usize)))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new(keys.empty_note())
                .style(base)
                .wrap(ratatui::widgets::Wrap { trim: true }),
            inner,
        );
    } else {
        view.clamp(entries.len());
        let rows_room = (inner.height as usize).saturating_sub(1);
        let overflow = entries.len() > rows_room;
        let width = (inner.width as usize).saturating_sub(usize::from(overflow));
        let labels = [
            crate::i18n::t("셸+hdir", "Shell+hdir"),
            crate::i18n::t("hdir만", "hdir only"),
        ];
        let heads = [
            crate::i18n::t("이름", "Name"),
            crate::i18n::t("명령", "Command"),
            crate::i18n::t("위치", "Where"),
        ];
        let where_w = labels
            .iter()
            .chain(heads.iter().skip(2))
            .map(|s| s.width())
            .max()
            .unwrap_or(0);
        let longest = entries.iter().map(|e| e.name.width()).max().unwrap_or(0);
        let (name_w, cmd_w, where_w) = columns(width, longest, where_w);
        let show_where = where_w > 0;
        let make = |cells: Vec<String>, style: Style| {
            Row::new(cells.into_iter().map(Cell::from).collect::<Vec<_>>()).style(style)
        };
        let fit = |s: &str, w: usize| crate::ui::fit_width(&crate::compare_view::sanitize(s), w);
        let mut head = vec![fit(heads[0], name_w), fit(heads[1], cmd_w)];
        if show_where {
            head.push(fit(heads[2], where_w));
        }
        let rows: Vec<Row> = entries
            .iter()
            .map(|e| {
                let mut cells = vec![fit(&e.name, name_w), fit(&e.cmd, cmd_w)];
                if show_where {
                    let at = if is_hdir_only(&e.cmd) {
                        labels[1]
                    } else {
                        labels[0]
                    };
                    cells.push(fit(at, where_w));
                }
                make(cells, base)
            })
            .collect();
        let mut widths = vec![
            Constraint::Length(name_w as u16),
            Constraint::Length(cmd_w as u16),
        ];
        if show_where {
            widths.push(Constraint::Length(where_w as u16));
        }
        let table = Table::new(rows, widths)
            .header(make(head, base.fg(theme.title)))
            .column_spacing(1)
            .style(base)
            .row_highlight_style(Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg));
        view.table.select(Some(view.cursor));
        let table_area = Rect {
            width: width as u16,
            ..inner
        };
        frame.render_stateful_widget(table, table_area, &mut view.table);
        let list = spots::rows(table_area, 1, table_area.height.into());
        spots::note_lines(list, view.table.offset(), view.cursor, entries.len());
        if overflow {
            let mut bar = ScrollbarState::new(entries.len()).position(view.cursor);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None)
                    .style(base),
                inner,
                &mut bar,
            );
        }
    }
    if let Some(form) = &view.form {
        render_form(frame, form, theme);
    }
}

fn render_form(frame: &mut ratatui::Frame, form: &Form, theme: &crate::theme::Theme) {
    use ratatui::layout::Rect;
    use ratatui::style::{Modifier, Style};
    use ratatui::widgets::{Block, Borders, Paragraph};
    use unicode_width::UnicodeWidthStr;

    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let area = crate::dialog::centered(
        frame.area(),
        frame.area().width.min(FORM_WIDTH),
        frame.area().height.min(FORM_HEIGHT),
    );
    crate::dialog::clear(frame, area);
    let title = if form.row.is_some() {
        crate::i18n::t("별칭 편집", "Edit alias")
    } else {
        crate::i18n::t("별칭 추가", "Add alias")
    };
    let hint = crate::i18n::t(
        "Enter 다음/저장 · Tab 전환 · Esc 취소",
        "Enter next/save · Tab switch · Esc cancel",
    );
    let frame_style = crate::dialog::frame_style(theme);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(frame_style)
        .title(ratatui::text::Span::styled(
            crate::ui::tail_width(
                &format!(" {title} "),
                (area.width as usize).saturating_sub(2),
            ),
            frame_style,
        ))
        .title_bottom(ratatui::text::Span::styled(
            crate::ui::tail_width(
                &format!(" {hint} "),
                (area.width as usize).saturating_sub(2),
            ),
            frame_style,
        ))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let labels = [
        crate::i18n::t("이름", "Name"),
        crate::i18n::t("명령", "Command"),
    ];
    let label_w = labels.iter().map(|l| l.width()).max().unwrap_or(0) + 1;
    let w = inner.width as usize;
    let room = w.saturating_sub(label_w);
    let fields = [
        (Field::Name, labels[0], &form.name, form.name_cursor),
        (Field::Cmd, labels[1], &form.cmd, form.cmd_cursor),
    ];
    for (i, (field, label, value, cursor)) in fields.into_iter().enumerate() {
        let y = inner.y + (i as u16) * 2;
        if y >= inner.y + inner.height {
            break;
        }
        let row = Rect {
            y,
            height: 1,
            ..inner
        };
        let active = form.field == field;
        let label_style = if active {
            base.add_modifier(Modifier::BOLD)
        } else {
            base
        };
        frame.render_widget(
            Paragraph::new(crate::ui::fit_width(label, label_w.min(w))).style(label_style),
            row,
        );
        if room == 0 {
            continue;
        }
        let shown = crate::search_view::clean(value);
        let input = Rect {
            x: row.x + label_w as u16,
            width: room as u16,
            ..row
        };
        if active {
            frame.render_widget(
                Paragraph::new(crate::dialog::input_line(&shown, cursor, room, base)).style(base),
                input,
            );
            let start = crate::dialog::input_window_start(&shown, cursor, room);
            let before: usize = shown
                .chars()
                .skip(start)
                .take(cursor.saturating_sub(start))
                .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
                .sum();
            frame.set_cursor_position((input.x + before.min(room.saturating_sub(1)) as u16, y));
        } else {
            frame.render_widget(
                Paragraph::new(crate::ui::fit_width(&shown, room)).style(base),
                input,
            );
        }
    }
    if let Some(why) = &form.error
        && inner.height > 4
    {
        frame.render_widget(
            Paragraph::new(crate::ui::fit_width(&crate::search_view::clean(why), w))
                .style(Style::default().fg(theme.error).bg(theme.dialog_bg)),
            Rect {
                y: inner.y + 4,
                height: 1,
                ..inner
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyEventKind;
    use ratatui::style::Color;

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn press(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: ratatui::crossterm::event::KeyEventState::NONE,
        }
    }

    fn k(code: KeyCode) -> KeyEvent {
        press(code, KeyModifiers::NONE)
    }

    fn send(v: &mut AliasView, s: &mut AliasStore, e: KeyEvent) -> Event {
        v.key(e, s, &km(), 10)
    }

    fn type_text(v: &mut AliasView, s: &mut AliasStore, text: &str) {
        for c in text.chars() {
            assert_eq!(send(v, s, k(KeyCode::Char(c))), Event::None);
        }
    }

    fn store(items: &[(&str, &str)]) -> AliasStore {
        let mut s = AliasStore::default();
        for (n, c) in items {
            s.add(n, c).unwrap();
        }
        s
    }

    fn names(s: &AliasStore) -> Vec<&str> {
        s.entries().iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn enter_edits_the_row_under_the_cursor_and_keeps_its_place() {
        let mut s = store(&[("gs", "git status"), ("ll", "ls -la")]);
        let mut v = AliasView::open(0);
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Down)), Event::None);
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::None);
        let f = v.form.as_ref().unwrap();
        assert_eq!(
            (f.row, f.name.as_str(), f.cmd.as_str()),
            (Some(1), "ll", "ls -la")
        );
        assert_eq!(f.field, Field::Cmd);
        type_text(&mut v, &mut s, " -h");
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::Changed);
        assert!(v.form.is_none());
        assert_eq!(s.entries()[1].cmd, "ls -la -h");
        assert_eq!(v.cursor, 1);
    }

    #[test]
    fn f2_and_r_edit_too_and_a_adds_name_first_then_command() {
        let mut s = store(&[("gs", "git status")]);
        for e in [k(KeyCode::F(2)), k(KeyCode::Char('r'))] {
            let mut v = AliasView::open(0);
            send(&mut v, &mut s, e);
            assert_eq!(v.form.as_ref().unwrap().row, Some(0));
        }
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Char('a')));
        assert_eq!(v.form.as_ref().unwrap().field, Field::Name);
        type_text(&mut v, &mut s, "ll");
        // Enter in the name goes to the command, nothing is saved yet
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::None);
        assert_eq!(v.form.as_ref().unwrap().field, Field::Cmd);
        assert_eq!(names(&s), ["gs"]);
        type_text(&mut v, &mut s, "ls -la");
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::Changed);
        assert_eq!(names(&s), ["gs", "ll"]);
        assert_eq!(v.cursor, 1);
    }

    #[test]
    fn the_name_can_change_and_a_used_name_is_refused_with_the_text_kept() {
        let mut s = store(&[("gs", "git status"), ("ll", "ls -la")]);
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Enter));
        send(&mut v, &mut s, k(KeyCode::BackTab));
        assert_eq!(v.form.as_ref().unwrap().field, Field::Name);
        // gs -> ll (used by the other row)
        for _ in 0..2 {
            send(&mut v, &mut s, k(KeyCode::Backspace));
        }
        type_text(&mut v, &mut s, "ll");
        send(&mut v, &mut s, k(KeyCode::Tab));
        type_text(&mut v, &mut s, " -s");
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::None);
        let f = v.form.as_ref().unwrap();
        assert!(f.error.as_deref().unwrap().contains("ll"), "{:?}", f.error);
        assert_eq!((f.name.as_str(), f.cmd.as_str()), ("ll", "git status -s"));
        assert_eq!(f.field, Field::Name);
        // nothing was replaced
        assert_eq!(s.entries()[1].cmd, "ls -la");
        assert_eq!(s.entries()[0].cmd, "git status");
        // fix the name: typing clears the message, Enter saves in the same place
        send(&mut v, &mut s, k(KeyCode::Backspace));
        assert!(v.form.as_ref().unwrap().error.is_none());
        type_text(&mut v, &mut s, "x");
        send(&mut v, &mut s, k(KeyCode::Enter));
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::Changed);
        assert_eq!(names(&s), ["lx", "ll"]);
        assert_eq!(s.entries()[0].cmd, "git status -s");
    }

    #[test]
    fn a_wrong_name_or_command_stays_in_the_form() {
        let mut s = AliasStore::default();
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Char('a')));
        type_text(&mut v, &mut s, "1bad");
        send(&mut v, &mut s, k(KeyCode::Enter));
        type_text(&mut v, &mut s, "echo");
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::None);
        let f = v.form.as_ref().unwrap();
        assert!(f.error.is_some());
        assert_eq!((f.name.as_str(), f.cmd.as_str()), ("1bad", "echo"));
        assert_eq!(f.field, Field::Name);
        assert!(s.is_empty());
        // an empty command is refused where it is
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Char('a')));
        type_text(&mut v, &mut s, "ok");
        send(&mut v, &mut s, k(KeyCode::Enter));
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Enter)), Event::None);
        assert_eq!(v.form.as_ref().unwrap().field, Field::Cmd);
        assert!(v.form.as_ref().unwrap().error.is_some());
    }

    #[test]
    fn esc_in_the_form_goes_back_to_the_table_and_a_second_esc_closes() {
        let mut s = store(&[("gs", "git status")]);
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Enter));
        type_text(&mut v, &mut s, "XX");
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Esc)), Event::None);
        assert!(v.form.is_none());
        assert_eq!(s.entries()[0].cmd, "git status");
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Esc)), Event::Close);
    }

    #[test]
    fn tab_backtab_up_and_down_switch_the_field() {
        let mut s = AliasStore::default();
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Char('a')));
        let field = |v: &AliasView| v.form.as_ref().unwrap().field;
        assert_eq!(field(&v), Field::Name);
        for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Down, KeyCode::Up] {
            let before = field(&v);
            send(&mut v, &mut s, k(code));
            assert_ne!(field(&v), before, "{code:?}");
        }
        // Shift+Tab as a Tab with Shift
        send(&mut v, &mut s, press(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(field(&v), Field::Cmd);
    }

    #[test]
    fn the_form_edits_korean_with_the_cursor_keys() {
        let mut s = AliasStore::default();
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Char('a')));
        send(&mut v, &mut s, k(KeyCode::Tab));
        type_text(&mut v, &mut s, "echo 안녕 세상");
        for _ in 0..3 {
            send(&mut v, &mut s, k(KeyCode::Left));
        }
        send(&mut v, &mut s, k(KeyCode::Backspace));
        send(&mut v, &mut s, k(KeyCode::Home));
        send(&mut v, &mut s, k(KeyCode::Delete));
        type_text(&mut v, &mut s, "E");
        let f = v.form.as_ref().unwrap();
        assert_eq!(f.cmd, "Echo 안 세상");
        assert_eq!(f.cmd_cursor, 1);
    }

    #[test]
    fn delete_keys_ask_for_the_row_and_an_empty_list_has_nothing_to_ask() {
        let mut s = store(&[("gs", "git status"), ("ll", "ls -la")]);
        let mut v = AliasView::open(1);
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Delete)), Event::Delete(1));
        assert_eq!(send(&mut v, &mut s, k(KeyCode::F(8))), Event::Delete(1));
        // asking changes nothing by itself
        assert_eq!(s.entries().len(), 2);
        let mut e = AliasStore::default();
        assert_eq!(send(&mut v, &mut e, k(KeyCode::Delete)), Event::None);
    }

    #[test]
    fn shift_up_and_down_reorder_and_the_cursor_follows() {
        let mut s = store(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let mut v = AliasView::open(1);
        assert_eq!(
            send(&mut v, &mut s, press(KeyCode::Up, KeyModifiers::SHIFT)),
            Event::Changed
        );
        assert_eq!((names(&s), v.cursor), (vec!["b", "a", "c"], 0));
        assert_eq!(
            send(&mut v, &mut s, press(KeyCode::Up, KeyModifiers::SHIFT)),
            Event::None
        );
        assert_eq!(
            send(&mut v, &mut s, press(KeyCode::Down, KeyModifiers::SHIFT)),
            Event::Changed
        );
        assert_eq!((names(&s), v.cursor), (vec!["a", "b", "c"], 1));
    }

    #[test]
    fn colon_closes_with_the_name_typed_and_runs_nothing() {
        let mut s = store(&[("gs", "git status"), ("kor", "echo 한글")]);
        let mut v = AliasView::open(1);
        assert_eq!(
            send(&mut v, &mut s, k(KeyCode::Char(':'))),
            Event::Cmdline("kor ".to_string())
        );
        // the vim preset has it as well
        let vim = Keymap::preset("vim").unwrap();
        assert_eq!(
            v.key(k(KeyCode::Char(':')), &mut s, &vim, 10),
            Event::Cmdline("kor ".to_string())
        );
        let mut e = AliasStore::default();
        assert_eq!(send(&mut v, &mut e, k(KeyCode::Char(':'))), Event::None);
    }

    #[test]
    fn the_cursor_moves_with_the_menu_keys_and_stops_at_the_ends() {
        let mut s = store(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let mut v = AliasView::open(0);
        send(&mut v, &mut s, k(KeyCode::Up));
        assert_eq!(v.cursor, 0);
        send(&mut v, &mut s, k(KeyCode::Down));
        send(&mut v, &mut s, k(KeyCode::Down));
        send(&mut v, &mut s, k(KeyCode::Down));
        assert_eq!(v.cursor, 2);
        send(&mut v, &mut s, k(KeyCode::Home));
        assert_eq!(v.cursor, 0);
        send(&mut v, &mut s, k(KeyCode::End));
        assert_eq!(v.cursor, 2);
        send(&mut v, &mut s, k(KeyCode::PageUp));
        assert_eq!(v.cursor, 0);
        send(&mut v, &mut s, k(KeyCode::PageDown));
        assert_eq!(v.cursor, 2);
        // the vim preset's letters
        let vim = Keymap::preset("vim").unwrap();
        v.key(k(KeyCode::Char('k')), &mut s, &vim, 10);
        assert_eq!(v.cursor, 1);
        // a cursor past the end after a delete is pulled back
        s.remove(1);
        s.remove(1);
        send(&mut v, &mut s, k(KeyCode::Up));
        assert_eq!(v.cursor, 0);
    }

    #[test]
    fn esc_and_the_opening_key_close_and_enter_on_an_empty_list_starts_one() {
        let mut s = AliasStore::default();
        let mut v = AliasView::open(0);
        assert_eq!(send(&mut v, &mut s, k(KeyCode::Esc)), Event::Close);
        assert_eq!(
            send(&mut v, &mut s, press(KeyCode::Char('a'), KeyModifiers::ALT)),
            Event::Close
        );
        send(&mut v, &mut s, k(KeyCode::Enter));
        assert_eq!(v.form.as_ref().unwrap().row, None);
    }

    fn rows_of(t: &Terminal<TestBackend>, w: u16, h: u16) -> Vec<String> {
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

    fn draw_in(
        v: &mut AliasView,
        s: &AliasStore,
        km: &Keymap,
        w: u16,
        h: u16,
    ) -> (Vec<String>, Terminal<TestBackend>) {
        let theme = crate::theme::resolve("mdir", &[]).0;
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let keys = Keys::of(km);
        t.draw(|f| render(f, v, s, &theme, &keys)).unwrap();
        (rows_of(&t, w, h), t)
    }

    fn draw(v: &mut AliasView, s: &AliasStore, w: u16, h: u16) -> Vec<String> {
        draw_in(v, s, &km(), w, h).0
    }

    /// The column (in cells) where `needle` starts in `row`.
    fn column(row: &str, needle: &str) -> usize {
        let at = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} in {row}"));
        unicode_width::UnicodeWidthStr::width(&row[..at])
    }

    #[test]
    fn the_table_has_three_columns_and_the_keys_in_both_languages() {
        let s = store(&[
            ("gs", "git status -sb"),
            ("kname", "echo 한글 명령"),
            ("diff", "code --diff {file} {other}"),
        ]);
        for (lang, title, head, shell, only, hint) in [
            (
                Lang::En,
                "Aliases",
                "Command",
                "Shell+hdir",
                "hdir only",
                "Enter edit",
            ),
            (
                Lang::Ko,
                "별칭 관리",
                "명령",
                "셸+hdir",
                "hdir만",
                "Enter 편집",
            ),
        ] {
            with_lang(lang, || {
                let mut v = AliasView::open(1);
                let rows = draw(&mut v, &s, 80, 12);
                // the popup is as tall as its rows, in the middle
                let top = rows.iter().position(|r| r.contains('┌')).unwrap();
                assert!(rows[top].contains(title), "{}", rows[top]);
                assert!(rows[top + 1].contains(head), "{}", rows[top + 1]);
                let gs = rows.iter().find(|r| r.contains("gs")).unwrap();
                let kr = rows.iter().find(|r| r.contains("kname")).unwrap();
                let df = rows.iter().find(|r| r.contains("--diff")).unwrap();
                assert!(gs.contains(shell) && kr.contains(shell), "{gs}\n{kr}");
                assert!(df.contains(only), "{df}");
                // the columns line up whatever the width of the letters
                let where_x = column(gs, shell);
                assert_eq!(column(kr, shell), where_x);
                assert_eq!(column(df, only), where_x);
                assert_eq!(column(gs, "git"), column(kr, "echo"));
                // the footer is the keys of the live keymap
                let last = rows.iter().rev().find(|r| r.contains('└')).unwrap();
                assert!(last.contains(hint), "{last}");
                // all of it fits at 80 columns, the command line key too
                let cmdline = if lang == Lang::En {
                    ": cmd"
                } else {
                    ": 명령줄"
                };
                assert!(last.contains(cmdline) && last.contains("Esc"), "{last}");
                for r in &rows {
                    assert_eq!(unicode_width::UnicodeWidthStr::width(r.as_str()), 80, "{r}");
                }
            });
        }
    }

    #[test]
    fn the_footer_follows_the_keymap_and_drops_unbound_keys() {
        #[derive(serde::Deserialize)]
        struct Root {
            keys: crate::keymap::KeysConfig,
        }
        let cfg: Root = toml::from_str(
            "[keys.menu]\nadd_labeled = [\"n\"]\ndelete = []\ncommand_line = [\"Ctrl+O\"]\n",
        )
        .unwrap();
        let (map, warns) = crate::keymap::build(&cfg.keys);
        assert!(warns.is_empty(), "{warns:?}");
        let hint = with_lang(Lang::En, || Keys::of(&map).list_hint(100));
        assert!(hint.contains("n add"), "{hint}");
        assert!(hint.contains("Ctrl+O cmd"), "{hint}");
        assert!(!hint.contains("delete"), "{hint}");
        // a narrow popup keeps the start and the way out
        let short = with_lang(Lang::En, || Keys::of(&map).list_hint(30));
        assert!(
            short.contains("n add") && short.contains("Esc close"),
            "{short}"
        );
        assert!(
            unicode_width::UnicodeWidthStr::width(short.as_str()) <= 26,
            "{short}"
        );
    }

    #[test]
    fn an_empty_list_says_how_to_add_one_in_both_languages() {
        let s = AliasStore::default();
        for (lang, text) in [(Lang::En, "Press a to add"), (Lang::Ko, "a 키로 추가")] {
            with_lang(lang, || {
                let mut v = AliasView::open(0);
                let rows = draw(&mut v, &s, 80, 10);
                assert!(rows.iter().any(|r| r.contains(text)), "{rows:#?}");
            });
        }
    }

    #[test]
    fn a_long_list_scrolls_with_the_cursor_and_shows_a_scrollbar() {
        let items: Vec<(String, String)> = (0..40)
            .map(|i| (format!("a{i:02}"), format!("echo {i}")))
            .collect();
        let mut s = AliasStore::default();
        for (n, c) in &items {
            s.add(n, c).unwrap();
        }
        let mut v = AliasView::open(39);
        let rows = draw(&mut v, &s, 60, 12);
        assert!(rows.iter().any(|r| r.contains("a39")), "{rows:#?}");
        assert!(!rows.iter().any(|r| r.contains("a00")));
        // the cursor row is the highlighted one
        let thumb = rows.iter().any(|r| r.contains('█') || r.contains('║'));
        assert!(thumb, "{rows:#?}");
        v.cursor = 0;
        let rows = draw(&mut v, &s, 60, 12);
        assert!(rows.iter().any(|r| r.contains("a00")));
        // a short list has no scrollbar
        let mut v = AliasView::open(0);
        let small = store(&[("a", "1"), ("b", "2")]);
        let rows = draw(&mut v, &small, 60, 12);
        assert!(!rows.iter().any(|r| r.contains('█') || r.contains('║')));
    }

    #[test]
    fn the_command_is_drawn_safe() {
        let s = store(&[("esc", "echo \u{1b}[31mred\u{202e}x\ty")]);
        let mut v = AliasView::open(0);
        let rows = draw(&mut v, &s, 60, 8);
        let text = rows.join("\n");
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{202e}'),
            "{text}"
        );
        assert!(text.contains("echo ?[31mred?x"), "{text}");
    }

    #[test]
    fn tiny_and_narrow_windows_draw_without_panicking() {
        let s = store(&[
            ("gs", "git status"),
            ("kname", "echo 한글 명령 아주 긴 명령"),
        ]);
        let mut forms = AliasView::open(0);
        forms.form = Some(Form::new(Some(0), "gs", "git status"));
        forms.form.as_mut().unwrap().error = Some("한글 오류 메시지".into());
        for lang in [Lang::En, Lang::Ko] {
            with_lang(lang, || {
                for w in [0, 1, 2, 3, 5, 8, 12, 16, 20, 29, 30, 31, 40] {
                    for h in [0, 1, 2, 3, 4, 5, 6, 8] {
                        for list in [&s, &AliasStore::default()] {
                            let mut v = AliasView::open(0);
                            draw(&mut v, list, w, h);
                            draw(&mut forms.clone(), list, w, h);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn the_form_scrolls_a_long_command_to_keep_the_cursor_in_view() {
        let long = format!("echo {} END", "x".repeat(120));
        let s = store(&[("gs", &long)]);
        let mut v = AliasView::open(0);
        v.form = Some(Form::new(Some(0), "gs", &long));
        let (rows, mut t) = draw_in(&mut v, &s, &km(), 50, 12);
        let text = rows.join("\n");
        assert!(text.contains("x END"), "{text}");
        assert!(
            !text.contains("echo xxx"),
            "the front scrolled away\n{text}"
        );
        // the cursor is on the command line, inside the form
        let pos = t.get_cursor_position().unwrap();
        let row = &rows[pos.y as usize];
        assert!(row.contains("Command") || row.contains("명령"), "{row}");
        assert!(pos.x < 50);
        // Home goes back to the front
        v.form.as_mut().unwrap().cmd_cursor = 0;
        let (rows, _) = draw_in(&mut v, &s, &km(), 50, 12);
        assert!(rows.join("\n").contains("echo xxx"));
    }

    #[test]
    fn the_form_names_what_it_does_and_shows_its_error() {
        let s = store(&[("gs", "git status")]);
        for (lang, add, edit, name, hint) in [
            (
                Lang::En,
                "Add alias",
                "Edit alias",
                "Name",
                "Enter next/save",
            ),
            (
                Lang::Ko,
                "별칭 추가",
                "별칭 편집",
                "이름",
                "Enter 다음/저장",
            ),
        ] {
            with_lang(lang, || {
                let mut v = AliasView::open(0);
                v.form = Some(Form::new(None, "", ""));
                let rows = draw(&mut v, &s, 80, 14).join("\n");
                assert!(
                    rows.contains(add) && rows.contains(name) && rows.contains(hint),
                    "{rows}"
                );
                let mut f = Form::new(Some(0), "gs", "git status");
                f.error = Some("나쁜 이름 bad".to_string());
                v.form = Some(f);
                let rows = draw(&mut v, &s, 80, 14).join("\n");
                assert!(
                    rows.contains(edit) && rows.contains("나쁜 이름 bad"),
                    "{rows}"
                );
            });
        }
    }

    /// The (fg, bg) of the first cell showing `needle` on the screen.
    fn style_of(t: &Terminal<TestBackend>, w: u16, h: u16, needle: &str) -> (Color, Color) {
        let buf = t.backend().buffer().clone();
        for y in 0..h {
            let row: Vec<&str> = (0..w).map(|x| buf[(x, y)].symbol()).collect();
            let line = row.concat();
            if let Some(at) = line.find(needle) {
                let col = unicode_width::UnicodeWidthStr::width(&line[..at]) as u16;
                let c = &buf[(col, y)];
                return (c.fg, c.bg);
            }
        }
        panic!("{needle} not drawn");
    }

    #[test]
    fn the_form_uses_the_colours_of_a_normal_dialog() {
        let theme = crate::theme::resolve("mdir", &[]).0;
        let (w, h) = (80, 24);
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let dlg = crate::dialog::Dialog::input("Zdlg", "prompt", "");
        t.draw(|f| crate::dialog::render_themed(f, f.area(), &dlg, &theme))
            .unwrap();
        let dialog_title = style_of(&t, w, h, "Zdlg");
        let dialog_border = style_of(&t, w, h, "┌");

        let s = store(&[("gs", "git status")]);
        let mut v = AliasView::open(0);
        v.form = Some(Form::new(None, "", ""));
        let (_, t) = with_lang(Lang::En, || draw_in(&mut v, &s, &km(), w, h));
        // the form is the box drawn last: its top-left corner is the second one
        let title = style_of(&t, w, h, "Add alias");
        assert_eq!(title, dialog_title, "title");
        let hint = style_of(&t, w, h, "Enter next/save");
        assert_eq!(hint, dialog_title, "bottom hint");
        let buf = t.backend().buffer().clone();
        let corners: Vec<(Color, Color)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| buf[(x, y)].symbol() == "┌")
            .map(|(x, y)| (buf[(x, y)].fg, buf[(x, y)].bg))
            .collect();
        assert_eq!(corners.last(), Some(&dialog_border), "border");
    }
}
