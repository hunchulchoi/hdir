//! Tab in the `:` command line (HDIR-350): a worker reads what may match,
//! the answer is put in the line and several names are shown in a list above
//! it.

use std::collections::HashMap;
use std::sync::{Mutex, mpsc};

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::*;
use crate::complete::{self, Cand, Dialect, Fold, Matches, Place, Put, Word};
use crate::complete_run;
use crate::search_view::clean;

/// Folders read at once, at most.
const READERS: usize = 32;
/// A read this old is taken to hang: it holds back its own folder only.
const STUCK_AFTER: Duration = Duration::from_secs(5);
/// But a thread stays with it, and those have an end too.
const THREADS: usize = 64;
/// An Enter so soon after one that took a choice is that key held down.
const TOOK_GUARD: Duration = Duration::from_millis(300);
/// Names shown at a time.
const ROWS: u16 = 8;

/// The line a request or a list is about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    value: String,
    cursor: usize,
}

/// What the list lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    Nothing,
    /// The folder has more than is read.
    Folder,
    /// A `PATH` folder has not answered.
    Path,
}

/// A folder being read (its server, 0 for here, and its path) and since when.
type Reading = Arc<Mutex<HashMap<(usize, PathBuf), Instant>>>;

/// One Tab, waiting to be answered.
struct Request {
    line: Line,
    word: Word,
    dialect: complete::Dialect,
    /// The folder typed, and the beginning of a name.
    dir: String,
    typed: String,
}

enum Waiting {
    Folder(mpsc::Receiver<Result<(Matches, bool), String>>),
    /// The programs of `PATH`, until then.
    Programs(Instant),
}

struct Open {
    req: Request,
    /// What the line holds now.
    shown: Line,
    matches: Matches,
    cut: Cut,
    selected: Option<usize>,
}

/// What the completion of the command line holds between keys.
#[derive(Default)]
pub struct Completion {
    /// `PATH` as hdir got it.
    pub path_var: Option<OsString>,
    /// How long a first word waits for every `PATH` folder.
    pub path_wait: Duration,
    programs: complete_run::Programs,
    waiting: Option<(Request, Waiting)>,
    open: Option<Open>,
    /// A word about the last Tab, for this line.
    note: Option<(Line, String)>,
    /// Folders whose readers are still running.
    reading: Reading,
    /// When an Enter took a choice: that key held down must not run the line.
    took_enter: Option<Instant>,
}

impl Completion {
    pub fn new(path_var: Option<OsString>) -> Self {
        Completion {
            path_var,
            path_wait: Duration::from_millis(1500),
            ..Completion::default()
        }
    }
}

#[cfg(test)]
impl Completion {
    pub(super) fn hold_path_folder(&mut self, dir: PathBuf) {
        self.programs.hold(dir);
    }
}

fn lock(reading: &Reading) -> std::sync::MutexGuard<'_, HashMap<(usize, PathBuf), Instant>> {
    reading.lock().unwrap_or_else(|e| e.into_inner())
}

/// The value a candidate stands for, after the folder typed.
fn value_of(dir: &str, cand: &Cand, d: Dialect) -> String {
    let mut v = format!("{dir}{}", cand.name);
    if cand.dir {
        v.push(complete::folder_separator(dir, d));
    }
    v
}

/// The names that can be written, and begin as typed.
fn matching(names: Vec<Cand>, req: &Request, fold: Fold) -> Matches {
    let put = Put {
        word: &req.word,
        dialect: req.dialect,
    };
    let names = names
        .into_iter()
        .filter(|c| {
            // a cmdlet reads `\` in a name as a separator, on unix too
            !(req.dialect == Dialect::PowerShell && c.name.contains('\\'))
                && put
                    .text(&value_of(&req.dir, c, req.dialect), false)
                    .is_some()
        })
        .collect();
    complete::matching(names, &req.typed, fold)
}

impl Request {
    fn put(&self) -> Put<'_> {
        Put {
            word: &self.word,
            dialect: self.dialect,
        }
    }

    /// The line with `text` for the word, and `blank` after it.
    fn spliced(&self, text: &str, blank: bool) -> Line {
        let (value, cursor) = complete::splice(
            &self.line.value,
            self.word.start,
            self.word.end,
            text,
            blank,
        );
        Line { value, cursor }
    }
}

