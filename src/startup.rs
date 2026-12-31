//! What `hdir` and `hdir-gui` share around the UI loop: command line, language,
//! the start directory and [`App`] creation before it, and the flush, upload
//! wait and cwd file after it.

use std::ffi::OsString;
use std::io::{IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::app::App;
use crate::cli::{self, Cli};
use crate::i18n;
pub use crate::restore::Program;
use crate::start_files::{Job, Reads};

/// An app ready to run.
pub struct Launch {
    pub app: App,
    /// `--cwd-file`: where to write the directory to cd to on exit.
    pub cwd_file: Option<PathBuf>,
}

pub enum Prepared {
    Run(Box<Launch>),
    /// Nothing to run (help, version, bad arguments): the process exit code,
    /// and why when that is an error (also printed to stderr).
    Exit(u8, Option<String>),
}

/// The user's own folders that start-up reads and writes in. The caller gives
/// them, so a test never reaches the real ones: the default is none.
#[derive(Debug, Clone, Default)]
pub struct UserDirs {
    /// Holds `config.toml` and the other files of hdir. They are read while
    /// the app is made, for [`App::configure_within`].
    pub config: Option<PathBuf>,
    /// Holds the note of a failed save of the last place.
    pub cache: Option<PathBuf>,
    /// Holds `.ssh/config`.
    pub home: Option<PathBuf>,
    /// The sockets of shared ssh connections (`ControlPath`). None: every
    /// command connects by itself, as always on Windows (its OpenSSH cannot
    /// share, see `remote::uses_master`).
    pub ssh_sockets: Option<PathBuf>,
}

impl UserDirs {
    /// The real ones, for the programs.
    pub fn system() -> Self {
        UserDirs {
            config: crate::config::default_config_dir(),
            cache: dirs::cache_dir(),
            home: dirs::home_dir(),
            ssh_sockets: ssh_sockets(),
        }
    }
}

#[cfg(unix)]
fn ssh_sockets() -> Option<PathBuf> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let cache = dirs::cache_dir();
    Some(crate::session::control_path(cache.as_deref(), uid))
}

#[cfg(not(unix))]
fn ssh_sockets() -> Option<PathBuf> {
    None
}

/// `hdir plugin add`: the exit code.
fn plugin_add(name: Option<OsString>, config: Option<PathBuf>) -> u8 {
    use crate::plugin::bundled;
    let windows = cfg!(windows);
    let Some(name) = name else {
        // (a closed pipe is no panic)
        let _ = std::io::stdout().write_all(bundled::list(windows).as_bytes());
        return 0;
    };
    let added = match config {
        Some(dir) => bundled::add(&dir, &name.to_string_lossy(), windows),
        None => Err(i18n::t("설정 폴더를 알 수 없음", "There is no config folder").into()),
    };
    match added {
        Ok(dir) => {
            let dir = crate::search_view::escaped(&dir.to_string_lossy());
            let said = crate::tr!(
                "넣음: {dir}\nhdir에서 \\ x + 로 열면 실행할 명령을 보이고 먼저 묻습니다.\n",
                "added: {dir}\nOpen it in hdir with \\ x + ; it shows the commands and asks first.\n"
            );
            let _ = std::io::stdout().write_all(said.as_bytes());
            0
        }
        Err(why) => {
            eprintln!("hdir: {}", why.trim_end());
            1
        }
    }
}

/// Parse `args` (after the program name), set the language and build the app
/// on the start directory. `need_terminal`: refuse to start without a tty
/// (the TUI does; the GUI has its own window).
pub fn prepare(args: impl IntoIterator<Item = OsString>, need_terminal: bool) -> Prepared {
    prepare_with(args, need_terminal, None, UserDirs::default())
}

/// [`prepare`] for a program that goes back to the last place (the
/// `restore` setting): `restore` names which program this is. `None` never
/// restores or saves the place.
pub fn prepare_with(
    args: impl IntoIterator<Item = OsString>,
    need_terminal: bool,
    restore: Option<Program>,
    user: UserDirs,
) -> Prepared {
    let lang = i18n::detect(|k| std::env::var(k).ok(), i18n::os_lang());
    i18n::set_lang(lang);
    let opts = match cli::parse_args(args) {
        Ok(Cli::Run(o)) => o,
        Ok(Cli::Help) => {
            print!("{}", cli::usage());
            return Prepared::Exit(0, None);
        }
        Ok(Cli::Version) => {
            println!("{}", cli::version_line());
            return Prepared::Exit(0, None);
        }
        Ok(Cli::PluginCheck(folder)) => {
            let report = crate::plugin::check::check(&folder);
            // (a closed pipe is no panic)
            let _ = std::io::stdout().write_all(report.text.as_bytes());
            return Prepared::Exit(u8::from(!report.ok), None);
        }
        Ok(Cli::PluginRepo(command)) => {
            let done = crate::plugin::command::run(&command, user.config.as_deref());
            // (a closed pipe is no panic)
            let _ = std::io::stdout().write_all(done.out.as_bytes());
            let _ = std::io::stderr().write_all(done.err.as_bytes());
            return Prepared::Exit(done.code, None);
        }
        Ok(Cli::PluginRemove { name, with_data }) => {
            let done = crate::plugin::command::remove(&name, with_data, user.config.as_deref());
            // (a closed pipe is no panic)
            let _ = std::io::stdout().write_all(done.out.as_bytes());
            let _ = std::io::stderr().write_all(done.err.as_bytes());
            return Prepared::Exit(done.code, None);
        }
        Ok(Cli::PluginAdd(name)) => return Prepared::Exit(plugin_add(name, user.config), None),
        Err(e) => {
            eprintln!("hdir: {e}\n\n{}", cli::usage());
            return Prepared::Exit(2, Some(e));
        }
    };
    let start = match cli::start_dir(opts.start_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("hdir: {e}");
            return Prepared::Exit(2, Some(e));
        }
    };
    if need_terminal
        && let Some(e) = cli::no_terminal(
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
        )
    {
        eprintln!("hdir: {e}");
        return Prepared::Exit(2, Some(e.to_string()));
    }
    let report = restore.and_then(|program| report_path(program, user.cache));
    let ssh_config = user.home.map(|h| h.join(".ssh").join("config"));
    let reads = user.config.map(|dir| {
        let job = Job {
            config_dir: Some(dir.clone()),
            program: restore,
            ssh_config: ssh_config.clone(),
            report: report.clone(),
            lang,
        };
        (dir, Reads::on_workers(&job))
    });
    let mut app = App::new(start.clone(), start);
    if restore == Some(Program::Gui) {
        app.failure_log.set_gui();
    }
    if let Some((dir, reads)) = reads {
        app.reads_began(Some(dir), reads);
    }
    if let Some(program) = restore {
        app.want_restore(program, opts.start_dir.is_some());
        app.restore.report = report;
    }
    app.base_lang = lang;
    // keys already on their way must not answer a question that opens by itself
    app.ask_guard = Duration::from_millis(400);
    // a job's question opens by itself once the user pauses
    app.ask_idle = Some(Duration::from_secs(1));
    // a job that takes longer opens its window
    app.job_window_after = Some(Duration::from_millis(500));
    app.reads_server_home = true;
    // `configure` shows it unless the config turns it off or has warnings
    app.want_splash();
    app.control_path = user.ssh_sockets.unwrap_or_default();
    app.ssh_config_path = ssh_config;
    app.drives = crate::drives::at_start();
    app.drive_source = crate::drives::Source::system();
    app.server_ui.run = crate::ssh_store::system_runner();
    // the real zoxide (found on PATH when asked); tests keep the disabled one
    app.zoxide = std::sync::Arc::new(crate::zoxide::System);
    // "end by force?" counts the wait for it
    app.writes_cwd_file = opts.cwd_file.is_some();
    Prepared::Run(Box::new(Launch {
        app,
        cwd_file: opts.cwd_file,
    }))
}

