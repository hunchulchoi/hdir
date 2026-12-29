//! A JSON or YAML file as the tree the fold view shows (HDIR-516). Numbers
//! keep the digits they are written with, keys their order; nothing here
//! touches a file or the screen.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use saphyr_parser::{Event, Parser, ScalarStyle, Tag};

use crate::fold_view::{FoldView, Node, ROW_LIMIT};
use crate::i18n::t;

/// What a file is read as, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Json,
    Yaml,
}

impl Kind {
    pub fn of(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "json" | "jsonc" | "geojson" | "ipynb" | "har" | "webmanifest" => Some(Kind::Json),
            "yaml" | "yml" => Some(Kind::Yaml),
            _ => None,
        }
    }
}

/// Maps and lists in one another deeper than this are refused: what walks
/// over a tree goes as deep as it does.
const DEEPEST: usize = 128;

fn too_deep() -> String {
    crate::tr!(
        "{DEEPEST}단계보다 깊음",
        "nested deeper than {DEEPEST} levels"
    )
}

fn on_line(line: usize, why: &str) -> String {
    crate::tr!("{line}번째 줄: {why}", "line {line}: {why}")
}

/// The one value of a JSON text. Comments and a comma after the last item
/// are let pass, as editors do in their settings.
pub fn json(text: &str) -> Result<Node, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut r = Json { text, at: 0 };
    let node = r.value(0).and_then(|node| {
        r.blank()?;
        match r.peek() {
            None => Ok(node),
            Some(_) => Err(unexpected()),
        }
    });
    node.map_err(|why| {
        let before = &text.as_bytes()[..r.at.min(text.len())];
        on_line(1 + before.iter().filter(|&&b| b == b'\n').count(), &why)
    })
}

fn unexpected() -> String {
    t("JSON이 아닌 글자", "not JSON here").into()
}

/// A reader of JSON; after an error `at` is where it was.
struct Json<'a> {
    text: &'a str,
    at: usize,
}

