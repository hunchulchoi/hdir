//! Making a commit from the Git pane (HDIR-329 2b, `docs/git.md` §5): what
//! is staged is read for the form, and again right before git runs. The rest
//! of the way (hooks asked about, the lock, stopping, what is told of a
//! failure) is that of [`crate::git_do`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git::{self, Change, Oid, Section, Status};
use crate::git_do::{Allowed, End, Order, Progress, Ran, Writer, locked, not_done};
use crate::git_forms::Draft;
use crate::git_run::{Doing, PLAIN, Reader, Repo, Stop, Trouble, WIDE};
use crate::git_write::{self, Commands};
use crate::i18n::t;
use crate::temp_copy;

/// What a commit would hold and where it would go, as the form showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub branch: Option<String>,
    pub head: Option<Oid>,
    /// With the modes and hashes.
    pub staged: Vec<Change>,
    /// `name <mail>`; `None`: git knows no name, and will say so.
    pub author: Option<String>,
    /// The repository's own choice of the key that signs.
    pub key: Option<git_write::Key>,
}

/// For the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub seen: Seen,
    /// The hooks git runs for a commit, the user's own too.
    pub hooks: Vec<String>,
    /// It gets a signature.
    pub signs: bool,
}

/// Where git runs. A program that signs may ask for a password, and opens
/// the terminal by itself for that.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Place {
    /// On a worker; with a signature [`End::Sign`] comes instead.
    #[default]
    Worker,
    /// On a worker, where it ends if it has something to ask: the window's
    /// box does not open for a push that asks nothing.
    NoTerminal,
    /// git has a terminal: hdir's own, whose screen is down, or the box.
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub seen: Seen,
    pub draft: Draft,
    pub place: Place,
}

/// There is a commit that was not there before, or there may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    /// `None`: it is not known, and when not `clean` neither is whether there
    /// is a commit.
    pub hash: Option<String>,
    /// With those a hook added.
    pub files: Option<usize>,
    /// Those of them that the form did not show.
    pub more: Vec<String>,
    /// The branch HEAD is on now, when that is not the one of the form.
    pub branch: Option<String>,
    /// git ended well. Else it may be the commit of another terminal.
    pub clean: bool,
    /// Its title and its parent are those that were asked for.
    pub ours: bool,
    /// git left it behind.
    pub lock: Option<PathBuf>,
}

/// HEAD after git ran.
struct Now {
    oid: Oid,
    branch: Option<String>,
    parent: Option<Oid>,
    title: String,
}

enum Head {
    At(Now),
    /// No commit yet.
    Unborn,
    /// It could not be read.
    Unknown,
}

/// `before`: HEAD before git ran. (Short reads: when hdir quits it waits for
/// this only a moment.)
fn head(reader: &Reader, repo: &Repo, before: Option<&Oid>) -> Head {
    match reader.ok(&git::head_args(&repo.top), PLAIN, &|| false) {
        Ok(done) => now(reader, repo, &done.out).map_or(Head::Unknown, Head::At),
        // git answered, and that is what it says before the first commit
        Err(Trouble::Failed(_)) if before.is_none() => Head::Unborn,
        Err(_) => Head::Unknown,
    }
}

/// `out`: the answer to [`git::head_args`].
fn now(reader: &Reader, repo: &Repo, out: &[u8]) -> Option<Now> {
    let mut lines = out.split(|b| *b == b'\n');
    let oid = Oid::parse(lines.next()?)?;
    let branch = lines.next()?.strip_prefix(b"refs/heads/");
    let done = reader.ok(&git::commit_args(&repo.top, &oid), PLAIN, &|| false);
    let text = done.ok()?.out;
    let mut lines = text.split(|b| *b == b'\n');
    let mut parent = None;
    // (a blank line ends the head)
    for line in lines.by_ref().take_while(|l| !l.is_empty()) {
        if let Some(oid) = line.strip_prefix(b"parent ") {
            parent = parent.or(Oid::parse(oid));
        }
    }
    let title = lines.next().unwrap_or_default();
    Some(Now {
        oid,
        branch: branch.map(|b| String::from_utf8_lossy(b).into_owned()),
        parent,
        title: String::from_utf8_lossy(title).into_owned(),
    })
}

