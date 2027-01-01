//! HDIR-585: `u` in the journal for what was done on a server. The server is
//! `sh` on this computer, in a temporary folder of its own.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::*;
use crate::session::RemoteSession;
use crate::testutil::{LocalSh, local_os, local_session, ok};
use crate::vfs::Location;

struct Server {
    _tmp: TempDir,
    dir: PathBuf,
    session: Arc<RemoteSession>,
}

fn server() -> Server {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let session = local_session(&dir);
    Server {
        _tmp: tmp,
        dir,
        session,
    }
}

/// Show `dir` of the server `session` in panel `i`.
fn connect(e: &mut Env, i: usize, session: &Arc<RemoteSession>, dir: &Path) {
    let to = Location::Remote(Arc::clone(session));
    e.app.panels[i].set_location(to, dir.to_path_buf());
    e.app.reload_both();
    settle(&mut e.app);
}

fn on_a_server() -> (Env, Server) {
    let mut e = env();
    use_fake_time(&mut e.app);
    let srv = server();
    fs::write(srv.dir.join("a b.txt"), "12345").unwrap();
    connect(&mut e, 0, &srv.session, &srv.dir);
    (e, srv)
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().mode() & 0o7777
}

fn set_mode(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

fn wait_perm(e: &mut Env) {
    let start = Instant::now();
    while e.app.perm.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "perm");
        e.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut e.app);
}

fn chmod(e: &mut Env, name: &str, text: &str) {
    cursor_to(&mut e.app, name);
    e.app.panel_action(Action::Chmod);
    for _ in 0..40 {
        press(&mut e.app, KeyCode::Delete);
        press(&mut e.app, KeyCode::Backspace);
    }
    type_str(&mut e.app, text);
    press(&mut e.app, KeyCode::Enter);
    wait_perm(e);
}

fn status(e: &Env) -> String {
    e.app.status.clone().unwrap_or_default()
}

#[test]
fn journal_undo_server_a_rename_is_recorded_with_its_identity_and_undone() {
    for new in ["새 이름's \"q\".txt", "-dash"] {
        let (mut e, srv) = on_a_server();
        let m = fs::metadata(srv.dir.join("a b.txt")).unwrap();
        rename_to(&mut e, "a b.txt", new);
        let got = one(&mut e);
        let item = &got.items[0];
        assert_eq!((item.dev, item.ino), (Some(m.dev()), Some(m.ino())));
        assert_eq!(item.size, Some(5));
        assert_eq!(item.mtime, Some(m.mtime() * 1_000_000_000));
        let shown = ask(&mut e);
        assert!(shown.contains("1개 중 1개 되돌릴 수 있음"), "{shown}");
        assert!(shown.contains("· prod"), "{shown}");
        run(&mut e);
        assert_eq!(status(&e), "되돌림: 1개");
        assert_eq!(read(srv.dir.join("a b.txt")), "12345");
        assert!(!srv.dir.join(new).exists());
        assert_eq!(back_of(&mut e), [Back::Yes]);
        assert!(e.app.undo.is_empty(), "Ctrl+Z has it no more");
        // the panel shows the server as it is now
        cursor_to(&mut e.app, "a b.txt");
        ask(&mut e);
        assert!(e.app.dialog.is_none());
        assert!(status(&e).contains("이미 되돌린"), "{}", status(&e));
    }
}

#[test]
fn journal_undo_server_a_new_folder_and_file_are_removed_for_good_after_a_red_question() {
    for (name, folder) in [("새 폴더", true), ("new's file", false)] {
        let (mut e, srv) = on_a_server();
        match folder {
            true => new_folder(&mut e, name),
            false => new_file(&mut e, name),
        }
        let got = one(&mut e);
        assert!(got.items[0].ino.is_some(), "{got:?}");
        let shown = ask(&mut e);
        assert!(shown.contains("서버에서 지움"), "{shown}");
        assert!(!shown.contains("휴지통으로"), "{shown}");
        assert!(shown.contains(name), "{shown}");
        // the default is Cancel
        later(1000);
        e.app.palette_guard_until = None;
        press(&mut e.app, KeyCode::Enter);
        assert!(e.app.dialog.is_none());
        assert!(srv.dir.join(name).exists());
        ask(&mut e);
        run(&mut e);
        assert!(!srv.dir.join(name).exists(), "{}", status(&e));
        assert_eq!(back_of(&mut e), [Back::Yes]);
    }
}

