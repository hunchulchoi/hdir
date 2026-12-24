//! The real Recycle Bin on Windows: delete, find, restore, delete again,
//! purge. It touches the user's Recycle Bin (only the one uniquely named
//! file it made), so it is ignored by default; run on the Windows gate with
//! `cargo test --test windows_trash -- --ignored`.
#![cfg(windows)]

use hdir::trash::{TrashEntry, system_store};

#[test]
#[ignore = "uses the real Recycle Bin"]
fn delete_list_restore_and_purge_one_file() {
    let t = tempfile::tempdir().unwrap();
    let ours = Purge("one");
    let file = t.path().join(ours.name("한글 x.txt"));
    std::fs::write(&file, "hello").unwrap();
    let store = system_store();
    assert!(store.supports_view());
    // by the full original path: never an older run's leftover
    let find = || {
        store
            .list()
            .unwrap()
            .into_iter()
            .find(|e| e.original_path().as_deref() == Some(file.as_path()))
    };
    let r = store.delete(std::slice::from_ref(&file));
    assert!(r[0].1.is_ok(), "{r:?}");
    assert!(!file.exists());
    let entry = find().expect("listed in the Recycle Bin");
    assert_eq!(entry.original_path().as_deref(), Some(file.as_path()));
    let res = store.restore(std::slice::from_ref(&entry));
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "hello",
        "back in place"
    );
    assert!(find().is_none());
    // and away for good
    store.delete(std::slice::from_ref(&file));
    let entry = find().expect("listed again");
    store.purge(std::slice::from_ref(&entry)).unwrap();
    assert!(find().is_none() && !file.exists());
}

/// Purges what the test put in the Recycle Bin, also when it fails.
struct Purge(&'static str);

impl Purge {
    fn name(&self, n: &str) -> String {
        format!("hdir-it-{}-{}-{n}", std::process::id(), self.0)
    }
    fn items(&self) -> Vec<TrashEntry> {
        let all = system_store().list().unwrap_or_default();
        let ours = |e: &TrashEntry| e.name().starts_with(&self.name(""));
        all.into_iter().filter(ours).collect()
    }
}

impl Drop for Purge {
    fn drop(&mut self) {
        let left = self.items();
        if !left.is_empty() {
            let _ = system_store().purge(&left);
        }
    }
}

/// What the list says of an item comes from the item itself: no entries of a
/// folder are counted, and a .zip (a folder to the Shell) is a file.
#[test]
#[ignore = "uses the real Recycle Bin"]
fn folders_and_archives_are_told_apart() {
    let t = tempfile::tempdir().unwrap();
    let ours = Purge("kind");
    let (dir, zip) = (
        t.path().join(ours.name("폴더")),
        t.path().join(ours.name("a.zip")),
    );
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("in"), "x").unwrap();
    // an empty archive
    let mut empty = b"PK\x05\x06".to_vec();
    empty.resize(22, 0);
    std::fs::write(&zip, &empty).unwrap();
    for r in system_store().delete(&[dir.clone(), zip.clone()]) {
        assert!(r.1.is_ok(), "{r:?}");
    }
    let items = ours.items();
    let of = |p: &std::path::Path| {
        items
            .iter()
            .find(|e| e.original_path().as_deref() == Some(p))
            .map(|e| (e.is_dir, e.size))
    };
    assert_eq!(of(&dir), Some((true, None)));
    assert_eq!(of(&zip), Some((false, Some(22))));
}

