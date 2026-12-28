//! What `crontab` and the system's job sources say (HDIR-326): the commands,
//! telling an empty crontab from a failed read, the checks around a write,
//! `/etc/crontab`-style files and systemd timers. Pure; see `docs/cron.md`.

use std::ffi::OsString;

use crate::cron::{Crontab, Kind, env_setting, kind, split_job};
use crate::docker::clip;
use crate::services::MISSING_CODE;
use crate::session::CmdOutput;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// No `crontab` program.
    Missing,
    /// `cron.allow`/`cron.deny` or PAM.
    Refused(String),
    /// macOS privacy: "Operation not permitted".
    Privacy,
    /// Not the whole output.
    Cut,
    /// Anything else, a timeout among them.
    Other(String),
}

impl ReadError {
    pub fn message(&self) -> String {
        match self {
            ReadError::Missing => crate::tr!("crontab을 찾을 수 없음", "crontab was not found"),
            ReadError::Refused(why) => crate::tr!(
                "이 사용자는 crontab을 쓸 수 없음 (cron.allow / cron.deny): {why}",
                "This user may not use crontab (cron.allow / cron.deny): {why}"
            ),
            ReadError::Privacy => crate::tr!(
                "crontab이 허용되지 않음(Operation not permitted). macOS라면 개인정보 보호 설정의 전체 디스크 접근에서 터미널(또는 hdir.app)을 허용",
                "crontab: Operation not permitted. On macOS this is Privacy: allow the terminal (or hdir.app) under Full Disk Access"
            ),
            ReadError::Cut => crate::tr!(
                "crontab이 너무 커서 다 읽지 못함",
                "The crontab is too large to be read whole"
            ),
            ReadError::Other(why) => crate::tr!(
                "crontab을 읽지 못함: {why}",
                "Could not read the crontab: {why}"
            ),
        }
    }
}

/// What `crontab -l` came to. Only `Empty` and `Content` allow a write.
#[derive(Clone, PartialEq, Eq)]
pub enum Read {
    /// "no crontab for USER".
    Empty,
    Content(Vec<u8>),
    Failed(ReadError),
}

impl std::fmt::Debug for Read {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Read::Empty => f.write_str("Empty"),
            Read::Content(b) => write!(f, "Content({} bytes)", b.len()),
            Read::Failed(e) => write!(f, "Failed({e:?})"),
        }
    }
}

/// The first line of stderr, or the exit code.
fn said(out: &CmdOutput) -> String {
    let text = String::from_utf8_lossy(&out.stderr);
    match text.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(l) => clip(l, 300),
        None => match out.code {
            Some(c) => crate::tr!("종료 코드 {c}", "exit code {c}"),
            None => crate::tr!("실행하지 못함", "could not run"),
        },
    }
}

fn failure(out: &CmdOutput) -> ReadError {
    let low = String::from_utf8_lossy(&out.stderr).to_lowercase();
    if out.code == Some(MISSING_CODE) {
        ReadError::Missing
    } else if out.code == Some(crate::docker::LOST_CODE) {
        ReadError::Other(crate::docker::lost_msg())
    } else if low.contains("operation not permitted") {
        ReadError::Privacy
    } else if low.contains("not allowed") || low.starts_with("pam ") {
        ReadError::Refused(said(out))
    } else {
        ReadError::Other(said(out))
    }
}

/// `[crontab: ]no crontab for USER`, the whole of stderr.
fn says_no_crontab(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr);
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let line = line.strip_prefix("crontab: ").unwrap_or(line);
    line.strip_prefix("no crontab for ")
        .is_some_and(|user| !user.is_empty() && !user.contains(char::is_whitespace))
}

/// `stderr` without the lines `ssh` itself puts beside a command's words (a
/// stale control socket, a warning about the link): none of them is why a
/// command failed.
pub fn without_ssh_noise(stderr: &[u8]) -> Vec<u8> {
    const NOISE: [&[u8]; 6] = [
        b"Control socket connect(",
        b"ControlSocket ",
        b"mux_",
        b"muxclient:",
        b"** ",
        b"Warning: Permanently added ",
    ];
    stderr
        .split_inclusive(|&b| b == b'\n')
        .filter(|line| !NOISE.iter().any(|n| line.starts_with(n)))
        .flatten()
        .copied()
        .collect()
}

/// `cap`: output of this length or more may have been cut.
pub fn classify_read(out: &CmdOutput, cap: usize) -> Read {
    if out.stdout.len() >= cap {
        return Read::Failed(ReadError::Cut);
    }
    if out.code == Some(0) {
        return Read::Content(out.stdout.clone());
    }
    let out = CmdOutput {
        code: out.code,
        stdout: out.stdout.clone(),
        stderr: without_ssh_noise(&out.stderr),
    };
    match out.code {
        Some(1) if out.stdout.is_empty() && says_no_crontab(&out.stderr) => Read::Empty,
        _ => Read::Failed(failure(&out)),
    }
}

/// Why nothing is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteRefusal {
    Changed,
    Unreadable(ReadError),
    /// The new content is empty and nobody asked for that.
    Empty,
    /// This place cannot be written, and why.
    NotAllowed(String),
    Unwritable(Unwritable),
}

impl WriteRefusal {
    pub fn message(&self) -> String {
        match self {
            WriteRefusal::Changed => crate::tr!(
                "crontab이 그사이에 바뀜: 다시 읽은 뒤 해야 함",
                "The crontab changed meanwhile: reload first"
            ),
            WriteRefusal::Unreadable(e) => e.message(),
            WriteRefusal::NotAllowed(why) => why.clone(),
            WriteRefusal::Unwritable(u) => u.message(),
            WriteRefusal::Empty => crate::tr!(
                "빈 내용은 crontab을 모두 지우므로 설치하지 않음",
                "Not installed: empty content would empty the whole crontab"
            ),
        }
    }
}

/// The bytes of a read that succeeded.
fn bytes_of(r: &Read) -> Result<&[u8], WriteRefusal> {
    match r {
        Read::Empty => Ok(b""),
        Read::Content(b) => Ok(b),
        Read::Failed(e) => Err(WriteRefusal::Unreadable(e.clone())),
    }
}

/// Just before writing: is it still what was loaded?
pub fn check_unchanged(loaded: &Read, now: &Read) -> Result<(), WriteRefusal> {
    if bytes_of(loaded)? == bytes_of(now)? {
        Ok(())
    } else {
        Err(WriteRefusal::Changed)
    }
}

