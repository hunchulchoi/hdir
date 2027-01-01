//! Trash support built only on the operating system's own trash.
//!
//! hdir keeps no trash store of its own: F8 hands paths to the `trash` crate
//! (macOS: the Finder, so "Put Back" works, but for no link, and only on the
//! home's disk: on one
//! that can have no trash it deletes for good), and on Linux the freedesktop trash is
//! listed / restored / purged through `trash::os_limited`. Everything sits
//! behind [`TrashBackend`] so the app logic can be tested with a fake.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use trash::TrashItem;

/// One item in the OS trash: the crate's [`TrashItem`] plus display extras.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub item: TrashItem,
    pub size: Option<u64>,
    pub is_dir: bool,
}

impl TrashEntry {
    pub fn new(item: TrashItem, size: Option<u64>, is_dir: bool) -> Self {
        Self { item, size, is_dir }
    }

    /// Backend identifier (Linux: the `.trashinfo` path).
    pub fn id(&self) -> &OsStr {
        &self.item.id
    }

    /// Original file name, lossy UTF-8 (display only).
    pub fn name(&self) -> String {
        self.item.name.to_string_lossy().into_owned()
    }

    /// Original parent directory; `None` when the OS did not record one.
    pub fn original_parent(&self) -> Option<&Path> {
        let p = self.item.original_parent.as_path();
        p.is_absolute().then_some(p)
    }

    /// Full original path; `None` when unknown (cannot be restored).
    pub fn original_path(&self) -> Option<PathBuf> {
        self.original_parent().map(|p| p.join(&self.item.name))
    }

    /// Unix seconds; `None` when the OS gave no usable time.
    pub fn deleted_at(&self) -> Option<i64> {
        (self.item.time_deleted > 0).then_some(self.item.time_deleted)
    }
}

/// Outcome of a restore: nothing is ever overwritten.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreResult {
    /// Original paths that are back in place.
    pub restored: Vec<PathBuf>,
    /// Original paths skipped because something with that name exists.
    pub collisions: Vec<PathBuf>,
    pub errors: Vec<String>,
    /// Items skipped because the trash no longer holds them unchanged.
    pub changed: usize,
}

pub fn changed_msg() -> &'static str {
    crate::i18n::t("휴지통 항목이 바뀌어 건너뜀", "Skipped, trash item changed")
}
pub fn collision_msg() -> &'static str {
    crate::i18n::t(
        "원래 위치에 같은 이름이 있어 건너뜀",
        "Skipped, same name exists at original location",
    )
}

impl RestoreResult {
    /// One status line, e.g. `복원: 2개` or
    /// `복원: 1개 · 원래 위치에 같은 이름이 있어 건너뜀: /a/b`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.restored.is_empty()
            && (!self.collisions.is_empty() || !self.errors.is_empty() || self.changed > 0)
        {
            // nothing restored: only the problems matter
        } else {
            parts.push(crate::tr!(
                "복원: {}개",
                "Restored: {}",
                self.restored.len()
            ));
        }
        if let Some(first) = self.collisions.first() {
            let mut s = format!("{}: {}", collision_msg(), first.to_string_lossy());
            if self.collisions.len() > 1 {
                s.push_str(&crate::tr!(
                    " 외 {}개",
                    " (+{} more)",
                    self.collisions.len() - 1
                ));
            }
            parts.push(s);
        }
        if self.changed > 0 {
            parts.push(format!("{}: {}", changed_msg(), self.changed));
        }
        if let Some(first) = self.errors.first() {
            parts.push(crate::tr!(
                "실패 {}개: {first}",
                "Failed {}: {first}",
                self.errors.len()
            ));
        }
        parts.join(" · ")
    }
}

/// Result of a verified purge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub purged: usize,
    /// Selected items that were no longer in the trash.
    pub skipped: usize,
    pub error: Option<String>,
    /// Where the items that were to go had been, for the journal.
    pub tried: Vec<PathBuf>,
}

/// The OS trash as the app sees it.
pub trait TrashBackend: Send + Sync {
    /// Move `paths` to the OS trash; one result per path.
    fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)>;
    /// The same for a run that deletes in several calls: `load` is what went
    /// in the ones before, so that the last do not push the first ones out
    /// (only the bin of Windows has a limit).
    fn delete_after(
        &self,
        paths: &[PathBuf],
        _load: &mut crate::recycle::Load,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        self.delete(paths)
    }
    /// [`delete_after`](Self::delete_after) that can be watched and cancelled
    /// (only the Finder of macOS can keep a call waiting).
    fn delete_watched(
        &self,
        paths: &[PathBuf],
        load: &mut crate::recycle::Load,
        _watch: &Watch,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        self.delete_after(paths, load)
    }
    /// How many items to hand over in one call where each is looked at right
    /// before. More than one only where a call is slow (the Finder of macOS).
    fn batch(&self) -> usize {
        1
    }
    /// Newest first. Only meaningful when [`supports_view`](Self::supports_view).
    fn list(&self) -> Result<Vec<TrashEntry>, String>;
    /// Cheap identity listing (no per-entry metadata), for matching only.
    fn list_items(&self) -> Result<Vec<TrashItem>, String> {
        self.list().map(|v| v.into_iter().map(|e| e.item).collect())
    }
    /// Restore to the original paths; never overwrites.
    fn restore(&self, items: &[TrashEntry]) -> RestoreResult;
    fn purge(&self, items: &[TrashEntry]) -> Result<(), String>;
    /// Show the OS trash in the system file manager (macOS: Finder).
    fn open_os_trash(&self) -> Result<(), String>;
    /// Whether the in-panel trash view (list / restore / purge) works.
    fn supports_view(&self) -> bool;
}

// ---- pure helpers ----

/// Newest first; ties keep their order.
pub fn sort_newest_first(entries: &mut [TrashEntry]) {
    entries.sort_by_key(|e| std::cmp::Reverse(e.item.time_deleted));
}

/// Run `restore_all` once per item (single pass) so a collision or error on
/// one item never blocks the rest. Items sharing an original path are
/// collisions too.
pub fn restore_with<F>(items: Vec<TrashItem>, mut restore_all: F) -> RestoreResult
where
    F: FnMut(Vec<TrashItem>) -> Result<(), trash::Error>,
{
    let mut res = RestoreResult::default();
    let mut seen = HashSet::new();
    for item in items {
        let path = item.original_path();
        if !seen.insert(path.clone()) {
            res.collisions.push(path);
            continue;
        }
        let name = item.name.to_string_lossy().into_owned();
        match restore_all(vec![item]) {
            Ok(()) => res.restored.push(path),
            Err(trash::Error::RestoreCollision { path, .. }) => res.collisions.push(path),
            Err(e) => res.errors.push(format!("{name}: {e}")),
        }
    }
    res
}

/// Restore only the `wanted` entries that a fresh identity listing still
/// holds unchanged (id, parent, name, time); the rest count as `changed`.
pub fn restore_verified(store: &dyn TrashBackend, wanted: &[TrashEntry]) -> RestoreResult {
    let fresh = match store.list_items() {
        Ok(f) => f,
        Err(e) => {
            return RestoreResult {
                errors: vec![e],
                ..Default::default()
            };
        }
    };
    let (keep, changed) = match_items(wanted, &fresh);
    let mut res = if keep.is_empty() {
        RestoreResult::default()
    } else {
        store.restore(&keep)
    };
    res.changed += changed;
    res
}

/// Like [`match_fresh`] against a plain item listing; keeps the wanted entries.
pub fn match_items(wanted: &[TrashEntry], fresh: &[TrashItem]) -> (Vec<TrashEntry>, usize) {
    let by_id: HashMap<&OsStr, &TrashItem> = fresh.iter().map(|f| (f.id.as_os_str(), f)).collect();
    let mut keep = Vec::new();
    let mut skipped = 0;
    for w in wanted {
        match by_id.get(w.id()) {
            Some(f) if same_identity(f, &w.item) => keep.push(w.clone()),
            _ => skipped += 1,
        }
    }
    (keep, skipped)
}

pub fn unverified_msg() -> &'static str {
    crate::i18n::t(
        "저장된 항목을 확인할 수 없어 복원 거부",
        "Restore refused: cannot verify the stored item",
    )
}
pub fn symlink_msg() -> &'static str {
    crate::i18n::t(
        "심볼릭 링크 항목은 파일 관리자에서 복원하세요",
        "Restore symbolic link items from the file manager",
    )
}

/// Linux: the stored payload of a trash entry, from its `…/info/X.trashinfo`
/// id to `…/files/X`.
#[cfg(unix)]
pub fn payload_path(id: &OsStr) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let info = Path::new(id);
    let file = info.file_name()?.as_bytes();
    let name = file.strip_suffix(b".trashinfo")?;
    let info_dir = info.parent()?;
    if info_dir.file_name()? != "info" {
        return None;
    }
    Some(
        info_dir
            .parent()?
            .join("files")
            .join(OsStr::from_bytes(name)),
    )
}

