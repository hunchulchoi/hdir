//! The window a theme is pasted into (HDIR-507). hdir cannot always read the
//! clipboard the user copied to: there may be no tool for it, and over ssh it
//! is another computer's. The terminal can paste all the same.

use super::*;

/// A paste that comes as keys (Windows, terminals without the paste mode) is
/// over when nothing has come for this long behind its last bracket.
const QUIET: Duration = Duration::from_millis(300);
/// The same when no bracket is open: it is no theme.
const NO_BRACKET: Duration = Duration::from_secs(2);
/// And while one is open: a slow line stops in the middle.
const OPEN_BRACKET: Duration = Duration::from_secs(5);
/// The window stays this long behind the import and the last key: the end
/// of the paste (an Enter) must not reach the panel.
const LINGER: Duration = Duration::from_secs(1);

/// The text pasted so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemePaste {
    text: String,
    /// Characters that came, also those too many to be kept.
    count: usize,
    /// When its last key came; `None` when it came in one piece.
    last_key: Option<Instant>,
    /// It has been given to the import.
    tried: bool,
    /// And its theme is in.
    done: bool,
    /// Brackets open now, whether inside a string and behind its `\\`.
    open: usize,
    string: bool,
    escaped: bool,
    /// The outermost bracket was closed.
    whole: bool,
    /// Why the text before this one, or the clipboard, did not do.
    why: Option<String>,
}

impl ThemePaste {
    fn because(why: Option<String>) -> Self {
        ThemePaste {
            why,
            ..ThemePaste::default()
        }
    }

    /// How much is kept, and how much came.
    #[cfg(test)]
    pub(super) fn kept(&self) -> (usize, usize) {
        (self.text.len(), self.count)
    }

    pub(super) fn key(&mut self, c: char, now: Instant) {
        self.last_key = Some(now);
        // (white space before the text and behind it is none of it)
        let outside = self.text.is_empty() || self.whole;
        if self.done || outside && c.is_whitespace() {
            return;
        }
        if self.tried {
            *self = ThemePaste {
                last_key: self.last_key,
                ..ThemePaste::because(self.why.take())
            };
        }
        // (more behind the last bracket: still the same text)
        self.whole = false;
        self.count += 1;
        // (one more than allowed, so that the import says it is too much)
        if self.text.len() <= crate::clipboard::MAX_READ {
            self.text.push(c);
        }
        self.look_at(c);
    }

    /// Is `c` the end of the text?
    fn look_at(&mut self, c: char) {
        if self.string {
            match c {
                _ if self.escaped => self.escaped = false,
                '\\' => self.escaped = true,
                '"' => self.string = false,
                _ => {}
            }
            return;
        }
        match c {
            '"' => self.string = true,
            '{' | '[' => self.open += 1,
            '}' | ']' if self.open > 0 => {
                self.open -= 1;
                self.whole = self.open == 0;
            }
            _ => {}
        }
    }

    /// The text to import now, once.
    fn due(&mut self, now: Instant) -> Option<String> {
        if self.tried || self.text.trim().is_empty() {
            return None;
        }
        let quiet = match (self.whole, self.open) {
            (true, _) => QUIET,
            (false, 0) => NO_BRACKET,
            (false, _) => OPEN_BRACKET,
        };
        self.tried = self.quiet_for(quiet, now);
        // (one scheme of a list is copied with its comma)
        let text = self.text.trim_end().trim_end_matches(',');
        self.tried.then(|| text.into())
    }

    fn quiet_for(&self, time: Duration, now: Instant) -> bool {
        self.last_key
            .is_none_or(|last| now.saturating_duration_since(last) >= time)
    }

