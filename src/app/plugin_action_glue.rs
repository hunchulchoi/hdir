//! The actions of the plugins in the app (docs/plugins.md 4): the worker that
//! checks and runs one, the question before it, its output, the terminal it is
//! handed, and what else the window asks for: a folder to go to and the titles
//! for the command palette.
//!
//! An action starts in [`App::start_plugin_action`] and a yes to one is taken
//! in [`App::answer_plugin_action`], nowhere else.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::work::Work;
use super::*;
use crate::fail_box::Failure;
use crate::i18n::t;
use crate::plugin::args;
use crate::plugin::install::InUse;
use crate::plugin::manifest::Show;
use crate::plugin::output::MAX_ROWS;
use crate::plugin::report::{End, Started};
use crate::plugin::run::{self, Acted, Command, Job, Order, System};
use crate::preview_hook::{Captured, RunError};

/// An action, from its key to its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The window it was chosen in.
    pub(super) serial: u64,
    /// The plugin's title.
    plugin: String,
    pub(super) job: Job,
    pub(super) order: Order,
}

impl Pending {
    pub(super) fn name(&self) -> String {
        format!("{}: {}", self.plugin, self.order.action.title)
    }

    /// Whether the command runs on the worker and changes something: closing
    /// the window does not end it.
    fn changes(&self) -> bool {
        let action = &self.order.action;
        action.show == Show::Quiet && (!action.asks() || self.order.confirmed.is_some())
    }
}

struct Running {
    /// Tells this run from a later one (a question may be left over).
    id: u64,
    /// The user had it stopped.
    stopped: bool,
    pending: Pending,
    rx: Receiver<(Acted, Option<Box<Started>>)>,
    cancel: Arc<AtomicBool>,
    /// It was said that the window's closing does not end it.
    told: bool,
}

/// Something a worker made that waits until nothing is in its way.
enum Held {
    Confirm(Pending, Vec<OsString>),
    Screen(Pending, Command, Option<Box<Started>>),
    View(Pending, Captured),
    /// The form again, and why the command took nothing of it.
    Form(Pending, String),
}

impl Held {
    fn pending(&self) -> &Pending {
        match self {
            Held::Confirm(p, _) | Held::Screen(p, ..) | Held::View(p, _) | Held::Form(p, _) => p,
        }
    }
}

/// A command waiting for the terminal.
pub(super) struct ScreenRun {
    name: String,
    dir: PathBuf,
    command: Command,
    /// Until the command has had the terminal.
    _held: Option<InUse>,
    /// For the journal.
    noted: Option<Started>,
}

#[derive(Default)]
pub(super) struct State {
    last_id: u64,
    /// The key that chose the last action: held down, it is one press.
    pub(super) key: Option<HeldAnswer>,
    /// What an action asks for first is being filled in.
    pub(super) form: Option<plugin_form_glue::Open>,
    pub(super) drafts: plugin_form_glue::Drafts,
    running: Option<Running>,
    held: Option<Held>,
    pub(super) screen: Option<ScreenRun>,
    /// Where `o` goes, when it was looked at: `None`: nothing is there.
    place: Option<Receiver<(PathBuf, Option<bool>)>>,
    /// The plugin to open, asked for in the palette.
    pub(super) show: Option<PathBuf>,
    /// Folder and title of every plugin that can be read, for the palette.
    pub(super) titles: Vec<(PathBuf, String)>,
    looking: Option<Receiver<Vec<(PathBuf, String)>>>,
    looked: bool,
    /// A worker writes what a run left into the journal, and ends by a word
    /// if there was something.
    pub(super) noting: Vec<Receiver<()>>,
}

impl State {
    /// One action at a time.
    pub(super) fn acting(&self) -> bool {
        self.running.is_some() || self.held.is_some() || self.screen.is_some()
    }

