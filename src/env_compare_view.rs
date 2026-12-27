//! The full-screen comparison of two `.env` files by variable (HDIR-441):
//! both are read on a worker thread; this holds what came, the cursor and what
//! is revealed, and draws it. Nothing here writes or copies: `>` and `<` give
//! the question and the change for the app to run.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::compare_view::{sanitize, sanitize_fit};
use crate::env_compare::{self, Cell, Flaws, How, Kind, Row};
use crate::env_guard::{is_env_filename, is_secret_env_name};
use crate::env_run::ContentHash;
use crate::env_view::{Change, Verb};
use crate::envfile::{EnvDoc, MASK};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::search_view::clean;
use crate::session::RemoteSession;
use crate::spots::{self, Spot};
use crate::theme::Theme;
use crate::ui::fit_width;
use crate::{env_run, remote_ops};

/// Where one side is read from.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    /// `None`: this computer.
    pub session: Option<Arc<RemoteSession>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    Help,
    /// `r`
    ReadAgain,
    /// `>` (`right`) or `<`: the variable under the cursor to that side.
    Move {
        right: bool,
    },
}

/// What is asked before a variable goes to the other file (never a value).
#[derive(Debug)]
pub struct Question {
    pub title: String,
    pub message: Vec<String>,
    /// The lines that are cut in the middle when too long: names and paths.
    pub cut: Vec<usize>,
    pub change: Change,
}

/// A file as it was read.
struct Read {
    doc: EnvDoc,
    /// Of the bytes: a target is written only while it is still these.
    hash: ContentHash,
    /// No value ever goes into it.
    template: bool,
    /// The local file itself, behind any links.
    real: Option<PathBuf>,
}

/// Never the text.
impl std::fmt::Debug for Read {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Read")
    }
}

/// What the worker read.
struct Report {
    rows: Vec<Row>,
    flaws: [Flaws; 2],
    sides: [Read; 2],
}

/// Never a text of the files.
impl std::fmt::Debug for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Report({} rows)", self.rows.len())
    }
}

impl Report {
    fn new(left: Read, right: Read) -> Report {
        Report {
            rows: env_compare::compare(&left.doc, &right.doc),
            flaws: [
                env_compare::flaws(&left.doc),
                env_compare::flaws(&right.doc),
            ],
            sides: [left, right],
        }
    }

    fn count(&self, kind: Kind) -> usize {
        self.rows.iter().filter(|r| r.kind == kind).count()
    }
}

enum State {
    Reading(Receiver<Result<Report, Vec<String>>>),
    Failed(Vec<String>),
    Ready(Box<Report>),
}

/// Whether `S` of the `.env` window would take the file for a template. A link
/// is one too when the file it points to is.
fn is_template(source: &Source) -> bool {
    let name = |path: &Path| {
        let name = path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    };
    !is_secret_env_name(&name(&source.path))
        || source.session.is_none()
            && std::fs::canonicalize(&source.path).is_ok_and(|real| {
                let real = name(&real);
                is_env_filename(&real) && !is_secret_env_name(&real)
            })
}

/// One side, or why it is refused.
fn load(source: &Source) -> Result<Read, String> {
    let bytes = match &source.session {
        Some(s) => remote_ops::read_whole(s, &source.path, env_run::MAX_BYTES)?
            .ok_or_else(env_run::too_large)?,
        None => env_run::read_bytes(&source.path)?
            .ok_or_else(|| crate::tr!("파일 없음", "File not found"))?,
    };
    let hash = ContentHash::of(&bytes);
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .map(|text| Read {
            doc: EnvDoc::parse(&text),
            hash,
            template: is_template(source),
            real: (source.session.is_none())
                .then(|| std::fs::canonicalize(&source.path).ok())
                .flatten(),
        })
        .ok_or_else(|| t("텍스트(UTF-8) 파일이 아님", "Not a text (UTF-8) file").into())
}

fn label(source: &Source) -> String {
    match &source.session {
        Some(s) => clean(&format!("{}:{}", s.name, source.path.display())),
        None => clean(&crate::ui::tilde_path(&source.path)),
    }
}

