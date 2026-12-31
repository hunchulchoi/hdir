//! The journal in the app (HDIR-568): what is recorded when an operation ends,
//! and its window. The file is `journal`, the window `journal_view`.
//!
//! Each kind is recorded in exactly one place, where its end is taken in, and
//! never where [`UndoStack::push_with_id`] is (the same operation would be
//! recorded twice, and a copy pushes nothing):
//! - copy, move and permanent delete (the queue's jobs): [`App::journal_job_end`],
//!   called by `finish_job` and, for a job that ends while hdir quits, by
//!   `quit_job`; what was confirmed is kept from `start_queued`;
//! - trash, rename, batch rename, new folder, new file and the delete on a
//!   server: their arms of `tick_task`;
//! - delete with sudo: `sudo_delete_ran`.

use std::collections::HashMap;
use std::sync::Mutex;

use super::*;
use crate::i18n::t;
use crate::journal::{self, Draft, Entry, Item, Look, Op, Place};
use crate::journal_view::{self, Change, Goto, JournalPane, Outcome};
use crate::record_file::Snapshot;
use crate::toolwin::Kind;

/// How long a read waits for what hdir has not written yet.
const UNWRITTEN_WAIT: Duration = Duration::from_secs(2);

/// What a job was confirmed to do, kept from its start to its end.
pub(super) struct Plan {
    id: JobId,
    op: Op,
    /// The server of the sources, and of where they go.
    src_host: Option<String>,
    dst_host: Option<String>,
    /// Each source, with the folder it goes into.
    items: Vec<(PathBuf, Option<PathBuf>)>,
}

/// What was looked up of what goes to the trash, before it went.
pub(super) type Trashed = Arc<Mutex<HashMap<PathBuf, Item>>>;

/// Look at `paths` before they go: nothing can be told of them after.
/// Blocking: the delete's worker does it.
pub(super) fn look_before_trash(into: &Trashed, paths: &[PathBuf]) {
    for path in paths.iter().take(journal::MAX_ITEMS) {
        let mut item = Item::default();
        journal::look_at(&mut item, path);
        if let Ok(mut into) = into.lock() {
            into.insert(path.clone(), item);
        }
    }
}

fn name_of(path: &Path) -> &std::ffi::OsStr {
    path.file_name().unwrap_or(path.as_os_str())
}

fn parent_of(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// A record of `op` on `paths`, each with where it went and why it failed.
/// Items name their folder only where it is not that of the first.
fn record_of<'a>(
    op: Op,
    src_host: Option<&str>,
    dst_host: Option<&str>,
    paths: impl IntoIterator<Item = (&'a Path, Option<&'a Path>, Option<String>, Look)>,
) -> Draft {
    let mut draft = Draft {
        entry: Entry::new(op),
        look: Vec::new(),
    };
    for (path, to_dir, failed, look) in paths {
        let from = parent_of(path);
        let src = draft
            .entry
            .src
            .get_or_insert_with(|| Place::new(src_host, from))
            .dir
            .os();
        let mut item = Item::new(name_of(path), failed.as_deref());
        if from.as_os_str() != src {
            item.dir = Some(journal::Stored::of(from));
        }
        if let Some(to) = to_dir {
            let dst = draft
                .entry
                .dst
                .get_or_insert_with(|| Place::new(dst_host, to))
                .dir
                .os();
            if to.as_os_str() != dst {
                item.to_dir = Some(journal::Stored::of(to));
            }
        }
        draft.add(item, look);
    }
    draft
}

/// Why `path` is not among what `report` says was done.
fn why_not_done(path: &Path, report: &OpReport) -> String {
    let name = name_of(path).to_string_lossy().into_owned();
    let lines = report.warnings.iter().chain(&report.unfinished);
    if let Some(line) = lines.into_iter().find(|l| l.contains(&name)) {
        return line.clone();
    }
    match &report.outcome {
        OpOutcome::Failed(why) => why.clone(),
        OpOutcome::Cancelled => t("취소함", "cancelled").to_string(),
        OpOutcome::Done => t("건너뜀", "skipped").to_string(),
    }
}

impl App {
    /// Is what is done now recorded? Not while the settings that may turn it
    /// off are unread.
    pub(super) fn journal_on(&self) -> bool {
        self.settings.journal && !self.start.settings && self.config_dir.is_some()
    }

    /// Send `draft` to the journal; its id, if it is recorded. Never waits.
    pub(super) fn journal_record(&mut self, draft: Draft) -> Option<String> {
        if !self.journal_on() || !draft.entry.items.iter().any(Item::ok) {
            return None;
        }
        let id = draft.entry.id.clone();
        self.journal_send(draft);
        Some(id)
    }

