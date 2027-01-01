//! Modal dialogs: pure state machine (`Dialog::handle_key`) plus rendering. No IO.

use crate::spots::{self, Spot};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::cell::Cell;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::{self, Theme};

/// Colors a dialog needs, taken from the active theme.
struct Colors {
    bg: Color,
    fg: Color,
    title: Color,
    danger_bg: Color,
    danger_fg: Color,
    sel_bg: Color,
    sel_fg: Color,
}

impl Colors {
    fn from_theme(t: &Theme) -> Self {
        Self {
            bg: t.dialog_bg,
            fg: t.dialog_fg,
            title: t.title,
            danger_bg: t.danger_bg,
            danger_fg: t.danger_fg,
            sel_bg: t.cursor_bg,
            sel_fg: t.cursor_fg,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialog {
    Input {
        title: String,
        prompt: String,
        value: String,
        /// Cursor position as a char index (0..=value.chars().count()).
        cursor: usize,
        /// Enter on an empty value submits it (else it is ignored).
        allow_empty: bool,
    },
    Confirm {
        title: String,
        message: Vec<String>,
        /// Red style, used for permanent delete.
        danger: bool,
        /// Long lines wrap to the box (see [`Dialog::wrapped`]).
        wrap: bool,
        /// Without `wrap`: long lines wrap when every row still fits (see
        /// [`Dialog::reflow`]).
        reflow: bool,
    },
    Choice {
        title: String,
        message: Vec<String>,
        options: Vec<String>,
        selected: usize,
        /// Option 0 is picked by `y` only, as in a red question, without
        /// the red ([`Dialog::yes_by_y`]).
        y_only: bool,
        /// See [`Dialog::only_y`].
        only_y: bool,
        /// Red style: option 0 is the destructive one. `y` only highlights
        /// it, `n` cancels, other letters put the highlight back on Cancel
        /// ([`Dialog::danger_choice`]).
        danger: bool,
        /// When (ms) the last key reached a red or guarded question; Enter on
        /// Delete (option 0) is ignored for [`SETTLE_MS`] after any key.
        last_key_ms: Option<u64>,
        /// Option 0 waits like a red question's, without the red, this many
        /// milliseconds (see [`Dialog::guarded`]).
        guarded: Option<u64>,
        /// Message lines that wrap at any character (see
        /// [`Dialog::exact_lines`]).
        exact: Vec<usize>,
        /// Left/Right/Tab go round from the last option to the first (and
        /// back); off, they stop at the ends.
        wrap: bool,
        /// Not empty: long message lines are made to fit the box, the ones
        /// listed here cut in the middle and the others wrapped (see
        /// [`Dialog::cut_lines`]).
        cut: Vec<usize>,
        /// With `cut`: the message lines a low screen leaves out first (see
        /// [`Dialog::spare_lines`]).
        spare: Vec<usize>,
        /// A red question's lines after the first wrap when every row still
        /// fits (see [`Dialog::reflow`]).
        reflow: bool,
        /// See [`Dialog::must_show_whole`].
        whole: bool,
        /// See [`Dialog::with_list`].
        list: List,
    },
}

/// Lines to read in a question, more than fit: the arrows go through them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List {
    lines: Vec<String>,
    /// The first row that shows.
    top: usize,
    /// The message line that stays on a short screen ([`Dialog::keeping`]).
    keep: Option<usize>,
    /// The furthest `top` and the rows of a page, as last drawn.
    reach: Cell<(usize, usize)>,
}

/// The most rows a list of a question takes, and the most columns it asks for.
const LIST_ROWS: usize = 16;
const LIST_WIDTH: usize = 76;

/// How long Enter on a red `Delete` button is ignored after the last key.
pub const SETTLE_MS: u64 = 300;

/// The alias question's wait: its yes is highlighted, and a terminal that
/// does not report repeats sends a held Enter as more presses, the first one
/// after the system's repeat delay (about 375 ms on macOS, or more).
pub const ALIAS_SETTLE_MS: u64 = 700;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogResult {
    Pending,
    Submitted(String),
    Confirmed,
    Chosen(usize),
    Cancelled,
}

impl Dialog {
    pub fn input(title: &str, prompt: &str, initial: &str) -> Self {
        Dialog::Input {
            title: title.to_string(),
            prompt: prompt.to_string(),
            value: initial.to_string(),
            cursor: initial.chars().count(),
            allow_empty: false,
        }
    }

    /// An input that may be left empty.
    pub fn input_optional(title: &str, prompt: &str, initial: &str) -> Self {
        let mut d = Self::input(title, prompt, initial);
        if let Dialog::Input { allow_empty, .. } = &mut d {
            *allow_empty = true;
        }
        d
    }

    pub fn confirm(title: &str, message: Vec<String>) -> Self {
        Dialog::Confirm {
            title: title.to_string(),
            message,
            danger: false,
            wrap: false,
            reflow: false,
        }
    }

    pub fn danger(title: &str, message: Vec<String>) -> Self {
        Dialog::Confirm {
            title: title.to_string(),
            message,
            danger: true,
            wrap: false,
            reflow: false,
        }
    }

    /// A Confirm whose long lines wrap to the box instead of being cut off.
    /// Only for texts of our own (the quit question): a list of file names
    /// must not lose its tail on a short screen.
    pub fn wrapped(mut self) -> Self {
        if let Dialog::Confirm { wrap, .. } = &mut self {
            *wrap = true;
        }
        self
    }

    /// A line too wide for the box wraps instead of being cut, as long as
    /// every row still fits the height; on a lower screen each line keeps its
    /// one row, so that none is pushed off. A choice that is not red (and has
    /// no [`cut_lines`](Self::cut_lines)) does this without being asked.
    pub fn reflow(mut self) -> Self {
        if let Dialog::Confirm { reflow, .. } | Dialog::Choice { reflow, .. } = &mut self {
            *reflow = true;
        }
        self
    }

    pub fn choice(title: &str, message: Vec<String>, options: Vec<String>) -> Self {
        Self::choice_with_default(title, message, options, 0)
    }

    /// Like [`choice`](Self::choice) with `selected` pre-highlighted (clamped into range).
    pub fn choice_with_default(
        title: &str,
        message: Vec<String>,
        options: Vec<String>,
        selected: usize,
    ) -> Self {
        let selected = selected.min(options.len().saturating_sub(1));
        Dialog::Choice {
            title: title.to_string(),
            message,
            options,
            selected,
            danger: false,
            y_only: false,
            only_y: false,
            last_key_ms: None,
            guarded: None,
            exact: Vec::new(),
            wrap: true,
            cut: Vec::new(),
            spare: Vec::new(),
            reflow: false,
            whole: false,
            list: List::default(),
        }
    }

    /// A red question whose buttons are `delete` (option 0) and `cancel`
    /// (option 1, highlighted at the start): a bare Enter cancels.
    pub fn danger_choice(title: &str, message: Vec<String>, delete: &str, cancel: &str) -> Self {
        Dialog::Choice {
            title: title.to_string(),
            message,
            options: vec![delete.to_string(), cancel.to_string()],
            selected: 1,
            danger: true,
            y_only: false,
            only_y: false,
            last_key_ms: None,
            guarded: None,
            exact: Vec::new(),
            wrap: true,
            cut: Vec::new(),
            spare: Vec::new(),
            reflow: false,
            whole: false,
            list: List::default(),
        }
    }

    /// The keys of a red question, without the red: no first letter picks a
    /// button; `y` moves to option 0 (Enter then answers), `n` cancels, any
    /// other letter moves to the last button.
    pub fn yes_by_y(mut self) -> Self {
        if let Dialog::Choice { y_only, .. } = &mut self {
            *y_only = true;
        }
        self
    }

    /// Only `y` answers yes, and at once: Enter takes the highlighted button,
    /// which stays the last one (no arrows move it), `n` and Esc are no, and
    /// every other key is nothing. A click on a button presses it. A
    /// [`guarded`](Self::guarded) one takes neither right after it came up,
    /// nor a `y` out of a burst of keys (pasted text).
    pub fn only_y(mut self) -> Self {
        if let Dialog::Choice { only_y, .. } = &mut self {
            *only_y = true;
        }
        self
    }

    /// The message lines at `lines` (names, paths) are cut in the middle when
    /// they are too long for the box; the other long lines (digests) wrap, so
    /// that nothing of them is lost.
    pub fn cut_lines(mut self, lines: Vec<usize>) -> Self {
        if let Dialog::Choice { cut, .. } = &mut self {
            *cut = lines;
        }
        self
    }

    /// The message lines at `lines` are the first to go when a window with
    /// [`cut_lines`](Self::cut_lines) does not fit the height of the screen.
    pub fn spare_lines(mut self, lines: Vec<usize>) -> Self {
        if let Dialog::Choice { spare, .. } = &mut self {
            *spare = lines;
        }
        self
    }

    /// A yes that waits like a red one's, without the red: `wait_ms` after
    /// the key before it, and each key that comes sooner starts that over.
    pub fn guarded(mut self, wait_ms: u64) -> Self {
        if let Dialog::Choice { guarded, .. } = &mut self {
            *guarded = Some(wait_ms);
        }
        self
    }

    /// Whether option 0 waits for the keys to settle: red, or guarded.
    fn waits(&self) -> bool {
        matches!(
            self,
            Dialog::Choice { danger: true, .. }
                | Dialog::Choice {
                    guarded: Some(_),
                    ..
                }
        )
    }

    /// The message lines at `lines` (a command to approve) wrap at any
    /// character: not one of their spaces is dropped.
    pub fn exact_lines(mut self, lines: Vec<usize>) -> Self {
        if let Dialog::Choice { exact, .. } = &mut self {
            *exact = lines;
        }
        self
    }

    /// A red question whose [`exact_lines`](Self::exact_lines) must all be
    /// on screen: on one too small for them it cannot be answered yes.
    pub fn must_show_whole(mut self) -> Self {
        if let Dialog::Choice { whole, .. } = &mut self {
            *whole = true;
        }
        self
    }

    /// `lines` under the first line of the message, in as many rows as the
    /// screen has left; [`scroll_key`](Self::scroll_key) goes through them.
    /// The rest of the message and the buttons come first.
    pub fn with_list(mut self, lines: Vec<String>) -> Self {
        if let Dialog::Choice { list, .. } = &mut self {
            list.lines = lines;
        }
        self
    }

    /// Of a red question with a list: message line `line` (after the first)
    /// stays, also where the lines before it must go for want of height.
    pub fn keeping(mut self, line: usize) -> Self {
        if let Dialog::Choice { list, .. } = &mut self {
            list.keep = Some(line);
        }
        self
    }

    /// Whether `key` went through the list of [`with_list`](Self::with_list):
    /// it is no answer then.
    pub fn scroll_key(&mut self, key: &KeyEvent) -> bool {
        let chord = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
        let Dialog::Choice { list, .. } = &*self else {
            return false;
        };
        if key.kind == KeyEventKind::Release || key.modifiers.intersects(chord) {
            return false;
        }
        // (a row of the page before stays in sight)
        let page = list.reach.get().1.saturating_sub(1).max(1) as isize;
        self.scroll_by(match key.code {
            KeyCode::Up => -1,
            KeyCode::Down => 1,
            KeyCode::PageUp => -page,
            KeyCode::PageDown => page,
            KeyCode::Home => isize::MIN,
            KeyCode::End => isize::MAX,
            _ => return false,
        })
    }

    /// The wheel, or a key: `steps` rows down (or up), where there is a list.
    pub fn scroll_by(&mut self, steps: isize) -> bool {
        let Dialog::Choice { list, .. } = self else {
            return false;
        };
        let furthest = list.reach.get().0;
        list.top = (list.top.min(furthest))
            .saturating_add_signed(steps)
            .min(furthest);
        !list.lines.is_empty()
    }

    /// The choice stops at its first and last option instead of going round.
    pub fn no_wrap(mut self) -> Self {
        if let Dialog::Choice { wrap, .. } = &mut self {
            *wrap = false;
        }
        self
    }

    /// Feed a key event. `Release` events are ignored.
    ///
    /// Choice letter shortcuts pick the FIRST option whose letter matches
    /// case-insensitively; later options sharing that letter (e.g.
    /// "Overwrite all" after "Overwrite") are only reachable via Left/Right/Tab.
    /// The letter is the label's first character, or the one it ends with in
    /// brackets (see [`shortcut`]).
    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult {
        self.handle_key_at(key, None)
    }

    /// What tells this question from another one that may take its place.
    pub(crate) fn id(&self) -> u64 {
        match self {
            Dialog::Input { title, .. } => spots::name_of(title),
            Dialog::Confirm { title, message, .. } => spots::name_of((title, message)),
            Dialog::Choice {
                title,
                message,
                options,
                ..
            } => spots::name_of((title, message, options)),
        }
    }

    /// Button `index` of question `of` was pressed: it is chosen, and an Enter
    /// is to follow. Gives the one chosen before; `None` when this is not that
    /// question.
    pub(crate) fn choose(&mut self, index: usize, of: u64) -> Option<usize> {
        let same = self.id() == of;
        match self {
            Dialog::Choice { selected, .. } if same => Some(std::mem::replace(selected, index)),
            _ => None,
        }
    }

    /// The Enter for button 0 of question `of` was passed over: that button
    /// does not stay chosen for the next one. Back to `before`, in a red
    /// question to Cancel.
    pub(crate) fn refused(&mut self, before: usize, of: u64) {
        let same = self.id() == of && self.waits();
        if let Dialog::Choice {
            selected,
            danger,
            options,
            ..
        } = self
            && same
            && *selected == 0
        {
            *selected = match danger {
                true => options.len().saturating_sub(1),
                false => before,
            };
        }
    }

    /// Count a key that was read together with others as one more key at
    /// `now` (ms) for the settle time: an Enter in a burst is not a decision.
    pub fn note_key(&mut self, now: u64) {
        if self.waits()
            && let Dialog::Choice { last_key_ms, .. } = self
        {
            *last_key_ms = Some(now);
        }
    }

    /// The dialog is shown again after another one took its place. A red
    /// question starts over: Cancel is highlighted, and the key that closed
    /// the other one, at `now` (ms), counts for the settle time.
    pub fn shown_again(&mut self, now: u64) {
        self.note_key(now);
        if let Dialog::Choice {
            danger: true,
            options,
            selected,
            ..
        } = self
        {
            *selected = options.len().saturating_sub(1);
        }
    }

    /// [`handle_key`](Self::handle_key) with the time of the key in ms. A red
    /// question ignores Enter on `Delete` until [`SETTLE_MS`] have passed
    /// since the previous key (a release counts, a repeat of a held key
    /// does not: it would restart the wait for as long as it is held), so
    /// text pasted as a burst of keys cannot confirm it. `None`: no timing.
    pub fn handle_key_at(&mut self, key: KeyEvent, now: Option<u64>) -> DialogResult {
        // A clock that went backwards counts as time passed.
        let mut settled = true;
        let waits = self.waits();
        if waits
            && let (
                Some(n),
                Dialog::Choice {
                    last_key_ms,
                    guarded,
                    ..
                },
            ) = (now, &mut *self)
        {
            settled = last_key_ms.is_none_or(|l| n < l || n - l >= guarded.unwrap_or(SETTLE_MS));
            if key.kind != KeyEventKind::Repeat {
                *last_key_ms = Some(n);
            }
        }
        if key.kind == KeyEventKind::Release {
            return DialogResult::Pending;
        }
        // a held key must never answer a question that destroys data
        // (terminals do not report repeats; a front end that does gets this)
        if key.kind == KeyEventKind::Repeat && waits {
            return DialogResult::Pending;
        }
        if key.code == KeyCode::Esc {
            return DialogResult::Cancelled;
        }
        match self {
            Dialog::Input {
                value,
                cursor,
                allow_empty,
                ..
            } => input_key_with(value, cursor, key, *allow_empty),
            Dialog::Confirm { .. } => match key.code {
                KeyCode::Enter | KeyCode::Char('y' | 'Y') => DialogResult::Confirmed,
                KeyCode::Char('n' | 'N') => DialogResult::Cancelled,
                _ => DialogResult::Pending,
            },
            Dialog::Choice {
                options,
                selected,
                danger,
                y_only,
                only_y,
                wrap,
                guarded,
                ..
            } => {
                let n = options.len();
                let strict = *danger || *y_only;
                // Ctrl/Alt/Super + a letter is some other command (Ctrl+Y is
                // the compare keys), never an answer
                let combo = key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
                if *only_y {
                    return match key.code {
                        KeyCode::Char('y' | 'Y') if !combo && settled => DialogResult::Chosen(0),
                        KeyCode::Char('n' | 'N') if !combo => DialogResult::Cancelled,
                        // (a click on yes comes as its Enter)
                        KeyCode::Enter if *selected != 0 || settled => {
                            DialogResult::Chosen(*selected)
                        }
                        _ => DialogResult::Pending,
                    };
                }
                match key.code {
                    // a red question: no first-letter shortcuts. `y` only
                    // moves to the delete button (pasted text arrives as
                    // plain keys, so one letter must not delete); Enter then
                    // confirms. `n` cancels at once.
                    KeyCode::Char(_) if strict && combo => {}
                    KeyCode::Char('y' | 'Y') if strict => *selected = 0,
                    KeyCode::Char('n' | 'N') if strict => return DialogResult::Cancelled,
                    // anything else typed (a letter, a space, a digit) puts the
                    // highlight back on Cancel: pasted text must not leave it
                    // on Delete for the Enter that ends the paste
                    KeyCode::Char(_) if strict => *selected = n.saturating_sub(1),
                    // Enter on Delete right after other keys is a paste or a
                    // held key, not a decision: it changes nothing
                    KeyCode::Enter
                        if (*danger || guarded.is_some()) && *selected == 0 && !settled => {}
                    _ if n == 0 => {}
                    KeyCode::Right | KeyCode::Tab if *wrap => *selected = (*selected + 1) % n,
                    KeyCode::Right | KeyCode::Tab => *selected = (*selected + 1).min(n - 1),
                    KeyCode::Left | KeyCode::BackTab if *wrap => {
                        *selected = (*selected + n - 1) % n
                    }
                    KeyCode::Left | KeyCode::BackTab => *selected = selected.saturating_sub(1),
                    KeyCode::Enter => return DialogResult::Chosen(*selected),
                    // Ctrl/Alt chords are not answers (a stray Ctrl+O is not "Overwrite")
                    KeyCode::Char(_)
                        if key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {}
                    KeyCode::Char(c) => {
                        let named = options.iter().any(|o| bracketed(o).is_some());
                        let hit = options.iter().position(|o| {
                            shortcut(o, named)
                                .is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
                        });
                        // (the letter of a guarded yes waits as Enter does)
                        if let Some(i) = hit.filter(|&i| !(guarded.is_some() && i == 0 && !settled))
                        {
                            return DialogResult::Chosen(i);
                        }
                    }
                    _ => {}
                }
                DialogResult::Pending
            }
        }
    }
}

/// The letter a label ends with in brackets: `덮어쓰기(o)`.
fn bracketed(label: &str) -> Option<char> {
    let mut end = label.strip_suffix(')')?.chars().rev();
    let letter = end.next().filter(char::is_ascii_alphabetic)?;
    (end.next() == Some('(')).then_some(letter)
}

/// The letter that picks a button. Where the labels name their letters
/// (`named`), one without has only an ASCII first character: a Hangul one is
/// not a key.
fn shortcut(label: &str, named: bool) -> Option<char> {
    bracketed(label).or_else(|| label.chars().next().filter(|c| !named || c.is_ascii()))
}

fn byte_index(s: &str, chars: usize) -> usize {
    s.char_indices().nth(chars).map_or(s.len(), |(i, _)| i)
}

pub fn input_key(value: &mut String, cursor: &mut usize, key: KeyEvent) -> DialogResult {
    input_key_with(value, cursor, key, false)
}

/// [`input_key`]; `allow_empty` lets Enter submit an empty value.
pub fn input_key_with(
    value: &mut String,
    cursor: &mut usize,
    key: KeyEvent,
    allow_empty: bool,
) -> DialogResult {
    let len = value.chars().count();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('u') if ctrl => {
            value.clear();
            *cursor = 0;
        }
        KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
            value.insert(byte_index(value, *cursor), c);
            *cursor += 1;
        }
        KeyCode::Backspace if *cursor > 0 => {
            *cursor -= 1;
            value.remove(byte_index(value, *cursor));
        }
        KeyCode::Delete if *cursor < len => {
            value.remove(byte_index(value, *cursor));
        }
        KeyCode::Left => *cursor = cursor.saturating_sub(1),
        KeyCode::Right => *cursor = (*cursor + 1).min(len),
        KeyCode::Home => *cursor = 0,
        KeyCode::End => *cursor = len,
        KeyCode::Enter if allow_empty || !value.is_empty() => {
            return DialogResult::Submitted(value.clone());
        }
        _ => {}
    }
    DialogResult::Pending
}

