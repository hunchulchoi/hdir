//! HDIR-506: a new version unpacked into the Downloads folder. The server is
//! a fake, and the Downloads folder a temporary one.

use super::*;
use crate::portable::tests::{PLAIN as FILES, serve, tree, url_of, zip_of};
use crate::update::tests::Served;

const EXE: &str = "/opt/old hdir/hdir.exe";
const GUI: &str = "/opt/old hdir/hdir-gui.exe";
const FOLDER: &str = "hdir-0.1.3-x86_64-pc-windows-msvc";

fn change(downloads: PathBuf) -> impl FnOnce(&mut crate::update::Env) {
    move |e| {
        (e.windows, e.linux) = (true, false);
        let found = move || downloads.is_dir().then(|| downloads.clone());
        e.downloads = Some(Arc::new(found));
    }
}

/// An hdir from a zip, where 0.1.3 is on the release. Its Downloads folder is
/// in a folder of its own.
struct Zipped {
    t: T,
    dir: TempDir,
}

impl Zipped {
    fn downloads(&self) -> PathBuf {
        self.dir.path().join("받은 it's Downloads")
    }
    fn folder(&self) -> PathBuf {
        self.downloads().join(FOLDER)
    }
    /// Tick until the download has ended.
    fn wait(&mut self) {
        let start = Instant::now();
        while self.t.app.new_copy.is_some() {
            assert!(start.elapsed() < Duration::from_secs(30), "no end");
            self.t.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    /// `\ U`, yes, and the wait.
    fn get(&mut self) {
        settle(&mut self.t.app);
        ask(&mut self.t.app);
        screen(&mut self.t.app, 100, 30);
        press(&mut self.t.app, 'y');
        assert!(self.t.app.new_copy.is_some(), "{}", status(&self.t.app));
        self.wait();
    }

    /// The new version is there, but files are marked.
    fn get_and_stay(&mut self) {
        self.t.app.panels[0].selected.insert("a".into());
        self.get();
        assert!(self.t.app.running);
        self.t.app.panels[0].selected.clear();
    }

    fn next(&self) -> Option<PathBuf> {
        self.t.app.new_program().map(|(path, _)| path)
    }
}

fn zipped_with(exe: &str, config: &str) -> Zipped {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("받은 it's Downloads");
    fs::create_dir(&downloads).unwrap();
    let server = Fake::answering("0.1.3");
    serve(&server, "0.1.3", zip_of(&FILES));
    let mut t = setup_with(exe, server, config, change(downloads));
    // the guard of a window that comes by itself goes by this clock
    t.app.mono = mono;
    t.app.mono_epoch = mono();
    Zipped { t, dir }
}

fn zipped(exe: &str) -> Zipped {
    zipped_with(exe, "")
}

/// A press once the window has been there for a while.
fn answer(z: &mut Zipped, c: char) {
    screen(&mut z.t.app, 100, 30);
    pass(5_000);
    press(&mut z.t.app, c);
}

#[test]
fn the_question_names_the_folder_and_cancel_is_chosen() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        settle(&mut z.t.app);
        ask(&mut z.t.app);
        let Some((
            Dialog::Choice {
                message, selected, ..
            },
            PendingAction::Update(_),
        )) = &z.t.app.dialog
        else {
            panic!("no question");
        };
        let text = message.join("\n");
        let folder = z.folder().display().to_string();
        assert!(text.contains("0.1.3") && text.contains(&folder), "{text}");
        assert!(!text.contains("http"), "{text}");
        assert_eq!(*selected, 1);
        // an Enter is no yes
        screen(&mut z.t.app, 100, 30);
        z.t.app.handle_key(key(KeyCode::Enter, KeyEventKind::Press));
        assert!(z.t.app.dialog.is_none() && z.t.app.new_copy.is_none());
        assert!(tree(&z.downloads()).is_empty());
    });
}