    fn journal_send(&mut self, draft: Draft) {
        if let Some(dir) = &self.config_dir {
            self.journal_log
                .record(dir, draft, self.settings.journal_keep_days);
            self.load_journal(Change::None);
        }
    }

    /// Wait (at most `max`) for the journal to be written.
    pub fn flush_journal(&self, max: Duration) -> bool {
        self.journal_log.flush(max)
    }

    /// Keep what the job about to start was confirmed to do. Its sources and
    /// destination are gone once its worker has them.
    pub(super) fn journal_plan(id: JobId, what: &What) -> Option<Plan> {
        let host = |side: &transfer::Side| side.session().map(|s| s.name.clone());
        let kind_op = |kind: JobKind| match kind {
            JobKind::Copy => Op::Copy,
            JobKind::Move => Op::Move,
            JobKind::Delete => Op::Delete,
        };
        let mut plan = Plan {
            id,
            op: Op::Copy,
            src_host: None,
            dst_host: None,
            items: Vec::new(),
        };
        match what {
            What::Local { spec, .. } => {
                plan.op = kind_op(spec.kind);
                let to = &spec.dest_dir;
                plan.items = spec
                    .sources
                    .iter()
                    .map(|s| (s.clone(), Some(to.clone())))
                    .collect();
            }
            What::Transfer { spec, .. } => {
                plan.op = kind_op(spec.kind);
                (plan.src_host, plan.dst_host) = (host(&spec.src), host(&spec.dst));
                let to = &spec.dest_dir;
                plan.items = spec
                    .names
                    .iter()
                    .map(|n| (spec.src_dir.join(n), Some(to.clone())))
                    .collect();
            }
            What::Batches(batches) => {
                plan.items = batches
                    .iter()
                    .flat_map(|b| {
                        b.sources
                            .iter()
                            .map(|s| (s.clone(), Some(b.dest_dir.clone())))
                    })
                    .collect();
            }
            What::Purge(spec) => {
                plan.op = Op::Delete;
                plan.items = spec
                    .targets
                    .iter()
                    .map(|t| (t.path.clone(), None))
                    .collect();
            }
            // (trash and cleanup are recorded from what `tick_task` hears)
            What::Trash { .. } | What::Cleanup { .. } | What::Extract(_) => return None,
        }
        Some(plan)
    }

    /// The job `id` ended as `report` says; its record's id. `copied`: the
    /// files and bytes the job counted.
    pub(super) fn journal_job_end(
        &mut self,
        id: JobId,
        report: &OpReport,
        copied: (u64, u64),
    ) -> Option<String> {
        if self.journal_job.as_ref().is_none_or(|p| p.id != id) {
            return None;
        }
        let plan = self.journal_job.take()?;
        // a worker that died: what it had done is not known
        let died = plan.op == Op::Delete && matches!(report.outcome, OpOutcome::Failed(_));
        let did = !report.done_sources.is_empty()
            || !report.moved.is_empty()
            || report.partial > 0
            || died;
        if !did || !self.journal_on() {
            return None;
        }
        let done: std::collections::HashSet<&PathBuf> = report.done_sources.iter().collect();
        let local = plan.dst_host.is_none() && plan.op != Op::Delete;
        let mut draft = record_of(
            plan.op,
            plan.src_host.as_deref(),
            plan.dst_host.as_deref(),
            plan.items.iter().map(|(path, to)| {
                let failed = (!done.contains(path)).then(|| why_not_done(path, report));
                let look = match to {
                    Some(to) if local && failed.is_none() => Look::At(to.join(name_of(path))),
                    _ => Look::No,
                };
                (path.as_path(), to.as_deref(), failed, look)
            }),
        );
        // one folder that was copied whole: the job's counts are its own
        // (a file's are dropped when it is looked at)
        if let [item] = draft.entry.items.as_mut_slice()
            && plan.op == Op::Copy
            && item.ok()
            && report.outcome == OpOutcome::Done
            && local
        {
            (item.files, item.bytes) = (Some(copied.0), Some(copied.1));
        }
        let id = draft.entry.id.clone();
        // the undo stack keeps it too
        if plan.op == Op::Delete || (plan.op == Op::Move && !report.moved.is_empty()) {
            draft.entry.undo_id = Some(id.clone());
        }
        self.journal_send(draft);
        Some(id)
    }

