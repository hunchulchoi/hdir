//! Pure Tab-completion for the file panel filter (`Ctrl+F` / `\ f`) and
//! pattern selection (`+` / `-`) (`HDIR-472`).
//!
//! Operates strictly on in-memory panel entries (no disk I/O), caps kept
//! candidates for 100,000-entry panels, escapes completed names so
//! [`crate::pattern::Rule::parse`] always reads them back as matching that
//! entry, and strips unsafe control/BiDi characters from displayed text.

use std::collections::{BTreeSet, HashSet};

use unicode_normalization::UnicodeNormalization;
use unicode_width::UnicodeWidthStr;

use crate::pattern::{self, fold_text};
use crate::search_view::{clean, is_unsafe};

/// Maximum number of candidates kept per completion session (same cap as
/// [`crate::complete::KEPT`]).
pub const MAX_CANDIDATES: usize = crate::complete::KEPT;

/// Zero-copy view of one in-memory panel entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryRef<'a> {
    pub name: &'a str,
    pub is_dir: bool,
}

/// What kind of token the cursor sits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetKind {
    /// Start of a term or right after a condition: both keywords and entry names.
    KeywordOrName {
        typed: String,
        after_bare_size: bool,
    },
    /// Multi-word name run (e.g. `my fi`): entry names only, from run start.
    NameRun {
        typed: String,
        after_bare_size: bool,
    },
    /// Inside `ext:...` (possibly after a comma, e.g. `ext:rs,t`).
    Ext {
        prefix_before_comma: String,
        typed: String,
    },
    /// Inside `kind:...`.
    Kind { typed: String },
    /// Inside `newer:...` or `older:...`.
    When { key: &'static str, typed: String },
    /// Inside `>..`, `>=..`, `<..`, `<=..`, `=..`.
    Size { op: String, typed: String },
}

/// Kind constraint already present in the current `;`-term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKind {
    Dir,
    File,
}

/// Slice of the input line (in char indices) that a completion replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub start: usize,
    pub end: usize,
    pub kind: TargetKind,
    pub term_kind: Option<TermKind>,
}

/// One completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterCand {
    /// Cleaned label safe to draw on screen.
    pub display: String,
    /// Exact text to splice into `[target.start..target.end]`.
    pub insert: String,
    pub is_dir: bool,
}

/// Result of matching a target against in-memory panel entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterMatches {
    pub items: Vec<FilterCand>,
    /// Total matches before capping at [`MAX_CANDIDATES`].
    pub total: usize,
    /// `false` when duplicates past [`MAX_CANDIDATES`] were not exhaustively
    /// counted (UI shows `500+` rather than an approximate exact number).
    pub exact_total: bool,
    /// Longest common prefix of `insert` across all matched items.
    pub common: String,
}

const KEYWORDS: [&str; 7] = [
    "ext:",
    "kind:dir",
    "kind:file",
    "newer:",
    "older:",
    ">",
    "<",
];

const WHEN_PRESETS: [&str; 5] = ["1h", "1d", "7d", "30d", "90d"];
const SIZE_PRESETS: [&str; 6] = ["1K", "100K", "1M", "10M", "100M", "1G"];

fn char_to_byte(s: &str, ch: usize) -> usize {
    s.char_indices().nth(ch).map_or(s.len(), |(i, _)| i)
}

fn byte_to_char(s: &str, byte: usize) -> usize {
    s[..byte].chars().count()
}

