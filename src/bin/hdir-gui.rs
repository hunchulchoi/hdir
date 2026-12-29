//! `hdir-gui`: the hdir screen in a native window (prototype, HDIR-157).

use std::io::IsTerminal;
use std::process::{Command, ExitCode, Stdio};

use hdir::config;
use hdir::gui::bundle::{self, Started};
use hdir::gui::ending::Session;
use hdir::gui::window;
use hdir::restart;
use hdir::start_files::START_WAIT;
use hdir::startup::{self, Prepared};
use hdir::term;

fn main() -> ExitCode {
    // first of all, and with no window: as root this process only deletes
    // (HDIR-429)
    if let Some(code) = hdir::sudo_delete::from_args(std::env::args_os().skip(1)) {
        return ExitCode::from(code);
    }
    // an old version whose place a newer one takes (HDIR-506)
    if let Some(code) = hdir::hand_over::hand_over() {
        return ExitCode::from(code);
    }
    // then, before any thread and before the folder changes: what a restart
    // hands over and how hdir was started (HDIR-428)
    let mut began = restart::begin();
    // before any thread: the umask can only be read by setting it
    hdir::archive_io::init_umask();
    // macOS may start it with only 256 open files (HDIR-267)
    hdir::platform::raise_open_file_limit();
    // also before any lasting thread: it sets variables, which the app reads as it is made
    let started = start_from_app();
    // the GUI has its own window: no terminal needed
    let launch = match startup::prepare_with(
        std::env::args_os().skip(1),
        false,
        Some(startup::Program::Gui),
        startup::UserDirs::system(),
    ) {
        Prepared::Run(l) => l,
        Prepared::Exit(code, error) => {
            // `open --args`: the reason went to a stderr nobody reads
            alert(started, error.as_deref());
            return ExitCode::from(code);
        }
    };
    let startup::Launch { mut app, cwd_file } = *launch;
    began.hand_to(&mut app);
    let mut session = Session::new(app, cwd_file).hurried_by(term::kill_requested);
    // a panic in the window code is an error like any other, so the quit
    // steps (favourites, uploads, the cwd file) still run
    let result = hdir::gui::guard::guarded(|| run(&mut session));
    let failed = result.is_err();
    // hook commands do not end with the window by themselves (unix: their own
    // process groups)
    let code = session.end(result, hdir::preview_hook::kill_live);
    // nothing is left to wait for: a signal ends what may still hang
    term::remove_signal_handlers();
    let not_restarted = restart::end_in_window(&began, session.take_restart());
    let code = match (failed, &not_restarted) {
        // (an older hdir that started this one starts itself instead)
        (true, _) => hdir::hand_over::BROKE,
        (_, Some(_)) => 1,
        _ => code,
    };
    // last: the saves do not wait for someone to read it
    alert(started, session.error().or(not_restarted.as_deref()));
    ExitCode::from(code)
}

/// Opened from Finder or the Dock (macOS, `hdir.app`): start in the home
/// folder, with the shell's `PATH` and the user's language.
fn start_from_app() -> Started {
    if !cfg!(target_os = "macos") {
        return Started {
            no_shell: false,
            go_home: false,
        };
    }
    let tty = std::io::stdin().is_terminal() || std::io::stderr().is_terminal();
    let exe = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();
    let started = bundle::started(exe.as_deref(), cwd.as_deref(), tty);
    let home = dirs::home_dir();
    if started.no_shell {
        let vars = bundle::environment(
            |k| std::env::var(k).ok(),
            bundle::passwd_shell,
            home.as_deref(),
            |dir| dir.is_dir(),
            |argv| bundle::output_within(argv, bundle::COMMAND_WAIT),
        );
        for (name, value) in vars {
            // SAFETY: no other thread is running: `environment` has joined its own,
            // and nothing else has started one yet.
            unsafe { std::env::set_var(name, value) };
        }
    }
    if started.go_home
        && let Some(home) = home
    {
        // a folder given on the command line still wins over this one
        let _ = std::env::set_current_dir(home);
    }
    started
}

fn alert(started: Started, error: Option<&str>) {
    if let Some(argv) = bundle::alert_argv(started, error)
        && let Some((program, args)) = argv.split_first()
    {
        let _ = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status();
    }
}

fn run(session: &mut Session) -> anyhow::Result<()> {
    let fonts = window::load_fonts()?;
    let Some(app) = session.app() else {
        return Ok(());
    };
    // `icons = auto` is on: the font in the program has them
    app.set_auto_icons(Some(true));
    // the computer's name and the owners of the listed files
    app.enable_host_info();
    // the window draws 24-bit color
    app.configure_within(config::default_config_dir(), Some("truecolor"), START_WAIT);
    app.enable_auto_refresh();
    app.enable_update_check();
    // ssh logs in with keys first; what it asks is asked in a box
    app.log_in_without_a_terminal();
    // no `term::install_panic_hook`: there is no terminal to restore, and a
    // worker's panic prints to the console at once instead of after the run
    window::run(session, fonts)
}
