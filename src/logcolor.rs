//! Colours for the parts of a log line (HDIR-414): level words, times,
//! numbers, addresses, paths, keys, quoted text. The parts are found by the
//! `tailspin` crate; which colour a part has is decided here, by the theme.

use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tailspin::Highlighter;
use tailspin::config::{
    DateTimeConfig, DurationConfig, EmailConfig, IpV4Config, IpV6Config, JsonConfig,
    KeyValueConfig, KeywordConfig, NumberConfig, PointerConfig, QuoteConfig, RegexConfig,
    UnixProcessConfig, UrlConfig, UuidConfig,
};
use tailspin::style::Color as Mark;
use unicode_segmentation::GraphemeCursor;

use crate::theme::Theme;

/// A longer line is drawn plain: nobody reads that much of one, and it would
/// be searched again at every draw.
pub const MAX_BYTES: usize = 8 * 1024;

/// What a piece of a log line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
    Time,
    Number,
    /// A URL, an IP address, an e-mail address.
    Address,
    Path,
    /// The `key=` of `key=value`, and the marks of JSON.
    Key,
    Quote,
    /// A UUID, a pointer, `name[pid]`.
    Id,
}

impl Part {
    pub const ALL: [Part; 12] = [
        Part::Error,
        Part::Warn,
        Part::Info,
        Part::Debug,
        Part::Trace,
        Part::Time,
        Part::Number,
        Part::Address,
        Part::Path,
        Part::Key,
        Part::Quote,
        Part::Id,
    ];
}

/// The words of the levels, as logs write them. (Only whole words count; the
/// letters of Korean are no part of a word for the finder, so an ending may
/// follow.)
const LEVELS: [(Part, &[&str]); 5] = [
    (
        Part::Error,
        &[
            "ERROR", "Error", "error", "ERR", "FATAL", "Fatal", "fatal", "CRITICAL", "Critical",
            "critical", "CRIT", "PANIC", "Panic", "panic", "EMERG", "ALERT", "SEVERE", "FAILED",
            "Failed", "failed", "FAILURE", "Failure", "failure", "오류", "에러", "실패",
        ],
    ),
    (
        Part::Warn,
        &[
            "WARN", "Warn", "warn", "WARNING", "Warning", "warning", "WRN", "경고",
        ],
    ),
    (Part::Info, &["INFO", "Info", "info", "INF", "NOTICE"]),
    (Part::Debug, &["DEBUG", "Debug", "debug", "DBG"]),
    (Part::Trace, &["TRACE", "Trace", "trace", "TRC"]),
];

/// The colour `tailspin` writes for a part. It stands for the part and is
/// never shown: [`Colours`] has what is.
const MARKS: [(Part, Mark); Part::ALL.len()] = [
    (Part::Error, Mark::Red),
    (Part::Warn, Mark::Yellow),
    (Part::Info, Mark::Green),
    (Part::Debug, Mark::Cyan),
    (Part::Trace, Mark::BrightBlack),
    (Part::Time, Mark::Blue),
    (Part::Number, Mark::BrightCyan),
    (Part::Address, Mark::BrightBlue),
    (Part::Path, Mark::BrightGreen),
    (Part::Key, Mark::Magenta),
    (Part::Quote, Mark::BrightYellow),
    (Part::Id, Mark::BrightMagenta),
];

fn mark(part: Part) -> tailspin::style::Style {
    let of = MARKS.iter().find(|(p, _)| *p == part);
    tailspin::style::Style::new().fg(of.expect("every part has a mark").1)
}

