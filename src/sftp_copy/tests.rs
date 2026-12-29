use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::fs_ops::{ConflictAction, OpControl, OpOutcome, Totals};
use crate::job::JobKind;
use crate::session::RemoteSession;
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeCmd, ok, sftp_session};
use crate::transfer::{self, Side};

/// Windows cannot make a `"` in a name.
const QUOTED: &str = if cfg!(windows) {
    "한 'quote.txt"
} else {
    "한 'quote\".txt"
};

type Hook = Box<dyn FnMut(&Path) -> bool>;

struct Ctl {
    cancel: AtomicBool,
    answers: VecDeque<ConflictAction>,
    asked: Vec<PathBuf>,
    totals: Option<Totals>,
    bytes: u64,
    /// Called with every step of progress; `true`: Esc.
    hook: Option<Hook>,
}

impl Ctl {
    fn new() -> Ctl {
        Ctl::answering(&[])
    }
    fn answering(a: &[ConflictAction]) -> Ctl {
        Ctl {
            cancel: AtomicBool::new(false),
            answers: a.iter().copied().collect(),
            asked: Vec::new(),
            totals: None,
            bytes: 0,
            hook: None,
        }
    }
}

impl OpControl for Ctl {
    fn on_progress(&mut self, delta: u64, current: &Path) {
        self.bytes += delta;
        if delta > 0
            && let Some(hook) = &mut self.hook
            && hook(current)
        {
            self.cancel.store(true, Ordering::SeqCst);
        }
    }
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    fn on_conflict(&mut self, dest: &Path) -> ConflictAction {
        self.asked.push(dest.to_path_buf());
        self.answers.pop_front().unwrap_or(ConflictAction::Cancel)
    }
}

impl TransferCtl for Ctl {
    fn started(&mut self, totals: Totals) {
        self.totals = Some(totals);
    }
    fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }
}

/// A trash that is a folder of the test.
struct Trash(PathBuf);

impl crate::trash::TrashBackend for Trash {
    fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
        fs::create_dir_all(&self.0).unwrap();
        paths
            .iter()
            .map(|p| {
                let to = self.0.join(p.file_name().unwrap());
                (p.clone(), fs::rename(p, to).map_err(|e| e.to_string()))
            })
            .collect()
    }
    fn list(&self) -> Result<Vec<crate::trash::TrashEntry>, String> {
        Ok(Vec::new())
    }
    fn restore(&self, _: &[crate::trash::TrashEntry]) -> crate::trash::RestoreResult {
        Default::default()
    }
    fn purge(&self, _: &[crate::trash::TrashEntry]) -> Result<(), String> {
        Ok(())
    }
    fn open_os_trash(&self) -> Result<(), String> {
        Ok(())
    }
    fn supports_view(&self) -> bool {
        false
    }
}

/// A local folder of the test and a session on `fs`.
struct Env {
    tmp: tempfile::TempDir,
    here: PathBuf,
    cmd: Arc<FakeCmd>,
    session: Arc<RemoteSession>,
}

fn env(fs_: &FakeFs) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let here = tmp.path().canonicalize().unwrap().join("here");
    fs::create_dir(&here).unwrap();
    let cmd = FakeCmd::new(|_| ok(""));
    let session = sftp_session(cmd.clone(), fs_);
    Env {
        tmp,
        here,
        cmd,
        session,
    }
}

impl Env {
    fn spec(&self, kind: JobKind, up: bool, src: &str, names: &[&str], dst: &str) -> TransferSpec {
        let remote = Side::Remote(self.session.clone());
        let (src_side, dst_side) = if up {
            (Side::Local, remote)
        } else {
            (remote, Side::Local)
        };
        TransferSpec {
            kind,
            src: src_side,
            src_dir: src.into(),
            names: names.iter().map(Into::into).collect(),
            dst: dst_side,
            dest_dir: dst.into(),
            trash: Arc::new(Trash(self.tmp.path().join("trash"))),
            rsync: Default::default(),
        }
    }
    fn up(&self, kind: JobKind, names: &[&str], ctl: &mut Ctl) -> OpReport {
        let here = self.here.to_str().unwrap();
        run(&self.spec(kind, true, here, names, "/srv"), ctl)
    }
    fn down(&self, kind: JobKind, names: &[&str], ctl: &mut Ctl) -> OpReport {
        let here = self.here.to_str().unwrap();
        run(&self.spec(kind, false, "/srv", names, here), ctl)
    }
    fn put(&self, name: &str, data: &[u8]) {
        let p = self.here.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.here.join(name)).ok()
    }
    /// What is in the local folder, stages included.
    fn listing(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(&self.here)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }
}

