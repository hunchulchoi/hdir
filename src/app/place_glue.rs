//! Going to a folder that is looked at on a worker first; the last place of the run before.

use super::*;

/// Checks of chosen folders (drives, and local folders for a remote panel)
/// that may be young (under `drive_slow_after`) at once; after that only the
/// latest choice waits. F11 pairs are counted apart, under the same limits.
pub(super) const PLACE_CHECKS: usize = 4;

/// Folder checks alive at once, the old ones that still hang included (a dead
/// mount never piles up threads).
pub(super) const PLACE_CHECKS_MAX: usize = 8;

/// Of those, the checks into one listed mount other than `/`: a dead one
/// leaves room for the others.
const PLACE_CHECKS_PER_MOUNT: usize = 2;

impl App {
    /// Forget a folder still being checked: something newer was chosen.
    pub(super) fn cancel_place(&mut self) {
        if self.place_wanted.take().is_some() {
            self.clear_wait_note();
        }
    }

    /// Take down the note of a folder choice that no longer waits.
    pub(super) fn clear_wait_note(&mut self) {
        if self.status.as_deref() == Some(place_wait_msg()) {
            self.status = None;
        }
        self.clear_cd_note();
    }

    /// The mount `dir` is in, by the mounts as last read (the disk is not
    /// asked). `None` for `/` and when they are not known.
    fn mount_of(&self, dir: &Path) -> Option<&Path> {
        (self.drives.iter().map(|d| d.root.as_path()))
            .filter(|root| *root != Path::new("/") && dir.starts_with(root))
            .max_by_key(|root| root.components().count())
    }

    /// Whether one more check, of `dirs`, may start beside those `alive`
    /// (when each started, and what it checks).
    pub(super) fn may_check<'a>(
        &self,
        alive: impl Iterator<Item = (Instant, &'a [PathBuf])> + Clone,
        dirs: &[PathBuf],
    ) -> bool {
        let full = |mount: &Path| {
            let held = alive
                .clone()
                .filter(|(_, theirs)| theirs.iter().any(|d| self.mount_of(d) == Some(mount)));
            held.count() >= PLACE_CHECKS_PER_MOUNT
        };
        if dirs.iter().filter_map(|d| self.mount_of(d)).any(full) {
            return false;
        }
        let now = (self.mono)();
        let (mut all, mut young) = (0, 0);
        for (at, _) in alive {
            all += 1;
            young += usize::from(now.saturating_duration_since(at) < self.drive_slow_after);
        }
        young < PLACE_CHECKS && all < PLACE_CHECKS_MAX
    }

    // ---- HDIR-215: go back to the last place ----

    /// Ask for the last place: which program this is, and whether a folder
    /// was given on the command line. [`App::configure`] decides, once it
    /// has read the `restore` setting. An `App` that never asks (tests)
    /// restores nothing and saves nothing.
    pub fn want_restore(&mut self, program: crate::restore::Program, arg_given: bool) {
        self.restore.run = Some(crate::restore::Run { program, arg_given });
    }

    /// Look for the folders of the `saved` place on workers; the window is up
    /// on the start folder meanwhile.
    pub(super) fn begin_restore(&mut self, saved: Option<crate::restore::Saved>) {
        let run = (self.restore.run).filter(|r| self.settings.restore.applies(r.program));
        let run = run.filter(|_| self.config_dir.is_some());
        if let Some(swept) = self.config_dir.clone().filter(|_| run.is_some()) {
            // nobody waits for it; a thread that cannot start leaves the files
            let _ = std::thread::Builder::new()
                .name("hdir-restore-sweep".into())
                .spawn(move || crate::restore::sweep_stale(&swept, std::time::SystemTime::now()));
        }
        // the place of the process before (a restart) goes first, whatever
        // the setting and the command line say
        let (saved, keep_start) = match (self.restore.handed.take(), run) {
            (Some(handed), _) => {
                // (the file fills in only what was not handed over)
                let filed = saved.filter(|_| run.is_some()).and_then(|s| s.window);
                self.restore.window = handed.window.or(self.restore.window).or(filed);
                (handed, false)
            }
            (None, Some(run)) => {
                let Some(saved) = saved else {
                    return;
                };
                // (a window that was made meanwhile is as it is)
                self.restore.window = self.restore.window.or(saved.window);
                (saved, run.keeps_start())
            }
            (None, None) => return,
        };
        let plan = crate::restore::plan(&saved, keep_start);
        if plan.places.iter().all(Option::is_none) {
            return;
        }
        self.active = plan.active;
        self.restore.from = [
            Some(self.panels[0].cwd.clone()),
            Some(self.panels[1].cwd.clone()),
        ];
        self.restore.pending = Some(crate::restore::Pending::start(
            &plan.places,
            Arc::clone(&self.place_check),
            (self.mono)(),
            self.restore.wait,
        ));
    }

