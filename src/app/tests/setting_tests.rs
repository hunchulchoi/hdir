//! HDIR-492: the settings window. Only temporary folders are read or written.

use super::job_window::{fake_mono, tick_until};
use super::*;
use crate::i18n::{Lang, with_lang};
use crate::setting_text::Key;
use crate::toolwin::Kind;

struct Env {
    _src: TempDir,
    cfg: TempDir,
    app: App,
}

/// hdir with `config` as its file (`None`: there is none), the window open.
fn env(config: Option<&str>) -> Env {
    let (src, mut app) = fixture();
    let cfg = tempfile::tempdir().unwrap();
    if let Some(text) = config {
        fs::write(config::config_file(cfg.path()), text).unwrap();
    }
    app.configure(Some(cfg.path().to_path_buf()), None);
    app.mono = fake_mono;
    app.palette_paste_gap = Duration::ZERO;
    draw_text(&mut app, 120, 40);
    app.panel_action(Action::Settings);
    let mut e = Env {
        _src: src,
        cfg,
        app,
    };
    settle(&mut e.app);
    assert_eq!(e.app.tool_window(), Some(Kind::Settings));
    e
}

fn settle(app: &mut App) {
    let busy = |a: &App| a.setting_win.as_ref().is_some_and(|p| p.loading());
    tick_until(app, "the settings are read", |a| {
        !busy(a) && a.task.is_none() && !a.config_reread
    });
}

impl Env {
    fn file(&self) -> String {
        fs::read_to_string(config::config_file(self.cfg.path())).unwrap_or_default()
    }

    fn write(&self, text: &str) {
        fs::write(config::config_file(self.cfg.path()), text).unwrap();
    }

    /// The cursor on `name`, by way of the filter.
    fn on(&mut self, name: &str) {
        press(&mut self.app, KeyCode::Esc);
        if self.app.setting_win.is_none() {
            self.app.panel_action(Action::Settings);
            settle(&mut self.app);
        }
        press(&mut self.app, KeyCode::Char('/'));
        type_text(&mut self.app, name);
        press(&mut self.app, KeyCode::Enter);
        let now = |app: &App| app.setting_win.as_ref().unwrap().current().unwrap().key;
        while now(&self.app).to_string() != name {
            // (others may have it in what they are about)
            let before = now(&self.app);
            press(&mut self.app, KeyCode::Down);
            assert_ne!(now(&self.app), before, "{name} is not there");
        }
    }

    /// Line `label` of the open list.
    fn choose(&mut self, label: &str) {
        press(&mut self.app, KeyCode::Enter);
        let items = menu_items(&self.app);
        let at = items.iter().position(|i| i == label);
        let at = at.unwrap_or_else(|| panic!("{label}: {items:?}"));
        press(&mut self.app, KeyCode::Home);
        for _ in 0..at {
            press(&mut self.app, KeyCode::Down);
        }
        press(&mut self.app, KeyCode::Enter);
        assert!(self.app.menu.is_none());
        settle(&mut self.app);
    }

