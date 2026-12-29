//! HDIR-173: search results as a panel list

use super::*;
use crate::clipboard::{ClipEnv, ClipRunner, Encoding, OsCommand};
use std::sync::Mutex;

struct Fx {
    tmp: TempDir,
    app: App,
    fake: Fake,
    /// The folder the left panel is in (canonical).
    root: PathBuf,
    dst: PathBuf,
}

/// Left: `x/a.txt` ("XX"), `y y/a.txt` ("Y"), `d/in.txt`, `top.txt`.
/// Right: an empty `dst`.
fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    for d in [src.join("x"), src.join("y y"), src.join("d"), dst.clone()] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(src.join("x").join("a.txt"), "XX").unwrap();
    fs::write(src.join("y y").join("a.txt"), "Y").unwrap();
    fs::write(src.join("d").join("in.txt"), "I").unwrap();
    fs::write(src.join("top.txt"), "T").unwrap();
    let fake: Fake = Arc::new(FakeTrash::new());
    let mut app = App::with_trash(src, dst, fake.clone());
    settle(&mut app);
    let root = app.panels[0].cwd.clone();
    let dst = app.panels[1].cwd.clone();
    Fx {
        tmp,
        app,
        fake,
        root,
        dst,
    }
}

#[test]
fn a_permanent_delete_is_refused_in_a_list_and_nothing_is_deleted() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    press(&mut f.app, KeyCode::Down);
    press_mods(&mut f.app, KeyCode::F(8), KeyModifiers::SHIFT);
    assert!(f.app.dialog.is_none() && f.app.job.is_none());
    assert!(f.app.status.is_some(), "it says so");
    assert!(f.root.join("top.txt").exists());
}

