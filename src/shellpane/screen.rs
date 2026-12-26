//! What the shell's screen holds: its output parsed by `vt100`, the answers
//! to its questions, and the drawing of it into hdir's own screen.
//!
//! All of it comes from a program, perhaps on another computer: nothing is
//! passed on to the outer terminal but characters and colours, and nothing
//! it says is acted on here.

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use std::ffi::OsString;
use std::num::NonZeroU16;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::{keys, win};

/// Lines kept above the screen.
pub const SCROLLBACK: usize = 2000;
/// The most that can be set. A cell takes 32 bytes: with 200 columns this is
/// 64 MB for each shell.
pub const MAX_SCROLLBACK: usize = 10_000;
/// The largest number of rows or columns.
pub const MAX_SIDE: u16 = 1000;
/// Answers waiting to be sent: a program that only asks gets no more.
pub const MAX_REPLIES: usize = 4096;
/// Output is parsed in pieces of this size: where the parser fails, at most
/// the rest of one piece is lost.
const PIECE: usize = 256;
/// Failing this many pieces in a row, the parser is not coming back.
const MAX_FAILURES: u32 = 4;
/// The longest folder report read: the parser cuts a sequence at 1024 bytes,
/// `7;` included, and a path that was cut names another folder.
const MAX_FOLDER: usize = 1021;

/// The folder a program last reported (OSC 7). Any program in the shell can
/// send it, on any computer: whoever uses it checks it first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub host: Vec<u8>,
    /// Percent-decoded, as bytes: a file name need not be text.
    pub path: Vec<u8>,
}

/// What a shell on a server said of itself before anything else was written
/// (see [`super::server::report_script`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub pid: u32,
    pub shell: OsString,
}

/// What the output asked for besides drawing. The clipboard and the title
/// are left to the parser's defaults, which do nothing.
#[derive(Default)]
struct Events {
    replies: Vec<u8>,
    folder: Option<Folder>,
    /// What a shell on Windows told last (see [`super::win`]).
    told: Option<PathBuf>,
    /// The first one, readable or not: what comes later may be from any
    /// program.
    report: Option<Option<Report>>,
    bell: bool,
}

impl vt100::Callbacks for Events {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        private: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        let (row, col) = screen.cursor_position();
        let at = (row, col.min(screen.size().1.get() - 1));
        if let Some(reply) = keys::answer(private, second, params, action, at)
            && self.replies.len() + reply.len() <= MAX_REPLIES
        {
            self.replies.extend(reply);
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if let [b"7", rest @ ..] = params {
            // the parser splits at every `;`, a path may hold them. One that
            // cannot be read: it is not in the last one any more either
            self.folder = parse_folder(&rest.join(&b';'));
        }
        if let [b"9", b"9", rest @ ..] = params {
            let path = rest.join(&b';');
            let whole = path.len() <= MAX_FOLDER - 2;
            self.told = win::told_folder(&path).filter(|_| whole);
        }
        if let [b"7337", b"hdir", pid, shell @ ..] = params
            && self.report.is_none()
        {
            self.report = Some(parse_report(pid, &shell.join(&b';')));
        }
    }
}

fn parse_report(pid: &[u8], shell: &[u8]) -> Option<Report> {
    let pid = std::str::from_utf8(pid).ok()?.parse().ok()?;
    let shell = std::str::from_utf8(shell).ok()?.into();
    // (0 and 1 are no shell of the user's)
    (pid > 1).then_some(Report { pid, shell })
}

/// `file://host/path`, percent-encoded or not.
fn parse_folder(url: &[u8]) -> Option<Folder> {
    let rest = url.strip_prefix(b"file://")?;
    if url.len() > MAX_FOLDER {
        return None;
    }
    let slash = rest.iter().position(|&b| b == b'/')?;
    let (host, path) = rest.split_at(slash);
    let path = percent_decode(path);
    (!path.contains(&0)).then(|| Folder {
        host: host.to_vec(),
        path,
    })
}