/// Both at once; the answer goes nowhere when nobody waits any more.
fn read(sources: [Source; 2], labels: [String; 2]) -> State {
    let (tx, rx) = mpsc::channel();
    let started = std::thread::Builder::new()
        .name("hdir-env-compare".into())
        .spawn(move || {
            let [left, right] = &sources;
            let (a, b) = std::thread::scope(|scope| {
                let other = scope.spawn(|| load(right));
                (load(left), other.join())
            });
            let b = b.unwrap_or_else(|_| Err(stopped()));
            let result = match (a, b) {
                (Ok(a), Ok(b)) => Ok(Report::new(a, b)),
                (a, b) => Err([a.err(), b.err()]
                    .into_iter()
                    .zip(&labels)
                    .filter_map(|(why, name)| Some(format!("{name}: {}", clean(&why?))))
                    .collect()),
            };
            let _ = tx.send(result);
        });
    match started {
        Ok(_) => State::Reading(rx),
        Err(e) => State::Failed(vec![e.to_string()]),
    }
}

fn stopped() -> String {
    t("비교 작업이 중단됨", "The compare worker stopped").into()
}

pub struct EnvCompareView {
    /// `None`: made from texts, nothing to read again.
    sources: Option<[Source; 2]>,
    labels: [String; 2],
    state: State,
    mask: bool,
    /// All values are shown, but for those of `turned`.
    show_all: bool,
    /// Names shown (or hidden) against `show_all`.
    turned: HashSet<String>,
    /// What `a` has chosen; else the same ones hide when something differs.
    show_same: Option<bool>,
    filter: String,
    typing: bool,
    /// The row under the cursor, by name: it stays through `a` and `r`.
    cursor: String,
    /// Its index among the rows shown, for when the name is gone.
    at: usize,
    scroll: usize,
    /// The name just written: listed though it is the same now.
    kept: Option<String>,
    /// Rows of the list at the last draw.
    body_h: usize,
}

/// Never a text of the files.
impl std::fmt::Debug for EnvCompareView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match &self.state {
            State::Reading(_) => "reading".to_string(),
            State::Failed(_) => "failed".to_string(),
            State::Ready(r) => format!("{} rows", r.rows.len()),
        };
        write!(f, "EnvCompareView({state})")
    }
}

impl EnvCompareView {
    fn new(labels: [String; 2], state: State, mask: bool) -> EnvCompareView {
        EnvCompareView {
            sources: None,
            labels,
            state,
            mask,
            show_all: !mask,
            turned: HashSet::new(),
            show_same: None,
            filter: String::new(),
            typing: false,
            cursor: String::new(),
            at: 0,
            scroll: 0,
            kept: None,
            body_h: 0,
        }
    }

    /// Read the two files on a worker and compare them.
    pub fn open(left: Source, right: Source, mask: bool) -> EnvCompareView {
        let labels = [label(&left), label(&right)];
        let sources = [left, right];
        let state = read(sources.clone(), labels.clone());
        let mut view = EnvCompareView::new(labels, state, mask);
        view.sources = Some(sources);
        view
    }

    /// Two texts that are there already (no worker).
    pub fn of_texts(labels: [&str; 2], left: &str, right: &str, mask: bool) -> EnvCompareView {
        let side = |text: &str| Read {
            doc: EnvDoc::parse(text),
            hash: ContentHash::of(text.as_bytes()),
            template: false,
            real: None,
        };
        let report = Report::new(side(left), side(right));
        EnvCompareView::new(labels.map(clean), State::Ready(Box::new(report)), mask)
    }

    pub fn running(&self) -> bool {
        matches!(self.state, State::Reading(_))
    }

    /// Whether the name filter takes the letters.
    pub fn typing(&self) -> bool {
        self.typing
    }

    /// Take the worker's answer; true when something changed.
    pub fn poll(&mut self) -> bool {
        let State::Reading(rx) = &self.state else {
            return false;
        };
        self.state = match rx.try_recv() {
            Ok(Ok(report)) => State::Ready(Box::new(report)),
            Ok(Err(why)) => State::Failed(why),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => State::Failed(vec![stopped()]),
        };
        true
    }

    /// Both files again, everything masked as at first. The answer to the
    /// read before this one has no receiver any more.
    pub fn read_again(&mut self) {
        self.kept = None;
        let Some(sources) = &self.sources else {
            return;
        };
        self.state = read(sources.clone(), self.labels.clone());
        self.show_all = !self.mask;
        self.turned.clear();
    }

