//! Background copy/move worker so the UI thread never blocks.

use crate::coalesce;
use crate::fs_ops::{self, ConflictAction, OpControl, OpOutcome, OpReport};
use crate::job_window::{Mark, Sink};
use crate::tasks;
use crate::transfer::{self, TransferCtl, TransferSpec};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
    /// Delete for good, skipping the trash ([`JobHandle::spawn_delete`]).
    Delete,
}

/// What a delete job deletes: the exact items the user confirmed.
#[derive(Debug, Clone)]
pub struct DeleteSpec {
    pub targets: Vec<crate::permdel::Target>,
    /// The home folder, which (and what holds it) is never deleted.
    pub home: Option<PathBuf>,
    /// The system's folders ([`crate::permdel::system_folders`]), never deleted.
    pub system: Vec<PathBuf>,
    /// What earlier jobs that did not finish worked on (see
    /// [`crate::tasks::Queue::blockers`]): a target there is left alone.
    pub blockers: crate::tasks::Blockers,
    /// Those of the targets that a cleanup scan offered: each is checked
    /// against it right before it goes, as before a move to the trash.
    pub recheck: Vec<crate::cleanup::Candidate>,
}

#[derive(Debug, Clone)]
pub struct JobSpec {
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub dest_dir: PathBuf,
}

/// Sources that go into one folder; a batch job runs several of them as ONE
/// job (one progress, one conflict policy: "overwrite all" lasts to the end).
#[derive(Debug, Clone)]
pub struct CopyBatch {
    pub sources: Vec<PathBuf>,
    pub dest_dir: PathBuf,
    /// What the compare saw of each source (same order); empty: not checked.
    pub checks: Vec<Check>,
}

/// What an entry looked like when it was compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    /// A file: its size and modified time.
    File(u64, Option<std::time::SystemTime>),
    Dir,
    Link,
}

impl Seen {
    pub fn of(e: &crate::dircmp::Entry) -> Seen {
        match e.kind {
            crate::dircmp::Kind::File => Seen::File(e.size, e.mtime),
            crate::dircmp::Kind::Dir => Seen::Dir,
            crate::dircmp::Kind::Link(_) => Seen::Link,
        }
    }

    /// What `path` is now (not following links); `None` when it is not there.
    pub fn now(path: &Path) -> Option<Seen> {
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(if m.file_type().is_symlink() {
            Seen::Link
        } else if m.is_dir() {
            Seen::Dir
        } else {
            Seen::File(m.len(), m.modified().ok())
        })
    }
}

/// What a copy expects to find before it runs: the source as compared, and
/// the file it replaces (or nothing there).
#[derive(Debug, Clone)]
pub struct Check {
    pub src: Seen,
    /// The counterpart the compare saw (the file this copy replaces, as the
    /// destination side spells it), and what it looked like.
    pub dst: PathBuf,
    pub dst_seen: Option<Seen>,
    /// Where the copy really writes: the destination folder and the SOURCE's
    /// name. It is `dst` unless the two sides spell the name differently.
    pub landing: PathBuf,
}

impl Check {
    fn holds(&self, source: &Path) -> bool {
        Seen::now(source).as_ref() == Some(&self.src)
            && Seen::now(&self.dst) == self.dst_seen
            // a counterpart spelled another way is only the target when the
            // landing name leads to it (a case-blind volume): on any other
            // the copy would make a second file or replace one never listed
            && (self.landing == self.dst || Seen::now(&self.landing) == self.dst_seen)
    }
}

// (`Finished` comes once a job: its size is nothing to box for)
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum JobEvent {
    Started {
        totals: fs_ops::Totals,
    },
    Progress {
        files_done: u64,
        bytes_done: u64,
        current: PathBuf,
        /// Entries removed so far inside `current`, a folder being deleted
        /// for good.
        inside: u64,
    },
    /// What was copied is being made permanent (`true`), or is (`false`).
    /// The counts are those reached, which throttling may have held back.
    Flushing {
        on: bool,
        files_done: u64,
        bytes_done: u64,
    },
    /// See [`OpControl::on_deleting`].
    Deleting {
        progress: Option<(usize, usize)>,
    },
    /// Worker is blocked until [`JobHandle::answer`] (or cancel).
    Conflict {
        dest: PathBuf,
    },
    /// An extraction of this many bytes waits for [`JobHandle::answer`]
    /// (`Overwrite` = go on, anything else stops it).
    Large {
        bytes: u64,
    },
    /// The report's `outcome` says how the job ended.
    Finished {
        report: OpReport,
    },
}

pub type JobOutcome = OpOutcome;

