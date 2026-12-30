//! The window's paste key in the text fields of hdir (HDIR-552). A terminal
//! types a paste as keys; the window has the text as a whole, so a line end
//! in it never answers or sends anything.

use super::*;

/// The most characters for a field of one line: each is typed, and a filter
/// looks through its list for each.
const MOST: usize = 2_000;
/// The same for the value of an `.env` entry, which nothing looks through:
/// a key or a certificate in one line is longer than a name.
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
    dialog: Option<std::mem::Discriminant<PendingAction>>,
    cmdline: bool,
    filter: bool,
    forms: [bool; 4],
    page: bool,
    viewer: bool,
    tool: Option<crate::toolwin::Kind>,
    panel: usize,
}

/// `text` as one line: the ends of its lines and its tabs part words, and it
/// has no other control characters.
fn one_line(text: &str) -> String {
    let text = text.trim_matches(['\r', '\n']).replace("\r\n", "\n");
    let blank = |c| matches!(c, '\n' | '\r' | '\t');
    (text.chars().map(|c| if blank(c) { ' ' } else { c }))
        .filter(|c| !c.is_control())
        .collect()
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
            dialog: (self.dialog.as_ref()).map(|(_, p)| std::mem::discriminant(p)),
            cmdline: self.cmdline.is_some(),
            filter: self.filter_input.is_some(),
            forms: [
                self.git_write.form.is_some(),
                self.server_ui.form.is_some(),
                self.cron_form.is_some(),
                self.env_form.is_some(),
            ],
            page: self.palette.is_some() || self.screen.is_some(),
            viewer: self.viewer.is_some(),
            tool: self.tool_open(),
            panel: self.active,
        }))
    }

    /// The text goes into the field that has the keys.
    pub(super) fn paste_into_field(&mut self, text: &str) -> bool {
        let now = self.mono_ms();
        if let Some(open) = self.git_write.form.as_mut()
            && self.dialog.is_none()
        {
            open.form.paste(text, now);
            return true;
        }
        let text = one_line(text);
        let most = match self.env_form.is_some() && self.dialog.is_none() {
            true => MOST_OF_VALUE,
            false => MOST,
        };
        if text.chars().count() > most {
            self.status = Some(crate::tr!(
                "붙여넣을 글이 너무 김: {most}자까지",
                "The text to paste is too long: {most} characters at the most"
            ));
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
    }
}
