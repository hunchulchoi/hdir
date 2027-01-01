//! Tests of the app as a whole, by subject, and what they share.

use super::*;
use crate::places::{HotEntry, Hotlist};
use crate::trash::{FakeTrash, TrashBackend};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyModifiers;
use std::ffi::OsStr;
use std::fs;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[path = "alias_202_tests.rs"]
mod alias_202;

#[path = "alias_management_tests.rs"]
mod alias_management;

#[path = "archive_app_tests.rs"]
mod archive_app;

#[path = "ask_tests.rs"]
mod ask_modal;

#[path = "assoc_run_tests.rs"]
mod assoc_run;

#[path = "async_loading_tests.rs"]
mod async_loading;

#[path = "auto_refresh_tests.rs"]
mod auto_refresh;

#[path = "box_tests.rs"]
mod box_tests;

#[path = "caret_tests.rs"]
mod caret_shown;

#[path = "checksum_actions_tests.rs"]
mod checksum_actions;

#[path = "cleanup_tests.rs"]
mod cleanup_view_app;

#[path = "cloud_preview_tests.rs"]
mod cloud_preview;

#[path = "cmdline_run_tests.rs"]
mod cmdline_run;

#[path = "columns_view_tests.rs"]
mod columns_view;

#[path = "command_palette_tests.rs"]
mod command_palette;

#[path = "compare_tests.rs"]
mod compare;

#[path = "config_wiring_tests.rs"]
mod config_wiring;

#[path = "confirm_quit_tests.rs"]
mod confirm_quit;

#[path = "context_menu_tests.rs"]
mod context_menu_app;

#[path = "copy_path_tests.rs"]
mod copy_path;

#[path = "cron_tests.rs"]
mod cron_pane;

#[path = "cursor_tests.rs"]
mod cursor_after_delete;

#[path = "dir_jump_tests.rs"]
mod dir_jump;

#[path = "dir_tree_tests.rs"]
mod dir_tree;
#[cfg(unix)]
#[path = "tree_server_tests.rs"]
mod tree_server;

#[path = "tree_boxes_tests.rs"]
mod tree_boxes;

#[path = "wiki_tests.rs"]
mod wiki_tests;

#[path = "wiki_write_tests.rs"]
mod wiki_write_tests;

#[path = "dir_tree_search_tests.rs"]
mod dir_tree_search;

#[path = "env_compare_tests.rs"]
mod env_compare;

#[path = "env_mask_tests.rs"]
mod env_mask;

#[path = "picture_tests.rs"]
mod picture_app;

#[path = "companion_tests.rs"]
mod companion;

#[path = "env_there_tests.rs"]
mod env_there;

#[path = "env_switch_tests.rs"]
mod env_switch;

#[path = "env_window_tests.rs"]
mod env_window;

#[path = "dircmp_app_tests.rs"]
mod dircmp_app;

#[path = "disk_usage_tests.rs"]
mod disk_usage;

#[path = "docker_places_tests.rs"]
mod docker_places;

#[path = "docker_tests.rs"]
mod docker_pane;

#[path = "drop_tests.rs"]
mod drop_in;

#[path = "gather_tests.rs"]
mod gather;

#[path = "edit_config_tests.rs"]
mod edit_config;

#[path = "editor_app_tests.rs"]
mod editor_app;

#[path = "english_ui_tests.rs"]
mod english_ui;

#[path = "fail_tests.rs"]
mod failed_work;

#[path = "plugin_action_tests.rs"]
mod plugin_action_tests;
#[path = "plugin_journal_tests.rs"]
mod plugin_journal_tests;
#[path = "plugin_menu_tests.rs"]
mod plugin_menu_tests;
#[path = "plugin_place_tests.rs"]
mod plugin_place_tests;
mod plugin_registry_tests;
#[path = "plugin_tests.rs"]
mod plugin_tests;

#[path = "faillog_tests.rs"]
mod faillog_tests;
#[path = "setting_tests.rs"]
mod setting_tests;

#[path = "fav_delete_tests.rs"]
mod fav_delete;

#[path = "fav_follow_tests.rs"]
mod fav_follow;

#[path = "fav_mark_tests.rs"]
mod fav_mark;

