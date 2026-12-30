use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::*;
use crate::loader::Listing;
use crate::panel::EntryKind;
use crate::session::{SessionError, establish};
use crate::sftp_fake::{FakeFs, Node};
use crate::testutil::{FakeCmd, code, fail, ok, sftp_session};

const HOME: &str = "/C:/Users/me";

fn windows_fs() -> FakeFs {
    FakeFs::new(
        HOME,
        &[
            ("/C:/Users/me/문서/a b.txt", Node::File(b"hello".to_vec())),
            ("/C:/Users/me/.hidden", Node::File(Vec::new())),
            ("/C:/Users/me/to-dir", Node::Link("문서")),
            ("/C:/Users/me/to-file", Node::Link("문서/a b.txt")),
            ("/C:/Users/me/broken", Node::Link("nowhere")),
            ("/D:", Node::Dir),
        ],
    )
}

fn no_sh(cmd: &std::sync::Arc<FakeCmd>) {
    assert_eq!(cmd.log.lock().unwrap().len(), 0, "a command was started");
}

fn names(listing: &Listing) -> Vec<String> {
    let entries = &listing.as_ref().unwrap().entries;
    entries.iter().map(|e| e.name.clone()).collect()
}

// ---- A: the safety net ----

#[test]
fn sftp_session_starts_no_shell_command() {
    let cmd = FakeCmd::new(|_| ok(""));
    let s = sftp_session(cmd.clone(), &windows_fs());
    let argv = [OsString::from("scp")];
    let never = AtomicBool::new(false);
    let limit = std::time::Duration::from_secs(1);
    let refused = Err(SessionError::Spawn(crate::session::no_sh_msg().to_string()));
    let unit = |r: Result<crate::session::CmdOutput, SessionError>| r.map(|_| ());
    assert_eq!(unit(s.exec(b"ls")), refused);
    assert_eq!(unit(s.exec_long(b"ls")), refused);
    assert_eq!(unit(s.exec_cancellable(b"ls", &never)), refused);
    assert_eq!(unit(s.exec_cancellable_quiet(b"ls", &never)), refused);
    assert_eq!(unit(s.exec_with_stdin(b"ls", b"x", limit, &never)), refused);
    assert_eq!(s.follow_stream(b"ls").map(|_| ()), refused);
    assert_eq!(unit(s.scp(&argv)), refused);
    assert_eq!(unit(s.scp_cancellable(&argv, &never)), refused);
    assert_eq!(s.pipe(&argv, &argv, &never).map(|_| ()), refused);
    no_sh(&cmd);
    assert!(cmd.transfers.lock().unwrap().is_empty());
    assert!(s.is_alive(), "a refusal is no lost connection");
}

// ---- C: telling and connecting ----

#[test]
fn sftp_speaks_shell_table() {
    for (code, out, want) in [
        (Some(0), "Linux\n", true),
        (Some(0), "Darwin\n", true),
        (Some(0), "SunOS\n", true),
        (Some(0), "", false),
        (Some(0), "\r\n", false),
        (Some(0), "MINGW64_NT-10.0-22631\n", false),
        (Some(0), "MSYS_NT-10.0\n", false),
        (Some(0), "CYGWIN_NT-10.0\n", false),
        (Some(1), "", false),
        (Some(127), "Linux\n", false),
    ] {
        assert_eq!(speaks_shell(code, out.as_bytes()), want, "{code:?} {out:?}");
    }
    assert!(is_windows_home(b"/C:/Users/me"));
    assert!(is_windows_home(b"/d:"));
    assert!(!is_windows_home(b"/home/me"));
    assert!(!is_windows_home(b"/C:x"));
}

fn target() -> crate::remote::SshTarget {
    crate::testutil::session(FakeCmd::new(|_| ok("")))
        .target
        .clone()
}

#[test]
fn sftp_server_with_sh_gets_the_same_commands_as_before() {
    let cmd = FakeCmd::new(|a| match crate::testutil::remote_cmd(a) {
        Some("uname -s") => ok("Linux\n"),
        Some(_) => ok("/home/me\0"),
        None => ok("OpenSSH_9.6"),
    });
    let arc: std::sync::Arc<dyn crate::session::Cmd> = cmd.clone();
    let est = establish(&arc, "s", target(), None).unwrap();
    assert!(!est.session.is_sftp());
    let cmds = cmd.remote_cmds();
    assert_eq!(cmds.len(), 2, "{cmds:?}");
    assert_eq!(cmds[0], "uname -s");
    assert!(cmds[1].ends_with("printf '%s\\0' \"$PWD\""), "{cmds:?}");
    assert_eq!(cmd.log.lock().unwrap()[1], ["ssh", "-V"]);
    assert!(cmd.sftp_opens.lock().unwrap().is_empty());
}

