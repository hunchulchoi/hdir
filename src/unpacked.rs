//! The new versions this program has unpacked and checked itself (HDIR-506):
//! a file in the cache folder keeps where they are and what their programs
//! were like. It tells a folder that was changed or replaced by mistake; it is
//! no guard against someone who can write that file.

use crate::update::{Version, write_line};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The programs in such a folder, in the order of [`Unpacked::programs`].
pub const PROGRAMS: [&str; 2] = ["hdir.exe", "hdir-gui.exe"];
/// The sha256 of each of them.
pub type Sums = [String; 2];

/// A longer file is not ours.
const MAX_BYTES: u64 = 64 * 1024;
/// So many versions are kept.
const MAX_KEPT: usize = 8;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    unpacked: Vec<Unpacked>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unpacked {
    version: String,
    folder: PathBuf,
    programs: [Program; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Program {
    #[serde(flatten)]
    stamp: Stamp,
    sha256: String,
}

/// What a look at a file tells without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    /// Nanoseconds since 1970.
    modified: u64,
}

impl Stamp {
    /// `None` for anything but a plain file.
    fn of(path: &Path) -> Option<Stamp> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        meta.is_file().then_some(Stamp {
            size: meta.len(),
            modified: u64::try_from(modified.as_nanos()).ok()?,
        })
    }
}

impl Unpacked {
    fn version(&self) -> Option<Version> {
        Version::parse(&self.version)
    }
}

/// A sha256 as this module and the releases write it.
pub fn read_sum(word: &str) -> Option<String> {
    (word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| word.to_ascii_lowercase())
}

/// The kept ones, the newest first. A damaged file is as none.
fn read(record: &Path) -> Vec<Unpacked> {
    let mut text = String::new();
    let read =
        std::fs::File::open(record).and_then(|f| f.take(MAX_BYTES + 1).read_to_string(&mut text));
    if read.is_err() || text.len() as u64 > MAX_BYTES {
        return Vec::new();
    }
    let mut all = toml::from_str::<Record>(&text).unwrap_or_default().unpacked;
    all.retain(|u| {
        let sums = u.programs.iter().all(|p| read_sum(&p.sha256).is_some());
        u.version().is_some() && u.folder.is_absolute() && sums
    });
    all.sort_by_key(|u| std::cmp::Reverse(u.version()));
    all
}

/// Keep that `folder` has the programs of `version` with these `sums`.
pub fn keep(record: &Path, version: Version, folder: &Path, sums: &Sums) -> std::io::Result<()> {
    let program = |i: usize| {
        let path = folder.join(PROGRAMS[i]);
        let stamp = Stamp::of(&path).ok_or(std::io::ErrorKind::NotFound)?;
        std::io::Result::Ok(Program {
            stamp,
            sha256: sums[i].clone(),
        })
    };
    let new = Unpacked {
        version: version.to_string(),
        folder: folder.to_path_buf(),
        programs: [program(0)?, program(1)?],
    };
    let mut unpacked = read(record);
    // (one that was deleted is not looked for for ever)
    unpacked.retain(|u| u.version != new.version && u.folder.is_dir());
    unpacked.push(new);
    unpacked.sort_by_key(|u| std::cmp::Reverse(u.version()));
    unpacked.truncate(MAX_KEPT);
    write(record, unpacked)
}

fn write(record: &Path, unpacked: Vec<Unpacked>) -> std::io::Result<()> {
    let text = toml::to_string(&Record { unpacked }).map_err(std::io::Error::other)?;
    write_line(record, text.trim_end())
}

/// The sums kept for `version` in `folder`.
pub fn sums(record: &Path, version: Version, folder: &Path) -> Option<Sums> {
    let mut all = read(record).into_iter();
    let kept = all.find(|u| u.version() == Some(version) && u.folder == folder)?;
    Some(kept.programs.map(|p| p.sha256.to_ascii_lowercase()))
}

