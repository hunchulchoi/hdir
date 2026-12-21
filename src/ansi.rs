//! A small, safe ANSI reader for the output of preview hooks: SGR colours
//! and styles become ratatui styles; every other escape sequence and every
//! control character is dropped. Pure text in, lines out; no IO.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// Columns a tab stops at.
const TAB: usize = 4;

/// Zero-width characters kept in a row; the rest of a run is dropped.
const MAX_MARKS: usize = 8;

/// Turns `text` into styled lines. The SGR state carries over from one
/// line to the next (as it does on a terminal). A trailing `\n` does not
/// add an empty line.
pub fn parse_lines(text: &str) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut b = Builder::default();
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' => out.push(b.finish_line()),
            '\x1b' => escape(&mut it, &mut b),
            // the 8-bit forms of CSI and of the string introducers
            '\u{9b}' => csi(&mut it, &mut b),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => string_seq(&mut it),
            '\t' => {
                let n = TAB - b.col % TAB;
                b.push_str(&" ".repeat(n), n);
                b.marks = 0;
            }
            c if c.is_control() || is_invisible(c) => {}
            c => {
                let w = c.width().unwrap_or(0);
                if w == 0 {
                    // a flood of combining marks is not kept whole
                    if b.marks >= MAX_MARKS {
                        continue;
                    }
                    b.marks += 1;
                } else {
                    b.marks = 0;
                }
                let mut tmp = [0u8; 4];
                b.push_str(c.encode_utf8(&mut tmp), w);
            }
        }
    }
    if !b.spans.is_empty() || !b.buf.is_empty() {
        out.push(b.finish_line());
    }
    out
}

/// Bidi controls and zero-width characters: they reorder or hide text.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

#[derive(Default)]
struct Builder {
    spans: Vec<Span<'static>>,
    buf: String,
    style: Style,
    col: usize,
    /// Zero-width characters in a row so far.
    marks: usize,
}

impl Builder {
    fn push_str(&mut self, s: &str, cols: usize) {
        self.buf.push_str(s);
        self.col += cols;
    }

    fn flush(&mut self) {
        if !self.buf.is_empty() {
            self.spans
                .push(Span::styled(std::mem::take(&mut self.buf), self.style));
        }
    }

    fn finish_line(&mut self) -> Line<'static> {
        self.flush();
        self.col = 0;
        Line::from(std::mem::take(&mut self.spans))
    }
}

/// Reads what follows an ESC. Whatever is not a colour is consumed and
/// dropped; a sequence that breaks off (a control character, a newline,
/// the end of the text) ends there, and that character is not eaten.
fn escape(it: &mut std::iter::Peekable<std::str::Chars<'_>>, b: &mut Builder) {
    match it.peek().copied() {
        Some('[') => {
            it.next();
            csi(it, b);
        }
        // OSC, DCS, SOS, PM, APC: a string up to BEL or ST
        Some(']' | 'P' | 'X' | '^' | '_') => {
            it.next();
            string_seq(it);
        }
        // charset selection and the like: intermediates, then a final byte
        Some('\x20'..='\x2f') => {
            while matches!(it.peek(), Some('\x20'..='\x2f')) {
                it.next();
            }
            if matches!(it.peek(), Some('\x30'..='\x7e')) {
                it.next();
            }
        }
        None | Some('\n' | '\x1b') => {}
        Some(_) => {
            it.next();
        }
    }
}

/// The rest of a CSI sequence (after `ESC [` or U+009B): only SGR (`m`)
/// does anything. A control character or the end of the text breaks it off
/// there, and that character is not eaten.
fn csi(it: &mut std::iter::Peekable<std::str::Chars<'_>>, b: &mut Builder) {
    let mut params = String::new();
    let mut inter = false;
    while let Some(c) = it.peek().copied() {
        match c {
            '\x30'..='\x3f' => params.push(c),
            '\x20'..='\x2f' => inter = true,
            '\x40'..='\x7e' => {
                it.next();
                if c == 'm' && !inter {
                    b.flush();
                    apply_sgr(&params, &mut b.style);
                }
                return;
            }
            _ => return,
        }
        it.next();
    }
}