    pub(super) fn tick_restore(&mut self) -> bool {
        // a panel that moved once has made its choice, even if it comes back
        for i in 0..2 {
            let cwd = &self.panels[i].cwd;
            if self.restore.from[i].as_ref().is_some_and(|f| f != cwd) {
                self.restore.from[i] = None;
            }
            if self.restore.held[i].as_ref().is_some_and(|h| h.cwd != *cwd) {
                self.restore.held[i] = None;
            }
        }
        // the folder must not change under a question or a command being
        // typed: the answer is taken when that is closed
        if self.dialog.is_some() || self.cmdline.is_some() || self.filter_input.is_some() {
            return false;
        }
        let Some(pending) = self.restore.pending.as_mut() else {
            return false;
        };
        let outcomes = pending.poll((self.mono)());
        if pending.is_done() {
            self.restore.pending = None;
        }
        let mut changed = false;
        for o in outcomes {
            changed |= self.apply_restore(o);
        }
        changed
    }

    /// One saved place has an answer: go there, unless the user got to the
    /// panel first.
    fn apply_restore(&mut self, o: crate::restore::Outcome) -> bool {
        use crate::restore::{Held, Kind};
        let i = o.panel;
        let p = &self.panels[i];
        let untouched = self.restore.from[i].as_ref() == Some(&p.cwd)
            // reading its own folder again is not a move
            && p.loading
                .as_ref()
                .is_none_or(|r| r.quiet || r.kind == LoadKind::Reload)
            && p.selected.is_empty()
            && matches!(p.location, Location::Local)
            && self.trash_views[i].is_none();
        if !untouched {
            return false;
        }
        let shown = ui::tilde_path(&o.wanted.dir);
        let note = match &o.kind {
            Kind::Exact => None,
            Kind::Parent(_) => Some(crate::tr!(
                "저장된 폴더가 없어 상위 폴더로 감: {shown}",
                "The saved folder is gone, went to the folder above: {shown}"
            )),
            Kind::Missing => Some(crate::tr!(
                "저장된 폴더를 찾을 수 없음: {shown}",
                "Saved folder not found: {shown}"
            )),
            Kind::TimedOut => Some(crate::tr!(
                "저장된 폴더가 응답하지 않아 현재 폴더에 머묾: {shown}",
                "The saved folder did not answer, staying here: {shown}"
            )),
        };
        let (dir, name) = match o.kind {
            Kind::Exact => (o.wanted.dir.clone(), o.wanted.name.clone()),
            // the name belongs to the folder that is gone
            Kind::Parent(ref d) => (d.clone(), None),
            Kind::Missing | Kind::TimedOut => {
                // not forgotten: the file keeps it while the panel stays
                self.restore.held[i] = Some(Held {
                    cwd: self.panels[i].cwd.clone(),
                    place: o.wanted,
                });
                if self.status.is_none() {
                    self.status = note;
                }
                return true;
            }
        };
        // not `go_local_dir`: that clears the status (a config warning)
        let id = self.next_id();
        let req = self.panels[i].begin_change_dir(id, dir, name, LoadKind::Enter);
        self.restore.landed[i] = Some(req.dir.clone());
        self.dispatch(i, req);
        if self.status.is_none() {
            self.status = note;
        }
        true
    }