    /// The trash took `results`; `made` are the entries it can restore.
    pub(super) fn journal_trashed(
        &mut self,
        results: &[(PathBuf, Result<(), String>)],
        made: &[crate::trash::TrashedItem],
    ) -> Option<String> {
        let looked = std::mem::take(&mut *self.journal_trashed_before.lock().ok()?);
        let mut draft = record_of(
            Op::Trash,
            None,
            None,
            results
                .iter()
                .map(|(path, r)| (path.as_path(), None, r.as_ref().err().cloned(), Look::No)),
        );
        for (item, (path, _)) in draft.entry.items.iter_mut().zip(results) {
            if let Some(seen) = looked.get(path) {
                (item.size, item.mtime) = (seen.size, seen.mtime);
                (item.dev, item.ino) = (seen.dev, seen.ino);
            }
            if let Some(made) = made.iter().find(|m| m.path == *path) {
                item.trash_id = (!made.id.is_empty()).then(|| journal::Stored::of(&made.id));
                item.trashed_at = (made.time_deleted != 0).then_some(made.time_deleted);
            }
        }
        if !made.is_empty() {
            draft.entry.undo_id = Some(draft.entry.id.clone());
        }
        self.journal_record(draft)
    }

    /// A rename of `from` to `to`, on `host` or here.
    pub(super) fn journal_renamed(
        &mut self,
        host: Option<&str>,
        from: &Path,
        to: &Path,
    ) -> Option<String> {
        let look = match host {
            None => Look::At(to.to_path_buf()),
            Some(_) => Look::No,
        };
        let mut draft = record_of(Op::Rename, host, None, [(from, None, None, look)]);
        if let Some(item) = draft.entry.items.first_mut() {
            item.to = Some(journal::Stored::of(name_of(to)));
            if parent_of(to) != parent_of(from) {
                item.to_dir = Some(journal::Stored::of(parent_of(to)));
            }
        }
        draft.entry.undo_id = Some(draft.entry.id.clone());
        self.journal_record(draft)
    }

    /// A batch rename of the `(old, new)` paths below `root`; those for which
    /// `done` is false stayed as they were.
    pub(super) fn journal_batch(
        &mut self,
        root: &Path,
        pairs: &[(PathBuf, PathBuf)],
        done: impl Fn(&(PathBuf, PathBuf)) -> bool,
        failed: &str,
    ) -> Option<String> {
        let mut draft = record_of(
            Op::BatchRename,
            None,
            None,
            pairs.iter().map(|pair| {
                let ok = done(pair);
                let look = match ok {
                    true => Look::At(pair.1.clone()),
                    false => Look::No,
                };
                (
                    pair.0.as_path(),
                    None,
                    (!ok).then(|| failed.to_string()),
                    look,
                )
            }),
        );
        draft.entry.src = Some(Place::new(None, root));
        for (item, (from, to)) in draft.entry.items.iter_mut().zip(pairs) {
            item.dir = (parent_of(from) != root).then(|| journal::Stored::of(parent_of(from)));
            item.to = Some(journal::Stored::of(name_of(to)));
        }
        draft.entry.undo_id = Some(draft.entry.id.clone());
        self.journal_record(draft)
    }

    /// A batch rename stopped. One that was all put back did nothing; what
    /// is left renamed is recorded, the rest as failed.
    pub(super) fn journal_batch_failed(
        &mut self,
        e: &crate::rename::BatchError,
        planned: &[(PathBuf, PathBuf)],
    ) {
        let moved: std::collections::HashSet<&(PathBuf, PathBuf)> = e.moved.iter().collect();
        let Some(root) = planned.first().map(|(from, _)| parent_of(from)) else {
            return;
        };
        self.journal_batch(root, planned, |pair| moved.contains(pair), &e.message);
    }

    /// A folder or an empty file was made at `path`, on `host` or here.
    pub(super) fn journal_made(
        &mut self,
        op: Op,
        host: Option<&str>,
        path: &Path,
    ) -> Option<String> {
        let mut draft = Draft {
            entry: Entry::new(op),
            look: Vec::new(),
        };
        draft.entry.dst = Some(Place::new(host, parent_of(path)));
        let look = match host {
            None => Look::At(path.to_path_buf()),
            Some(_) => Look::No,
        };
        draft.add(Item::new(name_of(path), None), look);
        draft.entry.undo_id = Some(draft.entry.id.clone());
        self.journal_record(draft)
    }

