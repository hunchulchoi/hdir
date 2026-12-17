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
    let name = format!("hdir-it-{}-한글 x.txt", std::process::id());
    let file = t.path().join(&name);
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

/// What the list says of an item comes from the item itself: no entries of a
/// folder are counted, and a .zip (a folder to the Shell) is a file.
#[test]
#[ignore = "uses the real Recycle Bin"]
fn folders_and_archives_are_told_apart() {
    let t = tempfile::tempdir().unwrap();
    let name = |n: &str| t.path().join(format!("hdir-it-{}-{n}", std::process::id()));
    let (dir, zip) = (name("폴더"), name("a.zip"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("in"), "x").unwrap();
    // an empty archive
    let mut empty = b"PK\x05\x06".to_vec();
    empty.resize(22, 0);
    std::fs::write(&zip, &empty).unwrap();
    let store = system_store();
    for r in store.delete(&[dir.clone(), zip.clone()]) {
        assert!(r.1.is_ok(), "{r:?}");
    }
    let ours: Vec<TrashEntry> = store
        .list()
        .unwrap()
        .into_iter()
        .filter(|e| e.original_parent() == Some(t.path()))
        .collect();
    let of = |p: &std::path::Path| {
        ours.iter()
            .find(|e| e.original_path().as_deref() == Some(p))
            .map(|e| (e.is_dir, e.size))
    };
    let got = (of(&dir), of(&zip));
    store.purge(&ours).unwrap();
    assert_eq!(got, (Some((true, None)), Some((false, Some(22)))));
}
