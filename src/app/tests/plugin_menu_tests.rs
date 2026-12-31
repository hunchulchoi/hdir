//! HDIR-487: the leader menu of the window of the plugins. The runner is the
//! fake of `plugin_place_tests`; nothing is started.

use super::plugin_place_tests::{
    Clip, STORE, Setup, hit, screen, selected, settle, setup_with, store,
};
use super::*;
use crate::leader::Cmd;
use crate::toolwin::Kind;

/// `\` and the letters after it.
fn menu_now(s: &mut Setup, keys: &str) {
    press(&mut s.app, KeyCode::Char('\\'));
    for c in keys.chars() {
        press(&mut s.app, KeyCode::Char(c));
    }
}

fn menu(s: &mut Setup, keys: &str) {
    menu_now(s, keys);
    settle(&mut s.app);
}

fn said(s: &Setup) -> String {
    s.app.status.clone().unwrap_or_default()
}

fn choosing(s: &Setup) -> bool {
    s.app.plugin.as_ref().is_some_and(|p| p.choosing())
}

#[test]
fn the_leader_key_opens_the_menu_of_the_window() {
    let mut s = store();
    menu(&mut s, "");
    let ctx = s.app.leader.as_ref().map(|l| l.0);
    assert_eq!(ctx, Some(Context::Plugin));
    let text = screen(&mut s.app);
    for want in ["동작 목록", "거르기", "새로고침", "실패 기록", "닫기"] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    press(&mut s.app, KeyCode::Esc);
    assert!(s.app.leader.is_none());
    assert_eq!(s.app.tool_window(), Some(Kind::Plugin));
    assert_eq!(selected(&s.app).as_deref(), Some("a.txt"));
    // and the hint line says that there is one
    let text = draw_text(&mut s.app, 160, 40);
    assert!(text.contains("\\ 메뉴"), "{text}");
}

#[test]
fn its_entries_do_what_their_keys_do() {
    let mut s = store();
    menu(&mut s, "e"); // a file: its actions
    assert!(choosing(&s));
    press(&mut s.app, KeyCode::Esc);
    let reads = s.tree.read().len();
    menu(&mut s, "r");
    assert_eq!(s.tree.read().len(), reads + 1);
    menu(&mut s, ">");
    menu(&mut s, "=");
    assert_eq!(selected(&s.app).as_deref(), Some("a.txt"));
    press(&mut s.app, KeyCode::Home);
    assert_eq!(selected(&s.app).as_deref(), Some("z"));
    menu(&mut s, "<");
    menu(&mut s, "o");
    assert!(said(&s).contains("경로가 없음"), "{}", said(&s));
    menu(&mut s, "/");
    press(&mut s.app, KeyCode::Char('b'));
    press(&mut s.app, KeyCode::Char('k'));
    press(&mut s.app, KeyCode::Enter);
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    menu(&mut s, "e"); // a place: in
    assert_eq!(s.tree.read().last().map(String::as_str), Some("bkt/"));
    menu(&mut s, "x");
    assert_eq!(s.app.tool_window(), None);
    assert!(s.tree.actions().is_empty());
}

#[test]
fn the_failure_log_and_the_jobs_are_reached_from_it() {
    let mut s = store();
    menu(&mut s, "h");
    assert_eq!(s.app.tool_window(), Some(Kind::FailureLog));
    let mut s = store();
    menu(&mut s, "w");
    assert!(s.app.job_list.is_some());
    assert_eq!(s.app.tool_window(), Some(Kind::Plugin));
}

/// Enter goes into a place: without this entry its actions have only their
/// keys, and one without a key cannot be reached.
#[test]
fn the_list_of_actions_opens_on_a_place_as_well() {
    let mut s = setup_with(&STORE.replace("key = \"w\"\n", ""));
    hit(&mut s.app, KeyCode::Down);
    assert_eq!(selected(&s.app).as_deref(), Some("bkt/"));
    menu(&mut s, "a");
    assert!(choosing(&s));
    let text = screen(&mut s.app);
    assert!(text.contains("올리기") && text.contains("받기"), "{text}");
    hit(&mut s.app, KeyCode::Down);
    hit(&mut s.app, KeyCode::Enter);
    assert_eq!(s.tree.actions(), [["get", "--", "bkt/"]]);
}

