//! HDIR-307: add, edit, delete and open servers from the location list. A
//! temporary ssh config and a fake `ssh -G` only.

use std::sync::Mutex;

use super::*;
use crate::drives::{Drive, Source};
use crate::ssh_store::{Ran, Runner};

pub(super) struct Home {
    t: TempDir,
    pub(super) app: App,
    ssh: PathBuf,
    /// What the fake `ssh -G` was asked.
    asked: Arc<Mutex<Vec<String>>>,
}

pub(super) fn home(config: &str) -> Home {
    let (t, mut app) = fixture();
    let ssh = t.path().join(".ssh/config");
    fs::create_dir(t.path().join(".ssh")).unwrap();
    fs::write(&ssh, config).unwrap();
    app.ssh_config_path = Some(ssh.clone());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let run: Runner = Arc::new(move |argv| {
        let host = argv.last().unwrap().to_string_lossy().into_owned();
        log.lock().unwrap().push(host);
        Ran::Said(String::new())
    });
    app.server_ui.run = run;
    Home { t, app, ssh, asked }
}

impl Home {
    fn text(&self) -> String {
        fs::read_to_string(&self.ssh).unwrap()
    }
}

fn items(app: &App) -> Vec<String> {
    app.menu
        .as_ref()
        .map_or(Vec::new(), |m| m.menu.items.clone())
}

