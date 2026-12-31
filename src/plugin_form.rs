//! The form before an action of a plugin (HDIR-550, docs/plugins.md 3.4): a
//! line, a text or a choice for each of its fields, and two buttons. Pure
//! state and drawing; `app/plugin_form_glue.rs` opens it and starts the action.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::git_forms::SETTLE_MS;
use crate::i18n::t;
use crate::plugin::fields::{self, Field, MOST};
use crate::text_box::{TextBox, with_cursor};
use crate::theme::Theme;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Line { text: String, cursor: usize },
    Text(TextBox),
    Choice(usize),
}

impl Value {
    fn new(field: &Field, text: &str) -> Value {
        if !field.choices.is_empty() {
            let at = field.choices.iter().position(|c| c == text);
            let at = at.or_else(|| field.choices.iter().position(|c| *c == field.default));
            return Value::Choice(at.unwrap_or(0));
        }
        let text = field.clean(text);
        match field.many_lines() {
            true => Value::Text(TextBox::new(&text)),
            false => Value::Line {
                cursor: text.chars().count(),
                text,
            },
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Value::Line { text, .. } => text.len(),
            Value::Text(text) => text.bytes(),
            Value::Choice(_) => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    None,
    /// The form goes; what was typed is kept by the caller.
    Cancel,
    Run,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginForm {
    title: String,
    fields: Vec<Field>,
    values: Vec<Value>,
    /// The field with the keys; after the last one the two buttons.
    at: usize,
    /// Why it does not run yet; stays until something changes.
    pub error: Option<String>,
    /// What the first button says it does.
    pub verb: &'static str,
    /// When the last key came.
    last_ms: u64,
}

impl PluginForm {
    /// `answers`: those of the last time, by the names of the fields. `now`:
    /// milliseconds on the clock that [`Self::key`] is told.
    pub fn new(title: String, fields: Vec<Field>, answers: &[(String, String)], now: u64) -> Self {
        let value = |f: &Field| {
            let last = answers.iter().find(|(name, _)| *name == f.name);
            Value::new(f, last.map_or(&f.default, |(_, text)| text))
        };
        PluginForm {
            // (what has to be typed comes first)
            at: fields.iter().position(|f| f.required).unwrap_or(0),
            title,
            values: fields.iter().map(value).collect(),
            fields,
            error: None,
            verb: t("실행", "Run"),
            last_ms: now,
        }
    }

    pub fn answers(&self) -> Vec<String> {
        let each = self.values.iter().zip(&self.fields);
        each.map(|(value, field)| match value {
            Value::Line { text, .. } => text.clone(),
            Value::Text(text) => text.text(),
            Value::Choice(at) => field.choices[*at].clone(),
        })
        .collect()
    }

    /// The answers with the names of their fields; none if nothing was
    /// changed.
    pub fn typed(&self) -> Vec<(String, String)> {
        let answers = self.answers();
        let each = self.fields.iter().zip(answers);
        if each.clone().all(|(f, a)| f.default == a) {
            return Vec::new();
        }
        each.map(|(f, a)| (f.name.clone(), a)).collect()
    }

    fn run_button(&self) -> usize {
        self.fields.len()
    }

    fn cancel_button(&self) -> usize {
        self.fields.len() + 1
    }

    pub fn on_button(&self) -> bool {
        self.at >= self.fields.len()
    }

    /// Whether the keys go to a text, and to one of several lines.
    pub fn on_text(&self) -> Option<bool> {
        match self.values.get(self.at)? {
            Value::Line { .. } => Some(false),
            Value::Text(_) => Some(true),
            Value::Choice(_) => None,
        }
    }

    fn step(&mut self, forward: bool) {
        let all = self.fields.len() + 2;
        self.at = (self.at + if forward { 1 } else { all - 1 }) % all;
    }

    /// Enter in a line: to the button, when nothing is missing any more.
    fn leave_line(&mut self) {
        let missing = |(f, a): (&Field, String)| f.required && a.trim().is_empty();
        if self.fields.iter().zip(self.answers()).any(missing) {
            self.step(true);
        } else {
            self.at = self.run_button();
        }
    }

    fn run(&mut self) -> Event {
        match fields::check(&self.fields, &self.answers()) {
            Ok(()) => Event::Run,
            Err((field, why)) => {
                self.at = field;
                self.error = Some(why);
                Event::None
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent, now: u64) -> Event {
        // (a clock that went back is one that was changed)
        let settled = now < self.last_ms || now - self.last_ms >= SETTLE_MS;
        self.last_ms = now;
        match key.code {
            KeyCode::Esc => return Event::Cancel,
            KeyCode::Tab => self.step(true),
            KeyCode::BackTab => self.step(false),
            _ if self.on_button() => return self.button_key(key, settled),
            _ => self.field_key(key),
        }
        Event::None
    }

    fn button_key(&mut self, key: KeyEvent, settled: bool) -> Event {
        match key.code {
            KeyCode::Up => self.at = self.fields.len().saturating_sub(1),
            KeyCode::Left | KeyCode::Right => {
                self.at = self.run_button() + self.cancel_button() - self.at;
            }
            KeyCode::Enter if !settled || key.kind == KeyEventKind::Repeat => {}
            KeyCode::Enter if self.at == self.run_button() => return self.run(),
            KeyCode::Enter => return Event::Cancel,
            _ => {}
        }
        Event::None
    }

    fn field_key(&mut self, key: KeyEvent) {
        let more = match key.code {
            KeyCode::Char(c) => c.len_utf8(),
            KeyCode::Enter if self.on_text() == Some(true) => 1,
            _ => 0,
        };
        if self.on_text().is_some() && more > 0 {
            // (a choice is short, and counted when it runs)
            let bytes: usize = self.values.iter().map(Value::bytes).sum();
            if bytes + more > MOST {
                self.error = Some(fields::too_much());
                return;
            }
        }
        let was = self.values[self.at].clone();
        match (&mut self.values[self.at], key.code) {
            (Value::Text(text), KeyCode::Up) => {
                if !text.move_rows(-1) {
                    self.step(false);
                }
            }
            (Value::Text(text), KeyCode::Down) => {
                if !text.move_rows(1) {
                    self.step(true);
                }
            }
            (Value::Text(text), _) => text.key(&key),
            (_, KeyCode::Up) => self.step(false),
            (_, KeyCode::Down) => self.step(true),
            (Value::Line { .. }, KeyCode::Enter) => self.leave_line(),
            // (they do not show)
            (Value::Line { .. }, KeyCode::Char(c)) if c.is_control() => {}
            (Value::Line { text, cursor }, _) => {
                crate::dialog::input_key_with(text, cursor, key, true);
            }
            (Value::Choice(_), KeyCode::Enter) => self.step(true),
            (Value::Choice(at), code) => {
                let choices = &self.fields[self.at].choices;
                *at = choose(choices, *at, code, key.modifiers);
            }
        }
        // (a step leaves the values as they are)
        if self.values.get(self.at).is_some_and(|v| *v != was) {
            self.error = None;
        }
    }

    /// A paste in one piece: all of it, or none and why.
    pub fn paste(&mut self, text: &str, now: u64) {
        self.last_ms = now;
        let Some(many) = self.on_text() else {
            let why = t(
                "글을 적는 칸이 아님: Tab으로 옮겨서 붙여넣기",
                "Not a field for text: go to one with Tab, then paste",
            );
            self.error = Some(why.into());
            return;
        };
        let text = self.fields[self.at].clean(text);
        let text = if many { &text } else { text.trim() };
        let bytes: usize = self.values.iter().map(Value::bytes).sum();
        if bytes + text.len() > MOST {
            self.error = Some(fields::too_much());
            return;
        }
        match &mut self.values[self.at] {
            Value::Text(field) => field.insert_all(text),
            Value::Line { text: line, cursor } => {
                let at = line
                    .char_indices()
                    .nth(*cursor)
                    .map_or(line.len(), |(i, _)| i);
                line.insert_str(at, text);
                *cursor += text.chars().count();
            }
            Value::Choice(_) => {}
        }
        self.error = None;
    }

    /// A tab in what is pasted: it is text, not the way to the next field.
    pub fn pasted_tab(&mut self, now: u64) {
        let Some(many) = self.on_text() else {
            return;
        };
        for _ in 0..if many { 4 } else { 1 } {
            self.key(KeyCode::Char(' ').into(), now);
        }
    }
}

/// The choice that a key goes to: the next one, the one before, or the next
/// that begins with the letter.
fn choose(choices: &[String], at: usize, code: KeyCode, mods: KeyModifiers) -> usize {
    let n = choices.len();
    match code {
        KeyCode::Right | KeyCode::Char(' ') => (at + 1) % n,
        KeyCode::Left => (at + n - 1) % n,
        KeyCode::Home => 0,
        KeyCode::End => n - 1,
        KeyCode::Char(c) if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
            let begins = |s: &String| {
                let first = s.chars().next();
                first.is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
            };
            let next = (1..=n).map(|by| (at + by) % n);
            next.into_iter()
                .find(|i| begins(&choices[*i]))
                .unwrap_or(at)
        }
        _ => at,
    }
}

const WIDTH: u16 = 76;
/// Columns of the labels before the lines.
const LABEL: usize = 16;
/// A longer error is cut after these.
const NOTE_ROWS: usize = 3;

/// The rows of the texts in a room of `room` rows, where all else takes
/// `taken`: the highest gives first, and each keeps one.
fn fit(mut rows: Vec<usize>, taken: usize, room: usize) -> Vec<usize> {
    while taken + rows.iter().sum::<usize>() > room {
        match rows.iter_mut().max() {
            Some(most) if *most > 1 => *most -= 1,
            _ => break,
        }
    }
    rows
}

/// The beginning of `text`, in `width` columns at the most.
fn short(text: &str, width: usize) -> String {
    let text = crate::ui::fit_width(text, width);
    text.trim_end().to_string()
}

pub fn render(frame: &mut Frame, form: &mut PluginForm, theme: &Theme) {
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let screen = frame.area();
    let width = screen.width.min(WIDTH);
    let inside = usize::from(width).saturating_sub(2);
    let mut notes = Vec::new();
    if let Some(error) = &form.error {
        notes = crate::dialog::wrap_line(&sanitize(error), inside.saturating_sub(2));
        notes.truncate(NOTE_ROWS);
    }
    let texts = form.fields.iter().filter(|f| f.many_lines());
    let rows: Vec<usize> = texts.map(|f| f.lines.into()).collect();
    // the frame, the label of each field, the buttons
    let taken = 3 + form.fields.len() + notes.len();
    let rows = fit(rows, taken, screen.height.into());
    let height = (taken + rows.iter().sum::<usize>()) as u16;
    let area = crate::dialog::centered(screen, width, height);
    crate::dialog::clear(frame, area);

    let one_line = form.fields.iter().filter(|f| !f.many_lines());
    let label = one_line.map(|f| f.label.width()).max().unwrap_or(0);
    let label = label.min(LABEL).min(inside / 3);
    let mut lines: Vec<Line> = Vec::new();
    let mut on = 0;
    let mut rows = rows.into_iter();
    for (i, (field, value)) in form.fields.iter().zip(&mut form.values).enumerate() {
        let focused = form.at == i;
        let mark = if focused { ">" } else { " " };
        if focused {
            on = lines.len();
        }
        if let Value::Text(text) = value {
            let name = short(&field.label, inside.saturating_sub(2));
            lines.push(Line::from(format!("{mark}{name}")));
            text.set_width(inside.saturating_sub(5));
            let (body, at) = text.lines(rows.next().unwrap_or(1), focused, base);
            if focused {
                on = lines.len() + at;
            }
            lines.extend(body);
            continue;
        }
        let name = crate::ui::fit_width(&field.label, label);
        let mut spans = vec![Span::raw(format!("{mark}{name} │ "))];
        let room = inside.saturating_sub(label + 5);
        match value {
            Value::Choice(at) => {
                let text = short(&field.choices[*at], room.saturating_sub(4));
                let style = match focused {
                    true => base.add_modifier(Modifier::REVERSED),
                    false => base,
                };
                spans.push(Span::styled(format!("< {text} >"), style));
            }
            Value::Line { text, cursor } if focused => {
                let (before, under, after) = crate::server_form::window(text, *cursor, room);
                spans.extend(with_cursor(before, under, after, base));
            }
            // (its start says more than its end)
            Value::Line { text, .. } => spans.push(Span::raw(short(text, room))),
            Value::Text(_) => {}
        }
        lines.push(Line::from(spans));
    }
    lines.extend(notes.into_iter().map(|n| Line::from(format!(" {n}"))));
    if form.on_button() {
        on = lines.len();
    }
    let button = |at: usize, text: &str| {
        let style = match form.at == at {
            true => base.add_modifier(Modifier::REVERSED),
            false => base,
        };
        Span::styled(format!("[ {text} ]"), style)
    };
    let gap = || Span::raw("  ");
    lines.push(Line::from(vec![
        gap(),
        button(form.run_button(), form.verb),
        gap(),
        button(form.cancel_button(), t("취소", "Cancel")),
    ]));

    let verb = form.verb;
    let to_button = crate::tr!(
        "Enter {verb} 버튼으로 · Tab 다음 칸 · Esc 닫기(글은 남음)",
        "Enter to the button · Tab next · Esc close (text kept)"
    );
    let hint = match (form.on_button(), form.on_text()) {
        (true, _) => t(
            "Enter 누르기 · ←→ 다른 버튼 · Esc 닫기(글은 남음)",
            "Enter press · ←→ other button · Esc close (text kept)",
        ),
        (_, None) => t(
            "←→ 고르기 · Tab 다음 칸 · Esc 닫기(글은 남음)",
            "←→ choose · Tab next · Esc close (text kept)",
        ),
        (_, Some(false)) => &to_button,
        (_, Some(true)) => t(
            "Enter 줄바꿈 · Tab 다음 칸 · Esc 닫기(글은 남음)",
            "Enter new line · Tab next · Esc close (text kept)",
        ),
    };
    let frame_style = crate::dialog::frame_style(theme);
    let edge = |text: &str| {
        let text = short(text, inside.saturating_sub(2));
        Span::styled(format!(" {text} "), frame_style)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(frame_style)
        .title(edge(&sanitize(&form.title)))
        .title_bottom(edge(hint))
        .style(base);
    // a screen too low for all keeps what the keys go to
    let shown = usize::from(area.height).saturating_sub(2).max(1);
    let skip = (on + 1).saturating_sub(shown);
    let text = Paragraph::new(lines)
        .block(block)
        .style(base)
        .scroll((skip as u16, 0));
    frame.render_widget(text, area);
}

#[cfg(test)]
mod tests;