/// The rest of a string sequence (OSC, DCS, ...): up to BEL or ST. A newline
/// or the end of the text breaks it off.
fn string_seq(it: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = it.peek().copied() {
        match c {
            '\n' => return,
            '\x07' => {
                it.next();
                return;
            }
            '\x1b' => {
                it.next();
                if it.peek() == Some(&'\\') {
                    it.next();
                }
                return;
            }
            _ => {
                it.next();
            }
        }
    }
}

enum Tok {
    Code(u32),
    /// A `:`-separated group such as `38:2::r:g:b`.
    Group(Vec<u32>),
}

fn num(s: &str) -> u32 {
    if s.is_empty() {
        0
    } else {
        s.parse().unwrap_or(u32::MAX)
    }
}

fn apply_sgr(params: &str, st: &mut Style) {
    if !params
        .chars()
        .all(|c| c.is_ascii_digit() || c == ';' || c == ':')
    {
        return; // a private form such as `CSI > 4 ; 2 m`
    }
    let toks: Vec<Tok> = params
        .split(';')
        .map(|g| {
            if g.contains(':') {
                Tok::Group(g.split(':').map(num).collect())
            } else {
                Tok::Code(num(g))
            }
        })
        .collect();
    let mut i = 0;
    while i < toks.len() {
        let code = match &toks[i] {
            Tok::Group(g) => {
                if matches!(g[0], 38 | 48) {
                    let color = match g.get(1) {
                        Some(5) => g
                            .get(2)
                            .and_then(|&n| u8::try_from(n).ok())
                            .map(Color::Indexed),
                        // 38:2:r:g:b or 38:2:colourspace:r:g:b
                        Some(2) if g.len() >= 5 => {
                            rgb(g[g.len() - 3], g[g.len() - 2], g[g.len() - 1])
                        }
                        _ => None,
                    };
                    set_color(st, g[0], color);
                } else {
                    simple(st, g[0]);
                }
                i += 1;
                continue;
            }
            Tok::Code(c) => *c,
        };
        if matches!(code, 38 | 48) {
            let arg = |k: usize| match toks.get(i + k) {
                Some(Tok::Code(n)) => Some(*n),
                _ => None,
            };
            match arg(1) {
                Some(5) => {
                    let c = arg(2)
                        .and_then(|n| u8::try_from(n).ok())
                        .map(Color::Indexed);
                    set_color(st, code, c);
                    i += 3;
                }
                Some(2) => {
                    let c = match (arg(2), arg(3), arg(4)) {
                        (Some(r), Some(g), Some(bl)) => rgb(r, g, bl),
                        _ => return,
                    };
                    set_color(st, code, c);
                    i += 5;
                }
                _ => return,
            }
        } else {
            simple(st, code);
            i += 1;
        }
    }
}

fn rgb(r: u32, g: u32, b: u32) -> Option<Color> {
    Some(Color::Rgb(
        u8::try_from(r).ok()?,
        u8::try_from(g).ok()?,
        u8::try_from(b).ok()?,
    ))
}

fn set_color(st: &mut Style, which: u32, c: Option<Color>) {
    if let Some(c) = c {
        *st = if which == 38 { st.fg(c) } else { st.bg(c) };
    }
}

fn simple(st: &mut Style, code: u32) {
    const NORMAL: [Color; 8] = [
        Color::Black,
        Color::Red,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
        Color::Cyan,
        Color::Gray,
    ];
    const BRIGHT: [Color; 8] = [
        Color::DarkGray,
        Color::LightRed,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::White,
    ];
    let m = |s: Style, add: Modifier| s.add_modifier(add);
    let r = |s: Style, rem: Modifier| s.remove_modifier(rem);
    *st = match code {
        0 => Style::default(),
        1 => m(*st, Modifier::BOLD),
        2 => m(*st, Modifier::DIM),
        3 => m(*st, Modifier::ITALIC),
        4 => m(*st, Modifier::UNDERLINED),
        7 => m(*st, Modifier::REVERSED),
        9 => m(*st, Modifier::CROSSED_OUT),
        22 => r(*st, Modifier::BOLD | Modifier::DIM),
        23 => r(*st, Modifier::ITALIC),
        24 => r(*st, Modifier::UNDERLINED),
        27 => r(*st, Modifier::REVERSED),
        29 => r(*st, Modifier::CROSSED_OUT),
        30..=37 => st.fg(NORMAL[(code - 30) as usize]),
        39 => Style { fg: None, ..*st },
        40..=47 => st.bg(NORMAL[(code - 40) as usize]),
        49 => Style { bg: None, ..*st },
        90..=97 => st.fg(BRIGHT[(code - 90) as usize]),
        100..=107 => st.bg(BRIGHT[(code - 100) as usize]),
        _ => *st,
    };
}

