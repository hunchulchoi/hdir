//! HDIR-337: while work that quitting would cut short is under way, quitting
//! and updating are refused, and a window names what is left.

use super::*;
use crate::job_window;
use std::collections::HashMap;

/// A job asked to stop that has not by then no longer blocks quitting: it is
/// asked about instead, as a dead server would keep hdir open for good.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// What tells one piece of work from another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum BlockId {
    /// A job of the queue, running or waiting.
    Queue(JobId),
    /// A file job the queue does not list.
    Job,
    Task,
    Pack(JobId),
    Perm(JobId),
    NewCopy(JobId),
    Server,
    /// A git that changes a repository (HDIR-329).
    Git,
    Upload(PathBuf),
    WikiWrite(u64),
    Cron,
    Env,
    /// A program in the panel shell.
    Shell,
    /// Work in the window's box (see `box_glue`).
    Box,
    /// An action of a plugin that changes something.
    Plugin,
    /// A deploy recipe.
    Recipe,
}

/// One piece of work that quitting would cut short.
pub(super) struct Blocker {
    id: BlockId,
    name: String,
    waiting: bool,
    cancellable: bool,
    cancelling: bool,
    asking: bool,
    /// The job list has it too.
    listed: bool,
}

/// What was refused.
#[derive(Debug, Clone, Copy)]
enum Refused {
    Quit {
        cd: Leaving,
        ctx: Context,
        /// "Cancel all and quit" was answered yes.
        cancel_all: bool,
    },
    Update,
    Packages,
}

#[derive(Default)]
pub(super) struct State {
    refused: Option<Refused>,
    /// When each job was first seen to have been asked to stop.
    stops: HashMap<BlockId, Instant>,
    /// The rows last looked at, to tell when to redraw.
    rows: Vec<String>,
    /// The cancel keys do nothing until then: they were typed before the
    /// window was there, or are held since.
    guard: Option<Instant>,
    /// "End by force" was chosen.
    forced: bool,
    /// The red question came out of "cancel all and quit": work that appears
    /// under it is asked about, not just refused (HDIR-352).
    after_cancel_all: bool,
}

impl State {
    pub(super) fn is_open(&self) -> bool {
        self.refused.is_some()
    }

    pub(super) fn close(&mut self) {
        self.refused = None;
        self.after_cancel_all = false;
    }

    /// "Cancel all and quit" waits for its jobs.
    pub(super) fn cancelling_all(&self) -> bool {
        matches!(
            self.refused,
            Some(Refused::Quit {
                cancel_all: true,
                ..
            })
        )
    }

    pub(super) fn forget_cancel_all(&mut self) {
        self.after_cancel_all = false;
    }

    pub(super) fn force(&mut self) {
        self.forced = true;
    }

    pub(super) fn forced(&self) -> bool {
        self.forced
    }
}

fn task_name(kind: &BgKind) -> &'static str {
    use crate::i18n::t;
    match kind {
        BgKind::Trash => t("휴지통으로 보내기", "Move to trash"),
        BgKind::Undo | BgKind::JournalUndo => t("되돌리기", "Undo"),
        BgKind::Mkdir { .. } | BgKind::RemoteMkdir { .. } => t("새 폴더 만들기", "New folder"),
        BgKind::NewFile { .. } => t("새 파일 만들기", "New file"),
        BgKind::Rename { .. } | BgKind::RemoteRename { .. } => t("이름 바꾸기", "Rename"),
        BgKind::MultiRename { .. } | BgKind::MultiRenameIn { .. } => {
            t("이름 일괄 변경", "Batch rename")
        }
        BgKind::RemoteDelete { .. } => t("원격 삭제", "Delete on the server"),
        BgKind::ThemeSave { .. } => t("설정 저장", "Saving the settings"),
        BgKind::ThemeImport { .. } => t("테마 가져오기", "Importing theme"),
        BgKind::TrashRestore { .. } => t("휴지통 복원", "Restore from trash"),
        BgKind::TrashPurge { .. } => t("휴지통 비우기", "Emptying the trash"),
        _ => t("백그라운드 작업", "Background task"),
    }
}