    /// `paths` on the server `host` are to be deleted.
    pub(super) fn journal_deleting(&mut self, host: &str, paths: &[PathBuf]) {
        self.journal_deleting = Some(Plan {
            id: 0,
            op: Op::Delete,
            src_host: Some(host.to_string()),
            dst_host: None,
            items: paths.iter().map(|p| (p.clone(), None)).collect(),
        });
    }

    /// The delete on the server ended. One that failed and was not cancelled
    /// is in the failure log alone; one that was stopped may have deleted
    /// some.
    pub(super) fn journal_deleted(&mut self, failed: Option<&str>, cancelled: bool) {
        let Some(plan) = self.journal_deleting.take() else {
            return;
        };
        if (failed.is_some() && !cancelled) || !self.journal_on() {
            return;
        }
        let why = failed.map(|_| {
            t(
                "취소함: 일부는 지워졌을 수 있음",
                "cancelled: part of it may be gone",
            )
        });
        let draft = record_of(
            Op::Delete,
            plan.src_host.as_deref(),
            None,
            plan.items
                .iter()
                .map(|(p, _)| (p.as_path(), None, why.map(str::to_string), Look::No)),
        );
        self.journal_send(draft);
    }

    /// `sudo` was run to delete `targets`; which are gone is looked up by the
    /// writer, and nothing is recorded when none is. Its record's id.
    pub(super) fn journal_sudo_deleted(&mut self, targets: &[PathBuf]) -> Option<String> {
        if !self.journal_on() || targets.is_empty() {
            return None;
        }
        let mut draft = record_of(
            Op::Delete,
            None,
            None,
            targets
                .iter()
                .map(|p| (p.as_path(), None, None, Look::Gone(p.clone()))),
        );
        for item in &mut draft.entry.items {
            item.reason = None;
        }
        let id = draft.entry.id.clone();
        draft.entry.undo_id = Some(id.clone());
        self.journal_send(draft);
        Some(id)
    }

    // ---- the window ----

    /// The window over the panels, or close it.
    pub(super) fn toggle_journal(&mut self) {
        if self.tool_toggles(Kind::Journal) {
            return;
        }
        self.status = None;
        self.close_tools();
        let pane = JournalPane::new(self.config_dir.clone(), Arc::clone(&self.journal_threads));
        self.journal_win = Some(pane);
        self.tool_opened(Kind::Journal);
        self.load_journal(Change::None);
    }

    /// Read the file again (after `change`); nothing when the window is not
    /// open.
    pub(super) fn load_journal(&mut self, change: Change) {
        let wait = self.journal_log.waiter(UNWRITTEN_WAIT);
        let now = (self.mono)();
        let keep = self.settings.journal_keep_days;
        if let Some(pane) = self.journal_win.as_mut()
            && !pane.load(change, keep, wait, now)
        {
            self.status = Some(
                t(
                    "앞의 읽기·지우기가 아직 끝나지 않음",
                    "The last read or removal is still running",
                )
                .into(),
            );
        }
    }