/// After writing: does it read back as written?
pub fn verify(written: &[u8], now: &Read) -> Result<(), WriteRefusal> {
    if bytes_of(now)? == written {
        Ok(())
    } else {
        Err(WriteRefusal::Changed)
    }
}

/// What a failed install says: only lines known to be diagnostics, never an
/// echo of the crontab.
pub fn install_error(out: &CmdOutput) -> String {
    match failure(out) {
        ReadError::Other(_) => {
            let text = String::from_utf8_lossy(&out.stderr);
            let why = text
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with('"') && l.contains("\":"))
                .or_else(|| {
                    text.lines().map(str::trim).find(|l| {
                        l.contains("errors in crontab file") || l.contains("Invalid crontab file")
                    })
                })
                .map(|l| clip(l, 200))
                .unwrap_or_else(|| match out.code {
                    Some(c) => crate::tr!("종료 코드 {c}", "exit code {c}"),
                    None => crate::tr!("시간 초과 또는 실행 실패", "timed out or could not run"),
                });
            crate::tr!(
                "crontab을 설치하지 못함: {why}",
                "Could not install the crontab: {why}"
            )
        }
        e => e.message(),
    }
}

fn words(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

pub fn list_args() -> Vec<String> {
    words(&["crontab", "-l"])
}

/// `crontab -`: the text comes on stdin, never in an argument.
pub fn install_stdin_args() -> Vec<String> {
    words(&["crontab", "-"])
}

/// The argv that runs `argv` on this computer with plain messages.
pub fn local_argv(argv: &[String]) -> Vec<OsString> {
    ["env", "LC_ALL=C"]
        .into_iter()
        .map(OsString::from)
        .chain(argv.iter().map(OsString::from))
        .collect()
}

pub fn timers_args(user: bool) -> Vec<String> {
    let mut a = words(&["systemctl"]);
    if user {
        a.push("--user".into());
    }
    a.extend(words(&[
        "list-timers",
        "--all",
        "--no-legend",
        "--no-pager",
    ]));
    a
}

/// FNV-1a: the same for every hdir, to tell apart names made plain.
pub fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The name of the backup made before a write.
pub fn backup_name(unix: i64, server: Option<(&str, &str)>, seq: u32) -> String {
    let (y, mo, d, h, mi, s) = utc_parts(unix);
    // `server`: its name (to be read) and its key. A server's part holds a
    // `~`, which no name keeps: none is taken for "local" or for another.
    let host = server.map_or_else(
        || "local".to_string(),
        |(name, key)| {
            let plain: String = name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || matches!(c, '.' | '-') {
                        c
                    } else {
                        '_'
                    }
                })
                .take(40)
                .collect();
            format!("{plain}~{:016x}", fnv(&format!("{name}\0{key}")))
        },
    );
    format!("crontab-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}Z-{host}-{seq:02}")
}

fn utc_parts(unix: i64) -> (i64, u32, u32, i64, i64, i64) {
    let (y, mo, d) = crate::cron_schedule::civil_from_days(unix.div_euclid(86_400));
    let secs = unix.rem_euclid(86_400);
    (y, mo, d, secs / 3600, secs % 3600 / 60, secs % 60)
}

/// Whether cron reads this file of `/etc/cron.d`, by what the containers
/// did: Debian and Ubuntu only names of letters, digits, `_` and `-`; cronie
/// all but `.hidden`, `#name`, `name~` and rpm leftovers (`a.bak`, `a.swp`,
/// `a,v` are run).
pub fn cron_d_name(name: &str, family: Family) -> bool {
    match family {
        Family::Debian => {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }
        Family::Cronie => {
            !name.is_empty()
                && !name.starts_with(['.', '#'])
                && ![".rpmsave", ".rpmorig", ".rpmnew", "~"]
                    .iter()
                    .any(|end| name.ends_with(end))
        }
    }
}

/// A job of `/etc/crontab` or `/etc/cron.d/*` (read-only).
#[derive(Clone, PartialEq, Eq)]
pub struct SystemJob {
    pub source: String,
    pub schedule: String,
    pub user: String,
    pub command: Vec<u8>,
    pub comment: Option<String>,
    /// The `CRON_TZ` above it in its file.
    pub cron_tz: Option<String>,
}

impl std::fmt::Debug for SystemJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemJob")
            .field("source", &self.source)
            .field("schedule", &self.schedule)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

pub fn parse_system_crontab(source: &str, bytes: &[u8]) -> Vec<SystemJob> {
    let tab = Crontab::parse(bytes);
    let mut out = Vec::new();
    let mut cron_tz = None;
    for (line, body) in (0..tab.len()).filter_map(|i| tab.body(i).map(|b| (i, b))) {
        if let Some(p) = split_job(body, true) {
            out.push(SystemJob {
                source: source.to_string(),
                schedule: p.schedule.to_string(),
                user: p.user.unwrap_or_default().to_string(),
                command: p.command.to_vec(),
                comment: tab.name_comment(line).map(|(_, text)| clip(&text, 200)),
                cron_tz: cron_tz.clone(),
            });
        }
        if kind(body) == Kind::Env
            && let Some((name, value)) = env_setting(body)
            && name == "CRON_TZ"
        {
            cron_tz = (!value.is_empty()).then_some(value);
        }
    }
    out
}

/// A line of `systemctl list-timers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timer {
    pub unit: String,
    pub activates: String,
    /// As systemd printed it; `None` when nothing is scheduled.
    pub next: Option<String>,
}

/// `YYYY-MM-DD`.
fn is_date(w: &str) -> bool {
    w.len() == 10
        && w.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

pub fn parse_timers(out: &[u8]) -> Vec<Timer> {
    String::from_utf8_lossy(out)
        .lines()
        .filter_map(|line| {
            let w: Vec<&str> = line.split_whitespace().collect();
            // the times hold spaces: the unit is found from the right
            let at = w.iter().rposition(|w| w.ends_with(".timer"))?;
            let next = (w.get(1).is_some_and(|d| is_date(d)) && at >= 4).then(|| w[..4].join(" "));
            Some(Timer {
                unit: clip(w[at], 256),
                activates: clip(&w[at + 1..].join(" "), 256),
                next,
            })
        })
        .take(1000)
        .collect()
}

/// Which `/etc/cron.d` names cron reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Debian and Ubuntu cron.
    Debian,
    /// cronie (Rocky, Fedora...) and the rest.
    Cronie,
}

