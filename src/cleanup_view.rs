//! The cleanup view (HDIR-255): what [`crate::cleanup`] found, in groups,
//! with a selection. It only holds state, takes keys and draws; what a key
//! asks for comes back as an [`Outcome`] and `app/cleanup_glue.rs` does it.
//! Nothing is ever selected by itself.

use crate::spots;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;
use std::time::SystemTime;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::cleanup::{Candidate, Group, Kind, Msg, Progress, Reason, Report, Scan};
use crate::dialog::{clean, middle, name_list};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::theme::Theme;
use crate::ui::{fit_width, human_size, tail_width};

/// What a key asked for.
#[derive(Debug)]
pub enum Outcome {
    None,
    /// Esc: stop what runs, or leave.
    Escape,
    Close,
    /// Show this item in the panel.
    Jump(PathBuf),
    /// Ask before these go to the trash.
    Delete(Vec<Candidate>),
    /// Ask, in red, before these are deleted for good.
    DeletePermanent(Vec<Candidate>),
    Notice(String),
    Undo,
    Help,
}

/// What a delete on the worker has done so far.
#[derive(Debug, Clone, Copy)]
pub struct Deleting {
    pub done: usize,
    pub total: usize,
}

/// What a row is, whatever its number: its group and its file (a heading
/// has none).
type RowKey = (u8, Option<PathBuf>);

/// Where the cursor was before the rows changed.
struct Place {
    rows: Vec<RowKey>,
    cursor: usize,
    top: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Header(usize),
    /// The file kept for the duplicate at this place, which follows it.
    Kept(usize, usize),
    Item(usize, usize),
}

pub struct CleanupView {
    scan: Option<Scan>,
    root: Option<PathBuf>,
    report: Option<Report>,
    failed: Option<String>,
    listed: Option<usize>,
    hashing: Option<(PathBuf, u64, u64)>,
    rows: Vec<Row>,
    selected: HashSet<PathBuf>,
    cursor: usize,
    top: usize,
    /// Rows of the last drawing.
    page: usize,
}

fn kept_of(c: &Candidate) -> Option<&Path> {
    match &c.reason {
        Reason::Duplicate { kept } => Some(kept),
        _ => None,
    }
}

/// The same kind, with the same kept file or folder. How many days old is
/// not a different reason.
fn same_reason(a: &Reason, b: &Reason) -> bool {
    matches!((a, b), (Reason::Old { .. }, Reason::Old { .. })) || a == b
}

impl CleanupView {
    pub fn new(scan: Scan) -> Self {
        CleanupView {
            scan: Some(scan),
            root: None,
            report: None,
            failed: None,
            listed: None,
            hashing: None,
            rows: Vec::new(),
            selected: HashSet::new(),
            cursor: 0,
            top: 0,
            page: 10,
        }
    }

    /// The folder whose list is shown.
    pub fn read(&self) -> Option<&Path> {
        self.report.as_ref().and(self.root.as_deref())
    }

    pub fn scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// Look again; the list stays on screen until the new one is here.
    pub fn rescan(&mut self, scan: Scan) {
        self.scan = Some(scan);
        self.failed = None;
        self.listed = None;
        self.hashing = None;
    }