#[test]
fn the_notices_name_the_action_and_not_the_address() {
    with_lang(Lang::Ko, || {
        let mut z = zipped_with(EXE, "[update]\nnotify = \"status\"\n");
        settle(&mut z.t.app);
        let line = status(&z.t.app);
        assert!(
            line.contains("0.1.3") && line.contains("업데이트"),
            "{line}"
        );
        assert!(!line.contains("http"), "{line}");

        let mut z = zipped(EXE);
        z.t.app.update.as_mut().unwrap().idle_wait = Duration::from_secs(2);
        pass(2_000);
        settle(&mut z.t.app);
        let (lines, options, selected) = told(&z.t.app).unwrap();
        let folder = z.folder().display().to_string();
        assert!(lines.contains(&folder), "{lines:?}");
        assert!(!lines.iter().any(|l| l == crate::update::RELEASES_URL));
        assert_eq!((options.len(), selected), (3, 1), "later is chosen");
        answer(&mut z, 'u');
        assert!(z.t.app.new_copy.is_some());
        z.wait();
        assert!(z.folder().join("hdir.exe").is_file());
    });
}

#[test]
fn yes_unpacks_it_and_goes_on_with_it_at_once() {
    for (exe, program) in [(EXE, "hdir.exe"), (GUI, "hdir-gui.exe")] {
        let mut z = zipped(exe);
        assert!(z.t.app.settings.confirm_quit);
        z.get();
        assert!(z.t.app.restart_wanted() && z.t.app.dialog.is_none());
        let wanted = crate::restart::wanted(&z.t.app, None).unwrap();
        assert_eq!(wanted.program, Some(z.folder().join(program)));
        assert_eq!(wanted.from, Some(crate::update::Version(0, 1, 1)));
    }
}

#[test]
fn what_would_be_lost_keeps_it_and_the_folder_is_named() {
    with_lang(Lang::Ko, || {
        let mut z = zipped_with(EXE, "confirm_quit = false\n");
        z.get_and_stay();
        let line = status(&z.t.app);
        for want in [
            "\\ W",
            "표시해 둔 파일이 있어",
            &z.folder().display().to_string(),
        ] {
            assert!(line.contains(want), "{want}: {line}");
        }
        let mark = z.t.app.update_mark().unwrap();
        assert!(mark.contains("재시작하면 0.1.3"), "{mark}");
        // not later by itself, and never with another download
        for _ in 0..3 {
            z.t.app.tick();
        }
        assert!(z.t.app.running);
        let asked = z.t.server.curls();
        ask(&mut z.t.app);
        assert!(z.t.app.restart_wanted());
        assert_eq!(z.t.server.curls(), asked);
    });
}

/// Moved or deleted since: hdir must not end with nothing after it.
#[test]
fn a_restart_does_not_end_hdir_when_the_new_version_is_gone() {
    with_lang(Lang::Ko, || {
        for confirm in [false, true] {
            let mut z = zipped_with(EXE, &format!("confirm_quit = {confirm}\n"));
            z.get_and_stay();
            let gone = |z: &Zipped| fs::rename(z.folder(), z.downloads().join("옮김")).unwrap();
            if !confirm {
                gone(&z);
            }
            pass(5_000);
            z.t.app.panel_action(Action::Restart);
            if confirm {
                // between "restart hdir?" and yes
                assert!(z.t.app.dialog.is_some());
                gone(&z);
                answer(&mut z, 'y');
            }
            assert!(z.t.app.running && !z.t.app.restart_wanted(), "{confirm}");
            let line = status(&z.t.app);
            assert!(line.contains("다시 시작하지 않음"), "{confirm}: {line}");
            assert!(z.t.app.dialog.is_none(), "{confirm}");
            // the new version is to be had again, and this hdir can restart
            let mark = z.t.app.update_mark().unwrap();
            assert!(mark.starts_with('↑'), "{confirm}: {mark}");
            assert_eq!(z.next(), None);
            z.t.app.quit_for_restart();
            assert!(z.t.app.restart_wanted(), "{confirm}");
        }
    });
}

