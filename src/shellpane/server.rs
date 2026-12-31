//! The shell on a server (HDIR-406): `ssh` runs on the local terminal, and
//! what only the server knows, whether a program stands in front of the shell
//! or behind it and which folder it is in, is asked over the same connection beside it.
//!
//! The shell's process number comes with its first output ([`report_script`]).
//! It is asked about once things are quiet after something that may have
//! started or ended a program, never while plain text is typed.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::jobs::Job;
use super::pty::{Front, Pty};
use super::screen::{Report, Screen};

/// Output has to be over for this long: a command that is quick is done.
const QUIET: Duration = Duration::from_millis(250);
/// The least time between two questions while a program runs and writes, at
/// first and at most (it doubles).
const AGAIN: Duration = Duration::from_secs(1);
const AGAIN_AT_MOST: Duration = Duration::from_secs(16);
/// Output this long after a key is not its echo.
const ECHO: Duration = Duration::from_secs(1);
/// A shell that was found at its prompt is looked at once more after this
/// long: it may have been busy by itself and started a program then.
const CONFIRM: Duration = Duration::from_secs(3);
/// How long an answer is waited for.
const PATIENCE: Duration = Duration::from_secs(15);

/// For the shell that becomes the user's: tells hdir its process number and
/// which shell it will be. Before anything else is written, so that no other
/// program can say it first.
pub fn report_script() -> &'static [u8] {
    b"printf '\\033]7337;hdir;%s;%s\\007' \"$$\" \"${SHELL:-/bin/sh}\"; "
}

