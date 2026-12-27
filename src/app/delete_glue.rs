//! Trash and deleting for good (Shift+F8). `perm` here is the permanent delete;
//! permissions are in `perm_glue.rs`.

use super::*;

fn permanent_delete_lines(targets: &[PermTarget]) -> Vec<String> {
    // the warning first with the total (a short terminal drops lines from
    // the end, and the user must always see how many), then the names, then
    // what is special about the selection
    let mut lines = vec![crate::tr!(
        "{}개를 영구 삭제합니다 · 휴지통을 거치지 않아 되돌릴 수 없습니다",
        "{} item(s) will be permanently deleted · skips the trash, cannot be undone",
        targets.len()
    )];
    lines.extend(targets.iter().take(5).map(|t| {
        let name = t
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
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
        let msg = dialog::name_list(names);
        self.status = None;
        self.dialog = Some((
            Dialog::confirm(crate::i18n::t("휴지통으로 이동", "Move to trash"), msg).reflow(),
            PendingAction::Trash { paths },
        ));
    }

    /// Shift+F8: ask, in red, before deleting the selection (or the cursor
    /// item) for good. The exact paths and what each one is are taken now,
    /// from what the panel shows, and the worker deletes those and no others.
    pub(super) fn open_delete_permanent(&mut self) {
        // never next to another job, and never waiting in line: it is asked
        // for when nothing else runs or waits
        if self.busy() {
            self.status = Some(self.perm_busy_msg());
            return;
        }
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
                        record: None,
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
        let message = permanent_delete_lines(&targets);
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
            PendingAction::DeletePermanent {
                panel: self.active,
                cwd,
                targets,
            },
        ));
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
                        crate::permdel::record_of(p, &probe).ok(),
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