/// Each kind is seen in the bin after the delete: none is called lost. A
/// long path, a junction and a file that is read only are among them.
#[test]
#[ignore = "uses the real Recycle Bin"]
fn every_kind_is_seen_in_the_bin() {
    let t = tempfile::tempdir().unwrap();
    let ours = Purge("kinds");
    let at = |n: &str| t.path().join(ours.name(n));
    let (file, fixed, dir, link) = (at("a"), at("ro"), at("dir"), at("jj"));
    std::fs::write(&file, "x").unwrap();
    std::fs::write(&fixed, "x").unwrap();
    let mut only = fixed.metadata().unwrap().permissions();
    only.set_readonly(true);
    std::fs::set_permissions(&fixed, only).unwrap();
    std::fs::create_dir_all(dir.join("deep")).unwrap();
    std::fs::write(dir.join("deep/x"), "x").unwrap();
    std::fs::write(dir.join("y"), "x").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &dir])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    // (the link first: it leads to the folder)
    let all = [link, file, fixed, dir];
    let went = hdir::trash::delete_tracked(&*system_store(), &all);
    assert!(went.results.iter().all(|r| r.1.is_ok()), "{went:?}");
    assert_eq!((went.undo.len(), went.lost), (all.len(), 0));
    assert!(all.iter().all(|p| p.symlink_metadata().is_err()));
}

#[test]
#[ignore = "uses the real Recycle Bin"]
fn a_junction_goes_and_what_it_leads_to_stays() {
    let t = tempfile::tempdir().unwrap();
    let ours = Purge("junction");
    let (dir, link) = (t.path().join("target"), t.path().join(ours.name("jj")));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("x"), "mine").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &dir])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let went = hdir::trash::delete_tracked(&*system_store(), std::slice::from_ref(&link));
    assert!(went.results[0].1.is_ok(), "{went:?}");
    assert_eq!((went.undo.len(), went.lost), (1, 0));
    assert!(link.symlink_metadata().is_err());
    assert_eq!(std::fs::read_to_string(dir.join("x")).unwrap(), "mine");
    // (and still when the bin lets go of the link)
    drop(ours);
    assert_eq!(std::fs::read_to_string(dir.join("x")).unwrap(), "mine");
}

/// The file is sparse: it takes no room. It is refused before the Shell gets
/// it, so nothing is deleted, and nothing in the bin has to make room.
#[test]
#[ignore = "uses the real Recycle Bin"]
fn what_is_larger_than_the_bin_stays() {
    let t = tempfile::tempdir().unwrap();
    let ours = Purge("large");
    let file = t.path().join(ours.name("a"));
    let limit = hdir::recycle::limit(&file.canonicalize().unwrap_or(file.clone()))
        .expect("a bin was used on this disk before");
    std::fs::write(&file, "").unwrap();
    let made = std::process::Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let open = std::fs::File::options().write(true).open(&file).unwrap();
    open.set_len(limit).unwrap();
    drop(open);
    let went = hdir::trash::delete_tracked(&*system_store(), std::slice::from_ref(&file));
    assert!(went.results[0].1.is_err(), "{went:?}");
    assert_eq!(file.metadata().unwrap().len(), limit);
    assert!(ours.items().is_empty());
}

/// The Shell hides the extension of shortcuts; they come back with it, and
/// not over another of that name.
#[test]
#[ignore = "uses the real Recycle Bin"]
fn a_shortcut_is_restored_with_its_extension() {
    let t = tempfile::tempdir().unwrap();
    let ours = Purge("link");
    let store = system_store();
    for ext in ["lnk", "url", "lnk.lnk", "url.lnk", "txt", "Σ"] {
        let file = t.path().join(ours.name(&format!("바로 가기.{ext}")));
        std::fs::write(&file, "[InternetShortcut]\r\nURL=https://example.com\r\n").unwrap();
        let d = hdir::trash::delete_tracked(&*store, std::slice::from_ref(&file));
        assert_eq!((d.undo.len(), d.lost), (1, 0), "undo finds it");
        let entry = ours.items().remove(0);
        assert_eq!(entry.original_path().as_deref(), Some(file.as_path()));
        std::fs::write(&file, "another").unwrap();
        let r = store.restore(std::slice::from_ref(&entry));
        assert_eq!((r.restored.len(), r.collisions.len()), (0, 1), "{r:?}");
        std::fs::remove_file(&file).unwrap();
        let r = store.restore(std::slice::from_ref(&entry));
        assert_eq!(r.restored.len(), 1, "{r:?}");
        assert!(std::fs::read(&file).unwrap().starts_with(b"[Internet"));
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
        std::fs::remove_file(&file).unwrap();
    }
}
