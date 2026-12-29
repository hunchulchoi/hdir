//! HDIR-516: F3 on a JSON or YAML file shows it as a tree that folds.

use super::*;

const DOC: &str = r#"{
  "name": "kim",
  "big": 12345678901234567890123,
  "deep": {"list": [1, 2, 3], "needle": "here", "c": null}
}
"#;

const YAML: &str = "# a comment\nkind: Pod\nspec:\n  image: &i nginx:1.10\n  run: |\n    a:\n    \tb\n  again: *i\n";

/// The viewer on `name`, holding `text`.
fn open(name: &str, text: &str) -> (TempDir, App) {
    open_with(name, text, |_| {})
}

fn open_with(name: &str, text: &str, set: impl FnOnce(&mut App)) -> (TempDir, App) {
    let (t, mut app) = fixture();
    fs::write(t.path().join(name), text).unwrap();
    set(&mut app);
    app.reload_panel(0, None);
    settle(&mut app);
    open_view(&mut app, name);
    settle_view(&mut app);
    (t, app)
}

fn text(app: &mut App) -> Vec<String> {
    draw_app(app, 100, 14)
        .iter()
        .map(|r| r.trim_end().to_string())
        .collect()
}

fn cursor_line(app: &App) -> String {
    let v = app.viewer.as_ref().unwrap().fold_view().expect("the tree");
    v.lines()[v.cursor()].trim().to_string()
}

#[test]
fn f3_on_json_shows_the_tree_and_big_j_the_source() {
    let (_t, mut app) = open("a.json", DOC);
    let rows = text(&mut app);
    assert!(
        rows[0].contains("a.json") && rows[0].contains("1/4"),
        "{rows:#?}"
    );
    assert!(rows[0].contains("접어 보기"), "{rows:#?}");
    assert_eq!(
        rows[1..6],
        [
            "[-] a.json:",
            "      name: \"kim\"",
            "      big: 12345678901234567890123",
            "  [+] deep: {3} list: [3], needle: \"here\", c: null",
            "",
        ]
    );
    assert!(
        rows[13].contains("J: 원문") && rows[13].contains("Enter"),
        "{rows:#?}"
    );
    press(&mut app, KeyCode::Char('J'));
    let rows = text(&mut app);
    assert_eq!(rows[2], "  \"name\": \"kim\",", "{rows:#?}");
    assert!(rows[13].contains("J: 접어 보기"), "{rows:#?}");
    // and back, where it was
    press(&mut app, KeyCode::Char('J'));
    assert_eq!(cursor_line(&app), "[-] a.json:");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
}

#[test]
fn the_keys_of_the_tree_work_and_the_others_say_so() {
    let (_t, mut app) = open("a.json", DOC);
    press(&mut app, KeyCode::End);
    assert!(cursor_line(&app).starts_with("[+] deep"));
    press(&mut app, KeyCode::Right);
    assert_eq!(cursor_line(&app), "[-] deep:");
    press(&mut app, KeyCode::Left);
    assert!(cursor_line(&app).starts_with("[+] deep"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(cursor_line(&app), "[-] deep:");
    press(&mut app, KeyCode::Down);
    assert_eq!(cursor_line(&app), "[+] list: [3] 1, 2, 3");
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Down);
    assert_eq!(cursor_line(&app), "- 1");
    press(&mut app, KeyCode::Char('-'));
    assert!(cursor_line(&app).starts_with("[+] deep"));
    // the filter is for lines
    press(&mut app, KeyCode::Char('f'));
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains('J')),
        "{:?}",
        app.status
    );
    assert!(!app.viewer.as_ref().unwrap().typing());
    app.status = None;
    press(&mut app, KeyCode::Char('n'));
    assert!(
        app.status.as_deref().is_some_and(|s| s.contains('/')),
        "{:?}",
        app.status
    );
}

#[test]
fn a_search_goes_into_what_is_shut_and_letters_are_letters_there() {
    let (_t, mut app) = open("a.json", DOC);
    press(&mut app, KeyCode::Char('/'));
    assert!(app.viewer.as_ref().unwrap().typing());
    // (each of them a key of its own otherwise)
    for c in "Jqy".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(text(&mut app)[13].contains("/Jqy"));
    for _ in 0..3 {
        press(&mut app, KeyCode::Backspace);
    }
    for c in "HERE".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(cursor_line(&app), "needle: \"here\"");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(cursor_line(&app), "needle: \"here\"");
}

