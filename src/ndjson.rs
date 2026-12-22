//! NDJSON / JSON Lines log detection, safe parsing, summary/pretty rendering,
//! and jq-style field filtering (HDIR-191).
//!
//! Pure module with zero IO. Mixed plain-text and JSON lines are handled safely:
//! any line that is not a JSON object (or exceeds [`MAX_JSON_LINE_BYTES`]) falls
//! back to plain text without error.

use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::compare_view::sanitize;

/// Maximum raw line length parsed as JSON (64 KiB). Longer lines stay raw text
/// so pathological single-line blobs cannot stall streaming or blow up memory.
pub const MAX_JSON_LINE_BYTES: usize = 64 * 1024;
/// Maximum pretty-printed lines emitted for a single JSON record.
pub const MAX_PRETTY_LINES: usize = 256;
/// Maximum extra `k=v` pairs appended to a one-line summary.
const MAX_SUMMARY_EXTRAS: usize = 8;

/// Normalized log severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Trace => "TRACE",
            Level::Debug => "DEBUG",
            Level::Info => "INFO ",
            Level::Warn => "WARN ",
            Level::Error => "ERROR",
            Level::Fatal => "FATAL",
        }
    }

    pub fn canonical(self) -> &'static str {
        match self {
            Level::Trace => "trace",
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
            Level::Fatal => "fatal",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Level::Trace => Color::DarkGray,
            Level::Debug => Color::Cyan,
            Level::Info => Color::Green,
            Level::Warn => Color::Yellow,
            Level::Error => Color::Red,
            Level::Fatal => Color::LightRed,
        }
    }
}

/// How NDJSON records are displayed in the F3 viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderMode {
    /// One-line colored summary (`timestamp [LEVEL] message k=v ...`).
    #[default]
    Summary,
    /// Pretty-printed multi-line JSON.
    Pretty,
    /// Original raw text.
    Raw,
}

impl RenderMode {
    pub fn next(self) -> Self {
        match self {
            RenderMode::Summary => RenderMode::Pretty,
            RenderMode::Pretty => RenderMode::Raw,
            RenderMode::Raw => RenderMode::Summary,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            RenderMode::Summary => "JSON",
            RenderMode::Pretty => "JSON+",
            RenderMode::Raw => "RAW",
        }
    }
}

/// Parsed JSON object log line.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonLine {
    pub timestamp: Option<String>,
    pub level: Option<Level>,
    pub message: Option<String>,
    pub extras: Vec<(String, String)>,
    /// Keys left out of `extras` by the cap (shown as `…+N`).
    pub extras_omitted: usize,
    pub value: Value,
}

/// Whether `path` has a `.jsonl` or `.ndjson` extension (case-insensitive).
pub fn is_jsonl_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl") || ext.eq_ignore_ascii_case("ndjson"))
}

/// Fast check: does `line` look like a JSON object after optional UTF-8 BOM and whitespace?
fn strip_bom_and_ws(line: &str) -> &str {
    line.strip_prefix('\u{FEFF}').unwrap_or(line).trim()
}

/// Whether the line starts (after BOM and whitespace) with `{`, whatever its
/// length: a line like that that does not parse is a damaged JSON record, not
/// plain text.
pub fn looks_like_json_object(line: &str) -> bool {
    strip_bom_and_ws(line).starts_with('{')
}

/// A line that starts like a JSON object and was cut (it ends with the `…`
/// cut marker) or is over [`MAX_JSON_LINE_BYTES`]: a damaged record, which no
/// field condition can be decided on. A short line that merely starts with `{`
/// (`{req} failed`) is plain text.
pub fn is_cut_json(line: &str) -> bool {
    looks_like_json_object(line) && (line.len() > MAX_JSON_LINE_BYTES || line.ends_with('…'))
}

/// Whether most of the sampled non-empty lines are plain text (do not start
/// with `{`). Used to tell the user what a field filter does on such a log.
pub fn mostly_plain<'a>(lines: impl IntoIterator<Item = &'a str>) -> bool {
    let (mut plain, mut json) = (0usize, 0usize);
    for l in lines {
        if l.trim().is_empty() {
            continue;
        }
        if looks_like_json_object(l) {
            json += 1;
        } else {
            plain += 1;
        }
    }
    plain > json
}

