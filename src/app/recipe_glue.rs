//! The deploy recipes in the app (HDIR-571, docs/recipes.md §4 and §6): the
//! window, the connection a recipe needs, and what only the app can do for one
//! that runs: a copy through its jobs, `sudo` on the terminal, a log beside
//! the files. The run goes on without the window.

use std::sync::Weak;

use unicode_width::UnicodeWidthStr;

use super::*;
use crate::compare_view::sanitize;
use crate::docker_run::RemoteTransport as DockerTransport;
use crate::i18n::t;
use crate::journal::{Draft, Entry, Item, PARTIAL, Place, Stored};
use crate::plugin::fields::Field;
use crate::recipe_exec::Hands;
use crate::recipe_job::{Batch, Deletes, Fate, Job, Want};
use crate::recipe_plan::{Values, answer, date};
use crate::recipe_run::{Do, Planned, Run, Server as Can, State as Stands, asks, deletes};
use crate::recipe_secret::Secrets;
use crate::recipe_text::{step_key, step_word};
use crate::recipe_view::{self, Outcome, Preview, RecipePane};
use crate::recipes::{FILE, Recipe, Step};
use crate::remote::RemoteOs;
use crate::services_run::RemoteTransport;
use crate::toolwin::Kind;

/// The letters of the questions that come by themselves.
pub(super) const LETTERS: &str = "yn";

#[derive(Default)]
pub(super) struct State {
    pub(super) running: Option<Running>,
    /// What was typed for the values of a recipe, by its name and where it
    /// works (each folder has its own): until hdir ends, in memory only.
    typed: std::collections::HashMap<(String, PathBuf), Vec<(String, String)>>,
    /// Until then a key may be the one that led to what is on the screen now,
    /// still held.
    early: Option<Instant>,
    /// Where the secrets are looked up; `None`: hdir's own environment.
    pub(super) env: Option<fn(&str) -> Option<OsString>>,
    /// The program for a `sync`; `None`: `rsync`.
    pub(super) rsync: Option<OsString>,
    /// What the question before the run was about.
    asked: Option<(Vec<Planned>, Option<SshTarget>)>,
}

/// The recipe under way.
pub(super) struct Running {
    pub(super) job: Job,
    session: Arc<RemoteSession>,
    hand: Hand,
    /// Asked to end the step: that it fails is no failure.
    ending: bool,
    /// The failure of the step under way was told and written down.
    told: bool,
    /// How much of the output was there when it was last drawn. It comes
    /// between two ticks.
    seen: u64,
    /// `user@host:port` as the person was asked about it.
    address: String,
    /// `sudo` may have the terminal though the keys are elsewhere.
    may_ask: bool,
    /// The server is one of production.
    prod: bool,
    /// It is in the journal.
    noted: bool,
}

/// What of the step is the app's to do.
enum Hand {
    Nothing,
    Copy(JobId),
    /// Something else waits for the terminal.
    Line(Vec<OsString>),
    /// Gone when the terminal's job is, however that ended.
    Terminal(Weak<()>),
    /// The question of a step.
    Question {
        what: Asked,
        /// It was on the screen: it does not come back by itself.
        asked: bool,
    },
}

/// What a step asks before it goes on.
#[derive(Clone)]
enum Asked {
    Text(String),
    /// Whether this may be deleted on the server.
    Deletes(Deletes),
}

impl Running {
    /// The number of the step under way and why it failed, if it did.
    fn failed(&self) -> Option<(usize, &str)> {
        let run = self.job.run();
        match run.states().get(run.at()) {
            Some(Stands::Failed(why)) => Some((run.at(), why)),
            _ => None,
        }
    }

    /// Whether something else has the terminal that the step needs.
    #[cfg(test)]
    pub(super) fn waits_in_line(&self) -> bool {
        matches!(self.hand, Hand::Line(_))
    }

    /// The answer to the question of the step.
    fn answered(&mut self, yes: bool) {
        self.hand = Hand::Nothing;
        self.job.answered(yes);
    }

    fn name(&self) -> String {
        let (name, server) = (sanitize(&self.job.name), sanitize(&self.job.server));
        format!("{name} → {server}")
    }
}

fn no_connection(server: &str) -> String {
    let server = sanitize(server);
    crate::tr!("{server}에 연결되어 있지 않음", "Not connected to {server}")
}

impl App {
    /// The window over the panels, or close it. A recipe that runs is shown.
    pub(super) fn toggle_recipes(&mut self) {
        if self.tool_toggles(Kind::Recipes) {
            return;
        }
        self.status = None;
        self.close_tools();
        let runs = self.recipe.running.is_some();
        let folder = self.recipe_folder();
        let pane = RecipePane::open(self.config_dir.clone(), std::env::home_dir(), folder, runs);
        self.recipes = Some(pane);
        self.tool_opened(Kind::Recipes);
    }

    /// The folder whose own recipes are shown: that of the panel in use, else
    /// of the other one, whichever shows a folder of this computer.
    fn recipe_folder(&self) -> Option<PathBuf> {
        let shown = [self.active, 1 - self.active].map(|i| &self.panels[i]);
        let here = shown
            .into_iter()
            .find(|p| matches!(p.location, Location::Local));
        here.map(|p| p.cwd.clone())
    }

    pub(super) fn recipes_hint(&self, width: usize) -> String {
        let job = self.recipe.running.as_ref().map(|r| &r.job);
        let pane = self.recipes.as_ref();
        pane.map_or_else(String::new, |p| recipe_view::hint(width, p, job))
    }

