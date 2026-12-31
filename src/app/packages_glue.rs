//! The packages window in the app (HDIR-340): opening it for the active
//! panel's host, the keys it takes, its menu, the question before a change
//! and the change on the terminal. The window is `packages_view`, the
//! commands `packages`, running them `packages_run`, the question's lines
//! `packages_ask`.

use super::docker_glue::no_docker_by_env;
use super::*;
use crate::fail_box::Failure;
use crate::i18n::t;
use crate::packages::Manager;
use crate::packages_ask::{Ask, Verb, id_of, lines, words_of};
use crate::packages_change::shown_lines;
use crate::packages_run::{LocalRunner, RemoteRunner, Runner, Unavailable, winget_error};
use crate::packages_view::Outcome;
use crate::packages_winget;
use crate::toolwin::Kind;

/// What a new app uses for this computer's package manager: the real one,
/// except in a test build, where nothing may start it.
///
/// `cfg!(test)` is the unit tests of this crate only. The integration tests
/// in `tests/` and anything else that must not reach brew, apt, dnf or winget set
/// `HDIR_NO_PACKAGES` (any non-empty value).
pub(super) fn default_local() -> Option<Arc<dyn Runner>> {
    if cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_PACKAGES").as_deref()) {
        Some(Arc::new(Unavailable))
    } else {
        None
    }
}

/// Where a yes to sending names to OSV.dev is kept (deleting the file takes
/// it back): none in a test build.
pub(super) fn default_consent() -> Option<PathBuf> {
    let cache = (!cfg!(test)).then(dirs::cache_dir).flatten();
    cache.map(|c| c.join(crate::APP_NAME).join("osv-send"))
}

/// A change that was asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagesJob {
    /// The window it was asked from.
    serial: u64,
    /// True when started from the companion tools window (`HDIR-456`).
    companion: bool,
    ask: Ask,
    /// The screen the question was made for.
    size: (u16, u16),
    /// The question could be shown: without that there is no "yes".
    fits: bool,
}

impl App {
    /// The window over the panels (on the active panel's host), or close it.
    pub(super) fn toggle_packages(&mut self) {
        if self.tool_toggles(Kind::Packages) {
            return;
        }
        let session = self.panels[self.active].location.session().cloned();
        let runner: Arc<dyn Runner> = match session.as_ref() {
            Some(session) => Arc::new(RemoteRunner::new(Arc::clone(session))),
            None => self
                .packages_local
                .clone()
                .unwrap_or_else(|| Arc::new(LocalRunner::system())),
        };
        self.status = None;
        self.close_tools();
        let consent = self.packages_consent.clone();
        let offline = self.settings.offline;
        let pane = PackagesPane::open_set(runner, &self.list_readers, consent, offline);
        self.packages = Some(pane);
        self.tool_opened_for(Kind::Packages, session);
        // a key of the window before is no part of a paste into this one
        self.packages_last_key = None;
    }

    /// A paste into the search line comes as keys, and only its first line is
    /// taken: a line break read with others, or soon after the key before it
    /// (`pasted`), ends nothing, and what follows it must not act on the
    /// window. As the alias form, a key soon after the one dropped before is
    /// still that paste. Esc always gets through.
    fn packages_paste_drops(&mut self, key: &KeyEvent, now: Instant, pasted: bool) -> bool {
        if let Some(at) = self.packages_pasted {
            let since = now.saturating_duration_since(at);
            let fresh =
                since < self.palette_paste_gap || (self.burst && since < self.palette_settle);
            if fresh && key.code != KeyCode::Esc {
                self.packages_pasted = Some(now);
                return true;
            }
            self.packages_pasted = None;
        }
        if (self.burst || pasted)
            && line_break(key)
            && self
                .packages
                .as_ref()
                .is_some_and(PackagesPane::search_line)
        {
            self.packages_pasted = Some(now);
            return true;
        }
        false
    }