fn starts_like_object(line: &str) -> bool {
    line.len() <= MAX_JSON_LINE_BYTES && strip_bom_and_ws(line).starts_with('{')
}

/// Detect NDJSON content from a sample of lines (up to 20 non-empty lines).
/// Returns `true` when at least half of sampled non-empty lines are JSON objects
/// (and at least 1 JSON object is present).
pub fn looks_like_ndjson<S: AsRef<str>>(lines: &[S]) -> bool {
    let mut non_empty = 0usize;
    let mut json_objs = 0usize;
    for l in lines {
        let s = l.as_ref().trim();
        if s.is_empty() {
            continue;
        }
        non_empty += 1;
        if starts_like_object(s) && matches!(serde_json::from_str::<Value>(s), Ok(Value::Object(_)))
        {
            json_objs += 1;
        }
        if non_empty >= 20 {
            break;
        }
    }
    json_objs > 0 && json_objs * 2 >= non_empty
}

const TS_KEYS: &[&str] = &["timestamp", "ts", "time", "@timestamp", "datetime", "date"];
const LEVEL_KEYS: &[&str] = &["level", "lvl", "severity", "loglevel"];
const MSG_KEYS: &[&str] = &["msg", "message", "event", "error", "err", "log"];

fn parse_level_str(s: &str) -> Option<Level> {
    match s.trim().to_ascii_lowercase().as_str() {
        "trace" | "trc" => Some(Level::Trace),
        "debug" | "dbg" => Some(Level::Debug),
        "info" | "inf" | "information" => Some(Level::Info),
        "warn" | "wrn" | "warning" => Some(Level::Warn),
        "error" | "err" => Some(Level::Error),
        "fatal" | "ftl" | "crit" | "critical" | "panic" => Some(Level::Fatal),
        _ => None,
    }
}

fn parse_level_value(v: &Value) -> Option<Level> {
    match v {
        Value::String(s) => parse_level_str(s),
        Value::Number(n) => match n.as_u64()? {
            0..=15 => Some(Level::Trace),
            16..=25 => Some(Level::Debug),
            26..=35 => Some(Level::Info),
            36..=45 => Some(Level::Warn),
            46..=55 => Some(Level::Error),
            _ => Some(Level::Fatal),
        },
        _ => None,
    }
}

fn scalar_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => sanitize(s),
        Value::Array(_) | Value::Object(_) => sanitize(&v.to_string()),
    }
}

