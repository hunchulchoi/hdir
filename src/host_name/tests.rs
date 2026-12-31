use super::*;
use crate::assoc::AssocTable;
use crate::classic::Columns;
use crate::keymap::{Context, Keymap};
use crate::panel::{Entry, EntryKind, Extra, Panel};
use crate::theme::Theme;
use crate::top_load::Load;
use crate::ui::{View, draw_hosted, fkey_bar};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use unicode_width::UnicodeWidthStr;

/// The name's cell where no load is shown.
fn cell(host: &Host, width: usize, keys: &[(String, String)]) -> Option<String> {
    cells(Some(host), |_| 0, width, keys).0
}

fn mac() -> Host {
    Host::new("macOS", "macbook.local").unwrap()
}

fn keys(labels: &[&str]) -> Vec<(String, String)> {
    labels
        .iter()
        .enumerate()
        .map(|(i, l)| ((i + 2).to_string(), l.to_string()))
        .collect()
}

fn english() -> Vec<(String, String)> {
    keys(&[
        "Rename", "View", "Edit", "Copy", "Move", "Mkdir", "Del", "Menu",
    ])
}

fn entry(name: &str, kind: EntryKind, owner: Option<&str>) -> Entry {
    Entry {
        name: name.into(),
        os_name: name.into(),
        kind,
        size: 1,
        modified: None,
        mode: 0o600,
        hidden: false,
        extra: Extra {
            owner: owner.map(Into::into),
            ..Extra::default()
        },
    }
}

fn panel(owner: Option<&str>) -> Panel {
    let mut p = Panel::new("/nowhere-hdir-test");
    p.entries = vec![entry("secret.txt", EntryKind::File, owner)];
    p.cursor = 0;
    p
}

fn screen(p: &Panel, host: Option<&Host>, theme: &Theme, w: u16) -> Buffer {
    screen_with_icons(p, host, theme, w, false)
}

fn screen_with_icons(p: &Panel, host: Option<&Host>, theme: &Theme, w: u16, icons: bool) -> Buffer {
    let d = Columns::default_set();
    let bar = fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel);
    let view = View {
        columns: [&d, &d],
        third: None,
        clear: Default::default(),
        favorites: None,
        panels: [p, p],
        active: 0,
        status: None,
        shell: "zsh",
        assoc: &AssocTable::default(),
        os: "macos",
        mode: crate::config::Mode::Classic,
        preview: None,
        quick: false,
        rule: crate::panels_layout::Rule::TWO,
        trash: [None, None],
        theme,
        panel_themes: [theme, theme],
        fkeys: &bar,
        fkeys_off: &[],
        cmdline: None,
        now: None,
        update: None,
        icons,
    };
    let mut t = Terminal::new(TestBackend::new(w, 12)).unwrap();
    let top = Top {
        host,
        ..Top::default()
    };
    t.draw(|f| draw_hosted(f, &view, &top, &Owners::default()))
        .unwrap();
    t.backend().buffer().clone()
}

/// A row as text; the second cell of a wide character is left out.
fn row(b: &Buffer, y: u16) -> String {
    let mut out = String::new();
    let mut skip = 0;
    for x in 0..b.area.width {
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let s = b[(x, y)].symbol();
        skip = s.width().saturating_sub(1);
        out.push_str(s);
    }
    out
}

fn mdir() -> Theme {
    crate::theme::builtin("mdir").unwrap()
}

#[test]
fn linux_is_named_by_os_release() {
    assert_eq!(
        linux_name("PRETTY_NAME=\"Ubuntu 24.04\"\nNAME=\"Ubuntu\"\n"),
        "Ubuntu"
    );
    assert_eq!(linux_name("NAME=\"Rocky Linux\"\n"), "Rocky Linux");
    assert_eq!(linux_name("NAME=Fedora\n"), "Fedora");
    assert_eq!(linux_name("NAME='Arch Linux'"), "Arch Linux");
    assert_eq!(linux_name("ID=x\n"), "Linux");
    assert_eq!(linux_name("NAME=\"\"\n"), "Linux");
}

