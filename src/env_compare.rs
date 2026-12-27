//! Comparing two `.env` files by variable, and putting one of them into the
//! other file (HDIR-441). Pure: no IO, no drawing.

use std::collections::{HashMap, HashSet};

use crate::envfile::{EnvDoc, LineKind, way_out};
use crate::i18n::t;

/// How a variable stands. The order is the order of the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Differs,
    LeftOnly,
    RightOnly,
    Same,
}

/// A variable on one side.
#[derive(Clone, PartialEq, Eq)]
pub enum Cell {
    /// The parsed value of the last active line.
    Value(String),
    /// Only commented out: not there, but said.
    Commented,
    Absent,
}

/// Never the value: it may be a secret.
impl std::fmt::Debug for Cell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Cell::Value(_) => "Value",
            Cell::Commented => "Commented",
            Cell::Absent => "Absent",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub kind: Kind,
    pub left: Cell,
    pub right: Cell,
    /// How often the name is active in the file that has it most often.
    pub times: usize,
}

/// What of a file was not compared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flaws {
    /// Variables whose end is not known (open quote, key without quotes).
    pub open: Vec<String>,
    /// Lines that are neither a variable nor a comment.
    pub unread: usize,
    /// A key without its END line: all below it is left out.
    pub endless: bool,
    /// Variables whose `\` takes in a line that reads like another one.
    pub joined: Vec<String>,
}

pub fn flaws(doc: &EnvDoc) -> Flaws {
    let mut out = Flaws {
        endless: doc.key_body().1,
        ..Flaws::default()
    };
    for (i, item) in doc.items.iter().enumerate() {
        match item {
            LineKind::Entry { key, .. } if doc.end_unknown(i) => out.open.push(key.clone()),
            LineKind::Entry { key, .. } if !taken_in(item).is_empty() => {
                out.joined.push(key.clone());
            }
            LineKind::Invalid { .. } => out.unread += 1,
            _ => {}
        }
    }
    out
}

/// The names that the lines an entry has taken in read like. Never shown:
/// such a line may be a piece of a secret.
fn taken_in(item: &LineKind) -> Vec<String> {
    let LineKind::Entry { raw_lines, .. } = item else {
        return Vec::new();
    };
    raw_lines
        .iter()
        .skip(1)
        .filter_map(|l| name_in(l))
        .collect()
}

/// The name `line` would have if it stood alone, commented out or not.
fn name_in(line: &str) -> Option<String> {
    let bare = line.trim().trim_start_matches(['#', ' ', '\t']);
    match EnvDoc::parse(bare).items.into_iter().next() {
        Some(LineKind::Entry { key, .. }) => Some(key),
        _ => None,
    }
}

/// The names that cannot be judged: those of an entry whose value is not
/// known, and those that stand in lines that are part of another value.
fn untold(doc: &EnvDoc) -> HashSet<String> {
    let mut out = HashSet::new();
    let (body, _) = doc.key_body();
    for (i, item) in doc.items.iter().enumerate() {
        out.extend(taken_in(item));
        match item {
            LineKind::Entry { key, .. } if doc.end_unknown(i) => {
                out.insert(key.clone());
            }
            LineKind::Comment { raw, .. } | LineKind::Invalid { raw, .. } if body[i] => {
                out.extend(name_in(raw));
            }
            _ => {}
        }
    }
    out
}

/// What one file says of its names.
#[derive(Default)]
struct Side<'a> {
    /// Name to (line of the last active one, its value, how often).
    active: HashMap<&'a str, (usize, &'a str, usize)>,
    commented: HashSet<&'a str>,
}

