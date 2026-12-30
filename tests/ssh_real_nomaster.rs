//! The no-ControlMaster mode (what Windows uses) against a real server:
//! every command is its own login. Ignored by default; run with
//! `HDIR_SSH_HOST=user@host cargo test --test ssh_real_nomaster -- --ignored`
//! (key authentication must work without prompts).
//!
//! On Windows run it with a console: over ssh that is `ssh -tt <pc> ...`
//! (HDIR-276). Win32-OpenSSH's ssh.exe started by a process that has no
//! console (a plain `ssh <pc> 'cargo test ...'`) passes on only the first
//! line of a stream through a stdout pipe, and nothing at all while its
//! stdin is an open pipe that has had no data: the follow test then times
//! out after "first". With a console every combination streams, as it does
//! for `hdir` in a terminal and for `hdir-gui` (a console program too).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use hdir::fs_ops::{ConflictAction, OpControl, OpOutcome, Totals};
use hdir::job::JobKind;
use hdir::remote::{SshTarget, exec_argv, sh_quote, uses_master};
use hdir::session::{self, Cmd, SystemCmd};
use hdir::transfer::{Side, TransferCtl, TransferSpec, run};

struct Ctl(AtomicBool);

impl OpControl for Ctl {
    fn on_progress(&mut self, _: u64, _: &std::path::Path) {}
    fn is_cancelled(&self) -> bool {
        false
    }
    fn on_conflict(&mut self, _: &std::path::Path) -> ConflictAction {
        ConflictAction::Overwrite
    }
}

impl TransferCtl for Ctl {
    fn started(&mut self, _: Totals) {}
    fn cancel_flag(&self) -> &AtomicBool {
        &self.0
    }
}

/// A decomposed (NFD) name, as macOS makes them.
const NFD: &str = "\u{1112}\u{1161}\u{11ab}e\u{301}.txt";

/// Removes the fixed names the tests make, then the folder.
struct RemoteDir(Arc<dyn Cmd>, SshTarget, String);

impl Drop for RemoteDir {
    fn drop(&mut self) {
        let q = String::from_utf8(sh_quote(self.2.as_bytes())).unwrap();
        let nfd = String::from_utf8(sh_quote(NFD.as_bytes())).unwrap();
        // (`hd-tree`: a folder only the test on Windows makes)
        let s = format!(
            "cd -- {q} && rm -rf -- up.txt down.txt secret.txt '한글 받기.txt' hd-tree {nfd}; \
             cd / && rmdir -- {q}"
        );
        let out = self.0.run(&exec_argv(&self.1, s.as_bytes()));
        // said, not a panic, as a test may be failing; past the capture of
        // passing tests, or nobody would see it
        if out.code != Some(0) {
            use std::io::Write;
            let why = String::from_utf8_lossy(&out.stderr);
            let _ = writeln!(std::io::stderr(), "left on the server: {}: {why}", self.2);
        }
    }
}

