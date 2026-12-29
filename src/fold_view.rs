//! A read-only tree of maps and lists that folds and unfolds (HDIR-515),
//! like jless: the model keeps the document's order, the visible lines are a
//! pure function of what is folded, and the drawing wraps long lines. It
//! knows nothing about where the tree came from.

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
    Copy(String),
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

pub struct FoldView {
    /// Fold marks as Nerd Font squares, as in the folder tree.
    pub icons: bool,
    head: Vec<Spans>,
    rows: Vec<Row>,
    folded: Vec<bool>,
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
    /// tree's root.
    pub fn new(head: Vec<Spans>, label: &str, root: Node) -> Self {
        let (mut rows, mut folded) = (Vec::new(), Vec::new());
        flatten(&mut rows, &mut folded, Some(label.into()), root, 0, None);
        let mut v = Self {
            icons: false,
            head,
            rows,
            folded,
            visible: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            input: None,
            query: None,
            notice: None,
        };
        v.lay_out();
        v
    }

    /// Drop the tree: the lines above it are all there is (a message).
    pub(crate) fn only_head(&mut self) {
        self.rows.clear();
        self.folded.clear();
        self.visible.clear();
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

    fn spans(&self, line: usize) -> Spans {
        let Some(at) = self.row_at(line) else {
            return self.head.get(line).cloned().unwrap_or_default();
        };
        let row = &self.rows[at];
        let shut = self.folded[at];
        let mark = match (row.foldable(), shut, self.icons) {
            (false, ..) => "    ",
            (true, true, false) => "[+] ",
            (true, false, false) => "[-] ",
            (true, true, true) => " \u{f0fe}  ",
            (true, false, true) => " \u{f146}  ",
        };
        let mut out = vec![(
            format!("{}{mark}", " ".repeat(STEP * row.depth)),
            Ink::Plain,
        )];
        let summary = match row.value {
            Value::Map(0) => Some("{}".to_string()),
            Value::List(0) => Some("[]".to_string()),
            Value::Map(n) => shut.then(|| format!("{{{n}}}")),
            Value::List(n) => shut.then(|| format!("[{n}]")),
            Value::Scalar(_) => None,
        };
        match &row.key {
            Some(key) => out.push((format!("{}:", one_line(key)), Ink::Key)),
            None => out.push(("-".into(), Ink::Plain)),
        }
        let value = match &row.value {
            Value::Scalar(node) => Some(scalar(node)),
            _ => summary.map(|s| (s, Ink::Plain)),
        };
        if let Some(value) = value {
            out.push((" ".into(), Ink::Plain));
            out.push(value);
        }
        out
    }

    /// The lines there are now, as text.
    pub fn lines(&self) -> Vec<String> {
        (0..self.len())
            .map(|i| self.spans(i).into_iter().map(|(t, _)| t).collect())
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
            KeyCode::Char('y') if plain => return Outcome::Copy(self.copy_text()),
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
            .find(|&p| match p.checked_sub(heads) {
                None => re.is_match(
                    &self.head[p]
                        .iter()
                        .map(|s| s.0.as_str())
                        .collect::<String>(),
                ),
                Some(at) => re.is_match(&searched(&self.rows[at])),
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

    fn node_of(&self, at: usize) -> Node {
        let mut children = Vec::new();
        let mut i = at + 1;
        while i < self.rows[at].end {
            children.push((self.rows[i].key.clone(), self.node_of(i)));
            i = self.rows[i].end;
        }
        match &self.rows[at].value {
            Value::Scalar(n) => n.clone(),
            Value::List(_) => Node::List(children.into_iter().map(|c| c.1).collect()),
            Value::Map(_) => Node::Map(
                children
                    .into_iter()
                    .map(|(k, v)| (k.unwrap_or_default(), v))
                    .collect(),
            ),
        }
    }

    /// Line `line` as rows of the screen, `most` at the most.
    fn wrapped(&self, line: usize, width: usize, most: usize) -> Vec<Vec<(char, Ink)>> {
        let spans = self.spans(line);
        let text = spans
            .iter()
            .flat_map(|(t, ink)| t.chars().map(move |c| (c, *ink)));
        let indent = spans
            .iter()
            .flat_map(|(t, _)| t.chars())
            .take_while(|&c| c == ' ')
            .count();
        let indent = (indent + 4).min(width / 2);
        let mut rows = vec![Vec::new()];
        let mut used = 0;
        for (c, ink) in text {
            let w = c.width().unwrap_or(0);
            if used + w > width && used > 0 {
                if rows.len() >= most {
                    break;
                }
                rows.push(vec![(' ', Ink::Plain); indent]);
                used = indent;
            }
            if let Some(row) = rows.last_mut() {
                row.push((c, ink));
                used += w;
            }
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
        let height = |v: &Self, i| v.wrapped(i, width, v.page).len();
        let mut used: usize = (self.top..=self.cursor).map(|i| height(self, i)).sum();
        while used > self.page && self.top < self.cursor {
            used -= height(self, self.top);
            self.top += 1;
        }
    }
}

/// The key and the value, as a search sees them.
fn searched(row: &Row) -> String {
    let key = row.key.as_deref().map(one_line);
    let value = match &row.value {
        Value::Scalar(n) => Some(scalar(n).0),
        _ => None,
    };
    match (key, value) {
        (Some(k), Some(v)) => format!("{k}: {v}"),
        (k, v) => k.or(v).unwrap_or_default(),
    }
}

fn scalar(node: &Node) -> (String, Ink) {
    match node {
        Node::Str(s) if s.is_empty() => ("\"\"".into(), Ink::Str),
        Node::Str(s) => (one_line(s), Ink::Str),
        Node::Num(n) => (n.to_string(), Ink::Num),
        Node::Bool(b) => (b.to_string(), Ink::Atom),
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
        for row in view.wrapped(at, w, body - lines.len()) {
            let text: String = row.iter().map(|c| c.0).collect();
            let hits: Vec<_> = re
                .as_ref()
                .map(|re| re.find_iter(&text).map(|m| m.range()).collect())
                .unwrap_or_default();
            let mut spans: Vec<Span> = Vec::new();
            let (mut byte, mut used) = (0, 0);
            for (c, ink) in row {
                let style = if at == view.cursor {
                    cursor
                } else if hits.iter().any(|h| h.contains(&byte)) {
                    found
                } else {
                    ink.style(theme, bg)
                };
                byte += c.len_utf8();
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
        FoldView::new(head, "Full details", node(DOC))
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
        "      Id: abc",
        "  [+] State: {4}",
        "  [-] Args:",
        "        - -g",
        "        - daemon off;",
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
            assert!(v.lines().iter().any(|l| l.trim() == "- needle here"));
            assert!(
                !v.lines().iter().any(|l| l.contains("[+]")),
                "{:#?}",
                v.lines()
            );
            go(&mut v, "- needle here");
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
        assert_eq!(at(&v).trim(), "- needle here");
        assert!(v.lines().iter().any(|l| l.trim() == "[-] Health:"));
        ch(&mut v, 'n');
        assert_eq!(at(&v).trim(), "- needle here", "the only one");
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
        let all = Outcome::Copy(node(DOC).to_json());
        assert_eq!(ch(&mut v, 'y'), all, "a line above the tree");
        go(&mut v, "[-] Full details:");
        assert_eq!(ch(&mut v, 'y'), all);
        go(&mut v, "[-] Args:");
        let args = node(DOC).get("Args").unwrap().to_json();
        assert_eq!(ch(&mut v, 'y'), Outcome::Copy(args));
        go(&mut v, "Id: abc");
        assert_eq!(ch(&mut v, 'y'), Outcome::Copy("\"abc\"".into()));
    }

    #[test]
    fn a_new_line_or_an_escape_in_a_string_stays_on_its_line() {
        let v = FoldView::new(vec![], "x", node(r#"{"k\n":"a\nb\u001b[31m"}"#));
        assert_eq!(v.lines()[1], "      k\\n: a\\nb?[31m");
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
        let mut v = FoldView::new(head, "r", node(DOC));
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
        assert_eq!(fg("Id: abc", "abc"), theme.exec);
        assert_eq!(fg("Error:", "\"\""), theme.exec);
        assert_eq!(fg("Running: true", "true"), theme.favorite);
        assert_eq!(fg("Zed: null", "null"), theme.favorite);
        assert_eq!(fg("- 3.5", "3.5"), theme.selected);
        assert_eq!(fg("  k:", "k:"), theme.selected);
        assert!(rows.iter().any(|r| r.contains("- 한글 ok")), "{rows:#?}");
    }

    #[test]
    fn a_long_line_wraps_and_the_cursor_stays_in_sight() {
        let long = format!(r#"{{"p":"{}END"}}"#, "x".repeat(60));
        let mut v = FoldView::new(vec![], "r", node(&long));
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
}