impl<'a> Side<'a> {
    fn of(doc: &'a EnvDoc) -> Side<'a> {
        let mut side = Side::default();
        for (i, item) in doc.items.iter().enumerate() {
            match item {
                LineKind::Entry { key, value, .. } => {
                    let times = side.active.get(key.as_str()).map_or(0, |a| a.2);
                    side.active.insert(key, (i, value, times + 1));
                }
                LineKind::Disabled { key, .. } => {
                    side.commented.insert(key);
                }
                _ => {}
            }
        }
        side
    }

    fn cell(&self, name: &str) -> Cell {
        match self.active.get(name) {
            Some((_, value, _)) => Cell::Value((*value).to_string()),
            None if self.commented.contains(name) => Cell::Commented,
            None => Cell::Absent,
        }
    }
}

/// One row per variable name that is active in `left` or `right`: what
/// differs, then what only one side has, then what is the same; inside a
/// group as in the left file, then the right one.
pub fn compare(left: &EnvDoc, right: &EnvDoc) -> Vec<Row> {
    let mut skip = untold(left);
    skip.extend(untold(right));
    let (l, r) = (Side::of(left), Side::of(right));
    let names: HashSet<&str> = l.active.keys().chain(r.active.keys()).copied().collect();
    let mut rows: Vec<((Kind, usize), Row)> = names
        .into_iter()
        .filter(|name| !skip.contains(*name))
        .map(|name| {
            let (a, b) = (l.active.get(name), r.active.get(name));
            let (kind, at) = match (a, b) {
                (Some(a), Some(b)) if a.1 == b.1 => (Kind::Same, a.0),
                (Some(a), Some(_)) => (Kind::Differs, a.0),
                (Some(a), None) => (Kind::LeftOnly, a.0),
                (None, b) => (Kind::RightOnly, b.map_or(0, |b| b.0)),
            };
            let row = Row {
                name: name.to_string(),
                kind,
                left: l.cell(name),
                right: r.cell(name),
                times: a.map_or(0, |a| a.2).max(b.map_or(0, |b| b.2)),
            };
            ((kind, at), row)
        })
        .collect();
    rows.sort_by_key(|(order, _)| *order);
    rows.into_iter().map(|(_, row)| row).collect()
}

/// What putting a variable into the other file does there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    Replace,
    Add,
    /// `KEY=` only: the target is a template.
    AddName,
}

/// The target as it is to be.
#[derive(Clone, PartialEq, Eq)]
pub struct Put {
    pub bytes: Vec<u8>,
    pub how: How,
    /// How often the name was active in the target.
    pub times: usize,
    /// A commented line of the name stays beside the added one.
    pub commented: bool,
}

/// Never the bytes: they hold the values.
impl std::fmt::Debug for Put {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Put({:?})", self.how)
    }
}

/// The active lines of `name`: where each is and its value.
fn active<'a>(doc: &'a EnvDoc, name: &str) -> Vec<(usize, &'a str)> {
    doc.items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| match item {
            LineKind::Entry { key, value, .. } if key == name => Some((i, value.as_str())),
            _ => None,
        })
        .collect()
}

/// The active lines of all other names, in order.
fn others<'a>(doc: &'a EnvDoc, name: &str) -> Vec<(&'a str, &'a str)> {
    doc.items
        .iter()
        .filter_map(|item| match item {
            LineKind::Entry { key, value, .. } if key != name => {
                Some((key.as_str(), value.as_str()))
            }
            _ => None,
        })
        .collect()
}

