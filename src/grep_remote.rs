//! Finding files and text on a remote panel's server: one search on the
//! server, streamed through the panel's `ssh` session, read into the same
//! hits as the local search ([`crate::search::Hit`]).
//!
//! The text is found by `rg` when the server has it, else by `grep -r`
//! (with `--null` where it can: GNU, BSD, macOS; without it on BusyBox,
//! where a name holding `:<digits>:` can be misread). A name-only search
//! lists the folder with `find`. The command and the reading of its output
//! are pure ([`grep_cmd`], [`Reader`], [`Builder`]); [`run`] only moves
//! bytes between them and the child.
//!
//! What is the same as the local search: the name pattern and the hidden
//! rule (applied here, on the names the server gives), the per-file and
//! total caps, case and regex. What differs: `grep` reads a regex as POSIX
//! extended (`rg` as Rust's `regex`, the local syntax), `.gitignore` is not
//! read by either, and a case-blind plain text is not composed (NFC) on
//! the server. Each line found is matched again here as the local search
//! reads it, so the tools never add a hit the local search would not make.
//!
//! Where the `grep` fallback differs more (`rg` and `find` match local):
//! it walks into other filesystems and into hidden folders (their names
//! are dropped here); a file whose NUL comes
//! late keeps the lines found before it (`rg` drops the file); without
//! `--null` a name holding a newline is read as two. `rg`'s lines of a
//! file are held until the next file starts (to drop a binary one whole),
//! so the last file's lines show when the search ends.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;

use crate::follow_src::Kill;
use crate::pattern::Matcher;
use crate::remote::sh_quote;
use crate::search::{Flags, Hit, MAX_RESULTS, Needle, PER_FILE, Summary};
use crate::search_view::Msg;
use crate::session::{RemoteSession, SessionError, Stream, disconnected_msg};

/// What rg's note on a binary file says (after the path).
const NOTE: &[u8] = b": WARNING: stopped searching binary file";

/// The longest record kept, in bytes; a longer line keeps its head.
pub const RECORD_MAX: usize = 64 * 1024;
/// What a read of stdout takes.
const CHUNK: usize = 64 * 1024;
/// Stderr kept, in bytes.
const ERR_MAX: usize = 64 * 1024;

/// Which tool answered (the first line of the output says).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `rg --null`: `path NUL line:text NL`.
    Rg,
    /// `grep --null`: the same.
    Nul,
    /// `grep` without `--null`: `path:line:text NL`.
    Lines,
    /// `find`: `d` or `f`, then the path, then NUL.
    Find,
    /// `grep` does not read the regex (POSIX ERE is not Rust's syntax):
    /// nothing searched, its complaint on stderr.
    Bad,
}

impl Mode {
    /// The tool, for the title.
    pub fn tool(self) -> &'static str {
        match self {
            Mode::Rg => "rg",
            Mode::Nul | Mode::Lines | Mode::Bad => "grep",
            Mode::Find => "find",
        }
    }
}

impl Mode {
    fn of(header: &[u8]) -> Option<Mode> {
        match header {
            b"hdir-grep:rg" => Some(Mode::Rg),
            b"hdir-grep:nul" => Some(Mode::Nul),
            b"hdir-grep:lines" => Some(Mode::Lines),
            b"hdir-grep:find" => Some(Mode::Find),
            b"hdir-grep:bad" => Some(Mode::Bad),
            _ => None,
        }
    }
}

/// The search of `dir` on the server: `text` in files (as `flags` say), or
/// with no text, every name below. One `sh -c`, whatever the login shell;
/// it ends when its stdin closes (the `ssh` child is killed), so nothing is
/// left running when the results close. Hidden files are found by `rg`
/// only when `hidden` (the others always find them; the reader drops them).
pub fn grep_cmd(dir: &[u8], text: Option<&str>, flags: Flags, hidden: bool) -> Vec<u8> {
    cmd(dir, text, flags, hidden, true)
}

/// [`grep_cmd`]; without `rg`, `grep` is used even where `rg` is (tests).
fn cmd(dir: &[u8], text: Option<&str>, flags: Flags, hidden: bool, rg: bool) -> Vec<u8> {
    let q = sh_quote(dir);
    let cap = (PER_FILE + 1).to_string();
    let search: Vec<u8> = match text {
        None => [
            b"echo hdir-grep:find; find . -xdev -mindepth 1 ".as_slice(),
            // hidden names are dropped here anyway: not walked into
            if hidden {
                b""
            } else {
                b"\\( -name '.?*' -prune \\) -o "
            },
            b"\\( -type d -exec printf 'd%s\\0' {} + \\) -o -exec printf 'f%s\\0' {} + &",
        ]
        .concat(),
        Some(text) => {
            let pat = sh_quote(text.as_bytes());
            let case = if flags.case { "" } else { " -i" };
            let rg_line = [
                b"echo hdir-grep:rg; rg --no-config --no-ignore --null --line-number --with-filename \
--no-heading --color=never --crlf --one-file-system --max-filesize=64M --max-count="
                    .as_slice(),
                cap.as_bytes(),
                if hidden { b" --hidden" } else { b"" },
                if flags.regex { b"" } else { b" -F" },
                if flags.case { b" -s" } else { b" -i" },
                b" -e ",
                &pat,
                b" -- . &",
            ]
            .concat();
            // grep has no --crlf: its end anchor also takes a `\r`
            let pat = if flags.regex {
                sh_quote(crlf_ere(text).as_bytes())
            } else {
                pat
            };
            // a regex grep refuses: say so (and let grep say why) instead
            // of a search that finds nothing
            let check = [
                b"if ! { grep -E -e ".as_slice(),
                &pat,
                b" </dev/null >/dev/null 2>&1; [ $? -le 1 ]; }; then echo hdir-grep:bad; grep -E -e ",
                &pat,
                b" </dev/null >/dev/null & el",
            ]
            .concat();
            let grep = |null: bool| {
                [
                    if flags.regex { check.as_slice() } else { b"" },
                    if flags.regex { b"se " } else { b"" },
                    if null {
                        b"echo hdir-grep:nul; grep --null".as_slice()
                    } else {
                        b"echo hdir-grep:lines; grep"
                    },
                    b" -r -n -H -I -m ",
                    cap.as_bytes(),
                    if flags.regex { b" -E" } else { b" -F" },
                    case.as_bytes(),
                    b" -e ",
                    &pat,
                    b" -- . &",
                    if flags.regex { b" fi;" } else { b"" },
                ]
                .concat()
            };
            [
                if rg {
                    [
                        b"if command -v rg >/dev/null 2>&1; then ".as_slice(),
                        &rg_line,
                        b" elif",
                    ]
                    .concat()
                } else {
                    b"if".to_vec()
                },
                b" { grep --null -e x /dev/null >/dev/null 2>&1; [ $? -le 1 ]; }; then ".to_vec(),
                grep(true),
                b" else ".to_vec(),
                grep(false),
                b" fi;".to_vec(),
            ]
            .concat()
        }
    };
    // `read` is a builtin: the watcher holds the pipe by itself, and killing
    // it (after the search ended by itself) lets go of it
    let script = [
        b"exec 3<&0; cd -- ".as_slice(),
        &q,
        b" || exit 2; ",
        &search,
        b" p=$!; { while read -r x <&3; do :; done; kill $p; } >/dev/null 2>&1 & \
c=$!; wait $p; r=$?; kill $c 2>/dev/null; exit $r",
    ]
    .concat();
    [b"sh -c ".as_slice(), &sh_quote(&script)].concat()
}