#[test]
fn sftp_is_opened_for_a_server_without_sh() {
    // (a login that drops the command runs no PowerShell either)
    for (answer, powershell) in [
        (code(1), true),
        (ok(""), false),
        (ok("MINGW64_NT-10.0\n"), true),
    ] {
        let cmd = FakeCmd::new(move |_| answer.clone());
        let fs = windows_fs();
        cmd.serve_sftp(move || fs.connect());
        let arc: std::sync::Arc<dyn crate::session::Cmd> = cmd.clone();
        let est = establish(&arc, "w", target(), None).unwrap();
        assert!(est.session.is_sftp() && est.session.sftp_windows());
        assert_eq!(est.session.has_powershell(), powershell);
        assert_eq!(est.start, Path::new(HOME));
        assert_eq!(cmd.remote_cmds(), ["uname -s"]);
        let opens = cmd.sftp_opens.lock().unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].last().unwrap(), "sftp");
    }
}

#[test]
fn sftp_start_path_is_resolved_or_said() {
    let cmd = FakeCmd::new(|_| code(1));
    let fs = windows_fs();
    cmd.serve_sftp(move || fs.connect());
    let arc: std::sync::Arc<dyn crate::session::Cmd> = cmd.clone();
    let est = establish(&arc, "w", target(), Some("C:\\Users\\me\\문서")).unwrap();
    assert_eq!(est.start, Path::new("/C:/Users/me/문서"));
    let err = establish(&arc, "w", target(), Some("nope")).unwrap_err();
    assert!(err.contains("시작 경로를 열 수 없음"), "{err}");
}

#[test]
fn sftp_off_too_says_both_and_never_the_shells_text() {
    // CP949, as a Windows shell says it
    let cmd = FakeCmd::new(|_| {
        let mut out = fail(1, "");
        out.stderr = b"\xc0\xc7\xb5\xb5".to_vec();
        out
    });
    cmd.serve_sftp(|| {
        Err(crate::sftp::SftpError::Disconnected(
            "subsystem request failed".into(),
        ))
    });
    let arc: std::sync::Arc<dyn crate::session::Cmd> = cmd.clone();
    let err = establish(&arc, "w", target(), None).unwrap_err();
    assert_eq!(
        err,
        "이 서버에는 sh가 없고 SFTP도 열리지 않음 · subsystem request failed"
    );
}

#[test]
fn sftp_is_not_tried_when_ssh_itself_failed() {
    let cmd = FakeCmd::new(|_| fail(255, "Permission denied (publickey)."));
    let arc: std::sync::Arc<dyn crate::session::Cmd> = cmd.clone();
    let err = establish(&arc, "w", target(), None).unwrap_err();
    assert!(err.contains("Permission denied"), "{err}");
    assert!(cmd.sftp_opens.lock().unwrap().is_empty());
}

// ---- A: listing ----

#[test]
fn sftp_lists_a_windows_folder() {
    let cmd = FakeCmd::new(|_| ok(""));
    let fs = windows_fs();
    let s = sftp_session(cmd.clone(), &fs);
    let listing = s.list(Path::new(HOME), false);
    assert_eq!(
        names(&listing),
        ["..", "to-dir", "문서", "broken", "to-file"]
    );
    let crate::panel::Listed {
        entries, skipped, ..
    } = listing.unwrap();
    assert_eq!(skipped, 0);
    let by = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
    let link = |target_is_dir| EntryKind::Symlink { target_is_dir };
    assert_eq!(by("to-dir").kind, link(true));
    assert_eq!(by("to-file").kind, link(false));
    assert_eq!(by("broken").kind, link(false));
    assert_eq!(by("문서").kind, EntryKind::Dir);
    assert_eq!(
        by("to-file").modified,
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(3000))
    );
    assert!(names(&s.list(Path::new(HOME), true)).contains(&".hidden".to_string()));
    // only links are asked where they lead
    assert_eq!(fs.asked(17).len(), 6, "{:?}", fs.asked(17));
    no_sh(&cmd);
}

