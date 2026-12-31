//! HDIR-255: the Downloads cleanup view. Every folder here is a temporary one
//! and every trash a fake one.

use super::*;
use crate::cleanup::{Group, Kind, Msg, Probe, Report, Scan};
use crate::cleanup_view::CleanupView;
use crate::i18n::{Lang, with_lang};
use crate::trash::RestoreResult;
use ::trash::TrashItem;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

const DAY: u64 = 24 * 60 * 60;
const OLD: &str = "오래된 '문서'.txt";
const DMG: &str = "set up.dmg";
const PART: &str = "영상.mp4.part";
const KEPT: &str = "report.pdf";
const COPY: &str = "report (1).pdf";

fn put(dir: &Path, name: &str, data: &str, days: u64) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, data).unwrap();
    fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(days * DAY))
        .unwrap();
    p
}

/// A Downloads folder with one item of each kind but "extracted".
fn downloads() -> TempDir {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), PART, "half", 3);
    put(d.path(), KEPT, "same pdf", 9);
    put(d.path(), COPY, "same pdf", 3);
    put(d.path(), DMG, "installer", 3);
    put(d.path(), OLD, "old", 200);
    d
}

fn inject(app: &mut App, dir: &Path) {
    let dir = dir.to_path_buf();
    app.downloads_dir = Arc::new(move || Some(dir.clone()));
}

