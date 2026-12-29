//! The plugins of the config folder. Nowhere else is looked in: a plugin in
//! the folder on screen would let a downloaded repository run programs.

use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use super::drawable;
use super::manifest::{self, Manifest};
use crate::i18n::t;

pub const FILE: &str = "plugin.toml";
pub const MAX_PLUGINS: usize = 50;
/// A longer `plugin.toml` is not read.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    /// The folder's name, as it may be drawn.
    pub name: String,
    pub dir: PathBuf,
    /// The bytes that were read: the approval is made from these.
    pub source: Vec<u8>,
    pub manifest: Result<Manifest, String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub plugins: Vec<Plugin>,
    pub warnings: Vec<String>,
}

/// Reads `<config_dir>/plugins`. Blocks: for a worker thread.
pub fn find(config_dir: &Path) -> Found {
    let root = config_dir.join("plugins");
    let mut found = Found::default();
    let unreadable = |e: std::io::Error| {
        let why = drawable(&e.to_string());
        crate::tr!(
            "플러그인 폴더를 읽을 수 없음: {why}",
            "cannot read the plugins folder: {why}"
        )
    };
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) => {
            if e.kind() != ErrorKind::NotFound {
                found.warnings.push(unreadable(e));
            }
            return found;
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let dir = entry.path();
                // a folder that cannot be looked into is listed, with why
                let held = match fs::symlink_metadata(dir.join(FILE)) {
                    Ok(_) => true,
                    Err(e) => e.kind() == ErrorKind::PermissionDenied,
                };
                if dir.is_dir() && held {
                    names.push(entry.file_name());
                }
            }
            Err(e) => found.warnings.push(unreadable(e)),
        }
    }
    names.sort();
    if names.len() > MAX_PLUGINS {
        found.warnings.push(crate::tr!(
            "플러그인은 {MAX_PLUGINS}개까지만 읽음",
            "only {MAX_PLUGINS} plugins are read"
        ));
        names.truncate(MAX_PLUGINS);
    }
    found.plugins = names
        .into_iter()
        .map(|n| load(&root.join(&n), &n))
        .collect();
    // (every plugin is asked about once more then: docs/plugin-registry.md 5)
    if let Err(why) = super::install::records(config_dir) {
        found.warnings.push(crate::tr!(
            "설치 기록을 읽을 수 없음: {why}",
            "cannot read the install records: {why}"
        ));
    }
    found
}

pub(crate) fn load(dir: &Path, name: &OsStr) -> Plugin {
    let mut plugin = Plugin {
        name: drawable(&name.to_string_lossy()),
        dir: dir.to_path_buf(),
        source: Vec::new(),
        manifest: Err(String::new()),
        warnings: Vec::new(),
    };
    plugin.manifest = read(&dir.join(FILE)).and_then(|bytes| {
        plugin.source = bytes;
        let text = std::str::from_utf8(&plugin.source)
            .map_err(|_| t("plugin.toml이 UTF-8이 아님", "plugin.toml is not UTF-8").to_string())?;
        let (manifest, warnings) = manifest::parse(text)?;
        plugin.warnings = warnings;
        Ok(manifest)
    });
    plugin
}

fn read(file: &Path) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| {
        let why = drawable(&e.to_string());
        crate::tr!(
            "plugin.toml을 읽을 수 없음: {why}",
            "cannot read plugin.toml: {why}"
        )
    };
    // looked at before it is opened: opening a FIFO waits for a writer
    if !fs::metadata(file).map_err(failed)?.is_file() {
        return Err(t("plugin.toml이 파일이 아님", "plugin.toml is not a file").into());
    }
    let mut bytes = Vec::new();
    fs::File::open(file)
        .map_err(failed)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(t("plugin.toml이 너무 큼", "plugin.toml is too long").into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "api = 1\ntitle = \"t\"\nlist = [\"x\"]\n";

    fn put(config: &Path, name: &str, text: &str) {
        let dir = config.join("plugins").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE), text).unwrap();
    }

    fn names(f: &Found) -> Vec<&str> {
        f.plugins.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn direct_subfolders_with_a_manifest_in_name_order() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path();
        put(config, "나 둘's", GOOD);
        put(config, "a b", GOOD);
        put(config, "broken", "api = 9");
        fs::create_dir_all(config.join("plugins/empty/inner")).unwrap();
        fs::write(config.join("plugins/empty/inner").join(FILE), GOOD).unwrap();
        fs::write(config.join("plugins/loose.toml"), GOOD).unwrap();
        fs::write(config.join(FILE), GOOD).unwrap();
        fs::create_dir_all(config.join("other")).unwrap();
        fs::write(config.join("other").join(FILE), GOOD).unwrap();

        let f = find(config);
        assert_eq!(names(&f), ["a b", "broken", "나 둘's"]);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
        assert!(f.plugins[0].manifest.is_ok() && f.plugins[2].manifest.is_ok());
        assert!(f.plugins[1].manifest.is_err());
        assert_eq!(f.plugins[0].source, GOOD.as_bytes());
        assert_eq!(f.plugins[0].dir, config.join("plugins").join("a b"));
    }

    #[test]
    fn install_records_that_cannot_be_read_are_warned_of() {
        let tmp = tempfile::tempdir().unwrap();
        put(tmp.path(), "a", GOOD);
        fs::write(tmp.path().join("plugin-installs.toml"), "[[plugin]\n").unwrap();
        let f = find(tmp.path());
        assert_eq!(names(&f), ["a"]);
        assert_eq!(f.warnings.len(), 1, "{:?}", f.warnings);
        assert!(f.warnings[0].contains("plugin-installs.toml"));
    }

    #[test]
    fn no_plugins_folder_is_silent() {
        let tmp = tempfile::tempdir().unwrap();
        let f = find(tmp.path());
        assert!(f.plugins.is_empty() && f.warnings.is_empty());
    }

    #[test]
    fn at_most_fifty_with_a_warning() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..53 {
            put(tmp.path(), &format!("p{i:02}"), GOOD);
        }
        let f = find(tmp.path());
        assert_eq!((f.plugins.len(), f.warnings.len()), (50, 1));
        assert_eq!(f.plugins[49].name, "p49");
    }

    #[test]
    fn a_manifest_that_is_no_small_file_is_that_plugins_error() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("plugins/dir").join(FILE)).unwrap();
        let long = format!("{GOOD}#{}", "x".repeat(MAX_MANIFEST_BYTES as usize));
        put(tmp.path(), "long", &long);
        put(tmp.path(), "good", GOOD);
        let f = find(tmp.path());
        assert_eq!(names(&f), ["dir", "good", "long"]);
        assert!(f.plugins[0].manifest.is_err());
        assert!(f.plugins[1].manifest.is_ok());
        assert!(f.plugins[2].manifest.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_the_manifest_does_not_block() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plugins/p");
        fs::create_dir_all(&dir).unwrap();
        let path = std::ffi::CString::new(dir.join(FILE).into_os_string().into_encoded_bytes());
        // SAFETY: a NUL-terminated path inside the temp folder
        assert_eq!(unsafe { libc::mkfifo(path.unwrap().as_ptr(), 0o600) }, 0);
        assert!(find(tmp.path()).plugins[0].manifest.is_err());
    }
}