/// The list with one action is shown too: nothing runs by this entry.
#[test]
fn the_list_of_actions_never_runs_the_only_one() {
    let one = STORE.replacen("[[actions]]\nkey = \"u\"", "[[other]]\nkey = \"u\"", 1);
    assert_eq!(one.matches("[[actions]]").count(), 1);
    let mut s = setup_with(&one);
    menu(&mut s, "a");
    assert!(choosing(&s), "{}", said(&s));
    assert!(s.tree.actions().is_empty());
}

#[test]
fn where_text_is_typed_or_an_action_chosen_the_key_opens_nothing() {
    let mut s = store();
    press(&mut s.app, KeyCode::Char('/'));
    press(&mut s.app, KeyCode::Char('\\'));
    assert!(s.app.leader.is_none());
    let filter = |s: &Setup| s.app.plugin.as_ref().map(|p| p.typing());
    assert_eq!(filter(&s), Some(true));
    press(&mut s.app, KeyCode::Esc);
    press(&mut s.app, KeyCode::Enter);
    assert!(choosing(&s));
    press(&mut s.app, KeyCode::Char('\\'));
    assert!(s.app.leader.is_none() && choosing(&s));
    // the one after it is no choice from the list, but the way to the jobs
    hit(&mut s.app, KeyCode::Char('w'));
    assert!(s.app.job_list.is_some());
    press(&mut s.app, KeyCode::Esc);
    menu(&mut s, "u");
    assert!(choosing(&s) && s.app.dialog.is_none());
    assert!(s.tree.actions().is_empty(), "{:?}", s.tree.actions());
}

/// As before the menu: nothing is known of the place yet.
#[test]
fn enter_starts_nothing_while_a_place_is_read_for_the_first_time() {
    let one = STORE.split("[[actions]]\nkey = \"w\"").next().unwrap();
    assert_eq!(one.matches("[[actions]]").count(), 1);
    let mut s = setup_with(one);
    s.tree.held.lock().unwrap().insert("bkt/".into());
    hit(&mut s.app, KeyCode::Down);
    press(&mut s.app, KeyCode::Enter);
    press(&mut s.app, KeyCode::Enter);
    let (now, asked) = (said(&s), s.app.dialog.is_some());
    s.tree.held.lock().unwrap().clear();
    settle(&mut s.app);
    assert!(now.contains("읽는 중") && !asked, "{now}");
    assert!(s.tree.actions().is_empty());
}

#[test]
fn what_does_nothing_now_says_why() {
    let why = |s: &Setup, c| s.app.why_not_cmd(Context::Plugin, Cmd::Letter(c));
    let mut s = store();
    for c in ['a', '/', '<', '>', '=', 'y', 'r'] {
        assert_eq!(why(&s, c), None, "{c}");
    }
    assert!(why(&s, 'o').is_some_and(|w| w.contains("경로가 없음")));
    // a plugin is removed from the list of them, not from its own rows
    let f8 = s.app.why_not_cmd(Context::Plugin, Cmd::Key(8));
    assert!(f8.is_some() && f8 == why(&s, 'd'), "{f8:?}");
    menu(&mut s, "8");
    assert!(said(&s).contains("플러그인 목록에서만"), "{}", said(&s));
    // no row
    s.tree.set("bkt/", &[]);
    hit(&mut s.app, KeyCode::Down);
    hit(&mut s.app, KeyCode::Enter);
    for c in ['y', 'o'] {
        assert!(why(&s, c).is_some_and(|w| w.contains("고른 행이 없음")));
    }
    assert_eq!(why(&s, 'a'), None, "one of the actions needs no row");
    menu(&mut s, "y");
    assert!(said(&s).contains("고른 행이 없음"), "{}", said(&s));
    // the list of the plugins has no rows of a plugin
    hit(&mut s.app, KeyCode::Esc);
    hit(&mut s.app, KeyCode::Esc);
    // (`/` searches the list itself)
    assert_eq!(why(&s, '/'), None);
    for c in ['a', '<', '>', '=', 'y', 'o'] {
        let got = why(&s, c).unwrap_or_default();
        assert!(got.contains("플러그인을 먼저"), "{c}: {got}");
    }
    menu(&mut s, "a");
    assert!(said(&s).contains("플러그인을 먼저"), "{}", said(&s));
    assert_eq!(why(&s, 'r'), None);
}

