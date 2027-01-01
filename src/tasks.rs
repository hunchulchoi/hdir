//! The queue of big ("macro") jobs: copy, move, extract, folder-compare
//! copies and deletes run one after another, in the order they were
//! confirmed. Pure bookkeeping (no IO, no threads): the app starts the job
//! this module hands out and reports how it ended.
//!
//! The spec type `P` is whatever the app needs to start a job later; it is
//! built when the user confirms, from what was on screen then.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub type JobId = u64;

/// Finished jobs kept for the list; the oldest go first (successful ones
/// before the ones with problems).
pub const HISTORY_CAP: usize = 20;
/// Jobs waiting at most; more are refused.
pub const WAITING_CAP: usize = 64;

/// What a job does. Adding a kind: a variant here, its label, and the arm
/// that starts it in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Copy,
    Move,
    Extract,
    /// The copies planned in the folder compare.
    Sync,
    Trash,
    /// Delete for good, skipping the trash (never waits in the line: it is
    /// refused while anything else runs or waits).
    Purge,
    /// The kinds below run beside the queue: they neither wait in it nor
    /// hold it up, and are only listed in it once over ([`Queue::record`]).
    Archive,
    /// A permission or owner change, or a link being made.
    Perm,
    Checksum,
    /// A new version of hdir is fetched.
    Update,
    /// A record of the journal is undone. Nothing else starts meanwhile.
    Undo,
}

impl Kind {
    /// Runs beside the queue: no number, and no "from → to".
    pub fn beside(self) -> bool {
        matches!(
            self,
            Kind::Archive | Kind::Perm | Kind::Checksum | Kind::Update | Kind::Undo
        )
    }

    pub fn label(self) -> &'static str {
        use crate::i18n::t;
        match self {
            Kind::Copy => t("복사", "Copy"),
            Kind::Move => t("이동", "Move"),
            Kind::Extract => t("압축 풀기", "Extract"),
            Kind::Sync => t("비교 복사", "Sync"),
            Kind::Trash => t("삭제", "Delete"),
            Kind::Purge => t("영구 삭제", "Delete for good"),
            Kind::Archive => t("압축", "Archive"),
            Kind::Perm => t("권한·링크", "Perm/link"),
            Kind::Checksum => t("체크섬", "Checksum"),
            Kind::Update => t("새 버전", "Update"),
            Kind::Undo => t("되돌리기", "Undo"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Waiting,
    Running,
    Done,
    /// Ended without error but left something undone (skipped, partial).
    Partial,
    Failed,
    Cancelled,
}

impl State {
    pub fn label(self) -> &'static str {
        use crate::i18n::t;
        match self {
            State::Waiting => t("대기", "waiting"),
            State::Running => t("실행 중", "running"),
            State::Done => t("완료", "done"),
            State::Partial => t("완료·일부 못함", "done, not all"),
            State::Failed => t("실패", "failed"),
            State::Cancelled => t("취소", "cancelled"),
        }
    }

    pub fn finished(self) -> bool {
        matches!(
            self,
            State::Done | State::Partial | State::Failed | State::Cancelled
        )
    }

    /// Done well; anything else is a problem the list keeps showing.
    pub fn problem(self) -> bool {
        matches!(self, State::Partial | State::Failed | State::Cancelled)
    }
}

/// What the list shows about a job (captured at confirmation).
#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub kind: Kind,
    pub from: String,
    pub to: String,
    /// The paths the job reads or removes, as confirmed: a failed job holds
    /// waiting deletes of the same paths. A finished [`State::Partial`] job
    /// may be left with only those it did not finish.
    pub paths: Vec<PathBuf>,
    /// Removes what it is given (a waiting one is held when an earlier job
    /// on the same paths did not finish).
    pub destructive: bool,
    /// The finished report lists every source it handled, so a source it
    /// did not list was left undone (copy / move).
    pub exact: bool,
    /// Where the selection came from, to give it back (see the app).
    pub selection: Option<SelectionBack>,
    /// `paths` with links and `..` resolved (see [`Real`]).
    pub real: Real,
    /// For a delete: the jobs its worker left something alone for (see
    /// [`Queue::blockers`]). A later question about it names them too.
    pub stopped_by: StoppedBy,
    /// The host the paths are on (`None`: this computer).
    pub host: Option<String>,
    /// The ssh destination and port behind `host`, to know the same server
    /// under another name.
    pub at: Option<(String, Option<u16>)>,
    /// The finished report can be trusted source by source even when it
    /// left something out: only the sources not listed are held then.
    pub itemized: bool,
    /// `paths` and `real` normalized once, for overlap lookups (filled in by
    /// the queue when the job is enqueued and when `real` arrives).
    pub(crate) idx: Index,
}

impl Meta {
    /// Normalize the spelled and the resolved paths once.
    pub(crate) fn index(&mut self) {
        self.idx.spelled = PathSet::new(&self.paths);
        self.index_real();
    }

    fn index_real(&mut self) {
        self.idx.real = match &self.real {
            Real::Known(_) | Real::Partly(_) => PathSet::new(&self.real.resolved()),
            _ => PathSet::default(),
        };
    }

    /// The job left only `left` of its paths undone: from here on it stands
    /// for those alone. Nothing changes unless every one of them is a path of
    /// the job, or while the resolved paths are still to come (they would
    /// not line up).
    fn narrow_to(&mut self, left: &[PathBuf]) {
        if self.real == Real::Pending {
            return;
        }
        let left: HashSet<&PathBuf> = left.iter().collect();
        let keep: Vec<bool> = self.paths.iter().map(|p| left.contains(p)).collect();
        let kept = keep.iter().filter(|k| **k).count();
        if kept == 0 || kept < left.len() {
            return;
        }
        let mut at = keep.iter();
        self.paths.retain(|_| at.next() == Some(&true));
        // resolved paths are one for each path, in the same order
        let mut at = keep.iter();
        match &mut self.real {
            Real::Known(real) => real.retain(|_| at.next() == Some(&true)),
            Real::Partly(real) => real.retain(|_| at.next() == Some(&true)),
            _ => {}
        }
        self.index();
    }

    fn side(&self) -> Side<'_> {
        Side {
            nonempty: !self.paths.is_empty(),
            real: &self.real,
            spelled: &self.idx.spelled,
            real_set: &self.idx.real,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Index {
    spelled: PathSet,
    real: PathSet,
}

/// The resolved form of a job's paths, worked out on a worker thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Real {
    /// Not resolved, and not to be: only the spelled paths are compared.
    #[default]
    Spelled,
    /// Being resolved: until it is known, the job may be anywhere.
    Pending,
    Known(Vec<PathBuf>),
    /// Only some could be resolved: one place for each path of the job, in
    /// its order. The others are known as spelled, so a job still running
    /// may be anywhere.
    Partly(Vec<Option<PathBuf>>),
    /// None could be resolved: the job may be anywhere.
    Unknown,
}

impl Real {
    /// The paths that were resolved.
    fn resolved(&self) -> Vec<PathBuf> {
        match self {
            Real::Known(v) => v.clone(),
            Real::Partly(v) => v.iter().flatten().cloned().collect(),
            _ => Vec::new(),
        }
    }
}

/// Paths normalized once (see [`lexical`]), with every ancestor, so that
/// "is one of these inside, equal to, or outside this path" is a handful of
/// hash lookups instead of a pass over all of them.
#[derive(Debug, Clone, Default)]
pub(crate) struct PathSet {
    norm: Vec<PathBuf>,
    /// The paths themselves.
    exact: HashSet<PathBuf>,
    /// The paths and all their ancestors.
    all: HashSet<PathBuf>,
    /// One of the paths is empty: it holds every path (as `starts_with("")`).
    has_empty: bool,
}

impl PathSet {
    pub(crate) fn new(paths: &[PathBuf]) -> PathSet {
        let norm: Vec<PathBuf> = paths.iter().map(|p| lexical(p)).collect();
        let mut exact = HashSet::with_capacity(norm.len());
        let mut all = HashSet::new();
        for n in &norm {
            exact.insert(n.clone());
            for a in n.ancestors() {
                // an ancestor already in brings its own ancestors with it
                if !all.insert(a.to_path_buf()) {
                    break;
                }
            }
        }
        let has_empty = norm.iter().any(|n| n.as_os_str().is_empty());
        PathSet {
            norm,
            exact,
            all,
            has_empty,
        }
    }

    /// `q` (already normalized) is one of the paths, inside one, or holds one.
    fn hit(&self, q: &Path) -> bool {
        if self.norm.is_empty() {
            return false;
        }
        if self.has_empty || q.as_os_str().is_empty() {
            return true;
        }
        self.all.contains(q) || q.ancestors().any(|a| self.exact.contains(a))
    }

    /// Any path of `other` overlaps any path here.
    pub(crate) fn overlaps_set(&self, other: &PathSet) -> bool {
        other.norm.iter().any(|q| self.hit(q))
    }

    /// Any of `others` (spelled; normalized here once each) overlaps.
    pub(crate) fn overlaps_any(&self, others: &[PathBuf]) -> bool {
        others.iter().any(|q| self.hit(&lexical(q)))
    }
}

/// What a job left undone, for [`Queue::hold_after`].
struct Hold {
    id: JobId,
    nonempty: bool,
    spelled: PathSet,
    real: Real,
    real_set: PathSet,
}

/// What the overlap test needs to know about one job.
struct Side<'a> {
    nonempty: bool,
    real: &'a Real,
    spelled: &'a PathSet,
    real_set: &'a PathSet,
}