/// Where a failed save of the last place is noted for the next start. The
/// terminal shows it as it ends; the window cannot.
fn report_path(program: Program, cache: Option<PathBuf>) -> Option<PathBuf> {
    let cache = cache.filter(|_| program == Program::Gui)?;
    Some(cache.join(crate::APP_NAME).join("last-place-error"))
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

/// How hdir was ended, which sets how long the end may take.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Leave {
    /// A quit key, the window's close, Ctrl+C or an error. A terminal that
    /// is gone (SIGHUP) too: nobody waits for hdir then, and an edit that was
    /// saved is worth the time its upload takes.
    Asked,
    /// Ended from outside by who will not wait long (SIGTERM; macOS: Quit in
    /// the Dock, log-out).
    Unasked,
}

/// All an [`Leave::Unasked`] end waits for jobs and uploads together. The
/// saves before them have their own limits (about 10 s if none answers).
#[cfg(not(test))]
pub const UNASKED_WAIT: Duration = Duration::from_secs(10);
/// Tests wait it out.
#[cfg(test)]
pub const UNASKED_WAIT: Duration = Duration::from_millis(1500);

/// How long the end waits for the cwd file.
const CWD_WAIT: Duration = Duration::from_secs(5);

/// How long the folder history, the favorites and the failure log each get
/// to be written.
const WRITE_WAIT: Duration = Duration::from_secs(2);

/// How long a server being saved gets.
pub(crate) const SERVER_SAVE_WAIT: Duration = Duration::from_secs(10);

/// How long the stopped jobs get.
pub(crate) const JOBS_WAIT: Duration = Duration::from_secs(5);

/// What the quit steps work on.
struct Quit<'a> {
    app: &'a mut App,
    cwd_file: Option<&'a Path>,
    /// How the run ended, until the `result` step reports it.
    result: anyhow::Result<()>,
    /// Has hdir been told to hurry (a SIGTERM)? It may come while an [`Leave::Asked`] end waits, which then hurries too.
    stopped: &'a dyn Fn() -> bool,
    /// When a hurried end stops waiting.
    by: Option<Instant>,
    ok: bool,
    /// When the first step that saves to the config folder began.
    saves: Option<Instant>,
    /// The last wait for the favorites did not see them saved.
    fav_failed: bool,
    /// A step said something.
    said: bool,
}

/// stderr, noting that something was said.
struct Heard<'a>(&'a mut bool);

impl std::io::Write for Heard<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        *self.0 |= !buf.is_empty();
        std::io::stderr().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

impl Quit<'_> {
    fn config_wait(&mut self, normal: Duration) -> Duration {
        let now = Instant::now();
        config_wait(*self.saves.get_or_insert(now), now, normal)
    }
}

/// Until when a hurried end may wait: set once, when the hurry is first seen.
fn hurry(by: &mut Option<Instant>, stopped: &dyn Fn() -> bool) -> Option<Instant> {
    if by.is_none() && stopped() {
        *by = Some(Instant::now() + UNASKED_WAIT);
    }
    *by
}

type Step = (&'static str, fn(&mut Quit));

/// How long the end waits for zoxide to hear of the last folders.
#[cfg(not(test))]
const ZOXIDE_WAIT: Duration = Duration::from_millis(300);
/// Tests: a loaded machine (2-core gates, Windows) needs a wider margin for a
/// 50 ms fake `add` to land; the bound is what is tested, not its size.
#[cfg(test)]
const ZOXIDE_WAIT: Duration = Duration::from_millis(1500);

/// The quit steps in order. The cwd file is written before anything that can
/// take long: hdir may not be let finish.
fn steps() -> Vec<Step> {
    vec![
        ("abort", abort),
        ("visits", visits),
        ("favorites", favorites),
        ("aliases", aliases),
        ("settings", settings),
        ("place", place),
        ("cwd", cwd),
        ("zoxide", zoxide),
        ("save", save),
        ("jobs", jobs),
        ("favorites-note", favorites_note),
        ("notices", notices),
        ("uploads", uploads),
        ("failures", failures),
        ("result", report),
    ]
}

/// Run every step: one that panics fails the exit code, not the others.
fn run_steps(q: &mut Quit, steps: &[Step]) {
    for (_, step) in steps {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(q))).is_err() {
            q.ok = false;
        }
    }
}