/// Ctrl+R on everything in the list, `find` replaced by `with`; the
/// form is left open once it knows the names in the folders.
fn rename_form(app: &mut App, find: &str, with: &str) {
    if app.panels[0].selected.is_empty() {
        press_mods(app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    }
    assert!(!app.panels[0].selected.is_empty());
    press_mods(app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert!(app.rename.is_some(), "{:?}", app.status);
    press(app, KeyCode::Tab);
    type_str(app, find);
    press(app, KeyCode::Tab);
    type_str(app, with);
    let start = Instant::now();
    while app.rename.as_ref().is_some_and(|f| f.is_waiting()) {
        assert!(start.elapsed() < Duration::from_secs(30), "no names");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn list_keys(app: &App) -> Vec<PathBuf> {
    let mut k: Vec<PathBuf> = app.panels[0]
        .list_rels()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    k.sort();
    k
}

/// `a.txt` in the root and in two folders, one more file aside.
fn same_names() -> (TempDir, App) {
    let t = tempfile::tempdir().unwrap();
    for d in ["one", "two"] {
        fs::create_dir(t.path().join(d)).unwrap();
    }
    for f in ["a.txt", "one/a.txt", "two/a.txt"] {
        fs::write(t.path().join(f), f).unwrap();
    }
    fs::write(t.path().join("two/c.md"), "aside").unwrap();
    let trash = Arc::new(FakeTrash::new());
    let mut app = App::with_trash(t.path().into(), t.path().into(), trash);
    settle(&mut app);
    find(&mut app, "*.txt");
    press(&mut app, KeyCode::Tab);
    settle(&mut app);
    assert!(app.panels[0].is_list());
    (t, app)
}

#[test]
fn a_list_renames_files_of_many_folders_at_once_and_back_in_one_step() {
    let (t, mut app) = same_names();
    let read = |p: &str| fs::read_to_string(t.path().join(p)).ok();
    let before = list_keys(&app);
    rename_form(&mut app, "a", "b");
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    for d in ["", "one/", "two/"] {
        let was = format!("{d}a.txt");
        assert_eq!(read(&format!("{d}b.txt")), Some(was.clone()));
        assert_eq!(read(&was), None);
    }
    // the entries (and the selection) follow the names
    let now = [
        rel(&["b.txt"]),
        rel(&["one", "b.txt"]),
        rel(&["two", "b.txt"]),
    ];
    assert_eq!(list_keys(&app), now, "{:?}", app.status);
    assert_eq!(app.panels[0].selected.len(), 3);

    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_task(&mut app);
    settle(&mut app);
    for f in ["a.txt", "one/a.txt", "two/a.txt"] {
        assert_eq!(read(f).as_deref(), Some(f));
    }
    assert_eq!(list_keys(&app), before, "{:?}", app.status);
}

#[test]
fn files_shown_from_inside_a_renamed_folder_stay_in_the_list() {
    let (t, mut app) = same_names();
    press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
    press(&mut app, KeyCode::Esc);
    let p = &mut app.panels[0];
    let root = p.cwd.clone();
    let swap = |a: &str, b: &str| (root.join(a), root.join(b));
    // a swap, all at once: neither entry takes the other one along
    p.selected = [rel(&["one", "a.txt"]).into_os_string()].into();
    p.list_moved(&[swap("one", "two"), swap("two", "one")]);
    assert_eq!(p.selected, [rel(&["two", "a.txt"]).into_os_string()].into());
    let keys = [
        rel(&["a.txt"]),
        rel(&["one", "a.txt"]),
        rel(&["two", "a.txt"]),
    ];
    assert_eq!(list_keys(&app), keys);
    app.panels[0].list_moved(&[swap("one", "new")]);
    let keys = [
        rel(&["a.txt"]),
        rel(&["new", "a.txt"]),
        rel(&["two", "a.txt"]),
    ];
    assert_eq!(list_keys(&app), keys);
    drop(t);
}

#[test]
fn a_list_follows_the_renames_done_in_the_folder_beside_it() {
    let (_t, mut app) = same_names();
    press(&mut app, KeyCode::Tab); // the root, as a folder
    assert!(!app.active_panel().is_list());
    let one = |app: &mut App, name: &str| {
        let p = app.active_panel_mut();
        p.cursor = p.entries.iter().position(|e| e.name == name).unwrap();
        p.selected.clear();
    };
    // F2 on a folder, then Ctrl+R on a file
    one(&mut app, "one");
    press(&mut app, KeyCode::F(2));
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    let inside: Vec<_> = list_keys(&app)
        .into_iter()
        .filter(|k| k.starts_with("onex"))
        .collect();
    assert_eq!(inside, [rel(&["onex", "a.txt"])], "{:?}", app.status);
    one(&mut app, "a.txt");
    press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Tab);
    type_str(&mut app, "a");
    press(&mut app, KeyCode::Tab);
    type_str(&mut app, "b");
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    assert!(
        list_keys(&app).contains(&rel(&["b.txt"])),
        "{:?}",
        app.status
    );
    for _ in 0..2 {
        press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        settle_task(&mut app);
        settle(&mut app);
    }
    let keys = [
        rel(&["a.txt"]),
        rel(&["one", "a.txt"]),
        rel(&["two", "a.txt"]),
    ];
    assert_eq!(list_keys(&app), keys, "{:?}", app.status);
}

#[test]
fn undoing_the_renames_of_a_list_leaves_another_file_alone() {
    let (t, mut app) = same_names();
    rename_form(&mut app, "a", "b");
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    let new = t.path().join("one/b.txt");
    fs::rename(&new, t.path().join("one/kept")).unwrap();
    fs::write(&new, "another file").unwrap();
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_task(&mut app);
    settle(&mut app);
    assert_eq!(fs::read_to_string(&new).unwrap(), "another file");
    let keys = [
        rel(&["a.txt"]),
        rel(&["one", "b.txt"]),
        rel(&["two", "a.txt"]),
    ];
    assert_eq!(list_keys(&app), keys, "{:?}", app.status);
    let name = rel(&["one", "b.txt"]).to_string_lossy().into_owned();
    let said = app.status.as_deref().unwrap();
    assert!(said.ends_with(&name), "{said}");
}

/// A rename that stopped half way, both kinds: the list shows the
/// file under the name it was left with.
#[test]
fn a_list_follows_a_file_that_a_failed_rename_left_behind() {
    for many in [false, true] {
        let (t, mut app) = same_names();
        let dir = app.panels[0].cwd.join("one");
        let (was, now) = (dir.join("a.txt"), dir.join("left\nover.tmp"));
        // (Windows has no such name: only what is shown is looked at)
        let _ = fs::rename(&was, &now);
        let e = crate::rename::BatchError {
            message: "boom left\nover.tmp".into(),
            cause: "boom".into(),
            rolled_back: false,
            stranded: vec![("left\nover.tmp".into(), "a.txt".into())],
            moved: vec![(was, now)],
        };
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(BgResult::MultiRename(Err(e))).unwrap();
        let kind = match many {
            true => BgKind::MultiRenameIn {
                panel: 0,
                root: t.path().into(),
                groups: Vec::new(),
            },
            false => BgKind::MultiRename {
                panel: 1,
                dir,
                pairs: Vec::new(),
                focus: None,
            },
        };
        app.task = Some(BgTask { rx, kind });
        settle_task(&mut app);
        let keys = list_keys(&app);
        let left = rel(&["one", "left\nover.tmp"]);
        assert!(keys.contains(&left), "{keys:?}");
        let (Dialog::Confirm { message, .. }, _) = app.dialog.as_ref().unwrap() else {
            panic!("no dialog");
        };
        let said = [message.concat(), app.status.clone().unwrap()].concat();
        assert!(!said.contains(|c: char| c.is_control()), "{said:?}");
        assert_eq!(said.matches("left?over.tmp").count(), 2, "{said}");
    }
}

#[test]
fn a_name_taken_in_one_of_the_folders_stops_the_rename_of_a_list() {
    let (t, mut app) = same_names();
    rename_form(&mut app, "a.txt", "c.md");
    press(&mut app, KeyCode::Enter);
    // the form stays: `two/c.md` is not in the list, but it is there
    let form = app.rename.as_ref().expect("still open");
    let bad = form.plan.rows.iter().filter(|r| r.problem.is_some());
    assert_eq!(bad.count(), 1);
    assert!(t.path().join("a.txt").exists());

    // one that came later is not replaced, and the others go back
    press(&mut app, KeyCode::Esc);
    rename_form(&mut app, "a", "late");
    fs::write(t.path().join("two/late.txt"), "late").unwrap();
    press(&mut app, KeyCode::Enter);
    settle_task(&mut app);
    settle(&mut app);
    for f in ["a.txt", "one/a.txt", "two/a.txt"] {
        let text = fs::read_to_string(t.path().join(f));
        assert_eq!(text.ok().as_deref(), Some(f), "{:?}", app.status);
    }
    let late = fs::read_to_string(t.path().join("two/late.txt")).unwrap();
    assert_eq!(late, "late");
    assert_eq!(list_keys(&app).len(), 3);
}

fn alt(app: &mut App, c: char) {
    press_mods(app, KeyCode::Char(c), KeyModifiers::ALT);
}

fn settle_search(app: &mut App) {
    let start = Instant::now();
    while app.search.as_ref().is_some_and(|s| s.running()) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "search timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Alt+F7, the name pattern, no text, then the feed key.
fn find(app: &mut App, pattern: &str) {
    press_mods(app, KeyCode::F(7), KeyModifiers::ALT);
    type_str(app, pattern);
    press(app, KeyCode::Enter);
    press(app, KeyCode::Enter);
    settle_search(app);
}

fn feed(f: &mut Fx, pattern: &str) {
    find(&mut f.app, pattern);
    press(&mut f.app, KeyCode::Tab);
    settle(&mut f.app);
}

fn rel(parts: &[&str]) -> PathBuf {
    parts.iter().collect()
}

#[test]
fn a_list_tells_look_alike_names_apart_and_copies_the_right_one() {
    let d = crate::testutil::AliasDir::look_alikes();
    let dst = d.at("dest");
    fs::create_dir_all(&dst).unwrap();
    let mut app = App::with_trash(d.at(""), dst, Arc::new(FakeTrash::new()));
    settle(&mut app);
    find(&mut app, "a.txt*");
    press(&mut app, KeyCode::Tab);
    settle(&mut app);
    assert!(app.panels[0].is_list());
    for (name, size) in [("a.txt", 1), ("a.txt.", 5), ("a.txt ", 7)] {
        let p = &app.panels[0];
        let e = p.entries.iter().find(|e| e.os_name == name).unwrap();
        assert_eq!(e.size, size, "{name:?}");
        assert_eq!(p.key_of(&p.entry_path(e)).unwrap(), name);
    }
    cursor_to(&mut app, 0, Path::new("a.txt."));
    press(&mut app, KeyCode::F(5));
    press(&mut app, KeyCode::Enter);
    wait_job(&mut app);
    assert_eq!(d.read("dest/a.txt.").as_deref(), Some("A-dot"));
    assert!(!d.exists("dest/a.txt"), "the look-alike was made");
}

#[test]
fn a_typed_path_leaves_a_list_for_the_folder_of_the_file() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    assert!(f.app.panels[0].is_list());
    press_mods(&mut f.app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    type_str(
        &mut f.app,
        &f.root.join("d").join("in.txt").to_string_lossy(),
    );
    press(&mut f.app, KeyCode::Enter);
    while f.app.task.is_some() {
        f.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root.join("d"));
    assert_eq!(f.app.panels[0].current().unwrap().name, "in.txt");
}

#[test]
fn cd_to_a_file_from_a_list_leaves_it_for_the_folder_with_the_cursor_on_the_file() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    assert!(f.app.panels[0].is_list());
    press(&mut f.app, KeyCode::Char(':'));
    type_str(&mut f.app, "cd d/in.txt");
    press(&mut f.app, KeyCode::Enter);
    while f.app.task.is_some() {
        f.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root.join("d"));
    assert_eq!(f.app.panels[0].current().unwrap().name, "in.txt");
}

#[test]
fn tilde_leaves_a_list_of_the_home_folder_itself() {
    let mut f = fx();
    f.app.home_dir = Some(f.root.clone());
    feed(&mut f, "a.txt");
    assert!(f.app.panels[0].is_list());
    press(&mut f.app, KeyCode::Char('~'));
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root);
}

fn cursor_to(app: &mut App, idx: usize, rel: &Path) {
    let p = &mut app.panels[idx];
    p.cursor = p
        .entries
        .iter()
        .position(|e| e.os_name == rel.as_os_str())
        .unwrap_or_else(|| panic!("{} not in the list", rel.display()));
}

fn keys(app: &App, idx: usize) -> Vec<PathBuf> {
    app.panels[idx]
        .entries
        .iter()
        .map(|e| PathBuf::from(&e.os_name))
        .collect()
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}

/// The effect of every file: the same bytes as made.
fn untouched(f: &Fx) {
    assert_eq!(read(&f.root.join("x").join("a.txt")), "XX");
    assert_eq!(read(&f.root.join("y y").join("a.txt")), "Y");
}

#[test]
fn the_feed_key_sends_the_results_to_the_panel_and_closes_the_page() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    assert!(f.app.search.is_none());
    let p = &f.app.panels[0];
    assert!(p.is_list());
    assert_eq!(p.cwd, f.root);
    let mut got = keys(&f.app, 0);
    got.sort();
    let mut want = vec![
        rel(&["d", "in.txt"]),
        rel(&["top.txt"]),
        rel(&["x", "a.txt"]),
        rel(&["y y", "a.txt"]),
    ];
    want.sort();
    assert_eq!(got, want);
    assert!(
        f.app.panels[1].location == Location::Local,
        "the other stays"
    );
}

#[test]
fn the_hint_names_the_feed_key_and_the_title_the_list() {
    let mut f = fx();
    find(&mut f.app, "*.txt");
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("Tab"), "{text}");
    press(&mut f.app, KeyCode::Tab);
    settle(&mut f.app);
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("*.txt"), "{text}");
    assert!(text.contains("4개"), "{text}");
    let sep = std::path::MAIN_SEPARATOR;
    assert!(
        text.contains(&format!("x{sep}a.txt")),
        "the status row has the cursor entry's path: {text}"
    );
}

