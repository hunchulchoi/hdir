//! HDIR-585: the plan and the run of an undo on a server. The scripts are run
//! with `sh` on this computer, in temporary folders only.

use std::path::{Path, PathBuf};

use super::*;
use crate::journal::{Item, Op, Place};
use crate::journal_undo::Found;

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
        let cmd = act_cmd(&os, &Entry::new(Op::Mkdir), &item, at, at).unwrap();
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

/// A disk of paths that a test says.
#[derive(Default)]
struct Said(std::collections::HashMap<PathBuf, Found>);

impl Disk for Said {
    fn look(&self, path: &Path) -> std::io::Result<Option<Found>> {
        Ok(self.0.get(path).cloned())
    }
}

fn upload_of(here: &str, there: &str) -> Entry {
    let mut e = Entry::new(Op::Copy);
    e.src = Some(Place::new(None, Path::new(here)));
    e.dst = Some(Place::new(Some("web1"), Path::new(there)));
    let mut item = Item::new("f", None);
    (item.dev, item.ino) = (Some(1), Some(2));
    (item.size, item.mtime) = (Some(5), Some(100_000_000_000));
    e.items.push(item);
    e
}

fn a_file(id: (u64, u64), len: u64, secs: i64) -> Found {
    Found {
        id: Some(id),
        file: true,
        len,
        mtime: Some(secs * 1_000_000_000 + 5),
        ..Found::default()
    }
}

#[test]
fn journal_undo_server_the_two_sides_of_an_upload_never_mix() {
    // the same path on both sides
    let e = upload_of("/x", "/x");
    let path = e.original(&e.items[0]);
    let mut copies = Said::default();
    copies.0.insert(path.clone(), a_file((1, 2), 5, 100));
    let mut originals = Said::default();
    originals.0.insert(path.clone(), a_file((9, 9), 5, 100));
    let skip = |copies: &Said, originals: &Said| {
        let plan = plan_upload(&e, &[], copies, originals, None);
        plan.rows[0].skip.clone()
    };
    assert_eq!(skip(&copies, &originals), None);
    // what is wrong on one side is told as of that side
    assert_eq!(
        skip(&originals, &copies),
        Some(crate::journal_undo::Why::OtherFile)
    );
    originals.0.insert(path.clone(), a_file((9, 9), 6, 100));
    assert_eq!(
        skip(&copies, &originals),
        Some(crate::journal_undo::Why::NoOriginal)
    );
    copies.0.insert(path, a_file((1, 2), 6, 100));
    assert_eq!(
        skip(&copies, &originals),
        Some(crate::journal_undo::Why::Changed)
    );
}

#[test]
fn journal_undo_server_never_asks_the_server_about_a_path_of_this_computer() {
    let e = upload_of("/here", "/there");
    assert_eq!(wanted(&e), [(PathBuf::from("/there/f"), false)]);
}

