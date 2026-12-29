//! Putting a plugin of a bundle into the config folder, and updating it
//! (docs/plugin-registry.md 5 and 6). Nothing is run and nothing is allowed:
//! hdir asks before the first run, and again after an update. Blocking.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::bundle::Bundle;
use super::registry::{self, Entry, Here, Record, SOURCE};
use super::{approval, check, drawable};
use crate::checksum::Sha256;
use crate::file_lock::FileLock;
use crate::fs_ops::rename_noreplace;
use crate::i18n::t;
use crate::update::Version;

const MAX_STATE_BYTES: u64 = 1024 * 1024;
/// A plugin folder with more in it is taken as edited without reading it all.
const MAX_WALKED: usize = 200;
/// How often the new folder is moved in: on Windows a scanner may hold a file
/// that was just written.
const TRIES: u32 = if cfg!(windows) { 5 } else { 1 };

#[derive(Default, Serialize, Deserialize)]
struct Installs {
    #[serde(default)]
    plugin: Vec<Record>,
}

#[derive(Default, Serialize, Deserialize)]
struct Seen {
    #[serde(default)]
    registry: Vec<SeenRow>,
}

#[derive(Serialize, Deserialize)]
struct SeenRow {
    source: String,
    serial: u64,
}

pub fn records_file(config_dir: &Path) -> PathBuf {
    config_dir.join("plugin-installs.toml")
}

pub fn seen_file(config_dir: &Path) -> PathBuf {
    config_dir.join("plugin-registry.toml")
}

fn staging_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("plugin-staging")
}

fn shown(path: &Path) -> String {
    drawable(&path.to_string_lossy())
}

fn cannot(path: &Path, why: impl std::fmt::Display) -> String {
    let path = shown(path);
    let why = drawable(&why.to_string());
    format!("{path}: {why}")
}

/// A state file of hdir: not there is empty. One that another may have written,
/// or that is not understood, is an error and is left as it is.
fn state<T: DeserializeOwned + Default>(file: &Path) -> Result<T, String> {
    #[cfg(unix)]
    if approval::exposed_file(file).is_some() {
        let file = shown(file);
        return Err(crate::tr!(
            "주인이 다르거나 남이 쓸 수 있어 읽지 않음: {file}",
            "another's, or others can write it, not read: {file}"
        ));
    }
    match fs::metadata(file) {
        Ok(m) if m.is_file() && m.len() <= MAX_STATE_BYTES => {}
        Err(e) if crate::config::no_file(file, &e) => return Ok(T::default()),
        Err(e) => return Err(cannot(file, e)),
        Ok(_) => {
            return Err(cannot(
                file,
                t("너무 크거나 파일이 아님", "too big or no file"),
            ));
        }
    }
    let text = fs::read_to_string(file).map_err(|e| cannot(file, e))?;
    toml::from_str(&text).map_err(|e| cannot(file, e.message()))
}

fn save_state<T: Serialize>(config_dir: &Path, file: &Path, value: &T) -> Result<(), String> {
    let text = toml::to_string(value).map_err(|e| cannot(file, e))?;
    crate::config::make_dir(config_dir)
        .and_then(|()| crate::config::write_through(file, &text))
        .map_err(|why| cannot(file, why))
}

/// The install records; an error when the file may not be believed.
pub fn records(config_dir: &Path) -> Result<Vec<Record>, String> {
    let mut all: Installs = state(&records_file(config_dir))?;
    // a name is joined into paths: only those that could have been installed
    all.plugin.retain(|r| registry::valid_name(&r.name));
    Ok(all.plugin)
}

/// The largest serial taken from `source` so far.
pub fn seen_serial(config_dir: &Path, source: &str) -> Result<Option<u64>, String> {
    let seen: Seen = state(&seen_file(config_dir))?;
    Ok(seen
        .registry
        .iter()
        .filter(|r| r.source == source)
        .map(|r| r.serial)
        .max())
}

pub fn remember_serial(config_dir: &Path, source: &str, serial: u64) -> Result<(), String> {
    if seen_serial(config_dir, source)?.is_some_and(|seen| seen >= serial) {
        return Ok(());
    }
    let file = seen_file(config_dir);
    let mut seen: Seen = state(&file)?;
    seen.registry.retain(|r| r.source != source);
    seen.registry.push(SeenRow {
        source: source.into(),
        serial,
    });
    save_state(config_dir, &file, &seen)
}