/// `pat` (POSIX extended) with every end anchor `$` made `[\r]?$`, the `\r`
/// a raw byte in a bracket (no grep reads `\r`; ugrep reads a bare one as
/// a line break, two patterns): `foo$` finds the line `foo\r\n` as
/// the local search and `rg --crlf` do (HDIR-251). A `$` escaped or in a
/// bracket expression is a plain dollar sign and is kept; in a bracket a
/// backslash is plain too, and a `]` first in it (after `^`) is a member.
/// What the tool then matches is checked again on this side, without the
/// `\r` ([`Builder::hit`]).
fn crlf_ere(pat: &str) -> std::borrow::Cow<'_, str> {
    if !pat.contains('$') {
        return std::borrow::Cow::Borrowed(pat);
    }
    let mut out = String::with_capacity(pat.len() + 4);
    let mut it = pat.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                out.push(c);
                if let Some(n) = it.next() {
                    out.push(n);
                }
            }
            '[' => {
                out.push(c);
                if it.peek() == Some(&'^') {
                    out.push(it.next().unwrap_or('^'));
                }
                if it.peek() == Some(&']') {
                    out.push(it.next().unwrap_or(']'));
                }
                while let Some(b) = it.next() {
                    out.push(b);
                    match b {
                        ']' => break,
                        // [:class:], [=x=], [.x.]: their `]` does not close
                        '[' if matches!(it.peek(), Some(':' | '=' | '.')) => {
                            let kind = it.next().unwrap_or(':');
                            out.push(kind);
                            // not `kind`: in `[.].]` the `]` is the member
                            let mut prev = '\0';
                            for d in it.by_ref() {
                                out.push(d);
                                if prev == kind && d == ']' {
                                    break;
                                }
                                prev = d;
                            }
                        }
                        _ => {}
                    }
                }
            }
            '$' => out.push_str("[\r]?$"),
            _ => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// One thing the server found: a path below the folder (without `./`), and
/// for a text search the line (1-based) and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rec {
    pub path: Vec<u8>,
    pub line: Option<usize>,
    pub text: Vec<u8>,
    pub is_dir: bool,
    /// The line was longer than [`RECORD_MAX`]: `text` is its head.
    pub cut: bool,
}

/// Reads the output, in pieces as they come, into [`Rec`]s.
#[derive(Debug, Default)]
pub struct Reader {
    mode: Option<Mode>,
    /// The header was read (a wrong one leaves `mode` empty and reads
    /// nothing more).
    started: bool,
    buf: Vec<u8>,
    /// Where the unread part of `buf` starts (`buf` is compacted once per
    /// push, not once per record).
    pos: usize,
    /// The path of a record whose line is still to come.
    path: Option<Vec<u8>>,
    /// The head of a record too long, while its rest is skipped.
    over: Option<Vec<u8>>,
    /// `rg`: the lines of the file being read, held until the next file
    /// starts (rg prints a file's lines together): a NUL found after them
    /// makes it a binary file, which the local search skips whole.
    held: Vec<Rec>,
}

impl Reader {
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Rec> {
        let mut out = Vec::new();
        self.buf.extend_from_slice(bytes);
        self.read(&mut out);
        self.buf.drain(..self.pos);
        self.pos = 0;
        out
    }

    /// The output ended: what is still held.
    pub fn finish(&mut self) -> Vec<Rec> {
        std::mem::take(&mut self.held)
    }

