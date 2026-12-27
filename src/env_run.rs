//! Async `.env` file discovery, reading, and conflict-checked atomic saving.
//!
//! Uses [`crate::config::real_config_path`] (follows symlinks to edit the
//! target in place) and [`crate::config::write_atomic_bytes_if`] (preserves
//! existing file permissions such as `0640`; a new file is `0600`).

use std::path::{Path, PathBuf};

use crate::env_guard::{
    ignore_rule, is_env_filename, is_secret_env_name, is_secret_env_path, no_ignore_rule,
};
use crate::i18n::t;

/// A larger file is no settings file; it is not read into the window.
pub(crate) const MAX_BYTES: u64 = 1 << 20;

/// 128-bit digest + byte length used to detect external changes on disk
/// without retaining secret bytes in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentHash {
    h1: u64,
    h2: u64,
    len: usize,
}

impl ContentHash {
    pub fn of(bytes: &[u8]) -> Self {
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
        for &b in bytes {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x0100_0000_01b3);
            h2 = h2
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(u64::from(b) ^ 0xa5);
        }
        Self {
            h1,
            h2,
            len: bytes.len(),
        }
    }
}

/// One `.env*` / `*.env` file discovered in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_secret: bool,
}

/// Loaded content and conflict-detection metadata for one `.env` file.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvSnapshot {
    pub path: PathBuf,
    pub name: String,
    pub is_secret: bool,
    pub exists: bool,
    pub text: String,
    pub base_hash: Option<ContentHash>,
    /// Unix permission mode bits (`0o777` mask) of the target file, if existing on Unix.
    pub mode: Option<u32>,
    /// Where `path` leads, when it is a link.
    pub link_to: Option<PathBuf>,
}

/// (Without the text: it holds the secrets.)
impl std::fmt::Debug for EnvSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvSnapshot")
            .field("path", &self.path)
            .field("exists", &self.exists)
            .finish_non_exhaustive()
    }
}

/// Outcome of an atomic `.env` write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub hash: ContentHash,
    /// True when the write created a file that did not exist before.
    pub created: bool,
}

/// What [`EnvRunner::add_ignore_rule`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// The `.gitignore` the rule belongs in.
    pub file: PathBuf,
    pub rule: String,
    /// False: the line stood there already.
    pub added: bool,
}

/// Why a write failed (never includes secret values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The file changed on disk since it was loaded.
    ChangedOnDisk,
    /// IO or permission failure.
    Io(String),
}

impl WriteError {
    pub fn message(&self) -> String {
        match self {
            WriteError::ChangedOnDisk => crate::i18n::t(
                "외부에서 파일이 바뀜 (r로 다시 읽은 뒤 수정하세요)",
                "File changed on disk (press r to reload first)",
            )
            .to_string(),
            WriteError::Io(e) => e.clone(),
        }
    }
}