#[test]
fn the_computer_name_is_its_first_label_cleaned_and_cut() {
    let k = english();
    let shown = |n: &str| cell(&Host::new("macOS", n).unwrap(), 160, &k).unwrap();
    assert_eq!(shown("macbook.local"), " macOS macbook ");
    assert_eq!(shown("web.example.com"), " macOS web ");
    assert_eq!(shown("a\x1bb"), " macOS a?b ");
    let long = shown(&"x".repeat(60));
    assert_eq!(long, format!(" macOS {}… ", "x".repeat(23)));
    let wide = shown(&"한".repeat(30));
    assert_eq!(wide, format!(" macOS {}… ", "한".repeat(11)));
    assert_eq!(Host::new("macOS", ""), None);
    assert_eq!(Host::new("macOS", ".local"), None);
    let address = Host::new("macOS", "192.168.0.5").unwrap();
    assert_eq!(address.name, "192.168.0.5");
}

#[test]
fn the_os_goes_first_and_then_the_cell_when_room_is_short() {
    let k = english();
    let h = mac();
    assert_eq!(cell(&h, 80, &k).as_deref(), Some(" macOS macbook "));
    // "2Rename" needs 7 columns: 16 are spare for the cell and its divider
    let long_name = Host::new("macOS", &"m".repeat(13)).unwrap();
    let got = cell(&long_name, 80, &k).unwrap();
    assert_eq!(got, format!(" {} ", "m".repeat(13)));
    let longest = Host::new("macOS", &"m".repeat(40)).unwrap();
    assert_eq!(cell(&longest, 70, &k), None);
}

#[test]
fn an_owner_is_cleaned_and_cut_to_twelve_columns() {
    assert_eq!(owner_label("choi".into()).as_deref(), Some("choi"));
    assert_eq!(
        owner_label("abcdefghijklmnop".into()).as_deref(),
        Some("abcdefghijk…")
    );
    assert_eq!(
        owner_label("가나다라마바사".into()).as_deref(),
        Some("가나다라마…")
    );
    assert_eq!(owner_label("a\nb".into()).as_deref(), Some("a?b"));
    assert_eq!(owner_label("".into()), None);
}

#[test]
fn the_top_line_names_the_computer_and_keeps_every_key_label() {
    let p = panel(None);
    let theme = mdir();
    let plain = screen(&p, None, &theme, 80);
    let b = screen(&p, Some(&mac()), &theme, 80);
    let top = row(&b, 0);
    assert!(top.starts_with(" macOS macbook │2"), "{top}");
    let bar = fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel);
    for (k, l) in &bar[1..9] {
        assert!(top.contains(&format!("{k}{l}")), "{k}{l}: {top}");
    }
    assert_eq!(top.width(), 80, "{top}");
    for y in 1..12 {
        assert_eq!(row(&b, y), row(&plain, y), "no other line moves");
    }
}

#[test]
fn without_a_host_the_top_line_is_the_old_one() {
    let b = screen(&panel(None), None, &mdir(), 80);
    assert!(row(&b, 0).starts_with('2'), "{}", row(&b, 0));
}

#[test]
fn host_badge_shows_os_icon_when_icons_on_and_is_byte_identical_when_off() {
    let k = english();
    let h = mac();
    // icons off: byte-for-byte identical to plain cells
    assert_eq!(
        cells_with_icons(Some(&h), |_| 0, 120, &k, false)
            .0
            .as_deref(),
        Some(" macOS macbook ")
    );
    // icons on: apple glyph + space before OS name
    assert_eq!(
        cells_with_icons(Some(&h), |_| 0, 120, &k, true)
            .0
            .as_deref(),
        Some(" \u{f179} macOS macbook ")
    );

    // Linux distro via ID / ID_LIKE, unknown -> generic penguin
    let ubuntu =
        Host::from_os_release("NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n", "srv01").unwrap();
    assert_eq!(
        cells_with_icons(Some(&ubuntu), |_| 0, 120, &k, true)
            .0
            .as_deref(),
        Some(" \u{f31b} Ubuntu srv01 ")
    );
    let custom = Host::from_os_release("NAME=\"MyLinux\"\nID=mylinux\n", "srv02").unwrap();
    assert_eq!(
        cells_with_icons(Some(&custom), |_| 0, 120, &k, true)
            .0
            .as_deref(),
        Some(" \u{f17c} MyLinux srv02 ")
    );

    // Rendered top bar with icons on keeps every key label and exact width
    let p = panel(None);
    let theme = mdir();
    let b_off = screen_with_icons(&p, Some(&h), &theme, 100, false);
    assert!(row(&b_off, 0).starts_with(" macOS macbook │2"));
    let b_on = screen_with_icons(&p, Some(&h), &theme, 100, true);
    let top_on = row(&b_on, 0);
    assert!(top_on.starts_with(" \u{f179} macOS macbook │2"), "{top_on}");
    assert_eq!(top_on.width(), 100, "{top_on}");
}