fn settle_scan(app: &mut App) {
    let start = Instant::now();
    while app.cleanup.as_ref().is_some_and(CleanupView::scanning) {
        assert!(start.elapsed() < Duration::from_secs(20), "scan timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Until the delete is over, its result is told and the folder read again.
pub(super) fn settle_delete(app: &mut App) {
    let start = Instant::now();
    while app.cleanup_deleting() || app.task.is_some() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "delete timed out"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    app.tick();
    app.dismiss_failures(); // its box is read
    settle_scan(app);
}

fn opened() -> (TempDir, TempDir, App, Fake) {
    let (t, mut app, fake) = fixture_trash();
    let d = downloads();
    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    (t, d, app, fake)
}

fn view(app: &App) -> &CleanupView {
    app.cleanup.as_ref().expect("the view is open")
}

fn name_of(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

fn listed(app: &App) -> Vec<String> {
    view(app)
        .candidates()
        .iter()
        .map(|c| name_of(&c.path))
        .collect()
}

fn selected(app: &App) -> Vec<String> {
    view(app).selected().iter().map(|p| name_of(p)).collect()
}

/// Put the cursor on the row of `name`.
fn go_to(app: &mut App, name: &str) {
    press(app, KeyCode::Home);
    for _ in 0..40 {
        if view(app).current_path().is_some_and(|p| name_of(p) == name) {
            return;
        }
        press(app, KeyCode::Down);
    }
    panic!("no row {name}: {:?}", listed(app));
}

fn mark(app: &mut App, name: &str) {
    go_to(app, name);
    press(app, KeyCode::Char(' '));
}

fn screen_at(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut skip = false;
        for x in 0..w {
            if std::mem::take(&mut skip) {
                continue;
            }
            let s = buf[(x, y)].symbol();
            out.push_str(s);
            skip = unicode_width::UnicodeWidthStr::width(s) > 1;
        }
        out.push('\n');
    }
    out
}

fn confirm_text(app: &App) -> String {
    match &app.dialog {
        Some((Dialog::Confirm { message, .. }, PendingAction::CleanupTrash { .. })) => {
            message.join("\n")
        }
        other => panic!("no cleanup question: {other:?}"),
    }
}

#[test]
fn downloads_opens_grouped_with_nothing_preselected() {
    let (_t, d, app, fake) = opened();
    let mut names = listed(&app);
    names.sort();
    let mut want = vec![PART, COPY, DMG, OLD];
    want.sort();
    assert_eq!(names, want);
    assert!(selected(&app).is_empty());
    assert_eq!(fake.count(), 0);
    assert!(d.path().join(DMG).exists());
}

#[test]
fn the_leader_menu_and_the_palette_open_it() {
    let (_t, mut app, _fake) = fixture_trash();
    let d = downloads();
    inject(&mut app, d.path());
    for c in ['\\', 'x', 'j'] {
        press(&mut app, KeyCode::Char(c));
    }
    settle_scan(&mut app);
    assert_eq!(listed(&app).len(), 4);
    press(&mut app, KeyCode::Esc);
    assert!(app.cleanup.is_none());
    for lang in [Lang::Ko, Lang::En] {
        with_lang(lang, || {
            let p = crate::palette::Palette::open(&app.settings.keymap, false, &[]);
            let all: Vec<Action> = p.rows_shown().iter().map(|e| e.action).collect();
            assert!(all.contains(&Action::CleanDownloads));
            assert!(all.contains(&Action::CleanFolder));
        });
    }
}

#[test]
fn this_folder_is_the_active_panels_own() {
    let d = downloads();
    let mut app = App::with_trash(
        d.path().to_path_buf(),
        d.path().to_path_buf(),
        Arc::new(FakeTrash::new()),
    );
    app.panel_action(Action::CleanFolder);
    settle_scan(&mut app);
    assert_eq!(listed(&app).len(), 4);
}

#[test]
fn a_remote_or_archive_panel_is_refused_for_this_folder() {
    let (t, mut app, _fake) = fixture_trash();
    let session =
        crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
    app.panels[0].set_location(Location::Remote(session), "/srv".into());
    app.panel_action(Action::CleanFolder);
    assert!(app.cleanup.is_none());
    let status = app.status.clone().unwrap();
    assert!(status.contains("로컬 폴더에서만"), "{status}");
    let zip = t.path().join("a.zip");
    let session = Arc::new(crate::archive_io::ArchiveSession::new(
        zip,
        crate::archive::Kind::Zip,
    ));
    app.panels[0].set_location(Location::Archive(session), PathBuf::from("/"));
    with_lang(Lang::En, || {
        app.panel_action(Action::CleanFolder);
        let status = app.status.clone().unwrap();
        assert!(status.contains("only works for local folders"), "{status}");
    });
    assert!(app.cleanup.is_none());
}

#[test]
fn without_a_downloads_folder_it_says_so() {
    let (_t, mut app, _fake) = fixture_trash();
    app.downloads_dir = Arc::new(|| None);
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    let screen = screen_at(&mut app, 80, 24);
    assert!(screen.contains("다운로드 폴더가 없음"), "{screen}");
}

#[test]
fn space_toggles_an_item_and_a_the_group_under_the_cursor() {
    let (_t, d, mut app, _fake) = opened();
    put(d.path(), "b.dmg", "more", 3);
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    mark(&mut app, DMG);
    assert_eq!(selected(&app), [DMG]);
    mark(&mut app, DMG);
    assert!(selected(&app).is_empty());
    go_to(&mut app, DMG);
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(selected(&app), ["b.dmg", DMG]);
    let screen = screen_at(&mut app, 100, 30);
    assert!(screen.contains("2개 선택 · 13B"), "{screen}");
    press(&mut app, KeyCode::Char('a'));
    assert!(selected(&app).is_empty());
    // one of them selected: the key takes the rest
    mark(&mut app, DMG);
    go_to(&mut app, "b.dmg");
    press_mods(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert_eq!(selected(&app), ["b.dmg", DMG]);
}

#[test]
fn the_kept_file_is_shown_and_cannot_be_selected() {
    let (_t, _d, mut app, _fake) = opened();
    let screen = screen_at(&mut app, 100, 30);
    assert!(screen.contains("남김"), "{screen}");
    mark(&mut app, KEPT);
    assert!(selected(&app).is_empty());
    let status = app.status.clone().unwrap();
    assert!(status.contains("남길 파일"), "{status}");
    go_to(&mut app, KEPT);
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(selected(&app), [COPY], "the group, not the kept file");
}

#[test]
fn enter_goes_to_the_item_in_the_panel_and_leaves_the_view() {
    let (_t, d, mut app, _fake) = opened();
    go_to(&mut app, OLD);
    press(&mut app, KeyCode::Enter);
    assert!(app.cleanup.is_none());
    settle(&mut app);
    assert_eq!(app.panels[0].cwd, d.path());
    assert_eq!(name_at(&app, 0), OLD);
}

#[test]
fn delete_with_nothing_selected_asks_nothing() {
    let (_t, _d, mut app, fake) = opened();
    go_to(&mut app, DMG);
    for code in [KeyCode::F(8), KeyCode::Delete] {
        press(&mut app, code);
        assert!(app.dialog.is_none());
        assert!(app.status.clone().unwrap().contains("선택"));
    }
    assert_eq!(fake.count(), 0);
}

#[test]
fn delete_asks_then_trashes_and_undo_brings_them_back() {
    let (_t, d, mut app, fake) = opened();
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    press(&mut app, KeyCode::Delete);
    let text = confirm_text(&app);
    assert!(text.contains("2개 · 12B"), "{text}");
    assert!(text.contains("휴지통"), "{text}");
    assert!(!text.contains("클라우드"), "{text}");
    assert!(!text.contains("이름·크기만"), "{text}");
    assert_eq!(fake.count(), 0, "not before the answer");
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(fake.count(), 2);
    let mut left = listed(&app);
    left.sort();
    let mut want = vec![PART, COPY];
    want.sort();
    assert_eq!(left, want);
    let status = app.status.clone().unwrap();
    assert!(status.contains("2개 이동"), "{status}");
    assert!(selected(&app).is_empty());
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_delete(&mut app);
    assert_eq!(fake.count(), 0);
    assert!(d.path().join(DMG).exists() && d.path().join(OLD).exists());
    assert_eq!(listed(&app).len(), 4, "read again after the undo");
}

#[test]
fn saying_no_leaves_everything() {
    let (_t, _d, mut app, fake) = opened();
    mark(&mut app, DMG);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Esc);
    assert!(app.dialog.is_none() && app.task.is_none());
    assert_eq!(fake.count(), 0);
    assert_eq!(selected(&app), [DMG]);
}

#[test]
fn what_changed_between_the_scan_and_the_delete_stays() {
    let (_t, d, mut app, fake) = opened();
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    mark(&mut app, COPY);
    press(&mut app, KeyCode::F(8));
    fs::write(d.path().join(OLD), "written since the scan").unwrap();
    // the copy's original leaves: the copy is now the only one
    fs::remove_file(d.path().join(KEPT)).unwrap();
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(fake.names(), [DMG]);
    assert!(d.path().join(OLD).exists() && d.path().join(COPY).exists());
    let status = app.status.clone().unwrap();
    assert!(status.contains("1개 이동"), "{status}");
    assert!(status.contains("2개 남김"), "{status}");
    assert!(status.contains("그 뒤에 바뀜 1"), "{status}");
    assert!(status.contains("남길 파일이 없음 1"), "{status}");
}

/// A bin that takes less than `.1` bytes, as the one of Windows.
struct Small(Fake, u64);

impl TrashBackend for Small {
    fn delete(&self, _: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
        panic!("the sum of the run is lost")
    }
    fn delete_after(
        &self,
        paths: &[PathBuf],
        load: &mut crate::recycle::Load,
    ) -> Vec<(PathBuf, Result<(), String>)> {
        let limit = crate::recycle::Limit {
            volume: "v".into(),
            bytes: self.1,
            guessed: false,
        };
        let [path] = paths else { panic!("{paths:?}") };
        match load.add(path, limit) {
            Ok(()) => self.0.delete(paths),
            Err(why) => vec![(path.clone(), Err(why))],
        }
    }
    fn list(&self) -> Result<Vec<TrashEntry>, String> {
        self.0.list()
    }
    fn restore(&self, items: &[TrashEntry]) -> RestoreResult {
        self.0.restore(items)
    }
    fn purge(&self, items: &[TrashEntry]) -> Result<(), String> {
        self.0.purge(items)
    }
    fn open_os_trash(&self) -> Result<(), String> {
        self.0.open_os_trash()
    }
    fn supports_view(&self) -> bool {
        true
    }
}

/// They go one by one, but the bin has to hold all of them.
#[test]
fn a_run_does_not_put_more_in_the_bin_than_it_takes() {
    let d = downloads();
    let fake: Fake = Arc::new(FakeTrash::new());
    let size = |name: &str| d.path().join(name).metadata().unwrap().len();
    let trash = Arc::new(Small(fake.clone(), size(DMG) + size(OLD)));
    let mut app = App::with_trash(d.path().to_path_buf(), d.path().to_path_buf(), trash);
    app.panel_action(Action::CleanFolder);
    settle_scan(&mut app);
    start_delete_of_two(&mut app);
    settle_delete(&mut app);
    assert_eq!(fake.count(), 1);
    let left = [DMG, OLD].map(|name| d.path().join(name).exists());
    assert_eq!(left.iter().filter(|there| **there).count(), 1);
    let status = app.status.clone().unwrap();
    assert!(status.contains("함께 지우는"), "{status}");
}

/// A trash that waits inside `delete` until the test says so.
struct Gated {
    inner: Fake,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
    panic: bool,
    /// The trash stops listing the item of this name, so it has no undo record.
    forget: Mutex<Option<String>>,
}

impl TrashBackend for Gated {
    fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
        assert!(!self.panic, "trash worker dies");
        let _ = self.entered.send(());
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(60));
        self.inner.delete(paths)
    }
    fn list(&self) -> Result<Vec<TrashEntry>, String> {
        self.inner.list()
    }
    fn list_items(&self) -> Result<Vec<TrashItem>, String> {
        let mut items = self.inner.list_items()?;
        if let Some(name) = &*self.forget.lock().unwrap() {
            items.retain(|i| i.name != name.as_str());
        }
        Ok(items)
    }
    fn restore(&self, items: &[TrashEntry]) -> RestoreResult {
        self.inner.restore(items)
    }
    fn purge(&self, items: &[TrashEntry]) -> Result<(), String> {
        self.inner.purge(items)
    }
    fn open_os_trash(&self) -> Result<(), String> {
        self.inner.open_os_trash()
    }
    fn supports_view(&self) -> bool {
        true
    }
}

pub(super) fn gated_as(
    panic: bool,
    forget: Option<&str>,
) -> (TempDir, App, Fake, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let d = downloads();
    let fake: Fake = Arc::new(FakeTrash::new());
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let trash = Arc::new(Gated {
        inner: fake.clone(),
        entered: entered_tx,
        release: Mutex::new(release_rx),
        panic,
        forget: Mutex::new(forget.map(str::to_string)),
    });
    let mut app = App::with_trash(d.path().to_path_buf(), d.path().to_path_buf(), trash);
    app.panel_action(Action::CleanFolder);
    settle_scan(&mut app);
    (d, app, fake, entered, release)
}

fn gated(panic: bool) -> (TempDir, App, Fake, mpsc::Receiver<()>, mpsc::Sender<()>) {
    gated_as(panic, None)
}

pub(super) fn start_delete_of_two(app: &mut App) {
    mark(app, DMG);
    mark(app, OLD);
    press(app, KeyCode::F(8));
    press(app, KeyCode::Enter);
    assert!(app.cleanup_deleting());
}

pub(super) fn wait_entered(app: &mut App, entered: &mpsc::Receiver<()>) {
    let start = Instant::now();
    while entered.try_recv().is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "never started");
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn esc_while_deleting_only_closes_the_view_and_the_move_goes_on() {
    let (_d, mut app, fake, entered, release) = gated(false);
    start_delete_of_two(&mut app);
    wait_entered(&mut app, &entered);
    let shot = screen_at(&mut app, 100, 30);
    assert!(shot.contains("Esc 닫기 (옮기기는 계속)"), "{shot}");
    press(&mut app, KeyCode::Esc);
    assert!(app.cleanup.is_none() && app.cleanup_deleting());
    let status = app.status.clone().unwrap();
    assert!(
        status.contains("계속") && status.contains("x·Del"),
        "{status}"
    );
    // nor does the panel's Esc, or the palette's cancel
    press(&mut app, KeyCode::Esc);
    app.panel_action(Action::CancelJob);
    release.send(()).unwrap();
    release.send(()).unwrap();
    settle_delete(&mut app);
    assert_eq!(fake.count(), 2, "both went");
}

#[test]
fn the_help_says_that_esc_leaves_the_move_going() {
    for (lang, want) in [(Lang::Ko, "옮기기는 계속"), (Lang::En, "move goes on")] {
        with_lang(lang, || {
            let text = format!(
                "{:?}",
                crate::screen::cleanup_section(&crate::leader::Leader::default()).rows
            );
            assert!(text.contains(want), "{text}");
        });
    }
}

#[test]
fn the_job_list_cancels_a_cleanup_whose_view_is_closed() {
    for cancel in [KeyCode::Char('x'), KeyCode::Delete] {
        let (d, mut app, fake, entered, release) = gated(false);
        start_delete_of_two(&mut app);
        wait_entered(&mut app, &entered);
        press(&mut app, KeyCode::Esc);
        app.panel_action(Action::JobList);
        press(&mut app, cancel);
        release.send(()).unwrap();
        release.send(()).unwrap();
        settle_delete(&mut app);
        assert_eq!(fake.count(), 1, "{cancel:?}");
        assert_eq!(
            [DMG, OLD]
                .iter()
                .filter(|n| d.path().join(n).exists())
                .count(),
            1
        );
    }
}

#[test]
fn a_delete_goes_on_and_is_told_when_the_view_is_closed() {
    let (_d, mut app, fake, entered, release) = gated(false);
    start_delete_of_two(&mut app);
    wait_entered(&mut app, &entered);
    press(&mut app, KeyCode::Char('q'));
    assert!(app.cleanup.is_none() && app.running);
    release.send(()).unwrap();
    release.send(()).unwrap();
    settle_delete(&mut app);
    assert_eq!(fake.count(), 2);
    assert!(app.status.clone().unwrap().contains("2개 이동"));
}

#[test]
fn a_delete_worker_that_dies_is_a_failure() {
    let (_d, mut app, fake, _entered, _release) = gated(true);
    start_delete_of_two(&mut app);
    settle_delete(&mut app);
    assert_eq!(fake.count(), 0);
    let status = app.status.clone().unwrap();
    assert!(status.contains("정리 작업이 중단됨"), "{status}");
}

#[test]
fn a_trash_that_fails_deletes_nothing_for_good() {
    let (_t, d, mut app, fake) = opened();
    for name in [DMG, OLD] {
        fake.fail_paths
            .lock()
            .unwrap()
            .insert(d.path().join(name), "no trash on this disk".into());
    }
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert!(d.path().join(DMG).exists() && d.path().join(OLD).exists());
    assert!(app.job.is_none() && app.dialog.is_none());
    let status = app.status.clone().unwrap();
    assert!(status.contains("no trash on this disk"), "{status}");
    assert!(status.contains("0개 이동"), "{status}");
}

/// Shift+F8, then what a person does who read the red question: `y` for the
/// Delete button and Enter once it takes keys.
fn ask_for_good(app: &mut App) {
    perm_delete::use_fake_time(app);
    press_mods(app, KeyCode::F(8), KeyModifiers::SHIFT);
    let start = Instant::now();
    while app.dialog.is_some() && !app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(20), "no records");
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    perm_delete::later(1000);
}

