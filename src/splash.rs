//! The start screen: a blue box with the logo, a dedication and the keys,
//! drawn over the panels for a few seconds when hdir starts.
//!
//! Everything here is pure: text and layout from the language, version and
//! area, drawing into a buffer, and the rules for keys and time. The
//! app decides when it shows ([`crate::app::App`]).

use std::time::{Duration, SystemTime};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use unicode_width::UnicodeWidthStr;

use crate::i18n::Lang;

/// Where the project lives, shown on the screen.
pub const URL: &str = env!("CARGO_PKG_REPOSITORY");

/// How long it stays up when nobody presses a key.
pub const SHOW_FOR: Duration = Duration::from_secs(4);

/// Columns between the border and the text, and the least inner width.
const PAD: usize = 5;
const MIN_INNER: usize = 50;

/// The logo: "hdir" in three rows of full and half blocks, each one column
/// wide. The rows are not equally long; the version sits after the second.
const LOGO: [&str; 3] = ["█       █ ▀", "█▀▀▄ ▄▀▀█ █ █▀▀", "█  █ ▀▄▄█ █ █"];
/// Columns the logo takes (its longest row).
const LOGO_W: usize = 15;
/// Columns between the logo and the version.
const LOGO_GAP: usize = 4;

/// What a piece of text is, and so what colour it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Logo,
    Version,
    Dedication,
    Link,
    Hint,
    Prompt,
}

/// One line inside the box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    spans: Vec<(String, Tone)>,
    /// Centred in the box instead of starting after the padding.
    centered: bool,
}

impl Row {
    fn blank() -> Self {
        Row {
            spans: Vec::new(),
            centered: false,
        }
    }

    fn of(text: &str, tone: Tone) -> Self {
        Row {
            spans: vec![(text.to_string(), tone)],
            centered: false,
        }
    }

    fn width(&self) -> usize {
        self.spans.iter().map(|(t, _)| t.width()).sum()
    }
}

/// The parts of the screen; [`levels`] puts them together.
struct Content {
    logo: Vec<Row>,
    dedication: Vec<Row>,
    link: Row,
    keys: Row,
    prompt: Row,
    one_line: Row,
}

fn content(lang: Lang, version: &str, url: &str) -> Content {
    let ko = lang == Lang::Ko;
    let ver = format!("Ver {version}");
    let logo = LOGO
        .iter()
        .enumerate()
        .map(|(i, art)| {
            let mut spans = vec![((*art).to_string(), Tone::Logo)];
            if i == 1 {
                let gap = LOGO_W - art.width() + LOGO_GAP;
                spans.push((" ".repeat(gap), Tone::Hint));
                spans.push((ver.clone(), Tone::Version));
            }
            Row {
                spans,
                centered: false,
            }
        })
        .collect();
    let (first, second, keys, prompt) = if ko {
        (
            "Mdir과 함께했던 시간들을 추억하며",
            "최정한님께 바칩니다",
            "F1 도움말   F9 메뉴   F10 끝내기",
            "아무 키나 누르면 시작합니다",
        )
    } else {
        (
            "Remembering the days spent with Mdir,",
            "dedicated to Choi Jung-han (최정한)",
            "F1 Help   F9 Menu   F10 Quit",
            "Press any key to start",
        )
    };
    let mut prompt = Row::of(prompt, Tone::Prompt);
    prompt.centered = true;
    Content {
        logo,
        dedication: vec![
            Row::of(first, Tone::Dedication),
            Row::of(second, Tone::Dedication),
        ],
        link: Row::of(url, Tone::Link),
        keys: Row::of(keys, Tone::Hint),
        prompt,
        one_line: Row {
            spans: vec![
                ("hdir".to_string(), Tone::Logo),
                (" ".to_string(), Tone::Hint),
                (ver, Tone::Version),
            ],
            centered: false,
        },
    }
}