/// Whether job `a` touches job `b`. Spelled paths are compared lexically
/// (`.` / `..` folded, and case where the file system ignores it); resolved
/// paths are compared too; a job with a path that is not resolved yet, or
/// could not be, may touch anything.
fn touches(a: &Side, b: &Side) -> bool {
    if a.spelled.overlaps_set(b.spelled) {
        return true;
    }
    // resolved, spelled only, or (`None`) may be anywhere
    let resolved = |r: &Real| match r {
        Real::Known(_) => Some(true),
        // what could not be resolved has been narrowed away
        Real::Partly(v) if v.iter().all(Option::is_some) => Some(true),
        Real::Spelled => Some(false),
        _ => None,
    };
    match (resolved(a.real), resolved(b.real)) {
        (Some(true), Some(true)) => a.real_set.overlaps_set(b.real_set),
        // one side resolved, the other only spelled: the resolved paths
        // against the spelled ones
        (Some(true), Some(false)) => a.real_set.overlaps_set(b.spelled),
        (Some(false), Some(true)) => a.spelled.overlaps_set(b.real_set),
        (Some(false), Some(false)) => false,
        _ => a.nonempty,
    }
}

/// Resolve what a job works on: the folder holding each path with its links
/// resolved, plus the name (the item itself is not followed: a delete
/// removes a link, not what it points at). IO: call it on a worker.
pub fn resolve(paths: &[PathBuf]) -> Real {
    let out: Vec<Option<PathBuf>> = paths
        .iter()
        .map(|p| {
            let dir = std::fs::canonicalize(p.parent()?).ok()?;
            Some(dir.join(p.file_name()?))
        })
        .collect();
    if out.iter().all(Option::is_some) {
        Real::Known(out.into_iter().flatten().collect())
    } else if out.iter().all(Option::is_none) {
        Real::Unknown
    } else {
        Real::Partly(out)
    }
}

/// What stopped a delete, path by path: written by its worker, read from the
/// job it belongs to.
#[derive(Debug, Clone, Default)]
pub struct StoppedBy(Arc<Mutex<Vec<Stop>>>);

/// One path the job `by` kept a delete from, as the delete wrote it and
/// resolved.
#[derive(Debug, Clone)]
struct Stop {
    by: JobId,
    written: PathBuf,
    real: PathBuf,
}

impl StoppedBy {
    /// The jobs that kept a delete from something `probe` touches, as
    /// written or resolved.
    fn ids_on(&self, probe: &PathSet) -> Vec<JobId> {
        let Ok(v) = self.0.lock() else {
            return Vec::new();
        };
        v.iter()
            .filter(|s| probe.overlaps_any(&[s.written.clone(), s.real.clone()]))
            .map(|s| s.by)
            .collect()
    }

    fn add(&self, stops: impl IntoIterator<Item = Stop>) {
        if let Ok(mut v) = self.0.lock() {
            v.extend(stops);
        }
    }
}

/// What a delete's worker must not remove (see [`Queue::blockers`]).
#[derive(Debug, Clone, Default)]
pub struct Blockers {
    jobs: Vec<(JobId, Vec<PathBuf>)>,
    pub stopped_by: StoppedBy,
}

impl Blockers {
    /// [`blocked_by`], noting which jobs stopped it. IO: call it on a worker.
    pub fn stops(&self, paths: &[PathBuf]) -> Vec<(PathBuf, String)> {
        stopped(paths, &self.jobs, &self.stopped_by)
    }
}

/// The names that were selected when a job was confirmed, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionBack {
    pub panel: usize,
    pub server: Option<usize>,
    pub cwd: PathBuf,
    /// The list of found files the names were selected in (its identity),
    /// if it was one: the names are paths below `cwd` then.
    pub list: Option<usize>,
    pub names: Vec<std::ffi::OsString>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub percent: u8,
}

#[derive(Debug)]
pub struct Job<P> {
    pub id: JobId,
    pub meta: Meta,
    pub state: State,
    pub progress: Progress,
    /// Why it failed or was stopped.
    pub note: Option<String>,
    /// It was confirmed while another job was ahead of it: what it works on
    /// may have changed by the time it starts.
    pub waited: bool,
    /// Waiting for the user's answer to a question.
    pub asking: bool,
    /// How many items a [`State::Partial`] job left undone (0 = unknown).
    pub undone: usize,
    /// The list showed this finished job (see [`Queue::mark_seen`]).
    pub seen: bool,
    /// Ended short of its end with nothing gone wrong (see
    /// [`Queue::not_a_problem`]).
    harmless: bool,
    spec: Option<P>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enqueued {
    pub id: JobId,
    /// Jobs ahead of it (running + waiting); 0 = it starts now.
    pub ahead: usize,
}

#[derive(Debug)]
pub struct Start<P> {
    pub id: JobId,
    pub spec: P,
    pub waited: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cancel {
    /// It was waiting: gone from the line, nothing ran. The deletes held
    /// because of it (see [`Queue::finish`]).
    Removed(Vec<JobId>),
    /// It is running: the caller stops the worker and reports the end.
    Running,
    /// Not live (finished or unknown).
    NotLive,
}

#[derive(Debug)]
pub struct Queue<P> {
    live: VecDeque<Job<P>>,
    past: VecDeque<Job<P>>,
    next: JobId,
}

impl<P> Default for Queue<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> Queue<P> {
    pub fn new() -> Self {
        Self {
            live: VecDeque::new(),
            past: VecDeque::new(),
            next: 1,
        }
    }

    pub fn is_full(&self) -> bool {
        self.waiting() >= WAITING_CAP
    }

    pub fn enqueue(&mut self, mut meta: Meta, spec: P) -> Enqueued {
        meta.index();
        let id = self.next;
        self.next += 1;
        let ahead = self.live.len();
        self.live.push_back(Job {
            id,
            meta,
            state: State::Waiting,
            progress: Progress::default(),
            note: None,
            waited: ahead > 0,
            asking: false,
            undone: 0,
            seen: false,
            harmless: false,
            spec: Some(spec),
        });
        Enqueued { id, ahead }
    }

    /// The job that [`Self::next_start`] would hand out once none is running.
    pub fn next_waiting(&self) -> Option<&Job<P>> {
        self.live.iter().find(|j| j.state == State::Waiting)
    }

    /// Hand out the next job when none is running.
    pub fn next_start(&mut self) -> Option<Start<P>> {
        if self.running().is_some() {
            return None;
        }
        let job = self.live.iter_mut().find(|j| j.state == State::Waiting)?;
        let spec = job.spec.take()?;
        job.state = State::Running;
        // the running job leads the line
        let id = job.id;
        let waited = job.waited;
        let at = self.live.iter().position(|j| j.id == id)?;
        if let Some(j) = self.live.remove(at) {
            self.live.push_front(j);
        }
        Some(Start { id, spec, waited })
    }

    pub fn set_progress(&mut self, id: JobId, p: Progress) {
        if let Some(j) = self.live.iter_mut().find(|j| j.id == id) {
            j.progress = p;
        }
    }

    /// The job did not start when it was confirmed (something else held the
    /// slot): what it works on may change before it starts.
    pub fn set_waited(&mut self, id: JobId) {
        if let Some(j) = self.live.iter_mut().find(|j| j.id == id) {
            j.waited = true;
        }
    }

    /// The resolved form of a job's paths arrived.
    pub fn set_real(&mut self, id: JobId, real: Real) {
        if let Some(j) = self
            .live
            .iter_mut()
            .chain(self.past.iter_mut())
            .find(|j| j.id == id)
        {
            j.meta.real = real;
            j.meta.index_real();
        }
    }

    pub fn set_asking(&mut self, id: JobId, asking: bool) {
        if let Some(j) = self.live.iter_mut().find(|j| j.id == id) {
            j.asking = asking;
        }
    }

