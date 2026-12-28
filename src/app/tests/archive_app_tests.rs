//! HDIR-152: browsing archives

use super::*;
use std::io::Write;

const READ_ONLY: &str = "압축 파일 안에서는 읽기만 가능";

pub(super) fn make_zip(path: &Path) {
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    w.start_file("readme.txt", o).unwrap();
    w.write_all("hello 안녕".as_bytes()).unwrap();
    w.start_file("docs/guide.md", o).unwrap();
    w.write_all(b"# guide").unwrap();
    w.start_file("docs/sub dir/it's.txt", o).unwrap();
    w.write_all(b"quote").unwrap();
    w.start_file("docs/.dot", o).unwrap();
    w.write_all(b"hidden").unwrap();
    w.add_directory("docs/empty/", o).unwrap();
    w.finish().unwrap();
}

/// Left: a folder with `a.zip`; right: an empty folder.
fn env() -> (TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("plain.txt"), "p").unwrap();
    make_zip(&src.join("a.zip"));
    let app = App::new(src, dst);
    (tmp, app)
}

fn open_zip(app: &mut App) {
    cursor_to(app, "a.zip");
    press(app, KeyCode::Enter);
    settle(app);
}

fn names(app: &App) -> Vec<String> {
    app.active_panel()
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

fn enter_folder(app: &mut App, name: &str) {
    cursor_to(app, name);
    press(app, KeyCode::Enter);
    settle(app);
}

#[test]
fn tilde_leaves_the_archive_for_the_home_folder() {
    let (_t, mut app) = env();
    let home = app.panels[1].cwd.clone();
    app.home_dir = Some(home.clone());
    open_zip(&mut app);
    press(&mut app, KeyCode::Char('~'));
    settle(&mut app);
    assert!(!app.panels[0].location.is_archive());
    assert_eq!(app.panels[0].cwd, home);
}

#[test]
fn a_typed_path_leaves_the_archive_for_the_local_folder() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    let dst = app.panels[1].cwd.clone();
    open_zip(&mut app);
    assert!(app.panels[0].location.is_archive());
    // relative to the folder that holds the archive, the cursor on the file
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    type_str(&mut app, "plain.txt");
    press(&mut app, KeyCode::Enter);
    while app.task.is_some() {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut app);
    assert!(!app.panels[0].location.is_archive());
    assert_eq!(app.panels[0].cwd, src);
    assert_eq!(app.active_panel().current().unwrap().name, "plain.txt");
    open_zip(&mut app);
    press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    type_str(&mut app, &dst.to_string_lossy());
    press(&mut app, KeyCode::Enter);
    while app.task.is_some() {
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut app);
    assert!(!app.panels[0].location.is_archive());
    assert_eq!(app.panels[0].cwd, dst);
}

#[test]
fn an_archive_panel_is_not_counted_as_a_visit() {
    let (_t, mut app) = env();
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    open_zip(&mut app);
    assert!(app.panels[0].location.is_archive());
    app.visit_watch = [None, None];
    app.visits = crate::frecency::Frecency::default();
    app.tick();
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_100);
    app.tick();
    app.finish_visits();
    let archived = app.panels[0].cwd.clone();
    assert!(
        !app.visits.entries().iter().any(|e| e.path == archived),
        "{:?}",
        app.visits.entries()
    );
}

#[test]
fn leaving_from_an_archive_panel_does_not_count_its_pending_stay() {
    let (_t, mut app) = env();
    app.clock = || std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    open_zip(&mut app);
    assert!(app.panels[0].location.is_archive());
    app.visits = crate::frecency::Frecency::default();
    let archived = app.panels[0].cwd.clone();
    // a stay that would be counted if the panel were a local folder
    app.visit_watch = [
        Some(VisitWatch {
            path: archived.clone(),
            since: 1_700_000_000,
            counted: false,
        }),
        None,
    ];
    app.finish_visits();
    assert!(
        !app.visits.entries().iter().any(|e| e.path == archived),
        "{:?}",
        app.visits.entries()
    );
}

