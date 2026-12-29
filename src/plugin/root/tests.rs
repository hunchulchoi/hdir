use super::*;

#[cfg(unix)]
#[test]
fn root_is_told_apart_by_the_owner_of_the_folder_or_of_what_is_above() {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("설정 folder's");
    fs::create_dir(&config).unwrap();
    let owner = fs::metadata(&config).unwrap().uid();
    // (run as root the folder is root's own)
    if owner == 0 {
        return;
    }
    assert!(judge(&config, 0));
    // not there yet: the folder above it that is
    assert!(judge(&config.join("a/b"), 0));
    assert!(!judge(&config, owner));
    assert!(!judge(&config, owner + 1));
    // root's own
    assert!(!judge(Path::new("/"), 0));
}

#[test]
fn the_refusal_says_to_run_it_as_that_user() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(refusal(tmp.path()), Ok(()));
    let _root = pretend(tmp.path());
    assert!(in_users_folder(tmp.path()));
    let why = refusal(tmp.path()).unwrap_err();
    assert!(why.contains("sudo 없이"), "{why}");
}