/// `%XX` to the byte; a `%` that is not followed by two hex digits stays.
fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let hex = |b: Option<&u8>| b.and_then(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2)))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// The size the parser gets. Never 0, and at least two columns: `vt100`
/// breaks on a wide character in a screen of one.
pub(super) fn clamp_size(rows: u16, cols: u16) -> (NonZeroU16, NonZeroU16) {
    let side =
        |n: u16, least: u16| NonZeroU16::new(n.clamp(least, MAX_SIDE)).unwrap_or(NonZeroU16::MIN);
    (side(rows, 1), side(cols, 2))
}

/// Runs `f`; `None` when it panicked. `vt100` 0.18 can, on output a real
/// program writes (an emoji widened at the right edge), and that must end
/// neither the shell nor hdir.
fn guarded<R>(f: impl FnOnce() -> R) -> Option<R> {
    catch_unwind(AssertUnwindSafe(|| crate::term::quiet_panic(f))).ok()
}

pub struct Screen {
    parser: vt100::Parser<Events>,
    /// Lines of earlier output it keeps.
    lines: usize,
    broken: usize,
    /// Pieces failed in a row.
    failures: u32,
}

impl Screen {
    pub fn new(rows: u16, cols: u16) -> Screen {
        Self::keeping(SCROLLBACK, rows, cols)
    }

    /// One that keeps so many lines of earlier output.
    pub fn keeping(lines: usize, rows: u16, cols: u16) -> Screen {
        let (rows, cols) = clamp_size(rows, cols);
        Screen {
            parser: vt100::Parser::new_with_callbacks(rows, cols, lines, Events::default()),
            lines,
            broken: 0,
            failures: 0,
        }
    }

    /// Takes output of the program. Where the parser fails, the rest of that
    /// piece is dropped, and the screen and the shell go on. A parser that
    /// keeps failing is replaced by an empty one.
    pub fn process(&mut self, bytes: &[u8]) {
        for piece in bytes.chunks(PIECE) {
            if guarded(|| self.parser.process(piece)).is_some() {
                self.failures = 0;
                continue;
            }
            self.broken += 1;
            self.failures += 1;
            if self.failures >= MAX_FAILURES {
                let (rows, cols) = self.size();
                self.start_over(rows, cols);
            }
        }
    }

    /// An empty screen of this size; what was asked and told so far stays.
    fn start_over(&mut self, rows: u16, cols: u16) {
        let (rows, cols) = clamp_size(rows, cols);
        let events = std::mem::take(self.parser.callbacks_mut());
        self.parser = vt100::Parser::new_with_callbacks(rows, cols, self.lines, events);
        self.failures = 0;
    }

    /// How often the parser failed.
    pub fn broken(&self) -> usize {
        self.broken
    }

