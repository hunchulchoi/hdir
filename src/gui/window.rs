//! The native window: winit for the window and input, softbuffer to show the
//! picture the CPU renderer ([`Raster`]) draws of the same [`App`] screen the
//! terminal shows. Thin on purpose; the logic that can be tested without a
//! window lives in the sibling modules.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use ratatui::Terminal;
use ratatui::crossterm::event::Event;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::Key;
use winit::window::{Icon, Window, WindowAttributes, WindowId};

#[cfg(windows)]
use super::dragout_win;
use super::dropped::{self, Dropped};
use super::ending::{QuitFrom, Session, quit_asked};
use super::font::{self, FONT_ENV};
use super::fontset::{self, FontSet, MainFonts};
use super::fontwalk;
use super::grid::{self, CellSize};
use super::icon;
use super::input;
use super::macos_keys;
#[cfg(target_os = "macos")]
use super::macos_menu::MenuQuit;
use super::mouse::Mouse;
use super::picture::{Action, Close, Plan, Redraws};
use super::raster::{Damage, Raster, copy_rects, draw_screen};
use super::syllable::Loose;
use super::winit_keys;
use crate::app::App;
use crate::dragout::Left;
use crate::restore::Window as Kept;
use crate::term;

/// Initial size in cells.
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// How often `App::tick` runs (background loads, clock, uploads).
const TICK: Duration = Duration::from_millis(50);

type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

/// The fonts read and parsed (the renderer owns them from then on).
pub struct LoadedFonts {
    main: MainFonts,
    /// The installed fonts to read when a character is missing from `main`.
    lazy: Vec<PathBuf>,
}

/// Read the fonts (once, before the window). A file the user named is read,
/// not memory-mapped: a mapping needs `unsafe` and breaks when the file changes
/// underneath.
pub fn load_fonts() -> anyhow::Result<LoadedFonts> {
    let env = |k: &str| std::env::var(k).ok();
    let mut warn = note;
    // (set to nothing is not set)
    let custom = env(FONT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    let main = fontset::load_main(custom.as_deref(), &fontset::read_file, &mut warn)
        .map_err(|why| anyhow!(why))?;
    let os = font::Os::current();
    let home = env("HOME").map(PathBuf::from);
    let roots = font::font_dirs(os, &env, home.as_deref());
    let dirs = fontwalk::search_folders(os, &roots, &mut warn);
    let lazy = font::fallback_files(os, &dirs, &fontwalk::finder(os));
    Ok(LoadedFonts { main, lazy })
}

/// A line for stderr: unlike `eprintln!`, no panic when nobody can read it
/// (a closed pipe would end the start, or the window in the middle of a paint).
fn note(line: String) {
    note_to(&mut std::io::stderr(), &line);
}

fn note_to(out: &mut dyn std::io::Write, line: &str) {
    let _ = writeln!(out, "hdir-gui: {line}");
}

/// Open the window and run the app until it quits or the window closes. The
/// caller has already called [`crate::app::App::configure`]. Where the end of
/// the loop is the end of the process (macOS Quit in the Dock, log-out) the
/// quit steps run inside it; else they are the caller's ([`Session::end`]).
pub fn run(session: &mut Session, fonts: LoadedFonts) -> anyhow::Result<()> {
    let event_loop = EventLoop::new()?;
    // Ctrl+C in the shell that started the window, a kill, a hangup: they
    // close it like the terminal front end, rather than end the process with
    // hook commands left running. Windows: none of this is caught, Ctrl+C in
    // the console ends hdir-gui at once, and the hooks end with their jobs
    let caught = Some(term::SignalsCaught::new());
    let mut gui = Gui {
        session,
        caught,
        fonts: Some(fonts),
        window: None,
        surface: None,
        terminal: None,
        surface_size: None,
        cell: CellSize { w: 0, h: 0 },
        font: grid::FONT,
        settling: Settling::default(),
        ime_at: None,
        redraws: Redraws::new(),
        mods: winit_keys::Held::default(),
        ime: winit_keys::ImeGate::default(),
        loose: Loose::default(),
        mouse: Mouse::default(),
        dropped: Dropped::default(),
        own_drag: Vec::new(),
        dumped: false,
        #[cfg(target_os = "macos")]
        menu_quit: None,
        ticker: Ticker {
            next: Instant::now(),
        },
        error: None,
    };
    let ran = event_loop.run_app(&mut gui);
    // the wait for uploads after this can be cut short by Ctrl+C; a
    // SIGTERM makes it hurry (an unwind out of the loop drops it too)
    gui.caught = None;
    ran?;
    gui.error.map_or(Ok(()), Err)
}

/// Hands `events` to `handle` until `stop` says so: once hdir is ending, no
/// key may answer a question. True when one of them changed something.
fn handle_until<E>(
    events: impl IntoIterator<Item = E>,
    stop: impl Fn() -> bool,
    mut handle: impl FnMut(E) -> bool,
) -> bool {
    let mut changed = false;
    for e in events {
        if stop() {
            break;
        }
        changed |= handle(e);
    }
    changed
}

/// When [`crate::app::App::tick`] runs next.
struct Ticker {
    next: Instant,
}

impl Ticker {
    /// Whether a tick is due at `now`; if so the next one is [`TICK`] later.
    fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + TICK;
        true
    }

    /// The next one at `then`, if that is sooner: a shell in a panel answers
    /// a key at once.
    fn no_later(&mut self, then: Instant) {
        self.next = self.next.min(then);
    }
}

/// The display scale changed, or the `font` (its height at a scale of 1): the
/// renderer gets the font size for it. Gives the event that tells the app the
/// grid of a `size` window, if it changed.
fn rescaled(
    terminal: &mut Terminal<Raster>,
    font: u32,
    scale: f64,
    size: (u32, u32),
) -> Option<Event> {
    let cell = terminal.backend_mut().rescale(grid::font_px(font, scale))?;
    let Ok(()) = terminal.clear();
    grid::resize_event(size.0, size.1, cell)
}

/// [`rescaled`] from one font to another in a window that keeps its `size`.
/// `None`: it has no room for a usable screen of larger letters, and they are
/// as they were.
fn zoomed(
    terminal: &mut Terminal<Raster>,
    (from, to): (u32, u32),
    scale: f64,
    size: (u32, u32),
) -> Option<Event> {
    let event = rescaled(terminal, to, scale, size);
    let (min_w, min_h) = grid::min_window_px(terminal.backend().cell_size());
    if event.is_none() || to > from && (size.0 < min_w || size.1 < min_h) {
        rescaled(terminal, from, scale, size);
        return None;
    }
    event
}

