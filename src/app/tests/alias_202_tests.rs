//! HDIR-202: names Win32 would read as another item

use super::*;
use crate::testutil::AliasDir;
use crate::trash::FakeTrash;

fn focus(app: &mut App, idx: usize, name: &str) {
    let p = &mut app.panels[idx];
    p.cursor = p.entries.iter().position(|e| e.name == name).unwrap();
}

fn names(app: &App, idx: usize) -> Vec<String> {
    app.panels[idx]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

/// Both panels in `root` (`foo`, `foo.`, `foo `, `a.txt`, `a.txt.`,
/// `a.txt ` and an empty `dest`).
fn alias_app() -> (AliasDir, App, Arc<FakeTrash>) {
    let d = AliasDir::look_alikes();
    d.dir("dest");
    let fake = Arc::new(FakeTrash::new());
    let app = App::with_trash(d.at(""), d.at("dest"), fake.clone());
    (d, app, fake)
}

#[test]
fn alias202_enter_and_parent_stay_in_the_folder_that_was_listed() {
    let (d, mut app, _f) = alias_app();
    let root = app.panels[0].cwd.clone();
    for (dir, inner) in [("foo", "in_foo"), ("foo.", "in_dot"), ("foo ", "in_space")] {
        focus(&mut app, 0, dir);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(
            names(&app, 0),
            vec!["..".to_string(), inner.to_string()],
            "{dir:?}"
        );
        press(&mut app, KeyCode::Enter); // on `..`
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root, "{dir:?}");
        assert_eq!(app.panels[0].current().unwrap().name, dir);
    }
    drop(d);
}

#[test]
fn alias202_a_folder_with_an_ordinary_name_keeps_the_plain_path() {
    let (_d, mut app, _f) = alias_app();
    let root = app.panels[0].cwd.clone();
    focus(&mut app, 0, "foo");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("foo"));
    assert!(!app.panels[0].cwd.to_string_lossy().starts_with(r"\\?\"));
}

#[test]
fn alias202_listing_shows_each_look_alike_with_its_own_size() {
    let (_d, app, _f) = alias_app();
    let size = |n: &str| {
        app.panels[0]
            .entries
            .iter()
            .find(|e| e.name == n)
            .map(|e| e.size)
    };
    assert_eq!(size("a.txt"), Some(1));
    assert_eq!(size("a.txt."), Some(5));
    assert_eq!(size("a.txt "), Some(7));
}

#[test]
fn alias202_view_and_preview_target_the_listed_file() {
    let (d, mut app, _f) = alias_app();
    for (name, text) in [("a.txt", "A"), ("a.txt.", "A-dot"), ("a.txt ", "A-space")] {
        focus(&mut app, 0, name);
        let p = app.current_file().unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), text, "{name:?}");
    }
    drop(d);
}

#[test]
fn alias202_copy_writes_the_chosen_name_and_leaves_the_look_alike() {
    for (name, text) in [("a.txt.", "A-dot"), ("a.txt ", "A-space")] {
        let (d, mut app, _f) = alias_app();
        focus(&mut app, 0, name);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait_job(&mut app);
        assert_eq!(d.read(&format!("dest/{name}")).as_deref(), Some(text));
        assert!(!d.exists("dest/a.txt"), "{name:?}: the look-alike was made");
        assert_eq!(d.read("a.txt").as_deref(), Some("A"));
        assert_eq!(d.read(name).as_deref(), Some(text));
    }
}

#[test]
fn alias202_copy_of_a_folder_with_a_dot_name() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "foo.");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(d.read("dest/foo./in_dot").as_deref(), Some("in_dot"));
    assert!(!d.exists("dest/foo"));
    assert_eq!(d.read("foo/in_foo").as_deref(), Some("in_foo"));
}

#[test]
fn alias202_copy_into_a_dot_folder_lands_there() {
    let (d, mut app, _f) = alias_app();
    // right panel shows `foo.`, left shows root
    focus(&mut app, 1, "..");
    app.panels[1].set_location(Location::Local, d.at("foo."));
    app.panels[1].reload();
    focus(&mut app, 0, "a.txt");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(d.read("foo./a.txt").as_deref(), Some("A"));
    assert!(!d.exists("foo/a.txt"), "copied into the look-alike folder");
}