    /// An action of the plugin in `dir` runs, or waits to.
    pub(super) fn holds(&self, dir: &Path) -> bool {
        let of = |p: &Pending| p.job.plugin_dir == dir;
        self.running.as_ref().is_some_and(|r| of(&r.pending))
            || self.held.as_ref().is_some_and(|h| of(h.pending()))
            || self.screen.as_ref().is_some_and(|s| s.dir == dir)
    }

    /// A worker is awaited.
    #[cfg(test)]
    pub(super) fn busy(&self) -> bool {
        // (a quiet one in the test's hands does not end by itself)
        self.running.is_some()
            || self.place.is_some()
            || self.looking.is_some()
            || !self.noting.is_empty()
    }

    /// The title of the action whose command is running: not while it is
    /// only checked.
    pub(super) fn running_title(&self) -> Option<(String, bool)> {
        let pending = &self.running.as_ref()?.pending;
        let action = &pending.order.action;
        let allowed = !action.asks() || pending.order.confirmed.is_some();
        let shown = action.show != Show::Screen && allowed;
        shown.then(|| (action.title.clone(), pending.changes()))
    }

    /// The titles came from the window: an older look is not needed.
    pub(super) fn learn(&mut self, titles: Vec<(PathBuf, String)>) {
        self.titles = titles;
        self.looking = None;
    }
}

/// The title of the box and of the record.
fn action_failed() -> &'static str {
    t("플러그인 동작 실패", "A plugin's action failed")
}

impl App {
    /// Is `code` a repeat of the key that chose the last action? One that is
    /// not asked about would run again as soon as it ended.
    pub(super) fn plugin_key_still_down(&mut self, code: KeyCode) -> bool {
        let held = self.plugin_acts.key.take().filter(|h| h.code == code);
        let now = (self.mono)();
        self.plugin_acts.key = held.and_then(|h| h.again(now));
        self.plugin_acts.key.is_some() && !self.ask_guard.is_zero()
    }

    /// A terminal that reports releases says that the key is up.
    pub(super) fn plugin_key_released(&mut self, code: KeyCode) {
        self.plugin_acts.key.take_if(|h| h.code == code);
    }

    pub(super) fn start_plugin_action(&mut self, dir: PathBuf, mut order: Order) {
        if self.pasted_key_refused() {
            return;
        }
        if self.plugin_acts.acting() {
            self.status = Some(
                t(
                    "다른 동작이 아직 실행 중",
                    "Another action is still running",
                )
                .into(),
            );
            return;
        }
        // the files as they are at this key
        if order.action.uses_files() {
            match self.plugin_files() {
                Ok(files) => order.files = files,
                Err(why) => {
                    self.status = Some(why);
                    return;
                }
            }
        }
        let (Some(pane), Some(config)) = (self.plugin.as_ref(), self.config_dir.clone()) else {
            return;
        };
        let job = Job {
            config_dir: config,
            plugin_dir: dir,
            env: pane.env(),
            at: order.at.clone(),
            approve: None,
            session: pane.session(),
            search: std::env::var_os("PATH"),
            held: pane.held(),
            journal: false,
        };
        let pending = Pending {
            serial: pane.serial,
            plugin: pane.title().unwrap_or_default().to_string(),
            job,
            order,
        };
        self.status = None;
        match pending.order.action.fields.is_empty() {
            true => self.run_plugin_worker(pending),
            false => self.open_plugin_form(pending, None),
        }
    }

    /// What `{files}` stands for: the marked entries of the panel, else the
    /// one under its cursor.
    fn plugin_files(&self) -> Result<Vec<PathBuf>, String> {
        if let Some(why) = self.why_no_plugins() {
            return Err(why);
        }
        let panel = self.active_panel();
        args::check_file_count(panel.selected.len())?;
        let names = self.selected_or_current();
        let files: Vec<PathBuf> = names.iter().map(|n| panel.path_of(n)).collect();
        args::check_files(&files, cfg!(windows))?;
        Ok(files)
    }

    /// The panels of this computer, after a command that may have changed
    /// their folders.
    fn reload_local_panels(&mut self) {
        for i in 0..2 {
            if !self.panels[i].location.is_remote() {
                self.reload_after_op(i, None);
            }
        }
    }

