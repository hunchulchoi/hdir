//! HDIR-10: undo.

use super::*;

impl App {
    /// The entries that an undo's worker had, below those pushed meanwhile.
    pub(super) fn older_undo_back(&mut self) {
        let Some(older) = self.undo_older.take() else {
            return;
        };
        // (also from a worker that died)
        let mut older = older.lock().unwrap_or_else(|e| e.into_inner());
        let newer = std::mem::replace(&mut self.undo, std::mem::take(&mut *older));
        self.undo.extend(newer);
    }

    /// Ctrl+Z: pop the latest op here, reverse it on a worker; the result is
    /// applied (status, retry, reload) from [`App::tick`].
    /// Why there is nothing to undo now.
    pub(super) fn why_no_undo(&self) -> Option<String> {
        if self.busy() {
            return Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
        }
        let Some(op) = self.undo.last() else {
            return Some(crate::i18n::t("되돌릴 작업 없음", "Nothing to undo").into());
        };
        let server = op.server()?;
        self.saving_in(server, &op.takes_away().1)
    }

    pub(super) fn undo(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        if let Some(why) = self.why_no_undo() {
            self.status = Some(why);
            return;
        }
        let Some((op, id)) = self.undo.pop_with_id() else {
            return;
        };
        // (an undo to be tried again keeps it)
        self.undone_id = id.clone();
        let mark = self.undo_mark(id, &op);
        // saying that nothing brings a permanent delete back is no failure
        self.undo_refused = matches!(op, UndoOp::PermanentDelete { .. });
        self.undone_rename = match &op {
            UndoOp::Rename { from, to, .. } => Some((from.clone(), to.clone())),
            _ => None,
        };
        let (host, gone) = op.takes_away();
        let local = host.is_none();
        self.undone_gone = (host.map(str::to_string), gone.clone());
        // (its line comes after what of the operation still waits)
        let wait = (mark.is_some()).then(|| self.journal_log.waiter(Duration::from_secs(2)));
        let runner = Arc::clone(&self.undo_runner);
        let older = Arc::new(std::sync::Mutex::new(std::mem::take(&mut self.undo)));
        self.undo_older = Some(Arc::clone(&older));
        self.task = Some(BgTask::spawn(BgKind::Undo, move || {
            // (before it is gone, and on this thread: it asks the disk)
            let gone = match local {
                true => gone
                    .iter()
                    .map(|p| crate::platform::spelled_out(p))
                    .collect(),
                false => gone,
            };
            let done = runner(op);
            if let Some(wait) = wait {
                wait();
            }
            let gave_up = mark.as_ref().is_some_and(|m| m.gave_up(&done));
            if let Some(mark) = &mark {
                mark.write(&done);
            }
            if let Ok(mut older) = older.lock() {
                if let Some(mark) = mark.filter(|_| gave_up) {
                    older.mark_short(mark.id());
                }
                older.made_anew(&done.anew);
            }
            BgResult::Undo(done, gone)
        }));
        self.status = Some(crate::i18n::t("되돌리는 중…", "Undoing…").into());
    }
}