    fn dialog(&self) -> Dialog {
        let t = crate::i18n::t;
        let mut lines: Vec<String> = Vec::new();
        if self.done {
            let done = t("테마를 가져왔습니다.", "The theme is in.").into();
            lines.push(done);
            return Self::window(lines);
        }
        if let Some(why) = &self.why {
            lines.extend([crate::compare_view::sanitize(why), String::new()]);
        }
        lines.extend([
            t(
                "복사한 테마를 여기에 붙여넣으세요.",
                "Paste the copied theme here.",
            )
            .into(),
            t(
                "맥: Cmd+V · 그 밖: Ctrl+Shift+V 또는 마우스 오른쪽 버튼",
                "Mac: Cmd+V · elsewhere: Ctrl+Shift+V or the right mouse button",
            )
            .into(),
            String::new(),
            t(
                "테마는 windowsterminalthemes.dev에서 Get theme을 누르면 복사됩니다.",
                "Get theme on windowsterminalthemes.dev copies one.",
            )
            .into(),
        ]);
        if self.count > 0 {
            let n = self.count;
            let got = crate::tr!("받은 글자: {n}", "Characters received: {n}");
            lines.extend([String::new(), got]);
        }
        Self::window(lines)
    }

    fn window(lines: Vec<String>) -> Dialog {
        let t = crate::i18n::t;
        Dialog::choice(
            t("테마 붙여넣기", "Paste a theme"),
            lines,
            vec![t("닫기 (Esc)", "Close (Esc)").into()],
        )
        // (none is cut: all of them wrap in a narrow window)
        .cut_lines(vec![usize::MAX])
    }
}

/// Why no theme came of a text.
pub(super) enum NoTheme {
    /// The text is none: another one may be.
    Text(String),
    /// It could not be written down.
    Disk(String),
}

impl App {
    /// The theme window is what is typed into.
    pub(super) fn theme_paste_is_open(&self) -> bool {
        matches!(self.dialog, Some((_, PendingAction::ThemePaste(_))))
    }

    /// The list of themes has the keys.
    fn theme_list_is_open(&self) -> bool {
        self.dialog.is_none()
            && self
                .menu
                .as_ref()
                .is_some_and(|m| matches!(m.kind, MenuKind::Theme(_)))
    }

    /// A paste now is a theme: its window is open, or the list of themes.
    pub(super) fn takes_theme(&self) -> bool {
        !self.box_is_open() && (self.theme_paste_is_open() || self.theme_list_is_open())
    }

    /// The bracket that begins a paste onto the list of themes: the window
    /// takes it and the keys behind it. Their first Enter would choose a
    /// theme, and the rest would be pressed on the panel.
    pub(super) fn theme_list_key(&mut self, key: KeyEvent) -> bool {
        if !matches!(key.code, KeyCode::Char('{' | '[')) || !self.theme_list_is_open() {
            return false;
        }
        self.close_theme_list();
        self.open_theme_paste(None);
        self.theme_paste_key(key);
        true
    }

