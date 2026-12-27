//! Pure `.env` parser, lossless round-trip serializer, and fail-closed
//! value masking.
//!
//! No IO or rendering lives here.
//!
//! Masking fails closed:
//! - Active assignments (`KEY=val`, `export KEY=val`): value is replaced with
//!   [`MASK`]; empty values (`KEY=`, `KEY=""`, `KEY=''`, `KEY= # note`) stay
//!   empty (`KEY=`).
//! - Commented-out assignments (`# KEY=val`, `# export KEY=val`, only when the
//!   key is a valid identifier): value is replaced with [`MASK`].
//! - All other non-empty `#` comment lines (which may hold pasted URLs,
//!   credentials, or passwords) are masked in full as [`MASK`].
//! - Base64 / PEM padding tails (`MIIEow...==`, long mixed-case `...=`) and
//!   unquoted `-----BEGIN ...-----` ... `-----END ...-----` blocks are masked
//!   in full as [`MASK`].
//! - Multiline values (single/double quoted PEM keys, backslash continuations)
//!   and unclosed quotes mask every subsequent line until cleanly closed (or EOF).
//! - Unparseable / unknown non-empty lines are masked in full as [`MASK`].
//! - Mid-file windows (`from_middle = true`, e.g. big files opened at a far line)
//!   mask non-blank lines that do not start with a valid `KEY=` assignment,
//!   including `#` lines that might sit inside an earlier unclosed multiline value.

/// Fixed-length mask so secret length cannot be inferred.
pub const MASK: &str = "••••••••";

/// Quote style of a parsed `.env` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quote {
    None,
    Single,
    Double,
}

/// One logical item of a `.env` file, retaining raw lines and per-line endings
/// for lossless round-trip even on files with mixed CRLF/LF endings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineKind {
    Blank {
        raw: String,
        eol: &'static str,
    },
    Comment {
        raw: String,
        eol: &'static str,
    },
    /// Commented-out variable (`# KEY=VALUE` or `# export KEY=VALUE`).
    Disabled {
        key: String,
        value: String,
        exported: bool,
        quote: Quote,
        raw: String,
        eol: &'static str,
    },
    /// Active assignment (`KEY=VALUE` or `export KEY=VALUE`), possibly spanning
    /// multiple physical lines (multiline quoted value or backslash continuation).
    Entry {
        key: String,
        value: String,
        exported: bool,
        quote: Quote,
        inline_comment: Option<String>,
        raw_lines: Vec<String>,
        line_eols: Vec<&'static str>,
        /// True when a quoted value reached EOF without a closing quote.
        unclosed: bool,
    },
    /// Line that could not be parsed as blank, comment, or assignment.
    Invalid {
        raw: String,
        eol: &'static str,
    },
}

/// A parsed `.env` document that preserves original BOM, per-line endings, and formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvDoc {
    pub items: Vec<LineKind>,
    /// Whether the source began with a UTF-8 BOM (`\u{FEFF}`).
    pub has_bom: bool,
    /// Default line ending for newly inserted lines (`"\r\n"` or `"\n"`).
    pub eol: &'static str,
}

/// Split `text` into `(line_without_eol, eol)` pairs, preserving mixed `\r\n`,
/// `\n`, bare `\r`, and a missing trailing newline at EOF.
fn split_lines_with_eol(text: &str) -> Vec<(&str, &'static str)> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                out.push((&text[start..i], "\r\n"));
                i += 2;
            } else {
                out.push((&text[start..i], "\r"));
                i += 1;
            }
            start = i;
        } else if bytes[i] == b'\n' {
            out.push((&text[start..i], "\n"));
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < text.len() {
        out.push((&text[start..], ""));
    }
    out
}

impl EnvDoc {
    /// Parse raw `.env` text into a lossless [`EnvDoc`].
    pub fn parse(text: &str) -> Self {
        let (has_bom, body) = match text.strip_prefix('\u{FEFF}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let raw_lines = split_lines_with_eol(body);
        let default_eol = raw_lines
            .iter()
            .map(|(_, e)| *e)
            .find(|e| !e.is_empty())
            .unwrap_or("\n");
        let mut items = Vec::new();
        let mut i = 0;
        while i < raw_lines.len() {
            let (line, eol) = raw_lines[i];
            let trimmed = line.trim();
            if trimmed.is_empty() {
                items.push(LineKind::Blank {
                    raw: line.to_string(),
                    eol,
                });
                i += 1;
                continue;
            }
            if let Some(after_hash) = trimmed.strip_prefix('#') {
                if let Some((exported, key, rhs)) = split_assignment(after_hash) {
                    let (value, quote, _, _) = parse_single_line_value(rhs);
                    items.push(LineKind::Disabled {
                        key: key.to_string(),
                        value,
                        exported,
                        quote,
                        raw: line.to_string(),
                        eol,
                    });
                } else {
                    items.push(LineKind::Comment {
                        raw: line.to_string(),
                        eol,
                    });
                }
                i += 1;
                continue;
            }
            if let Some((exported, key, rhs)) = split_assignment(line) {
                let (item, consumed) = parse_entry(exported, key, rhs, &raw_lines[i..]);
                items.push(item);
                i += consumed;
            } else {
                items.push(LineKind::Invalid {
                    raw: line.to_string(),
                    eol,
                });
                i += 1;
            }
        }
        Self {
            items,
            has_bom,
            eol: default_eol,
        }
    }

    /// Reconstruct the exact text (including original BOM and per-line endings).
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        if self.has_bom {
            out.push('\u{FEFF}');
        }
        for item in &self.items {
            match item {
                LineKind::Blank { raw, eol }
                | LineKind::Comment { raw, eol }
                | LineKind::Disabled { raw, eol, .. }
                | LineKind::Invalid { raw, eol } => {
                    out.push_str(raw);
                    out.push_str(eol);
                }
                LineKind::Entry {
                    raw_lines,
                    line_eols,
                    ..
                } => {
                    for (l, eol) in raw_lines.iter().zip(line_eols.iter()) {
                        out.push_str(l);
                        out.push_str(eol);
                    }
                }
            }
        }
        out
    }