/// Locate the completion target around `cursor` (char index) in `input`.
/// When `select_mode` is true and the whole input is the initial `"*"` with
/// cursor at the end, the target replaces `"*"` with an empty `KeywordOrName`.
pub fn target_at(input: &str, cursor: usize, select_mode: bool) -> Target {
    let char_len = input.chars().count();
    let cursor = cursor.min(char_len);
    if select_mode && input == "*" && cursor == 1 {
        return Target {
            start: 0,
            end: 1,
            kind: TargetKind::KeywordOrName {
                typed: String::new(),
                after_bare_size: false,
            },
            term_kind: None,
        };
    }

    let cursor_byte = char_to_byte(input, cursor);
    let term_start = input[..cursor_byte]
        .rfind(';')
        .map_or(0, |i| i + ';'.len_utf8());
    let term_end = input[cursor_byte..]
        .find(';')
        .map_or(input.len(), |i| cursor_byte + i);

    let before = &input[term_start..cursor_byte];

    // Scan completed words strictly before the word (if any) touching cursor_byte.
    let mut words: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0;
    while let Some(rel_s) = before[pos..].find(|c: char| !c.is_whitespace()) {
        let ws = pos + rel_s;
        let rel_e = before[ws..]
            .find(char::is_whitespace)
            .unwrap_or(before.len() - ws);
        let we = ws + rel_e;
        words.push((term_start + ws, term_start + we));
        pos = we;
    }

    let touching_word = words.last().copied().filter(|&(_, we)| we == cursor_byte);
    let completed = if touching_word.is_some() {
        &words[..words.len() - 1]
    } else {
        &words[..]
    };

    // Scan the whole `;`-term (`term_start..term_end`) to detect any `kind:`
    // constraint outside the word under the cursor, and whether the final name
    // word of the whole term ends with `/`.
    let mut explicit_term_kind: Option<TermKind> = None;
    let mut last_name_word_ends_slash = false;
    {
        let term = &input[term_start..term_end];
        let mut tpos = 0;
        let mut bare = false;
        while let Some(rel_s) = term[tpos..].find(|c: char| !c.is_whitespace()) {
            let ws = term_start + tpos + rel_s;
            let rel_e = term[tpos + rel_s..]
                .find(char::is_whitespace)
                .unwrap_or(term.len() - (tpos + rel_s));
            let we = ws + rel_e;
            tpos = we - term_start;

            let w = &input[ws..we];
            let prev_bare = bare;
            bare = false;
            let escaped = w.strip_prefix('\\').is_some_and(|esc| {
                esc.starts_with('\\')
                    || pattern::is_condition_word(esc)
                    || (prev_bare && pattern::size_unit(esc).is_some())
            });
            let under_cursor = ws <= cursor_byte && cursor_byte <= we;
            if !escaped && pattern::is_condition_word(w) {
                if !under_cursor {
                    if w.eq_ignore_ascii_case("kind:dir") {
                        explicit_term_kind = Some(TermKind::Dir);
                    } else if w.eq_ignore_ascii_case("kind:file") {
                        explicit_term_kind = Some(TermKind::File);
                    }
                }
                bare = pattern::is_bare_size_word(w);
            } else {
                last_name_word_ends_slash = !under_cursor && w.ends_with('/');
            }
        }
    }

    // Replay Rule::parse_term's condition/name classification on completed words
    // to find where the current contiguous name run (if any) started and
    // whether the previous word was a bare size condition.
    let mut after_bare_size = false;
    let mut name_run_start: Option<usize> = None;
    let mut name_run_after_bare_size = false;

    for &(ws, we) in completed {
        let w = &input[ws..we];
        let prev_bare = after_bare_size;
        after_bare_size = false;

        let escaped = w.strip_prefix('\\').is_some_and(|esc| {
            esc.starts_with('\\')
                || pattern::is_condition_word(esc)
                || (prev_bare && pattern::size_unit(esc).is_some())
        });
        if !escaped && pattern::is_condition_word(w) {
            after_bare_size = pattern::is_bare_size_word(w);
            name_run_start = None;
        } else if name_run_start.is_none() {
            name_run_start = Some(ws);
            name_run_after_bare_size = prev_bare;
        }
    }

    let term_kind = explicit_term_kind;

    // Cursor is after whitespace (or at start of term): no word is touching cursor.
    let Some((w_start, _)) = touching_word else {
        if let Some(ns) = name_run_start {
            return Target {
                start: byte_to_char(input, ns),
                end: cursor,
                kind: TargetKind::NameRun {
                    typed: input[ns..cursor_byte].to_string(),
                    after_bare_size: name_run_after_bare_size,
                },
                term_kind,
            };
        }
        return Target {
            start: cursor,
            end: cursor,
            kind: TargetKind::KeywordOrName {
                typed: String::new(),
                after_bare_size,
            },
            term_kind,
        };
    };

    // Replace only up to the cursor, keeping any text after the cursor
    // (matching the `:` command line in `complete.rs`).
    let word_typed = &input[w_start..cursor_byte];
    let lower = word_typed.to_ascii_lowercase();

    // Check condition prefixes when not backslash-escaped.
    if !word_typed.starts_with('\\') {
        if lower.starts_with("ext:") {
            let after_key = &word_typed[4..];
            let (prefix_before_comma, typed) = match after_key.rfind(',') {
                Some(i) => (
                    format!("{}{}", &word_typed[..4], &after_key[..=i]),
                    after_key[i + 1..].to_string(),
                ),
                None => (word_typed[..4].to_string(), after_key.to_string()),
            };
            return Target {
                start: byte_to_char(input, w_start),
                end: cursor,
                kind: TargetKind::Ext {
                    prefix_before_comma,
                    typed,
                },
                term_kind,
            };
        }
        if lower.starts_with("kind:") {
            let kind_constraint = term_kind.or(last_name_word_ends_slash.then_some(TermKind::Dir));
            return Target {
                start: byte_to_char(input, w_start),
                end: cursor,
                kind: TargetKind::Kind {
                    typed: word_typed[5..].to_string(),
                },
                term_kind: kind_constraint,
            };
        }
        if lower.starts_with("newer:") {
            return Target {
                start: byte_to_char(input, w_start),
                end: cursor,
                kind: TargetKind::When {
                    key: "newer:",
                    typed: word_typed[6..].to_string(),
                },
                term_kind,
            };
        }
        if lower.starts_with("older:") {
            return Target {
                start: byte_to_char(input, w_start),
                end: cursor,
                kind: TargetKind::When {
                    key: "older:",
                    typed: word_typed[6..].to_string(),
                },
                term_kind,
            };
        }
        if let Some(op) = [">=", "<=", ">", "<", "="]
            .into_iter()
            .find(|p| word_typed.starts_with(p))
        {
            return Target {
                start: byte_to_char(input, w_start),
                end: cursor,
                kind: TargetKind::Size {
                    op: op.to_string(),
                    typed: word_typed[op.len()..].to_string(),
                },
                term_kind,
            };
        }
    }

    // Multi-word name run: replace from the beginning of the name run!
    if let Some(ns) = name_run_start {
        return Target {
            start: byte_to_char(input, ns),
            end: cursor,
            kind: TargetKind::NameRun {
                typed: input[ns..cursor_byte].to_string(),
                after_bare_size: name_run_after_bare_size,
            },
            term_kind,
        };
    }

    Target {
        start: byte_to_char(input, w_start),
        end: cursor,
        kind: TargetKind::KeywordOrName {
            typed: word_typed.to_string(),
            after_bare_size,
        },
        term_kind,
    }
}

/// Escape an entry name so `Rule::parse` parses it cleanly and matches that
/// entry. Returns `None` if the name contains unsafe control/BiDi characters
/// or consists solely of whitespace.
pub fn escape_name_for_rule(name: &str, is_dir: bool, after_bare_size: bool) -> Option<String> {
    if name.chars().any(is_unsafe) {
        return None;
    }
    let nfc: String = name.nfc().collect();
    let no_semi = nfc.replace(';', "?");
    let trimmed = no_semi.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lead_ws = no_semi.starts_with(char::is_whitespace);
    let trail_ws = no_semi.ends_with(char::is_whitespace);

    let mut out = String::with_capacity(trimmed.len() + 4);
    let mut rest = trimmed;
    let mut first_word = true;
    while !rest.is_empty() {
        let ws_end = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        if ws_end > 0 {
            out.push_str(&rest[..ws_end]);
            rest = &rest[ws_end..];
        }
        if rest.is_empty() {
            break;
        }
        let w_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..w_end];
        rest = &rest[w_end..];

        let needs_escape = word.starts_with('\\')
            || pattern::is_condition_word(word)
            || (first_word && after_bare_size && pattern::size_unit(word).is_some());
        if needs_escape {
            out.push('\\');
        }
        out.push_str(word);
        first_word = false;
    }

    // If a name has leading/trailing spaces AND contains glob chars (* or ?),
    // Rule::parse treats it as a whole-name glob; wrap the trimmed edges with `*`
    // so it still matches the entry with leading/trailing spaces.
    if (lead_ws || trail_ws) && out.contains(['*', '?']) {
        if lead_ws && !out.starts_with('*') {
            out.insert(0, '*');
        }
        if trail_ws && !out.ends_with('*') {
            out.push('*');
        }
    }

    if is_dir && !out.ends_with('/') {
        out.push('/');
    }
    Some(out)
}

