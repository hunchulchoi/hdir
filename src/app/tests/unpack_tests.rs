//! HDIR-435: an archive unpacked in one go. Everything is in a temp folder.

use super::job_window::fake_mono;
use super::*;
use crate::i18n::{Lang, with_lang};
use std::io::Write;

fn zip_at(path: &Path, names: &[&str]) {
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    for name in names {
        w.start_file(*name, o).unwrap();
        w.write_all(b"12345").unwrap();
    }
    w.finish().unwrap();
}

/// Left: `a.zip` (`a/x`), `a.tar.gz` (`y`), `note.txt` and a folder
/// `x.zip`. Right: an empty folder.
fn env() -> (TempDir, App, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    zip_at(&src.join("a.zip"), &["a/x"]);
    let gz = flate2::write::GzEncoder::new(
        fs::File::create(src.join("a.tar.gz")).unwrap(),
        flate2::Compression::fast(),
    );
    let mut w = tar::Builder::new(gz);
    let mut h = tar::Header::new_gnu();
    h.set_size(1);
    h.set_mode(0o644);
    h.set_cksum();
    w.append_data(&mut h, "y", &b"1"[..]).unwrap();
    w.into_inner().unwrap().finish().unwrap();
    fs::write(src.join("note.txt"), "n").unwrap();
    fs::create_dir(src.join("x.zip")).unwrap();
    let mut app = App::new(src, dst);
    app.mono = fake_mono;
    // (as the panels spell them)
    let (src, dst) = (app.panels[0].cwd.clone(), app.panels[1].cwd.clone());
    (tmp, app, src, dst)
}

fn unpack() -> Action {
    Action::from_name("unpack").expect("unpack")
}

fn select(app: &mut App, names: &[&str]) {
    let selected = &mut app.active_panel_mut().selected;
    selected.extend(names.iter().map(OsString::from));
}

/// The title, the text above the field and its value.
fn input(app: &App) -> (String, String, String) {
    match &app.dialog {
        Some((
            Dialog::Input {
                title,
                prompt,
                value,
                ..
            },
            _,
        )) => (title.clone(), prompt.clone(), value.clone()),
        d => panic!("no input: {d:?} {:?}", app.status),
    }
}

fn value(app: &App) -> PathBuf {
    PathBuf::from(input(app).2)
}

fn refused(app: &mut App) -> String {
    app.status = None;
    app.panel_action(unpack());
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    app.status.clone().unwrap_or_default()
}

fn finish(app: &mut App) {
    wait_job(app);
    settle(app);
}

fn listed(app: &App, side: usize) -> Vec<String> {
    app.panels[side]
        .entries
        .iter()
        .map(|e| e.name.clone())
        .collect()
}

#[test]
fn one_archive_is_asked_for_a_folder_of_its_name_beside() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _src, dst) = env();
        cursor_to(&mut app, "a.zip");
        app.panel_action(unpack());
        let (title, prompt, _) = input(&app);
        assert_eq!(title, "압축 풀기");
        assert_eq!(prompt, "이 폴더에 풀기 (없으면 만듦):");
        assert_eq!(value(&app), dst.join("a"));
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none() && app.job.is_none());
        assert!(!dst.join("a").exists());
        press(&mut app, KeyCode::Char('x'));
        cursor_to(&mut app, "a.zip");
        app.panel_action(unpack());
        press(&mut app, KeyCode::Enter);
        finish(&mut app);
        assert!(dst.join("a/x").is_file(), "{:?}", app.status);
        // it says where, for the folder may be in no panel
        let to = ui::tail_width(&crate::platform::shown(&dst.join("a")), 40);
        let said = format!("압축 풀기 완료: 1개 → {to}");
        assert_eq!(app.status.as_deref(), Some(said.as_str()));
        assert!(listed(&app, 1).contains(&"a".into()), "read again");
    });
    with_lang(Lang::En, || {
        let (_t, mut app, ..) = env();
        cursor_to(&mut app, "a.zip");
        app.panel_action(unpack());
        let (title, prompt, _) = input(&app);
        assert_eq!(title, "Unpack");
        assert_eq!(prompt, "Into this folder (made when missing):");
    });
}

#[test]
fn a_name_the_panel_shows_is_not_suggested() {
    let (_t, mut app, _src, dst) = env();
    fs::create_dir(dst.join("A")).unwrap();
    fs::write(dst.join("a (2)"), "").unwrap();
    app.panels[1].reload();
    cursor_to(&mut app, "a.zip");
    app.panel_action(unpack());
    assert_eq!(value(&app), dst.join("a (3)"));
}

#[test]
fn the_other_panel_is_taken_only_as_a_plain_local_folder() {
    for other in ["server", "list", "archive", "trash"] {
        let (_t, mut app, src, dst) = env();
        match other {
            "server" => super::why_not::server(&mut app, 1, true),
            "list" => {
                let list = crate::feed::ListSession::new(dst, "*".into(), false, None);
                app.panels[1].location = Location::List(Arc::new(list));
            }
            "archive" => {
                let session = crate::archive_io::ArchiveSession::new(
                    src.join("a.zip"),
                    crate::archive::Kind::Zip,
                );
                app.panels[1].location = Location::Archive(Arc::new(session));
            }
            _ => app.trash_views[1] = Some(crate::trash::TrashView::new(src.clone())),
        }
        cursor_to(&mut app, "a.zip");
        app.panel_action(unpack());
        assert_eq!(value(&app), src.join("a"), "{other}");
    }
}