/// Whether the user has given a key of the window's own something else to do.
/// (Never one with Cmd: hdir is not told of that.)
fn bound(key: &input::GuiKey, mods: input::GuiMods, app: &crate::app::App) -> bool {
    let events = input::key_events(key, mods, input::KeyState::Pressed);
    let mut keys = events.iter().filter_map(Event::as_key_press_event);
    mods.ctrl && keys.any(|k| app.settings.keymap.binds(&k))
}

/// Tells when the window has had its size for a moment: it has many while it
/// is dragged, or while it grows to the whole screen.
#[derive(Default)]
struct Settling {
    seen: Option<((u32, u32), Instant)>,
    told: bool,
}

impl Settling {
    const FOR: Duration = Duration::from_millis(500);

    /// True once for each size.
    fn settled(&mut self, now: Instant, size: (u32, u32)) -> bool {
        match self.seen {
            Some((seen, since)) if seen == size => {
                let settled = !self.told && now.saturating_duration_since(since) >= Self::FOR;
                self.told |= settled;
                settled
            }
            _ => {
                self.seen = Some((size, now));
                self.told = false;
                false
            }
        }
    }
}

/// How the window stands on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stands {
    Free,
    Maximized,
    /// Full screen or minimized: not how the next one is to open.
    Apart,
}

fn stands(window: &Window) -> Stands {
    if window.fullscreen().is_some() || window.is_minimized() == Some(true) {
        Stands::Apart
    } else if window.is_maximized() {
        Stands::Maximized
    } else {
        Stands::Free
    }
}

/// What to keep of a window that shows `cols` x `rows`, after what `was` kept.
fn kept(was: Option<Kept>, font: u32, (cols, rows): (u16, u16), stands: Stands) -> Kept {
    let was = was.unwrap_or(Kept::sized(font, COLS, ROWS));
    match stands {
        Stands::Free => Kept::sized(font, cols, rows),
        Stands::Maximized => Kept {
            font,
            maximized: true,
            ..was
        },
        Stands::Apart => Kept { font, ..was },
    }
}

/// Where a due tick runs around an event, besides `about_to_wait`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickWhen {
    Never,
    Before,
    After,
}

fn tick_when(event: &WindowEvent) -> TickWhen {
    match event {
        WindowEvent::Resized(_) | WindowEvent::Moved(_) => TickWhen::After,
        // what the tick changes has to be in the picture about to be drawn
        WindowEvent::RedrawRequested => TickWhen::Before,
        _ => TickWhen::Never,
    }
}

/// `handle` one event and `tick` on the side of it that `when` says.
fn in_order<T>(
    this: &mut T,
    when: TickWhen,
    handle: impl FnOnce(&mut T),
    tick: impl FnOnce(&mut T),
) {
    match when {
        TickWhen::Never => handle(this),
        TickWhen::Before => {
            tick(this);
            handle(this);
        }
        TickWhen::After => {
            handle(this);
            tick(this);
        }
    }
}

struct Gui<'a> {
    session: &'a mut Session,
    /// Signals are caught while the loop runs.
    caught: Option<term::SignalsCaught>,
    /// Until the window is made; then the renderer owns them.
    fonts: Option<LoadedFonts>,
    window: Option<Arc<Window>>,
    surface: Option<Surface>,
    terminal: Option<Terminal<Raster>>,
    /// The size the surface was last told, to resize it only when it changes.
    surface_size: Option<(u32, u32)>,
    cell: CellSize,
    /// The height of the letters, at a display scale of 1.
    font: u32,
    settling: Settling,
    /// The cell the input method was last told that text is typed in.
    ime_at: Option<(u16, u16, CellSize)>,
    /// Every decision about when and how to draw; this file carries them out.
    redraws: Redraws,
    mods: winit_keys::Held,
    ime: winit_keys::ImeGate,
    /// The letter the input method left out (macOS).
    loose: Loose,
    mouse: Mouse,
    /// Files that are being dropped onto the window.
    dropped: Dropped,
    /// What hdir itself just dragged out: dropped back onto the window it is
    /// left alone.
    own_drag: Vec<PathBuf>,
    dumped: bool,
    /// Cmd+Q and the application menu's Quit.
    #[cfg(target_os = "macos")]
    menu_quit: Option<MenuQuit>,
    ticker: Ticker,
    error: Option<anyhow::Error>,
}