/// The warning a successful install printed, if it did.
pub fn install_warning(out: &CmdOutput) -> Option<String> {
    if out.code != Some(0) {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stderr);
    text.lines()
        .map(str::trim)
        .find(|l| l.starts_with("Warning"))
        .map(|l| clip(l, 200))
}

/// Why a crontab cannot be written back as it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unwritable {
    Cr,
    Nul,
}

impl Unwritable {
    pub fn message(self) -> String {
        match self {
            Unwritable::Cr => crate::tr!(
                "읽기 전용: Windows 줄 끝(CR)이 있음. crontab -e로 고칠 것",
                "Read-only: it has Windows line endings (CR); fix it with crontab -e"
            ),
            Unwritable::Nul => crate::tr!(
                "읽기 전용: NUL 바이트가 있음. crontab -e로 고칠 것",
                "Read-only: it holds a NUL byte; fix it with crontab -e"
            ),
        }
    }
}

///
/// Debian 12 and Ubuntu 24.04 print a stored CR as the two characters `\r`,
/// so writing back what `crontab -l` said would change every such line while
/// reading back the same: a line ending in either is not touched. One in the
/// middle of a line is ordinary (`tr -d '\r'`). cron does not run what
/// follows a NUL (Ubuntu), or refuses the file (cronie).
pub fn unwritable(content: &[u8]) -> Option<Unwritable> {
    if content.contains(&0) {
        return Some(Unwritable::Nul);
    }
    content
        .split(|c| *c == b'\n')
        .any(|l| l.ends_with(b"\r") || l.ends_with(b"\\r"))
        .then_some(Unwritable::Cr)
}

/// Whether `content` may be installed. `crontab -` with nothing empties the
/// crontab, so that needs `allow_empty`: the last job was just deleted.
pub fn check_install(content: &[u8], allow_empty: bool) -> Result<(), WriteRefusal> {
    if !allow_empty && content.iter().all(u8::is_ascii_whitespace) {
        Err(WriteRefusal::Empty)
    } else {
        Ok(())
    }
}

/// How an install on a server ended, as far as its exit code says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEnd {
    /// With the warning `crontab` printed, if it did.
    Done(Option<String>),
    Changed,
    Damaged,
    Refused(String),
    NotDone(String),
    Unknown(String),
}

pub fn server_end(out: CmdOutput) -> ServerEnd {
    // Only what hdir wrote itself is passed on: `crontab`'s words may hold a
    // line of the crontab, so they are read for known diagnostics alone.
    let code = || match out.code {
        Some(c) => crate::tr!("종료 코드 {c}", "exit code {c}"),
        None => crate::tr!("끝을 알 수 없음", "no end was seen"),
    };
    // before the marker: what rc files and the like said
    let theirs = || after_marker(&out.stderr);
    match out.code {
        // a fixed text: the warning's own line may repeat a crontab line
        Some(0) => ServerEnd::Done(
            install_warning(&CmdOutput {
                code: out.code,
                stdout: Vec::new(),
                stderr: theirs().to_vec(),
            })
            .map(|_| {
                crate::tr!(
                    "저장함, crontab이 경고를 출력함",
                    "saved; crontab printed a warning"
                )
            }),
        ),
        Some(CHANGED) => ServerEnd::Changed,
        Some(DAMAGED) => ServerEnd::Damaged,
        Some(REFUSED) => ServerEnd::Refused(refusal_reason(theirs())),
        Some(NOT_DONE) => ServerEnd::NotDone(not_done(&out.stderr).unwrap_or_else(code)),
        // without a code: hdir's own words when it stopped ssh, else (a
        // signal from outside) what had come from the server
        None => ServerEnd::Unknown(
            [
                crate::session::timeout_msg(),
                crate::session::cancelled_msg(),
            ]
            .into_iter()
            .find(|own| out.stderr == own.as_bytes())
            .map_or_else(code, String::from),
        ),
        Some(255) => ServerEnd::Unknown(crate::session::disconnected_msg().into()),
        Some(_) => ServerEnd::Unknown(code()),
    }
}

/// Before what `crontab` printed, on a line of its own.
const MARKER: &str = "hdir-crontab-err:";

fn after_marker(stderr: &[u8]) -> &[u8] {
    let mut at = 0;
    for line in stderr.split_inclusive(|&b| b == b'\n') {
        at += line.len();
        if line.strip_suffix(b"\n") == Some(MARKER.as_bytes()) {
            return &stderr[at..];
        }
    }
    b""
}

/// The programs [`install_script`] asks for.
const TOOLS: [&str; 8] = [
    "crontab", "mktemp", "wc", "cmp", "head", "tail", "cat", "rm",
];

/// What the script's own two lines before exit 83 say.
fn not_done(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    text.lines().find_map(|line| {
        let said = line.strip_prefix("hdir-cron-83: ")?;
        if said == "crontab -l failed" {
            return Some(crate::tr!(
                "서버에서 crontab을 읽지 못함",
                "the server couldn't read the crontab"
            ));
        }
        let tool = said.strip_suffix(" not found")?;
        let tool = TOOLS.iter().find(|t| **t == tool)?;
        // the script asks for `cmp` only when there is no `sha256sum`
        if *tool == "cmp" {
            return Some(crate::tr!(
                "서버에 cmp와 sha256sum 명령이 모두 없음",
                "neither cmp nor sha256sum is on the server"
            ));
        }
        Some(crate::tr!(
            "서버에 {tool} 명령이 없음",
            "{tool} isn't on the server"
        ))
    })
}

/// The exit codes of [`install_script`] that say for sure how it ended.
const CHANGED: i32 = 80;
const DAMAGED: i32 = 81;
const REFUSED: i32 = 82;
const NOT_DONE: i32 = 83;

/// `(line, reason)` of `"<tmp>/hdir-cron.X/new":1: bad minute`; the reason
/// only when it is cron's own `bad <field>`.
fn refused_line(line: &str) -> Option<(u32, Option<&str>)> {
    let at = line.find("/hdir-cron.")?;
    let rest = &line[at + line[at..].find("/new")? + "/new".len()..];
    let rest = rest.strip_prefix('"').unwrap_or(rest).strip_prefix(':')?;
    let (n, why) = rest.split_once(':')?;
    let why = why.trim();
    let known = why.len() <= 40
        && why.strip_prefix("bad ").is_some_and(|w| {
            w.bytes()
                .all(|b| b.is_ascii_lowercase() || b == b' ' || b == b'-')
        });
    Some((n.parse().ok()?, known.then_some(why)))
}

