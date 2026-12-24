//! The Git pane (HDIR-329): the changed files of the repository of a folder,
//! read only. git never runs on the UI thread: a worker reads the
//! repository, another one the two sides of a diff.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::{CompareView, sanitize};
use crate::git::{self, Item, Section, Side, Status};
use crate::git_run::{Doing, Reader, Refused, Repo, Trouble};
use crate::git_trust::{self, Seal};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::theme::Theme;
use crate::ui::{fit_width, tail_width};

/// What a key asks of the app.
pub enum Outcome {
    None,
    Close,
    Unfocus,
    Notice(String),
    /// Open this compare over everything.
    Diff(Box<CompareView>),
    /// Show this file in the panel.
    GoTo(PathBuf),
    Edit(PathBuf),
    /// Ask first: this link leads out of the repository's files, to there.
    EditAway(PathBuf, PathBuf),
    /// Ask whether to open the repository all the same.
    AskTrust(Refused),
}

/// What was read of the repository.
struct Shown {
    repo: Repo,
    doing: Option<Doing>,
    status: Status,
    /// Files that are not downloaded, which the status leaves out.
    left_out: usize,
}

/// Opens the repository of a folder, as far as the user allowed it. Done
/// anew for every read: the settings may have changed.
#[derive(Clone)]
struct Opener {
    reader: Arc<Reader>,
    /// The folder the pane was opened on, then the top of its repository.
    dir: PathBuf,
    /// `dir` is the top of the repository the pane is about: it was read.
    known: bool,
    /// The folder of `git-trust.toml`; `None`: a yes is for this pane only.
    trust: Option<PathBuf>,
    /// What the user said yes to in this pane.
    yes: Option<Seal>,
}

impl Opener {
    /// Blocking.
    fn open(&self, stop: &dyn Fn() -> bool) -> Result<Repo, Trouble> {
        let trusted = |seal: &Seal| {
            self.yes.as_ref() == Some(seal)
                || self
                    .trust
                    .as_deref()
                    .is_some_and(|folder| git_trust::load(folder).contains(seal))
        };
        let got = self.reader.open(&self.dir, &trusted, stop);
        // another one around it is not shown, nor asked about, when the
        // pane's own is gone
        let top = match &got {
            Ok(repo) => &repo.top,
            Err(Trouble::Settings(refused)) => &refused.top,
            Err(_) => return got,
        };
        if self.known && *top != self.dir {
            return Err(Trouble::Gone(top.clone()));
        }
        got
    }

    fn look(&self, stop: &AtomicBool) -> Result<Shown, Trouble> {
        let stop = || stop.load(Ordering::Relaxed);
        let repo = self.open(&stop)?;
        let (status, left_out) = self.reader.status(&repo, &stop)?;
        Ok(Shown {
            doing: repo.doing(),
            repo,
            status,
            left_out,
        })
    }
}

struct Answer {
    result: Result<Shown, Trouble>,
    /// Why the yes could not be written down.
    unsaved: Option<String>,
}

/// A read under way; it stops when this is dropped.
struct Job {
    rx: Receiver<Answer>,
    stop: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    Head(Section, usize),
    /// An index into the items of the status.
    Item(usize),
    Note(String),
}

pub struct GitPane {
    opener: Opener,
    job: Option<Job>,
    /// Read again when the job is done.
    again: bool,
    shown: Option<Shown>,
    /// Why the last read gave nothing; `shown` is from before then.
    trouble: Option<Trouble>,
    /// Why the yes could not be written down.
    unsaved: Option<String>,
    rows: Vec<Row>,
    cursor: usize,
    top: usize,
    page: usize,
    filter: String,
    /// Keys go into the filter.
    typing: bool,
    /// The first line shown of why there is no list, and the last one that
    /// can be.
    why_top: usize,
    why_end: usize,
    pub full: bool,
    pub focused: bool,
}

impl GitPane {
    pub fn open(reader: Arc<Reader>, dir: PathBuf, trust: Option<PathBuf>) -> Self {
        let mut pane = Self {
            opener: Opener {
                reader,
                dir,
                known: false,
                trust,
                yes: None,
            },
            job: None,
            again: false,
            shown: None,
            trouble: None,
            unsaved: None,
            rows: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            typing: false,
            why_top: 0,
            why_end: 0,
            full: false,
            focused: false,
        };
        pane.read(None);
        pane
    }

