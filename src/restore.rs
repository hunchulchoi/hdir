//! Restore the last place (HDIR-215): where each panel was and which one was
//! active when the program ended, so the next start can go back there.
//!
//! This module has the pure parts (the `restore` setting, the file text, the
//! choice of folders, a bounded check of a saved folder) and the file IO that
//! takes the config folder as an argument; [`crate::app::App`] holds the glue.
//!
//! Rules:
//! - A program saves exactly when it restores (the `restore` setting names
//!   it), so a terminal run with the default setting never touches the
//!   window's file, and `restore = false` keeps nothing.
//! - A saved folder is never looked at on the UI thread: a worker per panel
//!   checks it and its parents ([`Pending`]); a dead drive only costs the wait.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// File name inside the config folder.
pub const FILE: &str = "last-place.toml";
/// How long a saved folder may take to answer before the start folder stays.
pub const FIND_WAIT: Duration = Duration::from_secs(3);
/// How long the end of the run waits for the file to be written.
pub const SAVE_WAIT: Duration = Duration::from_secs(2);
/// The file format; a file of another version is ignored.
const VERSION: i64 = 1;
/// A file larger than this is not ours.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Which program is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Terminal,
    Gui,
}

/// The `restore` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// `"gui"` (default): only `hdir-gui`.
    #[default]
    Gui,
    /// `true`: both programs (a terminal run only its right panel).
    All,
    /// `false`: neither.
    Off,
}

impl Mode {
    /// Whether `program` restores and saves the place.
    pub fn applies(self, program: Program) -> bool {
        match self {
            Mode::Gui => program == Program::Gui,
            Mode::All => true,
            Mode::Off => false,
        }
    }
}

/// Read the `restore` value; a wrong one is a warning (the `Err`) and the
/// default stays.
pub fn resolve_setting(value: Option<&toml::Value>) -> Result<Mode, String> {
    match value {
        None => Ok(Mode::Gui),
        Some(toml::Value::String(s)) if s == "gui" => Ok(Mode::Gui),
        Some(toml::Value::Boolean(true)) => Ok(Mode::All),
        Some(toml::Value::Boolean(false)) => Ok(Mode::Off),
        Some(_) => Err(crate::tr!(
            "config: restore는 \"gui\", true, false 중 하나여야 함, 기본값(\"gui\") 사용",
            "config: restore must be \"gui\", true or false, using the default (\"gui\")"
        )),
    }
}

/// A folder and the name under the cursor in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub dir: PathBuf,
    pub name: Option<OsString>,
}

/// How the window of `hdir-gui` was. (Not where: the display may be gone.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The height of the letters, in pixels at a display scale of 1.
    pub font: u32,
    /// Its size in cells while it was neither maximized nor full screen: as
    /// much is seen on a display of another scale.
    pub cols: u16,
    pub rows: u16,
    pub maximized: bool,
}

impl Window {
    /// What a file may ask for.
    pub const FONT: RangeInclusive<u32> = 10..=48;
    const COLS: RangeInclusive<u16> = 40..=1000;
    const ROWS: RangeInclusive<u16> = 10..=1000;

    /// One of `cols` x `rows` that [`Self::read`] takes.
    pub fn sized(font: u32, cols: u16, rows: u16) -> Window {
        Window {
            font,
            cols: cols.clamp(*Self::COLS.start(), *Self::COLS.end()),
            rows: rows.clamp(*Self::ROWS.start(), *Self::ROWS.end()),
            maximized: false,
        }
    }

    /// `None`: something in it is missing or cannot be.
    fn read(table: &toml::Value) -> Option<Window> {
        fn number<T: TryFrom<i64> + PartialOrd>(
            v: Option<&toml::Value>,
            may: RangeInclusive<T>,
        ) -> Option<T> {
            let n = T::try_from(v?.as_integer()?).ok()?;
            may.contains(&n).then_some(n)
        }
        Some(Window {
            font: number(table.get("font"), Self::FONT)?,
            cols: number(table.get("cols"), Self::COLS)?,
            rows: number(table.get("rows"), Self::ROWS)?,
            maximized: table.get("maximized").and_then(toml::Value::as_bool) == Some(true),
        })
    }
}

/// What the file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// 0 = left, 1 = right.
    pub active: usize,
    pub panels: [Option<Place>; 2],
    /// `None`: no window has written it.
    pub window: Option<Window>,
}

// ---- the file text ----

#[cfg(unix)]
fn os_bytes(s: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(unix)]
fn os_from_bytes(b: Vec<u8>) -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;
    Some(OsString::from_vec(b))
}

/// Windows names are 16-bit units that may be unpaired surrogates: kept as
/// little-endian pairs of bytes.
#[cfg(windows)]
fn os_bytes(s: &OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().flat_map(u16::to_le_bytes).collect()
}

#[cfg(windows)]
fn os_from_bytes(b: Vec<u8>) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let wide: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    Some(OsString::from_wide(&wide))
}

