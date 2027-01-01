//! The journal in the app (HDIR-568): what is recorded when an operation ends,
//! and its window. The file is `journal`, the window `journal_view`.
//!
//! Each kind is recorded in exactly one place, where its end is taken in, and
//! never where [`UndoStack::push_with_id`] is (the same operation would be
//! recorded twice, and a copy pushes nothing):
//! - copy, move and permanent delete (the queue's jobs): [`App::journal_job_end`],
//!   called by `finish_job` and, for a job that ends while hdir quits, by
//!   `quit_job`; what was confirmed is kept from `start_queued`;
//! - what is still running as hdir ends, and what a worker that died did:
//!   the `…_unheard` functions, every item as `partial`;
//! - trash, rename, batch rename, new folder, new file and the delete on a
//!   server: their arms of `tick_task`;
//! - delete with sudo: `sudo_delete_ran`;
//! - chmod, chown and the execute toggle: [`App::journal_perm`], with what
//!   the worker noted ([`crate::perm_journal`]);
//! - restore and purge in the trash view: their arms of `tick_task`.
//!
//! **Known limit:** not recorded are what the shell, outside programs and
//! plugins do, packing and unpacking, making links, and the permission key of
//! the `.env` window.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::*;
use crate::i18n::t;
use crate::journal::{self, Draft, Entry, Item, Look, Op, Place};
use crate::journal_undo::Found;
use crate::journal_view::{self, Change, Goto, JournalPane, Outcome};
use crate::record_file::Snapshot;
use crate::sftp_ops::End;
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

/// What a delete on a server says of its items, in order, as it goes; it did
/// not touch those it does not tell of.
pub(super) type Ends = Arc<Mutex<Vec<End>>>;

/// A delete on a server.
pub(super) struct Deleting {
    plan: Plan,
    ends: Ends,
    /// One at a time (over SFTP), so at most one is under way.
    one_by_one: bool,
}

/// Why it is not known how far an operation came.
pub(super) fn hdir_ended() -> &'static str {
    t("끝나기 전에 hdir을 끝냄", "hdir ended before this did")
}

pub(super) fn broke_off() -> &'static str {
    t("작업이 중단됨", "the operation broke off")
}

/// What was looked up of what goes to the trash, before it went.
pub(super) type Trashed = Arc<Mutex<HashMap<PathBuf, Item>>>;

/// Look at `paths` before they go: nothing can be told of them after.
/// Blocking: the delete's worker does it.
pub(super) fn look_before_trash(into: &Trashed, paths: &[PathBuf]) {
    let room = into
        .lock()
        .map_or(0, |i| journal::MAX_ITEMS - i.len().min(journal::MAX_ITEMS));
    for path in paths.iter().take(room) {
        let mut item = Item::default();
        journal::look_at(&mut item, path);
        if let Ok(mut into) = into.lock() {
            into.insert(path.clone(), item);
        }
    }
}

/// How long the folders that were restored may be counted, all together: one
/// that was not is left as it is by an undo.
const COUNT_LIMIT: Duration = Duration::from_secs(3);

/// What is at the `restored` paths, for the journal, in their order: looked at
/// by the worker that has just put them back, before anyone works in them.
/// Blocking.
pub(super) fn look_at_restored(restored: &[PathBuf]) -> Vec<Item> {
    let end = Instant::now() + COUNT_LIMIT;
    look_at_restored_until(restored, &|| Instant::now() >= end)
}

pub(super) fn look_at_restored_until(restored: &[PathBuf], stop: &dyn Fn() -> bool) -> Vec<Item> {
    let look = |path: &PathBuf| {
        let mut item = Item::default();
        journal::count_at(&mut item, path, stop);
        item
    };
    let named = restored.iter().take(journal::MAX_ITEMS);
    named.map(look).collect()
}

fn name_of(path: &Path) -> &std::ffi::OsStr {
    path.file_name().unwrap_or(path.as_os_str())
}