#[test]
fn enter_opens_the_archive_and_the_title_shows_the_inner_path() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    open_zip(&mut app);
    assert!(app.panels[0].location.is_archive());
    assert_eq!(app.panels[0].cwd, src.join("a.zip"));
    assert_eq!(names(&app), vec!["..", "docs", "readme.txt"]);
    enter_folder(&mut app, "docs");
    assert_eq!(app.panels[0].cwd, src.join("a.zip").join("docs"));
    assert_eq!(names(&app), vec!["..", "empty", "sub dir", "guide.md"]);
    let rows = draw_app(&mut app, 100, 12);
    let want = format!("a.zip{}docs", std::path::MAIN_SEPARATOR);
    assert!(rows.iter().any(|r| r.contains(&want)), "{rows:?}");
    // the other panel is untouched
    assert!(!app.panels[1].location.is_archive());
}

#[test]
fn dotted_names_follow_the_hidden_toggle() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    enter_folder(&mut app, "docs");
    assert!(!names(&app).contains(&".dot".to_string()));
    app.panel_action(Action::ToggleHidden);
    settle(&mut app);
    assert!(names(&app).contains(&".dot".to_string()));
    assert!(app.panels[0].location.is_archive());
}

#[test]
fn leaving_lands_on_the_archive_file() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    open_zip(&mut app);
    enter_folder(&mut app, "docs");
    enter_folder(&mut app, "sub dir");
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "sub dir", "back on the folder it left");
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert_eq!(name_at(&app, 0), "docs");
    assert!(app.panels[0].location.is_archive());
    assert_eq!(app.panels[0].cwd, src.join("a.zip"), "the root");
    // `..` on the top row leaves the archive
    cursor_to(&mut app, "..");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert_eq!(app.panels[0].cwd, src);
    assert_eq!(name_at(&app, 0), "a.zip");
}

#[test]
fn backspace_at_the_top_leaves_too() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    open_zip(&mut app);
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert_eq!(app.panels[0].cwd, src);
    assert_eq!(name_at(&app, 0), "a.zip");
}

#[test]
fn tar_gz_opens_too() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    let f = fs::File::create(src.join("b.tar.gz")).unwrap();
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(
        f,
        flate2::Compression::default(),
    ));
    let mut h = tar::Header::new_gnu();
    h.set_size(2);
    h.set_mode(0o644);
    h.set_cksum();
    b.append_data(&mut h, "x/y z.txt", &b"hi"[..]).unwrap();
    b.into_inner().unwrap().finish().unwrap();
    app.panels[0].reload();
    cursor_to(&mut app, "b.tar.gz");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert!(app.panels[0].location.is_archive());
    enter_folder(&mut app, "x");
    assert_eq!(names(&app), vec!["..", "y z.txt"]);
}

#[test]
fn a_broken_archive_stays_a_file_with_an_error() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    fs::write(src.join("bad.zip"), "nope").unwrap();
    app.panels[0].reload();
    cursor_to(&mut app, "bad.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert_eq!(app.panels[0].cwd, src);
    assert!(app.status.is_some());
}

#[test]
fn a_rule_for_the_extension_beats_browsing() {
    let (_t, mut app) = env();
    app.settings.assoc = crate::assoc::AssocTable::from_rules(vec![AssocRule {
        ext: Some(vec!["zip".into()]),
        glob: None,
        cmd: "true {}".into(),
        wait: false,
        background: false,
        name: None,
    }])
    .0;
    cursor_to(&mut app, "a.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert!(app.has_pending_run(), "the rule ran, not the browser");
}

#[test]
fn f3_and_enter_view_an_entry_from_a_temp_copy() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    open_view(&mut app, "readme.txt");
    settle_view(&mut app);
    let v = app.viewer.as_ref().unwrap();
    assert_eq!(v.path.file_name().unwrap(), "readme.txt");
    assert_eq!(text_of(v), "hello 안녕");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
    // the archive is still what the panel shows
    assert!(app.panels[0].location.is_archive());
    cursor_to(&mut app, "readme.txt");
    press(&mut app, KeyCode::Enter);
    settle_view(&mut app);
    assert_eq!(text_of(app.viewer.as_ref().unwrap()), "hello 안녕");
}