    pub fn loading(&self) -> bool {
        self.job.is_some()
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    /// Read everything again. One read at a time: asked for during one, it
    /// follows that one, which may have looked before the change.
    pub fn reload(&mut self) {
        if self.job.is_some() {
            self.again = true;
        } else {
            self.read(None);
        }
    }

    /// The user said yes to the settings `seal` of the repository `own`.
    pub fn trust(&mut self, own: PathBuf, seal: Seal) {
        self.opener.yes = Some(seal.clone());
        self.unsaved = None;
        self.read(Some((own, seal)));
    }

    fn read(&mut self, yes: Option<(PathBuf, Seal)>) {
        self.again = false;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (opener, stopped) = (self.opener.clone(), Arc::clone(&stop));
        // a thread that cannot start leaves `rx` disconnected
        let _ = std::thread::Builder::new()
            .name("hdir-git".into())
            .spawn(move || {
                let unsaved = match (yes, &opener.trust) {
                    (Some((own, seal)), Some(folder)) => {
                        git_trust::remember(folder, &own, &seal).err()
                    }
                    _ => None,
                };
                let result = opener.look(&stopped);
                let _ = tx.send(Answer { result, unsaved });
            });
        self.job = Some(Job { rx, stop });
    }

    /// Take what the worker sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };
        let answer = match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(answer) => answer,
            Err(TryRecvError::Disconnected) => Answer {
                result: Err(Trouble::Failed(
                    t("읽기가 중단됨", "reading was interrupted").into(),
                )),
                unsaved: None,
            },
        };
        self.job = None;
        self.why_top = 0;
        if answer.unsaved.is_some() {
            self.unsaved = answer.unsaved;
        }
        match answer.result {
            Ok(shown) => {
                let here = self.selected().map(place);
                self.trouble = None;
                self.opener.dir.clone_from(&shown.repo.top);
                self.opener.known = true;
                self.shown = Some(shown);
                self.build(here);
            }
            // the list from before stays, dimmed
            Err(why) => self.trouble = Some(why),
        }
        if self.again {
            self.read(None);
        }
        true
    }

    /// Enter asks whether to open the repository all the same.
    pub fn asks(&self) -> bool {
        matches!(&self.trouble, Some(Trouble::Settings(r)) if r.ask.is_some())
    }

    /// How many files are listed.
    #[cfg(test)]
    pub fn rows_for_test(&self) -> usize {
        let items = self.rows.iter().filter(|r| matches!(r, Row::Item(_)));
        items.count()
    }

    /// As if git had more to tell than was read.
    #[cfg(test)]
    pub fn partial_for_test(&mut self, left_out: usize) {
        if let Some(shown) = &mut self.shown {
            shown.status.cut = true;
            shown.left_out = left_out;
        }
        self.build(None);
    }

    fn items(&self) -> &[Item] {
        self.shown.as_ref().map_or(&[], |s| &s.status.items)
    }

    fn selected(&self) -> Option<&Item> {
        match self.rows.get(self.cursor) {
            Some(Row::Item(i)) => self.items().get(*i),
            _ => None,
        }
    }

    /// The rows for the filter, the cursor on the file `keep` if it is still
    /// there (in another part of the list, if need be).
    fn build(&mut self, keep: Option<(Section, OsString)>) {
        let needle = self.filter.to_lowercase();
        let mut rows = Vec::new();
        if let Some(shown) = &self.shown {
            let st = &shown.status;
            let fits = |item: &Item| {
                needle.is_empty()
                    || item
                        .change
                        .path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&needle)
            };
            let found: Vec<usize> = (0..st.items.len())
                .filter(|&i| fits(&st.items[i]))
                .collect();
            for part in found.chunk_by(|&a, &b| st.items[a].section == st.items[b].section) {
                rows.push(Row::Head(st.items[part[0]].section, part.len()));
                rows.extend(part.iter().map(|&i| Row::Item(i)));
            }
            if found.is_empty() {
                let text = if needle.is_empty() {
                    t("변경 없음", "No changes")
                } else {
                    t("맞는 파일 없음", "No file matches")
                };
                rows.push(Row::Note(text.into()));
            }
        }
        self.rows = rows;
        let at = |want: &dyn Fn(&Item) -> bool| {
            self.rows
                .iter()
                .position(|r| matches!(r, Row::Item(i) if want(&self.items()[*i])))
        };
        let found = keep.and_then(|(section, path)| {
            at(&|i| i.section == section && i.change.path == path)
                .or_else(|| at(&|i| i.change.path == path))
        });
        self.cursor = found.unwrap_or(self.cursor.min(self.rows.len().saturating_sub(1)));
        self.settle();
    }

    /// Put the cursor on a file.
    fn settle(&mut self) {
        let is = |i: &usize| matches!(self.rows.get(*i), Some(Row::Item(_)));
        if let Some(i) = (self.cursor..self.rows.len())
            .find(is)
            .or_else(|| (0..self.cursor).rev().find(is))
        {
            self.cursor = i;
        }
    }

    fn move_by(&mut self, d: isize) {
        // a reason longer than its room is read first, then the list
        let to = self.why_top.saturating_add_signed(d).min(self.why_end);
        if to != self.why_top {
            self.why_top = to;
            return;
        }
        let at: Vec<usize> = (0..self.rows.len())
            .filter(|&i| matches!(self.rows[i], Row::Item(_)))
            .collect();
        let Some(last) = at.len().checked_sub(1) else {
            return;
        };
        let here = at.iter().position(|&i| i >= self.cursor).unwrap_or(last);
        self.cursor = at[here.saturating_add_signed(d).min(last)];
    }

    fn set_filter(&mut self, filter: String) {
        let here = self.selected().map(place);
        self.filter = filter;
        self.build(here);
    }

    /// Enter: the diff, or the question when the repository is not open.
    fn enter(&self) -> Outcome {
        match &self.trouble {
            Some(Trouble::Settings(refused)) if refused.ask.is_some() => {
                return Outcome::AskTrust(refused.clone());
            }
            Some(why) => return Outcome::Notice(why.text()),
            None => {}
        }
        let Some(item) = self.selected() else {
            return Outcome::None;
        };
        if item.folder {
            return Outcome::Notice(
                t(
                    "추적하지 않는 폴더: o로 패널에서 열기",
                    "An untracked folder: o shows it in the panel",
                )
                .into(),
            );
        }
        let opener = self.opener.clone();
        let open = move |stop: &dyn Fn() -> bool| opener.open(stop);
        let reader = Arc::clone(&self.opener.reader);
        Outcome::Diff(Box::new(crate::git_diff::view(reader, open, item.clone())))
    }

    /// Where the selected file is on this computer.
    fn file(&self) -> Result<(&Item, PathBuf), Outcome> {
        let (Some(item), Some(shown)) = (self.selected(), &self.shown) else {
            return Err(Outcome::None);
        };
        match git::on_disk(&shown.repo.top, &item.change.path) {
            Some(path) => Ok((item, path)),
            None => Err(Outcome::Notice(
                t(
                    "이 컴퓨터에서 쓸 수 없는 파일 이름",
                    "A file name this computer cannot use",
                )
                .into(),
            )),
        }
    }

    fn go(&self) -> Outcome {
        match self.file() {
            Ok((_, path)) => Outcome::GoTo(path),
            Err(out) => out,
        }
    }

    fn edit(&self) -> Outcome {
        let (item, path) = match self.file() {
            Ok(found) => found,
            Err(out) => return out,
        };
        if item.folder || item.change.is_submodule() {
            Outcome::Notice(t("폴더는 편집할 수 없음", "A folder cannot be edited").into())
        } else if item.change.new == Side::None || self.gone_since(item) {
            Outcome::Notice(t("지워진 파일", "The file is deleted").into())
        } else {
            let repo = &self.shown.as_ref().expect("the item is of it").repo;
            match leads_away(repo, &path) {
                Some(to) => Outcome::EditAway(path, to),
                None => Outcome::Edit(path),
            }
        }
    }

    /// Staged, and then deleted in the work tree.
    fn gone_since(&self, item: &Item) -> bool {
        let gone = |i: &Item| {
            i.section == Section::Changed
                && i.change.new == Side::None
                && i.change.path == item.change.path
        };
        item.section == Section::Staged && self.items().iter().any(gone)
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let own = if self.typing {
            self.typing_key(&key, plain)
        } else if plain {
            self.command_key(&key)
        } else {
            None
        };
        match own {
            Some(out) => out,
            None => km
                .lookup(Context::Panel, &key)
                .map_or(Outcome::None, |action| self.act(action)),
        }
    }

    /// Keys while the filter is being typed; `None`: not a key of the input.
    fn typing_key(&mut self, key: &KeyEvent, plain: bool) -> Option<Outcome> {
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.set_filter(String::new());
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                let mut filter = self.filter.clone();
                if filter.pop().is_none() {
                    self.typing = false;
                }
                self.set_filter(filter);
            }
            KeyCode::Char(c) if plain && !c.is_control() => {
                let filter = format!("{}{c}", self.filter);
                self.set_filter(filter);
            }
            _ => return None,
        }
        Some(Outcome::None)
    }

    /// The keys of the pane itself.
    fn command_key(&mut self, key: &KeyEvent) -> Option<Outcome> {
        let out = match key.code {
            KeyCode::Enter => self.enter(),
            KeyCode::Char('o') => self.go(),
            KeyCode::Char('e') | KeyCode::F(4) => self.edit(),
            KeyCode::Char('/') => self.act(Action::Filter),
            KeyCode::Char('r') | KeyCode::F(5) => {
                self.reload();
                Outcome::None
            }
            KeyCode::Char('f') => self.act(Action::View),
            KeyCode::Char('x') => Outcome::Close,
            KeyCode::Esc => self.back(),
            _ => return None,
        };
        Some(out)
    }

    /// One step back: the filter, the full screen, the pane.
    fn back(&mut self) -> Outcome {
        if !self.filter.is_empty() {
            self.set_filter(String::new());
        } else if self.full {
            self.full = false;
        } else {
            return Outcome::Close;
        }
        Outcome::None
    }

    /// A panel-context action (a key's, or a leader menu entry's).
    pub fn act(&mut self, action: Action) -> Outcome {
        match action {
            Action::CursorUp => self.move_by(-1),
            Action::CursorDown => self.move_by(1),
            Action::PageUp => self.move_by(-(self.page.max(1) as isize)),
            Action::PageDown => self.move_by(self.page.max(1) as isize),
            Action::Home => self.move_by(isize::MIN / 2),
            Action::End => self.move_by(isize::MAX / 2),
            Action::Enter => return self.enter(),
            Action::Edit => return self.edit(),
            Action::ShowFolder => return self.go(),
            Action::Filter => self.typing = true,
            Action::View => self.full = !self.full,
            Action::Quit | Action::Git => return Outcome::Close,
            Action::Cancel => return self.back(),
            Action::SwitchPanel => {
                self.typing = false;
                return Outcome::Unfocus;
            }
            _ => {}
        }
        Outcome::None
    }
}