/// Path to SHA-256 of what is in `dir`; `None` for what is no small file. No
/// link is followed.
fn walk(
    dir: &Path,
    under: &str,
    found: &mut BTreeMap<String, Option<String>>,
) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| cannot(dir, e))? {
        let entry = entry.map_err(|e| cannot(dir, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // (the Finder writes these by itself)
        if name == ".DS_Store" {
            continue;
        }
        if found.len() >= MAX_WALKED {
            return Ok(());
        }
        let name = format!("{under}{name}");
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| cannot(&path, e))?;
        // (a listed path has at most three parts)
        if kind.is_dir() && name.matches('/').count() < 2 {
            walk(&path, &format!("{name}/"), found)?;
            continue;
        }
        let small = kind.is_file()
            && entry
                .metadata()
                .is_ok_and(|m| m.len() <= registry::MAX_FILE_BYTES);
        let hash = match small {
            true => {
                let mut sha = Sha256::new();
                sha.update(&fs::read(&path).map_err(|e| cannot(&path, e))?);
                Some(sha.finalize_hex())
            }
            false => None,
        };
        found.insert(name, hash);
    }
    Ok(())
}

/// The files of `dir` that are not as `record` has them: changed, added or
/// gone.
pub fn edited(dir: &Path, record: &Record) -> Result<Vec<String>, String> {
    let mut found = BTreeMap::new();
    walk(dir, "", &mut found)?;
    let mut changed: Vec<String> = found
        .iter()
        // (what has no hash is never the record's)
        .filter(|(name, hash)| hash.is_none() || hash.as_ref() != record.files.get(*name))
        .map(|(name, _)| name.clone())
        .collect();
    let gone = record.files.keys().filter(|n| !found.contains_key(*n));
    changed.extend(gone.cloned());
    changed.sort();
    Ok(changed)
}

pub fn plugin_dir(config_dir: &Path, name: &str) -> PathBuf {
    config_dir.join("plugins").join(name)
}

/// Drop the records of plugins whose folder is gone; their names.
pub fn forget_gone(config_dir: &Path) -> Result<Vec<String>, String> {
    if records(config_dir)?.is_empty() {
        return Ok(Vec::new());
    }
    let (_lock, _) = prepare(config_dir)?;
    // (a `plugins` that leads nowhere just now says nothing of what is in it)
    if !config_dir.join("plugins").is_dir() {
        return Ok(Vec::new());
    }
    let gone = |r: &Record| {
        fs::symlink_metadata(plugin_dir(config_dir, &r.name))
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    let (gone, plugin): (Vec<_>, Vec<_>) = records(config_dir)?.into_iter().partition(gone);
    if !gone.is_empty() {
        save_state(config_dir, &records_file(config_dir), &Installs { plugin })?;
    }
    Ok(gone.into_iter().map(|r| r.name).collect())
}

/// The fingerprint of a plugin that has an install record, with what the
/// record says of its files: an update then changes it even where it changed
/// no file the fingerprint has, and a yes an open window keeps ends with it.
pub(super) fn with_record(config_dir: &Path, dir: &Path, print: String) -> String {
    if dir.parent() != Some(config_dir.join("plugins").as_path()) {
        return print;
    }
    let files = match records(config_dir) {
        Ok(all) => {
            let name = dir.file_name().unwrap_or_default();
            match all.into_iter().find(|r| name == r.name.as_str()) {
                Some(r) => r.files,
                None => return print,
            }
        }
        // what was installed cannot be told: ask
        Err(_) => BTreeMap::new(),
    };
    let mut sha = Sha256::new();
    sha.update(print.as_bytes());
    for (path, hash) in files {
        // (neither has a line end)
        sha.update(format!("\n{path}\n{hash}").as_bytes());
    }
    sha.finalize_hex()
}

/// What the plugins folder has under `name`, for [`super::registry::status`].
pub fn here<'a>(config_dir: &Path, records: &'a [Record], name: &str) -> Here<'a> {
    let dir = plugin_dir(config_dir, name);
    let meta = match fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Here::Absent,
        Err(_) => return Here::Own,
    };
    match records.iter().find(|r| r.name == name) {
        None => Here::Own,
        Some(record) => Here::Installed {
            record,
            // a link in the folder's place is the user's doing too
            edited: !meta.is_dir() || !edited(&dir, record).is_ok_and(|c| c.is_empty()),
        },
    }
}

fn folder_builder() -> fs::DirBuilder {
    #[allow(unused_mut)]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
    b
}

