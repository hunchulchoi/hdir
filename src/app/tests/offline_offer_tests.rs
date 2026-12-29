//! HDIR-491: the question whether this computer is to be in the offline mode.
//! No server is asked, the clocks are fakes, the folders temporary.

use super::*;
use crate::update::Ended;

/// curl does not find the server.
fn nobody() -> Arc<Fake> {
    Arc::new(Fake::default())
}

/// hdir with `config`, whose server is not reached.
fn without_net(config: &str) -> T {
    may_come(setup_with(PLAIN, nobody(), config, |_| {}))
}

/// Another hdir of the same person.
fn beside(t: &T) -> T {
    let state = t.dir.path().join("상태 'x'").join("update-check");
    let change = |e: &mut crate::update::Env| e.state = Some(state);
    may_come(setup_with(PLAIN, nobody(), "", change))
}

fn done(app: &mut App) {
    let start = Instant::now();
    loop {
        settle(app);
        if !app.offline_offer_waits() && app.task.is_none() {
            // (a task that ended lets the next one begin)
            app.tick();
            if !app.offline_offer_waits() && app.task.is_none() {
                return;
            }
        }
        assert!(start.elapsed() < Duration::from_secs(30), "not done");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The next check of the timer.
fn next_check(t: &mut T) {
    NOW.set(NOW.get() + 15 * 60);
    pass(15 * 60 * 1_000);
    done(&mut t.app);
}

/// Two checks that failed, the question is open.
fn asked(config: &str) -> T {
    let mut t = without_net(config);
    done(&mut t.app);
    assert!(question(&t.app).is_none(), "one is not enough");
    next_check(&mut t);
    assert!(question(&t.app).is_some(), "{}", status(&t.app));
    t
}

fn question(app: &App) -> Option<(Vec<String>, usize)> {
    match &app.dialog {
        Some((
            Dialog::Choice {
                options, selected, ..
            },
            PendingAction::OfflineMode(_),
        )) => Some((options.clone(), *selected)),
        _ => None,
    }
}

fn config_text(t: &T) -> String {
    fs::read_to_string(t._cfg.path().join("config.toml")).unwrap()
}

/// What the counter keeps, once it is written.
fn kept(t: &T, want: &str) {
    let file = t.dir.path().join("상태 'x'").join("net-fails");
    let start = Instant::now();
    loop {
        let text = fs::read_to_string(&file).unwrap_or_default();
        if text.contains(want) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{text:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn hit(app: &mut App, code: KeyCode) {
    app.handle_key(key(code, KeyEventKind::Press));
}

#[test]
fn two_checks_that_reach_nobody_bring_the_question_with_no_chosen() {
    with_lang(Lang::Ko, || {
        let mut t = asked("");
        let (options, chosen) = question(&t.app).unwrap();
        assert_eq!(
            (options.join("|"), chosen),
            ("예(y)|아니오(n)|다시 묻지 않기(d)".into(), 1)
        );
        for (w, h) in [(100, 30), (80, 24), (48, 24)] {
            let text = screen(&mut t.app, w, h);
            for part in ["예(y)", "아니오(n)", "다시 묻지 않기(d)", "offline_mode"] {
                assert!(text.contains(part), "{w}: {part}\n{text}");
            }
        }
    });
}

#[test]
fn yes_turns_it_on_at_once_and_keeps_the_rest_of_the_config() {
    let mut t = asked("# 내 설정\n[update]\ninterval_hours = 1 # 자주\n");
    let asked_so_far = t.server.curls();
    pass(1_000);
    press(&mut t.app, 'y');
    assert!(t.app.settings.offline && t.app.dialog.is_none());
    done(&mut t.app);
    assert_eq!(
        config_text(&t),
        "offline_mode = true\n\n# 내 설정\n[update]\ninterval_hours = 1 # 자주\n"
    );
    assert!(
        status(&t.app).contains("offline_mode = false"),
        "{}",
        status(&t.app)
    );
    for _ in 0..3 {
        next_check(&mut t);
    }
    assert_eq!(t.server.curls(), asked_so_far, "the timer is off too");
    assert!(question(&t.app).is_none());
    // and a reload finds it
    t.app.reload_config();
    done(&mut t.app);
    assert!(t.app.settings.offline);
}

#[test]
fn a_no_changes_nothing_and_is_not_asked_about_again() {
    for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('n')] {
        let start = NOW.get();
        let mut t = asked("lang = \"ko\"\n");
        pass(1_000);
        hit(&mut t.app, code);
        assert!(t.app.dialog.is_none() && !t.app.settings.offline, "{code}");
        for _ in 0..4 {
            next_check(&mut t);
            assert!(t.app.dialog.is_none(), "{code}");
        }
        assert_eq!(config_text(&t), "lang = \"ko\"\n");
        // nor by the next start
        let mut next = beside(&t);
        done(&mut next.app);
        next_check(&mut next);
        assert!(next.app.dialog.is_none(), "{code}");
        // reached once, it is quiet for a month
        *t.server.body.lock().unwrap() = Some(b"0.1.1".to_vec());
        next_check(&mut t);
        kept(&t, "reached");
        *t.server.body.lock().unwrap() = None;
        NOW.set(NOW.get() + 6 * 3_600);
        next_check(&mut t);
        next_check(&mut t);
        assert!(t.app.dialog.is_none(), "{code}: the next trip");
        NOW.set(NOW.get() + 31 * 86_400);
        next_check(&mut t);
        assert!(question(&t.app).is_some(), "{code}: a month later");
        NOW.set(start);
    }
}

#[test]
fn never_is_kept() {
    let mut t = asked("");
    pass(1_000);
    press(&mut t.app, 'd');
    assert!(t.app.dialog.is_none() && !t.app.settings.offline);
    kept(&t, "never");
    assert!(t.app.task.is_none());
}

/// Nobody asked for it: what is typed, pasted or held as it comes is no
/// answer.
#[test]
fn keys_on_their_way_do_not_answer_it() {
    let mut t = asked("");
    for c in "yes, yes".chars() {
        press(&mut t.app, c);
        pass(200);
    }
    hit(&mut t.app, KeyCode::Left);
    hit(&mut t.app, KeyCode::Enter);
    assert_eq!(question(&t.app).expect("still open").1, 1);
    pass(5_000);
    t.app.burst = true;
    for c in "Yes".chars() {
        press(&mut t.app, c);
    }
    hit(&mut t.app, KeyCode::Enter);
    t.app.burst = false;
    pass(5_000);
    t.app
        .handle_key(key(KeyCode::Char('y'), KeyEventKind::Repeat));
    assert!(question(&t.app).is_some() && !t.app.settings.offline);
    // the Korean layout: told, as in every question, and no answer
    pass(5_000);
    press(&mut t.app, 'ㅛ');
    assert!(t.app.hangul_notice.is_some());
    hit(&mut t.app, KeyCode::Enter);
    assert!(question(&t.app).is_some() && !t.app.settings.offline);
    // an arrow and Enter need no letters
    pass(5_000);
    hit(&mut t.app, KeyCode::Left);
    hit(&mut t.app, KeyCode::Enter);
    assert!(t.app.settings.offline);
    done(&mut t.app);
}

#[test]
fn a_click_that_came_too_early_chooses_nothing() {
    with_lang(Lang::Ko, || {
        let mut t = asked("");
        let at = super::super::mouse::find(&mut t.app, "예(y)");
        pass(300);
        super::super::mouse::click_unseen(&mut t.app, at);
        assert_eq!(question(&t.app).expect("still open").1, 1);
        pass(1_000);
        super::super::mouse::click_unseen(&mut t.app, at);
        assert!(t.app.settings.offline);
        done(&mut t.app);
    });
}

/// It tells of its own failure, and that is enough.
#[test]
fn a_check_the_person_asked_for_brings_no_question() {
    let mut t = without_net("[update]\ncheck = false\n");
    for _ in 0..3 {
        next_check(&mut t);
        ask(&mut t.app);
        assert!(t.app.dialog.is_none() && t.app.status.is_some());
        t.app.status = None;
        done(&mut t.app);
        assert!(t.app.dialog.is_none());
    }
    // (it counted: the next one by itself asks)
    t.app.settings.update.check = true;
    next_check(&mut t);
    assert!(question(&t.app).is_some());
}

#[test]
fn an_answer_of_the_server_is_no_failure_of_the_network() {
    let mut t = without_net("");
    done(&mut t.app);
    for ended in [Ended::Code(Some(22)), Ended::TooLong] {
        *t.server.ended.lock().unwrap() = Some(ended);
        next_check(&mut t);
        *t.server.ended.lock().unwrap() = None;
        next_check(&mut t);
        assert!(question(&t.app).is_none(), "{ended:?}");
    }
    // a certificate says neither
    *t.server.ended.lock().unwrap() = Some(Ended::Code(Some(60)));
    next_check(&mut t);
    assert!(question(&t.app).is_none());
    *t.server.ended.lock().unwrap() = None;
    next_check(&mut t);
    assert!(question(&t.app).is_some());
}

/// Quitting kills the check: that is no failure.
#[test]
fn a_check_that_was_stopped_is_not_counted() {
    let hangs = Arc::new(Fake {
        hang: Some(Duration::from_secs(60)),
        ..Fake::default()
    });
    let mut t = setup_with(PLAIN, hangs, "", |_| {});
    t.app.tick();
    assert!(t.app.update_checking());
    t.app.stop_update_check();
    settle(&mut t.app);
    assert!(!t.dir.path().join("상태 'x'").join("net-fails").exists());
}

#[test]
fn one_of_the_hdir_that_run_asks() {
    let mut one = without_net("");
    let mut two = beside(&one);
    done(&mut one.app);
    done(&mut two.app);
    // the same moment for both: one failure
    assert!(question(&one.app).is_none() && question(&two.app).is_none());
    NOW.set(NOW.get() + 15 * 60);
    pass(15 * 60 * 1_000);
    done(&mut one.app);
    done(&mut two.app);
    assert!(question(&one.app).is_some() && question(&two.app).is_none());
}

#[test]
fn it_waits_until_nothing_is_in_its_way() {
    let mut t = without_net("");
    done(&mut t.app);
    press(&mut t.app, '\\');
    next_check(&mut t);
    assert!(question(&t.app).is_none(), "the leader menu is open");
    hit(&mut t.app, KeyCode::Esc);
    done(&mut t.app);
    assert!(question(&t.app).is_none(), "a key was just pressed");
    pass(2_000);
    done(&mut t.app);
    assert!(question(&t.app).is_some());
}

/// The file cannot be edited: the offline mode of this run, and what to do.
#[test]
fn a_config_that_cannot_be_written_is_told() {
    let mut t = asked("");
    let broken = "[ui\n";
    fs::write(t._cfg.path().join("config.toml"), broken).unwrap();
    pass(1_000);
    press(&mut t.app, 'y');
    done(&mut t.app);
    assert!(t.app.settings.offline);
    assert_eq!(config_text(&t), broken);
    assert!(
        status(&t.app).contains("offline_mode = true"),
        "{}",
        status(&t.app)
    );
    assert!(!t.app.fail_box.is_empty(), "with the reason");
    // no config folder at all
    let mut t = asked("");
    t.app.config_dir = None;
    pass(1_000);
    press(&mut t.app, 'y');
    done(&mut t.app);
    assert!(t.app.settings.offline);
    assert!(status(&t.app).contains("offline_mode = true"));
    // it holds for this run, whatever is read again
    t.app.reload_config();
    done(&mut t.app);
    assert!(t.app.settings.offline);
}

/// The program ends before anything on the screen could say so: before the
/// write, and with it done but not looked at.
#[test]
fn a_failed_write_is_known_to_the_end_of_the_program() {
    for held in [false, true] {
        let mut t = asked("");
        fs::write(t._cfg.path().join("config.toml"), "[ui\n").unwrap();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        if held {
            t.app.write_answer(move || {
                let _ = wait.recv();
            });
        }
        pass(1_000);
        press(&mut t.app, 'y');
        if held {
            assert!(!t.app.offline_mode_written());
            assert_eq!(t.app.offline_mode_unsaved(), None, "not known yet");
        }
        drop(go);
        assert!(t.app.flush_offline_mode(Duration::from_secs(30)));
        let why = t.app.offline_mode_unsaved().expect("the reason");
        assert!(why.contains("config.toml"), "{why}");
        assert_eq!(t.app.offline_mode_unsaved(), None, "said once");
    }
    // nothing to say of one that went well
    let mut t = asked("");
    pass(1_000);
    press(&mut t.app, 'y');
    assert!(t.app.flush_offline_mode(Duration::from_secs(30)));
    assert_eq!(t.app.offline_mode_unsaved(), None);
}

/// The settings are read again while the answer is still being written.
#[test]
fn a_reload_during_the_write_keeps_the_offline_mode() {
    let mut t = asked("");
    let (go, wait) = std::sync::mpsc::channel::<()>();
    t.app.write_answer(move || {
        let _ = wait.recv();
    });
    pass(1_000);
    press(&mut t.app, 'y');
    t.app.reload_config();
    let start = Instant::now();
    while t.app.task.is_some() {
        t.app.tick();
        assert!(start.elapsed() < Duration::from_secs(30), "not read");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!t.app.offline_mode_written());
    assert!(t.app.settings.offline, "the file did not have it yet");
    drop(go);
    done(&mut t.app);
    assert!(t.app.settings.offline);
    assert!(config_text(&t).contains("offline_mode = true"));
}

/// A folder that does not answer holds the one task for long.
#[test]
fn a_yes_is_written_whatever_else_runs() {
    let mut t = asked("");
    let hold = busy(&mut t.app);
    pass(1_000);
    press(&mut t.app, 'y');
    assert!(t.app.flush_offline_mode(Duration::from_secs(30)));
    assert_eq!(config_text(&t), "offline_mode = true\n");
    drop(hold);
    done(&mut t.app);
}

#[test]
fn a_never_is_written_before_the_program_ends() {
    let mut t = asked("");
    pass(1_000);
    press(&mut t.app, 'd');
    assert!(t.app.flush_offline_mode(Duration::from_secs(30)));
    let file = t.dir.path().join("상태 'x'").join("net-fails");
    assert!(fs::read_to_string(file).unwrap().contains("never"));
}

/// The question waits behind the leader menu, and the person looks for a new
/// version by hand.
#[test]
fn it_does_not_open_over_a_check_the_person_asked_for() {
    let mut t = without_net("");
    done(&mut t.app);
    press(&mut t.app, '\\');
    next_check(&mut t);
    // one that is under way
    hit(&mut t.app, KeyCode::Esc);
    t.app.update.as_mut().unwrap().asked = Some(0);
    pass(5_000);
    done(&mut t.app);
    assert!(question(&t.app).is_none());
    t.app.update.as_mut().unwrap().asked = None;
    // and after it told that it failed
    ask(&mut t.app);
    let told = status(&t.app);
    pass(5_000);
    done(&mut t.app);
    assert!(question(&t.app).is_none());
    assert_eq!(status(&t.app), told);
    // the next one of the timer asks again
    t.app.status = None;
    next_check(&mut t);
    assert!(question(&t.app).is_some());
}

/// Both want to, and look at the file one after the other.
#[test]
fn of_two_that_waited_one_asks() {
    let mut one = without_net("");
    let mut two = beside(&one);
    done(&mut one.app);
    done(&mut two.app);
    NOW.set(NOW.get() + 15 * 60);
    pass(15 * 60 * 1_000);
    for t in [&mut one, &mut two] {
        press(&mut t.app, '\\');
        done(&mut t.app);
        hit(&mut t.app, KeyCode::Esc);
        assert!(question(&t.app).is_none());
    }
    pass(5_000);
    done(&mut one.app);
    done(&mut two.app);
    assert!(question(&one.app).is_some() && question(&two.app).is_none());
}

#[test]
fn the_offline_mode_from_a_reload_takes_it_back() {
    let mut t = asked("");
    reload(&mut t, "offline_mode = true\n");
    assert!(t.app.dialog.is_none() && t.app.settings.offline);
}

/// `notify = "status"`: no window by itself.
#[test]
fn on_the_status_line_it_only_tells_how() {
    let mut t = without_net("[update]\nnotify = \"status\"\n");
    done(&mut t.app);
    assert_eq!(t.app.status, None);
    next_check(&mut t);
    assert!(t.app.dialog.is_none());
    assert!(
        status(&t.app).contains("offline_mode = true"),
        "{}",
        status(&t.app)
    );
    t.app.status = None;
    next_check(&mut t);
    assert_eq!(t.app.status, None, "once");
}

fn settings_read(t: &mut T) {
    let start = Instant::now();
    while (t.app.setting_win.as_ref()).is_some_and(|p| p.loading()) || t.app.config_reread {
        assert!(start.elapsed() < Duration::from_secs(30));
        t.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    done(&mut t.app);
}

/// In the settings window it does all that the answer does: what runs ends,
/// the counter knows it, and it holds at once.
#[test]
fn the_settings_window_turns_it_on_as_the_answer_does_and_off_again() {
    with_lang(Lang::Ko, || {
        let mut t = asked("# 내 설정\n");
        let asked_so_far = t.server.curls();
        t.app.panel_action(Action::Settings);
        hit(&mut t.app, KeyCode::Esc);
        assert!(question(&t.app).is_none());
        if t.app.setting_win.is_none() {
            t.app.panel_action(Action::Settings);
        }
        settings_read(&mut t);
        let offline = crate::setting_text::Key::top("offline_mode");
        t.app
            .pick_setting(offline, Some(toml::Value::Boolean(true)));
        assert!(t.app.settings.offline, "before it is written");
        settings_read(&mut t);
        assert_eq!(config_text(&t), "offline_mode = true\n\n# 내 설정\n");
        for _ in 0..3 {
            next_check(&mut t);
        }
        assert_eq!(t.server.curls(), asked_so_far, "nothing is asked");
        assert!(question(&t.app).is_none());
        // off: the timer goes on
        settings_read(&mut t);
        t.app.pick_setting(offline, None);
        settings_read(&mut t);
        assert_eq!(config_text(&t), "\n# 내 설정\n");
        assert!(!t.app.settings.offline);
        next_check(&mut t);
        assert!(t.server.curls() > asked_so_far);
    });
}

/// It is on for this run only, as it could not be saved: the file says off,
/// and off picked in the window counts.
#[test]
fn the_settings_window_ends_an_offline_mode_that_was_not_saved() {
    with_lang(Lang::Ko, || {
        let mut t = asked("");
        let file = t._cfg.path().join("config.toml");
        fs::write(&file, "[ui\n").unwrap();
        pass(1_000);
        press(&mut t.app, 'y');
        done(&mut t.app);
        fs::write(&file, "").unwrap();
        t.app.reload_config();
        done(&mut t.app);
        assert!(t.app.settings.offline, "a reload does not end it");
        t.app.panel_action(Action::Settings);
        settings_read(&mut t);
        let offline = crate::setting_text::Key::top("offline_mode");
        t.app
            .pick_setting(offline, Some(toml::Value::Boolean(false)));
        settings_read(&mut t);
        assert!(!t.app.settings.offline);
        assert_eq!(config_text(&t), "");
    });
}

/// On is not saved yet, and the window does not show it: nothing else can be
/// picked before that, and Space held adds no threads.
#[test]
fn the_settings_window_waits_until_the_offline_mode_is_saved() {
    with_lang(Lang::Ko, || {
        let mut t = without_net("");
        done(&mut t.app);
        t.app.panel_action(Action::Settings);
        settings_read(&mut t);
        let (go, held) = std::sync::mpsc::channel::<()>();
        t.app.write_answer(move || {
            let _ = held.recv();
        });
        let offline = crate::setting_text::Key::top("offline_mode");
        t.app
            .pick_setting(offline, Some(toml::Value::Boolean(true)));
        for off in [None, Some(toml::Value::Boolean(false))] {
            t.app.tick();
            t.app.pick_setting(offline, off);
            assert!(t.app.settings.offline);
            assert!(
                status(&t.app).contains("읽거나 쓰는 중"),
                "{}",
                status(&t.app)
            );
        }
        go.send(()).unwrap();
        done(&mut t.app);
        settings_read(&mut t);
        assert_eq!(config_text(&t), "offline_mode = true\n");
        t.app.pick_setting(offline, None);
        settings_read(&mut t);
        assert!(!t.app.settings.offline);
        assert_eq!(config_text(&t), "");
    });
}
