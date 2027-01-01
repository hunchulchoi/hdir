use super::*;
use crate::keymap::Keymap;

const ALT: KeyModifiers = KeyModifiers::ALT;

/// The usual folder (adir/inner.txt, bdir, f.txt) with real sizes.
fn env() -> (TempDir, App, Fake) {
    let (t, mut app, f) = fixture_trash();
    fs::write(t.path().join("adir/inner.txt"), vec![b'x'; 300_000]).unwrap();
    fs::write(t.path().join("it's 한글.bin"), vec![b'x'; 50_000]).unwrap();
    fs::create_dir(t.path().join("bdir")).unwrap();
    app.panels[0].reload();
    (t, app, f)
}

fn open(app: &mut App) {
    press_mods(app, KeyCode::Char('b'), ALT);
}

/// The count was started. It may be over in the very tick that started
/// it, so `running` alone does not tell.
fn du_started(app: &App) -> bool {
    let pane = app.du.as_ref().expect("opened");
    pane.running() || !pane.rows().is_empty()
}

fn settle_du(app: &mut App) {
    let start = Instant::now();
    while app.du.as_ref().is_some_and(DuPane::running) {
        assert!(start.elapsed() < Duration::from_secs(20), "du timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

fn cols(app: &mut App, w: u16, h: u16, from: u16, to: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = from;
            while x < to {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn selected(app: &App) -> String {
    app.du
        .as_ref()
        .and_then(|d| d.selected())
        .map(|r| r.name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn select(app: &mut App, name: &str) {
    press(app, KeyCode::Home);
    while selected(app) != name {
        press(app, KeyCode::Down);
        assert!(
            app.du.is_some() && !selected(app).is_empty(),
            "{name} not found"
        );
    }
}

#[test]
fn deleting_a_skipped_row_asks_by_name_and_claims_no_size() {
    let (t, mut app, _f) = env();
    fs::create_dir(t.path().join("OneDrive")).unwrap();
    let (tx, rx) = crate::du::channel();
    let root = app.panels[0].cwd.clone();
    let pane = DuPane::with_scan(root, crate::du::Scan::detached(rx));
    tx.send(crate::du::Msg::Listed(vec![crate::du::Row {
        name: "OneDrive".into(),
        kind: crate::du::Kind::Dir,
        size: 0,
        errors: 0,
        done: true,
        other_dev: false,
        dup: false,
        skip: Some(crate::cloud::Skip::Cloud),
        cloud: 0,
        away: 0,
    }]))
    .unwrap();
    app.du = Some(pane);
    app.tick();
    press(&mut app, KeyCode::Char('!'));
    let Some((Dialog::Confirm { message, .. }, PendingAction::Trash { paths })) = &app.dialog
    else {
        panic!("no trash question");
    };
    assert_eq!(paths.len(), 1);
    let text = format!("{message:?}");
    assert!(text.contains("OneDrive"), "{text}");
    // the folder has a random name, which may have any letters in it
    let folder = t.path().file_name().unwrap().to_str().unwrap();
    let text = text.replace(folder, "");
    for size in ["0B", " 0 ", "bytes", "바이트"] {
        assert!(!text.contains(size), "{text}");
    }
}

#[test]
fn hung_property_counts_make_the_pane_wait_until_they_end() {
    let (_t, mut app, _f) = env();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    app.props.counter = Arc::new(move |_, _, _| {
        let _ = held.lock().unwrap().recv();
        Ok(())
    });
    // only just closed: not stuck yet
    app.props.stuck_after = Duration::from_secs(3600);
    cursor_to(&mut app, "bdir");
    for _ in 0..crate::du_view::MAX_LIVE {
        press_mods(&mut app, KeyCode::Char('i'), ALT);
        press(&mut app, KeyCode::Esc);
    }
    assert_eq!(app.props.counting_workers(), crate::du_view::MAX_LIVE);
    open(&mut app);
    for _ in 0..5 {
        assert!(!du_started(&app), "it did not wait");
        app.tick();
    }
    drop(release);
    let start = Instant::now();
    while !du_started(&app) {
        assert!(start.elapsed() < Duration::from_secs(20), "still waiting");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle_du(&mut app);
}

#[test]
fn the_pane_waits_while_the_count_threads_are_all_taken() {
    let (_t, mut app, _f) = env();
    let held: Vec<_> = (0..crate::du_view::MAX_LIVE)
        .map(|_| Arc::new(()))
        .collect();
    for token in &held {
        app.props.count_threads.add(Arc::downgrade(token));
    }
    open(&mut app);
    for _ in 0..5 {
        assert!(!du_started(&app), "it did not wait");
        app.tick();
    }
    drop(held);
    app.tick();
    assert!(du_started(&app));
    settle_du(&mut app);
}

#[test]
fn alt_b_opens_the_window_over_the_panels_and_it_has_the_keys() {
    let (_t, mut app, _f) = env();
    cols(&mut app, 100, 20, 0, 100);
    open(&mut app);
    assert_eq!(app.du.as_ref().unwrap().root, app.panels[0].cwd);
    assert!(!app.tool_full(), "a modal");
    settle_du(&mut app);
    let all = cols(&mut app, 100, 20, 0, 100);
    assert!(
        all.contains(crate::i18n::t("디스크 사용량", "Disk usage")),
        "{all}"
    );
    assert!(
        all.contains("adir/") && all.contains("it's 한글.bin"),
        "{all}"
    );
    // the biggest folder is first, with its share (the cursor kept
    // the name it had when the rows came: go to the top first)
    press(&mut app, KeyCode::Home);
    assert_eq!(selected(&app), "adir");
    assert!(all.contains('%') && all.contains('█'), "{all}");
    // the keys go to the window: Down moves in it, not in the panel
    let before = app.panels[0].cursor;
    press(&mut app, KeyCode::Down);
    assert_eq!(app.panels[0].cursor, before);
    assert_ne!(selected(&app), "adir");
}

#[test]
fn esc_q_and_the_key_close_it() {
    for close in [KeyCode::Esc, KeyCode::Char('q')] {
        let (_t, mut app, _f) = env();
        open(&mut app);
        press(&mut app, close);
        assert!(app.du.is_none() && app.running, "{close:?}");
    }
    let (_t, mut app, _f) = env();
    open(&mut app);
    open(&mut app);
    assert!(app.du.is_none(), "the key again closes it");
}

#[test]
fn the_pane_and_the_follow_pane_are_never_open_together() {
    let (_t, mut app, _f) = env();
    cursor_to(&mut app, "f.txt");
    press_mods(&mut app, KeyCode::Char('v'), ALT);
    assert!(app.follow.is_some() && app.du.is_none());
    open(&mut app);
    assert!(
        app.du.is_some() && app.follow.is_none(),
        "the pane replaced it"
    );
    cursor_to(&mut app, "f.txt");
    app.panel_action(Action::FollowLog);
    assert!(app.follow.is_some() && app.du.is_none(), "and back");
}

#[test]
fn enter_goes_into_a_folder_backspace_up_and_jump_moves_the_panel() {
    let (t, mut app, _f) = env();
    open(&mut app);
    settle_du(&mut app);
    let root = app.panels[0].cwd.clone();
    // the cursor kept the name it had when the rows came: top first
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.du.as_ref().unwrap().root, root.join("adir"));
    settle_du(&mut app);
    assert_eq!(selected(&app), "inner.txt");
    press(&mut app, KeyCode::Backspace);
    settle_du(&mut app);
    assert_eq!(app.du.as_ref().unwrap().root, root);
    assert_eq!(selected(&app), "adir");
    press(&mut app, KeyCode::Enter);
    settle_du(&mut app);
    // Enter on a file: the active panel shows it
    press(&mut app, KeyCode::Enter);
    settle_du(&mut app);
    for _ in 0..50 {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.panels[0].cwd, root.join("adir"));
    assert_eq!(name_at(&app, 0), "inner.txt");
    // beside it, with the keys
    assert!(app.du.is_some() && !app.du_takes_keys());
    drop(t);
}

#[test]
fn f8_asks_to_trash_the_selected_item_and_the_row_goes_after_the_delete() {
    let (_t, mut app, fake) = env();
    open(&mut app);
    settle_du(&mut app);
    let root = app.panels[0].cwd.clone();
    select(&mut app, "it's 한글.bin");
    press(&mut app, KeyCode::F(8));
    assert!(
        matches!(&app.dialog, Some((_, PendingAction::Trash { paths })) if *paths == [root.join("it's 한글.bin")])
    );
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(
        *fake.trashed.lock().unwrap(),
        vec![root.join("it's 한글.bin")]
    );
    settle_du(&mut app);
    let names: Vec<String> = app
        .du
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .map(|r| r.name.to_string_lossy().into_owned())
        .collect();
    assert!(!names.contains(&"it's 한글.bin".to_string()), "{names:?}");
    assert!(names.contains(&"adir".to_string()));
    assert!(app.du.is_some(), "the pane stays");
}

fn has_row(app: &App, name: &str) -> bool {
    app.du
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .any(|r| r.name == name)
}

#[test]
fn an_undo_counts_the_folder_again() {
    let (_t, mut app, _f) = env();
    open(&mut app);
    settle_du(&mut app);
    select(&mut app, "it's 한글.bin");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    settle_du(&mut app);
    assert!(!has_row(&app, "it's 한글.bin"));
    app.panel_action(Action::Undo);
    wait_idle(&mut app);
    settle_du(&mut app);
    assert!(
        has_row(&app, "it's 한글.bin"),
        "the file is back in the list"
    );
}

#[test]
fn a_restore_from_the_trash_counts_the_folder_again() {
    let (t, mut app, _f) = env();
    open(&mut app);
    settle_du(&mut app);
    // what a restore does to the disk: bytes come back
    fs::write(t.path().join("restored.bin"), vec![b'x'; 10_000]).unwrap();
    let (tx, rx) = mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::TrashRestore { panel: 0 },
    });
    tx.send(BgResult::TrashRestore(
        crate::trash::RestoreResult::default(),
        Vec::new(),
        0,
        Ok(Vec::new()),
    ))
    .unwrap();
    app.tick();
    settle_du(&mut app);
    assert!(has_row(&app, "restored.bin"));
}

#[test]
fn a_finished_archive_counts_the_folder_again() {
    let (t, mut app, _f) = env();
    open(&mut app);
    settle_du(&mut app);
    fs::write(t.path().join("made.zip"), vec![b'x'; 10_000]).unwrap();
    let (tx, rx) = mpsc::channel();
    app.pack = Some(PackJob {
        row: BesideRow::default(),
        cancel: Arc::new(AtomicBool::new(false)),
        rx,
        dest: t.path().join("made.zip"),
    });
    tx.send(Ok(Some(crate::archive_io::PackReport {
        bytes: 10_000,
        entries: 1,
        skipped: 0,
        changed: Default::default(),
        unsure: None,
    })))
    .unwrap();
    app.tick();
    settle_du(&mut app);
    assert!(has_row(&app, "made.zip"));
}

#[test]
fn a_narrow_window_shows_it_full_and_f_toggles_full_screen() {
    let (_t, mut app, _f) = env();
    cols(&mut app, 100, 20, 0, 100);
    open(&mut app);
    settle_du(&mut app);
    press(&mut app, KeyCode::Char('f'));
    assert!(app.tool_full());
    let all = cols(&mut app, 100, 20, 0, 100);
    assert!(!all.contains("UpDir"), "the panels are covered: {all}");
    assert!(all.contains("adir/"), "{all}");
    press(&mut app, KeyCode::Char('f'));
    assert!(!app.tool_full());
    cols(&mut app, 60, 20, 0, 60);
    assert!(app.tool_full(), "narrow");
}

#[test]
fn the_title_names_the_folder() {
    let (_t, mut app, _f) = env();
    open(&mut app);
    settle_du(&mut app);
    let name = app.panels[0].cwd.file_name().unwrap().to_str().unwrap();
    let name = name.to_string();
    let all = cols(&mut app, 100, 20, 0, 100);
    let title = all.lines().nth(1).unwrap();
    assert!(title.contains(&name), "{all}");
}

/// A remote panel on a fake server: `/srv/it's`, with a folder, a
/// file and a name that is not plain.
fn on_server(
    app: &mut App,
) -> (
    Arc<crate::testutil::FakeStreamCmd>,
    Arc<RemoteSession>,
    crate::testutil::FakeChild,
) {
    let cmd = crate::testutil::FakeStreamCmd::new();
    *cmd.run_out.lock().unwrap() = [
        "d\t4096\t1.0\t755\t\tsub dir\0",
        "f\t10\t1.0\t644\t\t한글 it's.txt\0",
        "f\t10\t1.0\t644\t\t-rf\0",
    ]
    .concat()
    .into_bytes();
    let child = cmd.child();
    let sess = cmd.session();
    app.panels[0].location = Location::Remote(Arc::clone(&sess));
    app.panels[0].cwd = PathBuf::from("/srv/it's");
    (cmd, sess, child)
}

fn wait_rows(app: &mut App) {
    let start = Instant::now();
    while app.du.as_ref().is_some_and(|d| d.rows().is_empty()) {
        assert!(start.elapsed() < Duration::from_secs(30), "no rows");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn alt_b_on_a_remote_panel_shows_the_servers_rows_then_their_sizes() {
    let (_t, mut app, _f) = env();
    let (cmd, _s, child) = on_server(&mut app);
    open(&mut app);
    assert!(app.du.as_ref().unwrap().session().is_some());
    wait_rows(&mut app);
    app.du.as_mut().unwrap().full = true;
    let right = cols(&mut app, 160, 20, 0, 160);
    assert!(right.contains("prod:/srv/it's"), "{right}");
    assert!(
        right.contains("sub dir/") && right.contains("한글 it's.txt"),
        "{right}"
    );
    assert!(right.contains('~'), "not counted yet: {right}");
    child.stdout(b"hdir-du:0\n");
    child.stdout("300\t/srv/it's/sub dir\0".as_bytes());
    child.stdout("12\t/srv/it's/한글 it's.txt\x0012\t/srv/it's/-rf\x00324\t/srv/it's\0".as_bytes());
    child.end(Some(0));
    settle_du(&mut app);
    press(&mut app, KeyCode::Home);
    assert_eq!(selected(&app), "sub dir", "the biggest first");
    let right = cols(&mut app, 100, 20, 0, 100);
    assert!(!right.contains('~'), "{right}");
    assert_eq!(
        cmd.remote_cmds()[0].as_bytes(),
        crate::du_remote::du_cmd(b"/srv/it's")
    );
    // closing the pane stops the du on the server
    let again = cmd.child();
    press(&mut app, KeyCode::Char('q'));
    assert!(app.du.is_none());
    drop(again);
}

#[test]
fn closing_a_remote_pane_kills_the_child() {
    let (_t, mut app, _f) = env();
    let (_cmd, _s, child) = on_server(&mut app);
    open(&mut app);
    wait_rows(&mut app);
    child.stdout(b"hdir-du:0\n");
    std::thread::sleep(Duration::from_millis(50));
    open(&mut app);
    assert!(app.du.is_none());
    child.wait_killed();
}

#[test]
fn jump_in_a_remote_pane_moves_the_remote_panel_not_a_local_one() {
    let (_t, mut app, _f) = env();
    let (_cmd, _s, _child) = on_server(&mut app);
    open(&mut app);
    wait_rows(&mut app);
    select(&mut app, "sub dir");
    press(&mut app, KeyCode::Char('o'));
    let req = app.panels[0].loading.clone().expect("the panel is loading");
    assert_eq!(req.dir, PathBuf::from("/srv/it's"));
    assert_eq!(req.focus, Some(OsString::from("sub dir")));
    assert!(app.panels[0].location.is_remote(), "still the server");
    assert!(app.du.is_some(), "open until the panel has moved");
}

#[test]
fn jump_does_nothing_when_the_panel_is_on_the_same_host_as_another_user() {
    let (_t, mut app, _f) = env();
    let (cmd, _s, _child) = on_server(&mut app);
    open(&mut app);
    wait_rows(&mut app);
    select(&mut app, "sub dir");
    // same host and port, another login: another server for a file
    app.panels[0].location = Location::Remote(cmd.session_at("other@example.com"));
    let cwd = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(app.panels[0].cwd, cwd);
    assert!(app.panels[0].loading.is_none());
    assert!(app.status.is_some());
    assert!(app.du.is_some(), "a refused move keeps the window");
}

#[test]
fn jump_does_nothing_when_the_panel_is_no_longer_on_that_server() {
    let (_t, mut app, _f) = env();
    let (_cmd, _s, _child) = on_server(&mut app);
    open(&mut app);
    wait_rows(&mut app);
    select(&mut app, "sub dir");
    app.panels[0].location = Location::Local;
    let cwd = app.panels[0].cwd.clone();
    press(&mut app, KeyCode::Char('o'));
    assert_eq!(app.panels[0].cwd, cwd);
    assert!(app.panels[0].loading.is_none());
    assert!(app.status.is_some());
    assert!(app.du.is_some(), "a refused move keeps the window");
}

#[test]
fn a_remote_delete_belongs_to_the_panel_on_that_server_not_the_active_one() {
    let (_t, mut app, _f) = env();
    let (_cmd, sess, _child) = on_server(&mut app);
    let server = (0..2)
        .find(|&i| {
            app.panels[i]
                .location
                .session()
                .is_some_and(|s| Arc::ptr_eq(s, &sess))
        })
        .expect("a panel on the server");
    // the keys went to the other (local) panel meanwhile
    app.active = 1 - server;
    app.ask_remote_delete(
        Arc::clone(&sess),
        PathBuf::from("/srv"),
        vec![OsString::from("a.log")],
    );
    match &app.dialog {
        Some((_, PendingAction::RemoteDelete { panel, .. })) => assert_eq!(*panel, server),
        other => panic!("a remote delete question: {:?}", other.is_some()),
    }
}

#[test]
fn f8_in_a_remote_pane_asks_the_permanent_delete_question_and_recounts_after() {
    let (_t, mut app, _f) = env();
    let (cmd, sess, _child) = on_server(&mut app);
    open(&mut app);
    wait_rows(&mut app);
    select(&mut app, "-rf");
    press(&mut app, KeyCode::F(8));
    // a bare Enter must not run `rm` on the server
    assert!(
        matches!(
            &app.dialog,
            Some((
                Dialog::Choice {
                    danger: true,
                    selected: 1,
                    ..
                },
                _
            ))
        ),
        "the two-button question with Cancel chosen"
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.task.is_none(), "cancelled");
    // Left, a quiet moment, Enter deletes
    thread_local! {
        static BASE: Instant = Instant::now();
        static MS: std::cell::Cell<u64> = const { std::cell::Cell::new(36_000_000) };
    }
    fn mono() -> Instant {
        BASE.with(|b| *b) + Duration::from_millis(MS.with(|m| m.get()))
    }
    app.mono = mono;
    app.mono_epoch = BASE.with(|b| *b);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Left);
    match &app.dialog {
        Some((
            _,
            PendingAction::RemoteDelete {
                session,
                cwd,
                names,
                ..
            },
        )) => {
            assert!(Arc::ptr_eq(session, &sess));
            assert_eq!(cwd, &PathBuf::from("/srv/it's"));
            assert_eq!(names, &[OsString::from("-rf")]);
        }
        other => panic!("a remote delete question: {:?}", other.is_some()),
    }
    let before = cmd.argvs.lock().unwrap().len();
    let (delete, next) = (cmd.child(), cmd.child());
    delete.end(Some(0));
    MS.with(|m| m.set(m.get() + 1000));
    press(&mut app, KeyCode::Enter);
    // (Esc closes the window: it is not the key that stops the delete here)
    let said = app.status.as_deref();
    assert_eq!(said, Some("영구 삭제 중… (취소: 창을 닫고 Esc)"));
    wait_idle(&mut app);
    let delete = cmd.remote_cmds().remove(before);
    assert!(delete.contains("rm -rf -- '-rf'"), "{delete}");
    // the pane counts again: its listing, then a new du
    let start = Instant::now();
    while cmd.argvs.lock().unwrap().len() <= before + 1 {
        assert!(start.elapsed() < Duration::from_secs(30), "no new du");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.du.is_some(), "the pane stays");
    drop(next);
}

#[test]
fn in_the_trash_view_it_says_it_cannot_and_opens_nothing() {
    let (_t, mut app, _f) = env();
    app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
    app.panel_action(Action::DiskUsage);
    assert!(app.du.is_none() && app.status.is_some());
}

#[test]
fn the_key_is_in_the_help_and_the_command_palette_and_can_be_remapped() {
    let (_t, mut app) = configured(
        "[keys.bind]\ndisk_usage = [\"Ctrl+G\"]\n",
        Some("truecolor"),
    );
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert!(app.du.is_some());
    let km = Keymap::preset("mdir").unwrap();
    assert_eq!(
        km.keys_for(Context::Panel, Action::DiskUsage)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["Alt+B"]
    );
    assert_eq!(
        crate::palette::offer(Action::DiskUsage),
        crate::palette::Offer::Yes
    );
    assert!(crate::palette::ORDER.contains(&Action::DiskUsage));
}

/// HDIR-459: the question about deleting for good comes here too.
#[test]
fn a_row_of_the_panels_folder_with_no_trash_is_asked_about() {
    let (t, mut app, fake) = env();
    let cwd = app.panels[0].cwd.clone();
    fake.fail_paths.lock().unwrap().insert(
        cwd.join("it's 한글.bin"),
        crate::recycle::no_trash_on_network(),
    );
    open(&mut app);
    settle_du(&mut app);
    select(&mut app, "it's 한글.bin");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    app.tick();
    let Some((_, PendingAction::DeletePermanent { targets, .. })) = &app.dialog else {
        panic!("no question: {:?}", app.dialog);
    };
    assert_eq!(targets.len(), 1);
    assert!(t.path().join("it's 한글.bin").exists());
}
