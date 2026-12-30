//! The window's paste key in the text fields of hdir (HDIR-552). A terminal
//! types a paste as keys; the window has the text as a whole, so a line end
//! in it never answers or sends anything.

use super::*;

/// The most characters for a filter or a search: each is typed, and the whole
/// list is looked through for each. (No name of a file is longer.)
const MOST_TO_FIND: usize = 255;
/// For a command, a path or a name, where nothing is looked through.
const MOST_OF_LINE: usize = 4_000;
/// For the value of an `.env` entry: a key or a certificate in one line.
const MOST_OF_VALUE: usize = 16_000;

/// What the text of the clipboard was asked for, to know it again by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PasteTo {
    /// The shell, the work box or a plugin's form: when it began.
    Whole(Instant),
    /// A text field of hdir.
    Field(FieldAt),
}

/// Where the field is that takes the letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FieldAt {
    /// [`App::windows_in_the_way`].
    windows: u32,
    dialog: Option<std::mem::Discriminant<PendingAction>>,
    /// They have one bit there.
    forms: [bool; 3],
    tool: Option<crate::toolwin::Kind>,
    panel: usize,
}

/// `text` as one line: the ends of its lines and its tabs part words, and
/// nothing is in it that does not show.
fn one_line(text: &str) -> String {
    let text = text.trim_matches(['\r', '\n']).replace("\r\n", "\n");
    let blank = |c| matches!(c, '\n' | '\r' | '\t');
    crate::search_view::only_seen(&text.replace(blank, " "))
}

impl App {
    /// The window's paste key has somewhere to go.
    pub fn takes_clipboard(&self) -> bool {
        self.takes_theme() || self.paste_to().is_some()
    }

    pub(super) fn paste_to(&self) -> Option<PasteTo> {
        if self.wants_paste() {
            return self.typed_into_since().map(PasteTo::Whole);
        }
        // (a shell that has ended waits for any key to close)
        let shell = self.shell_takes_keys() && !self.typing_text() && self.dialog.is_none();
        if self.box_is_open() || shell || !self.takes_text() {
            return None;
        }
        Some(PasteTo::Field(FieldAt {
            windows: self.windows_in_the_way(),
            dialog: (self.dialog.as_ref()).map(|(_, p)| std::mem::discriminant(p)),
            forms: [
                self.git_write.form.is_some(),
                self.cron_form.is_some(),
                self.env_form.is_some(),
            ],
            tool: self.tool_open(),
            panel: self.active,
        }))
    }

    pub(super) fn most_to_paste(&self) -> usize {
        if self.cmdline.is_some() {
            MOST_OF_LINE
        } else if self.filter_input.is_some() {
            MOST_TO_FIND
        } else if self.dialog.is_some() {
            MOST_OF_LINE
        } else if self.env_form.is_some() {
            MOST_OF_VALUE
        } else if self.cron_form.is_some() || self.server_ui.form.is_some() {
            MOST_OF_LINE
        } else {
            MOST_TO_FIND
        }
    }

    /// The text goes into the field that has the keys.
    pub(super) fn paste_into_field(&mut self, text: &str) -> bool {
        let now = self.mono_ms();
        if let Some(open) = self.git_write.form.as_mut()
            && self.dialog.is_none()
            && self.cmdline.is_none()
            && self.filter_input.is_none()
        {
            open.form.paste(text, now);
            return true;
        }
        let text = one_line(text);
        let most = self.most_to_paste();
        if text.chars().count() > most {
            self.status = Some(crate::tr!(
                "붙여넣을 글이 너무 김: {most}자까지",
                "The text to paste is too long: {most} characters at the most"
            ));
            return true;
        }
        // (in one step what is long, or looked through a long list for)
        if self.cmdline.is_none()
            && self.dialog.is_none()
            && (self.paste_into_filter(&text) || self.paste_into_env_form(&text))
        {
            return true;
        }
        for event in crate::dropin::keys(&text) {
            // (the field may close: the rest is for nobody)
            if !self.takes_text() {
                break;
            }
            self.a_paste_came();
            self.handle_event(event);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::one_line;

    #[test]
    fn a_text_for_a_field_is_one_line_without_controls() {
        assert_eq!(one_line("a b\r\n"), "a b");
        assert_eq!(one_line("\n한글\tb\r\nc\rd\ne\n\n"), "한글 b c d e");
        assert_eq!(one_line("a\u{1b}[31mb\u{7f}\0c"), "a[31mbc");
        assert_eq!(one_line("  a "), "  a ");
        // (a command that shows other than it runs)
        assert_eq!(one_line("rm \u{202e}txt.a\u{200b}\u{2066}"), "rm txt.a");
    }
}
