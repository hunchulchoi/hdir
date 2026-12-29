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
use super::registry::{self, Entry, Here, Index, Record, SOURCE};
use super::{approval, check, drawable, root, trust};
use crate::checksum::Sha256;
use crate::file_lock::FileLock;
use crate::fs_ops::rename_noreplace;
use crate::i18n::t;
use crate::update::Version;

const MAX_STATE_BYTES: u64 = 1024 * 1024;
/// `plugin-staging/<name>.new.toml`, see [`note_file`].
const NOTE: &str = ".new.toml";
/// A plugin folder with more in it is taken as edited without reading it all.
const MAX_WALKED: usize = 200;
/// A longer reason for a withdrawal is cut: the file it is kept in has a limit.
const MAX_WHY: usize = 200;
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
    /// What was withdrawn, as of the newest index taken.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    withdrawn: Vec<Withdrawn>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Withdrawn {
    name: String,
    why: String,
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

/// What is remembered of `source`.
fn seen_row(config_dir: &Path, source: &str) -> Result<Option<SeenRow>, String> {
    let seen: Seen = state(&seen_file(config_dir))?;
    let rows = seen.registry.into_iter().filter(|r| r.source == source);
    Ok(rows.max_by_key(|r| r.serial))
}

/// The largest serial taken from `source` so far.
pub fn seen_serial(config_dir: &Path, source: &str) -> Result<Option<u64>, String> {
    Ok(seen_row(config_dir, source)?.map(|r| r.serial))
}

/// The row there is to be for `source` once `index` is taken after `before`;
/// none when there is nothing to write.
fn taken(before: Option<SeenRow>, source: &str, index: &Index) -> Option<SeenRow> {
    if before.as_ref().is_some_and(|r| r.serial > index.serial) {
        return None;
    }
    // (the serial grows with every change: the same one again ends nothing)
    let newer = before.as_ref().is_none_or(|r| r.serial < index.serial);
    let mut withdrawn = before
        .as_ref()
        .map_or_else(Vec::new, |r| r.withdrawn.clone());
    let here = |os: &[String]| os.iter().any(|o| o == std::env::consts::OS);
    let entries: Vec<&Entry> = index.entries.iter().filter(|e| here(&e.os)).collect();
    if newer {
        withdrawn.retain(|w| !entries.iter().any(|e| e.name == w.name));
    }
    let read = entries
        .iter()
        .filter_map(|e| Some((&e.name, e.withdrawn.as_ref()?)));
    let unread = index
        .unread
        .iter()
        .filter(|u| u.os.as_deref().is_none_or(here))
        .map(|u| (&u.name, &u.why));
    for (name, why) in read.chain(unread) {
        withdrawn.retain(|w| w.name != *name);
        withdrawn.push(Withdrawn {
            name: name.clone(),
            why: why.chars().take(MAX_WHY).collect(),
        });
    }
    withdrawn.sort_by(|a, b| a.name.cmp(&b.name));
    if before.is_some_and(|r| r.serial == index.serial && r.withdrawn == withdrawn) {
        return None;
    }
    Some(SeenRow {
        source: source.into(),
        serial: index.serial,
        withdrawn,
    })
}

/// Remember the serial of an index that was taken, and what it withdraws. One
/// older than what was seen changes nothing. A withdrawal ends only where a
/// newer index has the plugin and does not withdraw it.
pub fn remember(config_dir: &Path, source: &str, index: &Index) -> Result<(), String> {
    remember_with(config_dir, source, index, || {})
}

fn remember_with(
    config_dir: &Path,
    source: &str,
    index: &Index,
    // between the first look and the lock: tests remember another index here
    before_lock: impl FnOnce(),
) -> Result<(), String> {
    // (root in a user's folder: looked up, not kept)
    if root::in_users_folder(config_dir) {
        return Ok(());
    }
    // with nothing to write no folder is made, and nobody is waited for
    if taken(seen_row(config_dir, source)?, source, index).is_none() {
        return Ok(());
    }
    before_lock();
    let _lock = lock(config_dir)?;
    write_seen(config_dir, source, index)
}