    /// `name` has been written into `path`: when that is one of the two, both
    /// are read again and the cursor stays on the name.
    pub fn written(&mut self, path: &Path, name: &str) {
        let ours = self.sources.as_ref().is_some_and(|sources| {
            let here = |s: &Source| s.session.is_none() && s.path == path;
            sources.iter().any(here)
        });
        if ours {
            self.read_again();
            self.cursor = name.to_string();
            self.kept = Some(name.to_string());
        }
    }

    /// The question for the variable under the cursor, to the right file or
    /// to the left one; or why nothing is asked.
    pub fn question(&mut self, right: bool) -> Result<Question, String> {
        let Some(sources) = &self.sources else {
            return Err(t("파일이 아닌 글의 비교", "These are texts, not files").into());
        };
        let report = match &self.state {
            State::Ready(report) => report,
            State::Reading(_) => return Err(t("읽는 중…", "Loading…").into()),
            State::Failed(_) => return Err(t("비교할 수 없음", "Cannot compare").into()),
        };
        let rows = self.visible();
        let Some(row) = rows.get(self.index(&rows)) else {
            return Err(t("옮길 변수가 없음", "No variable to copy").into());
        };
        let (from, to) = if right { (0, 1) } else { (1, 0) };
        let target = &sources[to];
        if target.session.is_some() {
            return Err(t(
                "서버의 파일에는 아직 쓰지 못함",
                "Cannot write to a file on a server yet",
            )
            .into());
        }
        let [left, right] = &report.sides;
        if left.real.is_some() && left.real == right.real {
            return Err(t("양쪽이 같은 파일임", "Both are the same file").into());
        }
        let side = &report.sides[to];
        let put = env_compare::put(&report.sides[from].doc, &side.doc, &row.name, side.template)?;
        let name = sanitize(&row.name);
        let (source, dest) = (&self.labels[from], &self.labels[to]);
        let mut message = vec![
            crate::tr!("변수: {name}", "Name: {name}"),
            crate::tr!("원본: {source}", "From: {source}"),
            crate::tr!("대상: {dest}", "Into: {dest}"),
        ];
        message.push(
            match put.how {
                How::Replace => t("지금 있는 값을 바꿈", "It replaces the value there"),
                How::Add => t("맨 끝에 추가", "It is added at the end"),
                How::AddName => t(
                    "템플릿: 값 없이 KEY= 만 맨 끝에 추가",
                    "Template: only KEY= is added at the end",
                ),
            }
            .into(),
        );
        if put.times > 1 {
            let n = put.times;
            message.push(crate::tr!(
                "대상에 {n}번 있음: 마지막 것만 바뀜",
                "Only the last one changes ({n})"
            ));
        }
        if put.commented {
            message.push(
                t(
                    "주석 줄은 그대로 두고 새 줄을 추가",
                    "The commented line stays",
                )
                .into(),
            );
        }
        Ok(Question {
            title: t("변수 옮기기", "Copy a variable").into(),
            message,
            cut: vec![0, 1, 2],
            change: Change {
                path: target.path.clone(),
                expected: Some(side.hash),
                new_bytes: put.bytes,
                verb: Verb::Move,
                key: row.name.clone(),
            },
        })
    }

    fn same_shown(&self) -> bool {
        let State::Ready(r) = &self.state else {
            return false;
        };
        self.show_same
            .unwrap_or_else(|| r.rows.iter().all(|row| row.kind == Kind::Same))
    }

    /// The rows the list has now.
    fn visible(&self) -> Vec<&Row> {
        let State::Ready(r) = &self.state else {
            return Vec::new();
        };
        let same = self.same_shown();
        let want = self.filter.to_lowercase();
        r.rows
            .iter()
            .filter(|row| same || row.kind != Kind::Same || self.kept.as_deref() == Some(&row.name))
            .filter(|row| row.name.to_lowercase().contains(&want))
            .collect()
    }

    fn index(&self, rows: &[&Row]) -> usize {
        rows.iter()
            .position(|r| r.name == self.cursor)
            .unwrap_or_else(|| self.at.min(rows.len().saturating_sub(1)))
    }

