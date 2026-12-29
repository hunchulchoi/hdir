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
use crate::update::Version;
use crate::{startup, term};

/// Hands the place of the panels to the new process.
pub const PLACE_VAR: &str = "HDIR_RESTART_PLACE";
/// Tells the new process which version was updated (HDIR-508).
pub const FROM_VAR: &str = "HDIR_UPDATED_FROM";

/// `sshd` on Windows tells a program without a terminal what its handles are
/// (asynchronous pipes) in this variable, and everything below that program
/// inherits it. An `ssh.exe` that hdir starts would take hdir's pipes for such
/// ones and never answer.
pub const FD_STATE: &str = "c28fc6f98a2c44abbbd89d6a3037d0d9_POSIX_FD_STATE";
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

/// The version in the value of [`FROM_VAR`]; it chooses only what is said.
pub fn handed_version(var: Option<OsString>) -> Option<Version> {
    Version::parse(var?.to_str()?)
}

/// What to start: the `called` program where that is the new version, else the
/// new one (`PATH`, or a link of the user, may still lead to the old).
fn newest(
    called: Option<PathBuf>,
    new: Option<&Path>,
    is_exec: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let Some(new) = new.filter(|new| is_exec(new)) else {
        return called;
    };
    let real = |p: &Path| crate::platform::canonicalize(p).unwrap_or_else(|_| p.into());
    let there = real(new);
    let is_new = |called: &Path| {
        let called = real(called);
        // (`hdir.app` of the formula has a program of its own)
        called == there || brew_version(&there).is_some_and(|v| called.starts_with(v))
    };
    called.filter(|c| is_new(c)).or_else(|| Some(new.into()))
}

/// The folder of one version of a formula, `Cellar/<formula>/<version>`, that
/// holds `path`; the `Cellar` may have another name (see
/// [`crate::update::installed_by_path`]).
fn brew_version(path: &Path) -> Option<&Path> {
    path.ancestors().skip(1).find(|dir| {
        let cellar = dir.ancestors().nth(2).and_then(Path::file_name);
        cellar.is_some_and(|n| n == "Cellar") || dir.join("INSTALL_RECEIPT.json").is_file()
    })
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
    pub from: Option<Version>,
}

impl Again {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).current_dir(&self.dir);
        if let Some(place) = &self.place {
            command.env(PLACE_VAR, place);
        }
        if let Some(from) = self.from {
            command.env(FROM_VAR, from.to_string());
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
    from: Option<Version>,
}

/// The first thing `main` does: note how hdir was started, and take the
/// handed things out of the environment, so that no program hdir starts gets
/// them. To be called before any thread.
pub fn begin() -> Began {
    began(&mut |name| {
        let var = std::env::var_os(name);
        if var.is_some() {
            // SAFETY: no other thread is running yet (see above); on Windows,
            // where `hand_over` may have left one, this is safe with threads.
            unsafe { std::env::remove_var(name) };
        }
        var
    })
}

/// `take` gives a variable and removes it.
fn began(take: &mut dyn FnMut(&str) -> Option<OsString>) -> Began {
    let _ = take(FD_STATE);
    Began {
        argv0: std::env::args_os().next().unwrap_or_default(),
        dir: std::env::current_dir().unwrap_or_default(),
        path: std::env::var_os("PATH"),
        exe: std::env::current_exe().ok(),
        place: handed_place(take(PLACE_VAR)),
        from: handed_version(take(FROM_VAR)),
    }
}

impl Began {
    /// Give the app the place of the process before. To be done before it is
    /// configured. The start screen was seen then.
    pub fn hand_to(&mut self, app: &mut App) {
        if let Some(from) = self.from.take() {
            app.came_from(from);
        }
        app.restore.handed = self.place.take();
        if app.restore.handed.is_some() {
            app.skip_splash();
        }
    }

    /// Choose what to start, from the disk as it is now.
    fn again(&self, wanted: &Wanted) -> Option<Again> {
        let called = program(
            &self.argv0,
            &self.dir,
            self.path.as_deref(),
            self.exe.as_deref(),
            std::env::consts::EXE_SUFFIX,
            &executable,
        );
        Some(Again {
            program: newest(called, wanted.program.as_deref(), &executable)?,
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
            from: wanted.from,
        })
    }
}

