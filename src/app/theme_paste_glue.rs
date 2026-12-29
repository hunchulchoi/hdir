//! The window a theme is pasted into (HDIR-507). hdir cannot always read the
//! clipboard the user copied to: there may be no tool for it, and over ssh it
//! is another computer's. The terminal can paste all the same.

use super::*;

/// A paste that comes as keys (Windows, terminals without the paste mode) is
/// over when nothing has come for this long behind a closing bracket.
const QUIET: Duration = Duration::from_millis(300);
/// The same behind anything else: a slow line may stop in the middle. A key
/// that comes even later begins another text.
const LONG_QUIET: Duration = Duration::from_secs(2);

/// The text pasted so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemePaste {
    text: String,
    /// When its last key came; `None` when it came in one piece.
    last_key: Option<Instant>,
    /// It has been given to the import.
    tried: bool,
    /// Why the text before this one, or the clipboard, did not do.
    why: Option<String>,
}

impl ThemePaste {
    fn key(&mut self, c: char, now: Instant) {
        let fresh = self
            .last_key
            .is_none_or(|last| now.saturating_duration_since(last) >= LONG_QUIET);
        if fresh {
            self.text.clear();
        }
        self.last_key = Some(now);
        self.tried = false;
        // (one more than allowed, so that the import says it is too much)
        if self.text.len() <= crate::clipboard::MAX_READ {
            self.text.push(c);
        }
    }

    /// The text to import now, once.
    fn due(&mut self, now: Instant) -> Option<String> {
        if self.tried || self.text.trim().is_empty() {
            return None;
        }
        let quiet = if self.text.trim_end().ends_with(['}', ']']) {
            QUIET
        } else {
            LONG_QUIET
        };
        let over = self
            .last_key
            .is_none_or(|last| now.saturating_duration_since(last) >= quiet);
        self.tried = over;
        over.then(|| self.text.clone())
    }

    fn dialog(&self) -> Dialog {
        let t = crate::i18n::t;
        let mut lines: Vec<String> = Vec::new();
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
        if !self.text.is_empty() {
            let n = self.text.chars().count();
            let got = crate::tr!("받은 글자: {n}", "Characters received: {n}");
            lines.extend([String::new(), got]);
        }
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

    /// A paste now is a theme: its window is open, or the list of themes.
    pub(super) fn takes_theme(&self) -> bool {
        let list = || {
            self.dialog.is_none()
                && self
                    .menu
                    .as_ref()
                    .is_some_and(|m| matches!(m.kind, MenuKind::Theme(_)))
        };
        !self.box_is_open() && (self.theme_paste_is_open() || list())
    }

    pub(super) fn open_theme_paste(&mut self, why: Option<String>) {
        self.show_theme_paste(ThemePaste {
            why,
            ..ThemePaste::default()
        });
    }

    fn show_theme_paste(&mut self, paste: ThemePaste) {
        let dialog = paste.dialog();
        self.dialog = Some((dialog, PendingAction::ThemePaste(Box::new(paste))));
    }

    /// A theme came in one piece.
    pub(super) fn paste_theme(&mut self, text: &str) {
        if self.menu.take().is_some() {
            // (the list shows the theme under its cursor)
            self.apply_theme();
        }
        // (what is too much stays too much)
        let end = text.ceil_char_boundary(crate::clipboard::MAX_READ + 1);
        self.show_theme_paste(ThemePaste {
            text: text[..end].into(),
            ..ThemePaste::default()
        });
        self.tick_theme_paste();
    }

    /// A key while the window is open: a part of a paste, or Esc.
    pub(super) fn theme_paste_key(&mut self, key: KeyEvent) {
        let now = (self.mono)();
        let Some((_, PendingAction::ThemePaste(paste))) = &mut self.dialog else {
            return;
        };
        let chord = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                self.dialog = None;
                return;
            }
            // the terminal has no paste on this key and hands it over
            KeyCode::Char('v' | 'V') if chord => {
                paste.why = Some(
                    crate::i18n::t(
                        "이 터미널에서는 Ctrl+V가 붙여넣기가 아님",
                        "Ctrl+V does not paste in this terminal",
                    )
                    .into(),
                );
            }
            KeyCode::Char(c) if !chord || key.modifiers.contains(KeyModifiers::ALT) => {
                paste.key(c, now);
            }
            KeyCode::Enter => paste.key('\n', now),
            KeyCode::Tab => paste.key('\t', now),
            _ => return,
        }
        let paste = (**paste).clone();
        self.show_theme_paste(paste);
    }

    /// The text is all there, and nothing else is being written: import it.
    pub(super) fn tick_theme_paste(&mut self) -> bool {
        if self.task.is_some() {
            return false;
        }
        let now = (self.mono)();
        let Some((_, PendingAction::ThemePaste(paste))) = &mut self.dialog else {
            return false;
        };
        let Some(text) = paste.due(now) else {
            return false;
        };
        self.import_theme(move || Ok(text));
        true
    }

    /// The import found no theme. `true`: its window says so.
    pub(super) fn no_theme_came(&mut self, why: &NoTheme) -> bool {
        let (NoTheme::Text(text) | NoTheme::Disk(text)) = why;
        if let Some((_, PendingAction::ThemePaste(paste))) = &mut self.dialog {
            let mut paste = (**paste).clone();
            // (keys that came meanwhile are another text)
            if paste.tried {
                paste.text.clear();
                paste.last_key = None;
            }
            paste.why = Some(text.clone());
            self.show_theme_paste(paste);
            return true;
        }
        if matches!(why, NoTheme::Disk(_)) || !self.calm() {
            return false;
        }
        self.open_theme_paste(Some(text.clone()));
        true
    }

    pub(super) fn theme_came(&mut self) {
        if self.theme_paste_is_open() {
            self.dialog = None;
        }
    }
}