#[track_caller]
fn until(app: &mut App, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out: {:?} {:?}",
            app.menu.as_ref().map(|m| (&m.menu.title, &m.menu.items)),
            app.status
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn keys(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// Open the list and put the cursor on the row that starts with `row`.
#[track_caller]
pub(super) fn on(app: &mut App, row: &str) {
    keys(app, "\\gd");
    until(app, |a| items(a).iter().any(|i| i.starts_with(row)));
    let at = items(app).iter().position(|i| i.starts_with(row)).unwrap();
    press(app, KeyCode::Home);
    while app.menu.as_ref().unwrap().menu.cursor < at {
        press(app, KeyCode::Down);
    }
}

/// Tab on the row and wait for its actions.
#[track_caller]
fn actions(app: &mut App) -> Vec<String> {
    press(app, KeyCode::Tab);
    // (the list itself may still change meanwhile: the drives come late)
    until(app, |a| {
        let kind = a.menu.as_ref().map(|m| &m.kind);
        matches!(kind, Some(MenuKind::ServerActions { .. }))
    });
    items(app)
}

#[track_caller]
pub(super) fn choose(app: &mut App, what: &str) {
    let at = actions(app)
        .iter()
        .position(|i| i.contains(what))
        .unwrap_or_else(|| panic!("no {what}: {:?}", items(app)));
    for _ in 0..at {
        press(app, KeyCode::Down);
    }
    press(app, KeyCode::Enter);
}

#[track_caller]
pub(super) fn form(app: &mut App) {
    until(app, |a| a.server_ui.form.is_some());
}

/// Ctrl+S, and wait until the save is over.
#[track_caller]
fn save(app: &mut App) {
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    until(app, |a| a.server_ui.form.as_ref().is_none_or(|f| !f.saving));
}

const TWO: &str = "Host web\n    HostName w.example\n\nHost a b\n    User x\n";

#[test]
fn tab_offers_what_the_row_allows() {
    let mut h = home(TWO);
    let dir = h.t.path().join("adir");
    h.app.drive_source = Source {
        list: Arc::new(move || {
            Some(vec![Drive {
                name: "disk".into(),
                root: dir.clone(),
            }])
        }),
        info: Arc::new(|_| Default::default()),
    };
    let app = &mut h.app;
    on(app, "web");
    assert_eq!(actions(app), ["추가", "편집", "삭제", "에디터로 열기"]);
    press(app, KeyCode::Esc);
    assert_eq!(
        items(app)[app.menu.as_ref().unwrap().menu.cursor],
        "web  (w.example)"
    );
    press(app, KeyCode::Esc);
    // several names on the Host line: the editor only
    on(app, "a");
    keys(app, " ");
    press(app, KeyCode::Backspace);
    on_current(app, "a");
    assert_eq!(actions(app), ["에디터로 열기"]);
    press(app, KeyCode::Esc);
    press(app, KeyCode::Esc);
    for row in ["로컬", "disk"] {
        on(app, row);
        assert_eq!(actions(app), ["추가"], "{row}");
        press(app, KeyCode::Esc);
        press(app, KeyCode::Esc);
    }
    // nothing matches: a server can still be added
    on(app, "로컬");
    keys(app, "zzz");
    press(app, KeyCode::Tab);
    assert_eq!(items(app), ["추가"]);
}

/// The cursor on the row that is exactly `name`, in the open list.
fn on_current(app: &mut App, name: &str) {
    let at = items(app).iter().position(|i| i == name).unwrap();
    press(app, KeyCode::Home);
    while app.menu.as_ref().unwrap().menu.cursor < at {
        press(app, KeyCode::Down);
    }
}

#[test]
fn a_servers_entry_is_opened_or_added_beside_only() {
    let mut h = home("");
    h.app.settings.config.servers = vec![crate::servers::ServerConfig {
        name: Some("prod".into()),
        host: Some("p".into()),
        line: 2,
        ..Default::default()
    }];
    on(&mut h.app, "prod");
    assert_eq!(actions(&mut h.app), ["에디터로 열기", "추가"]);
    press(&mut h.app, KeyCode::Esc);
    press(&mut h.app, KeyCode::Delete);
    h.app.tick();
    assert!(h.app.dialog.is_none() && h.app.status.is_some());
}

#[test]
fn add_writes_the_host_and_shows_it() {
    let mut h = home("Host *\n    User all\n");
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "새서버");
    press(&mut h.app, KeyCode::Tab);
    keys(&mut h.app, "n.example");
    save(&mut h.app);
    assert_eq!(
        h.text(),
        "Host 새서버\n    HostName n.example\n\nHost *\n    User all\n"
    );
    assert_eq!(*h.asked.lock().unwrap(), ["새서버"]);
    let menu = h.app.menu.as_ref().expect("the list is back").menu.clone();
    assert!(menu.items[menu.cursor].starts_with("새서버"), "{menu:?}");
}

#[test]
fn edit_fills_the_form_and_changes_the_lines() {
    let mut h = home("Host web # mine\r\n\tHostName w.example\r\n\tForwardAgent yes\r\n");
    on(&mut h.app, "web");
    choose(&mut h.app, "편집");
    form(&mut h.app);
    let shown = h.app.server_ui.form.as_ref().unwrap();
    assert_eq!((shown.value(0), shown.value(1)), ("web", "w.example"));
    press(&mut h.app, KeyCode::Tab);
    press(&mut h.app, KeyCode::Tab);
    keys(&mut h.app, "me");
    save(&mut h.app);
    assert_eq!(
        h.text(),
        "Host web # mine\r\n\tHostName w.example\r\n\tForwardAgent yes\r\n\tUser me\r\n"
    );
    assert!(h.app.menu.is_some() && h.app.server_ui.form.is_none());
}

#[test]
fn a_file_changed_while_the_form_was_open_is_not_written() {
    let mut h = home(TWO);
    on(&mut h.app, "web");
    choose(&mut h.app, "편집");
    form(&mut h.app);
    fs::write(&h.ssh, "Host web\n    User theirs\n").unwrap();
    keys(&mut h.app, "2");
    save(&mut h.app);
    assert_eq!(h.text(), "Host web\n    User theirs\n");
    let shown = h.app.server_ui.form.as_ref().expect("the form stays");
    assert!(
        shown.error.as_deref().unwrap().contains("바꿔"),
        "{shown:?}"
    );
    press(&mut h.app, KeyCode::Esc);
    assert!(h.app.server_ui.form.is_none() && h.app.menu.is_some());
}

#[test]
fn delete_asks_with_cancel_first() {
    let mut h = home(TWO);
    on(&mut h.app, "web");
    press(&mut h.app, KeyCode::Delete);
    until(&mut h.app, |a| a.dialog.is_some());
    // a bare Enter cancels
    press(&mut h.app, KeyCode::Enter);
    assert!(h.app.dialog.is_none() && h.app.menu.is_some());
    assert_eq!(h.text(), TWO);
    press(&mut h.app, KeyCode::Delete);
    until(&mut h.app, |a| a.dialog.is_some());
    press(&mut h.app, KeyCode::Char('y'));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
    press(&mut h.app, KeyCode::Enter);
    until(&mut h.app, |a| {
        !items(a).iter().any(|i| i.starts_with("web"))
    });
    assert_eq!(h.text(), "Host a b\n    User x\n");
}

/// Press `key` on the row, run the editor that was asked for, and tell its
/// arguments.
#[track_caller]
fn edited(app: &mut App, key: KeyCode, after: impl Fn() + Send + Sync + 'static) -> Vec<String> {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&ran);
    app.editor_vars = (None, Some("vi".into()));
    app.editor_runner = Arc::new(move |argv| {
        *log.lock().unwrap() = argv.iter().map(|a| a.to_string_lossy().into()).collect();
        after();
        Ok(())
    });
    press(app, key);
    until(app, App::has_pending_edit);
    app.run_edit(|edit| Ok(edit()));
    ran.lock().unwrap().clone()
}

/// The place of the entry is looked up first: the editor starts from a tick,
/// when the paste is over.
#[test]
fn the_keys_of_a_paste_open_no_server_in_the_editor() {
    let mut h = home("Host web\n");
    h.app.editor_vars = (None, Some("vi".into()));
    let pasted = |app: &mut App, code: KeyCode| {
        app.status = None;
        app.burst = true;
        press(app, code);
        app.burst = false;
        assert!(!app.has_pending_edit(), "{code:?}");
        let said = app.status.clone().unwrap_or_default();
        assert!(said.contains("한꺼번에"), "{code:?}: {said}");
    };
    on(&mut h.app, "web");
    pasted(&mut h.app, KeyCode::F(4));
    // Enter in the menu of the row
    let at = actions(&mut h.app)
        .iter()
        .position(|i| i.contains("에디터로 열기"))
        .unwrap();
    for _ in 0..at {
        press(&mut h.app, KeyCode::Down);
    }
    pasted(&mut h.app, KeyCode::Enter);
}

#[test]
fn f4_opens_the_file_at_the_line_as_it_is_now_and_the_list_is_read_again() {
    let mut h = home("Include more\n");
    let more = h.ssh.with_file_name("more");
    fs::write(&more, "Host web\n").unwrap();
    on(&mut h.app, "web");
    // moved since the list was read
    fs::write(&more, "# a\n# b\nHost web\n").unwrap();
    let file = more.clone();
    let argv = edited(&mut h.app, KeyCode::F(4), move || {
        fs::write(&file, "Host web\n\nHost fresh\n").unwrap();
    });
    assert_eq!(argv, ["vi", "+3", more.to_str().unwrap()]);
    until(&mut h.app, |a| {
        a.ssh_hosts.iter().any(|x| x.alias == "fresh")
    });
}

#[test]
fn f4_on_a_servers_entry_reads_config_toml_again_for_the_line() {
    let mut h = home("");
    let cfg = h.t.path().join("cfg");
    fs::create_dir(&cfg).unwrap();
    let toml = cfg.join("config.toml");
    fs::write(&toml, "[[servers]]\nname = \"prod\"\nhost = \"p\"\n").unwrap();
    h.app.configure(Some(cfg), None);
    on(&mut h.app, "prod");
    fs::write(&toml, "\n\n[[servers]]\nname = \"prod\"\nhost = \"p\"\n").unwrap();
    let argv = edited(&mut h.app, KeyCode::F(4), || {});
    assert_eq!(argv, ["vi", "+3", toml.to_str().unwrap()]);
}

/// The title ends with what was typed, and the cursor after it.
#[track_caller]
fn narrowed(h: &Home, typed: &str) {
    let title = &h.app.menu.as_ref().unwrap().menu.title;
    let end = format!("{typed}{}", ui::CARET);
    assert!(title.ends_with(&end), "{title}");
}

#[test]
fn letters_narrow_and_the_leader_of_an_unnarrowed_list_has_the_actions() {
    let mut h = home(TWO);
    on(&mut h.app, "web");
    keys(&mut h.app, "e");
    assert!(h.app.server_ui.form.is_none());
    narrowed(&h, "/e");
    // typed once narrowing: a path of Windows has a backslash
    keys(&mut h.app, "\\");
    narrowed(&h, "/e\\");
    press(&mut h.app, KeyCode::Backspace);
    press(&mut h.app, KeyCode::Backspace);
    keys(&mut h.app, "\\a");
    form(&mut h.app);
    press(&mut h.app, KeyCode::Esc);
    on_current(&mut h.app, "web  (w.example)");
    keys(&mut h.app, "\\e");
    form(&mut h.app);
    assert_eq!(h.app.server_ui.form.as_ref().unwrap().value(0), "web");
}

#[test]
fn the_form_is_drawn_over_the_screen_and_takes_the_keys() {
    let mut h = home("");
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    t.draw(|f| h.app.draw(f)).unwrap();
    let shown: String = t
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(shown.contains("IdentityFile"), "{shown}");
    let cwd = h.app.panels[0].cwd.clone();
    // keys of the panel are text of the form
    keys(&mut h.app, "q");
    keys(&mut h.app, "ux");
    assert!(h.app.running);
    assert_eq!(h.app.panels[0].cwd, cwd);
    assert_eq!(h.app.server_ui.form.as_ref().unwrap().value(0), "qux");
}

#[test]
fn the_help_names_the_keys() {
    let help = crate::help_table::to_lines(&[crate::screen::location_section(
        &crate::leader::Leader::default(),
    )])
    .join("\n");
    for k in ["Tab", "Delete", "F4"] {
        assert!(help.contains(k), "{k}\n{help}");
    }
}

#[test]
fn a_letter_bound_to_delete_or_edit_still_narrows() {
    let mut h = home(TWO);
    let cfg = h.t.path().join("cfg");
    fs::create_dir(&cfg).unwrap();
    fs::write(
        cfg.join("config.toml"),
        "[keys]\npreset = \"vim\"\n[keys.menu]\ndelete = [\"d\", \"Delete\"]\nedit = [\"e\", \"F4\"]\n",
    )
    .unwrap();
    h.app.configure(Some(cfg), None);
    on(&mut h.app, "web");
    keys(&mut h.app, "de");
    narrowed(&h, "/de");
    assert!(h.app.status.is_none() && h.app.dialog.is_none());
}

#[test]
fn f4_is_a_key_of_the_list_with_the_vim_preset() {
    let vim = crate::keymap::Keymap::preset("vim").unwrap();
    let f4 = KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE);
    assert_eq!(vim.lookup(Context::Menu, &f4), Some(Action::Edit));
}

