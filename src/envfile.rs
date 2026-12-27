//! Pure `.env` parser, lossless round-trip serializer, and fail-closed
//! value masking.
//!
//! No IO or rendering lives here.
//!
//! Masking fails closed:
//! - Active assignments (`KEY=val`, `export KEY=val`): value is replaced with
//!   [`MASK`]; empty values (`KEY=`, `KEY=""`, `KEY=''`) stay empty.
//! - Commented-out assignments (`# KEY=val`, `# export KEY=val`, or any `# ...=...`):
//!   everything after `=` is replaced with [`MASK`].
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

/// One logical item of a `.env` file, retaining raw lines for lossless round-trip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineKind {
    Blank {
        raw: String,
    },
    Comment {
        raw: String,
    },
    /// Commented-out variable (`# KEY=VALUE` or `# export KEY=VALUE`).
    Disabled {
        key: String,
        value: String,
        exported: bool,
        quote: Quote,
        raw: String,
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
        /// True when a quoted value reached EOF without a closing quote.
        unclosed: bool,
    },
    /// Line that could not be parsed as blank, comment, or assignment.
    Invalid {
        raw: String,
    },
}

/// A parsed `.env` document that preserves original line endings and formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvDoc {
    pub items: Vec<LineKind>,
    pub eol: &'static str,
    pub trailing_newline: bool,
}

impl EnvDoc {
    /// Parse raw `.env` text into a lossless [`EnvDoc`].
    pub fn parse(text: &str) -> Self {
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let trailing_newline = text.ends_with('\n');
        if text.is_empty() {
            return Self {
                items: Vec::new(),
                eol,
                trailing_newline: false,
            };
        }
        let body = text.strip_suffix(eol).or_else(|| text.strip_suffix('\n'));
        let raw_lines: Vec<&str> = match body {
            Some("") => vec![""],
            Some(rest) => rest.split(eol).collect(),
            None => text.split(eol).collect(),
        };
        let mut items = Vec::new();
        let mut i = 0;
        while i < raw_lines.len() {
            let line = raw_lines[i];
            let trimmed = line.trim();
            if trimmed.is_empty() {
                items.push(LineKind::Blank {
                    raw: line.to_string(),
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
                    });
                } else {
                    items.push(LineKind::Comment {
                        raw: line.to_string(),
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
                });
                i += 1;
            }
        }
        Self {
            items,
            eol,
            trailing_newline,
        }
    }

    /// Reconstruct the exact text (including original EOL and trailing newline).
    pub fn serialize(&self) -> String {
        if self.items.is_empty() {
            return String::new();
        }
        let mut lines: Vec<&str> = Vec::new();
        for item in &self.items {
            match item {
                LineKind::Blank { raw }
                | LineKind::Comment { raw }
                | LineKind::Disabled { raw, .. }
                | LineKind::Invalid { raw } => lines.push(raw),
                LineKind::Entry { raw_lines, .. } => {
                    for l in raw_lines {
                        lines.push(l);
                    }
                }
            }
        }
        let mut out = lines.join(self.eol);
        if self.trailing_newline {
            out.push_str(self.eol);
        }
        out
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

/// Split `[export ]KEY=RHS` when `KEY` is a valid env identifier.
fn split_assignment(s: &str) -> Option<(bool, &str, &str)> {
    let s = s.trim_start_matches([' ', '\t']);
    let (exported, rest) = match s.strip_prefix("export") {
        Some(after) if after.starts_with([' ', '\t']) => {
            (true, after.trim_start_matches([' ', '\t']))
        }
        _ => (false, s),
    };
    let (left, rhs) = rest.split_once('=')?;
    let key = left.trim_end_matches([' ', '\t']);
    is_valid_key(key).then_some((exported, key, rhs))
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

fn parse_entry(exported: bool, key: &str, rhs: &str, rest_lines: &[&str]) -> (LineKind, usize) {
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
                    raw_lines: vec![rest_lines[0].to_string()],
                    unclosed: false,
                },
                1,
            );
        }
        // Multiline quoted value: consume until matching closing quote or EOF.
        let mut raw_lines = vec![rest_lines[0].to_string()];
        let mut acc = after_open.to_string();
        let mut consumed = 1;
        let mut inline_comment = None;
        let mut unclosed = true;
        while consumed < rest_lines.len() {
            let next = rest_lines[consumed];
            raw_lines.push(next.to_string());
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
                unclosed,
            },
            consumed,
        );
    }

    // Unquoted value, possibly with backslash line continuations.
    let mut raw_lines = vec![rest_lines[0].to_string()];
    let mut consumed = 1;
    let mut cur = trimmed;
    let mut joined = String::new();
    while trailing_backslash_odd(cur) && consumed < rest_lines.len() {
        joined.push_str(&cur[..cur.len() - 1]);
        let next = rest_lines[consumed];
        raw_lines.push(next.to_string());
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
}