#[test]
fn narrowing_column_by_column_keeps_every_key_label_with_icons_on_and_off() {
    let k = english();
    let h = mac();
    let p = panel(None);
    let theme = mdir();
    let bar = fkey_bar(&Keymap::preset("mdir").unwrap(), Context::Panel);
    for icons in [false, true] {
        let mut saw_long = false;
        let mut saw_short = false;
        let mut saw_none = false;
        let mut saw_short_icon = false;
        for w in (50usize..=100).rev() {
            let (badge, _) = cells_with_icons(Some(&h), |_| 0, w, &k, icons);
            match badge.as_deref() {
                Some(s) if s.contains("macOS") && s.contains("macbook") => {
                    saw_long = true;
                    assert_eq!(s.contains('\u{f179}'), icons, "w={w}: {s:?}");
                }
                Some(s) if s.contains('\u{f179}') && s.contains("macbook") => {
                    assert!(icons, "w={w}: icon should not appear when icons=false");
                    saw_short_icon = true;
                }
                Some(" macbook ") => saw_short = true,
                None => saw_none = true,
                other => panic!("unexpected badge at w={w} icons={icons}: {other:?}"),
            }
            // Rendered screen at widths where all key labels fit on their own (>= 64)
            if w >= 64 {
                let b = screen_with_icons(&p, Some(&h), &theme, w as u16, icons);
                let top = row(&b, 0);
                assert_eq!(top.width(), w, "w={w} icons={icons}: {top}");
                for (key, label) in &bar[1..9] {
                    assert!(
                        top.contains(&format!("{key}{label}")),
                        "w={w} icons={icons} missing {key}{label}: {top}"
                    );
                }
            }
        }
        assert!(saw_long && saw_short && saw_none, "icons={icons}");
        assert_eq!(saw_short_icon, icons);
    }
}

#[test]
fn the_owner_follows_the_permissions() {
    let theme = mdir();
    let b = screen(&panel(Some("choi")), None, &theme, 80);
    let info = row(&b, 11);
    assert!(info.contains(" rw------- │ choi │"), "{info}");
    let b = screen(&panel(None), None, &theme, 80);
    assert!(row(&b, 11).contains(" rw------- │   "), "{}", row(&b, 11));
}

#[test]
fn the_owner_is_left_out_before_anything_else() {
    let theme = mdir();
    let cells = |line: &str| -> Vec<String> {
        line.split('│')
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect()
    };
    let mut shown = 0;
    for w in 20..80 {
        let with = row(&screen(&panel(Some("choi")), None, &theme, w), 11);
        let mut got = cells(&with);
        let before = got.len();
        got.retain(|c| c != "choi");
        shown += before - got.len();
        let without = row(&screen(&panel(None), None, &theme, w), 11);
        assert_eq!(got, cells(&without), "{w}: {with}");
    }
    assert!(shown > 0 && shown < 60, "{shown}");
}

#[test]
fn the_parent_row_has_no_owner() {
    let mut p = panel(Some("choi"));
    p.entries[0] = entry("..", EntryKind::Parent, Some("choi"));
    let b = screen(&p, None, &mdir(), 80);
    assert!(!row(&b, 11).contains("choi"), "{}", row(&b, 11));
}