#[test]
fn the_first_host_can_be_added_with_no_ssh_folder() {
    let mut h = home("");
    fs::remove_dir_all(h.ssh.parent().unwrap()).unwrap();
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "web");
    save(&mut h.app);
    assert_eq!(h.text(), "Host web\n");
}

#[test]
fn an_enter_read_with_other_keys_does_not_save() {
    let mut h = home("");
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "web");
    press(&mut h.app, KeyCode::BackTab);
    h.app.burst = true;
    press(&mut h.app, KeyCode::Enter);
    let shown = h.app.server_ui.form.as_ref().unwrap();
    assert!(!shown.saving && shown.field == 4, "{shown:?}");
}

#[test]
fn closing_the_actions_returns_to_the_same_row() {
    let mut h = home(TWO);
    let dir = h.t.path().join("adir");
    h.app.drive_source = Source {
        list: Arc::new(move || {
            Some(vec![Drive {
                name: "disk".into(),
                root: dir.clone(),
            }])
        }),
        info: Arc::new(|_| Default::default()),
    };
    on(&mut h.app, "disk");
    actions(&mut h.app);
    press(&mut h.app, KeyCode::Esc);
    assert_eq!(h.app.menu.as_ref().unwrap().menu.cursor, 1);
}

#[test]
fn the_panel_cursor_stays_after_the_editor() {
    let mut h = home("Host web\n");
    // a file of the panel with the name of the ssh config
    fs::write(h.t.path().join("config"), "").unwrap();
    h.app.panels[0].reload();
    press(&mut h.app, KeyCode::Home);
    on(&mut h.app, "web");
    edited(&mut h.app, KeyCode::F(4), || {});
    settle(&mut h.app);
    assert_eq!(name_at(&h.app, 0), "..");
}