#[test]
fn sftp_lists_the_drives_at_the_root() {
    let s = sftp_session(FakeCmd::new(|_| ok("")), &windows_fs());
    assert_eq!(names(&s.list(Path::new("/"), false)), ["C:", "D:"]);
    // a drive's root is asked for with its slash
    let fs = windows_fs();
    let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
    assert_eq!(names(&s.list(Path::new("/C:"), false)), ["..", "Users"]);
    assert_eq!(fs.asked(11), ["/C:/"]);
}

#[test]
fn sftp_refusal_keeps_the_session_and_a_cut_ends_it() {
    let fs = windows_fs();
    let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
    fs.tree.lock().unwrap().denied.push(HOME.into());
    let err = s.list(Path::new(HOME), false).unwrap_err();
    assert_eq!(err, "권한 없음");
    assert!(s.is_alive());
    fs.tree.lock().unwrap().denied.clear();
    fs.tree.lock().unwrap().cut = true;
    let err = s.list(Path::new(HOME), false).unwrap_err();
    assert_eq!(err, crate::session::disconnected_msg());
    assert!(!s.is_alive());
    // a new connection brings it back
    fs.tree.lock().unwrap().cut = false;
    assert!(s.revive());
    assert!(s.is_alive());
    assert!(s.list(Path::new(HOME), false).is_ok());
}

// ---- B: paths ----

#[test]
fn sftp_paths_are_joined_as_text() {
    let j = |d: &str, n: &str| join(Path::new(d), OsStr::new(n));
    assert_eq!(j("/", "C:").as_os_str(), "/C:");
    assert_eq!(j("/C:", "Users").as_os_str(), "/C:/Users");
    assert_eq!(j("/C:/", "Users").as_os_str(), "/C:/Users");
    assert_eq!(j("/home", "D:").as_os_str(), "/home/D:");
    assert_eq!(wire(b"/C:", true), b"/C:/");
    assert_eq!(wire(b"/C:", false), b"/C:");
    assert_eq!(wire(b"/C:/a", true), b"/C:/a");
}

#[test]
fn sftp_typed_paths_on_windows() {
    let t = |cwd: &str, target: &str| {
        String::from_utf8(typed(cwd.as_bytes(), HOME.as_bytes(), target, true)).unwrap()
    };
    for (target, want) in [
        ("~", HOME),
        ("~/a", "/C:/Users/me/a"),
        ("~\\a", "/C:/Users/me/a"),
        ("sub", "/C:/w/sub"),
        ("sub\\x", "/C:/w/sub/x"),
        ("..", "/C:"),
        ("../..", "/"),
        ("../../..", "/"),
        ("/C:/x", "/C:/x"),
        ("C:\\x", "/C:/x"),
        ("C:/x/", "/C:/x"),
        ("D:", "/D:"),
        (".", "/C:/w"),
        ("", "/C:/w"),
        ("/", "/"),
    ] {
        assert_eq!(t("/C:/w", target), want, "{target:?}");
    }
    assert_eq!(t("/", "C:"), "/C:");
}

#[test]
fn sftp_typed_paths_elsewhere_keep_their_letters() {
    let t = |target: &str| String::from_utf8(typed(b"/srv", b"/home/me", target, false)).unwrap();
    assert_eq!(t("C:"), "/srv/C:");
    assert_eq!(t("a\\b"), "/srv/a\\b");
    // `..` is the server's to walk: a link may stand before it
    assert_eq!(t("l/.."), "/srv/l/..");
    assert_eq!(t("~/x"), "/home/me/x");
    assert_eq!(t("/etc/"), "/etc");
}

#[test]
fn sftp_goes_to_typed_paths() {
    let fs = windows_fs();
    let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
    let go = |target: &str, missing_ok| {
        crate::remote_ops::resolve_goto(&s, Path::new(HOME), target, missing_ok)
    };
    let at = |dir: &str, focus: Option<&str>, missing| {
        Ok(Goto {
            dir: PathBuf::from(dir),
            focus: focus.map(OsString::from),
            missing,
        })
    };
    assert_eq!(go("문서", false), at("/C:/Users/me/문서", None, false));
    assert_eq!(go("..", false), at("/C:/Users", None, false));
    assert_eq!(go("C:\\", false), at("/C:", None, false));
    assert_eq!(go("D:", false), at("/D:", None, false));
    assert_eq!(go("/", false), at("/", None, false));
    assert_eq!(
        go("문서\\a b.txt", false),
        at("/C:/Users/me/문서", Some("a b.txt"), false)
    );
    assert_eq!(go("broken", false), at(HOME, Some("broken"), false));
    assert_eq!(go("new", true), at(HOME, Some("new"), true));
    assert!(go("new", false).unwrap_err().contains("파일 없음"));
    assert!(go("no/new", true).is_err());
    assert_eq!(
        crate::remote_ops::resolve_cd(&s, Path::new(HOME), "~/문서"),
        Ok(PathBuf::from("/C:/Users/me/문서"))
    );
}

