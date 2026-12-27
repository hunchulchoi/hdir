use super::*;
use std::cell::Cell;

thread_local! {
    static BASE: Instant = Instant::now();
    static CLOCK_MS: Cell<u64> = const { Cell::new(1_000_000) };
}

fn fake_mono() -> Instant {
    BASE.with(|b| *b) + Duration::from_millis(CLOCK_MS.with(Cell::get))
}

fn later(ms: u64) {
    CLOCK_MS.with(|c| c.set(c.get() + ms));
}

fn alt(app: &mut App, c: char) {
    press_mods(app, KeyCode::Char(c), KeyModifiers::ALT);
}

fn configured_app() -> (TempDir, TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("note.txt"), "hi").unwrap();
    fs::write(dir.path().join("it's a 한글.txt"), "hi").unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(cfg.path().to_path_buf()), None);
    // typed keys here come at once: no paste guard unless a test asks
    app.palette_paste_gap = Duration::ZERO;
    (dir, cfg, app)
}

fn on_file(app: &mut App, name: &str) {
    let pos = app.panels[0]
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap_or_else(|| panic!("{name} listed"));
    app.panels[0].cursor = pos;
}

fn saved(cfg: &TempDir) -> String {
    fs::read_to_string(crate::aliases::aliases_file(cfg.path())).unwrap_or_default()
}

#[test]
fn alias_the_mouse_goes_to_a_row() {
    let (_d, _cfg, mut app) = configured_app();
    for name in ["one", "two", "three"] {
        app.aliases.add(name, "ls").unwrap();
    }
    alt(&mut app, 'a');
    super::mouse::rows_take_the_cursor(&mut app, 3);
}

#[test]
fn alt_a_opens_the_popup_which_takes_the_keys_and_alt_a_or_esc_closes_it() {
    let (_d, _cfg, mut app) = configured_app();
    assert!(!app.takes_keys());
    alt(&mut app, 'a');
    assert!(app.alias_view.is_some() && app.takes_keys());
    // a panel key does nothing to the panel under it
    let cursor = app.panels[0].cursor;
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(app.panels[0].cursor, cursor);
    alt(&mut app, 'a');
    assert!(app.alias_view.is_none());
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Esc);
    assert!(app.alias_view.is_none() && !app.takes_keys());
}

#[test]
fn the_main_menu_has_the_entry() {
    let (_d, _cfg, mut app) = configured_app();
    app.open_main_menu();
    assert!(menu_items(&app)[MENU_ALIASES].contains("\\ a"));
    for _ in 0..MENU_ALIASES {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.alias_view.is_some() && app.menu.is_none());
}

#[test]
fn add_edit_rename_move_and_delete_are_saved_off_the_ui_thread() {
    let (_d, cfg, mut app) = configured_app();
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "gs");
    press(&mut app, KeyCode::Enter);
    type_str(&mut app, "git status -sb");
    press(&mut app, KeyCode::Enter);
    assert!(app.alias_view.as_ref().unwrap().form.is_none());
    assert_eq!(app.aliases.get("gs").unwrap().cmd, "git status -sb");
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(saved(&cfg).contains("git status -sb"));
    let sh = fs::read_to_string(crate::aliases::sh_file(cfg.path())).unwrap();
    assert!(sh.contains("alias gs='git status -sb'"), "{sh}");
    let ps1 = fs::read_to_string(crate::aliases::ps1_file(cfg.path())).unwrap();
    assert!(ps1.contains("git status -sb @args"), "{ps1}");

    // a second one, then rename the first (it keeps its place)
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "ll");
    press(&mut app, KeyCode::Enter);
    type_str(&mut app, "ls -la");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    type_str(&mut app, "st");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let names: Vec<_> = app
        .aliases
        .entries()
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, ["st", "ll"]);
    // Shift+Down moves it below
    press_mods(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    let names: Vec<_> = app
        .aliases
        .entries()
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, ["ll", "st"]);
    assert!(app.flush_aliases(Duration::from_secs(30)));
    let toml = saved(&cfg);
    assert!(
        toml.find("\"ll\"").unwrap() < toml.find("\"st\"").unwrap(),
        "{toml}"
    );
    let sh = fs::read_to_string(crate::aliases::sh_file(cfg.path())).unwrap();
    assert!(!sh.contains("alias gs="), "{sh}");
}