/// The limit a "too long" refusal names (Debian cron, cronie).
fn line_limit(line: &str) -> Option<u32> {
    [
        "crontab is too long; maximum number of lines is ",
        "There are too many entries in the crontab file. Limit: ",
    ]
    .iter()
    .find_map(|p| line.strip_prefix(p))?
    .trim_end_matches('.')
    .parse()
    .ok()
}

/// What `crontab` refused a file for, in hdir's words. Nothing it printed is
/// repeated unless it is a known diagnostic: it may hold a line of the
/// crontab, with its secrets.
pub fn refusal_reason(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines = || text.lines().map(str::trim);
    if let Some((n, why)) = lines().find_map(refused_line) {
        return match why {
            Some(why) => crate::tr!("{n}행: {why}", "line {n}: {why}"),
            None => crate::tr!("{n}행", "line {n}"),
        };
    }
    if let Some(max) = lines().find_map(line_limit) {
        return crate::tr!("줄이 너무 많음 (최대 {max})", "too many lines (max {max})");
    }
    crate::tr!("crontab이 거절함 (종료 82)", "crontab refused it (exit 82)")
}

/// The script that installs a crontab on a server. Its stdin is the `old`
/// bytes first read (none: no crontab) followed by the `new` ones. It
/// installs from a file of its own, only when all of stdin came and the
/// crontab is still `old`; see `docs/cron.md` §8.
pub fn install_script(old: usize, new: usize, allow_empty: bool) -> Vec<u8> {
    let q = |w: &str| String::from_utf8_lossy(&crate::remote::sh_quote(w.as_bytes())).into_owned();
    let lengths = format!(
        "old={}; new={}; empty_ok={}",
        q(&old.to_string()),
        q(&new.to_string()),
        q(if allow_empty { "1" } else { "0" }),
    );
    let crontab = q("crontab");
    let tools = TOOLS
        .iter()
        .map(|t| {
            if *t == "crontab" {
                crontab.clone()
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let list = list_args()
        .iter()
        .map(|a| q(a))
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!(
        r#"LC_ALL=C; export LC_ALL
{lengths}
[ "$new" -gt 0 ] || [ "$empty_ok" -eq 1 ] || exit {NOT_DONE}
for p in {tools}; do
  # (without `cmp` the hashes are compared)
  [ "$p" = cmp ] && command -v sha256sum >/dev/null 2>&1 && continue
  command -v "$p" >/dev/null 2>&1 || {{ echo "hdir-cron-83: $p not found" >&2; exit {NOT_DONE}; }}
done
umask 077
d=$(mktemp -d "${{TMPDIR:-/tmp}}/hdir-cron.XXXXXX") || exit {NOT_DONE}
trap 'rm -rf "$d"' EXIT
trap 'exit 84' HUP INT TERM PIPE
cat > "$d/in" || exit {NOT_DONE}
[ $(wc -c < "$d/in") -eq $((old + new)) ] || exit {DAMAGED}
if [ "$old" -gt 0 ]; then head -c "$old" "$d/in" > "$d/old" || exit {NOT_DONE}; else : > "$d/old" || exit {NOT_DONE}; fi
tail -c +$((old + 1)) "$d/in" > "$d/new" || exit {NOT_DONE}
[ $(wc -c < "$d/old") -eq "$old" ] || exit {DAMAGED}
[ $(wc -c < "$d/new") -eq "$new" ] || exit {DAMAGED}
{list} > "$d/now" 2> "$d/err" < /dev/null; c=$?
if [ "$c" -ne 0 ]; then
  e=$(cat "$d/err"); e=${{e#'crontab: '}}; u=${{e#'no crontab for '}}
  case $u in ''|"$e"|*[[:space:]]*) u= ;; esac
  if [ "$c" -ne 1 ] || [ -s "$d/now" ] || [ -z "$u" ]; then echo 'hdir-cron-83: crontab -l failed' >&2; exit {NOT_DONE}; fi
fi
if command -v cmp >/dev/null 2>&1; then
  cmp -s "$d/old" "$d/now" || exit {CHANGED}
else
  # a hash that did not come out whole is never taken for equal
  a=$(sha256sum < "$d/old") || exit {NOT_DONE}; b=$(sha256sum < "$d/now") || exit {NOT_DONE}
  a=${{a%% *}}; b=${{b%% *}}
  for h in "$a" "$b"; do
    case $h in *[!0-9a-f]*) exit {NOT_DONE} ;; esac
    [ ${{#h}} -eq 64 ] || exit {NOT_DONE}
  done
  [ "$a" = "$b" ] || exit {CHANGED}
fi
{crontab} "$d/new" > /dev/null 2> "$d/err" < /dev/null; c=$?
[ "$c" -le 128 ] || exit 84
echo '{MARKER}' >&2
head -c 4096 "$d/err" >&2
[ "$c" -eq 0 ] || exit {REFUSED}
exit 0"#
    );
    script.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    #[cfg(unix)]
    use crate::services::{Mode, remote_script};

    const CAP: usize = 1000;

    fn out(code: Option<i32>, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn read(code: Option<i32>, stdout: &str, stderr: &str) -> Read {
        classify_read(&out(code, stdout, stderr), CAP)
    }

    #[test]
    fn no_crontab_is_empty_in_each_crons_words() {
        for stderr in [
            "no crontab for choi\n",          // cronie, Debian vixie
            "crontab: no crontab for choi\n", // macOS
            "no crontab for 홍길동\n",
            "crontab: no crontab for DOM\\user.name\n",
        ] {
            assert_eq!(read(Some(1), "", stderr), Read::Empty, "{stderr:?}");
        }
    }

    #[test]
    fn a_failure_is_never_empty() {
        use ReadError::*;
        let allow = "You (choi) are not allowed to use this program (crontab)\n\
See crontab(1) for more information\n";
        let cases: &[(Option<i32>, &str, &str)] = &[
            (Some(1), "", allow),
            (
                Some(1),
                "",
                "crontab: you (choi) are not allowed to use this program\n",
            ),
            (
                Some(1),
                "",
                "crontab: /var/spool/cron/choi: Permission denied\n",
            ),
            (
                Some(1),
                "",
                "PAM account management error: Permission denied\n",
            ),
            (Some(1), "", "crontab: tabs/choi: Operation not permitted\n"),
            (
                Some(1),
                "",
                "crontab: can't open 'choi': No such file or directory\n",
            ),
            (Some(1), "", ""),
            (Some(1), "", "Warning: x\nno crontab for choi\n"),
            (Some(1), "", "no crontab for choi - permission denied\n"),
            (Some(1), "0 1 * * * a\n", "no crontab for choi\n"),
            (Some(127), "", "hdir: crontab not found\n"),
            (Some(127), "", "no crontab for choi\n"),
            (Some(255), "", "no crontab for choi\n"),
            (
                Some(255),
                "",
                "ssh: connect to host x: Connection refused\n",
            ),
            (Some(2), "", "no crontab for choi\n"),
            (None, "", "시간 초과"),
            (None, "", "no crontab for choi\n"),
            (None, "partial", ""),
        ];
        for (code, so, se) in cases {
            let got = read(*code, so, se);
            assert!(
                matches!(got, Read::Failed(_)),
                "{code:?} {so:?} {se:?}: {got:?}"
            );
        }
        assert_eq!(read(Some(127), "", ""), Read::Failed(Missing));
        assert!(matches!(read(Some(1), "", allow), Read::Failed(Refused(_))));
        assert!(matches!(
            read(Some(1), "", "PAM account management error: x\n"),
            Read::Failed(Refused(_))
        ));
        assert_eq!(
            read(Some(1), "", "crontab: x: Operation not permitted\n"),
            Read::Failed(Privacy)
        );
    }

    #[test]
    fn success_is_the_content_unless_it_was_cut() {
        assert_eq!(read(Some(0), "A=1\n", ""), Read::Content(b"A=1\n".to_vec()));
        assert_eq!(read(Some(0), "", ""), Read::Content(Vec::new()));
        let long = "x".repeat(CAP);
        assert_eq!(read(Some(0), &long, ""), Read::Failed(ReadError::Cut));
        assert_eq!(read(Some(141), &long, ""), Read::Failed(ReadError::Cut));
    }

    #[test]
    fn a_write_needs_the_same_content_as_loaded() {
        let c = |s: &str| Read::Content(s.into());
        let failed = Read::Failed(ReadError::Privacy);
        assert_eq!(check_unchanged(&c("a\n"), &c("a\n")), Ok(()));
        assert_eq!(check_unchanged(&Read::Empty, &Read::Empty), Ok(()));
        assert_eq!(check_unchanged(&c(""), &Read::Empty), Ok(()));
        for (loaded, now) in [
            (c("a\n"), c("b\n")),
            (c("a\n"), Read::Empty),
            (Read::Empty, c("a\n")),
            (c("a\n"), c("a")),
        ] {
            assert_eq!(check_unchanged(&loaded, &now), Err(WriteRefusal::Changed));
        }
        for loaded in [c("a\n"), Read::Empty, failed.clone()] {
            assert!(matches!(
                check_unchanged(&loaded, &failed),
                Err(WriteRefusal::Unreadable(_))
            ));
        }
        assert!(matches!(
            check_unchanged(&failed, &Read::Empty),
            Err(WriteRefusal::Unreadable(_))
        ));
    }

    #[test]
    fn what_was_written_must_read_back() {
        let c = |s: &str| Read::Content(s.into());
        assert_eq!(verify(b"a\n", &c("a\n")), Ok(()));
        assert_eq!(verify(b"", &Read::Empty), Ok(()));
        assert_eq!(verify(b"a\n", &c("b\n")), Err(WriteRefusal::Changed));
        assert_eq!(verify(b"a\n", &Read::Empty), Err(WriteRefusal::Changed));
        assert!(matches!(
            verify(b"a\n", &Read::Failed(ReadError::Cut)),
            Err(WriteRefusal::Unreadable(_))
        ));
    }

    #[test]
    fn refusals_say_what_happened_in_both_languages() {
        for (e, ko, en) in [
            (ReadError::Privacy, "개인정보 보호", "Privacy"),
            (
                ReadError::Missing,
                "crontab을 찾을 수 없음",
                "crontab was not found",
            ),
        ] {
            assert!(with_lang(Lang::Ko, || e.message()).contains(ko));
            assert!(with_lang(Lang::En, || e.message()).contains(en));
        }
        let changed = with_lang(Lang::En, || WriteRefusal::Changed.message());
        assert!(changed.contains("changed"), "{changed}");
        let denied = out(Some(1), "", "crontab: tabs/x: Operation not permitted\n");
        let m = with_lang(Lang::En, || install_error(&denied));
        assert!(m.contains("Privacy"), "{m}");
    }

    #[test]
    fn an_install_error_does_not_quote_the_crontab() {
        // vixie names the line number; a command echoed back is not shown
        let o = out(
            Some(1),
            "",
            "\"-\":3: bad minute\nerrors in crontab file, can't install.\nSECRET\n",
        );
        let m = install_error(&o);
        assert!(m.contains("bad minute") && !m.contains("SECRET"), "{m}");
    }

    #[test]
    fn commands_have_a_plain_locale_and_no_content() {
        assert_eq!(list_args(), ["crontab", "-l"]);
        assert_eq!(install_stdin_args(), ["crontab", "-"]);
        assert_eq!(
            local_argv(&list_args()),
            ["env", "LC_ALL=C", "crontab", "-l"].map(OsString::from)
        );
        assert_eq!(timers_args(false)[..2], ["systemctl", "list-timers"]);
        assert_eq!(
            timers_args(true)[..3],
            ["systemctl", "--user", "list-timers"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fake_crontab_answers_through_the_built_commands() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a b '한글\"");
        std::fs::create_dir(&sub).unwrap();
        let fake = sub.join("crontab");
        crate::testutil::write_script(
            &fake,
            "#!/bin/sh\n[ \"$1\" = -l ] && { echo \"no crontab for tester\" >&2; exit 1; }\nexit 9\n",
        );
        let script = remote_script(&list_args(), Mode::Plain);
        // PATH holds the fake's folder alone: the real crontab cannot be found
        assert!(fake.exists());
        let o = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(std::ffi::OsStr::new(&String::from_utf8(script).unwrap()))
            .env("PATH", &sub)
            .output()
            .unwrap();
        let o = CmdOutput {
            code: o.status.code(),
            stdout: o.stdout,
            stderr: o.stderr,
        };
        assert_eq!(classify_read(&o, CAP), Read::Empty, "{:?}", o.code);
    }

    #[test]
    fn backup_names_are_plain_file_names() {
        assert_eq!(
            backup_name(1_700_000_000, None, 0),
            "crontab-20231114-221320Z-local-00"
        );
        let name = backup_name(0, Some(("../a b/한'", "me@h")), 2);
        assert!(
            name.starts_with("crontab-19700101-000000Z-.._a_b_한_~") && name.ends_with("-02"),
            "{name}"
        );
        // servers that would read the same are apart, and none is "local"
        let long = "x".repeat(50);
        let longer = format!("{long}y");
        let servers = [
            ("web 1", "me@h"),
            ("web_1", "me@h"),
            (&long, "me@h"),
            (&longer, "me@h"),
            ("web", "me@one"),
            ("web", "me@two"),
            ("local", "me@h"),
        ];
        let mut seen = vec![backup_name(0, None, 0)];
        for s in servers {
            let name = backup_name(0, Some(s), 0);
            assert!(!seen.contains(&name) && !name.contains("-local-"), "{name}");
            assert_eq!(name, backup_name(0, Some(s), 0));
            assert!(name.len() < 200, "{name}");
            seen.push(name);
        }
    }

    #[test]
    fn cron_d_names() {
        use Family::*;
        for ok in ["plain", "under_score", "e2scrub_all", "my-job2"] {
            assert!(cron_d_name(ok, Debian) && cron_d_name(ok, Cronie), "{ok}");
        }
        for name in ["with.dot", "x.dpkg-old"] {
            assert!(!cron_d_name(name, Debian), "{name}");
            assert!(cron_d_name(name, Cronie), "{name}");
        }
        for no in [".hidden", "tilde~", "x.rpmsave", ""] {
            assert!(!cron_d_name(no, Debian) && !cron_d_name(no, Cronie), "{no}");
        }
        // every name tried on Rocky 9 (cronie 1.5.7)
        for (name, run) in [
            ("plain", true),
            ("a.bak", true),
            ("a.swp", true),
            ("a.cfsaved", true),
            ("a,v", true),
            ("a.rpmorig", false),
            ("a.rpmnew", false),
            ("a.rpmsave", false),
            ("#x", false),
            (".hidden", false),
            ("tilde~", false),
        ] {
            assert_eq!(cron_d_name(name, Cronie), run, "{name}");
        }
    }

    #[test]
    fn system_files_have_a_user_column() {
        let text = b"SHELL=/bin/sh\n\
# hourly things\n\
17 *\t* * *\troot    cd / && run-parts --report /etc/cron.hourly\n\
@reboot www-data /srv/start 'a b'\n\
#hdir-off# 1 * * * * root x\n\
25 6 * * * root\n\
broken\n";
        let j = parse_system_crontab("/etc/crontab", text);
        assert_eq!(j.len(), 2);
        assert_eq!(
            (
                j[0].schedule.as_str(),
                j[0].user.as_str(),
                j[0].comment.as_deref()
            ),
            ("17 *\t* * *", "root", Some("hourly things"))
        );
        assert!(j[0].command.starts_with(b"cd /"));
        assert_eq!(
            (j[1].schedule.as_str(), j[1].user.as_str()),
            ("@reboot", "www-data")
        );
        assert_eq!(j[1].source, "/etc/crontab");
    }

    #[test]
    fn timers_are_read_from_both_ends() {
        let text = "\
Tue 2026-12-23 10:00:00 KST 5min left      Tue 2026-12-23 09:00:00 KST 54min ago  logrotate.timer logrotate.service
n/a                         n/a            Mon 2026-12-22 00:00:00 KST 1 day ago  old.timer       old.service
-                              - -                                      -  idle.timer      idle.service
Wed 2026-12-24 00:00:00 UTC 13h left       n/a                         n/a        new.timer       new.service
                                                                                 2 timers listed.
";
        let t = parse_timers(text.as_bytes());
        let got: Vec<(&str, &str, Option<&str>)> = t
            .iter()
            .map(|t| (t.unit.as_str(), t.activates.as_str(), t.next.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "logrotate.timer",
                    "logrotate.service",
                    Some("Tue 2026-12-23 10:00:00 KST")
                ),
                ("old.timer", "old.service", None),
                ("idle.timer", "idle.service", None),
                (
                    "new.timer",
                    "new.service",
                    Some("Wed 2026-12-24 00:00:00 UTC")
                ),
            ]
        );
    }

    #[test]
    fn cron_deny_says_who_may_not() {
        let deny = "You (tester) are not allowed to use this program (crontab)\n\
See crontab(1) for more information\n";
        let Read::Failed(e) = read(Some(1), "", deny) else {
            panic!("a refusal is a failure");
        };
        let en = with_lang(Lang::En, || e.message());
        assert!(en.contains("cron.allow") && en.contains("tester"), "{en}");
    }

    #[test]
    fn a_syntax_refusal_in_both_families_words() {
        for (stderr, want) in [
            (
                "\"-\":1: bad command\nerrors in crontab file, can't install.\n",
                "bad command",
            ),
            (
                "\"-\":1: bad minute\nInvalid crontab file, can't install.\n",
                "bad minute",
            ),
            (
                "Invalid crontab file, can't install.\n",
                "Invalid crontab file",
            ),
        ] {
            let m = with_lang(Lang::En, || install_error(&out(Some(1), "", stderr)));
            assert!(m.contains(want), "{stderr}: {m}");
        }
    }

    #[test]
    fn a_warning_on_success_is_shown() {
        let w = "Warning: Step size 90 higher than possible maximum of 59\n";
        assert_eq!(
            install_warning(&out(Some(0), "", w)).as_deref(),
            Some("Warning: Step size 90 higher than possible maximum of 59")
        );
        assert_eq!(install_warning(&out(Some(0), "", "")), None);
        assert_eq!(install_warning(&out(Some(0), "", "other noise\n")), None);
        assert_eq!(install_warning(&out(Some(1), "", w)), None);
    }

    #[test]
    fn nothing_is_installed_unless_the_last_job_was_deleted() {
        for empty in [&b""[..], b"\n", b"  \n\t\n"] {
            assert_eq!(check_install(empty, false), Err(WriteRefusal::Empty));
            assert_eq!(check_install(empty, true), Ok(()));
        }
        assert_eq!(check_install(b"# c\n", false), Ok(()));
        let m = with_lang(Lang::En, || WriteRefusal::Empty.message());
        assert!(m.contains("empty"), "{m}");
    }

    #[test]
    fn a_system_file_keeps_its_cron_tz() {
        let j = parse_system_crontab(
            "/etc/cron.d/a",
            b"1 * * * * root a\nCRON_TZ=Asia/Seoul\n2 * * * * root b\nCRON_TZ=\n3 * * * * root c\n",
        );
        let got: Vec<Option<&str>> = j.iter().map(|j| j.cron_tz.as_deref()).collect();
        assert_eq!(got, [None, Some("Asia/Seoul"), None]);
    }

    #[test]
    fn what_cannot_be_written_back_as_read() {
        use Unwritable::*;
        for (text, want) in [
            (&b"1 * * * * a\r\n"[..], Some(Cr)),
            (b"A=1\n1 * * * * a\r", Some(Cr)),
            // as Debian 12 and Ubuntu 24.04 print a CR
            (b"1 * * * * a\\r\n", Some(Cr)),
            (b"# c\\r\nA=1\n", Some(Cr)),
            (b"1 * * * * printf 'a\\r' | tr -d '\\r'\n", None),
            (b"1 * * * * grep '\\bx\\b'\n", None),
            (b"1 * * * * a\0b\n", Some(Nul)),
            (b"1 * * * * a\n\xff\n", None),
            (b"", None),
        ] {
            assert_eq!(
                unwritable(text),
                want,
                "{:?}",
                String::from_utf8_lossy(text)
            );
        }
        for u in [Cr, Nul] {
            assert!(with_lang(Lang::En, || u.message()).contains("crontab -e"));
            assert!(with_lang(Lang::Ko, || u.message()).contains("crontab -e"));
        }
    }

    #[test]
    fn the_privacy_hint_names_the_app_too() {
        for lang in [Lang::Ko, Lang::En] {
            let m = with_lang(lang, || ReadError::Privacy.message());
            assert!(m.contains("hdir.app"), "{m}");
        }
    }

    #[test]
    fn the_install_script_takes_its_lengths_quoted_and_compares_before_it_installs() {
        let text = String::from_utf8(install_script(12, 34, false)).unwrap();
        assert!(text.contains("old='12'; new='34'; empty_ok='0'"), "{text}");
        let empty = String::from_utf8(install_script(5, 0, true)).unwrap();
        assert!(empty.contains("new='0'; empty_ok='1'"), "{empty}");
        // the order: refuse an empty one, receive, check, list, compare, install
        let mut at = 0;
        for step in [
            "[ \"$new\" -gt 0 ] || [ \"$empty_ok\" -eq 1 ] || exit 83",
            "umask 077",
            "mktemp -d",
            "trap 'rm -rf \"$d\"' EXIT",
            "trap 'exit 84' HUP INT TERM PIPE",
            "cat > \"$d/in\"",
            "-eq $((old + new)) ] || exit 81",
            "'crontab' '-l' > \"$d/now\"",
            "command -v cmp >/dev/null 2>&1; then",
            "cmp -s \"$d/old\" \"$d/now\" || exit 80",
            "sha256sum < \"$d/old\"",
            "[ \"$a\" = \"$b\" ] || exit 80",
            "'crontab' \"$d/new\"",
            "exit 82",
        ] {
            let i = text[at..].find(step);
            assert!(i.is_some(), "{step}\n{text}");
            at += i.unwrap();
        }
        // never from a pipe, never as another user
        for never in ["'crontab' '-' ", "crontab - ", "sudo", "\"$d/chk\""] {
            assert!(!text.contains(never), "{never}");
        }
    }

    #[test]
    fn only_80_to_83_are_definite_ends() {
        let end = |code, stderr: &str| server_end(out(code, "", stderr));
        assert_eq!(end(Some(0), ""), ServerEnd::Done(None));
        for (lang, want) in [
            (Lang::Ko, "저장함, crontab이 경고를 출력함"),
            (Lang::En, "saved; crontab printed a warning"),
        ] {
            assert_eq!(
                with_lang(lang, || end(Some(0), "hdir-crontab-err:\nWarning: x\n")),
                ServerEnd::Done(Some(want.into()))
            );
        }
        assert_eq!(end(Some(80), ""), ServerEnd::Changed);
        assert_eq!(end(Some(81), ""), ServerEnd::Damaged);
        assert!(
            matches!(end(Some(82), "hdir-crontab-err:\n\"/tmp/hdir-cron.a/new\":1: bad minute"), ServerEnd::Refused(w) if w.contains("bad minute"))
        );
        for code in [
            None,
            Some(1),
            Some(2),
            Some(84),
            Some(125),
            Some(127),
            Some(137),
            Some(255),
        ] {
            assert!(
                matches!(end(code, "lost"), ServerEnd::Unknown(_)),
                "{code:?}"
            );
        }
    }

    #[test]
    fn no_end_carries_what_the_server_said_beyond_known_words() {
        // `crontab`'s own words may hold a line of the crontab
        // after the marker: where `crontab`'s words are read from
        let echo = "hdir-crontab-err:\n0 1 * * * curl -H SECRET\n\
                    \"/tmp/hdir-cron.a/new\":1: SECRET\ncannot parse SECRET\nWarning: 0 1 * * * curl -H SECRET\n";
        for code in [
            None,
            Some(0),
            Some(1),
            Some(82),
            Some(83),
            Some(84),
            Some(255),
        ] {
            let end = server_end(out(code, "", echo));
            assert!(!format!("{end:?}").contains("SECRET"), "{code:?}: {end:?}");
        }
        // what hdir itself wrote when nothing ran is shown
        for own in [
            crate::session::timeout_msg(),
            crate::session::cancelled_msg(),
        ] {
            let end = server_end(out(None, "", own));
            assert_eq!(end, ServerEnd::Unknown(own.into()));
        }
    }

    #[test]
    fn exit_83_says_the_scripts_own_two_lines_in_hdir_words() {
        let said = |lang, stderr: &str| {
            with_lang(lang, || match server_end(out(Some(83), "", stderr)) {
                ServerEnd::NotDone(why) => why,
                other => panic!("{other:?}"),
            })
        };
        let tool = "motd\nhdir: rm not found\nhdir-cron-83: cmp not found\n";
        assert_eq!(
            said(Lang::Ko, tool),
            "서버에 cmp와 sha256sum 명령이 모두 없음"
        );
        assert_eq!(
            said(Lang::En, tool),
            "neither cmp nor sha256sum is on the server"
        );
        let other = "hdir-cron-83: head not found\n";
        assert_eq!(said(Lang::En, other), "head isn't on the server");
        let list = "hdir-cron-83: crontab -l failed\n";
        assert_eq!(said(Lang::Ko, list), "서버에서 crontab을 읽지 못함");
        assert_eq!(said(Lang::En, list), "the server couldn't read the crontab");
        // nothing else is repeated: rc files, a tool not of the script
        for other in [
            "hdir: cmp not found\n",
            "hdir: crontab -l failed\n",
            "hdir-cron-83: SECRET not found\n",
            "hdir-cron-83: SECRET\n",
            "SECRET\n",
            "",
        ] {
            assert_eq!(said(Lang::En, other), "exit code 83", "{other:?}");
        }
    }

    #[test]
    fn a_warning_and_a_refusal_are_read_only_after_the_marker() {
        let noise = "Warning: from a motd\n\"/tmp/hdir-cron.z/new\":9: bad hour\n";
        for stderr in [noise.to_string(), format!("{noise}hdir-crontab-err:\n")] {
            assert_eq!(server_end(out(Some(0), "", &stderr)), ServerEnd::Done(None));
            let end = with_lang(Lang::En, || server_end(out(Some(82), "", &stderr)));
            assert_eq!(
                end,
                ServerEnd::Refused("crontab refused it (exit 82)".into())
            );
        }
        let ours = format!(
            "{noise}hdir-crontab-err:\nWarning: real\n\"/tmp/hdir-cron.a/new\":2: bad minute\n"
        );
        assert_eq!(
            with_lang(Lang::En, || server_end(out(Some(0), "", &ours))),
            ServerEnd::Done(Some("saved; crontab printed a warning".into()))
        );
        let end = with_lang(Lang::En, || server_end(out(Some(82), "", &ours)));
        assert_eq!(end, ServerEnd::Refused("line 2: bad minute".into()));
    }

    #[test]
    fn the_script_marks_its_own_lines() {
        let text = String::from_utf8(install_script(1, 1, false)).unwrap();
        for line in [
            "[ \"$p\" = cmp ] && command -v sha256sum >/dev/null 2>&1 && continue",
            "echo \"hdir-cron-83: $p not found\"",
            "echo 'hdir-cron-83: crontab -l failed'",
            "echo 'hdir-crontab-err:' >&2\nhead -c 4096",
            "[ $(wc -c < \"$d/old\") -eq \"$old\" ] || exit 81",
            "[ $(wc -c < \"$d/new\") -eq \"$new\" ] || exit 81",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
    }

    #[test]
    fn a_refusal_in_known_words_says_the_line_and_the_reason() {
        let ubuntu = "errors in crontab file, can't install.\n";
        let rocky = "Invalid crontab file, can't install.\n";
        let too_many = ("줄이 너무 많음 (최대 10000)", "too many lines (max 10000)");
        let cases = [
            // as measured on Ubuntu 24.04 and Rocky 9
            (
                format!("\"/tmp/hdir-cron.4a902o/new\":1: bad command\n{ubuntu}"),
                ("1행: bad command", "line 1: bad command"),
            ),
            (
                "crontab is too long; maximum number of lines is 10000.\n".into(),
                too_many,
            ),
            (
                format!("\"/tmp/hdir-cron.pltl2F/new\":1: bad minute\n{rocky}"),
                ("1행: bad minute", "line 1: bad minute"),
            ),
            (
                format!("There are too many entries in the crontab file. Limit: 10000\n{rocky}"),
                too_many,
            ),
            // another TMPDIR, no quotes
            (
                "/home/a b/t'mp/hdir-cron.Ab12cd/new:12: bad day-of-month\n".into(),
                ("12행: bad day-of-month", "line 12: bad day-of-month"),
            ),
            // a reason not known: the line alone
            (
                "\"/tmp/hdir-cron.a/new\":3: cannot take SECRET\n".into(),
                ("3행", "line 3"),
            ),
            (
                "\"/tmp/hdir-cron.a/new\":3: bad SECRET-x9\n".into(),
                ("3행", "line 3"),
            ),
            // nothing known: nothing of it
            (
                "0 1 * * * SECRET\n".into(),
                ("crontab이 거절함 (종료 82)", "crontab refused it (exit 82)"),
            ),
            (
                String::new(),
                ("crontab이 거절함 (종료 82)", "crontab refused it (exit 82)"),
            ),
        ];
        for (stderr, (ko, en)) in cases {
            for (lang, want) in [(Lang::Ko, ko), (Lang::En, en)] {
                let why = with_lang(lang, || refusal_reason(stderr.as_bytes()));
                assert_eq!(why, want, "{stderr:?}");
            }
        }
    }

    #[test]
    fn ssh_s_own_lines_are_not_the_reason() {
        let noise = "Control socket connect(/home/me/.cache/hdir/cm-1): Connection refused\n\
                     ControlSocket /x already exists, disabling multiplexing\n\
                     mux_client_request_session: read from master failed: Broken pipe\n\
                     muxclient: master hello failed\n\
                     ** WARNING: connection is not using a post-quantum key exchange algorithm.\n";
        // a user with no crontab is still one who has none
        let empty = format!("{noise}no crontab for u\n");
        assert_eq!(read(Some(1), "", &empty), Read::Empty);
        let failed = format!("{noise}the disk is on fire\n");
        assert_eq!(
            read(Some(1), "", &failed),
            Read::Failed(ReadError::Other("the disk is on fire".into()))
        );
        let pam = format!("{noise}PAM permission denied\n");
        assert!(matches!(
            read(Some(1), "", &pam),
            Read::Failed(ReadError::Refused(_))
        ));
    }

    #[test]
    fn a_commented_out_system_line_is_no_job_s_comment() {
        let j = parse_system_crontab(
            "/etc/cron.d/a",
            b"# 0 1 * * * root mysqldump -pSECRET\n2 * * * * root a\n# TOKEN=SECRET\n3 * * * * root b\n# real\n4 * * * * root c\n",
        );
        let comments: Vec<_> = j.iter().map(|j| j.comment.as_deref()).collect();
        assert_eq!(comments, [None, None, Some("real")]);
    }
}