    pub(super) fn handle_packages_key(&mut self, key: KeyEvent) {
        let now = (self.mono)();
        let text = of_text(&key);
        let last = self.packages_last_key.take();
        // the app's rule for keys that come as a paste: text soon after text.
        // A burst read late carries on a paste, and starts none: keys typed
        // ahead of a slow screen, or over ssh, come in bursts too.
        let pasted = text
            && last.is_some_and(|l| {
                let since = now.saturating_duration_since(l.at);
                l.text
                    && (since < self.palette_paste_gap
                        || (self.burst && l.pasted && since < self.palette_settle))
            });
        self.packages_last_key = Some(LastKey {
            at: now,
            started: false,
            text,
            pasted,
        });
        if self.packages_paste_drops(&key, now, pasted) {
            return;
        }
        // pasted outside a text field: it asks for no change, and opens no
        // leader menu whose next key would
        let leader = matches!(key.code, KeyCode::Char(c) if self.settings.leader.is_leader(c));
        if pasted
            && let Some(pane) = self.packages.as_mut()
            && !pane.typing()
        {
            // the key that started the check was the paste's too
            let dropped = last.is_some_and(|l| l.started);
            if dropped {
                pane.forget_ask();
            }
            let asks = matches!(key.code, KeyCode::Char('u' | 'U' | 'd' | 'R' | 'I' | 'A'))
                || (pane.asks_to_send() && key.code == KeyCode::Char('y'));
            if dropped || asks || leader {
                self.status = Some(
                    t(
                        "붙여 넣은 글로 보고 바꾸지 않음: 직접 누르세요",
                        "Taken as a paste, nothing changed: press the key yourself",
                    )
                    .into(),
                );
            }
            if asks || leader {
                // nor waits for a key of the jobs' shortcut it began
                if leader {
                    self.tool_lead = None;
                }
                return;
            }
        }
        // `\` is text only in the filter being typed
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && !self.packages.as_ref().is_some_and(PackagesPane::typing)
            // every key answers the question about sending: no menu over it
            && !self.packages.as_ref().is_some_and(PackagesPane::asks_to_send)
            && self.open_leader(&key, Context::Packages)
        {
            return;
        }
        let way = self.packages_update_way();
        let Some(pane) = self.packages.as_mut() else {
            return;
        };
        pane.update_way = way;
        let was_checking = pane.checking();
        let out = pane.key(key, &self.settings.keymap);
        if !was_checking
            && pane.checking()
            && let Some(last) = self.packages_last_key.as_mut()
        {
            last.started = true;
        }
        self.packages_outcome(out);
    }

    /// The leader menu's way to updating hdir, from the panels.
    fn packages_update_way(&self) -> Option<String> {
        self.settings
            .leader
            .path_text(Context::Panel, Action::Update)
    }

    /// An entry of the window's leader menu: its action, or its letter.
    pub(super) fn packages_command(&mut self, cmd: crate::leader::Cmd) {
        use crate::leader::Cmd;
        let way = self.packages_update_way();
        let Some(pane) = self.packages.as_mut() else {
            return;
        };
        // a menu's entry is no answer to the question: it is a no
        pane.refuse_send();
        pane.update_way = way;
        let was_checking = pane.checking();
        let out = match cmd {
            Cmd::Action(a) => pane.act(a),
            _ => match cmd.key_code() {
                Some(key) => pane.key(
                    KeyEvent::new(key, KeyModifiers::NONE),
                    &self.settings.keymap,
                ),
                None => return,
            },
        };
        // a check from the menu, as one from a key: a paste that follows
        // drops it (`\u` pasted, whose `\` could not be told from a person's)
        if !was_checking && pane.checking() {
            self.packages_last_key = Some(LastKey {
                at: (self.mono)(),
                started: true,
                text: true,
                pasted: false,
            });
        }
        self.packages_outcome(out);
    }