fn file(data: &str) -> Node {
    Node::File(data.as_bytes().to_vec())
}

fn unix(nodes: &[(&str, Node)]) -> FakeFs {
    let mut all = vec![("/srv", Node::Dir)];
    all.extend(nodes.iter().cloned());
    FakeFs::new("/home/me", &all)
}

const WIN: &str = "/C:/srv";

fn windows(nodes: &[(&str, Node)]) -> FakeFs {
    let mut all = vec![(WIN, Node::Dir)];
    all.extend(nodes.iter().cloned());
    FakeFs::new("/C:/Users/me", &all)
}

fn no_parts(fs_: &FakeFs) {
    let left: Vec<_> = fs_
        .paths()
        .into_iter()
        .filter(|p| p.contains(".hdir-part-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn done(r: &OpReport) {
    assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
}

fn said(r: &OpReport, what: &str) -> bool {
    let failed = matches!(&r.outcome, OpOutcome::Failed(e) if e.contains(what));
    failed || r.warnings.iter().any(|w| w.contains(what))
}

// ---- pure ----

#[test]
fn sftp_windows_names_table() {
    for ok in ["a", "한글 파일.txt", "a b", ".hidden", "COM0", "x.CON"] {
        assert!(windows_can_hold(ok.as_bytes()), "{ok}");
    }
    for bad in [
        "", "a:b", "a*", "a?", "a\"b", "a<b", "a>b", "a|b", "a\\b", "a\u{1}", "a\n", "dot.", "sp ",
        "CON", "con.txt", "COM1", "LPT9.x", "COM¹", "CONIN$", "a/b", "..", ".",
    ] {
        assert!(!windows_can_hold(bad.as_bytes()), "{bad:?}");
    }
    assert!(!windows_can_hold(b"a\xffb"));
}

#[test]
fn sftp_move_never_takes_home_or_above() {
    let home = b"/home/me";
    for full in ["/", "/home", "/home/me", "/home/me/"] {
        assert!(holds_home(full.as_bytes(), home, false), "{full}");
    }
    for full in ["/home/me/a", "/home/meow", "/srv", "/HOME/me"] {
        assert!(!holds_home(full.as_bytes(), home, false), "{full}");
    }
    let home = b"/C:/Users/me";
    for full in ["/C:", "/C:/", "/D:", "/c:/users", "/C:/Users/ME", "/"] {
        assert!(holds_home(full.as_bytes(), home, true), "{full}");
    }
    for full in ["/C:/Users/me/a", "/C:/srv", "/D:/x"] {
        assert!(!holds_home(full.as_bytes(), home, true), "{full}");
    }
}

#[test]
fn sftp_local_move_never_takes_home_or_above() {
    let home = Path::new("/made/up/home");
    for p in ["/", "/made", "/made/up", "/made/up/home"] {
        assert!(takes_home(Path::new(p), home), "{p}");
    }
    for p in ["/made/up/home/a", "/made/up/homer", "/other"] {
        assert!(!takes_home(Path::new(p), home), "{p}");
    }
}

// ---- into the server ----

#[test]
fn sftp_up_copies_a_tree_over_a_connection_of_its_own() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("d/in/one.txt", b"one");
    e.put("d/empty", b"");
    e.put(QUOTED, b"two");
    let opened = e.cmd.sftp_opens.lock().unwrap().len();
    let mut ctl = Ctl::new();
    let r = e.up(JobKind::Copy, &["d", QUOTED], &mut ctl);
    done(&r);
    assert_eq!(fs_.file("/srv/d/in/one.txt").unwrap(), b"one");
    assert_eq!(fs_.file("/srv/d/empty").unwrap(), b"");
    assert_eq!(fs_.file("/srv/한 'quote\".txt").unwrap(), b"two");
    assert_eq!((r.copied, r.done_sources.len()), (2, 2));
    assert_eq!(ctl.totals.unwrap().bytes, 6);
    assert_eq!(ctl.bytes, 6);
    assert_eq!(e.cmd.sftp_opens.lock().unwrap().len(), opened + 1);
    assert!(e.cmd.log.lock().unwrap().is_empty());
    assert_eq!(e.listing().len(), 2);
    no_parts(&fs_);
}

#[test]
fn sftp_up_asks_before_it_replaces() {
    let fs_ = unix(&[("/srv/f", file("old"))]);
    let e = env(&fs_);
    e.put("f", b"new");
    let mut ctl = Ctl::answering(&[ConflictAction::Skip]);
    let r = e.up(JobKind::Copy, &["f"], &mut ctl);
    done(&r);
    assert_eq!((r.skipped, ctl.asked.len()), (1, 1));
    assert_eq!(fs_.file("/srv/f").unwrap(), b"old");
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    let r = e.up(JobKind::Copy, &["f"], &mut ctl);
    done(&r);
    assert_eq!(r.overwritten, 1);
    assert_eq!(fs_.file("/srv/f").unwrap(), b"new");
    no_parts(&fs_);
}

#[test]
fn sftp_up_without_posix_rename_replaces_nothing() {
    let fs_ = unix(&[("/srv/f", file("old"))]);
    fs_.tree.lock().unwrap().no_posix_rename = true;
    let e = env(&fs_);
    e.put("f", b"new");
    e.put("g", b"fresh");
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    let r = e.up(JobKind::Copy, &["f", "g"], &mut ctl);
    assert!(said(&r, "바꿔치기할 수 없"), "{r:?}");
    assert_eq!(fs_.file("/srv/f").unwrap(), b"old");
    assert_eq!(fs_.file("/srv/g").unwrap(), b"fresh");
    assert!(fs_.asked(6).iter().all(|p| !p.contains("srv/f")));
    no_parts(&fs_);
}

#[test]
fn sftp_up_without_fsync_still_copies() {
    let fs_ = unix(&[]);
    fs_.tree.lock().unwrap().no_fsync = true;
    let e = env(&fs_);
    e.put("f", b"new");
    done(&e.up(JobKind::Copy, &["f"], &mut Ctl::new()));
    assert_eq!(fs_.file("/srv/f").unwrap(), b"new");
}

#[test]
fn sftp_up_keeps_a_file_that_appeared_meanwhile() {
    let fs_ = unix(&[]);
    fs_.tree.lock().unwrap().appears = Some("/srv/f".into());
    let e = env(&fs_);
    e.put("f", b"new");
    let r = e.up(JobKind::Copy, &["f"], &mut Ctl::new());
    assert_eq!(fs_.file("/srv/f").unwrap(), b"theirs");
    assert_eq!((r.copied, r.skipped), (0, 1), "{r:?}");
    no_parts(&fs_);
}

#[test]
fn sftp_up_cancelled_in_a_file_leaves_neither_part_nor_change() {
    let fs_ = unix(&[("/srv/f", file("old"))]);
    let e = env(&fs_);
    e.put("f", &vec![7; 2_000_000]);
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    ctl.hook = Some(Box::new(|_| true));
    let r = e.up(JobKind::Copy, &["f"], &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
    assert_eq!(fs_.file("/srv/f").unwrap(), b"old");
    assert!(r.done_sources.is_empty());
    assert!(!fs_.asked(13).is_empty(), "the part is removed");
    no_parts(&fs_);
}

#[test]
fn sftp_up_cut_connection_is_said_and_the_target_is_kept() {
    let fs_ = unix(&[("/srv/f", file("old"))]);
    fs_.tree.lock().unwrap().cut_write = Some(1);
    let e = env(&fs_);
    e.put("f", &vec![7; 2_000_000]);
    e.put("g", b"never");
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    let r = e.up(JobKind::Move, &["f", "g"], &mut ctl);
    assert!(said(&r, ".hdir-part-"), "{r:?}");
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert_eq!(fs_.file("/srv/f").unwrap(), b"old");
    assert_eq!(fs_.file("/srv/g"), None);
    assert!(e.here.join("f").exists() && e.here.join("g").exists());
}

#[test]
fn sftp_up_to_a_server_that_hangs_can_be_cancelled() {
    let fs_ = unix(&[]);
    fs_.tree.lock().unwrap().hang_write = Some(1);
    let e = env(&fs_);
    e.put("f", &vec![7; 2_000_000]);
    let mut ctl = Ctl::new();
    ctl.hook = Some(Box::new(|_| true));
    let r = e.up(JobKind::Copy, &["f"], &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
    assert_eq!(fs_.file("/srv/f"), None);
    no_parts(&fs_);
}

#[test]
fn sftp_up_of_a_file_that_changes_while_read_fails() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("f", &vec![7; 2_000_000]);
    let path = e.here.join("f");
    let mut ctl = Ctl::new();
    ctl.hook = Some(Box::new(move |_| {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"more").unwrap();
        false
    }));
    let r = e.up(JobKind::Move, &["f"], &mut ctl);
    assert!(said(&r, "바뀜"), "{r:?}");
    assert_eq!(fs_.file("/srv/f"), None);
    assert!(e.here.join("f").exists());
    no_parts(&fs_);
}

#[test]
fn sftp_up_merges_folders_and_asks_for_each_file() {
    let fs_ = unix(&[("/srv/d/a", file("old a")), ("/srv/d/keep", file("keep"))]);
    let e = env(&fs_);
    e.put("d/a", b"new a");
    e.put("d/b", b"new b");
    let mut ctl = Ctl::answering(&[ConflictAction::Skip]);
    let r = e.up(JobKind::Move, &["d"], &mut ctl);
    done(&r);
    assert_eq!(ctl.asked, [PathBuf::from("/srv/d/a")]);
    assert_eq!(fs_.file("/srv/d/a").unwrap(), b"old a");
    assert_eq!(fs_.file("/srv/d/b").unwrap(), b"new b");
    assert_eq!(fs_.file("/srv/d/keep").unwrap(), b"keep");
    assert!(e.here.join("d/a").exists() && e.here.join("d/b").exists());
    assert_eq!((r.skipped, r.done_sources.len()), (1, 0), "{r:?}");
}

#[test]
fn sftp_up_of_a_file_onto_a_folder_removes_nothing() {
    let fs_ = unix(&[("/srv/x/in", file("in")), ("/srv/y", file("y"))]);
    let e = env(&fs_);
    e.put("x", b"file");
    e.put("y/in", b"folder");
    let r = e.up(JobKind::Move, &["x", "y"], &mut Ctl::new());
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert!(said(&r, "폴더"), "{r:?}");
    assert_eq!(fs_.file("/srv/x/in").unwrap(), b"in");
    assert_eq!(fs_.file("/srv/y").unwrap(), b"y");
    assert!(e.here.join("x").exists() && e.here.join("y/in").exists());
    assert!(fs_.asked(13).is_empty() && fs_.asked(15).is_empty());
}

#[test]
fn sftp_up_does_not_enter_a_link_or_junction_to_a_folder() {
    let fs_ = unix(&[("/srv/away/x", file("x")), ("/srv/d", Node::Link("away"))]);
    let e = env(&fs_);
    e.put("d/new", b"new");
    let r = e.up(JobKind::Copy, &["d"], &mut Ctl::new());
    assert!(said(&r, "들어가지 않"), "{r:?}");
    assert_eq!(fs_.file("/srv/away/new"), None);

    let fs_ = windows(&[
        ("/C:/away/x", file("x")),
        ("/C:/srv/d", Node::Junction("/C:/away")),
    ]);
    let e = env(&fs_);
    e.put("d/new", b"new");
    let here = e.here.to_str().unwrap();
    let r = run(
        &e.spec(JobKind::Copy, true, here, &["d"], WIN),
        &mut Ctl::new(),
    );
    assert!(said(&r, "들어가지 않"), "{r:?}");
    assert_eq!(fs_.file("/C:/away/new"), None);
}

// (Windows has no local file of such a name to send)
#[cfg(unix)]
#[test]
fn sftp_up_to_windows_sends_no_name_windows_would_change() {
    let fs_ = windows(&[]);
    let e = env(&fs_);
    e.put("x:y", b"hidden");
    e.put("good", b"good");
    let here = e.here.to_str().unwrap();
    let spec = e.spec(JobKind::Move, true, here, &["x:y", "good"], WIN);
    let r = run(&spec, &mut Ctl::new());
    assert!(said(&r, "x:y"), "{r:?}");
    assert_eq!(fs_.file("/C:/srv/x"), None);
    assert_eq!(fs_.file("/C:/srv/good").unwrap(), b"good");
    assert!(e.here.join("x:y").exists());
    assert!(!e.here.join("good").exists());
}

#[cfg(unix)]
#[test]
fn sftp_up_links_go_to_a_unix_server_and_not_to_windows() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    std::os::unix::fs::symlink("../t get", e.here.join("l")).unwrap();
    done(&e.up(JobKind::Copy, &["l"], &mut Ctl::new()));
    assert!(matches!(fs_.node("/srv/l"), Some(Node::Link("../t get"))));
    no_parts(&fs_);

    let fs_ = windows(&[]);
    let e = env(&fs_);
    e.put("d/f", b"f");
    std::os::unix::fs::symlink("f", e.here.join("d/l")).unwrap();
    let here = e.here.to_str().unwrap();
    let r = run(
        &e.spec(JobKind::Move, true, here, &["d"], WIN),
        &mut Ctl::new(),
    );
    assert!(said(&r, "링크"), "{r:?}");
    assert_eq!(fs_.node("/C:/srv/d/l").map(|_| ()), None);
    assert!(e.here.join("d/f").exists(), "not all went: nothing trashed");
}

