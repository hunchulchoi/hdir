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
    cancel: Arc<AtomicBool>,
    answers: VecDeque<ConflictAction>,
    asked: Vec<PathBuf>,
    totals: Option<Totals>,
    bytes: u64,
    /// Called with every step of progress; `true`: Esc.
    hook: Option<Hook>,
    /// What was shown without a byte moving.
    shown: Vec<PathBuf>,
    /// Esc once this is shown.
    esc_at: Option<&'static str>,
}

impl Ctl {
    fn new() -> Ctl {
        Ctl::answering(&[])
    }
    fn answering(a: &[ConflictAction]) -> Ctl {
        Ctl {
            cancel: Arc::new(AtomicBool::new(false)),
            answers: a.iter().copied().collect(),
            asked: Vec::new(),
            totals: None,
            bytes: 0,
            hook: None,
            shown: Vec::new(),
            esc_at: None,
        }
    }
}

impl OpControl for Ctl {
    fn on_progress(&mut self, delta: u64, current: &Path) {
        self.bytes += delta;
        if delta == 0 {
            self.shown.push(current.to_path_buf());
            if self.esc_at.is_some_and(|e| current.ends_with(e)) {
                self.cancel.store(true, Ordering::SeqCst);
            }
        }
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
    assert_eq!(fs_.file(&format!("/srv/{QUOTED}")).unwrap(), b"two");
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
    // the journal must know: trashing it would not bring the old file back
    // (by the very path the journal knows the item by)
    assert_eq!(r.tops.replaced.len(), 1);
    assert_eq!(r.tops.replaced, r.done_sources);
    // and which file landed, as it landed
    assert!(r.marks.seen(&e.here.join("f")).is_some());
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
    fs_.tree.lock().unwrap().grown.push("/srv/f".into());
    let e = env(&fs_);
    let r = e.down(JobKind::Copy, &["f"], &mut Ctl::new());
    done(&r);
    assert_eq!(e.read("f").unwrap(), b"long");
    let warned = "읽는 동안 파일이 바뀜: f".to_string();
    assert!(r.warnings.contains(&warned), "{r:?}");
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

/// A move deletes there, so it takes no more than a delete does.
#[test]
fn sftp_down_move_leaves_the_system_folders_of_windows() {
    let fs_ = windows(&[
        ("/C:/Windows/System32/x.dll", file("dll")),
        ("/C:/Windows/Temp/t.txt", file("t")),
    ]);
    let e = env(&fs_);
    let here = e.here.to_str().unwrap();
    for (dir, name) in [
        ("/C:/Windows", "System32"),
        ("/C:/Windows/System32", "x.dll"),
    ] {
        let spec = e.spec(JobKind::Move, false, dir, &[name], here);
        let r = run(&spec, &mut Ctl::new());
        assert!(said(&r, "시스템 폴더"), "{name}: {r:?}");
        assert_eq!(e.listing(), Vec::<String>::new());
    }
    assert_eq!(fs_.file("/C:/Windows/System32/x.dll").unwrap(), b"dll");
    // a copy takes nothing away
    let spec = e.spec(
        JobKind::Copy,
        false,
        "/C:/Windows/System32",
        &["x.dll"],
        here,
    );
    done(&run(&spec, &mut Ctl::new()));
    let spec = e.spec(JobKind::Move, false, "/C:/Windows/Temp", &["t.txt"], here);
    done(&run(&spec, &mut Ctl::new()));
    assert!(fs_.file("/C:/Windows/Temp/t.txt").is_none());
}

/// Windows takes `Windows.` for `Windows`: what is spelled in a way that
/// Windows cannot hold is not surely what it says.
#[test]
fn sftp_down_move_refuses_a_way_that_windows_reads_as_another() {
    let fs_ = windows(&[
        ("/C:/Windows./System32/x.dll", file("dll")),
        ("/C:/srv /f", file("f")),
    ]);
    let e = env(&fs_);
    let here = e.here.to_str().unwrap();
    for (dir, name) in [("/C:/Windows./System32", "x.dll"), ("/C:/srv ", "f")] {
        let spec = e.spec(JobKind::Move, false, dir, &[name], here);
        let r = run(&spec, &mut Ctl::new());
        assert!(said(&r, "확실하지 않음"), "{dir}: {r:?}");
        assert_eq!(e.listing(), Vec::<String>::new());
    }
    assert_eq!(fs_.file("/C:/Windows./System32/x.dll").unwrap(), b"dll");
    assert_eq!(fs_.file("/C:/srv /f").unwrap(), b"f");
}

/// The folder may be the home, seen through a junction.
#[test]
fn sftp_down_move_of_a_folder_on_windows_needs_a_surely_plain_way() {
    let fs_ = windows(&[
        ("/C:/Users/me/x", file("x")),
        ("/C:/srv/f", file("f")),
        ("/C:/j", Node::Junction("/C:/Users")),
        ("/C:/k", Node::Junction("/C:/srv")),
    ]);
    let e = env(&fs_);
    let here = e.here.to_str().unwrap();
    let r = run(
        &e.spec(JobKind::Move, false, "/C:/j", &["me"], here),
        &mut Ctl::new(),
    );
    assert!(said(&r, "확실하지 않음"), "{r:?}");
    assert_eq!(e.listing(), Vec::<String>::new());
    assert_eq!(fs_.file("/C:/Users/me/x").unwrap(), b"x");
    // a file is taken as it was chosen
    let spec = e.spec(JobKind::Move, false, "/C:/k", &["f"], here);
    done(&run(&spec, &mut Ctl::new()));
    assert!(fs_.file("/C:/srv/f").is_none());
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
    let kept = "d: 원본을 지우지 않음: /srv/d/a: 바뀌었음".to_string();
    assert!(r.warnings.contains(&kept), "{r:?}");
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

// ---- after the review ----

const SAME_UP: &str = "이 작업이 방금 쓴 파일과 같은 이름이라 보내지 않음";
const SAME_DOWN: &str = "이 작업이 방금 쓴 파일과 같은 이름이라 받지 않음";

/// Whether the disk of the test takes `a` and `A` for one name.
fn folds_case() -> bool {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("a"), "").unwrap();
    t.path().join("A").exists()
}

#[test]
fn sftp_down_never_replaces_what_the_job_has_put_there() {
    let mut pairs = vec![("Readme", "readme")];
    if cfg!(target_os = "macos") {
        pairs.push(("\u{e9}", "e\u{301}"));
    }
    for (first, second) in pairs {
        let fs_ = unix(&[
            (&format!("/srv/{first}"), file("first")),
            (&format!("/srv/{second}"), file("second")),
        ]);
        let e = env(&fs_);
        let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
        let r = e.down(JobKind::Move, &[first, second], &mut ctl);
        assert!(ctl.asked.is_empty(), "{r:?}");
        if folds_case() {
            assert_eq!(e.read(first).unwrap(), b"first", "{r:?}");
            assert!(said(&r, SAME_DOWN), "{r:?}");
            assert!(fs_.file(&format!("/srv/{second}")).is_some());
        } else {
            done(&r);
            assert_eq!(e.listing().len(), 2);
        }
    }
}

/// One name asked for twice stands for two that are one here, on any disk.
#[test]
fn sftp_down_never_replaces_its_own_file_even_without_file_numbers() {
    for told in [true, false] {
        let fs_ = unix(&[("/srv/f", file("first"))]);
        let e = env(&fs_);
        let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
        down::NO_ID.set(!told);
        let r = e.down(JobKind::Copy, &["f", "f"], &mut ctl);
        down::NO_ID.set(false);
        assert!(ctl.asked.is_empty(), "{told} {r:?}");
        assert!(said(&r, SAME_DOWN), "{told} {r:?}");
        assert_eq!((r.copied, r.overwritten), (1, 0), "{told} {r:?}");
    }
}

/// A name of the user, which the job did not make, is still asked about.
#[test]
fn sftp_down_without_file_numbers_asks_about_what_was_there() {
    let fs_ = unix(&[("/srv/f", file("new")), ("/srv/g", file("g"))]);
    let e = env(&fs_);
    e.put("f", b"old");
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    down::NO_ID.set(true);
    let r = e.down(JobKind::Copy, &["g", "f"], &mut ctl);
    down::NO_ID.set(false);
    done(&r);
    assert_eq!(ctl.asked.len(), 1, "{r:?}");
    assert_eq!(e.read("f").unwrap(), b"new");
}

/// Disks compare names by their capital letters; what only one of them takes
/// for the same is found to be another file by looking.
#[test]
fn sftp_names_that_some_disk_takes_for_one_are_known() {
    for (a, b) in [
        ("Readme", "README"),
        ("\u{e9}", "E\u{301}"),
        ("\u{3c2}", "\u{3c3}"),
        ("\u{17f}", "s"),
        ("\u{df}", "SS"),
        ("\u{131}", "I"),
        ("\u{212a}", "k"),
    ] {
        assert_eq!(fold(a.as_bytes()), fold(b.as_bytes()), "{a} {b}");
    }
    assert_ne!(fold(b"a"), fold(b"b"));
}

#[test]
fn sftp_down_of_two_names_in_a_folder_that_are_one_here_says_so() {
    let fs_ = unix(&[("/srv/d/A", file("1")), ("/srv/d/a", file("2"))]);
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["d"], &mut Ctl::new());
    if folds_case() {
        assert!(said(&r, SAME_DOWN), "{r:?}");
        assert!(e.listing().is_empty() && fs_.asked(13).is_empty());
    } else {
        done(&r);
    }
}

/// One local name sent twice stands for two that the server takes for one.
#[test]
fn sftp_up_never_replaces_what_the_job_has_put_there() {
    let fs_ = windows(&[]);
    fs_.tree.lock().unwrap().folds = true;
    let e = env(&fs_);
    e.put("Readme", b"first");
    e.put("Dir/in", b"in");
    // (the disk here takes these for the same, as the server does)
    let names = if folds_case() {
        ["Readme", "readme", "Dir", "dir"]
    } else {
        ["Readme", "Readme", "Dir", "Dir"]
    };
    let here = e.here.to_str().unwrap();
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite; 4]);
    let r = run(&e.spec(JobKind::Copy, true, here, &names, WIN), &mut ctl);
    assert!(ctl.asked.is_empty(), "{:?} {r:?}", ctl.asked);
    assert!(said(&r, SAME_UP), "{r:?}");
    assert_eq!(r.copied, 2, "{r:?}");
}