/// Ordering for `.env*` tabs: `.env` first, then other secret `.env` files
/// alphabetically, then template files (`.env.example`, etc.) alphabetically.
pub fn sort_env_entries(entries: &mut [EnvFileEntry]) {
    entries.sort_by(|a, b| {
        let rank = |e: &EnvFileEntry| -> u8 {
            if e.name.eq_ignore_ascii_case(".env") {
                0
            } else if e.is_secret {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// What stands at a name, a link not followed. (No `Debug`: the bytes are
/// secrets.)
pub enum At {
    Absent,
    File(Vec<u8>),
    Link,
    /// A folder, a pipe, a socket.
    Other,
}

/// The single steps of putting a profile into the place of `.env`
/// ([`crate::env_profile`]). None of them writes through a link.
pub trait EnvDisk {
    fn look_at(&self, path: &Path) -> Result<At, String>;
    /// The bytes of the regular file that `path` leads to.
    fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String>;
    /// Whether both names lead to one file.
    fn same_file(&self, a: &Path, b: &Path) -> bool;
    /// Atomically, readable by the owner alone whatever was there, and only
    /// while `path` still holds `expected` and `also` says yes.
    fn keep_private(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError>;
    /// Atomically, with the rights of the file there (a new one is private),
    /// and only while `path` still holds `expected` and `also` says yes.
    fn put_in_place(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError>;
    /// A new private file in `dir` that holds `bytes`; no file is replaced.
    fn set_aside(&self, dir: &Path, bytes: &[u8]) -> Result<PathBuf, String>;
    /// Remove what [`Self::set_aside`] made.
    fn discard(&self, path: &Path) -> Result<(), String>;
}

/// Injectable backend for `.env` discovery, reads, and writes (mocked in tests).
pub trait EnvRunner: Send + Sync {
    fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String>;
    fn read(&self, path: &Path) -> Result<EnvSnapshot, String>;
    fn write(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
    ) -> Result<Written, WriteError>;
    /// Only the owner's read and write stay on the file at `path` (also the
    /// owner's execute goes: a `.env` is no program). A link is followed, and
    /// nothing is done unless the mode is still `expected`. `None`: there was
    /// nothing to take. Unix only.
    fn set_private(&self, path: &Path, expected: u32) -> Result<Option<u32>, String>;
    /// Have git ignore the file `rel` of the work tree `repo_top`: a rule in
    /// the nearest `.gitignore` above it, else in a new one at the top.
    fn add_ignore_rule(&self, repo_top: &Path, rel: &Path) -> Result<Added, String>;
    /// The steps of a profile switch on the same files.
    fn disk(&self) -> &dyn EnvDisk;
}

/// Real local filesystem runner.
pub struct LocalEnvRunner;

impl EnvRunner for LocalEnvRunner {
    fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String> {
        let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // (nor the half written file of a save)
            if !is_env_filename(&name) || name.starts_with(".hdir-tmp-") {
                continue;
            }
            let path = entry.path();
            // Follow symlinks to skip directories named `.env`
            if std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                out.push(EnvFileEntry {
                    is_secret: is_secret_env_name(&name),
                    name,
                    path,
                });
            }
        }
        sort_env_entries(&mut out);
        Ok(out)
    }

    fn read(&self, path: &Path) -> Result<EnvSnapshot, String> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".env".into());
        let is_secret = is_secret_env_name(&name);
        match read_bytes(path)? {
            Some(bytes) => {
                let hash = ContentHash::of(&bytes);
                let text = String::from_utf8(bytes).map_err(|_| {
                    t("UTF-8 텍스트 파일이 아님", "File is not valid UTF-8").to_string()
                })?;
                Ok(EnvSnapshot {
                    path: path.to_path_buf(),
                    name,
                    is_secret,
                    exists: true,
                    text,
                    base_hash: Some(hash),
                    mode: file_mode(path),
                    link_to: std::fs::symlink_metadata(path)
                        .is_ok_and(|m| m.file_type().is_symlink())
                        .then(|| std::fs::canonicalize(path).ok())
                        .flatten(),
                })
            }
            None => Ok(EnvSnapshot {
                path: path.to_path_buf(),
                name,
                is_secret,
                exists: false,
                text: String::new(),
                base_hash: None,
                mode: None,
                link_to: None,
            }),
        }
    }

    fn write(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
    ) -> Result<Written, WriteError> {
        write_checked(path, expected, bytes, || {})
    }

    fn set_private(&self, path: &Path, expected: u32) -> Result<Option<u32>, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // the mode is read and changed on the one file that was opened
            let Some((file, meta)) = open_regular(path)? else {
                return Err(t("파일이 없음", "The file is not there").into());
            };
            let mode = meta.permissions().mode() & 0o777;
            if mode != expected {
                return Err(crate::tr!(
                    "그 사이 권한이 {mode:04o}(으)로 바뀜: 바꾸지 않음",
                    "The mode is {mode:04o} by now: left as it is"
                ));
            }
            let now = mode & 0o600;
            if now == mode {
                return Ok(None);
            }
            file.set_permissions(std::fs::Permissions::from_mode(now))
                .map_err(|e| e.to_string())?;
            Ok(Some(now))
        }
        #[cfg(not(unix))]
        {
            let _ = (path, expected);
            Err(t("Unix(macOS·Linux)에서만 지원", "Only supported on Unix").into())
        }
    }

    fn add_ignore_rule(&self, repo_top: &Path, rel: &Path) -> Result<Added, String> {
        add_rule_checked(repo_top, rel, || {})
    }

    fn disk(&self) -> &dyn EnvDisk {
        self
    }
}

impl EnvDisk for LocalEnvRunner {
    fn look_at(&self, path: &Path) -> Result<At, String> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(At::Absent),
            Err(e) => Err(e.to_string()),
            Ok(m) if m.file_type().is_symlink() => Ok(At::Link),
            Ok(m) if !m.is_file() => Ok(At::Other),
            Ok(_) => Ok(read_bytes(path)?.map_or(At::Absent, At::File)),
        }
    }

    fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        #[cfg(unix)]
        // SAFETY: geteuid has no preconditions and cannot fail.
        return read_as(path, unsafe { libc::geteuid() });
        #[cfg(not(unix))]
        read_bytes(path)
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let id = |p| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
            id(a).is_some_and(|a| id(b) == Some(a))
        }
        #[cfg(not(unix))]
        {
            let real = |p| std::fs::canonicalize(p).ok();
            real(a).is_some_and(|a| real(b) == Some(a))
        }
    }

    fn keep_private(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        replace_if_unchanged(self, path, expected, also, |unchanged| {
            crate::config::write_owner_only(path, bytes, unchanged)
        })
    }

    fn put_in_place(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        replace_if_unchanged(self, path, expected, also, |unchanged| {
            crate::config::write_atomic_bytes_with(path, bytes, true, unchanged)
        })
    }

    fn set_aside(&self, dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
        use crate::env_profile::SPARE;
        for n in 0..100 {
            let path = dir.join(match n {
                0 => SPARE.to_string(),
                n => format!("{SPARE}-{n}"),
            });
            match crate::config::create_owner_only(&path, bytes) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(crate::tr!(
            "{SPARE} 파일이 너무 많음",
            "Too many {SPARE} files"
        ))
    }

    fn discard(&self, path: &Path) -> Result<(), String> {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    }
}

