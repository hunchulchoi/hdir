//! The Docker pane's model (HDIR-197): the container list as `docker ps`
//! prints it, the commands that act on a container, how a failure is told to
//! the person, and the `[docker]` setting.
//!
//! Everything here is pure. The commands are built as argv lists
//! ([`ps_args`], [`op_args`], [`logs_args`], [`exec_args`]) and turned into a
//! local argv ([`local_argv`]) or a script for a server ([`remote_script`]);
//! running them is the transports' job ([`crate::docker_run::Transport`]).
//! A container id comes from docker's own output, so it is untrusted:
//! [`valid_id`] is checked before an id goes into any command, and it follows
//! `--`.
//!
//! TODO(HDIR-197 follow-up): open a container's filesystem in a panel
//! (`docker cp`); left out of the first version.

use std::ffi::OsString;

use serde_json::{Map, Value};

use crate::i18n::t;

/// `[docker]`: which program to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockerConfig {
    /// `command`: the program (a name looked up on `PATH`, or an absolute
    /// path). None: `docker`, else `podman`.
    pub command: Option<String>,
}

/// `[docker]`, read leniently: a wrong type is a warning, never an error.
pub fn resolve_docker(v: Option<&toml::Value>) -> (DockerConfig, Vec<String>) {
    let mut out = DockerConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: docker는 [docker] 표여야 함, 무시",
            "config: docker must be a [docker] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        if key != "command" {
            warnings.push(crate::tr!(
                "config: [docker]의 알 수 없는 키 '{key}' 무시",
                "config: ignoring unknown [docker] key '{key}'"
            ));
            continue;
        }
        match val.as_str().map(str::trim) {
            Some("") => {}
            Some(s) if usable_program(s) => out.command = Some(s.to_string()),
            _ => warnings.push(crate::tr!(
                "config: [docker] command는 프로그램 이름 하나(공백 없음, 경로는 절대 경로)여야 함, 무시",
                "config: [docker] command must be one program (no spaces; a path must be absolute), ignored"
            )),
        }
    }
    (out, warnings)
}

/// One word that names a program: not an option, no space or control
/// character, and a path only when it is absolute (a relative one would
/// depend on the folder the panel is in).
fn usable_program(s: &str) -> bool {
    let sep = s.contains('/') || (cfg!(windows) && s.contains('\\'));
    !s.starts_with('-')
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        && (!sep || std::path::Path::new(s).is_absolute())
}

/// What a container is doing, from docker's `State` word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Paused,
    Restarting,
    Created,
    Exited,
    Dead,
    Removing,
    Other,
}

impl State {
    pub fn from_text(s: &str) -> State {
        match s.trim().to_ascii_lowercase().as_str() {
            "running" => State::Running,
            "paused" => State::Paused,
            "restarting" => State::Restarting,
            "created" => State::Created,
            "exited" => State::Exited,
            "dead" => State::Dead,
            "removing" => State::Removing,
            _ => State::Other,
        }
    }

    /// The state from a `Status` text (`Up 2 hours`, `Exited (0) 3 days
    /// ago`), for a listing that has no `State`.
    fn from_status(status: &str) -> State {
        let s = status.trim();
        if s.starts_with("Up") {
            if s.contains("(Paused)") {
                State::Paused
            } else {
                State::Running
            }
        } else if s.starts_with("Exited") {
            State::Exited
        } else if s.starts_with("Created") {
            State::Created
        } else if s.starts_with("Restarting") {
            State::Restarting
        } else if s.starts_with("Dead") {
            State::Dead
        } else {
            State::Other
        }
    }

    /// `docker rm` refuses these without `-f`.
    pub fn is_live(self) -> bool {
        matches!(self, State::Running | State::Paused | State::Restarting)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    /// Validated: 12 to 64 lowercase hex digits.
    pub id: String,
    pub name: String,
    pub image: String,
    /// `Up 2 hours`, `Exited (0) 3 days ago`.
    pub status: String,
    pub state: State,
    pub ports: String,
    pub created: String,
    pub running_for: String,
    /// The compose project or the swarm stack it belongs to.
    pub stack: Option<String>,
}

/// The labels that name a container's stack: compose, `docker stack deploy`,
/// podman-compose.
const STACK_LABELS: [&str; 3] = [
    "com.docker.compose.project",
    "com.docker.stack.namespace",
    "io.podman.compose.project",
];
/// Characters kept of a stack's name.
const MAX_STACK: usize = 128;

/// The stack among a container's labels: docker prints them as one text
/// (`a=b,c=d`), podman as an object. (A value with a comma in it can look like
/// another label: the name is shown and grouped by, never put in a command.)
fn stack_of(labels: Option<&Value>) -> Option<String> {
    let value = |label: &str| match labels? {
        Value::String(s) => s
            .split(',')
            .find_map(|l| l.trim_start().strip_prefix(label)?.strip_prefix('=')),
        Value::Object(o) => o.get(label)?.as_str(),
        _ => None,
    };
    STACK_LABELS
        .iter()
        .filter_map(|l| value(l))
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(|v| clip(v, MAX_STACK))
}

/// What one `ps` printed: the containers, and the lines that were not one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub containers: Vec<Container>,
    pub notes: Vec<String>,
}

/// The longest line of `ps` output that is parsed.
pub const MAX_LINE: usize = 256 * 1024;
/// Containers listed at most.
pub const MAX_ROWS: usize = 5000;
/// Characters kept of one field.
const MAX_FIELD: usize = 1024;
/// Notes kept; the rest is counted.
const MAX_NOTES: usize = 5;