#[test]
fn a_row_shows_the_file_name_first_in_both_screens_even_three_folders_deep() {
    let mut f = fx();
    let deep = f.root.join("my.dir").join("src").join("components");
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("Button.tsx"), "b").unwrap();
    fs::write(deep.join("LongComponentName.tsx"), "b").unwrap();
    feed(&mut f, "*.tsx");
    // Classic: the name and extension columns, the path in the status row
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("Button"), "{text}");
    assert!(text.contains("LongCom"), "{text}");
    assert!(!text.contains("my.dir  ("), "{text}");
    let sep = std::path::MAIN_SEPARATOR;
    let shown = format!("my.dir{sep}src{sep}components{sep}Button.tsx");
    assert!(text.contains(&shown), "the cursor entry's path: {text}");
    // Dev screen: the name, then the folder
    press_mods(&mut f.app, KeyCode::Char('t'), KeyModifiers::CONTROL);
    let text = draw_text(&mut f.app, 100, 14);
    assert!(text.contains("Button.tsx  (my.dir"), "{text}");
    assert!(text.contains("LongComponentName.tsx"), "{text}");
}

#[test]
fn a_search_cut_at_its_limit_says_it_is_partial() {
    let mut f = fx();
    find(&mut f.app, "*.txt");
    if let Some(sv) = f.app.search.as_mut() {
        sv.state = crate::search_view::State::Done(crate::search::Summary {
            found: 4,
            capped: true,
            ..Default::default()
        });
    }
    press(&mut f.app, KeyCode::Tab);
    settle(&mut f.app);
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("일부만"), "{text}");
}

#[test]
fn a_search_still_running_is_not_fed() {
    let mut f = fx();
    find(&mut f.app, "*.txt");
    f.app.search.as_mut().unwrap().state = crate::search_view::State::Running;
    press(&mut f.app, KeyCode::Tab);
    assert!(f.app.search.is_some() && !f.app.panels[0].is_list());
    assert!(f.app.status.is_some());
}

#[test]
fn nothing_found_is_not_fed() {
    let mut f = fx();
    find(&mut f.app, "*.nothing");
    press(&mut f.app, KeyCode::Tab);
    assert!(!f.app.panels[0].is_list());
}

#[test]
fn a_panel_that_moved_since_the_search_is_not_fed() {
    let mut f = fx();
    find(&mut f.app, "*.txt");
    f.app.panels[0].cwd = f.root.join("x");
    press(&mut f.app, KeyCode::Tab);
    assert!(!f.app.panels[0].is_list());
    assert!(f.app.search.is_some());
}

#[test]
fn view_opens_the_file_of_the_entry_under_the_cursor() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(3));
    assert_eq!(
        f.app.viewer.as_ref().unwrap().path,
        f.root.join("y y").join("a.txt")
    );
    untouched(&f);
}

#[test]
fn edit_opens_the_file_of_the_entry_under_the_cursor() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["x", "a.txt"]));
    f.app.editor_vars = (None, Some("ed".into()));
    press(&mut f.app, KeyCode::F(4));
    let job = f.app.pending_edit.as_ref().expect("edit queued");
    assert_eq!(
        job.argv.last(),
        Some(&f.root.join("x").join("a.txt").into_os_string())
    );
    untouched(&f);
}