#[test]
fn the_name_stands_out_from_the_keys_and_reads_in_every_theme() {
    for name in [
        "mdir",
        "mdir-blue",
        "mdir-red",
        "mdir-green",
        "dark",
        "light",
    ] {
        let theme = crate::theme::builtin(name).unwrap();
        let b = screen(&panel(None), Some(&mac()), &theme, 80);
        let cell = &b[(1, 0)];
        assert_ne!(cell.bg, theme.fkey_label_bg, "{name}");
        assert_ne!(cell.bg, theme.fkey_num_bg, "{name}");
        let c = crate::compare_view::contrast(cell.fg, cell.bg).unwrap();
        assert!(c >= 3.0, "{name}: {c}");
    }
}

/// The real program, with a config of its own and a made-up computer name.
fn app_screen(config: &str) -> (tempfile::TempDir, tempfile::TempDir, crate::app::App) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("한글 'q' d.txt"), b"x").unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(cfg.path().join("config.toml"), config).unwrap();
    let mut app = crate::app::App::new(dir.path().to_path_buf(), dir.path().to_path_buf());
    app.enable_host_info();
    app.set_host(Some(mac()));
    app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        app.tick();
        let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let listed = (0..20).any(|y| row(t.backend().buffer(), y).contains("한글"));
        if listed || std::time::Instant::now() > end {
            assert!(listed, "not listed");
            return (dir, cfg, app);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn top_and_info(app: &mut crate::app::App) -> (String, String) {
    app.handle_key(crossterm::event::KeyEvent::from(
        crossterm::event::KeyCode::Down,
    ));
    bars(app)
}

fn bars(app: &mut crate::app::App) -> (String, String) {
    let mut t = Terminal::new(TestBackend::new(100, 20)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    (row(t.backend().buffer(), 0), row(t.backend().buffer(), 19))
}

#[test]
fn the_app_shows_host_and_owner_and_the_setting_hides_the_host() {
    let (_d, _c, mut app) = app_screen("");
    let (top, info) = top_and_info(&mut app);
    assert!(top.starts_with(" macbook │ [ ⣷ ] CPU "), "{top}");
    #[cfg(unix)]
    {
        let me = crate::panel::owner_for(unsafe { libc::getuid() });
        let me = format!("│ {} │", owner_label((&*me).into()).unwrap());
        assert!(!info.contains(&me), "nobody was asked yet: {info}");
        let start = std::time::Instant::now();
        while !bars(&mut app).1.contains(&me) {
            assert!(start.elapsed().as_secs() < 30, "{me}: {}", bars(&mut app).1);
            app.tick();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    #[cfg(not(unix))]
    let _ = info;

    let (_d, _c, mut app) = app_screen("[ui]\nshow_host = false\nshow_load = false\n");
    let (top, _) = top_and_info(&mut app);
    assert!(top.starts_with('2'), "{top}");
}

/// The app with a load that the test feeds.
fn app_with_load(config: &str) -> (AppDirs, std::sync::mpsc::Sender<Load>, crate::app::App) {
    let (d, c, mut app) = app_screen(config);
    let (tx, rx) = std::sync::mpsc::channel();
    app.top_load = TopLoad::fed(rx);
    ((d, c), tx, app)
}

type AppDirs = (tempfile::TempDir, tempfile::TempDir);

fn picture(app: &mut crate::app::App, w: u16) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, 20)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    t.backend().buffer().clone()
}

#[test]
fn the_load_stands_beside_the_name_and_a_high_one_is_an_alarm() {
    let (_dirs, tx, mut app) = app_with_load("[ui]\nshow_load = \"numbers\"\n");
    let start = " macOS macbook │ CPU  --% RAM  --% │2";
    assert!(row(&picture(&mut app, 120), 0).starts_with(start));
    tx.send(Load {
        cpu: 97.0,
        mem: 41.0,
    })
    .unwrap();
    assert!(app.tick_top_load());
    let buf = picture(&mut app, 120);
    let top = row(&buf, 0);
    assert!(
        top.starts_with(" macOS macbook │ CPU  97% RAM  41% │2"),
        "{top}"
    );
    let (danger, title) = (app.theme.danger_bg, app.theme.title);
    let bg = |x: u16| buf[(x, 0)].bg;
    assert_eq!([bg(1), bg(17), bg(24)], [title, danger, danger]);
    assert_eq!([bg(26), bg(33)], [title, title], "memory has room");
}

/// The keys keep all they show, and the room that is left is made use of.
#[test]
fn a_narrow_screen_shows_what_has_room_beside_the_keys() {
    let h = mac();
    let load = |f| match f {
        Form::Full => 25,
        Form::Small => 7,
    };
    let k = english();
    let mut seen = Vec::new();
    for w in (40..200).rev() {
        let (name, form) = cells(Some(&h), load, w, &k);
        let taken = name.as_ref().map_or(0, |t| t.width() + 1) + form.map_or(0, |f| load(f) + 1);
        assert!(keys_fit(w, taken, &k), "{w}");
        let now = (name.map(|t| t.trim().to_string()), form);
        if seen.last() != Some(&now) {
            seen.push(now);
        }
    }
    let long = || Some("macOS macbook".to_string());
    let short = || Some("macbook".to_string());
    let want = [
        (long(), Some(Form::Full)),
        (short(), Some(Form::Full)),
        (long(), Some(Form::Small)),
        (short(), Some(Form::Small)),
        (long(), None),
        (short(), None),
        (None, None),
    ];
    assert_eq!(seen, want);
    // the load alone, where the name is turned off
    assert_eq!(cells(None, load, 160, &k), (None, Some(Form::Full)));
}

#[test]
fn the_config_colors_the_name_and_the_load() {
    let config = "[ui]\nhost_fg = \"white\"\nhost_bg = \"#AA0000\"\n";
    let (_dirs, _tx, mut app) = app_with_load(config);
    use ratatui::style::Color::{Indexed, Rgb, White};
    let red = Rgb(0xAA, 0, 0);
    let buf = picture(&mut app, 120);
    for x in [1, 8, 17, 24, 40] {
        assert_eq!((buf[(x, 0)].fg, buf[(x, 0)].bg), (White, red), "{x}");
    }
    // a terminal of 256 colours gets the nearest of them
    app.truecolor = false;
    assert_eq!(picture(&mut app, 120)[(1, 0)].bg, Indexed(124));
}

/// The dots turn only where they are seen and nothing asks for a key.
#[test]
fn the_dots_stand_still_under_a_question_and_a_viewer() {
    use crossterm::event::{KeyCode, KeyEvent};
    thread_local! {
        static NOW: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    }
    fn now() -> std::time::Instant {
        NOW.get().unwrap()
    }
    NOW.set(Some(std::time::Instant::now()));
    let (_dirs, tx, mut app) = app_with_load("");
    app.mono = now;
    tx.send(Load {
        cpu: 100.0,
        mem: 41.0,
    })
    .unwrap();
    let runs = |app: &mut crate::app::App| {
        picture(app, 120);
        let mut moved = 0;
        for _ in 0..20 {
            NOW.set(NOW.get().map(|t| t + std::time::Duration::from_millis(50)));
            moved += usize::from(app.tick_top_load());
        }
        moved
    };
    assert!(runs(&mut app) > 0);
    app.handle_key(KeyEvent::from(KeyCode::F(7)));
    assert!(app.dialog.is_some());
    assert_eq!(runs(&mut app), 0, "a question");
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert!(runs(&mut app) > 0);
    app.handle_key(KeyEvent::from(KeyCode::Down));
    app.handle_key(KeyEvent::from(KeyCode::F(3)));
    assert!(app.viewer.is_some());
    assert_eq!(runs(&mut app), 0, "the viewer");
}

/// The main loop takes a key that waited for a picture as no answer to it: a
/// step of the dots is no such picture.
#[test]
fn a_tick_tells_whether_the_load_alone_has_changed() {
    let (_dirs, tx, mut app) = app_with_load("[ui]\nshow_load = \"numbers\"\n");
    let start = std::time::Instant::now();
    loop {
        picture(&mut app, 120);
        if !app.tick() {
            break;
        }
        assert!(start.elapsed().as_secs() < 30, "never quiet");
    }
    assert!(!app.only_the_load_changed());
    let mut cpu = 20.0;
    let mut load_alone = || {
        cpu += 1.0;
        tx.send(Load { cpu, mem: 41.0 }).unwrap();
    };
    // (a minute that passes just now is news of its own)
    let alone = (0..3).any(|_| {
        load_alone();
        app.tick() && app.only_the_load_changed()
    });
    assert!(alone);
    load_alone();
    app.spawn_tx.send("Run: x".into()).unwrap();
    assert!(app.tick() && !app.only_the_load_changed());
}

#[test]
fn a_press_on_the_load_opens_the_monitor() {
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let (_dirs, _tx, mut app) = app_with_load("");
    picture(&mut app, 120);
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 20,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_event(Event::Mouse(press));
    assert!(app.monitor.is_some());
    // under a question it is none of what can be pressed
    let (_dirs, _tx, mut app) = app_with_load("");
    app.handle_key(crossterm::event::KeyCode::F(7).into());
    picture(&mut app, 120);
    app.handle_event(Event::Mouse(press));
    assert!(app.monitor.is_none() && app.dialog.is_some());
}

/// A computer that cannot be measured shows no dashes for ever.
#[test]
fn a_load_that_never_comes_is_not_shown() {
    let (_dirs, tx, mut app) = app_with_load("");
    assert!(row(&picture(&mut app, 120), 0).contains("--%"));
    drop(tx);
    assert!(app.tick_top_load());
    let top = row(&picture(&mut app, 120), 0);
    assert!(top.starts_with(" macOS macbook │2"), "{top}");
    assert!(!app.tick_top_load());
}

#[test]
fn today_makes_way_for_the_owner_and_the_entry_never_does() {
    let list = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
    let entry = "File 26-12-23 16:38 rw-------";
    // each cell takes its text and three columns: 38 the entry, 7 the owner,
    // 11 the date, 6 the weekday, 9 the clock
    let cells = |owner: Option<&str>, room| {
        let today = list("26-12-24 Wed 4:38pm");
        info_cells(list(entry), owner.map(String::from), today, room).join(" ")
    };
    let all = format!("{entry} choi 26-12-24 Wed 4:38pm");
    assert_eq!(cells(Some("choi"), 71), all);
    assert_eq!(
        cells(Some("choi"), 70),
        format!("{entry} choi 26-12-24 4:38pm")
    );
    assert_eq!(cells(Some("choi"), 64), format!("{entry} choi 4:38pm"));
    assert_eq!(cells(Some("choi"), 54), format!("{entry} choi 4:38pm"));
    assert_eq!(cells(Some("choi"), 53), format!("{entry} choi"));
    assert_eq!(cells(Some("choi"), 45), format!("{entry} choi"));
    // no room at all: as without an owner
    let without = format!("{entry} 26-12-24 Wed 4:38pm");
    assert_eq!(cells(Some("choi"), 44), without);
    assert_eq!(cells(None, 74), without);
}

/// A directory service that does not answer.
#[cfg(unix)]
#[test]
fn a_lookup_that_hangs_holds_up_neither_the_listing_nor_the_screen() {
    use std::sync::{Arc, mpsc::channel};
    let (_d, _c, mut app) = app_screen("");
    let (release, hold) = channel::<()>();
    let hold = std::sync::Mutex::new(hold);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let lookup = Arc::new(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = hold.lock().unwrap().recv();
        crate::owner::Found {
            name: "late".into(),
            sure: true,
        }
    });
    app.loader = crate::loader::Loader::default().with_owner_lookup(lookup);
    let start = std::time::Instant::now();
    let (_, info) = top_and_info(&mut app);
    for _ in 0..50 {
        app.tick();
    }
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    assert!(info.contains("rw-"), "the rest is there: {info}");
    release.send(()).unwrap();
    while !bars(&mut app).1.contains("│ late │") {
        assert!(start.elapsed().as_secs() < 30, "{}", bars(&mut app).1);
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let asked = calls.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(asked, 1, "once for each user");
}

thread_local! {
    static CLOCK: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

fn clock() -> std::time::Instant {
    CLOCK.get().unwrap()
}

/// Lets time pass on [`clock`].
fn pass(secs: u64) {
    CLOCK.set(Some(clock() + std::time::Duration::from_secs(secs)));
}

/// An app nobody has touched yet, on [`clock`], with a busy processor.
fn untouched_app(config: &str) -> (AppDirs, std::sync::mpsc::Sender<Load>, crate::app::App) {
    let (dirs, tx, mut app) = app_with_load(config);
    CLOCK.set(Some(app.mono_epoch));
    app.mono = clock;
    let load = Load {
        cpu: 100.0,
        mem: 41.0,
    };
    tx.send(load).unwrap();
    picture(&mut app, 120);
    (dirs, tx, app)
}

/// It is measured and moves (as soon as there are numbers), or neither.
fn load_goes_on(app: &mut crate::app::App) -> bool {
    let dashes = |app: &crate::app::App| app.top_load.numbers().0 == [" --%", " --%"];
    pass(1);
    let known = !dashes(app);
    let moves = app.tick_top_load();
    let unknown = dashes(app);
    let goes_on = app.top_load.measures();
    if goes_on {
        assert_eq!(moves, !unknown);
    } else {
        // (the old numbers go, with one picture)
        assert_eq!(moves, known);
        assert!(unknown && !app.tick_top_load());
    }
    goes_on
}

#[test]
fn the_load_rests_after_five_minutes_without_input() {
    let (_dirs, tx, mut app) = untouched_app("");
    assert!(load_goes_on(&mut app));
    pass(297);
    assert!(load_goes_on(&mut app), "299 seconds");
    assert!(!load_goes_on(&mut app), "300 seconds");
    // the clock below draws the screen every minute
    picture(&mut app, 120);
    assert!(!app.top_load.measures());
    let row_of = |app: &mut crate::app::App| row(&picture(app, 120), 0);
    assert!(row_of(&mut app).contains("CPU  --% RAM  --%"));
    // all else goes on
    app.spawn_tx.send("Run: x".into()).unwrap();
    assert!(app.tick() && !app.only_the_load_changed());
    assert_eq!(app.status.as_deref(), Some("Run: x"));
    // somebody is back
    app.note_input();
    assert!(load_goes_on(&mut app));
    tx.send(Load {
        cpu: 4.0,
        mem: 41.0,
    })
    .unwrap();
    assert!(app.tick_top_load());
    assert!(row_of(&mut app).contains("CPU   4% RAM  41%"));
}

#[test]
fn the_key_that_ends_the_rest_does_its_work() {
    use crossterm::event::{Event, KeyCode, KeyEvent};
    let (_dirs, _tx, mut app) = untouched_app("");
    pass(1000);
    assert!(!load_goes_on(&mut app));
    let before = app.panels[app.active].cursor;
    assert!(app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down))));
    assert_eq!(app.panels[app.active].cursor, before + 1);
    // (no picture was drawn yet)
    app.tick_top_load();
    assert!(app.top_load.measures());
    // and the time starts over
    pass(297);
    assert!(load_goes_on(&mut app));
    pass(2);
    assert!(!load_goes_on(&mut app));
}

