//! Tab completion of the `:` command line (HDIR-350): which word is under
//! the cursor, what matches it and how a name is written for the shell in
//! use. Pure: the listings come from [`crate::complete_run`].

use std::ffi::OsStr;

use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

use crate::cmdline::{ShellKind, shell_kind};
use crate::search_view::is_unsafe;

/// The rules a word is read and written by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Plain sh (dash, and a server's shell): no `$'…'`.
    Sh,
    /// bash, zsh, ksh: sh with `$'…'`.
    Ansi,
    Fish,
    PowerShell,
    Cmd,
}

/// The dialect of the line: a server's is plain sh whatever runs here.
pub fn dialect(shell: &OsStr, remote: bool) -> Dialect {
    if remote {
        return Dialect::Sh;
    }
    match shell_kind(shell) {
        ShellKind::PowerShell => Dialect::PowerShell,
        ShellKind::Cmd => Dialect::Cmd,
        ShellKind::Fish => Dialect::Fish,
        ShellKind::Posix => {
            let name = shell.to_string_lossy().to_ascii_lowercase();
            let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
            match base.strip_suffix(".exe").unwrap_or(base) {
                "bash" | "zsh" | "ksh" => Dialect::Ansi,
                _ => Dialect::Sh,
            }
        }
    }
}

impl Dialect {
    fn escape(self) -> char {
        match self {
            Dialect::PowerShell => '`',
            Dialect::Cmd => '^',
            _ => '\\',
        }
    }

    /// The kind of quote `c` opens or closes, as `'` or `"`. PowerShell
    /// takes the curly quotes for quotes, any of a kind for any other.
    fn quote_of(self, c: char) -> Option<char> {
        let ps = self == Dialect::PowerShell;
        match c {
            '"' => Some('"'),
            '\u{201C}'..='\u{201E}' if ps => Some('"'),
            '\'' if self != Dialect::Cmd => Some('\''),
            '\u{2018}'..='\u{201B}' if ps => Some('\''),
            _ => None,
        }
    }

    /// The character that takes the next one as it is inside the quote `q`.
    fn escape_in(self, q: char) -> Option<char> {
        match (self, q) {
            (Dialect::Sh | Dialect::Ansi | Dialect::Fish, '"') | (Dialect::Fish, _) => Some('\\'),
            (Dialect::PowerShell, '"') => Some('`'),
            _ => None,
        }
    }
}

/// What the word under the cursor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The name of a command; `first`: of the whole line, where hdir reads
    /// its aliases and own commands.
    Command { first: bool },
    /// An argument; `cd`: of `cd`, which takes folders.
    Argument { cd: bool },
    /// The file after `<` or `>`.
    Redirect,
}

/// The word under the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    /// Char indexes of what a completion replaces.
    pub start: usize,
    pub end: usize,
    /// The text before the cursor as the shell would read it.
    pub value: String,
    /// The quote open at the cursor, else the first one of the word.
    pub quote: Option<char>,
    pub place: Place,
    /// It begins with an unquoted `~`.
    pub tilde: bool,
    /// The word begins with a quote.
    pub quoted: bool,
    /// The quote open at the cursor goes on after it: it is left open.
    pub inside: bool,
    /// Only the shell knows what it says (`$X`, a glob), or where the
    /// cursor is cannot be told for sure: nothing is offered.
    pub opaque: bool,
    /// The word goes on after the cursor.
    pub continues: bool,
    /// PowerShell: the call operator `&` stands before the command already.
    pub called: bool,
    /// The word before it, for PowerShell's `-LiteralPath`.
    pub previous: Option<String>,
}

/// Words that leave the next word a command name.
const PREFIXES: [&str; 6] = ["sudo", "env", "time", "exec", "command", "nohup"];
const KEYWORDS: [&str; 10] = [
    "if", "then", "else", "elif", "while", "until", "do", "{", "!", "}",
];

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