#[test]
fn sftp_up_move_trashes_what_went_through() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("d/f", b"f");
    let r = e.up(JobKind::Move, &["d"], &mut Ctl::new());
    done(&r);
    assert!(!e.here.join("d").exists());
    assert!(e.tmp.path().join("trash/d/f").exists());
    assert_eq!(r.done_sources, [e.here.join("d")]);
}

// ---- from the server ----

#[test]
fn sftp_down_copies_a_tree() {
    let quoted = format!("/srv/{QUOTED}");
    let fs_ = unix(&[
        ("/srv/d/in/one", file("one")),
        ("/srv/d/empty", file("")),
        (&quoted, file("two")),
    ]);
    let e = env(&fs_);
    let mut ctl = Ctl::new();
    let r = e.down(JobKind::Copy, &["d", QUOTED], &mut ctl);
    done(&r);
    assert_eq!(e.read("d/in/one").unwrap(), b"one");
    assert_eq!(e.read("d/empty").unwrap(), b"");
    assert_eq!(e.read(QUOTED).unwrap(), b"two");
    assert_eq!(e.listing().len(), 2, "no stage is left");
    assert_eq!(ctl.totals.unwrap().bytes, 6);
    assert_eq!(ctl.bytes, 6);
    let mtime = fs::metadata(e.here.join("d/in/one")).unwrap().modified();
    let want = std::time::UNIX_EPOCH + std::time::Duration::from_secs(3000);
    assert_eq!(mtime.unwrap(), want);
}

