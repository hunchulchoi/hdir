//! Making a commit from the Git pane (HDIR-329 2b, `docs/git.md` §5): what
//! is staged is read for the form, and again right before git runs. The rest
//! of the way (hooks asked about, the lock, stopping, what is told of a
//! failure) is that of [`crate::git_do`].

use std::ffi::OsString;
use std::io::Write as _;
use std::path::Path;

use crate::git::{self, Change, Oid, Section, Status};
use crate::git_do::{Allowed, End, Order, Progress, Writer, locked, not_done};
use crate::git_forms::Draft;
use crate::git_run::{Doing, PLAIN, Reader, Repo, Stop, Trouble};
use crate::git_write;
use crate::i18n::t;

/// What a commit would hold and where it would go, as the form showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub branch: Option<String>,
    pub head: Option<Oid>,
    /// With the modes and hashes.
    pub staged: Vec<Change>,
}

/// For the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub seen: Seen,
    /// The hooks git runs for a commit, the user's own too.
    pub hooks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub seen: Seen,
    pub draft: Draft,
}

impl Seen {
    /// `Err`: why hdir does not commit this.
    fn of(status: Status) -> Result<Seen, String> {
        if status.cut {
            return Err(t(
                "변경 목록이 너무 길어 무엇을 커밋하는지 다 볼 수 없습니다. 터미널에서 하세요",
                "The list of changes is too long to see all that is committed. Use a terminal",
            )
            .into());
        }
        if status.items.iter().any(|i| i.section == Section::Conflict) {
            return Err(t("충돌이 남아 있음", "There are conflicts left").into());
        }
        let staged = status.items.into_iter();
        let staged = staged.filter(|i| i.section == Section::Staged);
        let staged: Vec<Change> = staged.map(|i| i.change).collect();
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
        for change in gone.chain(new) {
            let name = crate::compare_view::sanitize(&change.path.to_string_lossy());
            if !moved.contains(&name) {
                moved.push(name);
            }
        }
        moved
    }
}

/// Why no commit is made in the middle of `doing`: it would end or go on
/// with that (measured), with another message than git has ready.
fn in_the_middle(doing: Doing) -> Option<String> {
    let what = match doing {
        Doing::Merge => t("병합", "a merge"),
        Doing::Rebase => "rebase",
        Doing::CherryPick => "cherry-pick",
        Doing::Revert => "revert",
        Doing::Bisect => return None,
    };
    Some(crate::tr!(
        "{what} 중에는 커밋하지 않습니다. 터미널에서 이어서 하세요",
        "No commit in the middle of {what}. Go on with it in a terminal"
    ))
}

/// `#` is a character of the message, whatever the settings say.
fn args(top: &Path, message: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), top.into()];
    args.extend(
        [
            "-c",
            "i18n.commitEncoding=UTF-8",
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
        let seen = match Seen::of(status) {
            Ok(seen) => seen,
            Err(why) => return Ok(End::Refused(why)),
        };
        let (hooks, signs) = git_write::for_a_commit(reader, repo, stop)?;
        if signs {
            return Ok(End::Refused(
                t(
                    "커밋에 서명하는 저장소(commit.gpgsign)입니다. 터미널에서 커밋하세요",
                    "Commits are signed here (commit.gpgsign). Commit in a terminal",
                )
                .into(),
            ));
        }
        let Some(commit) = &order.commit else {
            return Ok(End::Form(Box::new(Ready { seen, hooks })));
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
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock) {
            return Ok(end);
        }
        // (only the user may read it, and `ps` does not show it)
        let file = tempfile::NamedTempFile::new().and_then(|mut file| {
            file.write_all(commit.draft.message().as_bytes())?;
            Ok(file.into_temp_path())
        });
        let file =
            file.map_err(|e| Trouble::Failed(crate::tr!("임시 파일: {e}", "temporary file: {e}")))?;
        let ran = self.run(&args(&repo.top, &file), progress)?;
        // The hooks after it run when the commit is made: only HEAD tells.
        let clean = ran.code == Some(0);
        let head = reader.status(repo, &|| false).map(|(now, _)| now.head);
        let new = head
            .ok()
            .flatten()
            .filter(|h| Some(h) != seen.head.as_ref());
        if clean || new.is_some() {
            // a hook may have added files
            let files = new.as_ref().and_then(|new| {
                let args = git::changes_args(&repo.top, seen.head.as_ref(), new);
                let done = reader.ok(&args, PLAIN, &|| false).ok()?;
                let files = git::parse_changes(&done.out, done.truncated);
                (!done.truncated).then_some(files.len())
            });
            return Ok(End::Committed {
                hash: new.map(|new| new.short().to_string()),
                files,
                clean,
            });
        }
        Ok(not_done(&lock, ran, &commands))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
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
        Order::commit(Some(Commit { seen, draft }))
    }

    fn hook(dir: &Path, name: &str, text: &str) {
        let name = format!(".git/hooks/{name}");
        write(dir, &name, &format!("#!/bin/sh\n{text}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(dir.join(name), mode).unwrap();
        }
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

    #[test]
    fn what_is_staged_is_committed_with_the_message_as_it_was_typed() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        // (git would take `#` lines out)
        git(d, &["config", "commit.cleanup", "strip"]);
        let seen = ready(d).seen;
        assert_eq!(seen.branch.as_deref(), Some("main"));
        assert_eq!(seen.staged.len(), 1);
        let end = carry(d, &order(d, "제목 '\"", "본문\n# 해시"), true);
        let hash = Some(ask(d, &["rev-parse", "HEAD"])[..7].to_string());
        let files = Some(1);
        assert_eq!(
            end,
            End::Committed {
                hash,
                files,
                clean: true
            }
        );
        assert_eq!(
            ask(d, &["log", "-1", "--format=%B"]),
            "제목 '\"\n\n본문\n# 해시"
        );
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
        assert!(
            matches!(end, End::Committed { files: Some(1), .. }),
            "{end:?}"
        );
        git(d, &["checkout", "-q", "--detach"]);
        write(d, "a", "22\n");
        git(d, &["add", "a"]);
        assert_eq!(ready(d).seen.branch, None);
        let end = carry(d, &order(d, "second", ""), true);
        assert!(matches!(end, End::Committed { .. }), "{end:?}");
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

    #[test]
    fn nothing_staged_a_merge_and_signing_are_refused() {
        let Some(tmp) = staged() else { return };
        let d = tmp.path();
        let refused = |want: &str| {
            let end = carry(d, &Order::commit(None), true);
            let End::Refused(why) = end else {
                panic!("{want}: {end:?}");
            };
            assert!(why.contains(want), "{want}: {why}");
        };
        for on in ["true", "yes", "1"] {
            git(d, &["config", "commit.gpgsign", on]);
            refused("서명");
        }
        git(d, &["config", "commit.gpgsign", "false"]);
        ready(d);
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
        assert!(
            matches!(end, End::Committed { files: Some(2), .. }),
            "{end:?}"
        );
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
        let End::Committed { hash, clean, .. } = end else {
            panic!("{end:?}");
        };
        assert!(!clean);
        assert_eq!(hash.unwrap(), ask(d, &["rev-parse", "HEAD"])[..7]);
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
}
