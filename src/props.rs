//! The properties popup (Alt+I / Alt+Enter): what the cursor entry is.
//!
//! The popup opens at once with what the panel's list already knows, then a
//! worker thread reads the rest (`stat`, link target, owner and group names,
//! the start of the file) and the table fills in. Everything that touches the
//! file system is in [`collect`]; turning facts into table rows
//! ([`rows`]) is pure. Remote and archive panels only show what their list
//! knows: no new remote command and no archive scan.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::compare_view::sanitize_upto;
use crate::i18n::t;
use crate::panel::{Entry, EntryKind, Panel};
use crate::vfs::Location;

/// One table row: label, value (both safe to draw).
pub type Row = (String, String);

/// Longest value kept, in columns (the view cuts it again to its width).
pub const MAX_VALUE_COLS: usize = 512;
/// Collector threads allowed to run at once.
pub const DEFAULT_MAX_WORKERS: usize = 2;
/// Bytes of a file read to tell what it is.
const SNIFF_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
    BlockDev,
    CharDev,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Ok,
    Broken,
    Loop,
    Unknown(String),
}

/// A user or group: its name (when one is known) and number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub name: Option<String>,
    pub id: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkInfo {
    /// The target as written in the link.
    pub target: String,
    /// The real path it leads to (`canonicalize`).
    pub resolved: Option<String>,
    pub state: Option<LinkState>,
    pub target_kind: Option<Kind>,
    pub target_size: Option<u64>,
}

/// Everything known about one entry; a missing value is not shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub name: String,
    pub path: Option<String>,
    pub kind: Kind,
    /// What the file's start looks like ("Text", "PNG image", ...).
    pub content: Option<String>,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// Unix permission bits (setuid and friends included).
    pub mode: Option<u32>,
    pub owner: Option<Ident>,
    pub group: Option<Ident>,
    pub nlink: Option<u64>,
    pub inode: Option<u64>,
    /// Windows attribute bits.
    pub attrs: Option<u32>,
    pub link: Option<LinkInfo>,
}

// ------------------------------------------------------------ pure: rows

/// An untrusted string made safe to draw and cut to a sane length.
fn clean(s: &str) -> String {
    sanitize_upto(s, MAX_VALUE_COLS)
}

fn kind_text(k: Kind) -> &'static str {
    match k {
        Kind::File => t("파일", "File"),
        Kind::Dir => t("폴더", "Folder"),
        Kind::Symlink => t("심볼릭 링크", "Symbolic link"),
        Kind::Fifo => t("FIFO (파이프)", "FIFO (pipe)"),
        Kind::Socket => t("소켓", "Socket"),
        Kind::BlockDev => t("블록 장치", "Block device"),
        Kind::CharDev => t("문자 장치", "Character device"),
        Kind::Other => t("기타", "Other"),
    }
}

/// The first character of `ls -l` for a kind.
fn type_char(k: Kind) -> char {
    match k {
        Kind::File | Kind::Other => '-',
        Kind::Dir => 'd',
        Kind::Symlink => 'l',
        Kind::Fifo => 'p',
        Kind::Socket => 's',
        Kind::BlockDev => 'b',
        Kind::CharDev => 'c',
    }
}

fn size_text(n: u64) -> String {
    if n < 1024 {
        crate::tr!("{n} 바이트", "{n} bytes")
    } else {
        crate::tr!(
            "{} ({n} 바이트)",
            "{} ({n} bytes)",
            crate::ui::human_size(n)
        )
    }
}

fn ident_text(i: &Ident) -> String {
    let name = i.name.as_deref().map(clean);
    match (name, i.id) {
        (Some(n), Some(id)) if n != id.to_string() => format!("{n} ({id})"),
        (Some(n), _) => n,
        (None, Some(id)) => id.to_string(),
        (None, None) => String::new(),
    }
}

fn attrs_text(attrs: u32) -> String {
    let words: Vec<&str> = [
        (0x1, t("읽기 전용", "read-only")),
        (0x2, t("숨김", "hidden")),
        (0x4, t("시스템", "system")),
        (0x20, t("보관", "archive")),
    ]
    .iter()
    .filter(|(m, _)| attrs & m != 0)
    .map(|(_, w)| *w)
    .collect();
    let words = if words.is_empty() {
        "-".to_string()
    } else {
        words.join(", ")
    };
    format!("{} ({words})", crate::classic::win_attrs(attrs))
}

fn state_text(s: &LinkState) -> String {
    match s {
        LinkState::Ok => t("정상", "OK").to_string(),
        LinkState::Broken => t("깨짐 (대상 없음)", "Broken").to_string(),
        LinkState::Loop => t("순환", "Circular").to_string(),
        LinkState::Unknown(why) => crate::tr!("확인 못함: {}", "Unknown: {}", clean(why)),
    }
}

/// The rows for `f`; `time` shows a moment.
pub fn rows(f: &Facts, time: &dyn Fn(SystemTime) -> String) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut put = |label: &str, value: String| out.push((label.to_string(), value));
    put(t("이름", "Name"), clean(&f.name));
    if let Some(p) = &f.path {
        put(t("경로", "Path"), clean(p));
    }
    put(t("종류", "Type"), kind_text(f.kind).to_string());
    if let Some(c) = &f.content {
        put(t("내용", "Content"), clean(c));
    }
    if let Some(n) = f.size {
        put(t("크기", "Size"), size_text(n));
    }
    for (label, at) in [
        (t("수정", "Modified"), f.modified),
        (t("접근", "Accessed"), f.accessed),
        (t("생성", "Created"), f.created),
    ] {
        if let Some(at) = at {
            put(label, time(at));
        }
    }
    if let Some(mode) = f.mode {
        put(
            t("권한", "Permissions"),
            format!(
                "{:04o} ({}{})",
                mode & 0o7777,
                type_char(f.kind),
                crate::classic::unix_perm(mode)
            ),
        );
    }
    if let Some(a) = f.attrs {
        put(t("속성", "Attributes"), attrs_text(a));
    }
    if let Some(o) = &f.owner {
        put(t("소유자", "Owner"), ident_text(o));
    }
    if let Some(g) = &f.group {
        put(t("그룹", "Group"), ident_text(g));
    }
    if let Some(n) = f.nlink {
        put(t("링크 수", "Links"), n.to_string());
    }
    if let Some(n) = f.inode {
        put(t("아이노드", "Inode"), n.to_string());
    }
    if let Some(l) = &f.link {
        put(t("링크 대상", "Link target"), clean(&l.target));
        if let Some(r) = &l.resolved {
            put(t("실제 경로", "Real path"), clean(r));
        }
        if let Some(s) = &l.state {
            put(t("링크 상태", "Link state"), state_text(s));
        }
        if let Some(k) = l.target_kind {
            put(t("대상 종류", "Target type"), kind_text(k).to_string());
        }
        if let Some(n) = l.target_size {
            put(t("대상 크기", "Target size"), size_text(n));
        }
    }
    out
}