    /// The job ended. A failed or stopped one holds waiting deletes of the
    /// same paths; their ids come back.
    pub fn finish(&mut self, id: JobId, state: State, note: Option<String>) -> Vec<JobId> {
        let hold = match state {
            State::Failed | State::Cancelled => self
                .live
                .iter()
                .find(|j| j.id == id)
                .map(|j| j.meta.paths.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        self.finish_holding(id, state, note, &hold, 0)
    }

    /// [`Queue::finish`] with the paths the job left undone: later waiting
    /// deletes (and moves) that overlap any of them are held. `undone` is
    /// how many items it left (shown for a [`State::Partial`] job).
    pub fn finish_holding(
        &mut self,
        id: JobId,
        state: State,
        note: Option<String>,
        hold: &[PathBuf],
        undone: usize,
    ) -> Vec<JobId> {
        let Some(at) = self.live.iter().position(|j| j.id == id) else {
            return Vec::new();
        };
        let Some(mut job) = self.live.remove(at) else {
            return Vec::new();
        };
        job.state = state;
        job.note = note;
        job.asking = false;
        job.undone = undone;
        job.spec = None;
        // only a job that says item by item what it did is trusted to have
        // done the rest (a transfer may list what it did not check)
        if state == State::Partial && job.meta.itemized {
            job.meta.narrow_to(hold);
        }
        let held = self.hold_after(job.id, hold, &job.meta.real);
        self.remember(job);
        held
    }

    /// Job `after` left `paths` undone (or never ran): the waiting deletes
    /// and moves confirmed after it that touch them are not run, since what
    /// it was to do with them is not done.
    fn hold_after(&mut self, after: JobId, paths: &[PathBuf], real: &Real) -> Vec<JobId> {
        let mut held = Vec::new();
        // a held job leaves its own paths undone: what waits behind it and
        // touches those is held in turn
        let mut work = vec![Hold {
            id: after,
            nonempty: !paths.is_empty(),
            spelled: PathSet::new(paths),
            real: real.clone(),
            real_set: PathSet::new(&real.resolved()),
        }];
        while let Some(h) = work.pop() {
            if !h.nonempty {
                continue;
            }
            let why = crate::tr!(
                "앞 작업(#{})이 온전히 끝나지 않아 실행하지 않음",
                "Not run: the job before it (#{}) did not finish cleanly",
                h.id
            );
            let side = Side {
                nonempty: h.nonempty,
                real: &h.real,
                spelled: &h.spelled,
                real_set: &h.real_set,
            };
            let mut keep = VecDeque::new();
            for mut w in std::mem::take(&mut self.live) {
                let hit = w.state == State::Waiting
                    && w.id > h.id
                    && w.meta.destructive
                    && touches(&side, &w.meta.side());
                if hit {
                    held.push(w.id);
                    work.push(Hold {
                        id: w.id,
                        nonempty: !w.meta.paths.is_empty(),
                        spelled: w.meta.idx.spelled.clone(),
                        real: w.meta.real.clone(),
                        real_set: w.meta.idx.real.clone(),
                    });
                    w.state = State::Cancelled;
                    w.note = Some(why.clone());
                    w.spec = None;
                    self.remember(w);
                } else {
                    keep.push_back(w);
                }
            }
            self.live = keep;
        }
        held
    }

    /// List a job that ran beside the queue as finished. `id` is the
    /// caller's and must not be one the queue hands out; `what` is what it
    /// worked on, `note` how it ended.
    pub fn record(
        &mut self,
        id: JobId,
        kind: Kind,
        what: String,
        state: State,
        note: String,
        undone: usize,
    ) {
        self.remember(Job {
            id,
            meta: Meta {
                kind,
                from: what,
                ..Meta::default()
            },
            state,
            progress: Progress::default(),
            note: Some(note),
            waited: false,
            asking: false,
            undone,
            seen: false,
            harmless: false,
            spec: None,
        });
    }

    /// A finished job that is listed but not counted as a problem: another
    /// request took its place, nobody cancelled it and nothing failed.
    pub fn not_a_problem(&mut self, id: JobId) {
        if let Some(j) = self.past.iter_mut().find(|j| j.id == id) {
            j.harmless = true;
        }
    }

    /// Put a finished job in the list; the list stays bounded. The new one
    /// always stays. Of the others the successful ones go first, then what
    /// ran beside the queue. A queue job with a problem may still hold a
    /// delete back: it gives way only to a newer one of its sort, so the
    /// list may hold one job over the limit.
    fn remember(&mut self, job: Job<P>) {
        let guards = |j: &Job<P>| !j.meta.kind.beside() && j.state.problem();
        let new_guards = guards(&job);
        self.past.push_back(job);
        while self.past.len() > HISTORY_CAP {
            let older = || self.past.iter().take(self.past.len() - 1);
            let at = older()
                .position(|j| j.state == State::Done || j.harmless)
                .or_else(|| older().position(|j| j.meta.kind.beside()))
                .or_else(|| new_guards.then_some(0));
            let Some(at) = at else {
                break;
            };
            self.past.remove(at);
        }
    }

    pub fn cancel(&mut self, id: JobId) -> Cancel {
        let Some(at) = self.live.iter().position(|j| j.id == id) else {
            return Cancel::NotLive;
        };
        if self.live[at].state == State::Running {
            return Cancel::Running;
        }
        let mut held = Vec::new();
        if let Some(mut j) = self.live.remove(at) {
            j.state = State::Cancelled;
            j.spec = None;
            held = self.hold_after(j.id, &j.meta.paths, &j.meta.real);
            self.remember(j);
        }
        Cancel::Removed(held)
    }

    /// Drop every waiting job (the app is quitting); how many.
    pub fn drop_waiting(&mut self) -> usize {
        let before = self.live.len();
        self.live.retain(|j| j.state != State::Waiting);
        before - self.live.len()
    }

    /// Fail the waiting jobs for which `why` gives a reason; the ids of
    /// those, and of the deletes held because of them.
    pub fn fail_waiting_where(
        &mut self,
        why: impl Fn(&P) -> Option<String>,
    ) -> (Vec<JobId>, Vec<JobId>) {
        let mut failed = Vec::new();
        let mut gone = Vec::new();
        for mut j in std::mem::take(&mut self.live) {
            let reason = match (&j.state, &j.spec) {
                (State::Waiting, Some(spec)) => why(spec),
                _ => None,
            };
            match reason {
                Some(r) => {
                    failed.push(j.id);
                    j.state = State::Failed;
                    j.note = Some(r);
                    j.spec = None;
                    gone.push(j);
                }
                None => self.live.push_back(j),
            }
        }
        let mut held = Vec::new();
        for j in gone {
            held.extend(self.hold_after(j.id, &j.meta.paths, &j.meta.real));
            self.remember(j);
        }
        (failed, held)
    }

    pub fn running(&self) -> Option<&Job<P>> {
        self.live.iter().find(|j| j.state == State::Running)
    }

    pub fn waiting(&self) -> usize {
        self.live
            .iter()
            .filter(|j| j.state == State::Waiting)
            .count()
    }

    /// Running + waiting.
    pub fn active(&self) -> usize {
        self.live.len()
    }

    /// 1-based place among the waiting jobs.
    pub fn position(&self, id: JobId) -> Option<usize> {
        self.live
            .iter()
            .filter(|j| j.state == State::Waiting)
            .position(|j| j.id == id)
            .map(|i| i + 1)
    }

    pub fn get(&self, id: JobId) -> Option<&Job<P>> {
        self.live
            .iter()
            .chain(self.past.iter())
            .find(|j| j.id == id)
    }

    /// Running first, then waiting in order, then finished (newest first).
    pub fn rows(&self) -> Vec<&Job<P>> {
        self.live.iter().chain(self.past.iter().rev()).collect()
    }

    /// Forget the finished jobs; how many.
    pub fn clear_finished(&mut self) -> usize {
        let n = self.past.len();
        self.past.clear();
        n
    }

    /// The list drew its first `rows` rows: the finished jobs among them
    /// were seen, and only those may be dismissed when it closes.
    pub fn mark_seen(&mut self, rows: usize) {
        let live = self.live.len();
        let shown = rows.saturating_sub(live);
        let n = self.past.len();
        for j in self.past.iter_mut().rev().take(shown.min(n)) {
            j.seen = true;
        }
    }

    /// Forget the finished jobs the list has shown; how many.
    pub fn clear_seen(&mut self) -> usize {
        let before = self.past.len();
        self.past.retain(|j| !j.seen);
        before - self.past.len()
    }

    /// The finished jobs that ended badly and worked on any of `paths` on the
    /// same host (`None`: this computer), newest first.
    pub fn finished_problems_on(&self, paths: &[PathBuf], host: Option<&str>) -> Vec<&Job<P>> {
        self.finished_problems_where(paths, |m| m.host.as_deref() == host)
    }

    /// [`Queue::finished_problems_on`] with the caller saying which jobs ran
    /// on the host in question. Where a finished job's folder could not be
    /// resolved, its paths are compared as spelled: it is over, and would
    /// otherwise be met by every delete for as long as it is listed. One
    /// that is still being resolved may be anywhere. After those that match
    /// come the jobs that kept one of them from a path this delete touches
    /// (and so on), while listed.
    pub fn finished_problems_where(
        &self,
        paths: &[PathBuf],
        here: impl Fn(&Meta) -> bool,
    ) -> Vec<&Job<P>> {
        // the new delete is spelled only: what it touches is compared with
        // the job's spelled and resolved paths
        let mut probe = Meta {
            paths: paths.to_vec(),
            ..Meta::default()
        };
        probe.index();
        let probe = probe.side();
        // the resolved part of it; the spelled paths are compared anyway
        let in_part = Real::Known(Vec::new());
        let listed = |j: &&Job<P>| j.state.problem() && here(&j.meta);
        let mut found: Vec<&Job<P>> = (self.past.iter().rev())
            .filter(listed)
            .filter(|j| {
                let mut theirs = j.meta.side();
                match theirs.real {
                    Real::Unknown => theirs.real = &Real::Spelled,
                    Real::Partly(_) => theirs.real = &in_part,
                    _ => {}
                }
                touches(&theirs, &probe)
            })
            .collect();
        // each job is added once, so this ends
        let mut seen: HashSet<JobId> = found.iter().map(|j| j.id).collect();
        let mut at = 0;
        while at < found.len() {
            for id in found[at].meta.stopped_by.ids_on(probe.spelled) {
                if let Some(j) = self.past.iter().find(|j| j.id == id).filter(listed)
                    && seen.insert(id)
                {
                    found.push(j);
                }
            }
            at += 1;
        }
        found
    }

    /// The resolved paths of the finished jobs that ended badly (this
    /// computer only): a delete stops at the worker when what it removes
    /// turns out to be one of them, however it was spelled.
    pub fn problem_reals(&self) -> Vec<(JobId, Vec<PathBuf>)> {
        self.past
            .iter()
            .filter(|j| j.state.problem() && j.meta.host.is_none())
            .filter_map(|j| {
                let v = j.meta.real.resolved();
                (!v.is_empty()).then_some((j.id, v))
            })
            .collect()
    }

    /// What the worker of a delete must leave alone. `asked` are the jobs the
    /// second question listed and the user said yes to: those no longer stop
    /// anything. Every other one still does.
    pub fn blockers(&self, asked: &[JobId]) -> Blockers {
        let mut jobs = self.problem_reals();
        jobs.retain(|(id, _)| !asked.contains(id));
        Blockers {
            jobs,
            stopped_by: StoppedBy::default(),
        }
    }

    pub fn has_finished(&self) -> bool {
        !self.past.is_empty()
    }

    /// Any finished job ended badly.
    pub fn has_problem(&self) -> bool {
        self.problems() > 0
    }

    /// How many finished jobs ended badly (failed or stopped).
    pub fn problems(&self) -> usize {
        self.past
            .iter()
            .filter(|j| j.state.problem() && !j.harmless)
            .count()
    }
}

/// What a source was when the job was confirmed. Only the kind: a job that
/// waits may legitimately find a file with new content (an earlier job wrote
/// it, as it would by hand), but never a folder where a file was, or the
/// other way round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrcKind {
    File,
    Dir,
    Link,
}

impl SrcKind {
    pub fn label(self) -> &'static str {
        use crate::i18n::t;
        match self {
            SrcKind::File => t("파일", "file"),
            SrcKind::Dir => t("폴더", "folder"),
            SrcKind::Link => t("링크", "link"),
        }
    }

