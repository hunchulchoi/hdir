use std::process::ExitCode;
use std::time::Instant;

use hdir::alt_code::AltCodes;
use hdir::app::App;
use hdir::burst::{Filter, Step};
use hdir::config;
use hdir::console_symbols;
use hdir::key_hints;
use hdir::picture::cell_size;
use hdir::picture_layer::wait_for;
use hdir::picture_term::{self, Painter};
use hdir::restart;
use hdir::start_files::START_WAIT;
use hdir::startup::{self, Leave, Prepared};
use hdir::term;
use hdir::term_mouse::TermMouse;
use hdir::ttyguard;
use ratatui::crossterm::event::{self, Event};
use ratatui::crossterm::terminal::window_size;
use std::cell::RefCell;
use std::io::Write as _;

fn main() -> ExitCode {
    // first of all: as root this process only deletes (HDIR-429)
    if let Some(code) = hdir::sudo_delete::from_args(std::env::args_os().skip(1)) {
        return ExitCode::from(code);
    }
    // an old version whose place a newer one takes (HDIR-506)
    if let Some(code) = hdir::hand_over::hand_over() {
        return ExitCode::from(code);
    }
    // then, before any thread: takes the place a restart handed over out of
    // the environment (HDIR-428)
    let mut began = restart::begin();
    // before any thread: the umask can only be read by setting it
    hdir::archive_io::init_umask();
    // macOS may start it with only 256 open files (HDIR-267)
    hdir::platform::raise_open_file_limit();
    let launch = match startup::prepare_with(
        std::env::args_os().skip(1),
        true,
        Some(startup::Program::Terminal),
        startup::UserDirs::system(),
    ) {
        Prepared::Run(l) => l,
        Prepared::Exit(code, _) => return ExitCode::from(code),
    };
    let startup::Launch { mut app, cwd_file } = *launch;
    began.hand_to(&mut app);
    let result = run_app(&mut app);
    let code = startup::finish_as(
        Leave::Asked,
        &term::kill_requested,
        &mut app,
        cwd_file.as_deref(),
        result,
    );
    // nothing is left to wait for: a signal ends what may still hang
    term::remove_signal_handlers();
    ExitCode::from(restart::end_in_terminal(
        &began,
        app,
        cwd_file.as_deref(),
        code,
    ))
}

fn run_app(app: &mut App) -> anyhow::Result<()> {
    term::install_panic_hook();
    // before the first read of the terminal
    ttyguard::install();
    // the computer's name and the owners of the listed files
    app.enable_host_info();
    app.configure_within(
        config::default_config_dir(),
        config::colorterm_value(std::env::var("COLORTERM").ok(), cfg!(windows)).as_deref(),
        START_WAIT,
    );
    app.note_subshell(std::env::var_os(hdir::subshell::ENV));
    // before the screen: the terminal is asked for key release events (the
    // key list of a held Alt/Ctrl) as it is set up
    term::set_keyboard_enhancement(app.settings.ui.keyboard_enhancement);
    let mut terminal = term::init()?;
    app.enable_auto_refresh();
    app.enable_update_check();

    let result = run(&mut terminal, app);
    ttyguard::close();
    // the quit key and a termination signal both end up here (`run` returns
    // on either); hook commands have their own process groups, so the
    // terminal's signals would not reach them
    hdir::preview_hook::kill_live();
    term::restore()?;
    term::report_worker_panics();
    result
}

/// Write what places or removes a picture.
fn send_picture(painter: &Painter, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Some(id) = painter.image_id() {
        term::keep_picture(id);
    }
    // a terminal that is gone is found by the poll
    let mut out = std::io::stdout();
    let _ = out.write_all(bytes).and_then(|()| out.flush());
}

