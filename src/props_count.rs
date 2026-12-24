//! The total size of a folder in the properties box: what is counted, and
//! the rows that show it. The walk itself is the disk usage pane's
//! ([`crate::du::count`], [`crate::du_remote`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Weak};

use crate::du::{self, Msg, Totals};
use crate::du_remote::Whole;
use crate::i18n::t;
use crate::props::{Row, size_text};
use crate::session::RemoteSession;

/// Counts a local folder (blocking: run it on a worker); tests inject one.
pub type Counter = Arc<dyn Fn(&Path, &AtomicBool, &Totals) -> Result<(), String> + Send + Sync>;

/// The disk usage pane's walk.
pub fn walk_counter() -> Counter {
    counter_asking(crate::cloud::listed_away)
}

/// [`walk_counter`] with what the listing tells of a folder given.
fn counter_asking(listed: fn(&Path) -> Option<crate::cloud::ListedEntry>) -> Counter {
    Arc::new(move |path, cancel, totals| {
        if listed(path).is_some() {
            return Err(crate::du::not_counted());
        }
        crate::du::count(path, cancel, crate::pwalk::MAX_THREADS, totals)
    })
}

/// What has been counted; a value that is not known has no row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sum {
    /// The lengths of the files.
    pub bytes: Option<u64>,
    /// Allocated blocks.
    pub disk: Option<u64>,
    /// Files and folders.
    pub items: Option<(u64, u64)>,
    pub unreadable: u64,
    pub other_fs: bool,
    /// Cloud folders left out.
    pub cloud: u64,
    /// Folders not downloaded, left out.
    pub away: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    /// Earlier counts hold the workers.
    Waiting,
    /// As many counts as may run are running.
    Full,
    #[default]
    Counting,
    Done,
    Failed(String),
}

/// What the box shows about a folder's contents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shown {
    pub sum: Sum,
    pub state: State,
}

/// One count row: what it shows, and the room it is given.
pub struct CountRow {
    pub row: Row,
    pub room: Room,
}

/// The longest value a count row is expected to show. The box is that wide
/// from the start, and while the count goes (`hold`) the row is that high,
/// so that nothing moves as the numbers grow. A note has no room of its own
/// (`widest` is empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub widest: String,
    pub hold: bool,
}

/// Larger than any size shown here is likely to be.
const WIDEST_SIZE: u64 = 999_999_999_999;

fn size_label() -> &'static str {
    t("크기", "Size")
}

fn items_text(files: u64, folders: u64) -> String {
    crate::tr!(
        "파일 {} · 폴더 {}",
        "files {} · folders {}",
        grouped(files),
        grouped(folders)
    )
}

fn unreadable_text(n: u64) -> String {
    crate::tr!(
        "(읽지 못한 폴더 {}개)",
        "({} folders could not be read)",
        grouped(n)
    )
}

fn cloud_text(n: u64) -> String {
    crate::tr!(
        "(클라우드 폴더 {}개 제외)",
        "({} cloud folders skipped)",
        grouped(n)
    )
}

fn away_text(n: u64) -> String {
    crate::tr!(
        "(내려받지 않은 폴더 {}개 제외)",
        "({} folders not downloaded, skipped)",
        grouped(n)
    )
}

fn counting_text() -> &'static str {
    t("계산 중…", "counting…")
}

/// What there is to say once the count is over, each for a row of its own.
fn notes(c: &Shown) -> Vec<String> {
    let mut notes: Vec<String> = Vec::new();
    match &c.state {
        State::Counting => return notes,
        State::Waiting => notes.push(crate::du_view::stuck_text()),
        State::Full => notes.push(crate::du_view::full_text()),
        State::Failed(why) => {
            notes.push(crate::tr!("(읽지 못함: {why})", "(Could not read: {why})"));
        }
        State::Done => {}
    }
    if c.sum.unreadable > 0 {
        notes.push(unreadable_text(c.sum.unreadable));
    }
    if c.sum.other_fs {
        notes.push(t("(다른 파일 시스템 제외)", "(other file systems left out)").into());
    }
    if c.sum.cloud > 0 {
        notes.push(cloud_text(c.sum.cloud));
    }
    if c.sum.away > 0 {
        notes.push(away_text(c.sum.away));
    }
    notes
}

