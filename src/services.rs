//! The Services pane's model (HDIR-198): the systemd units as `systemctl
//! list-units` prints them, the commands that act on a unit, how a failure
//! is told to the person, and the `[services]` setting.
//!
//! Everything here is pure. The commands are built as full argv lists, the
//! program first ([`list_args`], [`op_args`], [`sudo_args`], [`logs_args`]),
//! and turned into a script for a server ([`remote_script`]); running them is
//! the transports' job ([`crate::services_run::Transport`]). A unit name
//! comes from `systemctl`'s own output, so it is untrusted: [`valid_unit`]
//! is checked before a name goes into any command, and for `systemctl` it
//! follows `--` (`journalctl -u` takes it as the option's value, which a
//! name that does not start with `-` cannot turn into an option).

use crate::docker::{LOST_CODE, Notes, capped_run, clip, lost_msg};
use crate::i18n::t;

/// Which systemd instance is asked: the system's, or the person's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    System,
    User,
}

impl Scope {
    pub fn other(self) -> Scope {
        match self {
            Scope::System => Scope::User,
            Scope::User => Scope::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scope::System => t("시스템", "system"),
            Scope::User => t("사용자", "user"),
        }
    }

    /// A one-letter tag, for keys that must tell the scopes apart.
    pub fn tag(self) -> char {
        match self {
            Scope::System => 's',
            Scope::User => 'u',
        }
    }
}

/// `[services]`: where the pane starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServicesConfig {
    /// `scope`: the units listed when the pane opens.
    pub scope: Scope,
}

/// `[services]`, read leniently: a wrong type is a warning, never an error.
pub fn resolve_services(v: Option<&toml::Value>) -> (ServicesConfig, Vec<String>) {
    let mut out = ServicesConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: services는 [services] 표여야 함, 무시",
            "config: services must be a [services] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        if key != "scope" {
            warnings.push(crate::tr!(
                "config: [services]의 알 수 없는 키 '{key}' 무시",
                "config: ignoring unknown [services] key '{key}'"
            ));
            continue;
        }
        match val
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("system") => out.scope = Scope::System,
            Some("user") => out.scope = Scope::User,
            _ => warnings.push(crate::tr!(
                "config: [services] scope는 \"system\" 또는 \"user\"여야 함, 무시",
                "config: [services] scope must be \"system\" or \"user\", ignored"
            )),
        }
    }
    (out, warnings)
}

/// What a unit is doing, from systemd's `ACTIVE` word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Active {
    Active,
    Reloading,
    Activating,
    Deactivating,
    Inactive,
    Failed,
    Maintenance,
    Other,
}

impl Active {
    pub fn from_text(s: &str) -> Active {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Active::Active,
            "reloading" => Active::Reloading,
            "activating" => Active::Activating,
            "deactivating" => Active::Deactivating,
            "inactive" => Active::Inactive,
            "failed" => Active::Failed,
            "maintenance" => Active::Maintenance,
            _ => Active::Other,
        }
    }

    /// There is something to stop.
    pub fn is_live(self) -> bool {
        matches!(
            self,
            Active::Active | Active::Reloading | Active::Activating | Active::Deactivating
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// Validated: see [`valid_unit`].
    pub name: String,
    /// `loaded`, `not-found`, `masked`.
    pub load: String,
    pub active: Active,
    /// The `ACTIVE` word as printed.
    pub active_text: String,
    /// `running`, `exited`, `dead`, `failed`.
    pub sub: String,
    pub description: String,
}

/// What one `list-units` printed: the units, and what was left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub units: Vec<Unit>,
    pub notes: Vec<String>,
}

/// The longest line of output that is parsed.
pub const MAX_LINE: usize = 64 * 1024;
/// Units listed at most.
pub const MAX_ROWS: usize = 5000;
/// Characters kept of one field.
const MAX_FIELD: usize = 1024;
/// The longest unit name that is accepted.
const MAX_NAME: usize = 256;

