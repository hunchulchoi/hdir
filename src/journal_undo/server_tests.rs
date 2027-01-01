//! HDIR-585: the plan and the run of an undo on a server. The scripts are run
//! with `sh` on this computer, in temporary folders only.

use std::path::{Path, PathBuf};

use super::*;
use crate::journal::{Item, Op, Place};

#[test]
fn journal_undo_server_asks_for_the_item_and_its_old_place_once() {
    let mut e = Entry::new(Op::Rename);
    e.src = Some(Place::new(Some("web1"), Path::new("/srv/www")));
    let mut item = Item::new("old", None);
    item.to = Some(crate::journal::Stored::of("new"));
    (item.dev, item.ino, item.mtime) = (Some(1), Some(2), Some(0));
    e.items.push(item);
    let got = wanted(&e);
    let paths: Vec<PathBuf> = got.iter().map(|(p, _)| p.clone()).collect();
    let want = ["/srv/www/new", "/srv/www/old"];
    assert_eq!(paths, want.map(PathBuf::from));
    assert!(got.iter().all(|(_, listed)| !listed));
    e.op = Op::Mkdir;
    (e.dst, e.src) = (e.src.take(), None);
    let listed: Vec<_> = wanted(&e).into_iter().filter(|(_, l)| *l).collect();
    assert_eq!(listed, [(PathBuf::from("/srv/www/old"), true)]);
    // without an identity there is nothing to look for
    e.items[0].ino = None;
    assert!(wanted(&e).is_empty());
}

/// `stat` prints device numbers without a sign on every system, and FreeBSD
/// has some of 64 bits.
#[test]
fn journal_undo_server_compares_large_device_numbers_as_they_are_printed() {
    let dev = u64::MAX - 5;
    let mut item = Item::new("d", None);
    (item.dev, item.ino) = (Some(dev), Some(7));
    for os in [RemoteOs::Bsd, RemoteOs::Linux] {
        let at = Path::new("/srv/d");
        let cmd = act_cmd(&os, Op::Mkdir, &item, at, at).unwrap();
        let cmd = String::from_utf8(cmd).unwrap();
        assert!(cmd.contains(&format!("= '{dev}:7' ]")), "{cmd}");
        let line = match os {
            RemoteOs::Bsd => format!("F 41ed {dev} 7 64 1 1 0 0 1 .\n"),
            _ => format!("F 41ed {dev} 7 4096 1 1 0 0 1 .\n"),
        };
        let At::There { found, .. } = &remote_look::parse(line.as_bytes(), 1).unwrap()[0] else {
            panic!("not there");
        };
        assert_eq!(found.id, Some((dev, 7)));
    }
}

#[cfg(unix)]
mod on_a_stand_in {
    use super::*;
    use crate::journal_undo::{Bin, Plan, Why, plan};
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::remote::{ScpMode, SshTarget};
    use crate::session::{Cmd, CmdOutput, RemoteSession, Stream};
    use crate::testutil::{LocalSh, fail, local_os, local_session};
    use crate::trash::Watch;

    struct Srv {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        s: Arc<RemoteSession>,
    }

    fn server() -> Srv {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let s = local_session(&home);
        Srv { _tmp: tmp, home, s }
    }

    fn nanos(secs: i64) -> Option<i64> {
        Some(secs * 1_000_000_000)
    }

    /// The item `name` of the server's home, as the record would have it.
    fn item(home: &Path, name: &str) -> Item {
        let m = fs::symlink_metadata(home.join(name)).unwrap();
        let mut item = Item::new(name, None);
        (item.dev, item.ino) = (Some(m.dev()), Some(m.ino()));
        item.size = m.is_file().then_some(m.len());
        item.mtime = nanos(m.mtime());
        item.ctime = nanos(m.ctime());
        item
    }

