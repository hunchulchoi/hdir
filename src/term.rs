//! Terminal setup/teardown helpers.
//!
//! The raw operations sit behind `TermOps` so the failure and recovery paths
//! can be tested with a recording fake.

use std::io::{self, Stdout, Write as _};

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::config::KeyboardMode;

use ratatui::crossterm::cursor::{Hide, Show};
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode, supports_keyboard_enhancement,
};

/// What the environment says about the terminal, for [`keys_plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TermEnv {
    /// `KITTY_WINDOW_ID` is set.
    pub kitty_window_id: bool,
    pub term: String,
    pub term_program: String,
    /// `GHOSTTY_RESOURCES_DIR` is set.
    pub ghostty_dir: bool,
    /// Set by iTerm2, and carried over ssh.
    pub lc_terminal: String,
    /// `TMUX` is set.
    pub tmux: bool,
    /// `STY` (GNU screen) is set.
    pub sty: bool,
    /// `ZELLIJ` is set.
    pub zellij: bool,
    /// `SSH_TTY` or `SSH_CONNECTION` is set.
    pub ssh: bool,
    pub windows: bool,
}

impl TermEnv {
    pub fn from_env() -> TermEnv {
        TermEnv::from_vars(|k| std::env::var_os(k), cfg!(windows))
    }

    /// [`TermEnv::from_env`] with the variables given by `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<std::ffi::OsString>, windows: bool) -> TermEnv {
        let set = |k: &str| var(k).is_some_and(|v| !v.is_empty());
        let text = |k: &str| {
            var(k)
                .and_then(|v| v.into_string().ok())
                .unwrap_or_default()
        };
        TermEnv {
            kitty_window_id: set("KITTY_WINDOW_ID"),
            term: text("TERM"),
            term_program: text("TERM_PROGRAM"),
            ghostty_dir: set("GHOSTTY_RESOURCES_DIR"),
            lc_terminal: text("LC_TERMINAL"),
            tmux: set("TMUX"),
            sty: set("STY"),
            zellij: set("ZELLIJ"),
            ssh: set("SSH_TTY") || set("SSH_CONNECTION"),
            windows,
        }
    }

    /// A terminal known to have the kitty keyboard protocol: kitty,
    /// WezTerm, Ghostty, foot.
    pub fn knows_keyboard_protocol(&self) -> bool {
        self.kitty_window_id
            || self.ghostty_dir
            || self.term == "xterm-kitty"
            || self.term == "foot"
            || self.term.starts_with("foot-")
            || matches!(self.term_program.as_str(), "WezTerm" | "ghostty")
    }
}

/// What to do about the key reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeysPlan {
    /// Leave the terminal alone.
    Off,
    /// Push the flags (a terminal known to have them: nothing is asked).
    Push,
    /// Ask the terminal if it can (it may take up to 2 s to give up), then
    /// push.
    Query,
}

/// The decision, from the config, `HDIR_NO_KEYBOARD_ENHANCEMENT` (anything
/// but empty or `0` turns it off) and the environment. `auto` pays nothing
/// anywhere: it never asks, and never in tmux or screen. `true` is the
/// user's own say and asks anywhere (Windows cannot: the answer is no).
pub fn keys_plan(mode: KeyboardMode, opt_out: Option<&str>, env: &TermEnv) -> KeysPlan {
    if opt_out.is_some_and(|v| !v.is_empty() && v != "0") {
        return KeysPlan::Off;
    }
    match mode {
        KeyboardMode::Off => KeysPlan::Off,
        KeyboardMode::On => KeysPlan::Query,
        KeyboardMode::Auto if env.windows || env.tmux || env.sty || env.zellij => KeysPlan::Off,
        KeyboardMode::Auto if env.knows_keyboard_protocol() => KeysPlan::Push,
        KeyboardMode::Auto => KeysPlan::Off,
    }
}

/// What is asked of the terminal: Escape and modified keys as unambiguous
/// codes, key repeat and release events, the shifted character of a key
/// (so Shift+1 stays `!`), and every key as a code (modifiers alone too).
const KEY_FLAGS: KeyboardEnhancementFlags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
    .union(KeyboardEnhancementFlags::REPORT_EVENT_TYPES)
    .union(KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS)
    .union(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES);

// The escape text itself: crossterm's `execute!` refuses these commands
// on Windows (legacy console API) even when the output is not a console.
fn write_ansi(w: &mut impl io::Write, cmd: impl crossterm::Command) -> io::Result<()> {
    let mut s = String::new();
    cmd.write_ansi(&mut s).map_err(io::Error::other)?;
    w.write_all(s.as_bytes())?;
    w.flush()
}

fn write_push(w: &mut impl io::Write, on: bool) -> io::Result<()> {
    if on {
        write_ansi(w, PushKeyboardEnhancementFlags(KEY_FLAGS))?;
        // a modifier let go while another window has the focus is never
        // reported: the app hears of the focus loss instead
        write_ansi(w, crossterm::event::EnableFocusChange)?;
    }
    Ok(())
}

fn write_pop(w: &mut impl io::Write, pushed: bool) -> io::Result<()> {
    if pushed {
        write_ansi(w, crossterm::event::DisableFocusChange)?;
        write_ansi(w, PopKeyboardEnhancementFlags)?;
    }
    Ok(())
}

/// The config's say on the key reporting (set once, before `init`): 0 auto,
/// 1 on, 2 off.
static KEYS_CONFIG: AtomicU8 = AtomicU8::new(0);
/// The alternate screen is hdir's (not left for a child, or at the end).
static SCREEN_HELD: AtomicBool = AtomicBool::new(false);

/// The escape sequences of a restore, for a terminal whose settings are not
/// hdir's to change any more (see `ttyguard`).
#[cfg(unix)]
fn hand_back_bytes(pushed: bool, mouse: bool) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    if mouse {
        out.extend(MOUSE_END);
    }
    write_pop(&mut out, pushed)?;
    write_ansi(&mut out, LeaveAlternateScreen)?;
    write_ansi(&mut out, Show)?;
    Ok(out)
}

/// What is still to be undone on the screen, once: `None` when hdir does not
/// hold it.
#[cfg(unix)]
pub(crate) fn hand_back() -> Option<Vec<u8>> {
    if !SCREEN_HELD.swap(false, Ordering::SeqCst) {
        return None;
    }
    let id = PICTURE.swap(0, Ordering::SeqCst);
    let pushed = KEYS_PUSHED.swap(false, Ordering::SeqCst);
    orphan_bytes(id, pushed, MOUSE_ON.swap(false, Ordering::SeqCst)).ok()
}

/// What [`hand_back`] writes: the Kitty picture `id` (0: none) goes, then the
/// screen is restored.
#[cfg(unix)]
fn orphan_bytes(id: u32, pushed: bool, mouse: bool) -> io::Result<Vec<u8>> {
    // what was being written may be cut inside a picture's command, the
    // screen held for it: both are ended first
    let mut out = b"\x1b\\\x1b[?2026l".to_vec();
    out.extend(picture_goodbye(id).unwrap_or_default());
    out.extend(hand_back_bytes(pushed, mouse)?);
    Ok(out)
}

/// What is written so that a Kitty picture of id `id` does not stay behind
/// (0: none was placed).
pub fn picture_goodbye(id: u32) -> Option<Vec<u8>> {
    (id != 0).then(|| crate::picture_term::kitty_delete(id))
}

/// The Kitty picture that may be on the screen (0: none).
static PICTURE: AtomicU32 = AtomicU32::new(0);

/// A Kitty picture of id `id` is about to be written: it is deleted when the
/// screen is left, however that comes about.
pub fn keep_picture(id: u32) {
    PICTURE.store(id, Ordering::SeqCst);
}

/// A push is on the terminal's stack: the pop is ours to do.
static KEYS_PUSHED: AtomicBool = AtomicBool::new(false);
/// Whether the terminal can report the keys; asked once.
static KEYS_SUPPORTED: OnceLock<bool> = OnceLock::new();

/// Set what the config says on the key reporting (`[ui] keyboard_enhancement`).
pub fn set_keyboard_enhancement(mode: KeyboardMode) {
    let n = match mode {
        KeyboardMode::Auto => 0,
        KeyboardMode::On => 1,
        KeyboardMode::Off => 2,
    };
    KEYS_CONFIG.store(n, Ordering::SeqCst);
}