#[test]
fn alias202_move_takes_only_the_chosen_item() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "a.txt.");
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(d.read("dest/a.txt.").as_deref(), Some("A-dot"));
    assert!(!d.exists("a.txt."));
    assert_eq!(d.read("a.txt").as_deref(), Some("A"));
    assert_eq!(d.read("a.txt ").as_deref(), Some("A-space"));
}

#[test]
fn alias202_rename_changes_only_the_chosen_item() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "a.txt.");
    press(&mut app, KeyCode::F(2));
    for _ in 0.."a.txt.".len() {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "b.txt");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(d.read("b.txt").as_deref(), Some("A-dot"));
    assert!(!d.exists("a.txt."));
    assert_eq!(d.read("a.txt").as_deref(), Some("A"));
    assert_eq!(d.read("a.txt ").as_deref(), Some("A-space"));
}

#[test]
fn alias202_new_folder_inside_a_dot_folder_is_made_there() {
    let d = AliasDir::look_alikes();
    let mut app = App::with_trash(d.at("foo."), d.at("foo."), Arc::new(FakeTrash::new()));
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "new");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(d.exists("foo./new"));
    assert!(!d.exists("foo/new"));
}

#[cfg(windows)]
#[test]
fn alias202_typed_names_that_win32_would_change_are_refused() {
    let (d, mut app, _f) = alias_app();
    press(&mut app, KeyCode::F(7));
    type_str(&mut app, "mk.");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(!d.exists("mk") && !d.exists("mk."), "{:?}", app.status);
    assert!(app.status.is_some(), "a refusal is told");
    focus(&mut app, 0, "a.txt");
    press(&mut app, KeyCode::F(2));
    type_str(&mut app, ".");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert_eq!(d.read("a.txt").as_deref(), Some("A"));
    assert_eq!(d.read("a.txt.").as_deref(), Some("A-dot"), "overwritten");
}

#[cfg(windows)]
#[test]
fn alias202_trash_refuses_a_name_the_shell_would_misread() {
    let (d, mut app, fake) = alias_app();
    focus(&mut app, 0, "a.txt.");
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none(), "no confirmation for a refused item");
    assert!(app.status.as_deref().unwrap().contains("a.txt."));
    assert!(fake.trashed.lock().unwrap().is_empty());
    assert_eq!(d.read("a.txt").as_deref(), Some("A"));
    assert_eq!(d.read("a.txt.").as_deref(), Some("A-dot"));
}

#[test]
fn alias202_trash_of_an_ordinary_name_is_unchanged() {
    let (d, mut app, fake) = alias_app();
    focus(&mut app, 0, "a.txt");
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    let got = fake.trashed.lock().unwrap().clone();
    assert_eq!(got, vec![app.panels[0].cwd.join("a.txt")]);
    let _ = d;
}

#[cfg(windows)]
#[test]
fn alias202_exit_cd_goes_to_a_folder_the_shell_reads_right() {
    let d = AliasDir::look_alikes();
    let app = App::with_trash(d.at("foo."), d.at(""), Arc::new(FakeTrash::new()));
    let root = app.panels[1].cwd.clone();
    // what the cwd file gets is the plain spelling of this folder
    let got = app.exit_cwd().map(crate::platform::exact);
    assert_eq!(got, Some(root), "not the look-alike `foo`");
}

#[cfg(windows)]
#[test]
fn alias202_a_program_is_not_started_in_or_on_a_misread_name() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "a.txt.");
    let ran = app.run_system(app.current_file().unwrap());
    assert!(!ran);
    assert!(app.status.as_deref().unwrap().contains("a.txt."));
    let _ = d;
}

#[test]
fn alias202_typed_target_path_reaches_the_dot_folder() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "a.txt");
    press(&mut app, KeyCode::F(5));
    // replace the prefilled target with the dot folder's path
    if let Some((crate::dialog::Dialog::Input { value, .. }, _)) = app.dialog.as_mut() {
        *value = d.at("foo.").to_string_lossy().into_owned();
    }
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(d.read("foo./a.txt").as_deref(), Some("A"));
    assert!(!d.exists("foo/a.txt"));
}

