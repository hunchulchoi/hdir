//! Trash and deleting for good (Shift+F8). `perm` here is the permanent delete;
//! permissions are in `perm_glue.rs`.

use super::*;
use std::collections::HashSet;

/// `here`: the folder the user is looking at, for a question that comes by
/// itself; where the items are is said if they are not all in it.
fn permanent_delete_lines(targets: &[PermTarget], here: Option<&Path>) -> Vec<String> {
    // the warning first with the total (a short terminal drops lines from
    // the end, and the user must always see how many), then the names, then
    // what is special about the selection
    let mut lines = vec![crate::tr!(
        "{}개를 영구 삭제합니다 · 휴지통을 거치지 않아 되돌릴 수 없습니다",
        "{} item(s) will be permanently deleted · skips the trash, cannot be undone",
        targets.len()
    )];
    let all_in = |dir: &Path| targets.iter().all(|t| crate::platform::is_in(&t.path, dir));
    let elsewhere = here.is_some_and(|here| !all_in(here));
    let folder = targets.first().and_then(|t| t.path.parent());
    let folder = folder.filter(|dir| elsewhere && all_in(dir));
    // (the end of a long path tells the most, and the question has to fit)
    let short = |path: &Path| crate::ui::tail_width(&crate::platform::shown(path), 60);
    if let Some(dir) = folder {
        let dir = short(dir);
        lines.push(crate::tr!("위치: {dir}", "In: {dir}"));
    }
    lines.extend(targets.iter().take(5).map(|t| {
        let name = match elsewhere && folder.is_none() {
            true => short(&t.path),
            false => t
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        match t.kind {
            PermKind::Dir => format!("{name}/"),
            PermKind::Link => crate::tr!("{name} (링크)", "{name} (link)"),
            PermKind::File => name,
        }
    }));
    if targets.len() > 5 {
        lines.push(crate::tr!("외 {}개", "and {} more", targets.len() - 5));
    }
    let count = |k: PermKind| targets.iter().filter(|t| t.kind == k).count();
    let dirs = count(PermKind::Dir);
    if dirs > 0 {
        lines.push(crate::tr!(
            "폴더 {dirs}개 포함 (안의 파일도 모두 지워짐)",
            "{dirs} folders included (everything inside goes too)"
        ));
    }
    let links = count(PermKind::Link);
    if links > 0 {
        lines.push(crate::tr!(
            "링크 {links}개 (링크만 지우고 대상은 그대로)",
            "{links} links (only the link goes, not its target)"
        ));
    }
    lines
}

/// The first line of the question nobody asked for. `windows`: whether it is
/// Windows that keeps the items out of the bin.
pub(super) fn purge_question(n: usize, windows: bool) -> String {
    match windows {
        true => crate::tr!(
            "Windows가 휴지통에 넣지 않는 항목 {n}개를 영구 삭제할까요? (되돌릴 수 없음)",
            "{n} item(s) Windows would not put in the Recycle Bin. Delete for good? (cannot be undone)"
        ),
        false => crate::tr!(
            "휴지통에 넣지 못한 항목 {n}개를 영구 삭제할까요? (되돌릴 수 없음)",
            "{n} item(s) did not go to the trash. Delete them for good? (cannot be undone)"
        ),
    }
}

/// What the status line says after "no" to it.
pub(super) fn purge_left(n: usize, windows: bool) -> String {
    match windows {
        true => crate::tr!(
            "Windows가 휴지통에 넣지 않는 항목 {n}개는 그대로 두었습니다",
            "Left as they were: {n} item(s) Windows would not put in the Recycle Bin"
        ),
        false => crate::tr!(
            "휴지통에 넣지 못한 항목 {n}개는 그대로 두었습니다",
            "Left as they were: {n} item(s) that did not go to the trash"
        ),
    }
}

/// What a question that comes by itself says besides the usual.
pub(super) struct Unasked {
    /// Instead of the usual first line.
    first: String,
    /// The folder the user is looking at.
    here: PathBuf,
    cause: Option<String>,
}

impl App {
    /// F8 (and Shift+F8 on a remote panel, which has no trash).
    pub(super) fn open_trash(&mut self) {
        let names = self.selected_or_current();
        if names.is_empty() || self.refuse_unread(&names) {
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            self.ask_remote_delete(session, cwd, names);
            return;
        }
        let mut paths: Vec<PathBuf> = names
            .iter()
            .map(|n| self.active_panel().path_of(n))
            .collect();
        let mut names = names;
        if self.active_panel().is_list() {
            // a folder takes what is in it along: the file would be gone
            // when its turn came
            paths = crate::feed::drop_nested(paths);
            names = paths
                .iter()
                .filter_map(|p| self.active_panel().key_of(p))
                .collect();
        }
        self.ask_trash(paths, &names);
    }

    /// No trash on a remote host: a red two-button permanent-delete question
    /// (a bare Enter cancels) for `names` in `cwd` on the server of `session`
    /// (for the active panel).
    pub(super) fn ask_remote_delete(
        &mut self,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    ) {
        self.status = None;
        // the du pane can ask while the keys are on the other panel: the
        // delete belongs to the panel showing that server
        let on_server = |i: usize| {
            self.panels[i]
                .location
                .session()
                .is_some_and(|s| Arc::ptr_eq(s, &session))
        };
        let panel = [self.active, 1 - self.active]
            .into_iter()
            .find(|&i| on_server(i))
            .unwrap_or(self.active);
        self.dialog = Some((
            Self::remote_delete_dialog(&session.name, &names, &[]),
            PendingAction::RemoteDelete {
                panel,
                session,
                cwd,
                names,
            },
        ));
    }

    /// The question before `paths` go to the trash; `names` are what it lists.
    pub(super) fn ask_trash(&mut self, paths: Vec<PathBuf>, names: &[OsString]) {
        if let Some(why) = paths
            .iter()
            .find_map(|p| crate::platform::plain_only(p).err())
        {
            // the recycle bin reads plain paths: it would take the look-alike
            self.status = Some(why);
            return;
        }
        let mut msg = dialog::name_list(names);
        self.status = None;
        let title = crate::i18n::t("휴지통으로 이동", "Move to trash");
        let ask = match self.favorite_warning(&paths) {
            // the red two-button question: a bare Enter cancels
            Some(warning) => {
                msg.splice(0..0, [warning, Self::favorites_stay_out()]);
                Self::favorite_delete_dialog(title, msg)
            }
            None => Dialog::confirm(title, msg),
        };
        self.dialog = Some((ask.reflow(), PendingAction::Trash { paths }));
    }

    /// Shift+F8: ask, in red, before deleting the selection (or the cursor
    /// item) for good. The exact paths and what each one is are taken now,
    /// from what the panel shows, and the worker deletes those and no others.
    pub(super) fn open_delete_permanent(&mut self) {
        let names = self.selected_or_current();
        let panel = self.active_panel();
        let cwd = panel.cwd.clone();
        // a name that is no longer in the listing (not in `entries` nor in
        // the unfiltered `all`) is one the user cannot see: it is left out
        // one map for the whole selection, not a search per name; what is
        // shown wins over the unfiltered list
        let mut by_name: std::collections::HashMap<&std::ffi::OsStr, &crate::panel::Entry> = panel
            .all
            .iter()
            .map(|e| (e.os_name.as_os_str(), e))
            .collect();
        by_name.extend(panel.entries.iter().map(|e| (e.os_name.as_os_str(), e)));
        let (targets, listed): (Vec<PermTarget>, Vec<Listed>) = names
            .iter()
            .filter_map(|n| {
                let e = by_name.get(n.as_os_str())?;
                let kind = PermKind::of_entry(&e.kind)?;
                Some((
                    PermTarget {
                        path: cwd.join(n),
                        kind,
                        record: Err(None),
                        listing_stale: false,
                    },
                    Listed {
                        kind,
                        size: e.size,
                        modified: e.modified,
                    },
                ))
            })
            .unzip();
        if targets.is_empty() {
            return;
        }
        self.ask_permanent(targets, listed, Vec::new(), None);
    }

    /// The red question of Shift+F8. `listed`: what the user saw of each
    /// target; `rechecks`: what a cleanup scan saw, if it offered them;
    /// `unasked`: for a question that comes by itself.
    pub(super) fn ask_permanent(
        &mut self,
        targets: Vec<PermTarget>,
        listed: Vec<Listed>,
        rechecks: Vec<crate::cleanup::Candidate>,
        unasked: Option<Unasked>,
    ) {
        self.purge_rechecks = rechecks;
        self.purge_ready = None;
        self.purge_despite.clear();
        let here = unasked.as_ref().map(|u| u.here.as_path());
        let mut message = permanent_delete_lines(&targets, here);
        if let Some(unasked) = unasked {
            message[0] = unasked.first;
            // (last: the first to go where the screen is low)
            message.extend(unasked.cause);
        }
        let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
        // (after the total: a low screen drops lines from the end)
        if let Some(warning) = self.favorite_warning(&paths) {
            message.insert(1, warning);
        }
        self.start_perm_records(&targets, listed);
        self.status = Some(perm_checking_msg());
        self.dialog = Some((
            // red, with Cancel highlighted: a bare Enter deletes nothing
            Dialog::danger_choice(
                crate::i18n::t(
                    "영구 삭제 (휴지통 안 거침)",
                    "Delete permanently (skips the trash)",
                ),
                message,
                crate::i18n::t("삭제", "Delete"),
                crate::i18n::t("취소", "Cancel"),
            )
            .reflow(),
            PendingAction::DeletePermanent { targets },
        ));
    }

    /// Keep what the listing shows of `paths`, on their way to the trash.
    pub(super) fn see_listed(&mut self, paths: &[PathBuf], expect: &[(PathBuf, tasks::Stamp)]) {
        // (of one that is not listed now, nothing older is taken)
        for path in paths {
            self.trash_seen.remove(path);
        }
        for (path, stamp) in expect {
            let kind = match stamp.kind {
                tasks::SrcKind::File => PermKind::File,
                tasks::SrcKind::Dir => PermKind::Dir,
                tasks::SrcKind::Link => PermKind::Link,
            };
            let listed = Listed {
                kind,
                size: stamp.size,
                modified: stamp.mtime,
            };
            let seen = Seen {
                listed,
                offered: None,
            };
            self.trash_seen.insert(path.clone(), seen);
        }
    }

    /// A move to the trash is over: what stayed because there is no trash
    /// is asked about once nothing is in the way. Returns those, which the
    /// failure report leaves to the question.
    pub(super) fn note_no_trash(
        &mut self,
        results: &[(PathBuf, Result<(), String>)],
        job: Option<JobId>,
    ) -> HashSet<PathBuf> {
        let refused = crate::recycle::no_trash_items(results);
        let mut items = Vec::new();
        for (path, _) in results {
            if let Some(seen) = self.trash_seen.remove(path)
                && refused.contains(path)
            {
                items.push((path.clone(), seen));
            }
        }
        // (on the way out no question comes: they are reported)
        if !self.running || self.quitting {
            return HashSet::new();
        }
        let asked: HashSet<PathBuf> = items.iter().map(|(path, _)| path.clone()).collect();
        if !items.is_empty() {
            let offer = self.purge_offer.get_or_insert_default();
            let mut causes = results.iter().filter(|(path, _)| asked.contains(path));
            let cause = causes
                .find_map(|(_, result)| crate::recycle::network_cause(result.as_ref().err()?));
            offer.cause = offer.cause.take().or(cause.map(str::to_string));
            offer.items.extend(items);
            offer.jobs.extend(job);
        }
        asked
    }

    /// Ask, as Shift+F8 does, about the items that have no trash. It waits
    /// for jobs and for whatever is on the screen.
    pub(super) fn tick_purge_offer(&mut self) -> bool {
        let wait = !self.running
            || self.quitting
            || self.dialog.is_some()
            || self.busy()
            || self.cleanup_delete.is_some()
            || !self.nothing_in_front();
        if wait {
            return false;
        }
        let Some(offer) = self.purge_offer.take() else {
            return false;
        };
        let mut rechecks = Vec::new();
        let (targets, listed): (Vec<PermTarget>, Vec<Listed>) = offer
            .items
            .into_iter()
            .map(|(path, seen)| {
                rechecks.extend(seen.offered);
                let target = PermTarget {
                    path,
                    kind: seen.listed.kind,
                    record: Err(None),
                    listing_stale: false,
                };
                (target, seen.listed)
            })
            .unzip();
        let n = targets.len();
        let first = purge_question(n, cfg!(windows));
        // (no folder of this computer is on the screen of a server's panel)
        let panel = self.active_panel();
        let here = match panel.location.is_remote() {
            true => PathBuf::new(),
            false => panel.cwd.clone(),
        };
        // what the trash job said stays on the status line
        let status = self.status.clone();
        // (these are left out of the failure box: said here or nowhere)
        let cause = offer
            .cause
            .map(|cause| crate::tr!("원인: {cause}", "Cause: {cause}"));
        let unasked = Unasked { first, here, cause };
        self.ask_permanent(targets, listed, rechecks, Some(unasked));
        self.status = status;
        self.purge_ready = Some(self.mono_ms().saturating_add(crate::dialog::SETTLE_MS));
        self.purge_despite = offer.jobs;
        true
    }

    /// The `삭제` answer of the red question. The delete goes through the job
    /// line like the others (so Esc, Alt+J and the quit question see it), but
    /// only when nothing else runs or waits, and it must start at once: a
    /// permanent delete never waits behind another job and then runs on its
    /// own.
    pub(super) fn run_permanent_delete(&mut self, targets: Vec<PermTarget>, asked: &[JobId]) {
        if self.busy() || self.quitting || self.leaving() {
            self.status = Some(self.perm_busy_msg());
            return;
        }
        let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
        let from = sources_label(&paths);
        let to = crate::i18n::t("영구 삭제", "Delete for good").to_string();
        let what = What::Purge(DeleteSpec {
            recheck: std::mem::take(&mut self.purge_rechecks),
            targets,
            home: self.home_dir.clone(),
            system: self.system_dirs.clone(),
            blockers: self.queue.blockers(asked),
        });
        self.enqueue(Plan::new(
            tasks::Kind::Purge,
            from,
            to,
            paths,
            what,
            JobKind::Delete,
        ));
        // not started by the enqueue (the line was full, or something held
        // the slot): take it out again, it must not wait and start later
        if self.job.as_ref().is_none_or(|j| j.kind != JobKind::Delete) {
            let removed = self.queue.drop_waiting();
            if removed > 0 {
                self.status = Some(self.perm_busy_msg());
            }
        }
    }

    /// Whether the identities of the permanent-delete dialog are in: Delete
    /// is not accepted before.
    pub(super) fn perm_ready(&self) -> bool {
        self.perm_records.as_ref().is_some_and(|p| p.done)
    }

    /// Take the identity of every target on a worker thread (the UI thread
    /// does no disk reads). A new dialog replaces the receiver of the old
    /// one, so a late answer has nowhere to go.
    fn start_perm_records(&mut self, targets: &[PermTarget], listed: Vec<Listed>) {
        let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
        let hook = self.perm_record_hook.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Some(h) = hook {
                h();
            }
            let probe = crate::permdel::Probe::real();
            let records: Vec<_> = paths
                .iter()
                .map(|p| {
                    (
                        crate::permdel::record_of(p, &probe).map_err(|e| Some(e.to_string())),
                        Listed::of_disk(p),
                    )
                })
                .collect();
            let _ = tx.send(records);
        });
        self.perm_records = Some(PermRecords {
            rx,
            listed,
            done: false,
        });
    }

    /// Put the records that came in into the open dialog's targets. An item
    /// that could not be looked at gets none and is refused when deleting.
    pub(super) fn tick_perm_records(&mut self) -> bool {
        if self
            .under_quit
            .as_ref()
            .is_some_and(|u| matches!(u.dialog, Some((_, PendingAction::DeletePermanent { .. }))))
        {
            return false; // the dialog may come back: they wait for it
        }
        let Some(pr) = self.perm_records.as_mut() else {
            return false;
        };
        if !matches!(
            &self.dialog,
            Some((_, PendingAction::DeletePermanent { .. }))
        ) {
            self.perm_records = None; // the dialog is gone
            return false;
        }
        if pr.done {
            return false;
        }
        let records = match pr.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Vec::new(), // the worker died
        };
        pr.done = true;
        let listed = pr.listed.clone();
        if let Some((_, PendingAction::DeletePermanent { targets, .. })) = self.dialog.as_mut() {
            for ((t, (rec, now)), was) in targets.iter_mut().zip(records).zip(&listed) {
                t.record = rec;
                // the records are of what is on the disk now; the user chose
                // from the listing: they must be the same thing
                t.listing_stale = now.is_some_and(|n| was.differs_from(&n));
            }
        }
        if self.status.as_deref() == Some(perm_checking_msg().as_str()) {
            self.status = None;
        }
        true
    }
}
