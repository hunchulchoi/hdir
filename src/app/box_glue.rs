//! The box in which the window, having no terminal, does work that takes one
//! (HDIR-419, `docs/gui-terminal.md`). The work is done on a thread of its
//! own; each program it starts has the box to itself until it ends.

use super::work::{Hands, Work};
use super::*;
use crate::dialog::DialogResult;
use crate::session::{Cmd, CmdOutput, Stream, logged, spawn_failed};
use crate::shellpane::keys;
use crate::shellpane::pty::{self, Pty};
use crate::shellpane::screen::Screen;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Clear, Paragraph};
use std::sync::Mutex;

/// How long after a key or output the box is looked at more often.
const LIVELY: Duration = Duration::from_millis(300);
/// How long a program that was told to end is waited for: it is killed by
/// then (see `shellpane::pty`).
const ENDING: Duration = Duration::from_secs(3);
/// How long hdir, on its way out, waits for the work to come back.
const LEAVING: Duration = Duration::from_secs(2);
/// What a program that was ended by a signal gives, as for the launcher.
const KILLED: i32 = -1;

/// What the work says to the window.
enum Word {
    /// A program runs; its exit code is waited for.
    Runs(Box<dyn Pty>, mpsc::Sender<i32>),
    /// What the program (it ended with this code) said is to be read: wait
    /// for a key.
    Key(Option<i32>, mpsc::Sender<()>),
}

/// What both sides look at.
struct Shared {
    /// The box's terminal: all programs of the work, and the work itself,
    /// write on it, one below the other.
    screen: Arc<Mutex<Screen>>,
    /// The work wrote on it.
    said: AtomicBool,
    /// The box is given up: no program starts any more.
    stopped: AtomicBool,
    /// Ctrl+C was typed, or the box given up.
    interrupted: AtomicBool,
}

