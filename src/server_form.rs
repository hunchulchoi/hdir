//! The add / edit form of an ssh `Host` (HDIR-307): five fields, never a
//! password. Pure state and drawing; `app/server_glue.rs` reads and writes.

use std::path::PathBuf;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ssh_edit::{self, Fields};
use crate::theme::Theme;

/// What the form changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Add,
    Edit {
        name: String,
        file: PathBuf,
        /// The file as it was read for the form.
        seen: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    None,
    Cancel,
    Save(Fields),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerForm {
    pub target: Target,
    values: [String; 5],
    /// The values it opened with.
    opened: [String; 5],
    cursors: [usize; 5],
    pub field: usize,
    /// Why it was not saved; stays until the text changes.
    pub error: Option<String>,
    /// A save is under way.
    pub saving: bool,
    /// The save takes too long to be waited for: Esc works again.
    pub stuck: bool,
}

const LABELS: usize = 5;

fn label(i: usize) -> &'static str {
    let t = crate::i18n::t;
    [
        t("이름 (Host)", "Name (Host)"),
        t("주소 (HostName)", "Address (HostName)"),
        t("사용자 (User)", "User (User)"),
        t("포트 (Port)", "Port (Port)"),
        t("키 파일 (IdentityFile)", "Key file (IdentityFile)"),
    ][i]
}

impl ServerForm {
    pub fn new(target: Target, f: Fields) -> Self {
        let values = [f.name, f.address, f.user, f.port, f.key];
        let cursors = std::array::from_fn(|i| values[i].chars().count());
        ServerForm {
            target,
            opened: values.clone(),
            values,
            cursors,
            field: 0,
            error: None,
            saving: false,
            stuck: false,
        }
    }

    pub fn value(&self, i: usize) -> &str {
        &self.values[i]
    }

    /// The cursor is before the first character of its field.
    pub fn at_start(&self) -> bool {
        self.cursors[self.field] == 0
    }

    /// Something was typed that is not saved.
    pub fn changed(&self) -> bool {
        self.values != self.opened
    }

    fn step(&mut self, by: usize) {
        self.field = (self.field + by) % LABELS;
    }