#[test]
fn sftp_down_replaces_only_after_the_answer() {
    let fs_ = unix(&[("/srv/f", file("new")), ("/srv/d/x", file("x"))]);
    let e = env(&fs_);
    e.put("f", b"old");
    e.put("d/mine", b"mine");
    let mut ctl = Ctl::answering(&[ConflictAction::Skip]);
    let r = e.down(JobKind::Move, &["f", "d"], &mut ctl);
    done(&r);
    assert_eq!(e.read("f").unwrap(), b"old");
    assert_eq!((e.read("d/mine").is_some(), e.read("d/x")), (true, None));
    assert_eq!(r.skipped, 2);
    assert!(fs_.asked(13).is_empty() && fs_.file("/srv/f").is_some());
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    let r = e.down(JobKind::Copy, &["f"], &mut ctl);
    done(&r);
    assert_eq!(e.read("f").unwrap(), b"new");
    assert_eq!(r.overwritten, 1);
}

#[test]
fn sftp_down_takes_no_hostile_name() {
    let fs_ = unix(&[("/srv/d/f", file("f"))]);
    let names = ["../out", "a/b", "nul\0l"].map(String::from);
    fs_.tree
        .lock()
        .unwrap()
        .listed
        .insert("/srv/d".into(), names.to_vec());
    let e = env(&fs_);
    let r = e.down(JobKind::Copy, &["d"], &mut Ctl::new());
    assert_eq!(e.read("d/f").unwrap(), b"f");
    assert!(!e.here.join("out").exists() && !e.here.join("d/a").exists());
    assert_eq!((r.partial, r.done_sources.len()), (1, 0), "{r:?}");
}

