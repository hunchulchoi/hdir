//! The user's yes to a plugin, in `plugin-approvals.toml`: a hash over the
//! folder and the fingerprint of its files, so either being another asks
//! again. The recipes of a folder have a [`Book`] of their own (HDIR-572).
//! Blocking, for a worker.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::drawable;
use crate::checksum::Sha256;
use crate::platform::os_bytes;

/// A file of yeses.
pub struct Book {
    /// Its name in the config folder.
    file: &'static str,
    /// What a yes is under in it.
    table: &'static str,
    /// What it is, for whoever opens it.
    about: &'static str,
}

const PLUGINS: Book = Book {
    file: "plugin-approvals.toml",
    table: "plugin",
    about: "Plugins that were allowed to run.",
};

/// The folders whose recipe file was allowed.
pub const RECIPES: Book = Book {
    file: "recipe-approvals.toml",
    table: "recipe",
    about: "Recipe files of folders that were allowed.",
};

pub fn file(config_dir: &Path) -> PathBuf {
    PLUGINS.path(config_dir)
}

/// Whether the plugin in `plugin_dir` was allowed with these files.
pub fn approved(config_dir: &Path, plugin_dir: &Path, print: &str) -> bool {
    PLUGINS.approved(config_dir, plugin_dir, print)
}

/// Why the file may not be believed: another's, or another can write it.
pub fn trusted(config_dir: &Path) -> Result<(), String> {
    PLUGINS.trusted(config_dir)
}

/// Take back the yes for the folder: what is put there next is asked about,
/// even where its fingerprint is the same.
pub fn forget(config_dir: &Path, plugin_dir: &Path) -> Result<(), String> {
    PLUGINS.forget(config_dir, plugin_dir)
}

/// Remember the yes, in place of an earlier one for the folder.
pub fn remember(config_dir: &Path, plugin_dir: &Path, print: &str) -> Result<(), String> {
    PLUGINS.remember(config_dir, plugin_dir, print)
}

impl Book {
    pub fn path(&self, config_dir: &Path) -> PathBuf {
        config_dir.join(self.file)
    }

    /// Whether `folder` was allowed with this fingerprint.
    pub fn approved(&self, config_dir: &Path, folder: &Path, print: &str) -> bool {
        let yes = seal(folder, print);
        (self.rows(config_dir)).is_ok_and(|rows| rows.iter().any(|r| r.yes == yes))
    }

    /// Why the file may not be believed: another's, or another can write it.
    pub fn trusted(&self, config_dir: &Path) -> Result<(), String> {
        #[cfg(unix)]
        {
            let file = self.path(config_dir);
            if let Some(how) = exposed_file(&file) {
                let file = drawable(&file.to_string_lossy());
                return Err(match how {
                    super::trust::Exposed::Owner => crate::tr!(
                        "승인 파일의 주인이 다른 사용자라 읽지 않음: {file}",
                        "the approvals are another user's, not read: {file}"
                    ),
                    super::trust::Exposed::Writable => crate::tr!(
                        "남이 쓸 수 있는 승인 파일은 읽지 않음 (chmod go-w): {file}",
                        "others can write the approvals, not read (chmod go-w): {file}"
                    ),
                });
            }
        }
        #[cfg(not(unix))]
        let _ = config_dir;
        Ok(())
    }

    /// Why no yes in it counts, if none does.
    pub fn usable(&self, config_dir: &Path) -> Result<(), String> {
        self.rows(config_dir).map(drop)
    }

    /// Take back the yes for `folder`.
    pub fn forget(&self, config_dir: &Path, folder: &Path) -> Result<(), String> {
        let path = folder.to_string_lossy().into_owned();
        let mut rows = self.rows(config_dir)?;
        let before = rows.len();
        rows.retain(|r| r.path != path);
        if rows.len() == before {
            return Ok(());
        }
        self.save(config_dir, &rows)
    }

    /// Remember the yes, in place of an earlier one for `folder`.
    pub fn remember(&self, config_dir: &Path, folder: &Path, print: &str) -> Result<(), String> {
        let path = folder.to_string_lossy().into_owned();
        let mut rows = self.rows(config_dir)?;
        rows.retain(|r| r.path != path);
        rows.push(Row {
            path,
            yes: seal(folder, print),
        });
        self.save(config_dir, &rows)
    }

    fn save(&self, config_dir: &Path, rows: &[Row]) -> Result<(), String> {
        let (about, table) = (self.about, self.table);
        let mut text = format!("# {about} Safe to delete: hdir asks again.\n");
        for r in &rows[rows.len().saturating_sub(MOST)..] {
            let value = |s: &str| toml::Value::String(s.to_string());
            let (path, yes) = (value(&r.path), value(&r.yes));
            text.push_str(&format!("\n[[{table}]]\npath = {path}\nyes = {yes}\n"));
        }
        let file = self.path(config_dir);
        crate::config::make_dir(config_dir)
            .and_then(|()| crate::config::write_through(&file, &text))
            .map_err(|why| {
                let file = drawable(&file.to_string_lossy());
                crate::tr!("{file} 쓰기 실패: {why}", "could not write {file}: {why}")
            })
    }

