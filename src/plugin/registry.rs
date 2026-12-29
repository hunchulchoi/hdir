//! The registry's `index.json` (docs/plugin-registry.md 2 and 4): what is
//! taken of it, and what an entry is to this computer. No IO.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{API, drawable};
use crate::i18n::t;
use crate::update::Version;

/// The one registry of this hdir, as records and messages name it.
pub const SOURCE: &str = "github.com/hunchulchoi/hdir_plugins";
pub const FORMAT: u64 = 1;
pub const MAX_INDEX_BYTES: u64 = 1024 * 1024;
pub const MAX_FILES: usize = 32;
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub exec: bool,
}

/// One plugin of the index. Every text is as it may be drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub os: Vec<String>,
    pub version: Version,
    pub plugin_api: i64,
    pub min_hdir: Option<Version>,
    pub title: String,
    pub about_ko: String,
    pub about_en: String,
    pub needs: Vec<String>,
    pub withdrawn: Option<String>,
    pub dir: String,
    pub files: Vec<FileEntry>,
}

impl Entry {
    /// Path to SHA-256, as a record has it.
    pub fn hashes(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .map(|f| (f.path.clone(), f.sha256.clone()))
            .collect()
    }

    pub fn needs_newer(&self, hdir: Version) -> bool {
        self.plugin_api > API || self.min_hdir.is_some_and(|min| min > hdir)
    }

    pub fn old_format(&self) -> bool {
        self.plugin_api < API
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub serial: u64,
    pub entries: Vec<Entry>,
    /// What was left out, and why.
    pub warnings: Vec<String>,
    /// What the entries that were left out still withdraw.
    pub unread: Vec<Unread>,
}

/// The withdrawal in an entry this hdir cannot use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub name: String,
    /// `None` where it cannot be told.
    pub os: Option<Vec<String>>,
    pub why: String,
}

impl Index {
    /// Those for the system `os` (`linux`, `macos`, `windows`), and a warning
    /// for each name that is there twice: none of them is taken.
    pub fn for_os(&self, os: &str) -> (Vec<&Entry>, Vec<String>) {
        let of = |e: &&Entry| e.os.iter().any(|o| o == os);
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for e in self.entries.iter().filter(of) {
            *count.entry(&e.name).or_default() += 1;
        }
        let warnings = count
            .iter()
            .filter(|(_, n)| **n > 1)
            .map(|(name, _)| {
                crate::tr!(
                    "{name}: 같은 이름이 둘이라 모두 뺌",
                    "{name}: listed twice, neither is taken"
                )
            })
            .collect();
        let once = |e: &&Entry| count.get(e.name.as_str()) == Some(&1);
        let found = self.entries.iter().filter(of).filter(once).collect();
        (found, warnings)
    }
}

/// The install record of one plugin (`plugin-installs.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    pub source: String,
    pub version: String,
    pub serial: u64,
    pub files: BTreeMap<String, String>,
}

/// What is in the plugins folder under an entry's name.
#[derive(Debug, Clone, Copy)]
pub enum Here<'a> {
    Absent,
    /// A folder that was not installed from a registry.
    Own,
    Installed {
        record: &'a Record,
        edited: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    Installed,
    Update,
    Edited,
    Own,
    Withdrawn,
    NeedsNewer,
    /// Written for a `plugin.toml` this hdir no longer reads.
    OldFormat,
}

/// `serial` is that of the index the entry is from.
pub fn status(entry: &Entry, serial: u64, hdir: Version, here: Here<'_>) -> Status {
    let withdrawn = entry.withdrawn.is_some();
    match here {
        Here::Own => Status::Own,
        _ if withdrawn => Status::Withdrawn,
        Here::Absent if entry.old_format() => Status::OldFormat,
        Here::Absent if entry.needs_newer(hdir) => Status::NeedsNewer,
        Here::Absent => Status::NotInstalled,
        Here::Installed { edited: true, .. } => Status::Edited,
        // an older index is no update
        Here::Installed { record, .. }
            if serial < record.serial || record.files == entry.hashes() =>
        {
            Status::Installed
        }
        Here::Installed { .. } if entry.old_format() => Status::OldFormat,
        Here::Installed { .. } if entry.needs_newer(hdir) => Status::NeedsNewer,
        Here::Installed { .. } => Status::Update,
    }
}

/// A folder name: `a-z0-9-`, 1 to 40, no `-` at either end, and none that
/// Windows takes for a device.
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !device(name)
}

/// Whether `path` (parts with `/`) is one that every system reads alike and
/// that stays where it is put.
pub fn valid_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() <= 3 && parts.iter().all(|p| valid_part(p))
}

/// A name Windows takes for a device, with an extension or without.
fn device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p)
            .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

fn valid_part(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    (1..=64).contains(&part.len())
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        // (`.` and `..` too)
        && !part.ends_with('.')
        && !device(part)
        && !lower.ends_with(".bat")
        && !lower.ends_with(".cmd")
}

fn systems(v: &Value) -> Option<Vec<String>> {
    let os: Option<Vec<String>> = v
        .as_array()
        .and_then(|a| a.iter().map(|o| o.as_str().map(str::to_string)).collect());
    os.filter(|o| !o.is_empty())
}

