//! Disk usage of a remote folder: one `du` on the server, streamed through
//! the panel's `ssh` session, reported in the same messages as the local
//! walker ([`crate::du::Msg`]) so the pane does not tell them apart.
//!
//! The run: the folder is listed first (kinds and names, so the rows appear
//! at once with `~`), then `du -x -k -a -d 1` prints one line per child as
//! it is counted (`-a`: files too, which plain `-d 1` leaves out; the kinds
//! come from the listing, which `du` does not give). The command and the
//! reading of its output are pure ([`du_cmd`], [`Tally`]); [`spawn`] only
//! moves bytes between them and the child.
//!
//! What is counted is what `du` counts: allocated blocks, a hardlinked file
//! once per run, symlinks not followed, other filesystems not entered
//! (`-x`).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::coalesce;
use crate::du::{Kind, Msg, Row, Scan};
use crate::follow_remote::Lines;
use crate::follow_src::Kill;
use crate::remote::{RemoteEntry, RemoteKind, list_cmd, parse_listing, sh_quote};
use crate::session::{RemoteSession, SessionError, Stream, disconnected_msg, first_line};

/// First line of the output: the records end with NUL (GNU `du -0`).
pub const HEADER_NUL: &[u8] = b"hdir-du:0";
/// First line of the output: the records end with a newline.
pub const HEADER_LINES: &[u8] = b"hdir-du:1";
/// First line of the output: newline-ended, and only folders are listed
/// (BSD and macOS `du` refuse `-a` together with `-d`).
pub const HEADER_DIRS: &[u8] = b"hdir-du:2";
/// The longest record kept, in bytes (a path is at most a few KiB).
pub const RECORD_MAX: usize = 16 * 1024;
/// Stderr lines kept for an error text.
const KEEP_LINES: usize = 8;
/// What a read of stdout takes.
const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Nul,
    Lines,
}

/// `dir` as `du` is given it and prints it: no trailing slash (but `/`).
pub fn normalize_dir(dir: &[u8]) -> Vec<u8> {
    if dir.is_empty() {
        return b".".to_vec();
    }
    let end = dir.iter().rposition(|&b| b != b'/').map_or(1, |i| i + 1);
    dir[..end].to_vec()
}

/// The remote command: `sh -c` with a script that picks the `du` the server
/// has, and ends `du` as soon as stdin (the `ssh` pipe, held open by us)
/// closes, so nothing is left running when the pane is closed. Like
/// [`crate::remote::follow_cmd`]. The first line it prints says which `du`:
///
/// - `hdir-du:0` GNU: `-a -0 -d 1`, NUL-ended records (names with newlines)
/// - `hdir-du:1` BusyBox: `-a -d 1`, newline-ended
/// - `hdir-du:2` BSD, macOS: `-d 1` (folders only; the files' sizes come
///   from the listing, which are lengths), newline-ended. Its names are
///   printed with `?` for what the locale cannot print, so it runs in a
///   UTF-8 locale the server has (en_US, else C.UTF-8, else C). It counts
///   apparent sizes (`-A`) when it can, as the files' lengths are: one unit
///   in a pane. Without `-A` the folders are counted by allocated blocks and
///   the files by length (a server that old is rare).
pub fn du_cmd(dir: &[u8]) -> Vec<u8> {
    let norm = normalize_dir(dir);
    let mut q = sh_quote(&norm);
    // a slash after the name makes `du` go into a symlinked folder (it does
    // not follow a link given on its command line otherwise; the listing
    // does). The paths it prints are read tolerantly (see `locate`).
    if norm != b"/" {
        q.push(b'/');
    }
    // the probes run on a file: `-d 0` of a folder would walk all of it
    let script = [
        b"exec 3<&0; if du -k -0 -d 0 /dev/null >/dev/null 2>&1; then echo hdir-du:0; \
LC_ALL=C du -x -k -a -0 -d 1 -- "
            .as_slice(),
        &q,
        b" & elif du -k -a -d 0 /dev/null >/dev/null 2>&1; then echo hdir-du:1; \
LC_ALL=C du -x -k -a -d 1 -- ",
        &q,
        // BSD: a UTF-8 locale the server has (`locale -a` lists them), else
        // C (a server with no `locale` command: en_US.UTF-8, as it was); `-A` (apparent size) when `du` takes it, so that the files,
        // whose sizes are the listing's lengths, and the folders are in one
        // unit
        b" & else echo hdir-du:2; l=C; if L=$(locale -a 2>/dev/null); then \
for c in en_US.UTF-8 en_US.utf8 C.UTF-8 C.utf8; do \
if printf '%s\\n' \"$L\" | grep -qx \"$c\" 2>/dev/null; then l=$c; break; fi; done; \
else l=en_US.UTF-8; fi; a=; if du -A -k -d 0 /dev/null >/dev/null 2>&1; then a=-A; fi; \
LC_ALL=$l du -x -k $a -d 1 -- ",
        &q,
        // `read` is a builtin: the watcher holds the pipe by itself, and
        // killing it (after `du` ended by itself) lets go of it, with no
        // `cat` left behind
        b" & fi; p=$!; { while read -r x <&3; do :; done; kill $p; } >/dev/null 2>&1 & \
c=$!; wait $p; r=$?; kill $c 2>/dev/null; exit $r",
    ]
    .concat();
    [b"sh -c ".as_slice(), &sh_quote(&script)].concat()
}

/// `(KiB, path)` of one `du` record. The size and the path are told apart
/// by the first TAB, so a path may hold tabs and spaces.
pub fn parse_du_record(rec: &[u8]) -> Option<(u64, &[u8])> {
    let tab = rec.iter().position(|&b| b == b'\t')?;
    let (num, rest) = rec.split_at(tab);
    let path = &rest[1..];
    if num.is_empty() || path.is_empty() || !num.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let kib = std::str::from_utf8(num).ok()?.parse().ok()?;
    Some((kib, path))
}

/// Cuts the stdout of [`du_cmd`] into records.
#[derive(Default)]
pub struct Records {
    mode: Option<Mode>,
    buf: Vec<u8>,
    /// The record in hand was too long: dropped up to its end.
    skipping: bool,
    /// The header said only folders are listed.
    dirs_only: bool,
}

impl Records {
    /// Known once the first line has come.
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// Only folders are listed: the files' sizes are to come from elsewhere.
    pub fn dirs_only(&self) -> bool {
        self.dirs_only
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for &b in bytes {
            let sep = if self.mode == Some(Mode::Nul) {
                0
            } else {
                b'\n'
            };
            if b == sep {
                self.end_record(&mut out);
            } else if !self.skipping {
                if self.buf.len() >= RECORD_MAX {
                    self.buf.clear();
                    self.skipping = true;
                    self.mode.get_or_insert(Mode::Lines);
                } else {
                    self.buf.push(b);
                }
            }
        }
        out
    }

    fn end_record(&mut self, out: &mut Vec<Vec<u8>>) {
        let rec = std::mem::take(&mut self.buf);
        let skipped = std::mem::replace(&mut self.skipping, false);
        if self.mode.is_none() {
            if rec == HEADER_NUL {
                self.mode = Some(Mode::Nul);
                return;
            }
            if rec == HEADER_LINES || rec == HEADER_DIRS {
                self.mode = Some(Mode::Lines);
                self.dirs_only = rec == HEADER_DIRS;
                return;
            }
            // no header: the first line is data
            self.mode = Some(Mode::Lines);
        }
        if !skipped && !rec.is_empty() {
            out.push(rec);
        }
    }

    /// The record that had no end when the output did.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        let rec = std::mem::take(&mut self.buf);
        (!std::mem::replace(&mut self.skipping, false) && !rec.is_empty()).then_some(rec)
    }
}

/// Where a printed path is, relative to the folder counted.
#[derive(Debug, PartialEq, Eq)]
pub enum Located<'a> {
    Root,
    Child(&'a [u8]),
    /// Not a direct child (deeper, or another folder).
    Outside,
}