/// 0755 or 0644, whatever the umask: what `trust` asks for.
fn set_mode(path: &Path, exec: bool) -> Result<(), String> {
    chmod(path, if exec { 0o755 } else { 0o644 })
}

fn chmod(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| cannot(path, e))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// `plugin-staging` is the user's alone: nothing in it is run, and nobody
/// else may put something there that would be moved to `plugins`.
fn own_staging(staging: &Path) -> Result<(), String> {
    match folder_builder().create(staging) {
        Ok(()) => chmod(staging, 0o700)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(cannot(staging, e)),
    }
    let meta = fs::symlink_metadata(staging).map_err(|e| cannot(staging, e))?;
    if !meta.is_dir() {
        return Err(cannot(staging, t("폴더가 아님", "not a folder")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: a plain syscall
        let own = unsafe { libc::geteuid() };
        if super::trust::exposed((meta.uid(), meta.gid()), meta.mode(), own).is_some() {
            return Err(cannot(
                staging,
                t(
                    "주인이 다르거나 남이 쓸 수 있어 쓰지 않음",
                    "another's, or others can write it, not used",
                ),
            ));
        }
    }
    chmod(staging, 0o700)
}

/// The folders there are to be, and this hdir alone in them.
fn prepare(config_dir: &Path) -> Result<(FileLock, Vec<String>), String> {
    crate::config::make_dir(config_dir).map_err(|why| cannot(config_dir, why))?;
    let staging = staging_dir(config_dir);
    own_staging(&staging)?;
    let plugins = config_dir.join("plugins");
    match folder_builder().create(&plugins) {
        Ok(()) => set_mode(&plugins, true)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(cannot(&plugins, e)),
    }
    let path = staging.join(".lock");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| cannot(&path, e))?;
    file.try_lock().map_err(|_| {
        t(
            "다른 hdir가 플러그인을 넣는 중",
            "another hdir is installing a plugin",
        )
        .to_string()
    })?;
    let lock = FileLock::new(file);
    let warnings = clean_staging(config_dir);
    Ok((lock, warnings))
}

fn usable(entry: &Entry, hdir: Version) -> Result<(), String> {
    let name = &entry.name;
    if let Some(why) = &entry.withdrawn {
        return Err(crate::tr!(
            "{name}: 철회됨 ({why})",
            "{name}: withdrawn ({why})"
        ));
    }
    if entry.old_format() {
        let api = entry.plugin_api;
        return Err(crate::tr!(
            "{name}: 옛 플러그인 형식 (api = {api})",
            "{name}: an older plugin format (api = {api})"
        ));
    }
    if entry.needs_newer(hdir) {
        return Err(crate::tr!(
            "{name}: 더 새 hdir가 필요함",
            "{name}: needs a newer hdir"
        ));
    }
    Ok(())
}

/// The plugin in a folder of its own under `plugin-staging`: every file with
/// the size and hash of the index, and usable. Gone when dropped.
fn stage(config_dir: &Path, bundle: &Bundle, entry: &Entry) -> Result<tempfile::TempDir, String> {
    let files = bundle.read(entry)?;
    let staging = staging_dir(config_dir);
    let tmp = tempfile::Builder::new()
        .prefix("hdir-")
        .tempdir_in(&staging)
        .map_err(|e| cannot(&staging, e))?;
    // closed until it is moved to `plugins`
    chmod(tmp.path(), 0o700)?;
    for (f, bytes) in entry.files.iter().zip(files) {
        let mut path = tmp.path().to_path_buf();
        let mut parts = f.path.split('/').peekable();
        while let Some(part) = parts.next() {
            path.push(part);
            if parts.peek().is_none() {
                break;
            }
            match folder_builder().create(&path) {
                Ok(()) => set_mode(&path, true)?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(cannot(&path, e)),
            }
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|e| cannot(&path, e))?;
        set_mode(&path, f.exec)?;
    }
    // what `hdir plugin check` says of it
    let report = check::check(tmp.path());
    if !report.ok {
        let name = &entry.name;
        let why = report.text.trim_end();
        return Err(crate::tr!(
            "{name}: 쓸 수 없는 플러그인\n{why}",
            "{name}: the plugin cannot be used\n{why}"
        ));
    }
    Ok(tmp)
}

fn record_of(entry: &Entry, serial: u64) -> Record {
    Record {
        name: entry.name.clone(),
        source: SOURCE.into(),
        version: entry.version.to_string(),
        serial,
        files: entry.hashes(),
    }
}

fn save_record(config_dir: &Path, records: &[Record], record: Record) -> Result<(), String> {
    let mut plugin: Vec<Record> = records.to_vec();
    plugin.retain(|r| r.name != record.name);
    plugin.push(record);
    save_state(config_dir, &records_file(config_dir), &Installs { plugin })
}

/// What is to be said of the plugin where it now is: a `plugins` folder that
/// others can write, for one.
fn after(config_dir: &Path, bundle: &Bundle, name: &str, mut warnings: Vec<String>) -> Done {
    let report = check::check(&plugin_dir(config_dir, name));
    if !report.ok {
        warnings.push(report.text.trim_end().to_string());
    }
    if let Err(why) = remember_serial(config_dir, SOURCE, bundle.index.serial) {
        warnings.push(why);
    }
    Done { warnings }
}

/// What is to be said besides.
#[derive(Debug)]
pub struct Done {
    pub warnings: Vec<String>,
}

pub fn install(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
) -> Result<Done, String> {
    install_with(config_dir, bundle, entry, hdir, save_record)
}

type Save = fn(&Path, &[Record], Record) -> Result<(), String>;

fn install_with(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
    save: Save,
) -> Result<Done, String> {
    usable(entry, hdir)?;
    let (_lock, cleared) = prepare(config_dir)?;
    let records = records(config_dir)?;
    seen_serial(config_dir, SOURCE)?;
    let dest = plugin_dir(config_dir, &entry.name);
    let there = || {
        let dir = shown(&dest);
        crate::tr!(
            "이미 있어 그대로 둠: {dir}",
            "it is there already and was left alone: {dir}"
        )
    };
    if fs::symlink_metadata(&dest).is_ok() {
        return Err(there());
    }
    let staged = stage(config_dir, bundle, entry)?;
    approval::forget(config_dir, &dest)?;
    set_mode(staged.path(), true)?;
    retried(TRIES, || rename_noreplace(staged.path(), &dest)).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => there(),
        _ => cannot(&dest, e),
    })?;
    let record = record_of(entry, bundle.index.serial);
    if let Err(why) = save(config_dir, &records, record) {
        // no plugin without its record
        let _ = rename_noreplace(&dest, staged.path());
        return Err(why);
    }
    Ok(after(config_dir, bundle, &entry.name, cleared))
}

