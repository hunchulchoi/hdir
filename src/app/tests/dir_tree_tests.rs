//! HDIR-97/165: the directory tree, expand all and collapse all.

use super::*;

#[test]
fn tree_reads_run_at_most_four_at_once_and_all_finish() {
    let (t, mut app) = fixture();
    let mut deep = t.path().to_path_buf();
    for i in 0..8 {
        deep = deep.join(format!("d{i}"));
    }
    fs::create_dir_all(&deep).unwrap();
    app.panels[0] = Panel::new(&deep);
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let (now, max) = (
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    );
    let (g, n, m) = (Arc::clone(&gate), Arc::clone(&now), Arc::clone(&max));
    app.tree_reader = Arc::new(move |_p: &Path, _h: bool| {
        let k = n.fetch_add(1, Ordering::SeqCst) + 1;
        m.fetch_max(k, Ordering::SeqCst);
        drop(g.lock().unwrap());
        n.fetch_sub(1, Ordering::SeqCst);
        Ok(Vec::new())
    });
    alt_f10(&mut app);
    std::thread::sleep(Duration::from_millis(50));
    app.tick();
    assert!(max.load(Ordering::SeqCst) <= TREE_READERS);
    assert!(!app.tree_queue.is_empty(), "the rest wait");
    drop(held);
    settle_tree(&mut app);
    assert!(max.load(Ordering::SeqCst) <= TREE_READERS);
    assert!(app.tree_queue.is_empty());
    // reopening drops what an older tree still waited for
    let held = gate.lock().unwrap();
    let chain = crate::platform::canonicalize(&deep)
        .unwrap()
        .ancestors()
        .count();
    for _ in 0..3 {
        alt_f10(&mut app); // closes
        alt_f10(&mut app); // opens again
    }
    assert!(app.tree_queue.len() <= chain, "only the newest tree waits");
    assert!(max.load(Ordering::SeqCst) <= TREE_READERS);
    drop(held);
    settle_tree(&mut app);
}

/// The tree's rows as drawn text, `prefix mark name` per line.
fn tree_lines(app: &App) -> Vec<String> {
    app.tree
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .map(|r| crate::tree::row_text(r, false))
        .collect()
}

const WALK_DISK: &[(&str, &[&str])] = &[
    ("", &["a", "b", "c"]),
    ("a", &["a1", "a2"]),
    ("a/a1", &["deep"]),
];

fn open_walk_tree() -> (TempDir, App, PathBuf, Gate) {
    let (t, mut app) = fixture_suffix("a1");
    let root = app.panels[0].cwd.clone();
    let permits = fake_disk(&mut app, &root, WALK_DISK, &[]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    (t, app, root, permits)
}

#[test]
fn star_opens_every_folder_below_the_cursor_folder_and_reports_it() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, root, _p) = open_walk_tree();
        press(&mut app, KeyCode::Char('*'));
        assert!(app.tree_walk.is_some(), "a walk started");
        settle_walk(&mut app);
        for rel in ["a", "a/a1", "a/a1/deep", "a/a2", "b", "c"] {
            assert!(
                app.tree.as_ref().unwrap().is_expanded(&root.join(rel)),
                "{rel} is open: {:?}",
                tree_lines(&app)
            );
        }
        let lines = tree_lines(&app);
        assert!(!lines.iter().any(|l| l.contains("Loading")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.ends_with("    deep")),
            "an empty open folder has a blank mark: {lines:?}"
        );
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("Expanded 7 folders"), "{text}");
    });
}

#[test]
fn the_walk_shows_progress_and_esc_stops_it_before_closing() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, root, permits) = open_walk_tree();
        permits.set(0); // the worker waits
        let n = permits.entered();
        press(&mut app, KeyCode::Char('*'));
        permits.wait_entered(n + 1);
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("Expanding"), "{text}");
        assert!(text.contains("Esc stop"), "{text}");
        press(&mut app, KeyCode::Esc);
        assert!(app.tree.is_some(), "the first Esc keeps the tree");
        assert!(app.tree_walk.is_none());
        // what the stopped worker finds later is not applied
        permits.set(usize::MAX / 2);
        wait_until("the worker is gone", || live(&app) == 0);
        app.tick();
        assert!(!app.tree.as_ref().unwrap().is_expanded(&root.join("a")));
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("Stopped"), "{text}");
        press(&mut app, KeyCode::Esc);
        assert!(app.tree.is_none(), "the second Esc closes");
    });
}