#[test]
fn alias202_cd_on_the_command_line_finds_the_dot_folder() {
    for (dir, inner) in [("foo.", "in_dot"), ("foo", "in_foo"), ("foo ", "in_space")] {
        let (_d, mut app, _f) = alias_app();
        press(&mut app, KeyCode::Char(':'));
        type_str(&mut app, &format!("cd \"{dir}\""));
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(
            names(&app, 0),
            vec!["..".to_string(), inner.to_string()],
            "{dir:?} {:?}",
            app.status
        );
    }
}

#[test]
fn alias202_folder_compare_and_sync_copy_keep_every_item_apart() {
    let l = AliasDir::new();
    l.nested("");
    let r = AliasDir::new();
    let mut app = App::with_trash(l.at(""), r.at(""), Arc::new(FakeTrash::new()));
    press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    let start = Instant::now();
    while app.dircmp.as_ref().is_some_and(|v| v.running()) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "compare timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    let rows = app.dircmp.as_ref().expect("opened").rows.len();
    assert!(rows >= 4, "each look-alike is its own row: {rows}");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    r.assert_nested("");
    l.assert_nested("");
}

#[test]
fn alias202_move_inside_the_panels_keeps_each_nested_item() {
    let d = AliasDir::new();
    d.nested("sub");
    d.dir("dest");
    let mut app = App::with_trash(d.at(""), d.at("dest"), Arc::new(FakeTrash::new()));
    focus(&mut app, 0, "sub");
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    d.assert_nested("dest/sub");
    assert!(!d.exists("sub"));
    // and undo (Ctrl+Z) puts each back
    app.undo();
    wait_idle(&mut app);
    d.assert_nested("sub");
    assert!(!d.exists("dest/sub"));
}

#[cfg(windows)]
#[test]
fn alias202_a_remote_copy_of_a_misread_name_is_refused() {
    let (d, mut app, _f) = alias_app();
    let cmd = crate::testutil::FakeCmd::new(|_| crate::testutil::ok(""));
    app.panels[1].location = Location::Remote(crate::testutil::session(cmd.clone()));
    app.panels[1].cwd = PathBuf::from("/srv");
    focus(&mut app, 0, "a.txt.");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_none(), "nothing started");
    assert!(app.status.as_deref().unwrap().contains("a.txt."));
    assert!(cmd.transfers.lock().unwrap().is_empty());
    assert_eq!(d.read("a.txt.").as_deref(), Some("A-dot"));
}

#[cfg(windows)]
#[test]
fn alias202_restore_of_a_misread_original_path_is_refused() {
    let (d, mut app, fake) = alias_app();
    trash_files(&fake, &[d.at("a.txt.")]);
    enter_trash(&mut app);
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(fake.restore_calls.lock().unwrap().is_empty());
    assert!(app.status.as_deref().unwrap().contains("a.txt."));
    assert!(!d.exists("a.txt."), "not restored, not put on `a.txt`");
    assert_eq!(d.read("a.txt").as_deref(), Some("A"));
}