/// Where the link `path` leads, when that is none of the repository's files
/// (git's own are not). On the UI thread, as the check of the editor that
/// follows.
fn leads_away(repo: &Repo, path: &std::path::Path) -> Option<PathBuf> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        return None;
    }
    if std::fs::canonicalize(path).is_err() {
        // to nothing, or to where only its own words tell
        return Some(std::fs::read_link(path).unwrap_or_default());
    }
    let real = crate::cloud::resolved(path);
    let inside = real.starts_with(crate::cloud::resolved(&repo.top))
        && !real.starts_with(crate::cloud::resolved(&repo.own));
    (!inside).then_some(real)
}

/// Which line of the list `item` is.
fn place(item: &Item) -> (Section, OsString) {
    (item.section, item.change.path.clone())
}

fn section_name(section: Section) -> &'static str {
    match section {
        Section::Conflict => t("충돌", "Conflicts"),
        Section::Staged => t("stage됨", "Staged"),
        Section::Changed => t("바뀜", "Changed"),
        Section::Untracked => t("추적 안 함", "Untracked"),
    }
}

fn doing_name(doing: Doing) -> &'static str {
    match doing {
        Doing::Merge => t("병합 중", "merging"),
        Doing::Rebase => t("rebase 중", "rebasing"),
        Doing::CherryPick => t("cherry-pick 중", "cherry-picking"),
        Doing::Revert => t("revert 중", "reverting"),
        Doing::Bisect => t("bisect 중", "bisecting"),
    }
}