/// The rows for `c`, to stand after the kind.
pub fn rows(c: &Shown) -> Vec<CountRow> {
    let counting = c.state == State::Counting;
    // nothing was counted: no number to show
    let none = matches!(c.state, State::Waiting | State::Full | State::Failed(_));
    // (label, value, widest)
    let mut numbers = Vec::new();
    if let Some(n) = c.sum.bytes {
        numbers.push((size_label(), size_text(n), size_text(WIDEST_SIZE)));
    }
    if let Some(n) = c.sum.disk {
        let label = t("디스크 사용", "Size on disk");
        numbers.push((label, size_text(n), size_text(WIDEST_SIZE)));
    }
    if let Some((files, folders)) = c.sum.items {
        let widest = items_text(9_999_999, 999_999);
        numbers.push((t("항목", "Contents"), items_text(files, folders), widest));
    }
    // the last of them says that they still grow: the contents, or the one
    // size a server gives
    let last = numbers.len().saturating_sub(1);
    let going = format!(" · {}", counting_text());
    let mut out: Vec<CountRow> = numbers
        .into_iter()
        .enumerate()
        .map(|(i, (label, mut value, mut widest))| {
            if none {
                value = "-".into();
            }
            if i == last {
                // the width stays when the count is over
                widest.push_str(&going);
                if counting {
                    value.push_str(&going);
                }
            }
            CountRow {
                row: (label.to_string(), value),
                room: Room {
                    widest,
                    hold: counting,
                },
            }
        })
        .collect();
    out.extend(notes(c).into_iter().map(|note| CountRow {
        row: (String::new(), note),
        room: Room {
            widest: String::new(),
            hold: false,
        },
    }));
    out
}

/// A count in progress. Dropping it stops it; its thread is never joined (a
/// folder on a dead mount may hold it).
pub(crate) enum Running {
    Local {
        totals: Arc<Totals>,
        cancel: Arc<AtomicBool>,
        done: Receiver<Result<(), String>>,
        /// Alive as long as the thread is.
        live: Weak<()>,
    },
    /// Dropping the scan kills its `ssh`.
    Remote {
        scan: du::Scan,
        whole: Arc<Whole>,
        /// Size and errors of each child, as `du` told them.
        children: Vec<(u64, u32)>,
        root_errors: u32,
    },
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Running::Local { cancel, .. } = self {
            cancel.store(true, Relaxed);
        }
    }
}

fn unexpected() -> String {
    t("계산 중 오류가 남", "The count failed unexpectedly").to_string()
}

impl Running {
    /// Count `path` on a new thread, which holds `slot` while it lives.
    pub(crate) fn local(
        path: PathBuf,
        prepare: Arc<dyn Fn(&Path) -> PathBuf + Send + Sync>,
        counter: Counter,
        slot: impl Send + 'static,
    ) -> Result<Running, String> {
        let totals = Arc::new(Totals::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let (tot, flag) = (Arc::clone(&totals), Arc::clone(&cancel));
        let token = Arc::new(());
        let live = Arc::downgrade(&token);
        std::thread::Builder::new()
            .name("hdir-props-count".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // may look at the disk: a dead drive holds this thread
                    counter(&prepare(&path), &flag, &tot)
                }))
                .unwrap_or_else(|_| Err(unexpected()));
                // free before the answer: who sees it may start the next one
                drop((slot, token));
                let _ = tx.send(res);
            })
            .map_err(|e| crate::tr!("스레드를 만들 수 없음: {e}", "Cannot start a thread: {e}"))?;
        Ok(Running::Local {
            totals,
            cancel,
            done,
            live,
        })
    }

    /// Count `path` on the server of `session`, as the disk usage pane does.
    pub(crate) fn remote(session: Arc<RemoteSession>, path: PathBuf) -> Running {
        let (scan, whole) = crate::du_remote::spawn_whole(session, path);
        Running::Remote {
            scan,
            whole,
            children: Vec::new(),
            root_errors: 0,
        }
    }

    /// What is shown before anything is counted.
    pub(crate) fn nothing(remote: bool) -> Sum {
        if remote {
            // `du` gives one size and counts no entries
            Sum {
                disk: Some(0),
                ..Sum::default()
            }
        } else {
            Sum {
                bytes: Some(0),
                disk: du::ALLOCATED.then_some(0),
                items: Some((0, 0)),
                ..Sum::default()
            }
        }
    }

    /// The count so far, and its state.
    pub(crate) fn poll(&mut self) -> Shown {
        match self {
            Running::Local { totals, done, .. } => {
                // the end first: the numbers read after it are the last ones
                let state = match done.try_recv() {
                    Ok(Ok(())) => State::Done,
                    Ok(Err(e)) => State::Failed(e),
                    Err(TryRecvError::Empty) => State::Counting,
                    Err(TryRecvError::Disconnected) => State::Failed(unexpected()),
                };
                let sum = Sum {
                    bytes: Some(totals.bytes.load(Relaxed)),
                    disk: du::ALLOCATED.then(|| totals.disk.load(Relaxed)),
                    items: Some((totals.files.load(Relaxed), totals.folders.load(Relaxed))),
                    unreadable: totals.unreadable.load(Relaxed),
                    other_fs: totals.other_dev.load(Relaxed),
                    cloud: totals.cloud.load(Relaxed),
                    away: totals.away.load(Relaxed),
                };
                Shown { sum, state }
            }
            Running::Remote {
                scan,
                whole,
                children,
                root_errors,
            } => {
                let mut state = State::Counting;
                loop {
                    match scan.rx.try_recv() {
                        Ok(Msg::Listed(list)) => *children = vec![(0, 0); list.len()],
                        Ok(Msg::Size {
                            id, size, errors, ..
                        }) => {
                            if let Some(c) = children.get_mut(id) {
                                *c = (c.0.max(size), c.1.max(errors));
                            }
                        }
                        Ok(Msg::Unreadable(n)) => *root_errors = n,
                        // a server's folders are all counted
                        Ok(Msg::Skipped { .. }) => {}
                        Ok(Msg::End { error, .. }) => {
                            state = error.map_or(State::Done, State::Failed);
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            state = State::Failed(unexpected());
                            break;
                        }
                    }
                }
                let so_far = children.iter().map(|c| c.0).fold(0, u64::saturating_add);
                // `du`'s own line for the folder, printed last, holds all
                let size = whole.total().unwrap_or(so_far);
                // a `du` that lists folders only (BSD) is asked for lengths
                let lengths = whole.lengths();
                let sum = Sum {
                    bytes: lengths.then_some(size),
                    disk: (!lengths).then_some(size),
                    items: None,
                    unreadable: children.iter().map(|c| u64::from(c.1)).sum::<u64>()
                        + u64::from(*root_errors),
                    other_fs: false,
                    // the server's `du` leaves no cloud folder out
                    cloud: 0,
                    away: 0,
                };
                Shown { sum, state }
            }
        }
    }
}