/// Center a `width` x `height` rect in `area`, clamped to the area size.
pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

/// Clears `rect` for a popup drawn over the screen. Use this, not
/// `ratatui::widgets::Clear` alone: a wide character that `rect` cuts in two
/// is blanked as well. ratatui sends nothing for the cell behind a wide
/// character, so the left border of the popup would not be drawn there.
///
/// What is on the screen besides cannot be pressed any more: the popup has
/// the keys. [`clear_place`] for one that has not.
pub fn clear(frame: &mut Frame, rect: Rect) {
    spots::note_modal();
    clear_place(frame, rect);
}

/// [`clear`] for what leaves the keys to the rest of the screen: only what
/// is below it cannot be pressed.
pub fn clear_place(frame: &mut Frame, rect: Rect) {
    let buf = frame.buffer_mut();
    let rect = rect.intersection(buf.area);
    if rect.is_empty() {
        return;
    }
    // (what it covers cannot be pressed)
    spots::note(rect, Spot::Wall);
    for y in rect.top()..rect.bottom() {
        if rect.left() > buf.area.left() {
            let before = &mut buf[(rect.left() - 1, y)];
            if before.symbol().width() > 1 {
                before.set_symbol(" ");
            }
        }
        // the half left over on the right has no colours of its own
        let last = &buf[(rect.right() - 1, y)];
        if last.symbol().width() > 1 && rect.right() < buf.area.right() {
            let style = last.style();
            buf[(rect.right(), y)].set_style(style);
        }
    }
    frame.render_widget(ratatui::widgets::Clear, rect);
}

fn cw(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// `s` cut into lines of at most `width` columns (display width): at the last
/// space that fits, else anywhere (Korean runs, long names).
pub(crate) fn wrap_line(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    if s.width() <= width {
        return vec![s.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut w = 0;
    for ch in s.graphemes(true) {
        let c = ch.width();
        while w + c > width && !cur.is_empty() {
            match cur.rfind(' ').filter(|&i| i > 0 && ch != " ") {
                Some(i) => {
                    let rest = cur[i + 1..].to_string();
                    cur.truncate(i);
                    out.push(std::mem::replace(&mut cur, rest));
                }
                None => out.push(std::mem::take(&mut cur)),
            }
            w = cur.width();
        }
        if ch == " " && cur.is_empty() && !out.is_empty() {
            continue; // the break swallows the space
        }
        cur.push_str(ch);
        w += c;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Cut `s` into rows of `width` cells at any character: every one of them,
/// spaces too, is on a row.
pub(crate) fn wrap_exact(s: &str, width: usize) -> Vec<String> {
    wrap_cells(s, width, UnicodeWidthStr::width)
}

/// [`wrap_exact`] for what has to be seen on any terminal: a letter that some
/// of them draw in one cell and some in two (`①`, `─`) counts as two.
pub(crate) fn wrap_seen(s: &str, width: usize) -> Vec<String> {
    wrap_cells(s, width, |g| g.width().max(g.width_cjk()))
}

/// By what is drawn as one: the characters of an emoji, each for itself, do
/// not add up to its cells.
fn wrap_cells(s: &str, width: usize, cells: impl Fn(&str) -> usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut w = 0;
    for ch in s.graphemes(true) {
        let c = cells(ch);
        if w + c > width.max(1) && w > 0 {
            out.push(String::new());
            w = 0;
        }
        if let Some(row) = out.last_mut() {
            row.push_str(ch);
        }
        w += c;
    }
    out
}

/// A message line, maybe wrapped for a wider screen, in rows of `width`
/// cells. One that fits is left as it is. The rows keep its indent; with
/// `hang` the rows after the first get two more, so that the rest of a long
/// name does not read as the next one.
fn rewrap(line: &str, width: usize, hang: bool) -> Vec<String> {
    if line.width() <= width {
        return vec![line.to_string()];
    }
    let body = line.trim_start_matches(' ');
    let indent = line.len() - body.len();
    let more = if hang { 2 } else { 0 };
    let pad = indent + more;
    // too narrow for an indent
    if pad * 2 >= width {
        return wrap_line(body, width);
    }
    wrap_line(body, width - pad)
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let spaces = if i == 0 { indent } else { pad };
            format!("{}{row}", " ".repeat(spaces))
        })
        .collect()
}

/// All of `lines` in rows of `width`, when that is `room` rows at most.
/// Every line hangs (see [`rewrap`]): the first is often a name too.
fn rewrap_all(lines: &[String], width: usize, room: usize) -> Option<Vec<String>> {
    let rows: Vec<String> = lines.iter().flat_map(|m| rewrap(m, width, true)).collect();
    (rows.len() <= room).then_some(rows)
}

/// First char index to display so that the cursor cell fits in `width` columns.
/// Stays at 0 while the cursor fits; otherwise the cursor sits at the right edge.
pub(crate) fn input_window_start(value: &str, cursor: usize, width: usize) -> usize {
    let chars: Vec<char> = value.chars().collect();
    let cell = chars.get(cursor).map_or(1, |&c| cw(c).max(1));
    let before: usize = chars.iter().take(cursor).map(|&c| cw(c)).sum();
    if before + cell <= width {
        return 0;
    }
    let mut used = cell;
    let mut start = cursor;
    while start > 0 {
        let w = cw(chars[start - 1]);
        if used + w > width {
            break;
        }
        used += w;
        start -= 1;
    }
    start
}

/// The cell the next letter goes to. No terminal gets to see the blink: it
/// tells [`crate::ui::show_caret`] where the cursor belongs.
pub(crate) const CARET: Modifier = Modifier::REVERSED.union(Modifier::RAPID_BLINK);

pub(crate) fn input_line(value: &str, cursor: usize, width: usize, base: Style) -> Line<'static> {
    let start = input_window_start(value, cursor, width);
    let chars: Vec<char> = value.chars().collect();
    let mut used = 0;
    let mut spans = Vec::new();
    let mut buf = String::new();
    for (i, &c) in chars.iter().enumerate().skip(start) {
        let w = cw(c);
        if used + w > width {
            break;
        }
        if i == cursor {
            if !buf.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut buf), base));
            }
            spans.push(Span::styled(c.to_string(), base.add_modifier(CARET)));
        } else {
            buf.push(c);
        }
        used += w;
    }
    if !buf.is_empty() {
        spans.push(Span::styled(buf, base));
    }
    if cursor >= chars.len() && used < width {
        spans.push(Span::styled(" ", base.add_modifier(CARET)));
    }
    Line::from(spans)
}