impl Gui<'_> {
    /// The window, the surface to show pictures in and the renderer.
    fn create(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> anyhow::Result<(Arc<Window>, Surface, Terminal<Raster>)> {
        let attrs = window_attributes();
        let window = Arc::new(event_loop.create_window(attrs)?);
        // as the last one was
        let was = self.session.app().and_then(|app| app.restore.window);
        self.font = was.map_or(grid::FONT, |w| w.font);
        window.set_ime_allowed(true);
        if let Some(app) = self.session.app() {
            app.show_in_window();
        }
        let fonts = self.fonts.take().context("the fonts were already used")?;
        let mut set = FontSet::from_fonts(
            fonts.main.regular,
            fonts.main.bold,
            grid::font_px(self.font, window.scale_factor()),
        )?;
        if !fonts.lazy.is_empty() {
            set = set.with_fallback(fonts.lazy, Box::new(fontset::read_file), Box::new(note));
        }
        self.cell = set.cell_size();
        if self.cell.w == 0 {
            return Err(anyhow!("the font has no usable width"));
        }
        let (cols, rows) = was.map_or((COLS, ROWS), |w| (w.cols, w.rows));
        let screen = window
            .current_monitor()
            .or_else(|| window.primary_monitor())
            .map(|m| (m.size().width, m.size().height))
            .filter(|&(w, h)| w > 0 && h > 0);
        let (cols, rows) = grid::fitting(cols, rows, self.cell, screen);
        let (w, h) = grid::window_px(cols, rows, self.cell);
        if w > 0 && h > 0 {
            let _ = window.request_inner_size(PhysicalSize::new(w, h));
        }
        let (min_w, min_h) = grid::min_window_px(self.cell);
        if min_w > 0 && min_h > 0 {
            window.set_min_inner_size(Some(PhysicalSize::new(min_w, min_h)));
        }
        if was.is_some_and(|w| w.maximized) {
            window.set_maximized(true);
        }
        let context = softbuffer::Context::new(window.clone())
            .map_err(|e| anyhow!("no display to draw on: {e}"))?;
        let surface = Surface::new(&context, window.clone())
            .map_err(|e| anyhow!("cannot draw in the window: {e}"))?;
        let mut raster = Raster::new(Box::new(set), self.cell);
        let size = window.inner_size();
        raster.resize(size.width, size.height);
        Ok((window, surface, Terminal::new(raster)?))
    }

    /// `App::tick` when it is due. Besides `about_to_wait`, the events of
    /// [`tick_when`] ask: Windows runs its own loop while a window is dragged
    /// or resized, so `about_to_wait` waits for its end. (On macOS winit's run
    /// loop observer and timer are in the common modes, so it keeps running.)
    /// A window held still in that Windows loop sends nothing: no tick then.
    fn tick(&mut self, now: Instant) {
        if term::termination_requested() || self.error.is_some() {
            return;
        }
        let Some(app) = self.session.app() else {
            return;
        };
        if self.ticker.due(now) && app.running {
            if app.tick() {
                self.redraws.changed();
            }
            let size = self.terminal.as_ref().map(|t| t.backend().px_size());
            if size.is_some_and(|size| self.settling.settled(now, size)) {
                self.keep_window();
            }
        }
    }

    /// Note how the window is, for the next one.
    fn keep_window(&mut self) {
        let (Some(window), Some(terminal)) = (self.window.as_ref(), self.terminal.as_ref()) else {
            return;
        };
        let (w, h) = terminal.backend().px_size();
        let cells = grid::grid_size(w, h, self.cell);
        let stands = stands(window);
        if let Some(app) = self.session.app() {
            app.restore.window = Some(kept(app.restore.window, self.font, cells, stands));
        }
    }

    /// The keys for larger and smaller letters.
    fn zoom(&mut self, zoom: grid::Zoom) {
        let (Some(window), Some(terminal)) = (self.window.as_ref(), self.terminal.as_mut()) else {
            return;
        };
        let scale = window.scale_factor();
        let (from, to) = (self.font, grid::zoomed(self.font, zoom, scale));
        let mut said = crate::tr!("글자 크기 {to}", "Letter size {to}");
        if from != to {
            let size = window.inner_size();
            match zoomed(terminal, (from, to), scale, (size.width, size.height)) {
                Some(event) => {
                    self.font = to;
                    self.cells_changed(Some(event));
                    self.keep_window();
                }
                None => {
                    said = crate::tr!(
                        "창이 작아서 글자를 {to}(으)로 키울 수 없음: 창을 먼저 키우세요",
                        "No room for letters of size {to}: make the window larger first"
                    );
                }
            }
        }
        if let Some(app) = self.session.app() {
            app.status = Some(said);
        }
        self.redraws.changed();
    }

    /// What the app asked for while handling events or ticking: programs that
    /// need a terminal, and to quit. False once there is nothing left to do.
    fn settle(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if term::termination_requested() || self.error.is_some() {
            return false;
        }
        let Some(app) = self.session.app() else {
            return false;
        };
        // what needs a terminal is done in a box of its own
        if app.work_in_a_box() {
            self.redraws.changed();
        }
        if app.drop_osc52(crate::i18n::t(
            "복사하지 못함: 창에서는 OSC 52를 쓸 수 없음 (설정의 clipboard)",
            "Not copied: a window has no OSC 52 (see the clipboard setting)",
        )) {
            self.redraws.changed();
        }
        if !app.running {
            event_loop.exit();
            return false;
        }
        true
    }

    /// The modifiers held, as hdir counts them.
    fn held(&self) -> input::GuiMods {
        self.mods.mods(cfg!(target_os = "macos"))
    }

    /// The left Option is Alt: macOS's input method stays out of its chords.
    fn gate_ime(&mut self) {
        // elsewhere the input method is never switched after the window is made
        if !cfg!(target_os = "macos") {
            return;
        }
        let text = self.session.app().is_none_or(|app| app.takes_text());
        let alt = self.mods.keeps_ime_off(true);
        let begun = self.ime.composing();
        let made = self.ime.finished_by(alt, text);
        // asked only with a window, so what the gate remembers was applied
        if let Some(w) = &self.window
            && let Some(allowed) = self.ime.switch(alt, text)
        {
            w.set_ime_allowed(allowed);
            if begun && !allowed {
                macos_keys::forget_composition();
            }
        }
        if let Some(made) = made {
            self.type_made(&made);
            self.finish_syllable();
            self.show_made("");
        }
        // like what the input method had begun: not an answer to a question
        if !text && !self.loose.take().is_empty() {
            self.show_made("");
        }
    }

    /// Shows what the input method has `made` so far where the cursor is.
    fn show_made(&mut self, made: &str) {
        let shown = self.loose.shown(made);
        if let Some(t) = self.terminal.as_mut()
            && t.backend_mut().set_preedit(&shown)
        {
            self.redraws.changed();
        }
    }

    /// Types what the input method has `made` and is done with.
    fn type_made(&mut self, made: &str) {
        if self.redraws.accepts_input() {
            let done = self.loose.commit(made);
            self.feed(input::ime_commit_events(&done));
        }
    }

    /// Types what is kept of a syllable (see [`crate::gui::syllable`]).
    fn finish_syllable(&mut self) {
        let done = self.loose.take();
        if !done.is_empty() {
            self.feed(input::ime_commit_events(&done));
            self.show_made("");
        }
    }

    fn handle(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        if by_a_person(&event)
            && let Some(app) = self.session.app()
        {
            app.note_input();
        }
        match event {
            WindowEvent::CloseRequested => self.close_asked(QuitFrom::CloseButton, event_loop),
            WindowEvent::Occluded(false) => self.redraws.uncovered(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale_changed(scale_factor);
            }
            WindowEvent::Resized(size) => {
                let can_draw = grid::can_draw(size.width, size.height, self.cell);
                self.redraws.resized(can_draw);
                if !can_draw {
                    return; // minimized: there is no grid to draw
                }
                if let Some(t) = self.terminal.as_mut() {
                    t.backend_mut().resize(size.width, size.height);
                    // between two draws the window can go A -> B -> A: the
                    // renderer forgot A at B, so draw everything again
                    let Ok(()) = t.clear();
                }
                let ev = grid::resize_event(size.width, size.height, self.cell);
                self.feed(ev.into_iter().collect());
            }
            WindowEvent::ModifiersChanged(m) => {
                let old = self.held();
                self.mods.changed(&m);
                let new = self.held();
                self.gate_ime();
                // Alt or Ctrl held alone shows its key list; while input is
                // held back only a release gets through (it can only close)
                let accepts = self.redraws.accepts_input();
                let events = input::modifier_events(old, new)
                    .into_iter()
                    .filter(|e| accepts || input::is_modifier_release(e))
                    .collect();
                self.feed(events);
            }
            // a modifier let go while another window had the focus is never
            // reported: the list must not stay for it
            WindowEvent::Focused(false) => {
                self.finish_syllable();
                // (nor is a button let go there)
                let released = self.mouse.released();
                self.feed_mouse(released.into_iter().collect());
                let old = self.held();
                self.mods.left();
                self.ime.left();
                self.gate_ime();
                self.feed(input::modifier_events(old, input::GuiMods::default()));
            }
            back @ WindowEvent::Focused(true) => {
                if let Some(app) = self.session.app() {
                    window_returned(&back, app);
                }
                self.mods.returned(macos_keys::option_down());
                self.gate_ime();
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let mods = self.held();
                if !winit_keys::is_real_key(is_synthetic)
                    || !self.redraws.accepts_input()
                    || winit_keys::is_alt_code_digit(
                        &event.logical_key,
                        event.location,
                        mods,
                        cfg!(windows),
                    )
                {
                    return;
                }
                let state = winit_keys::key_state(event.state, event.repeat);
                if cfg!(target_os = "macos")
                    && state != input::KeyState::Released
                    && self.session.app().is_some_and(|app| app.takes_text())
                {
                    let cmd = self.mods.state().super_key();
                    let plain = winit_keys::plain_key(&event.logical_key, cmd, mods);
                    let (done, kept) = self.loose.key(plain);
                    // (else the input method may be composing: Shift is held)
                    if kept || !done.is_empty() {
                        self.feed(input::ime_commit_events(&done));
                        self.show_made("");
                    }
                    if kept {
                        return;
                    }
                }
                let cmd = self.mods.state().super_key();
                if state != input::KeyState::Released
                    && let Some(zoom) = winit_keys::zoom_of(
                        &event.logical_key,
                        cmd,
                        mods,
                        cfg!(target_os = "macos"),
                    )
                    && !(self.session.app()).is_some_and(|app| {
                        bound(&winit_keys::gui_key(&event.logical_key), mods, app)
                    })
                {
                    self.zoom(zoom);
                    return;
                }
                if state != input::KeyState::Released
                    && winit_keys::is_copy(
                        &event.logical_key,
                        event.physical_key,
                        self.mods.state().super_key(),
                        mods,
                        cfg!(target_os = "macos"),
                    )
                    && let Some(app) = self.session.app()
                    && app.chosen_text().is_some()
                {
                    // (a held key copies once)
                    if state == input::KeyState::Pressed {
                        app.copy_chosen();
                        self.redraws.changed();
                    }
                    return;
                }
                if state != input::KeyState::Released
                    && winit_keys::is_paste(
                        &event.logical_key,
                        event.physical_key,
                        self.mods.state().super_key(),
                        mods,
                        cfg!(target_os = "macos"),
                    )
                    && let Some(app) = self.session.app()
                    && app.takes_clipboard()
                {
                    // (a held key pastes once)
                    if state == input::KeyState::Pressed {
                        app.paste_from_clipboard();
                    }
                    return;
                }
                let key = winit_keys::typed_key(
                    &event.logical_key,
                    &key_without_modifiers(&event),
                    event.physical_key,
                    self.mods.state().super_key(),
                    mods,
                    cfg!(target_os = "macos"),
                );
                self.feed(input::key_events(&key, mods, state));
                // for the next key, which may be waiting already
                self.gate_ime();
            }
            // these come from inside winit's key handling. Switching there is
            // safe: winit checks for marked text before it queues a commit,
            // so turning the input method off does not lose it
            WindowEvent::Ime(ime) => {
                self.ime.heard(&ime);
                // (elsewhere it is never switched off, and commits them later)
                let text = !cfg!(target_os = "macos")
                    || self.session.app().is_none_or(|app| app.takes_text());
                if let Some(letters) = self.ime.held_back(&ime, text) {
                    if self.redraws.accepts_input() {
                        self.feed(input::ime_commit_events(letters));
                    }
                    // not switched off before winit is done with this key: it
                    // would come once more, as a key (see `about_to_wait`)
                    return;
                }
                // (one that has begun with Option down is finished once the
                // input method is done with the key, see `about_to_wait`)
                if !self.ime.composing() {
                    self.gate_ime();
                }
                let made = match &ime {
                    Ime::Preedit(text, _) => text.as_str(),
                    _ => "",
                };
                if let Ime::Commit(text) = &ime {
                    self.type_made(text);
                }
                self.show_made(made);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse.moved(position.x, position.y);
                let dragged = self.mouse.dragged(self.inner_px(), self.cell);
                self.feed_mouse(dragged.into_iter().collect());
                self.left_window();
            }
            WindowEvent::DroppedFile(path) => {
                if !dropped::is_own(&path, &self.own_drag) {
                    self.dropped.push(path, Instant::now());
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: winit::event::MouseButton::Left,
                ..
            } => {
                let released = self.mouse.released();
                self.feed_mouse(released.into_iter().collect());
            }
            WindowEvent::CursorLeft { .. } => self.mouse.left(),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button,
                ..
            } => {
                let pressed = winit_keys::button_of(button).and_then(|button| {
                    let mods = self.held_for_mouse();
                    self.mouse.pressed(button, mods, self.inner_px(), self.cell)
                });
                // (what is being typed was typed before)
                self.finish_syllable();
                self.feed_mouse(pressed.into_iter().collect());
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let mods = self.held_for_mouse();
                let window = self.inner_px();
                let turn = winit_keys::turn_of(delta);
                let turned = self.mouse.turned(turn, mods, window, self.cell);
                self.feed_mouse(turned);
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    /// Cmd is what Ctrl is elsewhere: it adds to what is selected.
    fn held_for_mouse(&self) -> input::GuiMods {
        let mut held = self.held();
        held.ctrl |= cfg!(target_os = "macos") && self.mods.state().super_key();
        held
    }

    /// The pointer went off the window with the left button down: the files
    /// it was on may be dragged on to another program.
    fn left_window(&mut self) {
        let inner = self.inner_px();
        if !self.redraws.accepts_input()
            || !(self.mouse.dragged_to()).is_some_and(|at| dropped::outside(at, inner))
        {
            return;
        }
        let Some(app) = self.session.app() else {
            return;
        };
        match app.drag_left_window(cfg!(windows)) {
            Left::Nothing => {}
            Left::Said => self.redraws.changed(),
            Left::Drag(paths) => self.drag_out(paths),
        }
    }

    #[cfg(windows)]
    fn drag_out(&mut self, paths: Vec<PathBuf>) {
        // the system's drag takes the button's release with it
        let released = self.mouse.released();
        self.feed_mouse(released.into_iter().collect());
        let Some(window) = self.window.clone() else {
            return;
        };
        let result = dragout_win::drag(&window, &paths);
        self.own_drag = paths;
        self.redraws.changed();
        if let (Err(why), Some(app)) = (result, self.session.app()) {
            app.status = Some(why);
        }
    }

    /// (the app gives nothing to drag here)
    #[cfg(not(windows))]
    fn drag_out(&mut self, _paths: Vec<PathBuf>) {}

    /// The files of a drop that is over go to the app.
    fn take_dropped(&mut self, now: Instant) {
        if !self.redraws.accepts_input() {
            return;
        }
        let Some(files) = self.dropped.take(now) else {
            return;
        };
        if let Some(app) = self.session.app() {
            app.dropped_files(files);
            self.redraws.changed();
        }
    }

    fn inner_px(&self) -> (u32, u32) {
        let size = self.window.as_ref().map(|w| w.inner_size());
        size.map_or((0, 0), |s| (s.width, s.height))
    }

    fn feed_mouse(&mut self, events: Vec<Event>) {
        if !events.is_empty() && self.redraws.accepts_input() {
            self.feed(events);
        }
    }

    /// The window moved to a display with another scale.
    fn scale_changed(&mut self, scale_factor: f64) {
        let (Some(window), Some(terminal)) = (self.window.as_ref(), self.terminal.as_mut()) else {
            return;
        };
        let size = window.inner_size();
        let event = rescaled(terminal, self.font, scale_factor, (size.width, size.height));
        self.cells_changed(event);
    }

    /// The letters have another size, the window has not; `event` tells the
    /// app of its new grid.
    fn cells_changed(&mut self, event: Option<Event>) {
        let (Some(window), Some(terminal)) = (self.window.as_ref(), self.terminal.as_ref()) else {
            return;
        };
        let size = window.inner_size();
        self.cell = terminal.backend().cell_size();
        let (min_w, min_h) = grid::min_window_px(self.cell);
        if min_w > 0 && min_h > 0 {
            window.set_min_inner_size(Some(PhysicalSize::new(min_w, min_h)));
        }
        self.redraws
            .resized(grid::can_draw(size.width, size.height, self.cell));
        // a `Resized` usually follows, but not when the pixel size is the same
        self.feed(event.into_iter().collect());
    }

    fn feed(&mut self, events: Vec<Event>) {
        let Some(app) = self.session.app() else {
            return;
        };
        if handle_until(events, term::termination_requested, |e| app.handle_event(e)) {
            self.redraws.changed();
        }
    }

    /// The window's close button, or the application menu's Quit (macOS).
    fn close_asked(&mut self, from: QuitFrom, event_loop: &ActiveEventLoop) {
        let minimized = self
            .window
            .as_ref()
            .is_some_and(|w| w.is_minimized() == Some(true));
        match quit_asked(from, &mut self.redraws, minimized) {
            // asks like F10; `about_to_wait` closes once it is answered
            Close::Ask { restore } => {
                if let Some(app) = self.session.app() {
                    app.request_quit();
                }
                if restore && let Some(w) = &self.window {
                    // a minimized window cannot show the question
                    w.set_minimized(false);
                    w.focus_window();
                }
            }
            // no working picture: nobody can see a question, so the console
            // is told what is cut short
            Close::Exit => {
                self.session.close_unasked(&mut std::io::stderr());
                event_loop.exit();
            }
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, e: anyhow::Error) {
        self.error = Some(e);
        event_loop.exit();
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(window), Some(terminal), Some(surface)) = (
            self.window.as_ref(),
            self.terminal.as_mut(),
            self.surface.as_mut(),
        ) else {
            return;
        };
        let size = window.inner_size();
        let can_draw = grid::can_draw(size.width, size.height, self.cell);
        let Plan::Draw { full } = self.redraws.begin(Instant::now(), can_draw) else {
            return;
        };
        let raster = terminal.backend_mut();
        if raster.px_size() != (size.width, size.height) {
            // the window changed since the last Resized event we handled
            raster.resize(size.width, size.height);
            let Ok(()) = terminal.clear();
        } else if full {
            raster.invalidate();
        }
        let Some(app) = self.session.app() else {
            return;
        };
        draw_app(terminal, app);
        // the list of an input method opens beside the text
        if let Some((x, y)) = terminal.backend().cursor()
            && self.ime_at.replace((x, y, self.cell)) != Some((x, y, self.cell))
        {
            let CellSize { w, h } = self.cell;
            window.set_ime_cursor_area(
                PhysicalPosition::new(u32::from(x) * w, u32::from(y) * h),
                PhysicalSize::new(w, h),
            );
        }
        match present(surface, terminal.backend_mut(), &mut self.surface_size) {
            Ok(()) => {
                self.redraws.shown();
                self.dump_first_frame();
            }
            Err(e) => {
                note(format!("the picture could not be shown: {e:#}"));
                // the screen may hold anything now: size and contents are suspect
                self.surface_size = None;
                terminal.backend_mut().invalidate();
                if self.redraws.failed(Instant::now()) == Action::GiveUp {
                    self.fail(
                        event_loop,
                        e.context("the window cannot be drawn (it kept failing)"),
                    );
                }
            }
        }
    }

    fn dump_first_frame(&mut self) {
        let Some(t) = self.terminal.as_ref() else {
            return;
        };
        if self.dumped || std::env::var_os("HDIR_GUI_DEBUG").is_none() {
            return;
        }
        // proof of a first frame when nobody can look at the window
        self.dumped = true;
        let r = t.backend();
        let size = ratatui::backend::Backend::size(r).unwrap_or_default();
        note(format!(
            "{}x{} cells, {}x{} px each\n{}",
            size.width,
            size.height,
            self.cell.w,
            self.cell.h,
            r.text()
        ));
    }
}

/// The app's screen in the window: its picture shaped by the window's cells
/// and laid over the half blocks.
fn draw_app(terminal: &mut Terminal<Raster>, app: &mut App) {
    let cell = terminal.backend().cell_size();
    app.set_cell_size((cell.w, cell.h));
    draw_screen(terminal, |f| {
        app.draw(f);
        app.picture_shown().cloned()
    });
}

/// Softbuffer's error is not `Send`, so it goes through its message.
fn sb_err(e: softbuffer::SoftBufferError) -> anyhow::Error {
    anyhow!("{e}")
}

/// The key as if no modifier were held.
fn key_without_modifiers(event: &winit::event::KeyEvent) -> Key {
    #[cfg(target_os = "macos")]
    {
        use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
        event.key_without_modifiers()
    }
    // only macOS asks (see [`winit_keys::typed_key`])
    #[cfg(not(target_os = "macos"))]
    {
        event.logical_key.clone()
    }
}

fn load_winit_icon(preferred_size: u32) -> Option<Icon> {
    let decoded = icon::app_icon(preferred_size)?;
    Icon::from_rgba(decoded.rgba, decoded.width, decoded.height).ok()
}

fn window_title() -> String {
    format!("{} v{}", crate::APP_NAME, crate::VERSION)
}

fn window_attributes() -> WindowAttributes {
    let attrs = WindowAttributes::default()
        .with_title(window_title())
        .with_inner_size(PhysicalSize::new(1000u32, 600u32))
        .with_window_icon(load_winit_icon(32));
    #[cfg(windows)]
    let attrs = {
        use winit::platform::windows::WindowAttributesExtWindows;
        attrs.with_taskbar_icon(load_winit_icon(64))
    };
    // the left Option is Alt, as hdir's keys need; the right one still types
    // symbols and accents
    #[cfg(target_os = "macos")]
    let attrs = {
        use winit::platform::macos::WindowAttributesExtMacOS;
        attrs
            .with_option_as_alt(winit_keys::OPTION_AS_ALT)
            // the press that brings the window to the front is for that alone
            .with_accepts_first_mouse(false)
    };
    attrs
}

/// Copy what changed to the surface and show it. Only what softbuffer reports
/// is detected: on Windows its `present` ignores a failed `BitBlt` and
/// panics when it cannot allocate the buffer (the panic is turned into an
/// error in `hdir-gui`'s `main`), so a picture that never reaches the screen
/// there goes unnoticed. The surface's buffer holds
/// the last picture shown only when it says its age is 1 (Win32 and X11 after
/// a first present); on Wayland (two buffers) and macOS (a new buffer each
/// time) it does not, and then the whole picture is copied.
fn present(
    surface: &mut Surface,
    raster: &mut Raster,
    surface_size: &mut Option<(u32, u32)>,
) -> anyhow::Result<()> {
    let (w, h) = raster.px_size();
    let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
        return Ok(());
    };
    if *surface_size != Some((w, h)) {
        surface.resize(nw, nh).map_err(sb_err)?;
        *surface_size = Some((w, h));
        raster.invalidate(); // a new buffer holds nothing
    }
    let damage = raster.damage();
    if damage == Damage::None {
        return Ok(());
    }
    let mut buffer = surface.buffer_mut().map_err(sb_err)?;
    if buffer.len() != raster.pixels().len() {
        return Err(anyhow!(
            "the surface has {} pixels, the picture {}",
            buffer.len(),
            raster.pixels().len()
        ));
    }
    match damage {
        Damage::Rects(rects) if buffer.age() == 1 => {
            copy_rects(&mut buffer, raster.pixels(), w as usize, &rects);
            let shown: Vec<softbuffer::Rect> = rects
                .iter()
                .filter_map(|r| {
                    Some(softbuffer::Rect {
                        x: r.x,
                        y: r.y,
                        width: NonZeroU32::new(r.w)?,
                        height: NonZeroU32::new(r.h)?,
                    })
                })
                .collect();
            buffer.present_with_damage(&shown).map_err(sb_err)?;
        }
        _ => {
            buffer.copy_from_slice(raster.pixels());
            buffer.present().map_err(sb_err)?;
        }
    }
    raster.clear_damage();
    Ok(())
}

impl ApplicationHandler for Gui<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        match self.create(event_loop) {
            Ok((window, surface, terminal)) => {
                window.request_redraw();
                #[cfg(target_os = "macos")]
                {
                    self.menu_quit = MenuQuit::install();
                }
                self.window = Some(window);
                self.surface = Some(surface);
                self.terminal = Some(terminal);
            }
            Err(e) => self.fail(event_loop, e),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let when = tick_when(&event);
        let drawing = matches!(event, WindowEvent::RedrawRequested);
        in_order(
            self,
            when,
            |gui| gui.handle(event_loop, event),
            |gui| {
                gui.tick(Instant::now());
                // `about_to_wait` may not come to do this or to ask for the
                // picture; a redraw request is drawing already
                if !drawing
                    && gui.settle(event_loop)
                    && gui.redraws.should_request(Instant::now())
                    && let Some(w) = &gui.window
                {
                    w.request_redraw();
                }
            },
        );
    }

    /// The last call of the loop. On macOS the Dock's Quit and log-out end
    /// the process without `run_app` returning: this is all that still runs.
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // false when AppKit ends the process: the Dock's Quit, log-out
        let loop_asked = event_loop.exiting();
        let process_ends_here = cfg!(target_os = "macos");
        let signalled = term::termination_requested();
        if process_ends_here {
            // the steps may wait (jobs, uploads): no dead window meanwhile.
            // Ctrl+C ends the process at once from here on, as when the loop
            // returns
            if let Some(w) = &self.window {
                w.set_visible(false);
            }
            self.caught = None;
        }
        // where the loop returns, `run` hands the error to the caller
        let result = match self.error.take() {
            Some(e) if process_ends_here => Err(e),
            kept => {
                self.error = kept;
                Ok(())
            }
        };
        self.session.exiting(
            result,
            process_ends_here,
            loop_asked,
            signalled,
            crate::preview_hook::kill_live,
        );
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        if self.menu_quit.as_ref().is_some_and(MenuQuit::take) {
            self.close_asked(QuitFrom::MenuQuit, event_loop);
        }
        let Some(app) = self.session.app() else {
            return;
        };
        if term::termination_requested() {
            app.terminate();
            event_loop.exit();
            return;
        }
        if self.error.is_some() {
            return;
        }
        let now = Instant::now();
        // (what a drag of our own brought back has been seen by now)
        self.own_drag.clear();
        self.take_dropped(now);
        self.tick(now);
        self.mods.asked_again(macos_keys::option_down);
        // after every key and tick: what takes the next key may have changed
        self.gate_ime();
        if !self.settle(event_loop) {
            return;
        }
        if self.redraws.should_request(now)
            && let Some(w) = &self.window
        {
            w.request_redraw();
        }
        if let Some(app) = self.session.app() {
            self.ticker.no_later(now + app.next_look());
        }
        if let Some(due) = self.dropped.due().filter(|&due| due > now) {
            self.ticker.no_later(due);
        }
        let wake = self.redraws.wake(now, self.ticker.next);
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }
}

