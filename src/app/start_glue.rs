//! The start of the app: taking in the config folder and `~/.ssh/config`,
//! which may be on a drive that does not answer (HDIR-290).

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};

use super::*;
use crate::start_files::{Files, Job, Part, Reads};

/// What the start waited for in vain. A file that has not been read is never
/// written: hdir would put its defaults over what the user has.
#[derive(Default)]
pub(super) struct Start {
    /// Where the late parts come from, as long as some are missing.
    pub(super) config: Option<Receiver<Part>>,
    pub(super) home: Option<Receiver<Part>>,
    /// Separate channel for startup `icons = "auto"` detection (reads terminal
    /// settings off the UI thread; never treated as "the config folder hangs").
    pub(super) icons: Option<Receiver<bool>>,
    /// Not read yet.
    pub(super) settings: bool,
    favorites: bool,
    aliases: bool,
    visits: bool,
    /// The settings or the last place were not there at the start: this run
    /// neither goes to that place nor saves another over it.
    no_place: bool,
    /// The `restore` of settings that came late: the run keeps the default.
    late_restore: Option<crate::restore::Mode>,
    /// There turned out to be no last place, too late.
    none_late: bool,
    /// There was no last place then: see [`crate::restore::save_unless_back`].
    place_absent: Option<std::time::SystemTime>,
    /// Changed by the user meanwhile.
    favorites_changed: bool,
    aliases_changed: bool,
    /// Folders visited meanwhile.
    visited: Vec<crate::frecency::Change>,
    /// The servers were read again since the start: what the start still
    /// sends of them is older.
    hosts_reread: bool,
    /// Reading began before the app was made, from this config folder.
    early: Option<(Option<PathBuf>, Reads)>,
}

/// The start's own note among the warnings: gone once the files came.
fn is_note(warning: &str) -> bool {
    warning.starts_with(not_answering())
}

fn no_servers() -> &'static str {
    crate::i18n::t(
        "~/.ssh/config이 응답하지 않음",
        "~/.ssh/config does not answer",
    )
}

pub(super) fn not_answering() -> &'static str {
    crate::i18n::t(
        "설정 폴더가 응답하지 않음",
        "The config folder does not answer",
    )
}

fn lists_missing() -> String {
    let note = crate::i18n::t(
        ": 즐겨찾기나 별칭, 기록을 아직 읽지 못함",
        ": favorites, aliases or the history not read yet",
    );
    format!("{}{note}", not_answering())
}

/// After [`not_answering`], when nothing reads any more.
fn never_saved() -> &'static str {
    crate::i18n::t(
        ": 읽지 못한 파일에는 저장하지 않음",
        ": nothing is saved to the files not read",
    )
}

impl App {
    fn read_job(&self, config_dir: Option<PathBuf>) -> Job {
        Job {
            config_dir,
            program: self.restore.run.map(|r| r.program),
            ssh_config: self.ssh_config_path.clone(),
            report: self.restore.report.clone(),
            lang: self.base_lang,
        }
    }

    /// Read `~/.ssh/config` again, on a worker.
    pub(super) fn reread_hosts(&self, done: impl Send + 'static) -> Option<Receiver<Part>> {
        // (the report of the last run is for the start only)
        let job = Job {
            report: None,
            ..self.read_job(None)
        };
        Reads::home_on_worker(job, done)
    }

    /// [`take_hosts`](Self::take_hosts) for a read that began after the
    /// start's: the start's late answer is not taken over it.
    pub(super) fn take_newer_hosts(
        &mut self,
        hosts: Vec<crate::servers::SshHost>,
        warnings: Vec<String>,
    ) {
        // (a file that could not be read replaced nothing)
        self.start.hosts_reread |= !hosts.is_empty() || warnings.is_empty();
        self.take_hosts(hosts, warnings);
    }

    /// The servers of the ssh config as read just now.
    pub(super) fn take_hosts(
        &mut self,
        hosts: Vec<crate::servers::SshHost>,
        warnings: Vec<String>,
    ) {
        self.settings
            .warnings
            .retain(|w| !w.starts_with(no_servers()));
        // a file that could not be read is not one without hosts
        if !hosts.is_empty() || warnings.is_empty() {
            self.ssh_hosts = hosts;
        }
        // each is said once, however often the file is read
        let new: Vec<String> = warnings
            .into_iter()
            .filter(|w| !self.settings.warnings.contains(w))
            .collect();
        self.late_warnings(new);
    }