/// `dir` is [`normalize_dir`]'s.
pub fn locate<'a>(dir: &[u8], path: &'a [u8]) -> Located<'a> {
    let Some(rest) = path.strip_prefix(dir) else {
        return Located::Outside;
    };
    // `/` ends in the slash that separates; another folder's name goes on
    if dir != b"/" && !rest.is_empty() && rest[0] != b'/' {
        return Located::Outside;
    }
    let start = rest.iter().position(|&b| b != b'/').unwrap_or(rest.len());
    let name = &rest[start..];
    if name.is_empty() {
        Located::Root
    } else if name.contains(&b'/') {
        Located::Outside
    } else {
        Located::Child(name)
    }
}

/// Which child a line of `du`'s stderr is about: `None` is the folder
/// itself (or not told). `names` are the children's names as text.
pub fn attribute_error(line: &str, dir: &[u8], names: &[String]) -> Option<usize> {
    let dir = String::from_utf8_lossy(dir);
    let prefix = if dir.ends_with('/') {
        dir.into_owned()
    } else {
        format!("{dir}/")
    };
    let rest = &line[line.find(&prefix)? + prefix.len()..];
    names
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            rest.strip_prefix(n.as_str()).is_some_and(|after| {
                // where the name ends: a path goes on, or a quote, or the
                // message (`name: Permission denied`)
                after.is_empty() || after.starts_with(['/', '\'', '"', ':', '\u{2019}'])
            })
        })
        .max_by_key(|(_, n)| n.len())
        .map(|(i, _)| i)
}