#[test]
fn sftp_up_to_a_server_that_tells_names_apart_sends_both() {
    if folds_case() {
        eprintln!("skipped: this disk has no two such names");
        return;
    }
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("a", b"1");
    e.put("A", b"2");
    done(&e.up(JobKind::Copy, &["a", "A"], &mut Ctl::new()));
    assert!(fs_.file("/srv/a").is_some() && fs_.file("/srv/A").is_some());
}

#[test]
fn sftp_down_of_a_file_without_a_size_fails() {
    let fs_ = unix(&[("/srv/f", file("data")), ("/srv/d/g", file("data"))]);
    fs_.tree.lock().unwrap().no_size = vec!["/srv/f".into(), "/srv/d/g".into()];
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["f", "d"], &mut Ctl::new());
    assert!(said(&r, "서버가 크기를 알려 주지 않음"), "{r:?}");
    assert!(e.listing().is_empty() && fs_.asked(13).is_empty(), "{r:?}");
}

#[cfg(unix)]
#[test]
fn sftp_up_into_the_source_itself_is_finite_and_keeps_the_source() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    let Some(e) = real(e) else { return };
    e.put("d/sub/f", b"f");
    let here = e.here.to_str().unwrap();
    let dest = format!("{here}/d/sub");
    let r = run(
        &e.spec(JobKind::Move, true, here, &["d"], &dest),
        &mut Ctl::new(),
    );
    assert!(e.here.join("d/sub/d/sub/f").exists(), "{r:?}");
    assert!(!e.here.join("d/sub/d/sub/d").exists(), "{r:?}");
    assert!(e.here.join("d/sub/f").exists(), "the source stays");
}