#[test]
fn input_that_changes_nothing_ends_the_rest_and_a_resize_does_not() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use crossterm::event::{ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind};
    let (_dirs, _tx, mut app) = untouched_app("");
    let key = |code, kind| Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 60,
            row: 10,
            modifiers: KeyModifiers::NONE,
        })
    };
    let shift = KeyCode::Modifier(ModifierKeyCode::LeftShift);
    for event in [
        mouse(MouseEventKind::Moved),
        Event::Paste("x".into()),
        key(shift, KeyEventKind::Press),
    ] {
        pass(300);
        assert!(!load_goes_on(&mut app), "{event:?}");
        app.handle_event(event.clone());
        assert!(load_goes_on(&mut app), "{event:?}");
    }
    app.handle_event(key(shift, KeyEventKind::Release));
    // these neither put the rest off nor end it
    for event in [
        Event::Resize(120, 20),
        Event::FocusGained,
        Event::FocusLost,
        key(KeyCode::Down, KeyEventKind::Release),
        mouse(MouseEventKind::Up(MouseButton::Left)),
    ] {
        app.note_input();
        pass(298);
        app.handle_event(event.clone());
        assert!(load_goes_on(&mut app), "{event:?}");
        assert!(!load_goes_on(&mut app), "{event:?}");
        app.handle_event(event.clone());
        assert!(!load_goes_on(&mut app), "{event:?}");
    }
}