/// A path of two names or more, at the start of a word or behind what a log
/// puts before one: `file=/var/log/x`, `"C:\Users\me"`. (`tailspin` itself
/// knows them behind a blank only, and none of Windows.)
const PATH: &str = r#"(?x)
    (?: ^ | [\s="'(\[<,;] )
    (
        (?: ~ | \.{1,2} )? / [\w.@%+~-]+ (?: / [\w.@%+~-]+ )+ /?
      | (?: ~ | \.{1,2} ) / [\w.@%+~-]+ /?
      | [A-Za-z]: \\ [\w.@%+~()-]+ (?: \\ [\w.@%+~()-]+ )* \\?
    )
"#;

/// The times of web servers (`26/Dec/2026:16:05:13 +0900`) and of syslog
/// (`Dec 26 16:05:09`), which `tailspin` finds in part only.
const TIME: &str = r"(?x) \b (?:
    \d{1,2} / [A-Z][a-z]{2} / \d{4} : \d{2}:\d{2}:\d{2} (?: \x20 [+-]\d{4} )?
  | (?: Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec ) \x20{1,2} \d{1,2} \x20 \d{2}:\d{2}:\d{2}
) \b";

/// The finders, the first that finds a piece has it. `None` if they could not
/// be made (the patterns are fixed, so a test would say so).
static FINDERS: LazyLock<Option<Highlighter>> = LazyLock::new(|| {
    let [time, address, path, key] = [Part::Time, Part::Address, Part::Path, Part::Key].map(mark);
    let [id, number, quote] = [Part::Id, Part::Number, Part::Quote].map(mark);
    let levels = LEVELS.iter().map(|(part, words)| KeywordConfig {
        words: words.iter().map(ToString::to_string).collect(),
        style: mark(*part),
    });
    Highlighter::builder()
        .with_json_highlighter(JsonConfig {
            key,
            quote_token: key,
            curly_bracket: key,
            square_bracket: key,
            comma: key,
            colon: key,
        })
        .with_regex_highlighter(RegexConfig {
            regex: TIME.into(),
            style: time,
        })
        .with_date_time_highlighter(DateTimeConfig {
            date: time,
            time,
            zone: time,
            separator: time,
        })
        .with_ip_v4_highlighter(IpV4Config {
            number: address,
            separator: address,
        })
        .with_ip_v6_highlighter(IpV6Config {
            number: address,
            letter: address,
            separator: address,
        })
        .with_url_highlighter(UrlConfig {
            http: address,
            https: address,
            host: address,
            path: address,
            query_params_key: address,
            query_params_value: address,
            symbols: address,
        })
        .with_email_highlighter(EmailConfig {
            local_part: address,
            at_sign: address,
            domain: address,
            dot: address,
        })
        .with_regex_highlighter(RegexConfig {
            regex: PATH.into(),
            style: path,
        })
        .with_key_value_highlighter(KeyValueConfig {
            key,
            separator: key,
        })
        .with_keyword_highlighters(levels.collect())
        .with_uuid_highlighter(UuidConfig {
            number: id,
            letter: id,
            separator: id,
        })
        .with_pointer_highlighter(PointerConfig {
            number: id,
            letter: id,
            x: id,
        })
        .with_unix_process_highlighter(UnixProcessConfig {
            name: id,
            id,
            bracket: id,
        })
        .with_duration_highlighter(DurationConfig {
            value: number,
            separator: number,
            unit: number,
        })
        .with_number_highlighter(NumberConfig { style: number })
        .with_quote_highlighter(QuoteConfig {
            quote_token: b'"',
            style: quote,
        })
        .build()
        .ok()
});

/// The parts of one line in order: byte ranges that do not overlap.
pub fn parts(line: &str) -> Vec<(Range<usize>, Part)> {
    // (with a sequence of its own the marks could not be told from it)
    if line.is_empty() || line.len() > MAX_BYTES || line.contains('\x1b') {
        return Vec::new();
    }
    let Some(finders) = FINDERS.as_ref() else {
        return Vec::new();
    };
    let mut found = read_marks(line, &finders.apply(line)).unwrap_or_default();
    // the finder leaves the `://` of an address out
    found.dedup_by(|next, last| {
        let of_one = last.1 == Part::Address && next.1 == Part::Address;
        let joined = of_one && line.get(last.0.end..next.0.start) == Some("://");
        if joined {
            last.0.end = next.0.end;
        }
        joined
    });
    if !line.is_ascii() {
        whole_letters(line, &mut found);
    }
    found
}

/// Move the ends of the parts behind the marks of the letter they fall into
/// (`ERROR` with an accent on its last letter): a mark that is drawn apart
/// from its letter is lost.
fn whole_letters(line: &str, found: &mut Vec<(Range<usize>, Part)>) {
    let behind = |at: usize| {
        let mut cursor = GraphemeCursor::new(at, line.len(), true);
        match cursor.is_boundary(line, 0) {
            Ok(false) => cursor.next_boundary(line, 0).ok().flatten(),
            _ => Some(at),
        }
        .unwrap_or(line.len())
    };
    let mut from = 0;
    for (r, _) in found.iter_mut() {
        r.start = behind(r.start).max(from);
        r.end = behind(r.end).max(r.start);
        from = r.end;
    }
    found.retain(|(r, _)| !r.is_empty());
}

/// The marks in `marked`, which is `line` with colour sequences put in.
/// `None` if it is anything else.
fn read_marks(line: &str, marked: &str) -> Option<Vec<(Range<usize>, Part)>> {
    let mut out: Vec<(Range<usize>, Part)> = Vec::new();
    let (mut at, mut part) = (0, None);
    let mut pieces = marked.split('\x1b');
    // the text before the first sequence
    let mut texts = vec![(None, pieces.next()?)];
    for piece in pieces {
        let (code, text) = piece.strip_prefix('[')?.split_once('m')?;
        texts.push((Some(code), text));
    }
    for (code, text) in texts {
        if let Some(code) = code {
            part = match code {
                "0" => None,
                code => Some(marked_by(code)?),
            };
        }
        let end = at + text.len();
        if line.get(at..end)? != text {
            return None;
        }
        if let (Some(part), false) = (part, text.is_empty()) {
            match out.last_mut() {
                Some((r, last)) if *last == part && r.end == at => r.end = end,
                _ => out.push((at..end, part)),
            }
        }
        at = end;
    }
    (at == line.len()).then_some(out)
}

/// The part a colour code (`31`, `94`) stands for.
fn marked_by(code: &str) -> Option<Part> {
    let mark = match code {
        "31" => Mark::Red,
        "32" => Mark::Green,
        "33" => Mark::Yellow,
        "34" => Mark::Blue,
        "35" => Mark::Magenta,
        "36" => Mark::Cyan,
        "90" => Mark::BrightBlack,
        "92" => Mark::BrightGreen,
        "93" => Mark::BrightYellow,
        "94" => Mark::BrightBlue,
        "95" => Mark::BrightMagenta,
        "96" => Mark::BrightCyan,
        _ => return None,
    };
    let of = MARKS.iter().find(|(_, m)| *m == mark);
    of.map(|(part, _)| *part)
}

/// Colours for a part, the liked one first: light ones for a dark background,
/// then dark ones for a light one. Of the fixed 240 of the xterm palette, so
/// that they are the same in every terminal and can be reckoned with; the
/// last is the terminal's own, for a background that is not known.
fn wishes(part: Part) -> (&'static [u8], Color) {
    match part {
        Part::Error => (&[203, 210, 217, 224, 160, 124, 88, 52], Color::Red),
        Part::Warn => (&[221, 228, 230, 130, 94, 58, 17], Color::Yellow),
        Part::Info => (&[114, 157, 194, 28, 22], Color::Green),
        Part::Debug => (&[80, 123, 195, 30, 23], Color::Cyan),
        Part::Trace => (&[246, 250, 254, 242, 238, 234], Color::DarkGray),
        Part::Time => (&[110, 153, 189, 25, 24, 18], Color::Blue),
        Part::Number => (&[116, 159, 195, 30, 23], Color::Cyan),
        Part::Address => (&[75, 117, 153, 26, 25, 18], Color::Blue),
        Part::Path => (&[150, 192, 194, 64, 22], Color::Green),
        Part::Key => (&[247, 251, 254, 241, 238, 234], Color::DarkGray),
        Part::Quote => (&[180, 223, 230, 94, 58, 52], Color::Yellow),
        Part::Id => (&[176, 219, 225, 90, 53], Color::Magenta),
    }
}

/// The style of every part on one background of a theme.
pub struct Colours {
    styles: [Style; Part::ALL.len()],
}

impl Colours {
    pub fn new(theme: &Theme, bg: Color) -> Self {
        let base = Style::default().fg(theme.fg).bg(bg);
        let styles = Part::ALL.map(|part| {
            let (wishes, own) = wishes(part);
            let ratio = |c| crate::compare_view::contrast(c, bg);
            let colours = || wishes.iter().map(|&i| Color::Indexed(i));
            let readable = |least| colours().find(|&c| ratio(c).is_some_and(|r| r >= least));
            let fg = match ratio(Color::Indexed(wishes[0])) {
                None => own,
                Some(_) => readable(4.5).or_else(|| readable(3.0)).unwrap_or(theme.fg),
            };
            let style = base.fg(fg);
            match part {
                Part::Error | Part::Warn => style.add_modifier(Modifier::BOLD),
                _ => style,
            }
        });
        Self { styles }
    }

    pub fn style(&self, part: Part) -> Style {
        self.styles[part as usize]
    }
}

/// The parts of one line with their styles, to be asked by position.
pub struct Painted {
    parts: Vec<(Range<usize>, Style)>,
}

impl Painted {
    pub fn new(line: &str, colours: &Colours) -> Self {
        let parts = parts(line).into_iter();
        Self {
            parts: parts.map(|(r, part)| (r, colours.style(part))).collect(),
        }
    }

    /// Nothing in the line has a colour of its own.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The style of the byte at `at`; `None`: the text's own.
    pub fn at(&self, at: usize) -> Option<Style> {
        let i = self.parts.partition_point(|(r, _)| r.end <= at);
        let (r, style) = self.parts.get(i)?;
        r.contains(&at).then_some(*style)
    }

    /// `line` in pieces with their styles, the rest in `base`.
    pub fn line(&self, line: &str, base: Style) -> Line<'static> {
        let mut spans = Vec::with_capacity(self.parts.len() * 2 + 1);
        let mut at = 0;
        let mut push = |r: Range<usize>, style| {
            if !r.is_empty() {
                spans.push(Span::styled(line[r].to_string(), style));
            }
        };
        for (r, style) in &self.parts {
            push(at..r.start, base);
            push(r.clone(), *style);
            at = r.end;
        }
        push(at..line.len(), base);
        Line::from(spans)
    }
}