#[test]
fn sftp_down_of_a_doubled_name_fails_and_places_nothing() {
    let fs_ = unix(&[("/srv/d/f", file("f"))]);
    fs_.tree
        .lock()
        .unwrap()
        .listed
        .insert("/srv/d".into(), vec!["f".into()]);
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["d"], &mut Ctl::new());
    assert!(said(&r, "두 번"), "{r:?}");
    assert!(e.listing().is_empty());
    assert!(fs_.asked(13).is_empty());
}

#[test]
fn sftp_down_keeps_to_the_size_of_the_open() {
    // says more than it gives: it changed while it was read
    let fs_ = unix(&[("/srv/f", file("short"))]);
    fs_.tree.lock().unwrap().claimed.insert("/srv/f".into(), 50);
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["f"], &mut Ctl::new());
    assert!(said(&r, "바뀜"), "{r:?}");
    assert!(e.listing().is_empty());
    assert!(fs_.asked(13).is_empty());
    // gives more than it says: not read
    let mut fs_ = unix(&[("/srv/f", file("longer"))]);
    fs_.short = 2;
    fs_.tree.lock().unwrap().claimed.insert("/srv/f".into(), 4);
    let e = env(&fs_);
    done(&e.down(JobKind::Copy, &["f"], &mut Ctl::new()));
    assert_eq!(e.read("f").unwrap(), b"long");
}