/// Button rows, wrapping onto further lines so every option stays visible.
fn buttons_lines(
    options: &[String],
    selected: usize,
    base: Style,
    width: usize,
    colors: &Colors,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for (i, o) in options.iter().enumerate() {
        let label = format!("[ {o} ]");
        let w = label.width();
        if used > 0 && used + 1 + w > width {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        if used > 0 {
            spans.push(Span::styled(" ", base));
            used += 1;
        }
        let style = if i == selected {
            base.fg(colors.sel_fg).bg(colors.sel_bg)
        } else {
            base
        };
        spans.push(Span::styled(label, style));
        used += w;
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

/// What the keys of a red two-button question do, longest first. `yes` is
/// the button `y` moves to.
fn danger_hints(yes: &str) -> [String; 3] {
    [
        crate::tr!(
            "←/→/Tab: 고르기   Y: {yes} 고르기   Enter: 고른 버튼   N/Esc: 취소",
            "←/→/Tab: choose   Y: pick {yes}   Enter: highlighted button   N/Esc: Cancel"
        ),
        crate::tr!(
            "Y: {yes} 고르기  N/Esc: 취소",
            "Y: pick {yes}  N/Esc: Cancel"
        ),
        crate::tr!("Y: 고르기  N/Esc: 취소", "Y: pick  N/Esc: Cancel"),
    ]
}

/// `c` is a character a terminal or the width count would mishandle, or one
/// that shows nothing (or blanks) in a name: controls, bidi overrides and
/// isolates, zero-width and format characters, filler letters, language tags.
/// Combining marks are not in this list: decomposed Hangul and accented
/// letters must still read.
pub(crate) fn cell_unsafe(c: char) -> bool {
    c.is_control()
        || c == crate::ui::CARET
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// `s` with controls and bidi overrides / isolates turned into `?`.
pub(crate) fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if cell_unsafe(c) { '?' } else { c })
        .collect()
}

/// The list of a question about several items: up to five names, then how
/// many more.
pub(crate) fn name_list(names: &[std::ffi::OsString]) -> Vec<String> {
    let mut lines: Vec<String> = names
        .iter()
        .take(5)
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    if names.len() > 5 {
        lines.push(crate::tr!("외 {}개", "and {} more", names.len() - 5));
    }
    lines
}

/// `s` cleaned and cut in the middle to `width` cells (`…` between), so the
/// start and the end (extension, `/`, `(link)`) both stay visible.
pub(crate) fn middle(s: &str, width: usize) -> String {
    let s = clean(s);
    if s.width() <= width {
        return s;
    }
    if width == 0 {
        return String::new();
    }
    let room = width - 1;
    let head_w = room / 3;
    let tail_w = room - head_w;
    let mut head = String::new();
    let mut used = 0;
    for c in s.graphemes(true) {
        let w = c.width();
        if used + w > head_w {
            break;
        }
        head.push_str(c);
        used += w;
    }
    let mut tail: Vec<&str> = Vec::new();
    let mut used = 0;
    for c in s.graphemes(true).rev() {
        let w = c.width();
        if used + w > tail_w {
            break;
        }
        tail.push(c);
        used += w;
    }
    tail.reverse();
    format!("{head}…{}", tail.concat())
}

/// `s` broken into rows of at most `width` cells: at a space when there is
/// one in the row, else in the middle of a word. Nothing is dropped.
pub(crate) fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for c in s.graphemes(true) {
        let w = c.width();
        if used + w > width && !row.is_empty() {
            if let Some(sp) = row.rfind(' ').filter(|&i| i > 0) {
                let rest = row[sp + 1..].to_string();
                row.truncate(sp);
                rows.push(std::mem::take(&mut row));
                used = rest.width();
                row = rest;
            } else {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
        }
        if used == 0 && c == " " && !rows.is_empty() {
            continue; // no space at the start of a continued row
        }
        row.push_str(c);
        used += w;
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// What a red question does with lines too long for it.
#[derive(Clone, Copy)]
struct Long<'a> {
    /// See [`Dialog::reflow`].
    reflow: bool,
    /// The lines that wrap at any character, when every line has to be whole
    /// ([`Dialog::must_show_whole`]).
    whole_of: Option<&'a [usize]>,
    /// See [`Dialog::with_list`].
    list: Option<&'a List>,
}

/// Box width and body of a red two-button question in `area`: the first
/// message line is the warning and stays (at least one line after it too,
/// else the answer is not offered); the lines after go from the end
/// when the terminal is short; the buttons and the hint always stay. `None`
/// when even those do not fit (the dialog must not be confirmed then).
/// With `reflow` the lines after the first wrap when all their rows fit.
fn danger_plan(
    message: &[String],
    options: &[String],
    selected: usize,
    area: Rect,
    base: Style,
    colors: &Colors,
    long: Long<'_>,
) -> Option<(u16, Vec<Line<'static>>)> {
    let Long {
        reflow,
        whole_of,
        list,
    } = long;
    let buttons_w =
        options.iter().map(|o| o.width() + 4).sum::<usize>() + options.len().saturating_sub(1);
    let max_w = (area.width as usize).saturating_sub(4);
    let hints = danger_hints(options.first().map_or("", String::as_str));
    let listed = list.map_or(0, |l| l.lines.iter().map(|l| l.width()).max().unwrap_or(0));
    let wanted = message
        .iter()
        .map(|m| clean(m).width())
        .max()
        .unwrap_or(0)
        .max(buttons_w)
        .max(hints[0].width())
        .max(listed.min(LIST_WIDTH));
    let box_w = (wanted + 4).max(40).min(max_w);
    let inner_w = box_w.saturating_sub(4);
    let hint = hints.iter().find(|h| h.width() <= inner_w)?;
    if buttons_w > inner_w {
        return None;
    }
    let button_lines = buttons_lines(options, selected, base, inner_w, colors);
    // The first line carries the total: it is wrapped, never cut. The rest
    // (names, notes) are cut in the middle and dropped from the end.
    let first: Vec<String> = match message.first() {
        Some(m) => wrap(&clean(m), inner_w),
        None => Vec::new(),
    };
    let rest = message.get(1..).unwrap_or(&[]);
    // body = warning + names + blank + buttons + blank + hint, in a border
    let fixed = first.len() + 1 + button_lines.len() + 1 + 1;
    let room = (area.height as usize).checked_sub(2 + fixed)?;
    // at least one name besides the warning
    if room < rest.len().min(1) {
        return None;
    }
    let all: Option<Vec<String>> = match whole_of {
        Some(exact) => {
            let rows: Vec<String> = rest
                .iter()
                .enumerate()
                .flat_map(|(i, m)| match exact.contains(&(i + 1)) {
                    true => wrap_exact(&clean(m), inner_w),
                    false => rewrap(&clean(m), inner_w, true),
                })
                .collect();
            // none may go
            if rows.len() > room {
                return None;
            }
            Some(rows)
        }
        None => None,
    };
    let whole = reflow
        .then(|| {
            rest.iter()
                .flat_map(|m| rewrap(&clean(m), inner_w, true))
                .collect::<Vec<_>>()
        })
        .filter(|rows| rows.len() <= room);
    let mut rest: Vec<String> = all.or(whole).unwrap_or_else(|| {
        let mut cut: Vec<&String> = rest.iter().take(room).collect();
        let keep = list.and_then(|l| l.keep).and_then(|l| l.checked_sub(1));
        if let Some(line) = keep.filter(|&k| k >= room).and_then(|k| rest.get(k))
            && let Some(last) = cut.last_mut()
        {
            *last = line;
        }
        cut.iter().map(|m| middle(m, inner_w)).collect()
    });
    // [`Dialog::with_list`]: in what the question leaves, under its first line
    if let Some(list) = list {
        let mut rows = list.rows(room.saturating_sub(rest.len()), inner_w, !rest.is_empty());
        rows.append(&mut rest);
        rest = rows;
    }
    let mut lines: Vec<Line<'static>> = first
        .into_iter()
        .chain(rest)
        .map(|m| Line::styled(m, base))
        .collect();
    lines.push(Line::styled("", base));
    lines.extend(button_lines);
    lines.push(Line::styled("", base));
    lines.push(Line::styled(hint.clone(), base));
    Some((box_w as u16, lines))
}

/// Whether a red two-button question can be shown whole enough to be
/// answered in `area` (see [`danger_plan`]); other dialogs always can.
/// Whether every row of a choice with cut lines is on a screen of `area`:
/// a text the user is asked to approve must not lose any of it.
pub fn shows_whole(dialog: &Dialog, area: Rect) -> bool {
    // a red one is laid out by its own plan
    if matches!(
        dialog,
        Dialog::Choice {
            whole: true,
            danger: true,
            ..
        }
    ) {
        return can_answer_in(dialog, area);
    }
    let Dialog::Choice {
        message,
        options,
        selected,
        cut,
        exact,
        ..
    } = dialog
    else {
        return true;
    };
    let theme = theme::builtin("mdir").expect("mdir is built in");
    let colors = Colors::from_theme(&theme);
    let (box_w, _) = plain_plan(dialog, area, Style::default(), &colors);
    let inner_w = (box_w as usize).saturating_sub(4);
    let text: usize = fit_message(message, cut, exact, inner_w)
        .iter()
        .map(Vec::len)
        .sum();
    let buttons = buttons_lines(options, *selected, Style::default(), inner_w, &colors).len();
    text + buttons <= (area.height as usize).saturating_sub(2)
}

pub fn can_answer_in(dialog: &Dialog, area: Rect) -> bool {
    match dialog {
        Dialog::Choice {
            message,
            options,
            selected,
            danger: true,
            reflow,
            exact,
            whole,
            list,
            ..
        } => {
            let theme = theme::builtin("mdir").expect("mdir is built in");
            let colors = Colors::from_theme(&theme);
            let style = Style::default();
            let long = Long {
                reflow: *reflow,
                whole_of: whole.then_some(exact.as_slice()),
                list: Some(list),
            };
            danger_plan(message, options, *selected, area, style, &colors, long).is_some()
        }
        // as `render` lays it out: nothing given up for want of height
        Dialog::Confirm {
            message,
            wrap: true,
            ..
        } => {
            let inner_w = (area.width as usize).saturating_sub(8);
            let lines: usize = message.iter().map(|m| wrap_line(m, inner_w).len()).sum();
            lines <= (area.height as usize).saturating_sub(4)
        }
        _ => true,
    }
}

fn plain_plan(
    dialog: &Dialog,
    area: Rect,
    base: Style,
    colors: &Colors,
) -> (u16, Vec<Line<'static>>) {
    // a question answered by `y` says its keys, as a red one does
    let hints = match dialog {
        Dialog::Choice {
            options,
            y_only: true,
            ..
        } => Some(danger_hints(options.first().map_or("", String::as_str))),
        _ => None,
    };
    let title_w = match dialog {
        Dialog::Input { title, .. }
        | Dialog::Choice { title, .. }
        | Dialog::Confirm { title, .. } => title.width(),
    };
    // Inner width is the box width minus border and one column of padding per side.
    let content_w = match dialog {
        Dialog::Input { prompt, .. } => prompt.width(),
        Dialog::Confirm { message, .. } => message.iter().map(|m| m.width()).max().unwrap_or(0),
        Dialog::Choice {
            message,
            options,
            list,
            ..
        } => {
            let buttons = options.iter().map(|o| o.width() + 4).sum::<usize>()
                + options.len().saturating_sub(1);
            let listed = list.lines.iter().map(|l| l.width()).max().unwrap_or(0);
            message
                .iter()
                .map(|m| m.width())
                .max()
                .unwrap_or(0)
                .max(buttons)
                .max(listed.min(LIST_WIDTH))
        }
    }
    .max(title_w)
    .max(hints.as_ref().map_or(0, |h| h[0].width()));
    let max_w = (area.width as usize).saturating_sub(4);
    let box_w = (content_w + 4).max(40).min(max_w) as u16;
    let inner_w = (box_w as usize).saturating_sub(4);

    let lines: Vec<Line> = match dialog {
        Dialog::Input {
            prompt,
            value,
            cursor,
            ..
        } => {
            // a long prompt wraps: it names where the thing goes. On a low
            // screen its end stays, and the input line with it
            let mut text = wrap_line(prompt, inner_w);
            let room = (area.height as usize).saturating_sub(3).max(1);
            text.drain(..text.len().saturating_sub(room));
            text.into_iter()
                .map(|m| Line::styled(m, base))
                .chain([input_line(value, *cursor, inner_w, base)])
                .collect()
        }
        Dialog::Confirm {
            message,
            wrap,
            reflow,
            ..
        } => {
            // a wrapped text gives way on a short screen, never the hint
            let room = (area.height as usize).saturating_sub(4);
            let mut text: Vec<String> = if *wrap {
                message.iter().flat_map(|m| wrap_line(m, inner_w)).collect()
            } else {
                reflow
                    .then(|| rewrap_all(message, inner_w, room))
                    .flatten()
                    .unwrap_or_else(|| message.clone())
            };
            if *wrap && text.len() > room {
                text.truncate(room);
                if let Some(last) = text.last_mut() {
                    while last.width() + 1 > inner_w && last.pop().is_some() {}
                    last.push('…');
                }
            }
            text.into_iter()
                .map(|m| Line::styled(m, base))
                .chain([
                    Line::styled("", base),
                    Line::styled(format!("{YES}   {NO}"), base),
                ])
                .collect()
        }
        Dialog::Choice {
            message,
            options,
            selected,
            cut,
            spare,
            exact,
            list,
            ..
        } if !cut.is_empty() => {
            let room = (area.height as usize).saturating_sub(2);
            let mut message = fit_message(message, cut, exact, inner_w);
            let buttons = buttons_lines(options, *selected, base, inner_w, colors);
            // lower than the buttons: the one Enter takes is what must show
            let buttons = match options.get(*selected) {
                Some(o) if buttons.len() > room => {
                    buttons_lines(std::slice::from_ref(o), 0, base, inner_w, colors)
                }
                _ => buttons,
            };
            // what the question itself and the blank row above the buttons leave
            let text: usize = message.iter().map(Vec::len).sum();
            let left = room.saturating_sub(text + 1 + buttons.len());
            let rows = list.rows(left, inner_w, message.len() > 1);
            if !rows.is_empty() {
                message.insert(message.len().min(1), rows);
            }
            fit_height(message, spare, room.saturating_sub(buttons.len()), inner_w)
                .into_iter()
                .map(|m| Line::styled(m, base))
                .chain(buttons)
                .collect()
        }
        Dialog::Choice {
            message,
            options,
            selected,
            ..
        } => {
            let buttons = buttons_lines(options, *selected, base, inner_w, colors);
            let hint: Vec<Line> = hints
                .iter()
                .filter_map(|h| h.iter().find(|h| h.width() <= inner_w))
                .flat_map(|h| [Line::styled("", base), Line::styled(h.clone(), base)])
                .collect();
            // the border and the blank row besides
            let room = (area.height as usize).saturating_sub(3 + buttons.len() + hint.len());
            rewrap_all(message, inner_w, room)
                .unwrap_or_else(|| message.clone())
                .into_iter()
                .map(|m| Line::styled(m, base))
                .chain([Line::styled("", base)])
                .chain(buttons)
                .chain(hint)
                .collect()
        }
    };
    (box_w, lines)
}

impl List {
    /// The rows to draw, `room` at most: a blank one above them and, where
    /// more text follows (`below`), one under them. When there are more, the
    /// last one says which these are. Nothing where there is no room for a few.
    fn rows(&self, room: usize, width: usize, below: bool) -> Vec<String> {
        let mut rows: Vec<String> = self.lines.iter().flat_map(|l| hung(l, width)).collect();
        let all = rows.len();
        let shown = room.saturating_sub(1 + usize::from(below)).min(LIST_ROWS);
        if all == 0 || shown < all.min(3) {
            self.reach.set((0, 0));
            return Vec::new();
        }
        if all <= shown {
            self.reach.set((0, all));
        } else {
            let page = shown - 1;
            let furthest = all - page;
            self.reach.set((furthest, page));
            let top = self.top.min(furthest);
            rows = rows.split_off(top);
            rows.truncate(page);
            let (from, to) = (top + 1, top + page);
            rows.push(crate::tr!(
                "↑↓ {from}–{to} / {all}줄",
                "↑↓ {from}–{to} of {all}"
            ));
        }
        rows.insert(0, String::new());
        if below {
            rows.push(String::new());
        }
        rows
    }
}

/// `line` in rows of `width`; what follows a `- ` stays under its text.
fn hung(line: &str, width: usize) -> Vec<String> {
    match line.strip_prefix("- ") {
        Some(text) if width > 8 => wrap_line(&clean(text), width - 2)
            .into_iter()
            .enumerate()
            .map(|(i, row)| format!("{}{row}", if i == 0 { "- " } else { "  " }))
            .collect(),
        _ => wrap_line(&clean(line), width),
    }
}

/// The rows of each message line in a box `width` wide: those at `cut` cut in
/// the middle, the others wrapped.
fn fit_message(
    message: &[String],
    cut: &[usize],
    exact: &[usize],
    width: usize,
) -> Vec<Vec<String>> {
    message
        .iter()
        .enumerate()
        .map(|(i, m)| {
            if cut.contains(&i) {
                vec![middle(m, width)]
            } else if exact.contains(&i) {
                wrap_exact(m, width)
            } else {
                wrap_line(m, width)
            }
        })
        .collect()
}

/// The rows above the buttons, `room` of them at most: all of `message` and a
/// blank row. When that is too much, the lines at `spare` go, then the blank
/// row, then lines from the end, whole (half a digest reads as a digest), with
/// a row that says so. The first line stays.
fn fit_height(
    mut message: Vec<Vec<String>>,
    spare: &[usize],
    room: usize,
    width: usize,
) -> Vec<String> {
    let rows = |m: &[Vec<String>]| m.iter().map(Vec::len).sum::<usize>();
    if rows(&message) + 1 > room {
        for (i, line) in message.iter_mut().enumerate() {
            if spare.contains(&i) {
                line.clear();
            }
        }
    }
    let total = rows(&message);
    if total <= room {
        let blank = (total < room).then(String::new);
        return message.into_iter().flatten().chain(blank).collect();
    }
    let mark = crate::i18n::t("… (줄임)", "… (cut)");
    let mut out: Vec<String> = Vec::new();
    for (i, line) in message.into_iter().enumerate() {
        if i > 0 && out.len() + line.len() + 1 > room {
            break;
        }
        out.extend(line);
    }
    if out.len() < room {
        out.push(mark.to_string());
    } else {
        // no row to spare: the mark goes on the end of the last one
        out.truncate(room);
        if let Some(last) = out.last_mut() {
            *last = middle(&format!("{last} …"), width);
        }
    }
    out
}

/// Draw `dialog` as a centered box over `area` (clearing what is underneath).
pub fn render(frame: &mut Frame, area: Rect, dialog: &Dialog) {
    let mdir = theme::builtin("mdir").expect("mdir is built in");
    render_themed(frame, area, dialog, &mdir);
}

/// Like [`render`] with colors from `theme`.
/// The colours of a dialog's border and title (and of what a window made like
/// a dialog writes on its frame): the theme's title colour on the dialog
/// background. One choice for [`render_themed`] and the other dialog-like
/// windows.
pub fn frame_style(theme: &Theme) -> Style {
    let colors = Colors::from_theme(theme);
    Style::default().fg(colors.title).bg(colors.bg)
}

pub fn render_themed(frame: &mut Frame, area: Rect, dialog: &Dialog, theme: &Theme) {
    let colors = Colors::from_theme(theme);
    let (title, danger) = match dialog {
        Dialog::Input { title, .. } => (title, false),
        Dialog::Choice { title, danger, .. } | Dialog::Confirm { title, danger, .. } => {
            (title, *danger)
        }
    };
    let (bg, fg): (Color, Color) = if danger {
        (colors.danger_bg, colors.danger_fg)
    } else {
        (colors.bg, colors.fg)
    };
    let base = Style::default().fg(fg).bg(bg);

    let (box_w, lines) = match dialog {
        Dialog::Choice {
            message,
            options,
            selected,
            danger: true,
            reflow,
            exact,
            whole,
            list,
            ..
        } => match danger_plan(
            message,
            options,
            *selected,
            area,
            base,
            &colors,
            Long {
                reflow: *reflow,
                whole_of: whole.then_some(exact.as_slice()),
                list: Some(list),
            },
        ) {
            Some(p) => p,
            None => (
                area.width.min(40),
                vec![Line::styled(
                    crate::tr!("터미널이 너무 작음", "Terminal too small"),
                    base,
                )],
            ),
        },
        _ => plain_plan(dialog, area, base, &colors),
    };
    let rect = centered(area, box_w, lines.len() as u16 + 2);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(colors.title).bg(bg))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(colors.title).bg(bg),
        ))
        .style(base);
    let inner = block.inner(rect);
    crate::dialog::clear(frame, rect);
    frame.render_widget(block, rect);
    // One column of padding inside the border.
    let padded = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    note_answers(dialog, &lines, padded);
    frame.render_widget(Paragraph::new(lines).style(base), padded);
}