#[test]
fn a_name_used_by_another_alias_is_refused_in_the_form() {
    let (_d, cfg, mut app) = configured_app();
    app.aliases.add("gs", "git status").unwrap();
    app.aliases.add("ll", "ls -la").unwrap();
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    type_str(&mut app, "gs");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let form = app.alias_view.as_ref().unwrap().form.as_ref().unwrap();
    assert!(form.error.is_some());
    assert_eq!(form.name, "gs");
    assert_eq!(app.aliases.get("gs").unwrap().cmd, "git status");
    assert_eq!(app.aliases.entries().len(), 2);
    assert!(app.flush_aliases(Duration::ZERO));
    assert_eq!(saved(&cfg), "", "nothing was saved");
}

#[test]
fn delete_asks_first_naming_the_alias_and_cancel_is_the_default() {
    let (_d, cfg, mut app) = configured_app();
    app.aliases.add("gs", "git status").unwrap();
    app.aliases.add("kor", "echo 한글").unwrap();
    app.mono = fake_mono;
    app.mono_epoch = BASE.with(|b| *b);
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Delete);
    let asked = match &app.dialog {
        Some((
            Dialog::Choice {
                message,
                selected,
                danger,
                ..
            },
            PendingAction::AliasDelete { name },
        )) => {
            assert_eq!((*selected, *danger), (1, true), "Cancel is highlighted");
            assert_eq!(name, "kor");
            message.join(" ")
        }
        other => panic!("no question: {other:?}"),
    };
    assert!(asked.contains("kor"), "{asked}");
    // a bare Enter deletes nothing; the popup is still there
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.alias_view.is_some());
    assert_eq!(app.aliases.entries().len(), 2);
    // Esc too
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.aliases.entries().len(), 2);
    // y moves to Delete and Enter confirms (after the settle time)
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Char('y'));
    later(1000);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.aliases.entries().len(), 1);
    assert!(app.aliases.get("kor").is_none());
    // the popup stays, its cursor on a row that is there
    assert_eq!(app.alias_view.as_ref().unwrap().cursor, 0);
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(!saved(&cfg).contains("kor"));
    assert!(saved(&cfg).contains("gs"));
}

#[test]
fn colon_opens_the_command_line_with_the_name_and_runs_nothing() {
    let (_d, _cfg, mut app) = configured_app();
    app.aliases.add("gs", "git status").unwrap();
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Char(':'));
    assert!(app.alias_view.is_none());
    let line = app.cmdline.as_ref().expect("the command line is open");
    assert_eq!((line.value.as_str(), line.cursor), ("gs ", 3));
    assert!(app.pending_shell.is_none());
    type_str(&mut app, "-s");
    press(&mut app, KeyCode::Enter);
    let job = app.pending_shell.take().expect("the line ran");
    assert_eq!(job.cmd.as_deref(), Some("git status -s"));
    // the history keeps what was typed
    assert_eq!(
        app.cmd_history.items().last().map(String::as_str),
        Some("gs -s")
    );
}

#[test]
fn the_command_line_expands_the_first_word_once_and_quotes_for_the_shell() {
    let (_d, _cfg, mut app) = configured_app();
    app.aliases.add("gs", "git status -sb").unwrap();
    app.aliases.add("show", "echo {file}").unwrap();
    app.aliases.add("all", "echo {sel}").unwrap();
    app.aliases.add("wc", "git status -s").unwrap();
    app.aliases.add("loop", "wc {name}").unwrap();
    app.shell_path = OsString::from("/bin/sh");
    app.run_command_line("gs --porcelain");
    assert_eq!(
        app.pending_shell.take().and_then(|j| j.cmd).as_deref(),
        Some("git status -sb --porcelain")
    );
    on_file(&mut app, "it's a 한글.txt");
    app.run_command_line("show");
    assert_eq!(
        app.pending_shell.take().and_then(|j| j.cmd).as_deref(),
        Some("echo 'it'\\''s a 한글.txt'")
    );
    // one pass only: the result is not an alias again
    app.run_command_line("loop");
    assert_eq!(
        app.pending_shell.take().and_then(|j| j.cmd).as_deref(),
        Some("wc 'it'\\''s a 한글'")
    );
    // powershell doubles the quote, cmd.exe has no safe quoting
    app.shell_path = OsString::from("pwsh");
    app.run_command_line("show");
    assert_eq!(
        app.pending_shell.take().and_then(|j| j.cmd).as_deref(),
        Some("echo 'it''s a 한글.txt'")
    );
    app.shell_path = OsString::from("cmd.exe");
    app.run_command_line("show");
    assert!(app.pending_shell.is_none() && app.status.is_some());
    app.run_command_line("gs");
    assert_eq!(
        app.pending_shell.take().and_then(|j| j.cmd).as_deref(),
        Some("git status -sb")
    );
}