/// Whether the payload of `id` is a symlink. Fails closed: anything but a
/// definite answer (or a plain NotFound) is an error.
#[cfg(unix)]
pub fn payload_is_link(id: &OsStr) -> Result<bool, String> {
    let p = payload_path(id)
        .ok_or_else(|| crate::i18n::t("저장 위치를 알 수 없음", "Storage location unknown"))?;
    match p.symlink_metadata() {
        Ok(m) => Ok(m.file_type().is_symlink()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Restore through `restore`, but refuse items whose payload is a symlink:
/// the crate may treat a symlink to a directory as a directory and leave an
/// empty one behind.
pub fn restore_guarded(
    items: &[TrashEntry],
    is_link: impl Fn(&TrashEntry) -> Result<bool, String>,
    restore: impl FnOnce(&[TrashEntry]) -> RestoreResult,
) -> RestoreResult {
    let mut linked = Vec::new();
    let mut unknown = Vec::new();
    let mut plain = Vec::new();
    for e in items {
        match is_link(e) {
            Ok(false) => plain.push(e.clone()),
            Ok(true) => linked.push(e),
            Err(m) => unknown.push((e, m)),
        }
    }
    let mut res = if plain.is_empty() {
        RestoreResult::default()
    } else {
        restore(&plain)
    };
    res.errors.extend(
        linked
            .iter()
            .map(|e| format!("{}: {}", e.name(), symlink_msg())),
    );
    res.errors.extend(
        unknown
            .iter()
            .map(|(e, m)| format!("{}: {} ({m})", e.name(), unverified_msg())),
    );
    res
}

/// Same trash entry: the id alone is not enough because backends may reuse it.
pub fn same_identity(a: &TrashItem, b: &TrashItem) -> bool {
    a.id == b.id
        && a.original_parent == b.original_parent
        && a.name == b.name
        && a.time_deleted == b.time_deleted
}

/// Pick, from `fresh`, the entries of `wanted` that are still listed with the
/// same identity (id, original parent, name, deletion time); the count of
/// vanished or changed ones is returned too.
pub fn match_fresh(wanted: &[TrashEntry], fresh: &[TrashEntry]) -> (Vec<TrashEntry>, usize) {
    let by_id: HashMap<&OsStr, &TrashEntry> = fresh.iter().map(|f| (f.id(), f)).collect();
    let mut keep = Vec::new();
    let mut skipped = 0;
    for w in wanted {
        match by_id.get(w.id()) {
            Some(f) if same_identity(&f.item, &w.item) => keep.push((*f).clone()),
            _ => skipped += 1,
        }
    }
    (keep, skipped)
}

/// One item an F8 sent to the trash, identified exactly so Ctrl+Z restores
/// that very item and never "the newest one with the same path".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedItem {
    /// Backend id; empty when the backend cannot list (macOS).
    pub id: OsString,
    pub path: PathBuf,
    pub time_deleted: i64,
}

/// Result of [`delete_tracked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedDelete {
    pub results: Vec<(PathBuf, Result<(), String>)>,
    /// Exactly identified items, for the undo op.
    pub undo: Vec<TrashedItem>,
    /// Trashed paths that could not be identified (no undo info).
    pub lost: usize,
}

type ItemKey = (OsString, PathBuf, OsString, i64);

fn item_key(i: &TrashItem) -> ItemKey {
    (
        i.id.clone(),
        i.original_parent.clone(),
        i.name.clone(),
        i.time_deleted,
    )
}

/// [`delete_tracked`] for a delete that waited in the job line: a path that
/// is gone or became something else since it was picked is left alone and
/// reported as failed (`expect` empty: nothing to check).
pub fn delete_checked(
    store: &dyn TrashBackend,
    paths: &[PathBuf],
    expect: &[(PathBuf, crate::tasks::Stamp)],
    watch: &Watch,
) -> TrackedDelete {
    let run = |paths: &[PathBuf]| {
        delete_tracked_by(store, || {
            store.delete_watched(paths, &mut Default::default(), watch)
        })
    };
    if expect.is_empty() {
        return run(paths);
    }
    let bad = crate::tasks::stamps_changed_since(expect);
    let bad_set: std::collections::HashSet<&PathBuf> = bad.iter().map(|(b, _)| b).collect();
    let live: Vec<PathBuf> = paths
        .iter()
        .filter(|p| !bad_set.contains(p))
        .cloned()
        .collect();
    let mut done = run(&live);
    for (p, why) in bad {
        done.results.push((p, Err(why)));
    }
    done
}

/// Trash `paths` and work out which trash entries that created: the entries
/// listed after but not before, matched to the paths by original path.
pub fn delete_tracked(store: &dyn TrashBackend, paths: &[PathBuf]) -> TrackedDelete {
    delete_tracked_by(store, || store.delete(paths))
}

/// [`delete_tracked`] around any way of trashing: `delete` answers one result
/// per path it tried.
pub fn delete_tracked_by(
    store: &dyn TrashBackend,
    delete: impl FnOnce() -> Vec<(PathBuf, Result<(), String>)>,
) -> TrackedDelete {
    if !store.supports_view() {
        let results = delete();
        let undo = results
            .iter()
            .filter(|(_, r)| r.is_ok())
            .map(|(p, _)| TrashedItem {
                id: OsString::new(),
                path: p.clone(),
                time_deleted: 0,
            })
            .collect();
        return TrackedDelete {
            results,
            undo,
            lost: 0,
        };
    }
    let before = store.list_items();
    let results = delete();
    let done: Vec<&PathBuf> = results
        .iter()
        .filter(|(_, r)| r.is_ok())
        .map(|(p, _)| p)
        .collect();
    let after = store.list_items();
    let (Ok(before), Ok(after)) = (before, after) else {
        return TrackedDelete {
            lost: done.len(),
            undo: Vec::new(),
            results,
        };
    };
    let known: HashSet<ItemKey> = before.iter().map(item_key).collect();
    let mut fresh: Vec<&TrashItem> = after
        .iter()
        .filter(|i| !known.contains(&item_key(i)))
        .collect();
    let mut undo = Vec::new();
    for p in &done {
        if let Some(pos) = fresh.iter().position(|i| i.original_path() == **p) {
            let i = fresh.remove(pos);
            undo.push(TrashedItem {
                id: i.id.clone(),
                path: (*p).clone(),
                time_deleted: i.time_deleted,
            });
        }
    }
    TrackedDelete {
        lost: done.len() - undo.len(),
        undo,
        results,
    }
}

/// What a move to the trash and the app tell each other.
#[derive(Debug, Default)]
pub struct Watch {
    pub cancel: AtomicBool,
    /// The call that is out ends too.
    cut: AtomicBool,
    /// The Finder's calls, begun and ended: odd while one is out.
    calls: AtomicUsize,
}

impl Watch {
    /// Start nothing more. A call that is out may still answer: it nearly
    /// always does at once, and what the Finder does when it is cut off is
    /// not known.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Cancel, and do not wait for the call that is out either.
    pub fn cut(&self) {
        self.cancel();
        self.cut.store(true, Ordering::SeqCst);
    }

    pub fn is_cut(&self) -> bool {
        self.cut.load(Ordering::SeqCst)
    }

    /// For the end of what is told: the box of a Finder that was cut off is
    /// still open. One that answered has none.
    pub fn box_note(&self) -> String {
        match self.is_cut() {
            true => format!(" · {}", finder_box_msg()),
            false => String::new(),
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Run `call`, which waits for the Finder.
    pub fn asking<T>(&self, call: impl FnOnce() -> T) -> T {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = call();
        self.calls.fetch_add(1, Ordering::SeqCst);
        answer
    }

    /// Which call is waiting for the Finder now.
    pub fn unanswered(&self) -> Option<usize> {
        let calls = self.calls.load(Ordering::SeqCst);
        (calls % 2 == 1).then_some(calls)
    }
}

/// Why a call that trashes failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashError {
    pub why: String,
    /// Calling again would only wait or ask again.
    pub last: bool,
}

impl From<String> for TrashError {
    fn from(why: String) -> Self {
        Self { why, last: false }
    }
}

fn stopped_by_cancel() -> TrashError {
    TrashError {
        why: finder_cancelled_msg().into(),
        last: true,
    }
}

pub fn finder_cancelled_msg() -> &'static str {
    crate::i18n::t("취소함", "cancelled")
}

/// The Finder answers only once its own box (a password, an error) is closed,
/// and that box outlives the program that asked.
pub fn finder_box_msg() -> &'static str {
    crate::i18n::t(
        "Finder가 띄운 창이 남아 있으면 닫으세요(암호를 넣으면 옮겨질 수 있음)",
        "close its box if one is still open (a password there may still move the item)",
    )
}

/// The AppleScript that asks the Finder to put `paths` in the trash.
pub fn finder_script(paths: &[&str]) -> String {
    let files: Vec<String> = paths
        .iter()
        .map(|p| format!("POSIX file \"{}\"", applescript_text(p)))
        .collect();
    let files = files.join(", ");
    format!("tell application \"Finder\" to delete {{ {files} }}")
}

/// The inside of an AppleScript string. These are all the escapes it has; it
/// takes every other character, controls too, as it is.
fn applescript_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// What `osascript` printed, in words: by the AppleScript error number at its
/// end, else the text on one line.
pub fn finder_error(stderr: &[u8]) -> TrashError {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let text = lines.join(" ").trim().to_string();
    let number = text.strip_suffix(')').and_then(|t| t.rsplit_once('('));
    let why = match number.map(|(_, n)| n) {
        Some("-128") => return stopped_by_cancel(),
        Some("-1712") => {
            let close = finder_box_msg();
            return TrashError {
                why: crate::tr!(
                    "Finder가 답하지 않음 · {close}",
                    "The Finder did not answer · {close}"
                ),
                last: true,
            };
        }
        Some("-1743") => crate::i18n::t(
            "Finder를 제어할 권한이 없음 · 시스템 설정 > 개인정보 보호 및 보안 > 자동화",
            "Not allowed to control the Finder · System Settings > Privacy & Security > Automation",
        )
        .to_string(),
        _ if text.is_empty() => {
            crate::i18n::t("Finder에 시키지 못함", "Asking the Finder failed").to_string()
        }
        _ => text,
    };
    why.into()
}

/// Ask the Finder to trash `paths` through `program` (`osascript`), which
/// [`Watch::cut`] kills.
pub fn ask_finder(
    program: &[OsString],
    paths: &[&str],
    limit: Duration,
    watch: &Watch,
) -> Result<(), TrashError> {
    if watch.cancelled() {
        return Err(stopped_by_cancel());
    }
    let mut argv = program.to_vec();
    argv.extend(["-e".into(), finder_script(paths).into()]);
    let out = watch.asking(|| crate::session::run_cancellable(&argv, limit, &watch.cut));
    match out.code {
        Some(0) => Ok(()),
        _ if watch.is_cut() => Err(stopped_by_cancel()),
        None if out.stderr == crate::session::timeout_msg().as_bytes() => {
            Err(finder_error(b"(-1712)"))
        }
        _ => Err(finder_error(&out.stderr)),
    }
}

/// The Finder's part of a move, then the system call's: not once cancelled,
/// but its items do not depend on a Finder that fails.
pub fn both_ways(
    watch: &Watch,
    finder: impl FnOnce() -> Result<(), TrashError>,
    system: impl FnOnce() -> Result<(), TrashError>,
) -> Result<(), TrashError> {
    let asked = finder();
    if watch.cancelled() || asked == Err(stopped_by_cancel()) {
        // (an error of its own is still the reason)
        return asked.and(Err(stopped_by_cancel()));
    }
    let done = system();
    asked.and(done)
}

/// The system call's failure, `away` when an item is not on the disk of the
/// home trash.
pub fn system_error(e: &str, away: bool) -> String {
    if away {
        format!("{}: {e}", crate::recycle::may_have_no_trash())
    } else {
        crate::tr!(
            "휴지통으로 보내지 못해 그대로 둠: {e}",
            "Not moved to the trash, and left as it was: {e}"
        )
    }
}

/// Trash `paths`: one bulk call, and when it fails, each path that is still
/// there is retried alone so partial failures are reported per path. After a
/// cancel, or a failure that would only repeat, nothing more is called: each
/// path is only looked at.
pub fn delete_with(
    paths: &[PathBuf],
    watch: &Watch,
    bulk: impl FnOnce(&[PathBuf]) -> Result<(), TrashError>,
    single: impl Fn(&Path) -> Result<(), TrashError>,
) -> Vec<(PathBuf, Result<(), String>)> {
    let mut stopped = None;
    if paths.len() > 1 {
        match bulk(paths) {
            Ok(()) => return paths.iter().map(|p| (p.clone(), Ok(()))).collect(),
            Err(e) if e.last => stopped = Some(e.why),
            Err(_) => {}
        }
    }
    paths
        .iter()
        .map(|p| {
            if watch.cancelled() {
                stopped = Some(finder_cancelled_msg().to_string());
            }
            let r = match &stopped {
                Some(why) => gone_or(p, why),
                // After a failed bulk call a path is "trashed" only when it
                // is really gone; any other stat error is a failure for it.
                None => match (paths.len() > 1).then(|| p.symlink_metadata()) {
                    Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Some(Err(e)) => Err(e.to_string()),
                    _ => single(p).or_else(|e| {
                        if !e.last && !watch.cancelled() {
                            return Err(e.why);
                        }
                        let r = gone_or(p, &e.why);
                        stopped = Some(e.why);
                        r
                    }),
                },
            };
            (p.clone(), r)
        })
        .collect()
}

/// Has `path` gone after all? Else `why`.
fn gone_or(path: &Path, why: &str) -> Result<(), String> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
        Ok(_) => Err(why.to_string()),
    }
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// ---- the real thing ----

/// Size of a file, and whether it is a folder (a link to one is not).
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn size_and_kind(path: &Path) -> (Option<u64>, bool) {
    match path.symlink_metadata() {
        Ok(m) => (m.is_file().then_some(m.len()), m.is_dir()),
        Err(_) => (None, false),
    }
}

/// The Shell hides some extensions (`.lnk` and `.url` always, others when
/// Explorer is set so), but items are restored and matched by name. The real
/// one is in the `$I…` file beside the stored `$R…`; without that, the
/// extension `$R…` kept is added when it is missing.
#[cfg_attr(not(windows), allow(dead_code))]
fn full_name(shown: &OsStr, id: &OsStr) -> OsString {
    let path = id.to_string_lossy();
    let Some((dir, leaf)) = path.rsplit_once('\\') else {
        return shown.to_os_string();
    };
    let Some(stored) = leaf.strip_prefix("$R") else {
        return shown.to_os_string();
    };
    let info = std::fs::read(format!("{dir}\\$I{stored}"));
    if let Some(name) = info.ok().as_deref().and_then(name_in_info) {
        return name.into();
    }
    let mut full = shown.to_os_string();
    if let Some((_, ext)) = stored.rsplit_once('.')
        && !shown.to_string_lossy().ends_with(&format!(".{ext}"))
    {
        full.push(format!(".{ext}"));
    }
    full
}

/// The item's name from the content of its `$I…` file: a version, the size
/// and the time (8 bytes each), then the original path in UTF-16 - of 260
/// characters (version 1, before Windows 10) or after its length (2).
#[cfg_attr(not(windows), allow(dead_code))]
fn name_in_info(info: &[u8]) -> Option<String> {
    let path = match info.first()? {
        1 => info.get(24..)?,
        2 => info.get(28..)?,
        _ => return None,
    };
    let units: Vec<u16> = path
        .as_chunks()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    let path = String::from_utf16(&units).ok()?;
    let name = path.rsplit('\\').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// The volume that holds a folder.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct Volume {
    /// Where it is mounted.
    at: OsString,
    /// A disk of this computer, of a kind that always takes a trash.
    own: bool,
}

#[cfg(target_os = "macos")]
fn volume(path: &Path) -> Option<Volume> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: a terminated path and a buffer of the right type; it is read
    // only after the call has filled it.
    let st = unsafe {
        if libc::statfs(path.as_ptr(), st.as_mut_ptr()) != 0 {
            return None;
        }
        st.assume_init()
    };
    let text = |field: &[libc::c_char]| -> Vec<u8> {
        let bytes = field.iter().map(|&c| c.cast_unsigned());
        bytes.take_while(|&b| b != 0).collect()
    };
    let kind = text(&st.f_fstypename);
    Some(Volume {
        at: OsStr::from_bytes(&text(&st.f_mntonname)).into(),
        own: st.f_flags & libc::MNT_LOCAL as u32 != 0 && (kind == b"apfs" || kind == b"hfs"),
    })
}

/// May the Finder take an item from `folder`'s volume, with the home trash on
/// `trash`'s? It gives "Put Back", but on a disk that can have no trash it
/// deletes for good without a word.
#[cfg(target_os = "macos")]
fn by_finder(
    folder: Option<&Volume>,
    trash: Option<&Volume>,
    mounted_there: bool,
    link: bool,
) -> bool {
    // for a link the Finder (macOS 27) asks for a password, fails all the
    // same, and answers only when its box with the error is closed
    !link && !mounted_there && trash.is_some_and(|t| t.own && folder == Some(t))
}

