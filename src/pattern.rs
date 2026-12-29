//! File name patterns for the quick filter and `+` / `-` selection.
//!
//! A text holds one or more patterns separated by `;` (any may match). A
//! pattern with `*` or `?` is a glob over the whole name; any other pattern
//! is a part of the name. Case does not matter. A pattern ending in `/` is
//! about folders only (see [`Matcher::filters`] and [`Matcher::selects`]).
//! [`Rule`] adds size, time, extension and kind conditions to a pattern.

use std::time::SystemTime;

/// Names compare composed (NFC) and lowercase: a Finder name in NFD
/// matches typed Hangul, and `?` is one syllable, not one jamo.
fn fold(s: &str) -> Vec<char> {
    use unicode_normalization::UnicodeNormalization;
    if s.is_ascii() {
        // nothing to compose
        return s.to_ascii_lowercase().chars().collect();
    }
    s.nfc().collect::<String>().to_lowercase().chars().collect()
}

/// [`fold`] as a string, for a case-blind text search.
pub fn fold_text(s: &str) -> String {
    fold(s).into_iter().collect()
}

fn make_pat(body: &str, dirs: bool) -> Pat {
    Pat {
        chars: fold(body),
        glob: body.contains(['*', '?']),
        dirs,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pat {
    /// Lowercased, without the trailing `/`.
    chars: Vec<char>,
    glob: bool,
    dirs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matcher {
    pats: Vec<Pat>,
}

impl Matcher {
    pub fn new(text: &str) -> Matcher {
        let pats = text
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (body, dirs) = match p.strip_suffix('/') {
                    Some(b) => (b, true),
                    None => (p, false),
                };
                make_pat(body, dirs)
            })
            .collect();
        Matcher { pats }
    }

    /// No pattern at all (empty text).
    pub fn is_empty(&self) -> bool {
        self.pats.is_empty()
    }

    /// The patterns as globs over a whole name with `*` as the only
    /// wildcard, lowercased: they match all that this matches, and more.
    pub fn globs(&self) -> Vec<String> {
        let glob = |p: &Pat| {
            let ends = (!p.glob).then_some('*');
            // (`İ` lowercased is an `i` and a dot: two characters for one)
            let any = |c| matches!(c, '?' | '\u{307}');
            let body = p.chars.iter().map(|&c| if any(c) { '*' } else { c });
            let mut out = String::new();
            for c in ends.into_iter().chain(body).chain(ends) {
                if c != '*' || !out.ends_with('*') {
                    out.push(c);
                }
            }
            out
        };
        self.pats.iter().map(glob).collect()
    }

    fn name_matches(p: &Pat, name: &[char]) -> bool {
        if p.glob {
            glob(&p.chars, name)
        } else {
            p.chars.is_empty() || name.windows(p.chars.len()).any(|w| w == p.chars)
        }
    }

    fn any(&self, name: &str, is_dir: bool, strict_files: bool) -> bool {
        let name = fold(name);
        self.pats.iter().any(|p| {
            let kind_ok = if p.dirs {
                is_dir
            } else {
                !strict_files || !is_dir
            };
            kind_ok && Self::name_matches(p, &name)
        })
    }

    /// The filter: a name pattern matches files and folders alike; one
    /// ending in `/` only folders. An empty matcher matches everything.
    pub fn filters(&self, name: &str, is_dir: bool) -> bool {
        self.is_empty() || self.any(name, is_dir, false)
    }

    /// Selection: a name pattern matches files only; one ending in `/`
    /// matches folders only. An empty matcher matches nothing.
    pub fn selects(&self, name: &str, is_dir: bool) -> bool {
        self.any(name, is_dir, true)
    }
}

/// What a rule looks at: one listing entry. `size` is `None` where the
/// listing does not tell (and for folders), `mtime` likewise.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    pub name: &'a str,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub mtime: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
}