#[cfg(not(any(unix, windows)))]
fn os_bytes(s: &OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

#[cfg(not(any(unix, windows)))]
fn os_from_bytes(b: Vec<u8>) -> Option<OsString> {
    String::from_utf8(b).ok().map(OsString::from)
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// `key = "text"` when the name is text, else `key_hex = "..."` with its
/// raw units: nothing is lost on the way.
fn put(out: &mut String, key: &str, v: &OsStr) {
    match v.to_str() {
        Some(s) => out.push_str(&format!("{key} = {}\n", toml::Value::String(s.to_string()))),
        None => out.push_str(&format!("{key}_hex = \"{}\"\n", to_hex(&os_bytes(v)))),
    }
}

fn get(text: Option<String>, hex: Option<String>) -> Option<OsString> {
    match (text, hex) {
        (Some(s), _) => Some(OsString::from(s)),
        (None, Some(h)) => os_from_bytes(from_hex(&h)?),
        (None, None) => None,
    }
}

pub fn encode(saved: &Saved) -> String {
    let mut out = String::from(
        "# hdir: where the panels were at the last exit (setting `restore`). Safe to delete.\n",
    );
    out.push_str(&format!(
        "version = {VERSION}\nactive = {}\n",
        saved.active.min(1)
    ));
    for (table, place) in ["left", "right"].into_iter().zip(&saved.panels) {
        let Some(p) = place else { continue };
        out.push_str(&format!("\n[{table}]\n"));
        put(&mut out, "dir", p.dir.as_os_str());
        if let Some(n) = &p.name {
            put(&mut out, "name", n);
        }
    }
    if let Some(w) = &saved.window {
        let Window {
            font,
            cols,
            rows,
            maximized,
        } = w;
        out.push_str(&format!(
            "\n[window]\nfont = {font}\ncols = {cols}\nrows = {rows}\nmaximized = {maximized}\n"
        ));
    }
    out
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Row {
    dir: Option<String>,
    dir_hex: Option<String>,
    name: Option<String>,
    name_hex: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct File {
    version: Option<i64>,
    active: Option<i64>,
    left: Option<Row>,
    right: Option<Row>,
    /// Anything: what is wrong in it does not cost the folders.
    window: Option<toml::Value>,
}

impl Row {
    fn place(self) -> Option<Place> {
        let dir = PathBuf::from(get(self.dir, self.dir_hex)?);
        // a relative folder would mean "where the program happens to be"
        if !dir.is_absolute() {
            return None;
        }
        Some(Place {
            dir,
            name: get(self.name, self.name_hex).filter(|n| !n.is_empty()),
        })
    }
}

/// `None` for text that is damaged, from another version or holds no place.
pub fn decode(text: &str) -> Option<Saved> {
    let file: File = toml::from_str(text).ok()?;
    if file.version != Some(VERSION) {
        return None;
    }
    let panels = [
        file.left.and_then(Row::place),
        file.right.and_then(Row::place),
    ];
    if panels.iter().all(Option::is_none) {
        return None;
    }
    Some(Saved {
        active: usize::from(file.active == Some(1)),
        panels,
        window: file.window.as_ref().and_then(Window::read),
    })
}

// ---- choosing ----

/// Where to go at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub active: usize,
    pub places: [Option<Place>; 2],
}

/// `keep_start` ([`Run::keeps_start`]): the left panel stays on the start
/// folder and is the active one; the right panel still goes back to where it
/// was.
pub fn plan(saved: &Saved, keep_start: bool) -> Plan {
    if keep_start {
        return Plan {
            active: 0,
            places: [None, saved.panels[1].clone()],
        };
    }
    Plan {
        active: saved.active.min(1),
        places: saved.panels.clone(),
    }
}

/// `dir` and the folders above it, nearest first.
pub fn candidates(dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .collect()
}

/// The first of [`candidates`] that `check` accepts.
pub fn nearest(dir: &Path, check: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    candidates(dir).into_iter().find(|p| check(p))
}

/// Tells whether a folder can be listed. Blocking: only on a worker.
pub type Check = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// How a saved place turned out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The folder is there.
    Exact,
    /// The folder is gone, this one above it is there.
    Parent(PathBuf),
    /// Nothing of it is there.
    Missing,
    /// No answer in time.
    TimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub panel: usize,
    pub wanted: Place,
    pub kind: Kind,
}

/// Saved places being looked for, one worker thread per panel. A worker
/// stuck on a dead drive is left behind (it ends with the process); its
/// answer, if it ever comes, is dropped.
pub struct Pending {
    rx: Receiver<(usize, Option<PathBuf>)>,
    waiting: [Option<Place>; 2],
    deadline: Instant,
}

impl Pending {
    pub fn start(places: &[Option<Place>; 2], check: Check, now: Instant, wait: Duration) -> Self {
        let (tx, rx) = channel();
        for (i, place) in places.iter().enumerate() {
            let Some(place) = place.clone() else { continue };
            let (tx, check) = (tx.clone(), Arc::clone(&check));
            // a thread that cannot start is a place that never answers
            let _ = std::thread::Builder::new()
                .name("hdir-restore".into())
                .spawn(move || {
                    let _ = tx.send((i, nearest(&place.dir, &*check)));
                });
        }
        Pending {
            rx,
            waiting: places.clone(),
            deadline: now + wait,
        }
    }

    /// The answers that came since the last call; once `now` is past the
    /// deadline everything still waiting is [`Kind::TimedOut`]. Never blocks.
    pub fn poll(&mut self, now: Instant) -> Vec<Outcome> {
        let mut out = Vec::new();
        while let Ok((panel, found)) = self.rx.try_recv() {
            let Some(wanted) = self.waiting[panel].take() else {
                continue;
            };
            let kind = match found {
                Some(d) if d == wanted.dir => Kind::Exact,
                Some(d) => Kind::Parent(d),
                None => Kind::Missing,
            };
            out.push(Outcome {
                panel,
                wanted,
                kind,
            });
        }
        if now >= self.deadline {
            for (panel, slot) in self.waiting.iter_mut().enumerate() {
                if let Some(wanted) = slot.take() {
                    out.push(Outcome {
                        panel,
                        wanted,
                        kind: Kind::TimedOut,
                    });
                }
            }
        }
        out
    }

    /// The place panel `panel` is still waiting for.
    pub fn waiting_for(&self, panel: usize) -> Option<&Place> {
        self.waiting.get(panel)?.as_ref()
    }

    pub fn is_done(&self) -> bool {
        self.waiting.iter().all(Option::is_none)
    }
}

// ---- the file ----

pub fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// The bytes of a small regular file (a link to one too, if `links`). On unix the open
/// does not wait (a FIFO would wait for a writer), and what was opened is
/// what is checked. `None`: it is something else.
fn read_small(path: &Path, links: bool) -> std::io::Result<Option<Vec<u8>>> {
    let mut open = std::fs::File::options();
    open.read(true);
    #[cfg(unix)]
    {
        let follow = if links { 0 } else { libc::O_NOFOLLOW };
        let flags = libc::O_NONBLOCK | libc::O_NOCTTY | follow;
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, flags);
    }
    #[cfg(not(unix))]
    let _ = links;
    let file = open.open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes))
}

/// The place in `<dir>/last-place.toml` ([`find`]).
#[cfg(test)]
pub fn load(dir: &Path) -> Option<Saved> {
    find(dir).saved
}

/// What a start finds of `<dir>/last-place.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub saved: Option<Saved>,
    /// Something is there that must not be replaced: it could not be read, or
    /// a newer hdir wrote it. (A damaged file may be.)
    pub unread: bool,
    pub absent: bool,
}

/// Read `<dir>/last-place.toml`; a missing, damaged, huge or newer file, or
/// something that is not a file, is no place. Blocking.
pub fn find(dir: &Path) -> Found {
    let none = Found::default();
    let bytes = match read_small(&file(dir), true) {
        Ok(bytes) => bytes,
        Err(e) if crate::config::no_file(&file(dir), &e) => {
            return Found {
                absent: true,
                ..none
            };
        }
        // (a folder with its name: no file to lose)
        Err(_) if file(dir).is_dir() => return none,
        Err(_) => {
            return Found {
                unread: true,
                ..none
            };
        }
    };
    let Some(text) = bytes.and_then(|b| String::from_utf8(b).ok()) else {
        return none;
    };
    let version = || {
        toml::from_str::<toml::Table>(&text)
            .ok()?
            .get("version")?
            .as_integer()
    };
    match decode(&text) {
        None => Found {
            unread: version().is_some_and(|v| v > VERSION),
            ..none
        },
        saved => Found { saved, ..none },
    }
}

/// A temporary file of ours older than this belongs to no save still running:
/// the end of a run waits for its uploads at most 120 s after the save.
pub const STALE_AFTER: Duration = Duration::from_secs(10 * 60);

/// How much of a name [`crate::fs_ops::temp_sibling`] keeps in the temporary
/// one.
const TEMP_KEEPS: usize = 100;

/// `.hdir-tmp-<pid>-<n>-<kept>`, the name `write_atomic` gives a temporary
/// file ([`crate::fs_ops::temp_sibling`]); `kept` is the start of the name of
/// the file being saved.
fn is_temp_name(name: &OsStr, kept: &OsStr) -> bool {
    let number = |s: &[u8]| !s.is_empty() && s.iter().all(u8::is_ascii_digit);
    name.as_encoded_bytes()
        .strip_prefix(b".hdir-tmp-")
        .and_then(|rest| rest.strip_suffix(kept.as_encoded_bytes()))
        .and_then(|rest| rest.strip_suffix(b"-"))
        .is_some_and(|numbers| {
            let mut parts = numbers.split(|&b| b == b'-');
            matches!(
                (parts.next(), parts.next(), parts.next()),
                (Some(pid), Some(n), None) if number(pid) && number(n)
            )
        })
}

/// Remove the temporary files that saves of the place left behind: a save
/// given up on ([`save_within`]) ends with the process before its rename.
/// Blocking.
pub fn sweep_stale(dir: &Path, now: std::time::SystemTime) {
    sweep_folder(dir, FILE, now);
    // where a linked file is replaced
    let place = file(dir);
    if place.is_symlink()
        && let Ok(real) = place.canonicalize()
        && let (Some(folder), Some(name)) = (real.parent(), real.file_name())
    {
        sweep_folder(folder, name, now);
    }
}

pub(crate) fn sweep_folder(dir: &Path, of: impl AsRef<OsStr>, now: std::time::SystemTime) {
    let kept = crate::platform::truncated_name(of.as_ref(), TEMP_KEEPS);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !is_temp_name(&entry.file_name(), &kept) {
            continue;
        }
        // the entry itself, not what a link points at
        let stale = entry.metadata().is_ok_and(|m| {
            m.is_file()
                && m.modified()
                    .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > STALE_AFTER))
        });
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// [`save_within`] that keeps the failure for the next start. The save and
/// the note together take at most `max`.
pub fn save_reported(
    report: Option<&Path>,
    max: Duration,
    job: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    // the end of `max` is kept for the note: a save given up on needs it
    let save = if report.is_some() { max - max / 8 } else { max };
    save_noted(report, save, max, job)
}