/// [`remember`] for who holds the lock: what is there is read under it.
fn write_seen(config_dir: &Path, source: &str, index: &Index) -> Result<(), String> {
    let Some(row) = taken(seen_row(config_dir, source)?, source, index) else {
        return Ok(());
    };
    let file = seen_file(config_dir);
    let mut seen: Seen = state(&file)?;
    seen.registry.retain(|r| r.source != source);
    seen.registry.push(row);
    save_state(config_dir, &file, &seen)
}

/// Name to reason of what was withdrawn by an index newer than `serial`.
pub fn withdrawn_since(
    config_dir: &Path,
    source: &str,
    serial: u64,
) -> Result<BTreeMap<String, String>, String> {
    let row = seen_row(config_dir, source)?.filter(|r| r.serial > serial);
    let withdrawn = row.map_or_else(Vec::new, |r| r.withdrawn);
    Ok(withdrawn
        .into_iter()
        .map(|w| (w.name, drawable(&w.why)))
        .collect())
}

/// Takes the index of `bundle` into account, then refuses `entry` when a newer
/// one has withdrawn it.
fn still_listed(config_dir: &Path, bundle: &Bundle, entry: &Entry) -> Result<(), String> {
    write_seen(config_dir, SOURCE, &bundle.index)?;
    let since = withdrawn_since(config_dir, SOURCE, bundle.index.serial)?;
    let name = &entry.name;
    match since.get(name) {
        None => Ok(()),
        Some(why) => Err(crate::tr!(
            "{name}: 더 새 목록에서 철회되어 옛 묶음으로는 넣지 않음 ({why})",
            "{name}: withdrawn by a newer index, not taken from an older bundle ({why})"
        )),
    }
}

