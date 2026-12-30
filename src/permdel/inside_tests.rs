//! What happens inside a folder while it is deleted: the count, the cancel
//! and the threads of a network drive.

use super::walk::Watch;
use super::*;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use tempfile::{TempDir, tempdir};

fn target(path: &Path, kind: Kind) -> Target {
    Target {
        path: path.to_path_buf(),
        kind,
        record: record_of(path, &Probe::real()).map_err(|e| Some(e.to_string())),
        listing_stale: false,
    }
}

/// `n` files in `d`.
fn files(d: &Path, n: usize) {
    fs::create_dir_all(d).unwrap();
    for i in 0..n {
        fs::write(d.join(format!("파일 '{i}\".txt").replace('"', "`")), "x").unwrap();
    }
}

fn left(d: &Path) -> usize {
    fs::read_dir(d).unwrap().count()
}

/// Delete with a home elsewhere; `seen` gets every count told.
fn run_counting(
    targets: &[Target],
    cancel: &(dyn Fn() -> bool + Sync),
    progress: &mut dyn FnMut(usize, &Path),
    inside: &mut dyn FnMut(u64),
    after: &mut dyn FnMut(&Path, Ended),
) -> (Report, TempDir) {
    let home = tempdir().unwrap();
    let r = delete_all_held(
        targets,
        Some(home.path()),
        &[],
        &[],
        cancel,
        progress,
        inside,
        after,
        &mut |_| None,
    );
    (r, home)
}

#[test]
fn what_is_gone_inside_a_folder_is_counted() {
    let t = tempdir().unwrap();
    let d = t.path().join("d");
    files(&d, 5);
    files(&d.join("sub dir"), 3);
    let mut seen = Vec::new();
    let (r, _h) = run_counting(
        &[target(&d, Kind::Dir)],
        &|| false,
        &mut |_, _| {},
        &mut |n| seen.push(n),
        &mut |_, _| {},
    );
    assert_eq!(r.deleted, std::slice::from_ref(&d), "{r:?}");
    assert!(!d.exists());
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    // 5 files, the folder in it and its 3 files
    assert_eq!(seen.last(), Some(&9), "{seen:?}");
}

#[test]
fn a_cancel_part_way_leaves_the_rest_and_says_so() {
    let t = tempdir().unwrap();
    let d = t.path().join("d");
    files(&d, 20);
    let other = t.path().join("other");
    fs::write(&other, "x").unwrap();
    let stop = AtomicBool::new(false);
    let mut told = Vec::new();
    let (r, _h) = run_counting(
        &[target(&d, Kind::Dir), target(&other, Kind::File)],
        &|| stop.load(SeqCst),
        &mut |_, _| {},
        &mut |n| {
            if n >= 3 {
                stop.store(true, SeqCst);
            }
        },
        &mut |path, ended| told.push((path.to_path_buf(), ended)),
    );
    // the job window hears of the folder, not of the one never started
    assert_eq!(told, [(d.clone(), Ended::Partly)]);
    assert!(r.cancelled, "{r:?}");
    // the folder stopped part way is left too, with the one not started
    assert_eq!((r.partial, r.untouched), (1, 2), "{r:?}");
    assert!(r.deleted.is_empty());
    // the person's own cancel is no failure
    assert!(r.failed.is_empty(), "{r:?}");
    assert_eq!(left(&d), 17);
    assert!(other.exists());
}

#[test]
fn a_cancel_before_anything_inside_goes_is_not_partly() {
    let t = tempdir().unwrap();
    let d = t.path().join("d");
    files(&d, 3);
    let stop = AtomicBool::new(false);
    let (r, _h) = run_counting(
        &[target(&d, Kind::Dir)],
        &|| stop.load(SeqCst),
        &mut |_, _| stop.store(true, SeqCst),
        &mut |_| {},
        &mut |_, _| {},
    );
    assert!(r.cancelled);
    assert_eq!((r.partial, r.untouched), (0, 1), "{r:?}");
    assert!(r.failed.is_empty());
    assert_eq!(left(&d), 3);
}

fn make_dir_link(l: &Path, to: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, l).unwrap();
    #[cfg(windows)]
    {
        let o = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(l)
            .arg(to)
            .output()
            .expect("cmd.exe runs");
        assert!(o.status.success(), "mklink /J failed: {o:?}");
    }
}

/// As on a network drive, `n` files at a time (Unix always takes one).
fn at_once(watch: &mut Watch<'_>, n: usize) {
    #[cfg(windows)]
    {
        watch.threads = Some(n);
    }
    #[cfg(not(windows))]
    {
        let _ = (watch, n);
    }
}

/// Remove the folder `d` as the worker of a network drive would.
fn remove_with(d: &Path, watch: &mut Watch<'_>) -> Result<(), RemoveAt> {
    let rec = record_of(d, &Probe::real()).unwrap();
    remove_folder_at(&rec.parent, d.file_name().unwrap(), rec.id, watch)
}