#[test]
fn y_copies_the_node_under_the_cursor_as_json() {
    let (_t, mut app) = open("a.yaml", YAML);
    let rows = text(&mut app);
    assert_eq!(rows[2], "      kind: \"Pod\"", "{rows:#?}");
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::End);
    assert_eq!(cursor_line(&app), "again: \"nginx:1.10\"");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('y'));
    // (with the tab the viewer's lines show as spaces)
    let sent = String::from_utf8(app.osc_out.pop_back().unwrap()).unwrap();
    let want = crate::clipboard::base64(br#""a:\n\tb\n""#);
    assert!(sent.contains(&want), "{sent:?}");
    let said = app.status.clone().unwrap_or_default();
    assert!(said.contains("JSON"), "{said}");
    let rows = text(&mut app);
    assert!(rows[13].contains(&said), "{said}: {rows:#?}");
}

#[test]
fn what_cannot_be_read_shows_the_source_and_says_why() {
    for (name, body) in [
        ("a.json", "{\n  \"a\": 1,\n  oops\n}\n"),
        ("a.yml", "a: 1\nb: [1\nc: }\n"),
    ] {
        let (_t, mut app) = open(name, body);
        let rows = text(&mut app);
        assert!(
            rows[1].starts_with(body.lines().next().unwrap()),
            "{rows:#?}"
        );
        assert!(
            rows[13].contains("접어 보기 안 됨") && rows[13].contains("번째 줄"),
            "{rows:#?}"
        );
        assert!(app.viewer.as_ref().unwrap().fold_view().is_none());
    }
    // nothing to fold is nothing to tell
    let (_t, mut app) = open("a.yaml", "just a text\n");
    let rows = text(&mut app);
    assert!(
        rows[1] == "just a text" && !rows[13].contains("안 됨"),
        "{rows:#?}"
    );
}

#[test]
fn json_lines_and_other_files_open_as_before() {
    let lines = "{\"level\":\"info\",\"msg\":\"a\"}\n{\"level\":\"warn\",\"msg\":\"b\"}\n";
    let (_t, mut app) = open("log.json", lines);
    assert!(app.viewer.as_ref().unwrap().json_mode().is_some());
    assert!(!text(&mut app)[13].contains("안 됨"));
    let (_t, app) = open("a.txt", DOC);
    assert!(app.viewer.as_ref().unwrap().fold_view().is_none());
    // one line of JSON is one value, not a log
    let (_t, app) = open("one.json", "{\"level\":\"info\",\"msg\":\"a\"}\n");
    assert!(app.viewer.as_ref().unwrap().fold_view().is_some());
    assert!(app.viewer.as_ref().unwrap().json_mode().is_none());
}

#[test]
fn only_the_whole_file_makes_a_tree() {
    // cut at 4 MiB: the rest is not known
    let long = format!("[\"{}\"]", "x".repeat(4 << 20));
    let (_t, app) = open("a.json", &long);
    let v = app.viewer.as_ref().unwrap();
    assert!(v.fold_view().is_none());
    assert!(v.header().contains("잘림"), "{}", v.header());
    // more lines than the viewer keeps, but all of the text
    let many = format!("[\n{}0]", "0,\n".repeat(110_000));
    let (_t, mut app) = open("b.json", &many);
    let head = text(&mut app)[0].clone();
    assert!(
        head.contains("1/110002") && !head.contains("잘림"),
        "{head}"
    );
    press(&mut app, KeyCode::Char('J'));
    assert!(text(&mut app)[0].contains("잘림"));
}

#[test]
fn a_found_line_opens_in_the_source() {
    let (t, mut app) = fixture();
    let path = t.path().join("a.json");
    fs::write(&path, DOC).unwrap();
    app.view_path_at(path, 3, Some("big".into()), None);
    settle_view(&mut app);
    let v = app.viewer.as_ref().unwrap();
    assert!(v.fold_view().is_none(), "the line is one of the file's");
    assert!(v.marked_line().is_some_and(|l| l.contains("big")));
    press(&mut app, KeyCode::Char('J'));
    assert_eq!(cursor_line(&app), "[-] a.json:");
}

#[test]
fn the_leader_menu_drives_the_tree() {
    let (_t, mut app) = open("a.json", DOC);
    let menu = |app: &mut App, c: char| {
        press(app, KeyCode::Char('\\'));
        assert!(app.leader.is_some());
        press(app, KeyCode::Char(c));
    };
    menu(&mut app, 'b');
    assert!(cursor_line(&app).starts_with("[+] deep"));
    menu(&mut app, 't');
    assert_eq!(cursor_line(&app), "[-] a.json:");
    menu(&mut app, '/');
    assert!(app.viewer.as_ref().unwrap().typing());
    // the leader key is text there
    press(&mut app, KeyCode::Char('\\'));
    assert!(app.leader.is_none());
    press(&mut app, KeyCode::Esc);
    menu(&mut app, 'j');
    assert!(app.viewer.as_ref().unwrap().fold_view().is_none());
}