#[test]
fn journal_undo_server_ctrl_z_writes_its_line() {
    for what in 0..3 {
        let (mut e, srv) = on_a_server();
        match what {
            0 => rename_to(&mut e, "a b.txt", "새"),
            1 => new_folder(&mut e, "d"),
            _ => new_file(&mut e, "f"),
        }
        ctrl_undo(&mut e);
        assert_eq!(back_of(&mut e), [Back::Yes], "{what} {}", status(&e));
        assert!(srv.dir.join("a b.txt").exists());
        ask(&mut e);
        assert!(status(&e).contains("이미 되돌린"), "{}", status(&e));
    }
}

#[test]
fn journal_undo_server_needs_a_panel_on_that_server() {
    let (mut e, srv) = on_a_server();
    rename_to(&mut e, "a b.txt", "b");
    // no panel on a server
    e.app.panels[0].set_location(Location::Local, e.src.path().to_path_buf());
    e.app.reload_both();
    settle(&mut e.app);
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert_eq!(status(&e), "prod에 접속한 패널이 있어야 되돌릴 수 있음");
    // a panel on another server
    let other = Arc::new(RemoteSession::new(
        "web2".into(),
        srv.session.target.clone(),
        local_os(),
        crate::remote::ScpMode::Sftp,
        Arc::new(LocalSh {
            home: srv.dir.clone(),
        }),
    ));
    connect(&mut e, 0, &other, &srv.dir);
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert!(status(&e).contains("접속한 패널"), "{}", status(&e));
    // one whose connection was lost
    srv.session.set_alive(false);
    e.app.panels[0].location = Location::Remote(Arc::clone(&srv.session));
    ask(&mut e);
    assert!(status(&e).contains("접속한 패널"), "{}", status(&e));
    assert!(srv.dir.join("b").exists());
    // and the other panel will do
    srv.session.set_alive(true);
    e.app.panels[0].set_location(Location::Local, e.src.path().to_path_buf());
    connect(&mut e, 1, &srv.session, &srv.dir);
    ask(&mut e);
    run(&mut e);
    assert!(srv.dir.join("a b.txt").exists(), "{}", status(&e));
}

#[test]
fn journal_undo_server_the_connection_is_asked_for_again_at_the_answer() {
    let (mut e, srv) = on_a_server();
    rename_to(&mut e, "a b.txt", "b");
    ask(&mut e);
    srv.session.set_alive(false);
    run(&mut e);
    assert!(status(&e).contains("접속한 패널"), "{}", status(&e));
    assert!(srv.dir.join("b").exists());
    assert_eq!(e.app.undo.len(), 1, "Ctrl+Z still has it");
}

#[test]
fn journal_undo_server_sftp_and_old_records_have_no_identity() {
    let (mut e, srv) = on_a_server();
    let fs_ = crate::sftp_fake::FakeFs::new("/home/u", &[]);
    let sftp = crate::testutil::sftp_session(crate::testutil::FakeCmd::new(|_| ok("")), &fs_);
    // (as `prod` would be recorded there)
    let draft = crate::journal::Draft {
        entry: {
            let mut entry = Entry::new(Op::Rename);
            entry.src = Some(crate::journal::Place::new(Some(&sftp.name), &srv.dir));
            let mut item = crate::journal::Item::new("old", None);
            item.to = Some(crate::journal::Stored::of("a b.txt"));
            entry.items.push(item);
            entry
        },
        look: Vec::new(),
    };
    e.app.journal_record(draft);
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 0개"), "{shown}");
    assert!(shown.contains("식별값이 없어"), "{shown}");
    // one with an identity, and only an SFTP panel of that server
    press(&mut e.app, KeyCode::Esc);
    let mut entry = Entry::new(Op::NewFile);
    entry.dst = Some(crate::journal::Place::new(Some(&sftp.name), &srv.dir));
    let mut item = crate::journal::Item::new("x", None);
    (item.dev, item.ino, item.mtime) = (Some(1), Some(2), Some(0));
    entry.items.push(item);
    e.app.journal_record(crate::journal::Draft {
        entry,
        look: Vec::new(),
    });
    assert!(e.app.flush_journal(LONG));
    e.app.panels[0].location = Location::Remote(sftp);
    e.app.journal_win = None;
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert!(status(&e).contains("접속한 패널"), "{}", status(&e));
}

