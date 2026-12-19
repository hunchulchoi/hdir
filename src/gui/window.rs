//! The native window: winit for the window and input, ratatui-wgpu to draw
//! the same [`App`] screen the terminal shows. Thin on purpose; the logic that
//! can be tested without a window lives in the sibling modules.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use ratatui::Terminal;
use ratatui::crossterm::event::Event;
use ratatui_wgpu::ratatui_core::style::Color;
use ratatui_wgpu::shaders::DefaultPostProcessor;
use ratatui_wgpu::wgpu::{
    Backends, CommandEncoder, Device, Instance, InstanceDescriptor, InstanceFlags, Queue,
    SurfaceConfiguration, TextureView,
};
use ratatui_wgpu::{Builder, ColorTable, Dimensions, Font, PostProcessor, WgpuBackend};
use unicode_width::UnicodeWidthChar;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{Ime, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::ModifiersState;
use winit::window::{Window, WindowAttributes, WindowId};

use super::font::{self, FONT_ENV, FontChoice};
use super::gpu::{self, Gpu};
use super::grid::{self, CellSize};
use super::health::{Action, Health};
use super::input;
use super::palette::dos_palette;
use super::wide;
use super::winit_keys;
use crate::app::App;

/// Initial size in cells.
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// How often `App::tick` runs (background loads, clock, uploads).
const TICK: Duration = Duration::from_millis(50);
/// Env var choosing the graphics API (`dx12`, `vulkan`, `all`).
const BACKEND_ENV: &str = "HDIR_GUI_BACKEND";

type GuiTerminal = Terminal<WgpuBackend<'static, 'static, Tracked>>;

/// What the renderer did, seen from the post processor (the only place that
/// learns whether a frame was really acquired).
#[derive(Default)]
struct Shared {
    /// Frames that reached `process`, i.e. were presented.
    presented: AtomicU64,
    /// The GPU device was reported lost.
    lost: AtomicBool,
    /// Draw even when no cell changed, so a missed frame shows up as a draw
    /// without `process`.
    armed: AtomicBool,
}

/// The stock post processor plus bookkeeping in [`Shared`].
struct Tracked {
    inner: DefaultPostProcessor,
    shared: Arc<Shared>,
}

impl PostProcessor for Tracked {
    type UserData = Arc<Shared>;

    fn compile(
        device: &Device,
        text_view: &TextureView,
        surface_config: &SurfaceConfiguration,
        shared: Self::UserData,
    ) -> Self {
        let lost = Arc::clone(&shared);
        device.set_device_lost_callback(move |_, _| lost.lost.store(true, Ordering::SeqCst));
        Self {
            inner: DefaultPostProcessor::compile(device, text_view, surface_config, ()),
            shared,
        }
    }

    fn resize(
        &mut self,
        device: &Device,
        text_view: &TextureView,
        surface_config: &SurfaceConfiguration,
    ) {
        self.inner.resize(device, text_view, surface_config);
    }

    fn process(
        &mut self,
        encoder: &mut CommandEncoder,
        queue: &Queue,
        text_view: &TextureView,
        surface_config: &SurfaceConfiguration,
        surface_view: &TextureView,
    ) {
        self.shared.presented.fetch_add(1, Ordering::SeqCst);
        self.inner
            .process(encoder, queue, text_view, surface_config, surface_view);
    }

    fn needs_update(&self) -> bool {
        self.shared.armed.load(Ordering::SeqCst)
    }
}

fn instance_for(gpu: Gpu) -> Option<Instance> {
    let backends = match gpu {
        Gpu::All => return None,
        Gpu::Dx12 => Backends::DX12,
        Gpu::Vulkan => Backends::VULKAN,
    };
    Some(Instance::new(InstanceDescriptor {
        backends,
        flags: InstanceFlags::default(),
        ..InstanceDescriptor::new_without_display_handle()
    }))
}

/// Font files read into memory (kept for the life of the process).
pub struct LoadedFonts {
    regular: Vec<&'static [u8]>,
    bold: Vec<&'static [u8]>,
    /// The main font is a Nerd Font: `icons = auto` means on.
    pub nerd: bool,
}

/// Find and read the fonts (blocking file reads, once, before the window).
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
        nerd,
    } = choice;
    let read = |paths: Vec<PathBuf>| -> Vec<Option<&'static [u8]>> {
        paths
            .into_iter()
            .map(|p| match std::fs::read(&p) {
                Ok(data) => Some(&*Box::leak(fit_to_cells(data).into_boxed_slice())),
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
        nerd: font::effective_nerd(nerd, main_loaded),
    };
    if loaded.regular.is_empty() {
        return Err(anyhow!("could not read any font file"));
    }
    Ok(loaded)
}