#[test]
fn properties_read_the_file_of_the_entry_under_the_cursor() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let seen = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let log = Arc::clone(&seen);
    f.app.props.collector = Arc::new(move |p: &Path| {
        log.lock().unwrap().push(p.to_path_buf());
        Ok(crate::props::Facts::default())
    });
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press_mods(&mut f.app, KeyCode::Char('i'), KeyModifiers::ALT);
    assert!(f.app.props.open.is_some());
    wait_for("properties read", || {
        f.app.tick();
        !seen.lock().unwrap().is_empty()
    });
    assert_eq!(
        *seen.lock().unwrap(),
        vec![f.root.join("y y").join("a.txt")]
    );
}

#[derive(Default)]
struct Clip {
    calls: Mutex<Vec<Vec<u8>>>,
}
impl ClipRunner for Clip {
    fn run(&self, _: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        self.calls.lock().unwrap().push(stdin);
        Ok(())
    }
}

#[test]
fn copy_path_copies_the_real_path_of_each_entry() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    f.app.clip_env = ClipEnv {
        ssh: false,
        tmux: false,
        os: Some(OsCommand {
            program: "fakeclip",
            args: &[],
            encoding: Encoding::Utf8,
            env: &[],
            unset: &[],
        }),
    };
    let clip = Arc::new(Clip::default());
    f.app.clip_runner = clip.clone();
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press_mods(&mut f.app, KeyCode::Char('c'), KeyModifiers::ALT);
    wait_for("clipboard", || !clip.calls.lock().unwrap().is_empty());
    let got = String::from_utf8(clip.calls.lock().unwrap()[0].clone()).unwrap();
    assert_eq!(
        got.trim_end(),
        f.root.join("y y").join("a.txt").to_string_lossy()
    );
}

#[test]
fn selecting_one_of_two_same_named_files_leaves_the_other_alone() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let (ax, ay) = (rel(&["x", "a.txt"]), rel(&["y y", "a.txt"]));
    cursor_to(&mut f.app, 0, &ax);
    press(&mut f.app, KeyCode::Char(' '));
    let sel = &f.app.panels[0].selected;
    assert!(
        sel.contains(ax.as_os_str()) && !sel.contains(ay.as_os_str()),
        "{sel:?}"
    );
    assert_eq!(sel.len(), 1);
    assert_eq!(
        f.app.selected_or_current(),
        vec![ax.clone().into_os_string()]
    );
    // select by pattern and by extension work on the names
    press(&mut f.app, KeyCode::Char('*')); // invert
    assert_eq!(f.app.panels[0].selected.len(), 3);
    assert!(!f.app.panels[0].selected.contains(ax.as_os_str()));
}

#[test]
fn delete_trashes_only_the_entry_chosen() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(8));
    assert!(f.app.dialog.is_some());
    press(&mut f.app, KeyCode::Enter);
    wait_idle(&mut f.app);
    assert_eq!(
        *f.fake.trashed.lock().unwrap(),
        vec![f.root.join("y y").join("a.txt")]
    );
    assert_eq!(read(&f.root.join("x").join("a.txt")), "XX", "the other one");
}

#[test]
fn a_folder_and_a_file_in_it_both_selected_are_deleted_once() {
    let mut f = fx();
    feed(&mut f, "*");
    for r in [rel(&["d"]), rel(&["d", "in.txt"])] {
        cursor_to(&mut f.app, 0, &r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    press(&mut f.app, KeyCode::F(8));
    press(&mut f.app, KeyCode::Enter);
    wait_idle(&mut f.app);
    assert_eq!(*f.fake.trashed.lock().unwrap(), vec![f.root.join("d")]);
}

#[test]
fn the_listing_stamps_are_found_for_files_in_other_folders() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let paths = vec![
        f.root.join("x").join("a.txt"),
        f.root.join("y y").join("a.txt"),
    ];
    let stamps = f.app.expected_stamps(&paths);
    assert_eq!(stamps.len(), 2, "a delete that waits can check them");
    assert_eq!(f.app.expected_kinds(&paths).len(), 2);
}

#[test]
fn copy_puts_the_entry_chosen_in_the_other_folder_and_only_it() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(5));
    press(&mut f.app, KeyCode::Enter);
    wait_job(&mut f.app);
    assert_eq!(read(&f.dst.join("a.txt")), "Y");
    assert_eq!(fs::read_dir(&f.dst).unwrap().count(), 1);
    untouched(&f);
    assert!(f.app.panels[0].is_list(), "the list stays");
    assert_eq!(f.app.panels[0].entries.len(), 4);
}

#[test]
fn two_sources_with_one_name_are_refused_before_anything_is_copied() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    for r in [rel(&["x", "a.txt"]), rel(&["y y", "a.txt"])] {
        cursor_to(&mut f.app, 0, &r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    for key in [KeyCode::F(5), KeyCode::F(6)] {
        press(&mut f.app, key);
        assert!(f.app.dialog.is_none(), "no question to answer");
        assert!(f.app.status.as_deref().unwrap().contains("a.txt"));
    }
    assert_eq!(fs::read_dir(&f.dst).unwrap().count(), 0);
    untouched(&f);
    assert_eq!(f.app.panels[0].selected.len(), 2, "the selection stays");
}

#[test]
fn a_folder_and_a_file_in_it_are_copied_once() {
    let mut f = fx();
    feed(&mut f, "*");
    for r in [rel(&["d"]), rel(&["d", "in.txt"])] {
        cursor_to(&mut f.app, 0, &r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    press(&mut f.app, KeyCode::F(5));
    press(&mut f.app, KeyCode::Enter);
    wait_job(&mut f.app);
    assert_eq!(read(&f.dst.join("d").join("in.txt")), "I");
    assert!(!f.dst.join("in.txt").exists(), "not once more on its own");
}

#[test]
fn move_takes_only_the_entry_chosen_the_list_loses_it_and_undo_puts_it_back() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["x", "a.txt"]));
    press(&mut f.app, KeyCode::F(6));
    press(&mut f.app, KeyCode::Enter);
    wait_job(&mut f.app);
    assert_eq!(read(&f.dst.join("a.txt")), "XX");
    assert!(!f.root.join("x").join("a.txt").exists());
    assert_eq!(read(&f.root.join("y y").join("a.txt")), "Y");
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].entries.len() == 3 && f.app.panels[0].loading.is_none()
    });
    assert!(f.app.panels[0].is_list(), "no new search, still the list");
    assert!(!keys(&f.app, 0).contains(&rel(&["x", "a.txt"])));
    ctrl_z(&mut f.app);
    wait_idle(&mut f.app);
    assert_eq!(read(&f.root.join("x").join("a.txt")), "XX");
    assert!(!f.dst.join("a.txt").exists());
}