fn parent_of(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// The identity of an item of a server, as [`journal::look_at`] takes it
/// here. `None`: it was not looked at.
fn identify(item: &mut Item, seen: Option<&Found>) {
    let Some((seen, id)) = seen.and_then(|s| Some((s, s.id?))) else {
        return;
    };
    (item.dev, item.ino) = (Some(id.0), Some(id.1));
    item.size = seen.file.then_some(seen.len);
    item.mtime = seen.mtime;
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

#[cfg(test)]
thread_local! {
    /// How many times a line or an entry was looked at to find an item's own.
    pub(super) static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn looked() {
    #[cfg(test)]
    LOOKS.with(|n| n.set(n.get() + 1));
}

/// The names `line` tells of: what stands before a `: ` (a name or a path),
/// and the top folder of such a path.
fn names_in<'a>(line: &'a str, mut tell: impl FnMut(&'a str)) {
    for (at, _) in line.match_indices(": ") {
        let name = &line[..at];
        tell(name);
        if let Some((top, _)) = name.split_once(std::path::MAIN_SEPARATOR)
            && !top.is_empty()
        {
            tell(top);
        }
    }
}

/// How a line may tell of `path`: by its name, in full, or by the name as a
/// failure has it.
fn told_as(path: &Path) -> [Cow<'_, str>; 3] {
    let name = name_of(path).to_string_lossy();
    let short = crate::fs_ops::short_name(&name).into();
    [name, crate::platform::shown(path).into(), short]
}

/// Why each item is not among what a report says was done: the lines of the
/// report by the names they tell of, read once.
pub(super) struct Reasons<'a> {
    report: &'a OpReport,
    /// Where the job stopped, when its failure names one of the items: those
    /// after it were not begun.
    stopped_at: Option<usize>,
    /// By what stands before a `: ` (a name or a path), and by the top
    /// folder of a path inside it.
    named: HashMap<&'a str, &'a str>,
    /// By what stands after a `: ` (the lines of a transfer), with how
    /// unlikely it is that just this is the name.
    after: HashMap<&'a str, (usize, &'a str)>,
    partly: HashSet<&'a Path>,
}

impl<'a> Reasons<'a> {
    /// `items`: all of the job, in order.
    pub(super) fn new<'i>(report: &'a OpReport, items: impl IntoIterator<Item = &'i Path>) -> Self {
        let mut named = HashMap::new();
        let mut after = HashMap::new();
        for line in report.warnings.iter().chain(&report.unfinished) {
            looked();
            let line = line.as_str();
            names_in(line, |name| {
                named.entry(name).or_insert(line);
            });
            let mut told = |name, doubt| {
                let of = after.entry(name).or_insert((doubt, line));
                if doubt < of.0 {
                    *of = (doubt, line);
                }
            };
            // (a name may have a `: ` in it)
            for (n, (at, sign)) in line.match_indices(": ").enumerate() {
                let (name, doubt) = (&line[at + sign.len()..], n.min(1) * 2);
                told(name, doubt);
                // `…: name (what the server said)`
                if let Some((name, _)) = name.split_once(" (") {
                    told(name, doubt + 1);
                }
            }
        }
        let mut stopped_at = None;
        if let OpOutcome::Failed(why) = &report.outcome {
            let mut at = HashSet::new();
            names_in(why, |name| {
                at.insert(name);
                named.entry(name).or_insert(why);
            });
            if !at.is_empty() {
                stopped_at = (items.into_iter())
                    .position(|path| told_as(path).iter().any(|name| at.contains(&**name)));
            }
        }
        Reasons {
            report,
            stopped_at,
            named,
            after,
            partly: report.tops.partly.iter().map(PathBuf::as_path).collect(),
        }
    }

    /// Why the item `at` of the job, `path`, was not done.
    pub(super) fn of(&self, at: usize, path: &Path) -> String {
        looked();
        let names = told_as(path);
        let line = (names.iter().find_map(|name| self.named.get(&**name))).or_else(|| {
            names
                .iter()
                .find_map(|name| self.after.get(&**name))
                .map(|(_, line)| line)
        });
        let skipped = || t("건너뜀", "skipped").to_string();
        match (line, &self.report.outcome) {
            (Some(line), _) => line.to_string(),
            (None, OpOutcome::Failed(why)) => match self.stopped_at {
                None => why.clone(),
                Some(stop) if at > stop => t("시작하지 않음", "not begun").to_string(),
                Some(_) => skipped(),
            },
            (None, OpOutcome::Cancelled) => t("취소함", "cancelled").to_string(),
            (None, OpOutcome::Done) if self.partly.contains(path) => {
                t("일부만 처리됨", "only partly done").to_string()
            }
            (None, OpOutcome::Done) => skipped(),
        }
    }
}

