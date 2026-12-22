//! What `hdir` and `hdir-gui` share around the UI loop: command line, language,
//! the start directory and [`App`] creation before it, and the flush, upload
//! wait and cwd file after it.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::app::App;
use crate::cli::{self, Cli};
use crate::i18n;
pub use crate::restore::Program;

/// An app ready to run.
pub struct Launch {
    pub app: App,
    /// `--cwd-file`: where to write the directory to cd to on exit.
    pub cwd_file: Option<PathBuf>,
}

pub enum Prepared {
    Run(Box<Launch>),
    /// Nothing to run (help, version, bad arguments): the process exit code.
    Exit(u8),
}

/// Parse `args` (after the program name), set the language and build the app
/// on the start directory. `need_terminal`: refuse to start without a tty
/// (the TUI does; the GUI has its own window).
pub fn prepare(args: impl IntoIterator<Item = OsString>, need_terminal: bool) -> Prepared {
    prepare_with(args, need_terminal, None)
}

/// [`prepare`] for a program that goes back to the last place (the
/// `restore` setting): `restore` names which program this is. `None` never
/// restores or saves the place.
pub fn prepare_with(
    args: impl IntoIterator<Item = OsString>,
    need_terminal: bool,
    restore: Option<Program>,
) -> Prepared {
    let lang = i18n::detect(|k| std::env::var(k).ok(), i18n::os_lang());
    i18n::set_lang(lang);
    let opts = match cli::parse_args(args) {
        Ok(Cli::Run(o)) => o,
        Ok(Cli::Help) => {
            print!("{}", cli::usage());
            return Prepared::Exit(0);
        }
        Ok(Cli::Version) => {
            println!("{} {}", crate::APP_NAME, crate::VERSION);
            return Prepared::Exit(0);
        }
        Err(e) => {
            eprintln!("hdir: {e}\n\n{}", cli::usage());
            return Prepared::Exit(2);
        }
    };
    let start = match cli::start_dir(opts.start_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("hdir: {e}");
            return Prepared::Exit(2);
        }
    };
    if need_terminal
        && let Some(e) = cli::no_terminal(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        )
    {
        eprintln!("hdir: {e}");
        return Prepared::Exit(2);
    }
    let mut app = App::new(start.clone(), start);
    if let Some(program) = restore {
        app.want_restore(program, opts.start_dir.is_some());
    }
    app.base_lang = lang;
    // keys already on their way must not answer a question that opens by itself
    app.ask_guard = Duration::from_millis(400);
    // `configure` shows it unless the config turns it off or has warnings
    app.want_splash();
    app.ssh_config_path = dirs::home_dir().map(|h| h.join(".ssh").join("config"));
    // the real zoxide (found on PATH when asked); tests keep the disabled one
    app.zoxide = std::sync::Arc::new(crate::zoxide::System);
    Prepared::Run(Box::new(Launch {
        app,
        cwd_file: opts.cwd_file,
    }))
}

/// `eprintln!` for the end of hdir: it panics when stderr cannot be written
/// (the terminal is gone), which would cut the end short.
macro_rules! say {
    ($($arg:tt)*) => {
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("{}\n", format_args!($($arg)*)),
        );
    };
}

