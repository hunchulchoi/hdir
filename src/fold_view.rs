//! A read-only tree of maps and lists that folds and unfolds (HDIR-515),
//! like jless: the model keeps the document's order, the visible lines are a
//! pure function of what is folded, and the drawing wraps long lines. It
//! knows nothing about where the tree came from.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use unicode_width::UnicodeWidthChar;

use crate::compare_view::{contrast, sanitize};
use crate::i18n::t;

use crate::keymap::{Action, Context, Keymap};
use crate::spots::{self, Spot};
use crate::theme::Theme;

/// A value with its keys in the order they were written.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Null,
    Bool(bool),
    Num(serde_json::Number),
    Str(String),
    List(Vec<Node>),
    Map(Vec<(String, Node)>),
    /// A value that is shown as `masked` until it is asked for.
    Hidden {
        masked: String,
        real: Box<Node>,
    },
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a value")
    }

    fn visit_unit<E>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_none<E>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Node, D::Error> {
        Node::deserialize(d)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Node, E> {
        Ok(Node::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Node, E> {
        Ok(Node::Num(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Node, E> {
        Ok(Node::Num(v.into()))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Node, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Node::Null, Node::Num))
    }

    fn visit_str<E>(self, v: &str) -> Result<Node, E> {
        Ok(Node::Str(v.into()))
    }

    fn visit_string<E>(self, v: String) -> Result<Node, E> {
        Ok(Node::Str(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Node, A::Error> {
        let mut list = Vec::new();
        while let Some(v) = a.next_element()? {
            list.push(v);
        }
        Ok(Node::List(list))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Node, A::Error> {
        let mut map = Vec::new();
        while let Some(pair) = a.next_entry()? {
            map.push(pair);
        }
        Ok(Node::Map(map))
    }
}

impl Node {
    /// The value under `key` of a map.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Node::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Node::Str(s) => Some(s),
            _ => None,
        }
    }

    /// As JSON, indented by two, the keys in their order.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_json(0, &mut out);
        out
    }

    fn write_json(&self, depth: usize, out: &mut String) {
        let quoted = |s: &str| serde_json::Value::from(s).to_string();
        let (open, close, items): (char, char, Vec<(Option<&String>, &Node)>) = match self {
            Node::Null => return out.push_str("null"),
            Node::Bool(b) => return out.push_str(&b.to_string()),
            Node::Num(n) => return out.push_str(&n.to_string()),
            Node::Str(s) => return out.push_str(&quoted(s)),
            Node::Hidden { masked, .. } => return out.push_str(&quoted(masked)),
            Node::List(l) => ('[', ']', l.iter().map(|v| (None, v)).collect()),
            Node::Map(m) => ('{', '}', m.iter().map(|(k, v)| (Some(k), v)).collect()),
        };
        out.push(open);
        for (i, (key, v)) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('\n');
            out.push_str(&"  ".repeat(depth + 1));
            if let Some(key) = key {
                out.push_str(&quoted(key));
                out.push_str(": ");
            }
            v.write_json(depth + 1, out);
        }
        if !items.is_empty() {
            out.push('\n');
            out.push_str(&"  ".repeat(depth));
        }
        out.push(close);
    }
}

/// `s` as it is drawn: on one line, with nothing that moves the terminal.
pub(crate) fn one_line(s: &str) -> String {
    sanitize(
        &s.replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t"),
    )
}

/// What a piece of a line is, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Plain,
    Bold,
    Key,
    LabelKey,
    Str,
    Num,
    Atom,
}

impl Ink {
    pub const ALL: [Ink; 7] = [
        Ink::Plain,
        Ink::Bold,
        Ink::Key,
        Ink::LabelKey,
        Ink::Str,
        Ink::Num,
        Ink::Atom,
    ];

    /// The theme's colour for it, or its text colour where that one could
    /// not be read on `bg`.
    pub fn style(self, theme: &Theme, bg: Color) -> Style {
        let wished = match self {
            Ink::Plain | Ink::Bold => theme.fg,
            Ink::Key => theme.symlink,
            Ink::LabelKey | Ink::Num => theme.selected,
            Ink::Str => theme.exec,
            Ink::Atom => theme.favorite,
        };
        let faint = contrast(wished, bg).is_some_and(|r| r < 3.0);
        let style = Style::default()
            .fg(if faint { theme.fg } else { wished })
            .bg(bg);
        match self {
            Ink::Bold => style.add_modifier(Modifier::BOLD),
            _ => style,
        }
    }
}

/// One line as pieces.
pub type Spans = Vec<(String, Ink)>;

/// What a key asks of the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// Put this on the clipboard.
    /// Put this on the clipboard; true: with values still hidden.
    Copy(String, bool),
}

enum Value {
    Scalar(Node),
    Map(usize),
    List(usize),
}

/// One node of the tree, in the document's order.
struct Row {
    /// `None`: an item of a list.
    key: Option<String>,
    depth: usize,
    parent: Option<usize>,
    /// The index after its last descendant.
    end: usize,
    value: Value,
}

impl Row {
    fn foldable(&self) -> bool {
        matches!(self.value, Value::Map(n) | Value::List(n) if n > 0)
    }
}

/// A tree of more entries than this is not shown.
pub const ROW_LIMIT: usize = 200_000;
/// Containers this small, of scalars only, start open.
const SMALL: usize = 2;
/// How far one level is set in.
const STEP: usize = 2;

fn flatten(
    rows: &mut Vec<Row>,
    folded: &mut Vec<bool>,
    key: Option<String>,
    node: Node,
    depth: usize,
    parent: Option<usize>,
) {
    let at = rows.len();
    let children: Vec<(Option<String>, Node)> = match node {
        Node::Map(m) => {
            let value = Value::Map(m.len());
            rows.push(Row {
                key,
                depth,
                parent,
                end: 0,
                value,
            });
            m.into_iter().map(|(k, v)| (Some(k), v)).collect()
        }
        Node::List(l) => {
            let value = Value::List(l.len());
            rows.push(Row {
                key,
                depth,
                parent,
                end: 0,
                value,
            });
            l.into_iter().map(|v| (None, v)).collect()
        }
        scalar => {
            let value = Value::Scalar(scalar);
            rows.push(Row {
                key,
                depth,
                parent,
                end: 0,
                value,
            });
            Vec::new()
        }
    };
    let small = children.len() <= SMALL
        && children
            .iter()
            .all(|(_, v)| !matches!(v, Node::Map(_) | Node::List(_)));
    folded.push(depth > 0 && !small);
    for (k, v) in children {
        flatten(rows, folded, k, v, depth + 1, Some(at));
    }
    rows[at].end = rows.len();
}

/// The rows that no folded one hides, in order.
fn visible(rows: &[Row], folded: &[bool]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        out.push(i);
        i = if folded[i] && rows[i].foldable() {
            rows[i].end
        } else {
            i + 1
        };
    }
    out
}

