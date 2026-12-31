//! The cleanup view in the app (HDIR-255): opening it, what its keys ask
//! for, and the delete. Every item is checked again on the worker right
//! before it goes to the trash, never anywhere else; the job and its undo
//! record are those of F8.

use std::sync::atomic::AtomicUsize;

use super::*;
use crate::cleanup::{Candidate, Options, Rechecker, Scan, Stale};
use crate::cleanup_view::{CleanupView, Deleting, Outcome};
use crate::i18n::t;

/// Answers with the folder to clean up. It is asked on a worker.
pub type Folder = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// The system's Downloads folder, except in a test build, where nothing may
/// look at the real one.
pub(super) fn default_downloads() -> Folder {
    if cfg!(test) {
        Arc::new(|| None)
    } else {
        Arc::new(crate::cleanup::downloads_dir)
    }
}

/// Why a selected item was not touched.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Left {
    Stale(Stale),
    /// Its name cannot be handed to the trash, or an earlier job on it did
    /// not finish.
    Refused(String),
}

impl Left {
    fn text(&self) -> String {
        match self {
            Left::Refused(why) => why.clone(),
            Left::Stale(stale) => stale.text().to_string(),
        }
    }
}

/// What the worker did.
struct Moved {
    moved: Vec<PathBuf>,
    left: Vec<Left>,
    failed: Vec<String>,
    /// Those refused because there is no trash.
    no_bin: Vec<PathBuf>,
    /// What to add when the Finder was cut off.
    box_note: String,
    /// Of the moved ones, those without an undo record.
    lost: usize,
}

/// A delete waiting to run or running. Dropped without running, its sender
/// goes with it, and the app is told so.
pub(super) struct CleanupJob {
    items: Vec<Candidate>,
    pub(super) watch: Arc<trash::Watch>,
    done: Arc<AtomicUsize>,
    tx: mpsc::Sender<Moved>,
}

impl CleanupJob {
    /// On the worker: check each item and trash it, one at a time.
    pub(super) fn run(
        self,
        trash: &dyn TrashBackend,
        blockers: &tasks::Blockers,
        look: Option<&journal_glue::Trashed>,
    ) -> trash::TrackedDelete {
        let paths: Vec<PathBuf> = self.items.iter().map(|c| c.path.clone()).collect();
        // links and `..` are resolved here, off the UI thread
        let stopped: HashMap<PathBuf, String> = blockers.stops(&paths).into_iter().collect();
        let mut left = Vec::new();
        let mut blocked = Vec::new();
        let mut checker = Rechecker::default();
        let mut done = trash::delete_tracked_by(trash, || {
            let (mut results, mut load) = (Vec::new(), Default::default());
            for c in &self.items {
                if let Some(why) = stopped.get(&c.path) {
                    blocked.push((c.path.clone(), Err(why.clone())));
                    left.push(Left::Refused(why.clone()));
                    self.done.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let refused = crate::platform::plain_only(&c.path).err();
                // asked right before this one goes, not all up front
                let why = match refused {
                    Some(why) => Some(Left::Refused(why)),
                    None => checker
                        .recheck(c, &self.watch.cancel)
                        .err()
                        .map(Left::Stale),
                };
                match why {
                    Some(why) => left.push(why),
                    None => {
                        let one = std::slice::from_ref(&c.path);
                        if let Some(look) = look {
                            journal_glue::look_before_trash(look, one);
                        }
                        results.extend(trash.delete_watched(one, &mut load, &self.watch))
                    }
                }
                self.done.fetch_add(1, Ordering::Relaxed);
            }
            results
        });
        let no_bin = crate::recycle::no_trash_items(&done.results);
        let mut moved = Vec::new();
        let mut failed = Vec::new();
        for (path, result) in &done.results {
            match result {
                Ok(()) => moved.push(path.clone()),
                Err(why) => failed.push(why.clone()),
            }
        }
        let _ = self.tx.send(Moved {
            moved,
            left,
            failed,
            no_bin,
            box_note: self.watch.box_note(),
            lost: done.lost,
        });
        // the view counts these as left alone; for the queue they failed, so
        // the job is a problem and the next question names what blocked it
        done.results.append(&mut blocked);
        done
    }
}

/// The app's end of a [`CleanupJob`].
pub(super) struct CleanupDelete {
    rx: Receiver<Moved>,
    watch: Arc<trash::Watch>,
    done: Arc<AtomicUsize>,
    total: usize,
    id: JobId,
    drawn: usize,
}

impl CleanupDelete {
    pub(super) fn cancel(&self) {
        self.watch.cancel();
    }

