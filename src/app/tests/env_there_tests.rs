//! HDIR-536: the `.env` window is for a folder that has such a file.

use super::*;
use crate::i18n::{Lang, with_lang};

/// Both panels in a folder with `files`, the hidden ones not shown.
fn in_folder(files: &[&str]) -> (TempDir, App) {
    let t = tempfile::tempdir().unwrap();
    for name in files {
        fs::write(t.path().join(name), "A=1\n").unwrap();
    }
    let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
    app.panels[0].show_hidden = false;
    again(&mut app);
    (t, app)
}

fn again(app: &mut App) {
    app.reload_panel(0, None);
    settle(app);
}

fn why(app: &App) -> Option<String> {
    app.why_not(Context::Panel, Action::Env)
}

#[test]
fn without_a_file_the_key_says_so_and_opens_nothing() {
    for (lang, want) in [
        (Lang::Ko, "이 폴더에 .env 파일이 없음"),
        (Lang::En, "No .env file in this folder"),
    ] {
        with_lang(lang, || {
            let (_t, mut app) = in_folder(&["env", "a.environment", "x.txt"]);
            let said = why(&app).expect("a reason");
            assert!(said.contains(want), "{said}");
            app.panel_action(Action::Env);
            assert!(app.env.is_none());
            assert_eq!(app.status.as_ref(), Some(&said));
        });
    }
}

/// Also one that the panel does not show.
#[test]
fn every_kind_of_env_file_is_enough() {
    for name in [".env", ".env.local", ".envrc", ".env.example", "prod.env"] {
        for shown in [false, true] {
            let (_t, mut app) = in_folder(&[name, "x.txt"]);
            app.panels[0].show_hidden = shown;
            again(&mut app);
            assert_eq!(why(&app), None, "{name}, shown: {shown}");
            app.panel_action(Action::Env);
            assert!(app.env.is_some(), "{name}, shown: {shown}");
        }
    }
}

/// `.env` is the usual name of a Python environment as well.
#[test]
fn a_folder_of_that_name_is_no_file() {
    for shown in [false, true] {
        let (t, mut app) = in_folder(&[]);
        fs::create_dir(t.path().join(".env")).unwrap();
        app.panels[0].show_hidden = shown;
        again(&mut app);
        assert!(why(&app).is_some(), "shown: {shown}");
        // beside a file it does not matter
        fs::write(t.path().join(".env.local"), "").unwrap();
        again(&mut app);
        assert_eq!(why(&app), None, "shown: {shown}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_counts_as_what_it_leads_to() {
    use std::os::unix::fs::symlink;
    let (t, mut app) = in_folder(&["secrets"]);
    symlink(t.path().join("nowhere"), t.path().join(".env")).unwrap();
    again(&mut app);
    assert!(why(&app).is_some(), "it leads nowhere");
    symlink(t.path().join("secrets"), t.path().join(".env.local")).unwrap();
    again(&mut app);
    assert_eq!(why(&app), None);
}

#[test]
fn it_follows_the_panel_from_folder_to_folder() {
    let (t, mut app) = in_folder(&[".env"]);
    let sub = t.path().join("sub");
    fs::create_dir(&sub).unwrap();
    assert_eq!(why(&app), None);
    app.go_local_dir(0, sub.clone());
    settle(&mut app);
    assert!(why(&app).is_some());
    // the other panel has its own answer
    app.active = 1;
    app.reload_panel(1, None);
    settle(&mut app);
    assert_eq!(why(&app), None);
    app.active = 0;
    fs::write(sub.join(".env"), "").unwrap();
    again(&mut app);
    assert_eq!(why(&app), None, "one made meanwhile");
    // read at once, without a worker
    fs::remove_file(t.path().join(".env")).unwrap();
    assert!(app.panels[0].go_parent());
    assert!(why(&app).is_some());
}

/// A folder that is still being read has no answer yet: the window says it.
#[test]
fn nothing_is_claimed_before_the_folder_was_read() {
    let (_t, mut app) = in_folder(&[]);
    app.panels[0].set_location(Location::Local, PathBuf::from("/somewhere"));
    assert_eq!(why(&app), None);
}

/// The file went away under an open window: its key still closes it.
#[test]
fn an_open_window_closes_where_the_file_is_gone() {
    let (t, mut app) = in_folder(&[".env"]);
    app.panel_action(Action::Env);
    assert!(app.env.is_some());
    fs::remove_file(t.path().join(".env")).unwrap();
    again(&mut app);
    assert_eq!(app.panels[0].env_file, Some(false));
    assert_eq!(why(&app), None);
    app.panel_action(Action::Env);
    assert!(app.env.is_none());
    assert!(why(&app).is_some());
}

#[test]
fn the_leader_menu_shows_it_dim() {
    with_lang(Lang::Ko, || {
        for (files, dim) in [(&["x.txt"][..], true), (&[".env"][..], false)] {
            let (_t, app) = in_folder(files);
            let why = app.why_not_cmd(Context::Panel, crate::leader::Cmd::Action(Action::Env));
            assert_eq!(why.is_some(), dim, "{files:?}");
        }
    });
}

/// A file that came by another program, where nobody watches the folder (a
/// network drive): the key that was refused has the folder read again.
#[test]
fn a_file_made_elsewhere_is_there_at_the_next_press() {
    for way in [App::toggle_env, |app: &mut App| {
        app.panel_action(Action::Env)
    }] {
        let (t, mut app) = in_folder(&["x.txt"]);
        app.panels[0].selected.insert("x.txt".into());
        fs::write(t.path().join(".env"), "A=1\n").unwrap();
        way(&mut app);
        let said = app.status.clone().expect("a reason");
        assert!(said.contains(".env") && app.env.is_none(), "{said}");
        settle(&mut app);
        // (the reason stays to be read, and so does what was selected)
        assert_eq!(app.status, Some(said));
        assert_eq!(app.panels[0].selected.len(), 1);
        way(&mut app);
        assert!(app.env.is_some());
    }
}

/// A list of found files has none: what was read says nothing of it.
#[test]
fn nothing_is_claimed_of_a_list_of_found_files() {
    let (t, mut app) = in_folder(&["x.txt"]);
    assert_eq!(app.panels[0].env_file, Some(false));
    let found = crate::feed::ListSession::new(t.path().into(), "*".into(), false, None);
    app.panels[0].feed_list(Arc::new(found), Vec::new());
    assert_eq!(app.panels[0].env_file, None);
}