impl Blocker {
    pub(super) fn is_shell(&self) -> bool {
        self.id == BlockId::Shell
    }
}

impl App {
    /// The names of what is in the way of quitting.
    #[cfg(test)]
    pub(super) fn blocker_names(&self) -> Vec<String> {
        self.blockers().into_iter().map(|b| b.name).collect()
    }

    /// What holds `refused` up: an update or a change of packages leaves the
    /// panel shell alone.
    fn holding(&self, refused: Refused) -> Vec<Blocker> {
        let mut left = self.blockers();
        if !matches!(refused, Refused::Quit { .. }) {
            left.retain(|b| !b.is_shell());
        }
        left
    }

    /// Work that quitting would cut short: queued or running jobs, a
    /// background task that changes something, a running delete, an archive
    /// being made, a permission or owner change, an upload, a write of the
    /// ssh config or the crontab. A listing, a reload or a checksum is not.
    pub(super) fn blockers(&self) -> Vec<Blocker> {
        use tasks::State as Is;
        let t = crate::i18n::t;
        let row = |id: BlockId, name: String| Blocker {
            listed: matches!(
                id,
                BlockId::Queue(_) | BlockId::Pack(_) | BlockId::Perm(_) | BlockId::NewCopy(_)
            ),
            id,
            name,
            waiting: false,
            cancellable: false,
            cancelling: false,
            asking: false,
        };
        let mut out = Vec::new();
        let (mut job_listed, mut task_listed) = (false, false);
        for j in self.queue.rows() {
            if !matches!(j.state, Is::Running | Is::Waiting) {
                continue;
            }
            let (id, label) = (j.id, j.meta.kind.label());
            let mut name = format!("#{id} {label} {}", ui::tail_width(&j.meta.from, 24));
            if !j.meta.to.is_empty() {
                name.push_str(&format!(" → {}", ui::tail_width(&j.meta.to, 30)));
            }
            let mut b = row(BlockId::Queue(id), name);
            b.waiting = j.state == Is::Waiting;
            b.cancellable = b.waiting;
            if let Some(job) = self.job.as_ref().filter(|job| job.id == id) {
                job_listed = true;
                b.cancellable = true;
                b.cancelling = job.cancelling;
                b.asking = self.waits_for_answer(id);
            }
            // a cleanup's move to the trash looks between its items
            if let Some(d) = self.cleanup_delete.as_ref().filter(|d| d.id() == id) {
                b.cancellable = true;
                b.cancelling = d.cancelling();
            }
            if let Some(cancelling) = self.finder_blocker(id) {
                b.cancellable = true;
                b.cancelling = cancelling;
            }
            task_listed |= self.task_job == Some(id) && self.task.is_some();
            out.push(b);
        }
        if let Some(job) = self.job.as_ref().filter(|_| !job_listed) {
            let mut b = row(BlockId::Job, t("파일 작업", "File job").into());
            b.cancellable = true;
            b.cancelling = job.cancelling;
            out.push(b);
        }
        if let Some(task) = self.task.as_ref().filter(|task| {
            !task_listed && (self.task_job.is_some() || task.kind.changes_something())
        }) {
            let mut b = row(BlockId::Task, task_name(&task.kind).into());
            if let BgKind::RemoteDelete { stop, .. } = &task.kind {
                b.cancellable = true;
                b.cancelling = stop.load(Ordering::Relaxed);
            }
            out.push(b);
        }
        let beside = [
            (self.pack.as_ref()).map(|j| {
                (
                    BlockId::Pack(j.row.id),
                    &j.row,
                    &j.cancel,
                    tasks::Kind::Archive,
                )
            }),
            (self.perm.as_ref()).map(|j| {
                (
                    BlockId::Perm(j.row.id),
                    &j.row,
                    &j.cancel,
                    tasks::Kind::Perm,
                )
            }),
            (self.new_copy.as_ref()).map(|j| {
                (
                    BlockId::NewCopy(j.row.id),
                    &j.row,
                    &j.reins.cancel,
                    tasks::Kind::Update,
                )
            }),
        ];
        for (id, job, cancel, kind) in beside.into_iter().flatten() {
            let mut b = row(id, format!("{} {}", kind.label(), job.what));
            b.cancellable = true;
            b.cancelling = cancel.load(Ordering::Relaxed);
            out.push(b);
        }
        if let Some(stopping) = self.git_write.stopping() {
            let name = match self.git_write.clones() {
                Some(name) => format!("git clone ({})", crate::compare_view::sanitize(name)),
                None => t("git 저장소 바꾸기", "git changing the repository").into(),
            };
            let mut b = row(BlockId::Git, name);
            b.cancellable = true;
            b.cancelling = stopping;
            out.push(b);
        }
        if self.server_ui.saving() {
            let name = t("ssh 설정 저장", "Saving the ssh config");
            out.push(row(BlockId::Server, name.into()));
        }
        for u in &self.uploads {
            let name = crate::tr!("원격 업로드 {}", "Upload {}", u.name);
            out.push(row(BlockId::Upload(u.local.clone()), name));
        }
        for op in &self.wiki.writes {
            let folder = crate::search_view::clean(&op.folder.display().to_string());
            let name = match op.kind {
                wiki_write_glue::WikiWriteKind::Save { .. } => {
                    crate::tr!("위키 저장 {folder}", "Saving wiki {folder}")
                }
                wiki_write_glue::WikiWriteKind::Delete => {
                    crate::tr!("위키 삭제 {folder}", "Deleting wiki {folder}")
                }
            };
            out.push(row(BlockId::WikiWrite(op.id), name));
        }
        if let Some((what, stopping)) = self.plugin_blocker() {
            let name = t("플러그인 동작", "A plugin's action");
            let mut b = row(BlockId::Plugin, format!("{name} ({what})"));
            b.cancellable = true;
            b.cancelling = stopping;
            out.push(b);
        }
        if let Some((what, stopping, asking)) = self.recipe_blocker() {
            let name = t("배포 레시피", "A deploy recipe");
            let mut b = row(BlockId::Recipe, format!("{name} ({what})"));
            b.cancellable = true;
            b.cancelling = stopping;
            b.asking = asking;
            out.push(b);
        }
        if let Some(title) = self.boxed_program() {
            let name = t("실행 중인 프로그램", "A running program");
            out.push(row(BlockId::Box, format!("{name} ({title})")));
        }
        let shells = self.busy_shells();
        if !shells.is_empty() {
            let name = t("패널 셸에서 도는 프로그램", "A program in the panel shell");
            let mut name = name.to_string();
            if shells.iter().any(|s| !s.is_empty()) {
                let here = t("이 컴퓨터", "this computer");
                let at = shells.iter().map(|s| if s.is_empty() { here } else { s });
                name = format!("{name} ({})", at.collect::<Vec<_>>().join(", "));
            }
            if let Some(names) = self.shells_background() {
                name += &crate::tr!(" · 백그라운드: {names}", " · in the background: {names}");
            }
            let mut b = row(BlockId::Shell, name);
            b.cancellable = true;
            out.push(b);
        }
        if self.cron_writing() {
            let name = t("crontab 쓰기", "Writing the crontab");
            out.push(row(BlockId::Cron, name.into()));
        }
        if self.env_writing() {
            let name = t(".env 저장", "Saving .env");
            out.push(row(BlockId::Env, name.into()));
        }
        out
    }