#[test]
fn viewing_an_encrypted_entry_says_it_is_not_supported() {
    let (t, mut app) = env();
    let p = app.panels[0].cwd.join("a.zip");
    let mut b = fs::read(&p).unwrap();
    for i in 0..b.len().saturating_sub(10) {
        if b[i..i + 4] == [0x50, 0x4b, 0x03, 0x04] {
            b[i + 6] |= 1;
        } else if b[i..i + 4] == [0x50, 0x4b, 0x01, 0x02] {
            b[i + 8] |= 1;
        }
    }
    fs::write(&p, b).unwrap();
    let _ = t;
    open_zip(&mut app);
    open_view(&mut app, "readme.txt");
    settle_view(&mut app);
    let c = format!("{:?}", app.viewer.as_ref().unwrap().content);
    assert!(c.contains("암호화된 항목은 지원하지 않음"), "{c}");
}

fn pick(app: &mut App, names: &[&str]) {
    for n in names {
        cursor_to(app, n);
        press(app, KeyCode::Char(' '));
    }
}

#[test]
fn f5_extracts_files_and_folders_to_the_other_panel() {
    let (_t, mut app) = env();
    let dst = app.panels[1].cwd.clone();
    open_zip(&mut app);
    pick(&mut app, &["docs", "readme.txt"]);
    press(&mut app, KeyCode::F(5));
    match &app.dialog.as_ref().unwrap().0 {
        Dialog::Input { value, .. } => assert_eq!(Path::new(value), dst),
        d => panic!("{d:?}"),
    }
    press(&mut app, KeyCode::Enter);
    // the entries leave the selection at confirmation, not at the end
    assert!(app.panels[0].selected.is_empty(), "cleared when confirmed");
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(dst.join("readme.txt")).unwrap(),
        "hello 안녕"
    );
    assert_eq!(
        fs::read_to_string(dst.join("docs/sub dir/it's.txt")).unwrap(),
        "quote"
    );
    assert!(dst.join("docs/empty").is_dir());
    assert!(
        app.status
            .as_deref()
            .unwrap()
            .starts_with("압축 풀기 완료: 2개 → "),
        "{:?}",
        app.status
    );
    assert!(
        app.panels[0].selected.is_empty(),
        "done ones are unselected"
    );
    assert!(app.panels[0].location.is_archive());
    settle(&mut app);
    assert!(app.panels[1].entries.iter().any(|e| e.name == "readme.txt"));
}

#[test]
fn f5_extracts_from_a_folder_inside_and_to_a_typed_path() {
    let (t, mut app) = env();
    open_zip(&mut app);
    enter_folder(&mut app, "docs");
    cursor_to(&mut app, "sub dir");
    press(&mut app, KeyCode::F(5));
    let other = t.path().join("typed 한글");
    fs::create_dir(&other).unwrap();
    let initial = match &app.dialog.as_ref().unwrap().0 {
        Dialog::Input { value, .. } => value.chars().count(),
        d => panic!("{d:?}"),
    };
    for _ in 0..initial {
        press(&mut app, KeyCode::Backspace);
    }
    for c in other.to_string_lossy().chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    let got = fs::read_to_string(other.join("sub dir/it's.txt"));
    assert_eq!(got.ok().as_deref(), Some("quote"), "{:?}", app.status);
}

