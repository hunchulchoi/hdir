//! Cloud folders (OneDrive, iCloud Drive, Dropbox...) and content that is not
//! on this computer. Disk usage leaves both out of a count made from above:
//! what a cloud folder takes is not what the folder around it takes, and
//! listing a folder that is not downloaded starts a download.
//!
//! The decision ([`is_cloud_folder`]) is pure; the marks it reads from the
//! file system are read apart from it ([`read_marks`]).

use std::borrow::Cow;
use std::fs::Metadata;
use std::path::{Component, Path};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Mac,
    Linux,
    Windows,
}

/// Why a folder is left out of a count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    Cloud,
    NotDownloaded,
}

/// What the file system says about a folder, besides its path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Marks {
    /// macOS: a file provider's domain id.
    pub provider: bool,
    /// macOS: the marks of the user's own local folders that carry the
    /// domain id all the same (iCloud "Desktop & Documents").
    pub local: bool,
    /// Windows: a reparse tag of the cloud family, on it and on its parent.
    pub cloud_tag: bool,
    pub parent_cloud_tag: bool,
    /// Windows: the folder `%OneDrive%` and its kin name.
    pub onedrive_env: bool,
}

/// Is `path` a cloud folder by its place or its marks?
pub fn is_cloud_folder(os: Os, path: &Path, home: Option<&Path>, marks: &Marks) -> bool {
    let path = &*compared(os, path);
    let home = home.map(|h| compared(os, h));
    let home = home.as_deref();
    let parent = path.parent();
    match os {
        Os::Mac => {
            let library = home.map(|h| h.join("Library"));
            library.is_some_and(|l| {
                parent == Some(&l.join("CloudStorage")) || path == l.join("Mobile Documents")
            }) || (marks.provider && !marks.local)
        }
        Os::Linux => home.is_some() && parent == home && path.file_name().is_some_and(usual_name),
        // only the root of a synced tree: below it every folder is tagged
        Os::Windows => (marks.cloud_tag && !marks.parent_cloud_tag) || marks.onedrive_env,
    }
}

/// macOS shows the writable volume a second time under `/System/Volumes/Data`:
/// `path` as it is spelled without that. An approximation for the cloud
/// checks only: the real firmlinks are a fixed list of folders, and not all
/// of the volume is reached from `/`.
fn firmlinked(path: &Path) -> Cow<'_, Path> {
    let mut parts = path.components();
    let on_data = parts.next() == Some(Component::RootDir)
        && ["System", "Volumes", "Data"].iter().all(|want| {
            parts
                .next()
                .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case(want))
        });
    if on_data {
        Path::new("/").join(parts.as_path()).into()
    } else {
        path.into()
    }
}

/// `path` as the cloud rules of `os` compare it.
fn compared(os: Os, path: &Path) -> Cow<'_, Path> {
    match os {
        Os::Mac => firmlinked(path),
        _ => path.into(),
    }
}

/// The folders Linux clients sync into (they leave no mark of their own).
const LINUX_NAMES: &[&str] = &[
    "OneDrive",
    "Dropbox",
    "Google Drive",
    "GoogleDrive",
    "Nextcloud",
    "ownCloud",
    "MEGA",
    "pCloudDrive",
    "Box",
];

fn usual_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|n| LINUX_NAMES.contains(&n) || n.starts_with("OneDrive - "))
}

/// A reparse tag of the `IO_REPARSE_TAG_CLOUD` family.
pub fn cloud_reparse_tag(tag: u32) -> bool {
    // the twelve bits of the family vary
    tag & 0xFFFF_0FFF == 0x9000_001A
}

/// The marks of `path` (blocking); what cannot be read is not there.
pub fn read_marks(path: &Path) -> Marks {
    #[cfg(target_os = "macos")]
    {
        mac_marks(|name| has_attr(path, name))
    }
    #[cfg(windows)]
    {
        let tagged = |p: &Path| reparse_tag(p).is_some_and(cloud_reparse_tag);
        let cloud_tag = tagged(path);
        Marks {
            cloud_tag,
            parent_cloud_tag: cloud_tag && path.parent().is_some_and(tagged),
            onedrive_env: ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
                .iter()
                .filter_map(std::env::var_os)
                .any(|v| !v.is_empty() && crate::platform::same_dir(path, Path::new(&v))),
            ..Marks::default()
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = path;
        Marks::default()
    }
}

/// The macOS marks, told by which attributes `has` finds.
#[cfg(any(target_os = "macos", test))]
fn mac_marks(has: impl Fn(&str) -> bool) -> Marks {
    let provider = has("com.apple.file-provider-domain-id");
    Marks {
        provider,
        // asked only where it matters: most folders carry neither
        local: provider
            && (has("com.apple.fileprovider.detached#B") || has("com.apple.icloud.desktop")),
        ..Marks::default()
    }
}

/// Does the folder itself (not a link's target) have the attribute `name`?
#[cfg(target_os = "macos")]
fn has_attr(path: &Path, name: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(path), Ok(name)) = (
        std::ffi::CString::new(path.as_os_str().as_bytes()),
        std::ffi::CString::new(name),
    ) else {
        return false;
    };
    // SAFETY: both strings are NUL-terminated; a null value of size 0 only
    // asks for the size.
    let size = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    size >= 0
}

