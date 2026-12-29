//! `<config>/plugin-data/<name>`: where a plugin keeps what it wants to keep,
//! outside its own folder, so no update, removal or fingerprint reaches it.
//! Its commands are told the place in `HDIR_PLUGIN_DATA`.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{drawable, registry};
use crate::i18n::t;

pub const VAR: &str = "HDIR_PLUGIN_DATA";

/// The data folder of the plugin in `plugins/<name>`; `None` for one whose
/// name is not one of a plugin ([`registry::valid_name`]).
pub fn dir(config_dir: &Path, name: &OsStr) -> Option<PathBuf> {
    let name = name.to_str().filter(|n| registry::valid_name(n))?;
    Some(config_dir.join("plugin-data").join(name))
}

/// Make [`dir`], for the user alone, or say why nothing may be run with it.
/// Only right before a command runs. Blocks: for a worker.
pub fn ensure(config_dir: &Path, name: &OsStr) -> Result<(), String> {
    #[cfg(unix)]
    // SAFETY: a plain syscall
    let own = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let own = 0;
    match dir(config_dir, name) {
        Some(data) => {
            crate::config::make_dir(config_dir).map_err(|why| cannot(config_dir, &why))?;
            // the one it is in first: nothing is made through a link
            data.parent().map_or(Ok(()), |p| own_folder(p, own))?;
            own_folder(&data, own)
        }
        None => Ok(()),
    }
}

/// A real folder at `path` that nobody else had a hand in; 0700 on Unix.
fn own_folder(path: &Path, own_uid: u32) -> Result<(), String> {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(cannot(path, &e)),
    }
    let meta = fs::symlink_metadata(path).map_err(|e| cannot(path, &e))?;
    // (on Windows a junction and every other reparse point too)
    if crate::cleanup::is_link(&meta) || !meta.is_dir() {
        return Err(cannot(
            path,
            &t("링크이거나 폴더가 아님", "a link, or not a folder"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if super::trust::exposed((meta.uid(), meta.gid()), meta.mode(), own_uid).is_some() {
            return Err(cannot(
                path,
                &t(
                    "주인이 다르거나 남이 쓸 수 있음",
                    "another's, or others can write it",
                ),
            ));
        }
        // the umask, or whoever made it, may have left it otherwise
        if meta.uid() == own_uid && meta.mode() & 0o777 != 0o700 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|e| cannot(path, &e))?;
        }
    }
    #[cfg(not(unix))]
    let _ = own_uid;
    Ok(())
}

fn cannot(path: &Path, why: &dyn std::fmt::Display) -> String {
    let path = drawable(&path.to_string_lossy());
    let why = drawable(&why.to_string());
    crate::tr!(
        "플러그인 자료 폴더를 쓸 수 없어 실행하지 않음: {path}: {why}",
        "not run, the plugin's data folder cannot be used: {path}: {why}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plugin_s_name_has_a_folder() {
        let config = Path::new("c");
        assert_eq!(
            dir(config, "s3".as_ref()),
            Some(config.join("plugin-data").join("s3"))
        );
        for bad in ["", "..", ".", "a/b", "a b", "한글", "a'b", "A", "nul", "a-"] {
            assert_eq!(dir(config, bad.as_ref()), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn another_user_s_folder_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("plugin-data");
        fs::create_dir(&path).unwrap();
        let owner = fs::metadata(&path).unwrap().uid();
        // (root's are taken: nothing to tell apart when the tests are root's)
        if owner != 0 {
            let why = own_folder(&path, owner + 1).unwrap_err();
            assert!(why.contains("plugin-data"), "{why}");
        }
        assert_eq!(own_folder(&path, owner), Ok(()));
    }
}
