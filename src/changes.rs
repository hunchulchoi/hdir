//! What is new in each version (HDIR-535): `changes.txt` in this program, and
//! the newer one a server gives, read with the same strict parser. What a
//! server answers is untrusted: only strict versions and cleaned, bounded
//! lines leave [`parse`]. The app glue is `app/news_glue.rs`.

use crate::update::Version;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The file as it was when this program was built.
pub const OWN: &str = include_str!("../changes.txt");
/// The one of the newest release.
pub const URL: &str = "https://hunchulchoi.github.io/hdir/changes.txt";

/// More of anything is not shown.
const MAX_VERSIONS: usize = 100;
const MAX_CHANGES: usize = 40;
const MAX_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub ko: Vec<String>,
    pub en: Vec<String>,
}

/// The versions of `text`, the newest first. Lines it does not know are
/// passed over: a later hdir may write more into it.
pub fn parse(text: &str) -> Vec<Release> {
    let mut all: Vec<Release> = Vec::new();
    // the one being read; `None`: what comes belongs to no version
    let mut open: Option<Release> = None;
    let mut close = |r: Option<Release>| {
        if let Some(r) = r
            && !(r.ko.is_empty() && r.en.is_empty())
            && all.len() < MAX_VERSIONS
            && all.iter().all(|a| a.version != r.version)
        {
            all.push(r);
        }
    };
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("## ") {
            close(open.take());
            open = Version::parse(name).map(|version| Release {
                version,
                ko: Vec::new(),
                en: Vec::new(),
            });
        } else if let Some(r) = &mut open {
            let (to, said) = match (line.strip_prefix("ko: "), line.strip_prefix("en: ")) {
                (Some(said), _) => (&mut r.ko, said),
                (_, Some(said)) => (&mut r.en, said),
                _ => continue,
            };
            let said = said.trim();
            if !said.is_empty() && to.len() < MAX_CHANGES {
                to.push(bounded(said));
            }
        }
    }
    close(open);
    all
}

/// Safe to draw, and no longer than [`MAX_CHARS`].
fn bounded(said: &str) -> String {
    let said = crate::dialog::clean(said);
    if said.chars().count() <= MAX_CHARS {
        return said;
    }
    let mut cut: String = said.chars().take(MAX_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// What came after `after`, up to `to`, as lines for a window in the language
/// in use; with the version above each one's when there are several. Without
/// `after` what is new in `to` alone.
pub fn lines(releases: &[Release], after: Option<Version>, to: Version) -> Vec<String> {
    let new = |r: &&Release| match after {
        Some(after) => after < r.version && r.version <= to,
        None => r.version == to,
    };
    let mut new: Vec<&Release> = releases.iter().filter(new).collect();
    new.sort_by_key(|r| std::cmp::Reverse(r.version));
    let named = new.len() > 1;
    let said = |r: &Release| {
        let mut both = [&r.ko, &r.en];
        if crate::i18n::lang() == crate::i18n::Lang::En {
            both.reverse();
        }
        let mine = both.into_iter().find(|l| !l.is_empty());
        mine.cloned().unwrap_or_default()
    };
    new.into_iter()
        .flat_map(|r| {
            let name = named.then(|| r.version.to_string());
            let said = said(r).into_iter().map(|l| format!("- {l}"));
            name.into_iter().chain(said)
        })
        .collect()
}

/// What ran here before the version that runs now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    Version(Version),
    /// An hdir of before 0.1.61, which did not write it down.
    Unknown,
}

/// The file beside the kept answers of the check that says which version's
/// changes were shown last: one for all hdir of the user.
fn seen_path(state: &Path) -> PathBuf {
    state.with_file_name("seen-version")
}

/// Whether `current` runs here for the first time after an older one.
/// `began`: the unix time this program started at. `take`: what is new is
/// about to be shown, so no other hdir and no later start does; `None` when
/// another one was faster, or it cannot be written down. Blocks.
pub fn after_update(state: &Path, current: Version, began: u64, take: bool) -> Option<Before> {
    let path = seen_path(state);
    crate::update::alone(&path, || {
        let written = || crate::update::write_line(&path, &current.to_string());
        let before = match std::fs::File::open(&path) {
            Ok(file) => {
                let mut text = String::new();
                // (what cannot be read as text is no version either)
                let _ = file.take(100).read_to_string(&mut text);
                match Version::parse(text.trim_end()) {
                    Some(seen) if seen >= current => return None,
                    Some(seen) => Before::Version(seen),
                    None => Before::Unknown,
                }
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
            Err(_) if crate::update::checked_before(state, began) => Before::Unknown,
            // the first hdir on this computer: the next update has a version
            Err(_) => {
                let _ = written();
                return None;
            }
        };
        (!take || written().is_ok()).then_some(before)
    })
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