    /// Has all that is left been asked to stop, and not done so in time?
    fn gave_up(&self, left: &[Blocker]) -> bool {
        let now = (self.mono)();
        !left.is_empty()
            && left.iter().all(|b| {
                (self.quit_block.stops.get(&b.id))
                    .is_some_and(|at| now.saturating_duration_since(*at) >= STOP_LIMIT)
            })
    }

    /// May quitting not even be asked about now?
    pub(super) fn quit_refused(&self) -> bool {
        let left = self.blockers();
        !left.is_empty() && !self.gave_up(&left)
    }

    /// Quit, unless a job has started since the question was put.
    pub(super) fn quit_unless_refused(&mut self, cd: Leaving, ctx: Context) {
        if self.quit_refused() {
            self.refuse_quit_again(cd, ctx);
        } else {
            self.quit(cd);
        }
    }

    /// Something new blocks a quit that was already asked about. After
    /// "cancel all" the person still wants to leave, but did not agree to
    /// cancel what came since: the refusal window, and the question again.
    fn refuse_quit_again(&mut self, cd: Leaving, ctx: Context) {
        let again = std::mem::take(&mut self.quit_block.after_cancel_all);
        self.refuse_quit(cd, ctx);
        // (a job's own question, if it just opened, stays: after it, only
        // the refusal window, and the wish is not kept for later)
        if again && self.dialog.is_none() {
            let news = crate::i18n::t(
                "그사이 새 작업이 생겼습니다.",
                "New work has appeared since.",
            );
            self.put_cancel_all_question(cd, ctx, Some(news));
            // it was not asked for: no key on its way answers it
            if !self.ask_guard.is_zero() {
                self.quit_guard = Some((self.mono)() + self.ask_guard);
            }
        }
    }

