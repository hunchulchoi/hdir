//! Real ssh round trip. Ignored by default; run with
//! `HDIR_SSH_HOST=user@host cargo test --test ssh_real -- --ignored`
//! (key auth must work without prompts).

#![cfg(unix)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use hdir::panel::EntryKind;
use hdir::remote::{SshTarget, exec_argv, sh_quote};
use hdir::session::{self, Cmd, Established, SystemCmd};

/// Closes the master and removes the socket dir even if an assertion fails.
struct Cleanup {
    target: SshTarget,
    dir: PathBuf,
    owned_dir: bool,
    /// Holds the socket's parent dir; fields drop after `drop` ran, so the
    /// socket is still there for `ssh -O exit`.
    _tmp: Option<tempfile::TempDir>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let mut exit: Vec<OsString> = vec!["ssh".into(), "-O".into(), "exit".into()];
        exit.push("-o".into());
        let mut cp = OsString::from("ControlPath=");
        cp.push(&self.target.control_path);
        exit.push(cp);
        exit.push("--".into());
        exit.push((&self.target.host).into());
        let _ = SystemCmd.run(&exit);
        // The shared fallback dir (/tmp/hdir-<uid>) is left alone; the socket
        // vanishes with the master.
        if self.owned_dir {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn controlmaster_connect_list_and_exit() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let dir = PathBuf::from(format!("/tmp/hdir-it-{}", std::process::id()));
    let target = SshTarget {
        host,
        port: None,
        control_path: dir.join("cm-%C"),
    };
    session::ensure_control_dir(&target.control_path).unwrap();
    let _cleanup = Cleanup {
        target: target.clone(),
        dir,
        owned_dir: true,
        _tmp: None,
    };

    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    assert!(!session::master_alive(&*cmd, &target), "no master yet");
    session::start_master(&*cmd, &target).expect("ssh -fN");
    assert!(session::master_alive(&*cmd, &target), "master is up");

    let est = session::establish(&cmd, "it", target.clone(), Some("/tmp")).expect("establish");
    assert_eq!(est.start, PathBuf::from("/tmp"));
    println!(
        "remote os: {:?}, scp: {:?}",
        est.session.os, est.session.scp_mode
    );

    let (entries, skipped) = est
        .session
        .list(&est.start, true)
        .expect("list /tmp over ssh");
    println!("{} entries, {skipped} skipped", entries.len());
    assert_eq!(entries[0].name, "..");
    assert!(est.session.is_alive());

    // Kill the master: the next command is a disconnect, and revive fails.
    let mut exit: Vec<OsString> = vec!["ssh".into(), "-O".into(), "exit".into(), "-o".into()];
    let mut cp = OsString::from("ControlPath=");
    cp.push(&target.control_path);
    exit.push(cp);
    exit.push("--".into());
    exit.push((&target.host).into());
    assert_eq!(cmd.run(&exit).code, Some(0));
    assert!(!session::master_alive(&*cmd, &target), "master closed");
}

/// Master + control socket dir for one test. Each test gets its own short
/// socket dir under /tmp: the session's shared fallback (/tmp/hdir-<uid>,
/// used when $TMPDIR is too long, as on macOS) would hand every test the same
/// master, and the first test to finish would close it under the others.
fn connect(host: String) -> (Cleanup, Arc<dyn Cmd>, Established) {
    let tmp = tempfile::Builder::new()
        .prefix("hdir-it-")
        .tempdir_in("/tmp")
        .unwrap();
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let target = SshTarget {
        host,
        port: None,
        control_path: session::control_path(Some(tmp.path()), uid),
    };
    session::ensure_control_dir(&target.control_path).unwrap();
    let dir = target.control_path.parent().unwrap().to_path_buf();
    let owned_dir = dir.starts_with(tmp.path());
    assert!(owned_dir, "tests must not share a control socket: {dir:?}");
    let cleanup = Cleanup {
        target: target.clone(),
        dir,
        owned_dir,
        _tmp: Some(tmp),
    };
    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    session::start_master(&*cmd, &target).expect("ssh -fN");
    let est = session::establish(&cmd, "it", target, Some("/tmp")).expect("establish");
    (cleanup, cmd, est)
}

fn remote(cmd: &Arc<dyn Cmd>, target: &SshTarget, script: &[u8]) -> session::CmdOutput {
    cmd.run(&exec_argv(target, script))
}

/// Removes exactly the files the test created, then the (empty) directory.
struct RemoteTmp {
    cmd: Arc<dyn Cmd>,
    target: SshTarget,
    dir: String,
}

const FILES: [&str; 4] = ["normal.txt", "with space.txt", "한글 파일.txt", "link"];

impl Drop for RemoteTmp {
    fn drop(&mut self) {
        let q = |s: &str| String::from_utf8(sh_quote(s.as_bytes())).unwrap();
        let files: Vec<String> = FILES.iter().map(|f| q(f)).collect();
        let script = format!(
            "cd -- {d} && rm -f -- {f} && rmdir -- sub; cd / && rmdir -- {d}",
            d = q(&self.dir),
            f = files.join(" ")
        );
        let _ = remote(&self.cmd, &self.target, script.as_bytes());
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn lists_real_remote_files_with_odd_names() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    let target = est.session.target.clone();

    let made = remote(&cmd, &target, b"mktemp -d");
    assert_eq!(made.code, Some(0), "mktemp -d failed");
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _remote_tmp = RemoteTmp {
        cmd: Arc::clone(&cmd),
        target: target.clone(),
        dir: dir.clone(),
    };

    let q = |s: &str| String::from_utf8(sh_quote(s.as_bytes())).unwrap();
    let script = format!(
        "cd -- {} && printf hello > normal.txt && printf abc > {} && printf abcdefg > {} \
         && mkdir sub && ln -s sub link",
        q(&dir),
        q("with space.txt"),
        q("한글 파일.txt")
    );
    assert_eq!(remote(&cmd, &target, script.as_bytes()).code, Some(0));

    let (entries, skipped) = est
        .session
        .list(std::path::Path::new(&dir), true)
        .expect("list temp dir");
    assert_eq!(skipped, 0);
    let by = |n: &str| {
        entries
            .iter()
            .find(|e| e.name == n)
            .unwrap_or_else(|| panic!("{n} missing in {entries:?}"))
    };
    assert_eq!(entries[0].name, "..");
    assert_eq!(entries.len(), 1 + 5, "{entries:?}");
    assert_eq!(
        (by("normal.txt").kind.clone(), by("normal.txt").size),
        (EntryKind::File, 5)
    );
    assert_eq!(by("with space.txt").size, 3);
    assert_eq!(by("with space.txt").kind, EntryKind::File);
    assert_eq!(by("한글 파일.txt").size, 7);
    assert_eq!(by("sub").kind, EntryKind::Dir);
    assert_eq!(
        by("link").kind,
        EntryKind::Symlink {
            target_is_dir: true
        }
    );
}

/// Names the file operations test creates (and the cleanup removes by name).
const OPS_NAMES: [&str; 20] = [
    "open-dir",
    "race.txt",
    "tw",
    "tw\n",
    "mode600.txt",
    "hl-a",
    "hl-b",
    "up-link",
    "real-dir",
    "새 폴더 'q'",
    "moved dir",
    "t.txt",
    "bin.dat",
    "fifo",
    "broken",
    "edit me.txt",
    "target.txt",
    "ln-to-target",
    "exists.txt",
    "tmpdir-undo",
];

struct OpsTmp {
    cmd: Arc<dyn Cmd>,
    target: SshTarget,
    dir: String,
}

impl Drop for OpsTmp {
    fn drop(&mut self) {
        let q = |s: &str| String::from_utf8(sh_quote(s.as_bytes())).unwrap();
        let names: Vec<String> = OPS_NAMES.iter().map(|n| q(n)).collect();
        // Only the names this test created, relative to the (quoted) temp dir;
        // `&&` stops everything if the cd fails.
        let script = format!(
            "cd -- {d} && rm -rf -- {n} .hdir-edit.*; cd / && rmdir -- {d}",
            d = q(&self.dir),
            n = names.join(" ")
        );
        let _ = remote(&self.cmd, &self.target, script.as_bytes());
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn remote_file_operations_round_trip() {
    use hdir::preview::{Limits, Preview};
    use hdir::remote::{DELETE_PROTECTED, delete_check_cmd};
    use hdir::remote_ops as ops;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    let s = Arc::clone(&est.session);
    let target = s.target.clone();

    let made = remote(&cmd, &target, b"mktemp -d");
    assert_eq!(made.code, Some(0), "mktemp -d failed");
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _guard = OpsTmp {
        cmd: Arc::clone(&cmd),
        target: target.clone(),
        dir: dir.clone(),
    };
    let d = Path::new(&dir);
    let run = |script: &str| {
        let q = String::from_utf8(sh_quote(dir.as_bytes())).unwrap();
        let o = remote(&cmd, &target, format!("cd -- {q} && {script}").as_bytes());
        assert_eq!(
            o.code,
            Some(0),
            "{script}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).into_owned()
    };

    // mkdir (not -p): works once, then reports the existing name
    let made = ops::mkdir(&s, d, "새 폴더 'q'").expect("mkdir");
    assert_eq!(made, d.join("새 폴더 'q'"));
    assert!(
        ops::mkdir(&s, d, "새 폴더 'q'").is_err(),
        "mkdir must not be -p"
    );
    assert!(ops::mkdir(&s, d, "a/b").is_err());

    // rename: moves; refuses an existing target (file and dir alike)
    let moved = ops::rename(&s, &made, "moved dir").expect("rename");
    assert_eq!(moved, d.join("moved dir"));
    run("printf x > exists.txt && printf y > t.txt");
    let e = ops::rename(&s, &d.join("t.txt"), "exists.txt").unwrap_err();
    assert!(e.contains("이미 존재함"), "{e}");
    assert_eq!(run("cat exists.txt"), "x", "target untouched");
    let e = ops::rename(&s, &d.join("t.txt"), "moved dir").unwrap_err();
    assert!(e.contains("이미 존재함"), "{e}");
    assert_eq!(run("[ -f t.txt ] && echo still-there"), "still-there\n");

    // undo of mkdir = rmdir: only when empty
    run("mkdir tmpdir-undo && printf z > tmpdir-undo/f");
    assert!(ops::rmdir(&s, &d.join("tmpdir-undo")).is_err(), "not empty");
    run("rm -f -- tmpdir-undo/f && rmdir -- tmpdir-undo");
    ops::mkdir(&s, d, "tmpdir-undo").unwrap();
    ops::rmdir(&s, &d.join("tmpdir-undo")).expect("empty dir goes away");

    // preview: text / binary / special / broken link / dir
    run(
        "printf 'hello 한글\\nline2\\n' > t.txt && printf '\\000\\001\\002' > bin.dat \
         && mkfifo fifo && ln -s nowhere broken",
    );
    match ops::preview(&s, &d.join("t.txt"), Limits::PREVIEW) {
        Preview::Text { lines, truncated } => {
            assert_eq!(lines, vec!["hello 한글".to_string(), "line2".to_string()]);
            assert!(!truncated);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        ops::preview(&s, &d.join("bin.dat"), Limits::PREVIEW),
        Preview::Binary { size: 3, .. }
    ));
    assert_eq!(
        ops::preview(&s, &d.join("fifo"), Limits::PREVIEW),
        Preview::Binary {
            size: 0,
            kind: "특수 파일"
        }
    );
    assert_eq!(
        ops::preview(&s, &d.join("broken"), Limits::PREVIEW),
        Preview::Error("깨진 링크".into())
    );
    assert!(matches!(
        ops::preview(&s, &moved, Limits::PREVIEW),
        Preview::Info(m) if m.contains("항목 0개")
    ));
    assert!(ops::probe_text(&s, &d.join("fifo")).is_err());
    assert_eq!(ops::probe_text(&s, &d.join("t.txt")), Ok(true));
    assert_eq!(ops::probe_text(&s, &d.join("bin.dat")), Ok(false));

    // edit round trip: download -> change -> upload replaces atomically
    run("printf 'original' > 'edit me.txt' && chmod 640 'edit me.txt'");
    const MODE_OF: &str = "stat -c %a 'edit me.txt' 2>/dev/null || stat -f %Lp 'edit me.txt'";
    let mode_before = run(MODE_OF).trim().to_string();
    assert_eq!(mode_before, "640");
    let copy = ops::fetch(&s, &d.join("edit me.txt"), true).expect("download");
    assert_eq!(std::fs::read_to_string(&copy.local).unwrap(), "original");
    let stamp = copy.stamp.as_ref().expect("stamped for editing");
    assert!(!stamp.differs(&copy.local).unwrap());
    std::fs::write(&copy.local, "changed on the server").unwrap();
    assert!(stamp.differs(&copy.local).unwrap());
    ops::upload_replace(&s, &copy.local, &d.join("edit me.txt"), &copy.remote).expect("upload");
    assert_eq!(run("cat 'edit me.txt'"), "changed on the server");
    assert_eq!(
        run("ls -A | grep -c hdir-edit || true").trim(),
        "0",
        "no temp left"
    );
    assert_eq!(
        run(MODE_OF).trim(),
        mode_before,
        "permissions survive the upload"
    );

    // mode 600 survives too
    run("printf 'secret' > mode600.txt && chmod 600 mode600.txt");
    let m = |f: &str| {
        run(&format!("stat -c %a {f} 2>/dev/null || stat -f %Lp {f}"))
            .trim()
            .to_string()
    };
    let before = m("mode600.txt");
    let copy = ops::fetch(&s, &d.join("mode600.txt"), true).unwrap();
    std::fs::write(&copy.local, "secret edited").unwrap();
    ops::upload_replace(&s, &copy.local, &d.join("mode600.txt"), &copy.remote).unwrap();
    assert_eq!(run("cat mode600.txt"), "secret edited");
    assert_eq!(m("mode600.txt"), before);
    assert_eq!(before, "600");

    // hard-linked file: rewritten in place, the link survives
    run("printf 'shared' > hl-a && ln hl-a hl-b");
    let nlink = |f: &str| {
        run(&format!("stat -c %h {f} 2>/dev/null || stat -f %l {f}"))
            .trim()
            .to_string()
    };
    assert_eq!(nlink("hl-a"), "2");
    let copy = ops::fetch(&s, &d.join("hl-a"), true).unwrap();
    std::fs::write(&copy.local, "shared edited").unwrap();
    ops::upload_replace(&s, &copy.local, &d.join("hl-a"), &copy.remote).unwrap();
    assert_eq!(nlink("hl-a"), "2", "hard link count kept");
    assert_eq!(run("cat hl-b"), "shared edited");

    // symlink: the link survives and the target changes (target in another
    // directory, mode kept, no temp left in either place)
    run(
        "mkdir real-dir && printf 'before' > real-dir/target.txt && chmod 640 real-dir/target.txt \
         && ln -s real-dir/target.txt ln-to-target",
    );
    let copy = ops::fetch(&s, &d.join("ln-to-target"), true).expect("download via link");
    std::fs::write(&copy.local, "after").unwrap();
    ops::upload_replace(&s, &copy.local, &d.join("ln-to-target"), &copy.remote).unwrap();
    assert_eq!(
        run("[ -L ln-to-target ] && cat real-dir/target.txt"),
        "after"
    );
    assert_eq!(m("real-dir/target.txt"), "640");
    assert_eq!(
        run("ls -A . real-dir | grep -c hdir-edit || true").trim(),
        "0",
        "no temp left"
    );

    // changed on the server while editing: not replaced, theirs kept
    run("printf 'v1' > race.txt");
    let copy = ops::fetch(&s, &d.join("race.txt"), true).unwrap();
    run("printf 'v2' > race.txt");
    std::fs::write(&copy.local, "mine").unwrap();
    let e = ops::upload_replace(&s, &copy.local, &d.join("race.txt"), &copy.remote).unwrap_err();
    assert!(e.contains("원격 파일이 바뀌어"), "{e}");
    assert_eq!(run("cat race.txt"), "v2");
    assert_eq!(run("ls -A | grep -c hdir-edit || true").trim(), "0");

    // a directory anyone may write (not sticky): saving is refused up front
    run("mkdir open-dir && printf old > open-dir/f && chmod 777 open-dir");
    let copy = ops::fetch(&s, &d.join("open-dir/f"), true).unwrap();
    std::fs::write(&copy.local, "secret").unwrap();
    let e = ops::upload_replace(&s, &copy.local, &d.join("open-dir/f"), &copy.remote).unwrap_err();
    assert!(e.contains("다른 사용자가 쓸 수 있는"), "{e}");
    assert_eq!(run("cat open-dir/f"), "old");
    assert_eq!(
        run("ls -A open-dir | grep -c hdir-edit || true").trim(),
        "0"
    );

    // a directory whose name ends in a newline vs. its twin without it
    // (`$n` = "tw\n"; a bare `$(printf ...)` would drop the newline)
    const NL: &str = "n=$(printf 'tw\\nx'); n=${n%x}; ";
    run(&format!(
        "{NL}mkdir -- \"$n\" tw && printf keep > tw/f && printf keep > \"$n/f\""
    ));
    let twin = d.join("tw\n");
    let copy = ops::fetch(&s, &twin.join("f"), true).unwrap();
    std::fs::write(&copy.local, "edited").unwrap();
    ops::upload_replace(&s, &copy.local, &twin.join("f"), &copy.remote).unwrap();
    assert_eq!(run(&format!("{NL}cat -- \"$n/f\"")), "edited");
    assert_eq!(run("cat tw/f"), "keep", "the twin is untouched");
    ops::delete(&s, &twin, &[OsString::from("f")]).unwrap();
    assert_eq!(run(&format!("{NL}[ -e \"$n/f\" ] || cat tw/f")), "keep");

    // failure path: a vanished directory leaves nothing behind and errors
    let gone = d.join("moved dir").join("nope").join("f.txt");
    assert!(ops::upload_replace(&s, &copy.local, &gone, &copy.remote).is_err());

    // cd resolution
    assert_eq!(ops::resolve_cd(&s, d, "moved dir").unwrap(), moved);
    assert_eq!(ops::resolve_cd(&s, &moved, "..").unwrap(), d);
    assert!(ops::resolve_cd(&s, d, "does-not-exist").is_err());

    // delete: weird names go; the remote home and what is above it are refused
    let names: Vec<OsString> = ["moved dir", "exists.txt"].map(OsString::from).to_vec();
    ops::delete(&s, d, &names).expect("delete");
    assert_eq!(
        run("[ -e 'moved dir' ] || [ -e exists.txt ] || echo gone").trim(),
        "gone"
    );
    // Only the checks are sent: with the whole command, a fault in them would
    // delete a real home. (The command itself, on a home made for it:
    // `a_delete_never_takes_the_home_or_what_is_above_it` in src/remote.rs.)
    let checked = |cwd: &Path, name: &std::ffi::OsStr| {
        let (cwd, name) = (cwd.as_os_str().as_bytes(), name.as_bytes());
        remote(&cmd, &target, &delete_check_cmd(cwd, &[name])).code
    };
    let home = String::from_utf8(remote(&cmd, &target, b"printf %s \"$HOME\"").stdout).unwrap();
    let home = Path::new(&home);
    let (parent, name) = (home.parent().unwrap(), home.file_name().unwrap());
    assert_eq!(checked(parent, name), Some(DELETE_PROTECTED));
    // reaching the home's parent through a symlink in the panel cwd
    run("ln -s \"$(dirname \"$HOME\")\" up-link");
    assert_eq!(checked(&d.join("up-link"), name), Some(DELETE_PROTECTED));
    if let (Some(above), Some(name)) = (parent.parent(), parent.file_name()) {
        assert_eq!(checked(above, name), Some(DELETE_PROTECTED));
    }
    assert_eq!(checked(d, "t.txt".as_ref()), Some(0));
}

/// Answers every conflict with Overwrite and records progress.
struct Ctl {
    cancel: Arc<std::sync::atomic::AtomicBool>,
    conflicts: usize,
    bytes: u64,
}

impl hdir::fs_ops::OpControl for Ctl {
    fn on_progress(&mut self, delta: u64, _current: &std::path::Path) {
        self.bytes += delta;
    }
    fn is_cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn on_conflict(&mut self, _dest: &std::path::Path) -> hdir::fs_ops::ConflictAction {
        self.conflicts += 1;
        hdir::fs_ops::ConflictAction::Overwrite
    }
}

impl hdir::transfer::TransferCtl for Ctl {
    fn started(&mut self, _totals: hdir::fs_ops::Totals) {}
    fn cancel_flag(&self) -> &std::sync::atomic::AtomicBool {
        &self.cancel
    }
}

fn ctl() -> Ctl {
    Ctl {
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        conflicts: 0,
        bytes: 0,
    }
}

/// Removes the transfer test's fixed names, then the (empty) directory.
struct XferTmp {
    cmd: Arc<dyn Cmd>,
    target: SshTarget,
    dir: String,
}

impl Drop for XferTmp {
    fn drop(&mut self) {
        let q = String::from_utf8(sh_quote(self.dir.as_bytes())).unwrap();
        let script = format!("cd -- {q} && rm -rf -- in out big; cd / && rmdir -- {q}");
        let _ = remote(&self.cmd, &self.target, script.as_bytes());
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn transfers_round_trip() {
    use hdir::fs_ops::OpOutcome;
    use hdir::job::JobKind;
    use hdir::transfer::{Side, TransferSpec, run};
    use std::path::Path;

    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    let s = Arc::clone(&est.session);
    let target = s.target.clone();
    let made = remote(&cmd, &target, b"mktemp -d");
    assert_eq!(made.code, Some(0));
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _x = XferTmp {
        cmd: Arc::clone(&cmd),
        target: target.clone(),
        dir: dir.clone(),
    };
    let q = |p: &str| String::from_utf8(sh_quote(p.as_bytes())).unwrap();
    assert_eq!(
        remote(
            &cmd,
            &target,
            format!("cd -- {} && mkdir in out", q(&dir)).as_bytes()
        )
        .code,
        Some(0)
    );
    let rdir = PathBuf::from(&dir);
    let local = tempfile::tempdir().unwrap();
    let odd = "up file 'q' [1].txt";
    std::fs::write(local.path().join(odd), "hello").unwrap();
    std::fs::create_dir(local.path().join("updir")).unwrap();
    std::fs::write(local.path().join("updir/x"), "xyz").unwrap();
    let spec =
        |kind, src: Side, src_dir: &Path, names: &[&str], dst: Side, dest: &Path| TransferSpec {
            kind,
            src,
            src_dir: src_dir.to_path_buf(),
            names: names.iter().map(OsString::from).collect(),
            dst,
            dest_dir: dest.to_path_buf(),
            trash: hdir::trash::system_store(),
            rsync: Default::default(),
        };
    let remote_s = || Side::Remote(Arc::clone(&s));

    // up: a file with glob characters and a directory
    let r = run(
        &spec(
            JobKind::Copy,
            Side::Local,
            local.path(),
            &[odd, "updir"],
            remote_s(),
            &rdir.join("in"),
        ),
        &mut ctl(),
    );
    assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 2));
    let cat = |p: &str| remote(&cmd, &target, format!("cat -- {}", q(p)).as_bytes());
    assert_eq!(cat(&format!("{dir}/in/{odd}")).stdout, b"hello");
    assert_eq!(cat(&format!("{dir}/in/updir/x")).stdout, b"xyz");

    // up again with new content: the file is replaced (asked once); the
    // folder conflict is skipped, never merged
    std::fs::write(local.path().join(odd), "hello v2").unwrap();
    let mut c = ctl();
    let r = run(
        &spec(
            JobKind::Copy,
            Side::Local,
            local.path(),
            &[odd, "updir"],
            remote_s(),
            &rdir.join("in"),
        ),
        &mut c,
    );
    assert_eq!(
        (r.outcome, r.overwritten, r.skipped, c.conflicts),
        (OpOutcome::Done, 1, 1, 1)
    );
    assert_eq!(cat(&format!("{dir}/in/{odd}")).stdout, b"hello v2");
    assert!(
        r.warnings[0].contains("폴더는 덮어쓸 수 없어"),
        "{:?}",
        r.warnings
    );
    let staged = remote(
        &cmd,
        &target,
        format!(
            "cd -- {} && ls -A | grep -c hdir-xfer || true",
            q(&format!("{dir}/in"))
        )
        .as_bytes(),
    );
    assert_eq!(
        String::from_utf8_lossy(&staged.stdout).trim(),
        "0",
        "no stage left"
    );

    // a link at the target is replaced, not written through; a link in the
    // source travels as a link (the tar stream never follows it)
    let link = format!(
        "cd -- {} && printf keep > big && ln -s ../big in/lnk",
        q(&dir)
    );
    assert_eq!(remote(&cmd, &target, link.as_bytes()).code, Some(0));
    std::fs::write(local.path().join("lnk"), "mine").unwrap();
    std::fs::create_dir(local.path().join("linkdir")).unwrap();
    std::os::unix::fs::symlink("/etc", local.path().join("linkdir/etc-link")).unwrap();
    let r = run(
        &spec(
            JobKind::Copy,
            Side::Local,
            local.path(),
            &["lnk", "linkdir"],
            remote_s(),
            &rdir.join("in"),
        ),
        &mut ctl(),
    );
    assert_eq!(
        (r.outcome, r.copied, r.skipped),
        (OpOutcome::Done, 2, 0),
        "{:?}",
        r.warnings
    );
    let link = remote(
        &cmd,
        &target,
        format!("readlink -- {}", q(&format!("{dir}/in/linkdir/etc-link"))).as_bytes(),
    );
    assert_eq!(link.stdout, b"/etc\n", "the link itself, not /etc's files");
    assert_eq!(
        cat(&format!("{dir}/big")).stdout,
        b"keep",
        "link target untouched"
    );
    assert_eq!(cat(&format!("{dir}/in/lnk")).stdout, b"mine");
    let still_link = remote(
        &cmd,
        &target,
        format!("[ -L {} ]", q(&format!("{dir}/in/lnk"))).as_bytes(),
    );
    assert_ne!(still_link.code, Some(0), "the link itself was replaced");
    std::fs::remove_file(local.path().join("linkdir/etc-link")).unwrap();
    assert_eq!(
        remote(
            &cmd,
            &target,
            format!("rm -f -- {}", q(&format!("{dir}/in/lnk"))).as_bytes()
        )
        .code,
        Some(0)
    );

    // down
    let back = tempfile::tempdir().unwrap();
    let r = run(
        &spec(
            JobKind::Copy,
            remote_s(),
            &rdir.join("in"),
            &[odd, "updir"],
            Side::Local,
            back.path(),
        ),
        &mut ctl(),
    );
    assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 2));
    assert_eq!(std::fs::read(back.path().join(odd)).unwrap(), b"hello v2");
    assert_eq!(std::fs::read(back.path().join("updir/x")).unwrap(), b"xyz");

    // on the server: copy, then move (a rename, the source goes)
    let r = run(
        &spec(
            JobKind::Copy,
            remote_s(),
            &rdir.join("in"),
            &["updir"],
            remote_s(),
            &rdir.join("out"),
        ),
        &mut ctl(),
    );
    assert_eq!(r.outcome, OpOutcome::Done);
    assert_eq!(cat(&format!("{dir}/out/updir/x")).stdout, b"xyz");
    let r = run(
        &spec(
            JobKind::Move,
            remote_s(),
            &rdir.join("in"),
            &[odd],
            remote_s(),
            &rdir.join("out"),
        ),
        &mut ctl(),
    );
    assert_eq!((r.outcome, r.copied), (OpOutcome::Done, 1));
    assert_eq!(cat(&format!("{dir}/out/{odd}")).stdout, b"hello v2");
    assert_ne!(cat(&format!("{dir}/in/{odd}")).code, Some(0), "moved away");

    // move down: the remote source is deleted after the copy is checked
    let down = tempfile::tempdir().unwrap();
    let r = run(
        &spec(
            JobKind::Move,
            remote_s(),
            &rdir.join("out"),
            &["updir"],
            Side::Local,
            down.path(),
        ),
        &mut ctl(),
    );
    assert_eq!(
        (r.outcome, r.copied),
        (OpOutcome::Done, 1),
        "{:?}",
        r.warnings
    );
    assert_eq!(std::fs::read(down.path().join("updir/x")).unwrap(), b"xyz");
    assert_ne!(
        cat(&format!("{dir}/out/updir/x")).code,
        Some(0),
        "remote source gone"
    );

    // Esc during a big download stops scp quickly and leaves nothing behind
    // 4 GiB sparse: no disk on the server, long enough to be cut off anywhere
    let big = format!("cd -- {} && truncate -s 4G big", q(&dir));
    assert_eq!(remote(&cmd, &target, big.as_bytes()).code, Some(0));
    let c = ctl();
    let flag = Arc::clone(&c.cancel);
    let sink = tempfile::tempdir().unwrap();
    let watch = sink.path().to_path_buf();
    let cancelled_at = Arc::new(std::sync::Mutex::new(None));
    let at = Arc::clone(&cancelled_at);
    let saw_bytes = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw = Arc::clone(&saw_bytes);
    // Cancel as soon as the first bytes land in the stage.
    let stopper = std::thread::spawn(move || {
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_secs(30) {
            let started = std::fs::read_dir(&watch)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| std::fs::metadata(e.path().join("big")).is_ok_and(|m| m.len() > 0));
            if started {
                saw.store(true, std::sync::atomic::Ordering::SeqCst);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        *at.lock().unwrap() = Some(std::time::Instant::now());
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let mut c = c;
    let start = std::time::Instant::now();
    let r = run(
        &spec(
            JobKind::Copy,
            remote_s(),
            &rdir,
            &["big"],
            Side::Local,
            sink.path(),
        ),
        &mut c,
    );
    let done = std::time::Instant::now();
    stopper.join().unwrap();
    let took = start.elapsed();
    assert_eq!(r.outcome, OpOutcome::Cancelled, "took {took:?}");
    assert!(
        saw_bytes.load(std::sync::atomic::Ordering::SeqCst),
        "Esc came while bytes were arriving"
    );
    let at = cancelled_at.lock().unwrap().expect("cancel was requested");
    let after = done.saturating_duration_since(at);
    assert!(
        after < std::time::Duration::from_secs(5),
        "stopped {after:?} after Esc"
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_eq!(
        std::fs::read_dir(sink.path()).unwrap().count(),
        0,
        "stage removed"
    );
    assert!(s.is_alive(), "cancelling scp keeps the connection");
    assert!(s.list(&rdir, true).is_ok(), "the master still works");
}

// ---- following a file (HDIR-184): Follower -> ssh -> sh/tail on the server

/// Waits (a generous limit) until `seen` has `want`.
fn follow_until(f: &hdir::follow_src::Follower, want: &str, seen: &mut String) {
    use hdir::follow_src::Event;
    while !seen.contains(want) {
        match f.rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(Event::Data(d)) => seen.push_str(&String::from_utf8_lossy(&d)),
            Ok(_) => {}
            Err(e) => panic!("waiting for {want:?}: {e}; seen {seen:?}"),
        }
    }
}

/// How many `tail` processes on the server follow `file` (the pattern's
/// `[t]` keeps this check from counting itself).
fn follow_tails(cmd: &Arc<dyn Cmd>, target: &SshTarget, file: &str) -> usize {
    // the check's own shell has the file name in its arguments, so the word
    // `tail` is split in the pattern (`[t]ail`); a mktemp name has no regexp
    // characters
    let script = format!("ps -ax -o args= | grep -c \"[t]ail -[cn] [0-9]* -F -- {file}\"; true");
    let out = cmd.run(&exec_argv(target, script.as_bytes()));
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("ps/grep gave {:?} {:?}", out.stdout, out.stderr))
}

/// Removes exactly what the follow test made, then its folder.
struct FollowTmp(Arc<dyn Cmd>, SshTarget, String);

impl Drop for FollowTmp {
    fn drop(&mut self) {
        let q = String::from_utf8(sh_quote(self.2.as_bytes())).unwrap();
        let s = format!("cd -- {q} && rm -f -- follow.log follow.log.1; cd / && rmdir -- {q}");
        let _ = self.0.run(&exec_argv(&self.1, s.as_bytes()));
    }
}

fn follow_a_file(cmd: Arc<dyn Cmd>, session: Arc<hdir::session::RemoteSession>) {
    let target = session.target.clone();
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    assert_eq!(made.code, Some(0), "mktemp -d failed");
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _cleanup = FollowTmp(Arc::clone(&cmd), target.clone(), dir.clone());
    let qd = String::from_utf8(sh_quote(dir.as_bytes())).unwrap();
    let on_server = |script: String| {
        let out = cmd.run(&exec_argv(&target, script.as_bytes()));
        assert_eq!(out.code, Some(0), "{script}: {:?}", out.stderr);
    };
    on_server(format!("cd -- {qd} && printf 'first\\n' > follow.log"));

    let file = format!("{dir}/follow.log");
    let f = hdir::follow_remote::spawn(Arc::clone(&session), file.clone().into_bytes());
    let mut seen = String::new();
    follow_until(&f, "first", &mut seen);
    on_server(format!("cd -- {qd} && printf 'second\\n' >> follow.log"));
    follow_until(&f, "second", &mut seen);
    // a rotation: the new file's line comes
    on_server(format!(
        "cd -- {qd} && mv follow.log follow.log.1 && printf 'new file\\n' > follow.log"
    ));
    follow_until(&f, "new file", &mut seen);
    assert!(follow_tails(&cmd, &target, &file) >= 1, "it is running");

    // dropping the follower leaves no tail behind
    drop(f);
    let start = std::time::Instant::now();
    loop {
        if follow_tails(&cmd, &target, &file) == 0 {
            break;
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(60),
            "a tail for {file} is still running on the server"
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn follows_a_remote_file_and_leaves_no_tail_behind() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    follow_a_file(cmd, Arc::clone(&est.session));
}

// ---- disk usage of a remote folder (HDIR-188): du_remote -> ssh -> du

/// Removes exactly what the du test made (named files, then folders).
struct DuTmp(Arc<dyn Cmd>, SshTarget, String);

impl Drop for DuTmp {
    fn drop(&mut self) {
        let q = String::from_utf8(sh_quote(self.2.as_bytes())).unwrap();
        let s = format!(
            "cd -- {q} && rm -f -- 'sub dir/big file' \"한글 it's.txt\" ./-rf du && \
             rmdir -- 'sub dir'; cd / && rmdir -- {q}"
        );
        let _ = self.0.run(&exec_argv(&self.1, s.as_bytes()));
    }
}

/// How many processes on the server run `sleep <secs>` (the `[s]` keeps this
/// check from counting itself).
fn sleepers(cmd: &Arc<dyn Cmd>, target: &SshTarget, secs: u32) -> usize {
    let script = format!("ps -ax -o args= | grep -c \"^[s]leep {secs}$\"; true");
    let out = cmd.run(&exec_argv(target, script.as_bytes()));
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("ps/grep gave {:?} {:?}", out.stdout, out.stderr))
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn counts_a_remote_folder_with_du_and_leaves_no_du_behind() {
    use hdir::du::{Msg, Row};
    use std::time::Duration;

    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    let session = Arc::clone(&est.session);
    let target = session.target.clone();
    // everything happens inside a folder of its own
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    assert_eq!(made.code, Some(0), "mktemp -d failed");
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _cleanup_dir = DuTmp(Arc::clone(&cmd), target.clone(), dir.clone());
    let qd = String::from_utf8(sh_quote(dir.as_bytes())).unwrap();
    let on_server = |script: String| {
        let out = cmd.run(&exec_argv(&target, script.as_bytes()));
        assert_eq!(out.code, Some(0), "{script}: {:?}", out.stderr);
    };
    on_server(format!(
        "cd -- {qd} && mkdir 'sub dir' && head -c 204800 /dev/zero > 'sub dir/big file' \
         && head -c 20480 /dev/zero > \"한글 it's.txt\" && head -c 5 /dev/zero > ./-rf"
    ));

    // 1. the sizes
    let scan = hdir::du_remote::spawn(Arc::clone(&session), PathBuf::from(&dir));
    let mut rows: Vec<Row> = Vec::new();
    let mut end = None;
    while end.is_none() {
        let msg = scan
            .rx
            .recv_timeout(Duration::from_secs(60))
            .expect("a message");
        if let Msg::End { .. } = &msg {
            end = Some(msg.clone());
        }
        hdir::du::apply(&mut rows, &msg);
    }
    assert_eq!(
        end,
        Some(Msg::End {
            cancelled: false,
            error: None
        })
    );
    let size_of = |name: &str| {
        rows.iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("{name} in {rows:?}"))
    };
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|r| r.done && r.errors == 0), "{rows:?}");
    assert!(size_of("sub dir").size >= 200 * 1024, "{rows:?}");
    assert!(size_of("한글 it's.txt").size >= 20 * 1024, "{rows:?}");
    assert!(size_of("-rf").size > 0, "{rows:?}");
    drop(scan);

    // 2. closing the pane leaves no du running: a `du` that never ends (a
    // `sleep` of its own, with a number nobody else uses) is made in the
    // folder (it fails the probes on /dev/null, so the script takes its last
    // branch), and the real command runs with it in front in PATH
    let secs = 100_000 + std::process::id() % 50_000;
    on_server(format!(
        "cd -- {qd} && printf '#!/bin/sh\\ncase \"$*\" in */dev/null) exit 1;; esac\\nexec sleep {secs}\\n' > du \
         && chmod +x du"
    ));
    let slow = format!("PATH={qd}:\"$PATH\" ").into_bytes();
    let stream = session
        .follow_stream(&[slow, hdir::du_remote::du_cmd(dir.as_bytes())].concat())
        .expect("start");
    let start = std::time::Instant::now();
    while sleepers(&cmd, &target, secs) == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the slow du never started"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    stream.handle.kill();
    drop(stream);
    let start = std::time::Instant::now();
    while sleepers(&cmd, &target, secs) != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "a du (sleep {secs}) is still running on the server"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn rsync_transfers_special_names_and_conflicts() {
    use hdir::fs_ops::{ConflictAction, OpControl, OpOutcome, Totals};
    use hdir::job::JobKind;
    use hdir::rsync::RsyncConfig;
    use hdir::transfer::{Side, TransferCtl, TransferSpec, run};
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    struct SkipCtl {
        cancel: AtomicBool,
        conflicts: usize,
    }
    impl OpControl for SkipCtl {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn on_item_done(&mut self, _: &Path) {}
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            self.conflicts += 1;
            ConflictAction::Skip
        }
        fn is_cancelled(&self) -> bool {
            false
        }
    }
    impl TransferCtl for SkipCtl {
        fn started(&mut self, _: Totals) {}
        fn cancel_flag(&self) -> &AtomicBool {
            &self.cancel
        }
    }

    struct RsyncTmp {
        cmd: Arc<dyn Cmd>,
        target: SshTarget,
        dir: String,
        files: Vec<String>,
    }
    impl Drop for RsyncTmp {
        fn drop(&mut self) {
            let q = |p: &str| String::from_utf8(sh_quote(p.as_bytes())).unwrap();
            let qdir = q(&self.dir);
            let rm_list: Vec<String> = self.files.iter().map(|f| q(f)).collect();
            let script = format!(
                "cd -- {qdir}/up && rm -f -- {}; cd -- {qdir} && rmdir -- up; cd / && rmdir -- {qdir}",
                rm_list.join(" ")
            );
            let _ = remote(&self.cmd, &self.target, script.as_bytes());
        }
    }

    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    let s = Arc::clone(&est.session);
    let target = s.target.clone();

    let made = remote(&cmd, &target, b"mktemp -d");
    assert_eq!(made.code, Some(0));
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let safe_names = [
        "space name.txt",
        "it's quote.txt",
        "-leading-dash.txt",
        "한글 파일.txt",
    ];
    let glob_names = ["report[1].txt", "star*name.txt"];
    let decoy = "report1.txt";
    let mut all_remote_files: Vec<String> = safe_names
        .iter()
        .chain(glob_names.iter())
        .map(|s| (*s).to_string())
        .collect();
    all_remote_files.push(decoy.to_string());
    let _x = RsyncTmp {
        cmd: Arc::clone(&cmd),
        target: target.clone(),
        dir: dir.clone(),
        files: all_remote_files,
    };
    let q = |p: &str| String::from_utf8(sh_quote(p.as_bytes())).unwrap();
    assert_eq!(
        remote(
            &cmd,
            &target,
            format!(
                "cd -- {} && mkdir up && printf 'decoy' > up/{}",
                q(&dir),
                q(decoy)
            )
            .as_bytes()
        )
        .code,
        Some(0)
    );

    let local_src = tempfile::tempdir().unwrap();
    let local_dst = tempfile::tempdir().unwrap();
    for (i, n) in safe_names.iter().chain(glob_names.iter()).enumerate() {
        std::fs::write(local_src.path().join(n), format!("body-{i}")).unwrap();
    }
    let rsync_cfg = RsyncConfig {
        enabled: true,
        compress: true,
        partial: true,
        respect_gitignore: false,
        exclude: Vec::new(),
    };

    // 1. Rsync-safe batch: must actually run via rsync on both upload and download.
    let up_safe = TransferSpec {
        kind: JobKind::Copy,
        src: Side::Local,
        src_dir: local_src.path().to_path_buf(),
        names: safe_names.iter().map(OsString::from).collect(),
        dst: Side::Remote(Arc::clone(&s)),
        dest_dir: PathBuf::from(&dir).join("up"),
        trash: hdir::trash::system_store(),
        rsync: rsync_cfg.clone(),
    };
    let mut c_up = SkipCtl {
        cancel: AtomicBool::new(false),
        conflicts: 0,
    };
    let r_up = run(&up_safe, &mut c_up);
    assert_eq!(r_up.outcome, OpOutcome::Done, "{:?}", r_up.warnings);
    assert!(
        hdir::transfer::last_run_used_rsync(),
        "rsync-safe upload should use rsync"
    );
    assert_eq!(r_up.copied, safe_names.len(), "{r_up:?}");
    for (i, n) in safe_names.iter().enumerate() {
        let got = remote(
            &cmd,
            &target,
            format!("cat -- {}", q(&format!("{dir}/up/{n}"))).as_bytes(),
        );
        assert_eq!(got.stdout, format!("body-{i}").as_bytes(), "remote {n}");
    }

    let down_safe = TransferSpec {
        kind: JobKind::Copy,
        src: Side::Remote(Arc::clone(&s)),
        src_dir: PathBuf::from(&dir).join("up"),
        names: safe_names.iter().map(OsString::from).collect(),
        dst: Side::Local,
        dest_dir: local_dst.path().to_path_buf(),
        trash: hdir::trash::system_store(),
        rsync: rsync_cfg.clone(),
    };
    let mut c_down = SkipCtl {
        cancel: AtomicBool::new(false),
        conflicts: 0,
    };
    let r_down = run(&down_safe, &mut c_down);
    assert_eq!(r_down.outcome, OpOutcome::Done, "{:?}", r_down.warnings);
    assert!(
        hdir::transfer::last_run_used_rsync(),
        "rsync-safe download should use rsync"
    );
    assert_eq!(r_down.copied, safe_names.len(), "{r_down:?}");
    for (i, n) in safe_names.iter().enumerate() {
        assert_eq!(
            std::fs::read_to_string(local_dst.path().join(n)).unwrap(),
            format!("body-{i}"),
            "local {n}"
        );
    }

    // 2. Glob batch: upload then download; download must fall back to built-in
    // so server-side globbing never pulls decoy `report1.txt`.
    let up_glob = TransferSpec {
        kind: JobKind::Copy,
        src: Side::Local,
        src_dir: local_src.path().to_path_buf(),
        names: glob_names.iter().map(OsString::from).collect(),
        dst: Side::Remote(Arc::clone(&s)),
        dest_dir: PathBuf::from(&dir).join("up"),
        trash: hdir::trash::system_store(),
        rsync: rsync_cfg.clone(),
    };
    let mut c_ug = SkipCtl {
        cancel: AtomicBool::new(false),
        conflicts: 0,
    };
    let r_ug = run(&up_glob, &mut c_ug);
    assert_eq!(r_ug.outcome, OpOutcome::Done, "{:?}", r_ug.warnings);
    assert_eq!(r_ug.copied, glob_names.len(), "{r_ug:?}");

    let down_glob = TransferSpec {
        kind: JobKind::Copy,
        src: Side::Remote(Arc::clone(&s)),
        src_dir: PathBuf::from(&dir).join("up"),
        names: glob_names.iter().map(OsString::from).collect(),
        dst: Side::Local,
        dest_dir: local_dst.path().to_path_buf(),
        trash: hdir::trash::system_store(),
        rsync: rsync_cfg.clone(),
    };
    let mut c_dg = SkipCtl {
        cancel: AtomicBool::new(false),
        conflicts: 0,
    };
    let r_dg = run(&down_glob, &mut c_dg);
    assert_eq!(r_dg.outcome, OpOutcome::Done, "{:?}", r_dg.warnings);
    assert!(
        !hdir::transfer::last_run_used_rsync(),
        "glob download must fall back to built-in transfer"
    );
    assert_eq!(r_dg.copied, glob_names.len(), "{r_dg:?}");
    assert!(
        !local_dst.path().join(decoy).exists(),
        "decoy report1.txt must not be pulled by report[1].txt"
    );
    for (idx, n) in glob_names.iter().enumerate() {
        let i = safe_names.len() + idx;
        assert_eq!(
            std::fs::read_to_string(local_dst.path().join(n)).unwrap(),
            format!("body-{i}"),
            "local {n}"
        );
    }

    // 3. Existing-destination conflict: must NOT silently overwrite; falls back
    // to built-in conflict flow and respects Skip.
    std::fs::write(local_dst.path().join("space name.txt"), "local-newer").unwrap();
    let mut c_conflict = SkipCtl {
        cancel: AtomicBool::new(false),
        conflicts: 0,
    };
    let conflict_spec = TransferSpec {
        kind: JobKind::Copy,
        src: Side::Remote(Arc::clone(&s)),
        src_dir: PathBuf::from(&dir).join("up"),
        names: vec![OsString::from("space name.txt")],
        dst: Side::Local,
        dest_dir: local_dst.path().to_path_buf(),
        trash: hdir::trash::system_store(),
        rsync: rsync_cfg,
    };
    let r_conflict = run(&conflict_spec, &mut c_conflict);
    assert_eq!(r_conflict.outcome, OpOutcome::Done);
    assert!(!hdir::transfer::last_run_used_rsync());
    assert_eq!(c_conflict.conflicts, 1, "must prompt on existing dest");
    assert_eq!(r_conflict.skipped, 1);
    assert_eq!(
        std::fs::read_to_string(local_dst.path().join("space name.txt")).unwrap(),
        "local-newer"
    );
}

// ---- the shell in a panel on a server (HDIR-406)

/// Removes the (empty) folder the test made.
struct EmptyDir(Arc<dyn Cmd>, SshTarget, String);

impl Drop for EmptyDir {
    fn drop(&mut self) {
        let q = String::from_utf8(sh_quote(self.2.as_bytes())).unwrap();
        let _ = self
            .0
            .run(&exec_argv(&self.1, format!("rmdir -- {q}").as_bytes()));
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn the_panel_shell_tells_what_runs_in_it_and_leaves_nothing_behind() {
    use hdir::shellpane::pty::{self, Front, Pty};
    use hdir::shellpane::server::{ServerPty, parse_answer, question};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    // a length nothing else on the server sleeps for
    const SECS: u32 = 86_406;
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let (_cleanup, cmd, est) = connect(host);
    let target = est.session.target.clone();
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    assert_eq!(made.code, Some(0), "mktemp -d failed");
    let dir = String::from_utf8(made.stdout).unwrap();
    let dir = dir.trim_end().to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'), "{dir:?}");
    let _cleanup_dir = EmptyDir(Arc::clone(&cmd), target.clone(), dir.clone());

    let argv = hdir::remote::remote_panel_shell_argv(&target, dir.as_bytes(), true);
    let (set, remove) = pty::shell_env(std::env::vars_os().map(|(name, _)| name), true);
    let ssh = pty::spawn(&argv, "/".as_ref(), &set, &remove, 24, 80).unwrap();
    let session = Arc::clone(&est.session);
    let ask = move |pid| {
        let out = session.exec_cancellable_quiet(&question(pid), &AtomicBool::new(false));
        parse_answer(&out.ok()?.stdout)
    };
    let mut shell = ServerPty::new(Box::new(ssh), Arc::new(ask), Instant::now);
    let until = |shell: &mut ServerPty, what: &str, ok: &dyn Fn(&ServerPty) -> bool| {
        let start = Instant::now();
        while !ok(shell) {
            let text = shell.screen().lock().unwrap().text();
            assert!(start.elapsed() < Duration::from_secs(30), "{what}:\n{text}");
            shell.take_changed();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until(&mut shell, "the prompt", &|s| s.front() == Front::Shell);
    assert_eq!(shell.folder(), Some(PathBuf::from(&dir)));
    println!("the server's shell: {:?}", shell.program());
    // (nothing of this goes into the history of the server's user)
    shell.send(b" unset HISTFILE\r");
    until(&mut shell, "the prompt again", &|s| {
        s.front() == Front::Shell
    });
    shell.send(format!(" cd /; echo \"[$COLORTERM]\"; sleep {SECS}\r").as_bytes());
    until(&mut shell, "the program", &|s| s.front() == Front::Program);
    assert_eq!(shell.folder(), Some(PathBuf::from("/")));
    let text = shell.screen().lock().unwrap().text();
    assert!(text.contains("[truecolor]"), "{text}");
    assert_eq!(sleepers(&cmd, &target, SECS), 1);
    // ended here, it and what runs in it end there
    shell.end();
    shell.finish();
    let start = Instant::now();
    while sleepers(&cmd, &target, SECS) != 0 {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "it goes on there"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}