#[test]
fn closing_the_tree_stops_the_walk_and_drops_what_waited() {
    for close in 0..3 {
        let (t, mut app) = fixture();
        let mut deep = t.path().to_path_buf();
        for i in 0..8 {
            deep = deep.join(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        app.panels[0] = Panel::new(&deep);
        let permits = fake_disk(&mut app, &deep, WALK_DISK, &[]);
        permits.set(0);
        alt_f10(&mut app);
        press(&mut app, KeyCode::Char('*'));
        assert!(app.tree_walk.is_some());
        assert!(!app.tree_queue.is_empty(), "reads wait behind the readers");
        let generation = app.tree_gen;
        match close {
            0 => press(&mut app, KeyCode::Enter),
            1 => {
                press(&mut app, KeyCode::Esc); // stops the walk
                press(&mut app, KeyCode::Esc);
            }
            _ => {
                alt_f10(&mut app);
                alt_f10(&mut app);
            }
        }
        assert!(app.tree.is_none(), "case {close}");
        assert!(app.tree_walk.is_none(), "case {close}");
        assert!(app.tree_queue.is_empty(), "case {close}: queued reads");
        assert!(app.tree_gen > generation, "case {close}: late reads void");
        permits.set(usize::MAX / 2);
        wait_until("workers end", || live(&app) == 0);
    }
    // opening a tree again also drops the old one's walk and queue
    let (_t, mut app, _root, permits) = open_walk_tree();
    permits.set(0);
    press(&mut app, KeyCode::Char('*'));
    app.open_tree();
    assert!(app.tree_walk.is_none());
    permits.set(usize::MAX / 2);
    wait_until("workers end", || live(&app) == 0);
}

#[test]
fn a_walk_stuck_on_a_dead_mount_blocks_neither_esc_nor_the_ui_and_cannot_pile_up() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, _root, permits) = open_walk_tree();
        permits.set(0);
        let n = permits.entered();
        press(&mut app, KeyCode::Char('*'));
        permits.wait_entered(n + 1); // inside the read
        assert_eq!(live(&app), 1);
        press(&mut app, KeyCode::Esc); // returns although the worker is stuck
        assert_eq!(live(&app), 1, "still stuck, abandoned");
        press(&mut app, KeyCode::Char('*'));
        permits.wait_entered(n + 2);
        press(&mut app, KeyCode::Esc);
        assert_eq!(live(&app), 2);
        press(&mut app, KeyCode::Char('*'));
        assert!(app.tree_walk.is_none(), "a third one is refused");
        assert_eq!(live(&app), 2, "no thread piled up");
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("still"), "{text}");
        permits.set(usize::MAX / 2);
        wait_until("stuck workers end", || live(&app) == 0);
        press(&mut app, KeyCode::Char('*'));
        assert!(app.tree_walk.is_some(), "allowed again");
        settle_walk(&mut app);
    });
}

#[test]
fn the_walk_stops_at_the_cap_and_unread_folders_stay_closed() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, root, _p) = open_walk_tree();
        app.tree_walk_cap = 3;
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(tree.is_expanded(&root.join("a")) && tree.is_expanded(&root.join("b")));
        assert!(!tree.is_expanded(&root.join("c")), "never read");
        let lines = tree_lines(&app);
        assert!(lines.iter().any(|l| l.ends_with("[+] c")), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("Loading")), "{lines:?}");
        let text = draw_text(&mut app, 80, 24);
        assert!(
            text.contains("3 folders") && text.contains("limit"),
            "{text}"
        );
    });
}

#[test]
fn the_note_names_the_limit_that_stopped_the_walk() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app, _root, _p) = open_walk_tree();
        app.tree_walk_listed_cap = 2;
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        let text = draw_text(&mut app, 100, 24);
        assert!(text.contains("subfolders listed"), "{text}");
        assert!(
            !text.contains(&format!("limit {}", app.tree_walk_cap)),
            "{text}"
        );
        assert!(text.contains("limit 2"), "{text}");
    });
}

#[test]
fn an_unreadable_folder_shows_its_error_and_the_walk_goes_on() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    fake_disk(&mut app, &root, WALK_DISK, &["a"]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('*'));
    settle_walk(&mut app);
    let lines = tree_lines(&app);
    assert!(lines.iter().any(|l| l.contains("denied")), "{lines:?}");
    assert!(app.tree.as_ref().unwrap().is_expanded(&root.join("b")));
    drop(t);
}

#[test]
fn the_walk_reads_hidden_folders_only_when_the_panel_shows_them() {
    for hidden in [false, true] {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        app.panels[0].show_hidden = hidden;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        app.tree_reader = Arc::new(move |_p: &Path, h: bool| {
            s.lock().unwrap().push(h);
            Ok(Vec::new())
        });
        app.tree_device = Arc::new(|_| None);
        alt_f10(&mut app);
        settle_tree(&mut app);
        seen.lock().unwrap().clear();
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty(), "{root:?}");
        assert!(seen.iter().all(|h| *h == hidden), "{hidden}: {seen:?}");
    }
}

#[test]
fn star_and_underscore_do_nothing_on_a_link_or_a_favorite_row_and_say_so() {
    crate::i18n::with_lang(crate::i18n::Lang::En, || {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        fake_disk(&mut app, &root, &[("", &["a", "lnk>"])], &[]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        // a link
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("lnk"));
        let before = tree_lines(&app);
        for c in ['*', '_'] {
            press(&mut app, KeyCode::Char(c));
            assert!(app.tree_walk.is_none());
            assert_eq!(tree_lines(&app), before);
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("folder"), "{text}");
        }
        // a favorite
        let tree = app.tree.as_mut().unwrap();
        tree.set_places(&[(root.clone(), None)], &[]);
        tree.move_by(-100);
        let rows_before = tree_lines(&app);
        for c in ['*', '_'] {
            press(&mut app, KeyCode::Char(c));
            assert!(app.tree_walk.is_none());
        }
        assert_eq!(tree_lines(&app), rows_before);
    });
}

#[test]
fn underscore_collapses_everything_below_and_a_new_open_shows_one_level() {
    let (_t, mut app, root, _p) = open_walk_tree();
    press(&mut app, KeyCode::Char('*'));
    settle_walk(&mut app);
    press(&mut app, KeyCode::Char('_'));
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.cursor(), root.as_path());
    assert!(!tree.is_expanded(&root));
    assert!(!tree.is_expanded(&root.join("a")));
    assert!(!tree.is_expanded(&root.join("a/a1")));
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    let lines = tree_lines(&app);
    assert!(lines.iter().any(|l| l.ends_with("[+] a")), "{lines:?}");
    let rows = app.tree.as_ref().unwrap().rows();
    assert!(!rows.iter().any(|r| r.name == "a1"), "one level only");
}

#[test]
fn underscore_stops_a_walk_under_it() {
    let (_t, mut app, root, permits) = open_walk_tree();
    permits.set(0);
    press(&mut app, KeyCode::Char('*'));
    assert!(app.tree_walk.is_some());
    press(&mut app, KeyCode::Char('_'));
    assert!(app.tree_walk.is_none(), "the walk root is under the folder");
    permits.set(usize::MAX / 2);
    wait_until("worker ends", || live(&app) == 0);
    app.tick();
    assert!(!app.tree.as_ref().unwrap().is_expanded(&root.join("a")));
}