impl App {
    fn command_line(&self) -> Option<Line> {
        self.cmdline.as_ref().map(|c| Line {
            value: c.value.clone(),
            cursor: c.cursor,
        })
    }

    fn set_command_line(&mut self, line: &Line) {
        if let Some(c) = &mut self.cmdline {
            c.set(line.value.clone(), line.cursor);
        }
    }

    /// A key of the command line; true when completion has used it.
    pub(super) fn complete_key(&mut self, key: KeyEvent) -> bool {
        let now = self.command_line();
        let time = (self.mono)();
        // a window over the line has the list's place
        if self.tool_window().is_some() {
            self.complete.open = None;
            self.complete.waiting = None;
            return false;
        }
        let c = &mut self.complete;
        if matches!(key.code, KeyCode::Modifier(_)) {
            return c.open.is_some();
        }
        // (the time counts from the choice: swallowed Enters do not push it on)
        if let Some(took) = c.took_enter.take()
            && key.code == KeyCode::Enter
            && (key.kind == KeyEventKind::Repeat
                || time.saturating_duration_since(took) < TOOK_GUARD)
        {
            c.took_enter = Some(took);
            let why = crate::i18n::t(
                "이름을 골랐음. Enter를 한 번 더 누르면 실행",
                "Name taken. Press Enter again to run",
            );
            c.note = now.map(|line| (line, why.to_string()));
            return true;
        }
        c.note = None;
        let listed = c
            .open
            .as_ref()
            .is_some_and(|o| Some(&o.shown) == now.as_ref());
        if !listed {
            c.open = None;
        }
        let back = match key.code {
            KeyCode::BackTab => Some(true),
            KeyCode::Tab => Some(key.modifiers.contains(KeyModifiers::SHIFT)),
            _ => None,
        };
        if let Some(back) = back {
            if listed {
                self.choose(back);
            } else if self.complete.waiting.is_none() && !back {
                self.begin_completion();
            }
            return true;
        }
        let waited = self.complete.waiting.take().is_some();
        let Some(open) = self.complete.open.take() else {
            return waited && key.code == KeyCode::Esc;
        };
        match key.code {
            KeyCode::Esc => {
                self.set_command_line(&open.req.line);
                true
            }
            KeyCode::Enter => {
                if let Some(i) = open.selected
                    && !open.matches.items[i].dir
                    && !open.req.word.continues
                {
                    let (value, cursor) = complete::splice(
                        &open.shown.value,
                        open.shown.cursor,
                        open.shown.cursor,
                        "",
                        true,
                    );
                    self.set_command_line(&Line { value, cursor });
                }
                self.complete.took_enter = Some(time);
                true
            }
            // the choice shown stays, and the key does what it does
            _ => false,
        }
    }

