//! The window of the failure log in the app (HDIR-342): opening it, its
//! keys, the questions before anything is thrown away. The window is
//! `fail_view`, the file `failure_log`.

use super::*;
use crate::fail_view::{self, Change, FailPane, Outcome};
use crate::failure_log::{Entry, Snapshot};
use crate::i18n::t;
use crate::toolwin::Kind;

/// How long a read waits for what hdir has not written yet.
const UNWRITTEN_WAIT: Duration = Duration::from_secs(2);

impl App {
    /// The window over the panels, or close it.
    pub(super) fn toggle_faillog(&mut self) {
        if self.faillog.take().is_some() {
            return;
        }
        self.status = None;
        self.follow = None;
        self.du = None;
        self.monitor = None;
        self.docker = None;
        self.services = None;
        self.packages = None;
        self.close_cron();
        self.git = None;
        let mut pane = FailPane::new(self.config_dir.clone(), Arc::clone(&self.faillog_threads));
        pane.full = self.tool_sizes.full(Kind::FailureLog);
        self.faillog = Some(pane);
        self.load_faillog(Change::None);
    }

    /// Read the file again (after `change`); nothing when the window is not
    /// open.
    pub(super) fn load_faillog(&mut self, change: Change) {
        let wait = self.failure_log.waiter(UNWRITTEN_WAIT);
        let now = (self.mono)();
        if let Some(pane) = self.faillog.as_mut()
            && !pane.load(change, wait, now)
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

    pub(super) fn handle_faillog_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.faillog.as_mut() else {
            return;
        };
        match pane.key(key, &self.settings.keymap) {
            Outcome::None => {}
            Outcome::Close => self.faillog = None,
            Outcome::Reload => {
                self.status = None;
                self.load_faillog(Change::None);
            }
            Outcome::Copy(text) => {
                self.copy_raw_text(&text, t("실패 기록 복사", "Failure log copied").into());
            }
            Outcome::AskClear {
                seen,
                total,
                damaged,
                filtered,
            } => {
                let what = if total == 0 {
                    crate::tr!(
                        "읽을 수 없는 줄 {damaged}개를 지움",
                        "Remove {damaged} damaged line(s)"
                    )
                } else if filtered {
                    crate::tr!(
                        "거르기와 상관없이 모두 {total}건을 지움",
                        "Remove all {total}, whatever the filter shows"
                    )
                } else {
                    crate::tr!(
                        "실패 기록 {total}건을 모두 지움",
                        "Remove all {total} entries of the log"
                    )
                };
                let message = crate::tr!("{what} (되돌릴 수 없음)", "{what} (no undo)");
                self.ask_faillog(message, PendingAction::FailLogClear(seen), key.code);
            }
            Outcome::AskRemove(entry) => {
                let title = crate::compare_view::sanitize(&entry.title);
                let at = fail_view::short_time(&entry.at);
                let message = crate::tr!(
                    "{at} {title} 기록 한 건을 지움",
                    "Remove the entry of {at}: {title}"
                );
                self.ask_faillog(message, PendingAction::FailLogRemove(entry), key.code);
            }
        }
    }

    /// Red, a bare Enter cancels, and what was typed ahead does not answer.
    fn ask_faillog(&mut self, message: String, action: PendingAction, code: KeyCode) {
        let mut dialog = Dialog::danger_choice(
            t("실패 기록 지우기", "Clear the failure log"),
            vec![message],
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

    pub(super) fn remove_failure(&mut self, entry: Box<Entry>) {
        self.load_faillog(Change::Remove(entry));
    }

    pub(super) fn clear_failures(&mut self, seen: Snapshot) {
        self.load_faillog(Change::Clear(seen));
    }

    pub(super) fn tick_faillog(&mut self) -> bool {
        let Some(pane) = self.faillog.as_mut() else {
            return false;
        };
        let slow = pane.turned_slow((self.mono)());
        let done = pane.tick();
        let changed = done.is_some() || slow;
        if let Some(Some(why)) = done {
            self.status = Some(crate::tr!(
                "실패 기록을 지우지 못함: {why}",
                "The failure log was not changed: {why}"
            ));
        }
        let again = self
            .faillog
            .as_mut()
            .is_some_and(|p| p.take_stale() || p.waits_for_a_worker());
        if again {
            self.load_faillog(Change::None);
        }
        changed || again
    }

    pub(super) fn faillog_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::FailureLog)
    }

    /// The keys to the window from the panels, for the failure box.
    pub(super) fn faillog_keys(&self) -> Option<String> {
        let lead = *self.settings.leader.keys.first()?;
        let menu = self.settings.leader.menu_for(Context::Panel)?;
        let path = menu.path_to(crate::leader::Cmd::Action(Action::FailureLog))?;
        let keys: Vec<String> = std::iter::once(lead)
            .chain(path)
            .map(String::from)
            .collect();
        Some(keys.join(" "))
    }

    pub(super) fn draw_faillog(
        &mut self,
        frame: &mut Frame,
        area: ratatui::layout::Rect,
        hint: &str,
    ) {
        let off = !self.settings.failure_log;
        let now = (self.mono)();
        if let Some(p) = self.faillog.as_mut() {
            fail_view::render(frame, area, p, &self.theme, hint, off, now);
        }
    }
}
