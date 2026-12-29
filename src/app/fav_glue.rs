//! The favorites and their file: saving (on top of what another hdir wrote),
//! reading what it changed, and following renames and moves.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::*;
use crate::favsync::{Change, FavSync, Kept, Moves, Synced};
use crate::places::{Follow, Hotlist, Under};

/// Work for the one thread that reads and writes the favorites file.
pub(super) enum FavJob {
    Save {
        dir: PathBuf,
        change: Change,
        seq: u64,
    },
    /// Write what an earlier save could not, waiting `wait` for the lock.
    Retry {
        dir: PathBuf,
        seq: u64,
        wait: Duration,
    },
    /// Read the file if it changed.
    Check { dir: PathBuf, seq: u64 },
}

/// The lock wait of the last try before hdir ends, with `left` to wait in
/// all: room stays for the write itself.
fn retry_wait(left: Duration) -> Duration {
    left.saturating_sub(Duration::from_millis(100))
        .max(crate::favsync::LOCK_WAIT)
}

/// The list as the file has it after job `seq`.
pub(super) struct FavReply {
    seq: u64,
    list: Hotlist,
}

fn kept_note(kept: Kept) -> String {
    let name = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    match kept {
        Kept::Unreadable(to) => {
            let name = name(&to);
            crate::tr!(
                "즐겨찾기 파일을 읽지 못해 {name}으로 보관함",
                "favorites.toml could not be read; kept as {name}"
            )
        }
        Kept::Appeared(to) => {
            let name = name(&to);
            crate::tr!(
                "그 사이 생긴 즐겨찾기 파일을 {name}으로 보관함",
                "favorites.toml appeared meanwhile; kept as {name}"
            )
        }
    }
}

/// How many favorites a delete question names, and how wide each name is.
const WARNED_NAMES: usize = 3;
const WARNED_NAME_W: usize = 24;

/// The device `dir` is on; `None` when it cannot be looked at. A disk that
/// is taken out on Linux can leave the folder it was mounted on, which is then
/// of another device. Reads the disk: for worker threads.
fn device_of(dir: &Path) -> Option<u64> {
    let seen = std::fs::metadata(crate::platform::exact(dir)).ok()?;
    #[cfg(unix)]
    let device = std::os::unix::fs::MetadataExt::dev(&seen);
    #[cfg(not(unix))]
    let device = {
        let _ = seen;
        0
    };
    Some(device)
}

/// A favorites dialog holds the paths it was asked about: they follow too.
fn follow_asked(action: &mut PendingAction, follow: &Follow) {
    match action {
        PendingAction::FavoriteLabel { target, .. } => follow.entry(target),
        PendingAction::FavoriteAdd { path, .. } => follow.path(path),
        PendingAction::FavoritePairAdd { left, right, .. } => {
            follow.path(left);
            follow.path(right);
        }
        _ => {}
    }
}

