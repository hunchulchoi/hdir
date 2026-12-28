//! Running the commands of [`crate::packages`] (HDIR-340): the [`Runner`]
//! that reaches the package manager and the reading of the list. Everything
//! here blocks: a worker thread only.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::docker::{OUTPUT_CAP, clip};
use crate::docker_run::run_capped;
use crate::i18n::t;
use crate::monitor_remote::run_streamed_tail;
use crate::packages::{
    Kind, Listing, MAX_LINES, Manager, NpmSetup, PROGRAMS, Package, PackagesError, apt_index_args,
    apt_installed_args, apt_manual_args, apt_unfinished, apt_upgradable_args, brew_fetched_args,
    brew_installed_args, brew_outdated_args, brew_repository_args, classify, dnf_check_args,
    dnf_holds_args, dnf_installed_args, dnf_userinstalled_args, field, managers,
    mark_apt_upgradable, mark_brew_outdated, mark_dnf_updates, mark_requested, parse_age_days,
    parse_apt_index, parse_apt_installed, parse_brew_installed, parse_dnf_holds,
    parse_rpm_installed, sort, words,
};
use crate::packages_audit::{
    Audit, apt_security, brew_vulns_args, dnf_advisories, dnf_advisory_args, dnf_mended_args,
    names_an_advisory, parse_brew_vulns,
};
use crate::packages_change::{
    AlsoRemoved, Change, Refused, also_removed, parse_preview, preview_commands,
};
use crate::packages_npm::{self, Registries};
use crate::packages_py;
use crate::packages_search::{
    Found, Results, brew_list_args, mark_installed, npm_found, order, parse_found,
    parse_winget_found, py_found, search_args, text_notes,
};
use crate::packages_winget::{self, NOTHING_FOUND};
use crate::remote::SshTarget;
use crate::services::MISSING_CODE;
use crate::session::{CmdOutput, RemoteSession, run_off_console};

/// How long a reading command may take (brew is slow on a cold disk).
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// `dnf check-update` may download every repository's index first.
pub const DNF_CHECK_TIMEOUT: Duration = Duration::from_secs(180);

/// winget may bring its source up to date first.
pub const WINGET_TIMEOUT: Duration = Duration::from_secs(180);

/// How a package manager is reached. Every command is a full argv.
pub trait Runner: Send + Sync {
    /// Run `argv` to completion without a terminal. A program that is not
    /// there is the exit code [`MISSING_CODE`].
    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput;
    /// The package managers that are there, in the order to offer them.
    fn managers(&self, _cancel: &AtomicBool) -> Result<Vec<Manager>, PackagesError> {
        Ok(Vec::new())
    }
    /// Locate an executable in the runner's safe search folders (absolute
    /// `PATH`, Homebrew prefixes, and WindowsApps / WinGet Links on Windows).
    fn find_program(&self, _program: &str) -> Option<PathBuf> {
        None
    }
    /// Locate a user-configured program by bare name or absolute path (on
    /// Windows, follows `PATHEXT`; on Unix, checks execute bits).
    fn find_program_path(&self, program: &Path) -> Option<PathBuf> {
        if program.is_absolute() {
            return None;
        }
        program.to_str().and_then(|s| self.find_program(s))
    }
    /// The connection this goes over is gone.
    fn lost(&self) -> bool {
        false
    }
    /// The server this is about (`None`: this computer).
    fn host(&self) -> Option<String> {
        None
    }
    /// What the terminal runs for `command`; `None`: nothing can be.
    fn on_terminal(&self, _command: &[String]) -> Option<Vec<OsString>> {
        None
    }
}

/// Reaches nothing: what tests get, so that none of them can start the real
/// package manager.
pub struct Unavailable;

fn missing(program: &str) -> CmdOutput {
    CmdOutput {
        code: Some(MISSING_CODE),
        stdout: Vec::new(),
        stderr: format!("hdir: {program} not found").into_bytes(),
    }
}

impl Runner for Unavailable {
    fn run(&self, argv: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
        missing(argv.first().map_or("", String::as_str))
    }
}

/// This computer's package manager.
pub struct LocalRunner {
    /// Folders looked in, in this order.
    dirs: Vec<PathBuf>,
}

impl LocalRunner {
    /// `command` as the terminal step runs it: the program with its full
    /// path, found as for reading (hdir started from the Dock has a short
    /// `PATH`).
    pub fn terminal_argv(&self, command: &[String]) -> Vec<OsString> {
        let mut argv: Vec<OsString> = command.iter().map(OsString::from).collect();
        if let (Some(first), Some(name)) = (argv.first_mut(), command.first())
            && let Some(program) = self.find(name)
        {
            let path = (name == "npm").then(|| path_with(&program)).flatten();
            *first = program.into_os_string();
            if let Some(path) = path {
                let mut set = OsString::from("PATH=");
                set.push(path);
                argv.splice(0..0, ["/usr/bin/env".into(), set]);
            }
        }
        argv
    }

    /// The folders of `PATH`, then where Homebrew is by default (an hdir
    /// started from the Dock has a short `PATH`), winget / WinGet Links, and
    /// `~/.local/bin`, where pipx and uv install themselves.
    pub fn system() -> Self {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let brew = crate::update::BREW_PREFIXES.map(|p| Path::new(p).join("bin"));
        let local_app = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows));
        let apps = local_app
            .as_ref()
            .map(|d| Path::new(d).join("Microsoft").join("WindowsApps"));
        let winget_links = local_app
            .as_ref()
            .map(|d| Path::new(d).join("Microsoft").join("WinGet").join("Links"));
        let own = dirs::home_dir().map(|d| d.join(".local").join("bin"));
        let dirs = std::env::split_paths(&path)
            .chain(brew)
            .chain(apps)
            .chain(winget_links)
            .chain(own);
        Self::with_dirs(dirs.collect())
    }

    pub fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        LocalRunner { dirs }
    }

    /// A relative folder is not looked in: it would be the one hdir was
    /// started in, whose files must not choose what runs.
    fn find(&self, program: &str) -> Option<PathBuf> {
        let there = self.dirs.iter().filter(|d| d.is_absolute());
        let mut files = vec![format!("{program}{}", std::env::consts::EXE_SUFFIX)];
        // a batch file on Windows (Rust starts it, and refuses words that
        // `cmd` would read as something else)
        files.extend((cfg!(windows) && program == "npm").then(|| "npm.cmd".to_string()));
        there
            .flat_map(|d| files.iter().map(|f| d.join(f)))
            .find(|p| runs(p))
    }

    fn find_user_path(&self, program: &Path) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            let exts = pathext_list();
            let has_pathext = |p: &Path| {
                p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    exts.iter()
                        .any(|x| x.eq_ignore_ascii_case(&format!(".{e}")))
                })
            };
            let resolve = |base: &Path| -> Option<PathBuf> {
                if has_pathext(base) {
                    return base.is_file().then(|| base.to_path_buf());
                }
                exts.iter().find_map(|ext| {
                    let mut s = base.as_os_str().to_os_string();
                    s.push(ext);
                    let cand = PathBuf::from(s);
                    cand.is_file().then_some(cand)
                })
            };
            if program.is_absolute() {
                return resolve(program);
            }
            self.dirs
                .iter()
                .filter(|d| d.is_absolute())
                .find_map(|d| resolve(&d.join(program)))
        }
        #[cfg(not(windows))]
        {
            if program.is_absolute() {
                return runs(program).then(|| program.to_path_buf());
            }
            self.dirs
                .iter()
                .filter(|d| d.is_absolute())
                .map(|d| d.join(program))
                .find(|p| runs(p))
        }
    }
}

#[cfg(windows)]
fn pathext_list() -> Vec<String> {
    let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let list: Vec<String> = raw
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.starts_with('.') {
                s.to_ascii_lowercase()
            } else {
                format!(".{}", s.to_ascii_lowercase())
            }
        })
        .collect();
    if list.is_empty() {
        vec![".com".into(), ".exe".into(), ".bat".into(), ".cmd".into()]
    } else {
        list
    }
}

/// `PATH` with the folder of `npm` after the rest, where it has not got it:
/// npm is a script that looks for `node` there, which is beside it. Not on
/// Windows: its batch file looks beside itself.
fn path_with(npm: &Path) -> Option<OsString> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let dir = npm.parent().filter(|_| cfg!(unix))?.to_path_buf();
    if dirs.contains(&dir) {
        return None;
    }
    dirs.push(dir);
    std::env::join_paths(dirs).ok()
}

#[cfg(unix)]
fn runs(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runs(p: &Path) -> bool {
    p.is_file()
}

/// Runs its arguments for reading: from `/` (brew refuses to run in a folder
/// that is gone, as hdir's own may be), in plain text, brew updating nothing
/// and telling nobody that hdir has run it
/// (dnf does download metadata that has expired).
const READ_SCRIPT: &str = "cd /; PATH=$PATH:${1%/*}; export PATH; unset HOMEBREW_COLOR; LC_ALL=C; \
HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_COLOR=1 HOMEBREW_NO_ANALYTICS=1; \
export LC_ALL HOMEBREW_NO_AUTO_UPDATE HOMEBREW_NO_COLOR HOMEBREW_NO_ANALYTICS; exec \"$@\"";

impl Runner for LocalRunner {
    fn on_terminal(&self, command: &[String]) -> Option<Vec<OsString>> {
        Some(self.terminal_argv(command))
    }

    fn find_program(&self, program: &str) -> Option<PathBuf> {
        self.find(program)
    }

    fn find_program_path(&self, program: &Path) -> Option<PathBuf> {
        self.find_user_path(program)
    }

    fn managers(&self, _cancel: &AtomicBool) -> Result<Vec<Manager>, PackagesError> {
        if cfg!(windows) {
            let all = [
                ("winget", Manager::Winget),
                ("npm", Manager::Npm),
                ("pipx", Manager::Pipx),
                ("uv", Manager::Uv),
            ];
            let there = all.into_iter().filter(|(p, _)| self.find(p).is_some());
            return Ok(there.map(|(_, m)| m).collect());
        }
        Ok(managers(
            |p| self.find(p).is_some(),
            cfg!(target_os = "macos"),
        ))
    }

    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        let Some((name, args)) = argv.split_first() else {
            return missing("");
        };
        let Some(program) = self.find(name) else {
            return missing(name);
        };
        let full: Vec<OsString> = ["/bin/sh", "-c", READ_SCRIPT, "sh"]
            .iter()
            .filter(|_| cfg!(unix)) // no shell and no brew on Windows
            .map(OsString::from)
            .chain([program.into_os_string()])
            .chain(args.iter().map(OsString::from))
            .collect();
        if cfg!(windows) {
            return run_off_console(&full, limit, cancel);
        }
        run_capped(&full, limit, cancel, OUTPUT_CAP)
    }
}

/// What a server's script says on stderr when it has run to its end: an exit
/// status 255 without it is ssh's own.
const END: &[u8] = b"\nhdir-end\n";

/// A server's package managers over its ssh session. Cancelling kills the
/// program that was started there, not what that one started: enough for
/// reading, not for a change (those run on the terminal).
pub struct RemoteRunner {
    session: Arc<RemoteSession>,
    /// Where Homebrew's programs are looked for when `PATH` has none.
    brew_dirs: Vec<String>,
}

fn quoted(word: &str) -> String {
    String::from_utf8_lossy(&crate::remote::sh_quote(word.as_bytes())).into_owned()
}

/// `PATH` with its relative folders left out (they would be the current
/// one's), and Homebrew's and `~/.local/bin` (pipx, uv) after the person's
/// own.
fn path_setup(brew_dirs: &[String]) -> String {
    let dirs = quoted(&brew_dirs.join(":"));
    format!(
        "IFS=:; set -f; P=; for d in $PATH; do \
case $d in /*) P=$P${{P:+:}}$d;; esac; done; unset IFS; set +f; \
PATH=${{P:+$P:}}{dirs}; case $HOME in /*) PATH=$PATH:$HOME/.local/bin;; esac; export PATH; "
    )
}

/// As [`READ_SCRIPT`], on the server.
const REMOTE_HEAD: &str = "cd /; unset HOMEBREW_COLOR; LC_ALL=C; \
HOMEBREW_NO_AUTO_UPDATE=1; HOMEBREW_NO_COLOR=1; HOMEBREW_NO_ANALYTICS=1; \
export LC_ALL HOMEBREW_NO_AUTO_UPDATE HOMEBREW_NO_COLOR HOMEBREW_NO_ANALYTICS; ";

impl RemoteRunner {
    pub fn new(session: Arc<RemoteSession>) -> Self {
        let brew_dirs = crate::update::BREW_PREFIXES.map(|p| format!("{p}/bin"));
        RemoteRunner {
            session,
            brew_dirs: brew_dirs.into(),
        }
    }

    /// The head of every script.
    fn head(&self) -> String {
        format!("{REMOTE_HEAD}{}", path_setup(&self.brew_dirs))
    }

    /// Run `script`, which is stopped on the server when this is stopped
    /// here (its stdin closes). No exit code: it did not run to its end,
    /// and stderr says why.
    fn exec(&self, script: &[u8], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        let began = Instant::now();
        let ended = |why: String| CmdOutput {
            code: None,
            stdout: Vec::new(),
            stderr: why.into_bytes(),
        };
        // its own words for a dead session name a key that is not there here
        if !self.session.is_alive() {
            return ended(
                t(
                    "SSH 연결이 끊김: 창을 닫고 패널에서 Enter로 다시 연결한 뒤 다시 여세요",
                    "The SSH connection is lost: close this, press Enter on the panel \
to reconnect, then open it again",
                )
                .into(),
            );
        }
        let mut whole = b"(".to_vec();
        whole.extend_from_slice(script);
        whole.extend_from_slice(b"\n); r=$?; printf '\\nhdir-end\\n' >&2; exit $r");
        let ran = run_streamed_tail(&self.session, &whole, cancel, limit, OUTPUT_CAP, END.len());
        match ran {
            // it ran to its end: the status is the program's, whatever it is
            Ok(mut out) if out.stderr.ends_with(END) => {
                out.stderr.truncate(out.stderr.len() - END.len());
                out
            }
            // 255 is ssh's own
            Ok(out) if matches!(out.code, None | Some(255)) => {
                let said = String::from_utf8_lossy(&out.stderr);
                let why = said.lines().map(str::trim).find(|l| !l.is_empty());
                let why = why.unwrap_or("ssh");
                ended(crate::tr!(
                    "SSH 연결이 끊김: {why}",
                    "The SSH connection was lost: {why}"
                ))
            }
            Ok(out) => out,
            // `run_streamed_tail` words its time limit for actions
            Err(_) if !cancel.load(Ordering::SeqCst) && began.elapsed() >= limit => {
                ended(crate::session::timeout_msg().into())
            }
            Err(why) => ended(why),
        }
    }
}

impl Runner for RemoteRunner {
    fn run(&self, argv: &[String], limit: Duration, cancel: &AtomicBool) -> CmdOutput {
        let program = argv.first().map_or("", String::as_str);
        let cmd: Vec<String> = argv.iter().map(|a| quoted(a)).collect();
        let run = crate::remote::until_stdin_closes(cmd.join(" ").as_bytes());
        let script = format!(
            "{}command -v {} >/dev/null 2>&1 || {{ echo {} >&2; exit {MISSING_CODE}; }}; {}",
            self.head(),
            quoted(program),
            quoted(&format!("hdir: {program} not found")),
            String::from_utf8_lossy(&run),
        );
        self.exec(script.as_bytes(), limit, cancel)
    }

    fn managers(&self, cancel: &AtomicBool) -> Result<Vec<Manager>, PackagesError> {
        let script = format!(
            "{}for p in {}; do command -v \"$p\" >/dev/null 2>&1 && echo \"$p\"; done; uname -s",
            self.head(),
            PROGRAMS.join(" "),
        );
        let out = self.exec(script.as_bytes(), READ_TIMEOUT, cancel);
        if out.code != Some(0) {
            return Err(classify(out.code, &String::from_utf8_lossy(&out.stderr)));
        }
        let said = String::from_utf8_lossy(&out.stdout);
        let have = |p: &str| said.lines().any(|l| l == p);
        Ok(managers(have, have("Darwin")))
    }

    fn lost(&self) -> bool {
        !self.session.is_alive()
    }

    fn on_terminal(&self, command: &[String]) -> Option<Vec<OsString>> {
        Some(server_argv(&self.session.target, command))
    }

    fn host(&self) -> Option<String> {
        Some(self.session.name.clone())
    }
}

/// Whether the commands run as root; `None` when that is not known.
pub fn root_of(r: &dyn Runner, cancel: &AtomicBool) -> Option<bool> {
    let argv = words(&["id", "-u"]);
    let out = answer(r, &argv, READ_TIMEOUT, &[0], cancel).ok()?;
    let said = String::from_utf8_lossy(&out);
    said.trim().parse::<u32>().ok().map(|uid| uid == 0)
}

/// Ends with 0 when its argument, or the nearest folder above it that is
/// there, can be written, and with 1 when not.
const WRITES: &str = "d=$1; while [ ! -e \"$d\" ]; do d=$(dirname -- \"$d\"); done; [ -w \"$d\" ]";

/// Whether the commands of `manager` go without `sudo`; `None`: not known.
/// npm's need it only where its folder is not the person's.
pub fn root_for(r: &dyn Runner, manager: Manager, cancel: &AtomicBool) -> Option<bool> {
    if manager != Manager::Npm {
        return root_of(r, cancel);
    }
    if cfg!(windows) && r.host().is_none() {
        return Some(true);
    }
    let root = npm_root(&r.run(&packages_npm::root_args(), READ_TIMEOUT, cancel));
    if !root.starts_with('/') {
        return Some(true);
    }
    let out = r.run(
        &words(&["sh", "-c", WRITES, "sh", &root]),
        READ_TIMEOUT,
        cancel,
    );
    match out.code {
        Some(1) => root_of(r, cancel),
        // not known: npm says so itself when it may not write
        _ => Some(true),
    }
}

/// The folder of the global packages; empty: not known.
fn npm_root(out: &CmdOutput) -> String {
    let said = String::from_utf8_lossy(&out.stdout);
    let root = said.lines().next().unwrap_or("").trim();
    match out.code {
        Some(0) => root.to_string(),
        _ => String::new(),
    }
}