#[test]
fn sftp_panel_enters_drives_and_comes_back() {
    let s = sftp_session(FakeCmd::new(|_| ok("")), &windows_fs());
    let here = tempfile::tempdir().unwrap();
    let mut panel = crate::panel::Panel::new(here.path());
    panel.location = crate::vfs::Location::Remote(s);
    // (`Panel::new` reads its path as one of this computer: `C:/` on Windows)
    panel.cwd = PathBuf::from("/");
    assert_eq!(panel.path_of(OsStr::new("C:")).as_os_str(), "/C:");
    panel.cwd = PathBuf::from("/C:");
    assert_eq!(panel.path_of(OsStr::new("x")).as_os_str(), "/C:/x");
    assert_eq!(panel.cwd.parent(), Some(Path::new("/")));
}

// ---- D: reading ----

use crate::preview::{Limits, Preview};
use crate::remote_ops;

fn files_fs() -> FakeFs {
    let big: Vec<u8> = (0..400_000u32).map(|i| b'a' + (i % 26) as u8).collect();
    FakeFs::new(
        "/srv",
        &[
            ("/srv/.env", Node::File(b"TOKEN=s3cret\n".to_vec())),
            ("/srv/app.conf", Node::Link(".env")),
            ("/srv/twice", Node::Link("app.conf")),
            ("/srv/win", Node::Link("sub\\.env")),
            ("/srv/plain", Node::Link("big")),
            ("/srv/broken", Node::Link("gone")),
            ("/srv/loop", Node::Link("loop")),
            ("/srv/big", Node::File(big)),
            ("/srv/bin", Node::File(vec![0, 1, 2, 3])),
            ("/srv/pipe", Node::Special),
            ("/srv/dir/a", Node::File(Vec::new())),
            ("/srv/dir/b", Node::File(Vec::new())),
        ],
    )
}

fn files() -> (FakeFs, std::sync::Arc<RemoteSession>) {
    let fs = files_fs();
    let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
    (fs, s)
}

#[test]
fn sftp_secret_env_is_told_by_name_and_by_where_a_link_leads() {
    let (_, s) = files();
    let p = |n: &str| PathBuf::from(format!("/srv/{n}"));
    for name in [".env", "app.conf", "twice"] {
        assert!(
            remote_ops::is_secret_env_remote_probe(&s, &p(name)),
            "{name}"
        );
        assert!(
            remote_ops::is_secret_env_remote(&s, &p(name), true),
            "{name}"
        );
    }
    for name in ["plain", "big", "bin"] {
        assert!(
            !remote_ops::is_secret_env_remote_probe(&s, &p(name)),
            "{name}"
        );
    }
    assert!(!remote_ops::is_secret_env_remote(&s, &p("plain"), true));
    // what cannot be followed to its end stays masked
    for name in ["broken", "loop", "nothing"] {
        assert!(
            remote_ops::is_secret_env_remote_probe(&s, &p(name)),
            "{name}"
        );
    }
}

#[test]
fn sftp_secret_env_of_a_windows_link_with_backslashes() {
    let fs = FakeFs::new(
        HOME,
        &[
            ("/C:/Users/me/x", Node::Link("..\\.env")),
            ("/C:/Users/me/y", Node::Link("..\\a.txt")),
            ("/C:/Users/a.txt", Node::File(Vec::new())),
        ],
    );
    let ok_name = Path::new("/C:/Users/me/y");
    let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
    let p = Path::new("/C:/Users/me/x");
    assert!(remote_ops::is_secret_env_remote_probe(&s, p));
    assert!(!remote_ops::is_secret_env_remote_probe(&s, ok_name));
}