    /// Its job in the line.
    pub(super) fn id(&self) -> JobId {
        self.id
    }

    pub(super) fn cancelling(&self) -> bool {
        self.watch.cancelled()
    }
}

/// "moved, left alone and why, failed". `undo`: Ctrl+Z puts the items back;
/// else (macOS) it only opens the system's trash.
fn summary(m: &Moved, undo: bool) -> String {
    let n = m.moved.len();
    let mut parts = vec![crate::tr!(
        "휴지통으로 {n}개 이동",
        "{n} moved to the trash"
    )];
    if !m.left.is_empty() {
        let mut why: Vec<(String, usize)> = Vec::new();
        for l in &m.left {
            let text = l.text();
            match why.iter_mut().find(|(t, _)| *t == text) {
                Some((_, n)) => *n += 1,
                None => why.push((text, 1)),
            }
        }
        let why: Vec<String> = why.iter().map(|(t, n)| format!("{t} {n}")).collect();
        let n = m.left.len();
        parts.push(crate::tr!(
            "{n}개 남김 ({})",
            "{n} left alone ({})",
            why.join(", ")
        ));
    }
    if let Some(first) = m.failed.first() {
        let n = m.failed.len();
        let note = &m.box_note;
        parts.push(crate::tr!(
            "실패 {n}개: {first}{note}",
            "{n} failed: {first}{note}"
        ));
    }
    if n > 0 {
        let lost = m.lost;
        let how = if !undo {
            t(
                "복원은 Finder 휴지통의 '되돌려 놓기'",
                "restore with 'Put Back' in the Finder trash",
            )
            .to_string()
        } else if lost == 0 {
            t("Ctrl+Z 되돌리기", "Ctrl+Z undoes").to_string()
        } else if lost >= n {
            t(
                "되돌리기 정보 없음: 휴지통 보기에서 복원",
                "no undo info: restore from the trash view",
            )
            .to_string()
        } else {
            let back = n - lost;
            crate::tr!(
                "Ctrl+Z로는 {back}개만 되돌림, {lost}개는 되돌리기 정보 없음",
                "Ctrl+Z brings back only {back}, no undo info for {lost}"
            )
        };
        parts.push(how);
    }
    parts.join(" · ")
}

/// What the scan showed of an item, as a panel's listing would.
fn cleanup_listed(c: &Candidate) -> Listed {
    let (kind, modified) = if c.is_dir() {
        // (a folder's time here is that of the newest thing in it)
        (PermKind::Dir, None)
    } else {
        (PermKind::File, c.modified)
    };
    Listed {
        kind,
        size: c.size.unwrap_or(0),
        modified,
    }
}

impl App {
    /// A cleanup delete waits or runs.
    pub fn cleanup_deleting(&self) -> bool {
        self.cleanup_delete.is_some()
    }

    fn cleanup_scan(&self, folder: Folder) -> Scan {
        Scan::spawn_in(move || folder(), (self.clock)(), Options::default())
    }

    pub(super) fn open_cleanup_downloads(&mut self) {
        self.open_cleanup(Arc::clone(&self.downloads_dir));
    }

    /// The active panel's own folder; only a local one.
    pub(super) fn open_cleanup_folder(&mut self) {
        let panel = self.active_panel();
        let cwd = panel.cwd.clone();
        self.open_cleanup(Arc::new(move || Some(cwd.clone())));
    }

    fn open_cleanup(&mut self, folder: Folder) {
        self.status = None;
        self.cleanup_folder = Some(Arc::clone(&folder));
        self.cleanup = Some(CleanupView::new(self.cleanup_scan(folder)));
    }

    fn close_cleanup(&mut self) {
        // dropping the view cancels its scan
        self.cleanup = None;
        self.cleanup_rescan = false;
    }

    /// Close the view; a move to the trash that runs goes on, and the status
    /// line says so.
    fn leave_cleanup(&mut self) {
        self.close_cleanup();
        if self.cleanup_delete.is_some() {
            let keys = self.jobs_keys();
            self.status = Some(crate::tr!(
                "휴지통 이동은 계속됨 · 취소는 작업 창·목록({keys})에서 x·Del",
                "Still moving to the trash · x/Del in the job window or list ({keys}) cancels"
            ));
        }
    }

    pub(super) fn handle_cleanup_key(&mut self, key: KeyEvent) {
        if self.settings.keymap.lookup(Context::Panel, &key).is_none()
            && self.open_leader(&key, Context::Cleanup)
        {
            return;
        }
        let Some(view) = self.cleanup.as_mut() else {
            return;
        };
        let out = view.key(key, &self.settings.keymap);
        self.cleanup_outcome(out);
    }