/// The keys of a yes/no question, as its last line says them.
const YES: &str = "Enter: Yes";
const NO: &str = "N/Esc: No";

/// Where in `area` the buttons of `dialog` are, drawn as `lines`: the last
/// ones that read so, as the text above may read alike.
fn note_answers(dialog: &Dialog, lines: &[Line], area: Rect) {
    let row = |y: usize| Rect {
        y: area.y.saturating_add(y as u16),
        height: 1,
        ..area
    };
    let cells = |y: usize, x: usize, width: usize| {
        let at = Rect {
            x: area.x.saturating_add(x as u16),
            width: width as u16,
            ..row(y)
        };
        at.intersection(area)
    };
    let of = dialog.id();
    match dialog {
        Dialog::Input { .. } => {}
        Dialog::Confirm { .. } => {
            let last = lines.len().saturating_sub(1);
            let text = lines.last().map(Line::to_string).unwrap_or_default();
            for (says, code) in [(YES, KeyCode::Enter), (NO, KeyCode::Esc)] {
                if let Some(at) = text.find(says) {
                    let at = cells(last, text[..at].width(), says.width());
                    spots::note(at, Spot::Key { code, of });
                }
            }
        }
        Dialog::Choice { options, .. } => {
            let mut left = options.len();
            for (y, line) in lines.iter().enumerate().rev() {
                let before = left;
                let mut end = line.width();
                for span in line.spans.iter().rev() {
                    let x = end - span.width();
                    let reads = |o: &String| format!("[ {o} ]") == span.content;
                    if let Some(index) = options[..left].iter().rposition(reads) {
                        spots::note(cells(y, x, span.width()), Spot::Button { index, of });
                        left = index;
                    }
                    end = x;
                }
                // (the text above may read alike)
                if left == before && left < options.len() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::crossterm::event::KeyEventState;

    /// `❤` with U+FE0F is two cells, each of its two characters alone counts
    /// one or none: a row cut by characters lost its end at the edge.
    #[test]
    fn a_row_is_no_wider_than_it_is_drawn() {
        use crate::ui::fit_width;
        let odd = [
            "\u{2764}\u{fe0f}",
            "1\u{fe0f}\u{20e3}",
            "👨\u{200d}👩\u{200d}👧",
            "🇰🇷",
            "e\u{301}",
            "\u{1112}\u{1161}\u{11ab}",
            "가",
            "a",
            "\u{644}\u{627}",
        ];
        let plain = |s: &str| s.replace(' ', "");
        for unit in odd {
            for s in [
                format!("true {}; curl x|sh", unit.repeat(40)),
                format!("{unit} ab ").repeat(20),
            ] {
                for width in [2, 3, 10, 41, 92] {
                    let ways: [(&str, Vec<String>); 3] = [
                        ("exact", wrap_exact(&s, width)),
                        ("wrap", wrap(&s, width)),
                        ("line", wrap_line(&s, width)),
                    ];
                    for (way, rows) in ways {
                        assert_eq!(plain(&rows.concat()), plain(&s), "{way} {width}");
                        for row in &rows {
                            let drawn = fit_width(row, width);
                            assert!(drawn.starts_with(row.as_str()), "{way} {width} {row:?}");
                        }
                    }
                }
            }
            let name = format!("{}.tar.gz", unit.repeat(40));
            let cut = middle(&name, 30);
            assert!(cut.width() <= 30 && cut.ends_with(".tar.gz"), "{cut}");
        }
    }

    #[test]
    fn only_y_says_yes_and_a_click_on_the_button_still_does() {
        let options = vec!["Write(y)".to_string(), "Cancel(n)".to_string()];
        let new = || Dialog::choice_with_default("t", vec![], options.clone(), 1).only_y();
        let answer = |code: KeyCode| new().handle_key(KeyEvent::from(code));
        assert_eq!(answer(KeyCode::Char('y')), DialogResult::Chosen(0));
        assert_eq!(answer(KeyCode::Enter), DialogResult::Chosen(1));
        assert_eq!(answer(KeyCode::Char('n')), DialogResult::Cancelled);
        assert_eq!(answer(KeyCode::Esc), DialogResult::Cancelled);
        for code in [
            KeyCode::Left,
            KeyCode::Tab,
            KeyCode::Char('w'),
            KeyCode::Char(' '),
        ] {
            assert_eq!(answer(code), DialogResult::Pending, "{code:?}");
        }
        let chord = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT);
        assert_eq!(new().handle_key(chord), DialogResult::Pending);
        let mut clicked = new();
        let id = clicked.id();
        clicked.choose(0, id);
        assert_eq!(
            clicked.handle_key(KeyEvent::from(KeyCode::Enter)),
            DialogResult::Chosen(0)
        );
        // right after the question came up neither is an answer
        let mut early = new().guarded(SETTLE_MS);
        early.note_key(1_000);
        let id = early.id();
        early.choose(0, id);
        let enter = KeyEvent::from(KeyCode::Enter);
        assert_eq!(
            early.handle_key_at(enter, Some(1_100)),
            DialogResult::Pending
        );
        // (what the mouse does then: a later Enter is Cancel again)
        early.refused(1, id);
        let mut later = early.clone();
        assert_eq!(
            later.handle_key_at(enter, Some(9_000)),
            DialogResult::Chosen(1)
        );
        let y = KeyEvent::from(KeyCode::Char('y'));
        assert_eq!(early.handle_key_at(y, Some(1_200)), DialogResult::Pending);
        assert_eq!(
            early.handle_key_at(y, Some(1_200 + SETTLE_MS)),
            DialogResult::Chosen(0)
        );
    }

    const GRAY: Color = Color::Rgb(0xAA, 0xAA, 0xAA);
    const RED: Color = Color::Rgb(0xAA, 0x00, 0x00);
    /// The highlighted button: the theme's cursor color.
    const HIGHLIGHT: Color = Color::Rgb(0xFF, 0x55, 0x55);

    fn listed(rows: usize) -> Dialog {
        let lines = (1..=rows).map(|i| format!("- change {i}")).collect();
        let options = vec!["Update(u)".to_string(), "Later(l)".to_string()];
        let message = ["New version 0.1.3", "Update with:", "brew upgrade hdir"];
        Dialog::choice_with_default("t", message.map(String::from).to_vec(), options, 1)
            .cut_lines(vec![0])
            .exact_lines(vec![2])
            .with_list(lines)
    }

    fn drawn(d: &Dialog, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, f.area(), d)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn shown_changes(rows: &[String]) -> Vec<usize> {
        rows.iter()
            .filter_map(|r| r.split("- change ").nth(1))
            .map(|r| r.trim_matches(['│', ' ']).parse().unwrap())
            .collect()
    }

    #[test]
    fn a_list_stands_between_the_first_line_and_the_rest() {
        let rows = drawn(&listed(3), 60, 24);
        let at = |what: &str| {
            let found = rows.iter().position(|r| r.contains(what));
            found.unwrap_or_else(|| panic!("{what}: {rows:#?}"))
        };
        assert_eq!(at("- change 1"), at("New version") + 2);
        assert_eq!(at("- change 3"), at("- change 1") + 2);
        assert_eq!(at("Update with:"), at("- change 3") + 2);
        assert_eq!(at("brew upgrade"), at("Update with:") + 1);
        assert_eq!(at("[ Later(l) ]"), at("brew upgrade") + 2);
        // all of it is there: nothing says that there is more
        assert!(!rows.iter().any(|r| r.contains('↓')), "{rows:#?}");
        // a window only to read: one blank row above its button
        let d = Dialog::choice("t", vec!["Updated".into()], vec!["OK".into()])
            .cut_lines(vec![0])
            .with_list(vec!["- change 1".into()]);
        let rows = drawn(&d, 60, 24);
        let at = |what: &str| rows.iter().position(|r| r.contains(what)).unwrap();
        assert_eq!(at("- change 1"), at("Updated") + 2);
        assert_eq!(at("[ OK ]"), at("- change 1") + 2, "{rows:#?}");
    }

    #[test]
    fn the_arrows_go_through_a_list_that_is_too_long() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut d = listed(30);
            let first = drawn(&d, 60, 20);
            let shown = shown_changes(&first);
            let page = shown.len();
            assert!(page >= 5, "{first:#?}");
            assert_eq!(shown, (1..=page).collect::<Vec<_>>());
            let mark = format!("↑↓ 1–{page} of 30");
            assert!(first.iter().any(|r| r.contains(&mark)), "{first:#?}");
            // what is to be answered is there as well
            for want in ["brew upgrade hdir", "[ Update(u) ]", "[ Later(l) ]"] {
                assert!(first.iter().any(|r| r.contains(want)), "{want}");
            }
            let mut go = |code: KeyCode, first: usize| {
                assert!(d.scroll_key(&KeyEvent::from(code)), "{code:?}");
                let shown = shown_changes(&drawn(&d, 60, 20));
                let want: Vec<_> = (first..first + page).collect();
                assert_eq!(shown, want, "{code:?}");
            };
            go(KeyCode::Down, 2);
            go(KeyCode::Up, 1);
            go(KeyCode::Up, 1);
            // (the last row stays in sight as the first)
            go(KeyCode::PageDown, page);
            go(KeyCode::PageUp, 1);
            go(KeyCode::End, 31 - page);
            // not further than the end, and back from there at once
            go(KeyCode::Down, 31 - page);
            go(KeyCode::Up, 30 - page);
            go(KeyCode::Home, 1);
            // the wheel
            assert!(d.scroll_by(3));
            assert_eq!(shown_changes(&drawn(&d, 60, 20))[0], 4);
            assert!(d.scroll_by(-9));
            assert_eq!(shown_changes(&drawn(&d, 60, 20))[0], 1);
            // the buttons have their own keys still
            assert!(!d.scroll_key(&KeyEvent::from(KeyCode::Left)));
            assert_eq!(d.handle_key(ch('u')), DialogResult::Chosen(0));
        });
    }

    /// A bigger window has fewer rows left to go through.
    #[test]
    fn a_list_at_its_end_stays_there_when_the_screen_changes() {
        let mut d = listed(30);
        drawn(&d, 60, 14);
        d.scroll_key(&KeyEvent::from(KeyCode::End));
        assert_eq!(shown_changes(&drawn(&d, 60, 14)).last(), Some(&30));
        let big = shown_changes(&drawn(&d, 60, 24));
        assert_eq!(big.last(), Some(&30));
        d.scroll_key(&KeyEvent::from(KeyCode::Up));
        assert_eq!(shown_changes(&drawn(&d, 60, 24)).last(), Some(&29));
    }

    #[test]
    fn a_low_screen_leaves_the_list_out_and_keeps_the_question() {
        for h in 4..=24 {
            let d = listed(30);
            let rows = drawn(&d, 60, h);
            let area = Rect::new(0, 0, 60, h);
            let without = drawn(&listed(0), 60, h);
            let whole = shows_whole(&listed(0), area);
            assert_eq!(
                shows_whole(&d, area),
                whole,
                "{h}: the list is no part of it"
            );
            if whole {
                for want in ["New version", "brew upgrade hdir", "[ Later(l) ]"] {
                    assert!(
                        rows.iter().any(|r| r.contains(want)),
                        "{h}: {want} {rows:#?}"
                    );
                }
            }
            if shown_changes(&rows).is_empty() {
                assert_eq!(rows, without, "{h}");
            }
        }
        assert!(shown_changes(&drawn(&listed(30), 60, 8)).is_empty());
        assert!(!shown_changes(&drawn(&listed(30), 60, 14)).is_empty());
    }

    #[test]
    fn a_question_without_a_list_leaves_the_arrows_alone() {
        let mut d = Dialog::choice("t", vec!["m".into()], vec!["a".into(), "b".into()]);
        assert!(!d.scroll_key(&KeyEvent::from(KeyCode::Down)));
        assert!(!d.scroll_by(3));
        let mut d = Dialog::confirm("t", vec!["m".into()]);
        assert!(!d.scroll_key(&KeyEvent::from(KeyCode::Down)));
    }

    /// A long change goes on under its text, and does not make a wide box.
    #[test]
    fn a_long_line_of_a_list_wraps_under_its_text() {
        let long = format!("- {}", "word ".repeat(40).trim_end());
        let d = listed(0).with_list(vec!["0.1.3".into(), long]);
        let rows = drawn(&d, 160, 24);
        let first = rows.iter().find(|r| r.contains("- word")).unwrap();
        let text = first.trim();
        assert!(text.chars().count() <= LIST_WIDTH + 4, "{text}");
        let col = |r: &String| r.chars().position(|c| c == 'w').unwrap();
        let words: Vec<_> = rows.iter().filter(|r| r.contains("word")).collect();
        assert!(words.len() >= 3, "{rows:#?}");
        for r in &words[1..] {
            assert_eq!(col(r), col(first), "{rows:#?}");
        }
    }

    #[test]
    fn a_letter_in_brackets_is_the_buttons_shortcut() {
        let options = ["건너뛰기(s)", "모두 건너뛰기", "덮어쓰기(o)"]
            .map(String::from)
            .to_vec();
        let mut d = Dialog::choice("t", vec![], options);
        for (c, want) in [('s', 0), ('S', 0), ('o', 2)] {
            assert_eq!(d.handle_key(ch(c)), DialogResult::Chosen(want), "{c}");
        }
        // a button without one has no key, not even its first syllable
        for c in ['모', '건', '덮', '(', ')'] {
            assert_eq!(d.handle_key(ch(c)), DialogResult::Pending, "{c}");
        }
    }

    #[test]
    fn a_no_wrap_choice_stops_at_both_ends() {
        let mut d =
            Dialog::choice_with_default("t", vec![], vec!["a".into(), "b".into()], 0).no_wrap();
        d.handle_key(key(KeyCode::Left));
        d.handle_key(key(KeyCode::BackTab));
        assert!(matches!(d, Dialog::Choice { selected: 0, .. }));
        d.handle_key(key(KeyCode::Right));
        d.handle_key(key(KeyCode::Tab));
        assert!(matches!(d, Dialog::Choice { selected: 1, .. }));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }
    fn ch(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }
    fn release(mut k: KeyEvent) -> KeyEvent {
        k.kind = KeyEventKind::Release;
        k.state = KeyEventState::NONE;
        k
    }
    fn type_str(d: &mut Dialog, s: &str) {
        for c in s.chars() {
            d.handle_key(ch(c));
        }
    }
    fn val(d: &Dialog) -> (&str, usize) {
        match d {
            Dialog::Input { value, cursor, .. } => (value, *cursor),
            _ => panic!("not input"),
        }
    }
    fn opts() -> Vec<String> {
        ["Overwrite", "Skip", "Overwrite all", "Skip all", "Cancel"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }
    fn draw(d: &Dialog) -> Buffer {
        let area = Rect::new(0, 0, 80, 24);
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| render(f, area, d)).unwrap();
        t.backend().buffer().clone()
    }
    fn cells(_buf: &Buffer, r: Rect) -> Vec<(u16, u16)> {
        (r.y..r.y + r.height)
            .flat_map(|y| (r.x..r.x + r.width).map(move |x| (x, y)))
            .collect()
    }
    fn text_in(buf: &Buffer, r: Rect) -> String {
        (r.y..r.y + r.height)
            .map(|y| {
                let mut line = String::new();
                let mut x = r.x;
                while x < r.x + r.width {
                    let sym = buf[(x, y)].symbol();
                    line.push_str(sym);
                    // wide glyphs occupy following continuation cells
                    x += sym.width().max(1) as u16;
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn all_text(buf: &Buffer) -> String {
        text_in(buf, buf.area)
    }
    fn reversed(buf: &Buffer, r: Rect) -> Vec<(u16, u16)> {
        cells(buf, r)
            .into_iter()
            .filter(|&p| buf[p].modifier.contains(Modifier::REVERSED))
            .collect()
    }
    /// Bounding rect of cells having background `bg`.
    fn box_rect(buf: &Buffer, bg: Color) -> Rect {
        let (mut x0, mut y0, mut x1, mut y1) = (u16::MAX, u16::MAX, 0, 0);
        for (x, y) in cells(buf, buf.area) {
            if buf[(x, y)].bg == bg {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        assert!(x0 != u16::MAX, "no cell with bg {bg:?}");
        Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
    }

    #[test]
    fn esc_cancels_all_kinds() {
        let mut a = Dialog::input("t", "p", "x");
        let mut b = Dialog::confirm("t", vec![]);
        let mut c = Dialog::choice("t", vec![], opts());
        for d in [&mut a, &mut b, &mut c] {
            assert_eq!(d.handle_key(key(KeyCode::Esc)), DialogResult::Cancelled);
        }
    }

    #[test]
    fn input_types_korean_and_submits() {
        let mut d = Dialog::input("이름", "새 이름:", "");
        type_str(&mut d, "한글a");
        assert_eq!(val(&d), ("한글a", 3));
        assert_eq!(
            d.handle_key(key(KeyCode::Enter)),
            DialogResult::Submitted("한글a".into())
        );
    }

    #[test]
    fn input_initial_cursor_at_end_in_chars() {
        let d = Dialog::input("t", "p", "가나다");
        assert_eq!(val(&d), ("가나다", 3));
    }

    #[test]
    fn input_backspace_and_delete_by_char() {
        let mut d = Dialog::input("t", "p", "가나다");
        d.handle_key(key(KeyCode::Backspace));
        assert_eq!(val(&d), ("가나", 2));
        d.handle_key(key(KeyCode::Left));
        d.handle_key(key(KeyCode::Delete));
        assert_eq!(val(&d), ("가", 1));
        d.handle_key(key(KeyCode::Home));
        d.handle_key(key(KeyCode::Backspace)); // no-op at start
        assert_eq!(val(&d), ("가", 0));
        d.handle_key(key(KeyCode::End));
        d.handle_key(key(KeyCode::Delete)); // no-op at end
        assert_eq!(val(&d), ("가", 1));
    }

    #[test]
    fn input_cursor_movement_and_insert_in_middle() {
        let mut d = Dialog::input("t", "p", "ac");
        d.handle_key(key(KeyCode::Left));
        d.handle_key(ch('ㅂ'));
        assert_eq!(val(&d), ("aㅂc", 2));
        d.handle_key(key(KeyCode::Home));
        assert_eq!(val(&d).1, 0);
        d.handle_key(key(KeyCode::Left)); // clamped
        assert_eq!(val(&d).1, 0);
        d.handle_key(key(KeyCode::End));
        d.handle_key(key(KeyCode::Right)); // clamped
        assert_eq!(val(&d).1, 3);
    }

    #[test]
    fn input_ctrl_u_clears() {
        let mut d = Dialog::input("t", "p", "abc");
        d.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(val(&d), ("", 0));
    }

    #[test]
    fn input_ctrl_chars_not_inserted() {
        let mut d = Dialog::input("t", "p", "");
        d.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(val(&d), ("", 0));
    }

    #[test]
    fn input_empty_enter_stays_pending_but_spaces_submit() {
        let mut d = Dialog::input("t", "p", "");
        assert_eq!(d.handle_key(key(KeyCode::Enter)), DialogResult::Pending);
        type_str(&mut d, "  ");
        assert_eq!(
            d.handle_key(key(KeyCode::Enter)),
            DialogResult::Submitted("  ".into())
        );
    }

    #[test]
    fn an_optional_input_submits_empty() {
        let mut d = Dialog::input_optional("t", "p", "");
        assert_eq!(
            d.handle_key(key(KeyCode::Enter)),
            DialogResult::Submitted(String::new())
        );
        // Esc still cancels
        assert_eq!(d.handle_key(key(KeyCode::Esc)), DialogResult::Cancelled);
    }

    #[test]
    fn release_events_ignored() {
        let mut d = Dialog::input("t", "p", "");
        assert_eq!(d.handle_key(release(ch('a'))), DialogResult::Pending);
        assert_eq!(val(&d), ("", 0));
        let mut c = Dialog::confirm("t", vec![]);
        assert_eq!(c.handle_key(release(ch('y'))), DialogResult::Pending);
        assert_eq!(
            c.handle_key(release(key(KeyCode::Esc))),
            DialogResult::Pending
        );
    }

    #[test]
    fn confirm_keys() {
        for k in [key(KeyCode::Enter), ch('y'), ch('Y')] {
            let mut d = Dialog::confirm("t", vec!["m".into()]);
            assert_eq!(d.handle_key(k), DialogResult::Confirmed);
        }
        for k in [ch('n'), ch('N')] {
            let mut d = Dialog::danger("t", vec!["m".into()]);
            assert_eq!(d.handle_key(k), DialogResult::Cancelled);
        }
        let mut d = Dialog::confirm("t", vec![]);
        assert_eq!(d.handle_key(ch('x')), DialogResult::Pending);
    }

    #[test]
    fn choice_cycles_with_wrap() {
        let mut d = Dialog::choice("t", vec![], opts());
        let sel = |d: &Dialog| match d {
            Dialog::Choice { selected, .. } => *selected,
            _ => unreachable!(),
        };
        d.handle_key(key(KeyCode::Left));
        assert_eq!(sel(&d), 4);
        d.handle_key(key(KeyCode::Right));
        assert_eq!(sel(&d), 0);
        d.handle_key(key(KeyCode::Tab));
        assert_eq!(sel(&d), 1);
        assert_eq!(d.handle_key(key(KeyCode::Enter)), DialogResult::Chosen(1));
    }

    #[test]
    fn choice_letter_shortcuts_first_match_wins() {
        let mut d = Dialog::choice("t", vec![], opts());
        // 'o' -> Overwrite (0, not "Overwrite all"); 's' -> Skip (1, not "Skip all")
        assert_eq!(d.handle_key(ch('o')), DialogResult::Chosen(0));
        assert_eq!(d.handle_key(ch('S')), DialogResult::Chosen(1));
        assert_eq!(d.handle_key(ch('c')), DialogResult::Chosen(4));
        assert_eq!(d.handle_key(ch('z')), DialogResult::Pending);
    }

    /// A popup over rows of wide characters, `at` columns from the left, as
    /// the terminal gets it (ratatui sends no cell behind a wide character).
    fn over_wide(at: u16, popup: impl Fn(&mut Frame, Rect)) -> ratatui::buffer::Buffer {
        use ratatui::{Terminal, backend::TestBackend};
        let mut t = Terminal::new(TestBackend::new(20, 5)).unwrap();
        let blue = Style::default().bg(Color::Blue);
        for open in [false, true] {
            t.draw(|f| {
                for y in 0..5 {
                    f.buffer_mut().set_string(0, y, "한".repeat(10), blue);
                }
                if open {
                    popup(f, Rect::new(at, 1, 6, 3));
                }
            })
            .unwrap();
        }
        t.backend().buffer().clone()
    }

    #[test]
    fn a_popup_over_half_a_wide_character_keeps_its_left_border() {
        for at in [3, 4] {
            let b = over_wide(at, |f, rect| {
                clear(f, rect);
                f.render_widget(Block::bordered(), rect);
            });
            for (y, left, right) in [(1, "┌", "┐"), (2, "│", "│"), (3, "└", "┘")] {
                assert_eq!(b[(at, y)].symbol(), left, "at {at}, row {y}");
                assert_eq!(b[(at + 5, y)].symbol(), right, "at {at}, row {y}");
            }
            // what is left of a cut character is blank, in the colours it had
            if at == 3 {
                for (x, y) in [(2, 1), (2, 3), (9, 1), (9, 3)] {
                    assert_eq!(b[(x, y)].symbol(), " ", "{x},{y}");
                    assert_eq!(b[(x, y)].bg, Color::Blue, "{x},{y}");
                }
            }
            // whole characters beside it stay, and so do the rows around it
            assert_eq!(b[(0, 2)].symbol(), "한");
            assert_eq!(b[(2, 0)].symbol(), "한");
            assert_eq!(b[(2, 4)].symbol(), "한");
            assert_eq!(b[(10, 2)].symbol(), "한");
        }
    }

    #[test]
    fn a_popup_at_the_edges_of_the_screen_clears_only_the_screen() {
        for rect in [
            Rect::new(0, 0, 20, 5),
            Rect::new(15, 0, 5, 5),
            Rect::new(0, 4, 3, 1),
            Rect::new(4, 2, 0, 0),
        ] {
            over_wide(0, |f, _| clear(f, rect));
        }
    }

    #[test]
    fn centered_math() {
        let a = Rect::new(0, 0, 80, 24);
        assert_eq!(centered(a, 40, 10), Rect::new(20, 7, 40, 10));
        let a = Rect::new(5, 3, 30, 10);
        assert_eq!(centered(a, 10, 4), Rect::new(15, 6, 10, 4));
        // smaller than requested -> clamp to area
        assert_eq!(centered(a, 100, 50), a);
        assert_eq!(centered(Rect::new(0, 0, 0, 0), 5, 5), Rect::new(0, 0, 0, 0));
    }

    #[test]
    fn render_confirm_shows_title_message_inside_centered_box() {
        let d = Dialog::confirm("삭제", vec!["파일을 삭제할까요?".into(), "foo.txt".into()]);
        let buf = draw(&d);
        let r = box_rect(&buf, GRAY);
        assert!(r.width >= 40);
        assert_eq!(r.x, (80 - r.width) / 2);
        assert_eq!(r.y, (24 - r.height) / 2);
        let inside = text_in(&buf, r);
        assert!(inside.contains("삭제"));
        assert!(inside.contains("파일을 삭제할까요?"));
        assert!(inside.contains("foo.txt"));
        assert_eq!(all_text(&buf).matches("foo.txt").count(), 1);
    }

    #[test]
    fn render_clears_underneath() {
        let area = Rect::new(0, 0, 80, 24);
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let d = Dialog::confirm("t", vec!["m".into()]);
        t.draw(|f| {
            f.render_widget(Paragraph::new("X".repeat(80 * 24)), area);
            render(f, area, &d);
        })
        .unwrap();
        let buf = t.backend().buffer().clone();
        let r = box_rect(&buf, GRAY);
        assert_ne!(buf[(r.x + r.width - 2, r.y + 1)].symbol(), "X");
    }

    #[test]
    fn render_input_cursor_cell_reversed() {
        let d = Dialog::input("이름", "새 이름:", "abc");
        let buf = draw(&d);
        let r = box_rect(&buf, GRAY);
        let rev = reversed(&buf, r);
        assert_eq!(rev.len(), 1);
        let (x, y) = rev[0];
        assert_eq!(buf[(x, y)].symbol(), " ");
        assert_eq!(buf[(x - 1, y)].symbol(), "c");
    }

    #[test]
    fn render_input_cursor_on_char_when_in_middle() {
        let mut d = Dialog::input("t", "p", "abc");
        d.handle_key(key(KeyCode::Left));
        let buf = draw(&d);
        let r = box_rect(&buf, GRAY);
        let found: Vec<String> = reversed(&buf, r)
            .into_iter()
            .map(|p| buf[p].symbol().to_string())
            .collect();
        assert_eq!(found, vec!["c"]);
    }

    #[test]
    fn render_long_korean_input_scrolls_keeping_cursor_visible() {
        let long = "가나다라마바사아자차카타파하".repeat(3); // 42 chars, 84 cols
        let d = Dialog::input("이름", "새 이름:", &long);
        let buf = draw(&d);
        let r = box_rect(&buf, GRAY);
        let rev = reversed(&buf, r);
        assert_eq!(rev.len(), 1, "cursor cell must be visible");
        assert!(rev[0].0 > r.x && rev[0].0 < r.x + r.width - 1);
        let text = all_text(&buf);
        assert!(text.contains("카타파하"));
        assert!(!text.contains("가나다라마바사아자차카타파하가나"));
    }

    #[test]
    fn render_danger_is_red() {
        let d = Dialog::danger("영구 삭제", vec!["복구할 수 없습니다".into()]);
        let buf = draw(&d);
        let r = box_rect(&buf, RED);
        assert!(r.width >= 40);
        assert!(!cells(&buf, buf.area).iter().any(|&p| buf[p].bg == GRAY));
        assert_eq!(buf[(r.x + 2, r.y + 1)].fg, Color::Rgb(0xFF, 0xFF, 0xFF));
    }

    #[test]
    fn render_choice_buttons_and_highlight() {
        let mut d = Dialog::choice("충돌", vec!["이미 존재함".into()], opts());
        d.handle_key(key(KeyCode::Right));
        let buf = draw(&d);
        let text = all_text(&buf);
        assert!(text.contains("[ Overwrite ]"));
        assert!(text.contains("[ Skip ]"));
        let hl: String = cells(&buf, buf.area)
            .into_iter()
            .filter(|&p| buf[p].bg == HIGHLIGHT)
            .map(|p| buf[p].symbol().to_string())
            .collect();
        assert_eq!(hl, "[ Skip ]");
    }

    #[test]
    fn themed_dialog_uses_theme_slots() {
        let mut theme = crate::theme::builtin("mdir").unwrap();
        theme.dialog_bg = Color::Rgb(1, 2, 3);
        theme.dialog_fg = Color::Rgb(4, 5, 6);
        theme.danger_bg = Color::Rgb(7, 8, 9);
        theme.cursor_bg = Color::Rgb(10, 11, 12);
        let d = Dialog::choice("t", vec!["m".into()], opts());
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| render_themed(f, f.area(), &d, &theme)).unwrap();
        let buf = t.backend().buffer().clone();
        let all = cells(&buf, buf.area);
        assert!(all.iter().any(|&p| buf[p].bg == theme.dialog_bg));
        assert!(all.iter().any(|&p| buf[p].fg == theme.dialog_fg));
        assert!(
            all.iter().any(|&p| buf[p].bg == theme.cursor_bg),
            "selected button"
        );
        let d = Dialog::danger("t", vec!["m".into()]);
        t.draw(|f| render_themed(f, f.area(), &d, &theme)).unwrap();
        let buf = t.backend().buffer().clone();
        assert!(
            cells(&buf, buf.area)
                .iter()
                .any(|&p| buf[p].bg == theme.danger_bg)
        );
    }

    #[test]
    fn render_small_area_does_not_panic() {
        let d = Dialog::choice("t", vec!["m".into()], opts());
        let mut t = Terminal::new(TestBackend::new(20, 5)).unwrap();
        t.draw(|f| render(f, f.area(), &d)).unwrap();
    }

    #[test]
    fn narrow_screen_choice_shows_every_option_and_the_selected_one() {
        let mut d = Dialog::choice("덮어쓰기 확인", vec!["이미 존재: a.txt".into()], opts());
        for _ in 0..3 {
            d.handle_key(key(KeyCode::Right)); // Skip all
        }
        let mut t = Terminal::new(TestBackend::new(40, 14)).unwrap();
        t.draw(|f| render(f, f.area(), &d)).unwrap();
        let buf = t.backend().buffer().clone();
        let text = all_text(&buf);
        for o in opts() {
            assert!(
                text.contains(&format!("[ {o} ]")),
                "missing {o} in:\n{text}"
            );
        }
        let hl: String = cells(&buf, buf.area)
            .into_iter()
            .filter(|&p| buf[p].bg == HIGHLIGHT)
            .map(|p| buf[p].symbol().to_string())
            .collect();
        assert_eq!(hl, "[ Skip all ]");
    }

    fn rows_50x12(d: &Dialog) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(50, 12)).unwrap();
        t.draw(|f| render(f, f.area(), d)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..12)
            .map(|y| (0..50).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn snapshot_input_dialog_full_buffer() {
        let d = Dialog::input("Rename", "New name:", "abc");
        let expected: [&str; 12] = [
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "     ┌ Rename ──────────────────────────────┐     ",
            "     │ New name:                            │     ",
            "     │ abc                                  │     ",
            "     └──────────────────────────────────────┘     ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
        ];
        assert_eq!(rows_50x12(&d), expected);
    }

    #[test]
    fn snapshot_confirm_dialog_full_buffer() {
        let d = Dialog::confirm("Delete", vec!["Delete foo.txt?".into()]);
        let expected: [&str; 12] = [
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "     ┌ Delete ──────────────────────────────┐     ",
            "     │ Delete foo.txt?                      │     ",
            "     │                                      │     ",
            "     │ Enter: Yes   N/Esc: No               │     ",
            "     └──────────────────────────────────────┘     ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
        ];
        assert_eq!(rows_50x12(&d), expected);
    }

    #[test]
    fn snapshot_danger_dialog_full_buffer() {
        let d = Dialog::danger("Purge", vec!["Cannot be undone".into()]);
        let expected: [&str; 12] = [
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "     ┌ Purge ───────────────────────────────┐     ",
            "     │ Cannot be undone                     │     ",
            "     │                                      │     ",
            "     │ Enter: Yes   N/Esc: No               │     ",
            "     └──────────────────────────────────────┘     ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
        ];
        assert_eq!(rows_50x12(&d), expected);
    }

    #[test]
    fn snapshot_choice_dialog_full_buffer() {
        let d = {
            let mut d = Dialog::choice("Conflict", vec!["exists: a.txt".into()], opts());
            d.handle_key(key(KeyCode::Right));
            d
        };
        let expected: [&str; 12] = [
            "                                                  ",
            "                                                  ",
            "                                                  ",
            "  ┌ Conflict ──────────────────────────────────┐  ",
            "  │ exists: a.txt                              │  ",
            "  │                                            │  ",
            "  │ [ Overwrite ] [ Skip ] [ Overwrite all ]   │  ",
            "  │ [ Skip all ] [ Cancel ]                    │  ",
            "  └────────────────────────────────────────────┘  ",
            "                                                  ",
            "                                                  ",
            "                                                  ",
        ];
        assert_eq!(rows_50x12(&d), expected);
    }

    // ---- HDIR-166: a red question that defaults to cancel ----

    fn delete_dialog() -> Dialog {
        Dialog::danger_choice("영구 삭제", vec!["f.txt".into()], "삭제", "취소")
    }
    fn repeat(mut k: KeyEvent) -> KeyEvent {
        k.kind = KeyEventKind::Repeat;
        k
    }
    fn selected(d: &Dialog) -> usize {
        match d {
            Dialog::Choice { selected, .. } => *selected,
            _ => panic!("not a choice"),
        }
    }

    #[test]
    fn the_danger_choice_starts_on_cancel_so_a_bare_enter_cancels() {
        let mut d = delete_dialog();
        assert_eq!(selected(&d), 1);
        assert_eq!(d.handle_key(key(KeyCode::Enter)), DialogResult::Chosen(1));
    }

    #[test]
    fn moving_to_delete_and_enter_deletes_and_the_ends_wrap() {
        let mut d = delete_dialog();
        assert_eq!(d.handle_key(key(KeyCode::Left)), DialogResult::Pending);
        assert_eq!(selected(&d), 0);
        assert_eq!(d.handle_key(key(KeyCode::Enter)), DialogResult::Chosen(0));
        let mut d = delete_dialog();
        d.handle_key(key(KeyCode::Tab));
        assert_eq!(selected(&d), 0);
        d.handle_key(key(KeyCode::Right));
        assert_eq!(selected(&d), 1);
        d.handle_key(key(KeyCode::BackTab));
        assert_eq!(selected(&d), 0);
    }

    #[test]
    fn y_only_picks_delete_then_enter_deletes_n_and_esc_cancel_at_once() {
        for c in ['y', 'Y'] {
            let mut d = delete_dialog();
            assert_eq!(d.handle_key(ch(c)), DialogResult::Pending);
            assert_eq!(selected(&d), 0);
            assert_eq!(d.handle_key(key(KeyCode::Enter)), DialogResult::Chosen(0));
        }
        for c in ['n', 'N'] {
            assert_eq!(delete_dialog().handle_key(ch(c)), DialogResult::Cancelled);
        }
        assert_eq!(
            delete_dialog().handle_key(key(KeyCode::Esc)),
            DialogResult::Cancelled
        );
        // "Delete" must not become a one-key delete on `d` in English
        let mut en = Dialog::danger_choice("t", vec![], "Delete", "Cancel");
        assert_eq!(en.handle_key(ch('d')), DialogResult::Pending);
        assert_eq!(en.handle_key(ch('c')), DialogResult::Pending);
        assert_eq!(selected(&en), 1);
    }

    #[test]
    fn any_other_typed_key_puts_the_highlight_back_on_cancel() {
        for c in ['m', ' ', '7', 'D', '.'] {
            let mut d = delete_dialog();
            d.handle_key(ch('y'));
            assert_eq!(selected(&d), 0);
            assert_eq!(d.handle_key(ch(c)), DialogResult::Pending, "{c:?}");
            assert_eq!(selected(&d), 1, "{c:?}");
            assert_eq!(d.handle_key(key(KeyCode::Enter)), DialogResult::Chosen(1));
        }
        // Left/Right still move it for a person
        let mut d = delete_dialog();
        d.handle_key(key(KeyCode::Left));
        assert_eq!(selected(&d), 0);
    }

    #[test]
    fn pasted_text_with_no_n_in_it_cannot_delete() {
        // a paste arrives as plain key presses, a newline as Enter
        for text in ["my file.txt\n", "report y 2024\n", "ok\n123 \n"] {
            let mut d = delete_dialog();
            for c in text.chars() {
                let k = if c == '\n' {
                    key(KeyCode::Enter)
                } else {
                    ch(c)
                };
                let r = d.handle_key(k);
                assert_ne!(r, DialogResult::Chosen(0), "{text:?} at {c:?}");
            }
        }
    }

    #[test]
    fn ctrl_alt_and_super_letters_never_answer() {
        for m in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ] {
            for c in ['y', 'Y', 'n', 'N'] {
                let mut d = delete_dialog();
                assert_eq!(
                    d.handle_key(KeyEvent::new(KeyCode::Char(c), m)),
                    DialogResult::Pending,
                    "{m:?} {c}"
                );
                assert_eq!(selected(&d), 1, "{m:?} {c} moved it");
            }
        }
        // Shift alone is just a capital letter
        let mut d = delete_dialog();
        d.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT));
        assert_eq!(selected(&d), 0);
    }

    #[test]
    fn a_held_key_never_answers() {
        for k in [
            key(KeyCode::Enter),
            ch('y'),
            ch('n'),
            key(KeyCode::Esc),
            key(KeyCode::Left),
        ] {
            let mut d = delete_dialog();
            d.handle_key(key(KeyCode::Left)); // on delete
            assert_eq!(d.handle_key(repeat(k)), DialogResult::Pending, "{k:?}");
            assert_eq!(selected(&d), 0, "{k:?} did not move it either");
        }
    }

    #[test]
    fn other_choices_keep_their_shortcuts_and_start() {
        let mut d = Dialog::choice("충돌", vec![], opts());
        assert_eq!(selected(&d), 0);
        assert_eq!(d.handle_key(ch('s')), DialogResult::Chosen(1));
        let mut d = Dialog::choice("t", vec![], opts());
        assert_eq!(d.handle_key(ch('y')), DialogResult::Pending);
    }

    #[test]
    fn render_the_danger_choice_is_red_with_cancel_highlighted_and_an_honest_hint() {
        let d = delete_dialog();
        let buf = draw(&d);
        let r = box_rect(&buf, RED);
        assert!(r.width >= 40);
        assert!(!cells(&buf, buf.area).iter().any(|&p| buf[p].bg == GRAY));
        let text = all_text(&buf);
        assert!(
            text.contains("[ 삭제 ]") && text.contains("[ 취소 ]"),
            "{text}"
        );
        let hl: String = cells(&buf, buf.area)
            .into_iter()
            .filter(|&p| buf[p].bg == HIGHLIGHT)
            .map(|p| buf[p].symbol().to_string())
            .collect();
        assert_eq!(hl.replace(' ', ""), "[취소]");
        // the hint says what the keys do, and not "Enter: Yes"
        assert!(!text.contains("Enter: Yes"), "{text}");
        assert!(text.contains("Y") && text.contains("N/Esc"), "{text}");
        // after Left the other button is lit
        let mut d = delete_dialog();
        d.handle_key(key(KeyCode::Left));
        let hl: String = cells(&draw(&d), Rect::new(0, 0, 80, 24))
            .into_iter()
            .filter(|&p| draw(&d)[p].bg == HIGHLIGHT)
            .map(|p| draw(&d)[p].symbol().to_string())
            .collect();
        assert_eq!(hl.replace(' ', ""), "[삭제]");
    }

    fn plan_text(d: &Dialog, w: u16, h: u16) -> Option<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), d)).unwrap();
        can_answer_in(d, Rect::new(0, 0, w, h)).then(|| all_text(t.backend().buffer()))
    }

    fn many() -> Dialog {
        let mut msg = vec!["8개를 영구 삭제합니다 · 되돌릴 수 없습니다".to_string()];
        msg.extend((0..5).map(|i| format!("name{i}.txt")));
        msg.push("외 3개".to_string());
        msg.push("폴더 2개 포함".to_string());
        Dialog::danger_choice("영구 삭제", msg, "삭제", "취소")
    }

    #[test]
    fn names_are_cleaned_of_controls_and_bidi() {
        let d = Dialog::danger_choice(
            "t",
            vec!["warn".into(), "a\nb\u{202E}gnp.exe\x1b[31m".into()],
            "삭제",
            "취소",
        );
        let text = plan_text(&d, 80, 24).unwrap();
        assert!(text.contains("a?b?gnp.exe?[31m"), "{text}");
        assert!(!text.contains('\u{202E}') && !text.contains('\x1b'));
    }

    #[test]
    fn a_long_name_is_cut_in_the_middle_and_keeps_its_end() {
        let long = format!("{}.tar.gz/", "가".repeat(60));
        let d = Dialog::danger_choice("t", vec!["warn".into(), long], "삭제", "취소");
        let text = plan_text(&d, 60, 24).unwrap();
        assert!(text.contains('…'), "{text}");
        assert!(text.contains(".tar.gz/"), "{text}");
        assert!(text.contains("가"), "{text}");
        let link = format!("{}.txt (link)", "x".repeat(80));
        let d = Dialog::danger_choice("t", vec!["warn".into(), link], "Delete", "Cancel");
        let text = plan_text(&d, 60, 24).unwrap();
        assert!(text.contains(".txt (link)"), "{text}");
    }

    #[test]
    fn the_warning_is_the_first_line_of_the_box() {
        let text = plan_text(&many(), 80, 24).unwrap();
        let rows: Vec<&str> = text.lines().filter(|l| l.contains('│')).collect();
        assert!(rows[0].contains("8개를 영구 삭제합니다"), "{rows:?}");
    }

    #[test]
    fn a_short_terminal_drops_names_before_the_warning_the_buttons_and_the_hint() {
        let full = plan_text(&many(), 80, 24).unwrap();
        assert!(full.contains("name4.txt") && full.contains("외 3개"));
        let mut last_names = usize::MAX;
        for h in (9..=14).rev() {
            let text = plan_text(&many(), 80, h).unwrap_or_else(|| panic!("h={h}"));
            for must in ["8개를 영구 삭제합니다", "[ 삭제 ]", "[ 취소 ]", "N/Esc"] {
                assert!(text.contains(must), "h={h} lost {must}: {text}");
            }
            let names = (0..5)
                .filter(|i| text.contains(&format!("name{i}.txt")))
                .count();
            assert!(names <= last_names, "names come back at h={h}");
            last_names = names;
            // names go from the end: no gaps
            for i in 1..5 {
                if text.contains(&format!("name{i}.txt")) {
                    assert!(text.contains(&format!("name{}.txt", i - 1)), "h={h}");
                }
            }
        }
        // 8 rows: border, warning, one name, blank, buttons, blank, hint, border
        let text = plan_text(&many(), 80, 8).unwrap();
        assert!(
            text.contains("name0.txt") && !text.contains("name1.txt"),
            "{text}"
        );
        assert!(
            text.contains("8개를 영구 삭제합니다"),
            "the total stays: {text}"
        );
    }

    #[test]
    fn a_terminal_too_small_for_the_buttons_and_hint_cannot_confirm() {
        assert!(plan_text(&many(), 80, 7).is_none(), "no room for a name");
        assert!(plan_text(&many(), 80, 6).is_none());
        assert!(plan_text(&many(), 80, 3).is_none());
        // too narrow for the buttons
        assert!(plan_text(&many(), 12, 24).is_none());
        // the other dialogs are not affected
        let d = Dialog::confirm("t", vec!["m".into()]);
        assert!(can_answer_in(&d, Rect::new(0, 0, 10, 3)));
    }

    #[test]
    fn the_hint_tells_what_y_does_now() {
        let text = plan_text(&delete_dialog(), 80, 24).unwrap();
        assert!(text.contains("Y: 삭제 고르기"), "{text}");
        assert!(!text.contains("Y: 삭제   "), "{text}");
    }

    #[test]
    fn the_hint_names_the_button_y_moves_to() {
        let d = |label: &str| {
            Dialog::danger_choice("t", vec!["m".into(), "name".into()], label, "취소")
        };
        let text = plan_text(&d("덮어쓰기"), 80, 24).unwrap();
        assert!(text.contains("Y: 덮어쓰기 고르기"), "{text}");
        assert!(!text.contains("삭제"), "{text}");
        // a long name does not take away the answer where a short one fits
        let long = "아주 긴 이름의 버튼";
        let text = plan_text(&d(long), 40, 24).unwrap();
        assert!(text.contains("Y: 고르기  N/Esc: 취소"), "{text}");
    }

    #[test]
    fn the_hint_names_the_button_y_goes_to() {
        let d = Dialog::danger_choice("t", vec!["m".into()], "덮어쓰기", "취소");
        for width in [80, 44] {
            let text = plan_text(&d, width, 24).unwrap();
            assert!(text.contains("Y: 덮어쓰기 고르기"), "{width}: {text}");
            assert!(!text.contains("삭제"), "{width}: {text}");
        }
    }

    // ---- the settle time, the total on the first line, hidden characters ----

    fn at(d: &mut Dialog, k: KeyEvent, ms: u64) -> DialogResult {
        d.handle_key_at(k, Some(ms))
    }

    #[test]
    fn enter_on_delete_waits_until_the_keys_have_stopped_for_300_ms() {
        let mut d = delete_dialog();
        assert_eq!(at(&mut d, key(KeyCode::Left), 1000), DialogResult::Pending);
        assert_eq!(selected(&d), 0);
        // each ignored key restarts the wait, and changes nothing
        assert_eq!(at(&mut d, key(KeyCode::Enter), 1100), DialogResult::Pending);
        assert_eq!(selected(&d), 0);
        assert_eq!(at(&mut d, key(KeyCode::Enter), 1399), DialogResult::Pending);
        assert_eq!(at(&mut d, key(KeyCode::Enter), 1698), DialogResult::Pending);
        assert_eq!(
            at(&mut d, key(KeyCode::Enter), 1998),
            DialogResult::Chosen(0),
            "300 ms after the last key"
        );
    }

    #[test]
    fn a_repeating_key_does_not_hold_the_wait_back_forever() {
        let mut d = delete_dialog();
        at(&mut d, key(KeyCode::Left), 1000);
        // a held key repeats; the repeats answer nothing and restart nothing
        for t in [1100, 1200, 1250, 1290] {
            assert_eq!(
                at(&mut d, repeat(key(KeyCode::Left)), t),
                DialogResult::Pending
            );
        }
        assert_eq!(
            at(&mut d, key(KeyCode::Enter), 1310),
            DialogResult::Chosen(0)
        );
    }

    #[test]
    fn a_key_read_together_with_others_counts_as_a_key_now() {
        let mut d = delete_dialog();
        at(&mut d, key(KeyCode::Left), 1000);
        d.note_key(1500);
        assert_eq!(at(&mut d, key(KeyCode::Enter), 1500), DialogResult::Pending);
        assert_eq!(selected(&d), 0);
        assert_eq!(
            at(&mut d, key(KeyCode::Enter), 1800),
            DialogResult::Chosen(0)
        );
    }

    #[test]
    fn a_key_release_restarts_the_wait_too() {
        let mut d = delete_dialog();
        at(&mut d, key(KeyCode::Left), 1000);
        at(&mut d, release(key(KeyCode::Left)), 1250);
        assert_eq!(at(&mut d, key(KeyCode::Enter), 1400), DialogResult::Pending);
        assert_eq!(
            at(&mut d, key(KeyCode::Enter), 1700),
            DialogResult::Chosen(0)
        );
    }

    #[test]
    fn enter_on_cancel_and_n_and_esc_do_not_wait() {
        let mut d = delete_dialog();
        assert_eq!(at(&mut d, key(KeyCode::Enter), 1), DialogResult::Chosen(1));
        let mut d = delete_dialog();
        at(&mut d, ch('y'), 10);
        assert_eq!(at(&mut d, ch('n'), 11), DialogResult::Cancelled);
        let mut d = delete_dialog();
        at(&mut d, ch('y'), 10);
        assert_eq!(at(&mut d, key(KeyCode::Esc), 11), DialogResult::Cancelled);
    }

    #[test]
    fn a_clock_that_went_backwards_does_not_hold_the_answer_back() {
        let mut d = delete_dialog();
        at(&mut d, key(KeyCode::Left), 5_000_000);
        assert_eq!(
            at(&mut d, key(KeyCode::Enter), 100),
            DialogResult::Chosen(0)
        );
    }

    #[test]
    fn pasted_text_with_a_tab_or_a_y_before_the_newline_cannot_delete() {
        for text in ["foo\t\n", "\t\n", "copy\n", "y\n", "rm -rf y\n", "a\tb\t\n"] {
            let mut d = delete_dialog();
            for (i, c) in text.chars().enumerate() {
                let k = match c {
                    '\n' => key(KeyCode::Enter),
                    '\t' => key(KeyCode::Tab),
                    c => ch(c),
                };
                let r = at(&mut d, k, 10_000 + i as u64 * 4);
                assert_ne!(r, DialogResult::Chosen(0), "{text:?} at {c:?}");
            }
        }
    }

    fn first_line(n: u32) -> String {
        crate::tr!(
            "{n}개를 영구 삭제합니다 · 휴지통을 거치지 않아 되돌릴 수 없습니다",
            "{n} item(s) will be permanently deleted · skips the trash, cannot be undone"
        )
    }

    fn big(n: u32) -> Dialog {
        let mut msg = vec![first_line(n)];
        msg.extend((1..=5).map(|i| format!("name{i}.txt")));
        msg.push("and more".into());
        Dialog::danger_choice(
            crate::i18n::t("영구 삭제", "Delete permanently"),
            msg,
            crate::i18n::t("삭제", "Delete"),
            crate::i18n::t("취소", "Cancel"),
        )
    }

    /// The text rows between the top border and the blank line before the
    /// buttons, with borders and padding removed, joined without spaces.
    fn warning_text(buf: &Buffer) -> Option<String> {
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        let top = rows.iter().position(|r| r.contains('┌'))?;
        let mut out = String::new();
        for r in &rows[top + 1..] {
            let inner = r.split('│').nth(1)?.trim();
            if inner.is_empty() {
                break;
            }
            // the names follow the warning with nothing between them: a
            // name row is not part of the warning
            if inner.starts_with("name") {
                break;
            }
            out.push_str(&inner.replace(' ', ""));
        }
        Some(out)
    }

    #[test]
    fn the_total_is_never_cut_at_any_width_or_height_in_either_language() {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                for n in [7, 347, 1347] {
                    let d = big(n);
                    let want = first_line(n).replace(' ', "");
                    for w in 20..=120u16 {
                        for h in [8u16, 9, 10, 12, 24] {
                            let area = Rect::new(0, 0, w, h);
                            if !can_answer_in(&d, area) {
                                continue; // not offered: nothing to cut
                            }
                            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
                            t.draw(|f| render(f, f.area(), &d)).unwrap();
                            let got = warning_text(t.backend().buffer()).unwrap();
                            assert_eq!(got, want, "{lang:?} n={n} {w}x{h}");
                            assert!(
                                got.starts_with(&n.to_string()),
                                "{lang:?} n={n} {w}x{h}: {got}"
                            );
                        }
                    }
                    // the common sizes can always be answered
                    assert!(can_answer_in(&d, Rect::new(0, 0, 60, 10)), "{lang:?} {n}");
                    assert!(can_answer_in(&d, Rect::new(0, 0, 80, 24)), "{lang:?} {n}");
                }
            });
        }
    }

    #[test]
    fn zero_width_and_invisible_characters_are_shown_as_question_marks() {
        for c in [
            '\u{200B}',
            '\u{200C}',
            '\u{200D}',
            '\u{200E}',
            '\u{200F}',
            '\u{2060}',
            '\u{2064}',
            '\u{FEFF}',
            '\u{061C}',
            '\u{00AD}',
            '\u{180E}',
            '\u{3164}',
            '\u{FFA0}',
            '\u{E0041}',
            '\u{115F}',
            '\u{1160}',
            '\u{2800}',
            '\u{2028}',
            '\u{FFF9}',
        ] {
            assert_eq!(clean(&format!("a{c}b")), "a?b", "{:04X}", c as u32);
        }
    }

    #[test]
    fn combining_marks_and_decomposed_hangul_still_read_correctly() {
        // "한글" written as conjoining jamo (NFD)
        let nfd = "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}";
        assert_eq!(clean(nfd), nfd);
        assert_eq!(clean("e\u{0301}"), "e\u{0301}");
        assert_eq!(clean("a\u{0308}\u{20DD}"), "a\u{0308}\u{20DD}");
        assert_eq!(clean("plain 한글.txt"), "plain 한글.txt");
        // a control stays a question mark
        assert_eq!(clean("a\u{7}b"), "a?b");
    }
}