/// npm's list, and what it is set up to. Nothing goes to the network.
fn fetch_npm(r: &dyn Runner, cancel: &AtomicBool) -> Result<Listing, PackagesError> {
    let run = |argv: Vec<String>| r.run(&argv, READ_TIMEOUT, cancel);
    // each starts a node: at the same time
    let (list, root, common) = std::thread::scope(|s| {
        let root = s.spawn(|| run(packages_npm::root_args()));
        let common = s.spawn(|| run(packages_npm::registry_args()));
        let list = run(packages_npm::list_args());
        let none = |_| CmdOutput::default();
        (
            list,
            root.join().unwrap_or_else(none),
            common.join().unwrap_or_else(none),
        )
    });
    let mut packages = packages_npm::parse_installed(list.code, &list.stdout, &list.stderr)?;
    let mut setup = NpmSetup {
        root: field(&npm_root(&root)),
        ..NpmSetup::default()
    };
    setup.registries.read_common(common.code, &common.stdout);
    let ids: Vec<String> = packages.iter().map(|p| p.id.clone()).collect();
    if let Some(argv) = packages_npm::scope_args(&ids)
        && !cancel.load(Ordering::SeqCst)
    {
        let out = run(argv);
        setup.registries.read_scopes(&ids, out.code, &out.stdout);
    }
    sort(&mut packages);
    Ok(Listing {
        // with nothing installed there is nothing newer
        checked: packages.is_empty(),
        packages,
        npm: Some(setup),
        ..Listing::default()
    })
}

/// Whom npm asks about `ids`, as it is set up now. Asks nobody.
pub fn npm_registries(r: &dyn Runner, ids: &[String], cancel: &AtomicBool) -> Registries {
    registries_by(ids, &|argv| r.run(&argv, READ_TIMEOUT, cancel))
}

/// Runs its arguments with nothing of the person's environment, as `sudo`
/// does.
const BARE: &str = "exec env -i PATH=\"$PATH\" \"$@\"";

/// [`npm_registries`], `run` running its commands.
fn registries_by(ids: &[String], run: &(dyn Fn(Vec<String>) -> CmdOutput + Sync)) -> Registries {
    let (common, scopes) = std::thread::scope(|s| {
        let scopes = packages_npm::scope_args(ids).map(|argv| s.spawn(move || run(argv)));
        let common = run(packages_npm::registry_args());
        let scopes = scopes.map(|s| s.join().unwrap_or_default());
        (common, scopes)
    });
    let mut registries = Registries::default();
    registries.read_common(common.code, &common.stdout);
    if let Some(out) = scopes {
        registries.read_scopes(ids, out.code, &out.stdout);
    }
    registries
}

/// What a change with npm would ask, and how it goes as root.
pub fn npm_change(
    r: &dyn Runner,
    commands: &mut [Vec<String>],
    offline: bool,
    cancel: &AtomicBool,
) -> Result<Vec<Option<String>>, String> {
    let ids: Vec<String> = (commands.iter())
        .flat_map(|c| packages_npm::fetched(c))
        .collect();
    // of each package, in the order of `ids`, and the common one: what they
    // need comes from there, unless it has a scope with its own
    let hosts_of = |registries: Registries| -> Vec<Option<String>> {
        let host = |id: &String| registries.host(id).map(String::from);
        let common = registries.common.clone();
        ids.iter().map(host).chain([common]).collect()
    };
    let open = |h: &Option<String>| h.as_deref().is_none_or(packages_npm::is_public);
    let mut hosts = Vec::new();
    if !ids.is_empty() {
        // as it is now, not when the list was read
        hosts = hosts_of(npm_registries(r, &ids, cancel));
        if offline && hosts.iter().any(open) {
            return Err(packages_npm::offline_why());
        }
    }
    let shown = hosts.iter().cloned().collect::<BTreeSet<_>>();
    let mut shown: Vec<_> = shown.into_iter().collect();
    // (where there is little room the last ones are only counted)
    shown.sort_by_key(|h| !open(h));
    let sudo = |c: &Vec<String>| c.first().is_some_and(|w| w == "sudo");
    if !commands.iter().any(sudo) {
        return Ok(shown);
    }
    let path = |argv: &Vec<String>| {
        let out = r.run(argv, READ_TIMEOUT, cancel);
        Some(npm_root(&out)).filter(|p| p.starts_with('/'))
    };
    let [settings, prefix] = packages_npm::person_args();
    let (Some(settings), Some(prefix)) = (path(&settings), path(&prefix)) else {
        return Err(t(
            "npm의 설정 파일이나 전역 폴더를 알 수 없어 sudo로 실행하지 않음: 셸에서 직접 실행하세요",
            "npm's settings file or global folder is not known, so it is not run with sudo: use a shell",
        )
        .into());
    };
    // what is set in the person's environment does not go along: a package of
    // the own registry could come from the public one, as root
    let bare = |mut argv: Vec<String>| {
        packages_npm::with_person(&mut argv, &settings, &prefix);
        let mut full = words(&["sh", "-c", BARE, "sh"]);
        full.append(&mut argv);
        r.run(&full, READ_TIMEOUT, cancel)
    };
    if !ids.is_empty() && hosts_of(registries_by(&ids, &bare)) != hosts {
        return Err(t(
            "sudo로 실행하면 npm이 다른 저장소에서 받을 수 있어 실행하지 않음: 저장소를 ~/.npmrc에 적고 npm이 PATH에 있는지 확인하세요",
            "With sudo npm may fetch from another registry, so it is not run: set the registry in ~/.npmrc, and see that npm is in PATH",
        )
        .into());
    }
    for command in commands {
        packages_npm::with_person(command, &settings, &prefix);
    }
    Ok(shown)
}

/// The list of [`fetch`] for npm with the newer versions marked, as the
/// registries in `agreed` (hosts) tell them. **Sends them the names** of what
/// is installed; no other registry is asked. Which registry has which is read
/// again: it can have changed since the list. The notes are about this check
/// alone.
pub fn check_npm(
    r: &dyn Runner,
    mut packages: Vec<Package>,
    setup: &NpmSetup,
    agreed: &BTreeSet<String>,
    cancel: &AtomicBool,
) -> Listing {
    let ids: Vec<String> = packages.iter().map(|p| p.id.clone()).collect();
    let setup = NpmSetup {
        root: setup.root.clone(),
        registries: npm_registries(r, &ids, cancel),
    };
    let all = packages_npm::questions(&packages, &setup.registries);
    for p in &mut packages {
        p.available = None;
    }
    let mut notes = Vec::new();
    let mut checked = all.unknown.is_empty();
    if !checked {
        let names = all.unknown.join(" ");
        notes.push(crate::tr!(
            "저장소를 알 수 없어 새 버전을 묻지 않음: {names}",
            "Registry not known, not asked for newer versions: {names}"
        ));
    }
    let mut unread = 0;
    for (host, ids) in &all.hosts {
        if !agreed.contains(host) {
            checked = false;
            let n = ids.len();
            notes.push(crate::tr!(
                "{host}에는 묻지 않음 ({n}개)",
                "{host} was not asked ({n} packages)"
            ));
            continue;
        }
        let Some(argv) = packages_npm::outdated_args(ids) else {
            continue;
        };
        if cancel.load(Ordering::SeqCst) {
            checked = false;
            break;
        }
        let out = r.run(&argv, DNF_CHECK_TIMEOUT, cancel);
        let (said, log) = (&out.stdout, &out.stderr);
        match packages_npm::mark_outdated(&mut packages, ids, out.code, said, log) {
            Ok(lacks) => {
                unread += lacks.unread;
                if !lacks.unanswered.is_empty() {
                    checked = false;
                    let names = lacks.unanswered.join(" ");
                    notes.push(crate::tr!(
                        "{host}에 없거나 거절되어 새 버전을 모름: {names}",
                        "Not at {host} or refused, newer versions unknown: {names}"
                    ));
                }
            }
            Err(e) => {
                checked = false;
                notes.push(format!("{host}: {}", unchecked(e)));
            }
        }
    }
    if unread > 0 {
        checked = false;
        notes.push(unread_newer(unread));
    }
    if !all.elsewhere.is_empty() {
        let names = all.elsewhere.join(" ");
        notes.push(crate::tr!(
            "저장소에서 온 것이 아니라 묻지 않음: {names}",
            "Not from a registry, not asked about: {names}"
        ));
    }
    sort(&mut packages);
    Listing {
        packages,
        notes,
        checked,
        npm: Some(setup),
        ..Listing::default()
    }
}

/// `command` on the server, on a terminal where `sudo` and the manager can
/// ask.
pub fn server_argv(target: &SshTarget, command: &[String]) -> Vec<OsString> {
    let dirs = crate::update::BREW_PREFIXES.map(|p| format!("{p}/bin"));
    let words: Vec<String> = command.iter().map(|w| quoted(w)).collect();
    let script = format!("{}{}", path_setup(&dirs), words.join(" "));
    // where ssh starts is the home folder
    crate::remote::remote_tty_argv(target, b".", &script)
}

/// The ids and kinds that are installed.
fn installed(
    r: &dyn Runner,
    manager: Manager,
    cancel: &AtomicBool,
) -> Result<(HashSet<(String, Kind)>, bool), PackagesError> {
    // whether any list was not all read: what is not in it is then not known
    let mut short = false;
    let mut read = |argv: &[String]| {
        let out = answer(r, argv, READ_TIMEOUT, &[0], cancel);
        short |= out.as_ref().is_ok_and(|out| cut(out));
        out
    };
    let ids = |list: Vec<Package>| list.into_iter().map(|p| (p.id, p.kind)).collect();
    let there = match manager {
        Manager::Brew => {
            let mut there = HashSet::new();
            for kind in [Kind::Formula, Kind::Cask] {
                let out = read(&brew_list_args(kind))?;
                let names = String::from_utf8_lossy(&out);
                there.extend(names.lines().map(|l| (l.trim().to_string(), kind)));
            }
            there
        }
        Manager::Apt => ids(parse_apt_installed(&read(&apt_installed_args())?)?),
        Manager::Dnf => ids(parse_rpm_installed(&read(&dnf_installed_args())?)?),
        Manager::Winget => {
            let (list, unread) = winget_installed(r, cancel)?;
            short |= unread > 0;
            ids(list)
        }
        Manager::Npm => {
            let out = r.run(&packages_npm::list_args(), READ_TIMEOUT, cancel);
            ids(packages_npm::parse_installed(
                out.code,
                &out.stdout,
                &out.stderr,
            )?)
        }
        Manager::Pipx | Manager::Uv => {
            let list = py_installed(r, manager, cancel)?;
            short |= list.lacks;
            ids(list.packages)
        }
    };
    Ok((there, short))
}

/// Whether pipx may go to the network for itself, only to list or remove. An
/// error is why it did not say its version: it is not there, or the
/// connection is gone.
pub fn pipx_is_old(r: &dyn Runner, cancel: &AtomicBool) -> Result<bool, PackagesError> {
    let out = r.run(&packages_py::version_args(), READ_TIMEOUT, cancel);
    match out.code {
        Some(0) => Ok(!packages_py::lists_quietly(&out.stdout)),
        code => Err(classify(code, &String::from_utf8_lossy(&out.stderr))),
    }
}

/// What pipx or uv installed. No name is sent anywhere.
fn py_installed(
    r: &dyn Runner,
    manager: Manager,
    cancel: &AtomicBool,
) -> Result<packages_py::Installed, PackagesError> {
    let tool = manager.py().ok_or(PackagesError::Missing)?;
    let mut out = r.run(&packages_py::list_args(tool), READ_TIMEOUT, cancel);
    let old = packages_py::old_uv_list_args(tool, out.code, &out.stderr);
    if let Some(args) = &old {
        out = r.run(args, READ_TIMEOUT, cancel);
    }
    let mut list = packages_py::parse_installed(tool, out.code, &out.stdout, &out.stderr)?;
    list.limits_unknown = old.is_some();
    list.lacks |= cut(&out.stdout);
    Ok(list)
}

/// [`fetch`] of pipx and uv. Whether there are newer versions is not asked:
/// both would send every name at once, to an index that is not known here.
fn fetch_py(
    r: &dyn Runner,
    manager: Manager,
    cancel: &AtomicBool,
) -> Result<Listing, PackagesError> {
    let list = py_installed(r, manager, cancel)?;
    let name = manager.name();
    let mut packages = list.packages;
    let mut notes = Vec::new();
    if list.lacks {
        notes.push(crate::tr!(
            "{name}의 목록을 다 읽지 못함: 깨진 설치가 있을 수 있음",
            "Not all of {name}'s list was read: an install may be broken"
        ));
    }
    if !packages.is_empty() {
        notes.push(crate::tr!(
            "{name}의 새 버전은 확인하지 않음: 고른 뒤 u로 업그레이드",
            "Newer versions are not checked for {name}: select packages, then u"
        ));
    }
    let closed = cancel.load(Ordering::SeqCst);
    if list.limits_unknown && !packages.is_empty() {
        notes.push(crate::tr!(
            "이 uv는 오래되어 버전 제한이나 git에서 온 것을 알려 주지 않음: u가 빼지 않음",
            "This uv is too old to tell version limits or what is from git: u leaves nothing out"
        ));
    }
    if manager == Manager::Pipx && !closed && pipx_is_old(r, cancel).unwrap_or(true) {
        notes.push(crate::tr!(
            "1.5보다 오래된 pipx는 목록을 읽을 때도 pip를 새로 받을 수 있음",
            "A pipx older than 1.5 may fetch a newer pip even to list"
        ));
    }
    sort(&mut packages);
    Ok(Listing {
        checked: packages.is_empty() && !list.lacks,
        packages,
        notes,
        ..Listing::default()
    })
}

/// winget's list, and how many of its rows were not understood.
fn winget_installed(
    r: &dyn Runner,
    cancel: &AtomicBool,
) -> Result<(Vec<Package>, usize), PackagesError> {
    let out = r.run(&packages_winget::list_args(), WINGET_TIMEOUT, cancel);
    match out.code {
        Some(0) => packages_winget::parse_installed(&out.stdout),
        Some(NOTHING_FOUND) => Ok((Vec::new(), 0)),
        code => Err(packages_winget::failure(code, &out.stdout, &out.stderr)),
    }
}

/// [`fetch`] of winget: one table has the newer versions too. The pins are
/// asked for at the same time, each command takes seconds.
fn fetch_winget(r: &dyn Runner, cancel: &AtomicBool) -> Result<Listing, PackagesError> {
    let (list, pins) = std::thread::scope(|s| {
        let pins = s.spawn(|| r.run(&packages_winget::pins_args(), READ_TIMEOUT, cancel));
        (winget_installed(r, cancel), pins.join())
    });
    let (mut packages, unread) = list?;
    let mut notes = Vec::new();
    if unread > 0 {
        notes.push(crate::tr!(
            "winget의 표에서 {unread}줄을 알아보지 못함: 목록이나 새 버전이 모자랄 수 있음",
            "{unread} rows of winget's table were not understood: packages or newer versions may be missing"
        ));
    }
    let why = match pins {
        Ok(out) => match out.code {
            Some(0) if packages_winget::mark_pins(&mut packages, &out.stdout) => None,
            Some(NOTHING_FOUND) => None,
            Some(0) => Some(PackagesError::Unreadable),
            code => Some(packages_winget::failure(code, &out.stdout, &out.stderr)),
        },
        Err(_) => Some(PackagesError::Unreadable),
    };
    let pins_unread = why.is_some();
    if let Some(why) = why.map(|e| e.message()) {
        notes.push(crate::tr!(
            "winget의 고정(pin) 목록을 다 읽지 못함: {why}",
            "The pins of winget could not all be read: {why}"
        ));
    }
    sort(&mut packages);
    Ok(Listing {
        packages,
        notes,
        checked: unread == 0,
        held_back: false,
        pins_unread,
        npm: None,
    })
}

/// What winget says about its exit code. Short, but it blocks.
pub fn winget_error(r: &dyn Runner, code: i32) -> Option<String> {
    let argv = packages_winget::error_args(code);
    let out = r.run(&argv, Duration::from_secs(10), &AtomicBool::new(false));
    packages_winget::parse_error(&out.stdout).filter(|_| out.code == Some(0))
}