#[cfg(test)]
thread_local! {
    static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many lines got as far as the JSON parser on this thread.
#[cfg(test)]
pub(crate) fn parse_count() -> usize {
    PARSES.with(std::cell::Cell::get)
}

/// Parse one raw log line as a JSON object. Returns `None` for plain text,
/// invalid JSON, non-object JSON, or lines exceeding [`MAX_JSON_LINE_BYTES`].
pub fn parse_line(raw: &str) -> Option<JsonLine> {
    if !starts_like_object(raw) {
        return None;
    }
    #[cfg(test)]
    PARSES.with(|n| n.set(n.get() + 1));
    let value: Value = serde_json::from_str(strip_bom_and_ws(raw)).ok()?;
    let obj = value.as_object()?;

    let mut ts_key: Option<&str> = None;
    let mut timestamp = None;
    for &k in TS_KEYS {
        if let Some(v) = obj.get(k)
            && !v.is_null()
        {
            ts_key = Some(k);
            timestamp = Some(scalar_string(v));
            break;
        }
    }

    let mut lvl_key: Option<&str> = None;
    let mut level = None;
    for &k in LEVEL_KEYS {
        if let Some(v) = obj.get(k)
            && let Some(l) = parse_level_value(v)
        {
            lvl_key = Some(k);
            level = Some(l);
            break;
        }
    }

    let mut msg_key: Option<&str> = None;
    let mut message = None;
    for &k in MSG_KEYS {
        if let Some(v) = obj.get(k)
            && !v.is_null()
        {
            msg_key = Some(k);
            message = Some(scalar_string(v));
            break;
        }
    }

    let mut extras = Vec::new();
    let mut extras_omitted = 0;
    for (k, v) in obj {
        if Some(k.as_str()) == ts_key || Some(k.as_str()) == lvl_key || Some(k.as_str()) == msg_key
        {
            continue;
        }
        if extras.len() >= MAX_SUMMARY_EXTRAS {
            extras_omitted += 1;
            continue;
        }
        extras.push((sanitize(k), scalar_string(v)));
    }

    Some(JsonLine {
        timestamp,
        level,
        message,
        extras,
        extras_omitted,
        value,
    })
}

/// Format a parsed [`JsonLine`] as a plain summary string (for search / width).
pub fn summary_plain(j: &JsonLine) -> String {
    let mut out = String::new();
    if let Some(ts) = &j.timestamp {
        out.push_str(ts);
        out.push(' ');
    }
    if let Some(lvl) = j.level {
        out.push('[');
        out.push_str(lvl.label().trim());
        out.push_str("] ");
    }
    if let Some(msg) = &j.message {
        out.push_str(msg);
    }
    for (k, v) in &j.extras {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    if j.extras_omitted > 0 {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&format!("…+{}", j.extras_omitted));
    }
    out
}

/// Format a parsed [`JsonLine`] as a colored [`ratatui::text::Line`].
pub fn summary_spans(j: &JsonLine, base: Style) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let muted = base.fg(Color::DarkGray);
    if let Some(ts) = &j.timestamp {
        spans.push(Span::styled(format!("{ts} "), muted));
    }
    if let Some(lvl) = j.level {
        let style = base.fg(lvl.color()).add_modifier(Modifier::BOLD);
        spans.push(Span::styled(format!("[{}] ", lvl.label().trim()), style));
    }
    if let Some(msg) = &j.message {
        spans.push(Span::styled(msg.clone(), base));
    }
    for (k, v) in &j.extras {
        if !spans.is_empty() {
            spans.push(Span::styled(" ", base));
        }
        spans.push(Span::styled(format!("{k}="), base.fg(Color::Cyan)));
        spans.push(Span::styled(v.clone(), muted));
    }
    if j.extras_omitted > 0 {
        if !spans.is_empty() {
            spans.push(Span::styled(" ", base));
        }
        spans.push(Span::styled(format!("…+{}", j.extras_omitted), muted));
    }
    if spans.is_empty() {
        spans.push(Span::styled("{}".to_string(), muted));
    }
    Line::from(spans)
}

/// Format a parsed [`JsonLine`] as pretty-printed lines (capped at [`MAX_PRETTY_LINES`]).
pub fn format_pretty(j: &JsonLine) -> Vec<String> {
    let pretty = serde_json::to_string_pretty(&j.value).unwrap_or_else(|_| j.value.to_string());
    let mut lines: Vec<String> = pretty
        .lines()
        .take(MAX_PRETTY_LINES)
        .map(sanitize)
        .collect();
    if pretty.lines().count() > MAX_PRETTY_LINES {
        lines.push("  …".to_string());
    }
    lines
}

// ------------------------------------------------------------ jq-style filter

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Field exists and is non-null (`req_id` or `.req_id`).
    Exists,
    /// Exact scalar equality (`level=error`, case-insensitive for strings).
    Eq(String),
    /// Inequality (`level!=debug`).
    Ne(String),
    /// Case-insensitive substring match (`msg~timeout`).
    Contains(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clause {
    /// Dotted path segments (e.g. `["user", "id"]` for `.user.id=42`).
    pub path: Vec<String>,
    pub op: Op,
    pub negate: bool,
}

/// Space-separated AND field filter (`level=error req_id !health`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldFilter {
    pub clauses: Vec<Clause>,
}