/// `normal`, or what is left until `by` when that is less.
fn wait_left(by: Option<Instant>, normal: Duration) -> Duration {
    by.map_or(normal, |by| {
        normal.min(by.saturating_duration_since(Instant::now()))
    })
}

fn abort(q: &mut Quit) {
    if q.result.is_err() {
        // an error ends the run too: stop the jobs before waiting for them
        q.app.abort_jobs();
    }
}

fn visits(q: &mut Quit) {
    q.app.finish_visits();
    let wait = q.config_wait(WRITE_WAIT);
    if !q.app.flush_visits(wait) {
        q.said = true;
        say!(
            "hdir: {}",
            crate::tr!(
                "폴더 기록이 저장되지 않았을 수 있음",
                "folder history may not have been saved"
            )
        );
    }
}

fn favorites(q: &mut Quit) {
    let wait = q.config_wait(WRITE_WAIT);
    q.fav_failed = !q.app.flush_favorites(wait);
}

/// Said once, after the last wait: a later save takes an earlier one with it.
fn favorites_note(q: &mut Quit) {
    if q.fav_failed {
        q.said = true;
        say!(
            "hdir: {}",
            crate::tr!(
                "즐겨찾기가 저장되지 않았을 수 있음",
                "favorites may not have been saved"
            )
        );
    }
}

fn aliases(q: &mut Quit) {
    let wait = q.config_wait(crate::aliases::SAVE_WAIT);
    if !q.app.flush_aliases(wait) {
        q.said = true;
        say!(
            "hdir: {}",
            crate::tr!(
                "별칭이 저장되지 않았을 수 있음",
                "aliases may not have been saved"
            )
        );
    }
}

/// The answer to the question about the offline mode, and what was picked in
/// the settings window.
fn settings(q: &mut Quit) {
    // (a wait of no use is not counted among those of the config folder)
    if !q.app.offline_mode_written() {
        let wait = q.config_wait(WRITE_WAIT);
        if !q.app.flush_offline_mode(wait) {
            q.said = true;
            let offline = q.app.offline_mode_saving();
            say!(
                "hdir: {}",
                if offline {
                    crate::i18n::t(
                        "오프라인 모드 설정이 저장되지 않았을 수 있음",
                        "the offline mode may not have been saved",
                    )
                } else {
                    crate::i18n::t(
                        "바꾼 설정이 저장되지 않았을 수 있음",
                        "the changed setting may not have been saved",
                    )
                }
            );
            return;
        }
    }
    if let Some(why) = q.app.offline_mode_unsaved() {
        let why = crate::search_view::clean(&why);
        q.said = true;
        say!(
            "hdir: {}",
            crate::tr!(
                "오프라인 모드 저장 실패: {why}",
                "the offline mode was not saved: {why}"
            )
        );
    }
    let unsaved = q.app.space_unsaved().or_else(|| q.app.setting_unsaved());
    if let Some(why) = unsaved {
        let why = crate::search_view::clean(&why);
        q.said = true;
        say!(
            "hdir: {}",
            crate::tr!(
                "바꾼 설정 저장 실패: {why}",
                "the changed setting was not saved: {why}"
            )
        );
    }
}

/// How long the steps that save to the config folder may take together: when
/// it does not answer one of them, it does not answer the others.
const CONFIG_WAIT: Duration = Duration::from_secs(4);

/// What each of those steps gets at least.
const CONFIG_WAIT_FLOOR: Duration = Duration::from_millis(300);

/// `normal`, or what is left of [`CONFIG_WAIT`]; a healthy folder needs only
/// a moment, which each always gets.
fn config_wait(began: Instant, now: Instant, normal: Duration) -> Duration {
    let left = CONFIG_WAIT.saturating_sub(now.saturating_duration_since(began));
    normal.min(left.max(CONFIG_WAIT_FLOOR))
}

/// The longest the steps that save to the config folder take together: each
/// of them waits out what [`config_wait`] gives it, in their order.
fn longest_config_wait() -> Duration {
    let began = Instant::now();
    [
        WRITE_WAIT, // visits
        WRITE_WAIT, // favorites
        crate::aliases::SAVE_WAIT,
        WRITE_WAIT, // settings
        crate::restore::SAVE_WAIT,
        WRITE_WAIT, // favorites again, after the jobs (a move that ended)
        WRITE_WAIT, // failures
        WRITE_WAIT, // the journal
    ]
    .into_iter()
    .fold(Duration::ZERO, |spent, normal| {
        spent + config_wait(began, began + spent, normal)
    })
}

/// The longest the end waits beside the jobs, the server being saved and the
/// uploads: for the config folder, the cwd file and zoxide, where it has them.
pub(crate) fn longest_end_wait(config: bool, cwd_file: bool, zoxide: bool) -> Duration {
    [
        (config, longest_config_wait()),
        (cwd_file, CWD_WAIT),
        (zoxide, ZOXIDE_WAIT),
    ]
    .into_iter()
    .filter_map(|(waits, wait)| waits.then_some(wait))
    .sum()
}

/// The place both panels were at (`restore`): only after a normal end, and
/// a failure never stops the exit.
fn place(q: &mut Quit) {
    let absent = q.app.place_absent();
    let wait = q.config_wait(crate::restore::SAVE_WAIT);
    let save: Box<dyn FnOnce() -> Result<(), String> + Send> = if q.app.place_kept() {
        let why = crate::i18n::t(
            "전에 저장한 것을 시작할 때 읽지 못해 그대로 둠",
            "the one there could not be read at the start and is kept",
        );
        Box::new(move || Err(why.into()))
    } else if let Some((dir, saved)) = q.app.place_to_save() {
        Box::new(move || crate::restore::save_unless_back(&dir, &saved, absent))
    } else {
        return;
    };
    if q.result.is_ok()
        && let Err(e) = crate::restore::save_reported(q.app.restore.report.as_deref(), wait, save)
    {
        q.said = true;
        say!(
            "hdir: {}: {e}",
            crate::tr!("마지막 위치를 저장하지 못함", "last place not saved")
        );
    }
}

