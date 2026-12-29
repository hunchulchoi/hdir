//! The user's yes to a plugin, in `plugin-approvals.toml`: a hash over the
//! folder and the fingerprint of its files, so either being another asks
//! again. Blocking, for a worker.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::drawable;
use crate::checksum::Sha256;
use crate::platform::os_bytes;

pub fn file(config_dir: &Path) -> PathBuf {
    config_dir.join("plugin-approvals.toml")
}

/// Whether the plugin in `plugin_dir` was allowed with these files.
pub fn approved(config_dir: &Path, plugin_dir: &Path, print: &str) -> bool {
    let yes = seal(plugin_dir, print);
    rows(config_dir).is_ok_and(|rows| rows.iter().any(|r| r.yes == yes))
}

/// Why the file may not be believed: another's, or another can write it.
pub fn trusted(config_dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let file = file(config_dir);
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

/// Take back the yes for the folder: what is put there next is asked about,
/// even where its fingerprint is the same.
pub fn forget(config_dir: &Path, plugin_dir: &Path) -> Result<(), String> {
    let path = plugin_dir.to_string_lossy().into_owned();
    let mut rows = rows(config_dir)?;
    let before = rows.len();
    rows.retain(|r| r.path != path);
    if rows.len() == before {
        return Ok(());
    }
    save(config_dir, &rows)
}

/// Remember the yes, in place of an earlier one for the folder.
pub fn remember(config_dir: &Path, plugin_dir: &Path, print: &str) -> Result<(), String> {
    let path = plugin_dir.to_string_lossy().into_owned();
    let mut rows = rows(config_dir)?;
    rows.retain(|r| r.path != path);
    rows.push(Row {
        path,
        yes: seal(plugin_dir, print),
    });
    save(config_dir, &rows)
}

fn save(config_dir: &Path, rows: &[Row]) -> Result<(), String> {
    let mut text =
        String::from("# Plugins that were allowed to run. Safe to delete: hdir asks again.\n");
    for r in &rows[rows.len().saturating_sub(MOST)..] {
        let value = |s: &str| toml::Value::String(s.to_string());
        let (path, yes) = (value(&r.path), value(&r.yes));
        text.push_str(&format!("\n[[plugin]]\npath = {path}\nyes = {yes}\n"));
    }
    let file = file(config_dir);
    crate::config::make_dir(config_dir)
        .and_then(|()| crate::config::write_through(&file, &text))
        .map_err(|why| {
            let file = drawable(&file.to_string_lossy());
            crate::tr!("{file} 쓰기 실패: {why}", "could not write {file}: {why}")
        })
}

/// Rows kept; the oldest go first.
const MOST: usize = 500;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct Approvals {
    #[serde(default)]
    plugin: Vec<Row>,
}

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

/// An error when there is a file that is not understood: nothing in it
/// counts, and it is not written over.
fn rows(config_dir: &Path) -> Result<Vec<Row>, String> {
    trusted(config_dir)?;
    let file = file(config_dir);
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
    let read: Approvals = toml::from_str(&text).map_err(|e| wrong(&e.message()))?;
    Ok(read.plugin)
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