/// [`save_reported`]: the save is given up on after `max`, the note at
/// `total` from the start.
fn save_noted(
    report: Option<&Path>,
    max: Duration,
    total: Duration,
    job: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let began = Instant::now();
    let Some(report) = report.map(Path::to_path_buf) else {
        return save_within(max, job);
    };
    let note = report.clone();
    // the job drops the note itself: it may finish after it was given up on.
    // `saved` keeps that from coming between the giving up and the note.
    let saved = Arc::new(Mutex::new(false));
    let done = Arc::clone(&saved);
    let result = save_within(max, move || {
        job()?;
        let mut done = done.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        let _ = std::fs::remove_file(note);
        Ok(())
    });
    if let Err(e) = &result {
        let text = e.clone();
        // bounded too: the note's disk may be as stuck as the config folder's.
        // A plain write: a note cut short still says something, and leaves no
        // temporary file behind.
        let _ = save_within(total.saturating_sub(began.elapsed()), move || {
            let saved = saved.lock().unwrap_or_else(|e| e.into_inner());
            if *saved {
                return Ok(());
            }
            write_note(&report, &text)
        });
    }
    result
}

/// The failure kept by [`save_reported`], once.
pub fn take_report(report: &Path) -> Option<String> {
    let bytes = read_small(report, false).ok()??;
    let _ = std::fs::remove_file(report);
    // a note cut short, maybe inside a letter, is still shown
    Some(
        String::from_utf8_lossy(&bytes)
            .chars()
            .filter(|c| !c.is_control())
            .collect(),
    )
}

/// Leave a note in the cache folder `dir`.
#[cfg(all(test, unix))]
pub fn note_failure_in(dir: &Path) {
    write_note(&dir.join("last-place-error"), "x").unwrap();
}

/// A new file each time: a link with that name is replaced, not followed.
fn write_note(note: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let (Some(dir), Some(name)) = (note.parent(), note.file_name()) else {
        return Err("no name".into());
    };
    crate::config::make_cache_dir(dir)?;
    let dir = crate::config::real_dir(dir)?;
    let note = dir.join(name);
    let err = |e: std::io::Error| e.to_string();
    match std::fs::remove_file(&note) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(err(e)),
        _ => {}
    }
    let heir = crate::platform::Heir::of(&dir);
    let mut file = crate::platform::create_private_file(&note).map_err(err)?;
    heir.give(&file);
    file.write_all(text.as_bytes()).map_err(err)
}

/// Write the file atomically (a temporary file, then a rename: two windows
/// closing together leave the last one's text, never half of one). Blocking.
pub fn save(dir: &Path, saved: &Saved) -> Result<(), String> {
    crate::config::make_dir(dir)?;
    crate::config::write_through(&file(dir), &encode(saved))
}

const SKEW: Duration = Duration::from_secs(2);

/// [`save`] for a run that found no file at `absent`: one that is older came
/// back with its drive, and stays. So does one that cannot be read (a start
/// that was not to restore has not looked at it), which is told. Blocking.
pub fn save_unless_back(
    dir: &Path,
    saved: &Saved,
    absent: Option<std::time::SystemTime>,
) -> Result<(), String> {
    let modified = || file(dir).metadata().ok()?.modified().ok();
    // (the time of a file is up to 2 s behind the clock)
    let since = |m| absent.is_some_and(|then| then.duration_since(m).is_ok_and(|d| d > SKEW));
    if modified().is_some_and(since) {
        return Ok(());
    }
    if find(dir).unread {
        return Err(crate::tr!(
            "읽을 수 없거나 더 새로운 hdir의 {FILE}이라 그대로 둠",
            "{FILE} cannot be read or is from a newer hdir, and is kept"
        ));
    }
    save(dir, saved)
}

