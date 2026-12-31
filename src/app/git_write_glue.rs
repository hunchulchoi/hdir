//! Staging from the Git pane in the app (HDIR-329): one git at a time, the
//! questions before it (what would run, the files of a folder), stopping it,
//! and what came of it. The work is `git_do`'s.

use super::docker_glue::no_docker_by_env;
use super::git_glue::push_names;
use super::*;
use crate::git_commit::{Commit, Made, Place, Ready, Seen};
use crate::git_discard::{Discarded, Plan};
use crate::git_do::{End, Folder, Job, Order, Verb, Writer};
use crate::git_fetch::{Fetched, Merged, Share};
use crate::git_forms::{CommitForm, Draft, Event as FormEvent, Field};
use crate::git_push::{self, Pushed};
use crate::git_stash::{Act, Stashed};
use crate::git_switch::{Switched, To};
use crate::git_trust::{self, Kind, Seal};
use crate::git_write::Consent;
use crate::i18n::t;
use std::collections::{HashMap, HashSet};

/// As [`super::git_glue::default_reader`].
pub(super) fn default_writer() -> Option<Arc<Writer>> {
    let off = cfg!(test) || no_docker_by_env(std::env::var_os("HDIR_NO_GIT").as_deref());
    off.then(|| Arc::new(Writer::none()))
}

/// After that a git that talks to a remote may be waiting for an answer.
const UNANSWERED: Duration = Duration::from_secs(10);

/// Beside the time of a git that talks to a remote. `alone`: it has no
/// terminal, and an ssh of Windows before 8.4 may wait for good there.
fn may_wait(alone: bool, took: Duration) -> &'static str {
    match alone && took >= UNANSWERED {
        true => t(
            "비밀번호를 기다릴 수 있음: 여기서는 답할 수 없음",
            "it may wait for a password that cannot be typed here",
        ),
        false => "",
    }
}

/// Before that a git that runs is not mentioned: most end at once.
const SOON: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct Writing {
    pub(super) job: Option<Job>,
    /// Its waits for the Finder.
    finder: Option<finder_glue::FinderWait>,
    /// It ended, and there is something to ask once nothing else is open.
    asks: Option<(Order, PathBuf, End)>,
    /// Another window was open since it ended: a question is not asked any
    /// more, nobody would know what it is about.
    late: bool,
    /// The commit form, over the pane.
    pub(super) form: Option<Open>,
    /// What was typed for a commit that is not made yet, by the top of the
    /// repository. Kept while hdir runs. (On the disk only for git and the
    /// editor, and where [`App::run_commit_editor`] could not take it.)
    drafts: HashMap<PathBuf, Draft>,
    /// A commit that is signed, to be made once the terminal is free, and the
    /// top of its repository.
    pub(super) sign: Option<(Order, PathBuf)>,
    /// What came of it when hdir has to end right after it, which the screen
    /// never shows (`None`: a box says it), and whether all is well.
    last: Option<(Option<String>, bool)>,
    /// The folder of the file that an editor has the text of the form in, or
    /// is to get; it goes with this.
    pub(super) editing: Option<crate::temp_copy::Folder>,
    /// What was said yes to since hdir started: the file may not take it.
    yes: HashSet<Seal>,
}

/// An open commit form, and what it was opened on.
pub(super) struct Open {
    pub(super) form: CommitForm,
    seen: Seen,
    top: PathBuf,
}

impl Writing {
    pub(super) fn running(&self) -> bool {
        self.job.is_some() || self.sign.is_some()
    }

    /// A git runs that may change the repository. (For the commit form it is
    /// only read: that holds up nobody who quits.)
    pub(super) fn writes(&self) -> bool {
        self.job.as_ref().is_some_and(|job| !reads(&job.order))
    }

    /// The folder that a repository is put into from its address.
    pub(super) fn clones(&self) -> Option<&str> {
        let wanted = self.job.as_ref()?.order.clone.as_ref()?;
        Some(&wanted.name)
    }

    /// `None`: [no git changes anything](Self::writes); else whether it was
    /// asked to stop.
    pub(super) fn stopping(&self) -> Option<bool> {
        let job = self.job.as_ref().filter(|job| !reads(&job.order));
        job.map(Job::stopping)
    }
}

/// It is for the commit form, and changes nothing.
fn reads(order: &Order) -> bool {
    order.verb == Verb::Commit && order.commit.is_none()
        || order.verb == Verb::Discard && order.discard.is_none()
        || order.push.as_ref().is_some_and(|push| push.plan.is_none())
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
        Verb::Commit => t("커밋하지 못함", "Not committed"),
        Verb::Switch => t("전환하지 못함", "Not switched"),
        Verb::Stash => t("stash를 쓰지 못함", "Stash failed"),
        Verb::Discard => t("버리지 못함", "Not discarded"),
        Verb::Push => t("push하지 못함", "Not pushed"),
        Verb::Fetch => t("받지 못함", "Not fetched"),
        Verb::Merge => t("합치지 못함", "Not merged"),
        Verb::Clone => t("clone하지 못함", "Not cloned"),
    }
}

/// The part of the status line about the switch itself.
fn switched(done: &Switched) -> String {
    let name = &done.name;
    let mut text = match done.made {
        true => crate::tr!("새 브랜치로 전환함: {name}", "On the new branch: {name}"),
        false => crate::tr!("전환함: {name}", "Switched to {name}"),
    };
    if let Some((oid, false)) = &done.left {
        text += &crate::tr!(
            " · 떠난 커밋 {}이(가) 어느 브랜치에 있는지 확인하지 못함",
            " · not known whether a branch has the commit left, {}",
            oid.short()
        );
    }
    if let Some((oid, true)) = &done.left {
        text += &crate::tr!(
            " · 떠난 커밋 {}은(는) 어느 브랜치에도 없음 (git branch <이름> {0})",
            " · no branch has the commit left, {} (git branch <name> {0})",
            oid.short()
        );
    }
    text
}

/// What was discarded, and what was not.
fn discarded(order: &Order, done: &Discarded) -> String {
    let mut text = match (done.trashed, done.unseen) {
        (0, _) => crate::tr!("버림: {}개", "Discarded: {}", done.items),
        (_, 0) => crate::tr!(
            "버림: {}개 · 있던 내용은 휴지통으로 보냄",
            "Discarded: {} · what was there went to the trash",
            done.items
        ),
        (_, n) => crate::tr!(
            "버림: {}개 · {n}개는 휴지통에서 찾지 못함: 직접 확인하세요",
            "Discarded: {} · {n} not found in the trash: look there yourself",
            done.items
        ),
    };
    if order.skipped > 0 {
        text += &crate::tr!(
            " · {}개는 버릴 수 없는 것이라 그대로 둠",
            " · {} that cannot be discarded stay",
            order.skipped
        );
    }
    if order.partial {
        text += t(
            " · 목록이 잘려 보이는 것만 함",
            " · only those shown, the list was cut",
        );
    }
    if done.cut_off > 0 {
        text += &crate::tr!(
            " · {}개는 취소해서 그대로 둠{}",
            " · {} stay as they are, cancelled{}",
            done.cut_off,
            done.box_note
        );
    }
    if let Some((files, _)) = &done.kept {
        text += &crate::tr!(
            " · {files}개는 휴지통에 넣지 못해 되돌리지 않음",
            " · {files} could not go to the trash and were not put back"
        );
    }
    if let Some((n, _)) = &done.doubt {
        text += &crate::tr!(
            " · {n}개는 휴지통이 오류를 알렸지만 그 자리에 없음: 휴지통을 확인하세요",
            " · {n} are gone, though the trash gave an error: look in the trash"
        );
    }
    if !done.missing.is_empty() {
        text += &crate::tr!(
            " · {}개는 되돌리지 못함",
            " · {} did not come back",
            done.missing.len()
        );
    }
    text
}

fn not_back() -> &'static str {
    t(
        "되돌리지 못했거나 덜 쓴 파일(그 자리에 있던 파일은 휴지통에서 찾으세요). 목록에서 d로 다시 해 보세요:",
        "Files that did not come back, or not whole (look in the trash for a file that was there). Try d again in the list:",
    )
}

fn text_kept() -> &'static str {
    t(" · 쓴 글은 c에 남아 있음", " · c has the text you typed")
}

/// What was done with the stash.
fn stashed(order: &Order, done: &Stashed) -> String {
    let hash = done.oid.short();
    match &order.stash {
        Some(Act::Push { message, .. }) => {
            let what = if message.is_empty() { hash } else { message };
            let mut text = crate::tr!("stash에 넣음: {what}", "Stashed: {what}");
            if done.nested > 0 {
                text += &crate::tr!(
                    " · 안에 있는 저장소 {}개는 넣지 않음",
                    " · {} repositories inside were left out",
                    done.nested
                );
            }
            text
        }
        // (the way back, for as long as git keeps it)
        Some(Act::Drop(_)) | None => crate::tr!(
            "stash 버림 · 되살리기: git stash apply {hash}",
            "Dropped · to get it back: git stash apply {hash}"
        ),
        Some(Act::Take(_)) if done.conflicts > 0 => crate::tr!(
            "꺼내다 충돌 {}개: 여기서 푸세요. stash는 목록에 남겨 둠",
            "Taken out with {} conflicts: resolve them. The stash stays in the list",
            done.conflicts
        ),
        Some(Act::Take(_)) if done.staged => t(
            "stash를 꺼냄 · 따로 stage해 둔 내용은 stash에만 있어 목록에 남겨 둠",
            "Taken out · it stays in the list: a version that was only staged is in the stash alone",
        )
        .into(),
        Some(Act::Take(_)) if done.kept => t(
            "stash를 꺼냄 · 목록에도 남아 있음",
            "Taken out · the stash is still in the list",
        )
        .into(),
        Some(Act::Take(stash)) => crate::tr!("stash를 꺼냄: {}", "Taken out: {}", stash.message),
    }
}