    fn move_to(&mut self, to: impl FnOnce(usize) -> usize) {
        let rows = self.visible();
        let last = rows.len().saturating_sub(1);
        let at = to(self.index(&rows)).min(last);
        let name = rows.get(at).map(|r| r.name.clone()).unwrap_or_default();
        (self.cursor, self.at) = (name, at);
    }

    fn revealed(&self, name: &str) -> bool {
        self.show_all != self.turned.contains(name)
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain = !ctrl && !key.modifiers.contains(KeyModifiers::ALT);
        if self.typing && !crate::toolwin::end_typing(&mut self.typing, key.code) && self.typing {
            match key.code {
                KeyCode::Esc => {
                    self.typing = false;
                    self.filter.clear();
                }
                KeyCode::Enter => self.typing = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char('u') if ctrl => self.filter.clear(),
                KeyCode::Char(c) if plain && !c.is_control() => self.filter.push(c),
                _ => {}
            }
            return Outcome::None;
        }
        if let KeyCode::Char(c) = key.code
            && plain
        {
            match c {
                'v' => {
                    self.move_to(|i| i);
                    if !self.cursor.is_empty() && !self.turned.remove(&self.cursor) {
                        self.turned.insert(self.cursor.clone());
                    }
                    return Outcome::None;
                }
                'V' => {
                    self.show_all = !self.show_all;
                    self.turned.clear();
                    return Outcome::None;
                }
                'a' => {
                    self.toggle_same();
                    return Outcome::None;
                }
                '/' => {
                    self.typing = true;
                    return Outcome::None;
                }
                'r' => return Outcome::ReadAgain,
                '>' | '<' => {
                    self.move_to(|i| i);
                    return Outcome::Move { right: c == '>' };
                }
                _ => {}
            }
        }
        let page = self.body_h.saturating_sub(1).max(1);
        match km.lookup(Context::Compare, &key) {
            Some(Action::CursorUp) => self.move_to(|i| i.saturating_sub(1)),
            Some(Action::CursorDown) => self.move_to(|i| i + 1),
            Some(Action::PageUp) => self.move_to(|i| i.saturating_sub(page)),
            Some(Action::PageDown) => self.move_to(|i| i + page),
            Some(Action::Home) => self.move_to(|_| 0),
            Some(Action::End) => self.move_to(|_| usize::MAX),
            Some(Action::ToggleEqual) => self.toggle_same(),
            Some(Action::Cancel) if !self.filter.is_empty() && !self.running() => {
                self.filter.clear();
            }
            Some(Action::Cancel | Action::Quit) => return Outcome::Close,
            _ => {
                let help = km.lookup(Context::Panel, &key) == Some(Action::Help);
                if help || (plain && key.code == KeyCode::Char('?')) {
                    return Outcome::Help;
                }
            }
        }
        Outcome::None
    }

    fn toggle_same(&mut self) {
        if matches!(self.state, State::Ready(_)) {
            self.show_same = Some(!self.same_shown());
            self.kept = None;
        }
    }
}

/// The symbol and the word of a kind: never the colour alone.
fn mark(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Differs => ("≠", t("다름", "differs")),
        Kind::LeftOnly => ("◀", t("왼쪽만", "left only")),
        Kind::RightOnly => ("▶", t("오른쪽만", "right only")),
        Kind::Same => ("=", t("같음", "same")),
    }
}

const KINDS: [Kind; 4] = [Kind::Differs, Kind::LeftOnly, Kind::RightOnly, Kind::Same];

/// A cell as it reads on screen.
fn cell_text(cell: &Cell, shown: bool) -> String {
    match cell {
        Cell::Value(_) if !shown => MASK.into(),
        Cell::Value(v) if v.is_empty() => "\"\"".into(),
        Cell::Value(v) => sanitize(&v.replace('\n', "\\n")),
        Cell::Commented => t("# 주석", "# commented").into(),
        Cell::Absent => "-".into(),
    }
}

/// `text` over at most `most` lines of `width` columns; `…` where it goes on.
fn wrap(text: &str, width: usize, most: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            if lines.len() == most {
                let last = lines.last_mut().expect("one at least");
                *last = fit_width(last, width.saturating_sub(1)) + "…";
                return lines;
            }
            lines.push(String::new());
            used = 0;
        }
        lines.last_mut().expect("one at least").push(c);
        used += w;
    }
    lines
}

