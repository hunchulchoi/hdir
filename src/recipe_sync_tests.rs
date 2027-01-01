use super::*;

fn counted(lines: &[&str]) -> Counts {
    let mut c = Counts::default();
    for l in lines {
        read(l.as_bytes(), &mut c);
    }
    c
}

fn names(of: &[Vec<u8>]) -> Vec<String> {
    let name = |b: &Vec<u8>| String::from_utf8_lossy(b).into_owned();
    of.iter().map(name).collect()
}

/// As rsync 3.2.7 and the openrsync of macOS 27 wrote it on 2027-01-01.
#[test]
fn what_both_kinds_of_rsync_say_is_counted() {
    let gnu = counted(&[
        "created directory /srv/app/static",
        "@@cd+++++++++|4096|./",
        "@@>f+++++++++|2|a",
        "@@<f.st......|15|sub/changed",
        "@@<f..t......|7|same content",
        "@@cL+++++++++|1|in",
        "@@cd+++++++++|4096|new folder/",
        "@@.d..t......|4096|sub/",
        "@@*deleting  |0|x|y",
        "@@*deleting  |0| lead",
        "@@*deleting  |0|sub/gone/",
        r"@@*deleting  |0|sub/\#354\#247\#200.txt",
        "",
    ]);
    assert_eq!((gnu.new, gnu.changed, gnu.bytes), (3, 2, 24));
    assert_eq!(
        names(&gnu.gone),
        ["x|y", " lead", "sub/gone/", "sub/지.txt"]
    );
    let some = ["a", "sub/changed", "same content", "in", "new folder/"];
    assert_eq!(names(&gnu.some), some);
    let open = counted(&[
        "@@<f.st....|15|changed",
        "@@<f+++++++|9|new.txt",
        "@@cd+++++++|64|./",
        "*deleting gone.js",
        "*deleting a|b",
        "*deleting  lead",
        "*deleting sub/old-dir/",
        "skipping non-regular file \"fifo\"",
    ]);
    assert_eq!((open.new, open.changed, open.bytes), (1, 1, 24));
    assert_eq!(
        names(&open.gone),
        ["gone.js", "a|b", " lead", "sub/old-dir/"]
    );
}

#[test]
fn nothing_is_deleted_near_the_root_nor_around_the_home_folder() {
    for no in [
        "",
        "/",
        "//",
        "/srv",
        "/srv/",
        "//srv//",
        "/srv/.",
        "srv/a",
        "/home/me",
        "/home/me/",
        "/home",
        "/home//me/.",
        "/srv/app/..",
        "/srv/../etc/x",
    ] {
        assert!(!may_delete(no.as_bytes(), b"/home/me"), "{no}");
    }
    for yes in ["/srv/app", "/home/me/www", "/home/mea", "/home/other/www"] {
        assert!(may_delete(yes.as_bytes(), b"/home/me"), "{yes}");
    }
    assert!(!may_delete(b"/var/home", b"/var/home/me"));
    // (no home folder is known)
    assert!(may_delete(b"/srv/app", b""));
}

/// The real `sh` and the real rsync, in folders of the test's own: a program
/// in the place of `ssh` runs what it is given on this computer.
#[cfg(unix)]
mod here {
    use super::*;
    use crate::testutil::program;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    struct Env {
        t: tempfile::TempDir,
        hands: Hands,
    }

    const SSH: &str = "while :; do case $1 in -o|-p|-l) shift 2;; *) break;; esac; done; \
shift; exec sh -c \"$*\"";

    fn put(at: PathBuf, text: &str) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    /// `None`: no rsync on this computer. `here/dist` has `a`, `sub/b`.
    fn env() -> Option<Env> {
        if Command::new("rsync").arg("--version").output().is_err() {
            eprintln!("no rsync here: not tested");
            return None;
        }
        let t = tempfile::tempdir().unwrap();
        let at = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(at.join("bin")).unwrap();
        std::fs::create_dir_all(at.join("server")).unwrap();
        program(&at.join("bin/ssh"), SSH);
        let path = at.join("bin");
        program(
            &at.join("rsync"),
            &format!(
                "echo \"$*\" >> '{}/calls'; PATH='{}':$PATH exec rsync \"$@\"",
                at.display(),
                path.display()
            ),
        );
        put(at.join("here/dist/a"), "a");
        put(at.join("here/dist/sub/b"), "b");
        let hands = Hands {
            docker: Arc::new(crate::docker_run::Unavailable),
            session: crate::testutil::local_session_at(&at.join("server"), "web.invalid"),
            services: Arc::new(crate::services_run::Unavailable),
            base: at.join("here"),
            of_folder: false,
            shell: "/bin/sh".into(),
            address: String::new(),
            rsync: at.join("rsync").into(),
        };
        Some(Env { t, hands })
    }