    pub(super) fn draw_recipes(
        &mut self,
        frame: &mut Frame,
        area: ratatui::layout::Rect,
        hint: &str,
    ) {
        let theme = self.tool_theme(Kind::Recipes);
        let job = self.recipe.running.as_ref().map(|r| &r.job);
        if let Some(pane) = self.recipes.as_mut() {
            recipe_view::render(frame, area, pane, job, &theme, hint);
        }
    }

    pub(super) fn handle_recipes_key(&mut self, key: KeyEvent) {
        let job = self.recipe.running.as_ref().map(|r| &r.job);
        let Some(pane) = self.recipes.as_mut() else {
            return;
        };
        let was = pane.shows_run();
        let outcome = pane.key(key, &self.settings.keymap, job);
        // back at the list: the run that is over is done with
        let left = was && !pane.shows_run();
        if left && job.is_some_and(|j| j.run().is_over()) {
            self.journal_recipe();
            self.recipe.running = None;
        }
        self.status = None;
        match outcome {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Recipes),
            Outcome::Notice(said) => self.status = Some(said),
            Outcome::Edit(line) => self.edit_recipes(line, false),
            Outcome::EditHere(file, line) => {
                let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
                self.edit_recipe_file(&file, line, dir, false);
            }
            Outcome::Allow => self.ask_allow_recipes(key.code),
            Outcome::Create => self.edit_recipes(0, true),
            Outcome::Choose(name, recipe) => self.choose_recipe(name, recipe),
            Outcome::Connect(server) => self.connect_for_recipe(&server),
            Outcome::Again => self.show_recipe_again(),
            Outcome::Start | Outcome::Retry | Outcome::Skip if self.recipe_key_early(key.kind) => {
                let said = t(
                    "누르고 있던 키로 보여 실행하지 않음: 한 번 더 누르세요",
                    "Taken for a key still held, not done: press it once more",
                );
                self.status = Some(said.into());
            }
            Outcome::Start => self.start_recipe(key.code),
            Outcome::Ask => self.ask_recipe_question(key.code),
            Outcome::Retry => self.go_on_with_recipe(true),
            Outcome::Skip => self.go_on_with_recipe(false),
            Outcome::GiveUp => {
                if let Some(r) = self.recipe.running.as_mut() {
                    match r.job.is_asking() {
                        true => r.answered(false),
                        false => r.job.give_up(),
                    }
                }
            }
            Outcome::Stop => self.stop_recipe_step(key.code),
        }
    }

    /// Whether the key may be held since before the screen said what it does
    /// now: Enter in the list would run a recipe that nobody has read, `n`
    /// would go past one failure after the other. Most terminals send repeats
    /// as presses.
    fn recipe_key_early(&mut self, kind: KeyEventKind) -> bool {
        let now = (self.mono)();
        let Some(until) = self.recipe.early.filter(|until| now < *until) else {
            return kind == KeyEventKind::Repeat;
        };
        self.recipe.early = Some(until.max(now + super::leader_glue::HELD_GAP));
        true
    }

    /// There is something new to read before a key does anything.
    fn recipe_shows_new(&mut self) {
        self.recipe.early = Some((self.mono)() + self.palette_settle);
    }

    // ---- the file

    /// `recipes.toml` in the editor at `line` (0: none); `create`: it is made
    /// as the editor starts, with an example in it.
    fn edit_recipes(&mut self, line: usize, create: bool) {
        if let Some(dir) = self.config_dir.clone() {
            self.edit_recipe_file(&dir.join(FILE), line, dir, create);
        }
    }

    fn edit_recipe_file(&mut self, file: &Path, line: usize, dir: PathBuf, create: bool) {
        self.pending_edit = None;
        self.queue_edit_at(file, (line > 0).then_some(line));
        if let Some(job) = self.pending_edit.as_mut() {
            job.config = Some(ConfigEdit {
                dir,
                create,
                recipes: true,
            });
        }
    }

    /// The folder's file was read to its end, and `a` pressed.
    fn ask_allow_recipes(&mut self, code: KeyCode) {
        if self.pasted_key_refused() {
            return;
        }
        let lines = vec![
            t(
                "이 폴더의 레시피를 실행할 수 있게 합니다. 실행할 때는 다시 묻습니다.",
                "The recipes of this folder may be run. Each run is asked about again.",
            )
            .into(),
            t(
                "파일이 한 글자라도 바뀌면 다시 읽고 허락해야 합니다.",
                "Once a letter of the file changes, it has to be read and allowed again.",
            )
            .into(),
        ];
        let title = t("이 폴더의 레시피 허락", "Allow the recipes of this folder");
        let buttons = vec![t("허락", "Allow").into(), t("취소", "Cancel").into()];
        let mut dialog = Dialog::choice_with_default(title, lines, buttons, 1)
            .yes_by_y()
            .guarded(crate::dialog::SETTLE_MS);
        dialog.note_key(self.mono_ms());
        self.dialog = Some((dialog, PendingAction::RecipeAllow));
        self.guard_new_question(code);
    }

    /// The person said yes to what the window shows.
    pub(super) fn allow_recipes(&mut self) {
        if let Some(pane) = self.recipes.as_mut() {
            pane.allow();
        }
    }

    /// The editor of `recipes.toml` is closed.
    pub(super) fn recipes_edited(&mut self) {
        if let Some(pane) = self.recipes.as_mut() {
            pane.reload();
        }
    }

    // ---- before a run

    fn choose_recipe(&mut self, name: String, recipe: Arc<Recipe>) {
        if recipe.ask.is_empty() {
            self.show_recipe(name, recipe, Vec::new());
        } else {
            self.ask_recipe_values(name, recipe, None);
        }
    }

    /// The form for the values of `ask`; `why`: what is wrong with the last.
    fn ask_recipe_values(&mut self, name: String, recipe: Arc<Recipe>, why: Option<String>) {
        let field = |ask: &crate::recipes::Ask| Field {
            name: ask.name.clone(),
            label: sanitize(&ask.label),
            lines: 1,
            choices: Vec::new(),
            default: String::new(),
            required: true,
        };
        let fields = recipe.ask.iter().map(field).collect();
        let whose = (name.clone(), recipe.base.clone());
        let last = self.recipe.typed.get(&whose).cloned().unwrap_or_default();
        self.open_recipe_form(name, recipe, fields, &last, why);
    }

    /// The form was answered. It opens again with a value that cannot be one.
    pub(super) fn recipe_values(
        &mut self,
        name: String,
        recipe: Arc<Recipe>,
        typed: Vec<(String, String)>,
    ) {
        let wrong = (recipe.ask.iter().zip(&typed)).find_map(|(a, (_, v))| answer(a, v).err());
        let whose = (name.clone(), recipe.base.clone());
        self.recipe.typed.insert(whose, typed.clone());
        match wrong {
            Some(why) => self.ask_recipe_values(name, recipe, Some(why)),
            None => self.show_recipe(name, recipe, typed),
        }
    }

    /// What `server` of a recipe means now, and the connection of a panel to
    /// just that: the same address, user and port.
    fn recipe_session(&self, server: &str) -> Option<(Can, Arc<RemoteSession>)> {
        let server = self.server_named(server);
        let session = self.panel_session(&server.host, server.port)?;
        let can = Can {
            linux: session.os == RemoteOs::Linux && !session.is_sftp(),
            sh: !session.is_sftp(),
            prod: servers::is_prod(&server, &self.settings.config.servers, &self.ssh_hosts),
        };
        Some((can, session))
    }

    /// The connection of a panel to just this address.
    fn panel_session(&self, host: &str, port: Option<u16>) -> Option<Arc<RemoteSession>> {
        let here = |s: &&Arc<RemoteSession>| {
            s.is_alive() && s.target.host == host && s.target.port == port
        };
        let mut sessions = [self.active, 1 - self.active]
            .into_iter()
            .filter_map(|i| self.panels[i].location.session());
        sessions.find(here).map(Arc::clone)
    }

    /// What `recipe` would do now.
    fn show_recipe(&mut self, name: String, recipe: Arc<Recipe>, ask: Vec<(String, String)>) {
        let secs = (self.clock)()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let now = crate::clock::local(secs as i64);
        let env = self.recipe.env.unwrap_or(|name| std::env::var_os(name));
        let values = Values {
            file: None,
            date: now.map_or_else(String::new, |at| date(&at, (secs % 60) as u32)),
            ask,
            secrets: Secrets::read(&recipe.steps, env),
        };
        let found = self.recipe_session(&recipe.server);
        let stranger =
            recipe.of_folder && !(self.servers().iter()).any(|s| s.name == recipe.server);
        let (can, session) = found.unzip();
        let leads_to = session.as_ref().map(|s| s.target.clone());
        let hands = (session.as_ref()).map(|s| self.recipe_hands(s, &recipe, ""));
        let address = move || session.map_or_else(String::new, |s| s.address().unwrap_or_default());
        if let Some(pane) = self.recipes.as_mut() {
            let mut shown = Preview::new(name, recipe, values, can, address, hands);
            shown.leads_to = leads_to;
            shown.stranger = stranger;
            pane.show(shown);
        }
    }

    /// The connection to what the preview shows, or why there is none now: it
    /// dropped, or the name means another server, or another kind, by now.
    fn shown_session(&self, shown: &Preview) -> Result<(Can, Arc<RemoteSession>), String> {
        let server = &shown.recipe.server;
        let Some((can, session)) = self.recipe_session(server) else {
            return Err(no_connection(server));
        };
        if Some(can) != shown.server || Some(&session.target) != shown.leads_to.as_ref() {
            let why = t(
                "서버의 설정이 바뀌어 다시 확인함",
                "The server's settings have changed: looked again",
            );
            return Err(why.into());
        }
        Ok((can, session))
    }

    pub(super) fn show_recipe_again(&mut self) {
        let shown = self.recipes.as_ref().and_then(RecipePane::preview);
        if let Some(p) = shown {
            let (name, recipe) = (p.name.clone(), Arc::clone(&p.recipe));
            let ask = p.values.ask.clone();
            self.show_recipe(name, recipe, ask);
        }
    }

    /// The panel beside goes to the server of the recipe; when it is there the
    /// preview is made anew (see [`App::tick_recipes`]).
    fn connect_for_recipe(&mut self, server: &str) {
        if self.pasted_key_refused() {
            return;
        }
        let idx = 1 - self.active;
        if self.connecting.iter().any(Option::is_some) {
            self.status = Some(t("연결하는 중", "Connecting").into());
            return;
        }
        self.connect_by_name(idx, server, None);
    }

    fn start_recipe(&mut self, code: KeyCode) {
        if self.pasted_key_refused() {
            return;
        }
        let busy = |j: &tasks::Job<Queued>| {
            matches!(j.state, tasks::State::Running | tasks::State::Waiting)
        };
        if self.recipe.running.is_some() {
            self.status = Some(t("다른 레시피가 실행 중", "Another recipe is running").into());
            return;
        }
        if self.job.is_some() || self.queue.rows().iter().any(|j| busy(j)) {
            let why = t(
                "작업이 끝난 뒤에 실행할 수 있음",
                "Wait for the jobs to end first",
            );
            self.status = Some(format!("{why} ({})", self.jobs_keys()));
            return;
        }
        let Some(p) = self.recipes.as_ref().and_then(RecipePane::preview) else {
            return;
        };
        let (name, recipe) = (p.name.clone(), Arc::clone(&p.recipe));
        let can = match self.shown_session(p) {
            Ok((can, _)) => can,
            Err(why) => {
                self.status = Some(why);
                return self.show_recipe_again();
            }
        };
        let plan = (p.plan().unwrap_or_default().to_vec(), p.leads_to.clone());
        let gone = deletes(&plan.0);
        if !asks(&recipe, can) && gone == 0 {
            self.recipe.asked = Some(plan);
            return self.run_recipe();
        }
        let address = p.address().unwrap_or_default();
        let (name, server) = (sanitize(&name), sanitize(&recipe.server));
        let n = recipe.steps.len();
        let mut lines = vec![
            crate::tr!("레시피: {name} ({n}단계)", "Recipe: {name} ({n} steps)"),
            crate::tr!("서버: {server} ({address})", "Server: {server} ({address})"),
        ];
        if gone > 0 {
            lines.push(crate::tr!(
                "서버에서 {gone}개를 지움 (되돌릴 수 없음)",
                "Deletes {gone} on the server (cannot be undone)"
            ));
        }
        let (run, cancel) = (t("실행", "Run"), t("취소", "Cancel"));
        let mut dialog = if can.prod {
            let title = t("운영 서버에서 실행", "Run on a production server");
            Dialog::danger_choice(title, lines, run, cancel)
        } else {
            let title = t("배포 레시피 실행", "Run the deploy recipe");
            match gone {
                0 => Dialog::choice(title, lines, vec![run.into(), cancel.into()]),
                _ => Dialog::danger_choice(title, lines, run, cancel),
            }
        };
        self.recipe.asked = Some(plan);
        dialog.note_key(self.mono_ms());
        self.dialog = Some((dialog, PendingAction::RecipeStart));
        self.guard_new_question(code);
    }

    /// Run what the window shows.
    pub(super) fn run_recipe(&mut self) {
        let asked = self.recipe.asked.take();
        let shown = self.recipes.as_ref().and_then(RecipePane::preview);
        let Some((p, plan)) = shown.and_then(|p| Some((p, p.plan()?))) else {
            self.status = Some(t("창이 닫혀 실행하지 않음", "The window closed: not run").into());
            return;
        };
        // (the question may have been open for long)
        let session = match self.shown_session(p) {
            Ok((_, session)) => session,
            Err(why) => {
                self.status = Some(why);
                return self.show_recipe_again();
            }
        };
        let same = |(was, to): (Vec<Planned>, _)| was == plan && to == p.leads_to;
        if !asked.is_some_and(same) {
            let why = t(
                "그 사이에 달라진 것이 있어 실행하지 않음: 다시 확인",
                "Something has changed since: not run, look again",
            );
            self.status = Some(why.into());
            return;
        }
        let run = Run::new(Arc::clone(&p.recipe), p.values.clone(), plan);
        let address = p.address().unwrap_or_default().to_string();
        let prod = p.target().is_some_and(|at| at.prod);
        let hands = self.recipe_hands(&session, &p.recipe, &address);
        let job = Job::new(p.name.clone(), p.recipe.server.clone(), run, hands);
        self.recipe.running = Some(Running {
            job,
            session,
            hand: Hand::Nothing,
            ending: false,
            told: false,
            seen: 0,
            address,
            may_ask: false,
            prod,
            noted: false,
        });
        if let Some(pane) = self.recipes.as_mut() {
            pane.show_run();
        }
    }

    // ---- while it runs

    /// The step that failed once more, or the one after it.
    fn go_on_with_recipe(&mut self, again: bool) {
        if self.pasted_key_refused() {
            return;
        }
        let Some(r) = self.recipe.running.as_ref() else {
            return;
        };
        // The panel may have connected anew. By the address the question was
        // about: the name may lead elsewhere since.
        let target = &r.session.target;
        let session = match r.session.is_alive() {
            true => None,
            false => match self.panel_session(&target.host, target.port) {
                Some(session) => Some(session),
                None => {
                    let why = no_connection(&r.job.server);
                    let how = t("다시 연결한 뒤에", "connect again first");
                    self.status = Some(format!("{why} ({how})"));
                    return;
                }
            },
        };
        let renewed = session.map(|session| {
            let hands = self.recipe_hands(&session, r.job.run().recipe(), &r.address);
            (session, hands)
        });
        let Some(r) = self.recipe.running.as_mut() else {
            return;
        };
        if let Some((session, hands)) = renewed {
            r.job.set_hands(hands);
            r.session = session;
        }
        r.told = false;
        match again {
            true => r.job.retry(),
            false => r.job.skip(),
        }
    }

    /// `s`: stop when the step has ended; once more: ask to end it now.
    fn stop_recipe_step(&mut self, code: KeyCode) {
        let Some(r) = self.recipe.running.as_mut() else {
            return;
        };
        if !r.job.run().is_stopping() {
            r.job.stop_after();
            let said = t(
                "이 단계가 끝나면 멈춤 (s 한 번 더: 지금 끝내기)",
                "Stops after this step (s again: end it now)",
            );
            self.status = Some(said.into());
            return;
        }
        if r.ending {
            self.status = Some(t("끝내는 중…", "Ending…").into());
            return;
        }
        let lines = vec![
            t(
                "지금 단계를 도중에 끝냅니다. 한 일은 되돌리지 않습니다.",
                "The step ends part way. What it did is not undone.",
            )
            .into(),
        ];
        let mut dialog = Dialog::danger_choice(
            t("단계 끝내기", "End the step"),
            lines,
            t("끝내기", "End it"),
            t("계속", "Go on"),
        );
        dialog.note_key(self.mono_ms());
        self.dialog = Some((dialog, PendingAction::RecipeEnd));
        self.guard_new_question(code);
    }

    /// End the step under way, and the run with it.
    pub(super) fn end_recipe(&mut self) {
        let Some(r) = self.recipe.running.as_mut() else {
            return;
        };
        r.ending = true;
        r.job.stop_after();
        r.job.cancel_step();
        match &r.hand {
            Hand::Copy(id) => {
                let id = *id;
                self.cancel_job_by_id(id);
            }
            // still in line for the terminal: it never runs (the terminal is
            // not free while the question about quitting is open)
            Hand::Line(_) => {
                r.hand = Hand::Nothing;
                r.job.ran(Err(crate::session::cancelled_msg().into()));
            }
            Hand::Terminal(_) => {
                self.pending_monitor.take_if(|job| job.recipe.is_some());
            }
            Hand::Question { .. } => r.answered(false),
            Hand::Nothing => {}
        }
    }

    /// The answer to whether `sudo` may have the terminal now.
    pub(super) fn recipe_may_ask(&mut self, yes: bool) {
        let running = self.recipe.running.as_mut();
        let Some(r) = running.filter(|r| matches!(r.hand, Hand::Line(_))) else {
            return;
        };
        r.hand = Hand::Nothing;
        r.may_ask = yes;
        if yes {
            // the server may be another by now
            r.job.look_again();
        } else {
            let why = t("터미널에서 실행하지 않음", "not run on the terminal");
            r.job.ran(Err(why.into()));
        }
    }

    /// The answer to the question of a step; `None`: put off.
    pub(super) fn recipe_answered(&mut self, yes: Option<bool>) {
        let running = self.recipe.running.as_mut();
        let Some(r) = running.filter(|r| r.job.is_asking()) else {
            return;
        };
        match yes {
            Some(yes) => r.answered(yes),
            None => {
                let name = r.name();
                self.status = Some(crate::tr!(
                    "{name}: 답을 기다림 (배포 레시피 창의 Enter: 다시 묻기)",
                    "{name}: waits for an answer (Enter in the recipes window asks again)"
                ));
            }
        }
    }

    /// A run that stands still until the person comes back to it, while its
    /// window is closed.
    pub(super) fn recipe_notice(&self) -> Option<String> {
        let r = self.recipe.running.as_ref()?;
        let put_off = matches!(r.hand, Hand::Question { asked: true, .. });
        let waits = !r.job.run().is_over() && (put_off || r.failed().is_some());
        if self.recipes.is_some() || self.dialog.is_some() || !waits {
            return None;
        }
        let (name, keys) = (r.name(), self.recipes_keys());
        let told = |name: &str| {
            crate::tr!(
                "{name}: 답을 기다림: {keys}",
                "{name} waits for an answer: {keys}"
            )
        };
        // half of the line is for what else there is to say; the keys stay
        let room = (usize::from(self.term_width) / 2).saturating_sub(told("").width());
        if self.term_width == 0 || name.width() <= room {
            return Some(told(&name));
        }
        Some(told(crate::ui::fit_width(&name, room.max(8)).trim_end()))
    }

    /// The way to the window from the panels.
    fn recipes_keys(&self) -> String {
        let settings = &self.settings;
        let by_leader = (settings.leader).path_text(Context::Panel, Action::Recipes);
        by_leader.unwrap_or_else(|| t("F9 메뉴", "F9 menu").into())
    }

    /// The question of the step under way; `code`: the key that opens it, if
    /// one does.
    fn put_recipe_question(&mut self, r: &Running, what: &Asked, code: Option<KeyCode>) {
        let (name, n) = (r.name(), r.job.run().at() + 1);
        let mut lines = vec![
            crate::tr!("{name}: {n}단계", "{name}: step {n}"),
            String::new(),
        ];
        let (title, go, red) = match what {
            Asked::Text(text) => {
                lines.push(sanitize(text));
                (t("계속할지 확인", "Go on?"), t("계속", "Go on"), r.prod)
            }
            Asked::Deletes(what) => {
                lines.extend(deletes_lines(what));
                let title = t("서버에서 지울지 확인", "Delete on the server?");
                (title, t("지우고 계속", "Delete, go on"), true)
            }
        };
        lines.extend([
            String::new(),
            t("(Esc, n: 나중에 답함)", "(Esc, n: answer later)").into(),
        ]);
        let stop = t("여기서 멈춤", "Stop here");
        let mut dialog = if red {
            Dialog::danger_choice(title, lines, go, stop)
        } else {
            let buttons = vec![go.into(), stop.into()];
            let dialog = Dialog::choice_with_default(title, lines, buttons, 1);
            dialog.yes_by_y().guarded(crate::dialog::SETTLE_MS)
        };
        let now = self.mono_ms();
        dialog.note_key(now);
        let unasked = code.is_none().then(|| update_glue::Unasked::new(now));
        self.dialog = Some((dialog, PendingAction::RecipeConfirm(unasked)));
        self.guard_new_question(code.unwrap_or(KeyCode::Null));
        // (the button that a bare Enter takes ends the run)
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
    }

    /// The question that was put off, once more.
    fn ask_recipe_question(&mut self, code: KeyCode) {
        let Some(mut r) = self.recipe.running.take() else {
            return;
        };
        if let Hand::Question { what, asked } = &mut r.hand {
            *asked = true;
            let what = what.clone();
            self.put_recipe_question(&r, &what, Some(code));
        }
        self.recipe.running = Some(r);
    }

    /// What quitting would cut short: its name, whether it was asked to end,
    /// whether it waits for an answer.
    pub(super) fn recipe_blocker(&self) -> Option<(String, bool, bool)> {
        let r = self.recipe.running.as_ref()?;
        let mut name = r.name();
        // (it is asked about once the question about quitting is gone)
        if matches!(r.hand, Hand::Line(_)) {
            name = crate::tr!("{name} (sudo를 기다림)", "{name} (waits for sudo)");
        }
        let asks = r.failed().is_some() || r.job.is_asking();
        (!r.job.run().is_over()).then_some((name, r.ending, asks))
    }

    /// How the terminal's job for the step ended.
    pub(super) fn recipe_ran(&mut self, how: Result<i32, String>) {
        if let Some(r) = self.recipe.running.as_mut()
            && matches!(r.hand, Hand::Terminal(_))
        {
            r.hand = Hand::Nothing;
            r.job.ran(how);
        }
    }

    pub(super) fn tick_recipes(&mut self) -> bool {
        let planned = |app: &App| {
            let shown = app.recipes.as_ref().and_then(RecipePane::preview);
            shown.is_some_and(|p| p.plan().is_some())
        };
        let was = planned(self);
        let read = self.recipes.as_mut().is_some_and(RecipePane::tick);
        if let Some(said) = self.recipes.as_mut().and_then(RecipePane::take_said) {
            self.status = Some(sanitize(&said));
        }
        if !was && planned(self) {
            self.recipe_shows_new();
        }
        // the server of the recipe that is shown is there now
        let shown = self.recipes.as_ref().and_then(RecipePane::preview);
        let waits = shown.filter(|p| p.server.is_none() && p.plan().is_some());
        let came = waits.is_some_and(|p| self.recipe_session(&p.recipe.server).is_some());
        if came {
            self.show_recipe_again();
        }
        let Some(mut r) = self.recipe.running.take() else {
            return read | came;
        };
        let before = r.job.run().states().to_vec();
        let quiet = self.dialog.is_none();
        let want = match self.recipe_hand(&mut r) {
            Some(want) => Some(want),
            None => r.job.tick(),
        };
        let news = want.is_some();
        let keep = want.is_none_or(|want| self.recipe_wants(&mut r, want));
        let changed = r.job.run().states() != before;
        // (a yes is for one step)
        r.may_ask &= !changed;
        let seen = r.job.output().count();
        let wrote = std::mem::replace(&mut r.seen, seen) != seen;
        if changed && self.recipes.is_none() && !news {
            let (name, said) = (r.name(), sanitize(&r.job.run().summary()));
            self.status = Some(format!("{name}: {said}"));
        }
        if keep {
            self.recipe.running = Some(r);
        }
        let asked = quiet && self.dialog.is_some();
        read | came | news | changed | wrote | asked
    }

    /// How far the app's part of the step is.
    fn recipe_hand(&mut self, r: &mut Running) -> Option<Want> {
        match std::mem::replace(&mut r.hand, Hand::Nothing) {
            Hand::Nothing => {}
            Hand::Copy(id) => match self.recipe_copy_end(id) {
                Some(how) => return r.job.copied(how),
                None => r.hand = Hand::Copy(id),
            },
            Hand::Line(argv) => self.recipe_terminal(r, argv),
            Hand::Terminal(gone) if gone.strong_count() == 0 => {
                let why = t("터미널에서 실행되지 않음", "not run on the terminal");
                r.job.ran(Err(why.into()));
            }
            hand @ Hand::Terminal(_) => r.hand = hand,
            Hand::Question { what, mut asked } => {
                // what is typed for something else must not answer it
                let looks = self.tool_window() == Some(Kind::Recipes) && self.nothing_on_top();
                let now = self.staying() && self.calm() && (looks || self.person_pauses());
                if !asked && now {
                    asked = true;
                    self.put_recipe_question(r, &what, None);
                }
                r.hand = Hand::Question { what, asked };
            }
        }
        None
    }

    /// Do what the run asks for; `false`: it is over, with nobody looking.
    fn recipe_wants(&mut self, r: &mut Running, want: Want) -> bool {
        match want {
            Want::Copy(batch) => match self.recipe_copy(&r.session, batch) {
                Ok(id) => r.hand = Hand::Copy(id),
                Err(why) => {
                    r.job.copied(Err(why));
                }
            },
            Want::Terminal(argv) => {
                self.recipe_terminal(r, argv);
                if matches!(r.hand, Hand::Line(_)) && self.dialog.is_none() {
                    let name = r.name();
                    self.status = Some(crate::tr!(
                        "{name}: sudo가 터미널을 쓸 차례를 기다림",
                        "{name}: sudo waits for the terminal"
                    ));
                }
            }
            Want::Follow(what) => {
                let how = self.recipe_follow(r, what);
                r.job.ran(how.map(|()| 0));
            }
            want @ (Want::Question(_) | Want::Deletes(_)) => {
                let what = match want {
                    Want::Deletes(what) => Asked::Deletes(what),
                    Want::Question(text) => Asked::Text(text),
                    _ => return true,
                };
                r.hand = Hand::Question { what, asked: false };
                if self.recipes.is_none() {
                    let name = r.name();
                    self.status = Some(crate::tr!(
                        "{name}: 계속할지 물어볼 차례를 기다림",
                        "{name}: waits to ask whether to go on"
                    ));
                }
            }
            Want::Asks => {
                self.recipe_failed(r);
                self.recipe_shows_new();
            }
            Want::Over(_) => {
                // (it was to stop after a step that then failed by itself)
                if !r.ending && !r.told {
                    self.recipe_failed(r);
                }
                self.journal_recipe_of(r);
                let said = sanitize(&r.job.run().summary());
                self.status = Some(format!("{}: {said}", r.name()));
                self.reload_both();
                return self.recipes.is_some();
            }
        }
        true
    }

    /// Put a copy of the recipe in the line of the jobs.
    fn recipe_copy(&mut self, to: &Arc<RemoteSession>, batch: Batch) -> Result<JobId, String> {
        let sources: Vec<PathBuf> = batch.names.iter().map(|n| batch.dir.join(n)).collect();
        // tar and ssh read plain paths
        for path in &sources {
            crate::platform::plain_only(path)?;
        }
        let dest_dir = PathBuf::from(batch.to);
        let shown = crate::platform::shown(&dest_dir);
        let expect = sources.iter().map(|p| (p.clone(), SrcKind::File)).collect();
        let spec = transfer::TransferSpec {
            kind: JobKind::Copy,
            src: transfer::Side::Local,
            src_dir: batch.dir,
            names: batch.names,
            dst: transfer::Side::Remote(Arc::clone(to)),
            dest_dir,
            trash: Arc::clone(&self.trash),
            rsync: self.settings.rsync.clone(),
        };
        let plan = Plan::new(
            tasks::Kind::Copy,
            sources_label(&sources),
            shown,
            sources,
            What::Transfer { spec, expect },
            JobKind::Copy,
        );
        let full = |app: &App| app.status.clone().unwrap_or_default();
        self.enqueue(plan.without_source_folder())
            .ok_or_else(|| full(self))
    }

    /// The job `id` ended. `noted`: it has a record in the journal, so
    /// something of it was done.
    pub(super) fn recipe_copy_noted(&mut self, id: JobId, noted: bool) {
        if noted
            && let Some(r) = self.recipe.running.as_mut()
            && matches!(r.hand, Hand::Copy(of) if of == id)
        {
            r.job.sent_some();
        }
    }

    /// How the copy went, once it is over. All of it, or it failed: what
    /// comes next counts on the new files.
    fn recipe_copy_end(&self, id: JobId) -> Option<Result<(), String>> {
        use tasks::State as Is;
        let Some(job) = self.queue.get(id) else {
            return Some(Err(t("복사 작업이 없어짐", "the copy is gone").into()));
        };
        let note = || job.note.as_deref().map(sanitize);
        Some(match job.state {
            Is::Waiting | Is::Running => return None,
            Is::Done => Ok(()),
            Is::Cancelled => Err(t("복사를 취소함", "the copy was cancelled").into()),
            Is::Partial => {
                let why = t("올리지 않은 것이 있음", "not everything was sent");
                Err(note().map_or_else(|| why.into(), |note| format!("{why}: {note}")))
            }
            Is::Failed => Err(note().unwrap_or_else(|| job.state.label().into())),
        })
    }

    /// `argv` gets the terminal, as soon as nothing else waits for it. When
    /// the keys are not in the window of the recipe it is asked first: what is
    /// typed for something else would go into the box for the password.
    fn recipe_terminal(&mut self, r: &mut Running, argv: Vec<OsString>) {
        let looks = self.tool_window() == Some(Kind::Recipes);
        if self.pending_monitor.is_some() || !(looks || r.may_ask) {
            r.hand = Hand::Line(argv);
            if self.pending_monitor.is_none()
                && self.staying()
                && self.calm()
                && self.person_pauses()
            {
                self.ask_for_sudo(r);
            }
            return;
        }
        let alive = Arc::new(());
        r.hand = Hand::Terminal(Arc::downgrade(&alive));
        self.pending_monitor = Some(MonitorJob {
            argv,
            cwd: PathBuf::from("."),
            label: r.name(),
            recipe: Some(alive),
            ..Default::default()
        });
    }

    fn ask_for_sudo(&mut self, r: &Running) {
        let (name, n) = (r.name(), r.job.run().at() + 1);
        let lines = vec![
            crate::tr!("{name}: {n}단계", "{name}: step {n}"),
            t(
                "sudo가 터미널에서 암호를 물을 수 있습니다.",
                "sudo may ask for the password on the terminal.",
            )
            .into(),
        ];
        let mut dialog = Dialog::choice(
            t("서비스에 sudo가 필요함", "The service needs sudo"),
            lines,
            vec![
                t("지금 실행", "Run it now").into(),
                t("실행 안 함", "Do not run").into(),
            ],
        )
        .yes_by_y()
        .guarded(crate::dialog::SETTLE_MS);
        let now = self.mono_ms();
        dialog.note_key(now);
        let guard = update_glue::Unasked::new(now);
        self.dialog = Some((dialog, PendingAction::RecipeSudo(guard)));
        // (no key opened it)
        self.guard_new_question(KeyCode::Null);
    }

    /// The log of a recipe beside the files, in the place of the window. One
    /// that nobody looks at does not take the place of something else.
    fn recipe_follow(&mut self, r: &Running, what: Do) -> Result<(), String> {
        if self.recipes.is_none() {
            return Ok(());
        }
        let mut pane = match what {
            Do::LogPath(path) => {
                FollowPane::open_on(Some(Arc::clone(&r.session)), PathBuf::from(path))
            }
            Do::LogUnit { unit, scope } => {
                let hands = self.recipe_hands(&r.session, r.job.run().recipe(), &r.address);
                let follower = crate::services_logs::spawn(hands.services, scope, &unit)?;
                let title = format!("journalctl {}", unit.replace(['/', '\\'], "_"));
                FollowPane::with_follower(PathBuf::from(title), follower)
            }
            _ => return Ok(()),
        };
        pane.core.hide(r.job.run().secrets().clone());
        let keys = self.tool_window() == Some(Kind::Recipes);
        self.close_tools();
        self.follow = Some(pane);
        if let Some(f) = self.follow.as_mut() {
            f.focused = keys;
        }
        Ok(())
    }

    /// The recipe under way, or the one that is over, into the journal, if it
    /// is not there yet: before it is dropped, and as hdir ends.
    pub(super) fn journal_recipe(&mut self) {
        if let Some(mut r) = self.recipe.running.take() {
            self.journal_recipe_of(&mut r);
            self.recipe.running = Some(r);
        }
    }

    fn journal_recipe_of(&mut self, r: &mut Running) {
        if !std::mem::replace(&mut r.noted, true) {
            self.journal_record(recipe_record(&r.job));
        }
    }

    /// A step failed: into the failure log, without the command, the values
    /// and the output; in a box too when the window is not there to say it.
    fn recipe_failed(&mut self, r: &mut Running) {
        r.told = true;
        let Some((at, why)) = r.failed() else {
            return;
        };
        let word = r.job.run().recipe().steps.get(at).map_or("", step_word);
        let (name, n) = (r.name(), at + 1);
        let what = crate::tr!("{name}: {n}단계 {word}", "{name}: step {n}, {word}");
        let title = t("배포 레시피 실패", "Deploy recipe failed");
        let failure = super::fail_glue::item_failure(title, &what, why);
        let copy = matches!(
            r.job.run().recipe().steps[at],
            crate::recipes::Step::Copy { .. }
        );
        // (a copy that failed has had its own box)
        if self.recipes.is_some() || (copy && !self.fail_box.is_empty()) {
            self.record_failure(&failure);
        } else {
            self.tell_failure(failure);
        }
        self.status = Some(crate::tr!(
            "{what} 실패: {}",
            "{what} failed: {}",
            sanitize(why)
        ));
    }
}