    fn packages_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::Close => self.tool_closes(Kind::Packages),
            Outcome::Notice(msg) => self.status = Some(msg),
            Outcome::Copy(name) => {
                let done = crate::tr!("복사함: {name}", "Copied: {name}");
                self.copy_raw_text(&name, done);
            }
            Outcome::None => {}
        }
    }

    /// Take what the window's workers sent, and ask what was worked out;
    /// true when something changed.
    pub(super) fn tick_packages(&mut self) -> bool {
        let mut changed = self.packages.as_mut().is_some_and(PackagesPane::tick);
        changed |= self.keep_packages_question();
        if self.packages.as_ref().is_some_and(PackagesPane::has_ask)
            && self.packages_may_ask()
            && let Some(ask) = self.packages.as_mut().and_then(PackagesPane::take_ask)
        {
            self.ask_packages(ask);
            changed = true;
        }
        changed
    }

    /// Whether the window that asked is still there, on the same manager.
    fn packages_is(&self, job: &PackagesJob) -> bool {
        if job.companion {
            self.companion
                .as_ref()
                .is_some_and(|p| p.serial == job.serial && p.manager() == Some(job.ask.manager))
        } else {
            self.packages
                .as_ref()
                .is_some_and(|p| p.serial() == job.serial && p.manager() == Some(job.ask.manager))
        }
    }

    /// Nothing else is on top of the window or has the keys.
    fn packages_may_ask(&self) -> bool {
        self.packages_takes_keys()
            && self.tool_has_the_keys()
            && self.calm()
            && !self.quit_asking()
            && self.leader.is_none()
            && self.tool_lead.is_none()
            && self.hangul_notice.is_none()
            && self.fail_box.is_empty()
    }

    fn ask_packages(&mut self, ask: Ask) {
        let Some(serial) = self.packages.as_ref().map(PackagesPane::serial) else {
            return;
        };
        self.open_packages_dialog(serial, false, ask);
    }

    pub(super) fn ask_companion_install(&mut self, serial: u64, ask: Ask) {
        self.open_packages_dialog(serial, true, ask);
    }

    fn open_packages_dialog(&mut self, serial: u64, companion: bool, ask: Ask) {
        let (title, yes) = words_of(ask.verb);
        // the terminal is taken from what runs
        if self.jobs_run() {
            return self.refuse_packages();
        }
        let size = (self.term_width, self.term_height);
        let (message, fits) = question(&ask, size);
        let cancel = t("취소", "Cancel");
        // it opens by itself, later than its key: Cancel is chosen
        let mut dialog = if ask.verb == Verb::Remove {
            Dialog::danger_choice(title, message, yes, cancel)
        } else {
            let buttons = vec![yes.to_string(), cancel.to_string()];
            Dialog::choice_with_default(title, message, buttons, 1)
                .yes_by_y()
                .guarded(dialog::SETTLE_MS)
        };
        // it opens by itself: a key held or on its way is no answer
        dialog.note_key(self.mono_ms());
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
        self.status = None;
        let job = PackagesJob {
            serial,
            companion,
            ask,
            size,
            fits,
        };
        self.dialog = Some((dialog, PendingAction::Packages(Box::new(job))));
    }

    /// The question goes with its window, and is made again for a screen of
    /// another size.
    fn keep_packages_question(&mut self) -> bool {
        let Some((_, PendingAction::Packages(job))) = &self.dialog else {
            return false;
        };
        if !self.packages_is(job) {
            self.dialog = None;
            return true;
        }
        let size = (self.term_width, self.term_height);
        if job.size == size {
            return false;
        }
        if let Some((Dialog::Choice { message, .. }, PendingAction::Packages(job))) =
            &mut self.dialog
        {
            (*message, job.fits) = question(&job.ask, size);
            job.size = size;
        }
        true
    }

    /// A "yes" that may not be taken: the question on screen is not (all) of
    /// what would run.
    pub(super) fn packages_unseen(&self, job: &PackagesJob) -> bool {
        !job.fits || job.size != (self.term_width, self.term_height)
    }

    /// The offline mode is on, and this would fetch from the internet.
    fn packages_kept_offline(&self, job: &PackagesJob) -> bool {
        self.settings.offline && job.ask.is_public()
    }

    /// The offline mode was read again: a question it forbids goes, and so
    /// does what was answered yes and has not started.
    pub(super) fn settle_packages_question(&mut self) {
        let forbidden = |job: &PackagesJob| self.packages_kept_offline(job);
        let open = matches!(&self.dialog, Some((_, PendingAction::Packages(j))) if forbidden(j));
        let waits = self.pending_packages.as_ref().is_some_and(forbidden);
        let verb = match &self.dialog {
            Some((_, PendingAction::Packages(j))) if open => Some(j.ask.verb),
            _ => (self.pending_packages.as_ref())
                .filter(|_| waits)
                .map(|j| j.ask.verb),
        };
        if open {
            self.dialog = None;
        }
        if waits {
            self.pending_packages = None;
        }
        if let Some(verb) = verb {
            self.say_npm_offline(verb);
        }
    }

    fn say_npm_offline(&mut self, verb: Verb) {
        if let Some(pane) = self.packages.as_mut() {
            let why = match pane.manager().and_then(crate::packages::Manager::py) {
                // (only an old pipx fetches to remove)
                Some(_) if verb == Verb::Remove => crate::packages_py::old_pipx_offline(),
                Some(_) => crate::packages_py::offline_why(),
                None => crate::packages_npm::offline_why(),
            };
            pane.tell(vec![why]);
        }
    }

    /// The question was answered yes.
    pub(super) fn confirm_packages(&mut self, job: PackagesJob) {
        if !self.packages_is(&job) {
            return;
        }
        if self.jobs_run() {
            return self.refuse_packages();
        }
        if self.packages_kept_offline(&job) {
            return self.say_npm_offline(job.ask.verb);
        }
        self.pending_packages = Some(job);
    }

    /// The confirmed commands on the terminal, one after the other; the
    /// first that fails ends it (winget: [`Self::run_each`]). Their output stays until a key.
    pub(super) fn packages_work(&mut self) -> Option<Work> {
        // a job may have started since the question was answered
        if self.pending_packages.is_some() && self.jobs_run() {
            self.pending_packages = None;
            self.refuse_packages();
            return None;
        }
        let job = self.pending_packages.take()?;
        let title = crate::tr!("패키지: {}", "Packages: {}", words_of(job.ask.verb).0);
        if job.ask.manager == Manager::Winget {
            return Some(self.each_work(job).titled(title).alone());
        }
        // not the panel's folder: its files must not choose what runs
        let home = self.packages_folder();
        let work = Work::new(
            job,
            move |job, hands| run_all(&job.ask, &home, hands),
            |app, job, came, left| {
                let started = came.is_some();
                let mut said = came.unwrap_or_default();
                let mut done = (started && said.is_empty()).then(|| {
                    t(
                        "명령을 마침 (종료 코드 0)",
                        "The commands ran (exit code 0)",
                    )
                    .to_string()
                });
                if let Err(e) = left {
                    // with the failure it is one of the lines of a warning
                    said.extend(done.take());
                    said.push(no_terminal(started, &e));
                }
                app.packages_ran(job.serial, job.companion, said, done);
            },
        );
        Some(work.titled(title).alone())
    }

    /// Where the commands run.
    fn packages_folder(&self) -> PathBuf {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        self.home_dir.clone().unwrap_or_else(|| root.into())
    }

    /// The commands of winget, one for each package: one that fails does not
    /// keep the others from running, only Ctrl-C does. What failed is told
    /// in one box, and recorded once.
    fn each_work(&mut self, job: PackagesJob) -> Work {
        let home = self.packages_folder();
        let runner = if job.companion {
            self.companion
                .as_ref()
                .map(crate::companion_view::CompanionPane::runner)
        } else {
            self.packages.as_ref().map(PackagesPane::runner)
        };
        Work::new(
            job,
            move |job, hands| run_each(&job.ask, &home, runner.as_deref(), hands),
            |app, job, came, left| app.each_ran(&job, came, left),
        )
    }

    fn each_ran(&mut self, job: &PackagesJob, came: Option<Each>, outcome: std::io::Result<()>) {
        let started = came.is_some();
        let Each {
            done,
            stopped,
            stopped_one,
            failed,
        } = came.unwrap_or_default();
        let all = job.ask.steps.commands.len();
        let mut said = Vec::new();
        let text = counts(done, failed.len(), all, stopped);
        let mut good = None;
        if started {
            if failed.is_empty() && !stopped {
                good = Some(text.clone());
            } else {
                said.push(text.clone());
            }
        }
        if let Err(e) = outcome {
            said.extend(good.take());
            said.push(no_terminal(started, &e));
        }
        // only what the person stopped is no failure to tell
        if failed.len() > usize::from(stopped_one) {
            let (title, _) = words_of(job.ask.verb);
            let title = crate::tr!("winget 실패: {title}", "winget failed: {title}");
            let details = failed.iter().map(|(what, why)| format!("{what}: {why}"));
            let mut failure = Failure::new(title, text, details.collect());
            failure.items = failed.into_iter().map(|(what, _)| what).collect();
            self.tell_failure(failure);
        }
        self.packages_ran(job.serial, job.companion, said, good);
    }

    /// Tell the window that asked, or the status line, how it went.
    fn packages_ran(
        &mut self,
        serial: u64,
        companion: bool,
        mut said: Vec<String>,
        done: Option<String>,
    ) {
        if companion {
            if let Some(pane) = self.companion.as_mut().filter(|p| p.serial == serial) {
                pane.reload();
            }
            said.extend(done);
            self.status = Some(said.join(" · "));
            return;
        }
        match self.packages.as_mut().filter(|p| p.serial() == serial) {
            Some(pane) => pane.after_run(said, done),
            None => {
                said.extend(done);
                self.status = Some(said.join(" · "));
            }
        }
    }
}

