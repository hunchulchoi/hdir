//! HDIR-13: the F3 viewer.

use super::*;

#[test]
fn f3_opens_viewer_and_loads_text_on_the_worker() {
    let (t, mut app) = fixture();
    fs::write(t.path().join("f.txt"), "하나\ntwo\n\tthree\n").unwrap();
    open_view(&mut app, "f.txt");
    let v = app.viewer.as_ref().unwrap();
    assert_eq!(v.path.file_name().unwrap(), "f.txt");
    assert_eq!(v.content, crate::viewer::Content::Loading);
    assert!(app.task.is_none(), "own slot, not the shared BgTask");
    assert!(app.viewer_load.is_some(), "load runs on a worker");
    settle_view(&mut app);
    match &app.viewer.as_ref().unwrap().content {
        crate::viewer::Content::Text { lines, truncated } => {
            assert_eq!(lines[..2], ["하나", "two"]);
            assert!(!truncated);
        }
        c => panic!("{c:?}"),
    }
    let rows = draw_app(&mut app, 60, 10);
    assert!(
        rows[0].contains("f.txt") && rows[0].contains("1/3"),
        "{rows:?}"
    );
    assert!(rows[1].starts_with("하나"));
}

#[test]
fn f3_on_dir_or_parent_says_that_it_wants_a_file() {
    let (_t, mut app) = fixture();
    for name in ["..", "adir"] {
        app.status = None;
        open_view(&mut app, name);
        assert!(app.viewer.is_none() && app.task.is_none(), "{name}");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.starts_with("파일에 커서를"), "{name}: {said}");
    }
}

#[test]
fn viewer_swallows_panel_keys_and_closes_with_q_esc_f3_f10() {
    for close in [
        KeyCode::Char('q'),
        KeyCode::Esc,
        KeyCode::F(3),
        KeyCode::F(10),
    ] {
        let (_t, mut app) = fixture();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.active, 0, "Tab goes to the viewer, not the panels");
        press(&mut app, close);
        assert!(app.viewer.is_none() && app.running, "{close:?}");
    }
}

#[test]
fn viewer_scrolls_searches_and_hscrolls_through_the_keymap() {
    let (t, mut app) = fixture();
    let body: String = (0..50).map(|i| format!("line{i}\n")).collect();
    fs::write(t.path().join("f.txt"), body).unwrap();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    draw_app(&mut app, 40, 12); // 10 body rows
    press(&mut app, KeyCode::PageDown);
    assert_eq!(app.viewer.as_ref().unwrap().scroll, 10);
    press(&mut app, KeyCode::End);
    assert_eq!(app.viewer.as_ref().unwrap().scroll, 40);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char('/'));
    for c in "line1".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let rows = draw_app(&mut app, 40, 12);
    assert!(rows[11].contains("/line1"), "{:?}", rows[11]);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.viewer.as_ref().unwrap().match_line, Some(1));
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.viewer.as_ref().unwrap().match_line, Some(10));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    assert!(app.viewer.is_some());
}

#[test]
fn typing_q_in_search_input_does_not_close_the_viewer() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('q'));
    assert!(app.viewer.is_some());
    assert_eq!(app.viewer.as_ref().unwrap().input.as_deref(), Some("q"));
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_some(), "Esc only closes the input line");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
}

#[test]
fn why_a_key_does_nothing_is_said_in_the_viewer_until_the_next_key() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    // (what was said before does not hide it)
    for c in "/nowhere".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert!(draw_app(&mut app, 80, 8)[7].contains("찾을 수 없음"));
    press(&mut app, KeyCode::Char('m'));
    let foot = draw_app(&mut app, 80, 8)[7].clone();
    assert!(foot.contains("Markdown 파일이 아님"), "{foot}");
    press(&mut app, KeyCode::Down);
    let foot = draw_app(&mut app, 80, 8)[7].clone();
    assert!(
        !foot.contains("Markdown") && foot.contains("닫기"),
        "{foot}"
    );
}

#[test]
fn a_message_that_came_meanwhile_is_seen_there_and_is_still_there_after_it() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    app.status = Some("a job ended".into());
    assert!(draw_app(&mut app, 80, 8)[7].contains("a job ended"));
    press(&mut app, KeyCode::Down);
    assert!(!draw_app(&mut app, 80, 8)[7].contains("a job ended"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.status.as_deref(), Some("a job ended"));
    // a newer one is not covered by it
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    app.status = Some("old".into());
    press(&mut app, KeyCode::Down);
    app.status = Some("new".into());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.status.as_deref(), Some("new"));
}

#[test]
fn closing_the_viewer_while_loading_drops_the_result() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    press(&mut app, KeyCode::Char('q'));
    assert!(app.viewer.is_none());
    settle_view(&mut app);
    assert!(app.viewer.is_none());
}

#[test]
fn binary_file_shows_kind_and_size_summary() {
    let (t, mut app) = fixture();
    // (a PNG is shown as a picture: see picture_tests)
    let mut bytes = b"\x7fELF".to_vec();
    bytes.extend_from_slice(&[0u8; 2000]);
    fs::write(t.path().join("f.txt"), &bytes).unwrap();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    let rows = draw_app(&mut app, 60, 8);
    assert!(rows.join("").contains("바이너리 파일 (ELF"), "{rows:?}");
}