    /// Answers the box for a number or a colour.
    fn answer(&mut self, text: &str) {
        press_mods(&mut self.app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        while matches!(&self.app.dialog, Some((Dialog::Input { value, .. }, _)) if !value.is_empty())
        {
            press(&mut self.app, KeyCode::Backspace);
        }
        type_text(&mut self.app, text);
        press(&mut self.app, KeyCode::Enter);
        settle(&mut self.app);
    }

    fn said(&self) -> String {
        self.app.status.clone().unwrap_or_default()
    }
}

#[test]
fn settings_window_shows_what_counts_and_where_it_comes_from() {
    let config = "# mine\nsplash = false\n[ui]\nidle_rest_minutes = \"x\"\n";
    with_lang(Lang::Ko, || {
        let mut e = env(Some(config));
        for (w, h) in [(120, 40), (80, 24), (48, 20)] {
            e.on("splash");
            let text = draw_text(&mut e.app, w, h);
            for part in ["시작 화면", "끔", "splash · 파일 2번째 줄"] {
                assert!(text.contains(part), "{w}: {part}\n{text}");
            }
            assert!(text.contains("다음에 켤"), "{w}\n{text}");
            e.on("confirm_quit");
            let text = draw_text(&mut e.app, w, h);
            assert!(text.contains("confirm_quit · 기본값"), "{w}\n{text}");
            e.on("ui.idle_rest_minutes");
            let text = draw_text(&mut e.app, w, h);
            assert!(text.contains("(잘못된 값)"), "{w}\n{text}");
        }
    });
    with_lang(Lang::En, || {
        let mut e = env(Some("lang = \"en\"\nsplash = false\n"));
        e.on("splash");
        let text = draw_text(&mut e.app, 100, 30);
        assert!(text.contains("splash · line 2 of the file"), "{text}");
        assert!(text.is_ascii() || !text.contains("설정"), "{text}");
    });
}

#[test]
fn settings_window_goes_from_setting_to_setting_and_keeps_the_headings() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        let row = |e: &Env| e.app.setting_win.as_ref().unwrap().current().unwrap().key;
        assert_eq!(row(&e), Key::top("lang"));
        assert!(draw_text(&mut e.app, 100, 24).contains("화면"));
        press(&mut e.app, KeyCode::Up);
        assert_eq!(row(&e), Key::top("lang"));
        let mut seen = vec![row(&e)];
        loop {
            press(&mut e.app, KeyCode::Down);
            if row(&e) == *seen.last().unwrap() {
                break;
            }
            seen.push(row(&e));
            draw_text(&mut e.app, 60, 16);
        }
        let all: Vec<Key> = crate::setting_table::rows().map(|r| r.key).collect();
        assert_eq!(seen, all);
        press(&mut e.app, KeyCode::Home);
        assert_eq!(row(&e), all[0]);
        press(&mut e.app, KeyCode::End);
        assert_eq!(Some(&row(&e)), all.last());
        press(&mut e.app, KeyCode::PageUp);
        assert!(all.contains(&row(&e)));
        // nothing matches: no key does harm
        press(&mut e.app, KeyCode::Char('/'));
        type_text(&mut e.app, "zzz");
        press(&mut e.app, KeyCode::Enter);
        for code in [KeyCode::Down, KeyCode::Enter, KeyCode::Char(' ')] {
            press(&mut e.app, code);
        }
        assert!(draw_text(&mut e.app, 100, 24).contains("일치하는 항목 없음"));
        assert!(e.app.menu.is_none() && e.app.dialog.is_none());
    });
}

#[test]
fn settings_window_a_value_picked_is_saved_and_counts_at_once() {
    with_lang(Lang::Ko, || {
        let mut e = env(Some("# 내 설정\nconfirm_quit = true # 늘\n\n[ui]\n"));
        assert!(e.app.settings.confirm_quit);
        e.on("confirm_quit");
        e.choose("끔");
        assert_eq!(e.file(), "# 내 설정\nconfirm_quit = false # 늘\n\n[ui]\n");
        assert!(!e.app.settings.confirm_quit);
        assert!(e.said().contains("끝낼 때 확인 = 끔"), "{}", e.said());
        // Space: the other one
        press(&mut e.app, KeyCode::Char(' '));
        settle(&mut e.app);
        assert!(e.file().contains("confirm_quit = true # 늘"));
        assert!(e.app.settings.confirm_quit);
        e.choose("기본값으로");
        assert_eq!(e.file(), "# 내 설정\n\n[ui]\n");
        // what needs a start says so
        e.on("splash");
        e.choose("끔");
        assert!(e.said().contains("다음에 켤 때부터"), "{}", e.said());
        assert!(!e.app.settings.splash);
    });
}

/// Closed at once after the choice: it is saved and counts all the same.
#[test]
fn settings_window_closed_while_it_saves_the_choice_still_counts() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        e.on("confirm_quit");
        press(&mut e.app, KeyCode::Char(' '));
        assert!(e.app.setting_win.as_ref().unwrap().saving());
        press(&mut e.app, KeyCode::Char('q'));
        assert!(e.app.setting_win.is_none());
        tick_until(&mut e.app, "it counts", |a| !a.settings.confirm_quit);
        assert_eq!(e.file(), "confirm_quit = false\n");
        assert!(e.said().contains("저장함"), "{}", e.said());
    });
}