    /// Add a new active `KEY=VALUE` entry at the end of the document,
    /// returning its index in [`Self::items`].
    pub fn add_entry(&mut self, key: &str, value: &str) -> Result<usize, String> {
        let key = key.trim();
        if !is_valid_key(key) {
            return Err(invalid_key_msg(key));
        }
        // Ensure the preceding item ends with a newline before appending.
        let default_eol = self.eol;
        if let Some(last) = self.items.last_mut() {
            match last {
                LineKind::Blank { eol, .. }
                | LineKind::Comment { eol, .. }
                | LineKind::Disabled { eol, .. }
                | LineKind::Invalid { eol, .. } => {
                    if eol.is_empty() {
                        *eol = default_eol;
                    }
                }
                LineKind::Entry { line_eols, .. } => {
                    if let Some(last_eol) = line_eols.last_mut()
                        && last_eol.is_empty()
                    {
                        *last_eol = default_eol;
                    }
                }
            }
        }
        let (quote, formatted) = format_value(value, Quote::None);
        let raw = format!("{key}={formatted}");
        let idx = self.items.len();
        self.items.push(LineKind::Entry {
            key: key.to_string(),
            value: value.to_string(),
            exported: false,
            quote,
            inline_comment: None,
            raw_lines: vec![raw],
            line_eols: vec![default_eol],
            unclosed: false,
        });
        Ok(idx)
    }

    /// Update an existing active (`Entry`) or commented (`Disabled`) variable
    /// at `item_idx`, preserving `export`, quote preference, inline comments,
    /// and line ending.
    pub fn update_entry(&mut self, item_idx: usize, key: &str, value: &str) -> Result<(), String> {
        let key = key.trim();
        if !is_valid_key(key) {
            return Err(invalid_key_msg(key));
        }
        let default_eol = self.eol;
        let Some(slot) = self.items.get_mut(item_idx) else {
            return Err(crate::i18n::t("항목이 없음", "Entry not found").to_string());
        };
        match slot {
            LineKind::Entry {
                key: cur_key,
                value: cur_val,
                exported,
                quote,
                inline_comment,
                raw_lines,
                line_eols,
                unclosed,
            } => {
                let (new_quote, formatted) = format_value(value, *quote);
                let raw = format_assignment(*exported, key, &formatted, inline_comment.as_deref());
                let keep_eol = line_eols.last().copied().unwrap_or(default_eol);
                *cur_key = key.to_string();
                *cur_val = value.to_string();
                *quote = new_quote;
                *raw_lines = vec![raw];
                *line_eols = vec![keep_eol];
                *unclosed = false;
                Ok(())
            }
            LineKind::Disabled {
                key: cur_key,
                value: cur_val,
                exported,
                quote,
                raw,
                ..
            } => {
                let (new_quote, formatted) = format_value(value, *quote);
                *cur_key = key.to_string();
                *cur_val = value.to_string();
                *quote = new_quote;
                *raw = format!("# {}", format_assignment(*exported, key, &formatted, None));
                Ok(())
            }
            _ => {
                Err(crate::i18n::t("편집할 수 없는 줄임", "This line cannot be edited").to_string())
            }
        }
    }

    /// Remove item at `item_idx`.
    pub fn remove_item(&mut self, item_idx: usize) -> Option<LineKind> {
        if item_idx < self.items.len() {
            Some(self.items.remove(item_idx))
        } else {
            None
        }
    }