    impl Env {
        fn at(&self, name: &str) -> PathBuf {
            self.t.path().canonicalize().unwrap().join(name)
        }

        fn step(&self, delete: bool) -> Sync {
            Sync {
                from: "dist".into(),
                to: self.at("server/www").into(),
                delete,
            }
        }

        fn count(&self, step: &Sync) -> Result<Counts, No> {
            count(step, &self.hands, &AtomicBool::new(false))
        }

        fn go(&self, step: &Sync, known: &[&str]) -> (Went, Vec<String>) {
            let known: Vec<Vec<u8>> = known.iter().map(|k| k.as_bytes().to_vec()).collect();
            let out = Output::default();
            let went = perform(step, &known, &self.hands, &AtomicBool::new(false), &out);
            (went, out.lines())
        }

        /// All that is in `server/www`, links with an `@`.
        fn there(&self) -> Vec<String> {
            fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
                let Ok(all) = std::fs::read_dir(dir) else {
                    return;
                };
                for e in all {
                    let p = e.unwrap().path();
                    let name = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
                    let m = p.symlink_metadata().unwrap();
                    match (m.is_dir(), m.is_symlink()) {
                        (true, _) => {
                            out.push(name + "/");
                            walk(&p, base, out);
                        }
                        (_, true) => out.push(name + "@"),
                        _ => out.push(name),
                    }
                }
            }
            let (at, mut out) = (self.at("server/www"), Vec::new());
            walk(&at, &at, &mut out);
            out.sort();
            out
        }