#[test]
fn esc_and_left_go_back_one_level_to_the_list() {
    let mut h = home(TWO);
    on(&mut h.app, "web");
    let row = h.app.menu.as_ref().unwrap().menu.cursor;
    let in_list = |app: &App| {
        app.dialog.is_none()
            && app.server_ui.form.is_none()
            && app.menu.as_ref().is_some_and(|m| {
                matches!(m.kind, MenuKind::Location { .. }) && m.menu.cursor == row
            })
    };
    for back in [KeyCode::Esc, KeyCode::Left] {
        // the action menu
        actions(&mut h.app);
        press(&mut h.app, back);
        assert!(in_list(&h.app), "menu, {back:?}");
        // the form
        choose(&mut h.app, "편집");
        form(&mut h.app);
        press(&mut h.app, KeyCode::Home);
        press(&mut h.app, back);
        assert!(in_list(&h.app), "form, {back:?}");
        // the delete question
        press(&mut h.app, KeyCode::Delete);
        until(&mut h.app, |a| a.dialog.is_some());
        press(&mut h.app, back);
        assert!(in_list(&h.app), "delete, {back:?}");
    }
    assert_eq!(h.text(), TWO);
}

#[test]
fn left_moves_in_a_field_and_keeps_what_was_typed() {
    let mut h = home("");
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "ab");
    for _ in 0..4 {
        press(&mut h.app, KeyCode::Left);
    }
    let shown = h.app.server_ui.form.as_ref().expect("still there");
    assert_eq!(shown.value(0), "ab");
}