    /// An error when there is a file that is not understood: nothing in it
    /// counts, and it is not written over.
    fn rows(&self, config_dir: &Path) -> Result<Vec<Row>, String> {
        self.trusted(config_dir)?;
        let file = self.path(config_dir);
        let wrong = |why: &dyn std::fmt::Display| {
            let file = drawable(&file.to_string_lossy());
            crate::tr!("{file} 읽기 실패: {why}", "could not read {file}: {why}")
        };
        match std::fs::metadata(&file) {
            Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {}
            Err(e) if crate::config::no_file(&file, &e) => return Ok(Vec::new()),
            Err(e) => return Err(wrong(&e)),
            Ok(_) => return Err(wrong(&"?")),
        }
        let text = std::fs::read_to_string(&file).map_err(|e| wrong(&e))?;
        let mut read: toml::Table = toml::from_str(&text).map_err(|e| wrong(&e.message()))?;
        let Some(rows) = read.remove(self.table) else {
            return Ok(Vec::new());
        };
        rows.try_into()
            .map_err(|e: toml::de::Error| wrong(&e.message()))
    }
}

/// Who else may have written `file`. (One that is not there, or cannot be
/// looked at, is for whoever reads it.)
#[cfg(unix)]
pub(super) fn exposed_file(file: &Path) -> Option<super::trust::Exposed> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: a plain syscall
    let own = unsafe { libc::geteuid() };
    let m = std::fs::metadata(file).ok()?;
    super::trust::exposed((m.uid(), m.gid()), m.mode(), own)
}

/// Rows kept; the oldest go first.
const MOST: usize = 500;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// `path` is for whoever reads the file; `yes` has it too.
#[derive(Deserialize)]
struct Row {
    path: String,
    yes: String,
}

fn seal(plugin_dir: &Path, print: &str) -> String {
    let mut sha = Sha256::new();
    for part in [&os_bytes(plugin_dir.as_os_str())[..], print.as_bytes()] {
        sha.update(&(part.len() as u64).to_le_bytes());
        sha.update(part);
    }
    sha.finalize_hex()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_holds_for_that_folder_and_those_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (conf, a, b) = (
            tmp.path().join("c"),
            tmp.path().join("a b's 한글"),
            tmp.path(),
        );
        assert!(!approved(&conf, &a, "1"));
        remember(&conf, &a, "1").unwrap();
        assert!(approved(&conf, &a, "1"));
        assert!(!approved(&conf, &a, "2"));
        assert!(!approved(&conf, b, "1"));
        remember(&conf, b, "1").unwrap();
        remember(&conf, &a, "2").unwrap();
        assert!(approved(&conf, &a, "2") && !approved(&conf, &a, "1"));
        assert!(approved(&conf, b, "1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file(&conf)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_file_that_is_not_understood_approves_nothing_and_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        remember(tmp.path(), tmp.path(), "1").unwrap();
        std::fs::write(file(tmp.path()), "[[plugin]\n").unwrap();
        assert!(!approved(tmp.path(), tmp.path(), "1"));
        assert!(remember(tmp.path(), tmp.path(), "1").is_err());
        let kept = std::fs::read_to_string(file(tmp.path())).unwrap();
        assert_eq!(kept, "[[plugin]\n");
    }

    #[test]
    fn a_yes_in_one_book_is_none_in_the_other() {
        let tmp = tempfile::tempdir().unwrap();
        remember(tmp.path(), tmp.path(), "1").unwrap();
        assert!(!RECIPES.approved(tmp.path(), tmp.path(), "1"));
        RECIPES.remember(tmp.path(), tmp.path(), "2").unwrap();
        assert!(RECIPES.approved(tmp.path(), tmp.path(), "2"));
        assert!(!approved(tmp.path(), tmp.path(), "2"));
        // nor when one is put in the place of the other
        std::fs::copy(file(tmp.path()), RECIPES.path(tmp.path())).unwrap();
        assert!(!RECIPES.approved(tmp.path(), tmp.path(), "1"));
        RECIPES.forget(tmp.path(), tmp.path()).unwrap();
        assert!(approved(tmp.path(), tmp.path(), "1"));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_others_can_write_approves_nothing_and_says_why() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        remember(tmp.path(), tmp.path(), "1").unwrap();
        assert_eq!(trusted(tmp.path()), Ok(()));
        let all = std::fs::Permissions::from_mode(0o666);
        std::fs::set_permissions(file(tmp.path()), all).unwrap();
        let why = trusted(tmp.path()).unwrap_err();
        assert!(why.contains("plugin-approvals.toml"), "{why}");
        assert!(!approved(tmp.path(), tmp.path(), "1"));
        assert!(remember(tmp.path(), tmp.path(), "2").is_err());
    }
}
