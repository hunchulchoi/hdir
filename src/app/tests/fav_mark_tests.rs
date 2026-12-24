//! The app hands its favorites to what it draws.

use super::*;

#[test]
fn the_app_marks_favorites_in_the_panel_the_path_line_and_the_tree() {
    let (t, mut app) = fixture();
    let root = app.panels[0].cwd.clone();
    let _keep = t;
    assert!(!draw_text(&mut app, 80, 24).contains("★a"));
    app.favorites = crate::places::Hotlist::from_entries(vec![
        crate::places::HotEntry::dir(crate::platform::shown_path(&root.join("adir")), None),
        crate::places::HotEntry::dir(crate::platform::shown_path(&root), None),
    ]);
    let screen = draw_text(&mut app, 80, 24);
    assert!(screen.contains("★adir"), "{screen}");
    assert!(screen.contains("★ "), "path line: {screen}");
    app.panel_action(Action::Tree);
    // the folders arrive from workers
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut screen = String::new();
    while std::time::Instant::now() < end && !screen.contains("★adir") {
        app.tick();
        // tall: the temp folder of a real computer has many neighbours
        screen = draw_text(&mut app, 100, 600);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(screen.contains("★adir"), "{screen}");
}

#[test]
fn the_readme_describes_the_favorite_mark() {
    let readme = include_str!("../../../README.md");
    for word in ["★", "favorite =", "서버 패널", "쌍"] {
        let section = readme
            .split("즐겨찾기 표시")
            .nth(1)
            .expect("a section on the mark");
        assert!(section.contains(word), "{word}");
    }
}
