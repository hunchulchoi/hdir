//! Terminal setup/teardown helpers.
//!
//! The raw operations sit behind `TermOps` so the failure and recovery paths
//! can be tested with a recording fake.

use std::io::{self, Stdout};

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::crossterm::cursor::{Hide, Show};
use ratatui::crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode, supports_keyboard_enhancement,
};

/// Whether to ask the terminal for key release and modifier-only events:
/// the config allows it, `HDIR_NO_KEYBOARD_ENHANCEMENT` is not set (to
/// anything but empty or `0`) and the terminal can.
pub fn keys_wanted(config: bool, env: Option<&str>, supported: bool) -> bool {
    let env_off = env.is_some_and(|v| !v.is_empty() && v != "0");
    config && !env_off && supported
}

/// What is asked of the terminal: Escape and modified keys as unambiguous
/// codes, key repeat and release events, the shifted character of a key
/// (so Shift+1 stays `!`), and every key as a code (modifiers alone too).
const KEY_FLAGS: KeyboardEnhancementFlags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
    .union(KeyboardEnhancementFlags::REPORT_EVENT_TYPES)
    .union(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS)
    .union(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES);

fn write_push(w: &mut impl io::Write, on: bool) -> io::Result<()> {
    if on {
        execute!(w, PushKeyboardEnhancementFlags(KEY_FLAGS))?;
    }
    Ok(())
}

fn write_pop(w: &mut impl io::Write, pushed: bool) -> io::Result<()> {
    if pushed {
        execute!(w, PopKeyboardEnhancementFlags)?;
    }
    Ok(())
}

/// The config's say on the key reporting (set once, before `init`).
static KEYS_CONFIG: AtomicBool = AtomicBool::new(true);
/// A push is on the terminal's stack: the pop is ours to do.
static KEYS_PUSHED: AtomicBool = AtomicBool::new(false);
/// Whether the terminal can report the keys; asked once.
static KEYS_SUPPORTED: OnceLock<bool> = OnceLock::new();

/// Set what the config says on the key reporting (`[ui] keyboard_enhancement`).
pub fn set_keyboard_enhancement(config: bool) {
    KEYS_CONFIG.store(config, Ordering::SeqCst);
}

fn keys_supported() -> bool {
    *KEYS_SUPPORTED.get_or_init(|| supports_keyboard_enhancement().unwrap_or(false))
}

/// Raw terminal steps. Each one is a single side effect.
trait TermOps {
    fn enable_raw(&mut self) -> io::Result<()>;
    fn disable_raw(&mut self) -> io::Result<()>;
    /// Enter the alternate screen and hide the cursor.
    fn enter_screen(&mut self) -> io::Result<()>;
    /// Leave the alternate screen and show the cursor.
    fn leave_screen(&mut self) -> io::Result<()>;
    fn clear_all(&mut self) -> io::Result<()>;
    /// Ask for key release and modifier-only events, when wanted and the
    /// terminal can. Best effort.
    fn push_keys(&mut self) -> io::Result<()>;
    /// Give the key reporting back (only if it was asked for).
    fn pop_keys(&mut self) -> io::Result<()>;
}

/// The real terminal on stdout.
struct CrosstermOps;

impl TermOps for CrosstermOps {
    fn enable_raw(&mut self) -> io::Result<()> {
        enable_raw_mode()
    }
    fn disable_raw(&mut self) -> io::Result<()> {
        disable_raw_mode()
    }
    fn enter_screen(&mut self) -> io::Result<()> {
        execute!(io::stdout(), EnterAlternateScreen, Hide)
    }
    fn leave_screen(&mut self) -> io::Result<()> {
        execute!(io::stdout(), LeaveAlternateScreen, Show)
    }
    fn clear_all(&mut self) -> io::Result<()> {
        execute!(io::stdout(), Clear(ClearType::All))
    }
    fn push_keys(&mut self) -> io::Result<()> {
        let config = KEYS_CONFIG.load(Ordering::SeqCst);
        let env = std::env::var("HDIR_NO_KEYBOARD_ENHANCEMENT").ok();
        // the terminal is only asked when the config and the env allow it
        let wanted = keys_wanted(config, env.as_deref(), true) && keys_supported();
        if wanted && !KEYS_PUSHED.swap(true, Ordering::SeqCst) {
            write_push(&mut io::stdout(), true)?;
        }
        Ok(())
    }
    fn pop_keys(&mut self) -> io::Result<()> {
        write_pop(&mut io::stdout(), KEYS_PUSHED.swap(false, Ordering::SeqCst))
    }
}

