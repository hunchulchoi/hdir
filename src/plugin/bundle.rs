//! A registry bundle: a folder, a `.zip` or a `.tar.gz` on this computer, or
//! the registry on the internet (`online`). It is not trusted: only what the
//! signed index lists is read, nothing is unpacked, and links are not
//! followed. Blocking, for a worker.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::online::{self, Fetch};
use super::registry::{self, Entry, Index};
use crate::archive_io::{open_regular, zip_eocd_info};
use crate::checksum::Sha256;
use crate::i18n::t;
use crate::net_fails::Failure;
use crate::search_view::escaped;
use crate::update::Ended;

pub(super) const INDEX: &str = "index.json";
pub(super) const SIGNATURE: &str = "index.json.minisig";
pub(super) const MAX_SIGNATURE_BYTES: u64 = 4096;
/// A zip's list of members that is longer is not read.
const MAX_ZIP_LIST_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Folder,
    Zip,
    TarGz,
}

/// The signature check, as [`super::registry_key::verify`].
pub(super) type Verify = fn(&[u8], &str) -> Result<u64, String>;

#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// The archive file, and what it unpacks to.
    pub bytes: u64,
    pub entries: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            bytes: 64 * 1024 * 1024,
            entries: 10_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Bundle {
    pub path: PathBuf,
    pub index: Index,
    kind: Kind,
    /// Where the index is in it: empty, or one folder with its `/`.
    prefix: String,
    limits: Limits,
    /// Where the files come from when the bundle is not on this computer.
    web: Option<Arc<dyn Fetch>>,
    /// What the last fetch of a file that failed says of the internet.
    failure: Arc<Mutex<Option<Failure>>>,
}

/// Why the head of a bundle is not taken.
pub(super) enum HeadError {
    /// The signature is not one over these bytes.
    Unsigned(String),
    /// Signed, and not an index this hdir reads.
    Unreadable(String),
}

/// The index, when the signature is over exactly its bytes and names its
/// serial.
pub(super) fn signed_index(
    index: &[u8],
    signature: &[u8],
    verify: Verify,
) -> Result<Index, HeadError> {
    // the signature over the bytes as they are, before they are read as JSON
    let signature = std::str::from_utf8(signature)
        .map_err(|_| HeadError::Unsigned(t("서명 파일이 아님", "not a signature file").into()))?;
    let serial = verify(index, signature).map_err(HeadError::Unsigned)?;
    let index = registry::parse(index).map_err(HeadError::Unreadable)?;
    if index.serial != serial {
        let body = index.serial;
        return Err(HeadError::Unsigned(crate::tr!(
            "serial이 서로 다름: 서명 {serial}, 목록 {body}",
            "the serials differ: {serial} signed, {body} in the index"
        )));
    }
    Ok(index)
}

pub fn open(path: &Path) -> Result<Bundle, String> {
    open_with(path, super::registry_key::verify, Limits::default())
}

pub(super) fn open_with(path: &Path, verify: Verify, limits: Limits) -> Result<Bundle, String> {
    open_bundle(path, verify, limits).map_err(|why| {
        let path = escaped(&path.to_string_lossy());
        // (a message may have a path in it as it is)
        let why = escaped(&why);
        format!("{path}: {why}")
    })
}

fn open_bundle(path: &Path, verify: Verify, limits: Limits) -> Result<Bundle, String> {
    let kind = kind_of(path, limits)?;
    let (prefix, index, signature) = match kind {
        Kind::Folder => folder_head(path)?,
        _ => archive_head(path, kind, limits)?,
    };
    let index = signed_index(&index, &signature, verify).map_err(|e| {
        let (HeadError::Unsigned(why) | HeadError::Unreadable(why)) = e;
        why
    })?;
    Ok(Bundle {
        path: path.to_path_buf(),
        index,
        kind,
        prefix,
        limits,
        web: None,
        failure: Arc::default(),
    })
}

fn unreadable(e: impl std::fmt::Display) -> String {
    let why = escaped(&e.to_string());
    crate::tr!("읽을 수 없음: {why}", "cannot read: {why}")
}

fn too_big() -> String {
    t("묶음이 너무 큼", "the bundle is too big").into()
}

fn twice(name: &str) -> String {
    let name = escaped(name);
    crate::tr!("같은 이름이 둘: {name}", "a name is there twice: {name}")
}