#[derive(Default)]
struct Scan {
    value: String,
    start: Option<usize>,
    quote: Option<char>,
    tilde: bool,
    opaque: bool,
}

struct Line {
    command: Option<String>,
    prefixed: bool,
    redirect: bool,
    first: bool,
    called: bool,
    previous: Option<String>,
}

impl Line {
    fn end_word(&mut self, word: &mut Scan) {
        if word.start.take().is_none() {
            return;
        }
        let text = std::mem::take(&mut word.value);
        *word = Scan::default();
        self.previous = Some(text.clone());
        if std::mem::take(&mut self.redirect) || self.command.is_some() {
            return;
        }
        if PREFIXES.contains(&text.as_str()) {
            self.prefixed = true;
            self.first = false;
        } else if is_assignment(&text)
            || KEYWORDS.contains(&text.as_str())
            || (self.prefixed && text.starts_with('-'))
        {
            self.first = false;
        } else {
            self.command = Some(text);
        }
    }

    fn separate(&mut self) {
        *self = Line {
            command: None,
            prefixed: false,
            redirect: false,
            first: false,
            called: false,
            previous: None,
        };
    }

    fn place(&self) -> Place {
        if self.redirect {
            return Place::Redirect;
        }
        match &self.command {
            None => Place::Command { first: self.first },
            Some(c) => Place::Argument {
                cd: c.eq_ignore_ascii_case("cd"),
            },
        }
    }
}