#[test]
fn a_folder_closed_by_hand_during_the_walk_stays_closed_and_can_be_opened_again() {
    let (_t, mut app, root, permits) = open_walk_tree();
    permits.set(4); // root, a, b, c
    press(&mut app, KeyCode::Char('*'));
    wait_until("first level shown", || {
        app.tick();
        app.tree_walk.as_ref().is_some_and(|w| w.folders >= 4)
    });
    press(&mut app, KeyCode::Down); // a
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("a"));
    press(&mut app, KeyCode::Left); // closes a while the walk runs
    permits.set(usize::MAX / 2);
    settle_walk(&mut app);
    let tree = app.tree.as_ref().unwrap();
    assert!(!tree.is_expanded(&root.join("a")), "did not spring open");
    assert!(!tree.is_expanded(&root.join("a/a1")));
    assert!(tree.is_expanded(&root.join("b")));
    // by hand it still works
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    assert!(app.tree.as_ref().unwrap().is_expanded(&root.join("a")));
    let lines = tree_lines(&app);
    assert!(lines.iter().any(|l| l.ends_with("[+] a1")), "{lines:?}");
}

#[test]
fn a_big_walk_is_applied_a_bounded_amount_per_tick_and_builds_rows_once() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let names: Vec<String> = (0..1200).map(|i| format!("d{i:04}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let gate = fake_disk(&mut app, &root, &[("", &refs)], &[]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    let n = gate.entered();
    press(&mut app, KeyCode::Char('*'));
    // the worker fills its bounded queue and waits for the UI
    gate.wait_entered(n + 1000);
    let _ = app.tree.as_ref().unwrap().rows();
    let builds = app.tree.as_ref().unwrap().row_builds();
    assert!(app.tick(), "folders were applied");
    let w = app.tree_walk.as_ref().expect("more is waiting");
    assert!(
        w.folders <= TREE_WALK_FOLDERS + crate::tree::WALK_BATCH,
        "{}",
        w.folders
    );
    assert!(w.folders > 0);
    assert_eq!(
        app.tree.as_ref().unwrap().row_builds(),
        builds,
        "applying builds no rows"
    );
    let _ = draw_text(&mut app, 80, 24);
    assert_eq!(app.tree.as_ref().unwrap().row_builds(), builds + 1);
    settle_walk(&mut app);
    assert!(app.tree.as_ref().unwrap().rows().len() > 1200);
}

#[test]
fn a_tick_applies_folders_by_count_even_when_each_listing_goes_out_alone() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let names: Vec<String> = (0..1500).map(|i| format!("m{i:04}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    // every folder has a child, so the walker sends each listing alone
    let mut spec: Vec<(&str, &[&str])> = vec![("", &refs)];
    spec.extend(refs.iter().map(|n| (*n, &["s"][..])));
    fake_disk(&mut app, &root, &spec, &[]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('*'));
    std::thread::sleep(Duration::from_millis(300));
    assert!(app.tick());
    let n = app.tree_walk.as_ref().expect("more is waiting").folders;
    assert!(n > 32, "{n} folders in a tick: too few");
    assert!(
        n <= TREE_WALK_FOLDERS + crate::tree::WALK_BATCH,
        "{n}: too many"
    );
    settle_walk(&mut app);
    assert!(app.tree.as_ref().unwrap().rows().len() > 3000);
}

#[test]
fn the_tree_marks_use_nerd_squares_when_icons_are_on() {
    let (_t, mut app, _root, _p) = open_walk_tree();
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains("[-]") && !text.contains('\u{f146}'), "{text}");
    app.icons_on = true;
    let text = draw_text(&mut app, 80, 24);
    assert!(text.contains('\u{f146}') && !text.contains("[-]"), "{text}");
}

#[test]
fn backslash_in_the_tree_goes_to_the_top_folder() {
    let (t, mut app) = fixture();
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    tree_inside(&mut app, t.path());
    alt_f10(&mut app);
    settle_tree(&mut app);
    let tree = app.tree.as_ref().expect("tree open");
    let top = tree.root.clone();
    assert_ne!(tree.cursor(), top.as_path(), "it starts deep inside");
    press(&mut app, KeyCode::Char('\\'));
    let tree = app.tree.as_ref().expect("still open");
    assert_eq!(tree.cursor(), top.as_path());
    assert!(tree.is_expanded(&top), "nothing was closed");
}

#[test]
fn alt_f10_opens_the_tree_on_the_current_folder_and_enter_goes_there() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let adir = root.join("adir");
    assert_eq!(app.panels[0].cwd, adir);
    tree_inside(&mut app, t.path());
    alt_f10(&mut app);
    settle_tree(&mut app);
    let tree = app.tree.as_ref().expect("tree open");
    assert_eq!(tree.cursor(), adir.as_path());
    // the siblings of adir are listed, files are not
    let names: Vec<String> = tree.rows().iter().map(|r| r.name.clone()).collect();
    assert!(names.contains(&"bdir".to_string()) && !names.contains(&"f.txt".to_string()));
    let text = draw_text(&mut app, 80, 24);
    assert!(
        text.contains("디렉터리 트리") || text.contains("디 렉 터 리"),
        "{text}"
    );
    // Left closes adir, Left again goes up to root; Down to bdir; Enter
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.as_path());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(
        app.tree.as_ref().unwrap().cursor(),
        root.join("bdir").as_path()
    );
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.is_none());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root.join("bdir"));
    drop(t);
}