/// The reparse tag of a folder that is a reparse point.
#[cfg(windows)]
pub(crate) fn reparse_tag(path: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    const REPARSE_POINT: u32 = 0x400;
    if std::fs::symlink_metadata(path).ok()?.file_attributes() & REPARSE_POINT == 0 {
        return None;
    }
    let wide: Vec<u16> = crate::platform::long_path(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: plain data, for which all zero bytes are a value.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `wide` is NUL-terminated and `data` lives over the call.
    let found = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    if found == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a handle `FindFirstFileW` gave, closed once.
    unsafe { FindClose(found) };
    // for a reparse point this holds the tag
    Some(data.dwReserved0)
}

/// What a file takes on disk, as the file system tells without fetching it.
#[cfg(windows)]
pub fn size_on_disk(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, NO_ERROR, SetLastError};
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};
    let wide: Vec<u16> = crate::platform::long_path(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut high = 0u32;
    // SAFETY: `wide` is NUL-terminated and `high` lives over the call.
    let (low, error) = unsafe {
        SetLastError(NO_ERROR);
        let low = GetCompressedFileSizeW(wide.as_ptr(), &mut high);
        (low, GetLastError())
    };
    (low != INVALID_FILE_SIZE || error == NO_ERROR)
        .then(|| (u64::from(high) << 32) | u64::from(low))
}

type ReadMarks = Arc<dyn Fn(&Path) -> Marks + Send + Sync>;
/// Asked of an entry with its metadata: would reading it download it?
pub type AwayEntry = Arc<dyn Fn(&Path, &Metadata) -> bool + Send + Sync>;

/// The rules of one walk, with what they read; tests give their own.
#[derive(Clone)]
pub struct Rules {
    os: Os,
    home: Option<std::path::PathBuf>,
    marks: ReadMarks,
    away: AwayEntry,
    away_path: AwayPath,
}

impl Rules {
    /// `home` is resolved here (blocking), as the folders asked about are to
    /// be.
    pub fn new(
        os: Os,
        home: Option<std::path::PathBuf>,
        marks: ReadMarks,
        away: AwayEntry,
    ) -> Rules {
        Rules {
            os,
            home: home.map(|h| resolved(&h)),
            marks,
            away,
            away_path: Arc::new(|_| false),
        }
    }

    /// The rules of this computer (blocking).
    pub fn real() -> Rules {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        Rules::new(
            here(),
            home,
            Arc::new(read_marks),
            Arc::new(|_, md| is_not_downloaded(md)),
        )
        .with_away_path(Arc::new(path_not_downloaded))
    }

    /// Rules that leave nothing out.
    pub fn none() -> Rules {
        Rules::new(
            here(),
            None,
            Arc::new(|_| Marks::default()),
            Arc::new(|_, _| false),
        )
    }

    pub fn is_cloud(&self, path: &Path) -> bool {
        let is = |marks: &Marks| is_cloud_folder(self.os, path, self.home.as_deref(), marks);
        let marks = (self.marks)(path);
        if !is(&marks) {
            return false;
        }
        // Cloud by the provider's mark alone: not below one of the user's
        // own folders that carry it (whether their folders do is not known)
        let by_place = is(&Marks {
            provider: false,
            ..marks
        });
        by_place || !path.ancestors().skip(1).any(|a| (self.marks)(a).local)
    }

    /// [`Rules::is_cloud`] for a folder met while counting `root`.
    pub fn is_cloud_below(&self, path: &Path, root: &Path) -> bool {
        // Reading the attribute of every folder made a count of 20,000
        // folders a third to a half slower, so on a Mac it is asked only
        // where a provider's folder can be expected
        let expected = || {
            let parent = path.parent().map(firmlinked);
            [Some(root), self.home.as_deref()]
                .into_iter()
                .any(|near| near.map(firmlinked) == parent)
        };
        if self.os == Os::Mac && !expected() {
            return is_cloud_folder(self.os, path, self.home.as_deref(), &Marks::default());
        }
        self.is_cloud(path)
    }

    /// Is `path` a cloud folder, or inside one?
    pub fn inside_cloud(&self, path: &Path) -> bool {
        path.ancestors().any(|a| self.is_cloud(a))
    }

    /// Does a cloud provider look after what is in `path`? Unlike
    /// [`Rules::inside_cloud`] this holds in the user's own folders that
    /// iCloud syncs ("Desktop & Documents"): their files can be away too.
    pub fn synced(&self, path: &Path) -> bool {
        path.ancestors()
            .any(|a| (self.marks)(a).provider || self.is_cloud(a))
    }

    /// These rules, asking `away` of a path before anything else looks at it.
    pub fn with_away_path(self, away_path: AwayPath) -> Rules {
        Rules { away_path, ..self }
    }

    pub fn away_by_path(&self, path: &Path) -> bool {
        (self.away_path)(path)
    }