fn update_common(common: &mut Option<String>, candidate: &str) {
    match common {
        None => *common = Some(candidate.to_string()),
        Some(prefix) => {
            if prefix.is_empty() {
                return;
            }
            let keep = prefix
                .chars()
                .zip(candidate.chars())
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a.len_utf8())
                .sum();
            prefix.truncate(keep);
        }
    }
}

fn update_common_dir(common: &mut Option<String>, name: &str) {
    match common {
        None => {
            let mut s = String::with_capacity(name.len() + 1);
            s.push_str(name);
            if !s.ends_with('/') {
                s.push('/');
            }
            *common = Some(s);
        }
        Some(prefix) => {
            if prefix.is_empty() {
                return;
            }
            let extra = if name.ends_with('/') { None } else { Some('/') };
            let keep = prefix
                .chars()
                .zip(name.chars().chain(extra))
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a.len_utf8())
                .sum();
            prefix.truncate(keep);
        }
    }
}

fn is_unsafe_fast(s: &str) -> bool {
    if s.is_ascii() {
        s.bytes().any(|b| b < 0x20 || b == 0x7f)
    } else {
        s.chars().any(is_unsafe)
    }
}

/// True when `name` is plain ASCII that needs no escaping or NFC normalization
/// for `Rule::parse` (so `escape_name_for_rule` would return `name` / `name/`
/// verbatim without allocating).
fn is_simple_ascii_name(name: &str, after_bare_size: bool) -> bool {
    if name.is_empty() || !name.is_ascii() {
        return false;
    }
    if name.bytes().any(|b| {
        b < 0x20
            || b == 0x7f
            || b.is_ascii_whitespace()
            || matches!(b, b';' | b'\\' | b'=' | b'<' | b'>' | b':')
    }) {
        return false;
    }
    !(after_bare_size && pattern::size_unit(name).is_some())
}

fn cmp_ascii_entries(a: &EntryRef<'_>, b: &EntryRef<'_>) -> std::cmp::Ordering {
    a.name
        .bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.name.bytes().map(|c| c.to_ascii_lowercase()))
        .then_with(|| a.name.cmp(b.name))
        .then_with(|| a.is_dir.cmp(&b.is_dir))
}

fn display_for_entry(entry: EntryRef<'_>, insert: &str) -> String {
    if insert.contains(['*', '?']) {
        clean(insert)
    } else if entry.name.is_ascii() {
        if entry.is_dir && !entry.name.ends_with('/') {
            format!("{}/", entry.name)
        } else {
            entry.name.to_string()
        }
    } else {
        let mut display = clean(&entry.name.nfc().collect::<String>());
        if entry.is_dir && !display.ends_with('/') {
            display.push('/');
        }
        display
    }
}

fn finish_matches(items: Vec<FilterCand>, total: usize, common: Option<String>) -> FilterMatches {
    FilterMatches {
        items,
        total,
        exact_total: true,
        common: common.unwrap_or_default(),
    }
}

/// Compute completion target and capped candidates from in-memory entries.
pub fn complete(
    input: &str,
    cursor: usize,
    entries: &[EntryRef<'_>],
    select_mode: bool,
) -> (Target, FilterMatches) {
    let target = target_at(input, cursor, select_mode);
    let matches = match &target.kind {
        TargetKind::Ext {
            prefix_before_comma,
            typed,
        } => complete_ext(prefix_before_comma, typed, entries),
        TargetKind::Kind { typed } => complete_kind(typed, target.term_kind),
        TargetKind::When { key, typed } => complete_when(key, typed),
        TargetKind::Size { op, typed } => complete_size(op, typed),
        TargetKind::KeywordOrName {
            typed,
            after_bare_size,
        } => complete_keywords_and_names(typed, *after_bare_size, target.term_kind, entries, true),
        TargetKind::NameRun {
            typed,
            after_bare_size,
        } => complete_keywords_and_names(typed, *after_bare_size, target.term_kind, entries, false),
    };
    (target, matches)
}

fn is_valid_ext(ext: &str) -> bool {
    !ext.is_empty()
        && !ext
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ';' | ','))
}

fn complete_ext(prefix_before_comma: &str, typed: &str, entries: &[EntryRef<'_>]) -> FilterMatches {
    let already: HashSet<String> = prefix_before_comma
        .get(4..)
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| fold_text(s.strip_prefix('.').unwrap_or(s)))
        .collect();
    let raw_typed = typed.strip_prefix('.').unwrap_or(typed);
    let folded = fold_text(raw_typed);
    let ascii_typed = raw_typed.is_ascii();

    let mut exts = BTreeSet::new();
    let mut ascii_seen: HashSet<&str> = HashSet::new();
    for entry in entries {
        if entry.is_dir || is_unsafe_fast(entry.name) {
            continue;
        }
        if entry.name.is_ascii() {
            let Some(i) = entry.name.rfind('.') else {
                continue;
            };
            if i == 0 {
                continue;
            }
            let raw = &entry.name[i + 1..];
            if raw.is_empty()
                || raw
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || matches!(b, b';' | b','))
            {
                continue;
            }
            if !ascii_typed {
                continue;
            }
            if raw.len() < raw_typed.len()
                || !raw.as_bytes()[..raw_typed.len()].eq_ignore_ascii_case(raw_typed.as_bytes())
            {
                continue;
            }
            if !ascii_seen.insert(raw) {
                continue;
            }
            let lower = raw.to_ascii_lowercase();
            if !already.contains(&lower) {
                exts.insert(lower);
            }
        } else if let Some(ext) = pattern::extension(entry.name)
            && is_valid_ext(&ext)
            && !already.contains(&ext)
            && ext.starts_with(&folded)
        {
            exts.insert(ext);
        }
    }

    let mut items = Vec::new();
    let mut total = 0usize;
    let mut common = None;
    for ext in exts {
        let insert = format!("{prefix_before_comma}{ext}");
        total += 1;
        update_common(&mut common, &insert);
        if items.len() < MAX_CANDIDATES {
            items.push(FilterCand {
                display: format!(".{ext}"),
                insert,
                is_dir: false,
            });
        }
    }
    finish_matches(items, total, common)
}