/// The status line and the lines of the box for what was done, but not
/// `ill`. `kept`: see [`App::git_write_ended`].
fn with_ill(
    title: &str,
    text: String,
    ill: Option<End>,
    kept: &mut Option<String>,
) -> (String, Option<Vec<String>>) {
    let stopped = || crate::tr!("{text} · 그 뒤 멈춤", "{text} · stopped after it");
    match ill {
        None => (text, None),
        Some(End::Failed { why, said, record }) => {
            *kept = Some(format!("{title}: {record}"));
            (after_it(&text, &why), Some(said))
        }
        Some(End::Locked(lock, _) | End::Stopped { lock: Some(lock) }) => {
            // (no name or message that was typed goes into the record)
            *kept = Some(format!("{title}: index.lock"));
            (stopped(), Some(vec![left_behind(&lock)]))
        }
        Some(End::Trouble(why)) => (after_it(&text, &why.text()), None),
        Some(_) => (stopped(), None),
    }
}

/// `text`, and what went wrong after it.
fn after_it(text: &str, why: &str) -> String {
    crate::tr!(
        "{text} · 문제가 있음: {why}",
        "{text} · not all is well: {why}"
    )
}

/// Is the pane still the one `order` was given in? (A clone is for no
/// repository of the pane's: any will do.)
fn is_for(pane: Option<&GitPane>, order: &Order, top: &Path) -> bool {
    pane.is_some_and(|pane| order.clone.is_some() || pane.top().is_some_and(|t| t == top))
}

impl App {
    /// Have `order` done by a worker, for the repository of the pane.
    pub(super) fn start_git_write(&mut self, mut order: Order) {
        // (asked again in the terminal: hdir has it back since)
        if let Some(commit) = order.commit.as_mut()
            && commit.place == Place::Terminal
        {
            commit.place = Place::Worker;
        }
        if order.push.is_some() || order.fetch.is_some() {
            order.set_place(match self.batch_login {
                true => Place::NoTerminal,
                false => Place::Worker,
            });
        }
        let Some(pane) = self.git.as_mut() else {
            return;
        };
        let into = order.clone.as_ref().map(|wanted| wanted.into.clone());
        let Some(top) = into.or_else(|| pane.top().cloned()) else {
            return;
        };
        if self.git_write.running() {
            self.status = Some(crate::git_view::before_runs().into());
            return;
        }
        self.status = None;
        self.git_write.asks = None;
        pane.writing = Some(String::new());
        let Some(work) = self.git_work(&order) else {
            return;
        };
        self.git_write.job = Some(Job::start(order, top, (self.mono)(), work));
    }