#[test]
fn the_tree_lists_favorites_and_recent_folders_to_go_to() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let bdir = root.join("bdir");
    app.favorites = hot(vec![bdir.clone()]);
    // visit adir and come back: it is recent
    cursor_to(&mut app, "adir");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    press(&mut app, KeyCode::Backspace);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root);
    tree_inside(&mut app, t.path());
    alt_f10(&mut app);
    settle_tree(&mut app);
    let tree = app.tree.as_ref().unwrap();
    assert_eq!(tree.cursor(), root.as_path(), "still on the panel's folder");
    let text = draw_text(&mut app, 80, 24);
    assert!(
        text.contains("즐겨찾기 (F11)") || text.contains("Favorites (F11)"),
        "{text}"
    );
    assert!(
        text.contains("최근 방문 (F12)") || text.contains("Recent (F12)"),
        "{text}"
    );
    let places: Vec<PathBuf> = app
        .tree
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .filter(|r| r.kind == crate::tree::RowKind::Place)
        .map(|r| r.path.clone())
        .collect();
    assert_eq!(places.first(), Some(&bdir), "{places:?}");
    assert!(places.contains(&root.join("adir")), "{places:?}");
    assert!(
        !places.contains(&root),
        "not the folder it opened on: {places:?}"
    );
    // Tab to the favorite; Enter
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), bdir.as_path());
    press(&mut app, KeyCode::Enter);
    assert!(app.tree.is_none());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, bdir);
    drop(t);
}

#[test]
fn esc_closes_the_tree_and_the_panel_stays() {
    let (_t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let here = app.panels[0].cwd.clone();
    tree_inside(&mut app, &here);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.is_none());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root);
}

#[test]
fn a_folder_gone_since_it_was_listed_keeps_the_panel_and_says_so() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let here = app.panels[0].cwd.clone();
    tree_inside(&mut app, &here);
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Right); // root is open; open it again is a no-op
    press(&mut app, KeyCode::Down);
    assert_eq!(
        app.tree.as_ref().unwrap().cursor(),
        root.join("adir").as_path()
    );
    fs::remove_file(t.path().join("adir/inner.txt")).unwrap();
    fs::remove_dir(t.path().join("adir")).unwrap();
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, root);
    assert!(app.panels[0].error.is_some(), "the panel says why");
}

#[test]
fn the_tree_is_in_the_menu_and_help() {
    let (_t, mut app) = fixture();
    app.open_main_menu();
    assert!(menu_items(&app).iter().any(|i| i.contains("디렉터리 트리")));
    app.menu = None;
    app.open_help();
    let help = page_text(&app);
    assert!(
        help.contains("Alt+F10") && help.contains("디렉터리 트리"),
        "{help}"
    );
    assert!(help.contains("펼치기"), "{help}");
}

#[test]
fn place_focus_syncs_after_debounce_uses_at_most_one_reader_and_keeps_esc_and_tab() {
    use std::sync::atomic::AtomicUsize;

    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let dir_a = root.join("adir");
    let dir_b = root.join("bdir");
    let sub_a = dir_a.join("sub_a");
    let sub_b = dir_b.join("sub_b");
    fs::create_dir_all(&sub_a).unwrap();
    fs::create_dir_all(&sub_b).unwrap();

    // Fake monotonic clock so the test needs no real sleeping
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static NOW_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN.get_or_init(Instant::now);
    NOW_MS.with(|c| c.set(0));
    app.mono = || *ORIGIN.get().unwrap() + Duration::from_millis(NOW_MS.with(|c| c.get()));
    let _ = t;

    app.favorites = crate::places::Hotlist::from_entries(vec![
        crate::places::HotEntry::dir(&sub_a, None),
        crate::places::HotEntry::dir(&sub_b, None),
    ]);

    let sync_reads = Arc::new(AtomicUsize::new(0));
    let reads_clone = Arc::clone(&sync_reads);
    let here = root.clone();
    app.tree_reader = Arc::new(move |p: &Path, h: bool| {
        if p.starts_with(here.join("adir")) || p.starts_with(here.join("bdir")) {
            reads_clone.fetch_add(1, Ordering::SeqCst);
        }
        crate::tree::read_subdirs(p, h)
    });

    alt_f10(&mut app);
    settle_tree(&mut app);
    // Draw at wide width so boxed mode is active
    draw_app(&mut app, 100, 24);
    assert_eq!(sync_reads.load(Ordering::SeqCst), 0);

    // Tab to Favorites: schedules 200ms debounce, zero reads while moving!
    press(&mut app, KeyCode::Tab);
    assert!(app.tree_sync_due.is_some());
    app.tick_tree();
    assert_eq!(sync_reads.load(Ordering::SeqCst), 0, "no read before 200ms");

    // Move Down at 100ms: still zero reads, timer pushed forward
    NOW_MS.with(|c| c.set(100));
    press(&mut app, KeyCode::Down);
    app.tick_tree();
    assert_eq!(
        sync_reads.load(Ordering::SeqCst),
        0,
        "no read while cursor is moving"
    );

    // Rest until 350ms (> 100 + 200ms): sync fires for sub_b, at most 1 sync reader
    NOW_MS.with(|c| c.set(350));
    app.tick_tree();
    assert!(app.tree_sync_due.is_none());
    assert_eq!(
        app.tree.as_ref().unwrap().cursor(),
        sub_b.as_path(),
        "tree cursor synced to rested favorite"
    );
    assert_eq!(
        app.tree.as_ref().unwrap().part(),
        crate::tree::Part::Favorites,
        "focus remains in Favorites"
    );

    // Drain single sync reader with a 20 s deadline
    let start = Instant::now();
    loop {
        app.tick_tree();
        if !app.tree_sync_running && app.tree_sync_queue.is_empty() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "tree sync reader timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(sync_reads.load(Ordering::SeqCst) > 0);
    assert!(
        !app.tree.as_ref().unwrap().is_expanded(&dir_a),
        "skipped favorite sub_a was never expanded"
    );

    // Tab back to Tree lands on the synced folder (`sub_b`) and keeps it open
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.tree.as_ref().unwrap().part(), crate::tree::Part::Tree);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), sub_b.as_path());
    assert!(app.tree.as_ref().unwrap().is_expanded(&dir_b));

    // Esc still closes the tree cleanly
    press(&mut app, KeyCode::Esc);
    assert!(app.tree.is_none());
}