#[derive(Debug)]
pub enum Updated {
    Updated(Done),
    /// The index has the files that are installed.
    Current,
}

/// `overwrite`: the user's changes to the plugin may be lost.
pub fn update(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
    overwrite: bool,
) -> Result<Updated, String> {
    update_with(config_dir, bundle, entry, hdir, overwrite, save_record)
}

fn update_with(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
    overwrite: bool,
    save: Save,
) -> Result<Updated, String> {
    let (_lock, cleared) = prepare(config_dir)?;
    let records = records(config_dir)?;
    seen_serial(config_dir, SOURCE)?;
    let name = &entry.name;
    let dest = plugin_dir(config_dir, name);
    let record = records.iter().find(|r| r.name == *name);
    let record = match (record, fs::symlink_metadata(&dest)) {
        (Some(record), Ok(m)) if m.is_dir() => record,
        (None, Ok(_)) => {
            return Err(crate::tr!(
                "{name}: 저장소에서 넣은 것이 아님 (바꾸려면 그 폴더를 지우고 install)",
                "{name}: not installed from the registry (to replace it, remove the folder and install)"
            ));
        }
        (Some(_), Ok(_)) => {
            return Err(cannot(&dest, t("폴더가 아님", "not a folder")));
        }
        _ => {
            return Err(crate::tr!(
                "{name}: 설치되어 있지 않음 (install을 쓸 것)",
                "{name}: not installed (use install)"
            ));
        }
    };
    let serial = bundle.index.serial;
    if serial < record.serial {
        let installed = record.serial;
        return Err(crate::tr!(
            "{name}: 설치한 것(serial {installed})보다 오래된 묶음(serial {serial})",
            "{name}: the bundle (serial {serial}) is older than what is installed (serial {installed})"
        ));
    }
    if record.files == entry.hashes() {
        // so that a bundle from between does not take it back
        save_record(config_dir, &records, record_of(entry, serial))?;
        remember_serial(config_dir, SOURCE, serial)?;
        return Ok(Updated::Current);
    }
    usable(entry, hdir)?;
    let changed = edited(&dest, record)?;
    if !changed.is_empty() && !overwrite {
        let changed: Vec<String> = changed.iter().map(|f| drawable(f)).collect();
        let changed = changed.join(", ");
        return Err(crate::tr!(
            "{name}: 직접 고친 파일이 있어 그대로 둠: {changed}\n버려도 되면 --overwrite-edited",
            "{name}: left alone, you changed: {changed}\n--overwrite-edited throws the changes away"
        ));
    }
    let staged = stage(config_dir, bundle, entry)?;
    approval::forget(config_dir, &dest)?;
    set_mode(staged.path(), true)?;
    let old = staging_dir(config_dir).join(format!("{name}.old"));
    swap(staged.path(), &dest, &old, TRIES, rename_noreplace).map_err(|e| cannot(&dest, e))?;
    if let Err(why) = save(config_dir, &records, record_of(entry, serial)) {
        if rename_noreplace(&dest, staged.path()).is_ok() {
            let _ = rename_noreplace(&old, &dest);
        }
        return Err(why);
    }
    discard(config_dir, &old);
    Ok(Updated::Updated(after(config_dir, bundle, name, cleared)))
}