/// Widths of the mark, the name and, where they fit, the two values: the
/// values go first, then the words of the marks.
fn columns(w: usize, longest: usize) -> (usize, usize, Option<(usize, usize)>) {
    const NAME: usize = 16;
    const VALUE: usize = 8;
    let full = KINDS
        .iter()
        .map(|&k| mark(k).1.width() + 2)
        .max()
        .unwrap_or(1);
    let mark_w = if w > full + NAME { full } else { 1 };
    let room = w.saturating_sub(mark_w + 1);
    let values = mark_w > 1 && room >= 12 + 2 * (VALUE + 1);
    if !values {
        return (mark_w, room, None);
    }
    let name_w = longest.max(VALUE).min(room - 2 * (VALUE + 1));
    let rest = room - name_w - 2;
    (mark_w, name_w, Some((rest / 2, rest - rest / 2)))
}

fn twice(times: usize) -> String {
    match times {
        0 | 1 => String::new(),
        2 => crate::tr!(" (2번 있음)", " (twice)"),
        n => crate::tr!(" ({n}번 있음)", " ({n} times)"),
    }
}

/// The counts for the border: with words where they fit.
fn counts(report: &Report, width: usize) -> String {
    let join = |words: bool| {
        KINDS
            .iter()
            .map(|&k| {
                let (symbol, word) = mark(k);
                let n = report.count(k);
                match words {
                    true => format!("{word} {n}"),
                    false => format!("{symbol}{n}"),
                }
            })
            .collect::<Vec<_>>()
            .join(if words { " · " } else { " " })
    };
    let long = join(true);
    if long.width() <= width {
        long
    } else {
        join(false)
    }
}

/// What of the two files is not in the list.
fn notes(report: &Report) -> Vec<String> {
    let mut out = Vec::new();
    for (symbol, flaws) in ["◀", "▶"].into_iter().zip(&report.flaws) {
        if !flaws.open.is_empty() {
            let names = sanitize(&flaws.open.join(", "));
            out.push(crate::tr!(
                "{symbol} 값을 다 알 수 없음(따옴표·여러 줄 키): {names} (비교 안 함)",
                "{symbol} value not known (quotes or key): {names} (not compared)"
            ));
        }
        if !flaws.joined.is_empty() {
            let names = sanitize(&flaws.joined.join(", "));
            out.push(crate::tr!(
                "{symbol} {names} 끝의 \\에 이어진 줄은 따로 비교 안 함",
                "{symbol} lines taken in by the \\ of {names} are not compared"
            ));
        }
        if flaws.endless {
            out.push(crate::tr!(
                "{symbol} 끝(-----END) 없는 키: 그 아래는 비교 안 함",
                "{symbol} a key without -----END: nothing below it is compared"
            ));
        }
        if flaws.unread > 0 {
            let n = flaws.unread;
            out.push(crate::tr!(
                "{symbol} 읽지 못한 줄 {n}",
                "{symbol} lines not read: {n}"
            ));
        }
    }
    out
}

