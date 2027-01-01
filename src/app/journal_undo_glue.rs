//! `u` in the journal (HDIR-569): the preview, the undo and what it leaves
//! behind, and the line Ctrl+Z adds. The rules are in `journal_undo`. A record
//! of a server uses the connection of a panel on it, in the workers only.

use std::collections::HashSet;

use super::*;
use crate::i18n::t;
use crate::journal::{self, Entry, Op, UndoItem, UndoLine};
use crate::journal_undo::{self, Cannot, Disk, Plan, Ran, Told, Why};
use crate::journal_view::Change;

/// What the answer to the preview is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    id: String,
    /// The items the preview showed to go.
    go: HashSet<usize>,
    /// Nothing can be restored here: open the system's trash.
    finder: bool,
    /// What the preview found and said.
    told: Told,
    /// The server of the record, and what the undo takes from there.
    server: Option<(String, Vec<PathBuf>)>,
}

/// The disk of a preview: its counts end when `.0` is set.
struct Stoppable<'a>(&'a AtomicBool);

impl Disk for Stoppable<'_> {
    fn look(&self, path: &Path) -> std::io::Result<Option<journal_undo::Found>> {
        journal_undo::RealDisk.look(path)
    }

    fn folder(&self, path: &Path) -> std::io::Result<Option<bool>> {
        journal_undo::RealDisk.folder(path)
    }

    fn may_give(&self, was: u32, now: u32) -> bool {
        journal_undo::RealDisk.may_give(was, now)
    }

    fn empty(&self, path: &Path, found: &journal_undo::Found) -> std::io::Result<bool> {
        journal_undo::RealDisk.empty(path, found)
    }

    fn count(&self, path: &Path, stop: &dyn Fn() -> bool) -> std::io::Result<(u64, u64)> {
        let stopped = || stop() || self.0.load(Ordering::Relaxed);
        journal_undo::RealDisk.count(path, &stopped)
    }
}

/// What the preview's worker read.
pub(super) type Preview = Result<(Entry, Plan), String>;

/// What the undo's worker did.
pub(super) struct Done {
    /// The items the preview showed.
    pub(super) asked: usize,
    pub(super) ran: Ran,
}

pub(super) fn undoing() -> &'static str {
    t("되돌리는 중…", "Undoing…")
}

/// Why `u` does nothing, for a record that is gone.
fn no_record() -> String {
    t("기록이 없음", "The record is gone").into()
}

/// The record `id` and those made after it. Blocking.
fn read(config_dir: &Path, keep_days: u32, id: &str) -> Result<(Entry, Vec<Entry>), String> {
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    let report = journal::read_report(config_dir, keep_days, now);
    if let Some(why) = report.problem {
        return Err(why);
    }
    let mut entries = report.entries;
    let at = entries
        .iter()
        .position(|e| e.id == id)
        .ok_or_else(no_record)?;
    let entry = entries.swap_remove(at);
    // (the newest first: what stands before it was made after)
    entries.truncate(at);
    Ok((entry, entries))
}

fn write_line(config_dir: &Path, keep_days: u32, line: &UndoLine) {
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    // silent, as the records are
    let _ = journal::append_undo(config_dir, line, keep_days, now);
}

/// What Ctrl+Z writes when it is done.
pub(super) struct Mark {
    config_dir: PathBuf,
    keep_days: u32,
    id: String,
    /// `(now, before)` of the pairs a move or a rename was to take back.
    expected: usize,
    /// The new folder or file, which leaves nothing in the result to tell.
    made: Option<PathBuf>,
    /// Folders a merge removed, made again.
    dirs: Vec<PathBuf>,
    /// A restore from the trash.
    restores: bool,
    /// Something of the record was given up before.
    short: bool,
}