/// What a panel's list knows about `e` (a folder `dir` holds it).
/// `win_attrs`: the listing carries Windows attribute bits, not a unix mode
/// (a local Windows panel).
pub fn facts_from_entry(e: &Entry, dir: &Path, win_attrs: bool) -> Facts {
    let kind = match e.kind {
        EntryKind::Dir => Kind::Dir,
        EntryKind::Symlink { .. } => Kind::Symlink,
        EntryKind::File | EntryKind::Parent => Kind::File,
    };
    let own_attrs = win_attrs;
    Facts {
        name: e.name.clone(),
        path: Some(dir.join(&e.os_name).to_string_lossy().into_owned()),
        kind,
        size: (!e.extra.no_size && kind != Kind::Dir).then_some(e.size),
        modified: e.modified,
        mode: (!e.extra.no_mode && !own_attrs).then_some(e.mode),
        owner: e.extra.owner.as_ref().map(|n| Ident {
            name: Some(n.to_string()),
            id: e.extra.uid,
        }),
        attrs: (own_attrs && e.extra.attrs != 0).then_some(e.extra.attrs),
        link: e.extra.link.as_ref().map(|t| LinkInfo {
            target: t.to_string(),
            ..LinkInfo::default()
        }),
        ..Facts::default()
    }
}

// --------------------------------------------------------- IO: collecting

#[cfg(unix)]
fn kind_of(ft: std::fs::FileType) -> Kind {
    use std::os::unix::fs::FileTypeExt;
    if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else if ft.is_fifo() {
        Kind::Fifo
    } else if ft.is_socket() {
        Kind::Socket
    } else if ft.is_block_device() {
        Kind::BlockDev
    } else if ft.is_char_device() {
        Kind::CharDev
    } else {
        Kind::Other
    }
}

