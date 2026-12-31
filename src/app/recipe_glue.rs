//! The deploy recipes in the app (HDIR-571, docs/recipes.md §4 and §6): the
//! window, the connection a recipe needs, and what only the app can do for one
//! that runs: a copy through its jobs, `sudo` on the terminal, a log beside
//! the files. The run goes on without the window.

use std::sync::Weak;

use super::*;
use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::plugin::fields::Field;
use crate::recipe_exec::Hands;
use crate::recipe_job::{Batch, Job, Want};
use crate::recipe_plan::{Values, answer, date};
use crate::recipe_run::{Do, End, Run, Server as Can, State as Step, asks};
use crate::recipe_text::step_word;
use crate::recipe_view::{self, Outcome, Preview, RecipePane};
use crate::recipes::{FILE, Recipe};
use crate::remote::RemoteOs;
use crate::services_run::RemoteTransport;
use crate::toolwin::Kind;

#[derive(Default)]
pub(super) struct State {
    pub(super) running: Option<Running>,
    /// What was typed for the values of a recipe, by its name: until hdir
    /// ends, in memory only.
    typed: std::collections::HashMap<String, Vec<(String, String)>>,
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
}

/// What of the step is the app's to do.
enum Hand {
    Nothing,
    Copy(JobId),
    /// Something else waits for the terminal.
    Line(Vec<OsString>),
    /// Gone when the terminal's job is, however that ended.
    Terminal(Weak<()>),
}

impl Running {
    /// The number of the step under way and why it failed, if it did.
    fn failed(&self) -> Option<(usize, &str)> {
        let run = self.job.run();
        match run.states().get(run.at()) {
            Some(Step::Failed(why)) => Some((run.at(), why)),
            _ => None,
        }
    }