#[test]
fn journal_undo_server_a_mode_is_recorded_and_put_back() {
    let (mut e, srv) = on_a_server();
    let file = srv.dir.join("a b.txt");
    set_mode(&file, 0o644);
    chmod(&mut e, "a b.txt", "600");
    let got = one(&mut e);
    assert_eq!(
        (got.items[0].mode_was, got.items[0].mode_now),
        (Some(0o644), Some(0o600))
    );
    assert!(got.items[0].ino.is_some());
    let shown = ask(&mut e);
    assert!(shown.contains("- a b.txt: 0600 → 0644"), "{shown}");
    run(&mut e);
    assert_eq!(mode(&file), 0o644, "{}", status(&e));
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

#[test]
fn journal_undo_server_the_execute_toggle_is_undone() {
    let (mut e, srv) = on_a_server();
    let file = srv.dir.join("a b.txt");
    set_mode(&file, 0o644);
    cursor_to(&mut e.app, "a b.txt");
    e.app.panel_action(Action::ToggleExec);
    wait_perm(&mut e);
    assert_eq!(mode(&file), 0o755);
    ask(&mut e);
    run(&mut e);
    assert_eq!(mode(&file), 0o644, "{}", status(&e));
}

#[test]
fn journal_undo_server_a_chown_records_the_numbers() {
    let mut groups = vec![0 as libc::gid_t; 256];
    // SAFETY: the buffer holds as many as it is said to
    let n = unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) };
    groups.truncate(n.max(0) as usize);
    let (mut e, srv) = on_a_server();
    let file = srv.dir.join("a b.txt");
    let m = fs::metadata(&file).unwrap();
    let was = (m.uid(), m.gid());
    let Some(other) = groups.into_iter().find(|&g| g != was.1) else {
        eprintln!("skipped: the test user is in one group only");
        return;
    };
    cursor_to(&mut e.app, "a b.txt");
    e.app.panel_action(Action::Chown);
    for _ in 0..40 {
        press(&mut e.app, KeyCode::Delete);
        press(&mut e.app, KeyCode::Backspace);
    }
    type_str(&mut e.app, &format!(":{other}"));
    press(&mut e.app, KeyCode::Enter);
    wait_perm(&mut e);
    let got = one(&mut e);
    assert_eq!(got.items[0].owner_was, Some(was), "{got:?}");
    assert_eq!(got.items[0].owner_now, Some((was.0, other)));
    let shown = ask(&mut e);
    let value = format!("{0}:{other} → {0}:{1}", was.0, was.1);
    assert!(shown.contains(&value), "{shown}");
    run(&mut e);
    assert_eq!(fs::metadata(&file).unwrap().gid(), was.1, "{}", status(&e));
}

/// Nothing came back: that is not "partly".
#[test]
fn journal_undo_server_says_that_nothing_was_undone() {
    let (mut e, srv) = on_a_server();
    new_folder(&mut e, "d");
    ask(&mut e);
    assert!(e.app.dialog.is_some(), "{}", status(&e));
    std::fs::write(srv.dir.join("d/theirs"), "1").unwrap();
    run(&mut e);
    let said = status(&e);
    assert!(said.starts_with("되돌리지 못함 (0/1): d: "), "{said}");
    assert!(srv.dir.join("d/theirs").exists());
}