pub fn render(frame: &mut Frame, view: &mut EnvCompareView, theme: &Theme, said: Option<&str>) {
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let dim = base.fg(theme.hidden);
    let title = match &view.state {
        State::Reading(_) => t("읽는 중…", "Loading…").to_string(),
        State::Failed(_) => t("비교할 수 없음", "Cannot compare").to_string(),
        State::Ready(r) => counts(r, usize::from(area.width).saturating_sub(4)),
    };
    let hint = match said {
        Some(said) => clean(said),
        None => t(
            "Esc 닫기 · > < 옮기기 · v 값 · V 모두 · a 같음 · / 이름 · r 다시 · ? 도움말",
            "Esc close · > < copy · v value · V all · a same · / name · r again · ? help",
        )
        .into(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {title} "))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    spots::note(inner, Spot::Turns);
    let (w, h) = (usize::from(inner.width), usize::from(inner.height));

    let mut lines: Vec<Line> = Vec::new();
    for (symbol, name) in ["◀", "▶"].into_iter().zip(&view.labels) {
        let room = w.saturating_sub(2);
        let tail = crate::ui::tail_width(name, room);
        lines.push(Line::styled(
            format!("{symbol} {tail}"),
            base.fg(theme.title),
        ));
    }
    let report = match &view.state {
        State::Ready(report) => report,
        State::Reading(_) => {
            lines.push(Line::styled(t("읽는 중…", "Loading…"), dim));
            frame.render_widget(Paragraph::new(lines).style(base), inner);
            return;
        }
        State::Failed(why) => {
            for line in why.iter().flat_map(|why| wrap(why, w.max(1), 4)) {
                lines.push(Line::styled(line, base.fg(theme.error)));
            }
            frame.render_widget(Paragraph::new(lines).style(base), inner);
            return;
        }
    };
    for note in notes(report) {
        for line in wrap(&note, w.max(1), 3) {
            lines.push(Line::styled(line, base.fg(theme.error)));
        }
    }
    if view.typing || !view.filter.is_empty() {
        let caret = if view.typing { "_" } else { "" };
        lines.push(Line::styled(format!("/{}{caret}", view.filter), base));
    }

    let rows = view.visible();
    let at = view.index(&rows);
    let longest = rows
        .iter()
        .map(|r| r.name.width() + twice(r.times).width())
        .max()
        .unwrap_or(0);
    let (mark_w, name_w, values) = columns(w, longest);

    // below the list: the values of the cursor row, where the columns do not
    // hold them
    let mut detail: Vec<Line> = Vec::new();
    if let Some(row) = rows.get(at) {
        let shown = view.revealed(&row.name);
        let texts = [cell_text(&row.left, shown), cell_text(&row.right, shown)];
        let cut = values.is_none_or(|(lw, rw)| texts[0].width() > lw || texts[1].width() > rw);
        if cut {
            detail.push(Line::styled("─".repeat(w), dim));
            for (symbol, text) in ["◀", "▶"].into_iter().zip(&texts) {
                for (i, part) in wrap(text, w.saturating_sub(2).max(1), 3).iter().enumerate() {
                    let lead = if i == 0 { symbol } else { " " };
                    detail.push(Line::styled(format!("{lead} {part}"), base));
                }
            }
        }
    }
    let body_h = h.saturating_sub(lines.len() + detail.len());
    // the cursor stays on screen
    let scroll = view
        .scroll
        .min(at)
        .max((at + 1).saturating_sub(body_h.max(1)))
        .min(rows.len().saturating_sub(body_h.max(1)));
    if rows.is_empty() {
        let none = if !view.filter.is_empty() {
            t("맞는 이름 없음", "No name matches")
        } else if report.rows.is_empty() {
            t("변수 없음", "No variables")
        } else {
            t("다른 것 없음 (a: 같은 것)", "No differences (a: same ones)")
        };
        lines.push(Line::styled(none, dim));
    }
    for (i, row) in rows.iter().enumerate().skip(scroll).take(body_h) {
        let (symbol, word) = mark(row.kind);
        let marked = match mark_w {
            1 => symbol.to_string(),
            _ => format!("{symbol} {word}"),
        };
        let again = twice(row.times);
        let name = fit_width(
            &sanitize(&row.name),
            row.name.width().min(name_w.saturating_sub(again.width())),
        );
        let mut text = format!(
            "{} {}",
            fit_width(&marked, mark_w),
            fit_width(&(name + &again), name_w)
        );
        if let Some((lw, rw)) = values {
            let shown = view.revealed(&row.name);
            text.push(' ');
            text.push_str(&sanitize_fit(&cell_text(&row.left, shown), lw));
            text.push(' ');
            text.push_str(&sanitize_fit(&cell_text(&row.right, shown), rw));
        }
        let style = match row.kind {
            _ if i == at => Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg),
            Kind::Same => dim,
            _ => base,
        };
        lines.push(Line::styled(fit_width(&text, w), style));
    }
    lines.extend(detail);
    let name = rows.get(at).map(|r| r.name.clone()).unwrap_or_default();
    (view.cursor, view.at, view.scroll, view.body_h) = (name, at, scroll, body_h);
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;

    const LEFT: &str = "SAME=hush_same\nPORT=hush_8080\nONLY_L=hush_l\n# OFF=hush_off\n";
    const RIGHT: &str = "SAME=hush_same\nPORT=hush_9090_longer\nOFF=hush_on\n";

    fn view() -> EnvCompareView {
        EnvCompareView::of_texts(["/a/.env", "prod:/srv/.env"], LEFT, RIGHT, true)
    }

    fn drawn(v: &mut EnvCompareView, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::resolve("mdir", &[]).0;
        t.draw(|f| render(f, v, &theme, None)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(v: &mut EnvCompareView, code: KeyCode) -> Outcome {
        let km = Keymap::preset("mdir").unwrap();
        v.key(KeyEvent::from(code), &km)
    }

    fn ch(v: &mut EnvCompareView, c: char) -> Outcome {
        key(v, KeyCode::Char(c))
    }

    fn line<'a>(screen: &'a str, name: &str) -> &'a str {
        screen
            .lines()
            .find(|l| l.contains(name))
            .unwrap_or_else(|| panic!("no {name}:\n{screen}"))
    }

    #[test]
    fn marks_are_words_values_are_masked_to_one_length_and_same_is_hidden() {
        let mut v = view();
        let s = drawn(&mut v, 80, 24);
        assert!(!s.contains("hush"), "{s}");
        assert!(line(&s, "PORT").contains("≠ 다름"), "{s}");
        assert!(line(&s, "ONLY_L").contains("◀ 왼쪽만"), "{s}");
        assert!(line(&s, "OFF").contains("▶ 오른쪽만"), "{s}");
        assert!(line(&s, "OFF").contains("# 주석"), "{s}");
        assert_eq!(line(&s, "PORT").matches(MASK).count(), 2, "{s}");
        assert_eq!(line(&s, "ONLY_L").matches('•').count(), 8, "{s}");
        assert!(
            !s.contains("SAME"),
            "hidden while there is a difference:\n{s}"
        );
        for want in [
            "다름 1",
            "왼쪽만 1",
            "오른쪽만 1",
            "같음 1",
            "/a/.env",
            "prod:/srv/.env",
        ] {
            assert!(s.contains(want), "{want}:\n{s}");
        }
        // the order of the groups
        let at = |n: &str| s.find(n).unwrap();
        assert!(at("PORT") < at("ONLY_L") && at("ONLY_L") < at("OFF"), "{s}");
        ch(&mut v, 'a');
        let s = drawn(&mut v, 80, 24);
        assert!(line(&s, "SAME").contains("= 같음"), "{s}");
        ch(&mut v, 'a');
        assert!(!drawn(&mut v, 80, 24).contains("SAME"));
    }

    #[test]
    fn with_no_difference_the_same_ones_show() {
        let mut v = EnvCompareView::of_texts(["a", "b"], "A=1\n", "A=\"1\"\n", true);
        assert!(line(&drawn(&mut v, 80, 24), "= 같음").contains('A'));
    }

    #[test]
    fn v_shows_the_row_under_the_cursor_and_capital_v_all() {
        let mut v = view();
        ch(&mut v, 'v');
        let s = drawn(&mut v, 80, 24);
        assert!(
            s.contains("hush_8080") && s.contains("hush_9090_longer"),
            "{s}"
        );
        assert!(!s.contains("hush_l") && !s.contains("hush_on"), "{s}");
        ch(&mut v, 'v');
        assert!(!drawn(&mut v, 80, 24).contains("hush"));
        key(&mut v, KeyCode::Down);
        ch(&mut v, 'v');
        let s = drawn(&mut v, 80, 24);
        assert!(line(&s, "ONLY_L").contains("hush_l"), "{s}");
        assert!(!s.contains("hush_8080"), "{s}");
        ch(&mut v, 'V');
        let s = drawn(&mut v, 80, 24);
        for want in ["hush_8080", "hush_l", "hush_on"] {
            assert!(s.contains(want), "{want}:\n{s}");
        }
        assert!(
            !s.contains("hush_off"),
            "a commented value is never shown:\n{s}"
        );
        ch(&mut v, 'V');
        assert!(!drawn(&mut v, 80, 24).contains("hush"));
    }

    #[test]
    fn without_masking_the_values_show_from_the_start() {
        let mut v = EnvCompareView::of_texts(["a", "b"], LEFT, RIGHT, false);
        assert!(drawn(&mut v, 80, 24).contains("hush_8080"));
        ch(&mut v, 'V');
        assert!(!drawn(&mut v, 80, 24).contains("hush"));
    }

    #[test]
    fn the_filter_takes_names_never_values_and_esc_steps_back() {
        let mut v = view();
        ch(&mut v, '/');
        for c in "only".chars() {
            ch(&mut v, c);
        }
        let s = drawn(&mut v, 80, 24);
        assert!(s.contains("ONLY_L") && !s.contains("PORT"), "{s}");
        key(&mut v, KeyCode::Enter);
        assert_eq!(key(&mut v, KeyCode::Esc), Outcome::None, "clears first");
        assert!(drawn(&mut v, 80, 24).contains("PORT"));
        ch(&mut v, '/');
        // letters are letters while typing
        for c in "hush".chars() {
            assert_eq!(ch(&mut v, c), Outcome::None);
        }
        let s = drawn(&mut v, 80, 24);
        assert!(!s.contains("PORT") && !s.contains("ONLY_L"), "{s}");
        assert_eq!(key(&mut v, KeyCode::Esc), Outcome::None);
        assert_eq!(key(&mut v, KeyCode::Esc), Outcome::Close);
        assert_eq!(ch(&mut v, 'q'), Outcome::Close);
    }

    #[test]
    fn help_keys_ask_for_help() {
        let mut v = view();
        assert_eq!(ch(&mut v, '?'), Outcome::Help);
        assert_eq!(key(&mut v, KeyCode::F(1)), Outcome::Help);
    }

    #[test]
    fn flaws_are_said_and_twice_is_marked() {
        let mut v = EnvCompareView::of_texts(
            ["a", "b"],
            "D=1\nD=2\nBAD=\"hush\nX=1\n",
            "D=3\nwhat hush\n",
            true,
        );
        let s = drawn(&mut v, 80, 24);
        assert!(line(&s, " D (").contains("2번 있음"), "{s}");
        assert!(s.contains("BAD") && s.contains("따옴표"), "{s}");
        assert!(s.contains("읽지 못한 줄 1"), "{s}");
        assert!(!s.contains("hush"), "{s}");
    }

    #[test]
    fn english_at_80_columns() {
        with_lang(Lang::En, || {
            let mut v = view();
            let s = drawn(&mut v, 80, 24);
            assert!(line(&s, "PORT").contains("≠ differs"), "{s}");
            assert!(line(&s, "ONLY_L").contains("◀ left only"), "{s}");
            assert!(line(&s, "OFF").contains("▶ right only"), "{s}");
            assert!(line(&s, "OFF").contains("# commented"), "{s}");
            assert!(s.contains("differs 1") && s.contains("Esc"), "{s}");
        });
    }

    #[test]
    fn forty_columns_drop_the_value_columns_first_then_the_words() {
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                let mut v = view();
                let s = drawn(&mut v, 40, 24);
                let port = line(&s, "PORT");
                assert!(port.contains("≠ ") && !port.contains('•'), "{s}");
                assert!(!s.contains("hush"), "{s}");
                // the row under the cursor has its values below the list
                assert_eq!(s.matches(MASK).count(), 2, "{s}");
                ch(&mut v, 'v');
                let s = drawn(&mut v, 40, 24);
                assert!(s.contains("hush_9090_longer"), "{s}");
                let narrow = drawn(&mut view(), 26, 24);
                let port = line(&narrow, "PORT");
                assert!(port.contains('≠'), "{narrow}");
                assert!(
                    !port.contains("다름") && !port.contains("differs"),
                    "{narrow}"
                );
            });
        }
    }

    #[test]
    fn forty_and_twenty_columns_still_hold_names_marks_and_values() {
        for w in [40, 20] {
            let mut v = view();
            ch(&mut v, 'V');
            let s = drawn(&mut v, w, 24);
            for name in ["PORT", "ONLY_L", "OFF"] {
                line(&s, name);
            }
            assert!(line(&s, "ONLY_L").contains('◀'), "{s}");
            assert!(s.contains("◀ hush_8080"), "{s}");
            assert!(s.contains("▶ hush_9090"), "{s}");
        }
    }

    #[test]
    fn tiny_screens_do_not_panic() {
        for (w, h) in [(1, 1), (4, 3), (12, 5), (30, 6)] {
            drawn(&mut view(), w, h);
        }
    }

    #[test]
    fn debug_never_shows_a_value() {
        let mut v = view();
        ch(&mut v, 'V');
        let shown = format!("{v:?}");
        assert!(!shown.contains("hush"), "{shown}");
    }
}