    /// Whether something else has the terminal that the step needs.
    #[cfg(test)]
    pub(super) fn waits_in_line(&self) -> bool {
        matches!(self.hand, Hand::Line(_))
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
        let pane = RecipePane::open(self.config_dir.clone(), std::env::home_dir(), runs);
        self.recipes = Some(pane);
        self.tool_opened(Kind::Recipes);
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
            self.recipe.running = None;
        }
        self.status = None;
        match outcome {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Recipes),
            Outcome::Notice(said) => self.status = Some(said),
            Outcome::Edit(line) => self.edit_recipes(line, false),
            Outcome::Create => self.edit_recipes(0, true),
            Outcome::Choose(name, recipe) => self.choose_recipe(name, recipe),
            Outcome::Connect(server) => self.connect_for_recipe(&server),
            Outcome::Again => self.show_recipe_again(),
            Outcome::Start => self.start_recipe(key.code),
            Outcome::Retry => self.go_on_with_recipe(true),
            Outcome::Skip => self.go_on_with_recipe(false),
            Outcome::GiveUp => {
                if let Some(r) = self.recipe.running.as_mut() {
                    r.job.give_up();
                }
            }
            Outcome::Stop => self.stop_recipe_step(key.code),
        }
    }

    // ---- the file

    /// `recipes.toml` in the editor at `line` (0: none); `create`: it is made
    /// as the editor starts, with an example in it.
    fn edit_recipes(&mut self, line: usize, create: bool) {
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        self.pending_edit = None;
        self.queue_edit_at(&dir.join(FILE), (line > 0).then_some(line));
        if let Some(job) = self.pending_edit.as_mut() {
            job.config = Some(ConfigEdit {
                dir,
                create,
                recipes: true,
            });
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
            label: ask.label.clone(),
            lines: 1,
            choices: Vec::new(),
            default: String::new(),
            required: true,
        };
        let fields = recipe.ask.iter().map(field).collect();
        let last = self.recipe.typed.get(&name).cloned().unwrap_or_default();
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
        self.recipe.typed.insert(name.clone(), typed.clone());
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
        let values = Values {
            file: None,
            date: now.map_or_else(String::new, |at| date(&at, (secs % 60) as u32)),
            ask,
        };
        let found = self.recipe_session(&recipe.server);
        let (can, session) = found.unzip();
        let address = move || session.map_or_else(String::new, |s| s.address());
        if let Some(pane) = self.recipes.as_mut() {
            pane.show(Preview::new(name, recipe, values, can, address));
        }
    }

    fn show_recipe_again(&mut self) {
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
        let (name, recipe, shown) = (p.name.clone(), Arc::clone(&p.recipe), p.server);
        // it may have dropped, or be another kind of server by now
        let now = self.recipe_session(&recipe.server).map(|(can, _)| can);
        if now != shown {
            self.status = Some(match now {
                None => no_connection(&recipe.server),
                Some(_) => t(
                    "서버의 설정이 바뀌어 다시 확인함",
                    "The server's settings have changed: looked again",
                )
                .into(),
            });
            return self.show_recipe_again();
        }
        let Some(can) = now.filter(|can| asks(&recipe, *can)) else {
            return self.run_recipe();
        };
        let address = p.address().unwrap_or_default();
        let (name, server) = (sanitize(&name), sanitize(&recipe.server));
        let n = recipe.steps.len();
        let lines = vec![
            crate::tr!("레시피: {name} ({n}단계)", "Recipe: {name} ({n} steps)"),
            crate::tr!("서버: {server} ({address})", "Server: {server} ({address})"),
        ];
        let (run, cancel) = (t("실행", "Run"), t("취소", "Cancel"));
        let mut dialog = if can.prod {
            let title = t("운영 서버에서 실행", "Run on a production server");
            Dialog::danger_choice(title, lines, run, cancel)
        } else {
            let title = t("배포 레시피 실행", "Run the deploy recipe");
            Dialog::choice(title, lines, vec![run.into(), cancel.into()])
        };
        dialog.note_key(self.mono_ms());
        self.dialog = Some((dialog, PendingAction::RecipeStart));
        self.guard_new_question(code);
    }

    /// Run what the window shows.
    pub(super) fn run_recipe(&mut self) {
        let shown = self.recipes.as_ref().and_then(RecipePane::preview);
        let Some((p, plan)) = shown.and_then(|p| Some((p, p.plan()?))) else {
            self.status = Some(t("창이 닫혀 실행하지 않음", "The window closed: not run").into());
            return;
        };
        let Some((_, session)) = self.recipe_session(&p.recipe.server) else {
            self.status = Some(no_connection(&p.recipe.server));
            return self.show_recipe_again();
        };
        let run = Run::new(Arc::clone(&p.recipe), p.values.clone(), plan);
        let hands = recipe_hands(&session, &p.recipe);
        let job = Job::new(p.name.clone(), p.recipe.server.clone(), run, hands);
        self.recipe.running = Some(Running {
            job,
            session,
            hand: Hand::Nothing,
            ending: false,
            told: false,
            seen: 0,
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
        let Some(r) = self.recipe.running.as_mut() else {
            return;
        };
        if let Some(session) = session {
            r.job
                .set_hands(recipe_hands(&session, r.job.run().recipe()));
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
            Hand::Nothing => {}
        }
    }

    /// What quitting would cut short: its name, whether it was asked to end,
    /// whether it waits for an answer.
    pub(super) fn recipe_blocker(&self) -> Option<(String, bool, bool)> {
        let r = self.recipe.running.as_ref()?;
        (!r.job.run().is_over()).then(|| (r.name(), r.ending, r.failed().is_some()))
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
        let read = self.recipes.as_mut().is_some_and(RecipePane::tick);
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
        let want = match self.recipe_hand(&mut r) {
            Some(want) => Some(want),
            None => r.job.tick(),
        };
        let news = want.is_some();
        let keep = want.is_none_or(|want| self.recipe_wants(&mut r, want));
        let changed = r.job.run().states() != before;
        let seen = r.job.output().count();
        let wrote = std::mem::replace(&mut r.seen, seen) != seen;
        if changed && self.recipes.is_none() && !news {
            let (name, said) = (r.name(), sanitize(&r.job.run().summary()));
            self.status = Some(format!("{name}: {said}"));
        }
        if keep {
            self.recipe.running = Some(r);
        }
        read | came | news | changed | wrote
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
            Want::Terminal(argv) => self.recipe_terminal(r, argv),
            Want::Follow(what) => self.recipe_follow(r, what),
            Want::Asks => self.recipe_failed(r),
            Want::Over(end) => {
                // (it was to stop after a step that then failed by itself)
                if !r.ending && !r.told {
                    self.recipe_failed(r);
                }
                let name = r.name();
                let n = r.job.run().recipe().steps.len();
                self.status = Some(match end {
                    End::Done => crate::tr!("{name}: {n}단계 끝남", "{name}: {n} steps done"),
                    End::Stopped(at) => {
                        let at = at + 1;
                        crate::tr!(
                            "{name}: {at}단계에서 멈춤 (전체 {n}단계)",
                            "{name}: stopped at step {at} of {n}"
                        )
                    }
                });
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

    /// `argv` gets the terminal, as soon as nothing else waits for it.
    fn recipe_terminal(&mut self, r: &mut Running, argv: Vec<OsString>) {
        if self.pending_monitor.is_some() {
            r.hand = Hand::Line(argv);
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

    /// The log of a recipe beside the files, in the place of the window. One
    /// that nobody looks at does not take the place of something else.
    fn recipe_follow(&mut self, r: &Running, what: Do) {
        if self.recipes.is_none() {
            return;
        }
        let pane = match what {
            Do::LogPath(path) => {
                FollowPane::open_on(Some(Arc::clone(&r.session)), PathBuf::from(path))
            }
            Do::LogUnit { unit, scope } => {
                let transport = recipe_hands(&r.session, r.job.run().recipe()).services;
                match crate::services_logs::spawn(transport, scope, &unit) {
                    Ok(follower) => {
                        let title = format!("journalctl {}", unit.replace(['/', '\\'], "_"));
                        FollowPane::with_follower(PathBuf::from(title), follower)
                    }
                    Err(why) => {
                        self.status = Some(why);
                        return;
                    }
                }
            }
            _ => return,
        };
        let keys = self.tool_window() == Some(Kind::Recipes);
        self.close_tools();
        self.follow = Some(pane);
        if let Some(f) = self.follow.as_mut() {
            f.focused = keys;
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

/// What does the steps of `recipe`, on `session` and here.
fn recipe_hands(session: &Arc<RemoteSession>, recipe: &Recipe) -> Hands {
    Hands {
        session: Arc::clone(session),
        services: Arc::new(RemoteTransport::new(Arc::clone(session), b"/".to_vec())),
        base: recipe.base.clone(),
        shell: crate::recipe_exec::local_shell(),
    }
}