fn split_filter_tokens(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = expr.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        while i < n && chars[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut cur = String::new();
        while i < n && !chars[i].is_ascii_whitespace() {
            let c = chars[i];
            // A quote opens a quoted span only at token start or right after `=` / `~`
            // (so apostrophes inside words like `don't` stay literal).
            let can_open_quote = (c == '"' || c == '\'')
                && (cur.is_empty() || cur.ends_with('=') || cur.ends_with('~'));
            if can_open_quote {
                // The closing quote must end the token (followed by whitespace or the end),
                // so an apostrophe inside the value (`msg~'it's broken'`) stays literal.
                let close = (i + 1..n).find(|&j| {
                    chars[j] == c && chars.get(j + 1).is_none_or(|n| n.is_ascii_whitespace())
                });
                if let Some(end) = close {
                    cur.extend(&chars[i + 1..end]);
                    i = end + 1;
                    continue;
                }
                // Unmatched quote: keep literal
                cur.push(c);
                i += 1;
            } else {
                cur.push(c);
                i += 1;
            }
        }
        out.push(cur);
    }
    out
}

fn valid_field_path(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.strip_prefix('.').unwrap_or(raw);
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<String> = trimmed.split('.').map(str::to_owned).collect();
    if parts.iter().any(|p| {
        p.is_empty()
            || !p
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'@'))
    }) {
        return None;
    }
    Some(parts)
}

/// Parse a jq-style field filter expression.
///
/// Returns `Some(FieldFilter)` only when `expr` contains explicit field syntax:
/// `key=val`, `key!=val`, `key~substr`, `.key`, or `!key` (with valid dotted field
/// paths). Ordinary regex strings like `ERR|WARN` or `timeout` return `None` so
/// callers can fall back to regex filtering.
pub fn parse_filter(expr: &str) -> Option<FieldFilter> {
    let tokens = split_filter_tokens(expr.trim());
    if tokens.is_empty() {
        return None;
    }
    let mut saw_explicit = false;
    let mut clauses = Vec::with_capacity(tokens.len());
    for tok in tokens {
        let (negate, body) = match tok.strip_prefix('!') {
            Some(rest) if !rest.is_empty() => {
                saw_explicit = true;
                (true, rest)
            }
            _ => (false, tok.as_str()),
        };
        if let Some((k, v)) = body.split_once("!=") {
            let path = valid_field_path(k)?;
            saw_explicit = true;
            clauses.push(Clause {
                path,
                op: Op::Ne(v.to_string()),
                negate,
            });
        } else if let Some((k, v)) = body.split_once('=') {
            let path = valid_field_path(k)?;
            saw_explicit = true;
            clauses.push(Clause {
                path,
                op: Op::Eq(v.to_string()),
                negate,
            });
        } else if let Some((k, v)) = body.split_once('~') {
            let path = valid_field_path(k)?;
            saw_explicit = true;
            clauses.push(Clause {
                path,
                op: Op::Contains(v.to_string()),
                negate,
            });
        } else {
            if body.starts_with('.') {
                saw_explicit = true;
            }
            let path = valid_field_path(body)?;
            clauses.push(Clause {
                path,
                op: Op::Exists,
                negate,
            });
        }
    }
    if !saw_explicit {
        return None;
    }
    Some(FieldFilter { clauses })
}