impl Shared {
    fn on_screen<R>(&self, f: impl FnOnce(&mut Screen) -> R) -> R {
        f(&mut self.screen.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Text of hdir, or of ssh's log. What else is in it is shown: the answer
    /// to a question to the terminal would be typed into the next program.
    fn write(&self, text: &[u8]) {
        let text = String::from_utf8_lossy(text).replace("\r\n", "\n");
        let text = text.replace(|c: char| c.is_control() && c != '\n' && c != '\t', "?");
        let text = text.replace('\n', "\r\n");
        self.on_screen(|s| s.process(text.as_bytes()));
        self.said.store(true, Ordering::SeqCst);
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.interrupted.store(true, Ordering::SeqCst);
    }
}

enum Stage {
    /// No program: the work looks at something, or is about to start one.
    Between,
    Runs {
        pty: Box<dyn Pty>,
        end: mpsc::Sender<i32>,
        /// Since when it has been told to end.
        ending: Option<Instant>,
    },
    Key(Option<i32>, mpsc::Sender<()>),
}

pub(super) struct WorkBox {
    title: String,
    /// No queued job starts beside it.
    pub(super) alone: bool,
    words: Receiver<Word>,
    done: Receiver<Work>,
    shared: Arc<Shared>,
    stage: Stage,
    /// The stage was drawn: what was typed before that is not for it.
    seen: bool,
    /// A key was pressed since: one that repeats was not held from before.
    pressed: bool,
    /// "End the program?", and since when.
    ask: Option<(Dialog, Instant)>,
    pub(super) began: Instant,
    lively: Instant,
}

impl WorkBox {
    fn go(&mut self, stage: Stage, now: Instant) {
        self.stage = stage;
        self.seen = false;
        self.pressed = false;
        self.ask = None;
        self.lively = now;
    }

    fn on_screen<R>(&self, f: impl FnOnce(&mut Screen) -> R) -> R {
        self.shared.on_screen(f)
    }

    /// Give it up: the program is told to end, and none follows.
    fn stop(&mut self, now: Instant) {
        self.shared.stop();
        self.ask = None;
        match &mut self.stage {
            Stage::Runs { pty, ending, .. } if ending.is_none() => {
                pty.end();
                *ending = Some(now);
            }
            // (the work, waiting for a key, goes on when nobody can press one)
            Stage::Key(..) => self.stage = Stage::Between,
            _ => {}
        }
    }

    /// Is a key for the program, or the prompt, that is there now?
    fn is_meant(&mut self, key: &KeyEvent) -> bool {
        self.pressed |= self.seen && key.kind == KeyEventKind::Press;
        self.seen && self.pressed
    }
}

/// The work's side: runs programs in the box.
struct Line {
    words: Mutex<mpsc::Sender<Word>>,
    shared: Arc<Shared>,
    /// The last program started: it may have left something to read.
    started: AtomicBool,
    start: Arc<shell_glue::Starter>,
    set: Vec<(OsString, OsString)>,
    remove: Vec<OsString>,
    lines: usize,
}

impl Line {
    fn say(&self, word: Word) -> bool {
        let words = self.words.lock().unwrap_or_else(|e| e.into_inner());
        words.send(word).is_ok()
    }

    /// `Err`: it did not start.
    fn run(
        &self,
        argv: Vec<OsString>,
        cwd: &Path,
        env: &[(OsString, OsString)],
        without: &[&str],
    ) -> Result<i32, String> {
        if self.shared.stopped.load(Ordering::SeqCst) {
            return Ok(KILLED);
        }
        self.started.store(false, Ordering::SeqCst);
        let cwd = match cwd.is_absolute() {
            true => cwd.to_path_buf(),
            false => std::env::current_dir().map_err(|e| e.to_string())?,
        };
        let mut set = self.set.clone();
        set.extend_from_slice(env);
        let mut remove = self.remove.clone();
        remove.extend(without.iter().map(OsString::from));
        let (rows, cols) = self.shared.on_screen(|s| {
            // a new terminal of Windows begins with an empty screen
            if cfg!(windows) {
                s.put_away();
            }
            s.size()
        });
        let pty = (self.start)(shell_glue::Start {
            argv: found_from(argv, &cwd),
            cwd,
            server: None,
            set,
            remove,
            rows,
            cols,
            lines: self.lines,
            screen: Some(Arc::clone(&self.shared.screen)),
        })?;
        self.started.store(true, Ordering::SeqCst);
        let (end, ended) = mpsc::channel();
        // (nobody there any more: the program is dropped, which ends it)
        self.say(Word::Runs(pty, end));
        let code = ended.recv().unwrap_or(KILLED);
        // (one that broke off left the terminal as it was using it)
        self.shared.on_screen(|s| s.process(AS_IT_WAS));
        Ok(code)
    }

    fn wait_key(&self, code: Option<i32>) {
        if !self.started.load(Ordering::SeqCst) {
            // (hdir says why it did not)
            return;
        }
        let (key, pressed) = mpsc::channel();
        if !self.shared.stopped.load(Ordering::SeqCst) && self.say(Word::Key(code, key)) {
            let _ = pressed.recv();
        }
    }
}

/// The main screen, plain arrows, plain paste, a cursor, no colours. (Not
/// `?1049l`: that puts the cursor where it was saved last, which is the top
/// after a program that never left the main screen.)
const AS_IT_WAS: &[u8] = b"\x1b[?47l\x1b[?1l\x1b[?2004l\x1b[?25h\x1b[m";

/// The commands of work that is done in the box: a login is typed there.
struct BoxCmd {
    under: Arc<dyn Cmd>,
    line: Arc<Line>,
}

impl Cmd for BoxCmd {
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        match self.line.run(argv.to_vec(), Path::new("."), &[], &[]) {
            // (no code and no words: broken off)
            Ok(KILLED) => CmdOutput::default(),
            Ok(code) => CmdOutput {
                code: Some(code),
                ..CmdOutput::default()
            },
            Err(e) => spawn_failed(&e),
        }
    }

    fn run_logged(&self, argv: &[OsString]) -> CmdOutput {
        let mut said = Vec::new();
        let out = logged(argv, &|argv| self.run_interactive(argv), &mut said);
        self.line.shared.write(&said);
        out
    }

    fn run(&self, argv: &[OsString]) -> CmdOutput {
        self.under.run(argv)
    }
    fn run_detaching(&self, argv: &[OsString]) -> CmdOutput {
        self.under.run_detaching(argv)
    }
    fn run_within(&self, argv: &[OsString], limit: Duration) -> CmdOutput {
        self.under.run_within(argv, limit)
    }
    fn run_transfer(&self, argv: &[OsString]) -> CmdOutput {
        self.under.run_transfer(argv)
    }
    fn run_cancellable(&self, argv: &[OsString], cancel: &AtomicBool) -> CmdOutput {
        self.under.run_cancellable(argv, cancel)
    }
    fn stop_grace(&self) -> Duration {
        self.under.stop_grace()
    }
    fn run_with_stdin(
        &self,
        argv: &[OsString],
        stdin: &[u8],
        limit: Duration,
        cancel: &AtomicBool,
    ) -> Result<CmdOutput, String> {
        self.under.run_with_stdin(argv, stdin, limit, cancel)
    }
    fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
        self.under.spawn_stream(argv)
    }
    fn run_pipe(
        &self,
        from: &[OsString],
        to: &[OsString],
        cancel: &AtomicBool,
    ) -> (CmdOutput, CmdOutput) {
        self.under.run_pipe(from, to, cancel)
    }
}