/// Is there a program at `path`? Asks the disk.
pub(crate) fn executable(path: &Path) -> bool {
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
    /// The new version, where one was installed, and the one it follows.
    pub program: Option<PathBuf>,
    pub from: Option<Version>,
}

/// `None` unless `app` ended to restart.
pub fn wanted(app: &App, cwd_file: Option<&Path>) -> Option<Wanted> {
    app.restart_wanted().then(|| {
        let (program, from) = app.new_program().unzip();
        Wanted {
            place: place_var(&app.place_now()),
            active_dir: app.exit_cwd().map(Path::to_path_buf),
            cwd_file: cwd_file.map(Path::to_path_buf),
            program,
            from,
        }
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // on the console of the shell, which has its prompt back, a Ctrl+C
        // there or its closing would end the window: a console of its own,
        // that nobody sees (HDIR-510)
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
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
    fn what_was_for_hdir_alone_is_not_handed_on() {
        let mut taken = Vec::new();
        let began = began(&mut |name| {
            taken.push(name.to_string());
            (name == FROM_VAR).then(|| "0.1.50".into())
        });
        taken.sort();
        let mut want = [PLACE_VAR, FROM_VAR, FD_STATE];
        want.sort();
        assert_eq!(taken, want);
        assert_eq!(began.from, Some(Version(0, 1, 50)));
    }

    #[test]
    fn a_new_version_in_another_folder_is_started_or_else_this_one() {
        let t = tempfile::tempdir().unwrap();
        let program = |name: &str| {
            let path = t.path().join(name);
            std::fs::write(&path, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        };
        let (old, new) = (program("old hdir.exe"), program("새 hdir.exe"));
        let began = Began {
            exe: Some(old.clone()),
            ..Began::default()
        };
        let wanted = Wanted {
            place: None,
            active_dir: None,
            cwd_file: None,
            program: Some(new.clone()),
            from: None,
        };
        assert_eq!(began.again(&wanted).unwrap().program, new);
        // gone since the app looked: there must be an hdir after this one
        std::fs::remove_file(&new).unwrap();
        assert_eq!(began.again(&wanted).unwrap().program, old);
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
    fn a_version_from_outside_is_a_version_or_nothing() {
        assert_eq!(handed_version(None), None);
        let get = |s: &str| handed_version(Some(s.into()));
        assert_eq!(get("0.1.50"), Some(Version(0, 1, 50)));
        for bad in ["", "v0.1.50", "0.1.50\n", "\u{1b}[31m", "0.1"] {
            assert_eq!(get(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_new_version_is_started_wherever_it_is() {
        let (old, new) = (root().join("old/hdir"), root().join("new/hdir"));
        let both = found(&[old.clone(), new.clone()]);
        let get = |called: Option<&PathBuf>, new: Option<&PathBuf>, is: &dyn Fn(&Path) -> bool| {
            newest(called.cloned(), new.map(PathBuf::as_path), is)
        };
        assert_eq!(get(Some(&old), Some(&new), &both), Some(new.clone()));
        assert_eq!(get(None, Some(&new), &both), Some(new.clone()));
        assert_eq!(get(Some(&old), None, &both), Some(old.clone()));
        // gone meanwhile
        let one = found(std::slice::from_ref(&old));
        assert_eq!(get(Some(&old), Some(&new), &one), Some(old));
    }

    /// The path hdir was called by is kept.
    #[cfg(unix)]
    #[test]
    fn another_name_of_the_new_version_stays_the_one_used() {
        let t = tempfile::tempdir().unwrap();
        let (file, link) = (t.path().join("hdir 0.1.3"), t.path().join("my hdir"));
        std::fs::write(&file, "").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let got = newest(Some(link.clone()), Some(&file), &|_| true);
        assert_eq!(got, Some(link));
    }

    /// The formula has the window twice: `bin/hdir-gui`, and a copy in the app
    /// that was opened.
    #[test]
    fn the_app_of_the_new_version_is_opened_again_and_not_its_bare_program() {
        let t = tempfile::tempdir().unwrap();
        let root = crate::platform::canonicalize(t.path()).unwrap();
        for cellar in ["Cellar", "다른 이름"] {
            let version = |v: &str| root.join(cellar).join("hdir-gui").join(v);
            let file = |path: PathBuf| {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "").unwrap();
                path
            };
            let app = |v: &str| file(version(v).join("hdir.app/Contents/MacOS/hdir-gui"));
            for v in ["0.1.1", "0.1.3"] {
                file(version(v).join("INSTALL_RECEIPT.json"));
            }
            let new = file(version("0.1.3").join("bin/hdir-gui"));
            let get = |called: PathBuf| newest(Some(called), Some(&new), &|_| true);
            assert_eq!(get(app("0.1.3")), Some(app("0.1.3")), "{cellar}");
            assert_eq!(get(app("0.1.1")), Some(new.clone()), "{cellar}");
        }
    }

    /// From the variable to the app, and from the app to the next process.
    #[test]
    fn the_version_and_the_new_program_go_through() {
        let t = tempfile::tempdir().unwrap();
        let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
        let mut began = Began {
            from: handed_version(Some("0.0.1".into())),
            ..Began::default()
        };
        began.hand_to(&mut app);
        app.tick();
        assert!(app.status.unwrap().contains(crate::VERSION));

        let new = std::env::current_exe().unwrap();
        let wanted = Wanted {
            place: None,
            active_dir: None,
            cwd_file: None,
            program: Some(new.clone()),
            from: Some(Version(0, 1, 1)),
        };
        let again = began.again(&wanted).unwrap();
        assert_eq!((again.program, again.from), (new, wanted.from));
    }

    #[test]
    fn the_command_carries_the_folder_the_arguments_and_the_place() {
        let again = Again {
            program: root().join("hdir"),
            args: vec!["--cwd-file".into(), "a b".into()],
            dir: root().join("한글"),
            place: Some("text".into()),
            from: Some(Version(0, 1, 50)),
        };
        let command = again.command();
        assert_eq!(command.get_program(), again.program.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--cwd-file", "a b"]
        );
        assert_eq!(command.get_current_dir(), Some(again.dir.as_path()));
        let mut envs: Vec<_> = command.get_envs().collect();
        envs.sort();
        let want = [(PLACE_VAR, "text"), (FROM_VAR, "0.1.50")];
        assert_eq!(
            envs,
            want.map(|(k, v)| (OsStr::new(k), Some(OsStr::new(v))))
        );
        let bare = Again {
            place: None,
            from: None,
            ..again
        };
        assert_eq!(bare.command().get_envs().count(), 0);
    }
    /// HDIR-510, with real processes: a shell with a console starts a window
    /// as `hdir-gui` does when it restarts, then Ctrl+C is pressed there. The
    /// roles are this same test, told by [`ROLE`], in a console that is not
    /// that of whoever runs the tests.
    #[cfg(windows)]
    mod console {
        use super::*;
        use std::os::windows::process::CommandExt;
        use std::time::Instant;
        use windows_sys::Win32::System::Console::{
            CTRL_C_EVENT, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
        };
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        const ROLE: &str = "HDIR_TEST_RESTART_ROLE";
        /// The folder of the marks. (Nobody works in it, so that it can go.)
        const MARKS: &str = "HDIR_TEST_RESTART_MARKS";
        const NAME: &str =
            "restart::tests::console::a_ctrl_c_in_the_shell_does_not_end_the_new_window";
        const ENDED_BY_CTRL_C: i32 = 0xC000_013A_u32.cast_signed();

        #[test]
        fn a_ctrl_c_in_the_shell_does_not_end_the_new_window() {
            match std::env::var(ROLE).as_deref() {
                Ok("shell") => return shell(),
                Ok(name @ ("plain" | "box")) => return on_a_console(name),
                Ok(name) => return window(name),
                Err(_) => {}
            }
            let t = tempfile::tempdir().unwrap();
            let said = t.path().join("said");
            let out = std::fs::File::create(&said).unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(ROLE, "shell")
                .env(MARKS, t.path())
                .stdin(Stdio::null())
                .stdout(out.try_clone().unwrap())
                .stderr(out)
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .unwrap();
            let said = std::fs::read(&said).unwrap();
            assert!(status.success(), "{}", String::from_utf8_lossy(&said));
            for name in ["new.lived", "plain.ran", "box.ran"] {
                assert!(t.path().join(name).exists(), "{name}");
            }
        }

        fn wait(what: &str, mut ok: impl FnMut() -> bool) {
            let start = Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(60), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn mark(name: &str) -> PathBuf {
            PathBuf::from(std::env::var_os(MARKS).unwrap()).join(name)
        }

        /// Lets the others end, also when the shell fails.
        struct End;

        impl Drop for End {
            fn drop(&mut self) {
                let _ = std::fs::write(mark("end"), "");
            }
        }

        /// Whoever started the tests may ignore Ctrl+C, which is inherited.
        fn take_ctrl_c() {
            // SAFETY: no handler is named, only the mark is taken off
            unsafe { SetConsoleCtrlHandler(None, 0) };
        }

        fn window(name: &str) {
            take_ctrl_c();
            std::fs::write(mark(&format!("{name}.up")), "").unwrap();
            wait("the end", || mark("end").exists());
            std::fs::write(mark(&format!("{name}.lived")), "").unwrap();
            starts_programs();
        }

        /// What the new window starts has a console as before: a program as
        /// git and ssh are started, and one in a box as the editor is.
        fn starts_programs() {
            let exe = std::env::current_exe().unwrap();
            let args = ["--exact", NAME];
            let mut plain = Command::new(&exe);
            plain.args(args).env(ROLE, "plain").stdin(Stdio::null());
            assert!(plain.output().unwrap().status.success());
            let argv = [exe.into_os_string(), args[0].into(), args[1].into()];
            let role = [(ROLE.into(), "box".into())];
            let here = std::env::current_dir().unwrap();
            let boxed = crate::shellpane::pty::spawn(&argv, &here, &role, &[], 24, 80, 0);
            let mut boxed = boxed.unwrap();
            wait("the program in the box", || {
                crate::shellpane::pty::Pty::ended(&mut boxed).is_some()
            });
        }

        /// Keys can be read from a console, and it can be written to.
        fn on_a_console(name: &str) {
            for device in ["CONIN$", "CONOUT$"] {
                let mut open = std::fs::File::options();
                open.read(true).write(true).open(device).unwrap();
            }
            std::fs::write(mark(&format!("{name}.ran")), "").unwrap();
        }

        fn shell() {
            take_ctrl_c();
            let _not_me = term::ChildInterrupts::hold();
            let end = End;
            let again = Again {
                program: std::env::current_exe().unwrap(),
                args: ["--exact", NAME].map(OsString::from).into(),
                dir: std::env::current_dir().unwrap(),
                place: None,
                from: None,
            };
            // SAFETY: on Windows this is safe with threads
            let role = |name: &str| unsafe { std::env::set_var(ROLE, name) };
            // one on this console: it shows that the key does come
            role("old");
            let mut old = again.command().stdin(Stdio::null()).spawn().unwrap();
            role("new");
            start_window(&again).unwrap();
            for name in ["old.up", "new.up"] {
                wait(name, || mark(name).exists());
            }
            let press = || {
                term::forget_interrupt();
                // SAFETY: 0 stands for everybody on this console
                assert_ne!(unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) }, 0);
                wait("the key", term::interrupted);
            };
            press();
            let mut code = None;
            wait("the end of the one on this console", || {
                code = old.try_wait().unwrap();
                code.is_some()
            });
            assert_eq!(code.unwrap().code(), Some(ENDED_BY_CTRL_C));
            press();
            drop(end);
            wait("the new window ended too", || mark("new.lived").exists());
            for name in ["plain.ran", "box.ran"] {
                wait(name, || mark(name).exists());
            }
        }
    }
}