/// `rename` up to `tries` times, 100 ms apart. A name that is taken stays so.
fn retried(tries: u32, mut rename: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut moved = rename();
    for _ in 1..tries {
        match &moved {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {}
            _ => break,
        }
        std::thread::sleep(Duration::from_millis(100));
        moved = rename();
    }
    moved
}

/// `dest` goes to `old` and `new` to `dest`; when that fails `old` goes back.
fn swap(
    new: &Path,
    dest: &Path,
    old: &Path,
    tries: u32,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    rename(dest, old)?;
    retried(tries, || rename(new, dest)).inspect_err(|_| {
        // (where this fails too, `clean_staging` brings it back when it is
        // as installed)
        let _ = rename(old, dest);
    })
}

/// Delete a folder that was moved aside. Under another name first: one that
/// ends in `.old` is taken for an update that was interrupted, and would be
/// put back where its delete failed and the plugin was removed since.
fn discard(config_dir: &Path, aside: &Path) {
    let trash = tempfile::Builder::new()
        .prefix("hdir-")
        .tempdir_in(staging_dir(config_dir));
    let moved = trash
        .as_ref()
        .is_ok_and(|t| rename_noreplace(aside, &t.path().join("old")).is_ok());
    if !moved {
        let _ = fs::remove_dir_all(aside);
    }
}

/// Staging folders of hdir that are left over. A plugin that was moved aside
/// and has no new one in its place goes back, when it is whole: as its record
/// has it. What is to be told of those that were not.
fn clean_staging(config_dir: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    // (not readable: nothing is put back and nothing of a plugin deleted)
    let records = records(config_dir).ok();
    let Ok(entries) = fs::read_dir(staging_dir(config_dir)) else {
        return warnings;
    };
    for entry in entries.flatten() {
        // (the type of the entry itself: a link is left alone)
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        let aside = name
            .strip_suffix(".old")
            .filter(|n| registry::valid_name(n));
        if let Some(plugin) = aside {
            let dest = plugin_dir(config_dir, plugin);
            if fs::symlink_metadata(&dest).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                let Some(records) = &records else {
                    continue;
                };
                let record = records.iter().find(|r| r.name == plugin);
                match record.map(|r| edited(&path, r)) {
                    Some(Ok(changed)) if changed.is_empty() => {
                        let _ = rename_noreplace(&path, &dest);
                        continue;
                    }
                    // (it cannot be looked at just now: left for later)
                    Some(Err(why)) => {
                        warnings.push(why);
                        continue;
                    }
                    _ => {
                        warnings.push(crate::tr!(
                            "{plugin}: 업데이트가 끊겨 남은 폴더가 설치 기록과 달라 되돌리지 않고 지움 (다시 install 할 것)",
                            "{plugin}: what an interrupted update left is not as installed, deleted rather than put back (install it again)"
                        ));
                    }
                }
            }
        }
        if aside.is_some() {
            discard(config_dir, &path);
        } else if name.starts_with("hdir-") {
            let _ = fs::remove_dir_all(&path);
        }
    }
    warnings
}

/// Clear what an earlier run left in `plugin-staging`; what is to be told.
/// Nothing is made where there is no such folder.
pub fn tidy(config_dir: &Path) -> Result<Vec<String>, String> {
    if fs::symlink_metadata(staging_dir(config_dir)).is_err() {
        return Ok(Vec::new());
    }
    Ok(prepare(config_dir)?.1)
}

#[cfg(test)]
mod tests;