    /// The answers to send back to the program.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.parser.callbacks_mut().replies)
    }

    pub fn report(&self) -> Option<&Report> {
        self.parser.callbacks().report.as_ref()?.as_ref()
    }

    pub fn folder(&self) -> Option<&Folder> {
        self.parser.callbacks().folder.as_ref()
    }

    /// The folder a shell on Windows told with its last prompt.
    pub fn told_folder(&self) -> Option<&Path> {
        self.parser.callbacks().told.as_deref()
    }

    /// A command is on its way: where the shell is after it is not known
    /// until it tells again.
    pub fn forget_told_folder(&mut self) {
        self.parser.callbacks_mut().told = None;
    }

    /// Whether the bell rang since the last call.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.parser.callbacks_mut().bell)
    }

    /// (rows, columns).
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (rows.get(), cols.get())
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let (r, c) = clamp_size(rows, cols);
        if guarded(|| self.parser.set_size(r, c)).is_none() {
            self.broken += 1;
            self.start_over(rows, cols);
        }
    }

    /// What is shown goes to the earlier output, and the screen is empty.
    pub fn put_away(&mut self) {
        let last = self.size().0;
        let used = usize::from(self.parser.screen().cursor_position().0) + 1;
        if used == 1 && self.text().trim().is_empty() {
            return;
        }
        // (it scrolls off the top only from the bottom row)
        let mut bytes = format!("\x1b[{last};1H").into_bytes();
        bytes.extend(b"\r\n".repeat(used));
        bytes.extend(b"\x1b[H");
        self.process(&bytes);
    }

    /// The text of what is shown, without colours.
    pub fn text(&self) -> String {
        self.parser.screen().contents()
    }

    /// The earlier output and what is shown, without colours.
    #[cfg(test)]
    pub(crate) fn whole_text(&mut self) -> String {
        self.scroll_up(1_000_000);
        let mut whole = String::new();
        while self.scrolled() > 0 {
            whole += self.text().lines().next().unwrap_or_default();
            whole.push('\n');
            self.scroll_down(1);
        }
        whole + &self.text()
    }

    /// Whether the arrows are sent in their application form.
    pub fn application_cursor(&self) -> bool {
        self.parser.screen().application_cursor()
    }

    /// Whether the line in this row goes on in the next one.
    pub fn wraps(&self, row: u16) -> bool {
        self.parser.screen().row_wrapped(row)
    }

    /// Whether a paste is sent in brackets.
    pub fn bracketed_paste(&self) -> bool {
        self.parser.screen().bracketed_paste()
    }

    /// Looks `lines` further back, as far as there is anything.
    pub fn scroll_up(&mut self, lines: usize) {
        let to = self.scrolled().saturating_add(lines);
        self.parser.screen_mut().set_scrollback(to);
    }

    /// One row of the wheel: earlier output or, where a program has the whole
    /// screen (there is none of it then), the arrow to send to it, as other
    /// terminals do.
    pub fn turn(&mut self, down: bool) -> Option<KeyEvent> {
        if self.parser.screen().alternate_screen() {
            let arrow = if down { KeyCode::Down } else { KeyCode::Up };
            return Some(KeyEvent::from(arrow));
        }
        match down {
            true => self.scroll_down(1),
            false => self.scroll_up(1),
        }
        None
    }

    pub fn scroll_down(&mut self, lines: usize) {
        let to = self.scrolled().saturating_sub(lines);
        self.parser.screen_mut().set_scrollback(to);
    }

    pub fn scroll_to_end(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    /// Lines back from the end; 0 is the live screen.
    pub fn scrolled(&self) -> usize {
        self.parser.screen().scrollback()
    }

    /// Draws into `area` of `buf`, clipped to both and to the screen; what
    /// the screen does not cover is left blank.
    /// `false`: it failed, and what is drawn may be anything.
    #[must_use]
    pub fn draw(&self, buf: &mut Buffer, area: Rect) -> bool {
        guarded(|| self.draw_cells(buf, area)).is_some()
    }

    fn draw_cells(&self, buf: &mut Buffer, area: Rect) {
        let visible = area.intersection(buf.area);
        let screen = self.parser.screen();
        for y in visible.top()..visible.bottom() {
            for x in visible.left()..visible.right() {
                buf[(x, y)].reset();
            }
            let row = y - area.y;
            let mut x = visible.left();
            while x < visible.right() {
                let Some(cell) = screen.cell(row, x - area.x) else {
                    break;
                };
                x += draw_cell(buf, cell, x, y, visible.right());
            }
        }
    }

    /// Where the cursor is when drawn into `area`, as (x, y). `None` when it
    /// is hidden, looked back past, or outside the area.
    pub fn cursor(&self, area: Rect) -> Option<(u16, u16)> {
        let screen = self.parser.screen();
        if screen.hide_cursor() || screen.scrollback() > 0 {
            return None;
        }
        let (row, col) = screen.cursor_position();
        let col = col.min(screen.size().1.get() - 1);
        (row < area.height && col < area.width).then(|| (area.x + col, area.y + row))
    }
}

