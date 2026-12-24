//! The two sides of a changed file for the compare view (HDIR-329). git is
//! never asked for a diff: it hands over the contents it stores, the file in
//! the work tree is read here, and `diff` compares them.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::compare_view::{CompareView, Computed};
use crate::diff::{self, Outcome, Taken};
use crate::git::{self, Change, Section, Side};
use crate::git_run::{Content, Reader, Refused, Repo, Trouble};
use crate::i18n::t;

/// How a git-lfs pointer starts, which git stores in place of the file.
const LFS: &[u8] = b"version https://git-lfs.github.com/spec/";

/// Where the two sides of a change in `section` are.
pub fn sides(section: Section) -> [String; 2] {
    let tree = t("작업 폴더", "work tree");
    let (old, new) = match section {
        Section::Conflict => (t("우리 쪽", "ours"), tree),
        Section::Staged => ("HEAD", "stage"),
        Section::Changed | Section::Untracked => ("stage", tree),
    };
    [old.into(), new.into()]
}

/// What the two sides are called: the path, and where that side is.
fn names(change: &Change, [old, new]: [String; 2]) -> [String; 2] {
    let path = change.path.to_string_lossy();
    let name = |side: &Side, place: &str| match side {
        Side::None => crate::tr!("(없음) ({place})", "(nothing) ({place})"),
        _ => format!("{path} ({place})"),
    };
    [name(&change.old, &old), name(&change.new, &new)]
}

/// The compare view of `change`, between `sides`; a worker opens the repository with `open`
/// (its settings may have changed since the list was read) and gets the
/// contents.
pub fn view(
    reader: Arc<Reader>,
    open: impl FnOnce(&dyn Fn() -> bool) -> Result<Repo, Trouble> + Send + 'static,
    change: Change,
    sides: [String; 2],
) -> CompareView {
    let names = names(&change, sides);
    CompareView::spawn_named(
        names,
        Box::new(move |cancel| {
            let outcome = match open(&|| cancel.load(Ordering::Relaxed)) {
                Ok(repo) => compare(&reader, &repo, &change, cancel)?,
                Err(Trouble::Stopped) => Outcome::Cancelled,
                Err(why @ Trouble::Settings(Refused { ask: Some(_), .. })) => {
                    return Err(crate::tr!(
                        "Git 창에서 r: 다시 읽고 묻기 · {}",
                        "r in the Git pane: read again and ask · {}",
                        why.text()
                    ));
                }
                Err(why) => return Err(why.text()),
            };
            Ok(Computed::new(outcome))
        }),
    )
}

/// Compare the sides of `change`. `Err`: why there is no diff to show.
fn compare(
    reader: &Reader,
    repo: &Repo,
    change: &Change,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    if change.is_submodule() {
        return Err(crate::tr!(
            "하위 저장소의 커밋: {} → {}",
            "The commit of a submodule: {} → {}",
            commit_of(&change.old),
            commit_of(&change.new)
        ));
    }
    let mut both = [None, None];
    for (side, got) in [&change.old, &change.new].into_iter().zip(&mut both) {
        *got = match content(reader, repo, &change.path, side, cancel)? {
            Taken::Bytes(bytes) => Some(bytes),
            Taken::Cancelled => return Ok(Outcome::Cancelled),
            Taken::TooLarge => {
                return Err(crate::tr!(
                    "비교하기에 너무 큼 ({} 넘음)",
                    "Too large to compare (over {})",
                    crate::ui::human_size(diff::MAX_BYTES)
                ));
            }
        };
    }
    let [Some(old), Some(new)] = both else {
        return Ok(Outcome::Cancelled);
    };
    if (old.starts_with(LFS) || new.starts_with(LFS)) && old != new {
        return Err(t(
            "git-lfs 파일: 저장소에는 포인터만 있어 비교할 수 없음",
            "A git-lfs file: git stores only a pointer, nothing to compare",
        )
        .into());
    }
    let outcome = diff::compare_data(old, new, cancel)?;
    if outcome == Outcome::Same
        && let (Some(was), Some(is)) = (change.old.mode(), change.new.mode())
        && was != is
    {
        return Err(crate::tr!(
            "내용은 같고 권한만 바뀜: {was:o} → {is:o}",
            "Same content, only the mode changed: {was:o} → {is:o}"
        ));
    }
    Ok(outcome)
}

fn commit_of(side: &Side) -> String {
    match side {
        Side::None => t("없음", "none").into(),
        Side::Blob { oid, .. } => oid.short().into(),
        Side::File { .. } => t("작업 폴더의 다른 커밋", "another one in the work tree").into(),
    }
}