    pub(super) fn run_plugin_worker(&mut self, pending: Pending) {
        let runner: Arc<dyn run::Runner> = self
            .plugin_runner
            .clone()
            .unwrap_or_else(|| Arc::new(System));
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, alive) = (cancel.clone(), Arc::clone(&self.list_readers));
        let (mut job, order) = (pending.job.clone(), pending.order.clone());
        job.journal = self.journal_on();
        let keep = self.settings.journal_keep_days;
        let (written, noting) = mpsc::channel();
        self.plugin_acts.noting.push(noting);
        std::thread::spawn(move || {
            let _alive = alive;
            let mut started = None;
            let acted = run::act_noting(&job, &order, &*runner, &stop, &mut started);
            let config = job.config_dir.clone();
            // (let go before the end of it is seen)
            drop(job);
            // (a screen command has yet to run)
            let screen = match &acted {
                Acted::Screen(_) => started.take().map(Box::new),
                _ => None,
            };
            let _ = tx.send((acted, screen));
            // (here: hdir may end before the app sees the end of the action.
            // Nobody waits for it)
            if let Some(started) = started {
                started.finish(&config, keep);
                let _ = written.send(());
            }
        });
        self.plugin_acts.last_id += 1;
        self.plugin_acts.running = Some(Running {
            id: self.plugin_acts.last_id,
            stopped: false,
            pending,
            rx,
            cancel,
            told: false,
        });
    }

    pub(super) fn answer_plugin_action(&mut self, pending: Pending, yes: bool) {
        if yes {
            self.run_plugin_worker(pending);
        }
    }

    /// Esc while a command that changes something runs: asked first, and a
    /// bare Enter lets it go on.
    pub(super) fn ask_plugin_stop(&mut self) {
        let Some(running) = self.plugin_acts.running.as_ref() else {
            return;
        };
        let (id, name) = (running.id, running.pending.name());
        let message = vec![
            crate::tr!("중지: {name}", "Stop: {name}"),
            t(
                "명령이 중간에 끊겨 일부만 바뀌었을 수 있습니다.",
                "The command is cut off and may have changed only part of what it does.",
            )
            .into(),
        ];
        let options = [t("중지", "Stop"), t("계속 실행", "Let it run")];
        let mut dialog = Dialog::choice_with_default(
            t("플러그인 동작", "A plugin's action"),
            message,
            options.map(String::from).to_vec(),
            1,
        )
        .yes_by_y()
        .guarded(dialog::SETTLE_MS);
        dialog.note_key(self.mono_ms());
        self.status = None;
        self.dialog = Some((dialog, PendingAction::PluginStop(id)));
        self.guard_new_question(KeyCode::Enter);
    }

    pub(super) fn answer_plugin_stop(&mut self, id: u64, yes: bool) {
        if !yes {
            return;
        }
        match self.plugin_acts.running.as_mut().filter(|r| r.id == id) {
            Some(running) => {
                running.stopped = true;
                running.cancel.store(true, Ordering::SeqCst);
            }
            None => self.status = Some(t("이미 끝남", "It has ended already").into()),
        }
    }

    pub(super) fn plugin_window_is(&self, serial: u64) -> bool {
        self.plugin.as_ref().is_some_and(|p| p.serial == serial)
    }

    /// So is the table that `pending` is of.
    fn plugin_table_is(&self, pending: &Pending) -> bool {
        self.plugin_window_is(pending.serial)
            && (self.plugin.as_ref()).is_some_and(|p| p.shows(&pending.job.plugin_dir))
    }

    /// The workers of the actions, and what waits for its turn.
    pub(super) fn tick_plugin_actions(&mut self) -> bool {
        let mut changed = self.tick_plugin_form();
        changed |= self.tick_plugin_running();
        changed |= self.tick_plugin_noted();
        changed |= self.tick_plugin_held();
        changed |= self.tick_plugin_place();
        changed |= self.tick_plugin_titles();
        changed
    }

    /// The journal's window shows what was written since.
    pub(super) fn tick_plugin_noted(&mut self) -> bool {
        // (what it is reading may be older)
        if self.journal_win.as_ref().is_some_and(|j| j.loading()) {
            return false;
        }
        let mut wrote = false;
        self.plugin_acts.noting.retain(|rx| {
            let got = rx.try_recv();
            wrote |= got.is_ok();
            matches!(got, Err(TryRecvError::Empty))
        });
        let shown = self.journal_win.is_some();
        if wrote && shown {
            self.load_journal(crate::journal_view::Change::None);
        }
        wrote && shown
    }

    fn tick_plugin_running(&mut self) -> bool {
        let Some(running) = self.plugin_acts.running.as_ref() else {
            return false;
        };
        let there = self.plugin_window_is(running.pending.serial);
        let changes = running.pending.changes();
        if !there && !changes {
            running.cancel.store(true, Ordering::SeqCst);
            self.plugin_acts.running = None;
            return true;
        }
        let (acted, noted) = match running.rx.try_recv() {
            Ok(got) => got,
            Err(TryRecvError::Disconnected) => {
                let why = t("실행 중 내부 오류", "internal error while running it");
                (Acted::Failed(why.into()), None)
            }
            Err(TryRecvError::Empty) => {
                if there || running.told {
                    return false;
                }
                let name = running.pending.name();
                self.status = Some(crate::tr!(
                    "{name}: 창을 닫아도 끝까지 실행함",
                    "{name}: goes on although the window is closed"
                ));
                if let Some(r) = self.plugin_acts.running.as_mut() {
                    r.told = true;
                }
                return true;
            }
        };
        let Some(running) = self.plugin_acts.running.take() else {
            return false;
        };
        // (one that ended by itself first is told as it ended)
        match acted {
            Acted::Failed(_) if running.stopped => {
                let name = running.pending.name();
                let dir = &running.pending.job.plugin_dir;
                self.reload_local_panels();
                if let Some(pane) = self.plugin.as_mut() {
                    pane.reread(dir);
                }
                self.status = Some(crate::tr!(
                    "{name}: 중지함 (중간까지 실행되었을 수 있음)",
                    "{name}: stopped (it may have run part-way)"
                ));
            }
            acted => self.plugin_acted(running.pending, acted, noted),
        }
        true
    }

    fn plugin_acted(&mut self, pending: Pending, acted: Acted, noted: Option<Box<Started>>) {
        let name = pending.name();
        let dir = pending.job.plugin_dir.clone();
        match acted {
            Acted::Ran(out) if pending.order.action.show == Show::View => {
                self.plugin_acts.held = Some(Held::View(pending, out));
            }
            Acted::Ran(_) => {
                self.reload_local_panels();
                if let Some(pane) = self.plugin.as_mut() {
                    pane.reread(&dir);
                }
                self.status = Some(crate::tr!("{name} 끝남", "{name}: done"));
            }
            Acted::Confirm(argv) => {
                self.plugin_acts.held = Some(Held::Confirm(pending, argv));
            }
            Acted::Screen(command) => {
                self.plugin_acts.held = Some(Held::Screen(pending, command, noted));
            }
            Acted::Ask { print, commands } => {
                match self.plugin.as_mut().filter(|p| p.serial == pending.serial) {
                    Some(pane) => pane.ask(&dir, print, commands),
                    None => self.status = Some(plugin_changed(&name)),
                }
            }
            Acted::Changed => {
                if let Some(pane) = self.plugin.as_mut() {
                    pane.reread(&dir);
                }
                self.status = Some(plugin_changed(&name));
            }
            Acted::Failed(why) => {
                self.status = Some(why.clone());
                let title = action_failed();
                let answered = !pending.order.answers.is_empty();
                // (a command may repeat a token it was given)
                let kept = match answered {
                    true => t(
                        "적은 값이 들어 있을 수 있어 이유를 남기지 않음",
                        "the reason is not kept: it may have what was typed in it",
                    )
                    .to_string(),
                    false => why.clone(),
                };
                let record = Failure::new(title, name.clone(), vec![kept]);
                // what was typed is there to be corrected, with the reason
                if answered && !pending.changes() && self.plugin_table_is(&pending) {
                    self.record_failure(&record);
                    self.plugin_acts.held = Some(Held::Form(pending, why));
                    return;
                }
                let failure = Failure::new(title, name, vec![why]);
                self.tell_failure_as(failure, &record);
                if pending.changes() {
                    self.reload_local_panels();
                    if let Some(pane) = self.plugin.as_mut() {
                        pane.reread(&dir);
                    }
                }
            }
        }
    }

    fn tick_plugin_held(&mut self) -> bool {
        let Some(held) = &self.plugin_acts.held else {
            return false;
        };
        let gone = match held {
            // (it would stand over the table of another plugin)
            Held::Form(pending, _) => !self.plugin_table_is(pending),
            _ => !self.plugin_window_is(held.pending().serial),
        };
        if gone {
            // (it is in the log already, without the reason)
            if let Some(Held::Form(pending, why)) = self.plugin_acts.held.take() {
                let mut failure = Failure::new(action_failed(), pending.name(), vec![why]);
                failure.printed = Some(Vec::new());
                self.fail_box.push(failure, (self.mono)());
            }
            return true;
        }
        if !self.plugin_may_ask() {
            return false;
        }
        match self.plugin_acts.held.take() {
            Some(Held::Confirm(pending, argv)) => self.ask_plugin_action(pending, argv),
            Some(Held::Screen(pending, command, noted)) => {
                self.plugin_acts.screen = Some(ScreenRun {
                    noted: noted.map(|n| *n),
                    name: pending.name(),
                    dir: pending.job.plugin_dir,
                    command,
                    _held: pending.job.held,
                });
            }
            Some(Held::View(pending, out)) => self.show_plugin_output(&pending, &out),
            Some(Held::Form(pending, why)) => self.open_plugin_form(pending, Some(why)),
            None => return false,
        }
        true
    }

    /// The command as it will run. Cancel is where a bare Enter goes; a yes
    /// is `y`, then Enter, to a command that is all on screen.
    fn ask_plugin_action(&mut self, mut pending: Pending, argv: Vec<OsString>) {
        let name = pending.name();
        let files = &pending.order.files;
        let line = run::drawn_command(&argv, &pending.order.action, files);
        let names = run::file_names(files);
        let folder = crate::search_view::escaped(&pending.job.plugin_dir.to_string_lossy());
        let mut message = vec![crate::tr!("실행: {name}", "Run: {name}"), line];
        // (the lines that a narrow screen may cut)
        let mut cut = vec![0];
        if let Some(row) = run::drawn_row(&pending.order) {
            cut.push(message.len());
            message.push(crate::tr!("고른 줄: {row}", "Row: {row}"));
        }
        if let Some(names) = names {
            cut.push(message.len());
            message.extend(names);
        }
        let (asked, answers) = (&pending.order.action.fields, &pending.order.answers);
        if let Some(given) = crate::plugin::fields::drawn(asked, answers) {
            cut.push(message.len());
            message.push(crate::tr!("입력: {given}", "Filled in: {given}"));
        }
        message.push(crate::tr!("폴더: {folder}", "Folder: {folder}"));
        let action = &pending.order.action;
        let red = action.danger || action.deletes || action.key == Some('d');
        let title = t("플러그인 동작", "A plugin's action");
        let (yes, no) = (t("실행", "Run"), t("취소", "Cancel"));
        let mut dialog = if red {
            Dialog::danger_choice(title, message, yes, no)
                .exact_lines(vec![1])
                .must_show_whole()
        } else {
            let buttons = vec![yes.to_string(), no.to_string()];
            Dialog::choice_with_default(title, message, buttons, 1)
                .cut_lines(cut)
                .exact_lines(vec![1])
                .yes_by_y()
                .guarded(dialog::ALIAS_SETTLE_MS)
        };
        dialog.note_key(self.mono_ms());
        pending.order.confirmed = Some(argv);
        self.status = None;
        self.dialog = Some((dialog, PendingAction::PluginAct(Box::new(pending))));
        self.guard_new_question(KeyCode::Enter);
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
    }

    fn show_plugin_output(&mut self, pending: &Pending, out: &Captured) {
        let name = pending.name();
        let lines = MAX_ROWS;
        let preview = match crate::preview_hook::styled(&out.bytes, out.truncated, lines) {
            Ok(preview) => preview,
            Err(RunError::Empty) => {
                self.status = Some(crate::tr!("{name}: 출력이 없음", "{name}: no output"));
                return;
            }
            Err(_) => return,
        };
        if matches!(
            &preview,
            crate::preview::Preview::Styled {
                truncated: true,
                ..
            }
        ) {
            self.status = Some(crate::tr!(
                "{name}: 출력이 길어 잘림",
                "{name}: the output was cut"
            ));
        }
        // (no file: nothing may read or edit one of this name)
        let shown = name.replace(['/', '\\'], "_");
        let mut viewer = Viewer::loading(PathBuf::from(format!("(hdir)/{shown}.txt")));
        viewer.set_preview(preview);
        self.viewer_session = None;
        self.viewer_load = None;
        self.viewer_back = None;
        self.viewer_readonly = Some(ViewerReadOnly::PluginOutput);
        self.viewer = Some(viewer);
    }

    /// The command of a `screen` action, for whoever hands the terminal over.
    pub(super) fn plugin_screen_work(&mut self) -> Option<Work> {
        let job = self.plugin_acts.screen.take()?;
        if self.jobs_run() {
            self.status = Some(
                t(
                    "작업 진행 중에는 실행할 수 없음",
                    "Cannot run while a job is running",
                )
                .into(),
            );
            return None;
        }
        let title = job.name.clone();
        let mut job = job;
        if let Some(noted) = job.noted.as_mut() {
            noted.run.since = std::time::SystemTime::now();
        }
        let work = Work::new(
            job,
            |job, hands| {
                let c = &job.command;
                let mut env = Vec::new();
                // what is not to be there, also if hdir has it
                let mut without = Vec::new();
                for (name, value) in &c.env {
                    match value {
                        Some(value) => env.push((name.clone(), value.clone())),
                        None => without.extend(name.to_str()),
                    }
                }
                let ran = hands
                    .launcher
                    .run_shell_env_without(&c.argv, &c.cwd, &env, &without);
                // the reason is read before the screen comes back
                if let Ok(code) = ran
                    && code != 0
                {
                    hands.launcher.wait_key_after(code);
                }
                ran
            },
            |app, mut job, came, left| {
                app.plugin_screen_noted(job.noted.take(), &came);
                app.plugin_screen_ran(&job.name, &job.dir, came, left);
            },
        );
        Some(work.titled(title))
    }

    /// Record a screen command that ran, off this thread.
    fn plugin_screen_noted(&mut self, noted: Option<Started>, came: &Option<Result<i32, String>>) {
        let (Some(mut noted), Some(Ok(code)), Some(config)) =
            (noted, came, self.config_dir.clone())
        else {
            return;
        };
        noted.run.until = std::time::SystemTime::now();
        if *code != 0 {
            noted.run.end = End::Failed(crate::tr!("종료 코드 {code}", "exit {code}"));
        }
        let (alive, keep) = (
            Arc::clone(&self.list_readers),
            self.settings.journal_keep_days,
        );
        let (written, noting) = mpsc::channel();
        self.plugin_acts.noting.push(noting);
        std::thread::spawn(move || {
            let _alive = alive;
            noted.finish(&config, keep);
            let _ = written.send(());
        });
    }

    fn plugin_screen_ran(
        &mut self,
        name: &str,
        dir: &Path,
        came: Option<Result<i32, String>>,
        left: std::io::Result<()>,
    ) {
        self.reload_local_panels();
        if let Some(pane) = self.plugin.as_mut() {
            pane.reread(dir);
        }
        let ran = work::or_not_run(came);
        if let Err(why) = &ran {
            self.tell_not_started(name, why);
        }
        self.status = Some(match (left, ran) {
            (Err(e), _) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
            (Ok(()), Ok(0)) => crate::tr!("{name} 끝남", "{name}: done"),
            (Ok(()), Ok(code)) => crate::tr!("{name}: exit {code}", "{name}: exit {code}"),
            (Ok(()), Err(why)) => crate::tr!("{name}: {why}", "{name}: {why}"),
        });
    }

    /// `o`: what is there is looked at on a worker.
    pub(super) fn go_to_plugin_path(&mut self, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let kind = std::fs::metadata(&path).ok().map(|m| m.is_dir());
            let _ = tx.send((path, kind));
        });
        self.plugin_acts.place = Some(rx);
    }

    fn tick_plugin_place(&mut self) -> bool {
        let Some(rx) = &self.plugin_acts.place else {
            return false;
        };
        let got = match rx.try_recv() {
            Ok(got) => got,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.plugin_acts.place = None;
                return true;
            }
        };
        self.plugin_acts.place = None;
        // gone with the window that asked
        if self.plugin.is_none() {
            return true;
        }
        let (path, is_dir) = got;
        let Some(is_dir) = is_dir else {
            let shown = crate::search_view::escaped(&path.to_string_lossy());
            self.status = Some(crate::tr!("없는 경로: {shown}", "No such path: {shown}"));
            return true;
        };
        if self.why_no_plugins().is_some() {
            self.status =
                Some(t("지금 패널에서는 이동하지 않음", "This panel is not moved").into());
            return true;
        }
        // the panel has to be seen
        if let Some(pane) = self.plugin.as_mut() {
            pane.full = false;
        }
        if is_dir {
            let idx = self.active;
            self.go_local_dir_focus(idx, path, None);
        } else {
            self.go_to_found(&path);
        }
        true
    }

    /// A look at the titles that has not come yet.
    #[cfg(test)]
    pub(super) fn plugin_titles_busy(&self) -> bool {
        self.plugin_acts.looking.is_some()
    }

    /// Once after the start; later the window itself brings them.
    fn tick_plugin_titles(&mut self) -> bool {
        if !self.plugin_acts.looked
            && let Some(config) = self.config_dir.clone()
        {
            self.plugin_acts.looked = true;
            let (tx, rx) = mpsc::channel();
            let alive = Arc::clone(&self.list_readers);
            std::thread::spawn(move || {
                let _alive = alive;
                let found = crate::plugin::find::find(&config);
                let _ = tx.send(crate::plugin_view::titles(&found));
            });
            self.plugin_acts.looking = Some(rx);
        }
        let Some(rx) = &self.plugin_acts.looking else {
            return false;
        };
        match rx.try_recv() {
            Ok(titles) => self.plugin_acts.titles = titles,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {}
        }
        self.plugin_acts.looking = None;
        false
    }

    /// The action that quitting would cut short, and whether it was told to
    /// stop.
    pub(super) fn plugin_blocker(&self) -> Option<(String, bool)> {
        let running = self.plugin_acts.running.as_ref();
        let running = running.filter(|r| r.pending.changes())?;
        Some((
            running.pending.name(),
            running.cancel.load(Ordering::SeqCst),
        ))
    }

    pub(super) fn stop_plugin_action(&mut self) {
        if let Some(running) = &self.plugin_acts.running {
            running.cancel.store(true, Ordering::SeqCst);
        }
        self.plugin_acts.screen = None;
    }
}

fn plugin_changed(name: &str) -> String {
    crate::tr!(
        "{name}: 플러그인이 바뀌어 실행하지 않음",
        "{name}: the plugin has changed, not run"
    )
}