/// Whether the tree has no more than `left` entries (counted no further).
fn fits(node: &Node, left: &mut usize) -> bool {
    let Some(rest) = left.checked_sub(1) else {
        return false;
    };
    *left = rest;
    match node {
        Node::List(l) => l.iter().all(|v| fits(v, left)),
        Node::Map(m) => m.iter().all(|(_, v)| fits(v, left)),
        _ => true,
    }
}

pub struct FoldView {
    /// Fold marks as Nerd Font squares, as in the folder tree.
    pub icons: bool,
    head: Vec<Spans>,
    rows: Vec<Row>,
    folded: Vec<bool>,
    /// The lines above the tree as they are once asked for.
    under: HashMap<usize, Spans>,
    /// The one place (a line above the tree, or a row) whose value is shown.
    revealed: Option<usize>,
    /// Every hidden value is shown.
    reveal_all: bool,
    /// The rows that no fold hides.
    visible: Vec<usize>,
    cursor: usize,
    top: usize,
    page: usize,
    /// The search being typed.
    input: Option<String>,
    query: Option<String>,
    notice: Option<String>,
}

impl FoldView {
    /// `head`: lines above the tree that never fold. `label`: the line of the
    /// tree's root. `Err`: there are too many entries to show.
    pub fn new(head: Vec<Spans>, label: &str, root: Node) -> Result<Self, String> {
        Self::with_limit(head, label, root, ROW_LIMIT)
    }

    /// Line `line` above the tree is `real` once it is asked for.
    pub fn hide_head(&mut self, line: usize, real: Spans) {
        self.under.insert(line, real);
    }

    /// Whether the hidden value at place `at` (a line above the tree, or
    /// the number of those lines and a row) is asked for.
    fn asked_for(&self, at: usize) -> bool {
        self.reveal_all || self.revealed == Some(at)
    }

    fn with_limit(head: Vec<Spans>, label: &str, root: Node, limit: usize) -> Result<Self, String> {
        let mut left = limit;
        if !fits(&root, &mut left) {
            return Err(crate::tr!(
                "항목이 {limit}개를 넘어 보여 줄 수 없음",
                "too many entries to show: over {limit}"
            ));
        }
        let (mut rows, mut folded) = (Vec::new(), Vec::new());
        flatten(&mut rows, &mut folded, Some(label.into()), root, 0, None);
        let mut v = Self::message(head);
        (v.rows, v.folded) = (rows, folded);
        v.lay_out();
        Ok(v)
    }

    /// Lines with no tree under them.
    pub fn message(head: Vec<Spans>) -> Self {
        Self {
            icons: false,
            head,
            under: HashMap::new(),
            revealed: None,
            reveal_all: false,
            rows: Vec::new(),
            folded: Vec::new(),
            visible: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            input: None,
            query: None,
            notice: None,
        }
    }

    fn lay_out(&mut self) {
        self.visible = visible(&self.rows, &self.folded);
    }

    fn len(&self) -> usize {
        self.head.len() + self.visible.len()
    }

    /// The row on line `line`; `None`: a line above the tree.
    fn row_at(&self, line: usize) -> Option<usize> {
        let i = line.checked_sub(self.head.len())?;
        self.visible.get(i).copied()
    }