    /// Stop a second look, keeping the list. `false`: there is no list yet.
    pub fn stop_rescan(&mut self) -> bool {
        self.report.is_some() && self.scan.take().is_some()
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Some(scan) = &self.scan {
            let msg = match scan.rx.try_recv() {
                Ok(msg) => msg,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    Msg::Failed(t("작업 스레드가 멈춤", "the worker stopped").to_string())
                }
            };
            changed = true;
            match msg {
                Msg::Progress(Progress::Folder(root)) => {
                    if root.is_none() {
                        self.failed = Some(
                            t("다운로드 폴더가 없음", "There is no Downloads folder").to_string(),
                        );
                    }
                    self.root = root;
                }
                Msg::Progress(Progress::Listed { entries }) => self.listed = Some(entries),
                Msg::Progress(Progress::Hashing { path, read, size }) => {
                    self.hashing = Some((path, read, size));
                }
                Msg::Done(report) => {
                    self.scan = None;
                    self.set_report(report);
                }
                Msg::Cancelled => self.scan = None,
                Msg::Failed(why) => {
                    self.scan = None;
                    self.failed = Some(format!(
                        "{}: {}",
                        t("검사 실패", "Scan failed"),
                        clean(&why)
                    ));
                }
            }
        }
        changed
    }

    fn set_report(&mut self, mut report: Report) {
        let first = self.report.is_none();
        let was = self.place();
        for g in &mut report.groups {
            // the copies of one file together, under it
            g.items.sort_by(|a, b| kept_of(a).cmp(&kept_of(b)));
        }
        let chosen: HashMap<PathBuf, Reason> = self
            .chosen()
            .map(|c| (c.path.clone(), c.reason.clone()))
            .collect();
        self.report = Some(report);
        self.failed = None;
        // only what is still offered for the same reason stays selected
        self.selected = self
            .items()
            .filter(|c| {
                chosen
                    .get(&c.path)
                    .is_some_and(|was| same_reason(was, &c.reason))
            })
            .map(|c| c.path.clone())
            .collect();
        self.build_rows();
        if first {
            self.cursor = self
                .rows
                .iter()
                .position(|r| matches!(r, Row::Item(..)))
                .unwrap_or(0);
        } else {
            self.follow(&was);
        }
    }

    /// A delete is over: what is gone leaves the list, and what stayed is
    /// not left selected (it is looked at again).
    pub fn remove(&mut self, gone: &[PathBuf]) {
        let was = self.place();
        self.selected.clear();
        let Some(report) = self.report.as_mut() else {
            return;
        };
        let gone: HashSet<&PathBuf> = gone.iter().collect();
        for g in &mut report.groups {
            g.items.retain(|c| !gone.contains(&c.path));
            g.total_size = sum(g.items.iter()).0;
            g.unknown_sizes = sum(g.items.iter()).1;
        }
        report.groups.retain(|g| !g.items.is_empty());
        self.build_rows();
        self.follow(&was);
    }

    /// Select those of `paths` that are listed.
    pub fn select(&mut self, paths: &[PathBuf]) {
        let listed: Vec<PathBuf> = self
            .items()
            .filter(|c| paths.contains(&c.path))
            .map(|c| c.path.clone())
            .collect();
        self.selected.extend(listed);
    }

    /// The rows as they are now, and where the cursor and the scroll are.
    fn place(&self) -> Place {
        Place {
            rows: self.row_keys(),
            cursor: self.cursor,
            top: self.top,
        }
    }

    fn row_keys(&self) -> Vec<RowKey> {
        self.rows
            .iter()
            .map(|&r| {
                let (Row::Header(g) | Row::Kept(g, _) | Row::Item(g, _)) = r;
                (self.groups()[g].kind as u8, self.path_of(r).map(Into::into))
            })
            .collect()
    }

    /// The rows changed since `was`: the cursor follows ([`crate::keep`]).
    /// A file that left hands over to a file, not to a heading.
    fn follow(&mut self, was: &Place) {
        let now = self.row_keys();
        let files = |keys: &[RowKey]| -> (Vec<usize>, Vec<PathBuf>) {
            keys.iter()
                .enumerate()
                .filter_map(|(i, k)| Some((i, k.1.clone()?)))
                .unzip()
        };
        let on = was.rows.get(was.cursor);
        let file = on.and_then(|_| {
            let (old_rows, old) = files(&was.rows);
            let (new_rows, new) = files(&now);
            let at = old_rows.iter().position(|&i| i == was.cursor)?;
            let listed: HashSet<&PathBuf> = new.iter().collect();
            let any_left = old.iter().any(|p| listed.contains(p));
            any_left.then(|| new_rows[crate::keep::cursor(&old, at, &new, 0)])
        });
        self.cursor = on
            .and_then(|k| now.iter().position(|n| n == k))
            .or(file)
            .unwrap_or_else(|| crate::keep::cursor(&was.rows, was.cursor, &now, 0));
        self.top = crate::keep::scroll(was.cursor, was.top, self.cursor);
    }

    fn build_rows(&mut self) {
        let mut rows = Vec::new();
        for (g, group) in self.groups().iter().enumerate() {
            rows.push(Row::Header(g));
            let mut last = None;
            for (i, c) in group.items.iter().enumerate() {
                let kept = kept_of(c);
                if kept.is_some() && kept != last {
                    rows.push(Row::Kept(g, i));
                    last = kept;
                }
                rows.push(Row::Item(g, i));
            }
        }
        self.rows = rows;
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    fn groups(&self) -> &[Group] {
        self.report.as_ref().map_or(&[], |r| &r.groups)
    }

    fn items(&self) -> impl Iterator<Item = &Candidate> {
        self.groups().iter().flat_map(|g| &g.items)
    }

    /// Everything listed, in the order shown.
    pub fn candidates(&self) -> Vec<Candidate> {
        self.items().cloned().collect()
    }

    fn chosen(&self) -> impl Iterator<Item = &Candidate> {
        self.items().filter(|c| self.selected.contains(&c.path))
    }

    /// The selected paths, in the order shown.
    pub fn selected(&self) -> Vec<PathBuf> {
        self.chosen().map(|c| c.path.clone()).collect()
    }

    fn item(&self, g: usize, i: usize) -> Option<&Candidate> {
        self.groups().get(g)?.items.get(i)
    }

    fn path_of(&self, row: Row) -> Option<&Path> {
        match row {
            Row::Header(_) => None,
            Row::Kept(g, i) => kept_of(self.item(g, i)?),
            Row::Item(g, i) => Some(&self.item(g, i)?.path),
        }
    }

    #[cfg(test)]
    pub(crate) fn top_row(&self) -> usize {
        self.top
    }

    /// The file of the row under the cursor.
    pub fn current_path(&self) -> Option<&Path> {
        self.path_of(*self.rows.get(self.cursor)?)
    }

    fn toggle(&mut self) -> Outcome {
        let Some(&row) = self.rows.get(self.cursor) else {
            return Outcome::None;
        };
        match row {
            Row::Header(_) => return self.toggle_group(),
            Row::Kept(..) => {
                return Outcome::Notice(
                    t(
                        "남길 파일은 선택할 수 없음",
                        "The file that is kept cannot be selected",
                    )
                    .into(),
                );
            }
            Row::Item(g, i) => {
                if let Some(path) = self.item(g, i).map(|c| c.path.clone())
                    && !self.selected.remove(&path)
                {
                    self.selected.insert(path);
                }
                self.step(1);
            }
        }
        Outcome::None
    }

    fn toggle_group(&mut self) -> Outcome {
        let g = match self.rows.get(self.cursor) {
            Some(Row::Header(g) | Row::Kept(g, _) | Row::Item(g, _)) => *g,
            None => return Outcome::Notice(self.no_rows()),
        };
        let paths: Vec<PathBuf> = self
            .groups()
            .get(g)
            .map(|group| group.items.iter().map(|c| c.path.clone()).collect())
            .unwrap_or_default();
        if paths.iter().all(|p| self.selected.contains(p)) {
            for p in &paths {
                self.selected.remove(p);
            }
        } else {
            self.selected.extend(paths);
        }
        Outcome::None
    }

    fn step(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(by).min(last);
    }

    fn ask(&self) -> Outcome {
        match self.why_nothing_chosen() {
            Some(why) => Outcome::Notice(why),
            None => Outcome::Delete(self.chosen().cloned().collect()),
        }
    }

    fn why_nothing_chosen(&self) -> Option<String> {
        self.chosen().next().is_none().then(|| {
            t(
                "선택한 항목이 없음 (Space로 선택)",
                "Nothing is selected (select with Space)",
            )
            .into()
        })
    }

    /// Why there is no row to act on.
    fn no_rows(&self) -> String {
        match &self.failed {
            Some(why) => why.clone(),
            None if self.scan.is_some() => looking().into(),
            None => nothing_to_clean().into(),
        }
    }

    /// Why a command does nothing now.
    pub fn why_not(&self, action: Action) -> Option<String> {
        match action {
            Action::Delete | Action::DeletePermanent => self.why_nothing_chosen(),
            Action::SelectAll if self.rows.is_empty() => Some(self.no_rows()),
            _ => None,
        }
    }

    /// Keys are looked up in the panel's table, so user remaps apply.
    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Esc => return Outcome::Escape,
            KeyCode::Delete if plain => return self.ask(),
            KeyCode::Char('a') if plain => return self.toggle_group(),
            _ => {}
        }
        match km.lookup(Context::Panel, &key) {
            Some(action) => self.act(action),
            None => Outcome::None,
        }
    }

    /// A panel-context action (a key's, or a leader menu entry's).
    pub fn act(&mut self, action: Action) -> Outcome {
        let page = isize::try_from(self.page.max(1)).unwrap_or(1);
        match action {
            Action::CursorUp => self.step(-1),
            Action::CursorDown => self.step(1),
            Action::PageUp => self.step(-page),
            Action::PageDown => self.step(page),
            Action::Home => self.cursor = 0,
            Action::End => self.cursor = self.rows.len().saturating_sub(1),
            Action::ToggleSelect => return self.toggle(),
            Action::SelectAll => return self.toggle_group(),
            Action::Delete => return self.ask(),
            Action::DeletePermanent => {
                return match self.why_nothing_chosen() {
                    Some(why) => Outcome::Notice(why),
                    None => Outcome::DeletePermanent(self.chosen().cloned().collect()),
                };
            }
            Action::Enter => {
                if let Some(p) = self.current_path() {
                    return Outcome::Jump(p.to_path_buf());
                }
            }
            Action::Undo => return Outcome::Undo,
            Action::Help => return Outcome::Help,
            Action::Quit | Action::QuitNoCd => return Outcome::Close,
            _ => {}
        }
        Outcome::None
    }
}