/// An item whose copy went into the next one must not be trashed with it.
#[cfg(unix)]
#[test]
fn sftp_up_move_keeps_a_source_the_job_has_written_into() {
    let e = env(&unix(&[]));
    let Some(e) = real(e) else { return };
    e.put("a/f", b"f");
    e.put("b/keep", b"k");
    let here = e.here.to_str().unwrap();
    let dest = format!("{here}/b");
    let spec = e.spec(JobKind::Move, true, here, &["a", "b"], &dest);
    let r = run(&spec, &mut Ctl::new());
    assert!(e.here.join("b/a/f").exists(), "{r:?}");
}

#[cfg(unix)]
#[test]
fn sftp_up_move_onto_itself_is_refused() {
    let e = env(&unix(&[]));
    let Some(e) = real(e) else { return };
    e.put("f", b"f");
    let here = e.here.to_str().unwrap();
    let mut ctl = Ctl::answering(&[ConflictAction::Overwrite]);
    let r = run(&e.spec(JobKind::Move, true, here, &["f"], here), &mut ctl);
    assert!(said(&r, "같은 폴더"), "{r:?}");
    assert!(ctl.asked.is_empty());
    assert_eq!(e.listing(), ["f"]);
}

/// `e` on the real `sftp-server` of this computer, which sees its folders.
#[cfg(unix)]
fn real(mut e: Env) -> Option<Env> {
    let server = [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ]
    .iter()
    .find(|p| Path::new(p).exists());
    let Some(server) = server else {
        eprintln!("skipped: no sftp-server");
        return None;
    };
    let argv: Vec<std::ffi::OsString> = vec![server.into()];
    let connect = move || crate::sftp::Sftp::start(&argv, std::time::Duration::from_secs(30));
    let target = e.session.target.clone();
    let cmd = FakeCmd::new(|_| ok(""));
    cmd.serve_sftp(connect.clone());
    let home = e.tmp.path().join("home").into_os_string();
    e.session = Arc::new(RemoteSession::new_sftp(
        "real".into(),
        target,
        cmd.clone(),
        connect().unwrap(),
        false,
        home.into_encoded_bytes(),
    ));
    e.cmd = cmd;
    Some(e)
}