#[test]
fn selected_files_fill_sel_and_a_missing_value_refuses_the_command() {
    let (_d, _cfg, mut app) = configured_app();
    app.aliases.add("all", "tar cf out.tar {sel}").unwrap();
    app.aliases.add("rmf", "rm -rf {dir}/{file}").unwrap();
    app.shell_path = OsString::from("/bin/sh");
    // the cursor on `..`: there is no file, and rm must not run
    app.panels[0].cursor = 0;
    assert_eq!(name_at(&app, 0), "..");
    app.status = None;
    app.run_command_line("rmf");
    assert!(app.pending_shell.is_none());
    let why = app.status.clone().unwrap();
    assert!(why.contains("{file}"), "{why}");
    app.run_command_line("all");
    assert!(app.pending_shell.is_none());
    // selected files, in the listing's order
    on_file(&mut app, "note.txt");
    press(&mut app, KeyCode::Char(' '));
    on_file(&mut app, "it's a 한글.txt");
    press(&mut app, KeyCode::Char(' '));
    app.run_command_line("all");
    let cmd = app.pending_shell.take().unwrap().cmd.unwrap();
    assert!(
        cmd.starts_with("tar cf out.tar ") && cmd.contains("'note.txt'"),
        "{cmd}"
    );
    assert!(cmd.contains("'it'\\''s a 한글.txt'"), "{cmd}");
    // only the files that are selected, not the one under the cursor
    on_file(&mut app, "sub");
    app.run_command_line("all");
    let cmd = app.pending_shell.take().unwrap().cmd.unwrap();
    assert!(cmd.contains("'note.txt'"), "{cmd}");
    assert!(cmd.contains("'it'\\''s a 한글.txt'"), "{cmd}");
    assert!(
        !cmd.contains("sub"),
        "unselected cursor file left out: {cmd}"
    );
    assert_eq!(cmd.matches("'note.txt'").count(), 1, "{cmd}");
}

#[test]
fn an_alias_that_is_cd_moves_the_panel_like_the_command_line_does() {
    let (d, _cfg, mut app) = configured_app();
    app.aliases.add("gosub", "cd sub").unwrap();
    app.run_command_line("gosub");
    assert!(app.pending_shell.is_none());
    // macOS: the temp folder is behind a link, and cd resolves it
    let sub = d.path().join("sub").canonicalize().unwrap();
    wait_until("the panel is in sub", || {
        app.tick();
        app.active_panel().cwd.canonicalize().ok().as_ref() == Some(&sub)
    });
}

#[test]
fn saved_aliases_load_again_and_an_unreadable_file_is_kept_before_a_save() {
    let (_d, cfg, mut app) = configured_app();
    app.aliases.add("gs", "git status").unwrap();
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "ll");
    press(&mut app, KeyCode::Enter);
    type_str(&mut app, "ls");
    press(&mut app, KeyCode::Enter);
    assert!(app.flush_aliases(Duration::from_secs(30)));
    let dir2 = tempfile::tempdir().unwrap();
    let mut again = App::new(dir2.path().to_path_buf(), dir2.path().to_path_buf());
    again.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(again.aliases, app.aliases);

    // a file that is not valid: warned, kept as .bak, then replaced
    let bad = tempfile::tempdir().unwrap();
    fs::write(crate::aliases::aliases_file(bad.path()), "not [[[ toml").unwrap();
    let mut broken = App::new(dir2.path().to_path_buf(), dir2.path().to_path_buf());
    broken.configure(Some(bad.path().to_path_buf()), None);
    assert!(broken.aliases.is_empty());
    assert!(
        broken
            .settings
            .warnings
            .iter()
            .any(|w| w.contains("aliases.toml"))
    );
    alt(&mut broken, 'a');
    press(&mut broken, KeyCode::Char('a'));
    type_str(&mut broken, "gs");
    press(&mut broken, KeyCode::Enter);
    type_str(&mut broken, "git status");
    press(&mut broken, KeyCode::Enter);
    assert!(broken.flush_aliases(Duration::from_secs(5)));
    let kept = fs::read_to_string(bad.path().join("aliases.toml.bak")).unwrap();
    assert_eq!(kept, "not [[[ toml");
    assert!(saved(&bad).contains("git status"));
}

fn status_has(app: &mut App, needle: &str) {
    wait_until(needle, || {
        app.tick();
        app.status.as_deref().is_some_and(|s| s.contains(needle))
    });
}

