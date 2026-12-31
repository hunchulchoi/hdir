//! What the trash and the Downloads folder take on the disk (HDIR-561), for
//! the overview of the system monitor: a walk of this computer's folders that
//! follows no link and stops at a cap, the recycle bins of Windows, and `du`
//! and `find` on a server. All of it blocks: a worker's.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::cloud::Rules;
use crate::i18n::t;
use crate::os_updates::Os;
use crate::packages_run::Runner;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Folder {
    /// `partial`: there is more (a cap, a stop or a folder not read).
    Size {
        bytes: u64,
        count: u64,
        partial: bool,
        /// Folders that are not downloaded were left out.
        away: bool,
    },
    /// There is no such folder.
    Missing,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sizes {
    pub trash: Folder,
    pub downloads: Folder,
}

/// What `count` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    /// The items in the folder itself (what was thrown away).
    Top,
    /// Everything below that is no folder.
    Files,
}

#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub entries: u64,
    pub time: Duration,
}

/// Of one folder.
pub const LIMIT: Limit = Limit {
    entries: 200_000,
    time: Duration::from_secs(5),
};

/// The size on disk of what is below `root`. `root` itself may be a link;
/// none below it is followed, and a folder that is not downloaded is not
/// listed (that would fetch it).
pub fn walk(root: &Path, count: Count, limit: Limit, cancel: &AtomicBool) -> Folder {
    walk_with(root, count, limit, cancel, &Rules::real())
}

/// [`walk`] with the rules given (tests feed their own).
pub fn walk_with(
    root: &Path,
    count: Count,
    limit: Limit,
    cancel: &AtomicBool,
    rules: &Rules,
) -> Folder {
    // (on Windows any look may fetch it, so its path is asked about first)
    if rules.away_by_path(root)
        || std::fs::metadata(root).is_ok_and(|md| rules.not_downloaded(root, &md))
    {
        let why = t(
            "내려받지 않은 폴더라 세지 않음",
            "not downloaded, so not counted",
        );
        return Folder::Unknown(why.into());
    }
    let began = Instant::now();
    let mut away = false;
    let (mut bytes, mut counted, mut seen) = (0u64, 0u64, 0u64);
    let mut partial = false;
    let mut left = VecDeque::from([(root.to_path_buf(), true)]);
    'folders: while let Some((dir, top)) = left.pop_front() {
        if cancel.load(Ordering::SeqCst) {
            partial = true;
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if top && seen == 0 => return root_error(e.kind(), Os::current()),
            Err(_) => {
                partial = true;
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::SeqCst)
                || seen >= limit.entries
                || began.elapsed() >= limit.time
            {
                partial = true;
                break 'folders;
            }
            seen += 1;
            // (the entry's own: a link is not followed)
            let Ok((entry, md)) = entry.and_then(|e| e.metadata().map(|m| (e, m))) else {
                partial = true;
                continue;
            };
            // (a cloud file that is not downloaded takes no room)
            bytes = bytes.saturating_add(if md.is_dir() {
                crate::du::entry_size(&md)
            } else {
                crate::du::file_size(&entry.path(), &md)
            });
            let kept = match count {
                Count::Top => top && entry.file_name() != ".DS_Store",
                Count::Files => !md.is_dir(),
            };
            counted += u64::from(kept);
            if md.is_dir() {
                let path = entry.path();
                if rules.not_downloaded(&path, &md) {
                    (partial, away) = (true, true);
                } else {
                    left.push_back((path, false));
                }
            }
        }
    }
    Folder::Size {
        bytes,
        count: counted,
        partial,
        away,
    }
}

/// Why a folder that was to be walked could not be opened.
pub fn root_error(kind: ErrorKind, os: Os) -> Folder {
    match kind {
        ErrorKind::NotFound => Folder::Missing,
        ErrorKind::PermissionDenied if os == Os::Mac => {
            Folder::Unknown(t("전체 디스크 접근 필요", "needs Full Disk Access").into())
        }
        ErrorKind::PermissionDenied => Folder::Unknown(no_permission().into()),
        kind => Folder::Unknown(kind.to_string()),
    }
}

