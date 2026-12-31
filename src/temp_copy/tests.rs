use super::*;
use crate::platform::test_lets_everyone_in as everyone;
use crate::remote_ops::{self, FileStamp};
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeCmd, ok, open_to_everyone, remote_cmd, sftp_session};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const NAME: &str = "한글 'a' b.txt";

/// A temp folder that lets everyone in, as the copies' parent.
pub(crate) fn open_temp() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("temp");
    fs::create_dir(&d).unwrap();
    open_to_everyone(&d);
    fs::write(d.join("probe"), "").unwrap();
    assert!(everyone(&d.join("probe")));
    (t, d)
}

fn server(data: &str) -> FakeFs {
    let at = format!("/home/u/{NAME}");
    let file = Node::File(data.as_bytes().to_vec());
    FakeFs::new("/home/u", &[("/home/u", Node::Dir), (&at, file)])
}

fn at() -> PathBuf {
    PathBuf::from(format!("/home/u/{NAME}"))
}

/// `file` is closed to others, and its folder cannot be moved away.
pub(crate) fn assert_closed(file: &Path) {
    let dir = file.parent().unwrap();
    assert!(!everyone(file) && !everyone(dir), "{file:?}");
    let away = dir.with_file_name("away");
    assert!(fs::rename(dir, &away).is_err(), "{dir:?} can be moved away");
}

#[test]
fn a_file_for_another_program_is_closed_and_goes() {
    let (_t, temp) = open_temp();
    let one = file(GIT, &temp, b"text").unwrap();
    let path = one.to_path_buf();
    assert_closed(&one);
    assert_eq!(fs::read(&path).unwrap(), b"text");
    // (as a program writes to it)
    fs::write(&path, "new").unwrap();
    drop(one);
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 1, "the probe");
    // FAT
    NO_RULES.set(true);
    let open = file(GIT, &temp, b"text");
    NO_RULES.set(false);
    assert_eq!(fs::read(&*open.unwrap()).unwrap(), b"text");
}

/// `scp` finds the folder closed before it writes a byte.
#[test]
fn a_copy_by_scp_is_closed_before_it_is_there() {
    let (_t, temp) = open_temp();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let to = Arc::clone(&seen);
    let cmd = FakeCmd::new(move |a| {
        if a[0] == "scp" {
            let dir = PathBuf::from(a.last().unwrap());
            to.lock().unwrap().push(everyone(&dir));
            fs::write(dir.join(NAME), "secret").unwrap();
            to.lock().unwrap().push(everyone(&dir.join(NAME)));
            return ok("");
        }
        let stamp = remote_cmd(a).is_some_and(|c| c.starts_with("f="));
        ok(if stamp { "7 99 3 1234 3" } else { "" })
    });
    let s = crate::testutil::session(cmd);
    for for_edit in [true, false] {
        let copy = remote_ops::fetch_in(&s, &at(), for_edit, &temp).unwrap();
        assert!(is_private(&copy.dir));
        assert_eq!(fs::read(&copy.local).unwrap(), b"secret");
        assert_eq!(copy.dir.path().parent(), Some(&*temp));
        assert_eq!(*seen.lock().unwrap(), [false, false], "{for_edit}");
        seen.lock().unwrap().clear();
        let dir = copy.dir.path().to_path_buf();
        drop(copy);
        assert!(!dir.exists());
    }
}