impl Mark {
    /// Did this undo give up pairs of a move that it keeps none of?
    pub(super) fn gave_up(&self, done: &UndoApplied) -> bool {
        match &done.retry {
            Some(UndoOp::Move { pairs, .. }) => done.back.len() + pairs.len() < self.expected,
            _ => false,
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// Add the line for what `done` says came back; none when nothing did.
    /// Blocking.
    pub(super) fn write(&self, done: &UndoApplied) {
        let ok = done.message.is_ok() && done.retry.is_none();
        let mut back: Vec<PathBuf> = done
            .back
            .iter()
            .chain(&done.moved)
            .map(|(_, was)| was.clone())
            .collect();
        // (a restore from the trash says so; a move also lists there the
        // folders it made on the way)
        if self.restores {
            back.extend(done.anew.iter().cloned());
        }
        if ok {
            back.extend(self.made.iter().chain(&self.dirs).cloned());
        }
        back.sort();
        back.dedup();
        if back.is_empty() {
            return;
        }
        let all = ok && !self.short && back.len() >= self.expected;
        let items = back
            .iter()
            .map(|p| UndoItem {
                path: journal::Stored::of(p),
                result: journal::OK.to_string(),
                reason: None,
                at: None,
            })
            .collect();
        let line = UndoLine::new(&self.id, items, all);
        write_line(&self.config_dir, self.keep_days, &line);
    }
}

impl App {
    /// What Ctrl+Z is to write after reversing `op`, recorded as `id`.
    pub(super) fn undo_mark(&self, id: Option<String>, op: &UndoOp) -> Option<Mark> {
        let id = id?;
        if self.start.settings {
            return None;
        }
        let short = self.undo.is_short(&id);
        let mut mark = Mark {
            short,
            config_dir: self.config_dir.clone()?,
            keep_days: self.settings.journal_keep_days,
            id,
            expected: op.takes_away().1.len(),
            made: None,
            dirs: Vec::new(),
            restores: matches!(op, UndoOp::Trash { .. }),
        };
        match op {
            UndoOp::Mkdir { path } | UndoOp::NewFile { path } => mark.made = Some(path.clone()),
            UndoOp::Move { removed_dirs, .. } => mark.dirs = removed_dirs.clone(),
            // (the message of a rename that worked has no pair)
            UndoOp::Rename { from, .. } => mark.made = Some(from.clone()),
            UndoOp::Trash { items } => mark.expected = items.len(),
            UndoOp::RemoteMkdir { path, .. } | UndoOp::RemoteNewFile { path, .. } => {
                mark.made = Some(path.clone());
            }
            UndoOp::RemoteRename { from, .. } => mark.made = Some(from.clone()),
            // nothing comes back from a delete
            UndoOp::PermanentDelete { .. } => return None,
            UndoOp::BatchRename { .. } | UndoOp::BatchRenameIn { .. } => {}
        }
        Some(mark)
    }

    /// The connection of a panel that can undo on the server `host`.
    fn server_panel(&self, host: &str) -> Option<Arc<RemoteSession>> {
        self.sessions()
            .into_iter()
            .find(|s| journal_undo::server::usable(s, host))
    }

    /// The connections the panels have.
    fn sessions(&self) -> Vec<Arc<RemoteSession>> {
        let all = self.panels.iter().filter_map(|p| p.location.session());
        all.cloned().collect()
    }

    /// `u`: read what undoing the record `id` would do.
    pub(super) fn ask_undo_record(&mut self, id: String) {
        if self.busy() {
            self.status = Some(t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        let wait = self.journal_log.waiter(Duration::from_secs(2));
        let keep = self.settings.journal_keep_days;
        let store = Arc::clone(&self.trash);
        // (the host of the record is not known before it is read)
        let sessions = self.sessions();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::spawn(move || {
            wait();
            let preview = read(&dir, keep, &id).and_then(|(entry, later)| {
                if let Some(why) = journal_undo::cannot(&entry) {
                    return Err(why.text().to_string());
                }
                let plan = match journal_undo::server_host(&entry) {
                    None => {
                        let disk = Stoppable(&stopped);
                        journal_undo::plan_now(&entry, &later, &disk, &*store, None)
                    }
                    Some(host) => server_plan(&entry, &later, host, &sessions, &stopped)?,
                };
                Ok((entry, plan))
            });
            let _ = tx.send(preview);
        });
        self.journal_preview = Some((rx, stop));
        self.status = Some(t("되돌릴 것을 확인하는 중…", "Looking at what can be undone…").into());
    }

    /// Open the box once the preview is read; `true`: something changed.
    pub(super) fn tick_undo_preview(&mut self) -> bool {
        let Some((rx, stop)) = self.journal_preview.as_ref() else {
            return false;
        };
        // (the window was closed: nobody waits for it)
        if self.journal_win.is_none() {
            stop.store(true, Ordering::Relaxed);
            self.journal_preview = None;
            self.status = None;
            return true;
        }
        let preview = match rx.try_recv() {
            Ok(p) => p,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(t("읽기 중단", "Reading stopped").into()),
        };
        self.journal_preview = None;
        // (closed or left for the files meanwhile, or another question is
        // up: a box must not come up under the keys)
        if !self.journal_takes_keys() || self.dialog.is_some() {
            self.status = None;
            return true;
        }
        match preview {
            Err(why) => self.status = Some(why),
            Ok((entry, plan)) => self.show_undo_box(&entry, &plan),
        }
        true
    }

    fn show_undo_box(&mut self, entry: &Entry, plan: &Plan) {
        let go: HashSet<usize> = plan.go().map(|r| r.index).collect();
        let finder = go.is_empty() && plan.rows.iter().any(|r| r.skip == Some(Why::UseFinder));
        let ctrl_z = self.undo.of_id(&entry.id);
        let (mut message, mut list) = preview_lines(entry, plan, ctrl_z);
        // what goes to the trash is asked about in red
        let trashes = matches!(entry.op, Op::Copy | Op::Restore | Op::Mkdir | Op::NewFile);
        let red = !go.is_empty() && trashes;
        // (a new folder or file is one item: its lines stand in the question)
        if red && matches!(entry.op, Op::Mkdir | Op::NewFile) {
            message.append(&mut list);
        }
        let title = t("작업 되돌리기", "Undo an operation");
        let cancel = t("취소", "Cancel").to_string();
        let undo = t("되돌리기", "Undo");
        let dialog = if finder {
            let open = t("휴지통 열기", "Open the trash").to_string();
            Dialog::choice_with_default(title, message, vec![open, cancel], 1)
        } else if go.is_empty() {
            let close = t("닫기", "Close").to_string();
            Dialog::choice(title, message, vec![close])
        } else if red {
            Dialog::danger_choice(title, message, undo, &cancel)
        } else {
            Dialog::choice_with_default(title, message, vec![undo.to_string(), cancel], 1)
        };
        // (a list shows only in a box that fits its lines)
        let mut dialog = dialog.cut_lines(vec![0]).with_list(list);
        // (how many go to the trash, the third line, stays on a short screen)
        if red {
            dialog = dialog.keeping(2);
        }
        dialog.note_key(self.mono_ms());
        self.status = None;
        let ask = Ask {
            id: entry.id.clone(),
            go,
            finder,
            told: plan.told(),
            server: journal_undo::server_host(entry).map(|host| {
                let now = plan.go().map(|r| r.now.clone()).collect();
                (host.to_string(), now)
            }),
        };
        self.dialog = Some((dialog, PendingAction::JournalUndo(Box::new(ask))));
        self.guard_new_question(KeyCode::Char('u'));
        // an Enter typed behind `u` does not even cancel it
        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
    }

    /// The preview was answered with yes.
    pub(super) fn undo_record(&mut self, ask: Ask) {
        if self.busy() {
            self.status = Some(t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let store = Arc::clone(&self.trash);
        if ask.finder {
            self.task = Some(BgTask::spawn(BgKind::OpenOsTrash, move || {
                BgResult::OpenOsTrash(store.open_os_trash())
            }));
            return;
        }
        if ask.go.is_empty() {
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        let mut session = None;
        if let Some((host, paths)) = &ask.server {
            let Some(found) = self.server_panel(host) else {
                self.status = Some(journal_undo::server::needs_panel(host));
                return;
            };
            if let Some(why) = self.saving_in(&found, paths) {
                self.status = Some(why);
                return;
            }
            session = Some(found);
        }
        let wait = self.journal_log.waiter(Duration::from_secs(2));
        let keep = self.settings.journal_keep_days;
        let watch = Arc::new(crate::trash::Watch::default());
        let what = crate::tr!(
            "작업 저널 {}개 항목",
            "{} items of the journal",
            ask.go.len()
        );
        let row = self.beside_row(what);
        let waits = finder_glue::FinderWait::new(Arc::clone(&watch));
        self.journal_run = Some((row, waits));
        let asked = ask.go.len();
        let older = Arc::new(std::sync::Mutex::new(std::mem::take(&mut self.undo)));
        self.undo_older = Some(Arc::clone(&older));
        self.task = Some(BgTask::spawn(BgKind::JournalUndo, move || {
            wait();
            let mut read_entry = None;
            let mut ran = match read(&dir, keep, &ask.id) {
                Ok((entry, _)) => {
                    let ran = match journal_undo::cannot(&entry) {
                        Some(why) => failed(why),
                        None => match &session {
                            Some(s) => journal_undo::server::run(&entry, &ask.go, s, &watch),
                            None => journal_undo::run(&entry, &ask.go, &*store, &watch, ask.told),
                        },
                    };
                    read_entry = Some(entry);
                    ran
                }
                Err(e) => Ran {
                    errors: vec![e],
                    ..Ran::default()
                },
            };
            if let Some(mut entry) = read_entry
                && !(ran.done.is_empty() && ran.stuck.is_empty())
            {
                // (here, not on the UI thread: also when hdir is quitting)
                write_line(&dir, keep, &UndoLine::new(&ask.id, ran.items(), false));
                ran.done.iter().for_each(|p| entry.undone.add(p.clone()));
                if let Ok(mut older) = older.lock() {
                    keep_the_rest(&mut older, &entry, &mut ran);
                    older.made_anew(&ran.anew);
                }
            }
            BgResult::JournalUndo(Box::new(Done { asked, ran }))
        }));
        self.status = Some(undoing().into());
    }

    /// The undo of a record ended; `None`: its worker died.
    pub(super) fn record_undone(&mut self, done: Option<Done>) {
        self.disk_changed();
        self.older_undo_back();
        let row = self.journal_run.take();
        let Some(Done { asked, ran }) = done else {
            self.reload_both();
            let why = t("되돌리기가 갑자기 끝남", "The undo ended all of a sudden");
            self.status = Some(why.into());
            if let Some((row, _)) = row {
                self.record_beside(row, tasks::Kind::Undo, tasks::State::Failed, why);
            }
            return;
        };
        for p in &mut self.panels {
            for (from, to) in ran.back.iter().chain(&ran.moved) {
                p.list_renamed(from, to);
            }
        }
        self.follow_favorites([ran.back.as_slice(), ran.moved.as_slice()].concat());
        self.follow_removed(ran.host.as_deref(), &ran.gone);
        self.reload_both();
        self.load_journal(Change::None);
        let n = ran.done.len();
        let problems: Vec<String> = ran
            .skipped
            .iter()
            .map(|(name, why)| format!("{name}: {why}"))
            .chain(ran.errors.iter().cloned())
            .collect();
        let msg = match problems.first() {
            _ if ran.cancelled > 0 => {
                crate::tr!(
                    "취소함: 되돌림 {n}/{asked}",
                    "Cancelled: undone {n}/{asked}"
                )
            }
            // (neither done nor left as it was)
            Some(first) if ran.unknown > 0 => crate::tr!(
                "알 수 없음 (확인된 되돌림 {n}/{asked}): {first}",
                "Not known ({n}/{asked} known to be undone): {first}"
            ),
            None => crate::tr!("되돌림: {n}개", "Undone: {n}"),
            Some(first) if n == 0 && ran.stuck.is_empty() => crate::tr!(
                "되돌리지 못함 (0/{asked}): {first}",
                "Not undone (0/{asked}): {first}"
            ),
            Some(first) => crate::tr!(
                "일부만 되돌림 ({n}/{asked}): {first}",
                "Partly undone ({n}/{asked}): {first}"
            ),
        };
        let box_note = row.as_ref().map(|(_, wait)| wait.watch().box_note());
        let msg = crate::search_view::clean(&msg) + &box_note.unwrap_or_default();
        let state = match (problems.is_empty(), n) {
            _ if ran.cancelled > 0 => tasks::State::Cancelled,
            (true, _) => tasks::State::Done,
            (false, 0) if ran.stuck.is_empty() => tasks::State::Failed,
            (false, _) => tasks::State::Partial,
        };
        if let Some((row, _)) = row {
            self.record_beside(row, tasks::Kind::Undo, state, &msg);
        }
        if !problems.is_empty() && ran.stranded.is_empty() {
            self.tell_failure(Failure::new(
                t("되돌리기 실패", "Undo failed"),
                msg.clone(),
                problems,
            ));
        }
        self.status = Some(msg.clone());
        self.notice_stranded(&msg, &ran.stranded);
    }
}

/// What Ctrl+Z is left with after `ran` undid some or all of `entry`, which
/// counts that as back.
fn keep_the_rest(older: &mut UndoStack, entry: &Entry, ran: &mut Ran) {
    let id = &entry.id;
    if entry.back() == journal::Back::Yes {
        older.take_id(id);
        return;
    }
    older.forget_returned(id, &ran.done);
    if let Some(retry) = ran.retry.take() {
        older.replace_id(id, retry);
    } else if !ran.stuck.is_empty() {
        // (under another name: the journal knows it, the op does not)
        let was: Vec<PathBuf> = ran.stuck.iter().map(|(was, _)| was.clone()).collect();
        older.forget_returned(id, &was);
        older.mark_short(id);
    }
}

/// The plan of a record of the server `host`, over the connection of a panel
/// on it. None is needed where the record has nothing to look for. Blocking.
fn server_plan(
    entry: &Entry,
    later: &[Entry],
    host: &str,
    sessions: &[Arc<RemoteSession>],
    stop: &AtomicBool,
) -> Result<Plan, String> {
    use journal_undo::server;
    let disk = if server::wanted(entry).is_empty() {
        server::ServerDisk::default()
    } else {
        let s = (sessions.iter())
            .find(|s| server::usable(s, host))
            .ok_or_else(|| server::needs_panel(host))?;
        server::disk(entry, s, stop)?
    };
    if server::is_upload(entry) {
        // (the copies are on the server, what they were sent from is here)
        let here = journal_undo::RealDisk;
        return Ok(server::plan_upload(entry, later, &disk, &here, None));
    }
    let bin = journal_undo::Bin::NoView;
    Ok(journal_undo::plan(entry, later, &disk, &bin, None))
}

/// A record that can no longer be undone, found when the run began.
fn failed(why: Cannot) -> Ran {
    Ran {
        errors: vec![why.text().to_string()],
        ..Ran::default()
    }
}

/// The lines of the box, and those of its list.
/// `ctrl_z`: the op of the record that Ctrl+Z still has, and whether it is
/// the next one.
pub(super) fn preview_lines(
    entry: &Entry,
    plan: &Plan,
    ctrl_z: Option<(&UndoOp, bool)>,
) -> (Vec<String>, Vec<String>) {
    let go: Vec<_> = plan.go().collect();
    let (all, can) = (plan.rows.len() + plan.unnamed, go.len());
    let skipped = all - can;
    let gone = go.iter().filter(|r| r.source_gone).count();
    let host = journal_undo::server_host(entry);
    let mut title = format!(
        "{} {}",
        crate::fail_view::short_time(&entry.ts),
        crate::journal_view::op_word(entry.op)
    );
    if let Some(host) = host {
        title.push_str(" · ");
        title.push_str(&crate::compare_view::sanitize(host));
    }
    let mut message = vec![
        title,
        crate::tr!(
            "{all}개 중 {can}개 되돌릴 수 있음, {skipped}개 건너뜀",
            "{can} of {all} can be undone, {skipped} skipped"
        ),
    ];
    let trashed = matches!(entry.op, Op::Copy | Op::Restore | Op::Mkdir | Op::NewFile);
    if can > 0 {
        let mut what = match entry.op {
            Op::Trash => crate::tr!(
                "휴지통에서 복원할 것: {can}개",
                "To restore from the trash: {can}"
            ),
            Op::Chmod => crate::tr!(
                "권한을 되돌릴 것: {can}개",
                "To set the old permissions: {can}"
            ),
            Op::Chown => crate::tr!(
                "소유자를 되돌릴 것: {can}개",
                "To give the old owner: {can}"
            ),
            Op::Mkdir if host.is_some() => crate::tr!(
                "빈 폴더를 서버에서 지움 (휴지통 없음): {can}개",
                "Empty folders to remove on the server (no trash): {can}"
            ),
            Op::NewFile if host.is_some() => crate::tr!(
                "빈 파일을 서버에서 지움 (휴지통 없음): {can}개",
                "Empty files to remove on the server (no trash): {can}"
            ),
            // (of the copies, those of a server: a download's are here)
            Op::Copy if host.is_some() => crate::tr!(
                "서버에서 영구히 지움 (휴지통 없음): {can}개",
                "To remove from the server for good (no trash): {can}"
            ),
            Op::Copy | Op::Restore | Op::Mkdir | Op::NewFile => {
                crate::tr!("휴지통으로 보낼 것: {can}개", "To go to the trash: {can}")
            }
            Op::Rename | Op::BatchRename => {
                crate::tr!("이름을 되돌릴 것: {can}개", "To rename back: {can}")
            }
            _ => crate::tr!("옮길 것: {can}개", "To move: {can}"),
        };
        if !matches!(entry.op, Op::Mkdir | Op::NewFile | Op::Chmod | Op::Chown) {
            let bytes: u64 = go.iter().filter_map(|r| r.size).sum();
            let size = crate::ui::human_size(bytes);
            what.push_str(&crate::tr!(" · 파일 {size}", " · files {size}"));
            let folders = go.iter().filter(|r| r.size.is_none()).count();
            if folders > 0 {
                what.push_str(&crate::tr!(
                    " · 폴더 {folders}개(크기 안 셈)",
                    " · {folders} folders (not sized)"
                ));
            }
        }
        // (in the line that stays on a short screen)
        if gone > 0 {
            what.push_str(&crate::tr!(
                " · 원본 없음 {gone}개",
                " · {gone} without an original"
            ));
        }
        message.push(what);
    }
    if gone > 0 {
        message.push(crate::tr!(
            "원본이 이제 없음: {gone}개 (복사본이 마지막일 수 있음)",
            "The original is gone: {gone} (the copy may be the last one)"
        ));
    }
    // (a plugin that made a file is no server with originals)
    if entry.op == Op::Copy && can > 0 && entry.src.as_ref().is_some_and(|p| p.kind == "remote") {
        message.push(
            t(
                "서버의 원본이 남아 있는지는 확인하지 않음",
                "Whether the originals are still on the server was not looked at",
            )
            .into(),
        );
    }
    // (a version before may have replaced one without a word)
    let unsaid = entry.op == Op::Copy && can > 0 && !entry.knows_replaced;
    if unsaid || go.iter().any(|r| entry.items[r.index].overwritten) {
        message.push(
            t(
                "덮어써서 없어진 파일은 돌아오지 않음",
                "A file that was replaced does not come back",
            )
            .into(),
        );
    }
    let name = |n: &str| crate::compare_view::sanitize(&n.replace(['\r', '\n'], " "));
    // what only Ctrl+Z, which knows each file, can still do
    let by_ctrl_z = |row: &journal_undo::Row| {
        matches!(row.skip, Some(Why::Merged | Why::Partial | Why::NoIdentity))
            && ctrl_z.is_some_and(|(op, _)| op.puts_back(&row.was))
    };
    let only =
        plan.rows.iter().filter(|r| by_ctrl_z(r)).count() + ctrl_z.map_or(0, |_| plan.unnamed);
    if only > 0 {
        let mut line = crate::tr!(
            "Ctrl+Z로만 되돌릴 수 있음: {only}개",
            "Only Ctrl+Z can still undo: {only}"
        );
        if ctrl_z.is_some_and(|(_, next)| !next) {
            line.push_str(t(
                " (그 뒤의 작업을 먼저 되돌린 다음)",
                " (after the operations made later)",
            ));
        }
        message.push(line);
    }
    let mut make: Vec<&PathBuf> = go.iter().flat_map(|r| &r.make).collect();
    make.sort();
    make.dedup();
    if !make.is_empty() {
        let n = make.len();
        message.push(crate::tr!(
            "만들 폴더(기본 권한): {n}개",
            "Folders to make (default permissions): {n}"
        ));
    }
    // what goes to the trash is named, each one, and what gets an old value
    let mut list: Vec<String> = go
        .iter()
        .filter(|r| trashed || r.value.is_some())
        .map(|r| {
            let mut line = format!("- {}", name(&r.name));
            if let Some(value) = &r.value {
                line.push_str(&format!(": {}", name(value)));
            }
            if r.source_gone {
                line.push_str(" — ");
                line.push_str(&Why::SourceGone.text());
            }
            line
        })
        .collect();
    list.extend(make.iter().map(|p| {
        let path = name(&crate::platform::shown(p));
        crate::tr!("만들 폴더: {path}", "To make: {path}")
    }));
    for row in &plan.rows {
        if let Some(why) = &row.skip {
            let mut line = format!("{} — {}", name(&row.name), why.text());
            if by_ctrl_z(row) {
                line.push_str(t(" · Ctrl+Z로 가능", " · Ctrl+Z can"));
            }
            list.push(line);
        }
        if row.later {
            list.push(format!(
                "{} — {}",
                name(&row.name),
                t(
                    "이후 작업이 이 파일을 다시 옮겼습니다",
                    "a later operation moved this file again"
                )
            ));
        }
    }
    if plan.unnamed > 0 {
        let n = plan.unnamed;
        list.push(crate::tr!(
            "외 {n}개 — 기록에 이름이 없음",
            "and {n} more — not named in the record"
        ));
    }
    (message, list)
}