fn no_permission() -> &'static str {
    t("읽을 권한 없음", "not permitted")
}

/// The trash folders as one: none there is an empty trash.
pub fn combine(list: impl IntoIterator<Item = Folder>) -> Folder {
    let (mut bytes, mut count, mut partial) = (0u64, 0u64, false);
    let mut away = false;
    let mut read = false;
    let mut unread = None;
    for f in list {
        match f {
            Folder::Size {
                bytes: b,
                count: c,
                partial: p,
                away: a,
            } => {
                away |= a;
                read = true;
                bytes = bytes.saturating_add(b);
                count += c;
                partial |= p;
            }
            Folder::Missing => {}
            no @ Folder::Unknown(_) => unread = Some(no),
        }
    }
    match unread {
        Some(no) if !read => no,
        unread => Folder::Size {
            bytes,
            count,
            partial: partial || unread.is_some(),
            away,
        },
    }
}

/// The answer of `SHQueryRecycleBinW`.
pub fn recycle(hr: i32, bytes: i64, items: i64) -> Folder {
    match (hr, u64::try_from(bytes), u64::try_from(items)) {
        (0, Ok(bytes), Ok(count)) => Folder::Size {
            bytes,
            count,
            partial: false,
            away: false,
        },
        _ => Folder::Unknown(format!("0x{hr:08X}")),
    }
}

/// `du` and `find` of the two folders. `find` counts no more than one past
/// the cap; `timeout` (where there is one) ends a run that takes long.
const SERVER_SCRIPT: &str = r#"T=; command -v timeout >/dev/null 2>&1 && T='timeout 20'
one() {
  echo "@@hdir:$1"
  if [ ! -d "$2" ]; then echo missing; return; fi
  if [ ! -r "$2" ] || [ ! -x "$2" ]; then echo denied; return; fi
  $T du -sk "$2/." 2>/dev/null
  echo "du $?"
  # one NUL for each, so that a name with a newline counts once; how find
  # ended goes past the pipe
  exec 3>&1
  if [ "$1" = trash ]; then set -- "$2/." ! -name . -prune; else set -- "$2/." ! -type d; fi
  n=$({ $T find "$@" -print0 2>/dev/null; echo "find $?" >&3; } | LC_ALL=C tr -dc '\000' | head -c 200001 | wc -c)
  echo "count $n"
}
one trash "${XDG_DATA_HOME:-$HOME/.local/share}/Trash/files"
one downloads "$HOME/Downloads"
echo '@@hdir:end'"#;

pub fn server_args() -> Vec<String> {
    crate::packages::words(&["sh", "-c", SERVER_SCRIPT])
}

/// What [`SERVER_SCRIPT`] printed; `None`: it did not run to its end.
pub fn parse_server(out: &str) -> Option<Sizes> {
    let sections = crate::monitor_remote::sections(out);
    sections.get("end")?;
    let folder = |name: &str| -> Option<Folder> {
        let lines = sections.get(name)?;
        let value = |key: &str| -> Option<u64> {
            (lines.iter()).find_map(|l| l.strip_prefix(key)?.trim().parse().ok())
        };
        match lines.first().map(|l| l.trim()) {
            Some("missing") => return Some(Folder::Missing),
            Some("denied") => return Some(Folder::Unknown(no_permission().into())),
            _ => {}
        }
        let status = value("du ")?;
        let kib: Option<u64> = lines
            .iter()
            .find_map(|l| l.split_once('\t')?.0.trim().parse().ok());
        let Some(kib) = kib else {
            return Some(Folder::Unknown(if status == 124 {
                t("너무 오래 걸림", "took too long").into()
            } else {
                crate::tr!("du 실패 ({status})", "du failed ({status})")
            }));
        };
        let (count, found) = (value("count ")?, value("find ")?);
        let whole = status == 0 && found == 0;
        // nothing in it: the folder's own blocks are not something kept there
        let empty = count == 0 && whole;
        Some(Folder::Size {
            bytes: if empty { 0 } else { kib.saturating_mul(1024) },
            count: count.min(LIMIT.entries),
            partial: !whole || count > LIMIT.entries,
            away: false,
        })
    };
    Some(Sizes {
        trash: folder("trash")?,
        downloads: folder("downloads")?,
    })
}

