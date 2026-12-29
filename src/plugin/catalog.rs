//! What the plugin window knows of the registry (docs/plugin-registry.md 6):
//! the last signed index, kept in the config folder, when it is looked at
//! again, its rows beside the installed plugins, and installing from it.
//! Blocking: workers only.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::bundle::{Bundle, INDEX, MAX_SIGNATURE_BYTES, SIGNATURE, Verify, signed_index};
use super::find::Found;
use super::install::{self, Updated};
use super::online::{self, Fetch, Web};
use super::registry::{self, Entry, Here, Index, Record, SOURCE, Status, status};
use super::{drawable, registry_key};
use crate::i18n::t;
use crate::net_fails::NetFails;
use crate::update::{Installed, Processes, Version, env_off, installed_by_path};

pub const DAY: u64 = 24 * 60 * 60;
/// The first try after a failed one.
pub const RETRY: u64 = 15 * 60;
/// A window opened this soon after a look takes what is kept.
pub const FRESH: u64 = 10 * 60;

/// Where the registry is read and what this hdir is.
#[derive(Debug, Clone)]
pub struct Source {
    pub web: Arc<dyn Fetch>,
    pub(crate) verify: Verify,
    pub(crate) os: &'static str,
    pub(crate) hdir: Version,
    /// Whether hdir looks without being asked to: see [`looks_by_itself`].
    pub(crate) by_itself: bool,
}

/// As the version check: not with `HDIR_NO_UPDATE_CHECK` (`off` is its
/// value), and not for a build in a `target` folder, such as the programs that
/// the tests start.
pub fn looks_by_itself(off: Option<&OsStr>, exe: Option<&Path>) -> bool {
    !env_off(off) && exe.is_none_or(|e| installed_by_path(e, None) != Some(Installed::Dev))
}

impl Source {
    /// The registry of hdir, over curl. Nothing is asked here.
    pub fn real() -> Source {
        let system = Arc::new(Processes::lasting(online::DEADLINE));
        Source {
            web: Arc::new(Web::new(system)),
            verify: registry_key::verify,
            os: std::env::consts::OS,
            hdir: Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version(0, 0, 0)),
            by_itself: looks_by_itself(
                std::env::var_os("HDIR_NO_UPDATE_CHECK").as_deref(),
                std::env::current_exe().ok().as_deref(),
            ),
        }
    }
}

/// What brings a look about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Daily,
    /// The window was opened.
    Open,
    /// `r`.
    Press,
}

/// When the registry was looked at and how that went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The last good look.
    pub checked: u64,
    pub tried: u64,
    /// Failed looks in a row.
    pub fails: u32,
    pub why: String,
}

/// 15 minutes after the first failed look, twice that after each more, a day
/// at the most.
pub fn wait_after(fails: u32) -> u64 {
    let doublings = fails.saturating_sub(1).min(20);
    (RETRY << doublings).min(DAY)
}

/// When the daily look is due; 0: now.
pub fn next_due(state: &State) -> u64 {
    match state.fails {
        0 if state.checked == 0 => 0,
        0 => state.checked.saturating_add(DAY),
        fails => state.tried.saturating_add(wait_after(fails)),
    }
}

pub fn due(state: &State, trigger: Trigger, now: u64) -> bool {
    // (a time ahead of the clock, which went back, counts for nothing)
    let past = |since: u64, wait: u64| since > now || now >= since.saturating_add(wait);
    match trigger {
        Trigger::Press => true,
        _ if state.fails > 0 => past(state.tried, wait_after(state.fails)),
        _ if state.checked == 0 => true,
        Trigger::Daily => past(state.checked, DAY),
        Trigger::Open => past(state.checked, FRESH),
    }
}

/// More than any state hdir writes.
const MAX_STATE_BYTES: u64 = 16 * 1024;

fn cache_dir(config: &Path) -> PathBuf {
    config.join("plugin-cache")
}

fn state_file(config: &Path) -> PathBuf {
    cache_dir(config).join("state.toml")
}

fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

fn write(config: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    crate::config::make_dir(config).map_err(io::Error::other)?;
    let dir = cache_dir(config);
    crate::config::make_dir(&dir).map_err(io::Error::other)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    file.write_all(bytes)?;
    let written = file.into_temp_path();
    crate::platform::rename_saved(&written, &dir.join(name))
}

pub fn read_state(config: &Path) -> State {
    let text = read_capped(&state_file(config), MAX_STATE_BYTES);
    let state = text.and_then(|b| toml::from_str::<State>(std::str::from_utf8(&b).ok()?).ok());
    let mut state = state.unwrap_or_default();
    state.why = drawable(&state.why);
    state
}

/// Best effort: what cannot be kept is asked for again.
fn save_state(config: &Path, state: &State) {
    if let Ok(text) = toml::to_string(state) {
        let _ = write(config, "state.toml", text.as_bytes());
    }
}