    /// An Enter has just chosen a theme of the list, faster before `key` than
    /// a hand is: it may be the first of a pasted text. White space behind it
    /// does nothing (nor does an Enter that is held), and the bracket opens
    /// the window.
    pub(super) fn rest_of_theme(&mut self, key: KeyEvent) -> bool {
        let now = (self.mono)();
        let soon = |at| now.saturating_duration_since(at) < super::pasted_glue::TAIL;
        if !self.theme_chosen.take().is_some_and(soon) || !self.calm() {
            return false;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Tab | KeyCode::Char(' ') => self.theme_chosen = Some(now),
            KeyCode::Char('{' | '[') => {
                self.open_theme_paste(None);
                self.theme_paste_key(key);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn close_theme_list(&mut self) {
        if self.menu.take().is_some() {
            // (the list shows the theme under its cursor)
            self.apply_theme();
        }
    }

    pub(super) fn open_theme_paste(&mut self, why: Option<String>) {
        self.show_theme_paste(ThemePaste::because(why));
    }

    fn show_theme_paste(&mut self, paste: ThemePaste) {
        // (it would take the first key)
        self.close_hangul_notice();
        let dialog = paste.dialog();
        self.dialog = Some((dialog, PendingAction::ThemePaste(Box::new(paste))));
    }

    /// What the window shows follows `change`.
    fn with_theme_paste<T>(&mut self, change: impl FnOnce(&mut ThemePaste) -> T) -> Option<T> {
        let Some((dialog, PendingAction::ThemePaste(paste))) = &mut self.dialog else {
            return None;
        };
        let out = change(paste);
        *dialog = paste.dialog();
        Some(out)
    }

    /// A theme came in one piece.
    pub(super) fn paste_theme(&mut self, text: &str) {
        self.close_theme_list();
        // (what is too much stays too much)
        let end = text.ceil_char_boundary(crate::clipboard::MAX_READ + 1);
        self.show_theme_paste(ThemePaste {
            text: text[..end].into(),
            count: text.chars().count(),
            ..ThemePaste::default()
        });
        self.tick_theme_paste();
    }

    /// A key while the window is open: a part of a paste, or Esc.
    pub(super) fn theme_paste_key(&mut self, key: KeyEvent) {
        let now = (self.mono)();
        // (both held are AltGr: a character)
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        let c = match key.code {
            KeyCode::Esc => {
                // (one inside a paste closes nothing)
                if !self.key_is_pasted() {
                    self.dialog = None;
                }
                return;
            }
            // the terminal has no paste on this key and hands it over
            KeyCode::Char('v' | 'V') if ctrl => {
                let why = crate::i18n::t(
                    "이 터미널에서는 Ctrl+V가 붙여넣기가 아님",
                    "Ctrl+V does not paste in this terminal",
                );
                self.with_theme_paste(|paste| paste.why = Some(why.into()));
                return;
            }
            KeyCode::Char(c) if !ctrl => c,
            KeyCode::Enter => '\n',
            KeyCode::Tab => '\t',
            _ => return,
        };
        self.with_theme_paste(|paste| paste.key(c, now));
    }

    /// The text is all there, and nothing else is being written: import it.
    pub(super) fn tick_theme_paste(&mut self) -> bool {
        let now = (self.mono)();
        let busy = self.task.is_some();
        let Some((_, PendingAction::ThemePaste(paste))) = &mut self.dialog else {
            return false;
        };
        if paste.done {
            let over = paste.quiet_for(LINGER, now);
            if over {
                self.dialog = None;
            }
            return over;
        }
        if busy {
            return false;
        }
        let Some(text) = paste.due(now) else {
            return false;
        };
        self.import_theme(true, move || Ok(text));
        true
    }

    /// The import found no theme. `pasted`: it was for the window. `true`:
    /// that says so, or was closed meanwhile.
    pub(super) fn no_theme_came(&mut self, why: &NoTheme, pasted: bool) -> bool {
        let (NoTheme::Text(text) | NoTheme::Disk(text)) = why;
        let told = self.with_theme_paste(|paste| {
            // (what came meanwhile is another text)
            if paste.tried {
                *paste = ThemePaste::default();
            }
            paste.why = Some(text.clone());
        });
        if told.is_some() {
            return true;
        }
        // (Esc has put the text away, but not what is wrong with the disk)
        if pasted {
            return matches!(why, NoTheme::Text(_));
        }
        if matches!(why, NoTheme::Disk(_)) || !self.calm() {
            return false;
        }
        self.open_theme_paste(Some(text.clone()));
        true
    }

    /// The theme is in. The window closes, now or behind the last keys of
    /// the paste; one that holds another text stays.
    pub(super) fn theme_came(&mut self) {
        let now = (self.mono)();
        let Some((_, PendingAction::ThemePaste(paste))) = &mut self.dialog else {
            return;
        };
        if !paste.tried {
            return;
        }
        if paste.last_key.is_none() {
            self.dialog = None;
            return;
        }
        self.with_theme_paste(|paste| {
            paste.done = true;
            paste.last_key = Some(now);
        });
    }
}