/// What a newer event makes outdated: the latest progress, and of the flush
/// the latest start and the latest end (so a flush that came and went while
/// nobody read is still told). A question and the end are always kept.
fn superseded(ev: &JobEvent) -> Option<u64> {
    match ev {
        JobEvent::Progress { .. } => Some(0),
        JobEvent::Flushing { on, .. } => Some(1 + u64::from(*on)),
        JobEvent::Deleting { .. } => Some(3),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAnswer {
    Overwrite,
    Skip,
    OverwriteAll,
    SkipAll,
    Cancel,
}

/// Remembers "all" answers for the rest of a job.
#[derive(Debug, Default)]
pub struct ConflictPolicy {
    remembered: Option<ConflictAction>,
}

impl ConflictPolicy {
    pub fn decide(&mut self, answer: ConflictAnswer) -> ConflictAction {
        match answer {
            ConflictAnswer::Overwrite => ConflictAction::Overwrite,
            ConflictAnswer::Skip => ConflictAction::Skip,
            ConflictAnswer::Cancel => ConflictAction::Cancel,
            ConflictAnswer::OverwriteAll => {
                self.remembered = Some(ConflictAction::Overwrite);
                ConflictAction::Overwrite
            }
            ConflictAnswer::SkipAll => {
                self.remembered = Some(ConflictAction::Skip);
                ConflictAction::Skip
            }
        }
    }

    pub fn remembered(&self) -> Option<ConflictAction> {
        self.remembered
    }
}

struct Worker {
    events: coalesce::Sender<JobEvent>,
    answers: Receiver<ConflictAnswer>,
    cancel: Arc<AtomicBool>,
    finder: Arc<crate::trash::Watch>,
    policy: ConflictPolicy,
    files_done: u64,
    bytes_done: u64,
    /// Move jobs report progress per top-level item instead of per file.
    by_items: bool,
    current: PathBuf,
    /// See [`JobEvent::Progress`].
    inside: u64,
    last_sent: Instant,
    /// Least time between two throttled progress events.
    interval: Duration,
    /// Test hook: invoked after every copied chunk, on the worker thread.
    on_chunk: Option<ChunkHook>,
    /// What the job window lists.
    lines: Sink,
}

/// Callback run on the worker thread after each copied chunk (used to make tests deterministic).
pub type ChunkHook = Arc<dyn Fn(&Path) + Send + Sync>;

impl Worker {
    /// Send at most one progress event per [`PROGRESS_INTERVAL`]; `run` always sends the final state.
    fn send_progress_throttled(&mut self) {
        if self.last_sent.elapsed() >= self.interval {
            self.send_progress();
        }
    }

    fn send_progress(&mut self) {
        self.last_sent = Instant::now();
        let _ = self.events.send(JobEvent::Progress {
            files_done: self.files_done,
            bytes_done: self.bytes_done,
            current: self.current.clone(),
            inside: self.inside,
        });
    }
}

impl OpControl for Worker {
    fn stop_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.cancel))
    }

    fn on_progress(&mut self, delta: u64, current: &Path) {
        if let Some(hook) = &self.on_chunk {
            hook(current);
        }
        let first = self.bytes_done == 0;
        self.bytes_done += delta;
        if self.current != current {
            self.current = current.to_path_buf();
        }
        if first {
            self.send_progress();
        } else {
            self.send_progress_throttled();
        }
    }

    fn on_file_done(&mut self, path: &Path) {
        if !self.by_items {
            self.files_done += 1;
        }
        self.current = path.to_path_buf();
        self.lines.push(Mark::Done, path);
        self.send_progress_throttled();
    }

    fn on_line(&mut self, mark: Mark, path: &Path) {
        self.lines.push(mark, path);
        // a job that only skips reports no other progress
        self.send_progress_throttled();
    }

    fn on_item_done(&mut self, src: &Path) {
        if self.by_items {
            self.files_done += 1;
            self.current = src.to_path_buf();
            self.send_progress_throttled();
        }
    }

    fn on_deleting(&mut self, progress: Option<(usize, usize)>) {
        let _ = self.events.send(JobEvent::Deleting { progress });
    }

    fn on_flushing(&mut self, on: bool) {
        let _ = self.events.send(JobEvent::Flushing {
            on,
            files_done: self.files_done,
            bytes_done: self.bytes_done,
        });
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn on_conflict(&mut self, dest: &Path) -> ConflictAction {
        if let Some(a) = self.policy.remembered() {
            return a;
        }
        let _ = self.events.send(JobEvent::Conflict {
            dest: dest.to_path_buf(),
        });
        loop {
            match self.answers.recv_timeout(POLL) {
                Ok(a) => return self.policy.decide(a),
                Err(RecvTimeoutError::Timeout) => {
                    if self.is_cancelled() {
                        return ConflictAction::Cancel;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return ConflictAction::Cancel,
            }
        }
    }
}

impl TransferCtl for Worker {
    fn started(&mut self, totals: fs_ops::Totals) {
        let _ = self.events.send(JobEvent::Started { totals });
    }
    fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }
    fn finder(&self) -> &crate::trash::Watch {
        &self.finder
    }
}

fn run(spec: &JobSpec, w: &mut Worker) -> OpReport {
    // Checked here (not on the UI thread): the path may sit on a slow mount.
    if !spec.dest_dir.is_dir() {
        return OpReport::failed(crate::i18n::t(
            "대상 폴더 없음",
            "Destination folder missing",
        ));
    }
    let totals = match spec.kind {
        JobKind::Delete => return OpReport::failed("not a transfer"),
        // Moves are renames: progress by top-level item, no deep walk.
        JobKind::Move => fs_ops::Totals {
            files: spec.sources.len() as u64,
            bytes: 0,
        },
        JobKind::Copy => {
            let cancel = Arc::clone(&w.cancel);
            let stop = move || cancel.load(Ordering::Relaxed);
            match fs_ops::measure_cancellable(&spec.sources, &stop) {
                Ok(Some(t)) => t,
                Ok(None) => {
                    return OpReport {
                        outcome: OpOutcome::Cancelled,
                        ..OpReport::failed("")
                    };
                }
                Err(e) => return OpReport::failed(e.to_string()),
            }
        }
    };
    let _ = w.events.send(JobEvent::Started { totals });
    let report = match spec.kind {
        JobKind::Copy => fs_ops::copy_items(&spec.sources, &spec.dest_dir, w),
        JobKind::Move => fs_ops::move_items(&spec.sources, &spec.dest_dir, w),
        JobKind::Delete => return OpReport::failed("not a transfer"),
    };
    match report.outcome {
        OpOutcome::Done => {
            // Renames report no per-byte progress; show completion.
            w.files_done = w.files_done.max(totals.files);
            w.bytes_done = w.bytes_done.max(totals.bytes);
            w.send_progress();
        }
        OpOutcome::Cancelled | OpOutcome::Failed(_) => w.send_progress(),
    }
    report
}

/// The job window's mark for how a permanently deleted item ended.
fn delete_mark(ended: crate::permdel::Ended) -> Mark {
    match ended {
        crate::permdel::Ended::Gone => Mark::Done,
        crate::permdel::Ended::Failed => Mark::Failed,
        // the person's own cancel: not counted among the failures
        crate::permdel::Ended::Partly => Mark::Skipped,
    }
}

/// The delete job's report: `copied` deleted items, `done_sources` their
/// paths, `skipped` items a cancel left (never started, or a folder stopped
/// part way), and one
/// `warnings` entry (`name: reason`) per item that was not deleted (but none
/// for a folder a cancel stopped part way: it counts in `skipped` and
/// `partial`). The outcome is `Cancelled` or `Done`, which is also the case when some failed.
fn run_delete(spec: &DeleteSpec, w: &mut Worker, before: Option<&ChunkHook>) -> OpReport {
    let _ = w.events.send(JobEvent::Started {
        totals: fs_ops::Totals {
            files: spec.targets.len() as u64,
            bytes: 0,
        },
    });
    let cancel = Arc::clone(&w.cancel);
    let stop = move || cancel.load(Ordering::Relaxed);
    // links and `..` are resolved here, off the UI thread
    let paths: Vec<PathBuf> = spec.targets.iter().map(|t| t.path.clone()).collect();
    let held = spec.blockers.stops(&paths);
    let lines = w.lines.clone();
    let mut checker = crate::cleanup::Rechecker::default();
    let cancelled = Arc::clone(&w.cancel);
    // both callbacks tell the window how far it is
    let shared = std::cell::RefCell::new(&mut *w);
    let done = crate::permdel::delete_all_held(
        &spec.targets,
        spec.home.as_deref(),
        &spec.system,
        &held,
        &stop,
        &mut |i, path| {
            if let Some(hook) = before {
                hook(path);
            }
            let mut w = shared.borrow_mut();
            w.files_done = i as u64;
            w.current = path.to_path_buf();
            w.inside = 0;
            w.send_progress_throttled();
        },
        &mut |n| {
            let mut w = shared.borrow_mut();
            w.inside = n;
            w.send_progress_throttled();
        },
        &mut |path, ended| lines.push(delete_mark(ended), path),
        &mut |path| {
            let offered = spec.recheck.iter().find(|c| c.path == path)?;
            let stale = checker.recheck(offered, &cancelled).err()?;
            Some(stale.text().to_string())
        },
    );
    w.files_done = (done.deleted.len() + done.failed.len()) as u64;
    w.inside = 0;
    w.send_progress();
    let mut report = OpReport::failed("");
    report.outcome = if done.cancelled {
        OpOutcome::Cancelled
    } else {
        OpOutcome::Done
    };
    report.copied = done.deleted.len();
    report.skipped = done.untouched;
    report.partial = done.partial;
    report.tops.partly = done.partly;
    // the items share one folder, so the name says which; the reason follows
    report.warnings = done
        .failed
        .iter()
        .map(|(path, why)| {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            match done.inside.iter().find(|(item, _)| item == path) {
                Some((_, inside)) => {
                    let inside = Path::new(&name).join(inside);
                    format!("{}: {why}", inside.display())
                }
                None => format!("{name}: {why}"),
            }
        })
        .collect();
    // the records are those of the question the person answered
    // (not for a cleanup: that delete would not check the items again)
    if !done.denied.is_empty() && !done.cancelled && spec.recheck.is_empty() {
        let (sudo, exe, shared) = crate::sudo_delete::tools();
        report.denied = Some(Box::new(crate::sudo_delete::Denied {
            targets: spec
                .targets
                .iter()
                .filter(|t| done.denied.contains(&t.path))
                .cloned()
                .collect(),
            partly: done.denied_partly,
            sudo,
            exe,
            shared,
        }));
    }
    report.done_sources = done.deleted;
    report
}

/// `(deleted, failed, left by a cancel)` of a delete job's report.
pub fn delete_counts(report: &OpReport) -> (usize, usize, usize) {
    (report.copied, report.warnings.len(), report.skipped)
}

fn run_batches(batches: &[CopyBatch], w: &mut Worker, before: Option<&ChunkHook>) -> OpReport {
    let cancelled = |w: &Worker| w.cancel.load(Ordering::Relaxed);
    let stopped = |changed| OpReport {
        outcome: OpOutcome::Cancelled,
        changed,
        ..OpReport::failed("")
    };
    // What changed since the compare is left out, before anything is
    // measured or copied: a source that is gone is no reason to give up.
    let mut changed = 0;
    let mut left: Vec<String> = Vec::new();
    let mut live: Vec<CopyBatch> = Vec::new();
    for b in batches {
        if b.checks.is_empty() {
            live.push(b.clone());
            continue;
        }
        let mut keep = CopyBatch {
            sources: Vec::new(),
            dest_dir: b.dest_dir.clone(),
            checks: Vec::new(),
        };
        for (src, check) in b.sources.iter().zip(&b.checks) {
            if cancelled(w) {
                return stopped(changed);
            }
            if check.holds(src) {
                keep.sources.push(src.clone());
                keep.checks.push(check.clone());
            } else {
                changed += 1;
                w.on_line(Mark::Skipped, src);
                note_left(&mut left, changed_row(src));
            }
        }
        if !keep.sources.is_empty() {
            live.push(keep);
        }
    }
    // measured source by source: one that cannot be (unreadable, gone) is
    // left out and reported, the rest go on
    let cancel = Arc::clone(&w.cancel);
    let stop = move || cancel.load(Ordering::Relaxed);
    let mut totals = fs_ops::Totals { files: 0, bytes: 0 };
    let mut unmeasured: Vec<String> = Vec::new();
    // what each kept source adds to the totals, for the ones skipped later
    let mut sizes: Vec<Vec<fs_ops::Totals>> = Vec::new();
    for b in &mut live {
        let mut keep: Vec<(PathBuf, Option<Check>)> = Vec::new();
        let mut own: Vec<fs_ops::Totals> = Vec::new();
        for (k, src) in b.sources.iter().enumerate() {
            match fs_ops::measure_cancellable(std::slice::from_ref(src), &stop) {
                Ok(Some(t)) => {
                    totals.files += t.files;
                    totals.bytes += t.bytes;
                    keep.push((src.clone(), b.checks.get(k).cloned()));
                    own.push(t);
                }
                Ok(None) => return stopped(changed),
                Err(e) => {
                    w.on_line(Mark::Failed, src);
                    unmeasured.push(format!("{}: {e}", crate::platform::shown(src)));
                }
            }
        }
        sizes.push(own);
        b.sources = keep.iter().map(|(p, _)| p.clone()).collect();
        b.checks = keep.into_iter().filter_map(|(_, c)| c).collect();
    }
    let _ = w.events.send(JobEvent::Started { totals });
    let mut total = OpReport {
        outcome: OpOutcome::Done,
        changed,
        unfinished: left,
        skipped: unmeasured.len(),
        warnings: unmeasured,
        ..OpReport::failed("")
    };
    // a batch that fails does not stop the others; the first failure is
    // reported at the end, a cancel stops everything
    let mut failures: Vec<String> = Vec::new();
    // one flush for the whole job, not one per source
    let mut run = fs_ops::CopyRun::default();
    'batches: for (bi, b) in live.iter().enumerate() {
        if b.sources.is_empty() {
            continue; // nothing left to copy there: its folder does not matter
        }
        // checked here (not on the UI thread): a path may sit on a slow mount
        if !b.dest_dir.is_dir() {
            failures.push(crate::tr!(
                "대상 폴더 없음: {}",
                "Destination folder missing: {}",
                crate::platform::shown(&b.dest_dir)
            ));
            continue;
        }
        for (k, src) in b.sources.iter().enumerate() {
            if let Some(hook) = before {
                hook(src);
            }
            if cancelled(w) {
                total.outcome = OpOutcome::Cancelled;
                break 'batches;
            }
            // again right before this copy: "overwrite all" must not carry
            // over to what changed meanwhile
            if let Some(check) = b.checks.get(k)
                && !check.holds(src)
            {
                total.changed += 1;
                w.on_line(Mark::Skipped, src);
                note_left(&mut total.unfinished, changed_row(src));
                // counted as done, so the progress still reaches its total
                if let Some(t) = sizes.get(bi).and_then(|v| v.get(k)) {
                    w.files_done += t.files;
                    w.bytes_done += t.bytes;
                }
                continue;
            }
            let r = run.copy(std::slice::from_ref(src), &b.dest_dir, w);
            total.moved.extend(r.moved);
            total.marks.extend(r.marks);
            total.overwritten += r.overwritten;
            total.skipped += r.skipped;
            total.copied += r.copied;
            total.partial += r.partial;
            total.removed_dirs.extend(r.removed_dirs);
            total.warnings.extend(r.warnings);
            total.not_on_disk |= r.not_on_disk;
            total.done_sources.extend(r.done_sources);
            total.tops.extend(r.tops);
            for line in r.unfinished {
                note_left(&mut total.unfinished, line);
            }
            match r.outcome {
                OpOutcome::Done => {}
                OpOutcome::Cancelled => {
                    total.outcome = OpOutcome::Cancelled;
                    break 'batches;
                }
                OpOutcome::Failed(msg) => failures.push(msg),
            }
        }
    }
    if total.outcome == OpOutcome::Done && !failures.is_empty() {
        let mut msg = failures[0].clone();
        if msg.is_empty() {
            msg = crate::i18n::t("복사하지 못함", "Could not copy").to_string();
        }
        if failures.len() > 1 {
            msg.push_str(&crate::tr!(
                " (외 {}곳 실패)",
                " ({} more failed)",
                failures.len() - 1
            ));
        }
        total.outcome = OpOutcome::Failed(msg);
    }
    run.finish(&mut total, w);
    w.send_progress();
    total
}

/// What an extraction takes out of the archive.
#[derive(Debug, Clone)]
pub enum Take {
    /// `names` of folder `inner` (recursively), picked in the panel.
    Names {
        inner: Vec<String>,
        names: Vec<String>,
        /// The panel folder they were picked in (the archive's own path
        /// plus the folders in it): finished ones are reported as paths
        /// there.
        src_cwd: PathBuf,
    },
    /// All of it, into a folder that is made when it is missing.
    Whole,
}

/// What to take out of an archive into `dest_dir`.
#[derive(Debug, Clone)]
pub struct ExtractSpec {
    pub session: Arc<crate::archive_io::ArchiveSession>,
    pub take: Take,
    pub dest_dir: PathBuf,
    /// An extraction of at least this many bytes asks first.
    pub ask_bytes: u64,
}

impl Worker {
    /// Whether to start: a big extraction asks first.
    fn go_on(&mut self, plan: &crate::archive::Plan, ask_bytes: u64) -> bool {
        plan.overflow || plan.bytes < ask_bytes || self.confirm_large(plan.bytes)
    }

    fn write_plan(
        &mut self,
        spec: &ExtractSpec,
        plan: &crate::archive::Plan,
        made: bool,
        limits: &crate::archive_io::Limits,
    ) -> OpReport {
        let _ = self.events.send(JobEvent::Started {
            totals: fs_ops::Totals {
                files: plan.files,
                bytes: plan.bytes,
            },
        });
        let (path, kind) = (&spec.session.path, spec.session.kind);
        crate::archive_io::extract(path, kind, plan, &spec.dest_dir, made, self, limits)
    }