/// `update_zoxide`: the worker dies with the process, so it gets a moment.
/// Only a hint for another program's database: a miss is not reported.
fn zoxide(q: &mut Quit) {
    q.app.flush_zoxide(ZOXIDE_WAIT);
}

/// A server being saved gets longer than the other jobs: what ssh rejects in
/// an included file is put back only after its check.
fn save(q: &mut Quit) {
    let by = hurry(&mut q.by, q.stopped);
    let limit = wait_left(by, SERVER_SAVE_WAIT);
    q.ok &= q.app.quit_server_write(limit, &mut Heard(&mut q.said));
}

/// One wait for everything the quit stopped: a cancelled copy removes its
/// temporary files before it ends, a running delete is waited for within
/// the same limit, and what could not finish is reported once. This
/// comes before the uploads so the job is not still working during them.
fn jobs(q: &mut Quit) {
    let by = hurry(&mut q.by, q.stopped);
    let limit = wait_left(by, JOBS_WAIT);
    q.ok &= q.app.quit_jobs(limit, &mut Heard(&mut q.said));
    // a move that ended just now has its favorites to write
    if q.fav_failed || q.app.favorites_saving() || q.app.favorites_unsaved() {
        favorites(q);
    }
}

/// Rename failures that never got their turn on screen.
fn notices(q: &mut Quit) {
    for line in q.app.leftover_notices() {
        q.said = true;
        say!(
            "hdir: {}: {line}",
            crate::tr!("이름 변경 실패", "rename failed")
        );
    }
}

/// The record of failures, what failed during the end too.
fn failures(q: &mut Quit) {
    let wait = q.config_wait(WRITE_WAIT);
    q.app.flush_failure_log(wait);
    let wait = q.config_wait(WRITE_WAIT);
    q.app.flush_journal_last(wait);
}

/// An edited remote file may still be uploading; what does not arrive in
/// time keeps its copy. The UI is gone here, so the report is visible.
fn uploads(q: &mut Quit) {
    let stopped = q.stopped;
    let by = hurry(&mut q.by, stopped);
    let limit = wait_left(by, Duration::from_secs(120));
    let by = &mut q.by;
    let until = &mut || hurry(by, stopped);
    q.ok &= q.app.quit_uploads(limit, until, &mut Heard(&mut q.said));
}

fn report(q: &mut Quit) {
    if let Err(e) = std::mem::replace(&mut q.result, Ok(())) {
        q.said = true;
        say!("hdir: {e}");
        q.ok = false;
    }
}

fn cwd(q: &mut Quit) {
    let Some(path) = q.cwd_file else { return };
    // the new process writes it at its own end (see `crate::restart`); not
    // when hdir may be killed first
    if q.app.restart_wanted() && !(q.stopped)() {
        return;
    }
    if !write_cwd(path, q.app.exit_cwd()) {
        q.said = true;
        q.ok = false;
    }
}

/// Write `--cwd-file`; a failure is said and gives `false`.
pub(crate) fn write_cwd(path: &Path, dir: Option<&Path>) -> bool {
    // on a thread: its disk may not answer
    let (file, dir) = (path.to_path_buf(), dir.map(Path::to_path_buf));
    let written = crate::restore::save_within(CWD_WAIT, move || {
        cli::write_cwd_file(&file, dir.as_deref()).map_err(|e| e.to_string())
    });
    if let Err(e) = &written {
        say!("hdir: --cwd-file {}: {e}", path.display());
    }
    written.is_ok()
}

/// After the loop: wait for the folder history and favorites to be saved, zoxide (briefly) to be told,
/// stopped jobs to clean up and
/// edited remote files to upload, write the cwd file, report `result`. Returns the exit code (0 or 1).
pub fn finish(app: &mut App, cwd_file: Option<&Path>, result: anyhow::Result<()>) -> u8 {
    finish_as(Leave::Asked, &|| false, app, cwd_file, result)
}