/// The last index taken, checked again as when it came.
fn kept(source: &Source, config: &Path) -> Option<Index> {
    let dir = cache_dir(config);
    let index = read_capped(&dir.join(INDEX), registry::MAX_INDEX_BYTES)?;
    let signature = read_capped(&dir.join(SIGNATURE), MAX_SIGNATURE_BYTES)?;
    signed_index(&index, &signature, source.verify).ok()
}

/// The registry's index anew: checked, remembered and kept, and how it went
/// recorded here and in `fails`. In the offline mode nothing at all.
fn fetch(
    source: &Source,
    config: &Path,
    offline: bool,
    fails: &NetFails,
    now: u64,
) -> (Result<Bundle, String>, State) {
    let mut state = read_state(config);
    let opened = online::open(&source.web, config, offline, source.verify);
    if offline {
        return (opened.map(|o| o.bundle).map_err(|e| e.why), state);
    }
    let taken = match opened {
        Ok(opened) => {
            fails.succeeded();
            install::remember(config, SOURCE, &opened.bundle.index).map(|()| {
                let _ = write(config, INDEX, &opened.index);
                let _ = write(config, SIGNATURE, &opened.signature);
                opened.bundle
            })
        }
        Err(e) => {
            fails.failed(e.failure, now);
            Err(e.why)
        }
    };
    state.tried = now;
    match &taken {
        Ok(_) => {
            state.checked = now;
            state.fails = 0;
            state.why.clear();
        }
        Err(why) => {
            state.fails = state.fails.saturating_add(1);
            state.why = why.clone();
        }
    }
    save_state(config, &state);
    (taken, state)
}

#[derive(Debug, Default)]
pub struct Looked {
    pub next_due: u64,
    /// `None`: nothing was asked.
    pub tried: Option<Result<(), String>>,
    /// What `net_fails` says to ask, for a look hdir made by itself.
    pub offer: bool,
    /// Installed plugins that the index has withdrawn.
    pub withdrawn: Vec<String>,
}

/// Look at the registry when `trigger` finds it due.
pub fn look(
    source: &Source,
    config: &Path,
    offline: bool,
    trigger: Trigger,
    fails: &NetFails,
    now: u64,
) -> Looked {
    let state = read_state(config);
    if offline || !due(&state, trigger, now) {
        return Looked {
            next_due: next_due(&state),
            ..Looked::default()
        };
    }
    let (taken, state) = fetch(source, config, offline, fails, now);
    let mut looked = Looked {
        next_due: next_due(&state),
        ..Looked::default()
    };
    match taken {
        Ok(bundle) => {
            let records = install::records(config).unwrap_or_default();
            let (entries, _) = bundle.index.for_os(source.os);
            looked.withdrawn = records
                .iter()
                .filter(|r| {
                    let withdrawn = |e: &&&Entry| e.name == r.name && e.withdrawn.is_some();
                    entries.iter().any(|e| withdrawn(&e))
                })
                .filter(|r| install::plugin_dir(config, &r.name).is_dir())
                .map(|r| r.name.clone())
                .collect();
            looked.tried = Some(Ok(()));
        }
        Err(why) => {
            looked.offer = trigger != Trigger::Press && fails.should_offer(now);
            looked.tried = Some(Err(why));
        }
    }
    looked
}

/// What a row is to this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Is(Status),
    NotForOs,
}

/// One line of the window's list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    /// The plugin's folder; `None` for one of the registry only.
    pub dir: Option<PathBuf>,
    /// `None`: the registry says nothing of it.
    pub mark: Option<Mark>,
    pub installed: Option<String>,
    pub available: Option<String>,
    pub title: String,
    /// Korean and English.
    pub about: (String, String),
    pub needs: Vec<String>,
    pub withdrawn: Option<String>,
    /// Path to SHA-256 of what the index has: what was asked about.
    pub hashes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub checked: u64,
    /// Why the last look failed.
    pub why: Option<String>,
}

/// The rows of the installed plugins alone.
pub fn plain(found: &Found) -> Vec<Row> {
    let plugins = found.plugins.iter();
    plugins
        .map(|p| Row {
            name: p.name.clone(),
            dir: Some(p.dir.clone()),
            title: p
                .manifest
                .as_ref()
                .map(|m| m.title.clone())
                .unwrap_or_default(),
            ..Row::default()
        })
        .collect()
}

fn told(row: &mut Row, entry: &Entry) {
    row.available = Some(entry.version.to_string());
    row.about = (entry.about_ko.clone(), entry.about_en.clone());
    row.needs = entry.needs.clone();
    row.withdrawn = entry.withdrawn.clone();
    row.hashes = entry.hashes();
}

