//! The new version check in the app (HDIR-268): when it runs, the notice and
//! the mark, the question and the commands. The check is [`crate::update`].

use super::news_glue::News;
use super::*;
use crate::changes::Release;
use crate::update::{
    CLAIM_SECS, Env, Installed, LATER_SECS, Notify, Plan, Quiet, RETRY_SECS, Report, Version, shown,
};
use std::sync::mpsc::TryRecvError;

/// Commands that install a newer version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateJob {
    version: Version,
    /// Asked for its version afterwards.
    program: PathBuf,
    commands: Vec<Vec<OsString>>,
}

/// The version there after the commands, and what keeps hdir from a restart.
type Installation = (Option<Version>, Option<&'static str>);

/// How hdir gets a newer version by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    Commands(UpdateJob),
    /// The zip, into the Downloads folder.
    Download(crate::portable::NewCopy),
}

/// What the window about a new version was made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVersion {
    version: Version,
    /// The first button, where it can be done from here.
    job: Option<Way>,
    pub(super) guard: Unasked,
}

impl NewVersion {
    pub(super) fn runs(&self) -> bool {
        self.job.is_some()
    }
}

/// The letters of the buttons about a new version.
pub(super) const LETTERS: &str = "uls";

/// When a window that comes by itself takes an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unasked {
    /// No key but Esc is an answer before this ([`App::mono_ms`]).
    ready: u64,
}

impl Unasked {
    pub(super) fn new(now: u64) -> Unasked {
        let ready = now.saturating_add(dialog::ALIAS_SETTLE_MS);
        Unasked { ready }
    }

    /// Whether `key` may answer. Nobody asked for this window, so what is
    /// being typed, pasted or held when it comes was meant for something
    /// else: it is passed over until the keys stop.
    pub(super) fn takes(&mut self, key: &KeyEvent, now: u64, burst: bool, letters: &str) -> bool {
        if key.code == KeyCode::Esc || key.kind == KeyEventKind::Release {
            return true;
        }
        let taken = !burst && key.kind == KeyEventKind::Press && now >= self.ready;
        let typed = matches!(key.code, KeyCode::Char(_)) && !Self::answers(key, letters);
        if !taken || typed {
            self.ready = self.ready.max(now.saturating_add(dialog::SETTLE_MS));
        }
        taken
    }

    /// A key that belongs to the panels: whoever pressed it is at work there,
    /// and the next one is no answer either.
    pub(super) fn was_for_the_panels(&mut self, now: u64) {
        let ready = now.saturating_add(dialog::ALIAS_SETTLE_MS);
        self.ready = self.ready.max(ready);
    }

    pub(super) fn answers(key: &KeyEvent, letters: &str) -> bool {
        match key.code {
            KeyCode::Enter => true,
            KeyCode::Char(c) => letters.contains(c.to_ascii_lowercase()),
            _ => false,
        }
    }
}

/// So long may the shared file keep the window waiting.
const CLAIM_WAIT: Duration = Duration::from_secs(5);

/// Which of the hdir that run tells of a new version: see [`claim`].
///
/// [`claim`]: crate::update::claim
enum Claim {
    No,
    /// A worker is at it, since when; a yes is good until (Unix seconds).
    Asked(Version, Instant, u64, mpsc::Receiver<Option<u64>>),
    Ours(Version, u64),
}

/// What there is to say about a newer version and how to get it.
struct Offer {
    lines: Vec<String>,
    /// Which of them are commands, or the folder.
    commands: std::ops::Range<usize>,
    job: Option<Way>,
}

/// So long without a key or the mouse, and the window about a new version
/// comes between nothing.
const IDLE: Duration = Duration::from_secs(2);

