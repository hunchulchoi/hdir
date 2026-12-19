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

/// After the loop: wait for the folder history and favorites to be saved, stopped jobs to clean up and
/// edited remote files to upload, write the cwd file, report `result`. Returns the exit code (0 or 1).
pub fn finish(app: &mut App, cwd_file: Option<&Path>, result: anyhow::Result<()>) -> u8 {
    if result.is_err() {
        // an error ends the run too: stop the jobs before waiting for them
        app.abort_jobs();
    }
    app.finish_visits();
    if !app.flush_visits(Duration::from_secs(2)) {
        eprintln!(
            "hdir: {}",
            crate::tr!(
                "폴더 기록이 저장되지 않았을 수 있음",
                "folder history may not have been saved"
            )
        );
    }
    if !app.flush_favorites(Duration::from_secs(2)) {
        eprintln!(
            "hdir: {}",
            crate::tr!(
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
            crate::tr!("이름 변경 실패", "rename failed")
        );
    }
    // An edited remote file may still be uploading.
    // The UI is gone here, so the report is visible.
    let uploaded = app.quit_uploads(Duration::from_secs(120), &mut std::io::stderr());
    let mut ok = uploaded && job_clean;
    if let Err(e) = result {
        eprintln!("hdir: {e}");
        ok = false;
    }
    if let Some(path) = cwd_file
        && let Err(e) = cli::write_cwd_file(path, app.exit_cwd())
    {
        eprintln!("hdir: --cwd-file {}: {e}", path.display());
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
}
