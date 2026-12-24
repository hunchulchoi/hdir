//! The record of failures (HDIR-342): every failure box is also a line of
//! `log/failures.jsonl` in the config folder, one JSON object each, so that
//! it can be looked at later. It never leaves this computer.
//!
//! No password, environment or command text goes in: a program that did not
//! start is named without its arguments ([`program_name`]), and credentials in
//! other text are masked ([`mask`]).
//!
//! Damaged lines are passed over and stay until the file is cut back or
//! cleared.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::clock::{LocalTime, civil_to_unix};
use crate::fail_box::Failure;

/// Entries kept, about.
pub const MAX_ENTRIES: usize = 500;
/// How far the file may run over before it is cut back.
const SLACK: usize = 50;
const MAX_TITLE: usize = 200;
const MAX_SUMMARY: usize = 1000;
const MAX_NOTE: usize = 500;
const MAX_DETAILS: usize = 50;
const MAX_DETAIL: usize = 500;
/// Characters of all detail lines of one entry.
const MAX_DETAIL_TOTAL: usize = 8000;
/// A file this large is cut back, to at most [`TRIM_TO`].
const TRIM_AT: u64 = 2 * 1024 * 1024;
const TRIM_TO: usize = 1024 * 1024;
/// The most that is read of the file, its end.
const MAX_READ: u64 = 4 * 1024 * 1024;
const FILE: &str = "failures.jsonl";
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Entries waiting to be written.
const QUEUE: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Local time with its offset, `2026-12-24T10:20:30+09:00`.
    pub at: String,
    #[serde(default)]
    pub version: String,
    /// `hdir` or `hdir-gui`.
    #[serde(default)]
    pub program: String,
    /// The kind of job.
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub details: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// The folder of the record, in the config folder.
pub fn folder(config_dir: &Path) -> PathBuf {
    config_dir.join("log")
}

pub fn file(config_dir: &Path) -> PathBuf {
    folder(config_dir).join(FILE)
}

/// `ts` with the offset of the zone `local` was read in (`None`: UTC).
pub fn stamp(ts: i64, local: Option<LocalTime>) -> String {
    let second = ts.rem_euclid(60);
    let offset = local.map_or(0, |l| {
        let shown = civil_to_unix(
            l.year.into(),
            l.month.into(),
            l.day.into(),
            l.hour.into(),
            l.minute.into(),
            second,
        );
        shown - ts
    });
    let shown = ts + offset;
    let (year, month, day) = crate::cron_schedule::civil_from_days(shown.div_euclid(86_400));
    let of_day = shown.rem_euclid(86_400);
    let sign = if offset < 0 { '-' } else { '+' };
    let off = offset.unsigned_abs() / 60;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60,
        off / 60,
        off % 60
    )
}

fn now() -> String {
    let ts = crate::clock::unix_secs(SystemTime::now());
    stamp(ts, crate::clock::local(ts))
}

/// The program a command line starts, without anything else of it; `?` when
/// that cannot be told for sure.
pub fn program_name(command: &str) -> String {
    let command = command.trim_start();
    // (PowerShell's call operator)
    let command = command.strip_prefix('&').map_or(command, str::trim_start);
    let token = match command.chars().next() {
        Some(q @ ('"' | '\'')) => command[1..].split_once(q).map(|(t, _)| t),
        _ => command
            .split(|c: char| c.is_whitespace() || ";|&<>()".contains(c))
            .next()
            .filter(|t| !t.contains(['"', '\'', '`']) && !t.starts_with(['$', '-', '{', '%'])),
    };
    match token {
        // (an assignment or a URL may hold a secret)
        Some(t) if !t.is_empty() && !t.contains('=') && !t.contains("://") => t.to_string(),
        _ => "?".to_string(),
    }
}

const SECRET_KEYS: [&str; 6] = [
    "password",
    "passwd",
    "token",
    "secret",
    "api_key",
    "authorization",
];
const MASK: &str = "***";

/// `text` without the credentials it shows: the user of a URL, what stands
/// after `password=`, `token:` and the like, and a bearer token. A name that
/// only holds such a word stays.
pub fn mask(text: &str) -> String {
    let mut out = text.to_string();
    // scheme://user:password@host
    let mut from = 0;
    while let Some(at) = out[from..].find("://") {
        let start = from + at + 3;
        let end = out[start..]
            .find(|c: char| c.is_whitespace() || "/?#\"'<>".contains(c))
            .map_or(out.len(), |e| start + e);
        if let Some(user) = out[start..end].rfind('@') {
            out.replace_range(start..start + user, MASK);
        }
        from = start;
    }
    for key in SECRET_KEYS {
        let mut from = 0;
        // (ASCII lowercase: the places stay the same)
        while let Some(at) = out.to_ascii_lowercase()[from..].find(key) {
            let begin = from + at;
            from = begin + key.len();
            if let Some((start, end)) = secret_after(&out, begin, key) {
                out.replace_range(start..end, MASK);
            }
        }
    }
    let mut from = 0;
    while let Some(at) = out.to_ascii_lowercase()[from..].find("bearer ") {
        let start = from + at + "bearer ".len();
        let end = out[start..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || "._~+/=-".contains(c)))
            .map_or(out.len(), |e| start + e);
        // (shorter is a word or a file name)
        if end - start >= 12 {
            out.replace_range(start..end, MASK);
        }
        from = start;
    }
    out
}

/// The value given to the key at `begin`, if one is.
fn secret_after(text: &str, begin: usize, key: &str) -> Option<(usize, usize)> {
    let quote = ['"', '\''];
    let mut rest = &text[begin + key.len()..];
    // (`"token": …`)
    rest = rest
        .strip_prefix(quote)
        .unwrap_or(rest)
        .trim_start_matches(' ');
    let separator = rest.chars().next().filter(|c| matches!(c, '=' | ':'))?;
    // (`/a/token: no such file` is a path and what happened to it)
    if separator == ':' && (text[..begin].ends_with(['/', '\\']) || text.contains("(os error ")) {
        return None;
    }
    rest = rest[1..].trim_start_matches(' ');
    let quoted = rest.chars().next().filter(|c| quote.contains(c));
    if quoted.is_some() {
        rest = &rest[1..];
    }
    let start = text.len() - rest.len();
    let end = match quoted {
        Some(q) => rest.find(q),
        // the scheme and the credential
        None if key == "authorization" => rest.find(quote),
        None => rest.find(|c: char| c.is_whitespace() || "&;,\"'})".contains(c)),
    };
    let end = start + end.unwrap_or(rest.len());
    (end > start).then_some((start, end))
}