#[test]
fn several_at_once_remove_a_whole_tree_and_nothing_a_link_leads_to() {
    let t = tempdir().unwrap();
    let outside = t.path().join("outside");
    files(&outside, 4);
    let d = t.path().join("d");
    files(&d, 100);
    files(&d.join("a b"), 50);
    make_dir_link(&d.join("a b").join("링크"), &outside);
    let mut deep = d.clone();
    for i in 0..60 {
        deep = deep.join(format!("l{i}"));
        files(&deep, 2);
    }
    let mut last = 0;
    let never = || false;
    let mut tick = |n| last = n;
    let mut watch = Watch::new(&never, &mut tick);
    at_once(&mut watch, 8);
    remove_with(&d, &mut watch).unwrap();
    assert!(!d.exists());
    assert_eq!(left(&outside), 4);
    // 100 + (the folder + 50 + the link) + 60 folders of 2 files
    assert_eq!(last, 100 + 52 + 60 * 3);
}

#[test]
fn a_cancel_stops_the_threads_part_way() {
    let t = tempdir().unwrap();
    let d = t.path().join("d");
    // folders: after the one being emptied, no other is entered
    for i in 0..5 {
        files(&d.join(format!("s{i}")), 100);
    }
    let stop = AtomicBool::new(false);
    let cancel = || stop.load(SeqCst);
    let mut tick = |n| {
        if n >= 10 {
            stop.store(true, SeqCst);
        }
    };
    let mut watch = Watch::new(&cancel, &mut tick);
    at_once(&mut watch, 8);
    let r = remove_with(&d, &mut watch);
    assert!(matches!(r, Err(RemoveAt::Cancelled)), "{r:?}");
    let folders = left(&d);
    assert!(folders >= 4, "{folders}");
    let files_left: usize = fs::read_dir(&d)
        .unwrap()
        .map(|e| left(&e.unwrap().path()))
        .sum();
    assert_eq!((folders + files_left) as u64 + watch.count(), 505);
}

#[cfg(unix)]
#[test]
fn a_file_that_became_a_folder_after_the_listing_goes_as_a_folder() {
    let t = tempdir().unwrap();
    let d = t.path().join("d");
    files(&d, 3);
    let x = d.join("x");
    fs::write(&x, "x").unwrap();
    let swap = x.clone();
    by_fd::after_listing(move || {
        if swap.is_file() {
            fs::remove_file(&swap).unwrap();
            files(&swap, 2);
        }
    });
    let mut last = 0;
    let never = || false;
    let mut tick = |n| last = n;
    let mut watch = Watch::new(&never, &mut tick);
    by_fd::take_shortcuts();
    // asked while `d` is still there
    let shortcuts = by_fd::takes_shortcuts(&d);
    let r = remove_with(&d, &mut watch);
    by_fd::after_listing(|| {});
    assert!(r.is_ok(), "{r:?}");
    // every plain file (3, and the 2 in x) went without a look first, where
    // the file system and the user allow it
    if shortcuts {
        assert_eq!(by_fd::take_shortcuts(), 5);
    }
    assert!(!d.exists());
    // 3 files, x and the 2 in it
    assert_eq!(last, 6);
}

#[cfg(windows)]
mod old_disposition {
    //! A file system without POSIX delete (FAT, many servers).
    use super::*;

    #[allow(clippy::permissions_set_readonly_false)]
    fn set_readonly(p: &Path, on: bool) {
        let mut m = fs::metadata(p).unwrap().permissions();
        m.set_readonly(on);
        fs::set_permissions(p, m).unwrap();
    }

    #[test]
    fn read_only_files_and_folders_go_too() {
        for threads in [1, 8] {
            let t = tempdir().unwrap();
            let d = t.path().join("d");
            files(&d, 20);
            files(&d.join("sub"), 2);
            for e in fs::read_dir(&d).unwrap() {
                set_readonly(&e.unwrap().path(), true);
            }
            set_readonly(&d, true);
            let never = || false;
            let mut tick = |_| {};
            let mut watch = Watch::new(&never, &mut tick);
            at_once(&mut watch, threads);
            watch.old_disposition = true;
            remove_with(&d, &mut watch).unwrap();
            assert!(!d.exists(), "{threads}");
        }
    }