#[test]
fn sftp_preview_reads_the_start_of_a_file() {
    let (mut fs, _) = files();
    fs.short = 1000; // short reads are asked again
    let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
    let limits = Limits {
        max_bytes: 100_000,
        ..Limits::PREVIEW
    };
    let p = |n: &str| PathBuf::from(format!("/srv/{n}"));
    let Preview::Text { lines, truncated } = remote_ops::preview(&s, &p("big"), limits) else {
        panic!("{:?}", remote_ops::preview(&s, &p("big"), limits))
    };
    assert!(truncated);
    let got: usize = lines.iter().map(String::len).sum();
    assert_eq!(got, 100_000);
    let want: String = (0..100_000u32)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();
    assert_eq!(lines.concat(), want);
    // no byte is asked for past the limit and the three of a split character
    assert!(
        fs.asked(5).len() <= 100_003 / 1000 + 10,
        "{}",
        fs.asked(5).len()
    );
    assert!(matches!(
        remote_ops::preview(&s, &p("bin"), limits),
        Preview::Binary { size: 4, .. }
    ));
}

#[test]
fn sftp_preview_says_folders_special_missing_and_broken() {
    let (fs, s) = files();
    let p = |n: &str| PathBuf::from(format!("/srv/{n}"));
    let get = |n: &str| remote_ops::preview(&s, &p(n), Limits::PREVIEW);
    assert_eq!(get("dir"), Preview::Info("원격 디렉터리 · 항목 2개".into()));
    assert!(matches!(
        get("pipe"),
        Preview::Binary { size: 0, kind } if kind == crate::preview::special_file_kind()
    ));
    assert_eq!(get("nothing"), Preview::Error("파일 없음".into()));
    assert_eq!(get("broken"), Preview::Error("깨진 링크".into()));
    assert_eq!(
        remote_ops::probe_text(&s, &p("pipe")),
        Err(remote_ops::special_file().into())
    );
    assert_eq!(remote_ops::probe_text(&s, &p("big")), Ok(true));
    assert_eq!(remote_ops::probe_text(&s, &p("bin")), Ok(false));
    // a pipe or a folder is never opened
    assert!(
        !fs.asked(3)
            .iter()
            .any(|p| p == "/srv/pipe" || p == "/srv/dir")
    );
    fs.tree.lock().unwrap().denied.push("/srv/big".into());
    assert_eq!(get("big"), Preview::Error("권한 없음".into()));
    assert!(s.is_alive());
}

#[test]
fn sftp_read_whole_keeps_to_its_limit() {
    let (fs, s) = files();
    let p = |n: &str| PathBuf::from(format!("/srv/{n}"));
    let env = b"TOKEN=s3cret\n".to_vec();
    assert_eq!(remote_ops::read_whole(&s, &p(".env"), 100), Ok(Some(env)));
    assert_eq!(remote_ops::read_whole(&s, &p("big"), 1000), Ok(None));
    assert_eq!(
        remote_ops::read_whole(&s, &p("pipe"), 1000),
        Err(remote_ops::special_file().into())
    );
    // a file that says it is bigger than it is
    fs.tree
        .lock()
        .unwrap()
        .claimed
        .insert("/srv/bin".into(), 50);
    assert!(
        remote_ops::read_whole(&s, &p("bin"), 100)
            .unwrap_err()
            .contains("바뀜")
    );
    fs.tree
        .lock()
        .unwrap()
        .claimed
        .insert("/srv/bin".into(), u64::MAX);
    assert_eq!(remote_ops::read_whole(&s, &p("bin"), 100), Ok(None));
}

#[test]
fn sftp_fetch_copies_a_file_to_open_and_stamps_one_to_edit() {
    let cmd = FakeCmd::new(|_| ok(""));
    let s = sftp_session(cmd.clone(), &files_fs());
    let got = remote_ops::fetch(&s, Path::new("/srv/big"), false).unwrap();
    assert_eq!(got.local.file_name().unwrap(), "big");
    assert_eq!(std::fs::metadata(&got.local).unwrap().len(), 400_000);
    assert!(
        got.remote.is_empty(),
        "a file that is only opened is not stamped"
    );
    let edit = remote_ops::fetch(&s, Path::new("/srv/big"), true).unwrap();
    assert!(!edit.remote.is_empty() && edit.stamp.is_some());
    assert!(remote_ops::fetch(&s, Path::new("/srv/pipe"), false).is_err());
    no_sh(&cmd);
}