fn complete_kind(typed: &str, term_kind: Option<TermKind>) -> FilterMatches {
    let folded = fold_text(typed);
    let mut items = Vec::new();
    let mut total = 0usize;
    let mut common = None;
    for (val, kind) in [("dir", TermKind::Dir), ("file", TermKind::File)] {
        if term_kind.is_some_and(|tk| tk != kind) {
            continue;
        }
        if val.starts_with(&folded) {
            let insert = format!("kind:{val}");
            total += 1;
            update_common(&mut common, &insert);
            items.push(FilterCand {
                display: insert.clone(),
                insert,
                is_dir: val == "dir",
            });
        }
    }
    finish_matches(items, total, common)
}

fn complete_when(key: &'static str, typed: &str) -> FilterMatches {
    let folded = fold_text(typed);
    let mut items = Vec::new();
    let mut total = 0usize;
    let mut common = None;
    for preset in WHEN_PRESETS {
        if preset.to_ascii_lowercase().starts_with(&folded) {
            let insert = format!("{key}{preset}");
            total += 1;
            update_common(&mut common, &insert);
            items.push(FilterCand {
                display: insert.clone(),
                insert,
                is_dir: false,
            });
        }
    }
    finish_matches(items, total, common)
}

fn complete_size(op: &str, typed: &str) -> FilterMatches {
    let folded = fold_text(typed);
    let mut items = Vec::new();
    let mut total = 0usize;
    let mut common = None;
    for preset in SIZE_PRESETS {
        if preset.to_ascii_lowercase().starts_with(&folded) {
            let insert = format!("{op}{preset}");
            total += 1;
            update_common(&mut common, &insert);
            items.push(FilterCand {
                display: insert.clone(),
                insert,
                is_dir: false,
            });
        }
    }
    finish_matches(items, total, common)
}

fn complete_keywords_and_names(
    typed: &str,
    after_bare_size: bool,
    term_kind: Option<TermKind>,
    entries: &[EntryRef<'_>],
    include_keywords: bool,
) -> FilterMatches {
    let mut items = Vec::new();
    let mut total = 0usize;
    let mut common = None;
    let mut seen_inserts = HashSet::new();

    if include_keywords && !typed.starts_with('\\') {
        let lower = typed.to_ascii_lowercase();
        for &kw in &KEYWORDS {
            if (term_kind == Some(TermKind::File) && kw == "kind:dir")
                || (term_kind == Some(TermKind::Dir) && kw == "kind:file")
            {
                continue;
            }
            if kw.starts_with(&lower) && seen_inserts.insert(kw.to_string()) {
                total += 1;
                update_common(&mut common, kw);
                if items.len() < MAX_CANDIDATES {
                    items.push(FilterCand {
                        display: kw.to_string(),
                        insert: kw.to_string(),
                        is_dir: false,
                    });
                }
            }
        }
    }

    let unescaped_typed = typed.strip_prefix('\\').unwrap_or(typed);
    let folded_raw = fold_text(unescaped_typed);
    let folded_exact = fold_text(typed);
    let ascii_raw = unescaped_typed.is_ascii();
    let ascii_exact = typed.is_ascii();
    let mut common_done = common.as_deref() == Some("");

    let mut matched: Vec<usize> = Vec::new();
    let mut all_simple_ascii = true;

    for (idx, entry) in entries.iter().enumerate() {
        if (term_kind == Some(TermKind::File) && entry.is_dir)
            || (term_kind == Some(TermKind::Dir) && !entry.is_dir)
        {
            continue;
        }
        if is_unsafe_fast(entry.name) {
            continue;
        }
        if is_simple_ascii_name(entry.name, after_bare_size) {
            if !folded_raw.is_empty() {
                if !ascii_raw || !ascii_exact {
                    continue;
                }
                let raw_ok = if entry.name.len() >= unescaped_typed.len() {
                    entry.name.as_bytes()[..unescaped_typed.len()]
                        .eq_ignore_ascii_case(unescaped_typed.as_bytes())
                } else if entry.is_dir && unescaped_typed.len() == entry.name.len() + 1 {
                    unescaped_typed.ends_with('/')
                        && entry
                            .name
                            .as_bytes()
                            .eq_ignore_ascii_case(&unescaped_typed.as_bytes()[..entry.name.len()])
                } else {
                    false
                };
                if !raw_ok {
                    continue;
                }
            }
            if !common_done {
                if entry.is_dir {
                    update_common_dir(&mut common, entry.name);
                } else {
                    update_common(&mut common, entry.name);
                }
                if common.as_deref() == Some("") {
                    common_done = true;
                }
            }
            matched.push(idx);
            continue;
        }

        // Non-ASCII or special-character entry: full escape & match check.
        let Some(insert) = escape_name_for_rule(entry.name, entry.is_dir, after_bare_size) else {
            continue;
        };
        let ok = folded_raw.is_empty()
            || fold_text(entry.name).starts_with(&folded_raw)
            || fold_text(&insert).starts_with(&folded_exact);
        if !ok {
            continue;
        }
        if !common_done {
            update_common(&mut common, &insert);
            if common.as_deref() == Some("") {
                common_done = true;
            }
        }
        all_simple_ascii = false;
        matched.push(idx);
    }

    let room = MAX_CANDIDATES.saturating_sub(items.len());
    if all_simple_ascii {
        matched.sort_unstable_by(|&a, &b| cmp_ascii_entries(&entries[a], &entries[b]));
        matched.dedup_by(|a, b| {
            entries[*a].is_dir == entries[*b].is_dir && entries[*a].name == entries[*b].name
        });
        total += matched.len();
        for idx in matched.into_iter().take(room) {
            let entry = entries[idx];
            let insert = if entry.is_dir && !entry.name.ends_with('/') {
                format!("{}/", entry.name)
            } else {
                entry.name.to_string()
            };
            let display = insert.clone();
            items.push(FilterCand {
                display,
                insert,
                is_dir: entry.is_dir,
            });
        }
    } else {
        // Compute sort keys once (O(N) fold_text calls instead of O(N log N))
        // and build `FilterCand` only for the kept candidates.
        let mut keyed: Vec<(String, usize)> = matched
            .into_iter()
            .map(|idx| {
                let name = entries[idx].name;
                let key = if name.is_ascii() {
                    name.to_ascii_lowercase()
                } else {
                    fold_text(name)
                };
                (key, idx)
            })
            .collect();
        keyed.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| entries[a.1].name.cmp(entries[b.1].name))
                .then_with(|| entries[a.1].is_dir.cmp(&entries[b.1].is_dir))
        });
        keyed.dedup_by(|a, b| {
            entries[a.1].is_dir == entries[b.1].is_dir && entries[a.1].name == entries[b.1].name
        });
        if keyed.len() <= MAX_CANDIDATES * 4 {
            // Exact insert deduplication for small/medium folders.
            for (_, idx) in keyed {
                let entry = entries[idx];
                let Some(insert) = escape_name_for_rule(entry.name, entry.is_dir, after_bare_size)
                else {
                    continue;
                };
                if !seen_inserts.insert(insert.clone()) {
                    continue;
                }
                total += 1;
                if items.len() < MAX_CANDIDATES {
                    let display = display_for_entry(entry, &insert);
                    items.push(FilterCand {
                        display,
                        insert,
                        is_dir: entry.is_dir,
                    });
                }
            }
        } else {
            // More than 2,000 non-ASCII/special entries: keep up to
            // `MAX_CANDIDATES` unique inserts without claiming an exact total
            // for duplicates beyond the cap.
            let mut has_more = false;
            for (_, idx) in keyed {
                let entry = entries[idx];
                let Some(insert) = escape_name_for_rule(entry.name, entry.is_dir, after_bare_size)
                else {
                    continue;
                };
                if !seen_inserts.insert(insert.clone()) {
                    continue;
                }
                if items.len() < MAX_CANDIDATES {
                    total += 1;
                    let display = display_for_entry(entry, &insert);
                    items.push(FilterCand {
                        display,
                        insert,
                        is_dir: entry.is_dir,
                    });
                } else {
                    has_more = true;
                    break;
                }
            }
            return FilterMatches {
                items,
                total,
                exact_total: !has_more,
                common: common.unwrap_or_default(),
            };
        }
    }

    finish_matches(items, total, common)
}