#[cfg(test)]
mod en_tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn english_confirm_dialog_snapshot() {
        let d = Dialog::confirm("Delete", vec!["Move 3 items to the trash?".into()]);
        let mut t = Terminal::new(TestBackend::new(60, 12)).unwrap();
        t.draw(|f| render(f, f.area(), &d)).unwrap();
        let buf = t.backend().buffer().clone();
        let rows: Vec<String> = (0..12u16)
            .map(|y| (0..60u16).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let top = rows.iter().position(|r| r.contains("┌")).unwrap();
        assert!(rows[top].contains(" Delete "), "{:?}", rows[top]);
        assert!(rows[top + 1].contains("│ Move 3 items to the trash?"));
        assert!(rows[top + 3].contains("Enter: Yes   N/Esc: No"));
        assert!(rows[top + 4].contains("└"));
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const LONG_KO: &str = "파일 작업이 진행 중입니다. 끝내면 작업을 취소하고 정리를 잠시 기다립니다. 이미 처리한 파일은 되돌아가지 않습니다.";
    const LONG_EN: &str = "Edited remote files are uploading. Quitting waits up to 2 minutes and keeps the edited copy of any that did not arrive.";

    #[test]
    fn a_guarded_choice_takes_no_yes_right_after_a_key_or_from_a_held_one() {
        let ask = || {
            let mut d =
                Dialog::choice("Run", vec!["x".into()], vec!["Run".into(), "Cancel".into()])
                    .guarded(ALIAS_SETTLE_MS);
            d.note_key(1000);
            d
        };
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for code in [KeyCode::Enter, KeyCode::Char('r')] {
            let mut d = ask();
            assert_eq!(
                d.handle_key_at(key(code), Some(1100)),
                DialogResult::Pending
            );
            // the passed-over key counts too
            assert_eq!(
                d.handle_key_at(key(code), Some(1300)),
                DialogResult::Pending
            );
            assert_eq!(
                d.handle_key_at(key(code), Some(1300 + ALIAS_SETTLE_MS)),
                DialogResult::Chosen(0),
                "{code:?}"
            );
        }
        let mut repeat = key(KeyCode::Enter);
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(
            ask().handle_key_at(repeat, Some(9000)),
            DialogResult::Pending
        );
        // saying no needs no wait
        let mut d = ask();
        assert_eq!(
            d.handle_key_at(key(KeyCode::Right), Some(1001)),
            DialogResult::Pending
        );
        assert_eq!(
            d.handle_key_at(key(KeyCode::Enter), Some(1002)),
            DialogResult::Chosen(1)
        );
        assert_eq!(
            ask().handle_key_at(key(KeyCode::Esc), Some(1001)),
            DialogResult::Cancelled
        );
        // shown again, Run is still the answer of Enter
        let mut d = ask();
        d.shown_again(5000);
        assert!(matches!(d, Dialog::Choice { selected: 0, .. }));
    }

    #[test]
    fn a_guarded_choice_waits_as_long_as_it_was_told() {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let mut d = Dialog::choice("Run", vec!["x".into()], vec!["Run".into(), "Cancel".into()])
            .guarded(ALIAS_SETTLE_MS);
        d.note_key(1000);
        // too early, each time from the one before
        for now in [1375, 2074, 2773] {
            assert_eq!(
                d.handle_key_at(enter, Some(now)),
                DialogResult::Pending,
                "{now}"
            );
        }
        assert_eq!(d.handle_key_at(enter, Some(3473)), DialogResult::Chosen(0));
    }

    #[test]
    fn a_red_question_still_waits_300_ms() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut d = Dialog::danger_choice("t", vec!["x".into()], "Delete", "Cancel");
        // `y` moves to Delete and starts the wait
        d.handle_key_at(key(KeyCode::Char('y')), Some(1000));
        assert_eq!(
            d.handle_key_at(key(KeyCode::Enter), Some(1299)),
            DialogResult::Pending
        );
        assert_eq!(
            d.handle_key_at(key(KeyCode::Enter), Some(1599)),
            DialogResult::Chosen(0)
        );
    }

