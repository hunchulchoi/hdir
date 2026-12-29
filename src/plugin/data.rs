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

/// The data folder of the plugin in `plugins/<name>`, as a whole path: a
/// plugin starts in another folder than hdir. `None` for one whose name is
/// not one of a plugin ([`registry::valid_name`]).
pub fn dir(config_dir: &Path, name: &OsStr) -> Option<PathBuf> {
    let name = name.to_str().filter(|n| registry::valid_name(n))?;
    let config_dir = std::path::absolute(config_dir).ok()?;
    Some(config_dir.join("plugin-data").join(name))
}

/// Why there is no data folder.
#[derive(Debug, PartialEq, Eq)]
pub enum No {
    /// It is not there and cannot be made: a full or read-only disk. The
    /// commands run without [`VAR`].
    Room(String),
    /// What is in its place may be somebody else's: nothing is run.
    Trust(String),
}

/// Make [`dir`], for the user alone. Only right before a command runs.
/// Blocks: for a worker.
pub fn ensure(config_dir: &Path, name: &OsStr) -> Result<(), No> {
    #[cfg(unix)]
    // SAFETY: a plain syscall
    let own = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let own = 0;
    match dir(config_dir, name) {
        Some(data) => {
            crate::config::make_dir(config_dir).map_err(|why| not_made(config_dir, &why))?;
            // the one it is in first: nothing is made through a link
            data.parent().map_or(Ok(()), |p| own_folder(p, own))?;
            own_folder(&data, own)
        }
        None => Ok(()),
    }
}

/// Why a data folder with this owner, group and mode is not used by the user
/// `own_uid`.
#[cfg(unix)]
fn refusal((uid, gid): (u32, u32), mode: u32, own_uid: u32) -> Option<&'static str> {
    // root's passes [`exposed`](super::trust::exposed): the user could not
    // use it, and root does not hand one over that was there
    if uid != own_uid {
        Some(t("주인이 다른 사용자", "it is another user's"))
    } else if super::trust::exposed((uid, gid), mode, own_uid).is_some() {
        Some(t("남이 쓸 수 있음", "others can write it"))
    } else if uid == 0 && mode & 0o777 != 0o700 {
        Some(t("root의 것인데 0700이 아님", "root's, and not 0700"))
    } else {
        None
    }
}

/// A real folder at `path` that nobody else had a hand in; 0700 on Unix. One
/// that root makes in a user's folder is the user's ([`make_dirs`]).
///
/// [`make_dirs`]: crate::platform::make_dirs
fn own_folder(path: &Path, own_uid: u32) -> Result<(), No> {
    // (what is there already and is no folder is said below)
    if let Err(e) = crate::platform::make_dirs(path, true)
        && fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
    {
        return Err(not_made(path, &e));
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
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        // looked at and changed by one handle: a chmod by name follows links
        let folder = fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| cannot(path, &e))?;
        let meta = folder.metadata().map_err(|e| cannot(path, &e))?;
        if let Some(why) = refusal((meta.uid(), meta.gid()), meta.mode(), own_uid) {
            return Err(cannot(path, &why));
        }
        // whoever made it may have left it otherwise
        if meta.mode() & 0o777 != 0o700 {
            folder
                .set_permissions(fs::Permissions::from_mode(0o700))
                .map_err(|e| cannot(path, &e))?;
        }
    }
    #[cfg(not(unix))]
    let _ = own_uid;
    Ok(())
}

fn not_made(path: &Path, why: &dyn std::fmt::Display) -> No {
    let path = drawable(&path.to_string_lossy());
    let why = drawable(&why.to_string());
    No::Room(crate::tr!(
        "플러그인 자료 폴더를 만들 수 없어 {VAR} 없이 실행함: {path}: {why}",
        "run without {VAR}, the plugin's data folder cannot be made: {path}: {why}"
    ))
}

fn cannot(path: &Path, why: &dyn std::fmt::Display) -> No {
    let path = drawable(&path.to_string_lossy());
    let why = drawable(&why.to_string());
    No::Trust(crate::tr!(
        "플러그인 자료 폴더를 쓸 수 없어 실행하지 않음: {path}: {why}",
        "not run, the plugin's data folder cannot be used: {path}: {why}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plugin_s_name_has_a_folder() {
        let config = Path::new("c");
        // (the plugin starts in another folder than hdir)
        let here = std::env::current_dir().unwrap();
        assert_eq!(
            dir(config, "s3".as_ref()),
            Some(here.join("c").join("plugin-data").join("s3"))
        );
        for bad in ["", "..", ".", "a/b", "a b", "한글", "a'b", "A", "nul", "a-"] {
            assert_eq!(dir(config, bad.as_ref()), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_one_s_own_folder_is_used() {
        // root's: the user could not enter it, or it is open to everybody
        assert!(refusal((0, 0), 0o40755, 501).is_some());
        assert!(refusal((0, 0), 0o40700, 501).is_some());
        // as root: its own that is not 0700 stays as it is, and a user's is
        // another's
        assert!(refusal((0, 0), 0o40755, 0).is_some());
        assert!(refusal((501, 501), 0o40700, 0).is_some());
        assert!(refusal((0, 0), 0o40700, 0).is_none());
        assert!(refusal((501, 501), 0o40755, 501).is_none());
        assert!(refusal((501, 20), 0o40777, 501).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn another_user_s_folder_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("plugin-data");
        fs::create_dir(&path).unwrap();
        let owner = fs::metadata(&path).unwrap().uid();
        let No::Trust(why) = own_folder(&path, owner + 1).unwrap_err() else {
            panic!("not refused");
        };
        let named = format!("{}: ", drawable(&path.to_string_lossy()));
        assert!(why.contains(&named), "{why}");
        assert_eq!(own_folder(&path, owner), Ok(()));
    }
}