/// The word under the cursor (a char index) of `line`.
pub fn word_at(line: &str, cursor: usize, d: Dialect) -> Word {
    let chars: Vec<char> = line.chars().collect();
    let cursor = cursor.min(chars.len());
    let mut at = Line {
        command: None,
        prefixed: false,
        redirect: false,
        first: true,
        called: false,
        previous: None,
    };
    let mut word = Scan::default();
    // the quote that is open
    let mut open: Option<char> = None;
    // the line is read otherwise than the shell reads it, or may be
    let mut lost = false;
    let mut i = 0;
    while i < cursor && !lost {
        let c = chars[i];
        let after = chars.get(i + 1).copied();
        let next = after.filter(|_| i + 1 < cursor);
        if let Some(q) = open {
            let escape = d.escape_in(q) == Some(c);
            let closes = d.quote_of(c) == Some(q);
            // two quotes in a row are one, in PowerShell
            let pair = closes
                && d == Dialect::PowerShell
                && next.is_some_and(|n| d.quote_of(n) == Some(q));
            let taken = escape
                && next.is_some_and(|n| match (d, q) {
                    (Dialect::PowerShell, _) => true,
                    (Dialect::Fish, '\'') => matches!(n, '\'' | '\\'),
                    (Dialect::Fish, _) => matches!(n, '"' | '\\' | '$'),
                    _ => matches!(n, '"' | '\\' | '$' | '`'),
                });
            if taken || pair {
                word.value.extend(next);
                i += 1;
            } else if closes {
                open = None;
                // PowerShell ends a word that began with a quote right here
                let quoted = word.start.and_then(|s| d.quote_of(chars[s])).is_some();
                if d == Dialect::PowerShell && quoted && next.is_some() {
                    at.end_word(&mut word);
                }
            } else {
                // the cursor stands between an escape and what it takes
                lost |= escape && next.is_none() && after.is_some();
                if q == '"' && d != Dialect::Cmd {
                    // a command inside quotes has quotes of its own
                    let ticks = matches!(d, Dialect::Sh | Dialect::Ansi);
                    lost |= (c == '$' && matches!(after, Some('(' | '{'))) || (c == '`' && ticks);
                    word.opaque |= c == '$' || (c == '`' && ticks);
                }
                word.value.push(c);
            }
            i += 1;
            continue;
        }
        // (`%X%` puts in what may hold a quote)
        lost |= d == Dialect::Cmd && c == '%';
        if d == Dialect::PowerShell {
            // here-strings and `--%` are read by other rules
            lost |= c == '@' && after.is_some_and(|n| d.quote_of(n).is_some());
            lost |= word.start.is_none() && chars[i..cursor].starts_with(&['-', '-', '%']);
        }
        if c == '$' && after == Some('{') && d != Dialect::Cmd {
            // `${name}` alone is read for sure
            let name = chars[i + 2..]
                .iter()
                .take_while(|c| c.is_alphanumeric() || **c == '_')
                .count();
            let close = i + 2 + name;
            if chars.get(close) == Some(&'}') && close < cursor {
                word.start.get_or_insert(i);
                word.opaque = true;
                i = close + 1;
                continue;
            }
            lost = true;
        }
        if c == '$' && after == Some('\'') && matches!(d, Dialect::Sh | Dialect::Ansi) {
            // `$'…'`: only bash and its like are known to read it so
            let mut j = i + 2;
            while j < cursor && chars[j] != '\'' {
                j += if chars[j] == '\\' { 2 } else { 1 };
            }
            if d == Dialect::Sh || j >= cursor {
                lost = true;
            }
            word.start.get_or_insert(i);
            word.opaque = true;
            i = j + 1;
            continue;
        }
        match c {
            ' ' | '\t' => at.end_word(&mut word),
            // the rest is a comment
            '#' if word.start.is_none() && d != Dialect::Cmd => {
                word.start = Some(i);
                word.opaque = true;
                break;
            }
            '&' if i > 0 && matches!(chars[i - 1], '>' | '<') => {}
            '&' if next == Some('>') => at.end_word(&mut word),
            '|' | '&' | '(' | ')' | '\n' => {
                at.end_word(&mut word);
                at.separate();
                at.called = c == '&';
            }
            ';' if d != Dialect::Cmd => {
                at.end_word(&mut word);
                at.separate();
            }
            '{' | '}' if d == Dialect::PowerShell => {
                at.end_word(&mut word);
                at.separate();
            }
            '<' | '>' => {
                at.end_word(&mut word);
                at.redirect = true;
            }
            // `$(` begins a command: the `(` does it
            '$' if next == Some('(') => {
                word = Scan::default();
            }
            '`' if matches!(d, Dialect::Sh | Dialect::Ansi) => lost = true,
            _ => {
                if word.start.is_none() {
                    word.start = Some(i);
                    word.tilde = c == '~' && d != Dialect::Cmd;
                }
                if let Some(q) = d.quote_of(c) {
                    open = Some(q);
                    word.quote.get_or_insert(q);
                } else if c == d.escape() {
                    if let Some(n) = next {
                        word.value.push(n);
                        i += 1;
                    } else {
                        lost |= after.is_some();
                    }
                } else {
                    word.opaque |= match d {
                        Dialect::Cmd => matches!(c, '*' | '?'),
                        Dialect::PowerShell => matches!(c, '$' | '*' | '?' | '['),
                        Dialect::Fish => matches!(c, '$' | '*' | '?'),
                        _ => matches!(c, '$' | '*' | '?' | '[' | '{'),
                        // (a `{` on its own groups commands)
                    } && !(c == '{'
                        && word.value.is_empty()
                        && matches!(after, None | Some(' ' | '\t')));
                    word.value.push(c);
                }
            }
        }
        i += 1;
    }

    let start = word.start.unwrap_or(cursor);
    let mut end = cursor;
    let mut inside = false;
    let here = chars.get(cursor).and_then(|c| d.quote_of(*c));
    let twice = d == Dialect::PowerShell
        && here.is_some()
        && chars.get(cursor + 1).and_then(|c| d.quote_of(*c)) == here;
    if let Some(q) = open {
        word.quote = Some(q);
        if here == Some(q) && !twice {
            // the quote the cursor stands before is part of what is replaced
            end += 1;
        } else {
            inside = cursor < chars.len();
        }
    } else if d == Dialect::PowerShell && cursor > 0 {
        // between the two quotes that stand for one
        let before = d.quote_of(chars[cursor - 1]);
        lost |= before.is_some() && before == here;
    }
    let continues = inside
        || chars
            .get(end)
            .is_some_and(|c| !matches!(c, ' ' | '\t' | '|' | '&' | ';' | '<' | '>' | ')'));
    Word {
        start,
        end,
        place: at.place(),
        value: word.value,
        quote: word.quote,
        quoted: chars.get(start).and_then(|c| d.quote_of(*c)).is_some(),
        tilde: word.tilde,
        inside,
        opaque: word.opaque || lost,
        continues,
        called: at.called,
        previous: at.previous,
    }
}