/// `text` as one harmless line of at most `max` characters.
fn tidy(text: &str, max: usize) -> String {
    // (before the cut, which may take the `@` that tells a password)
    let masked = mask(text);
    let text = masked.as_str();
    let (kept, cut) = match text.char_indices().nth(max) {
        Some((at, _)) => (&text[..at], true),
        None => (text, false),
    };
    let mut out = crate::compare_view::sanitize(&kept.replace(['\r', '\n'], " "));
    // (a tab is widened)
    if let Some((at, _)) = out.char_indices().nth(max) {
        out.truncate(at);
    }
    if cut && !out.ends_with('…') {
        out.push('…');
    }
    out
}

/// The detail lines that fit, then how many did not.
fn capped<'a>(rows: impl Iterator<Item = &'a str>, most: usize, total: usize) -> Vec<String> {
    let mut out = Vec::new();
    let (mut used, mut more) = (0, 0);
    for row in rows {
        if more > 0 || out.len() >= most {
            more += 1;
            continue;
        }
        let row = tidy(row, MAX_DETAIL);
        used += row.chars().count();
        if used > total {
            more += 1;
        } else {
            out.push(row);
        }
    }
    if more > 0 {
        out.push(crate::tr!("외 {more}개", "and {more} more"));
    }
    out
}

/// Every text of `e` made harmless and short.
fn tidied(e: Entry, most: usize, total: usize) -> Entry {
    Entry {
        at: tidy(&e.at, MAX_TITLE),
        version: tidy(&e.version, MAX_TITLE),
        program: tidy(&e.program, MAX_TITLE),
        title: tidy(&e.title, MAX_TITLE),
        summary: tidy(&e.summary, MAX_SUMMARY),
        details: capped(e.details.iter().flat_map(|d| d.lines()), most, total),
        note: e.note.map(|n| tidy(&n, MAX_NOTE)),
        server: e.server.map(|n| tidy(&n, MAX_TITLE)),
    }
}

/// What is written for `failure`.
pub fn entry(failure: &Failure, program: &str, at: String) -> Entry {
    let mut summary = failure.summary.clone();
    let mut details = failure.details.clone();
    if let Some(command) = failure.command.as_deref().filter(|c| !c.is_empty()) {
        let name = program_name(command);
        summary = crate::tr!("대상: {name}", "Item: {name}");
        for d in &mut details {
            *d = d.replace(command, &name);
        }
    }
    details.retain(|d| !d.is_empty());
    name_items(failure, &summary, &mut details);
    let whole = Entry {
        at,
        version: crate::VERSION.to_string(),
        program: program.to_string(),
        title: failure.title.clone(),
        summary,
        details,
        note: failure.note.clone(),
        server: failure.server.clone(),
    };
    tidied(whole, MAX_DETAILS, MAX_DETAIL_TOTAL)
}

/// Say in `details` what the failure was about, where they do not.
fn name_items(failure: &Failure, summary: &str, details: &mut Vec<String>) {
    let items = &failure.items;
    if let Some(first) = items.first()
        // (the server is shown with every entry that has one)
        && failure.server.as_ref() != Some(first)
        && !details
            .first()
            .is_some_and(|d| items.iter().any(|i| d.contains(i)))
    {
        let mut label = crate::dialog::middle(first, 60);
        if items.len() > 1 {
            let more = items.len() - 1;
            label = crate::tr!("{label} 외 {more}개", "{label} and {more} more");
        }
        match details.first_mut() {
            Some(d) => *d = format!("{label}: {d}"),
            None if summary.contains(first.as_str()) => details.push(summary.to_string()),
            None => details.push(format!("{label}: {summary}")),
        }
    }
    if let Some(place) = &failure.place {
        let place = crate::dialog::middle(place, 200);
        details.push(crate::tr!("폴더: {place}", "Folder: {place}"));
    }
}

/// The entry for `n` failures that had no room.
fn left_out(n: usize, program: &str) -> Entry {
    let title = crate::tr!("{n}건 생략", "{n} more not recorded");
    entry(&Failure::new(title, "", Vec::new()), program, now())
}

/// One line of the file, with its line break.
pub fn line(entry: &Entry) -> String {
    // (strings and lists of them: it cannot fail)
    let mut line = serde_json::to_string(entry).unwrap_or_default();
    line.push('\n');
    line
}

fn parse_line(line: &str) -> Option<Entry> {
    let e = serde_json::from_str(line).ok()?;
    // (room for the line that says how many are left out, in any language)
    Some(tidied(e, MAX_DETAILS + 1, 2 * MAX_DETAIL_TOTAL))
}

/// The entries of `text`, the newest first. Damaged lines are passed over.
pub fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .rev()
        .filter_map(parse_line)
        .take(MAX_ENTRIES)
        .collect()
}

/// The end of `file`, at most [`MAX_READ`] of it, from the start of a line.
fn tail(file: &mut File) -> io::Result<String> {
    let len = file.metadata()?.len();
    let from = len.saturating_sub(MAX_READ);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(MAX_READ).read_to_end(&mut bytes)?;
    let skip = match bytes.iter().position(|&b| b == b'\n') {
        Some(at) if from > 0 => at + 1,
        _ if from > 0 => bytes.len(),
        _ => 0,
    };
    Ok(String::from_utf8_lossy(&bytes[skip..]).into_owned())
}

/// The folder of the record, when it is a folder of its own: not a link.
fn own_folder(config_dir: &Path) -> io::Result<PathBuf> {
    let base = crate::config::real_dir(config_dir).map_err(io::Error::other)?;
    let dir = folder(&base);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if !m.is_dir() => Err(io::Error::other("not a folder")),
        _ => Ok(dir),
    }
}

/// [`own_folder`] to change what is in it.
fn folder_to_write(config_dir: &Path) -> io::Result<PathBuf> {
    let dir = own_folder(config_dir)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    #[cfg(unix)]
    may_write_below(&dir, unsafe { libc::geteuid() }, |folder| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(folder).map(|m| (m.uid(), m.mode()))
    })?;
    Ok(dir)
}