    /// What does `order` in the repository of the pane, on whatever thread.
    fn git_work(
        &mut self,
        order: &Order,
    ) -> Option<impl Fn(&Order, &crate::git_do::Progress) -> End + Send + 'static + use<>> {
        let open = self.git.as_ref()?.opens();
        let reader = self
            .git_reader
            .get_or_insert_with(|| Arc::new(crate::git_run::Reader::system()));
        let writer = self
            .git_writer
            .get_or_insert_with(|| Arc::new(Writer::system()));
        let writer = writer.with_trash(Arc::clone(&self.trash));
        let reader = Arc::clone(reader);
        self.git_write
            .yes
            .extend(order.run.iter().map(|r| r.1.clone()));
        self.git_write
            .yes
            .extend(order.share.iter().map(|share| share.seal.clone()));
        let (yes, folder) = (self.git_write.yes.clone(), self.config_dir.clone());
        let here = self
            .panels
            .iter()
            .filter(|p| p.location.session().is_none());
        let shown: Vec<PathBuf> = here.map(|p| p.cwd.clone()).collect();
        Some(move |order: &Order, progress: &crate::git_do::Progress| {
            // (not kept: it is asked again the next time hdir runs)
            if let (Some(folder), Some((own, seal))) = (&folder, &order.run) {
                let _ = git_trust::remember(folder, Kind::Write, own, seal);
            }
            if let (Some(folder), Some(share)) = (&folder, &order.share) {
                let address = Path::new(&share.shown);
                let _ = git_trust::remember(folder, Kind::Share, address, &share.seal);
            }
            let allowed = |seal: &Seal| {
                let of = |f: &PathBuf, kind| git_trust::load(f, kind).contains(seal);
                let kept = |f: &PathBuf| of(f, Kind::Write) || of(f, Kind::Share);
                yes.contains(seal) || folder.as_ref().is_some_and(kept)
            };
            let mut end = writer.carry_out(&reader, &open, order, &allowed, progress);
            let gone = || {
                let gone = shown.iter();
                gone.filter_map(|dir| crate::git_switch::missing(dir))
                    .collect()
            };
            match &mut end {
                End::Switched(done) => done.gone = gone(),
                End::Merged(done) => done.gone = gone(),
                _ => {}
            }
            end
        })
    }

    pub(super) fn stop_git_write(&mut self) {
        if let Some(job) = &self.git_write.job {
            job.stop();
        }
    }

    pub(super) fn ask_git_stop(&mut self) {
        let what = match self.git_write.clones() {
            Some(_) => t(
                "git clone을 멈출까요? 받은 만큼도 쓸 수 없습니다.",
                "Stop git clone? What came so far cannot be used.",
            ),
            None => t(
                "저장소를 바꾸는 git을 멈출까요? 실행 중인 훅과 필터도 멈춥니다.",
                "Stop the git that changes the repository? Its hooks and filters stop too.",
            ),
        };
        let dialog = Dialog::danger_choice(
            t("git 멈추기", "Stop git"),
            vec![what.into()],
            t("멈추기", "Stop"),
            t("계속", "Go on"),
        )
        .reflow();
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
            // (what starts next has its own)
            self.git_write.finder = None;
            // there is nothing to stop any more
            if matches!(self.dialog, Some((_, PendingAction::GitStop))) {
                self.dialog = None;
            }
            let _ = self.git_write_ended(job.order, job.top, end);
        }
        let writing = &mut self.git_write;
        writing.finder = writing.job.as_ref().map(|job| {
            let new = || finder_glue::FinderWait::new(Arc::clone(&job.progress.finder));
            let mut wait = writing.finder.take().unwrap_or_else(new);
            wait.tick_stoppable(now, job.stopping());
            wait
        });
        let slow = (self.git_write.finder.as_ref()).is_some_and(|wait| wait.is_slow());
        let says = self.git_write.job.as_ref().map(|job| {
            let took = now.saturating_duration_since(job.since);
            if took < SOON {
                return String::new();
            }
            let doing = match (job.stopping(), job.order.verb) {
                (true, _) => t("멈추는 중", "stopping"),
                (_, Verb::Stage) => t("stage하는 중", "staging"),
                (_, Verb::Unstage) => t("stage에서 빼는 중", "unstaging"),
                (_, Verb::Commit) if reads(&job.order) => {
                    t("커밋할 것을 보는 중", "looking at what is staged")
                }
                (_, Verb::Commit) => t("커밋하는 중", "committing"),
                (_, Verb::Switch) => t("전환하는 중", "switching"),
                (_, Verb::Stash) => t("stash하는 중", "stashing"),
                (_, Verb::Discard) if job.order.discard.is_none() => {
                    t("버릴 것을 보는 중", "looking at what would go")
                }
                (_, Verb::Discard) => t("버리는 중", "discarding"),
                (_, Verb::Push) if reads(&job.order) => {
                    t("push할 것을 보는 중", "looking at what would be pushed")
                }
                (_, Verb::Push) => t("push하는 중", "pushing"),
                (_, Verb::Fetch) => t("받는 중", "fetching"),
                (_, Verb::Merge) => t("합치는 중", "merging"),
                (_, Verb::Clone) => t("clone하는 중", "cloning"),
            };
            // (what git says of a remote may have a login in it, and that is
            // only known at the end)
            let talks = matches!(job.order.verb, Verb::Fetch | Verb::Push | Verb::Clone);
            let alone = self.batch_login || job.order.verb == Verb::Clone;
            let stage = (job.order.clone.as_ref())
                .and_then(|_| crate::git_clone::stage(&job.progress.line()));
            let line = match talks {
                _ if slow => t(
                    "Finder의 답을 기다리는 중(암호·오류 창이 가려져 있을 수 있음)",
                    "waiting for the Finder (a password or error box may be hidden)",
                )
                .into(),
                false => job.progress.line(),
                true if job.stopping() => String::new(),
                true => stage.unwrap_or_else(|| {
                    let alone = cfg!(windows) && alone && !reads(&job.order);
                    may_wait(alone, took).into()
                }),
            };
            let gap = if line.is_empty() { "" } else { " · " };
            format!("{doing} · {}{gap}{line}", age(took))
        });
        if let Some(pane) = self.git.as_mut()
            && pane.writing != says
        {
            pane.writing = says;
            changed = true;
        }
        // another tool window is over the pane: it waits until that is closed
        let elsewhere = self.git_write.asks.as_ref().is_some_and(|(order, top, _)| {
            !self.git_takes_keys() && is_for(self.git.as_ref(), order, top)
        });
        self.git_question_waits();
        if self.git_write.asks.is_some()
            && !elsewhere
            && self.windows_in_the_way() == 0
            && self.leader.is_none()
        {
            let (mut order, top, end) = self.git_write.asks.take().expect("it is there");
            match end {
                // (closed, or open on another one now)
                _ if !is_for(self.git.as_ref(), &order, &top) => {
                    self.status = Some(
                        t(
                            "Git 창이 바뀌어 바꾸지 않음",
                            "Not changed: the Git pane is no longer there",
                        )
                        .into(),
                    );
                }
                End::AskFolders(_) | End::AskDownload(_) | End::AskRun(_) | End::AskDiscard(_)
                    if self.git_write.late =>
                {
                    let what = match order.verb {
                        Verb::Stage => t("stage하지 않음", "Not staged"),
                        Verb::Unstage => t("stage에서 빼지 않음", "Not unstaged"),
                        Verb::Commit => t("커밋하지 않음", "Not committed"),
                        Verb::Switch => t("전환하지 않음", "Not switched"),
                        Verb::Stash => t("stash하지 않음", "Stash not changed"),
                        Verb::Discard => t("버리지 않음", "Not discarded"),
                        Verb::Push => t("push하지 않음", "Not pushed"),
                        Verb::Fetch => t("받지 않음", "Not fetched"),
                        Verb::Merge => t("합치지 않음", "Not merged"),
                        Verb::Clone => t("clone하지 않음", "Not cloned"),
                    };
                    let mut status = crate::tr!(
                        "{what}: 물을 것이 있는데 다른 창이 열려 있었음. 다시 하세요",
                        "{what}: there was a question, but another window was open. Try again"
                    );
                    if order.commit.is_some() && self.git_write.drafts.contains_key(&top) {
                        status += text_kept();
                    }
                    self.status = Some(status);
                }
                End::AskFolders(folders) => self.ask_git_folders(order, folders),
                End::AskDownload(files) => self.ask_git_download(order, files),
                End::AskDiscard(plan) => self.ask_git_discard(order, *plan),
                End::AskRemote(names) => self.ask_git_remote(order, names),
                End::AskPush(plan) => self.ask_git_push(order, *plan),
                End::AskShare(share) => self.ask_git_share(order, *share),
                End::AskRun(consent) => self.ask_git_run(order, *consent),
                End::Form(ready) => self.open_commit_form(top, *ready),
                End::Sign => {
                    order.set_place(Place::Terminal);
                    self.git_write.sign = Some((order, top));
                }
                _ => {}
            }
            let asked_by = self.git.as_ref().and_then(|p| p.asked_by);
            self.guard_new_question(asked_by.unwrap_or(KeyCode::Null));
            changed = true;
        }
        changed
    }

    /// A question of git that waits while another window is open is not asked
    /// later. (After each key too: one may open and close between two ticks.)
    pub(super) fn git_question_waits(&mut self) {
        let Some((order, top, _)) = &self.git_write.asks else {
            return;
        };
        let elsewhere = !self.git_takes_keys() && is_for(self.git.as_ref(), order, top);
        // (a filter that is typed in the pane, or its menu, is no other window)
        if elsewhere || self.windows_in_the_way() != 0 && !self.git_typing() {
            self.git_write.late = true;
        }
    }

    pub(super) fn signs_waiting(&self) -> bool {
        self.git_write.sign.is_some()
    }

    /// Make the commit that is signed with the terminal: all is looked at
    /// again there, nobody can type anything else meanwhile.
    pub(super) fn signed_work(&mut self, order: Order, top: PathBuf) -> Option<Work> {
        let here = is_for(self.git.as_ref(), &order, &top);
        let Some(work) = self.git_work(&order).filter(|_| here) else {
            let gone = match order.verb {
                Verb::Fetch => t(
                    "Git 창이 바뀌어 받지 않음",
                    "Not fetched: the Git pane is no longer there",
                ),
                Verb::Push => t(
                    "Git 창이 바뀌어 push하지 않음",
                    "Not pushed: the Git pane is no longer there",
                ),
                Verb::Clone => t(
                    "Git 창이 닫혀 clone하지 않음",
                    "Not cloned: the Git pane is no longer there",
                ),
                _ => t(
                    "Git 창이 바뀌어 커밋하지 않음",
                    "Not committed: the Git pane is no longer there",
                ),
            };
            self.status = Some(gone.into());
            return None;
        };
        let interrupted = self.interrupted;
        let title = match order.verb {
            Verb::Fetch => t("git: 받기", "git: fetch"),
            Verb::Push => t("git: push", "git: push"),
            Verb::Clone => "git: clone",
            _ => t("git: 커밋", "git: commit"),
        };
        let work = Work::new(
            order,
            move |order, hands| {
                let mut progress = crate::git_do::Progress::default();
                progress.terminal.clone_from(&hands.terminal);
                // what was typed while all was looked at again is no password
                let discard = Arc::clone(&hands.discard);
                // (the box can be closed meanwhile)
                let boxed = hands.terminal.as_ref().map(|_| Arc::clone(&hands.launcher));
                progress.ready = Some(Box::new(move || {
                    discard();
                    !interrupted() && !boxed.as_ref().is_some_and(|b| b.interrupted())
                }));
                let came = work(order, &progress);
                // what was said there goes with the screen: let it be read
                let well = match &came {
                    End::Committed(made) => made.clean,
                    End::Pushed(done) => done.ill.is_none(),
                    End::Failed { .. } | End::Stopped { .. } => false,
                    _ => true,
                };
                if !well {
                    hands.launcher.wait_key();
                }
                came
            },
            |app, order, end, left| app.signed(order, top, end, left),
        );
        Some(work.titled(title.into()).holding_interrupts())
    }

    /// Git is done with the terminal.
    fn signed(
        &mut self,
        order: Order,
        top: PathBuf,
        end: Option<End>,
        outcome: std::io::Result<()>,
    ) {
        // hdir ends: nothing goes on from here
        let ending = (self.interrupted)() || self.quitting;
        match (outcome, end) {
            (_, Some(mut end)) => {
                if ending
                    && let End::Fetched(done) = &mut end
                    && done.next.take().is_some()
                {
                    end = End::Refused(
                        t(
                            "멈춤: 받았지만 합치지 않음",
                            "Stopped: fetched, but not merged",
                        )
                        .into(),
                    );
                }
                let well = matches!(&end, End::Committed(made) if made.clean)
                    || matches!(&end, End::Pushed(done) if done.ill.is_none())
                    || matches!(&end, End::Fetched(_) | End::Cloned(_));
                let never = not_made(&order);
                let told = self.git_write_ended(order, top, end);
                if ending {
                    // (a question that nobody answers now: not made)
                    let told = told.unwrap_or_else(|| Some(never.into()));
                    self.git_write.last = Some((told, well));
                }
            }
            (Err(e), None) => {
                let why = crate::tr!("터미널 전환 실패: {e}", "Terminal not switched: {e}");
                self.status = Some(why);
            }
            (Ok(_), None) => {}
        }
    }

    /// `None`: there is something to ask first. Else what came of it, or
    /// `Some(None)` where a box says that.
    fn git_write_ended(
        &mut self,
        order: Order,
        top: PathBuf,
        mut end: End,
    ) -> Option<Option<String>> {
        // nobody could answer it there: git is asked again in the box
        if order.was_alone()
            && order.clone.is_none()
            && let End::Failed { said, .. } = &end
            && git_push::wants_an_answer(&said.join("\n"))
        {
            end = End::Sign;
        }
        if matches!(
            end,
            End::AskRun(_)
                | End::AskFolders(_)
                | End::AskDownload(_)
                | End::AskDiscard(_)
                | End::AskRemote(_)
                | End::AskShare(_)
                | End::AskPush(_)
                | End::Form(_)
                | End::Sign
        ) {
            self.git_write.asks = Some((order, top, end));
            self.git_write.late = false;
            return None;
        }
        // the second half of a pull
        if let End::Fetched(done) = &mut end
            && let Some(next) = done.next.take()
        {
            // (it is done for the repository the pane is on)
            if self.git.as_ref().and_then(GitPane::top) == Some(&top) {
                self.start_git_write(Order::merge(next));
                return None;
            }
            end = End::Refused(
                t(
                    "받았지만 합치지 않음: Git 창이 바뀜",
                    "Fetched, but not merged: the Git pane is no longer there",
                )
                .into(),
            );
        }
        let order = &order;
        if let Some(pane) = self.git.as_mut()
            && pane.top() == Some(&top)
        {
            let gone = |d: &Discarded| d.kept.is_none() && d.cut_off == 0 && d.missing.is_empty();
            if matches!(end, End::Done(_)) || matches!(&end, End::Discarded(d) if gone(d)) {
                pane.go_on(order);
            }
            pane.reload();
        }
        // (one that was stopped or failed may have left its folder)
        if order.clone.is_some() && !matches!(end, End::Cloned(_)) {
            self.reload_both();
        }
        if matches!(
            order.verb,
            Verb::Switch | Verb::Stash | Verb::Discard | Verb::Merge
        ) && matches!(
            end,
            End::Switched(_)
                | End::Merged(_)
                | End::Stashed(_)
                | End::Discarded(_)
                | End::Failed { .. }
                | End::Stopped { .. }
                | End::Trouble(_)
        ) {
            // the files of the panels are others now, also when git gave up
            // on the way
            match &end {
                End::Switched(done) => self.follow_removed(None, &done.gone),
                End::Merged(done) => self.follow_removed(None, &done.gone),
                _ => {}
            }
            self.reload_both();
        }
        let mut title = failed_title(order.verb);
        // what the record of failures has in place of what the screen shows
        let mut kept = None;
        let (status, said) = match end {
            End::AskRun(_)
            | End::AskFolders(_)
            | End::AskDownload(_)
            | End::AskDiscard(_)
            | End::AskRemote(_)
            | End::AskShare(_)
            | End::AskPush(_)
            | End::Form(_)
            | End::Sign => return None,
            End::Fetched(done) => (fetched(&done, order), None),
            End::Cloned(done) => {
                self.show_cloned(&top, &done);
                (super::git_clone_glue::cloned(&done), None)
            }
            End::Merged(done) => {
                title = t("pull한 뒤", "After the pull");
                with_ill(title, merged(&done), done.ill, &mut kept)
            }
            End::Pushed(done) => {
                title = t("push한 뒤", "After the push");
                with_ill(title, pushed(&done), done.ill, &mut kept)
            }
            End::Committed(made) => {
                if made.clean || made.ours {
                    self.git_write.drafts.remove(&top);
                }
                let lock = made.lock.as_ref().map(|lock| vec![left_behind(lock)]);
                title = match made.clean || made.ours {
                    true => t("커밋한 뒤", "After the commit"),
                    false => t("커밋을 확인하세요", "Look at the commit"),
                };
                (committed(&made, order), lock)
            }
            End::Done(files) => {
                let what = what(order, files);
                let mut text = match order.verb {
                    Verb::Stage => crate::tr!("stage함: {what}", "Staged: {what}"),
                    _ => {
                        crate::tr!("stage에서 뺌: {what}", "Unstaged: {what}")
                    }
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
            End::Moved(files) if order.verb == Verb::Commit => (
                crate::tr!(
                    "{title}: 폼을 연 뒤 바뀐 것이 있음. c로 다시 보세요: {}",
                    "{title}: changed since the form opened. Look again with c: {}",
                    files.join(", ")
                ),
                None,
            ),
            End::Switched(done) => {
                title = t("전환한 뒤", "After the switch");
                let text = switched(&done);
                with_ill(title, text, done.ill, &mut kept)
            }
            End::Discarded(done) => {
                title = t("버린 뒤", "After discarding");
                let (text, mut said) =
                    with_ill(title, discarded(order, &done), done.ill, &mut kept);
                for (_, why) in done.kept.iter().chain(&done.doubt) {
                    said.get_or_insert_default().push(why.clone());
                }
                if !done.missing.is_empty() {
                    let said = said.get_or_insert_default();
                    said.push(not_back().into());
                    const NAMED: usize = 20;
                    said.extend(done.missing.iter().take(NAMED).map(|n| format!("  {n}")));
                    if let Some(more) = done.missing.len().checked_sub(NAMED).filter(|n| *n > 0) {
                        said.push(crate::tr!("  외 {more}개", "  and {more} more"));
                    }
                }
                (text, said)
            }
            End::Stashed(done) => {
                title = t("stash 뒤", "After the stash");
                if done.conflicts > 0
                    && let Some(pane) = self.git.as_mut().filter(|p| p.top() == Some(&top))
                {
                    pane.choose(0);
                }
                with_ill(title, stashed(order, &done), done.ill, &mut kept)
            }
            End::Moved(names) if order.verb == Verb::Stash => (
                crate::tr!(
                    "{title}: 그 stash가 목록에 없어 다시 읽음: {}",
                    "{title}: that stash is not in the list, which is read again: {}",
                    names.join(", ")
                ),
                None,
            ),
            End::Moved(names) if order.verb == Verb::Switch => (
                crate::tr!(
                    "{title}: 목록을 읽은 뒤 브랜치가 바뀌어 다시 읽음. 보고 다시 누르세요: {}",
                    "{title}: the branch changed since the list was read, which is read again. Look, and press again: {}",
                    names.join(", ")
                ),
                None,
            ),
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
            End::Stopped { .. } if order.verb == Verb::Push => (
                t(
                    "멈춤: push가 됐는지 알 수 없음. 원격을 확인하세요",
                    "Stopped: it is not known whether it was pushed. Look at the remote",
                )
                .into(),
                None,
            ),
            End::Stopped { lock } if order.verb == Verb::Commit => (
                not_made(order).into(),
                lock.map(|lock| vec![left_behind(&lock)]),
            ),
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
        let boxed = said.is_some();
        if let Some(said) = said {
            let failure = crate::fail_box::Failure::new(title, &status, said);
            match kept {
                Some(kept) => {
                    self.tell_failure_as(failure, &to_keep(title, kept));
                }
                None => self.tell_failure(failure),
            }
        }
        let mut status = crate::compare_view::sanitize(&status);
        let told = (!boxed).then(|| status.clone());
        if self.git_write.drafts.contains_key(&top) && order.commit.is_some() {
            status += text_kept();
        }
        self.status = Some(status);
        Some(told)
    }

    fn open_commit_form(&mut self, top: PathBuf, ready: Ready) {
        let Ready { seen, hooks, signs } = ready;
        let draft = self.git_write.drafts.get(&top).cloned();
        let branch = match (&seen.branch, &seen.head) {
            (Some(branch), _) => branch.clone(),
            (None, Some(oid)) => {
                crate::tr!("브랜치 없음 (HEAD {})", "no branch (HEAD {})", oid.short())
            }
            (None, None) => "HEAD".into(),
        };
        let mut form = CommitForm::new(
            draft.unwrap_or_default(),
            branch,
            seen.staged.len(),
            hooks,
            self.mono_ms(),
        );
        form.author = seen.author.clone();
        form.signs = signs;
        form.key = seen.key.as_ref().map(crate::git_write::Key::shown);
        self.status = None;
        self.git_write.form = Some(Open { form, seen, top });
    }

    /// Have the text of the form opened in `$EDITOR`.
    fn edit_commit_text(&mut self) {
        if self.pasted_key_refused() {
            return;
        }
        let Some(open) = self.git_write.form.as_mut() else {
            return;
        };
        let (visual, editor) = &self.editor_vars;
        let queued = text_file(&open.form.draft().message(), &std::env::temp_dir()).and_then(
            |(dir, file)| {
                let argv = editor::editor_argv(visual.as_deref(), editor.as_deref(), &file)?;
                Ok((dir, argv))
            },
        );
        match queued {
            Err(why) => open.form.error = Some(why),
            Ok((dir, argv)) => {
                self.git_write.editing = Some(dir);
                self.pending_edit = Some(EditJob {
                    config: None,
                    argv,
                    panel: self.active,
                    name: TEXT_FILE.into(),
                    listed: false,
                });
            }
        }
    }

    /// Run the editor on the file in `dir`, and take what it saved. (Nothing
    /// of a panel changed: none is read again.)
    pub(super) fn commit_editor_work(
        &mut self,
        dir: crate::temp_copy::Folder,
        argv: Vec<OsString>,
    ) -> Work {
        let work = Work::new(
            dir,
            move |_, hands| (hands.editor)(&argv),
            |app, dir, came, left| app.commit_text_edited(dir, left.map(|()| or_not_run(came))),
        );
        work.holding_interrupts()
    }

    fn commit_text_edited(
        &mut self,
        dir: crate::temp_copy::Folder,
        outcome: std::io::Result<EditResult>,
    ) {
        let now = self.mono_ms();
        let Some(open) = self.git_write.form.as_mut() else {
            return;
        };
        let file = dir.path().join(TEXT_FILE);
        let given = open.form.draft().message();
        let before = Draft::parse(&given).0;
        let mut whole = true;
        let mut note = None;
        let text = match outcome {
            Err(e) => Err(crate::tr!(
                "터미널 복귀 실패: {e}",
                "Terminal restore failed: {e}"
            )),
            // (as with git: an editor that fails takes the text back)
            Ok(Err(why)) => Err(crate::tr!(
                "{why}. 글은 그대로 둠",
                "{why}. The text is as it was"
            )),
            Ok(Ok(())) => read_text(&file).map(|(draft, cut)| {
                whole = !cut;
                if cut {
                    note = Some(t(
                        "64 KiB가 넘어 뒤를 잘랐음",
                        "More than 64 KiB: the end was cut",
                    ));
                } else if draft == before {
                    note = Some(t(
                        "편집기에서 바뀐 것이 없음. 편집기가 바로 돌아왔으면 기다리는 옵션을 주세요 (code --wait)",
                        "Nothing changed in the editor. If it came back at once, give it the option to wait (code --wait)",
                    ));
                }
                draft
            }),
        };
        whole &= text.is_ok();
        open.form.edited(text, now);
        if let Some(note) = note {
            open.form.error = Some(note.into());
        }
        if !crate::temp_copy::is_private(&dir) {
            let said = open.form.error.take();
            let said = said
                .into_iter()
                .chain([crate::temp_copy::open_msg().into()]);
            open.form.error = Some(said.collect::<Vec<_>>().join(" · "));
        }
        // what the form does not have is not thrown away: it may also be in
        // a file that an editor which was killed has beside it
        let same = is_still(&file, given.as_bytes());
        let alone = std::fs::read_dir(dir.path()).is_ok_and(|all| all.count() == 1);
        let kept = (!whole && !(same && alone)).then(|| {
            let why = open.form.error.clone().unwrap_or_default();
            let folder = crate::compare_view::sanitize(&dir.keep().display().to_string());
            let title = t("편집한 글을 남겨 둠", "What was edited is kept");
            // (a box has room for the path, and stays)
            crate::fail_box::Failure::new(title, why, vec![folder])
        });
        let (top, draft) = (open.top.clone(), open.form.draft());
        self.git_write.drafts.insert(top, draft);
        self.status = None;
        if let Some(kept) = kept {
            self.tell_failure(kept);
        }
    }

    pub(super) fn handle_commit_form_key(&mut self, key: KeyEvent) {
        let now = self.mono_ms();
        let burst = self.key_is_pasted();
        let Some(open) = self.git_write.form.as_mut() else {
            return;
        };
        // keys that queued up, or were pasted: this Enter was not meant for it
        let on_text = matches!(open.form.field(), Field::Title | Field::Body);
        if burst && key.code == KeyCode::Enter && !on_text {
            return;
        }
        // a tab in a paste comes as the key: it is text
        if burst && key.code == KeyCode::Tab && on_text {
            let blanks = if open.form.field() == Field::Body {
                4
            } else {
                1
            };
            for _ in 0..blanks {
                open.form.key(KeyCode::Char(' ').into(), now);
            }
            return;
        }
        let event = open.form.key(key, now);
        match event {
            FormEvent::None => return,
            FormEvent::Editor => return self.edit_commit_text(),
            _ => {}
        }
        let Some(Open { form, seen, top }) = self.git_write.form.take() else {
            return;
        };
        // an editor that has not started yet has nowhere to bring the text
        if self.git_write.editing.take().is_some() {
            self.pending_edit = None;
        }
        let draft = form.draft();
        if draft == Draft::default() {
            self.git_write.drafts.remove(&top);
        } else {
            self.git_write.drafts.insert(top.clone(), draft.clone());
        }
        if event == FormEvent::Commit {
            let place = Place::Worker;
            self.start_git_write(Order::commit(Some(Commit { seen, draft, place })));
        } else if self.git_write.drafts.contains_key(&top) {
            let kept = t(
                "커밋하지 않음 · 쓴 글은 c에 남아 있음",
                "Not committed · c has the text you typed",
            );
            self.status = Some(kept.into());
        }
    }

    pub(super) fn ask_git_branch(&mut self, from: &str) {
        let Some(top) = self.git.as_ref().and_then(GitPane::top).cloned() else {
            return;
        };
        let from = crate::dialog::middle(&crate::compare_view::sanitize(from), 24);
        let dialog = Dialog::input(
            t("새 브랜치", "New branch"),
            &crate::tr!("이름 ({from}에서 시작):", "Name (starts at {from}):"),
            "",
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitBranch(top)));
    }

    pub(super) fn ask_git_stash(&mut self, new_files: bool) {
        let Some(top) = self.git.as_ref().and_then(GitPane::top).cloned() else {
            return;
        };
        let dialog = Dialog::input_optional(
            t("stash에 넣기", "Stash the changes"),
            t("메시지 (비워도 됨):", "Message (may be empty):"),
            "",
        );
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitStash(top, new_files)));
    }

    pub(super) fn ask_git_stash_what(&mut self, top: PathBuf, message: String) {
        let text = t(
            "추적 안 하는 파일도 넣을까요? 넣으면 폴더에서 사라지고, 꺼내면 돌아옵니다.",
            "The files that are not tracked too? They leave the folder until the stash is taken out.",
        );
        let options = [
            t("추적하는 파일만", "Tracked only"),
            t("추적 안 하는 파일도", "Untracked too"),
            t("취소", "Cancel"),
        ];
        let dialog = Dialog::choice(
            t("stash에 넣기", "Stash the changes"),
            crate::dialog::wrap_line(text, self.question_width()),
            options.map(String::from).into(),
        );
        self.dialog = Some((dialog, PendingAction::GitStashWhat(top, message)));
    }

    pub(super) fn make_git_stash(&mut self, top: &Path, message: String, untracked: bool) {
        if self
            .git
            .as_ref()
            .and_then(GitPane::top)
            .map(PathBuf::as_path)
            != Some(top)
        {
            return;
        }
        let message = message.trim().to_string();
        self.start_git_write(Order::stash(Act::Push { message, untracked }));
    }

    pub(super) fn ask_git_drop(&mut self, stash: crate::git::Stash) {
        let room = self.question_width();
        let mut message = crate::dialog::wrap_line(
            t(
                "이 stash를 버릴까요? 한동안은 해시로 되살릴 수 있습니다.",
                "Drop this stash? For a while it can be brought back by its hash.",
            ),
            room,
        );
        let what = crate::compare_view::sanitize(&stash.message);
        message.push(crate::dialog::middle(&format!("  {what}"), room));
        message.push(format!("  {}", stash.oid.short()));
        let dialog = Dialog::danger_choice(
            t("stash 버리기", "Drop a stash"),
            message,
            t("버리기", "Drop"),
            t("취소", "Cancel"),
        )
        .reflow();
        self.status = None;
        let order = Order::stash(Act::Drop(stash));
        self.dialog = Some((dialog, PendingAction::GitWrite(Box::new(order))));
    }

    /// The files go to the trash: which, and what else goes with a folder.
    fn ask_git_discard(&mut self, mut order: Order, plan: Plan) {
        let room = self.question_width();
        let shown = |files: &[std::ffi::OsString]| -> Vec<String> {
            files
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect()
        };
        let files = shown(&plan.files);
        // (one line: the window wraps it and never leaves any of it out)
        let mut message = vec![match plan.ignored.len() {
            0 => crate::tr!(
                "파일 {}개의 변경을 버릴까요? 지금 내용은 휴지통으로 갑니다.",
                "Discard the changes of {} files? What they hold now goes to the trash.",
                files.len()
            ),
            n => crate::tr!(
                "파일 {}개의 변경과 git이 무시하는 파일 {n}개를 버릴까요? 지금 내용은 휴지통으로 갑니다.",
                "Discard the changes of {} files, and {n} that git ignores? What they hold now goes to the trash.",
                files.len()
            ),
        }];
        let list = |files: &[String], most: usize, message: &mut Vec<String>| {
            let named = push_names(message, files, room, most);
            if let Some(more) = files.len().checked_sub(named).filter(|n| *n > 0) {
                message.push(crate::tr!("  외 {more}개", "  and {more} more"));
            }
        };
        // (first, as a low screen gives up the last lines)
        if !plan.ignored.is_empty() {
            message.extend(crate::dialog::wrap_line(
                t(
                    "폴더와 함께 가는, git이 무시하는 파일:",
                    "Ignored by git, they go with the folders:",
                ),
                room,
            ));
            list(&shown(&plan.ignored), 3, &mut message);
            message.push(t("버릴 파일:", "The files:").into());
        }
        list(&files, 10, &mut message);
        order.discard = Some(plan);
        let dialog = Dialog::danger_choice(
            t("변경 버리기", "Discard changes"),
            message,
            t("버리기", "Discard"),
            t("취소", "Cancel"),
        )
        .reflow();
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitWrite(Box::new(order))));
    }

    pub(super) fn make_git_branch(&mut self, top: &Path, name: String) {
        if self
            .git
            .as_ref()
            .and_then(GitPane::top)
            .map(PathBuf::as_path)
            != Some(top)
        {
            return;
        }
        self.start_git_write(Order::switch(To::New(name)));
    }

    /// `m`: which of the three to do with the remote.
    pub(super) fn ask_git_talk(&mut self) {
        let room = self.question_width();
        let lines = [
            t(
                "fetch: 받기만 함. 파일과 브랜치는 그대로",
                "fetch: only gets what is there, no file or branch changes",
            ),
            t(
                "pull: 받아서 지금 브랜치에 합침. 갈라졌으면 하지 않음",
                "pull: gets it and goes on to it, not where both sides have commits",
            ),
            t(
                "push: 보내기. 어디로 무엇을 보낼지 먼저 물음",
                "push: sends; it asks first, with what and where to",
            ),
        ];
        let message = lines
            .iter()
            .flat_map(|line| crate::dialog::wrap_line(line, room))
            .collect();
        let buttons = ["fetch(f)", "pull(l)", "push(p)", t("취소", "Cancel")];
        let buttons: Vec<String> = buttons.map(String::from).into();
        let title = t("원격", "Remote");
        let dialog = Dialog::choice_with_default(title, message, buttons, 3);
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitTalk));
    }

    fn ask_git_remote(&mut self, order: Order, names: Vec<String>) {
        let (title, message) = match order.verb {
            Verb::Push => (
                "push",
                t("어느 원격으로 push할까요?", "Push to which remote?"),
            ),
            _ => (
                "fetch",
                t("어느 원격에서 받을까요?", "Fetch from which remote?"),
            ),
        };
        let mut buttons: Vec<String> = names
            .iter()
            .map(|name| crate::compare_view::sanitize(name))
            .collect();
        buttons.push(t("취소", "Cancel").into());
        let message = crate::dialog::wrap_line(message, self.question_width());
        let dialog = Dialog::choice_with_default(title, message, buttons, names.len());
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitRemote(Box::new(order), names)));
    }

    fn ask_git_push(&mut self, mut order: Order, plan: git_push::Plan) {
        let (mut message, commits) = push_question(&plan, self.question_width());
        // the frame, the buttons, the keys, and a blank line before both
        let Some(room) = usize::from(self.term_height).checked_sub(message.len() + 6) else {
            self.status = Some(
                t(
                    "push하지 않음: 터미널이 너무 작아 어디로 가는지 다 보일 수 없음. 창을 키우고 m",
                    "Not pushed: the terminal is too small to show where it would go. Make it bigger, then m",
                )
                .into(),
            );
            return;
        };
        // (one line tells how many are not named)
        let named = match plan.count <= commits.len() && commits.len() <= room {
            true => commits.len(),
            false => commits.len().min(room.saturating_sub(1)),
        };
        message.extend(commits.into_iter().take(named));
        if named > 0
            && let Some(more) = plan.count.checked_sub(named).filter(|n| *n > 0)
        {
            message.push(crate::tr!("  외 {more}개", "  and {more} more"));
        }
        if let Some(push) = order.push.as_mut() {
            push.plan = Some(plan);
        }
        let buttons = vec!["push".to_string(), t("취소", "Cancel").to_string()];
        let mut dialog = Dialog::choice_with_default("push", message, buttons, 1)
            .yes_by_y()
            .guarded(crate::dialog::SETTLE_MS);
        // it opens by itself: a key held or on its way is no answer
        dialog.note_key(self.mono_ms());
        self.status = None;
        let size = (self.term_width, self.term_height);
        self.dialog = Some((dialog, PendingAction::GitPush(Box::new(order), size)));
    }

    /// Before the first fetch from a shared folder of another computer.
    fn ask_git_share(&mut self, mut order: Order, share: Share) {
        let width = self.question_width();
        let clean = crate::compare_view::sanitize;
        let (remote, host) = (clean(&share.remote), clean(&share.host));
        let mut message = Vec::new();
        let what = match order.clone.is_some() {
            true => crate::tr!(
                "다른 컴퓨터 {host}의 공유 폴더에 있는 저장소입니다:",
                "The repository is in a shared folder of another computer, {host}:"
            ),
            false => crate::tr!(
                "원격 {remote}은(는) 다른 컴퓨터 {host}의 공유 폴더입니다:",
                "The remote {remote} is a shared folder of another computer, {host}:"
            ),
        };
        message.extend(crate::dialog::wrap_line(&what, width));
        message.extend(crate::dialog::wrap_exact(
            &format!("  {}", clean(&share.shown)),
            width,
        ));
        for text in [
            t(
                "여기서 받으면 Windows가 내 계정으로 접속해, 그 컴퓨터가 내가 누구인지 알게 됩니다. 아는 컴퓨터일 때만 허용하세요.",
                "To fetch from it Windows logs in with your account, and that computer learns who you are. Allow it only if you know it.",
            ),
            t(
                "허용하면 이 주소는 앞으로 묻지 않습니다.",
                "This address is not asked about again.",
            ),
        ] {
            message.extend(crate::dialog::wrap_line(text, width));
        }
        // the frame, the buttons, the keys, and a blank line before both
        if usize::from(self.term_height) < message.len() + 6 {
            if order.clone.is_some() {
                let why = t(
                    "clone하지 않음: 터미널이 너무 작아 어디에 접속하는지 다 보일 수 없음. 창을 키우고 n",
                    "Not cloned: the terminal is too small to show where it would connect. Make it bigger, then n",
                );
                self.status = Some(why.into());
                return;
            }
            self.status = Some(
                t(
                    "받지 않음: 터미널이 너무 작아 어디에 접속하는지 다 보일 수 없음. 창을 키우고 m",
                    "Not fetched: the terminal is too small to show where it would connect. Make it bigger, then m",
                )
                .into(),
            );
            return;
        }
        let title = t("다른 컴퓨터에 접속", "Connect to another computer");
        let buttons = vec![
            t("접속 허용", "Allow").to_string(),
            t("취소", "Cancel").to_string(),
        ];
        let mut dialog = Dialog::choice_with_default(title, message, buttons, 1)
            .yes_by_y()
            .guarded(crate::dialog::SETTLE_MS);
        // it opens by itself: a key held or on its way is no answer
        dialog.note_key(self.mono_ms());
        order.share = Some(share);
        self.status = None;
        let size = (self.term_width, self.term_height);
        self.dialog = Some((dialog, PendingAction::GitPush(Box::new(order), size)));
    }

    /// Before the first write that would run something of the repository.
    fn ask_git_run(&mut self, mut order: Order, consent: Consent) {
        let room = self.question_width();
        let wrapped = |text: &str| crate::dialog::wrap_line(text, room);
        let mut message = wrapped(match order.verb {
            Verb::Push => t(
                "push하면 git이 이 저장소가 정한 프로그램과 설정을 씁니다. 만든 사람을 믿을 때만 허용하세요.",
                "The push makes git use programs and settings of this repository. Allow it only if you trust who made it.",
            ),
            Verb::Fetch => t(
                "받아 올 때 git이 이 저장소가 정한 프로그램과 설정을 씁니다. 만든 사람을 믿을 때만 허용하세요.",
                "The fetch makes git use programs and settings of this repository. Allow it only if you trust who made it.",
            ),
            _ => t(
                "저장소를 바꾸면 git이 이 저장소에 있는 프로그램을 실행합니다. 만든 사람을 믿을 때만 허용하세요.",
                "Changing it makes git run programs of this repository. Allow it only if you trust who made it.",
            ),
        });
        if consent.with.is_none() {
            message.extend(wrapped(t(
                "허용하면 앞으로 묻지 않고, 아래가 바뀌면 다시 묻습니다. 이것이 부르는 다른 파일은 확인하지 못합니다.",
                "It is not asked again until one of these changes. What they call in turn is not looked at.",
            )));
        }
        if let Some(with) = &consent.with {
            let commit = &with.commit;
            message.extend(wrapped(&crate::tr!(
                "훅 폴더를 저장소가 정했거나 훅이 작업 폴더의 파일이라, 파일이 바뀌면 커밋 {commit}의 훅이 바로 실행될 수 있습니다. 이번 한 번만 허용합니다.",
                "The repository says where the hooks are, or they are files of the work tree: those of commit {commit} may run once the files change. The yes is for this once."
            )));
            match &with.hooks {
                None => message.extend(wrapped(t(
                    "그 커밋에 어떤 훅이 있는지는 미리 알 수 없습니다.",
                    "Which hooks that commit has is not known before.",
                ))),
                Some(hooks) if hooks.is_empty() => message.extend(wrapped(t(
                    "그 커밋의 훅 폴더에는 파일이 없습니다.",
                    "That commit has no files in the hooks folder.",
                ))),
                Some(hooks) => {
                    message.extend(wrapped(&crate::tr!(
                        "{commit}의 훅 폴더에 있는 파일 {}개:",
                        "Files in the hooks folder of {commit} ({}):",
                        hooks.len()
                    )));
                    push_names(&mut message, &[hooks.join(", ")], room, 2);
                }
            }
        }
        // (a low screen gives up the last lines first)
        if !consent.hooks.is_empty() {
            let at = crate::compare_view::sanitize(&consent.hooks_at.to_string_lossy());
            let n = consent.hooks.len();
            let at = crate::dialog::middle(&at, room.saturating_sub(16).max(8));
            // (with the files of another commit there may be others)
            message.extend(wrapped(&match consent.with {
                Some(_) => crate::tr!("지금 훅 {n}개: {at}", "Hooks now ({n}): {at}"),
                None => crate::tr!("훅 {n}개: {at}", "Hooks ({n}): {at}"),
            }));
            let all = [consent.hooks.join(", ")];
            push_names(&mut message, &all, room, 2);
            if order.verb == Verb::Commit {
                message.extend(wrapped(t(
                    "훅은 커밋에 파일을 더하거나 글을 고칠 수 있습니다. 폼에 없던 파일은 커밋한 뒤 알립니다.",
                    "A hook can add files to the commit and change its message. Files that the form did not show are told after it.",
                )));
            }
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
        )
        .reflow();
        match consent.with {
            Some(_) => order.once = Some(consent.seal),
            None => order.run = Some((consent.own, consent.seal)),
        }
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
        )
        .reflow();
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
        )
        .reflow();
        self.status = None;
        self.dialog = Some((dialog, PendingAction::GitWrite(Box::new(order))));
    }

    /// What to say of `text`, which was done as hdir quits; `None`: all is well.
    fn quit_ill(&mut self, title: &str, text: String, ill: Option<End>) -> Option<String> {
        Some(match ill? {
            End::Failed { why, record, .. } => {
                self.record_failure(&to_keep(title, format!("{title}: {record}")));
                after_it(&text, &why)
            }
            End::Locked(lock, _) | End::Stopped { lock: Some(lock) } => {
                format!("{text}. {}", left_behind(&lock))
            }
            End::Trouble(why) => after_it(&text, &why.text()),
            _ => text,
        })
    }

    /// hdir quits: git gets to tidy up. False when it did not in time.
    pub(super) fn quit_git_write(&mut self, end: Instant, err: &mut dyn std::io::Write) -> bool {
        let Some(job) = self.git_write.job.take() else {
            let last = self.git_write.last.take();
            // it was to be made in the terminal next, or after a question
            let asks = self.git_write.asks.take();
            let waits = self.git_write.sign.take().map(|(order, _)| order);
            // (a plan that is only read is no loss)
            let given = |order: &Order| {
                order.commit.is_some()
                    || order.fetch.is_some()
                    || order.merge.is_some()
                    || order.clone.is_some()
                    || order.push.is_some() && !reads(order)
            };
            let waits = waits.or(asks.map(|(order, ..)| order).filter(given));
            let never = waits.map(|order| (Some(not_made(&order).to_string()), false));
            let Some((text, well)) = last.or(never) else {
                return true;
            };
            if let Some(text) = text {
                let _ = writeln!(err, "hdir: {text}");
            }
            return well;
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
            // (only the form was to come)
            _ if reads(&job.order) => return true,
            Some(End::Committed(made)) => {
                if made.clean {
                    let text = crate::compare_view::sanitize(&committed(&made, &job.order));
                    let _ = writeln!(err, "hdir: {text}");
                    return true;
                }
                let text = committed(&made, &job.order);
                match &made.lock {
                    Some(lock) => format!("{text}. {}", left_behind(lock)),
                    None => text,
                }
            }
            Some(End::Stopped { lock: Some(lock) }) if job.order.commit.is_some() => {
                format!("{}. {}", not_made(&job.order), left_behind(&lock))
            }
            // (also when it did not come to git: the text is gone with hdir)
            Some(_) if job.order.commit.is_some() => not_made(&job.order).into(),
            Some(End::Switched(done)) => {
                let title = t("전환한 뒤", "After the switch");
                match self.quit_ill(title, switched(&done), done.ill) {
                    Some(text) => text,
                    None => return true,
                }
            }
            Some(End::Discarded(done)) => {
                let title = t("버린 뒤", "After discarding");
                let well = done.kept.is_none()
                    && done.cut_off == 0
                    && done.missing.is_empty()
                    && done.unseen == 0;
                let text = discarded(&job.order, &done);
                match self.quit_ill(title, text.clone(), done.ill) {
                    Some(text) => text,
                    None if well => return true,
                    None => text,
                }
            }
            Some(End::Stopped { .. }) if job.order.verb == Verb::Push => t(
                "멈춤: push가 됐는지 알 수 없음. 원격을 확인하세요",
                "Stopped: it is not known whether it was pushed. Look at the remote",
            )
            .into(),
            Some(End::Merged(done)) => {
                let title = t("pull한 뒤", "After the pull");
                match self.quit_ill(title, merged(&done), done.ill) {
                    Some(text) => text,
                    None => return true,
                }
            }
            Some(End::Pushed(done)) => {
                let title = t("push한 뒤", "After the push");
                match self.quit_ill(title, pushed(&done), done.ill) {
                    Some(text) => text,
                    None => return true,
                }
            }
            Some(End::Stashed(done)) => {
                let title = t("stash 뒤", "After the stash");
                match self.quit_ill(title, stashed(&job.order, &done), done.ill) {
                    Some(text) => text,
                    None => return true,
                }
            }
            Some(End::Stopped { lock: Some(lock) }) => left_behind(&lock),
            Some(End::Stopped { .. }) if job.order.merge.is_some() => t(
                "pull이 끝나지 않음: 받았지만 합쳐졌는지는 git status와 git log로 확인하세요",
                "The pull did not end well: it was fetched, look with git status and git log whether it was merged",
            )
            .into(),
            Some(_) if job.order.merge.is_some() => not_made(&job.order).into(),
            // (that it was stopped, and what is left of it)
            Some(End::Refused(why)) if job.order.clone.is_some() => why,
            // (it may have come after a part was done)
            Some(End::Trouble(why)) if !matches!(why, crate::git_run::Trouble::Stopped) => {
                format!("{}: {}", failed_title(job.order.verb), why.text())
            }
            Some(_) => return true,
            None if job.order.commit.is_some() => t(
                "git이 제시간에 멈추지 않음: 커밋이 생겼을 수 있으니 git log로 확인하세요. 저장소에 index.lock이 남을 수 있음",
                "git did not stop in time: there may be a commit, look with git log. An index.lock may be left in the repository",
            )
            .into(),
            None if job.order.verb == Verb::Push => t(
                "push가 제시간에 멈추지 않음: 됐는지 원격을 확인하세요",
                "The push did not stop in time: look at the remote whether it is there",
            )
            .into(),
            None if job.order.verb == Verb::Clone => t(
                "git clone이 제시간에 멈추지 않음: 받다 만 폴더가 남을 수 있음",
                "git clone did not stop in time: the unfinished folder may be left",
            )
            .into(),
            None if job.order.verb == Verb::Discard => t(
                "버리는 일이 제시간에 끝나지 않음: 휴지통으로 간 파일이 되돌아오지 않았을 수 있으니 git status와 휴지통을 확인하세요",
                "The discard did not end in time: files may be in the trash and not put back, look at git status and the trash",
            )
            .into(),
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

/// (git's own name for it: editors know how to colour that.)
const TEXT_FILE: &str = "COMMIT_EDITMSG";

/// `text` in a file that only the user may read, in a folder of its own: an
/// editor puts others beside it.
fn text_file(
    text: &str,
    temp: &std::path::Path,
) -> Result<(crate::temp_copy::Folder, PathBuf), String> {
    use std::io::Write as _;
    let made = || {
        let dir = crate::temp_copy::folder(crate::temp_copy::COMMIT, temp)?;
        let path = dir.path().join(TEXT_FILE);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&path)?.write_all(text.as_bytes())?;
        #[cfg(unix)]
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        Ok((dir, path))
    };
    made().map_err(|e: std::io::Error| crate::tr!("임시 파일: {e}", "temporary file: {e}"))
}

/// Open what an editor left: a file, and no link to one.
fn open_text(file: &std::path::Path) -> std::io::Result<std::fs::File> {
    let plain = match crate::platform::open_source(file)? {
        Some(f) if f.metadata()?.is_file() => Some(f),
        _ => None,
    };
    plain.ok_or_else(|| std::io::Error::other(t("보통 파일이 아님", "not a plain file")))
}

/// Is `file` a file, no link, with just `text` in it?
fn is_still(file: &std::path::Path, text: &[u8]) -> bool {
    use std::io::Read as _;
    let mut saved = Vec::new();
    let read = open_text(file).and_then(|f| f.take(text.len() as u64 + 1).read_to_end(&mut saved));
    read.is_ok() && saved == text
}

/// What an editor left in `file`, and whether the end of it is gone.
fn read_text(file: &std::path::Path) -> Result<(Draft, bool), String> {
    use std::io::Read as _;
    // (more than that is cut either way)
    let most = 4 * crate::git_forms::MOST as u64;
    let mut text = Vec::new();
    // (a link would name a file that the text was never in)
    let read = open_text(file).and_then(|f| f.take(most).read_to_end(&mut text));
    read.map_err(|e| {
        crate::tr!(
            "편집한 글을 읽지 못함: {e}",
            "What was edited could not be read: {e}"
        )
    })?;
    let whole = (text.len() as u64) < most;
    match std::str::from_utf8(&text) {
        Ok(text) => Ok(Draft::parse(text)),
        // (cut in the middle of a character)
        Err(e) if !whole && e.error_len().is_none() => Ok(Draft::parse(&String::from_utf8_lossy(
            &text[..e.valid_up_to()],
        ))),
        Err(_) => Err(t(
            "편집한 글이 UTF-8이 아니어서 받지 않음",
            "What was edited is not UTF-8 and was not taken",
        )
        .into()),
    }
}

fn not_made(order: &Order) -> &'static str {
    match order.verb {
        Verb::Push => t("멈춤: push하지 않음", "Stopped: nothing was pushed"),
        Verb::Fetch => t("멈춤: 받지 않음", "Stopped: nothing was fetched"),
        Verb::Clone => t("멈춤: clone하지 않음", "Stopped: not cloned"),
        Verb::Merge => t(
            "멈춤: 받았지만 합치지 않음",
            "Stopped: fetched, but not merged",
        ),
        _ => t("멈춤: 커밋하지 않음", "Stopped: nothing was committed"),
    }
}