fn keyboard_mode() -> KeyboardMode {
    match KEYS_CONFIG.load(Ordering::SeqCst) {
        1 => KeyboardMode::On,
        2 => KeyboardMode::Off,
        _ => KeyboardMode::Auto,
    }
}

fn keys_supported() -> bool {
    *KEYS_SUPPORTED.get_or_init(|| {
        crate::ttyguard::inside(|| supports_keyboard_enhancement().unwrap_or(false))
    })
}

/// A SIGTERM, SIGHUP or SIGINT came: the main loop ends and restores the
/// terminal (the flags, the alternate screen, raw mode).
static STOP_TERM: AtomicBool = AtomicBool::new(false);
/// A SIGINT came (a `kill -INT`, or a Ctrl+C meant for a child).
static STOP_INT: AtomicBool = AtomicBool::new(false);
/// A SIGTERM came (the system shuts down, a `kill`).
static STOP_KILL: AtomicBool = AtomicBool::new(false);

/// Must hdir end? A termination signal came, or the terminal is gone.
pub fn termination_requested() -> bool {
    stop_requested() || STOP_INT.load(Ordering::SeqCst)
}

/// [`termination_requested`] without SIGINT: what ends a wait that stands
/// where a child's Ctrl+C is not forgotten yet ("press any key").
pub fn stop_requested() -> bool {
    terminate_signalled() || crate::ttyguard::lost()
}

/// Has a SIGTERM or a SIGHUP come?
pub(crate) fn terminate_signalled() -> bool {
    STOP_TERM.load(Ordering::SeqCst)
}

/// Has a SIGTERM come? A SIGKILL may follow soon, so the end hurries. After a
/// SIGHUP or a terminal that is gone nobody waits for hdir.
pub fn kill_requested() -> bool {
    STOP_KILL.load(Ordering::SeqCst)
}

#[cfg(unix)]
extern "C" fn on_signal(sig: libc::c_int) {
    // only atomic stores: async-signal-safe
    if sig == libc::SIGINT {
        STOP_INT.store(true, Ordering::SeqCst);
    } else {
        if sig == libc::SIGTERM {
            STOP_KILL.store(true, Ordering::SeqCst);
        }
        STOP_TERM.store(true, Ordering::SeqCst);
    }
}

/// The signals caught and what each one was before.
#[cfg(unix)]
const CAUGHT: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGHUP, libc::SIGINT];

/// What the signals were before they were caught; `Some` while caught.
#[cfg(unix)]
static SAVED: std::sync::Mutex<Option<Vec<(libc::c_int, libc::sigaction)>>> =
    std::sync::Mutex::new(None);

/// Catch SIGTERM, SIGHUP and SIGINT (outside raw mode Ctrl+C is SIGINT) so
/// the app can leave the terminal as it found it. Calls interrupted by one
/// are restarted (`SA_RESTART`). A child started by `exec` has the default
/// handlers. The exit wait keeps SIGTERM and SIGHUP caught (see
/// [`release_interrupt`]). A second call changes nothing.
#[cfg(unix)]
pub fn install_signal_handlers() {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    if saved.is_some() {
        return;
    }
    let mut old_all = Vec::new();
    for sig in CAUGHT {
        // SAFETY: a zeroed sigaction with a plain handler that only stores
        // to an atomic, installed for a standard signal.
        unsafe {
            // ignored when hdir started (`(hdir &)`, a launcher): it stays
            // so, and children inherit the ignore as they always did
            let mut cur: libc::sigaction = std::mem::zeroed();
            libc::sigaction(sig, std::ptr::null(), &mut cur);
            if cur.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut act.sa_mask);
            act.sa_flags = libc::SA_RESTART;
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(sig, &act, &mut old);
            old_all.push((sig, old));
        }
    }
    *saved = Some(old_all);
}

/// Put the signals back as [`install_signal_handlers`] found them.
#[cfg(unix)]
pub fn remove_signal_handlers() {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    for (sig, old) in saved.take().unwrap_or_default() {
        put_back(sig, &old);
    }
}

#[cfg(unix)]
fn put_back(sig: libc::c_int, old: &libc::sigaction) {
    // SAFETY: restores the action `install_signal_handlers` replaced
    unsafe {
        libc::sigaction(sig, old, std::ptr::null_mut());
    }
}

/// hdir is ending: give only SIGINT back, so that Ctrl+C still cuts the wait
/// short. A closed terminal often sends more than one SIGHUP: one that ended
/// hdir now would leave the temporary files of a stopped copy behind. The
/// quit steps look at [`kill_requested`] and hurry instead.
#[cfg(unix)]
pub fn release_interrupt() {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(all) = saved.as_mut() {
        all.retain(|(sig, old)| {
            if *sig == libc::SIGINT {
                put_back(*sig, old);
            }
            *sig != libc::SIGINT
        });
    }
}

#[cfg(not(unix))]
pub fn install_signal_handlers() {}

#[cfg(not(unix))]
pub fn release_interrupt() {}

#[cfg(not(unix))]
pub fn remove_signal_handlers() {}

/// The signals are caught while this is alive: [`install_signal_handlers`],
/// then [`release_interrupt`] on drop, by an unwind too: what comes after is
/// the end.
#[must_use]
pub struct SignalsCaught(());

impl SignalsCaught {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        install_signal_handlers();
        SignalsCaught(())
    }
}

impl Drop for SignalsCaught {
    fn drop(&mut self) {
        release_interrupt();
    }
}

/// A Ctrl+C that came during a child: forget it. (The child shares the
/// terminal's process group, so the Ctrl+C reached hdir too, and hdir keeps
/// its handler during the child: the default would kill it. A child started
/// by `exec` has the default handlers and takes the Ctrl+C its own way.)
/// So a deliberate `kill -INT` sent to hdir while an editor or shell runs is
/// dropped as well: during a child SIGINT goes to that program. A SIGTERM is
/// kept, and ends hdir once the child is over.
pub fn forget_interrupt() {
    STOP_INT.store(false, Ordering::SeqCst);
}

/// Whether a Ctrl+C came since the terminal was handed over (see
/// [`forget_interrupt`]), to the program that has it or between two.
pub fn interrupted() -> bool {
    STOP_INT.load(Ordering::SeqCst)
}

/// While this is alive a Ctrl+C in the console is for the program that has
/// it: Windows would end hdir too. Elsewhere [`install_signal_handlers`] does
/// that all the time.
pub struct ChildInterrupts(());

impl ChildInterrupts {
    pub fn hold() -> Self {
        #[cfg(windows)]
        // SAFETY: the function lives as long as hdir. (What children inherit
        // is only the switch that ignores it, which this does not touch.)
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), 1)
        };
        ChildInterrupts(())
    }
}

impl Drop for ChildInterrupts {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: as in `hold`.
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), 0)
        };
    }
}

/// Runs on a thread of its own. 1: nothing else is done about it.
#[cfg(windows)]
unsafe extern "system" fn on_ctrl(event: u32) -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    let interrupt = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT);
    if interrupt {
        STOP_INT.store(true, Ordering::SeqCst);
    }
    interrupt.into()
}

/// Raw terminal steps. Each one is a single side effect.
trait TermOps {
    fn enable_raw(&mut self) -> io::Result<()>;
    fn disable_raw(&mut self) -> io::Result<()>;
    /// Give the mouse back (only if it was asked for), while what it still
    /// sends can be read: see [`drop_late_mouse`].
    fn stop_mouse(&mut self) -> io::Result<()>;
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
    /// Catch the termination signals (the screen is ours).
    fn catch_signals(&mut self) -> io::Result<()>;
    /// Give the signals back as they were (the app is over).
    fn release_signals(&mut self) -> io::Result<()>;
    /// A Ctrl+C that came while a child had the terminal was meant for the
    /// child: forget it (a terminate or hangup stays).
    fn forget_interrupt(&mut self) -> io::Result<()>;
    /// Another program has the terminal for good (HDIR-270): nothing is to
    /// be written to it or set on it.
    fn handed_over(&self) -> bool;
}