#[test]
fn rename_changes_the_name_in_its_own_folder_and_the_entry_keeps_its_place() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(2));
    match &f.app.dialog {
        Some((Dialog::Input { value, .. }, _)) => assert_eq!(value, "a.txt"),
        other => panic!("{other:?}"),
    }
    for _ in 0..5 {
        press(&mut f.app, KeyCode::Backspace);
    }
    type_str(&mut f.app, "b.txt");
    press(&mut f.app, KeyCode::Enter);
    wait_idle(&mut f.app);
    assert_eq!(read(&f.root.join("y y").join("b.txt")), "Y");
    assert!(!f.root.join("b.txt").exists(), "not moved to the top");
    assert_eq!(read(&f.root.join("x").join("a.txt")), "XX");
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none() && keys(&f.app, 0).contains(&rel(&["y y", "b.txt"]))
    });
    assert_eq!(f.app.panels[0].entries.len(), 4);
    assert_eq!(
        f.app.panels[0].current().unwrap().os_name,
        rel(&["y y", "b.txt"]).as_os_str(),
        "the cursor follows"
    );
}

#[test]
fn undo_of_a_rename_puts_the_entry_back_to_its_old_path_in_the_list() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(2));
    for _ in 0..5 {
        press(&mut f.app, KeyCode::Backspace);
    }
    type_str(&mut f.app, "b.txt");
    press(&mut f.app, KeyCode::Enter);
    wait_idle(&mut f.app);
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none() && keys(&f.app, 0).contains(&rel(&["y y", "b.txt"]))
    });
    ctrl_z(&mut f.app);
    wait_idle(&mut f.app);
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none()
    });
    assert_eq!(read(&f.root.join("y y").join("a.txt")), "Y");
    assert!(
        keys(&f.app, 0).contains(&rel(&["y y", "a.txt"])),
        "{:?}",
        keys(&f.app, 0)
    );
    assert_eq!(f.app.panels[0].entries.len(), 4);
}

#[test]
fn compare_takes_the_two_selected_files_each_by_its_own_path() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    for r in [rel(&["x", "a.txt"]), rel(&["y y", "a.txt"])] {
        cursor_to(&mut f.app, 0, &r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    press_mods(&mut f.app, KeyCode::Char('k'), KeyModifiers::CONTROL);
    let c = f.app.compare.as_ref().expect("compare opened");
    let mut got = vec![c.left.clone(), c.right.clone()];
    got.sort();
    assert_eq!(
        got,
        vec![
            f.root.join("x").join("a.txt"),
            f.root.join("y y").join("a.txt")
        ]
    );
}

#[test]
fn quick_view_previews_the_file_of_the_entry_under_the_cursor() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press_mods(&mut f.app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    f.app.tick();
    let want = f.app.preview.wanted.as_ref().expect("preview wanted");
    assert_eq!(want.path, f.root.join("y y").join("a.txt"));
}

#[test]
fn a_question_asked_of_the_list_is_void_when_the_panel_is_not_the_list_any_more() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["x", "a.txt"]));
    press(&mut f.app, KeyCode::F(5));
    assert!(f.app.dialog.is_some());
    // the same folder, but no longer the list
    f.app.panels[0].location = Location::Local;
    press(&mut f.app, KeyCode::Enter);
    assert!(f.app.job.is_none() && f.app.queue.rows().is_empty());
    assert_eq!(fs::read_dir(&f.dst).unwrap().count(), 0);
    assert!(f.app.status.is_some());
}

#[cfg(unix)]
struct Launch {
    log: Mutex<Vec<(Vec<OsString>, PathBuf)>>,
}

#[cfg(unix)]
impl crate::launcher::Launcher for Launch {
    fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.log
            .lock()
            .unwrap()
            .push((argv.to_vec(), cwd.to_path_buf()));
        Ok(())
    }
    fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn spawn_watched(
        &self,
        _: &[OsString],
        _: &Path,
        _: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn wait_key(&self) {}
}

#[cfg(unix)]
#[test]
fn enter_on_a_file_runs_its_rule_on_that_file_in_its_own_folder() {
    let mut f = fx();
    let cfg = config_with("[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\n");
    f.app
        .configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    let launch = Arc::new(Launch {
        log: Mutex::new(Vec::new()),
    });
    f.app.launcher = launch.clone();
    feed(&mut f, "*.txt");
    let want = f.root.join("y y").join("a.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    assert_eq!(f.app.current_file(), Some(want.clone()), "open with too");
    press(&mut f.app, KeyCode::Enter);
    assert!(f.app.has_pending_run());
    f.app.run_pending(|run| Ok(run()));
    assert!(f.app.panels[0].loading.is_some(), "the list is read again");
    let log = launch.log.lock().unwrap();
    assert_eq!(log.len(), 1);
    let (argv, cwd) = &log[0];
    assert!(argv.contains(&want.clone().into_os_string()), "{argv:?}");
    assert_eq!(cwd, &f.root.join("y y"), "not the searched folder");
    assert!(
        !argv.contains(&f.root.join("a.txt").into_os_string()),
        "never a file of the same name elsewhere"
    );
}

#[test]
fn a_delete_takes_the_row_out_and_the_same_named_row_stays() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(8));
    press(&mut f.app, KeyCode::Enter);
    wait_idle(&mut f.app);
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none() && f.app.panels[0].entries.len() == 3
    });
    let got = keys(&f.app, 0);
    assert!(got.contains(&rel(&["x", "a.txt"])), "{got:?}");
    assert!(!got.contains(&rel(&["y y", "a.txt"])), "{got:?}");
    assert!(f.app.panels[0].is_list());
}

#[test]
fn a_list_that_lost_its_last_entry_draws_and_still_goes_back() {
    let mut f = fx();
    feed(&mut f, "top*");
    assert_eq!(keys(&f.app, 0), vec![rel(&["top.txt"])]);
    press(&mut f.app, KeyCode::F(6));
    press(&mut f.app, KeyCode::Enter);
    wait_job(&mut f.app);
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none() && f.app.panels[0].entries.is_empty()
    });
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("0개"), "{text}");
    for key in [KeyCode::F(3), KeyCode::F(8), KeyCode::F(2), KeyCode::Enter] {
        press(&mut f.app, key);
        assert!(f.app.viewer.is_none() && f.app.dialog.is_none(), "{key:?}");
    }
    press(&mut f.app, KeyCode::Backspace);
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root);
}