    /// The value of row `at` when it is no map or list, as it may be seen
    /// now. Everything that shows, searches or copies a value takes it from
    /// here: the one place that hides one.
    fn scalar_at(&self, at: usize) -> Option<Cow<'_, Node>> {
        match &self.rows[at].value {
            Value::Scalar(Node::Hidden { masked, real }) => {
                Some(if self.asked_for(self.head.len() + at) {
                    Cow::Borrowed(real)
                } else {
                    Cow::Owned(Node::Str(masked.clone()))
                })
            }
            Value::Scalar(node) => Some(Cow::Borrowed(node)),
            _ => None,
        }
    }

    /// Line `line` with no more than about `cap` characters.
    fn drawn(&self, line: usize, cap: usize) -> Spans {
        self.marked(line, cap).0
    }

    /// Line `line`, and the bytes of its text that a search looks at.
    fn marked(&self, line: usize, cap: usize) -> (Spans, Range<usize>) {
        match self.row_at(line) {
            Some(at) => self.row_spans(at, cap),
            None => {
                let mut left = cap;
                let mut out = Spans::new();
                let real = self.under.get(&line).filter(|_| self.asked_for(line));
                for (text, ink) in real.or(self.head.get(line)).into_iter().flatten() {
                    let (some, more) = first(text, left);
                    left -= some.chars().count();
                    out.push((some.to_string(), *ink));
                    if more {
                        out.push(("…".into(), Ink::Plain));
                        break;
                    }
                }
                let all = out.iter().map(|s| s.0.len()).sum();
                (out, 0..all)
            }
        }
    }

    fn row_spans(&self, at: usize, cap: usize) -> (Spans, Range<usize>) {
        let row = &self.rows[at];
        let shut = self.folded[at];
        let mark = match (row.foldable(), shut, self.icons) {
            (false, ..) => "    ",
            (true, true, false) => "[+] ",
            (true, false, false) => "[-] ",
            (true, true, true) => " \u{f0fe}  ",
            (true, false, true) => " \u{f146}  ",
        };
        let lead = format!("{}{mark}", " ".repeat(STEP * row.depth));
        let mut start = lead.len();
        let mut out = vec![(lead, Ink::Plain)];
        let summary = match row.value {
            Value::Map(0) => Some("{}".to_string()),
            Value::List(0) => Some("[]".to_string()),
            Value::Map(n) => shut.then(|| format!("{{{n}}}")),
            Value::List(n) => shut.then(|| format!("[{n}]")),
            Value::Scalar(_) => None,
        };
        let mut key_end = None;
        // what the key leaves for the value
        let mut left = cap;
        match &row.key {
            Some(key) => {
                let (some, more) = first(key, cap);
                left -= some.chars().count();
                let key = one_line(some) + if more { "…" } else { "" };
                key_end = Some(start + key.len());
                out.push((format!("{key}:"), Ink::Key));
            }
            None => out.push(("-".into(), Ink::Plain)),
        }
        let node = self.scalar_at(at);
        let value = match &node {
            Some(node) => Some(scalar(node, left)),
            None => summary.map(|s| (s, Ink::Plain)),
        };
        if let Some(value) = value {
            out.push((" ".into(), Ink::Plain));
            out.push(value);
        }
        let all: usize = out.iter().map(|s| s.0.len()).sum();
        if key_end.is_none() {
            // past the bullet and its space; an open map or list has
            // nothing after the bullet
            start = (start + 2).min(all);
        }
        let end = match node {
            Some(_) => all,
            None => key_end.unwrap_or(start),
        };
        (out, start.min(end)..end)
    }

    /// The lines there are now, as text.
    pub fn lines(&self) -> Vec<String> {
        (0..self.len())
            .map(|i| {
                let spans = self.drawn(i, usize::MAX);
                spans.into_iter().map(|(t, _)| t).collect()
            })
            .collect()
    }

    /// The line under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn typing(&self) -> bool {
        self.input.is_some()
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.input.is_some() && self.typing_key(key.code, plain) {
            return Outcome::None;
        }
        self.notice = None;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') if plain => self.unfold(),
            KeyCode::Left | KeyCode::Char('h') if plain => self.fold_or_up(),
            KeyCode::Enter | KeyCode::Char(' ') if plain => self.toggle(),
            KeyCode::Char('+' | '*') if plain => self.fold_all(false),
            KeyCode::Char('-') if plain => self.fold_all(true),
            KeyCode::Char('/') if plain => self.input = Some(String::new()),
            KeyCode::Char('n') if plain => self.again(true),
            KeyCode::Char('N') if plain => self.again(false),
            KeyCode::Char('v') if plain => {
                let at = self.document_place();
                self.revealed = (self.revealed != Some(at)).then_some(at);
            }
            KeyCode::Char('V') if plain => {
                self.reveal_all = !self.reveal_all;
                self.revealed = None;
            }
            KeyCode::Char('y') if plain => {
                return Outcome::Copy(self.copy_text(), self.copies_hidden());
            }
            KeyCode::Char('q') if plain => return Outcome::Close,
            // (the panel's table has no Esc of its own)
            KeyCode::Esc => return self.act(Some(Action::Cancel)),
            _ => return self.act(km.lookup(Context::Panel, &key)),
        }
        Outcome::None
    }

    fn act(&mut self, action: Option<Action>) -> Outcome {
        let last = self.len().saturating_sub(1);
        match action {
            Some(Action::CursorUp) => self.cursor = self.cursor.saturating_sub(1),
            Some(Action::CursorDown) => self.cursor = (self.cursor + 1).min(last),
            Some(Action::PageUp) => self.cursor = self.cursor.saturating_sub(self.page),
            Some(Action::PageDown) => self.cursor = (self.cursor + self.page).min(last),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = last,
            Some(Action::Cancel) if self.query.is_some() => self.query = None,
            Some(Action::Cancel | Action::Quit) => return Outcome::Close,
            _ => {}
        }
        Outcome::None
    }

    /// A key while a search is typed; false: it ends the input and acts.
    fn typing_key(&mut self, code: KeyCode, plain: bool) -> bool {
        match code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => {
                self.query = self.input.take().filter(|q| !q.is_empty());
                self.find(self.document_place(), true);
            }
            KeyCode::Backspace => {
                if self.input.as_mut().and_then(String::pop).is_none() {
                    self.input = None;
                }
            }
            KeyCode::Char(c) if plain && !c.is_control() => {
                if let Some(input) = self.input.as_mut() {
                    input.push(c);
                }
            }
            code => {
                let mut typing = true;
                let used = crate::toolwin::end_typing(&mut typing, code);
                if !typing {
                    self.input = None;
                }
                return used || typing;
            }
        }
        true
    }

    /// Show line of row `at`, or of what hides it.
    fn stand_on(&mut self, mut at: usize) {
        loop {
            if let Ok(i) = self.visible.binary_search(&at) {
                self.cursor = self.head.len() + i;
                return;
            }
            match self.rows[at].parent {
                Some(p) => at = p,
                None => return,
            }
        }
    }

    fn set_folded(&mut self, at: usize, shut: bool) {
        self.folded[at] = shut;
        self.lay_out();
        self.stand_on(at);
    }

    fn unfold(&mut self) {
        if let Some(at) = self.row_at(self.cursor) {
            self.set_folded(at, false);
        }
    }

    fn fold_or_up(&mut self) {
        let Some(at) = self.row_at(self.cursor) else {
            return;
        };
        if self.rows[at].foldable() && !self.folded[at] {
            self.set_folded(at, true);
        } else if let Some(p) = self.rows[at].parent {
            self.stand_on(p);
        }
    }

    fn toggle(&mut self) {
        if let Some(at) = self.row_at(self.cursor)
            && self.rows[at].foldable()
        {
            self.set_folded(at, !self.folded[at]);
        }
    }

    /// Everything open, or everything under the root shut.
    fn fold_all(&mut self, shut: bool) {
        let at = self.row_at(self.cursor);
        for (i, f) in self.folded.iter_mut().enumerate() {
            *f = shut && i > 0;
        }
        self.lay_out();
        if let Some(at) = at {
            self.stand_on(at);
        }
    }

    /// The cursor's place among all lines, the hidden ones too.
    fn document_place(&self) -> usize {
        self.row_at(self.cursor)
            .map_or(self.cursor, |at| self.head.len() + at)
    }

    fn matcher(&self) -> Option<regex::Regex> {
        let q = self.query.as_ref()?;
        regex::RegexBuilder::new(&regex::escape(q))
            .case_insensitive(true)
            .build()
            .ok()
    }

    fn again(&mut self, on: bool) {
        if self.query.is_none() {
            self.notice =
                Some(t("먼저 /로 검색어를 입력하세요", "Type a search with / first").into());
            return;
        }
        let all = self.head.len() + self.rows.len();
        let from = (self.document_place() + if on { 1 } else { all - 1 }) % all.max(1);
        self.find(from, on);
    }

    /// The first match from place `from` on (or back), going round.
    fn find(&mut self, from: usize, on: bool) {
        let Some(re) = self.matcher() else {
            return;
        };
        let heads = self.head.len();
        let all = heads + self.rows.len();
        let found = (0..all)
            .map(|i| (from + if on { i } else { all - i }) % all)
            .find(|&p| {
                let (spans, range) = match p.checked_sub(heads) {
                    None => self.marked(p, usize::MAX),
                    Some(at) => self.row_spans(at, usize::MAX),
                };
                let text: String = spans.into_iter().map(|s| s.0).collect();
                re.is_match(&text[range])
            });
        let Some(p) = found else {
            self.notice = Some(t("찾는 것이 없음", "Nothing matches").into());
            return;
        };
        let Some(at) = p.checked_sub(heads) else {
            self.cursor = p;
            return;
        };
        let mut up = self.rows[at].parent;
        while let Some(i) = up {
            self.folded[i] = false;
            up = self.rows[i].parent;
        }
        self.lay_out();
        self.stand_on(at);
    }

    /// The JSON of the node under the cursor; of all above the tree.
    fn copy_text(&self) -> String {
        self.node_of(self.row_at(self.cursor).unwrap_or(0))
            .to_json()
    }

    /// Whether something in what `y` would copy is still hidden.
    fn copies_hidden(&self) -> bool {
        let at = self.row_at(self.cursor).unwrap_or(0);
        let end = self.rows.get(at).map_or(at, |r| r.end);
        (at..end).any(|i| {
            matches!(self.rows[i].value, Value::Scalar(Node::Hidden { .. }))
                && !self.asked_for(self.head.len() + i)
        })
    }

    fn node_of(&self, at: usize) -> Node {
        let mut children = Vec::new();
        let mut i = at + 1;
        while i < self.rows[at].end {
            children.push((self.rows[i].key.clone(), self.node_of(i)));
            i = self.rows[i].end;
        }
        if let Some(node) = self.scalar_at(at) {
            return node.into_owned();
        }
        match &self.rows[at].value {
            Value::Scalar(_) => Node::Null,
            Value::List(_) => Node::List(children.into_iter().map(|c| c.1).collect()),
            Value::Map(_) => Node::Map(
                children
                    .into_iter()
                    .map(|(k, v)| (k.unwrap_or_default(), v))
                    .collect(),
            ),
        }
    }

    /// Line `line` as rows of the screen, `most` at the most; the last one
    /// ends in `…` when there was more. Each character says whether the
    /// search `re` found it.
    fn wrapped(
        &self,
        line: usize,
        width: usize,
        most: usize,
        re: Option<&regex::Regex>,
    ) -> Vec<Vec<(char, Ink, bool)>> {
        // (only so much can be shown, however long the value is)
        let (spans, range) = self.marked(line, width.saturating_mul(most).saturating_add(1));
        let whole: String = spans.iter().map(|s| s.0.as_str()).collect();
        let from = range.start;
        let hits: Vec<Range<usize>> = re
            .map(|re| {
                re.find_iter(&whole[range])
                    .map(|m| from + m.start()..from + m.end())
                    .collect()
            })
            .unwrap_or_default();
        let text = spans
            .iter()
            .flat_map(|(t, ink)| t.chars().map(move |c| (c, *ink)));
        let indent = whole.chars().take_while(|&c| c == ' ').count();
        let indent = (indent + 4).min(width / 2);
        let mut rows: Vec<Vec<(char, Ink, bool)>> = vec![Vec::new()];
        let (mut used, mut byte) = (0, 0);
        for (c, ink) in text {
            let bytes = c.len_utf8();
            // wider than the whole window: something else stands for it
            let c = if c.width().unwrap_or(0) > width {
                '…'
            } else {
                c
            };
            let w = c.width().unwrap_or(0);
            if used + w > width && used > 0 {
                if rows.len() >= most {
                    if let Some(row) = rows.last_mut() {
                        while used + 1 > width {
                            let Some((c, _, _)) = row.pop() else {
                                break;
                            };
                            used -= c.width().unwrap_or(0);
                        }
                        row.push(('…', Ink::Plain, false));
                    }
                    break;
                }
                rows.push(vec![(' ', Ink::Plain, false); indent]);
                used = indent;
            }
            if let Some(row) = rows.last_mut() {
                row.push((c, ink, hits.iter().any(|h| h.contains(&byte))));
                used += w;
            }
            byte += bytes;
        }
        rows
    }

    /// Move the top so that the cursor's line is on `body` rows.
    fn scroll(&mut self, width: usize, body: usize) {
        self.cursor = self.cursor.min(self.len().saturating_sub(1));
        self.page = body.max(1);
        self.top = self
            .top
            .clamp((self.cursor + 1).saturating_sub(self.page), self.cursor);
        let height = |v: &Self, i| v.wrapped(i, width, v.page, None).len();
        let mut used: usize = (self.top..=self.cursor).map(|i| height(self, i)).sum();
        while used > self.page && self.top < self.cursor {
            used -= height(self, self.top);
            self.top += 1;
        }
    }
}