/// The commands one after the other, up to the first that fails; gives the
/// lines that tell of it, none when all went well.
fn run_all(ask: &Ask, home: &Path, hands: &Hands) -> Vec<String> {
    let typed = |i: usize, host: Option<&str>| {
        shown_lines(std::slice::from_ref(&ask.steps.commands[i]), host)
    };
    let mut said = Vec::new();
    for (i, argv) in ask.argv.iter().enumerate() {
        for line in typed(i, ask.host.as_deref()) {
            hands.say(&line);
        }
        // an Enter on its way is no answer to the manager's question
        hands.discard();
        let (code, why) = match hands.launcher.run_shell(argv, home) {
            Ok(0) => continue,
            Ok(code) => ended(code, ask.host.is_some()),
            Err(e) => (None, e),
        };
        let line = typed(i, None).concat();
        said.push(crate::tr!("실패 ({why}): {line}", "Failed ({why}): {line}"));
        for next in i + 1..ask.argv.len() {
            let line = typed(next, None).concat();
            said.push(crate::tr!("실행하지 않음: {line}", "Not run: {line}"));
        }
        for line in &said {
            hands.say(&crate::compare_view::sanitize(line));
        }
        match code {
            Some(code) => hands.launcher.wait_key_after(code),
            None => hands.launcher.wait_key(),
        }
        return said;
    }
    hands.launcher.wait_key();
    said
}

