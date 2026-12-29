//! `sudo hdir` may run with the home of a user (macOS keeps `HOME`). What
//! root made of the plugin registry there, the user could not use afterwards,
//! and plugin code from the net is not for root to put into a user's folder.
//! So such a root writes nothing of the registry: it looks and lists, and
//! installs, updates and removes nothing.

use std::path::Path;

use super::drawable;

/// Whether this is root and the config folder is another user's; where it is
/// not there yet, the nearest folder above it that is.
pub fn in_users_folder(config_dir: &Path) -> bool {
    #[cfg(test)]
    if pretended(config_dir) {
        return true;
    }
    #[cfg(not(unix))]
    let _ = config_dir;
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        // (no other has to look at the disk: this is asked on the UI thread too)
        if euid == 0 {
            return judge(config_dir, euid);
        }
    }
    false
}

#[cfg(unix)]
fn judge(config_dir: &Path, euid: u32) -> bool {
    // (where root cannot tell where it would write, it does not)
    let Ok(real) = crate::config::real_dir(config_dir) else {
        return true;
    };
    let there = real
        .ancestors()
        .find(|d| d.as_os_str().is_empty() || d.is_dir());
    there.is_some_and(|d| crate::platform::Heir::seen_by(d, euid).is_some())
}

/// What is said instead of an install, an update or a removal.
pub fn refusal(config_dir: &Path) -> Result<(), String> {
    if !in_users_folder(config_dir) {
        return Ok(());
    }
    let folder = drawable(&config_dir.to_string_lossy());
    Err(crate::tr!(
        "{folder}: 사용자의 설정 폴더라 root는 플러그인을 설치·업데이트·제거하지 않음. sudo 없이 그 사용자로 실행하세요",
        "{folder}: a user's config folder, root does not install, update or remove plugins in it. Run hdir as that user, without sudo"
    ))
}

#[cfg(test)]
static PRETENDED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Tests: hdir takes itself to be root in this folder of a user, on every
/// thread, for as long as the guard is there.
#[cfg(test)]
pub(crate) struct AsRoot(std::path::PathBuf);

#[cfg(test)]
pub(crate) fn pretend(config_dir: &Path) -> AsRoot {
    PRETENDED.lock().unwrap().push(config_dir.to_path_buf());
    AsRoot(config_dir.to_path_buf())
}

#[cfg(test)]
fn pretended(config_dir: &Path) -> bool {
    PRETENDED.lock().unwrap().iter().any(|p| p == config_dir)
}

#[cfg(test)]
impl Drop for AsRoot {
    fn drop(&mut self) {
        PRETENDED.lock().unwrap().retain(|p| *p != self.0);
    }
}

#[cfg(test)]
mod tests;