/// Adapt a font to a grid of cells (see [`wide`]): no ligatures in monospaced
/// fonts, and double-width glyphs that say so.
fn fit_to_cells(data: Vec<u8>) -> Vec<u8> {
    let mono = rustybuzz::Face::from_slice(&data, 0).is_some_and(|f| f.is_monospaced());
    let data = if mono {
        wide::without_ligatures(data)
    } else {
        data
    };
    let Some(face) = rustybuzz::Face::from_slice(&data, 0) else {
        return data;
    };
    let advance = |c: char| {
        let glyph = face.glyph_index(c)?;
        Some((glyph.0, face.glyph_hor_advance(glyph)?))
    };
    let Some((_, cell)) = advance('m') else {
        return data;
    };
    let narrow: BTreeSet<u16> = ('\u{1100}'..='\u{ffff}')
        .filter(|c| c.width() == Some(2))
        .filter_map(|c| {
            let (glyph, adv) = advance(c)?;
            wide::is_too_narrow(2, adv, cell).then_some(glyph)
        })
        .collect();
    if narrow.is_empty() {
        return data;
    }
    wide::with_advance(&data, &narrow, cell.saturating_mul(2)).unwrap_or(data)
}

/// The cell size the renderer will use: the narrowest font decides the width.
fn cell_size(fonts: &LoadedFonts, size_px: u32) -> CellSize {
    let w = fonts
        .regular
        .iter()
        .chain(&fonts.bold)
        .filter_map(|data| rustybuzz::Face::from_slice(data, 0))
        .map(|face| {
            let m = face.glyph_index('m').unwrap_or_default();
            let advance = face.glyph_hor_advance(m).unwrap_or_default();
            grid::cell_width_px(f32::from(advance), f32::from(face.height()), size_px)
        })
        .min()
        .unwrap_or(0);
    CellSize { w, h: size_px }
}

fn color_table() -> ColorTable {
    let p = dos_palette();
    ColorTable {
        BLACK: p[0],
        RED: p[1],
        GREEN: p[2],
        YELLOW: p[3],
        BLUE: p[4],
        MAGENTA: p[5],
        CYAN: p[6],
        GRAY: p[7],
        DARKGRAY: p[8],
        LIGHTRED: p[9],
        LIGHTGREEN: p[10],
        LIGHTYELLOW: p[11],
        LIGHTBLUE: p[12],
        LIGHTMAGENTA: p[13],
        LIGHTCYAN: p[14],
        WHITE: p[15],
    }
}

/// Open the window and run `app` until it quits or the window closes.
/// The caller has already called [`App::configure`].
pub fn run(app: &mut App, fonts: LoadedFonts) -> anyhow::Result<()> {
    let event_loop = EventLoop::new()?;
    let mut gui = Gui {
        app,
        fonts,
        window: None,
        render: None,
        cell: CellSize { w: 0, h: 0 },
        health: Health::default(),
        retry_at: None,
        mods: ModifiersState::empty(),
        dirty: true,
        dumped: false,
        next_tick: Instant::now(),
        error: None,
    };
    event_loop.run_app(&mut gui)?;
    gui.error.map_or(Ok(()), Err)
}

struct Render {
    terminal: GuiTerminal,
    shared: Arc<Shared>,
}

struct Gui<'a> {
    app: &'a mut App,
    fonts: LoadedFonts,
    window: Option<Arc<Window>>,
    render: Option<Render>,
    cell: CellSize,
    health: Health,
    /// When to draw (or rebuild) again after a missed frame.
    retry_at: Option<Instant>,
    mods: ModifiersState,
    dirty: bool,
    dumped: bool,
    next_tick: Instant,
    error: Option<anyhow::Error>,
}