    fn read(&mut self, out: &mut Vec<Rec>) {
        loop {
            if !self.started {
                let Some(head) = self.take(b'\n') else {
                    return;
                };
                self.started = true;
                self.mode = Mode::of(&head);
                continue;
            }
            let Some(mode) = self.mode else {
                self.pos = self.buf.len();
                return;
            };
            let rec = match mode {
                Mode::Rg | Mode::Nul => {
                    if self.path.is_none() {
                        // rg's note on a binary file it stopped reading
                        // ("path: WARNING: stopped searching binary file
                        // ...", no NUL) is no record: it drops the lines
                        // held for that file. A name may hold a newline,
                        // so only that note.
                        let rest = &self.buf[self.pos..];
                        let nul = rest.iter().position(|&b| b == 0);
                        let nl = rest.iter().position(|&b| b == b'\n');
                        let note = nl.filter(|&nl| {
                            mode == Mode::Rg
                                && nul.is_none_or(|z| nl < z)
                                && find(&rest[..nl], NOTE).is_some()
                        });
                        if let Some(nl) = note {
                            let at = find(&rest[..nl], NOTE).expect("just found");
                            let path = rel(&rest[..at]);
                            if self.held.first().is_some_and(|r| r.path == path) {
                                self.held.clear();
                            }
                            self.pos += nl + 1;
                            self.over = None;
                            continue;
                        }
                        match self.take(0) {
                            Some(p) => self.path = Some(p),
                            None => return,
                        }
                    }
                    let Some(rest) = self.take(b'\n') else {
                        return;
                    };
                    let path = self.path.take().expect("just read");
                    split_line(&rest).map(|(n, text)| Rec {
                        path: rel(&path),
                        line: Some(n),
                        cut: text.len() >= RECORD_MAX - 32,
                        text: text.to_vec(),
                        is_dir: false,
                    })
                }
                Mode::Lines => {
                    let Some(rec) = self.take(b'\n') else {
                        return;
                    };
                    split_path_line(&rec).map(|(path, n, text)| Rec {
                        path: rel(path),
                        line: Some(n),
                        cut: rec.len() >= RECORD_MAX,
                        text: text.to_vec(),
                        is_dir: false,
                    })
                }
                Mode::Bad => {
                    self.pos = self.buf.len();
                    return;
                }
                Mode::Find => {
                    let Some(rec) = self.take(0) else {
                        return;
                    };
                    match rec.split_first() {
                        Some((&k, path)) if k == b'd' || k == b'f' => Some(Rec {
                            path: rel(path),
                            line: None,
                            text: Vec::new(),
                            is_dir: k == b'd',
                            cut: false,
                        }),
                        _ => None,
                    }
                }
            };
            let Some(rec) = rec.filter(|r| !r.path.is_empty()) else {
                continue;
            };
            if mode == Mode::Rg {
                if self.held.first().is_some_and(|r| r.path != rec.path) {
                    out.append(&mut self.held);
                }
                self.held.push(rec);
            } else {
                out.push(rec);
            }
        }
    }

    /// What is unread up to `delim` (taken, without it). A record longer
    /// than [`RECORD_MAX`] keeps its head; the rest is dropped.
    fn take(&mut self, delim: u8) -> Option<Vec<u8>> {
        let rest = &self.buf[self.pos..];
        if let Some(i) = rest.iter().position(|&b| b == delim) {
            let got = rest[..i.min(RECORD_MAX)].to_vec();
            self.pos += i + 1;
            let got = self.over.take().unwrap_or(got);
            return Some(got);
        }
        if rest.len() > RECORD_MAX {
            if self.over.is_none() {
                self.over = Some(rest[..RECORD_MAX].to_vec());
            }
            self.pos = self.buf.len();
        }
        None
    }
}

/// Where `needle` first is in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `./a/b` as `a/b`; `.` (the folder itself) as nothing.
fn rel(path: &[u8]) -> Vec<u8> {
    let p = path.strip_prefix(b"./").unwrap_or(path);
    if p == b"." { Vec::new() } else { p.to_vec() }
}

/// `12:text` as the line number and the text.
fn split_line(rest: &[u8]) -> Option<(usize, &[u8])> {
    let colon = rest.iter().position(|&b| b == b':')?;
    let n = std::str::from_utf8(&rest[..colon]).ok()?.parse().ok()?;
    Some((n, &rest[colon + 1..]))
}

/// `path:12:text`: the path ends at the first `:<digits>:`.
fn split_path_line(rec: &[u8]) -> Option<(&[u8], usize, &[u8])> {
    rec.iter()
        .enumerate()
        .filter(|&(_, &b)| b == b':')
        .find_map(|(i, _)| {
            let rest = &rec[i + 1..];
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            (digits > 0 && rest.get(digits) == Some(&b':'))
                .then(|| split_line(rest).map(|(n, text)| (&rec[..i], n, text)))
                .flatten()
        })
}

/// Turns records into hits: the name pattern, the hidden rule and the
/// per-file cap, applied here; the snippet and its marks as the local
/// search makes them.
pub struct Builder {
    name: Matcher,
    hidden: bool,
    needle: Option<Needle>,
    mask_env: bool,
    lines: HashMap<Vec<u8>, usize>,
    /// The lines that came of each masked file.
    secret: HashMap<Vec<u8>, usize>,
    /// Files with more matching lines than [`PER_FILE`].
    pub trimmed: usize,
}

impl Builder {
    pub fn new(name: Matcher, hidden: bool, needle: Option<Needle>) -> Builder {
        Builder {
            name,
            hidden,
            needle,
            mask_env: true,
            lines: HashMap::new(),
            secret: HashMap::new(),
            trimmed: 0,
        }
    }

    pub fn with_mask_env(mut self, mask_env: bool) -> Builder {
        self.mask_env = mask_env;
        self
    }

    pub fn hit(&mut self, rec: Rec) -> Option<Hit> {
        let parts: Vec<&[u8]> = rec.path.split(|&b| b == b'/').collect();
        if !self.hidden && parts.iter().any(|p| p.starts_with(b".")) {
            return None;
        }
        // a name this side cannot spell (a backslash or bad bytes, from
        // Windows) would lead to a file that is not there
        if parts.iter().any(|p| {
            !crate::platform::usable_remote_name(&crate::platform::os_from_bytes(p.to_vec()))
        }) {
            return None;
        }
        let name = String::from_utf8_lossy(parts.last()?);
        if !self.name.filters(&name, rec.is_dir) {
            return None;
        }
        let secret_env =
            self.mask_env && !rec.is_dir && crate::env_guard::is_secret_env_name(&name);
        let masked_text = if secret_env && rec.line.is_some() {
            let raw = crate::search::line_text(&rec.text);
            // Remote grep streams individual matching lines without earlier
            // multiline quote context, so fail closed with `from_middle = true`.
            let masked = crate::envfile::LineMasker::new(true).mask_line(&raw);
            // the server stopped at its limit, maybe at values alone: a name
            // further down is not known of
            let sent = self.secret.entry(rec.path.clone()).or_insert(0);
            *sent += 1;
            if *sent == PER_FILE + 1 {
                self.trimmed += 1;
            }
            if let Some(nd) = &self.needle {
                // Drop hits that only matched a hidden secret value.
                nd.first(&masked)?;
            }
            Some(masked)
        } else {
            // the line as the local search reads it (no `\r`, composed) must
            // match too: the server's tool may differ (`a.` takes the `\r`
            // of a CRLF line; a text with a newline is two patterns to grep)
            if let (Some(_), Some(nd), false) = (rec.line, &self.needle, rec.cut) {
                nd.first(&crate::search::line_text(&rec.text))?;
            }
            None
        };
        let line = match rec.line {
            None => None,
            Some(n) => {
                let seen = self.lines.entry(rec.path.clone()).or_insert(0);
                *seen += 1;
                if *seen > PER_FILE {
                    if *seen == PER_FILE + 1 && !secret_env {
                        self.trimmed += 1;
                    }
                    return None;
                }
                Some(n)
            }
        };
        let (line, spans) = match line {
            None => (None, Vec::new()),
            Some(n) => {
                let text = masked_text.unwrap_or_else(|| crate::search::line_text(&rec.text));
                let col = self
                    .needle
                    .as_ref()
                    .and_then(|nd| nd.first(&text))
                    .unwrap_or(0);
                let shown = crate::search::snippet(&text, col);
                let spans = self
                    .needle
                    .as_ref()
                    .map(|nd| nd.spans(&shown))
                    .unwrap_or_default();
                (Some((n, shown)), spans)
            }
        };
        Some(Hit {
            rel: PathBuf::from(crate::platform::os_from_bytes(rec.path)),
            is_dir: rec.is_dir,
            line,
            size: None,
            modified: None,
            spans,
        })
    }
}