#[test]
fn the_command_line_cd_and_the_places_leave_the_list() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    press(&mut f.app, KeyCode::Char(':'));
    type_str(&mut f.app, "cd d");
    press(&mut f.app, KeyCode::Enter);
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root.join("d"));
    feed(&mut f, "*.txt");
    f.app.go_to_place(f.dst.clone());
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list(), "{:?}", f.app.status);
    assert_eq!(f.app.panels[0].cwd, f.dst);
}

#[test]
fn the_sort_and_filter_marks_do_not_push_what_was_searched_out_of_the_title() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    f.app.panels[0].set_sort(crate::panel::Sort {
        key: crate::panel::SortKey::Size,
        reverse: true,
    });
    f.app.panels[0].set_filter("a");
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("찾기 *.txt"), "{text}");
    assert!(text.contains("필터: a"), "{text}");
}

#[test]
fn the_selection_goes_back_only_to_the_list_it_came_from_by_whole_paths() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let (ax, ay) = (rel(&["x", "a.txt"]), rel(&["y y", "a.txt"]));
    for r in [&ax, &ay] {
        cursor_to(&mut f.app, 0, r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    let at = f.app.panels_at().at[0].clone();
    let paths = vec![f.root.join(&ax), f.root.join(&ay)];
    let back = f.app.take_selection(0, &at, &paths).expect("taken");
    assert!(f.app.panels[0].selected.is_empty());
    assert_eq!(back.names.len(), 2, "keys are paths, not bare names");
    assert!(back.list.is_some());
    // one of the two finished: the other one, not both, comes back
    let mut same = f.app.panels[0].clone();
    restore_selection(&mut same, back.clone(), &[f.root.join(&ay)]);
    assert_eq!(same.selected.len(), 1);
    assert!(same.selected.contains(ax.as_os_str()));
    // the same rows in a plain folder (the list is gone) are not it
    let mut plain = f.app.panels[0].clone();
    plain.location = Location::Local;
    restore_selection(&mut plain, back.clone(), &[]);
    assert!(plain.selected.is_empty(), "not into a folder");
    // the folder it was searched in is another place than the list
    press(&mut f.app, KeyCode::Backspace);
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    restore_selection(&mut f.app.panels[0], back, &[]);
    assert!(f.app.panels[0].selected.is_empty(), "invisible selection");
}

#[test]
fn a_folder_sent_takes_what_is_selected_inside_it_out_and_back_with_it() {
    let mut f = fx();
    feed(&mut f, "*");
    for r in [rel(&["d"]), rel(&["d", "in.txt"])] {
        cursor_to(&mut f.app, 0, &r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    let at = f.app.panels_at().at[0].clone();
    let back = f.app.take_selection(0, &at, &[f.root.join("d")]).unwrap();
    assert!(f.app.panels[0].selected.is_empty());
    assert_eq!(back.names.len(), 2);
    // done: the folder is, so what was inside is not given back
    let mut p = f.app.panels[0].clone();
    restore_selection(&mut p, back.clone(), &[f.root.join("d")]);
    assert!(p.selected.is_empty());
    restore_selection(&mut f.app.panels[0], back, &[]);
    assert_eq!(f.app.panels[0].selected.len(), 2, "failed: both again");
}

#[test]
fn after_a_copy_the_items_inside_a_sent_folder_are_not_left_selected() {
    let mut f = fx();
    feed(&mut f, "*");
    for r in [rel(&["d"]), rel(&["d", "in.txt"])] {
        cursor_to(&mut f.app, 0, &r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    press(&mut f.app, KeyCode::F(5));
    press(&mut f.app, KeyCode::Enter);
    wait_job(&mut f.app);
    assert!(f.app.panels[0].selected.is_empty());
}

#[test]
fn clearing_the_selection_is_by_path_in_a_list() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let (ax, ay) = (rel(&["x", "a.txt"]), rel(&["y y", "a.txt"]));
    for r in [&ax, &ay] {
        cursor_to(&mut f.app, 0, r);
        press(&mut f.app, KeyCode::Char(' '));
    }
    let root = f.root.clone();
    f.app.clear_selection(0, &root, &[root.join(&ax)]);
    let sel = &f.app.panels[0].selected;
    assert!(
        sel.contains(ay.as_os_str()) && !sel.contains(ax.as_os_str()),
        "{sel:?}"
    );
}

#[test]
fn a_reload_under_a_filter_does_not_lose_the_rows_it_hides() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    f.app.panels[0].set_filter("top");
    f.app.reload_both();
    settle(&mut f.app);
    f.app.panels[0].set_filter("");
    assert_eq!(f.app.panels[0].entries.len(), 4);
}

#[test]
fn the_cursor_returns_to_an_edited_file_by_its_path() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    f.app.editor_vars = (None, Some("ed".into()));
    press(&mut f.app, KeyCode::F(4));
    let job = f.app.pending_edit.as_ref().unwrap();
    assert_eq!(job.name, rel(&["y y", "a.txt"]).as_os_str());
}

#[test]
fn a_list_fed_from_a_list_still_goes_back_to_the_first_cursor() {
    let mut f = fx();
    let at = f.app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == "top.txt")
        .unwrap();
    f.app.panels[0].cursor = at;
    feed(&mut f, "*.txt");
    feed(&mut f, "*");
    press(&mut f.app, KeyCode::Esc);
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].current().unwrap().name, "top.txt");
}

#[test]
fn a_search_stopped_with_esc_is_sent_as_partial() {
    let mut f = fx();
    find(&mut f.app, "*.txt");
    f.app.search.as_mut().unwrap().state = crate::search_view::State::Running;
    press(&mut f.app, KeyCode::Esc);
    press(&mut f.app, KeyCode::Tab);
    settle(&mut f.app);
    assert!(f.app.panels[0].is_list());
    let text = draw_text(&mut f.app, 80, 12);
    assert!(text.contains("일부만"), "{text}");
}

#[test]
fn copy_move_and_delete_wait_for_the_first_read_of_the_rows() {
    let mut f = fx();
    find(&mut f.app, "*.txt");
    press(&mut f.app, KeyCode::Tab); // the first read has not landed
    cursor_to(&mut f.app, 0, &rel(&["x", "a.txt"]));
    for key in [KeyCode::F(5), KeyCode::F(6), KeyCode::F(8)] {
        f.app.status = None;
        press(&mut f.app, key);
        assert!(f.app.dialog.is_none(), "{key:?}");
        assert!(f.app.status.is_some(), "{key:?} says why");
    }
    settle(&mut f.app);
    press(&mut f.app, KeyCode::F(8));
    assert!(f.app.dialog.is_some(), "after the read it asks");
}