/// The text of a GNU `du` error line with its shell quoting undone. GNU
/// quotes a name in the shell's way, as adjacent words: `'...'` (literal,
/// a backslash is a backslash), `$'...'` (C escapes: `\NNN` octal, `\n`,
/// `\t`, `\\`, `\'`, ...; used for bytes that are not printable) and
/// `"..."` (when the name holds a single quote). A quote that is never
/// closed is left as it is.
fn shell_unquote(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let (open, skip) = match b[i] {
            b'$' if b.get(i + 1) == Some(&b'\'') => (b'\'', 2),
            q @ (b'\'' | b'"') => (q, 1),
            c => {
                out.push(c);
                i += 1;
                continue;
            }
        };
        let ansi = skip == 2;
        let mut j = i + skip;
        let mut word = Vec::new();
        let mut closed = false;
        while j < b.len() {
            match b[j] {
                c if c == open => {
                    closed = true;
                    break;
                }
                b'\\' if ansi => {
                    j = unescape_c(b, j, &mut word);
                    continue;
                }
                // in "..." a backslash only guards these
                b'\\' if open == b'"' && b.get(j + 1).is_some_and(|c| b"\"\\$`".contains(c)) => {
                    word.push(b[j + 1]);
                    j += 2;
                    continue;
                }
                c => word.push(c),
            }
            j += 1;
        }
        if closed {
            out.extend(word);
            i = j + 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One C escape of `$'...'` at `b[at]` (a backslash); the index after it.
fn unescape_c(b: &[u8], at: usize, out: &mut Vec<u8>) -> usize {
    let Some(&c) = b.get(at + 1) else {
        out.push(b'\\');
        return at + 1;
    };
    if (b'0'..=b'7').contains(&c) {
        let digits = b[at + 1..]
            .iter()
            .take(3)
            .take_while(|d| (b'0'..=b'7').contains(d))
            .count();
        let n = b[at + 1..at + 1 + digits]
            .iter()
            .fold(0u32, |n, d| (n << 3) | u32::from(d - b'0'));
        out.push(n as u8);
        return at + 1 + digits;
    }
    out.push(match c {
        b'n' => b'\n',
        b't' => b'\t',
        b'r' => b'\r',
        b'a' => 7,
        b'b' => 8,
        b'f' => 12,
        b'v' => 11,
        b'e' => 27,
        b'\\' | b'\'' | b'"' => c,
        _ => {
            out.extend([b'\\', c]);
            return at + 2;
        }
    });
    at + 2
}

/// Whether a stderr line is something `du` said (and not a banner or the
/// shell's noise on the way out).
fn is_du_line(line: &str) -> bool {
    line.starts_with("du:") || line.starts_with("du ")
}

/// The state of one run: what the output means for the rows.
pub struct Tally {
    dir: Vec<u8>,
    ids: HashMap<Vec<u8>, usize>,
    /// The names as text, for the error lines.
    texts: Vec<String>,
    done: Vec<bool>,
    errors: Vec<u32>,
    records: Records,
    /// Line mode: a record waits for the next one (a name with a newline in
    /// it comes as two lines; the second one tells the first was not whole).
    held: Option<(u64, Vec<u8>)>,
    seen_any: bool,
    root_errors: u32,
    kept: Vec<String>,
    /// What the listing says of the entries that are not folders (their
    /// length), for a `du` that does not list files.
    apparent: Vec<Option<u64>>,
    apparent_sent: bool,
    /// The size of the line for the folder itself.
    total: Option<u64>,
}

impl Tally {
    pub fn new(dir: &[u8], rows: &[Row]) -> Self {
        let bytes = |r: &Row| crate::platform::os_bytes(&r.name).into_owned();
        Self {
            dir: normalize_dir(dir),
            ids: rows
                .iter()
                .enumerate()
                .map(|(i, r)| (bytes(r), i))
                .collect(),
            texts: rows
                .iter()
                .map(|r| String::from_utf8_lossy(&bytes(r)).into_owned())
                .collect(),
            done: vec![false; rows.len()],
            errors: vec![0; rows.len()],
            records: Records::default(),
            held: None,
            seen_any: false,
            root_errors: 0,
            kept: Vec::new(),
            apparent: vec![None; rows.len()],
            apparent_sent: false,
            total: None,
        }
    }

    /// The length of the entry `id` (not a folder), for a `du` that lists
    /// folders only.
    pub fn set_apparent(&mut self, id: usize, size: u64) {
        if let Some(a) = self.apparent.get_mut(id) {
            *a = Some(size);
        }
    }

    /// Bytes of stdout have come.
    pub fn stdout(&mut self, bytes: &[u8]) -> Vec<Msg> {
        let mut msgs = Vec::new();
        for rec in self.records.push(bytes) {
            self.record(&rec, &mut msgs);
        }
        self.send_apparent(&mut msgs);
        msgs
    }

    /// A `du` that lists folders only: the other entries have their length.
    fn send_apparent(&mut self, msgs: &mut Vec<Msg>) {
        if !self.records.dirs_only() || self.apparent_sent {
            return;
        }
        self.apparent_sent = true;
        for (id, size) in self.apparent.iter().enumerate() {
            if let Some(size) = *size
                && !self.done[id]
            {
                self.done[id] = true;
                msgs.push(Msg::Size {
                    id,
                    size,
                    errors: self.errors[id],
                    done: true,
                });
            }
        }
    }

    fn record(&mut self, rec: &[u8], msgs: &mut Vec<Msg>) {
        let lines = self.records.mode() != Some(Mode::Nul);
        match parse_du_record(rec) {
            Some((kib, path)) if lines => {
                if let Some((k, p)) = self.held.replace((kib, path.to_vec())) {
                    self.take(k, &p, msgs);
                }
            }
            Some((kib, path)) => self.take(kib, path, msgs),
            // the rest of a name with a newline: what is held was cut
            None if lines => self.held = None,
            None => {}
        }
    }

    fn take(&mut self, kib: u64, path: &[u8], msgs: &mut Vec<Msg>) {
        match locate(&self.dir, path) {
            Located::Root => {
                self.seen_any = true;
                self.total = Some(kib.saturating_mul(1024));
            }
            Located::Child(name) => {
                if let Some(&id) = self.ids.get(name)
                    && !self.done[id]
                {
                    self.done[id] = true;
                    self.seen_any = true;
                    msgs.push(Msg::Size {
                        id,
                        size: kib.saturating_mul(1024),
                        errors: self.errors[id],
                        done: true,
                    });
                }
            }
            Located::Outside => {}
        }
    }

    /// A line of stderr has come.
    pub fn stderr_line(&mut self, line: &str) -> Vec<Msg> {
        if !is_du_line(line) {
            if !line.trim().is_empty() && !line.contains("Terminated") {
                if self.kept.len() >= KEEP_LINES {
                    self.kept.remove(0);
                }
                self.kept.push(line.to_string());
            }
            return Vec::new();
        }
        if self.kept.len() >= KEEP_LINES {
            self.kept.remove(0);
        }
        self.kept.push(line.to_string());
        // GNU `du` under `LC_ALL=C` quotes names as shell words (non-ASCII
        // as `$'\355\225\234'`): the unquoted line first, or a quoted `a한`
        // would pass for its sibling `a` (followed by a quote); the line as
        // it came when that finds nothing (BSD and BusyBox do not quote)
        let plain = shell_unquote(line);
        let found = (plain != line)
            .then(|| attribute_error(&plain, &self.dir, &self.texts))
            .flatten()
            .or_else(|| attribute_error(line, &self.dir, &self.texts));
        match found {
            Some(id) => {
                self.errors[id] += 1;
                // only the error count: sizes only grow, a done row stays
                vec![Msg::Size {
                    id,
                    size: 0,
                    errors: self.errors[id],
                    done: false,
                }]
            }
            None => {
                self.root_errors += 1;
                vec![Msg::Unreadable(self.root_errors)]
            }
        }
    }

    /// The child is over with `code`. `cancelled`: we stopped it.
    pub fn end(&mut self, code: Option<i32>, cancelled: bool) -> Vec<Msg> {
        let mut msgs = Vec::new();
        if cancelled {
            msgs.push(Msg::End {
                cancelled: true,
                error: None,
            });
            return msgs;
        }
        if code == Some(255) {
            // ssh's own failure: what came is not the whole, and the rows are
            // not finished by it. The session is not marked dead: the panel
            // finds out by itself
            msgs.push(Msg::End {
                cancelled: false,
                error: Some(disconnected_msg().into()),
            });
            return msgs;
        }
        // `du` ends every record: one without its end was cut (the output
        // stopped in it). It may name another child by its first letters, so
        // it is not taken; it is told as something that could not be read
        // (a `du` that was killed or failed ends as an error already)
        if self.records.finish().is_some() && matches!(code, Some(0 | 1)) {
            self.root_errors += 1;
            msgs.push(Msg::Unreadable(self.root_errors));
        }
        self.send_apparent(&mut msgs);
        if let Some((k, p)) = self.held.take() {
            self.take(k, &p, &mut msgs);
        }
        // `du` exits 1 for what it could not read and still prints the rest;
        // any other code (killed, a signal) is no end to rely on
        if code == Some(0) || (code == Some(1) && self.seen_any) {
            // a child that never came (a name `du` printed in two lines, or
            // one that went away): done, and marked
            for id in 0..self.done.len() {
                if !self.done[id] {
                    msgs.push(Msg::Size {
                        id,
                        size: 0,
                        errors: self.errors[id].max(1),
                        done: true,
                    });
                }
            }
            msgs.push(Msg::End {
                cancelled: false,
                error: None,
            });
        } else {
            let text = self.kept.last().cloned().unwrap_or_else(|| match code {
                Some(c) => crate::tr!("du가 끝남 (종료 코드 {c})", "du ended (exit code {c})"),
                None => crate::i18n::t("du가 끝남", "du ended").into(),
            });
            msgs.push(Msg::End {
                cancelled: false,
                error: Some(text),
            });
        }
        msgs
    }
}

/// A listed entry as a row: its size is not known yet.
fn row_of(e: &RemoteEntry) -> Row {
    Row {
        name: e.name.clone(),
        kind: match e.kind {
            RemoteKind::Dir => Kind::Dir,
            RemoteKind::File => Kind::File,
            RemoteKind::Symlink => Kind::Link,
            RemoteKind::Special => Kind::Other,
        },
        size: 0,
        errors: 0,
        done: false,
        other_dev: false,
        dup: false,
        skip: None,
        cloud: 0,
        away: 0,
    }
}

/// What a run says about the folder as a whole (the properties box).
#[derive(Debug, Default)]
pub struct Whole {
    /// `du` lists folders only and is asked for apparent sizes (BSD).
    lengths: AtomicBool,
    /// The size of `du`'s line for the folder itself, plus one (0: none).
    total: AtomicU64,
}

impl Whole {
    pub fn lengths(&self) -> bool {
        self.lengths.load(Ordering::Relaxed)
    }

    pub fn total(&self) -> Option<u64> {
        self.total.load(Ordering::Relaxed).checked_sub(1)
    }

    fn note(&self, tally: &Tally) {
        self.lengths
            .store(tally.records.dirs_only(), Ordering::Relaxed);
        if let Some(n) = tally.total {
            self.total.store(n.saturating_add(1), Ordering::Relaxed);
        }
    }
}

/// Count the children of `root` on the server of `session`, on a worker
/// thread. Dropping the scan kills the `ssh` child (and with it, through the
/// stdin of the script, `du` on the server).
pub fn spawn(session: Arc<RemoteSession>, root: PathBuf) -> Scan {
    spawn_whole(session, root).0
}

/// [`spawn`] that also tells about the folder as a whole.
pub fn spawn_whole(session: Arc<RemoteSession>, root: PathBuf) -> (Scan, Arc<Whole>) {
    let (tx, rx) = crate::du::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let kill = Arc::new(Kill::default());
    let (flag, k) = (Arc::clone(&cancel), Arc::clone(&kill));
    let failed = tx.clone();
    let whole = Arc::new(Whole::default());
    let told = Arc::clone(&whole);
    let started = std::thread::Builder::new()
        .name("hdir-du-ssh".into())
        .spawn(move || run(&session, &root, &tx, &flag, &k, &told));
    if let Err(e) = started {
        let _ = failed.send(Msg::End {
            cancelled: false,
            error: Some(e.to_string()),
        });
    }
    let flag = Arc::clone(&cancel);
    let scan = Scan::with_stop(rx, cancel, move || {
        flag.store(true, Ordering::Relaxed);
        kill.close();
    });
    (scan, whole)
}

fn end_with(tx: &coalesce::Sender<Msg>, error: String) {
    let _ = tx.send(Msg::End {
        cancelled: false,
        error: Some(error),
    });
}

fn end_cancelled(tx: &coalesce::Sender<Msg>) {
    let _ = tx.send(Msg::End {
        cancelled: true,
        error: None,
    });
}

/// The folder's entries, from the server (the panel's own listing command).
fn list_rows(
    session: &RemoteSession,
    dir: &[u8],
    cancel: &AtomicBool,
) -> Result<Vec<RemoteEntry>, String> {
    let out = session
        .exec_cancellable_quiet(&list_cmd(&session.os, dir, true), cancel)
        .map_err(|e| e.message())?;
    if out.code != Some(0) && out.stdout.is_empty() {
        return Err(first_line(
            &out.stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
        ));
    }
    let (mut entries, _bad) = parse_listing(&session.os, &out.stdout);
    if cfg!(windows) {
        entries.retain(|e| crate::platform::usable_remote_name(&e.name));
    }
    Ok(entries)
}

fn run(
    session: &RemoteSession,
    root: &Path,
    tx: &coalesce::Sender<Msg>,
    cancel: &AtomicBool,
    kill: &Arc<Kill>,
    whole: &Whole,
) {
    let dir = normalize_dir(&crate::platform::remote_bytes(root.as_os_str()));
    let entries = match list_rows(session, &dir, cancel) {
        Ok(entries) => entries,
        Err(_) if cancel.load(Ordering::Relaxed) => return end_cancelled(tx),
        Err(e) => return end_with(tx, e),
    };
    if cancel.load(Ordering::Relaxed) {
        return end_cancelled(tx);
    }
    let rows: Vec<Row> = entries.iter().map(row_of).collect();
    let mut first = Tally::new(&dir, &rows);
    for (id, e) in entries.iter().enumerate() {
        if e.kind != RemoteKind::Dir {
            first.set_apparent(id, e.size);
        }
    }
    let tally = Arc::new(Mutex::new(first));
    if tx.send(Msg::Listed(rows)).is_err() {
        return;
    }
    let stream = match session.follow_stream(&du_cmd(&dir)) {
        Ok(s) => s,
        Err(SessionError::Disconnected) => return end_with(tx, disconnected_msg().into()),
        Err(e) => return end_with(tx, e.message()),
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
        return end_cancelled(tx);
    }
    let errs = {
        let (tally, tx) = (Arc::clone(&tally), tx.clone());
        std::thread::Builder::new()
            .name("hdir-du-err".into())
            .spawn(move || read_stderr(stderr, &tally, &tx))
    };
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let msgs = {
            let mut t = lock(&tally);
            let msgs = t.stdout(&buf[..n]);
            // before the messages, so who reads them finds it
            whole.note(&t);
            msgs
        };
        if !send_all(tx, msgs) {
            break;
        }
    }
    // the reader stopped: the child is over, or is to be stopped
    if kill.is_closed() {
        handle.kill();
    }
    let code = handle.wait();
    if let Ok(errs) = errs {
        let _ = errs.join();
    }
    let msgs = {
        let mut t = lock(&tally);
        let msgs = t.end(code, kill.is_closed());
        whole.note(&t);
        msgs
    };
    send_all(tx, msgs);
}

fn lock(t: &Mutex<Tally>) -> std::sync::MutexGuard<'_, Tally> {
    t.lock().unwrap_or_else(|e| e.into_inner())
}