#[test]
fn sftp_down_cancelled_leaves_the_destination_as_it_was() {
    let fs_ = unix(&[("/srv/f", Node::File(vec![7; 2_000_000]))]);
    let e = env(&fs_);
    e.put("f", b"old");
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    ctl.hook = Some(Box::new(|_| true));
    let r = e.down(JobKind::Move, &["f"], &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
    assert_eq!(e.read("f").unwrap(), b"old");
    assert_eq!(e.listing(), ["f"]);
    assert!(fs_.asked(13).is_empty());
}

#[test]
fn sftp_down_move_leaves_a_junction_and_its_target() {
    let fs_ = windows(&[
        ("/C:/away/precious", file("p")),
        ("/C:/srv/d/f", file("f")),
        ("/C:/srv/d/j", Node::Junction("/C:/away")),
    ]);
    let e = env(&fs_);
    let here = e.here.to_str().unwrap();
    let r = run(
        &e.spec(JobKind::Move, false, WIN, &["d"], here),
        &mut Ctl::new(),
    );
    assert_eq!(e.read("d/f").unwrap(), b"f");
    assert!(!e.here.join("d/j").exists());
    assert!(said(&r, "j"), "{r:?}");
    assert!(fs_.file("/C:/away/precious").is_some());
    assert!(fs_.node("/C:/srv/d/j").is_some(), "left");
    assert_eq!(fs_.file("/C:/srv/d/f"), None, "copied: deleted");
    assert_eq!((r.partial, r.done_sources.len()), (1, 0));
    // a junction chosen itself is not entered either
    let spec = e.spec(JobKind::Move, false, "/C:/srv/d", &["j"], here);
    run(&spec, &mut Ctl::new());
    assert!(fs_.file("/C:/away/precious").is_some());
    assert!(!e.here.join("j/precious").exists());
}

#[cfg(unix)]
#[test]
fn sftp_down_makes_links_and_opens_no_pipe() {
    let fs_ = unix(&[
        ("/srv/d/f", file("f")),
        ("/srv/d/l", Node::Link("f")),
        ("/srv/d/out", Node::Link("/etc")),
        ("/srv/d/p", Node::Special),
    ]);
    let e = env(&fs_);
    let r = e.down(JobKind::Copy, &["d"], &mut Ctl::new());
    let link = |n: &str| fs::read_link(e.here.join(n)).unwrap();
    assert_eq!(link("d/l"), PathBuf::from("f"));
    assert_eq!(link("d/out"), PathBuf::from("/etc"));
    assert!(!e.here.join("d/p").exists());
    assert!(fs_.asked(3).iter().all(|p| !p.ends_with("/p")));
    assert_eq!(r.partial, 1, "{r:?}");
}

#[test]
fn sftp_down_move_deletes_only_what_is_still_as_it_was() {
    let fs_ = unix(&[("/srv/d/a", file("a")), ("/srv/d/b", file("b"))]);
    let e = env(&fs_);
    let tree = fs_.tree.clone();
    let mut ctl = Ctl::new();
    // the second file is written to after it was read
    let mut steps = 0;
    ctl.hook = Some(Box::new(move |_| {
        steps += 1;
        if steps == 2 {
            tree.lock().unwrap().times.insert("/srv/d/a".into(), 9000);
        }
        false
    }));
    let r = e.down(JobKind::Move, &["d"], &mut ctl);
    assert_eq!(e.read("d/a").unwrap(), b"a");
    assert!(fs_.file("/srv/d/a").is_some(), "changed: kept");
    assert_eq!(fs_.file("/srv/d/b"), None);
    assert!(fs_.node("/srv/d").is_some());
    assert!(said(&r, "a"), "{r:?}");
    assert_eq!((r.partial, r.done_sources.len()), (1, 0));
}

#[test]
fn sftp_down_move_of_a_whole_folder_removes_it() {
    let fs_ = unix(&[("/srv/d/in/a", file("a")), ("/srv/d/l", Node::Link("in"))]);
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["d"], &mut Ctl::new());
    if cfg!(unix) {
        done(&r);
        assert_eq!(fs_.node("/srv/d").map(|_| ()), None);
        assert_eq!(r.done_sources, [PathBuf::from("/srv/d")]);
    }
}