fn yes(app: &mut App) {
    press(app, KeyCode::Char('y'));
    perm_delete::later(1000);
    press(app, KeyCode::Enter);
}

/// Until the delete for good is over and the folder is read again.
fn settle_purge(app: &mut App) {
    wait_idle(app);
    app.tick();
    app.dismiss_failures();
    settle_scan(app);
}

#[test]
fn shift_f8_asks_in_red_and_a_bare_enter_cancels() {
    let (_t, d, mut app, fake) = opened();
    mark(&mut app, DMG);
    ask_for_good(&mut app);
    match &app.dialog {
        Some((
            Dialog::Choice {
                danger: true,
                selected: 1,
                message,
                ..
            },
            PendingAction::DeletePermanent { .. },
        )) => assert!(message.iter().any(|l| l == DMG), "{message:?}"),
        other => panic!("{other:?}"),
    }
    press(&mut app, KeyCode::Enter); // the default: Cancel
    wait_idle(&mut app);
    assert!(app.dialog.is_none() && app.job.is_none());
    assert!(d.path().join(DMG).exists());
    assert_eq!(fake.count(), 0);
}

#[test]
fn shift_delete_deletes_only_the_selected_items_for_good() {
    let (_t, d, mut app, fake) = opened();
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    perm_delete::use_fake_time(&mut app);
    press_mods(&mut app, KeyCode::Delete, KeyModifiers::SHIFT);
    assert!(matches!(
        app.dialog,
        Some((_, PendingAction::DeletePermanent { .. }))
    ));
    press(&mut app, KeyCode::Esc);
    ask_for_good(&mut app);
    yes(&mut app);
    settle_purge(&mut app);
    assert!(!d.path().join(DMG).exists() && !d.path().join(OLD).exists());
    for stays in [PART, KEPT, COPY] {
        assert!(d.path().join(stays).exists(), "{stays}");
    }
    assert_eq!(fake.count(), 0, "not by way of the trash");
    let left = listed(&app);
    assert!(!left.iter().any(|n| n == DMG || n == OLD), "{left:?}");
    assert!(selected(&app).is_empty());
}