/// A program named by a path from the folder it starts in (`./run`) by its
/// whole path: the terminal takes no other.
fn found_from(mut argv: Vec<OsString>, cwd: &Path) -> Vec<OsString> {
    if let Some(program) = argv.first_mut() {
        let path = Path::new(&program);
        if path.is_relative() && path.components().count() > 1 {
            *program = cwd.join(path).into_os_string();
        }
    }
    argv
}

/// The name of the variable that is one quote.
const QUOTE: &str = "HDIR_Q";

/// A command line for cmd.exe, which reads what follows `/C` itself and knows
/// no `\"`: its quotes are put in by cmd, from a variable. (See
/// [`launcher::cmd_tail`]; the terminal's side quotes as other programs want
/// it.)
fn for_cmd(argv: &[OsString]) -> Option<(Vec<OsString>, (OsString, OsString))> {
    launcher::cmd_tail(argv)?;
    let line = argv.last()?.to_str()?;
    let line = line.replace('"', &format!("%{QUOTE}%"));
    let argv = vec![argv[0].clone(), "/S".into(), "/C".into(), line.into()];
    Some((argv, (QUOTE.into(), "\"".into())))
}

/// The launcher of work that is done in the box: what would take the terminal
/// goes there, all else is the launcher's `under` it.
struct BoxLauncher {
    under: launcher::SharedLauncher,
    line: Arc<Line>,
}

impl launcher::Launcher for BoxLauncher {
    fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        launcher::told(self.line.run(argv.to_vec(), cwd, &[], &[])?)
    }

    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        match for_cmd(argv) {
            Some((argv, quote)) => self.line.run(argv, cwd, &[quote], &[]),
            None => self.line.run(argv.to_vec(), cwd, &[], &[]),
        }
    }

    fn run_shell_env(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        self.line.run(argv.to_vec(), cwd, env, &[])
    }

    fn run_shell_env_without(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
        without: &[&str],
    ) -> Result<i32, String> {
        self.line.run(argv.to_vec(), cwd, env, without)
    }

    fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.under.spawn_detached(argv, cwd)
    }

    fn spawn_watched(
        &self,
        argv: &[OsString],
        cwd: &Path,
        on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        self.under.spawn_watched(argv, cwd, on_exit)
    }

    fn open_console(&self, program: &Path, cwd: &Path) -> Result<(), String> {
        self.under.open_console(program, cwd)
    }

    fn wait_key(&self) {
        self.line.wait_key(None);
    }

    fn wait_key_after(&self, code: i32) {
        self.line.wait_key(Some(code));
    }

    fn say(&self, line: &str) {
        self.line.shared.write(format!("{line}\n").as_bytes());
    }

    fn interrupted(&self) -> bool {
        self.line.shared.interrupted.load(Ordering::SeqCst)
    }
}

impl App {
    /// Start what is queued and can be done in the box, for a front end that
    /// has no terminal to hand over. True when something was started.
    pub fn work_in_a_box(&mut self) -> bool {
        if self.box_is_open() {
            return false;
        }
        let work = if self.has_pending_master() {
            self.master_work()
        } else if self.has_pending_edit() {
            self.edit_work()
        } else if self.has_pending_shell() {
            self.shell_work()
        } else if self.has_pending_monitor() {
            self.monitor_work()
        } else if self.has_pending_run() {
            self.run_work()
        } else {
            return false;
        };
        if let Some(work) = work {
            self.open_box(work);
        }
        true
    }