#[test]
fn a_download_shows_how_far_it_is_and_esc_cancels_it() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        let bytes = Served::Stalls(vec![b'P'; 3_400_000]);
        (z.t.server.files.lock().unwrap()).insert(url_of("0.1.3"), bytes);
        settle(&mut z.t.app);
        ask(&mut z.t.app);
        screen(&mut z.t.app, 100, 30);
        press(&mut z.t.app, 'y');
        let start = Instant::now();
        while !status(&z.t.app).contains("3 MB") {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{}",
                status(&z.t.app)
            );
            z.t.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        // it is a job: in the list, and in the way of an update or a quit
        assert!(z.t.app.jobs_run());
        let kinds: Vec<_> = z.t.app.beside().iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [tasks::Kind::Update]);
        // another message is not written over
        z.t.app.status = Some("다른 말".into());
        z.t.app.tick();
        assert_eq!(status(&z.t.app), "다른 말");
        z.t.app.handle_key(key(KeyCode::Esc, KeyEventKind::Press));
        assert!(status(&z.t.app).contains("취소 중"), "{}", status(&z.t.app));
        z.wait();
        assert!(status(&z.t.app).contains("취소함"), "{}", status(&z.t.app));
        assert!(tree(&z.downloads()).is_empty());
        assert!(z.t.app.fail_box.is_empty(), "a cancel is no failure");
        assert!(z.t.app.update_mark().unwrap().starts_with('↑'));
    });
}

#[test]
fn a_failure_is_told_in_the_box_and_changes_nothing() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        z.t.server.files.lock().unwrap().clear();
        z.get();
        assert!(!z.t.app.fail_box.is_empty());
        assert!(status(&z.t.app).contains("릴리스"), "{}", status(&z.t.app));
        assert!(z.t.app.running && z.next().is_none());
        assert!(z.t.app.update_mark().unwrap().starts_with('↑'));
    });
}

#[test]
fn offline_mode_starts_no_download_and_ends_one() {
    let mut z = zipped(EXE);
    let bytes = Served::Stalls(vec![b'P'; 3_000]);
    (z.t.server.files.lock().unwrap()).insert(url_of("0.1.3"), bytes);
    settle(&mut z.t.app);
    ask(&mut z.t.app);
    screen(&mut z.t.app, 100, 30);
    press(&mut z.t.app, 'y');
    assert!(z.t.app.new_copy.is_some());
    reload(&mut z.t, "offline_mode = true\n");
    z.wait();
    assert!(tree(&z.downloads()).is_empty());
    // nor does it begin one
    let asked = z.t.server.curls();
    ask(&mut z.t.app);
    assert!(z.t.app.dialog.is_none());
    let copy = crate::portable::NewCopy {
        version: crate::update::Version(0, 1, 3),
        downloads: z.downloads(),
        record: None,
    };
    z.t.app.start_new_copy(copy);
    assert!(z.t.app.new_copy.is_none());
    assert_eq!(z.t.server.curls(), asked);
}

#[test]
fn a_download_is_refused_while_a_job_runs() {
    let mut z = zipped(EXE);
    settle(&mut z.t.app);
    ask(&mut z.t.app);
    screen(&mut z.t.app, 100, 30);
    let _hold = busy(&mut z.t.app);
    press(&mut z.t.app, 'y');
    assert!(z.t.app.new_copy.is_none());
    assert!(tree(&z.downloads()).is_empty());
}

#[test]
fn without_a_downloads_folder_the_page_is_given() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        fs::remove_dir(z.downloads()).unwrap();
        settle(&mut z.t.app);
        ask(&mut z.t.app);
        let text = dialog_text(&z.t.app);
        assert!(text.contains("다운로드 폴더를 찾을 수 없음"), "{text}");
        assert!(text.contains(crate::update::RELEASES_URL), "{text}");
    });
}