#[test]
fn a_file_another_window_changed_is_kept_numbered_before_the_save() {
    let (_d, cfg, mut app) = configured_app();
    let toml = crate::aliases::aliases_file(cfg.path());
    app.aliases.add("one", "echo 1").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    // nothing else touched it: no copy
    app.aliases.add("two", "echo 2").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(!cfg.path().join("aliases.toml.bak").exists());
    // the other window writes
    let theirs = "[[alias]]\nname = \"theirs\"\ncmd = \"echo x\"\n";
    fs::write(&toml, theirs).unwrap();
    app.aliases.add("three", "echo 3").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    status_has(&mut app, "aliases.toml.bak");
    assert_eq!(
        fs::read_to_string(cfg.path().join("aliases.toml.bak")).unwrap(),
        theirs
    );
    assert!(saved(&cfg).contains("three"));
    // and again: the next copy has its own number
    fs::write(&toml, "[[alias]]\nname = \"more\"\ncmd = \"y\"\n").unwrap();
    app.aliases.add("four", "echo 4").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(cfg.path().join("aliases.toml.bak.1").exists());
    assert_eq!(
        fs::read_to_string(cfg.path().join("aliases.toml.bak")).unwrap(),
        theirs,
        "the first copy is not replaced"
    );
}

#[test]
fn an_entry_skipped_at_load_is_kept_aside_and_a_broken_file_gets_a_numbered_copy() {
    let cfg = tempfile::tempdir().unwrap();
    let toml = crate::aliases::aliases_file(cfg.path());
    let text =
        "[[alias]]\nname = \"ok\"\ncmd = \"echo 1\"\n[[alias]]\nname = \"1bad\"\ncmd = \"x\"\n";
    fs::write(&toml, text).unwrap();
    // a copy from before is already there
    fs::write(cfg.path().join("aliases.toml.bak"), "older").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(app.aliases.entries().len(), 1);
    app.aliases.add("two", "echo 2").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert_eq!(
        fs::read_to_string(cfg.path().join("aliases.toml.bak")).unwrap(),
        "older"
    );
    assert_eq!(
        fs::read_to_string(cfg.path().join("aliases.toml.bak.1")).unwrap(),
        text
    );
    assert!(!saved(&cfg).contains("1bad"));
}

#[test]
fn a_stale_shell_script_is_regenerated_at_start_but_a_broken_file_is_left_alone() {
    let cfg = tempfile::tempdir().unwrap();
    let mut store = crate::aliases::AliasStore::default();
    store.add("gs", "git status").unwrap();
    fs::write(
        crate::aliases::aliases_file(cfg.path()),
        crate::aliases::aliases_toml(&store),
    )
    .unwrap();
    fs::write(crate::aliases::sh_file(cfg.path()), "old").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert_eq!(
        fs::read_to_string(crate::aliases::sh_file(cfg.path())).unwrap(),
        crate::aliases::render_sh(&store)
    );
    assert!(crate::aliases::fish_file(cfg.path()).exists());
    assert!(crate::aliases::ps1_file(cfg.path()).exists());
    // no aliases.toml: nothing is written
    let none = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(none.path().to_path_buf()), None);
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(!crate::aliases::sh_file(none.path()).exists());
    // a file that does not parse: the scripts stay as they are
    let bad = tempfile::tempdir().unwrap();
    fs::write(crate::aliases::aliases_file(bad.path()), "not [[[ toml").unwrap();
    fs::write(crate::aliases::sh_file(bad.path()), "keep").unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.configure(Some(bad.path().to_path_buf()), None);
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert_eq!(
        fs::read_to_string(crate::aliases::sh_file(bad.path())).unwrap(),
        "keep"
    );
}

#[test]
fn the_keys_of_a_paste_after_the_form_saved_reach_neither_the_table_nor_the_command_line() {
    let (_d, _cfg, mut app) = configured_app();
    app.mono = fake_mono;
    app.mono_epoch = fake_mono();
    app.palette_paste_gap = Duration::from_millis(30);
    app.palette_settle = Duration::from_millis(700);
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "gs");
    press(&mut app, KeyCode::Enter);
    type_str(&mut app, "git status");
    press(&mut app, KeyCode::Enter); // saves; the form closes
    assert!(app.alias_view.as_ref().unwrap().form.is_none());
    // the rest of the paste, in the same instant: Enter would edit,
    // Delete would ask to delete, `:` would open the command line
    for k in [KeyCode::Enter, KeyCode::Delete, KeyCode::Char(':')] {
        press(&mut app, k);
    }
    assert!(app.alias_view.as_ref().unwrap().form.is_none(), "no form");
    assert!(app.dialog.is_none(), "no question");
    assert!(app.cmdline.is_none(), "no command line");
    assert_eq!(app.aliases.entries().len(), 1);
    // Esc is never dropped
    press(&mut app, KeyCode::Esc);
    assert!(app.alias_view.is_none());
    // keys read in a burst shortly after count as pasted, then not
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "ll");
    press(&mut app, KeyCode::Enter);
    type_str(&mut app, "ls");
    press(&mut app, KeyCode::Enter);
    later(100);
    app.burst = true;
    press(&mut app, KeyCode::Delete);
    app.burst = false;
    assert!(app.dialog.is_none(), "burst key dropped");
    later(700);
    app.burst = true;
    press(&mut app, KeyCode::Delete);
    app.burst = false;
    assert!(app.dialog.is_some(), "settled: a real key");
}

