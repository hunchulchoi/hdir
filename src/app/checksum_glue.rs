//! Checksums.

use super::*;

/// The status line while a finished checksum waits for its turn.
fn checksum_waits_msg() -> &'static str {
    crate::i18n::t(
        "체크섬 계산 완료: 열린 창이나 입력을 마치면 결과가 나옵니다",
        "Checksum done: finish the open window or input to see it",
    )
}

/// How a checksum ended, for the job list (`None`: the worker sent nothing).
fn checksum_end(msg: Option<&ChecksumResult>) -> (tasks::State, String) {
    use crate::i18n::t;
    use tasks::State::{Cancelled, Done, Failed};
    let Some(msg) = msg else {
        let m = t(
            "체크섬 계산 실패: 작업이 결과 없이 끝남",
            "Checksum failed: the worker ended without a result",
        );
        return (Failed, m.into());
    };
    match msg {
        ChecksumResult::Single { source, result } => match result {
            Ok(Some(_)) => (Done, t("체크섬 계산 완료", "Checksum done").into()),
            Ok(None) => (
                Cancelled,
                t("체크섬 계산 취소됨", "Checksum cancelled").into(),
            ),
            Err(e) => {
                let name = crate::dialog::middle(&source.name, 30);
                let m = crate::tr!(
                    "체크섬 계산 실패: {name}: {e}",
                    "Checksum failed: {name}: {e}"
                );
                (Failed, m)
            }
        },
        ChecksumResult::Compare {
            left,
            right,
            result,
        } => match result {
            Ok(Some((l, r))) => {
                let same = crate::checksum::compare_lines(left, l, right, r).0;
                let m = if same {
                    t("체크섬 일치", "Checksums match")
                } else {
                    t("체크섬 불일치", "Checksums differ")
                };
                (Done, m.into())
            }
            Ok(None) => {
                let m = t("체크섬 비교 취소됨", "Checksum compare cancelled");
                (Cancelled, m.into())
            }
            Err(e) => (
                Failed,
                crate::tr!("체크섬 비교 실패: {e}", "Checksum compare failed: {e}"),
            ),
        },
    }
}

impl App {
    pub(super) fn cursor_local_file(&self, idx: usize) -> Result<(String, PathBuf), String> {
        let p = &self.panels[idx];
        if p.location.is_remote() {
            return Err(crate::i18n::t(
                "원격 파일 체크섬은 아직 지원하지 않음",
                "Remote file checksums are not supported yet",
            )
            .to_string());
        }
        if p.location.is_archive() {
            return Err(crate::i18n::t(
                "압축 파일 안의 항목은 체크섬을 계산할 수 없음",
                "Cannot calculate checksum inside an archive",
            )
            .to_string());
        }
        let Some(entry) = p.current() else {
            return Err(crate::i18n::t("선택된 파일 없음", "No file selected").to_string());
        };
        if matches!(entry.kind, EntryKind::Dir | EntryKind::Parent) {
            return Err(crate::i18n::t(
                "폴더는 체크섬을 계산할 수 없음",
                "Cannot calculate checksum of a folder",
            )
            .to_string());
        }
        if matches!(entry.kind, EntryKind::Symlink { .. }) {
            return Err(crate::i18n::t(
                "심볼릭 링크는 체크섬을 계산할 수 없음",
                "Cannot calculate checksum of a symlink",
            )
            .to_string());
        }
        let path = p.entry_path(entry);
        Ok((entry.name.clone(), path))
    }

    /// What a result about the file at `path` is shown under.
    pub(super) fn checksum_source(name: String, path: &Path) -> crate::checksum::Source {
        crate::checksum::Source {
            name,
            folder: path
                .parent()
                .map(crate::platform::shown)
                .unwrap_or_default(),
        }
    }

    pub(super) fn start_checksum_single(&mut self) {
        let (name, path) = match self.cursor_local_file(self.active) {
            Ok(v) => v,
            Err(msg) => {
                self.status = Some(msg);
                return;
            }
        };
        let status = crate::tr!(
            "체크섬 계산 중: {name}… (Esc 취소)",
            "Calculating checksum: {name}… (Esc to cancel)"
        );
        let what = name.to_string();
        let source = Self::checksum_source(name, &path);
        self.spawn_checksum(status, what, move |cancel| ChecksumResult::Single {
            source,
            result: crate::checksum::hash_file(&path, cancel, |_| {}).map_err(|e| e.to_string()),
        });
    }