/// A search to run on a server.
pub struct Job {
    pub session: Arc<RemoteSession>,
    pub root: PathBuf,
    pub name: Matcher,
    pub text: Option<String>,
    pub flags: Flags,
    pub hidden: bool,
    pub mask_env: bool,
}

/// Run `job`, sending hits and the end to `tx` (as the local worker does).
/// The child is registered with `kill`, which stops it when the page
/// closes; nothing is sent after `cancel`.
pub(crate) fn run(
    job: Job,
    tx: &SyncSender<Msg>,
    cancel: &AtomicBool,
    kill: &Arc<Kill>,
    waited: &AtomicUsize,
) {
    let send = |m: Msg| crate::search_view::deliver(tx, m, cancel, waited);
    let dir = crate::platform::remote_bytes(job.root.as_os_str()).into_owned();
    let needle = job
        .text
        .as_deref()
        .and_then(|t| Needle::compile(t, job.flags.regex, job.flags.case).ok());
    let command = grep_cmd(&dir, job.text.as_deref(), job.flags, job.hidden);
    let stream = match job.session.follow_stream(&command) {
        Ok(s) => s,
        Err(SessionError::Disconnected) => {
            send(Msg::Failed(disconnected_msg().into()));
            return;
        }
        Err(e) => {
            send(Msg::Failed(e.message()));
            return;
        }
    };
    let Stream {
        mut stdout,
        stderr,
        handle,
    } = stream;
    // closed while it started: it must not run on
    if !kill.register(Arc::clone(&handle)) {
        handle.kill();
        handle.wait();
        return;
    }
    let errs = std::thread::Builder::new()
        .name("hdir-grep-err".into())
        .spawn(move || read_some(stderr));
    let mut reader = Reader::default();
    let mut builder = Builder::new(job.name, job.hidden, needle).with_mask_env(job.mask_env);
    let (mut found, mut capped) = (0usize, false);
    let mut buf = vec![0u8; CHUNK];
    let mut told = false;
    let mut ended = false;
    'read: while !ended {
        let recs = match stdout.read(&mut buf) {
            Ok(0) | Err(_) => {
                ended = true;
                reader.finish()
            }
            Ok(n) => reader.push(&buf[..n]),
        };
        if let (false, Some(mode)) = (told, reader.mode()) {
            told = true;
            send(Msg::Tool(mode.tool()));
        }
        for rec in recs {
            let Some(hit) = builder.hit(rec) else {
                continue;
            };
            if found == MAX_RESULTS {
                capped = true;
                break 'read;
            }
            if !send(Msg::Hit(hit)) {
                break 'read;
            }
            found += 1;
        }
    }
    if capped || kill.is_closed() || cancel.load(Ordering::Relaxed) {
        handle.kill();
    }
    let code = handle.wait();
    let err = errs.ok().and_then(|h| h.join().ok()).unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let err_lines: Vec<String> = String::from_utf8_lossy(&err)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(crate::search_view::clean)
        .collect();
    // no header: the folder could not be entered, or ssh failed
    if matches!(reader.mode(), None | Some(Mode::Bad)) || (code == Some(255) && !capped) {
        let why = err_lines
            .first()
            .cloned()
            .unwrap_or_else(|| crate::tr!("종료 코드 {}", "exit code {}", code.unwrap_or(-1)));
        send(Msg::Failed(why));
        return;
    }
    send(Msg::Done(Summary {
        found,
        capped,
        // an error line is a path that could not be read
        skipped: err_lines.len(),
        not_downloaded: 0,
        cancelled: false,
        trimmed: builder.trimmed,
        ..Summary::default()
    }));
}

/// Lines the viewer gets before a far line found on a server.
pub const WINDOW_BEFORE: usize = 2_000;
/// Lines after it.
pub const WINDOW_AFTER: usize = 20_000;
/// Bytes at most in the window.
pub const WINDOW_BYTES: usize = 4 * 1024 * 1024;

/// The command that reads the lines around `line` of the file `path` on a
/// server (the viewer reads only the head of a file): the command, and the
/// number of the first line it prints.
pub fn window_cmd(path: &[u8], line: usize) -> (Vec<u8>, usize) {
    let first = line.saturating_sub(WINDOW_BEFORE).max(1);
    let last = line.saturating_add(WINDOW_AFTER);
    let script = [
        format!("LC_ALL=C sed -n '{first},{last}p;{last}q' < ").as_bytes(),
        &sh_quote(path),
        format!(" | head -c {WINDOW_BYTES}").as_bytes(),
    ]
    .concat();
    ([b"sh -c ".as_slice(), &sh_quote(&script)].concat(), first)
}