impl Seen {
    /// `staged`: all of it, also what `status` left out as not downloaded.
    /// `Err`: why hdir does not commit this.
    fn of(status: Status, staged: Vec<Change>, cut: bool) -> Result<Seen, String> {
        if cut {
            return Err(t(
                "변경 목록이 너무 길어 무엇을 커밋하는지 다 볼 수 없습니다. 터미널에서 하세요",
                "The list of changes is too long to see all that is committed. Use a terminal",
            )
            .into());
        }
        let conflict = status.items.iter().any(|i| i.section == Section::Conflict);
        if conflict || staged.iter().any(|c| c.letter == 'U') {
            return Err(t("충돌이 남아 있음", "There are conflicts left").into());
        }
        if staged.is_empty() {
            return Err(t(
                "stage된 파일이 없음 (파일에서 t)",
                "Nothing is staged (t on a file)",
            )
            .into());
        }
        Ok(Seen {
            branch: status.branch,
            head: status.head,
            staged,
            author: None,
            key: None,
        })
    }

    /// What is no longer as it was; nothing: all is.
    fn moved(&self, now: &Seen) -> Vec<String> {
        let mut moved = Vec::new();
        if self.branch != now.branch || self.head != now.head {
            moved.push(t("브랜치나 HEAD", "the branch or HEAD").into());
        }
        let gone = self.staged.iter().filter(|c| !now.staged.contains(c));
        let new = now.staged.iter().filter(|c| !self.staged.contains(c));
        if self.author != now.author {
            moved.push(t("작성자", "the author").into());
        }
        if self.key != now.key {
            moved.push(t("서명 열쇠", "the key to sign with").into());
        }
        for change in gone.chain(new) {
            let name = crate::compare_view::sanitize(&change.path.to_string_lossy());
            if !moved.contains(&name) {
                moved.push(name);
            }
        }
        moved
    }
}

/// Who git takes for the author, without the time.
fn author(reader: &Reader, repo: &Repo, stop: Stop) -> Result<Option<String>, Trouble> {
    let done = match reader.ok(&git::author_args(&repo.top), PLAIN, stop) {
        Err(Trouble::Failed(_)) => return Ok(None),
        done => done?,
    };
    let text = String::from_utf8_lossy(&done.out);
    Ok(text.rfind('>').map(|end| text[..=end].to_string()))
}

/// Why no commit is made in the middle of `doing`: it would end or go on
/// with that (measured), with another message than git has ready.
fn in_the_middle(doing: Doing) -> Option<String> {
    if doing == Doing::Bisect {
        return None;
    }
    let what = doing_name(doing);
    Some(crate::tr!(
        "{what} 중에는 커밋하지 않습니다. 터미널에서 이어서 하세요",
        "No commit in the middle of {what}. Go on with it in a terminal"
    ))
}

/// For "in the middle of …".
pub(crate) fn doing_name(doing: Doing) -> &'static str {
    match doing {
        Doing::Merge => t("병합", "a merge"),
        Doing::Rebase => "rebase",
        Doing::CherryPick => "cherry-pick",
        Doing::Revert => "revert",
        Doing::Bisect => "bisect",
    }
}

/// `#` is a character of the message, whatever the settings say. As with
/// `git commit -F` blanks at the end of a line go, and of blank lines one
/// stays.
fn args(top: &Path, message: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), top.into()];
    args.extend(
        [
            "-c",
            "i18n.commitEncoding=UTF-8",
            // (with it a line in the message can end the message)
            "-c",
            "commit.verbose=false",
            "commit",
            "-q",
            "--cleanup=whitespace",
            "-F",
        ]
        .map(OsString::from),
    );
    args.push(message.into());
    args
}

impl Writer {
    /// Without `order.commit`: what the form is to show.
    pub(crate) fn try_commit(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        if let Some(why) = repo.doing().and_then(in_the_middle) {
            return Ok(End::Refused(why));
        }
        let (status, left_out) = reader.status(repo, stop)?;
        let staged = reader.ok(&git::staged_args(&repo.top), WIDE, stop)?;
        let cut = staged.truncated;
        let mut seen = match Seen::of(status, git::parse_changes(&staged.out, cut), cut) {
            Ok(seen) => seen,
            Err(why) => return Ok(End::Refused(why)),
        };
        seen.author = author(reader, repo, stop)?;
        let (hooks, signs, key) = git_write::for_a_commit(reader, repo, stop)?;
        seen.key = key;
        let Some(commit) = &order.commit else {
            return Ok(End::Form(Box::new(Ready { seen, hooks, signs })));
        };
        let moved = commit.seen.moved(&seen);
        if !moved.is_empty() {
            return Ok(End::Moved(moved));
        }
        // (it reads the files whose time changed)
        if left_out > order.downloads {
            return Ok(End::AskDownload(left_out));
        }
        let (consent, commands) = git_write::judge(reader, repo, stop)?;
        if let Some(consent) = consent
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        if let Some(key) = &seen.key
            && let Some(why) = key.no_file(reader, repo, stop)?
        {
            return Ok(End::Refused(why));
        }
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock) {
            return Ok(end);
        }
        if signs && commit.place == Place::Worker {
            return Ok(End::Sign);
        }
        // (only the user may read or change it, and `ps` does not show it)
        let text = commit.draft.message();
        let file = temp_copy::file(temp_copy::COMMIT, &self.temp, text.as_bytes());
        let file =
            file.map_err(|e| Trouble::Failed(crate::tr!("임시 파일: {e}", "temporary file: {e}")))?;
        let args = args(&repo.top, &file);
        let ran = match commit.place {
            Place::Terminal => self.run_in_terminal(&args, progress),
            _ => self.run(&args, progress),
        };
        drop(file);
        Ok(after(reader, repo, commit, ran?, &commands))
    }
}