#[test]
fn the_config_says_when_the_load_rests() {
    let (_dirs, _tx, mut app) = untouched_app("[ui]\nidle_rest_minutes = 1\n");
    pass(58);
    assert!(load_goes_on(&mut app));
    assert!(!load_goes_on(&mut app));
    // a config that is read again counts at once
    app.settings.ui.idle_rest_minutes = 0;
    assert!(load_goes_on(&mut app));
    pass(1_000_000);
    assert!(load_goes_on(&mut app));
}

/// Hours in an editor are no rest: who leaves it is there.
#[test]
fn a_program_that_gives_the_terminal_back_ends_the_rest() {
    let (_dirs, _tx, mut app) = untouched_app("");
    pass(9000);
    assert!(!load_goes_on(&mut app));
    app.terminal_returned();
    assert!(load_goes_on(&mut app));
}

/// A session with a server whose `uname -s` says `uname`; `release`: what the
/// worker brings of it.
fn server(name: &str, uname: &str, release: Option<&str>) -> crate::session::RemoteSession {
    use crate::remote::{ScpMode, SshTarget, parse_uname};
    let target = SshTarget {
        host: "192.0.2.7".into(),
        port: None,
        control_path: "/tmp/none".into(),
    };
    let cmd = crate::testutil::FakeCmd::new(|_| crate::testutil::ok(""));
    let s = crate::session::RemoteSession::new(
        name.into(),
        target,
        parse_uname(uname),
        ScpMode::Sftp,
        cmd,
    );
    s.note_system(uname);
    if let Some(text) = release {
        let out = [b"/home/me\0os-release\0", text.as_bytes(), b"\0"].concat();
        s.keep_server_home(crate::server_home::parse(&out));
    }
    s
}

