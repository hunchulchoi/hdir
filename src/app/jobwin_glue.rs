//! The job window in the app: when it opens, its keys, what it shows.

use super::*;
use crate::job_window::{self, Face, Log, Pace, Sink};
use std::collections::HashMap;

/// The bit of [`App::windows_in_the_way`] for the window: nothing else pops
/// over it, except the question of a job.
pub(super) const WINDOW_BIT: u32 = 1 << 30;

/// How long the status line says why Esc did nothing.
const HINT: Duration = Duration::from_secs(3);

/// Least time between two batches of lines.
const BATCH: Duration = Duration::from_millis(100);

/// What is kept of one job that is under way.
struct Watched {
    born: Instant,
    /// When its totals arrived: the measuring before is no copying.
    began: Option<Instant>,
    /// Time its question has been waiting, which is no copying either.
    asked: Duration,
    log: Log,
    lines: Option<Sink>,
    /// The user put its window away.
    dismissed: bool,
    /// A failure has brought the window back once.
    reopened: bool,
    /// It has had a window: the panel's Esc is not for it any more.
    windowed: bool,
    /// A cancel was asked of a job that has none.
    refused: bool,
    /// How fast it has been going.
    pace: Pace,
}

impl Watched {
    fn new(born: Instant, lines: Option<Sink>) -> Self {
        Watched {
            born,
            began: None,
            asked: Duration::ZERO,
            log: Log::default(),
            lines,
            dismissed: false,
            reopened: false,
            windowed: false,
            refused: false,
            pace: Pace::default(),
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    jobs: HashMap<JobId, Watched>,
    pub(super) open: Option<JobId>,
    /// Keys until then are swallowed: they were typed before the window.
    guard: Option<Instant>,
    drained: Option<Instant>,
    ticked: Option<Instant>,
    /// Until then the status line says why Esc did nothing.
    hint_until: Option<Instant>,
    /// A due window the focus on a log follow holds back.
    held: Option<JobId>,
    /// A cancel key pressed in the window, while it is still down: its
    /// repeats are nobody's, also once the window is gone.
    cancel_key: Option<HeldAnswer>,
}

impl State {
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn shows(&self, id: JobId) -> bool {
        self.open == Some(id)
    }
}

/// The window's letter on the key of the jamo `c`. `G` has no jamo of its
/// own: its key types the same one with or without Shift.
pub(super) fn window_letter(c: char) -> Option<char> {
    match crate::hangul::latin(c)? {
        'g' => Some('G'),
        l @ ('x' | 'w' | 'q' | 'j' | 'k') => Some(l),
        _ => None,
    }
}

impl App {
    /// The job the window shows, when it is open.
    #[cfg(test)]
    pub(super) fn job_window(&self) -> Option<JobId> {
        self.jobwin.open
    }

    /// The status when the line is full.
    pub(super) fn line_full(&self) -> String {
        let keys = self.jobs_keys();
        crate::tr!(
            "작업 대기열이 가득 참 ({keys}로 목록 확인)",
            "The job line is full ({keys} lists the jobs)"
        )
    }

    pub(super) fn perm_busy_msg(&self) -> String {
        let keys = self.jobs_keys();
        crate::tr!(
            "다른 작업이 진행 중이거나 대기 중이라 영구 삭제를 하지 않음 · 끝난 뒤 다시 ({keys} 작업 목록)",
            "Not deleting for good: another job is running or waiting · try again when it is done ({keys} lists jobs)"
        )
    }

    /// The jobs a window can show: the queue's running one, a delete to the
    /// trash, an archive being made.
    fn window_jobs(&self) -> Vec<JobId> {
        let trash = self
            .task
            .as_ref()
            .filter(|t| matches!(t.kind, BgKind::Trash))
            .and(self.task_job);
        let pack = self.pack.as_ref().map(|p| p.row.id);
        [self.job.as_ref().map(|j| j.id), trash, pack]
            .into_iter()
            .flatten()
            .collect()
    }

    /// The lines of an archive being made (it is not a queued job).
    pub(super) fn watch_pack(&mut self, id: JobId, lines: Sink) {
        let born = (self.mono)();
        self.jobwin.jobs.insert(id, Watched::new(born, Some(lines)));
    }

    /// The totals of job `id` are in: the copying starts.
    pub(super) fn job_began(&mut self, id: JobId) {
        let now = (self.mono)();
        let lines = self
            .job
            .as_ref()
            .filter(|j| j.id == id)
            .map(|j| j.handle.lines());
        self.jobwin
            .jobs
            .entry(id)
            .or_insert_with(|| Watched::new(now, lines))
            .began = Some(now);
    }

    fn job_asking(&self, id: JobId) -> bool {
        self.job.as_ref().is_some_and(|j| j.id == id)
            && (self.pending_conflict.is_some()
                || self.pending_large.is_some()
                || self.ask_open.is_some())
    }

    /// Job `id` has asked and waits, its question on screen or not.
    pub(super) fn waits_for_answer(&self, id: JobId) -> bool {
        self.queue.get(id).is_some_and(|j| j.asking)
    }

    /// Does the panel's cancel (Esc, the palette) leave job `id` alone? One
    /// whose window has opened, or that waits for an answer, is cancelled
    /// only in its window, the job list or its question.
    pub(super) fn panel_esc_spares(&self, id: JobId) -> bool {
        self.waits_for_answer(id) || self.jobwin.jobs.get(&id).is_some_and(|w| w.windowed)
    }

    /// A terminal that reports releases says the cancel key is up: the next
    /// press of it is a new one.
    pub(super) fn window_key_released(&mut self, code: KeyCode) {
        self.jobwin.cancel_key.take_if(|h| h.code == code);
    }

    /// Is `code` a repeat of the cancel key last pressed in the window? A
    /// plain terminal sends repeats as presses, so the timing tells.
    pub(super) fn window_key_still_down(&mut self, code: KeyCode) -> bool {
        let Some(held) = self.jobwin.cancel_key.take().filter(|h| h.code == code) else {
            return false;
        };
        let now = (self.mono)();
        let gap = if held.repeating {
            REPEAT_GAP
        } else {
            REPEAT_DELAY
        };
        let still = !self.ask_guard.is_zero() && now.saturating_duration_since(held.last) < gap;
        if still {
            self.jobwin.cancel_key = Some(HeldAnswer {
                code,
                last: now,
                repeating: true,
            });
        }
        still
    }

    /// A move to the trash cannot be stopped, except a cleanup's, which
    /// looks between its items, and one the Finder leaves waiting.
    fn cannot_cancel(&self, id: JobId) -> bool {
        self.queue
            .get(id)
            .is_some_and(|j| j.meta.kind == tasks::Kind::Trash)
            && self.cleanup_delete.as_ref().is_none_or(|d| d.id() != id)
            && !self.finder_offered(id)
    }

    /// What is held back until no window is open.
    fn waiting_behind(&self) -> Vec<String> {
        let t = crate::i18n::t;
        [
            (
                self.waiting_ask.is_some(),
                t("sudo 편집 질문", "sudo edit question"),
            ),
            (
                self.sudo_delete_ask.is_some(),
                t("sudo 삭제 질문", "sudo delete question"),
            ),
            (
                !self.pending_master.is_empty(),
                t("ssh 로그인", "ssh login"),
            ),
            (
                !self.stranded_waiting.is_empty(),
                t("이름 바꾸기 실패 알림", "rename failure notice"),
            ),
            (
                self.start.config.is_some() || self.start.home.is_some(),
                t("늦게 읽은 설정", "settings read late"),
            ),
        ]
        .into_iter()
        .filter(|(waits, _)| *waits)
        .map(|(_, what)| what.to_string())
        .collect()
    }

    /// Another key: what it says has the status line.
    pub(super) fn drop_esc_hint(&mut self) {
        self.jobwin.hint_until = None;
    }

    /// Say why Esc did nothing, for a while: progress lines would take the
    /// status at once.
    pub(super) fn say_esc_spares(&mut self) {
        self.jobwin.hint_until = Some((self.mono)() + HINT);
        self.status = Some(self.esc_spares_msg());
    }

    fn esc_spares_msg(&self) -> String {
        let keys = self.jobs_keys();
        crate::tr!(
            "Esc는 이 작업을 취소하지 않음 · {keys} 창 열기",
            "Esc does not cancel this job · {keys} opens its window"
        )
    }

    /// The hint, while it is due.
    pub(super) fn esc_hint(&self) -> Option<String> {
        self.jobwin
            .hint_until
            .filter(|until| (self.mono)() < *until)
            .map(|_| self.esc_spares_msg())
    }

    /// A key that was for a job that just ended must not cancel the next.
    pub(super) fn guard_esc(&mut self) {
        if !self.ask_guard.is_zero() {
            self.esc_guard = Some((self.mono)() + self.ask_guard);
        }
    }

    /// Open, close and fill the window; true when the screen changed.
    pub(super) fn tick_job_window(&mut self) -> bool {
        let Some(after) = self.job_window_after else {
            return false;
        };
        if !self.running {
            return false;
        }
        let now = (self.mono)();
        let since = self.jobwin.ticked.replace(now);
        let live = self.window_jobs();
        let mut changed = false;
        if self.jobwin.open.is_some_and(|id| !live.contains(&id)) {
            self.jobwin.open = None;
            self.jobwin.guard = None;
            changed = true;
        }
        // hidden or not: a held Esc goes on to whatever starts next
        let over = |(id, w): (&JobId, &Watched)| w.windowed && !live.contains(id);
        if self.jobwin.jobs.iter().any(over) {
            self.guard_esc();
            self.jobwin.hint_until = None;
            changed = true;
        }
        if self.jobwin.hint_until.is_some_and(|until| now >= until) {
            self.jobwin.hint_until = None;
            changed = true;
        }
        self.jobwin.jobs.retain(|id, _| live.contains(id));
        for &id in &live {
            let asking = self.job_asking(id);
            let lines = self
                .job
                .as_ref()
                .filter(|j| j.id == id)
                .map(|j| j.handle.lines());
            let w = self
                .jobwin
                .jobs
                .entry(id)
                .or_insert_with(|| Watched::new(now, lines));
            if asking && let Some(since) = since {
                w.asked += now.saturating_duration_since(since);
            }
        }
        let due = self
            .jobwin
            .drained
            .is_none_or(|at| now.saturating_duration_since(at) >= BATCH);
        if due {
            for (id, w) in &mut self.jobwin.jobs {
                let Some(batch) = w.lines.as_ref().map(Sink::take) else {
                    continue;
                };
                if !batch.lines.is_empty() {
                    self.jobwin.drained = Some(now);
                    changed |= self.jobwin.open == Some(*id);
                    w.log.append(batch);
                }
            }
        }
        changed | self.open_due_window(now, after, &live)
    }

    /// Open the window of a job that has taken long enough, when nothing else
    /// is in the way and no key is coming. It opens over a tool window too.
    /// A log follow beside the panel with the focus keeps the screen: the
    /// status line says how to look instead.
    fn open_due_window(&mut self, now: Instant, after: Duration, live: &[JobId]) -> bool {
        let blocked = self.jobwin.open.is_some()
            || !self.settings.job_window
            || !self.calm()
            || self.is_connecting()
            || self.leader.is_some()
            || self.tool_lead.is_some()
            || self.hangul_notice.is_some()
            || self.splash.is_some()
            || !self.fail_box.is_empty();
        let due = live.iter().copied().find(|id| {
            // a job that asks has its question for a window
            !blocked
                && !self.job_asking(*id)
                && self.jobwin.jobs.get(id).is_some_and(|w| {
                    now.saturating_duration_since(w.born) >= after
                        && (!w.dismissed || (w.log.failed > 0 && !w.reopened))
                })
        });
        let held = due.filter(|_| self.follow_takes_keys());
        let changed = std::mem::replace(&mut self.jobwin.held, held) != held;
        let quiet = self
            .last_input
            .is_none_or(|at| now.saturating_duration_since(at) >= self.ask_guard);
        let Some(id) = due.filter(|_| quiet && held.is_none()) else {
            return changed;
        };
        if let Some(w) = self.jobwin.jobs.get_mut(&id) {
            w.windowed = true;
            if w.dismissed {
                w.dismissed = false;
                w.reopened = true;
            }
        }
        self.jobwin.open = Some(id);
        self.jobwin.guard = (!self.ask_guard.is_zero()).then(|| now + self.ask_guard);
        true
    }

    /// The status line's word for a window that is held back.
    pub(super) fn held_window_notice(&self) -> Option<String> {
        let id = self.jobwin.held?;
        let keys = self.answer_keys();
        Some(crate::tr!(
            "작업 #{id} 진행 중: {keys}",
            "Job #{id} is running: {keys}"
        ))
    }

    /// Open the window because the user asked for it.
    pub(super) fn show_job_window(&mut self, id: JobId) -> bool {
        if self.job_window_after.is_none() || !self.window_jobs().contains(&id) {
            return false;
        }
        let now = (self.mono)();
        let lines = self
            .job
            .as_ref()
            .filter(|j| j.id == id)
            .map(|j| j.handle.lines());
        let w = self
            .jobwin
            .jobs
            .entry(id)
            .or_insert_with(|| Watched::new(now, lines));
        w.dismissed = false;
        w.windowed = true;
        self.jobwin.open = Some(id);
        self.jobwin.guard = None;
        self.status = None;
        true
    }

    /// The job list's key: a window the user hid comes back first (unless
    /// that job asks something, which the list answers).
    pub(super) fn show_hidden_job_window(&mut self) -> bool {
        let hidden = self.window_jobs().into_iter().find(|id| {
            !self.job_asking(*id) && self.jobwin.jobs.get(id).is_some_and(|w| w.dismissed)
        });
        hidden.is_some_and(|id| self.show_job_window(id))
    }

    fn put_window_away(&mut self) {
        if let Some(w) = self
            .jobwin
            .open
            .take()
            .and_then(|id| self.jobwin.jobs.get_mut(&id))
        {
            w.dismissed = true;
        }
        self.jobwin.guard = None;
    }

    pub(super) fn job_window_key(&mut self, key: KeyEvent) {
        let Some(id) = self.jobwin.open else {
            return;
        };
        // a key still held since it put a question away (or answered one)
        if matches!(key.code, KeyCode::Modifier(_)) || self.ask_repeat {
            return;
        }
        let now = (self.mono)();
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let typed = key.code;
        // the window's letters, typed with the Korean input source on
        let key = match key.code {
            KeyCode::Char(c) if plain => KeyEvent {
                code: KeyCode::Char(window_letter(c).unwrap_or(c)),
                ..key
            },
            _ => key,
        };
        let cancels = key.code == KeyCode::Delete || (plain && key.code == KeyCode::Char('x'));
        if cancels {
            self.jobwin.cancel_key = Some(HeldAnswer {
                code: typed,
                last: now,
                repeating: false,
            });
        }
        if self.jobwin.guard.is_some_and(|until| now < until) {
            self.jobwin.guard = Some(now + self.ask_guard);
            return;
        }
        self.jobwin.guard = None;
        if cancels && self.pasted_key_refused() {
            // (the user's own press comes next: not held)
            self.jobwin.cancel_key = None;
            return;
        }
        if cancels {
            if !self.cannot_cancel(id) {
                self.cancel_job_by_id(id);
            } else if let Some(w) = self.jobwin.jobs.get_mut(&id) {
                w.refused = true;
            }
            return;
        }
        if self.settings.keymap.lookup(Context::Panel, &key) == Some(Action::JobList) {
            self.put_window_away();
            self.open_job_list();
            return;
        }
        // (`q` closes the window here, as it did)
        let quits = self.settings.keymap.lookup(Context::Panel, &key);
        if let Some(how) = quits.and_then(Leaving::of)
            && key.code != KeyCode::Char('q')
        {
            if key.kind == KeyEventKind::Press {
                self.quit_or_ask(how, Context::Panel);
            }
            return;
        }
        match key.code {
            KeyCode::Char('X') if plain => {
                self.ask_cancel_all(self.plain_leave(), self.close_context());
                return;
            }
            KeyCode::Esc => {
                self.put_window_away();
                return;
            }
            KeyCode::Char('q') if plain => {
                self.put_window_away();
                return;
            }
            KeyCode::Char('w') if plain => {
                self.put_window_away();
                self.open_job_list();
                return;
            }
            _ => {}
        }
        let menu_move = self.settings.keymap.lookup(Context::Menu, &key);
        let Some(log) = self.jobwin.jobs.get_mut(&id).map(|w| &mut w.log) else {
            return;
        };
        match key.code {
            KeyCode::Up => log.up(1),
            KeyCode::Down => log.down(1),
            KeyCode::PageUp => log.up(log.page()),
            KeyCode::PageDown => log.down(log.page()),
            KeyCode::Home => log.home(),
            KeyCode::End => log.follow(),
            KeyCode::Char('G') if plain => log.follow(),
            // letters the menus move with (the vim preset's j / k)
            KeyCode::Char(_) if menu_move == Some(Action::CursorUp) => log.up(1),
            KeyCode::Char(_) if menu_move == Some(Action::CursorDown) => log.down(1),
            _ => {}
        }
    }

    fn window_face(&self, id: JobId, w: &Watched, now: Instant) -> Face {
        let queued = self.queue.get(id);
        let kind = if self.pack.as_ref().is_some_and(|p| p.row.id == id) {
            tasks::Kind::Archive
        } else {
            queued.map_or(tasks::Kind::Copy, |j| j.meta.kind)
        };
        let t = crate::i18n::t;
        let done_word = match kind {
            tasks::Kind::Move => t("이동", "moved"),
            tasks::Kind::Extract => t("풀기", "extracted"),
            tasks::Kind::Trash => t("휴지통", "trashed"),
            tasks::Kind::Purge => t("삭제", "deleted"),
            tasks::Kind::Archive => t("압축", "added"),
            _ => t("복사", "copied"),
        };
        let fixed = self.cannot_cancel(id);
        let mut face = Face {
            title: kind.label().to_string(),
            done_word: done_word.to_string(),
            fixed,
            note: (w.refused && fixed).then(|| {
                t(
                    "휴지통 이동은 시작한 뒤에는 취소할 수 없음",
                    "A move to the trash cannot be cancelled once it has started",
                )
                .to_string()
            }),
            behind: self.waiting_behind(),
            ..Face::default()
        };
        if let Some(j) = queued {
            let label = kind.label();
            face.title = crate::tr!("작업 #{id}: {label}", "Job #{id}: {label}");
            face.route = if j.meta.to.is_empty() {
                j.meta.from.clone()
            } else {
                format!(
                    "{} → {}",
                    ui::tail_width(&j.meta.from, 30),
                    ui::tail_width(&j.meta.to, 40)
                )
            };
        }
        if let Some(p) = self.pack.as_ref().filter(|p| p.row.id == id) {
            face.route = p.row.what.clone();
            face.cancelling = p.cancel.load(Ordering::Relaxed);
            face.current = w
                .log
                .lines
                .back()
                .map(|l| l.path.to_string_lossy().into_owned());
        }
        if let Some(d) = self.cleanup_delete.as_ref().filter(|d| d.id() == id) {
            face.cancelling = d.cancelling();
        }
        self.finder_face(id, &mut face);
        if let Some(job) = self.job.as_ref().filter(|j| j.id == id) {
            let v = &job.view;
            face.cancelling = job.cancelling;
            face.current = v
                .current
                .as_deref()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned());
            if v.files_total > 0 {
                face.count = Some((v.files_done, v.files_total));
            }
            if v.files_total > 0 || v.bytes_total > 0 {
                face.percent = Some(v.percent());
            }
            let busy = w
                .began
                .map(|b| now.saturating_duration_since(b).saturating_sub(w.asked));
            if v.flushing {
                face.current = Some(crate::job::writing_to_disk().to_string());
            } else if let Some(busy) = busy.filter(|b| b.as_secs() >= 1) {
                let speed = (u128::from(v.bytes_done) * 1000 / busy.as_millis()) as u64;
                face.speed = (speed > 0).then_some(speed);
                // a move on one disk has no bytes and no guess
                if v.bytes_total > 0 {
                    let done = (v.bytes_done, v.files_done);
                    let left = (
                        v.bytes_total.saturating_sub(v.bytes_done),
                        v.files_total.saturating_sub(v.files_done),
                    );
                    face.left = w.pace.left(busy, done, left);
                }
            }
        }
        // put aside with the window up: the status line is under it
        if self.dialog.is_none() && self.job.as_ref().is_some_and(|j| j.id == id) {
            face.notice = self.ask_notice();
        }
        face.waiting = self
            .queue
            .rows()
            .iter()
            .filter(|j| j.state == tasks::State::Waiting)
            .map(|j| {
                format!(
                    "#{} {} {} → {}",
                    j.id,
                    j.meta.kind.label(),
                    ui::tail_width(&j.meta.from, 24),
                    ui::tail_width(&j.meta.to, 30)
                )
            })
            .collect();
        face
    }

    pub(super) fn draw_job_window(&mut self, frame: &mut Frame) {
        if self.draw_quit_block(frame) {
            return;
        }
        let Some(id) = self.jobwin.open else {
            return;
        };
        let now = (self.mono)();
        // taken out while the rest of the app is read
        let Some(mut w) = self.jobwin.jobs.remove(&id) else {
            return;
        };
        if let Some(job) = self.job.as_ref().filter(|j| j.id == id)
            && let Some(began) = w.began
        {
            let busy = now.saturating_duration_since(began).saturating_sub(w.asked);
            w.pace.note(busy, job.view.bytes_done, job.view.files_done);
        }
        let face = self.window_face(id, &w, now);
        job_window::render(frame, frame.area(), &face, &mut w.log, &self.theme);
        self.jobwin.jobs.insert(id, w);
    }
}