#[test]
fn an_answer_does_not_replace_a_dialog_that_came_meanwhile() {
    let mut h = home(TWO);
    on(&mut h.app, "web");
    press(&mut h.app, KeyCode::Delete);
    let other = Dialog::confirm("other", Vec::new());
    h.app.dialog = Some((other.clone(), PendingAction::Notice));
    until(&mut h.app, |a| !a.server_ui.busy());
    assert_eq!(h.app.dialog, Some((other, PendingAction::Notice)));
}

#[test]
fn a_save_does_not_wait_on_the_ui_thread() {
    let mut h = home("");
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    h.app.server_ui.run = Arc::new(move |_| {
        let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(30));
        Ran::Said(String::new())
    });
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "web");
    let started = Instant::now();
    h.app
        .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    h.app.tick();
    assert!(h.app.server_ui.form.as_ref().is_some_and(|f| f.saving));
    // the keys are taken, and the form stays for the answer
    press(&mut h.app, KeyCode::Esc);
    press(&mut h.app, KeyCode::Left);
    assert!(h.app.server_ui.form.as_ref().is_some_and(|f| f.saving));
    assert!(started.elapsed() < Duration::from_secs(20));
    release.send(()).unwrap();
    until(&mut h.app, |a| !a.server_ui.busy());
}

/// An `ssh -G` that waits to be told what to answer.
fn held(app: &mut App) -> std::sync::mpsc::Sender<Ran> {
    let (answer, hold) = std::sync::mpsc::channel::<Ran>();
    let hold = Mutex::new(hold);
    app.server_ui.run = Arc::new(move |_| {
        let wait = Duration::from_secs(30);
        hold.lock()
            .unwrap()
            .recv_timeout(wait)
            .unwrap_or(Ran::Said(String::new()))
    });
    answer
}

/// The form of a new host `web`, saved and not answered yet.
fn saving(h: &mut Home) -> std::sync::mpsc::Sender<Ran> {
    let answer = held(&mut h.app);
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "web");
    h.app
        .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    answer
}

#[test]
fn a_job_past_its_limit_is_given_up_and_never_writes() {
    let mut h = home("Host a\n");
    let answer = saving(&mut h);
    // (only now: the reads that opened the form take as long as they take)
    h.app.server_ui.limit = Duration::from_millis(50);
    until(&mut h.app, |a| !a.server_ui.busy());
    let shown = h.app.server_ui.form.as_ref().expect("the form stays");
    assert!(!shown.saving);
    assert!(
        shown.error.as_deref().unwrap().contains("읽지 못"),
        "{shown:?}"
    );
    answer.send(Ran::Said(String::new())).unwrap();
    // (a check after that one is not waited for either)
    drop(answer);
    until(&mut h.app, |a| a.server_ui.live_jobs() == 0);
    assert_eq!(h.text(), "Host a\n");
}

