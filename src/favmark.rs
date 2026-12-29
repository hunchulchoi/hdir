//! Which folders are favorites, for marking them in lists. Pure text
//! comparison: nothing here reads the disk, so it may run while drawing.

use std::collections::HashSet;
use std::path::Path;

use crate::dircmp::NameRule;
use crate::places::HotEntry;

/// The mark of a favorite folder. Drawing uses its width as ratatui
/// measures it.
pub const MARK: &str = "★";

/// `text` as compared: repeated and `.` parts and the separators at the end
/// are dropped (a root keeps its own). With `windows`, `/` is `\` and case
/// does not matter.
pub fn normalize(text: &str, windows: bool) -> String {
    let (text, sep) = if windows {
        (text.replace('/', "\\").to_lowercase(), '\\')
    } else {
        (text.to_string(), '/')
    };
    // the leading separators are the root (two on Windows: a share)
    let lead = text.chars().take_while(|&c| c == sep).count();
    let lead = lead.min(if windows { 2 } else { 1 });
    let parts: Vec<&str> = text
        .split(sep)
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    format!(
        "{}{}",
        sep.to_string().repeat(lead),
        parts.join(&sep.to_string())
    )
}

/// The key of a local `path`; `None` for a name that is not UTF-8 (the
/// favorites file cannot hold one).
pub(crate) fn key(path: &Path, windows: bool, names: NameRule) -> Option<String> {
    // Windows: a panel may spell a folder `\\?\C:\...`
    let path = crate::platform::shown_path(path);
    Some(names.fold(&normalize(path.to_str()?, windows)))
}

/// The favorite folders as a set.
#[derive(Debug, Default)]
pub struct FavMarks {
    keys: HashSet<String>,
    windows: bool,
    names: NameRule,
    /// Test seam: how many paths were looked up.
    #[cfg(test)]
    pub lookups: std::sync::atomic::AtomicUsize,
}

impl FavMarks {
    /// Folders, and both sides of every left + right pair.
    pub fn build(entries: &[HotEntry]) -> Self {
        Self::build_for(entries, cfg!(windows), NameRule::platform())
    }

    pub fn build_for(entries: &[HotEntry], windows: bool, names: NameRule) -> Self {
        let keys = entries
            .iter()
            .flat_map(|e| {
                let pair = e.pair_paths();
                [e.path(), pair.map(|p| p.0), pair.map(|p| p.1)]
            })
            .flatten()
            .filter_map(|p| key(p, windows, names))
            .collect();
        Self {
            keys,
            windows,
            names,
            #[cfg(test)]
            lookups: Default::default(),
        }
    }

    /// Whether the folder `path` (on this computer) is a favorite.
    pub fn contains(&self, path: &Path) -> bool {
        #[cfg(test)]
        self.lookups
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        !self.keys.is_empty()
            && key(path, self.windows, self.names).is_some_and(|k| self.keys.contains(&k))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn set(items: &[HotEntry], windows: bool) -> FavMarks {
        FavMarks::build_for(items, windows, NameRule::EXACT)
    }

    #[test]
    fn normalize_drops_trailing_and_repeated_separators_and_keeps_roots() {
        assert_eq!(normalize("/a/b/", false), "/a/b");
        assert_eq!(normalize("/a//b/./", false), "/a/b");
        assert_eq!(normalize("/", false), "/");
        assert_eq!(normalize("/a/b.", false), "/a/b.");
        assert_eq!(normalize("/a\\b", false), "/a\\b");
        assert_eq!(normalize(r"C:\Work\", true), r"c:\work");
        assert_eq!(normalize(r"C:\", true), normalize("c:/", true));
        assert_eq!(normalize(r"\\Srv\Share\", true), r"\\srv\share");
        assert_eq!(normalize(r"C:\x\foo.", true), r"c:\x\foo.");
    }

    #[test]
    fn normalize_ignores_case_only_on_windows() {
        let items = [HotEntry::dir("/Srv/Web/", None)];
        assert!(set(&items, false).contains(Path::new("/Srv/Web")));
        assert!(!set(&items, false).contains(Path::new("/srv/web")));
        let items = [HotEntry::dir(r"C:\Srv\Web", None)];
        assert!(set(&items, true).contains(Path::new("c:/srv/web/")));
    }

    #[test]
    fn a_name_matches_as_the_file_system_of_the_computer_compares_names() {
        use unicode_normalization::UnicodeNormalization;
        let composed = "/u/월간 보고서";
        let decomposed: String = composed.nfd().collect();
        assert_ne!(composed, decomposed);
        let mac = cfg!(target_os = "macos");
        for (fav, path) in [(composed, decomposed.as_str()), (&decomposed, composed)] {
            let s = FavMarks::build(&[HotEntry::dir(fav, None)]);
            assert_eq!(s.contains(Path::new(path)), mac, "{fav:?} {path:?}");
            assert!(s.contains(Path::new(fav)));
        }
        let s = FavMarks::build(&[HotEntry::dir("/Users/me/Documents", None)]);
        assert_eq!(
            s.contains(Path::new("/users/me/documents")),
            mac || cfg!(windows)
        );
    }

    #[test]
    fn the_set_holds_folders_and_both_sides_of_pairs() {
        let s = set(
            &[
                HotEntry::dir("/one 폴더 'q'", Some("이름")),
                HotEntry::Separator,
                HotEntry::pair("/left", "/right", None),
            ],
            false,
        );
        for p in ["/one 폴더 'q'", "/left", "/right"] {
            assert!(s.contains(Path::new(p)), "{p}");
        }
        for p in ["/one", "/left/sub", "/", ""] {
            assert!(!s.contains(Path::new(p)), "{p}");
        }
        assert!(!set(&[], false).contains(Path::new("/left")));
    }

    #[test]
    fn a_name_below_the_root_matches() {
        let s = set(&[HotEntry::dir("/etc", None)], false);
        assert!(s.contains(&PathBuf::from("/").join("etc")));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_never_a_favorite() {
        use std::os::unix::ffi::OsStrExt;
        let s = set(&[HotEntry::dir("/a\u{fffd}", None)], false);
        assert!(s.contains(Path::new("/a\u{fffd}")));
        assert!(!s.contains(Path::new(std::ffi::OsStr::from_bytes(b"/a\xff"))));
    }
}