    pub(super) fn open_box(&mut self, work: Work) {
        let now = (self.mono)();
        let title = crate::compare_view::sanitize(work.title());
        let alone = work.is_alone();
        let (words, heard) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let area = Rect::new(0, 0, self.term_width, self.term_height);
        let inner = program_area(area);
        let lines = self.settings.panel_shell_lines;
        let screen = Screen::keeping(lines, inner.height, inner.width);
        let shared = Arc::new(Shared {
            screen: Arc::new(Mutex::new(screen)),
            said: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
        });
        let hands = self.hands_in_a_box(words, Arc::clone(&shared));
        // (sent to it: a thread that does not start would take the work along)
        let (give, get) = mpsc::channel::<Work>();
        let thread = std::thread::Builder::new()
            .name("box-work".into())
            .spawn(move || {
                if let Ok(mut work) = get.recv() {
                    // what follows is done even if this breaks: an edited
                    // copy may hold what the user saved
                    let run = std::panic::AssertUnwindSafe(|| work.run(&hands));
                    let _ = std::panic::catch_unwind(run);
                    drop(hands);
                    let _ = finished.send(work);
                }
            });
        if let Err(e) = thread {
            work.after(self, Err(e));
            return;
        }
        let _ = give.send(work);
        self.leader = None;
        self.work_box = Some(WorkBox {
            title,
            alone,
            words: heard,
            done,
            shared,
            stage: Stage::Between,
            seen: false,
            pressed: false,
            ask: None,
            began: now,
            lively: now,
        });
    }

    fn hands_in_a_box(&self, words: mpsc::Sender<Word>, shared: Arc<Shared>) -> Hands {
        let names = std::env::vars_os().map(|(name, _)| name);
        let (mut set, remove) = pty::shell_env(names, self.truecolor);
        // (that is said in a shell a person works in)
        set.retain(|(name, _)| name != crate::subshell::ENV);
        let line = Arc::new(Line {
            words: Mutex::new(words),
            shared,
            started: AtomicBool::new(false),
            start: Arc::clone(&self.shell_start),
            set,
            remove,
            lines: self.settings.panel_shell_lines,
        });
        let editors = Arc::clone(&line);
        let written = Arc::clone(&line);
        let given = Arc::clone(&line);
        Hands {
            cmd: Arc::new(BoxCmd {
                under: Arc::clone(&self.cmd),
                line: Arc::clone(&line),
            }),
            launcher: Arc::new(BoxLauncher {
                under: Arc::clone(&self.launcher),
                line,
            }),
            editor: Arc::new(move |argv| {
                let code = editors.run(argv.to_vec(), Path::new("."), &[], &[]);
                crate::editor::told(argv, code.map(|c| (c != KILLED).then_some(c)))
            }),
            // what is typed goes to hdir until the program is there, and is
            // dropped by the box: nothing waits on a terminal
            discard: Arc::new(|| {}),
            write: Arc::new(move |text| written.shared.write(text)),
            terminal: Some(Arc::new(move |argv, set, without| {
                let code = given.run(argv, Path::new("."), set, without)?;
                Ok((code != KILLED).then_some(code))
            })),
        }
    }

    pub(super) fn box_is_open(&self) -> bool {
        self.work_box.is_some()
    }

    /// The program in the box, for the list of what quitting would cut short.
    pub(super) fn boxed_program(&self) -> Option<&str> {
        self.work_box.as_ref().map(|b| b.title.as_str())
    }

    /// The next letter is typed into the box's program.
    pub(super) fn box_takes_text(&self) -> bool {
        (self.work_box.as_ref())
            .is_some_and(|b| b.ask.is_none() && matches!(b.stage, Stage::Runs { .. }))
    }

    #[cfg(test)]
    pub(super) fn box_waits_for_a_key(&self) -> bool {
        (self.work_box.as_ref()).is_some_and(|b| matches!(b.stage, Stage::Key(..)))
    }

    /// A key or output came just now: see [`Self::next_look`].
    pub(super) fn box_is_lively(&self, now: Instant) -> bool {
        (self.work_box.as_ref()).is_some_and(|b| now.saturating_duration_since(b.lively) < LIVELY)
    }

    /// All that comes while the box is open is the box's. `None`: not its.
    pub(super) fn box_event(&mut self, event: &Event) -> Option<bool> {
        if let Event::Key(key) = event {
            // a key held as the box closed is not one for the files
            match key.kind {
                KeyEventKind::Press => self.box_left = false,
                KeyEventKind::Repeat if self.box_left => return Some(false),
                _ => {}
            }
        }
        self.work_box.as_ref()?;
        match event {
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    && !matches!(key.code, KeyCode::Modifier(_)) =>
            {
                self.last_input = Some((self.mono)());
                self.box_key(key);
                Some(true)
            }
            Event::Paste(text) => Some(self.box_paste(text)),
            Event::Mouse(m) => Some(self.box_pressed(m)),
            Event::Key(_) => Some(false),
            // (its size is told as it is drawn)
            Event::Resize(..) | Event::FocusGained | Event::FocusLost => None,
        }
    }