    /// A running program can be opened for deletion but not deleted, so the
    /// delete fails after the attribute was cleared, too.
    #[test]
    fn read_only_is_put_back_when_the_delete_fails_anyway() {
        struct Running(std::process::Child);
        impl Drop for Running {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let t = tempdir().unwrap();
        let exe = t.path().join("busy 한글.exe");
        let windows = std::env::var_os("SystemRoot").unwrap();
        fs::copy(Path::new(&windows).join(r"System32\PING.EXE"), &exe).unwrap();
        set_readonly(&exe, true);
        let running = Running(
            std::process::Command::new(&exe)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        win::take_cleared();
        let e = win::delete_path(&exe, true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{e}");
        assert_eq!(win::take_cleared(), 1, "the attribute was cleared");
        assert!(fs::metadata(&exe).unwrap().permissions().readonly());
        drop(running);
        set_readonly(&exe, false);
    }

    /// The attribute belongs to the file, not to the name that goes.
    #[test]
    fn another_name_of_a_deleted_file_stays_read_only() {
        let t = tempdir().unwrap();
        let (inside, outside) = (t.path().join("d"), t.path().join("other name.txt"));
        files(&inside, 0);
        fs::write(&outside, "x").unwrap();
        fs::hard_link(&outside, inside.join("name.txt")).unwrap();
        set_readonly(&outside, true);
        win::take_cleared();
        win::delete_path(&inside.join("name.txt"), true).unwrap();
        assert_eq!(win::take_cleared(), 1, "the attribute was cleared");
        assert!(!inside.join("name.txt").exists());
        let kept = fs::metadata(&outside).unwrap().permissions().readonly();
        set_readonly(&outside, false);
        assert!(kept);
    }

    /// What the handle on a folder tells, there and gone by either way.
    #[test]
    fn the_handle_of_a_folder_tells_that_it_is_gone() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = tempdir().unwrap();
        for old in [false, true] {
            let d = t.path().join(format!("d{old}"));
            fs::create_dir(&d).unwrap();
            let held = fs::OpenOptions::new()
                .access_mode(0x80) // FILE_READ_ATTRIBUTES
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(&d)
                .unwrap();
            assert!(walk::folder_gone(win::state(&held)).is_err(), "{old}");
            fs::rename(&d, t.path().join("moved")).unwrap();
            assert!(
                walk::folder_gone(win::state(&held)).is_err(),
                "{old}: moved"
            );
            win::delete_path(&t.path().join("moved"), old).unwrap();
            let state = win::state(&held);
            println!("old {old}: {state:?}");
            assert!(walk::folder_gone(state).is_ok(), "{old}: gone");
        }
    }

    #[test]
    fn a_folder_that_is_not_the_confirmed_one_stays_as_it_is() {
        let t = tempdir().unwrap();
        let (d, other) = (t.path().join("d"), t.path().join("other"));
        files(&d, 1);
        files(&other, 1);
        let rec = record_of(&other, &Probe::real()).unwrap();
        let never = || false;
        let mut tick = |_| {};
        let mut watch = Watch::new(&never, &mut tick);
        let r = remove_folder_at(&rec.parent, d.file_name().unwrap(), rec.id, &mut watch);
        assert!(matches!(r, Err(RemoveAt::Changed)), "{r:?}");
        assert_eq!((left(&d), left(&other)), (1, 1));
        // a junction in the confirmed item's place
        let j = t.path().join("j");
        make_dir_link(&j, &other);
        let id = file_id(&j, false).unwrap();
        let r = remove_folder_at(&rec.parent, j.file_name().unwrap(), id, &mut watch);
        assert!(matches!(r, Err(RemoveAt::Changed)), "{r:?}");
        assert_eq!(left(&other), 1);
    }
}

#[cfg(windows)]
mod cloud_folders {
    //! A folder with a reparse point that is no link, as OneDrive's are: it
    //! is a folder, and what is in it goes with it.
    use super::*;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;

    /// A tag of nobody's own that a folder with entries may carry, not a
    /// name surrogate.
    const TAG: u32 = 0x1000_0042;

    fn mark(d: &Path) {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;
        const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
        let f = fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(d)
            .unwrap();
        // tag, data length, reserved, a GUID, the data
        let mut buf = Vec::new();
        buf.extend(TAG.to_le_bytes());
        buf.extend(4u16.to_le_bytes());
        buf.extend(0u16.to_le_bytes());
        buf.extend([7u8; 16]);
        buf.extend([1u8; 4]);
        let mut got = 0;
        // SAFETY: a live handle and a buffer of the given length
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr().cast(),
                buf.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        assert!(ok != 0, "{}", io::Error::last_os_error());
        let m = fs::symlink_metadata(d).unwrap();
        assert!(m.file_attributes() & 0x400 != 0);
        assert_eq!(Kind::of_meta(&m), Kind::Dir);
    }

    #[test]
    fn a_cloud_folder_is_deleted_with_what_is_in_it() {
        let t = tempdir().unwrap();
        let d = t.path().join("d");
        files(&d, 3);
        files(&d.join("sub"), 2);
        mark(&d);
        let mut seen = 0;
        let (r, _h) = run_counting(
            &[target(&d, Kind::Dir)],
            &|| false,
            &mut |_, _| {},
            &mut |n| seen = n,
            &mut |_, _| {},
        );
        assert_eq!(r.deleted, std::slice::from_ref(&d), "{r:?}");
        assert!(!d.exists());
        assert_eq!(seen, 6);
    }

    #[test]
    fn a_cloud_folder_inside_is_entered() {
        for threads in [1, 8] {
            let t = tempdir().unwrap();
            let d = t.path().join("d");
            files(&d.join("sub"), 3);
            mark(&d.join("sub"));
            let never = || false;
            let mut tick = |_| {};
            let mut watch = Watch::new(&never, &mut tick);
            at_once(&mut watch, threads);
            remove_with(&d, &mut watch).unwrap();
            assert!(!d.exists(), "{threads}");
        }
    }
}