fn restore_with(ops: &mut impl TermOps) -> io::Result<()> {
    // before leaving the alternate screen: each screen has its own key mode
    let _ = ops.pop_keys();
    let _ = ops.disable_raw();
    ops.leave_screen()
}

/// Enter raw mode and the alternate screen, then build the terminal. Anything
/// already entered is undone if a later step fails.
fn init_with<O: TermOps, T>(ops: &mut O, make: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    ops.enable_raw()?;
    if let Err(e) = ops.enter_screen() {
        let _ = restore_with(ops);
        return Err(e);
    }
    let _ = ops.push_keys();
    make().inspect_err(|_| {
        let _ = restore_with(ops);
    })
}

/// Enter raw mode and the alternate screen, hide the cursor.
pub fn init() -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
    init_with(&mut CrosstermOps, || {
        Terminal::new(CrosstermBackend::new(io::stdout()))
    })
}

/// Leave the alternate screen, show the cursor, disable raw mode.
///
/// Idempotent: safe to call repeatedly or without a prior `init`. Raw-mode
/// disable failures (e.g. no tty) are ignored as this is best-effort cleanup.
pub fn restore() -> io::Result<()> {
    restore_with(&mut CrosstermOps)
}

/// Run `restore` first, then `previous`.
fn run_hook(restore: impl FnOnce(), previous: impl FnOnce()) {
    restore();
    previous();
}

/// Does a panic on thread `current` end the app's screen? Only the UI
/// thread's does. A worker's panic (a walker thread of a search, a folder
/// read, a connect...) must not restore the terminal while the app keeps
/// running, and the default hook would print over the UI. Some workers are
/// joined and shown by the app (a search is `Failed`); the others leave only
/// the note kept here, printed once the screen is back (see
/// [`report_worker_panics`]).
pub fn panic_ends_screen(ui: std::thread::ThreadId, current: std::thread::ThreadId) -> bool {
    ui == current
}

/// Panics of worker threads kept at most.
const KEEP: usize = 20;
/// Longest message kept, in chars.
const MESSAGE_CHARS: usize = 200;

/// A panic of a worker thread: who, where, what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerPanic {
    pub thread: String,
    pub location: String,
    pub message: String,
}

/// The first [`KEEP`] worker panics, and how many came after.
#[derive(Debug, Default)]
pub struct PanicLog {
    kept: Vec<WorkerPanic>,
    more: usize,
}

static LOG: std::sync::Mutex<PanicLog> = std::sync::Mutex::new(PanicLog {
    kept: Vec::new(),
    more: 0,
});

/// One line of text: control characters (and so a newline, an escape) become
/// spaces, and it is cut to [`MESSAGE_CHARS`].
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MESSAGE_CHARS)
        .collect()
}

/// Keep a worker's panic (never panics itself: a poisoned lock is used as
/// it is).
fn note_panic(log: &std::sync::Mutex<PanicLog>, thread: &str, location: &str, message: &str) {
    let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
    if log.kept.len() < KEEP {
        log.kept.push(WorkerPanic {
            thread: one_line(thread),
            location: one_line(location),
            message: one_line(message),
        });
    } else {
        log.more = log.more.saturating_add(1);
    }
}

/// The lines to print for a log (none when it is empty).
fn report_lines(log: &std::sync::Mutex<PanicLog>) -> Vec<String> {
    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<String> = log
        .kept
        .iter()
        .map(|p| {
            format!(
                "hdir: thread '{}' panicked at {}: {}",
                p.thread, p.location, p.message
            )
        })
        .collect();
    if log.more > 0 {
        out.push(format!("hdir: ... and {} more worker panics", log.more));
    }
    out
}