    /// Files that are being read already, for [`Self::configure_within`].
    pub fn reads_began(&mut self, config_dir: Option<PathBuf>, reads: Reads) {
        self.start.early = Some((config_dir, reads));
    }

    #[cfg(test)]
    pub(crate) fn is_reading(&self) -> bool {
        self.start.early.is_some()
    }

    /// Load the config from `config_dir` however long it takes, and adopt it.
    /// `colorterm` is the `COLORTERM` value, injected so tests do not depend
    /// on the environment. Warnings from every source go to the status line
    /// (first one plus a count).
    pub fn configure(&mut self, config_dir: Option<PathBuf>, colorterm: Option<&str>) {
        let reads = Reads::here(&self.read_job(config_dir.clone()));
        self.configure_from_mode(config_dir, colorterm, reads, Duration::ZERO, true);
    }

    /// [`configure`](Self::configure) for the programs: a folder that does not
    /// answer within `wait` does not keep hdir from starting.
    pub fn configure_within(
        &mut self,
        config_dir: Option<PathBuf>,
        colorterm: Option<&str>,
        wait: Duration,
    ) {
        let early = self.start.early.take().filter(|(d, _)| *d == config_dir);
        let reads = match early {
            Some((_, reads)) => reads,
            None => Reads::on_workers(&self.read_job(config_dir.clone())),
        };
        self.configure_from(config_dir, colorterm, reads, wait);
    }

    fn configure_from(
        &mut self,
        config_dir: Option<PathBuf>,
        colorterm: Option<&str>,
        reads: Reads,
        wait: Duration,
    ) {
        self.configure_from_mode(config_dir, colorterm, reads, wait, false);
    }

    fn configure_from_mode(
        &mut self,
        config_dir: Option<PathBuf>,
        colorterm: Option<&str>,
        reads: Reads,
        wait: Duration,
        sync: bool,
    ) {
        self.config_dir = config_dir;
        self.env_truecolor = theme::supports_truecolor(colorterm);
        self.sync_truecolor();
        let until = Instant::now() + wait;
        let began = std::time::SystemTime::now();
        let mut files = Files::default();
        files.collect(&reads.config, until);
        files.collect(&reads.home, until);
        let place = files.place.as_ref();
        self.start = Start {
            settings: files.settings.is_none(),
            favorites: files.favorites.is_none(),
            aliases: files.aliases.is_none(),
            visits: files.visits.is_none(),
            no_place: files.settings.is_none() || place.is_none_or(|p| p.unread),
            place_absent: place.filter(|p| p.absent).map(|_| began),
            ..Start::default()
        };
        // (the parts come in order: without the last one, some are missing)
        self.start.config = self.start.visits.then_some(reads.config);
        self.start.home = files.report.is_none().then_some(reads.home);
        let settings = files.settings.take();
        self.settings = settings.map_or_else(|| config::load_settings(None), |s| *s);
        if self.start.settings {
            // on by default, but the user may have turned it off
            self.settings.dir_jump.zoxide = false;
        }
        self.sync_truecolor();
        self.apply_theme();
        self.apply_lang();
        self.resolve_start_icons(until, sync);
        self.apply_owner_lookup();
        if self.start.settings {
            let note = crate::i18n::t(": 기본 설정으로 시작", ": started with the defaults");
            let note = format!("{}{note}", not_answering());
            self.settings.warnings.insert(0, note);
        } else if self.start.config.is_some() {
            self.settings.warnings.insert(0, lists_missing());
        }
        // the panels were listed before the loader knew owners are wanted
        if self.loader.wants_owner() {
            self.reload_both();
        }
        if self.start.home.is_some() && files.hosts.is_none() && self.ssh_config_path.is_some() {
            let note = crate::i18n::t(": 서버 목록이 비어 있음", ": no servers listed");
            let note = format!("{}{note}", no_servers());
            self.settings.warnings.push(note);
        }
        if let Some((hosts, warnings)) = files.hosts.take() {
            self.ssh_hosts = hosts;
            self.settings.warnings.extend(warnings);
        }
        if let Some(loaded) = files.favorites.take() {
            self.fav_synced = loaded.list.clone();
            self.favorites = loaded.list;
            self.fav_absent.store(loaded.absent, Ordering::SeqCst);
            self.settings.warnings.extend(loaded.warnings);
        }
        if let Some(loaded) = files.aliases.take() {
            self.adopt_aliases(loaded);
        }
        if let Some(visits) = files.visits.take() {
            self.visits = visits;
        }
        self.begin_restore(files.place.take().and_then(|p| p.saved));
        if let Some(s) = config::warning_summary(&self.settings.warnings) {
            self.status = Some(s);
        }
        let unsaved = files.report.take().flatten();
        if let Some(e) = &unsaved {
            self.say_place_unsaved(e);
        }
        // a warning needs to be read: it wins over the start screen
        if self.splash_wanted
            && self.settings.splash
            && self.settings.warnings.is_empty()
            && unsaved.is_none()
        {
            self.show_splash(crate::splash::SHOW_FOR);
        }
    }