fn is_empty_rhs(rhs: &str) -> bool {
    let t = rhs.trim();
    t.is_empty() || t == "\"\"" || t == "''"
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
    if trailing_backslash_odd(trimmed) {
        return (format!("{prefix}{MASK}"), MaskState::InBackslash);
    }
    if trimmed.trim().is_empty() {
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
            MaskState::Normal => {
                let effective = line.strip_prefix('\u{FEFF}').unwrap_or(line);
                let trimmed = effective.trim();
                if trimmed.is_empty() {
                    out.push(line.clone());
                    continue;
                }
                if !from_middle && trimmed.starts_with('#') {
                    if let Some((before, after)) = effective.split_once('=') {
                        if is_empty_rhs(after) {
                            out.push(format!("{}=", before.trim_end()));
                        } else {
                            out.push(format!("{}={MASK}", before.trim_end()));
                        }
                    } else {
                        out.push(line.clone());
                    }
                    continue;
                }
                if let Some((exported, key, rhs)) = split_assignment(effective) {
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
    fn parser_round_trips_losslessly() {
        let samples = [
            "",
            "\n",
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
        assert!(matches!(&doc.items[5], LineKind::Invalid { raw } if raw == "BAD LINE"));
    }

    #[test]
    fn masks_active_values_preserves_keys_and_empty_values() {
        let input = ss(&[
            "# App config",
            "",
            "API_KEY=supersecret",
            "export DB_PASS=\"s3cr3t!\" # comment",
            "EMPTY=",
            "EMPTY_DQ=\"\"",
            "EMPTY_SQ=''",
            "SPACED = secret_val",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                "# App config",
                "",
                &format!("API_KEY={MASK}"),
                &format!("export DB_PASS={MASK}"),
                "EMPTY=",
                "EMPTY_DQ=",
                "EMPTY_SQ=",
                &format!("SPACED={MASK}"),
            ])
        );
    }

    #[test]
    fn masks_commented_out_variables_and_comments_with_equals() {
        let input = ss(&[
            "# Database settings",
            "# OLD_TOKEN=ghp_1234567890",
            "# export OLD_PASS=\"hunter2\"",
            "# note: fallback_secret=xyz",
            "# EMPTY_COMMENTED=",
        ]);
        let got = mask_lines(&input);
        assert_eq!(
            got,
            ss(&[
                "# Database settings",
                &format!("# OLD_TOKEN={MASK}"),
                &format!("# export OLD_PASS={MASK}"),
                &format!("# note: fallback_secret={MASK}"),
                "# EMPTY_COMMENTED=",
            ])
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
        let input = ss(&[
            "raw-bearer-token-without-equals",
            "=orphan_secret_value",
            "123INVALID=secret",
            "   indented garbage",
        ]);
        let got = mask_lines(&input);
        assert_eq!(got, ss(&[MASK, MASK, MASK, MASK]));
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
    fn masks_mid_file_window_fail_closed() {
        // Window starting inside a PEM key: continuation lines, closing quote,
        // and even `#` lines (which could be inside an open quote) are masked;
        // valid `KEY=` lines still reveal only the key name.
        let input = ss(&[
            "MIIEowIBAAKCAQEA_middle_of_pem",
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
                "",
                &format!("DB_HOST={MASK}"),
                &format!("DB_PASS={MASK}"),
                MASK,
            ])
        );
    }
}