/// Path to SHA-256 of what is in `dir`; `None` for what is no small file. No
/// link is followed. `false`: there is more than [`MAX_WALKED`], not all of it
/// is in `found`.
fn walk(
    dir: &Path,
    under: &str,
    found: &mut BTreeMap<String, Option<String>>,
) -> Result<bool, String> {
    for entry in fs::read_dir(dir).map_err(|e| cannot(dir, e))? {
        let entry = entry.map_err(|e| cannot(dir, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // (the Finder writes these by itself)
        if name == ".DS_Store" {
            continue;
        }
        if found.len() >= MAX_WALKED {
            return Ok(false);
        }
        let name = format!("{under}{name}");
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| cannot(&path, e))?;
        // (a listed path has at most three parts)
        if kind.is_dir() && name.matches('/').count() < 2 {
            if !walk(&path, &format!("{name}/"), found)? {
                return Ok(false);
            }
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
    Ok(true)
}

/// Whether `dir` has more in it than is looked at: the list of what was
/// changed there is cut.
pub fn cut(dir: &Path) -> bool {
    walk(dir, "", &mut BTreeMap::new()).is_ok_and(|all| !all)
}

/// The files of `dir` that are not as `record` has them: changed, added or
/// gone. A key of the record that is no path of a plugin is never opened and
/// counts as changed.
pub fn edited(dir: &Path, record: &Record) -> Result<Vec<String>, String> {
    let mut found = BTreeMap::new();
    let all = walk(dir, "", &mut found)?;
    let mut changed: Vec<String> = found
        .iter()
        // (what has no hash is never the record's)
        .filter(|(name, hash)| {
            hash.is_none() || hash.as_ref() != record.files.get(*name) || unsafe_key(record, name)
        })
        .map(|(name, _)| name.clone())
        .collect();
    for (name, hash) in &record.files {
        if found.contains_key(name) {
            continue;
        }
        // one that a cut look did not reach is looked at by itself
        let same = !all
            && !unsafe_key(record, name)
            && content(&dir.join(name)).is_ok_and(|now| now == *hash);
        if !same {
            changed.push(name.clone());
        }
    }
    changed.sort();
    Ok(changed)
}

/// A name that only the record has to say for, and no path of a plugin: the
/// file of records may have been written by hand.
fn unsafe_key(record: &Record, name: &str) -> bool {
    record.files.contains_key(name) && !registry::valid_path(name)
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

/// The fingerprint of a plugin that has an install record, over what is on
/// disk of every file the record has: also of those the plugin reads by
/// itself, which `print` (over `covered`) does not see.
pub(super) fn with_record(
    config_dir: &Path,
    dir: &Path,
    covered: &[PathBuf],
    print: String,
) -> Result<String, String> {
    if dir.parent() != Some(config_dir.join("plugins").as_path()) {
        return Ok(print);
    }
    let files = match records(config_dir) {
        Ok(all) => {
            let name = dir.file_name().unwrap_or_default();
            match all.into_iter().find(|r| name == r.name.as_str()) {
                Some(r) => r.files,
                None => return Ok(print),
            }
        }
        // what was installed cannot be told: ask
        Err(_) => BTreeMap::new(),
    };
    let gone = |path: &PathBuf| {
        fs::symlink_metadata(dir.join(path)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    // (one that is gone is left out, and the names are part of the hash)
    let rest: Vec<PathBuf> = files
        .keys()
        .filter(|path| registry::valid_path(path))
        .map(|path| path.split('/').collect())
        .filter(|path| !covered.contains(path) && !gone(path))
        .collect();
    trust::fingerprint(dir, print.as_bytes(), &rest)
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
    #[cfg(unix)]
    // SAFETY: a plain syscall
    let own = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let own = 0;
    own_staging_as(staging, own)
}

fn own_staging_as(staging: &Path, own: u32) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = own;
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
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        // as `sudo hdir` of before left it, with the home of the user
        if meta.uid() != own {
            let folder = crate::remote::sh_quote(staging.as_os_str().as_bytes());
            let folder = String::from_utf8_lossy(&folder);
            return Err(cannot(
                staging,
                crate::tr!(
                    "주인이 다른 사용자라 쓰지 않음. 고치려면: sudo chown -R {own} {folder}",
                    "another user's, not used. To mend it: sudo chown -R {own} {folder}"
                ),
            ));
        }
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

/// This hdir alone in `plugin-staging`, which is made where it is not there.
pub(super) fn lock(config_dir: &Path) -> Result<FileLock, String> {
    // before anything is made there
    root::refusal(config_dir)?;
    crate::config::make_dir(config_dir).map_err(|why| cannot(config_dir, why))?;
    let staging = staging_dir(config_dir);
    own_staging(&staging)?;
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
    Ok(FileLock::new(file))
}

/// The folders there are to be, and this hdir alone in them.
fn prepare(config_dir: &Path) -> Result<(FileLock, Vec<String>), String> {
    let lock = lock(config_dir)?;
    let plugins = config_dir.join("plugins");
    match folder_builder().create(&plugins) {
        Ok(()) => set_mode(&plugins, true)?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(cannot(&plugins, e)),
    }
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

/// The record that is about to be saved, on disk before the folder goes to
/// `plugins`: after a kill between the two, [`clean_staging`] takes it over.
fn note_file(config_dir: &Path, name: &str) -> PathBuf {
    staging_dir(config_dir).join(format!("{name}{NOTE}"))
}

fn write_note(config_dir: &Path, record: &Record) -> Result<(), String> {
    let plugin = vec![record.clone()];
    let file = note_file(config_dir, &record.name);
    save_state(config_dir, &file, &Installs { plugin })
}

/// Nothing is left to take over: the record is saved, or all was put back.
fn drop_note(config_dir: &Path, name: &str) {
    // (one that stays is dropped or taken over by the next to clean)
    let _ = fs::remove_file(note_file(config_dir, name));
}

fn save_record(config_dir: &Path, records: &[Record], record: Record) -> Result<(), String> {
    let mut plugin: Vec<Record> = records.to_vec();
    plugin.retain(|r| r.name != record.name);
    plugin.push(record);
    save_state(config_dir, &records_file(config_dir), &Installs { plugin })
}

/// What is to be said of the plugin where it now is: a `plugins` folder that
/// others can write, for one.
fn after(config_dir: &Path, name: &str, mut warnings: Vec<String>) -> Done {
    let report = check::check(&plugin_dir(config_dir, name));
    if !report.ok {
        warnings.push(report.text.trim_end().to_string());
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
    root::refusal(config_dir)?;
    let bundle = &fetched(config_dir, bundle, entry, hdir, None)?;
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
    let (_lock, cleared) = prepare(config_dir)?;
    let records = records(config_dir)?;
    // before anything is refused: what the index withdraws is remembered
    still_listed(config_dir, bundle, entry)?;
    usable(entry, hdir)?;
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
    let record = record_of(entry, bundle.index.serial);
    write_note(config_dir, &record)?;
    if let Err(e) = retried(TRIES, || rename_noreplace(staged.path(), &dest)) {
        drop_note(config_dir, &entry.name);
        return Err(match e.kind() {
            io::ErrorKind::AlreadyExists => there(),
            _ => cannot(&dest, e),
        });
    }
    if let Err(why) = save(config_dir, &records, record) {
        // no plugin without its record
        if rename_noreplace(&dest, staged.path()).is_ok() {
            drop_note(config_dir, &entry.name);
        }
        return Err(why);
    }
    drop_note(config_dir, &entry.name);
    Ok(after(config_dir, &entry.name, cleared))
}

#[derive(Debug)]
pub enum Updated {
    Updated(Done),
    /// The index has the files that are installed.
    Current,
}

/// Changed, added and gone files to what is in them now.
pub type Edits = BTreeMap<String, String>;

/// [`edited`], each with what it has now: the SHA-256, `-` for one that is
/// gone, size and time for what is no small file, and `?` for one that is not
/// opened.
pub fn edits(dir: &Path, record: &Record) -> Result<Edits, String> {
    let names = edited(dir, record)?.into_iter();
    names
        .map(|name| {
            if unsafe_key(record, &name) {
                return Ok((name, "?".into()));
            }
            let path = dir.join(&name);
            let now = content(&path).map_err(|e| cannot(&path, e))?;
            Ok((name, now))
        })
        .collect()
}

fn content(path: &Path) -> io::Result<String> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("-".into()),
        meta => meta?,
    };
    if !meta.is_file() || meta.len() > registry::MAX_FILE_BYTES {
        let kind = meta.file_type();
        return Ok(format!(
            "{kind:?} {} {:?}",
            meta.len(),
            meta.modified().ok()
        ));
    }
    let mut sha = Sha256::new();
    sha.update(&fs::read(path)?);
    Ok(sha.finalize_hex())
}

/// For a list of changes of a folder that is [`cut`].
pub fn more_than_looked_at() -> String {
    crate::tr!(
        " … 더 있음 (항목이 {MAX_WALKED}개를 넘어 다 보지 않음)",
        " … and there are more (over {MAX_WALKED} entries, not all looked at)"
    )
}

/// Which of the user's changes to a plugin may be lost.
#[derive(Debug, Clone)]
pub enum Overwrite {
    No,
    All,
    /// Those that the user was shown, as they were then.
    Only(Edits),
}

impl From<bool> for Overwrite {
    fn from(all: bool) -> Overwrite {
        if all { Overwrite::All } else { Overwrite::No }
    }
}

impl Overwrite {
    /// Whether all that was changed in `dir` may be lost.
    pub fn covers(&self, dir: &Path, record: &Record) -> Result<bool, String> {
        Ok(match self {
            Overwrite::All => true,
            Overwrite::No => edited(dir, record)?.is_empty(),
            Overwrite::Only(shown) => edits(dir, record)?
                .iter()
                .all(|(name, now)| shown.get(name) == Some(now)),
        })
    }
}

/// `bundle` with the files of `entry` fetched, before the lock is taken.
/// Nothing is fetched for what is refused or changes nothing anyway.
pub(super) fn fetched(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
    // `None`: an install
    update: Option<&Overwrite>,
) -> Result<Bundle, String> {
    let dest = plugin_dir(config_dir, &entry.name);
    let pointless = match update {
        // (records that cannot be read are told of under the lock)
        Some(overwrite) => records(config_dir).is_ok_and(|records| {
            let record = records.iter().find(|r| r.name == entry.name);
            record.is_none_or(|r| {
                let refused = || !overwrite.covers(&dest, r).unwrap_or(false);
                r.files == entry.hashes() || refused()
            }) || !dest.is_dir()
        }),
        None => fs::symlink_metadata(&dest).is_ok(),
    };
    if pointless || usable(entry, hdir).is_err() {
        return Ok(bundle.clone());
    }
    bundle.prefetched(entry)
}

/// `overwrite`: the user's changes to the plugin may be lost.
pub fn update(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
    overwrite: impl Into<Overwrite>,
) -> Result<Updated, String> {
    root::refusal(config_dir)?;
    let overwrite: Overwrite = overwrite.into();
    let bundle = &fetched(config_dir, bundle, entry, hdir, Some(&overwrite))?;
    update_with(
        config_dir,
        bundle,
        entry,
        hdir,
        overwrite,
        save_record,
        |_| {},
    )
}

fn update_with(
    config_dir: &Path,
    bundle: &Bundle,
    entry: &Entry,
    hdir: Version,
    overwrite: impl Into<Overwrite>,
    save: Save,
    // between the check of the folder and its swap: tests edit it here
    before_swap: fn(&Path),
) -> Result<Updated, String> {
    let overwrite = overwrite.into();
    let (_lock, mut cleared) = prepare(config_dir)?;
    let records = records(config_dir)?;
    still_listed(config_dir, bundle, entry)?;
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
        return Ok(Updated::Current);
    }
    usable(entry, hdir)?;
    // to the end: nobody opens or runs it while it is looked at and swapped
    let _alone = alone(config_dir, name)?;
    let changed = edited(&dest, record)?;
    if !changed.is_empty() && !overwrite.covers(&dest, record)? {
        let changed: Vec<String> = changed.iter().map(|f| drawable(f)).collect();
        let changed = changed.join(", ");
        let changed = match cut(&dest) {
            true => format!("{changed}{}", more_than_looked_at()),
            false => changed,
        };
        return Err(crate::tr!(
            "{name}: 직접 고친 파일이 있어 그대로 둠: {changed}\n버려도 되면 --overwrite-edited",
            "{name}: left alone, you changed: {changed}\n--overwrite-edited throws the changes away"
        ));
    }
    let staged = stage(config_dir, bundle, entry)?;
    approval::forget(config_dir, &dest)?;
    set_mode(staged.path(), true)?;
    let mut old = staging_dir(config_dir).join(format!("{name}.old"));
    let new = record_of(entry, serial);
    write_note(config_dir, &new)?;
    before_swap(&dest);
    if let Err(e) = swap(staged.path(), &dest, &old, TRIES, rename_noreplace) {
        drop_note(config_dir, name);
        return Err(cannot(&dest, e));
    }
    // (where it cannot be put back, the note stays for the new folder)
    let back = |old: &Path| {
        if rename_noreplace(&dest, staged.path()).is_ok() {
            let _ = rename_noreplace(old, &dest);
            drop_note(config_dir, name);
        }
    };
    // a file may have been changed since the folder was looked at
    let changed = !overwrite.covers(&old, record).unwrap_or(false);
    if changed {
        match keep_edited(config_dir, name, &old) {
            Ok(kept) => old = kept,
            Err(why) => {
                back(&old);
                return Err(why);
            }
        }
    }
    if let Err(why) = save(config_dir, &records, new) {
        back(&old);
        // the folder `keep_edited` made, when the old one has left it
        if changed && let Some(holder) = old.parent() {
            let _ = fs::remove_dir(holder);
        }
        return Err(why);
    }
    drop_note(config_dir, name);
    if changed {
        let at = shown(&old);
        cleared.push(crate::tr!(
            "{name}: 업데이트하는 동안 고친 것이 있어 옛 폴더를 지우지 않고 남김: {at}",
            "{name}: changed while it was updated, the old folder is kept: {at}"
        ));
    } else {
        discard(config_dir, &old);
    }
    Ok(Updated::Updated(after(config_dir, name, cleared)))
}

/// Move a folder that was moved aside to where nothing clears it: not under a
/// name that starts `hdir-` or ends `.old`. Where it is then.
fn keep_edited(config_dir: &Path, name: &str, aside: &Path) -> Result<PathBuf, String> {
    let staging = staging_dir(config_dir);
    let holder = tempfile::Builder::new()
        .prefix(&format!("edited-{name}-"))
        .tempdir_in(&staging)
        .map_err(|e| cannot(&staging, e))?;
    let kept = holder.path().join(name);
    retried(TRIES, || rename_noreplace(aside, &kept)).map_err(|e| cannot(&kept, e))?;
    // (it stays)
    let _ = holder.keep();
    Ok(kept)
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
/// has it. Where a new one is in its place, one that differs from the record
/// is kept: it may have the user's edit. What is to be told of both.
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
            // (the records cannot be read: left as it is)
            let Some(records) = &records else {
                continue;
            };
            let dest = plugin_dir(config_dir, plugin);
            let absent =
                fs::symlink_metadata(&dest).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
            let record = records.iter().find(|r| r.name == plugin);
            match record.map(|r| edited(&path, r)) {
                Some(Ok(changed)) if changed.is_empty() => {
                    if absent {
                        let _ = rename_noreplace(&path, &dest);
                        continue;
                    }
                }
                // (it cannot be looked at just now: left for later)
                Some(Err(why)) => {
                    warnings.push(why);
                    continue;
                }
                Some(Ok(_)) if !absent => {
                    warnings.push(match keep_edited(config_dir, plugin, &path) {
                        Ok(kept) => {
                            let at = shown(&kept);
                            crate::tr!(
                                "{plugin}: 업데이트가 끊겨 남은 폴더가 설치 기록과 달라 지우지 않고 남김: {at}",
                                "{plugin}: what an interrupted update left is not as installed, kept: {at}"
                            )
                        }
                        Err(why) => why,
                    });
                    continue;
                }
                _ if absent => {
                    warnings.push(crate::tr!(
                        "{plugin}: 업데이트가 끊겨 남은 폴더가 설치 기록과 달라 되돌리지 않고 지움 (다시 install 할 것)",
                        "{plugin}: what an interrupted update left is not as installed, deleted rather than put back (install it again)"
                    ));
                }
                _ => {}
            }
        }
        if aside.is_some() {
            discard(config_dir, &path);
        } else if name.starts_with("hdir-") {
            let _ = fs::remove_dir_all(&path);
        }
    }
    // (after the folders: they are judged by the records as they were)
    take_notes(config_dir, &mut warnings);
    warnings
}

/// The records that were about to be saved when a kill came: one whose folder
/// is in `plugins` exactly as it says is saved now. Each note is dropped, but
/// kept while the records cannot be read or saved, or the folder cannot be
/// looked at.
fn take_notes(config_dir: &Path, warnings: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(staging_dir(config_dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_str().and_then(|n| n.strip_suffix(NOTE));
        let Some(name) = name.filter(|n| registry::valid_name(n)) else {
            continue;
        };
        let Ok(records) = records(config_dir) else {
            return;
        };
        let noted = state::<Installs>(&entry.path()).ok().map(|i| i.plugin);
        let noted = noted.and_then(|all| all.into_iter().find(|r| r.name == name));
        let dest = plugin_dir(config_dir, name);
        let not_older = |r: &Record| {
            !records
                .iter()
                .any(|o| o.name == name && o.serial > r.serial)
        };
        if let Some(record) = noted.filter(not_older) {
            let changed = match fs::symlink_metadata(&dest) {
                Ok(m) if m.is_dir() => edited(&dest, &record).map(|c| !c.is_empty()),
                Ok(_) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
                Err(e) => Err(cannot(&dest, e)),
            };
            let taken = match changed {
                Ok(false) => save_record(config_dir, &records, record),
                Ok(true) => Ok(()),
                // (it cannot be looked at just now: left for later)
                Err(why) => Err(why),
            };
            if let Err(why) = taken {
                warnings.push(why);
                continue;
            }
        }
        let _ = fs::remove_file(entry.path());
    }
}

/// Clear what an earlier run left in `plugin-staging`; what is to be told.
/// Nothing is made where there is no such folder.
pub fn tidy(config_dir: &Path) -> Result<Vec<String>, String> {
    if fs::symlink_metadata(staging_dir(config_dir)).is_err() {
        return Ok(Vec::new());
    }
    Ok(prepare(config_dir)?.1)
}

/// Whether a kill may have left something in `plugin-staging`.
fn interrupted(config_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(staging_dir(config_dir)) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        name.ends_with(".old") || name.ends_with(NOTE)
    })
}

/// [`tidy`] for the window, on a worker, before it looks at what is installed;
/// what is to be told. The lock of all installs is taken only when there may
/// be something to mend, so that a look does not get in the way of an install.
/// One that holds it is waited for a moment; where it stays, or anything else
/// fails, the window goes on with what is there.
pub fn mend(config_dir: &Path) -> Vec<String> {
    if root::in_users_folder(config_dir) {
        return Vec::new();
    }
    for _ in 0..5 {
        if !interrupted(config_dir) {
            break;
        }
        match tidy(config_dir) {
            Ok(warnings) => return warnings,
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    Vec::new()
}

mod in_use;
pub use in_use::{InUse, alone, using};

mod remove;
pub use remove::{DataFolder, Removal, Removed, plan_remove, remove};

#[cfg(test)]
mod tests;