/// Is an event there now? On Windows crossterm looks at one record of the
/// console and says no when that is none for it (Shift pressed or let go, in
/// front of every capital of a paste), whatever waits behind it.
pub fn event_waits() -> io::Result<bool> {
    waits(&mut || crossterm::event::poll(Duration::ZERO), &mut || {
        records_left() > 0
    })
}

/// As long as something is `left`, `poll` is asked again: each time it takes
/// one record away.
fn waits(
    poll: &mut dyn FnMut() -> io::Result<bool>,
    left: &mut dyn FnMut() -> bool,
) -> io::Result<bool> {
    /// (a character typed as an Alt code has six such records)
    const MOST: usize = 256;
    for _ in 0..MOST {
        if poll()? {
            return Ok(true);
        }
        if !left() {
            break;
        }
    }
    Ok(false)
}

#[cfg(windows)]
fn records_left() -> u32 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::GetNumberOfConsoleInputEvents;
    // the console itself, as crossterm reads it: stdin may be something else
    static CONSOLE: OnceLock<Option<std::fs::File>> = OnceLock::new();
    let console = CONSOLE.get_or_init(|| {
        let mut open = std::fs::OpenOptions::new();
        open.read(true).write(true).open("CONIN$").ok()
    });
    let Some(console) = console else {
        return 0;
    };
    let mut n = 0;
    // SAFETY: the handle stays open, and `n` lives through the call
    let known = unsafe { GetNumberOfConsoleInputEvents(console.as_raw_handle(), &mut n) };
    if known == 0 { 0 } else { n }
}

/// Elsewhere all that has come is looked at.
#[cfg(not(windows))]
fn records_left() -> u32 {
    0
}

/// The terminal hands pastes over in one piece now.
static PASTE_ON: AtomicBool = AtomicBool::new(false);

/// Ask the terminal to hand a paste over in one piece, or take that back;
/// nothing is written when it is so already. Not on Windows: the console
/// gives crossterm the brackets as keys.
pub fn set_paste(on: bool) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    switch_paste(&mut io::stdout(), &PASTE_ON, on)
}

/// [`set_paste`] on `out`; `state` is what the terminal was last told.
fn switch_paste(out: &mut impl io::Write, state: &AtomicBool, on: bool) -> io::Result<()> {
    if state.load(Ordering::SeqCst) == on {
        return Ok(());
    }
    if on {
        execute!(out, EnableBracketedPaste)?;
    } else {
        execute!(out, DisableBracketedPaste)?;
    }
    state.store(on, Ordering::SeqCst);
    Ok(())
}

/// Asks a terminal for presses, drags and the wheel, not for every move of
/// the pointer, with cells of any number (`1006`).
const MOUSE_ASK: &[u8] = b"\x1b[?1000h\x1b[?1002h\x1b[?1006h";
/// Takes that back.
const MOUSE_END: &[u8] = b"\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// The terminal tells hdir of its mouse now.
static MOUSE_ON: AtomicBool = AtomicBool::new(false);
/// When the mouse was last heard of, for [`drop_late_mouse`].
static MOUSE_CAME: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Ask the terminal for its mouse, or give it back; nothing is written when
/// it is so already.
pub fn set_mouse(on: bool) -> io::Result<()> {
    if !cfg!(windows) {
        return switch_mouse(&mut io::stdout(), &MOUSE_ON, on);
    }
    // the console has no such codes for the program in it, but a mode
    if MOUSE_ON.load(Ordering::SeqCst) == on {
        return Ok(());
    }
    if on {
        // (one that failed changed nothing: it is tried again)
        execute!(io::stdout(), EnableMouseCapture)?;
        MOUSE_ON.store(true, Ordering::SeqCst);
        return Ok(());
    }
    MOUSE_ON.store(false, Ordering::SeqCst);
    execute!(io::stdout(), DisableMouseCapture)
}

/// [`set_mouse`] on `out`; `state` is what the terminal was last told.
fn switch_mouse(out: &mut impl io::Write, state: &AtomicBool, on: bool) -> io::Result<()> {
    // (before the write: a part of it may get through)
    if state.swap(on, Ordering::SeqCst) == on {
        return Ok(());
    }
    out.write_all(if on { MOUSE_ASK } else { MOUSE_END })?;
    out.flush()
}