    /// Toggle an entry between active (`KEY=VALUE`) and commented (`# KEY=VALUE`).
    /// Returns `Ok(true)` if now active, `Ok(false)` if now commented.
    pub fn toggle_comment(&mut self, item_idx: usize) -> Result<bool, String> {
        let default_eol = self.eol;
        let Some(slot) = self.items.get_mut(item_idx) else {
            return Err(crate::i18n::t("항목이 없음", "Entry not found").to_string());
        };
        match slot {
            LineKind::Entry {
                key,
                value,
                exported,
                quote,
                raw_lines,
                line_eols,
                ..
            } => {
                let (new_quote, raw) = if raw_lines.len() == 1 {
                    (*quote, format!("# {}", raw_lines[0]))
                } else {
                    let (q, formatted) = format_value(value, *quote);
                    (
                        q,
                        format!("# {}", format_assignment(*exported, key, &formatted, None)),
                    )
                };
                let eol = line_eols.last().copied().unwrap_or(default_eol);
                *slot = LineKind::Disabled {
                    key: key.clone(),
                    value: value.clone(),
                    exported: *exported,
                    quote: new_quote,
                    raw,
                    eol,
                };
                Ok(false)
            }
            LineKind::Disabled {
                key,
                value,
                exported,
                quote,
                raw,
                eol,
            } => {
                let uncommented = raw
                    .trim_start_matches([' ', '\t'])
                    .strip_prefix('#')
                    .map(|s| s.strip_prefix(' ').unwrap_or(s))
                    .map(str::to_string);
                let (new_quote, line) = match uncommented {
                    Some(l) if !l.trim().is_empty() => (*quote, l),
                    _ => {
                        let (q, formatted) = format_value(value, *quote);
                        (q, format_assignment(*exported, key, &formatted, None))
                    }
                };
                let keep_eol = *eol;
                *slot = LineKind::Entry {
                    key: key.clone(),
                    value: value.clone(),
                    exported: *exported,
                    quote: new_quote,
                    inline_comment: None,
                    raw_lines: vec![line],
                    line_eols: vec![keep_eol],
                    unclosed: false,
                };
                Ok(true)
            }
            _ => Err(
                crate::i18n::t("주석 전환할 수 없는 줄임", "Cannot toggle comment here")
                    .to_string(),
            ),
        }
    }

    /// Active keys that appear more than once in this document.
    pub fn duplicate_keys(&self) -> std::collections::HashSet<String> {
        let mut seen = std::collections::HashSet::new();
        let mut dups = std::collections::HashSet::new();
        for item in &self.items {
            if let LineKind::Entry { key, .. } = item
                && !seen.insert(key.as_str())
            {
                dups.insert(key.clone());
            }
        }
        dups
    }
}

fn invalid_key_msg(key: &str) -> String {
    if key.is_empty() {
        crate::i18n::t("키 이름을 입력하세요", "Enter a key name").to_string()
    } else {
        crate::i18n::t(
            "키 이름은 영문·숫자·밑줄만 가능하며 숫자로 시작할 수 없음",
            "Key must use ASCII letters, digits, or _ and not start with a digit",
        )
        .to_string()
    }
}

fn escape_double(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn needs_quoting(value: &str) -> bool {
    value
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '#' | '"' | '\'' | '\\'))
}

/// Format `value` safely for a `.env` assignment, respecting `preferred` when safe.
pub fn format_value(value: &str, preferred: Quote) -> (Quote, String) {
    if value.is_empty() {
        return (Quote::None, String::new());
    }
    let has_ctrl = value.chars().any(|c| c.is_control());
    if preferred == Quote::Single && !has_ctrl && !value.contains('\'') {
        return (Quote::Single, format!("'{value}'"));
    }
    if preferred == Quote::Double || has_ctrl || needs_quoting(value) {
        return (Quote::Double, escape_double(value));
    }
    (Quote::None, value.to_string())
}

fn format_assignment(
    exported: bool,
    key: &str,
    formatted_val: &str,
    comment: Option<&str>,
) -> String {
    let prefix = if exported {
        format!("export {key}=")
    } else {
        format!("{key}=")
    };
    match comment {
        Some(c) if !c.is_empty() => format!("{prefix}{formatted_val} {c}"),
        _ => format!("{prefix}{formatted_val}"),
    }
}

/// Whether `key` is a valid `.env` identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Split `[export ]KEY=RHS` when `KEY` is a valid env identifier, also
/// reporting whether whitespace appeared immediately before `=`.
fn split_assignment_raw(s: &str) -> Option<(bool, &str, &str, bool)> {
    let s = s.trim_start_matches([' ', '\t']);
    let (exported, rest) = match s.strip_prefix("export") {
        Some(after) if after.starts_with([' ', '\t']) => {
            (true, after.trim_start_matches([' ', '\t']))
        }
        _ => (false, s),
    };
    let (left, rhs) = rest.split_once('=')?;
    let space_before_eq = left.ends_with([' ', '\t']);
    let key = left.trim_end_matches([' ', '\t']);
    is_valid_key(key).then_some((exported, key, rhs, space_before_eq))
}

fn split_assignment(s: &str) -> Option<(bool, &str, &str)> {
    let (exported, key, rhs, _) = split_assignment_raw(s)?;
    Some((exported, key, rhs))
}

fn trailing_backslash_odd(s: &str) -> bool {
    s.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// Find the byte index of the closing quote in `s` (which begins *after* the
/// opening quote). For `"`, backslash escapes the next character; for `'`,
/// every character is literal.
fn find_closing_quote(s: &str, quote: char) -> Option<usize> {
    if quote == '\'' {
        return s.find('\'');
    }
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(idx);
        }
    }
    None
}

fn unescape_double(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split an unquoted value from an inline `# ...` comment (only when `#` is
/// preceded by whitespace).
fn split_inline_comment(s: &str) -> (&str, Option<String>) {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'#' && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t')) {
            return (s[..i].trim_end(), Some(s[i..].trim_end().to_string()));
        }
    }
    (s.trim_end(), None)
}

fn trailing_comment(after_quote: &str) -> Option<String> {
    let t = after_quote.trim();
    t.starts_with('#').then(|| t.to_string())
}