#[test]
fn sftp_move_refuses_the_home_folder() {
    let fs_ = FakeFs::new("/srv/home/me", &[("/srv/home/me/f", file("f"))]);
    let e = env(&fs_);
    let here = e.here.to_str().unwrap();
    let r = run(
        &e.spec(JobKind::Move, false, "/srv", &["home"], here),
        &mut Ctl::new(),
    );
    assert!(said(&r, "홈"), "{r:?}");
    assert!(e.listing().is_empty() && fs_.asked(13).is_empty());
}

#[test]
fn sftp_server_to_server_is_refused() {
    let fs_ = unix(&[("/srv/f", file("f"))]);
    let e = env(&fs_);
    let mut spec = e.spec(JobKind::Copy, true, "/srv", &["f"], "/srv");
    spec.src = Side::Remote(sftp_session(FakeCmd::new(|_| ok("")), &fs_));
    let r = run(&spec, &mut Ctl::new());
    assert_eq!(r.outcome, OpOutcome::Failed(server_to_server_msg().into()));
}

#[test]
fn sftp_transfer_hands_over() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("f", b"f");
    let here = e.here.to_str().unwrap();
    let spec = e.spec(JobKind::Copy, true, here, &["f"], "/srv");
    done(&transfer::run(&spec, &mut Ctl::new()));
    assert_eq!(fs_.file("/srv/f").unwrap(), b"f");
    assert!(e.cmd.log.lock().unwrap().is_empty());
}