/// Not "no such key", and not "no row", when there are rows.
#[test]
fn a_key_that_needs_a_row_says_why_there_is_none() {
    let mut s = store();
    menu(&mut s, "/");
    for c in "zzz".chars() {
        press(&mut s.app, KeyCode::Char(c));
    }
    press(&mut s.app, KeyCode::Enter);
    hit(&mut s.app, KeyCode::Char('w'));
    assert!(said(&s).contains("거르기"), "{}", said(&s));
    hit(&mut s.app, KeyCode::Esc);
    // while a place is read
    hit(&mut s.app, KeyCode::Down);
    s.tree.held.lock().unwrap().insert("bkt/".into());
    press(&mut s.app, KeyCode::Enter);
    press(&mut s.app, KeyCode::Char('w'));
    let now = said(&s);
    menu_now(&mut s, "a");
    let listed = choosing(&s);
    s.tree.held.lock().unwrap().clear();
    settle(&mut s.app);
    assert!(now.contains("읽는 중"), "{now}");
    assert!(!listed, "nothing is known of the place yet");
    assert!(s.tree.actions().is_empty());
}

/// The letter that opened the list is still down: it is no choice from it.
#[test]
fn the_held_letter_of_an_entry_is_no_key_of_the_plugin() {
    let mut s = setup_with(&STORE.replace("key = \"w\"", "key = \"a\""));
    s.app.ask_guard = Duration::from_millis(700);
    menu(&mut s, "a");
    assert!(choosing(&s));
    for _ in 0..5 {
        super::job_window::advance(100);
        hit(&mut s.app, KeyCode::Char('a'));
    }
    assert!(choosing(&s) && s.tree.actions().is_empty());
    super::job_window::advance(1000);
    hit(&mut s.app, KeyCode::Char('a'));
    assert_eq!(s.tree.actions(), [["get", "--", "a.txt"]]);
}

#[test]
fn y_of_the_menu_copies_the_row() {
    let mut s = store();
    let clip = std::sync::Arc::new(Clip::default());
    s.app.clip_runner = clip.clone();
    s.app.clip_env.os =
        crate::clipboard::os_commands(crate::clipboard::Platform::Mac, false, false, |_| true);
    menu_now(&mut s, "y");
    super::job_window::tick_until(&mut s.app, "the clipboard", |a| {
        !a.clip_busy.load(std::sync::atomic::Ordering::SeqCst) && !clip.0.lock().unwrap().is_empty()
    });
    assert_eq!(*clip.0.lock().unwrap(), ["a.txt"]);
}

#[test]
fn the_menu_can_be_changed_in_the_config() {
    let mut s = store();
    let keys = "[keys.leader_plugin]\nz = \"failure_log\"\na = \"none\"\n";
    let cfg = tempfile::tempdir().unwrap();
    fs::write(cfg.path().join("config.toml"), keys).unwrap();
    let mut other = App::new(cfg.path().to_path_buf(), cfg.path().to_path_buf());
    other.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(other.settings.warnings, Vec::<String>::new());
    s.app.settings.leader = other.settings.leader.clone();
    menu(&mut s, "a");
    assert!(
        !choosing(&s) && said(&s).contains("없는 키"),
        "{}",
        said(&s)
    );
    menu(&mut s, "z");
    assert_eq!(s.app.tool_window(), Some(Kind::FailureLog));
}