/// What [`window_cmd`] printed, as the viewer's lines (a line the byte cap
/// cut is left out).
pub fn window_lines(out: &[u8]) -> Vec<String> {
    let mut lines: Vec<&[u8]> = out.split(|&b| b == b'\n').collect();
    // the piece after the last newline: empty, a last line without one,
    // or a line the cap cut
    if lines.last().is_some_and(|l| l.is_empty()) || out.len() >= WINDOW_BYTES {
        lines.pop();
    }
    lines
        .into_iter()
        .map(|l| {
            crate::preview::clean_line(&String::from_utf8_lossy(l.strip_suffix(b"\r").unwrap_or(l)))
        })
        .collect()
}

/// Up to [`ERR_MAX`] bytes of `r` (the rest is read and dropped).
fn read_some(mut r: Box<dyn Read + Send>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => return out,
            Ok(n) => {
                let room = ERR_MAX.saturating_sub(out.len());
                out.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::Needle;

    fn texts(recs: &[Rec]) -> Vec<(String, Option<usize>, String, bool)> {
        recs.iter()
            .map(|r| {
                (
                    String::from_utf8_lossy(&r.path).into_owned(),
                    r.line,
                    String::from_utf8_lossy(&r.text).into_owned(),
                    r.is_dir,
                )
            })
            .collect()
    }

    /// The records of `out`, pushed `step` bytes at a time.
    fn read(out: &[u8], step: usize) -> (Option<Mode>, Vec<Rec>) {
        let mut r = Reader::default();
        let mut recs = Vec::new();
        for part in out.chunks(step) {
            recs.extend(r.push(part));
        }
        recs.extend(r.finish());
        (r.mode(), recs)
    }

    fn t(p: &str, n: Option<usize>, s: &str, d: bool) -> (String, Option<usize>, String, bool) {
        (p.into(), n, s.into(), d)
    }

    #[test]
    fn nul_records_split_anywhere_keep_colons_and_newlines_in_names() {
        for header in ["hdir-grep:rg\n", "hdir-grep:nul\n"] {
            let out = [
                header.as_bytes(),
                b"./a:b\nc.txt\x002:the: text\n./x/y.rs\x0010:fn x\n",
            ]
            .concat();
            for step in [1, 2, 3, 7, 1000] {
                let (mode, recs) = read(&out, step);
                assert!(mode.is_some());
                assert_eq!(
                    texts(&recs),
                    [
                        t("a:b\nc.txt", Some(2), "the: text", false),
                        t("x/y.rs", Some(10), "fn x", false)
                    ],
                    "{header} {step}"
                );
            }
        }
    }

    #[test]
    fn without_nul_the_first_colon_number_colon_ends_the_path() {
        let out = b"hdir-grep:lines\n./a:b.txt:3:x:4:y\n./c:no number\n./d.txt:12:\n";
        let (mode, recs) = read(out, 5);
        assert_eq!(mode, Some(Mode::Lines));
        assert_eq!(
            texts(&recs),
            [
                t("a:b.txt", Some(3), "x:4:y", false),
                t("d.txt", Some(12), "", false)
            ]
        );
    }

    #[test]
    fn find_records_are_names_that_say_folder_or_file() {
        let out = b"hdir-grep:find\nd./sub\x00f./sub/a b.txt\x00f./new\nline\x00";
        let (mode, recs) = read(out, 4);
        assert_eq!(mode, Some(Mode::Find));
        assert_eq!(
            texts(&recs),
            [
                t("sub", None, "", true),
                t("sub/a b.txt", None, "", false),
                t("new\nline", None, "", false)
            ]
        );
    }

    #[test]
    fn an_over_long_record_keeps_its_head_and_the_next_one_reads() {
        let mut out = b"hdir-grep:rg\n./big\x001:".to_vec();
        out.extend(std::iter::repeat_n(b'x', RECORD_MAX * 3));
        out.extend(b"\n./n\x002:ok\n");
        let (_, recs) = read(&out, 4096);
        assert_eq!(recs.len(), 2);
        assert!(recs[0].text.len() <= RECORD_MAX);
        assert_eq!(texts(&recs[1..]), [t("n", Some(2), "ok", false)]);
    }

    #[test]
    fn a_crlf_line_matches_as_the_local_search_reads_it() {
        let re = |t: &str| Some(Needle::compile(t, true, false).unwrap());
        // the server's grep: `a.` took the `\r`; locally the line is `xa`
        let mut b = Builder::new(Matcher::new("*"), false, re("a."));
        assert!(b.hit(rec("f", Some(1), "xa\r")).is_none());
        assert!(b.hit(rec("f", Some(2), "xab\r")).is_some());
        // a newline in the text: grep reads two patterns, no line holds it
        let mut b = Builder::new(Matcher::new("*"), false, needle("a\nb"));
        assert!(b.hit(rec("f", Some(1), "a")).is_none());
        // a line cut to its head is kept as the server found it
        let mut b = Builder::new(Matcher::new("*"), false, needle("zzz"));
        let cut = Rec {
            cut: true,
            ..rec("f", Some(1), "aaa")
        };
        assert!(b.hit(cut).is_some());
    }

    #[test]
    fn an_end_anchor_also_takes_a_carriage_return_for_grep() {
        let e = |p: &str| crlf_ere(p).into_owned();
        assert_eq!(e("foo$"), "foo[\r]?$");
        assert_eq!(e("^$"), "^[\r]?$");
        assert_eq!(e("a$|b$"), "a[\r]?$|b[\r]?$");
        assert_eq!(e("(x$)"), "(x[\r]?$)");
        // escaped, or in a bracket: a plain dollar sign
        assert_eq!(e("a\\$b"), "a\\$b");
        assert_eq!(e("[$]x"), "[$]x");
        assert_eq!(e("[]$]$"), "[]$][\r]?$");
        assert_eq!(e("[^]$]"), "[^]$]");
        assert_eq!(e("[[:alpha:]$]$"), "[[:alpha:]$][\r]?$");
        // a backslash is plain in a bracket (POSIX): `]` closes it
        assert_eq!(e("[\\]$"), "[\\][\r]?$");
        // an escaped backslash, then an anchor
        assert_eq!(e("a\\\\$"), "a\\\\[\r]?$");
        // a collating element or class of `]` itself does not close
        assert_eq!(e("[[.].]$]x$"), "[[.].]$]x[\r]?$");
        assert_eq!(e("[[=]=]$]$"), "[[=]=]$][\r]?$");
        // unterminated or a lone backslash at the end: kept as it was
        assert_eq!(e("[a$"), "[a$");
        assert_eq!(e("[[:alpha$"), "[[:alpha$");
        assert_eq!(e("a$\\"), "a[\r]?$\\");
        assert_eq!(e("no anchor"), "no anchor");
        assert!(matches!(crlf_ere("x"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn grep_gets_the_crlf_pattern_and_rg_and_plain_text_do_not() {
        let re = Flags {
            regex: true,
            case: true,
        };
        let c = String::from_utf8(cmd(b"/d", Some("foo$"), re, false, true)).unwrap();
        assert!(c.contains("rg --no-config"), "{c}");
        assert!(c.contains("-e '\\''foo$'\\''"), "rg keeps it (--crlf): {c}");
        assert!(c.contains("-e '\\''foo[\r]?$'\\''"), "grep: {c}");
        let fixed = Flags {
            regex: false,
            case: true,
        };
        let c = String::from_utf8(cmd(b"/d", Some("foo$"), fixed, false, true)).unwrap();
        assert!(!c.contains('\r'), "a plain text is kept: {c}");
    }

    #[test]
    fn many_short_records_in_one_piece_read_in_one_pass() {
        let mut out = b"hdir-grep:rg\n".to_vec();
        for i in 0..50_000 {
            out.extend(format!("./f{}\x00{}:x\n", i % 7, i + 1).as_bytes());
        }
        let t = std::time::Instant::now();
        let (_, recs) = read(&out, out.len());
        assert_eq!(recs.len(), 50_000);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn window_lines_keep_a_last_line_without_a_newline() {
        assert_eq!(window_lines(b"a\r\nb\nc"), ["a", "b", "c"]);
        assert_eq!(window_lines(b"a\nb\n"), ["a", "b"]);
        let mut big = vec![b'x'; WINDOW_BYTES - 2];
        big.extend(b"\nyy");
        assert_eq!(window_lines(&big).len(), 1, "the cut line is left out");
    }

    #[test]
    fn a_line_without_a_nul_is_a_note_not_a_record() {
        let out =
            b"hdir-grep:rg\n./a\x001:x\n./a: WARNING: stopped searching binary file after match (found \"\\0\" byte around offset 9)\n./b\x002:y\n";
        for step in [1, 5, 100] {
            let (_, recs) = read(out, step);
            // the note says `a` is binary: its lines go, as locally
            assert_eq!(texts(&recs), [t("b", Some(2), "y", false)], "{step}");
        }
    }

    #[test]
    fn a_regex_the_server_refuses_has_its_own_header() {
        let (mode, recs) = read(b"hdir-grep:bad\n", 3);
        assert_eq!(mode, Some(Mode::Bad));
        assert!(recs.is_empty());
    }

    #[test]
    fn output_without_a_header_gives_no_mode_and_no_record() {
        let (mode, recs) = read(b"sh: cd: /gone: No such file\n", 3);
        assert_eq!(mode, None);
        assert!(recs.is_empty());
    }

    fn rec(path: &str, line: Option<usize>, text: &str) -> Rec {
        Rec {
            path: path.as_bytes().to_vec(),
            line,
            text: text.as_bytes().to_vec(),
            is_dir: false,
            cut: false,
        }
    }

    fn needle(t: &str) -> Option<Needle> {
        Some(Needle::compile(t, false, false).unwrap())
    }

    #[test]
    fn the_name_pattern_and_the_hidden_rule_apply_on_this_side() {
        let all = ["a.rs", "b.txt", ".git/c.rs", "d/.e.rs", "d/f.rs"];
        let found = |hidden: bool| {
            let mut b = Builder::new(Matcher::new("*.rs"), hidden, needle("needle"));
            all.iter()
                .filter_map(|p| b.hit(rec(p, Some(1), "needle")))
                .map(|h| h.rel.to_string_lossy().replace('\\', "/"))
                .collect::<Vec<_>>()
        };
        assert_eq!(found(false), ["a.rs", "d/f.rs"]);
        assert_eq!(found(true), ["a.rs", ".git/c.rs", "d/.e.rs", "d/f.rs"]);
    }

    #[test]
    fn a_file_gives_at_most_per_file_lines_and_the_cut_is_counted() {
        let mut b = Builder::new(Matcher::new("*"), false, needle("x"));
        let mut n = 0;
        for i in 1..=PER_FILE + 2 {
            n += usize::from(b.hit(rec("log", Some(i), "x")).is_some());
        }
        assert_eq!(n, PER_FILE);
        assert!(b.hit(rec("other", Some(1), "x")).is_some());
        assert_eq!(b.trimmed, 1);
    }

    #[test]
    fn a_line_hit_has_its_snippet_and_the_text_marked() {
        let mut b = Builder::new(Matcher::new("*"), false, needle("needle"));
        let h = b.hit(rec("a.txt", Some(5), "\tthe NEEDLE\r")).unwrap();
        assert_eq!(h.line, Some((5, "the NEEDLE".to_string())));
        assert_eq!(h.spans, [(4, 10)]);
        assert_eq!((h.size, h.modified), (None, None));
        // a name hit: a folder by the folder rule
        let mut b = Builder::new(Matcher::new("sub"), false, None);
        let dir = Rec {
            is_dir: true,
            ..rec("x/sub", None, "")
        };
        let h = b.hit(dir).unwrap();
        assert!(h.is_dir && h.line.is_none());
    }

    #[cfg(unix)]
    mod script {
        use super::*;
        use std::io::Read;
        use std::os::unix::ffi::OsStrExt;

        /// Run `cmd` as `ssh` would on the server, stdin held open (closing
        /// it stops the search): what it printed, and its exit code.
        fn run(cmd: &[u8]) -> (Vec<u8>, Option<i32>) {
            let mut child = std::process::Command::new("sh")
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(cmd))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let _held = child.stdin.take();
            let mut out = Vec::new();
            child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
            (out, child.wait().unwrap().code())
        }

        fn tree() -> tempfile::TempDir {
            let t = tempfile::tempdir().unwrap();
            std::fs::write(t.path().join("it's a $file.txt"), "x\nneedle 1\nNEEDLE 2\n").unwrap();
            std::fs::create_dir(t.path().join("한글 dir")).unwrap();
            std::fs::write(t.path().join("한글 dir/b.txt"), "a needle\nabc\n-x here\n").unwrap();
            std::fs::write(t.path().join("bin.dat"), b"needle\x00\x01").unwrap();
            t
        }

        fn lines_of(out: &[u8]) -> Vec<(String, usize)> {
            let (mode, recs) = read(out, 1000);
            assert!(mode.is_some(), "{}", String::from_utf8_lossy(out));
            let mut got: Vec<_> = recs
                .iter()
                .map(|r| {
                    (
                        String::from_utf8_lossy(&r.path).into_owned(),
                        r.line.unwrap(),
                    )
                })
                .collect();
            got.sort();
            got
        }

        fn grep(dir: &std::path::Path, text: &str, flags: Flags, rg: bool) -> Vec<(String, usize)> {
            let (out, code) = run(&cmd(
                dir.as_os_str().as_bytes(),
                Some(text),
                flags,
                false,
                rg,
            ));
            assert!(code.is_some_and(|c| c <= 1), "{code:?}");
            lines_of(&out)
        }

        fn each_tool() -> Vec<bool> {
            let has_rg = std::process::Command::new("sh")
                .args(["-c", "command -v rg"])
                .output()
                .is_ok_and(|o| o.status.success());
            if has_rg {
                vec![false, true]
            } else {
                vec![false]
            }
        }

        #[test]
        fn every_line_in_odd_names_and_no_binary_file() {
            let t = tree();
            for rg in each_tool() {
                assert_eq!(
                    grep(t.path(), "needle", Flags::default(), rg),
                    [
                        ("it's a $file.txt".to_string(), 2),
                        ("it's a $file.txt".to_string(), 3),
                        ("한글 dir/b.txt".to_string(), 1)
                    ],
                    "rg {rg}"
                );
            }
        }

        #[test]
        fn regex_case_and_a_text_that_looks_like_an_option() {
            let t = tree();
            for rg in each_tool() {
                let re = Flags {
                    regex: true,
                    case: true,
                };
                assert_eq!(
                    grep(t.path(), "^N.*2$", re, rg),
                    [("it's a $file.txt".to_string(), 3)],
                    "rg {rg}"
                );
                // a literal: the dot is a dot
                assert!(
                    grep(t.path(), "a.c", Flags::default(), rg).is_empty(),
                    "rg {rg}"
                );
                assert_eq!(
                    grep(t.path(), "-x", Flags::default(), rg),
                    [("한글 dir/b.txt".to_string(), 3)],
                    "rg {rg}"
                );
                // quotes and dollars reach the tool as typed
                assert!(grep(t.path(), "it's $HOME", Flags::default(), rg).is_empty());
            }
        }

        #[test]
        fn a_name_search_lists_folders_and_files() {
            let dir = tree();
            let (out, code) = run(&cmd(
                dir.path().as_os_str().as_bytes(),
                None,
                Flags::default(),
                false,
                true,
            ));
            assert_eq!(code, Some(0));
            let (mode, recs) = read(&out, 1000);
            assert_eq!(mode, Some(Mode::Find));
            let mut got = texts(&recs);
            got.sort();
            assert!(got.contains(&t("한글 dir", None, "", true)), "{got:?}");
            assert!(
                got.contains(&t("한글 dir/b.txt", None, "", false)),
                "{got:?}"
            );
            assert_eq!(got.len(), 4, "{got:?}");
        }

        #[test]
        fn a_nul_after_matches_leaves_no_note_in_the_paths() {
            let dir = tempfile::tempdir().unwrap();
            let mut late = b"needle one\n".to_vec();
            late.extend(std::iter::repeat_n(b'a', 300_000));
            late.extend(b"\nneedle two\n\x00x\n");
            std::fs::write(dir.path().join("late.bin"), late).unwrap();
            std::fs::write(dir.path().join("ok.txt"), "needle\n").unwrap();
            for rg in each_tool() {
                let got = grep(dir.path(), "needle", Flags::default(), rg);
                assert!(got.contains(&("ok.txt".to_string(), 1)), "rg {rg}: {got:?}");
                // rg: a binary file is skipped whole, as locally (grep may
                // keep the lines it printed before the NUL)
                let allowed = |p: &str| p == "ok.txt" || (!rg && p == "late.bin");
                assert!(got.iter().all(|(p, _)| allowed(p)), "rg {rg}: {got:?}");
            }
        }

        /// What the search finds as hits (reader and builder).
        fn hits(dir: &std::path::Path, text: &str, flags: Flags, rg: bool) -> Vec<(String, usize)> {
            let (out, _) = run(&cmd(
                dir.as_os_str().as_bytes(),
                Some(text),
                flags,
                false,
                rg,
            ));
            let (_, recs) = read(&out, 1000);
            let nd = Needle::compile(text, flags.regex, flags.case).ok();
            let mut b = Builder::new(Matcher::new("*"), false, nd);
            let mut got: Vec<_> = recs
                .into_iter()
                .filter_map(|r| b.hit(r))
                .map(|h| (h.rel.to_string_lossy().into_owned(), h.line.unwrap().0))
                .collect();
            got.sort();
            got
        }

        /// The first hit's snippet and marks.
        fn first_hit(
            dir: &std::path::Path,
            text: &str,
            flags: Flags,
            rg: bool,
        ) -> (String, Vec<(usize, usize)>) {
            let (out, _) = run(&cmd(
                dir.as_os_str().as_bytes(),
                Some(text),
                flags,
                false,
                rg,
            ));
            let (_, recs) = read(&out, 1000);
            let nd = Needle::compile(text, flags.regex, flags.case).ok();
            let mut b = Builder::new(Matcher::new("*"), false, nd);
            let h = recs.into_iter().find_map(|r| b.hit(r)).expect("a hit");
            (h.line.unwrap().1, h.spans)
        }

        #[test]
        fn crlf_files_match_as_they_do_locally() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("w.txt"), "foo\r\nxa\r\nb\r\n").unwrap();
            let re = Flags {
                regex: true,
                case: false,
            };
            for rg in each_tool() {
                assert!(hits(dir.path(), "a.", re, rg).is_empty(), "rg {rg}");
                assert_eq!(hits(dir.path(), "^b", re, rg), [("w.txt".to_string(), 3)]);
                // the end anchor before a `\r`, as locally (HDIR-251)
                let one = |l: usize| vec![("w.txt".to_string(), l)];
                assert_eq!(hits(dir.path(), "foo$", re, rg), one(1), "rg {rg}");
                assert_eq!(hits(dir.path(), "x?a$", re, rg), one(2), "rg {rg}");
                assert_eq!(
                    hits(dir.path(), "^(foo|b)$", re, rg),
                    [one(1), one(3)].concat()
                );
                assert_eq!(hits(dir.path(), "o$|^z", re, rg), one(1), "rg {rg}");
                let blind = Flags {
                    regex: true,
                    case: false,
                };
                assert_eq!(hits(dir.path(), "FOO$", blind, rg), one(1), "rg {rg}");
                // the shown line has no `\r`, and the mark is on the text
                let (snippet, spans) = first_hit(dir.path(), "oo$", re, rg);
                assert_eq!(snippet, "foo", "rg {rg}");
                assert_eq!(spans, [(1, 3)], "rg {rg}");
            }
        }

        #[test]
        fn a_name_search_does_not_walk_into_hidden_folders() {
            let dir = tree();
            std::fs::create_dir(dir.path().join(".git")).unwrap();
            std::fs::write(dir.path().join(".git/x"), "").unwrap();
            let names = |hidden: bool| {
                let (out, _) = run(&cmd(
                    dir.path().as_os_str().as_bytes(),
                    None,
                    Flags::default(),
                    hidden,
                    true,
                ));
                let (_, recs) = read(&out, 1000);
                texts(&recs).into_iter().map(|r| r.0).collect::<Vec<_>>()
            };
            assert!(!names(false).iter().any(|n| n.starts_with(".git")));
            assert!(names(true).contains(&".git/x".to_string()));
        }

        #[test]
        fn closing_stdin_stops_the_search_on_the_server() {
            // an `rg` that would run for a minute
            let bin = tempfile::tempdir().unwrap();
            let rg = bin.path().join("rg");
            crate::testutil::write_script(&rg, "#!/bin/sh\nexec sleep 60\n");
            let dir = tree();
            let path = format!(
                "{}:{}",
                bin.path().display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let c = grep_cmd(
                dir.path().as_os_str().as_bytes(),
                Some("x"),
                Flags::default(),
                false,
            );
            let mut child = std::process::Command::new("sh")
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(&c))
                .env("PATH", path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // read on a thread: a script that fails says nothing, and the
            // test must not hang on it
            let mut out = child.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut head = [0u8; 13];
                let got = out.read_exact(&mut head).map(|_| head);
                let mut rest = Vec::new();
                let _ = tx.send(got.map_err(|e| e.to_string()));
                // stdout closes once the fake rg (`sleep`) is gone
                let _ = out.read_to_end(&mut rest);
                let _ = tx.send(Ok([0u8; 13]));
            });
            let wait = std::time::Duration::from_secs(30);
            let head = rx.recv_timeout(wait).expect("no header in time").unwrap();
            assert_eq!(&head, b"hdir-grep:rg\n");
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(child.try_wait().unwrap().is_none(), "still searching");
            drop(child.stdin.take());
            let t = std::time::Instant::now();
            while child.try_wait().unwrap().is_none() {
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(30),
                    "the search ran on"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let closed = rx.recv_timeout(wait);
            assert!(closed.is_ok(), "stdout still open: the fake rg runs on");
        }

        #[test]
        fn a_regex_the_server_tool_refuses_says_so_before_searching() {
            let dir = tree();
            let re = Flags {
                regex: true,
                case: false,
            };
            // a regex grep refuses (GNU grep reads much more than POSIX
            // says; an open bracket no grep reads)
            let (out, code) = run(&cmd(
                dir.path().as_os_str().as_bytes(),
                Some("[needle"),
                re,
                false,
                false,
            ));
            assert_eq!(
                read(&out, 100).0,
                Some(Mode::Bad),
                "{}",
                String::from_utf8_lossy(&out)
            );
            assert_ne!(code, Some(0));
            // rg reads it
            if each_tool().contains(&true) {
                assert_eq!(
                    grep(dir.path(), "(?i)NEEDLE 1", re, true),
                    [("it's a $file.txt".to_string(), 2)]
                );
            }
        }

        #[test]
        fn a_window_around_a_far_line_is_read_from_the_server() {
            let dir = tempfile::tempdir().unwrap();
            let p = dir.path().join("big it's.log");
            let body: String = (1..=30_000).map(|i| format!("l{i}\n")).collect();
            std::fs::write(&p, body).unwrap();
            let (c, first) = window_cmd(p.as_os_str().as_bytes(), 25_000);
            assert_eq!(first, 25_000 - WINDOW_BEFORE);
            let (out, code) = run(&c);
            assert_eq!(code, Some(0));
            let lines: Vec<&[u8]> = out
                .split(|&b| b == b'\n')
                .filter(|l| !l.is_empty())
                .collect();
            assert_eq!(lines[0], format!("l{first}").as_bytes());
            assert_eq!(lines.last().unwrap(), b"l30000");
        }

        #[test]
        fn a_missing_folder_prints_no_header() {
            let (out, code) = run(&grep_cmd(
                b"/no/such/dir/here",
                Some("x"),
                Flags::default(),
                false,
            ));
            assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
            assert_ne!(code, Some(0));
        }
    }
}