#[path = "feed_list_tests.rs"]
mod feed_list;

#[path = "file_jump_tests.rs"]
mod file_jump;

#[path = "file_ops_tests.rs"]
mod file_ops;

#[path = "filter_and_pattern_tests.rs"]
mod filter_and_pattern;

#[cfg(unix)]
#[path = "find_computer_tests.rs"]
mod find_computer;

#[path = "find_files_tests.rs"]
mod find_files;

#[path = "finder_tests.rs"]
mod finder_tests;

#[path = "fold_files_tests.rs"]
mod fold_files;

#[path = "follow_log_tests.rs"]
mod follow_log;

#[path = "git_tests.rs"]
mod git_pane;

#[path = "git_clone_tests.rs"]
mod git_pane_clone;

#[path = "git_list_tests.rs"]
mod git_pane_lists;

#[path = "git_push_tests.rs"]
mod git_pane_push;

#[path = "git_write_tests.rs"]
mod git_pane_writes;

#[path = "goto_tests.rs"]
mod goto_path;

#[path = "hangul_tests.rs"]
mod hangul_keys;

#[path = "help_and_reload_tests.rs"]
mod help_and_reload;

#[path = "help_reload_tests.rs"]
mod help_reload_tests;

#[path = "help_topics_tests.rs"]
mod help_topics;

#[cfg(unix)]
#[path = "hooks_tests.rs"]
mod hooks;

#[path = "hotlist_tests.rs"]
mod hotlist;

#[path = "hotlist_pairs_tests.rs"]
mod hotlist_pairs;

#[path = "jobwin_tests.rs"]
mod job_window;

#[path = "hint_tests.rs"]
mod key_hint_popup;

#[path = "late_tests.rs"]
mod late_answers;

#[path = "leader_tests.rs"]
mod leader_menu;

#[path = "leader_view_tests.rs"]
mod leader_views;

#[path = "location_tests.rs"]
mod location_list;

#[path = "menu_and_theme_tests.rs"]
mod menu_and_theme;

#[path = "monitor_tests.rs"]
mod monitor_pane;

#[path = "mouse_tests.rs"]
mod mouse;

#[path = "multi_rename_tests.rs"]
mod multi_rename;

#[path = "open_ide_terminal_tests.rs"]
mod open_ide_terminal;

#[path = "subshell_tests.rs"]
mod open_shell_here;

#[path = "pack_archive_tests.rs"]
mod pack_archive;

#[path = "packages_tests.rs"]
mod packages_window;

#[path = "panel_keys_tests.rs"]
mod panel_keys;

#[path = "sort_filter_tests.rs"]
mod sort_filter;
#[path = "space_tests.rs"]
mod space_tests;

#[path = "field_paste_tests.rs"]
mod field_paste;

#[path = "pasted_tests.rs"]
mod pasted;

#[path = "perm_actions_tests.rs"]
mod perm_actions;

#[path = "perm_delete_tests.rs"]
mod perm_delete;

#[path = "preview_app_tests.rs"]
mod preview_app;

#[path = "preview_full_tests.rs"]
mod preview_full;

#[path = "queue_tests.rs"]
mod queue;

#[path = "quick_view_tests.rs"]
mod quick_view;

#[path = "quit_tests.rs"]
mod quit_blocked;

#[path = "recipe_tests.rs"]
mod recipes;

#[path = "restart_tests.rs"]
mod restart;

#[path = "select_tests.rs"]
mod select;

#[path = "server_tests.rs"]
mod server_list;

#[path = "services_tests.rs"]
mod services_pane;

#[path = "shell_server_tests.rs"]
mod shell_server_tests;

#[path = "shell_tests.rs"]
mod shell_tests;

#[path = "single_panel_tests.rs"]
mod single_panel;

#[cfg(unix)]
#[path = "server_home_tests.rs"]
mod server_home;

#[cfg(unix)]
#[path = "ssh_panels_tests.rs"]
mod ssh_panels;

#[path = "ssh_setup_tests.rs"]
mod ssh_setup;

#[path = "start_screen_tests.rs"]
mod start_screen;