/// The bundle is not what was signed.
fn damaged(name: &str) -> String {
    let name = escaped(name);
    crate::tr!(
        "묶음이 손상됐거나 바뀜: {name}의 크기나 SHA-256이 목록과 다름",
        "the bundle is damaged or altered: {name} has not the index's size or SHA-256"
    )
}

fn missing(name: &str) -> String {
    let name = escaped(name);
    crate::tr!("묶음에 없음: {name}", "not in the bundle: {name}")
}

/// [`open_regular`], whose message has the path as it is.
fn open_file(path: &Path) -> Result<fs::File, String> {
    open_regular(path).map_err(|why| escaped(&why))
}

fn kind_of(path: &Path, limits: Limits) -> Result<Kind, String> {
    if fs::metadata(path).map_err(unreadable)?.is_dir() {
        return Ok(Kind::Folder);
    }
    let file = open_file(path)?;
    if file.metadata().map_err(unreadable)?.len() > limits.bytes {
        return Err(too_big());
    }
    let mut magic = Vec::new();
    file.take(2).read_to_end(&mut magic).map_err(unreadable)?;
    match magic.as_slice() {
        b"PK" => Ok(Kind::Zip),
        [0x1f, 0x8b] => Ok(Kind::TarGz),
        _ => Err(t(
            "폴더, zip, tar.gz 중 하나가 아님",
            "not a folder, a zip or a tar.gz",
        )
        .into()),
    }
}

/// `r` up to one byte over `cap`, so that whoever asked can tell.
fn read_upto(r: impl Read, cap: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    r.take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    Ok(bytes)
}

/// At most `cap` bytes of `r`; more is an error.
fn read_capped(r: impl Read, cap: u64) -> Result<Vec<u8>, String> {
    let bytes = read_upto(r, cap)?;
    if bytes.len() as u64 > cap {
        return Err(too_big());
    }
    Ok(bytes)
}

/// The file `name` (parts with `/`) under `root`; no link on the way.
fn folder_file(root: &Path, name: &str, cap: u64) -> Result<Vec<u8>, String> {
    let mut path = root.to_path_buf();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let meta = fs::symlink_metadata(&path).map_err(|_| missing(name))?;
        let right = match parts.peek() {
            Some(_) => meta.is_dir(),
            None => meta.is_file(),
        };
        if !right {
            return Err(missing(name));
        }
        if parts.peek().is_none() && meta.len() > cap {
            return Err(damaged(name));
        }
    }
    read_capped(open_file(&path)?, cap)
}

type Head = (String, Vec<u8>, Vec<u8>);

fn folder_head(root: &Path) -> Result<Head, String> {
    let has = |dir: &Path| fs::symlink_metadata(dir.join(INDEX)).is_ok();
    let mut prefixes = Vec::new();
    if has(root) {
        prefixes.push(String::new());
    } else {
        for entry in fs::read_dir(root).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let real = entry.file_type().is_ok_and(|t| t.is_dir());
            if real
                && has(&entry.path())
                && let Some(name) = entry.file_name().to_str()
            {
                prefixes.push(format!("{name}/"));
            }
        }
    }
    let prefix = only(prefixes)?;
    let file = |name: &str, cap| folder_file(root, &format!("{prefix}{name}"), cap);
    let index = file(INDEX, registry::MAX_INDEX_BYTES)?;
    let signature = file(SIGNATURE, MAX_SIGNATURE_BYTES)?;
    Ok((prefix, index, signature))
}

fn only(mut prefixes: Vec<String>) -> Result<String, String> {
    match prefixes.len() {
        1 => Ok(prefixes.remove(0)),
        0 => Err(missing(INDEX)),
        _ => Err(two_folders()),
    }
}

fn two_folders() -> String {
    t(
        "index.json이 있는 폴더가 둘 이상",
        "more than one folder has an index.json",
    )
    .into()
}

/// The size cap of `name` as the index or its signature: at the top or one
/// folder down.
fn head_name(name: &str) -> Option<u64> {
    let (folder, file) = name.split_once('/').unwrap_or(("-", name));
    if folder.is_empty() || folder == "." || folder == ".." || folder.contains('\\') {
        return None;
    }
    match file {
        INDEX => Some(registry::MAX_INDEX_BYTES),
        SIGNATURE => Some(MAX_SIGNATURE_BYTES),
        _ => None,
    }
}

