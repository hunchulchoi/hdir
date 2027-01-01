//! The list of jobs.

use super::*;

impl App {
    // ---- job list ----

    pub(super) fn beside_row(&mut self, what: String) -> BesideRow {
        BesideRow {
            id: JobId::MAX - self.next_id(),
            what,
        }
    }

    /// The jobs that run beside the queue, for the list.
    pub(super) fn beside(&self) -> Vec<tasks::Beside> {
        use tasks::Kind;
        let job = |row: &BesideRow, cancel: &AtomicBool, kind| tasks::Beside {
            id: row.id,
            kind,
            what: row.what.clone(),
            cancelling: cancel.load(Ordering::Relaxed),
        };
        let pack = self.pack.as_ref();
        let perm = self.perm.as_ref();
        let sum = self.checksum.as_ref();
        let new = self.new_copy.as_ref();
        let undo = self.journal_run.as_ref();
        [
            undo.map(|(row, wait)| job(row, &wait.watch().cancel, Kind::Undo)),
            pack.map(|j| job(&j.row, &j.cancel, Kind::Archive)),
            perm.map(|j| job(&j.row, &j.cancel, Kind::Perm)),
            sum.map(|j| job(&j.row, &j.cancel, Kind::Checksum)),
            new.map(|j| job(&j.row, &j.reins.cancel, Kind::Update)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// A job beside the queue is over: list how it ended.
    pub(super) fn record_beside(
        &mut self,
        row: BesideRow,
        kind: tasks::Kind,
        state: tasks::State,
        note: &str,
    ) {
        self.queue
            .record(row.id, kind, row.what, state, note.into(), 0);
    }

    pub(super) fn list_ids(&self) -> Vec<(JobId, bool)> {
        tasks::list_ids(&self.queue, &self.beside())
    }

    /// Cancel the job beside the queue that has this id; false when none has.
    pub(super) fn cancel_beside(&mut self, id: JobId) -> bool {
        use crate::i18n::t;
        let (cancel, told) = if let Some(j) = self.pack.as_ref().filter(|j| j.row.id == id) {
            (&j.cancel, t("압축 취소 중…", "Cancelling archive…"))
        } else if let Some(j) = self.perm.as_ref().filter(|j| j.row.id == id) {
            let told = t("권한/소유자 작업 취소 중…", "Cancelling permission change…");
            (&j.cancel, told)
        } else if let Some(j) = self.checksum.as_ref().filter(|j| j.row.id == id) {
            (&j.cancel, t("체크섬 계산 취소 중…", "Cancelling checksum…"))
        } else if let Some(j) = self.new_copy.as_ref().filter(|j| j.row.id == id) {
            let told = t("새 버전 받기 취소 중…", "Cancelling the download…");
            (&j.reins.cancel, told)
        } else if let Some((_, wait)) = self.journal_run.as_ref().filter(|r| r.0.id == id) {
            wait.watch().cancel();
            self.status = Some(t("되돌리기 취소 중…", "Cancelling the undo…").into());
            return true;
        } else {
            return false;
        };
        cancel.store(true, Ordering::Relaxed);
        self.status = Some(told.into());
        true
    }

    pub(super) fn open_job_list(&mut self) {
        self.status = None;
        self.set_list_row(0);
        self.show_listed_note();
    }

    /// The row the list's cursor is on: the job it was put on, wherever that
    /// job is in the list now (rows move when a job ends).
    pub(super) fn list_row(&self) -> usize {
        let Some(pos) = self.job_list else {
            return 0;
        };
        let rows = self.list_ids();
        let last = rows.len().saturating_sub(1);
        match pos.id.and_then(|id| rows.iter().position(|r| r.0 == id)) {
            Some(i) => i,
            // its job was dropped from the list: stay near, on a finished job
            // if there is one. With none it shows on a live job; the bound id
            // stays, so a Delete there cancels nothing (see `cancel_listed`)
            None => {
                let row = pos.row.min(last);
                match rows.get(row) {
                    Some((_, false)) => rows.iter().rposition(|r| r.1).unwrap_or(row),
                    _ => row,
                }
            }
        }
    }

    fn set_list_row(&mut self, row: usize) {
        let id = self.list_ids().get(row).map(|r| r.0);
        self.job_list = Some(ListPos { id, row });
    }

    /// The row under the list's cursor says why it ended, in the status line.
    fn show_listed_note(&mut self) {
        if self.job_list.is_none() {
            return;
        }
        let row = self.list_row();
        self.status = self
            .list_ids()
            .get(row)
            .and_then(|r| self.queue.get(r.0)?.note.as_deref())
            // it may quote file names, and the status line draws it as it is
            .map(|n| {
                let n: String = n.chars().take(200).collect();
                crate::compare_view::sanitize(&n.replace('\n', " "))
            });
    }

    pub(super) fn close_job_list(&mut self) {
        // what was shown is dismissed; a failure that never was stays
        self.queue.clear_seen();
        self.job_list = None;
        self.status = None;
    }

    pub(super) fn handle_job_list_key(&mut self, key: KeyEvent) {
        if self.job_list.is_none() {
            return;
        }
        let cur = self.list_row();
        let last = self.list_ids().len().saturating_sub(1);
        let page = self.page_height.max(1);
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let opener = self.settings.keymap.lookup(Context::Panel, &key) == Some(Action::JobList);
        let menu_move = self.settings.keymap.lookup(Context::Menu, &key);
        let mut says_something = false;
        match key.code {
            _ if opener => return self.close_job_list(),
            KeyCode::Enter => {
                let asking = self
                    .list_ids()
                    .get(cur)
                    .and_then(|r| self.queue.get(r.0))
                    .filter(|j| j.asking && j.state == tasks::State::Running)
                    .map(|j| j.id);
                let on = self.list_ids().get(cur).map(|r| r.0);
                self.close_job_list();
                if let Some(id) = asking {
                    self.ask_wanted = Some(id);
                    self.open_pending_conflict();
                } else if let Some(id) = on {
                    self.show_job_window(id);
                }
                return;
            }
            KeyCode::Esc => return self.close_job_list(),
            // letters the menus move with (the vim preset's j / k)
            KeyCode::Char(_) if menu_move == Some(Action::CursorUp) => {
                self.set_list_row(cur.saturating_sub(1))
            }
            KeyCode::Char(_) if menu_move == Some(Action::CursorDown) => {
                self.set_list_row((cur + 1).min(last))
            }
            KeyCode::Char('q') if plain => return self.close_job_list(),
            KeyCode::Up => self.set_list_row(cur.saturating_sub(1)),
            KeyCode::Down => self.set_list_row((cur + 1).min(last)),
            KeyCode::PageUp => self.set_list_row(cur.saturating_sub(page)),
            KeyCode::PageDown => self.set_list_row((cur + page).min(last)),
            KeyCode::Home => self.set_list_row(0),
            KeyCode::End => self.set_list_row(last),
            KeyCode::Delete => {
                self.cancel_listed(cur);
                says_something = true;
            }
            KeyCode::Char('x') if plain => {
                self.cancel_listed(cur);
                says_something = true;
            }
            // the cursor stays bound to its job: when that one is cleared, no
            // job is chosen and a Delete cancels nothing until a move
            KeyCode::Char('c') if plain => {
                self.queue.clear_finished();
            }
            _ => {}
        }
        // a cancel has its own message; moving shows why the row ended
        if !says_something {
            self.show_listed_note();
        }
    }

    /// Cancel the job on list row `row` (waiting or running) and no other.
    fn cancel_listed(&mut self, row: usize) {
        if self.pasted_key_refused() {
            return;
        }
        let Some(id) = self.list_ids().get(row).map(|r| r.0) else {
            return;
        };
        // only the job the cursor was put on: not one that took the place of a
        // job dropped from the list, nor one that came into an empty list
        if let Some(pos) = self.job_list.filter(|p| p.id != Some(id)) {
            let told = match pos.id {
                Some(_) => crate::i18n::t(
                    "이미 끝난 작업 (취소할 작업은 ↑↓로 고르세요)",
                    "That job is already over (pick a job to cancel with ↑↓)",
                ),
                None => crate::i18n::t(
                    "취소할 작업을 ↑↓로 고르세요",
                    "Pick a job to cancel with ↑↓",
                ),
            };
            self.status = Some(told.into());
            return;
        }
        self.cancel_job_by_id(id);
    }

    /// Cancel the cleanup's delete when `id` is its job; false when not.
    fn cancel_cleanup(&mut self, id: JobId) -> bool {
        let Some(d) = self.cleanup_delete.as_ref().filter(|d| d.id() == id) else {
            return false;
        };
        d.cancel();
        self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
        true
    }

    /// Cancel the job with this id, waiting or running.
    pub(super) fn cancel_job_by_id(&mut self, id: JobId) {
        if self.cancel_beside(id) || self.cancel_cleanup(id) || self.cancel_finder(id) {
            return;
        }
        match self.queue.cancel(id) {
            tasks::Cancel::Removed(held) => {
                self.give_back_selection(id, &[]);
                for h in &held {
                    self.give_back_selection(*h, &[]);
                }
                let mut status =
                    crate::i18n::t("대기 작업을 취소함", "Waiting job cancelled").to_string();
                if !held.is_empty() {
                    status.push_str(&held_note(held.len()));
                }
                self.status = Some(status);
            }
            tasks::Cancel::Running => match self.job.as_mut() {
                Some(job) if job.id == id => {
                    job.handle.cancel();
                    job.cancelling = true;
                    // its question (if any) is moot
                    self.pending_conflict = None;
                    self.pending_large = None;
                    self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
                }
                _ => {
                    self.status = Some(
                        crate::i18n::t(
                            "삭제는 시작된 뒤에는 취소할 수 없음",
                            "A delete cannot be cancelled once it has started",
                        )
                        .into(),
                    );
                }
            },
            tasks::Cancel::NotLive => {
                self.status =
                    Some(crate::i18n::t("이미 끝난 작업", "That job is already over").into());
            }
        }
    }

    /// The key table the quit question uses when the close button opens it.
    pub(super) fn close_context(&self) -> Context {
        if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        }
    }
}