#[test]
fn several_archives_get_a_folder_and_a_job_each() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, _src, dst) = env();
        select(&mut app, &["a.zip", "a.tar.gz"]);
        app.panel_action(unpack());
        let (_, prompt, _) = input(&app);
        assert_eq!(prompt, "이 폴더 아래에 하나씩 폴더를 만들어 풀기:");
        assert_eq!(value(&app), dst);
        press(&mut app, KeyCode::Enter);
        assert!(app.job.is_some());
        assert!(app.status.as_deref().unwrap().contains("대기열"), "queued");
        let start = Instant::now();
        while app.job.is_some() {
            wait_job(&mut app);
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(30));
        }
        settle(&mut app);
        // (`a.tar.gz` sorts first, `a.zip` gets the number and is peeled)
        assert!(dst.join("a/y").is_file());
        assert!(dst.join("a (2)/x").is_file());
        assert!(app.panels[0].selected.is_empty());
        assert!(listed(&app, 1).contains(&"a (2)".into()));
    });
}

#[test]
fn what_is_typed_is_resolved_against_the_suggested_folder() {
    let (_t, mut app, _src, dst) = env();
    cursor_to(&mut app, "a.zip");
    app.panel_action(unpack());
    for _ in 0..input(&app).2.chars().count() {
        press(&mut app, KeyCode::Backspace);
    }
    press(&mut app, KeyCode::Enter);
    assert!(
        app.dialog.is_some() && app.job.is_none(),
        "empty: still asked"
    );
    type_str(&mut app, "  ");
    press(&mut app, KeyCode::Enter);
    assert!(app.job.is_none() && app.status.is_some(), "nothing typed");
    cursor_to(&mut app, "a.zip");
    app.panel_action(unpack());
    for _ in 0..input(&app).2.chars().count() {
        press(&mut app, KeyCode::Backspace);
    }
    type_str(&mut app, "새 폴더's");
    press(&mut app, KeyCode::Enter);
    finish(&mut app);
    assert!(dst.join("새 폴더's/x").is_file(), "{:?}", app.status);
}

#[test]
fn a_failed_unpack_keeps_the_selection() {
    let (_t, mut app, src, _dst) = env();
    fs::write(src.join("bad.zip"), "not a zip").unwrap();
    app.panels[0].reload();
    select(&mut app, &["bad.zip"]);
    app.panel_action(unpack());
    press(&mut app, KeyCode::Enter);
    finish(&mut app);
    assert!(app.panels[0].selected.contains(&OsString::from("bad.zip")));
}

#[test]
fn what_is_not_an_archive_of_this_computer_is_refused_with_its_reason() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, ..) = env();
        let not = |n: &str| format!("압축 파일이 아님: {n} (.zip .tar .tar.gz .tgz .7z .egg만)");
        cursor_to(&mut app, "note.txt");
        assert_eq!(refused(&mut app), not("note.txt"));
        cursor_to(&mut app, "x.zip");
        assert_eq!(refused(&mut app), not("x.zip"), "a folder");
        // not even the others are unpacked
        select(&mut app, &["a.zip", "note.txt"]);
        assert_eq!(refused(&mut app), not("note.txt"));
        app.panels[0].selected.clear();
        cursor_to(&mut app, "..");
        assert!(refused(&mut app).starts_with("고른 항목이 없음"));
        cursor_to(&mut app, "a.zip");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert!(app.active_panel().location.is_archive());
        assert_eq!(refused(&mut app), "압축 파일 안에서는 지원하지 않음");
        super::why_not::server(&mut app, 0, true);
        assert_eq!(
            refused(&mut app),
            "서버의 압축 파일은 아직 풀 수 없음 (이 컴퓨터의 파일만)"
        );
    });
}

#[test]
fn a_found_list_unpacks_the_real_file() {
    let (_t, mut app, src, dst) = env();
    let list = crate::feed::ListSession::new(src.clone(), "*.zip".into(), false, None);
    app.panels[0].location = Location::List(Arc::new(list));
    app.panels[0].entries.retain(|e| e.name == "a.zip");
    cursor_to(&mut app, "a.zip");
    app.panel_action(unpack());
    assert_eq!(value(&app), dst.join("a"));
}

fn lines(app: &mut App) -> Vec<String> {
    press(app, KeyCode::Char('|'));
    let items = app.menu.as_ref().expect("a menu").menu.items.clone();
    press(app, KeyCode::Esc);
    items
}

fn lists_unpack(app: &mut App) -> bool {
    let items = lines(app);
    let at = items.iter().position(|l| l.starts_with("압축 풀기"));
    if let Some(at) = at {
        assert!(items[at - 1].starts_with("압축"), "after pack: {items:?}");
    }
    at.is_some()
}

#[test]
fn the_file_menu_lists_it_for_archives_only() {
    with_lang(Lang::Ko, || {
        let (_t, mut app, ..) = env();
        for (name, has) in [
            ("a.zip", true),
            ("a.tar.gz", true),
            ("note.txt", false),
            ("x.zip", false),
        ] {
            cursor_to(&mut app, name);
            assert_eq!(lists_unpack(&mut app), has, "{name}");
        }
        select(&mut app, &["a.zip", "a.tar.gz"]);
        assert!(lists_unpack(&mut app), "all of them archives");
        select(&mut app, &["note.txt"]);
        assert!(!lists_unpack(&mut app), "one of them is not");
        app.panels[0].selected.clear();
        super::why_not::server(&mut app, 0, true);
        cursor_to(&mut app, "a.zip");
        assert!(!lists_unpack(&mut app), "on a server");
    });
}

#[test]
fn the_leader_menu_has_it_beside_pack() {
    for preset in ["mdir", "vim"] {
        let (_t, mut app, _src, dst) = env();
        app.settings.leader =
            crate::leader::Leader::for_preset(crate::keymap::Preset::of(Some(preset)));
        cursor_to(&mut app, "a.zip");
        type_str(&mut app, "\\xP");
        assert_eq!(value(&app), dst.join("a"), "{preset}");
    }
}
