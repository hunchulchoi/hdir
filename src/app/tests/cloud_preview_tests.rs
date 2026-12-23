//! A cloud file that is not downloaded is not read unless the user asks:
//! tempfiles marked through `App::away`, never a real cloud folder.

use super::*;
use std::time::{Duration, Instant};

const NAME: &str = "클라우드 it's.txt";

/// A fixture with `NAME` in it, under the cursor, marked while `gone` is true.
fn marked() -> (TempDir, App, Arc<std::sync::atomic::AtomicBool>) {
    let (t, mut app) = fixture();
    fs::write(t.path().join(NAME), "secret").unwrap();
    app.panels[0].reload();
    settle(&mut app);
    app.preview_debounce = Duration::ZERO;
    app.preview.ahead_delay = Duration::from_secs(3600);
    let gone = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let g = Arc::clone(&gone);
    app.away =
        Arc::new(move |p: &Path| g.load(std::sync::atomic::Ordering::SeqCst) && p.ends_with(NAME));
    cursor_to(&mut app, NAME);
    (t, app, gone)
}

fn settle_preview(app: &mut App) {
    let start = Instant::now();
    loop {
        app.tick();
        if !app.preview_pending() {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "preview timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
}

type Log = Arc<Mutex<Vec<String>>>;

/// A preview runner that notes what it was asked to read.
fn counting_runner(app: &mut App) -> Log {
    let log = Log::default();
    let l = Arc::clone(&log);
    app.preview_runner = Arc::new(move |p: &Path| {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        l.lock().unwrap().push(name);
        Preview::Text {
            lines: vec!["read".into()],
            truncated: false,
        }
    });
    log
}

fn note() -> Preview {
    Preview::Info(crate::cloud::not_downloaded_note(false))
}

#[test]
fn quick_view_shows_the_note_and_never_opens_the_file() {
    let (_t, mut app, _) = marked();
    let log = counting_runner(&mut app);
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    assert!(log.lock().unwrap().is_empty(), "{:?}", log.lock().unwrap());
    let rows = draw_app(&mut app, 120, 24).join("\n");
    // wide characters take two cells: compare without the blanks
    let seen: String = rows.split_whitespace().collect();
    let want: String = crate::cloud::not_downloaded_note(false)
        .split_whitespace()
        .collect();
    assert!(seen.contains(&want), "{rows}");
}

#[test]
fn the_dev_preview_of_a_folder_that_is_not_downloaded_is_not_listed() {
    let (_t, mut app, _) = marked();
    let log = counting_runner(&mut app);
    app.away = Arc::new(|p: &Path| p.ends_with("adir"));
    app.set_mode(Mode::Dev);
    cursor_to(&mut app, "adir");
    settle_preview(&mut app);
    assert_eq!(
        app.preview_shown(),
        Some(&Preview::Info(crate::cloud::not_downloaded_note(true)))
    );
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn the_read_ahead_leaves_a_marked_neighbour_alone() {
    let (t, mut app, _) = marked();
    let log = counting_runner(&mut app);
    fs::write(t.path().join("z.txt"), "z").unwrap();
    app.panels[0].reload();
    settle(&mut app);
    app.preview.ahead_delay = Duration::ZERO;
    let asked = Log::default();
    let (a, away) = (Arc::clone(&asked), Arc::clone(&app.away));
    app.away = Arc::new(move |p: &Path| {
        a.lock()
            .unwrap()
            .push(p.file_name().unwrap().to_string_lossy().into_owned());
        away(p)
    });
    app.set_mode(Mode::Dev);
    cursor_to(&mut app, "z.txt");
    let row = app.panels[0].cursor;
    // the marked file is a neighbour of the cursor
    assert!(
        [row - 1, row + 1]
            .iter()
            .any(|&i| app.panels[0].entries.get(i).is_some_and(|e| e.name == NAME)),
    );
    // until the read ahead has come to it and reported back
    let start = Instant::now();
    loop {
        app.tick();
        if asked.lock().unwrap().iter().any(|n| n == NAME)
            && !app.preview.preloader.busy(Instant::now())
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "not read ahead");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(app.preview.preloader.started() >= 1);
    assert!(!log.lock().unwrap().iter().any(|n| n == NAME));
}

#[test]
fn the_note_is_not_kept_once_the_file_is_downloaded() {
    let (_t, mut app, gone) = marked();
    let log = counting_runner(&mut app);
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    // downloaded: size and time are what they were
    gone.store(false, std::sync::atomic::Ordering::SeqCst);
    cursor_to(&mut app, "f.txt");
    settle_preview(&mut app);
    cursor_to(&mut app, NAME);
    settle_preview(&mut app);
    assert!(log.lock().unwrap().iter().any(|n| n == NAME));
}

#[test]
fn a_quiet_reload_reads_again_what_was_downloaded_outside() {
    let (_t, mut app, gone) = marked();
    counting_runner(&mut app);
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    // another program downloads it: name, size and time are what they were
    gone.store(false, std::sync::atomic::Ordering::SeqCst);
    app.reload_panel_quiet(0);
    let start = Instant::now();
    while !matches!(app.preview_shown(), Some(Preview::Text { .. })) {
        assert!(start.elapsed() < Duration::from_secs(30), "not read again");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn f3_reads_the_file_and_the_preview_is_read_again_after_it() {
    let (_t, mut app, gone) = marked();
    let log = counting_runner(&mut app);
    let viewed = Log::default();
    let v = Arc::clone(&viewed);
    let g = Arc::clone(&gone);
    app.viewer_loader = Arc::new(move |p: &Path| {
        v.lock()
            .unwrap()
            .push(p.file_name().unwrap().to_string_lossy().into_owned());
        // reading it downloads it
        g.store(false, std::sync::atomic::Ordering::SeqCst);
        Preview::Empty
    });
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    assert!(log.lock().unwrap().is_empty());
    press(&mut app, KeyCode::F(3));
    let start = Instant::now();
    while viewed.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30), "F3 did not read");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(*viewed.lock().unwrap(), [NAME]);
    app.tick();
    press(&mut app, KeyCode::Esc);
    assert!(app.viewer.is_none());
    // the note stays until the new read lands
    let start = Instant::now();
    while !matches!(app.preview_shown(), Some(Preview::Text { .. })) {
        assert!(start.elapsed() < Duration::from_secs(30), "not read again");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(unix)]
#[test]
fn a_preview_hook_is_not_run_on_a_marked_file() {
    use crate::preview_hook::{HookRule, PreviewHooks};
    let (_t, mut app, gone) = marked();
    let log = counting_runner(&mut app);
    let out = tempfile::tempdir().unwrap();
    let ran = out.path().join("ran");
    let rule = HookRule {
        ext: Some(vec!["txt".into()]),
        glob: None,
        cmd: Some(format!("touch '{}' {{file}}.nothing", ran.display())),
        timeout_ms: Some(3000),
    };
    let (hooks, w) = PreviewHooks::from_rules(vec![rule]);
    assert!(w.is_empty(), "{w:?}");
    app.settings.preview = Arc::new(hooks);
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    assert!(!ran.exists(), "the hook ran");
    assert!(log.lock().unwrap().is_empty());
    assert!(gone.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn an_entry_of_an_archive_that_is_not_downloaded_is_not_extracted() {
    let (t, mut app) = fixture();
    let mut w = zip::ZipWriter::new(fs::File::create(t.path().join("c.zip")).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    w.start_file("in.txt", o).unwrap();
    std::io::Write::write_all(&mut w, b"inside").unwrap();
    w.finish().unwrap();
    app.panels[0].reload();
    settle(&mut app);
    app.preview_debounce = Duration::ZERO;
    cursor_to(&mut app, "c.zip");
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    cursor_to(&mut app, "in.txt");
    let log = counting_runner(&mut app);
    // entered by the user, evicted afterwards
    app.away = Arc::new(|p: &Path| p.ends_with("c.zip"));
    press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    assert!(log.lock().unwrap().is_empty());
}

/// Asked for on the cursor file: it downloads (no check is made).
#[test]
fn a_checksum_reads_a_marked_file() {
    let (_t, mut app, _) = marked();
    app.panel_action(Action::Checksum);
    let start = Instant::now();
    while app.checksum.is_some() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "checksum timeout"
        );
        app.tick_checksum();
        std::thread::sleep(Duration::from_millis(2));
    }
    match &app.dialog {
        Some((_, PendingAction::Checksum { sha256, .. })) => assert_eq!(sha256.len(), 64),
        other => panic!("{other:?}"),
    }
}

/// Downloaded when asked, gone by the time it is opened.
#[test]
fn a_note_from_the_read_itself_is_shown_and_not_kept() {
    let (_t, mut app, gone) = marked();
    gone.store(false, std::sync::atomic::Ordering::SeqCst);
    let reads = Log::default();
    let r = Arc::clone(&reads);
    app.preview_runner = Arc::new(move |p: &Path| {
        r.lock()
            .unwrap()
            .push(p.file_name().unwrap().to_string_lossy().into_owned());
        crate::preview::preview_unbidden(p, &|_| p.ends_with(NAME))
    });
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    cursor_to(&mut app, "f.txt");
    settle_preview(&mut app);
    cursor_to(&mut app, NAME);
    settle_preview(&mut app);
    let count = reads.lock().unwrap().iter().filter(|n| *n == NAME).count();
    assert_eq!(count, 2, "read again, not from the cache");
}

/// The decision itself, with the mark read from a given place: a link to a
/// marked file shows the note too.
#[cfg(unix)]
#[test]
fn a_link_to_a_marked_file_shows_the_note() {
    let (t, mut app, _) = marked();
    let log = counting_runner(&mut app);
    std::os::unix::fs::symlink(t.path().join(NAME), t.path().join("link.txt")).unwrap();
    app.panels[0].reload();
    settle(&mut app);
    app.away = Arc::new(|p: &Path| {
        let attrs = crate::cloud::Attrs {
            // the marked file is the six bytes "secret"
            own: &|md| if md.len() == 6 { 0x4000_0000 } else { 0 },
            listed: &|_| None,
        };
        crate::cloud::path_marked(crate::cloud::Os::Mac, p, &attrs)
    });
    cursor_to(&mut app, "link.txt");
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    assert_eq!(app.preview_shown(), Some(&note()));
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn a_quiet_reload_leaves_another_note_alone() {
    let (_t, mut app, gone) = marked();
    gone.store(false, std::sync::atomic::Ordering::SeqCst);
    app.preview_runner = Arc::new(|_: &Path| Preview::Info("something else".into()));
    app.set_mode(Mode::Dev);
    settle_preview(&mut app);
    let asked = app.preview.latest_id;
    app.reload_panel_quiet(0);
    settle(&mut app);
    assert_eq!(app.preview.latest_id, asked, "nothing to read again");
}

/// It went to the cloud after its path was asked about: what the opened file
/// says comes before the command.
#[cfg(unix)]
#[test]
fn a_preview_hook_is_not_run_when_the_opened_file_is_marked() {
    use crate::preview_hook::{HookRule, PreviewHooks};
    let t = tempfile::tempdir().unwrap();
    let file = t.path().join(NAME);
    fs::write(&file, "secret").unwrap();
    let ran = t.path().join("ran");
    let rule = HookRule {
        ext: Some(vec!["txt".into()]),
        glob: None,
        cmd: Some(format!("touch {}", ran.display())),
        timeout_ms: Some(30_000),
    };
    let (hooks, _) = PreviewHooks::from_rules(vec![rule]);
    let away: crate::cloud::AwayPath = Arc::new(|_| false);
    let runner: PreviewRunner = Arc::new(|_| Preview::Empty);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for gone in [true, false] {
        let got = read_local(&away, &|_| gone, &runner, hooks.find(&file), &file, &cancel);
        assert_eq!(ran.exists(), !gone);
        if gone {
            assert_eq!(got, (note(), true));
        }
    }
}