/// `value` as the folder typed (with its last separator) and the beginning
/// of a name.
pub fn split_path(value: &str, windows: bool) -> (&str, &str) {
    let cut = value
        .rfind(|c| c == '/' || (windows && c == '\\'))
        .map_or(0, |i| i + 1);
    value.split_at(cut)
}

/// The separator a folder put in ends with: the one typed last.
pub fn folder_separator(dir: &str, d: Dialect) -> char {
    if dir.ends_with('\\') || (d == Dialect::Cmd && !dir.ends_with('/')) {
        '\\'
    } else {
        '/'
    }
}

/// Words that are no command name without quotes.
const RESERVED: [&str; 18] = [
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "select", "time", "end", "begin",
];

fn bare_safe(text: &str, d: Dialect, command: bool) -> bool {
    let punct = |c: char| match d {
        Dialect::PowerShell | Dialect::Cmd => "_-./\\:".contains(c),
        _ => "_-./+,@:~".contains(c) || (c == '=' && !command),
    };
    !text.is_empty()
        && text.chars().all(|c| c.is_alphanumeric() || punct(c))
        && !text.starts_with(['=', '~', '@'])
        && !(command && RESERVED.contains(&text))
}

/// `run` (no control characters) inside the quote `q`.
fn quoted_body(run: &str, q: char, d: Dialect) -> String {
    let mut out = String::with_capacity(run.len());
    for c in run.chars() {
        match (q, d) {
            ('\'', Dialect::Sh | Dialect::Ansi) if c == '\'' => out.push_str("'\\''"),
            ('\'', Dialect::Fish) if matches!(c, '\'' | '\\') => out.extend(['\\', c]),
            ('\'', Dialect::PowerShell)
                if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') =>
            {
                out.extend([c, c])
            }
            ('"', Dialect::Sh | Dialect::Ansi) if matches!(c, '\\' | '"' | '$' | '`') => {
                out.extend(['\\', c])
            }
            ('"', Dialect::Fish) if matches!(c, '\\' | '"' | '$') => out.extend(['\\', c]),
            ('"', Dialect::PowerShell)
                if matches!(c, '`' | '$' | '"' | '\u{201C}' | '\u{201D}' | '\u{201E}') =>
            {
                out.extend(['`', c])
            }
            _ => out.push(c),
        }
    }
    out
}

/// Characters that cannot stand in a line, written in the shell's escapes.
fn escapes(run: &str, d: Dialect) -> Option<String> {
    let mut out = String::new();
    match d {
        Dialect::Ansi => {
            out.push_str("$'");
            for b in run.bytes() {
                out.push_str(&format!("\\x{b:02x}"));
            }
            out.push('\'');
        }
        Dialect::Fish => {
            for c in run.chars() {
                out.push_str(&format!("\\U{:08x}", u32::from(c)));
            }
        }
        _ => return None,
    }
    Some(out)
}