    pub(super) fn refuse_quit(&mut self, cd: Leaving, ctx: Context) {
        let cancel_all = matches!(
            self.quit_block.refused,
            Some(Refused::Quit {
                cancel_all: true,
                ..
            })
        );
        self.quit_block.forced = false;
        if !self.quit_block.is_open() {
            self.guard_cancel_keys();
        }
        self.quit_block.refused = Some(Refused::Quit {
            cd,
            ctx,
            cancel_all,
        });
        self.show_blocking_question();
    }

    fn guard_cancel_keys(&mut self) {
        self.quit_block.guard = (!self.ask_guard.is_zero()).then(|| (self.mono)() + self.ask_guard);
    }

    /// Is one of these in the job list?
    fn any_listed(&self) -> bool {
        self.blockers().iter().any(|b| b.listed)
    }

    pub(super) fn refuse_update(&mut self) {
        self.refuse(Refused::Update);
    }

    pub(super) fn refuse_packages(&mut self) {
        self.refuse(Refused::Packages);
    }

    fn refuse(&mut self, what: Refused) {
        // a quit that waits for its jobs stays
        if !self.quit_block.is_open() {
            self.quit_block.refused = Some(what);
        }
        self.show_blocking_question();
    }

    /// A job that blocks because it asks something: its question, at once.
    fn show_blocking_question(&mut self) {
        let asks = self.blockers().iter().any(|b| b.asking && !b.cancelling);
        let Some(id) = self.job.as_ref().map(|j| j.id).filter(|_| asks) else {
            return;
        };
        if self.dialog.is_some() {
            return;
        }
        self.ask_wanted = Some(id);
        self.ask_put_aside = false;
        self.open_pending_conflict();
        // (nothing typed just before answers it)
        if self.dialog.is_some() && !self.ask_guard.is_zero() {
            self.ask_ignore_until = Some((self.mono)() + self.ask_guard);
        }
    }

    pub(super) fn ask_cancel_all(&mut self, cd: Leaving, ctx: Context) {
        if !self.blockers().is_empty() {
            self.put_cancel_all_question(cd, ctx, None);
        }
    }

    fn put_cancel_all_question(&mut self, cd: Leaving, ctx: Context, news: Option<&str>) {
        let t = crate::i18n::t;
        let question = if cd == Leaving::Restart {
            t(
                "모든 작업을 취소하고 hdir를 다시 시작할까요?",
                "Cancel every job and restart hdir?",
            )
        } else {
            t(
                "모든 작업을 취소하고 hdir를 끝낼까요?",
                "Cancel every job and quit hdir?",
            )
        };
        let mut lines = vec![
            question.to_string(),
            t(
                "이미 처리한 것은 되돌아가지 않습니다.",
                "What is already done is not undone.",
            )
            .into(),
        ];
        if let Some(news) = news {
            lines.insert(0, news.into());
        }
        let dialog = Dialog::danger_choice(
            t("모두 취소", "Cancel all"),
            lines,
            // (both fit a 40 column screen; the question says "and quit")
            t("모두 취소", "Cancel all"),
            t("계속하기", "Keep going"),
        )
        .reflow();
        self.dialog = Some((dialog, PendingAction::CancelAllQuit { cd, ctx }));
    }