/// Replace char range `[start..end]` in `input` with `insert` (plus optional
/// trailing space), returning `(new_value, new_cursor)`.
///
/// When the text immediately after `end` already begins with the suffix added
/// after the typed part (compared case-insensitively), that suffix is not
/// duplicated and the cursor moves past it (e.g. `ext‸:rs` -> `ext:‸rs`,
/// `kind:f‸ile` -> `kind:file‸`).
pub fn splice(
    input: &str,
    start: usize,
    end: usize,
    insert: &str,
    trailing_space: bool,
) -> (String, usize) {
    let start_b = char_to_byte(input, start);
    let end_b = char_to_byte(input, end).max(start_b);
    let typed = &input[start_b..end_b];
    let after = &input[end_b..];

    let mut dup_chars = 0usize;
    let rest_start = if typed.is_empty() {
        Some(0)
    } else if typed.is_ascii() && insert.is_ascii() {
        (insert.len() >= typed.len()
            && insert.as_bytes()[..typed.len()].eq_ignore_ascii_case(typed.as_bytes()))
        .then_some(typed.len())
    } else {
        let folded_typed = fold_text(typed);
        insert
            .char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .find(|&b| fold_text(&insert[..b]) == folded_typed)
    };
    if let Some(rs) = rest_start {
        let rest = &insert[rs..];
        if !rest.is_empty() {
            if rest.is_ascii() && after.len() >= rest.len() {
                if after.as_bytes()[..rest.len()].eq_ignore_ascii_case(rest.as_bytes()) {
                    dup_chars = rest.len();
                }
            } else {
                let rc = rest.chars().count();
                let cand_b = char_to_byte(after, rc);
                if after[..cand_b].chars().count() == rc
                    && fold_text(&after[..cand_b]) == fold_text(rest)
                {
                    dup_chars = rc;
                }
            }
        }
    }
    crate::complete::splice(input, start, end + dup_chars, insert, trailing_space)
}