/// The mouse was heard of.
pub fn mouse_came() {
    *MOUSE_CAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// What the mouse did until the terminal had read that it is given back is
/// still on its way: the shell or the program that comes next would take it
/// for typed text. `wait`: for how long nothing more is to come; `most`: all
/// of it takes hardly longer than that.
fn drop_late_mouse(
    wait: Duration,
    most: Duration,
    poll: &mut dyn FnMut(Duration) -> io::Result<bool>,
    read: &mut dyn FnMut() -> io::Result<Event>,
) {
    /// (a terminal that goes on sending does not hold hdir up)
    const MOST: usize = 256;
    let start = Instant::now();
    for _ in 0..MOST {
        // (`read` does not wait: `poll` has the whole event)
        if !matches!(poll(wait), Ok(true)) || !matches!(read(), Ok(Event::Mouse(_))) {
            break;
        }
        if start.elapsed() > most {
            break;
        }
    }
}

/// How long to wait for what the mouse, last heard of `ago`, may still send:
/// a wheel goes on turning for a while. `None`: nothing is to come, and what
/// was typed ahead is left alone. `far`: the terminal is on another computer.
fn late_mouse_wait(ago: Option<Duration>, far: bool) -> Option<Duration> {
    let lately = ago.is_some_and(|ago| ago < Duration::from_secs(1));
    lately.then(|| Duration::from_millis(if far { 200 } else { 40 }))
}

/// The real terminal on stdout.
struct CrosstermOps;

impl TermOps for CrosstermOps {
    fn enable_raw(&mut self) -> io::Result<()> {
        if self.handed_over() {
            return Err(io::Error::other("the terminal is another program's"));
        }
        enable_raw_mode()
    }
    fn disable_raw(&mut self) -> io::Result<()> {
        disable_raw_mode()
    }
    fn stop_mouse(&mut self) -> io::Result<()> {
        if !MOUSE_ON.load(Ordering::SeqCst) {
            return Ok(());
        }
        let stopped = set_mouse(false);
        let came = MOUSE_CAME.lock().unwrap_or_else(|e| e.into_inner()).take();
        let ago = came.map(|at| at.elapsed());
        // (a console's records are no text)
        if !cfg!(windows)
            && let Some(wait) = late_mouse_wait(ago, TermEnv::from_env().ssh)
        {
            let most = Duration::from_secs(1);
            let mut poll = |wait| crate::ttyguard::poll(|| crossterm::event::poll(wait));
            drop_late_mouse(wait, most, &mut poll, &mut crossterm::event::read);
        }
        stopped
    }
    fn enter_screen(&mut self) -> io::Result<()> {
        // before the write: a part of it may get through
        SCREEN_HELD.store(true, Ordering::SeqCst);
        execute!(io::stdout(), EnterAlternateScreen, Hide)
    }
    fn leave_screen(&mut self) -> io::Result<()> {
        SCREEN_HELD.store(false, Ordering::SeqCst);
        // before the screen it is on is left
        if let Some(bytes) = picture_goodbye(PICTURE.swap(0, Ordering::SeqCst)) {
            let _ = io::stdout().write_all(&bytes);
        }
        // what runs next, or the shell hdir came from, asks for itself
        let _ = set_paste(false);
        execute!(io::stdout(), LeaveAlternateScreen, Show)
    }
    fn clear_all(&mut self) -> io::Result<()> {
        execute!(io::stdout(), Clear(ClearType::All))
    }
    fn push_keys(&mut self) -> io::Result<()> {
        let opt_out = std::env::var("HDIR_NO_KEYBOARD_ENHANCEMENT").ok();
        let wanted = match keys_plan(keyboard_mode(), opt_out.as_deref(), &TermEnv::from_env()) {
            KeysPlan::Off => false,
            KeysPlan::Push => true,
            KeysPlan::Query => !cfg!(windows) && keys_supported(),
        };
        if wanted && !KEYS_PUSHED.load(Ordering::SeqCst) {
            write_push(&mut io::stdout(), true)?;
            KEYS_PUSHED.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
    fn pop_keys(&mut self) -> io::Result<()> {
        write_pop(&mut io::stdout(), KEYS_PUSHED.swap(false, Ordering::SeqCst))
    }
    fn catch_signals(&mut self) -> io::Result<()> {
        install_signal_handlers();
        Ok(())
    }
    fn release_signals(&mut self) -> io::Result<()> {
        remove_signal_handlers();
        Ok(())
    }
    fn forget_interrupt(&mut self) -> io::Result<()> {
        forget_interrupt();
        Ok(())
    }
    fn handed_over(&self) -> bool {
        crate::ttyguard::abandoned()
    }
}

fn restore_with(ops: &mut impl TermOps) -> io::Result<()> {
    if ops.handed_over() {
        return Ok(());
    }
    // in raw mode: what comes late is not to be echoed, and the console of
    // Windows goes back to the mode it had
    let _ = ops.stop_mouse();
    // before leaving the alternate screen: each screen has its own key mode
    let _ = ops.pop_keys();
    let _ = ops.disable_raw();
    ops.leave_screen()
}

/// The app could not start, so there is nothing to wait for: [`restore_with`], then the signals back as they were
/// (a suspend keeps them caught: see [`forget_interrupt`]).
fn restore_final_with(ops: &mut impl TermOps) -> io::Result<()> {
    let left = restore_with(ops);
    let _ = ops.release_signals();
    left
}

/// Enter raw mode and the alternate screen, then build the terminal. Anything
/// already entered is undone if a later step fails.
fn init_with<O: TermOps, T>(ops: &mut O, make: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    ops.enable_raw()?;
    if let Err(e) = ops.enter_screen() {
        let _ = restore_final_with(ops);
        return Err(e);
    }
    let _ = ops.push_keys();
    let _ = ops.catch_signals();
    make().inspect_err(|_| {
        let _ = restore_final_with(ops);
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
///
/// The quit steps come after it: SIGTERM and SIGHUP stay caught until
/// [`remove_signal_handlers`] (see [`release_interrupt`]).
pub fn restore() -> io::Result<()> {
    let left = restore_with(&mut CrosstermOps);
    release_interrupt();
    left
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

thread_local! {
    static EXPECTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a panic on this thread now is one its caller catches and reports
/// itself (see [`quiet_panic`]).
pub fn panic_is_expected() -> bool {
    EXPECTED.with(std::cell::Cell::get)
}

/// Run `f`, whose panic the caller catches and handles: the hook keeps no
/// note of it. For panics on this thread only.
pub fn quiet_panic<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            EXPECTED.with(|e| e.set(self.0));
        }
    }
    let _back = Back(EXPECTED.with(|e| e.replace(true)));
    f()
}

/// What the panic hook does: a panic on the UI thread restores the terminal,
/// then lets the previous hook print; a panic anywhere else only has
/// `record` called (no restore, no print). One that is expected, on either,
/// does nothing.
fn hook_body(
    ui: std::thread::ThreadId,
    current: std::thread::ThreadId,
    record: impl FnOnce(),
    restore: impl FnOnce(),
    previous: impl FnOnce(),
) {
    if panic_is_expected() {
        // caught: the screen and hdir go on
    } else if panic_ends_screen(ui, current) {
        run_hook(restore, previous);
    } else {
        record();
    }
}

/// Print the worker panics kept by the hook to stderr. Call it once the
/// terminal is restored.
pub fn report_worker_panics() {
    for line in report_lines(&LOG) {
        // not `eprintln!`, which panics when nobody can read
        let _ = writeln!(io::stderr(), "{line}");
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
                // hook commands have their own process groups: the
                // terminal's signals do not reach them
                crate::preview_hook::kill_live();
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
    // the signals stay caught: hdir goes on, or it ends and waits for its
    // jobs (HDIR-289)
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
    if let Err(e) = restore_with(ops) {
        // `f` does not run: hdir goes on where it was
        let _ = reenter_with(ops, || Ok(()));
        return Err(e);
    }
    let result = f();
    // a Ctrl+C that reached hdir as well was the child's
    let _ = ops.forget_interrupt();
    let fresh = reenter_with(ops, make)?;
    // once more: the signal a child's Ctrl+C sent to hdir can arrive a
    // moment after the child is gone
    let _ = ops.forget_interrupt();
    Ok((result, fresh))
}

/// Throw away what has been typed and not read yet: a program about to ask
/// for a password must not get what was meant for hdir.
pub fn discard_typed() {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // the terminal ssh reads, whatever stdin is
        if let Ok(tty) = std::fs::File::open("/dev/tty") {
            flush_input(tty.as_raw_fd());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Console::FlushConsoleInputBuffer;
        let console = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONIN$");
        if let Ok(console) = console {
            // SAFETY: a console input handle that stays open for the call.
            unsafe { FlushConsoleInputBuffer(console.as_raw_handle()) };
        }
    }
}

/// [`discard_typed`] for the terminal open on `fd`.
#[cfg(unix)]
fn flush_input(fd: std::os::fd::RawFd) {
    // SAFETY: only drops the input queued on a descriptor; a bad one is an
    // error that changes nothing.
    unsafe { libc::tcflush(fd, libc::TCIFLUSH) };
}

/// Run a program that does its own job control (a shell) and take the
/// terminal back after it: such a shell makes its own process group the
/// terminal's foreground one, and one that is killed leaves it so. hdir would
/// then be stopped (`SIGTTOU`) as it sets the terminal up again. A shell
/// without job control shares hdir's group: its Ctrl+\\ does not end hdir,
/// and its Ctrl+Z does not stop it (see [`resume`]).
#[cfg(unix)]
pub fn keeping_the_terminal<R>(f: impl FnOnce() -> R) -> R {
    let _kept = Kept::new(&[libc::SIGQUIT, libc::SIGTSTP]);
    f()
}

/// While this is alive the signals given do nothing to hdir. Its drop, by a
/// panic too, puts them back and takes the terminal back.
#[cfg(unix)]
struct Kept {
    signals: Vec<(libc::c_int, libc::sigaction)>,
    /// The terminal, when hdir had it at the start.
    tty: Option<std::fs::File>,
}

#[cfg(unix)]
impl Kept {
    fn new(signals: &[libc::c_int]) -> Kept {
        use std::os::fd::AsRawFd;
        let tty = std::fs::File::open("/dev/tty").ok().filter(|t| {
            // SAFETY: only ask about this process and a descriptor
            unsafe { libc::tcgetpgrp(t.as_raw_fd()) == libc::getpgrp() }
        });
        let signals = signals
            .iter()
            .filter_map(|&sig| deafen(sig).map(|old| (sig, old)))
            .collect();
        Kept { signals, tty }
    }
}

#[cfg(unix)]
impl Drop for Kept {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        for (sig, old) in &self.signals {
            put_back(*sig, old);
        }
        if let Some(tty) = &self.tty {
            // SAFETY: only asks about this process
            take_foreground(tty.as_raw_fd(), unsafe { libc::getpgrp() });
        }
    }
}

/// Have `sig` do nothing to hdir, by a handler and not `SIG_IGN`: a program
/// gets the default back at `exec`. Gives what it was before; `None` when it
/// was ignored when hdir started and so stays.
#[cfg(unix)]
fn deafen(sig: libc::c_int) -> Option<libc::sigaction> {
    extern "C" fn nothing(_: libc::c_int) {}
    // SAFETY: a zeroed sigaction with a handler that does nothing
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(sig, std::ptr::null(), &mut old);
        if old.sa_sigaction == libc::SIG_IGN {
            return None;
        }
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = nothing as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut act.sa_mask);
        act.sa_flags = libc::SA_RESTART;
        libc::sigaction(sig, &act, std::ptr::null_mut());
        Some(old)
    }
}

/// Continue the stopped child `pid`: `SIGCONT` to all of its group. The
/// group gets the terminal first only when hdir's own has it (a shell that
/// suspends itself gives it back to that one) or nobody is left who does; a
/// job of the shell that has it keeps it.
#[cfg(unix)]
pub(crate) fn resume(pid: libc::pid_t) {
    use std::os::fd::AsRawFd;
    // SAFETY: asks about a child of ours that has not been reaped
    let group = unsafe { libc::getpgid(pid) };
    if group <= 0 {
        return;
    }
    if let Ok(tty) = std::fs::File::open("/dev/tty") {
        // SAFETY: only ask about this process, a descriptor and a group
        let free = unsafe {
            let front = libc::tcgetpgrp(tty.as_raw_fd());
            front == libc::getpgrp()
                || (front > 1
                    && libc::kill(-front, 0) < 0
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
        };
        if free {
            take_foreground(tty.as_raw_fd(), group);
        }
    }
    // SAFETY: the group of that child
    unsafe { libc::kill(-group, libc::SIGCONT) };
}

/// Windows: a Ctrl+C in the console reaches every program of it, and would
/// end hdir with the shell's command.
#[cfg(not(unix))]
pub fn keeping_the_terminal<R>(f: impl FnOnce() -> R) -> R {
    let _held = ChildInterrupts::hold();
    f()
}

/// Make `group` the foreground one of the terminal `fd`.
#[cfg(unix)]
fn take_foreground(fd: std::os::fd::RawFd, group: libc::pid_t) {
    // SAFETY: `SIGTTOU` is blocked on this thread around the call, which
    // would otherwise stop a background process; the mask is put back
    unsafe {
        if libc::tcgetpgrp(fd) == group {
            return;
        }
        let mut ttou: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut ttou);
        libc::sigaddset(&mut ttou, libc::SIGTTOU);
        libc::pthread_sigmask(libc::SIG_BLOCK, &ttou, &mut before);
        libc::tcsetpgrp(fd, group);
        libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
    }
}

fn gone_error() -> io::Error {
    io::Error::other("the terminal is gone")
}

/// Show the cursor before the screen is left for a program. ratatui remembers
/// one it hid and shows it as the terminal value is dropped; on a terminal
/// that is gone that fails, and its `eprintln!` of it panics. So when the
/// terminal is `gone`, or the cursor cannot be shown now, the value is swapped
/// for a fresh one and never dropped, and no program is started.
fn cursor_back<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    gone: bool,
    backend: impl Fn() -> B,
) -> io::Result<()> {
    if !gone && terminal.show_cursor().is_ok() {
        return Ok(());
    }
    // one that asks for nothing: a terminal that is gone is not asked
    let empty = || {
        let viewport = ratatui::Viewport::Fixed(ratatui::layout::Rect::ZERO);
        Terminal::with_options(backend(), ratatui::TerminalOptions { viewport })
    };
    // else full screen, so that a terminal that is still there after all is
    // drawn on as before
    let fresh = if gone {
        empty()
    } else {
        Terminal::new(backend())
            .map(|mut t| {
                // its buffer is empty: what is on the screen goes too
                let _ = t.clear();
                t
            })
            .or_else(|_| empty())
    };
    if let Ok(fresh) = fresh {
        // dropping the old one would try the cursor once more
        std::mem::forget(std::mem::replace(terminal, fresh));
    }
    Err(gone_error())
}

/// Temporarily leave the TUI, run `f` (e.g. `$EDITOR`), then re-enter and clear.
pub fn suspend<T>(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    f: impl FnOnce() -> T,
) -> io::Result<T> {
    let new = || Terminal::new(CrosstermBackend::new(io::stdout()));
    // nothing is started for a terminal that is gone
    let backend = || CrosstermBackend::new(io::stdout());
    cursor_back(terminal, crate::ttyguard::gone(), backend)?;
    let (result, fresh) = suspend_with(&mut CrosstermOps, f, new).inspect_err(|_| {
        // (the screen was cleared, and all of it is to be drawn again)
        let _ = reenter(terminal, new);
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

    #[test]
    fn a_record_that_is_no_event_does_not_hide_the_next() {
        // events, and records that are none; each poll takes one of those
        let look = |records: &[bool]| {
            let queue = std::cell::RefCell::new(records.to_vec());
            let found = waits(
                &mut || {
                    let mut queue = queue.borrow_mut();
                    let event = queue.first() == Some(&true);
                    if !event && !queue.is_empty() {
                        queue.remove(0);
                    }
                    Ok(event)
                },
                &mut || !queue.borrow().is_empty(),
            );
            (found.unwrap(), queue.into_inner().len())
        };
        assert_eq!(look(&[]), (false, 0));
        assert_eq!(look(&[true, false]), (true, 2));
        assert_eq!(look(&[false, false, true, true]), (true, 2));
        assert_eq!(look(&[false, false]), (false, 0));
        // a console that never runs dry does not hold hdir up
        assert!(!waits(&mut || Ok(false), &mut || true).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn whole_pastes_are_asked_for_once_and_again_after_a_failed_write() {
        struct Shut;
        impl io::Write for Shut {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let state = AtomicBool::new(false);
        assert!(switch_paste(&mut Shut, &state, true).is_err());
        let mut out = Vec::new();
        for on in [true, true, false, false] {
            switch_paste(&mut out, &state, on).unwrap();
        }
        assert_eq!(out, b"\x1b[?2004h\x1b[?2004l");
    }

    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[cfg(unix)]
    #[test]
    fn what_was_typed_ahead_is_discarded() {
        let (mut main, mut side) = (-1, -1);
        // SAFETY: two out parameters; the others may be null.
        let opened = unsafe {
            libc::openpty(
                &mut main,
                &mut side,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0, "no pty");
        let waiting = |ms| {
            let mut p = libc::pollfd {
                fd: side,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            unsafe { libc::poll(&mut p, 1, ms) == 1 }
        };
        // SAFETY: writing a few bytes to the descriptor just opened.
        assert_eq!(unsafe { libc::write(main, b"yes\n".as_ptr().cast(), 4) }, 4);
        assert!(waiting(5000), "it is there");
        flush_input(side);
        assert!(!waiting(0), "and gone");
        // SAFETY: both were opened above and are closed once.
        unsafe {
            libc::close(main);
            libc::close(side);
        }
    }

    type Log = Rc<RefCell<Vec<&'static str>>>;

    /// The signal tests share process-wide state (the handlers, the flags):
    /// one at a time, and so is anything that restores for real.
    static SIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        fn stop_mouse(&mut self) -> io::Result<()> {
            self.step("stop_mouse")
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
        fn catch_signals(&mut self) -> io::Result<()> {
            self.step("catch_signals")
        }
        fn release_signals(&mut self) -> io::Result<()> {
            self.step("release_signals")
        }
        fn forget_interrupt(&mut self) -> io::Result<()> {
            self.step("forget_interrupt")
        }
        fn handed_over(&self) -> bool {
            self.fail_at == Some("handed_over")
        }
    }

    #[test]
    fn a_terminal_handed_over_is_not_touched_at_the_end() {
        let (mut ops, log) = Fake::new(Some("handed_over"));
        restore_with(&mut ops).unwrap();
        assert!(log.borrow().is_empty(), "{:?}", log.borrow());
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
        let _lock = SIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
            [
                "enable_raw",
                "enter_screen",
                "push_keys",
                "catch_signals",
                "make"
            ]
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
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "release_signals"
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
                "catch_signals",
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "release_signals"
            ]
        );
    }

    #[test]
    fn restore_ignores_raw_failure_and_still_leaves_screen() {
        let (mut ops, log) = Fake::new(Some("disable_raw"));
        assert!(restore_with(&mut ops).is_ok());
        assert_eq!(
            *log.borrow(),
            ["stop_mouse", "pop_keys", "disable_raw", "leave_screen"]
        );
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
    fn a_panic_that_is_expected_and_caught_leaves_no_note() {
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let ui = std::thread::current().id();
        let noted = std::cell::Cell::new(0);
        let hook = || {
            hook_body(
                ui,
                other,
                || noted.set(noted.get() + 1),
                || panic!("restore"),
                || panic!("previous"),
            );
        };
        quiet_panic(hook);
        assert_eq!(noted.get(), 0);
        hook();
        assert_eq!(noted.get(), 1, "other panics are still kept");
        let _ = std::panic::catch_unwind(|| quiet_panic(|| panic!("boom")));
        assert!(!panic_is_expected());
        // on the UI thread it is caught as well: the screen goes on
        quiet_panic(|| {
            hook_body(
                ui,
                ui,
                || panic!("record"),
                || panic!("restore"),
                || panic!("previous"),
            )
        });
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
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "child",
                "forget_interrupt",
                "enable_raw",
                "enter_screen",
                "push_keys",
                "clear_all",
                "make",
                "forget_interrupt"
            ]
        );
    }

    /// The program is not started, and hdir has its screen and keys again.
    #[test]
    fn a_screen_that_cannot_be_left_is_entered_again() {
        let (mut ops, log) = Fake::new(Some("leave_screen"));
        let ran = std::cell::Cell::new(false);
        let left = suspend_with(&mut ops, || ran.set(true), || Ok(()));
        assert_eq!(left.unwrap_err().to_string(), "leave_screen");
        assert!(!ran.get());
        assert_eq!(
            *log.borrow(),
            [
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "enable_raw",
                "enter_screen",
                "push_keys",
                "clear_all"
            ]
        );
    }

    /// SIGUSR2: nothing else in the tests touches it.
    #[cfg(unix)]
    #[test]
    fn a_panic_puts_the_signals_back() {
        let now = || {
            // SAFETY: only reads the action
            unsafe {
                let mut a: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGUSR2, std::ptr::null(), &mut a);
                a.sa_sigaction
            }
        };
        let before = now();
        let done = std::panic::catch_unwind(|| {
            quiet_panic(|| {
                let _kept = Kept::new(&[libc::SIGUSR2]);
                assert_ne!(now(), before);
                panic!("in the shell");
            })
        });
        assert!(done.is_err());
        assert_eq!(now(), before);
    }

    /// No program is started on a terminal that cannot be written to.
    #[test]
    fn a_cursor_that_cannot_be_shown_means_the_terminal_is_gone() {
        struct Dead;
        impl io::Write for Dead {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(5))
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::from_raw_os_error(5))
            }
        }
        let area = ratatui::layout::Rect::new(0, 0, 10, 2);
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(Dead),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(area),
            },
        )
        .unwrap();
        let backend = || CrosstermBackend::new(Dead);
        let e = cursor_back(&mut terminal, false, backend).unwrap_err();
        assert_eq!(e.to_string(), "the terminal is gone");
    }

    /// Counts the tries to show the cursor; once `dead` they fail, as does
    /// asking for the size.
    struct Dying {
        inner: TestBackend,
        dead: Rc<std::cell::Cell<bool>>,
        shows: Rc<std::cell::Cell<usize>>,
    }

    impl Backend for Dying {
        type Error = io::Error;
        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner.draw(content).map_err(io::Error::other)
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            self.inner.hide_cursor().map_err(io::Error::other)
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            self.shows.set(self.shows.get() + 1);
            if self.dead.get() {
                return Err(io::Error::other("closed"));
            }
            self.inner.show_cursor().map_err(io::Error::other)
        }
        fn get_cursor_position(&mut self) -> io::Result<Position> {
            self.inner.get_cursor_position().map_err(io::Error::other)
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> io::Result<()> {
            self.inner.set_cursor_position(p).map_err(io::Error::other)
        }
        fn clear(&mut self) -> io::Result<()> {
            self.inner.clear().map_err(io::Error::other)
        }
        fn clear_region(&mut self, t: ClearType) -> io::Result<()> {
            self.inner.clear_region(t).map_err(io::Error::other)
        }
        fn size(&self) -> io::Result<Size> {
            if self.dead.get() {
                return Err(io::Error::other("closed"));
            }
            self.inner.size().map_err(io::Error::other)
        }
        fn window_size(&mut self) -> io::Result<WindowSize> {
            self.inner.window_size().map_err(io::Error::other)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush().map_err(io::Error::other)
        }
    }

    /// HDIR-359: the value left behind has no cursor to show as it is
    /// dropped, whether the terminal was known to be gone or not.
    #[test]
    fn a_terminal_that_is_gone_leaves_nothing_for_the_drop_to_do() {
        for gone in [false, true] {
            let dead = Rc::new(std::cell::Cell::new(false));
            let shows = Rc::new(std::cell::Cell::new(0));
            let backend = || Dying {
                inner: TestBackend::new(10, 2),
                dead: Rc::clone(&dead),
                shows: Rc::clone(&shows),
            };
            let mut terminal = Terminal::new(backend()).unwrap();
            terminal.hide_cursor().unwrap();
            dead.set(true);
            assert!(cursor_back(&mut terminal, gone, backend).is_err());
            let tried = shows.get();
            drop(terminal);
            assert_eq!(shows.get(), tried, "gone: {gone}");
        }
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
        assert_eq!(log.borrow().last(), Some(&"forget_interrupt"));
    }

    #[test]
    fn suspend_reenter_failure_leaves_cooked_mode() {
        let (mut ops, log) = Fake::new(None);
        ops.fail_at = Some("clear_all");
        assert!(suspend_with(&mut ops, || (), || Ok(())).is_err());
        assert_eq!(
            *log.borrow(),
            [
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "forget_interrupt",
                "enable_raw",
                "enter_screen",
                "push_keys",
                "clear_all",
                "stop_mouse",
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
    fn a_failed_push_does_not_stop_init_or_reenter() {
        let (mut ops, log) = Fake::new(Some("push_keys"));
        assert!(init_with(&mut ops, || Ok(())).is_ok());
        assert_eq!(log.borrow().last(), Some(&"catch_signals"));
        assert!(log.borrow().contains(&"push_keys"));
        let (mut ops, log) = Fake::new(Some("push_keys"));
        assert!(reenter_with(&mut ops, || Ok(())).is_ok());
        assert_eq!(log.borrow().last(), Some(&"clear_all"));
    }

    #[test]
    fn a_failed_pop_does_not_stop_the_restore() {
        let (mut ops, log) = Fake::new(Some("pop_keys"));
        assert!(restore_with(&mut ops).is_ok());
        assert_eq!(
            *log.borrow(),
            ["stop_mouse", "pop_keys", "disable_raw", "leave_screen"]
        );
    }

    #[test]
    fn the_mouse_is_asked_for_once_and_given_back_once() {
        let state = AtomicBool::new(false);
        let mut out = Vec::new();
        switch_mouse(&mut out, &state, false).unwrap();
        assert!(out.is_empty());
        switch_mouse(&mut out, &state, true).unwrap();
        switch_mouse(&mut out, &state, true).unwrap();
        assert_eq!(out, b"\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        out.clear();
        switch_mouse(&mut out, &state, false).unwrap();
        switch_mouse(&mut out, &state, false).unwrap();
        assert_eq!(out, b"\x1b[?1006l\x1b[?1002l\x1b[?1000l");
        // what could not be written whole is still taken back
        let full = &mut [0u8; 4][..];
        assert!(switch_mouse(&mut { full }, &state, true).is_err());
        assert!(state.load(Ordering::SeqCst));
    }

    #[test]
    fn a_mouse_that_cannot_be_given_back_does_not_stop_the_restore() {
        let (mut ops, log) = Fake::new(Some("stop_mouse"));
        assert!(restore_with(&mut ops).is_ok());
        assert_eq!(log.borrow().last(), Some(&"leave_screen"));
    }

    #[test]
    fn what_the_mouse_did_last_is_no_text_for_the_shell() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
        let mouse = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 1,
            row: 2,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        let key = Event::Key(KeyEvent::from(KeyCode::Char('l')));
        // how many of `events` are read, and how often is waited
        let run = |events: Vec<Event>| {
            let left = std::cell::RefCell::new(events);
            let mut waits = 0;
            drop_late_mouse(
                Duration::from_millis(7),
                Duration::from_secs(60),
                &mut |wait| {
                    assert_eq!(wait, Duration::from_millis(7));
                    waits += 1;
                    Ok(!left.borrow().is_empty())
                },
                &mut || Ok(left.borrow_mut().remove(0)),
            );
            (left.into_inner().len(), waits)
        };
        assert_eq!(run(vec![]), (0, 1));
        assert_eq!(run(vec![mouse.clone(); 3]), (0, 4));
        // a key ends it: what is typed after that is for what comes next
        assert_eq!(run(vec![mouse.clone(), key.clone(), key]), (1, 2));
        // one that never ends is left
        assert_eq!(run(vec![mouse.clone(); 1000]).0, 744);
        let mut dead = |_| Err(io::Error::other("gone"));
        let most = Duration::from_secs(60);
        drop_late_mouse(Duration::ZERO, most, &mut dead, &mut || unreachable!());
        // nor is one waited for that sends slowly
        let mut read = 0;
        drop_late_mouse(
            Duration::ZERO,
            Duration::from_millis(1),
            &mut |_| {
                std::thread::sleep(Duration::from_millis(3));
                Ok(true)
            },
            &mut || {
                read += 1;
                Ok(mouse.clone())
            },
        );
        assert_eq!(read, 1);
    }

    #[test]
    fn only_a_mouse_just_used_is_waited_for() {
        let ms = Duration::from_millis;
        assert_eq!(late_mouse_wait(None, false), None);
        assert_eq!(late_mouse_wait(Some(ms(1000)), true), None);
        assert_eq!(late_mouse_wait(Some(ms(999)), false), Some(ms(40)));
        assert_eq!(late_mouse_wait(Some(ms(0)), true), Some(ms(200)));
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_left_to_itself_gets_its_mouse_back() {
        let end = String::from_utf8(MOUSE_END.to_vec()).unwrap();
        for mouse in [false, true] {
            let out = orphan_bytes(0, false, mouse).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert_eq!(out.contains(&end), mouse, "{out:?}");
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
            out, b"\x1b[>15u\x1b[?1004h",
            "disambiguate, types, alternates, all keys; then focus reports"
        );
        out.clear();
        write_pop(&mut out, true).unwrap();
        assert_eq!(out, b"\x1b[?1004l\x1b[<1u");
    }

    fn env(f: impl FnOnce(&mut TermEnv)) -> TermEnv {
        let mut e = TermEnv::default();
        f(&mut e);
        e
    }

    #[test]
    fn auto_pushes_only_in_known_terminals() {
        let known = [
            env(|e| e.kitty_window_id = true),
            env(|e| e.term = "xterm-kitty".into()),
            env(|e| e.term_program = "WezTerm".into()),
            env(|e| e.term_program = "ghostty".into()),
            env(|e| e.term = "foot".into()),
            env(|e| e.term = "foot-extra".into()),
            env(|e| e.ghostty_dir = true),
        ];
        for e in &known {
            assert_eq!(
                keys_plan(KeyboardMode::Auto, None, e),
                KeysPlan::Push,
                "{e:?}"
            );
        }
        let unknown = [
            env(|_| {}),
            env(|e| e.term = "xterm-256color".into()),
            env(|e| e.term_program = "Apple_Terminal".into()),
            env(|e| e.term_program = "iTerm.app".into()),
            env(|e| e.term = "screen-256color".into()),
            env(|e| e.term = "footprint".into()),
            env(|e| e.term = "foot2".into()),
        ];
        for e in &unknown {
            assert_eq!(
                keys_plan(KeyboardMode::Auto, None, e),
                KeysPlan::Off,
                "{e:?}"
            );
        }
    }

    #[test]
    fn auto_never_runs_under_tmux_screen_or_windows() {
        for f in [
            (|e: &mut TermEnv| e.tmux = true) as fn(&mut TermEnv),
            |e| e.sty = true,
            |e| e.zellij = true,
            |e| e.windows = true,
        ] {
            let e = env(|e| {
                e.kitty_window_id = true;
                f(e);
            });
            assert_eq!(keys_plan(KeyboardMode::Auto, None, &e), KeysPlan::Off);
        }
    }

    #[test]
    fn true_asks_anywhere_and_false_never_and_the_env_var_wins() {
        let kitty = env(|e| e.kitty_window_id = true);
        let tmux = env(|e| e.tmux = true);
        assert_eq!(
            keys_plan(KeyboardMode::On, None, &TermEnv::default()),
            KeysPlan::Query
        );
        assert_eq!(keys_plan(KeyboardMode::On, None, &tmux), KeysPlan::Query);
        assert_eq!(keys_plan(KeyboardMode::Off, None, &kitty), KeysPlan::Off);
        for mode in [KeyboardMode::Auto, KeyboardMode::On] {
            assert_eq!(keys_plan(mode, Some("1"), &kitty), KeysPlan::Off);
            assert_eq!(keys_plan(mode, Some("yes"), &kitty), KeysPlan::Off);
            assert_ne!(keys_plan(mode, Some(""), &kitty), KeysPlan::Off);
            assert_ne!(keys_plan(mode, Some("0"), &kitty), KeysPlan::Off);
        }
    }

    #[test]
    fn a_suspend_keeps_the_signals_caught_and_forgets_an_interrupt() {
        let (mut ops, log) = Fake::new(None);
        let l = log.clone();
        suspend_with(&mut ops, move || l.borrow_mut().push("child"), || Ok(())).unwrap();
        assert_eq!(
            *log.borrow(),
            [
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "child",
                "forget_interrupt",
                "enable_raw",
                "enter_screen",
                "push_keys",
                "clear_all",
                "forget_interrupt"
            ]
        );
    }

    #[test]
    fn only_the_final_restore_gives_the_signals_back() {
        let (mut ops, log) = Fake::new(None);
        restore_with(&mut ops).unwrap();
        assert_eq!(
            *log.borrow(),
            ["stop_mouse", "pop_keys", "disable_raw", "leave_screen"]
        );
        let (mut ops, log) = Fake::new(None);
        restore_final_with(&mut ops).unwrap();
        assert_eq!(
            *log.borrow(),
            [
                "stop_mouse",
                "pop_keys",
                "disable_raw",
                "leave_screen",
                "release_signals"
            ]
        );
    }

    #[cfg(unix)]
    mod signals {
        use super::*;
        use std::sync::MutexGuard;

        use super::SIG_LOCK as LOCK;

        /// `sig` ignored as the "original" disposition, and put back (with
        /// the flag cleared and our handlers removed) when dropped.
        struct Original {
            sig: libc::c_int,
            old: libc::sigaction,
            _lock: MutexGuard<'static, ()>,
        }

        fn original(sig: libc::c_int) -> Original {
            original_as(sig, libc::SIG_DFL)
        }

        /// `sig` set to `disposition` as the "original" (SIG_DFL, or SIG_IGN
        /// as inherited from a launcher).
        fn original_as(sig: libc::c_int, disposition: libc::sighandler_t) -> Original {
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: plain sigaction calls on a standard signal
            let old = unsafe {
                let mut ign: libc::sigaction = std::mem::zeroed();
                ign.sa_sigaction = disposition;
                libc::sigemptyset(&mut ign.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(sig, &ign, &mut old);
                old
            };
            forget_all();
            Original {
                sig,
                old,
                _lock: lock,
            }
        }

        impl Drop for Original {
            fn drop(&mut self) {
                remove_signal_handlers();
                // SAFETY: puts back what `original` found
                unsafe {
                    libc::sigaction(self.sig, &self.old, std::ptr::null_mut());
                }
                forget_all();
            }
        }

        fn forget_all() {
            STOP_INT.store(false, Ordering::SeqCst);
            STOP_TERM.store(false, Ordering::SeqCst);
            STOP_KILL.store(false, Ordering::SeqCst);
        }

        fn raise(sig: libc::c_int) {
            // SAFETY: raising a signal this test made harmless
            unsafe {
                libc::raise(sig);
            }
        }

        fn current(sig: libc::c_int) -> libc::sigaction {
            // SAFETY: reads the disposition
            unsafe {
                let mut cur: libc::sigaction = std::mem::zeroed();
                libc::sigaction(sig, std::ptr::null(), &mut cur);
                cur
            }
        }

        #[test]
        fn a_caught_signal_sets_the_flag() {
            let _g = original(libc::SIGTERM);
            install_signal_handlers();
            raise(libc::SIGTERM);
            assert!(termination_requested());
        }

        #[test]
        fn the_scoped_handlers_give_ctrl_c_back_even_by_an_unwind() {
            let _g = original(libc::SIGINT);
            let unwound = std::panic::catch_unwind(|| {
                let _caught = SignalsCaught::new();
                assert_ne!(current(libc::SIGINT).sa_sigaction, libc::SIG_DFL);
                std::panic::resume_unwind(Box::new(()));
            });
            assert!(unwound.is_err());
            assert_eq!(current(libc::SIGINT).sa_sigaction, libc::SIG_DFL);
        }

        #[test]
        fn removing_the_handlers_gives_the_old_disposition_back() {
            let _g = original(libc::SIGTERM);
            install_signal_handlers();
            install_signal_handlers(); // twice: the old one is not lost
            remove_signal_handlers();
            assert_eq!(current(libc::SIGTERM).sa_sigaction, libc::SIG_DFL);
        }

        /// A signal that was ignored when hdir started (`(hdir &)`, a
        /// launcher) stays ignored: children inherit the ignore as before.
        #[test]
        fn an_inherited_ignore_is_not_replaced() {
            let _g = original_as(libc::SIGHUP, libc::SIG_IGN);
            install_signal_handlers();
            assert_eq!(current(libc::SIGHUP).sa_sigaction, libc::SIG_IGN);
            raise(libc::SIGHUP);
            assert!(!termination_requested());
            // the others are still caught
            assert_ne!(current(libc::SIGTERM).sa_sigaction, libc::SIG_IGN);
            remove_signal_handlers();
            assert_eq!(current(libc::SIGHUP).sa_sigaction, libc::SIG_IGN);
        }

        #[test]
        fn only_a_sigterm_makes_the_end_hurry() {
            let _g = original(libc::SIGHUP);
            install_signal_handlers();
            raise(libc::SIGHUP);
            assert!(stop_requested() && !kill_requested());
            raise(libc::SIGTERM);
            assert!(kill_requested());
        }

        #[test]
        fn an_ending_hdir_gives_only_the_interrupt_back() {
            let _g = original(libc::SIGHUP);
            let before = current(libc::SIGINT).sa_sigaction;
            install_signal_handlers();
            release_interrupt();
            assert_eq!(current(libc::SIGINT).sa_sigaction, before);
            raise(libc::SIGHUP);
            raise(libc::SIGHUP);
            assert!(stop_requested(), "caught, and still here");
            assert_ne!(current(libc::SIGTERM).sa_sigaction, libc::SIG_DFL);
            remove_signal_handlers();
            assert_eq!(current(libc::SIGHUP).sa_sigaction, libc::SIG_DFL);
        }

        #[test]
        fn a_hangup_ignored_at_start_stays_ignored_while_hdir_ends() {
            let _g = original_as(libc::SIGHUP, libc::SIG_IGN);
            install_signal_handlers();
            release_interrupt();
            assert_eq!(current(libc::SIGHUP).sa_sigaction, libc::SIG_IGN);
            remove_signal_handlers();
            assert_eq!(current(libc::SIGHUP).sa_sigaction, libc::SIG_IGN);
        }

        #[test]
        fn the_handlers_restart_interrupted_calls() {
            let _g = original(libc::SIGHUP);
            install_signal_handlers();
            let cur = current(libc::SIGHUP);
            assert_ne!(cur.sa_flags & libc::SA_RESTART, 0);
            assert_ne!(cur.sa_sigaction, libc::SIG_IGN);
        }

        /// Ops whose signal steps are real.
        struct Real(Vec<&'static str>);

        impl TermOps for Real {
            fn enable_raw(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn disable_raw(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn stop_mouse(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn enter_screen(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn leave_screen(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn clear_all(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn push_keys(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn pop_keys(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn catch_signals(&mut self) -> io::Result<()> {
                self.0.push("catch");
                install_signal_handlers();
                Ok(())
            }
            fn release_signals(&mut self) -> io::Result<()> {
                self.0.push("release");
                remove_signal_handlers();
                Ok(())
            }
            fn handed_over(&self) -> bool {
                false
            }
            fn forget_interrupt(&mut self) -> io::Result<()> {
                forget_interrupt();
                Ok(())
            }
        }

        /// An interrupt that came during a child is forgotten; a terminate
        /// or hangup is kept.
        #[test]
        fn forgetting_an_interrupt_keeps_a_terminate() {
            let _g = original(libc::SIGINT);
            install_signal_handlers();
            raise(libc::SIGINT);
            assert!(termination_requested());
            forget_interrupt();
            assert!(!termination_requested(), "the child's Ctrl+C is forgotten");
            raise(libc::SIGTERM);
            forget_interrupt();
            assert!(termination_requested(), "a SIGTERM is not");
        }

        /// Run this test binary again as a child that does `mode`, so the
        /// signal dispositions it starts with are the real defaults (the
        /// test process itself may have them changed).
        fn run_child(mode: &str) -> Option<std::process::ExitStatus> {
            let exe = std::env::current_exe()
                .inspect_err(|e| eprintln!("skipped: no test binary path: {e}"))
                .ok()?;
            std::process::Command::new(exe)
                .args(["--exact", "term::tests::signals::child_mode", "--nocapture"])
                .env("HDIR_SIGNAL_CHILD", mode)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .inspect_err(|e| eprintln!("skipped: cannot run the test binary: {e}"))
                .ok()
        }

        /// The child half: not a test when run by hand.
        #[test]
        fn child_mode() {
            let Ok(mode) = std::env::var("HDIR_SIGNAL_CHILD") else {
                return;
            };
            let sig = match mode.as_str() {
                "int" | "int_ign" => libc::SIGINT,
                "term" => libc::SIGTERM,
                _ => libc::SIGHUP,
            };
            // the default disposition, as from an interactive shell; or an
            // ignore, as from `(hdir &)`
            let start = if mode == "int_ign" {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            };
            // SAFETY: sets a disposition in this child process
            unsafe {
                libc::signal(sig, start);
            }
            let mut ops = Real(Vec::new());
            init_with(&mut ops, || Ok(())).unwrap();
            let kept = current(sig).sa_sigaction == start;
            // a signal at the child: it reaches hdir's process too
            suspend_with(&mut ops, || raise(sig), || Ok(())).unwrap();
            let stopped = termination_requested();
            restore_final_with(&mut ops).unwrap();
            // the final restore gave the default back
            let back = current(sig).sa_sigaction == start;
            let code = match (mode.as_str(), stopped, back) {
                ("int_ign", false, true) if kept => 30,
                ("int", false, true) => 10,
                (_, true, true) if mode != "int" => 20,
                _ => 99,
            };
            std::process::exit(code);
        }

        /// Ctrl+C in an editor or a shell reaches hdir too (same foreground
        /// group, and the disposition before hdir is the default): it must
        /// not kill hdir, nor end it when the child returns.
        #[test]
        fn a_sigint_during_a_suspend_never_kills_or_stops_hdir() {
            let Some(st) = run_child("int") else { return };
            assert_eq!(st.code(), Some(10), "{st:?}");
        }

        /// Started with SIGINT ignored: it stays so, children inherit it.
        #[test]
        fn an_ignored_sigint_stays_ignored_through_a_suspend() {
            let Some(st) = run_child("int_ign") else {
                return;
            };
            assert_eq!(st.code(), Some(30), "{st:?}");
        }

        /// A terminate while a child runs still ends hdir afterwards.
        #[test]
        fn a_sigterm_or_sighup_during_a_suspend_still_stops_hdir() {
            for mode in ["term", "hup"] {
                let Some(st) = run_child(mode) else { return };
                assert_eq!(st.code(), Some(20), "{mode}: {st:?}");
            }
        }
    }
}

#[cfg(test)]
mod picture_tests {
    use super::picture_goodbye;

    /// An orphan may have been cut inside a picture's command, the screen
    /// held for it: both are ended first.
    #[cfg(unix)]
    #[test]
    fn the_hand_back_ends_an_unfinished_command_first() {
        for id in [0, 7] {
            let out = super::orphan_bytes(id, false, false).unwrap();
            let start = b"\x1b\\\x1b[?2026l";
            assert!(
                out.starts_with(start),
                "{:?}",
                String::from_utf8_lossy(&out)
            );
            let rest = &out[start.len()..];
            assert!(rest.starts_with(&picture_goodbye(id).unwrap_or_default()));
            assert!(rest.ends_with(b"\x1b[?25h"));
        }
    }

    #[test]
    fn a_kitty_picture_is_deleted_at_the_end_only_when_one_was_placed() {
        assert_eq!(picture_goodbye(0), None);
        assert_eq!(
            picture_goodbye(7).as_deref(),
            Some(&b"\x1b_Ga=d,d=I,i=7,q=2\x1b\\"[..])
        );
    }
}