/// What the panic hook does: a panic on the UI thread restores the terminal,
/// then lets the previous hook print; a panic anywhere else only has
/// `record` called (no restore, no print).
fn hook_body(
    ui: std::thread::ThreadId,
    current: std::thread::ThreadId,
    record: impl FnOnce(),
    restore: impl FnOnce(),
    previous: impl FnOnce(),
) {
    if panic_ends_screen(ui, current) {
        run_hook(restore, previous);
    } else {
        record();
    }
}

/// Print the worker panics kept by the hook to stderr. Call it once the
/// terminal is restored.
pub fn report_worker_panics() {
    for line in report_lines(&LOG) {
        eprintln!("{line}");
    }
}

fn payload_text(info: &std::panic::PanicHookInfo<'_>) -> String {
    let p = info.payload();
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".to_string())
}

/// Install a panic hook that restores the terminal before the previous hook
/// runs, for a panic on the calling thread (the UI thread). A panic on any
/// other thread touches neither the terminal nor the screen; it is kept for
/// [`report_worker_panics`].
pub fn install_panic_hook() {
    let ui = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        hook_body(
            ui,
            std::thread::current().id(),
            || {
                let me = std::thread::current();
                let place = info
                    .location()
                    .map_or_else(|| "?".to_string(), |l| l.to_string());
                note_panic(&LOG, me.name().unwrap_or("?"), &place, &payload_text(info));
            },
            || {
                let _ = restore();
            },
            || previous(info),
        );
    }));
}

/// Re-enter raw mode and the alternate screen, then rebuild the terminal.
/// On failure the terminal is put back to cooked mode.
fn reenter_with<O: TermOps, T>(ops: &mut O, make: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let entered = ops
        .enable_raw()
        .and_then(|_| ops.enter_screen())
        .and_then(|_| {
            let _ = ops.push_keys();
            ops.clear_all()
        });
    if let Err(e) = entered {
        let _ = restore_with(ops);
        return Err(e);
    }
    make().inspect_err(|_| {
        let _ = restore_with(ops);
    })
}

/// Leave the TUI, run `f`, then re-enter. `f` always runs in cooked mode.
fn suspend_with<O: TermOps, T, R>(
    ops: &mut O,
    f: impl FnOnce() -> R,
    make: impl FnOnce() -> io::Result<T>,
) -> io::Result<(R, T)> {
    restore_with(ops)?;
    let result = f();
    let fresh = reenter_with(ops, make)?;
    Ok((result, fresh))
}

/// Temporarily leave the TUI, run `f` (e.g. `$EDITOR`), then re-enter and clear.
pub fn suspend<T>(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    f: impl FnOnce() -> T,
) -> io::Result<T> {
    let (result, fresh) = suspend_with(&mut CrosstermOps, f, || {
        Terminal::new(CrosstermBackend::new(io::stdout()))
    })?;
    reenter(terminal, || Ok::<_, io::Error>(fresh))?;
    Ok(result)
}