/// For each result, the entry the trash made of it.
pub(super) fn made_of<'a>(
    results: &[(PathBuf, Result<(), String>)],
    made: &'a [crate::trash::TrashedItem],
) -> Vec<Option<&'a crate::trash::TrashedItem>> {
    let by_path: HashMap<&Path, _> = made
        .iter()
        .map(|m| {
            looked();
            (m.path.as_path(), m)
        })
        .collect();
    results
        .iter()
        .map(|(path, _)| {
            looked();
            by_path.get(path.as_path()).copied()
        })
        .collect()
}

impl App {
    /// Is what is done now recorded? Not while the settings that may turn it
    /// off are unread.
    pub(super) fn journal_on(&self) -> bool {
        self.settings.journal && !self.start.settings && self.config_dir.is_some()
    }

    /// Send `draft` to the journal; its id, if it is recorded. Never waits.
    pub(super) fn journal_record(&mut self, draft: Draft) -> Option<String> {
        if !self.journal_on() || !draft.entry.wrote() {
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

    /// [`Self::flush_journal`] as hdir ends.
    pub fn flush_journal_last(&self, max: Duration) -> bool {
        self.journal_log.flush_last(max)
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
    /// files and bytes the job counted. `pushed`: an undo op was pushed.
    pub(super) fn journal_job_end(
        &mut self,
        id: JobId,
        report: &OpReport,
        copied: (u64, u64),
        pushed: bool,
    ) -> Option<String> {
        if self.journal_job.as_ref().is_none_or(|p| p.id != id) {
            return None;
        }
        let plan = self.journal_job.take()?;
        if !self.journal_on() {
            return None;
        }
        if matches!(&report.outcome, OpOutcome::Failed(why) if why == crate::job::DIED) {
            return self.journal_unknown(&plan, broke_off(), pushed);
        }
        let done: HashSet<&Path> = report.done_sources.iter().map(PathBuf::as_path).collect();
        let set = |of: &'_ [PathBuf]| -> HashSet<PathBuf> { of.iter().cloned().collect() };
        let partly = set(&report.tops.partly);
        let merged = set(&report.tops.merged);
        let replaced = set(&report.tops.replaced);
        // where each item of a move went, to find its mark
        let went: HashMap<&Path, &Path> = report
            .moved
            .iter()
            .map(|(from, to)| (from.as_path(), to.as_path()))
            .collect();
        let local = plan.dst_host.is_none() && plan.op != Op::Delete;
        let is_done = |i: usize| done.contains(plan.items[i].0.as_path());
        let (named, more) = journal::named(plan.items.len(), is_done);
        let reasons = Reasons::new(report, plan.items.iter().map(|(p, _)| p.as_path()));
        let mut draft = record_of(
            plan.op,
            plan.src_host.as_deref(),
            plan.dst_host.as_deref(),
            named.iter().map(|&i| {
                let (path, to) = &plan.items[i];
                let failed = (!is_done(i)).then(|| reasons.of(i, path));
                // (what arrived is known by the marks, taken as it landed)
                (path.as_path(), to.as_deref(), failed, Look::No)
            }),
        );
        draft.entry.items_truncated = more;
        draft.entry.src_id = report.tops.left;
        // what is on a server, looked at by the job
        let landed: HashMap<&Path, &Found> = (report.tops.landed.iter())
            .map(|(source, found)| (source.as_path(), found))
            .collect();
        for (item, &i) in draft.entry.items.iter_mut().zip(&named) {
            let path = &plan.items[i].0;
            if item.ok() {
                identify(item, landed.get(path.as_path()).copied());
            }
            if partly.contains(path) {
                item.result = journal::PARTIAL.to_string();
            }
            // (of one that did not arrive at all, nothing was merged or replaced)
            let did = item.did();
            item.merged = did && merged.contains(path);
            item.overwritten = did && replaced.contains(path);
            // (a folder that was there is not what was copied)
            if local && !item.merged {
                let at = match (plan.op, &plan.items[i].1) {
                    (Op::Move, _) => went.get(path.as_path()).map(|to| to.to_path_buf()),
                    (Op::Copy, Some(to)) if did => Some(to.join(name_of(path))),
                    _ => None,
                };
                let mark = at.and_then(|at| report.marks.seen(&at));
                if let Some(seen) = mark {
                    (item.dev, item.ino) = (Some(seen.id.0), Some(seen.id.1));
                    item.size = (!seen.dir).then_some(seen.len);
                    item.mtime = seen.modified.and_then(journal::nanos);
                }
            }
        }
        // one folder that was copied whole: the job's counts are its own
        // (a file's are dropped when it is looked at)
        if let [item] = draft.entry.items.as_mut_slice()
            && plan.op == Op::Copy
            && item.ok()
            // (a file has none)
            && item.size.is_none()
            && !item.merged
            && report.outcome == OpOutcome::Done
            && local
            // a download counts the items it was given, not their files
            && plan.src_host.is_none()
        {
            (item.files, item.bytes) = (Some(copied.0), Some(copied.1));
        }
        if pushed {
            draft.entry.undo_id = Some(draft.entry.id.clone());
        }
        self.journal_record(draft)
    }

    /// How far `plan` came is not known: any of it may be done, or half done.
    fn journal_unknown(&mut self, plan: &Plan, why: &str, pushed: bool) -> Option<String> {
        let (named, more) = journal::named(plan.items.len(), |_| true);
        let mut draft = record_of(
            plan.op,
            plan.src_host.as_deref(),
            plan.dst_host.as_deref(),
            named.iter().map(|&i| {
                let (path, to) = &plan.items[i];
                (
                    path.as_path(),
                    to.as_deref(),
                    Some(why.to_string()),
                    Look::No,
                )
            }),
        );
        draft.entry.items_truncated = more;
        for item in &mut draft.entry.items {
            item.result = journal::PARTIAL.to_string();
        }
        if pushed {
            draft.entry.undo_id = Some(draft.entry.id.clone());
        }
        self.journal_record(draft)
    }

    /// hdir ends and the job `id` is still running.
    /// Whether it is in the journal.
    pub(super) fn journal_job_unheard(&mut self, id: JobId) -> bool {
        let plan = self.journal_job.take_if(|p| p.id == id);
        plan.is_some_and(|plan| self.journal_unknown(&plan, hdir_ended(), false).is_some())
    }

    /// What became of the delete `id` to the trash is not known.
    pub(super) fn journal_trash_unheard(&mut self, id: JobId, why: &str) {
        if let Ok(mut looked) = self.journal_trashed_before.lock() {
            looked.clear();
        }
        let Some(job) = self.queue.get(id) else {
            return;
        };
        let plan = Plan {
            id,
            op: Op::Trash,
            src_host: None,
            dst_host: None,
            items: job.meta.paths.iter().map(|p| (p.clone(), None)).collect(),
        };
        self.journal_unknown(&plan, why, false);
    }

    /// The trash took `results`; `made` are the entries it can restore.
    pub(super) fn journal_trashed(
        &mut self,
        results: &[(PathBuf, Result<(), String>)],
        made: &[crate::trash::TrashedItem],
    ) -> Option<String> {
        let looked = std::mem::take(&mut *self.journal_trashed_before.lock().ok()?);
        let (named, more) = journal::named(results.len(), |i| results[i].1.is_ok());
        let mut draft = record_of(
            Op::Trash,
            None,
            None,
            named.iter().map(|&i| {
                let (path, r) = &results[i];
                (path.as_path(), None, r.as_ref().err().cloned(), Look::No)
            }),
        );
        draft.entry.items_truncated = more;
        let entries = made_of(results, made);
        for (item, &i) in draft.entry.items.iter_mut().zip(&named) {
            let (path, made) = (&results[i].0, entries[i]);
            if let Some(seen) = looked.get(path) {
                (item.size, item.mtime) = (seen.size, seen.mtime);
                (item.dev, item.ino) = (seen.dev, seen.ino);
            }
            if let Some(made) = made {
                item.trash_id = (!made.id.is_empty()).then(|| journal::Stored::of(&made.id));
                item.trashed_at = (made.time_deleted != 0).then_some(made.time_deleted);
            }
        }
        if !made.is_empty() {
            draft.entry.undo_id = Some(draft.entry.id.clone());
        }
        self.journal_record(draft)
    }

    /// A rename of `from` to `to`, on `host` or here. `seen`: what is at
    /// `to` on the server.
    pub(super) fn journal_renamed(
        &mut self,
        host: Option<&str>,
        from: &Path,
        to: &Path,
        seen: Option<&Found>,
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
            identify(item, seen);
        }
        draft.entry.undo_id = Some(draft.entry.id.clone());
        self.journal_record(draft)
    }

    /// A batch rename of the `(old, new)` paths below `root`, all done.
    pub(super) fn journal_batch(
        &mut self,
        root: &Path,
        pairs: &[(PathBuf, PathBuf)],
    ) -> Option<String> {
        self.journal_batch_as(root, pairs, |pair| Some(pair.1.as_path()), "", true)
    }

    /// A batch rename of the `(old, new)` paths below `root`; `now`: where
    /// one is, if it is not where it was.
    fn journal_batch_as<'a>(
        &mut self,
        root: &Path,
        pairs: &'a [(PathBuf, PathBuf)],
        now: impl Fn(&'a (PathBuf, PathBuf)) -> Option<&'a Path>,
        failed: &str,
        pushed: bool,
    ) -> Option<String> {
        let done = |pair: &'a (PathBuf, PathBuf)| now(pair) == Some(pair.1.as_path());
        let (named, more) = journal::named(pairs.len(), |i| done(&pairs[i]));
        let mut draft = record_of(
            Op::BatchRename,
            None,
            None,
            named.iter().map(|&i| {
                let pair = &pairs[i];
                let look = now(pair).map_or(Look::No, |at| Look::At(at.to_path_buf()));
                let failed = (!done(pair)).then(|| failed.to_string());
                (pair.0.as_path(), None, failed, look)
            }),
        );
        draft.entry.items_truncated = more;
        draft.entry.src = Some(Place::new(None, root));
        for (item, &i) in draft.entry.items.iter_mut().zip(&named) {
            let pair = &pairs[i];
            let from = parent_of(&pair.0);
            item.dir = (from != root).then(|| journal::Stored::of(from));
            // (left half way, under a name nobody chose)
            if now(pair).is_some() && !done(pair) {
                item.result = journal::PARTIAL.to_string();
            }
            let to = now(pair).unwrap_or(&pair.1);
            item.to = Some(journal::Stored::of(name_of(to)));
        }
        if pushed {
            draft.entry.undo_id = Some(draft.entry.id.clone());
        }
        self.journal_record(draft)
    }

    /// A batch rename stopped. One that was all put back did nothing; what
    /// is left renamed is recorded, the rest as failed.
    pub(super) fn journal_batch_failed(
        &mut self,
        e: &crate::rename::BatchError,
        planned: &[(PathBuf, PathBuf)],
    ) {
        let moved: HashMap<&Path, &Path> = (e.moved.iter())
            .map(|(from, now)| (from.as_path(), now.as_path()))
            .collect();
        let Some(root) = planned.first().map(|(from, _)| parent_of(from)) else {
            return;
        };
        let now = |pair: &(PathBuf, PathBuf)| moved.get(pair.0.as_path()).copied();
        // (no undo op is pushed for it)
        self.journal_batch_as(root, planned, now, &e.message, false);
    }

    /// A folder or an empty file was made at `path`, on `host` or here.
    /// `seen`: what is there on the server.
    pub(super) fn journal_made(
        &mut self,
        op: Op,
        host: Option<&str>,
        path: &Path,
        seen: Option<&Found>,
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
        let mut item = Item::new(name_of(path), None);
        identify(&mut item, seen);
        draft.add(item, look);
        draft.entry.undo_id = Some(draft.entry.id.clone());
        self.journal_record(draft)
    }

    /// `paths` on the server `host` are to be deleted; `ends` is told what
    /// becomes of them.
    pub(super) fn journal_deleting(
        &mut self,
        host: &str,
        paths: &[PathBuf],
        ends: &Ends,
        one_by_one: bool,
    ) {
        self.journal_deleting = Some(Deleting {
            plan: Plan {
                id: 0,
                op: Op::Delete,
                src_host: Some(host.to_string()),
                dst_host: None,
                items: paths.iter().map(|p| (p.clone(), None)).collect(),
            },
            ends: Arc::clone(ends),
            one_by_one,
        });
    }

    /// The delete on the server ended.
    pub(super) fn journal_deleted(&mut self, failed: Option<&str>, cancelled: bool) {
        let Some(Deleting { plan, ends, .. }) = self.journal_deleting.take() else {
            return;
        };
        let why = match failed {
            _ if cancelled => t("취소함", "cancelled"),
            Some(e) => e,
            None => "",
        };
        let ends = ends.lock().map_or_else(|_| Vec::new(), |e| e.clone());
        self.journal_delete_of(&plan, &ends, why);
    }

    /// The delete on the server, if there is one, will not be heard of any
    /// more: what is known so far is recorded.
    pub(super) fn journal_delete_unheard(&mut self, why: &str) {
        let Some(deleting) = self.journal_deleting.take() else {
            return;
        };
        let Deleting { plan, ends, .. } = &deleting;
        // (a copy: the worker may still be writing to its own)
        let mut ends = ends.lock().map_or_else(|_| Vec::new(), |e| e.clone());
        match deleting.one_by_one {
            // the one after those told of is being worked on
            true => ends.push(End::Partly),
            // any of the others may be
            false => ends.resize(plan.items.len(), End::Partly),
        }
        self.journal_delete_of(plan, &ends, why);
    }

    /// Record the delete of `plan`: each item as its end says, and `why` for
    /// what is not gone.
    fn journal_delete_of(&mut self, plan: &Plan, ends: &[End], why: &str) {
        let end_of = |i: usize| ends.get(i).copied().unwrap_or(End::Left);
        let (named, more) = journal::named(plan.items.len(), |i| end_of(i) == End::Gone);
        let mut draft = record_of(
            Op::Delete,
            plan.src_host.as_deref(),
            None,
            named.iter().map(|&i| {
                let failed = (end_of(i) != End::Gone).then(|| why.to_string());
                (plan.items[i].0.as_path(), None, failed, Look::No)
            }),
        );
        draft.entry.items_truncated = more;
        for (item, &i) in draft.entry.items.iter_mut().zip(&named) {
            if end_of(i) == End::Partly {
                item.result = journal::PARTIAL.to_string();
            }
        }
        self.journal_record(draft);
    }

    /// `sudo` was run to delete `targets`; which are gone is looked up by the
    /// writer, and nothing is recorded when none is. `pushed`: an undo op is
    /// pushed and all went, so the record is sure to be written: its id.
    pub(super) fn journal_sudo_deleted(
        &mut self,
        targets: &[PathBuf],
        pushed: bool,
    ) -> Option<String> {
        if !self.journal_on() || targets.is_empty() {
            return None;
        }
        // (all of them: which are gone the writer finds out, and leaves out
        // the rest; a command line holds no more than a few thousand)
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
        let id = pushed.then(|| draft.entry.id.clone());
        draft.entry.undo_id = id.clone();
        self.journal_send(draft);
        id
    }

    /// Record the permission or owner change that ended, or that is not
    /// waited for.
    pub(super) fn journal_perm(&mut self) {
        let noted = self.perm_noted.lock().ok().and_then(|mut n| n.take());
        if let Some(draft) = noted {
            self.journal_record(draft);
        }
    }

    /// The trash view put items back; `seen`: [`look_at_restored`].
    pub(super) fn journal_restored(&mut self, result: &RestoreResult, seen: &[Item]) {
        let back = result.restored.iter().map(|p| (p, None));
        let taken = trash::collision_msg();
        let stayed = result.collisions.iter().map(|p| (p, Some(taken)));
        let all: Vec<_> = back.chain(stayed).collect();
        let (named, more) = journal::named(all.len(), |i| all[i].1.is_none());
        let mut draft = record_of(
            Op::Restore,
            None,
            None,
            named.iter().map(|&i| {
                let (path, failed) = all[i];
                (path.as_path(), None, failed.map(str::to_string), Look::No)
            }),
        );
        draft.entry.items_truncated = more;
        // (what is back stands first, in the order of `seen`)
        for (item, &i) in draft.entry.items.iter_mut().zip(&named) {
            if let Some(seen) = seen.get(i) {
                (item.size, item.mtime) = (seen.size, seen.mtime);
                (item.dev, item.ino) = (seen.dev, seen.ino);
                (item.files, item.bytes) = (seen.files, seen.bytes);
            }
        }
        self.journal_record(draft);
    }

    /// The trash view deleted for good, or may have.
    pub(super) fn journal_purged(&mut self, report: &PurgeReport) {
        let (named, more) = journal::named(report.tried.len(), |_| true);
        let mut draft = record_of(
            Op::Purge,
            None,
            None,
            named.iter().map(|&i| {
                let path = report.tried[i].as_path();
                (path, None, report.error.clone(), Look::No)
            }),
        );
        draft.entry.items_truncated = more;
        // (how far it came is not known)
        if report.error.is_some() {
            for item in &mut draft.entry.items {
                item.result = journal::PARTIAL.to_string();
            }
        }
        self.journal_record(draft);
    }

    // ---- the window ----

    /// The window over the panels, or close it.
    pub(super) fn toggle_journal(&mut self) {
        if self.tool_toggles(Kind::Journal) {
            return;
        }
        self.status = None;
        self.close_tools();
        let mut pane = JournalPane::new(self.config_dir.clone(), Arc::clone(&self.journal_threads));
        pane.trash_view = self.trash.supports_view();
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
            Outcome::Undo(id) => self.ask_undo_record(id),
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
            Goto::Unknown => {
                self.status = Some(
                    t(
                        "기록만으로는 어디인지 알 수 없음",
                        "The record does not say where it is",
                    )
                    .into(),
                );
            }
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
                self.goto_remote_entry(session, dir, name);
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
        let asked = self.tick_undo_preview();
        let Some(pane) = self.journal_win.as_mut() else {
            return asked;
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
        asked || changed || again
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