    pub fn not_downloaded(&self, path: &Path, md: &Metadata) -> bool {
        (self.away)(path, md)
    }
}

/// `path` with its links followed, for the cloud decision only (what is shown
/// keeps the user's spelling); as it is when that fails. Blocking.
pub fn resolved(path: &Path) -> std::path::PathBuf {
    let Ok(real) = std::fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    // without the `\\?\` of Windows; a name that is not text stays as it is
    match real.to_str() {
        Some(text) => crate::props::strip_verbatim(text).into(),
        None => real,
    }
}

pub fn here() -> Os {
    if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Mac
    } else {
        Os::Linux
    }
}

/// macOS `SF_DATALESS` (sys/stat.h, not in the libc crate): the content is
/// held by a file provider (iCloud Drive and others) and reading fetches it.
fn dataless_flags(flags: u32) -> bool {
    flags & 0x4000_0000 != 0
}

/// Windows `FILE_ATTRIBUTE_OFFLINE`, `RECALL_ON_OPEN` and
/// `RECALL_ON_DATA_ACCESS`: reading fetches the content.
pub fn recall_attributes(attributes: u32) -> bool {
    attributes & (0x1000 | 0x4_0000 | 0x40_0000) != 0
}

/// Whether the content is not on this machine, so that reading it would
/// download it. Told by the metadata alone; Linux has no such mark.
pub fn is_not_downloaded(md: &Metadata) -> bool {
    marked(here(), own_bits(md))
}

/// Whether these flags (macOS) or attributes (Windows) say the content is
/// not on this computer. Linux has no such mark.
fn marked(os: Os, bits: u32) -> bool {
    match os {
        Os::Mac => dataless_flags(bits),
        Os::Windows => recall_attributes(bits),
        Os::Linux => false,
    }
}

/// The flags or attributes in `md`.
fn own_bits(md: &Metadata) -> u32 {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        md.st_flags()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = md;
        0
    }
}

/// The attributes of `path` as the listing of its parent gives them.
#[cfg(windows)]
fn listed_attributes(path: &Path) -> Option<u32> {
    listed_entry(path).map(|e| e.attributes)
}

/// `path` as the listing of its parent gives it; `None` when the listing does
/// not tell of it (a drive's root, no such entry, no access).
#[cfg(windows)]
fn listed_entry(path: &Path) -> Option<ListedEntry> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExInfoStandard, FindExSearchNameMatch, FindFirstFileExW,
        WIN32_FIND_DATAW,
    };
    let wide: Vec<u16> = crate::platform::long_path(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let data = ask_listing(|standard| {
        let level = if standard {
            FindExInfoStandard
        } else {
            FindExInfoBasic
        };
        // SAFETY: plain data, for which all zero bytes are a value.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated, `data` is what both info levels
        // fill and lives over the call, and no search filter is given.
        let found = unsafe {
            FindFirstFileExW(
                wide.as_ptr(),
                level,
                std::ptr::from_mut(&mut data).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                0,
            )
        };
        if found == INVALID_HANDLE_VALUE {
            let error = std::io::Error::last_os_error().raw_os_error();
            return Err(error.map_or(0, |e| e as u32));
        }
        // SAFETY: a handle `FindFirstFileExW` gave, closed once.
        unsafe { FindClose(found) };
        Ok(data)
    })?;
    let time = |t: windows_sys::Win32::Foundation::FILETIME| {
        windows_time(t.dwHighDateTime, t.dwLowDateTime)
    };
    Some(ListedEntry {
        dir: data.dwFileAttributes & 0x10 != 0,
        size: (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow),
        attributes: data.dwFileAttributes,
        created: time(data.ftCreationTime),
        accessed: time(data.ftLastAccessTime),
        modified: time(data.ftLastWriteTime),
    })
}

/// What the file system says of an entry, as raw bits; tests give their own.
pub struct Attrs<'a> {
    /// The flags or attributes in its own metadata.
    pub own: &'a dyn Fn(&Metadata) -> u32,
    /// Windows: the attributes its parent's listing gives.
    pub listed: &'a dyn Fn(&Path) -> Option<u32>,
}

/// The bytes a marked file takes here; `ask` opens it.
#[cfg(any(windows, test))]
pub fn marked_on_disk(attributes: u32, ask: impl FnOnce() -> Option<u64>) -> u64 {
    // `RECALL_ON_OPEN`: asking opens it, and nothing of it is here
    if attributes & 0x4_0000 != 0 {
        return 0;
    }
    ask().unwrap_or(0)
}

/// What a listing gives; `find` is told whether to ask the standard way, and
/// fails with a Windows error.
#[cfg(any(windows, test))]
fn ask_listing<T>(find: impl Fn(bool) -> Result<T, u32>) -> Option<T> {
    match find(false) {
        Ok(found) => Some(found),
        // NOT_SUPPORTED, INVALID_PARAMETER, INVALID_LEVEL: some drives do
        // not know the short way of asking
        Err(50 | 87 | 124) => find(true).ok(),
        Err(_) => None,
    }
}

