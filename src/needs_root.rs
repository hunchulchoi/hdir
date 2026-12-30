//! What only root can try, for it takes files of another user. Not run by
//! `cargo test`: `fakeroot <the test program> --ignored needs_root`, or as
//! root in a container. What is decided there is tested without root, beside
//! the code.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};

/// A user and a group that are not root's.
const USER: (u32, u32) = (12345, 12346);

fn give(p: &Path) {
    chown(p, Some(USER.0), Some(USER.1)).expect("root");
}

fn of(p: &Path) -> (u32, u32) {
    let m = p.symlink_metadata().unwrap();
    (m.uid(), m.gid())
}

fn mode(p: &Path) -> u32 {
    p.metadata().unwrap().permissions().mode() & 0o777
}

/// The home of the user, who did not run hdir yet.
fn home() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().join("home");
    fs::create_dir(&home).unwrap();
    give(&home);
    (t, home)
}

#[test]
#[ignore = "needs root or fakeroot: see needs_root.rs"]
fn what_sudo_hdir_makes_at_home_is_the_users() {
    let (t, home) = home();
    let cfg = home.join(".config/hdir");
    crate::config::make_dir(&cfg).unwrap();
    crate::config::write_through(&cfg.join("visits.toml"), "x").unwrap();
    fs::write(cfg.join("favorites.toml"), "x").unwrap();
    give(&cfg.join("favorites.toml"));
    let bak = crate::places::backup_broken(&cfg).unwrap();
    let cache = home.join(".cache/hdir");
    crate::update::keep_answer_in(&cache);
    crate::restore::note_failure_in(&cache);
    crate::space::told(&cache.join("space-notice"), 1);
    for made in [
        ".config",
        ".config/hdir",
        ".config/hdir/visits.toml",
        ".cache",
        ".cache/hdir",
        ".cache/hdir/update-check-site",
        ".cache/hdir/last-place-error",
        ".cache/hdir/space-notice",
        ".cache/hdir/space-notice.lock",
    ] {
        assert_eq!(of(&home.join(made)), USER, "{made}");
    }
    assert_eq!(of(&bak), USER);
    assert_eq!(mode(&cache), 0o700);
    assert_eq!(mode(&cfg.join("visits.toml")), 0o600);
    // in a folder of root's own, it is root's
    crate::config::make_dir(&t.path().join("root/hdir")).unwrap();
    crate::config::write_through(&t.path().join("root/hdir/a"), "x").unwrap();
    for made in ["root", "root/hdir", "root/hdir/a"] {
        assert_eq!(of(&t.path().join(made)).0, 0, "{made}");
    }
}

/// A second name of a file of root's, put where hdir locks: it stays root's.
#[test]
#[ignore = "needs root or fakeroot: see needs_root.rs"]
fn a_lock_file_that_is_another_file_of_root_is_not_given_away() {
    let (t, home) = home();
    let cache = home.join(".cache/hdir");
    crate::config::make_cache_dir(&cache).unwrap();
    let of_root = t.path().join("of root");
    fs::write(&of_root, "").unwrap();
    fs::hard_link(&of_root, cache.join("space-notice.lock")).unwrap();
    crate::space::told(&cache.join("space-notice"), 1);
    assert_eq!(of(&of_root).0, 0);
    assert_eq!(of(&cache.join("space-notice")), USER);
}

/// Root made the link, but the user can put it anywhere in the folder.
#[test]
#[ignore = "needs root or fakeroot: see needs_root.rs"]
fn a_link_of_root_in_the_folder_of_a_user_is_not_followed() {
    let (t, home) = home();
    let end = |link: PathBuf| {
        symlink("/etc/hosts", &link).unwrap();
        crate::config::real_path_as(&link, 0)
    };
    assert!(end(home.join("link")).is_err());
    assert!(end(t.path().join("link")).is_ok());
}