/// Whether a person did this in the window. Not all of it reaches
/// `App::handle_event`: the mouse that only moves, a syllable being made, the
/// keys for the size of the letters.
fn by_a_person(event: &WindowEvent) -> bool {
    match event {
        WindowEvent::KeyboardInput {
            event,
            is_synthetic,
            ..
        } => !is_synthetic && event.state == ElementState::Pressed,
        WindowEvent::MouseInput { state, .. } => *state == ElementState::Pressed,
        WindowEvent::MouseWheel { .. } | WindowEvent::CursorMoved { .. } => true,
        // (an empty one also comes when the input method is turned on or off)
        WindowEvent::Ime(Ime::Preedit(text, _) | Ime::Commit(text)) => !text.is_empty(),
        _ => false,
    }
}

/// The window has the focus again.
fn window_returned(event: &WindowEvent, app: &mut crate::app::App) {
    if matches!(event, WindowEvent::Focused(true)) {
        app.note_return();
    }
}

#[cfg(test)]
mod tests {
    use super::super::fakefont::FakeFont;
    use super::*;
    use crate::gui::raster::draw_frame;
    use std::cell::Cell;

    #[test]
    fn a_note_nobody_can_read_is_dropped_not_a_panic() {
        struct Closed;
        impl std::io::Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        super::note_to(&mut Closed, "a font was skipped");
        let mut out = Vec::new();
        super::note_to(&mut out, "글꼴 'x'");
        assert_eq!(out, "hdir-gui: 글꼴 'x'\n".as_bytes());
    }