/// A point in time a `newer:` / `older:` condition compares with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    /// This long before "now".
    Ago(u64),
    /// Unix seconds (a local midnight).
    At(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Cond {
    Size(Cmp, u64),
    /// Modified at or after.
    Newer(When),
    /// Modified before.
    Older(When),
    /// Folded extensions, any of.
    Ext(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Files for a selection, anything for the filter.
    Default,
    Dir,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    pat: Pat,
    kind: Kind,
    conds: Vec<Cond>,
}

/// A selection / filter rule: `;`-separated terms (any may match), each a
/// name pattern plus space-separated conditions (all must hold). See
/// [`Rule::parse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    terms: Vec<Term>,
}

/// The folded extension of a name: after its last dot, but not for a dot
/// name (`.gitignore`) or a trailing dot (`a.`).
pub fn extension(name: &str) -> Option<String> {
    let i = name.rfind('.')?;
    let ext = &name[i + 1..];
    (i > 0 && !ext.is_empty()).then(|| fold_text(ext))
}

fn unit_secs(c: char) -> Option<u64> {
    match c.to_ascii_lowercase() {
        'm' => Some(60),
        'h' => Some(3600),
        'd' => Some(86_400),
        'w' => Some(604_800),
        _ => None,
    }
}

fn kind_conflict() -> String {
    crate::tr!(
        "종류 조건이 서로 맞지 않음 (폴더와 파일)",
        "Conflicting kinds (folders and files)"
    )
}

fn bad(word: &str) -> String {
    crate::tr!("조건을 알 수 없음: {word}", "Unknown condition: {word}")
}

/// `>10M`, `<=500`, `=0`: the comparison, then a size (binary K/M/G/T).
/// A decimal size (`1.5`) is rounded to the whole bytes the comparison
/// means (`>1.5` is more than 1, `>=1.5` at least 2); `=` needs a whole
/// number of bytes.
fn parse_size_cond(word: &str) -> Result<Cond, String> {
    let (cmp, rest) = if let Some(r) = word.strip_prefix(">=") {
        (Cmp::Ge, r)
    } else if let Some(r) = word.strip_prefix("<=") {
        (Cmp::Le, r)
    } else if let Some(r) = word.strip_prefix('>') {
        (Cmp::Gt, r)
    } else if let Some(r) = word.strip_prefix('<') {
        (Cmp::Lt, r)
    } else if let Some(r) = word.strip_prefix('=') {
        (Cmp::Eq, r)
    } else {
        return Err(bad(word));
    };
    let (floor, ceil) = parse_size(rest).ok_or_else(|| bad(word))?;
    let n = match cmp {
        Cmp::Gt | Cmp::Le => floor,
        Cmp::Ge | Cmp::Lt => ceil,
        Cmp::Eq if floor == ceil => floor,
        Cmp::Eq => return Err(bad(word)),
    };
    Ok(Cond::Size(cmp, n))
}

/// A size in bytes, rounded down and up (equal for a whole number).
fn parse_size(s: &str) -> Option<(u64, u64)> {
    let digits_end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(digits_end);
    let mult = size_unit(unit)?;
    if num.is_empty() {
        return None;
    }
    if num.contains('.') {
        let (int, frac) = num.split_once('.')?;
        if int.is_empty() || frac.is_empty() || frac.contains('.') {
            return None;
        }
        let v = num.parse::<f64>().ok()? * mult as f64;
        (v.is_finite() && v < u64::MAX as f64).then(|| (v.floor() as u64, v.ceil() as u64))
    } else {
        let n = num.parse::<u64>().ok()?.checked_mul(mult)?;
        Some((n, n))
    }
}

/// The multiplier of a size unit (`k`, `MB`, `GiB`, none = bytes).
pub(crate) fn size_unit(unit: &str) -> Option<u64> {
    Some(match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    })
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `7d`, `2h` (relative) or `2024-01-31` (that day's local midnight).
fn parse_when(s: &str) -> Option<When> {
    if let Some(unit) = s.chars().last().and_then(unit_secs) {
        let n: u64 = s[..s.len() - 1].parse().ok()?;
        return n.checked_mul(unit).map(When::Ago);
    }
    let mut it = s.split('-');
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some()
        || y.len() != 4
        || m.len() != 2
        || d.len() != 2
        || ![y, m, d]
            .iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some(When::At(crate::clock::wall_to_unix(
        crate::clock::civil_to_unix(y, m, d, 0, 0, 0),
    )))
}

/// A condition word: a test on the entry, or a kind.
enum Word {
    Cond(Cond),
    Kind(Kind),
}

/// What the word is, when it is a condition (`Err` when it looks like one
/// but is not valid); `None` for a plain name word.
fn condition(word: &str) -> Option<Result<Word, String>> {
    let lower = word.to_ascii_lowercase();
    if word.starts_with(['>', '<', '=']) {
        return Some(parse_size_cond(word).map(Word::Cond));
    }
    match lower.as_str() {
        "kind:dir" => return Some(Ok(Word::Kind(Kind::Dir))),
        "kind:file" => return Some(Ok(Word::Kind(Kind::File))),
        _ => {}
    }
    if lower.starts_with("kind:") {
        return Some(Err(bad(word)));
    }
    let (key, rest) = word.split_at(word.find(':').map_or(0, |i| i + 1));
    match key.to_ascii_lowercase().as_str() {
        "newer:" => Some(
            parse_when(rest)
                .map(|w| Word::Cond(Cond::Newer(w)))
                .ok_or_else(|| bad(word)),
        ),
        "older:" => Some(
            parse_when(rest)
                .map(|w| Word::Cond(Cond::Older(w)))
                .ok_or_else(|| bad(word)),
        ),
        "ext:" => {
            let list: Vec<String> = rest
                .split(',')
                .map(|e| fold_text(e.strip_prefix('.').unwrap_or(e)))
                .collect();
            if list.iter().any(String::is_empty) {
                return Some(Err(bad(word)));
            }
            Some(Ok(Word::Cond(Cond::Ext(list))))
        }
        _ => None,
    }
}

pub(crate) fn is_condition_word(word: &str) -> bool {
    condition(word).is_some()
}

pub(crate) fn is_bare_size_word(word: &str) -> bool {
    parse_size_cond(word).is_ok() && word.ends_with(|c: char| c.is_ascii_digit() || c == '.')
}

impl Rule {
    /// Parse `text`: terms separated by `;` (ORed). A term is a name pattern
    /// (as for [`Matcher`]) and, separated by spaces, conditions that must
    /// all hold:
    ///
    /// - `>10M` `>=1K` `<500` `<=2G` `=0`: size (binary K M G T, any case);
    ///   folders never match
    /// - `newer:7d` `older:2h` (units m h d w) or `newer:2024-01-31` (local
    ///   midnight): modified at or after / before
    /// - `ext:rs,toml`: extension list; `kind:dir` / `kind:file`:
    ///   kind (a bare `dir` or `file` is a name pattern)
    ///
    /// A word is a name, not a condition, when it starts with `\` (removed;
    /// `\>x` is the name `>x`). Words that merely contain `>` or `:`
    /// (`a>b`, `12:30`) are names anyway. A word that starts like a
    /// condition but is not valid is an error.
    pub fn parse(text: &str) -> Result<Rule, String> {
        let mut terms = Vec::new();
        for raw in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            terms.push(Self::parse_term(raw)?);
        }
        Ok(Rule { terms })
    }

    fn parse_term(raw: &str) -> Result<Term, String> {
        let mut kind = Kind::Default;
        let mut conds = Vec::new();
        // the previous word was a size condition (a unit may not follow)
        let mut after_size: Option<&str> = None;
        // name text rebuilt from the name words, original gaps kept
        let mut name = String::new();
        let mut prev_end = 0;
        let mut only_names_since_gap = true;
        let mut rest = raw;
        let mut offset = 0;
        while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
            let tail = &rest[start..];
            let len = tail.find(char::is_whitespace).unwrap_or(tail.len());
            let word = &tail[..len];
            let (ws, we) = (offset + start, offset + start + len);
            let between = &raw[prev_end..ws];
            rest = &tail[len..];
            offset = we;
            prev_end = we;
            let prev_size = after_size.take();
            let text = word.strip_prefix('\\').filter(|esc| {
                esc.starts_with('\\')
                    || is_condition_word(esc)
                    || (prev_size.is_some() && size_unit(esc).is_some())
            });
            let is_name = match text {
                Some(t) => {
                    push_word(&mut name, t, between, only_names_since_gap);
                    true
                }
                None => match condition(word) {
                    None => {
                        if let Some(prev) = prev_size
                            && size_unit(word).is_some()
                        {
                            return Err(crate::tr!(
                                "단위는 숫자에 붙여 쓰세요: {prev}{word} (이름이면 \\{word})",
                                "Write the unit right after the number: {prev}{word} (for a name, \\{word})"
                            ));
                        }
                        push_word(&mut name, word, between, only_names_since_gap);
                        true
                    }
                    Some(r) => {
                        match r? {
                            Word::Kind(k) => {
                                if kind != Kind::Default && kind != k {
                                    return Err(kind_conflict());
                                }
                                kind = k;
                            }
                            Word::Cond(c) => {
                                // only a bare number lacks its unit
                                if matches!(c, Cond::Size(..)) && is_bare_size_word(word) {
                                    after_size = Some(word);
                                }
                                conds.push(c);
                            }
                        }
                        false
                    }
                },
            };
            only_names_since_gap = is_name;
        }
        let (body, dirs) = match name.strip_suffix('/') {
            Some(b) => (b, true),
            None => (name.as_str(), false),
        };
        if dirs {
            if kind == Kind::File {
                return Err(kind_conflict());
            }
            kind = Kind::Dir;
        }
        Ok(Term {
            pat: make_pat(body, dirs),
            kind,
            conds,
        })
    }

    /// No term at all (empty text).
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    fn any(&self, s: &Subject, now: SystemTime, strict_files: bool) -> bool {
        let name = fold(s.name);
        self.terms.iter().any(|t| {
            let kind_ok = match t.kind {
                Kind::Dir => s.is_dir,
                Kind::File => !s.is_dir,
                Kind::Default => !strict_files || !s.is_dir,
            };
            kind_ok
                && Matcher::name_matches(&t.pat, &name)
                && t.conds.iter().all(|c| c.holds(s, now))
        })
    }

    /// The filter: like [`Matcher::filters`]; an empty rule matches all.
    pub fn filters(&self, s: &Subject, now: SystemTime) -> bool {
        self.is_empty() || self.any(s, now, false)
    }

    /// Selection: like [`Matcher::selects`]; an empty rule matches nothing.
    pub fn selects(&self, s: &Subject, now: SystemTime) -> bool {
        self.any(s, now, true)
    }
}