    fn record(home: &Path, op: Op, items: Vec<Item>) -> Entry {
        let mut e = Entry::new(op);
        let there = Some(Place::new(Some("prod"), home));
        match op {
            Op::Mkdir | Op::NewFile => e.dst = there,
            _ => e.src = there,
        }
        e.items = items;
        e
    }

    /// `old` was renamed to `new`, which is there now.
    fn renamed(home: &Path, old: &str, new: &str) -> Entry {
        let mut it = item(home, new);
        it.name = crate::journal::Stored::of(old);
        it.to = Some(crate::journal::Stored::of(new));
        record(home, Op::Rename, vec![it])
    }

    fn mode_changed(home: &Path, name: &str, was: u32, now: u32) -> Item {
        let path = home.join(name);
        fs::set_permissions(&path, fs::Permissions::from_mode(now)).unwrap();
        let mut it = item(home, name);
        (it.mode_was, it.mode_now) = (Some(was), Some(now));
        it
    }

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().mode() & 0o7777
    }

    fn planned(srv: &Srv, e: &Entry) -> Plan {
        let disk = disk(e, &srv.s, &AtomicBool::new(false)).unwrap();
        plan(e, &[], &disk, &Bin::NoView, None)
    }

    fn skips(srv: &Srv, e: &Entry) -> Vec<Option<Why>> {
        planned(srv, e).rows.into_iter().map(|r| r.skip).collect()
    }

    fn all(e: &Entry) -> HashSet<usize> {
        (0..e.items.len()).collect()
    }

    fn ran(srv: &Srv, e: &Entry) -> Ran {
        run(e, &all(e), &srv.s, &Watch::default())
    }

    /// The act of one item of `e`, as it is sent, and its exit code.
    fn act(srv: &Srv, e: &Entry) -> Option<i32> {
        let it = &e.items[0];
        let now = e.current(it).unwrap();
        let cmd = act_cmd(&local_os(), e.op, it, &now, &e.original(it)).unwrap();
        srv.s.exec(&cmd).unwrap().code
    }

    #[test]
    fn journal_undo_server_renames_any_name_back() {
        for (old, new) in [
            ("a b", "c d"),
            ("it's", "\"q\""),
            ("옛\n이름", "새\n이름"),
            ("-old", "-new"),
            ("$(x)", "`y`"),
        ] {
            let srv = server();
            fs::write(srv.home.join(new), "1").unwrap();
            let e = renamed(&srv.home, old, new);
            assert_eq!(skips(&srv, &e), [None], "{old:?}");
            let got = ran(&srv, &e);
            assert_eq!(got.done, [srv.home.join(old)], "{:?}", got.skipped);
            assert_eq!(got.gone, [srv.home.join(new)]);
            assert!(srv.home.join(old).exists() && !srv.home.join(new).exists());
        }
    }

    #[test]
    fn journal_undo_server_the_script_acts_on_the_recorded_item_only() {
        let srv = server();
        fs::write(srv.home.join("new"), "1").unwrap();
        let e = renamed(&srv.home, "old", "new");
        // another file takes the name between the look and the act
        fs::write(srv.home.join("other"), "1").unwrap();
        fs::rename(srv.home.join("other"), srv.home.join("new")).unwrap();
        assert_eq!(act(&srv, &e), Some(OTHER));
        assert!(!srv.home.join("old").exists());
        // the old name is taken
        let e = renamed(&srv.home, "old", "new");
        fs::write(srv.home.join("old"), "theirs").unwrap();
        assert_eq!(act(&srv, &e), Some(crate::remote::RENAME_EXISTS));
        assert_eq!(fs::read_to_string(srv.home.join("old")).unwrap(), "theirs");
        // also by a link that leads nowhere
        fs::remove_file(srv.home.join("old")).unwrap();
        std::os::unix::fs::symlink("nowhere", srv.home.join("old")).unwrap();
        assert_eq!(act(&srv, &e), Some(crate::remote::RENAME_EXISTS));
        fs::remove_file(srv.home.join("old")).unwrap();
        fs::remove_file(srv.home.join("new")).unwrap();
        assert_eq!(act(&srv, &e), Some(GONE));
    }

    #[test]
    fn journal_undo_server_skips_another_file_a_taken_name_and_what_filled() {
        let srv = server();
        fs::write(srv.home.join("new"), "1").unwrap();
        let e = renamed(&srv.home, "old", "new");
        fs::write(srv.home.join("old"), "").unwrap();
        assert_eq!(skips(&srv, &e), [Some(Why::Taken)]);
        fs::write(srv.home.join("other"), "1").unwrap();
        fs::rename(srv.home.join("other"), srv.home.join("new")).unwrap();
        assert_eq!(skips(&srv, &e), [Some(Why::OtherFile)]);
        assert_eq!(ran(&srv, &e).done, Vec::<PathBuf>::new());

        fs::create_dir(srv.home.join("d")).unwrap();
        let mut it = item(&srv.home, "d");
        fs::write(srv.home.join("d/in"), "keep").unwrap();
        it.mtime = item(&srv.home, "d").mtime;
        let e = record(&srv.home, Op::Mkdir, vec![it]);
        assert_eq!(skips(&srv, &e), [Some(Why::NotEmpty)]);
        assert_eq!(act(&srv, &e), Some(crate::remote::NOT_EMPTY));
        assert!(srv.home.join("d/in").exists());

        fs::write(srv.home.join("f"), "").unwrap();
        let mut it = item(&srv.home, "f");
        fs::write(srv.home.join("f"), "keep").unwrap();
        it.mtime = item(&srv.home, "f").mtime;
        let e = record(&srv.home, Op::NewFile, vec![it]);
        assert_eq!(skips(&srv, &e), [Some(Why::NotEmpty)]);
        assert_eq!(act(&srv, &e), Some(crate::remote::NOT_EMPTY));
        assert_eq!(fs::read_to_string(srv.home.join("f")).unwrap(), "keep");
    }

    #[test]
    fn journal_undo_server_removes_an_empty_new_folder_and_file_only() {
        let srv = server();
        for (name, op) in [("-빈 'd'", Op::Mkdir), ("-빈 'f'", Op::NewFile)] {
            match op {
                Op::Mkdir => fs::create_dir(srv.home.join(name)).unwrap(),
                _ => fs::write(srv.home.join(name), "").unwrap(),
            }
            let e = record(&srv.home, op, vec![item(&srv.home, name)]);
            assert_eq!(skips(&srv, &e), [None], "{op:?}");
            let got = ran(&srv, &e);
            assert_eq!(got.done.len(), 1, "{:?}", got.skipped);
            assert!(!srv.home.join(name).exists());
        }
    }

    #[test]
    fn journal_undo_server_goes_by_the_item_and_not_by_links_above_it() {
        let srv = server();
        // as `current` is one on many servers
        fs::create_dir(srv.home.join("one")).unwrap();
        fs::create_dir(srv.home.join("two")).unwrap();
        let link = srv.home.join("current");
        std::os::unix::fs::symlink("one", &link).unwrap();
        fs::write(link.join("new"), "1").unwrap();
        let e = renamed(&link, "old", "new");
        assert_eq!(skips(&srv, &e), [None]);
        // it leads to another folder now, and another file there
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("two", &link).unwrap();
        fs::write(link.join("new"), "1").unwrap();
        assert_eq!(skips(&srv, &e), [Some(Why::OtherFile)]);
        assert_eq!(act(&srv, &e), Some(OTHER));
        assert!(srv.home.join("two/new").exists());
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("one", &link).unwrap();
        let got = ran(&srv, &e);
        assert_eq!(got.done, [link.join("old")], "{:?}", got.skipped);
        assert_eq!(fs::read_to_string(srv.home.join("one/old")).unwrap(), "1");
        // so with a change of permissions
        fs::write(link.join("f"), "1").unwrap();
        let e = record(
            &link,
            Op::Chmod,
            vec![mode_changed(&link, "f", 0o644, 0o600)],
        );
        assert_eq!(ran(&srv, &e).done.len(), 1);
        assert_eq!(mode(&srv.home.join("one/f")), 0o644);
    }

    /// The `stat` of Ubuntu 25.10 ends its message with the number.
    #[test]
    fn journal_undo_server_takes_the_words_of_the_rust_tools() {
        let srv = server();
        let stat = "if o=$(/usr/bin/stat \"$@\" 2>&1); then printf '%s\\n' \"$o\"; exit 0; fi\n\
             printf '%s (os error 2)\\n' \"$o\" >&2; exit 1";
        crate::testutil::server_program(&srv.home, "stat", stat);
        fs::write(srv.home.join("new"), "1").unwrap();
        let e = renamed(&srv.home, "old", "new");
        assert_eq!(skips(&srv, &e), [None]);
        assert_eq!(ran(&srv, &e).done.len(), 1);
        assert_eq!(act(&srv, &e), Some(GONE));
        assert_eq!(skips(&srv, &e), [Some(Why::Gone)]);
    }

    /// An old place that could not be looked at is not "taken".
    #[test]
    fn journal_undo_server_says_when_the_old_place_cannot_be_read() {
        let srv = server();
        let stat = "case \"$*\" in */old) echo 'stat: x: Input/output error' >&2; exit 1;; esac\n\
             exec /usr/bin/stat \"$@\"";
        crate::testutil::server_program(&srv.home, "stat", stat);
        fs::write(srv.home.join("new"), "1").unwrap();
        let e = renamed(&srv.home, "old", "new");
        let got = skips(&srv, &e);
        assert!(
            matches!(&got[0], Some(Why::Unreadable(e)) if e.contains("Input/output")),
            "{got:?}"
        );
    }

    #[test]
    fn journal_undo_server_does_not_call_what_it_cannot_enter_gone() {
        // SAFETY: no arguments, cannot fail
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root reads everything");
            return;
        }
        let srv = server();
        fs::create_dir(srv.home.join("dir")).unwrap();
        fs::write(srv.home.join("dir/new"), "1").unwrap();
        let mut e = renamed(&srv.home.join("dir"), "old", "new");
        e.src = Some(Place::new(Some("prod"), &srv.home.join("dir")));
        let set =
            |m| fs::set_permissions(srv.home.join("dir"), fs::Permissions::from_mode(m)).unwrap();
        set(0o600);
        let got = skips(&srv, &e);
        let code = act(&srv, &e);
        set(0o700);
        assert!(matches!(got[0], Some(Why::Unreadable(_))), "{got:?}");
        assert_eq!(code, Some(UNREAD));
    }

    #[test]
    fn journal_undo_server_a_mode_goes_back_only_while_it_is_the_new_one() {
        let srv = server();
        for n in ["a b", "-한's"] {
            fs::write(srv.home.join(n), "1").unwrap();
        }
        let items = vec![
            mode_changed(&srv.home, "a b", 0o644, 0o600),
            mode_changed(&srv.home, "-한's", 0o640, 0o600),
        ];
        let e = record(&srv.home, Op::Chmod, items);
        let values: Vec<_> = planned(&srv, &e)
            .rows
            .into_iter()
            .map(|r| r.value)
            .collect();
        assert_eq!(values[0].as_deref(), Some("0600 → 0644"));
        fs::set_permissions(srv.home.join("-한's"), fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(skips(&srv, &e), [None, Some(Why::Changed)]);
        let got = ran(&srv, &e);
        assert_eq!(got.done, [srv.home.join("a b")], "{:?}", got.skipped);
        assert_eq!(mode(&srv.home.join("a b")), 0o644);
        assert_eq!(mode(&srv.home.join("-한's")), 0o666);
        assert_eq!(got.gone, Vec::<PathBuf>::new());
    }

    #[test]
    fn journal_undo_server_the_script_checks_the_value_and_never_follows_a_link() {
        let srv = server();
        fs::write(srv.home.join("f"), "1").unwrap();
        let it = mode_changed(&srv.home, "f", 0o644, 0o600);
        let e = record(&srv.home, Op::Chmod, vec![it]);
        fs::set_permissions(srv.home.join("f"), fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(act(&srv, &e), Some(CHANGED));
        assert_eq!(mode(&srv.home.join("f")), 0o666);
        // a link now has the name, and the recorded inode
        std::os::unix::fs::symlink("f", srv.home.join("l")).unwrap();
        let mut it = item(&srv.home, "l");
        (it.mode_was, it.mode_now) = (Some(0o600), Some(mode(&srv.home.join("l"))));
        let e = record(&srv.home, Op::Chmod, vec![it]);
        assert_eq!(act(&srv, &e), Some(CHANGED));
        assert_eq!(skips(&srv, &e), [Some(Why::IsLink)]);
        assert_eq!(mode(&srv.home.join("f")), 0o666);
        // nor is its owner
        let m = fs::symlink_metadata(srv.home.join("l")).unwrap();
        let mut it = item(&srv.home, "l");
        (it.owner_was, it.owner_now) = (Some((m.uid(), m.gid())), Some((m.uid(), m.gid())));
        let e = record(&srv.home, Op::Chown, vec![it]);
        assert_eq!(skips(&srv, &e), [Some(Why::IsLink)]);
        assert_eq!(act(&srv, &e), Some(CHANGED));
    }

    #[test]
    fn journal_undo_server_never_gives_setuid_or_setgid_back() {
        let srv = server();
        for (name, was) in [("u", 0o4755), ("g", 0o2755)] {
            fs::write(srv.home.join(name), "1").unwrap();
            // (untouched since, which a second is too coarse to say)
            let it = mode_changed(&srv.home, name, was, 0o700);
            let e = record(&srv.home, Op::Chmod, vec![it]);
            assert_eq!(skips(&srv, &e), [Some(Why::SetIdThere)]);
            let it = &e.items[0];
            let now = e.current(it).unwrap();
            assert_eq!(act_cmd(&local_os(), e.op, it, &now, &now), None);
            assert_eq!(mode(&srv.home.join(name)), 0o700);
        }
    }

    #[test]
    fn journal_undo_server_an_owner_is_numbers_and_the_script_checks_it() {
        let srv = server();
        fs::write(srv.home.join("f"), "1").unwrap();
        let m = fs::metadata(srv.home.join("f")).unwrap();
        let me = (m.uid(), m.gid());
        let mut it = item(&srv.home, "f");
        (it.owner_was, it.owner_now) = (Some(me), Some(me));
        let e = record(&srv.home, Op::Chown, vec![it.clone()]);
        let value = format!("{0}:{1} → {0}:{1}", me.0, me.1);
        assert_eq!(planned(&srv, &e).rows[0].value, Some(value));
        assert_eq!(act(&srv, &e), Some(0));
        it.owner_now = Some((me.0, me.1 + 1));
        let e = record(&srv.home, Op::Chown, vec![it]);
        assert_eq!(skips(&srv, &e), [Some(Why::Changed)]);
        assert_eq!(act(&srv, &e), Some(CHANGED));
    }

    /// [`LocalSh`] whose connection is lost at a command holding `at`, after
    /// it ran or not; or that cancels after it.
    struct Flaky {
        inner: LocalSh,
        at: &'static str,
        lost: bool,
        watch: Arc<Watch>,
    }

    impl Cmd for Flaky {
        fn run(&self, argv: &[OsString]) -> CmdOutput {
            let cmd = crate::testutil::remote_cmd(&crate::testutil::strs(argv))
                .map(crate::testutil::unwrap_login)
                .unwrap_or_default();
            let out = self.inner.run(argv);
            if !cmd.contains(self.at) {
                return out;
            }
            match self.lost {
                true => fail(255, "Connection closed\n"),
                false => {
                    self.watch.cancel();
                    out
                }
            }
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            self.run(argv)
        }
        fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
            self.inner.spawn_stream(argv)
        }
    }

    fn flaky(srv: &Srv, at: &'static str, lost: bool, watch: &Arc<Watch>) -> Arc<RemoteSession> {
        Arc::new(RemoteSession::new(
            "prod".into(),
            SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: PathBuf::from("/tmp/hdir-1/cm-%C"),
            },
            local_os(),
            ScpMode::Sftp,
            Arc::new(Flaky {
                inner: LocalSh {
                    home: srv.home.clone(),
                },
                at,
                lost,
                watch: Arc::clone(watch),
            }),
        ))
    }

    fn two_modes(srv: &Srv) -> Entry {
        for n in ["first", "second"] {
            fs::write(srv.home.join(n), "1").unwrap();
        }
        let items = vec![
            mode_changed(&srv.home, "first", 0o644, 0o600),
            mode_changed(&srv.home, "second", 0o644, 0o600),
        ];
        record(&srv.home, Op::Chmod, items)
    }

    #[test]
    fn journal_undo_server_a_lost_connection_is_not_known_and_ends_the_run() {
        let srv = server();
        let e = two_modes(&srv);
        let watch = Arc::new(Watch::default());
        let s = flaky(&srv, "chmod -- ", true, &watch);
        let got = run(&e, &all(&e), &s, &watch);
        assert_eq!(got.done, Vec::<PathBuf>::new());
        assert_eq!(got.unknown, 1);
        assert!(got.items().is_empty());
        let why: Vec<_> = got.skipped.iter().map(|(n, w)| (n.as_str(), w)).collect();
        // (the last one goes first)
        assert_eq!(why[0].0, "second");
        assert!(why[0].1.contains("알 수 없음"), "{why:?}");
        assert_eq!(why[1].0, "first");
        assert!(why[1].1.contains("하지 않음"), "{why:?}");
        assert_eq!(mode(&srv.home.join("first")), 0o600);
        assert!(!s.is_alive());
    }

    #[test]
    fn journal_undo_server_stops_between_items_when_cancelled() {
        let srv = server();
        let e = two_modes(&srv);
        let watch = Arc::new(Watch::default());
        let s = flaky(&srv, "chmod -- ", false, &watch);
        let got = run(&e, &all(&e), &s, &watch);
        assert_eq!(got.done, [srv.home.join("second")], "{:?}", got.skipped);
        assert_eq!(got.cancelled, 1);
        assert_eq!(mode(&srv.home.join("first")), 0o600);
        // and nothing is begun once it was
        let cancelled = Watch::default();
        cancelled.cancel.store(true, Ordering::SeqCst);
        let got = run(&e, &all(&e), &srv.s, &cancelled);
        assert_eq!((got.done.len(), got.cancelled), (0, 2));
    }

    #[test]
    fn journal_undo_server_only_what_the_preview_said() {
        let srv = server();
        let e = two_modes(&srv);
        let go = HashSet::from([1]);
        let got = run(&e, &go, &srv.s, &Watch::default());
        assert_eq!(got.done, [srv.home.join("second")]);
        assert_eq!(got.host.as_deref(), Some("prod"));
        assert_eq!(mode(&srv.home.join("first")), 0o600);
    }

    #[test]
    fn journal_undo_server_a_record_without_identity_asks_nothing() {
        let mut e = Entry::new(Op::Rename);
        e.src = Some(Place::new(Some("prod"), Path::new("/x")));
        let mut it = Item::new("a", None);
        it.to = Some(crate::journal::Stored::of("b"));
        e.items.push(it);
        let plan = plan(&e, &[], &ServerDisk::default(), &Bin::NoView, None);
        assert_eq!(plan.rows[0].skip, Some(Why::NoIdentity));
    }
}