fn lookup<'a>(val: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = val;
    for (i, seg) in path.iter().enumerate() {
        let obj = cur.as_object()?;
        if let Some(next) = obj.get(seg.as_str()) {
            cur = next;
        } else if i == 0 && path.len() == 1 {
            // Convenience aliases for top-level `level` and `msg`
            if seg == "level" {
                cur = LEVEL_KEYS.iter().find_map(|&k| obj.get(k))?;
            } else if seg == "msg" || seg == "message" {
                cur = MSG_KEYS.iter().find_map(|&k| obj.get(k))?;
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    Some(cur)
}

fn value_eq(actual: &Value, want: &str, is_level: bool) -> bool {
    if is_level && let Some(lvl) = parse_level_value(actual) {
        if let Some(want_lvl) = parse_level_str(want) {
            return lvl == want_lvl;
        }
        if lvl.canonical().eq_ignore_ascii_case(want) {
            return true;
        }
    }
    match actual {
        Value::String(s) => s.eq_ignore_ascii_case(want),
        Value::Number(n) => n.to_string() == want,
        Value::Bool(b) => b.to_string().eq_ignore_ascii_case(want),
        Value::Null => want.eq_ignore_ascii_case("null"),
        // An array matches when any element does (`tags=db` on `"tags":["db","slow"]`).
        Value::Array(a) => a.iter().any(|e| value_eq(e, want, false)),
        _ => false,
    }
}

impl FieldFilter {
    pub fn matches_value(&self, val: &Value) -> bool {
        if !val.is_object() {
            return false;
        }
        self.clauses.iter().all(|c| {
            let found = lookup(val, &c.path);
            let is_level = c.path.len() == 1 && c.path[0] == "level";
            let matched = match (&c.op, found) {
                (Op::Exists, Some(v)) => !v.is_null(),
                (Op::Exists, None) => false,
                (Op::Eq(want), Some(v)) => value_eq(v, want, is_level),
                (Op::Eq(_), None) => false,
                (Op::Ne(want), Some(v)) => !value_eq(v, want, is_level),
                (Op::Ne(_), None) => true,
                (Op::Contains(sub), Some(v)) => scalar_string(v)
                    .to_lowercase()
                    .contains(&sub.to_lowercase()),
                (Op::Contains(_), None) => false,
            };
            if c.negate { !matched } else { matched }
        })
    }

    /// Match a raw log line against this filter. Non-JSON lines do not match.
    pub fn matches_line(&self, raw: &str) -> bool {
        if !starts_like_object(raw) {
            return false;
        }
        serde_json::from_str::<Value>(strip_bom_and_ws(raw))
            .ok()
            .is_some_and(|v| self.matches_value(&v))
    }

    /// Evaluate a parsed JSON line against this field filter, or fall back to
    /// `fallback` (case-insensitive regex) for non-JSON lines.
    /// A valid JSON object that fails the field filter is NEVER passed to `fallback`;
    /// neither is a cut or oversized line that starts with `{`.
    pub fn matches_or_fallback(
        &self,
        raw: &str,
        parsed: Option<&JsonLine>,
        fallback: Option<&regex::Regex>,
    ) -> bool {
        if let Some(j) = parsed {
            self.matches_value(&j.value)
        } else if is_cut_json(raw) {
            // A cut or oversized JSON record is not plain text: no field
            // condition can be decided on it, so it never matches.
            false
        } else {
            fallback.is_some_and(|re| re.is_match(raw))
        }
    }
}

/// Compile a case-insensitive regex fallback for non-JSON lines when a field
/// filter expression is active.
pub fn compile_plain_fallback(pat: &str) -> Option<regex::Regex> {
    regex::RegexBuilder::new(pat)
        .case_insensitive(true)
        .size_limit(1 << 20)
        .dfa_size_limit(2 << 20)
        .build()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_jsonl_extension_and_mixed_content() {
        assert!(is_jsonl_path(Path::new("/var/log/app.jsonl")));
        assert!(is_jsonl_path(Path::new("events.NDJSON")));
        assert!(!is_jsonl_path(Path::new("app.log")));

        let mixed = vec![
            "starting server...",
            r#"{"ts":"2026-12-20T01:00:00Z","level":"info","msg":"ready","port":8080}"#,
            r#"{"ts":"2026-12-20T01:00:01Z","level":"error","msg":"db fail","req_id":"r1"}"#,
        ];
        assert!(looks_like_ndjson(&mixed));

        let plain = vec!["hello world", "another line", "not json"];
        assert!(!looks_like_ndjson(&plain));
    }

    #[test]
    fn parses_json_lines_and_safely_skips_plain_or_oversized() {
        let j = parse_line(
            r#"{"timestamp":"12:00:00","level":"ERROR","msg":"boom","req_id":"abc","code":500}"#,
        )
        .unwrap();
        assert_eq!(j.timestamp.as_deref(), Some("12:00:00"));
        assert_eq!(j.level, Some(Level::Error));
        assert_eq!(j.message.as_deref(), Some("boom"));
        assert!(summary_plain(&j).contains("12:00:00 [ERROR] boom"));
        assert!(summary_plain(&j).contains("req_id=abc"));

        // Numeric Pino/Bunyan level (50 -> Error)
        let pino = parse_line(r#"{"time":1700000000,"level":50,"msg":"pino err"}"#).unwrap();
        assert_eq!(pino.level, Some(Level::Error));

        // Mixed plain text and broken JSON safely return None
        assert!(parse_line("plain text line").is_none());
        assert!(parse_line("{broken json").is_none());
        assert!(parse_line("[1, 2, 3]").is_none());

        // Oversized line safely skipped
        let huge = format!(r#"{{"msg":"{}"}}"#, "a".repeat(MAX_JSON_LINE_BYTES + 16));
        assert!(parse_line(&huge).is_none());
    }

    #[test]
    fn field_filter_supports_eq_ne_contains_exists_nested_and_negation() {
        let line1 =
            r#"{"level":"error","msg":"connection timeout","req_id":"r42","user":{"id":7}}"#;
        let line2 = r#"{"lvl":"info","message":"health ok","health":true,"user":{"id":8}}"#;
        let line3 = r#"{"level":50,"msg":"fatal db","req_id":"r99"}"#;

        let f = parse_filter("level=error req_id").unwrap();
        assert!(f.matches_line(line1));
        assert!(!f.matches_line(line2));
        assert!(f.matches_line(line3)); // numeric level 50 == error
        assert!(!f.matches_line("plain text error"));

        let f_nested = parse_filter(".user.id=7 msg~TIMEOUT").unwrap();
        assert!(f_nested.matches_line(line1));
        assert!(!f_nested.matches_line(line2));

        let f_ne = parse_filter("level!=error !health").unwrap();
        assert!(!f_ne.matches_line(line1));
        assert!(!f_ne.matches_line(line2));

        let f_exists = parse_filter(".req_id").unwrap();
        assert!(f_exists.matches_line(line1));
        assert!(!f_exists.matches_line(line2));

        // Ordinary regexes return None so Follow keeps regex mode
        assert!(parse_filter("ERR|WARN").is_none());
        assert!(parse_filter("timeout").is_none());

        // Level aliases normalize on both record and filter sides
        let warn_line = r#"{"level":"warn","msg":"careful"}"#;
        let err_line = r#"{"level":"error","msg":"don't panic"}"#;
        assert!(
            parse_filter("level=warning")
                .unwrap()
                .matches_line(warn_line)
        );
        assert!(parse_filter("level=err").unwrap().matches_line(err_line));

        // Apostrophe inside an unquoted value does not swallow the next token
        let apostrophe = parse_filter("msg~don't level=error").unwrap();
        assert_eq!(apostrophe.clauses.len(), 2);
        assert!(apostrophe.matches_line(err_line));
        assert!(!apostrophe.matches_line(warn_line));

        // Quoted value with spaces works after `=` or `~`
        let quoted = parse_filter(r#"msg="don't panic" level=err"#).unwrap();
        assert!(quoted.matches_line(err_line));

        // UTF-8 BOM before `{` is still parsed
        let bom_line = format!("\u{FEFF}{err_line}");
        assert!(parse_line(&bom_line).is_some());
        assert!(quoted.matches_line(&bom_line));

        // Valid JSON that fails the field filter must NOT fall back to regex text match
        let status_f = parse_filter("status=500").unwrap();
        let fb = compile_plain_fallback("status=500");
        let sneaky = r#"{"status":200,"note":"status=500"}"#;
        let parsed_sneaky = parse_line(sneaky);
        assert!(!status_f.matches_or_fallback(sneaky, parsed_sneaky.as_ref(), fb.as_ref()));
        // Plain logfmt line falls back case-insensitively
        assert!(status_f.matches_or_fallback("STATUS=500 err", None, fb.as_ref()));
    }

    #[test]
    fn summary_spans_highlights_level_and_pretty_caps_lines() {
        let j = parse_line(r#"{"ts":"01:02:03","level":"warn","msg":"slow","ms":120}"#).unwrap();
        let line = summary_spans(&j, Style::default());
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("[WARN]"));
        assert!(text.contains("slow"));
        assert!(text.contains("ms=120"));
        assert!(
            line.spans
                .iter()
                .any(|s| s.style.fg == Some(Level::Warn.color()))
        );

        let pretty = format_pretty(&j);
        assert!(pretty.len() > 2);
        assert_eq!(pretty[0], "{");
    }

    #[test]
    fn streaming_filter_handles_ten_thousand_lines_quickly() {
        let f = parse_filter("level=error req_id").unwrap();
        let mut hits = 0usize;
        for i in 0..10_000 {
            let line = if i % 10 == 0 {
                format!(r#"{{"ts":"12:00:00","level":"error","msg":"fail {i}","req_id":"r{i}"}}"#)
            } else {
                format!(r#"{{"ts":"12:00:00","level":"info","msg":"ok {i}"}}"#)
            };
            if f.matches_line(&line) {
                hits += 1;
            }
        }
        assert_eq!(hits, 1000);
    }

    #[test]
    fn a_quote_closes_only_at_the_end_of_a_token() {
        let f = parse_filter("msg~'it's broken' level=error").unwrap();
        assert_eq!(f.clauses.len(), 2);
        assert_eq!(f.clauses[0].op, Op::Contains("it's broken".into()));
        let g = parse_filter(r#"msg="a b""#).unwrap();
        assert_eq!(g.clauses[0].op, Op::Eq("a b".into()));
    }

    #[test]
    fn eq_matches_an_array_when_any_element_equals_and_ne_is_its_opposite() {
        let v: Value = serde_json::from_str(r#"{"tags":["db","Slow"],"n":[1,2]}"#).unwrap();
        assert!(parse_filter("tags=slow").unwrap().matches_value(&v));
        assert!(parse_filter("n=2").unwrap().matches_value(&v));
        assert!(!parse_filter("tags=web").unwrap().matches_value(&v));
        assert!(parse_filter("tags!=web").unwrap().matches_value(&v));
        assert!(!parse_filter("tags!=db").unwrap().matches_value(&v));
    }

    #[test]
    fn a_json_looking_line_that_does_not_parse_never_matches_a_field_filter() {
        let f = parse_filter(".req_id").unwrap();
        let re = compile_plain_fallback(".req_id");
        let ok = r#"{"req_id":null}"#;
        let cut = r#"{"msg":"x","req_id":"abc","more":"yyyy…"#;
        let big = format!(r#"{{"req_id":"{}"}}"#, "a".repeat(MAX_JSON_LINE_BYTES));
        for raw in [ok, cut, big.as_str(), "  \u{FEFF}{broken"] {
            let parsed = parse_line(raw);
            assert!(
                !f.matches_or_fallback(raw, parsed.as_ref(), re.as_ref()),
                "{raw:.40}"
            );
        }
        // a plain line still uses the fallback
        assert!(f.matches_or_fallback("plain req_id here", None, re.as_ref()));
    }

    #[test]
    fn summary_says_how_many_keys_the_cap_left_out() {
        let mut o = String::from(r#"{"msg":"m""#);
        for i in 0..12 {
            o.push_str(&format!(r#","k{i:02}":{i}"#));
        }
        o.push('}');
        let j = parse_line(&o).unwrap();
        assert_eq!(j.extras.len(), 8);
        assert_eq!(j.extras_omitted, 4);
        assert!(summary_plain(&j).ends_with(" …+4"));
        let text: String = summary_spans(&j, Style::default())
            .spans
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(text.ends_with(" …+4"), "{text}");
        let few = parse_line(r#"{"msg":"m","a":1}"#).unwrap();
        assert_eq!(few.extras_omitted, 0);
        assert!(!summary_plain(&few).contains('…'));
    }

    #[test]
    fn mostly_plain_counts_lines_that_do_not_start_with_a_brace() {
        assert!(mostly_plain(["a=1", "b=2", r#"{"a":1}"#, ""]));
        assert!(!mostly_plain([r#"{"a":1}"#, "x", "{broken"]));
        assert!(!mostly_plain(["", "  "]));
    }

    #[test]
    fn a_short_plain_line_that_starts_with_a_brace_still_uses_the_text_fallback() {
        let f = parse_filter(".req").unwrap();
        let re = compile_plain_fallback(".req");
        assert!(f.matches_or_fallback("{req} failed", None, re.as_ref()));
        // cut (marker) or over the limit: never
        assert!(!f.matches_or_fallback("{\"req\":\"a…", None, re.as_ref()));
        assert!(!is_cut_json("{req} failed"));
        assert!(is_cut_json("{\"a\":1…"));
        assert!(is_cut_json(&format!(
            "{{{}",
            "a".repeat(MAX_JSON_LINE_BYTES)
        )));
        assert!(!is_cut_json("plain…"));
    }
}