pub(crate) struct Notes {
    kept: Vec<String>,
    more: usize,
}

impl Notes {
    pub(crate) fn new() -> Self {
        Self {
            kept: Vec::new(),
            more: 0,
        }
    }

    pub(crate) fn add(&mut self, note: String) {
        if self.kept.len() < MAX_NOTES {
            self.kept.push(note);
        } else {
            self.more += 1;
        }
    }

    pub(crate) fn finish(mut self) -> Vec<String> {
        if self.more > 0 {
            let n = self.more;
            self.kept.push(crate::tr!("…외 {n}개", "…and {n} more"));
        }
        self.kept
    }
}

/// The lines of `ps --format '{{json .}}'` (docker; podman prints the same,
/// or one JSON array) as containers. A line that is not one becomes a note
/// (docker's own warnings come this way); nothing here fails.
pub fn parse_ps(out: &[u8]) -> Listing {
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
        let objects: Vec<Value> = match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(o)) => vec![Value::Object(o)],
            Ok(Value::Array(a)) => a,
            _ => {
                notes.add(clip(&line.chars().take(120).collect::<String>(), 120));
                continue;
            }
        };
        for obj in objects {
            let Value::Object(o) = obj else {
                notes.add(t("컨테이너가 아닌 항목", "An entry that is no container").into());
                continue;
            };
            if list.containers.len() >= MAX_ROWS {
                if !full {
                    full = true;
                    notes.add(crate::tr!(
                        "목록을 {MAX_ROWS}개에서 자름",
                        "List cut at {MAX_ROWS}"
                    ));
                }
                continue;
            }
            match container_of(&o) {
                Ok(c) => list.containers.push(c),
                Err(why) => notes.add(why),
            }
        }
    }
    list.notes = notes.finish();
    list
}

pub(crate) fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The field named by one of `names` (any letter case).
fn field<'a>(o: &'a Map<String, Value>, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|n| {
        o.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v)
    })
}

fn text_of(v: Option<&Value>) -> String {
    clip(&value_text(v), MAX_FIELD)
}

fn value_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| value_text(Some(x)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::Object(o)) => port_text(o),
        _ => String::new(),
    }
}

/// podman's port object as docker writes it: `127.0.0.1:8080->80/tcp`.
fn port_text(o: &Map<String, Value>) -> String {
    let num = |k: &str| o.get(k).and_then(Value::as_u64);
    let Some(container) = num("container_port") else {
        return String::new();
    };
    let proto = o.get("protocol").and_then(Value::as_str).unwrap_or("tcp");
    match num("host_port").filter(|p| *p != 0) {
        Some(host) => {
            let ip = o
                .get("host_ip")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or(String::new(), |ip| format!("{ip}:"));
            format!("{ip}{host}->{container}/{proto}")
        }
        None => format!("{container}/{proto}"),
    }
}

fn container_of(o: &Map<String, Value>) -> Result<Container, String> {
    let id = value_text(field(o, &["ID", "Id"]));
    if !valid_id(&id) {
        let shown: String = id.chars().take(20).collect();
        return Err(crate::tr!(
            "예상 밖의 ID를 가진 컨테이너를 건너뜀: {shown}",
            "Skipped a container with an unexpected id: {shown}"
        ));
    }
    let mut name = text_of(field(o, &["Names", "Name"]));
    if let Some(rest) = name.strip_prefix('/') {
        name = rest.to_string();
    }
    let status = text_of(field(o, &["Status"]));
    let state_word = text_of(field(o, &["State"]));
    let state = match State::from_text(&state_word) {
        State::Other => State::from_status(&status),
        s => s,
    };
    Ok(Container {
        id,
        name,
        image: text_of(field(o, &["Image"])),
        status,
        state,
        ports: text_of(field(o, &["Ports"])),
        created: text_of(field(o, &["CreatedAt", "Created"])),
        running_for: text_of(field(o, &["RunningFor"])),
        stack: stack_of(field(o, &["Labels"])),
    })
}

/// Whether `id` may go into a command: 12 to 64 lowercase hex digits.
pub fn valid_id(id: &str) -> bool {
    (12..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn checked(id: &str) -> Result<(), String> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(t(
            "컨테이너 ID가 올바르지 않아 실행하지 않음",
            "The container id is not valid: nothing was run",
        )
        .into())
    }
}

/// What can be done to a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Start,
    Stop,
    Restart,
    Remove,
    /// `rm -f`: for a container that is running.
    RemoveForce,
}