    /// Whether panel `i`, done loading, shows the folder the program took it
    /// back to: not a visit of the user's. Leaving it once ends that.
    pub(super) fn restored_here(&mut self, i: usize) -> bool {
        let here = self.restore.landed[i].as_ref() == Some(&self.panels[i].cwd);
        if !here {
            self.restore.landed[i] = None;
        }
        here
    }

    /// The place to save at the end of the run: `None` when this program does
    /// not restore (the `restore` setting), or there is nowhere to save.
    pub fn place_to_save(&self) -> Option<(PathBuf, crate::restore::Saved)> {
        let run = self.restore.run?;
        if !self.settings.restore.applies(run.program) || self.place_unread() {
            return None;
        }
        let dir = self.config_dir.clone()?;
        Some((dir, self.place_now()))
    }

    /// Where the panels are, whatever the setting says: what
    /// [`App::place_to_save`] saves, and what a restart hands on.
    pub fn place_now(&self) -> crate::restore::Saved {
        use crate::restore::{Showing, keep_unreached, place_of};
        let mut panels = [None, None];
        for (i, slot) in panels.iter_mut().enumerate() {
            let p = &self.panels[i];
            let showing = match &p.location {
                Location::Remote(_) => Showing::Remote {
                    last_local: self.local_cwds[i].clone(),
                },
                Location::Archive(a) => Showing::Archive {
                    file: a.path.clone(),
                },
                Location::List(_) => Showing::List,
                _ if self.trash_views[i].is_some() => Showing::Trash,
                _ => Showing::Folder,
            };
            // a folder still being entered is where the user is going
            let (cwd, focus) = match (&showing, &p.loading) {
                (Showing::Folder, Some(req))
                    if !req.quiet && req.kind != LoadKind::Reload && req.location.is_none() =>
                {
                    (req.dir.as_path(), req.focus.as_deref())
                }
                _ => (p.cwd.as_path(), p.current().map(|e| e.os_name.as_os_str())),
            };
            let current = place_of(&showing, cwd, focus);
            *slot = keep_unreached(
                current,
                cwd,
                self.restore
                    .pending
                    .as_ref()
                    .and_then(|x| x.waiting_for(i))
                    .zip(self.restore.from[i].as_deref()),
                self.restore.held[i].as_ref(),
            );
        }
        crate::restore::Saved {
            active: self.active.min(1),
            panels,
            window: self.restore.window,
        }
    }

    /// Take the active panel to the local folder `dir`. A missing folder is
    /// reported and the panel stays where it is.
    pub(super) fn go_to_place(&mut self, dir: PathBuf) {
        self.go_to_place_on(self.active, dir, false);
    }

    /// The top folder of a drive, for panel `idx`. A drive may not answer:
    /// it is checked on a worker first, as `cd` looks its folder up, so that
    /// a dead one never takes the panel's loader.
    pub(super) fn go_to_drive(&mut self, idx: usize, root: PathBuf) {
        self.go_to_place_on(idx, root, true);
    }

    pub(super) fn go_to_place_on(&mut self, idx: usize, dir: PathBuf, check: bool) {
        self.cancel_pair();
        self.cancel_place();
        let remote = self.panels[idx].location.is_remote();
        if !remote && !check {
            // a local panel loads it on the loader and keeps its folder on error
            self.go_local_dir(idx, dir);
            return;
        }
        // leaving a server: check the folder first (on a worker: a stat can
        // hang on a dead mount), so a bad choice keeps the remote panel
        self.status = None;
        self.place_wanted = Some(PlaceChoice {
            panel: idx,
            remote,
            generation: self.connect_gen,
            from: (
                self.panels[idx].cwd.clone(),
                self.panels[idx].loading.as_ref().map(|l| l.dir.clone()),
            ),
            dir,
        });
        self.check_place();
        self.await_place();
        if self.place_waits() {
            self.status = Some(place_wait_msg().into());
        } else if self.place_wanted.is_some() {
            self.status = Some(goto_glue::cd_waiting_note().into());
        }
    }