/// What to say of a fetch, also of a pull with nothing new.
fn fetched(done: &Fetched, order: &Order) -> String {
    let remote = &done.remote;
    let pull = order.fetch.as_ref().is_some_and(|fetch| fetch.pull);
    match done.behind {
        Some(0) if pull => crate::tr!(
            "이미 최신: {remote}에 새 커밋이 없음",
            "Up to date: nothing new at {remote}"
        ),
        Some(0) => crate::tr!(
            "받음: {remote} · 이 브랜치에 합칠 것 없음",
            "Fetched: {remote} · nothing new for this branch"
        ),
        Some(n) => crate::tr!(
            "받음: {remote} · 이 브랜치에 합칠 커밋 {n}개 (m에서 pull)",
            "Fetched: {remote} · {n} new commits for this branch (m, then pull)"
        ),
        None => crate::tr!("받음: {remote}", "Fetched: {remote}"),
    }
}

fn merged(done: &Merged) -> String {
    let Merged {
        branch,
        name,
        count,
        ..
    } = done;
    crate::tr!(
        "pull함: {branch} ← {name} (커밋 {count}개)",
        "Pulled: {branch} ← {name} ({count} commits)"
    )
}

/// What to say of a push that got somewhere.
fn pushed(done: &Pushed) -> String {
    let Pushed {
        branch,
        remote,
        count,
        ..
    } = done;
    let mut text = match done.done < done.of {
        false if !done.sent => crate::tr!(
            "보낸 것 없음: {remote}에 이미 있음 ({branch})",
            "Nothing was sent: {remote} has it already ({branch})"
        ),
        false => crate::tr!(
            "push함: {branch} → {remote} (커밋 {count}개)",
            "Pushed: {branch} → {remote} ({count} commits)"
        ),
        true => crate::tr!(
            "{remote}의 주소 {}곳 중 {}곳에만 push함: 어디인지는 git의 출력에서 보세요",
            "Pushed to {remote} at only {1} of {0} addresses: what git said tells which",
            done.of,
            done.done
        ),
    };
    match done.follows {
        Some(false) => {
            text += t(
                " · 이 브랜치가 따라갈 원격 브랜치는 적지 못함",
                " · which one the branch follows could not be noted",
            );
        }
        Some(true) => {
            text += &crate::tr!(
                " · 이제 {remote}/{branch}을(를) 따라감",
                " · it follows {remote}/{branch} now"
            );
        }
        None => {}
    }
    text
}