/// What came of the commands of [`run_each`].
#[derive(Default)]
struct Each {
    done: usize,
    stopped: bool,
    /// The last of `failed` is what Ctrl-C ended.
    stopped_one: bool,
    /// (what, why)
    failed: Vec<(String, String)>,
}

/// All of the commands, also after one that fails; only Ctrl-C ends it.
fn run_each(ask: &Ask, home: &Path, runner: Option<&dyn Runner>, hands: &Hands) -> Each {
    let launcher = &hands.launcher;
    let commands = &ask.steps.commands;
    let all = commands.len();
    let mut came = Each::default();
    // what winget says about a code, asked for once
    let mut known: Vec<(i32, Option<String>)> = Vec::new();
    for (i, (argv, command)) in ask.argv.iter().zip(commands).enumerate() {
        // between two commands, or during one that ended well
        if launcher.interrupted() {
            came.stopped = true;
            break;
        }
        let line = shown_lines(std::slice::from_ref(command), None).concat();
        hands.say(&format!("({}/{all}) {line}", i + 1));
        hands.discard();
        let (why, stop) = match launcher.run_shell(argv, home) {
            Ok(0) => {
                came.done += 1;
                continue;
            }
            Ok(code) if launcher.interrupted() || packages_winget::stopped(code) => {
                (ended(-1, false).1, true)
            }
            Ok(code) if code < -1 => {
                if !known.iter().any(|(c, _)| *c == code) {
                    let said = runner.and_then(|r| winget_error(r, code));
                    known.push((code, said));
                }
                let said = known.iter().find(|(c, _)| *c == code);
                let hex = format!("{code:#X}");
                let why = match said.and_then(|(_, said)| said.clone()) {
                    Some(said) => format!("{said} ({hex})"),
                    None => crate::tr!("종료 코드 {hex}", "Exit code {hex}"),
                };
                (why, false)
            }
            Ok(code) => {
                let (shown, why) = ended(code, false);
                (why, shown.is_none())
            }
            Err(e) => (e, false),
        };
        hands.say(&crate::compare_view::sanitize(&why));
        let what = id_of(command).map_or(line, str::to_string);
        came.failed.push((what, why));
        if stop {
            (came.stopped, came.stopped_one) = (true, true);
            break;
        }
    }
    hands.say(&counts(came.done, came.failed.len(), all, came.stopped));
    launcher.wait_key();
    came
}