/// Closed and opened again before that is written: the window has read the old
/// value, and picking that must not pass for "it is that already".
#[test]
fn settings_window_opened_again_waits_for_what_the_closed_one_saves() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        let (go, held) = std::sync::mpsc::channel::<()>();
        e.app.write_answer(move || {
            let _ = held.recv();
        });
        e.on("confirm_quit");
        press(&mut e.app, KeyCode::Char(' '));
        press(&mut e.app, KeyCode::Char('q'));
        e.app.panel_action(Action::Settings);
        settle(&mut e.app);
        let key = Key::top("confirm_quit");
        let on = Some(toml::Value::Boolean(true));
        e.app.pick_setting(key, on.clone());
        assert!(e.said().contains("읽거나 쓰는 중"), "{}", e.said());
        go.send(()).unwrap();
        tick_until(&mut e.app, "it counts", |a| !a.settings.confirm_quit);
        settle(&mut e.app);
        assert_eq!(e.file(), "confirm_quit = false\n");
        e.app.pick_setting(key, on);
        settle(&mut e.app);
        assert_eq!(e.file(), "confirm_quit = true\n");
        assert!(e.app.settings.confirm_quit);
    });
}

/// The theme menu writes the same file: what the window shows is old then.
#[test]
fn settings_window_a_theme_of_the_menu_is_followed() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        let key = Key::of("theme", "classic");
        let mdir = Some(toml::Value::String("mdir".into()));
        e.app.commit_theme("dark");
        e.app.pick_setting(key, mdir.clone());
        assert!(e.said().contains("읽거나 쓰는 중"), "{}", e.said());
        settle(&mut e.app);
        assert!(e.file().contains("classic = \"dark\""), "{}", e.file());
        e.app.pick_setting(key, mdir);
        settle(&mut e.app);
        assert!(e.file().contains("classic = \"mdir\""), "{}", e.file());
        assert_eq!(e.app.theme.name, "mdir");
    });
}

/// It shows "on", which somebody has changed in the file: picking "on" is no
/// "it is that already".
#[test]
fn settings_window_looks_at_the_file_also_for_the_value_it_shows() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        let key = Key::top("mask_env");
        let on = Some(toml::Value::Boolean(true));
        e.write("mask_env = false\n");
        e.app.pick_setting(key, on.clone());
        settle(&mut e.app);
        assert!(e.said().contains("저장하지 않음"), "{}", e.said());
        e.app.pick_setting(key, on);
        settle(&mut e.app);
        assert_eq!(e.file(), "mask_env = true\n");
        assert!(e.app.settings.mask_env);
    });
}

#[test]
fn settings_window_says_that_it_cannot_save_where_the_folder_hangs() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        let key = Key::top("mouse");
        let off = Some(toml::Value::Boolean(false));
        let threads = Arc::clone(&e.app.setting_threads);
        // (the worker of the read may still be ending)
        let end = std::time::Instant::now() + Duration::from_secs(30);
        while threads.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(Duration::from_millis(2));
        }
        threads.store(9, std::sync::atomic::Ordering::SeqCst);
        e.app.pick_setting(key, off.clone());
        assert!(e.said().contains("답하지 않음"), "{}", e.said());
        threads.store(0, std::sync::atomic::Ordering::SeqCst);
        e.app.tick();
        settle(&mut e.app);
        e.app.pick_setting(key, off);
        settle(&mut e.app);
        assert_eq!(e.file(), "mouse = false\n");
    });
}

#[test]
fn settings_window_picking_what_is_there_writes_nothing() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        e.on("confirm_quit");
        e.choose("켬");
        assert!(e.said().contains("이미 그 값"), "{}", e.said());
        press(&mut e.app, KeyCode::Enter);
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.menu.is_none());
        settle(&mut e.app);
        assert!(!config::config_file(e.cfg.path()).exists());
        // the first change makes the file
        press(&mut e.app, KeyCode::Char('t'));
        settle(&mut e.app);
        assert_eq!(e.file(), "confirm_quit = false\n");
    });
}

#[test]
fn settings_window_a_number_and_a_colour_are_typed() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        e.on("auto_refresh_network_seconds");
        press(&mut e.app, KeyCode::Enter);
        e.answer("999");
        assert!(e.app.dialog.is_some(), "asked again");
        assert!(draw_text(&mut e.app, 80, 24).contains("2~120"));
        assert_eq!(e.file(), "");
        e.answer("30");
        assert_eq!(e.file(), "auto_refresh_network_seconds = 30\n");
        assert_eq!(e.app.settings.network_refresh.start.as_secs(), 30);
        press(&mut e.app, KeyCode::Enter);
        e.answer("");
        assert_eq!(e.file(), "");
        e.on("ui.host_bg");
        press(&mut e.app, KeyCode::Enter);
        e.answer("#AA0000");
        assert!(e.file().contains("host_bg = \"#AA0000\""));
        assert!(e.app.settings.ui.host_bg.is_some());
        press(&mut e.app, KeyCode::Enter);
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.dialog.is_none() && e.app.setting_win.is_some());
    });
}

