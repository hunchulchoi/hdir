//! Tab in the `:` command line (HDIR-350): a worker reads what may match,
//! the answer is put in the line and several names are shown in a list above
//! it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::*;
use crate::complete::{self, Cand, Fold, Matches, Place, Put, Word};
use crate::complete_run;
use crate::search_view::clean;

/// Readers that have not come back at once, at most.
const READERS: usize = 4;
/// Names shown at a time.
const ROWS: u16 = 8;

/// The line a request or a list is about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    value: String,
    cursor: usize,
}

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
    /// More was there than was read.
    partial: bool,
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
    /// Folder readers still running.
    readers: Arc<AtomicUsize>,
    /// A held Enter that took a choice must not run the line.
    took_enter: bool,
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

/// The value a candidate stands for, after the folder typed.
fn value_of(dir: &str, cand: &Cand) -> String {
    let mut v = format!("{dir}{}", cand.name);
    if cand.dir {
        v.push(complete::folder_separator(dir));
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
        .filter(|c| put.text(&value_of(&req.dir, c), false).is_some())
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
        let c = &mut self.complete;
        if matches!(key.code, KeyCode::Modifier(_)) {
            return c.open.is_some();
        }
        if std::mem::take(&mut c.took_enter)
            && key.code == KeyCode::Enter
            && key.kind == KeyEventKind::Repeat
        {
            c.took_enter = true;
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
                self.complete.took_enter = true;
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
        let value = value_of(&open.req.dir, &open.matches.items[next]);
        let Some(text) = open.req.put().text(&value, false) else {
            return;
        };
        open.selected = Some(next);
        open.shown = open.req.spliced(&text, false);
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
                self.answer(req, m, false);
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
        if self.complete.readers.load(Ordering::SeqCst) >= READERS {
            let note = crate::i18n::t("폴더가 응답하지 않음", "The folders do not answer");
            self.say(req.line, note);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let readers = Arc::clone(&self.complete.readers);
        readers.fetch_add(1, Ordering::SeqCst);
        let job = Request {
            line: req.line.clone(),
            word: req.word.clone(),
            dialect: req.dialect,
            dir: req.dir.clone(),
            typed: req.typed.clone(),
        };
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
                readers.fetch_sub(1, Ordering::SeqCst);
                let _ = tx.send(answer);
            });
        match spawned {
            Ok(_) => self.complete.waiting = Some((req, Waiting::Folder(rx))),
            Err(e) => {
                self.complete.readers.fetch_sub(1, Ordering::SeqCst);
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
                if !self.complete.programs.complete() && (self.mono)() < until {
                    self.complete.waiting = Some((req, Waiting::Programs(until)));
                    return false;
                }
                let m = self.command_names(&req);
                self.answer(req, m, false);
            }
            Waiting::Folder(rx) => match rx.try_recv() {
                Ok(Ok((m, partial))) => self.answer(req, m, partial),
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

    fn answer(&mut self, req: Request, matches: Matches, partial: bool) {
        if matches.total == 0 {
            let note = crate::i18n::t("완성할 이름 없음", "No match");
            self.say(req.line, note);
            return;
        }
        if matches.total == 1 && !partial {
            let cand = &matches.items[0];
            if let Some(text) = req.put().text(&value_of(&req.dir, cand), false) {
                let line = req.spliced(&text, !cand.dir && !req.word.continues);
                self.set_command_line(&line);
            }
            return;
        }
        let mut shown = req.line.clone();
        let fold = Fold::here(self.active_panel().location.is_remote());
        if !partial && complete::longer(&matches.common, &req.typed, fold) {
            let value = format!("{}{}", req.dir, matches.common);
            if let Some(text) = req.put().text(&value, true) {
                shown = req.spliced(&text, false);
                self.set_command_line(&shown);
            }
        }
        self.complete.open = Some(Open {
            req,
            shown,
            matches,
            partial,
            selected: None,
        });
    }

    /// The list, or a word about the last Tab, above the command line.
    pub(super) fn draw_completion(&self, frame: &mut Frame) {
        let Some(now) = self.command_line() else {
            return;
        };
        if self.dialog.is_some() {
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
        if room == 0 {
            return;
        }
        let mut rows: Vec<(String, bool)> = Vec::new();
        let c = &self.complete;
        if let Some(open) = c.open.as_ref().filter(|o| o.shown == now) {
            let all = &open.matches.items;
            let mut take = all.len().min(usize::from(ROWS.min(room)));
            let more = open.partial || open.matches.total > take;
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
                let cut = if open.partial {
                    crate::i18n::t(" (일부만 읽음)", " (partly read)")
                } else {
                    ""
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

    #[cfg(test)]
    pub(super) fn completion_waiting(&self) -> bool {
        self.complete.waiting.is_some()
    }

    #[cfg(test)]
    pub(super) fn completion_busy(&self) -> bool {
        self.complete.readers.load(Ordering::SeqCst) > 0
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