/// The program number `which` of the newest kept version above `current` that
/// is there as it was. `hash` reads a whole file: it is asked only when the
/// time of the file is another one, and the answer is kept.
pub fn newest(
    record: &Path,
    current: Version,
    which: usize,
    hash: &dyn Fn(&Path) -> Option<String>,
) -> Option<PathBuf> {
    let (found, path, now) = read(record).into_iter().find_map(|u| {
        u.version().filter(|v| *v > current)?;
        let folder = std::fs::symlink_metadata(&u.folder).ok()?;
        let path = u.folder.join(PROGRAMS[which]);
        let (now, kept) = (Stamp::of(&path)?, &u.programs[which]);
        if !folder.is_dir() || now.size != kept.stamp.size {
            return None;
        }
        if now != kept.stamp {
            let sum = hash(&path)?;
            if !sum.eq_ignore_ascii_case(&kept.sha256) {
                return None;
            }
        }
        Some((u, path, now))
    })?;
    if found.programs[which].stamp != now {
        // (read again: another hdir may have added one meanwhile)
        let mut all = read(record);
        if let Some(same) = all.iter_mut().find(|u| **u == found) {
            // of this program alone: nobody has looked at the other
            same.programs[which].stamp = now;
            let _ = write(record, all);
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, SystemTime};

    struct T {
        dir: tempfile::TempDir,
        hashed: Cell<usize>,
    }

    fn sum(c: char) -> String {
        c.to_string().repeat(64)
    }

    impl T {
        fn new() -> T {
            T {
                dir: tempfile::tempdir().unwrap(),
                hashed: Cell::new(0),
            }
        }
        fn record(&self) -> PathBuf {
            self.dir.path().join("캐시").join("update-programs")
        }
        fn folder(&self, version: Version) -> PathBuf {
            self.dir.path().join(format!("받은 it's {version}"))
        }
        fn unpack(&self, version: Version) {
            let folder = self.folder(version);
            std::fs::create_dir(&folder).unwrap();
            for name in PROGRAMS {
                std::fs::write(folder.join(name), "MZ program").unwrap();
            }
            keep(&self.record(), version, &folder, &[sum('a'), sum('b')]).unwrap();
        }
        fn newest(&self, current: Version, which: usize) -> Option<PathBuf> {
            newest(&self.record(), current, which, &|_| {
                self.hashed.set(self.hashed.get() + 1);
                Some(sum(if which == 0 { 'A' } else { 'B' }))
            })
        }
    }

    const OLD: Version = Version(0, 1, 9);
    const MID: Version = Version(0, 1, 10);
    const NEW: Version = Version(0, 2, 0);

    #[test]
    fn the_highest_version_above_this_one_is_taken() {
        let t = T::new();
        assert_eq!(t.newest(OLD, 0), None);
        t.unpack(NEW);
        t.unpack(MID);
        for (which, name) in PROGRAMS.iter().enumerate() {
            assert_eq!(t.newest(OLD, which), Some(t.folder(NEW).join(name)));
        }
        assert_eq!(t.newest(NEW, 0), None, "not itself");
        // deleting the folder brings back the one before
        std::fs::remove_dir_all(t.folder(NEW)).unwrap();
        assert_eq!(t.newest(OLD, 0), Some(t.folder(MID).join("hdir.exe")));
        assert_eq!(t.newest(MID, 0), None);
        assert_eq!(t.hashed.get(), 0, "nothing was read");
    }

    #[test]
    fn a_program_that_was_changed_is_not_taken() {
        let t = T::new();
        t.unpack(NEW);
        let exe = t.folder(NEW).join("hdir.exe");
        std::fs::write(&exe, "MZ another program").unwrap();
        assert_eq!((t.newest(OLD, 0), t.hashed.get()), (None, 0));
        assert!(t.newest(OLD, 1).is_some());
        // of the same size
        std::fs::write(&exe, "MZ pr0gram").unwrap();
        let file = std::fs::File::options().write(true).open(&exe).unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        file.set_modified(later).unwrap();
        let other = newest(&t.record(), OLD, 0, &|_| Some(sum('c')));
        assert_eq!(other, None);
        assert_eq!(newest(&t.record(), OLD, 0, &|_| None), None);
        // no program at all
        std::fs::remove_file(&exe).unwrap();
        std::fs::create_dir(&exe).unwrap();
        assert_eq!(t.newest(OLD, 0), None);
    }

    #[test]
    fn another_time_costs_one_reading() {
        let t = T::new();
        t.unpack(NEW);
        let exe = t.folder(NEW).join("hdir.exe");
        let file = std::fs::File::options().write(true).open(&exe).unwrap();
        let later = SystemTime::now() + Duration::from_secs(60);
        file.set_modified(later).unwrap();
        for _ in 0..3 {
            assert_eq!(t.newest(OLD, 0), Some(exe.clone()));
        }
        assert_eq!(t.hashed.get(), 1);
        assert!(sums(&t.record(), NEW, &t.folder(NEW)).is_some());
        // one that another hdir adds while this one reads stays
        let file = std::fs::File::options().write(true).open(&exe).unwrap();
        let later = SystemTime::now() + Duration::from_secs(90);
        file.set_modified(later).unwrap();
        let got = newest(&t.record(), OLD, 0, &|_| {
            t.unpack(MID);
            Some(sum('a'))
        });
        assert_eq!(got, Some(exe.clone()));
        assert!(sums(&t.record(), MID, &t.folder(MID)).is_some());
        std::fs::remove_dir_all(t.folder(MID)).unwrap();
        // it says nothing about the other program, changed too
        let gui = t.folder(NEW).join("hdir-gui.exe");
        let touch = |path: &Path, secs| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            let later = SystemTime::now() + Duration::from_secs(secs);
            file.set_modified(later).unwrap();
        };
        std::fs::write(&gui, "MZ pr0gram").unwrap();
        touch(&gui, 120);
        touch(&exe, 180);
        assert_eq!(t.newest(OLD, 0), Some(exe));
        assert_eq!(newest(&t.record(), OLD, 1, &|_| Some(sum('c'))), None);
    }

    #[test]
    fn a_damaged_or_foreign_file_is_as_none() {
        let t = T::new();
        t.unpack(NEW);
        let good = std::fs::read_to_string(t.record()).unwrap();
        assert!(t.newest(OLD, 0).is_some(), "{good}");
        for bad in [
            String::new(),
            good[..good.len() - 3].to_string(),
            good.replace("0.2.0", "v0.2.0"),
            good.replace(&sum('a'), "a"),
            format!("{good}\n#{}", "x".repeat(MAX_BYTES as usize)),
            "unpacked = 3".into(),
        ] {
            std::fs::write(t.record(), &bad).unwrap();
            assert_eq!(t.newest(OLD, 0), None, "{bad:.200}");
        }
        // a folder that is not named whole would be one of the panel
        let relative = Record {
            unpacked: vec![Unpacked {
                folder: "here".into(),
                ..toml::from_str::<Record>(&good).unwrap().unpacked.remove(0)
            }],
        };
        std::fs::write(t.record(), toml::to_string(&relative).unwrap()).unwrap();
        assert_eq!(t.newest(OLD, 0), None);
    }

    #[test]
    fn only_so_many_are_kept() {
        let t = T::new();
        for i in 0..12 {
            t.unpack(Version(1, 0, i));
        }
        let kept: Vec<_> = read(&t.record())
            .iter()
            .filter_map(Unpacked::version)
            .collect();
        assert_eq!((kept.len(), kept[0]), (MAX_KEPT, Version(1, 0, 11)));
    }
}