/// The question about the shell `pid`: a line with its process group and the
/// one in front on its terminal, then its folder. Behind the numbers stands
/// what it has in the background ([`super::jobs`]): for each a tab, the letter
/// of its state and its name.
pub fn question(pid: u32) -> Vec<u8> {
    // (the name in `stat` may hold spaces and brackets: behind the last one)
    let proc = r#"s=$(cat /proc/$p/stat); set -- ${s##*)}; f=$6; o="$3 $6"
for c in $(cat /proc/$p/task/*/children 2>/dev/null); do
{ read -r s </proc/$c/stat; } 2>/dev/null || continue
set -- ${s##*)}
[ "$3" = "$c" ] && [ "$3" != "$f" ] && [ "$1" != Z ] || continue
n=${s%)*}; o="$o$t$1${n#*(}"
done
printf '%s\n' "$o"; readlink /proc/$p/cwd"#;
    let ps = r#"set -- $(ps -o pgid= -o tpgid= -p $p); printf '%s %s' "$1" "$2"
ps -A -o pid= -o ppid= -o pgid= -o stat= -o comm= | awk -v p="$p" -v f="$2" '
$2 == p && $1 == $3 && $3 != f && $4 !~ /^Z/ {
s = substr($4, 1, 1); sub(/^ *[0-9]+ +[0-9]+ +[0-9]+ +[^ ]+ +/, ""); sub(/.*\//, ""); printf "\t%s%s", s, $0 }'
echo; lsof -a -p $p -d cwd -Fn 2>/dev/null | sed -n 's/^n//p'"#;
    format!("p={pid}; t=$(printf '\\t'); if [ -r /proc/$p/stat ]; then {proc}\nelse {ps}\nfi")
        .into_bytes()
}

/// What the server says of the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// A program is in front of it.
    pub program: bool,
    pub jobs: Vec<Job>,
    pub folder: Option<PathBuf>,
}

/// Reads the answer to [`question`].
pub fn parse_answer(out: &[u8]) -> Option<Answer> {
    let end = out.iter().position(|&b| b == b'\n')?;
    let first = String::from_utf8_lossy(&out[..end]);
    let mut first = first.split('\t');
    let mut numbers = first.next()?.split_whitespace();
    let mut number = || numbers.next()?.parse::<i64>().ok().filter(|n| *n > 0);
    let (own, front) = (number()?, number()?);
    // (a folder's name may hold a newline: only the last one is not its own)
    let folder = &out[end + 1..];
    let folder = folder.strip_suffix(b"\n").unwrap_or(folder);
    let known = folder.starts_with(b"/") && !folder.ends_with(b" (deleted)");
    Some(Answer {
        program: own != front,
        jobs: first.filter_map(read_job).collect(),
        folder: known.then(|| PathBuf::from(crate::platform::os_from_bytes(folder.to_vec()))),
    })
}

/// `Svim`: the letter of its state and its name.
fn read_job(text: &str) -> Option<Job> {
    let state = text.chars().next()?;
    let name = &text[state.len_utf8()..];
    (!name.is_empty()).then(|| Job {
        name: name.into(),
        stopped: state == 'T',
    })
}

/// Can `bytes`, typed at a prompt, start no program? Text, Backspace and the
/// arrows that move in the line. (Tab may: a menu to choose from.)
fn starts_nothing(bytes: &[u8]) -> bool {
    match bytes {
        [0x1b, b'[' | b'O', b'A'..=b'D' | b'F' | b'H'] => true,
        _ => bytes.iter().all(|&b| b >= b' '),
    }
}

/// Asks the server, until the flag is set; runs on a thread of its own.
pub type Ask = dyn Fn(u32, &AtomicBool) -> Option<Answer> + Send + Sync;

/// A question that is out. Dropped, it is stopped.
struct Asked {
    answer: Receiver<Option<Answer>>,
    since: Instant,
    /// Something happened after it was put.
    late: bool,
    stop: Arc<AtomicBool>,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct ServerPty {
    inner: Box<dyn Pty>,
    ask: Arc<Ask>,
    clock: fn() -> Instant,
    report: Option<Report>,
    answer: Option<Answer>,
    /// Something happened that the answer does not know of.
    stale: bool,
    /// When the last of it did.
    since: Instant,
    /// When something was last typed.
    typed: Option<Instant>,
    /// When to look once more at a shell that is at its prompt.
    confirm: Option<Instant>,
    asked: Option<Asked>,
    /// Not before.
    next: Instant,
    again: Duration,
}

impl ServerPty {
    pub fn new(inner: Box<dyn Pty>, ask: Arc<Ask>, clock: fn() -> Instant) -> ServerPty {
        let now = clock();
        ServerPty {
            inner,
            ask,
            clock,
            report: None,
            answer: None,
            stale: true,
            since: now,
            typed: None,
            confirm: None,
            asked: None,
            next: now,
            again: AGAIN,
        }
    }

    fn happened(&mut self) {
        self.stale = true;
        self.confirm = None;
        self.since = (self.clock)();
        if let Some(asked) = &mut self.asked {
            asked.late = true;
        }
    }

    fn at_prompt(&self) -> bool {
        self.front() == Front::Shell
    }

    /// Take an answer that came, and ask when it is time to.
    fn poll(&mut self) {
        let now = (self.clock)();
        if self.report.is_none() {
            let screen = self.inner.screen();
            let screen = screen.lock().unwrap_or_else(PoisonError::into_inner);
            self.report = screen.report().cloned();
        }
        if let Some(asked) = &self.asked {
            let answer = match asked.answer.try_recv() {
                Err(TryRecvError::Empty)
                    if now.saturating_duration_since(asked.since) < PATIENCE =>
                {
                    return;
                }
                Err(_) => None,
                Ok(answer) => answer,
            };
            let first = self.stale;
            self.stale = asked.late || answer.is_none();
            self.asked = None;
            let at_prompt = answer.as_ref().is_some_and(|a| !a.program);
            self.confirm = (first && !self.stale && at_prompt).then(|| now + CONFIRM);
            let waits = answer.as_ref().is_none_or(|a| a.program);
            self.answer = answer;
            self.next = now + self.again;
            self.again = if waits {
                (self.again * 2).min(AGAIN_AT_MOST)
            } else {
                AGAIN
            };
        }
        let quiet = now.saturating_duration_since(self.since) >= QUIET;
        let confirms = self.confirm.is_some_and(|at| now >= at);
        if (self.stale && quiet && now >= self.next) || confirms {
            self.confirm = None;
            self.put_question(now);
        }
    }

    fn put_question(&mut self, now: Instant) {
        let Some(pid) = self.report.as_ref().map(|r| r.pid) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ask = Arc::clone(&self.ask);
        let stop = Arc::new(AtomicBool::new(false));
        let asked = Asked {
            answer: rx,
            since: now,
            late: false,
            stop: Arc::clone(&stop),
        };
        let started = std::thread::Builder::new()
            .name("shell-ask".into())
            .spawn(move || drop(tx.send(ask(pid, &stop))));
        if started.is_ok() {
            self.asked = Some(asked);
        }
    }
}

impl Pty for ServerPty {
    fn send(&mut self, bytes: &[u8]) -> bool {
        let taken = self.inner.send(bytes);
        if taken {
            let now = (self.clock)();
            self.typed = Some(now);
            if !(self.at_prompt() && starts_nothing(bytes)) {
                self.happened();
                self.next = now;
                self.again = AGAIN;
            }
        }
        taken
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        self.inner.resize(rows, cols);
    }

    fn screen(&self) -> Arc<Mutex<Screen>> {
        self.inner.screen()
    }

    fn take_changed(&mut self) -> bool {
        let changed = self.inner.take_changed();
        let now = (self.clock)();
        let echo = (self.typed).is_some_and(|at| now.saturating_duration_since(at) < ECHO);
        if changed && !(self.at_prompt() && echo) {
            self.happened();
        }
        self.poll();
        changed
    }

    fn front(&self) -> Front {
        match &self.answer {
            Some(a) if !self.stale && a.program => Front::Program,
            Some(_) if !self.stale => Front::Shell,
            _ => Front::Unknown,
        }
    }

    fn jobs(&self) -> Vec<Job> {
        let answer = self.answer.as_ref().filter(|_| !self.stale);
        answer.map_or_else(Vec::new, |a| a.jobs.clone())
    }

    fn look(&mut self) {
        if self.stale {
            self.next = (self.clock)();
        }
    }

    fn folder(&self) -> Option<PathBuf> {
        self.answer.as_ref().filter(|_| !self.stale)?.folder.clone()
    }

    fn program(&self) -> Option<&OsStr> {
        self.report.as_ref().map(|r| r.shell.as_os_str())
    }

    fn ended(&mut self) -> Option<u32> {
        self.inner.ended()
    }

    fn end(&mut self) {
        self.asked = None;
        self.inner.end();
    }

    fn finish(&mut self) {
        self.inner.finish();
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