    #[test]
    fn only_what_a_person_does_in_the_window_ends_the_rest() {
        let device_id = winit::event::DeviceId::dummy();
        let position = PhysicalPosition::new(10.0, 20.0);
        let button = |state| WindowEvent::MouseInput {
            device_id,
            state,
            button: winit::event::MouseButton::Left,
        };
        let made = |text: &str| WindowEvent::Ime(Ime::Preedit(text.into(), None));
        for event in [
            WindowEvent::CursorMoved {
                device_id,
                position,
            },
            WindowEvent::MouseWheel {
                device_id,
                delta: winit::event::MouseScrollDelta::LineDelta(0.0, 1.0),
                phase: winit::event::TouchPhase::Moved,
            },
            button(ElementState::Pressed),
            made("ㅎ"),
            WindowEvent::Ime(Ime::Commit("한".into())),
        ] {
            assert!(by_a_person(&event), "{event:?}");
        }
        for event in [
            button(ElementState::Released),
            made(""),
            WindowEvent::Ime(Ime::Enabled),
            WindowEvent::Focused(true),
            WindowEvent::Focused(false),
            WindowEvent::Occluded(false),
            WindowEvent::Resized(PhysicalSize::new(800, 600)),
            WindowEvent::Moved(PhysicalPosition::new(1, 2)),
            WindowEvent::RedrawRequested,
        ] {
            assert!(!by_a_person(&event), "{event:?}");
        }
    }