#[test]
fn a_delete_for_good_leaves_what_changed_since_the_scan() {
    let (_t, d, mut app, _fake) = opened();
    mark(&mut app, DMG);
    mark(&mut app, COPY);
    ask_for_good(&mut app);
    // the copy's original leaves while the question is up
    fs::remove_file(d.path().join(KEPT)).unwrap();
    yes(&mut app);
    settle_purge(&mut app);
    assert!(!d.path().join(DMG).exists());
    assert!(d.path().join(COPY).exists(), "it is the only one now");
    let status = app.status.clone().unwrap();
    assert!(status.contains("남길 파일이 없음"), "{status}");
}

#[test]
fn shift_f8_with_nothing_selected_says_so() {
    let (_t, _d, mut app, _fake) = opened();
    press_mods(&mut app, KeyCode::F(8), KeyModifiers::SHIFT);
    assert!(app.dialog.is_none() && app.job.is_none());
    let status = app.status.clone().unwrap();
    assert!(status.contains("선택한 항목이 없음"), "{status}");
}

/// Shift+F8 is what the refusal names: it must find them still selected.
#[test]
fn what_a_network_drive_refused_stays_selected() {
    let (_t, d, mut app, fake) = opened();
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(d.path().join(DMG), crate::recycle::no_trash_on_network());
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(selected(&app), [DMG]);
}

#[test]
fn the_cleanup_asks_too_and_checks_each_item_again() {
    let (_t, d, mut app, fake) = opened();
    for name in [DMG, COPY] {
        fake.fail_paths
            .lock()
            .unwrap()
            .insert(d.path().join(name), crate::recycle::no_trash_on_network());
    }
    mark(&mut app, DMG);
    mark(&mut app, COPY);
    perm_delete::use_fake_time(&mut app);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert!(
        matches!(app.dialog, Some((_, PendingAction::DeletePermanent { .. }))),
        "{:?}",
        app.dialog
    );
    let start = Instant::now();
    while !app.perm_ready() {
        assert!(start.elapsed() < Duration::from_secs(20), "no records");
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    fs::remove_file(d.path().join(KEPT)).unwrap();
    perm_delete::later(1000);
    yes(&mut app);
    settle_purge(&mut app);
    assert!(!d.path().join(DMG).exists());
    assert!(d.path().join(COPY).exists(), "it is the only one now");
    let left = listed(&app);
    assert!(!left.iter().any(|n| n == DMG), "{left:?}");
}

fn detached(app: &mut App) -> (crate::coalesce::Sender<Msg>, Probe) {
    let (tx, rx) = crate::cleanup::channel();
    let (scan, probe) = Scan::detached(rx);
    app.cleanup = Some(CleanupView::new(scan));
    (tx, probe)
}

#[test]
fn esc_while_scanning_cancels_the_worker_and_closes() {
    let (_t, mut app, _fake) = fixture_trash();
    let (tx, probe) = detached(&mut app);
    tx.send(Msg::Progress(crate::cleanup::Progress::Listed {
        entries: 7,
    }))
    .unwrap();
    assert!(app.tick());
    let screen = screen_at(&mut app, 80, 24);
    assert!(screen.contains("항목 7개"), "{screen}");
    tx.send(Msg::Progress(crate::cleanup::Progress::Hashing {
        path: "/x/큰 파일.iso".into(),
        read: 1024,
        size: 2048,
    }))
    .unwrap();
    app.tick();
    let screen = screen_at(&mut app, 80, 24);
    assert!(screen.contains("큰 파일.iso"), "{screen}");
    assert!(!probe.cancelled());
    press(&mut app, KeyCode::Esc);
    assert!(app.cleanup.is_none());
    assert!(probe.cancelled());
}

#[test]
fn a_scan_worker_that_leaves_without_a_word_is_a_failure() {
    let (_t, mut app, _fake) = fixture_trash();
    let (tx, _probe) = detached(&mut app);
    drop(tx);
    assert!(app.tick());
    assert!(!view(&app).scanning());
    let screen = screen_at(&mut app, 80, 24);
    assert!(screen.contains("검사 실패"), "{screen}");
}

/// A report as the engine makes it, with these changes.
fn report_of(app: &App, change: impl Fn(&mut crate::cleanup::Candidate)) -> Report {
    let mut items = view(app).candidates();
    items.iter_mut().for_each(change);
    let mut groups: Vec<Group> = Vec::new();
    for c in items {
        let kind = c.reason.kind();
        if groups.last().is_none_or(|g| g.kind != kind) {
            groups.push(Group {
                kind,
                items: Vec::new(),
                total_size: 0,
                unknown_sizes: 0,
            });
        }
        let g = groups.last_mut().unwrap();
        g.total_size += c.size.unwrap_or(0);
        g.unknown_sizes += usize::from(c.size.is_none());
        g.items.push(c);
    }
    Report {
        groups,
        skipped: 3,
        cloud_only: 2,
    }
}

fn show(app: &mut App, report: Report) {
    let (tx, _probe) = detached(app);
    tx.send(Msg::Done(report)).unwrap();
    app.tick();
}

#[test]
fn cloud_only_items_are_marked_and_the_question_counts_them() {
    let (_t, _d, mut app, _fake) = opened();
    let report = report_of(&app, |c| c.cloud_only = c.reason.kind() == Kind::Installer);
    show(&mut app, report);
    let screen = screen_at(&mut app, 100, 30);
    assert!(screen.contains("[클라우드]"), "{screen}");
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    press(&mut app, KeyCode::F(8));
    let text = confirm_text(&app);
    assert!(text.contains("1개는 클라우드에만"), "{text}");
    assert!(text.contains("클라우드 사본도 삭제"), "{text}");
    assert!(text.contains("공간은 거의 늘지 않음"), "{text}");
}

#[test]
fn what_the_scan_left_out_is_said_in_both_languages() {
    let (_t, _d, mut app, _fake) = opened();
    let screen = screen_at(&mut app, 100, 30);
    assert!(!screen.contains("검사하지 못한"), "{screen}");
    let report = report_of(&app, |_| {});
    show(&mut app, report);
    for (lang, skipped, cloud) in [
        (
            Lang::Ko,
            "검사하지 못한 파일 3개",
            "클라우드에만 있어 중복 비교를 안 한 파일 2개",
        ),
        (
            Lang::En,
            "3 files could not be checked",
            "2 files are only in the cloud",
        ),
    ] {
        with_lang(lang, || {
            for w in [100, 60] {
                let screen = screen_at(&mut app, w, 30);
                let flat = screen.replace('\n', " ");
                for part in [skipped, cloud] {
                    for word in part.split(' ') {
                        assert!(flat.contains(word), "{w}: {word}\n{screen}");
                    }
                }
            }
        });
    }
}

fn zip_of(path: &Path, name: &str, data: &[u8], days: u64) {
    use std::io::Write;
    let mut z = zip::ZipWriter::new(fs::File::create(path).unwrap());
    z.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    z.write_all(data).unwrap();
    let f = z.finish().unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(days * DAY))
        .unwrap();
}