/// `s` cut into lines of at most `width` cells.
fn wrap(s: &str, width: usize) -> Vec<String> {
    crate::cleanup_view::wrap(s, width)
}

impl GitPane {
    /// The branch, and how far it is from its upstream.
    fn head(&self) -> Option<String> {
        let shown = self.shown.as_ref()?;
        let st = &shown.status;
        let mut text = match (&st.branch, &st.head) {
            (Some(branch), Some(_)) => branch.clone(),
            (Some(branch), None) => {
                crate::tr!("{branch} (첫 커밋 전)", "{branch} (no commits yet)")
            }
            (None, Some(oid)) => {
                crate::tr!("HEAD 분리됨 {}", "detached HEAD {}", oid.short())
            }
            (None, None) => "HEAD".into(),
        };
        if let Some((ahead, behind)) = st.ahead_behind {
            text += &format!(" ↑{ahead} ↓{behind}");
        }
        if let Some(doing) = shown.doing {
            text += &format!(" · {}", doing_name(doing));
        }
        Some(text)
    }

    /// The pane's title: what matters first, where a narrow window keeps it.
    fn title(&self) -> String {
        let mut title = " Git".to_string();
        if let Some(shown) = &self.shown
            && let Some(name) = shown.repo.top.file_name()
        {
            title += &format!(" · {}", name.to_string_lossy());
        }
        if let Some(head) = self.head() {
            title += &format!(" · {head}");
        }
        if self.shown.is_some() {
            let more = self.shown.as_ref().is_some_and(|s| s.status.cut);
            let n = format!("{}{}", self.items().len(), if more { "+" } else { "" });
            title += &crate::tr!(" · 변경 {n}", " · {n} changed");
        }
        if !self.filter.is_empty() {
            title += &format!(" · /{}", self.filter);
        }
        if self.loading() {
            title += t(" · 읽는 중", " · loading");
        }
        sanitize(&title)
    }