/// The installed plugins and what the kept index has for this computer.
/// Hashes the installed files.
pub fn listing(source: &Source, config: &Path, found: &Found) -> Listing {
    let state = read_state(config);
    let index = kept(source, config);
    let serial = index.as_ref().map_or(0, |i| i.serial);
    let records = install::records(config).unwrap_or_default();
    // what a newer index withdrew stays so
    let since = install::withdrawn_since(config, SOURCE, serial).unwrap_or_default();
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    if let Some(index) = &index {
        for entry in index.for_os(source.os).0 {
            let mut entry = entry.clone();
            if let Some(why) = since.get(&entry.name) {
                entry.withdrawn = Some(why.clone());
            }
            entries.insert(entry.name.clone(), entry);
        }
    }
    let status_of = |entry: &Entry| {
        let here = install::here(config, &records, &entry.name);
        status(entry, serial, source.hdir, here)
    };
    let mut rows = plain(found);
    let mut listed = Vec::new();
    for row in &mut rows {
        let folder = row.dir.as_ref().and_then(|d| d.file_name()?.to_str());
        let Some(folder) = folder.map(str::to_string) else {
            continue;
        };
        let record: Option<&Record> = records.iter().find(|r| r.name == folder);
        row.installed = record.map(|r| drawable(&r.version));
        if let Some(entry) = entries.get(&folder) {
            told(row, entry);
            row.mark = Some(Mark::Is(status_of(entry)));
            listed.push(folder);
            continue;
        }
        let elsewhere = index
            .as_ref()
            .is_some_and(|i| i.entries.iter().any(|e| e.name == folder));
        row.mark = match record {
            Some(_) if since.contains_key(&folder) => {
                row.withdrawn = since.get(&folder).cloned();
                Some(Mark::Is(Status::Withdrawn))
            }
            _ if elsewhere => Some(Mark::NotForOs),
            Some(_) => Some(Mark::Is(match install::here(config, &records, &folder) {
                Here::Installed { edited: true, .. } => Status::Edited,
                _ => Status::Installed,
            })),
            None => index.as_ref().map(|_| Mark::Is(Status::Own)),
        };
    }
    for (name, entry) in &entries {
        if listed.contains(name) {
            continue;
        }
        let mut row = Row {
            name: name.clone(),
            title: entry.title.clone(),
            mark: Some(Mark::Is(status_of(entry))),
            ..Row::default()
        };
        told(&mut row, entry);
        rows.push(row);
    }
    Listing {
        rows,
        checked: state.checked,
        why: (state.fails > 0).then_some(state.why),
    }
}

/// What the user asked for in the window.
#[derive(Debug, Clone)]
pub struct Order {
    pub name: String,
    /// `None`: update. `Some`: install what has these hashes.
    pub install: Option<BTreeMap<String, String>>,
    /// The user's changes may be lost: said to the red question.
    pub overwrite: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Applied {
    Installed {
        name: String,
        version: String,
        warnings: Vec<String>,
    },
    Updated {
        name: String,
        version: String,
        warnings: Vec<String>,
    },
    Current(String),
    /// Nothing was done: the user has changed these files.
    Edited {
        name: String,
        files: Vec<String>,
    },
    Failed(String),
}

/// Install or update from an index fetched now, never from the kept one.
/// Nothing is run and nothing allowed.
pub fn apply(
    source: &Source,
    config: &Path,
    offline: bool,
    order: &Order,
    fails: &NetFails,
    now: u64,
) -> Applied {
    let bundle = match fetch(source, config, offline, fails, now).0 {
        Ok(bundle) => bundle,
        Err(why) => return Applied::Failed(why),
    };
    let done = write_to(source, config, &bundle, order);
    match done {
        Ok(applied) => applied,
        Err(why) => {
            if let Some(failure) = bundle.failure() {
                fails.failed(failure, now);
            }
            Applied::Failed(why)
        }
    }
}

fn write_to(
    source: &Source,
    config: &Path,
    bundle: &Bundle,
    order: &Order,
) -> Result<Applied, String> {
    let name = &order.name;
    let (entries, _) = bundle.index.for_os(source.os);
    let entry = entries
        .into_iter()
        .find(|e| e.name == *name)
        .ok_or_else(|| {
            crate::tr!(
                "{name}: 저장소 목록에 없음",
                "{name}: not in the registry's list"
            )
        })?;
    let (name, version) = (entry.name.clone(), entry.version.to_string());
    if let Some(asked) = &order.install {
        if entry.hashes() != *asked {
            return Err(t(
                "그사이 저장소의 목록이 바뀜: 다시 보고 설치하세요",
                "the registry's list changed meanwhile: look again and install",
            )
            .into());
        }
        let done = install::install(config, bundle, entry, source.hdir)?;
        return Ok(Applied::Installed {
            name,
            version,
            warnings: done.warnings,
        });
    }
    if !order.overwrite {
        let records = install::records(config)?;
        let record = records.iter().find(|r| r.name == name);
        if let Some(record) = record.filter(|r| r.files != entry.hashes()) {
            let dir = install::plugin_dir(config, &name);
            // (one that cannot be looked at is for `update` to refuse)
            if let Ok(changed) = install::edited(&dir, record)
                && !changed.is_empty()
            {
                let files = changed.iter().map(|f| drawable(f)).collect();
                return Ok(Applied::Edited { name, files });
            }
        }
    }
    let done = install::update(config, bundle, entry, source.hdir, order.overwrite)?;
    Ok(match done {
        Updated::Current => Applied::Current(name),
        Updated::Updated(done) => Applied::Updated {
            name,
            version,
            warnings: done.warnings,
        },
    })
}

#[cfg(test)]
mod tests;