/// The screen from fullest to barest: the first one that fits is drawn.
/// What goes first: the empty rows, then the link and the keys, the prompt,
/// the dedication, and last the logo down to one line.
fn levels(c: &Content) -> Vec<Vec<Row>> {
    let blank = Row::blank;
    let join = |parts: Vec<Vec<Row>>| -> Vec<Row> { parts.into_iter().flatten().collect() };
    vec![
        join(vec![
            vec![blank()],
            c.logo.clone(),
            vec![blank()],
            c.dedication.clone(),
            vec![blank(), c.link.clone(), blank(), c.keys.clone(), blank()],
            vec![c.prompt.clone()],
        ]),
        join(vec![
            c.logo.clone(),
            vec![blank()],
            c.dedication.clone(),
            vec![c.link.clone(), c.keys.clone(), c.prompt.clone()],
        ]),
        join(vec![
            c.logo.clone(),
            c.dedication.clone(),
            vec![c.prompt.clone()],
        ]),
        join(vec![c.logo.clone(), c.dedication.clone()]),
        join(vec![c.logo.clone()]),
        vec![c.one_line.clone()],
    ]
}

/// Where the box goes and what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// The box with its border, inside the area.
    pub rect: Rect,
    rows: Vec<Row>,
    pad: usize,
}

/// The first level that fits `area`: with the usual padding, then with one
/// column of it, then the next level. `None` when not even one line fits.
pub fn layout(area: Rect, lang: Lang, version: &str, url: &str) -> Option<Placed> {
    let c = content(lang, version, url);
    for rows in levels(&c) {
        let widest = rows.iter().map(Row::width).max().unwrap_or(0);
        for (pad, least) in [(PAD, MIN_INNER), (1, 0)] {
            let inner = (widest + 2 * pad).max(least);
            let (w, h) = (inner + 2, rows.len() + 2);
            let (Ok(w), Ok(h)) = (u16::try_from(w), u16::try_from(h)) else {
                continue;
            };
            if w <= area.width && h <= area.height {
                let rect = Rect::new(
                    area.x + (area.width - w) / 2,
                    area.y + (area.height - h) / 2,
                    w,
                    h,
                );
                return Some(Placed { rect, rows, pad });
            }
        }
    }
    None
}

/// The colours, the DOS palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color,
    pub border: Color,
    pub logo: Color,
    pub version: Color,
    pub dedication: Color,
    pub link: Color,
    pub hint: Color,
    pub prompt: Color,
}

impl Palette {
    /// White on blue with a yellow logo; without truecolor each colour is
    /// the nearest of the 256.
    pub fn dos(truecolor: bool) -> Self {
        let c = |r, g, b| {
            let c = Color::Rgb(r, g, b);
            if truecolor {
                c
            } else {
                crate::theme::to_256(c)
            }
        };
        Palette {
            bg: c(0x00, 0x00, 0xAA),
            border: c(0xFF, 0xFF, 0xFF),
            logo: c(0xFF, 0xFF, 0x55),
            version: c(0xAA, 0xAA, 0xAA),
            // light green: nothing else on the screen has it
            dedication: c(0x55, 0xFF, 0x55),
            link: c(0x55, 0xFF, 0xFF),
            hint: c(0xAA, 0xAA, 0xAA),
            prompt: c(0x55, 0xFF, 0xFF),
        }
    }

    fn of(&self, tone: Tone) -> Color {
        match tone {
            Tone::Logo => self.logo,
            Tone::Version => self.version,
            Tone::Dedication => self.dedication,
            Tone::Link => self.link,
            Tone::Hint => self.hint,
            Tone::Prompt => self.prompt,
        }
    }
}