#[cfg(not(unix))]
fn kind_of(ft: std::fs::FileType) -> Kind {
    if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

/// The path to hand to the file system (long Windows paths need a prefix).
fn fs_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        crate::platform::long_path(path)
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

fn is_loop(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

fn link_info(p: &Path) -> LinkInfo {
    let target = std::fs::read_link(p)
        .map(|t| t.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut info = LinkInfo {
        target,
        ..LinkInfo::default()
    };
    match std::fs::canonicalize(p) {
        Ok(real) => {
            info.resolved = Some(real.to_string_lossy().into_owned());
            info.state = Some(LinkState::Ok);
            if let Ok(m) = std::fs::metadata(p) {
                let k = kind_of(m.file_type());
                info.target_kind = Some(k);
                info.target_size = (k != Kind::Dir).then_some(m.len());
            }
        }
        Err(e) if is_loop(&e) => info.state = Some(LinkState::Loop),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => info.state = Some(LinkState::Broken),
        Err(e) => info.state = Some(LinkState::Unknown(e.to_string())),
    }
    info
}

/// What the start of a plain file looks like. Opens without following a link
/// and without blocking on a fifo swapped in since the `lstat`.
fn content_kind(p: &Path, size: u64) -> Option<String> {
    use std::io::Read;
    let file = crate::platform::open_source(p).ok().flatten()?;
    let mut buf = Vec::new();
    file.take((SNIFF_BYTES + 3) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let limits = crate::preview::Limits {
        max_bytes: SNIFF_BYTES,
        max_lines: 20,
    };
    Some(match crate::preview::classify_with(&buf, size, limits) {
        crate::preview::Preview::Text { .. } => t("텍스트", "Text").to_string(),
        crate::preview::Preview::Empty => t("빈 파일", "Empty file").to_string(),
        crate::preview::Preview::Binary { kind, .. } => kind.to_string(),
        _ => return None,
    })
}

/// Read everything about the local `path` (blocking: run it on a worker).
pub fn collect(path: &Path) -> Result<Facts, String> {
    let p = fs_path(path);
    let meta = std::fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
    let kind = kind_of(meta.file_type());
    let mut f = Facts {
        name: path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy())
            .into_owned(),
        path: Some(path.to_string_lossy().into_owned()),
        kind,
        size: (kind != Kind::Dir).then_some(meta.len()),
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
        created: meta.created().ok(),
        ..Facts::default()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (uid, gid) = (meta.uid(), meta.gid());
        f.mode = Some(meta.mode() & 0o7777);
        f.nlink = Some(meta.nlink());
        f.inode = Some(meta.ino());
        f.owner = Some(Ident {
            name: Some(crate::panel::owner_for(uid).to_string()),
            id: Some(uid),
        });
        f.group = Some(Ident {
            name: group_name(gid),
            id: Some(gid),
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        f.attrs = Some(meta.file_attributes());
    }
    match kind {
        Kind::Symlink => f.link = Some(link_info(&p)),
        Kind::File => f.content = content_kind(&p, meta.len()),
        _ => {}
    }
    Ok(f)
}

/// The group name of `gid`, if the system knows one.
#[cfg(unix)]
pub fn group_name(gid: u32) -> Option<String> {
    use std::ffi::CStr;
    let mut buf = vec![0u8; 1024];
    for _ in 0..24 {
        // SAFETY: `grp` and `buf` outlive the call; `getgrgid_r` only writes
        // inside them, and `gr_name` points into `buf` when `found` is set.
        let mut grp: libc::group = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::group = std::ptr::null_mut();
        let rc = unsafe {
            libc::getgrgid_r(
                gid as libc::gid_t,
                &mut grp,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            // a group with many members needs a big buffer
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc == libc::EINTR {
            continue;
        }
        if rc != 0 || found.is_null() || grp.gr_name.is_null() {
            return None;
        }
        // SAFETY: non-null, NUL-terminated inside `buf`.
        let name = unsafe { CStr::from_ptr(grp.gr_name) };
        return Some(name.to_string_lossy().into_owned());
    }
    None
}

// ------------------------------------------------------------ popup state

/// Reads one entry's details; tests inject a fake.
pub type Collector = Arc<dyn Fn(&Path) -> Result<Facts, String> + Send + Sync>;

type Msg = (u64, Result<Facts, String>);

/// The open popup.
#[derive(Debug, Clone, Default)]
pub struct Popup {
    /// Which opening this is: results of another one are dropped.
    pub serial: u64,
    /// The table (without the status rows).
    pub rows: Vec<Row>,
    /// A worker is still reading.
    pub loading: bool,
    /// Why the details are missing, if they are.
    pub note: Option<String>,
    pub scroll: usize,
    /// Table rows that fit on screen (set when drawn).
    pub height: usize,
}

impl Popup {
    /// `rows` plus the status rows ("reading...", a note).
    pub fn display_rows(&self) -> Vec<Row> {
        let mut r = self.rows.clone();
        if self.loading {
            r.push((
                t("상태", "Status").to_string(),
                t("읽는 중…", "Reading…").to_string(),
            ));
        }
        if let Some(n) = &self.note {
            r.push((t("안내", "Note").to_string(), clean(n)));
        }
        r
    }

    fn max_scroll(&self) -> usize {
        self.display_rows().len().saturating_sub(self.height)
    }
}

/// Counts a running reader; dropping it (even in a panic) frees the slot.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(live: &Arc<AtomicUsize>) -> Slot {
        live.fetch_add(1, Ordering::SeqCst);
        Slot(Arc::clone(live))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The popup's state, its worker bookkeeping and its injected parts.
pub struct Props {
    pub collector: Collector,
    pub time_fmt: fn(SystemTime) -> String,
    pub max_workers: usize,
    pub open: Option<Popup>,
    serial: u64,
    live: Arc<AtomicUsize>,
    tx: Sender<Msg>,
    rx: Mutex<Receiver<Msg>>,
}

impl Default for Props {
    fn default() -> Self {
        Self::new()
    }
}

impl Props {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Props {
            collector: Arc::new(collect),
            time_fmt: crate::dircmp_view::local_time,
            max_workers: DEFAULT_MAX_WORKERS,
            open: None,
            serial: 0,
            live: Arc::new(AtomicUsize::new(0)),
            tx,
            rx: Mutex::new(rx),
        }
    }

    /// Collector threads running now.
    pub fn live_workers(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Open the popup for the cursor entry of `panel` (nothing for `..`);
    /// true when it opened. Does no file system call: only a local panel
    /// starts a worker.
    pub fn open_entry(&mut self, panel: &Panel) -> bool {
        let Some(e) = panel.current().filter(|e| e.kind != EntryKind::Parent) else {
            return false;
        };
        let local = matches!(panel.location, Location::Local);
        let facts = facts_from_entry(e, &panel.cwd, local && cfg!(windows));
        let read = local.then(|| panel.cwd.join(&e.os_name));
        self.show(facts, read);
        true
    }

    /// Open the popup with `base`; `read` is the local path to read in full.
    pub fn show(&mut self, base: Facts, read: Option<PathBuf>) {
        self.serial += 1;
        let mut popup = Popup {
            serial: self.serial,
            rows: rows(&base, &self.time_fmt),
            ..Popup::default()
        };
        if let Some(path) = read {
            match self.spawn(path) {
                Ok(()) => popup.loading = true,
                Err(why) => popup.note = Some(why),
            }
        }
        self.open = Some(popup);
    }

    /// Start a reader for the popup being opened, unless the pool is full.
    fn spawn(&self, path: PathBuf) -> Result<(), String> {
        if self.live_workers() >= self.max_workers {
            return Err(t(
                "자세한 정보를 읽는 중인 이전 요청이 끝나지 않음",
                "An earlier request for details has not finished",
            )
            .to_string());
        }
        let slot = Slot::take(&self.live);
        let (collector, tx, serial) = (Arc::clone(&self.collector), self.tx.clone(), self.serial);
        std::thread::Builder::new()
            .name("hdir-props".into())
            .spawn(move || {
                let _slot = slot;
                let res =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| collector(&path)))
                        .unwrap_or_else(|_| {
                            Err(t("읽는 중 오류가 남", "The read failed unexpectedly").to_string())
                        });
                let _ = tx.send((serial, res));
            })
            .map(|_| ())
            .map_err(|e| crate::tr!("스레드를 만들 수 없음: {e}", "Cannot start a thread: {e}"))
    }

    pub fn close(&mut self) {
        // an unfinished read of this popup must not land in the next one
        self.serial += 1;
        self.open = None;
    }

    /// Apply finished reads; true when the popup changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        let Ok(rx) = self.rx.lock() else {
            return false;
        };
        while let Ok((serial, res)) = rx.try_recv() {
            let Some(p) = self.open.as_mut().filter(|p| p.serial == serial) else {
                continue;
            };
            p.loading = false;
            match res {
                Ok(f) => p.rows = rows(&f, &self.time_fmt),
                Err(e) => {
                    p.note = Some(clean(&crate::tr!("읽지 못함: {e}", "Could not read: {e}")));
                }
            }
            changed = true;
        }
        changed
    }

    /// A key while the popup is open; `toggle` is the key that opens it.
    /// Every key is taken: none reaches the panel.
    pub fn handle_key(&mut self, key: &KeyEvent, toggle: bool) {
        if toggle || matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
            self.close();
            return;
        }
        let Some(p) = self.open.as_mut() else {
            return;
        };
        let page = p.height.max(1);
        let max = p.max_scroll();
        p.scroll = match key.code {
            KeyCode::Up => p.scroll.saturating_sub(1),
            KeyCode::Down => p.scroll + 1,
            KeyCode::PageUp => p.scroll.saturating_sub(page),
            KeyCode::PageDown => p.scroll + page,
            KeyCode::Home => 0,
            KeyCode::End => max,
            _ => p.scroll,
        }
        .min(max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::panel::Extra;
    use std::ffi::OsString;
    use std::time::{Duration, UNIX_EPOCH};

    fn en<T>(f: impl FnOnce() -> T) -> T {
        with_lang(Lang::En, f)
    }

    fn time(t: SystemTime) -> String {
        format!("T{}", crate::clock::unix_secs(t))
    }

    fn at(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn get<'a>(rows: &'a [Row], label: &str) -> Option<&'a str> {
        rows.iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v.as_str())
    }

    fn file_facts() -> Facts {
        Facts {
            name: "a b.txt".into(),
            path: Some("/x/a b.txt".into()),
            kind: Kind::File,
            content: Some("Text".into()),
            size: Some(1536),
            modified: at(100),
            accessed: at(200),
            created: at(50),
            mode: Some(0o644),
            owner: Some(Ident {
                name: Some("choi".into()),
                id: Some(1000),
            }),
            group: Some(Ident {
                name: Some("staff".into()),
                id: Some(20),
            }),
            nlink: Some(2),
            inode: Some(777),
            ..Facts::default()
        }
    }

    // ---- pure rows ----

    #[test]
    fn a_plain_file_shows_every_known_value() {
        en(|| {
            let r = rows(&file_facts(), &time);
            assert_eq!(get(&r, "Name"), Some("a b.txt"));
            assert_eq!(get(&r, "Path"), Some("/x/a b.txt"));
            assert_eq!(get(&r, "Type"), Some("File"));
            assert_eq!(get(&r, "Content"), Some("Text"));
            assert_eq!(get(&r, "Size"), Some("1.5K (1536 bytes)"));
            assert_eq!(get(&r, "Modified"), Some("T100"));
            assert_eq!(get(&r, "Accessed"), Some("T200"));
            assert_eq!(get(&r, "Created"), Some("T50"));
            assert_eq!(get(&r, "Permissions"), Some("0644 (-rw-r--r--)"));
            assert_eq!(get(&r, "Owner"), Some("choi (1000)"));
            assert_eq!(get(&r, "Group"), Some("staff (20)"));
            assert_eq!(get(&r, "Links"), Some("2"));
            assert_eq!(get(&r, "Inode"), Some("777"));
            assert!(get(&r, "Link target").is_none());
        });
    }

    #[test]
    fn a_folder_has_no_size_and_a_d_in_its_symbolic_mode() {
        en(|| {
            let f = Facts {
                name: "d".into(),
                kind: Kind::Dir,
                mode: Some(0o755),
                ..Facts::default()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Type"), Some("Folder"));
            assert!(get(&r, "Size").is_none());
            assert_eq!(get(&r, "Permissions"), Some("0755 (drwxr-xr-x)"));
        });
    }

    #[test]
    fn an_empty_file_says_zero_bytes() {
        en(|| {
            let f = Facts {
                size: Some(0),
                ..file_facts()
            };
            assert_eq!(get(&rows(&f, &time), "Size"), Some("0 bytes"));
        });
    }

    #[test]
    fn setuid_and_sticky_bits_show_in_the_octal_and_the_symbols() {
        en(|| {
            let f = Facts {
                mode: Some(0o4755),
                ..file_facts()
            };
            assert_eq!(
                get(&rows(&f, &time), "Permissions"),
                Some("4755 (-rwsr-xr-x)")
            );
            let d = Facts {
                kind: Kind::Dir,
                mode: Some(0o1777),
                ..file_facts()
            };
            assert_eq!(
                get(&rows(&d, &time), "Permissions"),
                Some("1777 (drwxrwxrwt)")
            );
        });
    }

    fn link_facts(link: LinkInfo) -> Facts {
        Facts {
            name: "ln".into(),
            kind: Kind::Symlink,
            link: Some(link),
            ..Facts::default()
        }
    }

    #[test]
    fn a_working_link_shows_target_real_path_state_and_the_target() {
        en(|| {
            let r = rows(
                &link_facts(LinkInfo {
                    target: "../real.txt".into(),
                    resolved: Some("/x/real.txt".into()),
                    state: Some(LinkState::Ok),
                    target_kind: Some(Kind::File),
                    target_size: Some(10),
                }),
                &time,
            );
            assert_eq!(get(&r, "Type"), Some("Symbolic link"));
            assert_eq!(get(&r, "Link target"), Some("../real.txt"));
            assert_eq!(get(&r, "Real path"), Some("/x/real.txt"));
            assert_eq!(get(&r, "Link state"), Some("OK"));
            assert_eq!(get(&r, "Target type"), Some("File"));
            assert_eq!(get(&r, "Target size"), Some("10 bytes"));
        });
    }

    #[test]
    fn broken_and_circular_links_say_so_and_have_no_target_rows() {
        en(|| {
            for (state, want) in [
                (LinkState::Broken, "Broken"),
                (LinkState::Loop, "Circular"),
                (LinkState::Unknown("denied".into()), "Unknown: denied"),
            ] {
                let r = rows(
                    &link_facts(LinkInfo {
                        target: "nowhere".into(),
                        state: Some(state),
                        ..LinkInfo::default()
                    }),
                    &time,
                );
                assert_eq!(get(&r, "Link state"), Some(want));
                assert_eq!(get(&r, "Link target"), Some("nowhere"));
                assert!(get(&r, "Real path").is_none());
                assert!(get(&r, "Target type").is_none());
                assert!(get(&r, "Target size").is_none());
            }
        });
    }

    #[test]
    fn control_characters_in_names_and_link_targets_are_replaced() {
        en(|| {
            let mut f = link_facts(LinkInfo {
                target: "t\u{1b}[31m\nx\u{202e}y".into(),
                resolved: Some("/r\u{7}".into()),
                state: Some(LinkState::Ok),
                ..LinkInfo::default()
            });
            f.name = "bad\u{1b}[2Jname\n".into();
            f.path = Some("/d/bad\u{1b}name".into());
            let r = rows(&f, &time);
            for (l, v) in &r {
                assert!(
                    !v.chars().any(|c| c.is_control() || c == '\u{202e}'),
                    "{l}: {v:?}"
                );
            }
            assert_eq!(get(&r, "Name"), Some("bad?[2Jname?"));
            assert_eq!(get(&r, "Link target"), Some("t?[31m?x?y"));
        });
    }

    #[test]
    fn a_korean_name_and_korean_labels() {
        with_lang(Lang::Ko, || {
            let f = Facts {
                name: "한글 파일.txt".into(),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "이름"), Some("한글 파일.txt"));
            assert_eq!(get(&r, "종류"), Some("파일"));
            assert_eq!(get(&r, "크기"), Some("1.5K (1536 바이트)"));
            assert!(get(&r, "Name").is_none());
        });
    }

    #[test]
    fn a_huge_name_is_capped() {
        en(|| {
            let f = Facts {
                name: "가".repeat(100_000),
                ..Facts::default()
            };
            let r = rows(&f, &time);
            let v = get(&r, "Name").unwrap();
            assert!(
                unicode_width::UnicodeWidthStr::width(v) <= MAX_VALUE_COLS + 2,
                "{}",
                v.len()
            );
        });
    }

    #[test]
    fn windows_attributes_replace_permissions_and_owner() {
        en(|| {
            let f = Facts {
                mode: None,
                owner: None,
                group: None,
                attrs: Some(0x1 | 0x2),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Attributes"), Some("RH-- (read-only, hidden)"));
            assert!(get(&r, "Permissions").is_none());
            assert!(get(&r, "Owner").is_none());
        });
    }

    // ---- from the list (remote, archive) ----

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.into(),
            os_name: OsString::from(name),
            kind,
            size: 42,
            modified: at(100),
            mode: 0o640,
            hidden: false,
            extra: Extra::default(),
        }
    }

    #[test]
    fn a_remote_entry_shows_what_the_list_knows() {
        en(|| {
            let mut e = entry("r.txt", EntryKind::File);
            e.extra.owner = Some("deploy".into());
            let f = facts_from_entry(&e, Path::new("/srv/app"), false);
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Name"), Some("r.txt"));
            assert_eq!(get(&r, "Path"), Some("/srv/app/r.txt"));
            assert_eq!(get(&r, "Size"), Some("42 bytes"));
            assert_eq!(get(&r, "Modified"), Some("T100"));
            assert_eq!(get(&r, "Permissions"), Some("0640 (-rw-r-----)"));
            assert_eq!(get(&r, "Owner"), Some("deploy"));
            assert!(get(&r, "Accessed").is_none());
            assert!(get(&r, "Inode").is_none());
            assert!(get(&r, "Content").is_none());
        });
    }

    #[test]
    fn a_remote_link_shows_its_target_only() {
        en(|| {
            let mut e = entry(
                "ln",
                EntryKind::Symlink {
                    target_is_dir: false,
                },
            );
            e.extra.link = Some("../t".into());
            let r = rows(&facts_from_entry(&e, Path::new("/srv"), false), &time);
            assert_eq!(get(&r, "Type"), Some("Symbolic link"));
            assert_eq!(get(&r, "Link target"), Some("../t"));
            assert!(get(&r, "Real path").is_none());
            assert!(get(&r, "Link state").is_none());
        });
    }

    #[test]
    fn an_archive_entry_without_mode_or_size_has_no_such_rows() {
        en(|| {
            let mut e = entry("in.zip", EntryKind::File);
            e.extra.no_mode = true;
            e.extra.no_size = true;
            let r = rows(&facts_from_entry(&e, Path::new("/a.zip"), false), &time);
            assert!(get(&r, "Permissions").is_none());
            assert!(get(&r, "Size").is_none());
            assert_eq!(get(&r, "Modified"), Some("T100"));
        });
    }

    #[test]
    fn a_listed_folder_has_no_size_row() {
        en(|| {
            let e = entry("sub", EntryKind::Dir);
            let r = rows(&facts_from_entry(&e, Path::new("/srv"), false), &time);
            assert_eq!(get(&r, "Type"), Some("Folder"));
            assert!(get(&r, "Size").is_none());
        });
    }

    #[test]
    fn a_local_listing_with_windows_attributes_shows_them_not_a_made_up_mode() {
        en(|| {
            let mut e = entry("w.txt", EntryKind::File);
            e.extra.attrs = 0x4;
            let f = facts_from_entry(&e, Path::new("C:\\d"), true);
            assert_eq!(f.attrs, Some(0x4));
            assert_eq!(f.mode, None);
        });
    }

    // ---- collect ----

    #[test]
    fn collect_reads_a_text_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("한글 it's.txt");
        std::fs::write(&p, "hello\n").unwrap();
        let f = collect(&p).unwrap();
        assert_eq!(f.kind, Kind::File);
        assert_eq!(f.size, Some(6));
        assert_eq!(f.name, "한글 it's.txt");
        assert_eq!(f.path.as_deref(), Some(p.to_string_lossy().as_ref()));
        assert!(f.modified.is_some());
        en(|| {
            let f = collect(&p).unwrap();
            assert_eq!(f.content.as_deref(), Some("Text"));
        });
    }

    #[test]
    fn collect_names_a_png_by_its_header() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("i.png");
        std::fs::write(&p, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        en(|| {
            assert_eq!(collect(&p).unwrap().content.as_deref(), Some("PNG image"));
        });
    }

    #[test]
    fn collect_a_folder_has_no_size_and_no_content() {
        let d = tempfile::tempdir().unwrap();
        let f = collect(d.path()).unwrap();
        assert_eq!(f.kind, Kind::Dir);
        assert_eq!(f.size, None);
        assert_eq!(f.content, None);
    }

    #[test]
    fn collect_a_missing_path_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        assert!(collect(&d.path().join("gone")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn collect_unix_fields_match_the_file() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m");
        std::fs::write(&p, "x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        let meta = std::fs::symlink_metadata(&p).unwrap();
        let f = collect(&p).unwrap();
        assert_eq!(f.mode, Some(0o640));
        assert_eq!(f.nlink, Some(meta.nlink()));
        assert_eq!(f.inode, Some(meta.ino()));
        assert_eq!(f.owner.as_ref().and_then(|o| o.id), Some(meta.uid()));
        assert_eq!(f.group.as_ref().and_then(|o| o.id), Some(meta.gid()));
        assert!(f.owner.unwrap().name.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn group_name_finds_the_own_group_or_nothing_for_a_bogus_id() {
        let gid = unsafe { libc::getgid() };
        // a sandbox may have no /etc/group entry: only check it does not panic
        let _ = group_name(gid);
        assert_eq!(group_name(u32::MAX - 7), None);
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_working_link() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real.txt");
        std::fs::write(&real, "twelve bytes").unwrap();
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("real.txt", &ln).unwrap();
        let f = collect(&ln).unwrap();
        assert_eq!(f.kind, Kind::Symlink);
        let l = f.link.unwrap();
        assert_eq!(l.target, "real.txt");
        assert_eq!(l.state, Some(LinkState::Ok));
        assert!(l.resolved.unwrap().ends_with("real.txt"));
        assert_eq!(l.target_kind, Some(Kind::File));
        assert_eq!(l.target_size, Some(12));
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_broken_link() {
        let d = tempfile::tempdir().unwrap();
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("nowhere", &ln).unwrap();
        let l = collect(&ln).unwrap().link.unwrap();
        assert_eq!(l.target, "nowhere");
        assert_eq!(l.state, Some(LinkState::Broken));
        assert_eq!(l.resolved, None);
        assert_eq!(l.target_kind, None);
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_circular_link() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::os::unix::fs::symlink("b", &a).unwrap();
        std::os::unix::fs::symlink("a", &b).unwrap();
        let l = collect(&a).unwrap().link.unwrap();
        assert_eq!(l.state, Some(LinkState::Loop));
    }

    /// Run `f` on a thread and fail instead of hanging when it blocks.
    #[cfg(unix)]
    fn within_5s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("blocked (a fifo was opened?)")
    }

    #[cfg(unix)]
    fn mkfifo(p: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_fifo_does_not_block_and_a_link_to_it_neither() {
        let d = tempfile::tempdir().unwrap();
        let fifo = d.path().join("pipe");
        mkfifo(&fifo);
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("pipe", &ln).unwrap();
        let (f1, l1) = (fifo.clone(), ln.clone());
        let a = within_5s(move || collect(&f1).unwrap());
        assert_eq!(a.kind, Kind::Fifo);
        assert_eq!(a.content, None);
        let b = within_5s(move || collect(&l1).unwrap());
        assert_eq!(b.kind, Kind::Symlink);
        let l = b.link.unwrap();
        assert_eq!(l.target_kind, Some(Kind::Fifo));
    }

    // ---- the popup state and its worker bound ----

    /// A collector that waits for `release` and counts its calls.
    fn gated(release: &Arc<std::sync::atomic::AtomicBool>, calls: &Arc<AtomicUsize>) -> Collector {
        let (release, calls) = (Arc::clone(release), Arc::clone(calls));
        Arc::new(move |p: &Path| {
            calls.fetch_add(1, Ordering::SeqCst);
            let start = std::time::Instant::now();
            while !release.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Facts {
                name: p.file_name().unwrap().to_string_lossy().into_owned(),
                size: Some(7),
                ..Facts::default()
            })
        })
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !ok() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn base(name: &str) -> Facts {
        Facts {
            name: name.into(),
            ..Facts::default()
        }
    }

    #[test]
    fn show_draws_the_base_rows_with_a_reading_row_then_the_full_table() {
        en(|| {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let mut p = Props::new();
            p.time_fmt = time_of;
            p.collector = gated(&release, &calls);
            p.show(base("one"), Some(PathBuf::from("/x/one")));
            let open = p.open.as_ref().unwrap();
            assert!(open.loading);
            let shown = open.display_rows();
            assert_eq!(get(&shown, "Name"), Some("one"));
            assert!(shown.iter().any(|(_, v)| v == "Reading…"), "{shown:?}");
            assert!(get(&shown, "Size").is_none());
            release.store(true, Ordering::SeqCst);
            wait_until("result", || p.tick());
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading);
            assert_eq!(get(&open.display_rows(), "Size"), Some("7 bytes"));
            assert!(!open.display_rows().iter().any(|(_, v)| v == "Reading…"));
        });
    }

    fn time_of(t: SystemTime) -> String {
        time(t)
    }

    #[test]
    fn a_result_after_close_or_for_an_older_popup_is_dropped() {
        en(|| {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let mut p = Props::new();
            p.collector = gated(&release, &calls);
            p.show(base("old"), Some(PathBuf::from("/x/old")));
            p.close();
            assert!(p.open.is_none());
            p.show(base("new"), Some(PathBuf::from("/x/new")));
            release.store(true, Ordering::SeqCst);
            wait_until("both workers done", || {
                p.tick();
                p.live_workers() == 0 && calls.load(Ordering::SeqCst) == 2
            });
            p.tick();
            let open = p.open.as_ref().unwrap();
            // the table is the new one's, once; the old result never replaced it
            assert_eq!(get(&open.rows, "Name"), Some("new"));
            assert!(!open.loading);
        });
    }

    #[test]
    fn a_stuck_reader_is_counted_and_a_full_pool_starts_no_new_thread() {
        en(|| {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let mut p = Props::new();
            p.collector = gated(&release, &calls);
            for n in ["a", "b"] {
                p.show(base(n), Some(PathBuf::from(format!("/x/{n}"))));
            }
            wait_until("two started", || calls.load(Ordering::SeqCst) == 2);
            assert_eq!(p.live_workers(), 2);
            // opening and closing again does not pile up threads
            for _ in 0..5 {
                p.show(base("c"), Some(PathBuf::from("/x/c")));
                p.close();
            }
            assert_eq!(p.live_workers(), 2);
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            p.show(base("c"), Some(PathBuf::from("/x/c")));
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading, "no reading row without a reader");
            assert!(open.note.as_deref().unwrap().contains("earlier request"));
            assert_eq!(get(&open.display_rows(), "Name"), Some("c"));
            release.store(true, Ordering::SeqCst);
            wait_until("pool drained", || p.live_workers() == 0);
            // room again
            p.show(base("d"), Some(PathBuf::from("/x/d")));
            assert!(p.open.as_ref().unwrap().loading);
            wait_until("d", || p.tick() || !p.open.as_ref().unwrap().loading);
        });
    }

    #[test]
    fn a_failed_read_keeps_the_base_rows_and_says_why() {
        en(|| {
            let mut p = Props::new();
            p.collector = Arc::new(|_| Err("denied\u{1b}".into()));
            p.show(base("one"), Some(PathBuf::from("/x/one")));
            wait_until("error", || p.tick());
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading);
            assert_eq!(get(&open.rows, "Name"), Some("one"));
            let note = open.note.as_deref().unwrap();
            assert!(note.contains("denied?"), "{note}");
        });
    }

    #[test]
    fn a_panicking_collector_ends_the_reading_state() {
        en(|| {
            let mut p = Props::new();
            p.collector = Arc::new(|_| panic!("boom"));
            p.show(base("one"), Some(PathBuf::from("/x/one")));
            wait_until("panic result", || p.tick());
            assert!(!p.open.as_ref().unwrap().loading);
            wait_until("worker gone", || p.live_workers() == 0);
        });
    }

    #[test]
    fn without_a_path_to_read_nothing_is_started() {
        en(|| {
            let calls = Arc::new(AtomicUsize::new(0));
            let c = Arc::clone(&calls);
            let mut p = Props::new();
            p.collector = Arc::new(move |_| {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(Facts::default())
            });
            p.show(base("remote"), None);
            assert!(!p.open.as_ref().unwrap().loading);
            assert_eq!(p.live_workers(), 0);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        });
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, ratatui::crossterm::event::KeyModifiers::NONE)
    }

    fn many_rows(p: &mut Props) {
        p.show(base("x"), None);
        let o = p.open.as_mut().unwrap();
        o.rows = (0..30)
            .map(|i| (format!("L{i}"), format!("V{i}")))
            .collect();
        o.height = 10;
    }

    #[test]
    fn keys_scroll_close_and_are_swallowed() {
        let mut p = Props::new();
        many_rows(&mut p);
        let scroll = |p: &Props| p.open.as_ref().unwrap().scroll;
        p.handle_key(&key(KeyCode::Down), false);
        p.handle_key(&key(KeyCode::Down), false);
        assert_eq!(scroll(&p), 2);
        p.handle_key(&key(KeyCode::Up), false);
        assert_eq!(scroll(&p), 1);
        p.handle_key(&key(KeyCode::PageDown), false);
        assert_eq!(scroll(&p), 1 + 10);
        p.handle_key(&key(KeyCode::End), false);
        assert_eq!(scroll(&p), 20, "30 rows, 10 visible");
        p.handle_key(&key(KeyCode::Down), false);
        assert_eq!(scroll(&p), 20, "stays at the end");
        p.handle_key(&key(KeyCode::PageUp), false);
        assert_eq!(scroll(&p), 10);
        p.handle_key(&key(KeyCode::Home), false);
        assert_eq!(scroll(&p), 0);
        p.handle_key(&key(KeyCode::Char('x')), false);
        p.handle_key(&key(KeyCode::F(5)), false);
        assert!(p.open.is_some(), "other keys do nothing");
        for (code, toggle) in [
            (KeyCode::Esc, false),
            (KeyCode::Enter, false),
            (KeyCode::Char('i'), true),
        ] {
            many_rows(&mut p);
            p.handle_key(&key(code), toggle);
            assert!(p.open.is_none(), "{code:?}");
        }
    }

    // ---- inside the app ----

    mod app {
        use super::*;
        use crate::app::App;
        use ratatui::crossterm::event::KeyModifiers;
        use std::io::Write;
        use tempfile::TempDir;

        const ALT: KeyModifiers = KeyModifiers::ALT;

        fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
            app.handle_key(KeyEvent::new(code, mods));
        }

        fn alt_i(app: &mut App) {
            press(app, KeyCode::Char('i'), ALT);
        }

        fn settle(app: &mut App) {
            wait_until("panels loaded", || {
                app.tick();
                app.panels.iter().all(|p| p.loading.is_none())
            });
        }

        fn cursor_to(app: &mut App, name: &str) {
            let i = app.panels[app.active]
                .entries
                .iter()
                .position(|e| e.name == name)
                .unwrap_or_else(|| panic!("no {name}"));
            app.panels[app.active].cursor = i;
        }

        /// Left: `a.txt`, `sub/`; right: empty.
        fn env() -> (TempDir, App) {
            let t = tempfile::tempdir().unwrap();
            let (src, dst) = (t.path().join("src"), t.path().join("dst"));
            std::fs::create_dir(&src).unwrap();
            std::fs::create_dir(&dst).unwrap();
            std::fs::write(src.join("a.txt"), "hi").unwrap();
            std::fs::create_dir(src.join("sub")).unwrap();
            let mut app = App::new(src, dst);
            settle(&mut app);
            (t, app)
        }

        struct Fake {
            release: Arc<std::sync::atomic::AtomicBool>,
            calls: Arc<AtomicUsize>,
            seen: Arc<Mutex<Vec<PathBuf>>>,
        }

        fn install(app: &mut App) -> Fake {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let inner = gated(&release, &calls);
            let log = Arc::clone(&seen);
            app.props.collector = Arc::new(move |p: &Path| {
                log.lock().unwrap().push(p.to_path_buf());
                inner(p)
            });
            Fake {
                release,
                calls,
                seen,
            }
        }

        fn display(app: &App) -> Vec<Row> {
            app.props.open.as_ref().unwrap().display_rows()
        }

        #[test]
        fn alt_i_opens_the_popup_at_once_then_the_read_fills_it_in() {
            en(|| {
                let (_t, mut app) = env();
                let fake = install(&mut app);
                cursor_to(&mut app, "a.txt");
                let want = app.active_panel().cwd.join("a.txt");
                alt_i(&mut app);
                let rows = display(&app);
                assert_eq!(get(&rows, "Name"), Some("a.txt"));
                assert_eq!(get(&rows, "Size"), Some("2 bytes"), "from the list");
                assert!(rows.iter().any(|(_, v)| v == "Reading…"), "{rows:?}");
                wait_until("read started", || fake.calls.load(Ordering::SeqCst) == 1);
                assert_eq!(*fake.seen.lock().unwrap(), vec![want]);
                fake.release.store(true, Ordering::SeqCst);
                wait_until("filled in", || {
                    app.tick();
                    !app.props.open.as_ref().unwrap().loading
                });
                let rows = display(&app);
                assert_eq!(get(&rows, "Size"), Some("7 bytes"), "the fake's value");
                assert!(!rows.iter().any(|(_, v)| v == "Reading…"));
            });
        }

        #[test]
        fn alt_enter_opens_it_too() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "a.txt");
            press(&mut app, KeyCode::Enter, ALT);
            assert!(app.props.open.is_some());
        }

        #[test]
        fn it_does_not_open_on_the_parent_entry() {
            let (_t, mut app) = env();
            let fake = install(&mut app);
            cursor_to(&mut app, "..");
            alt_i(&mut app);
            assert!(app.props.open.is_none());
            assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
        }

        #[test]
        fn it_shows_the_cursor_item_not_the_selection() {
            let (_t, mut app) = env();
            let fake = install(&mut app);
            cursor_to(&mut app, "a.txt");
            press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
            cursor_to(&mut app, "sub");
            let want = app.active_panel().cwd.join("sub");
            alt_i(&mut app);
            wait_until("read", || fake.calls.load(Ordering::SeqCst) == 1);
            assert_eq!(*fake.seen.lock().unwrap(), vec![want]);
        }

        #[test]
        fn while_open_the_keys_do_not_reach_the_panel() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "a.txt");
            let at = app.active_panel().cursor;
            alt_i(&mut app);
            for code in [KeyCode::Down, KeyCode::Up, KeyCode::PageDown, KeyCode::Tab] {
                press(&mut app, code, KeyModifiers::NONE);
            }
            for code in [KeyCode::F(5), KeyCode::F(8), KeyCode::Char('q')] {
                press(&mut app, code, KeyModifiers::NONE);
            }
            assert!(app.props.open.is_some());
            assert!(app.dialog.is_none());
            assert!(app.running);
            assert_eq!(app.active_panel().cursor, at);
            assert_eq!(app.active, 0);
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(app.props.open.is_none());
            press(&mut app, KeyCode::Up, KeyModifiers::NONE);
            assert_ne!(app.active_panel().cursor, at, "the panel has its keys back");
        }

        #[test]
        fn the_opening_key_and_enter_close_it_again() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "a.txt");
            alt_i(&mut app);
            alt_i(&mut app);
            assert!(app.props.open.is_none());
            alt_i(&mut app);
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.props.open.is_none());
            assert!(
                app.dialog.is_none(),
                "Enter closed it, it did not open the item"
            );
        }

        #[test]
        fn a_result_after_closing_or_for_an_older_item_is_dropped() {
            en(|| {
                let (_t, mut app) = env();
                let fake = install(&mut app);
                cursor_to(&mut app, "a.txt");
                alt_i(&mut app);
                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                cursor_to(&mut app, "sub");
                alt_i(&mut app);
                wait_until("both started", || fake.calls.load(Ordering::SeqCst) == 2);
                fake.release.store(true, Ordering::SeqCst);
                wait_until("both done", || {
                    app.tick();
                    app.props.live_workers() == 0
                });
                app.tick();
                let rows = display(&app);
                assert_eq!(get(&rows, "Name"), Some("sub"), "{rows:?}");
                // and a result with nobody waiting changes nothing
                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                app.tick();
                assert!(app.props.open.is_none());
            });
        }

        #[test]
        fn a_remote_panel_uses_the_list_and_never_calls_the_reader() {
            en(|| {
                let (_t, mut app) = env();
                let fake = install(&mut app);
                let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                    crate::testutil::ok("")
                }));
                let mut e = entry("r.txt", EntryKind::File);
                e.extra.owner = Some("deploy".into());
                app.panels[0].location = Location::Remote(sess);
                app.panels[0].cwd = PathBuf::from("/srv");
                app.panels[0].entries = vec![e];
                app.panels[0].cursor = 0;
                alt_i(&mut app);
                let open = app.props.open.as_ref().unwrap();
                assert!(!open.loading);
                let rows = display(&app);
                assert_eq!(get(&rows, "Path"), Some("/srv/r.txt"));
                assert_eq!(get(&rows, "Owner"), Some("deploy"));
                assert_eq!(get(&rows, "Permissions"), Some("0640 (-rw-r-----)"));
                assert!(!rows.iter().any(|(_, v)| v == "Reading…"));
                assert_eq!(app.props.live_workers(), 0);
                assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
            });
        }

        #[test]
        fn an_archive_panel_uses_the_list_and_never_calls_the_reader() {
            en(|| {
                let t = tempfile::tempdir().unwrap();
                let (src, dst) = (t.path().join("src"), t.path().join("dst"));
                std::fs::create_dir(&src).unwrap();
                std::fs::create_dir(&dst).unwrap();
                let mut w = zip::ZipWriter::new(std::fs::File::create(src.join("a.zip")).unwrap());
                let o = zip::write::SimpleFileOptions::default();
                w.start_file("readme.txt", o).unwrap();
                w.write_all(b"twelve bytes").unwrap();
                w.finish().unwrap();
                let mut app = App::new(src, dst);
                settle(&mut app);
                let fake = install(&mut app);
                cursor_to(&mut app, "a.zip");
                press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
                settle(&mut app);
                assert!(app.panels[0].location.is_archive());
                cursor_to(&mut app, "readme.txt");
                alt_i(&mut app);
                let rows = display(&app);
                assert_eq!(get(&rows, "Name"), Some("readme.txt"));
                assert_eq!(get(&rows, "Size"), Some("12 bytes"));
                assert!(!app.props.open.as_ref().unwrap().loading);
                assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
            });
        }

        #[test]
        fn the_popup_is_drawn_over_the_panels() {
            en(|| {
                let (_t, mut app) = env();
                install(&mut app);
                cursor_to(&mut app, "a.txt");
                alt_i(&mut app);
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
                term.draw(|f| app.draw(f)).unwrap();
                let text: String = term
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                assert!(text.contains("Properties"), "{text}");
                assert!(text.contains("Reading…"));
            });
        }
    }
}
