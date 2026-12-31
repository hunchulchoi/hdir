//! All repositories are in temporary folders, and the only servers are the
//! ones a test starts on this computer.

use super::*;
use crate::git_run::testrepo::{commit_all, reader, repo, write};
use crate::gitstat::testgit::{alone, git};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tempfile::TempDir;

/// A repository with a file, and an empty folder for a copy of it.
fn from_and_into() -> Option<(TempDir, TempDir)> {
    let from = repo()?;
    write(from.path(), "a.txt", "one\n");
    commit_all(from.path(), "one");
    Some((from, tempfile::tempdir().unwrap()))
}

fn wanted(address: &str, into: &Path, name: &str) -> Wanted {
    Wanted {
        address: address.into(),
        into: into.into(),
        name: name.into(),
        place: Place::NoTerminal,
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn writer() -> Writer {
    Writer::alone(Duration::from_secs(60))
}

fn carry_with(writer: &Writer, wanted: Wanted, progress: &Progress) -> End {
    let open = |_: Stop| panic!("there is no repository to open");
    let order = Order::clone_of(wanted);
    writer.carry_out(&reader(), &open, &order, &|_| false, progress)
}

fn carry(address: &str, into: &Path, name: &str) -> End {
    carry_with(&writer(), wanted(address, into, name), &Progress::default())
}

#[track_caller]
fn cloned(end: End) -> Cloned {
    match end {
        End::Cloned(done) => *done,
        end => panic!("{end:?}"),
    }
}

fn ask(dir: &Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.envs(alone()).arg("-C").arg(dir).args(args);
    String::from_utf8(cmd.output().unwrap().stdout).unwrap()
}

#[test]
fn the_address_is_found_in_what_was_typed_or_pasted() {
    let ok = |typed: &str| address(typed).unwrap();
    let https = "https://example.invalid/me/x.git";
    assert_eq!(ok(https), https);
    assert_eq!(ok(&format!("  {https}\t")), https);
    // (the line of a web page)
    assert_eq!(ok(&format!("git clone {https}")), https);
    assert_eq!(ok(&format!("$ git  clone   {https} ")), https);
    assert_eq!(
        ok("git@example.invalid:me/x.git"),
        "git@example.invalid:me/x.git"
    );
    assert_eq!(ok("../git clone"), "../git clone");
    assert_eq!(ok("../my repo"), "../my repo");
    let home = dirs::home_dir().unwrap();
    assert_eq!(Path::new(&ok("~/x")), home.join("x"));
}

/// An address alone can start a program, or be an option for one.
#[test]
fn an_address_that_is_none_is_refused() {
    for bad in [
        "",
        "  ",
        "git clone",
        "git clone ",
        "-x",
        "--upload-pack=touch x",
        "git clone --depth 1 https://example.invalid/x",
        "ext::sh -c touch% x",
        "HTTPS://example.invalid/x",
        "ftp://example.invalid/x",
        "ssh://-oProxyCommand=x/y",
        "https://example.invalid/x y",
        "https://example.invalid/a.git b",
        "me@example.invalid:a b",
        "https://example.invalid/x\u{7}",
        "/a\nb",
    ] {
        assert!(address(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_folder_is_named_as_git_would_name_it() {
    for (address, name) in [
        ("https://example.invalid/me/x.git", "x"),
        ("https://example.invalid/me/x/", "x"),
        ("https://example.invalid/me/한글.git/", "한글"),
        ("https://example.invalid/me/x?a=b/c", "x"),
        ("ssh://me@example.invalid:22/x.y.git", "x.y"),
        ("git@example.invalid:x.git", "x"),
        ("git@example.invalid:me/x", "x"),
        ("/srv/x/.git", "x"),
        ("../x#1", "x#1"),
        ("file:///srv/x.git", "x"),
        // no word of a login is offered as a name
        ("https://me:geheim@example.invalid", ""),
        ("https://me:geheim@example.invalid/", ""),
        ("me@example.invalid:", ""),
        ("/", ""),
        ("..", ""),
        // its files would be the settings of a repository around it
        ("/x/.git/.git", ""),
        ("git@[fe80::1]:repo.git", "repo"),
        ("[::1]:me/x", "x"),
    ] {
        assert_eq!(name_of(address), name, "{address}");
    }
}

/// Only what is known to be a number of git's is shown while it runs: a
/// server writes there too, and git may repeat the address.
#[test]
fn what_git_says_of_how_far_it_is() {
    let at = |line: &str| stage(line).unwrap_or_default();
    assert_eq!(
        at("remote: Counting objects:  33% (2/6)"),
        "서버가 준비 33%"
    );
    assert_eq!(
        at("remote: Compressing objects: 100% (4/4), done."),
        "서버가 준비 100%"
    );
    assert_eq!(at("Receiving objects:  16% (1/6)"), "내려받기 16%");
    assert_eq!(
        at("Receiving objects:  45% (900/2000), 12.00 MiB | 3.10 MiB/s"),
        "내려받기 45% · 12.00 MiB | 3.10 MiB/s"
    );
    assert_eq!(
        at("Receiving objects: 100% (6/6), 512 bytes | 512.00 KiB/s, done."),
        "내려받기 100% · 512 bytes | 512.00 KiB/s"
    );
    assert_eq!(at("Resolving deltas:  50% (1/2)"), "변경 풀기 50%");
    assert_eq!(at("Updating files:   7% (7/100)"), "파일 쓰기 7%");
    for other in [
        "",
        "Cloning into 'x'...",
        "remote: Enumerating objects: 6, done.",
        "remote: Receiving objects:  16% (1/6), geheim",
        "Receiving objects:  16% (1/6), geheim",
        "Receiving objects: geheim% (1/6)",
        "Receiving objects: 1000% (1/6)",
        "fatal: unable to access 'http://me:geheim@x/': 50% of it",
    ] {
        assert_eq!(stage(other), None, "{other:?}");
    }
}

#[test]
fn a_repository_comes_from_its_address() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let done = cloned(carry(text(from.path()), into.path(), "새 것"));
    assert_eq!(done.path, into.path().join("새 것"));
    assert!(!done.login && !done.submodules);
    let file = std::fs::read_to_string(done.path.join("a.txt")).unwrap();
    assert_eq!(file.replace("\r\n", "\n"), "one\n");
    assert_eq!(ask(&done.path, &["log", "--format=%s"]), "one\n");
    // it is a remote to fetch from
    let url = ask(&done.path, &["remote", "get-url", "origin"]);
    assert_eq!(Path::new(url.trim()), from.path());
    // a name that looks like an option is one of a folder
    let done = cloned(carry(text(from.path()), into.path(), "--bare"));
    assert!(done.path.join("a.txt").exists());
}

/// The settings of the folder it comes from start no program. (`git` reads
/// this one from those of the user alone.)
#[cfg(unix)]
#[test]
fn the_settings_of_the_folder_it_came_from_run_nothing() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let mark = into.path().join("mark");
    let bait = into.path().join("bait");
    let script = format!("#!/bin/sh\ntouch '{}'\nexec \"$@\"\n", text(&mark));
    std::fs::write(&bait, script).unwrap();
    crate::testutil::make_script(&bait);
    git(
        from.path(),
        &["config", "uploadpack.packObjectsHook", text(&bait)],
    );
    let address = text(from.path());
    cloned(carry(address, into.path(), "x"));
    cloned(carry(&format!("file://{address}"), into.path(), "y"));
    assert!(!mark.exists());
    // it is a bait: the same in the settings of the user runs
    let user = into.path().join("user");
    let set = format!("[uploadpack]\n\tpackObjectsHook = \"{}\"\n", text(&bait));
    std::fs::write(&user, set).unwrap();
    let writer = writer().with_env("GIT_CONFIG_GLOBAL", &user);
    let wanted = wanted(address, into.path(), "z");
    cloned(carry_with(&writer, wanted, &Progress::default()));
    assert!(mark.exists());
}

/// From a folder as from a server: nothing of it is shared.
#[test]
fn nothing_is_shared_with_the_folder_it_came_from() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let done = cloned(carry(text(from.path()), into.path(), "x"));
    let all = ask(&done.path, &["count-objects", "-v"]);
    assert!(all.contains("in-pack: 3"), "{all}");
    assert!(!done.path.join(".git/objects/info/alternates").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut left = vec![done.path.join(".git/objects")];
        while let Some(dir) = left.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => left.push(path),
                    false => assert_eq!(path.metadata().unwrap().nlink(), 1, "{path:?}"),
                }
            }
        }
    }
}