    fn row_line(&self, row: &Row, width: usize) -> String {
        match row {
            Row::Head(section, n) => {
                fit_width(&format!(" ── {} ({n}) ──", section_name(*section)), width)
            }
            Row::Note(text) => fit_width(&format!(" {}", sanitize(text)), width),
            Row::Item(i) => {
                let item = &self.items()[*i];
                let path = sanitize(&item.change.path.to_string_lossy());
                let folder = if item.folder { "/" } else { "" };
                let path = tail_width(&format!("{path}{folder}"), width.saturating_sub(4));
                fit_width(&format!(" {}  {path}", item.change.letter), width)
            }
        }
    }

    /// The line under the list: the file under the cursor.
    fn detail(&self, width: usize) -> String {
        if self.why_end > 0 {
            return crate::tr!(
                "↑↓ 까닭 모두 보기 ({}/{})",
                "↑↓ read all of the reason ({}/{})",
                self.why_top + 1,
                self.why_end + 1
            );
        }
        let Some(item) = self.selected() else {
            return String::new();
        };
        let mut state = section_name(item.section).to_string();
        let also = |section| {
            let same = |i: &Item| i.section == section && i.change.path == item.change.path;
            self.items().iter().any(same)
        };
        match item.section {
            Section::Changed if also(Section::Staged) => {
                state += t(" (stage한 뒤 또 바뀜)", " (again after staging)");
            }
            Section::Staged if also(Section::Changed) => {
                state += t(" (그 뒤 또 바뀜)", " (changed again since)");
            }
            _ => {}
        }
        if item.change.is_submodule() {
            state += t(" · 하위 저장소", " · submodule");
        }
        let path = sanitize(&item.change.path.to_string_lossy());
        let room = width.saturating_sub(state.width() + 3);
        format!("{} · {state}", tail_width(&path, room))
    }

    /// What is told above the list: why it is not there or old, what to do,
    /// that a yes was not kept, and what the list lacks. Whether it is trouble comes with it.
    fn told(&self, width: usize) -> Vec<(bool, String)> {
        let room = width.saturating_sub(2);
        let mut said = Vec::new();
        if let Some(why) = &self.trouble {
            said.push((true, why.text()));
            if self.asks() {
                let text = t("Enter: 믿고 열기 (물어봄)", "Enter: open it anyway (asks)");
                said.push((true, text.into()));
            }
        }
        if let Some(why) = &self.unsaved {
            said.push((
                false,
                crate::tr!(
                    "이번에만 열림, 기록하지 못함: {why}",
                    "Open this time only, the answer was not kept: {why}"
                ),
            ));
        }
        if let Some(shown) = &self.shown {
            if shown.status.cut {
                let text = t(
                    "더 있음: 변경이 많아 일부만 읽음",
                    "There are more: too many changes, some read",
                );
                said.push((false, text.into()));
            }
            if shown.left_out > 0 {
                said.push((
                    false,
                    crate::tr!(
                        "내려받지 않은 파일 {}개는 확인하지 않음",
                        "{} files that are not downloaded were not looked at",
                        shown.left_out
                    ),
                ));
            }
        }
        let lines = |(bad, text): (bool, String)| {
            wrap(&sanitize(&text), room)
                .into_iter()
                .map(move |l| (bad, l))
        };
        said.into_iter().flat_map(lines).collect()
    }
}