    /// Ask the UI whether to go on with a big extraction; false on "no" or
    /// a cancel.
    fn confirm_large(&mut self, bytes: u64) -> bool {
        let _ = self.events.send(JobEvent::Large { bytes });
        loop {
            match self.answers.recv_timeout(POLL) {
                Ok(a) => return a == ConflictAnswer::Overwrite,
                Err(RecvTimeoutError::Timeout) => {
                    if self.is_cancelled() {
                        return false;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}

fn run_extract(spec: &ExtractSpec, w: &mut Worker) -> OpReport {
    let index = match spec.session.index() {
        Ok(i) => i,
        Err(e) => return OpReport::failed(e),
    };
    match &spec.take {
        Take::Names {
            inner,
            names,
            src_cwd,
        } => {
            let plan = crate::archive::plan_extract(&index, inner, names, cfg!(windows));
            if !w.go_on(&plan, spec.ask_bytes) {
                return cancelled();
            }
            let limits = room_at(&spec.dest_dir);
            let mut report = w.write_plan(spec, &plan, false, &limits);
            report.done_sources = report
                .done_sources
                .iter()
                .map(|p| src_cwd.join(p))
                .collect();
            w.send_progress();
            report
        }
        Take::Whole => unpack_whole(spec, &index, w),
    }
}

fn cancelled() -> OpReport {
    OpReport {
        outcome: OpOutcome::Cancelled,
        ..OpReport::failed("")
    }
}

/// The limits of an extraction into a folder on the disk of `folder`.
fn room_at(folder: &Path) -> crate::archive_io::Limits {
    crate::archive_io::Limits {
        free_bytes: crate::platform::disk_space(folder).map(|(free, _)| free),
        ..crate::archive_io::Limits::default()
    }
}

/// Whether `dest` is there as a folder; an error when it cannot become one.
/// Only its last part is ever made: a typing error makes no tree.
fn folder_there(dest: &Path) -> Result<bool, String> {
    let in_the_way = || {
        crate::tr!(
            "폴더가 아닌 것이 그 이름으로 있음: {}",
            "Something that is not a folder is in the way: {}",
            crate::platform::shown(dest)
        )
    };
    match std::fs::metadata(dest) {
        Ok(m) if m.is_dir() => return Ok(true),
        Ok(_) => return Err(in_the_way()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("{}: {e}", crate::platform::shown(dest)));
        }
        // a link that leads nowhere
        Err(_) if std::fs::symlink_metadata(dest).is_ok() => return Err(in_the_way()),
        Err(_) => {}
    }
    match dest.parent() {
        Some(parent) if parent.is_dir() => Ok(false),
        parent => Err(crate::tr!(
            "상위 폴더가 없어 만들 수 없음: {}",
            "Cannot make the folder, its parent is missing: {}",
            crate::platform::shown(parent.unwrap_or(dest))
        )),
    }
}

/// What the index left out of a whole unpack: said, so that it does not end
/// "done" without them.
fn left_out(index: &crate::archive::Index) -> Vec<String> {
    let mut out = Vec::new();
    if index.unsafe_skipped > 0 {
        out.push(crate::tr!(
            "안전하지 않은 경로의 항목 {}개는 풀지 않음",
            "{} entries with unsafe paths are not unpacked",
            index.unsafe_skipped
        ));
    }
    if index.truncated {
        out.push(
            crate::i18n::t(
                "압축 파일이 너무 커서 일부만 풂",
                "The archive is too big: only part of it is unpacked",
            )
            .into(),
        );
    }
    if index.lost {
        out.push(
            crate::i18n::t(
                "이름이 겹치는 항목은 하나만 풂",
                "Of entries with one name only one is unpacked",
            )
            .into(),
        );
    }
    out
}

/// [`Take::Whole`]: nothing is made until it is known that it can start.
fn unpack_whole(spec: &ExtractSpec, index: &crate::archive::Index, w: &mut Worker) -> OpReport {
    let archive = &spec.session.path;
    let dest = &spec.dest_dir;
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let stem = crate::archive::unpack_stem(&name(archive), cfg!(windows));
    // what is written, and whether that is the archive's own empty folder:
    // the destination itself
    let choose = |there: bool| {
        let (inner, names) = crate::archive::whole_top(index, &name(dest), &stem, !there);
        let plan = crate::archive::plan_extract(index, &inner, &names, cfg!(windows));
        (plan, names.is_empty() && !inner.is_empty())
    };
    let mut there = match folder_there(dest) {
        Ok(t) => t,
        Err(why) => return OpReport::failed(why),
    };
    let (mut plan, mut empty_folder) = choose(there);
    let left = left_out(index);
    if plan.items.is_empty() && plan.refused.is_empty() && !empty_folder {
        return OpReport::failed(left.first().cloned().unwrap_or_else(|| {
            crate::i18n::t("비어 있는 압축 파일", "The archive is empty").into()
        }));
    }
    if !w.go_on(&plan, spec.ask_bytes) {
        return cancelled();
    }
    // the question may have waited for long: the folder can be there by now,
    // with files of its own, or be gone
    match folder_there(dest) {
        Ok(now) if now != there => {
            there = now;
            (plan, empty_folder) = choose(there);
        }
        Ok(_) => {}
        Err(why) => return OpReport::failed(why),
    }
    let disk = match dest.parent() {
        Some(parent) if !there => parent,
        _ => dest.as_path(),
    };
    let limits = room_at(disk);
    if let Err(why) = crate::archive_io::check_room(&plan, &limits) {
        return OpReport::failed(why);
    }
    let made = !there;
    if made && let Err(e) = crate::archive_io::make_dir_safely(dest) {
        return OpReport::failed(format!("{}: {e}", crate::platform::shown(dest)));
    }
    let mut report = w.write_plan(spec, &plan, made, &limits);
    report.skipped += left.len();
    report.warnings.extend(left);
    let whole = report.outcome == OpOutcome::Done && report.skipped == 0 && report.partial == 0;
    // what this job made and left empty goes; never more than that
    if made && !(empty_folder && whole) {
        let _ = std::fs::remove_dir(dest);
    }
    report.done_sources = if whole {
        vec![archive.clone()]
    } else {
        Vec::new()
    };
    w.send_progress();
    report
}

/// `spec` without the sources that are not what they were (see
/// [`tasks::changed_since`]), and those with the reason.
fn drop_changed(
    mut spec: JobSpec,
    expect: &[(PathBuf, tasks::SrcKind)],
) -> (JobSpec, Vec<(PathBuf, String)>) {
    let gone = tasks::changed_since(expect);
    let gone_set: std::collections::HashSet<&PathBuf> = gone.iter().map(|(p, _)| p).collect();
    spec.sources.retain(|s| !gone_set.contains(s));
    (spec, gone)
}

/// Every source changed: nothing runs.
fn all_changed(gone: &[(PathBuf, String)]) -> OpReport {
    let first = gone
        .first()
        .map_or_else(String::new, |(_, why)| why.clone());
    OpReport::failed(first)
}

/// Say what was left out, so a job that ends "done" does not hide it.
fn note_changed(report: &mut OpReport, gone: Vec<(PathBuf, String)>) {
    report.skipped += gone.len();
    report.warnings.extend(gone.into_iter().map(|(_, why)| why));
}

/// What the report of a worker that died says: how far it came is not known.
pub const DIED: &str = "worker panicked";

pub struct JobHandle {
    events: coalesce::Receiver<JobEvent>,
    answers: Sender<ConflictAnswer>,
    cancel: Arc<AtomicBool>,
    finder: Arc<crate::trash::Watch>,
    thread: JoinHandle<()>,
    lines: Sink,
}

impl JobHandle {
    pub fn spawn(spec: JobSpec) -> JobHandle {
        Self::spawn_with(spec, None)
    }

    /// Like [`spawn`](Self::spawn) with an optional per-chunk hook (for deterministic tests).
    pub fn spawn_with(spec: JobSpec, on_chunk: Option<ChunkHook>) -> JobHandle {
        let by_items = spec.kind == JobKind::Move;
        Self::spawn_worker(by_items, on_chunk, move |w| run(&spec, w))
    }

    #[cfg(test)]
    fn spawn_every(spec: JobSpec, interval: Duration) -> JobHandle {
        let by_items = spec.kind == JobKind::Move;
        Self::spawn_worker_every(by_items, None, interval, move |w| run(&spec, w))
    }

    /// [`spawn`](Self::spawn) for a job that waited in the line: first looks
    /// again at what each source is. One that is gone or became something
    /// else (a folder where a file was) is left alone and reported; the rest
    /// go on.
    pub fn spawn_checked(spec: JobSpec, expect: Vec<(PathBuf, tasks::SrcKind)>) -> JobHandle {
        let by_items = spec.kind == JobKind::Move;
        Self::spawn_worker(by_items, None, move |w| {
            let (spec, gone) = drop_changed(spec, &expect);
            if spec.sources.is_empty() {
                return all_changed(&gone);
            }
            for (path, _) in &gone {
                w.on_line(Mark::Skipped, path);
            }
            let mut report = run(&spec, w);
            note_changed(&mut report, gone);
            report
        })
    }

    /// [`spawn_transfer`](Self::spawn_transfer) that first checks the local
    /// sources like [`spawn_checked`](Self::spawn_checked).
    /// With `noted`, what arrived on a server is then looked at, for the
    /// journal ([`transfer::note_landed`]).
    pub fn spawn_transfer_checked(
        spec: TransferSpec,
        expect: Vec<(PathBuf, tasks::SrcKind)>,
        noted: bool,
    ) -> JobHandle {
        Self::spawn_worker(true, None, move |w| {
            let gone = tasks::changed_since(&expect);
            let mut spec = spec;
            spec.names
                .retain(|n| !gone.iter().any(|(p, _)| p == &spec.src_dir.join(n)));
            if spec.names.is_empty() && !gone.is_empty() {
                return all_changed(&gone);
            }
            for (path, _) in &gone {
                w.on_line(Mark::Skipped, path);
            }
            let left = match noted {
                true => transfer::note_leaving(&spec, &w.cancel),
                false => transfer::Leaving::default(),
            };
            let mut report = transfer::run(&spec, w);
            w.send_progress();
            if noted {
                transfer::note_landed(&spec, &mut report, &left, &w.cancel);
            }
            note_changed(&mut report, gone);
            report
        })
    }

    /// Copy every batch into its own folder as one job. Stops at the first
    /// batch that fails or is cancelled; the report adds up what was done.
    pub fn spawn_batches(batches: Vec<CopyBatch>) -> JobHandle {
        Self::spawn_worker(false, None, move |w| run_batches(&batches, w, None))
    }

    /// [`spawn_batches`](Self::spawn_batches) with a hook called with each
    /// source just before it is checked (for deterministic tests).
    #[cfg(test)]
    pub fn spawn_batches_hooked(batches: Vec<CopyBatch>, hook: ChunkHook) -> JobHandle {
        Self::spawn_worker(false, None, move |w| run_batches(&batches, w, Some(&hook)))
    }

    /// Copy / move with a remote side ([`transfer::run`]); progress is per item.
    pub fn spawn_transfer(spec: TransferSpec) -> JobHandle {
        Self::spawn_worker(true, None, move |w| {
            let report = transfer::run(&spec, w);
            w.send_progress();
            report
        })
    }

    /// Delete `spec.targets` for good ([`crate::permdel::delete_all`]) on a
    /// worker. Progress is per top-level item; Esc ([`cancel`](Self::cancel))
    /// stops before the next one. See [`run_delete`] for the report.
    pub fn spawn_delete(spec: DeleteSpec) -> JobHandle {
        Self::spawn_delete_with(spec, None)
    }

    /// [`spawn_delete`](Self::spawn_delete) with a hook called on the worker
    /// with each item just before it is handled (for deterministic tests).
    pub fn spawn_delete_with(spec: DeleteSpec, before: Option<ChunkHook>) -> JobHandle {
        Self::spawn_worker(true, None, move |w| run_delete(&spec, w, before.as_ref()))
    }

    /// Copy out of an archive ([`crate::archive_io::extract`]).
    pub fn spawn_extract(spec: ExtractSpec) -> JobHandle {
        Self::spawn_worker(false, None, move |w| run_extract(&spec, w))
    }

    fn spawn_worker(
        by_items: bool,
        on_chunk: Option<ChunkHook>,
        job: impl FnOnce(&mut Worker) -> OpReport + Send + 'static,
    ) -> JobHandle {
        Self::spawn_worker_every(by_items, on_chunk, PROGRESS_INTERVAL, job)
    }

    /// [`spawn_worker`](Self::spawn_worker) with its own progress interval
    /// (tests give a huge one, so how many events come does not depend on
    /// how fast the machine is).
    fn spawn_worker_every(
        by_items: bool,
        on_chunk: Option<ChunkHook>,
        interval: Duration,
        job: impl FnOnce(&mut Worker) -> OpReport + Send + 'static,
    ) -> JobHandle {
        let (etx, erx) = coalesce::channel(superseded);
        let (atx, arx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let finder = Arc::<crate::trash::Watch>::default();
        let lines = Sink::default();
        let mut worker = Worker {
            lines: lines.clone(),
            events: etx.clone(),
            answers: arx,
            cancel: Arc::clone(&cancel),
            finder: Arc::clone(&finder),
            policy: ConflictPolicy::default(),
            files_done: 0,
            bytes_done: 0,
            by_items,
            current: PathBuf::new(),
            inside: 0,
            last_sent: Instant::now(),
            interval,
            on_chunk,
        };
        #[cfg(test)]
        let disk = crate::durable::replaced();
        let thread = std::thread::spawn(move || {
            #[cfg(test)]
            let job = move |w: &mut Worker| match disk {
                Some(d) => crate::durable::with_disk(d, || job(w)),
                None => job(w),
            };
            let report = catch_unwind(AssertUnwindSafe(|| job(&mut worker)))
                .unwrap_or_else(|_| OpReport::failed(DIED));
            let _ = etx.send(JobEvent::Finished { report });
        });
        JobHandle {
            events: erx,
            answers: atx,
            cancel,
            finder,
            thread,
            lines,
        }
    }

    /// A job that does what `script` does, telling every step.
    #[cfg(test)]
    pub(crate) fn spawn_scripted(
        script: impl FnOnce(&mut dyn TransferCtl) -> OpReport + Send + 'static,
    ) -> JobHandle {
        Self::spawn_worker_every(false, None, Duration::ZERO, move |w| script(w))
    }

    /// How many events wait to be read.
    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.events.waiting()
    }

    /// Whether the job has a question waiting to be read.
    #[cfg(test)]
    pub(crate) fn has_asked(&self) -> bool {
        self.events.any(|e| matches!(e, JobEvent::Conflict { .. }))
    }

    /// Non-blocking drain of pending events.
    pub fn try_events(&self) -> Vec<JobEvent> {
        self.events.try_iter().collect()
    }

    pub fn answer(&self, a: ConflictAnswer) {
        let _ = self.answers.send(a);
    }

    /// Sets the cancel flag; a pending conflict is released as Cancel.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.answers.send(ConflictAnswer::Cancel);
    }

    /// Its waits for the Finder, which [`cancel`](Self::cancel) does not end.
    pub fn finder(&self) -> Arc<crate::trash::Watch> {
        Arc::clone(&self.finder)
    }

    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// The per-file lines of the job window.
    pub fn lines(&self) -> Sink {
        self.lines.clone()
    }
}

#[derive(Debug, Clone)]
pub struct ProgressView {
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: Option<PathBuf>,
    /// See [`JobEvent::Progress`].
    pub inside: u64,
    pub kind: JobKind,
    /// What was copied is being made permanent.
    pub flushing: bool,
    /// See [`OpControl::on_deleting`].
    pub deleting: Option<(usize, usize)>,
}

impl ProgressView {
    pub fn new(kind: JobKind) -> Self {
        Self {
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            current: None,
            inside: 0,
            kind,
            flushing: false,
            deleting: None,
        }
    }

    pub fn apply(&mut self, ev: &JobEvent) {
        match ev {
            JobEvent::Started { totals } => {
                self.files_total = totals.files;
                self.bytes_total = totals.bytes;
            }
            JobEvent::Progress {
                files_done,
                bytes_done,
                current,
                inside,
            } => {
                self.inside = *inside;
                self.files_done = *files_done;
                self.bytes_done = *bytes_done;
                self.current = Some(current.clone());
            }
            JobEvent::Flushing {
                on,
                files_done,
                bytes_done,
            } => {
                self.flushing = *on;
                self.files_done = *files_done;
                self.bytes_done = *bytes_done;
            }
            JobEvent::Deleting { progress } => self.deleting = *progress,
            JobEvent::Conflict { .. } | JobEvent::Large { .. } | JobEvent::Finished { .. } => {}
        }
    }

    /// Byte-based when there are bytes, otherwise file-count based; clamped to 100.
    pub fn percent(&self) -> u8 {
        let (done, total) = if self.bytes_total > 0 {
            (self.bytes_done, self.bytes_total)
        } else {
            (self.files_done, self.files_total)
        };
        if total == 0 {
            return 0;
        }
        (u128::from(done) * 100 / u128::from(total)).min(100) as u8
    }

    /// The name of what is being worked on, with the count inside it.
    pub fn current_label(&self) -> Option<String> {
        let name = self.current.as_deref().and_then(Path::file_name)?;
        let name = name.to_string_lossy();
        Some(match self.inside {
            0 => name.into_owned(),
            n => crate::tr!("{name} · {n}개 지움", "{name} · {n} deleted"),
        })
    }

    pub fn status_line(&self) -> String {
        let verb = match self.kind {
            _ if self.flushing => writing_to_disk(),
            JobKind::Copy => crate::i18n::t("복사 중", "Copying"),
            JobKind::Move => crate::i18n::t("이동 중", "Moving"),
            JobKind::Delete => crate::i18n::t("영구 삭제 중", "Deleting permanently"),
        };
        let mut s = match self.deleting {
            Some((n, of)) => {
                let verb = crate::i18n::t("서버에서 삭제 중", "Deleting on the server");
                format!("{verb} {n}/{of}")
            }
            None => format!(
                "{verb} {}/{} · {}%",
                self.files_done,
                self.files_total,
                self.percent()
            ),
        };
        if let Some(name) = self.current_label() {
            s.push_str(" · ");
            s.push_str(&name);
        }
        s
    }
}

/// What a job that is flushing says it does.
pub fn writing_to_disk() -> &'static str {
    crate::i18n::t("디스크에 쓰는 중", "Writing to the disk")
}

/// What is said of a job whose flush did not happen.
pub fn not_on_disk_note() -> &'static str {
    crate::i18n::t(
        "복사한 파일이 디스크에 없을 수 있음",
        "What was copied may not be on the disk",
    )
}

/// The box lists these: bounded.
fn note_left(left: &mut Vec<String>, line: String) {
    if left.len() < 100 {
        left.push(line);
    }
}

fn changed_row(src: &Path) -> String {
    let why = crate::i18n::t(
        "비교 뒤에 바뀌어 건너뜀",
        "skipped, changed since the compare",
    );
    format!("{}: {why}", crate::platform::shown(src))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_says_it_is_writing_to_the_disk() {
        use crate::i18n::{Lang, with_lang};
        let mut v = ProgressView::new(JobKind::Copy);
        let flushing = |on| JobEvent::Flushing {
            on,
            files_done: 2,
            bytes_done: 0,
        };
        v.apply(&flushing(true));
        assert_eq!(v.files_done, 2);
        with_lang(Lang::Ko, || {
            assert!(v.status_line().starts_with("디스크에 쓰는 중 "))
        });
        with_lang(Lang::En, || {
            assert!(v.status_line().starts_with("Writing to the disk "))
        });
        v.apply(&flushing(false));
        with_lang(Lang::Ko, || {
            assert!(v.status_line().starts_with("복사 중 "))
        });
    }

    #[test]
    fn the_status_line_says_how_many_are_gone_inside_a_folder() {
        use crate::i18n::{Lang, with_lang};
        let mut v = ProgressView::new(JobKind::Delete);
        let at = |inside| JobEvent::Progress {
            files_done: 0,
            bytes_done: 0,
            current: PathBuf::from("/x/큰 폴더"),
            inside,
        };
        v.apply(&at(1234));
        with_lang(Lang::Ko, || {
            assert!(v.status_line().ends_with("큰 폴더 · 1234개 지움"));
            assert_eq!(v.current_label().unwrap(), "큰 폴더 · 1234개 지움");
        });
        with_lang(Lang::En, || {
            assert!(v.status_line().ends_with("큰 폴더 · 1234 deleted"))
        });
        v.apply(&at(0));
        assert_eq!(v.current_label().unwrap(), "큰 폴더");
    }

    #[test]
    fn the_status_line_counts_the_sources_deleted_on_a_server() {
        use crate::i18n::{Lang, with_lang};
        let mut v = ProgressView::new(JobKind::Move);
        v.apply(&JobEvent::Deleting {
            progress: Some((3, 12)),
        });
        with_lang(Lang::Ko, || {
            assert!(v.status_line().starts_with("서버에서 삭제 중 3/12"))
        });
        with_lang(Lang::En, || {
            assert!(v.status_line().starts_with("Deleting on the server 3/12"))
        });
        v.apply(&JobEvent::Deleting { progress: None });
        with_lang(Lang::Ko, || {
            assert!(v.status_line().starts_with("이동 중 "))
        });
    }

    /// Records each flush of a whole job.
    #[derive(Default)]
    struct Flushes(std::sync::Mutex<Vec<usize>>);

    impl crate::durable::Disk for Flushes {
        fn written(&self, _: &std::fs::File, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn before_replace(&self, _: &std::fs::File, _: &Path) -> std::io::Result<()> {
            Ok(())
        }
        fn settle(
            &self,
            set: &crate::durable::Unflushed,
            _: &AtomicBool,
        ) -> std::io::Result<Vec<PathBuf>> {
            self.0.lock().unwrap().push(set.files.len());
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_job_of_many_batches_flushes_once_at_its_end() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let batches = ["a b", "한글", "c"]
            .iter()
            .map(|n| {
                let p = t.path().join(n);
                std::fs::write(&p, "x").unwrap();
                CopyBatch {
                    sources: vec![p],
                    dest_dir: dest.clone(),
                    checks: vec![],
                }
            })
            .collect();
        let disk = Arc::new(Flushes::default());
        let h = crate::durable::with_disk(disk.clone(), || JobHandle::spawn_batches(batches));
        let start = Instant::now();
        let mut events = Vec::new();
        while !events
            .iter()
            .any(|e| matches!(e, JobEvent::Finished { .. }))
        {
            assert!(start.elapsed() < Duration::from_secs(30), "timeout");
            events.extend(h.try_events());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(*disk.0.lock().unwrap(), [3]);
        let said: Vec<bool> = events
            .iter()
            .filter_map(|e| match e {
                JobEvent::Flushing { on, .. } => Some(*on),
                _ => None,
            })
            .collect();
        assert_eq!(said, [true, false]);
    }

    #[test]
    fn extract_job_reports_totals_progress_and_finished_sources() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("a b.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("d/한글 1.txt", o).unwrap();
        w.write_all(b"12345").unwrap();
        w.start_file("top.txt", o).unwrap();
        w.write_all(b"678").unwrap();
        w.finish().unwrap();
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let session = Arc::new(crate::archive_io::ArchiveSession::new(
            z.clone(),
            crate::archive::Kind::Zip,
        ));
        let h = JobHandle::spawn_extract(ExtractSpec {
            session,
            take: Take::Names {
                inner: vec![],
                names: vec!["d".into(), "top.txt".into()],
                src_cwd: z.clone(),
            },
            dest_dir: dest.clone(),
            ask_bytes: u64::MAX,
        });
        let mut events = Vec::new();
        let start = Instant::now();
        loop {
            events.extend(h.try_events());
            if events
                .iter()
                .any(|e| matches!(e, JobEvent::Finished { .. }))
            {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
        let totals = events.iter().find_map(|e| match e {
            JobEvent::Started { totals } => Some(*totals),
            _ => None,
        });
        assert_eq!(totals, Some(fs_ops::Totals { files: 2, bytes: 8 }));
        let Some(JobEvent::Finished { report }) = events.pop() else {
            panic!("no finish");
        };
        assert_eq!(report.outcome, OpOutcome::Done);
        assert_eq!(report.copied, 2);
        let mut done = report.done_sources.clone();
        done.sort();
        assert_eq!(done, vec![z.join("d"), z.join("top.txt")]);
        assert_eq!(std::fs::read(dest.join("d/한글 1.txt")).unwrap(), b"12345");
    }
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn wait_events(h: &JobHandle, stop: impl Fn(&[JobEvent]) -> bool) -> Vec<JobEvent> {
        let mut all = Vec::new();
        let start = Instant::now();
        // generous: a loaded CI box runs the whole suite in parallel
        while start.elapsed() < Duration::from_secs(30) {
            all.extend(h.try_events());
            if stop(&all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("timeout; events so far: {all:?}");
    }

    fn finished(ev: &[JobEvent]) -> bool {
        ev.iter().any(|e| matches!(e, JobEvent::Finished { .. }))
    }

    fn outcome(ev: &[JobEvent]) -> JobOutcome {
        ev.iter()
            .find_map(|e| match e {
                JobEvent::Finished { report } => Some(report.outcome.clone()),
                _ => None,
            })
            .unwrap()
    }

    fn count_conflicts(ev: &[JobEvent]) -> usize {
        ev.iter()
            .filter(|e| matches!(e, JobEvent::Conflict { .. }))
            .count()
    }

    /// Run job; answer every Conflict with `ans`; return all events.
    fn run_answering(spec: JobSpec, ans: ConflictAnswer) -> Vec<JobEvent> {
        let h = JobHandle::spawn(spec);
        let mut all = Vec::new();
        let start = Instant::now();
        // generous: a loaded CI box runs the whole suite in parallel
        while start.elapsed() < Duration::from_secs(30) {
            for e in h.try_events() {
                if matches!(e, JobEvent::Conflict { .. }) {
                    h.answer(ans);
                }
                all.push(e);
            }
            if finished(&all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout: {all:?}");
    }

    fn spec(kind: JobKind, sources: Vec<PathBuf>, dest: &Path) -> JobSpec {
        JobSpec {
            kind,
            sources,
            dest_dir: dest.to_path_buf(),
        }
    }

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let (s, d) = (t.path().join("s"), t.path().join("d"));
        fs::create_dir_all(&s).unwrap();
        fs::create_dir_all(&d).unwrap();
        (t, s, d)
    }

    #[test]
    fn copy_job_end_to_end() {
        let (_t, s, d) = dirs();
        fs::write(s.join("a.txt"), "aaa").unwrap();
        fs::write(s.join("b.txt"), "bb").unwrap();
        let h = JobHandle::spawn(spec(
            JobKind::Copy,
            vec![s.join("a.txt"), s.join("b.txt")],
            &d,
        ));
        let ev = wait_events(&h, finished);
        assert!(
            matches!(ev[0], JobEvent::Started { totals } if totals.files == 2 && totals.bytes == 5)
        );
        assert!(ev.iter().any(|e| matches!(e, JobEvent::Progress { .. })));
        assert_eq!(outcome(&ev), JobOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "aaa");
        assert!(s.join("a.txt").exists());
        let start = Instant::now();
        while !h.is_finished() && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(h.is_finished());
    }

    #[test]
    fn move_job_end_to_end() {
        let (_t, s, d) = dirs();
        fs::write(s.join("a.txt"), "aaa").unwrap();
        let ev = run_answering(
            spec(JobKind::Move, vec![s.join("a.txt")], &d),
            ConflictAnswer::Skip,
        );
        assert_eq!(outcome(&ev), JobOutcome::Done);
        assert!(!s.join("a.txt").exists());
        assert_eq!(fs::read_to_string(d.join("a.txt")).unwrap(), "aaa");
    }

    fn batch(sources: &[PathBuf], dest: &Path) -> CopyBatch {
        CopyBatch {
            sources: sources.to_vec(),
            dest_dir: dest.to_path_buf(),
            checks: Vec::new(),
        }
    }

    /// A batch whose checks are what the files look like right now.
    fn checked(sources: &[PathBuf], dest: &Path) -> CopyBatch {
        let mut b = batch(sources, dest);
        b.checks = sources
            .iter()
            .map(|s| {
                let dst = dest.join(s.file_name().unwrap());
                Check {
                    src: Seen::now(s).unwrap(),
                    dst_seen: Seen::now(&dst),
                    landing: dst.clone(),
                    dst,
                }
            })
            .collect();
        b
    }

    fn report(ev: &[JobEvent]) -> OpReport {
        ev.iter()
            .find_map(|e| match e {
                JobEvent::Finished { report } => Some(report.clone()),
                _ => None,
            })
            .unwrap()
    }

    fn touch_later(p: &Path, secs: u64) {
        let f = fs::File::options().write(true).open(p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn rows_that_changed_since_the_compare_are_skipped_and_counted() {
        let (t, s, d) = dirs();
        let d2 = t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        for n in [
            "ok",
            "src-changed",
            "src-gone",
            "dst-changed",
            "dst-appeared",
        ] {
            fs::write(s.join(n), "1234").unwrap();
        }
        fs::write(d.join("dst-changed"), "old").unwrap();
        let b1 = checked(
            &[
                "ok",
                "src-changed",
                "src-gone",
                "dst-changed",
                "dst-appeared",
            ]
            .map(|n| s.join(n)),
            &d,
        );
        // after the compare:
        fs::write(s.join("src-changed"), "12345").unwrap(); // size
        fs::remove_file(s.join("src-gone")).unwrap();
        fs::write(d.join("dst-changed"), "newer old").unwrap();
        fs::write(d.join("dst-appeared"), "x").unwrap(); // was not there
        let ev = run_batches_answering(vec![b1], ConflictAnswer::Overwrite);
        let r = report(&ev);
        assert_eq!(r.outcome, JobOutcome::Done, "a vanished source is no abort");
        assert_eq!(r.changed, 4);
        assert_eq!(r.copied, 1);
        assert_eq!(fs::read_to_string(d.join("ok")).unwrap(), "1234");
        assert_eq!(
            fs::read_to_string(d.join("dst-changed")).unwrap(),
            "newer old"
        );
        assert_eq!(fs::read_to_string(d.join("dst-appeared")).unwrap(), "x");
        assert!(!d.join("src-changed").exists() && !d.join("src-gone").exists());
        // no overwrite question for what was skipped
        assert_eq!(count_conflicts(&ev), 0);
    }

    #[test]
    fn a_changed_modified_time_alone_counts_as_changed() {
        let (_t, s, d) = dirs();
        fs::write(s.join("f"), "same size").unwrap();
        touch_later(&s.join("f"), 1_000_000);
        let b = checked(&[s.join("f")], &d);
        touch_later(&s.join("f"), 2_000_000);
        let ev = run_batches_answering(vec![b], ConflictAnswer::Skip);
        assert_eq!(report(&ev).changed, 1);
        assert!(!d.join("f").exists());
    }

    #[test]
    fn a_failing_batch_does_not_stop_the_others_and_is_reported() {
        let (t, s, d) = dirs();
        fs::write(s.join("a"), "a").unwrap();
        fs::write(s.join("b"), "b").unwrap();
        let ev = run_batches_answering(
            vec![
                batch(&[s.join("a")], &t.path().join("nope")),
                batch(&[s.join("b")], &d),
            ],
            ConflictAnswer::Skip,
        );
        let JobOutcome::Failed(msg) = outcome(&ev) else {
            panic!("{ev:?}")
        };
        assert!(!msg.is_empty());
        assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "b", "went on");
        assert_eq!(report(&ev).copied, 1);
    }

    /// Run a batch job answering every conflict with `ans`.
    fn run_batches_answering(batches: Vec<CopyBatch>, ans: ConflictAnswer) -> Vec<JobEvent> {
        let h = JobHandle::spawn_batches(batches);
        let mut all = Vec::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            for e in h.try_events() {
                if matches!(e, JobEvent::Conflict { .. }) {
                    h.answer(ans);
                }
                all.push(e);
            }
            if finished(&all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timeout: {all:?}");
    }

    #[test]
    fn a_batch_job_copies_into_each_folder_with_one_started_and_one_report() {
        let (t, s, d) = dirs();
        let d2 = t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        fs::write(s.join("a b.txt"), "aaa").unwrap();
        fs::write(s.join("한글 it's.txt"), "bb").unwrap();
        fs::write(s.join("c.txt"), "c").unwrap();
        let ev = run_batches_answering(
            vec![
                batch(&[s.join("a b.txt"), s.join("한글 it's.txt")], &d),
                batch(&[s.join("c.txt")], &d2),
            ],
            ConflictAnswer::Skip,
        );
        let started: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                JobEvent::Started { totals } => Some(*totals),
                _ => None,
            })
            .collect();
        assert_eq!(started.len(), 1);
        assert_eq!((started[0].files, started[0].bytes), (3, 6));
        assert_eq!(outcome(&ev), JobOutcome::Done);
        let report = ev
            .iter()
            .find_map(|e| match e {
                JobEvent::Finished { report } => Some(report.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(report.copied, 3);
        assert_eq!(fs::read_to_string(d.join("a b.txt")).unwrap(), "aaa");
        assert_eq!(fs::read_to_string(d.join("한글 it's.txt")).unwrap(), "bb");
        assert_eq!(fs::read_to_string(d2.join("c.txt")).unwrap(), "c");
        assert!(s.join("c.txt").exists(), "sources stay");
    }

    #[test]
    fn overwrite_all_lasts_across_the_batches() {
        let (t, s, d) = dirs();
        let d2 = t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        for (n, dest) in [("x", &d), ("y", &d2)] {
            fs::write(s.join(n), "new").unwrap();
            fs::write(dest.join(n), "old").unwrap();
        }
        let ev = run_batches_answering(
            vec![batch(&[s.join("x")], &d), batch(&[s.join("y")], &d2)],
            ConflictAnswer::OverwriteAll,
        );
        assert_eq!(count_conflicts(&ev), 1, "asked once for both folders");
        assert_eq!(outcome(&ev), JobOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "new");
        assert_eq!(fs::read_to_string(d2.join("y")).unwrap(), "new");
    }

    #[test]
    fn a_destination_that_changed_after_the_start_is_skipped_even_after_overwrite_all() {
        let (t, s, d) = dirs();
        let d2 = t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        fs::write(s.join("x"), "new x").unwrap();
        fs::write(d.join("x"), "old x").unwrap();
        fs::write(s.join("y"), "new y").unwrap();
        fs::write(s.join("z"), "new z").unwrap();
        fs::write(d2.join("z"), "old z").unwrap();
        let batches = vec![
            checked(&[s.join("x")], &d),
            checked(&[s.join("y"), s.join("z")], &d2),
        ];
        // while the job waits on the first answer, the others change
        let (d2c, hook_s) = (d2.clone(), s.clone());
        let hook: ChunkHook = Arc::new(move |src: &Path| {
            if src == hook_s.join("y") {
                fs::write(d2c.join("y"), "someone's").unwrap(); // appeared
            }
            if src == hook_s.join("z") {
                fs::write(d2c.join("z"), "someone's newer").unwrap(); // changed
            }
        });
        let h = JobHandle::spawn_batches_hooked(batches, hook);
        let mut ev = Vec::new();
        let start = Instant::now();
        while !finished(&ev) {
            assert!(start.elapsed() < Duration::from_secs(30), "{ev:?}");
            for e in h.try_events() {
                if matches!(e, JobEvent::Conflict { .. }) {
                    h.answer(ConflictAnswer::OverwriteAll);
                }
                ev.push(e);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let r = report(&ev);
        assert_eq!(r.outcome, JobOutcome::Done);
        assert_eq!(r.changed, 2);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "new x");
        assert_eq!(fs::read_to_string(d2.join("y")).unwrap(), "someone's");
        assert_eq!(fs::read_to_string(d2.join("z")).unwrap(), "someone's newer");
    }

    #[test]
    fn a_source_that_cannot_be_measured_is_skipped_and_the_rest_go_on() {
        let (_t, s, d) = dirs();
        fs::write(s.join("good"), "g").unwrap();
        let ev = run_batches_answering(
            vec![batch(&[s.join("vanished"), s.join("good")], &d)],
            ConflictAnswer::Skip,
        );
        let r = report(&ev);
        assert_eq!(fs::read_to_string(d.join("good")).unwrap(), "g");
        assert_eq!(r.outcome, JobOutcome::Done);
        assert_eq!(r.skipped, 1);
        assert!(
            r.warnings.iter().any(|w| w.contains("vanished")),
            "{:?}",
            r.warnings
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_among_the_sources_does_not_abort_the_job() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no arguments and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (_t, s, d) = dirs();
        fs::create_dir(s.join("locked")).unwrap();
        fs::write(s.join("locked/f"), "x").unwrap();
        fs::write(s.join("good"), "g").unwrap();
        fs::set_permissions(s.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let ev = run_batches_answering(
            vec![batch(&[s.join("locked"), s.join("good")], &d)],
            ConflictAnswer::Skip,
        );
        fs::set_permissions(s.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(fs::read_to_string(d.join("good")).unwrap(), "g");
        assert_eq!(outcome(&ev), JobOutcome::Done);
        assert!(report(&ev).skipped >= 1);
    }

    #[test]
    fn a_counterpart_spelled_another_way_is_only_the_target_when_the_landing_name_leads_to_it() {
        let (_t, s, d) = dirs();
        fs::write(s.join("New.txt"), "src").unwrap();
        fs::write(d.join("other.txt"), "counterpart").unwrap();
        let mk = |landing: &str| Check {
            src: Seen::now(&s.join("New.txt")).unwrap(),
            dst: d.join("other.txt"),
            dst_seen: Seen::now(&d.join("other.txt")),
            landing: d.join(landing),
        };
        // nothing at the landing name: a second file would appear
        assert!(!mk("New.txt").holds(&s.join("New.txt")));
        // something else, unlisted, at the landing name: it would be replaced
        fs::write(d.join("New.txt"), "unlisted and longer").unwrap();
        assert!(!mk("New.txt").holds(&s.join("New.txt")));
        // the same spelling on both sides is the ordinary case
        assert!(mk("other.txt").holds(&s.join("New.txt")));
    }

    #[test]
    fn such_a_row_is_skipped_and_nothing_is_written() {
        let (_t, s, d) = dirs();
        fs::write(s.join("New.txt"), "src").unwrap();
        fs::write(d.join("other.txt"), "counterpart").unwrap();
        fs::write(d.join("New.txt"), "unlisted and longer").unwrap();
        let mut b = batch(&[s.join("New.txt")], &d);
        b.checks = vec![Check {
            src: Seen::now(&s.join("New.txt")).unwrap(),
            dst: d.join("other.txt"),
            dst_seen: Seen::now(&d.join("other.txt")),
            landing: d.join("New.txt"),
        }];
        let ev = run_batches_answering(vec![b], ConflictAnswer::Overwrite);
        assert_eq!(report(&ev).changed, 1);
        assert_eq!(
            fs::read_to_string(d.join("New.txt")).unwrap(),
            "unlisted and longer"
        );
        assert_eq!(count_conflicts(&ev), 0);
    }

    #[test]
    fn what_the_check_skips_counts_as_done_so_the_progress_reaches_the_total() {
        let (_t, s, d) = dirs();
        fs::write(s.join("a"), "12345").unwrap();
        fs::write(s.join("b"), "123").unwrap();
        let b = checked(&[s.join("a"), s.join("b")], &d);
        let s2 = s.clone();
        let hook: ChunkHook = Arc::new(move |src: &Path| {
            if src == s2.join("b") {
                fs::write(s2.join("b"), "changed after the check").unwrap();
            }
        });
        let h = JobHandle::spawn_batches_hooked(vec![b], hook);
        let ev = wait_events(&h, finished);
        let started = ev
            .iter()
            .find_map(|e| match e {
                JobEvent::Started { totals } => Some(*totals),
                _ => None,
            })
            .unwrap();
        let last = ev
            .iter()
            .rev()
            .find_map(|e| match e {
                JobEvent::Progress {
                    files_done,
                    bytes_done,
                    ..
                } => Some((*files_done, *bytes_done)),
                _ => None,
            })
            .unwrap();
        assert_eq!(report(&ev).changed, 1);
        assert_eq!(last, (started.files, started.bytes), "{ev:?}");
    }

    #[test]
    fn a_batch_with_nothing_left_does_not_check_its_destination_folder() {
        let (t, s, d) = dirs();
        fs::write(s.join("ok"), "o").unwrap();
        let ev = run_batches_answering(
            vec![
                batch(&[s.join("vanished")], &t.path().join("no such dest")),
                batch(&[s.join("ok")], &d),
            ],
            ConflictAnswer::Skip,
        );
        assert_eq!(outcome(&ev), JobOutcome::Done, "{ev:?}");
        assert!(d.join("ok").exists());
    }

    #[test]
    fn a_cancel_stops_the_batches_and_keeps_the_report() {
        let (t, s, d) = dirs();
        let d2 = t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        fs::write(s.join("x"), "new").unwrap();
        fs::write(d.join("x"), "old").unwrap();
        fs::write(s.join("y"), "y").unwrap();
        let ev = run_batches_answering(
            vec![batch(&[s.join("x")], &d), batch(&[s.join("y")], &d2)],
            ConflictAnswer::Cancel,
        );
        assert_eq!(outcome(&ev), JobOutcome::Cancelled);
        assert!(!d2.join("y").exists(), "later batches do not run");
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "old");
    }

    fn conflict_setup(n: usize) -> (tempfile::TempDir, Vec<PathBuf>, PathBuf) {
        let (t, s, d) = dirs();
        let mut srcs = Vec::new();
        for i in 0..n {
            let name = format!("f{i}.txt");
            fs::write(s.join(&name), "new").unwrap();
            fs::write(d.join(&name), "old").unwrap();
            srcs.push(s.join(&name));
        }
        (t, srcs, d)
    }

    #[test]
    fn conflict_skip_and_overwrite() {
        let (_t, srcs, d) = conflict_setup(1);
        let ev = run_answering(spec(JobKind::Copy, srcs.clone(), &d), ConflictAnswer::Skip);
        assert_eq!(count_conflicts(&ev), 1);
        assert_eq!(outcome(&ev), JobOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("f0.txt")).unwrap(), "old");
        let ev = run_answering(spec(JobKind::Copy, srcs, &d), ConflictAnswer::Overwrite);
        assert_eq!(outcome(&ev), JobOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("f0.txt")).unwrap(), "new");
    }

    #[test]
    fn overwrite_all_asked_once() {
        let (_t, srcs, d) = conflict_setup(3);
        let ev = run_answering(spec(JobKind::Copy, srcs, &d), ConflictAnswer::OverwriteAll);
        assert_eq!(count_conflicts(&ev), 1);
        assert_eq!(outcome(&ev), JobOutcome::Done);
        for i in 0..3 {
            assert_eq!(
                fs::read_to_string(d.join(format!("f{i}.txt"))).unwrap(),
                "new"
            );
        }
    }

    #[test]
    fn skip_all_asked_once() {
        let (_t, srcs, d) = conflict_setup(3);
        let ev = run_answering(spec(JobKind::Copy, srcs, &d), ConflictAnswer::SkipAll);
        assert_eq!(count_conflicts(&ev), 1);
        for i in 0..3 {
            assert_eq!(
                fs::read_to_string(d.join(format!("f{i}.txt"))).unwrap(),
                "old"
            );
        }
    }

    #[test]
    fn cancel_mid_copy_is_deterministic() {
        use std::sync::Mutex;
        use std::sync::atomic::AtomicUsize;
        let (_t, s, d) = dirs();
        fs::write(s.join("big.bin"), vec![7u8; 4 << 20]).unwrap();
        let (reached_tx, reached_rx) = mpsc::channel::<()>();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let calls = AtomicUsize::new(0);
        let hook: ChunkHook = Arc::new(move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                reached_tx.send(()).unwrap();
                let _ = gate_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(60));
            }
        });
        let h = JobHandle::spawn_with(spec(JobKind::Copy, vec![s.join("big.bin")], &d), Some(hook));
        // Worker is provably inside the copy (first 1 MiB chunk written, 3 MiB left).
        reached_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        h.cancel();
        gate_tx.send(()).unwrap();
        let ev = wait_events(&h, finished);
        assert_eq!(outcome(&ev), JobOutcome::Cancelled);
        assert!(!d.join("big.bin").exists());
        assert!(s.join("big.bin").exists());
        let max_done = ev
            .iter()
            .filter_map(|e| match e {
                JobEvent::Progress { bytes_done, .. } => Some(*bytes_done),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert!(max_done < 4 << 20, "copied everything: {max_done}");
    }

    #[test]
    fn cancel_while_waiting_on_conflict() {
        let (_t, srcs, d) = conflict_setup(2);
        let h = JobHandle::spawn(spec(JobKind::Copy, srcs, &d));
        let mut ev = wait_events(&h, |e| count_conflicts(e) > 0);
        h.cancel();
        while !finished(&ev) {
            ev.extend(wait_events(&h, |_| true));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(outcome(&ev), JobOutcome::Cancelled);
        assert_eq!(fs::read_to_string(d.join("f0.txt")).unwrap(), "old");
    }

    #[test]
    fn missing_source_fails() {
        let (t, _s, d) = dirs();
        let h = JobHandle::spawn(spec(JobKind::Copy, vec![t.path().join("nope")], &d));
        let ev = wait_events(&h, finished);
        assert!(matches!(outcome(&ev), JobOutcome::Failed(m) if !m.is_empty()));
    }

    #[test]
    fn policy_basics() {
        let mut p = ConflictPolicy::default();
        assert_eq!(p.remembered(), None);
        assert_eq!(
            p.decide(ConflictAnswer::Overwrite),
            ConflictAction::Overwrite
        );
        assert_eq!(p.remembered(), None);
        assert_eq!(p.decide(ConflictAnswer::Skip), ConflictAction::Skip);
        assert_eq!(p.remembered(), None);
        assert_eq!(p.decide(ConflictAnswer::Cancel), ConflictAction::Cancel);
        assert_eq!(p.remembered(), None);
    }

    #[test]
    fn policy_remembers_all() {
        let mut p = ConflictPolicy::default();
        assert_eq!(
            p.decide(ConflictAnswer::OverwriteAll),
            ConflictAction::Overwrite
        );
        assert_eq!(p.remembered(), Some(ConflictAction::Overwrite));
        let mut p = ConflictPolicy::default();
        assert_eq!(p.decide(ConflictAnswer::SkipAll), ConflictAction::Skip);
        assert_eq!(p.remembered(), Some(ConflictAction::Skip));
    }

    #[test]
    fn progress_view_apply_and_percent() {
        let mut v = ProgressView::new(JobKind::Copy);
        assert_eq!(v.percent(), 0);
        v.apply(&JobEvent::Started {
            totals: fs_ops::Totals {
                files: 12,
                bytes: 200,
            },
        });
        assert_eq!((v.files_total, v.bytes_total), (12, 200));
        v.apply(&JobEvent::Progress {
            files_done: 3,
            bytes_done: 90,
            current: PathBuf::from("/x/name.txt"),
            inside: 0,
        });
        assert_eq!(v.percent(), 45);
        assert_eq!(v.status_line(), "복사 중 3/12 · 45% · name.txt");
        v.apply(&JobEvent::Progress {
            files_done: 12,
            bytes_done: 999,
            current: PathBuf::from("/x/z"),
            inside: 0,
        });
        assert_eq!(v.percent(), 100);
    }

    #[test]
    fn progress_view_zero_total_and_move() {
        let mut v = ProgressView::new(JobKind::Move);
        v.apply(&JobEvent::Started {
            totals: fs_ops::Totals { files: 2, bytes: 0 },
        });
        assert_eq!(v.percent(), 0);
        v.apply(&JobEvent::Progress {
            files_done: 2,
            bytes_done: 0,
            current: PathBuf::from("q"),
            inside: 0,
        });
        assert_eq!(v.percent(), 100);
        assert!(v.status_line().starts_with("이동 중 2/2 · 100%"));
    }

    #[test]
    fn move_job_skips_deep_measure() {
        let (_t, s, d) = dirs();
        fs::create_dir_all(s.join("t/u")).unwrap();
        fs::write(s.join("t/u/f"), "abc").unwrap();
        fs::write(s.join("g"), "g").unwrap();
        let h = JobHandle::spawn(spec(JobKind::Move, vec![s.join("t"), s.join("g")], &d));
        let ev = wait_events(&h, finished);
        assert!(
            matches!(ev[0], JobEvent::Started { totals } if totals.files == 2 && totals.bytes == 0),
            "{:?}",
            ev[0]
        );
        assert_eq!(outcome(&ev), JobOutcome::Done);
    }

    #[test]
    fn finished_event_carries_report() {
        let (_t, s, d) = dirs();
        fs::write(s.join("a"), "A").unwrap();
        let h = JobHandle::spawn(spec(JobKind::Move, vec![s.join("a")], &d));
        let ev = wait_events(&h, finished);
        let report = ev
            .iter()
            .find_map(|e| match e {
                JobEvent::Finished { report } => Some(report.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(report.moved, vec![(s.join("a"), d.join("a"))]);
    }

    #[test]
    fn many_tiny_files_coalesce_progress_events() {
        let (_t, s, d) = dirs();
        let tree = s.join("tree");
        fs::create_dir(&tree).unwrap();
        // Windows flushes every copy: a few files are enough (a slow disk
        // takes tens of ms per file), and the interval is longer than any run, so
        // the count of events does not depend on the machine's speed
        let files = 100;
        for i in 0..files {
            fs::write(tree.join(format!("f{i}")), "x").unwrap();
        }
        let h = JobHandle::spawn_every(
            spec(JobKind::Copy, vec![tree], &d),
            Duration::from_secs(3600),
        );
        let ev = wait_events(&h, finished);
        assert_eq!(outcome(&ev), JobOutcome::Done);
        let progress: Vec<u64> = ev
            .iter()
            .filter_map(|e| match e {
                JobEvent::Progress { files_done, .. } => Some(*files_done),
                _ => None,
            })
            .collect();
        // the first event (the first bytes) and the last one only; without
        // coalescing it would be one per file
        assert!(progress.len() <= 3, "{progress:?}");
        assert_eq!(progress.last(), Some(&files));
    }

    #[test]
    fn many_tiny_files_coalesce_progress_events_with_the_real_interval() {
        let (_t, s, d) = dirs();
        let tree = s.join("tree");
        fs::create_dir(&tree).unwrap();
        let files = 50;
        for i in 0..files {
            fs::write(tree.join(format!("f{i}")), "x").unwrap();
        }
        let start = Instant::now();
        let ev = run_answering(spec(JobKind::Copy, vec![tree], &d), ConflictAnswer::Cancel);
        let took = start.elapsed();
        assert_eq!(outcome(&ev), JobOutcome::Done);
        let n = ev
            .iter()
            .filter(|e| matches!(e, JobEvent::Progress { .. }))
            .count() as u128;
        // at most one per interval plus the first and the last, however slow
        // the machine; uncoalesced it would be about two per file
        let bound = took.as_millis() / PROGRESS_INTERVAL.as_millis() + 3;
        assert!(n <= bound, "{n} progress events in {took:?}");
    }

    #[test]
    fn missing_dest_dir_fails_in_the_worker() {
        let (_t, s, d) = dirs();
        fs::write(s.join("a.txt"), "x").unwrap();
        for dest in [d.join("nope"), s.join("a.txt")] {
            let ev = run_answering(
                spec(JobKind::Copy, vec![s.join("a.txt")], &dest),
                ConflictAnswer::Skip,
            );
            assert_eq!(outcome(&ev), OpOutcome::Failed("대상 폴더 없음".into()));
        }
        assert!(!d.join("nope").exists());
    }

    // ---- HDIR-356: nobody reads while the terminal is away ----

    fn until(what: &str, ok: impl Fn() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 100,000 progress events and then a question.
    fn many_then_a_question(w: &mut dyn TransferCtl) -> ConflictAction {
        w.started(fs_ops::Totals {
            files: 100_000,
            bytes: 100_000,
        });
        for _ in 0..100_000 {
            w.on_progress(1, Path::new("big"));
        }
        w.on_conflict(Path::new("there already"))
    }

    #[test]
    fn progress_nobody_reads_is_one_event_and_the_question_is_kept() {
        let h = JobHandle::spawn_scripted(|w| {
            many_then_a_question(w);
            OpReport::failed("done")
        });
        until("no question", || h.has_asked());
        let queued = h.queued();
        eprintln!("HDIR-356 events waiting after 100,000 updates: {queued}");
        assert_eq!(queued, 3, "events wait");
        let ev = h.try_events();
        assert!(
            matches!(
                &ev[..],
                [
                    JobEvent::Started { .. },
                    JobEvent::Progress {
                        bytes_done: 100_000,
                        ..
                    },
                    JobEvent::Conflict { .. },
                ]
            ),
            "{ev:?}"
        );
        h.cancel();
        until("not over", || h.is_finished());
    }

    #[test]
    fn flushes_nobody_reads_are_the_last_of_each_state_and_the_failure_ends_the_queue() {
        let h = JobHandle::spawn_scripted(|w| {
            for _ in 0..1_000 {
                w.on_flushing(true);
                w.on_progress(1, Path::new("moved"));
                w.on_flushing(false);
            }
            OpReport::failed("boom")
        });
        until("not over", || h.is_finished());
        let queued = h.queued();
        eprintln!("HDIR-356 events waiting after 1,000 flushes: {queued}");
        assert_eq!(queued, 4, "events wait");
        let ev = h.try_events();
        let flushes: Vec<bool> = ev
            .iter()
            .filter_map(|e| match e {
                JobEvent::Flushing { on, .. } => Some(*on),
                _ => None,
            })
            .collect();
        assert_eq!(flushes, [true, false]);
        let mut view = ProgressView::new(JobKind::Move);
        ev.iter().for_each(|e| view.apply(e));
        assert_eq!((view.bytes_done, view.flushing), (1_000, false));
        assert!(
            matches!(
                ev.last(),
                Some(JobEvent::Finished { report })
                    if report.outcome == OpOutcome::Failed("boom".into())
            ),
            "{ev:?}"
        );
    }

    // ---- HDIR-166: delete for good ----

    fn delete_spec(targets: Vec<crate::permdel::Target>, home: &Path) -> DeleteSpec {
        DeleteSpec {
            recheck: Vec::new(),
            targets,
            home: Some(home.to_path_buf()),
            system: Vec::new(),
            blockers: Default::default(),
        }
    }

    fn file_target(p: &Path) -> crate::permdel::Target {
        crate::permdel::Target {
            path: p.to_path_buf(),
            kind: crate::permdel::Kind::File,
            record: crate::permdel::record_of(p, &crate::permdel::Probe::real())
                .map_err(|e| Some(e.to_string())),
            listing_stale: false,
        }
    }

    #[test]
    fn delete_job_deletes_and_reports_end_to_end() {
        let (t, s, _d) = dirs();
        let home = t.path().join("home");
        fs::create_dir(&home).unwrap();
        let sub = s.join("sub");
        fs::create_dir_all(sub.join("deep")).unwrap();
        fs::write(sub.join("deep").join("x"), "x").unwrap();
        fs::write(s.join("a.txt"), "A").unwrap();
        let targets = vec![
            file_target(&s.join("a.txt")),
            crate::permdel::Target {
                path: sub.clone(),
                kind: crate::permdel::Kind::Dir,
                record: crate::permdel::record_of(&sub, &crate::permdel::Probe::real())
                    .map_err(|e| Some(e.to_string())),
                listing_stale: false,
            },
        ];
        let h = JobHandle::spawn_delete(delete_spec(targets, &home));
        let ev = wait_events(&h, finished);
        assert!(matches!(
            ev.iter().find(|e| matches!(e, JobEvent::Started { .. })),
            Some(JobEvent::Started { totals }) if totals.files == 2
        ));
        let r = report(&ev);
        assert_eq!(r.outcome, JobOutcome::Done);
        assert_eq!(delete_counts(&r), (2, 0, 0));
        assert_eq!(r.done_sources, vec![s.join("a.txt"), sub.clone()]);
        assert!(!s.join("a.txt").exists() && !sub.exists());
        let last = ev
            .iter()
            .rev()
            .find_map(|e| match e {
                JobEvent::Progress { files_done, .. } => Some(*files_done),
                _ => None,
            })
            .expect("a final progress event");
        assert_eq!(last, 2);
    }

    #[test]
    fn delete_job_keeps_going_after_a_failure_and_names_it() {
        let (t, s, _d) = dirs();
        let home = t.path().join("home");
        fs::create_dir(&home).unwrap();
        for n in ["a", "c"] {
            fs::write(s.join(n), "x").unwrap();
        }
        let targets = ["a", "gone", "c"].map(|n| file_target(&s.join(n))).to_vec();
        let h = JobHandle::spawn_delete(delete_spec(targets, &home));
        let r = report(&wait_events(&h, finished));
        assert_eq!(r.outcome, JobOutcome::Done);
        assert_eq!(delete_counts(&r), (2, 1, 0));
        assert!(r.warnings[0].contains("gone"), "{:?}", r.warnings);
        assert_eq!(r.done_sources, vec![s.join("a"), s.join("c")]);
    }

    #[test]
    fn a_folder_left_partly_is_marked_as_left_not_failed() {
        use crate::permdel::Ended;
        assert_eq!(delete_mark(Ended::Gone), Mark::Done);
        assert_eq!(delete_mark(Ended::Failed), Mark::Failed);
        assert_eq!(delete_mark(Ended::Partly), Mark::Skipped);
    }

    #[test]
    fn delete_job_tells_how_many_are_gone_inside_the_folder_it_is_on() {
        use std::sync::atomic::AtomicBool;
        let (t, s, _d) = dirs();
        let home = t.path().join("home");
        fs::create_dir(&home).unwrap();
        let folder = s.join("큰 폴더");
        fs::create_dir(&folder).unwrap();
        for i in 0..3 {
            fs::write(folder.join(format!("f{i}")), "x").unwrap();
        }
        let file = s.join("after");
        fs::write(&file, "x").unwrap();
        let targets = vec![
            crate::permdel::Target {
                path: folder.clone(),
                kind: crate::permdel::Kind::Dir,
                record: crate::permdel::record_of(&folder, &crate::permdel::Probe::real())
                    .map_err(|e| Some(e.to_string())),
                listing_stale: false,
            },
            file_target(&file),
        ];
        // held before the second item is told of, so the queue keeps the
        // last word on the folder
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (e2, r2, second) = (Arc::clone(&entered), Arc::clone(&release), file.clone());
        let hook: ChunkHook = Arc::new(move |p| {
            if p == second {
                e2.store(true, Ordering::SeqCst);
                let start = Instant::now();
                while !r2.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        });
        let spec = delete_spec(targets, &home);
        let h = JobHandle::spawn_worker_every(true, None, Duration::ZERO, move |w| {
            run_delete(&spec, w, Some(&hook))
        });
        let start = Instant::now();
        while !entered.load(Ordering::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(30), "no second item");
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut view = ProgressView::new(JobKind::Delete);
        h.try_events().iter().for_each(|e| view.apply(e));
        assert_eq!(view.current.as_deref(), Some(folder.as_path()));
        assert_eq!(view.inside, 3);
        release.store(true, Ordering::SeqCst);
        wait_events(&h, finished).iter().for_each(|e| view.apply(e));
        assert_eq!(view.inside, 0);
    }

    #[test]
    fn delete_job_cancel_stops_before_the_next_item() {
        use std::sync::atomic::AtomicBool;
        let (t, s, _d) = dirs();
        let home = t.path().join("home");
        fs::create_dir(&home).unwrap();
        let paths: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| s.join(n)).collect();
        for p in &paths {
            fs::write(p, "x").unwrap();
        }
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let second = paths[1].clone();
        let (e2, r2) = (Arc::clone(&entered), Arc::clone(&release));
        let hook: ChunkHook = Arc::new(move |p| {
            if p == second {
                e2.store(true, Ordering::SeqCst);
                let start = Instant::now();
                while !r2.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        });
        let targets = paths.iter().map(|p| file_target(p)).collect();
        let h = JobHandle::spawn_delete_with(delete_spec(targets, &home), Some(hook));
        let start = Instant::now();
        while !entered.load(Ordering::SeqCst) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "worker never reached item 2"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        h.cancel();
        release.store(true, Ordering::SeqCst);
        let r = report(&wait_events(&h, finished));
        assert_eq!(r.outcome, JobOutcome::Cancelled);
        // the item being handled finished, the next one never started
        assert_eq!(delete_counts(&r), (2, 0, 1));
        assert!(!paths[0].exists() && !paths[1].exists() && paths[2].exists());
    }

    #[test]
    fn delete_status_line_says_what_it_is_in_both_languages() {
        let mut v = ProgressView::new(JobKind::Delete);
        v.apply(&JobEvent::Started {
            totals: fs_ops::Totals { files: 4, bytes: 0 },
        });
        v.apply(&JobEvent::Progress {
            files_done: 1,
            bytes_done: 0,
            current: PathBuf::from("/x/한글 파일.txt"),
            inside: 0,
        });
        assert_eq!(v.status_line(), "영구 삭제 중 1/4 · 25% · 한글 파일.txt");
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(
                v.status_line(),
                "Deleting permanently 1/4 · 25% · 한글 파일.txt"
            );
        });
    }
}

#[cfg(all(test, unix))]
mod transfer_tests {
    use super::*;
    use crate::testutil::{FakeCmd, code, fake_dirs, fake_mktemp, ok, remote_cmd, session};
    use crate::transfer::{IS_OTHER, NOT_THERE, Side, TransferSpec};
    use crate::trash::FakeTrash;

    fn spec(f: &Arc<FakeCmd>, dir: &Path, names: &[&str]) -> TransferSpec {
        TransferSpec {
            kind: JobKind::Copy,
            src: Side::Local,
            src_dir: dir.to_path_buf(),
            names: names.iter().map(std::ffi::OsString::from).collect(),
            dst: Side::Remote(session(Arc::clone(f))),
            dest_dir: PathBuf::from("/dst"),
            trash: Arc::new(FakeTrash::new()),
            rsync: Default::default(),
        }
    }

    fn until(h: &JobHandle, stop: impl Fn(&JobEvent) -> bool) -> Vec<JobEvent> {
        let mut all = Vec::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            for e in h.try_events() {
                let hit = stop(&e);
                all.push(e);
                if hit {
                    return all;
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("timeout: {all:?}");
    }

    #[test]
    fn a_transfer_job_asks_through_the_handle_and_reports_per_item() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), "123").unwrap();
        std::fs::write(t.path().join("b"), "45").unwrap();
        let f = FakeCmd::new(|a| {
            if a[0] == "scp" {
                return ok("");
            }
            let c = remote_cmd(a).unwrap_or_default();
            if let Some(o) = fake_mktemp(c).or_else(|| fake_dirs(c)) {
                return o;
            }
            if c.ends_with("|| exit 46") {
                return code(0);
            }
            // what is to be replaced, as it is when the user is asked
            if c.contains("printf 'l '") {
                return ok("7 1\n");
            }
            if c.starts_with("if [ -L '/dst/a'") {
                return code(IS_OTHER);
            }
            code(if c.starts_with("if [ -L") {
                NOT_THERE
            } else {
                0
            })
        });
        let h = JobHandle::spawn_transfer(spec(&f, t.path(), &["a", "b"]));
        let ev = until(&h, |e| matches!(e, JobEvent::Conflict { .. }));
        assert!(ev.iter().any(
            |e| matches!(e, JobEvent::Started { totals } if totals.files == 2 && totals.bytes == 5)
        ));
        h.answer(ConflictAnswer::Overwrite);
        let ev = until(&h, |e| matches!(e, JobEvent::Finished { .. }));
        let Some(JobEvent::Finished { report }) = ev.last() else {
            unreachable!()
        };
        assert_eq!((report.copied, report.overwritten), (2, 1));
        let last = ev.iter().rev().find_map(|e| match e {
            JobEvent::Progress {
                files_done,
                bytes_done,
                ..
            } => Some((*files_done, *bytes_done)),
            _ => None,
        });
        assert_eq!(last, Some((2, 5)));
    }

    #[test]
    fn cancelling_a_transfer_job_releases_a_pending_conflict() {
        let t = tempfile::tempdir().unwrap();
        let f = FakeCmd::new(|a| {
            let c = remote_cmd(a).unwrap_or_default();
            if let Some(o) = fake_dirs(c) {
                return o;
            }
            code(if c.starts_with("if [ -L") {
                IS_OTHER
            } else {
                0
            })
        });
        let h = JobHandle::spawn_transfer(spec(&f, t.path(), &["a"]));
        until(&h, |e| matches!(e, JobEvent::Conflict { .. }));
        h.cancel();
        let ev = until(&h, |e| matches!(e, JobEvent::Finished { .. }));
        assert!(
            matches!(ev.last(), Some(JobEvent::Finished { report }) if report.outcome == OpOutcome::Cancelled)
        );
        assert!(f.pipe_calls().is_empty());
    }

    #[test]
    fn progress_status_line_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut v = ProgressView::new(JobKind::Copy);
            v.apply(&JobEvent::Started {
                totals: fs_ops::Totals {
                    files: 12,
                    bytes: 200,
                },
            });
            v.apply(&JobEvent::Progress {
                files_done: 3,
                bytes_done: 90,
                current: PathBuf::from("/x/name.txt"),
                inside: 0,
            });
            assert_eq!(v.status_line(), "Copying 3/12 · 45% · name.txt");
            let mv = ProgressView::new(JobKind::Move);
            assert!(mv.status_line().starts_with("Moving "));
        });
    }

    fn finish(h: &JobHandle) -> OpReport {
        let start = Instant::now();
        loop {
            for ev in h.try_events() {
                if let JobEvent::Finished { report } = ev {
                    return report;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(30), "job timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_checked_move_leaves_a_changed_source_alone_and_reports_it() {
        let t = tempfile::tempdir().unwrap();
        let (src, dst) = (t.path().join("src"), t.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        let ok = src.join("한글 'q'.txt");
        let swapped = src.join("a b.txt");
        let gone = src.join("gone.txt");
        for p in [&ok, &swapped, &gone] {
            std::fs::write(p, "x").unwrap();
        }
        let expect = [&ok, &swapped, &gone]
            .map(|p| (p.clone(), tasks::SrcKind::File))
            .to_vec();
        std::fs::remove_file(&swapped).unwrap();
        std::fs::create_dir(&swapped).unwrap();
        std::fs::write(swapped.join("keep"), "precious").unwrap();
        std::fs::remove_file(&gone).unwrap();
        let h = JobHandle::spawn_checked(
            JobSpec {
                kind: JobKind::Move,
                sources: vec![ok.clone(), swapped.clone(), gone.clone()],
                dest_dir: dst.clone(),
            },
            expect,
        );
        let r = finish(&h);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(dst.join("한글 'q'.txt").exists());
        assert!(!dst.join("a b.txt").exists());
        assert_eq!(
            std::fs::read_to_string(swapped.join("keep")).unwrap(),
            "precious"
        );
        assert_eq!(r.skipped, 2);
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
    }

    #[test]
    fn a_checked_job_with_nothing_left_fails_with_the_reason() {
        let t = tempfile::tempdir().unwrap();
        let dst = t.path().join("dst");
        std::fs::create_dir(&dst).unwrap();
        let gone = t.path().join("gone.txt");
        let h = JobHandle::spawn_checked(
            JobSpec {
                kind: JobKind::Copy,
                sources: vec![gone.clone()],
                dest_dir: dst,
            },
            vec![(gone, tasks::SrcKind::File)],
        );
        match finish(&h).outcome {
            OpOutcome::Failed(m) => assert!(m.contains("없어져서 건너뜀"), "{m}"),
            o => panic!("{o:?}"),
        }
    }
}

#[cfg(test)]
#[path = "job_unpack_tests.rs"]
mod unpack_tests;