    /// Run `work` on a thread in place of the checksum running now.
    pub(super) fn spawn_checksum(
        &mut self,
        status: String,
        what: String,
        work: impl FnOnce(&AtomicBool) -> ChecksumResult + Send + 'static,
    ) {
        if let Some(prev) = self.checksum.take() {
            let asked = prev.cancel.swap(true, Ordering::Relaxed);
            // its result is dropped from here on: what it already sent is
            // how it ended
            let (end, replaced) = match prev.rx.try_recv() {
                Ok(msg) => (checksum_end(Some(&msg)), false),
                Err(TryRecvError::Disconnected) => (checksum_end(None), false),
                Err(TryRecvError::Empty) => {
                    let note = crate::i18n::t("체크섬 계산 취소됨", "Checksum cancelled");
                    ((tasks::State::Cancelled, note.into()), !asked)
                }
            };
            let id = prev.row.id;
            self.record_beside(prev.row, tasks::Kind::Checksum, end.0, &end.1);
            if replaced {
                self.queue.not_a_problem(id);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("hdir-checksum".into())
            .spawn(move || {
                let _ = tx.send(work(&cancel_bg));
            });
        self.status = Some(match spawned {
            Ok(_) => {
                let row = self.beside_row(what);
                self.checksum = Some(ChecksumJob { row, cancel, rx });
                status
            }
            Err(e) => crate::tr!("체크섬 계산 실패: {e}", "Checksum failed: {e}"),
        });
    }

    pub(super) fn start_checksum_compare(&mut self) {
        let (left_name, left_path) = match self.cursor_local_file(0) {
            Ok(v) => v,
            Err(msg) => {
                self.status = Some(msg);
                return;
            }
        };
        let (right_name, right_path) = match self.cursor_local_file(1) {
            Ok(v) => v,
            Err(msg) => {
                self.status = Some(msg);
                return;
            }
        };
        let status = crate::i18n::t(
            "양쪽 파일 체크섬 비교 중… (Esc 취소)",
            "Comparing file checksums… (Esc to cancel)",
        );
        let what = format!("{left_name} ↔ {right_name}");
        // one of the two is out of sight: the names first, they must show
        let status = if self.other_panel_hidden() {
            let short = |name: &str| crate::dialog::middle(name, 22);
            format!("{} ↔ {} · {status}", short(&left_name), short(&right_name))
        } else {
            status.to_string()
        };
        let left = Self::checksum_source(left_name, &left_path);
        let right = Self::checksum_source(right_name, &right_path);
        self.spawn_checksum(status, what, move |cancel| {
            use crate::checksum::Side;
            let result = crate::checksum::compare_files(&left_path, &right_path, cancel, |_, _| {});
            let result = result.map_err(|failed| {
                let told: Vec<String> = failed
                    .into_iter()
                    .map(|(side, e)| {
                        let (tag, name) = match side {
                            Side::Left => ("L", &left.name),
                            Side::Right => ("R", &right.name),
                        };
                        format!("[{tag}] {}: {e}", crate::dialog::middle(name, 30))
                    })
                    .collect();
                told.join(" / ")
            });
            ChecksumResult::Compare {
                left,
                right,
                result,
            }
        });
    }

    /// Show the oldest finished checksum, once nothing else is open: it
    /// must not take the keys meant for another window.
    fn show_checksum(&mut self) -> bool {
        if !self.calm() || self.leader.is_some() {
            return false;
        }
        let Some((dlg, pending, status)) = self.pending_checksum.pop_front() else {
            return false;
        };
        self.dialog = Some((dlg, pending));
        // another message (what the window that closed said) stays
        if status.is_some() || self.status.as_deref() == Some(checksum_waits_msg()) {
            self.status = status;
        }
        true
    }

    pub(super) fn tick_checksum(&mut self) -> bool {
        let changed = self.show_checksum();
        let Some(job) = self.checksum.as_ref() else {
            return changed;
        };
        let msg = match job.rx.try_recv() {
            Ok(m) => Some(m),
            Err(TryRecvError::Empty) => return changed,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(row) = self.checksum.take().map(|c| c.row) else {
            return changed;
        };
        let (state, note) = checksum_end(msg.as_ref());
        self.record_beside(row, tasks::Kind::Checksum, state, &note);
        // a result is shown in its window; anything else in the status line
        if state == tasks::State::Failed {
            self.tell_failure(Failure::new(
                crate::i18n::t("체크섬 실패", "Checksum failed"),
                note.clone(),
                Vec::new(),
            ));
        }
        if state != tasks::State::Done {
            self.status = Some(note.clone());
        }
        let Some(msg) = msg else {
            return true;
        };
        let show = |app: &mut App, dlg: Dialog, pending: PendingAction, status: Option<String>| {
            app.pending_checksum.push_back((dlg, pending, status));
            app.status = None;
            if !app.show_checksum() {
                app.status = Some(checksum_waits_msg().into());
            }
        };
        match msg {
            ChecksumResult::Single {
                source,
                result: Ok(Some(d)),
            } => {
                let list = crate::checksum::single_lines(&source, &d);
                let opts = vec![
                    crate::i18n::t("SHA-256 복사", "Copy SHA-256").to_string(),
                    crate::i18n::t("MD5 복사", "Copy MD5").to_string(),
                    crate::i18n::t("닫기", "Close").to_string(),
                ];
                show(
                    self,
                    Dialog::choice_with_default(
                        crate::i18n::t("체크섬 (SHA-256 / MD5)", "Checksums (SHA-256 / MD5)"),
                        list.lines,
                        opts,
                        0,
                    )
                    .cut_lines(list.cut)
                    .spare_lines(list.spare),
                    PendingAction::Checksum {
                        sha256: d.sha256,
                        md5: d.md5,
                    },
                    None,
                );
            }
            ChecksumResult::Compare {
                left,
                right,
                result: Ok(Some((l, r))),
            } => {
                let (_, list) = crate::checksum::compare_lines(&left, &l, &right, &r);
                let opts = vec![
                    crate::i18n::t("L SHA-256 복사", "Copy L SHA-256").to_string(),
                    crate::i18n::t("L MD5 복사", "Copy L MD5").to_string(),
                    crate::i18n::t("닫기", "Close").to_string(),
                ];
                let status = Some(note);
                show(
                    self,
                    Dialog::choice_with_default(
                        crate::i18n::t("체크섬 비교", "Compare checksums"),
                        list.lines,
                        opts,
                        2,
                    )
                    .cut_lines(list.cut)
                    .spare_lines(list.spare),
                    PendingAction::Checksum {
                        sha256: l.sha256,
                        md5: l.md5,
                    },
                    status,
                );
            }
            // said already
            _ => {}
        }
        true
    }
}