#[test]
fn every_reason_is_readable_at_100_and_60_columns_in_both_languages() {
    let (_t, mut app, _fake) = fixture_trash();
    let d = downloads();
    zip_of(&d.path().join("자료 모음.zip"), "a.txt", b"abc", 3);
    fs::create_dir(d.path().join("자료 모음")).unwrap();
    fs::write(d.path().join("자료 모음/a.txt"), "abc").unwrap();
    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    for (lang, words) in [
        (
            Lang::Ko,
            [
                "끝나지 않은 다운로드",
                "중복",
                "내용은 비교 안 함",
                "설치 파일",
                "200일",
                "0개 선택",
                "남김",
            ],
        ),
        (
            Lang::En,
            [
                "Unfinished download",
                "Duplicates",
                "not the content",
                "Installer",
                "200 days",
                "0 selected",
                "keep",
            ],
        ),
    ] {
        with_lang(lang, || {
            for w in [100u16, 60] {
                let screen = screen_at(&mut app, w, 40);
                // a wrapped reason reads on: join the lines' words
                let flat: String = screen.lines().map(str::trim).collect::<Vec<_>>().join(" ");
                for word in words {
                    assert!(flat.contains(word), "{w}: {word}\n{screen}");
                }
                for name in [PART, COPY, DMG, KEPT] {
                    assert!(screen.contains(name), "{w}: {name}\n{screen}");
                }
                println!("--- {w} columns\n{screen}");
            }
        });
    }
}

#[test]
fn names_are_cleaned_and_a_small_terminal_does_not_break() {
    let (_t, _d, mut app, _fake) = opened();
    let report = report_of(&app, |c| {
        let name = format!("아주 긴 한글 이름 \u{202e}txt.exe\n{}", "가".repeat(60));
        c.path = c.path.with_file_name(name);
    });
    show(&mut app, report);
    for w in [100u16, 60, 24, 8, 1] {
        for h in [30u16, 6, 2, 1] {
            let screen = screen_at(&mut app, w, h);
            assert!(!screen.contains('\u{202e}'), "{screen}");
        }
    }
}

#[test]
fn a_long_list_scrolls_with_the_cursor() {
    let (_t, mut app, _fake) = fixture_trash();
    let d = tempfile::tempdir().unwrap();
    for i in 0..60 {
        put(d.path(), &format!("f{i:02}.dmg"), &"x".repeat(i + 1), 3);
    }
    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    screen_at(&mut app, 80, 20);
    press(&mut app, KeyCode::End);
    let screen = screen_at(&mut app, 80, 20);
    assert!(screen.contains("f59.dmg"), "{screen}");
    assert!(!screen.contains("f00.dmg"), "{screen}");
    press(&mut app, KeyCode::PageUp);
    press(&mut app, KeyCode::Home);
    let screen = screen_at(&mut app, 80, 20);
    assert!(screen.contains("f00.dmg"), "{screen}");
}

#[test]
fn quitting_stops_a_cleanup_delete() {
    let (_d, mut app, fake, entered, release) = gated(false);
    start_delete_of_two(&mut app);
    wait_entered(&mut app, &entered);
    app.terminate();
    release.send(()).unwrap();
    release.send(()).unwrap();
    assert!(app.finish_jobs(Duration::from_secs(30)));
    assert_eq!(fake.count(), 1);
}

#[test]
fn a_running_job_refuses_the_delete() {
    let (_t, _d, mut app, fake) = opened();
    mark(&mut app, DMG);
    let (_tx, rx) = mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    press(&mut app, KeyCode::F(8));
    assert!(app.dialog.is_none());
    assert!(app.status.clone().unwrap().contains("작업 진행 중"));
    assert_eq!(fake.count(), 0);
}

#[test]
fn the_help_tells_the_keys_in_both_languages() {
    with_lang(Lang::Ko, || {
        let text = crate::help_table::to_lines(&[crate::screen::cleanup_section(
            &crate::leader::Leader::default(),
        )])
        .join("\n");
        assert!(
            text.contains("다운로드 정리") && text.contains("F8"),
            "{text}"
        );
    });
    with_lang(Lang::En, || {
        let text = crate::help_table::to_lines(&[crate::screen::cleanup_section(
            &crate::leader::Leader::default(),
        )])
        .join("\n");
        assert!(text.contains("Clean up Downloads"), "{text}");
    });
    let km = crate::keymap::Keymap::preset("mdir").unwrap();
    let all = crate::help_table::to_lines(&crate::screen::help_sections(&km)).join("\n");
    assert!(all.contains("다운로드 정리"));
    let _ = Ordering::Relaxed;
}

#[test]
fn after_a_delete_that_failed_it_asks_again_as_f8_does() {
    let (_t, d, mut app, fake) = opened();
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(d.path().join(DMG), "busy".into());
    mark(&mut app, DMG);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    fake.fail_paths.lock().unwrap().clear();
    mark(&mut app, DMG);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        &app.dialog,
        Some((
            Dialog::Choice { selected: 0, .. },
            PendingAction::CleanupTrashAfterProblem { .. }
        ))
    ));
    // a second Enter cancels
    press(&mut app, KeyCode::Enter);
    assert!(app.task.is_none() && !app.cleanup_deleting());
    assert_eq!(fake.count(), 0);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(fake.names(), [DMG]);
}

/// F8 and yes on the marked `name`.
#[cfg(unix)]
fn delete_marked(app: &mut App, name: &str) {
    mark(app, name);
    press(app, KeyCode::F(8));
    press(app, KeyCode::Enter);
}

