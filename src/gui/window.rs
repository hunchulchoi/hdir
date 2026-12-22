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
use winit::dpi::PhysicalSize;
use winit::event::{Ime, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::ModifiersState;
use winit::window::{Icon, Window, WindowAttributes, WindowId};

use super::ending::{QuitFrom, Session, quit_asked};
use super::font::{self, FONT_ENV, FontChoice};
use super::fontset::FontSet;
use super::grid::{self, CellSize};
use super::icon;
use super::input;
#[cfg(target_os = "macos")]
use super::macos_menu::MenuQuit;
use super::picture::{Action, Close, Plan, Redraws};
use super::raster::{Damage, Raster, copy_rects, draw_frame};
use super::winit_keys;
use crate::term;

/// Initial size in cells.
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// How often `App::tick` runs (background loads, clock, uploads).
const TICK: Duration = Duration::from_millis(50);

type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

/// Font files read into memory (the renderer owns them from then on).
pub struct LoadedFonts {
    regular: Vec<Vec<u8>>,
    bold: Vec<Vec<u8>>,
    /// Read only when a character needs it (see [`FontSet::with_fallback`]).
    lazy: Option<PathBuf>,
    /// The main font is a Nerd Font: `icons = auto` means on.
    pub nerd: bool,
}

/// Find and read the fonts (blocking file reads, once, before the window).
/// The files are read, not memory-mapped: a mapping needs `unsafe` and breaks
/// when the file changes underneath, and the fonts are a few MB.
pub fn load_fonts() -> anyhow::Result<LoadedFonts> {
    let env = |k: &str| std::env::var(k).ok();
    let (local, system) = font::font_dirs(&env);
    let custom = env(FONT_ENV).map(PathBuf::from);
    let is_file = |p: &std::path::Path| p.is_file();
    if let Some(note) = font::custom_font_problem(custom.as_deref(), &is_file) {
        eprintln!("hdir-gui: {note}");
    }
    let choice = font::choose_fonts(local.as_deref(), system.as_deref(), custom.as_deref(), &is_file)
        .ok_or_else(|| {
            anyhow!(
                "no monospace font found (tried D2Coding Nerd Font, D2Coding, Consolas); set {FONT_ENV} to a .ttf file"
            )
        })?;
    let FontChoice {
        regular,
        bold,
        lazy,
        nerd,
    } = choice;
    let read = |paths: Vec<PathBuf>| -> Vec<Option<Vec<u8>>> {
        paths
            .into_iter()
            .map(|p| match std::fs::read(&p) {
                Ok(data) => Some(data),
                Err(e) => {
                    eprintln!("hdir-gui: {}: {e}", p.display());
                    None
                }
            })
            .collect()
    };
    let regular = read(regular);
    // when the main font cannot be read a fallback becomes the main font
    let main_loaded = regular.first().is_some_and(Option::is_some);
    let loaded = LoadedFonts {
        regular: regular.into_iter().flatten().collect(),
        bold: read(bold).into_iter().flatten().collect(),
        lazy,
        nerd: font::effective_nerd(nerd, main_loaded),
    };
    if loaded.regular.is_empty() {
        return Err(anyhow!("could not read any font file"));
    }
    Ok(loaded)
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
        redraws: Redraws::new(),
        mods: ModifiersState::empty(),
        dumped: false,
        #[cfg(target_os = "macos")]
        menu_quit: None,
        next_tick: Instant::now(),
        error: None,
    };
    let ran = event_loop.run_app(&mut gui);
    // the wait for uploads after this can be cut short by a second signal
    // (an unwind out of the loop drops it too)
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
    /// Every decision about when and how to draw; this file carries them out.
    redraws: Redraws,
    mods: ModifiersState,
    dumped: bool,
    /// Cmd+Q and the application menu's Quit.
    #[cfg(target_os = "macos")]
    menu_quit: Option<MenuQuit>,
    next_tick: Instant,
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
        window.set_ime_allowed(true);
        let fonts = self.fonts.take().context("the fonts were already used")?;
        let mut set = FontSet::new(
            fonts.regular,
            fonts.bold,
            grid::font_px(window.scale_factor()),
        )?;
        if let Some(path) = fonts.lazy {
            set = set.with_fallback(Box::new(move || match std::fs::read(&path) {
                Ok(data) => Some(data),
                Err(e) => {
                    eprintln!("hdir-gui: {}: {e}", path.display());
                    None
                }
            }));
        }
        self.cell = set.cell_size();
        if self.cell.w == 0 {
            return Err(anyhow!("the font has no usable width"));
        }
        let (w, h) = grid::window_px(COLS, ROWS, self.cell);
        if w > 0 && h > 0 {
            let _ = window.request_inner_size(PhysicalSize::new(w, h));
        }
        let (min_w, min_h) = grid::min_window_px(self.cell);
        if min_w > 0 && min_h > 0 {
            window.set_min_inner_size(Some(PhysicalSize::new(min_w, min_h)));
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
        draw_frame(terminal, |f| app.draw(f));
        match present(surface, terminal.backend_mut(), &mut self.surface_size) {
            Ok(()) => {
                self.redraws.shown();
                self.dump_first_frame();
            }
            Err(e) => {
                eprintln!("hdir-gui: the picture could not be shown: {e:#}");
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
        eprintln!(
            "hdir-gui: {}x{} cells, {}x{} px each\n{}",
            size.width,
            size.height,
            self.cell.w,
            self.cell.h,
            r.text()
        );
    }
}

/// Softbuffer's error is not `Send`, so it goes through its message.
fn sb_err(e: softbuffer::SoftBufferError) -> anyhow::Error {
    anyhow!("{e}")
}

fn load_winit_icon(preferred_size: u32) -> Option<Icon> {
    let decoded = icon::app_icon(preferred_size)?;
    Icon::from_rgba(decoded.rgba, decoded.width, decoded.height).ok()
}

fn window_attributes() -> WindowAttributes {
    let attrs = WindowAttributes::default()
        .with_title("hdir")
        .with_inner_size(PhysicalSize::new(1000u32, 600u32))
        .with_window_icon(load_winit_icon(32));
    #[cfg(windows)]
    let attrs = {
        use winit::platform::windows::WindowAttributesExtWindows;
        attrs.with_taskbar_icon(load_winit_icon(64))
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
        match event {
            WindowEvent::CloseRequested => self.close_asked(QuitFrom::CloseButton, event_loop),
            WindowEvent::Occluded(false) => self.redraws.uncovered(),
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
                let (old, new) = (
                    winit_keys::gui_mods(self.mods),
                    winit_keys::gui_mods(m.state()),
                );
                self.mods = m.state();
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
                let old = winit_keys::gui_mods(self.mods);
                self.mods = ModifiersState::empty();
                self.feed(input::modifier_events(old, input::GuiMods::default()));
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let mods = winit_keys::gui_mods(self.mods);
                if !winit_keys::is_real_key(is_synthetic)
                    || !self.redraws.accepts_input()
                    || winit_keys::is_alt_code_digit(&event.logical_key, event.location, mods)
                {
                    return;
                }
                let key = winit_keys::gui_key(&event.logical_key);
                let state = winit_keys::key_state(event.state, event.repeat);
                self.feed(input::key_events(&key, mods, state));
            }
            WindowEvent::Ime(Ime::Commit(text)) if self.redraws.accepts_input() => {
                self.feed(input::ime_commit_events(&text));
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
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
            // The signal handlers go first, as when the loop returns: a
            // signal during these steps ends the process at once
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
        if now >= self.next_tick {
            if app.tick() {
                self.redraws.changed();
            }
            self.next_tick = now + TICK;
        }
        // edit / shell / master / run need a terminal to suspend into
        if app.cancel_pending_actions(&crate::tr!(
            "GUI에서는 아직 지원하지 않음 (HDIR-159)",
            "Not supported in the GUI yet (HDIR-159)"
        )) {
            self.redraws.changed();
        }
        if !app.running {
            event_loop.exit();
            return;
        }
        if self.redraws.should_request(now)
            && let Some(w) = &self.window
        {
            w.request_redraw();
        }
        let wake = self.redraws.wake(now, self.next_tick);
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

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
}