fn words(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

pub fn ps_args() -> Vec<String> {
    words(&["ps", "-a", "--no-trunc", "--format", "{{json .}}"])
}

pub fn op_args(op: Op, id: &str) -> Result<Vec<String>, String> {
    checked(id)?;
    let mut a = words(match op {
        Op::Start => &["start"],
        Op::Stop => &["stop"],
        Op::Restart => &["restart"],
        Op::Remove => &["rm"],
        Op::RemoveForce => &["rm", "-f"],
    });
    a.push("--".into());
    a.push(id.into());
    Ok(a)
}

pub fn logs_args(id: &str) -> Result<Vec<String>, String> {
    checked(id)?;
    let mut a = words(&["logs", "-f", "--tail", "500", "--"]);
    a.push(id.into());
    Ok(a)
}

/// The shell run inside the container: bash if it has one, else sh.
pub const SHELL_PICK: &str = "command -v bash >/dev/null && exec bash || exec sh";

pub fn exec_args(id: &str) -> Result<Vec<String>, String> {
    checked(id)?;
    let mut a = words(&["exec", "-it", "--"]);
    a.push(id.into());
    a.extend(words(&["sh", "-c", SHELL_PICK]));
    Ok(a)
}

/// The program for this computer: the configured one, else `docker`, else
/// `podman`, as far as `have` finds them.
pub fn local_program(cfg: &DockerConfig, have: &dyn Fn(&str) -> bool) -> Option<String> {
    match &cfg.command {
        Some(c) => have(c).then(|| c.clone()),
        None => ["docker", "podman"]
            .into_iter()
            .find(|p| have(p))
            .map(String::from),
    }
}

pub fn local_argv(program: &str, args: &[String]) -> Vec<OsString> {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(OsString::from)
        .collect()
}

/// The exit code a script for a server ends with when there is no docker.
pub const MISSING_CODE: i32 = 127;

/// Where a server may keep docker when a login shell's `PATH` lacks it
/// (Homebrew, a manual install).
const EXTRA_PATH: &str = "/usr/local/bin:/opt/homebrew/bin";

/// The shell text that runs docker with `args` on a server: the program
/// `command` (else docker, else podman) found with `command -v`, then run
/// with `exec` so that killing the ssh child reaches it. Every word is
/// quoted for `sh`; the text travels through [`crate::remote::login_safe`].
pub fn remote_script(command: Option<&str>, args: &[String]) -> Vec<u8> {
    remote_script_in(command, args, EXTRA_PATH, Mode::Plain)
}

/// What the output of a server's command may be at most (see
/// [`remote_script_capped`]).
pub const OUTPUT_CAP: usize = 16 * 1024 * 1024;

/// How the script runs the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `exec`: the program owns the session (a shell on a terminal).
    Plain,
    /// The output is cut at this many bytes.
    Capped(usize),
    /// Ends when stdin does.
    Follow,
}

/// [`remote_script`] for a command whose output is read whole: cut at
/// [`OUTPUT_CAP`] bytes by the server, the program's exit status kept.
pub fn remote_script_capped(command: Option<&str>, args: &[String]) -> Vec<u8> {
    remote_script_in(command, args, EXTRA_PATH, Mode::Capped(OUTPUT_CAP))
}

/// [`remote_script`] for a command that keeps running (the logs): it ends
/// when its stdin closes, which is what killing the local `ssh` does. A
/// non-tty `ssh` sends no hangup, so without this the program would live on
/// until its next write.
pub fn remote_script_follow(command: Option<&str>, args: &[String]) -> Vec<u8> {
    remote_script_in(command, args, EXTRA_PATH, Mode::Follow)
}

/// The shell text that runs `cmd` with its output cut at `cap` bytes by the
/// server and its exit status kept. The program's status goes down fd 3 into
/// the substitution, its output through `head` to the real stdout (fd 4). A
/// cut is a SIGPIPE (141) for the program, but 141 alone proves nothing (a
/// `head` that ends at once does the same): the reader calls it a cut only
/// when it got the whole cap. A `head` that failed may have lost a short
/// output while the program ended well, so its own failure is
/// [`LOST_CODE`], never the program's status.
pub(crate) fn capped_run(cmd: &str, cap: usize) -> String {
    format!(
        "exec 4>&1; r=$({{ {{ {cmd}; echo $? >&3; }} | head -c {cap} >&4 || echo lost >&3; }} 3>&1); \
case $r in *lost*) echo 'hdir: the output was lost (head failed)' >&2; exit {LOST_CODE} ;; esac; \
exit ${{r:-1}}"
    )
}

/// The exit code of [`capped_run`] when the output did not come through.
pub(crate) const LOST_CODE: i32 = 74;

/// What is said then, whatever else the server wrote.
pub(crate) fn lost_msg() -> String {
    t(
        "서버에서 출력을 받지 못함 (head가 실패함)",
        "The output of the server was lost (head failed)",
    )
    .into()
}

/// [`remote_script`] with the folders added after the user's `PATH` named
/// (none: `PATH` is left alone).
fn remote_script_in(
    command: Option<&str>,
    args: &[String],
    extra_path: &str,
    mode: Mode,
) -> Vec<u8> {
    let q = |w: &str| String::from_utf8_lossy(&crate::remote::sh_quote(w.as_bytes())).into_owned();
    let find = match command {
        Some(c) => format!("command -v {}", q(c)),
        None => "command -v docker || command -v podman".to_string(),
    };
    let path = if extra_path.is_empty() {
        String::new()
    } else {
        format!("PATH=${{PATH:+$PATH:}}{extra_path}; export PATH; ")
    };
    let words = args.iter().map(|a| q(a)).collect::<Vec<_>>().join(" ");
    let head = format!(
        "{path}D=$({find}) || {{ echo 'hdir: docker not found' >&2; exit {MISSING_CODE}; }}; "
    );
    let run = match mode {
        Mode::Plain => format!("exec \"$D\" {words}"),
        Mode::Capped(cap) => capped_run(&format!("\"$D\" {words}"), cap),
        // ends with its stdin (see `until_stdin_closes`)
        Mode::Follow => String::from_utf8_lossy(&crate::remote::until_stdin_closes(
            format!("\"$D\" {words}").as_bytes(),
        ))
        .into_owned(),
    };
    format!("{head}{run}").into_bytes()
}

/// Why docker did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerError {
    Missing,
    Permission,
    Daemon,
    Other(String),
}