// (Windows has no sudo delete)
#[cfg(unix)]
#[path = "sudo_delete_flow_tests.rs"]
mod sudo_delete_flow;

#[path = "sudoedit_flow_tests.rs"]
mod sudoedit_flow;

#[path = "system_monitor_tests.rs"]
mod system_monitor;

#[path = "third_tests.rs"]
mod third_column;

#[path = "toolwin_tests.rs"]
mod toolwin_tests;

#[path = "transfers_tests.rs"]
mod transfers;

#[path = "trash_select_tests.rs"]
mod trash_select;

#[path = "trash_view_app_tests.rs"]
mod trash_view_app;

#[path = "update_tests.rs"]
mod update_tests;

#[path = "sevenz_egg_tests.rs"]
mod sevenz_egg_tests;
mod theme_paste_tests;
#[path = "unpack_tests.rs"]
mod unpack_app;

#[path = "viewer_app_tests.rs"]
mod viewer_app;

#[path = "fetch_tests.rs"]
mod viewport_fetch;

#[path = "waiting_tests.rs"]
mod waiting;

#[path = "why_not_tests.rs"]
mod why_not;

#[path = "leave_server_tests.rs"]
mod leave_server;

#[path = "work_on_workers_tests.rs"]
mod work_on_workers;

#[path = "work_tests.rs"]
mod work_tests;

fn key(code: KeyCode, kind: KeyEventKind) -> KeyEvent {
    KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(key(code, KeyEventKind::Press));
}

/// Layout: .., adir, bdir, f.txt (+ hidden .h). adir contains inner.txt.
fn fixture() -> (TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("adir")).unwrap();
    fs::create_dir(root.join("bdir")).unwrap();
    fs::write(root.join("adir/inner.txt"), "x").unwrap();
    fs::write(root.join("f.txt"), "x").unwrap();
    fs::write(root.join(".h"), "x").unwrap();
    let app = App::new(root.to_path_buf(), root.to_path_buf());
    (tmp, app)
}

fn name_at(app: &App, i: usize) -> String {
    app.panels[i]
        .current()
        .map(|e| e.name.clone())
        .unwrap_or_default()
}

// ---- HDIR-17/25: config wiring ----

fn config_with(text: &str) -> TempDir {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("config.toml"), text).unwrap();
    d
}

fn configured(text: &str, colorterm: Option<&str>) -> (TempDir, App) {
    let (t, mut app) = fixture();
    let cfg = config_with(text);
    app.configure(Some(cfg.path().to_path_buf()), colorterm);
    (t, app)
    // `cfg` lives only as long as the files are read at configure time
}

// ---- HDIR-19: keymap-driven dispatch ----

/// Choose "end by force" on the red question (the moves to it and its
/// settle time are tested in `quit_tests.rs`).
#[track_caller]
fn end_by_force(app: &mut App) {
    app.quit_guard = None;
    match &mut app.dialog {
        Some((
            Dialog::Choice {
                selected,
                last_key_ms,
                ..
            },
            PendingAction::Quit { .. },
        )) => (*selected, *last_key_ms) = (0, None),
        other => panic!("no question about ending by force: {other:?}"),
    }
    press(app, KeyCode::Enter);
}

fn press_mods(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Press));
}

// ---- HDIR-20: help, key settings, reload ----