/// HDIR-293: what the worker blocked is a problem of the cleanup job too, so
/// the next question lists it and one yes deletes.
#[cfg(unix)]
#[test]
fn an_item_blocked_through_a_link_is_listed_by_the_next_question() {
    let (_t, mut app, fake) = fixture_trash();
    let d = downloads();
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(d.path(), &link).unwrap();

    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(d.path().join(OLD), "denied".into());
    delete_marked(&mut app, OLD); // job 1 fails
    settle_delete(&mut app);
    fake.fail_paths.lock().unwrap().clear();
    press(&mut app, KeyCode::Esc);

    inject(&mut app, &link);
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    assert!(view(&app).candidates()[0].path.starts_with(&link));
    delete_marked(&mut app, OLD); // job 2: the worker blocks it
    settle_delete(&mut app);
    assert_eq!(fake.count(), 0);
    let job = app.queue.get(2).unwrap();
    assert!(job.state.problem(), "{:?}", job.state);
    let note = job.note.clone().unwrap_or_default();
    assert!(note.contains("#1"), "{note}");

    // the blocked item stays in the list, not marked: what stayed is looked
    // at again
    assert!(selected(&app).is_empty());
    mark(&mut app, OLD);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    match &app.dialog {
        Some((_, PendingAction::CleanupTrashAfterProblem { asked, .. })) => {
            assert_eq!(asked, &[2, 1]);
        }
        other => panic!("no second question: {}", other.is_some()),
    }
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(fake.names(), [OLD]);
}

#[cfg(unix)]
#[test]
fn a_cleanup_with_one_item_blocked_and_one_trashed_fails_and_undoes_the_trashed() {
    let (_t, mut app, fake) = fixture_trash();
    let d = downloads();
    let other = tempfile::tempdir().unwrap();
    let link = other.path().join("lnk");
    std::os::unix::fs::symlink(d.path(), &link).unwrap();

    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    fake.fail_paths
        .lock()
        .unwrap()
        .insert(d.path().join(OLD), "denied".into());
    delete_marked(&mut app, OLD); // job 1 fails
    settle_delete(&mut app);
    fake.fail_paths.lock().unwrap().clear();
    press(&mut app, KeyCode::Esc);
    assert!(app.undo.is_empty());

    inject(&mut app, &link);
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    mark(&mut app, DMG);
    delete_marked(&mut app, OLD); // job 2: DMG goes, OLD is blocked
    settle_delete(&mut app);

    assert_eq!(fake.names(), [DMG]);
    assert!(d.path().join(OLD).exists() && !d.path().join(DMG).exists());
    let job = app.queue.get(2).unwrap();
    assert_eq!(job.state, crate::tasks::State::Failed);
    let note = job.note.clone().unwrap_or_default();
    assert!(note.contains("휴지통: 1개, 실패 1개"), "{note}");
    let status = app.status.clone().unwrap();
    assert!(status.contains("1개 이동"), "{status}");
    assert!(status.contains("1개 남김"), "{status}");
    let left = listed(&app);
    assert!(left.contains(&OLD.to_string()) && !left.contains(&DMG.to_string()));
    assert!(selected(&app).is_empty());

    assert_eq!(app.undo.len(), 1);
    press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    settle_delete(&mut app);
    assert_eq!(*fake.restore_calls.lock().unwrap(), [[link.join(DMG)]]);
    assert!(d.path().join(DMG).exists());
}

/// Only what the queue blocked makes the job a problem; an item left because
/// it changed does not.
#[test]
fn a_cleanup_that_only_left_stale_items_is_done() {
    let (_t, d, mut app, fake) = opened();
    mark(&mut app, OLD);
    press(&mut app, KeyCode::F(8));
    fs::write(d.path().join(OLD), "written since the scan").unwrap();
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(fake.count(), 0);
    let status = app.status.clone().unwrap();
    assert!(status.contains("그 뒤에 바뀜 1"), "{status}");
    assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Done);
}

#[test]
fn help_opens_over_the_view_and_returns_to_it() {
    let (_t, _d, mut app, _fake) = opened();
    press(&mut app, KeyCode::F(1));
    assert!(app.screen.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.screen.is_none() && app.cleanup.is_some());
}

#[test]
fn esc_in_the_panel_leaves_a_delete_whose_view_was_closed_going() {
    let (_d, mut app, fake, entered, release) = gated(false);
    start_delete_of_two(&mut app);
    wait_entered(&mut app, &entered);
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Esc);
    assert!(app.status.clone().unwrap().contains("Esc"), "it says why");
    release.send(()).unwrap();
    release.send(()).unwrap();
    settle_delete(&mut app);
    assert_eq!(fake.count(), 2);
}

/// macOS: Ctrl+Z only opens the Finder trash, so the result must not
/// promise more.
#[test]
fn where_undo_only_opens_finder_the_result_says_so() {
    let d = downloads();
    let fake: Fake = Arc::new(FakeTrash::mac());
    let dir = d.path().to_path_buf();
    let mut app = App::with_trash(dir.clone(), dir, fake.clone());
    app.panel_action(Action::CleanFolder);
    settle_scan(&mut app);
    mark(&mut app, DMG);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert!(!d.path().join(DMG).exists());
    let status = app.status.clone().unwrap();
    assert!(status.contains("Finder 휴지통"), "{status}");
    assert!(!status.contains("Ctrl+Z 되돌리기"), "{status}");
}

#[test]
fn the_question_names_five_and_counts_the_rest_at_100_and_60_columns() {
    let (_t, mut app, _fake) = fixture_trash();
    let d = tempfile::tempdir().unwrap();
    let long = format!("a {}.dmg", "아주 긴 설치 파일 이름 ".repeat(6));
    // of different sizes: none is a copy of another
    put(d.path(), &long, "1", 3);
    for (i, n) in ["b", "c", "d", "e", "f", "g"].iter().enumerate() {
        put(d.path(), &format!("{n}.dmg"), &"x".repeat(i + 2), 3);
    }
    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::F(8));
    for (lang, more) in [(Lang::Ko, "외 2개"), (Lang::En, "and 2 more")] {
        with_lang(lang, || {
            // the text is made when the question opens
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::F(8));
            let text = confirm_text(&app);
            for name in ["b.dmg", "c.dmg", "d.dmg", "e.dmg", more] {
                assert!(text.contains(name), "{name}: {text}");
            }
            assert!(!text.contains("f.dmg") && !text.contains("g.dmg"), "{text}");
            for w in [100u16, 60] {
                let screen = screen_at(&mut app, w, 24);
                println!("--- {w} columns\n{screen}");
                for part in ["b.dmg", "e.dmg", more, "Enter: Yes"] {
                    assert!(screen.contains(part), "{w}: {part}\n{screen}");
                }
                // one line each, the long one cut in the middle
                let long: Vec<&str> = screen.lines().filter(|l| l.contains("│ a 아주")).collect();
                assert_eq!(long.len(), 1, "{w}:\n{screen}");
                assert!(
                    long[0].contains('…') && long[0].contains(".dmg"),
                    "{screen}"
                );
            }
        });
    }
}