pub(super) struct Updates {
    pub(super) env: Arc<Env>,
    /// The check under way.
    rx: Option<mpsc::Receiver<Report>>,
    /// Unix seconds of the next check; `None`: now, `u64::MAX`: never.
    next_due: Option<u64>,
    /// A newer version and how this program was installed.
    known: Option<(Version, Installed)>,
    /// Where that version will be once installed.
    program: Option<PathBuf>,
    /// The version the status line has told about.
    noticed: Option<Version>,
    /// No window by itself about this version, and where that is kept.
    quiet: Option<Quiet>,
    quiet_file: Option<PathBuf>,
    claim: Claim,
    /// How long nothing has to be pressed before it.
    pub(super) idle_wait: Duration,
    /// The person asked for an update, after this many key presses.
    pub(super) asked: Option<u64>,
    /// The commands ran, or the zip is unpacked: this one waits for a restart.
    pub(super) installed: Option<go_on_glue::NewProgram>,
    /// The Downloads folder, where a newer version can be unpacked.
    downloads: Option<PathBuf>,
    /// What is new in the newer version.
    changes: Vec<Release>,
    /// The window after an update, and when this program began (Unix seconds).
    pub(super) news: News,
    pub(super) began: u64,
}

fn check_failed_msg() -> String {
    crate::i18n::t(
        "새 버전을 확인하지 못함",
        "Could not check for a new version",
    )
    .into()
}

#[cfg(test)]
impl Updates {
    /// What a check found in the shared file.
    pub(super) fn read_back(&mut self, until: u64) {
        let version = Version::parse("0.1.3").unwrap();
        self.quiet = Some(Quiet { version, until });
    }

    pub(super) fn not_quiet(&self) -> bool {
        self.quiet.is_none()
    }
}

impl App {
    /// Turn the check on for the real program; `new` leaves it
    /// off, so tests never ask a server.
    pub fn enable_update_check(&mut self) {
        // not before the settings say that it is wanted
        if !self.starts_blind() {
            self.enable_updates(Env::real());
            if let Some(env) = crate::space::Env::real() {
                self.enable_space_notice(env);
            }
        }
        self.enable_monitor_checks();
        // (it asks nothing while the settings are not known)
        self.enable_plugin_registry(crate::plugin::catalog::Source::real());
    }

    pub fn enable_updates(&mut self, env: Env) {
        let began = self.unix_now();
        self.update = Some(Box::new(Updates {
            env: Arc::new(env),
            rx: None,
            next_due: None,
            known: None,
            program: None,
            noticed: None,
            quiet: None,
            quiet_file: None,
            claim: Claim::No,
            idle_wait: IDLE,
            asked: None,
            installed: None,
            downloads: None,
            changes: Vec::new(),
            news: News::New,
            began,
        }));
    }

    /// Whether a check is under way.
    pub fn update_checking(&self) -> bool {
        self.update.as_ref().is_some_and(|u| u.rx.is_some())
    }

    /// Whether it is being asked if another hdir tells of the new version.
    #[cfg(test)]
    pub(super) fn update_claiming(&self) -> bool {
        (self.update.as_ref()).is_some_and(|u| matches!(u.claim, Claim::Asked(..)))
    }

    /// The worker of the claim does not come back while this is kept.
    #[cfg(test)]
    pub(super) fn hang_the_claim(&mut self) -> mpsc::Sender<Option<u64>> {
        let (tx, held) = mpsc::channel();
        match self.update.as_mut().map(|u| &mut u.claim) {
            Some(Claim::Asked(.., rx)) => *rx = held,
            _ => panic!("no claim is under way"),
        }
        tx
    }

    pub(super) fn unix_now(&self) -> u64 {
        u64::try_from(crate::clock::unix_secs((self.clock)())).unwrap_or(0)
    }

    /// `↑0.1.3` while a newer version is not installed yet, and that a restart
    /// is due once it is; in the offline mode that it is on.
    pub(super) fn update_mark(&self) -> Option<String> {
        if self.settings.offline {
            return Some(crate::i18n::t("오프라인", "offline").into());
        }
        let u = self.update.as_ref()?;
        if let Some(new) = &u.installed {
            let v = new.version;
            return Some(crate::tr!("재시작하면 {v}", "{v} after a restart"));
        }
        u.known.map(|(v, _)| format!("↑{v}"))
    }