/// Replace `terminal` with a freshly built one so the next draw repaints
/// everything.
///
/// `Terminal::clear` asks the terminal for the cursor position (DSR) and fails
/// when the answer doesn't arrive in time (slow ssh links, tmux, `script`),
/// which would leave the app unable to return to the TUI. A fullscreen
/// `Terminal::new` only reads the size, so rebuilding avoids that query.
fn reenter<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    make: impl FnOnce() -> Result<Terminal<B>, B::Error>,
) -> Result<(), B::Error> {
    *terminal = make()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use std::cell::RefCell;
    use std::rc::Rc;

    type Log = Rc<RefCell<Vec<&'static str>>>;

    /// A backend that fails any cursor-position query, like a terminal that
    /// never answers the DSR request (slow ssh, tmux, `script`).
    struct NoCursorQuery(TestBackend);

    impl Backend for NoCursorQuery {
        type Error = io::Error;
        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.0.draw(content).map_err(io::Error::other)
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            self.0.hide_cursor().map_err(io::Error::other)
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            self.0.show_cursor().map_err(io::Error::other)
        }
        fn get_cursor_position(&mut self) -> io::Result<Position> {
            Err(io::Error::other("cursor position could not be read"))
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> io::Result<()> {
            self.0.set_cursor_position(p).map_err(io::Error::other)
        }
        fn clear(&mut self) -> io::Result<()> {
            self.0.clear().map_err(io::Error::other)
        }
        fn clear_region(&mut self, t: ClearType) -> io::Result<()> {
            self.0.clear_region(t).map_err(io::Error::other)
        }
        fn size(&self) -> io::Result<Size> {
            self.0.size().map_err(io::Error::other)
        }
        fn window_size(&mut self) -> io::Result<WindowSize> {
            self.0.window_size().map_err(io::Error::other)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.flush().map_err(io::Error::other)
        }
    }

    /// Records every step; fails the step named in `fail_at`.
    struct Fake {
        log: Log,
        fail_at: Option<&'static str>,
    }

    impl Fake {
        fn new(fail_at: Option<&'static str>) -> (Self, Log) {
            let log = Log::default();
            (
                Fake {
                    log: log.clone(),
                    fail_at,
                },
                log,
            )
        }
        fn step(&mut self, name: &'static str) -> io::Result<()> {
            self.log.borrow_mut().push(name);
            if self.fail_at == Some(name) {
                Err(io::Error::other(name))
            } else {
                Ok(())
            }
        }
    }

    impl TermOps for Fake {
        fn enable_raw(&mut self) -> io::Result<()> {
            self.step("enable_raw")
        }
        fn disable_raw(&mut self) -> io::Result<()> {
            self.step("disable_raw")
        }
        fn enter_screen(&mut self) -> io::Result<()> {
            self.step("enter_screen")
        }
        fn leave_screen(&mut self) -> io::Result<()> {
            self.step("leave_screen")
        }
        fn clear_all(&mut self) -> io::Result<()> {
            self.step("clear_all")
        }
        fn push_keys(&mut self) -> io::Result<()> {
            self.step("push_keys")
        }
        fn pop_keys(&mut self) -> io::Result<()> {
            self.step("pop_keys")
        }
    }

    #[test]
    fn reenter_never_queries_the_cursor_position() {
        let mut terminal = Terminal::new(NoCursorQuery(TestBackend::new(20, 4))).unwrap();
        reenter(&mut terminal, || {
            Terminal::new(NoCursorQuery(TestBackend::new(20, 4)))
        })
        .unwrap();
        terminal.draw(|f| f.render_widget("ok", f.area())).unwrap();
    }

    #[test]
    fn restore_is_idempotent_without_init() {
        assert!(restore().is_ok());
        assert!(restore().is_ok());
    }

    #[test]
    fn init_success_enters_raw_then_screen_then_builds() {
        let (mut ops, log) = Fake::new(None);
        let log2 = log.clone();
        let v = init_with(&mut ops, || {
            log2.borrow_mut().push("make");
            Ok(1)
        })
        .unwrap();
        assert_eq!(v, 1);
        assert_eq!(
            *log.borrow(),
            ["enable_raw", "enter_screen", "push_keys", "make"]
        );
    }

    #[test]
    fn init_fails_on_raw_mode_enters_nothing() {
        let (mut ops, log) = Fake::new(Some("enable_raw"));
        assert!(init_with(&mut ops, || Ok(())).is_err());
        assert_eq!(*log.borrow(), ["enable_raw"]);
    }

    #[test]
    fn init_alt_screen_failure_undoes_raw_mode() {
        let (mut ops, log) = Fake::new(Some("enter_screen"));
        let err = init_with(&mut ops, || Ok(())).unwrap_err();
        assert_eq!(err.to_string(), "enter_screen");
        assert_eq!(
            *log.borrow(),
            [
                "enable_raw",
                "enter_screen",
                "pop_keys",
                "disable_raw",
                "leave_screen"
            ]
        );
    }

    #[test]
    fn init_terminal_creation_failure_undoes_everything() {
        let (mut ops, log) = Fake::new(None);
        let err = init_with::<_, ()>(&mut ops, || Err(io::Error::other("make"))).unwrap_err();
        assert_eq!(err.to_string(), "make");
        assert_eq!(
            *log.borrow(),
            [
                "enable_raw",
                "enter_screen",
                "push_keys",
                "pop_keys",
                "disable_raw",
                "leave_screen"
            ]
        );
    }

    #[test]
    fn restore_ignores_raw_failure_and_still_leaves_screen() {
        let (mut ops, log) = Fake::new(Some("disable_raw"));
        assert!(restore_with(&mut ops).is_ok());
        assert_eq!(*log.borrow(), ["pop_keys", "disable_raw", "leave_screen"]);
    }

    #[test]
    fn only_a_panic_on_the_ui_thread_ends_the_screen() {
        let ui = std::thread::current().id();
        assert!(panic_ends_screen(ui, ui));
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        assert!(!panic_ends_screen(ui, other));
    }

    fn other_thread_id() -> std::thread::ThreadId {
        std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap()
    }

    #[test]
    fn a_worker_panic_is_recorded_and_neither_restores_nor_prints() {
        let ui = std::thread::current().id();
        let log = Log::default();
        let (a, b, c) = (log.clone(), log.clone(), log.clone());
        hook_body(
            ui,
            other_thread_id(),
            move || a.borrow_mut().push("record"),
            move || b.borrow_mut().push("restore"),
            move || c.borrow_mut().push("previous"),
        );
        assert_eq!(*log.borrow(), ["record"]);
        // the UI thread's panic restores, prints, and keeps no note
        let log = Log::default();
        let (a, b, c) = (log.clone(), log.clone(), log.clone());
        hook_body(
            ui,
            ui,
            move || a.borrow_mut().push("record"),
            move || b.borrow_mut().push("restore"),
            move || c.borrow_mut().push("previous"),
        );
        assert_eq!(*log.borrow(), ["restore", "previous"]);
    }

    #[test]
    fn only_the_first_panics_are_kept_one_line_each() {
        let log = std::sync::Mutex::new(PanicLog::default());
        note_panic(&log, "hdir-x", "src/a.rs:1:2", "bad\n\x1b[31mred\tend");
        assert_eq!(
            report_lines(&log),
            ["hdir: thread 'hdir-x' panicked at src/a.rs:1:2: bad  [31mred end"]
        );
        for i in 0..KEEP + 4 {
            note_panic(&log, "t", "l", &format!("m{i}"));
        }
        let lines = report_lines(&log);
        assert_eq!(lines.len(), KEEP + 1, "the first {KEEP} and a count");
        assert_eq!(lines[KEEP], "hdir: ... and 5 more worker panics");
        let long = "x".repeat(MESSAGE_CHARS * 3);
        let fresh = std::sync::Mutex::new(PanicLog::default());
        note_panic(&fresh, "t", "l", &long);
        assert!(report_lines(&fresh)[0].len() < MESSAGE_CHARS + 60);
        assert!(report_lines(&std::sync::Mutex::new(PanicLog::default())).is_empty());
    }

    #[test]
    fn a_poisoned_lock_does_not_stop_the_note() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(PanicLog::default()));
        let l2 = std::sync::Arc::clone(&log);
        let _ = std::thread::spawn(move || {
            let _g = l2.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(log.is_poisoned());
        note_panic(&log, "t", "l", "after");
        assert_eq!(report_lines(&log).len(), 1);
    }

    #[test]
    fn panic_hook_restores_before_previous_hook() {
        let log = Log::default();
        let (l1, l2) = (log.clone(), log.clone());
        run_hook(
            move || l1.borrow_mut().push("restore"),
            move || l2.borrow_mut().push("previous"),
        );
        assert_eq!(*log.borrow(), ["restore", "previous"]);
    }

    #[test]
    fn suspend_runs_closure_in_cooked_mode_then_reenters() {
        let (mut ops, log) = Fake::new(None);
        let (l1, l2) = (log.clone(), log.clone());
        let (r, _) = suspend_with(
            &mut ops,
            move || {
                l1.borrow_mut().push("child");
                7
            },
            move || {
                l2.borrow_mut().push("make");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(r, 7);
        assert_eq!(
            *log.borrow(),
            [
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "child",
                "enable_raw",
                "enter_screen",
                "push_keys",
                "clear_all",
                "make"
            ]
        );
    }

    #[test]
    fn suspend_reenters_when_closure_returns_error() {
        let (mut ops, log) = Fake::new(None);
        let (res, _) = suspend_with(
            &mut ops,
            || Err::<(), _>(io::Error::other("child failed")),
            || Ok(()),
        )
        .unwrap();
        assert!(res.is_err());
        assert!(log.borrow().contains(&"enter_screen"));
        assert_eq!(log.borrow().last(), Some(&"clear_all"));
    }

    #[test]
    fn suspend_reenter_failure_leaves_cooked_mode() {
        let (mut ops, log) = Fake::new(None);
        ops.fail_at = Some("clear_all");
        assert!(suspend_with(&mut ops, || (), || Ok(())).is_err());
        assert_eq!(
            *log.borrow(),
            [
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "enable_raw",
                "enter_screen",
                "push_keys",
                "clear_all",
                "pop_keys",
                "disable_raw",
                "leave_screen"
            ]
        );
    }

    #[test]
    fn suspend_terminal_rebuild_failure_leaves_cooked_mode() {
        let (mut ops, log) = Fake::new(None);
        let r = suspend_with::<_, (), _>(&mut ops, || (), || Err(io::Error::other("make")));
        assert!(r.is_err());
        let l = log.borrow();
        assert_eq!(
            l[l.len() - 3..],
            ["pop_keys", "disable_raw", "leave_screen"]
        );
    }

    #[test]
    fn suspend_first_restore_failure_skips_closure() {
        let (mut ops, log) = Fake::new(Some("leave_screen"));
        let ran = std::cell::Cell::new(false);
        assert!(suspend_with(&mut ops, || ran.set(true), || Ok(())).is_err());
        assert!(!ran.get());
        assert!(!log.borrow().contains(&"enable_raw"));
    }

    #[test]
    fn a_failed_push_does_not_stop_init_or_reenter() {
        let (mut ops, log) = Fake::new(Some("push_keys"));
        assert!(init_with(&mut ops, || Ok(())).is_ok());
        assert_eq!(log.borrow().last(), Some(&"push_keys"));
        let (mut ops, log) = Fake::new(Some("push_keys"));
        assert!(reenter_with(&mut ops, || Ok(())).is_ok());
        assert_eq!(log.borrow().last(), Some(&"clear_all"));
    }

    #[test]
    fn a_failed_pop_does_not_stop_the_restore() {
        let (mut ops, log) = Fake::new(Some("pop_keys"));
        assert!(restore_with(&mut ops).is_ok());
        assert_eq!(*log.borrow(), ["pop_keys", "disable_raw", "leave_screen"]);
    }

    #[test]
    fn keys_are_asked_for_only_when_wanted_and_supported() {
        // (config, env, terminal can)
        let table = [
            (true, None, true, true),
            (false, None, true, false),
            (true, None, false, false),
            (true, Some(""), true, true),
            (true, Some("0"), true, true),
            (true, Some("1"), true, false),
            (true, Some("yes"), true, false),
            (false, Some("0"), true, false),
        ];
        for (cfg, env, supported, want) in table {
            assert_eq!(
                keys_wanted(cfg, env, supported),
                want,
                "{cfg} {env:?} {supported}"
            );
        }
    }

    #[test]
    fn the_push_and_pop_sequences_are_written_only_when_asked() {
        let mut out = Vec::new();
        write_push(&mut out, false).unwrap();
        write_pop(&mut out, false).unwrap();
        assert!(out.is_empty());
        write_push(&mut out, true).unwrap();
        assert_eq!(
            out, b"\x1b[>15u",
            "disambiguate, types, alternates, all keys"
        );
        out.clear();
        write_pop(&mut out, true).unwrap();
        assert_eq!(out, b"\x1b[<1u");
    }
}