/// How much of the file a look took in, and how to tell that it is still the
/// same file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// Bytes up to the end of the last whole line.
    len: u64,
    head: u64,
    tail: u64,
    /// The inode (unix): a rewrite makes a new one.
    id: u64,
}

/// The bytes a look at the beginning and the end compares.
const PRINT: u64 = 64 * 1024;

fn hash_at(file: &mut File, from: u64, len: u64) -> io::Result<u64> {
    use std::hash::{DefaultHasher, Hasher};
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    let mut h = DefaultHasher::new();
    h.write(&bytes);
    Ok(h.finish())
}

/// The first `len` bytes of `file`.
fn print_of(file: &mut File, len: u64) -> io::Result<Snapshot> {
    #[cfg(unix)]
    let id = std::os::unix::fs::MetadataExt::ino(&file.metadata()?);
    #[cfg(not(unix))]
    let id = 0;
    let part = len.min(PRINT);
    Ok(Snapshot {
        len,
        head: hash_at(file, 0, part)?,
        tail: hash_at(file, len - part, part)?,
        id,
    })
}

fn snapshot(file: &mut File) -> io::Result<Snapshot> {
    let len = file.metadata()?.len();
    let from = len.saturating_sub(PRINT);
    file.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    file.take(len - from).read_to_end(&mut end)?;
    let whole = match end.iter().rposition(|&b| b == b'\n') {
        Some(at) => from + at as u64 + 1,
        // one unfinished line, or one longer than this looks
        None if from == 0 => 0,
        None => len,
    };
    print_of(file, whole)
}

/// The record as it could be read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// The newest first, at most [`MAX_ENTRIES`].
    pub entries: Vec<Entry>,
    /// Entries in the file.
    pub total: usize,
    /// Lines that are no entry.
    pub damaged: usize,
    /// What a clear after this look may take.
    pub seen: Snapshot,
    /// Why the file could not be read.
    pub problem: Option<String>,
}

/// The record in `config_dir`, the newest first. Blocking.
pub fn read(config_dir: &Path) -> Vec<Entry> {
    read_report(config_dir).entries
}

/// [`read`] with what was wrong with the file. Blocking.
pub fn read_report(config_dir: &Path) -> Report {
    let read = own_folder(config_dir)
        .and_then(|dir| crate::platform::open_source(&dir.join(FILE)))
        .and_then(|f| {
            let mut f = f.ok_or_else(|| io::Error::other("a link"))?;
            if !f.metadata()?.is_file() {
                return Err(io::Error::other("not a file"));
            }
            // (first: what is written meanwhile must not count as seen)
            let seen = snapshot(&mut f)?;
            Ok((seen, tail(&mut f)?))
        });
    match read {
        Ok((seen, text)) => {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            let total = lines.iter().filter(|l| parse_line(l).is_some()).count();
            Report {
                entries: parse(&text),
                total,
                damaged: lines.len() - total,
                seen,
                problem: None,
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Report::default(),
        Err(e) => Report {
            problem: Some(tidy(&e.to_string(), MAX_TITLE)),
            ..Report::default()
        },
    }
}

/// Change the record with other hdir held off: `change` gives the new text,
/// or `None` to leave the file as it is. The file is never deleted (Windows
/// keeps a deleted file that someone has open in the way). Blocking.
fn rewrite(
    config_dir: &Path,
    change: impl FnOnce(&mut File) -> io::Result<Option<String>>,
) -> io::Result<bool> {
    let dir = folder_to_write(config_dir)?;
    if !dir.is_dir() {
        return Ok(false);
    }
    let _lock = lock(&dir, LOCK_WAIT)?;
    let path = dir.join(FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let mut file = open_own(&path, OpenOptions::new().read(true).write(true))?;
    let text = change(&mut file)?;
    drop(file);
    let Some(text) = text else {
        return Ok(false);
    };
    crate::config::write_atomic(&path, &text).map_err(io::Error::other)?;
    Ok(true)
}

/// Take one entry out; `false`: it was not there. Blocking.
pub fn remove(config_dir: &Path, entry: &Entry) -> io::Result<bool> {
    rewrite(config_dir, |file| {
        // the whole file: what is not read for the list stays too
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text.lines().collect();
        let Some(at) = lines
            .iter()
            .rposition(|l| parse_line(l).as_ref() == Some(entry))
        else {
            return Ok(None);
        };
        lines.remove(at);
        Ok(Some(lines.iter().flat_map(|l| [l, "\n"]).collect()))
    })
}

/// Throw away what was in the file at the look `seen`; what was written since
/// stays. `false`: the file was rewritten in between, so nothing is taken.
/// Blocking.
pub fn clear_seen(config_dir: &Path, seen: &Snapshot) -> io::Result<bool> {
    let mut other = false;
    rewrite(config_dir, |file| {
        if file.metadata()?.len() < seen.len || print_of(file, seen.len)? != *seen {
            other = true;
            return Ok(None);
        }
        file.seek(SeekFrom::Start(seen.len))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut rest = String::from_utf8_lossy(&bytes).into_owned();
        // what a crash left (nobody is writing: the lock is held)
        if !rest.ends_with('\n') && !rest.contains('\n') && parse_line(&rest).is_none() {
            rest.clear();
        }
        Ok(Some(rest))
    })?;
    Ok(!other)
}

/// Open a plain file of this user's alone, made if it is not there; a link
/// is not followed.
fn open_own(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.create(true).open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("a link"));
        }
    }
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}