/// Somebody saves the file between the look at it and the choice.
#[test]
fn settings_window_does_not_write_over_what_it_has_not_shown() {
    with_lang(Lang::Ko, || {
        let mut e = env(Some("mouse = true\n"));
        e.on("mouse");
        e.write("mouse = \"later\"\n# new\n");
        e.choose("끔");
        assert_eq!(e.file(), "mouse = \"later\"\n# new\n");
        assert!(e.said().contains("저장하지 않음"), "{}", e.said());
        assert!(draw_text(&mut e.app, 100, 30).contains("(잘못된 값)"));
        // another line is no hindrance, and stays
        e.write("splash = false\nmouse = \"later\"\n");
        e.choose("끔");
        assert_eq!(e.file(), "splash = false\nmouse = false\n");
        assert!(!e.app.settings.splash);
    });
}

#[test]
fn settings_window_changes_nothing_in_a_file_that_cannot_be_parsed() {
    with_lang(Lang::Ko, || {
        let twice = "mouse = true\nsplash = true\nmouse = false\n";
        let mut e = env(Some(twice));
        let text = draw_text(&mut e.app, 100, 30);
        assert!(text.contains("3번째 줄"), "{text}");
        for code in [KeyCode::Enter, KeyCode::Char(' ')] {
            press(&mut e.app, code);
            settle(&mut e.app);
            assert!(e.app.menu.is_none(), "{code:?}");
            assert!(e.said().contains("3번째 줄"), "{}", e.said());
        }
        assert_eq!(e.file(), twice);
        // mended by hand it goes on
        e.write("mouse = true\n");
        press(&mut e.app, KeyCode::Char('r'));
        settle(&mut e.app);
        e.on("mouse");
        e.choose("끔");
        assert_eq!(e.file(), "mouse = false\n");
    });
}

/// hdir started without its file (it could not be read): what the window
/// would write may take the place of settings nobody has seen.
#[test]
fn settings_window_does_not_save_while_hdir_runs_without_its_file() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        fs::create_dir(config::config_file(e.cfg.path())).unwrap();
        e.app.reload_config();
        settle(&mut e.app);
        assert!(e.app.settings.unread);
        fs::remove_dir(config::config_file(e.cfg.path())).unwrap();
        press(&mut e.app, KeyCode::Char('r'));
        settle(&mut e.app);
        e.on("mouse");
        for code in [KeyCode::Enter, KeyCode::Char(' ')] {
            press(&mut e.app, code);
            settle(&mut e.app);
            assert!(e.said().contains("설정 다시 읽기"), "{}", e.said());
        }
        assert!(!config::config_file(e.cfg.path()).exists());
        e.app.reload_config();
        settle(&mut e.app);
        press(&mut e.app, KeyCode::Char(' '));
        settle(&mut e.app);
        assert_eq!(e.file(), "mouse = false\n");
    });
}

/// `\ z s`, `\ z t` and `\ z p` hold for this run, until the same setting is
/// picked.
#[test]
fn settings_window_a_choice_ends_what_was_changed_for_this_run() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        e.app.toggle_mouse();
        e.on("mouse");
        assert!(draw_text(&mut e.app, 100, 30).contains("지금은 다름: 끔"));
        e.choose("켬");
        assert!(e.app.mouse_is_on() && e.file().is_empty());
        e.app.toggle_mouse();
        e.choose("끔");
        e.choose("켬");
        assert!(e.app.mouse_is_on());

        e.app.third_override = Some(true);
        e.on("ui.third_column");
        e.choose("끔");
        assert_eq!(e.app.third_override, None);

        e.app.toggle_panel_count();
        e.on("ui.single_panel_width");
        let text = draw_text(&mut e.app, 100, 30);
        assert!(text.contains("지금은 다름"), "{text}");
        press(&mut e.app, KeyCode::Enter);
        e.answer("0");
        assert_eq!(e.app.panel_count, crate::panels_layout::Override::default());
    });
}