#[test]
fn an_existing_file_asks_before_it_is_replaced() {
    let (_t, mut app) = env();
    let dst = app.panels[1].cwd.clone();
    fs::write(dst.join("readme.txt"), "OLD").unwrap();
    open_zip(&mut app);
    cursor_to(&mut app, "readme.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
    press(&mut app, KeyCode::Char('s'));
    wait_job(&mut app);
    assert_eq!(fs::read_to_string(dst.join("readme.txt")).unwrap(), "OLD");
    // and the same again, replacing it this time
    cursor_to(&mut app, "readme.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Char('o'));
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(dst.join("readme.txt")).unwrap(),
        "hello 안녕"
    );
}

#[test]
fn everything_that_changes_files_is_refused() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    cursor_to(&mut app, "readme.txt");
    let before = names(&app);
    for key in [KeyCode::F(6), KeyCode::F(7), KeyCode::F(8), KeyCode::F(4)] {
        app.status = None;
        press(&mut app, key);
        assert_eq!(app.status.as_deref(), Some(READ_ONLY), "{key:?}");
        assert!(app.dialog.is_none(), "{key:?}");
    }
    for key in [KeyCode::F(8), KeyCode::Delete] {
        app.status = None;
        press_mods(&mut app, key, KeyModifiers::SHIFT);
        assert_eq!(app.status.as_deref(), Some(READ_ONLY), "Shift+{key:?}");
        assert!(app.dialog.is_none() && app.job.is_none(), "Shift+{key:?}");
    }
    for action in [
        Action::Move,
        Action::Mkdir,
        Action::Rename,
        Action::Delete,
        Action::DeletePermanent,
        Action::Edit,
        Action::MultiRename,
        Action::CompareDirs,
        Action::CompareFiles,
        Action::FindFiles,
        Action::Undo,
        Action::TrashView,
    ] {
        app.status = None;
        app.panel_action(action);
        assert_eq!(app.status.as_deref(), Some(READ_ONLY), "{action:?}");
        assert!(app.dialog.is_none() && app.rename.is_none(), "{action:?}");
        assert!(app.search.is_none() && app.compare.is_none() && app.dircmp.is_none());
    }
    assert_eq!(names(&app), before);
    assert!(app.job.is_none() && app.task.is_none());
}

#[test]
fn what_needs_a_real_folder_says_it_is_not_supported() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    for action in [Action::CommandLine, Action::OpenWith, Action::Tree] {
        app.status = None;
        app.panel_action(action);
        assert_eq!(
            app.status.as_deref(),
            Some("압축 파일 안에서는 지원하지 않음"),
            "{action:?}"
        );
        assert!(app.cmdline.is_none() && app.menu.is_none() && app.tree.is_none());
    }
}

#[test]
fn nothing_can_be_copied_or_moved_into_an_archive() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    press(&mut app, KeyCode::Tab);
    // the other (right) panel has no files, so give it one
    let dst = app.panels[1].cwd.clone();
    fs::write(dst.join("x.txt"), "x").unwrap();
    app.panels[1].reload();
    press(&mut app, KeyCode::Tab);
    // now the archive is on the right: swap the roles
    app.panels.swap(0, 1);
    app.active = 0;
    assert!(!app.panels[0].location.is_archive());
    assert!(app.panels[1].location.is_archive());
    cursor_to(&mut app, "x.txt");
    for key in [KeyCode::F(5), KeyCode::F(6)] {
        app.status = None;
        press(&mut app, key);
        assert_eq!(app.status.as_deref(), Some(READ_ONLY), "{key:?}");
        assert!(app.dialog.is_none());
    }
    assert!(fs::read_to_string(dst.join("x.txt")).is_ok());
}

#[test]
fn an_archive_in_a_remote_panel_keeps_the_old_way_with_a_note() {
    let (_t, mut app) = env();
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].location = Location::Remote(sess);
    app.panels[0].cwd = PathBuf::from("/srv");
    app.activate_file(PathBuf::from("/srv/a.zip"));
    // the old flow goes on (a text probe), the note stays on screen
    let start = Instant::now();
    while app.probe.is_some() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "probe timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
    assert!(app.panels[0].location.is_remote());
    assert!(app.panels[0].loading.is_none(), "no archive load");
    let s = app.status.clone().unwrap();
    assert!(s.contains("원격") && s.contains("로컬"), "{s}");
}

