//! The shell in a panel's place (HDIR-401, `docs/shell.md`): opening it, going
//! to it and hiding it, which keys are its own, where it is drawn, and its
//! end. The program and what it shows are `shellpane`.

use super::*;
use crate::shellpane::keys;
use crate::shellpane::pty::{self, Pty};
use crate::shellpane::screen::Screen;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::sync::Mutex;

/// A shell that fails sooner than this keeps its screen: it says why.
const BRIEF: Duration = Duration::from_secs(1);
/// How long after a key or output the shell is looked at more often.
const LIVELY: Duration = Duration::from_millis(300);
/// How often then, so that what is typed shows at once.
const SOON: Duration = Duration::from_millis(10);
/// How often hdir looks around otherwise.
const LOOK: Duration = Duration::from_millis(50);
/// How long a shell that was told to end is kept: its kill is over by then.
const ENDING: Duration = Duration::from_secs(3);
/// How long the shell is left alone after output before its folder is asked
/// for: a prompt is there by then.
const SETTLED: Duration = Duration::from_millis(150);
/// Output is drawn at most this often: a flood of it is not read slower.
const FRAME: Duration = Duration::from_millis(16);

/// What a shell is started with.
pub(super) struct Start {
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub set: Vec<(OsString, OsString)>,
    pub remove: Vec<OsString>,
    pub rows: u16,
    pub cols: u16,
}

type Started = Result<Box<dyn Pty>, String>;
pub(super) type Starter = dyn Fn(Start) -> Started + Send + Sync;

/// The real start. No test of the app may run the user's own shell.
pub(super) fn starter() -> Arc<Starter> {
    if cfg!(test) {
        return Arc::new(|_| Err("no shell in tests".into()));
    }
    Arc::new(
        |s| match pty::spawn(&s.argv, &s.cwd, &s.set, &s.remove, s.rows, s.cols) {
            Ok(pty) => Ok(Box::new(pty) as Box<dyn Pty>),
            Err(e) => Err(format!("{e:#}")),
        },
    )
}

enum Stage {
    /// On a worker: the folder's disk may not answer. What is typed
    /// meanwhile goes to the shell once it is there.
    Starting(Receiver<Started>, Vec<u8>),
    Live(Box<dyn Pty>),
    /// It failed at once: its last screen.
    Over(Arc<Mutex<Screen>>),
}

pub(super) struct ShellPane {
    stage: Stage,
    /// The program's name, for the title.
    name: String,
    shown: bool,
    /// The keys go to it (as long as it is shown).
    focused: bool,
    full: bool,
    /// Earlier output is being looked at.
    back: bool,
    began: Instant,
    /// (rows, columns) the program was told.
    size: (u16, u16),
    /// Something was typed since the files last had the keys: the lists may
    /// have changed.
    typed: bool,
    /// There may be text on the prompt that no Enter has ended yet.
    line: bool,
    /// The folder it was last seen in, to tell a `cd` by; `None` until it
    /// was looked at.
    at: Option<PathBuf>,
    /// When to look next.
    look: Option<Instant>,
    /// When a key or output last came.
    lively: Option<Instant>,
    /// There is output that is not drawn yet, and when it last was.
    fresh: bool,
    drawn: Option<Instant>,
}

impl ShellPane {
    fn screen(&self) -> Option<Arc<Mutex<Screen>>> {
        match &self.stage {
            Stage::Starting(..) => None,
            Stage::Live(pty) => Some(pty.screen()),
            Stage::Over(screen) => Some(Arc::clone(screen)),
        }
    }

    /// Do `f` with the screen, if there is one.
    fn on_screen<R>(&self, f: impl FnOnce(&mut Screen) -> R) -> Option<R> {
        let screen = self.screen()?;
        let mut screen = screen.lock().unwrap_or_else(|e| e.into_inner());
        Some(f(&mut screen))
    }
}

/// Where the shell stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Beside the panel, in a box.
    Side(Rect),
    /// The whole screen but its bottom row.
    Full(Rect),
}

impl Place {
    /// What the program draws in.
    fn inner(self) -> Rect {
        match self {
            Place::Side(r) => Block::default().borders(Borders::ALL).inner(r),
            Place::Full(r) => r,
        }
    }
}

/// `text`, shortened when there is no room for it.
fn cut(text: &str, room: usize) -> String {
    if unicode_width::UnicodeWidthStr::width(text) <= room {
        text.to_string()
    } else {
        ui::fit_width(text, room)
    }
}