fn parse_single_line_value(rhs: &str) -> (String, Quote, Option<String>, bool) {
    let trimmed = rhs.trim_start_matches([' ', '\t']);
    if let Some(rest) = trimmed.strip_prefix('"') {
        return match find_closing_quote(rest, '"') {
            Some(end) => (
                unescape_double(&rest[..end]),
                Quote::Double,
                trailing_comment(&rest[end + 1..]),
                false,
            ),
            None => (unescape_double(rest), Quote::Double, None, true),
        };
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        return match find_closing_quote(rest, '\'') {
            Some(end) => (
                rest[..end].to_string(),
                Quote::Single,
                trailing_comment(&rest[end + 1..]),
                false,
            ),
            None => (rest.to_string(), Quote::Single, None, true),
        };
    }
    let (val, comment) = split_inline_comment(trimmed);
    (val.to_string(), Quote::None, comment, false)
}

fn parse_entry(
    exported: bool,
    key: &str,
    rhs: &str,
    rest_lines: &[(&str, &'static str)],
) -> (LineKind, usize) {
    let (first_line, first_eol) = rest_lines[0];
    let trimmed = rhs.trim_start_matches([' ', '\t']);
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let quote_ch = trimmed.chars().next().expect("checked");
        let quote = if quote_ch == '"' {
            Quote::Double
        } else {
            Quote::Single
        };
        let after_open = &trimmed[1..];
        if let Some(end) = find_closing_quote(after_open, quote_ch) {
            let raw_val = &after_open[..end];
            let value = if quote == Quote::Double {
                unescape_double(raw_val)
            } else {
                raw_val.to_string()
            };
            let inline_comment = trailing_comment(&after_open[end + 1..]);
            return (
                LineKind::Entry {
                    key: key.to_string(),
                    value,
                    exported,
                    quote,
                    inline_comment,
                    raw_lines: vec![first_line.to_string()],
                    line_eols: vec![first_eol],
                    unclosed: false,
                },
                1,
            );
        }
        // Multiline quoted value: consume until matching closing quote or EOF.
        let mut raw_lines = vec![first_line.to_string()];
        let mut line_eols = vec![first_eol];
        let mut acc = after_open.to_string();
        let mut consumed = 1;
        let mut inline_comment = None;
        let mut unclosed = true;
        while consumed < rest_lines.len() {
            let (next, next_eol) = rest_lines[consumed];
            raw_lines.push(next.to_string());
            line_eols.push(next_eol);
            consumed += 1;
            acc.push('\n');
            if let Some(end) = find_closing_quote(next, quote_ch) {
                acc.push_str(&next[..end]);
                inline_comment = trailing_comment(&next[end + 1..]);
                unclosed = false;
                break;
            }
            acc.push_str(next);
        }
        let value = if quote == Quote::Double {
            unescape_double(&acc)
        } else {
            acc
        };
        return (
            LineKind::Entry {
                key: key.to_string(),
                value,
                exported,
                quote,
                inline_comment,
                raw_lines,
                line_eols,
                unclosed,
            },
            consumed,
        );
    }

    // Unquoted value, possibly with backslash line continuations.
    let mut raw_lines = vec![first_line.to_string()];
    let mut line_eols = vec![first_eol];
    let mut consumed = 1;
    let mut cur = trimmed;
    let mut joined = String::new();
    while trailing_backslash_odd(cur) && consumed < rest_lines.len() {
        joined.push_str(&cur[..cur.len() - 1]);
        let (next, next_eol) = rest_lines[consumed];
        raw_lines.push(next.to_string());
        line_eols.push(next_eol);
        consumed += 1;
        cur = next;
    }
    let (tail, inline_comment) = split_inline_comment(cur);
    joined.push_str(tail);
    (
        LineKind::Entry {
            key: key.to_string(),
            value: joined,
            exported,
            quote: Quote::None,
            inline_comment,
            raw_lines,
            line_eols,
            unclosed: false,
        },
        consumed,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaskState {
    Normal,
    InQuote(char),
    InBackslash,
    InPem,
}

fn is_pem_begin(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("-----BEGIN ") && t.ends_with("-----")
}

fn is_pem_end(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("-----END ") && t.ends_with("-----")
}

/// Whether `rhs` represents an empty value (`KEY=`, `KEY=""`, `KEY=''`,
/// `KEY= # comment`, `KEY="" # comment`). Fails closed on `KEY=#secret`
/// (no whitespace before `#`).
fn is_empty_rhs(rhs: &str) -> bool {
    let has_leading_ws = rhs.starts_with([' ', '\t']);
    let t = rhs.trim_start_matches([' ', '\t']);
    if t.is_empty() {
        return true;
    }
    if has_leading_ws && t.starts_with('#') {
        return true;
    }
    if let Some(rest) = t.strip_prefix('"')
        && let Some(end) = find_closing_quote(rest, '"')
    {
        let after = rest[end + 1..].trim();
        return rest[..end].is_empty() && (after.is_empty() || after.starts_with('#'));
    }
    if let Some(rest) = t.strip_prefix('\'')
        && let Some(end) = find_closing_quote(rest, '\'')
    {
        let after = rest[end + 1..].trim();
        return rest[..end].is_empty() && (after.is_empty() || after.starts_with('#'));
    }
    false
}

/// Detect base64 / PEM padding tails (`MIIEowIBAAKCAQEAabc123==`,
/// `QUJDREVGRzA=`, `ABCDEFGH12345678=`, etc.) that would otherwise look like a
/// `KEY=` assignment.
fn looks_like_base64_tail(exported: bool, key: &str, rhs: &str, space_before_eq: bool) -> bool {
    if exported || space_before_eq {
        return false;
    }
    let rhs_trimmed = rhs.trim_end();
    let has_lower = key.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = key.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = key.bytes().any(|b| b.is_ascii_digit());
    let has_underscore = key.contains('_');
    let all_upper = key.bytes().all(|b| b.is_ascii_uppercase());

    // `...==` base64 double-padding
    if rhs_trimmed == "=" {
        return key.len() >= 8
            || (has_lower && has_upper)
            || (has_lower && has_digit)
            || (has_upper && has_digit);
    }
    // Value starting with `=` on a long or mixed-case/digit "key"
    if rhs.starts_with('=') {
        return key.len() >= 40
            || (has_lower && has_digit)
            || (has_upper && has_lower && key.len() >= 12);
    }
    // `...=` base64 single-padding (empty rhs): fail closed when no `_`,
    // at least 8 chars, and not purely uppercase ASCII (so `HOSTNAME=` stays).
    if rhs_trimmed.is_empty() {
        if !has_underscore && key.len() >= 8 && !all_upper {
            return true;
        }
        if key.len() >= 40 && ((has_lower && has_digit) || (has_upper && has_lower)) {
            return true;
        }
    }
    false
}

fn mask_assignment(exported: bool, key: &str, rhs: &str) -> (String, MaskState) {
    let prefix = if exported {
        format!("export {key}=")
    } else {
        format!("{key}=")
    };
    let trimmed = rhs.trim_start_matches([' ', '\t']);
    if let Some(rest) = trimmed.strip_prefix('"') {
        return match find_closing_quote(rest, '"') {
            Some(end) => {
                let inner = &rest[..end];
                let after = rest[end + 1..].trim();
                let clean_after = after.is_empty() || after.starts_with('#');
                if inner.is_empty() && clean_after {
                    (prefix, MaskState::Normal)
                } else {
                    (format!("{prefix}{MASK}"), MaskState::Normal)
                }
            }
            None => (format!("{prefix}{MASK}"), MaskState::InQuote('"')),
        };
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        return match find_closing_quote(rest, '\'') {
            Some(end) => {
                let inner = &rest[..end];
                let after = rest[end + 1..].trim();
                let clean_after = after.is_empty() || after.starts_with('#');
                if inner.is_empty() && clean_after {
                    (prefix, MaskState::Normal)
                } else {
                    (format!("{prefix}{MASK}"), MaskState::Normal)
                }
            }
            None => (format!("{prefix}{MASK}"), MaskState::InQuote('\'')),
        };
    }
    if is_pem_begin(trimmed) {
        return (format!("{prefix}{MASK}"), MaskState::InPem);
    }
    if trailing_backslash_odd(trimmed) {
        return (format!("{prefix}{MASK}"), MaskState::InBackslash);
    }
    if is_empty_rhs(rhs) {
        (prefix, MaskState::Normal)
    } else {
        (format!("{prefix}{MASK}"), MaskState::Normal)
    }
}

/// Mask secret values in `.env` lines from the beginning of a file.
pub fn mask_lines(lines: &[String]) -> Vec<String> {
    mask_lines_from(lines, false)
}

/// Mask secret values in `.env` lines.
///
/// When `from_middle` is `true` (e.g. a window read starting past line 1 of a
/// large file), earlier lines may have left a multiline quote open, so any
/// non-blank line without a clear `KEY=` prefix (including `# ...` lines) is
/// masked in full.
pub fn mask_lines_from(lines: &[String], from_middle: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut state = MaskState::Normal;
    for line in lines {
        match state {
            MaskState::InQuote(q) => {
                out.push(MASK.to_string());
                if let Some(end) = find_closing_quote(line, q) {
                    let after = line[end + 1..].trim();
                    if after.is_empty() || after.starts_with('#') {
                        state = MaskState::Normal;
                    }
                }
            }
            MaskState::InBackslash => {
                out.push(MASK.to_string());
                if !trailing_backslash_odd(line) {
                    state = MaskState::Normal;
                }
            }
            MaskState::InPem => {
                out.push(MASK.to_string());
                if is_pem_end(line) {
                    state = MaskState::Normal;
                }
            }
            MaskState::Normal => {
                let effective = line.strip_prefix('\u{FEFF}').unwrap_or(line);
                let trimmed = effective.trim();
                if trimmed.is_empty() {
                    out.push(line.clone());
                    continue;
                }
                if is_pem_begin(trimmed) {
                    out.push(MASK.to_string());
                    state = MaskState::InPem;
                    continue;
                }
                if !from_middle && let Some(after_hash) = trimmed.strip_prefix('#') {
                    if after_hash.trim().is_empty() {
                        out.push("#".to_string());
                    } else if let Some((exported, key, rhs, space_before_eq)) =
                        split_assignment_raw(after_hash)
                        && !looks_like_base64_tail(exported, key, rhs, space_before_eq)
                    {
                        let prefix = if exported {
                            format!("# export {key}=")
                        } else {
                            format!("# {key}=")
                        };
                        if is_empty_rhs(rhs) {
                            out.push(prefix);
                        } else {
                            out.push(format!("{prefix}{MASK}"));
                        }
                    } else {
                        // Fail closed on all non-assignment comments (may hold
                        // pasted URLs, credentials, or secret notes).
                        out.push(MASK.to_string());
                    }
                    continue;
                }
                if let Some((exported, key, rhs, space_before_eq)) = split_assignment_raw(effective)
                    && !looks_like_base64_tail(exported, key, rhs, space_before_eq)
                {
                    let (masked, next) = mask_assignment(exported, key, rhs);
                    out.push(masked);
                    state = next;
                } else {
                    out.push(MASK.to_string());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ss(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn valid_key_rules() {
        for ok in ["A", "_A", "API_KEY", "db_url_2", "a1_B2"] {
            assert!(is_valid_key(ok), "{ok}");
        }
        for bad in ["", "1ABC", "A-B", "A.B", "A B", "KEY=VAL", "한글"] {
            assert!(!is_valid_key(bad), "{bad}");
        }
    }

    #[test]
    fn parser_round_trips_losslessly_including_mixed_eol_and_bom() {
        let samples = [
            "",
            "\n",
            "\u{FEFF}",
            "\u{FEFF}FIRST=1\nSECOND=2\n",
            "\u{FEFF}FIRST=1\r\nSECOND=2",
            "A=1\r\nB=2\nC=3\n",
            "A=1\nB=2\r\nC=3",
            "A=1\rB=2\r",
            "A=1\rB=2",
            "A=\"x\ry\"\nNEXT=ok\n",
            "# Header comment\n\nAPI_KEY=secret123\nexport DB_PASS=\"p@ss#word\" # inline\n# OLD_KEY=old_secret\nEMPTY=\nSINGLE='hello world'\n",
            "A=1\r\nB=\"line1\r\nline2\"\r\n# comment",
            "PRIVATE_KEY=\"-----BEGIN KEY-----\nMIIEowIBAAK\n-----END KEY-----\"\nNEXT=ok\n",
            "UNCLOSED=\"started\nstill secret\nNEXT=hidden",
            "GARBAGE LINE WITHOUT EQUALS\n=NOKEY\nGOOD=val\n",
            "CONT=part1\\\npart2\nAFTER=ok\n",
        ];
        for src in samples {
            let doc = EnvDoc::parse(src);
            assert_eq!(doc.serialize(), src, "round-trip failed for:\n{src:?}");
        }
    }

    #[test]
    fn parser_finds_all_keys_with_mixed_eol_and_bom() {
        // M9: mixed CRLF and LF finds every key (A, B, C)
        let mixed = EnvDoc::parse("A=1\r\nB=2\nC=3\n");
        let keys: Vec<&str> = mixed
            .items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(keys, ["A", "B", "C"]);
        assert_eq!(mixed.serialize(), "A=1\r\nB=2\nC=3\n");

        // M10: UTF-8 BOM parses first key properly and preserves BOM on serialize
        let bom = EnvDoc::parse("\u{FEFF}FIRST_KEY=val1\nSECOND_KEY=val2\n");
        assert!(bom.has_bom);
        let bom_keys: Vec<&str> = bom
            .items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(bom_keys, ["FIRST_KEY", "SECOND_KEY"]);
        assert_eq!(bom.serialize(), "\u{FEFF}FIRST_KEY=val1\nSECOND_KEY=val2\n");

        // Bare CR (`\r`) line endings parse every key and round-trip losslessly
        let cr = EnvDoc::parse("A=1\rB=2\r");
        let cr_keys: Vec<&str> = cr
            .items
            .iter()
            .filter_map(|i| match i {
                LineKind::Entry { key, .. } => Some(key.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(cr_keys, ["A", "B"]);
        assert_eq!(cr.serialize(), "A=1\rB=2\r");
    }

    #[test]
    fn parser_extracts_entries_disabled_multiline_and_invalid() {
        let src = "\
# Plain comment
# DISABLED_KEY=old_secret
export API_KEY=\"my \\\"quoted\\\" val\" # note
SINGLE='raw \\' not escape'
MULTI=\"line1
line2\"
BAD LINE
";
        let doc = EnvDoc::parse(src);
        assert!(matches!(&doc.items[0], LineKind::Comment { .. }));
        assert!(matches!(
            &doc.items[1],
            LineKind::Disabled { key, value, exported: false, .. }
            if key == "DISABLED_KEY" && value == "old_secret"
        ));
        assert!(matches!(
            &doc.items[2],
            LineKind::Entry { key, value, exported: true, quote: Quote::Double, inline_comment: Some(c), unclosed: false, .. }
            if key == "API_KEY" && value == "my \"quoted\" val" && c == "# note"
        ));
        assert!(matches!(
            &doc.items[3],
            LineKind::Entry { key, quote: Quote::Single, .. } if key == "SINGLE"
        ));
        assert!(matches!(
            &doc.items[4],
            LineKind::Entry { key, value, raw_lines, unclosed: false, .. }
            if key == "MULTI" && value == "line1\nline2" && raw_lines.len() == 2
        ));
        assert!(matches!(&doc.items[5], LineKind::Invalid { raw, .. } if raw == "BAD LINE"));
    }

    #[test]
    fn masks_active_values_preserves_keys_and_empty_values_including_inline_comments() {
        let input = ss(&[
            "#",
            "",
            "API_KEY=supersecret",
            "export DB_PASS=\"s3cr3t!\" # comment",
            "EMPTY=",
            "EMPTY_WITH_COMMENT= # 설명",
            "HASH_VALUE=#not_a_comment_secret",
            "EMPTY_DQ=\"\"",
            "EMPTY_DQ_COMMENT=\"\" # note",
            "EMPTY_SQ=''",
            "SPACED = secret_val",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                "#",
                "",
                &format!("API_KEY={MASK}"),
                &format!("export DB_PASS={MASK}"),
                "EMPTY=",
                "EMPTY_WITH_COMMENT=",
                &format!("HASH_VALUE={MASK}"),
                "EMPTY_DQ=",
                "EMPTY_DQ_COMMENT=",
                "EMPTY_SQ=",
                &format!("SPACED={MASK}"),
            ])
        );
    }

    #[test]
    fn masks_commented_out_variables_and_fails_closed_on_other_comments() {
        // H2: only valid `# [export ]KEY=...` reveals the key name; all other
        // comments (including URLs, credentials, query strings, or plain notes)
        // are masked in full.
        let input = ss(&[
            "# Database settings",
            "# db: postgres://app:hunter2@h/x",
            "# see postgres://app:hunter2@h/x?a=b",
            "# OLD_TOKEN=ghp_1234567890",
            "# export OLD_PASS=\"hunter2\"",
            "# note: fallback_secret=xyz",
            "# EMPTY_COMMENTED=",
            "# EMPTY_COMMENTED_NOTE= # note",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                &format!("# OLD_TOKEN={MASK}"),
                &format!("# export OLD_PASS={MASK}"),
                MASK,
                "# EMPTY_COMMENTED=",
                "# EMPTY_COMMENTED_NOTE=",
            ])
        );
    }

    #[test]
    fn masks_base64_padding_tails_and_unquoted_pem_blocks_in_full() {
        // H3: base64 padding tails (`==`, short/long single `=`) and unquoted
        // PEM blocks must never be misread as KEY= assignments, while normal
        // uppercase empty keys like `HOSTNAME=` stay visible.
        let input = ss(&[
            "MIIEowIBAAKCAQEAabc123==",
            "MIIEowIBAAKCAQEAabc1234567890abcdefGHIJKL=",
            "abcd1234efgh5678ijkl9012mnop3456qrst7890=",
            "QUJDREVGRzA=",
            "QUJDREVGRzAbcdefgh=",
            "abcdefgh1234=",
            "ABCDEFGH12345678=",
            "HOSTNAME=",
            "-----BEGIN RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEA1234567890==",
            "EVEN_LOOKS_LIKE_KEY=inside_pem",
            "-----END RSA PRIVATE KEY-----",
            "AFTER_PEM=secret",
            "RAW_PEM=-----BEGIN PRIVATE KEY-----",
            "MIIEowIBAAKCAQEAxyz987==",
            "-----END PRIVATE KEY-----",
            "AFTER_RAW_PEM=secret2",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                "HOSTNAME=",
                MASK,
                MASK,
                MASK,
                MASK,
                &format!("AFTER_PEM={MASK}"),
                &format!("RAW_PEM={MASK}"),
                MASK,
                MASK,
                &format!("AFTER_RAW_PEM={MASK}"),
            ])
        );
        // Same short base64 lines in mid-file windows are also masked in full.
        let mid = ss(&[
            "QUJDREVGRzA=",
            "QUJDREVGRzAbcdefgh=",
            "abcdefgh1234=",
            "ABCDEFGH12345678=",
            "HOSTNAME=",
        ]);
        assert_eq!(
            mask_lines_from(&mid, true),
            ss(&[MASK, MASK, MASK, MASK, "HOSTNAME="])
        );
    }

    #[test]
    fn masks_multiline_pem_and_backslash_continuations() {
        let input = ss(&[
            "PRIVATE_KEY=\"-----BEGIN RSA PRIVATE KEY-----",
            "MIIEowIBAAKCAQEA1234567890",
            "escaped \\\"quote\\\" still inside",
            "-----END RSA PRIVATE KEY-----\"",
            "AFTER=visible_key_hidden_val",
            "MULTI_SQ='line one",
            "line two'",
            "CONT=first_part\\",
            "second_part\\",
            "third_part",
            "DONE=secret",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                &format!("PRIVATE_KEY={MASK}"),
                MASK,
                MASK,
                MASK,
                &format!("AFTER={MASK}"),
                &format!("MULTI_SQ={MASK}"),
                MASK,
                &format!("CONT={MASK}"),
                MASK,
                MASK,
                &format!("DONE={MASK}"),
            ])
        );
    }

    #[test]
    fn masks_unclosed_quote_and_truncated_file_through_end() {
        let input = ss(&[
            "OPEN=\"secret start",
            "NEXT_LOOKS_LIKE_KEY=still_inside_quote",
            "# comment inside quote",
            "last line cut off",
        ]);
        let got = mask_lines(&input);
        assert_eq!(got, ss(&[&format!("OPEN={MASK}"), MASK, MASK, MASK]));
    }

    #[test]
    fn masks_escaped_backslash_before_closing_quote_accurately() {
        // `\\"` ends the double-quoted value, so the next line is a normal entry.
        let input = ss(&["PATH_VAL=\"ends_with_slash\\\\\"", "NEXT=secret"]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[&format!("PATH_VAL={MASK}"), &format!("NEXT={MASK}")])
        );
    }

    #[test]
    fn masks_unknown_and_unparseable_lines_in_full() {
        let long_truncated = format!("LONG_KEY={}", "s".repeat(20_000));
        let input = vec![
            "raw-bearer-token-without-equals".to_string(),
            "=orphan_secret_value".to_string(),
            "123INVALID=secret".to_string(),
            "   indented garbage".to_string(),
            "KEY secret_without_equals".to_string(),
            "KEY: yaml_style_secret".to_string(),
            "export  BARE_EXPORT".to_string(),
            "export  DOUBLE_SPACE_KEY=secret_ds".to_string(),
            "\tTAB_KEY=secret_tab".to_string(),
            long_truncated,
        ];
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                &format!("export DOUBLE_SPACE_KEY={MASK}"),
                &format!("TAB_KEY={MASK}"),
                &format!("LONG_KEY={MASK}"),
            ])
        );
    }

    #[test]
    fn closing_quote_with_suspicious_trailing_stays_masked_and_bom_handled() {
        // Suspicious trailing text after closing quote stays fail-closed.
        let input = ss(&[
            "A=\"line1",
            "end\" B=\"second_unclosed",
            "still_secret_line",
        ]);
        let got = mask_lines(&input);
        assert_eq!(got, ss(&[&format!("A={MASK}"), MASK, MASK]));

        // Leading UTF-8 BOM on Windows `.env` still reveals key and masks value.
        let bom = ss(&["\u{FEFF}API_KEY=win_secret"]);
        assert_eq!(mask_lines(&bom), ss(&[&format!("API_KEY={MASK}")]));
    }

    #[test]
    fn mutations_preserve_comments_bom_and_mixed_eol_cleanly() {
        let src = "\u{FEFF}# Header\r\n\nexport API_KEY=\"old\" # keep note\n# DISABLED=off_val\r\nPLAIN=1";
        let mut doc = EnvDoc::parse(src);

        // Update preserves export, double quotes, inline comment, and per-line EOL
        doc.update_entry(2, "API_KEY", "new val #1").unwrap();
        assert_eq!(
            doc.serialize(),
            "\u{FEFF}# Header\r\n\nexport API_KEY=\"new val #1\" # keep note\n# DISABLED=off_val\r\nPLAIN=1"
        );

        // Toggle disabled -> active -> disabled preserves CRLF
        assert!(doc.toggle_comment(3).unwrap());
        assert!(doc.serialize().contains("\nDISABLED=off_val\r\n"));
        assert!(!doc.toggle_comment(3).unwrap());
        assert!(doc.serialize().contains("\n# DISABLED=off_val\r\n"));

        // Add new entry appends newline after previous no-EOL line and detects duplicates
        let idx = doc.add_entry("PLAIN", "2").unwrap();
        assert!(doc.duplicate_keys().contains("PLAIN"));
        assert!(doc.serialize().ends_with("PLAIN=1\r\nPLAIN=2\r\n"));
        assert!(doc.remove_item(idx).is_some());
        assert!(doc.duplicate_keys().is_empty());

        // Invalid key is rejected
        assert!(doc.add_entry("1BAD", "x").is_err());
        assert!(doc.update_entry(0, "OK", "x").is_err());

        // Editing one key leaves untouched lines (including quoted bare `\r`
        // and bare `\r` line endings) byte-for-byte identical.
        let cr_src = "\u{FEFF}A=\"x\ry\"\nB=old\rC=keep\r\n";
        let mut cr_doc = EnvDoc::parse(cr_src);
        cr_doc.update_entry(1, "B", "new").unwrap();
        assert_eq!(cr_doc.serialize(), "\u{FEFF}A=\"x\ry\"\nB=new\rC=keep\r\n");
    }

    #[test]
    fn masks_mid_file_window_fail_closed() {
        // Window starting inside a PEM key: continuation lines, base64 padding,
        // closing quote, and even `#` lines are masked; valid `KEY=` lines
        // still reveal only the key name.
        let input = ss(&[
            "MIIEowIBAAKCAQEA_middle_of_pem",
            "MIIEowIBAAKCAQEAabc123==",
            "aBcDeFg1=",
            "# maybe inside multiline string",
            "-----END RSA PRIVATE KEY-----\"",
            "",
            "DB_HOST=prod.internal",
            "DB_PASS=\"secret",
            "line2_of_new_secret",
        ]);
        let got = mask_lines_from(&input, true);
        assert_eq!(
            got,
            ss(&[
                MASK,
                MASK,
                MASK,
                MASK,
                MASK,
                "",
                &format!("DB_HOST={MASK}"),
                &format!("DB_PASS={MASK}"),
                MASK,
            ])
        );
    }
}
