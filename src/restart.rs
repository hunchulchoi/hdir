//! HDIR-428: start hdir again, both panels where they are.
//!
//! What is chosen (the program, its arguments and folder, the handed place)
//! are pure functions; [`begin`], [`end_in_terminal`] and [`end_in_window`]
//! are what the two programs call.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::app::App;
use crate::restore::{self, Saved};
use crate::{startup, term};

/// Hands the place of the panels to the new process.
pub const PLACE_VAR: &str = "HDIR_RESTART_PLACE";
/// A longer value is not ours.
const PLACE_MAX: usize = 64 * 1024;
/// How long the folder of the new process may take to answer.
const DIR_WAIT: Duration = Duration::from_secs(2);

/// The text for [`PLACE_VAR`]; `None` when the place cannot be handed over.
pub fn place_var(saved: &Saved) -> Option<String> {
    let text = restore::encode(saved);
    (text.len() <= PLACE_MAX && restore::decode(&text).is_some()).then_some(text)
}

/// The place in the value of [`PLACE_VAR`]. Whoever sets it chooses which
/// folders hdir shows first, as with an argument, and nothing else.
pub fn handed_place(var: Option<OsString>) -> Option<Saved> {
    let text = var?.into_string().ok()?;
    if text.len() > PLACE_MAX {
        return None;
    }
    restore::decode(&text)
}

/// The file of this program to start again: the one it was called by (with
/// a folder, or looked up in `PATH` as a shell does), else the running one.
/// `suffix`: what the names of programs end in (`.exe`).
pub fn program(
    argv0: &OsStr,
    start_dir: &Path,
    path_var: Option<&OsStr>,
    exe: Option<&Path>,
    suffix: &str,
    is_exec: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut name = argv0.to_os_string();
    let has_suffix = argv0
        .as_encoded_bytes()
        .to_ascii_lowercase()
        .ends_with(suffix.as_bytes());
    if !has_suffix {
        name.push(suffix);
    }
    let named = Path::new(&name);
    let checked = |p: PathBuf| is_exec(&p).then_some(p);
    // (in a brew folder the version may be an old one: `opt` is the current)
    let through = |p: PathBuf| through_opt(&p).and_then(checked).or_else(|| checked(p));
    let called = if argv0.is_empty() {
        None
    } else if named.components().count() > 1 {
        through(start_dir.join(named))
    } else {
        path_var.and_then(|path| {
            std::env::split_paths(path).find_map(|dir| checked(start_dir.join(dir).join(named)))
        })
    };
    called.or_else(|| through(without_deleted(exe?)))
}

/// `<prefix>/Cellar/<formula>/<version>/<rest>` as
/// `<prefix>/opt/<formula>/<rest>`.
fn through_opt(path: &Path) -> Option<PathBuf> {
    let parts: Vec<_> = path.components().collect();
    let cellar = parts.iter().position(|c| c.as_os_str() == "Cellar")?;
    let rest = parts.get(cellar + 3..).filter(|r| !r.is_empty())?;
    let mut out: PathBuf = parts[..cellar].iter().collect();
    out.push("opt");
    out.push(parts[cellar + 1]);
    out.extend(rest);
    Some(out)
}

/// Linux names the file of a replaced program `... (deleted)`.
fn without_deleted(exe: &Path) -> PathBuf {
    let bytes = exe.as_os_str().as_encoded_bytes();
    match bytes.strip_suffix(b" (deleted)") {
        // SAFETY: cut before a piece of valid UTF-8, as the encoding allows
        Some(kept) => unsafe { OsStr::from_encoded_bytes_unchecked(kept) }.into(),
        None => exe.to_path_buf(),
    }
}

/// The arguments of the new process: the cwd file alone. The folder of the
/// command line may be gone, and the handed place says more.
pub fn args(cwd_file: Option<&Path>, start_dir: &Path) -> Vec<OsString> {
    cwd_file.map_or_else(Vec::new, |file| {
        vec!["--cwd-file".into(), start_dir.join(file).into()]
    })
}