#[test]
fn a_big_extraction_asks_first() {
    let (_t, mut app) = env();
    app.archive_ask_bytes = 5;
    let dst = app.panels[1].cwd.clone();
    open_zip(&mut app);
    cursor_to(&mut app, "readme.txt"); // 12 bytes
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app); // the worker planned it and asks
    // the answer to a question that may come long after the
    // confirmation defaults to "Cancel"
    assert!(
        matches!(app.dialog, Some((Dialog::Choice { selected: 0, .. }, _))),
        "{:?}",
        app.dialog
    );
    press(&mut app, KeyCode::Char('c'));
    wait_job(&mut app);
    assert!(app.dialog.is_none());
    assert!(!dst.join("readme.txt").exists());
    // again: a bare Enter says no
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!dst.join("readme.txt").exists());
    // again, and agree
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(
        fs::read_to_string(dst.join("readme.txt")).unwrap(),
        "hello 안녕"
    );
    // a small one just runs
    app.archive_ask_bytes = 1000;
    fs::remove_file(dst.join("readme.txt")).unwrap();
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(dst.join("readme.txt").exists());
}

#[test]
fn a_finished_job_takes_its_big_question_away() {
    let (_t, mut app) = env();
    app.archive_ask_bytes = 5;
    open_zip(&mut app);
    cursor_to(&mut app, "readme.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_dialog(&mut app);
    assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
    app.job.as_ref().unwrap().handle.cancel();
    wait_job(&mut app);
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
}

#[test]
fn the_viewer_of_an_archive_entry_cannot_edit_it() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    open_view(&mut app, "readme.txt");
    settle_view(&mut app);
    app.status = None;
    press(&mut app, KeyCode::F(4));
    assert_eq!(app.status.as_deref(), Some(READ_ONLY));
    assert!(app.pending_edit.is_none());
    assert!(app.viewer.is_some());
}

#[test]
fn going_in_and_out_of_an_archive_leaves_cd_dash_alone() {
    let (_t, mut app) = env();
    app.prev_dirs[0] = Some(PathBuf::from("/before"));
    open_zip(&mut app);
    enter_folder(&mut app, "docs");
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert_eq!(app.prev_dirs[0].as_deref(), Some(Path::new("/before")));
}

#[test]
fn the_location_menus_local_leaves_an_archive() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    open_zip(&mut app);
    app.active = 1;
    app.switch_local(0);
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert_eq!(app.panels[0].cwd, src);
    assert_eq!(app.panels[0].current().unwrap().name, "a.zip");
}

#[test]
fn cd_dash_never_goes_back_into_an_archive_path() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    open_zip(&mut app);
    enter_folder(&mut app, "docs");
    let a = app.panels[0].cwd.clone();
    app.go_to_place(app.panels[1].cwd.clone());
    settle(&mut app);
    assert_ne!(app.prev_dirs[0].as_deref(), Some(a.as_path()));
    assert_eq!(app.prev_dirs[0].as_deref(), Some(src.as_path()));
}

#[test]
fn the_shell_follows_the_folder_that_holds_the_archive() {
    let (_t, mut app) = env();
    let src = app.panels[0].cwd.clone();
    open_zip(&mut app);
    enter_folder(&mut app, "docs");
    app.quit(Leaving::Cd);
    assert_eq!(app.exit_cwd(), Some(src.as_path()));
}

