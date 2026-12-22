//! `hdir-gui`: the hdir screen in a native window (prototype, HDIR-157).

use std::process::ExitCode;

use hdir::config;
use hdir::gui::window;
use hdir::startup::{self, Prepared};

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
    ) {
        Prepared::Run(l) => l,
        Prepared::Exit(code) => return ExitCode::from(code),
    };
    let startup::Launch { mut app, cwd_file } = *launch;
    let result = run(&mut app);
    ExitCode::from(startup::finish(&mut app, cwd_file.as_deref(), result))
}

fn run(app: &mut hdir::app::App) -> anyhow::Result<()> {
    let fonts = window::load_fonts()?;
    // `icons = auto` is on when the GUI's own font is a Nerd Font
    app.set_auto_icons(Some(fonts.nerd));
    // the window draws 24-bit color
    app.configure(config::default_config_dir(), Some("truecolor"));
    app.enable_auto_refresh();
    app.enable_update_window();
    // no `term::install_panic_hook`: there is no terminal to restore, and a
    // worker's panic prints to the console at once instead of after the run
    // a panic in the window code is an error like any other, so `startup::finish`
    // (favourites, uploads, the cwd file) still runs
    // hook commands do not end with the window by themselves (unix: their own
    // process groups)
    hdir::gui::guard::guarded_then(|| window::run(app, fonts), hdir::preview_hook::kill_live)
}