/// Why a dry run did not tell what it removes.
fn no_preview(out: &CmdOutput) -> String {
    if out.code == Some(0) {
        return PackagesError::Unreadable.message();
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let mut why = classify(out.code, &said).message();
    // dnf says what is wrong on the line after its heading
    if why.ends_with(':') {
        let next = said.lines().map(str::trim).filter(|l| !l.is_empty()).nth(1);
        if let Some(next) = next {
            why = format!("{why} {}", clip(next, 300));
        }
    }
    // brew names who needs it on the next line
    if let Some(by) = said.lines().find(|l| l.starts_with("because ")) {
        why = format!("{why} {}", clip(by, 300));
    }
    why
}

/// What else `change` would take away: the manager's dry run, unprivileged.
/// Only on a worker thread.
pub fn preview(
    r: &dyn Runner,
    manager: Manager,
    change: &Change,
    cancel: &AtomicBool,
) -> Result<AlsoRemoved, Refused> {
    let commands = preview_commands(manager, change)?;
    if commands.is_empty() {
        return Ok(AlsoRemoved::NotAsked);
    }
    let limit = match manager {
        Manager::Dnf => DNF_CHECK_TIMEOUT,
        _ => READ_TIMEOUT,
    };
    let mut removed = Vec::new();
    for command in &commands {
        let out = r.run(command, limit, cancel);
        // dnf ends with 1 when its question is answered no
        let ran = out.code == Some(0) || (manager == Manager::Dnf && out.code == Some(1));
        match ran
            .then(|| parse_preview(manager, command, &out.stdout))
            .flatten()
        {
            Some(found) => removed.extend(found),
            None => return Ok(AlsoRemoved::Unknown(no_preview(&out))),
        }
    }
    also_removed(manager, change, removed).map(AlsoRemoved::Names)
}

/// The packages of `manager` that `text` finds. Only on a worker thread.
pub fn search(
    r: &dyn Runner,
    manager: Manager,
    text: &str,
    cancel: &AtomicBool,
) -> Result<Results, PackagesError> {
    let asked = search_args(manager, text);
    let limit = match manager {
        Manager::Dnf => DNF_CHECK_TIMEOUT,
        Manager::Winget => WINGET_TIMEOUT,
        _ => READ_TIMEOUT,
    };
    let closed = || {
        let why = t("취소됨", "Cancelled");
        cancel
            .load(Ordering::SeqCst)
            .then(|| Err(PackagesError::Other(why.into())))
    };
    let mut found: Vec<Found> = Vec::new();
    let (mut cut, mut unread, mut more) = (false, 0, false);
    for (kind, argv) in asked {
        if let Some(stop) = closed() {
            return stop;
        }
        let out = r.run(&argv, limit, cancel);
        let said = String::from_utf8_lossy(&out.stderr);
        let printed = String::from_utf8_lossy(&out.stdout);
        let no_match = |what: &str| said.contains(what) || printed.contains(what);
        match out.code {
            code if manager == Manager::Npm => {
                let names = packages_npm::parse_found(code, &out.stdout, &out.stderr)?;
                more = names.len() >= packages_npm::MOST;
                found = npm_found(names);
            }
            Some(0) if manager == Manager::Winget => {
                let read = parse_winget_found(&out.stdout);
                (found, unread) = read.ok_or(PackagesError::Unreadable)?;
            }
            Some(NOTHING_FOUND) if manager == Manager::Winget => {}
            code if manager == Manager::Winget => {
                return Err(packages_winget::failure(code, &out.stdout, &out.stderr));
            }
            Some(0) => {
                cut |= out.stdout.len() >= OUTPUT_CAP;
                found.extend(parse_found(manager, kind, &out.stdout));
            }
            // no match, as brew and some dnf say it
            Some(1) if no_match("No formulae or casks found") || no_match("No matches found") => {}
            code => return Err(classify(code, &said)),
        }
    }
    match manager {
        Manager::Pipx => found = py_found(Kind::Pipx, text),
        Manager::Uv => found = py_found(Kind::Uv, text),
        _ => {}
    }
    let mut results = order(found, text);
    results.notes.splice(0..0, text_notes(manager, text));
    if cut {
        results.notes.push(crate::tr!(
            "출력이 너무 커서 잘림: 결과가 모자랄 수 있음",
            "The output was too long and was cut: some may be missing"
        ));
    }
    if unread > 0 {
        results.notes.push(crate::tr!(
            "winget의 표에서 {unread}줄을 알아보지 못함: 결과가 모자랄 수 있음",
            "{unread} rows of winget's table were not understood: some may be missing"
        ));
    }
    if more {
        let most = packages_npm::MOST;
        results.notes.push(crate::tr!(
            "저장소는 한 번에 {most}개까지만 알려 줌: 더 있을 수 있음",
            "The registry tells no more than {most} at once: there may be more"
        ));
    }
    if results.found.is_empty() {
        return Ok(results);
    }
    if let Some(stop) = closed() {
        return stop;
    }
    match installed(r, manager, cancel) {
        Ok((there, short)) => {
            mark_installed(manager, &mut results.found, &there);
            if short {
                results.installed_unknown = true;
                results.notes.push(
                    t(
                        "설치 목록을 다 읽지 못함: 설치 여부를 다 알 수 없음",
                        "Not all of the installed list was read: some may be installed and not marked",
                    )
                    .into(),
                );
            }
        }
        Err(e) => {
            results.installed_unknown = true;
            let why = e.message();
            results.notes.push(crate::tr!(
                "설치 여부를 확인하지 못함: {why}",
                "Could not check what is installed: {why}"
            ));
        }
    }
    Ok(results)
}

/// What is known to be wrong with what is installed. Blocking: a worker's.
pub fn audit(
    r: &dyn Runner,
    manager: Manager,
    cancel: &AtomicBool,
) -> Result<Audit, PackagesError> {
    let other = |why: &str| Err(PackagesError::Other(why.into()));
    let closed = || cancel.load(Ordering::SeqCst);
    let limit = DNF_CHECK_TIMEOUT;
    match manager {
        Manager::Winget => other(t(
            "winget은 취약점 검사를 지원하지 않음",
            "winget has no way to check for vulnerabilities",
        )),
        Manager::Npm => other(t(
            "npm audit은 전역 패키지를 검사하지 않음",
            "npm audit does not check global packages",
        )),
        Manager::Pipx | Manager::Uv => other(t(
            "pipx와 uv의 패키지는 취약점 검사를 지원하지 않음",
            "The packages of pipx and uv are not checked for vulnerabilities",
        )),
        Manager::Brew => {
            let out = r.run(&brew_vulns_args(), limit, cancel);
            if cut(&out.stdout) {
                return other(t(
                    "출력이 너무 커서 잘림",
                    "The output was too long and was cut",
                ));
            }
            // 1: it found something, or could not look at all
            let read = matches!(out.code, Some(0 | 1))
                .then(|| parse_brew_vulns(&out.stdout))
                .flatten();
            let Some((mut audit, unseen)) = read else {
                let said = String::from_utf8_lossy(&out.stderr);
                if said.contains("Unknown command") {
                    return other(t(
                        "이 brew에는 vulns 명령이 없음: brew update 후 다시",
                        "This brew has no vulns command: run brew update",
                    ));
                }
                return Err(match out.code {
                    Some(0) => PackagesError::Unreadable,
                    code => classify(code, &said),
                });
            };
            // what brew itself says is missing from its answer
            let said = String::from_utf8_lossy(&out.stderr);
            let warned = said.lines().filter_map(|l| l.strip_prefix("Warning: "));
            audit.notes.extend(warned.map(field));
            if !unseen.is_empty() {
                let names = unseen.join(" ");
                audit
                    .notes
                    .push(crate::tr!("검사하지 못함: {names}", "Not checked: {names}"));
            }
            audit
                .notes
                .push(t("cask는 검사하지 않음", "Casks are not checked").to_string());
            Ok(audit)
        }
        Manager::Apt | Manager::Dnf => {
            let apt = manager == Manager::Apt;
            let (list, ask) = if apt {
                (apt_installed_args(), apt_upgradable_args())
            } else {
                (dnf_installed_args(), dnf_advisory_args())
            };
            let list = answer(r, &list, READ_TIMEOUT, &[0], cancel)?;
            let installed = if apt {
                parse_apt_installed(&list)?
            } else {
                parse_rpm_installed(&list)?
            };
            if closed() {
                return other(t("취소됨", "Cancelled"));
            }
            let said = answer(r, &ask, limit, &[0], cancel)?;
            let mut notes = Vec::new();
            let mut sure = !cut(&list) && !cut(&said);
            // apt always heads its list; dnf says nothing for no advisory
            // and for a repository that has none to give: then what is
            // mended already tells which it is
            let answered = String::from_utf8_lossy(&said);
            sure &= if apt {
                answered.lines().any(|l| l.starts_with("Listing"))
            } else {
                // (what the repositories say was fetched for the first question)
                !answered.trim().is_empty()
                    || answer(r, &dnf_mended_args(), READ_TIMEOUT, &[0], cancel)
                        .is_ok_and(|mended| names_an_advisory(&mended))
            };
            if closed() {
                return other(t("취소됨", "Cancelled"));
            }
            let (rows, unread) = if apt {
                if let Some(index) = apt_index_note(r, cancel) {
                    sure &= !index.unsure;
                    notes.push(index.note);
                }
                notes.push(
                    t(
                        "apt는 보안 저장소의 새 버전만 앎: 수정판이 없거나 일반 업데이트에 가려진 것은 모름",
                        "apt only knows of security updates: not of unfixed ones, nor of ones a newer update hides",
                    )
                    .to_string(),
                );
                apt_security(&installed, &said)
            } else {
                notes.push(
                    t(
                        "dnf는 저장소의 보안 공지만 앎: 공지가 없는 저장소는 비어 보임",
                        "dnf only knows the repositories' advisories: without them it is empty",
                    )
                    .to_string(),
                );
                dnf_advisories(&installed, &said)
            };
            if unread > 0 {
                sure = false;
                notes.push(crate::tr!(
                    "{unread}줄을 알아보지 못함",
                    "{unread} lines were not understood"
                ));
            }
            Ok(Audit {
                rows,
                notes,
                checked: sure.then_some(installed.len()),
                complete: sure,
            })
        }
    }
}

/// The output of a command that ended with one of `good`, or why it did not.
fn answer(
    r: &dyn Runner,
    argv: &[String],
    limit: Duration,
    good: &[i32],
    cancel: &AtomicBool,
) -> Result<Vec<u8>, PackagesError> {
    let out = r.run(argv, limit, cancel);
    if out.code.is_some_and(|c| good.contains(&c)) {
        Ok(out.stdout)
    } else {
        Err(classify(out.code, &String::from_utf8_lossy(&out.stderr)))
    }
}

fn unchecked(why: PackagesError) -> String {
    let why = why.message();
    crate::tr!(
        "새 버전을 확인하지 못함: {why}",
        "Could not check for newer versions: {why}"
    )
}

/// apt's index and brew's last fetch are told when they are this old.
const OLD_INDEX_DAYS: u64 = 7;

struct IndexNote {
    /// There is no index, or whether there is one is not known: nothing
    /// found newer says nothing.
    unsure: bool,
    note: String,
}

/// When apt's local package index is missing or cannot be checked, return an
/// explanatory note so callers do not mistake an empty search for "not in repo".
pub(crate) fn apt_missing_index_note(r: &dyn Runner, cancel: &AtomicBool) -> Option<String> {
    let index = apt_index_note(r, cancel)?;
    index.unsure.then_some(index.note)
}

/// What is to be said about apt's index; nothing when it is there and new.
fn apt_index_note(r: &dyn Runner, cancel: &AtomicBool) -> Option<IndexNote> {
    let out = r.run(&apt_index_args(""), READ_TIMEOUT, cancel);
    let index = (out.code == Some(0))
        .then(|| parse_apt_index(&out.stdout))
        .flatten();
    let Some(index) = index else {
        let why = if out.code == Some(0) {
            PackagesError::Unreadable.message()
        } else {
            classify(out.code, &String::from_utf8_lossy(&out.stderr)).message()
        };
        let note = crate::tr!(
            "패키지 색인이 있는지 확인하지 못함: {why}",
            "Could not check the package index: {why}"
        );
        return Some(IndexNote { unsure: true, note });
    };
    if index.missing {
        let note = crate::tr!(
            "패키지 색인이 없어 새 버전을 알 수 없음: 색인을 새로 받으세요",
            "There is no package index, newer versions are unknown: refresh the index"
        );
        return Some(IndexNote { unsure: true, note });
    }
    let days = index.age_days.filter(|&d| d >= OLD_INDEX_DAYS)?;
    let note = crate::tr!(
        "패키지 색인을 {days}일 전에 받음: 새 버전이 더 있을 수 있음",
        "The package index is {days} days old: there may be more updates"
    );
    Some(IndexNote {
        unsure: false,
        note,
    })
}

/// Ask dnf what is newer and mark it. How many lines were not understood,
/// and whether every repository answered in full.
fn dnf_updates(
    r: &dyn Runner,
    packages: &mut [Package],
    notes: &mut Vec<String>,
    cancel: &AtomicBool,
) -> (usize, bool) {
    let check = |strict| r.run(&dnf_check_args(strict), DNF_CHECK_TIMEOUT, cancel);
    // 100: there are updates
    let good = |o: &CmdOutput| matches!(o.code, Some(0 | 100));
    let why = |o: &CmdOutput| classify(o.code, &String::from_utf8_lossy(&o.stderr));
    let mut out = check(true);
    let mut first = None;
    // only dnf's own failure may be a repository's: after a time limit, a
    // cancel or a lost connection nothing is asked again
    if out.code == Some(1) && !cancel.load(Ordering::SeqCst) {
        let e = why(&out);
        out = check(false);
        if good(&out) {
            let why = e.message();
            notes.push(crate::tr!(
                "읽지 못한 저장소가 있어 새 버전이 더 있을 수 있음: {why}",
                "A repository could not be read, there may be more updates: {why}"
            ));
        }
        first = Some(e);
    }
    if !good(&out) {
        notes.push(unchecked(first.unwrap_or_else(|| why(&out))));
        return (0, false);
    }
    let mut complete = first.is_none() && !cut(&out.stdout);
    if cut(&out.stdout) {
        notes.push(cut_newer());
    }
    let unread = mark_dnf_updates(packages, &out.stdout);
    if out.code == Some(100) && unread == 0 && packages.iter().all(|p| p.available.is_none()) {
        notes.push(crate::tr!(
            "dnf는 업데이트가 있다고 하지만 목록에서 찾지 못함",
            "dnf says there are updates, but none could be found in its answer"
        ));
        complete = false;
    }
    (unread, complete)
}

fn dnf_holds_notes(r: &dyn Runner, cancel: &AtomicBool) -> Vec<String> {
    let out = r.run(&dnf_holds_args(""), READ_TIMEOUT, cancel);
    if out.code != Some(0) {
        return Vec::new();
    }
    let holds = parse_dnf_holds(&out.stdout);
    let mut notes = Vec::new();
    if holds.locked || holds.excluded {
        notes.push(crate::tr!(
            "dnf의 versionlock이나 exclude로 막힌 패키지는 새 버전이 표시되지 않음",
            "Packages held by dnf's versionlock or exclude are not listed as newer"
        ));
    }
    if !holds.unreadable.is_empty() {
        let files = holds.unreadable.join(", ");
        notes.push(crate::tr!(
            "읽을 수 없음: {files} (막혀서 표시되지 않는 업데이트가 있을 수 있음)",
            "Could not read {files}: updates may be held back and not listed"
        ));
    }
    notes
}

/// What is to be said about when brew last looked for new versions: they
/// come from what it fetched then. Nothing when that cannot be told.
fn brew_age_note(r: &dyn Runner, cancel: &AtomicBool) -> Option<String> {
    let repository = answer(r, &brew_repository_args(), READ_TIMEOUT, &[0], cancel).ok()?;
    let repository = String::from_utf8(repository).ok()?;
    let repository = repository.trim_end_matches('\n');
    if !repository.starts_with('/') || cancel.load(Ordering::SeqCst) {
        return None;
    }
    let argv = brew_fetched_args(repository);
    let out = answer(r, &argv, READ_TIMEOUT, &[0], cancel).ok()?;
    let days = parse_age_days(&out).filter(|&d| d >= OLD_INDEX_DAYS)?;
    Some(crate::tr!(
        "brew update를 한 지 {days}일 지남: 새 버전이 더 있을 수 있음",
        "brew last updated {days} days ago: there may be more updates"
    ))
}

/// Whether an output was not all read.
fn cut(out: &[u8]) -> bool {
    out.len() >= OUTPUT_CAP || out.iter().filter(|&&b| b == b'\n').count() > MAX_LINES
}

fn unread_newer(unread: usize) -> String {
    crate::tr!(
        "새 버전 {unread}줄을 알아보지 못함: 업데이트가 더 있을 수 있음",
        "{unread} lines about newer versions were not understood: there may be more updates"
    )
}

fn cut_newer() -> String {
    crate::tr!(
        "새 버전 출력이 너무 커서 잘림: 업데이트가 더 있을 수 있음",
        "The answer about newer versions was cut: there may be more updates"
    )
}

/// The installed packages of `manager`, the ones with a newer version marked
/// and first. Where the answer about newer versions is missing or partial the
/// list has a note: it must not look as if everything were up to date.
pub fn fetch(
    r: &dyn Runner,
    manager: Manager,
    cancel: &AtomicBool,
) -> Result<Listing, PackagesError> {
    let (argv, parse): (_, fn(&[u8]) -> _) = match manager {
        Manager::Winget => return fetch_winget(r, cancel),
        Manager::Npm => return fetch_npm(r, cancel),
        Manager::Pipx | Manager::Uv => return fetch_py(r, manager, cancel),
        Manager::Brew => (brew_installed_args(), parse_brew_installed),
        Manager::Apt => (apt_installed_args(), parse_apt_installed),
        Manager::Dnf => (dnf_installed_args(), parse_rpm_installed),
    };
    let out = answer(r, &argv, READ_TIMEOUT, &[0], cancel)?;
    let mut packages = parse(&out)?;
    let mut notes = Vec::new();
    if cut(&out) {
        notes.push(crate::tr!(
            "출력이 너무 커서 잘림: 목록이 모자랄 수 있음",
            "The output was too long and was cut: the list may be incomplete"
        ));
    }
    // the window is closed: nobody waits for the rest
    let closed = || cancel.load(Ordering::SeqCst);
    let mut unread = 0;
    // until the newer versions have been read
    let mut checked = false;
    let mut held_back = false;
    if !closed() {
        match manager {
            Manager::Brew => {
                let marked = answer(r, &brew_outdated_args(), READ_TIMEOUT, &[0], cancel)
                    .and_then(|out| mark_brew_outdated(&mut packages, &out));
                // a cut one is no JSON
                checked = marked.is_ok();
                match marked {
                    Ok(unclear) => {
                        unread = unclear;
                        if !closed() {
                            notes.extend(brew_age_note(r, cancel));
                        }
                    }
                    Err(e) => notes.push(unchecked(e)),
                }
            }
            Manager::Apt => match answer(r, &apt_upgradable_args(), READ_TIMEOUT, &[0], cancel) {
                Ok(newer) => {
                    unread = mark_apt_upgradable(&mut packages, &newer);
                    checked = !cut(&newer);
                    if !checked {
                        notes.push(cut_newer());
                    }
                    if closed() {
                        checked = false;
                    } else {
                        let index = apt_index_note(r, cancel);
                        checked &= !index.as_ref().is_some_and(|i| i.unsure);
                        notes.extend(index.map(|i| i.note));
                    }
                }
                Err(e) => notes.push(unchecked(e)),
            },
            Manager::Dnf => {
                (unread, checked) = dnf_updates(r, &mut packages, &mut notes, cancel);
                if !closed() {
                    let holds = dnf_holds_notes(r, cancel);
                    held_back = !holds.is_empty();
                    notes.extend(holds);
                }
            }
            Manager::Winget | Manager::Npm | Manager::Pipx | Manager::Uv => {}
        }
    }
    // brew's own list says it, winget does not know it
    let asked = match manager {
        Manager::Apt => Some(apt_manual_args()),
        Manager::Dnf => Some(dnf_userinstalled_args()),
        Manager::Brew | Manager::Winget | Manager::Npm | Manager::Pipx | Manager::Uv => None,
    };
    if let Some(argv) = asked
        && !closed()
    {
        let told = answer(r, &argv, READ_TIMEOUT, &[0], cancel)
            .is_ok_and(|out| !cut(&out) && mark_requested(&mut packages, &out));
        if !told {
            notes.push(crate::tr!(
                "직접 설치한 것을 알 수 없어 의존성까지 모두 보임",
                "What was asked for is not known: dependencies show too"
            ));
        }
    }
    let unfinished = match manager {
        Manager::Apt => apt_unfinished(&out),
        _ => 0,
    };
    if unfinished > 0 {
        notes.push(crate::tr!(
            "설치가 끝나지 않은 패키지 {unfinished}개 (sudo dpkg --configure -a)",
            "{unfinished} packages are not fully installed (sudo dpkg --configure -a)"
        ));
    }
    if unread > 0 {
        notes.push(unread_newer(unread));
    }
    sort(&mut packages);
    let checked = checked && unread == 0 && !cut(&out);
    Ok(Listing {
        packages,
        notes,
        checked,
        held_back,
        pins_unread: false,
        npm: None,
    })
}

/// A package manager for tests: brew and apt answers, no process started.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    pub struct Fake {
        pub managers: Mutex<Result<Vec<Manager>, PackagesError>>,
        /// `brew info --json=v2 --installed`.
        pub installed: Mutex<CmdOutput>,
        /// `brew outdated --json=v2`.
        pub outdated: Mutex<CmdOutput>,
        /// `dpkg-query`.
        pub apt: Mutex<String>,
        /// `rpm -qa`, dnf's updates and the probe of its holds.
        pub rpm: Mutex<String>,
        pub dnf: Mutex<String>,
        pub holds: Mutex<String>,
        /// The list commands of brew wait while this is set.
        pub hold: AtomicBool,
        /// How often a waiting command was stopped by its reader.
        pub stopped: AtomicUsize,
        pub asked: Mutex<Vec<String>>,
        pub host: Option<String>,
        /// `brew search --formula`, `--cask` and `apt-cache search`.
        pub found: Mutex<CmdOutput>,
        pub casks: Mutex<CmdOutput>,
        /// `brew list --formula`.
        pub listed: Mutex<String>,
        /// `winget list`.
        pub winget: Mutex<String>,
        /// `apt-mark showmanual` and dnf's userinstalled; `None`: it fails.
        pub manual: Mutex<Option<String>>,
        /// `brew vulns`.
        pub vulns: Mutex<CmdOutput>,
        /// What npm answers to a command that has these words in it: the
        /// first that fits.
        pub npm: Mutex<Vec<(&'static str, CmdOutput)>>,
        /// Fake installed executables returned by [`Runner::find_program`].
        pub programs: Mutex<std::collections::HashMap<String, PathBuf>>,
    }

    pub fn out(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// brew's list of `(name, installed)` formulae.
    pub fn formulae(list: &[(&str, &str)]) -> String {
        let all: Vec<_> = list
            .iter()
            .map(|(n, v)| {
                serde_json::json!({"name": n, "full_name": n, "linked_keg": v,
                    "desc": format!("the {n} package")})
            })
            .collect();
        serde_json::json!({"formulae": all, "casks": []}).to_string()
    }

    /// The `(name, newer)` answer of `brew outdated`.
    pub fn newer(list: &[(&str, &str)]) -> String {
        let all: Vec<_> = list
            .iter()
            .map(|(n, v)| serde_json::json!({"name": n, "current_version": v}))
            .collect();
        serde_json::json!({"formulae": all, "casks": []}).to_string()
    }

    impl Fake {
        pub fn brew(installed: &[(&str, &str)], outdated: &[(&str, &str)]) -> Arc<Fake> {
            Arc::new(Fake {
                managers: Mutex::new(Ok(vec![Manager::Brew])),
                installed: Mutex::new(out(0, &formulae(installed), "")),
                outdated: Mutex::new(out(0, &newer(outdated), "")),
                apt: Mutex::default(),
                rpm: Mutex::default(),
                dnf: Mutex::default(),
                holds: Mutex::default(),
                hold: AtomicBool::new(false),
                stopped: AtomicUsize::new(0),
                asked: Mutex::default(),
                host: None,
                found: Mutex::new(out(0, "", "")),
                casks: Mutex::new(out(0, "", "")),
                listed: Mutex::new(installed.iter().map(|(n, _)| format!("{n}\n")).collect()),
                winget: Mutex::default(),
                manual: Mutex::default(),
                vulns: Mutex::new(out(1, "", "Error: not set")),
                npm: Mutex::default(),
                programs: Mutex::default(),
            })
        }

        pub fn set_program(&self, name: &str, path: impl Into<PathBuf>) {
            self.programs
                .lock()
                .unwrap()
                .insert(name.to_string(), path.into());
        }

        /// npm on its usual registry, with these installed: name, version.
        pub fn npm(installed: &[(&str, &str)], outdated: &[(&str, &str)]) -> Arc<Fake> {
            let fake = Fake::brew(&[], &[]);
            *fake.managers.lock().unwrap() = Ok(vec![Manager::Npm]);
            let all: serde_json::Map<_, _> = (installed.iter())
                .map(|(n, v)| (n.to_string(), serde_json::json!({"version": v})))
                .collect();
            let list = serde_json::json!({"name": "lib", "dependencies": all}).to_string();
            let newer: serde_json::Map<_, _> = (outdated.iter())
                .map(|(n, v)| (n.to_string(), serde_json::json!({"latest": v})))
                .collect();
            let newer = serde_json::Value::from(newer).to_string();
            let ends = i32::from(!outdated.is_empty());
            let log: String = (installed.iter())
                .map(|(n, _)| {
                    let n = n.replace('/', "%2f");
                    format!("npm http fetch GET 200 https://registry/{n} 9ms (cache miss)\n")
                })
                .collect();
            *fake.npm.lock().unwrap() = vec![
                (" ls ", out(0, &list, "")),
                (" root", out(0, "/npm/lib/node_modules\n", "")),
                (" get registry", out(0, "https://registry.npmjs.org/\n", "")),
                (" config get @", out(0, "undefined\n", "")),
                (" outdated ", out(ends, &newer, &log)),
                (" get userconfig", out(0, "/home/me/.npmrc\n", "")),
                (" prefix", out(0, "/npm\n", "")),
            ];
            fake
        }

        /// pipx or uv, whose list is this.
        pub fn py(manager: Manager, list: &str) -> Arc<Fake> {
            let fake = Fake::brew(&[], &[]);
            *fake.managers.lock().unwrap() = Ok(vec![manager]);
            *fake.npm.lock().unwrap() = vec![
                (" list ", out(0, list, "")),
                ("pipx --version", out(0, "1.18.8\n", "")),
            ];
            fake
        }

        /// Answer npm's command with `words` in it so from now on.
        pub fn npm_says(&self, words: &'static str, answer: CmdOutput) {
            self.npm.lock().unwrap().insert(0, (words, answer));
        }

        /// winget with these rows: name, id, version, newer version.
        pub fn winget(rows: &[&[&str]]) -> Arc<Fake> {
            use crate::packages_winget::tests::{KO, made};
            let fake = Fake::brew(&[], &[]);
            *fake.managers.lock().unwrap() = Ok(vec![Manager::Winget]);
            *fake.winget.lock().unwrap() = made(&KO, rows);
            fake
        }

        pub fn asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    fn copy(o: &CmdOutput) -> CmdOutput {
        CmdOutput {
            code: o.code,
            stdout: o.stdout.clone(),
            stderr: o.stderr.clone(),
        }
    }

    impl Fake {
        /// Wait while it is held; true: it was stopped then.
        fn held(&self, cancel: &AtomicBool) -> bool {
            while self.hold.load(Ordering::SeqCst) {
                if cancel.load(Ordering::SeqCst) {
                    self.stopped.fetch_add(1, Ordering::SeqCst);
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            false
        }
    }

    impl Runner for Fake {
        fn run(&self, argv: &[String], _l: Duration, cancel: &AtomicBool) -> CmdOutput {
            let line = argv.join(" ");
            let bare = line.contains("env -i ");
            if argv[0] == "sh" && !bare {
                return if line.contains("versionlock") {
                    out(0, &self.holds.lock().unwrap(), "")
                } else {
                    out(0, "100\n200\nx_Packages\n", "")
                };
            }
            if line == "brew --repository" {
                return out(0, "/x\n", "");
            }
            self.asked.lock().unwrap().push(line.clone());
            if ["npm", "pipx", "uv"].contains(&argv[0].as_str()) || bare {
                if line.starts_with("pipx list ") && self.held(cancel) {
                    return out(1, "", "Error: stopped");
                }
                let answers = self.npm.lock().unwrap();
                let fits = answers.iter().find(|(words, _)| line.contains(words));
                return fits.map_or_else(|| out(1, "", "npm error no"), |(_, o)| copy(o));
            }
            if argv[0] == "apt-cache" {
                return copy(&self.found.lock().unwrap());
            }
            if argv[0] == "dpkg-query" {
                return out(0, &self.apt.lock().unwrap(), "");
            }
            if argv[0] == "apt-mark" || line.contains("--userinstalled") {
                return match &*self.manual.lock().unwrap() {
                    Some(names) => out(0, names, ""),
                    None => out(1, "", "E: no"),
                };
            }
            if argv[0] == "rpm" {
                return out(0, &self.rpm.lock().unwrap(), "");
            }
            if argv[0] == "dnf" {
                if argv.iter().any(|a| a == "search" || a == "repoquery") {
                    return copy(&self.found.lock().unwrap());
                }
                let newer = self.dnf.lock().unwrap();
                return out(if newer.is_empty() { 0 } else { 100 }, &newer, "");
            }
            if argv[0] == "apt" {
                return out(0, "", "");
            }
            if line.starts_with("winget list ") {
                return out(0, &self.winget.lock().unwrap(), "");
            }
            if line.starts_with("winget search ") {
                return copy(&self.found.lock().unwrap());
            }
            if line.starts_with("winget error 0x8A15010C ") {
                return out(0, "0x8a15010c : X\n설치를 취소했습니다.\n", "");
            }
            if line.starts_with("winget pin list ") {
                return out(0, "구성된 핀이 없습니다.\r\n", "");
            }
            if argv[0] != "brew" {
                return out(1, "", "E: no");
            }
            if argv.get(1).is_some_and(|a| a == "vulns") {
                return copy(&self.vulns.lock().unwrap());
            }
            if self.held(cancel) {
                return out(1, "", "Error: stopped");
            }
            match argv[1].as_str() {
                "info" => copy(&self.installed.lock().unwrap()),
                "search" if argv[2] == "--cask" => copy(&self.casks.lock().unwrap()),
                "search" => copy(&self.found.lock().unwrap()),
                "list" if argv[2] == "--formula" => out(0, &self.listed.lock().unwrap(), ""),
                "list" => out(0, "", ""),
                _ => copy(&self.outdated.lock().unwrap()),
            }
        }

        fn managers(&self, _cancel: &AtomicBool) -> Result<Vec<Manager>, PackagesError> {
            self.managers.lock().unwrap().clone()
        }

        fn find_program(&self, program: &str) -> Option<PathBuf> {
            self.programs.lock().unwrap().get(program).cloned()
        }

        fn find_program_path(&self, program: &Path) -> Option<PathBuf> {
            let key = program.to_string_lossy();
            self.programs.lock().unwrap().get(key.as_ref()).cloned()
        }

        fn host(&self) -> Option<String> {
            self.host.clone()
        }

        /// A program that is nowhere: even a real launcher runs nothing.
        fn on_terminal(&self, command: &[String]) -> Option<Vec<OsString>> {
            let mut argv: Vec<OsString> = command.iter().map(OsString::from).collect();
            argv[0] = format!("/nonexistent-hdir-test/{}", command[0]).into();
            Some(argv)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::tests::{INSTALLED, OUTDATED};
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    struct Fake {
        installed: CmdOutput,
        outdated: CmdOutput,
        cancel_after_first: bool,
        asked: Mutex<Vec<String>>,
        /// What the probe of brew's last fetch answers.
        fetched: &'static str,
    }

    fn out(code: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn fake(installed: CmdOutput, outdated: CmdOutput) -> Fake {
        Fake {
            installed,
            outdated,
            cancel_after_first: false,
            asked: Mutex::default(),
            fetched: "100\n200\n",
        }
    }

    impl Runner for Fake {
        fn run(&self, argv: &[String], _l: Duration, cancel: &AtomicBool) -> CmdOutput {
            if argv[0] == "sh" {
                assert_eq!(argv.last().unwrap(), "/opt/home brew");
                return out(0, self.fetched, "");
            }
            if argv[1] == "--repository" {
                return out(0, "/opt/home brew\n", "");
            }
            self.asked.lock().unwrap().push(argv.join(" "));
            if self.cancel_after_first {
                cancel.store(true, Ordering::SeqCst);
            }
            let o = if argv[1] == "info" {
                &self.installed
            } else {
                &self.outdated
            };
            CmdOutput {
                code: o.code,
                stdout: o.stdout.clone(),
                stderr: o.stderr.clone(),
            }
        }
    }

    fn go(f: &Fake) -> Result<Listing, PackagesError> {
        fetch(f, Manager::Brew, &AtomicBool::new(false))
    }

    #[test]
    fn the_list_has_the_newer_versions_first() {
        let l = go(&fake(out(0, INSTALLED, ""), out(0, OUTDATED, ""))).unwrap();
        assert_eq!(l.packages.len(), 4);
        assert_eq!(l.packages[0].available.as_deref(), Some("1.6.6"));
        assert!(l.notes.is_empty());
    }

    #[test]
    fn brew_s_list_is_checked_only_when_outdated_was_read() {
        let go = |newer| go(&fake(out(0, INSTALLED, ""), newer)).unwrap().checked;
        assert!(go(out(0, OUTDATED, "")));
        assert!(!go(out(1, "", "Error: offline")));
        assert!(!go(out(0, "{", "")));
    }

    #[test]
    fn no_answer_about_newer_versions_keeps_the_list_and_says_so() {
        for bad in [out(1, "", "Error: offline"), out(0, "{", "")] {
            let l = go(&fake(out(0, INSTALLED, ""), bad)).unwrap();
            assert_eq!(l.packages.len(), 4);
            assert!(l.packages.iter().all(|p| p.available.is_none()));
            assert_eq!(l.notes.len(), 1);
        }
    }

    #[test]
    fn a_failed_list_is_the_reason_and_asks_nothing_more() {
        let f = fake(out(1, "", "Error: broken"), out(0, OUTDATED, ""));
        assert_eq!(go(&f), Err(PackagesError::Other("Error: broken".into())));
        assert_eq!(f.asked.lock().unwrap().len(), 1);
        let gone = fetch(&Unavailable, Manager::Brew, &AtomicBool::new(false));
        assert_eq!(gone, Err(PackagesError::Missing));
    }

    #[test]
    fn a_brew_not_fetched_for_long_is_told() {
        let notes = |fetched| {
            let mut f = fake(out(0, INSTALLED, ""), out(0, OUTDATED, ""));
            f.fetched = fetched;
            go(&f).unwrap().notes
        };
        assert!(notes("100\n200\n").is_empty());
        assert!(notes("").is_empty(), "unknown is not old");
        let old = notes("0\n777600\n");
        assert!(old.len() == 1 && old[0].contains('9'), "{old:?}");
    }

    #[test]
    fn a_newer_version_that_cannot_be_placed_is_told() {
        let two = r#"{"formulae":[{"name":"y","full_name":"a/t/y","linked_keg":"1"},
            {"name":"y","full_name":"b/t/y","linked_keg":"1"}],"casks":[]}"#;
        let newer = r#"{"formulae":[{"name":"y","current_version":"2"}],"casks":[]}"#;
        let l = go(&fake(out(0, two, ""), out(0, newer, ""))).unwrap();
        assert_eq!(l.notes.len(), 1, "{:?}", l.notes);
    }

    #[test]
    fn a_server_s_stderr_over_the_cap_is_no_lost_connection() {
        let streams = crate::testutil::FakeStreamCmd::new();
        let child = streams.child();
        // in pieces: the fake's reader is slow on one huge piece
        let piece = vec![b'w'; 64 * 1024];
        for _ in 0..=OUTPUT_CAP / piece.len() {
            child.stderr(&piece);
        }
        child.stderr(END);
        child.end(Some(255));
        let r = RemoteRunner::new(streams.session());
        let argv = words(&["brew", "list"]);
        let out = r.run(&argv, READ_TIMEOUT, &AtomicBool::new(false));
        assert_eq!(out.code, Some(255), "the program's own status");
        assert!(out.stderr.starts_with(b"www"), "the head is kept");
    }

    #[test]
    fn a_dead_session_names_what_helps() {
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let session = crate::testutil::FakeStreamCmd::new().session();
            session.set_alive(false);
            let r = RemoteRunner::new(session);
            let out = r.run(&words(&["brew"]), READ_TIMEOUT, &AtomicBool::new(false));
            let said = String::from_utf8(out.stderr).unwrap();
            assert!(said.starts_with("SSH 연결이 끊김"), "{said}");
            assert!(
                said.contains("패널") && said.contains("다시 연결"),
                "{said}"
            );
            assert!(r.lost());
        });
    }

    #[test]
    fn a_closed_window_stops_before_the_second_command() {
        let mut f = fake(out(0, INSTALLED, ""), out(0, OUTDATED, ""));
        f.cancel_after_first = true;
        let _ = go(&f);
        assert_eq!(f.asked.lock().unwrap().len(), 1);
    }

    #[cfg(unix)]
    mod local {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn program(dir: &Path, name: &str, body: &str, mode: u32) {
            let p = dir.join(name);
            let text = format!("#!/bin/sh\n{body}\n");
            if mode & 0o111 != 0 {
                crate::testutil::write_script(&p, &text);
            } else {
                std::fs::write(&p, text).unwrap();
            }
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        fn words(a: &[&str]) -> Vec<String> {
            a.iter().map(|s| s.to_string()).collect()
        }

        #[test]
        fn brew_is_run_from_the_first_folder_that_has_it_and_updates_nothing() {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            program(a.path(), "brew", "echo wrong", 0o644);
            program(
                b.path(),
                "brew",
                r#"printf '%s|' "$HOMEBREW_NO_AUTO_UPDATE" "$HOMEBREW_NO_COLOR" "$HOMEBREW_NO_ANALYTICS" "${HOMEBREW_COLOR-unset}" "$PWD" "$@""#,
                0o755,
            );
            let r = LocalRunner::with_dirs(vec![a.path().into(), b.path().into()]);
            let o = r.run(
                &words(&["brew", "info", "a b"]),
                READ_TIMEOUT,
                &AtomicBool::new(false),
            );
            assert_eq!(o.code, Some(0), "{}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(
                String::from_utf8_lossy(&o.stdout),
                "1|1|1|unset|/|info|a b|"
            );
        }

        #[test]
        fn a_program_that_is_nowhere_is_missing() {
            let d = tempfile::tempdir().unwrap();
            // a relative folder in PATH would be the panel's: never looked in
            let r = LocalRunner::with_dirs(vec![d.path().into(), ".".into(), "".into()]);
            let o = r.run(&words(&["brew"]), READ_TIMEOUT, &AtomicBool::new(false));
            assert_eq!(o.code, Some(MISSING_CODE));
        }

        #[cfg(unix)]
        #[test]
        fn find_program_path_ignores_relative_and_empty_dirs_and_returns_abs_path() {
            let d = tempfile::tempdir().unwrap();
            let tool = d.path().join("mytool-468");
            crate::testutil::write_script(&tool, "#!/bin/sh\nexit 0\n");

            // Build a relative path from current_dir() to `d.path()` without changing cwd.
            let cwd = std::env::current_dir().unwrap();
            let depth = cwd.components().count().saturating_sub(1);
            let mut rel_dir = PathBuf::new();
            for _ in 0..depth {
                rel_dir.push("..");
            }
            if let Ok(stripped) = d.path().strip_prefix("/") {
                rel_dir.push(stripped);
            }
            assert!(!rel_dir.is_absolute());
            assert!(
                rel_dir.join("mytool-468").is_file(),
                "relative path must reach the script: {rel_dir:?}"
            );

            // Relative dir alone (even though it contains the executable) MUST be ignored!
            let rel_only = LocalRunner::with_dirs(vec![rel_dir.clone(), PathBuf::new()]);
            assert_eq!(rel_only.find_program_path(Path::new("mytool-468")), None);

            // With an absolute dir alongside relative/empty ones, the absolute path is returned.
            let r = LocalRunner::with_dirs(vec![rel_dir, PathBuf::new(), d.path().into()]);
            let found = r.find_program_path(Path::new("mytool-468"));
            assert_eq!(found.as_deref(), Some(tool.as_path()));
            assert!(found.unwrap().is_absolute());
            assert_eq!(r.find_program_path(&tool).as_deref(), Some(tool.as_path()));
        }

        #[cfg(windows)]
        #[test]
        fn find_program_path_follows_pathext_and_dotted_names() {
            let d = tempfile::tempdir().unwrap();
            let cmd_file = d.path().join("mytool.cmd");
            let exe_file = d.path().join("mytool.exe");
            let py_file = d.path().join("python3.11.exe");
            std::fs::write(&cmd_file, b"@echo off\r\n").unwrap();
            std::fs::write(&exe_file, b"").unwrap();
            std::fs::write(&py_file, b"").unwrap();

            let r = LocalRunner::with_dirs(vec![".".into(), "".into(), d.path().into()]);
            // Explicit extension finds the exact file
            assert_eq!(
                r.find_program_path(Path::new("mytool.cmd")).as_deref(),
                Some(cmd_file.as_path())
            );
            // Bare name strictly follows the order in PATHEXT
            let exts = pathext_list();
            let pos_exe = exts.iter().position(|e| e == ".exe");
            let pos_cmd = exts.iter().position(|e| e == ".cmd");
            let expected = match (pos_exe, pos_cmd) {
                (Some(a), Some(b)) if a <= b => exe_file.as_path(),
                (Some(_), Some(_)) => cmd_file.as_path(),
                (Some(_), None) => exe_file.as_path(),
                (None, Some(_)) => cmd_file.as_path(),
                (None, None) => panic!("neither .exe nor .cmd in PATHEXT: {exts:?}"),
            };
            assert_eq!(
                r.find_program_path(Path::new("mytool")).as_deref(),
                Some(expected)
            );
            // Dotted name whose suffix is not in PATHEXT still appends PATHEXT
            assert_eq!(
                r.find_program_path(Path::new("python3.11")).as_deref(),
                Some(py_file.as_path())
            );
        }
    }

    mod apt_and_dnf {
        use super::*;
        use crate::packages::tests::{APT_LIST, CHECK, DPKG, RPM};

        /// Answers in turn and records what was asked.
        struct Seq {
            answers: Mutex<std::collections::VecDeque<CmdOutput>>,
            asked: Mutex<Vec<Vec<String>>>,
            cancel_at: usize,
            /// What the `sh` probes answer, and how many there were.
            probe: (i32, &'static str),
            probed: std::sync::atomic::AtomicUsize,
            /// Every name in the queued lists, as apt-mark and dnf give them.
            everything: String,
        }

        fn seq(a: Vec<CmdOutput>) -> Seq {
            // all of them were asked for, so no note is added to the others'
            let mut everything = String::new();
            for o in &a {
                for line in String::from_utf8_lossy(&o.stdout).lines() {
                    let f: Vec<&str> = line.split('\t').collect();
                    everything.extend(f.iter().filter(|w| w.len() < 80).map(|w| format!("{w}\n")));
                    if let [name, .., arch, _] = f[..] {
                        everything.push_str(&format!("{name}.{arch}\n{name}:{arch}\n"));
                    }
                }
            }
            Seq {
                everything,
                answers: Mutex::new(a.into()),
                asked: Mutex::default(),
                cancel_at: 0,
                // an index that is there and new
                probe: (0, "100\n200\nPackages\n"),
                probed: 0.into(),
            }
        }

        impl Runner for Seq {
            fn run(&self, argv: &[String], _l: Duration, cancel: &AtomicBool) -> CmdOutput {
                if argv[0] == "sh" {
                    self.probed.fetch_add(1, Ordering::SeqCst);
                    return out(self.probe.0, self.probe.1, "");
                }
                if argv[0] == "apt-mark" || argv.iter().any(|a| a == "--userinstalled") {
                    return out(0, &self.everything, "");
                }
                let mut asked = self.asked.lock().unwrap();
                asked.push(argv.to_vec());
                if asked.len() == self.cancel_at {
                    cancel.store(true, Ordering::SeqCst);
                }
                self.answers
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("one too many")
            }
        }

        fn get(f: &Seq, m: Manager) -> Result<Listing, PackagesError> {
            fetch(f, m, &AtomicBool::new(false))
        }

        fn newer(l: &Listing) -> usize {
            l.packages.iter().filter(|p| p.available.is_some()).count()
        }

        #[test]
        fn apt_s_list_has_the_newer_ones_first() {
            let f = seq(vec![out(0, DPKG, ""), out(0, APT_LIST, "WARNING: apt x")]);
            let l = get(&f, Manager::Apt).unwrap();
            assert_eq!((l.packages.len(), newer(&l)), (6, 3));
            assert!(l.packages[0].available.is_some());
            assert!(l.notes.is_empty(), "{:?}", l.notes);
        }

        #[test]
        fn dnf_s_exit_100_is_updates_and_0_is_none() {
            let check = "openssl.aarch64 1:4-1 baseos\n";
            let f = seq(vec![out(0, RPM, ""), out(100, check, "")]);
            let l = get(&f, Manager::Dnf).unwrap();
            assert_eq!((newer(&l), l.notes.len()), (1, 0));
            let f = seq(vec![out(0, RPM, ""), out(0, "", "")]);
            let l = get(&f, Manager::Dnf).unwrap();
            assert_eq!((newer(&l), l.notes.len()), (0, 0));
            assert_eq!(f.asked.lock().unwrap().len(), 2);
        }

        #[test]
        fn an_update_that_is_not_matched_leaves_a_note() {
            let f = seq(vec![out(0, RPM, ""), out(100, CHECK, "")]);
            assert_eq!(get(&f, Manager::Dnf).unwrap().notes.len(), 1);
        }

        #[test]
        fn a_repository_that_cannot_be_read_is_told_and_the_others_still_count() {
            let f = seq(vec![
                out(0, RPM, ""),
                out(1, "", "Error: Failed to download metadata for repo 'dead'"),
                out(100, "openssl.aarch64 1:4-1 baseos\n", ""),
            ]);
            let l = get(&f, Manager::Dnf).unwrap();
            assert_eq!(newer(&l), 1);
            assert!(l.notes[0].contains("'dead'"), "{:?}", l.notes);
            let asked = f.asked.lock().unwrap();
            assert_eq!(asked[1], dnf_check_args(true));
            assert_eq!(asked[2], dnf_check_args(false));
        }

        #[test]
        fn no_answer_about_newer_versions_keeps_the_list_and_tells_why() {
            let no = || out(1, "", "Error: offline");
            for (m, list, fails) in [
                (Manager::Dnf, RPM, vec![no(), no()]),
                (Manager::Apt, DPKG, vec![no()]),
            ] {
                let mut answers = vec![out(0, list, "")];
                answers.extend(fails);
                let l = get(&seq(answers), m).unwrap();
                assert!(!l.packages.is_empty());
                assert_eq!(newer(&l), 0);
                assert!(
                    l.notes.len() == 1 && l.notes[0].contains("offline"),
                    "{:?}",
                    l.notes
                );
            }
        }

        #[test]
        fn a_failed_list_asks_nothing_more_and_a_closed_window_neither() {
            for (m, list) in [(Manager::Apt, DPKG), (Manager::Dnf, RPM)] {
                let f = seq(vec![out(2, "", "E: broken")]);
                assert!(get(&f, m).is_err());
                let mut f = seq(vec![out(0, list, "")]);
                f.cancel_at = 1;
                get(&f, m).unwrap();
                assert_eq!(f.asked.lock().unwrap().len(), 1);
            }
            // between dnf's two ways of asking too
            let mut f = seq(vec![out(0, RPM, ""), out(1, "", "Error: x")]);
            f.cancel_at = 2;
            get(&f, Manager::Dnf).unwrap();
        }

        #[test]
        fn exit_100_with_nothing_to_show_for_it_is_told() {
            let only = "Obsoleting Packages\nx.noarch 1 baseos\n";
            let f = seq(vec![out(0, RPM, ""), out(100, only, "")]);
            assert_eq!(get(&f, Manager::Dnf).unwrap().notes.len(), 1);
        }

        #[test]
        fn dnf_is_asked_again_only_after_its_own_failure() {
            let gone = |code: Option<i32>, why: &str| CmdOutput {
                code,
                stdout: Vec::new(),
                stderr: why.into(),
            };
            for end in [
                gone(None, "Timed out"),
                gone(None, "Cancelled"),
                gone(None, "The SSH connection was lost"),
                gone(Some(139), "Segmentation fault"),
            ] {
                let f = seq(vec![out(0, RPM, ""), end]);
                let l = get(&f, Manager::Dnf).unwrap();
                assert_eq!(l.notes.len(), 1);
                assert_eq!(f.asked.lock().unwrap().len(), 2);
            }
            // both fail: the first reason is the one told
            let f = seq(vec![
                out(0, RPM, ""),
                out(1, "", "Error: first"),
                out(1, "", "Error: second"),
            ]);
            let l = get(&f, Manager::Dnf).unwrap();
            assert!(l.notes[0].contains("first"), "{:?}", l.notes);
        }

        #[test]
        fn a_missing_or_old_apt_index_is_told() {
            let go = |probe: &'static str| {
                let mut f = seq(vec![out(0, DPKG, ""), out(0, "Listing...\n", "")]);
                f.probe = (0, probe);
                get(&f, Manager::Apt).unwrap().notes
            };
            assert!(go("100\n200\nx_Packages\n").is_empty());
            let missing = go("100\n200\n");
            assert_eq!(missing.len(), 1, "{missing:?}");
            let old = go("0\n864000\nx_Packages\n");
            assert!(old.len() == 1 && old[0].contains("10"), "{old:?}");
        }

        #[test]
        fn an_apt_index_that_cannot_be_asked_about_is_not_a_checked_list() {
            // failed, gave no code (timed out, cancelled), or said too little
            for probe in [(127, ""), (1, "100\n200\n"), (0, ""), (0, "100\n")] {
                let mut f = seq(vec![out(0, DPKG, ""), out(0, "Listing...\n", "")]);
                f.probe = probe;
                let l = get(&f, Manager::Apt).unwrap();
                assert!(!l.checked, "{probe:?}");
                assert_eq!(l.notes.len(), 1, "{probe:?} {:?}", l.notes);
            }
            // closed before it was asked
            let mut f = seq(vec![out(0, DPKG, ""), out(0, "Listing...\n", "")]);
            f.cancel_at = 2;
            assert!(!get(&f, Manager::Apt).unwrap().checked);
        }

        #[test]
        fn a_list_says_whether_its_newer_versions_were_all_read() {
            let checked = |m, answers: Vec<CmdOutput>| get(&seq(answers), m).unwrap().checked;
            let apt = |newer| checked(Manager::Apt, vec![out(0, DPKG, ""), newer]);
            assert!(apt(out(0, "Listing...\n", "")));
            assert!(apt(out(0, APT_LIST, "")));
            assert!(!apt(out(1, "", "Error: offline")));
            assert!(!apt(out(0, "a line that is not understood\n", "")));
            let cut = format!("Listing...\n{}", "N: x\n".repeat(MAX_LINES));
            assert!(!apt(out(0, &cut, "")));
            // no index: nothing could be newer. An old one is only told
            for (probe, want) in [("100\n200\n", false), ("0\n864000\nx\n", true)] {
                let mut f = seq(vec![out(0, DPKG, ""), out(0, "Listing...\n", "")]);
                f.probe = (0, probe);
                assert_eq!(get(&f, Manager::Apt).unwrap().checked, want);
            }

            let dnf = |answers: Vec<CmdOutput>| {
                let mut all = vec![out(0, RPM, "")];
                all.extend(answers);
                checked(Manager::Dnf, all)
            };
            assert!(dnf(vec![out(0, "", "")]));
            assert!(!dnf(vec![out(1, "", "Error: a"), out(1, "", "Error: b")]));
            // a repository was left out
            assert!(!dnf(vec![out(1, "", "Error: dead"), out(0, "", "")]));
            // updates that could not be found
            assert!(!dnf(vec![out(100, "Obsoleting Packages\n", "")]));
            // closed before the question
            let mut f = seq(vec![out(0, RPM, "")]);
            f.cancel_at = 1;
            assert!(!get(&f, Manager::Dnf).unwrap().checked);
        }

        #[test]
        fn dnf_s_locks_and_excludes_are_told() {
            for (probe, notes) in [
                ("", 0),
                ("locked\n", 1),
                ("excluded\n", 1),
                ("locked\nexcluded\n", 1),
            ] {
                let mut f = seq(vec![out(0, RPM, ""), out(0, "", "")]);
                f.probe = (0, probe);
                let l = get(&f, Manager::Dnf).unwrap();
                assert_eq!(l.notes.len(), notes, "{probe} {:?}", l.notes);
                assert_eq!(l.held_back, notes > 0, "{probe}");
                assert!(l.checked);
                assert_eq!(f.probed.load(Ordering::SeqCst), 1);
            }
        }

        #[test]
        fn a_file_of_dnf_that_cannot_be_read_is_told() {
            let mut f = seq(vec![out(0, RPM, ""), out(0, "", "")]);
            f.probe = (0, "unreadable /etc/dnf/dnf.conf\n");
            let l = get(&f, Manager::Dnf).unwrap();
            assert_eq!(l.notes.len(), 1);
            assert!(l.notes[0].contains("/etc/dnf/dnf.conf"), "{:?}", l.notes);
            assert!(l.held_back);
        }

        #[test]
        fn half_done_apt_packages_are_told() {
            let list = "installed\tinstall\tdpkg\tarm64\t1\td\nunpacked\tinstall\tb\tall\t1\td\n";
            let f = seq(vec![out(0, list, ""), out(0, "Listing...\n", "")]);
            let l = get(&f, Manager::Apt).unwrap();
            assert_eq!((l.packages.len(), l.notes.len()), (2, 1));
        }

        #[test]
        fn an_apt_audit_is_clean_only_when_apt_said_its_list() {
            let listed = "Listing...\n";
            let bad = "Listing...\nman-db/noble-security 2 arm64 [upgradable from: 1]\n";
            let run = |second: CmdOutput| {
                let f = seq(vec![out(0, DPKG, ""), second]);
                audit(&f, Manager::Apt, &AtomicBool::new(false))
            };
            let clean = run(out(0, listed, "")).unwrap();
            assert!(clean.checked.is_some() && clean.complete);
            assert!(clean.rows.is_empty());
            for unsure in [
                run(out(0, "", "")).unwrap(),
                run(out(0, "?\n", "")).unwrap(),
            ] {
                assert_eq!((unsure.checked, unsure.complete), (None, false));
            }
            assert!(run(out(100, "", "E: locked")).is_err());
            assert!(run(out(0, bad, "")).unwrap().complete);
        }

        #[test]
        fn a_dnf_audit_with_no_answer_is_not_clean() {
            let run = |list: CmdOutput, mended: CmdOutput| {
                let f = seq(vec![out(0, RPM, ""), list, mended]);
                audit(&f, Manager::Dnf, &AtomicBool::new(false))
            };
            let none = || out(0, "", "");
            // the repositories know of advisories that are mended here
            for said in [
                "RLSA-2023:0340  Moderate/Sec.  bash-5.1.8-6.el9_1.aarch64\n",
                "Name                   Type     Severity  Package  Issued\n\
                 FEDORA-2026-589138efb1 security Moderate  libgcc-16.2.1-3.fc45.aarch64 2026-10-31\n",
            ] {
                let clean = run(none(), out(0, said, "")).unwrap();
                assert!(clean.rows.is_empty());
                assert!(clean.checked.is_some() && clean.complete, "{said}");
            }
            // none at all, only the heading, or a dnf that cannot say
            for mended in [
                none(),
                out(0, "Name Type Severity Package Issued\n", ""),
                out(2, "", "unrecognized arguments"),
            ] {
                let empty = run(none(), mended).unwrap();
                assert_eq!((empty.checked, empty.complete), (None, false));
            }
            assert!(run(out(1, "", "Error: no repo"), none()).is_err());
        }

        #[test]
        fn dnf_is_asked_again_only_when_it_named_nothing() {
            let bad = "RLSA-2026:1 Important/Sec. bash-5.1.8-9.el9.aarch64\n";
            for (said, asked) in [(bad, 2), ("", 3)] {
                let f = seq(vec![out(0, RPM, ""), out(0, said, ""), out(0, "", "")]);
                audit(&f, Manager::Dnf, &AtomicBool::new(false)).unwrap();
                let all = [dnf_installed_args(), dnf_advisory_args(), dnf_mended_args()];
                assert_eq!(*f.asked.lock().unwrap(), all[..asked], "{said:?}");
            }
            assert_eq!(dnf_mended_args().last().unwrap(), "--installed");
        }

        #[test]
        fn a_dnf_audit_closed_on_the_way_is_cancelled() {
            for at in [2, 3] {
                let mut f = seq(vec![out(0, RPM, ""), out(0, "", ""), out(0, "", "")]);
                f.cancel_at = at;
                let said = audit(&f, Manager::Dnf, &AtomicBool::new(false));
                assert!(said.is_err(), "{at}: {said:?}");
            }
        }

        #[test]
        fn a_closed_window_gets_no_probe() {
            let mut f = seq(vec![out(0, DPKG, ""), out(0, "Listing...\n", "")]);
            f.cancel_at = 2;
            get(&f, Manager::Apt).unwrap();
            assert_eq!(f.probed.load(Ordering::SeqCst), 0);
        }

        #[test]
        fn output_that_fills_the_cap_is_said_to_be_cut() {
            let mut big = DPKG.to_string();
            big.push_str(&"x".repeat(OUTPUT_CAP - big.len()));
            let f = seq(vec![out(0, &big, ""), out(0, "Listing...\n", "")]);
            assert_eq!(get(&f, Manager::Apt).unwrap().notes.len(), 1);
        }
    }

    /// A "server" that is `sh` here, with a `PATH` of fakes only.
    #[cfg(unix)]
    mod remote {
        use super::*;
        use crate::session::{Cmd, Stream, SystemCmd};
        use std::ffi::OsStr;
        use std::time::Instant;

        struct Sh {
            dir: tempfile::TempDir,
            /// ssh's own end instead of running anything.
            dropped: bool,
            streams: std::sync::atomic::AtomicUsize,
            /// The server's `PATH` when it is not the fakes' folder.
            path: Mutex<Option<String>>,
        }

        impl Sh {
            fn program(&self, sub: &str, name: &str, body: &str) {
                let d = self.dir.path().join(sub);
                std::fs::create_dir_all(&d).unwrap();
                crate::testutil::write_script(&d.join(name), &format!("#!/bin/sh\n{body}\n"));
            }
        }

        impl Cmd for Sh {
            fn run(&self, _a: &[OsString]) -> CmdOutput {
                unreachable!("everything is a stream")
            }
            fn run_interactive(&self, _a: &[OsString]) -> CmdOutput {
                unreachable!()
            }
            fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
                self.streams.fetch_add(1, Ordering::SeqCst);
                let remote = if self.dropped {
                    OsString::from("echo 'ssh: connect to host web: refused' >&2; exit 255")
                } else {
                    argv.last().unwrap().clone()
                };
                let mut path = OsString::from("PATH=");
                match &*self.path.lock().unwrap() {
                    Some(p) => path.push(p),
                    None => path.push(self.dir.path().join("bin")),
                }
                let mut full: Vec<OsString> = ["/usr/bin/env", "-i"].map(OsString::from).into();
                full.push(path);
                full.extend([OsStr::new("/bin/sh"), OsStr::new("-c")].map(OsString::from));
                full.push(remote);
                SystemCmd.spawn_stream(&full)
            }
        }

        fn server(programs: &[&str], dropped: bool) -> (Arc<Sh>, RemoteRunner) {
            let sh = Sh {
                dir: tempfile::tempdir().unwrap(),
                dropped,
                streams: 0.into(),
                path: Mutex::default(),
            };
            sh.program("bin", "uname", "echo Linux");
            std::os::unix::fs::symlink("/bin/sh", sh.dir.path().join("bin/sh")).unwrap();
            for p in programs {
                sh.program("bin", p, "exit 0");
            }
            let sh = Arc::new(sh);
            let session = RemoteSession::new(
                "web".into(),
                crate::remote::SshTarget {
                    host: "web".into(),
                    port: None,
                    control_path: Default::default(),
                },
                crate::remote::RemoteOs::Linux,
                crate::remote::ScpMode::Sftp,
                sh.clone(),
            );
            let mut r = RemoteRunner::new(Arc::new(session));
            // never the Homebrew of this computer
            let brew = sh.dir.path().join("brew 한 'x'/bin");
            r.brew_dirs = vec![brew.to_str().unwrap().into()];
            (sh, r)
        }

        fn words(a: &[&str]) -> Vec<String> {
            a.iter().map(|s| s.to_string()).collect()
        }

        fn run(r: &RemoteRunner, argv: &[&str]) -> CmdOutput {
            r.run(&words(argv), READ_TIMEOUT, &AtomicBool::new(false))
        }

        #[test]
        fn every_word_reaches_the_server_as_it_is_in_a_plain_locale() {
            let (sh, r) = server(&[], false);
            sh.program(
                "bin",
                "rpm",
                r#"printf '%s|' "$LC_ALL" "$HOMEBREW_NO_AUTO_UPDATE" "$HOMEBREW_NO_ANALYTICS" "$PWD" "$@""#,
            );
            let odd = ["rpm", "a b", "it's", "$(x);|&", "한글\n", "%{NAME}\\t", "*"];
            let o = run(&r, &odd);
            assert_eq!(o.code, Some(0), "{}", String::from_utf8_lossy(&o.stderr));
            let want = format!("C|1|1|/|{}|", odd[1..].join("|"));
            assert_eq!(String::from_utf8_lossy(&o.stdout), want);
            assert_eq!(r.host().as_deref(), Some("web"));
        }

        #[test]
        fn the_exit_status_is_the_program_s_and_a_missing_one_is_127() {
            let (sh, r) = server(&[], false);
            sh.program("bin", "dnf", "exit 100");
            assert_eq!(run(&r, &["dnf"]).code, Some(100));
            assert_eq!(run(&r, &["rpm"]).code, Some(MISSING_CODE));
        }

        #[test]
        fn brew_is_found_where_homebrew_is_when_path_lacks_it() {
            let (sh, r) = server(&["apt-get", "dpkg-query"], false);
            sh.program("brew 한 'x'/bin", "brew", "echo here");
            assert_eq!(run(&r, &["brew"]).stdout, b"here\n");
            let found = r.managers(&AtomicBool::new(false)).unwrap();
            assert_eq!(found, [Manager::Apt, Manager::Brew]);
        }

        #[test]
        fn the_managers_are_found_in_one_round_trip() {
            let (sh, r) = server(&["dnf", "rpm", "apt-get", "brew"], false);
            let found = r.managers(&AtomicBool::new(false)).unwrap();
            assert_eq!(found, [Manager::Dnf, Manager::Brew]);
            assert_eq!(sh.streams.load(Ordering::SeqCst), 1);
            let (sh, r) = server(&["brew", "dnf", "rpm"], false);
            sh.program("bin", "uname", "echo Darwin");
            let found = r.managers(&AtomicBool::new(false)).unwrap();
            assert_eq!(found, [Manager::Brew, Manager::Dnf]);
            let (_sh, r) = server(&[], false);
            assert_eq!(r.managers(&AtomicBool::new(false)), Ok(vec![]));
        }

        #[test]
        fn only_absolute_folders_of_the_server_s_path_are_looked_in() {
            let (sh, mut r) = server(&[], false);
            sh.program("rel", "rpm", "echo wrong");
            // relative, and there from `/` where the script runs
            let rel = sh.dir.path().join("rel");
            let rel = rel.to_str().unwrap().trim_start_matches('/').to_string();
            r.brew_dirs = vec!["/nonexistent".into()];
            let mut path = format!("{rel}:.::");
            path.push_str(sh.dir.path().join("bin").to_str().unwrap());
            *sh.path.lock().unwrap() = Some(path);
            assert_eq!(run(&r, &["rpm"]).code, Some(MISSING_CODE));
            assert_eq!(run(&r, &["uname"]).stdout, b"Linux\n", "the rest stays");
        }

        #[test]
        fn the_program_s_own_255_or_signal_is_no_lost_connection() {
            let (sh, r) = server(&[], false);
            sh.program("bin", "dnf", "echo 'Error: own' >&2; exit 255");
            let o = run(&r, &["dnf"]);
            assert_eq!(
                (o.code, o.stderr.as_slice()),
                (Some(255), &b"Error: own\n"[..])
            );
            sh.program("bin", "rpm", "printf oops >&2; kill -9 $$");
            let o = run(&r, &["rpm"]);
            assert_eq!(o.code, Some(137));
            assert!(String::from_utf8_lossy(&o.stderr).starts_with("oops"));
        }

        #[test]
        fn a_dropped_connection_says_so_and_is_not_no_manager() {
            let (_sh, r) = server(&["dnf", "rpm"], true);
            let said = |e: PackagesError| match e {
                PackagesError::Other(m) => assert!(m.contains("refused"), "{m}"),
                other => panic!("{other:?}"),
            };
            said(r.managers(&AtomicBool::new(false)).unwrap_err());
            said(fetch(&r, Manager::Dnf, &AtomicBool::new(false)).unwrap_err());
        }

        #[test]
        fn cancel_ends_the_program_on_the_server() {
            let (sh, r) = server(&[], false);
            let pid = sh.dir.path().join("pid");
            // no program of the fake PATH: the shell waits on a builtin
            sh.program(
                "bin",
                "dnf",
                &format!("echo $$ > '{}'; while :; do :; done", pid.display()),
            );
            let cancel = Arc::new(AtomicBool::new(false));
            let (c, p) = (Arc::clone(&cancel), pid.clone());
            let watch = std::thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(10);
                while std::fs::read_to_string(&p).map_or(true, |s| !s.ends_with('\n')) {
                    assert!(Instant::now() < until, "never started");
                    std::thread::sleep(Duration::from_millis(5));
                }
                c.store(true, Ordering::SeqCst);
            });
            let o = r.run(&words(&["dnf"]), READ_TIMEOUT, &cancel);
            watch.join().unwrap();
            assert_eq!(o.code, None);
            let id: i32 = std::fs::read_to_string(&pid)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            // SAFETY: signal 0 only asks whether the process is there
            // a container without an init keeps the dead one as a zombie
            let zombie = || {
                std::fs::read_to_string(format!("/proc/{id}/stat"))
                    .is_ok_and(|s| s.contains(") Z "))
            };
            while unsafe { libc::kill(id, 0) } == 0 && !zombie() {
                assert!(Instant::now() < until, "still running");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        #[test]
        fn a_slow_server_times_out() {
            let (sh, r) = server(&[], false);
            sh.program("bin", "dnf", "read x; while :; do :; done");
            let o = r.run(
                &words(&["dnf"]),
                Duration::from_millis(200),
                &AtomicBool::new(false),
            );
            assert_eq!(o.code, None);
            assert_eq!(o.stderr, crate::session::timeout_msg().as_bytes());
        }
    }

    #[cfg(unix)]
    mod local_apt {
        use super::*;

        fn folder(programs: &[&str]) -> tempfile::TempDir {
            let d = tempfile::tempdir().unwrap();
            for name in programs {
                let p = d.path().join(name);
                crate::testutil::write_script(&p, "#!/bin/sh\nprintf '%s' \"$LC_ALL\"\n");
            }
            d
        }

        #[test]
        fn apt_and_dnf_are_read_in_a_plain_locale() {
            let d = folder(&["apt", "dpkg-query", "dnf", "rpm"]);
            let r = LocalRunner::with_dirs(vec![d.path().into()]);
            for p in ["apt", "dpkg-query", "dnf", "rpm"] {
                let o = r.run(&[p.to_string()], READ_TIMEOUT, &AtomicBool::new(false));
                assert_eq!(o.stdout, b"C", "{p}");
            }
        }

        #[test]
        fn the_managers_here_are_found_in_the_folders() {
            let d = folder(&["apt-get", "dpkg-query", "rpm"]);
            let r = LocalRunner::with_dirs(vec![d.path().into()]);
            assert_eq!(r.managers(&AtomicBool::new(false)), Ok(vec![Manager::Apt]));
        }
    }

    /// The real ones, read only: `cargo test --lib packages -- --ignored`.
    /// `dnf` asks its repositories, over the network.
    #[test]
    #[ignore = "asks the package managers of this computer; dnf uses the network"]
    fn the_real_managers_are_read() {
        let r = LocalRunner::system();
        let no = AtomicBool::new(false);
        for m in r.managers(&no).unwrap() {
            let l = fetch(&r, m, &no).unwrap();
            assert!(!l.packages.is_empty());
            let newer = l.packages.iter().filter(|p| p.available.is_some()).count();
            println!(
                "{}: {} packages, {newer} newer, {:?}",
                m.name(),
                l.packages.len(),
                l.notes
            );
        }
    }

    /// The real one, read only: `cargo test --lib packages -- --ignored`.
    #[test]
    #[ignore = "asks the Homebrew of this computer"]
    fn the_real_brew_is_read() {
        let l = fetch(
            &LocalRunner::system(),
            Manager::Brew,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!l.packages.is_empty());
        let odd: Vec<_> = l.packages.iter().filter(|p| !p.usable).collect();
        assert!(odd.is_empty(), "{odd:?}");
        let newer = l.packages.iter().filter(|p| p.available.is_some()).count();
        println!(
            "{} packages, {newer} newer, {:?}",
            l.packages.len(),
            l.notes
        );
    }

    #[test]
    #[ignore = "searches with the Homebrew of this computer"]
    fn the_real_brew_is_searched() {
        for text in ["ripgrep", "-x", "/x/", "g++", "lazy janitor", "한글", "a"] {
            let r = search(
                &LocalRunner::system(),
                Manager::Brew,
                text,
                &AtomicBool::new(false),
            )
            .unwrap();
            let first: Vec<_> = r
                .found
                .iter()
                .take(3)
                .map(|f| (&f.id, f.installed))
                .collect();
            println!("[{text}] {} {first:?} {:?}", r.found.len(), r.notes);
            assert!(r.found.iter().all(|f| f.usable), "{text}");
        }
    }

    /// Answers each command by what its words hold; a command not expected
    /// is a failure of the test.
    struct Script(Vec<(&'static str, CmdOutput)>, Mutex<Vec<String>>);

    impl Script {
        fn new(answers: Vec<(&'static str, CmdOutput)>) -> Self {
            Script(answers, Mutex::default())
        }
        fn asked(&self) -> Vec<String> {
            self.1.lock().unwrap().clone()
        }
    }

    impl Runner for Script {
        fn run(&self, argv: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
            let line = argv.join(" ");
            self.1.lock().unwrap().push(line.clone());
            let found = self.0.iter().find(|(k, _)| line.contains(k));
            let (_, o) = found.unwrap_or_else(|| panic!("unexpected: {line}"));
            CmdOutput {
                code: o.code,
                stdout: o.stdout.clone(),
                stderr: o.stderr.clone(),
            }
        }
    }

    const NONE: &str = "Error: No formulae or casks found for \"x\".\n";

    fn look(r: &dyn Runner, m: Manager, text: &str) -> Result<Results, PackagesError> {
        search(r, m, text, &AtomicBool::new(false))
    }

    #[test]
    fn a_search_of_brew_finds_formulae_and_casks_and_what_is_installed() {
        let r = Script::new(vec![
            ("search --formula", out(0, "rip\nripgrep\n", "")),
            ("search --cask", out(1, "", NONE)),
            ("list --formula", out(0, "ripgrep\n", "")),
            ("list --cask", out(0, "", "")),
        ]);
        let got = look(&r, Manager::Brew, "rip").unwrap();
        let seen: Vec<_> = got
            .found
            .iter()
            .map(|f| (f.id.as_str(), f.installed))
            .collect();
        assert_eq!(seen, [("rip", false), ("ripgrep", true)]);
        assert!(got.notes.is_empty());
    }

    #[test]
    fn no_match_is_an_empty_list_and_a_failure_is_told() {
        let none = Script::new(vec![("search", out(1, "", NONE))]);
        assert_eq!(look(&none, Manager::Brew, "x"), Ok(Results::default()));
        assert_eq!(none.asked().len(), 2, "nothing to mark, nothing listed");
        let dnf = Script::new(vec![("search", out(1, "", "No matches found.\n"))]);
        assert_eq!(look(&dnf, Manager::Dnf, "x"), Ok(Results::default()));
        for m in [Manager::Brew, Manager::Apt, Manager::Dnf] {
            let bad = Script::new(vec![("search", out(1, "", "Error: offline"))]);
            let want = Err(PackagesError::Other("Error: offline".into()));
            assert_eq!(look(&bad, m, "x"), want);
            assert_eq!(look(&Unavailable, m, "x"), Err(PackagesError::Missing));
        }
    }

    mod winget {
        use super::*;
        use crate::packages_winget::tests::{KO, made};

        const NO_PINS: &str = "구성된 핀이 없습니다.\r\n";
        const ROWS: [&[&str]; 3] = [
            &["가나 도구", "Made.Tool", "< 1.0", "1.1"],
            &["Other", "Made.Other", "2", ""],
            &["hdir", "hunchulchoi.hdir", "0.1.21", "0.1.22"],
        ];

        fn get(list: CmdOutput, pins: CmdOutput) -> Result<Listing, PackagesError> {
            let r = Script::new(vec![("winget list ", list), ("winget pin list ", pins)]);
            fetch(&r, Manager::Winget, &AtomicBool::new(false))
        }

        #[test]
        fn the_list_has_the_newer_versions_first_and_the_pins() {
            let header = ["이름", "장치 ID", "버전", "원본"];
            let pins = made(&header, &[&["Other", "Made.Other", "2", "winget"]]);
            let l = get(out(0, &made(&KO, &ROWS), ""), out(0, &pins, "")).unwrap();
            let seen: Vec<_> = l
                .packages
                .iter()
                .map(|p| (p.id.as_str(), p.available.as_deref(), p.pinned))
                .collect();
            let want = [
                ("hunchulchoi.hdir", Some("0.1.22"), false),
                ("Made.Tool", Some("1.1"), false),
                ("Made.Other", None, true),
            ];
            assert_eq!(seen, want);
            assert!(l.checked && l.notes.is_empty(), "{:?}", l.notes);
        }

        #[test]
        fn what_was_not_understood_is_told() {
            let table = format!("{}?\r\n", made(&KO, &ROWS));
            let l = get(out(0, &table, ""), out(0, NO_PINS, "")).unwrap();
            assert_eq!((l.packages.len(), l.checked, l.notes.len()), (3, false, 1));
            let l = get(out(0, &made(&KO, &ROWS), ""), out(-1, "no", "")).unwrap();
            assert_eq!((l.checked, l.notes.len()), (true, 1), "only the pins");
            assert!(l.pins_unread);
            assert!(l.notes[0].contains("no (0xFFFFFFFF)"), "{:?}", l.notes);
            let nothing = out(NOTHING_FOUND, "없음\r\n", "");
            let l = get(nothing, out(0, NO_PINS, "")).unwrap();
            assert!(l.packages.is_empty() && l.checked);
            let odd = get(out(0, "?", ""), out(0, NO_PINS, ""));
            assert_eq!(odd, Err(PackagesError::Unreadable));
            let bad = get(out(-1978335214, "원본 없음\r\n", ""), out(0, NO_PINS, ""));
            let said = bad.unwrap_err().message();
            assert_eq!(said, "원본 없음 (0x8A150012)");
        }

        #[test]
        fn a_search_marks_the_installed() {
            let header = ["이름", "장치 ID", "버전", "일치"];
            let rows: [&[&str]; 2] = [
                &["Tool two", "Made.Two", "1", "Tag: tool"],
                &["Tool", "Made.Tool", "1.1", ""],
            ];
            let r = Script::new(vec![
                (
                    "winget search --query=to ol ",
                    out(0, &made(&header, &rows), ""),
                ),
                ("winget list ", out(0, &made(&KO, &ROWS), "")),
            ]);
            let got = look(&r, Manager::Winget, " to  ol ").unwrap();
            let seen: Vec<_> = got
                .found
                .iter()
                .map(|f| (f.id.as_str(), f.installed))
                .collect();
            assert_eq!(seen, [("Made.Tool", true), ("Made.Two", false)]);
            assert!(got.notes.is_empty() && !got.installed_unknown);
        }

        #[test]
        fn a_search_without_a_match_is_empty_and_a_failure_is_told() {
            let go = |code, said| {
                let r = Script::new(vec![("winget search ", out(code, said, ""))]);
                look(&r, Manager::Winget, "x")
            };
            assert_eq!(go(NOTHING_FOUND, "없음\r\n"), Ok(Results::default()));
            assert_eq!(go(0, "?"), Err(PackagesError::Unreadable));
            assert!(
                go(-1978335214, "안 됨\r\n")
                    .unwrap_err()
                    .message()
                    .contains("안 됨")
            );
            let gone = look(&Unavailable, Manager::Winget, "x");
            assert_eq!(gone, Err(PackagesError::Missing));
        }

        /// The commands of hdir with the real winget: a small package is
        /// installed, upgraded, pinned and removed. Only on a runner that is
        /// thrown away (`.github/workflows/winget.yml`), never on a computer
        /// of a person: `--ignored` alone does nothing.
        #[cfg(windows)]
        #[test]
        #[ignore = "changes the packages of this computer: only on a hosted runner"]
        fn for_real_winget_installs_upgrades_and_removes() {
            use crate::launcher::Launcher;
            use crate::packages_change::commands;

            const ID: &str = "sharkdp.fd";
            const OLD: &str = "10.4.2";
            let is = |k: &str, v: &str| std::env::var(k).is_ok_and(|x| x == v);
            if !is("HDIR_TRY_WINGET", "1") {
                println!("skipped: not asked for");
                return;
            }
            // (a trial that is asked for and does nothing is no success)
            assert!(is("RUNNER_ENVIRONMENT", "github-hosted"), "not here");
            let r = LocalRunner::system();
            let no = AtomicBool::new(false);
            let found = r.managers(&no).unwrap();
            assert_eq!(found.first(), Some(&Manager::Winget));
            let winget = |words: &[String]| {
                println!("\n$ {}", words.join(" "));
                let argv = r.terminal_argv(words);
                crate::launcher::SystemLauncher.run_shell(&argv, &std::env::temp_dir())
            };
            let look = |when: &str| {
                let raw = r.run(&packages_winget::list_args(), WINGET_TIMEOUT, &no);
                println!("\n== {when}\n{}", String::from_utf8_lossy(&raw.stdout));
                let l = fetch(&r, Manager::Winget, &no).unwrap();
                println!("{} packages, {:?}", l.packages.len(), l.notes);
                assert!(l.checked && l.notes.is_empty(), "{:?}", l.notes);
                let mut ours = l.packages.iter().filter(|p| p.id == ID);
                let one = ours.next().cloned();
                assert!(ours.next().is_none(), "one row of it");
                (one, l)
            };
            let found = || {
                let got = search(&r, Manager::Winget, "fd", &no).unwrap();
                got.found.into_iter().find(|f| f.id == ID).unwrap()
            };
            let go = |change: &Change, more: &[&str]| {
                let steps = commands(Manager::Winget, change, None).unwrap();
                assert_eq!(steps.commands.len(), 1, "{:?}", steps.commands);
                let mut words = steps.commands[0].clone();
                words.extend(more.iter().map(|w| w.to_string()));
                assert_eq!(winget(&words), Ok(0));
            };
            let package = |f: Found| Package {
                name: f.name,
                id: f.id,
                kind: f.kind,
                installed: String::new(),
                available: None,
                description: String::new(),
                pinned: false,
                usable: f.usable,
                versions_of_id: 1,
                requested: true,
            };

            assert_eq!(look("before").0, None);
            let new = found();
            assert!(!new.installed && new.usable);
            let new = package(new);
            go(&Change::Install(vec![new.clone()]), &["--version", OLD]);

            let (old, list) = look("an old one is installed");
            let old = old.unwrap();
            assert_eq!(old.installed, OLD);
            let newest = old.available.clone().unwrap();
            assert!(found().installed);

            // what is pinned is known, and left out of an upgrade of all
            let pin = |verb: &str| {
                let words = [
                    "winget", "pin", verb, "--id", ID, "--exact", "--source", "winget",
                ];
                assert_eq!(winget(&words.map(String::from)), Ok(0));
                let raw = r.run(&packages_winget::pins_args(), READ_TIMEOUT, &no);
                println!("{}", String::from_utf8_lossy(&raw.stdout));
            };
            pin("add");
            let (pinned, all) = look("pinned");
            assert!(pinned.unwrap().pinned);
            let steps = commands(Manager::Winget, &Change::UpgradeAll(all), None).unwrap();
            assert_eq!(steps.pinned, [ID]);
            pin("remove");
            assert!(!list.packages.iter().any(|p| p.pinned));

            // of all, only this one: the others are the image's
            let only = Listing {
                packages: vec![old],
                ..list
            };
            go(&Change::UpgradeAll(only), &[]);
            let now = look("upgraded").0.unwrap();
            assert_eq!((&now.installed, &now.available), (&newest, &None));

            // nothing newer: winget fails, and says why
            let again = commands(Manager::Winget, &Change::Upgrade(vec![now.clone()]), None);
            let code = winget(&again.unwrap().commands[0]).unwrap();
            let why = winget_error(&r, code);
            println!("{code:#X}: {why:?}");
            assert!(code < 0 && why.is_some());

            go(&Change::Remove(vec![now]), &[]);
            assert_eq!(look("removed").0, None);
            go(&Change::Refresh, &[]);
            go(&Change::Install(vec![new]), &[]);
            assert_eq!(look("the newest").0.unwrap().installed, newest);
        }

        /// On Windows it is the only one, and it is a file with `.exe`.
        #[cfg(windows)]
        #[test]
        fn it_is_there_when_its_program_is() {
            let d = tempfile::tempdir().unwrap();
            let r = LocalRunner::with_dirs(vec![d.path().into()]);
            let no = AtomicBool::new(false);
            assert_eq!(r.managers(&no), Ok(vec![]));
            std::fs::write(d.path().join("winget.exe"), "").unwrap();
            assert_eq!(r.managers(&no), Ok(vec![Manager::Winget]));
            let argv = r.terminal_argv(&["winget".into(), "list".into()]);
            assert_eq!(argv[0], d.path().join("winget.exe"));
        }
    }

    #[test]
    fn an_empty_text_runs_nothing() {
        let r = Script::new(vec![]);
        assert_eq!(look(&r, Manager::Apt, "  "), Ok(Results::default()));
        assert!(r.asked().is_empty());
    }

    #[test]
    fn apt_and_dnf_mark_the_installed_from_their_own_databases() {
        let apt = Script::new(vec![
            ("apt-cache", out(0, "tree - viewer\nzsh - shell\n", "")),
            (
                "dpkg-query",
                out(
                    0,
                    "installed\tinstall\tdpkg\tarm64\t1\td\ninstalled\tinstall\ttree\tarm64\t2\tt\n",
                    "",
                ),
            ),
        ]);
        let got = look(&apt, Manager::Apt, "tree").unwrap();
        assert!(got.found[0].installed && !got.found[1].installed);
        let dnf = Script::new(vec![
            ("dnf -q search", out(0, "tree.aarch64 : v\n", "")),
            ("rpm -qa", out(0, "tree\t(none)\t1\t2\taarch64\ts\n", "")),
        ]);
        assert!(look(&dnf, Manager::Dnf, "tree").unwrap().found[0].installed);
    }

    #[test]
    fn a_search_of_apt_marks_what_is_installed_only_for_another_architecture() {
        let r = Script::new(vec![
            ("apt-cache", out(0, "libwine - library\n", "")),
            (
                "dpkg-query",
                out(
                    0,
                    "installed\tinstall\tdpkg\tarm64\t1\td\ninstalled\tinstall\tlibwine\ti386\t9\tw\n",
                    "",
                ),
            ),
        ]);
        let found = &look(&r, Manager::Apt, "wine").unwrap().found[0];
        assert!(!found.installed);
        assert_eq!(found.other_arch.as_deref(), Some("i386"));
    }

    #[test]
    fn not_knowing_what_is_installed_is_told() {
        let r = Script::new(vec![
            ("apt-cache", out(0, "tree - viewer\n", "")),
            ("dpkg-query", out(2, "", "broken")),
        ]);
        let got = look(&r, Manager::Apt, "tree").unwrap();
        assert_eq!(got.found.len(), 1);
        assert_eq!(got.notes.len(), 1);
        assert!(got.installed_unknown, "not the same as not installed");
    }

    #[test]
    fn an_installed_list_that_was_cut_leaves_the_rest_unknown() {
        let long = format!("a\n{}", "x\n".repeat(OUTPUT_CAP / 2));
        let r = Script::new(vec![
            ("search --formula", out(0, "a\nb\n", "")),
            ("search --cask", out(1, "", NONE)),
            ("list --formula", out(0, &long, "")),
            ("list --cask", out(0, "", "")),
        ]);
        let got = look(&r, Manager::Brew, "a").unwrap();
        assert!(got.installed_unknown);
        assert!(got.found[0].installed, "what was read is known");
        assert_eq!(got.notes.len(), 1);
    }

    #[test]
    fn a_cancelled_search_asks_nothing_more() {
        let r = Script::new(vec![("search", out(0, "a\n", ""))]);
        let cancel = AtomicBool::new(true);
        assert!(search(&r, Manager::Brew, "a", &cancel).is_err());
        assert!(r.asked().is_empty());
    }

    #[test]
    fn who_runs_the_commands_is_asked_with_id() {
        for (answer, want) in [
            (out(0, "0\n", ""), Some(true)),
            (out(0, "1000\n", ""), Some(false)),
            (out(1, "", "no"), None),
        ] {
            let r = Script::new(vec![("id -u", answer)]);
            assert_eq!(root_of(&r, &AtomicBool::new(false)), want);
        }
    }

    #[test]
    fn a_server_s_change_goes_over_ssh_t_with_every_word_quoted() {
        let target = crate::remote::SshTarget {
            host: "web".into(),
            port: Some(2222),
            control_path: "/c/cm".into(),
        };
        let command: Vec<String> = ["sudo", "dnf", "remove", "--", "it's $(x) 한글"]
            .map(String::from)
            .into();
        let argv = server_argv(&target, &command);
        assert_eq!(argv[0], "ssh");
        assert!(argv.iter().any(|a| a == "-t"));
        assert!(!argv.iter().any(|a| a == "BatchMode=yes"), "sudo may ask");
        let last = argv.last().unwrap().to_string_lossy().into_owned();
        let script = crate::remote::login_unwrap(last.as_bytes()).unwrap();
        let script = String::from_utf8(script).unwrap();
        assert!(script.starts_with("cd -- '.'"), "the home folder: {script}");
        assert!(
            script.contains(r"'sudo' 'dnf' 'remove' '--' 'it'\''s $(x) 한글'"),
            "{script}"
        );
        assert!(script.contains("/home/linuxbrew/.linuxbrew/bin"));
        // the person's language for the manager's questions
        assert!(!script.contains("LC_ALL"));
    }

    #[cfg(unix)]
    #[test]
    fn a_server_s_change_runs_the_words_as_they_are() {
        let target = crate::remote::SshTarget {
            host: "web".into(),
            port: None,
            control_path: "/c/cm".into(),
        };
        let words = [
            "printf",
            "[%s]",
            "a b",
            "it's",
            "$(echo no)",
            "\"q\"",
            "한글",
        ];
        let argv = server_argv(&target, &words.map(String::from));
        // what ssh would hand to the login shell
        let done = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(argv.last().unwrap())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&done.stdout),
            "[a b][it's][$(echo no)][\"q\"][한글]"
        );
    }

    fn removal(id: &str) -> Change {
        Change::Remove(vec![Package {
            name: id.into(),
            id: id.into(),
            kind: Kind::System,
            installed: "1".into(),
            available: None,
            description: String::new(),
            pinned: false,
            usable: true,
            versions_of_id: 1,
            requested: true,
        }])
    }

    fn dry(r: &dyn Runner, m: Manager, ch: &Change) -> Result<AlsoRemoved, Refused> {
        preview(r, m, ch, &AtomicBool::new(false))
    }

    const SIM: &str =
        "0 upgraded, 0 newly installed, 2 to remove and 0 not upgraded.\nRemv b [1]\nRemv a [1]\n";

    #[test]
    fn a_preview_names_what_else_goes() {
        let r = Script::new(vec![("apt-get -s", out(0, SIM, ""))]);
        let got = dry(&r, Manager::Apt, &removal("a"));
        assert_eq!(got, Ok(AlsoRemoved::Names(vec!["b".into()])));
        assert!(!r.asked()[0].contains("sudo"));
        // dnf says no to its own question and ends with 1
        let table = "Removing:\n a noarch 1 r 1 k\nTransaction Summary\nRemove  1 Package\n";
        let r = Script::new(vec![("dnf remove", out(1, table, "Operation aborted."))]);
        let got = dry(&r, Manager::Dnf, &removal("a.noarch"));
        assert_eq!(got, Ok(AlsoRemoved::Names(vec![])));
    }

    #[test]
    fn a_preview_that_removes_hdir_is_refused() {
        let sim = SIM.replace("Remv b", "Remv hdir");
        let r = Script::new(vec![("apt-get -s", out(0, &sim, ""))]);
        assert_eq!(
            dry(&r, Manager::Apt, &removal("a")),
            Err(Refused::Hdir("hdir".into()))
        );
    }

    #[test]
    fn a_preview_that_fails_is_not_nothing_else() {
        let root = "Error: This command has to be run with superuser privileges.";
        for answer in [
            out(1, "", root),
            out(100, SIM, "E: broken"),
            out(0, "what is this", ""),
        ] {
            let m = if answer.code == Some(1) {
                Manager::Dnf
            } else {
                Manager::Apt
            };
            let r = Script::new(vec![(" ", answer)]);
            let got = dry(&r, m, &removal("a.noarch"));
            assert!(
                matches!(got, Ok(AlsoRemoved::Unknown(ref w)) if !w.is_empty()),
                "{got:?}"
            );
        }
        let gone = dry(&Unavailable, Manager::Apt, &removal("a"));
        assert!(matches!(gone, Ok(AlsoRemoved::Unknown(_))), "{gone:?}");
        let why =
            "Error: Refusing to uninstall /c/a\nbecause it is required by b, which is installed.\n";
        let r = Script::new(vec![("brew uninstall --dry-run", out(1, "", why))]);
        let mut ch = removal("a");
        if let Change::Remove(list) = &mut ch {
            list[0].kind = Kind::Formula;
        }
        let got = dry(&r, Manager::Brew, &ch);
        assert!(
            matches!(got, Ok(AlsoRemoved::Unknown(ref w)) if w.contains("required by b")),
            "{got:?}"
        );
    }

    #[test]
    fn a_reason_that_ends_in_a_colon_goes_on_to_the_next_line() {
        for said in [
            "Error: \n Problem: protected: dnf\n",
            "Failed to resolve the transaction:\nProblem 1: protected: dnf\n",
        ] {
            let r = Script::new(vec![("dnf remove", out(1, "", said))]);
            let got = dry(&r, Manager::Dnf, &removal("a.noarch"));
            assert!(
                matches!(got, Ok(AlsoRemoved::Unknown(ref w)) if w.contains("protected: dnf")),
                "{got:?}"
            );
        }
    }

    #[test]
    fn a_change_without_a_dry_run_is_not_asked() {
        let r = Script::new(vec![]);
        let got = dry(&r, Manager::Dnf, &Change::Refresh);
        assert_eq!(got, Ok(AlsoRemoved::NotAsked));
        assert!(r.asked().is_empty());
    }

    #[test]
    fn output_that_reached_the_cap_is_told() {
        let mut big = "tree - viewer\n".to_string();
        big.push_str(&"x".repeat(OUTPUT_CAP - big.len()));
        let r = Script::new(vec![
            ("apt-cache", out(0, &big, "")),
            (
                "dpkg-query",
                out(0, "installed\tinstall\tdpkg\ta\t1\td\n", ""),
            ),
        ]);
        assert_eq!(look(&r, Manager::Apt, "tree").unwrap().notes.len(), 1);
    }

    #[test]
    fn a_text_not_searched_for_is_not_no_match() {
        let r = Script::new(vec![]);
        let got = look(&r, Manager::Brew, "한글").unwrap();
        assert!(got.found.is_empty());
        assert_eq!(got.notes.len(), 1);
        assert!(r.asked().is_empty());
    }

    #[test]
    fn dnf_may_say_no_match_on_either_stream() {
        for answer in [
            out(1, "No matches found.\n", ""),
            out(1, "", "No matches found.\n"),
        ] {
            let r = Script::new(vec![("search", answer)]);
            assert_eq!(look(&r, Manager::Dnf, "x"), Ok(Results::default()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_terminal_gets_the_program_s_full_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let brew = dir.path().join("brew");
        std::fs::write(&brew, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&brew, std::fs::Permissions::from_mode(0o755)).unwrap();
        let local = LocalRunner::with_dirs(vec!["rel".into(), dir.path().into()]);
        let command: Vec<String> = ["brew", "update"].map(String::from).into();
        assert_eq!(
            local.terminal_argv(&command),
            [brew.into_os_string(), "update".into()]
        );
        // not found: as it is, for the terminal to say so
        let other: Vec<String> = ["sudo", "apt-get"].map(String::from).into();
        assert_eq!(local.terminal_argv(&other), ["sudo", "apt-get"]);
    }

    #[test]
    fn apt_and_dnf_are_asked_what_was_asked_for() {
        use super::fake::Fake;
        let none = AtomicBool::new(false);
        let apt = Fake::brew(&[], &[]);
        *apt.apt.lock().unwrap() = "installed\tinstall\tdpkg\tamd64\t1\td\n\
                                    installed\tinstall\tvim\tamd64\t9\te\n"
            .into();
        let rpm = Fake::brew(&[], &[]);
        *rpm.rpm.lock().unwrap() = "dpkg\t0\t1\t1\tx86_64\td\nvim\t0\t9\t1\tx86_64\te\n".into();
        for (fake, manager, vim) in [
            (apt, Manager::Apt, "vim\n"),
            (rpm, Manager::Dnf, "vim.x86_64\n"),
        ] {
            let asked = |l: &Listing| {
                let mut ids: Vec<bool> = l.packages.iter().map(|p| p.requested).collect();
                ids.sort();
                ids
            };
            *fake.manual.lock().unwrap() = Some(vim.into());
            let list = fetch(&*fake, manager, &none).unwrap();
            assert_eq!(asked(&list), [false, true], "{manager:?}");
            // not told: everything shows, and why is said
            *fake.manual.lock().unwrap() = None;
            let list = fetch(&*fake, manager, &none).unwrap();
            assert_eq!(asked(&list), [true, true], "{manager:?}");
            assert!(
                list.notes
                    .iter()
                    .any(|n| n.contains("직접 설치") || n.contains("asked for")),
                "{:?}",
                list.notes
            );
        }
    }
}

/// npm (HDIR-433): a fake one only.
#[cfg(test)]
mod py_tests {
    use super::fake::{Fake, out};
    use super::*;

    const UV: &str = "ruff v0.3.0\n- ruff\nblack v24.2.0\n- black\n- blackd\n";

    fn go() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// Opening the window sends no name anywhere, and says what is not known.
    #[test]
    fn the_list_asks_no_index() {
        let f = Fake::py(Manager::Uv, UV);
        let list = fetch(&*f, Manager::Uv, &go()).unwrap();
        let ids: Vec<_> = list.packages.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["black", "ruff"]);
        assert!(!list.checked && list.notes.len() == 1, "{:?}", list.notes);
        let asked = f.asked.lock().unwrap().join("|");
        assert!(asked.contains("--offline") && !asked.contains("outdated"));
        assert!(!asked.contains('|'), "{asked}");
        // nothing there: nothing is unknown
        let f = Fake::py(Manager::Pipx, r#"{"venvs": {}}"#);
        let list = fetch(&*f, Manager::Pipx, &go()).unwrap();
        assert!(list.checked && list.notes.is_empty() && list.packages.is_empty());
        // one that is broken is told of
        f.npm_says(" list ", out(1, r#"{"venvs": {}}"#, "broken"));
        let list = fetch(&*f, Manager::Pipx, &go()).unwrap();
        assert!(!list.checked && list.notes.len() == 1);
        // an old one looks after its pip first
        f.npm_says(" list ", out(0, r#"{"venvs": {}}"#, ""));
        f.npm_says("pipx --version", out(0, "1.4.3\n", ""));
        let list = fetch(&*f, Manager::Pipx, &go()).unwrap();
        assert!(list.notes.len() == 1 && list.notes[0].contains("1.5"));
    }

    /// uv 0.4.0 refuses the option that shows the limits.
    #[test]
    fn an_old_uv_is_listed_and_said_to_tell_no_limits() {
        let f = Fake::py(Manager::Uv, UV);
        let err = "error: unexpected argument '--show-version-specifiers' found\n";
        f.npm_says("--show-version-specifiers", out(2, "", err));
        let list = fetch(&*f, Manager::Uv, &go()).unwrap();
        assert_eq!(list.packages.len(), 2);
        assert_eq!(list.notes.len(), 2, "{:?}", list.notes);
        assert_eq!(f.asked.lock().unwrap().len(), 2);
        // and what is installed is known in a search too
        let got = search(&*f, Manager::Uv, "ruff", &go()).unwrap();
        assert!(got.found[0].installed && !got.installed_unknown);
    }

    #[test]
    fn what_was_typed_is_found_and_marked_when_it_is_there() {
        let f = Fake::py(Manager::Uv, UV);
        for (text, id, there) in [("Black ", "black", true), ("tox", "tox", false)] {
            let got = search(&*f, Manager::Uv, text, &go()).unwrap();
            assert_eq!(got.found.len(), 1);
            let one = &got.found[0];
            assert_eq!((one.id.as_str(), one.installed), (id, there));
            assert_eq!((one.kind, one.usable), (Kind::Uv, true));
            assert!(!got.notes.is_empty());
        }
        let got = search(&*f, Manager::Uv, "two words", &go()).unwrap();
        assert!(got.found.is_empty() && got.notes.len() == 1);
        assert!(audit(&*f, Manager::Uv, &go()).is_err());
    }
}

#[cfg(test)]
mod npm_tests {
    use super::fake::{Fake, out};
    use super::*;

    const HOST: &str = "registry.npmjs.org";

    fn go() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn agreed(hosts: &[&str]) -> BTreeSet<String> {
        hosts.iter().map(|h| h.to_string()).collect()
    }

    fn check(f: &Fake, hosts: &[&str]) -> Listing {
        let list = fetch(f, Manager::Npm, &go()).unwrap();
        let setup = list.npm.unwrap();
        check_npm(f, list.packages, &setup, &agreed(hosts), &go())
    }

    fn newer(l: &Listing) -> Vec<(&str, &str)> {
        (l.packages.iter())
            .filter_map(|p| Some((p.id.as_str(), p.available.as_deref()?)))
            .collect()
    }

    fn asked_newer(f: &Fake) -> Vec<String> {
        let asked = f.asked.lock().unwrap();
        let newer = asked.iter().filter(|l| l.contains(" outdated "));
        newer.cloned().collect()
    }

    /// To open the window sends nothing.
    #[test]
    fn the_list_is_read_without_asking_a_registry() {
        let f = Fake::npm(&[("semver", "7.0.0"), ("@types/ms", "0.7.30")], &[]);
        let list = fetch(&*f, Manager::Npm, &go()).unwrap();
        assert_eq!(list.packages.len(), 2);
        assert!(!list.checked);
        let setup = list.npm.unwrap();
        assert_eq!(setup.root, "/npm/lib/node_modules");
        assert_eq!(setup.registries.host("semver"), Some(HOST));
        assert_eq!(setup.registries.host("@types/ms"), Some(HOST));
        let asked = f.asked.lock().unwrap();
        let reads = [" ls ", " root", " config get "];
        let quiet = |l: &String| reads.iter().any(|w| l.contains(w));
        assert!(asked.iter().all(quiet), "{asked:?}");
    }

    #[test]
    fn a_registry_is_asked_only_after_a_yes_and_only_about_its_own() {
        let installed = [("semver", "7.0.0"), ("@corp/tool", "1.0.0")];
        let f = Fake::npm(&installed, &[("semver", "7.8.6")]);
        f.npm_says(" config get @", out(0, "http://key@npm.corp/x/\n", ""));
        let list = check(&f, &[]);
        assert!(asked_newer(&f).is_empty());
        assert!(!list.checked && newer(&list).is_empty());
        let said = list.notes.join("|");
        assert!(said.contains(HOST) && said.contains("npm.corp"), "{said}");
        assert!(!said.contains("key"), "{said}");

        let list = check(&f, &[HOST]);
        let asked = asked_newer(&f);
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].ends_with(" semver"), "{asked:?}");
        assert_eq!(newer(&list), [("semver", "7.8.6")]);
        // the other registry was not asked
        assert!(!list.checked);

        let list = check(&f, &[HOST, "npm.corp"]);
        assert_eq!(asked_newer(&f).len(), 3);
        assert!(list.checked && list.notes.is_empty(), "{:?}", list.notes);
        // it was for the other package: not lost by the second answer
        assert_eq!(newer(&list), [("semver", "7.8.6")]);
    }

    #[test]
    fn a_registry_that_is_not_known_is_not_asked() {
        let f = Fake::npm(&[("semver", "7.0.0")], &[("semver", "7.8.6")]);
        let refused = "npm error The registry option is protected";
        f.npm_says(" get registry", out(1, "", refused));
        let list = check(&f, &[HOST]);
        assert!(asked_newer(&f).is_empty());
        assert!(!list.checked);
        assert!(list.notes.concat().contains("semver"), "{:?}", list.notes);
    }

    #[test]
    fn a_registry_that_does_not_answer_is_not_no_update() {
        let f = Fake::npm(&[("semver", "7.0.0")], &[]);
        let failed = r#"{"error":{"code":"ECONNREFUSED","summary":"request to http://bob:pw@npm.corp/key/semver failed"}}"#;
        f.npm_says(" outdated ", out(1, failed, "npm error"));
        let list = check(&f, &[HOST]);
        assert!(!list.checked);
        let said = list.notes.join("|");
        assert!(said.contains("npm.corp failed"), "{said}");
        assert!(!said.contains("bob") && !said.contains("key"), "{said}");
    }

    /// npm answers `{}` and ends well for what the registry does not know.
    #[test]
    fn what_the_registry_does_not_know_is_not_up_to_date() {
        let f = Fake::npm(&[("semver", "7.0.0"), ("ours", "1.0.0")], &[]);
        let log = "npm http fetch GET 200 https://registry/semver 9ms\n\
npm http fetch GET 404 https://registry/ours 9ms\n";
        f.npm_says(" outdated ", out(0, "{}", log));
        let list = check(&f, &[HOST]);
        assert!(!list.checked);
        let said = list.notes.join("|");
        assert!(said.contains("ours") && !said.contains("semver"), "{said}");
    }

    /// `.npmrc` was changed while the window was open.
    #[test]
    fn the_registry_is_read_again_before_it_is_asked() {
        let f = Fake::npm(&[("semver", "7.0.0")], &[]);
        let list = fetch(&*f, Manager::Npm, &go()).unwrap();
        let setup = list.npm.unwrap();
        f.npm_says(" get registry", out(0, "https://other.example/\n", ""));
        let list = check_npm(&*f, list.packages, &setup, &agreed(&[HOST]), &go());
        assert!(asked_newer(&f).is_empty());
        assert!(!list.checked);
        let now = list.npm.unwrap();
        assert_eq!(now.registries.host("semver"), Some("other.example"));
    }

    fn change(
        f: &Fake,
        sudo: bool,
        offline: bool,
    ) -> Result<(String, Vec<Option<String>>), String> {
        let mut all = vec![packages_npm::install_args(["semver", "@new/x"].into_iter())];
        if sudo {
            all[0].insert(0, "sudo".into());
        }
        let hosts = npm_change(f, &mut all, offline, &go())?;
        Ok((all[0].join(" "), hosts))
    }

    #[test]
    fn a_change_tells_whom_it_asks_and_keeps_offline() {
        let f = Fake::npm(&[], &[]);
        let (_, hosts) = change(&f, false, false).unwrap();
        assert_eq!(hosts, [Some(HOST.to_string())]);
        assert!(change(&f, false, true).is_err());
        // the own registry has the scope that is new, too
        f.npm_says(" get registry", out(0, "http://npm.corp/\n", ""));
        let (line, hosts) = change(&f, false, true).unwrap();
        assert_eq!(hosts, [Some("npm.corp".to_string())]);
        assert!(!line.contains("--userconfig"), "{line}");
        f.npm_says(" config get @", out(1, "", "npm error protected"));
        let (_, hosts) = change(&f, false, false).unwrap();
        assert_eq!(hosts, [None, Some("npm.corp".to_string())]);
        assert!(change(&f, false, true).is_err());
    }

    /// What a package of the own registry needs comes from the common one.
    #[test]
    fn a_change_tells_where_what_comes_along_is_fetched_from() {
        let f = Fake::npm(&[], &[]);
        f.npm_says(" config get @", out(0, "http://npm.corp/\n", ""));
        let ask = |offline: bool, root: &str| {
            let mut all = vec![packages_npm::install_args(["@corp/x"].into_iter())];
            if !root.is_empty() {
                all[0].insert(0, root.into());
            }
            npm_change(&*f, &mut all, offline, &go())
        };
        let own = Some("npm.corp".to_string());
        // (the public one first)
        assert_eq!(ask(false, ""), Ok(vec![Some(HOST.into()), own.clone()]));
        let offline = Err(packages_npm::offline_why());
        assert_eq!(ask(true, ""), offline);
        // npm does not tell an address with a password in it
        f.npm_says(" get registry", out(1, "", "npm error protected"));
        assert_eq!(ask(false, ""), Ok(vec![None, own.clone()]));
        assert_eq!(ask(true, ""), offline);
        f.npm_says(" get registry", out(0, "http://npm.corp/\n", ""));
        assert_eq!(ask(true, ""), Ok(vec![own]));
        // root's npm would fetch that from elsewhere
        assert!(ask(false, "sudo").is_ok());
        f.npm_says("env -i ", out(0, "https://registry.npmjs.org/\n", ""));
        f.npm_says(" config get @", out(0, "http://npm.corp/\n", ""));
        let refused = ask(false, "sudo").unwrap_err();
        assert!(refused.contains("~/.npmrc"), "{refused}");
        // to remove fetches nothing
        let mut all = vec![packages_npm::remove_args(["@corp/x"].into_iter())];
        assert_eq!(npm_change(&*f, &mut all, true, &go()), Ok(vec![]));
    }

    /// root's settings may name another registry and another folder.
    #[test]
    fn sudo_takes_the_persons_settings_along() {
        let f = Fake::npm(&[], &[]);
        let (line, _) = change(&f, true, false).unwrap();
        let start = "sudo npm install -g --userconfig=/home/me/.npmrc --prefix=/npm ";
        assert!(line.starts_with(start), "{line}");
        assert!(change(&f, true, true).is_err(), "a public one");
        f.npm_says(" get registry", out(0, "http://npm.corp/\n", ""));
        assert!(change(&f, true, true).is_ok());
        // it was the environment that named it: root's npm would ask another
        f.npm_says("env -i ", out(0, "https://registry.npmjs.org/\n", ""));
        assert!(change(&f, false, false).is_ok());
        assert!(change(&f, true, false).is_err());
        // asked with the settings the change runs with
        let asked = f.asked.lock().unwrap().clone();
        let bare: Vec<_> = asked.iter().filter(|l| l.contains("env -i ")).collect();
        let end = " config get registry";
        let one = bare.iter().find(|l| l.ends_with(end)).unwrap();
        let start = "npm -g --userconfig=/home/me/.npmrc --prefix=/npm ";
        assert!(one.contains(start), "{one}");
        // a removal asks no registry
        let mut all = vec![packages_npm::remove_args(["semver"].into_iter())];
        all[0].insert(0, "sudo".into());
        assert_eq!(npm_change(&*f, &mut all, true, &go()), Ok(vec![]));
        assert!(all[0].contains(&"--prefix=/npm".to_string()));
        f.npm_says(" get userconfig", out(0, "undefined\n", ""));
        assert!(change(&f, true, false).is_err());
    }

    /// Both ways the same hosts are asked, but not for the same packages.
    #[test]
    fn sudo_is_refused_when_one_package_would_come_from_elsewhere() {
        const PUBLIC: &str = "https://registry.npmjs.org/\n";
        let run = |bare: &'static str| {
            let f = Fake::npm(&[], &[]);
            f.npm_says(" get registry", out(0, "http://npm.corp/\n", ""));
            let scopes = "@corp:registry=http://npm.corp/\n\
@types:registry=https://registry.npmjs.org/\n";
            f.npm_says(" get @corp:registry @types:registry", out(0, scopes, ""));
            // only this one is without the person's environment
            let line = "--prefix=/npm --no-update-notifier --no-audit --no-fund \
config get registry";
            f.npm_says(line, out(0, bare, ""));
            let names = ["tool", "@corp/x", "@types/y"];
            let mut all = vec![packages_npm::install_args(names.into_iter())];
            all[0].insert(0, "sudo".into());
            npm_change(&*f, &mut all, false, &go())
        };
        let hosts = run("http://npm.corp/\n").unwrap();
        assert_eq!(hosts, [Some(HOST.into()), Some("npm.corp".into())]);
        assert!(run(PUBLIC).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_bare_environment_has_nothing_of_the_persons() {
        let argv = words(&[
            "-c",
            BARE,
            "sh",
            "sh",
            "-c",
            "echo \"$HDIR_TEST_X|$1\"",
            "sh",
            "a b",
        ]);
        let run = std::process::Command::new("sh")
            .args(&argv)
            .env("HDIR_TEST_X", "x")
            .output();
        assert_eq!(String::from_utf8_lossy(&run.unwrap().stdout), "|a b\n");
    }

    #[test]
    fn a_search_marks_what_is_installed() {
        let f = Fake::npm(&[("semver", "7.0.0")], &[]);
        let found = r#"[{"name":"semver","description":"versions"},{"name":"semver-x"}]"#;
        f.npm_says(" search ", out(0, found, ""));
        let got = search(&*f, Manager::Npm, "semver", &go()).unwrap();
        let rows: Vec<_> = (got.found.iter())
            .map(|p| (p.id.as_str(), p.installed, p.usable))
            .collect();
        assert_eq!(rows, [("semver", true, true), ("semver-x", false, true)]);
        assert!(!got.installed_unknown);
        f.npm_says(" search ", out(1, "", "npm error code E500"));
        assert!(search(&*f, Manager::Npm, "semver", &go()).is_err());
        assert!(audit(&*f, Manager::Npm, &go()).is_err());
    }

    /// The fake is this computer's: on Windows nothing is asked.
    #[cfg(unix)]
    #[test]
    fn the_folder_tells_whether_sudo_is_needed() {
        struct Real<'a>(&'a Path, &'a str);
        impl Runner for Real<'_> {
            fn run(&self, argv: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
                match argv[0].as_str() {
                    "npm" => out(0, &format!("{}\n", self.0.display()), ""),
                    "id" => out(0, self.1, ""),
                    program => {
                        let run = std::process::Command::new(program)
                            .args(&argv[1..])
                            .output();
                        let run = run.unwrap();
                        CmdOutput {
                            code: run.status.code(),
                            stdout: run.stdout,
                            stderr: run.stderr,
                        }
                    }
                }
            }
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = |p: &Path, uid| root_for(&Real(p, uid), Manager::Npm, &go());
        // not there yet: the folder above it counts
        let inside = dir.path().join("it's new/node_modules");
        assert_eq!(root(&inside, "1000"), Some(true));
        let mode = |m| std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(dir.path(), mode(0o500)).unwrap();
        let writes = std::fs::write(dir.path().join("x"), "").is_ok();
        let got = [root(&inside, "1000"), root(&inside, "0")];
        std::fs::set_permissions(dir.path(), mode(0o700)).unwrap();
        // (root itself writes everywhere)
        if !writes {
            assert_eq!(got, [Some(false), Some(true)]);
        }
    }

    /// `npm` is a script for the `node` beside it, which `PATH` need not have
    /// (an hdir started from the Dock).
    #[cfg(unix)]
    #[test]
    fn npm_finds_the_node_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        // a name that no computer has in its `PATH`
        let files = [
            ("npm", "#!/usr/bin/env hdir-test-node\n"),
            ("hdir-test-node", "#!/bin/sh\nshift; echo \"ran $*\"\n"),
        ];
        for (name, text) in files {
            let file = dir.path().join(name);
            crate::testutil::write_script(&file, text);
        }
        let r = LocalRunner::with_dirs(vec![dir.path().to_path_buf()]);
        let argv = words(&["npm", "root", "-g"]);
        let shown = r.terminal_argv(&argv);
        // (a program just written can be busy: another test forks while it
        // is open)
        let settled = |run: &dyn Fn() -> Vec<u8>| {
            let mut got = run();
            for _ in 0..100 {
                if !got.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
                got = run();
            }
            String::from_utf8(got).unwrap()
        };
        let read = settled(&|| r.run(&argv, READ_TIMEOUT, &go()).stdout);
        assert_eq!(read, "ran root -g\n");
        let ran = settled(&|| {
            let run = std::process::Command::new(&shown[0])
                .args(&shown[1..])
                .output();
            run.unwrap().stdout
        });
        assert_eq!(ran, "ran root -g\n");
    }

    #[test]
    fn npm_is_found_by_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let file = dir.path().join(name);
        std::fs::write(&file, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let r = LocalRunner::with_dirs(vec![dir.path().to_path_buf()]);
        assert_eq!(r.managers(&go()), Ok(vec![Manager::Npm]));
        let argv = r.terminal_argv(&words(&["npm", "ls"]));
        // npm looks for `node` in `PATH`: it is beside it
        #[cfg(unix)]
        {
            assert_eq!(argv[0], "/usr/bin/env");
            let path = argv[1].to_string_lossy().into_owned();
            let dir = dir.path().display().to_string();
            assert!(path.starts_with("PATH=") && path.ends_with(&dir), "{path}");
        }
        assert_eq!(argv[argv.len() - 2..], [file.into_os_string(), "ls".into()]);
    }
}