/// `n` with a comma every three digits.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::du_view::{DuPane, MAX_LIVE, MAX_STUCK};
    use crate::i18n::{Lang, with_lang};
    use crate::props::{Facts, Job, Kind, Props};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use unicode_width::UnicodeWidthStr;

    fn props() -> Props {
        let mut p = Props::new();
        p.time_fmt = |_| "then".to_string();
        p
    }

    fn open(p: &mut Props, dir: &Path, kind: Kind) {
        let base = Facts {
            name: "d".into(),
            path: Some("/x/d".into()),
            kind,
            modified: Some(std::time::UNIX_EPOCH),
            ..Facts::default()
        };
        p.show_job(base, Some(Job::Local(dir.to_path_buf())));
    }

    fn wait(p: &mut Props, what: &str, done: impl Fn(&Props) -> bool) {
        let t = Instant::now();
        loop {
            p.tick();
            if done(p) {
                return;
            }
            assert!(t.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn state(p: &Props) -> Option<State> {
        p.open.as_ref()?.count.as_ref().map(|c| c.state.clone())
    }

    fn counted(p: &mut Props) {
        wait(p, "counted", |p| {
            state(p) == Some(State::Done) && !p.open.as_ref().unwrap().loading
        });
    }

    fn rows(p: &Props) -> Vec<(String, String)> {
        p.open.as_ref().unwrap().display_rows()
    }

    fn value(p: &Props, label: &str) -> Option<String> {
        rows(p)
            .into_iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v)
    }

    fn draw(p: &mut Props, w: u16, h: u16) -> Vec<String> {
        let theme = crate::theme::builtin("mdir").unwrap();
        let popup = p.open.as_mut().unwrap();
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::props_view::render(f, popup, &theme))
            .unwrap();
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
                row.trim_end().to_string()
            })
            .collect()
    }

    /// The values of the rows without a label: what the count has to say.
    fn notes(p: &Props) -> Vec<String> {
        rows(p)
            .into_iter()
            .filter(|(l, _)| l.is_empty())
            .map(|(_, v)| v)
            .collect()
    }

    /// Is there a box line with nothing in it?
    fn has_empty_row(screen: &[String]) -> bool {
        screen.iter().any(|r| {
            let inside = r.trim();
            inside.starts_with('│') && inside.chars().filter(|c| *c != ' ').all(|c| c == '│')
        })
    }

    fn line_of(screen: &[String], what: &str) -> usize {
        screen
            .iter()
            .position(|r| r.contains(what))
            .unwrap_or_else(|| panic!("{what} missing:\n{}", screen.join("\n")))
    }

    /// A counter the test drives: each message is what has been counted so
    /// far; the sender's end ends the count.
    type Steps = mpsc::Sender<(u64, u64, u64)>;

    fn stepped(p: &mut Props) -> (Steps, Arc<Mutex<Vec<PathBuf>>>) {
        let (tx, rx) = mpsc::channel::<(u64, u64, u64)>();
        let rx = Mutex::new(rx);
        let cancelled = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&cancelled);
        p.counter = Arc::new(move |path, cancel, totals| {
            let rx = rx.lock().unwrap();
            loop {
                match rx.recv_timeout(Duration::from_millis(2)) {
                    Ok((bytes, files, folders)) => {
                        totals.bytes.store(bytes, Relaxed);
                        totals.disk.store(bytes * 2, Relaxed);
                        totals.files.store(files, Relaxed);
                        totals.folders.store(folders, Relaxed);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Relaxed) => {
                        log.lock().unwrap().push(path.to_path_buf());
                        return Ok(());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                }
            }
        });
        (tx, cancelled)
    }

    /// A folder with two files and a folder, one file behind it.
    fn tree() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().canonicalize().unwrap().join("폴더 it's");
        fs::create_dir_all(d.join("sub dir")).unwrap();
        fs::write(d.join("a b"), vec![0; 1000]).unwrap();
        fs::write(d.join("한글"), vec![0; 500]).unwrap();
        // Windows allows no double quote in a name.
        let quoted = if cfg!(windows) { "'q'" } else { "\"q\"" };
        fs::write(d.join("sub dir").join(quoted), vec![0; 36]).unwrap();
        (t, d)
    }

    #[test]
    fn a_folder_shows_its_size_disk_usage_and_contents_after_the_type() {
        let (_t, d) = tree();
        for (lang, type_row, size, disk, items, want) in [
            (
                Lang::En,
                "Type",
                "Size",
                "Size on disk",
                "Contents",
                ("1.5K (1536 bytes)", "files 3 · folders 1"),
            ),
            (
                Lang::Ko,
                "종류",
                "크기",
                "디스크 사용",
                "항목",
                ("1.5K (1536 바이트)", "파일 3 · 폴더 1"),
            ),
        ] {
            with_lang(lang, || {
                let mut p = props();
                open(&mut p, &d, Kind::Dir);
                counted(&mut p);
                let labels: Vec<String> = rows(&p).into_iter().map(|(l, _)| l).collect();
                let at = labels.iter().position(|l| l == type_row).unwrap();
                assert!(notes(&p).is_empty(), "nothing to add: {labels:?}");
                if crate::du::ALLOCATED {
                    assert_eq!(&labels[at + 1..at + 4], [size, disk, items], "{labels:?}");
                    assert!(value(&p, disk).unwrap().contains('('));
                } else {
                    assert_eq!(&labels[at + 1..at + 3], [size, items], "{labels:?}");
                }
                assert_eq!(value(&p, size).as_deref(), Some(want.0));
                assert_eq!(value(&p, items).as_deref(), Some(want.1));
            });
        }
    }

    #[test]
    fn an_empty_folder_counts_to_nothing() {
        let t = tempfile::tempdir().unwrap();
        with_lang(Lang::En, || {
            let mut p = props();
            open(&mut p, t.path(), Kind::Dir);
            counted(&mut p);
            assert_eq!(value(&p, "Size").as_deref(), Some("0 bytes"));
            assert_eq!(
                value(&p, "Contents").as_deref(),
                Some("files 0 · folders 0")
            );
        });
    }

    #[test]
    fn counts_have_separators_and_notes_say_what_was_left_out() {
        with_lang(Lang::Ko, || {
            let mut p = props();
            p.counter = Arc::new(|_, _, t| {
                t.files.store(1_234_567, Relaxed);
                t.folders.store(56, Relaxed);
                t.unreadable.store(2, Relaxed);
                t.other_dev.store(true, Relaxed);
                Ok(())
            });
            open(&mut p, Path::new("/nonexistent"), Kind::Dir);
            wait(&mut p, "done", |p| state(p) == Some(State::Done));
            assert_eq!(
                value(&p, "항목").as_deref(),
                Some("파일 1,234,567 · 폴더 56")
            );
            assert_eq!(
                notes(&p),
                ["(읽지 못한 폴더 2개)", "(다른 파일 시스템 제외)"]
            );
        });
    }

    #[test]
    fn folders_left_out_are_named_under_the_contents() {
        for (lang, want) in [
            (
                Lang::Ko,
                ["(클라우드 폴더 2개 제외)", "(내려받지 않은 폴더 1개 제외)"],
            ),
            (
                Lang::En,
                [
                    "(2 cloud folders skipped)",
                    "(1 folders not downloaded, skipped)",
                ],
            ),
        ] {
            with_lang(lang, || {
                let mut p = props();
                p.counter = Arc::new(|_, _, t| {
                    t.cloud.store(2, Relaxed);
                    t.away.store(1, Relaxed);
                    Ok(())
                });
                open(&mut p, Path::new("/nonexistent"), Kind::Dir);
                wait(&mut p, "done", |p| state(p) == Some(State::Done));
                assert_eq!(notes(&p), want);
            });
        }
    }

    /// A counter that waits to be let go, then has two things to say.
    fn held_with_notes(p: &mut Props) -> mpsc::Sender<()> {
        let (go, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        p.collector = Arc::new(|_| Err("no".into()));
        p.counter = Arc::new(move |_, _, t| {
            t.unreadable.store(12, Relaxed);
            t.cloud.store(3, Relaxed);
            let _ = held.lock().unwrap().recv();
            Ok(())
        });
        go
    }

    #[test]
    fn notes_wait_for_the_end_and_then_move_only_what_is_below() {
        for (lang, kind, modified) in [(Lang::Ko, "종류", "수정"), (Lang::En, "Type", "Modified")]
        {
            with_lang(lang, || {
                let mut p = props();
                let go = held_with_notes(&mut p);
                open(&mut p, Path::new("/nonexistent"), Kind::Dir);
                wait(&mut p, "facts", |p| !p.open.as_ref().unwrap().loading);
                wait(&mut p, "told", |p| {
                    p.open.as_ref().unwrap().count.as_ref().unwrap().sum.cloud == 3
                });
                assert!(notes(&p).is_empty(), "not while counting");
                let before = draw(&mut p, 100, 30);
                assert!(!has_empty_row(&before), "{before:#?}");
                drop(go);
                wait(&mut p, "done", |p| state(p) == Some(State::Done));
                let after = draw(&mut p, 100, 30);
                assert_eq!(notes(&p).len(), 2);
                assert!(!has_empty_row(&after), "{after:#?}");
                // two rows more below the contents, the box as wide as it was
                let gap = |s: &[String]| line_of(s, modified) - line_of(s, kind);
                assert_eq!(gap(&after), gap(&before) + 2, "{after:#?}");
                let width = |s: &[String]| s[line_of(s, "┌")].trim().width();
                assert_eq!(width(&after), width(&before));
            });
        }
    }

    #[test]
    fn a_box_scrolled_past_the_count_keeps_its_top_line_when_notes_appear() {
        with_lang(Lang::En, || {
            let mut p = props();
            let go = held_with_notes(&mut p);
            open(&mut p, Path::new("/nonexistent"), Kind::Dir);
            wait(&mut p, "facts", |p| !p.open.as_ref().unwrap().loading);
            draw(&mut p, 80, 4);
            p.open.as_mut().unwrap().scroll = usize::MAX;
            let before = draw(&mut p, 80, 4);
            assert!(before[1].contains("Modified"), "{before:#?}");
            drop(go);
            wait(&mut p, "done", |p| state(p) == Some(State::Done));
            let after = draw(&mut p, 80, 4);
            assert_eq!(after[1], before[1], "{after:#?}");
        });
    }

    #[test]
    fn a_folder_that_cannot_be_counted_says_why() {
        with_lang(Lang::En, || {
            let mut p = props();
            p.counter = Arc::new(|_, _, _| Err("Permission denied".into()));
            open(&mut p, Path::new("/nonexistent"), Kind::Dir);
            wait(&mut p, "failed", |p| {
                matches!(state(p), Some(State::Failed(_)))
            });
            assert_eq!(value(&p, "Size").as_deref(), Some("-"));
            assert_eq!(
                value(&p, "").as_deref(),
                Some("(Could not read: Permission denied)")
            );
        });
    }

    #[test]
    fn a_file_and_a_link_have_no_count_rows() {
        let (_t, d) = tree();
        with_lang(Lang::En, || {
            for kind in [Kind::File, Kind::Symlink] {
                let mut p = props();
                open(&mut p, &d, kind);
                assert!(p.open.as_ref().unwrap().count.is_none(), "{kind:?}");
                assert_eq!(p.counting_workers(), 0);
                assert!(value(&p, "Contents").is_none());
            }
        });
    }

    #[test]
    fn an_entry_that_turns_out_to_be_no_folder_drops_the_count() {
        with_lang(Lang::En, || {
            let mut p = props();
            let (_tx, _) = stepped(&mut p);
            p.collector = Arc::new(|_| {
                Ok(Facts {
                    name: "now a file".into(),
                    kind: Kind::File,
                    size: Some(7),
                    ..Facts::default()
                })
            });
            open(&mut p, Path::new("/nonexistent"), Kind::Dir);
            wait(&mut p, "read", |p| !p.open.as_ref().unwrap().loading);
            assert_eq!(value(&p, "Size").as_deref(), Some("7 bytes"));
            assert!(value(&p, "Contents").is_none());
            wait(&mut p, "stopped", |p| p.counting_workers() == 0);
        });
    }

    #[test]
    fn numbers_grow_while_counting_and_no_row_moves() {
        with_lang(Lang::En, || {
            for (w, h) in [(80, 30), (40, 30)] {
                let mut p = props();
                p.collector = Arc::new(|_| Err("no".into()));
                let (tx, _) = stepped(&mut p);
                open(&mut p, Path::new("/nonexistent"), Kind::Dir);
                wait(&mut p, "facts", |p| !p.open.as_ref().unwrap().loading);
                let first = draw(&mut p, w, h);
                let contents = value(&p, "Contents").unwrap();
                assert!(contents.ends_with(" · counting…"), "{contents}");
                assert!(notes(&p).is_empty(), "nothing below it");
                let marks = ["Type", "Size", "Contents", "Modified", "└"];
                let at: Vec<usize> = marks.iter().map(|m| line_of(&first, m)).collect();
                for step in [(10, 1, 0), (5_000_000_000, 123_456, 7_890)] {
                    tx.send(step).unwrap();
                    wait(&mut p, "grown", |p| {
                        value(p, "Contents")
                            .is_some_and(|v| v.starts_with(&format!("files {}", grouped(step.1))))
                    });
                    let now = draw(&mut p, w, h);
                    let now_at: Vec<usize> = marks.iter().map(|m| line_of(&now, m)).collect();
                    assert_eq!(now_at, at, "{w}x{h}\n{}", now.join("\n"));
                }
                drop(tx);
                counted_no_facts(&mut p);
                let done = draw(&mut p, w, h);
                assert!(!done.join("\n").contains("counting"), "{done:#?}");
                assert!(!has_empty_row(&done), "{w}x{h}\n{}", done.join("\n"));
            }
        });
    }

    fn counted_no_facts(p: &mut Props) {
        wait(p, "counted", |p| state(p) == Some(State::Done));
    }

    #[test]
    fn scrolling_keeps_its_place_while_the_numbers_change() {
        with_lang(Lang::En, || {
            let mut p = props();
            p.collector = Arc::new(|_| Err("no".into()));
            let (tx, _) = stepped(&mut p);
            open(&mut p, Path::new("/nonexistent"), Kind::Dir);
            wait(&mut p, "facts", |p| !p.open.as_ref().unwrap().loading);
            draw(&mut p, 60, 7);
            p.open.as_mut().unwrap().scroll = 2;
            tx.send((9, 9, 9)).unwrap();
            wait(&mut p, "grown", |p| {
                value(p, "Contents").is_some_and(|v| v.starts_with("files 9"))
            });
            draw(&mut p, 60, 7);
            assert_eq!(p.open.as_ref().unwrap().scroll, 2);
        });
    }

    #[test]
    fn a_narrow_box_shows_the_counts_inside_the_screen() {
        let (_t, d) = tree();
        for lang in [Lang::Ko, Lang::En] {
            with_lang(lang, || {
                let mut p = props();
                open(&mut p, &d, Kind::Dir);
                counted(&mut p);
                for (w, h) in [(40, 24), (30, 24), (12, 6), (1, 1)] {
                    let screen = draw(&mut p, w, h);
                    assert!(screen.iter().all(|r| r.width() <= usize::from(w)));
                }
                let screen = draw(&mut p, 40, 24).join("\n");
                assert!(screen.contains('3'), "{screen}");
            });
        }
    }

    #[test]
    fn a_box_opened_again_and_again_starts_no_more_counts_than_the_cap() {
        for (lang, want) in [
            (
                Lang::Ko,
                "끝나지 않은 계산이 너무 많음 (응답 없는 드라이브일 수 있음)",
            ),
            (
                Lang::En,
                "too many counts are still running (a drive may not be answering)",
            ),
        ] {
            with_lang(lang, || {
                let (release, held) = mpsc::channel::<()>();
                let held = Mutex::new(held);
                let mut p = props();
                // only just cancelled: not stuck yet
                p.stuck_after = Duration::from_secs(3600);
                p.counter = Arc::new(move |path, _, _| {
                    if path.starts_with("/dead") {
                        let _ = held.lock().unwrap().recv();
                    }
                    Ok(())
                });
                for i in 0..10 {
                    open(&mut p, Path::new(&format!("/dead/{i}")), Kind::Dir);
                    p.close();
                }
                open(&mut p, Path::new("/fine"), Kind::Dir);
                assert_eq!(p.counting_workers(), MAX_LIVE, "no more threads");
                assert_eq!(state(&p), Some(State::Full));
                assert_eq!(notes(&p), [want]);
                // the disk usage pane shares the cap
                assert!(p.count_threads.full());
                drop(release);
                wait(&mut p, "the waiting count runs", |p| {
                    state(p) == Some(State::Done)
                });
            });
        }
    }

    #[test]
    fn a_waiting_box_says_what_it_waits_for_now() {
        with_lang(Lang::En, || {
            let (ends, held): (Vec<_>, Vec<_>) =
                (0..MAX_STUCK).map(|_| mpsc::channel::<()>()).unzip();
            let held: Vec<_> = held.into_iter().map(Mutex::new).collect();
            let mut p = props();
            p.stuck_after = Duration::ZERO;
            p.counter = Arc::new(move |path, _, _| {
                if let Some(i) = (0..MAX_STUCK).find(|i| path.ends_with(format!("{i}"))) {
                    let _ = held[i].lock().unwrap().recv();
                }
                Ok(())
            });
            for i in 0..MAX_STUCK {
                open(&mut p, Path::new(&format!("/dead/{i}")), Kind::Dir);
            }
            open(&mut p, Path::new("/fine"), Kind::Dir);
            // the box's own reads are over: what changes next is the count
            wait(&mut p, "facts", |p| {
                let open = p.open.as_ref().unwrap();
                !open.loading && open.pending.is_none() && p.live_workers() == 0
            });
            assert_eq!(state(&p), Some(State::Waiting));
            // others take the room, then one stuck count ends
            let others: Vec<_> = (0..MAX_LIVE).map(|_| Arc::new(())).collect();
            for token in &others {
                p.count_threads.add(Arc::downgrade(token));
            }
            let mut ends = ends.into_iter();
            drop(ends.next());
            let t = Instant::now();
            while !p.tick() {
                assert!(t.elapsed() < Duration::from_secs(30), "no change");
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(state(&p), Some(State::Full));
            assert_eq!(
                notes(&p),
                ["too many counts are still running (a drive may not be answering)"]
            );
            assert!(!p.tick(), "nothing new to draw");
        });
    }

    #[test]
    fn disk_usage_scans_make_the_box_wait() {
        let mut p = props();
        p.counter = Arc::new(|_, _, _| Ok(()));
        let held = Mutex::new(Vec::new());
        let panes: Vec<_> = (0..MAX_LIVE)
            .map(|_| {
                DuPane::open_with("/dead".into(), p.count_threads.clone(), |_| {
                    let token = Arc::new(());
                    let (_tx, rx) = crate::du::channel();
                    let scan = crate::du::Scan::detached(rx).held_by(&token);
                    held.lock().unwrap().push(token);
                    scan
                })
            })
            .collect();
        open(&mut p, Path::new("/fine"), Kind::Dir);
        assert_eq!(state(&p), Some(State::Full));
        assert_eq!(p.counting_workers(), 0);
        held.lock().unwrap().clear();
        wait(&mut p, "counted", |p| state(p) == Some(State::Done));
        drop(panes);
    }

    #[test]
    fn the_path_of_a_count_is_made_on_the_counting_thread() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let got = Arc::new(Mutex::new(Vec::new()));
        let mut p = props();
        let log = Arc::clone(&asked);
        p.count_path = Arc::new(move |path| {
            log.lock().unwrap().push(std::thread::current().id());
            path.join("made")
        });
        let log = Arc::clone(&got);
        p.counter = Arc::new(move |path, _, _| {
            log.lock().unwrap().push(path.to_path_buf());
            Ok(())
        });
        open(&mut p, Path::new("/d"), Kind::Dir);
        wait(&mut p, "counted", |p| state(p) == Some(State::Done));
        assert_eq!(*got.lock().unwrap(), [Path::new("/d").join("made")]);
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_ne!(asked[0], std::thread::current().id());
    }

    #[test]
    fn closing_the_box_or_opening_another_entry_stops_the_count() {
        for close in [true, false] {
            let mut p = props();
            let (_tx, cancelled) = stepped(&mut p);
            open(&mut p, Path::new("/first"), Kind::Dir);
            assert_eq!(p.counting_workers(), 1);
            if close {
                p.close();
            } else {
                open(&mut p, Path::new("/a file"), Kind::File);
            }
            wait(&mut p, "stopped", |p| p.counting_workers() == 0);
            assert_eq!(*cancelled.lock().unwrap(), [PathBuf::from("/first")]);
            assert!(p.open.as_ref().is_none_or(|o| o.count.is_none()));
        }
    }

    #[test]
    fn a_count_only_just_cancelled_does_not_hold_the_next_one() {
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let mut p = props();
        p.stuck_after = Duration::from_secs(3600);
        p.counter = Arc::new(move |path, _, _| {
            if path.starts_with("/slow") {
                let _ = held.lock().unwrap().recv();
            }
            Ok(())
        });
        // as many as would be refused, were they stuck
        for i in 0..MAX_STUCK {
            open(&mut p, Path::new(&format!("/slow/{i}")), Kind::Dir);
        }
        // the last of them may still wait for the counter's lock: that is as good
        open(&mut p, Path::new("/fine"), Kind::Dir);
        assert_eq!(state(&p), Some(State::Counting), "not refused");
        wait(&mut p, "counted", |p| state(p) == Some(State::Done));
        drop(release);
    }

    #[test]
    fn a_count_that_never_answers_does_not_hold_the_box_or_the_next_one() {
        with_lang(Lang::En, || {
            let (release, held) = mpsc::channel::<()>();
            let held = Mutex::new(held);
            let held = Arc::new(held);
            let mut p = props();
            p.collector = Arc::new(|_| {
                Ok(Facts {
                    name: "read".into(),
                    kind: Kind::Dir,
                    ..Facts::default()
                })
            });
            // a cancelled count that still runs is stuck at once
            p.stuck_after = Duration::ZERO;
            // counters that ignore the cancel flag, as a dead mount would
            p.counter = Arc::new(move |path, _, _| {
                if path.starts_with("/dead") {
                    let _ = held.lock().unwrap().recv();
                }
                Ok(())
            });
            let dead = (0..MAX_STUCK).map(|i| format!("/dead/{i}"));
            for dir in dead.chain(["/fine".to_string()]) {
                open(&mut p, Path::new(&dir), Kind::Dir);
                wait(&mut p, "the ordinary facts", |p| {
                    value(p, "Name").as_deref() == Some("read")
                });
            }
            assert_eq!(p.counting_workers(), MAX_STUCK, "no more threads");
            assert_eq!(state(&p), Some(State::Waiting));
            assert_eq!(value(&p, "Size").as_deref(), Some("-"));
            assert_eq!(
                value(&p, "").as_deref(),
                Some("an earlier count is stuck (a folder that does not answer?)")
            );
            drop(release);
            wait(&mut p, "the waiting count runs", |p| {
                state(p) == Some(State::Done)
            });
        });
    }

    mod remote {
        use super::*;
        use crate::testutil::{FakeChild, FakeStreamCmd};

        /// The box on a folder of a fake server, its `du` not yet answering.
        fn on_server() -> (Arc<FakeStreamCmd>, Props, FakeChild) {
            let cmd = FakeStreamCmd::new();
            *cmd.run_out.lock().unwrap() =
                b"d\t4096\t1.0\t755\t\tsub dir\0f\t10\t1.0\t644\t\tfile\0".to_vec();
            let child = cmd.child();
            let mut p = props();
            p.remote_collector = Arc::new(|_, _| Err("no".into()));
            let base = Facts {
                name: "it's".into(),
                kind: Kind::Dir,
                ..Facts::default()
            };
            p.show_job(base, Some(Job::Remote(cmd.session(), "/srv/it's".into())));
            (cmd, p, child)
        }

        #[test]
        fn a_server_folder_shows_what_du_counts_and_ends_with_its_total() {
            with_lang(Lang::En, || {
                let (_cmd, mut p, child) = on_server();
                assert_eq!(
                    value(&p, "Size on disk").as_deref(),
                    Some("0 bytes · counting…"),
                    "no contents row: the size says it"
                );
                assert!(value(&p, "Contents").is_none(), "du counts no entries");
                assert_eq!(p.counting_workers(), 0, "no local count slot");
                child.stdout(b"hdir-du:0\n4\t/srv/it's/sub dir\0");
                wait(&mut p, "grown", |p| {
                    value(p, "Size on disk").is_some_and(|v| v.starts_with("4.0K"))
                });
                assert_eq!(state(&p), Some(State::Counting));
                child.stderr(b"du: cannot read directory '/srv/it'\\''s/sub dir/x': denied\n");
                child.stdout(b"1\t/srv/it's/file\x0012\t/srv/it's\0");
                child.end(Some(0));
                wait(&mut p, "done", |p| state(p) == Some(State::Done));
                assert_eq!(
                    value(&p, "Size on disk").as_deref(),
                    Some("12.0K (12288 bytes)")
                );
                assert!(value(&p, "Size").is_none());
                assert_eq!(
                    value(&p, "").as_deref(),
                    Some("(1 folders could not be read)")
                );
            });
        }

        #[test]
        fn a_server_whose_du_lists_folders_only_shows_the_size_alone() {
            with_lang(Lang::En, || {
                let (_cmd, mut p, child) = on_server();
                child.stdout(b"hdir-du:2\n4\t/srv/it's/sub dir\n8\t/srv/it's\n");
                child.end(Some(0));
                wait(&mut p, "done", |p| state(p) == Some(State::Done));
                assert_eq!(value(&p, "Size").as_deref(), Some("8.0K (8192 bytes)"));
                assert!(value(&p, "Size on disk").is_none());
            });
        }

        #[test]
        fn closing_the_box_kills_the_du_on_the_server() {
            let (cmd, mut p, child) = on_server();
            wait(&mut p, "du started", |_| {
                !cmd.argvs.lock().unwrap().is_empty()
            });
            p.close();
            child.wait_killed();
        }
    }

    #[test]
    fn a_folder_the_listing_calls_away_is_not_opened_to_count_it() {
        let count = counter_asking(|_| Some(Default::default()));
        // (any look at it would fail with another reason)
        let got = count(
            Path::new("no-such"),
            &AtomicBool::new(false),
            &Totals::default(),
        );
        assert_eq!(got, Err(crate::du::not_counted()));
    }
}