/// `target` with the variable `name` of `source` in it: the last active line
/// gets the value as `source` writes it, else the line of `source` is added at the end. Into a
/// `template` only a missing name goes, as `KEY=`. `Err`: why not (never with
/// a value).
pub fn put(source: &EnvDoc, target: &EnvDoc, name: &str, template: bool) -> Result<Put, String> {
    let Some(&(from, value)) = active(source, name).last() else {
        return Err(t("주는 쪽에 값이 없음", "The giving side has no value").into());
    };
    let there = active(target, name);
    let last = there.last().copied();
    if last.is_some_and(|(_, v)| v == value) {
        return Err(t("양쪽이 이미 같음", "Both are the same already").into());
    }
    if template && last.is_some() {
        return Err(t(
            "템플릿 파일에는 값을 쓰지 않음 (없는 이름만 추가)",
            "No value goes into a template (only a missing name)",
        )
        .into());
    }
    if let Some(why) = source.edit_refusal(from) {
        return Err(why);
    }
    let unwritable = || -> String {
        let out = way_out();
        crate::tr!(
            "그대로 옮길 수 없는 값: {out}",
            "This value cannot be carried over as it is: {out}"
        )
    };
    let mut next = target.clone();
    let how = match last {
        Some((at, _)) => {
            if let Some(why) = next.edit_refusal(at) {
                return Err(why);
            }
            next.take_value(at, source, from).ok_or_else(unwritable)?;
            How::Replace
        }
        None => {
            let (added, how) = match template {
                true => (next.add_names(source, &[from])?, How::AddName),
                false => (next.add_from(source, &[from])?, How::Add),
            };
            if added == 0 {
                return Err(unwritable());
            }
            how
        }
    };
    let text = next.serialize();
    if text.len() as u64 > crate::env_run::MAX_BYTES {
        return Err(crate::env_run::too_large());
    }
    // what is read back has to be what was compared, and the rest as it was
    let want = if template { "" } else { value };
    let read = EnvDoc::parse(&text);
    if active(&read, name).last().map(|a| a.1) != Some(want)
        || others(&read, name) != others(target, name)
    {
        return Err(unwritable());
    }
    let commented = last.is_none()
        && target
            .items
            .iter()
            .any(|i| matches!(i, LineKind::Disabled { key, .. } if key == name));
    Ok(Put {
        bytes: text.into_bytes(),
        how,
        times: there.len(),
        commented,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(l: &str, r: &str) -> Vec<Row> {
        compare(&EnvDoc::parse(l), &EnvDoc::parse(r))
    }

    fn kinds(l: &str, r: &str) -> Vec<(String, Kind)> {
        rows(l, r).into_iter().map(|r| (r.name, r.kind)).collect()
    }

    fn one(l: &str, r: &str) -> Row {
        let mut all = rows(l, r);
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    fn named(want: &[(&str, Kind)]) -> Vec<(String, Kind)> {
        want.iter().map(|(n, k)| (n.to_string(), *k)).collect()
    }

    #[test]
    fn differs_then_left_only_then_right_only_then_same_in_file_order() {
        let l = "S1=1\nL1=1\nD1=a\nS2=2\nD2=b\nL2=2\n";
        let r = "R2=1\nD2=y\nS2=2\nD1=x\nR1=1\nS1=1\n";
        assert_eq!(
            kinds(l, r),
            named(&[
                ("D1", Kind::Differs),
                ("D2", Kind::Differs),
                ("L1", Kind::LeftOnly),
                ("L2", Kind::LeftOnly),
                ("R2", Kind::RightOnly),
                ("R1", Kind::RightOnly),
                ("S1", Kind::Same),
                ("S2", Kind::Same),
            ])
        );
    }

    #[test]
    fn quotes_spaces_export_and_crlf_do_not_count() {
        for (l, r) in [
            ("A=\"x\"", "A=x"),
            ("A='x'", "A = x"),
            ("A=x   ", "A=x"),
            ("export A=x\n", "A=x\n"),
            ("A=x # one\n", "A=x # two\n"),
            ("A=x\r\n", "A=x\n"),
            ("A=\"one\r\ntwo\"\r\n", "A=\"one\ntwo\"\n"),
            ("A=\"one\\ntwo\"\n", "A=\"one\ntwo\"\n"),
            ("\u{feff}A=x\n", "A=x\n"),
        ] {
            assert_eq!(one(l, r).kind, Kind::Same, "{l:?} {r:?}");
        }
        assert_eq!(one("A=\" x \"", "A=x").kind, Kind::Differs);
        assert_eq!(
            one("A=\"one\ntwo\"\n", "A=\"one\n2\"\n").kind,
            Kind::Differs
        );
    }

    #[test]
    fn an_empty_value_is_not_a_missing_name() {
        let row = one("A=\n", "# nothing\n");
        assert_eq!((row.kind, row.right), (Kind::LeftOnly, Cell::Absent));
        assert_eq!(row.left, Cell::Value(String::new()));
        assert_eq!(one("A=\n", "A=\"\"\n").kind, Kind::Same);
        assert_eq!(one("A=\n", "A=1\n").kind, Kind::Differs);
    }

    #[test]
    fn a_commented_name_is_not_there_and_is_said() {
        let row = one("A=1\n", "# A=1\n");
        assert_eq!((row.kind, &row.right), (Kind::LeftOnly, &Cell::Commented));
        let row = one("#export A=1\n", "A=1\n");
        assert_eq!((row.kind, &row.left), (Kind::RightOnly, &Cell::Commented));
        // commented and active on the same side: the active one
        assert_eq!(one("# A=0\nA=1\n", "A=1\n# A=2\n").kind, Kind::Same);
        // active nowhere: no row
        assert!(rows("# A=1\n", "# A=2\n").is_empty());
        assert!(rows("# A=1\n", "").is_empty());
    }

    #[test]
    fn a_name_twice_counts_the_last_active_one() {
        let row = one("A=1\nA=2\n", "A=2\n");
        assert_eq!((row.kind, row.times), (Kind::Same, 2));
        let row = one("A=1\n", "A=1\nA=3\nA=2\n");
        assert_eq!((row.kind, row.times), (Kind::Differs, 3));
        assert_eq!(one("A=1\n", "A=1\n# A=1\n").times, 1);
    }

    #[test]
    fn no_variables_no_rows() {
        assert!(rows("", "").is_empty());
        assert!(rows("\n# a note\n\n", "").is_empty());
    }

    #[test]
    fn an_open_quote_leaves_out_what_it_swallows_on_both_sides() {
        let l = "OK=1\nBAD=\"secret\nAFTER=2\n";
        let r = "OK=1\nBAD=x\nAFTER=2\nNEW=3\n";
        // BAD and AFTER are not judged; the rest is
        assert_eq!(
            kinds(l, r),
            named(&[("NEW", Kind::RightOnly), ("OK", Kind::Same)])
        );
        assert_eq!(kinds(r, l)[0], ("NEW".to_string(), Kind::LeftOnly));
        let f = flaws(&EnvDoc::parse(l));
        assert_eq!(f.open, ["BAD"]);
        // closed by what is the quote of a later line
        let l = "BAD=\"a\nB=\"x\"\nC=1\n";
        assert_eq!(flaws(&EnvDoc::parse(l)).open, ["BAD"]);
        assert_eq!(kinds(l, "BAD=1\nB=x\nC=1\n"), named(&[("C", Kind::Same)]));
        // a closed value over lines is fine
        assert_eq!(flaws(&EnvDoc::parse("A=\"1\n2\"\nB=1\n")), Flaws::default());
    }

    #[test]
    fn a_key_without_quotes_is_not_compared_and_other_lines_are_counted() {
        let key = "K=-----BEGIN PRIVATE KEY-----\nabcDEF==\n-----END PRIVATE KEY-----\nA=1\n";
        let other = key.replace("abcDEF", "zzzZZZ");
        assert_eq!(kinds(key, &other), named(&[("A", Kind::Same)]));
        let f = flaws(&EnvDoc::parse(key));
        assert_eq!((f.open, f.unread), (vec!["K".to_string()], 2));
        assert_eq!(flaws(&EnvDoc::parse("what is this\nA=1\n")).unread, 1);
    }

    #[test]
    fn debug_never_shows_a_value() {
        let shown = format!("{:?}", rows("A=hush_left\n", "A=hush_right\n# B=hush_b\n"));
        assert!(shown.contains('A') && !shown.contains("hush"), "{shown}");
    }

    #[test]
    fn the_body_of_a_key_gives_no_names_and_nothing_after_an_open_one_is_judged() {
        for head in ["K=-----BEGIN KEY----- x", "# K=-----BEGIN KEY-----"] {
            let l = format!("{head}\nQ0lHS0EzQ=\n-----END KEY-----\nA=1\n");
            assert_eq!(kinds(&l, "A=1\n"), named(&[("A", Kind::Same)]), "{l:?}");
            // no END: A may be a line of the key (not of a commented one)
            if head.starts_with('#') {
                continue;
            }
            let l = format!("{head}\nQ0lHS0EzQ=\nA=1\n");
            assert_eq!(kinds(&l, "A=1\nB=2\n"), named(&[("B", Kind::RightOnly)]));
            let f = flaws(&EnvDoc::parse(&l));
            assert!(f.endless && f.unread > 0, "{l:?}: {f:?}");
        }
    }

    #[test]
    fn text_behind_a_closing_quote_makes_the_value_unknown() {
        assert!(rows("A=\"x\"y\n", "A=\"x\"z\n").is_empty());
        assert!(rows("A=x\n", "A='x'y\n").is_empty());
        assert_eq!(flaws(&EnvDoc::parse("A=\"x\"y\n")).open, ["A"]);
    }

    #[test]
    fn a_name_taken_in_by_a_backslash_is_not_one_sided_and_is_said() {
        let l = "A=foo\\\nB=1\nC=2\n";
        assert_eq!(
            kinds(l, "A=foo\nB=1\nC=2\n"),
            named(&[("A", Kind::Differs), ("C", Kind::Same)])
        );
        assert_eq!(flaws(&EnvDoc::parse(l)).joined, ["A"]);
        // a value that goes on with no name in it is nothing to say
        assert!(flaws(&EnvDoc::parse("A=foo\\\nbar\n")).joined.is_empty());
    }

    fn moved(
        source: &str,
        target: &str,
        template: bool,
    ) -> Result<(String, How, usize, bool), String> {
        let (s, t) = (EnvDoc::parse(source), EnvDoc::parse(target));
        put(&s, &t, "A", template).map(|p| {
            let text = String::from_utf8(p.bytes).unwrap();
            (text, p.how, p.times, p.commented)
        })
    }

    #[test]
    fn put_replaces_the_last_active_line_or_adds_one_at_the_end() {
        for (source, target, want, how) in [
            ("A=2", "A=1", "A=2", How::Replace),
            ("export A=2", "A=1 # c\n", "A=2 # c\n", How::Replace),
            (
                "A=2",
                "\u{feff}export A=1\r\n",
                "\u{feff}export A=2\r\n",
                How::Replace,
            ),
            ("A=2", "A=0\nA=1\nB=1\n", "A=0\nA=2\nB=1\n", How::Replace),
            ("A=2\r\n", "B=1", "B=1\nA=2\n", How::Add),
            (
                "A='a b' # why\n",
                "B=1\r\n",
                "B=1\r\nA='a b' # why\r\n",
                How::Add,
            ),
            ("A=2", "", "A=2\n", How::Add),
            ("A=", "A=1", "A=", How::Replace),
        ] {
            let got = moved(source, target, false).unwrap();
            assert_eq!(
                (got.0.as_str(), got.1),
                (want, how),
                "{source:?} {target:?}"
            );
        }
        assert_eq!(moved("A=2", "A=0\nA=1\n", false).unwrap().2, 2);
        assert!(moved("A=2", "# A=1\n", false).unwrap().3);
        assert!(!moved("A=2", "A=1\n# A=1\n", false).unwrap().3);
    }

    #[test]
    fn put_into_a_template_is_the_name_alone() {
        let got = moved("export A=hush # hush\n", "B=1\n", true).unwrap();
        assert_eq!((got.0.as_str(), got.1), ("B=1\nexport A=\n", How::AddName));
        let why = moved("A=hush", "A=sample", true).unwrap_err();
        assert!(why.contains("템플릿") && !why.contains("hush"), "{why}");
    }

    #[test]
    fn put_refuses_with_a_reason_that_holds_no_value() {
        for (source, target, want) in [
            ("B=1", "A=hush", "주는 쪽에 값이 없음"),
            ("# A=hush", "", "주는 쪽에 값이 없음"),
            ("A='hush'", "A=hush", "이미 같음"),
            ("A=\"hush\nx\"", "A=1", "여러 줄"),
            ("A=hush", "A=\"1\n2\"", "여러 줄"),
            ("A=\"hush\nx\"", "", "여러 줄"),
            ("A=hush", "B=\"open", "닫히지 않은"),
            ("A=hush", "B=-----BEGIN KEY-----\nabc", "키"),
            ("A=\"hush", "A=1", "닫히지 않은"),
            ("A=hush", "A=\"x\"y", "따옴표 뒤"),
        ] {
            let why = moved(source, target, false).unwrap_err();
            assert!(why.contains(want), "{source:?} {target:?}: {why}");
            assert!(!why.contains("hush"), "{why}");
        }
    }

    #[test]
    fn a_value_is_put_as_its_own_file_writes_it() {
        for (source, target, want) in [
            // plain text there: no variable here
            ("A='ab$cdef'", "A=\"${OLD}\" # c\n", "A='ab$cdef' # c\n"),
            ("A=\"p\\$HOME\"", "A=$OLD\n", "A=\"p\\$HOME\"\n"),
            // a variable or a command there: here too
            ("A=\"${HOST}:80\"", "A='x'\n", "A=\"${HOST}:80\"\n"),
            ("A=$HOST", "export A=\"x\"\n", "export A=$HOST\n"),
            ("A=\"`date`\" # why", "A=1\n", "A=\"`date`\"\n"),
            ("A=~/x", "A='y'\r\n", "A=~/x\r\n"),
            ("A = 'x y'", "A=1", "A='x y'"),
            // what a shell would not take without quotes gets them
            ("A = x y # c", "A=1", "A='x y'"),
            ("A=it's", "A=1", "A=\"it's\""),
            (
                "A=http://x/?a=1&b=2",
                "A=\"1\" # c",
                "A='http://x/?a=1&b=2' # c",
            ),
            ("A=a\\b", "A=1", "A='a\\b'"),
            ("A=a#b", "A=1", "A='a#b'"),
            // (with a variable in it only as it stands does it mean the same)
            ("A=$HOST x", "A=1", "A=$HOST x"),
        ] {
            let got = moved(source, target, false).unwrap();
            assert_eq!(got.0, want, "{source:?} {target:?}");
        }
    }

    #[test]
    fn put_is_refused_when_another_name_would_change_by_it() {
        // the added line would end the noted key: `abcD=` would be its last
        // line and no variable any more
        let target = "# -----BEGIN X-----\nB=1\nabcD=\nC=2\n";
        let left = "A=\"-----END Q-----\"";
        assert!(rows(target, "").iter().any(|r| r.name == "abcD"));
        let why = moved(left, target, false).unwrap_err();
        assert!(why.contains("그대로 옮길 수 없는"), "{why}");
    }

    #[test]
    fn put_does_not_make_a_file_that_is_too_large_to_be_read_again() {
        let max = crate::env_run::MAX_BYTES as usize;
        let full = |n: usize| format!("B={}\n", "x".repeat(n - 3));
        let add = "A=12345\n";
        let fits = full(max - add.len());
        assert_eq!(moved(add, &fits, false).unwrap().0.len(), max);
        let why = moved(add, &full(max - add.len() + 1), false).unwrap_err();
        assert!(why.contains("1 MiB"), "{why}");
    }

    #[test]
    fn what_is_put_reads_as_the_value_that_was_compared() {
        for value in [
            "a b",
            "x # y",
            "p$HOME",
            "q'\"r",
            "한글 $(x) `y`",
            "a\\b",
            "~x y",
            "",
        ] {
            let quoted = crate::envfile::format_value(value, crate::envfile::Quote::Double).1;
            let source = format!("A={quoted}\n");
            for target in [
                "A=old\n",
                "A='old'\n",
                "A=\"old\"\n",
                "A=\"${OLD}\"\n",
                "B=1\n",
            ] {
                let text = moved(&source, target, false).unwrap().0;
                let row = compare(&EnvDoc::parse(&source), &EnvDoc::parse(&text))
                    .into_iter()
                    .find(|r| r.name == "A")
                    .unwrap();
                assert_eq!(row.kind, Kind::Same, "{value:?} {target:?} {text:?}");
            }
        }
    }
}