    /// Say why not, on the field it is about.
    fn save(&mut self) -> Event {
        let v: [String; 5] = std::array::from_fn(|i| self.values[i].trim().to_string());
        let [name, address, user, port, key] = v;
        let fields = Fields {
            name,
            address,
            user,
            port,
            key,
        };
        match ssh_edit::validate(&fields) {
            Ok(()) => Event::Save(fields),
            Err((field, why)) => {
                self.field = field;
                self.error = Some(why);
                Event::None
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Event {
        // (while saving nothing is taken: what was typed stays for a
        // refusal. A save that hangs can be left.)
        if key.code == KeyCode::Esc && (!self.saving || self.stuck) {
            return Event::Cancel;
        }
        if self.saving {
            return Event::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.step(1),
            KeyCode::BackTab | KeyCode::Up => self.step(LABELS - 1),
            KeyCode::Enter if self.field + 1 < LABELS => self.step(1),
            KeyCode::Enter => return self.save(),
            KeyCode::Char('s') if ctrl => return self.save(),
            _ => self.input(key),
        }
        Event::None
    }

    /// A key or a pasted character for the field under the cursor.
    pub fn input(&mut self, key: KeyEvent) {
        let i = self.field;
        let before = self.values[i].clone();
        crate::dialog::input_key(&mut self.values[i], &mut self.cursors[i], key);
        if self.values[i] != before {
            self.error = None;
        }
    }
}

/// A longer error is cut after these.
const NOTE_ROWS: usize = 6;
const WIDTH: u16 = 72;

/// The part of `value` that fits `room` columns with the cursor in it: what
/// is before the cursor, the cell under it, what is after.
pub(crate) fn window(value: &str, cursor: usize, room: usize) -> (String, String, String) {
    let chars: Vec<char> = value.chars().collect();
    let width = |c: &char| c.width().unwrap_or(0);
    let under = chars.get(cursor).copied().unwrap_or(' ');
    let mut used = width(&under).max(1);
    let mut from = cursor.min(chars.len());
    while from > 0 && used + width(&chars[from - 1]) <= room {
        from -= 1;
        used += width(&chars[from]);
    }
    let next = (cursor + 1).min(chars.len());
    let mut end = next;
    while end < chars.len() && used + width(&chars[end]) <= room {
        used += width(&chars[end]);
        end += 1;
    }
    let before = chars[from..cursor.min(chars.len())].iter().collect();
    (before, under.to_string(), chars[next..end].iter().collect())
}

pub fn render(frame: &mut Frame, form: &ServerForm, theme: &Theme) {
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let width = frame.area().width.min(WIDTH);
    let note = if form.saving {
        Some(if form.stuck {
            crate::i18n::t(
                "저장이 끝나지 않음 · Esc 닫기",
                "The save has not finished · Esc close",
            )
            .to_string()
        } else {
            crate::i18n::t("저장 중…", "Saving…").to_string()
        })
    } else {
        form.error.as_deref().map(crate::search_view::clean)
    };
    let note = note.map_or_else(Vec::new, |n| {
        let mut rows = crate::dialog::wrap_line(&n, (width as usize).saturating_sub(3));
        rows.truncate(NOTE_ROWS);
        rows
    });
    let height = LABELS + 3 + note.len().max(1);
    let area = crate::dialog::centered(frame.area(), width, frame.area().height.min(height as u16));
    crate::dialog::clear(frame, area);
    let title = match form.target {
        Target::Add => crate::i18n::t("서버 추가", "Add server"),
        Target::Edit { .. } => crate::i18n::t("서버 편집", "Edit server"),
    };
    let hint = crate::i18n::t(
        "Enter 다음/저장 · Tab 전환 · Ctrl+S 저장 · Esc 취소",
        "Enter next/save · Tab switch · Ctrl+S save · Esc cancel",
    );
    let inside = (area.width as usize).saturating_sub(2);
    let frame_style = crate::dialog::frame_style(theme);
    let edge = |text: &str| {
        let text = crate::ui::tail_width(&format!(" {text} "), inside);
        Span::styled(text, frame_style)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(frame_style)
        .title(edge(title))
        .title_bottom(edge(hint))
        .style(base);
    let label_w = (0..LABELS).map(|i| label(i).width()).max().unwrap_or(0);
    let room = inside.saturating_sub(label_w + 3);
    let mut lines: Vec<Line> = (0..LABELS)
        .map(|i| {
            let pad = " ".repeat(label_w - label(i).width());
            let mut spans = vec![Span::raw(format!(" {}{pad} ", label(i)))];
            if i == form.field {
                let (before, under, after) = window(&form.values[i], form.cursors[i], room);
                let cursor = base.add_modifier(Modifier::REVERSED);
                spans.extend([
                    Span::raw(before),
                    Span::styled(under, cursor),
                    Span::raw(after),
                ]);
            } else {
                spans.push(Span::raw(crate::ui::tail_width(&form.values[i], room)));
            }
            Line::from(spans)
        })
        .collect();
    lines.push(Line::default());
    lines.extend(note.into_iter().map(|row| Line::from(format!(" {row}"))));
    // a low screen keeps the field typed into
    let shown = (area.height as usize).saturating_sub(2);
    let skip = (form.field + 1).saturating_sub(shown.max(1));
    let text = Paragraph::new(lines)
        .block(block)
        .style(base)
        .scroll((skip as u16, 0));
    frame.render_widget(text, area);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(f: &mut ServerForm, code: KeyCode) -> Event {
        f.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(f: &mut ServerForm, s: &str) {
        for c in s.chars() {
            press(f, KeyCode::Char(c));
        }
    }

    #[test]
    fn enter_moves_down_and_saves_on_the_last_field() {
        let mut f = ServerForm::new(Target::Add, Fields::default());
        typed(&mut f, "web");
        press(&mut f, KeyCode::Enter);
        typed(&mut f, " w.example ");
        for _ in 0..3 {
            assert_eq!(press(&mut f, KeyCode::Enter), Event::None);
        }
        let want = Fields {
            name: "web".into(),
            address: "w.example".into(),
            ..Fields::default()
        };
        assert_eq!(press(&mut f, KeyCode::Enter), Event::Save(want.clone()));
        // Ctrl+S saves from any field
        press(&mut f, KeyCode::Up);
        let s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert_eq!(f.key(s), Event::Save(want));
        assert_eq!(press(&mut f, KeyCode::Esc), Event::Cancel);
    }

    #[test]
    fn a_wrong_value_stays_with_the_cursor_on_it() {
        let mut f = ServerForm::new(Target::Add, Fields::default());
        typed(&mut f, "web");
        press(&mut f, KeyCode::BackTab);
        press(&mut f, KeyCode::BackTab);
        typed(&mut f, "99999");
        press(&mut f, KeyCode::Tab);
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.field, 3);
        assert!(f.error.is_some());
        press(&mut f, KeyCode::Backspace);
        assert!(f.error.is_none());
    }

    #[test]
    fn while_saving_no_key_does_anything() {
        let mut f = ServerForm::new(Target::Add, Fields::default());
        typed(&mut f, "web");
        f.saving = true;
        typed(&mut f, "x");
        assert_eq!(press(&mut f, KeyCode::Enter), Event::None);
        // (what was typed would be lost)
        assert_eq!(press(&mut f, KeyCode::Esc), Event::None);
        f.saving = false;
        assert_eq!(f.value(0), "web");
    }

    fn drawn(f: &ServerForm, w: u16, h: u16) -> String {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|frame| render(frame, f, &theme)).unwrap();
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
    fn the_five_fields_are_drawn_and_a_long_value_keeps_its_cursor_in_view() {
        let fields = Fields {
            name: "web".into(),
            address: "w.example".into(),
            user: "me".into(),
            port: "22".into(),
            key: format!("/{}/키 파일", "very-long".repeat(12)),
        };
        let mut f = ServerForm::new(Target::Add, fields);
        f.field = 4;
        let shown = crate::i18n::with_lang(crate::i18n::Lang::Ko, || drawn(&f, 80, 14));
        for want in [
            "서버 추가",
            "이름 (Host)",
            "web",
            "w.example",
            "User",
            "22",
            "키 파일",
            "IdentityFile",
            "Esc",
        ] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
        // narrow and low screens do not panic
        for (w, h) in [(20, 5), (1, 1), (40, 3)] {
            drawn(&f, w, h);
        }
    }
    #[test]
    fn a_long_error_is_shown_from_its_first_word_to_its_last() {
        let mut f = ServerForm::new(Target::Add, Fields::default());
        f.error = Some(format!("BEGIN {}END", "word ".repeat(30)));
        let shown = drawn(&f, 80, 24);
        assert!(shown.contains("BEGIN") && shown.contains("END"), "{shown}");
    }
}