/// The question about `plan` in lines of `width`: what has to be seen, and
/// the commits.
fn push_question(plan: &git_push::Plan, width: usize) -> (Vec<String>, Vec<String>) {
    let mut must = Vec::new();
    let clean = crate::compare_view::sanitize;
    let (branch, remote) = (clean(&plan.branch), clean(&plan.remote));
    let mut say = |text: &str| must.extend(crate::dialog::wrap_line(text, width));
    say(&match plan.old {
        Some(_) => crate::tr!(
            "{branch}의 커밋 {}개를 {remote}(으)로 push할까요?",
            "Push {} commits of {branch} to {remote}?",
            plan.count
        ),
        None => crate::tr!(
            "{remote}에 새 브랜치 {branch}을(를) push할까요? 거기 없는 커밋 {}개.",
            "Push {branch} to {remote} as a new branch? {} commits are not there.",
            plan.count
        ),
    });
    say(&match plan.addresses.len() {
        1 => t("주소:", "The address:").to_string(),
        n => crate::tr!(
            "주소 {n}곳 모두에 보냅니다:",
            "It goes to all of {n} addresses:"
        ),
    });
    for (address, kind) in &plan.addresses {
        // (one that hides nothing is refused before)
        let shown = git_push::without_login(address).unwrap_or_else(|| "?".into());
        must.extend(crate::dialog::wrap_exact(&format!("  {shown}"), width));
        if *kind == git_push::Kind::Folder {
            must.extend(crate::dialog::wrap_line(
                t(
                    "↑ 폴더입니다: 거기 저장소의 훅이 이 컴퓨터에서 실행됩니다.",
                    "↑ A folder: the hooks of that repository run on this computer.",
                ),
                width,
            ));
        }
    }
    let mut say = |text: &str| must.extend(crate::dialog::wrap_line(text, width));
    if plan.elsewhere {
        say(t(
            "받아 오는 주소와 다릅니다.",
            "It is not where fetches come from.",
        ));
    }
    say(t(
        "커밋 수는 원격을 마지막으로 본 때 기준입니다.",
        "The commits are counted by what was last seen of the remote.",
    ));
    if plan.follow {
        say(&crate::tr!(
            "그 뒤 이 브랜치는 {remote}/{branch}을(를) 따라갑니다.",
            "The branch follows {remote}/{branch} after it."
        ));
    }
    let named = plan.commits.iter().map(|commit| {
        let line = format!("  {} {}", commit.oid.short(), clean(&commit.subject));
        crate::ui::fit_width(&line, width).trim_end().to_string()
    });
    (must, named.collect())
}