    #[test]
    fn the_focus_coming_back_is_one_return_and_leaving_is_none() {
        let t = tempfile::tempdir().unwrap();
        let mut app = crate::app::App::new(t.path().to_path_buf(), t.path().to_path_buf());
        window_returned(&WindowEvent::Focused(false), &mut app);
        assert_eq!(app.returns, 0);
        window_returned(&WindowEvent::Focused(true), &mut app);
        assert_eq!(app.returns, 1);
    }

    #[test]
    fn nothing_is_handled_once_the_end_was_asked_for() {
        let seen = Cell::new(0);
        // the end is asked for while the first of three is handled
        let changed = handle_until(
            [1, 2, 3],
            || seen.get() > 0,
            |_| {
                seen.set(seen.get() + 1);
                true
            },
        );
        assert!(changed);
        assert_eq!(seen.get(), 1);
        assert!(!handle_until([1], || true, |_| panic!("not handled")));
        assert!(!handle_until([1, 2], || false, |_| false));
    }

    fn fake_terminal(scale: f64, size: (u32, u32)) -> Terminal<Raster> {
        let px = grid::font_px(grid::FONT, scale);
        let cell = CellSize { w: px / 2, h: px };
        let mut raster = Raster::new(Box::new(FakeFont::new(cell.w, cell.h)), cell);
        raster.resize(size.0, size.1);
        Terminal::new(raster).unwrap()
    }