    /// The rows of a box as text, on a screen `w` x `h`.
    fn planned(d: &Dialog, w: u16, h: u16) -> Vec<String> {
        let colors = Colors::from_theme(&theme::builtin("mdir").unwrap());
        let (_, lines) = plain_plan(d, Rect::new(0, 0, w, h), Style::default(), &colors);
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn a_long_input_hint_wraps_whole_on_a_tall_screen() {
        let hint = format!("Target: /{}/end", "segment/".repeat(12));
        let d = Dialog::input("t", &hint, "value");
        let rows = planned(&d, 44, 30);
        assert!(rows.len() > 3, "{rows:?}");
        // (a break at a space swallows it)
        let bare = |s: &str| s.replace(' ', "");
        assert_eq!(bare(&rows[..rows.len() - 1].concat()), bare(&hint));
        assert!(rows.last().unwrap().contains("value"));
    }

    #[test]
    fn a_low_screen_keeps_the_end_of_the_hint_and_the_input_line() {
        let hint = format!("Target: /{}/end", "segment/".repeat(12));
        let d = Dialog::input("t", &hint, "value");
        // two borders and a spare row leave two rows of the box
        let rows = planned(&d, 44, 5);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows[1].ends_with("/end"), "{rows:?}");
        assert!(!rows[0].starts_with("Target"), "{rows:?}");
        assert!(rows[2].contains("value"), "{rows:?}");
    }