#[test]
fn the_question_says_that_archives_were_compared_by_name_and_size_only() {
    let (_t, mut app, _fake) = fixture_trash();
    let d = tempfile::tempdir().unwrap();
    for (n, inside, data) in [("a", "f.txt", "abc"), ("b", "g.txt", "defg")] {
        zip_of(
            &d.path().join(format!("{n}.zip")),
            inside,
            data.as_bytes(),
            3,
        );
        fs::create_dir(d.path().join(n)).unwrap();
        fs::write(d.path().join(n).join(inside), data).unwrap();
    }
    put(d.path(), DMG, "installer", 3);
    inject(&mut app, d.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    mark(&mut app, "a.zip");
    mark(&mut app, "b.zip");
    mark(&mut app, DMG);
    for (lang, part) in [
        (
            Lang::Ko,
            "압축 2개는 폴더와 이름·크기만 비교함 (내용은 비교 안 함)",
        ),
        (
            Lang::En,
            "2 archive(s): only names and sizes were compared with the folder, not the content",
        ),
    ] {
        with_lang(lang, || {
            press(&mut app, KeyCode::F(8));
            assert!(confirm_text(&app).contains(part), "{}", confirm_text(&app));
            for w in [100u16, 60] {
                println!("--- {w} columns\n{}", screen_at(&mut app, w, 24));
            }
            press(&mut app, KeyCode::Esc);
        });
    }
}

#[test]
fn without_any_undo_record_it_says_so_and_promises_no_undo() {
    let (_t, _d, mut app, fake) = opened();
    mark(&mut app, DMG);
    press(&mut app, KeyCode::F(8));
    *fake.fail_list.lock().unwrap() = Some("cannot list".into());
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains("1개 이동"), "{status}");
    assert!(status.contains("되돌리기 정보 없음"), "{status}");
    assert!(!status.contains("Ctrl+Z"), "{status}");
}

#[test]
fn with_a_short_undo_record_it_says_how_much_undo_brings_back() {
    let (_d, mut app, _fake, _entered, release) = gated_as(false, Some(DMG));
    release.send(()).unwrap();
    release.send(()).unwrap();
    start_delete_of_two(&mut app);
    settle_delete(&mut app);
    let status = app.status.clone().unwrap();
    assert!(status.contains("2개 이동"), "{status}");
    assert!(status.contains("Ctrl+Z로는 1개만"), "{status}");
    assert!(status.contains("1개는 되돌리기 정보 없음"), "{status}");
}

#[test]
fn a_rescan_keeps_a_selection_only_for_the_same_reason() {
    let (_t, _d, mut app, _fake) = opened();
    mark(&mut app, DMG);
    mark(&mut app, COPY);
    mark(&mut app, OLD);
    let report = report_of(&app, |c| match &mut c.reason {
        // another file is kept now
        crate::cleanup::Reason::Duplicate { kept } => *kept = kept.with_file_name("other.pdf"),
        // the same, a day later
        crate::cleanup::Reason::Old { days } => *days += 1,
        _ => {}
    });
    let (tx, rx) = crate::cleanup::channel();
    let (scan, _probe) = Scan::detached(rx);
    app.cleanup.as_mut().unwrap().rescan(scan);
    tx.send(Msg::Done(report)).unwrap();
    app.tick();
    let mut got = selected(&app);
    got.sort();
    let mut want = vec![DMG, OLD];
    want.sort();
    assert_eq!(got, want);
}

#[test]
fn a_full_job_line_moves_nothing_and_says_so() {
    let (_t, d, mut app, fake) = opened();
    mark(&mut app, DMG);
    let items = view(&app)
        .candidates()
        .into_iter()
        .filter(|c| name_of(&c.path) == DMG)
        .collect();
    let (_tx, rx) = mpsc::channel();
    app.task = Some(BgTask {
        rx,
        kind: BgKind::Trash,
    });
    for _ in 0..crate::tasks::WAITING_CAP {
        app.queue_trash(vec![d.path().join(OLD)], &[]);
    }
    app.put_cleanup_in_line(items, &[]);
    assert!(!app.cleanup_deleting());
    let status = app.status.clone().unwrap();
    assert!(
        status.contains("가득") && status.contains("옮긴 항목 없음"),
        "{status}"
    );
    assert_eq!(fake.count(), 0);
    app.queue.drop_waiting();
}

/// The file of every row, top to bottom (headings left out).
fn row_names(app: &mut App) -> Vec<String> {
    press(app, KeyCode::Home);
    let mut rows: Vec<String> = view(app).current_path().map(name_of).into_iter().collect();
    for _ in 0..40 {
        press(app, KeyCode::Down);
        rows.extend(view(app).current_path().map(name_of));
    }
    rows.dedup();
    rows
}

fn remove_rows(app: &mut App, gone: &[&str]) {
    let paths: Vec<PathBuf> = view(app)
        .candidates()
        .into_iter()
        .map(|c| c.path)
        .filter(|p| gone.contains(&name_of(p).as_str()))
        .collect();
    app.cleanup.as_mut().unwrap().remove(&paths);
}

#[test]
fn what_leaves_above_the_cursor_does_not_move_it_off_its_file() {
    let (_t, _d, mut app, _f) = opened();
    let items = listed(&app);
    let on = items[items.len() - 2].clone();
    go_to(&mut app, &on);
    remove_rows(&mut app, &[&items[0]]);
    assert_eq!(view(&app).current_path().map(name_of), Some(on));
}

#[test]
fn a_cursor_file_that_leaves_hands_over_to_the_next_file() {
    let (_t, _d, mut app, _f) = opened();
    let items = listed(&app);
    let (first, second) = (items[0].clone(), items[1].clone());
    let rows = row_names(&mut app);
    let at = rows.iter().position(|n| *n == second).unwrap();
    let next = rows[at + 1..]
        .iter()
        .find(|n| **n != first && **n != second)
        .unwrap()
        .clone();
    go_to(&mut app, &second);
    remove_rows(&mut app, &[&first, &second]);
    assert_eq!(view(&app).current_path().map(name_of), Some(next));
}

#[test]
fn a_shorter_cleanup_list_scrolls_back_up() {
    let (_t, _d, mut app, _f) = opened();
    let items = listed(&app);
    press(&mut app, KeyCode::End);
    screen_at(&mut app, 80, 8);
    assert!(view(&app).top_row() > 0, "scrolled down to start with");
    remove_rows(&mut app, &[&items[items.len() - 1]]);
    screen_at(&mut app, 80, 40);
    assert_eq!(view(&app).top_row(), 0, "all of it fits");
}