/// Held while the file is changed; let go when it is closed.
fn lock(dir: &Path, wait: Duration) -> io::Result<File> {
    let file = open_own(
        &dir.join("failures.lock"),
        OpenOptions::new().read(true).write(true),
    )?;
    let begun = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if begun.elapsed() >= wait => {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Whether hdir of user `euid` writes the record, given the owner and mode
/// of its folder and every folder above. Root (`sudo hdir` with the user's
/// home) only does where nobody else can swap a folder for a link: all are
/// root's, and others may not write there unless the folder is sticky. (The
/// user could not append to what root left in theirs, either.)
pub fn may_record(euid: u32, folders: impl IntoIterator<Item = (u32, u32)>) -> bool {
    euid != 0
        || folders
            .into_iter()
            .all(|(owner, mode)| owner == 0 && (mode & 0o022 == 0 || mode & 0o1000 != 0))
}

/// [`may_record`] for `config_dir`, as `stat` tells its folders' owner and
/// mode.
#[cfg(unix)]
fn may_write_below(
    config_dir: &Path,
    euid: u32,
    stat: impl Fn(&Path) -> io::Result<(u32, u32)>,
) -> io::Result<()> {
    let mut folders = Vec::new();
    for folder in std::path::absolute(config_dir)?.ancestors() {
        match stat(folder) {
            Ok(f) => folders.push(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if !may_record(euid, folders) {
        return Err(io::Error::other("a folder others can write in"));
    }
    Ok(())
}

/// The folder, made for this user alone.
fn make_folder(config_dir: &Path) -> io::Result<PathBuf> {
    let dir = folder_to_write(config_dir)?;
    crate::config::make_cache_dir(&dir).map_err(io::Error::other)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)?;
        if opened.metadata()?.permissions().mode() & 0o777 != 0o700 {
            opened.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(dir)
}

/// The newest lines of `text` that are kept when it is cut back.
fn trimmed(text: &str) -> String {
    let mut size = 0;
    let mut kept: Vec<&str> = text
        .lines()
        .rev()
        .filter(|l| parse_line(l).is_some())
        .take(MAX_ENTRIES)
        .take_while(|l| {
            size += l.len() + 1;
            size <= TRIM_TO
        })
        .collect();
    kept.reverse();
    kept.iter().flat_map(|l| [l, "\n"]).collect()
}

/// Add `entry`, with other hdir doing the same. Blocking.
pub fn append(config_dir: &Path, entry: &Entry) -> io::Result<()> {
    append_with(config_dir, entry, LOCK_WAIT, &mut Counted::default())
}

/// The lines the file had at the size it was left with: while the size is
/// that, nobody else wrote and they need not be counted.
#[derive(Default)]
struct Counted {
    size: u64,
    lines: usize,
    /// Times the file was read to count.
    #[cfg(test)]
    reads: usize,
}

fn append_with(
    config_dir: &Path,
    entry: &Entry,
    wait: Duration,
    counted: &mut Counted,
) -> io::Result<()> {
    let dir = make_folder(config_dir)?;
    let _lock = lock(&dir, wait)?;
    let path = dir.join(FILE);
    let mut file = open_own(&path, OpenOptions::new().read(true).append(true))?;
    let before = file.metadata()?.len();
    let mut text = line(entry);
    // a line cut off by a crash must not take this one with it
    if before > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            text.insert(0, '\n');
        }
    }
    file.write_all(text.as_bytes())?;
    let size = file.metadata()?.len();
    let mut lines = if before == 0 {
        1
    } else if before == counted.size {
        counted.lines + 1
    } else {
        #[cfg(test)]
        {
            counted.reads += 1;
        }
        // what a crash in the middle of a cut left
        crate::restore::sweep_folder(&dir, FILE, SystemTime::now());
        tail(&mut file)?.lines().count()
    };
    let mut left = size;
    if size > TRIM_AT || lines > MAX_ENTRIES + SLACK {
        let kept = trimmed(&tail(&mut file)?);
        drop(file);
        crate::config::write_atomic(&path, &kept).map_err(io::Error::other)?;
        (left, lines) = (kept.len() as u64, kept.lines().count());
    }
    (counted.size, counted.lines) = (left, lines);
    Ok(())
}

/// Writes entries off the UI thread, in order.
pub struct Writer {
    program: &'static str,
    /// Started on first use.
    send: Option<SyncSender<(PathBuf, Entry)>>,
    pending: Arc<AtomicUsize>,
    /// Not sent for want of room, and not yet said in the record.
    dropped: Arc<AtomicUsize>,
}

impl Default for Writer {
    fn default() -> Self {
        Writer {
            program: "hdir",
            send: None,
            pending: Arc::default(),
            dropped: Arc::default(),
        }
    }
}

impl Writer {
    pub fn set_gui(&mut self) {
        self.program = "hdir-gui";
    }

    fn start(&self) -> Option<SyncSender<(PathBuf, Entry)>> {
        let mut counted = Counted::default();
        self.start_with(move |dir, entry| {
            // silent: a box about the record would be written too
            let _ = append_with(dir, entry, LOCK_WAIT, &mut counted);
        })
    }

    /// [`Self::start`] with what writes an entry.
    fn start_with(
        &self,
        mut append: impl FnMut(&Path, &Entry) + Send + 'static,
    ) -> Option<SyncSender<(PathBuf, Entry)>> {
        let (send, receive) = mpsc::sync_channel::<(PathBuf, Entry)>(QUEUE);
        let pending = Arc::clone(&self.pending);
        let dropped = Arc::clone(&self.dropped);
        std::thread::Builder::new()
            .name("hdir-failure-log".into())
            .spawn(move || {
                let mut next = receive.recv().ok();
                while let Some((dir, entry)) = next {
                    append(&dir, &entry);
                    next = receive.try_recv().ok();
                    // there is room again: say what did not fit
                    if next.is_none() {
                        let n = dropped.swap(0, Ordering::SeqCst);
                        if n > 0 {
                            append(&dir, &left_out(n, &entry.program));
                        }
                    }
                    pending.fetch_sub(1, Ordering::SeqCst);
                    next = next.or_else(|| receive.recv().ok());
                }
            })
            .ok()?;
        Some(send)
    }

    /// Send `failure` to be written; a failure to write says nothing.
    pub fn record(&mut self, config_dir: &Path, failure: &Failure) {
        if self.send.is_none() {
            self.send = self.start();
        }
        let Some(send) = &self.send else { return };
        let job = (
            config_dir.to_path_buf(),
            entry(failure, self.program, now()),
        );
        self.pending.fetch_add(1, Ordering::SeqCst);
        // (a full queue: the folder does not answer, this one is only counted)
        if send.try_send(job).is_err() {
            self.dropped.fetch_add(1, Ordering::SeqCst);
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Wait (at most `max`) for what was sent; `false`: not all of it.
    pub fn flush(&self, max: Duration) -> bool {
        wait_for(&self.pending, max)
    }

    /// [`Self::flush`] for another thread to do.
    pub fn waiter(&self, max: Duration) -> impl FnOnce() + Send + 'static {
        let pending = Arc::clone(&self.pending);
        move || {
            wait_for(&pending, max);
        }
    }
}

fn wait_for(pending: &AtomicUsize, max: Duration) -> bool {
    let begun = Instant::now();
    while pending.load(Ordering::SeqCst) > 0 {
        if begun.elapsed() >= max {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn sample(n: usize) -> Entry {
        entry(
            &Failure::new(
                format!("복사 실패 {n}"),
                "요약",
                vec!["한 글 'a\" b: no".into()],
            ),
            "hdir",
            "2026-12-24T10:20:30+09:00".into(),
        )
    }

    fn titles(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.title.as_str()).collect()
    }

    #[test]
    fn an_entry_holds_the_box_and_who_and_when() {
        let mut f = Failure::new("업로드 실패", "a b.txt", vec!["x\ny".into()]).note("일부");
        f.server = Some("서버".into());
        let e = entry(&f, "hdir-gui", "2026-01-02T03:04:05-03:30".into());
        assert_eq!(e.version, crate::VERSION);
        assert_eq!(
            (e.program.as_str(), e.server.as_deref()),
            ("hdir-gui", Some("서버"))
        );
        assert_eq!(
            (e.summary.as_str(), e.note.as_deref()),
            ("a b.txt", Some("일부"))
        );
        assert_eq!(e.details, ["x", "y"]);
        let text = line(&e);
        assert!(
            text.ends_with('\n') && text.matches('\n').count() == 1,
            "{text}"
        );
        assert_eq!(parse(&text), [e]);
    }

    #[test]
    fn the_stamp_has_the_offset() {
        let at = |day, hour, minute| {
            Some(LocalTime {
                year: 2023,
                month: 11,
                day,
                hour,
                minute,
                weekday: 0,
            })
        };
        // 1_700_000_000 = 2023-11-14 22:13:20 UTC
        let ts = 1_700_000_000;
        assert_eq!(stamp(ts, at(15, 7, 13)), "2023-11-15T07:13:20+09:00");
        assert_eq!(stamp(ts, at(14, 18, 43)), "2023-11-14T18:43:20-03:30");
        assert_eq!(stamp(ts, None), "2023-11-14T22:13:20+00:00");
    }

    #[test]
    fn a_damaged_line_is_passed_over_and_unknown_fields_are_fine() {
        let good = line(&sample(1));
        let text = format!(
            "not json\n{{}}\n{good}\n\n{{\"at\":\"t\",\"title\":\"새\",\"later\":[1]}}\n{{\"at\":\"t\",\"ti"
        );
        assert_eq!(titles(&parse(&text)), ["새", "복사 실패 1"]);
    }

    #[test]
    fn long_and_unsafe_text_is_cut_and_harmless() {
        let mut details: Vec<String> = (0..80).map(|i| format!("{i}")).collect();
        details[0] = "z".repeat(5000);
        let f = Failure::new("t\u{1b}[31m".repeat(100), "a\nb\u{7}\u{202e}", details);
        let e = entry(&f, "hdir", "t".into());
        assert!(e.title.chars().count() <= MAX_TITLE + 1 && !e.title.contains('\u{1b}'));
        assert_eq!(e.summary, "a b??");
        assert!(e.details[0].chars().count() <= MAX_DETAIL + 1);
        assert_eq!(e.details.len(), MAX_DETAILS + 1);
        assert!(
            e.details[MAX_DETAILS].contains("30"),
            "{:?}",
            e.details.last()
        );
        // read back as it was written
        assert_eq!(parse(&line(&e)), [e]);

        // the total of the lines is capped too
        let f = Failure::new("t", "s", vec!["z".repeat(500); 40]);
        let e = entry(&f, "hdir", "t".into());
        assert_eq!(e.details.len(), 17);
        assert!(e.details[16].contains("24"), "{:?}", e.details.last());
    }

    #[test]
    fn a_program_is_named_without_its_arguments() {
        for (command, name) in [
            ("sshpass -p s3cret ssh a@b", "sshpass"),
            (
                "  /opt/my@20/bin/node --token=s3cret",
                "/opt/my@20/bin/node",
            ),
            (
                r#""C:\Program Files\x\code.cmd" -g s3cret"#,
                r"C:\Program Files\x\code.cmd",
            ),
            ("'/a b/한글' 's3cret'", "/a b/한글"),
            ("tool>out s3cret", "tool"),
            ("echo s3cret|sudo -S ls", "echo"),
            ("PGPASSWORD=s3cret psql", "?"),
            (r"A=s3\ cret psql", "?"),
            (r#"$env:TOKEN="s3cret"; tool"#, "?"),
            (
                r"& 'C:\Program Files\x\a b.exe' -k s3cret",
                r"C:\Program Files\x\a b.exe",
            ),
            (r#"&"/a b/tool" s3cret"#, "/a b/tool"),
            ("& tool s3cret", "tool"),
            (r"C:\Program Files\x.exe s3cret", r"C:\Program"),
            (r#"A"=s3cret" tool"#, "?"),
            ("https://u:s3cret@host/x", "?"),
            ("'s3cret", "?"),
            ("", "?"),
        ] {
            assert_eq!(program_name(command), name, "{command}");
        }
    }

    #[test]
    fn it_is_appended_read_newest_first_and_cleared() {
        let t = tempdir().unwrap();
        let cfg = t.path().join("설정 's'");
        assert_eq!(read(&cfg), []);
        for n in 1..=3 {
            append(&cfg, &sample(n)).unwrap();
        }
        assert_eq!(
            titles(&read(&cfg)),
            ["복사 실패 3", "복사 실패 2", "복사 실패 1"]
        );
        clear_seen(&cfg, &read_report(&cfg).seen).unwrap();
        assert_eq!(read(&cfg), []);
    }

    #[test]
    fn a_half_line_does_not_take_the_next_one_with_it() {
        let t = tempdir().unwrap();
        append(t.path(), &sample(1)).unwrap();
        let mut text = fs::read_to_string(file(t.path())).unwrap();
        text.push_str("{\"at\":\"t\",\"ti");
        fs::write(file(t.path()), text).unwrap();
        append(t.path(), &sample(2)).unwrap();
        assert_eq!(titles(&read(t.path())), ["복사 실패 2", "복사 실패 1"]);
    }

    #[test]
    fn the_file_is_cut_back_to_the_newest() {
        let t = tempdir().unwrap();
        fs::create_dir(folder(t.path())).unwrap();
        let old: String = (0..MAX_ENTRIES + SLACK).map(|n| line(&sample(n))).collect();
        fs::write(file(t.path()), old).unwrap();
        assert_eq!(read(t.path()).len(), MAX_ENTRIES, "no more is given out");
        append(t.path(), &sample(9999)).unwrap();
        let text = fs::read_to_string(file(t.path())).unwrap();
        assert_eq!(text.lines().count(), MAX_ENTRIES);
        assert_eq!(read(t.path())[0].title, "복사 실패 9999");
        assert_eq!(
            read(t.path())[1].title,
            format!("복사 실패 {}", MAX_ENTRIES + SLACK - 1)
        );
    }

    #[test]
    fn a_huge_file_is_read_from_its_end_and_cut_back() {
        let t = tempdir().unwrap();
        fs::create_dir(folder(t.path())).unwrap();
        let mut old = "x".repeat(MAX_READ as usize + 10);
        old.push('\n');
        old.push_str(&line(&sample(1)));
        fs::write(file(t.path()), old).unwrap();
        assert_eq!(titles(&read(t.path())), ["복사 실패 1"]);
        append(t.path(), &sample(2)).unwrap();
        assert!(fs::metadata(file(t.path())).unwrap().len() <= TRIM_TO as u64);
        assert_eq!(titles(&read(t.path())), ["복사 실패 2", "복사 실패 1"]);
    }

    #[test]
    fn writers_at_once_lose_nothing() {
        let t = tempdir().unwrap();
        // over the cap, so that cutting back runs beside the appends
        fs::create_dir(folder(t.path())).unwrap();
        let old: String = (0..MAX_ENTRIES).map(|n| line(&sample(n))).collect();
        fs::write(file(t.path()), old).unwrap();
        std::thread::scope(|s| {
            for w in 0..4 {
                let dir = t.path();
                s.spawn(move || {
                    let mut counted = Counted::default();
                    for n in 0..40 {
                        // (no limit on the turn: a busy machine only takes longer)
                        append_with(dir, &sample(1000 + w * 100 + n), LONG, &mut counted).unwrap();
                    }
                });
            }
        });
        let new = read(t.path())
            .iter()
            .filter(|e| e.title.len() >= sample(1000).title.len())
            .count();
        assert_eq!(new, 160);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempdir().unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        append(t.path(), &sample(1)).unwrap();
        assert_eq!(
            (mode(&folder(t.path())), mode(&file(t.path()))),
            (0o700, 0o600)
        );
        // opened up by hand: closed again
        for p in [folder(t.path()), file(t.path())] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        append(t.path(), &sample(2)).unwrap();
        assert_eq!(
            (mode(&folder(t.path())), mode(&file(t.path()))),
            (0o700, 0o600)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_what_is_not_a_file_is_left_alone() {
        use std::os::unix::fs::symlink;
        let t = tempdir().unwrap();
        let other = t.path().join("남의 것");
        fs::write(&other, line(&sample(7))).unwrap();
        let cfg = t.path().join("cfg");
        fs::create_dir_all(folder(&cfg)).unwrap();
        symlink(&other, file(&cfg)).unwrap();
        assert!(append(&cfg, &sample(1)).is_err());
        assert_eq!(read(&cfg), []);
        assert_eq!(fs::read_to_string(&other).unwrap(), line(&sample(7)));

        // a folder in the file's place
        fs::remove_file(file(&cfg)).unwrap();
        fs::create_dir(file(&cfg)).unwrap();
        assert!(append(&cfg, &sample(1)).is_err());

        // the folder itself a link
        fs::remove_dir_all(folder(&cfg)).unwrap();
        let aside = t.path().join("aside");
        fs::create_dir(&aside).unwrap();
        symlink(&aside, folder(&cfg)).unwrap();
        assert!(append(&cfg, &sample(1)).is_err());
        assert_eq!(fs::read_dir(&aside).unwrap().count(), 0);
    }

    #[test]
    fn root_writes_only_where_no_one_else_can_put_a_link() {
        let (root, sticky) = ((0, 0o40755), (0, 0o41777));
        assert!(
            may_record(501, [(777, 0o40777)]),
            "not root: its own business"
        );
        assert!(may_record(0, [root, sticky, (0, 0o40700)]));
        for bad in [(501, 0o40700), (0, 0o40775), (0, 0o40757)] {
            assert!(!may_record(0, [root, bad]), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn every_folder_above_is_asked_for() {
        let asked = std::cell::RefCell::new(Vec::new());
        let dir = std::path::absolute("없는/설정").unwrap();
        let stat = |foreign: &'static str| {
            let asked = &asked;
            move |p: &Path| {
                asked.borrow_mut().push(p.to_path_buf());
                match p.file_name() {
                    Some(n) if n == "설정" => Err(io::ErrorKind::NotFound.into()),
                    Some(n) if n == foreign => Ok((501, 0o40755)),
                    _ => Ok((0, 0o40755)),
                }
            }
        };
        assert!(may_write_below(&dir, 0, stat("-")).is_ok());
        assert_eq!(asked.borrow().len(), dir.ancestors().count());
        assert!(may_write_below(&dir, 0, stat("없는")).is_err());
        assert!(may_write_below(&dir, 501, stat("없는")).is_ok());
        let denied = |_: &Path| Err(io::ErrorKind::PermissionDenied.into());
        assert!(may_write_below(&dir, 0, denied).is_err());
    }

    const LONG: Duration = Duration::from_secs(600);

    #[test]
    fn the_lines_are_counted_again_only_after_another_wrote() {
        let t = tempdir().unwrap();
        let mut counted = Counted::default();
        let add = |n, c: &mut Counted| append_with(t.path(), &sample(n), LONG, c).unwrap();
        for n in 0..3 {
            add(n, &mut counted);
        }
        assert_eq!((counted.reads, counted.lines), (0, 3));
        append(t.path(), &sample(3)).unwrap();
        add(4, &mut counted);
        add(5, &mut counted);
        assert_eq!((counted.reads, counted.lines), (1, 6));
    }

    #[test]
    fn a_file_grown_too_large_is_cut_to_the_limit() {
        let t = tempdir().unwrap();
        fs::create_dir(folder(t.path())).unwrap();
        let big = entry(
            &Failure::new("큰 것", "s", vec!["z".repeat(500); 15]),
            "hdir",
            "t".into(),
        );
        let many = TRIM_AT as usize / line(&big).len() + 1;
        assert!(many < MAX_ENTRIES);
        fs::write(file(t.path()), line(&big).repeat(many)).unwrap();
        append(t.path(), &sample(1)).unwrap();
        let size = fs::metadata(file(t.path())).unwrap().len() as usize;
        assert!(
            size <= TRIM_TO && size > TRIM_TO - line(&big).len(),
            "{size}"
        );
        assert_eq!(read(t.path())[0], sample(1));
    }

    #[test]
    fn what_did_not_fit_in_the_queue_is_counted() {
        let (entered, has_entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let (wrote, written) = mpsc::channel();
        let mut w = Writer::default();
        w.send = w.start_with(move |_, e| {
            let _ = entered.send(());
            // held until the test lets go, then free
            let _ = released.recv();
            let _ = wrote.send(e.clone());
        });
        let t = tempdir().unwrap();
        let record = |w: &mut Writer, n: usize| {
            w.record(t.path(), &Failure::new(format!("{n}"), "s", vec![]));
        };
        record(&mut w, 0);
        has_entered.recv().unwrap();
        for n in 1..=QUEUE + 3 {
            record(&mut w, n);
        }
        drop(release);
        assert!(w.flush(LONG));
        let got: Vec<Entry> = written.try_iter().collect();
        assert_eq!(got.len(), QUEUE + 2);
        assert_eq!(got[QUEUE + 1].title, "3건 생략");
        assert_eq!(got[QUEUE + 1].program, "hdir");
    }

    #[test]
    fn a_temporary_file_left_by_a_crash_is_swept() {
        let t = tempdir().unwrap();
        append(t.path(), &sample(1)).unwrap();
        let left = folder(t.path()).join(".hdir-tmp-1-2-failures.jsonl");
        fs::write(&left, "x").unwrap();
        let old = fs::File::options().write(true).open(&left).unwrap();
        old.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        drop(old);
        append(t.path(), &sample(2)).unwrap();
        assert!(!left.exists());
    }

    #[test]
    fn the_writer_is_waited_for_and_silent_when_it_cannot_write() {
        let t = tempdir().unwrap();
        let mut w = Writer::default();
        assert!(w.flush(Duration::ZERO), "nothing sent");
        let f = Failure::new("t", "s", vec![]);
        w.record(t.path(), &f);
        assert!(w.flush(LONG));
        w.set_gui();
        w.record(t.path(), &f);
        assert!(w.flush(LONG));
        let programs: Vec<_> = read(t.path()).into_iter().map(|e| e.program).collect();
        assert_eq!(programs, ["hdir-gui", "hdir"]);
        // (a file where the folder should be)
        let block = t.path().join("block");
        fs::write(&block, "x").unwrap();
        w.record(&block, &f);
        assert!(w.flush(LONG));
    }

    #[test]
    fn a_report_counts_damaged_lines_and_says_what_cannot_be_read() {
        let t = tempdir().unwrap();
        assert_eq!(read_report(t.path()), Report::default());
        append(t.path(), &sample(1)).unwrap();
        let mut text = fs::read_to_string(file(t.path())).unwrap();
        text.push_str("not json\n\n{\"at\":\"t\",\"ti");
        fs::write(file(t.path()), text).unwrap();
        let r = read_report(t.path());
        assert_eq!((titles(&r.entries), r.damaged), (vec!["복사 실패 1"], 2));
        assert_eq!(r.problem, None);
        fs::remove_file(file(t.path())).unwrap();
        fs::create_dir(file(t.path())).unwrap();
        let r = read_report(t.path());
        assert!(r.entries.is_empty() && r.problem.is_some(), "{r:?}");
    }

    #[test]
    fn one_entry_is_removed_and_the_rest_of_the_file_stays() {
        let t = tempdir().unwrap();
        for n in 1..=3 {
            append(t.path(), &sample(n)).unwrap();
        }
        let mut text = fs::read_to_string(file(t.path())).unwrap();
        text.push_str("junk\n");
        fs::write(file(t.path()), text).unwrap();
        assert!(remove(t.path(), &sample(2)).unwrap());
        assert_eq!(titles(&read(t.path())), ["복사 실패 3", "복사 실패 1"]);
        assert!(fs::read_to_string(file(t.path())).unwrap().contains("junk"));
        assert!(!remove(t.path(), &sample(2)).unwrap(), "gone already");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(file(t.path())).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    fn seen(dir: &Path) -> Snapshot {
        read_report(dir).seen
    }

    #[test]
    fn clearing_what_was_seen_keeps_what_came_after_it() {
        let t = tempdir().unwrap();
        for n in 1..=3 {
            append(t.path(), &sample(n)).unwrap();
        }
        let before = seen(t.path());
        append(t.path(), &sample(4)).unwrap();
        assert!(clear_seen(t.path(), &before).unwrap());
        assert_eq!(titles(&read(t.path())), ["복사 실패 4"]);
        // rewritten since: in doubt nothing goes
        assert!(!clear_seen(t.path(), &before).unwrap());
        assert_eq!(titles(&read(t.path())), ["복사 실패 4"]);
        assert!(clear_seen(t.path(), &seen(t.path())).unwrap());
        // emptied, not deleted
        assert_eq!(fs::read_to_string(file(t.path())).unwrap(), "");
        // a file of damaged lines only
        fs::write(file(t.path()), "junk\n").unwrap();
        assert!(clear_seen(t.path(), &seen(t.path())).unwrap());
        assert_eq!(read_report(t.path()).damaged, 0);
        // nothing was seen: what came since stays
        let none = seen(t.path());
        append(t.path(), &sample(5)).unwrap();
        clear_seen(t.path(), &none).unwrap();
        assert_eq!(titles(&read(t.path())), ["복사 실패 5"]);
    }

    #[test]
    fn a_line_equal_to_a_seen_one_written_after_the_look_stays() {
        let t = tempdir().unwrap();
        for _ in 0..2 {
            append(t.path(), &sample(1)).unwrap();
        }
        let before = seen(t.path());
        append(t.path(), &sample(1)).unwrap();
        assert!(clear_seen(t.path(), &before).unwrap());
        assert_eq!(read(t.path()).len(), 1);
    }

    #[test]
    fn a_cut_by_another_hdir_in_between_keeps_everything() {
        let t = tempdir().unwrap();
        fs::create_dir(folder(t.path())).unwrap();
        // equal lines: the cut file starts as the old one did
        let old = line(&sample(1)).repeat(MAX_ENTRIES + SLACK);
        fs::write(file(t.path()), old).unwrap();
        let before = seen(t.path());
        append(t.path(), &sample(1)).unwrap();
        assert!(!clear_seen(t.path(), &before).unwrap());
        assert_eq!(read(t.path()).len(), MAX_ENTRIES);
    }

    #[test]
    fn a_half_line_at_the_end_does_not_outlive_a_clear() {
        let t = tempdir().unwrap();
        append(t.path(), &sample(1)).unwrap();
        let mut text = fs::read_to_string(file(t.path())).unwrap();
        text.push_str("{\"at\":\"t\",\"ti");
        fs::write(file(t.path()), text).unwrap();
        assert!(clear_seen(t.path(), &seen(t.path())).unwrap());
        assert_eq!(fs::read_to_string(file(t.path())).unwrap(), "");
    }

    #[test]
    fn the_report_counts_every_entry_a_clear_would_take() {
        let t = tempdir().unwrap();
        fs::create_dir(folder(t.path())).unwrap();
        let old: String = (0..MAX_ENTRIES + SLACK).map(|n| line(&sample(n))).collect();
        fs::write(file(t.path()), old).unwrap();
        let r = read_report(t.path());
        assert_eq!(
            (r.entries.len(), r.total),
            (MAX_ENTRIES, MAX_ENTRIES + SLACK)
        );
    }

    #[test]
    fn removing_from_a_file_larger_than_is_read_keeps_its_head() {
        let t = tempdir().unwrap();
        fs::create_dir(folder(t.path())).unwrap();
        let mut old = "x".repeat(MAX_READ as usize + 10);
        old.push('\n');
        old.push_str(&line(&sample(1)));
        old.push_str(&line(&sample(2)));
        fs::write(file(t.path()), &old).unwrap();
        assert!(remove(t.path(), &sample(2)).unwrap());
        let now = fs::read_to_string(file(t.path())).unwrap();
        assert_eq!(now.len(), old.len() - line(&sample(2)).len());
    }

    #[test]
    fn credentials_are_masked_when_written_and_when_read() {
        let cases = [
            ("https://u:s3cret@host/x", "https://***@host/x"),
            (
                "sftp://s3cret@host:22: refused",
                "sftp://***@host:22: refused",
            ),
            (
                "git clone https://a@b:s3cret@host/r.git",
                "git clone https://***@host/r.git",
            ),
            ("?user=a&password=s3cret&x=1", "?user=a&password=***&x=1"),
            ("PASSWD=s3cret; next", "PASSWD=***; next"),
            ("access_token=s3cret, then", "access_token=***, then"),
            (
                "client_secret = \"s3 cret\" end",
                "client_secret = \"***\" end",
            ),
            ("{\"api_key\": \"s3cret\"}", "{\"api_key\": \"***\"}"),
            ("token: s3cret", "token: ***"),
            ("Authorization: Basic s3cret==", "Authorization: ***"),
            (
                "-H 'authorization: token s3cret' x",
                "-H 'authorization: ***' x",
            ),
            ("sent Bearer s3cret.abc.defghij ok", "sent Bearer *** ok"),
            // file names stay as they are
            (
                "token.txt: Permission denied",
                "token.txt: Permission denied",
            ),
            ("비밀번호.xlsx: busy", "비밀번호.xlsx: busy"),
            (
                "/a/secret: Permission denied",
                "/a/secret: Permission denied",
            ),
            (
                "password-list, secret_santa.doc",
                "password-list, secret_santa.doc",
            ),
            ("Bearer bonds.pdf", "Bearer bonds.pdf"),
            ("http://host/a@b", "http://host/a@b"),
            ("password=", "password="),
            // a file of that name and why it failed
            (
                "token: Permission denied (os error 13)",
                "token: Permission denied (os error 13)",
            ),
        ];
        for (raw, want) in cases {
            let f = Failure::new(raw, raw, vec![raw.into()]).note(raw);
            let e = entry(&f, "hdir", "t".into());
            for got in [
                &e.title,
                &e.summary,
                &e.details[0],
                e.note.as_ref().unwrap(),
            ] {
                assert_eq!(got, want, "{raw}");
            }
            // a file written before this
            let mut old = e.clone();
            old.details = vec![raw.into()];
            old.server = Some(raw.into());
            let read = parse(&line(&old));
            assert_eq!(read[0].details, [want], "{raw}");
            assert_eq!(read[0].server.as_deref(), Some(want), "{raw}");
        }
    }

    #[test]
    fn an_entry_names_what_it_was_about() {
        let about = |details: Vec<&str>, items: &[&str]| {
            let mut f = Failure::new("t", "요약", details.into_iter().map(String::from).collect());
            f.items = items.iter().map(|s| s.to_string()).collect();
            entry(&f, "hdir", "t".into()).details
        };
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            assert_eq!(about(vec!["no", "x"], &["a.pdf"]), ["a.pdf: no", "x"]);
            assert_eq!(about(vec!["a.pdf: no"], &["a.pdf"]), ["a.pdf: no"]);
            assert_eq!(about(vec!["no"], &["a", "b", "c"]), ["a 외 2개: no"]);
            assert_eq!(about(vec![], &["a.pdf"]), ["a.pdf: 요약"]);
            let long = "가".repeat(200) + ".pdf";
            let got = about(vec!["no"], &[&long]);
            assert!(
                got[0].contains('…') && got[0].ends_with(".pdf: no"),
                "{got:?}"
            );
            assert!(got[0].chars().count() < 80, "{got:?}");
        });
        let mut f = Failure::new("t", "s", vec!["no".into()]);
        f.items = vec!["host".into()];
        f.server = Some("host".into());
        f.place = Some("/a → /b".into());
        let got = entry(&f, "hdir", "t".into()).details;
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], "no");
        assert!(got[1].ends_with("/a → /b"), "{got:?}");
    }
}