// ---- the real sftp-server, in a temporary folder ----

#[cfg(unix)]
#[test]
fn sftp_real_server_there_and_back_and_moves() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Some(server) = [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ]
    .iter()
    .find(|p| Path::new(p).exists()) else {
        eprintln!("skipped: no sftp-server");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [here, there, back] = ["here", "there", "back"].map(|n| root.join(n));
    for d in [&here, &there, &back] {
        fs::create_dir(d).unwrap();
    }
    let argv: Vec<std::ffi::OsString> = vec![server.into()];
    let cmd = FakeCmd::new(|_| ok(""));
    cmd.serve_sftp(move || crate::sftp::Sftp::start(&argv, std::time::Duration::from_secs(30)));
    let fake = unix(&[]);
    let target = sftp_session(FakeCmd::new(|_| ok("")), &fake).target.clone();
    let session = Arc::new(RemoteSession::new_sftp(
        "real".into(),
        target,
        cmd.clone(),
        crate::sftp::Sftp::start(
            &[std::ffi::OsString::from(server)],
            std::time::Duration::from_secs(30),
        )
        .unwrap(),
        false,
        root.join("home").into_os_string().into_encoded_bytes(),
    ));
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
    let files: [(&str, &[u8]); 5] = [
        ("d/한글 이름.txt", b"korean"),
        ("d/nested/deeper/q'uo\"te", b"quoted"),
        ("d/new\nline", b"newline"),
        ("d/empty", b""),
        ("d/big", &big),
    ];
    for (name, data) in files {
        fs::create_dir_all(here.join(name).parent().unwrap()).unwrap();
        fs::write(here.join(name), data).unwrap();
    }
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let keyed = here.join("d/한글 이름.txt");
    fs::File::options()
        .write(true)
        .open(&keyed)
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::set_permissions(&keyed, fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink("nested", here.join("d/link")).unwrap();
    let spec = |kind, src: Side, from: &Path, dst: Side, to: &Path| TransferSpec {
        kind,
        src,
        src_dir: from.into(),
        names: vec!["d".into()],
        dst,
        dest_dir: to.into(),
        trash: Arc::new(Trash(root.join("trash"))),
        rsync: Default::default(),
    };
    let remote = || Side::Remote(session.clone());
    let check = |at: &Path| {
        for (name, data) in files {
            assert!(fs::read(at.join(name)).unwrap() == data, "{name:?}");
        }
        let meta = fs::metadata(at.join("d/한글 이름.txt")).unwrap();
        assert_eq!(meta.mtime(), 1_000_000_000);
        assert_eq!(meta.mode() & 0o777, 0o600);
        let link = fs::read_link(at.join("d/link")).unwrap();
        assert_eq!(link, PathBuf::from("nested"));
    };
    let up = spec(JobKind::Copy, Side::Local, &here, remote(), &there);
    done(&run(&up, &mut Ctl::new()));
    check(&there);
    let down = spec(JobKind::Copy, remote(), &there, Side::Local, &back);
    done(&run(&down, &mut Ctl::new()));
    check(&back);
    // a move within the same folder would delete what it received
    let same = spec(JobKind::Move, remote(), &back, Side::Local, &back);
    let r = run(&same, &mut Ctl::answering(&[ConflictAction::Overwrite]));
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    check(&back);
    fs::remove_dir_all(&back).unwrap();
    fs::create_dir(&back).unwrap();
    let down = spec(JobKind::Move, remote(), &there, Side::Local, &back);
    done(&run(&down, &mut Ctl::new()));
    check(&back);
    assert!(!there.join("d").exists());
    let up = spec(JobKind::Move, Side::Local, &back, remote(), &there);
    done(&run(&up, &mut Ctl::new()));
    check(&there);
    assert!(!back.join("d").exists() && root.join("trash/d").exists());
}