#[test]
fn sftp_down_that_cannot_be_flushed_counts_nothing_and_stops() {
    let fs_ = unix(&[("/srv/f", file("f")), ("/srv/g", file("g"))]);
    let e = env(&fs_);
    let disk = Arc::new(crate::fs_ops::flush_tests::Recorder {
        fail: true,
        ..Default::default()
    });
    let r = crate::durable::with_disk(disk, || e.down(JobKind::Move, &["f", "g"], &mut Ctl::new()));
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert_eq!((r.copied, r.done_sources.len()), (0, 0), "{r:?}");
    assert_eq!(e.read("g"), None);
    assert!(fs_.asked(13).is_empty());
}

#[test]
fn sftp_down_move_without_times_keeps_the_source() {
    let fs_ = unix(&[("/srv/f", file("f"))]);
    fs_.tree.lock().unwrap().no_times = vec!["/srv/f".into()];
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["f"], &mut Ctl::new());
    assert_eq!(e.read("f").unwrap(), b"f");
    assert!(fs_.file("/srv/f").is_some(), "{r:?}");
    assert!(said(&r, "/srv/f"), "{r:?}");
}

#[test]
fn sftp_down_move_keeps_a_file_that_grew_while_it_was_read() {
    let fs_ = unix(&[("/srv/f", file("longer"))]);
    fs_.tree.lock().unwrap().claimed.insert("/srv/f".into(), 4);
    fs_.tree.lock().unwrap().grown.push("/srv/f".into());
    let e = env(&fs_);
    let r = e.down(JobKind::Move, &["f"], &mut Ctl::new());
    assert_eq!(e.read("f").unwrap(), b"long");
    assert!(said(&r, "읽는 동안 파일이 바뀜: f"), "{r:?}");
    assert!(fs_.file("/srv/f").is_some() && fs_.asked(13).is_empty());
}

#[test]
fn sftp_move_asks_the_server_where_the_source_really_is() {
    let fs_ = FakeFs::new(
        "/srv/home/me",
        &[
            ("/srv/home/me/f", file("f")),
            ("/srv/alias", Node::Link("/srv/home")),
        ],
    );
    let e = env(&fs_);
    let here = e.here.to_str().unwrap();
    let spec = e.spec(JobKind::Move, false, "/srv/alias", &["me"], here);
    let r = run(&spec, &mut Ctl::new());
    assert!(said(&r, "홈"), "{r:?}");
    assert!(e.listing().is_empty() && fs_.asked(13).is_empty());
}

#[cfg(unix)]
#[test]
fn sftp_local_home_is_found_behind_a_link() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real");
    fs::create_dir_all(real.join("home/a")).unwrap();
    std::os::unix::fs::symlink(&real, t.path().join("alias")).unwrap();
    let home = real.join("home");
    assert!(local_takes_home(&t.path().join("alias/home"), &home));
    assert!(!local_takes_home(&t.path().join("alias/home/a"), &home));
    // what cannot be told is refused
    assert!(local_takes_home(&t.path().join("gone/x"), &home));
}