#[cfg(windows)]
#[test]
fn alias202_the_panel_title_and_pair_favourites_never_show_the_prefix() {
    let d = AliasDir::look_alikes();
    let mut app = App::with_trash(d.at("foo."), d.at("foo "), Arc::new(FakeTrash::new()));
    assert!(app.panels[0].cwd.to_string_lossy().starts_with(r"\\?\"));
    let text = draw_text(&mut app, 100, 24);
    assert!(!text.contains(r"\\?\"), "{text}");
    assert!(text.contains("foo."), "{text}");
    let title = ui::tilde_path(&app.panels[0].cwd);
    assert!(
        !title.contains(r"\\?\") && title.ends_with("foo."),
        "{title}"
    );
    let (l, r) = app.pair_candidate().unwrap();
    assert!(!l.to_string_lossy().starts_with(r"\\?\"), "{l:?}");
    assert!(l.to_string_lossy().ends_with("foo."), "{l:?}");
    assert!(r.to_string_lossy().ends_with("foo "), "{r:?}");
    // read back from the file, it names the same folders
    assert_eq!(crate::platform::exact(&l), app.panels[0].cwd);
    assert_eq!(crate::platform::exact(&r), app.panels[1].cwd);
}

#[cfg(windows)]
#[test]
fn alias202_a_copied_alias_item_loses_its_selection() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "a.txt.");
    app.panels[0].selected.insert(OsString::from("a.txt."));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(d.read("dest/a.txt.").as_deref(), Some("A-dot"));
    assert!(
        app.panels[0].selected.is_empty(),
        "{:?}",
        app.panels[0].selected
    );
    // the next F6 takes the item under the cursor, not the old one
    focus(&mut app, 0, "a.txt");
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert!(!d.exists("a.txt"));
    assert_eq!(d.read("a.txt.").as_deref(), Some("A-dot"), "not moved");
}

#[test]
fn alias202_renaming_in_a_dot_folder_reloads_the_other_panel_on_it() {
    let d = AliasDir::look_alikes();
    let mut app = App::with_trash(d.at("foo."), d.at("foo."), Arc::new(FakeTrash::new()));
    focus(&mut app, 0, "in_dot");
    press(&mut app, KeyCode::F(2));
    for _ in 0.."in_dot".len() {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "renamed");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    settle(&mut app);
    assert_eq!(d.read("foo./renamed").as_deref(), Some("in_dot"));
    assert!(
        names(&app, 1).contains(&"renamed".to_string()),
        "{:?}",
        names(&app, 1)
    );
    assert!(!names(&app, 1).contains(&"in_dot".to_string()));
}

#[cfg(windows)]
#[test]
fn alias202_a_typed_target_that_cannot_be_spelled_is_refused() {
    let (d, mut app, _f) = alias_app();
    focus(&mut app, 0, "a.txt");
    press(&mut app, KeyCode::F(5));
    for _ in 0..200 {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "D:dest.");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(app.job.is_none(), "no job started");
    assert!(app.status.is_some(), "told");
    assert!(!d.exists("dest/a.txt"));
}

#[cfg(windows)]
#[test]
fn alias202_a_folder_named_like_a_device_is_entered_as_it_always_was() {
    let d = AliasDir::new();
    if std::fs::create_dir(d.at("aux")).is_err() {
        eprintln!("SKIPPED: a folder named aux cannot be made here");
        return;
    }
    d.file("aux/in", "x");
    let mut app = App::with_trash(d.at(""), d.at(""), Arc::new(FakeTrash::new()));
    focus(&mut app, 0, "aux");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let cwd = app.panels[0].cwd.clone();
    let plain = d.root().join("aux");
    // what `main` gave: the plain path, or what canonicalize says of it
    let before = crate::platform::canonicalize(&plain).unwrap_or(plain.clone());
    // %TEMP% may be an 8.3 spelling (RUNNER~1) that the panel spells out
    assert!(
        cwd == plain || cwd == before || crate::platform::same_dir(&cwd, &plain),
        "{cwd:?}"
    );
    assert_eq!(crate::platform::exact(&cwd), cwd, "no further change");
    assert!(
        names(&app, 0).contains(&"in".to_string()),
        "{:?}",
        names(&app, 0)
    );
}

/// A first copy held at its overwrite question, so what is
/// queued next waits behind it.
fn hold_behind(d: &AliasDir, app: &mut App) {
    d.file("dest/a.txt", "OLD");
    app.panels[1].reload();
    focus(app, 0, "a.txt");
    press(app, KeyCode::F(5));
    press(app, KeyCode::Enter);
    let t = std::time::Instant::now();
    while app.dialog.is_none() {
        app.tick();
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "no question"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    app.dialog = None;
}

fn release(app: &mut App) {
    app.job
        .as_ref()
        .expect("a running job")
        .handle
        .answer(ConflictAnswer::Skip);
}

fn queue_text(app: &App) -> String {
    let mut all = vec![app.status.clone().unwrap_or_default()];
    for j in app.queue.rows() {
        all.push(tasks::row_text(j));
        all.extend(j.note.clone());
    }
    all.join("\n")
}

#[test]
fn alias202_a_queued_copy_of_a_dot_folder_runs_on_that_folder_after_the_wait() {
    let (d, mut app, _f) = alias_app();
    hold_behind(&d, &mut app);
    focus(&mut app, 0, "foo.");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 1, "{:?}", app.status);
    assert!(!d.exists("dest/foo."), "waits its turn");
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(d.read("dest/foo./in_dot").as_deref(), Some("in_dot"));
    assert!(!d.exists("dest/foo"), "never the look-alike");
    assert_eq!(d.read("foo/in_foo").as_deref(), Some("in_foo"));
    let text = queue_text(&app);
    assert!(!text.contains(r"\\?\"), "{text}");
}

#[test]
fn alias202_a_queued_move_of_a_dot_file_takes_only_that_file() {
    let (d, mut app, _f) = alias_app();
    hold_behind(&d, &mut app);
    focus(&mut app, 0, "a.txt.");
    press(&mut app, KeyCode::F(6));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 1, "{:?}", app.status);
    assert_eq!(d.read("a.txt.").as_deref(), Some("A-dot"), "waits its turn");
    release(&mut app);
    wait_idle(&mut app);
    assert_eq!(d.read("dest/a.txt.").as_deref(), Some("A-dot"));
    assert!(!d.exists("a.txt."), "moved");
    assert_eq!(d.read("a.txt").as_deref(), Some("A"));
    assert_eq!(d.read("a.txt ").as_deref(), Some("A-space"));
    assert_eq!(d.read("dest/a.txt").as_deref(), Some("OLD"));
    let text = queue_text(&app);
    assert!(!text.contains(r"\\?\"), "{text}");
}

#[test]
fn alias202_a_queued_copy_is_checked_against_the_item_it_was_confirmed_on() {
    let (d, mut app, _f) = alias_app();
    hold_behind(&d, &mut app);
    focus(&mut app, 0, "foo.");
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.waiting(), 1);
    // while it waits `foo.` becomes a file; the folder `foo` is untouched
    std::fs::remove_dir_all(d.at("foo.")).unwrap();
    d.file("foo.", "now a file");
    release(&mut app);
    wait_idle(&mut app);
    assert!(!d.exists("dest/foo."), "skipped, it changed");
    assert!(!d.exists("dest/foo"));
    let text = queue_text(&app);
    assert!(
        (text.contains("바뀌어서 건너뜀") || text.contains("it changed"))
            && !text.contains(r"\\?\"),
        "{text}"
    );
    assert_eq!(d.read("foo/in_foo").as_deref(), Some("in_foo"));
}

#[test]
fn alias202_queued_work_is_still_refused_for_the_recycle_bin() {
    let (d, mut app, fake) = alias_app();
    hold_behind(&d, &mut app);
    focus(&mut app, 0, "a.txt.");
    press(&mut app, KeyCode::F(8));
    if cfg!(windows) {
        assert!(app.dialog.is_none(), "refused before asking");
        assert_eq!(app.queue.waiting(), 0, "nothing queued");
        assert_eq!(fake.count(), 0);
    }
    assert_eq!(d.read("a.txt.").as_deref(), Some("A-dot"));
}

#[test]
fn alias202_properties_describe_the_item_listed() {
    let (d, mut app, _f) = alias_app();
    for (name, size, text) in [
        ("a.txt.", "5", "A-dot"),
        ("a.txt", "1", "A"),
        ("a.txt ", "7", "A-space"),
    ] {
        focus(&mut app, 0, name);
        press_mods(&mut app, KeyCode::Char('i'), KeyModifiers::ALT);
        let t = std::time::Instant::now();
        while app.props.open.as_ref().is_none_or(|p| p.loading) {
            app.tick();
            assert!(t.elapsed() < std::time::Duration::from_secs(30), "props");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let rows = app.props.open.as_ref().unwrap().rows.clone();
        let get = |label: &str| {
            rows.iter()
                .find(|(l, _)| {
                    l == label || l == "경로" && label == "Path" || l == "크기" && label == "Size"
                })
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let (path, sz) = (get("Path"), get("Size"));
        assert!(
            path.ends_with(name) && !path.contains(r"\\?\"),
            "{name:?}: {path}"
        );
        assert!(sz.starts_with(size), "{name:?}: {sz} for {text}");
        press(&mut app, KeyCode::Esc);
    }
    drop(d);
}