    /// The mouse answers the box's own question, and the wheel looks back
    /// through the output. The program gets nothing of it.
    fn box_pressed(&mut self, event: &MouseEvent) -> bool {
        if let Some(down) = mouse_glue::turn_of(event.kind) {
            let Some(b) = self.work_box.as_mut().filter(|b| b.ask.is_none()) else {
                return false;
            };
            let (arrow, form) = b.on_screen(|s| (s.turn(down), s.application_cursor()));
            if let (Some(key), Stage::Runs { pty, .. }) = (arrow, &mut b.stage)
                && let Some(bytes) = keys::encode(&key, form)
            {
                pty.send(&bytes);
            }
            return true;
        }
        let Some((index, of)) = self.button_pressed(event) else {
            return false;
        };
        let before = self.box_ask().and_then(|d| d.choose(index, of));
        let Some(before) = before else {
            return false;
        };
        self.last_input = Some((self.mono)());
        self.box_key(&KeyEvent::from(KeyCode::Enter));
        // (still there: it was too early, and the button does not stay chosen)
        if let Some(dialog) = self.box_ask() {
            dialog.choose(before, of);
        }
        true
    }

    /// The box's own question.
    pub(super) fn box_ask(&mut self) -> Option<&mut Dialog> {
        let ask = self.work_box.as_mut()?.ask.as_mut()?;
        Some(&mut ask.0)
    }

    fn box_key(&mut self, key: &KeyEvent) {
        let now = (self.mono)();
        let guard = self.ask_guard;
        let pasted = self.key_is_pasted();
        let Some(b) = self.work_box.as_mut() else {
            return;
        };
        b.lively = now;
        if let Some((dialog, since)) = &mut b.ask {
            // what was being typed into the program is no answer
            if now.saturating_duration_since(*since) < guard {
                return;
            }
            let button = pasted_glue::button(dialog);
            let result = dialog.handle_key(*key);
            if pasted {
                pasted_glue::keep_button(dialog, button, key);
            }
            match result {
                DialogResult::Pending => {}
                DialogResult::Chosen(_) if pasted => {}
                DialogResult::Chosen(0) => b.stop(now),
                _ => b.ask = None,
            }
            return;
        }
        if !b.is_meant(key) {
            return;
        }
        let page = b.on_screen(|s| usize::from(s.size().0.saturating_sub(1).max(1)));
        let arrows = b.on_screen(|s| s.application_cursor());
        match &mut b.stage {
            Stage::Between => {}
            Stage::Runs { pty, .. } => {
                if let Some(bytes) = keys::encode(key, arrows) {
                    if bytes == [0x03] {
                        b.shared.interrupted.store(true, Ordering::SeqCst);
                    }
                    pty.send(&bytes);
                    // (the wheel may have gone back)
                    b.shared.on_screen(Screen::scroll_to_end);
                }
            }
            Stage::Key(_, pressed) => {
                let scroll: fn(&mut Screen, usize) = match key.code {
                    KeyCode::Up => |s, _| s.scroll_up(1),
                    KeyCode::Down => |s, _| s.scroll_down(1),
                    KeyCode::PageUp => Screen::scroll_up,
                    KeyCode::PageDown => Screen::scroll_down,
                    KeyCode::Home => |s, _| s.scroll_up(usize::MAX),
                    KeyCode::End => |s, _| s.scroll_to_end(),
                    _ => {
                        let _ = pressed.send(());
                        b.go(Stage::Between, now);
                        return;
                    }
                };
                b.on_screen(|s| scroll(s, page));
            }
        }
    }

    pub(super) fn box_paste(&mut self, text: &str) -> bool {
        if !self.box_takes_text() {
            return false;
        }
        let Some(b) = self.work_box.as_mut() else {
            return false;
        };
        let bracketed = b.on_screen(|s| s.bracketed_paste());
        if let Stage::Runs { pty, .. } = &mut b.stage {
            pty.send(&keys::paste(text, bracketed));
        }
        true
    }

