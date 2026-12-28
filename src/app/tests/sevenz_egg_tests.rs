//! HDIR-463: `.7z` and `.egg` through the app. Everything is in temp folders.

use super::job_window::fake_mono;
use super::*;
use crate::i18n::{Lang, with_lang};

fn egg_bytes() -> &'static [u8] {
    include_bytes!("../../../tests/fixtures/archives/plain.egg")
}

/// `whole` as a set of two volumes.
fn split(whole: &[u8]) -> [Vec<u8>; 2] {
    let end = 0x08E2_8222u32.to_le_bytes();
    let body = &whole[18..];
    let (one, two) = body.split_at(body.len() / 2);
    let volume = |id: u32, prev: u32, next: u32, part: &[u8]| {
        [
            &whole[..6],
            &id.to_le_bytes(),
            &[0; 4],
            &0x24F5_A262u32.to_le_bytes(),
            &[0, 8, 0],
            &prev.to_le_bytes(),
            &next.to_le_bytes(),
            &end,
            part,
        ]
        .concat()
    };
    [volume(1, 0, 2, one), volume(2, 1, 0, two)]
}

/// Left: `s.7z` (of `한 글.txt`), `set.vol1.egg`, `set.vol2.egg` and
/// `a.egg`. Right: an empty folder.
fn env() -> (TempDir, App, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    let inner = tmp.path().join("한 글.txt");
    fs::write(&inner, "seven").unwrap();
    crate::archive_io::create_archive(
        &src.join("s.7z"),
        &[inner],
        crate::archive::Kind::SevenZ,
        false,
        &std::sync::atomic::AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap();
    let [one, two] = split(egg_bytes());
    fs::write(src.join("set.vol1.egg"), one).unwrap();
    fs::write(src.join("set.vol2.egg"), two).unwrap();
    fs::write(src.join("a.egg"), egg_bytes()).unwrap();
    let mut app = App::new(src, dst);
    app.mono = fake_mono;
    let (src, dst) = (app.panels[0].cwd.clone(), app.panels[1].cwd.clone());
    (tmp, app, src, dst)
}

fn value(app: &App) -> PathBuf {
    match &app.dialog {
        Some((Dialog::Input { value, .. }, _)) => PathBuf::from(value),
        d => panic!("no input: {d:?} {:?}", app.status),
    }
}

fn unpack(app: &mut App) {
    app.panel_action(Action::from_name("unpack").expect("unpack"));
}

fn all_done(app: &mut App) {
    let start = Instant::now();
    while app.job.is_some() {
        wait_job(app);
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(30));
    }
    settle(app);
}

fn entries(app: &App) -> Vec<String> {
    app.panels[0]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

#[test]
fn enter_opens_a_7z_and_an_egg_like_a_folder() {
    for (archive, inside) in [
        ("s.7z", "한 글.txt"),
        ("a.egg", "numbers.txt"),
        ("set.vol2.egg", "numbers.txt"),
    ] {
        let (_t, mut app, ..) = env();
        cursor_to(&mut app, archive);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert!(app.active_panel().location.is_archive(), "{archive}");
        assert!(
            entries(&app).contains(&inside.to_string()),
            "{archive}: {:?} {:?}",
            entries(&app),
            app.status
        );
    }
}

#[test]
fn f3_shows_a_file_of_a_7z() {
    let (_t, mut app, ..) = env();
    cursor_to(&mut app, "s.7z");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "한 글.txt");
    let session = match &app.active_panel().location {
        Location::Archive(s) => Arc::clone(s),
        _ => panic!("not in the archive"),
    };
    let out = tempfile::tempdir().unwrap();
    let head = out.path().join("h");
    crate::archive_io::extract_head(&session.path, session.kind, 0, 100, &head).unwrap();
    assert_eq!(fs::read_to_string(head).unwrap(), "seven");
}

#[test]
fn the_folder_suggested_for_a_volume_is_the_sets() {
    let (_t, mut app, _src, dst) = env();
    cursor_to(&mut app, "set.vol2.egg");
    unpack(&mut app);
    assert_eq!(value(&app), dst.join("set"));
    press(&mut app, KeyCode::Enter);
    all_done(&mut app);
    assert!(dst.join("set/numbers.txt").is_file(), "{:?}", app.status);
}

#[test]
fn volumes_of_one_set_chosen_together_are_unpacked_once() {
    let (_t, mut app, _src, dst) = env();
    let chosen = ["set.vol1.egg", "set.vol2.egg", "s.7z"];
    app.panels[0]
        .selected
        .extend(chosen.iter().map(OsString::from));
    unpack(&mut app);
    press(&mut app, KeyCode::Enter);
    all_done(&mut app);
    let mut made: Vec<String> = fs::read_dir(&dst)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    made.sort();
    assert_eq!(made, ["s", "set"], "{:?}", app.status);
    assert!(dst.join("s/한 글.txt").is_file());
}

fn typed_to_pack(app: &mut App, src: &Path, name: &str) {
    cursor_to(app, "a.egg");
    app.dialog = Some((
        Dialog::input("pack", "to", name),
        PendingAction::Pack {
            sources: vec![src.join("a.egg")],
            dest_dir: src.to_path_buf(),
        },
    ));
    press(app, KeyCode::Enter);
}

#[test]
fn the_pack_form_makes_7z_and_says_that_egg_is_only_opened() {
    for (lang, said) in [
        (Lang::Ko, "EGG는 풀기만 됨"),
        (Lang::En, "EGG archives can only be opened"),
    ] {
        with_lang(lang, || {
            let (_t, mut app, src, _dst) = env();
            typed_to_pack(&mut app, &src, "new.egg");
            assert_eq!(app.status.as_deref(), Some(said));
            assert!(app.pack.is_none() && !src.join("new.egg").exists());
        });
    }
    let (_t, mut app, src, _dst) = env();
    typed_to_pack(&mut app, &src, "new.7z");
    let start = Instant::now();
    while app.pack.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30));
        app.tick_pack();
        std::thread::sleep(Duration::from_millis(2));
    }
    let idx =
        crate::archive_io::read_index(&src.join("new.7z"), crate::archive::Kind::SevenZ, false, 9);
    assert_eq!(idx.unwrap().seen, 1);
}

#[test]
fn the_texts_name_the_formats() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, src, _dst) = env();
        fs::write(src.join("note"), "n").unwrap();
        app.panels[0].reload();
        cursor_to(&mut app, "note");
        unpack(&mut app);
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains(".7z .egg"), "{said}");
        app.panel_action(Action::Pack);
        match &app.dialog {
            Some((Dialog::Input { title, .. }, _)) => assert!(title.contains(".7z"), "{title}"),
            d => panic!("{d:?}"),
        }
    });
}