/// The marks `systemctl` may print before a unit (`●` failed, `*` in old
/// versions, `○` inactive, `×` failed).
const MARKS: [char; 5] = ['●', '*', '○', '×', '↻'];

/// The next whitespace-separated word, and what follows it.
fn next_word(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    Some((&s[..end], &s[end..]))
}

/// The lines of `systemctl list-units --no-legend --plain` as units. A line
/// that has fewer than four columns is not a unit and is left out; a unit
/// whose name is not safe to put in a command becomes a note.
pub fn parse_list(out: &[u8]) -> Listing {
    let text = String::from_utf8_lossy(out);
    let mut list = Listing::default();
    let mut notes = Notes::new();
    let mut full = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.len() > MAX_LINE {
            notes.add(crate::tr!(
                "너무 긴 줄을 건너뜀 ({} KiB)",
                "Skipped a line that is too long ({} KiB)",
                line.len() / 1024
            ));
            continue;
        }
        let line = line.trim_start_matches(MARKS).trim_start();
        let Some((name, rest)) = next_word(line) else {
            continue;
        };
        let Some((load, rest)) = next_word(rest) else {
            continue;
        };
        let Some((active, rest)) = next_word(rest) else {
            continue;
        };
        let Some((sub, rest)) = next_word(rest) else {
            continue;
        };
        if list.units.len() >= MAX_ROWS {
            if !full {
                full = true;
                notes.add(crate::tr!(
                    "목록을 {MAX_ROWS}개에서 자름",
                    "List cut at {MAX_ROWS}"
                ));
            }
            continue;
        }
        if !valid_unit(name) {
            let shown: String = name.chars().take(40).collect();
            notes.add(crate::tr!(
                "예상 밖의 이름을 가진 유닛을 건너뜀: {shown}",
                "Skipped a unit with an unexpected name: {shown}"
            ));
            continue;
        }
        list.units.push(Unit {
            name: name.to_string(),
            load: clip(load, MAX_FIELD),
            active: Active::from_text(active),
            active_text: clip(active, MAX_FIELD),
            sub: clip(sub, MAX_FIELD),
            description: clip(rest.trim(), MAX_FIELD),
        });
    }
    list.notes = notes.finish();
    list
}

/// Whether `name` may go into a command: `[A-Za-z0-9:_.@\-]+` (the
/// backslash is how systemd spells an escaped character, `\x2d`), ending in
/// `.service`, not starting with `-`.
pub fn valid_unit(name: &str) -> bool {
    const SUFFIX: &str = ".service";
    name.len() > SUFFIX.len()
        && name.len() <= MAX_NAME
        && name.ends_with(SUFFIX)
        && !name.starts_with('-')
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.' | b'@' | b'\\' | b'-')
        })
}

fn checked(unit: &str) -> Result<(), String> {
    if valid_unit(unit) {
        Ok(())
    } else {
        Err(t(
            "유닛 이름이 올바르지 않아 실행하지 않음",
            "The unit name is not valid: nothing was run",
        )
        .into())
    }
}

/// What can be done to a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Start,
    Stop,
    Restart,
}

impl Op {
    /// The `systemctl` verb.
    pub fn word(self) -> &'static str {
        match self {
            Op::Start => "start",
            Op::Stop => "stop",
            Op::Restart => "restart",
        }
    }
}