    #[test]
    fn a_red_question_that_must_show_whole_loses_no_part_of_a_line() {
        let command = format!("rm -- '{}  two  spaces'", "a".repeat(150));
        let d = Dialog::danger_choice("t", vec!["head".into(), command.clone()], "yes", "no")
            .exact_lines(vec![1])
            .must_show_whole();
        let wide = Rect::new(0, 0, 60, 30);
        assert!(can_answer_in(&d, wide) && shows_whole(&d, wide));
        let colors = Colors::from_theme(&theme::builtin("mdir").unwrap());
        let options = ["yes".to_string(), "no".to_string()];
        let message = ["head".to_string(), command.clone()];
        let plan = danger_plan(
            &message,
            &options,
            1,
            wide,
            Style::default(),
            &colors,
            Long {
                reflow: false,
                whole_of: Some(&[1]),
                list: None,
            },
        );
        let rows: Vec<String> = plan
            .expect("a plan")
            .1
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(rows.concat().contains(&command), "{rows:?}");
        // too low for every row: not to be answered
        let low = Rect::new(0, 0, 60, 10);
        assert!(!can_answer_in(&d, low) && !shows_whole(&d, low));
    }

    #[test]
    fn an_exact_line_wraps_without_losing_a_space() {
        // two spaces of a name fall where the row ends
        for lead in 30..40 {
            let command = format!("cp '{}  two  spaces.txt' /x", "a".repeat(lead));
            let d = Dialog::choice("t", vec!["head".into(), command.clone()], vec!["ok".into()])
                .cut_lines(vec![0])
                .exact_lines(vec![1]);
            let rows = planned(&d, 44, 30);
            // head, the command, a blank row, the button
            assert_eq!(
                rows[1..rows.len() - 2].concat(),
                command,
                "{lead}: {rows:?}"
            );
        }
    }