impl App {
    /// The worker, started on first use; `None` when it cannot be.
    fn fav_worker(&mut self) -> Option<Sender<FavJob>> {
        if let Some(tx) = &self.fav_saver {
            return Some(tx.clone());
        }
        let (tx, rx) = mpsc::channel::<FavJob>();
        let report = self.spawn_tx.clone();
        let reply = self.fav_reply.clone();
        let pending = Arc::clone(&self.fav_pending);
        let absent = Arc::clone(&self.fav_absent);
        let unsaved = Arc::clone(&self.fav_unsaved);
        let locked_out = Arc::clone(&self.fav_locked_out);
        let started = std::thread::Builder::new()
            .name("hdir-favorites".into())
            .spawn(move || {
                let mut sync = FavSync::default();
                // one job at a time, the queued changes in one write
                while let Ok(job) = rx.recv() {
                    let (mut dir, change, mut seq, mut wait) = match job {
                        FavJob::Check { dir, seq } => {
                            if let Some(list) = sync.check(&dir, absent.load(Ordering::SeqCst)) {
                                let _ = reply.send(FavReply { seq, list });
                            }
                            continue;
                        }
                        FavJob::Save { dir, change, seq } => (dir, Some(change), seq, None),
                        FavJob::Retry { dir, seq, wait } => (dir, None, seq, Some(wait)),
                    };
                    // (a retry has no change of its own, and is waited for)
                    let mut taken = change.as_ref().map_or(1, |c| usize::from(c.edits()));
                    if let Some(change) = change {
                        sync.queue(change);
                    }
                    // a few tries: on Windows a reader (an antivirus, a
                    // viewer) can briefly block replacing the file
                    let mut last: Result<Option<Synced>, String> = Ok(None);
                    for attempt in 0..10 {
                        while let Ok(newer) = rx.try_recv() {
                            match newer {
                                FavJob::Save {
                                    dir: d,
                                    change,
                                    seq: s,
                                } => {
                                    taken += usize::from(change.edits());
                                    sync.queue(change);
                                    (dir, seq) = (d, s);
                                }
                                FavJob::Retry {
                                    dir: d,
                                    seq: s,
                                    wait: w,
                                } => {
                                    taken += 1;
                                    (dir, seq, wait) = (d, s, Some(w));
                                }
                                // the save reads the file anyway
                                FavJob::Check { seq: s, .. } => seq = s,
                            }
                        }
                        sync.wait_for_lock(wait);
                        last = sync.save(&dir, absent.load(Ordering::SeqCst), &mut |kept| {
                            let _ = report.send(kept_note(kept));
                        });
                        // only an IO error is worth another try; the lock
                        // has been waited for
                        if last.is_ok() || sync.locked_out() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20 << attempt.min(4)));
                    }
                    unsaved.store(last.is_err(), Ordering::SeqCst);
                    locked_out.store(last.is_err() && sync.locked_out(), Ordering::SeqCst);
                    match last {
                        Ok(None) => {}
                        Ok(Some(Synced { list, skipped })) => {
                            if skipped > 0 {
                                let _ = report.send(crate::tr!(
                                    "UTF-8이 아닌 경로 {skipped}개는 저장하지 않음",
                                    "{skipped} paths that are not UTF-8 were not saved"
                                ));
                            }
                            let _ = reply.send(FavReply { seq, list });
                        }
                        Err(e) => {
                            let _ = report.send(crate::tr!(
                                "즐겨찾기 저장 실패: {e}",
                                "Favorites not saved: {e}"
                            ));
                        }
                    }
                    pending.fetch_sub(taken, Ordering::SeqCst);
                }
            });
        match started {
            Ok(_) => {
                self.fav_saver = Some(tx.clone());
                Some(tx)
            }
            Err(e) => {
                self.status = Some(crate::tr!(
                    "즐겨찾기 저장 실패: {e}",
                    "Favorites not saved: {e}"
                ));
                None
            }
        }
    }

    /// Write what changed in the favorites off the UI thread; only a
    /// failure is reported.
    pub(super) fn save_favorites(&mut self) {
        if self.favorites_wait() {
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            self.status = Some(
                crate::i18n::t(
                    "설정 폴더를 알 수 없어 즐겨찾기를 저장하지 못함",
                    "Favorites not saved: config folder unknown",
                )
                .into(),
            );
            return;
        };
        let Some(tx) = self.fav_worker() else {
            return;
        };
        let change = Change {
            base: std::mem::replace(&mut self.fav_synced, self.favorites.clone()),
            mine: self.favorites.clone(),
            moves: std::mem::take(&mut self.fav_moves),
        };
        // the end of the run waits for our changes, not for a mere look
        let count = usize::from(change.edits());
        self.fav_seq += 1;
        let seq = self.fav_seq;
        self.fav_pending.fetch_add(count, Ordering::SeqCst);
        if tx.send(FavJob::Save { dir, change, seq }).is_err() {
            self.fav_pending.fetch_sub(count, Ordering::SeqCst);
        }
    }

    /// Have the changes that a save could not write tried once more, with
    /// `left` to wait for it. `false`: nothing was sent.
    pub(super) fn retry_favorites(&mut self, left: Duration) -> bool {
        let (Some(tx), Some(dir)) = (&self.fav_saver, &self.config_dir) else {
            return false;
        };
        let job = FavJob::Retry {
            dir: dir.clone(),
            seq: self.fav_seq,
            wait: retry_wait(left),
        };
        self.fav_pending.fetch_add(1, Ordering::SeqCst);
        let sent = tx.send(job).is_ok();
        if !sent {
            self.fav_pending.fetch_sub(1, Ordering::SeqCst);
        }
        sent
    }

    /// Folders were renamed or moved here: the favorites on them, and below
    /// them, follow. Only for what has happened, and only local paths.
    pub(super) fn follow_favorites(&mut self, moves: Moves) {
        if moves.is_empty() {
            return;
        }
        // the open dialog, or the one the quit question covers
        let follow = Follow::new(&moves);
        let parked = self.under_quit.as_mut().and_then(|u| u.dialog.as_mut());
        for (_, action) in self.dialog.iter_mut().chain(parked) {
            follow_asked(action, &follow);
        }
        let old = self.favorites.clone();
        let changed = self.favorites.retarget(&moves);
        if !changed && self.config_dir.is_none() {
            return;
        }
        self.fav_moves.push(moves);
        if changed {
            if self.dialog.is_none() {
                self.refresh_favorites_menu(&old);
            } else {
                // (the oldest one is what the list shows)
                self.fav_stale.get_or_insert(old);
            }
        }
        // (not read yet: the file follows when it comes)
        if !self.favorites_unread() || changed {
            self.save_favorites();
        }
    }

    /// The line a delete question gets when some of the local `targets` are
    /// favorites or hold some. Then the devices of the folders around the
    /// targets are noted too, for the look after the delete.
    pub(super) fn favorite_warning(&self, targets: &[PathBuf]) -> Option<String> {
        let within = self.favorites.entries_within(&Under::new(targets));
        let n = within.len();
        if n == 0 {
            return None;
        }
        self.note_devices(targets);
        let mut names: Vec<String> = within
            .iter()
            .take(WARNED_NAMES)
            .map(|(e, path)| {
                let folder = path.file_name().unwrap_or(path.as_os_str());
                let folder = folder.to_string_lossy();
                crate::dialog::middle(e.label().unwrap_or(&folder), WARNED_NAME_W)
            })
            .collect();
        if n > WARNED_NAMES {
            names.push("…".into());
        }
        let names = names.join(", ");
        Some(match n {
            1 => crate::tr!(
                "즐겨찾기 {n}개가 이 안에 있음: {names} — 지우면 즐겨찾기에서도 뺌",
                "{n} favorite is in it: {names} — it is removed from the favorites too"
            ),
            _ => crate::tr!(
                "즐겨찾기 {n}개가 이 안에 있음: {names} — 지우면 즐겨찾기에서도 뺌",
                "{n} favorites are in it: {names} — they are removed from the favorites too"
            ),
        })
    }

    /// Keep the device of each folder around `targets`, on a worker.
    fn note_devices(&self, targets: &[PathBuf]) {
        let around = targets.iter().filter_map(|t| t.parent());
        let around: Vec<PathBuf> = around.map(Path::to_path_buf).collect();
        let devices = Arc::clone(&self.fav_devices);
        std::thread::spawn(move || {
            for dir in around {
                if let Some(device) = device_of(&dir)
                    && let Ok(mut devices) = devices.lock()
                {
                    devices.insert(dir, device);
                }
            }
        });
    }

    /// What a question about a move to the trash says after the warning: the
    /// trash gives the folder back, not the favorites.
    pub(super) fn favorites_stay_out() -> String {
        crate::i18n::t(
            "휴지통에서 되살려도 즐겨찾기는 돌아오지 않음",
            "restoring from the trash does not bring them back",
        )
        .into()
    }

    /// The question before a move to the trash that takes favorites along:
    /// red, with Cancel highlighted and the wait of a permanent delete.
    pub(super) fn favorite_delete_dialog(title: &str, message: Vec<String>) -> Dialog {
        Dialog::danger_choice(
            title,
            message,
            crate::i18n::t("휴지통으로", "To trash"),
            crate::i18n::t("취소", "Cancel"),
        )
    }

    /// A delete of the local `targets` is over: have a worker look which
    /// favorites in them are gone. One counts as gone when it is not found
    /// while the folder around its target still is, on the device it was on
    /// when asked: a disk or share that went away takes nothing out.
    pub(super) fn look_for_gone_favorites(&mut self, targets: &[PathBuf]) {
        let under = Under::new(targets);
        let looks: Vec<(PathBuf, Vec<PathBuf>)> = self
            .favorites
            .paths_within(&under)
            .into_iter()
            .map(|path| {
                let over = under.over(&path);
                let around = over.iter().filter_map(|t| t.parent());
                let around = around.map(Path::to_path_buf).collect();
                (path, around)
            })
            .collect();
        if looks.is_empty() {
            return;
        }
        let devices = Arc::clone(&self.fav_devices);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let noted = devices.lock().map(|d| d.clone()).unwrap_or_default();
            let there = |dir: &PathBuf| {
                device_of(dir).is_some_and(|now| noted.get(dir).is_none_or(|was| *was == now))
            };
            let gone = |(path, around): &(PathBuf, Vec<PathBuf>)| {
                let seen = std::fs::symlink_metadata(crate::platform::exact(path));
                seen.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    && around.iter().any(there)
            };
            let gone = looks.into_iter().filter(|l| gone(l));
            let _ = tx.send(gone.map(|(path, _)| path).collect());
        });
        self.fav_gone.push(rx);
    }

    /// Take in what those workers found.
    fn tick_gone_favorites(&mut self) -> bool {
        let mut changed = false;
        for rx in std::mem::take(&mut self.fav_gone) {
            match rx.try_recv() {
                Ok(gone) => changed |= self.forget_favorites(&gone),
                Err(TryRecvError::Empty) => self.fav_gone.push(rx),
                Err(TryRecvError::Disconnected) => {}
            }
        }
        changed
    }

    /// Take out the favorites on the folders `gone`, and save.
    fn forget_favorites(&mut self, gone: &[PathBuf]) -> bool {
        let old = self.favorites.clone();
        if !self.favorites.remove_paths(gone) {
            return false;
        }
        if self.dialog.is_none() {
            self.refresh_favorites_menu(&old);
        } else {
            self.fav_stale.get_or_insert(old);
        }
        self.refresh_tree_places();
        self.save_favorites();
        true
    }

    /// Another hdir may have changed the file: have it looked at.
    pub(super) fn check_favorites(&mut self) {
        if self.favorites_unread() {
            // made once the first read is in
            self.fav_check_wanted = true;
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        if let Some(tx) = self.fav_worker() {
            let seq = self.fav_seq;
            let _ = tx.send(FavJob::Check { dir, seq });
        }
    }

    /// Take in the list the worker read. Not under a window that names its
    /// entries, except the list itself, which is drawn again.
    pub(super) fn tick_favorites(&mut self) -> bool {
        // a list that was left as it was under a dialog
        let mut redrawn = self.tick_gone_favorites();
        if self.dialog.is_none()
            && let Some(old) = self.fav_stale.take()
        {
            self.refresh_favorites_menu(&old);
            redrawn = true;
        }
        while let Ok(reply) = self.fav_replies.try_recv() {
            self.fav_incoming = Some(reply);
        }
        let listed = self.dialog.is_none()
            && matches!(
                self.menu.as_ref().map(|m| &m.kind),
                Some(MenuKind::Favorites)
            );
        if !(listed || self.calm()) {
            return redrawn;
        }
        // (an answer from before our latest change is out of date)
        let Some(reply) = self.fav_incoming.take().filter(|r| r.seq == self.fav_seq) else {
            return redrawn;
        };
        self.fav_synced = reply.list.clone();
        if reply.list == self.favorites {
            return redrawn;
        }
        let old = std::mem::replace(&mut self.favorites, reply.list);
        self.refresh_favorites_menu(&old);
        true
    }

    /// The open favorites list, redrawn with the cursor on the same entry.
    fn refresh_favorites_menu(&mut self, old: &Hotlist) {
        let Some(open) = &self.menu else {
            return;
        };
        if !matches!(open.kind, MenuKind::Favorites) {
            return;
        }
        let cursor = open.menu.cursor;
        let row = cursor
            .checked_sub(1)
            .and_then(|i| old.entries().get(i))
            .and_then(|e| self.favorites.position_of(e))
            .map_or(cursor.min(self.favorites.len()), |i| i + 1);
        let status = self.status.take();
        self.open_favorites(row);
        self.status = status;
    }

    /// Whether a favorites save is still in flight.
    pub fn favorites_saving(&self) -> bool {
        self.fav_pending.load(Ordering::SeqCst) > 0
    }

    /// Whether the last favorites save that ended had failed.
    pub fn favorites_unsaved(&self) -> bool {
        self.fav_unsaved.load(Ordering::SeqCst)
    }

    /// Wait (at most `max`) for favorites saves still in flight, before
    /// the program ends, and try what failed once more, waiting longer for
    /// another hdir's lock. `false` when that did not finish or failed too.
    pub fn flush_favorites(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::favorites_held) {
            return false;
        }
        // a delete that has only just ended
        for rx in std::mem::take(&mut self.fav_gone) {
            if let Ok(gone) = rx.recv_timeout(max.saturating_sub(start.elapsed())) {
                self.forget_favorites(&gone);
            }
        }
        loop {
            while self.fav_pending.load(Ordering::SeqCst) > 0 {
                if start.elapsed() >= max {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !self.fav_unsaved.load(Ordering::SeqCst) {
                return true;
            }
            // only a lock that was not had is worth waiting for again: an IO
            // error (a full disk, a read-only folder) has had its tries
            let left = max.saturating_sub(start.elapsed());
            if self.fav_retried
                || !self.fav_locked_out.load(Ordering::SeqCst)
                || left.is_zero()
                || !self.retry_favorites(left)
            {
                return false;
            }
            self.fav_retried = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_try_waits_for_the_lock_as_long_as_the_end_has_left() {
        let ms = Duration::from_millis;
        assert_eq!(retry_wait(ms(2000)), ms(1900));
        assert_eq!(retry_wait(ms(300)), crate::favsync::LOCK_WAIT);
        assert_eq!(retry_wait(Duration::ZERO), crate::favsync::LOCK_WAIT);
    }
}