    /// The window is asked to close while the box is open: that ends its
    /// program, not hdir. Asked again it is the answer.
    pub(super) fn box_close_asked(&mut self) {
        let now = (self.mono)();
        let Some(b) = self.work_box.as_mut() else {
            return;
        };
        let runs = matches!(b.stage, Stage::Runs { ending: None, .. });
        if !runs || b.ask.is_some() {
            b.stop(now);
            return;
        }
        let t = crate::i18n::t;
        let lost = match b.alone {
            true => t(
                "설치가 반쯤 된 채 남을 수 있습니다. hdir는 끝나지 않습니다.",
                "It may leave something half installed. hdir goes on.",
            ),
            false => t(
                "저장하지 않은 것은 사라집니다. hdir는 끝나지 않습니다.",
                "What it has not saved is lost. hdir goes on.",
            ),
        };
        let dialog = Dialog::choice_with_default(
            t("실행 중인 프로그램을 끝낼까요?", "End the program?"),
            vec![b.title.clone(), lost.to_string()],
            vec![
                t("프로그램 끝내기", "End it").to_string(),
                t("취소", "Cancel").to_string(),
            ],
            1,
        );
        b.ask = Some((dialog, now));
    }

    /// Follow the box; true when the screen changed.
    pub(super) fn tick_box(&mut self) -> bool {
        let now = (self.mono)();
        let mut changed = false;
        loop {
            let Some(b) = self.work_box.as_mut() else {
                return changed;
            };
            if b.shared.said.swap(false, Ordering::SeqCst) {
                b.lively = now;
                changed = true;
            }
            if let Stage::Runs { pty, end, ending } = &mut b.stage {
                if pty.take_changed() {
                    b.lively = now;
                    changed = true;
                }
                // (by the end, not by the output's: an `ssh` that went on
                // behind it keeps that open)
                let code = pty.ended().map(u32::cast_signed);
                let late = ending.is_some_and(|at| now.saturating_duration_since(at) >= ENDING);
                if code.is_none() && !late {
                    return changed;
                }
                if !late && !pty.drained() {
                    b.lively = now;
                    return changed;
                }
                let _ = end.send(match ending {
                    Some(_) => KILLED,
                    None => code.unwrap_or(KILLED),
                });
                if let Stage::Runs { pty, .. } = std::mem::replace(&mut b.stage, Stage::Between)
                    && late
                {
                    self.shells_ending.push((now, pty));
                }
                b.go(Stage::Between, now);
                changed = true;
            }
            match b.words.try_recv() {
                Ok(Word::Runs(mut pty, end)) => {
                    // (the window may have changed as it started)
                    let (rows, cols) = b.on_screen(|s| s.size());
                    pty.resize(rows, cols);
                    b.shared.interrupted.store(false, Ordering::SeqCst);
                    b.go(
                        Stage::Runs {
                            pty,
                            end,
                            ending: None,
                        },
                        now,
                    );
                    // given up as it started
                    if b.shared.stopped.load(Ordering::SeqCst) {
                        b.stop(now);
                    }
                    changed = true;
                    continue;
                }
                // (nobody is to press one for work that was given up)
                Ok(Word::Key(..)) if b.shared.stopped.load(Ordering::SeqCst) => continue,
                Ok(Word::Key(code, pressed)) => {
                    b.go(Stage::Key(code, pressed), now);
                    changed = true;
                }
                Err(_) => {}
            }
            match b.done.try_recv() {
                Ok(work) => self.box_done(work),
                Err(mpsc::TryRecvError::Empty) => return changed,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.work_box = None;
                    self.status = Some(
                        crate::i18n::t("작업이 끝나지 못함", "The work broke off").to_string(),
                    );
                }
            }
            changed = true;
        }
    }

    /// The box closes, and what follows from the work is done.
    fn box_done(&mut self, work: Work) {
        self.work_box = None;
        self.box_left = true;
        // every key for the box came through here, so the one that may still
        // be down is known; an Esc has done its work there
        let down = self.key_down.take();
        self.terminal_returned();
        self.key_cleared = down.as_ref().is_some_and(|d| d.code == KeyCode::Esc);
        self.key_down = down;
        work.after(self, Ok(()));
    }

    /// All that was written in the box so far: on Windows what was there
    /// before a program is not on its screen.
    #[cfg(test)]
    pub(super) fn box_text(&self) -> String {
        let b = self.work_box.as_ref().expect("a box");
        b.shared
            .on_screen(crate::shellpane::screen::Screen::whole_text)
    }

    /// Programs are being replaced: no queued job starts.
    pub(super) fn box_is_alone(&self) -> bool {
        self.work_box.as_ref().is_some_and(|b| b.alone)
    }

    /// hdir leaves: the box's program ends now, and what follows from the
    /// work (an edited copy goes back to its server) is still done.
    pub(super) fn finish_box(&mut self) {
        let Some(mut b) = self.work_box.take() else {
            return;
        };
        b.shared.stop();
        let over = |stage: Stage| {
            if let Stage::Runs { mut pty, end, .. } = stage {
                pty.end();
                pty.finish();
                let _ = end.send(KILLED);
            }
        };
        over(std::mem::replace(&mut b.stage, Stage::Between));
        let limit = Instant::now() + LEAVING;
        while Instant::now() < limit {
            if let Ok(Word::Runs(pty, end)) = b.words.try_recv() {
                over(Stage::Runs {
                    pty,
                    end,
                    ending: None,
                });
            }
            match b.done.recv_timeout(Duration::from_millis(10)) {
                Ok(work) => return work.after(self, Ok(())),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        // (one that came as the time was up)
        while let Ok(word) = b.words.try_recv() {
            if let Word::Runs(mut pty, _) = word {
                pty.end();
                pty.finish();
            }
        }
    }

    /// The box has the whole screen.
    /// As `shell_wraps`, for the box.
    pub(super) fn box_wraps(&self, all: Rect, area: Rect) -> Option<Vec<bool>> {
        let b = self.work_box.as_ref()?;
        let rows = Some(program_area(all)).filter(|r| *r == area)?.height;
        Some(b.on_screen(|s| (0..rows).map(|row| s.wraps(row)).collect()))
    }

    pub(super) fn draw_box(&mut self, frame: &mut Frame) {
        let theme = self.theme.clone();
        let Some(b) = self.work_box.as_mut() else {
            return;
        };
        let area = frame.area();
        let inner = program_area(area);
        let size = (inner.height, inner.width);
        frame.render_widget(Clear, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        if b.on_screen(|s| s.size()) != size {
            match &mut b.stage {
                Stage::Runs { pty, .. } => pty.resize(size.0, size.1),
                _ => b.on_screen(|s| s.resize(size.0, size.1)),
            }
        }
        b.seen = true;
        crate::spots::note(inner, crate::spots::Spot::Turns);
        let t = crate::i18n::t;
        let said = match &b.stage {
            Stage::Between => t("시작하는 중…", "Starting…").to_string(),
            Stage::Runs {
                ending: Some(_), ..
            } => t("끝내는 중…", "Ending it…").to_string(),
            Stage::Runs { .. } => {
                t("프로그램이 끝나면 닫힘", "closes when the program ends").to_string()
            }
            Stage::Key(code, _) => {
                let code = code.map_or(String::new(), |c| {
                    crate::tr!("종료 코드 {c} · ", "Exit code {c} · ")
                });
                let keys = t("↑↓ PgUp PgDn 지난 출력", "↑↓ PgUp PgDn earlier output");
                format!("{code}{} · {keys}", launcher::press_any_key())
            }
        };
        // what is to be done goes first: the title may be long
        let text = format!(" {said} · {}", b.title);
        let foot = Rect {
            y: area.y + inner.height,
            height: 1,
            ..area
        };
        let style = Style::default().fg(theme.status_fg).bg(theme.status_bg);
        let text = ui::fit_width(&text, usize::from(foot.width));
        frame.render_widget(Paragraph::new(text).style(style), foot);
        let cursor = b.on_screen(|s| {
            s.draw(frame.buffer_mut(), inner)
                .then(|| s.cursor(inner))
                .flatten()
        });
        if matches!(b.stage, Stage::Runs { .. })
            && b.ask.is_none()
            && let Some(at) = cursor
        {
            frame.set_cursor_position(at);
        }
        if let Some((dialog, _)) = &b.ask {
            dialog::render_themed(frame, area, dialog, &theme);
        }
    }
}

/// Where the program draws: all but the bottom row.
fn program_area(area: Rect) -> Rect {
    Rect {
        height: area.height.saturating_sub(1),
        ..area
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quotes_of_a_line_for_cmd_come_from_a_variable() {
        let argv = |line: &str| ["cmd.exe", "/C", line].map(OsString::from);
        let (given, quote) = for_cmd(&argv(r#"type "a b.txt" & echo %PATH%"#)).unwrap();
        let line = "type %HDIR_Q%a b.txt%HDIR_Q% & echo %PATH%";
        assert_eq!(given, ["cmd.exe", "/S", "/C", line]);
        assert_eq!(quote, ("HDIR_Q".into(), "\"".into()));
        // other shells take their line as any program does
        for other in [
            &["pwsh", "-NoProfile", "-Command", "dir"][..],
            &["/bin/sh", "-c", "ls"],
            &["cmd.exe"],
        ] {
            let other: Vec<OsString> = other.iter().map(OsString::from).collect();
            assert!(for_cmd(&other).is_none(), "{other:?}");
        }
    }

    /// Takes consoles only: the trait's own `open_console` would come here as
    /// `spawn_detached`.
    struct Consoles(Mutex<Vec<(PathBuf, PathBuf)>>);

    impl launcher::Launcher for Consoles {
        fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
            panic!("run")
        }
        fn spawn_detached(&self, argv: &[OsString], _: &Path) -> Result<(), String> {
            panic!("spawn_detached: {argv:?}")
        }
        fn open_console(&self, program: &Path, cwd: &Path) -> Result<(), String> {
            let mut opened = self.0.lock().unwrap();
            opened.push((program.to_path_buf(), cwd.to_path_buf()));
            Ok(())
        }
        fn wait_key(&self) {}
    }

    #[test]
    fn a_console_is_opened_by_the_launcher_under_the_box() {
        use launcher::Launcher;
        let under = Arc::new(Consoles(Mutex::default()));
        let line = Arc::new(Line {
            words: Mutex::new(mpsc::channel().0),
            shared: Arc::new(Shared {
                screen: Arc::new(Mutex::new(Screen::new(5, 20))),
                said: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                interrupted: AtomicBool::new(false),
            }),
            started: AtomicBool::new(false),
            start: Arc::new(|_| panic!("a program in the box")),
            set: Vec::new(),
            remove: Vec::new(),
            lines: 0,
        });
        let boxed = BoxLauncher {
            under: under.clone(),
            line,
        };
        let (program, dir) = (PathBuf::from("cmd.exe"), PathBuf::from("새 폴더 it's"));
        assert_eq!(boxed.open_console(&program, &dir), Ok(()));
        assert_eq!(*under.0.lock().unwrap(), [(program, dir)]);
    }

    #[test]
    fn what_is_to_be_gone_is_taken_out_of_a_program_in_the_box() {
        use launcher::Launcher;
        let seen: Arc<Mutex<Vec<OsString>>> = Arc::default();
        let keep = seen.clone();
        let line = Arc::new(Line {
            words: Mutex::new(mpsc::channel().0),
            shared: Arc::new(Shared {
                screen: Arc::new(Mutex::new(Screen::new(5, 20))),
                said: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                interrupted: AtomicBool::new(false),
            }),
            started: AtomicBool::new(false),
            start: Arc::new(move |start| {
                *keep.lock().unwrap() = start.remove;
                Err("not started".into())
            }),
            set: Vec::new(),
            remove: vec!["OF_THE_BOX".into()],
            lines: 0,
        });
        let boxed = BoxLauncher {
            under: Arc::new(Consoles(Mutex::default())),
            line,
        };
        let argv = [OsString::from("x")];
        let cwd = std::env::temp_dir();
        let got = boxed.run_shell_env_without(&argv, &cwd, &[], &["HDIR_PLUGIN_DATA"]);
        assert_eq!(got, Err("not started".into()));
        assert_eq!(*seen.lock().unwrap(), ["OF_THE_BOX", "HDIR_PLUGIN_DATA"]);
    }

    #[test]
    fn a_program_beside_the_files_is_found_from_their_folder() {
        let cwd = std::env::temp_dir();
        let found = |name: &str| found_from(vec![name.into(), "./x".into()], &cwd);
        assert_eq!(found("ed"), ["ed", "./x"], "that is looked up");
        let own = PathBuf::from("bin").join("run");
        let whole = cwd.join(&own).into_os_string();
        assert_eq!(found(own.to_str().unwrap()), [whole, "./x".into()]);
        let whole = cwd.join("run");
        assert_eq!(found(whole.to_str().unwrap())[0], whole);
        assert!(found_from(vec![], &cwd).is_empty());
    }
}