fn words(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

fn systemctl(scope: Scope) -> Vec<String> {
    let mut a = words(&["systemctl"]);
    if scope == Scope::User {
        a.push("--user".into());
    }
    a
}

/// `systemctl [--user] list-units`, the program first.
pub fn list_args(scope: Scope) -> Vec<String> {
    let mut a = systemctl(scope);
    a.extend(words(&[
        "list-units",
        "--type=service",
        "--all",
        "--no-legend",
        "--no-pager",
        "--plain",
    ]));
    a
}

/// `systemctl [--user] <op> -- UNIT`, to be run by this program.
pub fn op_args(op: Op, scope: Scope, unit: &str) -> Result<Vec<String>, String> {
    checked(unit)?;
    let mut a = systemctl(scope);
    a.push(op.word().into());
    a.push("--".into());
    a.push(unit.into());
    Ok(a)
}

/// `sudo systemctl <op> -- UNIT`, to be run on a terminal where sudo can ask
/// for a password.
pub fn sudo_args(op: Op, unit: &str) -> Result<Vec<String>, String> {
    checked(unit)?;
    let mut a = words(&["sudo", "systemctl"]);
    a.push(op.word().into());
    a.push("--".into());
    a.push(unit.into());
    Ok(a)
}

/// `journalctl -f` of the unit: the last 500 lines, then what follows.
pub fn logs_args(scope: Scope, unit: &str) -> Result<Vec<String>, String> {
    checked(unit)?;
    let mut a = words(&[
        "journalctl",
        "-f",
        "-n",
        "500",
        "--no-pager",
        "-o",
        "short-iso",
    ]);
    match scope {
        Scope::System => a.push("-u".into()),
        Scope::User => a.push("--user-unit".into()),
    }
    a.push(unit.into());
    Ok(a)
}

/// The program that says who this is: `id -u` is 0 for root.
pub fn id_args() -> Vec<String> {
    words(&["id", "-u"])
}

/// How an action on a unit is run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// By the worker: the person's own units, or root's.
    Worker(Vec<String>),
    /// On the terminal, so that `sudo` can ask for a password.
    Terminal(Vec<String>),
}

/// The way to run `op`: the user's own units need no rights, the system's
/// need root. `root` is `None` when it is not known, which takes the
/// terminal (`sudo` that is not needed just does not ask).
pub fn plan(op: Op, scope: Scope, unit: &str, root: Option<bool>) -> Result<Plan, String> {
    match (scope, root) {
        (Scope::User, _) | (Scope::System, Some(true)) => {
            op_args(op, scope, unit).map(Plan::Worker)
        }
        (Scope::System, _) => sudo_args(op, unit).map(Plan::Terminal),
    }
}

/// The exit code a script for a server ends with when a program is missing.
pub const MISSING_CODE: i32 = 127;

/// How the script runs the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `exec`: the program owns the session (a command on a terminal).
    Plain,
    /// The output is cut at this many bytes.
    Capped(usize),
    /// Ends when stdin does.
    Follow,
}

/// The shell text that runs `argv` on a server: `LC_ALL=C SYSTEMD_COLORS=0`
/// so that the output is the plain one, the program (the first word) looked
/// up with `command -v` (`hdir: <program> not found`, exit
/// [`MISSING_CODE`]), then run as `mode` says. Every word is quoted for
/// `sh`; the text travels through [`crate::remote::login_safe`].
pub fn remote_script(argv: &[String], mode: Mode) -> Vec<u8> {
    let q = |w: &str| String::from_utf8_lossy(&crate::remote::sh_quote(w.as_bytes())).into_owned();
    let program = argv.first().map_or("", String::as_str);
    let missing = q(&format!("hdir: {program} not found"));
    let head = format!(
        "LC_ALL=C; SYSTEMD_COLORS=0; export LC_ALL SYSTEMD_COLORS; \
command -v {} >/dev/null 2>&1 || {{ echo {missing} >&2; exit {MISSING_CODE}; }}; ",
        q(program)
    );
    let cmd = argv.iter().map(|a| q(a)).collect::<Vec<_>>().join(" ");
    let run = match mode {
        Mode::Plain => format!("exec {cmd}"),
        Mode::Capped(cap) => capped_run(&cmd, cap),
        Mode::Follow => {
            String::from_utf8_lossy(&crate::remote::until_stdin_closes(cmd.as_bytes())).into_owned()
        }
    };
    format!("{head}{run}").into_bytes()
}

/// Why `systemctl` did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServicesError {
    /// No `systemctl` (or not Linux).
    Missing,
    /// Not running with systemd, or no bus to talk to (a user without a
    /// session); the text is what systemctl said.
    Unusable(String),
    Other(String),
}