/// The working folder of the new process: home, for the panels come from the
/// handed place. (A folder a program works in cannot be renamed on Windows,
/// nor its disk ejected.) Without such a place the `active` panel's.
pub fn folder(
    active: Option<&Path>,
    handed: bool,
    home: Option<&Path>,
    is_dir: &dyn Fn(&Path) -> bool,
) -> PathBuf {
    [active.filter(|_| !handed), home]
        .into_iter()
        .flatten()
        .find(|d| is_dir(d))
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
}

/// The new process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Again {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub dir: PathBuf,
    pub place: Option<String>,
}

impl Again {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).current_dir(&self.dir);
        if let Some(place) = &self.place {
            command.env(PLACE_VAR, place);
        }
        command
    }
}

/// What was noted as hdir started.
#[derive(Debug, Default)]
pub struct Began {
    argv0: OsString,
    dir: PathBuf,
    /// `PATH` then: `hdir-gui` may take the one of the login shell later.
    path: Option<OsString>,
    exe: Option<PathBuf>,
    place: Option<Saved>,
}

/// The first thing `main` does: note how hdir was started, and take the
/// handed place out of the environment, so that no program hdir starts gets
/// it. To be called before any thread.
pub fn begin() -> Began {
    let var = std::env::var_os(PLACE_VAR);
    if var.is_some() {
        // SAFETY: no other thread is running yet (see above).
        unsafe { std::env::remove_var(PLACE_VAR) };
    }
    Began {
        argv0: std::env::args_os().next().unwrap_or_default(),
        dir: std::env::current_dir().unwrap_or_default(),
        path: std::env::var_os("PATH"),
        exe: std::env::current_exe().ok(),
        place: handed_place(var),
    }
}

impl Began {
    /// Give the app the place of the process before. To be done before it is
    /// configured. The start screen was seen then.
    pub fn hand_to(&mut self, app: &mut App) {
        app.restore.handed = self.place.take();
        if app.restore.handed.is_some() {
            app.skip_splash();
        }
    }

    /// Choose what to start, from the disk as it is now.
    fn again(&self, wanted: &Wanted) -> Option<Again> {
        let program = program(
            &self.argv0,
            &self.dir,
            self.path.as_deref(),
            self.exe.as_deref(),
            std::env::consts::EXE_SUFFIX,
            &executable,
        )?;
        Some(Again {
            program,
            args: args(wanted.cwd_file.as_deref(), &self.dir),
            // (the disk may not answer)
            dir: folder(
                wanted.active_dir.as_deref(),
                wanted.place.is_some(),
                dirs::home_dir().as_deref(),
                &|d| {
                    let d = d.to_path_buf();
                    restore::save_within(DIR_WAIT, move || {
                        d.is_dir().then_some(()).ok_or_else(String::new)
                    })
                    .is_ok()
                },
            ),
            place: wanted.place.clone(),
        })
    }
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

/// What the new process takes over from an app that ends to restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// The value of [`PLACE_VAR`].
    pub place: Option<String>,
    /// The active panel's local folder.
    pub active_dir: Option<PathBuf>,
    /// `--cwd-file`: written by the new process, or now if it cannot start.
    pub cwd_file: Option<PathBuf>,
}

/// `None` unless `app` ended to restart.
pub fn wanted(app: &App, cwd_file: Option<&Path>) -> Option<Wanted> {
    app.restart_wanted().then(|| Wanted {
        place: place_var(&app.place_now()),
        active_dir: app.exit_cwd().map(Path::to_path_buf),
        cwd_file: cwd_file.map(Path::to_path_buf),
    })
}

fn failed(why: impl std::fmt::Display) -> String {
    crate::tr!("다시 시작하지 못함: {why}", "Could not restart: {why}")
}

/// The shell still follows when there is no new process to write the file.
fn write_cwd(wanted: &Wanted, start_dir: &Path) {
    if let Some(file) = &wanted.cwd_file {
        startup::write_cwd(&start_dir.join(file), wanted.active_dir.as_deref());
    }
}