#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn every_command_logs_in_on_its_own() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let target = SshTarget {
        host,
        port: None,
        control_path: PathBuf::new(),
    };
    assert!(!uses_master(&target));
    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    assert!(
        session::master_alive(&*cmd, &target),
        "a non-interactive login works"
    );
    let est = session::establish(&cmd, "it", target.clone(), Some("/tmp")).expect("establish");
    let s = Arc::clone(&est.session);
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    assert_eq!(made.code, Some(0));
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'));
    let _cleanup = RemoteDir(Arc::clone(&cmd), target.clone(), dir.clone());
    let entries = s
        .list(std::path::Path::new(&dir), true)
        .expect("list")
        .entries;
    assert_eq!(entries.len(), 1, "only .. in a fresh folder");

    let local = tempfile::tempdir().unwrap();
    std::fs::write(local.path().join("up.txt"), "from here").unwrap();
    let spec = |src: Side, src_dir: PathBuf, name: &str, dst: Side, dest: PathBuf| TransferSpec {
        kind: JobKind::Copy,
        src,
        src_dir,
        names: vec![OsString::from(name)],
        dst,
        dest_dir: dest,
        trash: hdir::trash::system_store(),
        rsync: Default::default(),
    };
    let ctl = || Ctl(AtomicBool::new(false));
    let r = run(
        &spec(
            Side::Local,
            local.path().into(),
            "up.txt",
            Side::Remote(Arc::clone(&s)),
            dir.clone().into(),
        ),
        &mut ctl(),
    );
    assert_eq!(
        (r.outcome, r.copied),
        (OpOutcome::Done, 1),
        "{:?}",
        r.warnings
    );
    let mk = format!(
        "cd -- {} && printf 'from there' > down.txt",
        String::from_utf8(sh_quote(dir.as_bytes())).unwrap()
    );
    assert_eq!(cmd.run(&exec_argv(&target, mk.as_bytes())).code, Some(0));
    let back = tempfile::tempdir().unwrap();
    let r = run(
        &spec(
            Side::Remote(Arc::clone(&s)),
            dir.clone().into(),
            "down.txt",
            Side::Local,
            back.path().into(),
        ),
        &mut ctl(),
    );
    assert_eq!(
        (r.outcome, r.copied),
        (OpOutcome::Done, 1),
        "{:?}",
        r.warnings
    );
    assert_eq!(
        std::fs::read(back.path().join("down.txt")).unwrap(),
        b"from there"
    );
    // a decomposed name received alone keeps its name (Windows' tar.exe would
    // compose it, HDIR-132)
    let nfd = NFD;
    let mk = format!(
        "cd -- {} && printf 'nfd' > {}",
        String::from_utf8(sh_quote(dir.as_bytes())).unwrap(),
        String::from_utf8(sh_quote(nfd.as_bytes())).unwrap()
    );
    assert_eq!(cmd.run(&exec_argv(&target, mk.as_bytes())).code, Some(0));
    let r = run(
        &spec(
            Side::Remote(Arc::clone(&s)),
            dir.clone().into(),
            nfd,
            Side::Local,
            back.path().into(),
        ),
        &mut ctl(),
    );
    assert_eq!(
        (r.outcome, r.copied),
        (OpOutcome::Done, 1),
        "{:?}",
        r.warnings
    );
    assert_eq!(std::fs::read(back.path().join(nfd)).unwrap(), b"nfd");
    let up = s
        .exec(
            format!(
                "cat -- {}/up.txt",
                String::from_utf8(sh_quote(dir.as_bytes())).unwrap()
            )
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(up.stdout, b"from here");
    // a move down: checked (fingerprint, entry count), then deleted there
    let moved = tempfile::tempdir().unwrap();
    let mut m = spec(
        Side::Remote(Arc::clone(&s)),
        dir.clone().into(),
        "up.txt",
        Side::Local,
        moved.path().into(),
    );
    m.kind = JobKind::Move;
    let r = run(&m, &mut ctl());
    assert_eq!(
        (r.outcome, r.copied, r.partial),
        (OpOutcome::Done, 1, 0),
        "{:?}",
        r.warnings
    );
    assert_eq!(
        std::fs::read(moved.path().join("up.txt")).unwrap(),
        b"from here"
    );
    let gone = format!(
        "[ ! -e {}/up.txt ]",
        String::from_utf8(sh_quote(dir.as_bytes())).unwrap()
    );
    assert_eq!(
        s.exec(gone.as_bytes()).unwrap().code,
        Some(0),
        "deleted there"
    );
}