#[test]
fn the_block_table() {
    use Action::*;
    let b = archive_block;
    assert_eq!(b(Copy, false, false), None);
    assert_eq!(b(Move, false, false), None);
    assert_eq!(b(Copy, true, false), None, "copy out is the point");
    assert_eq!(b(Move, true, false), Some(ArchiveBlock::ReadOnly));
    assert_eq!(b(Copy, false, true), Some(ArchiveBlock::ReadOnly));
    assert_eq!(b(Copy, true, true), Some(ArchiveBlock::ReadOnly));
    assert_eq!(b(Move, false, true), Some(ArchiveBlock::ReadOnly));
    assert_eq!(b(CompareDirs, false, true), Some(ArchiveBlock::Unsupported));
    assert_eq!(b(CommandLine, true, false), Some(ArchiveBlock::Unsupported));
    for ok in [
        View,
        Enter,
        Parent,
        Sort,
        Filter,
        ToggleSelect,
        SwitchPanel,
        FocusLeft,
        FocusRight,
        Quit,
    ] {
        assert_eq!(b(ok, true, false), None, "{ok:?}");
    }
}

#[test]
fn copying_out_to_a_remote_panel_is_refused() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[1].location = Location::Remote(sess);
    app.panels[1].cwd = PathBuf::from("/srv");
    cursor_to(&mut app, "readme.txt");
    press(&mut app, KeyCode::F(5));
    assert!(app.dialog.is_none());
    assert!(
        app.status.as_deref().unwrap().contains("원격"),
        "{:?}",
        app.status
    );
}

#[test]
fn leaving_an_archive_by_a_typed_path_reads_the_disk() {
    let (_t, mut app) = env();
    let dst = app.panels[1].cwd.clone();
    open_zip(&mut app);
    app.go_to_place(dst.clone());
    settle(&mut app);
    assert_eq!(app.panels[0].location, Location::Local);
    assert_eq!(app.panels[0].cwd, dst);
}

#[test]
fn the_panel_draws_the_archive_listing() {
    let (_t, mut app) = env();
    open_zip(&mut app);
    let rows = draw_app(&mut app, 100, 12).join("\n");
    assert!(rows.contains("docs"), "{rows}");
    assert!(rows.contains("readme"), "{rows}");
    assert!(rows.contains("12B"), "{rows}");
}

#[test]
fn quick_view_extracts_only_what_the_preview_shows() {
    let (_t, mut app) = env();
    let big = app.panels[0].cwd.join("big.zip");
    {
        let mut w = zip::ZipWriter::new(fs::File::create(&big).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("big.txt", o).unwrap();
        w.write_all(&vec![b'x'; 300_000]).unwrap();
        w.finish().unwrap();
    }
    app.active_panel_mut().reload();
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sizes);
    app.preview_runner = Arc::new(move |p: &Path| {
        log.lock().unwrap().push(fs::metadata(p).unwrap().len());
        Preview::Empty
    });
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "big.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "big.txt");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    let limit = preview::Limits::PREVIEW.max_bytes as u64;
    assert_eq!(*sizes.lock().unwrap(), vec![limit + 4]);
}

/// A zip next to `a.zip` with one entry; the panel is reloaded.
fn add_zip(app: &mut App, zip_name: &str, entry: &str, body: &[u8]) {
    let path = app.panels[0].cwd.join(zip_name);
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    w.start_file(entry, o).unwrap();
    w.write_all(body).unwrap();
    w.finish().unwrap();
    app.active_panel_mut().reload();
}

#[test]
fn a_big_binary_entry_shows_its_real_size_not_the_cut_copy() {
    let (_t, mut app) = env();
    app.preview_debounce = Duration::ZERO;
    let mut body = vec![0u8; 200_000];
    body[0] = 0x7f;
    add_zip(&mut app, "bin.zip", "data.bin", &body);
    cursor_to(&mut app, "bin.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "data.bin");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    match app.preview_shown() {
        Some(Preview::Binary { size, .. }) => assert_eq!(*size, 200_000),
        other => panic!("{other:?}"),
    }
    // the viewer's loader (cut at its own limit) is fixed up the same way
    let sess = app.panels[0].location.archive().cloned().unwrap();
    let loader: ViewerLoader = Arc::new(preview::preview_path);
    let never = std::sync::atomic::AtomicBool::new(false);
    let p = archive_entry_preview(&sess, &[], "data.bin", &loader, 1000, &never);
    assert!(matches!(p, Preview::Binary { size: 200_000, .. }), "{p:?}");
}