impl DockerError {
    /// The text for the pane; `program` names the command that was asked
    /// for (`None`: docker or podman).
    pub fn message(&self, program: Option<&str>) -> String {
        let name = program.unwrap_or("docker");
        match self {
            DockerError::Missing => match program {
                Some(p) => crate::tr!(
                    "'{p}'을(를) 찾을 수 없음 (설치와 [docker] command를 확인하세요)",
                    "'{p}' was not found (check that it is installed and [docker] command)"
                ),
                None => crate::tr!(
                    "docker(또는 podman)를 찾을 수 없음: 설치돼 있는지 확인하세요",
                    "docker (or podman) was not found: is it installed?"
                ),
            },
            DockerError::Permission => crate::tr!(
                "{name} 소켓에 접근할 권한이 없음: docker 그룹에 속해 있는지 확인하세요",
                "No permission to use the {name} socket: is this user in the docker group?"
            ),
            DockerError::Daemon => crate::tr!(
                "{name} 데몬에 연결할 수 없음: 실행 중인가요?",
                "Cannot connect to the {name} daemon: is it running?"
            ),
            DockerError::Other(m) => m.clone(),
        }
    }

    /// The list is not shown any more (it could not be right).
    pub fn clears(&self) -> bool {
        !matches!(self, DockerError::Other(_))
    }
}