#[test]
fn journal_undo_server_a_recursive_change_cannot_be_undone() {
    let (mut e, srv) = on_a_server();
    fs::create_dir(srv.dir.join("d")).unwrap();
    set_mode(&srv.dir.join("d"), 0o755);
    e.app.reload_both();
    settle(&mut e.app);
    chmod(&mut e, "d", "700 -R");
    let got = one(&mut e);
    assert!(got.items[0].recursive, "{got:?}");
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert!(
        status(&e).contains("하위 항목의 이전 값을 모름"),
        "{}",
        status(&e)
    );
}

/// A `stat` of the server that notes each look of hdir in `looked`, and
/// then does as `then` says.
fn watched_stat(srv: &Server, then: &str) {
    let text = format!(
        "case \"$*\" in *'%u %g'*) echo >> \"$HOME/looked\"; {then};; esac\nexec /usr/bin/stat \"$@\""
    );
    crate::testutil::server_program(&srv.dir, "stat", &text);
}

#[test]
fn journal_undo_server_looks_only_while_the_journal_is_on() {
    for on in [true, false] {
        let (mut e, srv) = on_a_server();
        watched_stat(&srv, ":");
        e.app.settings.journal = on;
        rename_to(&mut e, "a b.txt", "b");
        new_folder(&mut e, "d");
        set_mode(&srv.dir.join("b"), 0o644);
        chmod(&mut e, "b", "600");
        assert_eq!(mode(&srv.dir.join("b")), 0o600);
        assert_eq!(srv.dir.join("looked").exists(), on);
        assert_eq!(recorded(&mut e).len(), if on { 3 } else { 0 });
    }
}

#[test]
fn journal_undo_server_a_look_that_fails_leaves_the_record_as_before() {
    let (mut e, srv) = on_a_server();
    watched_stat(&srv, "echo broken >&2; exit 1");
    set_mode(&srv.dir.join("a b.txt"), 0o644);
    chmod(&mut e, "a b.txt", "600");
    rename_to(&mut e, "a b.txt", "b");
    assert!(srv.dir.join("b").exists(), "{}", status(&e));
    assert_eq!(mode(&srv.dir.join("b")), 0o600);
    let got = recorded(&mut e);
    assert_eq!(got.len(), 2, "{got:#?}");
    for entry in got {
        let item = &entry.items[0];
        assert!(item.ok() && item.ino.is_none() && item.mode_was.is_none());
        assert_eq!(
            crate::journal_undo::state(&entry, true),
            crate::journal_undo::State::Cannot
        );
    }
}

// ---- uploads and moves on the server (HDIR-585, part 2)

/// The server in the right panel, the files of this computer in the left.
fn beside_a_server() -> (Env, Server) {
    let mut e = env();
    use_fake_time(&mut e.app);
    let srv = server();
    connect(&mut e, 1, &srv.session, &srv.dir);
    (e, srv)
}

/// F5 or F6 of `names`, and the end of the job.
fn send(e: &mut Env, key: KeyCode, names: &[&str]) {
    select(&mut e.app, names);
    press(&mut e.app, key);
    press(&mut e.app, KeyCode::Enter);
    wait_idle(&mut e.app);
    settle(&mut e.app);
}