/// The bytes that `path` leads to, for the user `euid`. As root, a link that
/// another user made is not followed (as for a save,
/// [`crate::config::real_path_as`]): it could lead to any file of the system.
#[cfg(unix)]
pub(crate) fn read_as(path: &Path, euid: u32) -> Result<Option<Vec<u8>>, String> {
    read_bytes(&crate::config::real_path_as(path, euid)?)
}

/// Run `write`, which replaces `path` (never through a link), only while
/// `path` holds `expected`, is no link, and `also` says yes: looked at first
/// and again right before the rename.
fn replace_if_unchanged(
    disk: &dyn EnvDisk,
    path: &Path,
    expected: Option<ContentHash>,
    also: &dyn Fn() -> bool,
    write: impl FnOnce(&dyn Fn() -> bool) -> Result<bool, String>,
) -> Result<(), WriteError> {
    let mine = || match disk.look_at(path) {
        Ok(At::Absent) => expected.is_none(),
        Ok(At::File(bytes)) => expected == Some(ContentHash::of(&bytes)),
        _ => false,
    };
    let unchanged = || mine() && also();
    if !unchanged() || !write(&unchanged).map_err(WriteError::Io)? {
        return Err(WriteError::ChangedOnDisk);
    }
    Ok(())
}

fn file_mode(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The regular file at `path`, opened; `None`: there is none. Opening never
/// waits, so a pipe cannot hold the worker.
fn open_regular(path: &Path) -> Result<Option<(std::fs::File, std::fs::Metadata)>, String> {
    use crate::cloud::{Asks, Refused, open_here};
    match open_here(path, &Asks::BIDDEN) {
        Ok(opened) => Ok(Some(opened)),
        Err(Refused::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(Refused::Io(e)) => Err(e.to_string()),
        Err(Refused::NotRegular) => Err(t("일반 파일이 아님", "Not a regular file").into()),
        Err(Refused::NotDownloaded) => Err(crate::cloud::not_downloaded_note(false)),
    }
}

/// What is said of a file over [`MAX_BYTES`].
pub(crate) fn too_large() -> String {
    t("1 MiB를 넘는 파일", "File is larger than 1 MiB").into()
}

/// The bytes of the regular file at `path`; `None`: there is none.
pub(crate) fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let Some((file, meta)) = open_regular(path)? else {
        return Ok(None);
    };
    if meta.len() > MAX_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(too_large());
    }
    Ok(Some(bytes))
}