    /// What `path` is now (not following links); `None` when it is gone.
    pub fn now(path: &Path) -> Option<SrcKind> {
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(if m.file_type().is_symlink() {
            SrcKind::Link
        } else if m.is_dir() {
            SrcKind::Dir
        } else {
            SrcKind::File
        })
    }
}

/// The expected sources that are gone or became something else, with the
/// reason to show. Reads the disk: call it on a worker, not the UI thread.
pub fn changed_since(expect: &[(PathBuf, SrcKind)]) -> Vec<(PathBuf, String)> {
    expect
        .iter()
        .filter_map(|(path, was)| {
            let why = match SrcKind::now(path) {
                Some(now) if now == *was => return None,
                None => crate::tr!(
                    "없어져서 건너뜀: {}",
                    "Skipped, it is gone: {}",
                    crate::platform::shown(path)
                ),
                Some(now) => crate::tr!(
                    "바뀌어서 건너뜀: {} ({} → {})",
                    "Skipped, it changed: {} ({} → {})",
                    crate::platform::shown(path),
                    was.label(),
                    now.label()
                ),
            };
            Some((path.clone(), why))
        })
        .collect()
}

/// What a source to be deleted looked like when the delete was confirmed.
/// A delete that waited runs only on what it was confirmed on: any change,
/// even one an earlier queued job made, holds it (the safe side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    pub kind: SrcKind,
    pub size: u64,
    pub mtime: Option<std::time::SystemTime>,
}

impl Stamp {
    /// What `path` is now (not following links); `None` when it is gone.
    pub fn now(path: &Path) -> Option<Stamp> {
        let m = std::fs::symlink_metadata(path).ok()?;
        let kind = if m.file_type().is_symlink() {
            SrcKind::Link
        } else if m.is_dir() {
            SrcKind::Dir
        } else {
            SrcKind::File
        };
        Some(Stamp {
            kind,
            size: m.len(),
            mtime: m.modified().ok(),
        })
    }

    /// The same thing still. A file: size and time. A folder: its kind only:
    /// its own time moves whenever an entry is added, moved out or removed,
    /// and "move something out, then delete the folder" must work; what is
    /// inside is not walked (not cheap). A link: its kind (the listing's size
    /// and time for links are not trusted to match).
    fn same_as(&self, now: &Stamp) -> bool {
        self.kind == now.kind
            && match self.kind {
                SrcKind::File => self.size == now.size && self.mtime == now.mtime,
                SrcKind::Dir | SrcKind::Link => true,
            }
    }
}

/// [`changed_since`] for deletes: kind, and size and time too. Reads the
/// disk: call it on a worker.
pub fn stamps_changed_since(expect: &[(PathBuf, Stamp)]) -> Vec<(PathBuf, String)> {
    expect
        .iter()
        .filter_map(|(path, was)| {
            let why = match Stamp::now(path) {
                Some(now) if was.same_as(&now) => return None,
                None => crate::tr!(
                    "없어져서 건너뜀: {}",
                    "Skipped, it is gone: {}",
                    crate::platform::shown(path)
                ),
                Some(_) => crate::tr!(
                    "확인한 뒤 바뀌어서 지우지 않음: {}",
                    "Not deleted, it changed since it was confirmed: {}",
                    crate::platform::shown(path)
                ),
            };
            Some((path.clone(), why))
        })
        .collect()
}

/// One line of the job list: `#3 running 45%  Copy   a.txt → /dst`.
pub fn row_text<P>(j: &Job<P>) -> String {
    use crate::ui::{fit_width, tail_width};
    let state = match j.state {
        // (Enter on the row opens the question)
        State::Running if j.asking => crate::tr!("Enter: 답하기", "Enter: answer"),
        State::Running => format!("{} {}%", j.state.label(), j.progress.percent),
        State::Waiting if j.asking => crate::tr!("질문 대기", "asking"),
        State::Partial if j.undone > 0 => {
            crate::tr!("완료·{}개 못함", "done, {} left", j.undone)
        }
        s => s.label().to_string(),
    };
    if j.meta.kind.beside() {
        return beside_line(&state, j.meta.kind, &j.meta.from);
    }
    format!(
        "{} {} {} {} → {}",
        fit_width(&format!("#{}", j.id), 4),
        fit_width(&state, 14),
        fit_width(j.meta.kind.label(), 10),
        fit_width(&tail_width(&j.meta.from, 18), 18),
        tail_width(&j.meta.to, 25)
    )
}

/// A job that runs beside the queue (it neither waits in it nor holds it
/// up), as the list shows it while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beside {
    pub id: JobId,
    pub kind: Kind,
    pub what: String,
    pub cancelling: bool,
}

/// A row of a job that has no number and no "from → to".
fn beside_line(state: &str, kind: Kind, what: &str) -> String {
    use crate::ui::fit_width;
    format!(
        "{} {} {} {}",
        fit_width("-", 4),
        fit_width(state, 14),
        fit_width(kind.label(), 10),
        crate::dialog::middle(what, 46)
    )
}

fn beside_text(b: &Beside) -> String {
    let state = if b.cancelling {
        crate::i18n::t("취소 중", "cancelling")
    } else {
        State::Running.label()
    };
    beside_line(state, b.kind, &b.what)
}

/// The rows of the list, each with whether it is over: the running and the
/// waiting jobs, what runs beside them, then the finished jobs.
pub fn list_ids<P>(q: &Queue<P>, beside: &[Beside]) -> Vec<(JobId, bool)> {
    let mut ids: Vec<_> = q
        .rows()
        .iter()
        .map(|j| (j.id, j.state.finished()))
        .collect();
    let at = q.active();
    ids.splice(at..at, beside.iter().map(|b| (b.id, false)));
    ids
}

/// The job list as a popup menu, the cursor on row `cursor` of [`list_ids`].
pub fn list_menu<P>(q: &Queue<P>, beside: &[Beside], cursor: usize) -> crate::menu::Menu {
    let mut rows: Vec<String> = q.rows().iter().map(|j| row_text(j)).collect();
    let at = q.active();
    rows.splice(at..at, beside.iter().map(beside_text));
    let title = crate::tr!(
        "작업 목록 ({}) · Del 취소 · c 지우기 · Esc 닫기",
        "Jobs ({}) · Del cancel · c clear · Esc close",
        rows.len()
    );
    let items = if rows.is_empty() {
        vec![crate::i18n::t("작업 없음", "No jobs").to_string()]
    } else {
        rows
    };
    crate::menu::Menu::new(&title, items, cursor)
}

/// The paths that turn out, once resolved, to be among what a finished job
/// that ended badly worked on, with the reason. IO: call it on a worker.
/// A path that cannot be resolved is let through (a spelled overlap was
/// asked about when the delete was confirmed).
pub fn blocked_by(paths: &[PathBuf], blockers: &[(JobId, Vec<PathBuf>)]) -> Vec<(PathBuf, String)> {
    stopped(paths, blockers, &StoppedBy::default())
}

fn stopped(
    paths: &[PathBuf],
    blockers: &[(JobId, Vec<PathBuf>)],
    by: &StoppedBy,
) -> Vec<(PathBuf, String)> {
    if blockers.is_empty() {
        return Vec::new();
    }
    // each blocker's paths normalized once, each folder resolved once
    let sets: Vec<(JobId, PathSet)> = blockers
        .iter()
        .map(|(id, theirs)| (*id, PathSet::new(theirs)))
        .collect();
    let mut folders: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    paths
        .iter()
        .filter_map(|p| {
            let (parent, name) = (p.parent()?, p.file_name()?);
            let dir = folders
                .entry(parent.to_path_buf())
                .or_insert_with(|| std::fs::canonicalize(parent).ok())
                .as_ref()?;
            let real = [dir.join(name)];
            let mut hits = (sets.iter())
                .filter(|(_, set)| set.overlaps_any(&real))
                .map(|(id, _)| *id);
            let id = hits.next()?;
            by.add(std::iter::once(id).chain(hits).map(|by| Stop {
                by,
                written: p.clone(),
                real: real[0].clone(),
            }));
            let why = crate::tr!(
                "앞 작업(#{id})이 온전히 끝나지 않아 지우지 않음: {}",
                "Not deleted, job #{id} did not finish cleanly: {}",
                crate::platform::shown(p)
            );
            Some((p.clone(), why))
        })
        .collect()
}