#[test]
fn held_sync_reader_never_leaves_folders_stuck_on_loading() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let d1 = root.join("deep");
    let d2 = d1.join("lvl1");
    let d3 = d2.join("lvl2");
    let other = root.join("other").join("sub");
    fs::create_dir_all(&d3).unwrap();
    fs::create_dir_all(&other).unwrap();
    let _ = t;

    static ORIGIN2: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static NOW2_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let _ = ORIGIN2.get_or_init(Instant::now);
    NOW2_MS.with(|c| c.set(0));
    app.mono = || *ORIGIN2.get().unwrap() + Duration::from_millis(NOW2_MS.with(|c| c.get()));

    app.favorites = crate::places::Hotlist::from_entries(vec![
        crate::places::HotEntry::dir(&d3, None),
        crate::places::HotEntry::dir(&other, None),
    ]);

    let gate = Arc::new(Mutex::new(()));
    let gate_clone = Arc::clone(&gate);
    let d1_clone = d1.clone();
    app.tree_reader = Arc::new(move |p: &Path, h: bool| {
        if p == d1_clone {
            drop(gate_clone.lock().unwrap());
        }
        crate::tree::read_subdirs(p, h)
    });

    let drain_all = |app: &mut App| {
        let start = Instant::now();
        loop {
            app.tick_tree();
            if app.tree_running == 0
                && app.tree_queue.is_empty()
                && !app.tree_sync_running
                && app.tree_sync_queue.is_empty()
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "tree readers timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // Case 1 & 2: Rest until sync starts while `deep` is held, then press `→`
    // (and in the second iteration `Tab`): releasing the lock must load ALL
    // three levels (`deep`, `lvl1`, `lvl2`) with nothing stuck on "Loading…".
    for commit_key in [KeyCode::Right, KeyCode::Tab] {
        alt_f10(&mut app);
        settle_tree(&mut app);
        draw_app(&mut app, 100, 24);
        let held = gate.lock().unwrap();
        press(&mut app, KeyCode::Tab); // Favorites -> d3
        NOW2_MS.with(|c| c.set(c.get() + 300));
        app.tick_tree(); // sync starts reading `deep`, queues `lvl1` and `lvl2`
        assert!(app.tree_sync_running);
        assert!(!app.tree_sync_queue.is_empty());

        press(&mut app, commit_key);
        drop(held);
        drain_all(&mut app);

        let lines = tree_lines(&app);
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("읽는 중") || l.contains("Loading")),
            "nothing stuck on Loading after {commit_key:?}: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("lvl2")),
            "all levels loaded after {commit_key:?}: {lines:?}"
        );
        press(&mut app, KeyCode::Esc);
    }

    // Case 3: Move on to `other` while `deep` is held -> `deep` closes, and
    // opening `deep` by hand later reads it afresh (never stuck on Loading).
    alt_f10(&mut app);
    settle_tree(&mut app);
    draw_app(&mut app, 100, 24);
    let held = gate.lock().unwrap();
    press(&mut app, KeyCode::Tab); // Favorites -> d3
    NOW2_MS.with(|c| c.set(c.get() + 300));
    app.tick_tree(); // sync starts reading `deep`
    press(&mut app, KeyCode::Down); // move on to `other`
    NOW2_MS.with(|c| c.set(c.get() + 300));
    app.tick_tree(); // sync switches to `other`, closes `deep`
    drop(held);
    drain_all(&mut app);
    assert!(!app.tree.as_ref().unwrap().is_expanded(&d1));

    // Open `deep` by hand via Tab + navigation -> must load cleanly
    press(&mut app, KeyCode::Tab); // into Tree
    let want = app.tree.as_mut().unwrap().expand();
    assert!(want.is_empty() || !want.contains(&d1));
    // Navigate to `deep` by moving cursor and expanding
    press(&mut app, KeyCode::Home);
    // Find `deep` in tree rows and expand it
    let deep_pos = app
        .tree
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .position(|r| r.path == d1)
        .expect("deep row visible");
    assert!(
        app.tree.as_mut().unwrap().pick(deep_pos) || {
            draw_app(&mut app, 100, 24);
            app.tree.as_mut().unwrap().pick(deep_pos)
        }
    );
    press(&mut app, KeyCode::Right);
    drain_all(&mut app);
    let lines = tree_lines(&app);
    assert!(
        lines.iter().any(|l| l.contains("lvl1")),
        "manually expanding `deep` after passing over it must load lvl1: {lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("읽는 중") || l.contains("Loading")),
        "no Loading stuck: {lines:?}"
    );
    press(&mut app, KeyCode::Esc);

    // Case 4: Narrow screen (no boxes) does not schedule sync
    alt_f10(&mut app);
    settle_tree(&mut app);
    draw_app(&mut app, 40, 10);
    assert!(!app.tree.as_ref().unwrap().is_boxed());
    press(&mut app, KeyCode::Tab);
    assert!(app.tree_sync_due.is_none(), "narrow mode must not sync");
    press(&mut app, KeyCode::Esc);

    // Case 5: Passing over a place whose reader fails caches Failed so hovering
    // again reads nothing, yet opening it by hand later reads it afresh.
    let fail_once = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (fo, fr, d1c) = (Arc::clone(&fail_once), Arc::clone(&fail_reads), d1.clone());
    app.tree_reader = Arc::new(move |p: &Path, h: bool| {
        if p == d1c {
            fr.fetch_add(1, Ordering::SeqCst);
            if fo.load(Ordering::SeqCst) {
                return Err("offline".into());
            }
        }
        crate::tree::read_subdirs(p, h)
    });
    alt_f10(&mut app);
    settle_tree(&mut app);
    draw_app(&mut app, 100, 24);
    // Hover on d3 (through d1) -> d1 fails once
    press(&mut app, KeyCode::Tab);
    NOW2_MS.with(|c| c.set(c.get() + 300));
    app.tick_tree();
    drain_all(&mut app);
    assert_eq!(fail_reads.load(Ordering::SeqCst), 1);

    // Move to other and back to d3 -> hovering again does NOT re-read failed d1
    press(&mut app, KeyCode::Down);
    NOW2_MS.with(|c| c.set(c.get() + 300));
    app.tick_tree();
    drain_all(&mut app);
    press(&mut app, KeyCode::Up);
    NOW2_MS.with(|c| c.set(c.get() + 300));
    app.tick_tree();
    drain_all(&mut app);
    assert_eq!(
        fail_reads.load(Ordering::SeqCst),
        1,
        "hovering again over a failed folder must not re-read it"
    );

    // Move back to `other` so `deep` is closed, then the share recovers:
    // opening `deep` by hand reads it afresh
    press(&mut app, KeyCode::Down);
    NOW2_MS.with(|c| c.set(c.get() + 300));
    app.tick_tree();
    drain_all(&mut app);
    assert!(!app.tree.as_ref().unwrap().is_expanded(&d1));

    fail_once.store(false, Ordering::SeqCst);
    press(&mut app, KeyCode::Tab); // into Tree
    press(&mut app, KeyCode::Home);
    draw_app(&mut app, 100, 24);
    let deep_pos = app
        .tree
        .as_ref()
        .unwrap()
        .rows()
        .iter()
        .position(|r| r.path == d1)
        .expect("deep row visible");
    assert!(app.tree.as_mut().unwrap().pick(deep_pos));
    press(&mut app, KeyCode::Right);
    drain_all(&mut app);
    assert!(fail_reads.load(Ordering::SeqCst) >= 2);
    let lines = tree_lines(&app);
    assert!(
        lines.iter().any(|l| l.contains("lvl1")),
        "manual expand after hover failure must read afresh: {lines:?}"
    );
}