/// [`EnvRunner::write`] on the local disk; `written` runs once the new file is
/// written and not yet in place.
fn write_checked(
    path: &Path,
    expected: Option<ContentHash>,
    bytes: &[u8],
    written: impl FnOnce(),
) -> Result<Written, WriteError> {
    let real = crate::config::real_config_path(path).map_err(WriteError::Io)?;
    let on_disk = || read_bytes(&real).map(|b| b.map(|b| ContentHash::of(&b)));
    if on_disk().map_err(WriteError::Io)? != expected {
        return Err(WriteError::ChangedOnDisk);
    }
    // looked at again right before the rename: the file may have changed while
    // the new one was written
    let unchanged = || {
        written();
        on_disk().is_ok_and(|now| now == expected)
    };
    let private_if_new = is_secret_env_path(path) || is_secret_env_path(&real);
    if !crate::config::write_atomic_bytes_with(&real, bytes, private_if_new, unchanged)
        .map_err(WriteError::Io)?
    {
        return Err(WriteError::ChangedOnDisk);
    }
    Ok(Written {
        hash: ContentHash::of(bytes),
        created: expected.is_none(),
    })
}

/// [`EnvRunner::add_ignore_rule`] on the local disk; `written` as for
/// [`write_checked`].
fn add_rule_checked(repo_top: &Path, rel: &Path, written: impl FnOnce()) -> Result<Added, String> {
    let (folder, within) = gitignore_for(rel, |folder| {
        std::fs::symlink_metadata(repo_top.join(folder).join(".gitignore")).is_ok()
    });
    let file = repo_top.join(folder).join(".gitignore");
    // (a link put there between this look and the write would be followed)
    if std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(t(
            ".gitignore가 링크라 쓰지 않음 (git은 링크를 따라가지 않음)",
            ".gitignore is a link: not written (git does not follow it)",
        )
        .into());
    }
    let rule = ignore_rule(within).ok_or_else(no_ignore_rule)?;
    let existing = read_bytes(&file)?;
    let next = crate::env_sync::append_gitignore_bytes(existing.as_deref(), &rule);
    let added = next.is_some();
    if let Some(next) = next {
        let read = existing.as_deref().map(ContentHash::of);
        write_checked(&file, read, &next, written).map_err(|why| why.message())?;
    }
    Ok(Added { file, rule, added })
}