/// A finished failed job over `path`: a copy to a folder that is not there.
fn failed_copy_of(app: &mut App, path: &Path) {
    let spec = crate::job::JobSpec {
        kind: JobKind::Copy,
        sources: vec![path.to_path_buf()],
        dest_dir: path.parent().unwrap().join("no-such/folder"),
    };
    app.enqueue(Plan::new(
        crate::tasks::Kind::Copy,
        name_of(path),
        "no-such".into(),
        vec![path.to_path_buf()],
        What::Local {
            spec,
            expect: Vec::new(),
        },
        JobKind::Copy,
    ));
    let start = Instant::now();
    while app.job.is_some() {
        app.tick();
        assert!(start.elapsed() < Duration::from_secs(20), "job timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    app.dismiss_failures(); // its box is read
}

#[test]
fn the_cleanup_question_lists_every_job_and_lifts_them_all() {
    let (_t, d, mut app, fake) = opened();
    let cwd = |app: &App, name: &str| {
        view(app)
            .candidates()
            .iter()
            .find(|c| name_of(&c.path) == name)
            .unwrap()
            .path
            .clone()
    };
    let (dmg, old) = (cwd(&app, DMG), cwd(&app, OLD));
    failed_copy_of(&mut app, &dmg);
    failed_copy_of(&mut app, &old);
    mark(&mut app, DMG);
    mark(&mut app, OLD);
    press(&mut app, KeyCode::F(8));
    press(&mut app, KeyCode::Enter);
    let Some((Dialog::Choice { message, .. }, _)) = &app.dialog else {
        panic!("no second question: {:?}", app.dialog);
    };
    let text = message.join("\n");
    assert!(
        text.contains("작업 #2(") && text.contains("작업 #1("),
        "{text}"
    );
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    settle_delete(&mut app);
    assert_eq!(fake.names().len(), 2, "{:?}", app.status);
    assert!(!d.path().join(DMG).exists());
}

/// HDIR-337: a cleanup's delete can be stopped, so cancelling all does.
#[test]
fn cancel_all_stops_a_cleanup_delete() {
    let (_d, mut app, fake, entered, release) = gated(false);
    start_delete_of_two(&mut app);
    wait_entered(&mut app, &entered);
    press(&mut app, KeyCode::F(10));
    assert!(app.running);
    let shot = screen_at(&mut app, 100, 30);
    assert!(!shot.contains("취소할 수 없음"), "{shot}");
    app.cancel_all_and_quit(Leaving::Cd, Context::Panel);
    let shot = screen_at(&mut app, 100, 30);
    assert!(shot.contains("취소 중"), "{shot}");
    release.send(()).unwrap();
    release.send(()).unwrap();
    let start = Instant::now();
    while app.running {
        assert!(start.elapsed() < Duration::from_secs(30), "never quit");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(fake.count(), 1);
}

/// A row may be of two lines: either is that row.
#[test]
fn the_mouse_goes_to_a_row_of_the_cleanup_and_deletes_nothing() {
    let (_t, _d, mut app, _fake) = opened();
    app.mono = super::job_window::fake_mono;
    draw_app(&mut app, 100, 24);
    super::job_window::advance(1000);
    let lines = app.mouse.spots.lines();
    assert!(lines.len() > 3, "{lines:?}");
    for line in lines.iter().rev() {
        super::mouse::double_click(&mut app, *line);
        assert!(app.dialog.is_none() && app.cleanup.is_some());
        super::job_window::advance(1000);
    }
    let at = app.mouse.spots.at(lines[0].x, lines[0].y);
    assert_eq!(at, Some((&crate::spots::Spot::Line { steps: 0 }, 0)));
}

// ---- what does not work now is dim, and says why (HDIR-431)

const WHY_ACTIONS: [Action; 4] = [
    Action::Delete,
    Action::SelectAll,
    Action::Undo,
    Action::Quit,
];
const UNSELECTED: &str = "선택한 항목이 없음 (Space로 선택)";

fn why_check(app: &App, state: &str, want: [Option<&str>; 4]) {
    use crate::leader::Cmd;
    for (a, want) in WHY_ACTIONS.iter().zip(want) {
        let got = app.why_not_cmd(Context::Cleanup, Cmd::Action(*a));
        assert_eq!(got.as_deref(), want, "{state}: {a:?}");
    }
}

#[test]
fn why_not_the_cleanup_menu_table() {
    let (u, undo) = (Some(UNSELECTED), Some("되돌릴 작업 없음"));
    let (_t, _d, mut app, _fake) = opened();
    why_check(&app, "nothing selected", [u, None, undo, None]);
    press(&mut app, KeyCode::Char(' '));
    why_check(&app, "selected", [None, None, undo, None]);
    // (the sender is kept: the task never ends here)
    let (_hold, wait) = mpsc::channel::<()>();
    app.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
        let _ = wait.recv();
        BgResult::Settings(Box::new(config::load_settings(None)), false)
    }));
    let busy = Some("작업 진행 중");
    why_check(&app, "a job runs", [busy, None, busy, None]);

    let (_t, mut app, _fake) = fixture_trash();
    let empty = tempfile::tempdir().unwrap();
    inject(&mut app, empty.path());
    app.panel_action(Action::CleanDownloads);
    let looking = Some("검사 중…");
    why_check(&app, "looking", [u, looking, undo, None]);
    settle_scan(&mut app);
    why_check(&app, "empty", [u, Some("정리할 것이 없음"), undo, None]);
}

#[test]
fn why_not_a_dim_cleanup_entry_only_says_why_and_a_bright_one_works() {
    use crate::leader::Cmd;
    let (_t, mut app, _fake) = fixture_trash();
    let empty = tempfile::tempdir().unwrap();
    inject(&mut app, empty.path());
    app.panel_action(Action::CleanDownloads);
    settle_scan(&mut app);
    for (key, a) in [
        ('d', Action::Delete),
        ('a', Action::SelectAll),
        ('u', Action::Undo),
    ] {
        let why = app.why_not_cmd(Context::Cleanup, Cmd::Action(a));
        assert!(why.is_some(), "{key}");
        app.status = None;
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.status, why, "{key}");
        assert!(app.dialog.is_none() && app.cleanup.is_some(), "{key}");
    }
    let (_t, _d, mut app, _fake) = opened();
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('a'));
    assert!(!selected(&app).is_empty(), "the group is selected");
}

#[test]
fn journal_what_a_cleanup_moved_has_its_size_and_identity() {
    let (_t, _d, mut app, fake) = opened();
    let cfg = tempfile::tempdir().unwrap();
    app.config_dir = Some(cfg.path().to_path_buf());
    start_delete_of_two(&mut app);
    settle_delete(&mut app);
    assert_eq!(fake.count(), 2);
    assert!(app.flush_journal(Duration::from_secs(600)));
    let now = crate::clock::unix_secs(std::time::SystemTime::now());
    let got = crate::journal::read_report(cfg.path(), 30, now).entries;
    assert_eq!(got.len(), 1, "{got:#?}");
    assert_eq!(got[0].items.len(), 2);
    for item in &got[0].items {
        assert!(item.size.is_some() && item.ino.is_some(), "{item:?}");
    }
}