#[test]
fn quitting_in_the_check_of_the_main_config_writes_nothing() {
    let mut h = home("Host a\n");
    let answer = saving(&mut h);
    let mut err = Vec::new();
    h.app.quit_server_write(Duration::from_millis(50), &mut err);
    answer.send(Ran::Said(String::new())).unwrap();
    // (a check after that one is not waited for either)
    drop(answer);
    until(&mut h.app, |a| a.server_ui.live_jobs() == 0);
    assert_eq!(h.text(), "Host a\n");
}

#[test]
fn quitting_waits_for_an_included_file_to_be_put_back() {
    let mut h = home("Include more\n");
    let more = h.ssh.with_file_name("more");
    fs::write(&more, "Host web\n").unwrap();
    let answer = held(&mut h.app);
    on(&mut h.app, "web");
    choose(&mut h.app, "편집");
    form(&mut h.app);
    press(&mut h.app, KeyCode::Tab);
    keys(&mut h.app, "new");
    h.app
        .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    replaced(&more, "Host web\n");
    // ssh rejects the new one, then reads the old one
    let later = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        answer.send(Ran::Failed("bad".into())).unwrap();
        answer.send(Ran::Said(String::new())).unwrap();
    });
    let mut err = Vec::new();
    h.app.quit_server_write(Duration::from_secs(30), &mut err);
    assert_eq!(fs::read_to_string(&more).unwrap(), "Host web\n");
    later.join().unwrap();
}

#[test]
fn quitting_during_a_save_is_refused() {
    let mut h = home("");
    h.app.settings.confirm_quit = false;
    let answer = saving(&mut h);
    h.app.request_quit();
    assert!(h.app.running, "refused");
    let kept = h.app.blockers();
    assert_eq!(kept.len(), 1, "the save is what blocks, and it is named");
    assert!(h.app.dialog.is_none(), "no quit question");
    drop(answer);
}

#[test]
fn a_worker_that_dies_leaves_the_form_to_say_so() {
    let mut h = home("");
    h.app.server_ui.run = Arc::new(|_| panic!("the check blew up"));
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "web");
    save(&mut h.app);
    let shown = h.app.server_ui.form.as_ref().expect("the form stays");
    assert!(
        shown.error.as_deref().unwrap().contains("확인"),
        "{shown:?}"
    );
}

#[test]
fn a_delete_that_cannot_run_is_told() {
    let mut h = home(TWO);
    on(&mut h.app, "web");
    press(&mut h.app, KeyCode::Delete);
    until(&mut h.app, |a| a.dialog.is_some());
    let _busy = h.app.server_ui.occupy();
    press(&mut h.app, KeyCode::Char('y'));
    std::thread::sleep(Duration::from_millis(crate::dialog::SETTLE_MS + 50));
    press(&mut h.app, KeyCode::Enter);
    let status = h.app.status.clone().unwrap_or_default();
    assert!(
        status.contains("삭제하지") && status.contains("web"),
        "{status}"
    );
    assert_eq!(h.text(), TWO);
}

#[test]
fn a_job_speaks_the_language_of_the_screen() {
    use crate::i18n::{Lang, with_lang};
    let mut h = home("");
    let (said, heard) = std::sync::mpsc::channel();
    with_lang(Lang::En, || {
        h.app.spawn_server_job(false, move |_| {
            said.send(crate::i18n::lang()).unwrap();
            crate::app::server_glue::Done::Entry {
                name: String::new(),
                file: PathBuf::new(),
                line: None,
            }
        })
    });
    let lang = heard.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(lang == Lang::En);
}