/// The folder (from the top of the work tree) whose `.gitignore` takes the
/// rule for `rel`: the nearest one above it that `has` one, else the top; and
/// `rel` from there.
fn gitignore_for(rel: &Path, has: impl Fn(&Path) -> bool) -> (&Path, &Path) {
    let folder = rel
        .ancestors()
        .skip(1)
        .find(|folder| has(folder))
        .unwrap_or(Path::new(""));
    (folder, rel.strip_prefix(folder).unwrap_or(rel))
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct Fake {
        files: Mutex<HashMap<PathBuf, Vec<u8>>>,
        modes: Mutex<HashMap<PathBuf, u32>>,
        pub write_error: Mutex<Option<WriteError>>,
        pub read_error: Mutex<Option<String>>,
    }

    impl Fake {
        pub fn with(dir: &Path, pairs: &[(&str, &str)]) -> Arc<Self> {
            let mut map = HashMap::new();
            let mut modes = HashMap::new();
            for &(name, text) in pairs {
                let p = dir.join(name);
                map.insert(p.clone(), text.as_bytes().to_vec());
                modes.insert(p, 0o600);
            }
            Arc::new(Self {
                files: Mutex::new(map),
                modes: Mutex::new(modes),
                write_error: Mutex::new(None),
                read_error: Mutex::new(None),
            })
        }

        pub fn set_mode(&self, path: &Path, mode: u32) {
            self.modes.lock().unwrap().insert(path.to_path_buf(), mode);
        }

        pub fn text(&self, path: &Path) -> Option<String> {
            self.files
                .lock()
                .unwrap()
                .get(path)
                .map(|b| String::from_utf8_lossy(b).into_owned())
        }
    }

    impl EnvRunner for Fake {
        fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String> {
            let files = self.files.lock().unwrap();
            let mut out: Vec<EnvFileEntry> = files
                .keys()
                .filter(|p| p.parent() == Some(dir))
                .filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    is_env_filename(&name).then(|| EnvFileEntry {
                        is_secret: is_secret_env_name(&name),
                        name,
                        path: p.clone(),
                    })
                })
                .collect();
            sort_env_entries(&mut out);
            Ok(out)
        }

        fn read(&self, path: &Path) -> Result<EnvSnapshot, String> {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".env".into());
            let is_secret = is_secret_env_name(&name);
            if let Some(e) = self.read_error.lock().unwrap().clone() {
                return Err(e);
            }
            let files = self.files.lock().unwrap();
            match files.get(path) {
                Some(bytes) => Ok(EnvSnapshot {
                    path: path.to_path_buf(),
                    name,
                    is_secret,
                    exists: true,
                    text: String::from_utf8_lossy(bytes).into_owned(),
                    base_hash: Some(ContentHash::of(bytes)),
                    mode: self.modes.lock().unwrap().get(path).copied(),
                    link_to: None,
                }),
                None => Ok(EnvSnapshot {
                    path: path.to_path_buf(),
                    name,
                    is_secret,
                    exists: false,
                    text: String::new(),
                    base_hash: None,
                    mode: None,
                    link_to: None,
                }),
            }
        }

        fn write(
            &self,
            path: &Path,
            expected: Option<ContentHash>,
            bytes: &[u8],
        ) -> Result<Written, WriteError> {
            if let Some(err) = self.write_error.lock().unwrap().clone() {
                return Err(err);
            }
            let mut files = self.files.lock().unwrap();
            let current = files.get(path).map(|b| ContentHash::of(b));
            if current != expected {
                return Err(WriteError::ChangedOnDisk);
            }
            files.insert(path.to_path_buf(), bytes.to_vec());
            if current.is_none() {
                let m = if is_secret_env_path(path) {
                    0o600
                } else {
                    0o644
                };
                self.modes.lock().unwrap().insert(path.to_path_buf(), m);
            }
            Ok(Written {
                hash: ContentHash::of(bytes),
                created: current.is_none(),
            })
        }

        fn set_private(&self, path: &Path, expected: u32) -> Result<Option<u32>, String> {
            let mut modes = self.modes.lock().unwrap();
            if modes.get(path) != Some(&expected) {
                return Err("the mode has changed".into());
            }
            let now = expected & 0o600;
            if now == expected {
                return Ok(None);
            }
            modes.insert(path.to_path_buf(), now);
            Ok(Some(now))
        }

        fn add_ignore_rule(&self, repo_top: &Path, rel: &Path) -> Result<Added, String> {
            let mut files = self.files.lock().unwrap();
            let (folder, within) = gitignore_for(rel, |folder| {
                files.contains_key(&repo_top.join(folder).join(".gitignore"))
            });
            let target = repo_top.join(folder).join(".gitignore");
            let existing = files.get(&target).map(Vec::as_slice);
            let rule = ignore_rule(within).ok_or_else(no_ignore_rule)?;
            let next = crate::env_sync::append_gitignore_bytes(existing, &rule);
            let added = next.is_some();
            if let Some(next) = next {
                files.insert(target.clone(), next);
            }
            Ok(Added {
                file: target,
                rule,
                added,
            })
        }

        fn disk(&self) -> &dyn EnvDisk {
            self
        }
    }

    impl EnvDisk for Fake {
        fn look_at(&self, path: &Path) -> Result<At, String> {
            Ok(self.read_through(path)?.map_or(At::Absent, At::File))
        }
        fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
            if let Some(e) = self.read_error.lock().unwrap().clone() {
                return Err(e);
            }
            Ok(self.files.lock().unwrap().get(path).cloned())
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            a == b
        }
        fn keep_private(
            &self,
            path: &Path,
            expected: Option<ContentHash>,
            bytes: &[u8],
            _also: &dyn Fn() -> bool,
        ) -> Result<(), WriteError> {
            self.put_in_place(path, expected, bytes, _also)?;
            self.set_mode(path, 0o600);
            Ok(())
        }
        fn put_in_place(
            &self,
            path: &Path,
            expected: Option<ContentHash>,
            bytes: &[u8],
            also: &dyn Fn() -> bool,
        ) -> Result<(), WriteError> {
            if !also() {
                return Err(WriteError::ChangedOnDisk);
            }
            EnvRunner::write(self, path, expected, bytes).map(drop)
        }
        fn set_aside(&self, dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
            let path = dir.join(crate::env_profile::SPARE);
            self.files
                .lock()
                .unwrap()
                .insert(path.clone(), bytes.to_vec());
            self.set_mode(&path, 0o600);
            Ok(path)
        }
        fn discard(&self, path: &Path) -> Result<(), String> {
            self.files.lock().unwrap().remove(path);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn discovers_and_sorts_env_files_skipping_dirs_and_non_env() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".env.example"), "A=\n").unwrap();
        fs::write(t.path().join(".env.local"), "A=1\n").unwrap();
        fs::write(t.path().join(".env"), "A=0\n").unwrap();
        fs::write(t.path().join("prod.env"), "A=2\n").unwrap();
        fs::write(t.path().join("README.md"), "hi\n").unwrap();
        fs::create_dir(t.path().join(".env.dir")).unwrap();

        let list = LocalEnvRunner.discover(t.path()).unwrap();
        let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [".env", ".env.local", "prod.env", ".env.example"]);
        assert!(list[0].is_secret && list[1].is_secret && list[2].is_secret);
        assert!(!list[3].is_secret);
    }

    #[test]
    fn write_detects_external_change_and_rejects_overwrite() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        fs::write(&p, "A=1\n").unwrap();
        let snap = LocalEnvRunner.read(&p).unwrap();

        // External edit happens before our save
        fs::write(&p, "A=external\n").unwrap();
        let err = LocalEnvRunner
            .write(&p, snap.base_hash, b"A=ours\n")
            .unwrap_err();
        assert_eq!(err, WriteError::ChangedOnDisk);
        assert_eq!(fs::read_to_string(&p).unwrap(), "A=external\n");
    }

    #[cfg(unix)]
    #[test]
    fn existing_file_keeps_0640_permissions_and_new_secret_env_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();

        // Existing 0640 file must keep 0640 (e.g. group-readable service .env)
        let existing = t.path().join(".env");
        fs::write(&existing, "A=1\n").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o640)).unwrap();
        let snap = LocalEnvRunner.read(&existing).unwrap();
        LocalEnvRunner
            .write(&existing, snap.base_hash, b"A=2\n")
            .unwrap();
        let mode = fs::metadata(&existing).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "existing permissions must be preserved");

        // Brand-new secret .env is created 0600
        let created = t.path().join(".env.local");
        let snap_new = LocalEnvRunner.read(&created).unwrap();
        assert!(!snap_new.exists && snap_new.base_hash.is_none());
        LocalEnvRunner
            .write(&created, None, b"SECRET=val\n")
            .unwrap();
        let mode = fs::metadata(&created).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "newly created secret .env must be 0600");

        // Brand-new template .env.example is created 0644 (non-secret)
        let example = t.path().join(".env.example");
        LocalEnvRunner.write(&example, None, b"SECRET=\n").unwrap();
        let mode = fs::metadata(&example).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "newly created .env.example must be 0644");
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn set_private_follows_a_link_and_only_takes_rights_away() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("real.env");
        let link = t.path().join(".env");
        fs::write(&target, "A=1\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        for (before, after) in [(0o644, 0o600), (0o440, 0o400), (0o750, 0o600)] {
            set_mode(&target, before);
            let got = LocalEnvRunner.set_private(&link, before);
            assert_eq!(got, Ok(Some(after)), "{before:o}");
            assert_eq!(mode_of(&target), after, "{before:o}");
        }
        for kept in [0o400, 0o600] {
            set_mode(&target, kept);
            assert_eq!(LocalEnvRunner.set_private(&link, kept), Ok(None));
            assert_eq!(mode_of(&target), kept);
        }
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn set_private_leaves_a_mode_that_is_not_the_one_shown() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        fs::write(&p, "A=1\n").unwrap();
        set_mode(&p, 0o660);
        let why = LocalEnvRunner.set_private(&p, 0o640).unwrap_err();
        assert!(why.contains("0660"), "{why}");
        assert_eq!(mode_of(&p), 0o660);
    }

    #[cfg(unix)]
    #[test]
    fn set_private_neither_waits_on_a_pipe_nor_touches_it() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        let made = std::process::Command::new("mkfifo").arg(&p).status();
        assert!(made.unwrap().success());
        set_mode(&p, 0o644);
        let path = p.clone();
        assert!(in_time(move || LocalEnvRunner.set_private(&path, 0o644)).is_err());
        assert_eq!(mode_of(&p), 0o644);
    }

    #[test]
    fn an_ignore_rule_makes_a_new_gitignore_at_the_top_once() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(".gitignore");
        let done = LocalEnvRunner
            .add_ignore_rule(t.path(), Path::new("a/.env"))
            .unwrap();
        assert!(done.added && done.file == file, "{done:?}");
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, format!("{}\n", done.rule));
        let again = LocalEnvRunner
            .add_ignore_rule(t.path(), Path::new("a/.env"))
            .unwrap();
        assert!(!again.added);
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn the_nearest_gitignore_above_the_file_takes_the_rule() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("a/b")).unwrap();
        fs::write(t.path().join(".gitignore"), "top\n").unwrap();
        fs::write(t.path().join("a/.gitignore"), "mid\n").unwrap();
        let done = LocalEnvRunner
            .add_ignore_rule(t.path(), Path::new("a/b/.env"))
            .unwrap();
        assert_eq!(done.file, t.path().join("a/.gitignore"));
        assert_eq!(
            fs::read_to_string(&done.file).unwrap(),
            format!("mid\n{}\n", done.rule)
        );
        assert!(done.rule.ends_with("b/.env") && !done.rule.contains("a/"));
        assert_eq!(
            fs::read_to_string(t.path().join(".gitignore")).unwrap(),
            "top\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_gitignore_that_is_a_link_is_not_written() {
        let t = tempfile::tempdir().unwrap();
        let other = t.path().join("shared-ignore");
        fs::write(&other, "x\n").unwrap();
        fs::create_dir(t.path().join("a")).unwrap();
        let link = t.path().join("a/.gitignore");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let why = LocalEnvRunner
            .add_ignore_rule(t.path(), Path::new("a/.env"))
            .unwrap_err();
        assert!(why.contains("링크") || why.contains("link"), "{why}");
        assert_eq!(fs::read_to_string(&other).unwrap(), "x\n");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!t.path().join(".gitignore").exists(), "nothing else either");
    }

    #[test]
    fn a_gitignore_changed_meanwhile_is_kept() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(".gitignore");
        fs::write(&file, "a\n").unwrap();
        let other = file.clone();
        let done = add_rule_checked(t.path(), Path::new(".env"), move || {
            fs::write(&other, "theirs\n").unwrap();
        });
        assert!(done.is_err(), "{done:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "theirs\n");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_env_edits_target_in_place_and_keeps_symlink() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("real.env");
        let link = t.path().join(".env");
        fs::write(&target, "A=1\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let snap = LocalEnvRunner.read(&link).unwrap();
        LocalEnvRunner
            .write(&link, snap.base_hash, b"A=2\n")
            .unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "A=2\n");
    }

    /// What `job` says, or a panic when it waits for ever.
    #[cfg(unix)]
    fn in_time<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(job()));
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .expect("waits on the pipe")
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_named_env_is_neither_waited_on_nor_replaced() {
        use std::os::unix::fs::FileTypeExt;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        let made = std::process::Command::new("mkfifo").arg(&p).status();
        assert!(made.unwrap().success());
        let read = p.clone();
        assert!(in_time(move || LocalEnvRunner.read(&read)).is_err());
        let write = p.clone();
        let wrote = in_time(move || LocalEnvRunner.write(&write, None, b"A=1\n"));
        assert!(matches!(wrote, Err(WriteError::Io(_))), "{wrote:?}");
        assert!(fs::symlink_metadata(&p).unwrap().file_type().is_fifo());
    }

    #[test]
    fn a_file_over_the_limit_is_refused_and_kept() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        let big = vec![b'#'; 1024 * 1024 + 1];
        fs::write(&p, &big).unwrap();
        assert!(LocalEnvRunner.read(&p).is_err());
        assert!(
            LocalEnvRunner
                .write(&p, Some(ContentHash::of(&big)), b"A=1\n")
                .is_err()
        );
        assert_eq!(fs::read(&p).unwrap().len(), big.len());
        fs::write(&p, &big[1..]).unwrap();
        assert!(LocalEnvRunner.read(&p).is_ok());
    }

    #[test]
    fn a_temporary_file_of_a_save_is_no_tab() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".env"), "A=1\n").unwrap();
        fs::write(t.path().join(".hdir-tmp-1-2-.env"), "A=1\n").unwrap();
        let list = LocalEnvRunner.discover(t.path()).unwrap();
        let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [".env"]);
    }

    #[test]
    fn a_change_made_while_the_new_file_is_written_is_not_lost() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        fs::write(&p, "A=1\n").unwrap();
        let base = Some(ContentHash::of(b"A=1\n"));
        let other = p.clone();
        let err = write_checked(&p, base, b"A=ours\n", move || {
            fs::write(&other, "A=theirs\n").unwrap();
        })
        .unwrap_err();
        assert_eq!(err, WriteError::ChangedOnDisk);
        assert_eq!(fs::read_to_string(&p).unwrap(), "A=theirs\n");
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1, "no temp left");
    }

    #[test]
    fn debug_of_a_snapshot_prints_no_value() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        fs::write(&p, "A=sec1\n").unwrap();
        let shown = format!("{:?}", LocalEnvRunner.read(&p).unwrap());
        assert!(!shown.contains("sec1"), "{shown}");
    }
}