    /// "Cancel all and quit?" is open.
    pub(super) fn cancel_all_asking(&self) -> bool {
        matches!(self.dialog, Some((_, PendingAction::CancelAllQuit { .. })))
    }

    /// Ask every job to stop; quit when they have.
    pub(super) fn cancel_all_and_quit(&mut self, cd: Leaving, ctx: Context) {
        // the waiting ones first: nothing of them may start
        self.cancel_waiting_jobs();
        if let Some(job) = self.job.as_mut() {
            job.handle.cancel();
            job.cancelling = true;
            self.pending_conflict = None;
            self.pending_large = None;
        }
        if let Some(pk) = &self.pack {
            pk.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(pm) = &self.perm {
            pm.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(new) = &self.new_copy {
            new.reins.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(d) = &self.cleanup_delete {
            d.cancel();
        }
        self.stop_remote_delete();
        self.stop_finder();
        self.stop_git_write();
        self.stop_plugin_action();
        self.end_recipe();
        self.end_busy_shells();
        let left = self.blockers();
        if left.is_empty() {
            return self.quit(cd);
        }
        // what cannot be cancelled gets the same time
        let now = (self.mono)();
        for b in left {
            self.quit_block.stops.entry(b.id).or_insert(now);
        }
        self.quit_block.refused = Some(Refused::Quit {
            cd,
            ctx,
            cancel_all: true,
        });
    }

    fn cancel_waiting_jobs(&mut self) {
        let waiting: Vec<JobId> = (self.queue.rows().iter())
            .filter(|j| j.state == tasks::State::Waiting)
            .map(|j| j.id)
            .collect();
        for id in waiting {
            self.cancel_job_by_id(id);
        }
    }

    /// The person closed the window: what it held back goes on.
    fn close_quit_block(&mut self) {
        self.quit_block.close();
        self.pump_queue();
    }

    /// Follow the jobs; true when the screen changed.
    pub(super) fn tick_quit_block(&mut self) -> bool {
        if !self.running {
            return false;
        }
        // one asked for earlier that only now reaches the line
        if self.quit_block.cancelling_all() {
            self.cancel_waiting_jobs();
            // one the Finder has only now left waiting too long
            self.stop_finder();
        }
        let left = self.blockers();
        let now = (self.mono)();
        self.quit_block
            .stops
            .retain(|id, _| left.iter().any(|b| b.id == *id));
        for b in left.iter().filter(|b| b.cancelling) {
            self.quit_block.stops.entry(b.id.clone()).or_insert(now);
        }
        // a job started under the quit question
        if let Some((_, PendingAction::Quit { cd, ctx })) = self.dialog
            && !left.is_empty()
            && !self.gave_up(&left)
        {
            self.dialog = None;
            self.quit_guard = None;
            self.refuse_quit_again(cd, ctx);
            return true;
        }
        let left = match self.quit_block.refused {
            Some(refused) => self.holding(refused),
            None => left,
        };
        let rows: Vec<String> = left.iter().map(blocker_line).collect();
        let changed = std::mem::replace(&mut self.quit_block.rows, rows) != self.quit_block.rows;
        let Some(refused) = self.quit_block.refused else {
            return false;
        };
        match refused {
            Refused::Quit {
                cd,
                cancel_all: true,
                ..
            } if left.is_empty() => {
                self.quit(cd);
                true
            }
            _ if left.is_empty() => {
                self.quit_block.close();
                let free = match refused {
                    Refused::Update => crate::i18n::t(
                        "작업이 끝남: 이제 업데이트할 수 있음",
                        "The jobs are over: you can update now",
                    ),
                    Refused::Packages => crate::i18n::t(
                        "작업이 끝남: 이제 패키지를 바꿀 수 있음",
                        "The jobs are over: you can change packages now",
                    ),
                    Refused::Quit {
                        cd: Leaving::Restart,
                        ..
                    } => crate::i18n::t(
                        "작업이 끝남: 이제 다시 시작할 수 있음",
                        "The jobs are over: you can restart now",
                    ),
                    Refused::Quit { .. } => crate::i18n::t(
                        "작업이 끝남: 이제 끝낼 수 있음",
                        "The jobs are over: you can quit now",
                    ),
                };
                self.status = Some(match self.status.take() {
                    Some(said) => format!("{said} · {free}"),
                    None => free.into(),
                });
                self.uncover_input(KeyCode::Null);
                true
            }
            Refused::Quit {
                cd,
                ctx,
                cancel_all: true,
            } if self.dialog.is_none() && self.gave_up(&left) => {
                self.quit_block.close();
                self.quit_block.after_cancel_all = true;
                self.dialog = Some(self.quit_dialog(cd, ctx));
                // a key on its way is no answer
                if !self.ask_guard.is_zero() {
                    self.quit_guard = Some(now + self.ask_guard);
                }
                true
            }
            _ => changed,
        }
    }

    pub(super) fn quit_block_key(&mut self, key: KeyEvent) {
        let Some(refused) = self.quit_block.refused else {
            return;
        };
        if matches!(key.code, KeyCode::Modifier(_)) || self.ask_repeat {
            return;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let ctx = match refused {
            Refused::Quit { ctx, .. } => ctx,
            Refused::Update | Refused::Packages => self.close_context(),
        };
        // (an empty list is not opened)
        if self.settings.keymap.lookup(Context::Panel, &key) == Some(Action::JobList) {
            if self.any_listed() {
                self.close_quit_block();
                self.open_job_list();
            }
            return;
        }
        if let Some(how) = self.settings.keymap.lookup(ctx, &key).and_then(Leaving::of) {
            if key.kind == KeyEventKind::Press {
                self.quit_or_ask(how, ctx);
            }
            return;
        }
        // the window's letters, typed with the Korean input source on
        let code = match key.code {
            KeyCode::Char(c) if plain => KeyCode::Char(jobwin_glue::window_letter(c).unwrap_or(c)),
            code => code,
        };
        match code {
            KeyCode::Esc => {
                self.close_quit_block();
                self.guard_esc();
            }
            KeyCode::Char(';') if plain && self.holding(refused).iter().any(Blocker::is_shell) => {
                self.close_quit_block();
                self.focus_busy_shell();
            }
            KeyCode::Char('w') if plain && self.any_listed() => {
                self.close_quit_block();
                self.open_job_list();
            }
            // either case (the Hangul layout has no capital): nothing else
            // here uses the letter
            KeyCode::Char('x' | 'X') if plain && key.kind == KeyEventKind::Press => {
                let now = (self.mono)();
                if self.quit_block.guard.is_some_and(|until| now < until) {
                    self.guard_cancel_keys();
                } else if let Refused::Quit { cd, ctx, .. } = refused {
                    self.ask_cancel_all(cd, ctx);
                }
            }
            _ => {}
        }
    }

    /// The window of a refused quit or update; false when there is none.
    pub(super) fn draw_quit_block(&self, frame: &mut Frame) -> bool {
        let Some(refused) = self.quit_block.refused else {
            return false;
        };
        let t = crate::i18n::t;
        let (title, mut head, mut keys) = match refused {
            Refused::Quit {
                cd: Leaving::Restart,
                cancel_all,
                ..
            } => {
                let mut head = vec![t(
                    "작업이 끝나면 hdir를 다시 시작할 수 있습니다",
                    "hdir can restart after the jobs finish",
                )];
                if cancel_all {
                    head.push(t(
                        "취소하는 중: 멈추면 다시 시작합니다 (5초가 넘으면 다시 묻습니다)",
                        "Cancelling: restarts when they stop (asks again after 5 s)",
                    ));
                }
                let all = t("X 모두 취소하고 다시 시작", "X cancel all and restart");
                (t("다시 시작", "Restart"), head, vec![all])
            }
            Refused::Quit { cancel_all, .. } => {
                let mut head = vec![t(
                    "작업이 끝나면 hdir를 끝낼 수 있습니다",
                    "hdir can quit after the jobs finish",
                )];
                if cancel_all {
                    head.push(t(
                        "취소하는 중: 멈추면 끝냅니다 (5초가 넘으면 다시 묻습니다)",
                        "Cancelling: quits when they stop (asks again after 5 s)",
                    ));
                }
                let all = t("X 모두 취소하고 끝내기", "X cancel all and quit");
                (t("종료", "Quit"), head, vec![all])
            }
            Refused::Update => (
                t("업데이트", "Update hdir"),
                vec![t(
                    "작업이 끝나면 업데이트할 수 있습니다",
                    "hdir can update after the jobs finish",
                )],
                Vec::new(),
            ),
            Refused::Packages => (
                t("패키지", "Packages"),
                vec![t(
                    "작업이 끝나면 패키지를 바꿀 수 있습니다",
                    "Packages can be changed after the jobs finish",
                )],
                Vec::new(),
            ),
        };
        let left = self.holding(refused);
        if left.iter().any(Blocker::is_shell) {
            keys.push(t("; 셸로 가기", "; go to the shell"));
        }
        keys.push(t("Esc 닫기", "Esc close"));
        if left.iter().all(Blocker::is_shell) {
            head.push(t(
                "셸에 가서 끝내거나 X를 누르세요",
                "End it in the shell, or press X",
            ));
        } else if self.any_listed() {
            keys.push(t("w 작업 목록", "w jobs"));
        } else if (left.iter()).any(|b| b.id == BlockId::Task && b.cancellable) {
            // a delete on a server is not in the job list; the panel's Esc
            // stops it
            head.push(match refused {
                Refused::Quit { .. } => t(
                    "기다리거나 X를 누르세요. 닫고 Esc를 누르면 삭제만 멈춥니다",
                    "Wait, or press X. Close this and press Esc to stop only the delete",
                ),
                Refused::Update | Refused::Packages => t(
                    "기다리세요. 닫고 Esc를 누르면 삭제가 멈춥니다",
                    "Wait. Close this and press Esc to stop the delete",
                ),
            });
        } else {
            // (a hung one may never end by itself)
            head.push(match refused {
                Refused::Quit { .. } => t(
                    "하나씩 취소할 수 없는 작업입니다. 기다리거나 X를 누르세요",
                    "These cannot be cancelled one by one. Wait, or press X",
                ),
                Refused::Update | Refused::Packages => t(
                    "하나씩 취소할 수 없는 작업입니다. 기다리세요",
                    "These cannot be cancelled one by one. Wait",
                ),
            });
        }
        head.push("");
        let rows: Vec<String> = left.iter().map(blocker_line).collect();
        // for a screen with no room for the window
        let short = match refused {
            Refused::Quit { .. } => t("작업 중 · Esc · X", "Busy · Esc · X"),
            Refused::Update | Refused::Packages => t("작업 중 · Esc", "Busy · Esc"),
        };
        job_window::render_blockers(
            frame,
            frame.area(),
            (title, short),
            &head,
            &rows,
            &keys,
            &self.theme,
        );
        true
    }
}

fn blocker_line(b: &Blocker) -> String {
    let t = crate::i18n::t;
    let note = if b.cancelling {
        t("취소 중…", "cancelling…")
    } else if b.asking {
        t("질문에 답을 기다림", "waits for an answer")
    } else if b.waiting {
        t("대기", "waiting")
    } else if !b.cancellable {
        t("취소할 수 없음", "cannot be cancelled")
    } else {
        ""
    };
    if note.is_empty() {
        b.name.clone()
    } else {
        format!("{} · {note}", b.name)
    }
}

#[cfg(test)]
impl App {
    /// As if every job had been asked to stop and had hung past the limit.
    pub(super) fn give_up_on_jobs(&mut self) {
        let long_ago = (self.mono)().checked_sub(STOP_LIMIT).unwrap();
        for b in self.blockers() {
            self.quit_block.stops.insert(b.id, long_ago);
        }
    }
}