/// The volume of the trash in `home`: a real folder there. A link would vouch
/// for a disk that has none.
#[cfg(target_os = "macos")]
fn home_trash(home: &Path) -> Option<Volume> {
    let trash = home.join(".Trash");
    let real = trash.symlink_metadata().is_ok_and(|m| m.is_dir());
    volume(&trash).filter(|t| real && volume(home).as_ref() == Some(t))
}

/// Is `path` (folder resolved) somewhere else than on the disk of the trash?
#[cfg(target_os = "macos")]
fn away_from(path: &Path, trash: Option<&Volume>) -> bool {
    // a link lies where its folder is; anything else may be a mounted disk
    let at = match path.is_symlink() {
        true => path.parent(),
        false => Some(path),
    };
    trash.is_none() || at.and_then(volume).as_ref() != trash
}

/// `path` with its folder resolved, and whether the Finder may take it: what
/// is decided for a path must hold for the one that is given to the call.
#[cfg(target_os = "macos")]
fn way_for(path: &Path) -> std::io::Result<(PathBuf, bool)> {
    use std::os::unix::fs::MetadataExt;
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let folder = folder.canonicalize()?;
    let path = folder.join(name);
    // (the `trash` crate would write such a name as `%XX`, another file's)
    if path.to_str().is_none() {
        return Err(std::io::ErrorKind::InvalidFilename.into());
    }
    let item = path.symlink_metadata()?;
    let mounted_there = item.dev() != folder.metadata()?.dev();
    let trash = dirs::home_dir().and_then(|h| home_trash(&h));
    let finder = by_finder(
        volume(&folder).as_ref(),
        trash.as_ref(),
        mounted_there,
        item.is_symlink(),
    );
    Ok((path, finder))
}

#[cfg(target_os = "macos")]
fn to_the_trash(paths: &[PathBuf], watch: &Watch) -> Result<(), TrashError> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    let (mut finder, mut system) = (Vec::new(), Vec::new());
    for path in paths {
        let (path, by_finder) = way_for(path).map_err(|e| e.to_string())?;
        if by_finder { &mut finder } else { &mut system }.push(path);
    }
    let by_finder = || {
        // (`way_for` has refused every other name)
        let finder: Vec<&str> = finder.iter().filter_map(|p| p.to_str()).collect();
        if finder.is_empty() {
            return Ok(());
        }
        let program = [OsString::from("/usr/bin/osascript")];
        ask_finder(&program, &finder, FINDER_LIMIT, watch)
    };
    let by_system = || {
        if system.is_empty() {
            return Ok(());
        }
        let mut ctx = trash::TrashContext::default();
        ctx.set_delete_method(DeleteMethod::NsFileManager);
        ctx.delete_all(&system).map_err(|e| {
            let trash = dirs::home_dir().and_then(|h| home_trash(&h));
            let away = system.iter().any(|p| away_from(p, trash.as_ref()));
            TrashError::from(system_error(&e.to_string(), away))
        })
    };
    both_ways(watch, by_finder, by_system)
}

/// Longer than the two minutes after which AppleScript gives up by itself.
#[cfg(target_os = "macos")]
const FINDER_LIMIT: Duration = Duration::from_secs(10 * 60);

/// The OS trash through the `trash` crate.
pub struct SystemTrash;

#[cfg(not(windows))]
fn trash_watched(paths: &[PathBuf], watch: &Watch) -> Vec<(PathBuf, Result<(), String>)> {
    delete_with(
        paths,
        watch,
        |all| to_the_trash(all, watch),
        |p| to_the_trash(&[p.to_path_buf()], watch),
    )
}

#[cfg(not(any(target_os = "macos", windows)))]
fn to_the_trash(paths: &[PathBuf], _watch: &Watch) -> Result<(), TrashError> {
    trash::delete_all(paths).map_err(|e| e.to_string().into())
}

#[cfg(not(test))]
pub fn system_store() -> Arc<dyn TrashBackend> {
    Arc::new(SystemTrash)
}

/// In unit tests: a trash that takes and gives nothing, so that none reaches
/// the real one by forgetting to bring its own.
#[cfg(test)]
pub fn system_store() -> Arc<dyn TrashBackend> {
    struct NotInTests;
    const WHY: &str = "no real trash in unit tests";
    impl TrashBackend for NotInTests {
        fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
            let no = |p: &PathBuf| (p.clone(), Err(WHY.into()));
            paths.iter().map(no).collect()
        }
        fn list(&self) -> Result<Vec<TrashEntry>, String> {
            Err(WHY.into())
        }
        fn restore(&self, _: &[TrashEntry]) -> RestoreResult {
            panic!("{WHY}")
        }
        fn purge(&self, _: &[TrashEntry]) -> Result<(), String> {
            Err(WHY.into())
        }
        fn open_os_trash(&self) -> Result<(), String> {
            Err(WHY.into())
        }
        fn supports_view(&self) -> bool {
            SystemTrash.supports_view()
        }
    }
    Arc::new(NotInTests)
}