fn is_plain(key: &KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

impl App {
    /// Is there a shell, shown or hidden?
    #[cfg(test)]
    pub(super) fn shell_is_open(&self) -> bool {
        self.shell_pane.is_some()
    }

    #[cfg(test)]
    pub(super) fn shell_pane_is_live(&self) -> bool {
        (self.shell_pane.as_ref()).is_some_and(|p| matches!(p.stage, Stage::Live(_)))
    }

    /// The other panel's place is the shell's now (where there is one).
    pub(super) fn shell_shown(&self) -> bool {
        // (a followed log and the monitor stand in the same place while open)
        self.follow.is_none()
            && !self.monitor_beside()
            && self.shell_pane.as_ref().is_some_and(|p| p.shown)
    }

    /// The focus is on the shell. A tool window that stands over it has the
    /// keys until it closes.
    pub(super) fn shell_takes_keys(&self) -> bool {
        self.tool_window().is_none()
            && self.shell_shown()
            && self.shell_pane.as_ref().is_some_and(|p| p.focused)
    }

    /// The next key goes to the shell: nothing is over it.
    fn shell_is_typed_into(&self) -> bool {
        self.leader.is_none()
            && self.leader_view() == Some(Context::Shell)
            && !self.quit_block.is_open()
            && !self.fail_box_visible()
    }

    /// The shell is typed into, as far as the form of a key goes.
    pub(super) fn shell_reads_text(&self) -> bool {
        self.leader_view() == Some(Context::Shell)
    }

    /// It covers the panels: asked for, or no room beside one.
    pub(super) fn shell_full(&self) -> bool {
        !self.monitor_beside()
            && (self.shell_pane.as_ref())
                .is_some_and(|p| p.shown && p.focused && (p.full || self.no_side()))
    }

    fn shell_place(&self, area: Rect) -> Option<Place> {
        if !self.shell_shown() {
            None
        } else if self.shell_full() {
            Some(Place::Full(Rect {
                height: area.height.saturating_sub(1),
                ..area
            }))
        } else if self.no_side() {
            // the files have the one place there is
            None
        } else {
            Some(Place::Side(ui::follow_area(self.mode, area, self.active)))
        }
    }

    /// `\ ;`: open the shell, go to it, or (from it) hide it. Hidden it goes
    /// on, and comes back as it was.
    pub(super) fn toggle_shell(&mut self) {
        let from_it = self.shell_takes_keys();
        match self.shell_pane.as_mut() {
            Some(p) if from_it => {
                p.shown = false;
                self.leave_shell();
            }
            Some(_) => self.focus_shell(),
            None => self.open_shell_pane(),
        }
    }

    /// One thing stands beside the files.
    fn close_monitor_beside(&mut self) {
        if self.monitor_beside() {
            self.monitor = None;
        }
    }

    /// Show the shell, with the keys.
    pub(super) fn focus_shell(&mut self) {
        if let Some(p) = self.shell_pane.as_mut() {
            p.shown = true;
            p.focused = true;
            // one thing stands in that place
            self.follow = None;
            self.close_monitor_beside();
        }
    }

    /// The keys go to the files; the shell stays beside them.
    pub(super) fn leave_shell(&mut self) {
        let Some(p) = self.shell_pane.as_mut() else {
            return;
        };
        p.focused = false;
        p.full = false;
        if std::mem::take(&mut p.typed) {
            self.read_after_shell();
        }
    }

    /// The lists and the Git marks, as after a shell on the whole terminal.
    fn read_after_shell(&mut self) {
        self.reload_git();
        self.reload_both();
    }

    /// Tab, or the arrow to it, on the file panel with the shell beside it.
    pub(super) fn shell_focus_key(&mut self, key: &KeyEvent) -> bool {
        let beside = self.shell_shown() && !self.no_side() && !self.shell_takes_keys();
        let goes = beside && self.towards_side(self.files_context(), key);
        if goes {
            self.focus_shell();
        }
        goes
    }

    fn open_shell_pane(&mut self) {
        let t = crate::i18n::t;
        let panel = self.active_panel();
        let refused = if self.trash_views[self.active].is_some() {
            Some(t(
                "휴지통에서는 셸을 열 수 없음",
                "Cannot open a shell in the trash",
            ))
        } else if self.batch_login {
            Some(t(
                "창 버전의 패널 셸은 아직 없음",
                "No panel shell in the window version yet",
            ))
        } else if cfg!(windows) && !cfg!(test) {
            Some(t(
                "Windows의 패널 셸은 아직 없음: \\ !로 여세요",
                "No panel shell on Windows yet: use \\ !",
            ))
        } else if panel.location.session().is_some() {
            Some(t(
                "서버의 패널 셸은 아직 없음: \\ !로 여세요",
                "No panel shell on a server yet: use \\ !",
            ))
        } else if panel.location.is_archive() || panel.location.is_list() {
            Some(t(
                "여기에서는 셸을 열 수 없음: 폴더에서 여세요",
                "Cannot open a shell here: open it in a folder",
            ))
        } else {
            None
        };
        if let Some(why) = refused {
            self.status = Some(why.into());
            return;
        }
        let cwd = panel.cwd.clone();
        if let Err(why) = crate::platform::plain_only(&cwd) {
            self.status = Some(why);
            return;
        }
        self.close_monitor_beside();
        let argv = crate::subshell::local_argv(&self.shell_path, launcher::TargetOs::current());
        let names = std::env::vars_os().map(|(name, _)| name);
        let (set, remove) = pty::shell_env(names, self.truecolor);
        let name = Path::new(&self.shell_path).file_name();
        let name = name.map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let (tx, rx) = mpsc::channel();
        self.shell_pane = Some(ShellPane {
            stage: Stage::Starting(rx, Vec::new()),
            name: crate::compare_view::sanitize(&name),
            shown: true,
            focused: true,
            full: false,
            back: false,
            typed: false,
            line: false,
            at: None,
            look: None,
            began: (self.mono)(),
            size: (0, 0),
            lively: None,
            fresh: false,
            drawn: None,
        });
        self.follow = None;
        // the size it will be drawn in: a prompt drawn for another one would
        // be drawn twice
        let area = Rect::new(0, 0, self.term_width, self.term_height);
        let inner = self.shell_place(area).map_or(area, Place::inner);
        let (rows, cols) = (inner.height, inner.width);
        if let Some(p) = self.shell_pane.as_mut() {
            p.size = (rows, cols);
        }
        let start = Arc::clone(&self.shell_start);
        let what = Start {
            argv,
            cwd,
            set,
            remove,
            rows,
            cols,
        };
        let spawned = std::thread::Builder::new()
            .name("shell-start".into())
            // (nobody waits any more: the shell is dropped, which ends it)
            .spawn(move || drop(tx.send(start(what))));
        if let Err(e) = spawned {
            self.shell_failed(&e.to_string());
        }
    }

    fn shell_failed(&mut self, why: &str) {
        self.shell_pane = None;
        let program = self.shell_path.to_string_lossy().into_owned();
        self.status = Some(crate::tr!(
            "오류: {program}: {why}",
            "Error: {program}: {why}"
        ));
        self.tell_not_started(&program, why);
    }

    /// Follow the shell; true when the screen changed.
    pub(super) fn tick_shell(&mut self) -> bool {
        let now = (self.mono)();
        self.shells_ending
            .retain(|(since, _)| now.saturating_duration_since(*since) < ENDING);
        let Some(p) = self.shell_pane.as_mut() else {
            return false;
        };
        match &mut p.stage {
            Stage::Starting(rx, early) => {
                let started = match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => Err(crate::i18n::t(
                        "셸을 시작하는 작업이 끝나지 못함",
                        "starting the shell broke off",
                    )
                    .to_string()),
                    Ok(started) => started,
                };
                match started {
                    Ok(mut pty) => {
                        pty.send(early);
                        p.stage = Stage::Live(pty);
                        p.began = now;
                        p.lively = Some(now);
                    }
                    Err(why) => self.shell_failed(&why),
                }
                true
            }
            Stage::Live(pty) => {
                if pty.take_changed() {
                    p.fresh = true;
                    p.lively = Some(now);
                    p.look = Some(now + SETTLED);
                }
                let Some(code) = pty.ended() else {
                    let due = p.fresh
                        && p.shown
                        && (p.drawn).is_none_or(|at| now.saturating_duration_since(at) >= FRAME);
                    if due {
                        p.fresh = false;
                        p.drawn = Some(now);
                    }
                    return self.follow_shell_folder(now) | due;
                };
                let brief = code != 0 && now.saturating_duration_since(p.began) < BRIEF;
                if brief && !(p.shown && p.focused) {
                    self.shell_pane = None;
                    self.status = Some(crate::tr!(
                        "셸이 바로 끝남 (종료 코드 {code})",
                        "The shell ended at once (exit code {code})"
                    ));
                } else if brief {
                    p.stage = Stage::Over(pty.screen());
                    self.status = Some(crate::tr!(
                        "셸이 바로 끝남 (종료 코드 {code}) · 아무 키나 누르면 닫힘",
                        "The shell ended at once (exit code {code}) · any key closes it"
                    ));
                } else {
                    self.shell_pane = None;
                    self.read_after_shell();
                }
                true
            }
            Stage::Over(_) => false,
        }
    }

    /// How long the main loop may wait for a key: the shell's answer to one
    /// is to show at once, and nothing is spent while it is quiet.
    pub fn next_look(&self) -> Duration {
        let now = (self.mono)();
        let lively = self.shell_pane.as_ref().is_some_and(|p| {
            p.shown
                && (p.fresh
                    || (p.lively).is_some_and(|at| now.saturating_duration_since(at) < LIVELY))
        });
        if lively { SOON } else { LOOK }
    }

    /// The terminal is to hand a paste over in one piece: only while the
    /// shell is typed into. Elsewhere hdir reads it as keys, as ever.
    pub fn wants_paste(&self) -> bool {
        self.shell_is_typed_into()
    }

    pub(super) fn shell_paste(&mut self, text: &str) -> bool {
        if !self.shell_is_typed_into() {
            return false;
        }
        let bracketed = (self.shell_pane.as_ref())
            .and_then(|p| p.on_screen(|s| s.bracketed_paste()))
            .unwrap_or(false);
        self.shell_send(&keys::paste(text, bracketed));
        true
    }

    /// Is `c` the key hdir keeps? With the menu turned off it is still `\`,
    /// or there would be no way back.
    pub(super) fn shell_prefix(&self, c: char) -> bool {
        let keys = &self.settings.leader.keys;
        if keys.is_empty() {
            crate::leader::DEFAULT_KEYS.contains(&c)
        } else {
            keys.contains(&c)
        }
    }

    /// A key while the shell has them.
    pub(super) fn handle_shell_key(&mut self, key: KeyEvent) {
        let Some(p) = self.shell_pane.as_mut() else {
            return;
        };
        self.status = None;
        if matches!(p.stage, Stage::Over(_)) {
            self.shell_pane = None;
            return;
        }
        // one that came along with others is pasted text, not a command
        if let KeyCode::Char(c) = key.code
            && is_plain(&key)
            && !self.burst
            && self.shell_prefix(c)
        {
            self.leader = Some((Context::Shell, crate::leader::Nav::default()));
            return;
        }
        if self.shell_looks_back(&key) {
            return;
        }
        let arrows = (self.shell_pane.as_ref())
            .and_then(|p| p.on_screen(|s| s.application_cursor()))
            .unwrap_or(false);
        if let Some(bytes) = keys::encode(&key, arrows) {
            self.shell_send(&bytes);
        }
    }

    /// The keys that move in earlier output. Any other ends it and is typed.
    fn shell_looks_back(&mut self, key: &KeyEvent) -> bool {
        let Some(p) = self.shell_pane.as_mut().filter(|p| p.back) else {
            return false;
        };
        let page = usize::from(p.size.0.saturating_sub(1).max(1));
        let ends = matches!(key.code, KeyCode::Esc | KeyCode::Char('q'));
        let moved = p.on_screen(|s| {
            match key.code {
                KeyCode::Up => s.scroll_up(1),
                KeyCode::Down => s.scroll_down(1),
                KeyCode::PageUp => s.scroll_up(page),
                KeyCode::PageDown => s.scroll_down(page),
                KeyCode::Home => s.scroll_up(usize::MAX),
                KeyCode::End => s.scroll_to_end(),
                _ => {
                    s.scroll_to_end();
                    return false;
                }
            }
            true
        });
        let moved = moved.unwrap_or(false);
        p.back = moved;
        moved || ends
    }

    /// The leader key, then a key that is no entry of the shell's menu, or a
    /// sign of it (`\\;`) in a command that is being typed: both are text for
    /// the shell. `false`: the menu's.
    pub(super) fn shell_types_both(&mut self, key: &KeyEvent, nav: &crate::leader::Nav) -> bool {
        // (arrows were used, or a group is open: the menu is being read)
        if *nav != crate::leader::Nav::default() {
            return false;
        }
        let entry = match key.code {
            KeyCode::Char(c) if is_plain(key) => {
                let group = self.leader_group(Context::Shell);
                let bound = group.is_some_and(|g| {
                    g.get(c).is_some() || g.get(crate::hangul::latin(c).unwrap_or(c)).is_some()
                });
                let typing = self.shell_line();
                bound && (c.is_alphanumeric() || !typing)
            }
            KeyCode::Enter => false,
            _ => return false,
        };
        if entry {
            return false;
        }
        let lead = self.settings.leader.keys.first().copied().unwrap_or('\\');
        self.shell_type_prefix(lead);
        self.handle_shell_key(*key);
        true
    }

    /// The leader key pressed twice: once for the shell. `₩` is the
    /// backslash key of a Korean keyboard.
    pub(super) fn shell_type_prefix(&mut self, c: char) {
        let c = if c == '₩' { '\\' } else { c };
        self.shell_send(c.encode_utf8(&mut [0; 4]).as_bytes());
    }

    fn shell_send(&mut self, bytes: &[u8]) {
        let now = (self.mono)();
        let Some(p) = self.shell_pane.as_mut() else {
            return;
        };
        p.lively = Some(now);
        p.typed = true;
        // what a program is given never gets to the prompt
        if !matches!(&p.stage, Stage::Live(pty) if pty.busy()) {
            p.line = line_after(p.line, bytes);
        }
        p.back = false;
        p.on_screen(Screen::scroll_to_end);
        let taken = match &mut p.stage {
            Stage::Starting(_, early) => {
                let room = early.len() + bytes.len() <= pty::MAX_QUEUED;
                if room {
                    early.extend_from_slice(bytes);
                }
                room
            }
            Stage::Live(pty) => pty.send(bytes),
            Stage::Over(_) => true,
        };
        if !taken {
            self.status = Some(
                crate::i18n::t(
                    "셸이 입력을 받지 않아 보내지 못함",
                    "Not sent: the shell takes no input",
                )
                .into(),
            );
        }
    }

    /// A letter of the shell's menu.
    pub(super) fn shell_command(&mut self, letter: char) {
        match letter {
            ';' => self.toggle_shell(),
            'f' => {
                if let Some(p) = self.shell_pane.as_mut() {
                    p.full = !p.full;
                }
            }
            '[' => {
                if let Some(p) = self.shell_pane.as_mut() {
                    p.back = true;
                }
            }
            'n' => self.shell_names(),
            'c' => self.shell_to_panel(),
            'g' => self.panel_to_shell(),
            // (a typed line: `\q` may have been meant as text of it)
            'q' if self.shell_busy() || self.shell_line() => {
                let ask = if self.shell_busy() {
                    crate::i18n::t(
                        "셸에서 프로그램이 돌고 있습니다. 함께 끝낼까요?",
                        "A program is running in the shell. End it too?",
                    )
                } else {
                    crate::i18n::t(
                        "치던 명령이 있습니다. 셸을 끝낼까요?",
                        "A command is half typed. End the shell?",
                    )
                };
                self.dialog = Some((
                    Dialog::danger_choice(
                        crate::i18n::t("셸 끝내기", "End the shell"),
                        vec![ask.to_string()],
                        crate::i18n::t("끝내기", "End"),
                        crate::i18n::t("취소", "Cancel"),
                    ),
                    PendingAction::EndShell,
                ));
            }
            'q' => self.end_shell(),
            _ => {}
        }
    }

    /// A command is being typed at the shell's prompt, as far as is known.
    fn shell_line(&self) -> bool {
        self.shell_pane.as_ref().is_some_and(|p| p.line)
    }

    /// The active panel's folder, where that is one of this computer and
    /// stands on screen; else why not.
    fn folder_for_shell(&self) -> Result<PathBuf, &'static str> {
        let t = crate::i18n::t;
        let panel = self.active_panel();
        if self.trash_views[self.active].is_some() {
            Err(t("휴지통 보기에서는 안 됨", "Not from the trash view"))
        } else if panel.location.is_remote() {
            Err(t(
                "서버의 폴더라 이 컴퓨터의 셸에서 쓸 수 없음",
                "On a server: of no use to a shell on this computer",
            ))
        } else if panel.location.is_archive() {
            Err(t("압축 파일 안에서는 안 됨", "Not from inside an archive"))
        } else {
            Ok(panel.cwd.clone())
        }
    }

    /// [`App::folder_for_shell`], where the panel can leave it: a found list
    /// would be lost.
    fn folder_that_may_move(&self) -> Result<PathBuf, &'static str> {
        if self.active_panel().is_list() {
            return Err(crate::i18n::t(
                "찾기 목록이라 옮기지 않음",
                "A found list: the panel stays",
            ));
        }
        self.folder_for_shell()
    }

    fn shell_word(&self, path: &Path) -> Option<String> {
        crate::complete::word(path.to_str()?, &self.shell_path)
    }

    /// `\ n`: the selected files, or the one under the cursor, as words at
    /// the shell's cursor. Nothing is run.
    fn shell_names(&mut self) {
        match self.names_for_shell() {
            Ok(text) => self.shell_insert(&text),
            Err(why) => self.status = Some(why.into()),
        }
    }

    /// Text at the shell's cursor, as if it was pasted.
    fn shell_insert(&mut self, text: &str) {
        let bracketed = (self.shell_pane.as_ref())
            .and_then(|p| p.on_screen(|s| s.bracketed_paste()))
            .unwrap_or(false);
        self.shell_send(&keys::paste(text, bracketed));
    }

    fn names_for_shell(&self) -> Result<String, &'static str> {
        let t = crate::i18n::t;
        let folder = self.folder_for_shell()?;
        if self.shell_busy() {
            return Err(t(
                "셸에서 프로그램이 도는 중: 셸 프롬프트에서 다시 하세요",
                "A program is running in the shell: try again at its prompt",
            ));
        }
        let names = self.selected_or_current();
        if names.is_empty() {
            return Err(t("고른 파일이 없음", "No file is selected"));
        }
        let panel = self.active_panel();
        // names alone where the shell is in the same folder
        let near =
            !panel.is_list() && (self.shell_folder()).is_some_and(|at| written_alike(&at, &folder));
        let mut text = String::new();
        for name in &names {
            let path = if near {
                // a name that starts with `-` is no option, one with `~` no home
                let odd = name.to_str().is_some_and(|n| n.starts_with(['-', '~']));
                if odd {
                    // (with `/` everywhere: a `\` needs quotes in most shells)
                    let mut here = OsString::from("./");
                    here.push(name);
                    PathBuf::from(here)
                } else {
                    PathBuf::from(name)
                }
            } else {
                panel.path_of(name)
            };
            let word = self.shell_word(&path).ok_or_else(|| {
                t(
                    "셸에 안전하게 적을 수 없는 이름이 있음",
                    "A name cannot be written safely for this shell",
                )
            })?;
            text.push_str(&word);
            text.push(' ');
        }
        Ok(text)
    }

    fn shell_folder(&self) -> Option<PathBuf> {
        match &self.shell_pane.as_ref()?.stage {
            Stage::Live(pty) => pty.folder(),
            _ => None,
        }
    }

    /// `\ c`: a `cd` to the panel's folder, typed for the user, whose Enter
    /// runs it. What stands before it on the line cannot be known for sure: it
    /// may have been typed while a program ran, or belong to a command of
    /// several lines, and would be run with it.
    fn shell_to_panel(&mut self) {
        let t = crate::i18n::t;
        let line = self.shell_line();
        let word = self.folder_for_shell().and_then(|folder| {
            if self.shell_busy() {
                Err(t(
                    "셸에서 프로그램이 도는 중: 셸 프롬프트에서 다시 하세요",
                    "A program is running in the shell: try again at its prompt",
                ))
            } else if line {
                Err(t(
                    "셸에 치던 글자가 있음: Enter나 Ctrl+C 뒤에 다시 하세요",
                    "Something is typed in the shell: try again after Enter or Ctrl+C",
                ))
            } else if self.active_panel().is_list() {
                Err(t(
                    "찾기 목록에서는 안 됨: 폴더에서 하세요",
                    "Not from a found list: do it in a folder",
                ))
            } else {
                self.shell_word(&folder).ok_or_else(|| {
                    t(
                        "셸에 안전하게 적을 수 없는 폴더 이름임",
                        "The folder's name cannot be written safely for this shell",
                    )
                })
            }
        });
        match word {
            Ok(word) => {
                // the blank keeps it out of the history of many shells
                self.status = Some(t("Enter를 누르면 이동함", "Enter goes there").into());
                self.shell_insert(&format!(" cd {word}"));
            }
            Err(why) => self.status = Some(why.into()),
        }
    }

    /// `\ g`: the panel goes where the shell is.
    fn panel_to_shell(&mut self) {
        let t = crate::i18n::t;
        let folder = self.folder_that_may_move().and_then(|_| {
            self.shell_folder().ok_or_else(|| {
                t(
                    "셸이 있는 폴더를 알 수 없음",
                    "The shell's folder is not known",
                )
            })
        });
        match folder {
            Ok(folder) if written_alike(&folder, &self.active_panel().cwd) => {
                let same = t("이미 셸과 같은 폴더", "Already in the shell's folder");
                self.status = Some(same.into());
            }
            // (checked on a worker: the folder may be gone)
            Ok(folder) => self.go_to_place_on(self.active, folder, true),
            Err(why) => self.status = Some(why.into()),
        }
    }

    /// With `panel_follows_shell` the panel goes where a `cd` in the shell
    /// went, while the keys are the shell's.
    fn follow_shell_folder(&mut self, now: Instant) -> bool {
        if !self.settings.panel_follows_shell {
            return false;
        }
        let takes = self.shell_takes_keys();
        // the panel is on its way (after the shell's last move, as a rule):
        // looked at again when it is there
        let on_its_way = self.connecting[self.active].is_some()
            || self.active_panel().loading.is_some()
            || (self.place_wanted.as_ref()).is_some_and(|w| w.panel == self.active);
        let Some(p) = self.shell_pane.as_mut() else {
            return false;
        };
        let Stage::Live(pty) = &p.stage else {
            return false;
        };
        if p.look.is_none_or(|at| now < at) || pty.busy() {
            return false;
        }
        if on_its_way {
            p.look = Some(now + SETTLED);
            return false;
        }
        p.look = None;
        let Some(folder) = pty.folder() else {
            return false;
        };
        let before = p.at.replace(folder.clone());
        let moved = before.is_some_and(|before| before != folder);
        // (a panel that is there already keeps its cursor and marks)
        let to_go = (self.folder_that_may_move()).is_ok_and(|at| !written_alike(&at, &folder));
        if !moved || !takes || !to_go {
            return false;
        }
        self.go_to_place_on(self.active, folder, true);
        true
    }

    /// Something runs in the shell that ending it would cut short.
    pub(super) fn shell_busy(&self) -> bool {
        match self.shell_pane.as_ref().map(|p| &p.stage) {
            Some(Stage::Live(pty)) => pty.busy(),
            _ => false,
        }
    }

    /// End the shell and what runs in it, and give its place back.
    pub(super) fn end_shell(&mut self) {
        let typed = self.shell_pane.as_ref().is_some_and(|p| p.typed);
        self.drop_shell();
        if typed {
            self.read_after_shell();
        }
    }

    /// [`App::end_shell`] of an hdir that leaves: no list is read again.
    pub(super) fn drop_shell(&mut self) {
        if let Some(p) = self.shell_pane.take()
            && let Stage::Live(mut pty) = p.stage
        {
            pty.end();
            // hdir may be about to leave: see `finish_shells`
            self.shells_ending.push(((self.mono)(), pty));
        }
    }

    /// Before hdir leaves: what ignores the hangup is killed by a thread a
    /// moment later, which has to get there.
    pub(super) fn finish_shells(&mut self) {
        self.drop_shell();
        for (_, mut pty) in self.shells_ending.drain(..) {
            pty.finish();
        }
    }

    /// Draw the shell where it stands; `area` is the whole screen. A size it
    /// was not told yet is told first.
    pub(super) fn draw_shell(&mut self, frame: &mut Frame, area: Rect, said: Option<&str>) {
        let typed = self.shell_is_typed_into();
        let Some(place) = self.shell_place(area) else {
            return;
        };
        let lead = self.settings.leader.keys.first().copied().unwrap_or('\\');
        let theme = self.theme.clone();
        let Some(p) = self.shell_pane.as_mut() else {
            return;
        };
        let inner = place.inner();
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let size = (inner.height, inner.width);
        if size != p.size {
            p.size = size;
            if let Stage::Live(pty) = &mut p.stage {
                pty.resize(size.0, size.1);
            }
        }
        let keys = if p.back {
            crate::i18n::t("↑↓ PgUp PgDn · Esc 끝", "↑↓ PgUp PgDn · Esc ends").to_string()
        } else {
            match (place, p.focused) {
                (Place::Full(_), _) if p.full => crate::tr!(
                    "{lead} f 되돌리기 · {lead} Tab 파일 · {lead}{lead} = {lead}",
                    "{lead} f back · {lead} Tab files · {lead}{lead} = {lead}"
                ),
                (Place::Full(_), _) if p.line => crate::tr!(
                    "{lead} Tab 파일 · {lead}{lead} = {lead}",
                    "{lead} Tab files · {lead}{lead} = {lead}"
                ),
                (Place::Full(_), _) => crate::tr!(
                    "{lead} Tab 파일 · {lead} ; 숨기기 · {lead}{lead} = {lead}",
                    "{lead} Tab files · {lead} ; hide · {lead}{lead} = {lead}"
                ),
                (Place::Side(_), true) => crate::tr!(
                    "{lead} Tab 파일 · {lead} f 전체 화면",
                    "{lead} Tab files · {lead} f full screen"
                ),
                (Place::Side(_), false) => {
                    crate::i18n::t("Tab 셸로", "Tab to the shell").to_string()
                }
            }
        };
        match place {
            Place::Side(rect) => {
                let mut border = Style::default().bg(theme.preview_bg);
                border = if p.focused {
                    border.fg(theme.border_active).add_modifier(Modifier::BOLD)
                } else {
                    border.fg(theme.border)
                };
                let room = usize::from(rect.width).saturating_sub(2);
                let title = format!(" {}: {} ", crate::i18n::t("셸", "Shell"), p.name);
                let foot = format!(" {keys} ");
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(border)
                    .title(cut(&title, room))
                    .title_bottom(cut(&foot, room));
                frame.render_widget(block, rect);
            }
            Place::Full(rect) => {
                let row = Rect {
                    y: rect.y + rect.height,
                    height: 1,
                    ..rect
                };
                let text = match said {
                    Some(said) => format!(" {said} · {keys}"),
                    None => format!(" {}: {} · {keys}", crate::i18n::t("셸", "Shell"), p.name),
                };
                let style = Style::default().fg(theme.status_fg).bg(theme.status_bg);
                let text = ui::fit_width(&text, usize::from(row.width));
                frame.render_widget(Paragraph::new(text).style(style), row);
            }
        }
        let cursor = p.on_screen(|s| {
            if s.draw(frame.buffer_mut(), inner) {
                return s.cursor(inner);
            }
            let text = crate::i18n::t(
                " 셸의 화면을 그리지 못함 (hdir의 결함)",
                " The shell's screen could not be drawn (a fault in hdir)",
            );
            frame.render_widget(ratatui::widgets::Clear, inner);
            frame.render_widget(Paragraph::new(text), inner);
            None
        });
        match cursor {
            Some(Some(at)) if typed => frame.set_cursor_position(at),
            Some(_) => {}
            None => {
                let text = crate::i18n::t(" 셸을 여는 중…", " Starting the shell…");
                frame.render_widget(Paragraph::new(text), inner);
            }
        }
    }

    /// The name for the path row of the half it covers.
    pub(super) fn shell_name(&self) -> String {
        (self.shell_pane.as_ref()).map_or_else(String::new, |p| p.name.clone())
    }
}