/// Add a name word: after an earlier name word the gap in the original
/// text, after a condition one space.
fn push_word(name: &mut String, word: &str, between: &str, adjacent: bool) {
    if !name.is_empty() {
        name.push_str(if adjacent { between } else { " " });
    }
    name.push_str(word);
}

impl Cond {
    fn holds(&self, s: &Subject, now: SystemTime) -> bool {
        use crate::clock::unix_secs;
        let at = |w: &When| match *w {
            When::Ago(secs) => {
                unix_secs(now).saturating_sub(i64::try_from(secs).unwrap_or(i64::MAX))
            }
            When::At(t) => t,
        };
        match self {
            Cond::Size(cmp, n) => match (s.is_dir, s.size) {
                (false, Some(size)) => match cmp {
                    Cmp::Gt => size > *n,
                    Cmp::Ge => size >= *n,
                    Cmp::Lt => size < *n,
                    Cmp::Le => size <= *n,
                    Cmp::Eq => size == *n,
                },
                _ => false,
            },
            Cond::Newer(w) => s.mtime.is_some_and(|m| unix_secs(m) >= at(w)),
            Cond::Older(w) => s.mtime.is_some_and(|m| unix_secs(m) < at(w)),
            Cond::Ext(list) => !s.is_dir && extension(s.name).is_some_and(|e| list.contains(&e)),
        }
    }
}