/// Draw `placed` into `buf`; every write stays inside `placed.rect`.
fn paint(buf: &mut Buffer, placed: &Placed, pal: &Palette) {
    let r = placed.rect;
    let bg = Style::default().bg(pal.bg);
    // a wide glyph that begins just left of the box would lose its second half
    if r.x > buf.area.x {
        for y in r.y..r.bottom() {
            if let Some(cell) = buf.cell_mut((r.x - 1, y))
                && cell.symbol().width() > 1
            {
                cell.reset();
            }
        }
    }
    for y in r.y..r.bottom() {
        for x in r.x..r.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
                cell.set_style(bg);
            }
        }
    }
    let inner = usize::from(r.width) - 2;
    let border = bg.fg(pal.border);
    let line = |left: &str, mid: &str, right: &str| format!("{left}{}{right}", mid.repeat(inner));
    buf.set_string(r.x, r.y, line("╔", "═", "╗"), border);
    buf.set_string(r.x, r.bottom() - 1, line("╚", "═", "╝"), border);
    for (i, row) in placed.rows.iter().enumerate() {
        let y = r.y + 1 + i as u16;
        buf.set_string(r.x, y, "║", border);
        buf.set_string(r.right() - 1, y, "║", border);
        let indent = if row.centered {
            inner.saturating_sub(row.width()) / 2
        } else {
            placed.pad
        };
        let mut x = r.x + 1 + indent as u16;
        let end = r.right() - 1;
        for (text, tone) in &row.spans {
            let room = usize::from(end.saturating_sub(x));
            let (next, _) = buf.set_stringn(x, y, text, room, bg.fg(pal.of(*tone)));
            x = next;
        }
    }
}

/// Draw the start screen centred in `area` of `buf`. Returns whether it
/// fitted; when it did not, nothing was touched.
pub fn render_buf(
    buf: &mut Buffer,
    area: Rect,
    lang: Lang,
    version: &str,
    url: &str,
    pal: &Palette,
) -> bool {
    match layout(area.intersection(buf.area), lang, version, url) {
        Some(p) => {
            paint(buf, &p, pal);
            true
        }
        None => false,
    }
}

/// [`render_buf`] on a frame.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    lang: Lang,
    version: &str,
    url: &str,
    pal: &Palette,
) -> bool {
    render_buf(frame.buffer_mut(), area, lang, version, url, pal)
}

/// What a key does while the start screen is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyUse {
    /// Nothing: a release, or a modifier pressed alone.
    Ignore,
    /// Closes the screen and is used up (Esc, Enter, Space).
    Swallow,
    /// Closes the screen, then does what it always does.
    Pass,
}

pub fn key_use(key: &KeyEvent) -> KeyUse {
    if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)) {
        return KeyUse::Ignore;
    }
    // with Ctrl, Alt or the like it is a command, not a way to say "go on"
    let command = KeyModifiers::CONTROL
        | KeyModifiers::ALT
        | KeyModifiers::SUPER
        | KeyModifiers::HYPER
        | KeyModifiers::META;
    let close_only = matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' '));
    if close_only && !key.modifiers.intersects(command) {
        KeyUse::Swallow
    } else {
        KeyUse::Pass
    }
}

/// When the start screen began and how long it stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// Set at the first draw: the time before it (loading the window) is not
    /// part of the four seconds.
    started: Option<SystemTime>,
    timeout: Duration,
}

impl State {
    pub fn new(timeout: Duration) -> Self {
        State {
            started: None,
            timeout,
        }
    }

    /// Note that it is on screen now (only the first call counts).
    pub fn stamp(&mut self, now: SystemTime) {
        self.started.get_or_insert(now);
    }

