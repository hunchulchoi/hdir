//! HDIR-429: the question after a permanent delete that lacked rights, and
//! `sudo -- hdir --delete-confirmed` on the terminal (see [`crate::sudo_delete`]).
//! The password is typed there: hdir never sees it.

use super::*;
use crate::i18n::t;

/// Where `sudo` delete is offered at all.
#[derive(Debug, Clone, Copy)]
pub(super) struct SudoGate {
    pub(super) windows: bool,
    pub(super) root: bool,
    /// Whether another user could change the program now.
    pub(super) shared: fn(&Path) -> bool,
}

impl SudoGate {
    pub(super) fn system() -> Self {
        #[cfg(unix)]
        // SAFETY: geteuid has no preconditions.
        let root = unsafe { libc::geteuid() } == 0;
        #[cfg(not(unix))]
        let root = false;
        SudoGate {
            windows: cfg!(windows),
            root,
            #[cfg(unix)]
            shared: crate::sudo_delete::open_to_others,
            #[cfg(not(unix))]
            shared: |_| true,
        }
    }
}

/// So many paths are in the question.
const SHOWN: usize = 5;

fn shared_msg() -> &'static str {
    t(
        "다른 사용자가 hdir 파일을 바꿀 수 있어 sudo로 지우지 않음",
        "no sudo delete: another user could change the hdir file",
    )
}

impl App {
    /// A permanent delete ended: keep the question for what lacked rights.
    /// `local`: it was of this computer. Returns what the status line adds
    /// when there is something that keeps `sudo` from being offered.
    pub(super) fn offer_sudo_delete(&mut self, report: &OpReport, local: bool) -> Option<String> {
        let denied = report.denied.as_deref()?;
        if !local
            || self.sudo_gate.windows
            || self.sudo_gate.root
            || report.outcome != OpOutcome::Done
            || denied.targets.is_empty()
        {
            return None;
        }
        if !denied.sudo {
            return Some(t(" (sudo 없음)", " (no sudo)").into());
        }
        let Some(exe) = denied.exe.as_deref() else {
            return Some(
                t(
                    " (hdir 파일이 바뀌어 sudo로 지울 수 없음: 다시 시작하세요)",
                    " (the hdir file is gone, so no sudo delete: restart hdir)",
                )
                .into(),
            );
        };
        if denied.shared {
            return Some(format!(" ({})", shared_msg()));
        }
        // with what still waits to be asked about
        let mut all = denied.clone();
        if let Some((_, old)) = &self.sudo_delete_ask {
            all.partly |= old.partly;
            let known = |x: &PermTarget| denied.targets.iter().any(|t| t.path == x.path);
            let before = old.targets.iter().filter(|x| !known(x)).cloned();
            all.targets = before.chain(denied.targets.iter().cloned()).collect();
        }
        all.targets.retain(crate::sudo_delete::can_go);
        if all.targets.is_empty() {
            return Some(
                t(
                    " (이 디스크에는 만든 시각이 없어 sudo로 지우지 않음)",
                    " (no sudo delete: this disk keeps no creation times)",
                )
                .into(),
            );
        }
        if crate::sudo_delete::too_long(exe, &all.targets) {
            return Some(
                t(
                    " (항목이 너무 많아 한 번에 sudo로 지울 수 없음)",
                    " (too many items for one sudo delete)",
                )
                .into(),
            );
        }
        let ticket = self.next_id();
        self.sudo_delete_ask = Some((ticket, Box::new(all)));
        None
    }

    /// The question that waits says what there is to say about this delete:
    /// nothing failed but what it names. A window about the failure would
    /// only stand in its way (what inside a folder stopped it is in the log).
    pub(super) fn sudo_question_tells(&self, report: &OpReport) -> bool {
        let (Some(denied), Some((_, ask))) = (report.denied.as_deref(), &self.sudo_delete_ask)
        else {
            return false;
        };
        ask.targets.len() <= SHOWN
            && report.warnings.len() == denied.targets.len()
            && (denied.targets.iter()).all(|t| ask.targets.iter().any(|a| a.path == t.path))
    }

