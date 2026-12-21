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
//! the server.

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
        None => {
            b"echo hdir-grep:find; find . -mindepth 1 \\( -type d -exec printf 'd%s\\0' {} + \\) \
-o -exec printf 'f%s\\0' {} + &"
                .to_vec()
        }
        Some(text) => {
            let pat = sh_quote(text.as_bytes());
            let case = if flags.case { "" } else { " -i" };
            let rg_line = [
                b"echo hdir-grep:rg; rg --no-config --no-ignore --null --line-number --with-filename \
--no-heading --color=never --max-filesize=64M --max-count="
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

/// One thing the server found: a path below the folder (without `./`), and
/// for a text search the line (1-based) and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rec {
    pub path: Vec<u8>,
    pub line: Option<usize>,
    pub text: Vec<u8>,
    pub is_dir: bool,
}

/// Reads the output, in pieces as they come, into [`Rec`]s.
#[derive(Debug, Default)]
pub struct Reader {
    mode: Option<Mode>,
    /// The header was read (a wrong one leaves `mode` empty and reads
    /// nothing more).
    started: bool,
    buf: Vec<u8>,
    /// The path of a record whose line is still to come.
    path: Option<Vec<u8>>,
    /// The head of a record too long, while its rest is skipped.
    over: Option<Vec<u8>>,
}

impl Reader {
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Rec> {
        let mut out = Vec::new();
        self.buf.extend_from_slice(bytes);
        loop {
            if !self.started {
                let Some(head) = self.take(b'\n') else {
                    return out;
                };
                self.started = true;
                self.mode = Mode::of(&head);
                continue;
            }
            let Some(mode) = self.mode else {
                self.buf.clear();
                return out;
            };
            let rec = match mode {
                Mode::Rg | Mode::Nul => {
                    if self.path.is_none() {
                        // rg's note on a binary file it stopped reading
                        // ("path: WARNING: stopped searching binary file
                        // ...", no NUL) is no record: dropped whole. A
                        // name may hold a newline, so only that note.
                        let nul = self.buf.iter().position(|&b| b == 0);
                        let nl = self.buf.iter().position(|&b| b == b'\n');
                        let note = |nl: &usize| {
                            mode == Mode::Rg
                                && nul.is_none_or(|z| *nl < z)
                                && self.buf[..*nl].windows(NOTE.len()).any(|w| w == NOTE)
                        };
                        if let Some(nl) = nl.filter(note) {
                            self.buf.drain(..=nl);
                            self.over = None;
                            continue;
                        }
                        match self.take(0) {
                            Some(p) => self.path = Some(p),
                            None => return out,
                        }
                    }
                    let Some(rest) = self.take(b'\n') else {
                        return out;
                    };
                    let path = self.path.take().expect("just read");
                    split_line(&rest).map(|(n, text)| Rec {
                        path: rel(&path),
                        line: Some(n),
                        text: text.to_vec(),
                        is_dir: false,
                    })
                }
                Mode::Lines => {
                    let Some(rec) = self.take(b'\n') else {
                        return out;
                    };
                    split_path_line(&rec).map(|(path, n, text)| Rec {
                        path: rel(path),
                        line: Some(n),
                        text: text.to_vec(),
                        is_dir: false,
                    })
                }
                Mode::Bad => {
                    self.buf.clear();
                    return out;
                }
                Mode::Find => {
                    let Some(rec) = self.take(0) else {
                        return out;
                    };
                    match rec.split_first() {
                        Some((&k, path)) if k == b'd' || k == b'f' => Some(Rec {
                            path: rel(path),
                            line: None,
                            text: Vec::new(),
                            is_dir: k == b'd',
                        }),
                        _ => None,
                    }
                }
            };
            if let Some(rec) = rec.filter(|r| !r.path.is_empty()) {
                out.push(rec);
            }
        }
    }

    /// What is in the buffer up to `delim` (taken out, without it). A record
    /// that grows past [`RECORD_MAX`] keeps its head; the rest is dropped.
    fn take(&mut self, delim: u8) -> Option<Vec<u8>> {
        if let Some(i) = self.buf.iter().position(|&b| b == delim) {
            let mut got: Vec<u8> = self.buf.drain(..=i).collect();
            got.pop();
            return Some(match self.over.take() {
                Some(head) => head,
                None => got,
            });
        }
        if self.buf.len() > RECORD_MAX {
            if self.over.is_none() {
                self.over = Some(self.buf[..RECORD_MAX].to_vec());
            }
            self.buf.clear();
        }
        None
    }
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
    lines: HashMap<Vec<u8>, usize>,
    /// Files with more matching lines than [`PER_FILE`].
    pub trimmed: usize,
}

impl Builder {
    pub fn new(name: Matcher, hidden: bool, needle: Option<Needle>) -> Builder {
        Builder {
            name,
            hidden,
            needle,
            lines: HashMap::new(),
            trimmed: 0,
        }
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
        let line = match rec.line {
            None => None,
            Some(n) => {
                let seen = self.lines.entry(rec.path.clone()).or_insert(0);
                *seen += 1;
                if *seen > PER_FILE {
                    if *seen == PER_FILE + 1 {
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
                let text = crate::search::line_text(&rec.text);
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
    let mut builder = Builder::new(job.name, job.hidden, needle);
    let (mut found, mut capped) = (0usize, false);
    let mut buf = vec![0u8; CHUNK];
    let mut told = false;
    'read: loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let recs = reader.push(&buf[..n]);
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
        cancelled: false,
        trimmed: builder.trimmed,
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
    // the piece after the last newline: empty, or cut by the cap
    lines.pop();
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
    fn a_line_without_a_nul_is_a_note_not_a_record() {
        let out =
            b"hdir-grep:rg\n./a\x001:x\n./a: WARNING: stopped searching binary file after match (found \"\\0\" byte around offset 9)\n./b\x002:y\n";
        for step in [1, 5, 100] {
            let (_, recs) = read(out, step);
            assert_eq!(
                texts(&recs),
                [t("a", Some(1), "x", false), t("b", Some(2), "y", false)],
                "{step}"
            );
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
                assert!(
                    got.iter().all(|(p, _)| p == "ok.txt" || p == "late.bin"),
                    "rg {rg}: {got:?}"
                );
            }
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