#[test]
fn sftp_only_a_link_or_junction_stands_for_another_name() {
    for tag in [0xA000_000C_u32, 0xA000_0003] {
        assert!(stands_for_another(tag), "{tag:x}");
    }
    // cloud placeholders, deduplicated and compressed files
    for tag in [0x9000_001A_u32, 0x9000_601A, 0x8000_0013, 0x8000_0017, 0] {
        assert!(!stands_for_another(tag), "{tag:x}");
    }
}

#[test]
fn sftp_planning_counts_for_the_whole_job() {
    let fs_ = unix(&[
        ("/srv/a/1", file("1")),
        ("/srv/a/2", file("2")),
        ("/srv/b/1", file("1")),
        ("/srv/b/2", file("2")),
    ]);
    let e = env(&fs_);
    LIMIT.set(3);
    let r = e.down(JobKind::Copy, &["a", "b"], &mut Ctl::new());
    assert!(said(&r, "항목이 너무 많음"), "{r:?}");
    assert_eq!(e.listing(), ["a"]);
    e.put("c/1", b"1");
    e.put("c/2", b"2");
    e.put("e/1", b"1");
    e.put("e/2", b"2");
    let r = e.up(JobKind::Copy, &["c", "e"], &mut Ctl::new());
    LIMIT.set(ENTRIES);
    assert!(said(&r, "항목이 너무 많음"), "{r:?}");
    assert!(fs_.node("/srv/e").is_none());
}