#[cfg(unix)]
#[test]
fn after_running_a_program_the_cursor_stays_on_that_row_not_a_same_named_top_file() {
    let mut f = fx();
    fs::write(f.root.join("a.txt"), "top").unwrap();
    let cfg = config_with("[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\n");
    f.app
        .configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    f.app.launcher = Arc::new(Launch {
        log: Mutex::new(Vec::new()),
    });
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::Enter);
    f.app.run_pending(|run| Ok(run()));
    settle(&mut f.app);
    assert_eq!(
        f.app.panels[0].current().unwrap().os_name,
        rel(&["y y", "a.txt"]).as_os_str()
    );
}

#[test]
fn giving_back_5000_names_is_quick() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let hits: Vec<crate::search::Hit> = (0..5000)
        .map(|i| crate::search::Hit {
            rel: Path::new(&format!("d{i}")).join("f.txt"),
            is_dir: false,
            line: None,
            ..Default::default()
        })
        .collect();
    let session = Arc::new(crate::feed::ListSession::new(
        f.root.clone(),
        "q".into(),
        false,
        None,
    ));
    let mut p = f.app.panels[0].clone();
    p.feed_list(session, crate::feed::entries_from_hits(&hits));
    let names: Vec<OsString> = hits
        .iter()
        .map(|h| h.rel.clone().into_os_string())
        .collect();
    let done: Vec<PathBuf> = (0..5000)
        .step_by(2)
        .map(|i| f.root.join(format!("d{i}")))
        .collect();
    let sel = tasks::SelectionBack {
        panel: 0,
        server: None,
        cwd: f.root.clone(),
        list: list_id(&p),
        names,
    };
    let t = Instant::now();
    restore_selection(&mut p, sel, &done);
    assert_eq!(p.selected.len(), 2500);
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

#[test]
fn only_names_the_listing_shows_come_back() {
    let f = fx();
    // a plain folder: a name that is gone is not selected
    let mut p = Panel::new(f.root.join("x"));
    let cwd = p.cwd.clone();
    let sel = |names: &[&str]| tasks::SelectionBack {
        panel: 0,
        server: None,
        cwd: cwd.clone(),
        list: None,
        names: names.iter().map(OsString::from).collect(),
    };
    let back = sel(&["a.txt", "gone.txt"]);
    restore_selection(&mut p, back, &[]);
    assert_eq!(p.selected.len(), 1);
    assert!(p.selected.contains(OsStr::new("a.txt")));
    // rows a filter hides are not selected behind its back
    p.selected.clear();
    fs::write(f.root.join("x").join("b.txt"), "b").unwrap();
    p.reload();
    p.set_filter("b.txt");
    let back = sel(&["a.txt", "b.txt"]);
    restore_selection(&mut p, back, &[]);
    assert_eq!(p.selected.len(), 1);
    assert!(p.selected.contains(OsStr::new("b.txt")));
}

#[test]
fn undo_of_a_rename_that_failed_leaves_the_row_on_the_renamed_file() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    press(&mut f.app, KeyCode::F(2));
    for _ in 0..5 {
        press(&mut f.app, KeyCode::Backspace);
    }
    type_str(&mut f.app, "b.txt");
    press(&mut f.app, KeyCode::Enter);
    wait_idle(&mut f.app);
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none() && keys(&f.app, 0).contains(&rel(&["y y", "b.txt"]))
    });
    // the old name is taken again: the undo cannot put it back
    fs::write(f.root.join("y y").join("a.txt"), "other").unwrap();
    ctrl_z(&mut f.app);
    wait_idle(&mut f.app);
    wait_for("the list is read again", || {
        f.app.tick();
        f.app.panels[0].loading.is_none()
    });
    assert!(
        keys(&f.app, 0).contains(&rel(&["y y", "b.txt"])),
        "{:?}",
        keys(&f.app, 0)
    );
    assert_eq!(read(&f.root.join("y y").join("b.txt")), "Y");
}

#[test]
fn a_list_is_not_watched_as_its_folder() {
    let mut f = fx();
    assert!(f.app.watch_target(0).is_some());
    feed(&mut f, "*.txt");
    assert_eq!(f.app.watch_target(0), None);
    assert!(f.app.watch_target(1).is_some(), "the other panel still is");
}

#[test]
fn esc_and_backspace_go_back_to_the_folder_with_the_cursor_on_what_it_was() {
    for back in [KeyCode::Esc, KeyCode::Backspace] {
        let mut f = fx();
        let at = f.app.panels[0]
            .entries
            .iter()
            .position(|e| e.name == "top.txt")
            .unwrap();
        f.app.panels[0].cursor = at;
        feed(&mut f, "*.txt");
        press(&mut f.app, back);
        settle(&mut f.app);
        let p = &f.app.panels[0];
        assert!(!p.is_list() && p.cwd == f.root, "{back:?}");
        assert_eq!(p.current().unwrap().name, "top.txt", "{back:?}");
        assert!(p.entries.iter().any(|e| e.name == "adir" || e.name == "x"));
    }
}

#[test]
fn enter_on_a_folder_entry_leaves_the_list_and_goes_into_it() {
    let mut f = fx();
    feed(&mut f, "*");
    cursor_to(&mut f.app, 0, &rel(&["d"]));
    press(&mut f.app, KeyCode::Enter);
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root.join("d"));
}

#[test]
fn show_folder_goes_to_the_entrys_own_folder_with_the_cursor_on_it() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["y y", "a.txt"]));
    alt(&mut f.app, 'o');
    settle(&mut f.app);
    let p = &f.app.panels[0];
    assert!(!p.is_list());
    assert_eq!(p.cwd, f.root.join("y y"));
    assert_eq!(p.current().unwrap().name, "a.txt");
}

#[test]
fn show_folder_outside_a_list_only_says_so() {
    let mut f = fx();
    alt(&mut f.app, 'o');
    assert!(f.app.status.is_some());
    assert_eq!(f.app.panels[0].cwd, f.root);
}

#[test]
fn any_other_way_to_another_folder_leaves_the_list() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    let to = f.dst.clone();
    f.app.go_local_dir(0, to.clone());
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, to);
}

#[test]
fn a_reload_looks_at_the_known_files_again_and_never_searches() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    fs::remove_file(f.root.join("x").join("a.txt")).unwrap();
    fs::write(f.root.join("new.txt"), "n").unwrap();
    fs::write(f.root.join("y y").join("a.txt"), "YYYY").unwrap();
    f.app.reload_both();
    settle(&mut f.app);
    assert!(f.app.panels[0].is_list());
    let got = keys(&f.app, 0);
    assert!(!got.contains(&rel(&["x", "a.txt"])));
    assert!(!got.contains(&rel(&["new.txt"])), "not searched again");
    let e = f.app.panels[0]
        .entries
        .iter()
        .find(|e| e.os_name == rel(&["y y", "a.txt"]).as_os_str())
        .unwrap();
    assert_eq!(e.size, 4, "stats are fresh");
}