impl ServicesError {
    /// The text for the pane.
    pub fn message(&self) -> String {
        match self {
            ServicesError::Missing => crate::tr!(
                "systemctl을 찾을 수 없음: systemd(Linux)가 필요함",
                "systemctl was not found: this needs systemd (Linux)"
            ),
            ServicesError::Unusable(m) | ServicesError::Other(m) => m.clone(),
        }
    }

    /// The list is not shown any more (it could not be right).
    pub fn clears(&self) -> bool {
        !matches!(self, ServicesError::Other(_))
    }
}

/// What a finished command that failed means.
pub fn classify(code: Option<i32>, stderr: &str) -> ServicesError {
    let low = stderr.to_lowercase();
    if code == Some(MISSING_CODE) {
        return ServicesError::Missing;
    }
    if code == Some(LOST_CODE) {
        return ServicesError::Other(lost_msg());
    }
    let first = stderr.lines().map(str::trim).find(|l| !l.is_empty());
    if low.contains("failed to connect to")
        || low.contains("not been booted with systemd")
        || low.contains("dbus_session_bus_address")
    {
        return ServicesError::Unusable(clip(first.unwrap_or(""), 300));
    }
    // the program itself could not be started
    if code.is_none() && low.contains("no such file or directory") {
        return ServicesError::Missing;
    }
    ServicesError::Other(match first {
        Some(l) => clip(l, 300),
        None => match code {
            Some(c) => crate::tr!("종료 코드 {c}", "exit code {c}"),
            None => t("실행하지 못함", "could not run").into(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    const LIST: &str = "\
  ssh.service                 loaded    active   running OpenBSD Secure Shell server
● foo.service                 loaded    failed   failed  Foo daemon: with  two  spaces
  sleepy.service              loaded    inactive dead    Sleepy
* old-style.service           loaded    active   exited  Marker the old way
  gone.service                not-found inactive dead    gone.service
  bare.service                loaded    active   running
";

    // ---- the list

    #[test]
    fn units_are_parsed_with_the_rest_of_the_line_as_the_description() {
        let l = parse_list(LIST.as_bytes());
        let names: Vec<&str> = l.units.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "ssh.service",
                "foo.service",
                "sleepy.service",
                "old-style.service",
                "gone.service",
                "bare.service"
            ]
        );
        let ssh = &l.units[0];
        assert_eq!(
            (
                ssh.load.as_str(),
                ssh.active,
                ssh.sub.as_str(),
                ssh.description.as_str()
            ),
            (
                "loaded",
                Active::Active,
                "running",
                "OpenBSD Secure Shell server"
            )
        );
        // the marker is dropped; the description keeps its own spacing
        let foo = &l.units[1];
        assert_eq!(foo.active, Active::Failed);
        assert_eq!(foo.description, "Foo daemon: with  two  spaces");
        assert_eq!(l.units[3].name, "old-style.service");
        assert_eq!(l.units[4].load, "not-found");
        assert_eq!(l.units[5].description, "", "no description is fine");
        assert!(l.notes.is_empty(), "{:?}", l.notes);
    }

    #[test]
    fn malformed_lines_are_ignored_and_empty_output_is_an_empty_list() {
        let text = "\nnot a unit\nonly.service loaded active\n\n  \n● \n";
        let l = parse_list(text.as_bytes());
        assert!(l.units.is_empty(), "{:?}", l.units);
        assert!(l.notes.is_empty());
        assert_eq!(parse_list(b""), Listing::default());
    }

    #[test]
    fn a_unit_with_an_unsafe_name_is_a_note_and_never_a_row() {
        let text = "-x.service loaded active running a\n\
a;b.service loaded active running b\n\
$(x).service loaded active running c\n\
sys.slice loaded active running d\n\
ok.service loaded active running e\n";
        let l = parse_list(text.as_bytes());
        assert_eq!(l.units.len(), 1);
        assert_eq!(l.units[0].name, "ok.service");
        assert_eq!(l.notes.len(), 4, "{:?}", l.notes);
    }

    #[test]
    fn invalid_utf8_and_an_endless_list_are_bounded() {
        let l = parse_list(
            b"a\xffb.service loaded active running x\nok.service loaded active running y\n",
        );
        assert_eq!(l.units.len(), 1);
        let many = "ok.service loaded active running x\n".repeat(MAX_ROWS + 10);
        let l = parse_list(many.as_bytes());
        assert_eq!(l.units.len(), MAX_ROWS);
        assert_eq!(l.notes.len(), 1);
        let long = format!(
            "ok.service loaded active running {}\n",
            "d".repeat(MAX_LINE)
        );
        let l = parse_list(long.as_bytes());
        assert!(l.units.is_empty());
        assert_eq!(l.notes.len(), 1);
    }

    #[test]
    fn the_active_words_are_told_apart_and_only_some_can_be_stopped() {
        assert_eq!(Active::from_text("ACTIVE"), Active::Active);
        assert_eq!(Active::from_text("failed"), Active::Failed);
        assert_eq!(Active::from_text("activating"), Active::Activating);
        assert_eq!(Active::from_text("whatever"), Active::Other);
        assert!(Active::Active.is_live() && Active::Activating.is_live());
        assert!(!Active::Inactive.is_live() && !Active::Failed.is_live());
    }

    // ---- names

    #[test]
    fn a_unit_name_is_a_safe_word_ending_in_service() {
        for good in [
            "ssh.service",
            "getty@tty1.service",
            "foo@bar\\x2dbaz.service",
            "dbus-org.freedesktop.login1.service",
            "a:b_c.service",
            "0.service",
        ] {
            assert!(valid_unit(good), "{good}");
        }
        for bad in [
            "",
            ".service",
            "-x.service",
            "--now.service",
            "a;b.service",
            "a b.service",
            "a\n.service",
            "a$b.service",
            "a'b.service",
            "ssh.socket",
            "ssh.service ",
            "ssh.service\n",
            "한글.service",
            &format!("{}.service", "a".repeat(300)),
        ] {
            assert!(!valid_unit(bad), "{bad:?}");
        }
    }

    // ---- commands

    #[test]
    fn the_list_command_asks_for_every_service_plainly_in_both_scopes() {
        assert_eq!(
            list_args(Scope::System),
            v(&[
                "systemctl",
                "list-units",
                "--type=service",
                "--all",
                "--no-legend",
                "--no-pager",
                "--plain"
            ])
        );
        assert_eq!(list_args(Scope::User)[..2], v(&["systemctl", "--user"]));
        assert_eq!(
            list_args(Scope::User).len(),
            list_args(Scope::System).len() + 1
        );
    }

    #[test]
    fn an_action_puts_the_unit_after_a_double_dash() {
        assert_eq!(
            op_args(Op::Restart, Scope::User, "foo.service").unwrap(),
            v(&["systemctl", "--user", "restart", "--", "foo.service"])
        );
        assert_eq!(
            op_args(Op::Stop, Scope::System, "foo.service").unwrap(),
            v(&["systemctl", "stop", "--", "foo.service"])
        );
        assert_eq!(
            sudo_args(Op::Start, "foo.service").unwrap(),
            v(&["sudo", "systemctl", "start", "--", "foo.service"])
        );
    }

    #[test]
    fn a_bad_unit_name_never_reaches_a_command() {
        for bad in ["-x.service", "a;b.service", "", "a b.service", "x"] {
            assert!(op_args(Op::Start, Scope::User, bad).is_err(), "{bad:?}");
            assert!(sudo_args(Op::Start, bad).is_err(), "{bad:?}");
            assert!(logs_args(Scope::System, bad).is_err(), "{bad:?}");
            assert!(plan(Op::Stop, Scope::System, bad, Some(true)).is_err());
        }
    }

    #[test]
    fn the_logs_follow_the_last_500_lines_of_the_system_or_the_user_unit() {
        assert_eq!(
            logs_args(Scope::System, "ssh.service").unwrap(),
            v(&[
                "journalctl",
                "-f",
                "-n",
                "500",
                "--no-pager",
                "-o",
                "short-iso",
                "-u",
                "ssh.service"
            ])
        );
        let user = logs_args(Scope::User, "ssh.service").unwrap();
        assert_eq!(user[user.len() - 2..], v(&["--user-unit", "ssh.service"]));
        assert_eq!(id_args(), v(&["id", "-u"]));
    }

    #[test]
    fn root_and_the_users_own_units_run_on_the_worker_and_the_rest_asks_sudo() {
        let direct = |scope| Plan::Worker(op_args(Op::Restart, scope, "foo.service").unwrap());
        assert_eq!(
            plan(Op::Restart, Scope::User, "foo.service", Some(false)),
            Ok(direct(Scope::User))
        );
        assert_eq!(
            plan(Op::Restart, Scope::User, "foo.service", None),
            Ok(direct(Scope::User))
        );
        assert_eq!(
            plan(Op::Restart, Scope::System, "foo.service", Some(true)),
            Ok(direct(Scope::System))
        );
        let sudo = Plan::Terminal(v(&["sudo", "systemctl", "restart", "--", "foo.service"]));
        assert_eq!(
            plan(Op::Restart, Scope::System, "foo.service", Some(false)),
            Ok(sudo.clone())
        );
        assert_eq!(
            plan(Op::Restart, Scope::System, "foo.service", None),
            Ok(sudo),
            "not knowing is not being root"
        );
    }

    // ---- the script for a server

    fn script(argv: &[String], mode: Mode) -> String {
        String::from_utf8(remote_script(argv, mode)).unwrap()
    }

    #[test]
    fn the_remote_script_sets_a_plain_locale_looks_the_program_up_and_quotes_every_word() {
        let argv = op_args(Op::Restart, Scope::User, "foo@bar\\x2dbaz.service").unwrap();
        let s = script(&argv, Mode::Plain);
        assert!(
            s.starts_with("LC_ALL=C; SYSTEMD_COLORS=0; export LC_ALL SYSTEMD_COLORS; "),
            "{s}"
        );
        assert!(s.contains("command -v 'systemctl' >/dev/null"), "{s}");
        assert!(s.contains("exit 127"), "{s}");
        assert!(
            s.ends_with("exec 'systemctl' '--user' 'restart' '--' 'foo@bar\\x2dbaz.service'"),
            "{s}"
        );
        // an odd word cannot leave its quotes
        let s = script(&v(&["systemctl", "a'b; touch x", "$(id)"]), Mode::Plain);
        assert!(s.ends_with("'a'\\''b; touch x' '$(id)'"), "{s}");
        // the modes wrap the same command
        let capped = script(&list_args(Scope::System), Mode::Capped(1000));
        assert!(capped.contains("head -c 1000"), "{capped}");
        assert!(!capped.contains("exec 'systemctl'"), "{capped}");
        let follow = script(
            &logs_args(Scope::System, "ssh.service").unwrap(),
            Mode::Follow,
        );
        assert!(follow.contains("while read -r x <&3"), "{follow}");
        assert!(follow.contains("'-u' 'ssh.service'"), "{follow}");
    }

    #[cfg(unix)]
    mod shell {
        use super::*;

        fn fake(dir: &std::path::Path, name: &str, body: &str) {
            let p = dir.join(name);
            crate::testutil::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        }

        fn run(script: &str, bin: &std::path::Path) -> std::process::Output {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        }

        #[test]
        fn the_script_runs_the_program_with_the_arguments_as_they_are_and_a_plain_locale() {
            let t = tempfile::tempdir().unwrap();
            fake(
                t.path(),
                "systemctl",
                "echo \"$LC_ALL $SYSTEMD_COLORS\"; for a in \"$@\"; do echo \"[$a]\"; done",
            );
            let argv = v(&["systemctl", "--user", "restart", "--", "a'b c.service"]);
            let out = run(&script(&argv, Mode::Plain), t.path());
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "C 0\n[--user]\n[restart]\n[--]\n[a'b c.service]\n"
            );
        }

        #[test]
        fn a_missing_program_is_exit_127_and_says_which() {
            let t = tempfile::tempdir().unwrap();
            // only the empty folder and the system's: no systemctl for sure
            // is not certain, so name a program nobody has
            let out = run(
                &script(&v(&["hdir-no-such-systemctl", "x"]), Mode::Plain),
                t.path(),
            );
            assert_eq!(out.status.code(), Some(MISSING_CODE));
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "hdir: hdir-no-such-systemctl not found\n"
            );
        }

        #[test]
        fn a_capped_script_cuts_the_output_and_keeps_the_exit_status() {
            let t = tempfile::tempdir().unwrap();
            fake(t.path(), "systemctl", "exec yes line");
            let out = run(
                &script(&v(&["systemctl", "list-units"]), Mode::Capped(1000)),
                t.path(),
            );
            assert_eq!(out.stdout.len(), 1000);
            assert_eq!(out.status.code(), Some(141));
            fake(t.path(), "systemctl", "echo short; echo oops >&2; exit 3");
            let out = run(&script(&v(&["systemctl"]), Mode::Capped(1000)), t.path());
            assert_eq!(String::from_utf8_lossy(&out.stdout), "short\n");
            assert_eq!(out.status.code(), Some(3));
        }
    }

    // ---- errors

    #[test]
    fn a_missing_program_a_missing_bus_and_a_plain_failure_are_told_apart() {
        let lost = classify(Some(LOST_CODE), "a warning\nhdir: the output was lost");
        assert_eq!(lost, ServicesError::Other(lost_msg()));
        assert_eq!(
            classify(Some(127), "hdir: systemctl not found"),
            ServicesError::Missing
        );
        assert_eq!(
            classify(None, "systemctl: No such file or directory"),
            ServicesError::Missing
        );
        let e = classify(
            Some(1),
            "Failed to connect to user scope bus via local transport: $DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined\n",
        );
        assert!(
            matches!(&e, ServicesError::Unusable(m) if m.starts_with("Failed to connect")),
            "{e:?}"
        );
        assert!(e.clears());
        assert!(matches!(
            classify(
                Some(1),
                "System has not been booted with systemd as init system"
            ),
            ServicesError::Unusable(_)
        ));
        let e = classify(
            Some(5),
            "\nFailed to restart foo.service: Unit foo.service not found.\nsecond\n",
        );
        assert_eq!(
            e,
            ServicesError::Other(
                "Failed to restart foo.service: Unit foo.service not found.".into()
            )
        );
        assert!(!e.clears());
        assert!(matches!(classify(Some(255), ""), ServicesError::Other(m) if m.contains("255")));
        assert!(ServicesError::Missing.message().contains("systemctl"));
    }

    // ---- config

    #[test]
    fn the_services_setting_is_a_scope_and_bad_values_warn() {
        let parse = |s: &str| toml::from_str::<toml::Value>(s).unwrap();
        assert_eq!(resolve_services(None), (ServicesConfig::default(), vec![]));
        let c = parse("scope = \"user\"");
        let (cfg, w) = resolve_services(Some(&c));
        assert_eq!(cfg.scope, Scope::User);
        assert!(w.is_empty());
        let c = parse("scope = \"nope\"\nother = 1");
        let (cfg, w) = resolve_services(Some(&c));
        assert_eq!(cfg.scope, Scope::System);
        assert_eq!(w.len(), 2, "{w:?}");
        let (_, w) = resolve_services(Some(&toml::Value::Integer(1)));
        assert_eq!(w.len(), 1);
        assert_eq!(Scope::System.other(), Scope::User);
    }
}