/// [`finish`], within the limits of `leave`. Once `stopped` says so (see
/// [`crate::term::kill_requested`]) it is an [`Leave::Unasked`] end, from the
/// start or from the middle of the wait for uploads (the one for jobs is
/// short anyway).
pub fn finish_as(
    leave: Leave,
    stopped: &dyn Fn() -> bool,
    app: &mut App,
    cwd_file: Option<&Path>,
    result: anyhow::Result<()>,
) -> u8 {
    let leave = if stopped() { Leave::Unasked } else { leave };
    let mut q = Quit {
        app,
        cwd_file,
        result,
        stopped: match leave {
            Leave::Asked => stopped,
            Leave::Unasked => &|| true,
        },
        by: None,
        ok: true,
        saves: None,
        fav_failed: false,
        said: false,
    };
    run_steps(&mut q, &steps());
    q.app.exit_said = q.said || !q.ok;
    u8::from(!q.ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_is_counted_in_the_longest_wait() {
        let began = Instant::now();
        let steps = [
            WRITE_WAIT,
            WRITE_WAIT,
            crate::aliases::SAVE_WAIT,
            WRITE_WAIT,
            crate::restore::SAVE_WAIT,
            WRITE_WAIT,
            WRITE_WAIT, // failures
            WRITE_WAIT, // journal
        ];
        let all = steps.into_iter().fold(Duration::ZERO, |spent, normal| {
            spent + config_wait(began, began + spent, normal)
        });
        assert_eq!(longest_config_wait(), all);
    }

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn only_the_window_notes_a_failed_save_for_later() {
        let cache = Path::new("캐시 'q'");
        let note = report_path(Program::Gui, Some(cache.into())).unwrap();
        assert!(note.starts_with(cache.join(crate::APP_NAME)), "{note:?}");
        assert_eq!(report_path(Program::Terminal, Some(cache.into())), None);
        assert_eq!(report_path(Program::Gui, None), None);
    }

    #[test]
    fn an_app_that_was_given_no_folder_has_none_for_the_ssh_sockets() {
        let t = tempfile::tempdir().unwrap();
        let app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        assert_eq!(app.control_path, PathBuf::new());
        let Prepared::Run(l) = prepare(args(&[t.path().to_str().unwrap()]), false) else {
            panic!("an app");
        };
        assert_eq!(l.app.control_path, PathBuf::new());
    }

    #[test]
    fn the_programs_share_ssh_connections_where_ssh_can() {
        let user = UserDirs::system();
        #[cfg(unix)]
        {
            // SAFETY: getuid has no preconditions and cannot fail.
            let uid = unsafe { libc::getuid() };
            let cache = dirs::cache_dir();
            let expected = crate::session::control_path(cache.as_deref(), uid);
            assert_eq!(user.ssh_sockets, Some(expected));
        }
        #[cfg(not(unix))]
        assert_eq!(user.ssh_sockets, None);
        let t = tempfile::tempdir().unwrap();
        let sockets = t.path().join("cm-%C");
        let user = UserDirs {
            ssh_sockets: Some(sockets.clone()),
            ..UserDirs::default()
        };
        let at = args(&[t.path().to_str().unwrap()]);
        let Prepared::Run(l) = prepare_with(at, false, None, user) else {
            panic!("an app");
        };
        assert_eq!(l.app.control_path, sockets);
    }

    #[test]
    fn help_and_version_exit_cleanly() {
        assert!(matches!(
            prepare(args(&["--help"]), false),
            Prepared::Exit(0, _)
        ));
        assert!(matches!(
            prepare(args(&["-V"]), false),
            Prepared::Exit(0, _)
        ));
    }

    #[test]
    fn bad_arguments_exit_with_2() {
        assert!(matches!(
            prepare(args(&["--nope"]), false),
            Prepared::Exit(2, _)
        ));
        assert!(matches!(
            prepare(args(&["--cwd-file"]), false),
            Prepared::Exit(2, _)
        ));
    }

    #[test]
    fn plugin_add_writes_into_the_config_folder_it_was_given() {
        let config = tempfile::tempdir().unwrap();
        let add = |words: &[&str], config: Option<&Path>| {
            let user = UserDirs {
                config: config.map(Path::to_path_buf),
                ..UserDirs::default()
            };
            match prepare_with(args(words), true, None, user) {
                Prepared::Exit(code, _) => code,
                Prepared::Run(_) => panic!("no window"),
            }
        };
        let here = Some(config.path());
        assert_eq!(add(&["plugin", "add"], here), 0);
        assert_eq!(std::fs::read_dir(config.path()).unwrap().count(), 0);
        assert_eq!(add(&["plugin", "add", "nope"], here), 1);
        assert_eq!(add(&["plugin", "add", "s3"], None), 1);
        assert_eq!(add(&["plugin", "add", "s3"], here), 0);
        let made = config.path().join("plugins").join("s3");
        assert!(made.join("plugin.toml").is_file());
        assert_eq!(add(&["plugin", "add", "s3"], here), 1, "it is there");
    }

    #[test]
    fn a_missing_start_dir_exits_with_2() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("없는 dir");
        let a = vec![gone.into_os_string()];
        assert!(matches!(prepare(a, false), Prepared::Exit(2, _)));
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
        assert!(l.app.writes_cwd_file);
        // the start dir is resolved: macOS has its temp dir behind a link
        let dir = crate::cmdline::canonical_dir(&dir).unwrap();
        assert_eq!(l.app.panels[0].cwd, dir);
    }

    fn job(dir: &Path) -> Job {
        Job {
            config_dir: Some(dir.to_path_buf()),
            program: None,
            ssh_config: None,
            report: None,
            lang: i18n::lang(),
        }
    }

    #[test]
    fn the_config_is_read_while_the_app_is_made() {
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        std::fs::create_dir(&cfg).unwrap();
        std::fs::write(cfg.join("config.toml"), "confirm_quit = false\n").unwrap();
        let user = UserDirs {
            config: Some(cfg.clone()),
            ..UserDirs::default()
        };
        let at = args(&[t.path().to_str().unwrap()]);
        let Prepared::Run(l) = prepare_with(at, false, None, user) else {
            panic!("an app");
        };
        let mut app = l.app;
        assert!(app.is_reading());
        let long = Duration::from_secs(30);
        app.configure_within(Some(cfg.clone()), None, long);
        assert!(!app.settings.confirm_quit);
        // another folder is read for itself
        let other = t.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("config.toml"), "splash = false\n").unwrap();
        app.reads_began(Some(cfg.clone()), Reads::on_workers(&job(&cfg)));
        app.configure_within(Some(other), None, long);
        assert!(app.settings.confirm_quit && !app.settings.splash);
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
    fn finish_counts_and_saves_the_folder_hdir_is_left_in() {
        let t = tempfile::tempdir().unwrap();
        for leave in [Leave::Asked, Leave::Unasked] {
            let cfg = tempfile::tempdir().unwrap();
            let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
            app.configure(Some(cfg.path().to_path_buf()), None);
            app.tick(); // (too short a stay to count by itself)
            finish_as(leave, &|| false, &mut app, None, Ok(()));
            // (the end does not wait for a slow disk: the test does)
            app.flush_visits(Duration::from_secs(30));
            let saved = crate::frecency::load(cfg.path()).db;
            let counts: Vec<f64> = saved.entries().iter().map(|e| e.count).collect();
            assert_eq!(counts, [1.0], "{leave:?}");
        }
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

    // ---- HDIR-217: what the end waits for ----

    #[test]
    fn the_longest_end_wait_adds_the_shared_config_wait_once() {
        let none = longest_end_wait(false, false, false);
        assert_eq!(none, Duration::ZERO);
        // visits 2 + favorites 2 (the 4 s they share), then six floors
        // (aliases, settings, place, favorites after the jobs, failures, the
        // journal)
        let config = longest_end_wait(true, false, false);
        assert_eq!(config, Duration::from_millis(5800));
        assert_eq!(longest_end_wait(false, true, false), CWD_WAIT);
        assert_eq!(longest_end_wait(false, false, true), ZOXIDE_WAIT);
        assert_eq!(
            longest_end_wait(true, true, true),
            config + CWD_WAIT + ZOXIDE_WAIT
        );
    }

    /// A zoxide whose `add` takes `delay`, or waits until `hold` is dropped.
    struct SlowZoxide {
        delay: Duration,
        hold: Option<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
        added: std::sync::Mutex<Vec<PathBuf>>,
    }

    impl crate::zoxide::Runner for SlowZoxide {
        fn list(&self) -> Result<Vec<crate::zoxide::Row>, crate::zoxide::Failure> {
            Err(crate::zoxide::Failure::Missing)
        }
        fn add(&self, path: &Path) -> Result<(), crate::zoxide::Failure> {
            if let Some(hold) = &self.hold {
                let _ = hold.lock().unwrap().recv();
            }
            std::thread::sleep(self.delay);
            self.added.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
    }

    /// An app that has just come to its folder, so only the end counts it.
    fn just_arrived(t: &Path) -> App {
        let mut app = App::new(t.to_path_buf(), t.to_path_buf());
        app.tick();
        app
    }

    fn arrived_with(t: &Path, zoxide: std::sync::Arc<SlowZoxide>) -> App {
        let mut app = just_arrived(t);
        app.settings.dir_jump.update_zoxide = true;
        app.zoxide = zoxide;
        app
    }

    #[test]
    fn the_end_waits_for_zoxide_to_hear_of_the_last_folder() {
        let t = tempfile::tempdir().unwrap();
        let zox = std::sync::Arc::new(SlowZoxide {
            delay: Duration::from_millis(50),
            hold: None,
            added: Default::default(),
        });
        let mut app = arrived_with(t.path(), zox.clone());
        let folder = crate::platform::shown_path(&app.panels[0].cwd);
        assert_eq!(finish(&mut app, None, Ok(())), 0);
        assert_eq!(*zox.added.lock().unwrap(), [folder]);
    }

    #[test]
    fn a_zoxide_that_hangs_does_not_hang_the_end() {
        let t = tempfile::tempdir().unwrap();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let zox = std::sync::Arc::new(SlowZoxide {
            delay: Duration::ZERO,
            hold: Some(std::sync::Mutex::new(hold)),
            added: Default::default(),
        });
        let mut app = arrived_with(t.path(), zox.clone());
        let start = Instant::now();
        assert_eq!(finish(&mut app, None, Ok(())), 0, "only a hint was lost");
        assert!(start.elapsed() < ZOXIDE_WAIT + Duration::from_secs(3));
        assert!(zox.added.lock().unwrap().is_empty(), "still held");
        drop(release);
    }

    #[test]
    fn the_folder_of_the_end_is_written_before_finish_returns() {
        let t = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let mut app = just_arrived(t.path());
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        let written = std::sync::Arc::new(std::sync::Mutex::new(0));
        let seen = written.clone();
        app.visit_commit = std::sync::Arc::new(move |_, changes| {
            std::thread::sleep(Duration::from_millis(100));
            *seen.lock().unwrap() += changes.len();
            Ok(())
        });
        assert_eq!(finish(&mut app, None, Ok(())), 0);
        assert_eq!(*written.lock().unwrap(), 1, "finish_visits, then flush");
    }

    // ---- HDIR-280: the quit steps ----

    #[test]
    fn an_end_writes_everything_quick_before_it_waits() {
        let names: Vec<_> = steps().iter().map(|s| s.0).collect();
        assert_eq!(
            names,
            [
                "abort",
                "visits",
                "favorites",
                "aliases",
                "settings",
                "place",
                "cwd",
                "zoxide",
                "save",
                "jobs",
                "favorites-note",
                "notices",
                "uploads",
                "failures",
                "result"
            ]
        );
    }

    #[test]
    fn a_step_that_panics_does_not_stop_the_others() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("cwd.txt");
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        let cwd = *steps().iter().find(|s| s.0 == "cwd").expect("the cwd step");
        let mut q = Quit {
            app: &mut app,
            cwd_file: Some(&out),
            result: Ok(()),
            stopped: &|| false,
            by: None,
            ok: true,
            saves: None,
            fav_failed: false,
            said: false,
        };
        run_steps(&mut q, &[("boom", |_| panic!("boom")), cwd]);
        assert!(!q.ok, "exit code 1");
        assert!(out.exists(), "the step after it ran");
    }

    #[test]
    fn a_save_waits_for_the_lock_less_than_the_shortest_end_waits_for_it() {
        let began = Instant::now();
        let shortest = config_wait(began, began + 2 * CONFIG_WAIT, Duration::from_secs(2));
        assert!(crate::favsync::LOCK_WAIT < shortest, "{shortest:?}");
    }

    #[test]
    fn a_favorites_save_made_good_by_a_later_one_is_not_warned_about() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let t = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.configure(Some(cfg.path().to_path_buf()), None);
        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        let step = |name: &str| *steps().iter().find(|s| s.0 == name).expect("the step");
        let held = crate::favsync::lock(cfg.path(), Duration::ZERO, &mut || {}).unwrap();
        // "add the current folder"
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        let mut q = Quit {
            app: &mut app,
            cwd_file: None,
            result: Ok(()),
            stopped: &|| false,
            by: None,
            ok: true,
            saves: None,
            fav_failed: false,
            said: false,
        };
        run_steps(&mut q, &[step("favorites")]);
        assert!(q.fav_failed);
        drop(held);
        // a label: the next save, which takes the first one with it
        press(q.app, KeyCode::F(11));
        press(q.app, KeyCode::Down);
        press(q.app, KeyCode::F(2));
        press(q.app, KeyCode::Char('x'));
        press(q.app, KeyCode::Enter);
        run_steps(&mut q, &[step("jobs")]);
        assert!(!q.fav_failed);
        let list = crate::places::load_favorites(Some(cfg.path())).0;
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list.entries()[0].label(), Some("x"));
    }

    #[test]
    fn the_end_tries_a_failed_favorites_save_again_before_it_warns() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let t = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.configure(Some(cfg.path().to_path_buf()), None);
        let held = crate::favsync::lock(cfg.path(), Duration::ZERO, &mut || {}).unwrap();
        // "add the current folder"
        for code in [KeyCode::F(11), KeyCode::Enter] {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        let start = Instant::now();
        while app.favorites_saving() {
            assert!(start.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(app.favorites_unsaved());
        drop(held);
        let mut q = Quit {
            app: &mut app,
            cwd_file: None,
            result: Ok(()),
            stopped: &|| false,
            by: None,
            ok: true,
            saves: None,
            fav_failed: false,
            said: false,
        };
        let step = *steps().iter().find(|s| s.0 == "favorites").expect("step");
        run_steps(&mut q, &[step]);
        assert!(!q.fav_failed);
        let list = crate::places::load_favorites(Some(cfg.path())).0;
        assert_eq!(list.len(), 1, "{list:?}");
    }

    #[test]
    fn the_end_says_that_the_offline_mode_was_not_saved() {
        let t = tempfile::tempdir().unwrap();
        for (text, told) in [("[ui\n", true), ("lang = \"ko\"\n", false)] {
            let cfg = tempfile::tempdir().unwrap();
            let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
            app.configure(Some(cfg.path().to_path_buf()), None);
            std::fs::write(cfg.path().join("config.toml"), text).unwrap();
            app.save_offline_mode();
            let mut q = Quit {
                app: &mut app,
                cwd_file: None,
                result: Ok(()),
                stopped: &|| false,
                by: None,
                ok: true,
                saves: None,
                fav_failed: false,
                said: false,
            };
            let step = *steps().iter().find(|s| s.0 == "settings").expect("step");
            run_steps(&mut q, &[step]);
            assert!(q.ok);
            assert_eq!(q.said, told, "{text}");
        }
    }

    #[test]
    fn the_end_waits_for_a_changed_setting_and_says_that_it_was_not_saved() {
        let t = tempfile::tempdir().unwrap();
        for (text, told) in [("[ui\n", true), ("# mine\n", false)] {
            let cfg = tempfile::tempdir().unwrap();
            let file = cfg.path().join("config.toml");
            let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
            app.configure(Some(cfg.path().to_path_buf()), None);
            app.toggle_settings();
            let until = Instant::now() + Duration::from_secs(30);
            while app.setting_win.as_ref().is_some_and(|p| p.loading()) {
                assert!(Instant::now() < until);
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            std::fs::write(&file, text).unwrap();
            let mouse = crate::setting_text::Key::top("mouse");
            app.pick_setting(mouse, Some(toml::Value::Boolean(false)));
            // (how long that takes is not looked at here)
            assert!(app.flush_offline_mode(Duration::from_secs(30)));
            let mut q = Quit {
                app: &mut app,
                cwd_file: None,
                result: Ok(()),
                stopped: &|| false,
                by: None,
                ok: true,
                saves: None,
                fav_failed: false,
                said: false,
            };
            let step = *steps().iter().find(|s| s.0 == "settings").expect("step");
            run_steps(&mut q, &[step]);
            assert_eq!(q.said, told, "{text}");
            let saved = std::fs::read_to_string(&file).unwrap();
            assert_eq!(saved.contains("mouse = false"), !told, "{saved}");
        }
    }

    #[test]
    fn the_end_does_not_wait_for_good_for_a_setting_and_says_so() {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        let (go, held) = std::sync::mpsc::channel::<()>();
        app.write_answer(move || {
            let _ = held.recv();
        });
        let mut q = Quit {
            app: &mut app,
            cwd_file: None,
            result: Ok(()),
            stopped: &|| false,
            by: None,
            ok: true,
            saves: None,
            fav_failed: false,
            said: false,
        };
        let step = *steps().iter().find(|s| s.0 == "settings").expect("step");
        run_steps(&mut q, &[step]);
        assert!(q.said);
        drop(go);
    }

    #[test]
    fn the_waits_of_an_unasked_end_share_one_short_limit() {
        let long = Duration::from_secs(120);
        assert_eq!(wait_left(None, long), long);
        let by = Instant::now() + UNASKED_WAIT;
        assert!(wait_left(Some(by), long) <= UNASKED_WAIT);
        assert!(wait_left(Some(by), long) > UNASKED_WAIT / 2);
        let short = Duration::from_millis(5);
        assert_eq!(wait_left(Some(by), short), short);
        assert_eq!(wait_left(Some(Instant::now()), long), Duration::ZERO);
    }

    // ---- HDIR-289: told to go ----

    #[test]
    fn a_hurried_end_has_one_limit_that_later_looks_do_not_move() {
        let mut by = None;
        assert_eq!(hurry(&mut by, &|| false), None);
        let first = hurry(&mut by, &|| true);
        assert!(first.is_some());
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(hurry(&mut by, &|| true), first);
        assert_eq!(hurry(&mut by, &|| false), first);
    }

    #[test]
    fn a_closed_terminal_gives_an_upload_its_time() {
        // longer than a hurried end would wait
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.upload_that_ends_after(UNASKED_WAIT * 2);
        let began = Instant::now();
        let code = finish_as(Leave::Asked, &|| false, &mut app, None, Ok(()));
        assert_eq!(code, 0, "uploaded");
        assert!(began.elapsed() >= UNASKED_WAIT * 2);
    }

    #[test]
    fn an_end_told_to_go_does_not_wait_two_minutes_for_an_upload() {
        // from the start, and in the middle of the wait of a quit key
        for after in [Duration::ZERO, Duration::from_millis(300)] {
            let t = tempfile::tempdir().unwrap();
            let out = t.path().join("cwd.txt");
            let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
            app.upload_that_ends_after(Duration::from_secs(3600));
            let began = Instant::now();
            let stopped = || began.elapsed() >= after;
            let code = finish_as(Leave::Asked, &stopped, &mut app, Some(&out), Ok(()));
            assert_eq!(code, 1, "the upload was not finished");
            assert!(began.elapsed() >= UNASKED_WAIT, "it had its time");
            assert!(began.elapsed() < Duration::from_secs(60));
            assert!(out.exists());
        }
    }

    #[test]
    fn an_end_told_to_go_gives_up_on_a_save_that_does_not_answer() {
        let t = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let out = t.path().join("cwd.txt");
        let mut app = just_arrived(t.path());
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = std::sync::Mutex::new(hold);
        app.visit_commit = std::sync::Arc::new(move |_, _| {
            let _ = hold.lock().unwrap().recv();
            Ok(())
        });
        let began = Instant::now();
        finish_as(Leave::Asked, &|| true, &mut app, Some(&out), Ok(()));
        let took = began.elapsed();
        assert!(
            took >= Duration::from_secs(2),
            "it was waited for: {took:?}"
        );
        assert!(took < Duration::from_secs(60), "{took:?}");
        assert!(out.exists());
        drop(release);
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

    /// The window's or terminal's start with the user's folders inside `d`.
    fn prepared(d: &Dirs, args: Vec<OsString>, program: Program) -> Box<Launch> {
        let user = UserDirs {
            cache: Some(d._t.path().join("cache")),
            home: Some(d._t.path().join("home")),
            ..UserDirs::default()
        };
        let Prepared::Run(l) = prepare_with(args, false, Some(program), user) else {
            panic!("expected Run");
        };
        l
    }

    /// `arg`: the start folder is given on the command line; else the
    /// program starts in the current folder (only read, never written).
    fn run_with(d: &Dirs, program: Program, arg: bool) -> Box<Launch> {
        let a: Vec<OsString> = if arg {
            vec![d.start.clone().into_os_string()]
        } else {
            Vec::new()
        };
        let mut l = prepared(d, a, program);
        l.app.configure(Some(d.cfg.clone()), Some("truecolor"));
        l
    }

    fn settle(app: &mut App) {
        let end = std::time::Instant::now() + Duration::from_secs(30);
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
    fn a_test_run_of_the_window_reaches_no_user_file() {
        let d = dirs();
        let l = prepared(&d, Vec::new(), Program::Gui);
        assert!(l.app.restore.report.is_some(), "the window notes");
        for path in [&l.app.restore.report, &l.app.ssh_config_path] {
            assert!(
                path.as_deref().is_none_or(|p| p.starts_with(d._t.path())),
                "{path:?}"
            );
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
    fn the_waits_for_the_config_folder_have_a_common_limit() {
        let began = Instant::now();
        let mut now = began;
        for normal in [2, 2, 3, 2] {
            now += config_wait(began, now, Duration::from_secs(normal));
        }
        assert!(now - began <= Duration::from_secs(5), "{:?}", now - began);
        let normal = Duration::from_secs(2);
        assert_eq!(config_wait(began, began, normal), normal);
        let late = config_wait(began, began + Duration::from_secs(60), normal);
        assert!(late >= Duration::from_millis(200), "a healthy one is saved");
    }

    #[test]
    fn a_place_that_is_not_saved_over_an_unread_one_is_told() {
        let d = dirs();
        std::fs::create_dir_all(&d.cfg).unwrap();
        let file = crate::restore::file(&d.cfg);
        std::fs::write(&file, "version = 99\n").unwrap();
        let mut l = prepared(&d, vec![d.start.clone().into_os_string()], Program::Gui);
        l.app.configure(Some(d.cfg.clone()), Some("truecolor"));
        assert!(l.app.place_kept());
        let note = d.start.join("note");
        l.app.restore.report = Some(note.clone());
        assert_eq!(finish(&mut l.app, None, Ok(())), 0);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "version = 99\n");
        // a window tells it at its next start
        assert!(!std::fs::read(&note).unwrap().is_empty());
        // nothing to tell when it is not saved at all, or was
        std::fs::write(&file, "").unwrap();
        l.app.configure(Some(d.cfg.clone()), Some("truecolor"));
        assert!(!l.app.place_kept());
        std::fs::write(&file, "version = 99\n").unwrap();
        std::fs::write(d.cfg.join("config.toml"), "restore = false\n").unwrap();
        l.app.configure(Some(d.cfg.clone()), Some("truecolor"));
        assert!(!l.app.place_kept());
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
        let mut l = prepared(&d, vec![d.start.clone().into_os_string()], Program::Gui);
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

    #[test]
    fn a_refused_command_line_says_why() {
        let why = |a: &[&str]| match prepare(args(a), false) {
            Prepared::Exit(code, why) => (code, why),
            Prepared::Run(_) => panic!("{a:?} ran"),
        };
        let (code, error) = why(&["--bogus 'x'"]);
        assert_eq!(code, 2);
        assert!(
            error.as_deref().unwrap_or("").contains("--bogus 'x'"),
            "{error:?}"
        );
        let t = tempfile::tempdir().unwrap();
        let missing = t.path().join("없는 '폴더' \"q\"");
        let (code, error) = why(&[missing.to_str().unwrap()]);
        assert_eq!(code, 2);
        let error = error.unwrap_or_default();
        // the folder and the system's reason
        assert!(
            error.starts_with(&format!("{}: ", missing.display())),
            "{error}"
        );
        for asked in ["--help", "--version"] {
            assert_eq!(why(&[asked]), (0, None));
        }
    }
}