    /// Ask the question that waits, once nothing else has the keys or runs
    /// and what failed has been read.
    pub(super) fn open_sudo_delete_ask(&mut self) -> bool {
        if !self.running
            || !self.calm()
            || self.busy()
            || self.leaving()
            || self.box_is_open()
            || !self.fail_box.is_empty()
            || self.pending_monitor.is_some()
        {
            return false;
        }
        let Some((_, denied)) = self.sudo_delete_ask.take() else {
            return false;
        };
        let Some(exe) = denied.exe else {
            return false;
        };
        let targets = denied.targets;
        let n = targets.len();
        // the warnings first: a short terminal drops lines from the end
        let mut lines = vec![
            crate::tr!(
                "권한이 없어 지우지 못함: {n}개",
                "No permission to delete: {n} item(s)"
            ),
            t(
                "sudo로 지우면 되돌릴 수 없음",
                "Deleting with sudo cannot be undone",
            )
            .to_string(),
        ];
        if denied.partly {
            lines.push(
                t(
                    "일부는 이미 지워졌을 수 있음",
                    "Part of it may already be deleted",
                )
                .to_string(),
            );
        }
        let paths: Vec<PathBuf> = targets.iter().map(|x| x.path.clone()).collect();
        lines.extend(self.favorite_warning(&paths));
        let first = lines.len();
        lines.extend(
            targets
                .iter()
                .take(SHOWN)
                .map(|x| crate::compare_view::sanitize(&x.path.to_string_lossy())),
        );
        let paths = (first..lines.len()).collect();
        if n > SHOWN {
            lines.push(crate::tr!("외 {}개", "and {} more", n - SHOWN));
        }
        // red, with Cancel highlighted: a bare Enter deletes nothing, and a
        // typed `y` only moves to Delete
        let dialog = Dialog::danger_choice(
            t(
                "관리자 권한으로 영구 삭제",
                "Delete for good as administrator",
            ),
            lines,
            t("지움", "Delete"),
            t("취소", "Cancel"),
        )
        .exact_lines(paths)
        .reflow();
        self.status = None;
        self.dialog = Some((dialog, PendingAction::SudoDelete { exe, targets }));
        true
    }

    /// Yes: the command goes to the terminal as `sudo systemctl` does.
    pub(super) fn run_sudo_delete(&mut self, exe: PathBuf, targets: Vec<PermTarget>) {
        if self.busy() || self.quitting || self.leaving() {
            self.status = Some(self.perm_busy_msg());
            return;
        }
        // the question may have waited for long (a few looks at the folders
        // hdir itself runs from)
        if (self.sudo_gate.shared)(&exe) {
            self.status = Some(shared_msg().into());
            return;
        }
        let Some(argv) = crate::sudo_delete::argv(&exe, &targets) else {
            return;
        };
        self.sudo_deleting = targets.iter().map(|x| x.path.clone()).collect();
        self.pending_monitor = Some(MonitorJob {
            argv,
            cwd: PathBuf::from("/"),
            done: Some(t("sudo로 모두 지움", "Deleted with sudo").into()),
            failed: Some(t("sudo로 모두 지우지는 못함", "Not all deleted with sudo").into()),
            deletes: Some(targets.len()),
            label: t("sudo 삭제", "sudo delete").into(),
            reload: true,
            ..Default::default()
        });
    }

    /// The command ended: sizes are stale, and Ctrl+Z must not reach back past
    /// a delete for good. False when it deleted nothing: sudo did not run it
    /// (its own code is 1: no password, no right), or it refused as a whole.
    pub(super) fn sudo_delete_ran(&mut self, items: usize, code: i32) -> bool {
        let targets = std::mem::take(&mut self.sudo_deleting);
        // (2: an hdir that does not know the option)
        if matches!(code, 1 | 2) || code == i32::from(crate::sudo_delete::REFUSED) {
            return false;
        }
        let all = code == 0;
        self.disk_changed();
        self.look_for_gone_favorites(&targets);
        let push = !matches!(self.undo.last(), Some(UndoOp::PermanentDelete { .. }));
        let record = self.journal_sudo_deleted(&targets, push && all);
        if push {
            // not known from outside when some stayed: no number then
            let op = UndoOp::PermanentDelete {
                count: if all { items } else { 0 },
                partial: 0,
            };
            self.undo.push_with_id(op, record);
        }
        true
    }
}