/// The record of a run: the kind of each step and what became of it, nothing
/// of what is written in it.
fn recipe_record(job: &Job) -> Draft {
    let steps = &job.run().recipe().steps;
    let mut entry = Entry::new(crate::journal::Op::Recipe);
    entry.title = Some(Stored::of(&job.name));
    entry.dst = Some(Place::new(Some(&job.server), Path::new("")));
    let fates = job.fates(super::journal_glue::hdir_ended());
    let item = |(i, (step, fate)): (usize, (&Step, Fate))| {
        let (why, partly) = match &fate {
            Fate::Done => (None, false),
            Fate::Partly(why) => (Some(why.as_str()), true),
            Fate::Nothing(why) => (Some(why.as_str()), false),
        };
        let mut item = Item::new(step_key(step), why);
        if partly {
            item.result = PARTIAL.into();
        }
        item.step = Some(i + 1);
        item.no_undo = item.did()
            && matches!(
                step,
                Step::Sync { .. } | Step::Run { .. } | Step::Service { .. } | Step::Docker { .. }
            );
        item
    };
    entry.items = steps.iter().zip(fates).enumerate().map(item).collect();
    entry.cap();
    Draft {
        entry,
        ..Draft::default()
    }
}

/// What of the server a step is about to delete, for the question.
fn deletes_lines(what: &Deletes) -> Vec<String> {
    const NAMED: usize = 8;
    let (to, all, n) = (sanitize(&what.to), what.all, what.unseen.len());
    let mut lines = vec![
        crate::tr!(
            "{to}에서 {all}개를 지웁니다. 되돌릴 수 없습니다.",
            "Deletes {all} in {to}. This cannot be undone."
        ),
        crate::tr!("미리보기에 없던 것 {n}개:", "Not in the preview ({n}):"),
    ];
    let name = |n: &String| format!("  {}", sanitize(n));
    lines.extend(what.unseen.iter().take(NAMED).map(name));
    if let more @ 1.. = n.saturating_sub(NAMED) {
        lines.push(crate::tr!("  외 {more}개", "  and {more} more"));
    }
    lines
}

impl App {
    /// What does the steps of `recipe`, on `session` at `address`, and here.
    fn recipe_hands(&self, session: &Arc<RemoteSession>, recipe: &Recipe, address: &str) -> Hands {
        let docker = &self.settings.docker;
        let docker = DockerTransport::new(Arc::clone(session), docker, b"/".to_vec());
        Hands {
            session: Arc::clone(session),
            services: Arc::new(RemoteTransport::new(Arc::clone(session), b"/".to_vec())),
            docker: Arc::new(docker),
            base: recipe.base.clone(),
            of_folder: recipe.of_folder,
            shell: crate::recipe_exec::local_shell(),
            address: address.into(),
            rsync: self.recipe.rsync.clone().unwrap_or_else(|| "rsync".into()),
        }
    }
}