/// `*` = any run of chars (also none), `?` = one char; the whole name.
fn glob(pat: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pat.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    star = Some((sp, sn + 1));
                    p = sp + 1;
                    n = sn + 1;
                }
                None => return false,
            },
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(pat: &str, name: &str) -> bool {
        Matcher::new(pat).filters(name, false)
    }

    #[test]
    fn plain_text_is_a_case_insensitive_part_of_the_name() {
        assert!(f("rs", "main.rs"));
        assert!(f("RS", "main.rs"));
        assert!(f("MAIN", "Main.RS"));
        assert!(!f("rs", "readme.md"));
    }

    #[test]
    fn star_and_question_mark_match_the_whole_name() {
        assert!(f("*.rs", "main.rs"));
        assert!(f("*.RS", "main.rs"));
        assert!(!f("*.rs", "main.rs.bak"));
        assert!(f("*.rs*", "main.rs.bak"));
        assert!(f("a?c", "abc"));
        assert!(!f("a?c", "ac"));
        assert!(!f("a?c", "abbc"));
        assert!(f("*", ""));
        assert!(f("a*b*c", "a--b--c"));
        assert!(!f("a*b*c", "a--b--"));
        assert!(f("m*", "main.rs"));
        assert!(!f("m*", "amain"));
    }

    #[test]
    fn korean_names_and_names_with_spaces_and_dots() {
        assert!(f("보고", "월간 보고서.txt"));
        assert!(f("*보고서.txt", "월간 보고서.txt"));
        assert!(f("월?", "월간"));
        assert!(!f("월?", "월"));
        assert!(f("a b", "x a b.c"));
        assert!(f("..", "a..b"));
        assert!(f("*.tar.gz", "x y.tar.gz"));
        assert!(f("it's", "IT'S \"q\""));
    }

    #[test]
    fn composed_and_decomposed_hangul_match_each_other() {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "월간 보고서.txt".nfd().collect();
        assert_ne!(nfd, "월간 보고서.txt");
        assert!(f("보고", &nfd), "typed NFC, name NFD");
        assert!(f("*보고서.txt", &nfd));
        assert!(f("월간?보고서*", &nfd), "? is one syllable, not one jamo");
        assert!(!f("월???보고서*", &nfd));
        let pat: String = "보고".nfd().collect();
        assert!(f(&pat, "월간 보고서.txt"), "typed NFD, name NFC");
    }

    #[test]
    fn semicolons_list_alternatives() {
        assert!(f("*.rs;*.md", "a.md"));
        assert!(f("*.rs; *.md ", "a.md"));
        assert!(f("*.rs;*.md", "a.rs"));
        assert!(!f("*.rs;*.md", "a.txt"));
        assert!(f("txt;;rs", "a.rs"));
    }

    #[test]
    fn empty_text_filters_nothing_and_selects_nothing() {
        for t in ["", " ", ";", " ; "] {
            let m = Matcher::new(t);
            assert!(m.is_empty(), "{t:?}");
            assert!(m.filters("a", false));
            assert!(!m.selects("a", false));
        }
    }

    #[test]
    fn selection_takes_files_and_a_trailing_slash_takes_folders() {
        let m = Matcher::new("*");
        assert!(m.selects("a.txt", false));
        assert!(!m.selects("dir", true));
        let m = Matcher::new("d*/");
        assert!(m.selects("docs", true));
        assert!(!m.selects("docs", false));
        assert!(!m.selects("a", true));
        let m = Matcher::new("*.rs;src/");
        assert!(m.selects("src", true) && m.selects("x.rs", false));
        assert!(!m.selects("srcfile", false));
    }

    #[test]
    fn the_filter_matches_folders_by_name_too() {
        let m = Matcher::new("rs");
        assert!(m.filters("rsdir", true));
        let m = Matcher::new("d/");
        assert!(m.filters("docs", true));
        assert!(!m.filters("d.txt", false));
    }
}