#[test]
fn a_server_is_named_as_in_its_path_line_with_its_own_system() {
    let named = |name: &str, uname: &str, release| {
        let h = Host::of_server(&server(name, uname, release)).unwrap();
        (h.os, h.name, h.icon)
    };
    let icon = crate::icons::os_icon;
    let ubuntu = "NAME=\"Ubuntu\"\nID=ubuntu\n";
    for (uname, release, os, picture) in [
        ("Linux", None, "Linux", "linux"),
        ("Linux", Some(ubuntu), "Ubuntu", "ubuntu"),
        ("Linux", Some(""), "Linux", "linux"),
        ("Darwin", None, "macOS", "macos"),
        ("FreeBSD\n", None, "FreeBSD", "freebsd"),
        ("MINGW64_NT-10.0-22631", None, "Windows", "windows"),
    ] {
        let want = (os.to_string(), "web".to_string(), icon(picture));
        assert_eq!(named("web", uname, release), want, "{uname} {release:?}");
    }
    assert_eq!(named("web", "SunOS", None).0, "SunOS");
    assert_eq!(named("web", "", None).0, "Unix");
    // an alias stays whole: `path` shows it so
    assert_eq!(named("web.example.com", "Linux", None).1, "web.example.com");
    // another computer's words: no escapes, no line without an end
    let long = format!("NAME=\"\x1b[31m{}\"\n", "한".repeat(200));
    let (os, ..) = named("a\x1b[2Jb", "Linux", Some(&long));
    assert!(!os.contains('\x1b') && os.width() <= NAME_MAX, "{os:?}");
    assert_eq!(named("a\x1b[2Jb", "Linux", None).1, "a?[2Jb");
    let endless = server("web", &"X".repeat(100_000), None);
    assert!(endless.system_name().len() <= 64);
}

#[test]
fn a_name_on_the_colour_of_a_system_can_be_read() {
    use crate::compare_view::contrast;
    use crate::theme::{RemoteOsThemeKey as Os, to_256};
    let colors = ServerColors::default();
    let all = [Os::Linux, Os::Windows, Os::MacOs, Os::Bsd, Os::Other];
    let mut seen = Vec::new();
    for os in all {
        let (text, back) = colors.of(os).unwrap();
        for (text, back) in [(text, back), (to_256(text), to_256(back))] {
            let ratio = contrast(text, back).unwrap();
            assert!(ratio >= 4.5, "{os:?} {back:?}: {ratio}");
            assert!(!seen.contains(&back), "{os:?}: as another one's");
            seen.push(back);
        }
        assert_eq!(ServerColors::all(None).of(os), None);
    }
}