#[test]
fn sftp_planning_shows_each_folder_and_can_be_cancelled() {
    let fs_ = unix(&[("/srv/a/deeper/deepest/f", file("f"))]);
    let e = env(&fs_);
    let mut ctl = Ctl::new();
    ctl.esc_at = Some("deeper");
    let r = e.down(JobKind::Move, &["a"], &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{:?} {r:?}", ctl.shown);
    assert!(fs_.asked(11).iter().all(|p| !p.ends_with("deepest")));
    assert!(e.listing().is_empty());
    e.put("u/deeper/deepest/f", b"f");
    let mut ctl = Ctl::new();
    ctl.esc_at = Some("deeper");
    let r = e.up(JobKind::Move, &["u"], &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled, "{:?} {r:?}", ctl.shown);
    assert!(fs_.node("/srv/u").is_none());
}

#[cfg(unix)]
#[test]
fn sftp_cancelled_job_still_tells_what_it_had_left() {
    let fs_ = unix(&[
        ("/srv/d/a", Node::Special),
        ("/srv/d/b", Node::File(vec![7; 2_000_000])),
    ]);
    let e = env(&fs_);
    let mut ctl = Ctl::new();
    ctl.hook = Some(Box::new(|_| true));
    let r = e.down(JobKind::Copy, &["d"], &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    assert!(said(&r, "/srv/d/a"), "{r:?}");

    let fs_ = windows(&[]);
    let e = env(&fs_);
    e.put("d/b", &vec![7; 2_000_000]);
    std::os::unix::fs::symlink("b", e.here.join("d/a")).unwrap();
    let here = e.here.to_str().unwrap();
    let mut ctl = Ctl::new();
    ctl.hook = Some(Box::new(|_| true));
    let r = run(&e.spec(JobKind::Copy, true, here, &["d"], WIN), &mut ctl);
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    assert!(said(&r, "d/a"), "{r:?}");
}

#[test]
fn sftp_up_unanswered_rename_of_a_file_is_looked_at() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("f", b"f");
    let mut ctl = Ctl::new();
    fs_.tree.lock().unwrap().mute_rename = Some((ctl.cancel.clone(), None));
    let r = e.up(JobKind::Copy, &["f"], &mut ctl);
    assert_eq!((r.copied, r.warnings.len()), (1, 0), "{r:?}");
    assert_eq!(fs_.file("/srv/f").unwrap(), b"f");
}

#[cfg(unix)]
#[test]
fn sftp_up_unanswered_rename_of_a_link_is_read_back() {
    for (theirs, copied) in [(None, 1), (Some("elsewhere"), 0)] {
        let fs_ = unix(&[]);
        let e = env(&fs_);
        std::os::unix::fs::symlink("mine", e.here.join("l")).unwrap();
        let mut ctl = Ctl::new();
        fs_.tree.lock().unwrap().mute_rename = Some((ctl.cancel.clone(), theirs));
        // (a copy: the Esc that ended the wait keeps a move's source anyway)
        let r = e.up(JobKind::Copy, &["l"], &mut ctl);
        assert_eq!(r.copied, copied, "{theirs:?} {r:?}");
    }
}

#[test]
fn sftp_listing_that_took_too_long_is_not_called_too_many() {
    let fs_ = unix(&[("/srv/d/f", file("f"))]);
    let e = env(&fs_);
    crate::sftp::LIST_TIME_OF_TEST.set(Some(std::time::Duration::ZERO));
    let r = e.down(JobKind::Copy, &["d"], &mut Ctl::new());
    crate::sftp::LIST_TIME_OF_TEST.set(None);
    assert!(said(&r, "목록을 읽는 데 너무 오래 걸림"), "{r:?}");
}

#[test]
fn sftp_up_folder_the_server_refuses_to_make() {
    let fs_ = unix(&[]);
    fs_.tree.lock().unwrap().denied.push("/srv/d".into());
    let e = env(&fs_);
    e.put("d/f", b"f");
    let r = e.up(JobKind::Move, &["d"], &mut Ctl::new());
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert!(e.here.join("d/f").exists());
    assert!(fs_.asked(6).is_empty());
}

#[test]
fn sftp_up_times_the_server_refuses_to_set_are_a_warning() {
    let fs_ = unix(&[]);
    fs_.tree.lock().unwrap().no_setstat = true;
    let e = env(&fs_);
    e.put("d/f", b"f");
    let r = e.up(JobKind::Copy, &["d"], &mut Ctl::new());
    done(&r);
    assert_eq!(fs_.file("/srv/d/f").unwrap(), b"f");
    assert!(said(&r, "옮기지 못함"), "{r:?}");
}

#[test]
fn sftp_down_cut_or_hung_places_nothing_and_keeps_the_source() {
    for hang in [false, true] {
        let fs_ = unix(&[("/srv/f", Node::File(vec![7; 2_000_000]))]);
        {
            let mut tree = fs_.tree.lock().unwrap();
            if hang {
                tree.hang_read = Some(1);
            } else {
                tree.cut_read = Some(1);
            }
        }
        let e = env(&fs_);
        let mut ctl = Ctl::new();
        if hang {
            ctl.hook = Some(Box::new(|_| true));
        }
        let r = e.down(JobKind::Move, &["f"], &mut ctl);
        if hang {
            assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
        } else {
            assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
        }
        assert!(e.listing().is_empty() && fs_.asked(13).is_empty());
        assert!(fs_.file("/srv/f").is_some());
    }
}

#[cfg(unix)]
#[test]
fn sftp_up_move_from_a_folder_that_takes_no_marker_sends_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("f", b"f");
    let mode = |m| fs::set_permissions(&e.here, fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    // (root writes anywhere)
    if fs::write(e.here.join("probe"), "").is_ok() {
        mode(0o700);
        return;
    }
    let r = e.up(JobKind::Move, &["f"], &mut Ctl::new());
    mode(0o700);
    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    assert!(
        fs_.node("/srv/f").is_none() && fs_.asked(6).is_empty(),
        "{r:?}"
    );
}

#[cfg(windows)]
#[test]
fn sftp_open_to_send_refuses_a_link() {
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join("f");
    fs::write(&file, "f").unwrap();
    assert!(open_plain(&file).is_ok());
    let link = t.path().join("l");
    // making one takes developer mode or an administrator
    if std::os::windows::fs::symlink_file(&file, &link).is_err() {
        eprintln!("skipped: no symlink");
        return;
    }
    assert!(open_plain(&link).is_err());
}

#[test]
fn sftp_cancelled_upload_names_the_item_that_could_not_be_planned() {
    let fs_ = unix(&[]);
    let e = env(&fs_);
    e.put("a", &vec![7; 2_000_000]);
    e.put("b/1", b"1");
    e.put("b/2", b"2");
    let mut ctl = Ctl::new();
    ctl.hook = Some(Box::new(|_| true));
    LIMIT.set(2);
    let r = e.up(JobKind::Copy, &["a", "b"], &mut ctl);
    LIMIT.set(ENTRIES);
    assert_eq!(r.outcome, OpOutcome::Cancelled);
    let want = format!(
        "{}: 항목이 너무 많음",
        crate::platform::shown(&e.here.join("b"))
    );
    assert!(r.warnings.contains(&want), "{r:?}");
}

// ---- what others may not read on the server ----

/// As `find ! -perm -004` / `-005` tells it for a server with `sh`.
#[test]
fn sftp_what_others_cannot_read_is_closed() {
    for (mode, folder, file) in [
        (0o755, false, false),
        (0o705, false, false),
        (0o644, true, false),
        (0o751, true, true),
        (0o750, true, true),
        (0o700, true, true),
        (0o640, true, true),
        (0o600, true, true),
        (0o100_600, true, true),
        (0o100_604, true, false),
        (0o041_777, false, false),
        (0, true, true),
    ] {
        assert_eq!(down::closed(Some(mode), true), folder, "folder {mode:o}");
        assert_eq!(down::closed(Some(mode), false), file, "file {mode:o}");
    }
    // a server that tells none (Windows)
    assert!(!down::closed(None, true) && !down::closed(None, false));
}

#[test]
fn sftp_what_is_in_a_closed_folder_goes_with_it() {
    let list = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
    let got = down::outermost(list(&["d/k/in/x", "d/k-2", "d/a", "d/k/y", "d/k", "d/k"]));
    assert_eq!(got, list(&["d/a", "d/k", "d/k-2"]));
    assert_eq!(down::outermost(Vec::new()), Vec::<PathBuf>::new());
}

/// Modes of a server as access rules of Windows. The destination lets
/// everyone in, so that what keeps to this user is seen to do so.
#[cfg(windows)]
mod closed_on_windows {
    use super::*;
    use crate::platform::test_lets_everyone_in as everyone;
    use std::cell::RefCell;
    use std::rc::Rc;

    const TOLD_ALL: &str = "서버의 권한을 모두 확인하지 못해";
    const TOLD_NONE: &str = "권한을 지정할 수 없어";

    fn open_env(fs_: &FakeFs) -> Env {
        let e = env(fs_);
        let o = std::process::Command::new("icacls")
            .arg(&e.here)
            .args(["/grant", "*S-1-1-0:(OI)(CI)(F)"])
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        e.put("probe", b"");
        assert!(everyone(&e.here.join("probe")));
        fs::remove_file(e.here.join("probe")).unwrap();
        e
    }

    fn chmod(fs_: &FakeFs, modes: &[(&str, u32)]) {
        let mut tree = fs_.tree.lock().unwrap();
        for (at, mode) in modes {
            tree.modes.insert((*at).into(), *mode);
        }
    }

    /// Asserts that these have rules of their own, for this user, SYSTEM and
    /// administrators only.
    fn own_rules(e: &Env, names: &[&str]) {
        let model = e.tmp.path().join("model");
        fs::write(&model, "").unwrap();
        crate::platform::make_private(&model).unwrap();
        // (a folder's rules say besides that they are handed down)
        let rules = |p: &Path| crate::platform::test_sddl(p).replace("OICI", "");
        for name in names {
            assert_eq!(rules(&e.here.join(name)), rules(&model), "{name}");
        }
    }

    /// Asserts who may read each; this user may read all of them.
    fn check(e: &Env, want: &[(&str, bool)]) {
        for (name, open) in want {
            let p = e.here.join(name);
            assert_eq!(everyone(&p), *open, "{name}");
            if p.is_file() {
                fs::read(&p).unwrap();
            } else {
                fs::read_dir(&p).unwrap();
            }
        }
    }

    fn tree() -> FakeFs {
        let fs_ = unix(&[
            ("/srv/d/key", file("key")),
            ("/srv/d/pub", file("pub")),
            ("/srv/d/p/in/f", file("in")),
            ("/srv/one", file("one")),
            ("/srv/two", file("two")),
        ]);
        chmod(
            &fs_,
            &[
                ("/srv/d/key", 0o600),
                ("/srv/d/p", 0o700),
                ("/srv/one", 0o640),
            ],
        );
        fs_
    }

    const WANT: [(&str, bool); 8] = [
        ("d", true),
        ("d/key", false),
        ("d/pub", true),
        ("d/p", false),
        ("d/p/in", false),
        ("d/p/in/f", false),
        ("one", false),
        ("two", true),
    ];

    #[test]
    fn sftp_down_keeps_closed_what_others_could_not_read() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let fs_ = tree();
            let e = open_env(&fs_);
            let r = e.down(kind, &["d", "one", "two"], &mut Ctl::new());
            done(&r);
            assert!(r.warnings.is_empty(), "{r:?}");
            check(&e, &WANT);
            own_rules(&e, &["d/key", "d/p", "one"]);
            assert_eq!(e.listing(), ["d", "one", "two"]);
            assert_eq!(fs_.file("/srv/one").is_none(), kind == JobKind::Move);
        }
    }

    /// Closed over an open file, and open over a closed one.
    #[test]
    fn sftp_down_over_a_file_goes_by_the_new_one() {
        let fs_ = tree();
        let e = open_env(&fs_);
        e.put("one", b"old");
        e.put("two", b"old");
        crate::platform::make_private(&e.here.join("two")).unwrap();
        let mut ctl = Ctl::answering(&[ConflictAction::Overwrite, ConflictAction::Overwrite]);
        done(&e.down(JobKind::Copy, &["one", "two"], &mut ctl));
        assert_eq!(e.read("one").unwrap(), b"one");
        check(&e, &[("one", false), ("two", true)]);
    }

    /// Nobody else can read it before it has its rules, nor after Esc.
    #[test]
    fn sftp_down_is_closed_while_it_fills_and_after_a_second_go() {
        let fs_ = tree();
        let e = open_env(&fs_);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (to, mut ctl) = (seen.clone(), Ctl::new());
        ctl.hook = Some(Box::new(move |p| {
            to.borrow_mut().push((p.to_path_buf(), everyone(p)));
            p.ends_with("p/in/f")
        }));
        let r = e.down(JobKind::Copy, &["d", "one"], &mut ctl);
        assert_eq!(r.outcome, OpOutcome::Cancelled, "{r:?}");
        let seen = seen.borrow();
        assert!(seen.iter().any(|(p, _)| p.ends_with("p/in/f")), "{seen:?}");
        assert!(seen.iter().all(|(_, open)| !open), "{seen:?}");
        assert!(e.listing().is_empty(), "nothing of it is left");
        done(&e.down(JobKind::Copy, &["d", "one", "two"], &mut Ctl::new()));
        check(&e, &WANT);
    }

    /// Closed on the server while it was read: as closed as one that was.
    #[test]
    fn sftp_down_sees_what_is_closed_meanwhile() {
        let fs_ = unix(&[("/srv/d/a", file("a")), ("/srv/f", file("f"))]);
        let e = open_env(&fs_);
        let at = fs_.clone();
        let mut ctl = Ctl::new();
        ctl.hook = Some(Box::new(move |_| {
            chmod(&at, &[("/srv/d", 0o700), ("/srv/f", 0o600)]);
            false
        }));
        done(&e.down(JobKind::Copy, &["f", "d"], &mut ctl));
        check(&e, &[("f", false), ("d", false), ("d/a", false)]);
    }

    #[test]
    fn sftp_down_of_a_folder_not_seen_again_is_closed_and_told() {
        let fs_ = unix(&[("/srv/d/a", file("a")), ("/srv/f", file("f"))]);
        let e = open_env(&fs_);
        let at = fs_.clone();
        let mut ctl = Ctl::new();
        ctl.hook = Some(Box::new(move |_| {
            at.tree.lock().unwrap().denied.push("/srv/d".into());
            false
        }));
        let r = e.down(JobKind::Copy, &["d", "f"], &mut ctl);
        done(&r);
        assert!(said(&r, TOLD_ALL), "{r:?}");
        check(&e, &[("d", false), ("d/a", false), ("f", true)]);
    }

    /// A disk without access rules (FAT).
    #[test]
    fn sftp_down_to_where_nothing_can_be_closed_says_so() {
        let e = open_env(&tree());
        down::NO_RULES.set(true);
        let r = e.down(JobKind::Copy, &["one"], &mut Ctl::new());
        let open = e.down(JobKind::Copy, &["two"], &mut Ctl::new());
        down::NO_RULES.set(false);
        done(&r);
        assert!(said(&r, TOLD_NONE) && said(&r, "one"), "{r:?}");
        assert!(open.warnings.is_empty(), "{open:?}");
        check(&e, &[("one", true), ("two", true)]);
    }

    /// The modes a Windows server shows are made up: not gone by.
    #[test]
    fn sftp_down_from_windows_follows_the_folder() {
        let fs_ = windows(&[("/C:/srv/d/f", file("f"))]);
        chmod(&fs_, &[("/C:/srv/d", 0o700), ("/C:/srv/d/f", 0o600)]);
        let e = open_env(&fs_);
        let here = e.here.to_str().unwrap();
        let r = run(
            &e.spec(JobKind::Copy, false, WIN, &["d"], here),
            &mut Ctl::new(),
        );
        done(&r);
        assert!(r.warnings.is_empty(), "{r:?}");
        check(&e, &[("d", true), ("d/f", true)]);
    }
}