    /// Tab / Shift+Tab in the list.
    fn choose(&mut self, back: bool) {
        let Some(open) = &mut self.complete.open else {
            return;
        };
        let n = open.matches.items.len();
        let next = match (open.selected, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        let cand = &open.matches.items[next];
        let value = value_of(&open.req.dir, cand, open.req.dialect);
        let Some(text) = open.req.put().text(&value, false) else {
            return;
        };
        open.selected = Some(next);
        open.shown = open.req.spliced(&text, false);
        if cand.dir {
            open.shown.cursor -= open.req.put().back(&text);
        }
        let shown = open.shown.clone();
        self.set_command_line(&shown);
    }

    fn say(&mut self, line: Line, note: &str) {
        self.complete.note = Some((line, note.to_string()));
    }

    fn begin_completion(&mut self) {
        let Some(line) = self.command_line() else {
            return;
        };
        let panel = self.active_panel();
        let session = panel.location.session().cloned();
        let base = panel.real_cwd();
        let dialect = complete::dialect(&self.shell_path, session.is_some());
        let word = complete::word_at(&line.value, line.cursor, dialect);
        // hdir's own `ssh` takes a server, not a file
        let own = line.value.split_whitespace().next();
        if word.opaque || (own == Some("ssh") && matches!(word.place, Place::Argument { .. })) {
            return;
        }
        let command = matches!(word.place, Place::Command { .. });
        let (dir, typed) = complete::split_path(&word.value, cfg!(windows) && session.is_none());
        let (dir, typed) = (dir.to_string(), typed.to_string());
        let mut req = Request {
            line,
            word,
            dialect,
            dir,
            typed,
        };
        if req.word.tilde && req.dir.is_empty() {
            // `~` alone is the home folder; `~name` is the shell's
            if req.typed == "~" && session.is_none() {
                req.typed.clear();
                let home = Cand {
                    name: "~".into(),
                    dir: true,
                };
                let m = matching(vec![home], &req, Fold::default());
                self.answer(req, m, Cut::Nothing);
            }
            return;
        }
        if command && req.dir.is_empty() {
            if session.is_some() {
                let note = crate::i18n::t(
                    "서버에서는 명령 이름을 완성하지 않음",
                    "Command names are not completed on a server",
                );
                self.say(req.line, note);
                return;
            }
            self.complete
                .programs
                .refresh(self.complete.path_var.as_deref(), (self.mono)());
            let until = (self.mono)() + self.complete.path_wait;
            self.complete.waiting = Some((req, Waiting::Programs(until)));
            self.poll_completion();
            return;
        }
        let folder = if req.word.tilde {
            if session.is_some() {
                let note = crate::i18n::t(
                    "서버에서는 ~ 경로를 완성하지 않음",
                    "~ paths are not completed on a server",
                );
                self.say(req.line, note);
                return;
            }
            let Some(home) = &self.home_dir else {
                return;
            };
            // (`~/` or `~\`, then the rest)
            match req.dir.get(2..) {
                Some("") => home.clone(),
                Some(rest) => home.join(rest),
                None => return,
            }
        } else if session.is_some() {
            if req.dir.starts_with('/') {
                PathBuf::from(&req.dir)
            } else {
                // (a server's path: always `/`)
                let mut p = base.into_os_string();
                if !req.dir.is_empty() {
                    p.push("/");
                    p.push(&req.dir);
                }
                PathBuf::from(p)
            }
        } else if req.dir.is_empty() {
            base
        } else {
            base.join(&req.dir)
        };
        let place = (
            session.as_ref().map_or(0, |s| Arc::as_ptr(s) as usize),
            folder.clone(),
        );
        let reading = Arc::clone(&self.complete.reading);
        let refused = {
            let now = (self.mono)();
            let mut busy = lock(&reading);
            let fresh = busy
                .values()
                .filter(|since| now.saturating_duration_since(**since) < STUCK_AFTER)
                .count();
            if busy.contains_key(&place) || fresh >= READERS || busy.len() >= THREADS {
                true
            } else {
                busy.insert(place.clone(), now);
                false
            }
        };
        if refused {
            let note = crate::i18n::t(
                "폴더가 아직 응답하지 않음",
                "The folder does not answer yet",
            );
            self.say(req.line, note);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let job = Request {
            line: req.line.clone(),
            word: req.word.clone(),
            dialect: req.dialect,
            dir: req.dir.clone(),
            typed: req.typed.clone(),
        };
        let mine = place.clone();
        let spawned = std::thread::Builder::new()
            .name("complete".into())
            .spawn(move || {
                let hidden = job.typed.starts_with('.');
                let read = match &session {
                    Some(s) => complete_run::list_remote(s, &folder, hidden),
                    None => complete_run::list_dir(&folder, hidden, complete_run::READ_LIMIT)
                        .map_err(|e| e.to_string()),
                };
                let answer = read.map(|(mut names, more)| {
                    if matches!(job.word.place, Place::Argument { cd: true }) {
                        names.retain(|c| c.dir);
                    }
                    (matching(names, &job, Fold::here(session.is_some())), more)
                });
                lock(&reading).remove(&place);
                let _ = tx.send(answer);
            });
        match spawned {
            Ok(_) => self.complete.waiting = Some((req, Waiting::Folder(rx))),
            Err(e) => {
                lock(&self.complete.reading).remove(&mine);
                self.say(req.line, &e.to_string());
            }
        }
    }

    /// The names a first word can be.
    fn command_names(&self, req: &Request) -> Matches {
        let first = matches!(req.word.place, Place::Command { first: true });
        let own: &[&str] = if first {
            &["cd", "local", "ssh"]
        } else {
            &["cd"]
        };
        let aliases = self
            .aliases
            .entries()
            .iter()
            .filter(|_| first)
            .map(|a| a.name.as_str());
        let names = own
            .iter()
            .copied()
            .chain(aliases)
            .chain(self.complete.programs.names())
            .map(|n| Cand {
                name: n.to_string(),
                dir: false,
            })
            .collect();
        matching(names, req, Fold::here(false))
    }

    /// Take an answer that has come; true when the screen changes.
    fn poll_completion(&mut self) -> bool {
        self.complete.programs.poll();
        let now = self.command_line();
        let Some((req, waiting)) = self.complete.waiting.take() else {
            return false;
        };
        if Some(&req.line) != now.as_ref() {
            return true;
        }
        match waiting {
            Waiting::Programs(until) => {
                if !self.complete.programs.settled() {
                    if (self.mono)() < until {
                        self.complete.waiting = Some((req, Waiting::Programs(until)));
                        return false;
                    }
                    self.complete.programs.give_up();
                }
                let cut = if self.complete.programs.complete() {
                    Cut::Nothing
                } else {
                    Cut::Path
                };
                let m = self.command_names(&req);
                self.answer(req, m, cut);
            }
            Waiting::Folder(rx) => match rx.try_recv() {
                Ok(Ok((m, more))) => {
                    let cut = if more { Cut::Folder } else { Cut::Nothing };
                    self.answer(req, m, cut);
                }
                Ok(Err(why)) => self.say(req.line, &why),
                Err(mpsc::TryRecvError::Empty) => {
                    self.complete.waiting = Some((req, Waiting::Folder(rx)));
                    return false;
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            },
        }
        true
    }

    pub(super) fn tick_complete(&mut self) -> bool {
        let now = self.command_line();
        let stale = self
            .complete
            .open
            .as_ref()
            .is_some_and(|o| Some(&o.shown) != now.as_ref());
        if stale {
            self.complete.open = None;
        }
        self.poll_completion() || stale
    }

    fn answer(&mut self, req: Request, matches: Matches, cut: Cut) {
        if matches.total == 0 {
            let note = match cut {
                Cut::Path => crate::i18n::t(
                    "완성할 이름 없음 (PATH 폴더 일부가 응답 없음)",
                    "No match (a PATH folder did not answer)",
                ),
                _ => crate::i18n::t("완성할 이름 없음", "No match"),
            };
            self.say(req.line, note);
            return;
        }
        if matches.total == 1 && cut == Cut::Nothing {
            let cand = &matches.items[0];
            let value = value_of(&req.dir, cand, req.dialect);
            if let Some(text) = req.put().text(&value, false) {
                let mut line = req.spliced(&text, !cand.dir && !req.word.continues);
                if cand.dir {
                    line.cursor -= req.put().back(&text);
                }
                self.set_command_line(&line);
            }
            return;
        }
        let mut shown = req.line.clone();
        let fold = Fold::here(self.active_panel().location.is_remote());
        // (the names a folder did not give may begin otherwise; a `PATH`
        // folder that is silent is no reason to hold the others back)
        if cut != Cut::Folder && complete::longer(&matches.common, &req.typed, fold) {
            let value = format!("{}{}", req.dir, matches.common);
            // what follows must not end up inside a quote left open here
            let last = req.word.end >= req.line.value.chars().count();
            if let Some(text) = req.put().text(&value, last) {
                shown = req.spliced(&text, false);
                self.set_command_line(&shown);
            }
        }
        self.complete.open = Some(Open {
            req,
            shown,
            matches,
            cut,
            selected: None,
        });
    }

    /// The list, or a word about the last Tab, above the command line.
    pub(super) fn draw_completion(&self, frame: &mut Frame) {
        let Some(now) = self.command_line() else {
            return;
        };
        if self.dialog.is_some() || self.tool_window().is_some() {
            return;
        }
        let area = frame.area();
        let input = match self.mode {
            Mode::Classic => ui::classic_areas(area).status,
            Mode::Dev => {
                let a = ui::layout(self.mode, area);
                a.command.unwrap_or(a.status)
            }
        };
        // (the header keeps its row)
        let room = input.y.saturating_sub(1);
        // (a blank before the text)
        if room == 0 || input.width < 2 {
            return;
        }
        let mut rows: Vec<(String, bool)> = Vec::new();
        let c = &self.complete;
        if let Some(open) = c.open.as_ref().filter(|o| o.shown == now) {
            let all = &open.matches.items;
            let mut take = all.len().min(usize::from(ROWS.min(room)));
            let more = open.cut != Cut::Nothing || open.matches.total > take;
            if more && take == usize::from(room) {
                take -= 1;
            }
            let from = open
                .selected
                .map_or(0, |i| (i + 1).saturating_sub(take))
                .min(all.len() - take);
            for (i, cand) in all.iter().enumerate().skip(from).take(take) {
                let slash = if cand.dir { "/" } else { "" };
                rows.push((
                    format!("{}{slash}", clean(&cand.name)),
                    open.selected == Some(i),
                ));
            }
            if more {
                let left = open.matches.total - take;
                let cut = match open.cut {
                    Cut::Nothing => "",
                    Cut::Folder => crate::i18n::t(" (일부만 읽음)", " (partly read)"),
                    Cut::Path => crate::i18n::t(" (PATH 일부 응답 없음)", " (PATH: partly read)"),
                };
                rows.push((
                    crate::tr!("… 외 {left}개{cut}", "… {left} more{cut}"),
                    false,
                ));
            }
        } else if let Some((line, note)) = &c.note
            && *line == now
        {
            rows.push((clean(note), false));
        } else if c.waiting.as_ref().is_some_and(|(r, _)| r.line == now) {
            rows.push((crate::i18n::t("찾는 중…", "Looking…").to_string(), false));
        }
        if rows.is_empty() {
            return;
        }
        let wide = rows.iter().map(|(t, _)| t.width()).max().unwrap_or(0) + 2;
        let width = u16::try_from(wide).unwrap_or(u16::MAX).min(input.width);
        let height = rows.len() as u16;
        let rect = Rect::new(input.x, input.y - height, width, height);
        crate::dialog::clear(frame, rect);
        let theme = &self.theme;
        let plain = Style::default().fg(theme.status_fg).bg(theme.status_bg);
        for (y, (text, selected)) in rows.iter().enumerate() {
            let style = if *selected {
                plain.add_modifier(Modifier::REVERSED)
            } else {
                plain
            };
            let mut row = String::from(" ");
            let mut used = 1;
            for ch in text.chars() {
                let w = ch.width().unwrap_or(0);
                if used + w > usize::from(width) {
                    break;
                }
                used += w;
                row.push(ch);
            }
            row.push_str(&" ".repeat(usize::from(width) - used));
            frame.render_widget(
                Paragraph::new(row).style(style),
                Rect::new(rect.x, rect.y + y as u16, width, 1),
            );
        }
    }

    /// A folder whose reader never comes back.
    #[cfg(test)]
    pub(super) fn completion_hang(&mut self, folder: PathBuf) {
        let now = (self.mono)();
        lock(&self.complete.reading).insert((0, folder), now);
    }

    #[cfg(test)]
    pub(super) fn completion_waiting(&self) -> bool {
        self.complete.waiting.is_some()
    }

    #[cfg(test)]
    pub(super) fn completion_busy(&self) -> bool {
        !lock(&self.complete.reading).is_empty()
    }

    #[cfg(test)]
    pub(super) fn completion_names(&self) -> Vec<String> {
        self.complete.open.as_ref().map_or_else(Vec::new, |o| {
            o.matches
                .items
                .iter()
                .map(|c| format!("{}{}", c.name, if c.dir { "/" } else { "" }))
                .collect()
        })
    }
}

#[cfg(test)]
mod tests;