/// The sum of the known sizes, and how many are not known.
fn sum<'a>(items: impl Iterator<Item = &'a Candidate>) -> (u64, usize) {
    items.fold((0u64, 0), |(size, unknown), c| match c.size {
        Some(s) => (size.saturating_add(s), unknown),
        None => (size, unknown + 1),
    })
}

/// A size that may be only a part of the whole.
fn size_text(size: u64, unknown: usize) -> String {
    let size = human_size(size);
    if unknown == 0 {
        size
    } else {
        crate::tr!("{size} 이상", "at least {size}")
    }
}

/// The question before `items` go to the trash.
pub fn confirm_lines(items: &[Candidate]) -> Vec<String> {
    let n = items.len();
    let (size, unknown) = sum(items.iter());
    let size = size_text(size, unknown);
    let mut lines = vec![crate::tr!(
        "{n}개 · {size}를 휴지통으로 옮깁니다",
        "Move {n} item(s) · {size} to the trash?"
    )];
    let extracted = items
        .iter()
        .filter(|c| c.reason.kind() == Kind::Extracted)
        .count();
    if extracted > 0 {
        lines.push(crate::tr!(
            "압축 {extracted}개는 폴더와 이름·크기만 비교함 (내용은 비교 안 함)",
            "{extracted} archive(s): only names and sizes were compared with the folder, not the content"
        ));
    }
    let cloud = items.iter().filter(|c| c.cloud_only).count();
    if cloud > 0 {
        lines.push(crate::tr!(
            "{cloud}개는 클라우드에만 있음: 지우면 클라우드 사본도 삭제되고 이 컴퓨터의 공간은 거의 늘지 않음",
            "{cloud} are only in the cloud: the cloud copy is deleted too and little space is freed here"
        ));
    }
    // last, so that a short screen never cuts a warning for a name
    let names: Vec<OsString> = items
        .iter()
        .map(|c| c.path.file_name().unwrap_or(c.path.as_os_str()).to_owned())
        .collect();
    lines.extend(name_list(&names).iter().map(|n| middle(n, NAME_W)));
    lines
}