/// The plain text of a line (what a copy would give).
pub fn plain(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Cuts `line` to at most `width` display columns (never in the middle
/// of a wide character), keeping the span styles.
pub fn clip_line(line: &Line<'static>, width: usize) -> Line<'static> {
    let mut left = width;
    let mut marks = 0;
    let mut spans = Vec::new();
    'spans: for s in &line.spans {
        let mut kept = String::new();
        for c in s.content.chars() {
            if left == 0 {
                // nothing more can show: stop reading, not only copying
                if !kept.is_empty() {
                    spans.push(Span::styled(kept, s.style));
                }
                break 'spans;
            }
            let w = c.width().unwrap_or(0);
            if w == 0 {
                if marks >= MAX_MARKS {
                    continue;
                }
                marks += 1;
            } else {
                marks = 0;
            }
            if w > left {
                left = 0;
                continue;
            }
            left -= w;
            kept.push(c);
        }
        if !kept.is_empty() {
            spans.push(Span::styled(kept, s.style));
        }
    }
    Line {
        style: line.style,
        alignment: line.alignment,
        spans,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Vec<Line<'static>> {
        parse_lines(s)
    }

    fn texts(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(plain).collect()
    }

    #[test]
    fn plain_text_is_one_unstyled_span_per_line() {
        let l = p("hello\n둘째 줄\n");
        assert_eq!(texts(&l), ["hello", "둘째 줄"]);
        assert_eq!(l[0].spans.len(), 1);
        assert_eq!(l[0].spans[0].style, Style::default());
    }

    #[test]
    fn crlf_and_a_missing_final_newline_are_fine() {
        assert_eq!(texts(&p("a\r\nb")), ["a", "b"]);
        assert_eq!(texts(&p("a\n\nb\n")), ["a", "", "b"]);
        assert!(p("").is_empty());
    }

    #[test]
    fn sixteen_colours_bold_and_reset() {
        let l = p("\x1b[1;31mred\x1b[0m plain \x1b[92mgreen\x1b[m");
        let s = &l[0].spans;
        assert_eq!(s[0].content, "red");
        assert_eq!(
            s[0].style,
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        );
        assert_eq!(s[1].content, " plain ");
        assert_eq!(s[1].style, Style::default());
        assert_eq!(s[2].style, Style::default().fg(Color::LightGreen));
    }

    #[test]
    fn background_colours_and_default_colour_codes() {
        let l = p("\x1b[44;37mx\x1b[39my\x1b[49mz");
        let s = &l[0].spans;
        assert_eq!(s[0].style, Style::default().fg(Color::Gray).bg(Color::Blue));
        assert_eq!(s[1].style, Style::default().bg(Color::Blue));
        assert_eq!(s[2].style, Style::default());
    }

    #[test]
    fn colours_256_and_true_colour() {
        let l = p("\x1b[38;5;196ma\x1b[48;5;21mb\x1b[38;2;1;2;3mc\x1b[0m");
        let s = &l[0].spans;
        assert_eq!(s[0].style.fg, Some(Color::Indexed(196)));
        assert_eq!(s[1].style.bg, Some(Color::Indexed(21)));
        assert_eq!(s[2].style.fg, Some(Color::Rgb(1, 2, 3)));
        // the colon form carries the same numbers
        let l = p("\x1b[38:2::9:8:7mx");
        assert_eq!(l[0].spans[0].style.fg, Some(Color::Rgb(9, 8, 7)));
    }

    #[test]
    fn a_broken_extended_colour_is_ignored_not_misread() {
        let l = p("\x1b[38;5;300mx\x1b[38;2;1;2mq\x1b[38mr");
        assert_eq!(texts(&l), ["xqr"]);
        assert!(l[0].spans.iter().all(|s| s.style.fg.is_none()));
    }

    #[test]
    fn modifiers_turn_on_and_off() {
        let l = p("\x1b[1;3;4;7;9ma\x1b[22;23;24;27;29mb");
        let on = Modifier::BOLD
            | Modifier::ITALIC
            | Modifier::UNDERLINED
            | Modifier::REVERSED
            | Modifier::CROSSED_OUT;
        assert_eq!(l[0].spans[0].style.add_modifier, on);
        assert!(l[0].spans[1].style.add_modifier.is_empty());
        assert!(l[0].spans[1].style.sub_modifier.contains(on));
    }

    #[test]
    fn style_carries_over_to_the_next_line() {
        let l = p("\x1b[31ma\nb\x1b[0m\nc");
        assert_eq!(l[1].spans[0].style.fg, Some(Color::Red));
        assert_eq!(l[2].spans[0].style, Style::default());
    }

    #[test]
    fn osc_titles_and_links_are_removed_with_either_terminator() {
        let l = p("a\x1b]0;evil title\x07b\x1b]8;;http://x\x1b\\c\x1b]52;c;QUJD\x07d");
        assert_eq!(texts(&l), ["abcd"]);
    }

    #[test]
    fn cursor_moves_clears_and_other_csi_are_removed() {
        let l = p("a\x1b[2Jb\x1b[10;20Hc\x1b[?25ld\x1b[1Ae\x1b[Kf\x1b[6n");
        assert_eq!(texts(&l), ["abcdef"]);
    }

    #[test]
    fn charset_and_single_char_escapes_are_removed() {
        assert_eq!(texts(&p("a\x1b(0b\x1bcc\x1b=d\x1b7e")), ["abcde"]);
    }

    #[test]
    fn a_truncated_escape_at_the_end_is_dropped() {
        assert_eq!(texts(&p("a\x1b")), ["a"]);
        assert_eq!(texts(&p("a\x1b[")), ["a"]);
        assert_eq!(texts(&p("a\x1b[31")), ["a"]);
        assert_eq!(texts(&p("a\x1b]0;never ends")), ["a"]);
    }

    #[test]
    fn an_unfinished_escape_does_not_eat_the_next_line() {
        assert_eq!(
            texts(&p("a\x1b]0;x\nnext\nb\x1b[12\nc")),
            ["a", "next", "b", "c"]
        );
        // a control char inside a CSI breaks it; the char is not lost
        assert_eq!(texts(&p("a\x1b[1\x01b")), ["ab"]);
    }

    #[test]
    fn control_bidi_and_zero_width_characters_are_removed() {
        assert_eq!(
            texts(&p("a\x07b\x00c\u{7f}d\u{202e}e\u{200b}f\u{85}g")),
            ["abcdefg"]
        );
    }

    #[test]
    fn tabs_expand_to_the_next_stop() {
        assert_eq!(texts(&p("a\tb\nab\tc\n한\td")), ["a   b", "ab  c", "한  d"]);
    }

    #[test]
    fn a_c1_csi_is_read_like_esc_bracket() {
        let l = p("a\u{9b}31mb\u{9b}2Jc\u{9b}1");
        assert_eq!(texts(&l), ["abc"]);
        assert_eq!(l[0].spans[1].content, "bc");
        assert_eq!(l[0].spans[1].style.fg, Some(Color::Red));
    }

    #[test]
    fn a_flood_of_combining_marks_is_bounded() {
        let flood = format!("a{}b", "\u{301}".repeat(1_000_000));
        let l = p(&flood);
        assert!(plain(&l[0]).chars().count() <= 20, "{}", plain(&l[0]).len());
        assert!(plain(&l[0]).ends_with('b'));
        // a line built by hand: clip does not copy what cannot show
        let manual = Line::from(format!("abc{}", "\u{301}".repeat(1_000_000)));
        assert_eq!(plain(&clip_line(&manual, 3)), "abc");
        let manual = Line::from(format!("a{}", "\u{301}".repeat(1_000_000)));
        assert!(plain(&clip_line(&manual, 5)).chars().count() <= 20);
    }

    #[test]
    fn clip_cuts_by_columns_and_keeps_styles() {
        let l = p("\x1b[31mab\x1b[32mcd한글");
        let c = clip_line(&l[0], 5);
        assert_eq!(plain(&c), "abcd");
        assert_eq!(c.spans[0].style.fg, Some(Color::Red));
        assert_eq!(c.spans[1].style.fg, Some(Color::Green));
        let c = clip_line(&l[0], 6);
        assert_eq!(plain(&c), "abcd한");
        assert_eq!(plain(&clip_line(&l[0], 0)), "");
        assert_eq!(plain(&clip_line(&l[0], 99)), "abcd한글");
    }
}