/// `path` with `.` and `..` folded, without touching the disk, and lowered
/// where the file system ignores case (macOS, Windows).
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(n) => {
                if cfg!(any(target_os = "macos", windows)) {
                    out.push(n.to_string_lossy().to_lowercase());
                } else {
                    out.push(n);
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The straightforward test, kept as the reference for [`PathSet`].
    fn overlaps(a: &Path, b: &Path) -> bool {
        let (a, b) = (lexical(a), lexical(b));
        a.starts_with(&b) || b.starts_with(&a)
    }

    fn meta(kind: Kind, paths: &[&str]) -> Meta {
        Meta {
            kind,
            from: "a".into(),
            to: "b".into(),
            paths: paths.iter().map(PathBuf::from).collect(),
            destructive: kind == Kind::Trash,
            ..Default::default()
        }
    }

    fn q() -> Queue<&'static str> {
        Queue::new()
    }

    #[test]
    fn first_job_starts_now_later_ones_report_their_place() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        let b = q.enqueue(meta(Kind::Move, &["/b"]), "B");
        let c = q.enqueue(meta(Kind::Copy, &["/c"]), "C");
        assert_eq!((a.ahead, b.ahead, c.ahead), (0, 1, 2));
        assert_ne!(a.id, b.id);
        assert_eq!(q.active(), 3);
        assert_eq!(q.waiting(), 3, "nothing started yet");
        let s = q.next_start().unwrap();
        assert_eq!((s.id, s.spec, s.waited), (a.id, "A", false));
        assert_eq!(q.waiting(), 2);
        assert_eq!(q.position(b.id), Some(1));
        assert_eq!(q.position(c.id), Some(2));
        assert_eq!(q.running().unwrap().id, a.id);
    }

    #[test]
    fn only_one_runs_and_order_is_kept() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        let b = q.enqueue(meta(Kind::Copy, &["/b"]), "B");
        let c = q.enqueue(meta(Kind::Copy, &["/c"]), "C");
        assert_eq!(q.next_start().unwrap().id, a.id);
        assert!(q.next_start().is_none(), "A still runs");
        q.finish(a.id, State::Done, None);
        let s = q.next_start().unwrap();
        assert_eq!((s.id, s.waited), (b.id, true));
        assert!(q.next_start().is_none());
        q.finish(b.id, State::Failed, Some("boom".into()));
        assert_eq!(
            q.next_start().unwrap().id,
            c.id,
            "a failure does not stop the line"
        );
    }

    #[test]
    fn finished_jobs_move_to_the_list_with_their_state() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        q.next_start();
        q.set_progress(
            a.id,
            Progress {
                done: 1,
                total: 4,
                percent: 25,
            },
        );
        assert_eq!(q.running().unwrap().progress.percent, 25);
        q.finish(a.id, State::Failed, Some("disk full".into()));
        assert!(q.running().is_none());
        assert_eq!(q.active(), 0);
        let j = q.get(a.id).unwrap();
        assert_eq!(j.state, State::Failed);
        assert_eq!(j.note.as_deref(), Some("disk full"));
        assert!(q.has_finished() && q.has_problem());
    }

    #[test]
    fn rows_run_first_then_waiting_then_finished_newest_first() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        let b = q.enqueue(meta(Kind::Copy, &["/b"]), "B");
        let c = q.enqueue(meta(Kind::Copy, &["/c"]), "C");
        q.next_start();
        q.finish(a.id, State::Done, None);
        q.next_start();
        q.finish(b.id, State::Done, None);
        let d = q.enqueue(meta(Kind::Copy, &["/d"]), "D");
        let ids: Vec<JobId> = q.rows().iter().map(|j| j.id).collect();
        assert_eq!(ids, vec![c.id, d.id, b.id, a.id]);
    }

    #[test]
    fn cancelling_a_waiting_job_leaves_the_others_alone() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        let b = q.enqueue(meta(Kind::Copy, &["/b"]), "B");
        let c = q.enqueue(meta(Kind::Copy, &["/c"]), "C");
        q.next_start();
        assert_eq!(q.cancel(b.id), Cancel::Removed(vec![]));
        assert_eq!(q.get(b.id).unwrap().state, State::Cancelled);
        assert_eq!(q.running().unwrap().id, a.id);
        assert_eq!(q.position(c.id), Some(1));
        assert_eq!(q.cancel(b.id), Cancel::NotLive, "already gone");
        assert_eq!(q.cancel(999), Cancel::NotLive);
    }

    #[test]
    fn a_recorded_job_is_listed_as_over_and_is_not_live() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        q.next_start();
        q.record(
            900,
            Kind::Archive,
            "my file's 한글.zip".into(),
            State::Failed,
            "boom".into(),
            0,
        );
        assert_eq!((q.active(), q.waiting()), (1, 0));
        assert_eq!(q.running().unwrap().id, a.id);
        assert_eq!(q.cancel(900), Cancel::NotLive);
        assert_eq!(q.problems(), 1);
        let j = q.get(900).unwrap();
        assert_eq!(j.note.as_deref(), Some("boom"));
        let line = row_text(j);
        assert!(line.starts_with("-    "), "{line}");
        assert!(line.ends_with("my file's 한글.zip"), "{line}");
        // it names no paths: it holds no delete back
        assert!(q.finished_problems_on(&["/a".into()], None).is_empty());
    }

    #[test]
    fn recorded_jobs_stay_within_the_limit_and_go_before_queued_problems() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Move, &["/a"]), "A");
        q.next_start();
        q.finish(a.id, State::Failed, None);
        for i in 0..HISTORY_CAP * 2 {
            let id = 900 + i as JobId;
            q.record(id, Kind::Checksum, "x".into(), State::Failed, "e".into(), 0);
        }
        assert_eq!(q.rows().len(), HISTORY_CAP);
        assert!(q.get(a.id).is_some(), "it may still hold a delete back");
    }

    #[test]
    fn cancelling_the_running_job_is_left_to_the_caller() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        let b = q.enqueue(meta(Kind::Copy, &["/b"]), "B");
        q.next_start();
        assert_eq!(q.cancel(a.id), Cancel::Running);
        assert_eq!(
            q.running().unwrap().state,
            State::Running,
            "ends when the worker does"
        );
        q.finish(a.id, State::Cancelled, None);
        assert_eq!(
            q.next_start().unwrap().id,
            b.id,
            "the next job is not affected"
        );
    }

    /// 20 queued jobs that failed; their ids, oldest first.
    fn full_of_queued_problems(q: &mut Queue<&'static str>) -> Vec<JobId> {
        (0..HISTORY_CAP)
            .map(|i| {
                let path = format!("/p{i}");
                let j = q.enqueue(meta(Kind::Move, &[&path]), "p");
                q.next_start();
                q.finish(j.id, State::Failed, None);
                j.id
            })
            .collect()
    }

    #[test]
    fn a_new_record_is_kept_and_no_queued_problem_gives_way_to_it() {
        for state in [State::Done, State::Failed] {
            let mut q = q();
            let guards = full_of_queued_problems(&mut q);
            for id in [900, 901, 902] {
                q.record(id, Kind::Checksum, "x".into(), state, "n".into(), 0);
                assert!(q.get(id).is_some(), "{state:?}: the new one is shown");
                // one over the limit at most
                assert_eq!(q.rows().len(), HISTORY_CAP + 1);
                assert!(guards.iter().all(|g| q.get(*g).is_some()));
            }
        }
        // a queued job that went well is the same
        let mut q = q();
        let guards = full_of_queued_problems(&mut q);
        let ok = q.enqueue(meta(Kind::Copy, &["/ok"]), "ok");
        q.next_start();
        q.finish(ok.id, State::Done, None);
        assert!(q.get(ok.id).is_some() && q.get(guards[0]).is_some());
        // a newer queued problem takes the oldest one's place, as ever
        let bad = q.enqueue(meta(Kind::Copy, &["/bad"]), "bad");
        q.next_start();
        q.finish(bad.id, State::Failed, None);
        assert_eq!(q.rows().len(), HISTORY_CAP);
        assert!(q.get(guards[0]).is_none() && q.get(guards[1]).is_some());
        assert!(q.get(ok.id).is_none() && q.get(bad.id).is_some());
    }

    #[test]
    fn history_is_bounded_and_keeps_problems_longest() {
        let mut q = q();
        let bad = q.enqueue(meta(Kind::Copy, &["/bad"]), "bad");
        q.next_start();
        q.finish(bad.id, State::Failed, Some("x".into()));
        for i in 0..(HISTORY_CAP + 5) {
            let j = q.enqueue(meta(Kind::Copy, &["/ok"]), "ok");
            let s = q.next_start().unwrap();
            q.finish(s.id, State::Done, None);
            let _ = i;
            let _ = j;
        }
        let rows = q.rows();
        assert_eq!(rows.len(), HISTORY_CAP);
        assert!(rows.iter().any(|j| j.id == bad.id), "the failed one stays");
        // the newest successful ones are the ones kept
        assert_eq!(rows[0].state, State::Done);
    }

    #[test]
    fn history_of_only_problems_drops_the_oldest() {
        let mut q = q();
        let mut ids = Vec::new();
        for _ in 0..(HISTORY_CAP + 2) {
            let j = q.enqueue(meta(Kind::Copy, &["/p"]), "p");
            q.next_start();
            q.finish(j.id, State::Failed, None);
            ids.push(j.id);
        }
        assert_eq!(q.rows().len(), HISTORY_CAP);
        assert!(q.get(ids[0]).is_none() && q.get(ids[1]).is_none());
        assert!(q.get(*ids.last().unwrap()).is_some());
    }

    #[test]
    fn clear_finished_keeps_live_jobs() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        let b = q.enqueue(meta(Kind::Copy, &["/b"]), "B");
        q.next_start();
        q.finish(a.id, State::Failed, None);
        assert_eq!(q.clear_finished(), 1);
        assert!(!q.has_finished());
        assert_eq!(q.position(b.id), Some(1));
    }

    #[test]
    fn a_failed_copy_holds_waiting_deletes_of_the_same_paths_only() {
        let mut q = q();
        let copy = q.enqueue(meta(Kind::Copy, &["/data/x"]), "copy");
        let del_same = q.enqueue(meta(Kind::Trash, &["/data/x"]), "del-same");
        let del_inside = q.enqueue(meta(Kind::Trash, &["/data/x/deep"]), "del-inside");
        let del_parent = q.enqueue(meta(Kind::Trash, &["/data"]), "del-parent");
        let del_other = q.enqueue(meta(Kind::Trash, &["/other"]), "del-other");
        let mv = q.enqueue(meta(Kind::Move, &["/data/x"]), "move");
        q.next_start();
        let held = q.finish(copy.id, State::Failed, Some("e".into()));
        assert_eq!(held, vec![del_same.id, del_inside.id, del_parent.id]);
        for id in &held {
            let j = q.get(*id).unwrap();
            assert_eq!(j.state, State::Cancelled);
            assert!(j.note.is_some(), "says why");
        }
        assert_eq!(q.waiting(), 2);
        assert_eq!(q.next_start().unwrap().id, del_other.id);
        let _ = mv;
    }

    #[test]
    fn a_job_failed_before_it_started_holds_waiting_deletes_too() {
        // an upload of /x and a delete of /x wait; the server drops
        let mut q = q();
        let busy = q.enqueue(meta(Kind::Copy, &["/other"]), "busy");
        let up = q.enqueue(meta(Kind::Copy, &["/x"]), "upload");
        let del = q.enqueue(meta(Kind::Trash, &["/x"]), "delete");
        let del_other = q.enqueue(meta(Kind::Trash, &["/y"]), "other delete");
        q.next_start();
        let (failed, held) = q.fail_waiting_where(|s| (*s == "upload").then(|| "down".to_string()));
        assert_eq!((failed, held), (vec![up.id], vec![del.id]));
        assert_eq!(q.get(del.id).unwrap().state, State::Cancelled);
        assert!(
            q.get(del.id)
                .unwrap()
                .note
                .as_deref()
                .unwrap()
                .contains(&format!("#{}", up.id))
        );
        assert_eq!(q.waiting(), 1);
        q.finish(busy.id, State::Done, None);
        assert_eq!(q.next_start().unwrap().id, del_other.id);
    }

    #[test]
    fn cancelling_a_waiting_job_holds_waiting_deletes_of_its_paths() {
        let mut q = q();
        q.enqueue(meta(Kind::Copy, &["/busy"]), "busy");
        let copy = q.enqueue(meta(Kind::Copy, &["/x"]), "copy");
        let del = q.enqueue(meta(Kind::Trash, &["/x/inner"]), "delete");
        let keep = q.enqueue(meta(Kind::Trash, &["/z"]), "other");
        q.next_start();
        assert_eq!(q.cancel(copy.id), Cancel::Removed(vec![del.id]));
        assert_eq!(q.get(del.id).unwrap().state, State::Cancelled);
        assert_eq!(q.position(keep.id), Some(1));
    }

    #[test]
    fn a_cancelled_job_holds_deletes_but_a_done_one_does_not() {
        let mut q = q();
        let c1 = q.enqueue(meta(Kind::Copy, &["/x"]), "c1");
        let d1 = q.enqueue(meta(Kind::Trash, &["/x"]), "d1");
        q.next_start();
        assert_eq!(q.finish(c1.id, State::Cancelled, None), vec![d1.id]);
        let c2 = q.enqueue(meta(Kind::Copy, &["/y"]), "c2");
        let d2 = q.enqueue(meta(Kind::Trash, &["/y"]), "d2");
        q.next_start();
        assert!(q.finish(c2.id, State::Done, None).is_empty());
        assert_eq!(q.next_start().unwrap().id, d2.id);
    }

    #[test]
    fn dropping_the_waiting_jobs_for_quit() {
        let mut q = q();
        q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        q.enqueue(meta(Kind::Copy, &["/b"]), "B");
        q.enqueue(meta(Kind::Copy, &["/c"]), "C");
        q.next_start();
        assert_eq!(q.drop_waiting(), 2);
        assert_eq!(q.waiting(), 0);
        assert_eq!(q.active(), 1, "the running one is the caller's to stop");
    }

    #[test]
    fn waiting_jobs_can_be_failed_by_a_rule() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "keep");
        let b = q.enqueue(meta(Kind::Copy, &["/b"]), "drop");
        let c = q.enqueue(meta(Kind::Copy, &["/c"]), "drop");
        q.next_start();
        let (hit, held) = q.fail_waiting_where(|s| (*s == "drop").then(|| "host gone".to_string()));
        assert_eq!(hit, vec![b.id, c.id]);
        assert!(held.is_empty());
        assert_eq!(q.get(b.id).unwrap().state, State::Failed);
        assert_eq!(q.get(b.id).unwrap().note.as_deref(), Some("host gone"));
        assert_eq!(
            q.running().unwrap().id,
            a.id,
            "the running job is not judged here"
        );
    }

    #[test]
    fn the_line_has_a_limit() {
        let mut q = q();
        for _ in 0..WAITING_CAP {
            assert!(!q.is_full());
            q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        }
        assert!(q.is_full());
    }

    #[test]
    fn a_job_held_back_by_something_else_counts_as_having_waited() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        assert!(!q.get(a.id).unwrap().waited);
        q.set_waited(a.id);
        assert!(q.next_start().unwrap().waited);
    }

    #[test]
    fn asking_is_shown_on_the_job() {
        let mut q = q();
        let a = q.enqueue(meta(Kind::Copy, &["/a"]), "A");
        q.next_start();
        q.set_asking(a.id, true);
        assert!(q.running().unwrap().asking);
        q.set_asking(a.id, false);
        assert!(!q.running().unwrap().asking);
    }

    #[test]
    fn labels_are_translated() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(Kind::Copy.label(), "Copy");
            assert_eq!(State::Waiting.label(), "waiting");
        });
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            assert_eq!(Kind::Trash.label(), "삭제");
            assert_eq!(State::Failed.label(), "실패");
        });
    }

    #[test]
    fn overlap_is_by_whole_path_components() {
        assert!(overlaps(Path::new("/a/b"), Path::new("/a")));
        assert!(overlaps(Path::new("/a"), Path::new("/a/b")));
        assert!(overlaps(Path::new("/a"), Path::new("/a")));
        assert!(!overlaps(Path::new("/ab"), Path::new("/a")));
    }

    #[test]
    fn a_done_job_that_left_items_undone_holds_only_the_deletes_that_touch_them() {
        let mut q = q();
        let c = q.enqueue(meta(Kind::Copy, &["/x/a", "/x/b"]), "copy");
        let da = q.enqueue(meta(Kind::Trash, &["/x/a"]), "delete a");
        let db = q.enqueue(meta(Kind::Trash, &["/x/b"]), "delete b");
        q.next_start();
        let held = q.finish_holding(c.id, State::Partial, None, &[PathBuf::from("/x/b")], 1);
        assert_eq!(held, vec![db.id]);
        assert_eq!(q.get(c.id).unwrap().undone, 1);
        assert!(q.has_problem(), "a partial job counts as a problem");
        assert_eq!(q.next_start().unwrap().id, da.id);
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert!(row_text(q.get(c.id).unwrap()).contains("done, 1 left"));
        });
    }

    #[test]
    fn a_move_waiting_behind_a_job_that_left_its_source_is_held_too() {
        let mut q = q();
        let c = q.enqueue(meta(Kind::Copy, &["/x/a"]), "copy");
        let mut mv = meta(Kind::Move, &["/x/a"]);
        mv.destructive = true;
        let m = q.enqueue(mv, "move");
        q.next_start();
        assert_eq!(q.finish(c.id, State::Failed, None), vec![m.id]);
    }

    #[test]
    fn a_held_move_holds_what_waits_behind_it() {
        let mut q = q();
        let c = q.enqueue(meta(Kind::Copy, &["/x/a"]), "copy");
        let mut mv = meta(Kind::Move, &["/x/a", "/x/b"]);
        mv.destructive = true;
        let m = q.enqueue(mv, "move");
        let d = q.enqueue(meta(Kind::Trash, &["/x/b"]), "delete b");
        let other = q.enqueue(meta(Kind::Trash, &["/y"]), "other");
        q.next_start();
        let mut held = q.finish_holding(c.id, State::Partial, None, &[PathBuf::from("/x/a")], 1);
        held.sort();
        assert_eq!(held, vec![m.id, d.id]);
        assert_eq!(q.next_start().unwrap().id, other.id);
    }

    #[test]
    fn a_skip_holds_only_what_was_left_of_a_resolved_job() {
        let mut q = q();
        let real = |p: &[&str]| Real::Known(p.iter().map(PathBuf::from).collect());
        let mut m = meta(Kind::Copy, &["/s/a", "/s/이 b's"]);
        m.itemized = true;
        let c = q.enqueue(m, "copy");
        q.set_real(c.id, real(&["/r/a", "/r/이 b's"]));
        q.next_start();
        let done = q.enqueue(meta(Kind::Trash, &["/s/a"]), "delete a");
        q.set_real(done.id, real(&["/r/a"]));
        let left = q.enqueue(meta(Kind::Trash, &["/s/이 b's"]), "delete b");
        q.set_real(left.id, real(&["/r/이 b's"]));
        let hold = [PathBuf::from("/s/이 b's")];
        let held = q.finish_holding(c.id, State::Partial, None, &hold, 1);
        assert_eq!(held, vec![left.id]);
        // a delete confirmed afterwards meets only what was left, too
        assert!(q.finished_problems_on(&["/s/a".into()], None).is_empty());
        assert!(!q.finished_problems_on(&hold, None).is_empty());
        let reals = q.problem_reals();
        assert!(reals.iter().all(|(_, v)| !v.contains(&"/r/a".into())));
    }

    #[test]
    fn a_job_that_does_not_say_item_by_item_what_it_did_stays_whole() {
        // a transfer (rsync) may list as done what it did not check: what it
        // left is not narrowed, a later delete of any of its sources is asked
        let mut q = q();
        let real = |p: &[&str]| Real::Known(p.iter().map(PathBuf::from).collect());
        let c = q.enqueue(meta(Kind::Copy, &["/s/a", "/s/b"]), "send");
        q.set_real(c.id, real(&["/r/a", "/r/b"]));
        q.next_start();
        q.finish_holding(c.id, State::Partial, None, &[PathBuf::from("/s/b")], 1);
        assert!(!q.finished_problems_on(&["/s/a".into()], None).is_empty());
        let reals = q.problem_reals();
        assert!(reals.iter().any(|(_, v)| v.contains(&"/r/a".into())));
    }

    #[test]
    fn a_failed_job_whose_folder_was_not_checked_only_asks_about_its_own_paths() {
        let mut q = q();
        let id = q.enqueue(meta(Kind::Move, &["/gone/한글 a's"]), "A").id;
        q.set_real(id, Real::Unknown);
        q.next_start();
        q.finish(id, State::Failed, None);
        let other = [PathBuf::from("/x/y")];
        assert!(q.finished_problems_on(&other, None).is_empty());
        let own = [PathBuf::from("/gone/한글 a's")];
        assert!(!q.finished_problems_on(&own, None).is_empty());
    }

    #[test]
    fn a_failed_job_whose_folder_is_still_being_checked_asks_about_any_path() {
        // a slow or stuck mount: the delete may reach the same data by a link,
        // and the worker has nothing resolved to stop it with
        let mut q = q();
        let id = q.enqueue(meta(Kind::Move, &["/slow/한글 a's"]), "A").id;
        q.set_real(id, Real::Pending);
        q.next_start();
        q.finish(id, State::Failed, None);
        let other = [PathBuf::from("/x/y")];
        assert!(!q.finished_problems_on(&other, None).is_empty());
        assert!(q.problem_reals().is_empty());
    }

    #[test]
    fn a_source_that_cannot_be_resolved_does_not_lose_the_others() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        let file = root.join("data/한글 a's.txt");
        std::fs::write(&file, "x").unwrap();
        let gone = root.join("gone/x");
        let sources = [gone.clone(), file.clone()];
        let mut q = q();
        let m = Meta {
            kind: Kind::Copy,
            paths: sources.to_vec(),
            ..Meta::default()
        };
        let id = q.enqueue(m, "A").id;
        q.set_real(id, resolve(&sources));
        q.next_start();
        q.finish(id, State::Failed, None);
        assert_eq!(q.problem_reals(), vec![(id, vec![file.clone()])]);
        assert!(!q.finished_problems_on(&[gone], None).is_empty());
        assert!(
            q.finished_problems_on(&[root.join("other")], None)
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_partly_resolved_job_is_met_through_links() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        let file = root.join("data/한글 a's.txt");
        std::fs::write(&file, "x").unwrap();
        std::os::unix::fs::symlink(root.join("data"), root.join("lnk")).unwrap();
        let linked = root.join("lnk/한글 a's.txt");
        let sources = [root.join("gone/x"), linked.clone()];
        let mut q = q();
        let m = Meta {
            kind: Kind::Copy,
            paths: sources.to_vec(),
            ..Meta::default()
        };
        let id = q.enqueue(m, "A").id;
        q.set_real(id, resolve(&sources));
        q.next_start();
        q.finish(id, State::Failed, None);
        // the job went through the link: a delete by the real path is asked
        assert!(!q.finished_problems_on(&[file], None).is_empty());
        // and the worker stops the other spellings
        assert_eq!(blocked_by(&[linked], &q.problem_reals()).len(), 1);
    }

    /// The job by the real path, the delete through a link: the question
    /// does not resolve on the UI thread, so the worker is what stops it.
    #[cfg(unix)]
    #[test]
    fn a_delete_through_a_link_to_a_resolved_source_is_stopped_by_the_worker() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        let file = root.join("data/a b's");
        std::fs::write(&file, "x").unwrap();
        std::os::unix::fs::symlink(root.join("data"), root.join("lnk")).unwrap();
        let linked = root.join("lnk/a b's");
        let sources = [root.join("gone/x"), file];
        let mut q = q();
        let m = Meta {
            kind: Kind::Copy,
            paths: sources.to_vec(),
            ..Meta::default()
        };
        let id = q.enqueue(m, "A").id;
        q.set_real(id, resolve(&sources));
        q.next_start();
        q.finish(id, State::Failed, None);
        assert!(
            q.finished_problems_on(std::slice::from_ref(&linked), None)
                .is_empty()
        );
        assert_eq!(blocked_by(&[linked], &q.problem_reals()).len(), 1);
    }

    #[test]
    fn narrowing_a_partly_resolved_job_keeps_the_paths_lined_up() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let sources = [root.join("gone/x"), root.join("a"), root.join("b")];
        for (left, want) in [(2, vec![root.join("b")]), (0, Vec::new())] {
            let mut q = q();
            let m = Meta {
                kind: Kind::Copy,
                paths: sources.to_vec(),
                itemized: true,
                ..Meta::default()
            };
            let id = q.enqueue(m, "A").id;
            q.set_real(id, resolve(&sources));
            q.next_start();
            q.finish_holding(id, State::Partial, None, &[sources[left].clone()], 1);
            let got: Vec<PathBuf> = q.problem_reals().into_iter().flat_map(|(_, v)| v).collect();
            assert_eq!(got, want, "{left}");
        }
    }

    #[test]
    fn a_partly_resolved_job_holds_only_what_it_touches_once_the_rest_is_resolved() {
        let some = |p: &str| Some(PathBuf::from(p));
        for (theirs, held) in [
            // every path resolved (what was not has been narrowed away)
            (Real::Partly(vec![some("/r/a")]), false),
            // one still unresolved: it may be anywhere
            (Real::Partly(vec![some("/r/a"), None]), true),
        ] {
            let mut q = q();
            let c = q.enqueue(meta(Kind::Copy, &["/s/a"]), "copy");
            let mut del = meta(Kind::Trash, &["/elsewhere"]);
            del.real = Real::Known(vec![PathBuf::from("/elsewhere")]);
            let d = q.enqueue(del, "delete");
            q.set_real(c.id, theirs.clone());
            q.next_start();
            let got = q.finish(c.id, State::Failed, None);
            assert_eq!(got == vec![d.id], held, "{theirs:?}");
        }
    }

    #[test]
    fn a_problem_job_is_only_met_on_its_own_host() {
        let mut q: Queue<()> = Queue::new();
        let mut m = meta(Kind::Copy, &["/srv/a.txt"]);
        m.host = Some("prod".into());
        let id = q.enqueue(m, ()).id;
        q.next_start();
        q.finish(id, State::Failed, None);
        let p = [PathBuf::from("/srv/a.txt")];
        assert!(!q.finished_problems_on(&p, Some("prod")).is_empty());
        assert!(q.finished_problems_on(&p, Some("other")).is_empty());
        assert!(q.finished_problems_on(&p, None).is_empty());
    }

    #[test]
    fn blocked_by_stops_what_resolves_into_a_problem_jobs_paths() {
        let t = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(real.join("data")).unwrap();
        let theirs = vec![(7, vec![real.join("data/한글 'q'.txt")])];
        // the same file, spelled with a dot-dot
        let same = real.join("data/../data/한글 'q'.txt");
        let other = real.join("data/other.txt");
        let got = blocked_by(&[same.clone(), other], &theirs);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, same);
        assert!(got[0].1.contains("#7"), "{}", got[0].1);
        // nothing to be blocked by: nothing is looked at
        assert!(blocked_by(&[same], &[]).is_empty());
        // an unresolvable path is let through
        let gone = real.join("no/such/dir/x");
        assert!(blocked_by(&[gone], &theirs).is_empty());
    }

    /// Small deterministic generator for the property test.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn random_path(r: &mut Rng) -> PathBuf {
        const SEGS: [&str; 9] = ["a", "A", "b", "B", "..", ".", "c", "한글", "q'x"];
        if r.below(25) == 0 {
            return PathBuf::new();
        }
        let mut p = String::new();
        if r.below(4) != 0 {
            p.push('/');
        }
        for i in 0..=r.below(4) {
            if i > 0 {
                p.push('/');
            }
            p.push_str(SEGS[r.below(SEGS.len() as u64) as usize]);
        }
        PathBuf::from(p)
    }

    #[test]
    fn the_indexed_overlap_gives_the_same_answer_as_the_pairwise_one() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15);
        let (mut hits, mut misses) = (0, 0);
        for _ in 0..20_000 {
            let a: Vec<PathBuf> = (0..r.below(6)).map(|_| random_path(&mut r)).collect();
            let b: Vec<PathBuf> = (0..r.below(6)).map(|_| random_path(&mut r)).collect();
            let naive = a.iter().any(|p| b.iter().any(|q| overlaps(p, q)));
            let (sa, sb) = (PathSet::new(&a), PathSet::new(&b));
            assert_eq!(sa.overlaps_set(&sb), naive, "{a:?} vs {b:?}");
            assert_eq!(sb.overlaps_set(&sa), naive, "{b:?} vs {a:?}");
            assert_eq!(sa.overlaps_any(&b), naive, "{a:?} vs {b:?} (spelled)");
            if naive {
                hits += 1;
            } else {
                misses += 1;
            }
        }
        assert!(
            hits > 1000 && misses > 1000,
            "{hits} / {misses}: a lopsided generator"
        );
    }

    fn many(root: &str, n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| PathBuf::from(format!("/{root}/Dir{}/sub{}/file{i}.txt", i % 50, i % 7)))
            .collect()
    }

    #[test]
    fn thousands_of_paths_per_side_are_compared_without_a_pairwise_pass() {
        // the pairwise version needed minutes for this; the bound is generous
        let started = std::time::Instant::now();
        let n = 20_000;
        let mut q: Queue<()> = Queue::new();
        let c = q.enqueue(
            Meta {
                kind: Kind::Copy,
                paths: many("a", n),
                ..Default::default()
            },
            (),
        );
        let apart = q.enqueue(
            Meta {
                kind: Kind::Trash,
                destructive: true,
                paths: many("b", n),
                ..Default::default()
            },
            (),
        );
        let mut inside = many("b", n);
        inside.push(PathBuf::from("/a/Dir3/sub3/file3.txt/deeper"));
        let within = q.enqueue(
            Meta {
                kind: Kind::Trash,
                destructive: true,
                paths: inside,
                ..Default::default()
            },
            (),
        );
        q.next_start();
        let held = q.finish_holding(c.id, State::Failed, None, &many("a", n), 0);
        assert_eq!(held, vec![within.id], "only the one that reaches inside");
        assert_eq!(q.next_start().unwrap().id, apart.id);
        assert!(q.finished_problems_on(&many("z", n), None).is_empty());
        assert!(!q.finished_problems_on(&many("a", n), None).is_empty());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_blocker_with_thousands_of_paths_is_looked_up_not_scanned() {
        let t = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(t.path()).unwrap();
        let theirs: Vec<PathBuf> = (0..20_000)
            .map(|i| real.join(format!("d{}/f{i}", i % 9)))
            .collect();
        let mine: Vec<PathBuf> = (0..20_000)
            .map(|i| real.join(format!("e{}/f{i}", i % 9)))
            .collect();
        let started = std::time::Instant::now();
        assert!(blocked_by(&mine, &[(1, theirs)]).is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    #[test]
    fn dots_and_dot_dots_do_not_hide_an_overlap() {
        assert!(overlaps(Path::new("/a/b/../c"), Path::new("/a/c/d")));
        assert!(overlaps(Path::new("/a/./b"), Path::new("/a/b")));
        assert!(!overlaps(Path::new("/a/b/../b2"), Path::new("/a/b")));
    }

    #[test]
    fn case_counts_only_where_the_file_system_has_it() {
        let hit = overlaps(Path::new("/Data/Photos"), Path::new("/data/photos/x"));
        assert_eq!(hit, cfg!(any(target_os = "macos", windows)));
    }

    #[test]
    fn a_link_to_the_folder_is_found_once_resolved() {
        let mut q = q();
        let mut copy = meta(Kind::Copy, &["/real/x"]);
        copy.real = Real::Known(vec![PathBuf::from("/real/x")]);
        let mut del = meta(Kind::Trash, &["/link/x"]);
        del.real = Real::Known(vec![PathBuf::from("/real/x")]);
        let c = q.enqueue(copy, "copy");
        let d = q.enqueue(del, "delete");
        q.next_start();
        assert_eq!(q.finish(c.id, State::Failed, None), vec![d.id]);
    }

    #[test]
    fn what_is_not_resolved_yet_or_could_not_be_counts_as_overlapping() {
        for real in [Real::Pending, Real::Unknown] {
            let mut q = q();
            let mut copy = meta(Kind::Copy, &["/x"]);
            copy.real = Real::Known(vec![PathBuf::from("/x")]);
            let mut del = meta(Kind::Trash, &["/elsewhere"]);
            del.real = real.clone();
            let c = q.enqueue(copy, "copy");
            let d = q.enqueue(del, "delete");
            q.next_start();
            assert_eq!(q.finish(c.id, State::Failed, None), vec![d.id], "{real:?}");
        }
        // spelled-only paths that are apart stay apart
        let mut q = q();
        let c = q.enqueue(meta(Kind::Copy, &["/x"]), "copy");
        q.enqueue(meta(Kind::Trash, &["/elsewhere"]), "delete");
        q.next_start();
        assert!(q.finish(c.id, State::Failed, None).is_empty());
    }

    #[test]
    fn a_delete_confirmed_before_the_failed_job_is_not_held_by_a_later_one() {
        // only deletes confirmed after the job (higher ids) can be held
        let mut q = q();
        let d = q.enqueue(meta(Kind::Trash, &["/x"]), "delete");
        let c = q.enqueue(meta(Kind::Copy, &["/x"]), "copy");
        assert_eq!(d.id, 1);
        assert!(q.cancel(c.id) == Cancel::Removed(vec![]));
    }

    #[test]
    fn resolve_follows_links_in_the_folder_but_not_the_item() {
        let t = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(real.join("data")).unwrap();
        std::fs::write(real.join("data/한글 'q'.txt"), "x").unwrap();
        let got = resolve(&[real.join("data/한글 'q'.txt"), real.join("data/./x")]);
        assert_eq!(
            got,
            Real::Known(vec![real.join("data/한글 'q'.txt"), real.join("data/x")])
        );
        assert_eq!(resolve(&[real.join("no/such/dir/x")]), Real::Unknown);
        assert_eq!(resolve(&[PathBuf::from("/")]), Real::Unknown);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(real.join("data"), real.join("lnk")).unwrap();
            assert_eq!(
                resolve(&[real.join("lnk/a.txt")]),
                Real::Known(vec![real.join("data/a.txt")])
            );
            // a link as the item is the link itself
            std::os::unix::fs::symlink(real.join("data"), real.join("data/self")).unwrap();
            assert_eq!(
                resolve(&[real.join("data/self")]),
                Real::Known(vec![real.join("data/self")])
            );
        }
    }

    #[test]
    fn a_source_that_is_gone_or_became_something_else_is_reported() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let same = d.join("same file.txt");
        let gone = d.join("한글 'q' \"x\".txt");
        let now_dir = d.join("was file");
        let now_file = d.join("was dir");
        std::fs::write(&same, "x").unwrap();
        std::fs::create_dir(&now_dir).unwrap();
        std::fs::write(&now_file, "x").unwrap();
        let expect = vec![
            (same.clone(), SrcKind::File),
            (gone.clone(), SrcKind::File),
            (now_dir.clone(), SrcKind::File),
            (now_file.clone(), SrcKind::Dir),
        ];
        let bad = changed_since(&expect);
        let paths: Vec<&PathBuf> = bad.iter().map(|(p, _)| p).collect();
        assert_eq!(paths, vec![&gone, &now_dir, &now_file]);
        assert!(bad.iter().all(|(_, why)| !why.is_empty()));
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let bad = changed_since(&expect);
            assert!(bad[0].1.contains("gone"), "{}", bad[0].1);
            assert!(
                bad[1].1.contains("folder") && bad[1].1.contains("file"),
                "{}",
                bad[1].1
            );
        });
    }

    #[test]
    fn rewritten_content_is_not_a_change() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "short").unwrap();
        let expect = vec![(f.clone(), SrcKind::File)];
        std::fs::write(&f, "a much longer content now").unwrap();
        assert!(changed_since(&expect).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_put_where_a_file_was_is_a_change() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        let target = t.path().join("target");
        std::fs::write(&target, "x").unwrap();
        std::os::unix::fs::symlink(&target, &f).unwrap();
        assert_eq!(SrcKind::now(&f), Some(SrcKind::Link));
        assert_eq!(changed_since(&[(f, SrcKind::File)]).len(), 1);
    }

    fn job_meta(kind: Kind, from: &str, to: &str) -> Meta {
        Meta {
            kind,
            from: from.into(),
            to: to.into(),
            paths: Vec::new(),
            destructive: false,
            ..Default::default()
        }
    }

    /// Every state once, Korean and long names, as the list shows them.
    fn sample_queue() -> Queue<()> {
        let mut q: Queue<()> = Queue::new();
        let done = q.enqueue(job_meta(Kind::Copy, "report.txt", "/home/u/backup"), ());
        q.next_start();
        q.finish(done.id, State::Done, Some("복사 완료: 1개".into()));
        let bad = q.enqueue(job_meta(Kind::Move, "a b.txt 외 3개", "/srv/한글 폴더"), ());
        q.next_start();
        q.finish(bad.id, State::Failed, Some("오류: 대상 폴더 없음".into()));
        let stop = q.enqueue(job_meta(Kind::Trash, "old.log", "휴지통"), ());
        q.next_start();
        q.finish(stop.id, State::Cancelled, None);
        let run = q.enqueue(
            job_meta(
                Kind::Copy,
                "very-long-source-folder-name-here",
                "/mnt/backup/disk/2026/12/19/snapshot",
            ),
            (),
        );
        q.next_start();
        q.set_progress(
            run.id,
            Progress {
                done: 3,
                total: 10,
                percent: 45,
            },
        );
        q.enqueue(
            job_meta(Kind::Extract, "개발 자료.zip · docs", "/tmp/out"),
            (),
        );
        q.enqueue(job_meta(Kind::Sync, "/data/left", "/data/right"), ());
        // the running job waits for an answer
        q.set_asking(run.id, true);
        q
    }

    fn draw_list(q: &Queue<()>, cursor: usize, w: u16, h: u16) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let th = crate::theme::builtin("mdir").unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::menu::render(f, f.area(), &list_menu(q, &[], cursor), &th))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row.trim_end().to_string()
            })
            .filter(|r| !r.is_empty())
            .collect()
    }

    #[test]
    fn the_job_list_at_80_columns_korean() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let rows = draw_list(&sample_queue(), 0, 80, 12);
            assert_eq!(
                rows,
                EXPECT_KO.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "\n{}",
                rows.join("\n")
            );
            assert!(
                rows.iter()
                    .all(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) <= 80)
            );
        });
    }

    #[test]
    fn the_job_list_at_80_columns_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let rows = draw_list(&sample_queue(), 0, 80, 12);
            assert_eq!(
                rows,
                EXPECT_EN.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "\n{}",
                rows.join("\n")
            );
        });
    }

    #[test]
    fn a_running_row_shows_its_percent_until_it_asks() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut q: Queue<()> = Queue::new();
            let a = q.enqueue(job_meta(Kind::Copy, "a", "/b"), ());
            q.next_start();
            q.set_progress(
                a.id,
                Progress {
                    done: 3,
                    total: 10,
                    percent: 45,
                },
            );
            let rows = draw_list(&q, 0, 80, 6);
            assert!(rows[1].contains("running 45%"), "{rows:?}");
            q.set_asking(a.id, true);
            let rows = draw_list(&q, 0, 80, 6);
            assert!(
                rows[1].contains("Enter: answer") && !rows[1].contains("45%"),
                "{rows:?}"
            );
        });
    }

    #[test]
    fn an_empty_list_says_so_and_a_narrow_screen_does_not_panic() {
        let q: Queue<()> = Queue::new();
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let rows = draw_list(&q, 0, 80, 8);
            assert!(rows.iter().any(|r| r.contains("No jobs")), "{rows:?}");
        });
        draw_list(&sample_queue(), 3, 20, 5);
        draw_list(&sample_queue(), 3, 4, 2);
    }

    const EXPECT_KO: &[&str] = &[
        "┌ 작업 목록 (6) · Del 취소 · c 지우기 · Esc 닫기 ──────────────────────────────┐",
        "│ #4   Enter: 답하기  복사       …-folder-name-here → …disk/2026/12/19/snapshot│",
        "│ #5   대기           압축 풀기  … 자료.zip · docs  → /tmp/out                 │",
        "│ #6   대기           비교 복사  /data/left         → /data/right              │",
        "│ #3   취소           삭제       old.log            → 휴지통                   │",
        "│ #2   실패           이동       a b.txt 외 3개     → /srv/한글 폴더           │",
        "│ #1   완료           복사       report.txt         → /home/u/backup           │",
        "└──────────────────────────────────────────────────────────────────────────────┘",
    ];
    const EXPECT_EN: &[&str] = &[
        "┌ Jobs (6) · Del cancel · c clear · Esc close ─────────────────────────────────┐",
        "│ #4   Enter: answer  Copy       …-folder-name-here → …disk/2026/12/19/snapshot│",
        "│ #5   waiting        Extract    … 자료.zip · docs  → /tmp/out                 │",
        "│ #6   waiting        Sync       /data/left         → /data/right              │",
        "│ #3   cancelled      Delete     old.log            → 휴지통                   │",
        "│ #2   failed         Move       a b.txt 외 3개     → /srv/한글 폴더           │",
        "│ #1   done           Copy       report.txt         → /home/u/backup           │",
        "└──────────────────────────────────────────────────────────────────────────────┘",
    ];
}