/// An address that is a way to a folder starts where the new one goes.
#[test]
fn a_way_to_a_folder_starts_in_the_panels() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let near = into.path().join("near");
    std::fs::rename(from.path(), &near).unwrap();
    std::fs::create_dir(from.path()).unwrap();
    let deep = into.path().join("deep");
    std::fs::create_dir(&deep).unwrap();
    let done = cloned(carry("../near", &deep, "x"));
    assert!(done.path.join("a.txt").exists());
    assert!(done.path.starts_with(&deep));
}

#[test]
fn what_is_there_is_left_alone() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let d = into.path();
    write(d, "file", "mine");
    write(d, "folder/x", "mine");
    std::fs::create_dir(d.join("empty")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(d.join("nothing"), d.join("link")).unwrap();
    let link = cfg!(unix).then_some("link");
    for name in ["file", "folder", "empty"].into_iter().chain(link) {
        let End::Refused(why) = carry(text(from.path()), d, name) else {
            panic!("{name}");
        };
        assert!(why.contains("이미 있음") && why.contains(name), "{why}");
    }
    assert_eq!(std::fs::read_to_string(d.join("file")).unwrap(), "mine");
    assert_eq!(std::fs::read_dir(d.join("folder")).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(d.join("empty")).unwrap().count(), 0);
    assert!(!d.join("nothing").exists());
    // nor is a name taken that leads elsewhere
    for name in ["", ".", "..", "a/b", "../x"] {
        assert!(
            matches!(carry(text(from.path()), d, name), End::Refused(_)),
            "{name}"
        );
    }
    assert!(!d.join("a").exists() && !d.parent().unwrap().join("x").exists());
    // the files of a stranger would be the settings of a repository here
    for name in [".git", ".Git"] {
        let end = carry(text(from.path()), d, name);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert!(!d.join(name).exists());
    }
}