fn draw_text(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                // wide glyphs are followed by a filler cell
                x += if unicode_width::UnicodeWidthStr::width(sym) > 1 {
                    2
                } else {
                    1
                };
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// All of the open page; of the help box, what is under its tabs.
fn page_text(app: &App) -> String {
    app.screen.as_ref().unwrap().every_line().join("\n")
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

// ---- HDIR-16 (F9 menu) / HDIR-24: theme selection ----

/// App with a live config dir (kept alive by the returned guard).
fn app_with_dir(text: &str) -> (TempDir, TempDir, App) {
    let (t, mut app) = fixture();
    let cfg = config_with(text);
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    (t, cfg, app)
}

fn menu_items(app: &App) -> Vec<String> {
    app.menu.as_ref().unwrap().menu.items.clone()
}

fn pick(app: &mut App, label: &str) {
    let idx = menu_items(app)
        .iter()
        .position(|i| i.starts_with(label))
        .unwrap_or_else(|| panic!("no item {label}: {:?}", menu_items(app)));
    let cur = app.menu.as_ref().unwrap().menu.cursor;
    for _ in 0..cur {
        press(app, KeyCode::Up);
    }
    for _ in 0..idx {
        press(app, KeyCode::Down);
    }
    press(app, KeyCode::Enter);
}

fn queue_every_pending_action(app: &mut App) {
    let cwd = app.panels[0].cwd.clone();
    app.pending_edit = Some(EditJob {
        config: None,
        argv: vec!["vim".into(), "a b.txt".into()],
        panel: 0,
        name: "a b.txt".into(),
        listed: true,
    });
    app.pending_shell = Some(ShellJob {
        cmd: Some("ls".into()),
        cwd: cwd.clone(),
        session: None,
    });
    app.pending_run = Some(RunJob {
        plan: assoc::Plan::from(vec![OsString::from("open")]),
        cwd,
        mode: assoc::RunMode::Wait,
        panel: 0,
        name: "한글.txt".into(),
        key: "한글.txt".into(),
        label: "open".into(),
        temp: None,
    });
    app.connecting[1] = Some(7);
    app.pending_master.push_back(ConnectJob {
        cancel: Default::default(),
        unshared: None,
        socket: None,
        idx: 1,
        attempt: 7,
        kind: ConnectKind::New {
            server: Server {
                name: "prod".into(),
                host: "prod".into(),
                port: None,
                start_path: None,
                theme: None,
                from_ssh_config: false,
            },
            path: None,
        },
        target: SshTarget {
            host: "prod".into(),
            port: None,
            control_path: PathBuf::new(),
        },
    });
}

// ---- HDIR-8: mkdir / rename / trash ----

type Fake = Arc<FakeTrash>;

fn fixture_trash() -> (TempDir, App, Fake) {
    fixture_with(FakeTrash::new())
}

fn fixture_with(fake: FakeTrash) -> (TempDir, App, Fake) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("adir")).unwrap();
    fs::write(root.join("f.txt"), "x").unwrap();
    fs::write(root.join("g.txt"), "x").unwrap();
    let fake: Fake = Arc::new(fake);
    let app = App::with_trash(root.to_path_buf(), root.to_path_buf(), fake.clone());
    (tmp, app, fake)
}

fn type_str(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

// ---- HDIR-10: undo ----

fn ctrl_z(app: &mut App) {
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Char('z'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    ));
}

// ---- HDIR-9: copy / move jobs ----

/// left = src dir (a.txt, b.txt), right = empty dst dir.
fn fixture_job() -> (TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("a.txt"), "A").unwrap();
    fs::write(src.join("b.txt"), "B").unwrap();
    let app = App::new(src, dst);
    (tmp, app)
}

