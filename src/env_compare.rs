//! Comparing two `.env` files by variable (HDIR-441). Pure: no IO, no drawing.

use std::collections::{HashMap, HashSet};

use crate::envfile::{EnvDoc, LineKind};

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
}