    pub(super) fn handle_journal_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.journal_win.as_mut() else {
            return;
        };
        match pane.key(key, &self.settings.keymap) {
            Outcome::None => {}
            Outcome::Close => self.tool_closes(Kind::Journal),
            Outcome::Reload => {
                self.status = None;
                self.load_journal(Change::None);
            }
            Outcome::Copy(text) => {
                self.copy_raw_text(&text, t("작업 저널 복사", "Journal copied").into());
            }
            Outcome::Go(goto) => self.journal_go(goto),
            Outcome::AskClear {
                seen,
                total,
                filtered,
            } => {
                let what = if filtered {
                    crate::tr!(
                        "거르기와 상관없이 모든 기록 {total}건을 지움",
                        "Remove all {total} records, whatever is shown"
                    )
                } else {
                    crate::tr!(
                        "작업 기록 {total}건을 모두 지움",
                        "Remove all {total} records"
                    )
                };
                self.ask_journal(what, PendingAction::JournalClear(seen), key.code);
            }
            Outcome::AskRemove(entry) => {
                let at = crate::fail_view::short_time(&entry.ts);
                let op = journal_view::op_word(entry.op);
                let what = crate::tr!(
                    "{at} {op} 기록 한 건을 지움",
                    "Remove the record of {at}: {op}"
                );
                self.ask_journal(
                    what,
                    PendingAction::JournalRemove(entry.id.clone()),
                    key.code,
                );
            }
        }
    }

    /// Red, a bare Enter cancels, and what was typed ahead does not answer.
    fn ask_journal(&mut self, what: String, action: PendingAction, code: KeyCode) {
        let mut dialog = Dialog::danger_choice(
            t("작업 저널 지우기", "Clear the journal"),
            vec![
                what,
                t(
                    "파일은 건드리지 않음 (기록만, 되돌릴 수 없음)",
                    "No file is touched (records only, no undo)",
                )
                .to_string(),
            ],
            t("지우기", "Remove"),
            t("취소", "Cancel"),
        );
        dialog.note_key(self.mono_ms());
        self.status = None;
        self.dialog = Some((dialog, action));
        self.guard_new_question(code);
        // an Enter that waited behind `c` does not even cancel it
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
    }

    pub(super) fn remove_record(&mut self, id: String) {
        self.load_journal(Change::Remove(id));
    }

    pub(super) fn clear_journal(&mut self, seen: Snapshot) {
        self.load_journal(Change::Clear(seen));
    }

    /// `o`: the active panel goes to where the item is now.
    fn journal_go(&mut self, goto: Goto) {
        if self.busy() {
            self.status = Some(t("작업 진행 중", "Operation in progress").into());
            return;
        }
        match goto {
            Goto::Deleted => {
                self.status = Some(
                    t(
                        "영구 삭제한 항목이라 갈 곳이 없음",
                        "Deleted for good: there is nowhere to go",
                    )
                    .into(),
                );
            }
            Goto::Trash if !self.trash.supports_view() => {
                self.status = Some(
                    t(
                        "이 컴퓨터는 hdir 안의 휴지통 보기가 없음: 시스템 휴지통에서 확인",
                        "No trash view here: look in the system's trash",
                    )
                    .into(),
                );
            }
            Goto::Trash => {
                if self.panels[self.active].location.is_remote() {
                    self.status = Some(
                        t(
                            "휴지통은 이 컴퓨터의 패널에서 열림",
                            "The trash opens in a panel of this computer",
                        )
                        .into(),
                    );
                    return;
                }
                self.close_tool(Kind::Journal);
                self.open_trash_view();
            }
            Goto::Folder {
                host: Some(host),
                dir,
                name,
            } => {
                let session_of = |i: usize| {
                    self.panels[i]
                        .location
                        .session()
                        .filter(|s| s.name == host && s.is_alive())
                        .map(Arc::clone)
                };
                let found = [self.active, 1 - self.active]
                    .into_iter()
                    .find_map(|i| session_of(i).map(|s| (i, s)));
                let Some((side, session)) = found else {
                    let host = crate::compare_view::sanitize(&host);
                    self.status = Some(crate::tr!(
                        "서버 {host}에 있음 (그 서버를 연 패널이 없음)",
                        "It is on the server {host} (no panel is connected to it)"
                    ));
                    return;
                };
                self.close_tool(Kind::Journal);
                self.active = side;
                let path = dir.join(name).to_string_lossy().into_owned();
                let cwd = self.panels[side].cwd.clone();
                self.spawn_remote_goto(session, cwd, vec![path], false);
            }
            Goto::Folder {
                host: None,
                dir,
                name,
            } => {
                if self.panels[self.active].location.is_remote() {
                    self.status = Some(
                        t(
                            "이 컴퓨터의 항목: 이 컴퓨터를 보는 패널에서 여세요",
                            "It is on this computer: use a panel of this computer",
                        )
                        .into(),
                    );
                    return;
                }
                self.close_tool(Kind::Journal);
                self.go_to_recorded(dir, name);
            }
        }
    }

    pub(super) fn tick_journal(&mut self) -> bool {
        let Some(pane) = self.journal_win.as_mut() else {
            return false;
        };
        let slow = pane.turned_slow((self.mono)());
        let done = pane.tick();
        let changed = done.is_some() || slow;
        if let Some(Some(why)) = done {
            self.status = Some(crate::tr!(
                "작업 저널을 지우지 못함: {why}",
                "The journal was not changed: {why}"
            ));
        }
        let again = self
            .journal_win
            .as_mut()
            .is_some_and(|p| p.take_stale() || p.waits_for_a_worker());
        if again {
            self.load_journal(Change::None);
        }
        changed || again
    }

    pub(super) fn journal_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Journal)
    }

    pub(super) fn draw_journal(
        &mut self,
        frame: &mut Frame,
        area: ratatui::layout::Rect,
        hint: &str,
    ) {
        let off = !self.settings.journal;
        let now = (self.mono)();
        if let Some(p) = self.journal_win.as_mut() {
            let today = journal_view::today();
            journal_view::render(frame, area, p, &self.theme, hint, off, now, today);
        }
    }
}