/// What came of `commit`. The hooks after it run when the commit is made:
/// only HEAD tells.
fn after(
    reader: &Reader,
    repo: &Repo,
    Commit { seen, draft, .. }: &Commit,
    ran: Ran,
    commands: &Commands,
) -> End {
    let lock = repo.own.join("index.lock");
    let clean = ran.code == Some(0);
    let head = head(reader, repo, seen.head.as_ref());
    let unknown = matches!(head, Head::Unknown);
    let new = match head {
        Head::At(now) if Some(&now.oid) != seen.head.as_ref() => Some(now),
        _ => None,
    };
    let follows = new.as_ref().is_some_and(|n| n.parent == seen.head);
    // (another terminal can commit while a hook runs here)
    let message = draft.message();
    let title = message.lines().next().unwrap_or_default().trim_end();
    let ours = follows && new.as_ref().is_some_and(|n| n.title == title);
    if clean || ours || (ran.stopped && (new.is_some() || unknown)) {
        // (one that came after this one is not it)
        let its = new.as_ref().filter(|_| follows);
        // a hook may have added files, or somebody else while it ran
        let files = its.filter(|_| clean).and_then(|new| {
            let args = git::changes_args(&repo.top, seen.head.as_ref(), &new.oid);
            let done = reader.ok(&args, PLAIN, &|| false).ok()?;
            (!done.truncated).then(|| git::parse_changes(&done.out, false))
        });
        let shown = |f: &&Change| seen.staged.iter().any(|s| s.path == f.path);
        let more = files.iter().flatten().filter(|f| !shown(f));
        let branch = its.filter(|n| n.branch != seen.branch);
        let left = !clean && lock.symlink_metadata().is_ok();
        let hash = its.or(new.as_ref().filter(|_| !clean));
        return End::Committed(Box::new(Made {
            hash: hash.map(|new| new.oid.short().to_string()),
            files: files.as_ref().map(Vec::len),
            more: more.map(|f| f.path.to_string_lossy().into()).collect(),
            branch: branch.map(|n| n.branch.clone().unwrap_or_else(|| "HEAD".into())),
            clean,
            ours,
            lock: left.then_some(lock),
        }));
    }
    let mut end = not_done(&lock, ran, commands);
    if let End::Failed { why, .. } = &mut end {
        if let Some(new) = new {
            // (a hook can change the title of this one)
            *why += &crate::tr!(
                " · 그 사이 새 커밋 {}이(가) 생김: 이 커밋인지 다른 터미널의 것인지 git log로 확인하세요",
                " · there is a new commit {}: look with git log whether it is this one or that of another terminal",
                new.oid.short()
            );
        } else if unknown {
            *why += t(
                " · 커밋이 생겼는지 알 수 없음: git log로 확인하세요",
                " · it is not known whether there is a commit: look with git log",
            );
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::Limits;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::gitstat::RunError;
    use crate::gitstat::testgit::{alone, git};
    use std::time::Duration;

    fn ask(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.envs(alone()).arg("-C").arg(dir);
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
        let out = cmd.args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn carry(dir: &Path, order: &Order, yes: bool) -> End {
        let r = reader();
        Writer::alone(Duration::from_secs(20)).carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            &|_| yes,
            &Progress::default(),
        )
    }

    fn ready(dir: &Path) -> Ready {
        match carry(dir, &Order::commit(None), true) {
            End::Form(ready) => *ready,
            end => panic!("{end:?}"),
        }
    }

    fn order(dir: &Path, title: &str, body: &str) -> Order {
        let draft = Draft {
            title: title.into(),
            body: body.into(),
        };
        let seen = ready(dir).seen;
        let place = Place::default();
        Order::commit(Some(Commit { seen, draft, place }))
    }

    fn made(end: End) -> Made {
        match end {
            End::Committed(made) => *made,
            end => panic!("{end:?}"),
        }
    }

    fn hook(dir: &Path, name: &str, text: &str) {
        let name = format!(".git/hooks/{name}");
        write(dir, &name, &format!("#!/bin/sh\n{text}\n"));
        #[cfg(unix)]
        crate::testutil::make_script(&dir.join(name));
    }

    /// `a` changed and staged; the user who commits is set.
    fn staged() -> Option<tempfile::TempDir> {
        let tmp = repo()?;
        let d = tmp.path();
        git(d, &["config", "user.name", "t"]);
        git(d, &["config", "user.email", "t@t"]);
        write(d, "a", "1\n");
        write(d, "b", "1\n");
        commit_all(d, "one");
        write(d, "a", "22\n");
        write(d, "b", "22\n");
        git(d, &["add", "a"]);
        Some(tmp)
    }

    /// Git reads the message while its folder is held, in a temp folder that
    /// is open to all; also git with a console of its own.
    #[cfg(windows)]
    #[test]
    fn git_commits_a_message_that_nobody_else_can_change() {
        use std::os::windows::process::CommandExt;
        let (_t, temp) = crate::temp_copy::tests::open_temp();
        let writer = Writer {
            temp: temp.clone(),
            ..Writer::alone(Duration::from_secs(20))
        };
        for place in [Place::Terminal, Place::Worker] {
            let Some(tmp) = staged() else { return };
            let d = tmp.path();
            let mut o = order(d, "제목 'q'", "본문");
            o.commit.as_mut().unwrap().place = place;
            let seen = std::sync::Arc::new(std::sync::Mutex::new(0));
            let to = seen.clone();
            let terminal = move |argv: Vec<OsString>, set: &[(OsString, OsString)], _: &[&str]| {
                crate::temp_copy::tests::assert_closed(Path::new(argv.last().unwrap()));
                *to.lock().unwrap() += 1;
                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]).envs(set.iter().cloned());
                // (CREATE_NO_WINDOW: a console other than that of the tests)
                let out = cmd.creation_flags(0x0800_0000).output().unwrap();
                Ok::<_, String>(out.status.code())
            };
            let progress = Progress {
                terminal: Some(std::sync::Arc::new(terminal)),
                ..Progress::default()
            };
            let r = reader();
            let made = made(writer.carry_out(
                &r,
                &|stop| r.open(d, &|_| true, stop),
                &o,
                &|_| true,
                &progress,
            ));
            assert!(made.clean);
            assert_eq!(*seen.lock().unwrap(), usize::from(place == Place::Terminal));
            assert_eq!(ask(d, &["log", "-1", "--format=%s|%b"]), "제목 'q'|본문");
            assert_eq!(temp.read_dir().unwrap().count(), 1, "the probe");
        }
    }

    #[test]
    fn what_is_staged_is_committed_with_the_message_as_it_was_typed() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        // (git would take `#` lines out)
        git(d, &["config", "commit.cleanup", "strip"]);
        git(d, &["config", "commit.verbose", "true"]);
        git(d, &["config", "i18n.commitEncoding", "EUC-KR"]);
        let seen = ready(d).seen;
        assert_eq!(seen.branch.as_deref(), Some("main"));
        assert_eq!(seen.staged.len(), 1);
        let end = carry(
            d,
            &order(
                d,
                "제목 '\"",
                "본문\n# ------------------------ >8 ------------------------\n# 해시",
            ),
            true,
        );
        let hash = Some(ask(d, &["rev-parse", "HEAD"])[..7].to_string());
        let files = Some(1);
        assert_eq!(
            end,
            End::Committed(Box::new(Made {
                hash,
                files,
                more: Vec::new(),
                branch: None,
                clean: true,
                ours: true,
                lock: None,
            }))
        );
        // (`log` would write in it)
        git(d, &["config", "--unset", "i18n.commitEncoding"]);
        assert_eq!(
            ask(d, &["log", "-1", "--format=%B"]),
            "제목 '\"\n\n본문\n# ------------------------ >8 ------------------------\n# 해시"
        );
        assert!(!ask(d, &["cat-file", "commit", "HEAD"]).contains("encoding"));
        assert_eq!(ask(d, &["status", "--short"]), " M b");
    }

    #[test]
    fn the_first_commit_and_one_on_no_branch() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        git(d, &["config", "user.name", "t"]);
        git(d, &["config", "user.email", "t@t"]);
        write(d, "a", "1\n");
        git(d, &["add", "a"]);
        assert_eq!(ready(d).seen.head, None);
        let end = carry(d, &order(d, "first", ""), true);
        assert_eq!(made(end).files, Some(1));
        git(d, &["checkout", "-q", "--detach"]);
        write(d, "a", "22\n");
        git(d, &["add", "a"]);
        assert_eq!(ready(d).seen.branch, None);
        let end = carry(d, &order(d, "second", ""), true);
        assert!(made(end).clean);
        assert_eq!(ask(d, &["log", "--format=%s"]), "second\nfirst");
    }

    /// Each of these as another terminal does it while the form is open.
    #[test]
    fn what_changed_since_the_form_opened_is_not_committed() {
        type Change = fn(&Path);
        let all: [(&str, Change); 4] = [
            // another file, the same file with another content
            ("b", |d| git(d, &["add", "b"])),
            ("a", |d| {
                write(d, "a", "333\n");
                git(d, &["add", "a"]);
            }),
            ("a", |d| git(d, &["update-index", "--chmod=+x", "a"])),
            // the same change on another branch
            ("HEAD", |d| git(d, &["switch", "-q", "-c", "other"])),
        ];
        for (named, change) in all {
            let Some(tmp) = staged() else { return };
            let d = tmp.path();
            let o = order(d, "t", "");
            change(d);
            let End::Moved(moved) = carry(d, &o, true) else {
                panic!("{named}");
            };
            assert!(moved.len() == 1 && moved[0].contains(named), "{moved:?}");
            assert_eq!(ask(d, &["log", "--format=%s"]), "one");
        }
    }

    /// Each of the two alone.
    #[test]
    fn a_new_head_and_a_file_taken_out_are_noticed() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        git(d, &["add", "b"]);
        let o = order(d, "t", "");
        git(d, &["reset", "-q", "--", "b"]);
        assert_eq!(carry(d, &o, true), End::Moved(vec!["b".into()]));
        // the same branch, and the same files staged
        let o = order(d, "t", "");
        let tree = ask(d, &["rev-parse", "HEAD^{tree}"]);
        let two = ask(d, &["commit-tree", &tree, "-p", "HEAD", "-m", "two"]);
        git(d, &["update-ref", "HEAD", &two]);
        let End::Moved(moved) = carry(d, &o, true) else {
            panic!("not noticed");
        };
        assert!(moved.len() == 1 && moved[0].contains("HEAD"), "{moved:?}");
        assert_eq!(ask(d, &["log", "--format=%s"]), "two\none");
    }

    #[test]
    fn nothing_staged_and_a_merge_are_refused() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let refused = |want: &str| {
            let end = carry(d, &Order::commit(None), true);
            let End::Refused(why) = end else {
                panic!("{want}: {end:?}");
            };
            assert!(why.contains(want), "{want}: {why}");
        };
        for (file, want) in [
            ("MERGE_HEAD", "병합"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
        ] {
            let head = ask(d, &["rev-parse", "HEAD"]);
            write(d, &format!(".git/{file}"), &format!("{head}\n"));
            refused(want);
            std::fs::remove_file(d.join(".git").join(file)).unwrap();
        }
        std::fs::create_dir(d.join(".git/rebase-merge")).unwrap();
        refused("rebase");
        std::fs::remove_dir(d.join(".git/rebase-merge")).unwrap();
        git(d, &["reset", "-q"]);
        refused("stage된 파일이 없음");
    }

    #[test]
    fn whether_it_is_signed_is_read_as_git_does() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        assert!(!ready(d).signs);
        for (value, on) in [
            ("true", true),
            ("yes", true),
            ("1", true),
            ("0x1", true),
            ("", false),
            ("0", false),
            ("no", false),
            ("false", false),
        ] {
            git(d, &["config", "commit.gpgsign", value]);
            assert_eq!(ready(d).signs, on, "{value:?}");
        }
    }

    /// Nothing is signed on a worker where there is a terminal; what the
    /// repository names for it is asked about before that.
    #[test]
    fn a_signature_waits_for_the_terminal_and_its_programs_for_a_yes() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        git(d, &["config", "commit.gpgsign", "true"]);
        let mut o = order(d, "t", "");
        assert_eq!(carry(d, &o, false), End::Sign);
        // what names no program is not asked about
        git(d, &["config", "gpg.format", "ssh"]);
        write(d, ".git/id.pub", "x");
        git(d, &["config", "user.signingKey", ".git/id.pub"]);
        o = order(d, "t", "");
        assert_eq!(carry(d, &o, false), End::Sign);
        #[cfg(windows)]
        {
            git(
                d,
                &["config", "user.signingKey", "//server.invalid/x/id.pub"],
            );
            o = order(d, "t", "");
            assert!(matches!(carry(d, &o, false), End::AskRun(_)));
        }
        git(d, &["config", "--unset", "user.signingKey"]);
        git(d, &["config", "--unset", "gpg.format"]);
        o = order(d, "t", "");
        for key in [
            "gpg.program",
            "gpg.openpgp.program",
            "gpg.ssh.program",
            "gpg.x509.program",
            "gpg.ssh.defaultKeyCommand",
        ] {
            git(d, &["config", key, "false"]);
            for place in [Place::Worker, Place::NoTerminal, Place::Terminal] {
                o.commit.as_mut().unwrap().place = place;
                assert!(matches!(carry(d, &o, false), End::AskRun(_)), "{key}");
            }
            git(d, &["config", "--unset", key]);
        }
        assert_eq!(ask(d, &["log", "--format=%s"]), "one");
    }

    /// The user's own key is no news; what the repository chose is told, and
    /// another one since the form is noticed.
    #[test]
    fn a_key_that_the_repository_chose_is_told() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let key = |r: &Reader| {
            let repo = r.open(d, &|_| true, &|| false).unwrap();
            let (_, _, key) = git_write::for_a_commit(r, &repo, &|| false).unwrap();
            key.map(|k| k.shown())
        };
        let mine = tempfile::tempdir().unwrap();
        let places = mine.path().join("config");
        std::fs::write(&places, "[user]\n\tsigningKey = mine\n").unwrap();
        let r = crate::git_run::testrepo::reader_with(&places);
        git(d, &["config", "commit.gpgsign", "true"]);
        assert_eq!(key(&r), None);
        let before = order(d, "t", "");
        git(d, &["config", "user.signingKey", "theirs"]);
        assert_eq!(key(&r).as_deref(), Some("theirs"));
        match carry(d, &before, true) {
            End::Moved(what) => assert_eq!(what, ["서명 열쇠"]),
            end => panic!("{end:?}"),
        }
        git(d, &["config", "extensions.worktreeConfig", "true"]);
        git(d, &["config", "--worktree", "user.signingKey", "this tree"]);
        assert_eq!(key(&r).as_deref(), Some("this tree"));
        for (value, want) in [
            (
                "key::ssh-ed25519 AAAAC3Nz12345678 me@x",
                "key::ssh-ed25519 …12345678",
            ),
            ("ssh-rsa AAAAB3Nz12345678", "ssh-rsa …12345678"),
        ] {
            git(d, &["config", "--worktree", "user.signingKey", value]);
            assert_eq!(key(&r).as_deref(), Some(want));
        }
        // it does not matter where nothing is signed
        git(d, &["config", "commit.gpgsign", "false"]);
        assert_eq!(key(&r), None);
    }

    #[test]
    fn a_key_that_is_no_file_is_refused_before_anything_runs() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        git(d, &["config", "commit.gpgsign", "true"]);
        write(d, ".git/keys/id.pub", "x");
        let mut all = vec![
            (".git/keys/id.pub", true),
            (".git/keys", false),
            (".git/gone", false),
            ("~/hdir-has-no-such-key", false),
            ("key::ssh-ed25519 AAAA", true),
        ];
        #[cfg(unix)]
        {
            let fifo = std::ffi::CString::new(d.join(".git/fifo").to_str().unwrap()).unwrap();
            // SAFETY: a path that ends in NUL.
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            all.push((".git/fifo", false));
        }
        let whole = d.join(".git/keys/id.pub");
        all.push((whole.to_str().unwrap(), true));
        for (key, good) in all {
            git(d, &["config", "gpg.format", "ssh"]);
            git(d, &["config", "user.signingKey", key]);
            let mut o = order(d, "t", "");
            let end = carry(d, &o, true);
            if good {
                assert_eq!(end, End::Sign, "{key}");
                continue;
            }
            for place in [Place::Worker, Place::NoTerminal, Place::Terminal] {
                o.commit.as_mut().unwrap().place = place;
                match carry(d, &o, true) {
                    End::Refused(why) => assert!(why.contains(key), "{why}"),
                    end => panic!("{key}: {end:?}"),
                }
            }
            // gpg has a name there, no file
            git(d, &["config", "gpg.format", "openpgp"]);
            assert_eq!(carry(d, &order(d, "t", ""), true), End::Sign, "{key}");
        }
        // (git before 2.34 stops at `ssh`, whatever it is to do)
        git(d, &["config", "gpg.format", "openpgp"]);
        assert_eq!(ask(d, &["log", "--format=%s"]), "one");
    }

    #[test]
    fn hooks_are_named_and_asked_about_and_may_change_the_commit() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        hook(d, "pre-commit", "echo z > z; git add z");
        hook(d, "commit-msg", "echo added >> \"$1\"");
        hook(d, "pre-push", "exit 1");
        assert_eq!(ready(d).hooks, ["commit-msg", "pre-commit"]);
        let o = order(d, "t", "");
        assert!(matches!(carry(d, &o, false), End::AskRun(_)));
        assert_eq!(ask(d, &["log", "--format=%s"]), "one");
        let end = carry(d, &o, true);
        // (two files: the form said one)
        let end = made(end);
        assert_eq!((end.files, end.branch), (Some(2), None));
        assert_eq!(end.more, ["z"]);
        assert!(ask(d, &["log", "-1", "--format=%B"]).contains("added"));
    }

    #[test]
    fn a_hook_that_says_no_leaves_all_as_it_was() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        hook(d, "pre-commit", "echo 'TOKEN=abc is wrong' >&2; exit 1");
        let end = carry(d, &order(d, "t", ""), true);
        let End::Failed { why, said, record } = end else {
            panic!("{end:?}");
        };
        assert!(why.contains("is wrong"), "{why}");
        assert_eq!(said, ["TOKEN=abc is wrong"]);
        assert!(!record.contains("TOKEN"), "{record}");
        assert_eq!(ask(d, &["log", "--format=%s"]), "one");
        assert_eq!(ask(d, &["status", "--short"]), "M  a\n M b");
    }

    /// The commit is there when the hook after it is stopped.
    #[cfg(unix)]
    #[test]
    fn a_commit_that_was_made_is_told_also_when_git_was_ended() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        hook(d, "post-commit", "kill -9 $PPID");
        let end = carry(d, &order(d, "t", ""), true);
        let made = made(end);
        assert!(!made.clean && made.ours);
        assert_eq!(made.hash.unwrap(), ask(d, &["rev-parse", "HEAD"])[..7]);
    }

    /// git holds no lock while the hook runs (measured). The hook does what
    /// another terminal would do then.
    #[test]
    fn the_commit_of_another_terminal_is_not_taken_for_this_one() {
        // another title; and the same one, but not on what the form showed
        for (titles, log) in [
            (&["theirs"][..], "theirs\none"),
            (&["theirs", "mine"][..], "mine\ntheirs\none"),
        ] {
            let Some(tmp) = staged() else { return };
            let d = tmp.path();
            let commit = |t: &&str| format!("git commit -q --no-verify --allow-empty -m {t}; ");
            let other: String = titles.iter().map(commit).collect();
            hook(d, "pre-commit", &(other + "echo 'not so' >&2; exit 1"));
            let end = carry(d, &order(d, "mine", ""), true);
            let End::Failed { why, .. } = end else {
                panic!("{end:?}");
            };
            assert!(why.contains("not so"), "{why}");
            let head = &ask(d, &["rev-parse", "HEAD"])[..7];
            assert!(why.contains(head), "{why}");
            assert_eq!(ask(d, &["log", "--format=%s"]), log);
        }
    }

    /// One that a hook makes after this one is not told as this one.
    #[test]
    fn a_later_commit_is_not_taken_for_this_one() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let later = "[ -n \"$LATER\" ] || LATER=1 git commit -q --no-verify --allow-empty -m later";
        hook(d, "post-commit", later);
        let made = made(carry(d, &order(d, "mine", ""), true));
        assert_eq!(ask(d, &["log", "--format=%s"]), "later\nmine\none");
        assert!(made.clean && !made.ours);
        assert_eq!((made.hash, made.files, made.branch), (None, None, None));
    }

    /// Whether there is a commit is not claimed when HEAD cannot be read,
    /// also where there was none before.
    #[test]
    fn a_head_that_cannot_be_read_is_told() {
        for first in [false, true] {
            let Some(tmp) = staged() else { return };
            let d = tmp.path();
            if first {
                git(d, &["update-ref", "-d", "HEAD"]);
            }
            let r = reader();
            let repo = r.open(d, &|_| true, &|| false).unwrap();
            let Order {
                commit: Some(commit),
                ..
            } = order(d, "t", "")
            else {
                panic!("it has one");
            };
            let (_, commands) = git_write::judge(&r, &repo, &|| false).unwrap();
            let gone = |_: &[OsString], _: Limits, _: Stop<'_>| Err(RunError::TimedOut);
            let blind = Reader::new(std::sync::Arc::new(gone), None);
            let ran = |stopped| Ran::ended(Some(1), "words", stopped);
            let end = after(&blind, &repo, &commit, ran(true), &commands);
            let made = made(end);
            assert!(made.hash.is_none() && !made.clean, "{first}");
            let failed = |r: &Reader| match after(r, &repo, &commit, ran(false), &commands) {
                End::Failed { why, .. } => why,
                end => panic!("{first}: {end:?}"),
            };
            assert!(failed(&blind).contains("알 수 없음"), "{first}");
            assert!(!failed(&r).contains("알 수 없음"), "{first}");
        }
    }

    #[test]
    fn the_author_is_shown_and_another_one_since_is_noticed() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        git(d, &["config", "user.name", "홍 길동"]);
        let o = order(d, "t", "");
        let author = o.commit.as_ref().unwrap().seen.author.clone();
        assert_eq!(author.as_deref(), Some("홍 길동 <t@t>"));
        git(d, &["config", "user.email", "else@t"]);
        assert_eq!(carry(d, &o, true), End::Moved(vec!["작성자".into()]));
        // none at all: git's own words tell what to do
        git(d, &["config", "user.useConfigOnly", "true"]);
        git(d, &["config", "--unset", "user.email"]);
        let o = order(d, "t", "");
        assert_eq!(o.commit.as_ref().unwrap().seen.author, None);
        assert!(matches!(carry(d, &o, true), End::Failed { .. }));
    }

    /// What happens while a hook runs cannot be kept out, but it is told.
    #[test]
    fn another_branch_and_more_files_at_the_end_are_told() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let o = order(d, "t", "");
        hook(
            d,
            "pre-commit",
            "git add b; git symbolic-ref HEAD refs/heads/other",
        );
        git(d, &["branch", "other"]);
        let made = made(carry(d, &o, true));
        assert_eq!(made.files, Some(2));
        assert_eq!(made.branch.as_deref(), Some("other"));
    }

    #[test]
    fn a_staged_file_that_is_not_downloaded_is_in_the_form() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let r = crate::git_run::testrepo::reader_away("a");
        let end = Writer::alone(Duration::from_secs(20)).carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &Order::commit(None),
            &|_| true,
            &Progress::default(),
        );
        let End::Form(ready) = end else {
            panic!("{end:?}");
        };
        let names: Vec<_> = ready.seen.staged.iter().map(|c| &c.path).collect();
        assert_eq!(names, ["a"]);
    }

    /// Settings of the user's own that change what `git diff` lists.
    #[test]
    fn what_is_staged_is_read_the_same_with_any_settings_of_a_diff() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        git(d, &["mv", "b", "c"]);
        let before = ready(d).seen;
        assert_eq!(before.staged.len(), 3);
        write(d, ".git/order", "c\nb\na\n");
        for (key, value) in [("diff.orderFile", ".git/order"), ("diff.renames", "copies")] {
            git(d, &["config", key, value]);
            assert_eq!(ready(d).seen, before, "{key}");
        }
    }

    /// `ps` shows the path of the message, and nobody else may read it.
    #[cfg(unix)]
    #[test]
    fn only_the_user_may_read_the_message_and_it_is_gone_after() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let text = "ps -o args= -p $PPID > said; f=$(sed 's/.* -F //' said); ls -l \"$f\" > mode; echo \"$f\" > said";
        hook(d, "pre-commit", text);
        assert!(made(carry(d, &order(d, "t", ""), true)).clean);
        let mode = std::fs::read_to_string(d.join("mode")).unwrap();
        assert!(mode.starts_with("-rw-------"), "{mode}");
        let file = std::fs::read_to_string(d.join("said")).unwrap();
        assert!(!Path::new(file.trim()).exists(), "{file}");
    }

    #[test]
    fn a_lock_of_another_git_is_told_and_stays() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let o = order(d, "t", "");
        write(d, ".git/index.lock", "");
        assert!(matches!(carry(d, &o, true), End::Locked(..)));
        assert!(d.join(".git/index.lock").exists());
    }

    /// `/proc/self/cwd` is the repository for git only: hdir would find no
    /// hook there, and ask nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hook_by_way_of_proc_does_not_run_in_a_commit() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        git(d, &["config", "user.name", "t"]);
        git(d, &["config", "user.email", "t@t"]);
        write(d, "a", "1\n");
        write(d, "hk/pre-commit", "#!/bin/sh\necho x > .git/ran\n");
        crate::testutil::make_script(&d.join("hk/pre-commit"));
        git(d, &["add", "a"]);
        git(d, &["config", "core.hooksPath", "/proc/self/cwd/hk"]);
        let order = order(d, "one", "");
        // (also with a yes to everything)
        let end = carry(d, &order, true);
        assert!(matches!(end, End::Trouble(Trouble::Unsure(_))), "{end:?}");
        assert!(!d.join(".git/ran").exists());
        assert_eq!(ask(d, &["rev-parse", "--verify", "-q", "HEAD"]), "");
        // git itself runs it: the bait works
        git(d, &["commit", "-q", "-m", "one"]);
        assert!(d.join(".git/ran").exists());
    }
}
