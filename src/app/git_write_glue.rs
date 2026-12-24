//! Staging from the Git pane in the app (HDIR-329): one git at a time, the
//! questions before it (what would run, the files of a folder), stopping it,
//! and what came of it. The work is `git_do`'s.

use super::docker_glue::no_docker_by_env;
use super::git_glue::push_names;
use super::*;
use crate::git_do::{End, Folder, Job, Order, Verb, Writer};
use crate::git_trust::{self, Kind, Seal};
use crate::git_write::Consent;
use crate::i18n::t;
use std::collections::HashSet;

/// As [`super::git_glue::default_reader`].
pub(super) fn default_writer() -> Option<Arc<Writer>> {
    let off = cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_GIT").as_deref());
    off.then(|| Arc::new(Writer::none()))
}

/// Before that a git that runs is not mentioned: most end at once.
const SOON: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct Writing {
    pub(super) job: Option<Job>,
    /// It ended, and there is something to ask once nothing else is open.
    asks: Option<(Job, End)>,
    /// What was said yes to since hdir started: the file may not take it.
    yes: HashSet<Seal>,
}

impl Writing {
    pub(super) fn running(&self) -> bool {
        self.job.is_some()
    }

    /// `None`: no git runs; else whether it was asked to stop.
    pub(super) fn stopping(&self) -> Option<bool> {
        self.job.as_ref().map(Job::stopping)
    }
}

/// `3개`, or the name when it is one.
fn what(order: &Order, files: usize) -> String {
    match &order.items[..] {
        [(item, _)] if files == 1 => {
            crate::compare_view::sanitize(&item.change.path.to_string_lossy())
        }
        _ => crate::tr!("파일 {files}개", "{files} files"),
    }
}

/// `3분`.
fn age(age: Duration) -> String {
    let s = age.as_secs();
    match s {
        0..60 => crate::tr!("{s}초", "{s} s"),
        60..3600 => crate::tr!("{}분", "{} min", s / 60),
        3600..86400 => crate::tr!("{}시간", "{} h", s / 3600),
        _ => crate::tr!("{}일", "{} days", s / 86400),
    }
}

/// The record of a failure: without what git and the hooks wrote.
fn to_keep(title: &str, summary: String) -> crate::fail_box::Failure {
    let why = t(
        "git과 훅이 출력한 것은 화면에서만 보임",
        "What git and the hooks wrote is only shown on the screen",
    );
    crate::fail_box::Failure::new(title, summary, vec![why.into()])
}

fn failed_title(verb: Verb) -> &'static str {
    match verb {
        Verb::Stage => t("stage하지 못함", "Not staged"),
        Verb::Unstage => t("stage에서 빼지 못함", "Not unstaged"),
    }
}

impl App {
    /// Have `order` done by a worker, for the repository of the pane.
    pub(super) fn start_git_write(&mut self, order: Order) {
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        let Some(top) = pane.top().cloned() else {
            return;
        };
        if self.git_write.job.is_some() {
            self.status = Some(
                t(
                    "앞의 git이 아직 끝나지 않음",
                    "The git before has not ended",
                )
                .into(),
            );
            return;
        }
        self.status = None;
        self.git_write.asks = None;
        pane.writing = Some(String::new());
        let open = pane.opens();
        let reader = self
            .git_reader
            .get_or_insert_with(|| Arc::new(crate::git_run::Reader::system()));
        let writer = self
            .git_writer
            .get_or_insert_with(|| Arc::new(Writer::system()));
        let (reader, writer) = (Arc::clone(reader), Arc::clone(writer));
        self.git_write
            .yes
            .extend(order.run.iter().map(|r| r.1.clone()));
        let (yes, folder) = (self.git_write.yes.clone(), self.config_dir.clone());
        let work = move |order: &Order, progress: &crate::git_do::Progress| {
            // (not kept: it is asked again the next time hdir runs)
            if let (Some(folder), Some((own, seal))) = (&folder, &order.run) {
                let _ = git_trust::remember(folder, Kind::Write, own, seal);
            }
            let allowed = |seal: &Seal| {
                let kept = |f: &PathBuf| git_trust::load(f, Kind::Write).contains(seal);
                yes.contains(seal) || folder.as_ref().is_some_and(kept)
            };
            writer.carry_out(&reader, &open, order, &allowed, progress)
        };
        self.git_write.job = Some(Job::start(order, top, (self.mono)(), work));
    }