#[test]
fn a_shell_file_that_fails_still_counts_the_toml_as_known() {
    let (_d, cfg, mut app) = configured_app();
    // a folder where a script goes: replacing it fails
    fs::create_dir(crate::aliases::fish_file(cfg.path())).unwrap();
    app.aliases.add("one", "echo 1").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(saved(&cfg).contains("echo 1"), "the toml was written");
    fs::remove_dir(crate::aliases::fish_file(cfg.path())).unwrap();
    app.aliases.add("two", "echo 2").unwrap();
    app.save_aliases();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert!(
        !cfg.path().join("aliases.toml.bak").exists(),
        "the file was ours: no copy"
    );
    assert!(saved(&cfg).contains("echo 2"));
}

#[test]
fn every_dropped_key_of_a_paste_pushes_the_end_out() {
    let (_d, _cfg, mut app) = configured_app();
    app.mono = fake_mono;
    app.mono_epoch = fake_mono();
    app.palette_paste_gap = Duration::from_millis(30);
    app.palette_settle = Duration::from_millis(700);
    alt(&mut app, 'a');
    press(&mut app, KeyCode::Char('a'));
    type_str(&mut app, "gs");
    press(&mut app, KeyCode::Enter);
    type_str(&mut app, "git status");
    press(&mut app, KeyCode::Enter);
    // a slow paste: each key 20 ms after the last, 60 ms in all
    for _ in 0..3 {
        later(20);
        press(&mut app, KeyCode::Delete);
        assert!(app.dialog.is_none(), "still part of the paste");
    }
    later(40);
    press(&mut app, KeyCode::Delete);
    assert!(app.dialog.is_some(), "a person's key");
}

#[test]
fn start_up_regeneration_follows_the_file_as_another_window_left_it() {
    let cfg = tempfile::tempdir().unwrap();
    let mut first = crate::aliases::AliasStore::default();
    first.add("gs", "git status").unwrap();
    fs::write(
        crate::aliases::aliases_file(cfg.path()),
        crate::aliases::aliases_toml(&first),
    )
    .unwrap();
    fs::write(crate::aliases::sh_file(cfg.path()), "old").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.alias_regen_at_start = false;
    app.configure(Some(cfg.path().to_path_buf()), None);
    assert_eq!(app.aliases, first);
    // another window saves before the queued job runs
    let mut second = first.clone();
    second.add("ll", "ls -la").unwrap();
    fs::write(
        crate::aliases::aliases_file(cfg.path()),
        crate::aliases::aliases_toml(&second),
    )
    .unwrap();
    app.queue_alias_regen();
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert_eq!(
        fs::read_to_string(crate::aliases::sh_file(cfg.path())).unwrap(),
        crate::aliases::render_sh(&second),
        "the scripts follow the file, not the list this window loaded"
    );
    assert_eq!(
        fs::read_to_string(crate::aliases::ps1_file(cfg.path())).unwrap(),
        crate::aliases::render_ps1(&second)
    );
}

#[test]
fn the_exit_wait_is_longer_than_all_the_retries() {
    let pauses: Duration = (0..crate::aliases::SAVE_ATTEMPTS - 1)
        .map(crate::aliases::retry_pause)
        .sum();
    assert!(pauses < crate::aliases::SAVE_WAIT, "{pauses:?}");
}

#[test]
fn many_quick_changes_end_with_the_newest_list_on_disk() {
    let (_d, cfg, mut app) = configured_app();
    for i in 0..30 {
        app.aliases.add(&format!("a{i}"), "echo hi").unwrap();
        app.save_aliases();
    }
    assert!(app.flush_aliases(Duration::from_secs(30)));
    assert_eq!(
        crate::aliases::load_aliases_checked(Some(cfg.path())).store,
        app.aliases
    );
}

#[test]
fn a_job_question_waits_while_the_popup_is_open() {
    let (_d, _cfg, mut app) = configured_app();
    assert!(app.calm());
    alt(&mut app, 'a');
    assert!(!app.calm());
    press(&mut app, KeyCode::Esc);
    assert!(app.calm());
}