#[test]
fn settings_window_a_theme_is_seen_at_once() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        let before = e.app.theme.clone();
        e.on("theme.classic");
        e.choose("light");
        assert_eq!(e.file(), "[theme]\nclassic = \"light\"\n");
        assert!(e.app.theme != before);
        assert_eq!(e.app.theme.name, "light");
    });
}

/// What is in the file is wrong, not what hdir goes by.
#[test]
fn settings_window_a_theme_that_is_not_there_is_wrong_and_no_more() {
    with_lang(Lang::Ko, || {
        let mut e = env(Some("[theme]\nclassic = \"gone\"\n"));
        e.on("theme.classic");
        let text = draw_text(&mut e.app, 200, 40);
        assert!(text.contains("mdir (잘못된 값)"), "{text}");
        assert!(!text.contains("지금은"), "{text}");
        e.choose("mdir");
        assert_eq!(e.file(), "[theme]\nclassic = \"mdir\"\n");
    });
}

#[test]
fn settings_window_never_shows_what_a_command_says() {
    with_lang(Lang::Ko, || {
        // (of the last one the reader says what is written there)
        let config = [
            "ide = 's3cret'",
            "assoc = 's3cret'",
            "[[servers]]",
            "name = 'h1dden'",
            "host = 'h1dden'",
        ];
        let config = config.join("\n");
        let mut e = env(Some(&config));
        press(&mut e.app, KeyCode::Char('f'));
        for name in ["ide", "servers", "assoc"] {
            e.on(name);
            press(&mut e.app, KeyCode::Enter);
            assert!(e.said().contains("편집기"), "{}", e.said());
            e.app.status = None;
            let text = draw_text(&mut e.app, 240, 40);
            assert!(
                !text.contains("s3cret") && !text.contains("h1dden"),
                "{text}"
            );
            assert!(e.app.menu.is_none() && e.app.dialog.is_none());
        }
        assert_eq!(e.file(), config);
    });
}

/// What an editor or another hdir wrote is shown after the next reading, and
/// until then what hdir goes by.
#[test]
fn settings_window_follows_the_settings_read_again() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        e.on("mask_env");
        e.write("mask_env = false\n");
        press(&mut e.app, KeyCode::Char('r'));
        settle(&mut e.app);
        let text = draw_text(&mut e.app, 100, 30);
        assert!(text.contains("지금은 다름: 켬"), "{text}");
        e.app.reload_config();
        settle(&mut e.app);
        let text = draw_text(&mut e.app, 100, 30);
        assert!(!text.contains("지금은 다름"), "{text}");
        assert!(text.contains("파일 1번째 줄"), "{text}");
    });
}

#[test]
fn settings_window_opens_by_the_leader_and_the_menu_and_e_edits() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        press(&mut e.app, KeyCode::Char('q'));
        assert!(e.app.setting_win.is_none());
        type_text(&mut e.app, "\\zo");
        assert_eq!(e.app.tool_window(), Some(Kind::Settings));
        settle(&mut e.app);
        press(&mut e.app, KeyCode::Esc);
        assert!(e.app.setting_win.is_none());
        press(&mut e.app, KeyCode::F(9));
        assert!(menu_items(&e.app)[MENU_SETTINGS].starts_with("설정"));
        press(&mut e.app, KeyCode::End);
        press(&mut e.app, KeyCode::Enter);
        assert_eq!(e.app.tool_window(), Some(Kind::Settings));
        settle(&mut e.app);
        press(&mut e.app, KeyCode::Char('e'));
        assert!(e.app.setting_win.is_none());
        let job = e.app.pending_edit.as_ref().unwrap();
        assert!(job.config.is_some());
    });
}

/// With the Korean input on a letter does nothing and says so, as in the other
/// windows; the filter takes Hangul as text.
#[test]
fn settings_window_tells_of_the_korean_input_but_not_in_the_filter() {
    with_lang(Lang::Ko, || {
        let mut e = env(None);
        press(&mut e.app, KeyCode::Char('/'));
        type_text(&mut e.app, "마우스");
        assert_eq!(e.app.setting_win.as_ref().unwrap().filter(), "마우스");
        press(&mut e.app, KeyCode::Enter);
        let row = e.app.setting_win.as_ref().unwrap().current().unwrap();
        assert_eq!(row.key, Key::top("mouse"));
        // (the t key)
        press(&mut e.app, KeyCode::Char('ㅅ'));
        settle(&mut e.app);
        assert!(e.app.hangul_notice.is_some());
        assert_eq!(e.file(), "");
    });
}