    /// Whether its time is up. A clock set back restarts the time instead of
    /// keeping the screen up for good.
    pub fn expired(&mut self, now: SystemTime) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        match now.duration_since(started) {
            Ok(shown) => shown >= self.timeout,
            Err(_) => {
                self.started = Some(now);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const VER: &str = "0.1.0";
    const URL: &str = "https://github.com/hunchulchoi/hdir";
    const WHITE: Color = Color::Rgb(0xFF, 0xFF, 0xFF);
    const YELLOW: Color = Color::Rgb(0xFF, 0xFF, 0x55);
    const BLUE: Color = Color::Rgb(0x00, 0x00, 0xAA);

    fn dos() -> Palette {
        Palette::dos(true)
    }

    fn drawn(lang: Lang, w: u16, h: u16) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let a = f.area();
            render(f, a, lang, VER, URL, &dos());
        })
        .unwrap();
        t.backend().buffer().clone()
    }

    /// The text of columns `x0..x1` of row `y`; a wide glyph counts once.
    fn text(buf: &Buffer, y: u16, x0: u16, x1: u16) -> String {
        let mut s = String::new();
        let mut x = x0;
        while x < x1 {
            let sym = buf[(x, y)].symbol();
            s.push_str(sym);
            x += sym.width().max(1) as u16;
        }
        s
    }

    /// The box as lines with the closing border cut off and the blanks before
    /// it trimmed; asserts that the border really is in the last column.
    fn box_lines(buf: &Buffer, r: Rect) -> Vec<String> {
        (r.y..r.y + r.height)
            .map(|y| {
                let line = text(buf, y, r.x, r.x + r.width);
                assert_eq!(
                    line.width(),
                    r.width as usize,
                    "row {y} is as wide as the box: {line:?}"
                );
                let last = line.chars().last().unwrap();
                assert!("╗║╝".contains(last), "row {y} ends with a border: {line:?}");
                let first = line.chars().next().unwrap();
                assert!(
                    "╔║╚".contains(first),
                    "row {y} starts with a border: {line:?}"
                );
                let mut body = line;
                body.pop();
                body.trim_end().to_string()
            })
            .collect()
    }

    fn rule(left: char) -> String {
        format!("{left}{}", "═".repeat(50))
    }

    #[test]
    fn the_logo_uses_only_full_and_half_blocks_one_column_wide() {
        for row in LOGO {
            for ch in row.chars() {
                assert!(" █▀▄".contains(ch), "{ch:?}");
                assert_eq!(ch.to_string().width(), 1, "{ch:?}");
            }
            assert!(row.width() <= LOGO_W);
        }
        assert_eq!(LOGO[1].width(), LOGO_W, "the widest row sets the gap");
    }

    fn snapshot(lang: Lang, prompt_indent: usize, rows: [&str; 8]) {
        let buf = drawn(lang, 60, 17);
        let r = layout(Rect::new(0, 0, 60, 17), lang, VER, URL)
            .unwrap()
            .rect;
        assert_eq!(r, Rect::new(4, 1, 52, 15), "centred in 60x17");
        let [d1, d2, url, keys, ..] = rows;
        let want = vec![
            rule('╔'),
            "║".to_string(),
            "║     █       █ ▀".to_string(),
            "║     █▀▀▄ ▄▀▀█ █ █▀▀    Ver 0.1.0".to_string(),
            "║     █  █ ▀▄▄█ █ █".to_string(),
            "║".to_string(),
            format!("║     {d1}"),
            format!("║     {d2}"),
            "║".to_string(),
            format!("║     {url}"),
            "║".to_string(),
            format!("║     {keys}"),
            "║".to_string(),
            format!("║{}{}", " ".repeat(prompt_indent), rows[4]),
            rule('╚'),
        ];
        assert_eq!(box_lines(&buf, r), want);
    }

    #[test]
    fn the_korean_box_matches_the_snapshot() {
        snapshot(
            Lang::Ko,
            11,
            [
                "Mdir과 함께했던 시간들을 추억하며",
                "최정한님께 바칩니다",
                URL,
                "F1 도움말   F9 메뉴   F10 끝내기",
                "아무 키나 누르면 시작합니다",
                "",
                "",
                "",
            ],
        );
    }

    #[test]
    fn the_english_box_matches_the_snapshot() {
        snapshot(
            Lang::En,
            14,
            [
                "Remembering the days spent with Mdir,",
                "dedicated to Choi Jung-han (최정한)",
                URL,
                "F1 Help   F9 Menu   F10 Quit",
                "Press any key to start",
                "",
                "",
                "",
            ],
        );
    }

    #[test]
    fn the_version_comes_from_the_caller() {
        let area = Rect::new(0, 0, 60, 17);
        let mut buf = Buffer::empty(area);
        render_buf(&mut buf, area, Lang::En, "12.3.4-rc1", URL, &dos());
        let r = layout(area, Lang::En, "12.3.4-rc1", URL).unwrap().rect;
        assert!(box_lines(&buf, r)[3].ends_with("Ver 12.3.4-rc1"));
    }

    #[test]
    fn a_long_url_widens_the_box_and_still_lines_up() {
        let url = "https://example.com/a/very/long/path/that/goes/on/and/on/hdir";
        for lang in [Lang::Ko, Lang::En] {
            let area = Rect::new(0, 0, 100, 20);
            let mut buf = Buffer::empty(area);
            assert!(render_buf(&mut buf, area, lang, VER, url, &dos()));
            let r = layout(area, lang, VER, url).unwrap().rect;
            assert_eq!(r.width as usize, url.len() + 2 * PAD + 2);
            let lines = box_lines(&buf, r);
            assert!(lines.iter().any(|l| l.ends_with(url)));
        }
    }

    #[test]
    fn the_box_has_the_dos_colours() {
        let buf = drawn(Lang::Ko, 60, 17);
        let at = |x: u16, y: u16| &buf[(x, y)];
        // the corner: white double border on blue
        assert_eq!(at(4, 1).symbol(), "╔");
        assert_eq!((at(4, 1).fg, at(4, 1).bg), (WHITE, BLUE));
        assert_eq!((at(55, 15).symbol(), at(55, 15).fg), ("╝", WHITE));
        assert_eq!(at(20, 1).symbol(), "═");
        // an empty cell inside is blue
        assert_eq!((at(10, 2).symbol(), at(10, 2).bg), (" ", BLUE));
        // the logo is yellow
        assert_eq!((at(10, 3).symbol(), at(10, 3).fg), ("█", YELLOW));
        assert_eq!(at(10, 3).bg, BLUE);
        // outside the box nothing changed
        assert_eq!(at(3, 1).bg, Color::Reset);
        assert_eq!(at(56, 1).bg, Color::Reset);
        assert_eq!(at(10, 0).bg, Color::Reset);
        assert_eq!(at(10, 16).bg, Color::Reset);
    }

    #[test]
    fn the_dedication_stands_out_from_everything_else() {
        let p = dos();
        for other in [p.logo, p.version, p.link, p.hint, p.prompt, p.border, p.bg] {
            assert_ne!(p.dedication, other);
        }
        let buf = drawn(Lang::Ko, 60, 17);
        // the dedication rows: first and second line, first glyph
        for y in [7, 8] {
            let c = &buf[(10, y)];
            assert_eq!(c.fg, p.dedication, "row {y}: {:?}", c.symbol());
            assert_eq!(c.bg, p.bg);
        }
        // light grey or cyan for the rest
        let grey = Color::Rgb(0xAA, 0xAA, 0xAA);
        let cyans = [Color::Rgb(0x55, 0xFF, 0xFF), Color::Rgb(0x00, 0xAA, 0xAA)];
        for c in [p.version, p.link, p.hint, p.prompt] {
            assert!(c == grey || cyans.contains(&c), "{c:?}");
        }
        assert_eq!(buf[(10, 10)].fg, p.link, "the first letter of the link");
    }

    #[test]
    fn without_truecolor_every_colour_is_one_of_the_256() {
        let p = Palette::dos(false);
        for c in [
            p.bg,
            p.border,
            p.logo,
            p.version,
            p.dedication,
            p.link,
            p.hint,
            p.prompt,
        ] {
            assert!(matches!(c, Color::Indexed(_)), "{c:?}");
        }
        assert_eq!(p.bg, crate::theme::to_256(BLUE));
    }

    #[test]
    fn the_box_shrinks_in_a_sensible_order() {
        // (rows available, height of the box that is drawn)
        for (h, want) in [
            (40, 15),
            (15, 15),
            (14, 11),
            (11, 11),
            (10, 8),
            (8, 8),
            (7, 7),
            (6, 5),
            (5, 5),
            (4, 3),
            (3, 3),
        ] {
            let p = layout(Rect::new(0, 0, 80, h), Lang::Ko, VER, URL).unwrap();
            assert_eq!(p.rect.height, want, "{h} rows");
        }
        assert!(layout(Rect::new(0, 0, 80, 2), Lang::Ko, VER, URL).is_none());
    }

    #[test]
    fn what_is_dropped_is_the_link_and_keys_first_then_the_prompt() {
        let all = |h| {
            let area = Rect::new(0, 0, 80, h);
            let mut buf = Buffer::empty(area);
            render_buf(&mut buf, area, Lang::Ko, VER, URL, &dos());
            (0..h).map(|y| text(&buf, y, 0, 80)).collect::<String>()
        };
        let has = |s: &str, what: &str| s.contains(what);
        let full = all(15);
        for w in [
            "hdir",
            "Ver 0.1.0",
            "최정한님께",
            "https://",
            "F10 끝내기",
            "아무 키나",
        ] {
            assert!(has(&full, w) || w == "hdir", "{w}");
        }
        let no_link = all(8);
        assert!(!has(&no_link, "https://") && !has(&no_link, "F10"));
        assert!(has(&no_link, "아무 키나") && has(&no_link, "최정한님께"));
        let no_prompt = all(7);
        assert!(!has(&no_prompt, "아무 키나") && has(&no_prompt, "최정한님께"));
        let logo_only = all(5);
        assert!(!has(&logo_only, "최정한") && has(&logo_only, "Ver 0.1.0"));
        let line = all(3);
        assert!(has(&line, "hdir Ver 0.1.0"));
    }

    #[test]
    fn the_box_narrows_before_it_drops_anything() {
        // 39 columns is the full screen with one column of padding
        let p = layout(Rect::new(0, 0, 39, 40), Lang::Ko, VER, URL).unwrap();
        assert_eq!((p.rect.width, p.rect.height), (39, 15));
        // 38 cannot hold the link: the link and keys go
        let p = layout(Rect::new(0, 0, 38, 40), Lang::Ko, VER, URL).unwrap();
        assert_eq!(p.rect.height, 8);
        let p = layout(Rect::new(0, 0, 19, 40), Lang::Ko, VER, URL).unwrap();
        assert_eq!((p.rect.width, p.rect.height), (18, 3), "one line");
        assert!(layout(Rect::new(0, 0, 17, 40), Lang::Ko, VER, URL).is_none());
    }

    #[test]
    fn every_size_down_to_1x1_is_safe_and_stays_in_its_area() {
        for lang in [Lang::Ko, Lang::En] {
            for w in 0..=64u16 {
                for h in 0..=18u16 {
                    // an area inside a bigger buffer: nothing outside it may change
                    let whole = Rect::new(0, 0, w + 7, h + 5);
                    let area = Rect::new(3, 2, w, h);
                    let mut buf = Buffer::empty(whole);
                    let shown = render_buf(&mut buf, area, lang, VER, URL, &dos());
                    assert_eq!(shown, layout(area, lang, VER, URL).is_some());
                    for y in 0..whole.height {
                        for x in 0..whole.width {
                            let inside = x >= 3 && x < 3 + w && y >= 2 && y < 2 + h;
                            if !inside {
                                assert_eq!(
                                    buf[(x, y)],
                                    ratatui::buffer::Cell::default(),
                                    "{w}x{h} {lang:?} wrote at {x},{y}"
                                );
                            }
                        }
                    }
                    if let Some(p) = layout(area, lang, VER, URL) {
                        assert!(area.contains((p.rect.x, p.rect.y).into()));
                        assert!(p.rect.right() <= area.right() && p.rect.bottom() <= area.bottom());
                        // the borders line up whatever the language and size
                        box_lines(&buf, p.rect);
                    } else {
                        assert!(!shown);
                    }
                }
            }
        }
    }

    #[test]
    fn a_frame_of_any_size_draws_without_panicking() {
        for (w, h) in [(0, 0), (1, 1), (2, 2), (3, 3), (18, 3), (52, 15), (200, 60)] {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| {
                let a = f.area();
                render(f, a, Lang::Ko, VER, URL, &dos());
            })
            .unwrap();
        }
    }

    #[test]
    fn it_clears_a_wide_glyph_it_cuts_through() {
        // a wide glyph from the panels begins just left of the box
        let area = Rect::new(0, 0, 60, 17);
        let mut buf = Buffer::empty(area);
        buf.set_string(3, 5, "한한", Style::default());
        render_buf(&mut buf, area, Lang::Ko, VER, URL, &dos());
        assert_eq!(
            buf[(3, 5)].symbol(),
            " ",
            "the half left of the box is gone"
        );
        assert_eq!(buf[(4, 5)].symbol(), "║");
    }

    #[test]
    fn keys_close_it_and_some_do_nothing_else() {
        let press = |code, m| KeyEvent::new_with_kind(code, m, KeyEventKind::Press);
        let none = KeyModifiers::NONE;
        for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char(' ')] {
            assert_eq!(key_use(&press(code, none)), KeyUse::Swallow, "{code:?}");
            assert_eq!(
                key_use(&press(code, KeyModifiers::SHIFT)),
                KeyUse::Swallow,
                "{code:?}"
            );
        }
        for code in [
            KeyCode::Down,
            KeyCode::F(8),
            KeyCode::F(10),
            KeyCode::Char('q'),
            KeyCode::Tab,
            KeyCode::Char('x'),
        ] {
            assert_eq!(key_use(&press(code, none)), KeyUse::Pass, "{code:?}");
        }
        // with Ctrl or Alt it is a command of its own
        assert_eq!(
            key_use(&press(KeyCode::Enter, KeyModifiers::ALT)),
            KeyUse::Pass
        );
        assert_eq!(
            key_use(&press(KeyCode::Char(' '), KeyModifiers::CONTROL)),
            KeyUse::Pass
        );
        // a repeat is a press
        let repeat = KeyEvent::new_with_kind(KeyCode::Down, none, KeyEventKind::Repeat);
        assert_eq!(key_use(&repeat), KeyUse::Pass);
    }

    #[test]
    fn a_release_and_a_lone_modifier_do_not_close_it() {
        let none = KeyModifiers::NONE;
        for code in [KeyCode::Enter, KeyCode::Down, KeyCode::Char('a')] {
            let up = KeyEvent::new_with_kind(code, none, KeyEventKind::Release);
            assert_eq!(key_use(&up), KeyUse::Ignore, "{code:?}");
        }
        let shift = KeyEvent::new_with_kind(
            KeyCode::Modifier(ratatui::crossterm::event::ModifierKeyCode::LeftShift),
            none,
            KeyEventKind::Press,
        );
        assert_eq!(key_use(&shift), KeyUse::Ignore);
    }

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    #[test]
    fn it_expires_four_seconds_after_the_first_draw() {
        let mut s = State::new(SHOW_FOR);
        assert!(
            !s.expired(at(100)),
            "not drawn yet: the clock has not started"
        );
        s.stamp(at(10));
        s.stamp(at(12));
        assert!(!s.expired(at(10)));
        assert!(!s.expired(at(13)));
        assert!(
            !s.expired(at(14) - Duration::from_millis(1)),
            "just under four seconds"
        );
        assert!(
            s.expired(at(14)),
            "four seconds, counted from the first stamp"
        );
        assert!(s.expired(at(60)));
    }

    #[test]
    fn a_clock_set_back_does_not_keep_it_up_for_good() {
        let mut s = State::new(SHOW_FOR);
        s.stamp(at(100));
        assert!(!s.expired(at(50)), "the clock jumped back: start over");
        assert!(!s.expired(at(53)));
        assert!(s.expired(at(54)));
    }

    #[test]
    fn the_default_time_is_four_seconds() {
        assert_eq!(SHOW_FOR, Duration::from_secs(4));
    }
}
