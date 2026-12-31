//! The folders for what hdir puts in the temp folder: the copy of a server's
//! file that an editor or a program is given, the old content while a save
//! writes, a package to upload, the draft of a wiki page, the text of a commit,
//! what git and ssh are given or write in a file, and the scripts that programs
//! are started with. Only this user (on Windows
//! SYSTEM and administrators, too) can look into them from the moment they are
//! there, whoever the temp folder lets in.

use std::io;
use std::path::Path;

/// A copy that is edited or opened.
pub const COPY: &str = "hdir-remote-";
/// What was in a file that a save writes over.
pub const ORIGINAL: &str = "hdir-original-";
/// The draft of a wiki page, or the text of a commit, for an editor.
pub const WIKI: &str = "hdir-wiki-";
pub const COMMIT: &str = "hdir-commit-";
/// What git reads from a file, or writes to one; and the log of ssh.
pub const GIT: &str = "hdir-git-";
pub const SSH_LOG: &str = "hdir-ssh-";
/// What `tar` packs for an upload.
pub const PACKAGE: &str = "hdir-pkg-";
/// The scripts of [`Scripts`](crate::assoc::Scripts).
pub const SCRIPTS: &str = "hdir-assoc-";

/// Removed on drop, unless told to `keep()`.
#[cfg(not(windows))]
pub type Folder = tempfile::TempDir;
#[cfg(windows)]
pub type Folder = crate::platform::PrivateDir;

#[cfg(all(test, windows))]
thread_local! {
    /// A disk that keeps no access rules.
    pub(crate) static NO_RULES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A new folder in `parent`. On Windows some places cannot close a folder to
/// others (FAT, some file servers): there it is as open as `parent`
/// ([`is_private`]).
pub fn folder(prefix: &str, parent: &Path) -> io::Result<Folder> {
    #[cfg(windows)]
    {
        #[cfg(test)]
        if NO_RULES.get() {
            return Folder::create(prefix, parent, false);
        }
        Folder::create_in(prefix, parent)
    }
    #[cfg(not(windows))]
    {
        let mut b = tempfile::Builder::new();
        b.prefix(prefix);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // whatever the umask
            b.permissions(std::fs::Permissions::from_mode(0o700));
        }
        b.tempdir_in(parent)
    }
}

/// A file that another program is to read or to write, in a [`Folder`] of its
/// own. Both go with this.
#[derive(Debug)]
pub struct PrivateFile {
    path: std::path::PathBuf,
    _folder: Folder,
}

impl std::ops::Deref for PrivateFile {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

/// A [`PrivateFile`] with `text`, in a new folder in `parent`. It is closed:
/// Windows does not let git open it otherwise.
pub fn file(prefix: &str, parent: &Path, text: &[u8]) -> io::Result<PrivateFile> {
    use std::io::Write as _;
    let folder = folder(prefix, parent)?;
    let path = folder.path().join("text");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(text)?;
    Ok(PrivateFile {
        path,
        _folder: folder,
    })
}

/// A folder that stays when this goes. Until then it is held in its place
/// (Windows), as a [`Folder`] is: closed to others is not enough where they may
/// move it away and put theirs there. It cannot be removed before.
#[derive(Debug)]
pub struct Held {
    open: bool,
    /// (Windows)
    _hold: Option<std::fs::File>,
}

impl Held {
    pub fn new(folder: Folder) -> (std::path::PathBuf, Held) {
        let open = !is_private(&folder);
        #[cfg(windows)]
        let (path, _hold) = folder.keep_held();
        #[cfg(not(windows))]
        let (path, _hold) = (folder.keep(), None);
        (path, Held { open, _hold })
    }

    /// Whether it is not closed to others.
    pub fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub(crate) fn set_open(&mut self, open: bool) {
        self.open = open;
    }
}

/// Whether `folder` really is closed to others.
pub fn is_private(folder: &Folder) -> bool {
    #[cfg(windows)]
    {
        folder.is_private()
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        true
    }
}

/// What to say of a copy that is not ([`is_private`]).
pub fn open_msg() -> &'static str {
    crate::i18n::t(
        "임시 폴더에 권한을 지정할 수 없어, 임시 복사본은 그 폴더의 권한을 따름",
        "Permissions cannot be set in the temp folder: the temp copy follows that folder's",
    )
}

/// `said`, and [`open_msg`] if `open`.
pub fn with_note(said: String, open: bool) -> String {
    if open {
        format!("{said} · {}", open_msg())
    } else {
        said
    }
}

/// Close what an older hdir left in `parent` and did not close: a copy that
/// could not be uploaded, or one of a program that broke down. Nothing is
/// deleted, as it may be all there is of an edit. A link is left alone, and so
/// is what none of `owners` has or what cannot be changed.
#[cfg(windows)]
pub fn close_old(parent: &Path, owners: &[String]) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|n| {
            [COPY, ORIGINAL, WIKI, COMMIT]
                .iter()
                .any(|p| n.starts_with(p))
        });
        if ours && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = crate::platform::close_folder_of(&entry.path(), owners);
        }
    }
}

/// [`close_old`] in `parent`, for the owners of `new`, which was just made
/// there. If `new` could not be closed, or this user would not have got into it
/// any more (a file server that does not know them), nothing is: what is in the
/// older ones would be lost to them.
#[cfg(windows)]
fn close_old_like(new: &Folder, parent: &Path) {
    if is_private(new)
        && let Ok(owners) = crate::platform::own_sids(new.path())
    {
        close_old(parent, &owners);
    }
}

/// [`close_old`] in the temp folder, once; `new` is a folder just made there.
/// It reads the whole temp folder: not for the UI thread.
pub fn close_old_once(new: &Folder) {
    // (tests change nothing in the real one)
    #[cfg(all(windows, not(test)))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| close_old_like(new, &std::env::temp_dir()));
    }
    #[cfg(not(all(windows, not(test))))]
    let _ = new;
}

#[cfg(all(test, windows))]
pub(crate) mod tests;