    /// The offline mode as it is now: turned on, a check under way is killed
    /// and the question about an update goes.
    pub(super) fn settle_update(&mut self, offline: bool) {
        let Some(u) = self.update.as_mut() else {
            return;
        };
        if !offline {
            u.env.system.resume();
            return;
        }
        u.env.system.stop();
        if let Some(new) = &self.new_copy {
            new.reins.cancel.store(true, Ordering::Relaxed);
        }
        u.rx = None;
        u.asked = None;
        if matches!(
            &self.dialog,
            Some((_, PendingAction::Update(_) | PendingAction::NewVersion(_)))
        ) {
            self.dialog = None;
            self.status = self.why_no_update();
        }
    }

    /// Quitting: whatever the check runs is killed, not waited for.
    pub(super) fn stop_update_check(&mut self) {
        if let Some(u) = &self.update {
            u.env.system.stop();
        }
    }

    /// Start a worker; a check already under way is left to finish unheard.
    fn start_update_check(&mut self, force: bool) {
        let now = self.unix_now();
        let Some(u) = self.update.as_mut() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let env = Arc::clone(&u.env);
        let spawned = std::thread::Builder::new()
            .name("hdir-update".into())
            .spawn(move || {
                let _ = tx.send(crate::update::check(&env, now, force));
            });
        // without a thread the receiver reports it on the next tick
        drop(spawned);
        u.rx = Some(rx);
    }

