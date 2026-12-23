//! `hdir-gui`: the hdir screen in a native window (prototype, HDIR-157).

use std::process::ExitCode;

use hdir::config;
use hdir::gui::ending::Session;
use hdir::gui::window;
use hdir::start_files::START_WAIT;
use hdir::startup::{self, Prepared};
use hdir::term;

fn main() -> ExitCode {
    // before any thread: the umask can only be read by setting it
    hdir::archive_io::init_umask();
    // macOS may start it with only 256 open files (HDIR-267)
    hdir::platform::raise_open_file_limit();
    // the GUI has its own window: no terminal needed
    let launch = match startup::prepare_with(
        std::env::args_os().skip(1),
        false,
        Some(startup::Program::Gui),
        startup::UserDirs::system(),
    ) {
        Prepared::Run(l) => l,
        Prepared::Exit(code) => return ExitCode::from(code),
    };
    let startup::Launch { app, cwd_file } = *launch;
    let mut session = Session::new(app, cwd_file).hurried_by(term::kill_requested);
    // a panic in the window code is an error like any other, so the quit
    // steps (favourites, uploads, the cwd file) still run
    let result = hdir::gui::guard::guarded(|| run(&mut session));
    // hook commands do not end with the window by themselves (unix: their own
    // process groups)
    let code = session.end(result, hdir::preview_hook::kill_live);
    // nothing is left to wait for: a signal ends what may still hang
    term::remove_signal_handlers();
    ExitCode::from(code)
}

fn run(session: &mut Session) -> anyhow::Result<()> {
    let fonts = window::load_fonts()?;
    let Some(app) = session.app() else {
        return Ok(());
    };
    // `icons = auto` is on when the GUI's own font is a Nerd Font
    app.set_auto_icons(Some(fonts.nerd));
    // the computer's name and the owners of the listed files
    app.enable_host_info();
    // the window draws 24-bit color
    app.configure_within(config::default_config_dir(), Some("truecolor"), START_WAIT);
    app.enable_auto_refresh();
    app.enable_update_window();
    // no `term::install_panic_hook`: there is no terminal to restore, and a
    // worker's panic prints to the console at once instead of after the run
    window::run(session, fonts)
}