/// What a finished command that failed means.
pub fn classify(code: Option<i32>, stderr: &str) -> DockerError {
    let low = stderr.to_lowercase();
    if code == Some(MISSING_CODE) {
        return DockerError::Missing;
    }
    if code == Some(LOST_CODE) {
        return DockerError::Other(lost_msg());
    }
    if low.contains("permission denied") {
        return DockerError::Permission;
    }
    if low.contains("cannot connect to")
        || low.contains("unable to connect")
        || low.contains("daemon running")
        || low.contains("connection refused")
        || (low.contains("no such file or directory") && low.contains(".sock"))
    {
        return DockerError::Daemon;
    }
    // the program itself could not be started
    if code.is_none() && low.contains("no such file or directory") {
        return DockerError::Missing;
    }
    let first = stderr.lines().map(str::trim).find(|l| !l.is_empty());
    DockerError::Other(match first {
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

    const ID: &str = "3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a";
    const ID2: &str = "aabbccddeeff0011";

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    // ---- ids

    #[test]
    fn an_id_is_12_to_64_lowercase_hex_digits() {
        assert!(valid_id(ID));
        assert!(valid_id("0123456789ab"));
        assert!(valid_id(&"f".repeat(64)));
        for bad in [
            "",
            "0123456789a",
            &"f".repeat(65),
            "0123456789AB",
            "0123456789ag",
            "-rf0123456789",
            "0123456789ab ",
            "0123456789ab\n",
            "0123456789ab;x",
            "sha256:0123456789ab",
            "한글한글한글한글한글한글",
            "$(touch x)abcdef",
        ] {
            assert!(!valid_id(bad), "{bad:?}");
        }
    }

    // ---- builders

    #[test]
    fn ps_asks_for_every_container_untruncated_as_json_lines() {
        assert_eq!(
            ps_args(),
            v(&["ps", "-a", "--no-trunc", "--format", "{{json .}}"])
        );
    }

    #[test]
    fn an_action_puts_the_id_after_a_double_dash() {
        assert_eq!(op_args(Op::Start, ID).unwrap(), v(&["start", "--", ID]));
        assert_eq!(op_args(Op::Stop, ID).unwrap(), v(&["stop", "--", ID]));
        assert_eq!(op_args(Op::Restart, ID).unwrap(), v(&["restart", "--", ID]));
        assert_eq!(op_args(Op::Remove, ID).unwrap(), v(&["rm", "--", ID]));
        assert_eq!(
            op_args(Op::RemoveForce, ID).unwrap(),
            v(&["rm", "-f", "--", ID])
        );
    }

    #[test]
    fn logs_follow_the_last_500_lines_and_exec_picks_a_shell() {
        assert_eq!(
            logs_args(ID).unwrap(),
            v(&["logs", "-f", "--tail", "500", "--", ID])
        );
        assert_eq!(
            exec_args(ID).unwrap(),
            v(&[
                "exec",
                "-it",
                "--",
                ID,
                "sh",
                "-c",
                "command -v bash >/dev/null && exec bash || exec sh"
            ])
        );
    }

    #[test]
    fn a_builder_refuses_an_id_that_is_not_hex() {
        for bad in ["--privileged", "web", "abc", "$(id)0123456789", ""] {
            assert!(op_args(Op::Stop, bad).is_err(), "{bad}");
            assert!(op_args(Op::RemoveForce, bad).is_err(), "{bad}");
            assert!(logs_args(bad).is_err(), "{bad}");
            assert!(exec_args(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_local_argv_is_the_program_then_the_arguments_with_no_shell() {
        let a = local_argv("docker", &op_args(Op::Stop, ID).unwrap());
        assert_eq!(
            a,
            vec![
                OsString::from("docker"),
                "stop".into(),
                "--".into(),
                ID.into()
            ]
        );
    }

    #[test]
    fn the_local_program_is_the_configured_one_or_docker_or_podman() {
        let none = DockerConfig::default();
        let only = |names: &'static [&'static str]| move |p: &str| names.contains(&p);
        assert_eq!(
            local_program(&none, &only(&["docker", "podman"])),
            Some("docker".into())
        );
        assert_eq!(
            local_program(&none, &only(&["podman"])),
            Some("podman".into())
        );
        assert_eq!(local_program(&none, &only(&[])), None);
        let cfg = DockerConfig {
            command: Some("nerdctl".into()),
        };
        assert_eq!(
            local_program(&cfg, &only(&["nerdctl", "docker"])),
            Some("nerdctl".into())
        );
        // a program that was asked for is not swapped for another
        assert_eq!(local_program(&cfg, &only(&["docker", "podman"])), None);
    }

    fn script(command: Option<&str>, args: &[String]) -> String {
        String::from_utf8(remote_script(command, args)).unwrap()
    }

    #[test]
    fn the_remote_script_finds_docker_then_podman_and_quotes_every_word() {
        let s = script(None, &op_args(Op::Stop, ID).unwrap());
        assert!(s.contains("command -v docker || command -v podman"), "{s}");
        assert!(s.contains(&format!("'stop' '--' '{ID}'")), "{s}");
        assert!(s.contains("exit 127"), "{s}");
        let s = script(None, &ps_args());
        assert!(s.contains("'--format' '{{json .}}'"), "{s}");
        // exec has a command with spaces and `&&`: one word
        let s = script(None, &exec_args(ID).unwrap());
        assert!(
            s.ends_with("'sh' '-c' 'command -v bash >/dev/null && exec bash || exec sh'"),
            "{s}"
        );
    }

    #[test]
    fn a_configured_program_goes_in_quoted_and_no_podman_fallback() {
        let s = script(Some("we'ird; rm -rf /"), &ps_args());
        assert!(s.contains("command -v 'we'\\''ird; rm -rf /'"), "{s}");
        assert!(!s.contains("podman"), "{s}");
    }

    #[test]
    fn the_server_may_keep_docker_outside_the_login_path() {
        let s = script(None, &ps_args());
        assert!(s.contains("/usr/local/bin"), "{s}");
        // the folders are put after the user's own, and an empty PATH does
        // not make the current folder part of it
        assert!(s.contains("${PATH:+$PATH:}"), "{s}");
    }

    #[cfg(unix)]
    mod shell {
        use super::*;

        /// The script with no folder added to `PATH`: only the fake programs
        /// in the test's folder can be found, never a real docker.
        fn script(command: Option<&str>, args: &[String]) -> String {
            String::from_utf8(remote_script_in(command, args, "", Mode::Plain)).unwrap()
        }

        /// Run `script` in sh with a `PATH` of the folder only.
        fn run(script: &str, bin: &std::path::Path) -> std::process::Output {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env("PATH", bin)
                .output()
                .unwrap()
        }

        fn fake(dir: &std::path::Path, name: &str, body: &str) {
            let p = dir.join(name);
            crate::testutil::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        }

        #[test]
        fn the_script_runs_the_program_it_found_with_the_arguments_as_they_are() {
            let t = tempfile::tempdir().unwrap();
            fake(
                t.path(),
                "docker",
                "for a in \"$@\"; do echo \"[$a]\"; done",
            );
            let out = run(
                &script(None, &v(&["ps", "--format", "{{json .}}", "a b'c"])),
                t.path(),
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "[ps]\n[--format]\n[{{json .}}]\n[a b'c]\n"
            );
        }

        #[test]
        fn without_docker_it_falls_back_to_podman() {
            let t = tempfile::tempdir().unwrap();
            fake(t.path(), "podman", "echo podman \"$@\"");
            let out = run(&script(None, &v(&["ps"])), t.path());
            assert_eq!(String::from_utf8_lossy(&out.stdout), "podman ps\n");
        }

        fn run_mode(mode: Mode, bin: &std::path::Path) -> std::process::Output {
            let s = String::from_utf8(remote_script_in(None, &v(&["ps"]), "", mode)).unwrap();
            // `head` and `yes` are programs: the system folders come after
            // the fake docker, which is always there to be found first
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&s)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap()
        }

        #[test]
        fn a_capped_script_cuts_the_output_and_keeps_the_exit_status() {
            let t = tempfile::tempdir().unwrap();
            fake(t.path(), "docker", "exec yes line");
            let out = run_mode(Mode::Capped(1000), t.path());
            assert_eq!(out.stdout.len(), 1000, "cut at the cap");
            // the program's own status (SIGPIPE): the reader decides by the
            // bytes it got whether that was the cut
            assert_eq!(out.status.code(), Some(141));
            // short output passes whole, the status is the program's
            fake(t.path(), "docker", "echo short; echo oops >&2; exit 3");
            let out = run_mode(Mode::Capped(1000), t.path());
            assert_eq!(String::from_utf8_lossy(&out.stdout), "short\n");
            assert_eq!(String::from_utf8_lossy(&out.stderr), "oops\n");
            assert_eq!(out.status.code(), Some(3));
        }

        #[test]
        fn a_head_that_is_missing_or_dies_early_is_not_a_cut() {
            let t = tempfile::tempdir().unwrap();
            // builtins only: no `yes`, so no `head` needed to run it
            fake(t.path(), "docker", "while :; do echo line; done");
            // absent: only the folder with the fake docker is on PATH
            let s = String::from_utf8(remote_script_in(None, &v(&["ps"]), "", Mode::Capped(1000)))
                .unwrap();
            let out = run(&s, t.path());
            assert!(out.stdout.is_empty());
            assert_ne!(out.status.code(), Some(0), "not a success");
            // a head that ends at once
            fake(t.path(), "head", "exit 0");
            let out = run_mode(Mode::Capped(1000), t.path());
            assert!(out.stdout.is_empty());
            assert_eq!(out.status.code(), Some(141), "the real status stays");
        }

        /// A short output is in the pipe before `head` is seen to fail, and
        /// the program ends well: the lost output is no empty answer.
        #[test]
        fn a_short_output_that_a_failed_head_lost_is_not_a_success() {
            let t = tempfile::tempdir().unwrap();
            for (program, head) in [
                ("echo short", "exit 1"),
                ("echo short", "kill -9 $$"),
                ("echo short; exit 3", "exit 1"),
                ("exit 0", "exit 1"),
            ] {
                fake(t.path(), "docker", program);
                fake(t.path(), "head", head);
                let out = run_mode(Mode::Capped(1000), t.path());
                assert_eq!(out.status.code(), Some(74), "{program}, {head}: {out:?}");
                let said = String::from_utf8_lossy(&out.stderr);
                assert!(said.contains("hdir: the output was lost"), "{said}");
            }
        }

        #[test]
        fn a_follow_script_ends_when_its_stdin_closes() {
            let t = tempfile::tempdir().unwrap();
            fake(t.path(), "docker", "exec sleep 60");
            let s =
                String::from_utf8(remote_script_in(None, &v(&["logs"]), "", Mode::Follow)).unwrap();
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&s)
                .env("PATH", format!("{}:/usr/bin:/bin", t.path().display()))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(
                child.try_wait().unwrap().is_none(),
                "runs while stdin is open"
            );
            drop(child.stdin.take());
            let start = std::time::Instant::now();
            let ended = loop {
                if child.try_wait().unwrap().is_some() {
                    break true;
                }
                if start.elapsed() > std::time::Duration::from_secs(30) {
                    break false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            if !ended {
                let _ = child.kill();
            }
            assert!(ended, "the program was left running");
        }

        #[test]
        fn a_missing_program_ends_with_127_and_says_so() {
            let t = tempfile::tempdir().unwrap();
            let out = run(
                &script(Some("hdir-no-such-container-tool"), &ps_args()),
                t.path(),
            );
            assert_eq!(out.status.code(), Some(MISSING_CODE));
            assert!(String::from_utf8_lossy(&out.stderr).contains("not found"));
        }

        #[test]
        fn a_hostile_program_name_is_not_run_as_a_command() {
            let t = tempfile::tempdir().unwrap();
            let mark = t.path().join("pwned");
            let evil = format!("x'; touch '{}'; '", mark.display());
            let out = run(&script(Some(&evil), &ps_args()), t.path());
            assert_eq!(out.status.code(), Some(MISSING_CODE));
            assert!(!mark.exists());
        }
    }

    // ---- why it failed

    #[test]
    fn classify_tells_a_missing_program_a_denied_socket_and_a_stopped_daemon() {
        let denied = "permission denied while trying to connect to the Docker daemon socket at \
            unix:///var/run/docker.sock: Get \"http://%2Fvar%2Frun%2Fdocker.sock/v1.43/containers/json?all=1\": \
            dial unix /var/run/docker.sock: connect: permission denied";
        assert_eq!(classify(Some(1), denied), DockerError::Permission);
        let down = "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. \
            Is the docker daemon running?";
        assert_eq!(classify(Some(1), down), DockerError::Daemon);
        let podman = "Cannot connect to Podman. Please verify your connection to the Linux \
            system using `podman system connection list`";
        assert_eq!(classify(Some(125), podman), DockerError::Daemon);
        assert_eq!(classify(Some(MISSING_CODE), ""), DockerError::Missing);
        // whatever the program had said before
        let lost = classify(Some(LOST_CODE), "a warning\nhdir: the output was lost");
        assert_eq!(lost, DockerError::Other(lost_msg()));
        assert_eq!(
            classify(None, "docker: No such file or directory (os error 2)"),
            DockerError::Missing
        );
        assert_eq!(
            classify(Some(1), "Error response from daemon: boom\nsecond"),
            DockerError::Other("Error response from daemon: boom".into())
        );
        match classify(Some(3), "") {
            DockerError::Other(m) => assert!(m.contains('3'), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_messages_say_what_to_do_and_name_the_program_asked_for() {
        for (e, word) in [
            (DockerError::Missing, "docker"),
            (DockerError::Permission, "docker"),
            (DockerError::Daemon, "docker"),
        ] {
            let m = e.message(None);
            assert!(m.to_lowercase().contains(word), "{m}");
        }
        assert!(
            DockerError::Missing
                .message(Some("nerdctl"))
                .contains("nerdctl")
        );
        assert_eq!(
            DockerError::Other("boom".into()).message(None),
            "boom".to_string()
        );
        assert!(DockerError::Permission.clears());
        assert!(DockerError::Missing.clears());
        assert!(DockerError::Daemon.clears());
        assert!(!DockerError::Other("x".into()).clears());
    }

    // ---- the list

    /// What `docker ps -a --no-trunc --format '{{json .}}'` prints (one
    /// container per line).
    fn docker_line(id: &str, name: &str, state: &str) -> String {
        format!(
            "{{\"Command\":\"\\\"/docker-entrypoint.…\\\"\",\"CreatedAt\":\"2024-05-01 10:00:00 +0900 KST\",\
\"ID\":\"{id}\",\"Image\":\"nginx:latest\",\"Labels\":\"a=b\",\"LocalVolumes\":\"0\",\"Mounts\":\"\",\
\"Names\":\"{name}\",\"Networks\":\"bridge\",\"Ports\":\"0.0.0.0:8080->80/tcp, :::8080->80/tcp\",\
\"RunningFor\":\"2 hours ago\",\"Size\":\"0B\",\"State\":\"{state}\",\"Status\":\"Up 2 hours\"}}"
        )
    }

    #[test]
    fn a_docker_line_becomes_a_container() {
        let l = parse_ps(docker_line(ID, "web", "running").as_bytes());
        assert!(l.notes.is_empty(), "{:?}", l.notes);
        assert_eq!(
            l.containers,
            vec![Container {
                id: ID.into(),
                name: "web".into(),
                image: "nginx:latest".into(),
                status: "Up 2 hours".into(),
                state: State::Running,
                ports: "0.0.0.0:8080->80/tcp, :::8080->80/tcp".into(),
                created: "2024-05-01 10:00:00 +0900 KST".into(),
                running_for: "2 hours ago".into(),
                stack: None,
            }]
        );
    }

    #[test]
    fn the_stack_comes_from_the_labels_of_compose_swarm_and_podman() {
        let of = |labels: &str| {
            let line = docker_line(ID, "web", "running").replace("\"a=b\"", labels);
            let l = parse_ps(line.as_bytes());
            assert!(l.notes.is_empty(), "{labels}: {:?}", l.notes);
            l.containers[0].stack.clone()
        };
        for (labels, want) in [
            ("\"com.docker.compose.project=shop\"", Some("shop")),
            // a label whose name goes on is another one
            (
                "\"com.docker.compose.project.config_files=/a.yml,/b.yml,x=1,com.docker.compose.project=shop\"",
                Some("shop"),
            ),
            ("\"a=b,com.docker.stack.namespace=prod\"", Some("prod")),
            ("{\"io.podman.compose.project\":\"pod\"}", Some("pod")),
            ("{\"com.docker.compose.project\":\"both\"}", Some("both")),
            ("\"com.docker.compose.project=\"", None),
            ("\"\"", None),
            ("null", None),
            ("[1]", None),
        ] {
            assert_eq!(of(labels).as_deref(), want, "{labels}");
        }
        // labels longer than a field that is shown are read to the end
        let long = format!("\"x={},com.docker.compose.project=far\"", "y".repeat(5000));
        assert_eq!(of(&long).as_deref(), Some("far"));
        let name = format!("\"com.docker.compose.project={}\"", "n".repeat(500));
        assert_eq!(of(&name).unwrap().len(), MAX_STACK);
    }

    #[test]
    fn a_podman_line_has_other_names_and_shapes() {
        // `Id`, `Names` and `Ports` are lists, `Created` is a number
        let line = format!(
            "{{\"Id\":\"{ID2}\",\"Names\":[\"db\",\"db-alias\"],\"Image\":\"docker.io/library/postgres:16\",\
\"State\":\"exited\",\"Status\":\"Exited (0) 3 days ago\",\"Created\":1714525200,\
\"Ports\":[{{\"host_ip\":\"\",\"container_port\":5432,\"host_port\":15432,\"range\":1,\"protocol\":\"tcp\"}},\
{{\"host_ip\":\"127.0.0.1\",\"container_port\":80,\"host_port\":8080,\"range\":1,\"protocol\":\"tcp\"}}]}}"
        );
        let l = parse_ps(line.as_bytes());
        assert!(l.notes.is_empty(), "{:?}", l.notes);
        let c = &l.containers[0];
        assert_eq!(c.id, ID2);
        assert_eq!(c.name, "db, db-alias");
        assert_eq!(c.state, State::Exited);
        assert_eq!(c.ports, "15432->5432/tcp, 127.0.0.1:8080->80/tcp");
        assert_eq!(c.created, "1714525200");
        assert_eq!(c.image, "docker.io/library/postgres:16");
    }

    #[test]
    fn podman_may_print_one_array() {
        let line = format!(
            "[{{\"Id\":\"{ID}\",\"Names\":[\"a\"],\"State\":\"running\"}},{{\"Id\":\"{ID2}\",\"Names\":[\"b\"],\"State\":\"paused\"}}]"
        );
        let l = parse_ps(line.as_bytes());
        let names: Vec<_> = l.containers.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(l.containers[1].state, State::Paused);
    }

    #[test]
    fn a_missing_field_is_empty_and_null_is_empty() {
        let line = format!("{{\"ID\":\"{ID}\",\"Names\":\"x\",\"Ports\":null,\"Image\":null}}");
        let l = parse_ps(line.as_bytes());
        let c = &l.containers[0];
        assert_eq!(
            (c.image.as_str(), c.status.as_str(), c.ports.as_str()),
            ("", "", "")
        );
        assert_eq!(c.state, State::Other);
        // the state may be told by the status alone
        let line = format!("{{\"ID\":\"{ID}\",\"Names\":\"x\",\"Status\":\"Up 3 minutes\"}}");
        assert_eq!(
            parse_ps(line.as_bytes()).containers[0].state,
            State::Running
        );
        let line =
            format!("{{\"ID\":\"{ID}\",\"Names\":\"x\",\"Status\":\"Exited (1) 3 days ago\"}}");
        assert_eq!(parse_ps(line.as_bytes()).containers[0].state, State::Exited);
    }

    #[test]
    fn the_states_are_told_apart_and_only_the_live_ones_need_force() {
        for (word, st, live) in [
            ("running", State::Running, true),
            ("paused", State::Paused, true),
            ("restarting", State::Restarting, true),
            ("created", State::Created, false),
            ("exited", State::Exited, false),
            ("dead", State::Dead, false),
            ("removing", State::Removing, false),
            ("RUNNING", State::Running, true),
            ("whatever", State::Other, false),
        ] {
            assert_eq!(State::from_text(word), st, "{word}");
            assert_eq!(st.is_live(), live, "{word}");
        }
    }

    #[test]
    fn a_warning_line_among_the_rows_is_a_note_and_the_rows_stay() {
        let text = format!(
            "WARNING: Error loading config file: /root/.docker/config.json: permission denied\n{}\n\n{}\n",
            docker_line(ID, "web", "running"),
            docker_line(ID2, "한글 컨테이너", "exited"),
        );
        let l = parse_ps(text.as_bytes());
        assert_eq!(l.containers.len(), 2);
        assert_eq!(l.containers[1].name, "한글 컨테이너");
        assert_eq!(l.notes.len(), 1);
        assert!(l.notes[0].contains("WARNING"), "{:?}", l.notes);
        // a JSON line that is not an object is no container either
        let l = parse_ps(b"[1,2]\n\"x\"\n42\n{\"a\":1}\n");
        assert!(l.containers.is_empty());
        assert!(!l.notes.is_empty());
    }

    #[test]
    fn a_huge_line_is_skipped_with_a_note_and_the_rest_is_read() {
        let huge = format!(
            "{{\"ID\":\"{ID}\",\"Names\":\"{}\"}}",
            "x".repeat(MAX_LINE + 10)
        );
        let text = format!("{huge}\n{}\n", docker_line(ID2, "ok", "running"));
        let l = parse_ps(text.as_bytes());
        assert_eq!(l.containers.len(), 1);
        assert_eq!(l.containers[0].name, "ok");
        assert_eq!(l.notes.len(), 1);
        // a field is cut to a length the screen can hold
        let long = format!(
            "{{\"ID\":\"{ID}\",\"Names\":\"{}\",\"Image\":\"i\"}}",
            "n".repeat(5000)
        );
        let l = parse_ps(long.as_bytes());
        assert!(l.containers[0].name.chars().count() <= 1024);
    }

    #[test]
    fn a_row_with_an_id_that_is_no_hex_is_left_out() {
        let text = format!(
            "{}\n{}\n{}\n",
            docker_line("--privileged", "evil", "running"),
            docker_line("$(touch x)abcdef", "evil2", "running"),
            docker_line(ID, "good", "running")
        );
        let l = parse_ps(text.as_bytes());
        assert_eq!(l.containers.len(), 1);
        assert_eq!(l.containers[0].name, "good");
        assert_eq!(l.notes.len(), 2, "{:?}", l.notes);
    }

    #[test]
    fn odd_names_and_many_notes_stay_bounded() {
        let l = parse_ps(
            format!("{{\"ID\":\"{ID}\",\"Names\":\"a\\nb\\u001b[31m\\\"q\\\"\",\"Image\":\"x\"}}")
                .as_bytes(),
        );
        // kept as it is: the screen makes it safe where it draws
        assert_eq!(l.containers[0].name, "a\nb\u{1b}[31m\"q\"");
        let junk = "junk\n".repeat(100);
        let l = parse_ps(junk.as_bytes());
        assert!(l.notes.len() <= 6, "{}", l.notes.len());
        // the rows are capped too
        let rows: String = (0..MAX_ROWS + 5)
            .map(|i| {
                format!(
                    "{}\n",
                    docker_line(&format!("{i:012x}"), &format!("c{i}"), "exited")
                )
            })
            .collect();
        let l = parse_ps(rows.as_bytes());
        assert_eq!(l.containers.len(), MAX_ROWS);
        assert!(!l.notes.is_empty());
    }

    #[test]
    fn output_that_is_not_utf8_does_not_stop_the_list() {
        let mut bytes = docker_line(ID, "web", "running").into_bytes();
        bytes.extend_from_slice(b"\n\xff\xfe\n");
        let l = parse_ps(&bytes);
        assert_eq!(l.containers.len(), 1);
    }

    // ---- [docker]

    fn cfg(text: &str) -> (DockerConfig, Vec<String>) {
        let v: toml::Value = toml::from_str(text).unwrap();
        resolve_docker(v.get("docker"))
    }

    #[test]
    fn the_docker_setting_is_one_program_and_bad_values_warn() {
        assert_eq!(resolve_docker(None), (DockerConfig::default(), vec![]));
        let (c, w) = cfg("[docker]\ncommand = \"podman\"\n");
        assert_eq!(c.command.as_deref(), Some("podman"));
        assert!(w.is_empty());
        let (c, w) = cfg("[docker]\ncommand = \"/usr/local/bin/my docker\"\n");
        assert_eq!(c.command, None);
        assert_eq!(w.len(), 1, "a space: not one program");
        let (c, w) = cfg("[docker]\ncommand = 3\nother = 1\n");
        assert_eq!(c.command, None);
        assert_eq!(w.len(), 2);
        let (c, w) = cfg("[docker]\ncommand = \"  \"\n");
        assert_eq!((c.command, w.len()), (None, 0), "empty is nothing");
        let (c, w) = cfg("docker = \"podman\"\n");
        assert_eq!((c.command, w.len()), (None, 1));
        let (c, w) = cfg("[docker]\ncommand = \"-rf\"\n");
        assert_eq!(c.command, None, "an option is not a program");
        assert_eq!(w.len(), 1);
    }
}