    pub(super) fn stop_git_write(&mut self) {
        if let Some(job) = &self.git_write.job {
            job.stop();
        }
    }

    pub(super) fn ask_git_stop(&mut self) {
        let dialog = Dialog::danger_choice(
            t("git 멈추기", "Stop git"),
            vec![
                t(
                    "저장소를 바꾸는 git을 멈출까요? 실행 중인 훅과 필터도 멈춥니다.",
                    "Stop the git that changes the repository? Its hooks and filters stop too.",
                )
                .into(),
            ],
            t("멈추기", "Stop"),
            t("계속", "Go on"),
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitStop));
    }

    /// Take how it ended; true when something changed on the screen.
    pub(super) fn tick_git_write(&mut self) -> bool {
        let now = (self.mono)();
        let ended = self.git_write.job.as_ref().and_then(Job::poll);
        let mut changed = ended.is_some();
        if let Some(end) = ended
            && let Some(job) = self.git_write.job.take()
        {
            // there is nothing to stop any more
            if matches!(self.dialog, Some((_, PendingAction::GitStop))) {
                self.dialog = None;
            }
            self.git_write_ended(job, end);
        }
        let says = self.git_write.job.as_ref().map(|job| {
            let took = now.saturating_duration_since(job.since);
            if took < SOON {
                return String::new();
            }
            let doing = match (job.stopping(), job.order.verb) {
                (true, _) => t("멈추는 중", "stopping"),
                (_, Verb::Stage) => t("stage하는 중", "staging"),
                (_, Verb::Unstage) => t("stage에서 빼는 중", "unstaging"),
            };
            let line = job.progress.line();
            let gap = if line.is_empty() { "" } else { " · " };
            format!("{doing} · {}{gap}{line}", age(took))
        });
        if let Some(pane) = self.git.as_mut()
            && pane.writing != says
        {
            pane.writing = says;
            changed = true;
        }
        if self.git_write.asks.is_some() && self.windows_but_git() == 0 && self.leader.is_none() {
            let (job, end) = self.git_write.asks.take().expect("it is there");
            let order = job.order;
            match end {
                // (closed, or open on another one now)
                _ if self.git.as_ref().and_then(GitPane::top) != Some(&job.top) => {
                    self.status = Some(
                        t(
                            "Git 창이 바뀌어 바꾸지 않음",
                            "Not changed: the Git pane is no longer there",
                        )
                        .into(),
                    );
                }
                End::AskFolders(folders) => self.ask_git_folders(order, folders),
                End::AskDownload(files) => self.ask_git_download(order, files),
                End::AskRun(consent) => self.ask_git_run(order, *consent),
                _ => {}
            }
            let asked_by = self.git.as_ref().and_then(|p| p.asked_by);
            self.guard_new_question(asked_by.unwrap_or(KeyCode::Null));
            changed = true;
        }
        changed
    }

    fn git_write_ended(&mut self, job: Job, end: End) {
        if matches!(
            end,
            End::AskRun(_) | End::AskFolders(_) | End::AskDownload(_)
        ) {
            self.git_write.asks = Some((job, end));
            return;
        }
        let order = &job.order;
        if let Some(pane) = self.git.as_mut()
            && pane.top() == Some(&job.top)
        {
            if matches!(end, End::Done(_)) {
                pane.go_on(order);
            }
            pane.reload();
        }
        let title = failed_title(order.verb);
        // what the record of failures has in place of what the screen shows
        let mut kept = None;
        let (status, said) = match end {
            End::AskRun(_) | End::AskFolders(_) | End::AskDownload(_) => return,
            End::Done(files) => {
                let what = what(order, files);
                let mut text = match order.verb {
                    Verb::Stage => crate::tr!("stage함: {what}", "Staged: {what}"),
                    Verb::Unstage => crate::tr!("stage에서 뺌: {what}", "Unstaged: {what}"),
                };
                if order.skipped > 0 {
                    text += &crate::tr!(
                        " · 하위 저장소 {}개는 하지 않음",
                        " · {} submodules left out",
                        order.skipped
                    );
                }
                if order.partial {
                    text += t(
                        " · 목록이 잘려 보이는 것만 함",
                        " · only those shown, the list was cut",
                    );
                }
                (text, None)
            }
            End::Moved(files) => (
                crate::tr!(
                    "{title}: 목록을 읽은 뒤 바뀐 파일이 있어 다시 읽음. 보고 다시 누르세요: {}",
                    "{title}: changed since the list was read, which is read again. Look, and press again: {}",
                    files.join(", ")
                ),
                None,
            ),
            End::Refused(why) => (why, None),
            End::Trouble(why) => (format!("{title}: {}", why.text()), None),
            End::Locked(lock, old) => {
                let old = old.map(age).unwrap_or_else(|| "?".into());
                let why = crate::tr!(
                    "다른 git이 이 저장소를 쓰는 중입니다 ({old} 전부터)",
                    "Another git is using this repository (for {old})"
                );
                (
                    format!("{title}: {why}"),
                    Some(vec![why, left_behind(&lock)]),
                )
            }
            End::Failed { why, said, record } => {
                kept = Some(format!("{title}: {record}"));
                (format!("{title}: {why}"), Some(said))
            }
            End::Stopped { lock } => (
                // (stopped in the last hook, the change is made already)
                t(
                    "멈춤: 어디까지 됐는지 목록을 다시 읽음",
                    "Stopped: the list is read again to see how far it got",
                )
                .into(),
                lock.map(|lock| vec![left_behind(&lock)]),
            ),
        };
        if let Some(said) = said {
            let failure = crate::fail_box::Failure::new(title, &status, said);
            match kept {
                Some(kept) => {
                    self.tell_failure_as(failure, &to_keep(title, kept));
                }
                None => self.tell_failure(failure),
            }
        }
        self.status = Some(crate::compare_view::sanitize(&status));
    }

    /// Before the first write that would run something of the repository.
    fn ask_git_run(&mut self, mut order: Order, consent: Consent) {
        let room = self.question_width();
        let wrapped = |text: &str| crate::dialog::wrap_line(text, room);
        let mut message = wrapped(t(
            "저장소를 바꾸면 git이 이 저장소에 있는 프로그램을 실행합니다. 만든 사람을 믿을 때만 허용하세요.",
            "Changing it makes git run programs of this repository. Allow it only if you trust who made it.",
        ));
        message.extend(wrapped(t(
            "허용하면 앞으로 묻지 않고, 아래가 바뀌면 다시 묻습니다. 이것이 부르는 다른 파일은 확인하지 못합니다.",
            "It is not asked again until one of these changes. What they call in turn is not looked at.",
        )));
        // (a low screen gives up the last lines first)
        if !consent.hooks.is_empty() {
            let at = crate::compare_view::sanitize(&consent.hooks_at.to_string_lossy());
            message.extend(wrapped(&crate::tr!(
                "훅 {}개: {}",
                "Hooks ({}): {}",
                consent.hooks.len(),
                crate::dialog::middle(&at, room.saturating_sub(12).max(8))
            )));
            let all = [consent.hooks.join(", ")];
            push_names(&mut message, &all, room, 2);
        }
        if !consent.settings.is_empty() {
            message.extend(wrapped(&crate::tr!(
                "설정 {}개. 값은 터미널에서 git config --list --show-origin 으로 보세요:",
                "Settings ({}); for the values: git config --list --show-origin in a terminal:",
                consent.settings.len()
            )));
            let named = push_names(&mut message, &consent.settings, room, 6);
            if let Some(more) = consent.settings.len().checked_sub(named).filter(|n| *n > 0) {
                message.push(crate::tr!("  외 {more}개", "  and {more} more"));
            }
        }
        let dialog = Dialog::danger_choice(
            t(
                "저장소의 프로그램이 실행됩니다",
                "Programs of the repository would run",
            ),
            message,
            t("실행 허용", "Allow"),
            t("취소", "Cancel"),
        );
        order.run = Some((consent.own, consent.seal));
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitWrite(Box::new(order))));
    }

    /// A folder is one line in the list: which files are they?
    fn ask_git_folders(&mut self, mut order: Order, folders: Vec<Folder>) {
        let room = self.question_width();
        let files: Vec<String> = folders
            .iter()
            .flat_map(|f| &f.files)
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        let mut message = crate::dialog::wrap_line(
            &crate::tr!(
                "추적 안 하는 폴더의 파일 {}개를 stage할까요? 비밀 파일이 없는지 보세요.",
                "Stage the {} files of untracked folders? Look for secret ones.",
                files.len()
            ),
            room,
        );
        let named = push_names(&mut message, &files, room, 10);
        if let Some(more) = files.len().checked_sub(named).filter(|n| *n > 0) {
            message.push(crate::tr!(
                "  외 {more}개 (취소하고 o로 폴더 보기)",
                "  and {more} more (cancel, and o shows the folder)"
            ));
        }
        order.folders.extend(folders);
        let dialog = Dialog::danger_choice(
            t("폴더 stage", "Stage a folder"),
            message,
            "stage",
            t("취소", "Cancel"),
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitWrite(Box::new(order))));
    }

    /// git reads files that are not on this computer: that downloads them.
    fn ask_git_download(&mut self, mut order: Order, files: usize) {
        order.downloads = files;
        let message = crate::tr!(
            "내려받지 않은 파일 {files}개를 git이 읽느라 내려받을 수 있습니다. 계속할까요?",
            "git may have to download {files} files to read them. Go on?"
        );
        let dialog = Dialog::danger_choice(
            t("클라우드 파일", "Cloud files"),
            crate::dialog::wrap_line(&message, self.question_width()),
            t("계속", "Go on"),
            t("취소", "Cancel"),
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitWrite(Box::new(order))));
    }

    /// hdir quits: git gets to tidy up. False when it did not in time.
    pub(super) fn quit_git_write(&mut self, end: Instant, err: &mut dyn std::io::Write) -> bool {
        let Some(job) = self.git_write.job.take() else {
            return true;
        };
        job.stop();
        let left = end.saturating_duration_since(Instant::now());
        // it is ended by force while there is still a moment to see that
        let last = Duration::from_millis(500);
        let ended = job.wait(left.saturating_sub(last).max(PERM_STOP_MIN));
        let ended = ended.or_else(|| {
            job.kill();
            job.wait(last)
        });
        let lock = match ended {
            // it had failed before it was to stop
            Some(End::Failed { why, record, .. }) => {
                let title = failed_title(job.order.verb);
                self.record_failure(&to_keep(title, format!("{title}: {record}")));
                format!("{title}: {why}")
            }
            Some(End::Stopped { lock: Some(lock) }) => left_behind(&lock),
            Some(_) => return true,
            None => t(
                "git이 제시간에 멈추지 않음: 저장소에 index.lock이 남을 수 있음",
                "git did not stop in time: an index.lock may be left in the repository",
            )
            .into(),
        };
        let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(&lock));
        false
    }
}

/// hdir deletes no lock: another git may be at work.
fn left_behind(lock: &std::path::Path) -> String {
    crate::tr!(
        "잠금 파일: {} (hdir는 지우지 않습니다. 이 저장소에서 도는 git이 없으면 직접 지우세요)",
        "The lock: {} (hdir does not delete it. If no git runs in this repository, delete it yourself)",
        lock.display()
    )
}