#[test]
fn tree_drive_picker_keys_filter_switch_and_guards() {
    let dir = tempfile::tempdir().unwrap();
    let vol_a = dir.path().join("vol_a");
    let vol_b = dir.path().join("vol_b");
    let vol_b_sub = vol_b.join("inside_b");
    fs::create_dir_all(&vol_a).unwrap();
    fs::create_dir_all(&vol_b_sub).unwrap();

    let mut app = App::new(vol_a.clone(), vol_a.clone());
    app.drives = vec![
        crate::drives::Drive {
            root: vol_a.clone(),
            name: "AlphaVol".into(),
        },
        crate::drives::Drive {
            root: vol_b.clone(),
            name: "BetaVol".into(),
        },
    ];
    // Add an SSH host to verify TreeDrives never shows servers or Row::Local.
    app.ssh_hosts = vec![crate::servers::SshHost {
        alias: "prod-server".into(),
        hostname: Some("192.0.2.10".into()),
        user: Some("root".into()),
        port: None,
        source: dir.path().join("ssh_config"),
        line: 1,
    }];

    // Open tree and press `u` in default (mdir) preset
    alt_f10(&mut app);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Char('u'));
    match app.menu.as_ref().map(|m| &m.kind) {
        Some(MenuKind::TreeDrives { rows, .. }) => {
            assert_eq!(
                rows.len(),
                2,
                "only the 2 drives should be listed: {rows:?}"
            );
            assert!(
                rows.iter()
                    .all(|r| matches!(r, crate::locations::Row::Drive(_))),
                "TreeDrives must contain drives only (no Local, no servers): {rows:?}"
            );
        }
        other => panic!("expected TreeDrives menu on `u`, got {other:?}"),
    }

    // Typing narrows the list, Enter switches to vol_b and keeps tree open
    for ch in "beta".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    match app.menu.as_ref().map(|m| &m.kind) {
        Some(MenuKind::TreeDrives { rows, .. }) => assert_eq!(rows.len(), 1),
        other => panic!("expected narrowed TreeDrives, got {other:?}"),
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.menu.is_none(), "Enter closes the drive menu");
    assert!(app.tree.is_some(), "tree stays open after drive switch");
    settle_tree(&mut app);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), vol_b.as_path());
    assert!(
        tree_lines(&app).iter().any(|l| l.contains("inside_b")),
        "switched drive folder should be expanded and read"
    );

    // Alt+F1 and Alt+F2 fallback also open TreeDrives
    app.handle_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::ALT));
    assert!(matches!(
        app.menu.as_ref().map(|m| &m.kind),
        Some(MenuKind::TreeDrives { .. })
    ));
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none());

    app.handle_key(KeyEvent::new(KeyCode::F(2), KeyModifiers::ALT));
    assert!(matches!(
        app.menu.as_ref().map(|m| &m.kind),
        Some(MenuKind::TreeDrives { .. })
    ));
    press(&mut app, KeyCode::Esc);

    // While tree search is active, `u` types a letter instead of opening drives
    press(&mut app, KeyCode::Char('/'));
    assert!(app.tree.as_ref().unwrap().search_active());
    press(&mut app, KeyCode::Char('u'));
    assert!(
        app.menu.is_none(),
        "`u` must not open drive menu while searching"
    );
    assert_eq!(app.tree.as_ref().unwrap().search_query(), "u");
    press(&mut app, KeyCode::Esc); // close search

    // Vim preset also binds `u` in Tree to Locations (TreeDrives)
    app.settings.keymap = crate::keymap::Keymap::preset("vim").unwrap();
    press(&mut app, KeyCode::Char('u'));
    assert!(
        matches!(
            app.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::TreeDrives { .. })
        ),
        "`u` must open TreeDrives in vim preset too"
    );
    press(&mut app, KeyCode::Esc);

    // Failing / unresponsive drive reader never closes the tree
    let vol_b_err = vol_b.clone();
    app.tree_reader = Arc::new(move |p: &Path, h: bool| {
        if p == vol_b_err {
            return Err("device not ready".into());
        }
        crate::tree::read_subdirs(p, h)
    });
    app.tree_switch_drive(vol_b.clone());
    settle_tree(&mut app);
    assert!(
        app.tree.is_some(),
        "an unresponsive/failing drive must never close the open tree"
    );

    // Single drive: `u` does not open a list of one, shows a notice instead
    app.drives.truncate(1);
    let one = app.drives.clone();
    app.drive_source.list = Arc::new(move || Some(one.clone()));
    app.tree_note = None;
    press(&mut app, KeyCode::Char('u'));
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.places.list.is_some() {
        assert!(Instant::now() < deadline, "drive list worker timed out");
        app.tick_locations();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.menu.is_none(),
        "with only one drive, `u` must not open a menu"
    );
    assert!(
        app.tree_note.is_some(),
        "with only one drive, `u` must show a notice"
    );
}