#[test]
fn vim_keys_move_in_the_tree() {
    let (_t, mut app) = open_with("a.json", DOC, |app| {
        app.settings.keymap = crate::keymap::Keymap::preset("vim").unwrap();
    });
    press(&mut app, KeyCode::Char('G'));
    press(&mut app, KeyCode::Char('l'));
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(cursor_line(&app), "[+] list: [3] 1, 2, 3");
    press(&mut app, KeyCode::Char('h'));
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(cursor_line(&app), "big: 12345678901234567890123");
}

#[cfg(unix)]
#[test]
fn f4_edits_the_file_and_the_tree_is_read_again() {
    let (_t, mut app) = open("a.json", DOC);
    app.editor_vars = (None, Some("vim".into()));
    app.editor_runner = Arc::new(|argv: &[std::ffi::OsString]| {
        fs::write(argv.last().unwrap(), "{\"new\": 1}").unwrap();
        Ok(())
    });
    press(&mut app, KeyCode::F(4));
    assert!(app.has_pending_edit());
    app.run_edit(|f| Ok(f()));
    let start = Instant::now();
    while !text(&mut app)[2].contains("new: 1") {
        assert!(start.elapsed() < Duration::from_secs(30), "not read again");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_secret_file_is_not_shown_as_a_tree_while_masked() {
    let (_t, mut app) = open("a.json", DOC);
    let v = app.viewer.as_mut().unwrap();
    v.env_secret = true;
    v.set_mask_env(true);
    assert!(v.fold_view().is_none());
    press(&mut app, KeyCode::Char('J'));
    assert!(app.viewer.as_ref().unwrap().fold_view().is_none());
}

#[test]
fn a_file_in_an_archive_folds_too() {
    use std::io::Write;
    let (t, mut app) = fixture();
    let zip = fs::File::create(t.path().join("z.zip")).unwrap();
    let mut zip = zip::ZipWriter::new(zip);
    let plain = zip::write::SimpleFileOptions::default();
    zip.start_file("a.json", plain).unwrap();
    zip.write_all(DOC.as_bytes()).unwrap();
    zip.finish().unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    cursor_to(&mut app, "z.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    open_view(&mut app, "a.json");
    settle_view(&mut app);
    assert_eq!(cursor_line(&app), "[-] a.json:");
}

#[test]
fn a_secret_file_is_not_even_read_as_a_tree() {
    let read = |name: &str, mask: bool| {
        let path = Path::new(name);
        let secret = crate::env_guard::is_secret_env_path(path);
        let got = crate::preview::with_text(|| crate::preview::classify(b"{\"a\": 1}", 8));
        let stop = std::sync::atomic::AtomicBool::new(false);
        ViewerLoaded::new(path, got, 0, (secret, mask), &stop)
    };
    let hidden = read(".env.json", true);
    assert!(hidden.env_secret && hidden.fold.is_none() && hidden.masked.is_some());
    assert!(matches!(read(".env.json", false).fold, Some(Ok(_))));
    assert!(matches!(read("a.json", true).fold, Some(Ok(_))));
}

#[test]
fn closing_it_while_it_is_read_tells_the_reader() {
    let (t, mut app) = fixture();
    fs::write(t.path().join("a.yaml"), "- a\n".repeat(10)).unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    open_view(&mut app, "a.yaml");
    let dropped = Arc::clone(&app.viewer_load.as_ref().unwrap().dropped);
    press(&mut app, KeyCode::Esc);
    assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn the_help_of_the_viewer_tells_its_keys() {
    let (_t, mut app) = open("a.json", DOC);
    press(&mut app, KeyCode::F(1));
    for c in "YAML".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let rows = draw_app(&mut app, 110, 40).join("\n");
    assert!(
        rows.contains("JSON 복사") && rows.contains("Enter"),
        "{rows}"
    );
}

#[test]
fn small_windows_do_not_panic() {
    let (_t, mut app) = open("a.json", DOC);
    for (w, h) in [(1, 1), (2, 2), (3, 3), (10, 1), (10, 2), (200, 60)] {
        draw_app(&mut app, w, h);
    }
}