/// The folders of the server `r` reaches.
pub fn check_server(r: &dyn Runner, cancel: &AtomicBool) -> Sizes {
    // (four runs of `timeout 20` at most)
    let out = r.run(&server_args(), Duration::from_secs(100), cancel);
    parse_server(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|| {
        let why = crate::session::first_line(&out.stderr, t("답이 없음", "no answer"));
        let no = Folder::Unknown(crate::compare_view::sanitize(&why));
        Sizes {
            trash: no.clone(),
            downloads: no,
        }
    })
}

/// `downloads` and the trash folders `trash`, walked.
pub fn local_of(downloads: Option<PathBuf>, trash: &[PathBuf], cancel: &AtomicBool) -> Sizes {
    let trash = combine(trash.iter().map(|f| walk(f, Count::Top, LIMIT, cancel)));
    let downloads = downloads.map_or(Folder::Missing, |d| walk(&d, Count::Files, LIMIT, cancel));
    Sizes { trash, downloads }
}

/// Those of this computer.
pub fn check_local(cancel: &AtomicBool) -> Sizes {
    let downloads = crate::cleanup::downloads_dir();
    #[cfg(windows)]
    {
        let (hr, bytes, items) = crate::space::recycle_bin();
        Sizes {
            trash: recycle(hr, bytes, items),
            ..local_of(downloads, &[], cancel)
        }
    }
    #[cfg(target_os = "linux")]
    {
        let folders: Vec<PathBuf> = crate::space::own_trash_folders()
            .iter()
            .map(|f| f.join("files"))
            .collect();
        local_of(downloads, &folders, cancel)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        // macOS: unreadable without Full Disk Access, which `walk` says
        let trash: Vec<PathBuf> = dirs::home_dir()
            .map(|h| h.join(".Trash"))
            .into_iter()
            .collect();
        local_of(downloads, &trash, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicBool;

    const WIDE: Limit = Limit {
        entries: 1000,
        time: Duration::from_secs(60),
    };

    fn size(f: &Folder) -> (u64, u64, bool) {
        match f {
            Folder::Size {
                bytes,
                count,
                partial,
                ..
            } => (*bytes, *count, *partial),
            other => panic!("{other:?}"),
        }
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a b/한글 it's")).unwrap();
        // (Windows takes no `"` in a name)
        let name = if cfg!(windows) {
            "x 'y'.bin"
        } else {
            "x \"y\".bin"
        };
        fs::write(dir.path().join("a b/한글 it's").join(name), [1u8; 9000]).unwrap();
        fs::write(dir.path().join("top.txt"), [1u8; 100]).unwrap();
        dir
    }

    #[test]
    fn a_walk_adds_what_is_below_and_counts_files_or_the_top_items() {
        let dir = tree();
        let not = AtomicBool::new(false);
        let (bytes, count, partial) = size(&walk(dir.path(), Count::Files, WIDE, &not));
        assert!(bytes >= 9100, "{bytes}");
        assert_eq!((count, partial), (2, false));
        assert_eq!(size(&walk(dir.path(), Count::Top, WIDE, &not)).1, 2);
        fs::write(dir.path().join(".DS_Store"), "x").unwrap();
        assert_eq!(size(&walk(dir.path(), Count::Top, WIDE, &not)).1, 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_walk_follows_no_link_below_the_folder_itself() {
        let dir = tree();
        let big = tempfile::tempdir().unwrap();
        fs::write(big.path().join("big"), vec![1u8; 4 << 20]).unwrap();
        std::os::unix::fs::symlink(big.path(), dir.path().join("a b/out")).unwrap();
        let not = AtomicBool::new(false);
        let (bytes, count, _) = size(&walk(dir.path(), Count::Files, WIDE, &not));
        assert!(bytes < 1 << 20, "{bytes}");
        assert_eq!(count, 3, "the link is one entry");
        // the folder itself may be a link (Downloads on another disk)
        let at = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(big.path(), at.path().join("Downloads")).unwrap();
        let (bytes, ..) = size(&walk(
            &at.path().join("Downloads"),
            Count::Files,
            WIDE,
            &not,
        ));
        assert!(bytes >= 4 << 20, "{bytes}");
    }

    #[test]
    fn a_folder_that_is_not_downloaded_is_not_entered_and_the_answer_says_so() {
        use crate::cloud::Marks;
        use std::sync::Arc;
        let dir = tree();
        fs::create_dir_all(dir.path().join("away 폴더/below")).unwrap();
        fs::write(dir.path().join("away 폴더/below/big"), vec![1u8; 4 << 20]).unwrap();
        let rules = Rules::new(
            crate::cloud::here(),
            None,
            Arc::new(|_| Marks::default()),
            Arc::new(|p: &Path, _: &fs::Metadata| p.ends_with("away 폴더")),
        );
        let not = AtomicBool::new(false);
        let got = walk_with(dir.path(), Count::Files, WIDE, &not, &rules);
        let Folder::Size {
            bytes,
            count,
            partial,
            away,
        } = got
        else {
            panic!("{got:?}")
        };
        assert!(bytes < 1 << 20, "{bytes}");
        assert_eq!((count, partial, away), (2, true, true));
        // the folder asked for itself is not listed either
        let root = dir.path().join("away 폴더");
        let got = walk_with(&root, Count::Files, WIDE, &not, &rules);
        assert!(matches!(got, Folder::Unknown(_)), "{got:?}");
    }

    /// A junction is somewhere else: its target is not counted.
    #[cfg(windows)]
    #[test]
    fn a_junction_inside_the_folder_is_not_followed() {
        let dir = tree();
        let big = tempfile::tempdir().unwrap();
        fs::write(big.path().join("big"), vec![1u8; 4 << 20]).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.path().join("out"))
            .arg(big.path())
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink: {made:?}");
        let not = AtomicBool::new(false);
        let (bytes, count, _) = size(&walk(dir.path(), Count::Files, WIDE, &not));
        assert!(bytes < 1 << 20, "{bytes}");
        assert_eq!(count, 3, "the junction is one entry");
    }

    #[test]
    fn the_cap_makes_a_partial_answer_and_cancel_stops() {
        let dir = tree();
        let not = AtomicBool::new(false);
        let few = Limit { entries: 1, ..WIDE };
        assert!(size(&walk(dir.path(), Count::Files, few, &not)).2);
        let no_time = Limit {
            time: Duration::ZERO,
            ..WIDE
        };
        assert!(size(&walk(dir.path(), Count::Files, no_time, &not)).2);
        let stop = AtomicBool::new(true);
        let cut = walk(dir.path(), Count::Files, WIDE, &stop);
        assert_eq!(size(&cut), (0, 0, true));
    }

    #[test]
    fn a_missing_folder_or_a_refused_one_is_not_zero() {
        let dir = tempfile::tempdir().unwrap();
        let not = AtomicBool::new(false);
        let gone = walk(&dir.path().join("no"), Count::Files, WIDE, &not);
        assert_eq!(gone, Folder::Missing);
        let mac = root_error(std::io::ErrorKind::PermissionDenied, Os::Mac);
        assert!(
            matches!(&mac, Folder::Unknown(w) if w.contains("전체 디스크") || w.contains("Full Disk")),
            "{mac:?}"
        );
        let linux = root_error(std::io::ErrorKind::PermissionDenied, Os::Linux);
        assert!(
            matches!(&linux, Folder::Unknown(w) if !w.contains("Full Disk") && !w.contains("전체 디스크")),
            "{linux:?}"
        );
    }

    #[test]
    fn several_trash_folders_add_up() {
        let s = |bytes, count, partial| Folder::Size {
            bytes,
            count,
            partial,
            away: false,
        };
        assert_eq!(
            combine([s(1, 2, false), Folder::Missing, s(3, 4, true)]),
            s(4, 6, true)
        );
        assert_eq!(combine([]), s(0, 0, false));
        assert_eq!(combine([Folder::Missing]), s(0, 0, false));
        let no = Folder::Unknown("x".into());
        assert_eq!(combine([no.clone()]), no);
        assert_eq!(combine([s(1, 1, false), no]), s(1, 1, true));
    }

    #[test]
    fn the_recycle_bin_s_answer() {
        let want = Folder::Size {
            bytes: 1234,
            count: 5,
            partial: false,
            away: false,
        };
        assert_eq!(recycle(0, 1234, 5), want);
        let failed = recycle(0x8000_4005_u32 as i32, 0, 0);
        assert!(
            matches!(&failed, Folder::Unknown(w) if w.contains("80004005")),
            "{failed:?}"
        );
    }

    #[test]
    fn a_server_s_du_and_find_are_read() {
        let out = "@@hdir:trash\n1024\t/home/u/.local/share/Trash/files/.\ndu 0\nfind 0\ncount 3\n\
@@hdir:downloads\nmissing\n@@hdir:end\n";
        let got = parse_server(out).unwrap();
        let trash = Folder::Size {
            bytes: 1024 * 1024,
            count: 3,
            partial: false,
            away: false,
        };
        assert_eq!(got.trash, trash);
        assert_eq!(got.downloads, Folder::Missing);
        let out = "@@hdir:trash\ndenied\n@@hdir:downloads\n8\t/h/Downloads/.\ndu 1\nfind 0\ncount 200001\n@@hdir:end\n";
        let got = parse_server(out).unwrap();
        assert!(matches!(got.trash, Folder::Unknown(_)), "{got:?}");
        assert_eq!(size(&got.downloads), (8192, 200_000, true));
        let out = "@@hdir:trash\ndu 124\nfind 0\ncount 0\n@@hdir:downloads\nmissing\n@@hdir:end\n";
        assert!(matches!(
            parse_server(out).unwrap().trash,
            Folder::Unknown(_)
        ));
        // an empty folder's own blocks are not something in the trash
        let out = "@@hdir:trash\n4\t/h/files/.\ndu 0\nfind 0\ncount 0\n@@hdir:downloads\nmissing\n@@hdir:end\n";
        assert_eq!(size(&parse_server(out).unwrap().trash), (0, 0, false));
        // `find` that was stopped says nothing about an empty folder
        let out = "@@hdir:trash\n4\t/h/files/.\ndu 0\nfind 124\ncount 0\n@@hdir:downloads\nmissing\n@@hdir:end\n";
        assert_eq!(size(&parse_server(out).unwrap().trash), (4096, 0, true));
        // cut short
        assert!(parse_server("@@hdir:trash\nmissing\n").is_none());
    }

    #[test]
    fn the_count_is_of_bytes_whatever_a_name_holds() {
        // (BSD `tr` gives up on a name that is no UTF-8)
        assert!(SERVER_SCRIPT.contains("| LC_ALL=C tr -dc"));
    }

    #[cfg(unix)]
    #[test]
    fn the_server_script_counts_a_home_with_awkward_names() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("집 it's \"a\"");
        let down = home.join("Downloads/sub folder");
        fs::create_dir_all(&down).unwrap();
        fs::write(down.join("한 글.txt"), [1u8; 5000]).unwrap();
        fs::write(home.join("Downloads/b"), "b").unwrap();
        fs::write(home.join("Downloads/two\nlines"), "c").unwrap();
        let argv = server_args();
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env("HOME", &home)
            .env_remove("XDG_DATA_HOME")
            .output()
            .unwrap();
        let got = parse_server(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(got.trash, Folder::Missing);
        let (bytes, count, partial) = size(&got.downloads);
        assert!(bytes >= 5000, "{bytes}");
        assert_eq!((count, partial), (3, false), "a name with a newline is one");
    }

    #[test]
    fn this_computer_s_folders_are_walked_from_what_is_given() {
        let dir = tree();
        let not = AtomicBool::new(false);
        let got = local_of(Some(dir.path().into()), &[dir.path().join("none")], &not);
        assert_eq!(size(&got.downloads).1, 2);
        assert_eq!(size(&got.trash), (0, 0, false));
        let got = local_of(None, &[dir.path().into()], &not);
        assert_eq!(got.downloads, Folder::Missing);
        assert_eq!(size(&got.trash).1, 2);
    }
}