    /// Take the aliases of the file as they are.
    fn adopt_aliases(&mut self, loaded: crate::aliases::Loaded) {
        self.aliases = loaded.store;
        self.alias_backup.store(loaded.broken, Ordering::SeqCst);
        *self.alias_known.lock().unwrap_or_else(|e| e.into_inner()) = loaded.raw.clone();
        let regenerate = loaded.raw.is_some() && !loaded.broken && loaded.warnings.is_empty();
        self.settings.warnings.extend(loaded.warnings);
        if regenerate && self.alias_regen_at_start {
            self.queue_alias_regen();
        }
    }

    fn say_place_unsaved(&mut self, e: &str) {
        let note = crate::tr!(
            "마지막 위치를 저장하지 못했습니다: {e}",
            "The last place was not saved: {e}"
        );
        self.status = Some(match self.status.take() {
            Some(s) => format!("{note} · {s}"),
            None => note,
        });
    }

    /// Decide startup `icons_on`. For `Auto` without a front-end override,
    /// spawns one worker thread and waits only within what is left of `until`
    /// (unless `sync` is true for synchronous tests); a late answer arrives on
    /// `self.start.icons` without touching `self.start.config`.
    fn resolve_start_icons(&mut self, until: Instant, sync: bool) {
        self.start.icons = None;
        match self.settings.icons {
            crate::icons::IconMode::Nerd => self.icons_on = true,
            crate::icons::IconMode::None => self.icons_on = false,
            crate::icons::IconMode::Auto => {
                if let Some(on) = self.icons_auto {
                    self.icons_on = on;
                    return;
                }
                let resolve = self.icons_resolve;
                if sync {
                    self.icons_on = resolve(crate::icons::IconMode::Auto);
                    return;
                }
                let (tx, rx) = mpsc::channel();
                let spawned =
                    std::thread::Builder::new()
                        .name("hdir-icons".into())
                        .spawn(move || {
                            let _ = tx.send(resolve(crate::icons::IconMode::Auto));
                        });
                if spawned.is_err() {
                    self.icons_on = false;
                    return;
                }
                let rem = until.saturating_duration_since(Instant::now());
                match rx.recv_timeout(rem) {
                    Ok(on) => self.icons_on = on,
                    Err(RecvTimeoutError::Timeout) => {
                        self.icons_on = false;
                        self.start.icons = Some(rx);
                    }
                    Err(RecvTimeoutError::Disconnected) => self.icons_on = false,
                }
            }
        }
    }

    /// Take in what came late, but not under a window: a list open in it would
    /// change its rows.
    pub(super) fn tick_start_files(&mut self) -> bool {
        let waits =
            self.start.config.is_some() || self.start.home.is_some() || self.start.icons.is_some();
        waits && self.calm() && self.take_late_files()
    }