/// Asked of a link before it is followed: the marked entry it leads to.
pub type LinkAway = Arc<dyn Fn(&Path) -> Option<ListedEntry> + Send + Sync>;

/// What `ask` says of the first entry on the way of the link `path` that it
/// says something of. Only the links are read: nothing they lead to is
/// opened. A link among the folders of a target is not looked into.
fn on_link_way<T>(path: &Path, ask: impl Fn(&Path) -> Option<T>) -> Option<T> {
    let mut at = path.to_path_buf();
    // as many as Linux follows; a loop ends here
    for _ in 0..40 {
        // a name ending in a dot or a space is another entry without `\\?\`
        let to = std::fs::read_link(crate::platform::exact(&at)).ok()?;
        at = match at.parent() {
            Some(dir) => dir.join(to),
            None => to,
        };
        if let Some(found) = ask(&crate::platform::exact(&at)) {
            return Some(found);
        }
    }
    None
}

/// What a walk asks of a link before following it: only Windows has a mark
/// that following would trip over.
pub fn link_rule(os: Os) -> Option<LinkAway> {
    (os == Os::Windows).then(|| Arc::new(|p: &Path| on_link_way(p, listed_away)) as LinkAway)
}

/// [`path_not_downloaded`] with the system and what it says given.
pub fn path_marked(os: Os, path: &Path, attrs: &Attrs) -> bool {
    if os == Os::Linux {
        return false;
    }
    // Windows tells `RECALL_ON_OPEN` only in a listing, for files and folders
    // alike: asked first, so that asking about the mark opens no such entry
    let listed = |p: &Path| os == Os::Windows && (attrs.listed)(p).is_some_and(recall_attributes);
    if listed(path) {
        return true;
    }
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !md.is_symlink() {
        return marked(os, (attrs.own)(&md));
    }
    // the listing above told of the link, not of what it leads to: asked of
    // that before it is followed, which opens it
    if on_link_way(path, |to| listed(to).then_some(())).is_some() {
        return true;
    }
    std::fs::metadata(path).is_ok_and(|md| marked(os, (attrs.own)(&md)))
}

/// Asked of a path before its content is read unbidden; tests give their own.
pub type AwayPath = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// Whether the content `path` leads to is not on this computer (blocking; no
/// content read). Only a link is followed: anything else is asked about as it
/// is. Linux has no such mark, so nothing is asked there.
pub fn path_not_downloaded(path: &Path) -> bool {
    // a name ending in a dot or a space is another entry without `\\?\`
    let path = crate::platform::exact(path);
    #[cfg(windows)]
    let listed: &dyn Fn(&Path) -> Option<u32> = &listed_attributes;
    #[cfg(not(windows))]
    let listed: &dyn Fn(&Path) -> Option<u32> = &|_| None;
    let attrs = Attrs {
        own: &own_bits,
        listed,
    };
    path_marked(here(), &path, &attrs)
}

/// What a walk asks of the entries it lists; nothing on Linux, which has no
/// such mark.
pub fn entry_rule(os: Os) -> Option<AwayEntry> {
    (os != Os::Linux)
        .then(|| Arc::new(|_: &Path, md: &Metadata| is_not_downloaded(md)) as AwayEntry)
}

/// Asked of an opened file: did it go to the cloud since its path was asked
/// about?
pub type AwayOpened = Arc<dyn Fn(&Metadata) -> bool + Send + Sync>;

/// What tells that a file is not downloaded: its path before it is opened,
/// and the opened file.
#[derive(Clone, Copy)]
pub struct Asks<'a> {
    pub path: &'a dyn Fn(&Path) -> bool,
    pub opened: &'a dyn Fn(&Metadata) -> bool,
}

impl Asks<'static> {
    /// For what nobody asked to read.
    pub const UNBIDDEN: Asks<'static> = Asks {
        path: &path_not_downloaded,
        opened: &is_not_downloaded,
    };
    /// For what the user asked to read: whatever it takes.
    pub const BIDDEN: Asks<'static> = Asks {
        path: &|_| false,
        opened: &|_| false,
    };
}

/// Why [`open_here`] gave no file.
#[derive(Debug)]
pub enum Refused {
    NotDownloaded,
    NotRegular,
    Io(std::io::Error),
}

/// Open `path`, a regular file whose content is on this computer. Opening
/// never waits (a pipe); on Unix the file is left with `O_NONBLOCK`.
pub fn open_here(path: &Path, asks: &Asks) -> Result<(std::fs::File, Metadata), Refused> {
    if (asks.path)(path) {
        return Err(Refused::NotDownloaded);
    }
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let file = open.open(path).map_err(Refused::Io)?;
    let md = file.metadata().map_err(Refused::Io)?;
    if !md.is_file() {
        return Err(Refused::NotRegular);
    }
    if (asks.opened)(&md) {
        return Err(Refused::NotDownloaded);
    }
    Ok((file, md))
}

