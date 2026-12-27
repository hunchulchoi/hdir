//! Async `.env` file discovery, reading, and conflict-checked atomic saving.
//!
//! Uses [`crate::config::real_config_path`] (follows symlinks to edit the
//! target in place) and [`crate::config::write_atomic_bytes_with`] (preserves
//! existing file permissions such as `0640`, and keeps `0600` only for newly
//! created secret `.env` files).

use std::path::{Path, PathBuf};

use crate::env_guard::{is_env_filename, is_secret_env_name, is_secret_env_path};

/// 128-bit digest + byte length used to detect external changes on disk
/// without retaining secret bytes in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentHash {
    h1: u64,
    h2: u64,
    len: usize,
}

impl ContentHash {
    pub fn of(bytes: &[u8]) -> Self {
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
        for &b in bytes {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x0100_0000_01b3);
            h2 = h2
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(u64::from(b) ^ 0xa5);
        }
        Self {
            h1,
            h2,
            len: bytes.len(),
        }
    }
}

/// One `.env*` / `*.env` file discovered in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_secret: bool,
}

/// Loaded content and conflict-detection metadata for one `.env` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvSnapshot {
    pub path: PathBuf,
    pub name: String,
    pub is_secret: bool,
    pub exists: bool,
    pub text: String,
    pub base_hash: Option<ContentHash>,
}

/// Outcome of an atomic `.env` write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub hash: ContentHash,
    /// True when the write created a file that did not exist before.
    pub created: bool,
}

/// Why a write failed (never includes secret values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The file changed on disk since it was loaded.
    ChangedOnDisk,
    /// IO or permission failure.
    Io(String),
}

impl WriteError {
    pub fn message(&self) -> String {
        match self {
            WriteError::ChangedOnDisk => crate::i18n::t(
                "외부에서 파일이 바뀜 (r로 다시 읽은 뒤 수정하세요)",
                "File changed on disk (press r to reload first)",
            )
            .to_string(),
            WriteError::Io(e) => e.clone(),
        }
    }
}