fn archive_head(path: &Path, kind: Kind, limits: Limits) -> Result<Head, String> {
    let mut found = BTreeMap::new();
    walk(path, kind, limits, head_name, |name, bytes| {
        if head_name(name).is_some_and(|cap| bytes.len() as u64 > cap) {
            return Err(too_big());
        }
        // one folder only: the others are not even read, however many
        if let Some((_, file)) = name.split_once('/') {
            let elsewhere = |other: &String| {
                other != name && other.split_once('/').is_some_and(|(_, f)| f == file)
            };
            if found.keys().any(elsewhere) {
                return Err(two_folders());
            }
        }
        match found.insert(name.to_string(), bytes) {
            Some(_) => Err(twice(name)),
            None => Ok(()),
        }
    })?;
    let prefix = match found.contains_key(INDEX) {
        true => String::new(),
        false => only(
            found
                .keys()
                .filter_map(|n| n.strip_suffix(INDEX))
                .filter(|p| p.ends_with('/'))
                .map(str::to_string)
                .collect(),
        )?,
    };
    let mut take = |file: &str| {
        let name = format!("{prefix}{file}");
        found.remove(&name).ok_or_else(|| missing(&name))
    };
    let index = take(INDEX)?;
    let signature = take(SIGNATURE)?;
    Ok((prefix, index, signature))
}

/// Gives `got` every regular file of the archive that `want` has a size cap
/// for, cut one byte over it. Links, devices and the like are as if they were not there.
fn walk(
    path: &Path,
    kind: Kind,
    limits: Limits,
    want: impl Fn(&str) -> Option<u64>,
    mut got: impl FnMut(&str, Vec<u8>) -> Result<(), String>,
) -> Result<(), String> {
    let mut file = open_file(path)?;
    // `git archive` and `tar c .` write `./` before a name
    let plain = |name: &str| name.strip_prefix("./").unwrap_or(name).to_string();
    if kind == Kind::Zip {
        // the whole list is read into memory: look at its size first
        let said = zip_eocd_info(&mut file);
        if let Some((entries, list)) = said
            && (entries > limits.entries || list > MAX_ZIP_LIST_BYTES)
        {
            return Err(too_big());
        }
        let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(unreadable)?;
        if zip.len() as u64 > limits.entries {
            return Err(too_big());
        }
        // the crate keeps one of those with the same name
        if said.is_some_and(|(entries, _)| entries != zip.len() as u64) {
            return Err(t(
                "zip에 같은 이름의 항목이 있음",
                "the zip has a name more than once",
            )
            .into());
        }
        let mut wanted = Vec::new();
        let mut total = 0u64;
        for i in 0..zip.len() {
            let e = zip.by_index_raw(i).map_err(unreadable)?;
            total = total.saturating_add(e.size());
            let kind = e.unix_mode().unwrap_or(0) & 0o170000;
            if e.is_dir() || e.is_symlink() || !matches!(kind, 0 | 0o100000) {
                continue;
            }
            let Ok(name) = e.name() else {
                continue;
            };
            let name = plain(&name);
            if let Some(cap) = want(&name) {
                wanted.push((i, name, cap));
            }
        }
        // what it says it unpacks to, and below what really comes
        if total > limits.bytes {
            return Err(too_big());
        }
        let mut left = limits.bytes;
        for (i, name, cap) in wanted {
            let data = zip.by_index(i).map_err(unreadable)?;
            let bytes = read_upto(data, cap.min(left))?;
            left = left.checked_sub(bytes.len() as u64).ok_or_else(too_big)?;
            got(&name, bytes)?;
        }
        return Ok(());
    }
    let stream = Capped {
        inner: flate2::read::GzDecoder::new(BufReader::new(file)),
        left: limits.bytes,
    };
    let mut tar = tar::Archive::new(stream);
    for (i, e) in tar.entries().map_err(unreadable)?.enumerate() {
        let e = e.map_err(unreadable)?;
        if i as u64 >= limits.entries {
            return Err(too_big());
        }
        let kind = e.header().entry_type();
        if !matches!(kind, tar::EntryType::Regular | tar::EntryType::Continuous) {
            continue;
        }
        let Ok(name) = std::str::from_utf8(&e.path_bytes()).map(plain) else {
            continue;
        };
        if let Some(cap) = want(&name) {
            got(&name, read_upto(e, cap)?)?;
        }
    }
    Ok(())
}