/// After the loop: wait for the folder history and favorites to be saved, stopped jobs to clean up and
/// edited remote files to upload, write the cwd file, report `result`. Returns the exit code (0 or 1).
pub fn finish(app: &mut App, cwd_file: Option<&Path>, result: anyhow::Result<()>) -> u8 {
    if result.is_err() {
        // an error ends the run too: stop the jobs before waiting for them
        app.abort_jobs();
    }
    app.finish_visits();
    if !app.flush_visits(Duration::from_secs(2)) {
        say!(
            "hdir: {}",
            crate::tr!(
                "폴더 기록이 저장되지 않았을 수 있음",
                "folder history may not have been saved"
            )
        );
    }
    if !app.flush_favorites(Duration::from_secs(2)) {
        say!(
            "hdir: {}",
            crate::tr!(
                "즐겨찾기가 저장되지 않았을 수 있음",
                "favorites may not have been saved"
            )
        );
    }
    if !app.flush_aliases(crate::aliases::SAVE_WAIT) {
        say!(
            "hdir: {}",
            crate::tr!(
                "별칭이 저장되지 않았을 수 있음",
                "aliases may not have been saved"
            )
        );
    }
    // The place both panels were at (`restore`): only after a normal end, and
    // a failure never stops the exit.
    if result.is_ok()
        && let Some((dir, saved)) = app.place_to_save()
        && let Err(e) = crate::restore::save_within(crate::restore::SAVE_WAIT, move || {
            crate::restore::save(&dir, &saved)
        })
    {
        say!(
            "hdir: {}: {e}",
            crate::tr!("마지막 위치를 저장하지 못함", "last place not saved")
        );
    }
    // One wait for everything the quit stopped: a cancelled copy removes its
    // temporary files before it ends, a running delete is waited for within
    // the same limit, and what could not finish is reported once. This
    // comes before the uploads so the job is not still working during them.
    let job_clean = app.quit_jobs(Duration::from_secs(5), &mut std::io::stderr());
    // Rename failures that never got their turn on screen.
    for line in app.leftover_notices() {
        say!(
            "hdir: {}: {line}",
            crate::tr!("이름 변경 실패", "rename failed")
        );
    }
    // An edited remote file may still be uploading.
    // The UI is gone here, so the report is visible.
    let uploaded = app.quit_uploads(Duration::from_secs(120), &mut std::io::stderr());
    let mut ok = uploaded && job_clean;
    if let Err(e) = result {
        say!("hdir: {e}");
        ok = false;
    }
    if let Some(path) = cwd_file
        && let Err(e) = cli::write_cwd_file(path, app.exit_cwd())
    {
        say!("hdir: --cwd-file {}: {e}", path.display());
        ok = false;
    }
    u8::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn help_and_version_exit_cleanly() {
        assert!(matches!(
            prepare(args(&["--help"]), false),
            Prepared::Exit(0)
        ));
        assert!(matches!(prepare(args(&["-V"]), false), Prepared::Exit(0)));
    }

    #[test]
    fn bad_arguments_exit_with_2() {
        assert!(matches!(
            prepare(args(&["--nope"]), false),
            Prepared::Exit(2)
        ));
        assert!(matches!(
            prepare(args(&["--cwd-file"]), false),
            Prepared::Exit(2)
        ));
    }

    #[test]
    fn a_missing_start_dir_exits_with_2() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("없는 dir");
        let a = vec![gone.into_os_string()];
        assert!(matches!(prepare(a, false), Prepared::Exit(2)));
    }

    #[test]
    fn a_start_dir_and_cwd_file_are_kept() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("한글 dir");
        std::fs::create_dir(&dir).unwrap();
        let out = t.path().join("cwd.txt");
        let a = vec![
            OsString::from("--cwd-file"),
            out.clone().into_os_string(),
            dir.clone().into_os_string(),
        ];
        let Prepared::Run(l) = prepare(a, false) else {
            panic!("expected Run");
        };
        assert_eq!(l.cwd_file.as_deref(), Some(out.as_path()));
        // the start dir is resolved: macOS has its temp dir behind a link
        let dir = crate::cmdline::canonical_dir(&dir).unwrap();
        assert_eq!(l.app.panels[0].cwd, dir);
    }

    #[test]
    fn prepare_asks_for_the_start_screen_and_configure_decides() {
        let t = tempfile::tempdir().unwrap();
        let Prepared::Run(mut l) = prepare(vec![t.path().as_os_str().to_owned()], false) else {
            panic!("expected Run");
        };
        assert!(!l.app.splash_active(), "the setting is not read yet");
        let cfg = tempfile::tempdir().unwrap();
        l.app
            .configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        assert!(l.app.splash_active());
        // `splash = false` in the config turns it off
        let Prepared::Run(mut l) = prepare(vec![t.path().as_os_str().to_owned()], false) else {
            panic!("expected Run");
        };
        std::fs::write(cfg.path().join("config.toml"), "splash = false\n").unwrap();
        l.app
            .configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        assert!(!l.app.splash_active());
    }

    #[test]
    fn finish_writes_the_cwd_file_and_returns_0() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("cwd.txt");
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        assert_eq!(finish(&mut app, Some(&out), Ok(())), 0);
        let written = std::fs::read(&out).unwrap();
        assert!(!written.is_empty(), "the cwd was written");
    }

    #[test]
    fn finish_reports_a_loop_error_as_1() {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        assert_eq!(finish(&mut app, None, Err(anyhow::anyhow!("boom"))), 1);
    }

    #[test]
    fn finish_fails_when_the_cwd_file_cannot_be_written() {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        let bad = t.path().join("no/such dir/cwd.txt");
        assert_eq!(finish(&mut app, Some(&bad), Ok(())), 1);
    }

    // ---- HDIR-215: the last place ----

    struct Dirs {
        _t: tempfile::TempDir,
        start: PathBuf,
        a: PathBuf,
        b: PathBuf,
        cfg: PathBuf,
    }

    fn dirs() -> Dirs {
        let t = tempfile::tempdir().unwrap();
        // the panels hold the real path (macOS: /var is /private/var)
        let r = if cfg!(windows) {
            t.path().to_path_buf()
        } else {
            t.path().canonicalize().unwrap()
        };
        let (start, a, b, cfg) = (
            r.join("start"),
            r.join("한글 a 'q'"),
            r.join("b"),
            r.join("cfg"),
        );
        for d in [&start, &a, &b] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::write(a.join("f.txt"), "1").unwrap();
        Dirs {
            _t: t,
            start,
            a,
            b,
            cfg,
        }
    }

    /// `arg`: the start folder is given on the command line; else the
    /// program starts in the current folder (only read, never written).
    fn run_with(d: &Dirs, program: Program, arg: bool) -> Box<Launch> {
        let a: Vec<OsString> = if arg {
            vec![d.start.clone().into_os_string()]
        } else {
            Vec::new()
        };
        let Prepared::Run(mut l) = prepare_with(a, false, Some(program)) else {
            panic!("expected Run");
        };
        l.app.configure(Some(d.cfg.clone()), Some("truecolor"));
        l
    }

    fn settle(app: &mut App) {
        let end = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            app.tick();
            if (app.restore.pending.is_none() && app.panels.iter().all(|p| p.loading.is_none()))
                || std::time::Instant::now() > end
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    #[test]
    fn a_run_saves_its_place_at_the_end_and_the_next_one_goes_back() {
        let d = dirs();
        let mut first = run_with(&d, Program::Gui, false);
        settle(&mut first.app);
        // move the left panel to `a` and put the cursor on its file
        first.app.panels[0] = crate::panel::Panel::new(d.a.clone());
        first.app.panels[0].cursor = 1;
        first.app.active = 1;
        assert_eq!(finish(&mut first.app, None, Ok(())), 0);
        assert!(crate::restore::file(&d.cfg).exists());

        let mut second = run_with(&d, Program::Gui, false);
        settle(&mut second.app);
        assert!(crate::platform::same_dir(&second.app.panels[0].cwd, &d.a));
        assert_eq!(second.app.active, 1);
        assert_eq!(
            second.app.panels[0].current().map(|e| e.os_name.clone()),
            Some(OsString::from("f.txt"))
        );
        // the right panel was on the current folder
        let here = std::env::current_dir().unwrap();
        assert!(crate::platform::same_dir(&second.app.panels[1].cwd, &here));
    }

    #[test]
    fn a_folder_on_the_command_line_wins_over_the_saved_left_panel() {
        let d = dirs();
        let mut first = run_with(&d, Program::Gui, false);
        settle(&mut first.app);
        first.app.panels[0] = crate::panel::Panel::new(d.a.clone());
        first.app.panels[1] = crate::panel::Panel::new(d.b.clone());
        assert_eq!(finish(&mut first.app, None, Ok(())), 0);
        let mut next = run_with(&d, Program::Gui, true);
        settle(&mut next.app);
        assert!(crate::platform::same_dir(&next.app.panels[0].cwd, &d.start));
        assert!(crate::platform::same_dir(&next.app.panels[1].cwd, &d.b));
        assert_eq!(next.app.active, 0);
    }

    #[test]
    fn the_terminal_with_the_default_setting_leaves_the_windows_file_alone() {
        let d = dirs();
        let mut gui = run_with(&d, Program::Gui, false);
        settle(&mut gui.app);
        gui.app.panels[0] = crate::panel::Panel::new(d.a.clone());
        assert_eq!(finish(&mut gui.app, None, Ok(())), 0);
        let saved = std::fs::read(crate::restore::file(&d.cfg)).unwrap();

        let mut tui = run_with(&d, Program::Terminal, false);
        settle(&mut tui.app);
        assert!(
            crate::platform::same_dir(&tui.app.panels[0].cwd, &std::env::current_dir().unwrap()),
            "the terminal opens in the current folder"
        );
        tui.app.panels[0] = crate::panel::Panel::new(d.b.clone());
        assert_eq!(finish(&mut tui.app, None, Ok(())), 0);
        assert_eq!(std::fs::read(crate::restore::file(&d.cfg)).unwrap(), saved);
    }

    #[test]
    fn a_failed_run_and_a_failed_save_do_not_change_what_exit_means() {
        let d = dirs();
        // an error ends the run: the place is not saved
        let mut l = run_with(&d, Program::Gui, false);
        assert_eq!(finish(&mut l.app, None, Err(anyhow::anyhow!("boom"))), 1);
        assert!(!crate::restore::file(&d.cfg).exists());
        // a config folder that cannot be made: reported, exit stays 0
        let blocker = d.start.join("a file");
        std::fs::write(&blocker, "x").unwrap();
        let Prepared::Run(mut l) = prepare_with(
            vec![d.start.clone().into_os_string()],
            false,
            Some(Program::Gui),
        ) else {
            panic!("expected Run");
        };
        l.app
            .configure(Some(blocker.join("inside")), Some("truecolor"));
        assert_eq!(finish(&mut l.app, None, Ok(())), 0);
    }

    #[test]
    fn prepare_without_restore_never_saves() {
        let d = dirs();
        let Prepared::Run(mut l) = prepare(vec![d.start.clone().into_os_string()], false) else {
            panic!("expected Run");
        };
        l.app.configure(Some(d.cfg.clone()), Some("truecolor"));
        assert_eq!(finish(&mut l.app, None, Ok(())), 0);
        assert!(!crate::restore::file(&d.cfg).exists());
    }
}