/// What to say of a commit that is there now, and where it is not what the
/// form showed.
pub(super) fn committed(made: &Made, order: &Order) -> String {
    if !made.clean && made.hash.is_none() {
        return t(
            "멈춤: 커밋이 생겼는지 알 수 없음. git log로 확인하세요",
            "Stopped: it is not known whether there is a commit. Look with git log",
        )
        .into();
    }
    let unread = || t("(해시는 모름)", "(its hash is not known)").to_string();
    let hash = made.hash.clone().unwrap_or_else(unread);
    let mut text = if made.clean {
        crate::tr!("커밋함: {hash}", "Committed: {hash}")
    } else {
        crate::tr!(
            "새 커밋 {hash}이(가) 있지만 git이 정상으로 끝나지 않음. git log로 확인하세요",
            "There is a new commit {hash}, but git did not end well. Look with git log"
        )
    };
    if let Some(files) = made.files {
        text += &crate::tr!(" · 파일 {files}개", " · {files} files");
        let shown = order.commit.as_ref().map(|c| c.seen.staged.len());
        if let Some(shown) = shown.filter(|n| *n != files) {
            text += &crate::tr!(" (폼에서는 {shown}개)", " (the form showed {shown})");
        }
    }
    if !made.more.is_empty() {
        const NAMED: usize = 3;
        let named: Vec<String> = (made.more.iter().take(NAMED))
            .map(|name| crate::dialog::middle(name, 40))
            .collect();
        let named = named.join(", ");
        text += &crate::tr!(" · 폼에 없던 파일: {named}", " · not in the form: {named}");
        if let Some(more) = made.more.len().checked_sub(NAMED).filter(|n| *n > 0) {
            text += &crate::tr!(" 외 {more}개", " and {more} more");
        }
    }
    // (HEAD may also have moved after the commit)
    if let Some(branch) = &made.branch {
        text += &crate::tr!(
            " · 폼과 달리 지금 브랜치는 {branch}",
            " · unlike in the form the branch is now {branch}"
        );
    }
    text
}

/// hdir deletes no lock: another git may be at work.
fn left_behind(lock: &std::path::Path) -> String {
    crate::tr!(
        "잠금 파일: {} (hdir는 지우지 않습니다. 이 저장소에서 도는 git이 없으면 직접 지우세요)",
        "The lock: {} (hdir does not delete it. If no git runs in this repository, delete it yourself)",
        lock.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Closed in a temp folder that is open to all.
    #[cfg(windows)]
    #[test]
    fn the_text_of_a_commit_is_closed_to_others() {
        use crate::platform::test_lets_everyone_in as everyone;
        let (_t, temp) = crate::temp_copy::tests::open_temp();
        let (dir, file) = super::text_file("한글 'text'", &temp).unwrap();
        assert!(!everyone(dir.path()) && !everyone(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "한글 'text'");
        let path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists());
    }

    /// Not said where the terminal is git's, nor of one that is quick.
    #[test]
    fn a_git_alone_for_long_may_wait_for_a_password() {
        let long = Duration::from_secs(10);
        assert!(may_wait(true, long).contains("비밀번호"));
        assert_eq!(may_wait(true, long - Duration::from_millis(1)), "");
        assert_eq!(may_wait(false, long * 9), "");
    }
}