    /// An entry of the view's leader menu.
    pub(super) fn cleanup_action(&mut self, action: Action) {
        let Some(view) = self.cleanup.as_mut() else {
            return;
        };
        let out = view.act(action);
        self.cleanup_outcome(out);
    }

    fn cleanup_outcome(&mut self, out: Outcome) {
        match out {
            Outcome::None => {}
            Outcome::Escape => {
                if !self.cleanup.as_mut().is_some_and(CleanupView::stop_rescan) {
                    self.leave_cleanup();
                }
            }
            Outcome::Close => self.leave_cleanup(),
            Outcome::Jump(path) => {
                self.close_cleanup();
                self.go_to_found(&path);
            }
            Outcome::Delete(items) => self.ask_cleanup_delete(items),
            Outcome::DeletePermanent(items) => self.ask_cleanup_purge(items),
            Outcome::Notice(msg) => self.status = Some(msg),
            Outcome::Undo => {
                self.undo();
                self.cleanup_rescan = self.task.is_some();
            }
            Outcome::Help => self.open_help(),
        }
    }

    fn why_no_cleanup_delete(&self) -> Option<String> {
        (self.busy() || self.cleanup_delete.is_some()).then(super::why_not_glue::busy_now)
    }

    /// Why a command of the view does nothing now.
    pub(super) fn why_not_cleanup(&self, cmd: crate::leader::Cmd) -> Option<String> {
        let view = self.cleanup.as_ref()?;
        match cmd {
            crate::leader::Cmd::Action(Action::Undo) => self.why_no_undo(),
            crate::leader::Cmd::Action(a @ (Action::Delete | Action::DeletePermanent)) => {
                view.why_not(a).or_else(|| self.why_no_cleanup_delete())
            }
            crate::leader::Cmd::Action(a) => view.why_not(a),
            _ => None,
        }
    }

    fn ask_cleanup_delete(&mut self, items: Vec<Candidate>) {
        // never in line behind another job: what was looked at is now
        if let Some(why) = self.why_no_cleanup_delete() {
            self.status = Some(why);
            return;
        }
        self.status = None;
        let mut lines = crate::cleanup_view::confirm_lines(&items);
        let title = t("휴지통으로 이동", "Move to trash");
        let paths: Vec<PathBuf> = items.iter().map(|c| c.path.clone()).collect();
        let ask = match self.favorite_warning(&paths) {
            Some(warning) => {
                lines.splice(1..1, [warning, Self::favorites_stay_out()]);
                Self::favorite_delete_dialog(title, lines).reflow()
            }
            None => Dialog::confirm(title, lines).wrapped(),
        };
        self.dialog = Some((ask, PendingAction::CleanupTrash { items }));
    }

    /// Shift+F8: the red question and the job of the panel's Shift+F8, with
    /// each item checked again as before a move to the trash.
    fn ask_cleanup_purge(&mut self, items: Vec<Candidate>) {
        if let Some(why) = self.why_no_cleanup_delete() {
            self.status = Some(why);
            return;
        }
        let (targets, listed) = items
            .iter()
            .map(|c| {
                let listed = cleanup_listed(c);
                let target = PermTarget {
                    path: c.path.clone(),
                    kind: listed.kind,
                    record: Err(None),
                    listing_stale: false,
                };
                (target, listed)
            })
            .unzip();
        self.ask_permanent(targets, listed, items, None);
    }

    /// A delete for good is over: nothing stays selected, and the folder is
    /// read again.
    pub(super) fn cleanup_after_purge(&mut self) {
        if let Some(view) = self.cleanup.as_mut() {
            view.remove(&[]);
            self.cleanup_rescan = true;
        }
    }

    /// The question was answered yes: like F8, asked once more when an
    /// earlier job on these did not end cleanly.
    pub(super) fn confirm_cleanup_delete(&mut self, items: Vec<Candidate>) {
        let paths: Vec<PathBuf> = items.iter().map(|c| c.path.clone()).collect();
        match self.earlier_problem(&paths, None) {
            Some((asked, msg)) => {
                self.dialog = Some((
                    Self::ask_again_dialog(msg),
                    PendingAction::CleanupTrashAfterProblem { items, asked },
                ));
            }
            None => self.queue_cleanup_delete(items, &[]),
        }
    }