/// A name in the question takes one line at 60 columns.
const NAME_W: usize = 50;

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Unfinished => t("미완료 다운로드", "Unfinished downloads"),
        Kind::Duplicate => t("중복 파일", "Duplicates"),
        Kind::Extracted => t("압축을 이미 푼 파일", "Already extracted"),
        Kind::Installer => t("설치 파일", "Installers"),
        Kind::Old => t("오래된 파일", "Old files"),
    }
}

/// `s` cut into lines of at most `width` cells, at spaces where it can be.
pub(crate) fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in s.split(' ') {
        let w = word.width();
        if used > 0 && used + 1 + w > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        for c in word.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw > width {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(c);
            used += cw;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn name_of(p: &Path) -> String {
    clean(&p.file_name().unwrap_or(p.as_os_str()).to_string_lossy())
}

fn pad_left(s: &str, width: usize) -> String {
    format!("{}{s}", " ".repeat(width.saturating_sub(s.width())))
}

const PREFIX_W: usize = 5;
const SIZE_W: usize = 7;
const AGE_W: usize = 6;

impl CleanupView {
    /// The lines of one row, `w` cells wide.
    fn row_lines(&self, row: Row, w: usize, now: SystemTime) -> Vec<String> {
        match row {
            Row::Header(g) => {
                let Some(g) = self.groups().get(g) else {
                    return Vec::new();
                };
                let n = g.items.len();
                let size = size_text(g.total_size, g.unknown_sizes);
                vec![format!(
                    "{} ({}, {size})",
                    kind_label(g.kind),
                    crate::tr!("{n}개", "{n} item(s)")
                )]
            }
            Row::Kept(g, i) => {
                let Some(kept) = self.item(g, i).and_then(kept_of) else {
                    return Vec::new();
                };
                vec![format!("  {}  {}", t("남김", "keep"), name_of(kept))]
            }
            Row::Item(g, i) => {
                let Some(c) = self.item(g, i) else {
                    return Vec::new();
                };
                let mark = if self.selected.contains(&c.path) {
                    "x"
                } else {
                    " "
                };
                let name_w = (w * 2 / 5)
                    .max(8)
                    .min(w.saturating_sub(PREFIX_W + SIZE_W + AGE_W + 2))
                    .max(1);
                let size = c.size.map_or_else(|| "?".to_string(), human_size);
                let age = c
                    .modified
                    .and_then(|m| now.duration_since(m).ok())
                    .map_or_else(
                        || "-".to_string(),
                        |d| {
                            let days = d.as_secs() / 86_400;
                            crate::tr!("{days}일", "{days}d")
                        },
                    );
                let first = format!(
                    " [{mark}] {} {} {}",
                    fit_width(&name_of(&c.path), name_w),
                    pad_left(&size, SIZE_W),
                    pad_left(&age, AGE_W)
                );
                let mut reason = c.reason.text();
                if c.cloud_only {
                    reason = format!("{} {reason}", t("[클라우드]", "[cloud]"));
                }
                if first.width() + 1 + reason.width() <= w {
                    return vec![format!("{first} {reason}")];
                }
                let indent = " ".repeat(PREFIX_W);
                let mut out = vec![first];
                out.extend(
                    wrap(&reason, w.saturating_sub(PREFIX_W))
                        .into_iter()
                        .map(|l| format!("{indent}{l}")),
                );
                out
            }
        }
    }

    /// Selection, what the scan left out, progress.
    fn notes(&self, deleting: Option<Deleting>) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(report) = &self.report {
            let n = self.chosen().count();
            let (size, unknown) = sum(self.chosen());
            let size = size_text(size, unknown);
            notes.push(crate::tr!("{n}개 선택 · {size}", "{n} selected · {size}"));
            if report.skipped > 0 {
                let n = report.skipped;
                notes.push(crate::tr!(
                    "검사하지 못한 파일 {n}개 (읽기 실패·변경·한도)",
                    "{n} files could not be checked (unreadable, changed or over the limits)"
                ));
            }
            if report.cloud_only > 0 {
                let n = report.cloud_only;
                notes.push(crate::tr!(
                    "클라우드에만 있어 중복 비교를 안 한 파일 {n}개",
                    "{n} files are only in the cloud and were not compared"
                ));
            }
        }
        if let Some(d) = deleting {
            let (done, total) = (d.done, d.total);
            notes.push(crate::tr!(
                "휴지통으로 옮기는 중 {done}/{total} · Esc 닫기 (옮기기는 계속)",
                "Moving to the trash {done}/{total} · Esc closes (the move goes on)"
            ));
        }
        if self.scan.is_some() {
            notes.push(match (&self.hashing, self.listed) {
                (Some((path, read, size)), _) => crate::tr!(
                    "내용 비교 중: {} {} / {}",
                    "Comparing: {} {} / {}",
                    name_of(path),
                    human_size(*read),
                    human_size(*size)
                ),
                (None, Some(n)) => crate::tr!("항목 {n}개 확인함", "{n} entries listed"),
                (None, None) => looking().to_string(),
            });
        }
        if let Some(why) = &self.failed {
            notes.push(why.clone());
        } else if self.scan.is_none() && self.report.is_some() && self.rows.is_empty() {
            notes.push(nothing_to_clean().to_string());
        }
        notes
    }
}

fn looking() -> &'static str {
    t("검사 중…", "Looking…")
}