impl Json<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    /// Whether `b` comes next; then it is taken.
    fn take(&mut self, b: u8) -> bool {
        let is = self.peek() == Some(b);
        self.at += usize::from(is);
        is
    }

    /// Over white space and comments.
    fn blank(&mut self) -> Result<(), String> {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.at += 1;
            }
            let rest = &self.text[self.at..];
            let len = if rest.starts_with("//") {
                rest.find('\n').unwrap_or(rest.len())
            } else if let Some(inside) = rest.strip_prefix("/*") {
                inside.find("*/").ok_or_else(unexpected)? + 4
            } else {
                return Ok(());
            };
            self.at += len;
        }
    }

    fn value(&mut self, depth: usize) -> Result<Node, String> {
        self.blank()?;
        match self.peek() {
            Some(b'{' | b'[') if depth >= DEEPEST => Err(too_deep()),
            Some(b'{') => {
                let mut map = Vec::new();
                self.items(b'}', |r| {
                    let key = r.string()?;
                    r.blank()?;
                    if !r.take(b':') {
                        return Err(unexpected());
                    }
                    map.push((key, r.value(depth + 1)?));
                    Ok(())
                })?;
                Ok(Node::Map(map))
            }
            Some(b'[') => {
                let mut list = Vec::new();
                self.items(b']', |r| {
                    list.push(r.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Node::List(list))
            }
            Some(b'"') => self.string().map(Node::Str),
            Some(b'-' | b'0'..=b'9') => {
                let len = number(&self.text[self.at..]).ok_or_else(unexpected)?;
                let digits = self.text[self.at..self.at + len].to_string();
                self.at += len;
                Ok(Node::Num(digits))
            }
            _ => {
                let words = [
                    ("true", Node::Bool(true)),
                    ("false", Node::Bool(false)),
                    ("null", Node::Null),
                ];
                let rest = &self.text[self.at..];
                let found = words.into_iter().find(|(w, _)| rest.starts_with(w));
                let (word, node) = found.ok_or_else(unexpected)?;
                self.at += word.len();
                Ok(node)
            }
        }
    }

    /// What stands between the bracket here and `close`, piece by piece.
    fn items(
        &mut self,
        close: u8,
        mut item: impl FnMut(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        self.at += 1;
        loop {
            self.blank()?;
            if self.take(close) {
                return Ok(());
            }
            item(self)?;
            self.blank()?;
            if !self.take(b',') {
                return self.take(close).then_some(()).ok_or_else(unexpected);
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(unexpected());
        }
        let bytes = self.text.as_bytes();
        let mut end = self.at + 1;
        let mut plain = true;
        loop {
            match bytes.get(end) {
                Some(b'"') => break,
                Some(b'\\') => {
                    plain = false;
                    end += 2;
                }
                Some(0..0x20) | None => return Err(unexpected()),
                Some(_) => end += 1,
            }
        }
        let whole = &self.text[self.at..=end];
        let text = if plain {
            whole[1..whole.len() - 1].to_string()
        } else {
            serde_json::from_str(whole).map_err(|_| unexpected())?
        };
        self.at = end + 1;
        Ok(text)
    }
}

/// How long the number of JSON is that `s` starts with.
fn number(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut at = usize::from(b.first() == Some(&b'-'));
    at += match b.get(at)? {
        b'0' => 1,
        b'1'..=b'9' => digits(at),
        _ => return None,
    };
    if b.get(at) == Some(&b'.') {
        let n = digits(at + 1);
        at += 1 + (n > 0).then_some(n)?;
    }
    if let Some(b'e' | b'E') = b.get(at) {
        at += 1 + usize::from(matches!(b.get(at + 1), Some(b'+' | b'-')));
        let n = digits(at);
        at += (n > 0).then_some(n)?;
    }
    Some(at)
}

/// The text that aliases may repeat, all in all.
const REPEATED: usize = 16 << 20;

/// The documents of a YAML text. An alias is what it stands for, a tag that
/// is not of YAML itself a map of one key; `stop` ends the reading.
pub fn yaml(text: &str, stop: &AtomicBool) -> Result<Vec<Node>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut b = Builder::default();
    for event in Parser::new_from_str(text) {
        if stop.load(Ordering::Relaxed) {
            return Err(t("중단됨", "stopped").into());
        }
        let (event, span) = event.map_err(|e| on_line(e.marker().line(), e.info()))?;
        b.event(event)
            .map_err(|why| on_line(span.start.line(), &why))?;
    }
    Ok(b.docs)
}

/// A map or a list that is still read.
struct Open {
    anchor: usize,
    tag: Option<String>,
    node: Node,
    /// The key that waits for its value.
    key: Option<String>,
}

impl Open {
    /// The levels it makes: a tag is one of its own.
    fn levels(&self) -> usize {
        1 + usize::from(self.tag.is_some())
    }
}

/// `node`, with a tag as the one key of a map around it.
fn tagged(node: Node, tag: Option<String>) -> Node {
    match tag {
        Some(tag) => Node::Map(vec![(tag, node)]),
        None => node,
    }
}

#[derive(Default)]
struct Builder {
    docs: Vec<Node>,
    open: Vec<Open>,
    /// The levels of `open`.
    levels: usize,
    known: HashMap<usize, Node>,
    /// Entries so far, those of aliases too.
    rows: usize,
    /// Of the text and the entries that anchors and aliases repeated.
    repeated: usize,
}

impl Builder {
    fn event(&mut self, event: Event) -> Result<(), String> {
        match event {
            Event::Scalar(text, style, anchor, tag) => {
                let bare = style == ScalarStyle::Plain;
                let (node, tag) = scalar(&text, bare, tag.as_deref());
                if !self.wants_key() {
                    return self.done(node, anchor, tag);
                }
                let key = match &tag {
                    Some(tag) => format!("{tag} {text}"),
                    None => text.into_owned(),
                };
                self.keep(anchor, &tagged(node, tag));
                self.key(key);
                Ok(())
            }
            Event::SequenceStart(anchor, tag) => {
                self.start(Node::List(Vec::new()), anchor, tag.as_deref())
            }
            Event::MappingStart(anchor, tag) => {
                self.start(Node::Map(Vec::new()), anchor, tag.as_deref())
            }
            Event::SequenceEnd | Event::MappingEnd => match self.open.pop() {
                Some(o) => {
                    self.levels -= o.levels();
                    self.done(o.node, o.anchor, o.tag)
                }
                None => Ok(()),
            },
            Event::Alias(of) => {
                let node = self.known.get(&of).ok_or_else(|| {
                    t(
                        "너무 크거나 자기를 가리키는 별칭",
                        "an alias too large, or of what it is in",
                    )
                    .to_string()
                })?;
                let Weight { rows, bytes, deep } = weight(node);
                if self.levels + deep > DEEPEST {
                    return Err(too_deep());
                }
                self.repeated += bytes;
                // (the entry itself is counted where it is put)
                self.rows += rows - 1;
                if self.repeated > REPEATED || self.rows > ROW_LIMIT {
                    return Err(t("별칭을 펴면 너무 큼", "too large with its aliases").into());
                }
                let node = node.clone();
                if !self.wants_key() {
                    return self.done(node, 0, None);
                }
                let key = match node {
                    Node::Str(s) | Node::Word(s) | Node::Num(s) => s,
                    Node::Map(_) | Node::List(_) => return Err(odd_key()),
                    plain => plain.to_json(),
                };
                self.key(key);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Whether the next scalar is a key.
    fn wants_key(&self) -> bool {
        matches!(
            self.open.last(),
            Some(Open {
                node: Node::Map(_),
                key: None,
                ..
            })
        )
    }

    fn key(&mut self, key: String) {
        if let Some(open) = self.open.last_mut() {
            open.key = Some(key);
        }
    }

    fn start(&mut self, node: Node, anchor: usize, tag: Option<&Tag>) -> Result<(), String> {
        if self.wants_key() {
            return Err(odd_key());
        }
        let tag = tag
            .filter(|t| !matches!((t.is_yaml_core_schema(), &*t.suffix), (true, "map" | "seq")))
            .map(tag_name);
        let open = Open {
            anchor,
            tag,
            node,
            key: None,
        };
        self.levels += open.levels();
        self.open.push(open);
        if self.levels > DEEPEST {
            return Err(too_deep());
        }
        Ok(())
    }

    /// Remember what `anchor` stands for. One that is too large is not kept:
    /// it is missed only when an alias asks for it.
    fn keep(&mut self, anchor: usize, node: &Node) {
        if anchor == 0 {
            return;
        }
        let bytes = weight(node).bytes;
        if self.repeated + bytes <= REPEATED {
            self.repeated += bytes;
            self.known.insert(anchor, node.clone());
        }
    }

    /// `node` is whole: it goes where it belongs.
    fn done(&mut self, node: Node, anchor: usize, tag: Option<String>) -> Result<(), String> {
        self.rows += 1;
        if self.rows > ROW_LIMIT {
            return Err(crate::tr!(
                "항목이 {ROW_LIMIT}개를 넘음",
                "over {ROW_LIMIT} entries"
            ));
        }
        let node = tagged(node, tag);
        self.keep(anchor, &node);
        match self.open.last_mut() {
            None => self.docs.push(node),
            Some(Open {
                node: Node::Map(map),
                key,
                ..
            }) => {
                map.push((key.take().unwrap_or_default(), node));
            }
            Some(Open {
                node: Node::List(list),
                ..
            }) => list.push(node),
            Some(_) => {}
        }
        Ok(())
    }
}

fn odd_key() -> String {
    t("키가 목록이나 묶음임", "a key that is a list or a map").into()
}

/// How much of a tree there is.
struct Weight {
    /// Its entries, itself too.
    rows: usize,
    /// About how many bytes they take.
    bytes: usize,
    /// Its levels.
    deep: usize,
}

fn weight(node: &Node) -> Weight {
    let mut w = Weight {
        rows: 1,
        bytes: 32,
        deep: 1,
    };
    let mut add = |key: usize, v: &Node| {
        let of = weight(v);
        w.rows += of.rows;
        w.bytes += of.bytes + key;
        w.deep = w.deep.max(of.deep + 1);
    };
    match node {
        Node::List(l) => l.iter().for_each(|v| add(0, v)),
        Node::Map(m) => m.iter().for_each(|(k, v)| add(24 + k.len(), v)),
        Node::Str(s) | Node::Word(s) | Node::Num(s) => w.bytes += s.len(),
        _ => {}
    }
    w
}

/// `!name` as it is written.
fn tag_name(tag: &Tag) -> String {
    match (tag.is_yaml_core_schema(), tag.handle.as_str()) {
        (true, _) => format!("!!{}", tag.suffix),
        (_, "") => format!("!<{}>", tag.suffix),
        (_, handle) => format!("{handle}{}", tag.suffix),
    }
}

/// What the text of a scalar is, and the tag that has to be shown with it.
/// `bare`: it stands without quotes.
fn scalar(text: &str, bare: bool, tag: Option<&Tag>) -> (Node, Option<String>) {
    let of_yaml = tag.filter(|t| t.is_yaml_core_schema());
    match (tag, of_yaml.map(|t| t.suffix.as_str())) {
        (None, _) if bare => (plain(text), None),
        (None, _) | (_, Some("str")) => (Node::Str(text.into()), None),
        (_, Some("int" | "float" | "bool" | "null")) => (plain(text), None),
        // `!` alone: a text, whatever it looks like
        (Some(t), _) if t.handle.is_empty() && t.suffix == "!" => (Node::Str(text.into()), None),
        (Some(t), _) => {
            let node = if bare {
                plain(text)
            } else {
                Node::Str(text.into())
            };
            (node, Some(tag_name(t)))
        }
    }
}

/// A word without quotes, by the core schema of YAML 1.2.
fn plain(text: &str) -> Node {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Node::Null,
        "true" | "True" | "TRUE" => return Node::Bool(true),
        "false" | "False" | "FALSE" => return Node::Bool(false),
        _ if number(text) == Some(text.len()) => return Node::Num(text.into()),
        _ => {}
    }
    let all = |s: &str, is: fn(&char) -> bool| !s.is_empty() && s.chars().all(|c| is(&c));
    let rest = text.strip_prefix(['+', '-']).unwrap_or(text);
    let known = if let Some(hex) = text.strip_prefix("0x") {
        all(hex, char::is_ascii_hexdigit)
    } else if let Some(octal) = text.strip_prefix("0o") {
        all(octal, |c| ('0'..='7').contains(c))
    } else {
        matches!(rest, ".inf" | ".Inf" | ".INF")
            || matches!(text, ".nan" | ".NaN" | ".NAN")
            || other_number(rest)
    };
    if known {
        Node::Word(text.into())
    } else {
        Node::Str(text.into())
    }
}

/// A number YAML has and JSON has not: `010`, `.5`, `1.`.
fn other_number(s: &str) -> bool {
    let (base, power) = match s.split_once(['e', 'E']) {
        Some((base, power)) => (base, Some(power.strip_prefix(['+', '-']).unwrap_or(power))),
        None => (s, None),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let (whole, part) = base.split_once('.').unwrap_or((base, ""));
    digits(whole)
        && digits(part)
        && whole.len() + part.len() > 0
        && power.is_none_or(|p| !p.is_empty() && digits(p))
}

/// `text`, the whole of the file at `path`, as a tree. `None`: it is no kind
/// of file that folds, or there is nothing in it to fold.
pub fn view(path: &Path, text: &str, stop: &AtomicBool) -> Option<Result<FoldView, String>> {
    let read = match Kind::of(path)? {
        Kind::Json => json(text).map(|node| vec![node]),
        Kind::Yaml => yaml(text, stop),
    };
    let mut docs = match read {
        Ok(docs) => docs,
        Err(why) => return Some(Err(why)),
    };
    let folds = |n: &Node| matches!(n, Node::Map(_) | Node::List(_));
    if !docs.iter().any(folds) {
        return None;
    }
    let name = path.file_name().unwrap_or(path.as_os_str());
    let (root, open) = match docs.len() {
        1 => (docs.remove(0), 0),
        _ => (Node::List(docs), 1),
    };
    Some(FoldView::of_file(&name.to_string_lossy(), root, open))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn y(text: &str) -> Result<Vec<Node>, String> {
        yaml(text, &AtomicBool::new(false))
    }

    /// The one document of `text`, as JSON on one line.
    fn y1(text: &str) -> String {
        let docs = y(text).unwrap();
        assert_eq!(docs.len(), 1, "{docs:?}");
        flat(&docs[0])
    }

    fn flat(n: &Node) -> String {
        n.to_json()
            .lines()
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn num(s: &str) -> Node {
        Node::Num(s.into())
    }

    #[test]
    fn the_name_says_what_a_file_is() {
        let of = |n: &str| Kind::of(Path::new(n));
        for n in [
            "a.json",
            "A.JSON",
            "t.jsonc",
            "m.geojson",
            "n.ipynb",
            "x.har",
            "a.webmanifest",
        ] {
            assert_eq!(of(n), Some(Kind::Json), "{n}");
        }
        for n in ["a.yaml", "한글.yml", "A.YML"] {
            assert_eq!(of(n), Some(Kind::Yaml), "{n}");
        }
        for n in [
            "a.jsonl",
            "a.ndjson",
            "json",
            ".json",
            "a.txt",
            "yaml",
            "a.json.gz",
        ] {
            assert_eq!(of(n), None, "{n}");
        }
    }

    #[test]
    fn json_keeps_the_order_and_the_digits() {
        let n = json(
            r#" {"z": 1.10, "a": [18446744073709551616, 1e400, -0, 0.1E+2],
                "s": "한글 \"q\" \u00e9 \ud83d\ude00\n", "t": true, "f": false, "n": null,
                "z": {}, "l": []} "#,
        )
        .unwrap();
        let Node::Map(m) = &n else { panic!("{n:?}") };
        let keys: Vec<&str> = m.iter().map(|(k, _)| k.as_str()).collect();
        // (both of a key written twice)
        assert_eq!(keys, ["z", "a", "s", "t", "f", "n", "z", "l"]);
        assert_eq!(m[0].1, num("1.10"));
        let list = ["18446744073709551616", "1e400", "-0", "0.1E+2"].map(num);
        assert_eq!(m[1].1, Node::List(list.into()));
        assert_eq!(m[2].1, Node::Str("한글 \"q\" é 😀\n".into()));
        assert_eq!(m[5].1, Node::Null);
        assert_eq!(
            (&m[6].1, &m[7].1),
            (&Node::Map(vec![]), &Node::List(vec![]))
        );
        assert!(flat(&n).contains("18446744073709551616, 1e400, -0, 0.1E+2"));
    }

    #[test]
    fn json_with_comments_and_a_last_comma_is_read() {
        let n =
            json("\u{feff}// top\n{ /* a */ \"a\": [1, 2,], // b\n \"u\": \"//no\", }\n/* end */")
                .unwrap();
        assert_eq!(flat(&n), r#"{ "a": [ 1, 2 ], "u": "//no" }"#);
    }

    #[test]
    fn what_is_no_json_is_refused_with_its_line() {
        for bad in [
            "",
            "  ",
            "{",
            "[1",
            "[1 2]",
            "{\"a\" 1}",
            "{\"a\":}",
            "{a: 1}",
            "{\"a\":1,,}",
            "[,]",
            "{,}",
            "01",
            "1.",
            ".5",
            "+1",
            "-",
            "1e",
            "tru",
            "nul",
            "'a'",
            "\"a",
            "\"a\\",
            "\"\\x\"",
            "\"a\nb\"",
            "\"\\ud800\"",
            "{} {}",
            "{}\n{}",
            "[1]x",
            "/* a",
            "/",
            "NaN",
            "[1/]",
        ] {
            assert!(json(bad).is_err(), "{bad:?}");
        }
        let why = json("{\n\"a\": 1,\n\"b\": x\n}").unwrap_err();
        assert!(why.contains('3'), "{why}");
    }

    #[test]
    fn too_deep_is_refused_not_a_crash() {
        let nest = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(json(&nest(100)).is_ok());
        assert!(json(&nest(1_000_000)).is_err());
        assert!(y(&nest(100)).is_ok());
        assert!(y(&nest(1_000_000)).is_err());
        assert!(y(&"- ".repeat(100_000)).is_err());
        assert!(y(&"{a: ".repeat(100_000)).is_err());
    }

    #[test]
    fn yaml_scalars_are_what_the_core_schema_says() {
        let got = y1(concat!(
            "a: text\nb: 'true'\nc: true\nd: ~\ne:\nf: 1.10\ng: 0x1F\nh: .inf\ni: yes\n",
            "j: 010\nk: \"1\"\nl: 2001-12-14\nm: !!str 12\nn: 12345678901234567890123\n",
            "o: |\n  one\n  \ttwo\np: >-\n  x\n  y\nq: null\nr: +1\ns: 1.2.3\n",
        ));
        let want = concat!(
            r#"{ "a": "text", "b": "true", "c": true, "d": null, "e": null, "f": 1.10, "#,
            r#""g": "0x1F", "h": ".inf", "i": "yes", "j": "010", "k": "1", "l": "2001-12-14", "#,
            r#""m": "12", "n": 12345678901234567890123, "o": "one\n\ttwo\n", "p": "x y", "#,
            r#""q": null, "r": "+1", "s": "1.2.3" }"#,
        );
        assert_eq!(got, want);
        // a number JSON does not know is a word, not a text in quotes
        let docs = y("[0x1F, 010, .5, -.INF, .NaN, 0o17, 0x, 1_000]").unwrap();
        let word = |s: &str| Node::Word(s.into());
        let text = |s: &str| Node::Str(s.into());
        let mut want: Vec<Node> = ["0x1F", "010", ".5", "-.INF", ".NaN", "0o17"]
            .map(word)
            .into();
        want.extend([text("0x"), text("1_000")]);
        assert_eq!(docs, [Node::List(want)]);
    }

    #[test]
    fn yaml_keys_are_texts_in_their_order() {
        assert_eq!(
            y1("z: 1\nTrue: 2\n0x10: 3\n1.0: 4\n? long\n: 5\n'q r': 6\n~: 7\nz: 8\n"),
            r#"{ "z": 1, "True": 2, "0x10": 3, "1.0": 4, "long": 5, "q r": 6, "~": 7, "z": 8 }"#
        );
        assert!(y("? [a, b]\n: 1\n").is_err());
        assert!(y("? {a: b}\n: 1\n").is_err());
    }

    #[test]
    fn an_alias_is_what_it_stands_for() {
        assert_eq!(
            y1("base: &b {x: 1, y: [2]}\nuse:\n  <<: *b\n  z: *b\n&k key: *k\n"),
            concat!(
                r#"{ "base": { "x": 1, "y": [ 2 ] }, "use": { "<<": { "x": 1, "y": [ 2 ] }, "#,
                r#""z": { "x": 1, "y": [ 2 ] } }, "key": "key" }"#
            )
        );
        // in itself, or never told
        assert!(y("a: &a [1, *a]\n").is_err());
        assert!(y("a: *nobody\n").is_err());
    }

    #[test]
    fn aliases_of_aliases_do_not_blow_up() {
        let mut laughs = String::from("a0: &a0 [ha, ha, ha, ha, ha, ha, ha, ha, ha, ha]\n");
        for i in 1..12 {
            let refs = vec![format!("*a{}", i - 1); 10].join(", ");
            laughs += &format!("a{i}: &a{i} [{refs}]\n");
        }
        assert!(y(&laughs).is_err());
        // few entries, but a long text again and again
        let long = format!(
            "a: &a {}\nb: [{}]\n",
            "x".repeat(1 << 20),
            vec!["*a"; 1000].join(",")
        );
        assert!(y(&long).is_err());
        // or as a key
        let keys = format!("&a {}: 0\n{}", "x".repeat(1000), "*a : 0\n".repeat(100_000));
        let why = y(&keys).map(|docs| docs.len()).unwrap_err();
        assert!(why.contains("별칭"), "{why}");
        // anchors in anchors that nobody uses cost nothing
        let deep: String = (0..100).map(|i| format!("&n{i} [")).collect();
        let deep = format!("{deep}{}{}", "'a',".repeat(50_000), "]".repeat(100));
        assert!(y(&deep).is_ok());
    }

    #[test]
    fn aliases_in_aliases_do_not_go_deeper_than_the_rest() {
        let nest = |i: usize, inner: &str| {
            let (open, close) = ("[".repeat(100), "]".repeat(100));
            format!("- &a{i} {open}{inner}{close}\n")
        };
        let mut chain = nest(0, "x");
        for i in 1..60 {
            chain += &nest(i, &format!("*a{}", i - 1));
        }
        let why = y(&chain).unwrap_err();
        assert!(why.contains("128"), "{why}");
        // as deep as it may be
        assert!(y("- &a [[x]]\n- [[[*a]]]\n").is_ok());
    }

    #[test]
    fn a_tag_stays_as_a_key() {
        assert_eq!(
            y1("a: !Ref Bucket\nb: !Sub ['x', {}]\nc: !!binary aGk=\nd: !!map {}\ne: ! 12\n"),
            concat!(
                r#"{ "a": { "!Ref": "Bucket" }, "b": { "!Sub": [ "x", {} ] }, "#,
                r#""c": { "!!binary": "aGk=" }, "d": {}, "e": "12" }"#
            )
        );
    }

    #[test]
    fn a_tag_of_a_key_is_shown_with_it() {
        assert_eq!(
            y1("!Foo bar: 1\n!!str 12: 2\n&k !X y: 3\nz: *k\n"),
            r#"{ "!Foo bar": 1, "12": 2, "!X y": 3, "z": { "!X": "y" } }"#
        );
    }

    #[test]
    fn tags_count_as_the_levels_they_make() {
        let nest = |n: usize| format!("{}{}", "!t [".repeat(n), "]".repeat(n));
        assert!(y(&nest(60)).is_ok());
        let why = y(&nest(70)).map(|docs| docs.len()).unwrap_err();
        assert!(why.contains("128"), "{why}");
    }

    #[test]
    fn yaml_documents_come_one_by_one() {
        let docs = y("# c\n---\na: 1\n---\n- b\n...\n---\n").unwrap();
        let flat: Vec<String> = docs.iter().map(flat).collect();
        assert_eq!(flat, [r#"{ "a": 1 }"#, r#"[ "b" ]"#, "null"]);
        assert_eq!(y("# nothing\n").unwrap(), []);
        let why = y("a: 1\nb: [1\nc: }\n").unwrap_err();
        assert!(why.chars().any(|c| c.is_ascii_digit()), "{why}");
    }

    #[test]
    fn a_stopped_reader_ends() {
        let long = "- a\n".repeat(100_000);
        assert!(yaml(&long, &AtomicBool::new(true)).is_err());
    }

    fn shown(name: &str, text: &str) -> Option<Result<Vec<String>, String>> {
        view(Path::new(name), text, &AtomicBool::new(false)).map(|v| v.map(|v| v.lines()))
    }

    #[test]
    fn a_file_is_a_tree_under_its_name() {
        let lines = shown("/w/a.json", r#"{"a": 1, "b": {"c": [1, 2, 3]}}"#);
        // (what holds a list is not small: shut, with a look inside)
        let want = ["[-] a.json:", "      a: 1", "  [+] b: {1} c: [3]"];
        assert_eq!(lines, Some(Ok(want.map(String::from).into())));
    }

    #[test]
    fn documents_of_one_file_are_open() {
        let lines = shown(
            "a.yml",
            "kind: A\nspec: {a: 1, b: 2, c: 3}\n---\nkind: B\nn: 1\nm: 2\n",
        );
        let want = [
            "[-] a.yml:",
            "  [-] -",
            "        kind: \"A\"",
            "    [+] spec: {3} a: 1, b: 2, c: 3",
            "  [-] -",
            "        kind: \"B\"",
            "        n: 1",
            "        m: 2",
        ];
        assert_eq!(lines, Some(Ok(want.map(String::from).into())));
    }

    #[test]
    fn nothing_to_fold_is_no_tree() {
        assert!(shown("a.txt", "{}").is_none());
        for (name, text) in [
            ("a.json", "42"),
            ("a.yaml", "just a text\n"),
            ("a.yaml", "# c\n"),
        ] {
            assert!(shown(name, text).is_none(), "{text}");
        }
        assert!(shown("a.json", "{").unwrap().is_err());
        let many = format!("[{}0]", "0,".repeat(crate::fold_view::ROW_LIMIT));
        assert!(shown("a.json", &many).unwrap().is_err());
        assert!(shown("a.yaml", &many).unwrap().is_err());
    }
}