/// `text` as one word; `open` leaves the closing quote off.
fn quote(text: &str, d: Dialect, style: Option<char>, command: bool, open: bool) -> Option<String> {
    let unsafe_chars = text.chars().any(is_unsafe);
    if d == Dialect::Cmd {
        // (`%X%` is expanded inside quotes too, `!X!` with delayed expansion)
        if unsafe_chars || text.contains(['%', '!', '"']) {
            return None;
        }
    }
    let style = match style {
        None if bare_safe(text, d, command) => return Some(text.to_string()),
        None if d == Dialect::Cmd => '"',
        None => '\'',
        Some(q) => q,
    };
    let wrap = |run: &str, open: bool| {
        let mut s = format!("{style}{}", quoted_body(run, style, d));
        if !open {
            s.push(style);
        }
        s
    };
    if !unsafe_chars {
        return Some(wrap(text, open));
    }
    if d == Dialect::PowerShell {
        let mut s = String::from("\"");
        for c in text.chars() {
            if is_unsafe(c) {
                s.push_str(&format!("$([char]0x{:X})", u32::from(c)));
            } else {
                s.push_str(&quoted_body(&c.to_string(), '"', d));
            }
        }
        s.push('"');
        return (!open).then_some(s);
    }
    if open {
        return None;
    }
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let first = rest.starts_with(is_unsafe);
        let cut = rest.find(|c| is_unsafe(c) != first).unwrap_or(rest.len());
        let (run, tail) = rest.split_at(cut);
        if first {
            out.push_str(&escapes(run, d)?);
        } else {
            out.push_str(&wrap(run, false));
        }
        rest = tail;
    }
    Some(out)
}

/// `text` as one word of a line in `shell`, `None` when it cannot be written
/// safely there. It never ends the line: control characters become the
/// shell's own escapes.
pub fn word(text: &str, shell: &OsStr) -> Option<String> {
    let word = quote(text, dialect(shell, false), None, false, false)?;
    (word == text || quotes_known(shell)).then_some(word)
}

/// Is it known how `shell` quotes? csh expands a `!` in every quote, nu and
/// elvish read `'\''` otherwise: they get only what needs no quotes.
fn quotes_known(shell: &OsStr) -> bool {
    if shell_kind(shell) != ShellKind::Posix {
        return true;
    }
    let name = shell.to_string_lossy().to_ascii_lowercase();
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    matches!(
        base.strip_suffix(".exe").unwrap_or(base),
        "sh" | "bash" | "zsh" | "ksh" | "mksh" | "dash" | "ash" | "busybox"
    )
}

/// What is put in place of the word.
#[derive(Debug, Clone, Copy)]
pub struct Put<'a> {
    pub word: &'a Word,
    pub dialect: Dialect,
}

impl Put<'_> {
    /// The word for `value` (folder typed and name), `None` when it cannot
    /// be written safely. `open` leaves the quote open for more typing; it is
    /// left open anyway where it goes on after the cursor.
    pub fn text(&self, value: &str, open: bool) -> Option<String> {
        let d = self.dialect;
        let w = self.word;
        let open = open || w.inside;
        let command = matches!(w.place, Place::Command { .. });
        if d == Dialect::PowerShell
            && value.contains(['[', ']', '*', '?'])
            && !w
                .previous
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("-LiteralPath"))
        {
            return None;
        }
        // `~/` stays outside the quotes, or it would be a name
        let (head, rest) = match value.strip_prefix('~') {
            Some(rest) if w.tilde && rest.starts_with(['/', '\\']) => value.split_at(2),
            _ => ("", value),
        };
        let mut rest = rest.to_string();
        if head.is_empty() && !command && (rest.starts_with('-') || rest.starts_with('~')) {
            let dot = if d == Dialect::Cmd { ".\\" } else { "./" };
            rest.insert_str(0, dot);
        }
        if rest.is_empty() {
            return Some(head.to_string());
        }
        // cmd's programs read `\"` as a quote: the last `\` goes after it
        let tail = match rest.strip_suffix('\\') {
            Some(stem) if d == Dialect::Cmd && !open && !stem.is_empty() => {
                rest.truncate(stem.len());
                "\\"
            }
            _ => "",
        };
        let mut body = quote(&rest, d, w.quote, command && head.is_empty(), open)?;
        body.push_str(tail);
        // PowerShell would read a quote put here and what follows as two
        if d == Dialect::PowerShell
            && head.is_empty()
            && w.continues
            && !open
            && !w.quoted
            && body.starts_with(['\'', '"'])
        {
            return None;
        }
        let call =
            d == Dialect::PowerShell && command && !w.called && body.starts_with(['\'', '"']);
        Some(format!("{}{head}{body}", if call { "& " } else { "" }))
    }
}