#[cfg(test)]
mod rule_tests {
    use super::*;
    use crate::clock::{civil_to_unix, unix_secs, wall_to_unix};
    use std::time::{Duration, UNIX_EPOCH};

    const K: u64 = 1024;
    const M: u64 = 1024 * 1024;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn ago(secs: u64) -> Option<SystemTime> {
        Some(now() - Duration::from_secs(secs))
    }

    fn file(name: &str, size: u64, mtime: Option<SystemTime>) -> Subject<'_> {
        Subject {
            name,
            is_dir: false,
            size: Some(size),
            mtime,
        }
    }

    fn dir(name: &str) -> Subject<'_> {
        Subject {
            name,
            is_dir: true,
            size: None,
            mtime: ago(10),
        }
    }

    fn rule(text: &str) -> Rule {
        Rule::parse(text).unwrap_or_else(|e| panic!("{text:?}: {e}"))
    }

    fn sel(text: &str, s: &Subject) -> bool {
        rule(text).selects(s, now())
    }

    #[test]
    fn plain_patterns_parse_like_the_name_matcher() {
        for (pat, name) in [
            ("rs", "main.rs"),
            ("*.rs;*.md", "a.md"),
            ("월?", "월간"),
            ("a b", "x a b.c"),
            ("it's", "IT'S \"q\""),
            ("a>b", "xa>b"),
            ("a:b", "a:b"),
            ("*.tar.gz", "x y.tar.gz"),
        ] {
            let r = rule(pat);
            assert!(r.filters(&file(name, 1, None), now()), "{pat} {name}");
            assert_eq!(
                r.filters(&file("zzz", 1, None), now()),
                Matcher::new(pat).filters("zzz", false)
            );
        }
        assert!(rule("").is_empty() && rule(" ; ").is_empty());
    }

    #[test]
    fn size_comparisons_and_their_boundaries() {
        let at = |n: u64| file("a.bin", n, None);
        assert!(sel(">10M", &at(10 * M + 1)));
        assert!(!sel(">10M", &at(10 * M)));
        assert!(sel(">=10M", &at(10 * M)));
        assert!(!sel(">=10M", &at(10 * M - 1)));
        assert!(sel("<1K", &at(1023)));
        assert!(!sel("<1K", &at(K)));
        assert!(sel("<=1K", &at(K)));
        assert!(!sel("<=1K", &at(K + 1)));
        assert!(sel("=0", &at(0)));
        assert!(!sel("=0", &at(1)));
        assert!(sel(">500", &at(501)) && !sel(">500", &at(500)));
        assert!(sel("<=2G", &at(2 * K * M)) && !sel("<=2G", &at(2 * K * M + 1)));
        assert!(sel(">=1T", &at(K * K * K * K)));
    }

    #[test]
    fn size_units_are_binary_and_case_blind() {
        let at = |n: u64| file("a", n, None);
        assert!(sel("=1k", &at(K)) && sel("=1K", &at(K)));
        assert!(sel("=1m", &at(M)) && sel("=1KB", &at(K)) && sel("=1KiB", &at(K)));
        assert!(sel("=1b", &at(1)));
        assert!(sel("=1.5K", &at(1536)));
    }

    #[test]
    fn folders_never_match_a_size_condition() {
        assert!(!sel(">0 kind:dir", &dir("d")));
        assert!(!sel("<1G kind:dir", &dir("d")));
        assert!(!sel("=0 kind:dir", &dir("d")));
        assert!(!rule(">0").filters(&dir("d"), now()));
        assert!(!rule("<1G").filters(&dir("d"), now()));
    }

    #[test]
    fn missing_size_or_time_never_matches() {
        let nosize = Subject {
            name: "a",
            is_dir: false,
            size: None,
            mtime: None,
        };
        for t in [
            ">0",
            "<1G",
            "=0",
            "newer:1d",
            "older:1d",
            "newer:2024-01-01",
        ] {
            assert!(!sel(t, &nosize), "{t}");
        }
    }

    #[test]
    fn relative_times_use_the_injected_now() {
        let d = 86_400;
        let hit = |t: &str, age: u64| sel(t, &file("a", 1, ago(age)));
        assert!(hit("newer:7d", 6 * d));
        assert!(hit("newer:7d", 7 * d), "exactly on the edge is newer");
        assert!(!hit("newer:7d", 7 * d + 1));
        assert!(hit("older:30d", 31 * d));
        assert!(
            !hit("older:30d", 30 * d),
            "exactly on the edge is not older"
        );
        assert!(hit("newer:2h", 7200) && !hit("newer:2h", 7201));
        assert!(hit("newer:30m", 1800) && !hit("newer:30m", 1801));
        assert!(hit("newer:1w", 7 * d) && !hit("newer:1w", 7 * d + 1));
        assert!(hit("NEWER:2H", 60), "case does not matter");
        // modified in the future counts as newer
        let future = Some(now() + Duration::from_secs(5));
        assert!(sel("newer:1h", &file("a", 1, future)));
        assert!(!sel("older:1h", &file("a", 1, future)));
    }

    #[test]
    fn a_date_is_that_days_local_midnight() {
        let midnight = wall_to_unix(civil_to_unix(2024, 1, 31, 0, 0, 0));
        let at = |s: i64| {
            file(
                "a",
                1,
                Some(UNIX_EPOCH + Duration::from_secs(s.try_into().unwrap())),
            )
        };
        assert!(sel("newer:2024-01-31", &at(midnight)));
        assert!(!sel("newer:2024-01-31", &at(midnight - 1)));
        assert!(sel("older:2024-01-31", &at(midnight - 1)));
        assert!(!sel("older:2024-01-31", &at(midnight)));
        assert_eq!(unix_secs(UNIX_EPOCH + Duration::from_secs(5)), 5);
        // a leap day exists in 2024 but not in 2023
        assert!(Rule::parse("newer:2024-02-29").is_ok());
        assert!(Rule::parse("newer:2023-02-29").is_err());
        assert!(Rule::parse("newer:2024-13-01").is_err());
        assert!(Rule::parse("newer:2024-00-10").is_err());
        assert!(Rule::parse("newer:2024-04-31").is_err());
    }

    #[test]
    fn extension_lists_are_folded() {
        let f = |n: &str| sel("ext:rs,toml", &file(n, 1, None));
        assert!(f("a.rs") && f("A.RS") && f("Cargo.toml"));
        assert!(!f("a.md") && !f("rs") && !f("a.rs.bak"));
        assert!(
            sel("ext:.RS", &file("a.rs", 1, None)),
            "a leading dot is fine"
        );
        assert!(sel("ext:gz", &file("a.tar.gz", 1, None)));
        assert!(sel("ext:한글", &file("a.한글", 1, None)));
        assert!(!sel("ext:rs", &dir("x.rs")), "folders have no extension");
        assert!(rule("ext:rs").filters(&file("a.rs", 1, None), now()));
    }

    #[test]
    fn extension_of_a_name() {
        assert_eq!(extension("a.RS").as_deref(), Some("rs"));
        assert_eq!(extension("a.tar.gz").as_deref(), Some("gz"));
        assert_eq!(extension(".gitignore"), None);
        assert_eq!(extension("a."), None);
        assert_eq!(extension("Makefile"), None);
        assert_eq!(extension(".a.b").as_deref(), Some("b"));
    }

    #[test]
    fn kind_conditions() {
        assert!(sel("kind:dir", &dir("docs")));
        assert!(!sel("kind:dir", &file("docs", 1, None)));
        assert!(sel("KIND:FILE", &file("docs", 1, None)));
        assert!(!sel("kind:file", &dir("docs")));
        assert!(sel("do kind:dir", &dir("docs")), "name and kind");
        assert!(!sel("zz kind:dir", &dir("docs")));
        // the filter takes folders unless a kind says otherwise
        assert!(rule("do").filters(&dir("docs"), now()));
        assert!(!rule("kind:file").filters(&dir("docs"), now()));
    }

    #[test]
    fn bare_dir_and_file_are_plain_name_patterns() {
        assert!(rule("file").filters(&file("Makefile", 1, None), now()));
        assert!(rule("dir").filters(&file("direct.txt", 1, None), now()));
        assert!(rule("dir").filters(&dir("mydir"), now()));
        assert!(sel("file", &file("my file.txt", 1, None)));
        assert!(
            !sel("dir", &dir("dirs")),
            "a name pattern selects files only"
        );
        assert!(sel("file >1K", &file("Makefile", 2 * K, None)));
        assert!(!sel("file >1K", &file("Makefile", 5, None)));
    }

    #[test]
    fn conditions_alone_mean_every_name() {
        assert!(sel(">1K", &file("whatever", 2 * K, None)));
        assert!(sel("newer:1d", &file("x", 1, ago(5))));
        assert!(
            !sel(">1K", &dir("d")),
            "folders are not taken without a kind"
        );
    }

    #[test]
    fn conditions_in_a_term_are_anded() {
        let big_old = file("a.log", 20 * M, ago(10 * 86_400));
        let big_new = file("b.log", 20 * M, ago(60));
        let small_old = file("c.log", 5, ago(10 * 86_400));
        let tmp_old = file("d.tmp", 5, ago(10 * 86_400));
        let tmp_new = file("e.tmp", 5, ago(60));
        let r = rule("*.log >10M; *.tmp older:7d");
        assert!(r.selects(&big_old, now()) && r.selects(&big_new, now()));
        assert!(!r.selects(&small_old, now()));
        assert!(r.selects(&tmp_old, now()) && !r.selects(&tmp_new, now()));
        let r = rule("*.log >10M older:7d");
        assert!(r.selects(&big_old, now()));
        assert!(!r.selects(&big_new, now()) && !r.selects(&small_old, now()));
        let r = rule(">1K <1M ext:bin");
        assert!(r.selects(&file("a.bin", 5 * K, None), now()));
        assert!(!r.selects(&file("a.bin", 2 * M, None), now()));
        assert!(!r.selects(&file("a.txt", 5 * K, None), now()));
    }

    #[test]
    fn conditions_may_sit_before_or_between_name_words() {
        let r = rule(">1K my report");
        assert!(r.selects(&file("my report.txt", 2 * K, None), now()));
        assert!(!r.selects(&file("my report.txt", 5, None), now()));
        let r = rule("my  >1K  report");
        assert!(r.selects(&file("my report.txt", 2 * K, None), now()));
        let r = rule("my  report");
        assert!(
            r.selects(&file("my  report", 1, None), now()),
            "gaps are kept"
        );
    }

    #[test]
    fn a_trailing_slash_still_means_folders() {
        assert!(sel("do*/ ", &dir("docs")));
        assert!(sel("docs/ newer:1h", &dir("docs")));
        assert!(!sel("docs/ older:1h", &dir("docs")));
        assert!(!sel("docs/", &file("docs", 1, None)));
    }

    #[test]
    fn names_with_condition_characters_need_no_escape_inside_a_word() {
        assert!(sel("a>b", &file("a>b", 1, None)));
        assert!(sel("a<b", &file("a<b", 1, None)));
        assert!(sel("a=b", &file("a=b", 1, None)));
        assert!(sel("a:b", &file("a:b", 1, None)));
        assert!(sel("12:30", &file("report 12:30.txt", 1, None)));
    }

    #[test]
    fn a_backslash_makes_a_word_a_name() {
        assert!(sel(r"\>10M", &file(">10M.txt", 1, None)));
        assert!(!sel(r"\>10M", &file("big.txt", 20 * M, None)));
        assert!(sel(r"\=x", &file("=x", 1, None)));
        assert!(sel(r"\<a", &file("<a", 1, None)));
        assert!(sel(r"\newer:7d", &file("newer:7d", 1, None)));
        assert!(sel(r"\ext:rs", &file("a ext:rs", 1, None)));
        assert!(sel(r"\kind:dir", &file("kind:dir", 1, None)));
        assert!(sel(r"\\x", &file(r"a\x", 1, None)), "an escaped backslash");
        // a backslash that escapes nothing stays
        assert!(sel(r"a\b", &file(r"a\b", 1, None)));
        assert!(sel(r"\abc", &file(r"\abc", 1, None)));
        // combined with a real condition
        assert!(sel(r"\>x >1K", &file(">x", 2 * K, None)));
        assert!(!sel(r"\>x >1K", &file(">x", 5, None)));
    }

    #[test]
    fn invalid_conditions_are_errors() {
        for t in [
            ">10Q",
            ">",
            ">=",
            "<",
            "=",
            ">x",
            ">1.2.3",
            ">1KK",
            ">-1",
            "newer:xx",
            "newer:",
            "newer:7",
            "newer:7y",
            "older:",
            "older:d",
            "ext:",
            "ext:,",
            "kind:foo",
            "newer:2024-1-1",
            "*.log >10Q",
            "a; >1Z",
            ">99999999999T",
            "newer:99999999999999999999d",
        ] {
            assert!(Rule::parse(t).is_err(), "{t:?} should be an error");
        }
    }

    #[test]
    fn the_error_names_the_bad_word() {
        let e = Rule::parse("*.log >10Q").unwrap_err();
        assert!(e.contains(">10Q"), "{e}");
    }

    #[test]
    fn a_unit_after_a_space_is_an_error_not_a_name_word() {
        for t in [
            ">10 M",
            ">10 mb",
            "<1 KiB",
            "=0 b",
            ">=2 G",
            "*.log >10 t",
            ">1K >10 M",
        ] {
            let e = Rule::parse(t).unwrap_err();
            assert!(
                e.contains("M")
                    || e.contains("b")
                    || e.contains("t")
                    || e.contains("G")
                    || e.contains("KiB"),
                "{t}: {e}"
            );
        }
        let e = Rule::parse(">10 M").unwrap_err();
        assert!(e.contains(">10M"), "suggests the joined form: {e}");
        // an escaped word is a name, and a unit away from a size is a name
        assert!(sel(r">10 \M", &file("M", 11, None)));
        assert!(!sel(r">10 \M", &file("M", 5, None)));
        assert!(sel("m", &file("m", 1, None)));
        assert!(
            sel("<1G m", &file("mm", 1, None)),
            "a name word after another word"
        );
        assert!(Rule::parse(">10M m").is_ok(), "the unit is already joined");
    }

    #[test]
    fn decimal_sizes_round_toward_what_the_comparison_means() {
        let at = |n: u64| file("a", n, None);
        // size > 1.5 means 2 and more; size >= 1.5 the same
        assert!(!sel(">1.5", &at(1)) && sel(">1.5", &at(2)));
        assert!(!sel(">=1.5", &at(1)) && sel(">=1.5", &at(2)));
        // size < 1.5 means 1 and less; size <= 1.5 the same
        assert!(sel("<1.5", &at(1)) && !sel("<1.5", &at(2)));
        assert!(sel("<=1.5", &at(1)) && !sel("<=1.5", &at(2)));
        // whole values are unchanged
        assert!(!sel(">1.0K", &at(K)) && sel(">=1.0K", &at(K)));
        // = needs a whole number of bytes
        assert!(Rule::parse("=1.5").is_err());
        assert!(Rule::parse("=0.1K").is_err());
        assert!(sel("=1.5K", &at(1536)));
        assert!(sel("=2.0", &at(2)));
    }

    #[test]
    fn conflicting_kinds_are_an_error() {
        assert!(Rule::parse("docs/ kind:file").is_err());
        assert!(Rule::parse("kind:dir kind:file").is_err());
        assert!(Rule::parse("kind:file docs/").is_err());
        assert!(Rule::parse("docs/ kind:dir").is_ok());
        assert!(Rule::parse("kind:dir kind:dir").is_ok());
        assert!(Rule::parse("docs/ kind:file; x kind:file").is_err());
        assert!(
            Rule::parse("docs/; x kind:file").is_ok(),
            "other terms are free"
        );
    }

    #[test]
    fn folding_applies_to_the_name_part() {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "월간 보고서.txt".nfd().collect();
        assert!(sel("보고 >1", &file(&nfd, 5, None)));
    }
}
