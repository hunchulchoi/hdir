//! HDIR-506: a new version is unpacked into the Downloads folder (Windows,
//! where hdir runs from a zip): the job beside the queue. The work is
//! [`crate::portable`], what follows it is in `go_on_glue`.

use super::*;
use crate::portable::{NewCopy, Reins, Report, Stop, UNPACKING, program_in};
use std::sync::mpsc::TryRecvError;

/// So long may the disk take to say that the new program is still there.
const LOOK: Duration = Duration::from_secs(2);

/// The download under way.
pub(super) struct NewCopyJob {
    pub(super) row: BesideRow,
    pub(super) reins: Arc<Reins>,
    rx: Receiver<Report>,
    copy: NewCopy,
    /// What it wrote last in the status line.
    told: String,
}

fn progress(copy: &NewCopy, bytes: u64) -> String {
    let version = copy.version;
    match bytes {
        UNPACKING => crate::tr!(
            "hdir {version} 확인하고 푸는 중… (Esc 취소)",
            "Checking and unpacking hdir {version}… (Esc to cancel)"
        ),
        bytes => {
            let mb = bytes / 1_000_000;
            crate::tr!(
                "hdir {version} 받는 중… {mb} MB (Esc 취소)",
                "Downloading hdir {version}… {mb} MB (Esc to cancel)"
            )
        }
    }
}

fn left_note(left: &Path) -> String {
    let left = crate::platform::shown(left);
    crate::tr!(
        "임시 폴더를 지우지 못함: {left}",
        "The temporary folder could not be deleted: {left}"
    )
}

impl App {
    /// Get `copy` on a worker. Nothing else runs (`jobs_run`).
    pub(super) fn start_new_copy(&mut self, copy: NewCopy) {
        if self.new_copy.is_some() {
            return;
        }
        if self.settings.offline {
            self.status = self.why_no_update();
            return;
        }
        let Some(u) = self.update.as_ref() else {
            return;
        };
        let system = Arc::clone(&u.env.system);
        let reins = Arc::new(Reins::default());
        let (tx, rx) = mpsc::channel();
        let (copy_bg, reins_bg) = (copy.clone(), Arc::clone(&reins));
        // without a thread the receiver says so on the next tick
        drop(
            std::thread::Builder::new()
                .name("hdir-new-copy".into())
                .spawn(move || tx.send(crate::portable::get(&copy_bg, &*system, &reins_bg))),
        );
        let row = self.beside_row(format!("hdir {}", copy.version));
        let told = progress(&copy, 0);
        self.status = Some(told.clone());
        self.new_copy = Some(NewCopyJob {
            row,
            reins,
            rx,
            copy,
            told,
        });
    }

    /// How far it is, and how it ended.
    pub(super) fn follow_new_copy(&mut self) -> bool {
        let Some(job) = self.new_copy.as_mut() else {
            return false;
        };
        let report = match job.rx.try_recv() {
            Ok(report) => Some(report),
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => {
                // (another message stays)
                if self.status.as_ref() != Some(&job.told) {
                    return false;
                }
                let now = progress(&job.copy, job.reins.done.load(Ordering::Relaxed));
                let changed = now != job.told;
                job.told.clone_from(&now);
                self.status = Some(now);
                return changed;
            }
        };
        let Some(NewCopyJob {
            row, copy, reins, ..
        }) = self.new_copy.take()
        else {
            return false;
        };
        let version = copy.version;
        let (result, left) = match report {
            Some(report) => (report.result, report.left),
            None => {
                let why = crate::i18n::t("작업이 멈춤", "the work stopped");
                let why = crate::portable::Why::Disk(why.into());
                (Err(Stop::Failed(why)), None)
            }
        };
        let (state, mut note) = match &result {
            Ok(_) => (
                tasks::State::Done,
                crate::tr!("hdir {version} 준비됨", "hdir {version} is ready"),
            ),
            Err(Stop::Cancelled) => (
                tasks::State::Cancelled,
                crate::tr!(
                    "hdir {version} 받기를 취소함",
                    "The download of hdir {version} was cancelled"
                ),
            ),
            Err(Stop::Failed(why)) => {
                let why = why.text();
                (
                    tasks::State::Failed,
                    crate::tr!("hdir {version}: {why}", "hdir {version}: {why}"),
                )
            }
        };
        if let Some(left) = &left {
            note = format!("{note} · {}", left_note(left));
        }
        self.record_beside(row, tasks::Kind::Update, state, &note);
        if state == tasks::State::Failed {
            let title = crate::i18n::t("새 버전을 받지 못함", "The new version was not installed");
            self.tell_failure(Failure::new(title, note.clone(), Vec::new()));
        }
        self.status = Some(note);
        self.disk_changed();
        self.reload_panel_quiet(0);
        self.reload_panel_quiet(1);
        if let (Ok(ready), Some(u)) = (result, self.update.as_ref()) {
            let new = go_on_glue::NewProgram {
                version,
                path: program_in(&ready.folder, u.env.exe.as_deref()),
                folder: Some(ready.folder),
            };
            // (it has just told its version; a cancel may come too late)
            let stay = (reins.cancel.load(Ordering::Relaxed))
                .then(|| crate::i18n::t("취소를 눌러", "it was cancelled"));
            self.go_on_with(new, stay);
        }
        true
    }

    /// Before a restart: is the new program still where it was unpacked? If
    /// not, hdir stays, says so, and a restart is again one of this hdir.
    pub(super) fn may_restart(&mut self) -> bool {
        let new = self.update.as_ref().and_then(|u| u.installed.as_ref());
        let Some(program) = new.filter(|n| n.folder.is_some()).map(|n| n.path.clone()) else {
            return true;
        };
        let path = program.clone();
        let there = crate::restore::save_within(LOOK, move || {
            let there = crate::restart::executable(&path);
            there.then_some(()).ok_or_else(String::new)
        });
        if there.is_ok() {
            return true;
        }
        if let Some(u) = self.update.as_mut() {
            u.installed = None;
        }
        let program = crate::platform::shown(&program).to_string();
        self.status = Some(crate::tr!(
            "다시 시작하지 않음, 새 버전이 없어짐: {program}",
            "Not restarted, the new version is gone: {program}"
        ));
        false
    }

    /// Quitting: the download is cancelled, and `timeout` is for its
    /// temporary folder to go. `false` = it may be left.
    pub(super) fn quit_new_copy(
        &mut self,
        timeout: Duration,
        err: &mut dyn std::io::Write,
    ) -> bool {
        let Some(job) = self.new_copy.take() else {
            return true;
        };
        job.reins.cancel.store(true, Ordering::Relaxed);
        let left = match job.rx.recv_timeout(timeout) {
            Ok(Report { left: None, .. }) => return true,
            Ok(Report {
                left: Some(left), ..
            }) => left_note(&left),
            Err(_) => {
                let folder = crate::platform::shown(&job.copy.downloads);
                crate::tr!(
                    "새 버전 받기가 아직 멈추지 않음: {folder}에 임시 폴더 .hdir-new-*이 남을 수 있음",
                    "the download of the new version has not stopped yet: a temporary folder .hdir-new-* may be left in {folder}"
                )
            }
        };
        let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(&left));
        false
    }
}