#[test]
fn what_needs_a_folder_is_refused_with_a_message_and_changes_nothing() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    for a in [
        Action::Mkdir,
        Action::NewFile,
        Action::TrashView,
        Action::CompareDirs,
        Action::ToggleHidden,
    ] {
        f.app.status = None;
        f.app.panel_action(a);
        assert!(f.app.dialog.is_none() && f.app.rename.is_none(), "{a:?}");
        assert!(f.app.status.is_some(), "{a:?} says why");
        assert!(f.app.panels[0].is_list(), "{a:?}");
    }
    // (the leader menu has the keys that need Ctrl elsewhere: \ n)
    f.app.status = None;
    for c in ['\\', 'n'] {
        press(&mut f.app, KeyCode::Char(c));
    }
    assert!(f.app.rename.is_some(), "{:?}", f.app.status);
}

#[test]
fn a_list_is_not_a_place_to_copy_move_or_compare_into() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    fs::write(f.dst.join("own.txt"), "o").unwrap();
    f.app.panels[1].reload();
    press(&mut f.app, KeyCode::Tab); // the list is now the other panel
    assert_eq!(f.app.active, 1);
    f.app.panels[1].cursor = 1;
    for a in [Action::Copy, Action::Move, Action::CompareDirs] {
        f.app.status = None;
        f.app.panel_action(a);
        assert!(f.app.dialog.is_none(), "{a:?}");
        assert!(f.app.status.is_some(), "{a:?} says why");
    }
    assert_eq!(fs::read_dir(f.root.join("x")).unwrap().count(), 1);
    assert!(f.dst.join("own.txt").exists());
}

#[test]
fn a_list_can_only_be_copied_to_a_plain_local_folder() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    cursor_to(&mut f.app, 0, &rel(&["x", "a.txt"]));
    f.app.panels[1].location = Location::List(Arc::new(crate::feed::ListSession::new(
        f.dst.clone(),
        "q".into(),
        false,
        None,
    )));
    press(&mut f.app, KeyCode::F(5));
    assert!(f.app.dialog.is_none());
    assert!(f.app.status.is_some());
}

#[cfg(unix)]
#[test]
fn the_command_line_and_the_shell_work_in_the_folder_that_was_searched() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    assert_eq!(f.app.exit_cwd(), Some(f.root.as_path()));
    press(&mut f.app, KeyCode::Char(':'));
    type_str(&mut f.app, "ls");
    press(&mut f.app, KeyCode::Enter);
    let job = f.app.pending_shell.as_ref().expect("a command waits");
    assert_eq!(job.cwd, f.root);
}

#[test]
fn the_filter_sort_and_columns_work_on_the_list_as_on_a_folder() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    f.app.panels[0].set_filter("top");
    assert_eq!(keys(&f.app, 0), vec![rel(&["top.txt"])]);
    f.app.panels[0].set_filter("");
    f.app.panels[0].set_sort(crate::panel::Sort {
        key: crate::panel::SortKey::Size,
        reverse: false,
    });
    f.app.reload_both();
    settle(&mut f.app);
    assert!(f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].entries.len(), 4);
    // the extension of a name in a folder with a dot is the file's
    f.app.panels[0].select_same_extension(true);
    assert_eq!(f.app.panels[0].selected.len(), 4);
}

#[test]
fn nothing_is_left_of_the_list_in_a_second_search() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    find(&mut f.app, "top*");
    press(&mut f.app, KeyCode::Tab);
    settle(&mut f.app);
    assert_eq!(keys(&f.app, 0), vec![rel(&["top.txt"])]);
    press(&mut f.app, KeyCode::Esc);
    settle(&mut f.app);
    assert!(!f.app.panels[0].is_list());
    assert_eq!(f.app.panels[0].cwd, f.root);
    let _ = &f.tmp;
}

#[test]
fn a_list_of_found_files_takes_no_drop() {
    let mut f = fx();
    feed(&mut f, "*.txt");
    f.app.mono = super::job_window::fake_mono;
    f.app.dropped_files(vec![f.root.join("d")]);
    let start = Instant::now();
    while f.app.drop_is_checked() {
        f.app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "no answer");
    }
    assert!(f.app.dialog.is_none() && f.app.job.is_none());
    assert!(f.app.status.as_deref().unwrap().contains("목록"));
}

#[test]
fn esc_clears_the_filter_of_a_list_before_it_leaves_the_list() {
    let (_t, mut app) = same_names();
    press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    type_str(&mut app, "one");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.active_panel().filter(), Some("one"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.active_panel().filter(), None);
    assert!(app.active_panel().is_list(), "the whole list first");
    press(&mut app, KeyCode::Esc);
    settle(&mut app);
    assert!(!app.active_panel().is_list());
}

/// Not every terminal says that a key was let go: a quick second Esc still
/// leaves the list as ever, but not the one that has just cleared the filter.
#[test]
fn a_quick_second_esc_leaves_the_list_unless_the_first_cleared_its_filter() {
    use super::job_window::{advance, fake_mono};
    for (filter, left) in [(false, true), (true, false)] {
        let (_t, mut app) = same_names();
        app.mono = fake_mono;
        app.ask_guard = Duration::from_millis(400);
        advance(5_000);
        if filter {
            app.panels[0].set_filter("one");
        } else {
            app.panel_action(Action::Properties);
            assert!(app.props.open.is_some());
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.active_panel().is_list() && app.props.open.is_none());
        advance(300);
        press(&mut app, KeyCode::Esc);
        settle(&mut app);
        assert_eq!(!app.active_panel().is_list(), left, "filter: {filter}");
        advance(300);
        press(&mut app, KeyCode::Esc);
        settle(&mut app);
        assert!(!app.active_panel().is_list());
    }
}

/// Where the terminal tells a repeat from a press there is nothing to guess.
#[test]
fn an_esc_told_to_be_held_on_never_leaves_the_list() {
    let (_t, mut app) = same_names();
    app.panel_action(Action::Properties);
    press(&mut app, KeyCode::Esc);
    assert!(app.props.open.is_none());
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Esc, KeyEventKind::Repeat));
        settle(&mut app);
        assert!(app.active_panel().is_list());
    }
    press(&mut app, KeyCode::Esc);
    settle(&mut app);
    assert!(!app.active_panel().is_list());
}