fn send_all(tx: &coalesce::Sender<Msg>, msgs: Vec<Msg>) -> bool {
    msgs.into_iter().all(|m| tx.send(m).is_ok())
}

fn read_stderr(mut stderr: Box<dyn Read + Send>, tally: &Mutex<Tally>, tx: &coalesce::Sender<Msg>) {
    let mut lines = Lines::default();
    let mut buf = [0u8; 1024];
    loop {
        let n = match stderr.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for line in lines.push(&buf[..n]) {
            let msgs = lock(tally).stderr_line(&line);
            if !send_all(tx, msgs) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ODD: [&str; 7] = [
        "/srv/my dir",
        "/srv/it's",
        "/srv/한글 폴더",
        "/srv/-dash",
        "-rf",
        "/srv/new\nline",
        "/srv/a\"b$c`d\\e",
    ];

    fn unquote(q: &[u8]) -> Vec<u8> {
        // a POSIX single-quoted word back to its bytes (the form sh_quote makes)
        let mut out = Vec::new();
        let mut i = 0;
        let mut inside = false;
        while i < q.len() {
            match (inside, q[i]) {
                (false, b'\'') => inside = true,
                (true, b'\'') => inside = false,
                (false, b'\\') => {
                    i += 1;
                    out.push(q[i]);
                }
                (_, c) => out.push(c),
            }
            i += 1;
        }
        out
    }

    fn script_of(dir: &[u8]) -> Vec<u8> {
        let cmd = du_cmd(dir);
        assert!(
            cmd.starts_with(b"sh -c '"),
            "{}",
            String::from_utf8_lossy(&cmd)
        );
        assert!(cmd.ends_with(b"'"));
        unquote(&cmd[b"sh -c ".len()..])
    }

    fn row(name: &str, kind: Kind) -> Row {
        Row {
            name: name.into(),
            kind,
            size: 0,
            errors: 0,
            done: false,
            other_dev: false,
            dup: false,
            skip: None,
            cloud: 0,
            away: 0,
        }
    }

    #[test]
    fn normalize_dir_drops_trailing_slashes_but_keeps_the_root() {
        assert_eq!(normalize_dir(b"/srv/x/"), b"/srv/x");
        assert_eq!(normalize_dir(b"/srv/x//"), b"/srv/x");
        assert_eq!(normalize_dir(b"/srv/x"), b"/srv/x");
        assert_eq!(normalize_dir(b"/"), b"/");
        assert_eq!(normalize_dir(b"//"), b"/");
        assert_eq!(normalize_dir(b""), b".");
    }

    #[test]
    fn du_cmd_quotes_the_folder_for_the_script_and_the_script_for_sh() {
        for dir in ODD {
            let script = script_of(dir.as_bytes());
            let q = sh_quote(dir.as_bytes());
            let after_dashes: Vec<u8> = [b"-- ".as_slice(), &q].concat();
            // the three branches (GNU, BusyBox, BSD) count the same quoted folder, after `--`
            let n = script
                .windows(after_dashes.len())
                .filter(|w| *w == after_dashes.as_slice())
                .count();
            assert_eq!(n, 3, "{dir:?}: {}", String::from_utf8_lossy(&script));
        }
    }

    #[test]
    fn du_cmd_has_a_gnu_a_busybox_a_bsd_branch_and_the_wrapper_that_leaves_nothing_behind() {
        let script = String::from_utf8(script_of(b"/srv/x")).unwrap();
        for part in [
            // the probe runs on a file: it must not walk a big tree
            "du -k -0 -d 0 /dev/null >/dev/null 2>&1",
            "echo hdir-du:0; LC_ALL=C du -x -k -a -0 -d 1 -- '/srv/x'/ &",
            "du -k -a -d 0 /dev/null >/dev/null 2>&1",
            "echo hdir-du:1; LC_ALL=C du -x -k -a -d 1 -- '/srv/x'/ &",
            // BSD and macOS: `-a` and `-d` do not go together; a UTF-8 locale
            // the server has, apparent sizes when `du` can (one unit in a pane)
            "echo hdir-du:2; l=C; if L=$(locale -a 2>/dev/null); then",
            "for c in en_US.UTF-8 en_US.utf8 C.UTF-8 C.utf8; do",
            "else l=en_US.UTF-8; fi;",
            "du -A -k -d 0 /dev/null >/dev/null 2>&1",
            "LC_ALL=$l du -x -k $a -d 1 -- '/srv/x'/ &",
            "p=$!",
            "{ while read -r x <&3; do :; done; kill $p; } >/dev/null 2>&1 & c=$!; wait $p; r=$?; kill $c 2>/dev/null; exit $r",
        ] {
            assert!(script.contains(part), "{part}: {script}");
        }
        assert!(
            script.find("exec 3<&0").unwrap() < script.find("du -x").unwrap(),
            "stdin is kept before du starts: {script}"
        );
        // never crosses to another filesystem, never follows a link
        assert!(
            !script.contains(" -L") && !script.contains(" -H"),
            "{script}"
        );
    }

    #[test]
    fn du_cmd_counts_a_folder_with_slashes_at_its_end_as_the_folder() {
        assert_eq!(du_cmd(b"/srv/x/"), du_cmd(b"/srv/x"));
    }

    #[test]
    fn a_record_is_a_size_a_tab_and_a_path_that_may_hold_tabs_and_spaces() {
        assert_eq!(parse_du_record(b"12\t/a/b"), Some((12, b"/a/b".as_slice())));
        assert_eq!(
            parse_du_record("0\t/a/한글 it's\tx y".as_bytes()),
            Some((0, "/a/한글 it's\tx y".as_bytes()))
        );
        assert_eq!(
            parse_du_record(b"7\t/a/-dash"),
            Some((7, b"/a/-dash".as_slice()))
        );
        for bad in [
            b"".as_slice(),
            b"12",
            b"12 /a",
            b"\t/a",
            b"x\t/a",
            b"-1\t/a",
            b"12\t",
            b"du: cannot read directory",
            b"99999999999999999999999\t/a",
        ] {
            assert_eq!(
                parse_du_record(bad),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn records_in_nul_mode_keep_newlines_in_names() {
        let mut r = Records::default();
        let got = r.push(b"hdir-du:0\n5\t/d/a\nb\x0012\t/d\x00");
        assert_eq!(r.mode(), Some(Mode::Nul));
        assert_eq!(got, [b"5\t/d/a\nb".to_vec(), b"12\t/d".to_vec()]);
    }

    #[test]
    fn records_in_line_mode_split_at_newlines_and_a_split_read_is_joined() {
        let mut r = Records::default();
        assert!(r.push(b"hdir-du").is_empty());
        assert!(r.push(b":1\n5\t/d/").is_empty());
        assert_eq!(r.mode(), Some(Mode::Lines));
        assert_eq!(
            r.push(b"a\n\n12\t/d\n7\t/d/b"),
            [b"5\t/d/a".to_vec(), b"12\t/d".to_vec()]
        );
        assert_eq!(r.finish(), Some(b"7\t/d/b".to_vec()));
        assert_eq!(r.finish(), None);
    }

    #[test]
    fn the_third_header_is_line_mode_with_folders_only() {
        let mut r = Records::default();
        assert_eq!(r.push(b"hdir-du:2\n5\t/d/a\n"), [b"5\t/d/a".to_vec()]);
        assert_eq!(r.mode(), Some(Mode::Lines));
        assert!(r.dirs_only());
        let mut r = Records::default();
        r.push(b"hdir-du:1\n");
        assert!(!r.dirs_only());
    }

    #[test]
    fn output_without_a_header_is_line_mode_and_its_first_line_is_data() {
        let mut r = Records::default();
        assert_eq!(r.push(b"5\t/d/a\n"), [b"5\t/d/a".to_vec()]);
        assert_eq!(r.mode(), Some(Mode::Lines));
    }

    #[test]
    fn a_record_without_an_end_is_dropped_not_kept_for_ever() {
        let mut r = Records::default();
        r.push(b"hdir-du:1\n");
        let long = vec![b'x'; 3 * RECORD_MAX];
        assert!(r.push(&long).is_empty());
        assert_eq!(
            r.push(b"\n5\t/d/a\n"),
            [b"5\t/d/a".to_vec()],
            "the next one is fine"
        );
        assert!(r.buf.len() <= RECORD_MAX);
    }

    #[test]
    fn locate_maps_a_printed_path_to_a_direct_child_or_the_folder() {
        use Located::*;
        assert_eq!(locate(b"/srv/x", b"/srv/x"), Root);
        assert_eq!(locate(b"/srv/x", b"/srv/x/a b"), Child(b"a b"));
        assert_eq!(
            locate(b"/srv/x", "/srv/x/한글\tx".as_bytes()),
            Child("한글\tx".as_bytes())
        );
        // BSD du may print a doubled slash
        assert_eq!(locate(b"/srv/x", b"/srv/x//a"), Child(b"a"));
        assert_eq!(locate(b"/srv/x", b"/srv/x/a/b"), Outside);
        assert_eq!(
            locate(b"/srv/x", b"/srv/xy/a"),
            Outside,
            "a longer name is not a child"
        );
        assert_eq!(locate(b"/srv/x", b"/other/a"), Outside);
        assert_eq!(locate(b"/", b"/"), Root);
        assert_eq!(locate(b"/", b"/bin"), Child(b"bin"));
        assert_eq!(locate(b"/", b"/bin/ls"), Outside);
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn an_error_line_is_given_to_the_child_it_names() {
        let n = names(&["a", "a b", "sub", "한글"]);
        for (line, want) in [
            (
                "du: cannot read directory '/d/sub': Permission denied",
                Some(2),
            ),
            (
                "du: cannot read directory '/d/sub/in/ner': Permission denied",
                Some(2),
            ),
            (
                "du: cannot access '/d/a b': No such file or directory",
                Some(1),
            ),
            (
                "du: cannot access '/d/a': No such file or directory",
                Some(0),
            ),
            // BSD
            ("du: /d/한글/x: Permission denied", Some(3)),
            ("du: /d/sub: Permission denied", Some(2)),
            // the folder itself, or a name that is not a child
            ("du: cannot read directory '/d': Permission denied", None),
            (
                "du: cannot access '/d/zzz': No such file or directory",
                None,
            ),
            ("du: something without a path", None),
        ] {
            assert_eq!(attribute_error(line, b"/d", &n), want, "{line}");
        }
        // a longer name wins over its prefix
        assert_eq!(
            attribute_error("du: /d/a b/x: Permission denied", b"/d", &n),
            Some(1)
        );
        // the root folder
        assert_eq!(
            attribute_error("du: /bin/x: Permission denied", b"/", &names(&["bin"])),
            Some(0)
        );
    }

    fn tally(dir: &str, rows: &[Row]) -> Tally {
        Tally::new(dir.as_bytes(), rows)
    }

    fn size(id: usize, kib: u64, errors: u32, done: bool) -> Msg {
        Msg::Size {
            id,
            size: kib * 1024,
            errors,
            done,
        }
    }

    #[test]
    fn each_child_line_gives_that_rows_final_size_in_bytes() {
        let rows = [
            row("a", Kind::Dir),
            row("b c", Kind::File),
            row("한글", Kind::Dir),
        ];
        let mut t = tally("/d", &rows);
        let m = t.stdout(b"hdir-du:0\n8\t/d/b c\x0012\t/d/a\x00");
        assert_eq!(m, [size(1, 8, 0, true), size(0, 12, 0, true)]);
        let m = t.stdout("4\t/d/한글\x0024\t/d\x00".as_bytes());
        assert_eq!(m, [size(2, 4, 0, true)], "the folder's own line is no row");
        // a child that is not a row (made while it counted) and a repeat
        assert!(t.stdout(b"4\t/d/new\x008\t/d/b c\x00").is_empty());
    }

    #[test]
    fn line_mode_holds_the_last_record_and_drops_it_when_a_line_without_size_follows() {
        // a name with a newline: "x\ny" prints as `4\t/d/x` and `y`
        let rows = [
            row("x", Kind::File),
            row("z", Kind::File),
            row("x\ny", Kind::File),
        ];
        let mut t = tally("/d", &rows);
        assert!(
            t.stdout(b"hdir-du:1\n2\t/d/z\n").is_empty(),
            "held until the next"
        );
        let m = t.stdout(b"4\t/d/x\ny\n6\t/d/w\n");
        assert_eq!(m, [size(1, 2, 0, true)], "the cut name is not row x");
        // the end gives what is held
        let m = t.end(Some(0), false);
        assert!(m.contains(&Msg::End {
            cancelled: false,
            error: None
        }));
        // what never came is done, marked as an error
        for id in [0, 2] {
            assert!(
                m.contains(&Msg::Size {
                    id,
                    size: 0,
                    errors: 1,
                    done: true
                }),
                "row {id}: {m:?}"
            );
        }
    }

    #[test]
    fn a_du_that_lists_folders_only_gets_the_other_entries_from_the_listing() {
        let rows = [
            row("dir", Kind::Dir),
            row("f 1", Kind::File),
            row("ln", Kind::Link),
        ];
        let mut t = tally("/d", &rows);
        t.set_apparent(1, 700);
        t.set_apparent(2, 9);
        // before the header nothing is known
        assert!(t.stdout(b"hdir-du").is_empty());
        let m = t.stdout(b":2\n8\t/d/dir\n3\t/d\n");
        for want in [
            size(0, 8, 0, true),
            Msg::Size {
                id: 1,
                size: 700,
                errors: 0,
                done: true,
            },
            Msg::Size {
                id: 2,
                size: 9,
                errors: 0,
                done: true,
            },
        ] {
            assert!(m.contains(&want), "{want:?} in {m:?}");
        }
        assert_eq!(m.len(), 3);
        // said once
        assert!(t.stdout(b"1\t/d/dir\n").is_empty());
    }

    #[test]
    fn line_mode_gives_the_last_child_when_the_folders_line_ends_the_run() {
        let rows = [row("a", Kind::File)];
        let mut t = tally("/d", &rows);
        assert!(t.stdout(b"hdir-du:1\n").is_empty());
        assert!(t.stdout(b"3\t/d/a\n").is_empty());
        let m = t.stdout(b"3\t/d\n");
        assert_eq!(m, [size(0, 3, 0, true)]);
    }

    #[test]
    fn stderr_lines_count_for_the_child_they_name_even_after_its_size() {
        let rows = [row("sub", Kind::Dir), row("ok", Kind::Dir)];
        let mut t = tally("/d", &rows);
        let m = t.stderr_line("du: cannot read directory '/d/sub/x': Permission denied");
        assert_eq!(
            m,
            [size(0, 0, 1, false)].map(|m| match m {
                Msg::Size {
                    id, errors, done, ..
                } => Msg::Size {
                    id,
                    size: 0,
                    errors,
                    done
                },
                o => o,
            })
        );
        t.stdout(b"hdir-du:0\n4\t/d/sub\x00");
        let m = t.stderr_line("du: cannot read directory '/d/sub/y': Permission denied");
        assert_eq!(
            m,
            [Msg::Size {
                id: 0,
                size: 0,
                errors: 2,
                done: false
            }]
        );
        // the folder itself, and what is not about a path
        assert_eq!(
            t.stderr_line("du: cannot read directory '/d': Permission denied"),
            [Msg::Unreadable(1)]
        );
        assert_eq!(
            t.stderr_line("du: cannot access '/d/gone': No such file or directory"),
            [Msg::Unreadable(2)]
        );
        // a banner, shell noise, an empty line: not an error of du
        for noise in [
            "",
            "Warning: Permanently added 'h'",
            "Terminated",
            "sh: line 1: 12 Terminated du",
        ] {
            assert!(t.stderr_line(noise).is_empty(), "{noise}");
        }
    }

    #[test]
    fn a_quoted_name_is_not_taken_for_a_shorter_sibling() {
        // raw, `/d/a'$'\355...` starts like the row `a` followed by a quote
        let d = "/tmp/tmp.lxDpT5AIVP";
        let rows = [row("a", Kind::Dir), row("a한", Kind::Dir)];
        let mut t = tally(d, &rows);
        let line =
            format!("du: cannot read directory '{d}/a'$'\\355\\225\\234''/x': Permission denied");
        assert_eq!(
            t.stderr_line(&line),
            [Msg::Size {
                id: 1,
                size: 0,
                errors: 1,
                done: false
            }]
        );
    }

    #[test]
    fn gnu_error_lines_in_shell_quoting_still_reach_their_rows() {
        // as GNU coreutils 9.4 prints them under LC_ALL=C (names `한/x`,
        // `a\b`, `it's`): adjacent shell words
        let d = "/tmp/tmp.lxDpT5AIVP";
        let rows = [
            row("한", Kind::Dir),
            row("a\\b", Kind::Dir),
            row("it's", Kind::Dir),
            row("t\tab", Kind::Dir),
        ];
        let mut t = tally(d, &rows);
        for (line, id) in [
            (
                format!(
                    "du: cannot read directory '{d}/'$'\\355\\225\\234''/x': Permission denied"
                ),
                0,
            ),
            (
                format!("du: cannot read directory '{d}/a\\b': Permission denied"),
                1,
            ),
            (
                format!("du: cannot read directory \"{d}/it's\": Permission denied"),
                2,
            ),
            (
                format!("du: cannot access '{d}/'$'t\\tab': Permission denied"),
                3,
            ),
        ] {
            assert_eq!(
                t.stderr_line(&line),
                [Msg::Size {
                    id,
                    size: 0,
                    errors: 1,
                    done: false
                }],
                "{line}"
            );
        }
        // the quoting undone, and nothing else changed
        assert_eq!(
            shell_unquote("du: x '/d/'$'\\355\\225\\234''/x': y"),
            "du: x /d/한/x: y"
        );
        assert_eq!(shell_unquote("'/d/a\\b'"), "/d/a\\b");
        assert_eq!(shell_unquote("\"/d/it's\""), "/d/it's");
        assert_eq!(shell_unquote("$'a\\\\b\\'c\\n'"), "a\\b'c\n");
        assert_eq!(shell_unquote("cost $5 and 'open"), "cost $5 and 'open");
        // BSD and BusyBox print the name as it is, even a backslash in it
        let mut t = tally("/d", &[row("a\\b", Kind::Dir)]);
        assert_eq!(
            t.stderr_line("du: /d/a\\b: Permission denied"),
            [Msg::Size {
                id: 0,
                size: 0,
                errors: 1,
                done: false
            }]
        );
        // a quoted name that is no row is the folder's problem
        let mut t = tally("/d", &rows);
        assert_eq!(
            t.stderr_line("du: cannot access '/d/'$'\\355': Permission denied"),
            [Msg::Unreadable(1)]
        );
    }

    #[test]
    fn a_cut_record_is_not_counted_again_when_the_exit_code_is_already_an_error() {
        let rows = [row("a", Kind::File)];
        for code in [Some(2), Some(137), Some(143), None] {
            let mut t = tally("/d", &rows);
            t.stdout(b"hdir-du:0\n1\t/d/a\x004\t/d/a");
            let m = t.end(code, false);
            assert!(
                m.iter().all(|m| !matches!(m, Msg::Unreadable(_))),
                "{code:?}: {m:?}"
            );
            assert!(
                matches!(m.last(), Some(Msg::End { error: Some(_), .. })),
                "{code:?}: {m:?}"
            );
        }
    }

    #[test]
    fn a_record_cut_short_at_the_end_is_reported_not_taken() {
        for (header, cut) in [
            (&b"hdir-du:0\n"[..], &b"1\t/d/a\x004\t/d/a"[..]),
            (&b"hdir-du:1\n"[..], &b"1\t/d/a\n4\t/d/a"[..]),
        ] {
            let rows = [row("a", Kind::File), row("ab", Kind::File)];
            let mut t = tally("/d", &rows);
            t.stdout(header);
            t.stdout(cut);
            let m = t.end(Some(1), false);
            assert!(m.contains(&Msg::Unreadable(1)), "{m:?}");
            // `ab` was cut to `a`: it is not taken for it
            assert!(
                !m.iter()
                    .any(|m| matches!(m, Msg::Size { id: 0, size, .. } if *size == 4 * 1024)),
                "{m:?}"
            );
            assert!(
                m.iter().any(|m| matches!(
                    m,
                    Msg::End {
                        error: None,
                        cancelled: false
                    }
                )),
                "{m:?}"
            );
        }
    }

    #[test]
    fn the_end_depends_on_the_exit_code_and_on_whether_anything_came() {
        let rows = [row("a", Kind::File)];
        let end = |m: &[Msg]| m.last().cloned().unwrap();
        // 0: done
        let mut t = tally("/d", &rows);
        t.stdout(b"hdir-du:0\n1\t/d/a\x001\t/d\x00");
        assert_eq!(
            end(&t.end(Some(0), false)),
            Msg::End {
                cancelled: false,
                error: None
            }
        );
        // 1 with output: du says it skipped something; that is a normal end
        let mut t = tally("/d", &rows);
        t.stdout(b"hdir-du:0\n1\t/d/a\x001\t/d\x00");
        t.stderr_line("du: cannot read directory '/d/x': Permission denied");
        assert_eq!(
            end(&t.end(Some(1), false)),
            Msg::End {
                cancelled: false,
                error: None
            }
        );
        // 1 and nothing: the folder is the problem, and says why
        let mut t = tally("/d", &rows);
        t.stderr_line("du: cannot access '/d': No such file or directory");
        assert_eq!(
            end(&t.end(Some(1), false)),
            Msg::End {
                cancelled: false,
                error: Some("du: cannot access '/d': No such file or directory".into())
            }
        );
        // no text at all: the code
        let mut t = tally("/d", &rows);
        let Msg::End { error: Some(e), .. } = end(&t.end(Some(2), false)) else {
            panic!("an error")
        };
        assert!(e.contains('2'), "{e}");
        // any other code (du killed, a signal, no code) is no normal end:
        // an error, and the rows that did not come are not made up
        for code in [Some(2), Some(137), Some(143), None] {
            let rows2 = [row("a", Kind::File), row("b", Kind::File)];
            let mut t2 = tally("/d", &rows2);
            t2.stdout(b"hdir-du:0\n1\t/d/a\x00");
            let m = t2.end(code, false);
            assert!(
                matches!(
                    end(&m),
                    Msg::End {
                        error: Some(_),
                        cancelled: false
                    }
                ),
                "{code:?}: {m:?}"
            );
            assert!(
                m.iter().all(|m| !matches!(m, Msg::Size { .. })),
                "{code:?}: unseen rows are not marked done: {m:?}"
            );
        }
        // ssh's own failure: the connection, even with output
        let mut t = tally("/d", &rows);
        t.stdout(b"hdir-du:0\n1\t/d/a\x00");
        let m = t.end(Some(255), false);
        assert_eq!(
            end(&m),
            Msg::End {
                cancelled: false,
                error: Some(disconnected_msg().into())
            }
        );
        assert!(
            m.iter().all(|m| !matches!(m, Msg::Size { .. })),
            "rows are not finished by a lost connection: {m:?}"
        );
        // stopped by us
        let mut t = tally("/d", &rows);
        assert_eq!(
            end(&t.end(None, true)),
            Msg::End {
                cancelled: true,
                error: None
            }
        );
    }

    #[cfg(unix)]
    mod real_du {
        use super::*;
        use std::process::{Command, Stdio};

        /// Runs the generated command with a local `sh`, as the server would.
        fn run(dir: &Path, rows: &[Row]) -> (Vec<Msg>, Option<i32>) {
            let cmd = du_cmd(dir.as_os_str().as_encoded_bytes());
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(cmd).unwrap())
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // the script stops `du` when its stdin closes (the connection
            // went away), and wait_with_output closes it first: hold it open
            let stdin = child.stdin.take();
            let out = child.wait_with_output().unwrap();
            drop(stdin);
            let mut t = Tally::new(dir.as_os_str().as_encoded_bytes(), rows);
            for (i, r) in rows.iter().enumerate() {
                let md = std::fs::symlink_metadata(dir.join(&r.name)).unwrap();
                if r.kind != Kind::Dir {
                    t.set_apparent(i, md.len());
                }
            }
            let mut msgs = t.stdout(&out.stdout);
            for l in String::from_utf8_lossy(&out.stderr).lines() {
                msgs.extend(t.stderr_line(l));
            }
            (msgs, out.status.code())
        }

        #[test]
        fn the_script_counts_the_children_of_a_folder_with_odd_names() {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("it's 한글 -dir");
            std::fs::create_dir(&d).unwrap();
            std::fs::create_dir(d.join("sub dir")).unwrap();
            std::fs::write(d.join("sub dir/big"), vec![1u8; 300 * 1024]).unwrap();
            std::fs::write(d.join("-lead dash"), vec![1u8; 20 * 1024]).unwrap();
            std::fs::write(d.join("tab\there"), b"x").unwrap();
            std::fs::write(d.join("small"), b"x").unwrap();
            let rows = [
                row("sub dir", Kind::Dir),
                row("-lead dash", Kind::File),
                row("tab\there", Kind::File),
                row("small", Kind::File),
            ];
            let (msgs, code) = run(&d, &rows);
            assert_eq!(code, Some(0), "{msgs:?}");
            let got = |id: usize| {
                msgs.iter().find_map(|m| match m {
                    Msg::Size {
                        id: i,
                        size,
                        done: true,
                        ..
                    } if *i == id => Some(*size),
                    _ => None,
                })
            };
            assert!(got(0).unwrap() >= 300 * 1024, "{msgs:?}");
            assert!(got(1).unwrap() >= 20 * 1024, "{msgs:?}");
            assert!(got(2).is_some() && got(3).is_some(), "{msgs:?}");
        }

        #[test]
        fn a_symlinked_folder_is_counted_through_the_link() {
            let t = tempfile::tempdir().unwrap();
            let real = t.path().join("real dir");
            std::fs::create_dir(&real).unwrap();
            std::fs::write(real.join("a file"), vec![1u8; 100 * 1024]).unwrap();
            std::fs::create_dir(real.join("sub")).unwrap();
            std::fs::write(real.join("sub/x"), vec![1u8; 50 * 1024]).unwrap();
            let link = t.path().join("it's a link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let rows = [row("a file", Kind::File), row("sub", Kind::Dir)];
            let (msgs, code) = run(&link, &rows);
            assert_eq!(code, Some(0), "{msgs:?}");
            let got = |id: usize| {
                msgs.iter().find_map(|m| match m {
                    Msg::Size {
                        id: i,
                        size,
                        errors: 0,
                        done: true,
                    } if *i == id => Some(*size),
                    _ => None,
                })
            };
            assert!(got(0).unwrap() >= 100 * 1024, "{msgs:?}");
            assert!(got(1).unwrap() >= 50 * 1024, "{msgs:?}");
            // a link to the root of a listing, written with slashes at its end
            let (msgs, _) = run(Path::new(&format!("{}//", link.display())), &rows);
            assert!(got_any(&msgs, 1), "{msgs:?}");
        }

        /// Runs the script with a `du` and a `locale` that are shims; what
        /// the `du` prints (its locale and arguments) is returned.
        fn run_shimmed(locales: &str, du_accepts_a: bool) -> String {
            let t = tempfile::tempdir().unwrap();
            crate::testutil::write_script(
                &t.path().join("du"),
                "#!/bin/sh\ncase \"$*\" in\n*-A*/dev/null) [ -n \"$HAS_A\" ] && exit 0; exit 1;;\n\
*/dev/null) exit 1;; esac\necho \"LC=$LC_ALL ARGS=$*\"\n",
            );
            // "MISSING": a server with no `locale` (sh says 127)
            let locale = if locales == "MISSING" {
                "#!/bin/sh\nexit 127\n".to_string()
            } else {
                format!("#!/bin/sh\nprintf '%s\\n' {locales}\n")
            };
            crate::testutil::write_script(&t.path().join("locale"), &locale);
            let work = tempfile::tempdir().unwrap();
            let cmd = du_cmd(work.path().as_os_str().as_encoded_bytes());
            let path = format!(
                "{}:{}",
                t.path().display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg(String::from_utf8(cmd).unwrap())
                .env("PATH", path)
                .env_remove("HAS_A")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if du_accepts_a {
                c.env("HAS_A", "1");
            }
            let mut child = c.spawn().unwrap();
            let stdin = child.stdin.take();
            let out = child.wait_with_output().unwrap();
            drop(stdin);
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        #[test]
        fn the_bsd_branch_uses_a_utf8_locale_the_server_has_else_c() {
            for (locales, want) in [
                ("en_US.UTF-8 C", "LC=en_US.UTF-8 "),
                ("POSIX C.UTF-8", "LC=C.UTF-8 "),
                ("en_US.utf8 C.UTF-8", "LC=en_US.utf8 "),
                ("POSIX", "LC=C "),
                ("''", "LC=C "),
                // no `locale` at all: what it did before
                ("MISSING", "LC=en_US.UTF-8 "),
            ] {
                let out = run_shimmed(locales, false);
                assert!(out.starts_with("hdir-du:2\n"), "{out}");
                assert!(out.contains(want), "{locales}: {out}");
            }
        }

        #[test]
        fn the_bsd_branch_asks_for_apparent_sizes_when_du_can_so_files_and_folders_agree() {
            let out = run_shimmed("C", true);
            assert!(out.contains("ARGS=-x -k -A -d 1 -- "), "{out}");
            let out = run_shimmed("C", false);
            assert!(out.contains("ARGS=-x -k -d 1 -- "), "{out}");
        }

        fn got_any(msgs: &[Msg], id: usize) -> bool {
            msgs.iter().any(
                |m| matches!(m, Msg::Size { id: i, size, done: true, .. } if *i == id && *size > 0),
            )
        }

        /// How many `sleep <secs>` processes run here.
        /// `None` when there is no `ps` to ask.
        fn sleepers(secs: u32) -> Option<usize> {
            let out = Command::new("ps")
                .args(["-ax", "-o", "args="])
                .output()
                .ok()?;
            Some(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    // Rocky's single-binary coreutils shows
                    // "/usr/bin/coreutils --coreutils-prog-shebang=sleep /usr/bin/sleep N"
                    .filter(|l| {
                        let mut w = l.split_whitespace().rev();
                        w.next() == Some(&*secs.to_string())
                            && w.next()
                                .is_some_and(|c| c == "sleep" || c.ends_with("/sleep"))
                    })
                    .count(),
            )
        }

        #[test]
        fn closing_stdin_stops_a_du_that_is_still_counting() {
            if sleepers(1).is_none() {
                eprintln!("skipped: no `ps` here to see the du left behind");
                return;
            }
            let t = tempfile::tempdir().unwrap();
            // a `du` that never ends (it fails the probes on /dev/null, so
            // the script takes its last branch and starts it on the folder)
            let secs = 100_000 + std::process::id() % 50_000;
            let shim = t.path().join("du");
            crate::testutil::write_script(
                &shim,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in */dev/null) exit 1;; esac\nexec sleep {secs}\n"
                ),
            );
            let work = tempfile::tempdir().unwrap();
            let cmd = du_cmd(work.path().as_os_str().as_encoded_bytes());
            let path = format!(
                "{}:{}",
                t.path().display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(cmd).unwrap())
                .env("PATH", path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let start = std::time::Instant::now();
            while sleepers(secs) == Some(0) {
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(20),
                    "never started"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(child.try_wait().unwrap().is_none(), "still counting");
            drop(child.stdin.take());
            let status = child.wait().unwrap();
            assert!(
                !status.success(),
                "ended by the stop, not by itself: {status:?}"
            );
            let start = std::time::Instant::now();
            while sleepers(secs) != Some(0) {
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(20),
                    "du left behind"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }

        #[test]
        fn a_script_whose_du_ends_by_itself_ends_without_waiting_for_stdin() {
            let t = tempfile::tempdir().unwrap();
            let cmd = du_cmd(t.path().as_os_str().as_encoded_bytes());
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(cmd).unwrap())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // stdin stays open (`wait` would close it): nothing may hold the
            // script up
            let stdin = child.stdin.take();
            let status = child.wait().unwrap();
            assert!(status.success(), "{status:?}");
            drop(stdin);
        }
    }
    mod run {
        use super::*;
        use crate::testutil::{FakeChild, FakeStreamCmd};
        use std::time::Duration;

        const LONG: Duration = Duration::from_secs(30);

        /// A listing as the server prints it (GNU `find -printf`).
        fn listing(items: &[(&str, &str, u64)]) -> Vec<u8> {
            let mut out = Vec::new();
            for (kind, name, size) in items {
                out.extend_from_slice(format!("{kind}\t{size}\t1.0\t644\t\t{name}\0").as_bytes());
            }
            out
        }

        fn start(
            items: &[(&str, &str, u64)],
            dir: &str,
        ) -> (Arc<FakeStreamCmd>, Arc<RemoteSession>, FakeChild, Scan) {
            let cmd = FakeStreamCmd::new();
            *cmd.run_out.lock().unwrap() = listing(items);
            let child = cmd.child();
            let session = cmd.session();
            let scan = spawn(Arc::clone(&session), PathBuf::from(dir));
            (cmd, session, child, scan)
        }

        fn next(scan: &Scan) -> Msg {
            scan.rx.recv_timeout(LONG).expect("a message")
        }

        fn until_end(scan: &Scan) -> Vec<Msg> {
            let mut all = Vec::new();
            loop {
                let m = next(scan);
                let end = matches!(m, Msg::End { .. });
                all.push(m);
                if end {
                    return all;
                }
            }
        }

        const ITEMS: [(&str, &str, u64); 3] = [
            ("d", "sub dir", 4096),
            ("f", "한글 it's.txt", 10),
            ("l", "link", 7),
        ];

        #[test]
        fn the_rows_come_first_then_sizes_as_lines_arrive_then_the_end() {
            let (cmd, _s, child, scan) = start(&ITEMS, "/srv/my dir/");
            let Msg::Listed(rows) = next(&scan) else {
                panic!("the listing comes first")
            };
            let got: Vec<_> = rows
                .iter()
                .map(|r| (r.name.to_str().unwrap(), r.kind, r.done))
                .collect();
            assert_eq!(
                got,
                [
                    ("sub dir", Kind::Dir, false),
                    ("한글 it's.txt", Kind::File, false),
                    ("link", Kind::Link, false)
                ]
            );
            child.stdout(b"hdir-du:0\n");
            child.stdout("10\t/srv/my dir/한글 it's.txt\0".as_bytes());
            assert_eq!(next(&scan), size(1, 10, 0, true));
            child.stdout(b"300\t/srv/my dir/sub dir\x00310\t/srv/my dir\x00");
            assert_eq!(next(&scan), size(0, 300, 0, true));
            child.end(Some(0));
            let rest = until_end(&scan);
            // `link` never came: finished, marked
            assert_eq!(
                rest,
                [
                    Msg::Size {
                        id: 2,
                        size: 0,
                        errors: 1,
                        done: true
                    },
                    Msg::End {
                        cancelled: false,
                        error: None
                    }
                ]
            );
            // the command is the one for the folder, quoted
            let cmds = cmd.remote_cmds();
            assert_eq!(cmds.len(), 1);
            assert_eq!(cmds[0].as_bytes(), du_cmd(b"/srv/my dir"));
        }

        #[test]
        fn exit_1_with_output_is_a_normal_end_and_errors_mark_their_rows() {
            let (_c, _s, child, scan) = start(&ITEMS, "/d");
            assert!(matches!(next(&scan), Msg::Listed(_)));
            child.stderr(b"du: cannot read directory '/d/sub dir/x': Permission denied\n");
            child.stdout(b"hdir-du:0\n0\t/d/sub dir\0");
            child.stderr(b"du: cannot read directory '/d': Permission denied\n");
            child.stdout(b"4\t/d/link\x004\t/d/\xed\x95\x9c\0");
            child.end(Some(1));
            let all = until_end(&scan);
            let sub_errors = all
                .iter()
                .filter_map(|m| match m {
                    Msg::Size { id: 0, errors, .. } => Some(*errors),
                    _ => None,
                })
                .max();
            assert_eq!(sub_errors, Some(1), "{all:?}");
            assert!(all.contains(&Msg::Unreadable(1)), "{all:?}");
            assert_eq!(
                all.last(),
                Some(&Msg::End {
                    cancelled: false,
                    error: None
                }),
                "{all:?}"
            );
        }

        #[test]
        fn a_lost_connection_ends_with_an_error_and_leaves_the_session_alive() {
            let (_c, session, child, scan) = start(&ITEMS, "/d");
            assert!(matches!(next(&scan), Msg::Listed(_)));
            child.stdout(b"hdir-du:0\n");
            child.end(Some(255));
            let all = until_end(&scan);
            assert_eq!(
                all.last(),
                Some(&Msg::End {
                    cancelled: false,
                    error: Some(disconnected_msg().into())
                })
            );
            assert!(session.is_alive(), "the panel finds out by itself");
        }

        #[test]
        fn dropping_the_scan_kills_the_child_and_says_nothing_more() {
            let (_c, _s, child, scan) = start(&ITEMS, "/d");
            assert!(matches!(next(&scan), Msg::Listed(_)));
            child.stdout(b"hdir-du:0\n");
            // the worker has the child once its first bytes were taken
            std::thread::sleep(Duration::from_millis(50));
            drop(scan);
            child.wait_killed();
        }

        #[test]
        fn a_dead_session_ends_at_once_with_the_disconnected_text() {
            let cmd = FakeStreamCmd::new();
            let session = cmd.session();
            session.set_alive(false);
            let scan = spawn(session, PathBuf::from("/d"));
            assert_eq!(
                until_end(&scan),
                [Msg::End {
                    cancelled: false,
                    error: Some(disconnected_msg().into())
                }]
            );
        }

        #[test]
        fn a_child_that_cannot_be_started_ends_with_its_error() {
            // the runner has no child queued
            let cmd = FakeStreamCmd::new();
            *cmd.run_out.lock().unwrap() = listing(&ITEMS);
            let scan = spawn(cmd.session(), PathBuf::from("/d"));
            assert!(matches!(next(&scan), Msg::Listed(_)));
            let Msg::End { error: Some(e), .. } = next(&scan) else {
                panic!("an end")
            };
            assert!(e.contains("no child"), "{e}");
        }
    }
}