/// hdir is used while the download goes on.
#[test]
fn a_window_open_at_the_end_keeps_hdir() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        settle(&mut z.t.app);
        ask(&mut z.t.app);
        screen(&mut z.t.app, 100, 30);
        press(&mut z.t.app, 'y');
        let open = Dialog::confirm("다른 창", Vec::new());
        z.t.app.dialog = Some((open, PendingAction::Notice));
        z.wait();
        assert!(matches!(z.t.app.dialog, Some((_, PendingAction::Notice))));
        let line = status(&z.t.app);
        assert!(line.contains("열린 창이 있어"), "{line}");
        z.t.app.dialog = None;
        z.t.app.tick();
        assert!(z.t.app.running);
    });
}

#[test]
fn a_folder_that_is_known_is_gone_on_with_without_a_download() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        z.get();
        // the next start of the old hdir, with the same cache folder
        let state = z.t.dir.path().join("상태 'x'").join("update-check");
        let server = Fake::answering("0.1.3");
        *server.version.lock().unwrap() = Some("hdir 0.1.3".into());
        let downloads = z.downloads();
        let next = setup_with(EXE, server, "", |e| {
            change(downloads)(e);
            e.state = Some(state);
        });
        // (the cache folder goes with the first one)
        let _first = std::mem::replace(&mut z.t, next);
        (z.t.app.mono, z.t.app.mono_epoch) = (mono, mono());
        z.get();
        assert_eq!(z.next(), Some(z.folder().join("hdir.exe")));
        let url = url_of("0.1.3");
        let calls = z.t.server.calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .flatten()
                .any(|a| a.to_string_lossy().starts_with(&url))
        );
    });
}

/// Esc after the last moment to stop: the version is there, but hdir does not
/// go on as it.
#[test]
fn a_cancel_that_comes_too_late_restarts_nothing() {
    with_lang(Lang::Ko, || {
        let mut z = zipped(EXE);
        settle(&mut z.t.app);
        ask(&mut z.t.app);
        screen(&mut z.t.app, 100, 30);
        press(&mut z.t.app, 'y');
        let state = z.t.app.update.as_ref().unwrap().env.state.clone().unwrap();
        let record = crate::portable::record_beside(&state);
        let start = Instant::now();
        while !record.exists() {
            assert!(start.elapsed() < Duration::from_secs(60), "no record");
            std::thread::sleep(Duration::from_millis(2));
        }
        let reins = &z.t.app.new_copy.as_ref().unwrap().reins;
        reins.cancel.store(true, Ordering::Relaxed);
        z.wait();
        assert!(z.t.app.running);
        let line = status(&z.t.app);
        assert!(
            line.contains("0.1.3 설치함") && line.contains("취소를 눌러"),
            "{line}"
        );
        assert!(z.next().is_some(), "a restart by hand is one of the new");
    });
}

#[test]
fn a_quit_cancels_the_download_and_waits_for_its_folder_to_go() {
    let mut z = zipped(EXE);
    let bytes = Served::Stalls(vec![b'P'; 3_000]);
    (z.t.server.files.lock().unwrap()).insert(url_of("0.1.3"), bytes);
    settle(&mut z.t.app);
    ask(&mut z.t.app);
    screen(&mut z.t.app, 100, 30);
    press(&mut z.t.app, 'y');
    let start = Instant::now();
    while tree(&z.downloads()).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(2));
    }
    z.t.app.terminate();
    let mut err = Vec::new();
    assert!(z.t.app.quit_jobs(Duration::from_secs(30), &mut err));
    assert!(tree(&z.downloads()).is_empty());
    assert_eq!(String::from_utf8(err).unwrap(), "");
}

/// One panel, and a window too low for the text: the folder is not agreed to
/// unseen, and nothing breaks.
#[test]
fn a_small_screen_takes_no_yes_that_was_not_shown_whole() {
    let mut z = zipped(EXE);
    settle(&mut z.t.app);
    ask(&mut z.t.app);
    screen(&mut z.t.app, 40, 7);
    press(&mut z.t.app, 'y');
    assert!(z.t.app.new_copy.is_none() && z.t.app.dialog.is_some());
    screen(&mut z.t.app, 60, 40);
    press(&mut z.t.app, 'y');
    assert!(z.t.app.new_copy.is_some());
    z.wait();
    assert!(z.t.app.restart_wanted());
}