/// An editor may write into the copy, or put a new file in its place: it is
/// still closed, the change is seen, and it goes up.
#[test]
fn an_edited_copy_over_sftp_stays_closed_and_is_saved() {
    for renames in [false, true] {
        let (_t, temp) = open_temp();
        let fs_ = server("old");
        let s = sftp_session(FakeCmd::new(|_| ok("")), &fs_);
        let copy = remote_ops::fetch_in(&s, &at(), true, &temp).unwrap();
        assert!(!everyone(copy.dir.path()) && !everyone(&copy.local));
        assert_eq!(fs::read(&copy.local).unwrap(), b"old");
        let stamp: &FileStamp = copy.stamp.as_ref().unwrap();
        assert!(!stamp.differs(&copy.local).unwrap());
        if renames {
            let (new, bak) = (copy.dir.path().join("new~"), copy.dir.path().join("a.bak"));
            fs::write(&new, "edited").unwrap();
            fs::rename(&copy.local, &bak).unwrap();
            fs::rename(&new, &copy.local).unwrap();
            assert!(!everyone(&bak));
        } else {
            fs::write(&copy.local, "edited").unwrap();
        }
        assert!(!everyone(&copy.local), "{renames}");
        assert!(stamp.differs(&copy.local).unwrap());
        remote_ops::upload_replace(&s, &copy.local, &at(), &copy.remote).unwrap();
        let there = fs_.file(at().to_str().unwrap()).unwrap();
        assert_eq!(there, b"edited", "{renames}");
    }
}

/// A copy whose save failed is kept: as closed as before, and free to be
/// moved away.
#[test]
fn a_kept_copy_stays_closed() {
    let (_t, temp) = open_temp();
    let dir = folder(COPY, &temp).unwrap();
    fs::write(dir.path().join("f"), "x").unwrap();
    assert!(fs::rename(dir.path(), temp.join("taken")).is_err(), "held");
    let was = dir.path().to_path_buf();
    let kept = dir.keep();
    assert_eq!(kept, was);
    assert!(!everyone(&kept) && !everyone(&kept.join("f")));
    assert_eq!(fs::read(kept.join("f")).unwrap(), b"x");
    fs::rename(&kept, temp.join("elsewhere")).unwrap();
}

#[test]
fn what_an_older_hdir_left_is_closed_and_not_deleted() {
    let (t, temp) = open_temp();
    let make = |name: &str| {
        let d = temp.join(name);
        fs::create_dir(&d).unwrap();
        fs::write(d.join(NAME), "edit").unwrap();
        d.join(NAME)
    };
    let ours = ["remote", "original", "wiki", "commit"].map(|n| make(&format!("hdir-{n}-Ab12Cd")));
    let others = [make("hdir-other-Ab12Cd"), make("remote")];
    fs::write(temp.join("hdir-remote-file"), "").unwrap();
    let outside = t.path().join("outside");
    fs::create_dir(&outside).unwrap();
    open_to_everyone(&outside);
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(temp.join("hdir-remote-link"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    // somebody else's are left alone
    close_old(&temp, &["S-1-5-21-1-2-3-1001".into()]);
    assert!(ours.iter().all(|f| everyone(f)));
    // nor is anything closed where a new one could not be
    NO_RULES.set(true);
    let new = folder(COPY, &temp);
    NO_RULES.set(false);
    close_old_like(&new.unwrap(), &temp);
    assert!(ours.iter().all(|f| everyone(f)));
    let new = folder(COPY, &temp).unwrap();
    for _ in 0..2 {
        close_old_like(&new, &temp);
        for f in &ours {
            assert!(!everyone(f) && !everyone(f.parent().unwrap()), "{f:?}");
            assert_eq!(fs::read(f).unwrap(), b"edit");
        }
        for f in &others {
            assert!(everyone(f), "{f:?}");
        }
        assert!(everyone(&temp.join("hdir-remote-file")));
        assert!(everyone(&outside), "not through a link");
        assert!(everyone(&temp));
    }
    close_old_like(&new, &temp.join("gone"));
}

/// FAT: the copy is made all the same, and known to be open.
#[test]
fn where_no_rules_are_kept_a_copy_is_made_as_before() {
    let (_t, temp) = open_temp();
    let s = sftp_session(FakeCmd::new(|_| ok("")), &server("text"));
    NO_RULES.set(true);
    let copy = remote_ops::fetch_in(&s, &at(), true, &temp);
    NO_RULES.set(false);
    let copy = copy.unwrap();
    assert!(!is_private(&copy.dir) && everyone(&copy.local));
    assert_eq!(fs::read(&copy.local).unwrap(), b"text");
}