fn content(
    reader: &Reader,
    repo: &Repo,
    path: &std::ffi::OsStr,
    side: &Side,
    cancel: &AtomicBool,
) -> Result<Taken, String> {
    match side {
        Side::None => Ok(Taken::Bytes(Vec::new())),
        Side::Blob { oid, .. } => {
            let stop = || cancel.load(Ordering::Relaxed);
            match reader.content(repo, oid, &stop) {
                Ok(Content::Bytes(bytes)) => Ok(Taken::Bytes(bytes)),
                Ok(Content::TooLarge) => Ok(Taken::TooLarge),
                Ok(Content::Unavailable) => Err(t(
                    "이 컴퓨터에 없거나 읽을 수 없는 내용",
                    "The content is not on this computer, or cannot be read",
                )
                .into()),
                Err(Trouble::Stopped) => Ok(Taken::Cancelled),
                Err(why) => Err(why.text()),
            }
        }
        Side::File { .. } => {
            let path = git::on_disk(&repo.top, path).ok_or_else(|| {
                t(
                    "이 컴퓨터에서 쓸 수 없는 파일 이름",
                    "A file name this computer cannot use",
                )
            })?;
            work_file(&path, cancel)
        }
    }
}

/// A file of the work tree as git would store it: of a link, where it leads.
fn work_file(path: &Path, cancel: &AtomicBool) -> Result<Taken, String> {
    let is_link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if !is_link {
        return diff::read_here(path, diff::MAX_BYTES, cancel);
    }
    let to = std::fs::read_link(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStringExt::into_vec(to.into_os_string());
    #[cfg(not(unix))]
    let bytes = to.to_string_lossy().replace('\\', "/").into_bytes();
    Ok(Taken::Bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::gitstat::testgit::git;

    fn no() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// The item of `name` in `section`, and what comparing it gives.
    fn compared(dir: &Path, section: Section, name: &str) -> Result<Outcome, String> {
        let r = reader();
        let repo = r.open(dir, &|_| false, &|| false).unwrap();
        let (st, _) = r.status(&repo, &|| false).unwrap();
        let item = st
            .items
            .iter()
            .find(|i| i.section == section && i.change.path == *name)
            .unwrap_or_else(|| panic!("{name}: {st:?}"));
        compare(&r, &repo, &item.change, &no())
    }

    fn shown(outcome: Result<Outcome, String>) -> (Vec<String>, Vec<String>) {
        let Ok(Outcome::Lines(d)) = outcome else {
            panic!("{outcome:?}")
        };
        let text = |s: Option<(usize, &str)>| s.map(|(_, t)| t.to_string());
        (
            d.rows.iter().filter_map(|r| text(d.left(r))).collect(),
            d.rows.iter().filter_map(|r| text(d.right(r))).collect(),
        )
    }

    #[test]
    fn each_part_of_the_list_compares_its_own_two_sides() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a.txt", "committed\n");
        write(d, "gone.txt", "was\n");
        commit_all(d, "1");
        write(d, "a.txt", "staged\n");
        git(d, &["add", "-A"]);
        write(d, "a.txt", "on disk\n");
        write(d, "한글 이름.txt", "new\n");
        std::fs::remove_file(d.join("gone.txt")).unwrap();
        let one = |s: &str| vec![s.to_string()];
        assert_eq!(
            shown(compared(d, Section::Staged, "a.txt")),
            (one("committed"), one("staged"))
        );
        assert_eq!(
            shown(compared(d, Section::Changed, "a.txt")),
            (one("staged"), one("on disk"))
        );
        assert_eq!(
            shown(compared(d, Section::Untracked, "한글 이름.txt")),
            (vec![], one("new"))
        );
        assert_eq!(
            shown(compared(d, Section::Changed, "gone.txt")),
            (one("was"), vec![])
        );
    }

    #[test]
    fn a_conflict_compares_our_side_with_the_file() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a.txt", "base\n");
        commit_all(d, "1");
        git(d, &["switch", "-q", "-c", "other"]);
        write(d, "a.txt", "theirs\n");
        commit_all(d, "2");
        git(d, &["switch", "-q", "main"]);
        write(d, "a.txt", "ours\n");
        commit_all(d, "3");
        let merge = std::process::Command::new("git")
            .envs(crate::gitstat::testgit::alone())
            .arg("-C")
            .arg(d)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["merge", "-q", "other"])
            .output()
            .unwrap();
        assert!(!merge.status.success());
        let (left, right) = shown(compared(d, Section::Conflict, "a.txt"));
        assert_eq!(left, ["ours"]);
        assert!(
            right.contains(&"theirs".to_string()) && right.len() > 3,
            "{right:?}"
        );
    }

    #[test]
    fn a_large_file_and_a_pointer_say_so_instead() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "big", "small\n");
        write(
            d,
            "film",
            "version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n",
        );
        commit_all(d, "1");
        std::fs::File::create(d.join("big"))
            .unwrap()
            .set_len(diff::MAX_BYTES + 1)
            .unwrap();
        write(
            d,
            "new-film",
            "version https://git-lfs.github.com/spec/v1\nx\n",
        );
        git(d, &["add", "new-film"]);
        let new = compared(d, Section::Staged, "new-film").unwrap_err();
        assert!(new.contains("git-lfs"), "{new}");
        write(
            d,
            "film",
            "version https://git-lfs.github.com/spec/v1\noid sha256:1\nsize 1\n",
        );
        let both = compared(d, Section::Changed, "film").unwrap_err();
        assert!(both.contains("git-lfs"), "{both}");
        write(d, "film", "the film itself\n");
        let large = compared(d, Section::Changed, "big").unwrap_err();
        assert!(large.contains('8'), "{large}");
        let film = compared(d, Section::Changed, "film").unwrap_err();
        assert!(film.contains("git-lfs"), "{film}");
    }

    #[test]
    fn a_submodule_tells_its_commits() {
        let oid = |c: char| git::Oid::parse(c.to_string().repeat(40).as_bytes()).unwrap();
        let side = |c| Side::Blob {
            oid: oid(c),
            mode: git::MODE_SUBMODULE,
        };
        let Some(tmp) = repo() else { return };
        let r = reader();
        let repo = r.open(tmp.path(), &|_| false, &|| false).unwrap();
        let change = Change {
            path: "sub".into(),
            letter: 'M',
            old: side('a'),
            new: side('b'),
        };
        let said = compare(&r, &repo, &change, &no()).unwrap_err();
        let (a, b) = (oid('a'), oid('b'));
        assert!(
            said.contains(a.short()) && said.contains(b.short()),
            "{said}"
        );
    }

    #[test]
    fn a_content_that_is_gone_says_so() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a.txt", "1\n");
        commit_all(d, "1");
        write(d, "a.txt", "2\n");
        let objects = d.join(".git/objects");
        for sub in std::fs::read_dir(&objects).unwrap() {
            let sub = sub.unwrap().path();
            if sub.file_name().is_some_and(|n| n.len() == 2) {
                for f in std::fs::read_dir(&sub).unwrap() {
                    let f = f.unwrap().path();
                    // 1\n: d00491fd7e5bb6fa28c517a0bb32b8b506539d4d
                    if f.ends_with("d0/0491fd7e5bb6fa28c517a0bb32b8b506539d4d") {
                        std::fs::remove_file(f).unwrap();
                    }
                }
            }
        }
        let said = compared(d, Section::Changed, "a.txt").unwrap_err();
        assert!(!said.is_empty() && !said.contains("fatal"), "{said}");
    }

    #[cfg(unix)]
    #[test]
    fn links_and_modes_are_compared_as_git_keeps_them() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "run.sh", "x\n");
        symlink("run.sh", d.join("link")).unwrap();
        commit_all(d, "1");
        std::fs::set_permissions(d.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_file(d.join("link")).unwrap();
        symlink("no/such/file", d.join("link")).unwrap();
        let mode = compared(d, Section::Changed, "run.sh").unwrap_err();
        assert!(mode.contains("100644 → 100755"), "{mode}");
        assert_eq!(
            shown(compared(d, Section::Changed, "link")),
            (vec!["run.sh".into()], vec!["no/such/file".into()])
        );
    }

    #[test]
    fn a_view_that_is_closed_stops() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a.txt", "1\n");
        let r = reader();
        let repo = r.open(d, &|_| false, &|| false).unwrap();
        let (st, _) = r.status(&repo, &|| false).unwrap();
        assert_eq!(
            compare(&r, &repo, &st.items[0].change, &AtomicBool::new(true)),
            Ok(Outcome::Cancelled)
        );
    }

    #[test]
    fn the_sides_are_named_by_place() {
        let named = |section, old, new| {
            let change = Change {
                path: "d/x.rs".into(),
                letter: 'M',
                old,
                new,
            };
            names(&change, super::sides(section))
        };
        let file = || Side::File { mode: 0 };
        let [old, new] = named(Section::Staged, file(), file());
        assert_eq!((&*old, &*new), ("d/x.rs (HEAD)", "d/x.rs (stage)"));
        let [old, new] = named(Section::Untracked, Side::None, file());
        assert!(!old.contains("x.rs"), "{old}");
        assert!(new.starts_with("d/x.rs ("), "{new}");
    }
}