        fn calls(&self) -> String {
            std::fs::read_to_string(self.at("calls")).unwrap_or_default()
        }
    }

    fn sorted(mut all: Vec<String>) -> Vec<String> {
        all.sort();
        all
    }

    #[test]
    fn a_count_changes_nothing_and_a_run_does_what_was_counted() {
        let Some(e) = env() else { return };
        put(e.at("server/www/a"), "older");
        put(e.at("server/www/gone.js"), "x");
        put(e.at("server/www/old/1 2"), "x");
        put(e.at("server/www/old/지울 것"), "x");
        let before = e.there();
        let c = e.count(&e.step(true)).unwrap();
        assert_eq!((c.new, c.changed, c.bytes), (2, 1, 2));
        let gone = ["gone.js", "old/", "old/1 2", "old/지울 것"];
        assert_eq!(sorted(names(&c.gone)), gone);
        assert_eq!(e.there(), before);
        // without `delete` they are not even looked for
        let c = e.count(&e.step(false)).unwrap();
        assert_eq!((c.new, c.changed, c.gone.len()), (2, 1, 0));
        let (went, lines) = e.go(&e.step(false), &[]);
        assert_eq!(went, Went::Done, "{lines:?}");
        let mut all = before.clone();
        all.extend(["sub/".into(), "sub/b".into()]);
        assert_eq!(e.there(), sorted(all));
        assert_eq!(std::fs::read_to_string(e.at("server/www/a")).unwrap(), "a");
        let (went, lines) = e.go(&e.step(true), &gone);
        assert_eq!(went, Went::Done);
        assert_eq!(e.there(), ["a", "sub/", "sub/b"]);
        assert!(lines.contains(&"- gone.js".to_string()), "{lines:?}");
        // all is as it should be
        assert_eq!(e.count(&e.step(true)).unwrap(), Counts::default());
    }

    #[test]
    fn what_the_person_was_not_told_of_is_not_deleted() {
        let Some(e) = env() else { return };
        put(e.at("server/www/one"), "x");
        put(e.at("server/www/two"), "x");
        let before = e.there();
        for known in [&[][..], &["one"], &["one", "three"]] {
            let (went, _) = e.go(&e.step(true), known);
            let Went::Deletes(c) = went else {
                panic!("{went:?}")
            };
            assert_eq!(sorted(names(&c.gone)), ["one", "two"]);
            assert_eq!(e.there(), before, "nothing was sent either");
        }
        let sent = |e: &Env| {
            e.calls()
                .lines()
                .filter(|l| l.contains(" -- ") && !l.contains(" -n "))
                .count()
        };
        assert_eq!(sent(&e), 0, "{}", e.calls());
        // less than was said is fine, and never more than there was
        let (went, _) = e.go(&e.step(true), &["one", "two", "three"]);
        assert_eq!(went, Went::Done);
        assert_eq!(e.there(), ["a", "sub/", "sub/b"]);
        assert_eq!(sent(&e), 1);
        // rsync deletes nothing: it would go by what it finds at the end
        for call in e.calls().lines().filter(|l| l.contains("--delete")) {
            assert!(call.contains(" -n "), "{call}");
        }
    }

    /// (as in a folder that visitors put files into)
    #[test]
    fn what_comes_there_while_it_sends_stays() {
        let Some(e) = env() else { return };
        for name in ["one", "old/1", "old/sub/2", "gone/3"] {
            put(e.at("server/www").join(name), "x");
        }
        let c = e.count(&e.step(true)).unwrap();
        assert_eq!(c.gone.len(), 7);
        let known: Vec<String> = names(&c.gone);
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        // the program sends, and at the same time others are at work
        let (rsync, www) = (
            std::fs::read_to_string(e.at("rsync")).unwrap(),
            e.at("server/www"),
        );
        let late = format!(
            "case \"$*\" in *' -n '*|--version) ;; *) cd '{}' && echo l > zzz && echo l > old/late && rm -f gone/3;; esac\n",
            www.display()
        );
        program(
            &e.at("rsync"),
            &(late + rsync.trim_start_matches("#!/bin/sh\n")),
        );
        let (went, lines) = e.go(&e.step(true), &known);
        let Went::Left(left) = went else {
            panic!("{went:?} {lines:?}")
        };
        assert_eq!(sorted(names(&left)), ["old/late", "zzz"]);
        assert_eq!(e.there(), ["a", "old/", "old/late", "sub/", "sub/b", "zzz"]);
        for want in ["- one", "- old/sub", "= zzz", "= old/"] {
            let said = lines.iter().any(|l| l.starts_with(want));
            assert!(said, "{want} {lines:?}");
        }
    }

    /// A disk of macOS takes `Logo.png` and `logo.png` for one name: rsync
    /// writes into the file, and then deletes it by its other name.
    #[test]
    fn what_was_just_sent_is_not_deleted_by_its_other_name() {
        let Some(e) = env() else { return };
        put(e.at("here/dist/logo.png"), "sent now");
        put(e.at("here/dist/한글/x"), "sent now");
        put(e.at("server/www/Logo.png"), "old");
        put(e.at("server/www/한글/X"), "old");
        put(e.at("server/www/gone"), "old");
        // the same on any disk: two names of one file
        put(e.at("here/dist/two"), "sent now");
        put(e.at("server/www/two"), "old");
        std::fs::hard_link(e.at("server/www/two"), e.at("server/www/TWO")).ok();
        let one_name = e.at("server/www/LOGO.PNG").exists();
        // a link is compared itself, not what it leads to
        symlink("nowhere", e.at("here/dist/dead")).unwrap();
        symlink("other", e.at("server/www/DEAD")).unwrap();
        if !one_name {
            put(e.at("here/dist/real"), "sent now");
            put(e.at("server/www/real"), "old");
            symlink("real", e.at("server/www/REAL")).unwrap();
        }
        let c = e.count(&e.step(true)).unwrap();
        let mut want = vec!["gone"];
        if !one_name {
            want.extend(["Logo.png", "한글/X", "DEAD", "REAL"]);
        }
        assert_eq!(
            sorted(names(&c.gone)),
            sorted(want.iter().map(|w| w.to_string()).collect())
        );
        // (rsync puts a new file in the place of one of the two names)
        if !one_name {
            want.push("TWO");
        }
        let (went, lines) = e.go(&e.step(true), &want);
        assert_eq!(went, Went::Done, "{lines:?}");
        for sent in ["logo.png", "한글/x", "two"] {
            let text = std::fs::read_to_string(e.at("server/www").join(sent));
            assert_eq!(text.unwrap(), "sent now", "{sent}");
        }
        let link = std::fs::read_link(e.at("server/www/dead")).unwrap();
        assert_eq!(link, Path::new("nowhere"));
        assert!(!e.at("server/www/gone").exists());
        assert_eq!(e.at("server/www/Logo.png").exists(), one_name);
    }

    /// Neither a link that leads nowhere nor an empty folder is taken for
    /// deleted when the server refuses it.
    #[test]
    fn what_the_server_refuses_to_delete_is_not_told_as_deleted() {
        let Some(e) = env() else { return };
        let shut = e.at("server/www/shut");
        let mode = |m| std::fs::set_permissions(&shut, PermissionsExt::from_mode(m)).unwrap();
        std::fs::create_dir_all(shut.join("empty")).unwrap();
        symlink("nowhere", shut.join("dead")).unwrap();
        for first in ["shut/dead", "shut/empty/"] {
            mode(0o555);
            let (went, lines) = e.go(&e.step(true), &["shut/", "shut/dead", "shut/empty/"]);
            mode(0o755);
            assert!(matches!(went, Went::Failed(_)), "{first}: {went:?}");
            assert!(!lines.iter().any(|l| l.starts_with("- ")), "{lines:?}");
            let at = e.at("server/www").join(first);
            assert!(at.symlink_metadata().is_ok(), "{first}");
            let _ = std::fs::remove_file(shut.join("dead"));
        }
    }

    /// Someone else makes the file anew right after it was deleted.
    #[test]
    fn what_is_there_again_is_left() {
        let Some(mut e) = env() else { return };
        put(e.at("server/www/one"), "x");
        put(e.at("server/www/two"), "x");
        let (home, one) = (e.at("server"), e.at("server/www/one"));
        let cmd = crate::testutil::FakeCmd::new(move |a| {
            let sh = crate::testutil::LocalSh { home: home.clone() };
            let a: Vec<OsString> = a.iter().map(OsString::from).collect();
            let text = crate::testutil::unwrap_login(&a.last().unwrap().to_string_lossy());
            if !text.contains("rm -f") {
                return crate::session::Cmd::run(&sh, &a);
            }
            let again = format!("|| r=1; echo new > '{}';", one.display());
            let text = text.replace("|| r=1;", &again);
            let mut run = Command::new("sh");
            let out = run.arg("-c").arg(text).current_dir(&home).output().unwrap();
            crate::session::CmdOutput {
                code: out.status.code(),
                stdout: out.stdout,
                stderr: out.stderr,
            }
        });
        e.hands.session = crate::testutil::session(cmd);
        let (went, lines) = e.go(&e.step(true), &["one", "two"]);
        assert_eq!(went, Went::Left(vec![b"one".to_vec()]), "{lines:?}");
        assert!(lines.iter().any(|l| l == "- two"), "{lines:?}");
        assert_eq!(e.there(), ["a", "one", "sub/", "sub/b"]);
    }

    /// Ended while it deletes: what the server said by then is told.
    #[test]
    fn what_was_deleted_by_the_end_is_known() {
        let Some(mut e) = env() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let cmd = crate::testutil::FakeCmd::new(move |_| {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
            crate::session::CmdOutput {
                code: Some(0),
                stdout: b"-./one\0.\0".to_vec(),
                stderr: Vec::new(),
            }
        });
        e.hands.session = crate::testutil::session(cmd);
        let nothing = Work { all: "", each: "" };
        let (said, end) = done_there(
            Path::new("/srv/x/www"),
            &[b"one"],
            &nothing,
            &e.hands,
            &cancel,
        );
        assert_eq!(said, [b"-./one"]);
        assert_eq!(end, Err(crate::session::cancelled_msg().into()));
    }

    /// Without `delete` as well: a link to a folder that others fill is gone
    /// when a real folder comes in its place.
    #[test]
    fn what_gives_way_to_something_of_another_kind_is_told_of() {
        let Some(e) = env() else { return };
        put(e.at("here/dist/uploads/x"), "x");
        put(e.at("here/dist/conf/y"), "y");
        put(e.at("here/dist/all/new/z"), "z");
        symlink("a", e.at("here/dist/ln")).unwrap();
        put(e.at("server/shared/photo"), "p");
        // (found through the link only: that one stays)
        put(e.at("server/shared/x"), "p");
        put(e.at("server/www/conf"), "old");
        put(e.at("server/www/ln"), "old");
        put(e.at("server/www/all/other"), "o");
        symlink("../shared", e.at("server/www/uploads")).unwrap();
        symlink("../shared/photo", e.at("server/www/a")).unwrap();
        let before = e.there();
        let want = ["a", "conf", "ln", "uploads"];
        for delete in [false, true] {
            let c = e.count(&e.step(delete)).unwrap();
            assert_eq!(sorted(names(&c.replaced)), want);
            assert_eq!(names(&c.gone), ["all/other"][usize::from(!delete)..]);
            let (went, _) = e.go(&e.step(delete), &["a", "conf", "all/other"]);
            assert!(matches!(went, Went::Deletes(_)), "{went:?}");
            assert_eq!(e.there(), before);
        }
        assert_eq!(e.go(&e.step(false), &want).0, Went::Done);
        assert!(e.at("server/www/uploads/x").exists());
        assert!(!e.at("server/www/uploads").is_symlink());
        for stays in ["photo", "x"] {
            let text = std::fs::read_to_string(e.at("server/shared").join(stays));
            assert_eq!(text.unwrap(), "p");
        }
        assert_eq!(e.count(&e.step(false)).unwrap(), Counts::default());
        // a folder that would have to go for a file is the person's to move
        std::fs::remove_file(e.at("server/www/a")).unwrap();
        put(e.at("server/www/a/in"), "x");
        for delete in [false, true] {
            let c = e.count(&e.step(delete));
            assert!(matches!(c, Err(No::There(_))), "{c:?}");
            let (went, _) = e.go(&e.step(delete), &["a", "a/in"]);
            assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        }
        assert!(e.at("server/www/a/in").exists());
    }

    #[test]
    fn only_just_what_was_named_is_deleted() {
        let Some(e) = env() else { return };
        let odd = [
            "-rf",
            "it's",
            "$(touch hacked)",
            " lead",
            "a\nb",
            "지울 것",
            "*",
            "x\\#012y",
            "q\"`",
        ];
        for name in odd {
            put(e.at("server/www").join(name), "x");
        }
        put(e.at("server/www/-d/-f"), "x");
        symlink("../outside", e.at("server/www/link")).unwrap();
        symlink("nowhere", e.at("server/www/dead")).unwrap();
        put(e.at("server/www/deep/er/still/x"), "x");
        put(e.at("server/outside/keep"), "x");
        let c = e.count(&e.step(true)).unwrap();
        assert_eq!(c.gone.len(), odd.len() + 8);
        let known: Vec<String> = names(&c.gone);
        // all but one were shown: nothing is done at all
        let some: Vec<&str> = known.iter().skip(1).map(String::as_str).collect();
        assert!(matches!(e.go(&e.step(true), &some).0, Went::Deletes(_)));
        assert!(e.at("server/www/it's").exists());
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        let (went, lines) = e.go(&e.step(true), &known);
        assert_eq!(went, Went::Done, "{lines:?}");
        assert_eq!(e.there(), ["a", "sub/", "sub/b"]);
        assert!(e.at("server/outside/keep").exists());
        assert!(!e.at("server/hacked").exists() && !e.at("server/www/hacked").exists());
    }

    /// More names than one command holds; also, ended on the way, only what
    /// the last command did is not known.
    #[test]
    fn many_are_deleted_in_several_commands() {
        let Some(mut e) = env() else { return };
        let sh = crate::testutil::LocalSh {
            home: e.at("server"),
        };
        let cmd = crate::testutil::FakeCmd::new(move |a| {
            let a: Vec<OsString> = a.iter().map(OsString::from).collect();
            crate::session::Cmd::run(&sh, &a)
        });
        e.hands.session = crate::testutil::session(Arc::clone(&cmd));
        let long = "n".repeat(200);
        for i in 0..900 {
            put(e.at("server/www").join(format!("d{}/{long}{i}", i % 7)), "");
        }
        let c = e.count(&e.step(true)).unwrap();
        assert_eq!(c.gone.len(), 907);
        let known: Vec<String> = names(&c.gone);
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        assert_eq!(e.go(&e.step(true), &known).0, Went::Done);
        assert_eq!(e.there(), ["a", "sub/", "sub/b"]);
        let cmds = cmd.remote_cmds().into_iter();
        let cmds = cmds.map(|c| crate::testutil::unwrap_login(&c));
        let sizes: Vec<usize> = (cmds.filter(|c| c.contains("rm -f")))
            .map(|c| c.matches("'./").count())
            .collect();
        assert_eq!(sizes.iter().sum::<usize>(), 900, "{sizes:?}");
        assert!(sizes.iter().all(|n| *n <= AT_ONCE), "{sizes:?}");
    }

    /// What the system leaves in a folder is no build.
    #[test]
    fn a_folder_with_only_marks_in_it_is_empty() {
        let Some(e) = env() else { return };
        put(e.at("server/www/one"), "x");
        std::fs::remove_dir_all(e.at("here/dist")).unwrap();
        put(e.at("here/dist/.DS_Store"), "x");
        put(e.at("here/dist/assets/.gitkeep"), "");
        assert!(matches!(e.count(&e.step(true)), Err(No::Here(_))));
        put(e.at("here/dist/assets/.htaccess"), "");
        assert!(e.count(&e.step(true)).is_ok());
    }

    /// A build that failed leaves an empty folder.
    #[test]
    fn an_empty_folder_does_not_empty_the_server() {
        let Some(e) = env() else { return };
        put(e.at("server/www/one"), "x");
        std::fs::remove_dir_all(e.at("here/dist")).unwrap();
        std::fs::create_dir_all(e.at("here/dist/only/folders")).unwrap();
        assert!(matches!(e.count(&e.step(true)), Err(No::Here(_))));
        let (went, _) = e.go(&e.step(true), &["one"]);
        assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        assert!(e.count(&e.step(false)).is_ok());
        std::fs::remove_dir_all(e.at("here/dist")).unwrap();
        for delete in [true, false] {
            assert!(matches!(e.count(&e.step(delete)), Err(No::Here(_))));
            let (went, _) = e.go(&e.step(delete), &["one"]);
            assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        }
        assert_eq!(e.there(), ["one"]);
        assert_eq!(e.calls().matches("--server").count(), 0);
    }

    /// What cannot be read looks as if it were not there.
    #[test]
    fn a_folder_that_cannot_be_read_deletes_nothing() {
        let Some(e) = env() else { return };
        put(e.at("server/www/sub/b"), "b");
        let sub = e.at("here/dist/sub");
        let may = |mode| std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(mode));
        may(0o000).unwrap();
        // (root reads everything)
        let hidden = std::fs::read_dir(&sub).is_err();
        let count = e.count(&e.step(true));
        let (went, _) = e.go(&e.step(true), &["sub/b", "sub/"]);
        may(0o755).unwrap();
        if hidden {
            assert!(matches!(count, Err(No::There(_))), "{count:?}");
            assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        }
        assert!(e.at("server/www/sub/b").exists());
    }

    #[test]
    fn links_stay_links_and_do_not_lead_out() {
        let Some(mut e) = env() else { return };
        put(e.at("here/secret"), "s");
        symlink("a", e.at("here/dist/in")).unwrap();
        symlink(e.at("here/secret"), e.at("here/dist/out")).unwrap();
        symlink("../secret", e.at("here/dist/up")).unwrap();
        assert_eq!(e.go(&e.step(false), &[]).0, Went::Done);
        assert_eq!(e.there(), ["a", "in@", "sub/", "sub/b"]);
        // the folder itself by way of a link
        put(e.at("other/x"), "x");
        symlink(e.at("other"), e.at("here/link")).unwrap();
        let mut step = e.step(false);
        step.from = "link".into();
        assert!(e.count(&step).is_ok());
        e.hands.of_folder = true;
        assert!(matches!(e.count(&step), Err(No::Here(_))));
        assert!(e.count(&e.step(false)).is_ok());
        // a file is no folder
        step.from = "dist/a".into();
        assert!(matches!(e.count(&step), Err(No::Here(_))));
    }

    #[test]
    fn the_folder_on_the_server_is_looked_at_first() {
        let Some(e) = env() else { return };
        let to = |to: PathBuf, delete: bool| Sync {
            to: to.into(),
            ..e.step(delete)
        };
        // it is made where there is one to make it in
        let c = e.count(&to(e.at("server/new"), true)).unwrap();
        assert_eq!((c.new, c.changed, c.gone.len()), (3, 0, 0));
        assert!(!e.at("server/new").exists());
        let none = e.count(&to(e.at("server/no/new"), false));
        assert!(matches!(none, Err(No::There(_))), "{none:?}");
        put(e.at("server/file"), "x");
        let file = e.count(&to(e.at("server/file"), false));
        assert!(matches!(file, Err(No::There(_))), "{file:?}");
        // a link to where nothing may be deleted: the home folder on the
        // server, here one of the test's own
        symlink("../server", e.at("server/up")).unwrap();
        let home = e.count(&to(e.at("server/up"), true));
        assert!(matches!(home, Err(No::Never(_))), "{home:?}");
        assert!(!e.calls().contains("server/up") && !e.calls().contains("server/ "));
        assert!(e.count(&to(e.at("server/up"), false)).is_ok());
        // (only counted: nothing is there, and nothing is made)
        let high = e.count(&to("/hdir-test-no-such-folder".into(), true));
        assert!(matches!(high, Err(No::Never(_))), "{high:?}");
        // rsync is given the folder itself: a link may lead elsewhere by then
        std::fs::create_dir_all(e.at("server/v1")).unwrap();
        symlink("v1", e.at("server/now")).unwrap();
        assert!(e.count(&to(e.at("server/now"), true)).is_ok());
        let calls = e.calls();
        assert!(
            calls.contains("server/v1") && !calls.contains("server/now"),
            "{calls}"
        );
        // letters that rsync takes for a pattern
        std::fs::create_dir_all(e.at("server/w[1]")).unwrap();
        let odd = e.count(&to(e.at("server/w[1]"), false));
        assert!(matches!(odd, Err(No::Never(_))), "{odd:?}");
        // and those that only a shell would take for something
        let odd = to(e.at("server/it's $(touch hacked) 폴더"), false);
        assert_eq!(e.go(&odd, &[]).0, Went::Done);
        assert!(Path::new(&odd.to).join("sub/b").exists());
    }

    /// What is asked of the server, without rsync.
    #[test]
    fn the_server_says_what_stands_there() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().canonicalize().unwrap();
        std::fs::create_dir(at.join("it's a 폴더")).unwrap();
        std::fs::write(at.join("file"), "x").unwrap();
        symlink("it's a 폴더", at.join("link")).unwrap();
        symlink("nowhere", at.join("dead")).unwrap();
        let ask = |name: &str| {
            let cmd = there_cmd(at.join(name).as_os_str().as_bytes());
            let out = Command::new("sh")
                .arg("-c")
                .arg(OsStr::from_bytes(&cmd))
                .output();
            there(&out.unwrap().stdout).expect(name)
        };
        let real = at.join("it's a 폴더").as_os_str().as_bytes().to_vec();
        for folder in ["it's a 폴더", "link", "link/"] {
            let it = ask(folder);
            assert_eq!((it.kind, &it.real), (Kind::Folder, &real), "{folder}");
            assert!(it.home.starts_with(b"/"), "{it:?}");
        }
        for (name, kind) in [
            ("file", Kind::Other),
            ("dead", Kind::Other),
            ("new", Kind::New),
            ("new/", Kind::New),
            ("no/new", Kind::NoParent),
            ("file/new", Kind::NoParent),
        ] {
            let it = ask(name);
            assert_eq!((it.kind, it.real.len()), (kind, 0), "{name}");
        }
        for no in [
            &b""[..],
            b"what",
            b"hi\n.\0/x\n\0folder\0/h\n\0v\0",
            b".\0/x\n\0what\0/h\n\0v\0",
        ] {
            assert!(there(no).is_none());
        }
        // a name that ends with a line break is another folder's
        std::fs::create_dir(at.join("www")).unwrap();
        std::fs::create_dir(at.join("www\n")).unwrap();
        let real = at.join("www\n").as_os_str().as_bytes().to_vec();
        assert_eq!(ask("www\n").real, real);
        // a home folder that is not there is still known by its name
        let cmd = there_cmd(at.join("www").as_os_str().as_bytes());
        let out = Command::new("sh")
            .arg("-c")
            .arg(OsStr::from_bytes(&cmd))
            .env("HOME", "/no/such/home")
            .output();
        assert_eq!(there(&out.unwrap().stdout).unwrap().home, b"/no/such/home");
    }

    /// Programs that only say something and end: what becomes of it.
    #[test]
    fn how_rsync_ended_is_told() {
        let Some(e) = env() else { return };
        put(e.at("server/www/one"), "x");
        let real = |run: &str| {
            format!(
                "case \"$*\" in --version) echo 'rsync  version 3.2.7  protocol version 31';; \
*' -n '*) echo '@@*deleting  |0|one';; *) {run};; esac"
            )
        };
        let go = |run: &str| {
            program(&e.at("rsync"), &real(run));
            e.go(&e.step(true), &["one"])
        };
        assert_eq!(go("echo '@@<f+++++++++|3|new'").0, Went::Done);
        assert!(e.there().is_empty());
        put(e.at("server/www/one"), "x");
        for (code, words) in [
            (23, "no permission"),
            (24, "gone by now"),
            (11, "disk full"),
        ] {
            let (went, _) = go(&format!("echo 'rsync: {words}' >&2; exit {code}"));
            let Went::Failed(why) = went else {
                panic!("{code}: {went:?}")
            };
            assert!(why.contains(words), "{why}");
        }
        // what cannot be counted again is not deleted
        let sent = e.at("sent").display().to_string();
        let text = real(&format!("touch '{sent}'")).replace(
            "*' -n '*)",
            &format!("*' -n '*) [ ! -e '{sent}' ] || exit 12;"),
        );
        program(&e.at("rsync"), &text);
        assert!(matches!(e.go(&e.step(true), &["one"]).0, Went::Failed(_)));
        assert_eq!(e.there(), ["one"]);
        // one that is refused: those before it are told of
        put(e.at("server/www/two/in"), "x");
        program(
            &e.at("rsync"),
            &real("true").replace("one'", "one'; echo '@@*deleting  |0|two'"),
        );
        let (went, lines) = e.go(&e.step(true), &["one", "two"]);
        assert!(
            matches!(&went, Went::Failed(why) if why.contains("two")),
            "{went:?}"
        );
        assert_eq!(lines, ["- one"]);
        assert!(
            matches!(&went, Went::Failed(why) if why.contains("1/2")),
            "{went:?}"
        );
        assert_eq!(e.there(), ["two/", "two/in"]);
        std::fs::remove_dir_all(e.at("server/www/two")).unwrap();
        put(e.at("server/www/one"), "x");
        // one that cannot be counted does nothing
        program(
            &e.at("rsync"),
            "case $1 in --version) exit 0;; *) exit 12;; esac",
        );
        let (went, _) = e.go(&e.step(true), &["one"]);
        assert!(matches!(went, Went::NotRun(_)), "{went:?}");
        std::fs::remove_file(e.at("rsync")).unwrap();
        let none = e.count(&e.step(true));
        assert!(matches!(none, Err(No::Never(_))), "{none:?}");
        assert_eq!(e.there(), ["one"]);
    }

    #[test]
    fn a_run_is_ended_on_the_way() {
        let Some(e) = env() else { return };
        let begun = e.at("begun");
        let text = format!(
            "case \"$*\" in --version) echo 'rsync  version 3.2.7';; *' -n '*) ;; \
*) touch '{}'; exec sleep 60;; esac",
            begun.display()
        );
        program(&e.at("rsync"), &text);
        let cancel = Arc::new(AtomicBool::new(false));
        let (step, hands, flag) = (e.step(false), e.hands.clone(), Arc::clone(&cancel));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(perform(&step, &[], &hands, &flag, &Output::default()));
        });
        let long = Duration::from_secs(30);
        let start = std::time::Instant::now();
        while !begun.exists() {
            assert!(start.elapsed() < long);
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let went = rx.recv_timeout(long).expect("it goes on");
        assert_eq!(went, Went::Failed(crate::session::cancelled_msg().into()));
    }
}