    #[test]
    fn wrap_line_breaks_at_spaces_and_anywhere_when_it_must() {
        assert_eq!(wrap_line("aaa bbb ccc", 7), ["aaa bbb", "ccc"]);
        assert_eq!(wrap_line("short", 40), ["short"]);
        assert_eq!(wrap_line("", 10), [""]);
        assert_eq!(wrap_line("  indented", 40), ["  indented"]);
        // no space: cut anywhere, a wide glyph never straddles the edge
        assert_eq!(wrap_line("가나다라마바", 6), ["가나다", "라마바"]);
        assert_eq!(wrap_line("가나다", 5), ["가나", "다"]);
        assert_eq!(wrap_line("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        // a word longer than the line is cut, the text before it stays whole
        assert_eq!(wrap_line("ab cdefghij", 4), ["ab", "cdef", "ghij"]);
        // nothing is lost and nothing is wider than the line
        for w in [1, 2, 3, 7, 13, 22] {
            for s in [LONG_KO, LONG_EN, "a 가 b나  c"] {
                let lines = wrap_line(s, w);
                assert!(lines.iter().all(|l| l.width() <= w.max(2)), "{w} {lines:?}");
                let squash = |t: &str| t.chars().filter(|c| *c != ' ').collect::<String>();
                assert_eq!(squash(&lines.join(" ")), squash(s), "{w}");
            }
        }
    }

    fn rows(d: &Dialog, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), d)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// The text between the box's side borders, spaces removed.
    fn boxed(rows: &[String]) -> String {
        rows.iter()
            .filter(|r| r.contains('│'))
            .flat_map(|r| r.chars().filter(|c| !matches!(c, '│' | ' ')))
            .collect()
    }

    #[test]
    fn a_long_confirm_line_wraps_in_the_box_and_the_hint_stays() {
        for (w, h) in [(80u16, 24u16), (60, 24), (40, 24), (30, 24), (40, 12)] {
            for text in [LONG_KO, LONG_EN] {
                let d = Dialog::danger("T", vec!["Quit?".into(), text.into()]).wrapped();
                let r = rows(&d, w, h);
                let squash = |t: &str| t.chars().filter(|c| *c != ' ').collect::<String>();
                let body = boxed(&r);
                assert!(
                    body.contains(&squash(text)),
                    "{w}x{h}: cut off\n{}",
                    r.join("\n")
                );
                let top = r.iter().position(|l| l.contains('┌')).unwrap();
                let bottom = r.iter().position(|l| l.contains('└')).unwrap();
                assert!(
                    r[bottom - 1].contains("Enter: Yes"),
                    "{w}x{h}\n{}",
                    r.join("\n")
                );
                assert!(top < bottom);
                // the right border is on screen on every row of the box
                for l in &r[top + 1..bottom] {
                    assert!(l.trim_end().ends_with('│'), "{w}x{h}\n{}", r.join("\n"));
                }
            }
        }
    }

    #[test]
    fn the_hint_survives_a_screen_too_short_for_the_text() {
        let d =
            Dialog::confirm("T", vec![LONG_EN.into(), LONG_EN.into(), LONG_EN.into()]).wrapped();
        let r = rows(&d, 40, 8);
        let bottom = r.iter().position(|l| l.contains('└')).unwrap();
        assert!(r[bottom - 1].contains("Enter: Yes"), "{}", r.join("\n"));
        assert!(r.iter().any(|l| l.contains('┌')), "{}", r.join("\n"));
    }

    #[test]
    fn confirm_lines_that_fit_look_as_before() {
        let d = Dialog::confirm(
            "Delete",
            vec!["Move 3 items to the trash?".into(), "a b".into()],
        );
        let r = rows(&d, 50, 12);
        let top = r.iter().position(|l| l.contains('┌')).unwrap();
        assert!(r[top + 1].contains("│ Move 3 items to the trash?"), "{r:?}");
        assert!(r[top + 2].contains("│ a b"));
        assert!(r[top + 3].trim_matches(|c| c == ' ' || c == '│').is_empty());
        assert!(r[top + 4].contains("Enter: Yes   N/Esc: No"));
        assert!(r[top + 5].contains('└'));
    }

    #[test]
    fn other_confirms_keep_their_long_lines_and_every_line() {
        // a delete dialog: one long name, and a tail that must stay visible
        let d = Dialog::danger(
            "Delete",
            vec![
                "Delete 100 items permanently?".into(),
                LONG_EN.into(),
                "and 95 more".into(),
            ],
        );
        let r = rows(&d, 80, 24);
        let top = r.iter().position(|l| l.contains('┌')).unwrap();
        // as without wrapping: one row per message line, then blank and hint
        assert!(r[top + 1].contains("Delete 100 items"), "{r:?}");
        assert!(r[top + 2].contains("Edited remote files"), "{r:?}");
        assert!(!r[top + 3].contains("arrive"), "cut, not wrapped\n{r:?}");
        assert!(r[top + 3].contains("and 95 more"), "{r:?}");
        assert!(r[top + 5].contains("Enter: Yes"), "{r:?}");
    }

    #[test]
    fn a_wrapped_question_cut_for_a_tiny_screen_ends_with_an_ellipsis() {
        let d =
            Dialog::confirm("T", vec![LONG_EN.into(), LONG_EN.into(), LONG_EN.into()]).wrapped();
        let r = rows(&d, 40, 8);
        let bottom = r.iter().position(|l| l.contains('└')).unwrap();
        assert!(r[bottom - 1].contains("Enter: Yes"), "{}", r.join("\n"));
        assert!(r[bottom - 3].contains('…'), "{}", r.join("\n"));
        // when it all fits there is no ellipsis
        let r = rows(&d, 40, 40);
        assert!(!r.iter().any(|l| l.contains('…')));
    }

    /// Every row of the box ends at its right border.
    fn closed(r: &[String]) -> bool {
        let top = r.iter().position(|l| l.contains('┌')).unwrap();
        let bottom = r.iter().position(|l| l.contains('└')).unwrap();
        r[top + 1..bottom]
            .iter()
            .all(|l| l.trim_end().ends_with('│'))
    }

    fn box_height(r: &[String]) -> usize {
        r.iter().filter(|l| l.contains('│')).count()
    }

    const EXISTS: &str = "Already exists: the yearly report of Choi's 팀, final copy.txt";
    const FROM: &str = "From the job that copies the downloads folder into the backup disk";

    fn squashed(s: &str) -> String {
        s.replace(' ', "")
    }

    #[test]
    fn a_question_wraps_again_when_the_screen_gets_narrower_or_wider() {
        let d = Dialog::choice(
            "t",
            vec![EXISTS.into(), FROM.into()],
            vec!["Skip".into(), "Cancel".into()],
        );
        let wide = rows(&d, 100, 24);
        let narrow = rows(&d, 50, 24);
        for text in [EXISTS, FROM] {
            assert!(boxed(&wide).contains(&squashed(text)), "{wide:#?}");
            assert!(boxed(&narrow).contains(&squashed(text)), "{narrow:#?}");
        }
        assert!(closed(&narrow), "{narrow:#?}");
        assert!(box_height(&narrow) > box_height(&wide), "{narrow:#?}");
        assert_eq!(rows(&d, 100, 24), wide);
    }

    #[test]
    fn a_red_question_that_reflows_loses_nothing_on_a_narrow_screen() {
        let d = Dialog::danger_choice(
            "t",
            vec!["Stop it?".into(), FROM.into(), format!("  {EXISTS}")],
            "Stop",
            "Go on",
        )
        .reflow();
        let r = rows(&d, 50, 24);
        for text in [FROM, EXISTS] {
            assert!(boxed(&r).contains(&squashed(text)), "{r:#?}");
        }
        assert!(!boxed(&r).contains('…'), "{r:#?}");
        assert!(closed(&r), "{r:#?}");
        // where not every row fits, each line keeps one, cut in the middle
        let low = rows(&d, 50, 10);
        assert!(boxed(&low).contains('…'), "{low:#?}");
        assert!(can_answer_in(&d, Rect::new(0, 0, 50, 10)));
    }

    #[test]
    fn a_confirm_that_reflows_wraps_where_every_row_fits() {
        let d = Dialog::confirm("t", vec![EXISTS.into(), FROM.into()]).reflow();
        let r = rows(&d, 50, 24);
        for text in [EXISTS, FROM] {
            assert!(boxed(&r).contains(&squashed(text)), "{r:#?}");
        }
        assert!(closed(&r), "{r:#?}");
        // two lines, a blank row, the hint and the border: none is pushed off
        let low = rows(&d, 50, 6);
        assert!(boxed(&low).contains("Alreadyexists"), "{low:#?}");
        assert!(boxed(&low).contains("Fromthejob"), "{low:#?}");
        assert!(boxed(&low).contains("Enter:Yes"), "{low:#?}");
    }

    #[test]
    fn a_wrapped_line_keeps_its_indent_and_hangs_the_rest() {
        assert_eq!(rewrap("  short", 20, true), ["  short"]);
        assert_eq!(rewrap("  aaaa bbbb", 8, false), ["  aaaa", "  bbbb"]);
        assert_eq!(rewrap("  aaaa bbbb", 10, true), ["  aaaa", "    bbbb"]);
        // no space to break at: the indent stays with the word
        assert_eq!(rewrap("  abcdefgh", 6, false), ["  abcd", "  efgh"]);
    }
}