#[test]
fn an_address_that_starts_a_program_starts_none() {
    let Some((_from, into)) = from_and_into() else {
        return;
    };
    let mark = into.path().join("mark");
    let address = format!("ext::sh -c touch% {}", text(&mark));
    assert!(matches!(carry(&address, into.path(), "x"), End::Refused(_)));
    assert!(!mark.exists() && !into.path().join("x").exists());
}

#[test]
fn a_submodule_is_told_and_not_fetched() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let Some((sub, _)) = from_and_into() else {
        return;
    };
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
    ];
    git(
        from.path(),
        &[&add[..], &["--", text(sub.path()), "sub"]].concat(),
    );
    commit_all(from.path(), "sub");
    // (the user's own settings may say to go into them)
    let user = into.path().join("user");
    let set = "[submodule]\n\trecurse = true\n[protocol \"file\"]\n\tallow = always\n";
    std::fs::write(&user, set).unwrap();
    let writer = writer().with_env("GIT_CONFIG_GLOBAL", &user);
    let wanted = wanted(text(from.path()), into.path(), "x");
    let done = cloned(carry_with(&writer, wanted, &Progress::default()));
    assert!(done.submodules);
    assert_eq!(std::fs::read_dir(done.path.join("sub")).unwrap().count(), 0);
}

#[test]
fn a_failure_says_why_without_the_login_and_leaves_nothing() {
    let Some((_from, into)) = from_and_into() else {
        return;
    };
    // (nobody listens there. With that variable git tells the whole address)
    let address = "http://me:geheim@127.0.0.1:1/x.git";
    let writer = writer().with_env("GIT_TRACE", "1");
    let wanted = wanted(address, into.path(), "x");
    let end = carry_with(&writer, wanted, &Progress::default());
    let End::Failed { why, said, record } = end else {
        panic!("{end:?}");
    };
    assert!(why.contains("127.0.0.1"), "{why}");
    assert!(said.iter().any(|l| l.contains("trace:")), "{said:?}");
    let all = format!("{why} {said:?} {record}");
    assert!(!all.contains("geheim"), "{all}");
    assert!(!record.contains("127.0.0.1"), "{record}");
    assert_eq!(std::fs::read_dir(into.path()).unwrap().count(), 0);
    let end = carry(text(&into.path().join("none")), into.path(), "x");
    let End::Failed { why, .. } = end else {
        panic!("{end:?}");
    };
    // (git says it in other words on Windows)
    assert!(why.contains("none'"), "{why}");
    assert_eq!(std::fs::read_dir(into.path()).unwrap().count(), 0);
}