/// How many commands did what; those after a Ctrl-C were not started.
fn counts(done: usize, failed: usize, all: usize, stopped: bool) -> String {
    let mut text = crate::tr!("완료 {done}, 실패 {failed}", "{done} done, {failed} failed");
    if stopped {
        let left = all - done - failed;
        text.push_str(&crate::tr!(
            ", 중단하여 시작하지 않음 {left}",
            ", {left} not started (stopped)"
        ));
    }
    text
}

/// The terminal could not be handed over, or taken back.
fn no_terminal(started: bool, e: &std::io::Error) -> String {
    if started {
        crate::tr!(
            "터미널 복귀 실패 (명령은 실행됨): {e}",
            "Terminal restore failed (the commands were run): {e}"
        )
    } else {
        crate::tr!(
            "터미널 전환 실패, 명령은 실행하지 않음: {e}",
            "Could not switch the terminal, nothing was run: {e}"
        )
    }
}

/// The last key of the packages window: when it came, whether it started a
/// check, was text, and was taken as part of a paste.
#[derive(Debug, Clone, Copy)]
pub(super) struct LastKey {
    at: Instant,
    started: bool,
    text: bool,
    pasted: bool,
}

/// A line feed is Ctrl+J in raw mode.
fn line_break(key: &KeyEvent) -> bool {
    key.code == KeyCode::Enter
        || (key.code == KeyCode::Char('j') && key.modifiers == KeyModifiers::CONTROL)
}

/// A key that pasted text comes as: a character or a line break, no arrow and
/// no chord.
fn of_text(key: &KeyEvent) -> bool {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    line_break(key) || (plain && matches!(key.code, KeyCode::Char(_)))
}

/// How a command that did not succeed ended: the status to show at the wait
/// for a key (`None`: none worth showing), and what to say.
fn ended(code: i32, server: bool) -> (Option<i32>, String) {
    match code {
        // no status (a signal), or the shell's way to say Ctrl-C
        -1 | 130 => (None, t("중단됨", "Stopped").into()),
        255 if server => (
            Some(code),
            t(
                "종료 코드 255: 서버 연결이 끊겼을 수 있고 명령이 일부만 실행됐을 수 있음",
                "Exit code 255: the connection may be lost, and the command may have run in part",
            )
            .into(),
        ),
        _ => (
            Some(code),
            crate::tr!("종료 코드 {code}", "Exit code {code}"),
        ),
    }
}

/// The question's lines for a screen of `size`, and whether they are all of
/// it.
fn question(ask: &Ask, size: (u16, u16)) -> (Vec<String>, bool) {
    // the box, its margin, the buttons and the hint around the lines
    let width = usize::from(size.0).saturating_sub(8).min(72);
    let most = usize::from(size.1).saturating_sub(6);
    match lines(ask, width, most) {
        Some(lines) => (lines, true),
        None => {
            let small = if ask.steps.commands.len() > 2 {
                t(
                    "터미널이 너무 작음: 창을 키우거나 더 적게 고르세요",
                    "Terminal too small: make it bigger or choose fewer",
                )
            } else {
                t(
                    "터미널이 너무 작음: 창을 키우세요",
                    "Terminal too small: make it bigger",
                )
            };
            (vec![small.to_string()], false)
        }
    }
}