fn nothing_to_clean() -> &'static str {
    t("정리할 것이 없음", "Nothing to clean up")
}

/// The keys, short enough for `width`.
/// `menu`: the leader key, when the view has its menu.
pub fn hint(km: &Keymap, width: usize, menu: Option<char>) -> String {
    let key = |a: Action, or: &str| {
        km.keys_for(Context::Panel, a)
            .first()
            .map_or_else(|| or.to_string(), ToString::to_string)
    };
    let mut items = vec![
        (key(Action::ToggleSelect, "Space"), t("선택", "select")),
        ("a".to_string(), t("묶음", "group")),
        (key(Action::Delete, "Delete"), t("휴지통", "trash")),
        (key(Action::Enter, "Enter"), t("이동", "go")),
        ("Esc".to_string(), t("닫기", "close")),
    ];
    if let Some(c) = menu {
        items.insert(3, (c.to_string(), t("메뉴", "menu")));
    }
    let join = |sep: &str| {
        items
            .iter()
            .map(|(k, what)| format!("{k} {what}"))
            .collect::<Vec<_>>()
            .join(sep)
    };
    let long = join(" · ");
    if long.width() <= width {
        long
    } else {
        join(" ")
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    frame: &mut Frame,
    area: Rect,
    view: &mut CleanupView,
    theme: &Theme,
    status: Option<&str>,
    deleting: Option<Deleting>,
    keys: &str,
    now: SystemTime,
) {
    let area = area.intersection(frame.area());
    let w = usize::from(area.width);
    let h = usize::from(area.height);
    if w == 0 || h == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let line = |s: &str, style: Style| Line::styled(fit_width(s, w), style);

    let title = t("정리", "Clean up");
    let at = view
        .root
        .as_ref()
        .map_or_else(String::new, |r| clean(&crate::ui::tilde_path(r)));
    let at = tail_width(&at, w.saturating_sub(title.width() + 3));
    let mut lines = vec![line(&format!(" {title}: {at}"), bar)];
    let mut notes = view.notes(deleting);
    if let Some(s) = status {
        notes.push(clean(s));
    }
    for note in &notes {
        for part in wrap(note, w.saturating_sub(1)) {
            lines.push(line(&format!(" {part}"), base));
        }
    }
    // the list keeps at least one line, and the keys theirs
    lines.truncate(h.saturating_sub(2).max(1));
    let body = h.saturating_sub(lines.len() + 1);

    if view.cursor < view.top {
        view.top = view.cursor;
    }
    // the first row shown such that the whole cursor row fits
    let height = |view: &CleanupView, i: usize| view.row_lines(view.rows[i], w, now).len();
    if !view.rows.is_empty() {
        let mut used = height(view, view.cursor);
        let mut first = view.cursor;
        while first > view.top {
            let next = height(view, first - 1);
            if used + next > body {
                break;
            }
            used += next;
            first -= 1;
        }
        view.top = first;
        // no empty rows at the end while there are rows above
        let mut used = 0;
        for i in view.top..view.rows.len() {
            used += height(view, i);
            if used > body {
                break;
            }
        }
        while view.top > 0 {
            let next = height(view, view.top - 1);
            if used + next > body {
                break;
            }
            used += next;
            view.top -= 1;
        }
    }
    let list = spots::rows(area, lines.len(), body);
    spots::note(list, spots::Spot::Turns);
    let mut left = body;
    let mut shown = 0;
    for i in view.top..view.rows.len() {
        if left == 0 {
            break;
        }
        let row = view.rows[i];
        let style = if i == view.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else {
            match row {
                Row::Header(_) => base.fg(theme.dir).add_modifier(Modifier::BOLD),
                Row::Kept(..) => base.add_modifier(Modifier::DIM),
                Row::Item(..) => base,
            }
        };
        for l in view.row_lines(row, w, now).into_iter().take(left) {
            let y = area.y + lines.len() as u16;
            spots::note_line(list, y, i as i32 - view.cursor as i32);
            lines.push(line(&l, style));
            left -= 1;
        }
        shown += 1;
    }
    view.page = shown.max(2) - 1;
    for _ in 0..left {
        lines.push(line("", base));
    }
    lines.push(line(&format!(" {keys}"), bar));
    lines.truncate(h);
    frame.render_widget(Paragraph::new(lines), area);
}