fn wait_job(app: &mut App) {
    let start = std::time::Instant::now();
    while app.job.is_some() {
        app.tick();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "job timeout"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Stop the running job as its Cancel button does (Esc on the panel does
/// not stop one that waits for an answer).
fn stop_job(app: &mut App) {
    let job = app.job.as_mut().expect("a running job");
    job.handle.cancel();
    job.cancelling = true;
}

/// The held job stands for one that is busy and has asked nothing.
fn no_question(app: &mut App) {
    let id = app.job.as_ref().expect("a running job").id;
    app.queue.set_asking(id, false);
}

/// Tick until neither a copy/move job nor a background task is running.
fn wait_idle(app: &mut App) {
    let start = std::time::Instant::now();
    while app.job.is_some() || app.task.is_some() {
        app.tick();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "idle timeout {:?} {:?}",
            app.queue
                .rows()
                .iter()
                .map(|j| (j.id, j.state, j.asking))
                .collect::<Vec<_>>(),
            app.pending_conflict.is_some()
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn wait_dialog(app: &mut App) {
    let start = std::time::Instant::now();
    while app.dialog.is_none() {
        app.tick();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "dialog timeout"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Wait for a job's question and open it the way a user does for a job
/// that was not just confirmed: Alt+J, then Enter on its row.
fn wait_question(app: &mut App) {
    let start = std::time::Instant::now();
    while app.dialog.is_none() && app.pending_conflict.is_none() && app.pending_large.is_none() {
        app.tick();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "question timeout"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    if app.dialog.is_none() {
        press_mods(app, KeyCode::Char('j'), KeyModifiers::ALT);
        press(app, KeyCode::Enter);
    }
    assert!(app.dialog.is_some(), "the question did not open");
}

fn select_down(app: &mut App) {
    press(app, KeyCode::Down); // a.txt
}

fn start_conflict(app: &mut App, tmp: &TempDir) {
    fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
    app.panels[1].reload();
    select_down(app);
    press(app, KeyCode::F(5));
    press(app, KeyCode::Enter);
    wait_dialog(app);
}

// ---- HDIR-96: favorites and history ----

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{what} timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn hot(paths: Vec<PathBuf>) -> crate::places::Hotlist {
    crate::places::Hotlist::from_entries(
        paths
            .into_iter()
            .map(|p| crate::places::HotEntry::dir(p, None))
            .collect(),
    )
}

fn fav_paths(app: &App) -> Vec<PathBuf> {
    app.favorites.places().into_iter().map(|(p, _)| p).collect()
}

/// What is on disk once the saves are done.
fn saved(app: &mut App, cfg: &TempDir) -> Hotlist {
    assert!(app.flush_favorites(Duration::from_secs(30)));
    let (l, w) = crate::places::load_favorites(Some(cfg.path()));
    assert!(w.is_empty(), "{w:?}");
    l
}

fn shift(app: &mut App, code: KeyCode) {
    press_mods(app, code, KeyModifiers::SHIFT);
}

// ---- HDIR-161: left + right folder pairs in the hotlist ----

/// An app (with a config dir) whose left panel shows `a dir` and the
/// right panel `한글 dir`, both new folders under the start folder.
fn pair_app() -> (TempDir, TempDir, App, PathBuf, PathBuf) {
    let (t, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    app.configure(Some(cfg.path().to_path_buf()), None);
    let root = app.panels[0].cwd.clone();
    let (l, r) = (root.join("a dir"), root.join("한글 it's"));
    fs::create_dir(&l).unwrap();
    fs::create_dir(&r).unwrap();
    app.go_local_dir(0, l.clone());
    app.go_local_dir(1, r.clone());
    settle(&mut app);
    (t, cfg, app, l, r)
}

/// Tick until the pair check and the loads it started are over.
fn settle_pair(app: &mut App) {
    let start = Instant::now();
    while app.pair_wanted.is_some() || app.panels.iter().any(|p| p.loading.is_some()) {
        assert!(start.elapsed() < Duration::from_secs(30), "pair timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    app.tick();
}

// ---- HDIR-161 review fixes ----

/// Make the folder checks wait until the returned opener is called;
/// the counter says how many checks have started.
fn hold_checks(app: &mut App) -> (impl Fn() + use<>, Arc<std::sync::atomic::AtomicUsize>) {
    app.cd_wait = Duration::ZERO;
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (g, s) = (Arc::clone(&gate), Arc::clone(&started));
    app.cd_wait = Duration::ZERO;
    app.place_check = Arc::new(move |_| {
        s.fetch_add(1, Ordering::SeqCst);
        let open = g.0.lock().unwrap();
        drop(g.1.wait_timeout_while(open, Duration::from_secs(60), |o| !*o));
        true
    });
    let open = move || {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    };
    (open, started)
}

// ---- HDIR-97: directory tree ----

fn settle_tree(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        let busy = app.tree.as_ref().is_some_and(|t| {
            t.rows()
                .iter()
                .any(|r| r.kind == crate::tree::RowKind::Loading)
        });
        if !busy {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "tree load timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn alt_f10(app: &mut App) {
    press_mods(app, KeyCode::F(10), KeyModifiers::ALT);
}

/// Tree reads stay inside `root`: folders above it list as empty.
fn tree_inside(app: &mut App, root: &Path) {
    let root = crate::platform::canonicalize(root).unwrap();
    app.tree_reader = Arc::new(move |p: &Path, h: bool| {
        if p.starts_with(&root) {
            crate::tree::read_subdirs(p, h)
        } else {
            Ok(Vec::new())
        }
    });
}

// ---- HDIR-165: expand all / collapse all ----

/// How a test holds the fake disk's reads.
struct Gate {
    permits: Arc<AtomicUsize>,
    entered: Arc<AtomicUsize>,
    /// Folders whose device lookup waits (a dead mount), and how many
    /// lookups wait now.
    held: Arc<Mutex<Vec<PathBuf>>>,
    stuck: Arc<AtomicUsize>,
    /// Device lookups made below the fake disk's root.
    stats: Arc<AtomicUsize>,
}

impl Gate {
    /// The device lookup of `dir` waits until [`Gate::release`].
    fn hold(&self, dir: &Path) {
        self.held.lock().unwrap().push(dir.to_path_buf());
    }

    fn release(&self) {
        self.held.lock().unwrap().clear();
    }

    /// Wait until `n` lookups wait on held folders.
    fn wait_stuck(&self, n: usize) {
        wait_until("lookups held", || self.stuck.load(Ordering::SeqCst) >= n);
    }

    fn stats(&self) -> usize {
        self.stats.load(Ordering::SeqCst)
    }

    /// Reads allowed to finish from now on.
    fn set(&self, n: usize) {
        self.permits.store(n, Ordering::SeqCst);
    }

    fn entered(&self) -> usize {
        self.entered.load(Ordering::SeqCst)
    }

    /// Wait until `n` reads have started (and so are held or done).
    fn wait_entered(&self, n: usize) {
        wait_until("reads started", || self.entered.load(Ordering::SeqCst) >= n);
    }
}

/// The device lookup of a test tree: one device for the tree and the
/// folders above it (a search walks up to the root: nothing else is
/// entered), another for the rest; `gate` can hold a folder's lookup.
fn gated_device(app: &mut App, root: &Path, gate: &Gate) {
    let root = root.to_path_buf();
    let (held, stuck, stats) = (
        Arc::clone(&gate.held),
        Arc::clone(&gate.stuck),
        Arc::clone(&gate.stats),
    );
    app.tree_device = Arc::new(move |p: &Path| {
        if p.starts_with(&root) && p != root {
            stats.fetch_add(1, Ordering::SeqCst);
        }
        if held.lock().unwrap().iter().any(|h| h == p) {
            stuck.fetch_add(1, Ordering::SeqCst);
            let start = Instant::now();
            while held.lock().unwrap().iter().any(|h| h == p)
                && start.elapsed() < Duration::from_secs(60)
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            stuck.fetch_sub(1, Ordering::SeqCst);
        }
        Some(if p.starts_with(&root) || root.starts_with(p) {
            1
        } else {
            8
        })
    });
}

/// Real folders (read for real), with only the device lookup gated.
fn real_disk(app: &mut App, root: &Path) -> Gate {
    let gate = Gate {
        permits: Arc::new(AtomicUsize::new(usize::MAX / 2)),
        entered: Arc::new(AtomicUsize::new(0)),
        held: Arc::default(),
        stuck: Arc::default(),
        stats: Arc::default(),
    };
    gated_device(app, root, &gate);
    gate
}

/// A fake disk under the panel's folder: `spec` is (folder relative to
/// it, its subfolders; a trailing `>` makes a link); folders in `fail`
/// cannot be read. Every read waits for a permit, so a test can hold
/// the walker; what is returned is the permit count.
fn fake_disk(app: &mut App, root: &Path, spec: &[(&str, &[&str])], fail: &[&str]) -> Gate {
    use crate::tree::Sub;
    let mut disk: std::collections::HashMap<PathBuf, Vec<Sub>> = Default::default();
    for (rel, names) in spec {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        let subs = names
            .iter()
            .map(|n| Sub {
                name: n.trim_end_matches('>').to_string(),
                path: dir.join(n.trim_end_matches('>')),
                link: n.ends_with('>'),
            })
            .collect();
        disk.insert(dir, subs);
    }
    let fail: Vec<PathBuf> = fail.iter().map(|f| root.join(f)).collect();
    let permits = Arc::new(AtomicUsize::new(usize::MAX / 2));
    let p = Arc::clone(&permits);
    let entered = Arc::new(AtomicUsize::new(0));
    let e = Arc::clone(&entered);
    app.tree_reader = Arc::new(move |dir: &Path, _hidden: bool| {
        e.fetch_add(1, Ordering::SeqCst);
        let start = Instant::now();
        loop {
            let n = p.load(Ordering::SeqCst);
            if n > 0
                && p.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                break;
            }
            if start.elapsed() > Duration::from_secs(60) {
                return Err("test gate".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if fail.iter().any(|f| f == dir) {
            return Err("denied".into());
        }
        Ok(disk.get(dir).cloned().unwrap_or_default())
    });
    let gate = Gate {
        permits,
        entered,
        held: Arc::default(),
        stuck: Arc::default(),
        stats: Arc::default(),
    };
    gated_device(app, root, &gate);
    gate
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Tick until the walk is over and everything it opened is read.
fn settle_walk(app: &mut App) {
    wait_until("the walk ends", || {
        app.tick();
        app.tree_walk.is_none()
    });
    settle_tree(app);
}

fn live(app: &App) -> usize {
    app.walkers_live.load(Ordering::SeqCst)
}

/// [`fixture`] in a folder whose name ends the way the tests' folder
/// names do: no assertion may take the temp folder for one of theirs.
fn fixture_suffix(suffix: &str) -> (TempDir, App) {
    let tmp = tempfile::Builder::new().suffix(suffix).tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("adir")).unwrap();
    fs::create_dir(root.join("bdir")).unwrap();
    let app = App::new(root.to_path_buf(), root.to_path_buf());
    (tmp, app)
}

// ---- HDIR-165: tree search ----

const SEARCH_DISK: &[(&str, &[&str])] = &[
    ("", &["alpha", "beta", "gamma", "월간 보고서"]),
    ("alpha", &["a-beta", "a-two"]),
];

fn search_tree(cfg: &str) -> (TempDir, App, PathBuf, Gate) {
    let (t, mut app) = configured(cfg, None);
    let root = app.panels[0].cwd.clone();
    let gate = fake_disk(&mut app, &root, SEARCH_DISK, &[]);
    alt_f10(&mut app);
    settle_tree(&mut app);
    // open alpha so it has rows too
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    settle_tree(&mut app);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.tree.as_ref().unwrap().cursor(), root.as_path());
    (t, app, root, gate)
}

fn shown(app: &App) -> PathBuf {
    app.tree.as_ref().unwrap().shown()
}

// ---- HDIR-165: whole-disk search ----

thread_local! {
    static NOW_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(100_000_000) };
}

fn fake_now() -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_millis(NOW_MS.with(|n| n.get()))
}

fn advance(ms: u64) {
    NOW_MS.with(|n| n.set(n.get() + ms));
}

// ---- HDIR-168: fuzzy search in the tree ----

fn ctrl_g(app: &mut App) {
    press_mods(app, KeyCode::Char('g'), KeyModifiers::CONTROL);
}

// ---- async directory loading ----

/// Tick until no panel is loading (at most 30 s, for busy computers).
fn settle(app: &mut App) {
    let start = Instant::now();
    while app.panels.iter().any(|p| p.loading.is_some()) {
        assert!(start.elapsed() < Duration::from_secs(30), "load timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Tick until the background task (if any) has been applied (at most 30 s).
fn settle_task(app: &mut App) {
    let start = Instant::now();
    while app.task.is_some() {
        assert!(start.elapsed() < Duration::from_secs(30), "task timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Replace the loader with one that blocks until the returned mutex guard
/// is dropped by the test.
fn gate_loader(app: &mut App) -> Arc<Mutex<()>> {
    let gate = Arc::new(Mutex::new(()));
    let g = Arc::clone(&gate);
    app.loader = crate::loader::Loader::with_reader(Arc::new(move |dir, hidden| {
        drop(g.lock().unwrap());
        crate::panel::read_listing(dir, hidden)
    }));
    gate
}

// ---- OS trash: Alt+F8 view (Linux), Finder (macOS), undo ----

fn alt_f8(app: &mut App) {
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::F(8),
        KeyModifiers::ALT,
        KeyEventKind::Press,
    ));
}

/// Alt+F8 and wait for the listing.
fn enter_trash(app: &mut App) {
    alt_f8(app);
    wait_idle(app);
}

fn trash_files(fake: &Fake, paths: &[PathBuf]) {
    for (_, r) in fake.delete(paths) {
        r.unwrap();
    }
}

fn view_names(app: &App, idx: usize) -> Vec<String> {
    app.trash_views[idx]
        .as_ref()
        .map(|v| v.entries.iter().map(|e| e.name()).collect())
        .unwrap_or_default()
}

/// What a person does to delete on a red two-button question: go to
/// Delete, look, press Enter. The clock is the fake one.
fn answer_delete(app: &mut App) {
    perm_delete::use_fake_time(app);
    press(app, KeyCode::Left);
    perm_delete::later(1000);
    press(app, KeyCode::Enter);
}

/// The highlighted button and the message of the open red question.
fn red_question(app: &App) -> (usize, Vec<String>) {
    match &app.dialog {
        Some((
            Dialog::Choice {
                danger: true,
                selected,
                message,
                options,
                ..
            },
            _,
        )) => {
            assert_eq!(options, &["삭제", "취소"]);
            (*selected, message.clone())
        }
        d => panic!("expected the red two-button question: {d:?}"),
    }
}

fn dialog_title(app: &App) -> String {
    match &app.dialog {
        Some((
            Dialog::Input { title, .. }
            | Dialog::Confirm { title, .. }
            | Dialog::Choice { title, .. },
            _,
        )) => title.clone(),
        None => String::new(),
    }
}

fn screen_text(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    // Skip the filler cell that follows each wide character.
    let mut out = String::new();
    let mut skip = false;
    for c in terminal.backend().buffer().content() {
        if std::mem::take(&mut skip) {
            continue;
        }
        out.push_str(c.symbol());
        skip = unicode_width::UnicodeWidthStr::width(c.symbol()) > 1;
    }
    out
}

// ---- HDIR-13: F3 viewer ----

fn cursor_to(app: &mut App, name: &str) {
    let i = app
        .active_panel()
        .entries
        .iter()
        .position(|e| e.name == name)
        .unwrap();
    app.active_panel_mut().cursor = i;
}

fn open_view(app: &mut App, name: &str) {
    cursor_to(app, name);
    press(app, KeyCode::F(3));
}

fn draw_app(app: &mut App, w: u16, h: u16) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let sym = buf[(x, y)].symbol();
                row.push_str(sym);
                x += sym.width().max(1) as u16;
            }
            row
        })
        .collect()
}

fn settle_view(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        match &app.viewer {
            Some(v) if v.content == crate::viewer::Content::Loading => {}
            _ => return,
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "viewer timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn text_of(v: &crate::viewer::Viewer) -> String {
    match &v.content {
        crate::viewer::Content::Text { lines, .. } => lines.join("\n"),
        c => format!("{c:?}"),
    }
}

// ---- HDIR-14: F4 editor ----

#[cfg(unix)]
type Log = Arc<Mutex<Vec<String>>>;

#[cfg(unix)]
fn run_logged(app: &mut App, log: &Log) {
    let l = Arc::clone(log);
    app.run_edit(move |f| {
        l.lock().unwrap().push("suspend".into());
        let r = f();
        l.lock().unwrap().push("resume".into());
        Ok(r)
    });
}

// ---- HDIR-15: preview panel ----

fn dev_app() -> (TempDir, App) {
    let (t, mut app) = fixture();
    app.set_mode(Mode::Dev);
    app.preview_debounce = Duration::ZERO;
    (t, app)
}

fn settle_preview(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if !app.preview_pending() {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "preview timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn counting_runner(app: &mut App) -> Log2 {
    let log = Log2::default();
    let l = Arc::clone(&log);
    app.preview_runner = Arc::new(move |p: &std::path::Path| {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        l.lock().unwrap().push(name.clone());
        Preview::Text {
            lines: vec![format!("content of {name}")],
            truncated: false,
        }
    });
    log
}

type Log2 = Arc<Mutex<Vec<String>>>;

#[path = "sftp_tests.rs"]
mod sftp_panels;

#[path = "journal_tests.rs"]
mod journal_tests;
