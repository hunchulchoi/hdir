//! HDIR-585: the look at paths of a server. The scripts are run with `sh` on
//! this computer, in temporary folders only.

use super::*;

fn there(at: &At) -> &Found {
    match at {
        At::There { found, .. } => found,
        other => panic!("{other:?}"),
    }
}

#[test]
fn remote_look_reads_each_answer_in_its_order() {
    // 0x41ed: a folder 0755; 0x89ed: a file 04755; 0xa1ff: a link
    let out = b"F 41ed 16 7 96 100 101 501 20 1 .\n\
                N .\n\
                F 89ed -3 9 0 200 201 0 0 - .\n\
                E Permission denied .\n\
                F a1ff 16 8 3 1 2 501 20 - .\n\
                F 41c0 16 9 64 1 2 501 20 ? .\n";
    let got = parse(out, 6).unwrap();
    let dir = there(&got[0]);
    assert_eq!((dir.dir, dir.file, dir.link), (true, false, false));
    assert_eq!(
        (dir.id, dir.mode, dir.owner),
        (Some((16, 7)), 0o755, (501, 20))
    );
    assert!(dir.empty);
    assert_eq!(dir.mtime, Some(100_000_000_000));
    assert_eq!(dir.ctime, Some(101_000_000_000));
    assert_eq!(got[1], At::Gone);
    let file = there(&got[2]);
    assert_eq!(
        (file.file, file.mode, file.len, file.empty),
        (true, 0o4755, 0, true)
    );
    assert_eq!(file.id, Some((-3i64 as u64, 9)));
    assert_eq!(got[3], At::Unread("Permission denied".into()));
    assert!(there(&got[4]).link && !there(&got[4]).dir);
    assert!(matches!(&got[5], At::There { unlisted: true, found } if !found.empty));
}

#[test]
fn remote_look_takes_a_short_or_odd_answer_for_an_error() {
    let line = "F 41ed 16 7 96 100 101 501 20 1 .\n";
    assert!(parse(line.as_bytes(), 2).is_err(), "one line missing");
    assert!(parse(line.as_bytes(), 0).is_err(), "one line too many");
    for odd in [
        "F 41ed 16 7 96 100 101 501 20 1\n",
        "F 41ed 16 7 96 100 101 501 1 .\n",
        "F 41ed 16 x 96 100 101 501 20 1 .\n",
        "F 41ed 16 7 96 100 101 501 20 2 .\n",
        "what .\n",
        "",
    ] {
        assert!(parse(odd.as_bytes(), 1).is_err(), "{odd:?}");
    }
}

#[test]
fn remote_look_quotes_the_paths_and_never_prints_them() {
    for os in [RemoteOs::Linux, RemoteOs::Bsd] {
        let script = script(
            &os,
            &[(b"/a b/it's".as_slice(), true), (b"-x".as_slice(), false)],
        );
        let text = String::from_utf8(script).unwrap();
        assert!(text.contains(r"l e '/a b/it'\''s'"), "{text}");
        assert!(text.contains("l - '-x'"), "{text}");
        assert!(text.contains(" -- \"$2\""), "{text}");
        let format = match os {
            RemoteOs::Bsd => "stat -f",
            _ => "stat -c",
        };
        assert!(text.contains(format), "{text}");
        assert!(!text.contains("%.") && !text.contains("%W"), "{text}");
    }
}

#[cfg(unix)]
mod on_a_stand_in {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    const LIMIT: Duration = Duration::from_secs(30);

    fn asked(home: &Path, paths: &[(PathBuf, bool)]) -> Vec<At> {
        let s = crate::testutil::local_session(home);
        let refs: Vec<(&Path, bool)> = paths.iter().map(|(p, e)| (p.as_path(), *e)).collect();
        look(&s, &refs, &AtomicBool::new(false), LIMIT).unwrap()
    }

