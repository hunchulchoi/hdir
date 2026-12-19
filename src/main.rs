use std::time::{Duration, Instant};

use std::io::IsTerminal;
use std::process::ExitCode;

use hdir::app::App;
use hdir::burst::Step;
use hdir::cli::{self, Cli};
use hdir::config;
use hdir::i18n;
use hdir::term;
use ratatui::crossterm::event;

fn main() -> ExitCode {
    // before any thread: the umask can only be read by setting it
    hdir::archive_io::init_umask();
    let lang = i18n::detect(|k| std::env::var(k).ok(), i18n::os_lang());
    i18n::set_lang(lang);
    let opts = match cli::parse_args(std::env::args_os().skip(1)) {
        Ok(Cli::Run(o)) => o,
        Ok(Cli::Help) => {
            print!("{}", cli::usage());
            return ExitCode::SUCCESS;
        }
        Ok(Cli::Version) => {
            println!("{} {}", hdir::APP_NAME, hdir::VERSION);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("hdir: {e}\n\n{}", cli::usage());
            return ExitCode::from(2);
        }
    };
    let start = match cli::start_dir(opts.start_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("hdir: {e}");
            return ExitCode::from(2);
        }
    };
    let cwd_file = opts.cwd_file;
    if let Some(e) = cli::no_terminal(
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    ) {
        eprintln!("hdir: {e}");
        return ExitCode::from(2);
    }

    let mut app = App::new(start.clone(), start);
    app.base_lang = lang;
    // keys already on their way must not answer a question that opens by itself
    app.ask_guard = Duration::from_millis(400);
    app.ssh_config_path = dirs::home_dir().map(|h| h.join(".ssh").join("config"));
    let result = run_app(&mut app);
    if result.is_err() {
        // an error ends the run too: stop the jobs before waiting for them
        app.abort_jobs();
    }
    if !app.flush_favorites(Duration::from_secs(2)) {
        eprintln!(
            "hdir: {}",
            hdir::tr!(
                "즐겨찾기가 저장되지 않았을 수 있음",
                "favorites may not have been saved"
            )
        );
    }
    // One wait for everything the quit stopped: a cancelled copy removes its
    // temporary files before it ends, a running delete is waited for within
    // the same limit, and what could not finish is reported once. This
    // comes before the uploads so the job is not still working during them.
    let job_clean = app.quit_jobs(Duration::from_secs(5), &mut std::io::stderr());
    // Rename failures that never got their turn on screen.
    for line in app.leftover_notices() {
        eprintln!(
            "hdir: {}: {line}",
            hdir::tr!("이름 변경 실패", "rename failed")
        );
    }
    // An edited remote file may still be uploading.
    // The terminal is back to normal here, so the report is visible.
    let uploaded = app.quit_uploads(Duration::from_secs(120), &mut std::io::stderr());
    let mut code = if uploaded && job_clean {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    if let Err(e) = result {
        eprintln!("hdir: {e}");
        code = ExitCode::FAILURE;
    }
    if let Some(path) = cwd_file
        && let Err(e) = cli::write_cwd_file(&path, app.exit_cwd())
    {
        eprintln!("hdir: --cwd-file {}: {e}", path.display());
        code = ExitCode::FAILURE;
    }
    code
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
        // keys that were already waiting before this frame was drawn were
        // not answers to it (a paste, a key held down)
        let queued_before_draw = dirty && event::poll(Duration::ZERO)?;
        if dirty {
            terminal.draw(|f| app.draw(f))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(50))? {
            // Everything that is already there is read as one burst (see
            // `hdir::burst`): only its first key can be a person's own
            // decision, and it stops at work for the terminal or at quit.
            let r = hdir::burst::drain(
                queued_before_draw,
                &mut Instant::now,
                &mut || event::poll(Duration::ZERO),
                &mut event::read,
                &mut |ev, burst| {
                    app.burst = burst;
                    let dirty = app.handle_event(ev);
                    Step {
                        dirty,
                        stop: !app.running
                            || app.has_pending_edit()
                            || app.has_pending_shell()
                            || app.has_pending_master()
                            || app.has_pending_run(),
                    }
                },
            );
            app.burst = false;
            dirty |= r?;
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