/// The last thing `hdir` does, after the terminal was given back and the
/// signal handlers removed. `code`: what the quit steps gave. Returns the
/// exit code; on unix it does not return when the new program runs.
pub fn end_in_terminal(began: &Began, app: App, cwd_file: Option<&Path>, code: u8) -> u8 {
    let Some(wanted) = wanted(&app, cwd_file) else {
        return code;
    };
    // a signal that came during the end: no new program
    if term::termination_requested() {
        write_cwd(&wanted, &began.dir);
        return code;
    }
    if app.exit_said {
        // the new screen would hide what was said
        wait_for_enter();
    }
    // (destructors do not run past `exec`: its temporary files go now)
    drop(app);
    let why = match began.again(&wanted) {
        Some(again) => {
            // keys typed while hdir was ending are no answers to the new one
            term::discard_typed();
            match run_in_console(&again) {
                Ok(code) => return code,
                Err(e) => e.to_string(),
            }
        }
        None => crate::i18n::t("실행 파일을 찾을 수 없음", "the program was not found").into(),
    };
    say(&failed(why));
    write_cwd(&wanted, &began.dir);
    1
}

/// `eprintln!` panics when the terminal is gone.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "hdir: {line}");
}

fn wait_for_enter() {
    term::discard_typed();
    say(crate::i18n::t(
        "Enter를 누르면 다시 시작합니다",
        "Press Enter to restart",
    ));
    let _ = std::io::stdin().read_line(&mut String::new());
}

/// Become the new program. Returns only when that failed.
#[cfg(unix)]
fn run_in_console(again: &Again) -> std::io::Result<u8> {
    use std::os::unix::process::CommandExt;
    let _ = std::io::stdout().flush();
    Err(again.command().exec())
}

/// Windows has no `exec`: run it in this console and end with its code.
#[cfg(not(unix))]
fn run_in_console(again: &Again) -> std::io::Result<u8> {
    // Ctrl+C is the new program's, as for any program hdir runs
    let _theirs = term::ChildInterrupts::hold();
    let status = again.command().status()?;
    Ok(status.code().map_or(1, |c| u8::try_from(c).unwrap_or(1)))
}

/// The last thing `hdir-gui` does: start the new window and leave it. The
/// error to show when that failed.
pub fn end_in_window(began: &Began, wanted: Option<Wanted>) -> Option<String> {
    let wanted = wanted?;
    if term::termination_requested() {
        write_cwd(&wanted, &began.dir);
        return None;
    }
    let started = match began.again(&wanted) {
        Some(again) => start_window(&again).map_err(|e| e.to_string()),
        None => Err(crate::i18n::t("실행 파일을 찾을 수 없음", "the program was not found").into()),
    };
    let why = failed(started.err()?);
    say(&why);
    write_cwd(&wanted, &began.dir);
    Some(why)
}