/// A log that grows for ever comes to an end; one that got shorter is not
/// handed on as if it were whole.
#[test]
fn sftp_download_takes_what_the_file_had_at_first() {
    let (fs, s) = files();
    let never = AtomicBool::new(false);
    for (claimed, want) in [
        (300_000, Ok(300_000)),
        (400_000, Ok(400_000)),
        (400_001, Err("읽는 동안 파일이 바뀜".to_string())),
        (0, Ok(0)),
    ] {
        let mut tree = fs.tree.lock().unwrap();
        tree.claimed.insert("/srv/big".into(), claimed);
        drop(tree);
        let mut out = Vec::new();
        let r = super::download(&s, Path::new("/srv/big"), &mut out, &never);
        assert_eq!(r.map(|()| out.len()), want, "{claimed}");
    }
}

/// `rw-------` and the owner 0 say nothing: Windows has neither.
#[test]
fn sftp_windows_shows_no_unix_rights() {
    let cmd = FakeCmd::new(|_| ok(""));
    let s = sftp_session(cmd, &windows_fs());
    let at = Path::new("/C:/Users/me/문서/a b.txt");
    let f = crate::props_remote::collect_remote(&s, at).unwrap();
    assert_eq!(f.size, Some(5));
    assert_eq!(f.mode, None);
    assert!(f.owner.is_none() && f.group.is_none());
    let listing = s.list(Path::new(HOME), true);
    let entries = &listing.as_ref().unwrap().entries;
    for e in entries.iter().filter(|e| e.name != "..") {
        assert_eq!(crate::classic::perm_text(e), "", "{}", e.name);
    }
}

#[test]
fn sftp_properties_of_one_entry() {
    let (_, s) = files();
    let f = crate::props_remote::collect_remote(&s, Path::new("/srv/app.conf")).unwrap();
    assert_eq!(f.name, "app.conf");
    assert_eq!(f.kind, crate::props::Kind::Symlink);
    assert_eq!(f.owner.and_then(|o| o.id), Some(1000));
    let link = f.link.unwrap();
    assert_eq!(link.target.as_deref(), Some(".env"));
    assert_eq!(link.state, Some(crate::props::LinkState::Ok));
    assert_eq!(link.target_size, Some(13));
    let f = crate::props_remote::collect_remote(&s, Path::new("/srv/broken")).unwrap();
    assert_eq!(f.link.unwrap().state, Some(crate::props::LinkState::Broken));
}

#[test]
fn sftp_reading_stops_when_cancelled() {
    let (fs, s) = files();
    let cancel = AtomicBool::new(true);
    let mut out = Vec::new();
    let r = super::download(&s, Path::new("/srv/big"), &mut out, &cancel);
    assert_eq!(r, Err("취소됨".to_string()));
    assert!(fs.asked(5).is_empty());
}

/// The real server, on a temporary folder only.
#[cfg(unix)]
#[test]
fn sftp_real_server_opens_as_a_panel() {
    let Some(program) = crate::testutil::sftp_server() else {
        eprintln!("skipped: no sftp-server on this machine");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().canonicalize().unwrap();
    std::fs::write(at.join("한글 파일"), "내용\n").unwrap();
    std::fs::write(at.join(".env"), "TOKEN=x\n").unwrap();
    std::os::unix::fs::symlink(".env", at.join("conf")).unwrap();
    std::fs::create_dir(at.join("sub")).unwrap();
    let cmd = FakeCmd::new(|_| code(1));
    cmd.serve_sftp(move || {
        crate::sftp::Sftp::start(
            &[program.clone().into_os_string()],
            std::time::Duration::from_secs(60),
        )
    });
    let arc: std::sync::Arc<dyn crate::session::Cmd> = cmd.clone();
    let start = at.to_str().unwrap();
    let est = establish(&arc, "r", target(), Some(start)).unwrap();
    let s = est.session;
    assert!(s.is_sftp() && !s.sftp_windows());
    assert_eq!(est.start, at);
    let listed = names(&s.list(&at, false));
    assert_eq!(listed, ["..", "sub", "conf", "한글 파일"]);
    assert!(remote_ops::is_secret_env_remote_probe(&s, &at.join("conf")));
    assert_eq!(
        remote_ops::read_whole(&s, &at.join("한글 파일"), 100),
        Ok(Some("내용\n".as_bytes().to_vec()))
    );
}