/// All came, but not all files could be written: git keeps the folder.
#[test]
fn a_folder_that_git_leaves_behind_is_named() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    write(from.path(), ".gitattributes", "*.x filter=bad\n");
    write(from.path(), "b.x", "1");
    commit_all(from.path(), "two");
    let user = into.path().join("user");
    // (as one that would log in: it is not done again, git has its folder)
    let says = "echo 'fatal: could not read Username' >&2; exit 3";
    let set = format!("[filter \"bad\"]\n\tsmudge = \"{says}\"\n\trequired = true\n");
    std::fs::write(&user, set).unwrap();
    let writer = writer().with_env("GIT_CONFIG_GLOBAL", &user);
    let wanted = wanted(text(from.path()), into.path(), "x");
    let end = carry_with(&writer, wanted, &Progress::default());
    let End::Failed { why, said, .. } = end else {
        panic!("{end:?}");
    };
    // (the one line is all that is told on the way out of hdir)
    assert!(why.contains("남아 있음"), "{why}");
    let there = into.path().join("x").exists();
    assert!(there, "git leaves it: {said:?}");
    let last = said.last().unwrap();
    assert!(last.contains("남아 있음") && last.contains("x"), "{said:?}");
    // the numbers on the way are no reason
    assert!(!said.iter().any(|l| l.contains("% (")), "{said:?}");
}

#[test]
fn one_that_is_stopped_leaves_nothing_or_says_so() {
    let Some((_from, into)) = from_and_into() else {
        return;
    };
    // it takes the request and never answers
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}/x", server.local_addr().unwrap());
    let progress = Progress::default();
    let end = std::thread::scope(|s| {
        let run = s.spawn(|| carry_with(&writer(), wanted(&at, into.path(), "x"), &progress));
        let asked = crate::testutil::accepted(&server);
        progress.stop.store(true, Ordering::SeqCst);
        let end = run.join().unwrap();
        assert!(asked.is_some(), "{end:?}");
        end
    });
    let End::Refused(why) = end else {
        panic!("{end:?}");
    };
    assert!(why.contains("멈춤"), "{why}");
    let there = into.path().join("x").exists();
    assert_eq!(why.contains("남아 있음"), there, "{why}");
    // (git takes it away when it is asked to end; Windows cannot ask)
    assert!(cfg!(windows) || !there);
}

#[test]
fn one_that_is_stopped_before_git_starts_says_the_same() {
    let Some((from, into)) = from_and_into() else {
        return;
    };
    let progress = Progress::default();
    progress.stop.store(true, Ordering::SeqCst);
    let wanted = wanted(text(from.path()), into.path(), "x");
    let end = carry_with(&writer(), wanted, &progress);
    let End::Refused(why) = end else {
        panic!("{end:?}");
    };
    assert_eq!(why, "멈춤: clone하지 않음");
    assert!(!into.path().join("x").exists());
}

/// The folder it goes into may be in a repository of somebody: its settings
/// and hooks are not the user's.
#[cfg(unix)]
#[test]
fn a_repository_around_it_runs_nothing() {
    let Some((from, around)) = from_and_into() else {
        return;
    };
    let d = around.path();
    git(d, &["init", "-q"]);
    let bait = |name: &str| {
        let path = d.join(name);
        let mark = d.join(format!("{name}.ran"));
        let script = format!("#!/bin/sh\ntouch '{}'\nexit 1\n", text(&mark));
        std::fs::write(&path, script).unwrap();
        crate::testutil::make_script(&path);
        (text(&path).to_string(), mark)
    };
    std::fs::create_dir(d.join("hooks")).unwrap();
    let (ssh, ssh_ran) = bait("ssh");
    let (fsmonitor, fsmonitor_ran) = bait("fsmonitor");
    let (_, hook_ran) = bait("hooks/post-checkout");
    git(d, &["config", "core.sshCommand", &ssh]);
    git(d, &["config", "core.fsmonitor", &fsmonitor]);
    git(d, &["config", "core.hooksPath", text(&d.join("hooks"))]);
    // (the user's own ssh is not started by a test)
    let user = around.path().join("user");
    std::fs::write(&user, "[core]\n\tsshCommand = false\n").unwrap();
    let writer = writer().with_env("GIT_CONFIG_GLOBAL", &user);
    let go =
        |address: &str, name| carry_with(&writer, wanted(address, d, name), &Progress::default());
    cloned(go(text(from.path()), "x"));
    assert!(matches!(go("ssh://h.invalid/x", "y"), End::Failed { .. }));
    for ran in [&ssh_ran, &fsmonitor_ran, &hook_ran] {
        assert!(!ran.exists(), "{ran:?}");
    }
    // these are baits: a git in that repository takes them
    write(d, "f", "1");
    ask(d, &["ls-remote", "ssh://h.invalid/x"]);
    ask(d, &["status"]);
    ask(d, &["add", "f"]);
    ask(
        d,
        &[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@b.invalid",
            "commit",
            "-qm1",
        ],
    );
    ask(d, &["checkout", "-q", "-b", "other"]);
    for ran in [ssh_ran, fsmonitor_ran, hook_ran] {
        assert!(ran.exists(), "{ran:?}");
    }
}