#[test]
fn tree_drive_picker_waits_for_first_drive_read_and_cancels_on_other_key() {
    use std::sync::Mutex;

    let dir = tempfile::tempdir().unwrap();
    let vol_a = dir.path().join("vol_a");
    let vol_b = dir.path().join("vol_b");
    fs::create_dir_all(&vol_a).unwrap();
    fs::create_dir_all(&vol_b).unwrap();

    let wait_list = |app: &mut App| {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut changed = false;
        while app.places.list.is_some() {
            assert!(Instant::now() < deadline, "drive list worker timed out");
            changed |= app.tick_locations();
            std::thread::sleep(Duration::from_millis(5));
        }
        changed |= app.tick_locations();
        changed
    };

    // Case 1: Empty initial drives (macOS/Linux at startup) -> `u` shows
    // "Reading the drives…", then opens picker when 2 drives arrive.
    let mut app = App::new(vol_a.clone(), vol_a.clone());
    app.drives.clear();
    let gate = Arc::new(Mutex::new(()));
    let (g1, va, vb) = (Arc::clone(&gate), vol_a.clone(), vol_b.clone());
    app.drive_source.list = Arc::new(move || {
        let _lock = g1.lock().unwrap();
        Some(vec![
            crate::drives::Drive {
                root: va.clone(),
                name: "AlphaVol".into(),
            },
            crate::drives::Drive {
                root: vb.clone(),
                name: "BetaVol".into(),
            },
        ])
    });

    alt_f10(&mut app);
    settle_tree(&mut app);
    let held = gate.lock().unwrap();
    press(&mut app, KeyCode::Char('u'));
    assert!(app.menu.is_none(), "picker waits for the first drive read");
    assert!(
        app.tree_note
            .as_deref()
            .is_some_and(|n| n.contains("읽는 중") || n.contains("Reading")),
        "note should say drives are being read: {:?}",
        app.tree_note
    );
    drop(held);
    assert!(wait_list(&mut app), "tick_locations should report change");
    assert!(
        matches!(
            app.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::TreeDrives { rows, .. }) if rows.len() == 2
        ),
        "picker must open automatically when 2 drives arrive: {:?}",
        app.menu.as_ref().map(|m| &m.kind)
    );
    assert!(app.tree_note.is_none());
    press(&mut app, KeyCode::Esc); // close picker

    // Case 2: Only 1 drive arrives -> no picker, "No other drives" note.
    app.drives.clear();
    let va = vol_a.clone();
    app.drive_source.list = Arc::new(move || {
        Some(vec![crate::drives::Drive {
            root: va.clone(),
            name: "OnlyOne".into(),
        }])
    });
    press(&mut app, KeyCode::Char('u'));
    wait_list(&mut app);
    assert!(app.menu.is_none());
    assert!(
        app.tree_note
            .as_deref()
            .is_some_and(|n| n.contains("다른 드라이브") || n.contains("No other")),
        "expected no-other-drives note, got {:?}",
        app.tree_note
    );

    // Case 3: Another key pressed while waiting cancels the pending open.
    app.drives.clear();
    let gate3 = Arc::new(Mutex::new(()));
    let (g3, va, vb) = (Arc::clone(&gate3), vol_a.clone(), vol_b.clone());
    app.drive_source.list = Arc::new(move || {
        let _lock = g3.lock().unwrap();
        Some(vec![
            crate::drives::Drive {
                root: va.clone(),
                name: "AlphaVol".into(),
            },
            crate::drives::Drive {
                root: vb.clone(),
                name: "BetaVol".into(),
            },
        ])
    });
    let held3 = gate3.lock().unwrap();
    press(&mut app, KeyCode::Char('u'));
    assert!(app.places.tree_wanted);
    press(&mut app, KeyCode::Down); // another key in between
    assert!(!app.places.tree_wanted);
    drop(held3);
    wait_list(&mut app);
    assert!(
        app.menu.is_none(),
        "picker must not open after another key was pressed"
    );

    // Case 4: Esc closes the tree while waiting -> nothing opens when drives arrive.
    app.drives.clear();
    let gate4 = Arc::new(Mutex::new(()));
    let (g4, va, vb) = (Arc::clone(&gate4), vol_a.clone(), vol_b.clone());
    app.drive_source.list = Arc::new(move || {
        let _lock = g4.lock().unwrap();
        Some(vec![
            crate::drives::Drive {
                root: va.clone(),
                name: "AlphaVol".into(),
            },
            crate::drives::Drive {
                root: vb.clone(),
                name: "BetaVol".into(),
            },
        ])
    });
    let held4 = gate4.lock().unwrap();
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Esc); // close tree
    assert!(app.tree.is_none());
    drop(held4);
    wait_list(&mut app);
    assert!(app.menu.is_none(), "picker must not open after tree closed");
}