/// Ends with an error once more than `left` bytes have come.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other(too_big()))?;
        Ok(n)
    }
}

impl Bundle {
    /// The registry itself, `index` of it checked already.
    pub(super) fn online(web: Arc<dyn Fetch>, index: Index) -> Bundle {
        Bundle {
            path: PathBuf::new(),
            index,
            kind: Kind::Folder,
            prefix: String::new(),
            limits: Limits::default(),
            web: Some(web),
            failure: Arc::default(),
        }
    }

    /// Why the files of the registry last did not come, for `net_fails`.
    pub(super) fn failure(&self) -> Option<Failure> {
        self.failure.lock().ok().and_then(|f| *f)
    }

    fn failed(&self, why: Failure) {
        if let Ok(mut failure) = self.failure.lock() {
            *failure = Some(why);
        }
    }

    /// This bundle with the files of `entry` in memory, fetched and checked,
    /// so that nobody who holds a lock waits for the internet. A bundle on
    /// this computer is as it is.
    pub(super) fn prefetched(&self, entry: &Entry) -> Result<Bundle, String> {
        if self.web.is_none() {
            return Ok(self.clone());
        }
        let files = self.read(entry)?;
        let names = entry.files.iter().map(|f| {
            let name = format!("{}{}/{}", self.prefix, entry.dir, f.path);
            (name, f.size)
        });
        let held = names.map(|(name, _)| name).zip(files).collect();
        Ok(Bundle {
            web: Some(Arc::new(Held(held))),
            ..self.clone()
        })
    }

    /// The bytes of the entry's files, in its order, each with the size and
    /// the SHA-256 the index gives. All of them, or an error.
    pub fn read(&self, entry: &Entry) -> Result<Vec<Vec<u8>>, String> {
        let names: Vec<String> = entry
            .files
            .iter()
            .map(|f| format!("{}{}/{}", self.prefix, entry.dir, f.path))
            .collect();
        let cap = |name: &str| {
            let at = names.iter().position(|n| n == name)?;
            Some(entry.files[at].size)
        };
        let files: Vec<Vec<u8>> = match (&self.web, self.kind) {
            (Some(web), _) => {
                let begun = web.now();
                let mut files = Vec::with_capacity(names.len());
                for (name, f) in names.iter().zip(&entry.files) {
                    // (each has a limit of its own, which many slow ones keep)
                    if web.now().saturating_duration_since(begun) >= online::ALL_FILES {
                        self.failed(Failure::of_curl(Ended::Late));
                        return Err(online::too_slow(files.len(), names.len()));
                    }
                    files.push(web.get(name, f.size).map_err(|ended| {
                        self.failed(Failure::of_curl(ended));
                        online::file_not_fetched(name, ended)
                    })?);
                }
                files
            }
            (None, Kind::Folder) => names
                .iter()
                .zip(&entry.files)
                .map(|(name, f)| folder_file(&self.path, name, f.size))
                .collect::<Result<_, _>>()?,
            (None, kind) => {
                let mut found = BTreeMap::new();
                walk(
                    &self.path,
                    kind,
                    self.limits,
                    cap,
                    |name, bytes| match found.insert(name.to_string(), bytes) {
                        Some(_) => Err(twice(name)),
                        None => Ok(()),
                    },
                )?;
                names
                    .iter()
                    .map(|n| found.remove(n).ok_or_else(|| missing(n)))
                    .collect::<Result<_, _>>()?
            }
        };
        for ((name, f), bytes) in names.iter().zip(&entry.files).zip(&files) {
            let mut sha = Sha256::new();
            sha.update(bytes);
            if bytes.len() as u64 != f.size || sha.finalize_hex() != f.sha256 {
                return Err(match self.web {
                    Some(_) => {
                        self.failed(Failure::Answered);
                        online::changing(name)
                    }
                    None => damaged(name),
                });
            }
        }
        Ok(files)
    }
}

/// Files that have come already.
#[derive(Debug)]
struct Held(BTreeMap<String, Vec<u8>>);

impl Fetch for Held {
    fn get(&self, path: &str, _: u64) -> Result<Vec<u8>, Ended> {
        // (none is missing: they are those of the entry that was read)
        self.0.get(path).cloned().ok_or(Ended::Unread)
    }
}

#[cfg(test)]
mod tests;