/// Is there text on the prompt after `sent`, given whether there was? Yes
/// where that is not sure; keys that bring none onto an empty prompt leave it
/// as it was.
fn line_after(line: bool, sent: &[u8]) -> bool {
    match sent {
        // Enter, Ctrl+C, Ctrl+U; a pasted line that was not bracketed
        [.., b'\r' | 0x03 | 0x15] => false,
        // Backspace, Esc, Ctrl+A B D E F K L
        [0x7f | 0x1b | 0x01 | 0x02 | 0x04..=0x06 | 0x0b | 0x0c] => line,
        // Left, Home, End; Home, Delete, End, PgUp, PgDn
        [0x1b, b'[' | b'O', b'D' | b'H' | b'F'] => line,
        [0x1b, b'[', b'1' | b'3'..=b'8', b'~'] => line,
        _ => true,
    }
}

/// The same folder by its text alone (asking the disk could hold up the
/// screen): on a Mac `/tmp` and `/var` are links into `/private`. Another link
/// in between only means that whole paths are written.
fn written_alike(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| match p.strip_prefix("/private") {
        Ok(rest) if cfg!(target_os = "macos") => Path::new("/").join(rest),
        _ => p.to_path_buf(),
    };
    plain(a) == plain(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_may_bring_text_makes_a_line() {
        for sent in [
            "\x1b", "\x7f", "\x0c", "\x1b[D", "\x1bOH", "\x1b[3~", "\x1b[5~",
        ] {
            assert!(!line_after(false, sent.as_bytes()), "{sent:?}");
            assert!(line_after(true, sent.as_bytes()), "{sent:?}");
        }
        // history, a suggestion taken, completion, Alt+. and a paste
        for sent in [
            "a",
            "한",
            " ",
            "\t",
            "\x10",
            "\x12",
            "\x1b[A",
            "\x1bOB",
            "\x1b[C",
            "\x1b.",
            "\x1b[200~x\x1b[201~",
        ] {
            assert!(line_after(false, sent.as_bytes()), "{sent:?}");
        }
        for sent in ["\r", "\x03", "\x15", "ls\r"] {
            assert!(!line_after(true, sent.as_bytes()), "{sent:?}");
        }
    }

    #[test]
    fn a_folder_behind_the_macs_own_links_is_the_same() {
        let same = |a: &str, b: &str| written_alike(Path::new(a), Path::new(b));
        assert!(same("/home/u/a", "/home/u/a") && !same("/home/u/a", "/home/u/b"));
        let mac = cfg!(target_os = "macos");
        assert_eq!(same("/private/var/x", "/var/x"), mac);
        assert_eq!(same("/tmp", "/private/tmp"), mac);
        assert!(!same("/privateer/tmp", "/tmp"));
    }
}