#[test]
fn viewer_uses_the_larger_cap_and_marks_truncation() {
    let (t, mut app) = fixture();
    let many: String = (0..120_000).map(|_| "x\n").collect();
    fs::write(t.path().join("f.txt"), many).unwrap();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    match &app.viewer.as_ref().unwrap().content {
        crate::viewer::Content::Text { lines, truncated } => {
            assert_eq!(lines.len(), 100_000);
            assert!(truncated);
        }
        c => panic!("{c:?}"),
    }
    let rows = draw_app(&mut app, 70, 6);
    assert!(
        rows[0].contains("잘림") && rows[0].contains("/100000"),
        "{:?}",
        rows[0]
    );
}

/// Loader that blocks on `f.txt` until the returned guard is dropped.
fn gate_viewer_loader(app: &mut App) -> (Arc<Mutex<()>>, Arc<Mutex<Vec<String>>>) {
    let gate = Arc::new(Mutex::new(()));
    let g = Arc::clone(&gate);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let c = Arc::clone(&calls);
    app.viewer_loader = Arc::new(move |p: &std::path::Path| {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        c.lock().unwrap().push(name.clone());
        if name == "f.txt" {
            drop(g.lock().unwrap());
        }
        Preview::Text {
            lines: vec![format!("loaded {name}")],
            truncated: false,
        }
    });
    (gate, calls)
}

#[test]
fn closing_a_slow_viewer_load_frees_other_tasks_at_once() {
    let (t, mut app) = fixture();
    let (gate, _calls) = gate_viewer_loader(&mut app);
    let guard = gate.lock().unwrap();
    open_view(&mut app, "f.txt");
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
    press(&mut app, KeyCode::F(7));
    assert!(app.dialog.is_some(), "mkdir dialog opens: {:?}", app.status);
    assert_ne!(app.status.as_deref(), Some("작업 진행 중"));
    type_str(&mut app, "newdir");
    press(&mut app, KeyCode::Enter);
    wait_idle(&mut app);
    assert!(t.path().join("newdir").is_dir());
    drop(guard);
    std::thread::sleep(Duration::from_millis(30));
    app.tick();
    assert!(app.viewer.is_none(), "late result is ignored");
}

#[test]
fn a_late_result_of_an_abandoned_load_never_reaches_a_newer_viewer() {
    let (t, mut app) = fixture();
    fs::write(t.path().join("other.txt"), "x").unwrap();
    app.reload_panel(0, None);
    settle(&mut app);
    let (gate, _calls) = gate_viewer_loader(&mut app);
    let guard = gate.lock().unwrap();
    open_view(&mut app, "f.txt");
    press(&mut app, KeyCode::Esc);
    open_view(&mut app, "other.txt");
    settle_view(&mut app);
    assert_eq!(text_of(app.viewer.as_ref().unwrap()), "loaded other.txt");
    drop(guard);
    std::thread::sleep(Duration::from_millis(30));
    app.tick();
    assert_eq!(text_of(app.viewer.as_ref().unwrap()), "loaded other.txt");
}

#[test]
fn viewer_opens_even_while_another_task_runs() {
    let (_t, mut app) = fixture();
    app.reload_config();
    open_view(&mut app, "f.txt");
    assert!(app.viewer.is_some());
    settle_view(&mut app);
    assert!(matches!(
        app.viewer.as_ref().unwrap().content,
        crate::viewer::Content::Text { .. }
    ));
}

#[test]
fn f1_in_viewer_shows_viewer_help_over_it_and_esc_returns() {
    let (_t, mut app) = fixture();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    press(&mut app, KeyCode::F(1));
    let scr = app.screen.as_ref().expect("help opened");
    let all = scr.lines.join("\n");
    assert!(all.contains("[뷰어 / 도움말]"), "{all}");
    assert!(!all.contains("[패널") && !all.contains("[휴지통]"), "{all}");
    let rows = draw_app(&mut app, 80, 20);
    assert!(rows.join("").contains("뷰어 / 도움말"), "{rows:?}");
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none());
    assert!(app.viewer.is_some(), "back in the viewer");
}

#[cfg(unix)]
#[test]
fn f4_in_viewer_edits_the_viewed_file_then_reloads_the_view() {
    let (t, mut app) = fixture();
    let log = Log::default();
    let l = Arc::clone(&log);
    app.editor_runner = Arc::new(move |argv: &[OsString]| {
        let path = std::path::PathBuf::from(argv.last().unwrap());
        l.lock().unwrap().push(path.to_string_lossy().into_owned());
        fs::write(path, "edited body").unwrap();
        Ok(())
    });
    app.editor_vars = (None, Some("vim".into()));
    fs::write(t.path().join("f.txt"), "old body").unwrap();
    open_view(&mut app, "f.txt");
    settle_view(&mut app);
    assert_eq!(text_of(app.viewer.as_ref().unwrap()), "old body");
    press(&mut app, KeyCode::F(4));
    assert!(app.has_pending_edit());
    assert!(app.viewer.is_some());
    run_logged(&mut app, &log);
    assert!(log.lock().unwrap().iter().any(|e| e.ends_with("/f.txt")));
    let start = Instant::now();
    while text_of(app.viewer.as_ref().unwrap()) != "edited body" {
        app.tick();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "view not reloaded"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