#[test]
fn journal_undo_server_which_moves_and_copies_can_be_undone() {
    use crate::journal_undo::{Cannot, State, cannot, server_host, state};
    let place = |host| Some(Place::new(host, Path::new("/d")));
    let mut e = upload_of("/here", "/there");
    assert!(is_upload(&e));
    assert_eq!((cannot(&e), server_host(&e)), (None, Some("web1")));
    assert_eq!(state(&e, true), State::CanUndo);
    // a folder: looked at and said, but not what can be undone
    e.items[0].size = None;
    assert_eq!((cannot(&e), state(&e, true)), (None, State::Cannot));
    e.items[0].size = Some(5);
    e.items[0].overwritten = true;
    assert_eq!(state(&e, true), State::Cannot);
    e.items[0].overwritten = false;
    // between two servers, or within one: not a copy
    e.src = place(Some("web2"));
    assert_eq!((cannot(&e), server_host(&e)), (Some(Cannot::Server), None));
    e.src = place(Some("web1"));
    assert_eq!(cannot(&e), Some(Cannot::Server));
    // a move on one server
    e.op = Op::Move;
    e.src_id = Some((1, 3));
    assert!(!is_upload(&e));
    assert_eq!((cannot(&e), server_host(&e)), (None, Some("web1")));
    e.src = place(Some("web2"));
    assert_eq!(cannot(&e), Some(Cannot::Server));
    e.src = place(None);
    assert_eq!(cannot(&e), Some(Cannot::Server));
    // without an identity, as before
    for (op, src) in [(Op::Move, place(Some("web1"))), (Op::Copy, place(None))] {
        e.op = op;
        e.src = src;
        (e.items[0].dev, e.items[0].ino) = (None, None);
        assert_eq!(cannot(&e), Some(Cannot::Server), "{op:?}");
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
        let cmd = act_cmd(&local_os(), e, it, &now, &e.original(it)).unwrap();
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
            assert_eq!(act_cmd(&local_os(), &e, it, &now, &now), None);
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

    // ---- a move on the server (HDIR-585, part 2)

    fn id_of(p: &Path) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        let m = fs::metadata(p).unwrap();
        (m.dev(), m.ino())
    }

    fn found_at(srv: &Srv, rel: &str) -> Found {
        let at = srv.home.join(rel);
        let never = AtomicBool::new(false);
        remote_look::all_there(&srv.s, &[&at], &never)
            .unwrap()
            .remove(0)
    }

    /// `names` of `old/` are in `new/` now, moved there.
    fn moved(srv: &Srv, names: &[&str]) -> Entry {
        let (old, new) = (srv.home.join("old"), srv.home.join("new"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        let items = names.iter().map(|n| item(&new, n)).collect();
        let mut e = Entry::new(Op::Move);
        e.src_id = Some(id_of(&old));
        e.src = Some(Place::new(Some("prod"), &old));
        e.dst = Some(Place::new(Some("prod"), &new));
        e.items = items;
        e
    }

    fn put(srv: &Srv, dir: &str, name: &str, text: &str) {
        fs::create_dir_all(srv.home.join(dir)).unwrap();
        fs::write(srv.home.join(dir).join(name), text).unwrap();
    }

    #[test]
    fn journal_undo_server_moves_files_and_folders_back() {
        let srv = server();
        let names = ["a b", "it's", "줄\n바꿈", "-dash"];
        for n in names {
            put(&srv, "new", n, "1");
        }
        fs::create_dir(srv.home.join("new/폴더")).unwrap();
        put(&srv, "new/폴더", "in", "2");
        let mut all_names = names.to_vec();
        all_names.push("폴더");
        let e = moved(&srv, &all_names);
        assert_eq!(skips(&srv, &e), vec![None; 5]);
        let got = ran(&srv, &e);
        assert_eq!(got.done.len(), 5, "{:?}", got.skipped);
        assert_eq!(fs::read_dir(srv.home.join("new")).unwrap().count(), 0);
        assert_eq!(
            fs::read_to_string(srv.home.join("old/폴더/in")).unwrap(),
            "2"
        );
    }

    #[test]
    fn journal_undo_server_a_move_needs_its_old_folder_and_a_free_name() {
        let srv = server();
        put(&srv, "new", "f", "1");
        let e = moved(&srv, &["f"]);
        put(&srv, "old", "f", "theirs");
        assert_eq!(skips(&srv, &e), [Some(Why::Taken)]);
        assert_eq!(act(&srv, &e), Some(crate::remote::RENAME_EXISTS));
        assert_eq!(
            fs::read_to_string(srv.home.join("old/f")).unwrap(),
            "theirs"
        );
        fs::remove_file(srv.home.join("old/f")).unwrap();
        fs::remove_dir(srv.home.join("old")).unwrap();
        assert_eq!(skips(&srv, &e), [Some(Why::OldFolder)]);
        assert_eq!(act(&srv, &e), Some(OLD_GONE));
        assert!(!srv.home.join("old").exists(), "nothing is made");
        fs::write(srv.home.join("old"), "a file").unwrap();
        assert!(matches!(
            skips(&srv, &e)[0],
            Some(Why::OldFolder | Why::Unreadable(_))
        ));
        assert_ne!(act(&srv, &e), Some(0));
        assert_eq!(fs::read_to_string(srv.home.join("new/f")).unwrap(), "1");
    }

    /// The path of the old folder leads to another folder by now: `current`
    /// of a deployment was switched to the next release.
    #[test]
    fn journal_undo_server_does_not_move_into_another_folder_of_the_old_path() {
        let srv = server();
        put(&srv, "new", "f", "1");
        fs::create_dir(srv.home.join("v1")).unwrap();
        fs::create_dir(srv.home.join("v2")).unwrap();
        let old = srv.home.join("old");
        std::os::unix::fs::symlink("v1", &old).unwrap();
        let mut e = moved(&srv, &["f"]);
        assert_eq!(skips(&srv, &e), [None], "through the link");
        fs::remove_file(&old).unwrap();
        std::os::unix::fs::symlink("v2", &old).unwrap();
        assert_eq!(skips(&srv, &e), [Some(Why::OldFolder)]);
        assert_eq!(act(&srv, &e), Some(OLD_GONE));
        assert!(srv.home.join("new/f").exists() && !srv.home.join("v2/f").exists());
        // a record that does not know its folder is not undone at all
        e.src_id = None;
        use crate::journal_undo::{Cannot, State, cannot, state};
        assert_eq!(cannot(&e), Some(Cannot::Server));
        assert_eq!(state(&e, true), State::Cannot);
        let it = &e.items[0];
        let (now, was) = (e.current(it).unwrap(), e.original(it));
        assert_eq!(act_cmd(&local_os(), &e, it, &now, &was), None);
    }

    #[test]
    fn journal_undo_server_never_moves_to_another_file_system() {
        let srv = server();
        put(&srv, "new", "f", "1");
        let mut e = moved(&srv, &["f"]);
        // a `stat` that says another device of the old folder (no mount)
        let (dev, ino) = e.src_id.unwrap();
        e.src_id = Some((dev + 1, ino));
        let text = "out=$(/usr/bin/stat \"$@\") || exit $?\nfor a; do last=$a; done\n\
                    case $last in */.) echo \"$out\" | awk '{ $2 = $2 + 1; print }';; \
                    *) printf '%s\\n' \"$out\";; esac";
        crate::testutil::server_program(&srv.home, "stat", text);
        assert_eq!(skips(&srv, &e), [Some(Why::OtherDevice)]);
        assert_eq!(act(&srv, &e), Some(DEVICE));
        assert!(srv.home.join("new/f").exists() && !srv.home.join("old/f").exists());
    }

    #[test]
    fn journal_undo_server_a_move_that_replaced_something_stays() {
        let srv = server();
        put(&srv, "new", "f", "1");
        let mut e = moved(&srv, &["f"]);
        e.items[0].overwritten = true;
        assert_eq!(skips(&srv, &e), [Some(Why::Overwritten)]);
        e.items[0].overwritten = false;
        e.items[0].merged = true;
        assert_eq!(skips(&srv, &e), [Some(Why::Merged)]);
    }

    /// What a job that was cancelled, or is quit, had put on the server is
    /// still looked at, but not waited for long.
    #[test]
    fn journal_undo_server_a_cancelled_transfer_is_looked_at_briefly() {
        let srv = server();
        put(&srv, "new", "f", "1");
        let spec = crate::transfer::TransferSpec {
            kind: crate::job::JobKind::Move,
            src: crate::transfer::Side::Remote(srv.s.clone()),
            src_dir: srv.home.join("old"),
            names: vec!["f".into()],
            dst: crate::transfer::Side::Remote(srv.s.clone()),
            dest_dir: srv.home.join("new"),
            trash: std::sync::Arc::new(crate::trash::FakeTrash::new()),
            rsync: Default::default(),
        };
        let mut report = crate::fs_ops::OpReport::failed("cancelled");
        report.done_sources = vec![srv.home.join("old/f")];
        let left = crate::transfer::Leaving {
            folder: Some((1, 1)),
            items: [(srv.home.join("old/f"), found_at(&srv, "new/f"))].into(),
        };
        crate::transfer::note_landed(&spec, &mut report, &left, &AtomicBool::new(true));
        assert_eq!(report.tops.landed.len(), 1);
        assert_eq!(report.tops.left, left.folder);
        // a running job can be stopped at the look; a cancelled one still
        // looks, and for less than the 5 seconds a quit waits
        use crate::transfer::look_terms;
        assert_eq!(look_terms(false), (true, crate::remote_look::ONE_LIMIT));
        let (stops, limit) = look_terms(true);
        assert!(!stops && limit < std::time::Duration::from_secs(5));
    }

    // ---- uploads

    /// Each of `names` is in `here/` and, as it was sent, in `there/`.
    fn uploaded(srv: &Srv, names: &[&str]) -> Entry {
        let (here, there) = (srv.home.join("here"), srv.home.join("there"));
        fs::create_dir_all(&here).unwrap();
        fs::create_dir_all(&there).unwrap();
        let mut items = Vec::new();
        for n in names {
            if !here.join(n).exists() {
                fs::write(here.join(n), "12345").unwrap();
            }
            fs::write(there.join(n), "12345").unwrap();
            let at = fs::metadata(here.join(n)).unwrap().modified().unwrap();
            fs::File::options()
                .write(true)
                .open(there.join(n))
                .unwrap()
                .set_modified(at)
                .unwrap();
            items.push(item(&there, n));
        }
        let mut e = Entry::new(Op::Copy);
        e.src = Some(Place::new(None, &here));
        e.dst = Some(Place::new(Some("prod"), &there));
        e.items = items;
        e
    }

    fn planned_up(srv: &Srv, e: &Entry) -> Vec<Option<Why>> {
        let disk = disk(e, &srv.s, &AtomicBool::new(false)).unwrap();
        let plan = plan_upload(e, &[], &disk, &crate::journal_undo::RealDisk, None);
        plan.rows.into_iter().map(|r| r.skip).collect()
    }

    /// Give the file another time, its size as it is.
    fn touched(p: &Path) {
        let file = fs::File::options().write(true).open(p).unwrap();
        let at = file.metadata().unwrap().modified().unwrap();
        file.set_modified(at - std::time::Duration::from_secs(100))
            .unwrap();
    }

    #[test]
    fn journal_undo_server_removes_an_uploaded_file_and_only_that() {
        let srv = server();
        let names = ["a b", "it's \"q\"", "줄\n바꿈", "-rf", "$(x)"];
        let e = uploaded(&srv, &names);
        put(&srv, "there", "other", "keep");
        assert_eq!(planned_up(&srv, &e), vec![None; 5]);
        let got = ran(&srv, &e);
        assert_eq!(got.done.len(), 5, "{:?}", got.skipped);
        // the undo line names them by where they were: here
        assert!(
            got.done
                .iter()
                .all(|p| p.starts_with(srv.home.join("here")))
        );
        assert!(
            got.gone
                .iter()
                .all(|p| p.starts_with(srv.home.join("there")))
        );
        for n in names {
            assert!(!srv.home.join("there").join(n).exists(), "{n:?}");
            assert!(srv.home.join("here").join(n).exists(), "{n:?}");
        }
        assert!(srv.home.join("there/other").exists());
    }

    #[test]
    fn journal_undo_server_the_removing_script_names_one_file_of_the_server() {
        let srv = server();
        let e = uploaded(&srv, &["f"]);
        let it = &e.items[0];
        let (now, was) = (e.current(it).unwrap(), e.original(it));
        let cmd = act_cmd(&local_os(), &e, it, &now, &was).unwrap();
        let cmd = String::from_utf8(cmd).unwrap();
        assert!(
            cmd.ends_with(&format!("rm -f -- '{}'", now.display())),
            "{cmd}"
        );
        assert_eq!(cmd.matches("rm ").count(), 1, "{cmd}");
        assert!(
            !cmd.contains(" -r") && !cmd.contains(was.to_str().unwrap()),
            "{cmd}"
        );
    }

    #[test]
    fn journal_undo_server_keeps_the_copy_without_the_original_as_it_was_sent() {
        let srv = server();
        let e = uploaded(&srv, &["gone", "touched", "longer", "linked"]);
        let here = srv.home.join("here");
        fs::remove_file(here.join("gone")).unwrap();
        touched(&here.join("touched"));
        let at = fs::metadata(here.join("longer"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(here.join("longer"), "123456").unwrap();
        fs::File::options()
            .write(true)
            .open(here.join("longer"))
            .unwrap()
            .set_modified(at)
            .unwrap();
        fs::rename(here.join("linked"), here.join("real")).unwrap();
        std::os::unix::fs::symlink("real", here.join("linked")).unwrap();
        assert_eq!(planned_up(&srv, &e), vec![Some(Why::NoOriginal); 4]);
        assert_eq!(ran(&srv, &e).done, Vec::<PathBuf>::new());
        assert_eq!(fs::read_dir(srv.home.join("there")).unwrap().count(), 4);
    }

    #[test]
    fn journal_undo_server_never_removes_what_the_original_path_leads_to() {
        let srv = server();
        let e = uploaded(&srv, &["f"]);
        // `here` leads to the folder of the server by now
        fs::remove_dir_all(srv.home.join("here")).unwrap();
        std::os::unix::fs::symlink("there", srv.home.join("here")).unwrap();
        assert_eq!(planned_up(&srv, &e), [Some(Why::SameAsSource)]);
        assert_eq!(ran(&srv, &e).done, Vec::<PathBuf>::new());
        assert!(srv.home.join("there/f").exists());
    }

    #[test]
    fn journal_undo_server_keeps_a_copy_that_changed() {
        let srv = server();
        let e = uploaded(&srv, &["edited", "replaced"]);
        let there = srv.home.join("there");
        touched(&there.join("edited"));
        let at = fs::metadata(there.join("replaced"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(there.join("new"), "67890").unwrap();
        fs::File::options()
            .write(true)
            .open(there.join("new"))
            .unwrap()
            .set_modified(at)
            .unwrap();
        fs::rename(there.join("new"), there.join("replaced")).unwrap();
        assert_eq!(
            planned_up(&srv, &e),
            [Some(Why::Changed), Some(Why::OtherFile)]
        );
        for (i, code) in [(0, CHANGED), (1, OTHER)] {
            let mut one = e.clone();
            one.items = vec![e.items[i].clone()];
            assert_eq!(act(&srv, &one), Some(code));
        }
        assert_eq!(fs::read_dir(&there).unwrap().count(), 2);
    }

    #[test]
    fn journal_undo_server_removes_no_folder_and_no_link() {
        let srv = server();
        let mut e = uploaded(&srv, &[]);
        let there = srv.home.join("there");
        fs::create_dir(there.join("empty")).unwrap();
        fs::create_dir(there.join("full")).unwrap();
        fs::write(there.join("full/in"), "keep").unwrap();
        fs::write(there.join("aim"), "keep").unwrap();
        std::os::unix::fs::symlink("aim", there.join("link")).unwrap();
        e.items = ["empty", "full", "link"].map(|n| item(&there, n)).to_vec();
        assert_eq!(
            planned_up(&srv, &e),
            [
                Some(Why::ServerFolder),
                Some(Why::ServerFolder),
                Some(Why::IsLink)
            ]
        );
        assert_eq!(ran(&srv, &e).done, Vec::<PathBuf>::new());
        // also the script itself, told that they are files
        for it in &e.items {
            let mut one = e.clone();
            one.items = vec![it.clone()];
            (one.items[0].size, one.items[0].mtime) = (Some(0), it.mtime);
            assert_eq!(act(&srv, &one), Some(OTHER), "{:?}", it.name);
        }
        assert!(there.join("full/in").exists() && there.join("aim").exists());
        assert!(there.join("empty").exists());
        assert!(fs::symlink_metadata(there.join("link")).is_ok());
    }

    #[test]
    fn journal_undo_server_keeps_what_replaced_merged_or_broke_off() {
        let srv = server();
        let mut e = uploaded(&srv, &["a", "b", "c"]);
        e.items[0].overwritten = true;
        e.items[1].merged = true;
        e.items[2].result = crate::journal::PARTIAL.to_string();
        assert_eq!(
            planned_up(&srv, &e),
            [
                Some(Why::Overwritten),
                Some(Why::Merged),
                Some(Why::Partial)
            ]
        );
        assert_eq!(ran(&srv, &e).done, Vec::<PathBuf>::new());
        assert_eq!(fs::read_dir(srv.home.join("there")).unwrap().count(), 3);
    }

    #[test]
    fn journal_undo_server_looks_at_the_original_right_before_each_removal() {
        let srv = server();
        let e = uploaded(&srv, &["first", "second"]);
        let watch = Arc::new(Watch::default());
        let s = flaky(
            &srv,
            "rm -f -- ",
            Then::Write(srv.home.join("here/second")),
            &watch,
        );
        let got = run(&e, &all(&e), &s, &watch);
        assert_eq!(got.done, [srv.home.join("here/first")], "{:?}", got.skipped);
        assert!(
            got.skipped[0].1.contains(&Why::NoOriginal.text()),
            "{:?}",
            got.skipped
        );
        assert!(srv.home.join("there/second").exists());
    }

    #[test]
    fn journal_undo_server_removing_can_be_cancelled_and_may_not_be_known() {
        let srv = server();
        let e = uploaded(&srv, &["first", "second"]);
        let watch = Arc::new(Watch::default());
        let s = flaky(&srv, "rm -f -- ", Then::Cancel, &watch);
        let got = run(&e, &all(&e), &s, &watch);
        assert_eq!((got.done.len(), got.cancelled), (1, 1), "{:?}", got.skipped);
        assert!(srv.home.join("there/second").exists());

        let srv = server();
        let e = uploaded(&srv, &["first", "second"]);
        let watch = Arc::new(Watch::default());
        let s = flaky(&srv, "rm -f -- ", Then::Lose, &watch);
        let got = run(&e, &all(&e), &s, &watch);
        assert_eq!((got.done.len(), got.unknown), (0, 1), "{:?}", got.skipped);
        assert!(srv.home.join("there/second").exists());
    }

    /// What [`Flaky`] does after the command it waits for ran.
    enum Then {
        Lose,
        Cancel,
        Write(PathBuf),
    }

    /// [`LocalSh`] that does [`Then`] at a command holding `at`.
    struct Flaky {
        inner: LocalSh,
        at: &'static str,
        then: Then,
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
            match &self.then {
                Then::Lose => return fail(255, "Connection closed\n"),
                Then::Cancel => self.watch.cancel(),
                Then::Write(p) => fs::write(p, "spoiled").unwrap(),
            }
            out
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            self.run(argv)
        }
        fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
            self.inner.spawn_stream(argv)
        }
    }

    fn flaky(srv: &Srv, at: &'static str, then: Then, watch: &Arc<Watch>) -> Arc<RemoteSession> {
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
                then,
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
        let s = flaky(&srv, "chmod -- ", Then::Lose, &watch);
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
        let s = flaky(&srv, "chmod -- ", Then::Cancel, &watch);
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