    #[test]
    fn remote_look_finds_each_kind_by_any_name() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let names = ["a b", "it's \"q\"", "줄\n바꿈", "-dash", "$(x) `y`"];
        for n in names {
            fs::write(home.join(n), "12345").unwrap();
        }
        fs::create_dir(home.join("empty")).unwrap();
        fs::create_dir_all(home.join("full")).unwrap();
        fs::write(home.join("full/\n"), "").unwrap();
        fs::create_dir(home.join("x")).unwrap();
        fs::write(home.join("x/x"), "").unwrap();
        std::os::unix::fs::symlink("nowhere", home.join("link")).unwrap();
        let mut paths: Vec<(PathBuf, bool)> = names.iter().map(|n| (home.join(n), false)).collect();
        for n in ["empty", "full", "x", "link", "missing", "a b/below"] {
            paths.push((home.join(n), true));
        }
        let got = asked(&home, &paths);
        for (n, at) in names.iter().zip(&got) {
            let meta = fs::symlink_metadata(home.join(n)).unwrap();
            let found = there(at);
            assert_eq!(found.id, Some((meta.dev(), meta.ino())), "{n:?}");
            assert_eq!((found.file, found.len), (true, 5), "{n:?}");
            assert_eq!(found.mtime, Some(meta.mtime() * 1_000_000_000), "{n:?}");
            assert_eq!(found.mode, meta.mode() & 0o7777, "{n:?}");
            assert_eq!(found.owner, (meta.uid(), meta.gid()), "{n:?}");
        }
        let rest = &got[names.len()..];
        assert!(there(&rest[0]).empty && there(&rest[0]).dir);
        assert!(!there(&rest[1]).empty, "a name of a newline only");
        assert!(!there(&rest[2]).empty);
        assert!(there(&rest[3]).link, "not followed");
        assert_eq!(rest[4], At::Gone);
        assert!(matches!(rest[5], At::Unread(_)), "{:?}", rest[5]);
    }

    #[test]
    fn remote_look_never_calls_what_it_cannot_read_gone() {
        // SAFETY: no arguments, cannot fail
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root reads everything");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let shut = home.join("shut");
        fs::create_dir(&shut).unwrap();
        fs::write(shut.join("f"), "").unwrap();
        fs::create_dir(home.join("unlisted")).unwrap();
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        mode(&shut, 0o000);
        mode(&home.join("unlisted"), 0o100);
        let got = asked(
            &home,
            &[
                (shut.join("f"), false),
                (shut.join("no"), false),
                (home.join("unlisted"), true),
            ],
        );
        mode(&shut, 0o700);
        mode(&home.join("unlisted"), 0o700);
        assert!(matches!(got[0], At::Unread(_)), "{:?}", got[0]);
        assert!(matches!(got[1], At::Unread(_)), "{:?}", got[1]);
        assert!(
            matches!(got[2], At::There { unlisted: true, .. }),
            "{:?}",
            got[2]
        );
    }

    #[test]
    fn remote_look_splits_many_paths_into_several_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let long = "n".repeat(200);
        let paths: Vec<(PathBuf, bool)> = (0..900)
            .map(|i| (home.join(format!("{long}{i}")), false))
            .collect();
        fs::write(&paths[899].0, "").unwrap();
        let got = asked(&home, &paths);
        assert_eq!(got.len(), 900);
        assert!(got[..899].iter().all(|a| *a == At::Gone));
        assert!(there(&got[899]).file);
    }
}

/// The limit is for all commands of a look together.
#[test]
fn remote_look_has_one_limit_for_all_of_its_commands() {
    let line = "F 81a4 1 2 3 4 5 6 7 - .\n";
    let fake = crate::testutil::FakeCmd::new(move |argv| {
        std::thread::sleep(Duration::from_millis(60));
        let asked = argv.last().map_or(0, |cmd| cmd.matches("; l - ").count());
        crate::testutil::ok(&line.repeat(asked))
    });
    let s = crate::testutil::session(std::sync::Arc::clone(&fake));
    let paths: Vec<std::path::PathBuf> = (0..400)
        .map(|i| format!("/srv/{}{i}", "d/".repeat(1500)).into())
        .collect();
    let asked: Vec<(&Path, bool)> = paths.iter().map(|p| (p.as_path(), false)).collect();
    let never = AtomicBool::new(false);
    let all = look(&s, &asked, &never, Duration::from_secs(600));
    assert_eq!(all.unwrap().len(), 400);
    let needed = fake.remote_cmds().len();
    assert!(needed > 5, "{needed}");
    assert!(look(&s, &asked, &never, Duration::from_millis(100)).is_err());
    let begun = fake.remote_cmds().len() - needed;
    assert!(begun < needed, "{begun} of {needed}");
}