/// The key hint for the footer. `menu`: the leader key, when there is one;
/// `asks`: Enter is not for a diff now (see [`GitPane::asks`]).
pub fn hint(width: usize, menu: Option<char>, asks: bool) -> String {
    let mut items: Vec<String> = vec![
        format!("Esc {}", t("닫기", "close")),
        if asks {
            format!("Enter {}", t("믿고 열기", "open anyway"))
        } else {
            format!("Enter {}", t("차이 보기", "diff"))
        },
        format!("o {}", t("패널에서 보기", "show in panel")),
        format!("e {}", t("편집", "edit")),
        format!("/ {}", t("거르기", "filter")),
        format!("r {}", t("새로고침", "reload")),
        format!("f {}", t("전체", "full")),
    ];
    if let Some(c) = menu {
        items.insert(1, format!("{c} {}", t("메뉴", "menu")));
    }
    for n in (1..=items.len()).rev() {
        // leaving comes last on the screen
        let mut shown: Vec<&str> = items.iter().take(n).map(String::as_str).collect();
        shown.rotate_left(1);
        let text = shown.join(" · ");
        if text.width() <= width {
            return text;
        }
    }
    items.swap_remove(0)
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut GitPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let focused = pane.focused || pane.full;
    let mut border = Style::default()
        .fg(if focused {
            theme.border_active
        } else {
            theme.border
        })
        .bg(theme.preview_bg);
    if focused {
        border = border.add_modifier(Modifier::BOLD);
    }
    let room = usize::from(area.width).saturating_sub(3);
    let title = fit_width(&pane.title(), room);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(Line::styled(format!("{} ", title.trim_end()), border))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    // on a low screen the keys stay, a file, the first line above the
    // list; then the line of the file, and the rule
    let height = usize::from(inner.height);
    let told = pane.told(w);
    let listed = usize::from(!pane.rows.is_empty());
    let must = 1 + listed + told.len().min(1);
    let (detail, rule) = (height > must, height > must + 1);
    let room = height.saturating_sub(1 + usize::from(detail) + usize::from(rule));
    let above = room.saturating_sub(listed);
    // (what is no trouble is short, and not worth the keys of the list)
    pane.why_end = match pane.trouble {
        Some(_) if above > 0 => told.len().saturating_sub(above),
        _ => 0,
    };
    pane.why_top = pane.why_top.min(pane.why_end);
    let mut lines: Vec<Line> = told
        .iter()
        .skip(pane.why_top)
        .take(above)
        .map(|(bad, l)| {
            let colour = if *bad { theme.error } else { theme.symlink };
            Line::styled(fit_width(&format!(" {l}"), w), base.fg(colour))
        })
        .collect();
    if pane.shown.is_none() && pane.trouble.is_none() {
        let text = t("읽는 중…", "Loading…");
        lines.push(Line::styled(fit_width(&format!(" {text}"), w), base));
    }
    let body = room.saturating_sub(lines.len());
    pane.page = body.max(1);
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    // the heading above the first file stays in view
    if pane.cursor < body {
        pane.top = 0;
    }
    let old = pane.trouble.is_some();
    for i in pane.top..(pane.top + body).min(pane.rows.len()) {
        let row = &pane.rows[i];
        let style = match row {
            Row::Item(_) if i == pane.cursor => {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            }
            // from before the read that failed
            _ if old => base.fg(theme.hidden),
            Row::Head(..) => base.add_modifier(Modifier::BOLD),
            Row::Note(_) => base.fg(theme.symlink),
            Row::Item(n) => match pane.items()[*n].section {
                Section::Conflict => base.fg(theme.error),
                Section::Staged => base.fg(theme.exec),
                Section::Changed => base,
                Section::Untracked => base.fg(theme.hidden),
            },
        };
        lines.push(Line::styled(pane.row_line(row, w), style));
    }
    lines.truncate(room);
    lines.resize(room, Line::styled(" ".repeat(w), base));
    if rule {
        lines.push(Line::styled("─".repeat(w), base));
    }
    if detail {
        let detail = pane.detail(w.saturating_sub(1));
        lines.push(Line::styled(fit_width(&format!(" {detail}"), w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = if pane.typing {
        let keys = t("Enter 끝 · Esc 지움", "Enter done · Esc clear");
        let room = w.saturating_sub(keys.width() + 6);
        let typed = tail_width(&sanitize(&pane.filter), room);
        format!("/{typed}_  {keys}")
    } else {
        hint.to_string()
    };
    lines.push(Line::styled(fit_width(&format!(" {foot}"), w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}
