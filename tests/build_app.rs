//! HDIR-304: `scripts/build-app.sh` makes `hdir.app`. It runs the real
//! `sips`, `iconutil`, `plutil` and `codesign` on a copy of a system program,
//! all under the target folder.

#![cfg(target_os = "macos")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn build(tmp: &Path, args: &[&Path]) -> Output {
    Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/build-app.sh"))
        .args(args)
        // the script's working folder stays inside the test's
        .env("TMPDIR", tmp)
        .current_dir(tmp)
        .output()
        .expect("scripts/build-app.sh runs")
}

fn ok(mut c: Command) -> String {
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{c:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn plist(app: &Path, key: &str) -> String {
    let mut c = Command::new("/usr/bin/plutil");
    c.args(["-extract", key, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"));
    ok(c).trim_end().to_string()
}

#[test]
fn the_script_builds_a_signed_bundle() {
    let t = scratch();
    let dir = t.path().join("앱 'q' \"w\" $x");
    fs::create_dir(&dir).unwrap();
    let bin: PathBuf = dir.join("hdir-gui 원본");
    fs::copy("/usr/bin/true", &bin).unwrap();
    let out_dir = dir.join("out");

    let app = out_dir.join("hdir.app");
    // twice: a rebuild replaces the old bundle
    for round in 0..2 {
        let out = build(t.path(), &[&bin, &out_dir]);
        assert!(
            out.status.success(),
            "{round}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!app.join("Contents/stale").exists());
        fs::write(app.join("Contents/stale"), "").unwrap();
    }
    fs::remove_file(app.join("Contents/stale")).unwrap();

    // the font in the program goes with its license
    assert_eq!(
        fs::read(app.join("Contents/Resources/D2Coding-OFL.txt")).unwrap(),
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/OFL.txt")).unwrap()
    );

    for (key, value) in [
        ("CFBundleExecutable", "hdir-gui"),
        ("CFBundleIdentifier", "io.github.hunchulchoi.hdir"),
        ("CFBundleName", "hdir"),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleShortVersionString", env!("CARGO_PKG_VERSION")),
        ("CFBundleVersion", env!("CARGO_PKG_VERSION")),
        ("CFBundleIconFile", "hdir.icns"),
        ("LSMinimumSystemVersion", "11.0"),
        ("NSHighResolutionCapable", "true"),
        ("LSApplicationCategoryType", "public.app-category.utilities"),
    ] {
        assert_eq!(plist(&app, key), value, "{key}");
    }
    let exe = app.join("Contents/MacOS/hdir-gui");
    assert!(fs::symlink_metadata(&exe).unwrap().is_file());
    let mut verify = Command::new("/usr/bin/codesign");
    verify.args(["--verify", "--strict"]).arg(&app);
    ok(verify);
    let set = t.path().join("back.iconset");
    let mut back = Command::new("/usr/bin/iconutil");
    back.args(["-c", "iconset", "-o"])
        .arg(&set)
        .arg(app.join("Contents/Resources/hdir.icns"));
    ok(back);
    assert!(set.join("icon_512x512@2x.png").is_file());
    // nothing is left of the script's working folder
    let left: Vec<_> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with("hdir-app."))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_missing_program_makes_no_bundle() {
    let t = scratch();
    let out_dir = t.path().join("out");
    let out = build(t.path(), &[&t.path().join("none"), &out_dir]);
    assert!(!out.status.success());
    assert!(!out_dir.join("hdir.app").exists());
    let out = build(t.path(), &[]);
    assert_eq!(out.status.code(), Some(2));
}

/// An exported `CDPATH` makes `cd` go elsewhere, and print where.
#[test]
fn an_exported_cdpath_does_not_move_the_script() {
    let t = scratch();
    let decoy = t.path().join("decoy");
    fs::create_dir_all(decoy.join("scripts")).unwrap();
    let bin = t.path().join("bin");
    fs::copy("/usr/bin/true", &bin).unwrap();
    let out_dir = t.path().join("out");
    // by a relative name, as the formula runs it
    let out = Command::new("bash")
        .arg("scripts/build-app.sh")
        .args([&bin, &out_dir])
        .env("TMPDIR", t.path())
        .env("CDPATH", &decoy)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out_dir.join("hdir.app/Contents/Info.plist").is_file());
}

/// The new bundle is checked where it will be, before the old one goes.
#[test]
fn a_bundle_that_does_not_verify_leaves_the_old_one() {
    use std::os::unix::fs::PermissionsExt;
    let t = scratch();
    let bin = t.path().join("bin");
    fs::copy("/usr/bin/true", &bin).unwrap();
    let out_dir = t.path().join("출력 'q'");
    let old = out_dir.join("hdir.app/old");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "old").unwrap();
    // a `codesign` that refuses the bundle staged in the output folder
    let shims = t.path().join("shims");
    fs::create_dir(&shims).unwrap();
    let shim = shims.join("codesign");
    fs::write(
        &shim,
        "#!/bin/sh\ncase \"$*\" in *--verify*/.hdir.app.*) exit 1 ;; esac\n\
         exec /usr/bin/codesign \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = shims.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());

    let out = Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/build-app.sh"))
        .args([&bin, &out_dir])
        .env("TMPDIR", t.path())
        .env("PATH", path)
        .current_dir(t.path())
        .output()
        .unwrap();

    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&old).unwrap(), "old");
    let left: Vec<_> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["hdir.app"]);
}

/// The old bundle is only set aside until the new one is in place.
#[test]
fn a_new_bundle_that_cannot_be_moved_in_leaves_the_old_one() {
    use std::os::unix::fs::PermissionsExt;
    let t = scratch();
    let bin = t.path().join("bin");
    fs::copy("/usr/bin/true", &bin).unwrap();
    let out_dir = t.path().join("출력 'q'");
    let old = out_dir.join("hdir.app/old");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "old").unwrap();
    // an `mv` that cannot move the staged bundle to its name
    let shims = t.path().join("shims");
    fs::create_dir(&shims).unwrap();
    let shim = shims.join("mv");
    fs::write(
        &shim,
        "#!/bin/sh\ncase \"$1\" in\n*/.hdir.app.old.*) ;;\n*/.hdir.app.*) exit 1 ;;\nesac\n\
         exec /bin/mv \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = shims.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());

    let out = Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/build-app.sh"))
        .args([&bin, &out_dir])
        .env("TMPDIR", t.path())
        .env("PATH", path)
        .current_dir(t.path())
        .output()
        .unwrap();

    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&old).unwrap(), "old");
    let left: Vec<_> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["hdir.app"]);
}