/// An entry as the listing of its folder tells of it: known without opening
/// the entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListedEntry {
    pub dir: bool,
    pub size: u64,
    pub attributes: u32,
    pub created: Option<std::time::SystemTime>,
    pub accessed: Option<std::time::SystemTime>,
    pub modified: Option<std::time::SystemTime>,
}

/// The entry at `path`, when its folder's listing says that it is not
/// downloaded (only Windows tells it there).
pub fn listed_away(path: &Path) -> Option<ListedEntry> {
    #[cfg(windows)]
    {
        listed_entry(&crate::platform::exact(path)).filter(|e| recall_attributes(e.attributes))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// A Windows time (100 ns since 1601); 0 stands for none.
#[cfg(any(windows, test))]
fn windows_time(high: u32, low: u32) -> Option<std::time::SystemTime> {
    const TO_1970: u64 = 11_644_473_600 * 10_000_000;
    let ticks = (u64::from(high) << 32) | u64::from(low);
    let since = ticks.checked_sub(TO_1970).filter(|_| ticks != 0)?;
    let (secs, rest) = (since / 10_000_000, since % 10_000_000);
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, rest as u32 * 100))
}

/// What a preview shows in place of content that is not downloaded.
pub fn not_downloaded_note(dir: bool) -> String {
    if dir {
        crate::i18n::t(
            "내려받지 않은 클라우드 폴더",
            "cloud folder, not downloaded",
        )
    } else {
        crate::i18n::t("내려받지 않은 클라우드 파일", "cloud file, not downloaded")
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn home() -> PathBuf {
        PathBuf::from("/home/u")
    }

    fn cloud(os: Os, path: &str, marks: Marks) -> bool {
        is_cloud_folder(os, &home().join(path), Some(&home()), &marks)
    }

    const PLAIN: Marks = Marks {
        provider: false,
        local: false,
        cloud_tag: false,
        parent_cloud_tag: false,
        onedrive_env: false,
    };

    #[test]
    fn the_data_volume_spelling_is_the_same_place() {
        for (given, want) in [
            (
                "/System/Volumes/Data/Users/u/한 글 it's",
                "/Users/u/한 글 it's",
            ),
            ("/system/volumes/DATA/Users/u", "/Users/u"),
            ("/System/Volumes/Data", "/"),
            ("/System/Volumes/Database/x", "/System/Volumes/Database/x"),
            ("/System/Volumes", "/System/Volumes"),
            ("/Users/u", "/Users/u"),
            ("x/System/Volumes/Data/y", "x/System/Volumes/Data/y"),
        ] {
            assert_eq!(firmlinked(Path::new(given)), Path::new(want), "{given}");
        }
    }

    #[test]
    fn mac_cloud_places_are_known_by_either_spelling() {
        const DATA: &str = "/System/Volumes/Data";
        let data = |p: &str| PathBuf::from(format!("{DATA}{p}"));
        let cloud = "/home/u/Library/CloudStorage/OneDrive";
        for home in [home(), data("/home/u")] {
            let r = Rules::new(
                Os::Mac,
                Some(home.clone()),
                Arc::new(|_| PLAIN),
                Arc::new(|_, _| false),
            );
            for path in [PathBuf::from(cloud), data(cloud)] {
                assert!(r.is_cloud(&path), "{home:?} {path:?}");
                assert!(r.inside_cloud(&path.join("a")), "{home:?} {path:?}");
                assert!(r.is_cloud_below(&path, &data("/home/u")), "{path:?}");
            }
        }
        // only a Mac has that volume
        assert!(!is_cloud_folder(
            Os::Linux,
            &data("/home/u/Dropbox"),
            Some(&home()),
            &PLAIN
        ));
    }

    #[test]
    fn a_child_of_the_folder_counted_is_asked_by_either_spelling() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let r = Rules::new(
            Os::Mac,
            Some(PathBuf::from("/Users/u")),
            Arc::new(move |p| {
                log.lock().unwrap().push(p.to_path_buf());
                PLAIN
            }),
            Arc::new(|_, _| false),
        );
        let child = Path::new("/System/Volumes/Data/data/work/child");
        r.is_cloud_below(child, Path::new("/data/work"));
        let of_home = Path::new("/System/Volumes/Data/Users/u/OneDrive");
        r.is_cloud_below(of_home, Path::new("/elsewhere"));
        // the marks are read where the walk is
        assert_eq!(*asked.lock().unwrap(), [child, of_home]);
    }

    fn provider(local: bool) -> Marks {
        Marks {
            provider: true,
            local,
            ..PLAIN
        }
    }

    #[test]
    fn mac_cloud_places_need_no_mark() {
        for yes in [
            "Library/CloudStorage/OneDrive-Personal",
            "Library/CloudStorage/GoogleDrive-a b@x",
            "Library/Mobile Documents",
        ] {
            assert!(cloud(Os::Mac, yes, PLAIN), "{yes}");
        }
        for no in [
            "Library",
            "Library/CloudStorage",
            "Library/CloudStorage/x/sub",
            "Mobile Documents",
            "Documents",
        ] {
            assert!(!cloud(Os::Mac, no, PLAIN), "{no}");
        }
    }

    #[test]
    fn a_provider_mark_is_cloud_except_on_the_users_own_folders() {
        assert!(cloud(Os::Mac, "OneDrive", provider(false)));
        assert!(!cloud(Os::Mac, "Desktop", provider(true)));
        // the marks mean nothing on another system
        assert!(!cloud(Os::Linux, "stuff", provider(false)));
    }

    #[test]
    fn a_folder_of_the_user_that_icloud_syncs_is_synced_but_no_cloud_folder() {
        let marks = |p: &Path| match p {
            p if p == home().join("Documents") => provider(true),
            _ => PLAIN,
        };
        let rules = Rules::new(
            Os::Mac,
            Some(home()),
            Arc::new(marks),
            Arc::new(|_, _| false),
        );
        let repo = home().join("Documents/work/repo");
        assert!(rules.synced(&repo) && !rules.inside_cloud(&repo));
        assert!(rules.synced(&home().join("Library/Mobile Documents/x/y")));
        assert!(!rules.synced(&home().join("src/repo")));
    }

    #[test]
    fn linux_knows_the_usual_names_directly_in_home() {
        for yes in [
            "OneDrive",
            "OneDrive - 회사",
            "Dropbox",
            "Google Drive",
            "GoogleDrive",
            "Nextcloud",
            "ownCloud",
            "MEGA",
            "pCloudDrive",
            "Box",
        ] {
            assert!(cloud(Os::Linux, yes, PLAIN), "{yes}");
        }
        for no in ["onedrive-backup", "OneDrive2", "src/Dropbox", "Boxes"] {
            assert!(!cloud(Os::Linux, no, PLAIN), "{no}");
        }
        assert!(!is_cloud_folder(
            Os::Linux,
            Path::new("/home/u/Box"),
            None,
            &PLAIN
        ));
    }

    #[test]
    fn windows_takes_a_sync_root_or_a_onedrive_folder() {
        let tagged = |parent| Marks {
            cloud_tag: true,
            parent_cloud_tag: parent,
            ..PLAIN
        };
        assert!(cloud(Os::Windows, "OneDrive", tagged(false)));
        assert!(
            !cloud(Os::Windows, "OneDrive/sub", tagged(true)),
            "not a root"
        );
        let env = Marks {
            onedrive_env: true,
            ..PLAIN
        };
        assert!(cloud(Os::Windows, "anywhere", env));
        assert!(!cloud(Os::Windows, "Dropbox", PLAIN));
    }

    #[test]
    fn the_cloud_reparse_tags_differ_only_in_one_nibble() {
        for tag in [0x9000_001A, 0x9000_101A, 0x9000_701A, 0x9000_F01A] {
            assert!(cloud_reparse_tag(tag), "{tag:#x}");
        }
        // a junction, a symlink, a WSL link, one bit off
        for tag in [
            0xA000_0003,
            0xA000_000C,
            0xA000_001D,
            0x9000_001B,
            0x9001_001A,
        ] {
            assert!(!cloud_reparse_tag(tag), "{tag:#x}");
        }
    }

    fn rules(marks: impl Fn(&Path) -> Marks + Send + Sync + 'static) -> Rules {
        Rules::new(
            Os::Mac,
            Some(home()),
            Arc::new(marks),
            Arc::new(|_, _| false),
        )
    }

    #[test]
    fn inside_a_cloud_folder_counts_for_every_depth() {
        let r = rules(|_| PLAIN);
        let cloud = home().join("Library/CloudStorage/OneDrive");
        assert!(r.inside_cloud(&cloud));
        assert!(r.inside_cloud(&cloud.join("a/b")));
        assert!(!r.inside_cloud(&home()));
        assert!(!r.inside_cloud(&home().join("Library")));
    }

    #[test]
    fn nothing_under_a_users_own_marked_folder_is_cloud_by_its_mark() {
        // whether folders below Desktop carry the domain id too is not known
        let r = rules(|p| {
            if p.ends_with("Desktop") {
                provider(true)
            } else if p.starts_with("/home/u/Desktop") || p.ends_with("Provided") {
                provider(false)
            } else {
                PLAIN
            }
        });
        assert!(!r.is_cloud(&home().join("Desktop")));
        assert!(!r.is_cloud(&home().join("Desktop/project")));
        assert!(!r.inside_cloud(&home().join("Desktop/project/deep")));
        assert!(r.is_cloud(&home().join("Provided")));
    }

    #[test]
    fn on_a_mac_the_marks_are_asked_only_of_children_of_home_and_of_the_folder_counted() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let r = rules(move |p| {
            log.lock().unwrap().push(p.to_path_buf());
            PLAIN
        });
        let root = Path::new("/data/work");
        for p in [
            home().join("OneDrive"),
            root.join("child"),
            root.join("child/deeper"),
            home().join("a/b"),
        ] {
            r.is_cloud_below(&p, root);
        }
        assert_eq!(
            *asked.lock().unwrap(),
            [home().join("OneDrive"), root.join("child")]
        );
        // a place needs no mark, however deep the walk is
        assert!(r.is_cloud_below(&home().join("Library/CloudStorage/x"), root));
    }

    #[test]
    fn what_is_not_downloaded_is_read_from_the_flags_and_attributes() {
        // SF_DATALESS
        assert!(dataless_flags(0x4000_0000));
        assert!(dataless_flags(0x4000_0020));
        assert!(!dataless_flags(0));
        assert!(!dataless_flags(0x8020));
        // OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
        for a in [0x1000, 0x4_0000, 0x40_0000] {
            assert!(recall_attributes(a | 0x20), "{a:#x}");
        }
        // ARCHIVE, REPARSE_POINT, PINNED
        assert!(!recall_attributes(0x20 | 0x400 | 0x8_0000));
    }

    #[test]
    fn what_is_on_this_computer_is_not_away_by_its_path() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("한 글 it's.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(!path_not_downloaded(&file));
        assert!(!path_not_downloaded(t.path()));
        assert!(!path_not_downloaded(&t.path().join("missing")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_away_whether_it_leads_to_a_file_a_folder_or_nothing() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("file"), "x").unwrap();
        std::fs::create_dir(t.path().join("dir")).unwrap();
        for target in ["file", "dir", "missing"] {
            let link = t.path().join(format!("link to {target}"));
            symlink(t.path().join(target), &link).unwrap();
            assert!(!path_not_downloaded(&link), "{target}");
        }
    }

    #[cfg(any(target_os = "macos", test))]
    #[test]
    fn the_marks_follow_from_the_names_of_the_attributes() {
        let with = |names: &'static [&str]| mac_marks(|n| names.contains(&n));
        const ID: &str = "com.apple.file-provider-domain-id";
        assert_eq!(with(&[]), PLAIN);
        assert_eq!(with(&["com.apple.icloud.desktop"]), PLAIN);
        assert_eq!(with(&[ID]), provider(false));
        assert_eq!(with(&[ID, "com.apple.icloud.desktop"]), provider(true));
        assert_eq!(
            with(&[ID, "com.apple.fileprovider.detached#B"]),
            provider(true)
        );
    }

    /// macOS does not let a program set the provider's own attribute, so the
    /// reading is tried with another name.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_attribute_is_found_on_the_folder_itself() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("한 글 it's");
        std::fs::create_dir(&dir).unwrap();
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
        // SAFETY: both strings are NUL-terminated and the value is 1 byte.
        let rc = unsafe {
            libc::setxattr(
                c.as_ptr(),
                c"hdir.test".as_ptr(),
                b"x".as_ptr().cast(),
                1,
                0,
                0,
            )
        };
        assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
        assert!(has_attr(&dir, "hdir.test"));
        assert!(!has_attr(&dir, "hdir.other"));
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(!has_attr(&link, "hdir.test"), "a link is not followed");
        assert_eq!(read_marks(&dir), PLAIN);
    }
    #[test]
    fn each_system_has_its_own_mark() {
        assert!(marked(Os::Mac, 0x4000_0000));
        assert!(!marked(Os::Mac, 0x1000));
        for a in [0x1000, 0x4_0000, 0x40_0000] {
            assert!(marked(Os::Windows, a), "{a:#x}");
        }
        assert!(!marked(Os::Windows, 0x20));
        assert!(!marked(Os::Linux, u32::MAX));
    }

    /// Marks the file that is `len` bytes long, by its own metadata.
    fn own_of(len: u64, bits: u32) -> impl Fn(&Metadata) -> u32 {
        move |md| if md.len() == len { bits } else { 0 }
    }

    #[test]
    fn a_marked_file_is_told_by_its_path_and_so_is_a_link_to_it() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("한 글 it's.txt");
        std::fs::write(&file, "1234567").unwrap();
        std::fs::write(t.path().join("here"), "1").unwrap();
        for (os, bit) in [(Os::Mac, 0x4000_0000), (Os::Windows, 0x40_0000)] {
            let own = own_of(7, bit);
            let attrs = Attrs {
                own: &own,
                listed: &|_| None,
            };
            assert!(path_marked(os, &file, &attrs), "{os:?}");
            assert!(!path_marked(os, &t.path().join("here"), &attrs));
            assert!(!path_marked(os, &t.path().join("missing"), &attrs));
            #[cfg(unix)]
            {
                let link = t.path().join(format!("link {bit}"));
                std::os::unix::fs::symlink(&file, &link).unwrap();
                assert!(path_marked(os, &link, &attrs), "a link is followed");
            }
        }
    }

    #[test]
    fn on_windows_the_listing_is_asked_first_for_files_and_folders() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("f");
        std::fs::write(&file, "x").unwrap();
        for p in [&file, &t.path().to_path_buf()] {
            let opened = std::cell::Cell::new(0);
            let own = |_: &Metadata| {
                opened.set(opened.get() + 1);
                0
            };
            let attrs = Attrs {
                own: &own,
                listed: &|_| Some(0x4_0000),
            };
            assert!(path_marked(Os::Windows, p, &attrs), "{p:?}");
            assert_eq!(opened.get(), 0, "nothing else is asked");
        }
    }

    /// `FILE_ATTRIBUTE_OFFLINE` is the one of the marks a program may set.
    #[cfg(windows)]
    fn set_offline(path: &Path) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated.
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), 0x1000) }, 0);
    }

    #[cfg(windows)]
    #[test]
    fn an_offline_file_is_told_also_when_its_name_ends_in_a_dot() {
        let t = tempfile::tempdir().unwrap();
        let plain = t.path().join("foo");
        let dotted = crate::platform::exact(&t.path().join("foo."));
        std::fs::write(&plain, "x").unwrap();
        std::fs::write(&dotted, "x").unwrap();
        set_offline(&dotted);
        assert!(path_not_downloaded(&dotted));
        assert!(path_not_downloaded(&t.path().join("foo.")));
        assert!(!path_not_downloaded(&plain));
    }

    /// Documented: a search for a root or a trailing separator fails, so no
    /// other entry's attributes can come back.
    #[cfg(windows)]
    #[test]
    fn the_listing_of_a_root_or_a_trailing_separator_gives_nothing() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("inner"), "x").unwrap();
        let root = t.path().ancestors().last().unwrap();
        assert_eq!(listed_attributes(root), None);
        let mut slashed = t.path().as_os_str().to_owned();
        slashed.push("\\");
        assert_eq!(listed_attributes(Path::new(&slashed)), None);
        let own = listed_attributes(t.path()).unwrap();
        assert_ne!(own & 0x10, 0, "the folder itself");
    }

    #[test]
    fn a_windows_time_is_read_to_the_tick() {
        use std::time::{Duration, UNIX_EPOCH};
        // 1970-01-01 is 116444736000000000 ticks after 1601-01-01
        let at = |ticks: u64| windows_time((ticks >> 32) as u32, ticks as u32);
        assert_eq!(at(116_444_736_000_000_000), Some(UNIX_EPOCH));
        let one = UNIX_EPOCH + Duration::new(1, 100);
        assert_eq!(at(116_444_736_010_000_001), Some(one));
        assert_eq!(at(0), None);
    }

    /// The real listing tells what the real file has.
    #[cfg(windows)]
    #[test]
    fn a_listed_entry_is_the_file_and_only_a_marked_one_is_away() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("한 글 it's.txt");
        std::fs::write(&p, "1234567").unwrap();
        assert_eq!(listed_away(&p), None);
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated.
        assert_ne!(
            unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) },
            0
        );
        let got = listed_away(&p).unwrap();
        let md = std::fs::metadata(&p).unwrap();
        assert_eq!((got.dir, got.size), (false, 7));
        assert_eq!(got.modified, md.modified().ok());
        assert_eq!(got.created, md.created().ok());
    }

    #[test]
    fn a_file_recalled_on_open_is_not_opened_for_its_size() {
        let asked = std::cell::Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            Some(9)
        };
        assert_eq!(marked_on_disk(0x4_0000, ask), 0);
        assert_eq!(asked.get(), 0);
        assert_eq!(marked_on_disk(0x40_0000, ask), 9);
    }

    #[cfg(unix)]
    #[test]
    fn on_windows_a_link_is_not_followed_to_a_marked_entry() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("한 글 it's");
        std::fs::create_dir(&target).unwrap();
        symlink("한 글 it's", t.path().join("near")).unwrap();
        symlink(t.path().join("near"), t.path().join("far")).unwrap();
        for link in ["near", "far"] {
            let followed = std::cell::Cell::new(0);
            let own = |_: &Metadata| {
                followed.set(followed.get() + 1);
                0
            };
            let attrs = Attrs {
                own: &own,
                listed: &|p| (p == target).then_some(0x4_0000),
            };
            assert!(path_marked(Os::Windows, &t.path().join(link), &attrs));
            assert_eq!(followed.get(), 0, "{link}: the target was looked at");
        }
    }

    #[test]
    fn a_listing_is_asked_again_only_where_the_way_of_asking_is_unknown() {
        // (the first error, the second, whether it is asked twice)
        for (first, second, twice) in [
            // FILE_NOT_FOUND, PATH_NOT_FOUND, ACCESS_DENIED, BAD_NETPATH
            (2, 0, false),
            (3, 0, false),
            (5, 0, false),
            (53, 0, false),
            // NOT_SUPPORTED, INVALID_PARAMETER, INVALID_LEVEL
            (50, 2, true),
            (87, 5, true),
            (124, 87, true),
        ] {
            let asked = std::cell::RefCell::new(Vec::new());
            let got: Option<()> = ask_listing(|standard| {
                asked.borrow_mut().push(standard);
                Err(if standard { second } else { first })
            });
            // never an entry that was not found
            assert_eq!(got, None, "{first}");
            let want: &[bool] = if twice { &[false, true] } else { &[false] };
            assert_eq!(*asked.borrow(), want, "{first}");
        }
        assert_eq!(ask_listing(|_| Ok(1)), Some(1));
        let second = |standard| if standard { Ok(2) } else { Err(87) };
        assert_eq!(ask_listing(second), Some(2));
    }
}