    /// `asked`: the jobs the user said yes to deleting despite.
    pub(super) fn queue_cleanup_delete(&mut self, items: Vec<Candidate>, asked: &[JobId]) {
        if let Some(why) = self.why_no_cleanup_delete() {
            self.status = Some(why);
            return;
        }
        self.put_cleanup_in_line(items, asked);
    }

    /// The job itself, once nothing else is in the way.
    pub(super) fn put_cleanup_in_line(&mut self, items: Vec<Candidate>, asked: &[JobId]) {
        let paths: Vec<PathBuf> = items.iter().map(|c| c.path.clone()).collect();
        for c in &items {
            let seen = Seen {
                listed: cleanup_listed(c),
                offered: Some(c.clone()),
            };
            self.trash_seen.insert(c.path.clone(), seen);
        }
        let (tx, rx) = mpsc::channel();
        let watch = Arc::new(trash::Watch::default());
        let done = Arc::new(AtomicUsize::new(0));
        let job = CleanupJob {
            items,
            watch: Arc::clone(&watch),
            done: Arc::clone(&done),
            tx,
        };
        let total = paths.len();
        let from = sources_label(&paths);
        let to = t("휴지통", "Trash").to_string();
        let what = What::Cleanup {
            job,
            blockers: self.queue.blockers(asked),
        };
        let plan = Plan::new(tasks::Kind::Trash, from, to, paths, what, JobKind::Copy)
            .without_source_folder();
        let Some(id) = self.enqueue(plan) else {
            let moved = t("옮긴 항목 없음", "nothing was moved");
            self.status = Some(format!("{} · {moved}", self.line_full()));
            return;
        };
        self.cleanup_delete = Some(CleanupDelete {
            rx,
            watch,
            done,
            total,
            id,
            drawn: 0,
        });
    }

    pub(super) fn tick_cleanup(&mut self) -> bool {
        let mut changed = self.cleanup.as_mut().is_some_and(CleanupView::tick);
        if let Some(d) = self.cleanup_delete.as_mut() {
            let now = d.done.load(Ordering::Relaxed);
            changed |= std::mem::replace(&mut d.drawn, now) != now;
            // told once the job itself is over: its status line comes first
            let over = self.queue.get(d.id).is_none_or(|j| j.state.finished());
            let result = if over {
                match d.rx.try_recv() {
                    Ok(m) => Some(Some(m)),
                    Err(TryRecvError::Disconnected) => Some(None),
                    Err(TryRecvError::Empty) => None,
                }
            } else {
                None
            };
            if let Some(result) = result {
                self.cleanup_delete = None;
                self.cleanup_told(result);
                changed = true;
            }
        }
        // read the folder again once nothing changes it
        if self.cleanup_rescan && self.task.is_none() && !self.quitting {
            self.cleanup_rescan = false;
            if let Some(folder) = self.cleanup_folder.clone() {
                let scan = self.cleanup_scan(folder);
                if let Some(view) = self.cleanup.as_mut() {
                    view.rescan(scan);
                    changed = true;
                }
            }
        }
        changed
    }

    /// `None`: the worker left without a result.
    fn cleanup_told(&mut self, result: Option<Moved>) {
        match result {
            Some(m) => {
                self.status = Some(summary(&m, self.trash.supports_view()));
                if let Some(view) = self.cleanup.as_mut() {
                    view.remove(&m.moved);
                    // Shift+F8 finds them selected, if the question is put off
                    view.select(&m.no_bin);
                }
            }
            None => {
                self.status = Some(
                    t(
                        "정리 작업이 중단됨: 일부만 옮겨졌을 수 있으니 목록을 확인하세요",
                        "The cleanup stopped unexpectedly: some items may be moved, check the list",
                    )
                    .into(),
                );
            }
        }
        self.cleanup_rescan = self.cleanup.is_some();
    }

    /// The hint line's layout and the drawing.
    pub(super) fn draw_cleanup(&mut self, frame: &mut Frame, status: Option<&str>) {
        let now = (self.clock)();
        let deleting = self.cleanup_delete.as_ref().map(|d| Deleting {
            done: d.done.load(Ordering::Relaxed),
            total: d.total,
        });
        let area = frame.area();
        let keys = crate::cleanup_view::hint(
            &self.settings.keymap,
            usize::from(area.width).saturating_sub(1),
            self.settings.leader.keys.first().copied(),
        );
        if let Some(view) = self.cleanup.as_mut() {
            crate::cleanup_view::render(
                frame,
                area,
                view,
                &self.theme,
                status,
                deleting,
                &keys,
                now,
            );
        }
    }
}