#[test]
fn the_cut_marker_survives_a_four_byte_char_at_the_limit() {
    let (_t, mut app) = env();
    app.preview_debounce = Duration::ZERO;
    let limit = preview::Limits::PREVIEW.max_bytes;
    let mut body = "a".repeat(limit - 1).into_bytes();
    body.extend("😀".as_bytes()); // bytes limit-1 .. limit+3
    body.extend(b"more");
    add_zip(&mut app, "emoji.zip", "t.txt", &body);
    cursor_to(&mut app, "emoji.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "t.txt");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    match app.preview_shown() {
        Some(Preview::Text { truncated, .. }) => assert!(*truncated),
        other => panic!("{other:?}"),
    }
}

#[test]
fn moving_on_cancels_the_archive_preview_in_flight() {
    let (_t, mut app) = env();
    app.preview_debounce = Duration::ZERO;
    let gate = Arc::new(Mutex::new(()));
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (g, st) = (Arc::clone(&gate), Arc::clone(&started));
    app.preview_runner = Arc::new(move |_p: &Path| {
        st.store(true, std::sync::atomic::Ordering::SeqCst);
        let _wait = g.lock().unwrap();
        Preview::Info("first".into())
    });
    open_zip(&mut app);
    cursor_to(&mut app, "readme.txt");
    let held = gate.lock().unwrap();
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    let start = Instant::now();
    while !started.load(std::sync::atomic::Ordering::SeqCst) {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "never started");
        std::thread::sleep(Duration::from_millis(2));
    }
    let flag = app.preview_cancel_flag();
    assert!(!flag.load(std::sync::atomic::Ordering::SeqCst));
    cursor_to(&mut app, "docs");
    app.tick();
    assert!(
        flag.load(std::sync::atomic::Ordering::SeqCst),
        "told to stop"
    );
    drop(held);
    settle_preview(&mut app);
    assert_eq!(
        app.preview_shown(),
        Some(&Preview::Info("압축 파일 안의 폴더".into())),
        "the new target is not stuck behind the old one"
    );
}

#[test]
fn quick_view_previews_archive_entries() {
    let (_t, mut app) = env();
    app.preview_debounce = Duration::ZERO;
    open_zip(&mut app);
    cursor_to(&mut app, "readme.txt");
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    app.tick();
    assert!(app.preview_pending(), "extracted on a worker");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
    assert!(rows.contains("미리보기:readme.txt"), "{rows}");
    assert!(rows.contains("hello안녕"), "{rows}");
    // a folder in the archive is only named, nothing is extracted
    cursor_to(&mut app, "docs");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
    assert!(rows.contains("압축파일안의폴더"), "{rows}");
    // the archive panel is untouched
    assert!(app.panels[0].location.is_archive());
    assert_eq!(names(&app), vec!["..", "docs", "readme.txt"]);
    // an entry whose name has spaces and a quote
    enter_folder(&mut app, "docs");
    enter_folder(&mut app, "sub dir");
    cursor_to(&mut app, "it's.txt");
    settle_preview(&mut app);
    let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
    assert!(rows.contains("quote"), "{rows}");
}

#[test]
fn an_archive_panel_takes_no_drop() {
    let (tmp, mut app) = env();
    app.mono = super::job_window::fake_mono;
    open_zip(&mut app);
    app.dropped_files(vec![tmp.path().join("src").join("plain.txt")]);
    let start = Instant::now();
    while app.drop_is_checked() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
    }
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(app.status.as_deref().unwrap().contains("압축"));
}