/// hdir as root: a config that is a user's link is not written, and both the
/// form and the status say why.
#[cfg(unix)]
#[test]
fn root_is_told_why_a_linked_config_is_left_alone() {
    let mut h = home("");
    let real = h.t.path().join("real");
    fs::write(&real, TWO).unwrap();
    fs::remove_file(&h.ssh).unwrap();
    std::os::unix::fs::symlink(&real, &h.ssh).unwrap();
    h.app.server_ui.user = 0;
    on(&mut h.app, "web");
    press(&mut h.app, KeyCode::Delete);
    until(&mut h.app, |a| {
        a.status.as_ref().is_some_and(|s| s.contains("root"))
    });
    assert!(h.app.dialog.is_none());
    press(&mut h.app, KeyCode::Esc);
    on(&mut h.app, "로컬");
    choose(&mut h.app, "추가");
    form(&mut h.app);
    keys(&mut h.app, "new");
    save(&mut h.app);
    let shown = h.app.server_ui.form.as_ref().expect("the form stays");
    assert!(
        shown.error.as_deref().unwrap().contains("root"),
        "{shown:?}"
    );
    assert_eq!(fs::read_to_string(&real).unwrap(), TWO);
}

/// Wait until a save has put something else than `old` in `path`, and give
/// what it put there. While it is being replaced, Windows says the file is
/// missing or in use: not yet.
#[track_caller]
fn replaced(path: &Path, old: &str) -> String {
    let start = Instant::now();
    loop {
        match fs::read_to_string(path) {
            Ok(text) if text != old => return text,
            _ => {}
        }
        assert!(start.elapsed() < Duration::from_secs(30), "not written");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// An included file written, and `ssh -G` not yet done.
fn writing(h: &mut Home) -> (std::sync::mpsc::Sender<Ran>, PathBuf) {
    let more = h.ssh.with_file_name("more");
    fs::write(&more, "Host web\n").unwrap();
    let answer = held(&mut h.app);
    on(&mut h.app, "web");
    choose(&mut h.app, "편집");
    form(&mut h.app);
    press(&mut h.app, KeyCode::Tab);
    keys(&mut h.app, "new");
    h.app
        .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    replaced(&more, "Host web\n");
    (answer, more)
}

#[test]
fn quitting_gives_a_running_save_ten_seconds() {
    let mut h = home("Include more\n");
    let (answer, more) = writing(&mut h);
    let later = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5500));
        let _ = answer.send(Ran::Failed("bad".into()));
        let _ = answer.send(Ran::Said(String::new()));
    });
    crate::startup::finish(&mut h.app, None, Ok(()));
    assert_eq!(fs::read_to_string(&more).unwrap(), "Host web\n");
    later.join().unwrap();
}

#[test]
fn an_edit_during_a_save_that_hangs_is_refused_as_such() {
    let mut h = home("Include more\n");
    let (answer, more) = writing(&mut h);
    press(&mut h.app, KeyCode::Esc);
    assert!(h.app.server_ui.form.is_some(), "a save under way keeps it");
    // one that hangs does not keep the user in the form
    h.app.server_ui.limit = Duration::ZERO;
    for _ in 0..5 {
        h.app.tick();
    }
    // (the replace is over: the new content could be read)
    let written = replaced(&more, "Host web\n");
    press(&mut h.app, KeyCode::Esc);
    assert!(h.app.server_ui.form.is_none());
    press(&mut h.app, KeyCode::Delete);
    let status = h.app.status.clone().unwrap_or_default();
    assert!(status.contains("이전 저장"), "{status}");
    assert_eq!(fs::read_to_string(&more).unwrap(), written);
    drop(answer);
}

#[test]
fn quitting_past_a_write_says_to_check_the_config() {
    let mut h = home("Include more\n");
    let (answer, _) = writing(&mut h);
    let mut err = Vec::new();
    assert!(!h.app.quit_server_write(Duration::from_millis(50), &mut err));
    let said = String::from_utf8(err).unwrap();
    assert!(said.contains("확인하세요"), "{said}");
    drop(answer);
}

#[test]
fn a_save_that_was_stuck_starts_the_next_one_afresh() {
    let mut h = home("Include more\n");
    let (answer, _) = writing(&mut h);
    h.app.server_ui.limit = Duration::ZERO;
    until(&mut h.app, |a| {
        a.server_ui.form.as_ref().is_some_and(|f| f.stuck)
    });
    answer.send(Ran::Failed("bad".into())).unwrap();
    answer.send(Ran::Said(String::new())).unwrap();
    until(&mut h.app, |a| !a.server_ui.busy());
    let form = h.app.server_ui.form.as_ref().expect("the form stays");
    assert!(!form.saving && !form.stuck, "{form:?}");
}