/// A file whose ACL shuts its group out, downloaded: it arrives with the
/// ACL (a Linux client whose tar carries it) or with no group and other
/// permissions plus a warning (anything else). Needs python3 on the server
/// to set the ACL; skipped without it. Unix clients only: Windows has no
/// group and other bits to narrow.
#[cfg(unix)]
#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable Linux ssh server"]
fn a_file_with_an_acl_never_arrives_more_open() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let target = SshTarget {
        host,
        port: None,
        control_path: PathBuf::new(),
    };
    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    let est = session::establish(&cmd, "it", target.clone(), Some("/tmp")).expect("establish");
    let s = Arc::clone(&est.session);
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'));
    let _cleanup = RemoteDir(Arc::clone(&cmd), target.clone(), dir.clone());
    // user::rw- user:nobody:r-- group::--- mask::r-- other::---
    // Exit 77: no python3 or no ACLs on that filesystem (a skip); anything
    // else that fails is a failure of the test itself.
    let mk = format!(
        "cd -- {} && printf secret > secret.txt && chmod 640 secret.txt && \
         {{ command -v python3 >/dev/null 2>&1 || exit 77; }} && python3 -c '\
import errno, os, struct, sys
u = 0xffffffff
e = [(1, 6, u), (2, 4, 65534), (4, 0, u), (0x10, 4, u), (0x20, 0, u)]
v = struct.pack(\"<I\", 2) + b\"\".join(struct.pack(\"<HHI\", *x) for x in e)
try:
    os.setxattr(\"secret.txt\", \"system.posix_acl_access\", v)
except OSError as x:
    if x.errno in (errno.ENOTSUP, errno.EOPNOTSUPP):
        sys.exit(77)
    raise'",
        String::from_utf8(sh_quote(dir.as_bytes())).unwrap()
    );
    let prep = cmd.run(&exec_argv(&target, mk.as_bytes()));
    if prep.code == Some(77) {
        eprintln!("no python3 or no ACLs there, skipped");
        return;
    }
    assert_eq!(
        prep.code,
        Some(0),
        "preparing the ACL failed: {}",
        String::from_utf8_lossy(&prep.stderr)
    );
    // what the server holds: the same entries are expected back
    let sent = acl_entries(&cmd, &target, &dir, "secret.txt");
    assert_eq!(
        sent,
        [
            (1, 6, u32::MAX),
            (2, 4, 65534),
            (4, 0, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX)
        ],
        "the server keeps the ACL as set"
    );
    let back = tempfile::tempdir().unwrap();
    let spec = TransferSpec {
        kind: JobKind::Copy,
        src: Side::Remote(Arc::clone(&s)),
        src_dir: dir.clone().into(),
        names: vec![OsString::from("secret.txt")],
        dst: Side::Local,
        dest_dir: back.path().into(),
        trash: hdir::trash::system_store(),
        rsync: Default::default(),
    };
    let r = run(&spec, &mut Ctl(AtomicBool::new(false)));
    assert_eq!(
        (r.outcome, r.copied),
        (OpOutcome::Done, 1),
        "{:?}",
        r.warnings
    );
    let got = back.path().join("secret.txt");
    assert_eq!(std::fs::read(&got).unwrap(), b"secret");
    let no = AtomicBool::new(false);
    // a macOS client cannot take POSIX ACLs: it must always restrict
    if cfg!(target_os = "macos") {
        assert!(!hdir::platform::tree_has_posix_acl(&got, &no));
    }
    // where both tars carry ACLs (and the local disk takes them), they
    // must arrive: losing them with a warning is not good enough there
    let probe = "tar --acls -cf /dev/null -T /dev/null >/dev/null 2>&1";
    let local_tar = std::process::Command::new("sh")
        .args(["-c", probe])
        .status()
        .is_ok_and(|s| s.success());
    let remote_tar = cmd.run(&exec_argv(&target, probe.as_bytes())).code == Some(0);
    let local_disk = {
        let p = back.path().join("probe");
        std::fs::write(&p, "").unwrap();
        let blob: Vec<u8> = [2u32.to_le_bytes().to_vec(), {
            let mut v = Vec::new();
            for (tag, perm) in [(1u16, 6u16), (4, 4), (0x20, 4)] {
                v.extend(tag.to_le_bytes());
                v.extend(perm.to_le_bytes());
                v.extend(u32::MAX.to_le_bytes());
            }
            v
        }]
        .concat();
        let ok = cfg!(target_os = "linux")
            && hdir::platform::xattr_set_path(&p, "system.posix_acl_access", &blob).is_ok();
        std::fs::remove_file(&p).unwrap();
        ok
    };
    if local_tar && remote_tar && local_disk {
        assert!(
            hdir::platform::tree_has_posix_acl(&got, &no),
            "ACLs must travel here"
        );
    }
    if hdir::platform::tree_has_posix_acl(&got, &no) {
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        // kept: entry for entry, the named user and the mask included, and
        // the owning group no more open than other
        #[cfg(target_os = "linux")]
        {
            let blob = hdir::platform::xattr_get_path(&got, "system.posix_acl_access")
                .unwrap()
                .expect("an ACL");
            assert_eq!(parse_acl(&blob), sent);
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&got).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    }
}

/// (tag, perm, id) entries of a Linux ACL xattr.
#[cfg(unix)]
fn parse_acl(blob: &[u8]) -> Vec<(u16, u16, u32)> {
    assert!(
        blob.len() >= 4 && (blob.len() - 4).is_multiple_of(8),
        "{blob:?}"
    );
    blob[4..]
        .chunks(8)
        .map(|c| {
            (
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
                u32::from_le_bytes([c[4], c[5], c[6], c[7]]),
            )
        })
        .collect()
}

/// The ACL entries of `dir/name` on the server, read with python3.
#[cfg(unix)]
fn acl_entries(
    cmd: &Arc<dyn Cmd>,
    target: &SshTarget,
    dir: &str,
    name: &str,
) -> Vec<(u16, u16, u32)> {
    let script = format!(
        "cd -- {} && python3 -c 'import os,sys; sys.stdout.write(os.getxattr(sys.argv[1], \"system.posix_acl_access\").hex())' {}",
        String::from_utf8(sh_quote(dir.as_bytes())).unwrap(),
        String::from_utf8(sh_quote(name.as_bytes())).unwrap()
    );
    let out = cmd.run(&exec_argv(target, script.as_bytes()));
    assert_eq!(
        out.code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hex = String::from_utf8(out.stdout).unwrap();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    parse_acl(&bytes)
}

/// Windows: what only its owner could read on the server stays so in a
/// folder everyone may read; the rest follows that folder.
#[cfg(windows)]
#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn private_files_stay_private_in_a_shared_windows_folder() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let target = SshTarget {
        host,
        port: None,
        control_path: PathBuf::new(),
    };
    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    let est = session::establish(&cmd, "it", target.clone(), Some("/tmp")).expect("establish");
    let s = Arc::clone(&est.session);
    let made = cmd.run(&exec_argv(&target, b"mktemp -d"));
    let dir = String::from_utf8(made.stdout)
        .unwrap()
        .trim_end()
        .to_string();
    assert!(dir.starts_with('/') && !dir.contains('\n'));
    let _cleanup = RemoteDir(Arc::clone(&cmd), target.clone(), dir.clone());
    let q = String::from_utf8(sh_quote(dir.as_bytes())).unwrap();
    let mk = format!(
        "cd -- {q} && umask 022 && mkdir -p hd-tree/hd-open hd-tree/hd-shut && \
         for f in secret.txt down.txt '한글 받기.txt' hd-tree/hd-open/hd-pub hd-tree/hd-open/hd-key hd-tree/hd-shut/hd-in; do echo x > \"$f\" || exit 1; done && \
         chmod 600 secret.txt hd-tree/hd-open/hd-key && chmod 700 hd-tree/hd-shut"
    );
    assert_eq!(cmd.run(&exec_argv(&target, mk.as_bytes())).code, Some(0));

    let t = tempfile::tempdir().unwrap();
    // tar.exe cannot be told this name on most systems
    let shared = t.path().join("공유 ไทย");
    std::fs::create_dir(&shared).unwrap();
    let icacls = |args: &[&std::ffi::OsStr]| {
        let o = std::process::Command::new("icacls").args(args).output();
        let o = o.unwrap();
        assert!(o.status.success(), "{o:?}");
    };
    // Everyone, by SID (the name is translated)
    icacls(&[
        shared.as_os_str(),
        "/grant".as_ref(),
        "*S-1-1-0:(OI)(CI)(RX)".as_ref(),
    ]);
    let r = run(
        &TransferSpec {
            kind: JobKind::Copy,
            src: Side::Remote(Arc::clone(&s)),
            src_dir: dir.clone().into(),
            names: ["secret.txt", "down.txt", "한글 받기.txt", "hd-tree"]
                .map(OsString::from)
                .to_vec(),
            dst: Side::Local,
            dest_dir: shared.clone(),
            trash: hdir::trash::system_store(),
            rsync: Default::default(),
        },
        &mut Ctl(AtomicBool::new(false)),
    );
    let rm = format!(
        "cd -- {q} && rm -f '한글 받기.txt' hd-tree/hd-open/hd-pub hd-tree/hd-open/hd-key hd-tree/hd-shut/hd-in && rmdir hd-tree/hd-open hd-tree/hd-shut hd-tree"
    );
    assert_eq!(cmd.run(&exec_argv(&target, rm.as_bytes())).code, Some(0));
    assert_eq!(
        (r.outcome, r.copied),
        (OpOutcome::Done, 4),
        "{:?}",
        r.warnings
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(shared.join("한글 받기.txt").exists());
    // /findsid lists the files a SID is named in
    for (p, everyone) in [
        ("down.txt", true),
        ("hd-tree", true),
        ("hd-tree/hd-open", true),
        ("hd-tree/hd-open/hd-pub", true),
        ("secret.txt", false),
        ("hd-tree/hd-open/hd-key", false),
        ("hd-tree/hd-shut", false),
        ("hd-tree/hd-shut/hd-in", false),
    ] {
        let path = shared.join(p.replace('/', "\\"));
        assert!(path.exists(), "{p}");
        // icacls prints in the console's code page: run it on the bare name,
        // which no message of its own contains
        let name = path.file_name().unwrap();
        let o = std::process::Command::new("icacls")
            .current_dir(path.parent().unwrap())
            .arg(name)
            .args(["/findsid", "*S-1-1-0"])
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        let found = out.contains(name.to_str().unwrap());
        assert_eq!(found, everyone, "{p}: {out}");
    }
}

/// `HDIR_SSH_PORT`, for a server on another port.
fn port() -> Option<u16> {
    std::env::var("HDIR_SSH_PORT")
        .ok()
        .map(|p| p.parse().expect("HDIR_SSH_PORT is a port"))
}

// ---- following a file (HDIR-184): Follower -> ssh -> sh/tail on the server

/// Waits (a generous limit) until `seen` has `want`.
fn follow_until(f: &hdir::follow_src::Follower, want: &str, seen: &mut String) {
    use hdir::follow_src::Event;
    while !seen.contains(want) {
        match f.rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(Event::Data(d)) => seen.push_str(&String::from_utf8_lossy(&d)),
            // what the follower says of itself shows when it fails
            Ok(other) => seen.push_str(&format!("<{other:?}>")),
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
fn follows_a_remote_file_without_a_master_and_leaves_no_tail_behind() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let target = SshTarget {
        host,
        port: port(),
        control_path: PathBuf::new(),
    };
    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    let est = session::establish(&cmd, "it", target, Some("/tmp")).expect("establish");
    follow_a_file(cmd, Arc::clone(&est.session));
}

#[path = "common/panel_shell.rs"]
mod panel_shell;

/// On Windows: `ssh.exe` on a ConPTY.
#[test]
#[ignore = "needs HDIR_SSH_HOST and a reachable ssh server"]
fn the_panel_shell_works_with_a_login_of_its_own() {
    let host = std::env::var("HDIR_SSH_HOST").expect("set HDIR_SSH_HOST=user@host");
    let target = SshTarget {
        host,
        port: None,
        control_path: PathBuf::new(),
    };
    let cmd: Arc<dyn Cmd> = Arc::new(SystemCmd);
    let est = session::establish(&cmd, "it", target, Some("/tmp")).expect("establish");
    panel_shell::tells_what_runs_and_leaves_nothing(&cmd, &est, |cmd, target, secs| {
        let script = format!("ps -ax -o args= | grep -c \"^[s]leep {secs}$\"; true");
        let out = cmd.run(&exec_argv(target, script.as_bytes()));
        let count = String::from_utf8_lossy(&out.stdout).trim().parse();
        count.unwrap_or_else(|_| panic!("ps/grep gave {:?} {:?}", out.stdout, out.stderr))
    });
}