    fn paint(t: &mut Terminal<Raster>) {
        draw_frame(t, |f| {
            f.buffer_mut()
                .set_string(0, 0, "abc 한글", ratatui::style::Style::new());
        });
    }

    #[test]
    fn the_app_is_drawn_with_its_picture_laid_over_and_blocks_have_none() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent};
        use std::time::{Duration, Instant};
        let t = tempfile::tempdir().unwrap();
        let img = image::RgbaImage::from_pixel(2000, 1000, image::Rgba([255, 0, 0, 255]));
        img.save(t.path().join("그림 it's.png")).unwrap();
        for (config, real) in [("", true), ("image_preview = \"blocks\"\n", false)] {
            let cfg = tempfile::tempdir().unwrap();
            std::fs::write(cfg.path().join("config.toml"), config).unwrap();
            let mut app = crate::app::App::new(t.path().to_path_buf(), t.path().to_path_buf());
            app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
            app.show_in_window();
            let mut terminal = fake_terminal(1.0, (1000, 600));
            let start = Instant::now();
            // down from `..` to the file, and F3
            for code in [KeyCode::Down, KeyCode::F(3)] {
                app.handle_event(Event::Key(KeyEvent::from(code)));
            }
            let loading = |app: &crate::app::App| {
                let v = app.viewer.as_ref().expect("viewer");
                v.content == crate::viewer::Content::Loading
            };
            while loading(&app) {
                assert!(start.elapsed() < Duration::from_secs(30), "no picture");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            draw_app(&mut terminal, &mut app);
            let shown = app.picture_shown().cloned();
            assert_eq!(shown.is_some(), real, "{config}");
            let Some(shown) = shown else {
                continue;
            };
            assert_eq!(shown.picture.thumb_width, 1280);
            // cells of 10×20: the area has the shape of 2:1 in pixels
            let (w, h) = (
                u32::from(shown.area.width) * 10,
                u32::from(shown.area.height) * 20,
            );
            assert!(w.abs_diff(h * 2) <= 40, "{w}×{h}");
            let raster = terminal.backend();
            let (x, y) = (
                u32::from(shown.area.x) * 10 + w / 2,
                u32::from(shown.area.y) * 20 + h / 2,
            );
            assert_eq!(raster.pixels()[(y * 1000 + x) as usize], 0xFF0000);
        }
    }

    #[test]
    fn a_scale_change_gives_new_cells_grid_and_an_empty_glyph_cache() {
        let size = (800, 400);
        let mut t = fake_terminal(1.0, size);
        paint(&mut t);
        assert!(t.backend().cache_len() > 0);

        let ev = rescaled(&mut t, grid::FONT, 2.0, size);
        assert_eq!(t.backend().cell_size(), CellSize { w: 20, h: 40 });
        assert_eq!(ev, Some(Event::Resize(40, 10)));
        assert_eq!(t.backend().cache_len(), 0, "no mask of the old scale");
        assert_eq!(t.backend().damage(), Damage::Full);

        // the Resized that follows, with the window's new pixel size
        let size = (1600, 800);
        t.backend_mut().resize(size.0, size.1);
        t.clear().unwrap();
        paint(&mut t);
        assert_eq!(t.size().unwrap(), ratatui::layout::Size::new(80, 20));
        let mut fresh = fake_terminal(2.0, size);
        paint(&mut fresh);
        assert_eq!(t.backend().pixels(), fresh.backend().pixels());
    }

    #[test]
    fn a_scale_change_back_and_an_unchanged_size_still_redraw_right() {
        let size = (800, 400);
        let mut t = fake_terminal(2.0, size);
        paint(&mut t);
        // no Resized follows when the window keeps its pixel size
        let ev = rescaled(&mut t, grid::FONT, 1.0, size);
        assert_eq!(ev, Some(Event::Resize(80, 20)));
        paint(&mut t);
        let mut fresh = fake_terminal(1.0, size);
        paint(&mut fresh);
        assert_eq!(t.backend().pixels(), fresh.backend().pixels());
    }

    #[test]
    fn larger_letters_are_fewer_in_a_window_that_keeps_its_size() {
        let size = (800, 400);
        let mut t = fake_terminal(1.0, size);
        paint(&mut t);
        let ev = zoomed(&mut t, (20, 16), 1.0, size);
        assert_eq!(ev, Some(Event::Resize(100, 25)));
        assert_eq!(t.backend().px_size(), size);
        assert_eq!(t.backend().damage(), Damage::Full);
        let ev = zoomed(&mut t, (16, 40), 1.0, size);
        assert_eq!(ev, Some(Event::Resize(40, 10)));
        // one more step has no room: nothing changes
        assert_eq!(zoomed(&mut t, (40, 48), 1.0, size), None);
        assert_eq!(t.backend().cell_size(), CellSize { w: 20, h: 40 });
        // but smaller ones always may be had
        assert!(zoomed(&mut t, (40, 36), 1.0, (100, 60)).is_some());
    }

    #[test]
    fn a_key_the_user_has_bound_is_not_the_windows() {
        let t = tempfile::tempdir().unwrap();
        let mut app = crate::app::App::new(t.path().to_path_buf(), t.path().to_path_buf());
        let ctrl = input::GuiMods {
            ctrl: true,
            ..Default::default()
        };
        let key = |s: &str| input::GuiKey::Text(s.into());
        for preset in ["mdir", "vim"] {
            app.settings.keymap = crate::keymap::Keymap::preset(preset).unwrap();
            for text in ["+", "=", "-", "0"] {
                assert!(!bound(&key(text), ctrl, &app), "{preset} {text}");
            }
        }
        let own = "[keys.bind]\nhelp = \"Ctrl+-\"\n";
        std::fs::write(t.path().join("config.toml"), own).unwrap();
        app.settings = crate::config::load_settings(Some(t.path()));
        assert!(
            app.settings.warnings.is_empty(),
            "{:?}",
            app.settings.warnings
        );
        assert!(bound(&key("-"), ctrl, &app));
        assert!(!bound(&key("="), ctrl, &app));
        // hdir's own `-`, which Cmd is held with on a Mac
        assert!(!bound(&key("-"), input::GuiMods::default(), &app));
    }

    #[test]
    fn a_size_counts_once_it_has_stayed_for_a_moment() {
        let mut s = Settling::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!s.settled(at(0), (800, 400)));
        assert!(!s.settled(at(400), (800, 400)));
        // dragged on
        assert!(!s.settled(at(600), (810, 400)));
        assert!(!s.settled(at(1000), (810, 400)));
        assert!(s.settled(at(1100), (810, 400)));
        assert!(!s.settled(at(1700), (810, 400)), "once");
        assert!(!s.settled(at(1800), (800, 400)));
        assert!(s.settled(at(2300), (800, 400)));
    }

    #[test]
    fn a_maximized_or_full_window_keeps_the_size_it_had_before() {
        let free = kept(None, 20, (120, 35), Stands::Free);
        assert_eq!(free, Kept::sized(20, 120, 35));
        let max = kept(Some(free), 24, (200, 60), Stands::Maximized);
        assert_eq!((max.cols, max.rows, max.maximized), (120, 35, true));
        assert_eq!(max.font, 24);
        // full screen from there, and back to a free one
        assert_eq!(kept(Some(max), 24, (210, 64), Stands::Apart), max);
        let free = kept(Some(max), 24, (90, 30), Stands::Free);
        assert_eq!((free.cols, free.rows, free.maximized), (90, 30, false));
        // one that was maximized from the start
        let max = kept(None, 20, (200, 60), Stands::Maximized);
        assert_eq!((max.cols, max.rows, max.maximized), (COLS, ROWS, true));
    }

    #[test]
    fn a_resize_and_a_move_tick_after_they_are_handled_a_redraw_before() {
        let at = winit::dpi::PhysicalPosition::new(10, 20);
        let resized = WindowEvent::Resized(PhysicalSize::new(800, 600));
        assert_eq!(tick_when(&resized), TickWhen::After);
        // Windows sends only this while the title bar is dragged
        assert_eq!(tick_when(&WindowEvent::Moved(at)), TickWhen::After);
        // what the tick changed has to be in the picture about to be drawn
        assert_eq!(tick_when(&WindowEvent::RedrawRequested), TickWhen::Before);
        assert_eq!(tick_when(&WindowEvent::Focused(true)), TickWhen::Never);
        assert_eq!(tick_when(&WindowEvent::CloseRequested), TickWhen::Never);
    }

    #[test]
    fn the_event_and_the_tick_run_in_the_order_asked() {
        let run = |when| {
            let mut seen = Vec::new();
            in_order(&mut seen, when, |s| s.push("event"), |s| s.push("tick"));
            seen
        };
        assert_eq!(run(TickWhen::Before), ["tick", "event"]);
        assert_eq!(run(TickWhen::After), ["event", "tick"]);
        assert_eq!(run(TickWhen::Never), ["event"]);
    }

    #[test]
    fn a_tick_is_due_once_per_interval_however_often_it_is_asked() {
        let start = Instant::now();
        let mut ticker = Ticker { next: start };
        assert!(ticker.due(start));
        for ms in [0, 1, 20, 49] {
            assert!(!ticker.due(start + Duration::from_millis(ms)), "{ms} ms");
        }
        assert_eq!(ticker.next, start + TICK, "asking early does not move it");
        ticker.no_later(start + TICK * 2);
        assert_eq!(ticker.next, start + TICK, "never later");
        assert!(ticker.due(start + TICK));
        // a long stall gives one tick, not a burst
        let late = start + Duration::from_secs(5);
        assert!(ticker.due(late));
        assert!(!ticker.due(late));
    }

    #[test]
    fn window_title_includes_app_name_and_version() {
        assert_eq!(window_title(), format!("hdir v{}", crate::VERSION));
    }
}