/// Ordering for `.env*` tabs: `.env` first, then other secret `.env` files
/// alphabetically, then template files (`.env.example`, etc.) alphabetically.
pub fn sort_env_entries(entries: &mut [EnvFileEntry]) {
    entries.sort_by(|a, b| {
        let rank = |e: &EnvFileEntry| -> u8 {
            if e.name.eq_ignore_ascii_case(".env") {
                0
            } else if e.is_secret {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Injectable backend for `.env` discovery, reads, and writes (mocked in tests).
pub trait EnvRunner: Send + Sync {
    fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String>;
    fn read(&self, path: &Path) -> Result<EnvSnapshot, String>;
    fn write(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
    ) -> Result<Written, WriteError>;
}

/// Real local filesystem runner.
pub struct LocalEnvRunner;

impl EnvRunner for LocalEnvRunner {
    fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String> {
        let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_env_filename(&name) {
                continue;
            }
            let path = entry.path();
            // Follow symlinks to skip directories named `.env`
            if std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                out.push(EnvFileEntry {
                    is_secret: is_secret_env_name(&name),
                    name,
                    path,
                });
            }
        }
        sort_env_entries(&mut out);
        Ok(out)
    }

    fn read(&self, path: &Path) -> Result<EnvSnapshot, String> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".env".into());
        let is_secret = is_secret_env_name(&name);
        match std::fs::read(path) {
            Ok(bytes) => {
                let hash = ContentHash::of(&bytes);
                let text = String::from_utf8(bytes).map_err(|_| {
                    crate::i18n::t("UTF-8 텍스트 파일이 아님", "File is not valid UTF-8")
                        .to_string()
                })?;
                Ok(EnvSnapshot {
                    path: path.to_path_buf(),
                    name,
                    is_secret,
                    exists: true,
                    text,
                    base_hash: Some(hash),
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(EnvSnapshot {
                path: path.to_path_buf(),
                name,
                is_secret,
                exists: false,
                text: String::new(),
                base_hash: None,
            }),
            Err(e) => Err(e.to_string()),
        }
    }

    fn write(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
    ) -> Result<Written, WriteError> {
        let real = crate::config::real_config_path(path).map_err(WriteError::Io)?;
        let current = match std::fs::read(&real) {
            Ok(cur) => Some(ContentHash::of(&cur)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(WriteError::Io(e.to_string())),
        };
        if current != expected {
            return Err(WriteError::ChangedOnDisk);
        }
        let private_if_new = is_secret_env_path(path) || is_secret_env_path(&real);
        crate::config::write_atomic_bytes_with(&real, bytes, private_if_new)
            .map_err(WriteError::Io)?;
        Ok(Written {
            hash: ContentHash::of(bytes),
            created: current.is_none(),
        })
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct Fake {
        files: Mutex<HashMap<PathBuf, Vec<u8>>>,
        pub write_error: Mutex<Option<WriteError>>,
    }

    impl Fake {
        pub fn with(dir: &Path, pairs: &[(&str, &str)]) -> Arc<Self> {
            let mut map = HashMap::new();
            for &(name, text) in pairs {
                map.insert(dir.join(name), text.as_bytes().to_vec());
            }
            Arc::new(Self {
                files: Mutex::new(map),
                write_error: Mutex::new(None),
            })
        }

        pub fn text(&self, path: &Path) -> Option<String> {
            self.files
                .lock()
                .unwrap()
                .get(path)
                .map(|b| String::from_utf8_lossy(b).into_owned())
        }
    }

    impl EnvRunner for Fake {
        fn discover(&self, dir: &Path) -> Result<Vec<EnvFileEntry>, String> {
            let files = self.files.lock().unwrap();
            let mut out: Vec<EnvFileEntry> = files
                .keys()
                .filter(|p| p.parent() == Some(dir))
                .filter_map(|p| {
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    is_env_filename(&name).then(|| EnvFileEntry {
                        is_secret: is_secret_env_name(&name),
                        name,
                        path: p.clone(),
                    })
                })
                .collect();
            sort_env_entries(&mut out);
            Ok(out)
        }

        fn read(&self, path: &Path) -> Result<EnvSnapshot, String> {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".env".into());
            let is_secret = is_secret_env_name(&name);
            let files = self.files.lock().unwrap();
            match files.get(path) {
                Some(bytes) => Ok(EnvSnapshot {
                    path: path.to_path_buf(),
                    name,
                    is_secret,
                    exists: true,
                    text: String::from_utf8_lossy(bytes).into_owned(),
                    base_hash: Some(ContentHash::of(bytes)),
                }),
                None => Ok(EnvSnapshot {
                    path: path.to_path_buf(),
                    name,
                    is_secret,
                    exists: false,
                    text: String::new(),
                    base_hash: None,
                }),
            }
        }

        fn write(
            &self,
            path: &Path,
            expected: Option<ContentHash>,
            bytes: &[u8],
        ) -> Result<Written, WriteError> {
            if let Some(err) = self.write_error.lock().unwrap().clone() {
                return Err(err);
            }
            let mut files = self.files.lock().unwrap();
            let current = files.get(path).map(|b| ContentHash::of(b));
            if current != expected {
                return Err(WriteError::ChangedOnDisk);
            }
            files.insert(path.to_path_buf(), bytes.to_vec());
            Ok(Written {
                hash: ContentHash::of(bytes),
                created: current.is_none(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn discovers_and_sorts_env_files_skipping_dirs_and_non_env() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".env.example"), "A=\n").unwrap();
        fs::write(t.path().join(".env.local"), "A=1\n").unwrap();
        fs::write(t.path().join(".env"), "A=0\n").unwrap();
        fs::write(t.path().join("prod.env"), "A=2\n").unwrap();
        fs::write(t.path().join("README.md"), "hi\n").unwrap();
        fs::create_dir(t.path().join(".env.dir")).unwrap();

        let list = LocalEnvRunner.discover(t.path()).unwrap();
        let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [".env", ".env.local", "prod.env", ".env.example"]);
        assert!(list[0].is_secret && list[1].is_secret && list[2].is_secret);
        assert!(!list[3].is_secret);
    }

    #[test]
    fn write_detects_external_change_and_rejects_overwrite() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(".env");
        fs::write(&p, "A=1\n").unwrap();
        let snap = LocalEnvRunner.read(&p).unwrap();

        // External edit happens before our save
        fs::write(&p, "A=external\n").unwrap();
        let err = LocalEnvRunner
            .write(&p, snap.base_hash, b"A=ours\n")
            .unwrap_err();
        assert_eq!(err, WriteError::ChangedOnDisk);
        assert_eq!(fs::read_to_string(&p).unwrap(), "A=external\n");
    }

    #[cfg(unix)]
    #[test]
    fn existing_file_keeps_0640_permissions_and_new_secret_env_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();

        // Existing 0640 file must keep 0640 (e.g. group-readable service .env)
        let existing = t.path().join(".env");
        fs::write(&existing, "A=1\n").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o640)).unwrap();
        let snap = LocalEnvRunner.read(&existing).unwrap();
        LocalEnvRunner
            .write(&existing, snap.base_hash, b"A=2\n")
            .unwrap();
        let mode = fs::metadata(&existing).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "existing permissions must be preserved");

        // Brand-new secret .env is created 0600
        let created = t.path().join(".env.local");
        let snap_new = LocalEnvRunner.read(&created).unwrap();
        assert!(!snap_new.exists && snap_new.base_hash.is_none());
        LocalEnvRunner
            .write(&created, None, b"SECRET=val\n")
            .unwrap();
        let mode = fs::metadata(&created).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "newly created secret .env must be 0600");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_env_edits_target_in_place_and_keeps_symlink() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("real.env");
        let link = t.path().join(".env");
        fs::write(&target, "A=1\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let snap = LocalEnvRunner.read(&link).unwrap();
        LocalEnvRunner
            .write(&link, snap.base_hash, b"A=2\n")
            .unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "A=2\n");
    }
}