    /// Whether the latest choice still waits for a free check.
    fn place_waits(&self) -> bool {
        (self.place_wanted.as_ref())
            .is_some_and(|w| !self.place_asked.iter().any(|(d, _)| *d == w.dir))
    }

    /// Start the choice that waits once the checks ahead of it grew old.
    pub(super) fn start_queued_place(&mut self) -> bool {
        if !self.place_waits() {
            return false;
        }
        self.check_place();
        if self.place_waits() {
            return false;
        }
        if self.status.as_deref() == Some(place_wait_msg()) {
            self.status = Some(goto_glue::cd_waiting_note().into());
        }
        true
    }

    /// Ask about the latest choice on a worker, unless that is already under
    /// way or too many are; the answer arrives in `tick_place`.
    fn check_place(&mut self) {
        if !self.place_waits() {
            return;
        }
        let Some(dir) = self.place_wanted.as_ref().map(|w| w.dir.clone()) else {
            return;
        };
        let asked = self.place_asked.iter();
        let asked = asked.map(|(d, at)| (*at, std::slice::from_ref(d)));
        if !self.may_check(asked, std::slice::from_ref(&dir)) {
            return;
        }
        let now = (self.mono)();
        let (tx, check) = (self.place_tx.clone(), Arc::clone(&self.place_check));
        let asked = dir.clone();
        let started = std::thread::Builder::new()
            .name("hdir-place".into())
            .spawn(move || {
                // a check that panics still answers (as a failure)
                let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&asked)))
                    .unwrap_or(false);
                let _ = tx.send((asked, ok));
            });
        match started {
            Ok(_) => self.place_asked.push((dir, now)),
            Err(e) => {
                self.place_wanted = None;
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
            }
        }
    }

    /// Apply finished folder checks from [`App::go_to_place`].
    /// [`App::await_pair`] for the folder just chosen on a server panel.
    fn await_place(&mut self) {
        if self.cd_wait.is_zero() {
            return;
        }
        let until = Instant::now() + self.cd_wait;
        while self.place_wanted.is_some() && !self.place_waits() {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(answer) = self.place_rx.recv_timeout(left) else {
                break;
            };
            self.apply_place_answer(answer);
        }
    }

    pub(super) fn tick_place(&mut self) -> bool {
        let mut changed = false;
        while let Ok(answer) = self.place_rx.try_recv() {
            changed |= self.apply_place_answer(answer);
        }
        changed
    }

    pub(super) fn apply_place_answer(&mut self, (dir, ok): (PathBuf, bool)) -> bool {
        let mut changed = false;
        self.place_asked.retain(|(d, _)| *d != dir);
        // a reconnect, a switch or another folder meanwhile: drop it
        let void = |w: &PlaceChoice| {
            let p = &self.panels[w.panel];
            let moved = p.cwd != w.from.0 && w.from.1.as_ref() != Some(&p.cwd);
            // chosen later than this one, and still being read
            let newer = (p.loading.as_ref())
                .is_some_and(|l| l.dir != p.cwd && w.from.1.as_ref() != Some(&l.dir));
            w.generation != self.connect_gen || p.location.is_remote() != w.remote || moved || newer
        };
        if self.place_wanted.as_ref().is_some_and(void) {
            self.place_wanted = None;
            self.clear_cd_note();
        }
        let chosen = self.place_wanted.take_if(|w| w.dir == dir);
        let before = self.status.clone();
        self.check_place();
        changed |= self.status != before;
        if !self.place_waits()
            && !self.pair_waits()
            && self.status.as_deref() == Some(place_wait_msg())
        {
            self.status = None;
            changed = true;
        }
        let Some(choice) = chosen else {
            return changed;
        };
        changed = true;
        self.clear_cd_note();
        if ok {
            self.go_local_dir(choice.panel, dir);
        } else {
            let shown = ui::tilde_path(&dir);
            self.status = Some(crate::tr!(
                "폴더를 열 수 없음: {shown}",
                "Cannot open the folder: {shown}"
            ));
        }
        changed
    }
}