/// Format a compact 1-line candidate bar for narrow terminals (where the info
/// column is not visible).
pub fn inline_hint(
    candidates: &[FilterCand],
    selected: Option<usize>,
    total: usize,
    exact_total: bool,
    width: usize,
) -> String {
    if candidates.is_empty() || width == 0 {
        return String::new();
    }
    let start_idx = selected.unwrap_or(0);
    let mut out = String::new();
    let mut shown = 0usize;
    for offset in 0..candidates.len() {
        let idx = (start_idx + offset) % candidates.len();
        let cand = &candidates[idx];
        let label = clean(&cand.display);
        let piece = if selected == Some(idx) {
            format!("[{label}]")
        } else {
            label
        };
        let sep = if out.is_empty() { "" } else { " " };
        let candidate_w = out.width() + sep.width() + piece.width();
        let remaining_after = total.saturating_sub(shown + 1);
        let suffix_reserve = if !exact_total || remaining_after > 0 {
            8
        } else {
            0
        };
        if shown > 0 && candidate_w + suffix_reserve > width {
            break;
        }
        out.push_str(sep);
        out.push_str(&piece);
        shown += 1;
    }
    let more = if !exact_total {
        Some(format!(" ({MAX_CANDIDATES}+)"))
    } else {
        let left_out = total.saturating_sub(shown);
        (left_out > 0).then(|| format!(" (+{left_out})"))
    };
    if let Some(more) = more
        && out.width() + more.width() <= width
    {
        out.push_str(&more);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::{Rule, Subject};
    use std::time::{Instant, SystemTime};

    fn e(name: &str, is_dir: bool) -> EntryRef<'_> {
        EntryRef { name, is_dir }
    }

    fn matches_entry(rule_text: &str, name: &str, is_dir: bool) -> (bool, bool) {
        let rule = Rule::parse(rule_text)
            .unwrap_or_else(|err| panic!("Rule::parse({rule_text:?}) failed: {err}"));
        let subj = Subject {
            name,
            is_dir,
            size: Some(100),
            mtime: Some(SystemTime::UNIX_EPOCH),
        };
        (
            rule.filters(&subj, SystemTime::UNIX_EPOCH),
            rule.selects(&subj, SystemTime::UNIX_EPOCH),
        )
    }

    #[test]
    fn target_at_keeps_multi_word_name_runs_and_handles_semicolon_and_middle_cursor() {
        let t = target_at("my fi", 5, false);
        assert_eq!((t.start, t.end), (0, 5));
        assert!(matches!(t.kind, TargetKind::NameRun { ref typed, .. } if typed == "my fi"));

        let t2 = target_at(">10M my fi", 10, false);
        assert_eq!((t2.start, t2.end), (5, 10));
        assert!(matches!(t2.kind, TargetKind::NameRun { ref typed, .. } if typed == "my fi"));

        let t3 = target_at("ext:rs; ki", 10, false);
        assert_eq!((t3.start, t3.end), (8, 10));
        assert!(matches!(t3.kind, TargetKind::KeywordOrName { ref typed, .. } if typed == "ki"));

        // Cursor in the middle of the line
        let t4 = target_at("ext:r; >10M", 5, false);
        assert_eq!((t4.start, t4.end), (0, 5));
        assert!(matches!(t4.kind, TargetKind::Ext { ref typed, .. } if typed == "r"));

        // `+`/`-` starts with `*` -> Tab right after opening replaces `*`
        let t5 = target_at("*", 1, true);
        assert_eq!((t5.start, t5.end), (0, 1));
        assert!(matches!(t5.kind, TargetKind::KeywordOrName { ref typed, .. } if typed.is_empty()));
    }

    #[test]
    fn property_every_offered_entry_parses_and_matches_itself() {
        let odd_names = [
            ("plain.txt", false),
            ("my file name.rs", false),
            (">x", false),
            ("kind:dir", false),
            ("newer:7d", false),
            ("M", false),
            ("a;b.txt", false),
            (r"\leading.txt", false),
            (" leading.txt", false),
            ("trailing.txt ", false),
            (" *glob*.txt ", false),
            ("what?.log", false),
            ("한글.txt", false),
            // NFD Hangul (ㅎㅏㄴ)
            ("\u{1112}\u{1161}\u{11AB}.txt", false),
            ("sub dir", true),
            ("ctrl\x07bad.txt", false),
            ("bidi\u{202E}bad.txt", false),
        ];
        let entries: Vec<EntryRef<'_>> = odd_names.iter().map(|&(n, d)| e(n, d)).collect();

        let (target, m) = complete("", 0, &entries, false);
        assert!(m.items.len() >= 10, "expected candidates: {:?}", m.items);
        for c in &m.items {
            assert!(!c.display.chars().any(is_unsafe), "unsafe display: {c:?}");
            assert!(!c.insert.chars().any(is_unsafe), "unsafe insert: {c:?}");
        }
        for &(name, is_dir) in &odd_names {
            if name.chars().any(is_unsafe) {
                assert!(escape_name_for_rule(name, is_dir, false).is_none());
                continue;
            }
            let esc = escape_name_for_rule(name, is_dir, false)
                .unwrap_or_else(|| panic!("expected escaped form for {name:?}"));
            let (line, _) = splice("", target.start, target.end, &esc, false);
            let (f_ok, s_ok) = matches_entry(&line, name, is_dir);
            assert!(
                f_ok && s_ok,
                "line {line:?} must match both filters ({f_ok}) and selects ({s_ok}) for ({name:?}, is_dir={is_dir})"
            );
            // Also after a bare size condition (`>10 `), e.g. `M` must be escaped as `\M`
            // (size conditions never match folders by Rule's design, so check parse for dirs
            // and both parse + match for files).
            let esc_after = escape_name_for_rule(name, is_dir, true).unwrap();
            let line_after = format!(">10 {esc_after}");
            if is_dir {
                assert!(
                    Rule::parse(&line_after).is_ok(),
                    "after bare size, {line_after:?} must still parse"
                );
            } else {
                let (fa_ok, sa_ok) = matches_entry(&line_after, name, is_dir);
                assert!(
                    fa_ok && sa_ok,
                    "after bare size, {line_after:?} must match filters ({fa_ok}) and selects ({sa_ok}) for ({name:?}, is_dir={is_dir})"
                );
            }
        }

        // Common beginning property: escaped common prefix (`\>a` for `>a1`, `>a2`;
        // trailing space `"my file "` for `"my file 1.txt"`, `"my file 2.txt"`)
        // parses cleanly AND still offers every original name on the next Tab.
        for (input, group) in [
            (r"\>", vec![e(">a1", false), e(">a2", false)]),
            (
                "my",
                vec![e("my file 1.txt", false), e("my file 2.txt", false)],
            ),
            ("a", vec![e("a;1.txt", false), e("a;2.txt", false)]),
        ] {
            let (t1, m1) = complete(input, input.chars().count(), &group, false);
            assert_eq!(m1.items.len(), group.len(), "{m1:?}");
            assert!(!m1.common.is_empty(), "{m1:?}");
            let (after_common, cur) = splice(input, t1.start, t1.end, &m1.common, false);
            assert!(
                Rule::parse(&after_common).is_ok(),
                "common prefix {after_common:?} must parse"
            );
            let (_, m2) = complete(&after_common, cur, &group, false);
            assert_eq!(
                m2.items.len(),
                m1.items.len(),
                "next Tab after common {after_common:?} must still offer every entry: {m2:?}"
            );
        }
    }

    #[test]
    fn ext_comma_kind_when_size_empty_and_cap_work() {
        let entries = [
            e("a.rs", false),
            e("b.toml", false),
            e("c.RS", false),
            e("d.md", false),
            e("folder", true),
        ];

        // ext:rs,t -> ext:rs,toml
        let (t, m) = complete("ext:rs,t", 8, &entries, false);
        assert_eq!((t.start, t.end), (0, 8));
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0].insert, "ext:rs,toml");

        // kind:d -> kind:dir
        let (_, m) = complete("kind:d", 6, &entries, false);
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0].insert, "kind:dir");

        // newer: -> 1h, 1d, 7d, 30d, 90d
        let (_, m) = complete("newer:", 6, &entries, false);
        assert!(m.items.iter().any(|c| c.insert == "newer:7d"));

        // >1 -> >1K, >1M, >1G
        let (_, m) = complete(">1", 2, &entries, false);
        assert!(m.items.iter().any(|c| c.insert == ">1M"));

        // Empty folder still offers keywords cleanly
        let (_, m) = complete("k", 1, &[], false);
        assert!(m.items.iter().any(|c| c.insert == "kind:dir"));

        // Cap at MAX_CANDIDATES (500) while reporting full total
        let many_names: Vec<String> = (0..650).map(|i| format!("file_{i:04}.txt")).collect();
        let many: Vec<EntryRef<'_>> = many_names.iter().map(|s| e(s, false)).collect();
        let (_, m) = complete("file_", 5, &many, false);
        assert_eq!(m.items.len(), MAX_CANDIDATES);
        assert_eq!(m.total, 650);
        assert_eq!(m.common, "file_0");

        // Inline hint fits narrow width and shows overflow count
        let hint = inline_hint(&m.items, Some(0), m.total, m.exact_total, 40);
        assert!(hint.contains("[file_0000.txt]"), "{hint}");
        assert!(hint.contains("(+"), "{hint}");
    }

    #[test]
    fn hundred_thousand_entries_complete_quickly_and_cap_results() {
        let names: Vec<String> = (0u32..100_000)
            .map(|i| {
                format!(
                    "item_{i:06}.{}",
                    if i.is_multiple_of(2) { "rs" } else { "log" }
                )
            })
            .collect();
        let entries: Vec<EntryRef<'_>> = names.iter().map(|s| e(s, false)).collect();
        let t0 = Instant::now();
        let (_, m_empty) = complete("", 0, &entries, false);
        let empty_ms = t0.elapsed().as_millis();
        assert_eq!(m_empty.items.len(), MAX_CANDIDATES);
        assert_eq!(m_empty.total, 100_000 + KEYWORDS.len());

        let t1 = Instant::now();
        let (_, m_star) = complete("*", 1, &entries, true);
        let star_ms = t1.elapsed().as_millis();
        assert_eq!(m_star.items.len(), MAX_CANDIDATES);
        assert_eq!(m_star.total, 100_000 + KEYWORDS.len());

        let t2 = Instant::now();
        let (_, m_one) = complete("i", 1, &entries, false);
        let one_ms = t2.elapsed().as_millis();
        assert_eq!(m_one.items.len(), MAX_CANDIDATES);
        assert_eq!(m_one.total, 100_000);
        assert_eq!(m_one.common, "item_0");

        let t3 = Instant::now();
        let (_, m_ext) = complete("ext:", 4, &entries, false);
        let ext_ms = t3.elapsed().as_millis();
        assert_eq!(m_ext.items.len(), 2);
        eprintln!(
            "100k filter_complete: empty={empty_ms}ms star={star_ms}ms one_letter={one_ms}ms ext={ext_ms}ms"
        );
    }

    #[test]
    fn ext_completion_skips_extensions_with_whitespace_semicolon_or_comma() {
        let entries = [
            e("report.final copy", false),
            e("a.b;c", false),
            e("a.;x", false),
            e("a.rs,toml", false),
            e("ok.rs", false),
        ];
        let (t, m) = complete("ext:", 4, &entries, false);
        assert_eq!(
            m.items.len(),
            1,
            "only valid ext:rs expected: {:?}",
            m.items
        );
        assert_eq!(m.items[0].insert, "ext:rs");
        for cand in &m.items {
            let (line, _) = splice("ext:", t.start, t.end, &cand.insert, false);
            let (f_ok, s_ok) = matches_entry(&line, "ok.rs", false);
            assert!(f_ok && s_ok, "ext candidate {line:?} must match ok.rs");
        }
    }

    #[test]
    fn target_at_keeps_text_after_cursor_for_ascii_and_hangul() {
        // Point 1: existing tail matching the rest of the completion is not duplicated
        let t = target_at("ext:rs", 3, false);
        assert_eq!((t.start, t.end), (0, 3));
        let (spliced, cur) = splice("ext:rs", t.start, t.end, "ext:", false);
        assert_eq!(spliced, "ext:rs");
        assert_eq!(cur, 4);

        let tk = target_at("kind:file", 6, false);
        assert_eq!((tk.start, tk.end), (0, 6));
        let (sk, ck) = splice("kind:file", tk.start, tk.end, "kind:file", false);
        assert_eq!(sk, "kind:file");
        assert_eq!(ck, 9);

        let (sk_ci, ck_ci) = splice("kind:fILE", 0, 6, "kind:file", false);
        assert_eq!(sk_ci, "kind:file");
        assert_eq!(ck_ci, 9);

        let (sf, cf) = splice("foo.txt", 0, 2, "foo.txt", false);
        assert_eq!(sf, "foo.txt");
        assert_eq!(cf, 7);

        // Non-matching tail is kept intact
        let (sn, cn) = splice("fobar", 0, 2, "foo.txt", false);
        assert_eq!(sn, "foo.txtbar");
        assert_eq!(cn, 7);

        let entries = [e("한글파일.txt", false)];
        let (th, mh) = complete("한글꼬리", 2, &entries, false);
        assert_eq!((th.start, th.end), (0, 2));
        assert_eq!(mh.items.len(), 1);
        let (out, cur) = splice("한글꼬리", th.start, th.end, &mh.items[0].insert, false);
        assert_eq!(out, "한글파일.txt꼬리");
        assert_eq!(cur, "한글파일.txt".chars().count());
    }

    #[test]
    fn wildcard_entries_display_their_inserted_pattern() {
        let entries = [
            e("a;b.txt", false),
            e("what?.log", false),
            e(" *glob*.txt ", false),
        ];
        let (_, m) = complete("", 0, &entries, false);
        let by_insert = |ins: &str| m.items.iter().find(|c| c.insert == ins);
        assert_eq!(by_insert("a?b.txt").unwrap().display, "a?b.txt");
        assert_eq!(by_insert("what?.log").unwrap().display, "what?.log");
        assert_eq!(by_insert("*glob*.txt*").unwrap().display, "*glob*.txt*");
    }

    #[test]
    fn kind_conflicts_are_omitted_from_candidates() {
        let entries = [e("docs", true), e("readme.md", false)];
        let (_, m1) = complete("kind:file ", 10, &entries, false);
        assert!(
            !m1.items.iter().any(|c| c.insert == "docs/"),
            "kind:file must not offer dirs: {:?}",
            m1.items
        );
        assert!(
            !m1.items.iter().any(|c| c.insert == "kind:dir"),
            "kind:file must not offer kind:dir: {:?}",
            m1.items
        );
        assert!(m1.items.iter().any(|c| c.insert == "readme.md"));

        let (_, m2) = complete("kind:dir kind:f", 15, &entries, false);
        assert!(
            m2.items.is_empty(),
            "kind:dir kind:f must not offer kind:file: {:?}",
            m2.items
        );

        // Point 2: kind:file AFTER the cursor still counts for the term
        let (_, m_after) = complete(" kind:file", 0, &entries, false);
        assert!(
            !m_after.items.iter().any(|c| c.insert == "docs/"),
            "kind:file after cursor must omit dirs: {:?}",
            m_after.items
        );
        assert!(
            !m_after.items.iter().any(|c| c.insert == "kind:dir"),
            "kind:file after cursor must omit kind:dir: {:?}",
            m_after.items
        );
        assert!(m_after.items.iter().any(|c| c.insert == "readme.md"));

        // Point 3: '/' in the middle of a name run does NOT exclude files
        let run_entries = [e("sub/ foo.txt", false), e("sub/ bar", true)];
        let (_, m_slash) = complete("sub/ fo", 7, &run_entries, false);
        assert!(
            m_slash.items.iter().any(|c| c.insert == "sub/ foo.txt"),
            "'/' in middle of name run must not omit files: {:?}",
            m_slash.items
        );
    }

    #[test]
    fn fast_and_slow_paths_agree_on_ascii_items_order_and_common_and_large_dups_are_honest() {
        // Point 4: fast path (ASCII-only) vs slow path (same ASCII + 1 Hangul)
        let ascii = [
            e("alpha_2.txt", false),
            e("Alpha_1.txt", false),
            e("alpha_dir", true),
            e("beta_1.rs", false),
            e("beta_2.rs", false),
        ];
        let mut mixed = ascii.to_vec();
        mixed.push(e("한글.txt", false));

        for (input, cur) in [("", 0), ("alpha", 5), ("beta", 4)] {
            let (ta, ma) = complete(input, cur, &ascii, false);
            let (tm, mm) = complete(input, cur, &mixed, false);
            assert_eq!((ta.start, ta.end), (tm.start, tm.end));
            let mm_ascii: Vec<FilterCand> = mm
                .items
                .iter()
                .filter(|c| c.insert != "한글.txt")
                .cloned()
                .collect();
            assert_eq!(ma.items, mm_ascii, "fast vs slow mismatch for {input:?}");
            assert_eq!(ma.common, mm.common, "common mismatch for {input:?}");
            if input == "beta" {
                assert_eq!(ma.common, "beta_");
                assert!(Rule::parse(&ma.common).is_ok());
            }
            for c in &ma.items {
                if !KEYWORDS.contains(&c.insert.as_str()) {
                    let entry = ascii
                        .iter()
                        .find(|e| {
                            let expected = if e.is_dir {
                                format!("{}/", e.name)
                            } else {
                                e.name.to_string()
                            };
                            expected == c.insert
                        })
                        .expect("offered item must come from entries");
                    let (f_ok, s_ok) = matches_entry(&c.insert, entry.name, entry.is_dir);
                    assert!(f_ok && s_ok, "{c:?} must match {entry:?}");
                }
            }
        }

        // Point 5: duplicates after the 500th in >2000 non-ASCII/special list
        // must not claim an inflated exact total.
        let mut big_names = Vec::new();
        for i in 0..2200 {
            big_names.push(format!("a;{i:04}.txt"));
            if i >= 600 {
                // Escapes to the exact same `a?{i:04}.txt` as `a;{i:04}.txt`!
                big_names.push(format!("a?{i:04}.txt"));
            }
        }
        let big: Vec<EntryRef<'_>> = big_names.iter().map(|s| e(s, false)).collect();
        let (_, mb) = complete("a?", 2, &big, false);
        assert_eq!(mb.items.len(), MAX_CANDIDATES);
        // Either exact unique count (2200) OR marked as capped (not claiming 3800)
        assert!(
            mb.total == 2200 || !mb.exact_total,
            "inflated total {} for 2200 unique items (exact={})",
            mb.total,
            mb.exact_total
        );
    }
}