    /// `true` when something came.
    fn take_late_files(&mut self) -> bool {
        let mut parts = Vec::new();
        let reading = self.start.config.is_some();
        for source in [&mut self.start.config, &mut self.start.home] {
            while let Some(rx) = source {
                match rx.try_recv() {
                    Ok(part) => parts.push(part),
                    Err(TryRecvError::Empty) => break,
                    // all read; or the reader died, and what is missing
                    // stays missing
                    Err(TryRecvError::Disconnected) => *source = None,
                }
            }
        }
        let mut came = !parts.is_empty();
        for part in parts {
            self.take_late(part);
        }
        if let Some(rx) = &self.start.icons {
            match rx.try_recv() {
                Ok(on) => {
                    self.start.icons = None;
                    if self.settings.icons == crate::icons::IconMode::Auto
                        && self.icons_auto.is_none()
                    {
                        self.icons_on = on;
                        came = true;
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.start.icons = None,
            }
        }
        if reading && self.start.config.is_none() && self.config_hangs() {
            self.drop_notes();
            self.add_status(&format!("{}{}", not_answering(), never_saved()));
            came = true;
        }
        came
    }

    fn take_late(&mut self, part: Part) {
        match part {
            Part::Settings(s) => {
                self.start.settings = false;
                self.settings.unread = s.unread;
                self.start.late_restore = Some(s.restore);
                // what counts at once: whether folders may be recorded,
                // zoxide run, and the internet asked
                self.settings.dir_jump = s.dir_jump;
                self.settings.offline = s.offline;
                self.settle_offline();
                self.start_history();
                self.drop_notes();
                self.settings.warnings.retain(|w| !is_note(w));
                if self.config_hangs() {
                    self.settings.warnings.insert(0, lists_missing());
                }
                self.add_status(crate::i18n::t(
                    "설정 폴더를 읽음: 설정은 다음에 시작할 때 적용됨 (지금 적용: 메뉴의 설정 다시 읽기)",
                    "Config folder read: the settings apply at the next start (now: Reload config in the menu)",
                ));
                self.late_warnings(s.warnings);
            }
            // too late to go there
            Part::Place(found) => self.start.none_late = found.absent,
            Part::Favorites(loaded) => {
                self.start.favorites = false;
                self.fav_absent.store(loaded.absent, Ordering::SeqCst);
                self.late_warnings(loaded.warnings);
                let mine = std::mem::take(&mut self.favorites);
                self.fav_synced = loaded.list.clone();
                // what was renamed or moved while the file was on its way
                let mut list = loaded.list;
                let mut followed = false;
                for moves in &self.fav_moves {
                    followed |= list.retarget(moves);
                }
                let mut all = list.entries().to_vec();
                all.extend_from_slice(mine.entries());
                self.favorites = crate::places::Hotlist::from_entries(all);
                // a folder that is in both keeps the name given just now
                for e in mine.entries().iter().filter(|e| e.label().is_some()) {
                    if let Some(at) = self.favorites.position_of(e) {
                        self.favorites.set_label(at, e.label());
                    }
                }
                if std::mem::take(&mut self.start.favorites_changed) || followed {
                    self.save_favorites();
                }
                if std::mem::take(&mut self.fav_check_wanted) {
                    self.check_favorites();
                }
            }
            Part::Aliases(loaded) => {
                self.start.aliases = false;
                let mine = std::mem::take(&mut self.aliases);
                let warned = self.settings.warnings.len();
                self.adopt_aliases(loaded);
                let warnings = self.settings.warnings.split_off(warned);
                self.late_warnings(warnings);
                let mut used = Vec::new();
                for e in mine.entries() {
                    let same = |a: &crate::aliases::AliasEntry| a.name == e.name && a.cmd == e.cmd;
                    if !self.aliases.entries().iter().any(same)
                        && self.aliases.add(&e.name, &e.cmd).is_err()
                    {
                        used.push(format!("{} = {}", e.name, e.cmd));
                    }
                }
                if std::mem::take(&mut self.start.aliases_changed) {
                    self.save_aliases();
                }
                if !used.is_empty() {
                    let names = crate::search_view::clean(&used.join(", "));
                    self.add_status(&crate::tr!(
                        "파일에 이미 있는 이름이라 새 별칭을 넣지 않음: {names}",
                        "New aliases left out, the file has these names: {names}"
                    ));
                }
            }
            Part::Visits(mut db) => {
                self.start.visits = false;
                self.settings.warnings.retain(|w| !is_note(w));
                let changes = std::mem::take(&mut self.start.visited);
                if self.settings.dir_jump.history {
                    db.apply(&changes);
                    self.visits = db;
                    if !changes.is_empty() {
                        self.send_visit_changes(changes);
                    }
                }
            }
            Part::Hosts(hosts, warnings) => {
                if !self.start.hosts_reread {
                    self.take_hosts(hosts, warnings);
                }
            }
            Part::Report(report) => {
                if let Some(e) = report {
                    self.say_place_unsaved(&e);
                }
            }
        }
    }

    /// The settings came: without `history` nothing is kept of the visits
    /// that waited for them.
    pub(super) fn start_history(&mut self) {
        if !self.settings.dir_jump.history && self.start.visits {
            self.start.visited.clear();
            self.visits = Default::default();
        }
    }

    fn late_warnings(&mut self, warnings: Vec<String>) {
        if let Some(s) = config::warning_summary(&warnings) {
            self.add_status(&s);
        }
        self.settings.warnings.extend(warnings);
    }

    /// Take the notes of the start off the status; what else it says stays.
    fn drop_notes(&mut self) {
        self.status = self.status.take().and_then(|s| {
            let other: Vec<&str> = s
                .split(" · ")
                .filter(|p| !p.contains(not_answering()))
                .collect();
            (!other.is_empty()).then(|| other.join(" · "))
        });
    }

    fn add_status(&mut self, more: &str) {
        self.status = Some(match self.status.take() {
            Some(s) => format!("{s} · {more}"),
            None => more.to_string(),
        });
    }

    /// Whether the settings could not be read yet; then it says so, and what
    /// is `not_done` for it.
    pub(super) fn settings_unread(&mut self, not_done: &str) -> bool {
        if self.start.settings {
            self.status = Some(format!("{}: {not_done}", not_answering()));
        }
        self.start.settings
    }

    pub(super) fn start_settings_unread(&self) -> bool {
        self.start.settings
    }

    /// The settings were read again and count as a whole.
    pub(super) fn settings_reloaded(&mut self) {
        self.start.late_restore = None;
        self.read_setting_win();
    }

    /// Something of the config folder did not come (yet): it is not to be
    /// asked on the UI thread.
    pub(super) fn config_hangs(&self) -> bool {
        self.start.settings || self.start.favorites || self.start.aliases || self.start.visits
    }

    /// A start whose favorites have not come.
    #[cfg(test)]
    pub(super) fn leave_favorites_unread(&mut self) {
        self.start.favorites = true;
    }

    /// The settings are not known, nor what they allow.
    pub(super) fn starts_blind(&self) -> bool {
        self.start.settings
    }

    /// The last place was not read: another must not be saved over it.
    pub(super) fn place_unread(&self) -> bool {
        self.start.no_place
    }

    /// The user's settings want the last place saved, but the one there could
    /// not be read at the start and stays.
    pub fn place_kept(&self) -> bool {
        let mode = self.start.late_restore.unwrap_or(self.settings.restore);
        self.place_unread()
            && !self.start.none_late
            && !self.start.settings
            && self.restore.run.is_some_and(|r| mode.applies(r.program))
    }

    /// When this run found no last place.
    pub fn place_absent(&self) -> Option<std::time::SystemTime> {
        self.start.place_absent
    }

    /// The favorites changed: `true` when their file was not read yet, and
    /// they are saved once it is.
    pub(super) fn favorites_wait(&mut self) -> bool {
        let waits = self.start.favorites;
        if waits {
            self.start.favorites_changed = true;
            self.saved_later();
        }
        waits
    }

    /// The favorites file is still on its way.
    pub(super) fn favorites_unread(&self) -> bool {
        self.start.favorites
    }

    /// The same for the aliases.
    pub(super) fn aliases_wait(&mut self) -> bool {
        let waits = self.start.aliases;
        if waits {
            self.start.aliases_changed = true;
            self.saved_later();
        }
        waits
    }

    fn saved_later(&mut self) {
        let later = match self.start.config {
            Some(_) => crate::i18n::t(": 읽은 뒤에 저장", ": saved once it is read"),
            None => never_saved(),
        };
        let note = format!("{}{later}", not_answering());
        if !self.status.as_deref().is_some_and(|s| s.contains(&note)) {
            self.add_status(&note);
        }
    }

    /// Visits before their file came are kept for then;
    /// `true` when they may not be written yet.
    pub(super) fn visits_wait(&mut self, changes: &[crate::frecency::Change]) -> bool {
        let waits = self.start.visits;
        if waits {
            self.start.visited.extend_from_slice(changes);
            let over = self.start.visited.len().saturating_sub(VISIT_CARRY_MAX);
            self.start.visited.drain(..over);
        }
        waits
    }

    /// At the end of the run: wait until `by` for a file that has changes of
    /// this run waiting for it. `false` when it did not come.
    pub(super) fn wait_for_file(&mut self, by: Instant, waits: fn(&Start) -> bool) -> bool {
        while waits(&self.start) {
            if !self.take_late_files() {
                // (a reader that died sends nothing any more)
                if Instant::now() >= by || self.start.config.is_none() {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        true
    }
}

impl Start {
    pub(super) fn favorites_held(&self) -> bool {
        self.favorites && self.favorites_changed
    }

    pub(super) fn aliases_held(&self) -> bool {
        self.aliases && self.aliases_changed
    }

    pub(super) fn visits_held(&self) -> bool {
        self.visits && !self.visited.is_empty()
    }
}

#[cfg(test)]
#[path = "tests/start_tests.rs"]
mod tests;