/// What is read of an entry that is left out: that its name is withdrawn.
/// Whatever stands in `withdrawn` besides `null` and `false` counts.
fn withdrawal(v: &Value) -> Option<Unread> {
    let name = v["name"].as_str().filter(|n| valid_name(n))?;
    let why = match &v["withdrawn"] {
        Value::Null | Value::Bool(false) => return None,
        Value::String(why) => drawable(why),
        _ => t("까닭을 읽을 수 없음", "the reason cannot be read").into(),
    };
    Some(Unread {
        name: name.to_string(),
        os: systems(&v["os"]),
        why,
    })
}

/// A name that an entry left out withdraws for this system is withdrawn also
/// where the same index has an entry for it that can be used.
fn withdraw_listed(entries: &mut [Entry], unread: &[Unread]) {
    let here = |os: &Vec<String>| os.iter().any(|o| o == std::env::consts::OS);
    for gone in unread.iter().filter(|u| u.os.as_ref().is_none_or(here)) {
        for entry in entries.iter_mut().filter(|e| e.name == gone.name) {
            entry.withdrawn.get_or_insert_with(|| gone.why.clone());
        }
    }
}

/// One entry, or the key that is wrong.
fn entry(v: &Value) -> Result<Entry, &'static str> {
    let name = v["name"].as_str().filter(|n| valid_name(n)).ok_or("name")?;
    let os = systems(&v["os"]).ok_or("os")?;
    let version = |v: &Value| v.as_str().and_then(Version::parse);
    let text = |v: &Value| v.as_str().map(drawable).unwrap_or_default();
    let title = Some(text(&v["title"]))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| name.to_string());
    let needs = v["needs"].as_array().map_or_else(Vec::new, |a| {
        a.iter().map(text).filter(|n| !n.is_empty()).collect()
    });
    let min_hdir = match &v["min_hdir"] {
        Value::Null => None,
        m => Some(version(m).ok_or("min_hdir")?),
    };
    let withdrawn = match &v["withdrawn"] {
        Value::Null => None,
        Value::String(why) => Some(drawable(why)),
        _ => return Err("withdrawn"),
    };
    let dir = v["dir"].as_str().filter(|d| valid_path(d)).ok_or("dir")?;
    Ok(Entry {
        name: name.to_string(),
        os,
        version: version(&v["version"]).ok_or("version")?,
        plugin_api: v["plugin_api"].as_i64().ok_or("plugin_api")?,
        min_hdir,
        title,
        about_ko: text(&v["about"]["ko"]),
        about_en: text(&v["about"]["en"]),
        needs,
        withdrawn,
        dir: dir.to_string(),
        files: files(&v["files"]).ok_or("files")?,
    })
}

fn files(v: &Value) -> Option<Vec<FileEntry>> {
    let list = v.as_array().filter(|a| a.len() <= MAX_FILES)?;
    let files: Vec<FileEntry> = list
        .iter()
        .map(|f| {
            let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
            Some(FileEntry {
                path: f["path"].as_str().filter(|p| valid_path(p))?.to_string(),
                size: f["size"].as_u64().filter(|n| *n <= MAX_FILE_BYTES)?,
                sha256: f["sha256"]
                    .as_str()
                    .filter(|h| h.len() == 64 && h.bytes().all(hex))?
                    .to_string(),
                exec: f["exec"].as_bool()?,
            })
        })
        .collect::<Option<_>>()?;
    // every file and folder once, and none that differs in case only
    let mut seen: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for f in &files {
        let folders = f.path.match_indices('/').map(|(at, _)| (at, false));
        for (end, is_file) in folders.chain([(f.path.len(), true)]) {
            let name = &f.path[..end];
            let before = seen.insert(name.to_ascii_lowercase(), (name, is_file));
            if before.is_some_and(|(other, file)| file || is_file || other != name) {
                return None;
            }
        }
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    let manifest = files.iter().any(|f| f.path == super::find::FILE);
    (manifest && total <= MAX_TOTAL_BYTES).then_some(files)
}

/// The index, or why none of it is taken. A bad entry is left out with a
/// warning; what it withdraws is still taken. Its signature is for the caller to check first.
pub fn parse(bytes: &[u8]) -> Result<Index, String> {
    let wrong = || {
        t(
            "index.json의 형식이 다름",
            "index.json is not an index of a plugin registry",
        )
        .to_string()
    };
    if bytes.len() as u64 > MAX_INDEX_BYTES {
        return Err(t("index.json이 너무 큼", "index.json is too long").into());
    }
    let v: Value = serde_json::from_slice(bytes).map_err(|_| wrong())?;
    let format = v["format"].as_u64().filter(|f| *f > 0).ok_or_else(wrong)?;
    if format > FORMAT {
        return Err(t(
            "더 새 형식의 목록임: hdir를 업데이트하세요",
            "the index has a newer format: update hdir",
        )
        .into());
    }
    // (the records are TOML: no number over i64)
    let serial = v["serial"]
        .as_u64()
        .filter(|n| (1..=i64::MAX as u64).contains(n))
        .ok_or_else(wrong)?;
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    let mut unread = Vec::new();
    for v in v["plugins"].as_array().ok_or_else(wrong)? {
        match entry(v) {
            Ok(e) => entries.push(e),
            Err(key) => {
                unread.extend(withdrawal(v));
                let name = drawable(v["name"].as_str().unwrap_or("?"));
                warnings.push(crate::tr!(
                    "{name}: {key}이(가) 틀려 뺌",
                    "{name}: left out, its {key} is wrong"
                ));
            }
        }
    }
    withdraw_listed(&mut entries, &unread);
    Ok(Index {
        serial,
        entries,
        warnings,
        unread,
    })
}

#[cfg(test)]
mod tests;