fn start_window(again: &Again) -> std::io::Result<()> {
    let mut command = again.command();
    command.stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // a Ctrl+C for this one's group is not for it
        command.process_group(0);
    }
    command.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::{Place, Window};
    use std::collections::HashSet;

    fn root() -> PathBuf {
        std::env::temp_dir().join("hdir-428 없는 곳")
    }

    fn found(files: &[PathBuf]) -> impl Fn(&Path) -> bool + use<> {
        let set: HashSet<PathBuf> = files.iter().cloned().collect();
        move |p: &Path| set.contains(p)
    }

    fn pick(
        argv0: &OsStr,
        path: &[PathBuf],
        exe: Option<&Path>,
        files: &[PathBuf],
    ) -> Option<PathBuf> {
        let path = std::env::join_paths(path).unwrap();
        program(
            argv0,
            &root().join("start"),
            Some(&path),
            exe,
            "",
            &found(files),
        )
    }

    #[test]
    fn a_name_with_a_folder_is_that_file() {
        let full = root().join("it's bin").join("hdir");
        let other = root().join("path").join("hdir");
        let files = [full.clone(), other.clone(), root().join("start/build/hdir")];
        let path = [root().join("path")];
        assert_eq!(
            pick(full.as_os_str(), &path, None, &files),
            Some(full.clone())
        );
        // a relative one is read from the folder of the start
        assert_eq!(
            pick(OsStr::new("./build/hdir"), &path, None, &files),
            Some(root().join("start/build/hdir"))
        );
    }

    #[test]
    fn a_bare_name_is_looked_up_in_path() {
        let second = root().join("두 번째").join("hdir");
        let path = [root().join("first"), root().join("두 번째")];
        let exe = root().join("elsewhere/hdir");
        let files = [second.clone(), exe.clone()];
        assert_eq!(
            pick(OsStr::new("hdir"), &path, Some(&exe), &files),
            Some(second)
        );
        // an empty or relative entry is the folder of the start
        let here = root().join("start").join("hdir");
        assert_eq!(
            pick(
                OsStr::new("hdir"),
                &[PathBuf::new()],
                None,
                std::slice::from_ref(&here)
            ),
            Some(here)
        );
    }

    #[test]
    fn the_running_program_is_the_last_resort() {
        let exe = root().join("opt/hdir");
        let files = [exe.clone()];
        let got = pick(OsStr::new("hdir"), &[], Some(&exe), &files);
        assert_eq!(got, Some(exe.clone()));
        let got = pick(OsStr::new("./gone"), &[], Some(&exe), &files);
        assert_eq!(got, Some(exe));
        assert_eq!(pick(OsStr::new("hdir"), &[], None, &files), None);
        assert_eq!(pick(OsStr::new(""), &[], None, &files), None);
    }

    #[test]
    fn a_replaced_program_loses_the_deleted_mark() {
        let exe = root().join("usr/bin/hdir");
        let mut marked = exe.clone().into_os_string();
        marked.push(" (deleted)");
        assert_eq!(without_deleted(Path::new(&marked)), exe);
        assert_eq!(without_deleted(&exe), exe);
    }

    #[test]
    fn a_brew_version_is_started_through_opt() {
        let old = root().join("brew/Cellar/hdir/0.1.3/bin/hdir-gui");
        let now = root().join("brew/opt/hdir/bin/hdir-gui");
        // upgraded: the old file may still be there
        let files = [old.clone(), now.clone()];
        for argv0 in [old.as_os_str(), OsStr::new("hdir-gui")] {
            assert_eq!(pick(argv0, &[], Some(&old), &files), Some(now.clone()));
        }
        // or gone
        let got = pick(old.as_os_str(), &[], None, std::slice::from_ref(&now));
        assert_eq!(got, Some(now));
        // no opt folder: the file itself
        let got = pick(old.as_os_str(), &[], None, std::slice::from_ref(&old));
        assert_eq!(got, Some(old));
    }

    #[test]
    fn the_suffix_of_programs_is_added_where_it_is_missing() {
        let file = root().join("bin").join("hdir.exe");
        let path = std::env::join_paths([root().join("bin")]).unwrap();
        let get = |argv0: &OsStr| {
            program(
                argv0,
                &root(),
                Some(&path),
                None,
                ".exe",
                &found(std::slice::from_ref(&file)),
            )
        };
        assert_eq!(get(OsStr::new("hdir")), Some(file.clone()));
        assert_eq!(get(OsStr::new("hdir.exe")), Some(file.clone()));
        assert_eq!(get(root().join("bin/hdir").as_os_str()), Some(file.clone()));
    }

    #[test]
    fn only_the_cwd_file_is_passed_on_made_absolute() {
        let start = root().join("start");
        assert!(args(None, &start).is_empty());
        let name = "이동 it's \"q\".txt";
        assert_eq!(
            args(Some(Path::new(name)), &start),
            [OsString::from("--cwd-file"), start.join(name).into()]
        );
        let abs = root().join(name);
        assert_eq!(
            args(Some(&abs), &start),
            [OsString::from("--cwd-file"), abs.into()]
        );
    }

    #[test]
    fn the_new_process_starts_at_home_or_without_a_place_in_the_active_folder() {
        let (active, home) = (root().join("a b"), root().join("집"));
        let both = found(&[active.clone(), home.clone()]);
        assert_eq!(folder(Some(&active), true, Some(&home), &both), home);
        assert_eq!(folder(Some(&active), false, Some(&home), &both), active);
        let only_home = found(std::slice::from_ref(&home));
        assert_eq!(folder(Some(&active), false, Some(&home), &only_home), home);
        assert_eq!(folder(None, false, Some(&home), &only_home), home);
        assert_eq!(folder(None, true, None, &only_home), PathBuf::from("/"));
    }

    #[test]
    fn when_there_is_nothing_to_start_the_shell_still_follows() {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        app.quit_for_restart();
        let here = app.exit_cwd().unwrap().to_path_buf();
        // no such file, no PATH and no running program known: nothing is run
        let began = Began {
            argv0: t.path().join("no hdir").into(),
            dir: t.path().to_path_buf(),
            ..Began::default()
        };
        let code = end_in_terminal(&began, app, Some(Path::new("cwd file")), 0);
        assert_eq!(code, 1);
        let written = std::fs::read_to_string(t.path().join("cwd file")).unwrap();
        assert!(crate::platform::same_dir(Path::new(&written), &here));
    }

    #[test]
    fn a_restarted_hdir_has_no_start_screen() {
        let t = tempfile::tempdir().unwrap();
        for place in [None, Some(saved())] {
            let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
            app.want_splash();
            let restarted = place.is_some();
            let mut began = Began {
                place,
                ..Began::default()
            };
            began.hand_to(&mut app);
            app.configure(Some(t.path().join("no config")), Some("truecolor"));
            assert_eq!(app.splash_active(), !restarted);
        }
    }

    fn saved() -> Saved {
        Saved {
            active: 1,
            panels: [
                Some(Place {
                    dir: root().join("한글 it's \"q\"\nline"),
                    name: Some("a b.txt".into()),
                }),
                Some(Place {
                    dir: root(),
                    name: None,
                }),
            ],
            window: Some(Window::sized(18, 120, 40)),
        }
    }

    #[test]
    fn the_place_goes_through_the_variable() {
        let text = place_var(&saved()).unwrap();
        assert_eq!(handed_place(Some(text.into())), Some(saved()));
    }

    #[test]
    fn a_place_that_cannot_be_handed_over_is_left_out() {
        let none = Saved {
            active: 0,
            panels: [None, None],
            window: None,
        };
        assert_eq!(place_var(&none), None);
        let mut long = saved();
        long.panels[0].as_mut().unwrap().name = Some("x".repeat(PLACE_MAX).into());
        assert_eq!(place_var(&long), None);
    }

    #[test]
    fn a_damaged_or_too_long_variable_is_ignored() {
        assert_eq!(handed_place(None), None);
        assert_eq!(handed_place(Some("not toml [".into())), None);
        let mut text = place_var(&saved()).unwrap();
        text.push_str(&format!("#{}", "x".repeat(PLACE_MAX)));
        assert_eq!(handed_place(Some(text.into())), None);
    }

    #[test]
    fn the_command_carries_the_folder_the_arguments_and_the_place() {
        let again = Again {
            program: root().join("hdir"),
            args: vec!["--cwd-file".into(), "a b".into()],
            dir: root().join("한글"),
            place: Some("text".into()),
        };
        let command = again.command();
        assert_eq!(command.get_program(), again.program.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--cwd-file", "a b"]
        );
        assert_eq!(command.get_current_dir(), Some(again.dir.as_path()));
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(envs, [(OsStr::new(PLACE_VAR), Some(OsStr::new("text")))]);
        let bare = Again {
            place: None,
            ..again
        };
        assert_eq!(bare.command().get_envs().count(), 0);
    }
}