    pub(super) fn tick_update(&mut self) -> bool {
        let now = self.unix_now();
        let offline = self.settings.offline;
        let auto = self.settings.update.check && !offline;
        let interval = self.settings.update.interval_hours.saturating_mul(3600);
        let Some(u) = self.update.as_mut() else {
            return false;
        };
        if offline {
            return false;
        }
        let mut changed = false;
        match u.rx.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(report)) => {
                u.rx = None;
                self.take_report(report, interval);
                changed = true;
            }
            Some(Err(TryRecvError::Disconnected)) => {
                u.rx = None;
                let asked = u.asked.take().is_some();
                u.next_due = Some(now.saturating_add(interval.min(RETRY_SECS)));
                if asked {
                    self.status = Some(check_failed_msg());
                    changed = true;
                }
            }
            Some(Err(TryRecvError::Empty)) => {}
            // further off than one interval: the clock went back
            None => {
                let due = u
                    .next_due
                    .is_none_or(|due| due != u64::MAX && (now >= due || due - now > interval));
                if auto && !u.env.off && due && self.running {
                    self.start_update_check(false);
                }
            }
        }
        changed | self.tell_update()
    }

    fn take_report(&mut self, report: Report, interval: u64) {
        let Some(u) = self.update.as_mut() else {
            return;
        };
        u.next_due = Some(if report.skipped {
            u64::MAX
        } else {
            let wait = if report.ok {
                interval
            } else {
                interval.min(RETRY_SECS)
            };
            report.checked.saturating_add(wait)
        });
        // (an answer given here since that file was read counts more)
        if let Some(q) = report.quiet
            && (u.quiet).is_none_or(|m| m.version != q.version || m.until < q.until)
        {
            u.quiet = Some(q);
        }
        u.quiet_file = report.quiet_file;
        if let Some((version, _)) = report.newer {
            // (kept when a later check cannot read them)
            if !report.changes.is_empty() || u.known.is_none_or(|(v, _)| v != version) {
                u.changes = report.changes;
            }
            u.known = report.newer;
            u.program = report.program;
            u.downloads = report.downloads;
        } else if report.ok && !report.skipped {
            u.known = None;
        }
        let by_hand = u.asked.is_some();
        if report.ok || by_hand {
            // (one asked for says itself that it failed)
            self.withdraw_offline_offer();
        } else {
            self.offer_offline_mode(report.offer_offline);
        }
        let Some(u) = self.update.as_mut() else {
            return;
        };
        let Some(keys) = u.asked.take() else {
            return;
        };
        let current = u.env.current;
        match report.newer {
            Some((v, how)) => {
                u.noticed = Some(v);
                if keys == self.keys_seen && self.calm() && self.leader.is_none() {
                    self.status = None;
                    self.ask_update(v, how);
                    self.guard_answer_of_check();
                } else {
                    self.status = Some(crate::tr!(
                        "새 버전 {v}: 업데이트를 다시 실행하세요 ({})",
                        "New version {v}: run Update again ({})",
                        self.update_way()
                    ));
                }
            }
            None if report.ok => {
                let free = keys == self.keys_seen && self.calm() && self.leader.is_none();
                if free && self.show_own_changes(current) {
                    return;
                }
                self.status = Some(crate::tr!(
                    "hdir {current}: 최신 버전",
                    "hdir {current} is up to date"
                ));
            }
            None => {
                self.status = Some(check_failed_msg());
            }
        }
    }

    /// A window that the answer of a check opened: nothing typed or pasted
    /// just before answers it.
    pub(super) fn guard_answer_of_check(&mut self) {
        let now = Instant::now();
        self.palette_ran_at = Some(now);
        self.palette_guard_until = Some(now + self.palette_settle);
    }

    /// Where the action is: the leader menu's way to it (`\ U`), or the palette.
    pub(super) fn update_way(&self) -> String {
        let leader = &self.settings.leader;
        leader
            .path_text(Context::Panel, Action::Update)
            .unwrap_or_else(|| crate::i18n::t("명령 팔레트", "palette").into())
    }

    fn tell_update(&mut self) -> bool {
        match self.settings.update.notify {
            Notify::Window => self.show_new_version(),
            Notify::Status => self.tell_on_status(),
        }
    }

    /// The window about a new version, by itself: not while something else is
    /// open, runs or is being typed, and not for a day after the last one, in
    /// whichever hdir that was.
    fn show_new_version(&mut self) -> bool {
        let now = self.unix_now();
        // first of all: nothing below may leave the answer lying there
        self.take_claim();
        let last = self.last_input.unwrap_or(self.mono_epoch);
        let idle = (self.mono)().saturating_duration_since(last);
        let wanted = self.settings.update.check;
        let Some(u) = (self.update.as_ref()).filter(|u| u.installed.is_none() && !u.env.off) else {
            return false;
        };
        let Some((version, how)) = u.known.filter(|(_, how)| wanted && *how != Installed::Dev)
        else {
            return false;
        };
        let ours = matches!(u.claim, Claim::Ours(v, until) if v == version && now < until);
        // (what the file says since may be only that it is ours)
        let quiet =
            (u.quiet).is_some_and(|q| q.holds(version, now) && !(ours && q.until != u64::MAX));
        if quiet || idle < u.idle_wait || !self.new_version_may_ask() {
            return false;
        }
        if !ours && !self.claim_new_version(version, now) {
            return false;
        }
        let Some(offer) = self.update_offer(version, how) else {
            return false;
        };
        if let Some(u) = self.update.as_mut() {
            u.claim = Claim::No;
        }
        self.hush(version, now.saturating_add(LATER_SECS));
        let t = crate::i18n::t;
        let changes = self.changes_to(version);
        let mut lines = offer.lines;
        if changes.is_empty() && !lines.iter().any(|l| l == crate::update::RELEASES_URL) {
            lines.push(crate::tr!(
                "바뀐 점: {}/tag/v{version}",
                "What is new: {}/tag/v{version}",
                crate::update::RELEASES_URL
            ));
        }
        let mut options = vec![
            t("나중에(l)", "Later").to_string(),
            t("이 버전 건너뛰기(s)", "Skip this version").to_string(),
        ];
        let runs = offer.job.is_some();
        if runs {
            options.insert(0, t("업데이트(u)", "Update").into());
        }
        // it comes by itself: an Enter meant for something else is "later"
        let title = t("새 버전", "New version");
        let dialog = Dialog::choice_with_default(title, lines, options, usize::from(runs))
            .cut_lines(vec![0])
            .exact_lines(offer.commands.collect())
            .with_list(changes);
        let new = NewVersion {
            version,
            job: offer.job,
            guard: Unasked::new(self.mono_ms()),
        };
        self.dialog = Some((dialog, PendingAction::NewVersion(new)));
        true
    }

    /// Asks whether this hdir is the one to tell of `version`: a worker looks
    /// into the file that all of this installation share. `true`: there is
    /// none, nobody has to be asked.
    fn claim_new_version(&mut self, version: Version, now: u64) -> bool {
        let mono = (self.mono)();
        let Some(u) = self.update.as_mut() else {
            return false;
        };
        let Some(file) = u.quiet_file.clone() else {
            return true;
        };
        if matches!(u.claim, Claim::Asked(v, ..) if v == version) {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        // without a thread the receiver says so on the next tick
        drop(
            std::thread::Builder::new()
                .name("hdir-update-claim".into())
                .spawn(move || tx.send(crate::update::claim(&file, version, now))),
        );
        let good = now.saturating_add(CLAIM_SECS);
        u.claim = Claim::Asked(version, mono, good, rx);
        false
    }

    /// What the worker of [`App::claim_new_version`] found, once it is there.
    fn take_claim(&mut self) {
        let mono = (self.mono)();
        let Some(u) = self.update.as_mut() else {
            return;
        };
        let Claim::Asked(version, since, good, rx) = &u.claim else {
            return;
        };
        let said = match rx.try_recv() {
            Ok(said) => said,
            // (a folder that does not answer: told without it)
            Err(TryRecvError::Empty) if mono.saturating_duration_since(*since) < CLAIM_WAIT => {
                return;
            }
            Err(_) => None,
        };
        let (version, good) = (*version, *good);
        u.claim = match said {
            Some(until) => {
                u.quiet = Some(Quiet { version, until });
                Claim::No
            }
            None => Claim::Ours(version, good),
        };
    }

    /// Nothing else is open, runs or has a key or the mouse.
    pub(super) fn new_version_may_ask(&self) -> bool {
        self.running
            && self.splash.is_none()
            && self.calm()
            && self.leader.is_none()
            && self.tool_lead.is_none()
            && self.hangul_notice.is_none()
            && self.fail_box.is_empty()
            && !self.has_pending_run()
            // (a question inside its window)
            && !(self.packages.as_ref()).is_some_and(PackagesPane::asks_to_send)
            && !self.jobs_run()
    }

    pub(super) fn answer_new_version(&mut self, new: NewVersion, answer: &DialogResult) {
        let NewVersion { version, job, .. } = new;
        // the first button is there only with a job
        let button = match (answer, &job) {
            (DialogResult::Chosen(i), Some(_)) => *i,
            (DialogResult::Chosen(i), None) => i + 1,
            _ => 1,
        };
        let way = self.update_way();
        match (button, job) {
            (0, Some(job)) => {
                self.start_update(job);
            }
            (2, _) => {
                self.hush(version, u64::MAX);
                self.status = Some(crate::tr!(
                    "버전 {version}: 다시 알리지 않음 ({way}: 업데이트)",
                    "Version {version} will not be mentioned again ({way}: update)"
                ));
            }
            _ => {
                self.hush(version, self.unix_now().saturating_add(LATER_SECS));
                self.status = Some(crate::tr!(
                    "내일 다시 알림 ({way}: 지금 업데이트)",
                    "You will be reminded tomorrow ({way}: update now)"
                ));
            }
        }
    }

    /// The person said yes to it.
    pub(super) fn start_update(&mut self, way: Way) {
        if self.jobs_run() {
            return self.refuse_update();
        }
        match way {
            Way::Commands(job) => self.pending_update = Some(job),
            Way::Download(copy) => self.start_new_copy(copy),
        }
    }

    /// No window by itself about `version` before `until`, here and in the
    /// other hdir of this installation.
    fn hush(&mut self, version: Version, until: u64) {
        let Some(u) = self.update.as_mut() else {
            return;
        };
        let quiet = Quiet { version, until };
        u.quiet = Some(quiet);
        if let Some(file) = u.quiet_file.clone() {
            drop(
                std::thread::Builder::new()
                    .name("hdir-update-quiet".into())
                    .spawn(move || crate::update::keep_quiet(&file, quiet)),
            );
        }
    }

    /// The status line, once per version, when nothing else is on it.
    fn tell_on_status(&mut self) -> bool {
        let Some((v, how)) = self
            .update
            .as_ref()
            .filter(|u| u.installed.is_none())
            .and_then(|u| u.known.filter(|(v, _)| u.noticed != Some(*v)))
        else {
            return false;
        };
        if self.status.is_some() || self.splash.is_some() || self.leader.is_some() || !self.calm() {
            return false;
        }
        let by_hand = (self.update.as_ref())
            .is_none_or(|u| u.env.plan(how, v, u.downloads.as_deref()) == Plan::Page);
        self.status = Some(if by_hand {
            crate::tr!(
                "새 버전 {v}: {}",
                "New version {v}: {}",
                crate::update::RELEASES_URL
            )
        } else {
            crate::tr!(
                "새 버전 {v} ({}: 업데이트)",
                "New version {v} ({}: update)",
                self.update_way()
            )
        });
        if let Some(u) = self.update.as_mut() {
            u.noticed = Some(v);
        }
        true
    }

    /// The `Update` action.
    /// Why an update cannot be asked for in this run.
    pub(super) fn why_no_update(&self) -> Option<String> {
        // (what is left is the restart)
        if self.update.as_ref().is_some_and(|u| u.installed.is_some()) {
            return None;
        }
        if self.settings.offline {
            return Some(config::offline_msg(crate::i18n::t(
                "새 버전을 확인하지 않음",
                "new versions are not looked for",
            )));
        }
        self.update.is_none().then(|| {
            crate::i18n::t(
                "이 실행에서는 업데이트를 쓸 수 없음",
                "Update is not available in this run",
            )
            .into()
        })
    }

    /// `message`, and the key that restarts where there is one.
    pub(super) fn with_restart_key(&self, message: String) -> String {
        let keys =
            self.settings
                .leader
                .label_for(&self.settings.keymap, Context::Panel, Action::Restart);
        crate::leader::with_keys(&message, keys)
    }

    pub(super) fn open_update(&mut self) {
        if self.new_program().is_some() {
            return self.go_on_now();
        }
        if self.settings.offline {
            self.status = self.why_no_update();
            return;
        }
        let keys = self.keys_seen;
        let Some(u) = self.update.as_mut() else {
            return;
        };
        // a job is no reason to refuse here: a check, or commands that are
        // only shown, replace nothing (`ask_update` looks)
        match u.known {
            Some((v, how)) => self.ask_update(v, how),
            None => {
                u.asked = Some(keys);
                self.start_update_check(true);
                self.status =
                    Some(crate::i18n::t("새 버전 확인 중…", "Checking for a new version…").into());
            }
        }
    }

    fn ask_update(&mut self, version: Version, how: Installed) {
        let Some(offer) = self.update_offer(version, how) else {
            return;
        };
        // these replace the program (the answer of a check comes here too)
        if offer.job.is_some() && self.jobs_run() {
            return self.refuse_update();
        }
        // asked for, so not told by itself soon after
        let quiet = self.update.as_ref().and_then(|u| u.quiet);
        if quiet.is_none_or(|q| q.version != version || q.until != u64::MAX) {
            self.hush(version, self.unix_now().saturating_add(LATER_SECS));
        }
        let t = crate::i18n::t;
        let title = t("업데이트", "Update hdir");
        let changes = self.changes_to(version);
        // with a list the first button is the yes that Enter was without one
        let (options, chosen) = match &offer.job {
            Some(Way::Download(_)) => (vec![t("받기(y)", "Yes"), t("취소(n)", "No")], 1),
            _ if changes.is_empty() => {
                let commands = Dialog::confirm(title, offer.lines).wrapped();
                let action = offer
                    .job
                    .map_or(PendingAction::Notice, PendingAction::Update);
                self.dialog = Some((commands, action));
                return;
            }
            Some(Way::Commands(_)) => (vec![t("업데이트(y)", "Yes"), t("취소(n)", "No")], 0),
            None => (vec![t("닫기(c)", "Close")], 0),
        };
        let options = options.into_iter().map(String::from).collect();
        let mut ask = Dialog::choice_with_default(title, offer.lines, options, chosen)
            .exact_lines(offer.commands.collect());
        if !changes.is_empty() {
            ask = ask.cut_lines(vec![0]).with_list(changes);
        }
        let action = offer
            .job
            .map_or(PendingAction::Notice, PendingAction::Update);
        self.dialog = Some((ask, action));
    }

    /// What is new from the running version up to `version`.
    fn changes_to(&self, version: Version) -> Vec<String> {
        self.update.as_ref().map_or_else(Vec::new, |u| {
            crate::changes::lines(&u.changes, Some(u.env.current), version)
        })
    }

    fn update_offer(&self, version: Version, how: Installed) -> Option<Offer> {
        let u = self.update.as_ref()?;
        let (current, windows) = (u.env.current, u.env.windows);
        let mut lines = vec![crate::tr!(
            "새 버전 {version} (지금 {current})",
            "New version {version} (now {current})"
        )];
        let commands = match u.env.plan(how, version, u.downloads.as_deref()) {
            Plan::Run(commands) => commands,
            Plan::AfterQuit(commands) => {
                // Windows does not replace a program that runs, and these
                // commands replace both
                let both = matches!(how, Installed::Winget | Installed::Cargo { gui: true });
                let text = if windows && both {
                    crate::i18n::t(
                        "여기서는 실행할 수 없음. hdir와 hdir-gui를 모두 닫은 뒤 실행하세요:",
                        "It cannot run from here. Close every hdir and hdir-gui, then run:",
                    )
                } else {
                    crate::i18n::t(
                        "여기서는 실행할 수 없음. hdir를 끝낸 뒤 실행하세요:",
                        "It cannot run from here. Quit hdir, then run:",
                    )
                };
                lines.push(text.into());
                let first = lines.len();
                lines.extend(commands.iter().map(|c| shown(c)));
                return Some(Offer {
                    commands: first..lines.len(),
                    lines,
                    job: None,
                });
            }
            Plan::Recopy => {
                lines.extend(crate::update::recopy_lines());
                return Some(Offer {
                    commands: 0..0,
                    lines,
                    job: None,
                });
            }
            Plan::Download(copy) => {
                lines.push(
                    crate::i18n::t(
                        "zip을 받아 sha256을 확인하고 이 폴더에 풉니다 (지금 쓰는 폴더는 그대로 둠):",
                        "The zip is fetched, its sha256 compared, and it is unpacked into this folder (the one in use stays):",
                    )
                    .into(),
                );
                let first = lines.len();
                lines.push(crate::platform::shown(&copy.folder()).to_string());
                return Some(Offer {
                    commands: first..lines.len(),
                    lines,
                    job: Some(Way::Download(copy)),
                });
            }
            Plan::Page => {
                let no_folder = how == Installed::Other && u.env.downloads.is_some();
                let text = if no_folder {
                    crate::i18n::t(
                        "다운로드 폴더를 찾을 수 없음. 여기서 받으세요:",
                        "There is no Downloads folder. Get it from:",
                    )
                } else {
                    crate::i18n::t(
                        "설치 방법을 알 수 없음. 여기서 받으세요:",
                        "Unknown installation. Get it from:",
                    )
                };
                lines.push(text.into());
                lines.push(crate::update::RELEASES_URL.into());
                return Some(Offer {
                    commands: 0..0,
                    lines,
                    job: None,
                });
            }
        };
        lines.push(
            crate::i18n::t(
                "다음 명령으로 업데이트할까요?",
                "Update with these commands?",
            )
            .into(),
        );
        let first = lines.len();
        lines.extend(commands.iter().map(|c| shown(c)));
        Some(Offer {
            commands: first..lines.len(),
            lines,
            job: Some(Way::Commands(UpdateJob {
                version,
                // without a path there is nothing to check the result with:
                // the installation is unknown then, and has no commands anyway
                program: u.program.clone()?,
                commands,
            })),
        })
    }

    /// The confirmed commands on the terminal, one after the other; the
    /// first that fails ends it. Their output stays until a key, unless hdir
    /// comes back at once as the new version.
    ///
    /// A package manager that does not have the new version yet (a stale
    /// index or cache) also ends well, so the installed program is asked for
    /// its version: here, while the terminal is still the commands' own, and
    /// within [`crate::update::System::output`]'s deadline.
    pub(super) fn update_work(&mut self) -> Option<Work> {
        if self.pending_update.is_some() && self.settings.offline {
            self.pending_update = None;
            self.status = self.why_no_update();
            return None;
        }
        // a job may have started since the question was answered
        if self.pending_update.is_some() && self.jobs_run() {
            self.pending_update = None;
            self.refuse_update();
            return None;
        }
        let (job, u) = (self.pending_update.take()?, self.update.as_ref()?);
        // not the panel's folder: a `.` in PATH or a rust-toolchain file
        // there must not choose what runs
        let home = u.env.home.clone();
        let system = Arc::clone(&u.env.system);
        let stay = self.restart_loses();
        let work = Work::new(
            job,
            move |job, hands| {
                let launcher = &hands.launcher;
                for argv in &job.commands {
                    hands.say(&format!("$ {}", shown(argv)));
                    match launcher.run_shell(argv, &home) {
                        Ok(0) => {}
                        Ok(code) => {
                            launcher.wait_key_after(code);
                            return Err(crate::tr!("종료 코드 {code}", "Exit code {code}"));
                        }
                        Err(e) => {
                            launcher.say(&e);
                            launcher.wait_key();
                            return Err(e);
                        }
                    }
                }
                let ask = [job.program.clone().into_os_string(), "--version".into()];
                let installed = system
                    .output(&ask, 200)
                    .and_then(|out| crate::update::printed_version(&out));
                let stay = stay.or_else(|| {
                    let gone = !crate::restart::executable(&job.program);
                    gone.then(|| {
                        crate::i18n::t(
                            "새 프로그램을 찾을 수 없어",
                            "the new program was not found",
                        )
                    })
                });
                if stay.is_some() || installed.is_none_or(|v| v < job.version) {
                    launcher.wait_key();
                }
                Ok((installed, stay))
            },
            |app, job, came, left| app.updated(&job, left.map(|()| or_not_run(came))),
        );
        let title = crate::i18n::t("hdir 업데이트", "Update of hdir");
        Some(work.titled(title.into()).alone())
    }

    /// The commands of the update are done; they give the version there now,
    /// and what keeps hdir from going on with it at once.
    fn updated(&mut self, job: &UpdateJob, outcome: std::io::Result<Result<Installation, String>>) {
        self.status = Some(match outcome {
            Ok(Ok((installed, stay))) => match installed {
                Some(v) if v >= job.version => {
                    let path = job.program.clone();
                    let new = go_on_glue::NewProgram {
                        version: v,
                        path,
                        folder: None,
                    };
                    return self.go_on_with(new, stay);
                }
                Some(_) => crate::tr!(
                    "패키지 관리자에 아직 새 버전이 없음: 나중에 다시 시도하세요",
                    "The package manager does not have the new version yet: try again later"
                ),
                None => {
                    let name = job.program.file_stem().unwrap_or_default();
                    let name = crate::search_view::clean(&name.to_string_lossy());
                    crate::tr!(
                        "설치된 버전을 확인하지 못함: {name} --version으로 확인하세요",
                        "Could not check the installed version: see {name} --version"
                    )
                }
            },
            Ok(Err(e)) => crate::tr!("업데이트 실패: {e}", "Update failed: {e}"),
            Err(e) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
        });
    }
}