impl Put<'_> {
    /// How far before the end of `text`, put in for a folder, the cursor
    /// goes: PowerShell takes what is typed after a closing quote for
    /// another word, so it stays inside.
    pub fn back(&self, text: &str) -> usize {
        let closed = !self.word.inside && text.ends_with(['\'', '"']);
        usize::from(self.dialect == Dialect::PowerShell && closed)
    }
}

/// One name that could be put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cand {
    pub name: String,
    pub dir: bool,
}

/// How names are compared here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fold {
    /// Without regard to case when nothing matches exactly.
    pub case: bool,
    /// Composed and decomposed Hangul are the same (macOS).
    pub nfc: bool,
}

impl Fold {
    /// The rules of this platform's file system; a server is taken as it is.
    pub fn here(remote: bool) -> Fold {
        Fold {
            case: !remote && cfg!(any(windows, target_os = "macos")),
            nfc: !remote && cfg!(target_os = "macos"),
        }
    }

    fn key(self, s: &str, caseless: bool) -> String {
        let s: String = if self.nfc {
            s.nfc().collect()
        } else {
            s.to_string()
        };
        if caseless { s.to_lowercase() } else { s }
    }
}

/// Names kept for the list; more are only counted.
pub const KEPT: usize = 500;

/// The names that go on from a typed beginning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matches {
    /// Sorted, at most [`KEPT`].
    pub items: Vec<Cand>,
    pub total: usize,
    /// The longest beginning all of them share, as the first one has it.
    pub common: String,
}

fn shared(a: &str, b: &str) -> usize {
    a.graphemes(true)
        .zip(b.graphemes(true))
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.len())
        .sum()
}

/// The names of `names` that begin with `typed`: exact ones first, else
/// without regard to case where the file system has none.
pub fn matching(mut names: Vec<Cand>, typed: &str, fold: Fold) -> Matches {
    let pick = |names: &[Cand], caseless: bool| {
        let want = fold.key(typed, caseless);
        names
            .iter()
            .filter(|c| fold.key(&c.name, caseless).starts_with(&want))
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut found = pick(&names, false);
    if found.is_empty() && fold.case {
        found = pick(&names, true);
    }
    names.clear();
    found.sort_by_cached_key(|c| (c.name.to_lowercase(), c.name.clone()));
    found.dedup_by(|a, b| a.name == b.name);
    let mut common = found.first().map(|c| c.name.clone()).unwrap_or_default();
    for c in &found {
        common.truncate(shared(&common, &c.name));
    }
    let total = found.len();
    found.truncate(KEPT);
    Matches {
        items: found,
        total,
        common,
    }
}

/// Whether `common` says more than what was typed.
pub fn longer(common: &str, typed: &str, fold: Fold) -> bool {
    fold.key(common, false).chars().count() > fold.key(typed, false).chars().count()
}

/// `line` with the chars `start..end` replaced by `text`, and the cursor
/// after it; `blank` goes on past a blank, putting one in if there is none.
pub fn splice(line: &str, start: usize, end: usize, text: &str, blank: bool) -> (String, usize) {
    let mut out: String = line.chars().take(start).collect();
    out.push_str(text);
    let mut cursor = start + text.chars().count();
    let rest: String = line.chars().skip(end).collect();
    if blank {
        if !rest.starts_with(' ') {
            out.push(' ');
        }
        cursor += 1;
    }
    out.push_str(&rest);
    (out, cursor)
}

#[cfg(test)]
#[path = "complete_tests.rs"]
mod tests;