impl TrashBackend for SystemTrash {
    fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
        // not by the `trash` crate: where there is no bin, the Shell deletes
        // for good that way, and says that all went well
        #[cfg(windows)]
        return self.delete_after(paths, &mut Default::default());
        #[cfg(not(windows))]
        trash_watched(paths, &Watch::default())
    }

    #[cfg(target_os = "macos")]
    fn delete_watched(
        &self,
        paths: &[PathBuf],
        _load: &mut crate::recycle::Load,
        watch: &Watch,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        trash_watched(paths, watch)
    }

    #[cfg(target_os = "macos")]
    fn batch(&self) -> usize {
        50
    }

    #[cfg(windows)]
    fn delete_after(
        &self,
        paths: &[PathBuf],
        load: &mut crate::recycle::Load,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        crate::recycle::recycle(paths, load)
    }

    #[cfg(target_os = "linux")]
    fn list_items(&self) -> Result<Vec<TrashItem>, String> {
        trash::os_limited::list().map_err(|e| e.to_string())
    }

    #[cfg(windows)]
    fn list_items(&self) -> Result<Vec<TrashItem>, String> {
        let mut items = trash::os_limited::list().map_err(|e| e.to_string())?;
        for i in &mut items {
            i.name = full_name(&i.name, &i.id);
        }
        Ok(items)
    }

    /// Size and kind come from the item itself (lstat), not from the crate:
    /// that counts the entries of every folder, and takes a .zip for one on
    /// Windows. A symlink to a directory is not shown as a directory.
    #[cfg(any(target_os = "linux", windows))]
    fn list(&self) -> Result<Vec<TrashEntry>, String> {
        let mut entries: Vec<TrashEntry> = self
            .list_items()?
            .into_iter()
            .map(|item| {
                #[cfg(target_os = "linux")]
                let payload = payload_path(&item.id);
                // the Recycle Bin's parsing name: `C:\$Recycle.Bin\S-1-…\$R…`
                #[cfg(windows)]
                let payload = Some(PathBuf::from(&item.id));
                let (size, is_dir) = payload.map_or((None, false), |p| size_and_kind(&p));
                TrashEntry::new(item, size, is_dir)
            })
            .collect();
        sort_newest_first(&mut entries);
        Ok(entries)
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn list(&self) -> Result<Vec<TrashEntry>, String> {
        Err(crate::i18n::t(
            "이 OS는 휴지통 목록을 지원하지 않음",
            "Listing the trash is not supported on this OS",
        )
        .into())
    }

    #[cfg(target_os = "linux")]
    fn restore(&self, items: &[TrashEntry]) -> RestoreResult {
        restore_guarded(
            items,
            |e| payload_is_link(e.id()),
            |ok| {
                restore_with(ok.iter().map(|e| e.item.clone()).collect(), |v| {
                    trash::os_limited::restore_all(v)
                })
            },
        )
    }

    #[cfg(windows)]
    fn restore(&self, items: &[TrashEntry]) -> RestoreResult {
        restore_with(items.iter().map(|e| e.item.clone()).collect(), |v| {
            trash::os_limited::restore_all(v)
        })
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn restore(&self, _items: &[TrashEntry]) -> RestoreResult {
        RestoreResult {
            errors: vec![
                crate::i18n::t(
                    "이 OS는 복원을 지원하지 않음",
                    "Restoring is not supported on this OS",
                )
                .into(),
            ],
            ..Default::default()
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    fn purge(&self, items: &[TrashEntry]) -> Result<(), String> {
        trash::os_limited::purge_all(items.iter().map(|e| &e.item)).map_err(|e| e.to_string())
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn purge(&self, _items: &[TrashEntry]) -> Result<(), String> {
        Err(crate::i18n::t(
            "이 OS는 영구 삭제를 지원하지 않음",
            "Permanent delete is not supported on this OS",
        )
        .into())
    }

    #[cfg(target_os = "macos")]
    fn open_os_trash(&self) -> Result<(), String> {
        let dir = dirs::home_dir()
            .ok_or_else(|| {
                crate::i18n::t("홈 디렉터리를 찾을 수 없음", "Home directory not found")
            })?
            .join(".Trash");
        let status = std::process::Command::new("open")
            .arg(dir)
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(crate::tr!("open 실패: {status}", "open failed: {status}"))
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn open_os_trash(&self) -> Result<(), String> {
        Err(crate::i18n::t(
            "이 OS는 휴지통 열기를 지원하지 않음",
            "Opening the trash is not supported on this OS",
        )
        .into())
    }

    fn supports_view(&self) -> bool {
        cfg!(any(target_os = "linux", windows))
    }
}

// ---- local time ----

pub fn fmt_datetime(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> String {
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// `YYYY-MM-DD HH:MM` in local time.
pub fn format_local(ts: i64) -> String {
    crate::clock::local(ts).map_or_else(|| "-".to_string(), |l| l.long())
}

// ---- view state ----

/// The order of the trash view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrashSort {
    #[default]
    Newest,
    /// Unknown sizes (folders) last, newest first among themselves.
    Largest,
}

impl TrashSort {
    pub fn other(self) -> Self {
        match self {
            Self::Newest => Self::Largest,
            Self::Largest => Self::Newest,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Newest => crate::i18n::t("최신순", "newest first"),
            Self::Largest => crate::i18n::t("크기순", "largest first"),
        }
    }

    fn apply(self, entries: &mut [TrashEntry]) {
        match self {
            Self::Newest => sort_newest_first(entries),
            Self::Largest => entries.sort_by_key(|e| {
                (
                    e.size.is_none(),
                    Reverse(e.size),
                    Reverse(e.item.time_deleted),
                )
            }),
        }
    }
}

/// The "older than N days" prompt: a whole number from 1 to 36500.
pub fn parse_days(text: &str) -> Option<u32> {
    let text = text.trim();
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| (1..=36_500).contains(n))
}

#[derive(Debug, Clone)]
pub struct TrashView {
    pub entries: Vec<TrashEntry>,
    pub cursor: usize,
    pub scroll: usize,
    pub selected: HashSet<OsString>,
    pub prev_cwd: PathBuf,
    pub loading: bool,
    pub error: Option<String>,
    pub sort: TrashSort,
}

impl TrashView {
    pub fn new(prev_cwd: PathBuf) -> Self {
        Self {
            entries: Vec::new(),
            cursor: 0,
            scroll: 0,
            selected: HashSet::new(),
            prev_cwd,
            loading: true,
            error: None,
            sort: TrashSort::Newest,
        }
    }

    /// Why the listing cannot be worked on: it is not read, or could not be.
    pub fn why_unread(&self) -> Option<String> {
        if self.loading {
            return Some(crate::i18n::t("휴지통 읽는 중…", "Reading the trash…").into());
        }
        self.error.clone()
    }

    /// It was read, and nothing is in it.
    pub fn why_empty(&self) -> Option<String> {
        self.entries
            .is_empty()
            .then(|| crate::i18n::t("휴지통이 비어 있음", "The trash is empty").into())
    }

    /// Nothing is listed: the reason for that. (What was listed before a
    /// listing that is read again, or could not be, can still be taken.)
    pub fn why_nothing(&self) -> Option<String> {
        let empty = self.why_empty()?;
        Some(self.why_unread().unwrap_or(empty))
    }

    /// Reorder the listing; the cursor stays on its entry.
    pub fn set_sort(&mut self, sort: TrashSort) {
        let keep = self.current().map(|e| e.id().to_os_string());
        self.sort = sort;
        sort.apply(&mut self.entries);
        self.cursor_to(keep);
    }

    fn cursor_to(&mut self, id: Option<OsString>) {
        if let Some(i) = id.and_then(|id| self.entries.iter().position(|e| e.id() == id)) {
            self.cursor = i;
        }
        self.cursor = self.cursor.min(self.last_index());
    }

    /// Replace the selection with the items deleted at least `days` * 24 h
    /// before `now`; items of unknown age never. Returns how many matched;
    /// with no match the selection stays as it was.
    pub fn select_older_than(&mut self, days: u32, now: i64) -> usize {
        let age = i64::from(days) * 86_400;
        let old: HashSet<OsString> = self
            .entries
            .iter()
            .filter(|e| e.deleted_at().is_some_and(|t| now.saturating_sub(t) >= age))
            .map(|e| e.id().to_os_string())
            .collect();
        let n = old.len();
        if n > 0 {
            self.selected = old;
        }
        n
    }

    /// `3개 선택 · 1.5K 이상 (크기 모름 1개)`; `None` when nothing is selected.
    pub fn selection_summary(&self) -> Option<String> {
        if self.selected.is_empty() {
            return None;
        }
        let (mut count, mut unknown, mut total) = (0usize, 0usize, 0u64);
        for e in &self.entries {
            if self.selected.contains(e.id()) {
                count += 1;
                match e.size {
                    Some(n) => total = total.saturating_add(n),
                    None => unknown += 1,
                }
            }
        }
        let mut s = crate::tr!("{count}개 선택", "{count} selected");
        if unknown < count {
            let total = crate::ui::human_size(total);
            // with sizes missing the sum is only what is at least there
            s.push_str(&match unknown {
                0 => format!(" · {total}"),
                _ => crate::tr!(" · {total} 이상", " · at least {total}"),
            });
        }
        if unknown > 0 {
            s.push_str(&crate::tr!(
                " (크기 모름 {unknown}개)",
                " ({unknown} of unknown size)"
            ));
        }
        Some(s)
    }

    /// Replace the listing, keeping the cursor on the same entry when it
    /// still exists and pruning vanished selections.
    pub fn set_entries(&mut self, entries: Vec<TrashEntry>) {
        let ids = |list: &[TrashEntry]| -> Vec<OsString> {
            list.iter().map(|e| e.id().to_os_string()).collect()
        };
        let (old, at) = (ids(&self.entries), self.cursor);
        self.entries = entries;
        // the backend already lists newest first
        if self.sort != TrashSort::Newest {
            self.sort.apply(&mut self.entries);
        }
        self.cursor = crate::keep::cursor(&old, at, &ids(&self.entries), 0);
        self.scroll = crate::keep::scroll(at, self.scroll, self.cursor);
        let ids: HashSet<&OsStr> = self.entries.iter().map(|e| e.id()).collect();
        self.selected.retain(|id| ids.contains(id.as_os_str()));
        self.loading = false;
        self.error = None;
    }

    fn last_index(&self) -> usize {
        self.entries.len().saturating_sub(1)
    }

    pub fn current(&self) -> Option<&TrashEntry> {
        self.entries.get(self.cursor)
    }

    pub fn move_up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_down(&mut self) {
        self.cursor = (self.cursor + 1).min(self.last_index());
    }

    pub fn page_up(&mut self, page: usize) {
        self.cursor = self.cursor.saturating_sub(page);
    }

    pub fn page_down(&mut self, page: usize) {
        self.cursor = self.cursor.saturating_add(page).min(self.last_index());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.last_index();
    }

    /// Select every item; when all already are, clear the selection.
    /// Returns how many are selected afterwards.
    pub fn select_all(&mut self) -> usize {
        let all =
            !self.entries.is_empty() && self.entries.iter().all(|e| self.selected.contains(e.id()));
        self.selected.clear();
        if !all {
            let ids: Vec<OsString> = self.entries.iter().map(|e| e.id().to_os_string()).collect();
            self.selected.extend(ids);
        }
        self.selected.len()
    }

    /// Toggle selection of the current entry and move down.
    pub fn toggle_current(&mut self) {
        if let Some(id) = self.current().map(|e| e.id().to_os_string())
            && !self.selected.remove(&id)
        {
            self.selected.insert(id);
        }
        self.move_down();
    }

    pub fn ensure_visible(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }
        self.scroll = crate::keep::end_scroll(self.scroll, self.entries.len(), height);
    }

    /// Selected entries in list order, else the current entry.
    pub fn targets(&self) -> Vec<TrashEntry> {
        if self.selected.is_empty() {
            return self.current().cloned().into_iter().collect();
        }
        self.entries
            .iter()
            .filter(|e| self.selected.contains(e.id()))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
pub use fake::FakeTrash;

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::fs;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicI64;

    /// Functional fake backed by a temp directory: `delete` really moves the
    /// file away, `restore` moves it back (never overwriting).
    pub struct FakeTrash {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        view: bool,
        next: AtomicI64,
        last_time: AtomicI64,
        /// When set, every deletion gets exactly this timestamp.
        pub fixed_time: Mutex<Option<i64>>,
        /// List in the reverse of the usual order (arbitrary order).
        pub reverse_list: AtomicBool,
        items: Mutex<Vec<(TrashEntry, PathBuf)>>,
        /// Every path handed to `delete`.
        pub trashed: Mutex<Vec<PathBuf>>,
        /// How many each call of `delete` was handed.
        pub delete_calls: Mutex<Vec<usize>>,
        /// See [`TrashBackend::batch`].
        pub batch: AtomicUsize,
        /// Cancelled (by the person) while this call of `delete` runs: what
        /// it was handed stays.
        pub cancel_at: Mutex<Option<usize>>,
        /// As the Finder: a call that waits at `gate` can be cut off.
        pub cuts: AtomicBool,
        /// It answers nothing for this path, which stays.
        pub silent: Mutex<Option<PathBuf>>,
        /// While set and false, `delete` blocks (up to 2 s).
        pub gate: Mutex<Option<Arc<AtomicBool>>>,
        /// While set and false, `open_os_trash` blocks (up to 2 s).
        pub open_gate: Mutex<Option<Arc<AtomicBool>>>,
        pub fail_paths: Mutex<HashMap<PathBuf, String>>,
        pub fail_list: Mutex<Option<String>>,
        /// Original paths of each `restore` call.
        pub restore_calls: Mutex<Vec<Vec<PathBuf>>>,
        /// Ids of each `purge` call.
        pub purge_calls: Mutex<Vec<Vec<OsString>>>,
        pub list_calls: AtomicUsize,
        pub item_list_calls: AtomicUsize,
        pub open_calls: AtomicUsize,
    }

    impl FakeTrash {
        /// Linux-like: the in-panel view works.
        pub fn new() -> Self {
            Self::build(true, tempfile::tempdir().unwrap())
        }

        /// macOS-like: no view, only "open the OS trash".
        pub fn mac() -> Self {
            Self::build(false, tempfile::tempdir().unwrap())
        }

        /// On the drive of `dir`, for what is deleted there.
        #[cfg(target_os = "macos")]
        pub fn beside(dir: &Path) -> Self {
            Self::build(false, tempfile::tempdir_in(dir).unwrap())
        }

        fn build(view: bool, tmp: tempfile::TempDir) -> Self {
            let dir = tmp.path().join("Trash");
            fs::create_dir_all(&dir).unwrap();
            Self {
                _tmp: tmp,
                dir,
                view,
                next: AtomicI64::new(1),
                last_time: AtomicI64::new(0),
                fixed_time: Mutex::new(None),
                reverse_list: AtomicBool::new(false),
                items: Mutex::new(Vec::new()),
                trashed: Mutex::new(Vec::new()),
                delete_calls: Mutex::new(Vec::new()),
                batch: AtomicUsize::new(1),
                cancel_at: Mutex::new(None),
                cuts: AtomicBool::new(false),
                silent: Mutex::new(None),
                gate: Mutex::new(None),
                open_gate: Mutex::new(None),
                fail_paths: Mutex::new(HashMap::new()),
                fail_list: Mutex::new(None),
                restore_calls: Mutex::new(Vec::new()),
                purge_calls: Mutex::new(Vec::new()),
                list_calls: AtomicUsize::new(0),
                item_list_calls: AtomicUsize::new(0),
                open_calls: AtomicUsize::new(0),
            }
        }

        /// Give the item called `name` this size.
        pub fn set_size(&self, name: &str, size: Option<u64>) {
            for (e, _) in self.items.lock().unwrap().iter_mut() {
                if e.name() == name {
                    e.size = size;
                }
            }
        }

        /// An item whose original location is unknown.
        pub fn add_orphan(&self, name: &str) {
            let n = self.next.fetch_add(1, Ordering::SeqCst);
            let stored = self.dir.join(format!("orphan{n}"));
            fs::write(&stored, "o").unwrap();
            let item = TrashItem {
                id: format!("id{n}").into(),
                name: name.into(),
                original_parent: PathBuf::new(),
                time_deleted: now_secs(),
            };
            self.items
                .lock()
                .unwrap()
                .push((TrashEntry::new(item, Some(1), false), stored));
        }

        /// Make every stored item look like a different deletion (new time).
        pub fn bump_times(&self) {
            for (e, _) in self.items.lock().unwrap().iter_mut() {
                e.item.time_deleted += 1000;
            }
        }

        pub fn count(&self) -> usize {
            self.items.lock().unwrap().len()
        }

        pub fn names(&self) -> Vec<String> {
            let mut v: Vec<_> = self
                .items
                .lock()
                .unwrap()
                .iter()
                .map(|(e, _)| e.clone())
                .collect();
            sort_newest_first(&mut v);
            v.iter().map(TrashEntry::name).collect()
        }
    }

    impl FakeTrash {
        fn restore_inner(&self, items: &[TrashEntry]) -> RestoreResult {
            self.restore_calls
                .lock()
                .unwrap()
                .push(items.iter().filter_map(TrashEntry::original_path).collect());
            let mut res = RestoreResult::default();
            let mut store = self.items.lock().unwrap();
            for it in items {
                let Some(dest) = it.original_path() else {
                    res.errors.push(format!("{}: 원래 위치 모름", it.name()));
                    continue;
                };
                let Some(pos) = store.iter().position(|(e, _)| e.id() == it.id()) else {
                    res.errors.push(format!("{}: 휴지통에 없음", it.name()));
                    continue;
                };
                if dest.symlink_metadata().is_ok() {
                    res.collisions.push(dest);
                    continue;
                }
                match fs::rename(&store[pos].1, &dest) {
                    Ok(()) => {
                        store.remove(pos);
                        res.restored.push(dest);
                    }
                    Err(e) => res.errors.push(e.to_string()),
                }
            }
            res
        }
    }

    impl Default for FakeTrash {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TrashBackend for FakeTrash {
        fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
            let gate = self.gate.lock().unwrap().clone();
            if let Some(g) = gate {
                let start = std::time::Instant::now();
                while !g.load(Ordering::SeqCst) && start.elapsed().as_secs() < 60 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            self.trashed.lock().unwrap().extend(paths.iter().cloned());
            self.delete_calls.lock().unwrap().push(paths.len());
            let silent = self.silent.lock().unwrap().clone();
            paths
                .iter()
                .filter(|p| Some(*p) != silent.as_ref())
                .map(|p| {
                    if let Some(msg) = self.fail_paths.lock().unwrap().get(p) {
                        return (p.clone(), Err(msg.clone()));
                    }
                    let n = self.next.fetch_add(1, Ordering::SeqCst);
                    let stored = self.dir.join(format!("item{n}"));
                    if let Err(e) = fs::rename(p, &stored) {
                        return (p.clone(), Err(e.to_string()));
                    }
                    // Strictly increasing so "newest first" is deterministic.
                    let t = match *self.fixed_time.lock().unwrap() {
                        Some(t) => t,
                        None => now_secs().max(self.last_time.load(Ordering::SeqCst) + 1),
                    };
                    self.last_time.store(t, Ordering::SeqCst);
                    let item = TrashItem {
                        id: format!("id{n}").into(),
                        name: p.file_name().unwrap().to_os_string(),
                        original_parent: p.parent().unwrap().to_path_buf(),
                        time_deleted: t,
                    };
                    let is_dir = stored.is_dir();
                    self.items
                        .lock()
                        .unwrap()
                        .push((TrashEntry::new(item, Some(1), is_dir), stored));
                    (p.clone(), Ok(()))
                })
                .collect()
        }

        fn delete_watched(
            &self,
            paths: &[PathBuf],
            _load: &mut crate::recycle::Load,
            watch: &Watch,
        ) -> Vec<(PathBuf, Result<(), String>)> {
            let call = self.delete_calls.lock().unwrap().len();
            if *self.cancel_at.lock().unwrap() == Some(call) {
                watch.cancel();
            } else if !self.cuts.load(Ordering::SeqCst) {
                return self.delete(paths);
            } else {
                let gate = self.gate.lock().unwrap().clone();
                let shut = || gate.as_ref().is_some_and(|g| !g.load(Ordering::SeqCst));
                let start = std::time::Instant::now();
                watch.asking(|| {
                    while shut() && !watch.is_cut() && start.elapsed().as_secs() < 60 {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                });
                if !watch.is_cut() {
                    return self.delete(paths);
                }
            }
            let stays = |p: &PathBuf| (p.clone(), Err(finder_cancelled_msg().to_string()));
            paths.iter().map(stays).collect()
        }

        fn batch(&self) -> usize {
            self.batch.load(Ordering::SeqCst)
        }

        fn list(&self) -> Result<Vec<TrashEntry>, String> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(m) = self.fail_list.lock().unwrap().clone() {
                return Err(m);
            }
            let mut v: Vec<_> = self
                .items
                .lock()
                .unwrap()
                .iter()
                .map(|(e, _)| e.clone())
                .collect();
            sort_newest_first(&mut v);
            if self.reverse_list.load(Ordering::SeqCst) {
                v.reverse();
            }
            Ok(v)
        }

        fn list_items(&self) -> Result<Vec<TrashItem>, String> {
            self.item_list_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(m) = self.fail_list.lock().unwrap().clone() {
                return Err(m);
            }
            Ok(self
                .items
                .lock()
                .unwrap()
                .iter()
                .map(|(e, _)| e.item.clone())
                .collect())
        }

        fn restore(&self, items: &[TrashEntry]) -> RestoreResult {
            restore_guarded(
                items,
                |e| {
                    self.items
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|(x, _)| x.id() == e.id())
                        .map_or(Ok(false), |(_, p)| {
                            p.symlink_metadata()
                                .map(|m| m.file_type().is_symlink())
                                .map_err(|e| e.to_string())
                        })
                },
                |ok| self.restore_inner(ok),
            )
        }

        fn purge(&self, items: &[TrashEntry]) -> Result<(), String> {
            self.purge_calls
                .lock()
                .unwrap()
                .push(items.iter().map(|e| e.id().to_os_string()).collect());
            let mut store = self.items.lock().unwrap();
            for it in items {
                if let Some(pos) = store.iter().position(|(e, _)| e.id() == it.id()) {
                    let (_, stored) = store.remove(pos);
                    let _ = if stored.is_dir() {
                        fs::remove_dir_all(stored)
                    } else {
                        fs::remove_file(stored)
                    };
                }
            }
            Ok(())
        }

        fn open_os_trash(&self) -> Result<(), String> {
            let gate = self.open_gate.lock().unwrap().clone();
            if let Some(g) = gate {
                let start = std::time::Instant::now();
                while !g.load(Ordering::SeqCst) && start.elapsed().as_secs() < 60 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            self.open_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn supports_view(&self) -> bool {
            self.view
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn only_the_disk_of_the_home_trash_is_left_to_the_finder() {
        let volume = |at: &str, own| super::Volume { at: at.into(), own };
        let (home, net) = (volume("/data", true), volume("/data", false));
        let other = volume("/Volumes/x", true);
        assert!(super::by_finder(Some(&home), Some(&home), false, false));
        assert!(!super::by_finder(Some(&home), Some(&home), false, true));
        for (folder, trash, mounted_there) in [
            (Some(&other), Some(&home), false),
            // a disk mounted at the item itself
            (Some(&home), Some(&home), true),
            // a home on a server, with a `.Trash` in it
            (Some(&net), Some(&net), false),
            // not known
            (None, Some(&home), false),
            (Some(&home), None, false),
            (None, None, false),
        ] {
            let finder = super::by_finder(folder, trash, mounted_there, false);
            assert!(!finder, "{folder:?} {trash:?} {mounted_there}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_real_folder_in_the_home_is_its_trash() {
        let disk = Disk::new();
        let home = disk.tmp.path();
        let trash = home.join(".Trash");
        assert_eq!(super::home_trash(home), None);
        std::fs::write(&trash, "x").unwrap();
        assert_eq!(super::home_trash(home), None);
        std::fs::remove_file(&trash).unwrap();
        for to in [disk.at(), home.to_path_buf()] {
            std::os::unix::fs::symlink(to, &trash).unwrap();
            assert_eq!(super::home_trash(home), None);
            std::fs::remove_file(&trash).unwrap();
        }
        std::fs::create_dir(&trash).unwrap();
        assert_eq!(super::home_trash(home), super::volume(home));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_link_to_another_disk_is_resolved_before_the_way_is_chosen() {
        let disk = Disk::new();
        std::fs::write(disk.at().join("a"), "1").unwrap();
        let link = disk.tmp.path().join("link");
        std::os::unix::fs::symlink(disk.at(), &link).unwrap();
        let (path, finder) = super::way_for(&link.join("a")).unwrap();
        assert!(!finder);
        assert_eq!(path, disk.at().canonicalize().unwrap().join("a"));
        // the disk itself, mounted in a folder of the home's disk
        assert!(!super::way_for(&disk.at()).unwrap().1);
        assert!(super::way_for(&link.join("..")).is_err());
        let (own, here) = (super::volume(&disk.at()), super::volume(disk.tmp.path()));
        assert!(own.is_some() && own != here, "{own:?} {here:?}");
    }

    /// The Finder asks for a password for a link, and then neither moves it
    /// nor answers (macOS 27).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_link_is_not_left_to_the_finder() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        std::fs::write(at("file"), "1").unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        for (link, to) in [("a", "file"), ("b", "folder"), ("c", "nowhere")] {
            symlink(to, at(link)).unwrap();
            let (path, finder) = super::way_for(&at(link)).unwrap();
            assert!(!finder, "{link}");
            assert_eq!(path.file_name().unwrap(), link, "the link, not its target");
        }
        // what is reached through one is no link
        std::fs::write(at("folder/x"), "1").unwrap();
        let plain = super::way_for(&at("file")).unwrap().1;
        assert_eq!(super::way_for(&at("b/x")).unwrap().1, plain);
        let home = dirs::home_dir().and_then(|h| super::home_trash(&h));
        assert_eq!(plain, home.is_some() && super::volume(tmp.path()) == home);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_link_goes_to_the_trash_and_its_target_stays() {
        use super::TrashBackend;
        use std::os::unix::fs::symlink;
        let disk = Disk::new();
        let at = |name: &str| disk.at().join(name);
        std::fs::write(at("file"), "1").unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        std::fs::write(at("folder/x"), "2").unwrap();
        let links = [("a", "file"), ("b", "folder"), ("c", "nowhere")];
        let paths = links.map(|(link, to)| {
            symlink(to, at(link)).unwrap();
            at(link)
        });
        let done = super::SystemTrash.delete(&paths);
        assert!(done.iter().all(|(_, r)| r.is_ok()), "{done:?}");
        let uid = unsafe { libc::getuid() };
        for (link, to) in links {
            assert!(at(link).symlink_metadata().is_err(), "{link}");
            let kept = at(&format!(".Trashes/{uid}/{link}"));
            assert_eq!(std::fs::read_link(kept).unwrap(), Path::new(to));
        }
        assert_eq!(std::fs::read_to_string(at("file")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(at("folder/x")).unwrap(), "2");
    }

    /// A disk of its own (an image), detached with the test's end.
    #[cfg(target_os = "macos")]
    struct Disk {
        tmp: tempfile::TempDir,
        /// One disk at a time.
        _one: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(target_os = "macos")]
    impl Disk {
        fn new() -> Self {
            static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            let tmp = tempfile::tempdir().unwrap();
            // (not `-quiet`: that leaves out why it failed)
            let run = |cmd: &mut std::process::Command| {
                let out = cmd.output().unwrap();
                assert!(out.status.success(), "{out:?}");
            };
            let (image, at) = (tmp.path().join("d.dmg"), tmp.path().join("disk"));
            std::fs::create_dir(&at).unwrap();
            let tool = || std::process::Command::new("/usr/bin/hdiutil");
            // macOS may be looking at the new disk when hdiutil wants to let
            // go of it: "Resource busy", and the file stays
            for tries in 1.. {
                let mut create = tool();
                create.args(["create", "-size", "10m", "-fs", "HFS+"]);
                create.args(["-volname", "hdir-test"]).arg(&image);
                let out = create.output().unwrap();
                if out.status.success() {
                    break;
                }
                let busy = String::from_utf8_lossy(&out.stderr).contains("Resource busy");
                assert!(busy && tries < 5, "{out:?}");
                let _ = std::fs::remove_file(&image);
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            run(tool()
                .args(["attach", "-nobrowse", "-mountpoint"])
                .args([&at, &image]));
            Self { tmp, _one: one }
        }

        fn at(&self) -> PathBuf {
            self.tmp.path().join("disk")
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for Disk {
        fn drop(&mut self) {
            let end = std::process::Command::new("/usr/bin/hdiutil")
                .args(["detach", "-quiet", "-force"])
                .arg(self.at())
                .status();
            if !end.is_ok_and(|s| s.success()) {
                eprintln!("still mounted: {}", self.at().display());
            }
        }
    }

    /// The Finder would delete for good there and say that all went well: the
    /// way chosen must be the one that refuses.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_disk_that_can_have_no_trash_keeps_its_files() {
        use super::TrashBackend;
        let disk = Disk::new();
        // (a file where the folder of the trash would be)
        std::fs::write(disk.at().join(".Trashes"), "x").unwrap();
        let [a, b, link] = ["a", "b", "link"].map(|name| disk.at().join(name));
        std::fs::write(&a, "1").unwrap();
        std::fs::write(&b, "2").unwrap();
        std::os::unix::fs::symlink("a", &link).unwrap();
        for paths in [
            vec![a.clone()],
            vec![link.clone()],
            vec![a.clone(), b, link],
        ] {
            let done = super::SystemTrash.delete(&paths);
            assert_eq!(done.len(), paths.len());
            for (path, end) in done {
                let why = end.unwrap_err();
                assert!(
                    why.contains("휴지통이 없") || why.contains("no trash"),
                    "{why}"
                );
                assert!(path.symlink_metadata().is_ok(), "{path:?}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn another_disk_with_a_trash_takes_files_in() {
        use super::TrashBackend;
        let disk = Disk::new();
        let file = disk.at().join("a");
        std::fs::write(&file, "1").unwrap();
        let done = super::SystemTrash.delete(std::slice::from_ref(&file));
        assert!(done[0].1.is_ok(), "{done:?}");
        assert!(file.symlink_metadata().is_err());
        // (its folder may not be listed, but a name in it may be asked for)
        let uid = unsafe { libc::getuid() };
        let kept = disk.at().join(format!(".Trashes/{uid}/a"));
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "1");
    }

    #[test]
    fn select_all_in_the_trash_view_takes_every_item_and_again_clears() {
        let mut v = TrashView::new(PathBuf::from("/prev"));
        v.set_entries(vec![
            TrashEntry::new(
                TrashItem {
                    id: "1".into(),
                    name: "a".into(),
                    original_parent: PathBuf::from("/x"),
                    time_deleted: 0,
                },
                None,
                false,
            ),
            TrashEntry::new(
                TrashItem {
                    id: "2".into(),
                    name: "b".into(),
                    original_parent: PathBuf::from("/x"),
                    time_deleted: 0,
                },
                None,
                false,
            ),
        ]);
        assert_eq!(v.select_all(), 2);
        assert_eq!(v.targets().len(), 2);
        assert_eq!(v.select_all(), 0);
        assert!(v.selected.is_empty());
    }

    use super::*;
    use std::cell::RefCell;

    fn item(id: &str, parent: &str, name: &str, at: i64) -> TrashItem {
        TrashItem {
            id: id.into(),
            name: name.into(),
            original_parent: PathBuf::from(parent),
            time_deleted: at,
        }
    }

    fn entry(id: &str, parent: &str, name: &str, at: i64) -> TrashEntry {
        TrashEntry::new(item(id, parent, name, at), Some(1), false)
    }

    fn view_with(n: usize) -> TrashView {
        let mut v = TrashView::new(PathBuf::from("/prev"));
        v.set_entries(
            (0..n)
                .map(|i| entry(&format!("id{i}"), "/p", &format!("n{i}"), i as i64 + 1))
                .collect(),
        );
        v
    }

    // ---- entry ----

    #[cfg(unix)]
    #[test]
    fn entry_original_path_needs_an_absolute_parent() {
        let e = entry("i", "/srv/data", "한글 문서", 5);
        assert_eq!(
            e.original_path(),
            Some(PathBuf::from("/srv/data/한글 문서"))
        );
        assert_eq!(e.name(), "한글 문서");
        assert_eq!(e.deleted_at(), Some(5));
        let lost = entry("i", "", "x", 0);
        assert_eq!(lost.original_path(), None);
        assert_eq!(lost.original_parent(), None);
        assert_eq!(lost.deleted_at(), None);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_display_lossy_but_keep_the_raw_name() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(vec![b'a', 0xff, b'b']);
        let mut it = item("i", "/p", "x", 1);
        it.name = raw.clone();
        let e = TrashEntry::new(it, None, false);
        assert_eq!(e.name(), "a\u{fffd}b");
        assert_eq!(e.original_path(), Some(Path::new("/p").join(raw)));
    }

    #[test]
    fn sort_newest_first_orders_by_deletion_time() {
        let mut v = vec![
            entry("a", "/p", "a", 1),
            entry("c", "/p", "c", 3),
            entry("b", "/p", "b", 2),
        ];
        sort_newest_first(&mut v);
        let ids: Vec<_> = v.iter().map(|e| e.id().to_owned()).collect();
        assert_eq!(ids, ["c", "b", "a"]);
    }

    // ---- restore_with ----

    #[test]
    fn restore_with_restores_one_item_per_call() {
        let sizes = RefCell::new(Vec::new());
        let r = restore_with(
            vec![item("1", "/p", "a", 1), item("2", "/p", "b", 2)],
            |v| {
                sizes.borrow_mut().push(v.len());
                Ok(())
            },
        );
        assert_eq!(r.restored, [PathBuf::from("/p/a"), PathBuf::from("/p/b")]);
        assert!(r.collisions.is_empty() && r.errors.is_empty());
        assert_eq!(*sizes.borrow(), [1, 1]);
    }

    #[test]
    fn restore_with_collision_skips_that_item_and_continues_with_the_rest() {
        let r = restore_with(
            vec![
                item("1", "/p", "a", 1),
                item("2", "/p", "b", 2),
                item("3", "/p", "c", 3),
            ],
            |v| {
                if v[0].name == "b" {
                    return Err(trash::Error::RestoreCollision {
                        path: PathBuf::from("/p/b"),
                        remaining_items: v,
                    });
                }
                Ok(())
            },
        );
        assert_eq!(r.restored, [PathBuf::from("/p/a"), PathBuf::from("/p/c")]);
        assert_eq!(r.collisions, [PathBuf::from("/p/b")]);
        assert!(r.errors.is_empty());
    }

    #[test]
    fn restore_with_twins_restores_one_and_reports_the_other_as_collision() {
        let calls = RefCell::new(0);
        let r = restore_with(
            vec![item("1", "/p", "a", 1), item("2", "/p", "a", 2)],
            |_| {
                *calls.borrow_mut() += 1;
                Ok(())
            },
        );
        assert_eq!(*calls.borrow(), 1);
        assert_eq!(r.restored.len(), 1);
        assert_eq!(r.collisions, [PathBuf::from("/p/a")]);
    }

    #[test]
    fn restore_with_an_error_does_not_stop_the_other_items() {
        let r = restore_with(
            vec![item("1", "/p", "a", 1), item("2", "/p", "b", 2)],
            |v| {
                if v[0].name == "a" {
                    return Err(trash::Error::Unknown {
                        description: "boom".into(),
                    });
                }
                Ok(())
            },
        );
        assert_eq!(r.restored, [PathBuf::from("/p/b")]);
        assert_eq!(r.errors.len(), 1);
        assert!(r.errors[0].contains("boom") && r.errors[0].contains("a"));
    }

    #[test]
    fn restore_summary_wording() {
        let mut r = RestoreResult {
            restored: vec!["/a".into(), "/b".into()],
            ..Default::default()
        };
        assert_eq!(r.summary(), "복원: 2개");
        r.collisions = vec!["/c".into(), "/d".into()];
        assert_eq!(
            r.summary(),
            "복원: 2개 · 원래 위치에 같은 이름이 있어 건너뜀: /c 외 1개"
        );
        r.restored.clear();
        r.errors = vec!["boom".into()];
        assert_eq!(
            r.summary(),
            "원래 위치에 같은 이름이 있어 건너뜀: /c 외 1개 · 실패 1개: boom"
        );
    }

    // ---- matching ----

    #[test]
    fn match_fresh_keeps_only_still_listed_ids_and_counts_the_rest() {
        let wanted = vec![entry("1", "/p", "a", 1), entry("2", "/p", "b", 2)];
        let fresh = vec![entry("2", "/p", "b", 2), entry("9", "/p", "z", 9)];
        let (keep, skipped) = match_fresh(&wanted, &fresh);
        assert_eq!(keep.len(), 1);
        assert_eq!(keep[0].id(), "2");
        assert_eq!(skipped, 1);
    }

    #[test]
    fn match_fresh_requires_the_whole_identity_not_just_the_id() {
        let wanted = vec![entry("1", "/p", "a", 1)];
        for changed in [
            entry("1", "/p", "a", 2),
            entry("1", "/q", "a", 1),
            entry("1", "/p", "b", 1),
        ] {
            let (keep, skipped) = match_fresh(&wanted, &[changed]);
            assert!(keep.is_empty(), "reused id must not match");
            assert_eq!(skipped, 1);
        }
        let (keep, skipped) = match_fresh(&wanted, &[entry("1", "/p", "a", 1)]);
        assert_eq!((keep.len(), skipped), (1, 0));
    }

    #[cfg(unix)]
    #[test]
    fn payload_path_maps_info_id_to_files_dir() {
        assert_eq!(
            payload_path(OsStr::new("/h/.local/share/Trash/info/a b.txt.trashinfo")),
            Some(PathBuf::from("/h/.local/share/Trash/files/a b.txt"))
        );
        assert_eq!(payload_path(OsStr::new("/h/Trash/info/noext")), None);
        assert_eq!(payload_path(OsStr::new("id7")), None);
    }

    #[cfg(unix)]
    #[test]
    fn restore_refuses_symlink_items_and_restores_the_rest() {
        use std::os::unix::fs::symlink;
        let store = FakeTrash::new();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        symlink(&target, &link).unwrap();
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "p").unwrap();
        for (_, r) in store.delete(&[link.clone(), plain.clone()]) {
            r.unwrap();
        }
        let all = store.list().unwrap();
        let res = store.restore(&all);
        assert_eq!(res.restored, std::slice::from_ref(&plain));
        assert_eq!(res.errors.len(), 1);
        assert!(res.errors[0].contains(symlink_msg()), "{:?}", res.errors);
        assert!(res.errors[0].contains("link"));
        assert!(link.symlink_metadata().is_err(), "no stray dir or link");
        assert_eq!(store.count(), 1, "the link stays in the trash");
        assert_eq!(
            store.restore_calls.lock().unwrap().last().unwrap(),
            std::slice::from_ref(&plain),
            "the backend never sees the symlink item"
        );
    }

    // ---- delete_with ----

    #[test]
    fn delete_with_bulk_success_reports_every_path_ok() {
        let paths = vec![PathBuf::from("/x/a"), PathBuf::from("/x/b")];
        let r = delete_with(
            &paths,
            &Default::default(),
            |_| Ok(()),
            |_| panic!("no single calls"),
        );
        assert!(r.iter().all(|(_, r)| r.is_ok()) && r.len() == 2);
    }

    #[test]
    fn delete_with_bulk_failure_retries_the_remaining_paths_one_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let (gone, left, bad) = (
            dir.path().join("gone"),
            dir.path().join("left"),
            dir.path().join("bad"),
        );
        std::fs::write(&left, "").unwrap();
        std::fs::write(&bad, "").unwrap();
        let paths = vec![gone.clone(), left.clone(), bad.clone()];
        let singles = RefCell::new(Vec::new());
        let r = delete_with(
            &paths,
            &Default::default(),
            |_| Err(failed("bulk")),
            |p| {
                singles.borrow_mut().push(p.to_path_buf());
                if p == bad {
                    Err(failed("denied"))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(*singles.borrow(), [left.clone(), bad.clone()]);
        assert_eq!(r[0], (gone, Ok(())), "already trashed by the bulk call");
        assert_eq!(r[1], (left, Ok(())));
        assert_eq!(r[2], (bad, Err("denied".into())));
    }

    #[cfg(unix)]
    #[test]
    fn delete_with_bulk_failure_only_treats_not_found_as_trashed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        // "file/child": stat fails with ENOTDIR, which is not "already gone".
        let weird = file.join("child");
        let gone = dir.path().join("gone");
        let paths = vec![gone.clone(), weird.clone()];
        let w = Default::default();
        let r = delete_with(
            &paths,
            &w,
            |_| Err(failed("bulk")),
            |_| Err(failed("single")),
        );
        assert_eq!(r[0], (gone, Ok(())));
        assert_eq!(r[1].0, weird);
        assert!(r[1].1.is_err(), "not-found only; other errors are failures");
    }

    #[test]
    fn delete_with_single_path_skips_the_bulk_call() {
        let paths = vec![PathBuf::from("/x/a")];
        let w = Default::default();
        let r = delete_with(&paths, &w, |_| panic!("no bulk"), |_| Err(failed("e")));
        assert_eq!(r, [(PathBuf::from("/x/a"), Err("e".into()))]);
    }

    // ---- view ----

    #[test]
    fn fmt_datetime_pads() {
        assert_eq!(fmt_datetime(2026, 3, 7, 4, 5), "2026-03-07 04:05");
    }

    #[test]
    fn format_local_has_expected_shape() {
        let s = format_local(1_700_000_000);
        assert_eq!(s.len(), 16);
        assert!(s.starts_with("2023-11-1"), "{s}");
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[13..14], ":");
    }

    #[test]
    fn view_set_entries_clamps_cursor() {
        let mut v = view_with(5);
        v.cursor = 4;
        v.set_entries(vec![
            entry("id0", "/p", "n0", 1),
            entry("id1", "/p", "n1", 2),
        ]);
        assert_eq!(v.cursor, 1);
        v.set_entries(vec![]);
        assert_eq!(v.cursor, 0);
        assert!(v.current().is_none());
    }

    #[test]
    fn view_set_entries_keeps_cursor_on_same_entry_and_prunes_selection() {
        let mut v = view_with(4);
        v.cursor = 2; // id2
        v.selected.insert("id0".into());
        v.selected.insert("id2".into());
        v.set_entries(vec![
            entry("id2", "/p", "n2", 3),
            entry("id3", "/p", "n3", 4),
        ]);
        assert_eq!(v.current().unwrap().id(), "id2");
        assert_eq!(v.selected, HashSet::from([OsString::from("id2")]));
    }

    #[test]
    fn view_set_entries_goes_to_the_next_entry_when_the_cursors_is_gone() {
        let mut v = view_with(10);
        v.cursor = 4;
        v.scroll = 2;
        let left =
            [0, 3, 5, 6, 7, 8, 9].map(|i| entry(&format!("id{i}"), "/p", &format!("n{i}"), i + 1));
        v.set_entries(left.to_vec());
        assert_eq!(v.current().unwrap().id(), "id5");
        assert_eq!((v.cursor, v.scroll), (2, 0), "the same screen row");
    }

    #[test]
    fn view_shows_no_empty_rows_at_the_end() {
        let mut v = view_with(10);
        v.cursor = 9;
        v.scroll = 7;
        v.set_entries(v.entries[..8].to_vec());
        v.ensure_visible(3);
        assert_eq!((v.cursor, v.scroll), (7, 5));
    }

    #[test]
    fn view_movement_clamps() {
        let mut v = view_with(10);
        v.move_up();
        assert_eq!(v.cursor, 0);
        v.move_down();
        assert_eq!(v.cursor, 1);
        v.page_down(4);
        assert_eq!(v.cursor, 5);
        v.page_down(40);
        assert_eq!(v.cursor, 9);
        v.page_up(3);
        assert_eq!(v.cursor, 6);
        v.home();
        assert_eq!(v.cursor, 0);
        v.end();
        assert_eq!(v.cursor, 9);
        v.move_down();
        assert_eq!(v.cursor, 9);
    }

    #[test]
    fn view_toggle_and_targets() {
        let mut v = view_with(4);
        assert_eq!(v.targets().len(), 1);
        assert_eq!(v.targets()[0].id(), "id0");
        v.toggle_current(); // select id0, cursor -> 1
        v.move_down();
        v.toggle_current(); // select id2, cursor -> 3
        let ids: Vec<_> = v.targets().iter().map(|e| e.id().to_owned()).collect();
        assert_eq!(ids, ["id0", "id2"]);
        v.home();
        v.toggle_current(); // deselect id0
        assert_eq!(v.targets().len(), 1);
        assert!(view_with(0).targets().is_empty());
    }

    #[test]
    fn view_ensure_visible_scrolls() {
        let mut v = view_with(20);
        v.cursor = 12;
        v.ensure_visible(5);
        assert_eq!(v.scroll, 8);
        v.cursor = 2;
        v.ensure_visible(5);
        assert_eq!(v.scroll, 2);
    }

    // ---- payload / guard ----

    #[cfg(unix)]
    #[test]
    fn payload_path_keeps_non_utf8_names() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let mut id = b"/h/Trash/info/a".to_vec();
        id.push(0xff);
        id.extend_from_slice(b".trashinfo");
        let id = OsString::from_vec(id);
        let mut want = b"/h/Trash/files/a".to_vec();
        want.push(0xff);
        assert_eq!(
            payload_path(&id).map(|p| p.as_os_str().as_bytes().to_vec()),
            Some(want)
        );
    }

    #[cfg(unix)]
    #[test]
    fn payload_is_link_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let info = dir.path().join("info");
        let files = dir.path().join("files");
        std::fs::create_dir_all(&info).unwrap();
        std::fs::create_dir_all(&files).unwrap();
        let id = |n: &str| info.join(format!("{n}.trashinfo"));
        std::fs::write(files.join("plain"), "").unwrap();
        std::os::unix::fs::symlink("/", files.join("link")).unwrap();
        assert_eq!(payload_is_link(id("plain").as_os_str()), Ok(false));
        assert_eq!(payload_is_link(id("link").as_os_str()), Ok(true));
        assert_eq!(payload_is_link(id("absent").as_os_str()), Ok(false));
        // payload cannot be determined
        assert!(payload_is_link(OsStr::new("id7")).is_err());
        // lstat fails with something other than NotFound (ENOTDIR)
        std::fs::write(dir.path().join("files2"), "").unwrap();
        let odd = dir.path().join("files2").join("x");
        let _ = odd; // the payload dir itself is a file below
        let bad_root = dir.path().join("t2");
        std::fs::create_dir_all(bad_root.join("info")).unwrap();
        std::fs::write(bad_root.join("files"), "i am a file").unwrap();
        let bad = bad_root.join("info").join("z.trashinfo");
        assert!(payload_is_link(bad.as_os_str()).is_err());
    }

    #[test]
    fn restore_guarded_refuses_items_it_cannot_verify() {
        let e = entry("id7", "/p", "a", 1);
        let res = restore_guarded(
            std::slice::from_ref(&e),
            |_| Err("nope".into()),
            |_| panic!("must not reach the backend"),
        );
        assert!(res.restored.is_empty());
        assert!(res.errors[0].contains(unverified_msg()), "{res:?}");
    }

    // ---- verified restore / cheap listing ----

    #[test]
    fn restore_verified_skips_entries_that_changed_since_they_were_listed() {
        let store = FakeTrash::new();
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        for (_, r) in store.delete(&[a.clone(), b.clone()]) {
            r.unwrap();
        }
        let mut wanted = store.list().unwrap();
        // a's entry is stale (e.g. the id was reused for another deletion)
        let stale = wanted.iter_mut().find(|e| e.name() == "a").unwrap();
        stale.item.time_deleted += 1;
        let res = restore_verified(&store, &wanted);
        assert_eq!(res.restored, std::slice::from_ref(&b));
        assert_eq!(res.changed, 1);
        assert!(!a.exists());
        assert!(res.summary().contains(changed_msg()), "{}", res.summary());
    }

    #[test]
    fn restore_verified_reports_a_listing_failure_and_restores_nothing() {
        let store = FakeTrash::new();
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::write(&a, "a").unwrap();
        store.delete(std::slice::from_ref(&a))[0].1.clone().unwrap();
        let wanted = store.list().unwrap();
        *store.fail_list.lock().unwrap() = Some("busy".into());
        let res = restore_verified(&store, &wanted);
        assert!(res.restored.is_empty() && res.errors[0].contains("busy"));
        assert!(store.restore_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn delete_tracked_identifies_with_the_cheap_listing_only() {
        use std::sync::atomic::Ordering;
        let store = FakeTrash::new();
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::write(&a, "a").unwrap();
        let d = delete_tracked(&store, std::slice::from_ref(&a));
        assert_eq!(d.undo.len(), 1);
        assert_eq!(store.list_calls.load(Ordering::SeqCst), 0, "no lstat list");
        assert_eq!(store.item_list_calls.load(Ordering::SeqCst), 2);
    }

    // ---- fake sanity ----

    #[test]
    fn system_trash_view_support_follows_the_os() {
        assert_eq!(
            SystemTrash.supports_view(),
            cfg!(any(target_os = "linux", windows))
        );
    }

    #[cfg(windows)]
    #[test]
    fn format_local_matches_the_zone_api_for_known_instants() {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
        // (unix seconds, UTC y, mo, d, h, mi, s): winter, summer and autumn dates, so
        // a zone with DST yields different offsets; the UTC fields are written out
        // by hand, independent of format_local's FILETIME path.
        let cases = [
            (1_011_096_000_i64, (2002u16, 1u16, 15u16, 12u16, 0u16, 0u16)),
            (993_988_800, (2001, 7, 1, 12, 0, 0)),
            (1_000_000_000, (2001, 9, 9, 1, 46, 40)),
        ];
        for (ts, (y, mo, d, h, mi, sec)) in cases {
            let utc = SYSTEMTIME {
                wYear: y,
                wMonth: mo,
                wDayOfWeek: 0,
                wDay: d,
                wHour: h,
                wMinute: mi,
                wSecond: sec,
                wMilliseconds: 0,
            };
            // SAFETY: plain data; valid pointers; null zone = current zone.
            let mut l: SYSTEMTIME = unsafe { std::mem::zeroed() };
            assert!(
                unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut l) } != 0
            );
            let want = fmt_datetime(
                l.wYear as i32,
                l.wMonth as u32,
                l.wDay as u32,
                l.wHour as u32,
                l.wMinute as u32,
            );
            assert_eq!(format_local(ts), want, "ts {ts}");
        }
        assert_eq!(format_local(i64::MIN), "-");
    }

    #[test]
    fn size_and_kind_come_from_the_item_itself() {
        let t = tempfile::tempdir().unwrap();
        let p = |n: &str| t.path().join(n);
        std::fs::create_dir(p("dir.zip")).unwrap();
        std::fs::write(p("dir.zip").join("in"), "x").unwrap();
        // a folder to the Windows Shell
        let mut empty = b"PK\x05\x06".to_vec();
        empty.resize(22, 0);
        std::fs::write(p("a.zip"), empty).unwrap();
        assert_eq!(size_and_kind(&p("dir.zip")), (None, true));
        assert_eq!(size_and_kind(&p("a.zip")), (Some(22), false));
        assert_eq!(size_and_kind(&p("none")), (None, false));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(p("dir.zip"), p("ln")).unwrap();
            assert_eq!(size_and_kind(&p("ln")), (None, false));
        }
    }

    #[test]
    fn a_shortcut_keeps_its_extension() {
        for (name, stored, want) in [
            ("memo", "$RABC123.lnk", "memo.lnk"),
            ("한글 v1.2", "$RABC123.url", "한글 v1.2.url"),
            ("a.TXT", "$RABC123.TXT", "a.TXT"),
            ("q.Σ", "$RABC123.Σ", "q.Σ"),
            (".gitignore", "$RABC123.gitignore", ".gitignore"),
            ("plain", "$RABC123", "plain"),
            ("odd", "other.lnk", "odd"),
        ] {
            let id = format!(r"C:\$Recycle.Bin\S-1-5.21\{stored}");
            let got = full_name(name.as_ref(), id.as_ref());
            assert_eq!(got, want, "{stored}");
        }
    }

    #[test]
    fn the_name_comes_from_the_info_file() {
        let info = |version: u8, path: &str| {
            let mut v = vec![version];
            v.resize(24, 0);
            let units: Vec<u16> = path.encode_utf16().chain([0]).collect();
            if version == 2 {
                v.extend((units.len() as u32).to_le_bytes());
            }
            v.extend(units.iter().flat_map(|u| u.to_le_bytes()));
            if version == 1 {
                v.resize(544, 0);
            }
            v
        };
        for version in [1, 2] {
            let i = info(version, r"C:\한글 폴더\memo.lnk.lnk");
            assert_eq!(name_in_info(&i).as_deref(), Some("memo.lnk.lnk"));
            assert_eq!(name_in_info(&i[..20]), None, "cut short");
        }
        for bad in [vec![], info(3, r"C:\a"), info(2, ""), info(2, r"C:\")] {
            assert_eq!(name_in_info(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn restore_summary_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let r = RestoreResult {
                restored: vec!["/a".into()],
                collisions: vec!["/b".into(), "/c".into()],
                changed: 1,
                errors: vec!["boom".into()],
            };
            assert_eq!(
                r.summary(),
                "Restored: 1 · Skipped, same name exists at original location: /b (+1 more) \
                 · Skipped, trash item changed: 1 · Failed 1: boom"
            );
        });
    }

    // ---- HDIR-255: select old items, sort by size, selection summary ----

    const DAY: i64 = 86_400;

    fn sized(id: &str, at: i64, size: Option<u64>) -> TrashEntry {
        TrashEntry::new(item(id, "/p", id, at), size, false)
    }

    fn view_of(entries: Vec<TrashEntry>) -> TrashView {
        let mut v = TrashView::new(PathBuf::from("/prev"));
        v.set_entries(entries);
        v
    }

    fn ids(v: &TrashView) -> Vec<String> {
        v.entries
            .iter()
            .map(|e| e.id().to_string_lossy().into_owned())
            .collect()
    }

    fn selected(v: &TrashView) -> Vec<String> {
        let mut s: Vec<String> = v
            .selected
            .iter()
            .map(|i| i.to_string_lossy().into_owned())
            .collect();
        s.sort();
        s
    }

    #[test]
    fn parse_days_takes_whole_numbers_from_1_to_36500() {
        assert_eq!(parse_days("30"), Some(30));
        assert_eq!(parse_days(" 1 "), Some(1));
        assert_eq!(parse_days("36500"), Some(36500));
        for bad in [
            "",
            "0",
            "36501",
            "-1",
            "+5",
            "1.5",
            "3 0",
            "abc",
            "30d",
            "99999999999",
        ] {
            assert_eq!(parse_days(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn select_older_than_takes_items_at_least_n_whole_days_old_and_replaces_the_selection() {
        let now = 1_000 * DAY;
        let mut v = view_of(vec![
            sized("fresh", now - DAY, Some(1)),
            sized("almost", now - 30 * DAY + 1, Some(1)),
            sized("exact", now - 30 * DAY, Some(1)),
            sized("old", now - 90 * DAY, Some(1)),
            sized("unknown", 0, Some(1)),
        ]);
        v.selected.insert("fresh".into());
        assert_eq!(v.select_older_than(30, now), 2);
        assert_eq!(selected(&v), ["exact", "old"]);
    }

    #[test]
    fn select_older_than_never_takes_an_unknown_deletion_time() {
        let mut v = view_of(vec![sized("unknown", 0, Some(1))]);
        assert_eq!(v.select_older_than(1, i64::MAX), 0);
        assert!(v.selected.is_empty());
    }

    #[test]
    fn select_older_than_without_a_match_keeps_the_old_selection() {
        let now = 1_000 * DAY;
        let mut v = view_of(vec![sized("a", now, Some(1)), sized("b", now, Some(1))]);
        v.selected.insert("b".into());
        assert_eq!(v.select_older_than(30, now), 0);
        assert_eq!(selected(&v), ["b"]);
    }

    fn mixed() -> Vec<TrashEntry> {
        // newest first, as the backend lists them
        vec![
            sized("dir-new", 60, None),
            sized("small", 50, Some(10)),
            sized("big", 40, Some(900)),
            sized("tie-new", 30, Some(100)),
            sized("tie-old", 20, Some(100)),
            sized("dir-old", 10, None),
        ]
    }

    #[test]
    fn largest_first_puts_unknown_sizes_last_newest_first_and_newest_comes_back() {
        let mut v = view_of(mixed());
        assert_eq!(v.sort, TrashSort::Newest, "the default");
        let newest = ids(&v);
        v.set_sort(TrashSort::Largest);
        assert_eq!(
            ids(&v),
            ["big", "tie-new", "tie-old", "small", "dir-new", "dir-old"]
        );
        v.set_sort(TrashSort::Newest);
        assert_eq!(ids(&v), newest);
    }

    #[test]
    fn a_new_order_keeps_the_cursor_on_the_same_item_and_the_selection() {
        let mut v = view_of(mixed());
        v.cursor = 1; // small
        v.selected.insert("small".into());
        v.set_sort(TrashSort::Largest);
        assert_eq!(v.current().unwrap().id(), "small");
        assert_eq!(selected(&v), ["small"]);
        v.set_sort(TrashSort::Newest);
        assert_eq!(v.current().unwrap().id(), "small");
    }

    #[test]
    fn the_order_survives_a_reload_and_the_cursor_stays_on_its_item() {
        let mut v = view_of(mixed());
        v.set_sort(TrashSort::Largest);
        v.cursor = 0; // big
        let mut reloaded = mixed();
        reloaded.insert(0, sized("huge", 70, Some(5_000)));
        v.set_entries(reloaded);
        assert_eq!(v.sort, TrashSort::Largest);
        assert_eq!(ids(&v)[..2], ["huge", "big"]);
        assert_eq!(v.current().unwrap().id(), "big");
    }

    #[test]
    fn the_selection_summary_counts_and_totals_the_known_sizes() {
        use crate::i18n::{Lang, with_lang};
        let mut v = view_of(vec![
            sized("a", 3, Some(1024)),
            sized("b", 2, Some(512)),
            sized("c", 1, None),
        ]);
        assert_eq!(v.selection_summary(), None, "nothing selected");
        v.selected.insert("a".into());
        v.selected.insert("b".into());
        with_lang(Lang::Ko, || {
            assert_eq!(v.selection_summary().as_deref(), Some("2개 선택 · 1.5K"));
        });
        v.selected.insert("c".into());
        with_lang(Lang::Ko, || {
            assert_eq!(
                v.selection_summary().as_deref(),
                Some("3개 선택 · 1.5K 이상 (크기 모름 1개)")
            );
        });
        with_lang(Lang::En, || {
            assert_eq!(
                v.selection_summary().as_deref(),
                Some("3 selected · at least 1.5K (1 of unknown size)")
            );
        });
        v.selected = HashSet::from([OsString::from("c")]);
        with_lang(Lang::Ko, || {
            assert_eq!(
                v.selection_summary().as_deref(),
                Some("1개 선택 (크기 모름 1개)"),
                "no made-up 0B"
            );
        });
    }

    #[test]
    fn a_deletion_time_in_the_future_is_not_old() {
        let now = 1_000 * DAY;
        let mut v = view_of(vec![sized("later", now + 90 * DAY, Some(1))]);
        assert_eq!(v.select_older_than(1, now), 0);
        assert!(v.selected.is_empty());
    }

    #[test]
    fn a_huge_total_does_not_overflow() {
        let mut v = view_of(vec![sized("a", 2, Some(u64::MAX)), sized("b", 1, Some(1))]);
        v.select_all();
        let total = crate::ui::human_size(u64::MAX);
        assert!(v.selection_summary().unwrap().ends_with(&total));
    }

    fn failed(why: &str) -> super::TrashError {
        why.to_string().into()
    }

    fn last(why: &str) -> super::TrashError {
        super::TrashError {
            why: why.into(),
            last: true,
        }
    }

    /// Two files in a folder of their own.
    fn two_files() -> (tempfile::TempDir, Vec<std::path::PathBuf>) {
        let tmp = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["a 가", "b 'q'"]
            .iter()
            .map(|n| tmp.path().join(n))
            .collect();
        for p in &paths {
            std::fs::write(p, "x").unwrap();
        }
        (tmp, paths)
    }

    fn whys(r: &[(std::path::PathBuf, Result<(), String>)]) -> Vec<Option<&str>> {
        r.iter()
            .map(|(_, r)| r.as_ref().err().map(String::as_str))
            .collect()
    }

    #[test]
    fn the_script_names_every_path_as_a_literal() {
        let script = super::finder_script(&["/t/a b", "/t/한글 'q' \"d\" \\e"]);
        assert_eq!(
            script,
            "tell application \"Finder\" to delete { POSIX file \"/t/a b\", \
             POSIX file \"/t/한글 'q' \\\"d\\\" \\\\e\" }"
        );
    }

    /// AppleScript writes these three as escapes and takes every other
    /// character literally.
    #[test]
    fn control_characters_in_a_name_stay_inside_the_literal() {
        let script = super::finder_script(&["/t/a\nb\rc\td\u{1}e"]);
        assert!(
            script.contains("POSIX file \"/t/a\\nb\\rc\\td\u{1}e\""),
            "{script:?}"
        );
        assert!(
            !script.contains('\n') && !script.contains('\r'),
            "{script:?}"
        );
    }

    #[test]
    fn the_finder_errors_are_told_in_words() {
        use crate::i18n::{Lang, with_lang};
        let told = |n: &str| {
            let text = format!("29:95: execution error: Finder got an error: x. ({n})\n");
            super::finder_error(text.as_bytes())
        };
        with_lang(Lang::Ko, || {
            assert_eq!(
                told("-1712"),
                last(
                    "Finder가 답하지 않음 · Finder가 띄운 창이 남아 있으면 닫으세요(암호를 넣으면 옮겨질 수 있음)"
                )
            );
            assert_eq!(told("-128"), last("취소함"));
            let denied = told("-1743");
            assert!(!denied.last);
            assert_eq!(
                denied.why,
                "Finder를 제어할 권한이 없음 · 시스템 설정 > 개인정보 보호 및 보안 > 자동화"
            );
        });
        with_lang(Lang::En, || {
            assert_eq!(
                told("-1712").why,
                "The Finder did not answer · close its box if one is still open (a password there may still move the item)"
            );
            assert_eq!(told("-128").why, "cancelled");
            assert!(told("-1743").why.contains("Automation"));
        });
        // others: what it said, on one line; a number in a name is not one
        let other = super::finder_error(b"error: \"/t/(-128)\"\n  is locked. (-5000)\n");
        assert_eq!(other, failed("error: \"/t/(-128)\" is locked. (-5000)"));
        assert!(!super::finder_error(b"").why.is_empty());
    }

    #[test]
    fn only_items_off_the_home_disk_get_the_no_trash_hint() {
        use crate::i18n::{Lang, with_lang};
        for (lang, hint, kept) in [
            (Lang::Ko, "휴지통이 없을 수 있음", "그대로 둠"),
            (Lang::En, "may have no trash", "left as it was"),
        ] {
            with_lang(lang, || {
                let home = super::system_error("denied", false);
                assert!(!home.contains(hint), "{home}");
                assert!(home.contains(kept) && home.ends_with(": denied"), "{home}");
                let away = super::system_error("denied", true);
                assert!(away.contains(hint) && away.ends_with(": denied"), "{away}");
            });
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_item_is_away_only_when_it_is_not_on_the_disk_of_the_trash() {
        let disk = Disk::new();
        let dir = disk.tmp.path().canonicalize().unwrap();
        let trash = super::volume(&dir);
        std::fs::write(disk.at().join("a"), "1").unwrap();
        std::os::unix::fs::symlink(disk.at(), dir.join("link")).unwrap();
        std::fs::write(dir.join("f"), "1").unwrap();
        let away = |p: std::path::PathBuf| super::away_from(&p, trash.as_ref());
        assert!(!away(dir.join("f")));
        // a link is where it lies, not where it leads
        assert!(!away(dir.join("link")));
        assert!(away(disk.at().canonicalize().unwrap().join("a")));
        // the disk itself, mounted in a folder of that disk
        assert!(away(dir.join("disk")));
        assert!(super::away_from(&dir.join("f"), None));
    }

    #[test]
    fn each_call_of_the_finder_has_its_own_number() {
        let watch = super::Watch::default();
        assert_eq!(watch.unanswered(), None);
        let first = watch.asking(|| watch.unanswered());
        assert_eq!(watch.unanswered(), None);
        let second = watch.asking(|| watch.unanswered());
        assert!(first.is_some() && second.is_some() && first != second);
    }

    /// A stand-in for `osascript`: `body` run by sh with `mark` as `$1`.
    #[cfg(unix)]
    fn stand_in(body: &str) -> (tempfile::TempDir, Vec<std::ffi::OsString>) {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("osascript");
        std::fs::write(&script, body).unwrap();
        let program = vec![
            "/bin/sh".into(),
            script.into(),
            tmp.path().join("mark").into(),
        ];
        (tmp, program)
    }

    #[cfg(unix)]
    const PLENTY: std::time::Duration = std::time::Duration::from_secs(60);

    #[cfg(unix)]
    #[test]
    fn the_finder_is_asked_through_the_program() {
        let (tmp, program) = stand_in("printf '%s\\n' \"$2\" \"$3\" > \"$1\"\n");
        let watch = super::Watch::default();
        let asked = super::ask_finder(&program, &["/t/a b"], PLENTY, &watch);
        assert_eq!(asked, Ok(()));
        let got = std::fs::read_to_string(tmp.path().join("mark")).unwrap();
        assert_eq!(got, format!("-e\n{}\n", super::finder_script(&["/t/a b"])));
    }

    #[cfg(unix)]
    #[test]
    fn an_error_of_the_program_comes_back_in_words() {
        let (_t, program) = stand_in("echo 'error: timed out. (-1712)' >&2\nexit 1\n");
        let watch = super::Watch::default();
        let asked = super::ask_finder(&program, &["/t/a"], PLENTY, &watch);
        let want = super::finder_error(b"(-1712)");
        assert_eq!(asked, Err(want));
    }

    #[cfg(unix)]
    #[test]
    fn the_program_that_waits_can_be_cut_off() {
        let (tmp, program) = stand_in("echo > \"$1\"\nsleep 40\n");
        let watch = super::Watch::default();
        let mark = tmp.path().join("mark");
        let start = std::time::Instant::now();
        let asked = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !mark.exists() && start.elapsed() < PLENTY {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                assert!(watch.unanswered().is_some());
                watch.cut();
            });
            super::ask_finder(&program, &["/t/a"], PLENTY, &watch)
        });
        assert_eq!(asked, Err(last(super::finder_cancelled_msg())));
        assert!(start.elapsed().as_secs() < 30, "it was waited for");
        assert_eq!(watch.unanswered(), None);
    }

    /// It is let finish, but no other is started.
    #[cfg(unix)]
    #[test]
    fn a_cancel_lets_the_call_that_is_out_answer() {
        let (tmp, program) = stand_in(
            "echo > \"$1\"\nwhile [ ! -e \"$1.go\" ]; do sleep 0.01; done\nrm \"$1.go\"\n",
        );
        let watch = super::Watch::default();
        let mark = tmp.path().join("mark");
        let start = std::time::Instant::now();
        let ask = || super::ask_finder(&program, &["/t/a"], PLENTY, &watch);
        let asked = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !mark.exists() && start.elapsed() < PLENTY {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                watch.cancel();
                std::thread::sleep(std::time::Duration::from_millis(100));
                std::fs::write(tmp.path().join("mark.go"), "").unwrap();
            });
            ask()
        });
        assert_eq!(asked, Ok(()));
        std::fs::remove_file(&mark).unwrap();
        assert_eq!(ask(), Err(last(super::finder_cancelled_msg())));
        assert!(!mark.exists(), "started after a cancel");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_never_ends_is_a_finder_that_did_not_answer() {
        let (_t, program) = stand_in("sleep 40\n");
        let watch = super::Watch::default();
        let limit = std::time::Duration::from_millis(50);
        let asked = super::ask_finder(&program, &["/t/a"], limit, &watch);
        assert_eq!(asked, Err(super::finder_error(b"(-1712)")));
    }

    #[test]
    fn a_bulk_call_that_would_only_wait_again_is_not_repeated() {
        let (_t, paths) = two_files();
        let w = super::Watch::default();
        let r = super::delete_with(
            &paths,
            &w,
            |all| {
                // the Finder did one before it gave up
                std::fs::remove_file(&all[0]).unwrap();
                Err(last("late"))
            },
            |_| panic!("asked again"),
        );
        assert_eq!(whys(&r), [None, Some("late")]);
    }

    #[test]
    fn after_a_cancel_nothing_more_is_started_and_each_path_is_looked_at() {
        let (_t, paths) = two_files();
        let w = super::Watch::default();
        let r = super::delete_with(
            &paths,
            &w,
            |all| {
                w.cancel();
                std::fs::remove_file(&all[1]).unwrap();
                Err(failed("killed"))
            },
            |_| panic!("started after a cancel"),
        );
        assert_eq!(whys(&r), [Some(super::finder_cancelled_msg()), None]);
        // one item alone, gone by the time it was stopped
        let w = super::Watch::default();
        let r = super::delete_with(
            &paths[..1],
            &w,
            |_| panic!("no bulk"),
            |p| {
                w.cancel();
                std::fs::remove_file(p).unwrap();
                Err(last("late"))
            },
        );
        assert_eq!(whys(&r), [None]);
    }

    #[test]
    fn a_cancel_or_a_last_error_between_single_calls_stops_the_rest() {
        for cancel in [true, false] {
            let (_t, paths) = two_files();
            let w = super::Watch::default();
            let calls = std::cell::Cell::new(0);
            let r = super::delete_with(
                &paths,
                &w,
                |_| Err(failed("bulk")),
                |_| {
                    calls.set(calls.get() + 1);
                    if cancel {
                        w.cancel();
                        Err(failed("one"))
                    } else {
                        Err(last("late"))
                    }
                },
            );
            assert_eq!(calls.get(), 1, "{cancel}");
            // the one that failed says why, the other was not started
            let want = if cancel {
                ["one", super::finder_cancelled_msg()]
            } else {
                ["late", "late"]
            };
            assert_eq!(whys(&r), want.map(Some));
        }
    }

    #[test]
    fn the_system_part_does_not_start_after_a_cancel() {
        let w = super::Watch::default();
        let r = super::both_ways(
            &w,
            || {
                w.cancel();
                Ok(())
            },
            || panic!("started after a cancel"),
        );
        assert_eq!(r, Err(last(super::finder_cancelled_msg())));
        // an error of its own is still the reason
        let r = super::both_ways(
            &w,
            || Err(failed("not allowed")),
            || panic!("started after a cancel"),
        );
        assert_eq!(r, Err(failed("not allowed")));
        // cancelled in the Finder's own box
        let r = super::both_ways(
            &super::Watch::default(),
            || Err(super::finder_error(b"User canceled. (-128)")),
            || panic!("started after a cancel in the Finder"),
        );
        assert_eq!(r, Err(last(super::finder_cancelled_msg())));
    }

    #[test]
    fn a_finder_that_fails_does_not_keep_the_system_part_from_its_items() {
        for finder in [last("no answer"), failed("not allowed")] {
            for system in [Ok(()), Err(failed("system"))] {
                let ran = std::cell::Cell::new(false);
                let r = super::both_ways(
                    &super::Watch::default(),
                    || Err(finder.clone()),
                    || {
                        ran.set(true);
                        system.clone()
                    },
                );
                assert!(ran.get(), "{finder:?}");
                assert_eq!(r, Err(finder.clone()), "the Finder's error is told");
            }
        }
        let w = super::Watch::default();
        let r = super::both_ways(&w, || Ok(()), || Err(failed("system")));
        assert_eq!(r, Err(failed("system")));
    }
}