#[test]
fn journal_undo_server_an_upload_is_removed_for_good_after_a_red_question() {
    let (mut e, srv) = beside_a_server();
    send(&mut e, KeyCode::F(5), &["a b.txt", "한's.txt"]);
    let got = one(&mut e);
    for item in &got.items {
        let name = item.name.os();
        let m = fs::metadata(srv.dir.join(&name)).unwrap();
        assert_eq!(
            (item.dev, item.ino),
            (Some(m.dev()), Some(m.ino())),
            "{got:?}"
        );
        assert_eq!(item.size, Some(m.len()));
        assert_eq!(item.mtime, Some(m.mtime() * 1_000_000_000));
        let here = fs::metadata(e.src.path().join(&name)).unwrap();
        assert_eq!(m.mtime(), here.mtime(), "tar keeps the time");
    }
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 2개"), "{shown}");
    assert!(
        shown.contains("서버에서 영구히 지움 (휴지통 없음): 2개"),
        "{shown}"
    );
    assert!(
        shown.contains("- a b.txt") && shown.contains("- 한's.txt"),
        "{shown}"
    );
    assert!(shown.contains("· prod"), "{shown}");
    // the default is Cancel
    later(1000);
    e.app.palette_guard_until = None;
    press(&mut e.app, KeyCode::Enter);
    assert!(e.app.dialog.is_none());
    assert!(srv.dir.join("a b.txt").exists());
    ask(&mut e);
    run(&mut e);
    assert_eq!(status(&e), "되돌림: 2개");
    assert!(!srv.dir.join("a b.txt").exists() && !srv.dir.join("한's.txt").exists());
    assert_eq!(read(e.src.path().join("a b.txt")), "12345");
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

#[test]
fn journal_undo_server_an_uploaded_folder_and_a_replaced_file_stay() {
    let (mut e, srv) = beside_a_server();
    send(&mut e, KeyCode::F(5), &["폴더"]);
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 0개"), "{shown}");
    assert!(shown.contains("폴더는 지우지 않음"), "{shown}");
    assert!(srv.dir.join("폴더/inner.txt").exists());
    press(&mut e.app, KeyCode::Esc);
    e.app.journal_win = None;
    fs::write(srv.dir.join("a b.txt"), "old").unwrap();
    connect(&mut e, 1, &srv.session, &srv.dir);
    cursor_to(&mut e.app, "a b.txt");
    press(&mut e.app, KeyCode::F(5));
    press(&mut e.app, KeyCode::Enter);
    wait_dialog(&mut e.app);
    press(&mut e.app, KeyCode::Char('o'));
    wait_idle(&mut e.app);
    settle(&mut e.app);
    assert_eq!(read(srv.dir.join("a b.txt")), "12345");
    assert!(recorded(&mut e)[0].items[0].overwritten);
    let shown = ask(&mut e);
    assert!(shown.contains("1개 중 0개"), "{shown}");
    assert!(shown.contains("덮어쓴 파일은 되돌릴 수 없음"), "{shown}");
    assert!(srv.dir.join("a b.txt").exists());
}

#[test]
fn journal_undo_server_an_upload_that_is_not_as_sent_has_no_identity() {
    let (mut e, srv) = beside_a_server();
    // (as if somebody wrote to it before hdir looked)
    let text = "case \"$*\" in *'%u %g'*) /usr/bin/stat \"$@\" | awk '{ $5 = $5 + 7; print }'; \
                exit;; esac\nexec /usr/bin/stat \"$@\"";
    crate::testutil::server_program(&srv.dir, "stat", text);
    send(&mut e, KeyCode::F(5), &["a b.txt"]);
    assert!(srv.dir.join("a b.txt").exists());
    let got = one(&mut e);
    assert_eq!(
        (got.items[0].ino, got.items[0].size),
        (None, None),
        "{got:?}"
    );
    ask(&mut e);
    assert!(e.app.dialog.is_none());
    assert!(status(&e).contains("되돌릴 수 없음"), "{}", status(&e));
}

#[test]
fn journal_undo_server_uploads_are_not_looked_at_with_the_journal_off() {
    for on in [true, false] {
        let (mut e, srv) = beside_a_server();
        watched_stat(&srv, ":");
        e.app.settings.journal = on;
        send(&mut e, KeyCode::F(5), &["a b.txt"]);
        assert!(srv.dir.join("a b.txt").exists());
        assert_eq!(srv.dir.join("looked").exists(), on);
    }
}

#[test]
fn journal_undo_server_a_move_on_the_server_goes_back() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let srv = server();
    let (old, new) = (srv.dir.join("old"), srv.dir.join("new"));
    fs::create_dir_all(old.join("폴더")).unwrap();
    fs::create_dir(&new).unwrap();
    fs::write(old.join("a b.txt"), "12345").unwrap();
    connect(&mut e, 0, &srv.session, &old);
    connect(&mut e, 1, &srv.session, &new);
    send(&mut e, KeyCode::F(6), &["a b.txt", "폴더"]);
    assert!(new.join("a b.txt").exists() && new.join("폴더").exists());
    let got = one(&mut e);
    assert_eq!(got.op, Op::Move);
    for item in &got.items {
        let m = fs::metadata(new.join(item.name.os())).unwrap();
        assert_eq!(
            (item.dev, item.ino),
            (Some(m.dev()), Some(m.ino())),
            "{got:?}"
        );
    }
    let shown = ask(&mut e);
    assert!(shown.contains("2개 중 2개"), "{shown}");
    assert!(shown.contains("옮길 것: 2개"), "{shown}");
    run(&mut e);
    assert_eq!(status(&e), "되돌림: 2개");
    assert!(old.join("a b.txt").exists() && old.join("폴더").exists());
    assert_eq!(fs::read_dir(&new).unwrap().count(), 0);
    assert_eq!(back_of(&mut e), [Back::Yes]);
}