/// The first `cap` characters of `s`, and whether there are more.
fn first(s: &str, cap: usize) -> (&str, bool) {
    match s.char_indices().nth(cap) {
        Some((end, _)) => (&s[..end], true),
        None => (s, false),
    }
}

/// A value as it is drawn; a string in quotes, so that `"true"` is not `true`.
fn scalar(node: &Node, cap: usize) -> (String, Ink) {
    match node {
        Node::Str(s) => {
            let (some, more) = first(s, cap);
            let inside = one_line(&some.replace('\\', "\\\\").replace('"', "\\\""));
            let end = if more { "…" } else { "\"" };
            (format!("\"{inside}{end}"), Ink::Str)
        }
        Node::Num(n) => (n.to_string(), Ink::Num),
        Node::Bool(b) => (b.to_string(), Ink::Atom),
        Node::Hidden { masked, .. } => (format!("\"{}\"", one_line(masked)), Ink::Str),
        _ => ("null".into(), Ink::Atom),
    }
}

pub fn hint(width: usize) -> String {
    let items = [
        (1, "Enter".into(), t("접기/펴기", "fold")),
        (5, "← →".into(), t("접기 펴기", "close/open")),
        (3, "+ -".into(), t("모두", "all")),
        (2, "/".into(), t("검색", "find")),
        (6, "n N".into(), t("다음", "next")),
        (4, "y".into(), t("JSON 복사", "copy JSON")),
        (4, "v V".into(), t("가린 값 보기", "show hidden")),
        (7, "f".into(), t("전체", "full")),
        (0, "Esc".into(), t("목록", "back")),
    ];
    crate::toolwin::hint_line(&items, width, true)
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    view: &mut FoldView,
    theme: &Theme,
    title: &str,
    hint: &str,
) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bg = theme.preview_bg;
    let base = Style::default().fg(theme.fg).bg(bg);
    let border = Style::default()
        .fg(theme.border_active)
        .bg(bg)
        .add_modifier(Modifier::BOLD);
    let title = crate::ui::fit_width(
        &format!(" {} ", one_line(title)),
        usize::from(area.width).saturating_sub(2),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(title.trim_end().to_string())
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    spots::note(inner, Spot::Turns);
    let w = usize::from(inner.width);
    let body = usize::from(inner.height) - 1;
    view.scroll(w, body);
    let re = view.matcher();
    let found = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let cursor = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let mut lines: Vec<Line> = Vec::with_capacity(inner.height.into());
    let mut at = view.top;
    while lines.len() < body && at < view.len() {
        for row in view.wrapped(at, w, body - lines.len(), re.as_ref()) {
            let mut spans: Vec<Span> = Vec::new();
            let mut used = 0;
            for (c, ink, hit) in row {
                let style = if at == view.cursor {
                    cursor
                } else if hit {
                    found
                } else {
                    ink.style(theme, bg)
                };
                used += c.width().unwrap_or(0);
                match spans.last_mut() {
                    Some(last) if last.style == style => last.content.to_mut().push(c),
                    _ => spans.push(Span::styled(c.to_string(), style)),
                }
            }
            let pad = " ".repeat(w.saturating_sub(used));
            spans.push(Span::styled(
                pad,
                if at == view.cursor { cursor } else { base },
            ));
            lines.push(Line::from(spans));
        }
        at += 1;
    }
    while lines.len() < body {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = match (&view.input, &view.notice) {
        (Some(input), _) => crate::ui::typing_foot(
            " /",
            &sanitize(input),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        ),
        (None, Some(n)) => format!(" {n} · {hint}"),
        (None, None) => format!(" {hint}"),
    };
    lines.push(Line::styled(crate::ui::fit_width(&foot, w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    const DOC: &str = r#"{
        "Id": "abc",
        "State": {"Running": true, "Pid": 42, "Error": "", "Health": {"Log": ["한글 ok", "needle here", 3.5]}},
        "Args": ["-g", "daemon off;"],
        "Zed": null,
        "Empty": {},
        "Alpha": [{"b": 1, "a": 2, "c": 3}]
    }"#;

    fn node(s: &str) -> Node {
        serde_json::from_str(s).unwrap()
    }

    fn view() -> FoldView {
        let head = vec![vec![("ID: ".into(), Ink::Bold), ("abc".into(), Ink::Plain)]];
        FoldView::new(head, "Full details", node(DOC)).unwrap()
    }

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn press(v: &mut FoldView, code: KeyCode) -> Outcome {
        v.key(KeyEvent::new(code, KeyModifiers::NONE), &km())
    }

    fn ch(v: &mut FoldView, c: char) -> Outcome {
        press(v, KeyCode::Char(c))
    }

    fn type_search(v: &mut FoldView, text: &str) {
        ch(v, '/');
        assert!(v.typing());
        for c in text.chars() {
            ch(v, c);
        }
        press(v, KeyCode::Enter);
        assert!(!v.typing());
    }

    fn at(v: &FoldView) -> String {
        v.lines()[v.cursor()].clone()
    }

    fn go(v: &mut FoldView, line: &str) {
        press(v, KeyCode::Home);
        for _ in 0..v.lines().len() {
            if at(v).trim() == line {
                return;
            }
            press(v, KeyCode::Down);
        }
        panic!("no line {line:?} in {:#?}", v.lines());
    }

    const CLOSED: [&str; 8] = [
        "ID: abc",
        "[-] Full details:",
        r#"      Id: "abc""#,
        "  [+] State: {4}",
        "  [-] Args:",
        r#"        - "-g""#,
        r#"        - "daemon off;""#,
        "      Zed: null",
    ];

    #[test]
    fn the_keys_keep_the_order_of_the_document_and_go_back_to_json() {
        let n = node(r#"{"z":1,"a":{"y":[true,null,-2,2.5,"q\"\n"],"b":{}},"m":[]}"#);
        let json = n.to_json();
        assert_eq!(node(&json), n);
        assert!(json.find("\"z\"") < json.find("\"a\""), "{json}");
        assert!(json.find("\"y\"") < json.find("\"b\""), "{json}");
        assert!(
            json.contains("\"z\": 1") && json.contains("\"m\": []"),
            "{json}"
        );
    }

    #[test]
    fn the_top_is_open_and_what_is_under_it_folded_but_for_the_very_small() {
        let lines = view().lines();
        assert_eq!(lines[..8], CLOSED, "{lines:#?}");
        assert_eq!(lines[8..], ["      Empty: {}", "  [+] Alpha: [1]"]);
    }

    #[test]
    fn right_and_l_unfold_left_and_h_fold_then_go_to_the_parent() {
        for (open, shut) in [
            (KeyCode::Right, KeyCode::Left),
            (KeyCode::Char('l'), KeyCode::Char('h')),
        ] {
            let mut v = view();
            go(&mut v, "[+] State: {4}");
            press(&mut v, open);
            assert_eq!(at(&v), "  [-] State:");
            assert!(v.lines().iter().any(|l| l.trim() == "Running: true"));
            assert!(v.lines().iter().any(|l| l.trim() == "Error: \"\""));
            assert!(v.lines().iter().any(|l| l.trim() == "[+] Health: {1}"));
            go(&mut v, "Pid: 42");
            press(&mut v, shut);
            assert_eq!(at(&v), "  [-] State:", "a scalar: to the parent");
            press(&mut v, shut);
            assert_eq!(at(&v), "  [+] State: {4}", "open: folds");
            press(&mut v, shut);
            assert_eq!(at(&v), "[-] Full details:", "folded: to the parent");
        }
    }

    #[test]
    fn enter_and_space_toggle_and_a_list_item_folds_too() {
        let mut v = view();
        go(&mut v, "[+] Alpha: [1]");
        press(&mut v, KeyCode::Enter);
        assert!(
            v.lines().iter().any(|l| l.trim() == "[+] - {3}"),
            "{:#?}",
            v.lines()
        );
        go(&mut v, "[+] - {3}");
        ch(&mut v, ' ');
        let lines = v.lines();
        let keys: Vec<&str> = lines[lines.len() - 3..].iter().map(|l| l.trim()).collect();
        assert_eq!(keys, ["b: 1", "a: 2", "c: 3"]);
        go(&mut v, "[-] Alpha:");
        ch(&mut v, ' ');
        assert_eq!(at(&v), "  [+] Alpha: [1]");
    }

    #[test]
    fn plus_and_star_unfold_all_and_minus_folds_all_but_the_root() {
        for all in ['+', '*'] {
            let mut v = view();
            ch(&mut v, all);
            assert!(v.lines().iter().any(|l| l.trim() == r#"- "needle here""#));
            assert!(
                !v.lines().iter().any(|l| l.contains("[+]")),
                "{:#?}",
                v.lines()
            );
            go(&mut v, r#"- "needle here""#);
            ch(&mut v, '-');
            assert_eq!(
                at(&v).trim(),
                "[+] State: {4}",
                "the cursor goes to what hid its line"
            );
            assert!(v.lines().iter().any(|l| l.trim() == "[+] Args: [2]"));
            assert!(v.lines().iter().any(|l| l.trim() == "[-] Full details:"));
        }
    }

    #[test]
    fn a_search_unfolds_the_way_to_its_match_and_n_goes_round() {
        let mut v = view();
        type_search(&mut v, "NEEDLE");
        assert_eq!(at(&v).trim(), r#"- "needle here""#);
        assert!(v.lines().iter().any(|l| l.trim() == "[-] Health:"));
        ch(&mut v, 'n');
        assert_eq!(at(&v).trim(), r#"- "needle here""#, "the only one");
        type_search(&mut v, "a");
        let first = v.cursor();
        ch(&mut v, 'n');
        assert_ne!(v.cursor(), first);
        ch(&mut v, 'N');
        assert_eq!(v.cursor(), first);
    }

    #[test]
    fn esc_ends_the_input_then_the_search_then_the_view() {
        let mut v = view();
        ch(&mut v, '/');
        ch(&mut v, 'q');
        press(&mut v, KeyCode::Esc);
        assert!(!v.typing());
        type_search(&mut v, "State");
        assert_eq!(press(&mut v, KeyCode::Esc), Outcome::None);
        assert_eq!(press(&mut v, KeyCode::Esc), Outcome::Close);
        assert_eq!(ch(&mut v, 'q'), Outcome::Close);
    }

    #[test]
    fn y_copies_the_node_under_the_cursor_and_the_top_copies_all() {
        let mut v = view();
        let all = Outcome::Copy(node(DOC).to_json(), false);
        assert_eq!(ch(&mut v, 'y'), all, "a line above the tree");
        go(&mut v, "[-] Full details:");
        assert_eq!(ch(&mut v, 'y'), all);
        go(&mut v, "[-] Args:");
        let args = node(DOC).get("Args").unwrap().to_json();
        assert_eq!(ch(&mut v, 'y'), Outcome::Copy(args, false));
        go(&mut v, r#"Id: "abc""#);
        assert_eq!(ch(&mut v, 'y'), Outcome::Copy("\"abc\"".into(), false));
    }

    #[test]
    fn a_new_line_or_an_escape_in_a_string_stays_on_its_line() {
        let v = FoldView::new(vec![], "x", node(r#"{"k\n":"a\nb\u001b[31m"}"#)).unwrap();
        assert_eq!(v.lines()[1], r#"      k\n: "a\nb?[31m""#);
    }

    // ---- drawing

    fn draw(v: &mut FoldView, w: u16, h: u16) -> (Vec<String>, ratatui::buffer::Buffer) {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), v, &theme, "title", &hint(usize::from(w))))
            .unwrap();
        let buf = t.backend().buffer().clone();
        let rows = (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .collect();
        (rows, buf)
    }

    #[test]
    fn the_view_draws_folded_and_unfolded_nodes() {
        let mut v = view();
        let (rows, buf) = draw(&mut v, 40, 14);
        assert!(rows[0].contains("title"), "{rows:#?}");
        let body: Vec<String> = rows[1..11]
            .iter()
            .map(|r| r.trim_matches('│').trim_end().to_string())
            .collect();
        let mut want: Vec<&str> = CLOSED.to_vec();
        want.extend(["      Empty: {}", "  [+] Alpha: [1]"]);
        assert_eq!(body, want);
        assert!(rows[12].contains("Esc"), "the hint: {rows:#?}");
        let theme = crate::theme::builtin("mdir").unwrap();
        assert_eq!(buf[(1, 1)].bg, theme.cursor_bg, "the cursor line");
    }

    #[test]
    fn the_visible_rows_follow_from_what_is_folded() {
        let v = view();
        let all = vec![false; v.rows.len()];
        assert_eq!(
            visible(&v.rows, &all),
            (0..v.rows.len()).collect::<Vec<_>>()
        );
        let mut shut = all.clone();
        shut[0] = true;
        assert_eq!(visible(&v.rows, &shut), [0]);
        // a fold on a scalar hides nothing
        shut = all;
        shut[1] = true;
        assert_eq!(visible(&v.rows, &shut).len(), v.rows.len());
    }

    #[test]
    fn keys_strings_numbers_and_atoms_have_their_colours() {
        let head = vec![vec![("  k:".into(), Ink::LabelKey)]];
        let mut v = FoldView::new(head, "r", node(DOC)).unwrap();
        ch(&mut v, '+');
        // (the cursor's line has the cursor's colours)
        press(&mut v, KeyCode::Down);
        let (rows, buf) = draw(&mut v, 40, 34);
        let theme = crate::theme::builtin("mdir").unwrap();
        let fg = |line: &str, piece: &str| {
            let (y, row) = (rows.iter().enumerate())
                .find(|(_, r)| r.contains(line))
                .unwrap_or_else(|| panic!("no {line:?}: {rows:#?}"));
            let x = row[..row.find(piece).unwrap()].chars().count();
            buf[(x as u16, y as u16)].fg
        };
        assert_eq!(fg("Pid: 42", "Pid"), theme.symlink);
        assert_eq!(fg("Pid: 42", "42"), theme.selected);
        assert_eq!(fg("Id:", "abc"), theme.exec);
        assert_eq!(fg("Error:", "\"\""), theme.exec);
        assert_eq!(fg("Running: true", "true"), theme.favorite);
        assert_eq!(fg("Zed: null", "null"), theme.favorite);
        assert_eq!(fg("- 3.5", "3.5"), theme.selected);
        assert_eq!(fg("  k:", "k:"), theme.selected);
        assert!(
            rows.iter().any(|r| r.contains("- \"한글 ok\"")),
            "{rows:#?}"
        );
    }

    #[test]
    fn a_long_line_wraps_and_the_cursor_stays_in_sight() {
        let long = format!(r#"{{"p":"{}END"}}"#, "x".repeat(60));
        let mut v = FoldView::new(vec![], "r", node(&long)).unwrap();
        let (rows, _) = draw(&mut v, 30, 8);
        assert!(rows.iter().any(|r| r.contains("END")), "{rows:#?}");
        let mut v = view();
        ch(&mut v, '+');
        press(&mut v, KeyCode::End);
        let (rows, _) = draw(&mut v, 30, 6);
        assert!(rows.iter().any(|r| r.contains("c: 3")), "{rows:#?}");
    }

    #[test]
    fn nerd_icons_are_the_folder_tree_s() {
        let mut v = view();
        v.icons = true;
        assert!(
            v.lines()
                .iter()
                .any(|l| l.contains(" \u{f0fe}  State: {4}"))
        );
        assert!(v.lines().iter().any(|l| l.contains(" \u{f146}  Args:")));
    }

    #[test]
    fn small_sizes_do_not_panic_and_every_ink_can_be_read_on_every_theme() {
        for (w, h) in [(0, 0), (1, 1), (2, 3), (5, 4), (12, 2)] {
            draw(&mut view(), w, h);
        }
        for name in crate::theme::builtin_names() {
            let theme = crate::theme::builtin(name).unwrap();
            for theme in [theme.to_256(), theme] {
                for ink in Ink::ALL {
                    let s = ink.style(&theme, theme.preview_bg);
                    let ratio = crate::compare_view::contrast(s.fg.unwrap(), theme.preview_bg);
                    let plain = crate::compare_view::contrast(theme.fg, theme.preview_bg);
                    if let (Some(r), Some(p)) = (ratio, plain) {
                        assert!(r >= p.min(3.0), "{name} {ink:?}: {r:.1}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_string_is_told_from_a_value_without_colour() {
        let v = FoldView::new(
            vec![],
            "r",
            node(r#"{"a":"true","b":true,"c":"5","d":"q\"\\"}"#),
        )
        .unwrap();
        assert_eq!(
            v.lines()[1..],
            [
                r#"      a: "true""#,
                "      b: true",
                r#"      c: "5""#,
                r#"      d: "q\"\\""#
            ]
        );
    }

    #[test]
    fn a_very_long_value_costs_no_more_than_what_is_drawn() {
        let long = format!(
            r#"{{"{k}":"{v}"}}"#,
            k = "k".repeat(10_000),
            v = "x".repeat(100_000)
        );
        let v = FoldView::new(
            vec![vec![("h".repeat(10_000), Ink::Plain)]],
            "r",
            node(&long),
        )
        .unwrap();
        for line in 0..3 {
            let n: usize = v.drawn(line, 200).iter().map(|s| s.0.chars().count()).sum();
            assert!(n <= 220, "line {line}: {n}");
        }
    }

    #[test]
    fn a_line_taller_than_the_page_is_cut_with_a_mark_and_copied_whole() {
        let long = format!(r#"{{"p":"{}END","q":1}}"#, "x".repeat(2000));
        let mut v = FoldView::new(vec![], "r", node(&long)).unwrap();
        press(&mut v, KeyCode::Down);
        // tall, then shrunk
        for h in [20, 8, 4] {
            let (rows, _) = draw(&mut v, 30, h);
            let last = rows[usize::from(h) - 3].trim_end_matches('│').trim_end();
            assert!(last.ends_with('…'), "{h}: {rows:#?}");
            assert!(rows.iter().any(|r| r.contains("p: \"x")), "{h}: {rows:#?}");
            assert!(!rows.iter().any(|r| r.contains("END")), "{rows:#?}");
        }
        assert!(matches!(ch(&mut v, 'y'), Outcome::Copy(t, _) if t.contains("END")));
        press(&mut v, KeyCode::Down);
        let (rows, _) = draw(&mut v, 30, 8);
        assert!(rows.iter().any(|r| r.contains("q: 1")), "{rows:#?}");
    }

    #[test]
    fn only_what_the_search_looks_at_is_marked() {
        let mut v =
            FoldView::new(vec![], "r", node(r#"{"a":"z","b-":["-x","q"],"c":"-y"}"#)).unwrap();
        type_search(&mut v, "-");
        press(&mut v, KeyCode::Home);
        let (rows, buf) = draw(&mut v, 40, 10);
        let theme = crate::theme::builtin("mdir").unwrap();
        press(&mut v, KeyCode::Down);
        let marked = |line: &str, piece: &str| {
            let (y, row) = (rows.iter().enumerate())
                .find(|(_, r)| r.contains(line))
                .unwrap_or_else(|| panic!("no {line:?}: {rows:#?}"));
            let x = row[..row.find(piece).unwrap()].chars().count();
            buf[(x as u16, y as u16)].bg == theme.status_bg
        };
        assert!(marked("c: ", "-y"));
        assert!(marked(r#"- "-x""#, "-x"));
        assert!(marked("b-:", "-:"));
        assert!(!marked(r#"- "-x""#, "- "), "a list bullet");
        assert!(!marked("b-:", "-]"), "a fold mark");
    }

    #[test]
    fn more_entries_than_the_limit_are_refused_with_the_reason() {
        let n = node("[1,[2,3]]");
        assert!(FoldView::with_limit(vec![], "r", n.clone(), 5).is_ok());
        let why = FoldView::with_limit(vec![], "r", n, 4)
            .err()
            .expect("too many");
        assert!(why.contains('4'), "{why}");
    }

    fn secret() -> FoldView {
        let hidden = |key: &str, value: &str| Node::Hidden {
            masked: format!("{key}=••••••••"),
            real: Box::new(Node::Str(format!("{key}={value}"))),
        };
        let env = Node::List(vec![hidden("A", "hunter2"), hidden("B", "swordfish")]);
        let head = vec![vec![("cmd ••••".into(), Ink::Plain)]];
        let mut v = FoldView::new(head, "r", Node::Map(vec![("Env".into(), env)])).unwrap();
        v.hide_head(0, vec![("cmd opensesame".into(), Ink::Plain)]);
        v
    }

    fn shown(v: &FoldView) -> String {
        v.lines().join("\n")
    }

    fn copied(v: &mut FoldView) -> (String, bool) {
        match ch(v, 'y') {
            Outcome::Copy(text, hidden) => (text, hidden),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hidden_values_are_not_searched_or_copied_until_asked() {
        let mut v = secret();
        assert!(!shown(&v).contains("hunter2"), "{}", shown(&v));
        type_search(&mut v, "hunter2");
        assert_eq!(v.cursor(), 0, "a hit would give it away");
        type_search(&mut v, "A=");
        assert!(at(&v).contains("A=••••••••"), "{}", at(&v));
        let (text, hidden) = copied(&mut v);
        assert!(hidden && text == "\"A=••••••••\"", "{text}");
        press(&mut v, KeyCode::Home);
        let (all, hidden) = copied(&mut v);
        assert!(
            hidden && !all.contains("hunter2") && !all.contains("swordfish"),
            "{all}"
        );
    }

    #[test]
    fn v_shows_the_value_under_the_cursor_and_big_v_all_of_them() {
        let mut v = secret();
        type_search(&mut v, "A=");
        ch(&mut v, 'v');
        assert!(shown(&v).contains("A=hunter2") && !shown(&v).contains("swordfish"));
        assert_eq!(copied(&mut v), ("\"A=hunter2\"".into(), false));
        ch(&mut v, 'v');
        assert!(!shown(&v).contains("hunter2"), "and hides it again");
        ch(&mut v, 'V');
        let all = shown(&v);
        assert!(
            all.contains("hunter2") && all.contains("swordfish") && all.contains("opensesame"),
            "{all}"
        );
        press(&mut v, KeyCode::Home);
        let (all, hidden) = copied(&mut v);
        assert!(!hidden && all.contains("swordfish"), "{all}");
        ch(&mut v, 'V');
        assert!(!shown(&v).contains("swordfish"));
        press(&mut v, KeyCode::Home);
        ch(&mut v, 'v');
        assert!(shown(&v).contains("opensesame"), "the line above the tree");
    }

    #[test]
    fn a_wide_character_in_a_one_column_window_stays_inside() {
        let v = FoldView::new(vec![], "한글", node(r#"{"키":"값"}"#)).unwrap();
        for line in 0..2 {
            for row in v.wrapped(line, 1, 50, None) {
                let w: usize = row.iter().map(|c| c.0.width().unwrap_or(0)).sum();
                assert!(w <= 1, "{row:?}");
            }
        }
    }

    #[test]
    fn a_match_that_a_wrap_splits_is_marked_on_both_rows() {
        let mut v = FoldView::new(vec![], "r", node(r#"{"p":"aaaaaaaaaNEEDLEbbb"}"#)).unwrap();
        type_search(&mut v, "NEEDLE");
        press(&mut v, KeyCode::Home);
        let (rows, buf) = draw(&mut v, 24, 10);
        let theme = crate::theme::builtin("mdir").unwrap();
        let marked: String = (1..9)
            .flat_map(|y| (1..23).map(move |x| (x, y)))
            .filter(|&at| buf[at].bg == theme.status_bg && at.1 < 8)
            .map(|at| buf[at].symbol().to_string())
            .collect();
        assert_eq!(marked, "NEEDLE", "{rows:#?}");
    }

    #[test]
    fn a_search_goes_over_an_open_map_inside_a_list() {
        let doc = node(r#"{"p":[{"a":1,"b":2}]}"#);
        let mut v = FoldView::new(vec![], "r", doc).unwrap();
        press(&mut v, KeyCode::Down);
        press(&mut v, KeyCode::Right);
        type_search(&mut v, "absent");
        type_search(&mut v, "a");
        draw(&mut v, 40, 10);
        assert_eq!(at(&v).trim(), "a: 1");
    }
}