/// Run `job` on a thread and wait at most `max` for it.
pub fn save_within(
    max: Duration,
    job: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("hdir-restore-save".into())
        .spawn(move || {
            let _ = tx.send(job());
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(max)
        .map_err(|_| crate::tr!("시간 안에 저장하지 못함", "could not be saved in time"))?
}

/// What a panel shows, for saving its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Showing {
    /// A local folder: its path and the name under the cursor are kept.
    Folder,
    /// A server: the last local folder of the panel (if it had one).
    Remote { last_local: Option<PathBuf> },
    /// An archive: the folder that holds the file, the cursor on the file.
    Archive { file: PathBuf },
    /// Found files: the folder that was searched.
    List,
    /// The trash view: the folder under it.
    Trash,
}

/// The place to save for a panel, or `None` when it has none.
pub fn place_of(showing: &Showing, cwd: &Path, name: Option<&OsStr>) -> Option<Place> {
    match showing {
        Showing::Folder => Some(Place {
            dir: cwd.to_path_buf(),
            // the `..` row is not a name to go back to
            name: name
                .filter(|n| !n.is_empty() && *n != OsStr::new(".."))
                .map(OsStr::to_os_string),
        }),
        Showing::Remote { last_local } => last_local.clone().map(|dir| Place { dir, name: None }),
        Showing::Archive { file } => {
            let dir = file.parent().filter(|d| !d.as_os_str().is_empty())?;
            Some(Place {
                dir: dir.to_path_buf(),
                name: file.file_name().map(OsStr::to_os_string),
            })
        }
        Showing::List | Showing::Trash => Some(Place {
            dir: cwd.to_path_buf(),
            name: None,
        }),
    }
}

/// A panel whose saved place was not reached keeps that place in the file
/// (the run may be over before the answer, or the drive may only be away
/// for now) until the user moves the panel; otherwise `current` is saved.
/// `cwd`: where the panel is or is going; `pending`: the place still waited
/// for and the folder the panel was in when that began.
pub fn keep_unreached(
    current: Option<Place>,
    cwd: &Path,
    pending: Option<(&Place, &Path)>,
    held: Option<&Held>,
) -> Option<Place> {
    if let Some((p, from)) = pending
        && from == cwd
    {
        return Some(p.clone());
    }
    match held {
        Some(h) if h.cwd == cwd => Some(h.place.clone()),
        _ => current,
    }
}

/// What the program that started this run asked for.
#[derive(Debug, Clone, Copy)]
pub struct Run {
    pub program: Program,
    /// A folder was given on the command line.
    pub arg_given: bool,
}

impl Run {
    /// Whether the left panel stays on the start folder: one given on the
    /// command line, or the shell's current folder in a terminal.
    pub fn keeps_start(&self) -> bool {
        self.arg_given || self.program == Program::Terminal
    }
}

/// A saved place that was not reached and is kept in the file while the
/// panel is still where it was left.
#[derive(Debug, Clone)]
pub struct Held {
    pub place: Place,
    /// The panel's folder when the place was given up.
    pub cwd: PathBuf,
}

/// What `App` keeps between start and end of the run.
pub struct Session {
    /// `None` (tests, and any `App` that was not made by [`crate::startup`]):
    /// nothing is restored and nothing is saved.
    pub run: Option<Run>,
    pub pending: Option<Pending>,
    /// Each panel's folder when the places were asked for: a panel that is
    /// elsewhere by the time of the answer was moved by the user, and stays.
    pub from: [Option<PathBuf>; 2],
    pub held: [Option<Held>; 2],
    /// The folder each panel was taken back to, while it is there: that was
    /// not the user's visit.
    pub landed: [Option<PathBuf>; 2],
    /// How the window was, and is: a terminal run only hands it on.
    pub window: Option<Window>,
    /// The place of the process that restarted into this one: taken instead
    /// of the saved file's.
    pub handed: Option<Saved>,
    /// How long a saved folder may take.
    pub wait: Duration,
    /// Where a failed save is noted for the next start (the window has no
    /// other place to say it). Outside the config folder, which may be what
    /// failed. `None`: not noted.
    pub report: Option<PathBuf>,
}

impl Default for Session {
    fn default() -> Self {
        Session {
            run: None,
            pending: None,
            from: [None, None],
            held: [None, None],
            landed: [None, None],
            window: None,
            handed: None,
            wait: FIND_WAIT,
            report: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn abs(rel: &str) -> PathBuf {
        std::env::temp_dir().join(rel)
    }

    fn place(dir: PathBuf, name: Option<&str>) -> Place {
        Place {
            dir,
            name: name.map(OsString::from),
        }
    }

    fn saved(a: Option<Place>, b: Option<Place>, active: usize) -> Saved {
        Saved {
            active,
            panels: [a, b],
            window: None,
        }
    }

    const WINDOW: Window = Window {
        font: 24,
        cols: 130,
        rows: 40,
        maximized: true,
    };

    #[test]
    fn the_window_is_kept_beside_the_folders() {
        let mut s = saved(Some(place(std::env::temp_dir(), None)), None, 0);
        round_trip(&s);
        s.window = Some(WINDOW);
        round_trip(&s);
    }

    #[test]
    fn any_window_there_was_can_be_read_again() {
        for (cols, rows) in [(0, 0), (90, 25), (u16::MAX, u16::MAX)] {
            let mut s = saved(Some(place(std::env::temp_dir(), None)), None, 0);
            s.window = Some(Window::sized(20, cols, rows));
            round_trip(&s);
        }
    }

    /// Nor is a window made that nobody can use.
    #[test]
    fn a_wrong_window_does_not_cost_the_folders() {
        let folders = saved(Some(place(std::env::temp_dir(), None)), None, 0);
        let good = "font = 24\ncols = 130\nrows = 40";
        for (table, want) in [
            (format!("[window]\n{good}\nmaximized = true"), Some(WINDOW)),
            (
                format!("[window]\n{good}\nmaximized = 3\nlater = 1"),
                Some(Window {
                    maximized: false,
                    ..WINDOW
                }),
            ),
            (format!("[window]\n{}", good.replace("24", "4")), None),
            (format!("[window]\n{}", good.replace("24", "4000")), None),
            (format!("[window]\n{}", good.replace("130", "-1")), None),
            (format!("[window]\n{}", good.replace("130", "70000")), None),
            (format!("[window]\n{}", good.replace("40", "\"40\"")), None),
            (format!("[window]\n{}", good.replace("rows", "row")), None),
            ("[[window]]\nfont = 24".into(), None),
        ] {
            let d = decode(&format!("{}\n{table}\n", encode(&folders)));
            let want = Saved {
                window: want,
                ..folders.clone()
            };
            assert_eq!(d, Some(want), "{table}");
        }
    }

    #[test]
    fn setting_gui_true_false_and_the_default() {
        assert_eq!(resolve_setting(None), Ok(Mode::Gui));
        let s = |v: &str| toml::from_str::<toml::Table>(&format!("restore = {v}\n")).unwrap();
        assert_eq!(resolve_setting(s("\"gui\"").get("restore")), Ok(Mode::Gui));
        assert_eq!(resolve_setting(s("true").get("restore")), Ok(Mode::All));
        assert_eq!(resolve_setting(s("false").get("restore")), Ok(Mode::Off));
        for bad in ["\"yes\"", "\"GUI\"", "1", "[]", "\"true\""] {
            let w = resolve_setting(s(bad).get("restore")).unwrap_err();
            assert!(w.contains("restore"), "{bad}: {w}");
        }
    }

    #[test]
    fn each_mode_applies_to_the_programs_it_names() {
        use Program::*;
        assert!(Mode::Gui.applies(Gui));
        assert!(!Mode::Gui.applies(Terminal));
        assert!(Mode::All.applies(Gui) && Mode::All.applies(Terminal));
        assert!(!Mode::Off.applies(Gui) && !Mode::Off.applies(Terminal));
    }

    fn round_trip(s: &Saved) {
        let text = encode(s);
        assert_eq!(decode(&text).as_ref(), Some(s), "{text}");
    }

    #[test]
    fn a_saved_place_round_trips_with_odd_names() {
        for name in [
            "plain",
            "한글 폴더",
            "it's \"quoted\"",
            "back\\slash",
            "line\nbreak",
            "tab\there",
            "ends with dot.",
            "ends with space ",
            "[table]\n= x",
        ] {
            round_trip(&saved(
                Some(place(abs(name), Some(name))),
                Some(place(abs("b"), None)),
                1,
            ));
        }
        // the active panel is kept, and a missing panel stays missing
        round_trip(&saved(None, Some(place(abs("only right"), None)), 1));
    }

    #[cfg(windows)]
    #[test]
    fn a_verbatim_windows_path_round_trips() {
        let dir = PathBuf::from(r"\\?\C:\Users\x\trailing. ");
        round_trip(&saved(Some(place(dir, Some("last. "))), None, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_round_trips() {
        use std::os::unix::ffi::OsStringExt;
        let dir = PathBuf::from(OsString::from_vec(b"/tmp/\xff\xfe-dir".to_vec()));
        let name = OsString::from_vec(b"na\xffme".to_vec());
        let text = encode(&saved(
            Some(Place {
                dir: dir.clone(),
                name: Some(name.clone()),
            }),
            None,
            0,
        ));
        let back = decode(&text).unwrap();
        assert_eq!(back.panels[0].as_ref().unwrap().dir, dir);
        assert_eq!(back.panels[0].as_ref().unwrap().name, Some(name));
    }

    #[test]
    fn damaged_newer_or_empty_text_is_ignored() {
        let good = encode(&saved(Some(place(abs("a"), None)), None, 0));
        assert!(decode(&good).is_some());
        for bad in [
            "",
            "not toml = = =",
            "version = 1\n[left]\ndir = 5\n",
            "version = 99\n[left]\ndir = \"/a\"\n",
            "[left]\ndir = \"/a\"\n",
            "version = \"1\"\n",
            "version = 1\n",
        ] {
            assert_eq!(decode(bad), None, "{bad:?}");
        }
        // a relative or empty folder, or odd hex, drops that panel only
        let t = format!(
            "version = 1\n[left]\ndir = \"rel/x\"\n[right]\ndir = {}\n",
            toml::Value::String(abs("r").to_str().unwrap().into())
        );
        let d = decode(&t).unwrap();
        assert_eq!(d.panels[0], None);
        assert_eq!(d.panels[1], Some(place(abs("r"), None)));
        let t = "version = 1\n[left]\ndir_hex = \"abc\"\n";
        assert_eq!(decode(t), None);
        // an active that is not 0 or 1 means the left panel
        let t = format!("version = 1\nactive = 7\n[left]\ndir = {}\n", {
            toml::Value::String(abs("r").to_str().unwrap().into())
        });
        assert_eq!(decode(&t).unwrap().active, 0);
    }

    #[test]
    fn the_plan_follows_the_saved_places_unless_a_folder_was_given() {
        let s = saved(
            Some(place(abs("l"), Some("x"))),
            Some(place(abs("r"), None)),
            1,
        );
        let p = plan(&s, false);
        assert_eq!(p.active, 1);
        assert_eq!(p.places, s.panels);
        // a folder on the command line is the left panel, and the active one
        let p = plan(&s, true);
        assert_eq!(p.active, 0);
        assert_eq!(p.places, [None, Some(place(abs("r"), None))]);
    }

    #[test]
    fn candidates_walk_up_and_nearest_takes_the_first_that_exists() {
        let dir = abs("a").join("b").join("c");
        let c = candidates(&dir);
        assert_eq!(c[0], dir);
        assert_eq!(c[1], abs("a").join("b"));
        assert!(c.iter().all(|p| !p.as_os_str().is_empty()));
        let exists = |p: &Path| p == abs("a");
        assert_eq!(nearest(&dir, &exists), Some(abs("a")));
        assert_eq!(nearest(&dir, &|_| false), None);
        assert_eq!(nearest(&dir, &|_| true), Some(dir));
    }

    fn wait_for(p: &mut Pending, now: Instant, n: usize) -> Vec<Outcome> {
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(30);
        while got.len() < n && Instant::now() < end {
            got.extend(p.poll(now));
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    #[test]
    fn pending_finds_the_folder_its_parent_or_nothing() {
        let t = tempfile::tempdir().unwrap();
        let there = t.path().to_path_buf();
        let there2 = there.clone();
        let check: Check = Arc::new(move |p| p.starts_with(&there2) && p.exists());
        let places = [
            Some(place(there.join("gone").join("deeper"), Some("n"))),
            Some(place(abs("outside-the-temp-dir").join("x"), None)),
        ];
        let now = Instant::now();
        let mut p = Pending::start(&places, check, now, Duration::from_secs(60));
        assert!(p.waiting_for(0).is_some());
        let mut got = wait_for(&mut p, now, 2);
        got.sort_by_key(|o| o.panel);
        assert_eq!(got[0].kind, Kind::Parent(there.clone()));
        assert_eq!(got[1].kind, Kind::Missing);
        assert!(p.is_done());
        assert!(p.waiting_for(0).is_none());

        // the folder itself: Exact, name kept
        let sub = there.join("한글 dir");
        std::fs::create_dir(&sub).unwrap();
        let check: Check = Arc::new(|p| p.exists());
        let places = [Some(place(sub.clone(), Some("f"))), None];
        let mut p = Pending::start(&places, check, now, Duration::from_secs(60));
        let got = wait_for(&mut p, now, 1);
        assert_eq!(got[0].kind, Kind::Exact);
        assert_eq!(got[0].wanted, place(sub, Some("f")));
    }

    #[test]
    fn a_folder_that_never_answers_times_out_without_blocking() {
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = std::sync::Mutex::new(hold);
        let check: Check = Arc::new(move |_| {
            let _ = hold.lock().unwrap().recv();
            true
        });
        let places = [Some(place(abs("dead-drive"), None)), None];
        let now = Instant::now();
        let mut p = Pending::start(&places, check, now, Duration::from_secs(3));
        // not yet due: nothing, and the call returns at once
        assert!(p.poll(now).is_empty());
        assert!(!p.is_done());
        let out = p.poll(now + Duration::from_secs(4));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, Kind::TimedOut);
        assert!(p.is_done());
        // the late answer is dropped
        drop(release);
        std::thread::sleep(Duration::from_millis(30));
        assert!(p.poll(now + Duration::from_secs(5)).is_empty());
    }

    #[test]
    fn save_and_load_use_the_given_folder_only() {
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("not yet there");
        assert_eq!(load(&cfg), None);
        let s = saved(Some(place(abs("한글 'q'"), Some("n\"m"))), None, 0);
        save(&cfg, &s).unwrap();
        assert!(file(&cfg).exists());
        assert_eq!(load(&cfg), Some(s));
        // the last save wins, and no temporary file stays behind
        let s2 = saved(None, Some(place(abs("second"), None)), 1);
        save(&cfg, &s2).unwrap();
        assert_eq!(load(&cfg), Some(s2));
        let names: Vec<_> = std::fs::read_dir(&cfg)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![OsString::from(FILE)]);
    }

    #[test]
    fn a_damaged_or_huge_file_loads_as_nothing() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(file(t.path()), "\u{0}\u{1} garbage").unwrap();
        assert_eq!(load(t.path()), None);
        std::fs::write(file(t.path()), vec![b'#'; 200_000]).unwrap();
        assert_eq!(load(t.path()), None);
        std::fs::write(file(t.path()), [0xffu8, 0xfe, 0x00]).unwrap();
        assert_eq!(load(t.path()), None);
    }

    #[test]
    fn save_fails_when_the_folder_cannot_be_made() {
        let t = tempfile::tempdir().unwrap();
        let blocker = t.path().join("a file");
        std::fs::write(&blocker, "x").unwrap();
        let s = saved(Some(place(abs("a"), None)), None, 0);
        assert!(save(&blocker.join("inside"), &s).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_at_the_place_of_the_file_does_not_hold_the_load() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let path = file(t.path());
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = channel();
        let dir = t.path().to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(load(&dir));
        });
        let got = rx.recv_timeout(Duration::from_secs(30));
        if got.is_err() {
            // let the stuck reader go before failing
            drop(std::fs::OpenOptions::new().write(true).open(&path));
        }
        assert_eq!(got.ok(), Some(None), "load waited for the FIFO");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_still_read() {
        let t = tempfile::tempdir().unwrap();
        let (real, cfg) = (t.path().join("real"), t.path().join("cfg"));
        std::fs::create_dir(&cfg).unwrap();
        let s = saved(Some(place(abs("a"), None)), None, 0);
        std::fs::write(&real, encode(&s)).unwrap();
        std::os::unix::fs::symlink(&real, file(&cfg)).unwrap();
        assert_eq!(load(&cfg), Some(s));
    }

    fn aged(path: &Path, age: Duration) {
        std::fs::write(path, "x").unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    }

    #[test]
    fn only_old_temporary_files_of_the_saved_place_are_removed() {
        let t = tempfile::tempdir().unwrap();
        let ours = || crate::fs_ops::temp_sibling(&file(t.path()));
        let (old, young) = (ours(), ours());
        let other = crate::fs_ops::temp_sibling(&t.path().join("favorites.toml"));
        aged(&old, STALE_AFTER * 2);
        aged(&young, Duration::from_secs(1));
        aged(&other, STALE_AFTER * 2);
        aged(&file(t.path()), STALE_AFTER * 2);
        sweep_stale(t.path(), std::time::SystemTime::now());
        assert!(!old.exists(), "an old leftover goes");
        assert!(young.exists(), "another window may be writing it");
        assert!(other.exists() && file(t.path()).exists());
        // a clock that is behind the file's: keep
        sweep_stale(t.path(), std::time::SystemTime::UNIX_EPOCH);
        assert!(young.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_saved_and_loaded() {
        use std::os::unix::ffi::OsStringExt;
        let t = tempfile::tempdir().unwrap();
        // only in the file's text: not every file system takes such a name
        let s = saved(
            Some(Place {
                dir: PathBuf::from(OsString::from_vec(b"/tmp/\xff\xfe-dir".to_vec())),
                name: Some(OsString::from_vec(b"na\xffme 'q'".to_vec())),
            }),
            None,
            0,
        );
        save(t.path(), &s).unwrap();
        assert_eq!(load(t.path()), Some(s));
    }

    #[test]
    fn a_save_given_up_on_leaves_a_note_that_its_late_success_takes_back() {
        let t = tempfile::tempdir().unwrap();
        let note = t.path().join("note");
        let (release, hold) = std::sync::mpsc::channel::<()>();
        // the note is written well within its limit on a loaded machine too
        let (save, total) = (Duration::from_millis(200), Duration::from_secs(20));
        let r = save_noted(Some(&note), save, total, move || {
            let _ = hold.recv();
            Ok(())
        });
        assert!(r.is_err() && note.exists(), "{r:?}");
        drop(release);
        let end = Instant::now() + Duration::from_secs(30);
        while note.exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!note.exists(), "it was saved after all");
    }

    #[cfg(unix)]
    #[test]
    fn a_stuck_save_and_a_stuck_note_share_one_wait() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let note = t.path().join("note");
        let c = std::ffi::CString::new(note.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let max = Duration::from_secs(2);
        let began = Instant::now();
        let r = save_reported(Some(&note), max, move || {
            let _ = hold.recv();
            Err("late".into())
        });
        let took = began.elapsed();
        // lets the stuck writer go (read and write: this open does not wait)
        let _fifo = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&note)
            .unwrap();
        drop(release);
        assert!(r.is_err());
        assert!(took < max + Duration::from_secs(1), "waited {took:?}");
    }

    #[test]
    fn a_note_cut_inside_a_letter_is_still_shown_once() {
        let t = tempfile::tempdir().unwrap();
        let note = t.path().join("note");
        let text = "저장 실패".as_bytes();
        std::fs::write(&note, &text[..text.len() - 1]).unwrap();
        let shown = take_report(&note);
        assert!(shown.is_some_and(|s| s.starts_with("저장 실")));
        assert!(!note.exists());
    }

    #[test]
    fn a_file_of_the_users_with_a_similar_name_is_not_swept() {
        let t = tempfile::tempdir().unwrap();
        let kept = [
            ".hdir-tmp-my-last-place.toml",
            ".hdir-tmp-12-last-place.toml",
            ".hdir-tmp-1-2-old-last-place.toml",
            ".hdir-tmp--2-last-place.toml",
            ".hdir-tmp-1--last-place.toml",
        ]
        .map(|n| t.path().join(n));
        for p in &kept {
            aged(p, STALE_AFTER * 2);
        }
        sweep_stale(t.path(), std::time::SystemTime::now());
        for p in &kept {
            assert!(p.exists(), "{p:?}");
        }
    }

    #[test]
    fn an_old_temporary_file_of_a_long_name_is_swept() {
        let t = tempfile::tempdir().unwrap();
        // 200 bytes each; the second is cut inside a letter on unix
        for long in ["x".repeat(200), format!("ab{}", "가".repeat(66))] {
            let left = crate::fs_ops::temp_sibling(&t.path().join(&long));
            aged(&left, STALE_AFTER * 2);
            sweep_folder(t.path(), &long, std::time::SystemTime::now());
            assert!(!left.exists(), "{left:?}");
        }
    }

    #[test]
    fn a_file_of_the_users_like_a_long_names_temporary_one_is_not_swept() {
        let t = tempfile::tempdir().unwrap();
        let long = "x".repeat(200);
        let kept = [
            format!(".hdir-tmp-1-2-{}", "x".repeat(99)),
            format!(".hdir-tmp-1-2-{}", "x".repeat(101)),
            format!(".hdir-tmp-my-2-{}", "x".repeat(100)),
            format!(".hdir-tmp-1-2-3-{}", "x".repeat(100)),
        ]
        .map(|n| t.path().join(n));
        for p in &kept {
            aged(p, STALE_AFTER * 2);
        }
        sweep_folder(t.path(), long, std::time::SystemTime::now());
        for p in &kept {
            assert!(p.exists(), "{p:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_leftover_beside_a_linked_file_with_a_long_name_is_swept() {
        let (cfg, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let real = other.path().join(format!("공백 '{}", "x".repeat(190)));
        std::fs::write(&real, "x").unwrap();
        std::os::unix::fs::symlink(&real, file(cfg.path())).unwrap();
        let left = crate::fs_ops::temp_sibling(&real);
        aged(&left, STALE_AFTER * 2);
        sweep_stale(cfg.path(), std::time::SystemTime::now());
        assert!(!left.exists(), "{left:?}");
        assert!(real.exists());
    }

    #[test]
    fn save_within_returns_the_result_or_gives_up() {
        assert_eq!(save_within(Duration::from_secs(5), || Ok(())), Ok(()));
        assert_eq!(
            save_within(Duration::from_secs(5), || Err("no".into())),
            Err("no".into())
        );
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let r = save_within(Duration::from_millis(50), move || {
            let _ = hold.recv();
            Ok(())
        });
        assert!(r.is_err(), "a stuck write is given up on");
        drop(release);
    }

    #[test]
    fn a_place_that_cannot_be_read_is_not_an_absent_one() {
        let t = tempfile::tempdir().unwrap();
        let found = || {
            let f = find(t.path());
            (f.saved.is_some(), f.unread, f.absent)
        };
        assert_eq!(found(), (false, false, true));
        let here = Some(Place {
            dir: t.path().to_path_buf(),
            name: None,
        });
        let saved = Saved {
            panels: [here.clone(), here],
            active: 0,
            window: None,
        };
        save(t.path(), &saved).unwrap();
        assert_eq!(found(), (true, false, false));
        // damaged: the next save may replace it
        std::fs::write(file(t.path()), "version = ").unwrap();
        assert_eq!(found(), (false, false, false));
        // from a newer hdir, whatever else is in it
        std::fs::write(file(t.path()), "version = 99\nleft = 3\n").unwrap();
        assert_eq!(found(), (false, true, false));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::remove_file(file(t.path())).unwrap();
            save(t.path(), &saved).unwrap();
            let none = std::fs::Permissions::from_mode(0o000);
            std::fs::set_permissions(file(t.path()), none).unwrap();
            assert_eq!(found(), (false, true, false));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_note_is_not_read_through_a_link() {
        let t = tempfile::tempdir().unwrap();
        let (note, other) = (t.path().join("note"), t.path().join("other"));
        std::fs::write(&other, "theirs").unwrap();
        std::os::unix::fs::symlink(&other, &note).unwrap();
        assert_eq!(take_report(&note), None);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "theirs");
        write_note(&note, "mine").unwrap();
        assert_eq!(take_report(&note).as_deref(), Some("mine"));
        assert_eq!(take_report(&note), None, "once");
    }

    #[cfg(unix)]
    #[test]
    fn a_note_does_not_go_where_a_link_leads() {
        let t = tempfile::tempdir().unwrap();
        let (note, other) = (t.path().join("cache/note"), t.path().join("other"));
        write_note(&note, "one").unwrap();
        std::fs::write(&other, "theirs").unwrap();
        std::fs::remove_file(&note).unwrap();
        std::os::unix::fs::symlink(&other, &note).unwrap();
        for text in ["two", "three"] {
            write_note(&note, text).unwrap();
            assert_eq!(std::fs::read_to_string(&note).unwrap(), text);
        }
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "theirs");
    }

    #[test]
    fn a_place_that_came_back_with_its_drive_stays() {
        let t = tempfile::tempdir().unwrap();
        let place = |name: &str| Saved {
            panels: [
                Some(Place {
                    dir: t.path().join(name),
                    name: None,
                }),
                None,
            ],
            active: 0,
            window: None,
        };
        let now = std::time::SystemTime::now();
        let hour = Duration::from_secs(3600);
        save(t.path(), &place("theirs")).unwrap();
        // older than the start that did not find it
        save_unless_back(t.path(), &place("mine"), Some(now + hour)).unwrap();
        assert_eq!(load(t.path()), Some(place("theirs")));
        // saved by another window meanwhile: the last one wins
        save_unless_back(t.path(), &place("mine"), Some(now - hour)).unwrap();
        assert_eq!(load(t.path()), Some(place("mine")));
        // its time is a little behind the clock
        let then = file(t.path()).metadata().unwrap().modified().unwrap();
        let start = Some(then + Duration::from_millis(20));
        save_unless_back(t.path(), &place("mine too"), start).unwrap();
        assert_eq!(load(t.path()), Some(place("mine too")));
        // it was there at the start
        save_unless_back(t.path(), &place("again"), None).unwrap();
        assert_eq!(load(t.path()), Some(place("again")));
        // nobody looked at it at the start: a newer hdir's stays too
        let newer = "version = 99\n";
        std::fs::write(file(t.path()), newer).unwrap();
        save_unless_back(t.path(), &place("mine"), None).unwrap_err();
        assert_eq!(std::fs::read_to_string(file(t.path())).unwrap(), newer);
        std::fs::remove_file(file(t.path())).unwrap();
        save_unless_back(t.path(), &place("mine"), Some(now + hour)).unwrap();
        assert_eq!(load(t.path()), Some(place("mine")), "none there");
    }

    #[test]
    fn every_kind_of_panel_has_its_place_to_save() {
        let cwd = abs("here");
        let n = OsString::from("cur");
        let f = |s: Showing| place_of(&s, &cwd, Some(&n));
        assert_eq!(f(Showing::Folder), Some(place(cwd.clone(), Some("cur"))));
        // the server's own path is not a local folder: the last local one
        assert_eq!(
            f(Showing::Remote {
                last_local: Some(abs("local"))
            }),
            Some(place(abs("local"), None))
        );
        assert_eq!(f(Showing::Remote { last_local: None }), None);
        // an archive: the folder that holds it, the cursor on it
        assert_eq!(
            f(Showing::Archive {
                file: abs("dir").join("a b.zip")
            }),
            Some(place(abs("dir"), Some("a b.zip")))
        );
        // found files and the trash view: the folder, not what the cursor is on
        assert_eq!(f(Showing::List), Some(place(cwd.clone(), None)));
        assert_eq!(f(Showing::Trash), Some(place(cwd.clone(), None)));
        // the `..` row is not a name to go back to
        assert_eq!(
            place_of(&Showing::Folder, &cwd, Some(OsStr::new(".."))),
            Some(place(cwd, None))
        );
    }

    #[test]
    fn an_unreached_place_is_kept_until_the_panel_moves() {
        let cwd = abs("start");
        let cur = Some(place(cwd.clone(), Some("c")));
        let saved_place = place(abs("far"), Some("n"));
        let held = Held {
            place: saved_place.clone(),
            cwd: cwd.clone(),
        };
        // still waiting for the answer: the saved place stays
        assert_eq!(
            keep_unreached(cur.clone(), &cwd, Some((&saved_place, &cwd)), None),
            Some(saved_place.clone())
        );
        // given up and the panel never moved: it stays
        assert_eq!(
            keep_unreached(cur.clone(), &cwd, None, Some(&held)),
            Some(saved_place)
        );
        // the user went elsewhere: where they are is the place
        let moved = Some(place(abs("elsewhere"), None));
        assert_eq!(
            keep_unreached(moved.clone(), &abs("elsewhere"), None, Some(&held)),
            moved
        );
        assert_eq!(keep_unreached(cur.clone(), &cwd, None, None), cur);
    }

    #[cfg(windows)]
    #[test]
    fn a_name_with_an_unpaired_surrogate_round_trips() {
        use std::os::windows::ffi::OsStringExt;
        let odd = OsString::from_wide(&[0x61, 0xD800, 0x62]);
        let dir = abs("x").join(&odd);
        round_trip(&saved(
            Some(Place {
                dir,
                name: Some(odd),
            }),
            None,
            0,
        ));
    }

    mod with_app {
        use super::aged;
        use super::*;
        use crate::app::App;

        struct Tree {
            _t: tempfile::TempDir,
            start: PathBuf,
            a: PathBuf,
            b: PathBuf,
            cfg: PathBuf,
        }

        fn tree() -> Tree {
            let t = tempfile::tempdir().unwrap();
            // the panels hold the real path (macOS: /var is /private/var)
            let root = if cfg!(windows) {
                t.path().to_path_buf()
            } else {
                t.path().canonicalize().unwrap()
            };
            let (start, a, b, cfg) = (
                root.join("start"),
                root.join("한글 a"),
                root.join("b 'q'"),
                root.join("cfg"),
            );
            for d in [&start, &a, &b, &cfg] {
                std::fs::create_dir(d).unwrap();
            }
            for n in ["x.txt", "y z.txt"] {
                std::fs::write(a.join(n), "1").unwrap();
            }
            Tree {
                _t: t,
                start,
                a,
                b,
                cfg,
            }
        }

        fn write_saved(cfg: &Path, s: &Saved) {
            save(cfg, s).unwrap();
        }

        fn app_on(t: &Tree, program: Program, arg_given: bool, setting: &str) -> App {
            std::fs::write(t.cfg.join("config.toml"), setting).unwrap();
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(program, arg_given);
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            app
        }

        fn settle(app: &mut App) {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                app.tick();
                let idle =
                    app.restore.pending.is_none() && app.panels.iter().all(|p| p.loading.is_none());
                if idle || Instant::now() > end {
                    break;
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            assert!(app.restore.pending.is_none(), "the restore ended");
        }

        fn here(app: &App, i: usize, dir: &Path) -> bool {
            crate::platform::same_dir(&app.panels[i].cwd, dir)
        }

        fn two_places(t: &Tree, active: usize) -> Saved {
            saved(
                Some(place(t.a.clone(), Some("y z.txt"))),
                Some(place(t.b.clone(), None)),
                active,
            )
        }

        #[test]
        fn the_gui_goes_back_to_both_panels_the_cursor_and_the_active_one() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 1));
            let mut app = app_on(&t, Program::Gui, false, "");
            assert!(
                here(&app, 0, &t.start),
                "the window shows the start folder at once"
            );
            settle(&mut app);
            assert!(here(&app, 0, &t.a) && here(&app, 1, &t.b));
            assert_eq!(app.active, 1);
            assert_eq!(
                app.panels[0].current().map(|e| e.os_name.clone()),
                Some(OsString::from("y z.txt"))
            );
        }

        #[test]
        fn each_setting_value_for_each_program() {
            for (setting, program, restores) in [
                ("", Program::Gui, true),
                ("", Program::Terminal, false),
                ("restore = \"gui\"\n", Program::Terminal, false),
                ("restore = true\n", Program::Gui, true),
                ("restore = false\n", Program::Gui, false),
                ("restore = false\n", Program::Terminal, false),
                ("restore = 5\n", Program::Gui, true),
                ("restore = 5\n", Program::Terminal, false),
            ] {
                let t = tree();
                write_saved(&t.cfg, &two_places(&t, 0));
                let mut app = app_on(&t, program, false, setting);
                settle(&mut app);
                assert_eq!(here(&app, 0, &t.a), restores, "{setting:?} {program:?}");
                assert_eq!(
                    app.place_to_save().is_some(),
                    restores,
                    "saves exactly when it restores: {setting:?} {program:?}"
                );
            }
        }

        /// A terminal run starts where the shell is, like any command; only
        /// the right panel goes back (the user's decision).
        #[test]
        fn a_terminal_run_keeps_the_shells_folder_on_the_left() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 1));
            let mut app = app_on(&t, Program::Terminal, false, "restore = true\n");
            settle(&mut app);
            assert!(here(&app, 0, &t.start), "the shell's folder");
            assert_eq!(app.active, 0);
            assert!(here(&app, 1, &t.b));
            assert!(app.place_to_save().is_some());
        }

        #[test]
        fn a_folder_on_the_command_line_wins_for_the_left_panel() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 1));
            let mut app = app_on(&t, Program::Gui, true, "");
            settle(&mut app);
            assert!(here(&app, 0, &t.start), "the given folder stays");
            assert!(here(&app, 1, &t.b), "the right panel still goes back");
            assert_eq!(app.active, 0, "the given folder's panel is the active one");
        }

        /// A terminal run has no window, and does not lose what it was.
        #[test]
        fn the_window_is_saved_as_it_is_and_handed_on_by_the_terminal() {
            for program in [Program::Gui, Program::Terminal] {
                let t = tree();
                let mut saved = two_places(&t, 0);
                saved.window = Some(WINDOW);
                write_saved(&t.cfg, &saved);
                let mut app = app_on(&t, program, false, "restore = true\n");
                assert_eq!(app.restore.window, Some(WINDOW), "known at once");
                let kept = |a: &App| a.place_to_save().unwrap().1.window;
                assert_eq!(kept(&app), Some(WINDOW));
                let now = Window { cols: 90, ..WINDOW };
                app.restore.window = Some(now);
                assert_eq!(kept(&app), Some(now));
            }
            let t = tree();
            let mut saved = two_places(&t, 0);
            saved.window = Some(WINDOW);
            write_saved(&t.cfg, &saved);
            let app = app_on(&t, Program::Gui, false, "restore = false\n");
            assert_eq!(app.restore.window, None);
        }

        #[test]
        fn a_gone_folder_goes_to_the_nearest_parent_without_the_cursor_name() {
            let t = tree();
            let gone = t.a.join("no").join("deeper");
            write_saved(&t.cfg, &saved(Some(place(gone, Some("y z.txt"))), None, 0));
            let mut app = app_on(&t, Program::Gui, false, "");
            settle(&mut app);
            assert!(here(&app, 0, &t.a));
            assert_eq!(app.panels[0].cursor, 0, "no name carried to the parent");
            let status = app.status.clone().unwrap_or_default();
            assert!(!status.is_empty(), "the move up is told");
        }

        #[test]
        fn nothing_left_of_the_path_keeps_the_start_folder_and_says_so() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 0));
            std::fs::write(t.cfg.join("config.toml"), "").unwrap();
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.place_check = Arc::new(|_| false);
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            settle(&mut app);
            assert!(here(&app, 0, &t.start) && here(&app, 1, &t.start));
            assert!(app.status.is_some());
            // the place is still what the file says: the drive may be back next time
            let (_, kept) = app.place_to_save().unwrap();
            assert_eq!(kept.panels, two_places(&t, 0).panels);
        }

        #[test]
        fn a_cursor_name_that_is_gone_is_silent() {
            let t = tree();
            write_saved(
                &t.cfg,
                &saved(Some(place(t.a.clone(), Some("deleted.txt"))), None, 0),
            );
            let mut app = app_on(&t, Program::Gui, false, "");
            settle(&mut app);
            assert!(here(&app, 0, &t.a));
            assert_eq!(app.panels[0].cursor, 0);
            assert_eq!(app.status, None);
        }

        #[test]
        fn a_folder_that_never_answers_does_not_hold_the_start() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 1));
            std::fs::write(t.cfg.join("config.toml"), "").unwrap();
            let (release, hold) = std::sync::mpsc::channel::<()>();
            let hold = std::sync::Mutex::new(hold);
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.place_check = Arc::new(move |_| {
                let _ = hold.lock().unwrap().recv();
                true
            });
            app.restore.wait = Duration::from_millis(40);
            let began = Instant::now();
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            assert!(
                began.elapsed() < Duration::from_secs(2),
                "configure did not wait"
            );
            // before the deadline: still waiting, and the saved place is what a quit would keep
            assert!(app.restore.pending.is_some());
            let (_, kept) = app.place_to_save().unwrap();
            assert_eq!(kept, two_places(&t, 1));
            std::thread::sleep(Duration::from_millis(60));
            settle(&mut app);
            assert!(here(&app, 0, &t.start), "the start folder stays");
            assert!(app.status.is_some(), "and it says why");
            let (_, kept) = app.place_to_save().unwrap();
            assert_eq!(
                kept.panels,
                two_places(&t, 1).panels,
                "still kept after giving up"
            );
            // the user moves on: now the place is where they are
            app.panels[0].cwd = t.b.clone();
            let (_, now) = app.place_to_save().unwrap();
            assert_eq!(now.panels[0].as_ref().unwrap().dir, t.b);
            drop(release);
        }

        #[test]
        fn a_panel_the_user_moved_before_the_answer_stays_put() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 0));
            std::fs::write(t.cfg.join("config.toml"), "").unwrap();
            let (release, hold) = std::sync::mpsc::channel::<()>();
            let hold = std::sync::Mutex::new(hold);
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.place_check = Arc::new(move |_| {
                let _ = hold.lock().unwrap().recv();
                true
            });
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            // the user goes to b in the left panel before the answer
            app.panels[0].cwd = t.b.clone();
            drop(release);
            settle(&mut app);
            assert!(here(&app, 0, &t.b), "not taken back to a");
        }

        /// An app whose saved folders answer only once the sender is dropped.
        fn held_app(t: &Tree) -> (App, std::sync::mpsc::Sender<()>) {
            write_saved(&t.cfg, &two_places(t, 0));
            std::fs::write(t.cfg.join("config.toml"), "").unwrap();
            let (release, hold) = std::sync::mpsc::channel::<()>();
            let hold = std::sync::Mutex::new(hold);
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.place_check = Arc::new(move |_| {
                let _ = hold.lock().unwrap().recv();
                true
            });
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            (app, release)
        }

        /// Quitting before the answer keeps the saved place, but not for a
        /// panel the user has moved (or is moving) by then.
        #[test]
        fn a_panel_moved_before_the_answer_saves_where_it_is() {
            let t = tree();
            let (mut app, _release) = held_app(&t);
            app.panels[0].cwd = t.cfg.clone();
            let _ = app.panels[1].begin_change_dir(
                9_999_999,
                t.cfg.clone(),
                None,
                crate::panel::LoadKind::Enter,
            );
            let (_, s) = app.place_to_save().unwrap();
            for p in &s.panels {
                let dir = &p.as_ref().unwrap().dir;
                assert!(crate::platform::same_dir(dir, &t.cfg), "{dir:?}");
            }
            // nobody moved: what was saved stays
            let (app, _release) = held_app(&t);
            let (_, s) = app.place_to_save().unwrap();
            assert_eq!(s.panels[0].as_ref().unwrap().dir, t.a);
        }

        /// Away and back to the start folder: that is a choice too.
        #[test]
        fn a_given_up_place_is_forgotten_once_the_panel_moves() {
            let t = tree();
            let mut far = two_places(&t, 0);
            let gone = t.start.join("never");
            far.panels[0] = Some(place(gone.clone(), None));
            write_saved(&t.cfg, &far);
            std::fs::write(t.cfg.join("config.toml"), "").unwrap();
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.place_check = Arc::new(|_| false);
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            settle(&mut app);
            let start = app.panels[0].cwd.clone();
            let saved_left = |app: &App| app.place_to_save().unwrap().1.panels[0].clone().unwrap();
            assert_eq!(saved_left(&app).dir, gone, "kept while it stays");
            app.panels[0].cwd = t.b.clone();
            app.tick();
            app.panels[0].cwd = start.clone();
            app.tick();
            assert_eq!(saved_left(&app).dir, start);
        }

        /// Going back by itself is not a visit; going there again is.
        #[test]
        fn the_way_back_does_not_count_as_a_visit() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 0));
            let mut app = app_on(&t, Program::Gui, false, "");
            // only this test reads it
            static SECS: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1_797_000_000);
            app.clock = || {
                let now = SECS.load(std::sync::atomic::Ordering::SeqCst);
                std::time::UNIX_EPOCH + Duration::from_secs(now)
            };
            settle(&mut app);
            assert!(here(&app, 0, &t.a) && here(&app, 1, &t.b));
            let stay = |app: &mut App| {
                app.tick();
                SECS.fetch_add(60, std::sync::atomic::Ordering::SeqCst);
                app.tick();
            };
            let known = |app: &App, dir: &Path| {
                let d = crate::platform::shown_path(dir);
                (
                    app.visits.entries().iter().any(|e| e.path == d),
                    app.history.paths().contains(&d),
                )
            };
            stay(&mut app);
            app.finish_visits();
            assert_eq!(known(&app, &t.a), (false, false));
            assert_eq!(known(&app, &t.b), (false, false));
            // the user leaves and comes back: that counts
            let back = app.panels[0].cwd.clone();
            app.panels[0].cwd = t.cfg.clone();
            stay(&mut app);
            app.panels[0].cwd = back;
            stay(&mut app);
            assert_eq!(known(&app, &t.a), (true, true));
        }

        /// The panel reading its own folder again is not the user moving it.
        #[test]
        fn a_reload_under_way_does_not_cancel_the_way_back() {
            let t = tree();
            let (mut app, release) = held_app(&t);
            let start = app.panels[0].cwd.clone();
            // an id nobody answers: it stays under way
            let _ = app.panels[0].begin_change_dir(
                9_999_999,
                start,
                None,
                crate::panel::LoadKind::Reload,
            );
            drop(release);
            settle(&mut app);
            assert!(here(&app, 0, &t.a) && here(&app, 1, &t.b));
        }

        /// The folder does not change under an open question or command line:
        /// the answer is used when it closes.
        #[test]
        fn an_open_command_line_is_waited_for() {
            let t = tree();
            let (mut app, release) = held_app(&t);
            app.cmdline = Some(Default::default());
            drop(release);
            std::thread::sleep(Duration::from_millis(50));
            for _ in 0..5 {
                app.tick();
            }
            assert!(app.restore.pending.is_some(), "not taken yet");
            assert!(here(&app, 0, &t.start) && here(&app, 1, &t.start));
            app.cmdline = None;
            settle(&mut app);
            assert!(here(&app, 0, &t.a) && here(&app, 1, &t.b));
        }

        #[test]
        fn a_panel_where_something_was_selected_stays_put() {
            let t = tree();
            std::fs::write(t.start.join("f"), "1").unwrap();
            let (mut app, release) = held_app(&t);
            app.panels[0].selected.insert(OsString::from("f"));
            drop(release);
            settle(&mut app);
            assert!(here(&app, 0, &t.start) && here(&app, 1, &t.b));
        }

        #[test]
        fn without_a_config_folder_nothing_is_read_or_saved() {
            let t = tree();
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.configure(None, Some("truecolor"));
            assert!(app.restore.pending.is_none());
            assert!(app.place_to_save().is_none());
        }

        #[test]
        fn a_start_removes_an_old_temporary_file() {
            let t = tree();
            let left = crate::fs_ops::temp_sibling(&file(&t.cfg));
            aged(&left, STALE_AFTER * 2);
            let _app = app_on(&t, Program::Gui, false, "");
            let end = Instant::now() + Duration::from_secs(30);
            while left.exists() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!left.exists(), "the leftover stayed");
        }

        #[test]
        fn the_note_of_a_failed_save_stays_through_the_way_back() {
            let t = tree();
            write_saved(&t.cfg, &two_places(&t, 1));
            let note = t.cfg.join("note");
            std::fs::write(&note, "이유").unwrap();
            let mut app = App::new(t.start.clone(), t.start.clone());
            app.want_restore(Program::Gui, false);
            app.restore.report = Some(note);
            app.configure(Some(t.cfg.clone()), Some("truecolor"));
            settle(&mut app);
            assert!(here(&app, 0, &t.a));
            assert!(
                app.status.as_deref().is_some_and(|s| s.contains("이유")),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn a_damaged_file_does_not_stop_the_start() {
            let t = tree();
            std::fs::write(file(&t.cfg), "version = 1\n[left\n").unwrap();
            let mut app = app_on(&t, Program::Gui, false, "");
            settle(&mut app);
            assert!(here(&app, 0, &t.start));
            assert!(app.status.is_none());
        }

        #[test]
        fn what_is_saved_is_the_panels_cursor_and_active_panel() {
            let t = tree();
            let mut app = app_on(&t, Program::Gui, false, "");
            app.panels[0] = crate::panel::Panel::new(t.a.clone());
            app.panels[0].cursor = 2;
            app.active = 1;
            let (dir, s) = app.place_to_save().unwrap();
            assert_eq!(dir, t.cfg);
            assert_eq!(s.active, 1);
            let left = s.panels[0].clone().unwrap();
            assert!(crate::platform::same_dir(&left.dir, &t.a));
            assert!(left.name.is_some());
        }
    }
}