#[test]
fn tree_drive_picker_context_mouse_and_hangul_filter() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let dir = tempfile::tempdir().unwrap();
    let vol_a = dir.path().join("vol_a");
    let vol_b = dir.path().join("vol_b");
    let sub_a = vol_a.join("sub_a");
    fs::create_dir_all(&sub_a).unwrap();
    fs::create_dir_all(&vol_b).unwrap();

    let mut app = App::new(vol_a.clone(), vol_a.clone());
    let drives = vec![
        crate::drives::Drive {
            root: vol_a.clone(),
            name: "내장디스크".into(),
        },
        crate::drives::Drive {
            root: vol_b.clone(),
            name: "외장디스크".into(),
        },
    ];
    app.drives = drives.clone();
    app.drive_source.list = Arc::new(move || Some(drives.clone()));
    // Deterministic clock so mouse spots settle immediately after draw.
    static CLICK_ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    thread_local! {
        static CLICK_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(10_000) };
    }
    let _ = CLICK_ORIGIN.get_or_init(Instant::now);
    CLICK_MS.with(|c| c.set(10_000));
    app.mono = || *CLICK_ORIGIN.get().unwrap() + Duration::from_millis(CLICK_MS.with(|c| c.get()));

    app.favorites =
        crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::dir(&vol_a, None)]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    // Record a tree row coordinate outside the centered menu area BEFORE opening
    // the drive picker (once the picker opens, dialog::clear's note_modal +
    // dispatch_context == Context::Menu both block tree clicks).
    draw_app(&mut app, 100, 30);
    let mut tree_row_spot = None;
    'tree_spot: for r in 0..30u16 {
        for c in 0..100u16 {
            if matches!(
                app.mouse.spots.at(c, r),
                Some((crate::spots::Spot::Pick(_), _))
            ) {
                tree_row_spot = Some((c, r));
                break 'tree_spot;
            }
        }
    }
    let (ox, oy) = tree_row_spot.expect("tree Pick spot should exist before menu opens");

    press(&mut app, KeyCode::Char('u'));
    assert_eq!(app.dispatch_context(), Some(Context::Menu));
    assert!(
        app.takes_text(),
        "TreeDrives must accept Hangul/IME text input like Location"
    );

    // Draw so mouse spots for the drive list exist.
    draw_app(&mut app, 100, 30);
    CLICK_MS.with(|c| c.set(c.get() + 500));

    let click = |col: u16, row: u16| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // 1. Clicking a tree row outside the drive list must NOT move the tree
    // cursor or close the tree (even on double-click).
    let cursor_before = app.tree.as_ref().unwrap().cursor().to_path_buf();
    app.mouse(click(ox, oy));
    app.mouse(click(ox, oy));
    assert!(
        app.tree.is_some(),
        "clicking outside menu must not close tree"
    );
    assert!(app.tree_menu_open(), "drive menu must stay open");
    assert_eq!(
        app.tree.as_ref().unwrap().cursor(),
        cursor_before.as_path(),
        "clicking a tree row outside the picker must not move tree cursor"
    );

    // 2. Typing Hangul letters into the drive list filter narrows the list.
    press(&mut app, KeyCode::Char('외'));
    press(&mut app, KeyCode::Char('장'));
    match app.menu.as_ref().map(|m| &m.kind) {
        Some(MenuKind::TreeDrives { query, rows }) => {
            assert_eq!(query, "외장");
            assert_eq!(rows.len(), 1);
            assert!(matches!(&rows[0], crate::locations::Row::Drive(d) if d.root == vol_b));
        }
        other => panic!("expected narrowed TreeDrives for Hangul query, got {other:?}"),
    }
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);

    // 3. Clicking the second row of the drive list (index 1 = vol_b) selects it;
    // a second click at the same spot does not disturb the tree underneath.
    draw_app(&mut app, 100, 30);
    CLICK_MS.with(|c| c.set(c.get() + 500));
    let mut second_row = None;
    'item: for r in 0..30u16 {
        for c in 0..100u16 {
            if matches!(
                app.mouse.spots.at(c, r),
                Some((crate::spots::Spot::Item { index: 1, .. }, _))
            ) {
                second_row = Some((c, r));
                break 'item;
            }
        }
    }
    let (ix, iy) = second_row.expect("second row Spot::Item { index: 1 } should exist");
    app.mouse(click(ix, iy));
    assert!(app.menu.is_none(), "clicking the second row chooses it");
    assert!(app.tree.is_some(), "tree stays open on chosen drive");
    settle_tree(&mut app);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), vol_b.as_path());
    // Second click at the same spot before redraw (places forgotten): no panic, tree stays open
    app.mouse(click(ix, iy));
    assert!(app.tree.is_some());
}

#[test]
fn tree_hint_with_drives_fits_80_columns() {
    let km = crate::keymap::Keymap::preset("mdir").unwrap();
    for mode in [
        crate::tree::HintMode::Idle,
        crate::tree::HintMode::Lists,
        crate::tree::HintMode::Place,
    ] {
        let h = crate::tree::hint(&km, mode, 80);
        assert!(
            unicode_width::UnicodeWidthStr::width(h.as_str()) <= 76,
            "hint too wide for 80 cols ({mode:?}): {h:?}"
        );
    }
    let wide = crate::tree::hint(&km, crate::tree::HintMode::Lists, 120);
    assert!(
        wide.contains("드라이브") || wide.contains("drives"),
        "wide hint should mention drive key: {wide:?}"
    );
}
