//! HDIR-508: hdir goes on as the version that was just installed.

use super::*;
use crate::app::Leaving;
use crate::restart;
use crate::update::Version;

/// 0.1.1 of Homebrew in a temporary prefix, and yes said to the update.
fn updating(config: &str) -> (TempDir, T) {
    let prefix = tempfile::tempdir().unwrap();
    let exe = prefix.path().join("Cellar/hdir/0.1.1/bin/hdir");
    let new = program_of(&prefix);
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::write(&new, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let server = Fake::answering(&formula("0.1.3"));
    let mut t = setup_with(exe.to_str().unwrap(), server, config, |_| {});
    *t.server.version.lock().unwrap() = Some("hdir 0.1.3\n".into());
    settle(&mut t.app);
    ask(&mut t.app);
    press(&mut t.app, 'y');
    (prefix, t)
}

fn program_of(prefix: &TempDir) -> PathBuf {
    prefix.path().join("bin").join("hdir")
}

fn keys(log: &[String]) -> usize {
    log.iter().filter(|l| *l == "key").count()
}

/// It stayed: the key to restart with, and the mark once that is gone.
fn left_to_the_person(app: &mut App, why: &str) {
    assert!(app.running && !app.restart_wanted());
    let said = status(app);
    let want = format!("0.1.3 설치함 · 다시 시작 (\\ W) · {why} 바로 바꾸지 않음");
    assert_eq!(said, want);
    app.status = None;
    for mode in [Mode::Classic, Mode::Dev] {
        app.mode = mode;
        let shot = screen(app, 80, 24);
        assert!(shot.contains("재시작하면 0.1.3"), "{shot}");
    }
}

/// `confirm_quit` is on, as by default: nothing is asked, no key is waited
/// for, and the new process gets the program, the place and the old version.
#[test]
fn an_installed_version_is_restarted_with_nothing_asked() {
    let (prefix, mut t) = updating("");
    assert!(t.app.settings.confirm_quit);
    let log = run_update(&mut t);
    assert_eq!((log.len(), keys(&log)), (3, 0), "{log:?}");
    assert!(t.app.restart_wanted() && t.app.dialog.is_none());
    let wanted = restart::wanted(&t.app, None).unwrap();
    assert_eq!(wanted.program, Some(program_of(&prefix)));
    assert_eq!(wanted.from, Some(Version(0, 1, 1)));
    assert!(wanted.place.is_some());
}

/// Any other restart knows no new program.
#[test]
fn a_restart_without_an_update_hands_on_no_version() {
    let mut t = setup(BREW, &formula("0.1.3"));
    settle(&mut t.app);
    t.app.quit(Leaving::Restart);
    let wanted = restart::wanted(&t.app, None).unwrap();
    assert_eq!((wanted.program, wanted.from), (None, None));
}

#[test]
fn what_would_be_lost_keeps_it_and_the_output_is_read_first() {
    with_lang(Lang::Ko, || {
        for (case, why) in [
            ("marked", "표시해 둔 파일이 있어"),
            ("archive", "압축 파일이 열려 있어"),
            ("trash", "휴지통이 열려 있어"),
            ("list", "찾은 목록이 열려 있어"),
            ("vain", "지난 업데이트 뒤에도 버전이 그대로여서"),
        ] {
            let (_p, mut t) = updating("");
            match case {
                "marked" => {
                    t.app.panels[1].selected.insert("a b.txt".into());
                }
                "archive" => {
                    let file = t.dir.path().join("a.zip");
                    let zip =
                        crate::archive_io::ArchiveSession::new(file, crate::archive::Kind::Zip);
                    t.app.panels[1].location = Location::Archive(Arc::new(zip));
                }
                "list" => {
                    let root = t.dir.path().to_path_buf();
                    let list = crate::feed::ListSession::new(root, "a".into(), false, None);
                    t.app.panels[0].location = Location::List(Arc::new(list));
                }
                "trash" => t.app.trash_views[1] = Some(TrashView::new(PathBuf::new())),
                // an update that brought up the version it left
                _ => t.app.came_from(Version::parse(crate::VERSION).unwrap()),
            }
            let log = run_update(&mut t);
            assert_eq!(keys(&log), 1, "{case}: {log:?}");
            left_to_the_person(&mut t.app, why);
        }
    });
}

/// In the window of `hdir-gui` hdir goes on beside the commands.
#[test]
fn what_began_meanwhile_keeps_it_for_good() {
    with_lang(Lang::Ko, || {
        for case in ["job", "window", "leaving"] {
            let (_p, mut t) = updating("");
            let mut work = t.app.update_work().unwrap();
            work.run(&t.app.hands());
            let hold = (case == "job").then(|| busy(&mut t.app));
            if case == "window" {
                let open = Dialog::confirm("다른 창", Vec::new());
                t.app.dialog = Some((open, PendingAction::Notice));
            }
            if case == "leaving" {
                t.app.quit(Leaving::Cd);
            }
            work.after(&mut t.app, Ok(()));
            assert!(!t.app.restart_wanted(), "{case}");
            let why = match case {
                "job" => "작업이 돌고 있어",
                _ => "열린 창이 있어",
            };
            assert!(status(&t.app).contains(why), "{case}: {}", status(&t.app));
            if case == "leaving" {
                assert!(!t.app.running);
                continue;
            }
            // the way is free again, but it is no longer the moment
            drop(hold);
            t.app.dialog = None;
            let start = Instant::now();
            while t.app.quit_cuts_short() {
                assert!(start.elapsed() < Duration::from_secs(30));
                t.app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            for _ in 0..3 {
                t.app.tick();
            }
            assert!(t.app.running, "{case}");
        }
    });
}

#[test]
fn update_then_means_the_restart() {
    with_lang(Lang::Ko, || {
        let (_p, mut t) = updating("");
        t.app.panels[1].selected.insert("a".into());
        run_update(&mut t);
        left_to_the_person(&mut t.app, "표시해 둔 파일이 있어");
        // something is still in the way: the question of any restart
        ask(&mut t.app);
        assert!(t.app.running);
        assert!(matches!(
            t.app.dialog,
            Some((
                _,
                PendingAction::Quit {
                    cd: Leaving::Restart,
                    ..
                }
            ))
        ));
        t.app.handle_key(key(KeyCode::Esc, KeyEventKind::Press));
        t.app.panels[1].selected.clear();
        ask(&mut t.app);
        assert!(t.app.restart_wanted());
        assert!(restart::wanted(&t.app, None).unwrap().program.is_some());
    });
}

/// It answered, but cannot be started from here.
#[test]
fn a_program_that_is_gone_is_not_restarted_into() {
    let (prefix, mut t) = updating("");
    fs::remove_file(program_of(&prefix)).unwrap();
    let log = run_update(&mut t);
    assert_eq!(keys(&log), 1);
    assert!(t.app.running && t.app.update_mark().unwrap().contains("0.1.3"));
}

#[test]
fn an_update_that_brought_nothing_new_restarts_nothing() {
    let (_p, mut t) = updating("");
    *t.server.version.lock().unwrap() = Some("hdir 0.1.1\n".into());
    assert_eq!(keys(&run_update(&mut t)), 1);
    assert!(t.app.running);
    assert!(t.app.update_mark().unwrap().starts_with('↑'));
}

#[test]
fn the_new_version_says_once_that_it_is_there() {
    with_lang(Lang::Ko, || {
        let mut t = setup(PLAIN, "0.1.1");
        t.app.came_from(Version(0, 0, 1));
        t.app.status = Some("다른 말".into());
        settle(&mut t.app);
        assert_eq!(status(&t.app), "다른 말");
        t.app.status = None;
        // a folder that does not answer is said first
        t.app.restore.pending = Some(crate::restore::Pending::start(
            &[None, None],
            Arc::clone(&t.app.place_check),
            Instant::now(),
            Duration::ZERO,
        ));
        assert!(!t.app.tell_arrival());
        t.app.restore.pending = None;
        t.app.tick();
        let want = format!("{}로 업데이트함", crate::VERSION);
        assert_eq!(status(&t.app), want);
        t.app.status = None;
        t.app.tick();
        assert_eq!(t.app.status, None);
        // the same version again is no update
        t.app.came_from(Version::parse(crate::VERSION).unwrap());
        t.app.tick();
        assert_eq!(t.app.status, None);
    });
}