impl Gui<'_> {
    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> anyhow::Result<Arc<Window>> {
        let window = Arc::new(
            event_loop.create_window(
                WindowAttributes::default()
                    .with_title("hdir")
                    .with_inner_size(PhysicalSize::new(1000u32, 600u32)),
            )?,
        );
        window.set_ime_allowed(true);
        self.cell = cell_size(&self.fonts, grid::font_px(window.scale_factor()));
        let (w, h) = grid::window_px(COLS, ROWS, self.cell);
        if w > 0 && h > 0 {
            let _ = window.request_inner_size(PhysicalSize::new(w, h));
        }
        let (min_w, min_h) = grid::min_window_px(self.cell);
        if min_w > 0 && min_h > 0 {
            window.set_min_inner_size(Some(PhysicalSize::new(min_w, min_h)));
        }
        Ok(window)
    }

    /// A renderer for `window`: the first graphics API that starts.
    fn build_render(&self, window: &Arc<Window>) -> anyhow::Result<Render> {
        let size_px = self.cell.h;
        let size = window.inner_size();
        let font = |data: &'static [u8]| Font::new(data);
        let mut regular = self.fonts.regular.iter().filter_map(|d| font(d));
        let primary = regular.next().context("the main font cannot be parsed")?;
        let regular: Vec<Font<'static>> = std::iter::once(primary.clone()).chain(regular).collect();
        let bold: Vec<Font<'static>> = self.fonts.bold.iter().filter_map(|d| font(d)).collect();
        let choice = std::env::var(BACKEND_ENV).ok();
        let mut last = None;
        for api in gpu::candidates(cfg!(windows), choice.as_deref()) {
            let shared = Arc::new(Shared::default());
            let mut builder =
                Builder::<Tracked>::from_font_and_user_data(primary.clone(), Arc::clone(&shared))
                    .with_font_size_px(size_px)
                    .with_regular_fonts(regular.clone())
                    .with_bold_fonts(bold.clone())
                    .with_color_table(color_table())
                    .with_fg_color(Color::Gray)
                    .with_bg_color(Color::Black)
                    .with_dimensions(Dimensions {
                        width: NonZeroU32::new(size.width.max(1)).unwrap_or(NonZeroU32::MIN),
                        height: NonZeroU32::new(size.height.max(1)).unwrap_or(NonZeroU32::MIN),
                    });
            if let Some(instance) = instance_for(api) {
                builder = builder.with_instance(instance);
            }
            match pollster::block_on(builder.build_with_target(window.clone())) {
                Ok(backend) => {
                    return Ok(Render {
                        terminal: Terminal::new(backend)?,
                        shared,
                    });
                }
                Err(e) => {
                    eprintln!("hdir-gui: {api:?} renderer did not start: {e}");
                    last = Some(e);
                }
            }
        }
        Err(anyhow::Error::new(last.context("no graphics API to try")?)
            .context("could not start the GPU renderer"))
    }

    fn feed(&mut self, events: Vec<Event>) {
        for e in events {
            self.dirty |= self.app.handle_event(e);
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, e: anyhow::Error) {
        self.error = Some(e);
        event_loop.exit();
    }

    /// Throw the renderer away and build a new one on the same window.
    fn rebuild(&mut self, event_loop: &ActiveEventLoop) {
        // the old surface must be gone before a new one is made for the window
        self.render = None;
        let Some(window) = self.window.clone() else {
            return;
        };
        match self.build_render(&window) {
            Ok(r) => {
                self.render = Some(r);
                self.retry_at = None;
                self.dirty = true;
                window.request_redraw();
            }
            Err(e) => {
                eprintln!("hdir-gui: {e:#}");
                match self.health.rebuild_failed() {
                    Action::GiveUp => {
                        self.fail(event_loop, e.context("the GPU renderer keeps failing"))
                    }
                    _ => self.retry_at = Some(Instant::now() + self.health.retry_delay()),
                }
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(r), Some(window)) = (self.render.as_mut(), self.window.as_ref()) else {
            return;
        };
        let size = window.inner_size();
        if !grid::can_draw(size.width, size.height, self.cell) {
            return; // minimized: nothing to draw into, draw when it is back
        }
        r.shared.armed.store(true, Ordering::SeqCst);
        let before = r.shared.presented.load(Ordering::SeqCst);
        let app = &mut *self.app;
        let drawn = r.terminal.draw(|f| app.draw(f));
        r.shared.armed.store(false, Ordering::SeqCst);
        if let Err(e) = drawn {
            self.fail(event_loop, e.into());
            return;
        }
        let presented = r.shared.presented.load(Ordering::SeqCst) != before;
        let lost = r.shared.lost.load(Ordering::SeqCst);
        match self.health.frame(presented, lost) {
            Action::Nothing => {
                self.dirty = false;
                self.retry_at = None;
                self.dump_first_frame();
            }
            Action::Redraw => {
                // the renderer dropped what it had not drawn: send it all again
                let _ = r.terminal.clear();
                self.retry_at = Some(Instant::now() + self.health.retry_delay());
            }
            Action::Rebuild => self.rebuild(event_loop),
            Action::GiveUp => self.fail(
                event_loop,
                anyhow!("the window cannot be drawn (graphics device lost)"),
            ),
        }
    }

    fn dump_first_frame(&mut self) {
        let Some(r) = self.render.as_ref() else {
            return;
        };
        if self.dumped || std::env::var_os("HDIR_GUI_DEBUG").is_none() {
            return;
        }
        // proof of a first frame when nobody can look at the window
        self.dumped = true;
        let size = r.terminal.size().unwrap_or_default();
        eprintln!(
            "hdir-gui: {}x{} cells, {}x{} px each\n{}",
            size.width,
            size.height,
            self.cell.w,
            self.cell.h,
            r.terminal.backend().get_text()
        );
    }
}

impl ApplicationHandler for Gui<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let built = self
            .create_window(event_loop)
            .and_then(|w| self.build_render(&w).map(|r| (w, r)));
        match built {
            Ok((window, r)) => {
                window.request_redraw();
                self.window = Some(window);
                self.render = Some(r);
            }
            Err(e) => self.fail(event_loop, e),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                if self.health.accepts_input() {
                    // asks like F10; `about_to_wait` closes once it is answered
                    self.app.request_quit();
                    self.dirty = true;
                } else {
                    // no working picture: nobody can see a question
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(size) => {
                self.dirty = true;
                if !grid::can_draw(size.width, size.height, self.cell) {
                    return; // minimized: the renderer cannot take an empty grid
                }
                if let Some(r) = self.render.as_mut() {
                    r.terminal.backend_mut().resize(size.width, size.height);
                    // between two draws the window can go A -> B -> A: the
                    // renderer forgot A at B, so draw everything again
                    let _ = r.terminal.clear();
                }
                let ev = grid::resize_event(size.width, size.height, self.cell);
                self.feed(ev.into_iter().collect());
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                let mods = winit_keys::gui_mods(self.mods);
                if !winit_keys::is_real_key(is_synthetic)
                    || !self.health.accepts_input()
                    || winit_keys::is_alt_code_digit(&event.logical_key, event.location, mods)
                {
                    return;
                }
                let key = winit_keys::gui_key(&event.logical_key);
                let state = winit_keys::key_state(event.state, event.repeat);
                self.feed(input::key_events(&key, mods, state));
            }
            WindowEvent::Ime(Ime::Commit(text)) if self.health.accepts_input() => {
                self.feed(input::ime_commit_events(&text));
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.error.is_some() {
            return;
        }
        let now = Instant::now();
        if now >= self.next_tick {
            self.dirty |= self.app.tick();
            self.next_tick = now + TICK;
        }
        // edit / shell / master / run need a terminal to suspend into
        if self.app.cancel_pending_actions(&crate::tr!(
            "GUI에서는 아직 지원하지 않음 (HDIR-159)",
            "Not supported in the GUI yet (HDIR-159)"
        )) {
            self.dirty = true;
        }
        if !self.app.running {
            event_loop.exit();
            return;
        }
        let retry_due = self.retry_at.is_none_or(|t| now >= t);
        if self.render.is_none() && self.window.is_some() && retry_due {
            self.rebuild(event_loop);
        } else if self.dirty
            && retry_due
            && let Some(w) = &self.window
        {
            w.request_redraw();
        }
        let wake = self
            .retry_at
            .map_or(self.next_tick, |t| t.min(self.next_tick));
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the real fonts, when this machine has them: every Hangul syllable
    /// must end up with the advance the renderer expects for two cells.
    #[test]
    fn installed_fonts_fit_the_cells() {
        let env = |k: &str| std::env::var(k).ok();
        let (local, system) = font::font_dirs(&env);
        for dir in [local, system].into_iter().flatten() {
            for name in [
                "D2KodingLigatureNerdFontMono-Regular.ttf",
                "D2KodingLigatureNerdFontMono-Bold.ttf",
                "D2Coding-Ver1.3.2-20180524-all.ttc",
            ] {
                let Ok(data) = std::fs::read(dir.join(name)) else {
                    continue;
                };
                let data = fit_to_cells(data);
                let face = rustybuzz::Face::from_slice(&data, 0).expect("still a font");
                let adv = |c| {
                    face.glyph_hor_advance(face.glyph_index(c).unwrap())
                        .unwrap()
                };
                for c in '가'..='힣' {
                    assert_eq!(adv(c), 2 * adv('m'), "{name} {c}");
                }
                assert_eq!(adv('A'), adv('m'), "{name}");
                for text in ["..", "->", "!=", "==", "www"] {
                    let mut buf = rustybuzz::UnicodeBuffer::new();
                    buf.push_str(text);
                    let shaped = rustybuzz::shape(&face, &[], buf);
                    let got: Vec<u32> = shaped.glyph_infos().iter().map(|g| g.glyph_id).collect();
                    let plain: Vec<u32> = text
                        .chars()
                        .map(|c| u32::from(face.glyph_index(c).unwrap().0))
                        .collect();
                    assert_eq!(got, plain, "{name} {text}: no ligature");
                }
            }
        }
    }
}
