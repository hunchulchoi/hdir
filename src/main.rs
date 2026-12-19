use std::process::ExitCode;
use std::time::Duration;

use hdir::app::App;
use hdir::config;
use hdir::startup::{self, Prepared};
use hdir::term;
use ratatui::crossterm::event;

fn main() -> ExitCode {
    // before any thread: the umask can only be read by setting it
    hdir::archive_io::init_umask();
    let launch = match startup::prepare_with(
        std::env::args_os().skip(1),
        true,
        Some(startup::Program::Terminal),
    ) {
        Prepared::Run(l) => l,
        Prepared::Exit(code) => return ExitCode::from(code),
    };
    let startup::Launch { mut app, cwd_file } = *launch;
    let result = run_app(&mut app);
    ExitCode::from(startup::finish(&mut app, cwd_file.as_deref(), result))
}

fn run_app(app: &mut App) -> anyhow::Result<()> {
    term::install_panic_hook();
    let mut terminal = term::init()?;
    app.configure(
        config::default_config_dir(),
        config::colorterm_value(std::env::var("COLORTERM").ok(), cfg!(windows)).as_deref(),
    );
    app.enable_auto_refresh();

    let result = run(&mut terminal, app);
    term::restore()?;
    term::report_worker_panics();
    result
}

fn run(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
) -> anyhow::Result<()> {
    let mut dirty = true;
    while app.running {
        // Between frames, so the escape sequence never lands inside a draw.
        if let Some(bytes) = app.take_osc52() {
            let _ = hdir::clipboard::write_osc52(&mut std::io::stdout(), &bytes);
        }
        if dirty {
            terminal.draw(|f| app.draw(f))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(50))? {
            dirty |= app.handle_event(event::read()?);
        }
        if app.has_pending_edit() {
            app.run_edit(|f| term::suspend(terminal, f));
            dirty = true;
        }
        if app.has_pending_shell() {
            app.run_shell(|f| term::suspend(terminal, f));
            dirty = true;
        }
        if app.has_pending_master() {
            app.run_master(|f| term::suspend(terminal, f));
            dirty = true;
        }
        if app.has_pending_run() {
            app.run_pending(|f| term::suspend(terminal, f));
            dirty = true;
        }
        dirty |= app.tick();
    }
    Ok(())
}