/// The two panels were connected one after the other: still one server, so
/// F6 is a rename there, and nothing goes through this computer.
#[test]
fn journal_undo_server_two_connections_to_one_server_move_by_a_rename() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let srv = server();
    let (old, new) = (srv.dir.join("old"), srv.dir.join("new"));
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    fs::write(old.join("a b.txt"), "12345").unwrap();
    let was = fs::metadata(old.join("a b.txt")).unwrap().ino();
    connect(&mut e, 0, &srv.session, &old);
    connect(&mut e, 1, &local_session(&srv.dir), &new);
    send(&mut e, KeyCode::F(6), &["a b.txt"]);
    assert_eq!(fs::metadata(new.join("a b.txt")).unwrap().ino(), was);
    let got = one(&mut e);
    assert_eq!(got.items[0].ino, Some(was), "{got:?}");
    let folder = fs::metadata(&old).unwrap();
    assert_eq!(got.src_id, Some((folder.dev(), folder.ino())));
    ask(&mut e);
    run(&mut e);
    assert_eq!(fs::metadata(old.join("a b.txt")).unwrap().ino(), was);
}

/// Another program put its own file in the place of the moved one before
/// the job looked.
#[test]
fn journal_undo_server_a_file_put_in_the_place_of_the_moved_one_is_not_it() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let srv = server();
    let (old, new) = (srv.dir.join("old"), srv.dir.join("new"));
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    for name in ["a", "b"] {
        fs::write(old.join(name), "12345").unwrap();
    }
    // (right before the look at what landed)
    let text = format!(
        "case \"$*\" in *'%u %g'*/new/a) echo theirs > '{0}/t'; mv '{0}/t' '{0}/new/a';; esac\n\
         exec /usr/bin/stat \"$@\"",
        srv.dir.display()
    );
    crate::testutil::server_program(&srv.dir, "stat", &text);
    connect(&mut e, 0, &srv.session, &old);
    connect(&mut e, 1, &srv.session, &new);
    send(&mut e, KeyCode::F(6), &["a", "b"]);
    assert_eq!(read(new.join("a")), "theirs\n");
    let got = one(&mut e);
    let known: Vec<bool> = got.items.iter().map(|i| i.ino.is_some()).collect();
    assert_eq!(known, [false, true], "{got:?}");
}

/// The same after a delete: the new file may get the inode that was freed.
#[test]
fn journal_undo_server_another_file_with_the_inode_of_the_moved_one_is_not_it() {
    let mut e = env();
    use_fake_time(&mut e.app);
    let srv = server();
    let (old, new) = (srv.dir.join("old"), srv.dir.join("new"));
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    for name in ["a", "b"] {
        fs::write(old.join(name), "12345").unwrap();
    }
    // (written over in place: the inode stays)
    let text = format!(
        "case \"$*\" in *'%u %g'*/new/a) echo 'other text' > '{}/new/a';; esac\n\
         exec /usr/bin/stat \"$@\"",
        srv.dir.display()
    );
    crate::testutil::server_program(&srv.dir, "stat", &text);
    connect(&mut e, 0, &srv.session, &old);
    connect(&mut e, 1, &srv.session, &new);
    send(&mut e, KeyCode::F(6), &["a", "b"]);
    assert_eq!(read(new.join("a")), "other text\n");
    let got = one(&mut e);
    let known: Vec<bool> = got.items.iter().map(|i| i.ino.is_some()).collect();
    assert_eq!(known, [false, true], "{got:?}");
}