/// Puts one cell of the screen at (x, y); returns the columns it took.
fn draw_cell(buf: &mut Buffer, cell: &vt100::Cell, x: u16, y: u16, right: u16) -> u16 {
    let style = style(cell);
    let wide = cell.is_wide() && x + 1 < right;
    let columns = if wide { 2 } else { 1 };
    // characters that steer the outer terminal or turn a row around
    let text: String = cell
        .contents()
        .chars()
        .filter(|&c| !c.is_control() && !turns_text(c) && c != crate::ui::CARET)
        .collect();
    // a wide character cut by the edge, or one ratatui counts wider than the
    // parser did, would push the row out of place
    let fits = !text.is_empty() && text.width() <= usize::from(columns);
    let symbol = if fits && (wide || !cell.is_wide()) {
        text.as_str()
    } else {
        " "
    };
    buf[(x, y)].set_symbol(symbol).set_style(style);
    if wide {
        // as ratatui leaves the cell behind a wide character
        buf[(x + 1, y)] = Cell::default();
    }
    columns
}

/// Does it turn the text around it the other way?
pub(crate) fn turns_text(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn style(cell: &vt100::Cell) -> Style {
    let color = |c| match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(n) => Color::Indexed(n),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    };
    let mut modifier = Modifier::empty();
    for (on, m) in [
        (cell.bold(), Modifier::BOLD),
        (cell.dim(), Modifier::DIM),
        (cell.italic(), Modifier::ITALIC),
        (cell.underline(), Modifier::UNDERLINED),
        (cell.inverse(), Modifier::REVERSED),
    ] {
        if on {
            modifier |= m;
        }
    }
    Style::default()
        .fg(color(cell.fgcolor()))
        .bg(color(cell.bgcolor()))
        .add_modifier(modifier)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier};

    fn screen(rows: u16, cols: u16, bytes: &[u8]) -> Screen {
        let mut s = Screen::new(rows, cols);
        s.process(bytes);
        s
    }

    /// The screen drawn into a buffer of exactly this size.
    fn drawn(s: &Screen, w: u16, h: u16) -> Buffer {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        assert!(s.draw(&mut buf, area));
        buf
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (buf.area.left()..buf.area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn what_is_put_away_is_in_the_earlier_output() {
        let mut s = Screen::keeping(100, 4, 20);
        s.put_away();
        s.process(b"one\r\n\x1b[31mtwo\r\n");
        s.put_away();
        assert_eq!(s.text(), "");
        // (as a terminal of Windows begins)
        s.process(b"\x1b[2J\x1b[Hthree");
        assert_eq!(s.text(), "three");
        s.scroll_up(usize::MAX);
        assert_eq!(s.text(), "one\ntwo\n\nthree");
    }

    #[test]
    fn text_is_drawn_and_the_rest_of_the_area_is_spaces() {
        let s = screen(3, 6, b"ab\r\ncd");
        let area = Rect::new(1, 1, 8, 4);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 6));
        for cell in &mut buf.content {
            cell.set_symbol("#");
        }
        assert!(s.draw(&mut buf, area));
        let rows: Vec<String> = (0..6).map(|y| row(&buf, y)).collect();
        assert_eq!(
            rows,
            [
                "##########",
                "#ab      #",
                "#cd      #",
                "#        #",
                "#        #",
                "##########"
            ]
        );
    }

    #[test]
    fn a_smaller_area_clips_and_an_area_off_the_buffer_does_not_panic() {
        let s = screen(3, 6, b"abcdef\r\nghijkl\r\nmnopqr");
        let buf = drawn(&s, 3, 2);
        assert_eq!((row(&buf, 0), row(&buf, 1)), ("abc".into(), "ghi".into()));
        let mut small = Buffer::empty(Rect::new(0, 0, 4, 2));
        assert!(s.draw(&mut small, Rect::new(2, 1, 20, 20)));
        assert_eq!(row(&small, 1), "  ab");
        assert!(s.draw(&mut small, Rect::new(30, 30, 2, 2)));
        assert!(s.draw(&mut small, Rect::new(0, 0, 0, 0)));
        assert_eq!(row(&small, 1), "  ab");
    }

    #[test]
    fn colours_and_attributes() {
        let s = screen(
            1,
            8,
            b"\x1b[1;3;4;7;31;48;5;200mA\x1b[0;2;38;2;1;2;3mB\x1b[0mC",
        );
        let buf = drawn(&s, 8, 1);
        let a = &buf[(0, 0)];
        assert_eq!((a.fg, a.bg), (Color::Indexed(1), Color::Indexed(200)));
        assert_eq!(
            a.modifier,
            Modifier::BOLD | Modifier::ITALIC | Modifier::UNDERLINED | Modifier::REVERSED
        );
        let b = &buf[(1, 0)];
        assert_eq!((b.fg, b.bg), (Color::Rgb(1, 2, 3), Color::Reset));
        assert_eq!(b.modifier, Modifier::DIM);
        let c = &buf[(2, 0)];
        assert_eq!((c.fg, c.modifier), (Color::Reset, Modifier::empty()));
    }

    #[test]
    fn an_erased_line_keeps_its_background() {
        let s = screen(1, 4, b"\x1b[44m\x1b[K");
        let buf = drawn(&s, 4, 1);
        assert_eq!(buf[(3, 0)].bg, Color::Indexed(4));
        assert_eq!(buf[(3, 0)].symbol(), " ");
    }

    #[test]
    fn wide_characters_also_decomposed_hangul() {
        let nfd = "\u{1112}\u{1161}\u{11ab}";
        let s = screen(1, 10, format!("한{nfd}a").as_bytes());
        let buf = drawn(&s, 10, 1);
        let symbols: Vec<&str> = (0..5).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(symbols, ["한", " ", nfd, " ", "a"]);
    }

    #[test]
    fn a_wide_character_cut_by_the_right_edge_is_a_space() {
        let s = screen(1, 8, "ab한".as_bytes());
        assert_eq!(row(&drawn(&s, 3, 1), 0), "ab ");
        assert_eq!(drawn(&s, 4, 1)[(2, 0)].symbol(), "한");
    }

    #[test]
    fn a_symbol_ratatui_counts_wider_than_the_screen_does_is_not_drawn_wide() {
        // whatever the two width tables say, a row may not spill over
        let s = screen(1, 4, "\u{2764}\u{fe0f}".as_bytes());
        let buf = drawn(&s, 1, 1);
        assert!(unicode_width::UnicodeWidthStr::width(buf[(0, 0)].symbol()) <= 1);
    }

    #[test]
    fn no_control_or_direction_character_reaches_the_buffer() {
        let s = screen(2, 20, "a\u{202e}b\u{2066}c\u{9b}d\x00\x07\x1bZe".as_bytes());
        let buf = drawn(&s, 20, 2);
        for cell in &buf.content {
            assert!(
                !cell.symbol().chars().any(|c| c.is_control()
                    || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
                "{:?}",
                cell.symbol()
            );
        }
        assert!(row(&buf, 0).starts_with("abc"));
    }

    #[test]
    fn the_cursor_is_where_the_program_left_it_unless_hidden_or_outside() {
        let area = Rect::new(5, 2, 10, 4);
        let s = screen(4, 10, b"ab\r\ncd");
        assert_eq!(s.cursor(area), Some((7, 3)));
        assert_eq!(s.cursor(Rect::new(5, 2, 10, 1)), None);
        assert_eq!(s.cursor(Rect::new(5, 2, 2, 4)), None);
        assert_eq!(screen(4, 10, b"\x1b[?25l").cursor(area), None);
        // after the last column the cursor stays on it
        assert_eq!(screen(4, 3, b"abc").cursor(area), Some((7, 2)));
    }

    #[test]
    fn scrolling_back_is_bounded_and_comes_back() {
        let lines: String = (0..10).map(|i| format!("\r\nL{i}")).collect();
        let mut s = screen(3, 6, lines.as_bytes());
        let top = |s: &Screen| row(&drawn(s, 6, 3), 0).trim_end().to_string();
        assert_eq!(top(&s), "L7");
        s.scroll_up(2);
        assert_eq!((top(&s), s.scrolled()), ("L5".to_string(), 2));
        assert_eq!(s.cursor(Rect::new(0, 0, 6, 3)), None);
        s.scroll_down(1);
        assert_eq!(top(&s), "L6");
        s.scroll_up(usize::MAX);
        assert_eq!((top(&s), s.scrolled()), (String::new(), 8));
        s.scroll_down(usize::MAX);
        assert_eq!(top(&s), "L7");
        s.scroll_up(3);
        s.scroll_to_end();
        assert_eq!((top(&s), s.scrolled()), ("L7".to_string(), 0));
    }

    #[test]
    fn the_history_is_limited() {
        let mut s = Screen::new(2, 4);
        s.process("\n".repeat(SCROLLBACK + 100).as_bytes());
        s.scroll_up(usize::MAX);
        assert_eq!(s.scrolled(), SCROLLBACK);
        // or as set, also after the parser was replaced
        for lines in [0, 7] {
            let mut s = Screen::keeping(lines, 2, 4);
            for _ in 0..2 {
                s.process("\n".repeat(50).as_bytes());
                s.scroll_up(usize::MAX);
                assert_eq!(s.scrolled(), lines);
                s.start_over(2, 4);
            }
        }
    }

    #[test]
    fn a_size_of_nothing_never_reaches_the_parser() {
        let mut s = Screen::new(0, 0);
        assert_eq!(s.size(), (1, 2));
        s.process("한글 abc\r\n".as_bytes());
        s.resize(5, 20);
        assert_eq!(s.size(), (5, 20));
        s.resize(0, 1);
        assert_eq!(s.size(), (1, 2));
        s.process("한글".as_bytes());
        s.resize(u16::MAX, u16::MAX);
        assert_eq!(s.size(), (MAX_SIDE, MAX_SIDE));
    }

    /// Random output on small screens that change size: whatever a program
    /// writes, the parser may not break.
    #[test]
    fn any_output_on_any_size_keeps_the_screen() {
        let pieces: &[&str] = &[
            "a", "한", "\u{1161}", "\u{301}", "\u{fe0f}", "\u{200d}", "👨", "\r", "\n", "\t",
            "\x08", "\x1b7", "\x1b8", "\x1bM", "\x1bc", "\x1b[", ";", "0", "1", "2", "3", "9",
            "99999", "?", "h", "l", "@", "A", "B", "C", "D", "H", "J", "K", "L", "M", "P", "S",
            "T", "X", "b", "d", "m", "r", "?1049h", "?1049l", "?47h", "?6h", "?7l", "?7h",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for round in 0..1500 {
            let mut s = Screen::new(1 + next(5) as u16, 2 + next(6) as u16);
            let mut log = Vec::new();
            for _ in 0..150 {
                if next(20) == 0 {
                    let (r, c) = (next(6) as u16, next(8) as u16);
                    s.resize(r, c);
                    log.push(format!("resize {r} {c}"));
                } else if next(30) == 0 {
                    let n = next(5);
                    s.scroll_up(n);
                    log.push(format!("scroll {n}"));
                } else {
                    let p = pieces[next(pieces.len())];
                    s.process(p.as_bytes());
                    log.push(format!("{p:?}"));
                }
                drawn(&s, 6, 4);
                s.cursor(Rect::new(0, 0, 6, 4));
            }
            // whatever failed on the way, the screen still takes output
            s.scroll_to_end();
            s.process(b"\x1bcOK");
            assert_eq!(
                s.text().trim_end(),
                "OK",
                "round {round}: {}",
                log.join(" ")
            );
        }
    }

    /// Found by the test above: an emoji widened in the bottom right corner,
    /// then the screen written over (on 2 rows of 4).
    const FAILS: &str = "\x1b[2;4H1\u{fe0f}\x1b[1;1Habcdefgh";

    #[test]
    fn output_the_parser_fails_on_loses_neither_the_screen_nor_what_follows() {
        // "top" stays on the primary screen while the alternate one fails
        let mut s = screen(2, 4, b"top\x1b[?47h");
        let more = "x".repeat(PIECE);
        s.process(format!("{FAILS}{more}\x1b[?47l\x1b[2;1HEND").as_bytes());
        assert!(
            s.broken() > 0,
            "vt100 no longer fails here: drop the recovery"
        );
        assert!(s.text().contains("top"), "{:?}", s.text());
        assert!(s.text().contains("END"), "{:?}", s.text());
    }

    #[test]
    fn a_parser_that_keeps_failing_is_replaced() {
        let mut s = screen(2, 4, b"top\x1b]7;file://h/w\x07\x1b[?47h\x1b[?47l");
        s.failures = MAX_FAILURES - 1;
        s.process(FAILS.as_bytes());
        assert_eq!(s.text().trim(), "");
        assert_eq!(s.size(), (2, 4));
        assert_eq!(s.folder().map(|f| f.path.clone()), Some(b"/w".to_vec()));
        s.process(b"OK");
        assert_eq!(s.text().trim(), "OK");
    }

    #[test]
    fn questions_are_answered_once_with_the_cursor() {
        let mut s = screen(5, 20, b"\r\nab\x1b[6n\x1b[5n\x1b[c\x1b[>c");
        assert_eq!(s.take_replies(), b"\x1b[2;3R\x1b[0n\x1b[?1;2c\x1b[>0;0;0c");
        assert_eq!(s.take_replies(), b"");
        s.process(b"\x1b[1;20Hx\x1b[6n");
        assert_eq!(s.take_replies(), b"\x1b[1;20R");
    }

    #[test]
    fn a_flood_of_questions_does_not_grow_without_end() {
        let s = &mut screen(5, 20, "\x1b[6n".repeat(100_000).as_bytes());
        let got = s.take_replies();
        assert!(!got.is_empty() && got.len() <= MAX_REPLIES, "{}", got.len());
    }

    #[test]
    fn the_folder_of_osc_7_is_kept_decoded_with_its_host() {
        let folder = |osc: &str| screen(2, 10, osc.as_bytes()).folder().cloned();
        let f = |host: &str, path: &[u8]| {
            Some(Folder {
                host: host.into(),
                path: path.to_vec(),
            })
        };
        assert_eq!(
            folder("\x1b]7;file://box/tmp/a%20b%27%22\x07"),
            f("box", b"/tmp/a b'\"")
        );
        assert_eq!(
            folder("\x1b]7;file:///x/%ED%95%9C/%ff%zz%4\x1b\\"),
            f("", b"/x/\xed\x95\x9c/\xff%zz%4")
        );
        assert_eq!(folder("\x1b]7;file://h/a;b;c\x07"), f("h", b"/a;b;c"));
        assert_eq!(
            folder("\x1b]7;file://h/한 글\x07"),
            f("h", "/한 글".as_bytes())
        );
        for bad in [
            "\x1b]7;http://h/tmp\x07",
            "\x1b]7;/tmp\x07",
            "\x1b]7;file://h\x07",
            "\x1b]7;file://h/a%00b\x07",
            "\x1b]7\x07",
        ] {
            assert_eq!(folder(bad), None, "{bad:?}");
        }
        let long = format!("\x1b]7;file://h/{}\x07", "a".repeat(20_000));
        assert_eq!(folder(&long), None);
        // the last one counts
        assert_eq!(
            folder("\x1b]7;file://h/one\x07\x1b]7;file://h/two\x07"),
            f("h", b"/two")
        );
    }

    /// A sequence without an end must not fill the memory: the parser is
    /// built to keep 1024 bytes of it (`Cargo.toml`).
    #[test]
    fn the_parser_keeps_little_of_a_sequence_that_does_not_end() {
        #[derive(Default)]
        struct Longest(usize);
        impl vt100::Callbacks for Longest {
            fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
                self.0 = self.0.max(params.iter().map(|p| p.len()).sum());
            }
        }
        let (rows, cols) = clamp_size(5, 20);
        let mut parser = vt100::Parser::new_with_callbacks(rows, cols, 0, Longest::default());
        parser.process(b"\x1b]999;");
        parser.process(&vec![b'x'; 1 << 20]);
        parser.process(b"\x07");
        let kept = parser.callbacks().0;
        assert!((1..=1024).contains(&kept), "{kept} bytes");
    }

    #[test]
    fn a_folder_report_that_may_be_cut_is_not_believed() {
        let folder = |n: usize| {
            let url = format!("\x1b]7;file://h/{}\x07", "a".repeat(n));
            screen(2, 20, url.as_bytes()).folder().map(|f| f.path.len())
        };
        assert_eq!(folder(900), Some(901));
        for n in 1000..1100 {
            assert!(folder(n).is_none_or(|len| len == n + 1), "{n}");
        }
        assert_eq!(folder(5000), None);
        // nor is the one before it, which it has left
        let long = format!(
            "\x1b]7;file://h/w\x07\x1b]7;file://h/{}\x07",
            "a".repeat(5000)
        );
        assert!(screen(2, 20, long.as_bytes()).folder().is_none());
    }

    #[test]
    fn a_shell_on_windows_tells_its_folder_until_the_next_command() {
        let told = |s: &Screen| s.told_folder().map(|p| p.to_string_lossy().into_owned());
        let mut s = screen(2, 20, "\x1b]9;9;C:\\작업;1\x07PS> ".as_bytes());
        assert_eq!(told(&s).as_deref(), Some("C:\\작업;1"));
        assert_eq!(s.text().trim(), "PS>");
        assert!(s.folder().is_none(), "nothing for a server's shell");
        s.forget_told_folder();
        assert_eq!(told(&s), None);
        s.process(b"\x1b]9;9;\"D:\\x\"\x1b\\");
        assert_eq!(told(&s).as_deref(), Some("D:\\x"));
        // progress and notes of other programs, and what cannot be believed
        s.process(b"\x1b]9;4;1;50\x07\x1b]9;hello\x07");
        assert_eq!(told(&s).as_deref(), Some("D:\\x"));
        s.process(b"\x1b]9;9;\\\\host\\share\x07");
        assert_eq!(told(&s), None, "nor the one before it");
        for n in 1000..1100 {
            s.process(format!("\x1b]9;9;C:\\{}\x07", "a".repeat(n)).as_bytes());
            assert!(told(&s).is_none_or(|p| p.len() == n + 3), "{n}");
        }
    }

    #[test]
    fn the_bell_is_noted_and_clipboard_and_title_are_ignored() {
        let mut s = screen(2, 20, b"\x1b]52;c;aGk=\x07\x1b]52;c;?\x07\x1b]0;title\x07");
        assert!(!s.take_bell());
        assert_eq!(s.take_replies(), b"");
        assert_eq!(s.text().trim(), "");
        s.process(b"\x07");
        assert!(s.take_bell());
        assert!(!s.take_bell());
    }

    #[test]
    fn the_modes_a_key_depends_on() {
        let mut s = Screen::new(2, 10);
        assert!(!s.application_cursor() && !s.bracketed_paste());
        s.process(b"\x1b[?1h\x1b[?2004h");
        assert!(s.application_cursor() && s.bracketed_paste());
    }
}