/// Whether a file is a log by its name: `app.log`, `app.log.1`,
/// `app.log-20261226`, `nohup.out`, `syslog`.
pub fn is_log_path(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy().to_lowercase();
    // what a rotated one gets at its end: a number, a date
    let first = name.trim_end_matches(|c: char| c.is_ascii_digit() || "-._".contains(c));
    [".log", ".out", ".err"]
        .iter()
        .any(|end| first.ends_with(end) && first.len() > end.len())
        || ["syslog", "messages", "dmesg"].contains(&first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;
    use unicode_segmentation::UnicodeSegmentation;

    fn found(line: &str) -> Vec<(&str, Part)> {
        parts(line)
            .into_iter()
            .map(|(r, p)| (&line[r], p))
            .collect()
    }

    fn part_of(line: &str, piece: &str) -> Option<Part> {
        let at = line.find(piece).expect("the piece is in the line");
        parts(line)
            .into_iter()
            .find(|(r, _)| r.start <= at && at + piece.len() <= r.end)
            .map(|(_, p)| p)
    }

    #[test]
    fn a_usual_line_is_told_apart() {
        let line = "2026-12-26 16:05:09.123 ERROR web[4711]: \"no answer\" from 192.0.2.7 \
                    after 30 tries, url=https://example.com/a?b=1 file=/var/log/web/app.log";
        for (piece, want) in [
            ("2026", Part::Time),
            ("16:05:09", Part::Time),
            ("ERROR", Part::Error),
            ("4711", Part::Id),
            ("\"no answer\"", Part::Quote),
            ("192.0.2.7", Part::Address),
            ("30", Part::Number),
            ("url=", Part::Key),
            ("https://example.com/a", Part::Address),
            ("/var/log/web/app.log", Part::Path),
        ] {
            assert_eq!(
                part_of(line, piece),
                Some(want),
                "{piece}: {:?}",
                found(line)
            );
        }
        assert_eq!(part_of(line, "tries"), None);
    }

    #[test]
    fn paths_are_found_where_logs_have_them() {
        for (line, path) in [
            ("open /var/log/app.log now", "/var/log/app.log"),
            ("file=/var/log/app.log", "/var/log/app.log"),
            ("file=\"/var/log/app.log\"", "/var/log/app.log"),
            ("(~/work/hdir/src/)", "~/work/hdir/src/"),
            ("GET /api/v1/users HTTP", "/api/v1/users"),
            ("열기: ./가/나.txt", "./가/나.txt"),
            (r"at C:\Users\me\app.log:12", r"C:\Users\me\app.log"),
            (r#""D:\로그\web""#, r"D:\로그\web"),
        ] {
            assert!(
                found(line).contains(&(path, Part::Path)),
                "{line}: {:?}",
                found(line)
            );
        }
        for line in [
            "and/or", "1/2", "a / b", "// note", "w/o it", r"a\b", "https:/x",
        ] {
            let all = found(line);
            assert!(all.iter().all(|(_, p)| *p != Part::Path), "{line}: {all:?}");
        }
    }

    #[test]
    fn the_times_of_web_and_system_logs_are_one_piece() {
        for (line, time) in [
            (
                "[26/Dec/2026:16:05:13 +0900] x",
                "26/Dec/2026:16:05:13 +0900",
            ),
            ("Dec 26 16:05:09 host sshd[7]: x", "Dec 26 16:05:09"),
            ("Dec  6 16:05:09 host x", "Dec  6 16:05:09"),
            ("Sat Dec 26 16:05:09 2026 x", "Dec 26 16:05:09"),
            ("2026-12-26T16:05:09.123Z x", "2026-12-26T16:05:09.123Z"),
            ("2026/12/26 16:05:09 x", "2026/12/26 16:05:09"),
        ] {
            let all = found(line);
            assert!(all.contains(&(time, Part::Time)), "{line}: {all:?}");
        }
        for line in ["Dec 26", "a 1/Foo/2 b"] {
            assert!(found(line).iter().all(|(_, p)| *p != Part::Time), "{line}");
        }
    }

    #[test]
    fn an_address_is_one_piece() {
        for url in ["https://example.com/a/b?c=1&d=2", "http://192.0.2.7:8080/x"] {
            assert_eq!(found(url), [(url, Part::Address)]);
        }
        assert_eq!(found("ERROR://"), [("ERROR", Part::Error)]);
    }

    #[test]
    fn levels_are_known_in_the_spellings_logs_use() {
        for (words, want) in [
            (
                &[
                    "ERROR", "Error", "error", "ERR", "FATAL", "fatal", "CRITICAL", "PANIC",
                    "panic", "SEVERE", "FAILED", "failed", "오류", "에러", "실패",
                ][..],
                Part::Error,
            ),
            (&["WARN", "warn", "WARNING", "Warning", "경고"], Part::Warn),
            (&["INFO", "info", "NOTICE"], Part::Info),
            (&["DEBUG", "debug"], Part::Debug),
            (&["TRACE", "trace"], Part::Trace),
        ] {
            for word in words {
                for line in [
                    format!("{word} something"),
                    format!("[{word}] something"),
                    format!("level={word} msg=x"),
                    format!("{{\"level\":\"{word}\",\"msg\":\"x\"}}"),
                ] {
                    assert_eq!(
                        part_of(&line, word),
                        Some(want),
                        "{line}: {:?}",
                        found(&line)
                    );
                }
            }
        }
        // a level is a word of its own
        for line in ["terrors", "information", "no_error_here", "debugger"] {
            assert_eq!(found(line), [], "{line}");
        }
        // the name of a file or a key is no level
        assert_eq!(part_of("open /var/log/error/x", "error"), Some(Part::Path));
        assert_eq!(part_of("error=none", "error"), Some(Part::Key));
    }

    #[test]
    fn what_is_found_lies_in_the_line_in_order() {
        // pieces that begin, end and break off every kind of part, joined in
        // an order without a pattern
        let pieces = [
            "2026-12-26",
            "T16:05:09Z",
            "16:05",
            "한글",
            "é",
            "e\u{301}",
            "👩‍💻",
            "\"",
            "'",
            "=",
            "a=",
            "/",
            "/var/로그/",
            "http://",
            "https://예.example/",
            "192.0.2.7",
            "2001:db8::1",
            ":",
            "::",
            "[",
            "]",
            "{",
            "}",
            "{\"a\":",
            ",",
            "ERROR",
            "오류",
            "0x",
            "0xdeadBEEF",
            "12ms",
            "-",
            "123e4567-e89b-12d3-a456-426614174000",
            "a@b.example",
            "@",
            ".",
            " ",
            " ",
            "\u{a0}",
            "\u{feff}",
            "\\",
            "%",
            "sshd[12]:",
            "at a.B.c(D.java:1)",
            "9999999999",
        ];
        let mut seed = 0x9e37_79b9_u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as usize) % n
        };
        let mut any = 0;
        for _ in 0..4000 {
            let line: String = (0..next(14) + 1)
                .map(|_| pieces[next(pieces.len())])
                .collect();
            let mut end = 0;
            let mut letters: Vec<usize> = line.grapheme_indices(true).map(|(i, _)| i).collect();
            letters.push(line.len());
            for (r, _) in parts(&line) {
                assert!(r.start >= end && r.start < r.end, "{line:?}");
                for at in [r.start, r.end] {
                    assert!(letters.contains(&at), "{line:?}: {r:?} cuts a letter");
                }
                end = r.end;
                any += 1;
            }
        }
        assert!(any > 4000, "{any}: hardly anything was found");
    }

    #[test]
    fn a_letter_and_the_marks_on_it_have_one_colour() {
        // (drawn apart, the mark would be lost)
        assert_eq!(found("ERROR\u{301} x"), [("ERROR\u{301}", Part::Error)]);
        assert_eq!(found("12\u{20e3}"), [("12\u{20e3}", Part::Number)]);
    }

    #[test]
    fn a_line_that_could_not_be_read_back_stays_plain() {
        assert_eq!(found(""), []);
        assert_eq!(found("\x1b[31mERROR\x1b[0m 12"), []);
        let long = format!("ERROR {}", "12 ".repeat(MAX_BYTES / 3));
        assert!(long.len() > MAX_BYTES);
        assert_eq!(found(&long), []);
        assert!(!found(&long[..MAX_BYTES]).is_empty());
    }

    #[test]
    fn every_part_can_be_read_on_every_theme() {
        for name in crate::theme::builtin_names() {
            let theme = crate::theme::builtin(name).unwrap();
            for theme in [theme.to_256(), theme] {
                for bg in [theme.preview_bg, theme.bg] {
                    let c = Colours::new(&theme, bg);
                    for part in Part::ALL {
                        let style = c.style(part);
                        assert_eq!(style.bg, Some(bg), "{name} {part:?}");
                        let ratio = crate::compare_view::contrast(style.fg.unwrap(), bg).unwrap();
                        assert!(ratio >= 3.0, "{name} {part:?}: {ratio:.1}");
                        assert!(
                            !matches!(style.fg, Some(Color::Rgb(..))) || style.fg == Some(theme.fg),
                            "{name} {part:?}: a colour not every terminal has"
                        );
                    }
                    // the three that matter are told apart, and from the text
                    let plain = Style::default().fg(theme.fg).bg(bg);
                    let [e, w] = [Part::Error, Part::Warn].map(|p| c.style(p));
                    assert!(e != w && e != plain && w != plain, "{name}");
                    assert!(e.add_modifier.contains(Modifier::BOLD), "{name}");
                }
            }
        }
    }

    #[test]
    fn a_background_that_is_the_terminals_own_gets_the_terminals_colours() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let c = Colours::new(&theme, Color::Reset);
        assert_eq!(c.style(Part::Error).fg, Some(Color::Red));
        assert_eq!(c.style(Part::Warn).fg, Some(Color::Yellow));
    }

    #[test]
    fn logs_are_known_by_their_names() {
        for name in [
            "app.log",
            "APP.LOG",
            "app.log.1",
            "app.log-20261226",
            "app.log.2026-12-26",
            "syslog",
            "syslog.1",
            "messages",
            "nohup.out",
            "web.err",
            "앱.log",
        ] {
            assert!(is_log_path(&Path::new("/x").join(name)), "{name}");
        }
        for name in [
            "app.txt",
            "log",
            "log.txt",
            "changelog",
            "app.log.md",
            "app.log.rs",
            "blog",
            "app.log.gz",
            "a.logs",
            "messages.po",
            "",
        ] {
            assert!(!is_log_path(&Path::new("/x").join(name)), "{name}");
        }
    }
}