#[test]
#[ignore = "needs root or fakeroot: see needs_root.rs"]
fn the_server_files_sudo_hdir_makes_are_the_users() {
    use crate::ssh_edit::Fields;
    use crate::ssh_store::{Gate, Op, Ran, Runner, apply_as};
    let run: Runner = std::sync::Arc::new(|_| Ran::Said(String::new()));
    let add = |root: &Path, name: &str| {
        let new = Op::Add(Fields {
            name: name.into(),
            address: "w.example".into(),
            user: String::new(),
            port: String::new(),
            key: String::new(),
        });
        apply_as(root, &run, &new, &Gate::default(), 0).unwrap();
        let dir = root.parent().unwrap().read_dir().unwrap();
        dir.map(|e| e.unwrap().path()).collect::<Vec<_>>()
    };
    let (_t, home) = home();
    let root = home.join(".ssh/config");
    // the first makes the folder and the file, the second the backups
    add(&root, "web");
    let made = add(&root, "db");
    assert!(made.len() > 1, "{made:?}");
    let dir = root.parent().unwrap();
    for made in made.iter().map(|p| &**p).chain([dir]) {
        assert_eq!(of(made), USER, "{}", made.display());
    }
    assert_eq!((mode(&root), mode(dir)), (0o600, 0o700));
    // a file that is root's own there has backups of root's, too
    let root = home.join("own/config");
    fs::create_dir(root.parent().unwrap()).unwrap();
    give(root.parent().unwrap());
    fs::write(&root, "Host a\n").unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o644)).unwrap();
    let made = add(&root, "web");
    assert!(made.len() > 1, "{made:?}");
    for made in made {
        assert_eq!(of(&made).0, 0, "{}", made.display());
        let wanted = if made == root { 0o644 } else { 0o600 };
        assert_eq!(mode(&made), wanted, "{}", made.display());
    }
}

#[test]
#[ignore = "needs root or fakeroot: see needs_root.rs"]
fn a_socket_folder_with_a_file_of_another_user_is_refused_until_it_is_gone() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("d");
    fs::create_dir(&dir).unwrap();
    let planted = dir.join("cm-x");
    fs::write(&planted, "").unwrap();
    give(&planted);
    let sock = dir.join("cm-%C");
    let refused = || {
        let e = crate::session::ensure_control_dir(&sock).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("지우면 새로 만듭니다"), "{e}");
        assert!(e.starts_with(dir.to_str().unwrap()), "{e}");
        e
    };
    // also once hdir, or the user, has closed the folder
    for mode in [0o777, 0o755, 0o700] {
        fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        for _ in 0..2 {
            let e = refused();
            assert!(e.contains("다른 사용자의 파일이 있음"), "{mode:o} {e}");
        }
    }
    fs::remove_file(&planted).unwrap();
    crate::session::ensure_control_dir(&sock).unwrap();
    give(&dir);
    assert!(refused().contains("소유자가 다름"));
}

/// `sudo hdir` with the home of a user writes nothing of the plugin registry
/// there: the user could not install anything afterwards.
#[test]
#[ignore = "needs root or fakeroot: see needs_root.rs"]
fn sudo_hdir_writes_nothing_of_the_plugin_registry_at_home() {
    use crate::plugin::{catalog, install, root};
    let (_t, home) = home();
    let cfg = home.join(".config/hdir");
    let refused = || {
        assert!(root::in_users_folder(&cfg));
        assert!(root::refusal(&cfg).is_err());
        assert_eq!(install::using(&cfg, "a"), Ok(None));
        assert!(install::alone(&cfg, "a").unwrap().is_none());
        assert!(install::remove(&cfg, "a", false).is_err());
    };
    // not there yet, then there
    refused();
    assert!(!home.join(".config").exists());
    crate::config::make_dir(&cfg).unwrap();
    refused();
    catalog::keep(&cfg, b"index", b"signature");
    assert_eq!(cfg.read_dir().unwrap().count(), 0);
}