fn run(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
) -> anyhow::Result<()> {
    let mut dirty = true;
    // all there is to draw is the computer's load (see below)
    let mut load_only = false;
    // (asked once: a font changed later is not followed)
    let wide = console_symbols::wide_here();
    // real pictures, on a terminal that can (the environment says)
    let env = term::TermEnv::from_env();
    let mut painter = picture_term::detect(&env).map(|p| Painter::new(p, std::process::id()));
    app.show_pixels(painter.as_ref().map(Painter::protocol));
    app.limit_pictures(picture_term::budget(&env));
    let mut mouse = TermMouse::new(&env);
    // key releases and modifiers alone are set aside (see `burst::Filter`)
    let filter = RefCell::new(Filter::<Event>::default());
    // every wait in crossterm goes through `ttyguard`
    let raw_poll = || ttyguard::poll(term::event_waits);
    let codes = RefCell::new(AltCodes::default());
    let raw_read = || {
        event::read().map(|event| match cfg!(windows) {
            true => codes.borrow_mut().read(event),
            false => event,
        })
    };
    let is_noise = |e: &Event| key_hints::is_noise(e);
    let mut poll = || {
        filter
            .borrow_mut()
            .poll(&mut || raw_poll(), &mut || raw_read(), &is_noise)
    };
    // input read ahead of the handling, dropped when a prompt, editor or
    // program starts long after its key (the terminal's own is flushed by
    // `App::discard_input`)
    let drop_queued = |late: bool| {
        if late {
            // a terminal that cannot be read gives the program nothing either
            let _ = filter.borrow_mut().discard(
                &mut || raw_poll(),
                &mut || raw_read(),
                &hdir::burst::is_typed,
            );
        }
    };
    while app.running {
        if term::termination_requested() {
            app.terminate();
            break;
        }
        // Between frames, so the escape sequence never lands inside a draw.
        while let Some(bytes) = app.take_osc52() {
            let _ = hdir::clipboard::write_osc52(&mut std::io::stdout(), &bytes);
        }
        // likewise: a paste is one piece only while the panel shell is typed
        // into
        // (and on a file panel: a drop onto the terminal pastes paths)
        let _ = term::set_paste(app.wants_paste() || app.takes_drop());
        let _ = term::set_mouse(app.wants_mouse());
        // keys that were already waiting before this frame was drawn were
        // not answers to it (a paste, a key held down); a cat that runs in the
        // top row asks nothing, and must not make a key look like that
        let queued_before_draw = dirty && !load_only && poll()?;
        if dirty {
            // the shape of a cell, for pictures (no question is asked)
            if let Ok(size) = window_size() {
                app.set_cell_size(cell_size(size.columns, size.rows, size.width, size.height));
            }
            let began = Instant::now();
            match terminal.draw(|f| console_symbols::draw(app, f, &wide)) {
                Ok(drawn) => {
                    if let Some(p) = painter.as_mut() {
                        let bytes = p.frame(app.picture_shown(), drawn.buffer, Instant::now());
                        send_picture(p, &bytes);
                    }
                }
                Err(e) => {
                    // a terminal that is gone is no error: end as for a signal
                    if ttyguard::gone() {
                        continue;
                    }
                    if ttyguard::wait_refused(&e) {
                        // what is on the screen now is another program's
                        let _ = terminal.clear();
                        continue;
                    }
                    return Err(e.into());
                }
            }
            app.drawing_took(began.elapsed());
            dirty = false;
        } else if let Some(p) = painter.as_mut()
            && p.due().is_some_and(|at| at <= Instant::now())
        {
            // a picture that has been wanted long enough: no frame is needed.
            // (a screen that cannot be measured is not the one drawn on)
            let size = terminal.size().unwrap_or_default();
            let bytes = p.tick(
                Instant::now(),
                (ratatui::layout::Position::ORIGIN, size).into(),
            );
            send_picture(p, &bytes);
        }
        // a key found by the poll above waits in the filter: no wait for it
        let waiting = poll()?
            || (ttyguard::poll(|| {
                let due = painter.as_ref().and_then(Painter::due);
                event::poll(wait_for(app.next_look(), due, Instant::now()))
            })? && poll()?);
        // what was set aside goes to the app first: it keeps the order
        for ev in filter.borrow_mut().take_noise() {
            dirty |= app.handle_event(ev);
        }
        if waiting {
            // Everything that is already there is read as one burst (see
            // `hdir::burst`): only its first key can be a person's own
            // decision, and it stops at work for the terminal or at quit.
            let r = hdir::burst::drain(
                queued_before_draw,
                &mut Instant::now,
                &mut poll,
                &mut || filter.borrow_mut().read(&mut || raw_read()),
                &mut |ev, burst| {
                    // once hdir is ending nothing is handled: no key of a
                    // burst cut short may answer a question
                    if term::termination_requested() {
                        return Step {
                            dirty: false,
                            stop: true,
                        };
                    }
                    // (what came after this event is handled after it)
                    for noise in filter.borrow_mut().take_noise_before() {
                        app.handle_event(noise);
                    }
                    if matches!(ev, Event::Mouse(_)) {
                        term::mouse_came();
                    }
                    let mut step = Step::default();
                    for ev in mouse.read(ev) {
                        let one = app.handle_burst_event(ev, burst, &filter);
                        step.dirty |= one.dirty;
                        step.stop |= one.stop;
                        if step.stop {
                            break;
                        }
                    }
                    step
                },
            );
            app.burst = false;
            for ev in filter.borrow_mut().take_noise() {
                dirty |= app.handle_event(ev);
            }
            dirty |= r?;
        }
        // nothing gets the terminal once hdir is ending
        if term::termination_requested() {
            continue;
        }
        let suspended = app.has_pending_edit()
            || app.has_pending_shell()
            || app.has_pending_monitor()
            || app.has_pending_master()
            || app.has_pending_run();
        if app.has_pending_edit() {
            let late = app.edit_is_late();
            app.run_edit(|f| {
                term::suspend(terminal, || {
                    drop_queued(late);
                    f()
                })
            });
            dirty = true;
        }
        if app.has_pending_shell() {
            // what crossterm has read already is not flushed with the line
            let subshell = app.has_pending_subshell();
            app.run_shell(|f| {
                term::suspend(terminal, || {
                    drop_queued(subshell);
                    f()
                })
            });
            dirty = true;
        }
        if app.has_pending_monitor() {
            let late = app.signs_in_terminal();
            app.run_monitor(|f| {
                term::suspend(terminal, || {
                    drop_queued(late);
                    f()
                })
            });
            dirty = true;
        }
        if app.has_pending_master() {
            app.run_master(|f| {
                term::suspend(terminal, || {
                    drop_queued(true);
                    f()
                })
            });
            dirty = true;
        }
        if app.has_pending_run() {
            let late = app.run_is_late();
            app.run_pending(|f| {
                term::suspend(terminal, || {
                    drop_queued(late);
                    f()
                })
            });
            dirty = true;
        }
        if suspended {
            codes.borrow_mut().forget();
            mouse.forget();
            app.terminal_returned();
            // the screen was cleared
            if let Some(p) = painter.as_mut() {
                p.forget();
            }
        }
        let drawn = !dirty;
        // (a paste that was no drop after all is read as keys)
        dirty |= app.tick_for(&filter);
        load_only = drawn && app.only_the_load_changed();
    }
    Ok(())
}
